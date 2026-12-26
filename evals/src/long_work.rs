//! Each question has one long working session and five plausible short answers.
use crate::fixture::{sample, search, write};
use crate::measure::Miss;
use crate::prng::Prng;
use crate::topics::Split;
use serde::Deserialize;
use threadgrep::config::Settings;
use threadgrep::context::Env;
use threadgrep::policy::Policy;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cases {
    case: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    split: Split,
    messages: usize,
    subject: String,
    query: String,
    message: Option<String>,
    other: String,
    conditions: [String; 5],
}

fn cases() -> Result<Vec<Case>, String> {
    toml::from_str::<Cases>(include_str!("../long_work.toml")).map(|c| c.case).map_err(|e| e.to_string())
}

impl Case {
    /// Every progress message contains the subject. Only one user message
    /// describes the particular problem, at a different point in each run.
    fn threads(&self, rng: &mut Prng) -> Vec<Vec<String>> {
        let subject = &self.subject;
        let progress = |i: usize| {
            let n = i / 2 + 1;
            match i % 6 {
                0 => format!("Run the {subject} checks against sample {n}."),
                1 => format!("The {subject} report for sample {n} is ready."),
                2 => format!("Compare {subject} case {n} with the previous run."),
                3 => format!("The {subject} output for case {n} is unchanged."),
                4 => format!("Try the {subject} patch on build {n}."),
                _ => format!("Build {n} passed the {subject} tests."),
            }
        };
        let mut work: Vec<_> = (0..self.messages).map(progress).collect();
        let at = 2 * rng.below(work.len() / 2);
        work[at] = self.message.as_ref().unwrap_or(&self.query).clone();
        work[at + 1] = format!("I reproduced the {subject} problem. I'll add a regression test.");
        let mut threads = vec![work];
        for (i, condition) in self.conditions.iter().enumerate() {
            let mut short = vec![format!("{} {condition}.", self.other)];
            short.extend((1..=i).map(progress));
            threads.push(short);
        }
        threads
    }
}

type ResultRank = (Option<usize>, usize);

pub(crate) fn run(
    settings: &Settings,
    split: Split,
    seed: u64,
    misses: &mut Vec<Miss>,
) -> Result<Vec<ResultRank>, String> {
    let mut results = Vec::new();
    let mut rng = Prng::new(seed);
    for case in cases()? {
        // Draw the same positions and ids whether running one split or both.
        let threads = case.threads(&mut rng);
        let ids: Vec<_> = threads.iter().map(|_| rng.uuid()).collect();
        if !split.admits(case.split) {
            continue;
        }
        let home = tempfile::tempdir().map_err(|e| e.to_string())?;
        let env = Env { home: home.path().into(), ..Env::default() };
        let dir = home.path().join(".claude/projects/sample");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let target = format!("claude:{}", ids[0]);
        for (id, messages) in ids.into_iter().zip(threads) {
            write(&dir, &sample(id, "", &messages, settings.scoring.fold_accents))?;
        }
        let answer = search(&env, settings, &Policy::default(), &case.query)?;
        let returned = answer.conversations.len();
        let rank = answer.conversations.iter().position(|c| c.reference == target).map(|i| i + 1);
        if rank != Some(1) {
            misses.push(Miss { class: "long_work", topic: case.subject, query: case.query, rank, returned });
        }
        results.push((rank, returned));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use threadgrep::text;
    #[test]
    fn both_splits_have_literal_and_reworded_questions_with_repeated_matches() {
        let cases = cases().unwrap();
        for split in [Split::Tune, Split::HeldOut] {
            let mut lengths = vec![];
            let mut reworded = 0;
            for c in cases.iter().filter(|c| c.split == split) {
                let threads = c.threads(&mut Prng::new(1));
                let work = &threads[0];
                lengths.push(work.len());
                assert!((60..=800).contains(&work.len()));
                let words = text::terms(&c.query, &Settings::default().language, true);
                assert!(words.contains(&c.subject));
                let covers = |m: &String| words.iter().all(|word| m.to_lowercase().contains(word));
                assert_eq!(work.iter().filter(|m| covers(m)).count(), 1, "{}", c.subject);
                assert_eq!(work.iter().any(|m| m.contains(&c.query)), c.message.is_none());
                reworded += usize::from(c.message.is_some());
                for (i, thread) in threads.iter().enumerate() {
                    assert!(thread.iter().all(|m| m.to_lowercase().contains(&c.subject)));
                    if i > 0 {
                        assert_eq!(thread.len(), i);
                        assert!(!thread.iter().any(covers));
                    }
                }
            }
            assert_eq!(lengths.iter().min(), Some(&60));
            assert_eq!(lengths.iter().max(), Some(&800));
            assert_eq!(reworded * 2, lengths.len());
        }
    }
}
