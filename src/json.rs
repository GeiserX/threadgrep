//! Forgiving access to JSON whose shape is not ours. A field with an unexpected
//! type reads as missing and never fails the record around it.

use serde_json::Value;
use serde_json::value::RawValue;
use std::borrow::Cow;

/// A record split into its fields without parsing them, so that a large field
/// nobody asks for costs one skip and no memory.
pub type Raw<'a> = Option<&'a RawValue>;

pub fn string(raw: Raw) -> Option<String> {
    cow(raw).map(Cow::into_owned)
}

pub fn cow(raw: Raw<'_>) -> Option<Cow<'_, str>> {
    let text = raw?.get();
    // The common case has no escapes and needs no copy.
    if let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"'))
        && memchr::memchr(b'\\', inner.as_bytes()).is_none()
    {
        return Some(Cow::Borrowed(inner));
    }
    serde_json::from_str::<String>(text).ok().map(Cow::Owned)
}

pub fn flag(raw: Raw) -> bool {
    raw.is_some_and(|r| r.get() == "true")
}

pub fn value(raw: Raw) -> Option<Value> {
    serde_json::from_str(raw?.get()).ok()
}

pub fn list(raw: Raw<'_>) -> Vec<&RawValue> {
    raw.and_then(|r| serde_json::from_str(r.get()).ok()).unwrap_or_default()
}

/// Reads an ISO timestamp or a number in any common epoch unit.
pub fn time(raw: Raw) -> Option<i64> {
    let text = raw?.get();
    if text.starts_with('"') {
        return crate::time::parse(&cow(raw)?);
    }
    crate::time::from_epoch(text.parse().ok()?)
}

/// The same as [`time`], for an already parsed value.
pub fn value_time(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::String(s) => crate::time::parse(s),
        Value::Number(n) => crate::time::from_epoch(n.as_f64()?),
        _ => None,
    }
}

/// Parses one record. Bytes that are not UTF-8 are replaced, not refused.
pub fn with_record<T>(bytes: &[u8], read: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    match std::str::from_utf8(bytes) {
        Ok(text) => read(text),
        Err(_) => read(&String::from_utf8_lossy(bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_types_read_as_missing() {
        let raw: Vec<&RawValue> = serde_json::from_str(r#"["a","a\nb",7,null,true,"2030-01-01",1893456000]"#).unwrap();
        assert_eq!(string(Some(raw[0])).as_deref(), Some("a"));
        assert_eq!(string(Some(raw[1])).as_deref(), Some("a\nb"));
        assert_eq!(string(Some(raw[2])), None);
        assert!(!flag(Some(raw[0])) && flag(Some(raw[4])));
        assert_eq!(time(Some(raw[5])), time(Some(raw[6])));
        assert_eq!(time(Some(raw[3])), None);
        assert!(list(Some(raw[2])).is_empty());
    }
}
