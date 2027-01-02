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

/// True for a value that is there and is no text.
pub fn is_odd(raw: Raw) -> bool {
    raw.is_some() && cow(raw).is_none()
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
    memchr::memmem::find(bytes, b"\\u")?;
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

/// Calls `each` with the place of every string in a JSON document, quotes
/// included, and with whether it is a field name and whether it has escapes.
/// False when this is not JSON. `each` may have been called by then.
fn strings(json: &str, each: &mut dyn FnMut(std::ops::Range<usize>, bool, bool)) -> bool {
    /// Only punctuation, numbers and the three words can be outside a string. A
    /// plain text can start with a bracket too.
    fn is_outside(text: &[u8]) -> bool {
        text.split(|b| b.is_ascii_whitespace() || b"{}[],:".contains(b)).all(|word| {
            matches!(word, b"" | b"true" | b"false" | b"null")
                || matches!(word[0], b'-' | b'0'..=b'9') && word.iter().all(|b| b"+-.eE0123456789".contains(b))
        })
    }
    let bytes = json.as_bytes();
    if !matches!(json.trim_start().as_bytes().first(), Some(b'{' | b'[' | b'"')) {
        return false;
    }
    let mut at = 0;
    while let Some(start) = memchr::memchr(b'"', &bytes[at..]).map(|i| at + i) {
        if !is_outside(&bytes[at..start]) {
            return false;
        }
        let mut end = start + 1;
        let mut escapes = false;
        loop {
            match memchr::memchr2(b'"', b'\\', &bytes[end..]).map(|i| end + i) {
                Some(i) if bytes[i] == b'"' => {
                    end = i + 1;
                    break;
                }
                // The character after the backslash can be a quote.
                Some(i) if i + 2 <= bytes.len() => (end, escapes) = (i + 2, true),
                _ => return false,
            }
        }
        at = end;
        let is_name = bytes[at..].iter().find(|b| !b.is_ascii_whitespace()) == Some(&b':');
        each(start..end, is_name, escapes);
    }
    is_outside(&bytes[at..])
}

/// True when a string with escapes also holds a character that JSON does not allow
/// there, such as a line break. [`texts`] then passes it on with its escapes.
pub fn has_raw_control(json: &str) -> bool {
    let is_control = |b: u8| b < b' ';
    // Without a branch, because nearly every record has none.
    let any = json.bytes().fold(false, |any, b| any | is_control(b));
    let mut found = false;
    any && {
        strings(json, &mut |place, _, escapes| found |= escapes && json[place].bytes().any(is_control));
        found
    }
}

/// True when the texts in it are all inside its strings.
pub fn is_json(text: &str) -> bool {
    strings(text, &mut |_, _, _| {})
}

/// False when a part of the document is missing or damaged.
pub fn is_whole(text: &str) -> bool {
    parse::<serde::de::IgnoredAny>(text).is_some()
}

/// The id of the message that a record is about.
pub fn message_id(record: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct About<'a> {
        #[serde(borrow)]
        message_id: Raw<'a>,
    }
    memchr::memmem::find(record.as_bytes(), b"\"messageId\"")?;
    string(serde_json::from_str::<About>(record).ok()?.message_id)
}

/// Passes on every text in a JSON document, at any depth. A field name counts
/// when it is more than a name. `each` also gets the name of the field that a text is
/// in. False when this is not JSON.
pub fn texts(json: &str, each: &mut dyn FnMut(&str, &str)) -> bool {
    let mut field = "";
    strings(json, &mut |place, is_name, escapes| {
        let inner = &json[place.start + 1..place.end - 1];
        let of = if is_name { std::mem::replace(&mut field, inner) } else { field };
        if is_name && inner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return;
        }
        match escapes.then(|| parse::<String>(&json[place])).flatten() {
            Some(text) => each(of, &text),
            None => each(of, inner),
        }
    })
}

/// The same as [`String::from_utf8_lossy`]. That one looks at every byte alone, which was a
/// quarter of the time of a search. Nearly every record is valid, and that is quick to see.
pub fn lossy(bytes: &[u8]) -> Cow<'_, str> {
    std::str::from_utf8(bytes).map_or_else(|_| String::from_utf8_lossy(bytes), Cow::Borrowed)
}

/// Parses one record. Bytes that are not UTF-8 are replaced, not refused.
pub fn with_record<T>(bytes: &[u8], read: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = lossy(bytes);
    match repaired(&text) {
        Some(text) => read(&text),
        None => read(&text),
    }
}

/// A whole file as text, with everything replaced that JSON cannot hold.
pub fn text_of(bytes: Vec<u8>) -> String {
    let text = String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    if let Some(rest) = text.strip_prefix('\u{feff}') {
        repaired(rest).unwrap_or_else(|| rest.to_owned())
    } else {
        repaired(&text).unwrap_or(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_that_are_no_text_are_replaced_as_before() {
        for bytes in [&b"plain"[..], "caf\u{e9} \u{1f642}".as_bytes(), b"a\xff\xfeb", b"cut \xe6\xa4", b""] {
            assert_eq!(lossy(bytes), String::from_utf8_lossy(bytes));
        }
        assert!(matches!(lossy(b"plain"), Cow::Borrowed(_)));
    }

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
    fn leading_utf8_bom_is_ignored() {
        let bom_obj = "\u{feff}{\"a\":1}";
        assert_eq!(
            serde_json::from_str::<Value>(&text_of(bom_obj.as_bytes().to_vec())).ok(),
            Some(serde_json::json!({"a": 1}))
        );
        assert_eq!(
            with_record(bom_obj.as_bytes(), |t| serde_json::from_str::<Value>(t).ok()),
            Some(serde_json::json!({"a": 1}))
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
