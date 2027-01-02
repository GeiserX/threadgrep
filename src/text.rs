//! Splitting a wording into search terms, finding them, and showing the result.

use crate::config::{Language, Scoring};
use std::borrow::Cow;
use unicode_normalization::char::{decompose_canonical, is_combining_mark};
use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

/// Words too common to say anything about a topic. A list leaves out words that
/// mean something else in English or in code, such as Spanish "todo" and "son".
const WORDS: &[(&str, &str)] = &[
    (
        "en",
        "a an and are as at be but by can did do does for from had has have he her him his how i if in is it its \
         me my not of on or our she should so that the their them then there they this to was we were what when \
         where which who why will with would you your about said talked",
    ),
    (
        "es",
        "al algo como con cual cuando de del donde el ella ellos en entre era es esa ese eso esta estaba este esto fue ha \
         hay hice la las le lo los me mi muy nos o para pero por porque que quien se ser si sin sobre su sus te tenia un \
         una y ya yo",
    ),
    (
        "fr",
        "au aux avec ce ces cette comment dans de des du elle en est et eu il ils je la le les leur lui mais nous on \
         ou par pas pour pourquoi quand que quel quelle qui sa se ses sur un une vous y etait",
    ),
    (
        "de",
        "aber als auch auf aus bei das dem den der des dich du ein eine einem einen einer er es fur ich ihr im in \
         ist kann mein mich mir mit nach nicht oder sich sie sind uber um und uns von vor wann warum wenn wer wie \
         wir wird wo wurde zu zum zur",
    ),
    (
        "pt",
        "ao aos as com como da das de do dos e ela ele em era essa esse esta este eu foi isso isto na nas no nos o \
         onde os ou para pela pelo por porque quando que quem se sem ser seu sua um uma voce",
    ),
    (
        "it",
        "al alla che chi ci con cosa da dal dei del della di dove e ed era gli ha ho i il in la le lo ma mi nel \
         nella non o per perche piu quando quella quello questa questo se si sono su sul un una",
    ),
];

pub const LANGUAGES: [&str; 6] = ["en", "es", "fr", "de", "pt", "it"];

pub fn stop_words(language: &str) -> Option<impl Iterator<Item = &'static str>> {
    WORDS.iter().find(|(name, _)| *name == language).map(|(_, words)| words.split_whitespace())
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The whole word around this place, with every `_` in it.
pub fn whole_word(low: &str, at: usize) -> &str {
    let from = low[..at].char_indices().rev().take_while(|(_, c)| word_char(*c)).last().map_or(at, |(i, _)| i);
    let end = low[at..].find(|c| !word_char(c)).map_or(low.len(), |i| at + i);
    &low[from..end]
}

/// Lower case and, when `fold` is set, Latin letters without their accents.
pub(crate) fn normal_char(c: char, fold: bool, out: &mut impl FnMut(char)) {
    for l in c.to_lowercase() {
        let l = if l == 'ς' { 'σ' } else { l };
        if !fold || l.is_ascii() {
            out(l);
        } else if ('\u{300}'..='\u{36f}').contains(&l) {
            // An accent stored as its own character.
        } else {
            let (mut base, mut marks) = (None, true);
            decompose_canonical(l, |d| {
                if base.is_none() {
                    base = Some(d);
                } else {
                    marks &= is_combining_mark(d);
                }
            });
            match base {
                Some(b) if marks && b.is_ascii_alphabetic() => out(b),
                _ => out(l),
            }
        }
    }
}

/// Letters and their marks as one character. macOS likes to store them apart.
pub fn compose(text: &str) -> Cow<'_, str> {
    if text.is_ascii() || is_nfc_quick(text.chars()) == IsNormalized::Yes {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(text.nfc().collect())
    }
}

/// The text in Unicode form NFKC, with wide letters, ligatures and the like as plain ones.
///
/// An ASCII character never changes and never joins what is before it. So only the
/// others are looked up, each with the ASCII character that a mark can follow.
pub fn plain_letters(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.bytes().position(|b| !b.is_ascii()) {
        let from = first.saturating_sub(1);
        let len = rest[first..].bytes().position(|b| b.is_ascii()).unwrap_or(rest.len() - first);
        out.push_str(&rest[..from]);
        out.extend(rest[from..first + len].nfkc());
        rest = &rest[first + len..];
    }
    out + rest
}

