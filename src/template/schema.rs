use super::{Budget, Diagnostic};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// A Fox value type. Named records are closed schemas registered on the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    /// UTF-8 string.
    String,
    /// Boolean, without truthiness conversions.
    Boolean,
    /// Finite binary64 number.
    Number,
    /// Ordered collection with one element type.
    Array(Box<Type>),
    /// String-keyed collection with one value type; no iteration-order contract.
    Map(Box<Type>),
    /// Registered closed record.
    Named(String),
    /// Explicit null or the wrapped type.
    Nullable(Box<Type>),
}

impl Type {
    /// Parse the shared Fox type grammar with the engine's default finite ceilings.
    pub fn parse(source: &str) -> Result<Self, Diagnostic> {
        let mut budget = Budget::new(super::Limits::default(), super::Cancellation::default());
        super::syntax::parse_type(source, &mut budget)
    }
}

/// One required or optional record field.
#[derive(Clone, Debug)]
pub struct Field {
    /// Declared value type; optional does not imply nullable.
    pub ty: Type,
    /// Whether absence is permitted.
    pub optional: bool,
}

impl Field {
    /// A required field.
    pub fn required(ty: Type) -> Self {
        Self {
            ty,
            optional: false,
        }
    }

    /// An omittable field.
    pub fn optional(ty: Type) -> Self {
        Self { ty, optional: true }
    }
}

/// Closed named record fields. Unknown keys are rejected.
#[derive(Clone, Debug)]
pub struct Record {
    pub(super) fields: BTreeMap<String, Field>,
}

impl Record {
    /// Construct a record, rejecting duplicate or reserved field names.
    pub fn new(
        fields: impl IntoIterator<Item = (impl Into<String>, Field)>,
    ) -> Result<Self, Diagnostic> {
        let mut result = BTreeMap::new();
        for (name, field) in fields {
            let name = name.into();
            if !identifier(&name) || result.insert(name, field).is_some() {
                return Err(Diagnostic::new("invalid_record_field", None));
            }
        }
        Ok(Self { fields: result })
    }
}

pub(super) fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && ![
            "Input", "inputs", "data", "helpers", "string", "boolean", "number", "map", "true",
            "false", "null", "return",
        ]
        .contains(&name)
}

pub(super) fn check_types(
    ty: &Type,
    records: &BTreeMap<String, Record>,
    visiting: &mut BTreeSet<String>,
    budget: &mut Budget,
    depth: usize,
) -> Result<(), Diagnostic> {
    budget.depth(depth)?;
    match ty {
        Type::Named(name) => {
            if !visiting.insert(name.clone()) {
                return Err(Diagnostic::new("recursive_record", None));
            }
            let record = records
                .get(name)
                .ok_or_else(|| Diagnostic::new("unknown_type", None))?;
            for field in record.fields.values() {
                check_types(&field.ty, records, visiting, budget, depth + 1)?;
            }
            visiting.remove(name);
        }
        Type::Array(inner) | Type::Map(inner) | Type::Nullable(inner) => {
            check_types(inner, records, visiting, budget, depth + 1)?;
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn validate(
    value: &Value,
    ty: &Type,
    records: &BTreeMap<String, Record>,
    budget: &mut Budget,
    depth: usize,
) -> Result<(), Diagnostic> {
    budget.value_depth(depth)?;
    let valid = match (value, ty) {
        (Value::String(_), Type::String) | (Value::Bool(_), Type::Boolean) => true,
        (Value::Number(n), Type::Number) => n.as_f64().is_some_and(f64::is_finite),
        (Value::Null, Type::Nullable(_)) => true,
        (_, Type::Nullable(inner)) => {
            return validate(value, inner, records, budget, depth + 1);
        }
        (Value::Array(values), Type::Array(inner)) => {
            for value in values {
                validate(value, inner, records, budget, depth + 1)?;
            }
            true
        }
        (Value::Object(values), Type::Map(inner)) => {
            for value in values.values() {
                validate(value, inner, records, budget, depth + 1)?;
            }
            true
        }
        (Value::Object(values), Type::Named(name)) => {
            let record = records
                .get(name)
                .ok_or_else(|| Diagnostic::new("unknown_type", None))?;
            if values.keys().any(|key| !record.fields.contains_key(key)) {
                return Err(Diagnostic::new("unknown_record_field", None));
            }
            for (name, field) in &record.fields {
                match values.get(name) {
                    Some(value) => validate(value, &field.ty, records, budget, depth + 1)?,
                    None if field.optional => {}
                    None => return Err(Diagnostic::new("missing_record_field", None)),
                }
            }
            true
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(Diagnostic::new("type_mismatch", None))
    }
}

pub(super) fn measure(
    value: &Value,
    budget: &mut Budget,
    depth: usize,
    total: &mut usize,
) -> Result<(), Diagnostic> {
    budget.value_depth(depth)?;
    let bytes = match value {
        Value::String(text) => text.len(),
        Value::Array(values) => {
            for value in values {
                measure(value, budget, depth + 1, total)?;
            }
            values.len()
        }
        Value::Object(values) => {
            for (key, value) in values {
                add_size(key.len(), budget, total)?;
                measure(value, budget, depth + 1, total)?;
            }
            values.len()
        }
        _ => 8,
    };
    add_size(bytes, budget, total)
}

fn add_size(bytes: usize, budget: &mut Budget, total: &mut usize) -> Result<(), Diagnostic> {
    if bytes > budget.limits.input_bytes.saturating_sub(*total) {
        return Err(Diagnostic::limit("input_bytes", None));
    }
    *total += bytes;
    budget.charge(bytes)
}

pub(super) fn json_type(ty: &Type) -> Value {
    match ty {
        Type::String => json!({"type": "string"}),
        Type::Boolean => json!({"type": "boolean"}),
        Type::Number => json!({"type": "number"}),
        Type::Array(inner) => json!({"type": "array", "items": json_type(inner)}),
        Type::Map(inner) => json!({"type": "object", "additionalProperties": json_type(inner)}),
        Type::Named(name) => json!({"$ref": format!("#/$defs/{name}")}),
        Type::Nullable(inner) => json!({"anyOf": [json_type(inner), {"type":"null"}]}),
    }
}

pub(super) fn json_record(record: &Record) -> Value {
    let properties: BTreeMap<_, _> = record
        .fields
        .iter()
        .map(|(name, field)| (name, json_type(&field.ty)))
        .collect();
    let required: Vec<_> = record
        .fields
        .iter()
        .filter(|(_, field)| !field.optional)
        .map(|(name, _)| name)
        .collect();
    json!({
        "type":"object", "properties":properties,
        "required":required, "additionalProperties":false
    })
}
