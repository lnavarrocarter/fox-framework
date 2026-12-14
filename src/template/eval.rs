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

/// A value reached by an access chain, borrowed from data, inputs or locals.
enum Place<'a> {
    Found(&'a Value),
    /// The base was computed (literal, call, collection, coalesce…), so the
    /// selected member is moved out of the owned temporary.
    Owned(Value),
    Absent,
}

/// Resolve an access chain by reference, so only the selected value is later
/// cloned and charged instead of every intermediate subtree.
fn place<'a>(
    expr: &Expr,
    engine: &Engine,
    data: &'a Value,
    inputs: &'a BTreeMap<String, Option<Value>>,
    locals: &'a BTreeMap<String, Value>,
    budget: &mut Budget,
) -> Result<Place<'a>, Diagnostic> {
    budget.charge(1).map_err(|e| e.at(expr.span))?;
    match &expr.kind {
        Kind::Data => Ok(Place::Found(data)),
        Kind::Access(base, Key::Field(name)) if matches!(base.kind, Kind::Locals) => locals
            .get(name)
            .map(Place::Found)
            .ok_or_else(|| Diagnostic::new("unknown_local", Some(expr.span))),
        Kind::Access(base, Key::Field(name)) if matches!(base.kind, Kind::Inputs) => {
            match inputs.get(name) {
                Some(Some(value)) => Ok(Place::Found(value)),
                Some(None) => Ok(Place::Absent),
                None => Err(Diagnostic::new("unresolved_input", Some(expr.span))),
            }
        }
        Kind::Access(base, key) => {
            let base = place(base, engine, data, inputs, locals, budget)?;
            let selector = match key {
                Key::Field(name) => Selector::Field(name),
                Key::Index(index) => {
                    let index = evaluate_locals(index, engine, data, inputs, locals, budget)?
                        .ok_or_else(|| Diagnostic::new("missing_index", Some(expr.span)))?;
                    Selector::Index(index)
                }
            };
            match base {
                Place::Found(value) => {
                    Ok(select(value, &selector, expr)?.map_or(Place::Absent, Place::Found))
                }
                Place::Owned(mut value) => Ok(select_mut(&mut value, &selector, expr)?
                    .map_or(Place::Absent, |value| Place::Owned(std::mem::take(value)))),
                Place::Absent => Err(Diagnostic::new("missing_access", Some(expr.span))),
            }
        }
        _ => Ok(
            match evaluate_locals(expr, engine, data, inputs, locals, budget)? {
                Some(value) => Place::Owned(value),
                None => Place::Absent,
            },
        ),
    }
}

enum Selector<'k> {
    Field(&'k str),
    Index(Value),
}

/// Position of a selector inside an array or object, validated identically for
/// borrowed and owned bases.
enum Slot<'k> {
    Item(usize),
    Key(&'k str),
    Missing,
}

fn slot<'k>(base: &Value, selector: &'k Selector, expr: &Expr) -> Result<Slot<'k>, Diagnostic> {
    match selector {
        Selector::Field(name) => {
            if base.is_object() {
                Ok(Slot::Key(name))
            } else {
                Err(Diagnostic::new("invalid_access", Some(expr.span)))
            }
        }
        Selector::Index(index) => match (base, index) {
            (Value::Array(items), Value::Number(number)) => {
                let index = number
                    .as_f64()
                    .ok_or_else(|| Diagnostic::new("invalid_index", Some(expr.span)))?;
                if !index.is_finite() || index < 0.0 || index.fract() != 0.0 {
                    return Err(Diagnostic::new("invalid_index", Some(expr.span)));
                }
                Ok(if index >= items.len() as f64 {
                    Slot::Missing
                } else {
                    Slot::Item(index as usize)
                })
            }
            (Value::Object(_), Value::String(key)) => Ok(Slot::Key(key)),
            _ => Err(Diagnostic::new("invalid_index", Some(expr.span))),
        },
    }
}

fn select<'a>(
    base: &'a Value,
    selector: &Selector,
    expr: &Expr,
) -> Result<Option<&'a Value>, Diagnostic> {
    Ok(match slot(base, selector, expr)? {
        Slot::Item(index) => base.get(index),
        Slot::Key(key) => base.get(key),
        Slot::Missing => None,
    })
}

fn select_mut<'a>(
    base: &'a mut Value,
    selector: &Selector,
    expr: &Expr,
) -> Result<Option<&'a mut Value>, Diagnostic> {
    Ok(match slot(base, selector, expr)? {
        Slot::Item(index) => base.get_mut(index),
        Slot::Key(key) => base.get_mut(key),
        Slot::Missing => None,
    })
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
            Kind::Access(..) => match place(expr, engine, data, inputs, locals, budget)? {
                Place::Found(value) => clone_value(value, budget).map(Some),
                Place::Owned(value) => Ok(Some(value)),
                Place::Absent => Ok(None),
            },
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
