use serde_json::Value;

static NULL: Value = Value::Null;

/// Short reads of loosely typed JSON from the server: a missing or mistyped
/// field reads as empty instead of an error.
pub trait ValueExt {
    /// Field `key`, or `null`.
    fn at(&self, key: &str) -> &Value;
    /// Text field, or `""`.
    fn str(&self, key: &str) -> &str;
    fn opt_str(&self, key: &str) -> Option<&str>;
    fn i64(&self, key: &str) -> Option<i64>;
    fn f64(&self, key: &str) -> Option<f64>;
    fn bool(&self, key: &str) -> bool;
    /// Array field, or an empty slice.
    fn list(&self, key: &str) -> &[Value];
    /// Truthiness as in Python: `null`, `false`, `0`, `""`, `[]` and `{}` are false.
    fn truthy(&self) -> bool;
}

impl ValueExt for Value {
    fn at(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }

    fn str(&self, key: &str) -> &str {
        self.opt_str(key).unwrap_or("")
    }

    fn opt_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    fn i64(&self, key: &str) -> Option<i64> {
        let value = self.get(key)?;
        value
            .as_i64()
            .or_else(|| value.as_f64().map(|number| number as i64))
    }

    fn f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }

    fn bool(&self, key: &str) -> bool {
        self.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    fn list(&self, key: &str) -> &[Value] {
        self.get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
            Value::String(text) => !text.is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(fields) => !fields.is_empty(),
        }
    }
}

// Retained widgets and pending settings must not keep caller reservations.
// Move strings and arrays and rebuild objects in iteration order, including keys.
pub(crate) fn tight_string(text: String) -> Value {
    Value::String(text.into_boxed_str().into_string())
}

pub(crate) fn compact(value: Value) -> Value {
    match value {
        Value::String(text) => tight_string(text),
        Value::Array(items) => {
            let mut items = items.into_boxed_slice();
            for item in &mut *items {
                *item = compact(item.take());
            }
            Value::Array(items.into_vec())
        }
        Value::Object(fields) => {
            let mut out = serde_json::Map::with_capacity(fields.len());
            for (key, value) in fields {
                out.insert(key.into_boxed_str().into_string(), compact(value));
            }
            Value::Object(out)
        }
        scalar => scalar,
    }
}

// Count encoded bytes without allocating a copy. The callers own the
// admission thresholds, byte offsets and diagnostics for their domains.
pub(crate) struct EncodedByteBudget {
    bytes: usize,
    limit: usize,
    message: &'static str,
}

impl EncodedByteBudget {
    pub(crate) fn new(bytes: usize, limit: usize, message: &'static str) -> Self {
        Self {
            bytes,
            limit,
            message,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    // Cached byte counts and freshly serialized chunks share the same admission rule.
    pub(crate) fn charge(&mut self, len: usize) -> Result<(), &'static str> {
        self.bytes = self
            .bytes
            .checked_add(len)
            .filter(|bytes| *bytes <= self.limit)
            .ok_or(self.message)?;
        Ok(())
    }
}

#[cfg(feature = "http-api")]
impl std::fmt::Write for EncodedByteBudget {
    fn write_str(&mut self, input: &str) -> std::fmt::Result {
        self.charge(input.len()).map_err(|_| std::fmt::Error)
    }
}

impl std::io::Write for EncodedByteBudget {
    fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
        self.charge(input.len()).map_err(std::io::Error::other)?;
        Ok(input.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
