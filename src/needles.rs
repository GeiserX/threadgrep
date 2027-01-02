//! Letters that a pattern cannot match without.
//!
//! To ask a pattern costs much more than to look for a few letters. Everything here
//! is in the squeezed form, which is made character by character: when a pattern
//! matches a part of a text, the squeezed part is in the squeezed text.

use crate::squeeze::squeeze;
use regex_syntax::hir::{Class, Hir, HirKind};

/// More characters or choices than this are not looked at one by one.
const MOST: usize = 64;

/// At least one of these is in the squeezed form of every text that the pattern
/// matches. `None` when that is not known for sure.
pub fn needles(pattern: &str) -> Option<Vec<String>> {
    let parsed = regex_syntax::ParserBuilder::new().case_insensitive(true).build().parse(pattern).ok()?;
    find(&parsed).filter(|all| length(all) >= 2)
}

fn length(all: &[String]) -> usize {
    all.iter().map(|n| n.chars().count()).min().unwrap_or(0)
}

/// The squeezed form, when it is the same for everything that this can match.
fn exact(hir: &Hir) -> Option<String> {
    let same = |mut all: Box<dyn Iterator<Item = Option<String>> + '_>| {
        let first = all.next()??;
        all.all(|other| other.as_ref() == Some(&first)).then_some(first)
    };
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => Some(String::new()),
        HirKind::Literal(literal) => std::str::from_utf8(&literal.0).ok().map(squeeze),
        HirKind::Class(Class::Unicode(class)) => {
            let count: usize = class.ranges().iter().map(|r| r.len()).sum();
            let chars = class.ranges().iter().flat_map(|r| r.start()..=r.end());
            (count <= MOST).then(|| same(Box::new(chars.map(|c| Some(squeeze(c.encode_utf8(&mut [0; 4]))))))).flatten()
        }
        HirKind::Class(Class::Bytes(_)) => None,
        HirKind::Repetition(r) => exact(&r.sub).filter(|sub| sub.is_empty() || (r.min, r.max) == (1, Some(1))),
        HirKind::Capture(c) => exact(&c.sub),
        HirKind::Concat(all) => all.iter().map(exact).collect(),
        HirKind::Alternation(all) => same(Box::new(all.iter().map(exact))),
    }
}

fn find(hir: &Hir) -> Option<Vec<String>> {
    if let Some(whole) = exact(hir) {
        return (!whole.is_empty()).then(|| vec![whole]);
    }
    match hir.kind() {
        HirKind::Repetition(r) if r.min > 0 => find(&r.sub),
        HirKind::Capture(c) => find(&c.sub),
        // Each choice needs one of its own.
        HirKind::Alternation(all) => {
            let all: Vec<String> = all.iter().map(find).collect::<Option<Vec<_>>>()?.concat();
            (all.len() <= MOST).then_some(all)
        }
        HirKind::Concat(all) => {
            let (mut best, mut run): (Vec<String>, String) = Default::default();
            let mut offer = |some: Vec<String>| {
                if length(&some) > length(&best) {
                    best = some;
                }
            };
            for part in all {
                match exact(part) {
                    Some(text) => run.push_str(&text),
                    None => {
                        offer(vec![std::mem::take(&mut run)]);
                        find(part).into_iter().for_each(&mut offer);
                    }
                }
            }
            offer(vec![run]);
            (!best.is_empty()).then_some(best)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{normalize, plain_letters};
    use proptest::prelude::*;

    #[test]
    fn the_longest_fixed_letters_are_found() {
        for (pattern, want) in [
            (r"\bJBZ-\d{4}\b", Some(vec!["jbz"])),
            (r"\bqxv[-_ ]?zz\d+\b", Some(vec!["qxvzz"])),
            (r"\bzz(alpha|beta)quarry\b", Some(vec!["quarry"])),
            (r"^(alpha|beta|gam+a)$", Some(vec!["alpha", "beta", "ga"])),
            (r"hollow\s+(reed)\s+bay", Some(vec!["hollowreedbay"])),
            ("Kiel straße Ünal", Some(vec!["kielstrasseunal"])),
            (r"(quarry)?\d+", None),
            (r"(quarry|\d+)", None),
            (r"q[xy]v", None),
            (r"[^a-z]{3}", None),
            (r"", None),
            (r"(quarry)*", None),
            (r"a(bc){2}", Some(vec!["bc"])),
            (r"(?-i)Quarry", Some(vec!["quarry"])),
        ] {
            let want = want.map(|w| w.into_iter().map(str::to_owned).collect::<Vec<_>>());
            assert_eq!(needles(pattern), want, "{pattern}");
        }
    }

    /// A pattern is also asked about the text with plain letters. These must not
    /// have other letters than the squeezed text.
    #[test]
    fn plain_letters_squeeze_to_the_same() {
        for c in '\0'..=char::MAX {
            let c = c.to_string();
            assert_eq!(squeeze(&normalize(&plain_letters(&c), true)), squeeze(&c), "{:x?}", c.chars().next());
            // Needles and words are joined to one pattern as they are.
            assert_eq!(regex::escape(&squeeze(&c)), squeeze(&c), "{:x?}", c.chars().next());
        }
    }

    proptest! {
        #[test]
        fn no_match_without_a_needle(
            parts in proptest::collection::vec(prop_oneof![
                Just("ab"), Just("k"), Just("S"), Just("é"), Just("[-_ ]?"), Just("(ab|sk)"), Just("(?:k+|é)"), Just("s{2}"),
                Just(r"\b"), Just(r"\d*"), Just("(s|ſ)"), Just("[^a]"), Just("ﬁ"), Just("(ab)?"), Just("(?:|k)"), Just("."),
                Just("(?:s{2})?"), Just("(?:k+)?"), Just("(?:(?:ab)?){2}"), Just("(?:(?:sk){1,2}?)+"), Just("(?:k??){0,2}"),
            ], 1..5),
            text in proptest::collection::vec(prop_oneof![
                Just("ab"), Just("A"), Just("b"), Just("\u{212a}"), Just("s"), Just("ſ"), Just("é"), Just("e\u{301}"), Just("-"),
                Just("SK"), Just("7"), Just(" "), Just("ﬁ"), Just("Ａ"), Just("ß"),
            ], 0..10),
        ) {
            let (pattern, text) = (parts.concat(), text.concat());
            let made = regex::RegexBuilder::new(&pattern).case_insensitive(true).build().unwrap();
            if let Some(all) = needles(&pattern) {
                let low = squeeze(&text);
                let is_near = all.iter().any(|n| low.contains(n.as_str()));
                let is_match = made.is_match(&text) || made.is_match(&normalize(&plain_letters(&text), true));
                prop_assert!(is_near || !is_match, "{pattern} {text} {all:?}");
            }
        }
    }
}
