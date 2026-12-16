use super::{Budget, Diagnostic, Span, Type, schema};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub(super) struct Declaration {
    pub name: String,
    pub ty: Type,
    pub optional: bool,
    pub init: Option<Expr>,
    pub computed: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub(super) struct Expr {
    pub kind: Kind,
    pub span: Span,
    height: usize,
}

#[derive(Clone, Debug)]
pub(super) enum Kind {
    Literal(Value),
    Inputs,
    Locals,
    Data,
    Access(Box<Expr>, Key),
    Call(String, Vec<Expr>),
    Add(Box<Expr>, Box<Expr>),
    Coalesce(Box<Expr>, Box<Expr>),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
}

#[derive(Clone, Debug)]
pub(super) enum Key {
    Field(String),
    Index(Box<Expr>),
}

impl Expr {
    pub(super) fn shift(&mut self, offset: usize) {
        self.span.start += offset;
        self.span.end += offset;
        match &mut self.kind {
            Kind::Access(base, key) => {
                base.shift(offset);
                if let Key::Index(index) = key {
                    index.shift(offset);
                }
            }
            Kind::Call(_, items) | Kind::Array(items) => {
                for item in items {
                    item.shift(offset);
                }
            }
            Kind::Object(items) => {
                for (_, item) in items {
                    item.shift(offset);
                }
            }
            Kind::Add(a, b) | Kind::Coalesce(a, b) => {
                a.shift(offset);
                b.shift(offset);
            }
            _ => {}
        }
    }

    pub fn dependencies(&self, out: &mut BTreeSet<String>) {
        match &self.kind {
            Kind::Access(base, key) => {
                if matches!(base.kind, Kind::Inputs)
                    && let Key::Field(name) = key
                {
                    out.insert(name.clone());
                }
                base.dependencies(out);
                if let Key::Index(index) = key {
                    index.dependencies(out);
                }
            }
            Kind::Call(_, items) | Kind::Array(items) => {
                for item in items {
                    item.dependencies(out);
                }
            }
            Kind::Object(items) => {
                for (_, item) in items {
                    item.dependencies(out);
                }
            }
            Kind::Add(a, b) | Kind::Coalesce(a, b) => {
                a.dependencies(out);
                b.dependencies(out);
            }
            _ => {}
        }
    }

    pub fn is_literal(&self) -> bool {
        match &self.kind {
            Kind::Literal(_) => true,
            Kind::Array(items) => items.iter().all(Self::is_literal),
            Kind::Object(items) => items.iter().all(|(_, value)| value.is_literal()),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Name(String),
    Literal(Value),
    Punct(u8),
    Arrow,
    Coalesce,
    ColonColon,
    End,
}

pub(super) fn expression(source: &str, budget: &mut Budget) -> Result<Expr, Diagnostic> {
    let mut parser = Parser {
        source,
        pos: 0,
        token: Token::End,
        span: Span { start: 0, end: 0 },
        nesting: 0,
        budget,
    };
    parser.next()?;
    let expression = parser.expression()?;
    if parser.token != Token::End {
        return Err(parser.error("syntax_error"));
    }
    Ok(expression)
}

pub(super) fn parse_type(source: &str, budget: &mut Budget) -> Result<Type, Diagnostic> {
    if source.len() > budget.limits.source_bytes {
        return Err(Diagnostic::limit("source_bytes", None));
    }
    let mut parser = Parser {
        source,
        pos: 0,
        token: Token::End,
        span: Span { start: 0, end: 0 },
        nesting: 0,
        budget,
    };
    parser.next()?;
    let ty = parser.ty()?;
    if parser.token != Token::End {
        return Err(parser.error("invalid_type"));
    }
    Ok(ty)
}

pub(super) fn parse(
    source: &str,
    budget: &mut Budget,
) -> Result<(Vec<Declaration>, usize), Diagnostic> {
    let first = source.trim_start_matches([' ', '\t', '\r', '\n']);
    if !first.starts_with("Input::") {
        return Ok((Vec::new(), 0));
    }
    let mut parser = Parser {
        source,
        pos: 0,
        token: Token::End,
        span: Span { start: 0, end: 0 },
        nesting: 0,
        budget,
    };
    parser.next()?;
    let mut declarations = Vec::new();
    let mut names = BTreeSet::new();
    while parser.token == Token::Name("Input".into()) {
        let start = parser.span.start;
        parser.next()?;
        parser.expect(Token::ColonColon)?;
        let name_span = parser.span;
        let name = parser.name()?;
        if !names.insert(name.clone()) {
            return Err(Diagnostic::new("duplicate_input", Some(name_span)));
        }
        let optional = parser.take(Token::Punct(b'?'))?;
        parser.expect(Token::Punct(b':'))?;
        let ty = parser.ty()?;
        let mut computed = false;
        let init = if parser.take(Token::Punct(b'='))? {
            if parser.take(Token::Punct(b'('))? {
                parser.expect(Token::Punct(b')'))?;
                parser.expect(Token::Arrow)?;
                computed = true;
                let block = parser.take(Token::Punct(b'{'))?;
                if block {
                    parser.expect(Token::Name("return".into()))?;
                }
                let expression = parser.expression()?;
                if block {
                    parser.expect(Token::Punct(b';'))?;
                    parser.expect(Token::Punct(b'}'))?;
                }
                Some(expression)
            } else {
                let expression = parser.expression()?;
                if !expression.is_literal() {
                    return Err(Diagnostic::new("nonliteral_default", Some(expression.span)));
                }
                Some(expression)
            }
        } else {
            None
        };
        if computed && optional {
            let span = Span {
                start,
                end: parser.span.start,
            };
            return Err(Diagnostic::new("optional_computed_input", Some(span)));
        }
        let end = parser.span.end;
        if parser.token != Token::Punct(b';') {
            return Err(parser.error("syntax_error"));
        }
        declarations.push(Declaration {
            name,
            ty,
            optional,
            init,
            computed,
            span: Span { start, end },
        });
        let body = &source[parser.pos..];
        let remaining = body.trim_start_matches([' ', '\t', '\r', '\n']);
        if remaining.starts_with("Input::") {
            parser.next()?;
        } else {
            return Ok((declarations, parser.pos));
        }
    }
    Ok((declarations, parser.span.start))
}

struct Parser<'a, 'b> {
    source: &'a str,
    pos: usize,
    token: Token,
    span: Span,
    nesting: usize,
    budget: &'b mut Budget,
}

impl Parser<'_, '_> {
    fn error(&self, code: &'static str) -> Diagnostic {
        Diagnostic::new(code, Some(self.span))
    }

    fn next(&mut self) -> Result<(), Diagnostic> {
        let bytes = self.source.as_bytes();
        let start_position = self.pos;
        while bytes
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            self.pos += 1;
        }
        let start = self.pos;
        let Some(&byte) = bytes.get(start) else {
            self.token = Token::End;
            self.span = Span { start, end: start };
            self.budget.charge(self.pos - start_position + 1)?;
            return Ok(());
        };
        let token = if byte.is_ascii_alphabetic() || byte == b'_' {
            self.pos += 1;
            while bytes
                .get(self.pos)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                self.pos += 1;
            }
            self.budget.charge(self.pos - start_position + 1)?;
            match &self.source[start..self.pos] {
                "true" => Token::Literal(Value::Bool(true)),
                "false" => Token::Literal(Value::Bool(false)),
                "null" => Token::Literal(Value::Null),
                name => Token::Name(name.into()),
            }
        } else if byte == b'"' {
            self.pos += 1;
            let mut escaped = false;
            let mut closed = false;
            while let Some(&b) = bytes.get(self.pos) {
                self.pos += 1;
                if b == b'"' && !escaped {
                    closed = true;
                    break;
                }
                if b == b'\\' {
                    escaped = !escaped;
                } else {
                    escaped = false;
                }
            }
            self.budget.charge(self.pos - start_position + 1)?;
            if !closed {
                return Err(Diagnostic::new(
                    "invalid_string",
                    Some(Span {
                        start,
                        end: self.pos,
                    }),
                ));
            }
            Token::Literal(Value::String(
                serde_json::from_str(&self.source[start..self.pos]).map_err(|_| {
                    Diagnostic::new(
                        "invalid_string",
                        Some(Span {
                            start,
                            end: self.pos,
                        }),
                    )
                })?,
            ))
        } else if byte.is_ascii_digit() || byte == b'-' {
            self.pos += usize::from(byte == b'-');
            let integer_start = self.pos;
            while bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
            let mut valid = self.pos > integer_start
                && (bytes[integer_start] != b'0' || self.pos == integer_start + 1);
            if bytes.get(self.pos) == Some(&b'.') {
                self.pos += 1;
                let fraction_start = self.pos;
                while bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                    self.pos += 1;
                }
                valid &= self.pos > fraction_start;
            }
            if bytes
                .get(self.pos)
                .is_some_and(|b| matches!(b, b'e' | b'E'))
            {
                self.pos += 1;
                if bytes
                    .get(self.pos)
                    .is_some_and(|b| matches!(b, b'+' | b'-'))
                {
                    self.pos += 1;
                }
                let exponent_start = self.pos;
                while bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                    self.pos += 1;
                }
                valid &= self.pos > exponent_start;
            }
            self.budget.charge(self.pos - start_position + 1)?;
            let span = Some(Span {
                start,
                end: self.pos,
            });
            if !valid {
                return Err(Diagnostic::new("invalid_number", span));
            }
            let value = self.source[start..self.pos]
                .parse::<f64>()
                .map_err(|_| Diagnostic::new("invalid_number", span))?;
            let number = serde_json::Number::from_f64(value)
                .ok_or_else(|| Diagnostic::new("non_finite_number", span))?;
            Token::Literal(Value::Number(number))
        } else {
            if !byte.is_ascii() {
                let end = start
                    + self.source[start..]
                        .chars()
                        .next()
                        .expect("nonempty source")
                        .len_utf8();
                return Err(Diagnostic::new(
                    "invalid_identifier",
                    Some(Span { start, end }),
                ));
            }
            self.pos += 1;
            self.budget.charge(self.pos - start_position + 1)?;
            if bytes.get(self.pos) == Some(&b':') && byte == b':' {
                self.pos += 1;
                Token::ColonColon
            } else if bytes.get(self.pos) == Some(&b'>') && byte == b'=' {
                self.pos += 1;
                Token::Arrow
            } else if bytes.get(self.pos) == Some(&b'?') && byte == b'?' {
                self.pos += 1;
                Token::Coalesce
            } else {
                Token::Punct(byte)
            }
        };
        self.span = Span {
            start,
            end: self.pos,
        };
        self.token = token;
        Ok(())
    }

    fn take(&mut self, token: Token) -> Result<bool, Diagnostic> {
        if self.token == token {
            self.next()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect(&mut self, token: Token) -> Result<(), Diagnostic> {
        if self.take(token)? {
            Ok(())
        } else {
            Err(self.error("syntax_error"))
        }
    }

    fn name(&mut self) -> Result<String, Diagnostic> {
        if let Token::Name(name) = &self.token
            && schema::identifier(name)
        {
            let name = name.clone();
            self.next()?;
            return Ok(name);
        }
        Err(self.error("invalid_identifier"))
    }

    fn ty(&mut self) -> Result<Type, Diagnostic> {
        self.nesting += 1;
        self.budget.depth(self.nesting)?;
        let mut ty = if self.take(Token::Punct(b'('))? {
            let ty = self.ty()?;
            self.expect(Token::Punct(b')'))?;
            ty
        } else {
            let Token::Name(name) = self.token.clone() else {
                return Err(self.error("invalid_type"));
            };
            self.next()?;
            match name.as_str() {
                "string" => Type::String,
                "boolean" => Type::Boolean,
                "number" => Type::Number,
                "map" => {
                    self.expect(Token::Punct(b'<'))?;
                    let inner = self.ty()?;
                    self.expect(Token::Punct(b'>'))?;
                    Type::Map(Box::new(inner))
                }
                _ if schema::identifier(&name) => Type::Named(name),
                _ => return Err(self.error("invalid_type")),
            }
        };
        let mut wrappers = 0;
        while self.take(Token::Punct(b'['))? {
            wrappers += 1;
            self.budget.depth(self.nesting + wrappers)?;
            self.expect(Token::Punct(b']'))?;
            ty = Type::Array(Box::new(ty));
            self.check_type_depth(&ty)?;
        }
        if self.take(Token::Punct(b'|'))? {
            self.expect(Token::Literal(Value::Null))?;
            ty = Type::Nullable(Box::new(ty));
        }
        self.check_type_depth(&ty)?;
        self.nesting -= 1;
        Ok(ty)
    }

    fn check_type_depth(&mut self, mut ty: &Type) -> Result<(), Diagnostic> {
        let mut depth = 1;
        loop {
            self.budget.depth(depth)?;
            match ty {
                Type::Array(inner) | Type::Map(inner) | Type::Nullable(inner) => ty = inner,
                _ => return Ok(()),
            }
            depth += 1;
        }
    }

    fn node(&mut self, kind: Kind, start: usize) -> Result<Expr, Diagnostic> {
        let height = 1 + match &kind {
            Kind::Access(base, Key::Index(index)) => base.height.max(index.height),
            Kind::Access(base, _) => base.height,
            Kind::Add(a, b) | Kind::Coalesce(a, b) => a.height.max(b.height),
            Kind::Call(_, items) | Kind::Array(items) => {
                items.iter().map(|e| e.height).max().unwrap_or(0)
            }
            Kind::Object(items) => items.iter().map(|(_, e)| e.height).max().unwrap_or(0),
            _ => 0,
        };
        self.budget.depth(height)?;
        Ok(Expr {
            kind,
            span: Span {
                start,
                end: self.span.start,
            },
            height,
        })
    }

    fn expression(&mut self) -> Result<Expr, Diagnostic> {
        self.nesting += 1;
        self.budget.depth(self.nesting)?;
        let mut value = self.addition()?;
        while self.take(Token::Coalesce)? {
            let start = value.span.start;
            let right = self.addition()?;
            value = self.node(Kind::Coalesce(Box::new(value), Box::new(right)), start)?;
        }
        self.nesting -= 1;
        Ok(value)
    }

    fn addition(&mut self) -> Result<Expr, Diagnostic> {
        let mut value = self.primary()?;
        while self.take(Token::Punct(b'+'))? {
            let start = value.span.start;
            let right = self.primary()?;
            value = self.node(Kind::Add(Box::new(value), Box::new(right)), start)?;
        }
        Ok(value)
    }

    fn primary(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.span.start;
        let kind = match self.token.clone() {
            Token::Literal(value) => {
                self.next()?;
                Kind::Literal(value)
            }
            Token::Name(name) if name == "inputs" || name == "data" || name == "locals" => {
                self.next()?;
                if name == "inputs" {
                    Kind::Inputs
                } else if name == "data" {
                    Kind::Data
                } else {
                    Kind::Locals
                }
            }
            Token::Name(name) if name == "helpers" => {
                self.next()?;
                self.expect(Token::Punct(b'.'))?;
                let mut name = self.name()?;
                while self.take(Token::Punct(b'.'))? {
                    name.push('.');
                    name.push_str(&self.name()?);
                }
                self.expect(Token::Punct(b'('))?;
                let args = self.items(b')')?;
                Kind::Call(name, args)
            }
            Token::Punct(b'(') => {
                self.next()?;
                let value = self.expression()?;
                self.expect(Token::Punct(b')'))?;
                return self.access(value);
            }
            Token::Punct(b'[') => {
                self.next()?;
                Kind::Array(self.items(b']')?)
            }
            Token::Punct(b'{') => {
                self.next()?;
                let mut values = Vec::new();
                let mut keys = BTreeSet::new();
                if !self.take(Token::Punct(b'}'))? {
                    loop {
                        let Token::Literal(Value::String(key)) = self.token.clone() else {
                            return Err(self.error("expected_map_key"));
                        };
                        if !keys.insert(key.clone()) {
                            return Err(self.error("duplicate_map_key"));
                        }
                        self.next()?;
                        self.expect(Token::Punct(b':'))?;
                        values.push((key, self.expression()?));
                        if self.take(Token::Punct(b'}'))? {
                            break;
                        }
                        self.expect(Token::Punct(b','))?;
                    }
                }
                Kind::Object(values)
            }
            _ => return Err(self.error("syntax_error")),
        };
        let value = self.node(kind, start)?;
        self.access(value)
    }

    fn access(&mut self, mut value: Expr) -> Result<Expr, Diagnostic> {
        loop {
            let start = value.span.start;
            let key = if self.take(Token::Punct(b'.'))? {
                Key::Field(self.name()?)
            } else if self.take(Token::Punct(b'['))? {
                let index = self.expression()?;
                self.expect(Token::Punct(b']'))?;
                Key::Index(Box::new(index))
            } else {
                break;
            };
            value = self.node(Kind::Access(Box::new(value), key), start)?;
        }
        Ok(value)
    }

    fn items(&mut self, end: u8) -> Result<Vec<Expr>, Diagnostic> {
        let mut items = Vec::new();
        if !self.take(Token::Punct(end))? {
            loop {
                items.push(self.expression()?);
                if self.take(Token::Punct(end))? {
                    break;
                }
                self.expect(Token::Punct(b','))?;
            }
        }
        Ok(items)
    }
}
