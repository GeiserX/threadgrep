//! The form in which the exclusion list compares texts: only letters and digits,
//! in lower case and without accents, with one form for letters that mean the
//! same, such as wide letters, ligatures and letters in circles.

use crate::{entities, json};
use std::cell::RefCell;
use std::sync::LazyLock;
use unicode_normalization::{
    UnicodeNormalization,
    char::{canonical_combining_class, is_combining_mark},
};

/// What a character becomes. It depends on nothing around the character, so a
/// text can be compared in pieces.
fn of_char(c: char, out: &mut Vec<u8>) {
    if c.is_ascii() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase() as u8);
        }
        return;
    }
    let c = match c {
        // White letters on a black circle or square, for which Unicode names no plain one.
        '\u{1f150}'..='\u{1f169}' => char::from(b'a' + (c as u32 - 0x1f150) as u8),
        '\u{1f170}'..='\u{1f189}' => char::from(b'a' + (c as u32 - 0x1f170) as u8),
        c => c,
    };
    let mut add = |text: &str| out.extend(text.as_bytes());
    for part in std::iter::once(c).nfkd().flat_map(char::to_lowercase) {
        match part {
            // Capitals do not tell these from the letters on the right.
            'ς' => add("σ"),
            'ı' => add("i"),
            'ß' => add("ss"),
            'œ' => add("oe"),
            'æ' => add("ae"),
            // Accents, the marks that turn one Japanese letter into another, and all other
            // marks that can be stored in any order on one letter, such as Hebrew points.
            _ if part.is_alphanumeric()
                && !is_accent(part)
                && !is_blank(part)
                && canonical_combining_class(part) == 0 =>
            {
                add(part.encode_utf8(&mut [0; 4]))
            }
            _ => {}
        }
    }
}

/// Letters without a shape of their own: the fillers of Hangul, and the Arabic stroke that
/// makes a word longer.
pub fn is_blank(c: char) -> bool {
    matches!(c, '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}' | '\u{640}')
}

/// True for a character that begins an escape sequence of a terminal. [`crate::text::clean`]
/// removes the whole sequence, and its letters and digits with it.
pub fn is_terminal_escape(c: char) -> bool {
    matches!(c, '\u{1b}' | '\u{9b}' | '\u{9d}')
}

/// True for the three digits of one byte, as git and shells write it after a backslash.
pub fn is_octal(digits: &[u8]) -> bool {
    matches!(digits, [b'0'..=b'3', b'0'..=b'7', b'0'..=b'7'])
}

/// The same as `squeeze`, but only accents such as the one in `é` are left out. All
/// other marks count.
pub fn with_marks(text: &str) -> String {
    let counts = |c: &char| (c.is_alphanumeric() || is_combining_mark(*c)) && !matches!(c, '\u{300}'..='\u{36f}');
    text.nfkd().flat_map(char::to_lowercase).filter(counts).collect()
}

pub fn is_accent(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{3099}' | '\u{309a}')
}

/// The same for all characters of two or three bytes, looked up.
struct Table {
    bytes: Vec<u8>,
    ends: Vec<u32>,
}

static TABLE: LazyLock<Table> = LazyLock::new(|| {
    let mut table = Table { bytes: Vec::new(), ends: Vec::with_capacity(0x1_0000) };
    for code in 0..0x1_0000 {
        char::from_u32(code).into_iter().for_each(|c| of_char(c, &mut table.bytes));
        table.ends.push(table.bytes.len() as u32);
    }
    table
});

fn push(c: char, out: &mut Vec<u8>) {
    match u32::from(c) as usize {
        code @ 1..=0xffff => out.extend(&TABLE.bytes[TABLE.ends[code - 1] as usize..TABLE.ends[code] as usize]),
        _ => of_char(c, out),
    }
}

/// Drops the byte.
const NO: u8 = 0;
/// Needs a closer look.
const LOOK: u8 = 0xff;

const ASCII: [u8; 256] = {
    let mut table = [NO; 256];
    let mut i = 0;
    while i < 256 {
        let b = i as u8;
        if b.is_ascii_alphanumeric() {
            table[i] = b.to_ascii_lowercase();
        } else if b >= 0x80 || matches!(b, b'\\' | b'&' | b'%' | 0x1b) {
            table[i] = LOOK;
        }
        i += 1;
    }
    table
};

/// Squeezes bytes up to the first one that needs a closer look.
fn plain(bytes: &[u8], out: &mut Vec<u8>) -> usize {
    let mut at = 0;
    while at < bytes.len() {
        let mut block = [0u8; 256];
        let (mut n, mut stop) = (0, false);
        for b in &bytes[at..bytes.len().min(at + block.len())] {
            let low = ASCII[*b as usize];
            if low == LOOK {
                stop = true;
                break;
            }
            block[n] = low;
            n += usize::from(low != NO);
            at += 1;
        }
        out.extend(&block[..n]);
        if stop {
            break;
        }
    }
    at
}

