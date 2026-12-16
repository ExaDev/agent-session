//! Lossless conversion between Python objects and `serde_json::Value` enforcing canonical
//! Agent Session resource limits (`MAX_NESTING_DEPTH`, `MAX_ARRAY_LENGTH`) and IEEE-754 bounds.

use agent_session::{DEFAULT_MAX_ARRAY_LENGTH, DEFAULT_MAX_NESTING_DEPTH, Error};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString};
use serde_json::{Map, Number, Value};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

enum Step {
    Key(String),
    Index(usize),
}

enum FailureKind {
    Type,
    Value,
    ResourceLimit(&'static str),
}

struct ConvertFailure {
    kind: FailureKind,
    message: String,
    trail: Vec<Step>,
}

impl ConvertFailure {
    fn type_error(message: String) -> Self {
        Self {
            kind: FailureKind::Type,
            message,
            trail: Vec::new(),
        }
    }

    fn value_error(message: String) -> Self {
        Self {
            kind: FailureKind::Value,
            message,
            trail: Vec::new(),
        }
    }

    fn resource_limit(code: &'static str, message: String) -> Self {
        Self {
            kind: FailureKind::ResourceLimit(code),
            message,
            trail: Vec::new(),
        }
    }

    fn at(mut self, step: Step) -> Self {
        self.trail.push(step);
        self
    }

