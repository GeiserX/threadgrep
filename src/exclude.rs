//! The exclusion list of `threadgrep serve`: conversations and messages that no
//! caller may see.
//!
//! When something cannot be decided, it is left out. Matching ignores case,
//! accents, spacing and punctuation.

use crate::context::Env;
use crate::entities;
use crate::model::{Conversation, Message, Role};
use crate::needles::needles;
use crate::policy::resolve;
use crate::squeeze::{entity_end, is_accent, may_have, squeeze, with_marks};
use crate::{glob, json, text};
use memchr::memmem::Finder;
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use regex_automata::Input;
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use unicode_normalization::UnicodeNormalization;

const MAX_GIT_CONFIG: u64 = 1 << 20;
/// In how many ways a text can be read. A link that went through several tools has a
/// few levels of escapes. A text with more than this counts as hidden.
const MAX_READINGS: usize = 64;
const PATTERN_SIZE: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Hide {
    #[default]
    Conversation,
    Messages,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct File {
    folders: Vec<String>,
    titles: Vec<String>,
    roots: Vec<String>,
    terms: Vec<TermsSection>,
    hidden_text: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TermsSection {
    #[serde(default)]
    words: Vec<String>,
    #[serde(default)]
    patterns: Vec<String>,
    #[serde(default)]
    hide: Hide,
    #[serde(default)]
    whole_words: bool,
    folders: Option<Vec<String>>,
    #[serde(default)]
    except_folders: Vec<String>,
}

pub fn is_folder(field: &str) -> bool {
    FOLDER_FIELDS.contains(&field)
}

/// What a stored record belongs to. A rule with `hide = "messages"` must know
/// which message to hide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot<'a> {
    /// The line of a text file. It holds a message, or something that was
    /// recorded between two messages.
    Line(u64),
    /// The message with this key.
    Message(&'a str),
    /// The conversation as a whole, or nobody knows which message.
    Whole,
    /// A fact about the conversation as a whole. That a message has the same text
    /// says nothing about it.
    About,
    /// The folder of the conversation, in a field of its own.
    Folder,
    /// A line in which the field with this name holds the folder.
    LineIn(u64, &'a str),
    /// Something that is never shown, or whose text is all in the messages.
    Aside,
}

/// Fields in which the tools keep the folder of a conversation. The rules look at a
/// folder by itself, so it takes away no message. The same text elsewhere does.
const FOLDER_FIELDS: [&str; 17] = [
    "cwd",
    "cwdOnTaskInitialization",
    "directories",
    "directory",
    "folder",
    "folder_paths",
    "originCwd",
    "root",
    "workdir",
    "workingDirectory",
    "working_dir",
    "workspace",
    "workspaceDirectory",
    "workspaceRoot",
    "workspace_root",
    "worktree",
    "worktree_path",
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Line(u64),
    Message(String),
    Whole,
    About,
}

impl File {
    /// The error of the reader would quote the line.
    fn parse(text: &str) -> Result<Self, String> {
        let file: Self = toml::from_str(text).map_err(|e| {
            let line =
                e.span().map(|s| text.as_bytes()[..s.start.min(text.len())].iter().filter(|b| **b == b'\n').count());
            let what =
                e.message().split(['`', '"', '\'']).next().unwrap_or_default().trim().trim_end_matches([':', ',']);
            format!("line {}: {what}", line.unwrap_or_default() + 1)
        })?;
        if file.folders.is_empty() && file.titles.is_empty() && file.roots.is_empty() && file.terms.is_empty() {
            return Err("the exclusion list has no rule. Remove the setting if nothing is to be left out".into());
        }
        Ok(file)
    }
}

/// The rules that have a word in some record of a conversation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heard {
    /// Rules that hide the conversation.
    whole: BTreeSet<usize>,
    /// Rules that hide messages, each with the place, the text, and whether the text is
    /// from a field for a folder.
    parts: BTreeSet<(usize, Place, String, bool)>,
    /// Lines that only give the conversation a title.
    titles: BTreeSet<u64>,
    /// A text has too many levels of escapes to know what it says.
    is_unclear: bool,
}

impl Heard {
    pub fn add(&mut self, other: Heard) {
        self.whole.extend(other.whole);
        self.parts.extend(other.parts);
        self.titles.extend(other.titles);
        self.is_unclear |= other.is_unclear;
    }

    /// Whether a rule has a word here that it did not have before.
    pub fn is_more_than(&self, before: &Heard) -> bool {
        !self.whole.is_subset(&before.whole)
            || !self.parts.is_subset(&before.parts)
            || self.is_unclear && !before.is_unclear
    }

    pub fn title_at(&mut self, line: u64) {
        self.titles.insert(line);
    }

    /// The same for a file whose messages are not those of the conversation.
    pub fn as_whole(self) -> Self {
        let parts = self.parts.into_iter().map(|(rule, _, text, _)| (rule, Place::About, text, false)).collect();
        Self { parts, titles: BTreeSet::new(), ..self }
    }

    pub fn is_empty(&self) -> bool {
        self.whole.is_empty() && self.parts.is_empty() && !self.is_unclear
    }
}

/// Which escapes to resolve.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    /// Those that begin with a backslash and stand for one character.
    Backslashes,
    /// Of those, only the ones with a number, also right after a backslash.
    Numbers,
    /// `%4A`, as in a link.
    Links,
    /// HTML entities, by number or by name.
    Entities,
    /// The last two at once.
    Codes,
    /// Entities, and `&amp` without `;`, which can begin another one.
    Ands,
    /// All entities that need no `;`. A link can have such a name too, as in
    /// `?a=1&copy=2`.
    Open,
    /// Those that only become a space: unknown names in HTML, and letters after a
    /// backslash. Such a letter can also be a part of the text, as in `C:\new`.
    Spaces { names: bool, letters: bool },
}

/// The character of an entity by number without `;`, from its `#` on. One below 32 can
/// be the start of a number whose next digits are escaped themselves. So it waits, and
/// is a space in the end.
fn open_number(rest: &str) -> Option<(usize, char)> {
    let number = rest.strip_prefix('#')?;
    let is_hex = number.starts_with(['x', 'X']);
    let digits = &number[usize::from(is_hex)..];
    let is_digit = |b: &u8| if is_hex { b.is_ascii_hexdigit() } else { b.is_ascii_digit() };
    let len = digits.bytes().take_while(is_digit).count();
    let code = u32::from_str_radix(&digits[..len], if is_hex { 16 } else { 10 }).ok()?;
    Some((1 + usize::from(is_hex) + len, char::from_u32(code)?))
}

/// The length of the escape at the start of a text, and what it stands for.
fn escape(text: &str, step: Step) -> Option<(usize, Cow<'static, str>)> {
    let hex = |digits: Option<&str>| u32::from_str_radix(digits?, 16).ok();
    let one = |len: usize, c: char| Some((len, Cow::Owned(c.into())));
    let space = |len: usize| Some((len, Cow::Borrowed(" ")));
    let rest = &text[1..];
    match (text.as_bytes()[0], step) {
        (b'&', Step::Ands | Step::Open) => escape(text, Step::Entities).or_else(|| {
            if rest.starts_with('#') {
                let (len, c) = open_number(rest).filter(|(_, c)| step == Step::Open && *c >= ' ')?;
                return one(len + 1, c);
            }
            let (len, text) = entities::open(rest).filter(|(_, text)| step == Step::Open || *text == "&")?;
            Some((len + 1, Cow::Borrowed(text)))
        }),
        (b'&', Step::Entities | Step::Codes | Step::Spaces { names: true, .. }) => {
            let is_exact = !matches!(step, Step::Spaces { .. });
            let Some(end) = entity_end(rest.as_bytes()) else {
                return open_number(rest).filter(|(_, c)| !is_exact && *c < ' ').and_then(|(len, _)| space(len + 1));
            };
            let (name, len) = (&rest[..end], end + 2);
            if let Some(number) = name.strip_prefix('#') {
                let digits = number.strip_prefix(['x', 'X']);
                let code = digits.map_or_else(|| number.parse().ok(), |h| hex(Some(h)));
                return one(len, char::from_u32(code?).filter(|_| is_exact)?);
            }
            match entities::named(name) {
                Some(text) => is_exact.then_some((len, Cow::Borrowed(text))),
                None if is_exact || name.contains('#') => None,
                None => space(len),
            }
        }
        // Old scripts write `%u0020`.
        (b'%', Step::Links | Step::Codes) if rest.starts_with('u') => one(6, char::from_u32(hex(rest.get(1..5))?)?),
        (b'%', Step::Links | Step::Codes) => {
            // Letters outside ASCII take several of these.
            let (mut bytes, mut len) = (vec![hex(rest.get(..2))? as u8], 3);
            while std::str::from_utf8(&bytes).is_err() && bytes.len() < 4 {
                bytes.push(hex(text[len..].strip_prefix('%')?.get(..2))? as u8);
                len += 3;
            }
            one(len, std::str::from_utf8(&bytes).ok()?.chars().next()?)
        }
        (b'\\', Step::Spaces { letters: true, .. }) if rest.starts_with(['n', 't', 'r', 'b', 'f']) => space(2),
        (b'\\', Step::Backslashes | Step::Numbers) => match *rest.as_bytes().first()? {
            // A second backslash too.
            c if c.is_ascii_punctuation() && step == Step::Backslashes => one(2, c.into()),
            b'x' => one(4, char::from_u32(hex(rest.get(1..3))?)?),
            b'u' => {
                let code = hex(rest.get(1..5))?;
                if let Some(c) = char::from_u32(code) {
                    return one(6, c);
                }
                // The first half of a character. The other half is the next escape,
                // which can have more backslashes.
                let next = rest.get(5..)?;
                let other = next.trim_start_matches('\\');
                let low = hex(other.strip_prefix('u')?.get(..4)).filter(|_| other.len() < next.len())?;
                one(6 + next.len() - other.len() + 5, char::decode_utf16([code as u16, low as u16]).next()?.ok()?)
            }
            _ => None,
        },
        _ => None,
    }
}

/// The places where an escape can start.
fn next_sign(text: &str, from: usize) -> Option<usize> {
    memchr::memchr3(b'&', b'%', b'\\', &text.as_bytes()[from..]).map(|at| from + at)
}

/// The text with one level of its escapes resolved. `None` when there are none.
fn unescaped(text: &str, step: Step) -> Option<String> {
    let mut out = String::new();
    let (mut from, mut at) = (0, 0);
    while let Some(next) = next_sign(text, at) {
        at = next + 1;
        if let Some((len, piece)) = escape(&text[next..], step) {
            out.push_str(&text[from..next]);
            out.push_str(&piece);
            at = next + len;
            from = at;
        }
    }
    (from > 0).then(|| out + &text[from..])
}

/// How far the start of a text can belong to one escape, without what is escaped itself.
fn body(text: &[u8]) -> usize {
    let is_hex = |b: &u8| b.is_ascii_hexdigit();
    let (skip, most) = match text {
        [b'&', rest @ ..] => {
            return 1 + rest.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'#').count();
        }
        [_, b'u', ..] => (2, 4),
        [b'\\', b'x', ..] | [b'%', ..] => (usize::from(text[0] == b'\\') + 1, 2),
        _ => return 1,
    };
    skip + text[skip..].iter().take(most).take_while(|b| is_hex(b)).count()
}

/// True unless it is sure that the order in which the kinds of escapes are resolved does
/// not matter. It is sure when there is only one kind, or when these two hold:
///
/// - No escape stands for the sign of another one. One with parts that are escaped
///   themselves can stand for anything, as in `%7&#53;`.
/// - No backslash is right before another escape. `\%75` can be `u` with a useless
///   backslash, or the backslash belongs to what is below, as in `\u004a`.
///
/// Two are never sure: two backslashes before a number, because `\\x75` can begin with the
/// second, and `&#..` or `&amp` without a `;`, which can also be escaped itself.
fn is_ambiguous(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut kinds, mut has_sign, mut end) = ([false; 3], false, bytes.len());
    // From the end, because an escape is open when the next one is in it. This is the
    // place of the next one, and whether it is a backslash with a number.
    let mut last: Option<(usize, bool)> = None;
    while let Some(at) = memchr::memrchr3(b'&', b'%', b'\\', &bytes[..end]) {
        end = at;
        let (here, kind) = (&text[at..], bytes[at]);
        let is_next = |place: usize| last.is_some_and(|(next, _)| next == place);
        let is_raw = kind == b'\\';
        let (class, step) = match kind {
            b'%' => (0, Step::Links),
            b'&' => (1, Step::Open),
            _ => (2, Step::Backslashes),
        };
        let found = escape(here, step);
        // Other names without `;` stand for no sign, so they can wait.
        let is_no_end = kind == b'&'
            && found.as_ref().is_some_and(|(_, piece)| here.starts_with("&#") || piece == "&")
            && escape(here, Step::Entities).is_none();
        let is_open = found.is_none() && is_next(at + body(&bytes[at..]));
        if found.is_none() && !is_open {
            continue;
        }
        let (len, piece) = found.unwrap_or_default();
        let is_short = is_raw && len == 2;
        let is_number = is_raw && !is_short;
        has_sign |= is_open || len > 2 && matches!(&*piece, "\\" | "%" | "&");
        kinds[class] = true;
        let after = at + if is_short { 1 } else { len };
        if is_no_end
            || has_sign && kinds.iter().filter(|k| **k).count() > 1
            || is_short && last == Some((at + 1, true))
            || (is_short || piece == "\\")
                && is_next(after)
                && (bytes[after] != kind || !is_raw && bytes[after] == b'\\')
        {
            return true;
        }
        last = Some((at, is_number));
    }
    false
}