/// The form in which wordings and messages are compared.
pub fn normalize(text: &str, fold: bool) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(text.len());
    let text = compose(text);
    let mut rest: &str = &text;
    // Most text is long runs of ASCII with a few other characters between.
    while !rest.is_empty() {
        let ascii = rest.bytes().position(|b| !b.is_ascii()).unwrap_or(rest.len());
        let from = out.len();
        out.push_str(&rest[..ascii]);
        out[from..].make_ascii_lowercase();
        rest = &rest[ascii..];
        if let Some(c) = rest.chars().next() {
            normal_char(c, fold, &mut |n| out.push(n));
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

fn split(low: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut chars = low.chars().peekable();
    while let Some(c) = chars.next() {
        let joins = matches!(c, '.' | '_' | '/' | '#' | '-') && chars.peek().is_some_and(|n| n.is_alphanumeric());
        if c.is_alphanumeric() || (!word.is_empty() && joins) {
            word.push(c);
        } else if !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    let mut seen = std::collections::HashSet::new();
    words.retain(|w| seen.insert(w.clone()));
    words
}

/// The search terms of a wording: normalized, each once, without common words
/// unless there is nothing else. `re-run`, `v1.2` and `src/main` are one term.
pub fn terms(query: &str, language: &Language, fold: bool) -> Vec<String> {
    let mut words = split(&normalize(query, fold));
    let mut stop: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut add = |name: &str| stop.extend(stop_words(name).into_iter().flatten().map(str::to_owned));
    for name in &language.languages {
        if name != "auto" {
            add(name);
            continue;
        }
        // English always, and one more language when the wording has at least
        // two words that are common there and not in English.
        let english: Vec<&str> = stop_words("en").into_iter().flatten().collect();
        let other = LANGUAGES[1..]
            .iter()
            .map(|l| {
                let list: Vec<&str> = stop_words(l).into_iter().flatten().collect();
                let hits = words.iter().filter(|w| list.contains(&w.as_str()) && !english.contains(&w.as_str()));
                (hits.count(), std::cmp::Reverse(*l))
            })
            .max();
        add("en");
        if let Some((2.., std::cmp::Reverse(l))) = other {
            add(l);
        }
    }
    stop.extend(language.extra_stop_words.iter().map(|w| normalize(w, fold)));
    for word in &language.keep_words {
        stop.remove(&normalize(word, fold));
    }
    if words.iter().any(|w| !stop.contains(w)) {
        words.retain(|w| !stop.contains(w));
    }
    words
}

/// True when two different words are one slip apart: one letter added, dropped
/// or changed, or two neighbours swapped.
pub fn one_slip(a: &[u8], b: &[u8]) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if long.len() - short.len() > 1 {
        return false;
    }
    let start = short.iter().zip(long).take_while(|(x, y)| x == y).count();
    let end = short[start..].iter().rev().zip(long[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let left = short.len() - start - end;
    if short.len() == long.len() {
        left == 1 || (left == 2 && short[start] == long[start + 1] && short[start + 1] == long[start])
    } else {
        left == 0
    }
}

/// The number of edits between two short words, when it is at most `max`.
pub fn distance(a: &str, b: &str, max: usize) -> Option<usize> {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let next = (diagonal + usize::from(x != *y)).min(row[j] + 1).min(row[j + 1] + 1);
            diagonal = std::mem::replace(&mut row[j + 1], next);
        }
    }
    row.last().copied().filter(|d| *d <= max)
}

/// What the forms of a word have in common: "fail" for "fails", "failed" and
/// "failing". The root is the start of the word, except that "y" stands for the
/// "ies" of "queries". `None` for words that have no such forms.
pub(crate) fn root(word: &str) -> Option<(&str, bool)> {
    let vowel = |w: &str| w.bytes().any(|b| b"aeiouy".contains(&b));
    if word.len() < 3 || !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    if let Some(short) = word.strip_suffix("ies").or_else(|| word.strip_suffix("ied"))
        && short.len() > 2
    {
        return Some((short, true));
    }
    let mut left = word;
    if let Some(one) = left.strip_suffix('s')
        && one.len() > 2
        && !one.ends_with(['s', 'u', 'i'])
    {
        left = one;
    }
    if let Some(short) = left.strip_suffix("ing").or_else(|| left.strip_suffix("ed"))
        && short.len() > 2
        && vowel(short)
    {
        left = short;
    } else if let Some(short) = left.strip_suffix('y')
        && short.len() > 2
    {
        return Some((short, true));
    }
    if let Some(short) = left.strip_suffix('e')
        && short.len() > 3
    {
        left = short;
    }
    // "stopped" and "stop", "installs" and "installed".
    if let [.., a, b] = left.as_bytes()
        && a == b
        && left.len() > 3
    {
        left = &left[..left.len() - 1];
    }
    Some((left, false))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seen {
    AsWritten,
    OtherForm,
}

/// Finds one term in normalized text. A short term must be a whole word ("mit"
/// is not in "commit"); a longer one also matches inside a word. With `forms`,
/// other forms of the term match as whole words.
pub struct Finder {
    term: String,
    /// Finds the term, or the root when other forms count too.
    find: memchr::memmem::Finder<'static>,
    root: Option<(String, bool)>,
    whole: bool,
}

impl Finder {
    /// The normalized search term.
    pub(crate) fn word(&self) -> &str {
        &self.term
    }

    pub fn new(term: &str, whole_word_below: usize, forms: bool) -> Self {
        let root = root(term).filter(|_| forms).map(|(r, y)| (r.to_owned(), y));
        let needle = root.as_ref().map_or(term, |r| &r.0);
        Self {
            term: term.to_owned(),
            find: memchr::memmem::Finder::new(needle.as_bytes()).into_owned(),
            whole: term.chars().count() < whole_word_below,
            root,
        }
    }

    pub fn find(&self, low: &str) -> Option<usize> {
        self.next(low, 0).map(|(at, _)| at)
    }

    /// The place of the term in a text that is not normalized, when it goes over this border.
    fn over(&self, text: &str, border: usize, fold: bool) -> Option<std::ops::Range<usize>> {
        // A letter can have its marks after it, each as a character.
        let most = self.term.chars().count() * 4;
        let ends = || text[border..].char_indices().take(most).map(|(i, c)| border + i + c.len_utf8());
        let far = ends().last()?;
        let mut starts = text[..border].char_indices().rev().take(most).map(|(i, _)| i);
        let start = starts.find(|i| normalize(&text[*i..far], fold).starts_with(&self.term))?;
        // A term that ends before the border does not go over it.
        let ends_before = normalize(&text[start..border], fold).starts_with(&self.term);
        let end = ends().find(|end| normalize(&text[start..*end], fold).starts_with(&self.term));
        end.filter(|_| !ends_before).map(|end| start..end)
    }

    /// Whether the text has the term as written, or else only another form.
    pub fn seen(&self, low: &str) -> Option<Seen> {
        let mut from = 0;
        let mut seen = None;
        while let Some((at, as_written)) = self.next(low, from) {
            if as_written {
                return Some(Seen::AsWritten);
            }
            seen = Some(Seen::OtherForm);
            from = at + low[at..].chars().next().map_or(1, char::len_utf8);
        }
        seen
    }

    /// The first place from here on, and whether it has the term as written.
    fn next(&self, low: &str, mut from: usize) -> Option<(usize, bool)> {
        loop {
            let at = from + self.find.find(&low.as_bytes()[from..])?;
            let rest = &low[at..];
            let starts = !low[..at].chars().next_back().is_some_and(word_char);
            if let Some(after) = rest.strip_prefix(self.term.as_str())
                && (!self.whole || (starts && !after.chars().next().is_some_and(word_char)))
            {
                return Some((at, true));
            }
            if let Some((own, y)) = &self.root
                && starts
            {
                let end = rest.find(|c| !word_char(c)).unwrap_or(rest.len());
                if root(&rest[..end]).is_some_and(|r| r == (own.as_str(), *y)) {
                    return Some((at, false));
                }
            }
            from = at + rest.chars().next().map_or(1, char::len_utf8);
        }
    }
}

/// The terms that a misspelling may stand for, and a quick way to spot one.
pub struct Slips {
    /// Index of the term, and its bytes.
    terms: Vec<(usize, Vec<u8>)>,
    lengths: std::ops::RangeInclusive<usize>,
}

/// One bit for each of these bytes that belongs to a word: a letter, a digit, or a part of a
/// character that is not ASCII. The first byte is the lowest bit.
fn word_bits(bytes: &[u8; 64]) -> u64 {
    const ONES: u64 = u64::MAX / 255;
    const HIGH: u64 = ONES << 7;
    let mut bits = 0;
    for (i, eight) in bytes.as_chunks::<8>().0.iter().enumerate() {
        let all = u64::from_le_bytes(*eight);
        // Eight bytes at once. Without its high bit, no byte carries over into the next one.
        let low = all & !HIGH;
        let between = |x: u64, a: u8, z: u8| (x + ONES * u64::from(0x80 - a)) & !(x + ONES * u64::from(0x7f - z));
        let is_word = (all | between(low, b'0', b'9') | between(low | (ONES * 0x20), b'a', b'z')) & HIGH;
        bits |= ((is_word >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) << (8 * i);
    }
    bits
}

/// False when the word is certainly more than one slip from the term. One slip changes one
/// letter or two neighbours, so the start or the end of the term is still there.
fn may_be_slip(word: &[u8], term: &[u8]) -> bool {
    if term.len() < 5 {
        return true;
    }
    // Each pair alone, because to compare slices is a call.
    let ([a, b, ..], [.., y, z]) = (word, word) else { return true };
    let ([c, d, ..], [.., w, x]) = (term, term) else { return true };
    (a == c) & (b == d) | (y == w) & (z == x)
}

impl Slips {
    pub fn new(terms: &[String], scoring: &Scoring) -> Self {
        let terms: Vec<(usize, Vec<u8>)> = terms
            .iter()
            .enumerate()
            .filter(|(_, t)| scoring.typos && t.chars().count() >= scoring.typo_min_length)
            // A changed digit makes another number, not a misspelling.
            .filter(|(_, t)| t.bytes().all(|b| b.is_ascii_lowercase()))
            .map(|(i, t)| (i, t.clone().into_bytes()))
            .collect();
        let min = terms.iter().map(|t| t.1.len()).min().unwrap_or(usize::MAX);
        let max = terms.iter().map(|t| t.1.len()).max().unwrap_or(0);
        Self { terms, lengths: min.saturating_sub(1)..=max + 1 }
    }

    /// Calls `found` with each term that a word of the text is one slip from,
    /// and the word's position.
    pub fn scan(&self, low: &str, mut found: impl FnMut(usize, usize)) {
        if self.terms.is_empty() {
            return;
        }
        let bytes = low.as_bytes();
        let mut look = |from: usize, to: usize| {
            if self.lengths.contains(&(to - from)) {
                let word = &bytes[from..to];
                for (term, wanted) in &self.terms {
                    if may_be_slip(word, wanted) && one_slip(word, wanted) {
                        found(*term, from);
                    }
                }
            }
        };
        let mut start = None;
        let (whole, rest) = bytes.as_chunks::<64>();
        let mut last = [0; 64];
        last[..rest.len()].copy_from_slice(rest);
        for (i, part) in whole.iter().chain([&last]).enumerate() {
            let bits = word_bits(part);
            // Each place where a word begins or ends.
            let mut borders = bits ^ (bits << 1 | u64::from(start.is_some()));
            while borders != 0 {
                let at = i * 64 + borders.trailing_zeros() as usize;
                borders &= borders - 1;
                match start.take() {
                    Some(from) => look(from, at),
                    None => start = Some(at),
                }
            }
        }
    }
}

const BEFORE: usize = 50;
const WINDOW: usize = 200;

/// Where a text has the name, and not only as a part of a longer one: `probe_rollout` is not
/// `probe_rollout_old`, but it can be a part of a path.
pub fn name_at(low: &str, name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    let goes_on = |chars: &mut dyn Iterator<Item = char>| match chars.next() {
        Some('_' | '-') => chars.next().is_some_and(char::is_alphanumeric),
        next => next.is_some_and(char::is_alphanumeric),
    };
    let is_whole = |at: usize| {
        let (mut before, mut after) = (low[..at].chars().rev(), low[at + name.len()..].chars());
        !goes_on(&mut before) && !goes_on(&mut after)
    };
    let mut from = 0;
    while let Some(pos) = low[from..].find(name) {
        let at = from + pos;
        if is_whole(at) {
            return Some(at);
        }
        from = at + low[at..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// What an excerpt has to show.
pub enum Seek<'a> {
    Term(&'a Finder),
    /// A word with the capital letters that it has in the text.
    AsWritten(&'a str),
    /// A name in small letters, see `name_at`.
    Name(&'a str),
}

impl Seek<'_> {
    fn finder(&self) -> Option<&Finder> {
        if let Self::Term(finder) = self { Some(finder) } else { None }
    }

    /// Where it is in `flat`, as it is written.
    fn in_flat(&self, flat: &str) -> Option<usize> {
        let Self::AsWritten(word) = self else { return None };
        if word.is_empty() {
            return None;
        }
        let is_whole = |at: usize| {
            let (before, after) = (flat[..at].chars().next_back(), flat[at + word.len()..].chars().next());
            !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
        };
        let mut from = 0;
        while let Some(pos) = flat[from..].find(word) {
            let at = from + pos;
            if is_whole(at) {
                return Some(at);
            }
            from = at + flat[at..].chars().next().map_or(1, char::len_utf8);
        }
        None
    }

    /// Where it is in `low`, the same text in small letters.
    fn in_low(&self, low: &str) -> Option<usize> {
        match self {
            Self::Term(finder) => finder.find(low),
            Self::AsWritten(_) => None,
            Self::Name(name) => name_at(low, name),
        }
    }
}

/// The normal form of a text, and for each byte in it the character of the text that it comes
/// from, because the length can change.
fn with_places(text: &str, fold: bool) -> (String, Vec<usize>) {
    let (mut low, mut origins) = (String::with_capacity(text.len()), Vec::with_capacity(text.len()));
    for (i, c) in text.chars().enumerate() {
        normal_char(c, fold, &mut |n| {
            low.push(n);
            origins.resize(low.len(), i);
        });
    }
    (low, origins)
}

/// The part of a message where most of the terms are close together, on one
/// line and without control characters.
pub fn snippet(text: &str, sought: &[Seek], slips: Option<&Slips>, fold: bool, shown: usize) -> String {
    let piece = best_piece(text, sought, slips, fold);
    let cut = piece.as_ptr() != text.as_ptr();
    let flat = compose(&clean_line(piece)).into_owned();
    // In ASCII, each byte is one character.
    let (low, origins) = if flat.is_ascii() { (flat.to_ascii_lowercase(), vec![]) } else { with_places(&flat, fold) };
    let origin = |byte: usize| origins.get(byte).copied().unwrap_or(byte);
    let place = |one: &Seek| match one.in_flat(&flat) {
        Some(byte) => Some(flat[..byte].chars().count()),
        None => one.in_low(&low).map(origin),
    };
    let mut at: Vec<usize> = sought.iter().filter_map(place).collect();
    // An exact name says more than its parts and all other words.
    let name = |one: &Seek| if let Seek::Name(name) = one { Some((place(one)?, name.chars().count())) } else { None };
    let named: Vec<(usize, usize)> = sought.iter().filter_map(name).collect();
    let names: Vec<usize> = named.iter().map(|name| name.0).collect();
    if at.is_empty()
        && let Some(slips) = slips
    {
        slips.scan(&low, |_, byte| at.push(origin(byte)));
    }
    let near = |all: &[usize], i: usize| all.iter().filter(|&&j| i <= j && j < i + WINDOW).count();
    // A name that just fits needs the place of some words before it.
    let left =
        |i: usize| named.iter().filter(move |name| name.0 == i).filter_map(|name| shown.checked_sub(name.1)).min();
    let start_at = |i: usize| i.saturating_sub(BEFORE.min(shown / 4).min(left(i).unwrap_or(BEFORE)));
    // The names that the excerpt shows whole when it begins there.
    let whole = |i: usize| {
        let (from, to) = (start_at(i), start_at(i) + shown);
        named.iter().filter(|(at, long)| from <= *at && at + long <= to).count()
    };
    let start = at
        .iter()
        .max_by_key(|&&i| (whole(i), near(&names, i), near(&at, i), std::cmp::Reverse(i)))
        .map_or(0, |i| start_at(*i));
    let mut out = String::new();
    if start > 0 || cut {
        out.push('…');
    }
    let mut rest = flat.chars().skip(start);
    out.extend(rest.by_ref().take(shown));
    if rest.next().is_some() {
        out.push('…');
    }
    out
}

/// A message can be a pasted log of many megabytes. Only the piece with the
/// most terms is worth the work of finding the exact place.
fn best_piece<'a>(text: &'a str, sought: &[Seek], slips: Option<&Slips>, fold: bool) -> &'a str {
    const PIECE: usize = 32 << 10;
    // The pieces overlap, so that a word on a border is whole in one of them.
    const MORE: usize = 1 << 10;
    if text.len() <= PIECE * 2 {
        return text;
    }
    let is_name = |one: &&Seek| matches!(one, Seek::Name(_));
    let all = (sought.iter().filter(is_name).count(), 2 * sought.len());
    let mut best = ((0, 0), text);
    let mut rest = text;
    while !rest.is_empty() {
        let start = text.len() - rest.len();
        let end = start + rest.floor_char_boundary(PIECE + MORE);
        rest = &rest[rest.floor_char_boundary(PIECE)..];
        // A word that a border cuts is not the whole word. A longer run has no spaces, and a
        // term can be anywhere in it.
        let cut = |word: Option<usize>| word.filter(|len| *len < MORE).unwrap_or(0);
        let is_inside = |at: usize| {
            text[..at].chars().next_back().is_some_and(word_char) && text[at..].chars().next().is_some_and(word_char)
        };
        let piece = &text[start..end];
        let mut first = cut(piece.find(|c| !word_char(c)).filter(|_| is_inside(start)));
        let last =
            cut(piece.char_indices().rfind(|(_, c)| !word_char(*c)).map(|(i, c)| piece.len() - i - c.len_utf8()));
        let mut stop = piece.len() - if is_inside(end) { last } else { 0 };
        // The other piece has the whole word, but not always the rest of a term such as "x/cat".
        // An accent that is stored as its own character ends a word here too.
        for finder in sought.iter().filter_map(Seek::finder).filter(|f| !f.whole) {
            if first > 0 {
                first = finder.over(piece, first, fold).map_or(first, |term| term.start);
            }
            if stop < piece.len() {
                stop = finder.over(piece, stop, fold).map_or(stop, |term| term.end);
            }
        }
        let piece = &piece[first..stop];
        let low = normalize(piece, fold);
        // A misspelled word counts only where nothing else is found.
        let flat = compose(piece);
        let is_there = |one: &&Seek| one.in_low(&low).or_else(|| one.in_flat(&flat)).is_some();
        let mut found = 2 * sought.iter().filter(is_there).count();
        if let Some(slips) = slips.filter(|_| found == 0 && best.0 == (0, 0)) {
            slips.scan(&low, |_, _| found = 1);
        }
        // An exact name says more than its parts and all other words.
        let found = (sought.iter().filter(is_name).filter(is_there).count(), found);
        if found > best.0 || best.1.len() == text.len() {
            best = (found, piece);
        }
        if found == all {
            break;
        }
    }
    best.1
}

/// A control character, or a mark that reorders text or breaks the line.
pub fn is_steering(c: char) -> bool {
    let is_mark = matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    c.is_control() || is_mark
}

/// Removes everything that could drive a terminal: escape sequences, control
/// characters other than line break and tab, and marks that reorder text.
pub fn clean(text: &str) -> String {
    // Without a branch for each byte, because most text has nothing to remove.
    if text.bytes().fold(true, |all, b| all & (matches!(b, b' '..=b'~') | (b == b'\n') | (b == b'\t'))) {
        return text.to_owned();
    }
    clean_each(text)
}

fn clean_each(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\t' => out.push(c),
            '\u{1b}' | '\u{9b}' | '\u{9d}' => {
                let kind = match c {
                    '\u{9b}' => Some('['),
                    '\u{9d}' => Some(']'),
                    _ => chars.next_if(|n| ('\u{20}'..='\u{7e}').contains(n)),
                };
                match kind {
                    // Parameters, then one final character.
                    Some('[') => {
                        while chars.next_if(|n| ('\u{20}'..='\u{3f}').contains(n)).is_some() {}
                        chars.next_if(|n| ('\u{40}'..='\u{7e}').contains(n));
                    }
                    // Text up to BEL or ESC \. Stop at a line break, so that an
                    // unfinished sequence cannot swallow the message.
                    Some(']' | 'P' | '_' | '^' | 'X') => {
                        while let Some(n) = chars.next_if(|n| !matches!(n, '\n' | '\u{1b}')) {
                            if matches!(n, '\u{7}' | '\u{9c}') {
                                break;
                            }
                        }
                        if chars.peek() == Some(&'\u{1b}') {
                            let mut ahead = chars.clone();
                            ahead.next();
                            if ahead.next() == Some('\\') {
                                chars = ahead;
                            }
                        }
                    }
                    _ => {}
                }
            }
            c if is_steering(c) => {}
            c => out.push(c),
        }
    }
    out
}

/// [`clean`], on one line.
pub fn clean_line(text: &str) -> String {
    let text = clean(text);
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// The first `max` characters of a text on one line.
pub fn shorten(text: &str, max: usize) -> String {
    let head: String = text.chars().take(max * 4).collect();
    let line = clean_line(&head);
    if line.chars().count() <= max {
        return line;
    }
    line.chars().take(max).chain(['…']).collect()
}

/// Quotes a word for a POSIX shell when it needs quoting.
pub fn shell_quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=@%+,".contains(c);
    // zsh reads a `=` at the start, and after a `:` in a variable, as the path of a program.
    let is_path = word.starts_with('=') || word.contains(":=");
    if !word.is_empty() && !is_path && word.chars().all(plain) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snippet(text: &str, finders: &[&Finder], slips: Option<&Slips>, fold: bool, shown: usize) -> String {
        let sought: Vec<Seek> = finders.iter().map(|f| Seek::Term(f)).collect();
        super::snippet(text, &sought, slips, fold, shown)
    }

    use proptest::prelude::*;

    fn found(term: &str, text: &str) -> bool {
        Finder::new(term, 4, false).find(text).is_some()
    }

    fn terms(query: &str) -> Vec<String> {
        super::terms(query, &Language::default(), true)
    }

    fn slip_terms(terms: &[&str], text: &str) -> Vec<usize> {
        let terms: Vec<String> = terms.iter().map(|t| t.to_string()).collect();
        let mut out = vec![];
        Slips::new(&terms, &Scoring::default()).scan(text, |i, _| out.push(i));
        out
    }

    #[test]
    fn terms_drop_common_words_and_keep_joined_ones() {
        assert_eq!(terms("How do I re-run the v1.2 build, in src/main?"), ["re-run", "v1.2", "build", "src/main"]);
        assert_eq!(terms("what is it"), ["what", "is", "it"]);
        assert_eq!(terms("build BUILD Build"), ["build"]);
        assert_eq!(terms("a_b _c_ -d- e--f"), ["a_b", "c", "d", "e", "f"]);
        assert!(terms("?! --").is_empty());
        assert_eq!(terms("Überprüfung 検索 한국어 й"), ["uberprufung", "検索", "한국어", "й"]);
    }

    #[test]
    fn stop_words_follow_the_language_of_the_wording() {
        assert_eq!(terms("cómo arreglé la caché del servidor"), ["arregle", "cache", "servidor"]);
        assert_eq!(terms("la build"), ["la", "build"]);
        assert_eq!(
            terms("diferencia entre rebase y merge sin conflictos"),
            ["diferencia", "rebase", "merge", "conflictos"]
        );
        // Both languages in one wording, with only one word that tells.
        let both = Language { languages: vec!["en".into(), "es".into()], ..Language::default() };
        assert_eq!(super::terms("why falla el deploy", &both, true), ["falla", "deploy"]);
        let only = |l: &str| Language { languages: vec![l.into()], ..Language::default() };
        assert_eq!(super::terms("the build", &only("es"), true), ["the", "build"]);
        let own =
            Language { extra_stop_words: vec!["Café".into()], keep_words: vec!["not".into()], ..Language::default() };
        assert_eq!(super::terms("not the café bug", &own, true), ["not", "bug"]);
        for (name, words) in WORDS {
            assert!(LANGUAGES.contains(name));
            assert_eq!(normalize(words, true), *words, "{name} must be stored in its normalized form");
        }
    }

    #[test]
    fn accents_match_with_and_without() {
        assert_eq!(normalize("CANCIÓN cancio\u{301}n Ñandú", true), "cancion cancion nandu");
        assert_eq!(normalize("Canción", false), "canción");
        for word in ["Йод", "プログラム", "한국어"] {
            assert_eq!(normalize(&word.nfd().collect::<String>(), true), normalize(word, true));
        }
        assert_eq!(normalize("한국어 Йод が", true), "한국어 йод が");
        assert_eq!(normalize("ΧΑΟΣ", false), normalize("χαος", false));
        assert_eq!(normalize("ΧΑΟΣ", true), normalize("χαος", true));
    }

    #[test]
    fn one_slip_is_one_slip() {
        for (a, b, want) in [
            ("release", "relaese", true),
            ("release", "relese", true),
            ("release", "releasee", true),
            ("release", "relEase", true),
            ("release", "release", false),
            ("release", "relsaee", false),
            ("release", "reales", false),
            ("ab", "ba", true),
            ("", "a", true),
        ] {
            assert_eq!(one_slip(a.as_bytes(), b.as_bytes()), want, "{a} {b}");
        }
        assert_eq!(slip_terms(&["databse", "error"], "the database had an eror here"), [0, 1]);
        assert!(slip_terms(&["4032", "e4032x", "abcd"], "4033 e4033x abce").is_empty());
        assert_eq!(distance("kitten", "sitting", 3), Some(3));
        assert_eq!(distance("claud", "claude", 2), Some(1));
        assert_eq!(distance("a", "claude", 2), None);
    }

    #[test]
    fn short_terms_match_whole_words_only() {
        assert!(!found("mit", "commit it"));
        assert!(found("mit", "commit under mit."));
        assert!(!found("mit", "mit_licence"));
        assert!(found("release", "it was released"));
        assert!(!found("né", "année"));
        assert!(found("né", "il est né ici"));
        assert!(found("aa", "aaa aa"));
    }

    #[test]
    fn forms_of_a_word_match_each_other_and_nothing_else() {
        let forms = |term: &str, text: &str| Finder::new(term, 4, true).find(text).is_some();
        for family in [
            "fail fails failed failing",
            "stop stops stopped stopping",
            "install installs installed installing",
            "query queries queried",
            "cache caches cached caching",
            "process processes processed processing",
            "log logs logged logging",
            "error errors errores",
            "factura facturas",
        ] {
            for a in family.split(' ') {
                for b in family.split(' ') {
                    assert!(forms(a, &format!("so {b}.")), "{a} {b}");
                }
            }
        }
        for (term, text) in [
            ("testing", "the latest"),
            ("testing", "testament"),
            ("parties", "part"),
            ("string", "str"),
            ("status", "statue"),
            ("notes", "not"),
            ("news", "newton"),
            ("fails", "fail_over"),
            ("bus", "bu"),
        ] {
            assert!(!forms(term, text), "{term} {text}");
        }
        assert!(!found("failing", "it fails"));
    }

    #[test]
    fn snippet_starts_where_most_terms_meet() {
        let text = format!("blue {} blue green red {}", "x ".repeat(300), "y ".repeat(300));
        let finders = [Finder::new("green", 4, true), Finder::new("red", 4, true)];
        let shown = snippet(&text, &finders.iter().collect::<Vec<_>>(), None, true, 260);
        assert!(shown.contains("green red") && shown.starts_with('…') && shown.ends_with('…'), "{shown}");
        assert_eq!(snippet("İİİ green", &[&finders[0]], None, true, 260), "İİİ green");
    }

    #[test]
    fn name_and_exact_word_do_not_skip_overlapping_matches() {
        assert_eq!(name_at("xfoo/foo/foo", "foo/foo"), Some(5));
        assert_eq!(Seek::AsWritten("A-A").in_flat("xA-A-A"), Some(3));
    }

    #[test]
    fn a_huge_message_still_shows_the_right_place() {
        let text = format!("{}é green red {}", "é ".repeat(200_000), "y ".repeat(200_000));
        let shown = snippet(&text, &[&Finder::new("green", 4, true)], None, true, 100);
        assert!(shown.contains("green red") && shown.starts_with('…'), "{shown}");
    }

    #[test]
    fn a_word_that_a_border_cuts_is_not_the_end_of_a_word() {
        let cat = Finder::new("cat", 4, true);
        let shown = |text: &str| snippet(text, &[&cat], None, true, 60);
        let tail = format!(" {}cat yes {}", "z ".repeat(20_000), "y ".repeat(20_000));
        for at in (32_745..32_785).chain(33_770..33_810) {
            // The word ends after the border of a piece, or begins before it.
            for word in ["catfish", "tomcat", "tomcatfish"] {
                for fill in ["x", "x "] {
                    let mut text = fill.repeat(at / fill.len() - 1);
                    text = format!("{text} {word}{tail}");
                    assert!(shown(&text).contains("cat yes"), "{word} at {at}: {}", shown(&text));
                }
            }
        }
        // A term inside a long run without spaces is still found.
        let run = "\u{4e2d}".repeat(9_000);
        let text = format!("{}{run}lantern{run} {}", "x ".repeat(1_000), "y ".repeat(20_000));
        let shown = snippet(&text, &[&Finder::new("lantern", 4, true)], None, true, 60);
        assert!(shown.contains("lantern"), "{shown}");
    }

    #[test]
    fn a_joined_term_on_a_border_is_shown() {
        const PIECE: usize = 32 << 10;
        let tail = " y".repeat(20_000);
        for (term, before, after) in [
            ("x/cat", "x", "/cat"),
            ("cat/x", "cat/", "x"),
            ("\u{e9}t\u{e9}/cat", "\u{e9}t\u{e9}", "/cat"),
            ("\u{e9}lan", "e", "\u{301}lan"),
        ] {
            let finder = Finder::new(&normalize(term, true), 4, true);
            for run in [900, 1_020, 1_021, 1_022, 1_023, 1_024, 3_000] {
                for at in (PIECE - 10..PIECE + 10).chain(PIECE + 1_014..PIECE + 1_034).step_by(2) {
                    let letters = "x".repeat(run);
                    // The run without spaces is before the term, or after it, and one of its ends is on the border.
                    let word = if term == "cat/x" {
                        format!("{before}{after}{letters}")
                    } else {
                        format!("{letters}{before}{after}")
                    };
                    for from in [at, at.saturating_sub(word.len())] {
                        let text = format!("{} {word}{tail}", " z".repeat(from / 2));
                        let shown = snippet(&text, &[&finder], None, true, 1_200);
                        assert!(shown.contains(term), "{term} {run} {at}: {}", shorten(&shown, 80));
                    }
                }
            }
        }
    }

    #[test]
    fn clean_removes_what_a_terminal_would_obey() {
        assert_eq!(clean("a\u{1b}[31mred\u{1b}[0m b"), "ared b");
        assert_eq!(clean("a\u{1b}]0;title\u{7}b"), "ab");
        assert_eq!(clean("a\u{1b}]8;;http://x\u{1b}\\link\u{1b}]8;;\u{1b}\\b"), "alinkb");
        assert_eq!(clean("a\u{1b}]52;c;unfinished\nnext"), "a\nnext");
        assert_eq!(clean("a\u{9b}2Jb\rc\u{8}\u{7f}\u{202e}d"), "abcd");
        assert_eq!(clean("a\u{61c}b\u{200f}c"), "abc");
        assert_eq!(clean("tab\tand 👩‍💻"), "tab\tand 👩‍💻");
    }

    #[test]
    fn shell_words_are_quoted_when_needed() {
        assert_eq!(shell_quote("a-b_c.1"), "a-b_c.1");
        assert_eq!(shell_quote("it's $(x)"), "'it'\\''s $(x)'");
        assert_eq!(shell_quote(""), "''");
        // zsh puts the path of a program in the place of such a word.
        assert_eq!(shell_quote("=ls"), "'=ls'");
        assert_eq!(shell_quote("/w:=ls"), "'/w:=ls'");
        assert_eq!(shell_quote("--id=ls"), "--id=ls");
    }

    #[test]
    fn the_match_in_a_long_message_is_shown() {
        const PIECE: usize = 32 << 10;
        let slips = Slips::new(&["lantern".into()], &Scoring::default());
        let finder = Finder::new("lantern", 4, true);
        let shown = |text: &str| snippet(text, &[&finder], Some(&slips), true, 260);
        let misspelled = format!("{} a lantren here {}", "word ".repeat(20_000), "word ".repeat(20_000));
        assert!(shown(&misspelled).contains("lantren"), "{}", shown(&misspelled));
        // The word begins in one piece and ends in the next one.
        for word in ["lantern", "lantren"] {
            let border = format!("{} {word} here {}", "w".repeat(PIECE - 4), "word ".repeat(20_000));
            assert!(shown(&border).contains(word), "{}", shown(&border));
        }
    }

    /// What [`Slips::scan`] finds when it looks at each byte and compares each word.
    fn scanned_plainly(slips: &Slips, low: &str) -> Vec<(usize, usize)> {
        let (bytes, mut out, mut start) = (low.as_bytes(), vec![], None);
        for i in 0..=bytes.len() {
            let inside = bytes.get(i).is_some_and(|b| b.is_ascii_alphanumeric() || !b.is_ascii());
            if inside {
                start = start.or(Some(i));
            } else if let Some(from) = start.take() {
                let is_near = |t: &&(usize, Vec<u8>)| {
                    slips.lengths.contains(&(i - from)) && super::one_slip(&bytes[from..i], &t.1)
                };
                out.extend(slips.terms.iter().filter(is_near).map(|t| (t.0, from)));
            }
        }
        out
    }

    #[test]
    fn every_byte_is_known_as_a_part_of_a_word_or_not() {
        for b in 0..=u8::MAX {
            for at in 0..64 {
                // A neighbour with all bits must not change what is said about this one.
                for other in [0, b'a', 0xff] {
                    let mut all = [other; 64];
                    all[at] = b;
                    let is_word = |b: u8| b.is_ascii_alphanumeric() || !b.is_ascii();
                    let want = (0..64).fold(0, |bits, i| bits | u64::from(is_word(all[i])) << i);
                    assert_eq!(word_bits(&all), want, "{b} at {at} beside {other}");
                }
            }
        }
    }

    /// Every word that is one slip away from a term, for terms of each length.
    #[test]
    fn the_quick_look_lets_every_slip_through() {
        let mut seen = 0;
        for len in 4..=9 {
            let term = &b"abcdefghi"[..len];
            let mut words = vec![];
            for at in 0..=len {
                for new in *b"aiz" {
                    words.push([&term[..at], &[new], &term[at..]].concat());
                    if at < len {
                        words.push([&term[..at], &[new], &term[at + 1..]].concat());
                    }
                }
                if at < len {
                    words.push([&term[..at], &term[at + 1..]].concat());
                }
                if at + 1 < len {
                    let mut word = term.to_vec();
                    word.swap(at, at + 1);
                    words.push(word);
                }
            }
            for word in words.iter().filter(|w| super::one_slip(w, term)) {
                seen += 1;
                assert!(may_be_slip(word, term), "{word:?} {term:?}");
            }
        }
        assert!(seen > 200 && !may_be_slip(b"xxcdexx", b"abcdefg"), "the control: {seen}");
    }

    proptest! {
        #[test]
        fn a_scan_in_blocks_finds_the_same(
            before in 0..70usize,
            parts in proptest::collection::vec(prop_oneof![
                Just("database"), Just("databse"), Just("dtaabase"), Just("xdatabase"), Just("migratoin"), Just("migration"),
                Just("cart"), Just("crat"), Just("cartt"), Just("é"), Just("検索"), Just(" "), Just(" "), Just(" "), Just("_"),
                Just("\n"), Just("7"), Just("a"), Just("\u{0}"), Just("@"), Just("["), Just("`"), Just("{"), Just("/"), Just(":"),
            ], 0..60),
        ) {
            let text = "x ".repeat(before) + &parts.concat();
            for min in [4, 5] {
                let scoring = Scoring { typo_min_length: min, ..Scoring::default() };
                let slips = Slips::new(&["database".into(), "migration".into(), "cart".into()], &scoring);
                let mut found = vec![];
                slips.scan(&text, |term, at| found.push((term, at)));
                prop_assert_eq!(found, scanned_plainly(&slips, &text));
            }
        }

        #[test]
        fn plain_text_needs_no_look_at_each_character(text in "[\\x00-\\x7f]{0,80}|[ -~\n\t]{0,80}") {
            prop_assert_eq!(clean(&text), clean_each(&text));
            let places: Vec<usize> = (0..text.len()).collect();
            prop_assert_eq!((text.to_ascii_lowercase(), places), with_places(&text, true));
            let line = clean_each(&text).split_whitespace().collect::<Vec<_>>().join(" ");
            prop_assert_eq!(clean_line(&text), line);
        }

        #[test]
        fn cleaned_text_has_no_control_characters(s in any::<String>()) {
            prop_assert!(clean(&s).chars().all(|c| !c.is_control() || c == '\n' || c == '\t'));
        }

        #[test]
        fn plain_letters_are_the_whole_form_of_unicode(s in "([a-c;< ]|[éﬁＡ①가ᄀ각\u{301}\u{338}\u{308}…😀]|\\PC){0,30}") {
            prop_assert_eq!(plain_letters(&s), s.nfkc().collect::<String>());
        }

        #[test]
        fn a_term_is_found_in_its_own_wording(s in "[a-zA-Z0-9é_./ -]{1,40}") {
            for term in terms(&s) {
                prop_assert!(Finder::new(&term, 0, true).find(&normalize(&s, true)).is_some());
            }
        }

        #[test]
        fn snippets_never_panic_and_stay_short(s in any::<String>(), q in "\\PC{1,8}") {
            // Such as a lone accent. `terms` gives no empty one.
            prop_assume!(!normalize(&q, true).is_empty());
            let finder = Finder::new(&normalize(&q, true), 4, true);
            let slips = Slips::new(&["abcde".into()], &Scoring::default());
            prop_assert!(snippet(&s, &[&finder], Some(&slips), true, 80).chars().count() <= 82);
        }
    }
}
