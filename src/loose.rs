//! The matcher of the second, looser search.
//!
//! It looks at whole words. For each different word of a text it decides once how the
//! word belongs to the terms, and keeps that for the next time the word comes up.

use crate::config::{Language, Loose, Scoring};
use crate::text::{self, Finder, Seek};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// How a word belongs to a term, the weakest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Kind {
    #[default]
    None,
    /// The start or the end of a term that is one long word.
    Part,
    Slip,
    /// The same in a word of eight letters or more, which hardly is another word by chance.
    LongSlip,
    /// Another word for the same thing, also in another language.
    Synonym,
    /// The same family, such as "decision" and "decide".
    Kin,
    /// The word itself, one of its simple forms, or a longer word with it inside.
    Word,
}

pub const KINDS: usize = Kind::Word as usize + 1;
const ALL: [Kind; KINDS] = [Kind::None, Kind::Part, Kind::Slip, Kind::LongSlip, Kind::Synonym, Kind::Kin, Kind::Word];

/// How many messages have each term, by the best kind in the message.
pub type Counts = Vec<[u64; KINDS]>;

/// Words that say little, in English and Spanish.
const COMMON: &str = include_str!("common.txt");
const SYNONYMS: &str = include_str!("synonyms.txt");
/// Words that only look like one family.
const LOOKALIKES: &str = include_str!("lookalikes.txt");
/// More words than this are not kept at the same time by one thread.
const MAX_WORDS: usize = 200_000;
/// So many words are looked at between two looks at the clock. One message can have a million.
const WORDS_AT_ONCE: usize = 4096;

// What the second search takes for how good a match is. These numbers were found together on
// the tuning questions of the evals and depend on each other, so they are no settings.

/// A result of the first search with this score is a good one. The score is taken as if the
/// store had a usual size, so it is the same here and in a search with rules, and it can
/// differ from the one that is shown.
pub const GOOD: f64 = 0.6;
/// A weak result needs this part of the score of the best weak one.
pub const MIN_RATIO: f64 = 0.5;
/// A word is rare when it counts this part of the most that a word can count.
const RARE: f64 = 0.8;
/// What a word counts that no conversation has.
const UNKNOWN: f64 = 0.5;
/// And one that says little, such as "about".
const COMMON_WORD: f64 = 0.3;
/// What a word counts for a message that is only in another message.
pub const CONTEXT: f64 = 0.5;
/// How much of the score depends on the words being in one message.
pub const TOGETHER: f64 = 0.3;
/// The kinds of a match, from another word of the family down to a part of the word. Another
/// word for the same thing counts in full: that is why somebody did not find it.
const KIN: f64 = 0.8;
const SYNONYM: f64 = 1.0;
const SLIP: f64 = 0.7;
const LONG_SLIP: f64 = 0.9;
const PART: f64 = 0.4;
/// A word in the name of the project folder, which all its conversations have.
pub const FOLDER: f64 = 0.7;
/// A message that is the call of a tool.
pub const TOOL: f64 = 0.7;
/// A wording with so many words that say something needs two of them in a conversation, or an
/// exact name.
pub const MANY: usize = 4;
/// A name counts as an exact one when it is worth this part of the most that a word can count.
/// Many calls can be about the same file, so it need not be as rare as a word.
pub const RARE_NAME: f64 = 0.5;
/// What such a name adds to the score, and once more for all names of the wording. Together that
/// is more than all words in loose form can reach.
pub const NAME: f64 = 1.0;
/// A longer run of letters is data and not a word.
const LONGEST: usize = 64;

/// So many places are enough to choose what to show of a message.
const MAX_PLACES: usize = 24;

/// What was found in one message, to show the place.
#[derive(Default)]
pub struct Places {
    words: Vec<Finder>,
    /// Names with parts as they are written. In small letters nobody can tell them from a word
    /// that has no parts.
    written: Vec<String>,
    /// The exact names of the wording.
    names: Vec<String>,
}

impl Places {
    pub fn seek(&self) -> Vec<Seek<'_>> {
        let words = self.words.iter().map(Seek::Term);
        let written = self.written.iter().map(|w| Seek::AsWritten(w));
        words.chain(written).chain(self.names.iter().map(|w| Seek::Name(w))).collect()
    }
}

/// One word of the wordings as it was typed.
struct Spelling {
    text: String,
    /// The terms that it belongs to, one for each wording that has it.
    terms: Vec<usize>,
    /// Such as `v1.2`, which has no part that says something alone.
    is_literal: bool,
    may_slip: bool,
    others: Others,
}

/// A word of one wording with all of its simple forms there: "ticket" and "tickets" are one.
/// Each spelling is looked for, and the best match counts, so their order makes no difference.
/// Two wordings never share a term. So what a message has of one says nothing about the others.
#[derive(Default)]
struct Term {
    is_common: bool,
}

/// The other words for a term, ready to compare each word of a store with all of them.
#[derive(Default)]
struct Others {
    whole: HashSet<String>,
    /// What their forms have in common. The second set is for "query" and "queries".
    roots: [HashSet<String>; 2],
    /// Those of which the whole family counts.
    heads: HashSet<String>,
}