/// Calls `each` with the text as it is, and with every text that comes out when its
/// escapes are resolved one level at a time, until nothing changes or `each`
/// returns false. The levels can be of different kinds. Backslashes go first,
/// because one that stays would come between the parts of the escape below. Where
/// that is not sure, each order is followed. What can take a letter away comes
/// last. False when there are too many texts.
///
/// The other value for `each` is true when the letters and digits are those of the
/// text just before.
fn readings(text: &str, each: &mut dyn FnMut(&str, bool) -> bool) -> bool {
    let mut open = vec![(Cow::Borrowed(text), false)];
    let mut seen: Vec<Cow<str>> = Vec::new();
    while let Some((at, is_same)) = open.pop() {
        if seen.contains(&at) {
            continue;
        }
        if seen.len() == MAX_READINGS {
            return false;
        }
        if !each(&at, is_same) {
            return true;
        }
        // Each level makes the text shorter.
        let level = |step| unescaped(&at, step).map(|text| (Cow::Owned(text), false));
        // This is always the last one here, so it comes next. A backslash before a
        // sign is no letter, unlike `\u004a`.
        let backslashes = || {
            let is_same = !at.contains("\\u") && !at.contains("\\x");
            unescaped(&at, Step::Backslashes).map(|text| (Cow::Owned(text), is_same))
        };
        let before = open.len();
        if is_ambiguous(&at) {
            open.extend(
                [Step::Open, Step::Ands, Step::Entities, Step::Links, Step::Numbers].into_iter().filter_map(level),
            );
            open.extend(backslashes());
        } else {
            open.extend(backslashes().or_else(|| level(Step::Codes)));
        }
        if open.len() == before {
            let spaces = |text: &str, names, letters| unescaped(text, Step::Spaces { names, letters });
            let (names, letters) = (spaces(&at, true, false), spaces(&at, false, true));
            let both = names.as_deref().filter(|_| letters.is_some()).and_then(|text| spaces(text, false, true));
            if ![names, letters, both].into_iter().flatten().all(|text| each(&text, false)) {
                return true;
            }
            open.extend(level(Step::Ands).or_else(|| level(Step::Open)));
        }
        seen.push(at);
    }
    true
}

/// Characters without a width, which can be inside a word.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
}

/// A text without ids and encoded data, in which a short word can appear by
/// chance. `None` when nothing is left.
fn without_code(text: &str) -> Option<Cow<'_, str>> {
    let data = text.strip_prefix("data:").and_then(|t| t.split_once(',')).map_or(text, |(_, data)| data);
    let is_encoded = |b: u8| b.is_ascii_alphanumeric() || b"+/=_-".contains(&b);
    if data.len() >= 200 && data.bytes().all(is_encoded) {
        if !is_random(data) {
            return Some(Cow::Borrowed(data));
        }
        // A long path has only these characters too, and can hold a random name.
        let has_word =
            |part: &str| part.split(|c: char| !c.is_ascii_alphanumeric()).any(|run| run.len() >= 4 && !is_random(run));
        let words: Vec<&str> = data.split('/').filter(|part| has_word(part)).collect();
        return (!words.is_empty()).then(|| Cow::Owned(words.join("/")));
    }
    let uuid = text.len() == 36 && text.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    let id = ["toolu_", "srvtoolu_", "msg_", "req_", "call_", "resp_", "rs_", "fc_"].iter().any(|p| {
        text.strip_prefix(p).is_some_and(|t| {
            t.len() >= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric()) && t.bytes().any(|b| b.is_ascii_digit())
        })
    });
    (!uuid && !id).then_some(Cow::Borrowed(text))
}

/// Capitals, small letters and digits take turns, unlike in words. In encoded
/// data, about 62 of 100 neighbours are of different kinds.
fn is_random(text: &str) -> bool {
    /// The kind of each byte, and 0 for anything else. Long data makes this worth it.
    const KIND: [u8; 256] = {
        let mut kinds = [0; 256];
        let mut b = 0;
        while b < 256 {
            let c = b as u8;
            kinds[b] =
                c.is_ascii_uppercase() as u8 | (c.is_ascii_lowercase() as u8) << 1 | (c.is_ascii_digit() as u8) << 2;
            b += 1;
        }
        kinds
    };
    let (mut all, mut turns, mut last) = (0usize, 0usize, 0);
    for b in text.bytes() {
        let kind = KIND[usize::from(b)];
        let is_pair = (last != 0) & (kind != 0);
        all += usize::from(is_pair);
        turns += usize::from(is_pair & (kind != last));
        last = kind;
    }
    turns * 5 >= all * 2 && all > 0
}

/// Letters without which no word and no pattern of some rules is in a text.
struct Signs<'a> {
    any: &'a Regex,
    is_empty: bool,
    /// One of the patterns has none.
    is_blind: bool,
}

impl Signs<'_> {
    fn may_be_in(&self, text: &str, is_json: bool) -> bool {
        self.is_blind || !self.is_empty && may_have(text, is_json, |s| self.any.is_match(s))
    }
}

struct Term {
    find: Finder<'static>,
    whole: bool,
}

impl Term {
    fn new(word: &str, whole: bool) -> Result<Self, String> {
        let low = squeeze(word);
        let least = if whole { 2 } else { 3 };
        if low.chars().count() < least {
            return Err(format!(
                "is too short: it needs {least} letters or digits{}",
                if whole { "" } else { ", or 2 with whole_words = true" }
            ));
        }
        Ok(Self { find: Finder::new(low.as_bytes()).into_owned(), whole })
    }

    /// `low` is the squeezed text.
    fn is_in(&self, text: &str, low: &str) -> bool {
        self.find.find(low.as_bytes()).is_some() && (!self.whole || self.stands_alone(text, low))
    }

    /// The match starts and ends where a word of the original text does.
    fn stands_alone(&self, text: &str, low: &str) -> bool {
        // Places in `low` where the original has something between the letters.
        let mut gaps = vec![0];
        let mut len = 0;
        for c in text.chars() {
            let before = len;
            len += match c.is_ascii() {
                true => usize::from(c.is_ascii_alphanumeric()),
                false => squeeze(c.encode_utf8(&mut [0; 4])).len(),
            };
            // A mark that counts as a letter was left out, but it ends no word.
            if len == before && !is_accent(c) && !c.is_alphanumeric() && gaps.last() != Some(&before) {
                gaps.push(before);
            }
        }
        gaps.push(low.len());
        let size = self.find.needle().len();
        // Words can overlap, so each place is looked at by itself.
        let starts = gaps.iter().filter(|at| low.as_bytes()[**at..].starts_with(self.find.needle()));
        starts.into_iter().any(|at| gaps.binary_search(&(at + size)).is_ok())
    }
}

/// The forms in which a folder is compared.
#[derive(Clone, Default)]
struct Forms {
    /// As it is written, its real place, and the repository of a worktree.
    own: Vec<String>,
    /// The same with escapes in the names resolved. They only help to hide: the
    /// folder is not really there.
    read: Vec<String>,
    /// The first ones with the marks that `squeeze` drops. An exception asks these, so
    /// that two names that differ only in such marks stay two.
    exact: Vec<String>,
}

/// What the recorded folders of a conversation are compared as. `None` when a
/// folder is not recorded or its real place cannot be known.
type Places = Option<Vec<Forms>>;

/// Folder patterns: a path covers everything below it, and a bare name matches
/// a folder with that name anywhere. `*` stays inside a name, `**` crosses.
struct Folders(Vec<String>);

impl Folders {
    fn new(patterns: &[String], env: &Env, squeeze: fn(&str) -> String) -> Result<Self, String> {
        let mut out = Vec::new();
        for (i, pattern) in patterns.iter().enumerate() {
            let at = |what: &str| format!("number {}: {what}", i + 1);
            let full = env.expand(pattern);
            if pattern.starts_with('~') && !full.is_absolute() {
                return Err(at("write the full path"));
            }
            let written = full.to_str().ok_or_else(|| at("is not a path"))?;
            let real = resolve(&full).and_then(|r| r.to_str().map(str::to_owned));
            for form in [Some(written.to_owned()), real].into_iter().flatten() {
                let mut parts = Vec::new();
                for part in form.split('/').filter(|p| !p.is_empty() && *p != ".") {
                    let low: Vec<String> = part.split('*').map(squeeze).collect();
                    if part == ".." || (low.len() == 1 && low[0].is_empty()) {
                        return Err(at("a part of it cannot be compared"));
                    }
                    parts.push(low.join("*"));
                }
                if parts.is_empty() {
                    return Err(at("names no folder"));
                }
                let start = if full.is_absolute() { "" } else { "**/" };
                let glob = format!("{start}{}/**", parts.join("/"));
                if !out.contains(&glob) {
                    out.push(glob);
                }
            }
        }
        Ok(Self(out))
    }

    fn has(&self, forms: &[String]) -> bool {
        forms.iter().any(|form| self.0.iter().any(|g| glob::matches(g, form)))
    }

    fn may_have(&self, place: &Forms) -> bool {
        self.has(&place.own) || self.has(&place.read)
    }
}

/// A folder in the form in which patterns are compared.
fn comparable(path: &Path, squeeze: fn(&str) -> String) -> String {
    let mut out = String::new();
    for part in path.to_string_lossy().split('/').filter(|p| !p.is_empty() && *p != ".") {
        let low = squeeze(part);
        out.push('/');
        // A name of punctuation alone still takes its place in the path.
        out.push_str(if low.is_empty() { "_" } else { &low });
    }
    out
}

/// The path with the escapes in it resolved. `None` when there are too many.
fn unescaped_forms(path: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    readings(path, &mut |text, _| {
        out.push(comparable(Path::new(text), squeeze));
        true
    })
    .then(|| out.split_off(1))
}

/// The repository that a git worktree belongs to.
fn main_of_worktree(folder: &Path) -> Option<PathBuf> {
    let git = folder.ancestors().map(|a| a.join(".git")).find(|g| g.exists())?;
    if git.is_dir() || std::fs::metadata(&git).ok()?.len() > 8192 {
        return None;
    }
    let text = std::fs::read_to_string(&git).ok()?;
    let target = git.parent()?.join(text.strip_prefix("gitdir:")?.trim());
    let common = target.ancestors().find(|a| a.file_name().is_some_and(|n| n == "worktrees"))?.parent()?;
    let main = if common.file_name().is_some_and(|n| n == ".git") { common.parent()? } else { common };
    resolve(main)
}

struct TermRule {
    terms: Vec<Term>,
    /// Numbers of the patterns in [`Exclusions::patterns`].
    patterns: std::ops::Range<usize>,
    hide: Hide,
    /// Only in these folders.
    only: Option<Folders>,
    except: Folders,
}

impl TermRule {
    /// Where a folder is unknown, the rule applies.
    fn applies(&self, places: &Places) -> bool {
        let Some(places) = places else { return true };
        self.only.as_ref().is_none_or(|f| places.iter().any(|p| f.may_have(p)))
            && !places.iter().all(|p| self.except.has(&p.exact))
    }
}

