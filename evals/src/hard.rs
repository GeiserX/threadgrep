//! The harder exam: what a person types months later. It has its own table, so that the
//! results of the other exam can still be compared between versions.

use crate::corpus;
use crate::fixture::search;
use crate::topics::{HARD_CLASSES, Hard, Split, Unanswerable};
use serde::Serialize;
use std::collections::BTreeMap;
use std::time::Instant;
use threadgrep::config::Settings;
use threadgrep::context::Env;
use threadgrep::policy::Policy;

/// Shares of the questions of one class, or their means over several seeds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Row {
    pub queries: usize,
    pub top1: f64,
    pub top3: f64,
    pub top10: f64,
    pub mrr: f64,
    pub empty: f64,
    /// The right answer is there, and marked as weaker.
    pub weak: f64,
}

/// Questions without an answer: the share with a normal result, and the share with
/// nothing but results that are marked as weaker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Nothing {
    pub queries: usize,
    pub false_hits: f64,
    pub weak_only: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Miss {
    pub class: String,
    pub talk: String,
    pub query: String,
    pub rank: Option<usize>,
    pub returned: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub size: usize,
    pub seeds: Vec<u64>,
    pub split: Split,
    pub classes: BTreeMap<String, Row>,
    pub far: Nothing,
    pub near: Nothing,
    /// Mean time of one search in this process.
    pub milliseconds: f64,
    pub misses: Vec<Miss>,
}

fn row(ranks: &[(Option<(usize, bool)>, usize)]) -> Row {
    let share = |n: usize| n as f64 / ranks.len().max(1) as f64;
    let within = |most: usize| share(ranks.iter().filter(|r| r.0.is_some_and(|(at, _)| at <= most)).count());
    Row {
        queries: ranks.len(),
        top1: within(1),
        top3: within(3),
        top10: within(10),
        mrr: ranks.iter().filter_map(|r| r.0).fold(0.0, |sum, (at, _)| sum + 1.0 / at as f64)
            / ranks.len().max(1) as f64,
        empty: share(ranks.iter().filter(|r| r.1 == 0).count()),
        weak: share(ranks.iter().filter(|r| r.0.is_some_and(|(_, weak)| weak)).count()),
    }
}

pub fn run(hard: &Hard, settings: &Settings, split: Split, size: usize, seed: u64) -> Result<Outcome, String> {
    let home = tempfile::tempdir().map_err(|e| e.to_string())?;
    let corpus = corpus::write(home.path(), &hard.topics, &hard.scenarios, size, seed)?;
    if corpus.scenario_targets.len() != hard.talks.len() {
        return Err(format!("--size: {size} is too small for the {} conversations of this exam", hard.talks.len()));
    }
    let env = Env { home: home.path().into(), ..Env::default() };
    let (mut searches, mut spent) = (0, 0.0);
    let mut ask = |query: &str| {
        let start = Instant::now();
        let answer = search(&env, settings, &Policy::default(), query)?;
        spent += start.elapsed().as_secs_f64() * 1000.0;
        searches += 1;
        Ok::<_, String>(answer.marked().collect::<Vec<_>>())
    };
    let mut ranks: BTreeMap<String, Vec<_>> = BTreeMap::new();
    let mut misses = Vec::new();
    let mut questions: Vec<(&str, &str, &str, &String)> = Vec::new();
    for (at, target) in &corpus.scenario_targets {
        let talk = &hard.talks[*at];
        let own = talk.ask.iter().filter(|_| split.admits(talk.split));
        questions.extend(own.map(|(class, query)| (class.as_str(), talk.id.as_str(), query.as_str(), target)));
    }
    for (at, target) in &corpus.targets {
        let topic = &hard.topics[*at];
        for more in hard.again.iter().filter(|a| a.topic == topic.id && split.admits(topic.split)) {
            let all = more.vague.iter().map(|q| ("vague2", q)).chain(more.cross.iter().map(|q| ("cross2", q)));
            questions.extend(all.map(|(class, query)| (class, topic.id.as_str(), query.as_str(), target)));
        }
    }
    for (class, id, query, target) in questions {
        let found = ask(query)?;
        let rank = found.iter().position(|f| f.reference == *target).map(|i| (i + 1, found[i].weak));
        if rank.is_none_or(|(at, _)| at != 1) {
            let (class, talk, query) = (class.to_owned(), id.to_owned(), query.to_owned());
            misses.push(Miss { class, talk, query, rank: rank.map(|r| r.0), returned: found.len() });
        }
        ranks.entry(class.to_owned()).or_default().push((rank, found.len()));
    }
    let mut nothing = |all: &[Unanswerable]| {
        let (mut queries, mut strong, mut weak) = (0, 0, 0);
        for q in all.iter().filter(|q| split.admits(q.split)) {
            let found = ask(&q.text)?;
            queries += 1;
            strong += usize::from(found.iter().any(|f| !f.weak));
            weak += usize::from(!found.is_empty() && found.iter().all(|f| f.weak));
        }
        let share = |n: usize| n as f64 / queries.max(1) as f64;
        Ok::<_, String>(Nothing { queries, false_hits: share(strong), weak_only: share(weak) })
    };
    let (far, near) = (nothing(&hard.far)?, nothing(&hard.near)?);
    misses.sort_by(|a, b| (&a.class, &a.talk).cmp(&(&b.class, &b.talk)));
    let mut classes: BTreeMap<String, Row> = ranks.iter().map(|(c, r)| (c.clone(), row(r))).collect();
    classes.insert("all".into(), row(&ranks.into_values().flatten().collect::<Vec<_>>()));
    let milliseconds = spent / f64::from(searches.max(1));
    Ok(Outcome { size, seeds: vec![seed], split, classes, far, near, milliseconds, misses })
}

