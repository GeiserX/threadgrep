//! The lowest results that are still accepted, from `floor.toml`.

use crate::measure::Outcome;
use crate::topics::{CLASSES, Split};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Floor {
    /// What was measured. The flags of the same name win.
    pub size: usize,
    pub split: Split,
    pub seed: u64,
    pub max_false_hits: f64,
    pub max_mixed_false_hits: f64,
    pub classes: BTreeMap<String, Lowest>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lowest {
    pub top1: f64,
    pub top3: f64,
    pub top10: f64,
}

impl Floor {
    pub fn load(path: &Path) -> Result<Self, String> {
        let fault = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let floor: Self =
            toml::from_str(&std::fs::read_to_string(path).map_err(|e| fault(&e))?).map_err(|e| fault(&e))?;
        // A class without a floor would pass whatever happens.
        match CLASSES.iter().find(|c| !floor.classes.contains_key(**c)) {
            Some(class) => Err(fault(&format!("there is no floor for {class}"))),
            None => Ok(floor),
        }
    }

    /// Classes whose floor is zero on all ranks. They are measured, not guarded.
    pub fn unguarded(&self) -> Vec<&str> {
        CLASSES
            .iter()
            .copied()
            .filter(|c| self.classes.get(*c).is_some_and(|l| l.top1 <= 0.0 && l.top3 <= 0.0 && l.top10 <= 0.0))
            .collect()
    }

    /// One line for each result below the floor.
    pub fn failures(&self, outcome: &Outcome) -> Vec<String> {
        let mut out = Vec::new();
        for (class, low) in &self.classes {
            let Some(got) = outcome.classes.get(class.as_str()) else {
                out.push(format!("{class}: there is no such class"));
                continue;
            };
            if got.queries == 0 {
                out.push(format!("{class}: no query ran"));
            }
            for (name, got, low) in
                [("top1", got.top1, low.top1), ("top3", got.top3, low.top3), ("top10", got.top10, low.top10)]
            {
                if got < low {
                    out.push(format!("{class} {name}: {got:.2} is below the floor of {low:.2}"));
                }
            }
        }
        if outcome.none.queries == 0 {
            out.push("none: no query ran".into());
        }
        if outcome.none.false_hits > self.max_false_hits {
            let got = outcome.none.false_hits;
            out.push(format!("none: false hits of {got:.2} are above the limit of {:.2}", self.max_false_hits));
        }
        if outcome.none_mixed.queries == 0 {
            out.push("none_mixed: no query ran".into());
        }
        if outcome.none_mixed.false_hits > self.max_mixed_false_hits {
            let got = outcome.none_mixed.false_hits;
            out.push(format!(
                "none_mixed: false hits of {got:.2} are above the limit of {:.2}",
                self.max_mixed_false_hits
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measure::{NoAnswer, Score};

    fn outcome(top: f64, queries: usize, false_hits: f64, mixed_false_hits: f64) -> Outcome {
        let score = Score { queries, top1: top, top3: top, top10: top, mrr: top, empty: 0.0, weak: 0.0 };
        Outcome {
            size: 1,
            seed: 1,
            split: Split::All,
            topics: 1,
            all_topics: 1,
            sampled: false,
            classes: CLASSES.iter().map(|c| (*c, score)).collect(),
            overall: score,
            none: NoAnswer { queries, false_hits, weak_only: 0.0, above_median: 0.0 },
            none_mixed: NoAnswer { queries, false_hits: mixed_false_hits, weak_only: 0.0, above_median: 0.0 },
            seconds: 0.0,
            misses: vec![],
        }
    }

    #[test]
    fn each_kind_of_loss_is_named() {
        let lowest = || Lowest { top1: 0.5, top3: 0.6, top10: 0.7 };
        let classes = CLASSES.iter().map(|c| (c.to_string(), lowest())).collect();
        let floor =
            Floor { size: 1, split: Split::All, seed: 1, max_false_hits: 0.05, max_mixed_false_hits: 0.3, classes };
        let n = CLASSES.len();
        assert_eq!(floor.failures(&outcome(0.7, 9, 0.05, 0.3)), [""; 0]);
        assert_eq!(floor.failures(&outcome(0.65, 9, 0.0, 0.0)).len(), n);
        assert_eq!(floor.failures(&outcome(0.4, 9, 0.0, 0.0)).len(), 3 * n);
        assert_eq!(floor.failures(&outcome(0.7, 9, 0.1, 0.0)).len(), 1);
        assert_eq!(floor.failures(&outcome(0.7, 9, 0.0, 0.4)).len(), 1);
        assert_eq!(floor.failures(&outcome(0.7, 0, 0.0, 0.0)).len(), n + 2);
        let mut less = outcome(0.7, 9, 0.0, 0.0);
        less.classes.remove(CLASSES[0]);
        assert_eq!(floor.failures(&less).len(), 1);
    }
}
