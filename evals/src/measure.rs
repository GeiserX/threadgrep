//! Runs every query through the search engine and counts where the answer is.

use crate::corpus::{Corpus, day_ms};
use crate::topics::{CLASSES, EXTRA_QUERY_CLASSES, SCENARIO_CLASSES, Split, Suite, TOPIC_CLASSES};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;
use threadgrep::config::Settings;
use threadgrep::context::{Ctx, Env};
use threadgrep::engine::Engine;
use threadgrep::policy::Policy;
use threadgrep::protocol::SearchRequest;

const LIMIT: usize = 10;
/// Above this size only a part of the queries runs.
const FULL_SIZE: usize = 1000;
const SAMPLE: usize = 16;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Score {
    pub queries: usize,
    /// Shares of the queries whose conversation is among the first results.
    pub top1: f64,
    pub top3: f64,
    pub top10: f64,
    /// Mean of 1 / rank. A conversation that is not in the top 10 counts as 0.
    pub mrr: f64,
    /// The share of queries that returned nothing at all.
    pub empty: f64,
    /// The share whose first result is marked as weak.
    pub weak: f64,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct NoAnswer {
    pub queries: usize,
    /// The share of queries that returned a normal result, one that is not marked as weak.
    pub false_hits: f64,
    /// The share of queries that returned only results that are marked as weak.
    pub weak_only: f64,
    /// The share whose best score is above the median best score of the other
    /// classes. Those look as good as a real answer.
    pub above_median: f64,
}

#[derive(Serialize)]
pub struct Miss {
    pub class: &'static str,
    pub topic: String,
    pub query: String,
    /// `None`: not in the top 10.
    pub rank: Option<usize>,
    /// How many conversations came back, at most 10.
    pub returned: usize,
}

#[derive(Serialize)]
pub struct Outcome {
    pub size: usize,
    pub seed: u64,
    pub split: Split,
    pub topics: usize,
    pub all_topics: usize,
    /// True when only an even sample of the queries ran.
    pub sampled: bool,
    pub classes: BTreeMap<&'static str, Score>,
    pub overall: Score,
    pub none: NoAnswer,
    pub none_mixed: NoAnswer,
    pub seconds: f64,
    /// The queries whose conversation is not the first result.
    pub misses: Vec<Miss>,
}

/// Every k-th item, so that at most `most` are left, from all parts of the list.
fn evenly<T>(all: Vec<T>, most: usize) -> Vec<T> {
    let n = all.len();
    let take = most.min(n);
    all.into_iter().enumerate().filter(|(i, _)| i * take / n != (i + 1) * take / n).map(|(_, x)| x).collect()
}

fn share(part: usize, all: usize) -> f64 {
    if all == 0 { 0.0 } else { part as f64 / all as f64 }
}

/// The references, and the score of the first one with its mark as weak.
type Answer = (Vec<String>, Option<(f64, bool)>);

/// The rank of the conversation, the number of all results, and whether the first one is
/// marked as weak.
pub type Place = (Option<usize>, usize, bool);

fn score(results: &[Place]) -> Score {
    let ranks = || results.iter().filter_map(|(rank, ..)| *rank);
    let within = |n: usize| share(ranks().filter(|r| *r <= n).count(), results.len());
    let mrr = ranks().fold(0.0, |sum, r| sum + 1.0 / r as f64) / results.len().max(1) as f64;
    let empty = share(results.iter().filter(|(_, n, _)| *n == 0).count(), results.len());
    let weak = share(results.iter().filter(|(.., weak)| *weak).count(), results.len());
    Score { queries: results.len(), top1: within(1), top3: within(3), top10: within(LIMIT), mrr, empty, weak }
}

pub fn run(suite: &Suite, corpus: &Corpus, settings: &Settings, split: Split, seed: u64) -> Result<Outcome, String> {
    let start = Instant::now();
    let env = Env { home: corpus.home.clone(), vars: BTreeMap::new() };
    // The references and the best score of one search.
    let search_with =
        |query: &str, folder: Option<&str>, since: Option<i64>, until: Option<i64>| -> Result<Answer, String> {
            let ctx = Ctx::new(env.clone(), None);
            let filtered = folder.is_some() || since.is_some() || until.is_some();
            let request = SearchRequest {
                queries: vec![query.to_owned()],
                folders: folder.into_iter().map(str::to_owned).collect(),
                since,
                until,
                role: settings.search.role,
                archived: settings.search.archived,
                subagents: settings.search.subagents,
                hidden: settings.search.hidden,
                limit: LIMIT,
                scoring: settings.scoring.clone(),
                language: settings.language.clone(),
                is_own: true,
                ..SearchRequest::default()
            };
            let engine = Engine { settings, policy: &Policy::default(), ctx: &ctx };
            let answer = engine.search(&request).map_err(|e| format!("{query}: {}", e.message))?;
            let seen = answer.searched.conversations;
            if let Some(w) = answer.searched.warnings.first() {
                return Err(format!("the engine could not read the corpus: {}", w.message));
            }
            if filtered {
                if seen == 0 || (!settings.search.subagents && seen > corpus.conversations as u64) {
                    return Err(format!("filtered search saw {seen} of {} conversations", corpus.conversations));
                }
            } else if settings.search.subagents {
                if seen < corpus.conversations as u64 {
                    return Err(format!("the engine saw {seen} of {} conversations", corpus.conversations));
                }
            } else if seen != corpus.conversations as u64 {
                return Err(format!("the engine saw {seen} of {} conversations", corpus.conversations));
            }
            let found: Vec<_> = answer.marked().collect();
            let best = found.first().map(|c| (c.score, c.weak));
            Ok((found.into_iter().map(|c| c.reference).collect(), best))
        };
    let search = |query: &str| search_with(query, None, None, None);
    let targets: Vec<_> = corpus.targets.iter().filter(|(i, _)| split.admits(suite.topics[*i].split)).collect();
    let target_by_id: HashMap<&str, &str> =
        targets.iter().map(|(i, reference)| (suite.topics[*i].id.as_str(), reference.as_str())).collect();
    let sampled = corpus.conversations > FULL_SIZE;
    let (mut classes, mut every) = (BTreeMap::new(), Vec::new());
    let (mut best_scores, mut misses) = (Vec::new(), Vec::new());
    for (at, class) in TOPIC_CLASSES.into_iter().enumerate() {
        let mine = if sampled { evenly(targets.clone(), SAMPLE) } else { targets.clone() };
        let mut results = Vec::with_capacity(mine.len());
        for (i, reference) in mine {
            let topic = &suite.topics[*i];
            let query = topic.queries.all()[at];
            let (found, best) = search(query)?;
            let rank = found.iter().position(|f| f == reference).map(|p| p + 1);
            best_scores.extend(best.filter(|(_, weak)| !weak).map(|(score, _)| score));
            if rank != Some(1) {
                misses.push(Miss { class, topic: topic.id.clone(), query: query.into(), rank, returned: found.len() });
            }
            results.push((rank, found.len(), best.is_some_and(|(_, weak)| weak)));
        }
        classes.insert(class, score(&results));
        every.extend(results);
    }
    for class in EXTRA_QUERY_CLASSES {
        let mine: Vec<_> = suite
            .topic_queries
            .iter()
            .filter(|q| q.class == class)
            .filter_map(|q| target_by_id.get(q.topic.as_str()).map(|reference| (q, *reference)))
            .collect();
        let mine = if sampled { evenly(mine, SAMPLE) } else { mine };
        let mut results = Vec::with_capacity(mine.len());
        for (q, reference) in mine {
            let (found, best) = search(&q.query)?;
            let rank = found.iter().position(|f| f == reference).map(|p| p + 1);
            best_scores.extend(best.filter(|(_, weak)| !weak).map(|(score, _)| score));
            if rank != Some(1) {
                misses.push(Miss {
                    class,
                    topic: q.topic.clone(),
                    query: q.query.clone(),
                    rank,
                    returned: found.len(),
                });
            }
            results.push((rank, found.len(), best.is_some_and(|(_, weak)| weak)));
        }
        classes.insert(class, score(&results));
        every.extend(results);
    }
    for class in SCENARIO_CLASSES {
        let mine: Vec<_> = corpus
            .scenario_targets
            .iter()
            .filter(|(i, _)| {
                let s = &suite.scenarios[*i];
                s.class == class && split.admits(s.split)
            })
            .collect();
        let mine = if sampled { evenly(mine, SAMPLE) } else { mine };
        let mut results = Vec::with_capacity(mine.len());
        for (i, reference) in mine {
            let s = &suite.scenarios[*i];
            let (found, best) =
                search_with(&s.query, s.filter_folder.as_deref(), s.since_day.map(day_ms), s.until_day.map(day_ms))?;
            let rank = found.iter().position(|f| f == reference).map(|p| p + 1);
            best_scores.extend(best.filter(|(_, weak)| !weak).map(|(score, _)| score));
            if rank != Some(1) {
                misses.push(Miss { class, topic: s.id.clone(), query: s.query.clone(), rank, returned: found.len() });
            }
            results.push((rank, found.len(), best.is_some_and(|(_, weak)| weak)));
        }
        classes.insert(class, score(&results));
        every.extend(results);
    }
    // Keep the large working sessions out of the other classes' corpus.
    let results = crate::long_work::run(settings, split, seed, &mut misses)?;
    classes.insert("long_work", score(&results));
    every.extend(results);
    best_scores.sort_by(f64::total_cmp);
    let median = best_scores.get(best_scores.len() / 2).copied().unwrap_or(f64::INFINITY);
    let eval_none = |all: &[crate::topics::Unanswerable]| -> Result<NoAnswer, String> {
        let mut qs: Vec<_> = all.iter().filter(|q| split.admits(q.split)).collect();
        if sampled {
            qs = evenly(qs, SAMPLE);
        }
        let (mut hits, mut weak_only, mut above) = (0, 0, 0);
        for query in &qs {
            let (_, best) = search(&query.text)?;
            hits += usize::from(best.is_some_and(|(_, weak)| !weak));
            weak_only += usize::from(best.is_some_and(|(_, weak)| weak));
            above += usize::from(best.is_some_and(|(score, weak)| !weak && score > median));
        }
        Ok(NoAnswer {
            queries: qs.len(),
            false_hits: share(hits, qs.len()),
            weak_only: share(weak_only, qs.len()),
            above_median: share(above, qs.len()),
        })
    };
    let none = eval_none(&suite.none)?;
    let none_mixed = eval_none(&suite.none_mixed)?;
    Ok(Outcome {
        size: corpus.conversations,
        seed,
        split,
        topics: targets.len(),
        all_topics: suite.topics.iter().filter(|t| split.admits(t.split)).count(),
        sampled,
        classes,
        overall: score(&every),
        none,
        none_mixed,
        seconds: start.elapsed().as_secs_f64(),
        misses,
    })
}

impl Outcome {
    pub fn table(&self) -> String {
        let split = serde_json::to_value(self.split).ok().and_then(|v| v.as_str().map(str::to_owned));
        let mut out = format!(
            "{} conversations, seed {}, split {}, {} of {} topics\n",
            self.size,
            self.seed,
            split.unwrap_or_default(),
            self.topics,
            self.all_topics
        );
        if self.topics < self.all_topics {
            out.push_str("The corpus is too small for all topics, so an even part of them is in it.\n");
        }
        if self.sampled {
            out.push_str(&format!("Sampled: at most {SAMPLE} queries of each class ran, taken evenly.\n"));
        }
        out.push_str(&format!(
            "\n{:<11}{:>8}{:>8}{:>8}{:>8}{:>8}{:>8}{:>8}\n",
            "class", "queries", "top1", "top3", "top10", "MRR", "empty", "weak"
        ));
        let mut row = |name: &str, s: &Score| {
            out.push_str(&format!(
                "{name:<11}{:>8}{:>8.2}{:>8.2}{:>8.2}{:>8.2}{:>8.2}{:>8.2}\n",
                s.queries, s.top1, s.top3, s.top10, s.mrr, s.empty, s.weak
            ));
        };
        CLASSES.iter().for_each(|c| row(c, &self.classes[c]));
        row("all", &self.overall);
        out.push_str(&format!(
            "\nnone: {} queries without an answer, {:.2} returned a normal result, {:.2} only weak ones, {:.2} scored above the median answer\n",
            self.none.queries, self.none.false_hits, self.none.weak_only, self.none.above_median
        ));
        out.push_str(&format!(
            "none_mixed: {} near-miss queries without an answer, {:.2} returned a normal result, {:.2} only weak ones, {:.2} scored above the median answer\n",
            self.none_mixed.queries, self.none_mixed.false_hits, self.none_mixed.weak_only, self.none_mixed.above_median
        ));
        out.push_str(&format!("{:.1} s\n", self.seconds));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_become_shares() {
        let s = score(&[(Some(1), 3, false), (Some(2), 10, true), (Some(10), 10, false), (None, 0, false)]);
        assert_eq!((s.top1, s.top3, s.top10, s.mrr, s.empty, s.weak), (0.25, 0.5, 0.75, 0.4, 0.25, 0.25));
        assert_eq!(score(&[]).mrr, 0.0);
    }

    #[test]
    fn a_sample_is_even() {
        assert_eq!(evenly((0..10).collect(), 5), [1, 3, 5, 7, 9]);
        assert_eq!(evenly((0..3).collect(), 5), [0, 1, 2]);
        assert!(evenly(Vec::<u8>::new(), 5).is_empty());
    }
}