pub fn squeeze(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    loop {
        at += plain(&text.as_bytes()[at..], &mut out);
        let Some(c) = text[at..].chars().next() else { break };
        push(c, &mut out);
        at += c.len_utf8();
    }
    // Only whole characters were added.
    String::from_utf8(out).unwrap_or_default()
}

/// How a letter after a backslash is read, as in `\n`.
#[derive(Clone, Copy, PartialEq)]
enum Escapes {
    /// It belongs to the escape, however many backslashes there are.
    Drop,
    /// As JSON does: two backslashes stand for one, and then it is a letter.
    Json,
    /// There are no escapes.
    Keep,
}

/// Where the `;` of an HTML entity is, in what follows the `&`. A number can
/// have any number of zeros in front.
pub fn entity_end(rest: &[u8]) -> Option<usize> {
    let end = rest.iter().position(|b| !b.is_ascii_alphanumeric() && *b != b'#')?;
    (end > 0 && rest[end] == b';').then_some(end)
}

/// True when an HTML entity's decoded text has no letters, digits or escape signs.
fn is_inert_entity(val: &str, after: Option<u8>) -> bool {
    if val == "\u{a0}" {
        return true;
    }
    if val == "&" {
        return after.is_none_or(|b| !b.is_ascii_alphanumeric() && !matches!(b, b'#' | b'\\' | b'%' | b'&'));
    }
    val.is_ascii() && val.bytes().all(|b| !b.is_ascii_alphanumeric() && !matches!(b, b'\\' | b'&' | b'%' | b'#' | b';'))
}

/// Squeezes a whole record at once, with its field names and punctuation. An
/// error when it has an escape that only [`super::exclude`] resolves. Returns
/// `(doubled_backslash, has_inert_code)` so [`may_have`] knows which alternate
/// readings must also be checked. A text inside of which escapes have different
/// depths or kinds, or that mixes inert HTML entities with `%XX` codes, goes to
/// the exact comparison.
fn record(
    text: &str,
    is_json: bool,
    escapes: Escapes,
    drop_codes: bool,
    out: &mut Vec<u8>,
) -> Result<(bool, bool), ()> {
    let bytes = text.as_bytes();
    let hex = |at: usize, len: usize| u32::from_str_radix(text.get(at..at + len)?, 16).ok();
    // The parts of an entity can have backslashes in front, which go away first. A
    // number and some names need no `;`.
    let is_entity = |at: usize| {
        let mut rest = bytes[at..].iter().filter(|b| **b != b'\\').peekable();
        rest.peek() == Some(&&b'#')
            || rest.find(|b| !b.is_ascii_alphanumeric() && **b != b'#') == Some(&b';')
            || text.get(at..).is_some_and(|rest| entities::open(rest).is_some())
    };
    let (mut at, mut depth, mut doubled, mut saw_entity, mut saw_percent) = (0, None, false, false, false);
    loop {
        at += plain(&bytes[at..], out);
        let Some(b) = bytes.get(at) else { return Ok((doubled, saw_entity || saw_percent)) };
        match b {
            b'&' => {
                if let Some(end) = entity_end(&bytes[at + 1..])
                    && let Ok(name) = std::str::from_utf8(&bytes[at + 1..at + 1 + end])
                    && !name.starts_with('#')
                    && let Some(val) = entities::named(name)
                    && is_inert_entity(val, bytes.get(at + 2 + end).copied())
                {
                    if saw_percent {
                        return Err(());
                    }
                    saw_entity = true;
                    if drop_codes {
                        at += 2 + end;
                    } else {
                        at += 1;
                    }
                } else if is_entity(at + 1) {
                    return Err(());
                } else {
                    at += 1;
                }
            }
            b'%' => {
                if let Some(code) = hex(at + 1, 2) {
                    let c = code as u8;
                    if code < 0x80
                        && c != 0x1b
                        && !c.is_ascii_alphanumeric()
                        && !matches!(c, b'\\' | b'&' | b'%' | b'#' | b';')
                    {
                        if saw_entity {
                            return Err(());
                        }
                        saw_percent = true;
                        if drop_codes {
                            at += 3;
                        } else {
                            at += 1;
                        }
                    } else {
                        return Err(());
                    }
                } else if bytes.get(at + 1) == Some(&b'u') && hex(at + 2, 4).is_some() {
                    return Err(());
                } else {
                    at += 1;
                }
            }
            b'\\' => {
                let run = bytes[at..].iter().take_while(|b| **b == b'\\').count();
                at += run;
                // A string with an escape that JSON does not have is compared as it is.
                let next = bytes.get(at).copied().unwrap_or(b' ');
                // Forms that only `exclude::bytes_read` resolves.
                let is_octal = bytes.get(at..at + 3).is_some_and(is_octal);
                let is_long =
                    next == b'u' && bytes.get(at + 1) == Some(&b'{') || next == b'U' && hex(at + 1, 8).is_some();
                if is_octal || is_long || next == b'x' && hex(at + 1, 2).is_some_and(|code| code >= 0x80) {
                    return Err(());
                }
                let is_valid = b"\"/bfnrt".contains(&next) || next == b'u' && hex(at + 1, 4).is_some();
                if is_json && run % 2 == 1 && !is_valid {
                    return Err(());
                }
                let (len, char) = match bytes.get(at) {
                    Some(b'n' | b't' | b'r' | b'b' | b'f') => (1, ' '),
                    Some(code @ (b'u' | b'x')) => {
                        let len = if *code == b'u' { 4 } else { 2 };
                        match hex(at + 1, len).map(char::from_u32) {
                            // Half of a character, or one that can be a part of
                            // the next escape.
                            Some(None | Some('\\' | '&' | '%' | '#' | ';')) => return Err(()),
                            Some(Some(c)) if c.is_ascii_alphanumeric() || is_terminal_escape(c) => return Err(()),
                            Some(Some(c)) => (len + 1, c),
                            None => continue,
                        }
                    }
                    _ => continue,
                };
                doubled |= run > 1;
                // JSON itself takes away one level.
                let inside = if is_json { run / 2 } else { run };
                let kind = (inside, len > 1);
                if inside > 0 && *depth.get_or_insert(kind) != kind {
                    return Err(());
                }
                let is_escape = match escapes {
                    Escapes::Drop => true,
                    // JSON has no `\x`.
                    Escapes::Json => run % 2 == 1 && len != 3,
                    Escapes::Keep => false,
                };
                if is_escape {
                    push(char, out);
                    at += len;
                }
            }
            _ => {
                let Some(c) = text[at..].chars().next() else { return Ok((doubled, saw_entity || saw_percent)) };
                if is_terminal_escape(c) {
                    return Err(());
                }
                push(c, out);
                at += c.len_utf8();
            }
        }
    }
}