/// The means over several seeds. The misses are those of the first one.
pub fn mean(all: Vec<Outcome>) -> Option<Outcome> {
    let n = all.len() as f64;
    let mut out = all.first()?.clone();
    out.seeds = all.iter().flat_map(|o| o.seeds.clone()).collect();
    let over = |get: &dyn Fn(&Outcome) -> f64| all.iter().map(get).sum::<f64>() / n;
    for (class, row) in &mut out.classes {
        let of = |get: fn(&Row) -> f64| over(&|o| o.classes.get(class).map_or(0.0, get));
        (row.top1, row.top3, row.top10) = (of(|r| r.top1), of(|r| r.top3), of(|r| r.top10));
        (row.mrr, row.empty, row.weak) = (of(|r| r.mrr), of(|r| r.empty), of(|r| r.weak));
    }
    (out.far.false_hits, out.far.weak_only) = (over(&|o| o.far.false_hits), over(&|o| o.far.weak_only));
    (out.near.false_hits, out.near.weak_only) = (over(&|o| o.near.false_hits), over(&|o| o.near.weak_only));
    out.milliseconds = over(&|o| o.milliseconds);
    Some(out)
}

impl Outcome {
    pub fn table(&self) -> String {
        let split = serde_json::to_value(self.split).ok().and_then(|v| v.as_str().map(str::to_owned));
        let mut out = format!(
            "The harder exam: {} conversations, seeds {:?}, split {}\n\n{:<11}{:>8}{:>8}{:>8}{:>8}{:>8}{:>8}{:>8}\n",
            self.size,
            self.seeds,
            split.unwrap_or_default(),
            "class",
            "queries",
            "top1",
            "top3",
            "top10",
            "MRR",
            "empty",
            "weak"
        );
        for name in HARD_CLASSES.into_iter().chain(["all"]) {
            let Some(r) = self.classes.get(name) else { continue };
            out.push_str(&format!(
                "{name:<11}{:>8}{:>8.2}{:>8.2}{:>8.2}{:>8.2}{:>8.2}{:>8.2}\n",
                r.queries, r.top1, r.top3, r.top10, r.mrr, r.empty, r.weak
            ));
        }
        for (name, n) in [("far", self.far), ("near", self.near)] {
            out.push_str(&format!(
                "\n{name}: {} questions without an answer, {:.2} with a normal result, {:.2} with only weaker ones",
                n.queries, n.false_hits, n.weak_only
            ));
        }
        out.push_str(&format!("\n{:.0} ms for one search\n", self.milliseconds));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_weaker_answer_counts_and_is_told_apart() {
        let r = row(&[(Some((1, false)), 1), (Some((2, true)), 9), (None, 0), (None, 3)]);
        assert_eq!((r.top1, r.top3, r.empty, r.weak), (0.25, 0.5, 0.25, 0.25));
        assert_eq!(r.mrr, 0.375);
    }
}
