//! The questions of the harder exam must be what their classes say.

use std::collections::{BTreeMap, HashSet};
use threadgrep::config::Settings;
use threadgrep_evals::topics::{HARD_CLASSES, Split, load_hard};
use threadgrep_evals::{corpus, hard};

fn has_all(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    query.to_lowercase().split_whitespace().all(|w| text.contains(w))
}

#[test]
fn both_splits_have_the_same_classes() {
    let hard = load_hard().unwrap();
    let mut kinds: BTreeMap<(String, bool), usize> = BTreeMap::new();
    let mut ids = HashSet::new();
    for (i, t) in hard.talks.iter().enumerate() {
        assert_eq!(t.split, if i % 2 == 0 { Split::Tune } else { Split::HeldOut }, "{}", t.id);
        assert!(ids.insert(&t.id) && ids.insert(&t.folder), "{} is there twice", t.id);
        let other = if t.tool_calls.is_empty() { "agent" } else { "tool" };
        assert!(t.tool_calls.is_empty() != t.subagent.is_none(), "{}: tool calls or a subagent", t.id);
        for class in t.ask.keys() {
            assert!(
                HARD_CLASSES.contains(&class.as_str()) && (other == class || !["agent", "tool"].contains(&&**class))
            );
            *kinds.entry((class.clone(), i % 2 == 0)).or_default() += 1;
        }
    }
    for ((class, tune), n) in &kinds {
        assert!(*n >= 7 && kinds.get(&(class.clone(), !tune)).is_some_and(|m| m.abs_diff(*n) <= 2), "{class}: {n}");
    }
    // The questions of the classes with a 2 are in `again`, and another test counts them.
    for class in HARD_CLASSES.into_iter().filter(|c| !c.ends_with('2')) {
        assert!(kinds.contains_key(&(class.to_owned(), true)), "{class}: no conversation asks it");
    }
    for all in [&hard.far, &hard.near] {
        assert_eq!(all.iter().filter(|q| q.split == Split::Tune).count() * 2, all.len());
        assert!(all.len() >= 40);
    }
}

#[test]
fn no_question_is_easier_than_its_class() {
    let hard = load_hard().unwrap();
    let mut wrong = Vec::new();
    for t in &hard.talks {
        let said = format!("{}\n{}", t.title, t.messages.join("\n"));
        for (class, query) in &t.ask {
            if has_all(&said, query) {
                wrong.push(format!("{class}/{}: every word is in the messages", t.id));
            }
        }
        let agent = t.subagent.as_ref().zip(t.ask.get("agent"));
        // At most a third of the words may have another form there, such as "fallback" for "falls back".
        let missing = |said: &str, q: &str| q.split(' ').filter(|w| !has_all(said, w)).count();
        if agent.is_some_and(|(sub, q)| missing(&sub.messages.join("\n"), q) * 3 > q.split(' ').count()) {
            wrong.push(format!("agent/{}: the subagent did not say it", t.id));
        }
        for q in hard.far.iter().chain(&hard.near).filter(|q| has_all(&said, &q.text)) {
            wrong.push(format!("{}: {}", t.id, q.text));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_further_questions_are_distinct_and_not_literal() {
    let hard = load_hard().unwrap();
    let mut seen = HashSet::new();
    assert_eq!(hard.again.len(), hard.topics.len());
    for (more, topic) in hard.topics.iter().map(|t| (hard.again.iter().find(|a| a.topic == t.id).unwrap(), t)) {
        assert_eq!((more.vague.len(), more.cross.len()), (2, 3), "{}", topic.id);
        let said = format!("{}\n{}", topic.title, topic.messages.join("\n"));
        for query in more.vague.iter().chain(&more.cross) {
            assert!(seen.insert(query) && !has_all(&said, query), "{}: {query}", topic.id);
        }
    }
}

#[test]
fn a_corpus_has_all_its_conversations_or_the_run_ends() {
    let hard = load_hard().unwrap();
    let home = tempfile::tempdir().unwrap();
    let corpus = corpus::write(home.path(), &hard.topics, &hard.scenarios, 400, 1).unwrap();
    assert_eq!(corpus.scenario_targets.len(), hard.talks.len());
    let small = hard::run(&hard, &Settings::default(), Split::Tune, 60, 1).unwrap_err();
    assert!(small.contains("60 is too small"), "{small}");
}
