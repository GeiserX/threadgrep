//! The hand-written conversations and the queries for them, from `topics/`.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Split {
    /// For trying out scoring settings.
    Tune,
    /// Never looked at while tuning. Only these numbers are reported.
    HeldOut,
    All,
}

impl Split {
    pub fn admits(self, other: Self) -> bool {
        self == Self::All || self == other
    }
}

/// What was said, the user first and then in turns.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thread {
    pub title: String,
    pub messages: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Topic {
    pub id: String,
    pub split: Split,
    pub language: String,
    pub title: String,
    pub messages: Vec<String>,
    /// The same subject with another outcome. Finding it instead is a miss.
    pub sibling: Thread,
    pub queries: Queries,
}

/// One query of each class.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queries {
    pub exact: String,
    pub phrase: String,
    pub vague: String,
    pub typo: String,
    pub order: String,
    pub cross: String,
    pub sibling: String,
}

pub const CLASSES: [&str; 7] = ["exact", "phrase", "vague", "typo", "order", "cross", "sibling"];

impl Queries {
    /// In the order of [`CLASSES`].
    pub fn all(&self) -> [&str; 7] {
        [&self.exact, &self.phrase, &self.vague, &self.typo, &self.order, &self.cross, &self.sibling]
    }
}

/// A query that has no answer.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unanswerable {
    pub split: Split,
    pub text: String,
}

pub struct Suite {
    pub topics: Vec<Topic>,
    pub none: Vec<Unanswerable>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct File {
    topic: Vec<Topic>,
    query: Vec<Unanswerable>,
}

/// Reads all topic files, in the order of their names.
pub fn load() -> Result<Suite, String> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("topics");
    let entries = std::fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.retain(|p| p.extension().is_some_and(|e| e == "toml"));
    paths.sort();
    let mut suite = Suite { topics: vec![], none: vec![] };
    for path in paths {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file: File = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        suite.topics.extend(file.topic);
        suite.none.extend(file.query);
    }
    Ok(suite)
}
