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
    parse::<String>(text).map(Cow::Owned)
}

pub fn flag(raw: Raw) -> bool {
    raw.is_some_and(|r| r.get() == "true")
}

pub fn value(raw: Raw) -> Option<Value> {
    parse(raw?.get())
}

fn parse<T: serde::de::DeserializeOwned>(text: &str) -> Option<T> {
    serde_json::from_str(text).ok().or_else(|| serde_json::from_str(&repaired(text)?).ok())
}

/// JavaScript writes half of an emoji as a lone `\ud83d` when it cuts a text
/// there. serde_json refuses that, so the half becomes a replacement mark.
/// `None` when there is nothing to repair.
pub fn repaired(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if memchr::memmem::find(bytes, b"\\ud").is_none() && memchr::memmem::find(bytes, b"\\uD").is_none() {
        return None;
    }
    // The code of an escape such as \ud83d at this place.
    let code = |at: usize| {
        let hex = bytes.get(at..at + 6)?.strip_prefix(b"\\u")?;
        u16::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
    };
    let mut out = String::new();
    let (mut from, mut at) = (0, 0);
    while let Some(next) = memchr::memchr(b'\\', &bytes[at..]) {
        at += next;
        match code(at) {
            Some(0xd800..=0xdbff) if matches!(code(at + 6), Some(0xdc00..=0xdfff)) => at += 12,
            Some(0xd800..=0xdfff) => {
                out.push_str(&text[from..at]);
                out.push_str("\\ufffd");
                at += 6;
                from = at;
            }
            // The character after the backslash can be a backslash too.
            _ => at = (at + 2).min(bytes.len()),
        }
    }
    (from > 0).then(|| out + &text[from..])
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
    let text = String::from_utf8_lossy(bytes);
    match repaired(&text) {
        Some(text) => read(&text),
        None => read(&text),
    }
}

/// A whole file as text, with everything replaced that JSON cannot hold.
pub fn text_of(bytes: Vec<u8>) -> String {
    let text = String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    repaired(&text).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_an_emoji_does_not_lose_the_text() {
        let raw = |text: &'static str| cow(Some(serde_json::from_str(text).unwrap())).unwrap().into_owned();
        assert_eq!(raw(r#""a \ud83d""#), "a \u{fffd}");
        assert_eq!(raw(r#""\udE00 b\n""#), "\u{fffd} b\n");
        assert_eq!(raw(r#""\ud83d\ud83d\ude00""#), "\u{fffd}😀");
        assert_eq!(raw(r#""\ud83d\ude00 \\ud83d""#), "😀 \\ud83d");
        assert_eq!(repaired(r#""\\ud83d \ud83d\ude00""#), None);
        assert_eq!(
            with_record(br#"["\ud83dx"]"#, |t| serde_json::from_str::<Value>(t).ok()),
            Some(serde_json::json!(["\u{fffd}x"]))
        );
    }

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
