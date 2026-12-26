//! The suite itself must be sound, or its numbers mean nothing.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use threadgrep_evals::filler::Filler;
use threadgrep_evals::prng::Prng;
use threadgrep_evals::topics::{Split, load};
use threadgrep_evals::{corpus, topics::CLASSES};

fn words(text: &str) -> Vec<String> {
    let split = |c: char| !(c.is_alphanumeric() || "-_'’".contains(c));
    text.to_lowercase().split(split).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

fn has_all(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    words(query).iter().all(|w| text.contains(w))
}

#[test]
fn the_splits_are_alike_and_large_enough() {
    let suite = load().unwrap();
    assert!(suite.topics.len() >= 64 && suite.none.len() >= 40);
    let mut kinds: BTreeMap<(String, bool), usize> = BTreeMap::new();
    for (i, topic) in suite.topics.iter().enumerate() {
        assert_eq!(topic.split, if i % 2 == 0 { Split::Tune } else { Split::HeldOut }, "{}", topic.id);
        let kind = if matches!(topic.language.as_str(), "en" | "es") { topic.language.clone() } else { "other".into() };
        *kinds.entry((kind, i % 2 == 0)).or_default() += 1;
    }
    for ((kind, tune), n) in &kinds {
        assert_eq!(kinds[&(kind.clone(), !tune)], *n, "{kind}");
    }
    for split in [Split::Tune, Split::HeldOut] {
        let topics = suite.topics.iter().filter(|t| t.split == split).count();
        let none = suite.none.iter().filter(|q| q.split == split).count();
        assert!(topics * CLASSES.len() + none >= 200, "{split:?}");
    }
}

#[test]
fn each_query_is_what_its_class_says() {
    let suite = load().unwrap();
    let mut ids = HashSet::new();
    let mut wrong = Vec::new();
    for t in &suite.topics {
        assert!(ids.insert(&t.id), "{} is there twice", t.id);
        for said in [&t.messages, &t.sibling.messages] {
            assert!((4..=8).contains(&said.len()), "{}", t.id);
        }
        let all = format!("{}\n{}", t.title, t.messages.join("\n"));
        let sibling = format!("{}\n{}", t.sibling.title, t.sibling.messages.join("\n"));
        let q = &t.queries;
        if !has_all(&all, &q.exact) {
            let missing: Vec<_> = words(&q.exact).into_iter().filter(|w| !has_all(&all, w)).collect();
            wrong.push(format!("{}: exact has other words: {missing:?}", t.id));
        }
        if !(3..=7).contains(&q.phrase.split_whitespace().count()) || !t.messages.iter().any(|m| m.contains(&q.phrase))
        {
            wrong.push(format!("{}: phrase is not in the text", t.id));
        }
        if sibling.contains(&q.phrase) {
            wrong.push(format!("{}: phrase is in the sibling as well", t.id));
        }
        for (class, query) in [("exact", &q.exact), ("sibling", &q.sibling)] {
            if has_all(&sibling, query) {
                wrong.push(format!("{}: {class} fits the sibling as well", t.id));
            }
        }
        if has_all(&all, &q.typo) || has_all(&all, &q.vague) || has_all(&all, &q.cross) {
            wrong.push(format!("{}: typo, vague or cross is an exact query", t.id));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Otherwise a distractor would be a right answer that counts as a miss.
#[test]
fn no_distractor_answers_a_query() {
    let suite = load().unwrap();
    let filler = Filler::load().unwrap();
    let mut rng = Prng::new(1);
    for _ in 0..3000 {
        let thread = filler.thread(&mut rng);
        let text = format!("{}\n{}", thread.title, thread.messages.join("\n"));
        assert!(!text.contains('{'), "a slot was not filled: {text}");
        for t in &suite.topics {
            let q = &t.queries;
            assert!(!text.contains(&q.phrase), "{}: {}", t.id, q.phrase);
            for query in [&q.exact, &q.sibling] {
                assert!(!has_all(&text, query), "{}: {query}", t.id);
            }
        }
        for query in &suite.none {
            assert!(!has_all(&text, &query.text), "{}", query.text);
        }
    }
    for t in &suite.topics {
        for query in &suite.none {
            assert!(!has_all(&t.messages.join("\n"), &query.text), "{}", query.text);
        }
    }
}

fn text_files(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![folder.to_owned()];
    while let Some(next) = todo.pop() {
        for entry in std::fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else if path.extension().is_some_and(|e| e == "jsonl") {
                out.insert(path.strip_prefix(folder).unwrap().to_owned(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

#[test]
fn a_seed_always_writes_the_same_bytes() {
    let suite = load().unwrap();
    let write = |seed| {
        let home = tempfile::tempdir().unwrap();
        let targets = corpus::write(home.path(), &suite.topics, 200, seed).unwrap().targets;
        (targets, text_files(home.path()))
    };
    let first = write(7);
    assert!(first.1.keys().any(|p| p.starts_with(".codex")) && first.1.keys().any(|p| p.starts_with(".claude")));
    assert!(first.1.keys().any(|p| p.to_string_lossy().contains("/subagents/")));
    assert_eq!(first.0.len(), suite.topics.len());
    assert!(first == write(7), "two runs differ");
    assert!(first.1 != write(8).1, "the seed changes nothing");
}

#[test]
fn a_small_corpus_keeps_both_splits() {
    let suite = load().unwrap();
    let home = tempfile::tempdir().unwrap();
    let targets = corpus::write(home.path(), &suite.topics, 100, 1).unwrap().targets;
    let tune = targets.iter().filter(|(i, _)| suite.topics[*i].split == Split::Tune).count();
    assert_eq!((targets.len(), tune), (32, 16));
}
