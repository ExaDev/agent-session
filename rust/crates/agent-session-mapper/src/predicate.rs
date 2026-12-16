//! Compiled three-valued `trilean-eval` predicate filter over canonical sessions and entries.

use crate::convert::serde_to_shape;
use agent_session_schema::{Error, ResourceLimits, SessionEntry, SessionMetadata};
use serde_json::{Number, Value};
use std::convert::Infallible;
use trilean_eval::evaluate::{Evaluation, Evaluator, Resolution, SyncResolvers};
use trilean_eval::schemas::read_predicate;
use trilean_eval::{ComputedValue, JsonValue, PredicateNode};
use trilean_json_shape::{Shape, Value as ShapeValue};

fn shape_value_to_computed(value: &ShapeValue) -> Result<Option<ComputedValue>, String> {
    match value {
        ShapeValue::Null => Ok(None),
        ShapeValue::Bool(flag) => Ok(Some(ComputedValue::Boolean { value: *flag })),
        ShapeValue::Number(number) => {
            if !number.is_finite() {
                return Err("non-finite number".to_owned());
            }
            Ok(Some(ComputedValue::Number {
                value: *number,
                unit: None,
            }))
        }
        ShapeValue::String(text) => Ok(Some(ComputedValue::Text {
            value: text.clone(),
        })),
        ShapeValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match shape_value_to_computed(item)? {
                    Some(converted) => out.push(converted),
                    None => {
                        return Err(
                            "list elements passed in JSON context cannot be null".to_owned()
                        );
                    }
                }
            }
            Ok(Some(ComputedValue::List { items: out }))
        }
        ShapeValue::Object(pairs) => {
            if pairs.iter().any(|(key, _)| key == "kind") {
                ComputedValue::from_json(value)
                    .map(Some)
                    .map_err(|issues| issues.to_string())
            } else {
                Err("object without ComputedValue kind".to_owned())
            }
        }
    }
}

fn lookup_shape_path<'v>(context: &'v ShapeValue, path: &str) -> Option<&'v ShapeValue> {
    let mut current = context;
    for segment in path.split('.') {
        let ShapeValue::Object(entries) = current else {
            return None;
        };
        let (_, next) = entries.iter().find(|(key, _)| key == segment)?;
        current = next;
    }
    Some(current)
}

struct JsonShapeResolvers;

impl SyncResolvers<ShapeValue> for JsonShapeResolvers {
    type Error = Infallible;

    fn resolve_value(
        &self,
        key: &JsonValue,
        context: &ShapeValue,
    ) -> Result<Resolution, Self::Error> {
        let ShapeValue::String(path) = &key.0 else {
            return Ok(Resolution::Absent {
                not_yet_known: false,
            });
        };
        let Some(found) = lookup_shape_path(context, path) else {
            return Ok(Resolution::Absent {
                not_yet_known: false,
            });
        };
        match shape_value_to_computed(found) {
            Ok(Some(computed)) => Ok(Resolution::Found(computed)),
            Ok(None) | Err(_) => Ok(Resolution::Absent {
                not_yet_known: false,
            }),
        }
    }

    fn resolve_lookup(
        &self,
        _table: &JsonValue,
        _keys: &[ComputedValue],
        _context: &ShapeValue,
    ) -> Result<Resolution, Self::Error> {
        Ok(Resolution::Absent {
            not_yet_known: false,
        })
    }

    fn resolve_collection(
        &self,
        collection: &JsonValue,
        context: &ShapeValue,
    ) -> Result<Vec<ShapeValue>, Self::Error> {
        let ShapeValue::String(path) = &collection.0 else {
            return Ok(Vec::new());
        };
        let Some(ShapeValue::Array(items)) = lookup_shape_path(context, path) else {
            return Ok(Vec::new());
        };
        Ok(items.clone())
    }
}

/// Pre-validated, compiled `trilean-eval` predicate expression.
#[derive(Debug, Clone)]
pub struct PredicateFilter {
    node: PredicateNode,
}

impl PredicateFilter {
    /// Parses and validates a `trilean-eval` predicate JSON tree under [`ResourceLimits`].
    pub fn parse(predicate_json: &Value, limits: &ResourceLimits) -> Result<Self, Error> {
        let shape = serde_to_shape(predicate_json, limits)?;
        let node = read_predicate(&shape).map_err(|issues| {
            Error::validation(
                "INVALID_TRILEAN_PREDICATE",
                format!("predicate failed trilean schema validation: {issues:?}"),
            )
        })?;
        Ok(Self { node })
    }

    /// Returns the underlying parsed `trilean-eval` [`PredicateNode`].
    #[must_use]
    pub const fn node(&self) -> &PredicateNode {
        &self.node
    }

    /// Evaluates the predicate against an arbitrary JSON object under [`ResourceLimits`].
    pub fn evaluate_value(
        &self,
        context: &Value,
        limits: &ResourceLimits,
    ) -> Result<Evaluation<bool>, Error> {
        let ctx_shape = serde_to_shape(context, limits)?;
        Evaluator::new()
            .evaluate_predicate(&self.node, &ctx_shape, &JsonShapeResolvers)
            .map_err(|err| {
                Error::validation(
                    "TRILEAN_EVAL_ERROR",
                    format!("predicate evaluation failed: {err}"),
                )
            })
    }

    /// Evaluates the predicate against a single [`SessionEntry`].
    pub fn evaluate_entry(
        &self,
        entry: &SessionEntry,
        limits: &ResourceLimits,
    ) -> Result<Evaluation<bool>, Error> {
        let mut entry_json = serde_json::to_value(entry).map_err(|err| {
            Error::codec(
                "ENTRY_SERIALIZE_ERROR",
                format!("failed serializing entry: {err}"),
            )
        })?;
        if let Value::Object(ref mut map) = entry_json
            && !map.contains_key("seq_number")
        {
            map.insert(
                "seq_number".to_owned(),
                Value::Number(Number::from(entry.base().seq)),
            );
        }
        self.evaluate_value(&entry_json, limits)
    }

    /// Evaluates the predicate against canonical [`SessionMetadata`].
    pub fn evaluate_session_meta(
        &self,
        meta: &SessionMetadata,
        limits: &ResourceLimits,
    ) -> Result<Evaluation<bool>, Error> {
        let meta_json = serde_json::to_value(meta).map_err(|err| {
            Error::codec(
                "METADATA_SERIALIZE_ERROR",
                format!("failed serializing session metadata: {err}"),
            )
        })?;
        self.evaluate_value(&meta_json, limits)
    }

    /// Returns `true` only when evaluation yields definite `true`.
    pub fn matches_true(&self, context: &Value, limits: &ResourceLimits) -> Result<bool, Error> {
        Ok(matches!(
            self.evaluate_value(context, limits)?,
            Evaluation::Definite(true)
        ))
    }

    /// Returns `true` unless evaluation yields definite `false` (`true` or `Indeterminate`).
    pub fn matches_non_false(
        &self,
        context: &Value,
        limits: &ResourceLimits,
    ) -> Result<bool, Error> {
        Ok(!matches!(
            self.evaluate_value(context, limits)?,
            Evaluation::Definite(false)
        ))
    }
}
