//! Paired searches on the same visible messages. Only the guarded search
//! has to discard other conversations that match the entire wording.

use crate::fixture::{Sample, sample, search, write};
use crate::prng::Prng;
use crate::topics::{Split, Suite};
use serde::Serialize;
use std::fs;
use threadgrep::config::Settings;
use threadgrep::context::Env;
use threadgrep::policy::Policy;
use threadgrep::protocol::SearchAnswer;
use threadgrep::text::{self, Finder};

#[derive(Default, Serialize)]
pub struct Row {
    pub hidden_percent: usize,
    pub class: &'static str,
    pub queries: usize,
    pub local: Counts,
    pub guarded: Counts,
    pub lost_top5: usize,
    pub gained_top5: usize,
}

#[derive(Default, Serialize)]
pub struct Counts {
    pub first: usize,
    pub top5: usize,
    pub nonempty: usize,
}

impl Counts {
    fn record(&mut self, answer: &SearchAnswer, target: Option<&str>) -> bool {
        let all: Vec<_> = answer.conversations.iter().chain(&answer.weak).collect();
        let rank = all.iter().position(|c| Some(c.reference.as_str()) == target);
        self.first += usize::from(rank == Some(0));
        self.nonempty += usize::from(!all.is_empty());
        let found = rank.is_some_and(|r| r < 5);
        self.top5 += usize::from(found);
        found
    }
}

fn compare(
    row: &mut Row,
    settings: &Settings,
    query: &str,
    target: Option<&Sample>,
    matches: &[&Sample],
) -> Result<(), String> {
    let home = tempfile::tempdir().map_err(|e| e.to_string())?;
    let env = Env { home: home.path().into(), ..Env::default() };
    let dir = home.path().join(".claude/projects/sample");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let factor = 100 / (100 - row.hidden_percent);
    let visible = matches.len().div_ceil(factor);
    for s in &matches[..visible] {
        write(&dir, s)?;
    }
    // A target without any matching word still belongs in the store.
    if let Some(s) = target {
        write(&dir, s)?;
    } else if visible == 0 {
        write(&dir, &sample("empty".into(), "", &["---".into()], false))?;
    }
    let id = target.map(|s| format!("claude:{}", s.id));
    let policy = Policy::with(&settings.serve, Some("[[terms]]\nwords=['hiddenfixture']"), &env)?;
    let local = search(&env, settings, &Policy::default(), query)?;
    let clean = search(&env, settings, &policy, query)?;
    for i in 0..visible * (factor - 1) {
        let hidden = sample(format!("hidden{i}"), "", &[format!("hiddenfixture {query}")], false);
        write(&dir, &hidden)?;
    }
    let guarded = search(&env, settings, &policy, query)?;
    // With totals, the answer also counts what it hides.
    let shown = |answer: &SearchAnswer| {
        let found = serde_json::to_value((&answer.conversations, &answer.weak)).unwrap();
        let searched = (!settings.serve.totals).then(|| serde_json::to_value(&answer.searched).unwrap());
        (found, searched)
    };
    if shown(&clean) != shown(&guarded) {
        return Err(format!("hidden conversations changed the answer for {query}"));
    }
    let was = row.local.record(&local, id.as_deref());
    let now = row.guarded.record(&guarded, id.as_deref());
    row.lost_top5 += usize::from(was && !now);
    row.gained_top5 += usize::from(!was && now);
    row.queries += 1;
    Ok(())
}

pub fn run(suite: &Suite, settings: &Settings, split: Split, seed: u64) -> Result<Vec<Row>, String> {
    let scoring = &settings.scoring;
    let fold = scoring.fold_accents;
    let mut rng = Prng::new(seed);
    let mut pool = Vec::new();
    let mut queries = Vec::new();
    for t in &suite.topics {
        let at = pool.len();
        pool.push(sample(rng.uuid(), &t.title, &t.messages, fold));
        pool.push(sample(rng.uuid(), &t.sibling.title, &t.sibling.messages, fold));
        for q in &suite.topic_queries {
            if q.class == "reword" && q.topic == t.id && split.admits(t.split) {
                queries.push(("reword", q.query.as_str(), Some(at)));
            }
        }
    }
    for s in &suite.scenarios {
        if s.class == "recall" && split.admits(s.split) {
            queries.push(("recall", s.query.as_str(), Some(pool.len())));
        }
        pool.push(sample(rng.uuid(), &s.title, &s.messages, fold));
        for d in &s.decoys {
            pool.push(sample(rng.uuid(), &d.title, &d.messages, fold));
        }
    }
    for q in &suite.none_everyday {
        if split.admits(q.split) {
            queries.push(("none_everyday", q.text.as_str(), None));
        }
    }
    let mut order: Vec<_> = (0..pool.len()).collect();
    rng.shuffle(&mut order);
    let mut rows = Vec::<Row>::new();
    for (class, query, target) in queries {
        let terms = text::terms(query, &settings.language, fold);
        let finders: Vec<_> =
            terms.iter().map(|t| Finder::new(t, scoring.whole_word_below, scoring.word_forms)).collect();
        // Reserve the first place for the target if it matches. Sample by
        // shuffled index, never by the score we are trying to measure.
        let matches: Vec<_> = target
            .into_iter()
            .chain(order.iter().copied().filter(|i| Some(*i) != target))
            .map(|i| &pool[i])
            .filter(|s| finders.iter().any(|f| f.seen(&s.text).is_some()))
            .take(100)
            .collect();
        for hidden_percent in [50, 90, 99] {
            let at =
                rows.iter().position(|r| r.class == class && r.hidden_percent == hidden_percent).unwrap_or_else(|| {
                    rows.push(Row { class, hidden_percent, ..Row::default() });
                    rows.len() - 1
                });
            compare(&mut rows[at], settings, query, target.map(|i| &pool[i]), &matches)?;
        }
    }
    Ok(rows)
}

pub fn table(rows: &[Row]) -> String {
    let mut out = "hidden  class          queries   top5 local/rules   lost/gained   nonempty local/rules\n".to_owned();
    for r in rows {
        out.push_str(&format!(
            "{:>5}%  {:<14} {:>6}      {:>3}/{:<3}          {:>3}/{:<3}           {:>3}/{:<3}\n",
            r.hidden_percent,
            r.class,
            r.queries,
            r.local.top5,
            r.guarded.top5,
            r.lost_top5,
            r.gained_top5,
            r.local.nonempty,
            r.guarded.nonempty
        ));
    }
    out
}