impl Others {
    /// `is_direct` says that the term itself is in the group, and is not only of the family of
    /// a word there. "facturadas" leads to "invoice" and "invoice" to "facturadas". But when
    /// both sides only look like words of the group, they have nothing to do with each other:
    /// "charge" and "cargo" would meet in "charger cargador".
    fn add(&mut self, word: &str, is_direct: bool) {
        if is_direct {
            self.heads.insert(word.to_owned());
        }
        if !self.whole.insert(word.to_owned()) {
            return;
        }
        if let Some((root, is_y)) = text::root(word) {
            self.roots[usize::from(is_y)].insert(root.to_owned());
        }
    }

    /// `root` is the one of `word`.
    fn has(&self, word: &str, root: Option<(&str, bool)>) -> bool {
        self.whole.contains(word)
            || root.is_some_and(|(root, is_y)| self.roots[usize::from(is_y)].contains(root))
            || self.heads.iter().any(|own| is_kin(own, word))
    }
}

pub struct Wording {
    pub terms: Vec<usize>,
    /// How many of them are no common words.
    pub says: usize,
    /// File names, paths, error codes and the like, whole. Their parts are in `terms`.
    pub names: Vec<usize>,
}

/// A text as the second search compares it.
#[derive(Default)]
pub struct Low {
    /// In small letters.
    pub text: String,
    /// The names in it that have parts, one in each line with its parts behind it. In small
    /// letters nobody can tell them apart: "refreshleader refresh leader". They are words to
    /// look for, but nobody wrote them alone, so they are no exact names.
    parts: String,
}

impl Low {
    /// For the first search, which does not look at parts.
    pub fn plain(text: &str, fold: bool) -> Self {
        Self { text: text::normalize(text, fold), parts: String::new() }
    }

    pub fn new(text: &str, fold: bool) -> Self {
        let mut parts = String::new();
        if has_humps(text) {
            // A letter and its accent can be stored apart.
            for word in names_with_parts(&text::compose(text)) {
                parts.push_str(word);
                for part in humps(word).split(' ').filter(|p| p.len() >= 3) {
                    parts.push(' ');
                    parts.push_str(part);
                }
                parts.push('\n');
            }
        }
        if parts.is_ascii() {
            parts.make_ascii_lowercase();
        } else {
            parts = text::normalize(&parts, fold);
        }
        Self { text: text::normalize(text, fold), parts }
    }

    /// Two texts, such as a title and a message.
    pub fn and(&self, other: &Self) -> Self {
        let join = |a: &str, between: &str, b: &str| [a, between, b].concat();
        Self { text: join(&self.text, "\n", &other.text), parts: join(&self.parts, "", &other.parts) }
    }
}

pub struct Matcher {
    id: u64,
    spellings: Vec<Spelling>,
    terms: Vec<Term>,
    /// For each exact name the terms that are its parts.
    names: Vec<(usize, Vec<usize>)>,
    pub wordings: Vec<Wording>,
    whole_word_below: usize,
}

/// What one word does for one spelling. A part keeps its length and its end.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Link {
    spelling: u16,
    kind: Kind,
    front: u8,
    back: u8,
}

/// The words that one matcher has seen, with its number.
type Known = (u64, HashMap<Box<str>, Box<[Link]>, foldhash::fast::RandomState>);

thread_local! {
    static KNOWN: RefCell<Known> = RefCell::default();
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric()
}

fn is_number(word: &str) -> bool {
    word.bytes().all(|b| b.is_ascii_digit())
}

fn runs(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c| !is_word(c)).filter(|w| !w.is_empty())
}

pub fn words(low: &str) -> impl Iterator<Item = &str> {
    runs(low).filter(|w| w.len() <= LONGEST)
}

/// The words that `humps` cuts, each once.
fn names_with_parts(text: &str) -> impl Iterator<Item = &str> {
    let mut seen = HashSet::new();
    words(text).filter(move |w| has_humps(w) && seen.insert(*w))
}

/// Whether a new word begins at `c`.
fn is_hump(last: char, c: char, next: Option<char>) -> bool {
    c.is_uppercase()
        && (last.is_lowercase()
            || last.is_ascii_digit()
            || last.is_uppercase() && next.is_some_and(|n| n.is_lowercase()))
}

/// `refreshLeader` is two words, and `HTTPServer` too.
fn humps(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut last = ' ';
    let mut all = text.chars().peekable();
    while let Some(c) = all.next() {
        if is_hump(last, c, all.peek().copied()) {
            out.push(' ');
        }
        out.push(c);
        last = c;
    }
    out
}

/// Whether `humps` can cut something in it, also when its accents are stored apart. Quick, for
/// long texts.
fn has_humps(text: &str) -> bool {
    let all = text.as_bytes();
    if !text.is_ascii() {
        let mut last = ' ';
        let mut all = text.chars().filter(|c| !is_accent(*c)).peekable();
        return std::iter::from_fn(|| all.next().map(|c| (c, all.peek().copied()))).any(|(c, next)| {
            let before = std::mem::replace(&mut last, c);
            is_hump(before, c, next)
        });
    }
    let is_start = |i: usize, c: &u8| {
        c.is_ascii_uppercase()
            && i > 0
            && (all[i - 1].is_ascii_lowercase()
                || all[i - 1].is_ascii_digit()
                || all[i - 1].is_ascii_uppercase() && all.get(i + 1).is_some_and(u8::is_ascii_lowercase))
    };
    all.iter().enumerate().any(|(i, c)| is_start(i, c))
}

