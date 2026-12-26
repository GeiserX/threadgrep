//! The suite itself must be sound, or its numbers mean nothing.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use threadgrep_evals::corpus;
use threadgrep_evals::filler::Filler;
use threadgrep_evals::prng::Prng;
use threadgrep_evals::topics::{EXTRA_QUERY_CLASSES, SCENARIO_CLASSES, Split, TOPIC_CLASSES, load};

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
        assert!(topics * TOPIC_CLASSES.len() + none >= 200, "{split:?}");
    }
}

#[test]
fn extra_query_classes_are_balanced_and_valid() {
    let suite = load().unwrap();
    let by_id: BTreeMap<&str, _> = suite.topics.iter().map(|t| (t.id.as_str(), t)).collect();
    for class in EXTRA_QUERY_CLASSES {
        let mine: Vec<_> = suite.topic_queries.iter().filter(|q| q.class == class).collect();
        let tune = mine.iter().filter(|q| by_id[q.topic.as_str()].split == Split::Tune).count();
        let held = mine.iter().filter(|q| by_id[q.topic.as_str()].split == Split::HeldOut).count();
        assert!(tune >= 10 && tune == held, "{class}: tune={tune}, held-out={held}");
        let mut seen = HashSet::new();
        for q in mine {
            let topic = by_id.get(q.topic.as_str()).unwrap_or_else(|| panic!("unknown topic {}", q.topic));
            assert!(seen.insert(&q.topic), "{class}: duplicate topic {}", q.topic);
            let all = format!("{}\n{}", topic.title, topic.messages.join("\n"));
            let sibling = format!("{}\n{}", topic.sibling.title, topic.sibling.messages.join("\n"));
            assert!(!has_all(&sibling, &q.query), "{class}/{}: fits sibling", topic.id);
            match class {
                "reword" => {
                    assert!(!has_all(&all, &q.query), "reword/{}: is an exact query", topic.id);
                }
                "split" => {
                    assert!(
                        !topic.messages.iter().any(|m| has_all(&format!("{}\n{m}", topic.title), &q.query)),
                        "split/{}: all words appear in one message + title",
                        topic.id
                    );
                }
                "rare" => {
                    assert!(words(&q.query).len() >= 5, "rare/{}: too few words", topic.id);
                }
                _ => {}
            }
        }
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
        for query in suite.none.iter().chain(&suite.none_mixed) {
            assert!(!has_all(&text, &query.text), "{}", query.text);
        }
    }
    for t in &suite.topics {
        for query in suite.none.iter().chain(&suite.none_mixed) {
            assert!(!has_all(&t.messages.join("\n"), &query.text), "{}", query.text);
        }
    }
    let mixed_tune = suite.none_mixed.iter().filter(|q| q.split == Split::Tune).count();
    let mixed_held = suite.none_mixed.iter().filter(|q| q.split == Split::HeldOut).count();
    assert!(mixed_tune >= 25 && mixed_tune == mixed_held, "none_mixed: tune={mixed_tune}, held={mixed_held}");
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
fn scenarios_are_balanced_valid_and_do_not_leak() {
    let suite = load().unwrap();
    let mut ids = HashSet::new();
    for class in SCENARIO_CLASSES {
        let mine: Vec<_> = suite.scenarios.iter().filter(|s| s.class == class).collect();
        let tune = mine.iter().filter(|s| s.split == Split::Tune).count();
        let held = mine.iter().filter(|s| s.split == Split::HeldOut).count();
        assert!(tune >= 8 && tune == held, "{class}: tune={tune}, held-out={held}");
        for s in mine {
            assert!(ids.insert(&s.id), "duplicate scenario id {}", s.id);
            let visible = format!("{}\n{}", s.title, s.messages.join("\n"));
            match class {
                "tool_text" => {
                    assert!(!s.tool_calls.is_empty(), "tool_text/{}: missing tool_calls", s.id);
                    let visible_low = visible.to_lowercase();
                    assert!(
                        s.query.split_whitespace().all(|w| !visible_low.contains(&w.to_lowercase())),
                        "tool_text/{}: query word appears in visible prose",
                        s.id
                    );
                    let mut hidden = String::new();
                    for tc in &s.tool_calls {
                        for part in [&tc.file, &tc.command, &tc.output].into_iter().flatten() {
                            hidden.push('\n');
                            hidden.push_str(part);
                        }
                    }
                    assert!(has_all(&hidden, &s.query), "tool_text/{}: query word missing from tool calls", s.id);
                }
                "folder_name" => {
                    let folder = s.folder.as_deref().unwrap_or("");
                    assert!(!folder.is_empty(), "folder_name/{}: missing folder", s.id);
                    let visible_low = visible.to_lowercase();
                    assert!(
                        s.query.split_whitespace().all(|w| !visible_low.contains(&w.to_lowercase())),
                        "folder_name/{}: query word appears in visible prose",
                        s.id
                    );
                    assert!(has_all(folder, &s.query), "folder_name/{}: query word missing from folder", s.id);
                }
                "context" => {
                    assert!(
                        s.filter_folder.is_some() || s.since_day.is_some() || s.until_day.is_some(),
                        "context/{}: missing filter",
                        s.id
                    );
                    if let Some(f) = &s.filter_folder {
                        assert!(
                            corpus::PROJECT_POOL.contains(&f.as_str()),
                            "context/{}: folder {f} must be in shared PROJECT_POOL so distractors share it",
                            s.id
                        );
                    }
                    if let (Some(since), Some(until), Some(day)) = (s.since_day, s.until_day, s.day) {
                        assert!(day >= since && day < until && until - since >= 14, "context/{}: bad window", s.id);
                    }
                    assert!(!s.decoys.is_empty(), "context/{}: needs at least one same-context decoy", s.id);
                }
                "near_dup" => {
                    assert!(s.decoys.len() >= 2, "near_dup/{}: needs at least 2 decoys", s.id);
                    for d in &s.decoys {
                        let dtext = format!("{}\n{}", d.title, d.messages.join("\n"));
                        assert!(!has_all(&dtext, &s.query), "near_dup/{}: decoy answers query", s.id);
                    }
                }
                "long" => {
                    assert!(
                        (s.pad_before + s.pad_after) * 2 + s.messages.len() >= 40,
                        "long/{}: needs at least 40 messages",
                        s.id
                    );
                }
                "subagent" => {
                    assert!(s.subagent.is_some(), "subagent/{}: missing subagent thread", s.id);
                }
                _ => {}
            }
        }
    }
}

#[test]
fn a_seed_always_writes_the_same_bytes() {
    let suite = load().unwrap();
    let write = |seed| {
        let home = tempfile::tempdir().unwrap();
        let targets = corpus::write(home.path(), &suite.topics, &suite.scenarios, 500, seed).unwrap().targets;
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
    let targets = corpus::write(home.path(), &suite.topics, &suite.scenarios, 100, 1).unwrap().targets;
    let tune = targets.iter().filter(|(i, _)| suite.topics[*i].split == Split::Tune).count();
    assert_eq!((targets.len(), tune), (32, 16));
}