/// False when the exact comparison, which costs much more, cannot find any of
/// the rules' words or needles in the text or in a JSON record. True says nothing.
pub fn may_have(text: &str, is_json: bool, matches: impl Fn(&str) -> bool) -> bool {
    thread_local! {
        static SPARE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }
    SPARE.with_borrow_mut(|out| {
        if is_json && json::has_raw_control(text) {
            return true;
        }
        let mut has = |escapes, drop_codes| {
            out.clear();
            let flags = record(text, is_json, escapes, drop_codes, out)?;
            let matched = std::str::from_utf8(out).map_or(true, &matches);
            if matched { Err(()) } else { Ok(flags) }
        };
        let Ok((doubled, coded)) = has(Escapes::Drop, true) else { return true };
        let other = if is_json { Escapes::Json } else { Escapes::Keep };
        let need_other = !is_json || doubled;
        if need_other && has(other, true).is_err() {
            return true;
        }
        if coded {
            if has(Escapes::Drop, false).is_err() {
                return true;
            }
            if need_other && has(other, false).is_err() {
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_that_mean_the_same_become_one() {
        for (text, low) in [
            ("Júniper-Bay 7", "juniperbay7"),
            ("Ｊｕｎｉｐｅｒ", "juniper"),
            ("ﬁn Ⓑay", "finbay"),
            ("İstanbul ẞ", "istanbulss"),
            ("ΟΔΥΣΣΕΎΣ", "οδυσσευσ"),
            ("Οδυσσεύς", "οδυσσευσ"),
            ("IŞIKLAR ışıklar", "isiklarisiklar"),
            ("Cœur Æther", "coeuraether"),
            ("🅑🅐🅨 🅱🅰🆈", "baybay"),
            ("a\u{3164}b\u{640}c", "abc"),
            ("か\u{3099} が", "かか"),
            ("и\u{306} й", "ии"),
            ("\u{1112}\u{1161}\u{11ab} 한", "\u{1112}\u{1161}\u{11ab}\u{1112}\u{1161}\u{11ab}"),
            ("𝐁𝐚𝐲", "bay"),
            ("—…\u{200b}", ""),
        ] {
            assert_eq!(squeeze(text), low, "{text}");
        }
    }

    proptest::proptest! {
        /// All ways to store the same text have one squeezed form.
        #[test]
        fn the_order_and_the_form_of_marks_do_not_matter(
            s in "([a-cé한\u{5e9}\u{fb2a}\u{628}\u{e1b}]|[\u{301}\u{323}\u{338}\u{5b0}\u{5b7}\u{5bc}\u{64e}\u{651}\u{e38}\u{e48}\u{94d}\u{3099}]|\\PC){0,12}"
        ) {
            let forms = [s.nfc().collect::<String>(), s.nfd().collect(), s.nfkc().collect(), s.nfkd().collect()];
            for form in forms {
                proptest::prop_assert_eq!(squeeze(&form), squeeze(&s));
            }
        }
    }
}