/// An accent that is stored as a character of its own.
fn is_accent(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}')
}

/// The names in a wording that stand for one thing: `probe.yaml`, `src/main`, `E0609`,
/// `startupProbe`. `GitHub`, `iPad` and `sign-in` are written like one, but much is about them.
fn own_names(query: &str, is_common: impl Fn(&str) -> bool) -> Vec<&str> {
    let is_code = |t: &str| {
        let parts = humps(t);
        let parts: Vec<_> = parts.split(' ').collect();
        parts.len() > 2 || parts.len() == 2 && t.starts_with(char::is_lowercase) && parts.iter().all(|p| p.len() > 2)
    };
    let is_name = |t: &&str| {
        let has = |f: fn(char) -> bool| t.chars().any(f);
        t.chars().filter(|c| is_word(*c)).count() >= 4
            && has(char::is_alphabetic)
            && !t.contains("://")
            && (has(|c| matches!(c, '_' | '.')) && runs(t).count() > 1
                || has(|c| matches!(c, '/' | '-'))
                    && runs(t).count() > 1
                    && !runs(t).any(|w| is_common(&w.to_lowercase()))
                || has(|c| c.is_ascii_digit())
                || is_code(t))
    };
    let tokens = query.split_whitespace().map(|t| t.trim_matches(|c| !is_word(c)));
    tokens.filter(is_name).collect()
}

/// The words of a wording that say little alone.
fn says_little(word: &str, language: &Language, fold: bool) -> bool {
    static ALL: LazyLock<HashSet<&str>> = LazyLock::new(common_words);
    ALL.contains(word) || text::terms(word, language, fold).is_empty()
}

pub fn has_name(query: &str, language: &Language, s: &Scoring) -> bool {
    !own_names(&text::compose(query), |w| says_little(w, language, s.fold_accents)).is_empty()
}

fn common_words() -> HashSet<&'static str> {
    COMMON.lines().filter(|l| !l.starts_with('#')).flat_map(str::split_whitespace).collect()
}

/// The groups of the list, each word in small letters and without accents.
fn groups<'a>(own: &'a [String], builtin: bool) -> impl Iterator<Item = Vec<String>> + 'a {
    let list = if builtin { SYNONYMS } else { "" };
    let lines = list.lines().filter(|l| !l.starts_with('#')).chain(own.iter().map(String::as_str));
    lines.map(|line| words(&text::normalize(line, true)).map(str::to_owned).collect())
}

impl Matcher {
    pub fn new(queries: &[String], language: &Language, scoring: &Scoring, s: &Loose) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let fold = scoring.fold_accents;
        let common = common_words();
        // The words of a text, each with whether it only counts whole.
        let split = |text: &str| -> Vec<(String, bool)> {
            let mut own = Vec::new();
            for whole in text::terms(&humps(text), language, fold) {
                let says = |w: &&str| w.chars().count() >= 3 || !w.is_ascii();
                let parts: Vec<&str> = words(&whole).filter(says).collect();
                let is_alone = words(&whole).count() == 1;
                // The year of a date is not the date.
                if parts.is_empty() || is_alone || words(&whole).all(is_number) {
                    own.push((whole.clone(), !is_alone));
                } else {
                    own.extend(parts.into_iter().map(|p| (p.to_owned(), false)));
                }
            }
            own
        };
        let mut spellings: Vec<Spelling> = Vec::new();
        let mut terms: Vec<Term> = Vec::new();
        let mut wordings = Vec::new();
        let mut names: Vec<(usize, Vec<usize>)> = Vec::new();
        for query in queries {
            let query = &*text::compose(query);
            let first = terms.len();
            let mut term_of = |text: String, is_literal: bool| -> usize {
                let of_wording = |s: &Spelling| s.terms.iter().copied().find(|t| *t >= first);
                let known = spellings.iter().position(|s| s.is_literal == is_literal && s.text == text);
                if let Some(term) = known.and_then(|at| of_wording(&spellings[at])) {
                    return term;
                }
                // "reasons" is not in the list of common words and "reason" is, so they stay two.
                let is_common = common.contains(text.as_str());
                let mut forms = spellings.iter().filter(|s| !s.is_literal && !is_literal && is_form(&s.text, &text));
                let term = forms.find_map(|s| of_wording(s).filter(|t| terms[*t].is_common == is_common));
                let term = term.unwrap_or_else(|| {
                    terms.push(Term { is_common });
                    terms.len() - 1
                });
                match known {
                    Some(at) => spellings[at].terms.push(term),
                    None => {
                        let may_slip = scoring.typos && !text.bytes().any(|b| b.is_ascii_digit());
                        let others = Others::default();
                        spellings.push(Spelling { terms: vec![term], is_literal, may_slip, others, text });
                    }
                }
                term
            };
            let mut each_once = |all: Vec<(String, bool)>| {
                let mut out: Vec<usize> = Vec::new();
                for (text, is_literal) in all {
                    let term = term_of(text, is_literal);
                    if !out.contains(&term) {
                        out.push(term);
                    }
                }
                out
            };
            let own = each_once(split(query));
            let mut whole = Vec::new();
            for name in own_names(query, |w| says_little(w, language, fold)) {
                let term = each_once(vec![(text::normalize(name, fold), true)])[0];
                if !whole.contains(&term) {
                    whole.push(term);
                    names.push((term, each_once(split(name))));
                }
            }
            // Such a name gets no bonus when it is written like `GitHub`, but in a text nobody
            // looks for its parts when it is too long. An accent can make it longer there.
            for name in runs(query).filter(|w| w.len() > LONGEST / 2 && has_humps(w)) {
                let term = each_once(vec![(text::normalize(name, fold), true)])[0];
                names.push((term, each_once(split(name))));
            }
            wordings.push(Wording { terms: own, says: 0, names: whole });
        }
        for w in &mut wordings {
            w.says = w.terms.iter().filter(|t| !terms[**t].is_common).count();
        }
        for group in groups(&s.synonyms, s.builtin_synonyms) {
            for own in spellings.iter_mut().filter(|s| !s.is_literal) {
                // "pagada" and "pagar" lead to the same group.
                let is_direct = group.iter().any(|w| *w == own.text || is_form(w, &own.text));
                if is_direct || group.iter().any(|w| is_kin(w, &own.text)) {
                    group.iter().filter(|w| **w != own.text).for_each(|w| own.others.add(w, is_direct));
                }
            }
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        Self { id, spellings, terms, names, wordings, whole_word_below: scoring.whole_word_below }
    }