/// The engine takes a time that is proportional to the text, whatever the
/// pattern. The limit is for the memory of a large one. The error does not quote
/// the pattern, because it can be private.
fn pattern(text: &str) -> Result<Regex, String> {
    let made = RegexBuilder::new(text).case_insensitive(true).size_limit(PATTERN_SIZE).build();
    let made = made.map_err(|e| match e {
        regex::Error::CompiledTooBig(_) => "is too large".to_owned(),
        // The last line has the reason. The ones before it show the pattern.
        e => match e.to_string().lines().last().and_then(|l| l.strip_prefix("error: ")) {
            Some(why) => format!("is not a valid pattern: {why}"),
            None => "is not a valid pattern".to_owned(),
        },
    })?;
    if made.is_match("") {
        return Err("matches an empty text, so it would hide everything".into());
    }
    Ok(made)
}

/// The addresses in the configuration of the repository around a folder, with
/// the names of the remotes. Empty without a repository. `None` when there is one
/// that cannot be read.
fn remotes_of(folder: &Path) -> Option<Vec<String>> {
    let is_absent = |e: &std::io::Error| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory);
    let mut found = None;
    for git in folder.ancestors().map(|a| a.join(".git")) {
        match std::fs::metadata(&git) {
            Ok(meta) => {
                found = Some((git, meta));
                break;
            }
            Err(e) if is_absent(&e) => {}
            Err(_) => return None,
        }
    }
    let Some((git, meta)) = found else { return Some(vec![]) };
    let read = |path: &Path| {
        let mut text = Vec::new();
        std::fs::File::open(path)?.take(MAX_GIT_CONFIG + 1).read_to_end(&mut text)?;
        if text.len() as u64 > MAX_GIT_CONFIG {
            return Err(ErrorKind::FileTooLarge.into());
        }
        Ok(String::from_utf8_lossy(&text).into_owned())
    };
    let (own, common) = if meta.is_dir() {
        (git.clone(), git)
    } else {
        // A worktree or a submodule. Only a worktree shares the configuration.
        let own = git.parent()?.join(read(&git).ok()?.strip_prefix("gitdir:")?.trim());
        match read(&own.join("commondir")) {
            Ok(common) => (own.clone(), own.join(common.trim())),
            Err(e) if is_absent(&e) => (own.clone(), own),
            Err(_) => return None,
        }
    };
    let mut config = match read(&common.join("config")) {
        Ok(config) => config,
        Err(e) if is_absent(&e) => return Some(vec![]),
        Err(_) => return None,
    };
    // Git reads it only with `extensions.worktreeConfig`. Without that, an address in
    // it is an old one, and counts too.
    match read(&own.join("config.worktree")) {
        Ok(more) => config = config + "\n" + &more,
        Err(e) if is_absent(&e) => {}
        Err(_) => return None,
    }
    let mut inside = false;
    let mut out = Vec::new();
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            let head = line.to_ascii_lowercase();
            // `[url "x"]` replaces the start of an address.
            inside = head.starts_with("[remote") || head.starts_with("[url");
        }
        if inside {
            out.push(line.to_owned());
        }
    }
    Some(out)
}

/// The parts of an address of a remote, as if they were folders. `None` when it
/// has too many levels of escapes.
fn as_folder(line: &str) -> Option<Forms> {
    let address = line.split_once('=').map_or(line, |(_, address)| address).trim().trim_matches('"');
    let path = address.trim_end_matches('/').trim_end_matches(".git").replace(':', "/");
    Some(Forms { own: vec![comparable(Path::new(&path), squeeze)], read: unescaped_forms(&path)?, exact: vec![] })
}

/// Replaces Unicode word-boundary look-arounds with empty matches so the fast
/// lazy DFA can prefilter non-ASCII text before falling back to PikeVM.
fn strip_unicode_word_bounds(hir: &regex_syntax::hir::Hir, stripped: &mut bool) -> regex_syntax::hir::Hir {
    use regex_syntax::hir::{Capture, Hir, HirKind, Look, Repetition};
    match hir.kind() {
        HirKind::Look(
            Look::WordUnicode
            | Look::WordUnicodeNegate
            | Look::WordStartUnicode
            | Look::WordEndUnicode
            | Look::WordStartHalfUnicode
            | Look::WordEndHalfUnicode,
        ) => {
            *stripped = true;
            Hir::empty()
        }
        HirKind::Empty | HirKind::Literal(_) | HirKind::Class(_) | HirKind::Look(_) => hir.clone(),
        HirKind::Repetition(r) => Hir::repetition(Repetition {
            min: r.min,
            max: r.max,
            greedy: r.greedy,
            sub: Box::new(strip_unicode_word_bounds(&r.sub, stripped)),
        }),
        HirKind::Capture(c) => Hir::capture(Capture {
            index: c.index,
            name: c.name.clone(),
            sub: Box::new(strip_unicode_word_bounds(&c.sub, stripped)),
        }),
        HirKind::Concat(all) => Hir::concat(all.iter().map(|h| strip_unicode_word_bounds(h, stripped)).collect()),
        HirKind::Alternation(all) => {
            Hir::alternation(all.iter().map(|h| strip_unicode_word_bounds(h, stripped)).collect())
        }
    }
}

const MAX_WINDOW_PAD: usize = 4096;

enum PatternPlan {
    /// No Unicode word boundaries: a `fast_set` hit is already exact.
    Direct,
    /// Bounded-length pattern with Unicode word boundaries: verify the exact
    /// pattern only on merged `[m.start(), m.end() + max_len]` windows with
    /// full haystack context via `regex_automata::Input::span`.
    BoundedWindow { fast: Regex, exact: regex_automata::meta::Regex, max_len: usize },
    /// Unbounded pattern with Unicode word boundaries: verify the exact pattern
    /// only when `fast_set` matches, starting from the first `fast` hit.
    Unbounded { fast: Regex, exact: regex_automata::meta::Regex },
    /// Fallback when stripping boundaries would match empty or fail to compile.
    AlwaysExact(regex_automata::meta::Regex),
}

struct PatternMatcher {
    fast_set: RegexSet,
    plans: Vec<PatternPlan>,
    has_always_exact: bool,
}

impl PatternMatcher {
    fn new(patterns: &[String], size: usize) -> Result<Self, String> {
        let mut fast_strings: Vec<String> = Vec::with_capacity(patterns.len());
        let mut plans: Vec<PatternPlan> = Vec::with_capacity(patterns.len());
        let mut has_always_exact = false;
        let never = r"[^\s\S]";

        for p in patterns {
            let mut had_word = false;
            let parsed = regex_syntax::ParserBuilder::new().case_insensitive(true).build().parse(p).ok();
            let stripped = parsed.as_ref().map(|hir| strip_unicode_word_bounds(hir, &mut had_word));

            if !had_word {
                fast_strings.push(p.clone());
                plans.push(PatternPlan::Direct);
                continue;
            }

            let exact = regex_automata::meta::Builder::new()
                .syntax(regex_automata::util::syntax::Config::new().case_insensitive(true))
                .configure(regex_automata::meta::Config::new().nfa_size_limit(Some(PATTERN_SIZE)))
                .build(p)
                .map_err(|_| "the patterns are too large together".to_owned())?;

            let fast_str = stripped.as_ref().map(ToString::to_string);
            let fast_re = fast_str
                .as_deref()
                .and_then(|s| RegexBuilder::new(s).case_insensitive(true).size_limit(PATTERN_SIZE).build().ok())
                .filter(|re| !re.is_match(""));

            match (fast_str, fast_re) {
                (Some(fs), Some(fast)) => {
                    fast_strings.push(fs);
                    let max_len = parsed.as_ref().and_then(|hir| hir.properties().maximum_len());
                    if let Some(max_len) = max_len.filter(|&m| m <= MAX_WINDOW_PAD) {
                        plans.push(PatternPlan::BoundedWindow { fast, exact, max_len });
                    } else {
                        plans.push(PatternPlan::Unbounded { fast, exact });
                    }
                }
                _ => {
                    fast_strings.push(never.to_owned());
                    plans.push(PatternPlan::AlwaysExact(exact));
                    has_always_exact = true;
                }
            }
        }

        let fast_set = RegexSetBuilder::new(&fast_strings)
            .case_insensitive(true)
            .size_limit(size)
            .build()
            .map_err(|_| "the patterns are too large together".to_owned())?;
        Ok(Self { fast_set, plans, has_always_exact })
    }

    fn matches_one(&self, idx: usize, text: &str, fast_hits: &regex::SetMatches) -> bool {
        match &self.plans[idx] {
            PatternPlan::Direct => fast_hits.matched(idx),
            PatternPlan::BoundedWindow { fast, exact, max_len } => {
                fast_hits.matched(idx) && matches_bounded(text, fast, exact, *max_len)
            }
            PatternPlan::Unbounded { fast, exact } => {
                fast_hits.matched(idx)
                    && fast.find(text).is_some_and(|m| exact.is_match(Input::new(text).span(m.start()..text.len())))
            }
            PatternPlan::AlwaysExact(exact) => exact.is_match(Input::new(text)),
        }
    }

    fn match_rules(&self, text: &str, rules: &[usize], all_rules: &[TermRule], found: &mut BTreeSet<usize>) {
        if self.plans.is_empty() {
            return;
        }
        let fast_hits = self.fast_set.matches(text);
        if !self.has_always_exact && !fast_hits.matched_any() {
            return;
        }
        for &rule_idx in rules {
            if found.contains(&rule_idx) {
                continue;
            }
            if all_rules[rule_idx].patterns.clone().any(|p| self.matches_one(p, text, &fast_hits)) {
                found.insert(rule_idx);
            }
        }
    }
}

/// Verifies a bounded-length pattern with Unicode word boundaries only on the
/// merged `[m.start(), m.end() + max_len]` windows around each boundary-free
/// match, keeping the full `text` visible for look-arounds via `Input::span`.
fn matches_bounded(text: &str, fast: &Regex, exact: &regex_automata::meta::Regex, max_len: usize) -> bool {
    let len = text.len();
    let mut cur: Option<(usize, usize)> = None;
    for m in fast.find_iter(text) {
        let start = m.start();
        let end = text.ceil_char_boundary(m.end().saturating_add(max_len).min(len));
        match cur {
            Some((cs, ce)) if start <= ce => cur = Some((cs, ce.max(end))),
            Some((cs, ce)) => {
                if exact.is_match(Input::new(text).span(cs..ce)) {
                    return true;
                }
                cur = Some((start, end));
            }
            None => cur = Some((start, end)),
        }
    }
    cur.is_some_and(|(cs, ce)| exact.is_match(Input::new(text).span(cs..ce)))
}

pub struct Exclusions {
    folders: Folders,
    titles: Vec<String>,
    roots: Folders,
    rules: Vec<TermRule>,
    /// The patterns of all rules, matched with boundary-free prefiltering and
    /// windowed exact verification so non-ASCII text stays off PikeVM.
    patterns: PatternMatcher,
    /// Without any of these, no pattern can match. `None` when one of the patterns
    /// has none, so that all are always asked.
    needles: Option<Vec<Finder<'static>>>,
    /// All the words and all the needles, to find out in one go that there is none.
    any: Regex,
    hidden_text: bool,
    /// Folders are looked up on disk, and many conversations share one.
    known: Mutex<HashMap<String, Option<Forms>>>,
    /// The same for the remotes of their repositories.
    remotes: Mutex<HashMap<String, Option<Arc<Vec<String>>>>>,
}

impl std::fmt::Debug for Exclusions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Exclusions")
    }
}

/// What is left of a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    All,
    /// Messages, the title or the folder were removed. The flags say whether
    /// the title and the folder may be shown.
    Some {
        title: bool,
        folder: bool,
    },
    Nothing,
}

impl Exclusions {
    /// The list in a file, and the rules that came with a request. All of them
    /// count, so more rules can only hide more. An error names the place of a
    /// mistake and does not quote it.
    pub fn load(path: Option<&str>, more: Option<&str>, env: &Env) -> Result<Self, String> {
        let mut file = File::default();
        if let Some(path) = path {
            let full = env.expand(path);
            if !full.is_absolute() {
                return Err(format!("{path}: write the full path of the exclusion list"));
            }
            let text = crate::logins::read_list(&full).map_err(|e| format!("{path}: {e}"))?;
            file = File::parse(&text).map_err(|e| format!("{path}: {e}"))?;
            if more.is_none() {
                return Self::new(file, env).map_err(|e| format!("{path}: {e}"));
            }
        }
        if let Some(text) = more {
            // Alone first, so that a mistake is not blamed on the other list.
            Self::new(File::parse(text)?, env)?;
            let own = path.is_some().then_some(file.hidden_text.unwrap_or(true));
            let more = File::parse(text)?;
            file.hidden_text = Some(own.unwrap_or_default() || more.hidden_text.unwrap_or(true));
            file.folders.extend(more.folders);
            file.titles.extend(more.titles);
            file.roots.extend(more.roots);
            file.terms.extend(more.terms);
        }
        Self::new(file, env)
    }

