//! The form in which the exclusion list compares texts: only letters and digits,
//! in lower case and without accents, with one form for letters that mean the
//! same, such as wide letters, ligatures and letters in circles.

use crate::{entities, json};
use std::cell::RefCell;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// What a character becomes. It depends on nothing around the character, so a
/// text can be compared in pieces.
fn of_char(c: char, out: &mut Vec<u8>) {
    if c.is_ascii() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase() as u8);
        }
        return;
    }
    let mut add = |c: char| out.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
    for part in std::iter::once(c).nfkd().flat_map(char::to_lowercase) {
        // Accents, and the marks that turn one Japanese letter into another.
        if part.is_alphanumeric() && !is_accent(part) {
            add(part);
        }
    }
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
        } else if b >= 0x80 || matches!(b, b'\\' | b'&' | b'%') {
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

/// Squeezes a whole record at once, with its field names and punctuation. An
/// error when it has an escape that only [`super::exclude`] resolves. The other
/// value says whether two backslashes in a row came before a letter. A text
/// inside of which escapes have different depths or kinds has more readings than [`Escapes`]
/// tells apart, so that is an error too.
fn record(text: &str, is_json: bool, escapes: Escapes, out: &mut Vec<u8>) -> Result<bool, ()> {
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
    let is_code = |at: usize| hex(at, 2).is_some() || bytes.get(at) == Some(&b'u') && hex(at + 1, 4).is_some();
    let (mut at, mut depth, mut doubled) = (0, None, false);
    loop {
        at += plain(&bytes[at..], out);
        let Some(b) = bytes.get(at) else { return Ok(doubled) };
        match b {
            b'&' if is_entity(at + 1) => return Err(()),
            b'%' if is_code(at + 1) => return Err(()),
            b'&' | b'%' => at += 1,
            b'\\' => {
                let run = bytes[at..].iter().take_while(|b| **b == b'\\').count();
                at += run;
                // A string with an escape that JSON does not have is compared as it is.
                let next = bytes.get(at).copied().unwrap_or(b' ');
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
                            Some(Some(c)) if c.is_ascii_alphanumeric() => return Err(()),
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
                let Some(c) = text[at..].chars().next() else { return Ok(doubled) };
                push(c, out);
                at += c.len_utf8();
            }
        }
    }
}

/// False when the exact comparison, which costs much more, cannot find any of
/// these words in the text or in a JSON record. True says nothing.
pub fn may_have(text: &str, is_json: bool, words: &[&memchr::memmem::Finder]) -> bool {
    thread_local! {
        static SPARE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }
    SPARE.with_borrow_mut(|out| {
        let mut has = |escapes| {
            out.clear();
            let doubled = record(text, is_json, escapes, out)?;
            if words.iter().any(|w| w.find(out).is_some()) { Err(()) } else { Ok(doubled) }
        };
        let first = has(Escapes::Drop);
        match first {
            Err(()) => true,
            Ok(false) if is_json => json::has_raw_control(text),
            Ok(_) => has(if is_json { Escapes::Json } else { Escapes::Keep }).is_err(),
        }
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
            ("İstanbul ẞ", "istanbulß"),
            ("か\u{3099} が", "かか"),
            ("и\u{306} й", "ии"),
            ("\u{1112}\u{1161}\u{11ab} 한", "\u{1112}\u{1161}\u{11ab}\u{1112}\u{1161}\u{11ab}"),
            ("𝐁𝐚𝐲", "bay"),
            ("—…\u{200b}", ""),
        ] {
            assert_eq!(squeeze(text), low, "{text}");
        }
    }
}