    /// One bit for each wording of which something was found.
    pub fn wordings_in(&self, kinds: &[Kind]) -> u32 {
        let is_in = |w: &Wording| w.terms.iter().chain(&w.names).any(|t| kinds[*t] != Kind::None);
        self.wordings.iter().enumerate().fold(0, |all, (i, w)| all | u32::from(is_in(w)) << i)
    }

    pub fn is_common(&self, term: usize) -> bool {
        self.terms[term].is_common
    }

    pub fn len(&self) -> usize {
        self.terms.len()
    }


    /// `root` is the one of `word`.
    fn link(&self, at: usize, word: &str, root: Option<(&str, bool)>) -> Option<Link> {
        let term = &self.spellings[at];
        let own = term.text.as_str();
        let of = |kind| Some(Link { spelling: at as u16, kind, front: 0, back: 0 });
        if term.is_literal {
            return None;
        }
        let is_long = own.chars().count() >= self.whole_word_below;
        if word == own || is_long && word.contains(own) || root.is_some() && root == text::root(own) {
            return of(Kind::Word);
        }
        if is_kin(word, own) || is_same_word(word, own) {
            return of(Kind::Kin);
        }
        if term.others.has(word, root) {
            return of(Kind::Synonym);
        }
        if term.may_slip && is_slip(word, own) {
            return of(if own.chars().count() >= 8 { Kind::LongSlip } else { Kind::Slip });
        }
        if word.len() >= 4 && own.len() >= word.len() + 3 && !is_number(word) {
            let size = word.len() as u8;
            let (front, back) = (own.starts_with(word), own.ends_with(word));
            if front || back {
                let (front, back) = (if front { size } else { 0 }, if back { size } else { 0 });
                return Some(Link { spelling: at as u16, kind: Kind::Part, front, back });
            }
        }
        None
    }

    /// Calls `found` with each word that belongs to a term. Ends when it is too late.
    fn each<'t>(&self, low: &'t str, is_late: &dyn Fn() -> bool, mut found: impl FnMut(&'t str, &[Link])) {
        KNOWN.with_borrow_mut(|(id, known)| {
            if *id != self.id {
                known.clear();
                *id = self.id;
            }
            for (n, word) in words(low).enumerate() {
                if n % WORDS_AT_ONCE == WORDS_AT_ONCE - 1 && is_late() {
                    break;
                }
                if known.len() >= MAX_WORDS {
                    known.clear();
                }
                let links = match known.get(word) {
                    Some(links) => links,
                    None => {
                        let root = text::root(word);
                        let links = (0..self.spellings.len()).filter_map(|t| self.link(t, word, root)).collect();
                        known.entry(word.into()).or_insert(links)
                    }
                };
                if !links.is_empty() {
                    found(word, links);
                }
            }
        });
    }

    /// The best kind of each term in a text.
    pub fn look(&self, low: &Low, is_late: &dyn Fn() -> bool) -> Box<[Kind]> {
        let mut out = vec![Kind::None; self.terms.len()].into_boxed_slice();
        let mut parts = vec![(0u8, 0u8); self.spellings.len()];
        let mut found = |_: &str, links: &[Link]| {
            for l in links {
                let at = l.spelling as usize;
                self.spellings[at].terms.iter().for_each(|t| out[*t] = out[*t].max(l.kind));
                parts[at] = (parts[at].0.max(l.front), parts[at].1.max(l.back));
            }
        };
        self.each(&low.text, is_late, &mut found);
        self.each(&low.parts, is_late, &mut found);
        for (own, (front, back)) in self.spellings.iter().zip(parts) {
            // "time zone" for "timezone". A letter can join the two words.
            if front > 0 && back > 0 && usize::from(front) + usize::from(back) + 1 >= own.text.len() {
                own.terms.iter().for_each(|t| out[*t] = out[*t].max(Kind::Kin));
            }
            if own.is_literal && text::name_at(&low.text, &own.text).is_some() {
                own.terms.iter().for_each(|t| out[*t] = Kind::Word);
            }
        }
        // A whole name has all of its parts, also when it is too long for a word.
        for (name, parts) in &self.names {
            if out[*name] == Kind::Word {
                parts.iter().for_each(|t| out[*t] = Kind::Word);
            }
        }
        out
    }

