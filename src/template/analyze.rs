use super::{
    Budget, Diagnostic, Engine, Type,
    syntax::{Declaration, Expr, Key, Kind},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub(super) enum Shape {
    Known(Type),
    Null,
    Missing,
    Array(Vec<Shape>),
    Object(BTreeMap<String, Shape>),
    Union(Vec<Shape>),
}

pub(super) fn clone_shape(shape: &Shape, budget: &mut Budget) -> Result<Shape, Diagnostic> {
    fn measure_type(value: &Type, budget: &mut Budget) -> Result<(), Diagnostic> {
        budget.charge(1)?;
        match value {
            Type::Named(name) => budget.charge(name.len())?,
            Type::Array(inner) | Type::Map(inner) | Type::Nullable(inner) => {
                measure_type(inner, budget)?
            }
            _ => {}
        }
        Ok(())
    }
    fn measure(shape: &Shape, budget: &mut Budget) -> Result<(), Diagnostic> {
        budget.charge(1)?;
        match shape {
            Shape::Known(value) => measure_type(value, budget)?,
            Shape::Array(items) | Shape::Union(items) => {
                for item in items {
                    measure(item, budget)?;
                }
            }
            Shape::Object(items) => {
                for (key, value) in items {
                    budget.charge(key.len())?;
                    measure(value, budget)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    measure(shape, budget)?;
    Ok(shape.clone())
}

fn declared(ty: &Type, optional: bool) -> Shape {
    let value = match ty {
        Type::Nullable(inner) => Shape::Union(vec![declared(inner, false), Shape::Null]),
        _ => Shape::Known(ty.clone()),
    };
    if optional {
        Shape::Union(vec![value, Shape::Missing])
    } else {
        value
    }
}

fn variants(shape: Shape, out: &mut Vec<Shape>) {
    match shape {
        Shape::Union(items) => {
            for item in items {
                variants(item, out);
            }
        }
        other => out.push(other),
    }
}

fn fits(
    shape: &Shape,
    ty: &Type,
    engine: &Engine,
    budget: &mut Budget,
) -> Result<bool, Diagnostic> {
    budget.charge(1)?;
    let matches = match (shape, ty) {
        (Shape::Union(items), _) => {
            for item in items {
                if !fits(item, ty, engine, budget)? {
                    return Ok(false);
                }
            }
            true
        }
        (Shape::Missing, _) => false,
        (Shape::Known(actual), expected) if actual == expected => true,
        // A known nullable type is the union of its inner type and null.
        (Shape::Known(actual @ Type::Nullable(_)), _) => {
            return fits(&declared(actual, false), ty, engine, budget);
        }
        (Shape::Null, Type::Nullable(_)) => true,
        (_, Type::Nullable(inner)) => return fits(shape, inner, engine, budget),
        // Collections are covariant: every element/value of `actual` is checked
        // against the expected element type, so `string[]` fits `(string|null)[]`.
        (Shape::Known(Type::Array(actual)), Type::Array(expected))
        | (Shape::Known(Type::Map(actual)), Type::Map(expected)) => {
            return fits(&declared(actual, false), expected, engine, budget);
        }
        (Shape::Known(_), _) => false,
        (Shape::Array(items), Type::Array(inner)) => {
            for item in items {
                if !fits(item, inner, engine, budget)? {
                    return Ok(false);
                }
            }
            true
        }
        (Shape::Object(items), Type::Map(inner)) => {
            for item in items.values() {
                if !fits(item, inner, engine, budget)? {
                    return Ok(false);
                }
            }
            true
        }
        (Shape::Object(items), Type::Named(name)) => {
            let record = &engine.records[name];
            for key in items.keys() {
                budget.charge(1)?;
                if !record.fields.contains_key(key) {
                    return Ok(false);
                }
            }
            for (name, field) in &record.fields {
                budget.charge(1)?;
                match items.get(name) {
                    Some(value) if !fits(value, &field.ty, engine, budget)? => return Ok(false),
                    None if !field.optional => return Ok(false),
                    _ => {}
                }
            }
            true
        }
        _ => false,
    };
    Ok(matches)
}

struct Analysis<'a> {
    engine: &'a Engine,
    declarations: &'a BTreeMap<String, &'a Declaration>,
    budget: &'a mut Budget,
    locals: &'a BTreeMap<String, Shape>,
}

impl Analysis<'_> {
    fn infer(&mut self, expr: &Expr) -> Result<Shape, Diagnostic> {
        self.budget.charge(1)?;
        let result = match &expr.kind {
            Kind::Literal(value) => Ok(match value {
                Value::Null => Shape::Null,
                Value::Bool(_) => Shape::Known(Type::Boolean),
                Value::Number(_) => Shape::Known(Type::Number),
                Value::String(_) => Shape::Known(Type::String),
                _ => return Err(Diagnostic::new("invalid_literal", Some(expr.span))),
            }),
            Kind::Data => Ok(Shape::Known(Type::Named(self.engine.data_type.clone()))),
            Kind::Inputs => Err(Diagnostic::new("expected_input_member", Some(expr.span))),
            Kind::Locals => Err(Diagnostic::new("expected_local_member", Some(expr.span))),
            Kind::Array(items) => items
                .iter()
                .map(|item| self.infer(item))
                .collect::<Result<_, _>>()
                .map(Shape::Array),
            Kind::Object(items) => items
                .iter()
                .map(|(key, item)| Ok((key.clone(), self.infer(item)?)))
                .collect::<Result<_, _>>()
                .map(Shape::Object),
            Kind::Call(name, args) => {
                let helper = self
                    .engine
                    .helpers
                    .get(name)
                    .ok_or_else(|| Diagnostic::new("unknown_helper", Some(expr.span)))?;
                if helper.parameters.len() != args.len() {
                    return Err(Diagnostic::new("arity_mismatch", Some(expr.span)));
                }
                for (arg, ty) in args.iter().zip(&helper.parameters) {
                    let shape = self.infer(arg)?;
                    if !fits(&shape, ty, self.engine, self.budget)? {
                        return Err(Diagnostic::new("argument_type_mismatch", Some(arg.span)));
                    }
                }
                Ok(declared(&helper.returns, false))
            }
            Kind::Add(a, b) => {
                let a = self.infer(a)?;
                let b = self.infer(b)?;
                if fits(&a, &Type::Number, self.engine, self.budget)?
                    && fits(&b, &Type::Number, self.engine, self.budget)?
                {
                    Ok(Shape::Known(Type::Number))
                } else if fits(&a, &Type::String, self.engine, self.budget)?
                    && fits(&b, &Type::String, self.engine, self.budget)?
                {
                    Ok(Shape::Known(Type::String))
                } else {
                    Err(Diagnostic::new("addition_type_mismatch", Some(expr.span)))
                }
            }
            Kind::Coalesce(a, b) => {
                let mut shapes = Vec::new();
                variants(self.infer(a)?, &mut shapes);
                shapes.retain(|shape| !matches!(shape, Shape::Missing | Shape::Null));
                variants(self.infer(b)?, &mut shapes);
                Ok(Shape::Union(shapes))
            }
            Kind::Access(base, key) if matches!(base.kind, Kind::Locals) => {
                let Key::Field(name) = key else {
                    return Err(Diagnostic::new("expected_local_member", Some(expr.span)));
                };
                let shape = self
                    .locals
                    .get(name)
                    .ok_or_else(|| Diagnostic::new("unknown_local", Some(expr.span)))?;
                clone_shape(shape, self.budget)
            }
            Kind::Access(base, key) if matches!(base.kind, Kind::Inputs) => {
                let Key::Field(name) = key else {
                    return Err(Diagnostic::new("expected_input_member", Some(expr.span)));
                };
                let declaration = self
                    .declarations
                    .get(name)
                    .ok_or_else(|| Diagnostic::new("unknown_input", Some(expr.span)))?;
                Ok(declared(
                    &declaration.ty,
                    declaration.optional && declaration.init.is_none(),
                ))
            }
            Kind::Access(base, key) => {
                let base = self.infer(base)?;
                let index = match key {
                    Key::Field(_) => None,
                    Key::Index(index) => Some(self.infer(index)?),
                };
                let numeric_index = match &index {
                    Some(shape) => fits(shape, &Type::Number, self.engine, self.budget)?,
                    None => false,
                };
                let string_index = match &index {
                    Some(shape) => fits(shape, &Type::String, self.engine, self.budget)?,
                    None => false,
                };
                let mut bases = Vec::new();
                variants(base, &mut bases);
                let mut results = Vec::new();
                for base in bases {
                    let result = match (&base, key) {
                        (Shape::Known(Type::Named(name)), Key::Field(field)) => {
                            let field =
                                self.engine.records[name].fields.get(field).ok_or_else(|| {
                                    Diagnostic::new("unknown_record_field", Some(expr.span))
                                })?;
                            declared(&field.ty, field.optional)
                        }
                        (Shape::Known(Type::Array(inner)), Key::Index(_)) if numeric_index => {
                            declared(inner, true)
                        }
                        (Shape::Known(Type::Map(inner)), Key::Index(_)) if string_index => {
                            declared(inner, true)
                        }
                        (Shape::Object(items), Key::Field(name)) => {
                            let shape = items.get(name).ok_or_else(|| {
                                Diagnostic::new("unknown_record_field", Some(expr.span))
                            })?;
                            clone_shape(shape, self.budget)?
                        }
                        (Shape::Array(items), Key::Index(_)) if numeric_index => {
                            let mut values = items.clone();
                            values.push(Shape::Missing);
                            Shape::Union(values)
                        }
                        (Shape::Object(items), Key::Index(_)) if string_index => {
                            let mut values: Vec<_> = items.values().cloned().collect();
                            values.push(Shape::Missing);
                            Shape::Union(values)
                        }
                        _ => return Err(Diagnostic::new("invalid_access_type", Some(expr.span))),
                    };
                    variants(result, &mut results);
                }
                Ok(Shape::Union(results))
            }
        };
        result.map_err(|error| error.at(expr.span))
    }
}

pub(super) fn analyze(
    engine: &Engine,
    declarations: &[Declaration],
    budget: &mut Budget,
) -> Result<Vec<usize>, Diagnostic> {
    let by_name: BTreeMap<_, _> = declarations.iter().map(|d| (d.name.clone(), d)).collect();
    let mut analysis = Analysis {
        engine,
        declarations: &by_name,
        budget,
        locals: &BTreeMap::new(),
    };
    for declaration in declarations {
        super::schema::check_types(
            &declaration.ty,
            &engine.records,
            &mut BTreeSet::new(),
            analysis.budget,
            0,
        )
        .map_err(|error| error.at(declaration.span))?;
        if let Some(init) = &declaration.init {
            let shape = analysis.infer(init)?;
            if !fits(&shape, &declaration.ty, engine, analysis.budget)? {
                return Err(Diagnostic::new("result_type_mismatch", Some(init.span)));
            }
        }
    }
    let indices: BTreeMap<_, _> = declarations
        .iter()
        .enumerate()
        .map(|(i, d)| (d.name.as_str(), i))
        .collect();
    let mut incoming = vec![0; declarations.len()];
    let mut outgoing = vec![Vec::new(); declarations.len()];
    let mut ready = BTreeSet::new();
    let mut count = 0;
    for (index, declaration) in declarations.iter().enumerate().filter(|(_, d)| d.computed) {
        count += 1;
        let mut dependencies = BTreeSet::new();
        declaration
            .init
            .as_ref()
            .expect("computed input has initializer")
            .dependencies(&mut dependencies);
        for dependency in dependencies {
            analysis.budget.charge(1)?;
            let dep_index = indices[dependency.as_str()];
            if declarations[dep_index].computed {
                incoming[index] += 1;
                outgoing[dep_index].push(index);
            }
        }
        if incoming[index] == 0 {
            ready.insert(index);
        }
    }
    let mut order = Vec::new();
    while let Some(index) = ready.pop_first() {
        analysis.budget.charge(1)?;
        order.push(index);
        for &dependent in &outgoing[index] {
            incoming[dependent] -= 1;
            if incoming[dependent] == 0 {
                ready.insert(dependent);
            }
        }
    }
    if order.len() != count {
        let span = declarations
            .iter()
            .enumerate()
            .find(|(i, _)| incoming[*i] > 0)
            .map(|(_, d)| d.span);
        return Err(Diagnostic::new("dependency_cycle", span));
    }
    Ok(order)
}

pub(super) fn check_expression(
    engine: &Engine,
    declarations: &[Declaration],
    locals: &BTreeMap<String, Shape>,
    expr: &Expr,
    ty: &Type,
    budget: &mut Budget,
) -> Result<(), Diagnostic> {
    let by_name = declarations.iter().map(|d| (d.name.clone(), d)).collect();
    let shape = Analysis {
        engine,
        declarations: &by_name,
        locals,
        budget,
    }
    .infer(expr)?;
    if !fits(&shape, ty, engine, budget)? {
        return Err(Diagnostic::new("result_type_mismatch", Some(expr.span)));
    }
    Ok(())
}

pub(super) fn array_element(
    engine: &Engine,
    declarations: &[Declaration],
    locals: &BTreeMap<String, Shape>,
    expr: &Expr,
    budget: &mut Budget,
) -> Result<Shape, Diagnostic> {
    let by_name = declarations.iter().map(|d| (d.name.clone(), d)).collect();
    let shape = Analysis {
        engine,
        declarations: &by_name,
        locals,
        budget,
    }
    .infer(expr)?;
    let mut shapes = Vec::new();
    variants(shape, &mut shapes);
    let mut elements = Vec::new();
    for shape in shapes {
        match shape {
            Shape::Known(Type::Array(inner)) => variants(declared(&inner, false), &mut elements),
            Shape::Array(items) => elements.extend(items),
            _ => return Err(Diagnostic::new("expected_array", Some(expr.span))),
        }
    }
    Ok(if elements.is_empty() {
        Shape::Missing
    } else {
        Shape::Union(elements)
    })
}
