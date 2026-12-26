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

pub const TOPIC_CLASSES: [&str; 7] = ["exact", "phrase", "vague", "typo", "order", "cross", "sibling"];
pub const EXTRA_QUERY_CLASSES: [&str; 4] = ["reword", "bilingual", "rare", "split"];
pub const SCENARIO_CLASSES: [&str; 6] = ["tool_text", "folder_name", "context", "near_dup", "long", "subagent"];
pub const CLASSES: [&str; 18] = [
    "exact",
    "phrase",
    "vague",
    "typo",
    "order",
    "cross",
    "sibling",
    "reword",
    "bilingual",
    "rare",
    "split",
    "tool_text",
    "folder_name",
    "context",
    "near_dup",
    "long",
    "long_work",
    "subagent",
];

impl Queries {
    /// In the order of [`TOPIC_CLASSES`].
    pub fn all(&self) -> [&str; 7] {
        [&self.exact, &self.phrase, &self.vague, &self.typo, &self.order, &self.cross, &self.sibling]
    }
}

/// An extra query class evaluated against an existing topic.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicQuery {
    pub topic: String,
    pub class: String,
    pub query: String,
}

/// A tool call written into a Claude Code or Codex conversation.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub name: String,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
}

/// A competing near-duplicate or same-context conversation written alongside a scenario.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decoy {
    pub title: String,
    pub messages: Vec<String>,
    /// When true, mark the decoy as a fork of the scenario target in Claude/Codex.
    #[serde(default)]
    pub forked: bool,
    /// Optional day offset; defaults to the scenario's own day when set.
    #[serde(default)]
    pub day: Option<i64>,
}

/// A standalone synthetic scenario that needs special corpus structure or filters.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub id: String,
    pub class: String,
    pub split: Split,
    pub title: String,
    pub messages: Vec<String>,
    /// Optional workspace folder name under `/work/` (e.g. `billing-api`).
    #[serde(default)]
    pub folder: Option<String>,
    /// Optional day offset in `0..300` from the fixed corpus start date.
    #[serde(default)]
    pub day: Option<i64>,
    /// Optional tool calls written for this conversation (Claude/Codex).
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    /// Competing decoys (forks, copies, or same-context neighbours).
    #[serde(default)]
    pub decoys: Vec<Decoy>,
    /// Unrelated filler turns inserted before and after `messages` (for `long`).
    #[serde(default)]
    pub pad_before: usize,
    #[serde(default)]
    pub pad_after: usize,
    /// Optional subagent thread attached to this parent conversation.
    #[serde(default)]
    pub subagent: Option<Thread>,
    pub query: String,
    /// Optional folder filter passed in the search request.
    #[serde(default)]
    pub filter_folder: Option<String>,
    /// Optional rough date window passed in the search request (day offsets).
    #[serde(default)]
    pub since_day: Option<i64>,
    #[serde(default)]
    pub until_day: Option<i64>,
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
    pub topic_queries: Vec<TopicQuery>,
    pub scenarios: Vec<Scenario>,
    pub none: Vec<Unanswerable>,
    pub none_mixed: Vec<Unanswerable>,
    pub none_everyday: Vec<Unanswerable>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct File {
    topic: Vec<Topic>,
    topic_query: Vec<TopicQuery>,
    scenario: Vec<Scenario>,
    query: Vec<Unanswerable>,
    mixed_query: Vec<Unanswerable>,
    everyday_query: Vec<Unanswerable>,
}

/// Reads all topic and scenario files, in the order of their names.
pub fn load() -> Result<Suite, String> {
    load_from(&["topics", "scenarios"])
}

/// The extra questions for paired searches do not enter the ordinary corpus.
pub fn load_rules() -> Result<Suite, String> {
    load_from(&["topics", "scenarios", "rules"])
}

fn load_from(dirs: &[&str]) -> Result<Suite, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut suite = Suite {
        topics: vec![],
        topic_queries: vec![],
        scenarios: vec![],
        none: vec![],
        none_mixed: vec![],
        none_everyday: vec![],
    };
    for dir in dirs {
        let folder = root.join(dir);
        if !folder.exists() {
            continue;
        }
        let entries = std::fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.retain(|p| p.extension().is_some_and(|e| e == "toml"));
        paths.sort();
        for path in paths {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let file: File = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            suite.topics.extend(file.topic);
            suite.topic_queries.extend(file.topic_query);
            suite.scenarios.extend(file.scenario);
            suite.none.extend(file.query);
            suite.none_mixed.extend(file.mixed_query);
            suite.none_everyday.extend(file.everyday_query);
        }
    }
    Ok(suite)
}