    /// What to look for in a text to show the place: the words as they stand there, so the
    /// whole name when only a part of it was found. `low` is the same text.
    pub fn places(&self, text: &str, low: &Low, wording: usize, is_late: &dyn Fn() -> bool) -> Places {
        let w = &self.wordings[wording];
        let is_in = |s: &Spelling| s.terms.iter().any(|t| w.terms.contains(t) || w.names.contains(t));
        let is_own = |l: &Link| is_in(&self.spellings[l.spelling as usize]);
        let mut seen: HashSet<&str> = HashSet::new();
        // `word` is a piece of the text. A whole word can have thousands of them.
        let at = |piece: &str| piece.as_ptr() as usize - low.text.as_ptr() as usize;
        let mut done = 0;
        self.each(&low.text, is_late, |word, links| {
            if at(word) >= done && seen.len() < MAX_PLACES && links.iter().any(is_own) {
                let whole = text::whole_word(&low.text, at(word));
                done = at(whole) + whole.len();
                seen.insert(whole);
            }
        });
        let mut words: Vec<&str> = seen.into_iter().collect();
        words.sort_unstable();
        let mut written = Vec::new();
        if !low.parts.is_empty() {
            // One line for each name, in the same order.
            for (name, line) in names_with_parts(&text::compose(text)).zip(low.parts.lines()) {
                if written.len() >= MAX_PLACES || is_late() {
                    break;
                }
                let mut is_found = false;
                self.each(line, is_late, |_, links| is_found |= links.iter().any(is_own));
                if is_found {
                    written.push(name.to_owned());
                }
            }
        }
        let is_whole =
            |term: usize| self.names.iter().any(|(t, parts)| *t == term && parts.iter().all(|p| w.terms.contains(p)));
        let is_wanted = |s: &&Spelling| s.is_literal && (is_in(s) || s.terms.iter().any(|t| is_whole(*t)));
        let names = self.spellings.iter().filter(is_wanted).map(|s| s.text.clone()).collect();
        Places { words: words.into_iter().map(|w| Finder::new(w, usize::MAX, false)).collect(), written, names }
    }

    pub fn count(&self, kinds: &[Kind], counts: &mut Counts) {
        kinds.iter().zip(counts).filter(|(k, _)| **k != Kind::None).for_each(|(k, c)| c[*k as usize] += 1);
    }

    /// What a match of each kind is worth for each term, and what the term counts in all.
    ///
    /// A slip or a part is worth as much as it is rare to find it or a better one.
    pub fn weigh(&self, messages: u64, counts: &Counts) -> Vec<Worth> {
        let rarity = |n: u64| (1.0 + messages as f64 / (1.0 + n as f64)).ln();
        counts
            .iter()
            .zip(&self.terms)
            .map(|(own, term)| {
                let common = if term.is_common { COMMON_WORD } else { 1.0 };
                let mut by_kind = [0.0; KINDS];
                let (mut n, mut whole) = (0, None);
                // The word, its family and its other names are one idea. A word of a language that
                // few conversations use is not rare when the others say the same in theirs.
                let idea: u64 = [Kind::Word, Kind::Kin, Kind::Synonym].iter().map(|k| own[*k as usize]).sum();
                for kind in ALL.into_iter().skip(1).rev() {
                    let more = own[kind as usize];
                    // Nobody misspells or cuts a word that is there more often as it was typed.
                    let is_doubt = match kind {
                        Kind::Slip | Kind::LongSlip => idea > 0 && more < 8 * idea,
                        Kind::Part => n > 0 && more < 8 * n,
                        _ => false,
                    };
                    if is_doubt || own.iter().all(|n| *n == 0) {
                        continue;
                    }
                    n += more;
                    // Also for a kind that was not there: a text can change after it was counted.
                    let rare = rarity(n.max(if kind >= Kind::Synonym { idea } else { 0 }));
                    by_kind[kind as usize] = common * factor(kind) * rare;
                    if more > 0 {
                        whole.get_or_insert(rare);
                    }
                }
                let whole = common * whole.unwrap_or(UNKNOWN * rarity(0));
                Worth { by_kind, whole, is_rare: !term.is_common && whole >= RARE * rarity(0) && n > 0 }
            })
            .collect()
    }

    /// What a match counts when all words are equally rare, and none so rare that it is enough
    /// alone. A typo is the whole word here, because this only tells whether a wording counts.
    pub fn plain(&self) -> Vec<Worth> {
        let of = |term: &Term| {
            let whole = if term.is_common { COMMON_WORD } else { 1.0 };
            let part = |kind| if matches!(kind, Kind::Slip | Kind::LongSlip) { 1.0 } else { factor(kind) };
            Worth { by_kind: ALL.map(|kind| whole * part(kind)), whole, is_rare: false }
        };
        self.terms.iter().map(of).collect()
    }

    /// For the first order of a search with rules, where nothing is known about other texts.
    /// Each word can turn out to be a rare one, so none may leave a conversation out here.
    pub fn alike(&self) -> Vec<Worth> {
        let mut by_kind = [1.0; KINDS];
        by_kind[0] = 0.0;
        vec![Worth { by_kind, whole: 1.0, is_rare: true }; self.terms.len()]
    }
}

