//! What a search run shares: where it may look, how long, and what went wrong.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// The environment, passed in so that tests can replace it.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub home: PathBuf,
    pub vars: BTreeMap<String, String>,
}

impl Env {
    pub fn real() -> Self {
        let vars: BTreeMap<_, _> =
            std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
        Self { home: vars.get("HOME").map(PathBuf::from).unwrap_or_default(), vars }
    }

    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// Replaces a leading `~`.
    pub fn expand(&self, path: &str) -> PathBuf {
        match path.strip_prefix('~') {
            Some("") => self.home.clone(),
            Some(rest) if rest.starts_with('/') => self.home.join(&rest[1..]),
            _ => PathBuf::from(path),
        }
    }

    /// A folder below an XDG base folder, or below its default in the home folder.
    pub fn xdg(&self, var: &str, default: &str, rest: &str) -> PathBuf {
        self.var(var).map_or_else(|| self.home.join(default), PathBuf::from).join(rest)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Warning {
    pub source: String,
    pub message: String,
    /// How many times it happened.
    pub count: u64,
    /// One file it happened in. Left out when the serving side is restricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
}

/// Source and message, with the count and one example.
type Warnings = BTreeMap<(String, String), (u64, Option<String>)>;

/// Collects problems from all threads and joins the ones that are alike.
#[derive(Default)]
pub struct Report {
    warnings: Mutex<Warnings>,
}

impl Report {
    pub fn warn(&self, source: &str, message: impl Into<String>, path: Option<&Path>) {
        self.warn_many(source, message, path, 1);
    }

    pub fn warn_many(&self, source: &str, message: impl Into<String>, path: Option<&Path>, count: u64) {
        if count == 0 {
            return;
        }
        let mut all = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
        let entry = all.entry((source.to_owned(), message.into())).or_default();
        entry.0 += count;
        if entry.1.is_none() {
            entry.1 = path.map(|p| p.display().to_string());
        }
    }

    pub fn take(&self) -> Vec<Warning> {
        let mut all = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *all)
            .into_iter()
            .map(|((source, message), (count, example))| Warning { source, message, count, example })
            .collect()
    }
}

/// Passed to every adapter call.
pub struct Ctx {
    pub env: Env,
    pub report: Report,
    pub deadline: Option<Instant>,
    /// A longer line in a text file is skipped with a warning.
    pub max_line: usize,
    stopped: AtomicBool,
}

impl Ctx {
    pub fn new(env: Env, deadline: Option<Instant>) -> Self {
        Self {
            env,
            report: Report::default(),
            deadline,
            max_line: crate::lines::MAX_LINE,
            stopped: AtomicBool::new(false),
        }
    }

    /// True once the time limit has passed. An adapter that gets `true` stops
    /// and returns what it has. The engine then marks the result incomplete.
    pub fn expired(&self) -> bool {
        if self.stopped.load(Ordering::Relaxed) {
            return true;
        }
        let late = self.deadline.is_some_and(|d| Instant::now() >= d);
        if late {
            self.stopped.store(true, Ordering::Relaxed);
        }
        late
    }

    pub fn was_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}