    fn new(file: File, env: &Env) -> Result<Self, String> {
        let mut patterns: Vec<String> = Vec::new();
        let folders = |key: &str, list: &[String]| Folders::new(list, env, squeeze).map_err(|e| format!("{key}, {e}"));
        let mut titles = Vec::new();
        for (i, title) in file.titles.iter().enumerate() {
            let low: Vec<String> = title.split('*').map(squeeze).collect();
            if low.concat().is_empty() {
                return Err(format!("titles, number {}: has no letters or digits", i + 1));
            }
            titles.push(format!("*{}*", low.join("*")));
        }
        let mut rules = Vec::new();
        for (i, section) in file.terms.iter().enumerate() {
            let at = |what: &str| format!("terms section {}, {what}", i + 1);
            if section.words.is_empty() && section.patterns.is_empty() {
                return Err(format!("{}: is empty", at("words")));
            }
            if section.folders.as_ref().is_some_and(Vec::is_empty) {
                return Err(format!("{}: is empty, so the section would never apply", at("folders")));
            }
            let first = patterns.len();
            for (n, text) in section.patterns.iter().enumerate() {
                pattern(text).map_err(|e| format!("{}, number {}: {e}", at("patterns"), n + 1))?;
                patterns.push(text.clone());
                // Also with each accent in one form. After a backslash, that can be no pattern.
                let composed: String = text.nfc().collect();
                if composed != *text && pattern(&composed).is_ok() {
                    patterns.push(composed);
                }
            }
            let terms = section.words.iter().enumerate().map(|(n, w)| {
                Term::new(w, section.whole_words).map_err(|e| format!("{}, number {}: {e}", at("words"), n + 1))
            });
            rules.push(TermRule {
                terms: terms.collect::<Result<_, _>>()?,
                patterns: first..patterns.len(),
                hide: section.hide,
                only: section.folders.as_ref().map(|f| folders(&at("folders"), f)).transpose()?,
                except: Folders::new(&section.except_folders, env, with_marks)
                    .map_err(|e| format!("{}, {e}", at("except_folders")))?,
            });
        }
        let size = PATTERN_SIZE.saturating_mul(patterns.len().max(1));
        let matcher = PatternMatcher::new(&patterns, size)?;
        let needles = patterns.iter().map(|p| needles(p)).collect::<Option<Vec<_>>>();
        let needles: Option<Vec<Finder>> =
            needles.map(|all| all.concat().iter().map(|n| Finder::new(n).into_owned()).collect());
        let words = rules.iter().flat_map(|r| &r.terms).map(|t| &t.find);
        let all = words.chain(needles.iter().flatten()).map(|f| String::from_utf8_lossy(f.needle()));
        // They have only letters and digits. Without any, this finds nothing at all.
        let all = std::iter::once(r"[^\s\S]".into()).chain(all).collect::<Vec<_>>().join("|");
        let any = RegexBuilder::new(&all).size_limit(PATTERN_SIZE.max(all.len() * 64)).build();
        Ok(Self {
            any: any.map_err(|_| "the list is too large")?,
            needles,
            patterns: matcher,
            folders: folders("folders", &file.folders)?,
            titles,
            roots: folders("roots", &file.roots)?,
            rules,
            hidden_text: file.hidden_text.unwrap_or(true),
            known: Mutex::default(),
            remotes: Mutex::default(),
        })
    }

    /// True when a title that a conversation had before can matter.
    pub fn needs_old_titles(&self) -> bool {
        !self.titles.is_empty() || !self.rules.is_empty()
    }

    /// True when tool text, thinking and injected text must be read to decide.
    pub fn needs_hidden_text(&self) -> bool {
        self.hidden_text && !self.rules.is_empty()
    }

    fn place(&self, folder: &str) -> Option<Forms> {
        if let Some(known) = self.known.lock().unwrap_or_else(|e| e.into_inner()).get(folder) {
            return known.clone();
        }
        let place = resolve(Path::new(folder)).and_then(|real| {
            let main = main_of_worktree(&real);
            let mut out = Forms::default();
            for path in [Some(Path::new(folder)), Some(&*real), main.as_deref()].into_iter().flatten() {
                out.own.push(comparable(path, squeeze));
                out.exact.push(comparable(path, with_marks));
                out.read.extend(unescaped_forms(&path.to_string_lossy())?);
            }
            out.own.dedup();
            out.read.dedup();
            Some(out)
        });
        self.known.lock().unwrap_or_else(|e| e.into_inner()).insert(folder.to_owned(), place.clone());
        place
    }

