use super::{
    Budget, Diagnostic, Engine,
    syntax::{Expr, Key, Kind},
};
use serde_json::{Number, Value};
use std::collections::BTreeMap;

pub(super) fn clone_value(value: &Value, budget: &mut Budget) -> Result<Value, Diagnostic> {
    super::schema::measure(value, budget, 0, &mut 0)?;
    fn normalized(value: &Value, budget: &mut Budget) -> Result<Value, Diagnostic> {
        budget.charge(1)?;
        Ok(match value {
            Value::Number(number) => Value::Number(
                number
                    .as_f64()
                    .and_then(Number::from_f64)
                    .ok_or_else(|| Diagnostic::new("non_finite_number", None))?,
            ),
            Value::Array(values) => Value::Array(
                values
                    .iter()
                    .map(|value| normalized(value, budget))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(values) => Value::Object(
                values
                    .iter()
                    .map(|(key, value)| Ok((key.clone(), normalized(value, budget)?)))
                    .collect::<Result<_, Diagnostic>>()?,
            ),
            other => other.clone(),
        })
    }
    normalized(value, budget)
}

pub(super) fn evaluate(
    expr: &Expr,
    engine: &Engine,
    data: &Value,
    inputs: &BTreeMap<String, Option<Value>>,
    budget: &mut Budget,
) -> Result<Option<Value>, Diagnostic> {
    evaluate_locals(expr, engine, data, inputs, &BTreeMap::new(), budget)
}

pub(super) fn evaluate_locals(
    expr: &Expr,
    engine: &Engine,
    data: &Value,
    inputs: &BTreeMap<String, Option<Value>>,
    locals: &BTreeMap<String, Value>,
    budget: &mut Budget,
) -> Result<Option<Value>, Diagnostic> {
    budget.nested(1, |budget| {
        budget.charge(1).map_err(|e| e.at(expr.span))?;
        let result = (|| match &expr.kind {
            Kind::Literal(value) => clone_value(value, budget).map(Some),
            Kind::Data => clone_value(data, budget).map(Some),
            Kind::Inputs => Err(Diagnostic::new("expected_input_member", Some(expr.span))),
            Kind::Locals => Err(Diagnostic::new("expected_local_member", Some(expr.span))),
            Kind::Access(base, Key::Field(name)) if matches!(base.kind, Kind::Locals) => locals
                .get(name)
                .ok_or_else(|| Diagnostic::new("unknown_local", Some(expr.span)))
                .and_then(|value| clone_value(value, budget))
                .map(Some),
            Kind::Access(base, Key::Field(name)) if matches!(base.kind, Kind::Inputs) => {
                match inputs.get(name) {
                    Some(Some(value)) => clone_value(value, budget).map(Some),
                    Some(None) => Ok(None),
                    None => Err(Diagnostic::new("unresolved_input", Some(expr.span))),
                }
            }
            Kind::Access(base, key) => {
                let base = evaluate_locals(base, engine, data, inputs, locals, budget)?
                    .ok_or_else(|| Diagnostic::new("missing_access", Some(expr.span)))?;
                let result = match key {
                    Key::Field(name) => base
                        .as_object()
                        .ok_or_else(|| Diagnostic::new("invalid_access", Some(expr.span)))?
                        .get(name),
                    Key::Index(index) => {
                        let index =
                            evaluate_locals(index, engine, data, inputs, locals, budget)?
                                .ok_or_else(|| Diagnostic::new("missing_index", Some(expr.span)))?;
                        match (&base, &index) {
                            (Value::Array(items), Value::Number(number)) => {
                                let index = number.as_f64().ok_or_else(|| {
                                    Diagnostic::new("invalid_index", Some(expr.span))
                                })?;
                                if !index.is_finite() || index < 0.0 || index.fract() != 0.0 {
                                    return Err(Diagnostic::new("invalid_index", Some(expr.span)));
                                }
                                if index >= items.len() as f64 {
                                    None
                                } else {
                                    items.get(index as usize)
                                }
                            }
                            (Value::Object(items), Value::String(key)) => items.get(key),
                            _ => return Err(Diagnostic::new("invalid_index", Some(expr.span))),
                        }
                    }
                };
                result.map(|value| clone_value(value, budget)).transpose()
            }
            Kind::Coalesce(a, b) => match evaluate_locals(a, engine, data, inputs, locals, budget)?
            {
                None | Some(Value::Null) => {
                    evaluate_locals(b, engine, data, inputs, locals, budget)
                }
                value => Ok(value),
            },
            Kind::Add(a, b) => {
                let a = evaluate_locals(a, engine, data, inputs, locals, budget)?;
                let b = evaluate_locals(b, engine, data, inputs, locals, budget)?;
                match (a, b) {
                    (Some(Value::String(mut a)), Some(Value::String(b))) => {
                        let size = a
                            .len()
                            .checked_add(b.len())
                            .ok_or_else(|| Diagnostic::limit("input_bytes", Some(expr.span)))?;
                        budget.allocation(size)?;
                        a.push_str(&b);
                        Ok(Some(Value::String(a)))
                    }
                    (Some(Value::Number(a)), Some(Value::Number(b))) => {
                        let a = a
                            .as_f64()
                            .ok_or_else(|| Diagnostic::new("non_finite_number", Some(expr.span)))?;
                        let b = b
                            .as_f64()
                            .ok_or_else(|| Diagnostic::new("non_finite_number", Some(expr.span)))?;
                        let number = Number::from_f64(a + b)
                            .ok_or_else(|| Diagnostic::new("non_finite_number", Some(expr.span)))?;
                        Ok(Some(Value::Number(number)))
                    }
                    _ => Err(Diagnostic::new("addition_type_mismatch", Some(expr.span))),
                }
            }
            Kind::Array(items) => {
                let mut values = Vec::new();
                let mut size = items.len();
                budget.allocation(size)?;
                for item in items {
                    let value = evaluate_locals(item, engine, data, inputs, locals, budget)?
                        .ok_or_else(|| {
                            Diagnostic::new("missing_collection_value", Some(item.span))
                        })?;
                    super::schema::measure(&value, budget, 0, &mut size)?;
                    values.push(value);
                }
                Ok(Some(Value::Array(values)))
            }
            Kind::Object(items) => {
                let mut values = serde_json::Map::new();
                let mut size = items.len();
                budget.allocation(size)?;
                for (key, item) in items {
                    let value = evaluate_locals(item, engine, data, inputs, locals, budget)?
                        .ok_or_else(|| {
                            Diagnostic::new("missing_collection_value", Some(item.span))
                        })?;
                    let key_size = key
                        .len()
                        .checked_add(size)
                        .ok_or_else(|| Diagnostic::limit("input_bytes", Some(item.span)))?;
                    budget.allocation(key_size)?;
                    size = key_size;
                    super::schema::measure(&value, budget, 0, &mut size)?;
                    values.insert(key.clone(), value);
                }
                Ok(Some(Value::Object(values)))
            }
            Kind::Call(name, args) => {
                let helper = engine
                    .helpers
                    .get(name)
                    .ok_or_else(|| Diagnostic::new("unknown_helper", Some(expr.span)))?;
                let mut values = Vec::new();
                let mut size = args.len();
                budget.allocation(size)?;
                for (arg, ty) in args.iter().zip(&helper.parameters) {
                    let value = evaluate_locals(arg, engine, data, inputs, locals, budget)?
                        .ok_or_else(|| Diagnostic::new("missing_argument", Some(arg.span)))?;
                    super::schema::measure(&value, budget, 0, &mut size)?;
                    super::schema::validate(&value, ty, &engine.records, budget, 0)?;
                    values.push(value);
                }
                budget.checkpoint()?;
                let result = (helper.function)(&values, budget).map_err(|error| {
                    if matches!(error.code, "resource_limit" | "cancelled") {
                        error.at(expr.span)
                    } else {
                        Diagnostic::new("helper_failure", Some(expr.span))
                    }
                })?;
                super::schema::measure(&result, budget, 0, &mut 0)?;
                super::schema::validate(&result, &helper.returns, &engine.records, budget, 0)
                    .map_err(|error| {
                        if error.code == "type_mismatch" {
                            Diagnostic::new("helper_return_type_mismatch", Some(expr.span))
                        } else {
                            error.at(expr.span)
                        }
                    })?;
                clone_value(&result, budget).map(Some)
            }
        })();
        result.map_err(|error| error.at(expr.span))
    })
}