    fn format_location(&self, argument: &str) -> String {
        let mut location = argument.to_owned();
        for step in self.trail.iter().rev() {
            match step {
                Step::Key(key) => location.push_str(&format!("[{key:?}]")),
                Step::Index(index) => location.push_str(&format!("[{index}]")),
            }
        }
        location
    }
}

/// Result of converting a Python object to JSON cleanly or producing an exception/domain error.
pub(crate) enum PyConvertOutcome {
    Py(PyErr),
    Domain(Error),
}

impl From<PyConvertOutcome> for PyErr {
    fn from(outcome: PyConvertOutcome) -> Self {
        match outcome {
            PyConvertOutcome::Py(err) => err,
            PyConvertOutcome::Domain(err) => PyValueError::new_err(err.message),
        }
    }
}

/// Converts a Python argument (`dict | list | str | int | float | bool | None`) into a
/// bounded `serde_json::Value`.
pub(crate) fn py_to_json_value(
    object: &Bound<'_, PyAny>,
    argument: &str,
    max_depth: usize,
    max_array_len: usize,
) -> Result<Value, PyConvertOutcome> {
    convert_inner(object, 0, max_depth, max_array_len).map_err(|failure| {
        let loc = failure.format_location(argument);
        match failure.kind {
            FailureKind::Type => PyConvertOutcome::Py(PyTypeError::new_err(format!(
                "{loc} is not JSON: {}",
                failure.message
            ))),
            FailureKind::Value => PyConvertOutcome::Py(PyValueError::new_err(format!(
                "{loc} is not JSON: {}",
                failure.message
            ))),
            FailureKind::ResourceLimit(code) => PyConvertOutcome::Domain(
                Error::resource_limit(code, format!("{loc}: {}", failure.message)).with_path(loc),
            ),
        }
    })
}

/// Accepts either a raw JSON string or a native Python JSON container and serializes it to JSON text
/// preserving `ResourceLimitExceeded` vs Python type/value errors.
pub(crate) fn py_input_to_json_str(
    object: &Bound<'_, PyAny>,
    argument: &str,
    max_depth: usize,
    max_array_len: usize,
) -> Result<String, PyConvertOutcome> {
    if let Ok(text) = object.cast::<PyString>() {
        return text.to_str().map(str::to_owned).map_err(|_| {
            PyConvertOutcome::Py(PyValueError::new_err(format!(
                "{argument} holds a lone surrogate, which has no UTF-8 form"
            )))
        });
    }
    let val = py_to_json_value(object, argument, max_depth, max_array_len)?;
    serde_json::to_string(&val).map_err(|err| {
        PyConvertOutcome::Domain(Error::codec(
            "PY_INPUT_SERIALIZE_ERROR",
            format!("failed serializing {argument}: {err}"),
        ))
    })
}

/// Convenience helper converting optional Python argument (`None` -> `Ok(None)`).
pub(crate) fn opt_py_input_to_json_str(
    object: Option<&Bound<'_, PyAny>>,
    argument: &str,
    max_depth: usize,
    max_array_len: usize,
) -> Result<Option<String>, PyConvertOutcome> {
    match object {
        None => Ok(None),
        Some(obj) if obj.is_none() => Ok(None),
        Some(obj) => py_input_to_json_str(obj, argument, max_depth, max_array_len).map(Some),
    }
}

/// Converts a Python argument using canonical Agent Session limits (`DEFAULT_MAX_NESTING_DEPTH` and
/// `DEFAULT_MAX_ARRAY_LENGTH`) cleanly.
pub(crate) fn py_to_json_default(
    object: &Bound<'_, PyAny>,
    argument: &str,
) -> Result<Value, PyConvertOutcome> {
    if let Ok(text) = object.cast::<PyString>() {
        let s = text.to_str().map_err(|_| {
            PyConvertOutcome::Py(PyValueError::new_err(format!(
                "{argument} holds a lone surrogate, which has no UTF-8 form"
            )))
        })?;
        return serde_json::from_str::<Value>(s).map_err(|err| {
            PyConvertOutcome::Domain(Error::validation(
                "INVALID_JSON_INPUT",
                format!("invalid {argument} JSON string: {err}"),
            ))
        });
    }
    py_to_json_value(
        object,
        argument,
        DEFAULT_MAX_NESTING_DEPTH,
        DEFAULT_MAX_ARRAY_LENGTH,
    )
}

fn convert_inner(
    object: &Bound<'_, PyAny>,
    depth: usize,
    max_depth: usize,
    max_array_len: usize,
) -> Result<Value, ConvertFailure> {
    if object.is_none() {
        return Ok(Value::Null);
    }
    if let Ok(flag) = object.cast::<PyBool>() {
        return Ok(Value::Bool(flag.is_true()));
    }
    if let Ok(integer) = object.cast::<PyInt>() {
        return integer_to_number(integer).map(Value::Number);
    }
    if let Ok(float) = object.cast::<PyFloat>() {
        let n = float.value();
        let num = Number::from_f64(n).ok_or_else(|| {
            ConvertFailure::value_error(format!(
                "{n} has no JSON representation (NaN and Infinity are disallowed)"
            ))
        })?;
        return Ok(Value::Number(num));
    }
    if let Ok(string) = object.cast::<PyString>() {
        return string
            .to_str()
            .map(|text| Value::String(text.to_owned()))
            .map_err(|_| {
                ConvertFailure::value_error(
                    "string holds a lone surrogate, which has no UTF-8 form".to_owned(),
                )
            });
    }
    if let Ok(list) = object.cast::<PyList>() {
        let next_depth = deeper(depth, max_depth)?;
        if list.len() > max_array_len {
            return Err(ConvertFailure::resource_limit(
                "MAX_ARRAY_LENGTH_EXCEEDED",
                format!(
                    "array length ({}) exceeds maximum allowed {max_array_len}",
                    list.len()
                ),
            ));
        }
        let mut items = Vec::with_capacity(list.len());
        for (idx, item) in list.iter().enumerate() {
            items.push(
                convert_inner(&item, next_depth, max_depth, max_array_len)
                    .map_err(|failure| failure.at(Step::Index(idx)))?,
            );
        }
        return Ok(Value::Array(items));
    }
    if let Ok(dict) = object.cast::<PyDict>() {
        let next_depth = deeper(depth, max_depth)?;
        let mut map = Map::new();
        for (key, member) in dict.iter() {
            let Ok(key_py) = key.cast::<PyString>() else {
                return Err(ConvertFailure::type_error(format!(
                    "dict key must be str, not {}",
                    type_name(&key)
                )));
            };
            let Ok(key_str) = key_py.to_str() else {
                return Err(ConvertFailure::value_error(
                    "dict key holds a lone surrogate, which has no UTF-8 form".to_owned(),
                ));
            };
            let converted = convert_inner(&member, next_depth, max_depth, max_array_len)
                .map_err(|failure| failure.at(Step::Key(key_str.to_owned())))?;
            map.insert(key_str.to_owned(), converted);
        }
        return Ok(Value::Object(map));
    }
    Err(ConvertFailure::type_error(format!(
        "{} is not JSON-serializable (expected dict, list, str, int, float, bool, or None)",
        type_name(object)
    )))
}

fn deeper(depth: usize, max_depth: usize) -> Result<usize, ConvertFailure> {
    let next = depth + 1;
    if next > max_depth {
        Err(ConvertFailure::resource_limit(
            "MAX_NESTING_DEPTH_EXCEEDED",
            format!("JSON nesting depth exceeds maximum allowed {max_depth}"),
        ))
    } else {
        Ok(next)
    }
}

fn integer_to_number(integer: &Bound<'_, PyInt>) -> Result<Number, ConvertFailure> {
    if let Ok(i) = integer.extract::<i64>() {
        return Ok(Number::from(i));
    }
    if let Ok(u) = integer.extract::<u64>() {
        return Ok(Number::from(u));
    }
    let nearest: f64 = integer.extract().map_err(|_| {
        ConvertFailure::value_error(format!(
            "int {integer} exceeds exact JSON/IEEE-754 numeric bounds"
        ))
    })?;
    if nearest.is_finite()
        && PyAnyMethods::eq(integer.as_any(), nearest).unwrap_or(false)
        && let Some(num) = Number::from_f64(nearest)
    {
        return Ok(num);
    }
    Err(ConvertFailure::value_error(format!(
        "int {integer} exceeds 64-bit integer and exact IEEE-754 double precision"
    )))
}

fn type_name(object: &Bound<'_, PyAny>) -> String {
    let kind = object.get_type();
    kind.name()
        .map_or_else(|_| kind.to_string(), |name| name.to_string())
}

/// Converts a `serde_json::Value` into native Python objects (`dict`, `list`, `str`, `int`,
/// `float`, `bool`, `None`) preserving negative zero `-0.0`.
pub(crate) fn json_to_py<'py>(py: Python<'py>, value: Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Null => py.None().into_bound(py),
        Value::Bool(b) => PyBool::new(py, b).to_owned().into_any(),
        Value::String(s) => PyString::new(py, &s).into_any(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.into_pyobject(py)?.into_any()
            } else if let Some(u) = n.as_u64() {
                u.into_pyobject(py)?.into_any()
            } else if let Some(f) = n.as_f64() {
                let negative_zero = f == 0.0 && f.is_sign_negative();
                if f.fract() == 0.0 && f.abs() <= MAX_SAFE_INTEGER && !negative_zero {
                    #[allow(clippy::cast_possible_truncation)]
                    let int_val = f as i64;
                    int_val.into_pyobject(py)?.into_any()
                } else {
                    PyFloat::new(py, f).into_any()
                }
            } else {
                py.None().into_bound(py)
            }
        }
        Value::Array(items) => {
            let list = PyList::empty(py);
            for item in items {
                list.append(json_to_py(py, item)?)?;
            }
            list.into_any()
        }
        Value::Object(map) => {
            let dict = PyDict::new(py);
            for (k, v) in map {
                dict.set_item(k, json_to_py(py, v)?)?;
            }
            dict.into_any()
        }
    })
}