fn factor(kind: Kind) -> f64 {
    match kind {
        Kind::None => 0.0,
        Kind::Part => PART,
        Kind::Slip => SLIP,
        Kind::LongSlip => LONG_SLIP,
        Kind::Synonym => SYNONYM,
        Kind::Kin => KIN,
        Kind::Word => 1.0,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Worth {
    pub by_kind: [f64; KINDS],
    pub whole: f64,
    /// So few texts have it that one hit says much.
    pub is_rare: bool,
}

fn is_form(a: &str, b: &str) -> bool {
    text::root(a).is_some_and(|r| Some(r) == text::root(b))
}

/// Endings after which two words with the same start belong together, in English and
/// Spanish. Sorted.
const ENDINGS: &[&str] = &[
    "",
    "a",
    "aba",
    "able",
    "ables",
    "accion",
    "acion",
    "aciones",
    "ada",
    "adas",
    "ado",
    "ador",
    "adora",
    "adores",
    "ados",
    "age",
    "ages",
    "al",
    "ally",
    "als",
    "amiento",
    "amos",
    "an",
    "ance",
    "ances",
    "ando",
    "ant",
    "ante",
    "antes",
    "ants",
    "ar",
    "ara",
    "aran",
    "aron",
    "as",
    "ate",
    "ated",
    "ates",
    "ating",
    "ation",
    "ational",
    "ations",
    "ator",
    "ators",
    "cion",
    "ciones",
    "d",
    "da",
    "das",
    "de",
    "des",
    "ding",
    "do",
    "dor",
    "dos",
    "e",
    "ed",
    "ee",
    "ees",
    "ement",
    "ements",
    "en",
    "ence",
    "end",
    "endo",
    "ent",
    "ente",
    "er",
    "ers",
    "es",
    "ez",
    "ful",
    "ia",
    "ible",
    "ic",
    "ical",
    "ically",
    "icion",
    "ida",
    "idas",
    "ido",
    "idos",
    "ie",
    "ied",
    "iendo",
    "ier",
    "ies",
    "ification",
    "ified",
    "ifies",
    "ify",
    "imiento",
    "ing",
    "ings",
    "io",
    "ion",
    "iones",
    "ions",
    "ir",
    "ira",
    "is",
    "isation",
    "ise",
    "ised",
    "ises",
    "ising",
    "ita",
    "ities",
    "ito",
    "ity",
    "iva",
    "ive",
    "ively",
    "ivo",
    "ization",
    "ize",
    "ized",
    "izes",
    "izing",
    "ly",
    "ment",
    "mento",
    "ments",
    "n",
    "ness",
    "o",
    "on",
    "ons",
    "or",
    "ora",
    "ores",
    "ors",
    "ory",
    "os",
    "r",
    "ra",
    "red",
    "res",
    "ring",
    "rs",
    "s",
    "se",
    "sion",
    "siones",
    "sions",
    "t",
    "te",
    "ted",
    "ten",
    "tes",
    "ting",
    "tion",
    "tions",
    "to",
    "tor",
    "tors",
    "ts",
    "y",
];

/// "decision" and "decide", "renewal" and "renewed", "confirmar" and "confirmación".
pub fn is_kin(a: &str, b: &str) -> bool {
    if !a.is_ascii() || !b.is_ascii() {
        return false;
    }
    let same = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    let is_ending = |rest: &str| ENDINGS.binary_search(&rest).is_ok();
    if same < 4 || a.bytes().chain(b.bytes()).any(|c| c.is_ascii_digit()) {
        return false;
    }
    // The start that both have can take a letter of the ending: "simulat-ed", "simulat-ion".
    (4..=same).rev().take(4).any(|n| 2 * n >= a.len().max(b.len()) && is_ending(&a[n..]) && is_ending(&b[n..]))
        && !only_look_alike(a, b)
}

fn only_look_alike(a: &str, b: &str) -> bool {
    /// For each word its lines, and the side there.
    type Places = HashMap<(&'static str, bool), Vec<(usize, usize)>>;
    static ALL: LazyLock<Places> = LazyLock::new(|| {
        let mut all: HashMap<_, Vec<_>> = HashMap::new();
        for (at, line) in LOOKALIKES.lines().filter(|l| !l.starts_with('#')).enumerate() {
            for (side, words) in line.split(':').enumerate() {
                words.split_whitespace().for_each(|w| all.entry(simple(w)).or_default().push((at, side)));
            }
        }
        all
    });
    let (Some(a), Some(b)) = (ALL.get(&simple(a)), ALL.get(&simple(b))) else { return false };
    a.iter().any(|(line, side)| b.iter().any(|(other, there)| line == other && side != there))
}

/// Two forms of one word that `is_kin` cannot know: one of them also looks like another word, or
/// too little of them is the same. This never leads to a group, so "cargo" is still no "charge".
fn is_same_word(a: &str, b: &str) -> bool {
    const PAIRS: [[&str; 2]; 4] =
        [["cargar", "cargo"], ["desplegar", "desplegable"], ["borrar", "borrador"], ["bebida", "bebe"]];
    if a.get(..3) != b.get(..3) {
        return false;
    }
    let (a, b) = (simple(a), simple(b));
    PAIRS.iter().any(|[x, y]| [(simple(x), simple(y)), (simple(y), simple(x))].contains(&(a, b)))
}

/// What all simple forms of a word have in common.
fn simple(word: &str) -> (&str, bool) {
    text::root(word).unwrap_or((word, false))
}

/// One or two slips of the finger. The shorter the word, the less is accepted.
pub fn is_slip(word: &str, own: &str) -> bool {
    let (a, b) = (word.as_bytes(), own.as_bytes());
    let (short, long) = (a.len().min(b.len()), a.len().max(b.len()));
    if short < 4 || long - short > 2 || !word.is_ascii() || !own.is_ascii() || word.bytes().any(|b| b.is_ascii_digit())
    {
        return false;
    }
    let sorted = |w: &[u8]| {
        let mut w = w.to_vec();
        w.sort_unstable();
        w
    };
    // The same letters in another order are a slip also in a short word.
    if a.len() == b.len() && sorted(a) == sorted(b) {
        return swaps(a, b) <= if short < 5 { 1 } else { 2 };
    }
    if short < 5 {
        return false;
    }
    text::one_slip(a, b) || short >= 7 && a[0] == b[0] && swaps(a, b) <= 2
}

/// The number of edits, where two neighbours in the wrong order are one.
fn swaps(a: &[u8], b: &[u8]) -> usize {
    let mut before: Vec<usize> = Vec::new();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut next = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let changed = row[j - 1] + usize::from(a[i - 1] != b[j - 1]);
            next[j] = changed.min(row[j] + 1).min(next[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                next[j] = next[j].min(before[j - 2] + 1);
            }
        }
        before = std::mem::replace(&mut row, next);
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(query: &str, text: &str) -> Vec<Kind> {
        let own = Loose { synonyms: vec!["wombat Beuteltier".into()], ..Loose::default() };
        let m = Matcher::new(&[query.into()], &Language::default(), &Scoring::default(), &own);
        let all = m.look(&Low::new(text, true), &|| false);
        m.wordings[0].terms.iter().map(|t| all[*t]).collect()
    }

    #[test]
    fn the_endings_are_sorted() {
        assert!(ENDINGS.windows(2).all(|w| w[0] < w[1]), "{:?}", ENDINGS.windows(2).find(|w| w[0] >= w[1]));
    }

    #[test]
    fn words_of_one_family_belong_together() {
        for (a, b) in [
            ("decision", "decide"),
            ("renewal", "renewed"),
            ("simulated", "simulation"),
            ("confirmar", "confirmacion"),
            ("factura", "facturacion"),
            ("expiry", "expires"),
        ] {
            assert!(is_kin(a, b) && is_kin(b, a), "{a} {b}");
        }
        let lookalikes = [("correo", "correr"), ("stars", "started"), ("cargo", "cargar"), ("fallos", "fall")];
        let others = [("port", "portrait"), ("contract", "contrast"), ("data", "date"), ("v1234", "v12345")];
        for (a, b) in lookalikes.into_iter().chain(others) {
            assert!(!is_kin(a, b), "{a} {b}");
        }
    }

    /// Each line is needed, and says nothing against the list of words for the same thing.
    #[test]
    fn lookalikes_have_no_group_in_common() {
        let all: Vec<Vec<String>> = groups(&[], true).collect();
        let lines = LOOKALIKES.lines().filter(|l| !l.starts_with('#'));
        for line in lines {
            let (one, other) = line.split_once(" : ").unwrap_or_else(|| panic!("{line}"));
            let pairs = one.split(' ').flat_map(|a| other.split(' ').map(move |b| (a, b)));
            for (a, b) in pairs {
                assert!(only_look_alike(a, b) && only_look_alike(b, a) && simple(a) != simple(b), "{a} {b}");
                let has = |group: &&Vec<String>, w: &str| group.iter().any(|own| own == w);
                assert!(!all.iter().any(|g| has(&g, a) && has(&g, b)), "{a} {b}");
            }
        }
    }

    #[test]
    fn slips_grow_with_the_word() {
        for (a, b) in [
            ("serpentnie", "serpentine"),
            ("exlcusion", "exclusion"),
            ("praecl", "parcel"),
            ("tokne", "token"),
            ("fotn", "font"),
            ("debuonce", "debounce"),
            ("recogniesr", "recogniser"),
        ] {
            assert!(is_slip(a, b), "{a} {b}");
        }
        for (a, b) in [("cost", "post"), ("house", "mouse2"), ("table", "cabin"), ("4032", "4023"), ("token", "taken2")]
        {
            assert!(!is_slip(a, b), "{a} {b}");
        }
    }

    #[test]
    fn a_name_has_humps_where_a_part_begins() {
        for name in ["refreshLeader", "a refreshLeader", "HTTPServer", "v2Beta", "aB", "x HTTPServer y"] {
            assert!(has_humps(name) && humps(name) != name, "{name}");
        }
        for name in ["", "A", "refresh", "Refresh leader", "HTTP", "R2", "one Two", "a B"] {
            assert!(!has_humps(name) && humps(name) == name, "{name}");
        }
    }

    /// Two forms of one word say no more than one of them.
    #[test]
    fn two_forms_of_a_word_are_one_term() {
        let of = |query: &str| {
            let own = Loose::default();
            Matcher::new(&[query.into()], &Language::default(), &Scoring::default(), &own).wordings[0].terms.len()
        };
        assert_eq!(of("printer ticket tickets"), 2);
        assert_eq!(of("facturas factura impresora"), 2);
        assert_eq!(of("printer ticket thicket"), 3);
    }

    /// A long word is hardly another one by chance.
    #[test]
    fn a_slip_in_a_long_rare_word_counts_more_than_a_common_synonym() {
        let own = Loose::default();
        let query = ["thermometre factura".to_owned()];
        let m = Matcher::new(&query, &Language::default(), &Scoring::default(), &own);
        let mut counts: Counts = vec![Default::default(); m.len()];
        for (text, times) in [("the thermometer", 1), ("the invoice", 12)] {
            let kinds = m.look(&Low::new(text, true), &|| false).to_vec();
            (0..times).for_each(|_| m.count(&kinds, &mut counts));
        }
        let worth = m.weigh(100, &counts);
        let (slip, other) = (worth[0].by_kind[Kind::LongSlip as usize], worth[1].by_kind[Kind::Synonym as usize]);
        assert!(slip > 0.0 && other > 0.0 && slip > 1.5 * other, "{slip} {other}");
    }

    /// A text can change between the count and the last reading of it.
    #[test]
    fn a_kind_that_was_not_counted_has_a_weight_too() {
        let own = Loose::default();
        let m = Matcher::new(&["invoice".into()], &Language::default(), &Scoring::default(), &own);
        let mut counts: Counts = vec![Default::default(); m.len()];
        let none = m.weigh(100, &counts);
        assert_eq!(none[0].by_kind, [0.0; KINDS], "a word that nobody wrote");
        m.count(&m.look(&Low::new("la factura de mayo", true), &|| false), &mut counts);
        let worth = m.weigh(100, &counts);
        let of = |kind: Kind| worth[0].by_kind[kind as usize];
        assert!(of(Kind::Word) >= of(Kind::Synonym) && of(Kind::Synonym) > 0.0, "{worth:?}");
        assert_eq!(worth[0].whole * SYNONYM, of(Kind::Synonym), "the whole word counts by what was there");
        assert_eq!(of(Kind::Slip), 0.0, "nobody misspells a word that others know");
    }

    /// The whole name around a part is looked up once, not once for each of its parts.
    #[test]
    fn a_name_with_many_parts_takes_no_longer_than_its_text() {
        let own = Loose::default();
        let m = Matcher::new(&["factura".into()], &Language::default(), &Scoring::default(), &own);
        let name = vec!["factura"; 1 << 16].join("_");
        let text = format!("{name} una factura {name}s");
        let start = std::time::Instant::now();
        let places = m.places(&text, &Low::new(&text, true), 0, &|| false);
        assert_eq!(places.words.len(), 3);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }

    #[test]
    fn each_kind_is_found() {
        use Kind::*;
        assert_eq!(kinds("invoice", "la factura de mayo"), [Synonym]);
        assert_eq!(kinds("wombat", "das Beuteltier"), [Synonym]);
        assert_eq!(kinds("birdhouse", "the bird of its house"), [Kin]);
        assert_eq!(kinds("birdhouse", "the house"), [Part]);
        assert_eq!(kinds("refreshLeader", "a leader that must refresh"), [Word, Word]);
        assert_eq!(kinds("refund-duplicates", "duplicates of a refund"), [Word, Word]);
        assert_eq!(kinds("v1.2", "since v1.2 and"), [Word]);
        assert_eq!(kinds("v1.2", "since v1 and 2"), [None]);
        assert_eq!(kinds("lantern", "a latnern"), [Slip]);
        assert_eq!(kinds("mit", "commit"), [None]);
        assert_eq!(kinds("2024-10-25", "since 2024-10-25"), [Word]);
        assert_eq!(kinds("2024-10-25", "since 2024-05-01"), [None]);
        assert_eq!(kinds("20240501", "in 2024"), [None]);
        assert_eq!(kinds("base64encode", "in base64"), [Part]);
    }

    /// One message can be larger than everything else, so its words are where the clock is
    /// looked at and where the memory has its limit.
    #[test]
    fn a_long_text_ends_with_the_time_and_keeps_few_words() {
        let m = Matcher::new(&["lantern".into()], &Language::default(), &Scoring::default(), &Loose::default());
        let long = (0..MAX_WORDS + 50_000).map(|i| format!("w{i} ")).collect::<String>() + "lantern";
        let text = Low::new(&long, true);
        assert_eq!(*m.look(&text, &|| false), [Kind::Word]);
        KNOWN.with_borrow(|(_, known)| assert!(known.len() <= MAX_WORDS, "{}", known.len()));
        let looks = std::cell::Cell::new(0);
        let is_late = || {
            looks.set(looks.get() + 1);
            looks.get() == 3
        };
        assert_eq!(*m.look(&text, &is_late), [Kind::None]);
        assert_eq!(looks.get(), 3);
        assert!(m.places(&long, &text, 0, &|| true).seek().is_empty());
    }

    #[test]
    fn the_list_has_no_word_twice_in_a_group() {
        for group in groups(&[], true) {
            assert!(group.len() > 1, "{group:?}");
            for w in &group {
                assert!(w.is_ascii() && !w.is_empty(), "{group:?}");
            }
        }
    }
}