    /// What the repositories of these folders say about where they came from.
    /// `None` when one of them cannot be read.
    fn remotes(&self, folders: &[String]) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for folder in folders {
            let known = self.remotes.lock().unwrap_or_else(|e| e.into_inner()).get(folder).cloned();
            let found = known.unwrap_or_else(|| {
                let real = resolve(Path::new(folder));
                let found = real.map_or(Some(vec![]), |real| remotes_of(&real)).map(Arc::new);
                self.remotes.lock().unwrap_or_else(|e| e.into_inner()).insert(folder.clone(), found.clone());
                found
            });
            out.extend(found?.iter().cloned());
        }
        Some(out)
    }

    /// What to look for first, for these rules.
    fn signs(&self, rules: &[usize]) -> Signs<'_> {
        let has_terms = rules.iter().any(|i| !self.rules[*i].terms.is_empty());
        let has_patterns = rules.iter().any(|i| !self.rules[*i].patterns.is_empty());
        let has_needles = has_patterns && self.needles.as_ref().is_some_and(|n| !n.is_empty());
        Signs { any: &self.any, is_empty: !has_terms && !has_needles, is_blind: has_patterns && self.needles.is_none() }
    }

    /// Which of these rules find something in a text, whatever escapes it has.
    /// `None` when it has too many levels of them.
    fn find(&self, text: &str, rules: &[usize]) -> Option<BTreeSet<usize>> {
        let mut found = BTreeSet::new();
        let has_patterns = rules.iter().any(|i| !self.rules[*i].patterns.is_empty());
        let mut is_near = true;
        let is_clear = readings(text, &mut |text, is_same| {
            if is_same && !is_near && self.needles.is_some() {
                return true;
            }
            let low = squeeze(text);
            is_near = self.any.is_match(&low);
            if is_near {
                found.extend(rules.iter().filter(|i| self.rules[**i].terms.iter().any(|t| t.is_in(text, &low))));
            }
            if has_patterns && (is_near || self.needles.is_none()) {
                // In the text as it is, with each accent in one form or as a sign of its own,
                // and with plain letters.
                let composed = (!text.is_ascii()).then(|| text::plain_letters(text));
                let plain = composed.as_ref().map(|c| text::normalize(c, true).replace(is_invisible, ""));
                let apart: Option<String> = composed.as_ref().map(|c| c.nfd().collect());
                let forms = [Some(text), composed.as_deref(), apart.as_deref(), plain.as_deref()];
                for text in forms.into_iter().flatten() {
                    self.patterns.match_rules(text, rules, &self.rules, &mut found);
                    if found.len() >= rules.len() {
                        break;
                    }
                }
            }
            found.len() < rules.len()
        });
        is_clear.then_some(found)
    }

    /// True when the title breaks a rule about titles, or cannot be read.
    fn hides_title(&self, title: &str) -> bool {
        let mut is_hidden = false;
        let is_clear = readings(title, &mut |text, _| {
            let low = squeeze(text);
            is_hidden = self.titles.iter().any(|pattern| glob::matches(pattern, &low));
            !is_hidden
        });
        is_hidden || !is_clear
    }

    /// Looks for the words in a record as a tool stored it. `known` is what was
    /// heard before, so that a rule that hides everything is not asked again.
    pub fn listen(&self, record: &str, spot: Spot, known: &Heard) -> Heard {
        let mut heard = Heard::default();
        let mut open: Vec<usize> = (0..self.rules.len())
            .filter(|i| match self.rules[*i].hide {
                Hide::Conversation => !known.whole.contains(i),
                Hide::Messages => spot != Spot::Aside,
            })
            .collect();
        if !self.hidden_text || open.is_empty() || known.is_unclear {
            return heard;
        }
        // Most records end here. Everything after this is exact and slow.
        if !self.signs(&open).may_be_in(record, json::is_json(record)) {
            return heard;
        }
        let place = match spot {
            Spot::Line(number) | Spot::LineIn(number, _) => Place::Line(number),
            Spot::Message(key) => Place::Message(key.to_owned()),
            Spot::Whole | Spot::Aside => Place::Whole,
            Spot::About | Spot::Folder => Place::About,
        };
        let own_field = if let Spot::LineIn(_, field) = spot { Some(field) } else { None };
        let mut hear = |field: &str, text: &str| {
            // No word is this short, and a pattern can be.
            let is_short = |i: &usize| self.rules[*i].patterns.is_empty();
            if text.is_empty() || open.is_empty() || text.len() < 2 && open.iter().all(is_short) {
                return;
            }
            let Some(plain) = without_code(text) else { return };
            let Some(found) = self.find(&plain, &open) else {
                heard.is_unclear = true;
                return;
            };
            for i in &found {
                if self.rules[*i].hide == Hide::Conversation {
                    heard.whole.insert(*i);
                } else {
                    let is_folder = spot == Spot::Folder || is_folder(field) || own_field.is_some_and(|f| f == field);
                    heard.parts.insert((*i, place.clone(), text.to_owned(), is_folder));
                }
            }
            open.retain(|i| !(found.contains(i) && self.rules[*i].hide == Hide::Conversation));
        };
        if !json::texts(record, &mut hear) {
            hear("", record);
        }
        heard
    }

    fn places(&self, folders: &[String]) -> Places {
        if folders.is_empty() { None } else { folders.iter().map(|f| self.place(f)).collect() }
    }

    /// True when what [`Exclusions::listen`] heard hides a conversation that ran
    /// in these folders.
    pub fn hides(&self, folders: &[String], heard: &Heard) -> bool {
        heard.is_unclear
            || !heard.whole.is_empty() && {
                let places = self.places(folders);
                heard.whole.iter().any(|i| self.rules[*i].applies(&places))
            }
    }

    /// The same, when the folders are not known yet.
    pub fn hides_anywhere(&self, heard: &Heard) -> bool {
        let anywhere = |rule: &TermRule| rule.only.is_none() && rule.except.0.is_empty();
        heard.is_unclear || heard.whole.iter().any(|i| anywhere(&self.rules[*i]))
    }

    /// Removes the messages whose records have a word that is not in their text,
    /// such as an attachment, a reminder or a linked pull request. False when no
    /// message can be blamed: the whole conversation is then hidden. `titles`
    /// are titles from other records.
    pub fn mute(&self, c: &mut Conversation, titles: &[&str], heard: &Heard) -> bool {
        if heard.parts.is_empty() {
            return true;
        }
        let places = self.places(&c.folders);
        let known: Vec<&str> =
            c.title.iter().chain(&c.titles).map(String::as_str).chain(titles.iter().copied()).collect();
        // Some tools give their messages other names than the number of a line.
        let line = |m: &Message| m.key.parse::<u64>().ok();
        let has_lines = c.messages.iter().any(|m| line(m).is_some());
        let mut keys: BTreeSet<String> = BTreeSet::new();
        for (rule, place, text, is_folder) in &heard.parts {
            // `apply` looks at the folders, the titles and the text of each message.
            let is_title = match place {
                Place::Line(number) => !has_lines || heard.titles.contains(number),
                Place::Message(_) => false,
                Place::Whole | Place::About => true,
            };
            if !self.rules[*rule].applies(&places)
                || *is_folder && c.folders.contains(text)
                || is_title && known.contains(&text.as_str())
            {
                continue;
            }
            let key = match place {
                Place::Message(key) => c.messages.iter().find(|m| m.key == *key),
                Place::Line(number) if has_lines => {
                    let own = number.to_string();
                    // It belongs to the message that the reader saw before it.
                    let seen = || c.messages.iter().filter(|m| !m.hidden);
                    let before = || seen().rfind(|m| line(m).is_some_and(|l| l < *number));
                    c.messages.iter().find(|m| m.key == own).or_else(before).or_else(|| seen().next())
                }
                Place::Line(_) | Place::Whole => {
                    if c.messages.iter().any(|m| m.text.contains(text.as_str())) {
                        continue;
                    }
                    None
                }
                Place::About => None,
            };
            match key {
                Some(m) => keys.insert(m.key.clone()),
                None => return false,
            };
        }
        c.messages.retain(|m| !keys.contains(&m.key));
        true
    }

    /// Removes what the rules hide. `titles` are titles from other records,
    /// and `files` is every path that leads to the file.
    pub fn apply(&self, c: &mut Conversation, titles: &[&str], files: &[PathBuf]) -> Left {
        let places = self.places(&c.folders);
        if !self.folders.0.is_empty() && places.as_ref().is_none_or(|p| p.iter().any(|p| self.folders.may_have(p))) {
            return Left::Nothing;
        }
        // Without its address, nobody knows whose repository it is.
        let Some(remotes) =
            (if self.folders.0.is_empty() && self.rules.is_empty() { Some(vec![]) } else { self.remotes(&c.folders) })
        else {
            return Left::Nothing;
        };
        if !self.folders.0.is_empty() && remotes.iter().any(|r| as_folder(r).is_none_or(|p| self.folders.may_have(&p)))
        {
            return Left::Nothing;
        }
        let in_root = |file: &PathBuf| self.place(&file.to_string_lossy()).is_none_or(|p| self.roots.may_have(&p));
        if !self.roots.0.is_empty() && files.iter().any(in_root) {
            return Left::Nothing;
        }
        // Without a title, the first message is shown as one.
        let first = |typed: bool| c.messages.iter().find(|m| !m.hidden && (!typed || m.role == Role::User));
        let first = first(true).or_else(|| first(false)).map(|m| text::shorten(&m.text, 1000));
        let names: Vec<&str> =
            c.title.iter().chain(&c.titles).map(String::as_str).chain(titles.iter().copied()).collect();
        let hidden = |title: &str| self.hides_title(title);
        if !self.titles.is_empty() && names.iter().copied().chain(first.as_deref()).any(hidden) {
            return Left::Nothing;
        }

        let rules: Vec<usize> = (0..self.rules.len()).filter(|i| self.rules[*i].applies(&places)).collect();
        if rules.is_empty() {
            return Left::All;
        }
        let signs = self.signs(&rules);
        // Whether a rule hides the conversation, and whether one hides this text.
        let look = |text: &str| {
            if !signs.may_be_in(text, false) {
                return (false, false);
            }
            let Some(found) = self.find(text, &rules) else { return (true, true) };
            (found.iter().any(|i| self.rules[*i].hide == Hide::Conversation), !found.is_empty())
        };
        let hit = |hide: Hide, text: &str| {
            let (whole, any) = look(text);
            if hide == Hide::Conversation { whole } else { any }
        };
        let files: Vec<Cow<str>> = files.iter().map(|f| f.to_string_lossy()).collect();
        let folders = || c.folders.iter().map(String::as_str).chain(files.iter().map(AsRef::as_ref));
        let folders = || folders().chain(remotes.iter().map(String::as_str));
        if names.iter().copied().chain(folders()).any(|t| hit(Hide::Conversation, t))
            || hit(Hide::Conversation, &c.id)
            || hit(Hide::Messages, &c.id)
        {
            return Left::Nothing;
        }
        let title = !names.iter().any(|t| hit(Hide::Messages, t));
        let folder = !folders().any(|t| hit(Hide::Messages, t));
        let before = c.messages.len();
        let mut whole = false;
        c.messages.retain(|m| {
            let (all, any) = if whole { (true, true) } else { look(&m.text) };
            whole |= all;
            !any
        });
        if whole {
            return Left::Nothing;
        }
        if title && folder && c.messages.len() == before {
            return Left::All;
        }
        if !title {
            c.title = None;
        }
        if !folder {
            c.folders.clear();
        }
        Left::Some { title, folder }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn list(text: &str) -> Exclusions {
        parse(text).unwrap()
    }

    fn parse(text: &str) -> Result<Exclusions, String> {
        Exclusions::load(None, Some(text), &Env { home: "/home/me".into(), ..Env::default() })
    }

    fn talk(folder: &str, said: &[&str]) -> Conversation {
        let mut c = Conversation::new("claude", "1");
        c.add_folder(folder);
        c.messages = said.iter().enumerate().map(|(i, t)| Message::new(i, None, Role::User, *t)).collect();
        c
    }

    fn left(rules: &str, c: &Conversation) -> Left {
        list(rules).apply(&mut c.clone(), &[], &["/store/1.jsonl".into()])
    }

    const SOME: Left = Left::Some { title: true, folder: true };

    #[test]
    fn terms_ignore_case_spacing_punctuation_and_accents() {
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]";
        for text in [
            "juniper bay",
            "JUNIPERBAY",
            "x juniper-bay_x",
            "Juniper\n  Bay",
            "j.u.n.i.p.e.r b a y",
            "Júniper\u{200b}Bay",
            "Juniper&nbsp;Bay",
            "J&#117;niper&#x20;Bay",
            "J&#00000000000117;niper Bay",
            "J&#x000000000000000075;niper&#0000000000000032;Bay",
            r"\ud835\udc09uniper Bay",
            r"Juniper \\uD835\\uDC01ay",
            "J&uacute;niper Bay",
            "Juniper&amp;nbsp;Bay",
            "Juniper%20Bay",
            "J%C3%BAniper+Bay",
            r#"{\"note\":\"Juniper\nBay\"}"#,
            r"\u004auniper\tBay",
            "\u{ff2a}\u{ff55}\u{ff4e}\u{ff49}\u{ff50}\u{ff45}\u{ff52} \u{ff22}\u{ff41}\u{ff59}",
            "Ⓙⓤⓝⓘⓟⓔⓡ 𝐁𝐚𝐲",
        ] {
            assert_eq!(left(rules, &talk("/w", &["fine", text])), Left::Nothing, "{text}");
        }
        assert_eq!(left(rules, &talk("/w", &["juniper", "bay"])), Left::All);
    }

    #[test]
    fn a_word_is_heard_anywhere_in_a_record() {
        let list = list("[[terms]]\nwords = [\"Juniper Bay\", \"face\"]");
        let heard = |record: &str| !list.listen(record, Spot::Whole, &Heard::default()).is_empty();
        for record in [
            r#"{"type":"new","deep":[{"x":{"y":"to juniper bay"}}]}"#,
            r#"{"a":"\u004auniper\nBay"}"#,
            r#"{"Juniper Bay":1}"#,
            r#""juniper-bay""#,
            "plain Juniper Bay",
            "[note] for Juniper Bay",
            "{Juniper Bay} and \"more\"",
            r#"{"cut off":"Juniper Bay"#,
            // An escape that is a part of the next one.
            r#"{"a":"Juniper\u0026nbsp;Bay"}"#,
            r#"{"a":"Juniper&nbsp\u003bBay"}"#,
            r#"{"a":"Juniper\u002520Bay"}"#,
            r#"{"a":"Juniper\u005cnBay"}"#,
            r#"{"a":"J\u0026\u0023117;niper Bay"}"#,
        ] {
            assert!(heard(record), "{record}");
        }
        let image = "aFaCe".repeat(60);
        for record in [
            r#"{"type":"juniper","next":"bay"}"#.to_owned(),
            // The names of fields, ids and encoded data are no text.
            r#"{"face":1,"id":"0face000-0000-4000-8000-000000000001","call":"toolu_01face0000000000000000"}"#.into(),
            format!(r#"{{"image":"data:image/png;base64,{image}","signature":"{image}"}}"#),
        ] {
            assert!(!heard(&record), "{record}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig { cases: 5_000, ..Default::default() })]
        /// The quick look may only skip what the exact comparison cannot find.
        #[test]
        fn the_quick_look_misses_nothing(
            parts in proptest::collection::vec(proptest::sample::select(vec![
                "ju", "n", "iper", "Bay", "juniper", "bay", " ", "-", "\n", "\\", "\\n", "\\\\n", "\\t", "\\u006e", "\\u000a",
                "\\u0026", "nbsp;", "&nbsp;", "&#110;", "&", "&&", "%20", "%6e", "%", "\\x6e", "&#00000000000110;", "\\ud835", "\\udc27", "\\x1b", "\"", "ú", "u\u{301}",
                "\u{ff4e}", "ⓝ", "𝐧", "\u{200b}", "é", "/", "u", "0", "006e", "[", "{", ":", "true ",
            ]), 1..14),
            depth in 0..4,
        ) {
            let list = list("[[terms]]\nwords = [\"Juniper Bay\", \"nbay\", \"utrue\"]");
            let words: Vec<_> = list.rules[0].terms.iter().map(|t| &t.find).collect();
            let mut record = parts.concat();
            for _ in 0..depth {
                record = serde_json::json!({"a": ["x", record], "b": 1}).to_string();
            }
            let mut exact = false;
            let mut hear = |_: &str, text: &str| exact |= list.find(text, &[0]).is_none_or(|f| !f.is_empty());
            if !json::texts(&record, &mut hear) {
                hear("", &record);
            }
            proptest::prop_assert!(!exact || may_have(&record, json::is_json(&record), |s| words.iter().any(|w| w.find(s.as_bytes()).is_some())), "{record}");
            let mut plain = false;
            plain |= list.find(&record, &[0]).is_none_or(|f| !f.is_empty());
            proptest::prop_assert!(!plain || may_have(&record, false, |s| words.iter().any(|w| w.find(s.as_bytes()).is_some())), "{record}");
        }
    }

    #[test]
    fn whole_words_leave_other_words_alone() {
        let rules = "[[terms]]\nwords = [\"JB\", \"Juniper Bay\"]\nwhole_words = true";
        for text in ["ask JB.", "jb", "(J.B.) said", "the juniper-bay plan", "juni per bay"] {
            assert_eq!(left(rules, &talk("/w", &[text])), Left::Nothing, "{text}");
        }
        for text in ["objbytes", "ajb", "juniper bayou", "a jbx"] {
            assert_eq!(left(rules, &talk("/w", &[text])), Left::All, "{text}");
        }
    }

    #[test]
    fn a_term_can_hide_messages_only_and_differently_by_folder() {
        let rules = "[[terms]]\nwords = [\"juniper\"]\nexcept_folders = [\"/w/shop\"]\n\
                     [[terms]]\nwords = [\"juniper\"]\nhide = \"messages\"\nfolders = [\"/w/shop\"]";
        let said = ["one", "about Juniper", "two"];
        let mut c = talk("/w/shop/api", &said);
        assert_eq!(list(rules).apply(&mut c, &[], &["/s/1".into()]), SOME);
        assert_eq!(c.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(left(rules, &talk("/w/other", &said)), Left::Nothing);
        // One folder outside the exception, or no known folder: the strict rule.
        let mut both = talk("/w/shop", &said);
        both.add_folder("/w/other");
        assert_eq!(left(rules, &both), Left::Nothing);
        assert_eq!(left(rules, &talk("", &said)), Left::Nothing);
        assert_eq!(left(rules, &talk("shop", &said)), Left::Nothing);
    }

    #[test]
    fn titles_folders_and_ids_do_not_carry_a_term_out() {
        let messages = "[[terms]]\nwords = [\"juniper\"]\nhide = \"messages\"";
        let mut c = talk("/w/juniper", &["fine"]);
        c.title = Some("Juniper".into());
        let mut cut = c.clone();
        assert_eq!(list(messages).apply(&mut cut, &[], &["/s/1".into()]), Left::Some { title: false, folder: false });
        assert!(cut.title.is_none() && cut.folders.is_empty());
        assert_eq!(left("[[terms]]\nwords = [\"juniper\"]", &c), Left::Nothing);
        c.id = "juniper-1".into();
        assert_eq!(left(messages, &c), Left::Nothing);
    }

    #[test]
    fn folder_patterns() {
        for (pattern, folder, hidden) in [
            ("/w/juniper-bay", "/w/Juniper Bay/api", true),
            ("/w/juniper", "/w/juniper-bay", false),
            ("/w/juniper*", "/w/juniper-bay/x", true),
            ("juniper*", "/a/b/juniper_bay/c", true),
            ("juniper/api", "/a/juniper/api/v1", true),
            ("juniper/api", "/a/juniper/web/api", false),
            ("/w/**/secret", "/w/a/b/secret", true),
            ("~/plans", "/home/me/plans/q1", true),
            ("juniper", "/a/b", false),
            ("juniper", "relative", true),
            ("juniper", "", true),
        ] {
            let want = if hidden { Left::Nothing } else { Left::All };
            assert_eq!(left(&format!("folders = [\"{pattern}\"]"), &talk(folder, &["x"])), want, "{pattern} {folder}");
        }
    }

    #[test]
    fn symlinks_and_worktrees_lead_to_the_real_folder() {
        let dir = tempfile::tempdir().unwrap();
        let at = |p: &str| dir.path().join(p);
        std::fs::create_dir_all(at("juniper/.git/worktrees/w1")).unwrap();
        std::fs::create_dir_all(at("copies/w1/src")).unwrap();
        std::fs::write(at("copies/w1/.git"), format!("gitdir: {}\n", at("juniper/.git/worktrees/w1").display()))
            .unwrap();
        std::os::unix::fs::symlink(at("juniper"), at("alias")).unwrap();
        for folder in ["alias", "copies/w1/src", "copies/../juniper"] {
            let c = talk(at(folder).to_str().unwrap(), &["x"]);
            assert_eq!(left("folders = [\"juniper\"]", &c), Left::Nothing, "{folder}");
            assert_eq!(left("folders = [\"/none\"]", &c), Left::All, "{folder}");
        }
        // The list may name the symlink as well.
        let rules = format!("folders = [\"{}\"]", at("alias").display());
        assert_eq!(left(&rules, &talk(at("juniper").to_str().unwrap(), &["x"])), Left::Nothing);
    }

    #[test]
    fn titles_and_roots() {
        let mut c = talk("/w", &["the first words are the title"]);
        assert_eq!(left("titles = [\"First* TITLE\"]", &c), Left::Nothing);
        c.title = Some("Pay-roll, 2030".into());
        assert_eq!(left("titles = [\"payroll\"]", &c), Left::Nothing);
        assert_eq!(left("titles = [\"pay*2031\"]", &c), Left::All);
        assert_eq!(
            list("titles = [\"payroll\"]").apply(&mut talk("/w", &["x"]), &["Payroll"], &["/s".into()]),
            Left::Nothing
        );
        let at = |file: &str| list("roots = [\"~/.claude-work\"]").apply(&mut talk("/w", &["x"]), &[], &[file.into()]);
        assert_eq!(at("/home/me/.claude-work/projects/p/1.jsonl"), Left::Nothing);
        assert_eq!(at("/home/me/.claude/projects/p/1.jsonl"), Left::All);
    }

    #[test]
    fn a_list_that_cannot_be_trusted_is_refused() {
        for text in [
            "",
            "folder = [\"x\"]",
            "folders = \"x\"",
            "folders = [\"--\"]",
            "folders = [\"/\"]",
            "folders = [\"a/../b\"]",
            "titles = [\"**\"]",
            "[[terms]]\nwords = []",
            "[[terms]]\nwords = [\"ab\"]",
            "[[terms]]\nwords = [\"a\"]\nwhole_words = true",
            "[[terms]]\nwords = [\"abc\"]\nhide = \"all\"",
            "[[terms]]\nwords = [\"abc\"]\nfolders = []",
            "[[terms]]\nhide = \"messages\"",
            "folders = [\"x\"",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    proptest! {
        #[test]
        fn a_term_is_found_however_it_is_spaced(
            before in "\\PC{0,20}", gaps in proptest::collection::vec("[ \\-_.,/\n]{0,3}", 7), after in "\\PC{0,20}",
        ) {
            let word: String = "juniper".chars().zip(&gaps).map(|(c, g)| format!("{c}{g}")).collect();
            let c = talk("/w", &[&format!("{before}{word}{after}")]);
            prop_assert_eq!(left("[[terms]]\nwords = [\"Juniper\"]", &c), Left::Nothing);
        }
    }

    /// One more level of escapes: of a link, of HTML with a number or as hex, or of
    /// JSON.
    fn wrap(text: &str, kind: usize) -> String {
        wrap_some(text, kind, u32::MAX)
    }

    /// Only the characters that `which` has a bit for, and those that must be.
    fn wrap_some(text: &str, kind: usize, which: u32) -> String {
        let own = match kind {
            0 | 8 => '%',
            2 | 3 | 9..12 => '&',
            _ => '\\',
        };
        let each = |f: &dyn Fn(char) -> String| {
            let chars = text.chars().enumerate();
            chars.map(|(i, c)| if c == own || which >> (i % 32) & 1 == 1 { f(c) } else { c.into() }).collect::<String>()
        };
        match kind {
            // Everything, and only what a program must escape.
            0 => each(&|c| format!("%{:02X}", u32::from(c))),
            1 if which != u32::MAX => wrap_some(text, 0, which),
            4 | 6 | 7 if which != u32::MAX => wrap(text, kind),
            1 => each(&|c| if c.is_ascii_alphanumeric() { c.to_string() } else { format!("%{:02x}", u32::from(c)) }),
            2 => each(&|c| format!("&#{};", u32::from(c))),
            3 => each(&|c| format!("&#x{:X};", u32::from(c))),
            4 => each(&|c| if c == '&' { "&amp;".into() } else { c.to_string() }),
            5 => each(&|c| format!("\\u{:04x}", u32::from(c))),
            // What a program must escape in JSON, and in a shell.
            6 => serde_json::to_string(text).unwrap().trim_matches('"').into(),
            7 => each(&|c| if c.is_ascii_punctuation() { format!("\\{c}") } else { c.to_string() }),
            8 => each(&|c| format!("%u{:04X}", u32::from(c))),
            // By name, and without `;` where HTML allows that.
            9 => each(&|c| match c {
                ' ' => "&nbsp;".into(),
                '&' => "&amp;".into(),
                '%' => "&percnt;".into(),
                '#' => "&num;".into(),
                ';' => "&semi;".into(),
                '\\' => "&bsol;".into(),
                _ => c.into(),
            }),
            10 => each(&|c| if c == '&' { "&amp".into() } else { c.into() }),
            _ => {
                let next = |i| text.chars().nth(i + 1).is_some_and(|c: char| c.is_ascii_digit() || c == ';');
                let chars = text.chars().enumerate();
                chars.map(|(i, c)| format!("&#{}{}", u32::from(c), if next(i) { ";" } else { "" })).collect()
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 100, ..ProptestConfig::default() })]

        /// However escapes are inside each other, a name is found in every field.
        #[test]
        fn a_name_is_found_below_any_escapes(
            kinds in prop::collection::vec((0..12usize, prop_oneof![Just(u32::MAX), any::<u32>()]), 1..12),
        ) {
            // A whole text of escapes grows too fast to be used often.
            let mut name = String::from("Juniper Bay 7");
            // Another name is not hidden, or this test would prove nothing.
            let other = kinds.iter().take(3).fold(String::from("Marigold Sea 7"), |t, (kind, _)| wrap(&t, *kind));
            let c = talk("/w", &[&other]);
            prop_assert_eq!(left("[[terms]]\nwords = [\"Juniper Bay\"]", &c), Left::All, "{}", other);
            for (kind, which) in kinds {
                name = if name.len() < 1000 { wrap_some(&name, kind, which) } else { wrap(&name, [1, 4][kind % 2]) };
                prop_assume!(name.len() < 50_000);
            }
            let words = "[[terms]]\nwords = [\"Juniper Bay\"]";
            for rules in [words, "[[terms]]\npatterns = ['\\bjuniper bay \\d\\b']"] {
                let list = list(rules);
                prop_assert_eq!(left(rules, &talk("/w", &["fine", &name])), Left::Nothing);
                let tool = serde_json::json!({"input": {"command": format!("open {name} now")}}).to_string();
                prop_assert!(!list.listen(&tool, Spot::Whole, &Heard::default()).is_empty(), "{}", tool);
                let mut c = talk("/w", &["fine"]);
                c.title = Some(name.clone());
                prop_assert_eq!(left(rules, &c), Left::Nothing);
                let mut c = talk("/w", &["fine"]);
                c.id = name.clone();
                prop_assert_eq!(left(rules, &c), Left::Nothing);
                prop_assert_eq!(left(rules, &talk(&format!("/w/{name}/x"), &["fine"])), Left::Nothing);
                let file = [PathBuf::from(format!("/store/{name}/1.jsonl"))];
                prop_assert_eq!(list.apply(&mut talk("/w", &["fine"]), &[], &file), Left::Nothing);
            }
            let mut c = talk("/w", &["fine"]);
            c.title = Some(name.clone());
            prop_assert_eq!(left("titles = [\"juniper bay\"]", &c), Left::Nothing);
            // As the name of a folder, it holds no other folder.
            if !name.contains('/') {
                prop_assert_eq!(left("folders = [\"juniper bay*\"]", &talk(&format!("/w/{name}/x"), &["a"])), Left::Nothing);
            }
        }
    }

    /// What one escape leaves must not come between the parts of the next one, and
    /// a letter after a single backslash can belong to the name.
    #[test]
    fn escapes_do_not_get_into_each_others_way() {
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]";
        let all = |kinds: &[usize]| kinds.iter().fold(String::from("Juniper Bay"), |t, kind| wrap(&t, *kind));
        for name in [
            all(&[2, 0, 5, 6]),
            all(&[3, 0, 5, 5]),
            all(&[2, 7, 6, 6]),
            all(&[0, 5, 6, 6, 6, 6]),
            r"%4auniper\bay".into(),
            r"%4Auniper\\bay".into(),
            r"%4Auniper&nbsp;\bay".into(),
            r"Juniper\n%42ay".into(),
            r"Juniper\\n&#66;ay".into(),
            "&bsol;u004auniper &percnt;42ay".into(),
            r"J\\u002526\\u002523117\\u00253Bniper\\u002520Bay".into(),
            r"\%75004auniper Bay".into(),
            r"\&#117;004auniper Bay".into(),
            r"%\%34auniper Bay".into(),
            "&#92;%75004auniper Bay".into(),
            r"Juniper&bsol;\u0020Bay".into(),
            "Juniper&percnt;5C%25%32%30Bay".into(),
            "J&percnt;75niper Bay".into(),
            "J&amp;&num;117&semi;niper Bay".into(),
            "J&amp&num;117;niper&ensp;Bay".into(),
            "&#74uniper&nbsp&#66ay".into(),
            "Juniper&#10Bay".into(),
            "&#7&#52;uniper&#32&#6&#54;ay".into(),
            r"\\x4&#65;uniper Bay".into(),
            "J&uacuteniper&lowbar;Bay".into(),
            "J&uacute;ni&shy;per&hyphen;B&ZeroWidthSpace;ay".into(),
            "?a=1&copy=2&#38;#74;uniper+Bay".into(),
            "a&regjuniper%20bay".into(),
        ] {
            assert_eq!(left(rules, &talk("/w", &[&name])), Left::Nothing, "{name}");
            let tool = serde_json::json!({ "a": name }).to_string();
            assert!(!list(rules).listen(&tool, Spot::Whole, &Heard::default()).is_empty(), "{tool}");
        }
        // A pattern sees the signs between the letters too.
        let rules = "[[terms]]\npatterns = ['juniper/bay', '\\bnorth fern\\b']";
        for name in [r"juniper\/bay", r"juniper\\\/bay", r"C:\\north fern", r"a\\nnorth fern", r"a\nnorth\u0020fern"] {
            assert_eq!(left(rules, &talk("/w", &[name])), Left::Nothing, "{name}");
        }
    }

    /// Code, patterns and paths have many backslashes.
    #[test]
    fn backslashes_alone_hide_nothing() {
        let rules = "titles = [\"pay roll\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\npatterns = ['jb-\\d+']";
        let texts = [
            r#"June\n\\id \"%4a\""#.to_string(),
            r"C:\\new\bay\\temp\%20x \\server\share\&amp;".into(),
            r"sed -e 's/\(a\)\/\&/\1\%d/g' {} \; \%41 \&lt;".into(),
            r#"^(?:\\.|[^\\"])*\u{1F600}\x1b\[0m\p{L}\$%{x}"#.into(),
            r"\frac{100\%}{\alpha} \& \begin{x} \\ \hline".into(),
            "\\".repeat(100_000),
            r"\%20\&amp;\\".repeat(10_000),
        ];
        for text in texts {
            let mut c = talk("/w", &[&text]);
            c.title = Some(text.clone());
            assert_eq!(left(rules, &c), Left::All, "{}", &text[..text.len().min(100)]);
            let tool = serde_json::json!({ "a": text }).to_string();
            assert!(list(rules).listen(&tool, Spot::Whole, &Heard::default()).is_empty());
        }
    }

    /// An id or a link can be escaped many times without a name in it.
    #[test]
    fn deep_escapes_alone_hide_nothing() {
        let deep = |levels: usize| format!("agent%{}3Aa1/b2", "25".repeat(levels));
        let rules = "titles = [\"pay roll\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\npatterns = ['jb-\\d+']";
        for levels in [1, 5, 9, 40] {
            let mut c = talk("/w", &[&deep(levels)]);
            c.title = Some(deep(levels));
            assert_eq!(left(rules, &c), Left::All, "{levels}");
        }
        // Nobody knows what is below.
        let list = list(rules);
        for text in [deep(70), deep(100_000)] {
            assert_eq!(left(rules, &talk("/w", &[&text])), Left::Nothing);
            assert_eq!(left(rules, &talk(&format!("/{text}"), &["fine"])), Left::Nothing);
            let heard = list.listen(&serde_json::json!({ "a": text }).to_string(), Spot::Aside, &Heard::default());
            assert!(list.hides(&["/w".into()], &heard));
            let mut c = talk("/w", &["fine"]);
            c.title = Some(text);
            assert_eq!(left("titles = [\"pay roll\"]", &c), Left::Nothing);
        }
    }

    /// An escaped name is not the place of a folder, so it opens no exception.
    #[test]
    fn an_escaped_folder_is_no_exception() {
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\nexcept_folders = [\"/w/shop\"]";
        assert_eq!(left(rules, &talk("/w/shop", &["Juniper Bay"])), Left::All);
        assert_eq!(left(rules, &talk("/w%2Fshop", &["Juniper Bay"])), Left::Nothing);
        assert_eq!(left(rules, &talk("/w/sh%6Fp", &["Juniper Bay"])), Left::Nothing);
    }

    #[test]
    fn a_mistake_is_named_without_its_text() {
        for (text, at) in [
            (
                "[[terms]]\npatterns = ['ok1', 'secret(?=name)']",
                "terms section 1, patterns, number 2: is not a valid pattern: look-around",
            ),
            ("[[terms]]\npatterns = ['(secret']", "terms section 1, patterns, number 1"),
            ("[[terms]]\npatterns = ['(secret)?']", "terms section 1, patterns, number 1: matches an empty text"),
            ("[[terms]]\npatterns = ['(secret\\w{1000}){1000}']", "terms section 1, patterns, number 1: is too large"),
            ("[[terms]]\nwords = [\"secret\"]\n[[terms]]\nwords = [\"se\"]", "terms section 2, words, number 1"),
            ("titles = [\"secret\"]\nsecret = 1", "line 2: unknown field"),
            ("titles = \"secret\"", "line 1"),
            ("titles = [\"a\",\n \"secret]", "line 2"),
            ("folders = [\"~secret\"]", "folders, number 1"),
            ("folders = [\"/a\", \"/secret/..\"]", "folders, number 2"),
        ] {
            let why = parse(text).unwrap_err();
            assert!(why.contains(at) && !why.contains("secret"), "{why}");
        }
    }

    /// Mixing an inert HTML entity and an inert `%XX`
    /// code in the same text must not be skipped by `squeeze::may_have`.
    #[test]
    fn mixed_inert_entity_and_percent_is_not_skipped_by_prefilter() {
        for (word, text) in [("amp Bay", "lantern &amp; %20Bay"), ("amp Bay", "lantern &amp;%2FBay")] {
            let rules = format!("[[terms]]\nwords = [\"{word}\"]");
            let ex = list(&rules);
            assert!(
                may_have(text, false, |s| ex.any.is_match(s)),
                "may_have wrongly returned false for word={word:?} text={text:?}"
            );
            assert!(!ex.listen(text, Spot::Whole, &Heard::default()).is_empty(), "word={word:?} text={text:?}");
            let tool = serde_json::json!({"a": text}).to_string();
            assert!(
                may_have(&tool, true, |s| ex.any.is_match(s)),
                "may_have(json) wrongly returned false for word={word:?} tool={tool:?}"
            );
            assert!(!ex.listen(&tool, Spot::Whole, &Heard::default()).is_empty(), "word={word:?} tool={tool:?}");
        }
        // Any mixed inert HTML entity + inert %XX text must fall through to exact comparison.
        let ex = list("[[terms]]\nwords = [\"lt Bay\", \"quot Bay\", \"nbsp Bay\"]");
        for text in ["lantern &lt; %20Bay", "lantern &quot;%2FBay", "lantern &nbsp;%20Bay"] {
            assert!(may_have(text, false, |s| ex.any.is_match(s)), "expected may_have=true for {text:?}");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 2_000, ..ProptestConfig::default() })]

        /// Compares `squeeze::may_have` ("no") against the exact comparison over
        /// mixed escape layers, including entities with and without `;`, `%XX`,
        /// `\u` and other backslash escapes, nested depths, and rule words
        /// containing entity names ("amp", "lt", "quot", "nbsp").
        #[test]
        fn prefilter_never_says_no_when_exact_matches_over_mixed_layers(
            parts in prop::collection::vec(prop::sample::select(vec![
                "Bay", "amp", "lt", "quot", "nbsp", "lantern", " ",
                "&amp;", "&amp", "&lt;", "&lt", "&quot;", "&quot", "&nbsp;", "&nbsp", "&#32;", "&#32",
                "%20", "%2F", "%25", "%61", "%",
                "\\n", "\\\\n", "\\t", "\\u0020", "\\\\u0020", "\\u0061", "\\x20", "\\\\", "\\", "%\\u0032\\u0030", "%2\\u0030", "\\u0026amp;", "&amp;nbsp;", "\\u002520", "+", "\\/", "&copy;", "%C2%A0", "&#x20;", "&", ";", "-", "\u{e9}", "&Tab;", "\\&amp;", "%5C", "%26amp;", "\u{200b}", "&zwnj;", "&shy;", "\n", "u0020", "x20", "20",
            ]), 1..10),
            depth in 0..3usize,
        ) {
            let mut record: String = parts.into_iter().collect();
            for _ in 0..depth {
                record = serde_json::json!({"a": ["x", record], "b": 1}).to_string();
            }
            let ex = list(
                "[[terms]]\nwords = [\"amp Bay\", \"lt Bay\", \"quot Bay\", \"nbsp Bay\", \"amp lt\", \"Bay quot\"]\n"
            );
            let mut exact = false;
            let mut hear = |_: &str, text: &str| exact |= ex.find(text, &[0]).is_none_or(|f| !f.is_empty());
            if !json::texts(&record, &mut hear) {
                hear("", &record);
            }
            if exact {
                prop_assert!(
                    may_have(&record, json::is_json(&record), |s| ex.any.is_match(s)),
                    "prefilter missed exact json match: {record:?}"
                );
            }
            let plain = ex.find(&record, &[0]).is_none_or(|f| !f.is_empty());
            if plain {
                prop_assert!(
                    may_have(&record, false, |s| ex.any.is_match(s)),
                    "prefilter missed exact plain match: {record:?}"
                );
            }
        }
    }

    /// Rules from a request are added to the ones here.
    #[test]
    fn more_rules_only_hide_more() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list.toml");
        std::fs::write(&path, "titles = [\"pay roll\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        let env = Env { home: "/home/me".into(), ..Env::default() };
        let load = |more| Exclusions::load(path.to_str(), more, &env);
        let both =
            load(Some("hidden_text = false\n[[terms]]\nwords = [\"Copper Field\"]\nhide = \"messages\"\n")).unwrap();
        let left = |said: &[&str]| both.apply(&mut talk("/w", said), &[], &[]);
        assert_eq!(left(&["fine", "Juniper Bay"]), Left::Nothing);
        assert_eq!(left(&["fine", "Copper Field"]), SOME);
        assert_eq!(left(&["fine"]), Left::All);
        assert!(both.needs_hidden_text());
        for bad in ["", "# nothing", "words = 1", "[[terms]]\npatterns = ['(']"] {
            assert!(load(Some(bad)).is_err(), "{bad}");
        }
    }

    /// Three correct levels, where the last one writes only a digit of the code below.
    #[test]
    fn a_backslash_stays_before_a_code_whose_digits_are_escaped() {
        let ex = list("[[terms]]\nwords = [\"Cedar Creek\"]");
        for text in [
            r"cedar\%7&#56;2Fcreek",
            r"cedar\%&#55;82Fcreek",
            r"cedar\%7&#56;&#50;Fcreek",
            r"c\%7&#56;65dar creek",
            r"c\%&#55;5&#48;065dar creek",
            r"c\%u00&#55;865dar creek",
            r"c\%7\u003865dar creek",
            r"c\&#x7&#56;;65dar creek",
            r"c\&#12&#48;;65dar creek",
            r"c\&#0012&#48;;65dar creek",
            r"c\%7%3865dar creek",
        ] {
            assert!(!ex.listen(text, Spot::Whole, &Heard::default()).is_empty(), "{text}");
            let record = serde_json::json!({ "a": text }).to_string();
            assert!(!ex.listen(&record, Spot::Whole, &Heard::default()).is_empty(), "{record}");
        }
        assert!(ex.listen(r"cedar\%7&#56;2Fcreel", Spot::Whole, &Heard::default()).is_empty());
    }

    type Form = (char, fn(char) -> String);

    /// The ways to write one character, and the sign that each has to escape itself.
    const FORMS: [Form; 11] = [
        ('%', |c| format!("%{:02X}", u32::from(c))),
        ('%', |c| format!("%u{:04x}", u32::from(c))),
        ('&', |c| format!("&#{};", u32::from(c))),
        ('&', |c| format!("&#{:040};", u32::from(c))),
        ('&', |c| format!("&#x{:x};", u32::from(c))),
        ('&', |c| match c {
            '&' => "&amp;".into(),
            '%' => "&percnt;".into(),
            '#' => "&num;".into(),
            ';' => "&semi;".into(),
            '\\' => "&bsol;".into(),
            ' ' => "&nbsp;".into(),
            _ => format!("&#X{:06X};", u32::from(c)),
        }),
        ('\\', |c| format!("\\u{:04x}", u32::from(c))),
        ('\\', |c| format!("\\x{:02X}", u32::from(c))),
        // Such as JSON: a short form for the sign and other punctuation.
        ('\\', |c| if c.is_ascii_punctuation() { format!("\\{c}") } else { format!("\\u{:04X}", u32::from(c)) }),
        ('\\', |c| if c == '\\' { "\\\\".into() } else { format!("\\x{:02x}", u32::from(c)) }),
        ('\\', |c| if c == '\\' { "\\\\".into() } else { format!("\\u{:04x}", u32::from(c)) }),
    ];

    /// One level of a correct encoder. It always escapes its own sign, and the
    /// characters that `is_chosen` names.
    fn level(text: &str, form: usize, is_chosen: impl Fn(usize) -> bool) -> String {
        let (sign, write) = FORMS[form];
        let chars = text.chars().enumerate();
        chars.map(|(i, c)| if c == sign || is_chosen(i) { write(c) } else { c.into() }).collect()
    }

    /// Two levels, without exception: each form in each other one, and each choice of
    /// characters of the inner escape and of its neighbours.
    #[test]
    fn every_mix_of_two_levels_is_read() {
        let ex = list("[[terms]]\nwords = [\"cedar creek\"]");
        let (mut count, mut missed) = (0, vec![]);
        for (form, (_, write)) in FORMS.iter().enumerate() {
            for (before, c, after) in [("ce", 'd', "ar creek"), ("cedar", ' ', "creek")] {
                let one = write(c);
                // Of forty digits, the last ones stand for all zeros before them.
                let hidden = one.len().saturating_sub(10);
                for outer in 0..FORMS.len() {
                    for which in 0..1u32 << (one.len() - hidden + 2) {
                        let first = before.len() - 1;
                        let place = |i: usize| match i.checked_sub(first) {
                            Some(0) => Some(0),
                            Some(i) if i > hidden => Some(i - hidden),
                            _ => None,
                        };
                        let text = level(&format!("{before}{one}{after}"), outer, |i| {
                            place(i).is_some_and(|at| at < 32 && which >> at & 1 == 1)
                        });
                        count += 1;
                        if ex.listen(&text, Spot::Whole, &Heard::default()).is_empty() {
                            missed.push((form, outer, text));
                        }
                    }
                }
            }
        }
        assert!(missed.is_empty(), "{} of {count}: {:?}", missed.len(), &missed[..missed.len().min(5)]);
    }

    /// Three levels, with choices by chance. The last one also writes single digits of
    /// the codes below it.
    #[test]
    fn mixes_of_three_levels_are_read() {
        let ex = list("[[terms]]\nwords = [\"cedar creek\"]");
        let total: u64 = std::env::var("THREADGREP_LEVELS").ok().and_then(|n| n.parse().ok()).unwrap_or(20_000);
        let depth: usize = std::env::var("THREADGREP_DEPTH").ok().and_then(|n| n.parse().ok()).unwrap_or(3);
        let mut state = 0x5eed_c0de_u64;
        let mut next = |most: usize| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % most
        };
        let mut missed = vec![];
        for _ in 0..total {
            let mut text = String::from("cedar creek");
            let mut forms = vec![];
            for _ in 0..depth {
                let (form, rate) = (next(FORMS.len()), [3, 8, 20, 60][next(4)]);
                let len = text.chars().count();
                let chosen: Vec<bool> = (0..len).map(|_| next(100) < rate).collect();
                text = level(&text, form, |i| chosen[i]);
                forms.push(form);
            }
            if ex.listen(&text, Spot::Whole, &Heard::default()).is_empty() {
                missed.push((forms, text));
            }
        }
        missed.sort_by_key(|(_, text)| text.len());
        assert!(missed.is_empty(), "{} of {total}: {:?}", missed.len(), &missed[..missed.len().min(5)]);
    }

    /// Found by an independent list of three levels: digits that are escaped behind two
    /// backslashes, and a number with many zeros.
    #[test]
    fn escaped_digits_have_no_limit() {
        let ex = list("[[terms]]\nwords = [\"cedar creek\"]");
        let zeros = "0".repeat(500);
        for text in [
            r"cedar \\\u&#48;0750063reek".to_owned(),
            r"cedar \\\x&#54;3reek".into(),
            format!(r"cedar\&#{zeros}12&#48;;2Fcreek"),
            format!(r"cedar\&#{zeros}9&#50;;x2Fcreek"),
        ] {
            assert!(!ex.listen(&text, Spot::Whole, &Heard::default()).is_empty(), "{text}");
        }
    }

    fn verify_pattern_matcher_against_plain(trials: usize) {
        let raw_patterns: Vec<String> = vec![
            r"\bfoo\b".into(),
            r"\b(a|ab)\b".into(),
            r"\b(a b|b)\b".into(),
            r"\bsecret[-_ ]?token\b".into(),
            r"\bzz-\d{4}\b".into(),
            r"\büber\b".into(),
            r"\b東京\b".into(),
            r"\bcafé\b".into(),
            r"\bkelvin\b".into(),
            r"^\bfoo\b$".into(),
            r"(?m)^\bbar\b$".into(),
            r"\Bfoo\B".into(),
            r"\b{start}baz\b{end}".into(),
            r"\bfoo[a-z]+\b".into(),
            r"\ba.*b\b".into(),
            r"plain_literal".into(),
            // Hebrew, Arabic, Thai, Vietnamese, Devanagari with combining marks (NFD + NFC).
            "\\b\u{05e9}\u{05c1}\u{05b8}\u{05dc}\u{05d5}\u{05b9}\u{05dd}\\b".into(),
            "\\b\u{0628}\u{064e}\u{0651}\u{0627}\\b".into(),
            "\\b\u{0e1b}\u{0e38}\u{0e48}\\b".into(),
            "\\btie\u{0302}\u{0301}ng\\b".into(),
            "\\b\u{0915}\u{093c}\u{094d}\u{0937}\\b".into(),
        ];
        let mut patterns: Vec<String> = Vec::new();
        for p in raw_patterns {
            let composed: String = p.nfc().collect();
            patterns.push(p);
            if composed != *patterns.last().unwrap() {
                patterns.push(composed);
            }
        }
        let size = PATTERN_SIZE * patterns.len();
        let plain = RegexSetBuilder::new(&patterns).case_insensitive(true).size_limit(size).build().unwrap();
        let fast = PatternMatcher::new(&patterns, size).unwrap();
        let rules: Vec<TermRule> = (0..patterns.len())
            .map(|i| TermRule {
                terms: vec![],
                patterns: i..i + 1,
                hide: Hide::Conversation,
                only: None,
                except: Folders(vec![]),
            })
            .collect();
        let all_idx: Vec<usize> = (0..patterns.len()).collect();

        let check_one = |text: &str| {
            let expected = plain.matches(text);
            let mut got = BTreeSet::new();
            fast.match_rules(text, &all_idx, &rules, &mut got);
            for (i, pat) in patterns.iter().enumerate() {
                assert_eq!(got.contains(&i), expected.matched(i), "pattern {i} ({pat}) mismatch on text {text:?}");
            }
        };
        let check = |text: &str| {
            // Check all four forms used by Exclusions::find: stored, composed, accents apart (NFD), plain.
            let composed = (!text.is_ascii()).then(|| text::plain_letters(text));
            let plain_form = composed.as_ref().map(|c| text::normalize(c, true).replace(is_invisible, ""));
            let apart: Option<String> = composed.as_ref().map(|c| c.nfd().collect());
            let forms = [Some(text), composed.as_deref(), apart.as_deref(), plain_form.as_deref()];
            for form in forms.into_iter().flatten() {
                check_one(form);
            }
        };

        // Hand-crafted edge cases: accents, combining marks, CJK, emoji,
        // Hebrew, Arabic, Thai, Vietnamese, Devanagari in NFC, NFD, and shuffled mark order,
        // special Unicode case-folding (ſ, K, ß, İ), overlapping hits, anchors, \B.
        for text in [
            "",
            "foo",
            "foobar",
            "xfoo",
            "foox",
            "éfoo",
            "fooé",
            "foo\u{0301}",
            "e\u{0301}foo",
            "x\u{0301}foo\u{0301}y",
            " 🚀 foo 🚀 ",
            "👨‍👩‍👧‍👦foo👨‍👩‍👧‍👦",
            "ab",
            "xab",
            "xa b",
            "a b",
            "ſecret_token",
            " \u{017f}ecret token ",
            "x\u{017f}ecret_token",
            " \u{212a}elvin ",
            "x\u{212a}elvin",
            " über ",
            "xüber",
            "überx",
            "—über—",
            "東京",
            "a東京b",
            " 東京 ",
            "café",
            "cafe\u{0301}",
            "xfoo\nbar\nfoo",
            "xfooy",
            "zz-1234",
            "zz-١٢٣٤",
            "xzz-1234",
            "xab y ab z",
            "xfoobar baz",
            "plain_literal",
            // Hebrew (NFC, NFD, shuffled shin-dot/qamats)
            " \u{fb2a}\u{05b8}\u{05dc}\u{05d5}\u{05b9}\u{05dd} ",
            " \u{05e9}\u{05c1}\u{05b8}\u{05dc}\u{05d5}\u{05b9}\u{05dd} ",
            " \u{05e9}\u{05b8}\u{05c1}\u{05dc}\u{05d5}\u{05b9}\u{05dd} ",
            // Arabic (fatha+shadda and swapped shadda+fatha)
            " \u{0628}\u{064e}\u{0651}\u{0627} ",
            " \u{0628}\u{0651}\u{064e}\u{0627} ",
            // Thai (sara u + mai ek and swapped mai ek + sara u)
            " \u{0e1b}\u{0e38}\u{0e48} ",
            " \u{0e1b}\u{0e48}\u{0e38} ",
            // Vietnamese (NFC, NFD, swapped circumflex/acute)
            " ti\u{1ebf}ng ",
            " tie\u{0302}\u{0301}ng ",
            " tie\u{0301}\u{0302}ng ",
            // Devanagari (NFC, NFD, swapped nukta/virama)
            " \u{0958}\u{094d}\u{0937} ",
            " \u{0915}\u{093c}\u{094d}\u{0937} ",
            " \u{0915}\u{094d}\u{093c}\u{0937} ",
        ] {
            check(text);
        }

        // Randomized Unicode corpus including Hebrew, Arabic, Thai, Vietnamese, Devanagari marks.
        let pieces = [
            " ",
            "\n",
            "-",
            "_",
            "/",
            ".",
            "—",
            "😀",
            "🚀",
            "👨‍👩‍👧‍👦",
            "a",
            "b",
            "x",
            "foo",
            "bar",
            "baz",
            "ab",
            "secret",
            "\u{017f}ecret",
            "token",
            "kelvin",
            "\u{212a}elvin",
            "zz-",
            "1234",
            "١٢٣٤",
            "über",
            "ÜBER",
            "café",
            "cafe\u{0301}",
            "e\u{0301}",
            "\u{0301}",
            "東京",
            "日本語",
            "ß",
            "İ",
            "plain_literal",
            "foobar",
            "xfooy",
            "\u{05e9}\u{05b8}\u{05c1}\u{05dc}\u{05d5}\u{05b9}\u{05dd}",
            "\u{0628}\u{0651}\u{064e}\u{0627}",
            "\u{0e1b}\u{0e48}\u{0e38}",
            "tie\u{0301}\u{0302}ng",
            "ti\u{1ebf}ng",
            "\u{0915}\u{094d}\u{093c}\u{0937}",
            "\u{05c1}",
            "\u{05b8}",
            "\u{064e}",
            "\u{0651}",
            "\u{0e38}",
            "\u{0e48}",
            "\u{0302}",
            "\u{093c}",
            "\u{094d}",
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |n: usize| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % n
        };
        let mut buf = String::with_capacity(256);
        for _ in 0..trials {
            buf.clear();
            let count = 1 + next(10);
            for _ in 0..count {
                buf.push_str(pieces[next(pieces.len())]);
            }
            check(&buf);
        }
    }

    #[test]
    fn exclusions_listen_matches_combining_mark_scripts_in_all_forms() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "hebrew",
                "\u{05e9}\u{05c1}\u{05b8}\u{05dc}\u{05d5}\u{05b9}\u{05dd}",
                &[
                    "note \u{fb2a}\u{05b8}\u{05dc}\u{05d5}\u{05b9}\u{05dd} end",
                    "note \u{05e9}\u{05c1}\u{05b8}\u{05dc}\u{05d5}\u{05b9}\u{05dd} end",
                    "note \u{05e9}\u{05b8}\u{05c1}\u{05dc}\u{05d5}\u{05b9}\u{05dd} end",
                ],
            ),
            (
                "arabic",
                "\u{0628}\u{064e}\u{0651}\u{0627}\u{0628}",
                &[
                    "note \u{0628}\u{064e}\u{0651}\u{0627}\u{0628} end",
                    "note \u{0628}\u{0651}\u{064e}\u{0627}\u{0628} end",
                ],
            ),
            (
                "thai",
                "\u{0e1b}\u{0e38}\u{0e48}\u{0e19}\u{0e21}",
                &[
                    "note \u{0e1b}\u{0e38}\u{0e48}\u{0e19}\u{0e21} end",
                    "note \u{0e1b}\u{0e48}\u{0e38}\u{0e19}\u{0e21} end",
                ],
            ),
            (
                "vietnamese",
                "vie\u{0302}\u{0323}t",
                &["note vi\u{1ec7}t end", "note vie\u{0302}\u{0323}t end", "note vie\u{0323}\u{0302}t end"],
            ),
            (
                "devanagari",
                "\u{0915}\u{093c}\u{094d}\u{0937}\u{092e}",
                &[
                    "note \u{0958}\u{094d}\u{0937}\u{092e} end",
                    "note \u{0915}\u{093c}\u{094d}\u{0937}\u{092e} end",
                    "note \u{0915}\u{094d}\u{093c}\u{0937}\u{092e} end",
                ],
            ),
        ];

        for (label, token, texts) in cases {
            let word_ex = list(&format!("[[terms]]\nwords = [\"{token}\"]"));
            let pat_ex = list(&format!("[[terms]]\npatterns = ['\\b{token}\\b']"));
            for text in *texts {
                assert!(
                    !word_ex.listen(text, Spot::Whole, &Heard::default()).is_empty(),
                    "{label} word rule missed {text:?}"
                );
                assert!(
                    !pat_ex.listen(text, Spot::Whole, &Heard::default()).is_empty(),
                    "{label} pattern rule missed {text:?}"
                );
            }
        }
    }

    #[test]
    fn pattern_matcher_matches_plain_regex_on_unicode_and_boundaries() {
        verify_pattern_matcher_against_plain(20_000);
    }

    #[test]
    #[ignore = "stress test over 1,000,000 random Unicode texts"]
    fn pattern_matcher_matches_plain_regex_one_million_random_texts() {
        let trials = std::env::var("THREADGREP_REGEX_TRIALS").ok().and_then(|s| s.parse().ok()).unwrap_or(1_000_000);
        verify_pattern_matcher_against_plain(trials);
    }
}
