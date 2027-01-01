//! Settings, merged from four layers: defaults, the config file, environment
//! variables and flags. Every value remembers which layer it came from.

use crate::context::Env;
use crate::model::Role;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use toml::Value;

pub const EXAMPLE: &str = include_str!("../docs/config.example.toml");

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub name: String,
    pub profile: String,
    pub search: Search,
    pub scoring: Scoring,
    pub loose: Loose,
    pub language: Language,
    pub output: Output,
    pub limits: Limits,
    pub index: Index,
    pub ssh: Ssh,
    pub serve: Serve,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub searches: BTreeMap<String, SavedSearch>,
    pub sources: BTreeMap<String, Source>,
    pub custom: BTreeMap<String, Custom>,
    pub archives: Vec<Archive>,
    pub hosts: Vec<Host>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: String::new(),
            profile: "balanced".into(),
            search: Search::default(),
            scoring: Scoring::default(),
            loose: Loose::default(),
            language: Language::default(),
            output: Output::default(),
            limits: Limits::default(),
            index: Index::default(),
            ssh: Ssh::default(),
            serve: Serve::default(),
            profiles: BTreeMap::new(),
            searches: BTreeMap::new(),
            sources: BTreeMap::new(),
            custom: BTreeMap::new(),
            archives: Vec::new(),
            hosts: Vec::new(),
        }
    }
}

/// Built-in profiles and their one-sentence summaries.
pub const BUILTIN_PROFILES: [(&str, &str); 3] = [
    (
        "fast",
        "Skip typo matching, word forms, cross-message context, and the second search for faster, stricter lookups",
    ),
    ("balanced", "Default settings that balance recall, precision, and speed"),
    ("thorough", "Include subagents and hidden text with relaxed matching and more results"),
];

/// A named preset of settings. Cannot touch `[serve]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Profile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scoring: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loose: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh: Option<toml::Table>,
}

impl Profile {
    fn sections(&self) -> [(&'static str, Option<&toml::Table>); 7] {
        [
            ("search", self.search.as_ref()),
            ("scoring", self.scoring.as_ref()),
            ("loose", self.loose.as_ref()),
            ("language", self.language.as_ref()),
            ("output", self.output.as_ref()),
            ("limits", self.limits.as_ref()),
            ("ssh", self.ssh.as_ref()),
        ]
    }
}

/// Returns the built-in profile definition, if `name` is built-in.
pub fn builtin_profile(name: &str) -> Option<Profile> {
    match name {
        "balanced" => Some(Profile::default()),
        "fast" => {
            let mut search = toml::Table::new();
            search.insert("hits".into(), Value::Integer(2));
            let mut scoring = toml::Table::new();
            scoring.insert("typos".into(), Value::Boolean(false));
            scoring.insert("word_forms".into(), Value::Boolean(false));
            scoring.insert("context_weight".into(), Value::Float(0.0));
            let mut loose = toml::Table::new();
            loose.insert("below".into(), Value::Integer(0));
            Some(Profile { search: Some(search), scoring: Some(scoring), loose: Some(loose), ..Profile::default() })
        }
        "thorough" => {
            let mut search = toml::Table::new();
            search.insert("subagents".into(), Value::Boolean(true));
            search.insert("hidden".into(), Value::Boolean(true));
            search.insert("limit".into(), Value::Integer(20));
            search.insert("hits".into(), Value::Integer(5));
            let mut scoring = toml::Table::new();
            scoring.insert("min_share".into(), Value::Float(0.35));
            scoring.insert("context_weight".into(), Value::Float(0.7));
            scoring.insert("typo_min_length".into(), Value::Integer(4));
            Some(Profile { search: Some(search), scoring: Some(scoring), ..Profile::default() })
        }
        _ => None,
    }
}

pub fn is_builtin_profile(name: &str) -> bool {
    BUILTIN_PROFILES.iter().any(|(n, _)| *n == name)
}

fn suggest_kind(kind: &str, id: &str, choices: &[&str]) -> String {
    let clean_id = crate::text::clean_line(id);
    let max = if clean_id.len() <= 3 { 1 } else { 2 };
    let near = choices.iter().filter_map(|k| crate::text::distance(&clean_id, k, max).map(|d| (d, k)));
    match near.min_by_key(|(d, _)| *d) {
        Some((_, k)) => format!("there is no {kind} \"{clean_id}\". Did you mean \"{k}\"?"),
        None => format!("there is no {kind} \"{clean_id}\". Known: {}", choices.join(", ")),
    }
}

fn suggest(id: &str, choices: &[&str]) -> String {
    suggest_kind("source", id, choices)
}

/// What results call this computer when `name` is empty.
const UNNAMED: &str = "this computer";

impl Settings {
    /// The name of this computer in results. Another one can have the same name, so
    /// [`Self::is_here`] decides where to look.
    pub fn shown_name(&self) -> &str {
        if self.name.is_empty() { UNNAMED } else { &self.name }
    }

    /// Whether this name of a computer means this one. A `[[hosts]]` entry that is called
    /// like a computer without a name is still another computer.
    pub fn is_here(&self, name: &str) -> bool {
        if self.name.is_empty() {
            name == UNNAMED && !self.hosts.iter().any(|h| h.name == name)
        } else {
            name == self.name
        }
    }

    fn sources(&self) -> Vec<&str> {
        crate::sources::ids().into_iter().chain(self.custom.keys().map(String::as_str)).collect()
    }

    pub fn is_source(&self, id: &str) -> bool {
        self.sources().contains(&id)
    }

    /// What to say about a source that is not known here.
    pub fn suggest_source(&self, id: &str) -> String {
        suggest(id, &self.sources())
    }

    /// What to say about a saved search that is not known here.
    pub fn suggest_saved(&self, name: &str) -> String {
        let choices: Vec<&str> = self.searches.keys().map(String::as_str).collect();
        if choices.is_empty() {
            format!("there is no saved search \"{name}\". Add a [searches.{name}] section to the config")
        } else {
            suggest_kind("saved search", name, &choices)
        }
    }
}

/// The index for searches on this computer by its own user. `serve` has another one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Index {
    /// Empty means none.
    pub folder: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Archived {
    #[default]
    Include,
    Exclude,
    Only,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum RoleFilter {
    #[default]
    Any,
    User,
    Assistant,
}

impl RoleFilter {
    pub fn admits(self, role: Role) -> bool {
        match self {
            Self::Any => true,
            Self::User => role == Role::User,
            Self::Assistant => role == Role::Assistant,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Search {
    pub limit: usize,
    pub hits: usize,
    pub days: u32,
    pub since: String,
    pub until: String,
    pub role: RoleFilter,
    pub archived: Archived,
    pub subagents: bool,
    pub hidden: bool,
    pub current: bool,
    pub local: bool,
    pub only_sources: Vec<String>,
    pub folders: Vec<String>,
    pub exclude_folders: Vec<String>,
    pub exclude_conversations: Vec<String>,
    pub timeout_seconds: u64,
    pub threads: usize,
}

impl Search {
    pub fn workers(&self) -> usize {
        let wanted = match self.threads {
            // Half of the processors, so that the computer stays usable.
            0 => std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2)).min(16),
            n => n,
        };
        crate::handles::max_workers(wanted)
    }
}

impl Default for Search {
    fn default() -> Self {
        Self {
            limit: 10,
            hits: 3,
            days: 0,
            since: String::new(),
            until: String::new(),
            role: RoleFilter::Any,
            archived: Archived::Include,
            subagents: false,
            hidden: false,
            current: false,
            local: false,
            only_sources: vec![],
            folders: vec![],
            exclude_folders: vec![],
            exclude_conversations: vec![],
            timeout_seconds: 0,
            threads: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Scoring {
    pub min_share: f64,
    pub context_weight: f64,
    pub phrase_boost: f64,
    pub user_boost: f64,
    pub length_penalty: f64,
    pub length_unit: f64,
    pub whole_word_below: usize,
    pub word_forms: bool,
    pub form_weight: f64,
    pub typos: bool,
    pub typo_min_length: usize,
    pub typo_weight: f64,
    pub fold_accents: bool,
}

impl Default for Scoring {
    fn default() -> Self {
        Self {
            min_share: 0.4,
            context_weight: 0.5,
            phrase_boost: 1.5,
            user_boost: 1.3,
            length_penalty: 0.08,
            length_unit: 500.0,
            whole_word_below: 4,
            word_forms: true,
            form_weight: 0.9,
            typos: true,
            typo_min_length: 5,
            typo_weight: 0.85,
            fold_accents: true,
        }
    }
}

impl Scoring {
    /// The ranges of the config, for values that arrive in a request.
    pub fn is_sane(&self) -> bool {
        let boost = 0.0..=100.0;
        (0.0..=1.0).contains(&self.min_share)
            && (0.0..=1.0).contains(&self.typo_weight)
            && (0.0..=1.0).contains(&self.form_weight)
            && (0.0..=1.0).contains(&self.context_weight)
            && boost.contains(&self.phrase_boost)
            && boost.contains(&self.user_boost)
            && boost.contains(&self.length_penalty)
            && (1.0..=1e9).contains(&self.length_unit)
            && self.typo_min_length >= 4
    }
}

/// Which text of tools the second search looks at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tools {
    None,
    /// The commands, the names of files and what else a tool was called with.
    #[default]
    Calls,
    /// Also what the tools gave back.
    All,
}

/// The second search, when the first one found little. It belongs to the computer that
/// has the conversations, so a request cannot change it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Loose {
    /// It runs when the first search has fewer good results than this. A good one has a score
    /// of 0.6 in a store of 20,000 messages, and the score that is shown can differ from that.
    /// 0 switches it off.
    pub below: usize,
    /// Most weak results in an answer, from all computers together.
    pub limit: usize,
    /// Messages of the first search that stay in memory for it.
    pub keep_mb: u64,
    /// The same for the texts of databases that are in memory as a whole.
    pub keep_database_mb: u64,
    /// Leaves out weak results with a lower score. 0 switches it off.
    pub min_score: f64,
    pub tools: Tools,
    pub subagents: bool,
    pub builtin_synonyms: bool,
    pub synonyms: Vec<String>,
}

impl Default for Loose {
    fn default() -> Self {
        Self {
            below: 3,
            limit: 5,
            keep_mb: 32,
            keep_database_mb: 256,
            min_score: 0.25,
            tools: Tools::Calls,
            subagents: true,
            builtin_synonyms: true,
            synonyms: vec![],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Language {
    pub languages: Vec<String>,
    pub extra_stop_words: Vec<String>,
    pub keep_words: Vec<String>,
}

impl Default for Language {
    fn default() -> Self {
        Self { languages: vec!["auto".into()], extra_stop_words: vec![], keep_words: vec![] }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Text,
    Json,
    Compact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Score,
    #[serde(alias = "newest")]
    #[value(alias = "newest")]
    Date,
    Oldest,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    #[default]
    None,
    Host,
    Source,
    Folder,
}

pub const OUTPUT_COLUMNS: [&str; 9] = ["score", "host", "title", "ref", "folder", "hits", "resume", "read", "coverage"];

pub const OUTPUT_PLACEHOLDERS: [&str; 12] =
    ["score", "host", "ref", "source", "title", "folder", "date", "hits", "link", "resume", "snippet", "weak"];

/// Parses an ISO date/time or plain relative date (`today`, `yesterday`, `7d`,
/// `2w`, `12h`, `3 days ago`, `last week`, `last month`) to UTC milliseconds.
/// When `inclusive_end` is true, a day-precision date advances to the end of
/// that UTC day (for `--until`).
pub fn parse_date(text: &str, inclusive_end: bool) -> Option<i64> {
    parse_date_at(text, inclusive_end, crate::time::now())
}

pub(crate) fn parse_date_at(text: &str, inclusive_end: bool, now: i64) -> Option<i64> {
    let trimmed = text.trim();
    if let Some(ms) = crate::time::parse(trimmed) {
        return Some(ms + if inclusive_end && trimmed.len() == 10 { crate::time::DAY_MS } else { 0 });
    }
    let lower = trimmed.to_ascii_lowercase();
    let today_start = now - now.rem_euclid(crate::time::DAY_MS);
    let day = |days_ago: i64| {
        let base = today_start - days_ago * crate::time::DAY_MS;
        Some(base + if inclusive_end { crate::time::DAY_MS } else { 0 })
    };
    let months = |months_ago: i64| {
        let base = crate::time::subtract_months(today_start, months_ago);
        Some(base + if inclusive_end { crate::time::DAY_MS } else { 0 })
    };
    match lower.as_str() {
        "today" => return day(0),
        "yesterday" => return day(1),
        "last week" => return day(7),
        "last month" => return months(1),
        _ => {}
    }
    // Short forms: 7d, 2w, 12h.
    if let Some(num) = lower.strip_suffix('d')
        && let Ok(n) = num.parse::<i64>()
        && (0..=100_000).contains(&n)
    {
        return day(n);
    }
    if let Some(num) = lower.strip_suffix('w')
        && let Ok(n) = num.parse::<i64>()
        && (0..=100_000).contains(&n)
    {
        return day(n.saturating_mul(7));
    }
    if let Some(num) = lower.strip_suffix('h')
        && let Ok(n) = num.parse::<i64>()
        && (0..=100_000).contains(&n)
    {
        return Some(now - n.saturating_mul(3_600_000));
    }
    // Plain words: "3 days ago", "1 week ago", "2 hours ago", "1 month ago".
    let words: Vec<&str> = lower.split_whitespace().collect();
    if words.len() == 3
        && words[2] == "ago"
        && let Ok(n) = words[0].parse::<i64>()
        && (0..=100_000).contains(&n)
    {
        match words[1] {
            "day" | "days" => return day(n),
            "week" | "weeks" => return day(n.saturating_mul(7)),
            "month" | "months" => return months(n),
            "hour" | "hours" => return Some(now - n.saturating_mul(3_600_000)),
            _ => {}
        }
    }
    None
}

/// Checks that an `output.template` string uses only known placeholders.
pub fn check_output_template(template: &str) -> Result<(), String> {
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('}') else {
            return Err("unclosed '{' in template".into());
        };
        let name = &rest[..close];
        if !OUTPUT_PLACEHOLDERS.contains(&name) {
            return Err(suggest_kind("placeholder", name, &OUTPUT_PLACEHOLDERS));
        }
        rest = &rest[close + 1..];
    }
    Ok(())
}

/// A named reusable search with optional queries, profile, and filters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SavedSearch {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queries: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only_sources: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folders: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_folders: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<RoleFilter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<Archived>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagents: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hosts: Option<Vec<String>>,
}

impl SavedSearch {
    fn overrides(&self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        if let Some(days) = self.days {
            out.push(("search.days".into(), Value::Integer(i64::from(days))));
        }
        if let Some(ref since) = self.since {
            out.push(("search.since".into(), Value::String(since.clone())));
        }
        if let Some(ref until) = self.until {
            out.push(("search.until".into(), Value::String(until.clone())));
        }
        if let Some(ref list) = self.only_sources {
            out.push(("search.only_sources".into(), Value::Array(list.iter().cloned().map(Value::String).collect())));
        }
        if let Some(ref list) = self.folders {
            out.push(("search.folders".into(), Value::Array(list.iter().cloned().map(Value::String).collect())));
        }
        if let Some(ref list) = self.exclude_folders {
            out.push((
                "search.exclude_folders".into(),
                Value::Array(list.iter().cloned().map(Value::String).collect()),
            ));
        }
        if let Some(role) = self.role
            && let Ok(v) = Value::try_from(role)
        {
            out.push(("search.role".into(), v));
        }
        if let Some(archived) = self.archived
            && let Ok(v) = Value::try_from(archived)
        {
            out.push(("search.archived".into(), v));
        }
        if let Some(sub) = self.subagents {
            out.push(("search.subagents".into(), Value::Boolean(sub)));
        }
        if let Some(hid) = self.hidden {
            out.push(("search.hidden".into(), Value::Boolean(hid)));
        }
        if let Some(limit) = self.limit {
            out.push(("search.limit".into(), Value::Integer(limit as i64)));
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Color {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Output {
    pub format: Format,
    pub color: Color,
    pub sort: Sort,
    pub group: Group,
    pub template: String,
    pub columns: Vec<String>,
    pub snippet_chars: usize,
    pub title_chars: usize,
    pub context: usize,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            format: Format::Text,
            color: Color::Auto,
            sort: Sort::Score,
            group: Group::None,
            template: String::new(),
            columns: vec![],
            snippet_chars: 260,
            title_chars: 100,
            context: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    pub line_mb: usize,
    /// What one compressed file may unpack to.
    pub unpacked_mb: u64,
    pub answer_mb: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { line_mb: 64, unpacked_mb: crate::lines::MAX_UNPACKED >> 20, answer_mb: 16 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Ssh {
    pub program: String,
    pub options: Vec<String>,
    pub connect_seconds: u64,
    pub timeout_seconds: u64,
    pub parallel: usize,
}

impl Default for Ssh {
    fn default() -> Self {
        Self { program: "ssh".into(), options: vec![], connect_seconds: 8, timeout_seconds: 60, parallel: 8 }
    }
}

/// What a caller of `threadgrep serve` may see. Only this side sets it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Serve {
    pub only_under: Vec<String>,
    pub sources: Vec<String>,
    pub archive: bool,
    pub hidden: bool,
    /// A file with what no caller may see. Empty means none.
    pub exclude_file: String,
    /// Hide what is not fully known: see docs/security.md.
    pub strict: bool,
    /// Subagents and runs without a person.
    pub subagents: bool,
    /// Also hide a conversation when one of its subagents is hidden for its
    /// folder, its origin or its login.
    pub hide_parents: bool,
    /// With `exclude_file`, `strict`, `logins` or `hide_parents`: tell the caller how much was
    /// searched and left out, although this can show that something is hidden.
    pub totals: bool,
    /// Further folders in which T3 Code makes its worktrees. One that was deleted there
    /// counts as part of its project.
    pub worktrees: Vec<String>,
    /// A folder where facts about unchanged transcripts are kept. Empty means none.
    pub cache: String,
    /// A folder for the index of `serve`. Empty means none.
    pub index: String,
    /// Patterns for the logins that a caller may see. Empty means all.
    pub logins: Vec<String>,
    /// Says which login a conversation belongs to.
    pub login_of: LoginOf,
    /// Variables of the tools, such as `CODEX_HOME`, that count for the caller.
    pub variables: Vec<String>,
    pub max_seconds: u64,
    pub max_results: usize,
    pub request_kb: usize,
}

/// A list of logins: a file, or a command that prints it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, expecting = "expected the path of a file, or a list with a command and its arguments")]
pub enum LoginOf {
    File(String),
    Command(Vec<String>),
}

impl Default for LoginOf {
    fn default() -> Self {
        Self::File(String::new())
    }
}

impl Serve {
    /// Some rule limits what the caller may see.
    pub fn is_restricted(&self) -> bool {
        !self.only_under.is_empty()
            || !self.sources.is_empty()
            || !self.archive
            || !self.hidden
            || !self.exclude_file.is_empty()
            || self.strict
            || self.hide_parents
            || !self.subagents
            || !self.logins.is_empty()
    }
}

impl Default for Serve {
    fn default() -> Self {
        Self {
            only_under: vec![],
            sources: vec![],
            archive: true,
            hidden: true,
            exclude_file: String::new(),
            strict: false,
            subagents: true,
            hide_parents: false,
            totals: false,
            worktrees: vec![],
            cache: String::new(),
            index: String::new(),
            logins: vec![],
            login_of: LoginOf::default(),
            variables: vec![],
            max_seconds: 50,
            max_results: 100,
            request_kb: 64,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Source {
    pub enabled: bool,
    pub default_roots: bool,
    pub roots: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
}

impl Default for Source {
    fn default() -> Self {
        Self {
            enabled: true,
            default_roots: true,
            roots: vec![],
            files: vec![],
            exclude_files: vec![],
            link: None,
            resume: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Jsonl,
    Sqlite,
}

/// A tool that threadgrep has no adapter for, described in the config.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Custom {
    pub kind: Kind,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub roots: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    /// SQLite: one `select` that names its columns id, title, folder, time,
    /// role, text and, if it can, key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Fields::is_empty")]
    pub fields: Fields,
    /// JSONL: read only the lines whose field has one of these values.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub only: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Roles::is_empty")]
    pub roles: Roles,
}

fn yes() -> bool {
    true
}

/// Where each value is in a JSON line, as `outer.inner` or `list[].inner`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Fields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Fields {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The tool's own names for each role. Any other name is hidden text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Roles {
    pub user: Vec<String>,
    pub assistant: Vec<String>,
}

impl Default for Roles {
    fn default() -> Self {
        let list = |names: &[&str]| names.iter().map(|&s| s.to_owned()).collect();
        Self { user: list(&["user", "human"]), assistant: list(&["assistant", "agent", "ai", "model"]) }
    }
}

impl Roles {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Archive {
    pub path: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// The host that has this folder. Empty means this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub name: String,
    /// Tried in this order. Empty means the name itself.
    #[serde(default, skip_serializing_if = "OneOrMany::is_empty")]
    pub ssh: OneOrMany,
    #[serde(default = "command", skip_serializing_if = "is_default_command")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// A file with an exclusion list to send with each request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
}

fn command() -> String {
    "threadgrep".into()
}

fn is_default_command(c: &String) -> bool {
    c == "threadgrep"
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, expecting = "expected a string or a list of strings")]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl Default for OneOrMany {
    fn default() -> Self {
        Self::Many(vec![])
    }
}

impl OneOrMany {
    pub fn list(&self) -> Vec<&str> {
        match self {
            Self::One(s) => vec![s],
            Self::Many(all) => all.iter().map(String::as_str).collect(),
        }
    }

    fn is_empty(&self) -> bool {
        self.list().is_empty()
    }
}

impl Host {
    pub fn aliases(&self) -> Vec<&str> {
        let list = self.ssh.list();
        if list.is_empty() { vec![&self.name] } else { list }
    }
}

/// Where a value came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Default,
    Profile { name: String, line: Option<usize> },
    Saved(String),
    File(usize),
    Env(String),
    Flag(String),
}

impl std::fmt::Display for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Default => write!(f, "default"),
            Self::Profile { name, line: None } => write!(f, "profile \"{name}\" (built-in)"),
            Self::Profile { name, line: Some(line) } => write!(f, "profile \"{name}\", line {line}"),
            Self::Saved(name) => write!(f, "saved search \"{name}\""),
            Self::File(line) => write!(f, "config file, line {line}"),
            Self::Env(name) => write!(f, "environment, {name}"),
            Self::Flag(name) => write!(f, "flag, {name}"),
        }
    }
}

/// Effective destination choice resolved across all layers:
/// defaults -> file -> profile -> saved search -> variables -> flags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Destination {
    /// Local computer plus all enabled remote hosts.
    #[default]
    All,
    /// Only this computer (`search.local = true`).
    LocalOnly,
    /// Only these named hosts (from `saved.hosts` or `--host`).
    Hosts(Vec<String>),
}

/// Complete resolved search plan produced by [`Loaded::plan_search`].
/// One request applies to every searched computer.
#[derive(Clone, Debug)]
pub struct SearchPlan {
    pub global_sort: Sort,
    pub global_limit: usize,
    pub request: crate::protocol::SearchRequest,
    pub local_name: Option<String>,
    pub remotes: Vec<Host>,
}

#[derive(Clone, Debug, Default)]
pub struct Loaded {
    pub settings: Settings,
    pub origins: BTreeMap<String, Origin>,
    pub path: PathBuf,
    pub exists: bool,
    /// Resolved destination choice across all layers.
    pub destination: Destination,
}

/// One value set by a flag: the setting, the value and the flag's name.
pub type Override = (String, Value, String);

pub fn default_path(env: &Env) -> PathBuf {
    env.xdg("XDG_CONFIG_HOME", ".config", "threadgrep/config.toml")
}

/// The settings that a single environment variable can hold, such as
/// `search.limit` in `THREADGREP_SEARCH_LIMIT`.
pub(crate) fn single_settings() -> BTreeMap<String, Value> {
    fn walk(prefix: &str, value: &Value, out: &mut BTreeMap<String, Value>) {
        match value {
            Value::Table(t) => t.iter().for_each(|(k, v)| {
                walk(&if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") }, v, out);
            }),
            v => {
                out.insert(prefix.to_owned(), v.clone());
            }
        }
    }
    let mut out = BTreeMap::new();
    let defaults = Value::try_from(Settings::default()).expect("the default settings are plain data");
    walk("", &defaults, &mut out);
    out.remove("hosts");
    out.remove("archives");
    out
}

pub fn env_name(key: &str) -> String {
    format!("THREADGREP_{}", key.replace('.', "_").to_uppercase())
}

fn known_profiles(user: &BTreeMap<String, Profile>) -> Vec<&str> {
    BUILTIN_PROFILES.iter().map(|(n, _)| *n).chain(user.keys().map(String::as_str)).collect()
}

fn validate_profile_section(profile_name: &str, section: &str, table: &toml::Table) -> Result<(), String> {
    let value = Value::Table(table.clone());
    let err = match section {
        "search" => Search::deserialize(value).err(),
        "scoring" => Scoring::deserialize(value).err(),
        "loose" => Loose::deserialize(value).err(),
        "language" => Language::deserialize(value).err(),
        "output" => Output::deserialize(value).err(),
        "limits" => Limits::deserialize(value).err(),
        "ssh" => Ssh::deserialize(value).err(),
        _ => None,
    };
    match err {
        None => Ok(()),
        Some(e) => Err(with_toml_suggestion(format!("profiles.{profile_name}.{section}: {}", e.message()))),
    }
}

type LayerEntry = (String, Value, Origin);
type ProfileLayer = (String, Vec<LayerEntry>);

/// Resolves a profile (built-in or user-defined) and its `extends` chain into
/// ordered per-profile layers (root ancestor first, child last), so each profile
/// in the chain acts as its own precedence layer (including unified `days`/`since`).
fn resolve_profile_layers(
    name: &str,
    user: &BTreeMap<String, Profile>,
    file_lines: &BTreeMap<String, usize>,
) -> Result<Vec<ProfileLayer>, String> {
    let mut chain = Vec::new();
    let mut current = name.to_owned();
    let mut visited = Vec::new();
    loop {
        if visited.contains(&current) {
            visited.push(current);
            return Err(format!("profile cycle: {}", visited.join(" -> ")));
        }
        visited.push(current.clone());
        let (profile, is_builtin) = if let Some(p) = builtin_profile(&current) {
            (p, true)
        } else if let Some(p) = user.get(&current) {
            (p.clone(), false)
        } else {
            let choices = known_profiles(user);
            return Err(suggest_kind("profile", &current, &choices));
        };
        let next = profile.extends.clone();
        chain.push((current, profile, is_builtin));
        match next {
            Some(base) => {
                if base.is_empty() {
                    return Err(format!("profiles.{}.extends: is empty", chain.last().unwrap().0));
                }
                current = base;
            }
            None => break,
        }
    }
    // Apply from base to child so child keys win over parent keys.
    chain.reverse();
    let mut layers = Vec::with_capacity(chain.len());
    for (pname, profile, is_builtin) in chain {
        let mut entries = Vec::new();
        for (sec_name, maybe_table) in profile.sections() {
            let Some(sec_table) = maybe_table else { continue };
            for (k, v) in sec_table {
                let dotted = format!("{sec_name}.{k}");
                let line =
                    if is_builtin { None } else { file_lines.get(&format!("profiles.{pname}.{dotted}")).copied() };
                entries.push((dotted, v.clone(), Origin::Profile { name: pname.clone(), line }));
            }
        }
        layers.push((pname, entries));
    }
    Ok(layers)
}

fn validate_all_profiles(
    user: &BTreeMap<String, Profile>,
    file_lines: &BTreeMap<String, usize>,
    path: &std::path::Path,
    base_name: &str,
    base_custom: &BTreeMap<String, Custom>,
    base_hosts: &[Host],
) -> Result<(), String> {
    let prefix = |key: &str| match file_lines.get(key) {
        Some(line) => format!("{}, line {line}: {key}", path.display()),
        None => key.to_owned(),
    };
    let choices = known_profiles(user);
    let is_alone = !base_hosts.iter().any(|h| h.enabled && h.name != base_name);
    for (name, profile) in user {
        if is_builtin_profile(name) {
            return Err(format!(
                "{}: \"{name}\" is a built-in profile. Choose another name and use `extends = \"{name}\"`",
                prefix(&format!("profiles.{name}"))
            ));
        }
        if name.is_empty()
            || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        {
            return Err(format!(
                "{}: use only a-z, 0-9, - and _ in a profile name",
                prefix(&format!("profiles.{name}"))
            ));
        }
        let mut prof_table = toml::Table::new();
        let mut prof_origins = BTreeMap::new();
        let mut has_sections = false;
        for (sec_name, maybe_table) in profile.sections() {
            if let Some(sec_table) = maybe_table {
                has_sections = true;
                validate_profile_section(name, sec_name, sec_table)?;
                if sec_name == "search" {
                    let has_days = sec_table.get("days").and_then(Value::as_integer).is_some_and(|n| n > 0);
                    let has_since = sec_table.get("since").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
                    if has_days && has_since {
                        return Err(format!(
                            "{}: set either `days` or `since`, not both",
                            prefix(&format!("profiles.{name}.search"))
                        ));
                    }
                }
                for (k, v) in sec_table {
                    let dotted = format!("{sec_name}.{k}");
                    let line = file_lines.get(&format!("profiles.{name}.{dotted}")).copied();
                    put(&mut prof_table, &dotted, v.clone())?;
                    if let Some(l) = line {
                        prof_origins.insert(dotted, Origin::File(l));
                    }
                }
            }
        }
        if has_sections {
            let mut settings: Settings =
                Value::Table(prof_table).try_into().map_err(|e: toml::de::Error| e.message().to_owned())?;
            if !settings.search.only_sources.is_empty() {
                settings.custom = base_custom.clone();
            }
            let tmp =
                Loaded { settings, origins: prof_origins, path: path.to_owned(), exists: true, ..Loaded::default() };
            let probs = tmp.problems_inner(false, is_alone);
            if !probs.is_empty() {
                return Err(probs.join("\n"));
            }
        }
    }
    // Memoized O(N) inheritance and cycle check across all profiles.
    let mut state: std::collections::HashMap<&str, u8> = std::collections::HashMap::with_capacity(user.len());
    for start in user.keys() {
        if state.get(start.as_str()) == Some(&2) {
            continue;
        }
        let mut stack: Vec<&str> = Vec::new();
        let mut cur: &str = start.as_str();
        loop {
            if is_builtin_profile(cur) || state.get(cur) == Some(&2) {
                break;
            }
            if state.get(cur) == Some(&1) {
                let mut cycle: Vec<&str> = stack.iter().copied().skip_while(|&n| n != cur).collect();
                cycle.push(cur);
                return Err(format!("{}: profile cycle: {}", prefix(&format!("profiles.{start}")), cycle.join(" -> ")));
            }
            let Some(prof) = user.get(cur) else {
                let prev = stack.last().copied().unwrap_or(start.as_str());
                return Err(format!(
                    "{}: {}",
                    prefix(&format!("profiles.{prev}.extends")),
                    suggest_kind("profile", cur, &choices)
                ));
            };
            state.insert(cur, 1);
            stack.push(cur);
            match prof.extends.as_deref() {
                Some("") => {
                    return Err(format!("{}: is empty", prefix(&format!("profiles.{cur}.extends"))));
                }
                Some(next) => cur = next,
                None => break,
            }
        }
        for node in stack {
            state.insert(node, 2);
        }
    }
    Ok(())
}

/// One-sentence description for every flat setting in `single_settings()`.
pub const SETTING_DOCS: &[(&str, &str)] = &[
    ("name", "Name of this computer in results and when skipping its own [[hosts]] entry."),
    ("profile", "Default search profile (fast, balanced, thorough, or a custom profile name)."),
    ("index.folder", "Folder for the index of your own searches; empty disables."),
    ("language.extra_stop_words", "Additional common words to ignore in search queries."),
    ("language.keep_words", "Words to keep in queries even if they are in a stop-word list."),
    ("language.languages", "Stop-word languages to apply (auto, en, es, fr, de, pt, it; empty disables)."),
    ("limits.answer_mb", "Maximum response size in megabytes accepted from a remote host."),
    ("limits.line_mb", "Maximum line length in megabytes before skipping a line with a warning."),
    ("limits.unpacked_mb", "Maximum uncompressed size in megabytes read from a compressed file."),
    ("loose.below", "Look again, less strictly, when the search has fewer good results than this; 0 disables."),
    ("loose.builtin_synonyms", "Use the built-in list of words for the same thing in English and Spanish."),
    ("loose.keep_database_mb", "Megabytes of T3 Code text kept in memory for the second search; 0 disables."),
    ("loose.keep_mb", "Megabytes of text kept in memory for the second search."),
    ("loose.limit", "Maximum number of weak matches in an answer."),
    ("loose.min_score", "Leave out weak matches with a lower score."),
    ("loose.subagents", "Let the second search also look at what subagents said."),
    ("loose.synonyms", "Your own words for the same thing, one group in each text."),
    ("loose.tools", "What the second search looks at in tools: none, calls, or all."),
    ("output.color", "When to colour terminal output (auto, always, or never)."),
    ("output.columns", "Parts to print in text search results (empty prints all)."),
    ("output.context", "Number of messages printed before and after a hit by `threadgrep show`."),
    ("output.format", "Output format: text, json, or compact (compact applies to search and recent)."),
    ("output.group", "Group text search results under headings (none, host, source, or folder)."),
    ("output.snippet_chars", "Maximum characters shown in each matching message excerpt."),
    ("output.sort", "Order matching conversations by score, date (newest first), or oldest."),
    ("output.template", "Custom one-line template per conversation in text output; empty uses default layout."),
    ("output.title_chars", "Maximum characters shown in each conversation title."),
    ("scoring.context_weight", "Weight for extra query terms found in other messages of the same conversation."),
    ("scoring.fold_accents", "Match accented and unaccented letters interchangeably."),
    ("scoring.form_weight", "Weight multiplier when a query word matches only via another word form."),
    ("scoring.length_penalty", "Strength of the penalty applied to longer messages."),
    ("scoring.length_unit", "Reference message length in characters for the length penalty curve."),
    ("scoring.min_share", "Minimum weighted share of query terms required for a message to match."),
    ("scoring.phrase_boost", "Score multiplier when the exact query wording appears as a phrase."),
    ("scoring.typo_min_length", "Minimum word length eligible for one-edit typo matching."),
    ("scoring.typo_weight", "Weight multiplier when a query word matches via a one-edit typo."),
    ("scoring.typos", "Accept one-edit misspellings when a query word appears nowhere verbatim."),
    ("scoring.user_boost", "Score multiplier for messages written by the user."),
    ("scoring.whole_word_below", "Words shorter than this length must match whole words only."),
    ("scoring.word_forms", "Match common English inflection endings (-s, -es, -ed, -ing, -ies)."),
    ("search.archived", "How to handle archived conversations (include, exclude, or only)."),
    ("search.current", "Also search the conversation that threadgrep was started from."),
    ("search.days", "Only include messages from the last N days; 0 means all time."),
    ("search.exclude_conversations", "Conversation references (source:id) to omit from search results."),
    ("search.exclude_folders", "Folders or folder names to exclude from search results."),
    ("search.folders", "Only search conversations that ran in these folders or folder names."),
    ("search.hidden", "Also search injected instructions, thinking blocks, and tool text."),
    ("search.hits", "Maximum matching messages to print per conversation."),
    ("search.limit", "Maximum number of conversations to print."),
    ("search.local", "Search only this computer and skip configured remote hosts."),
    ("search.only_sources", "Search only these source ids; empty searches all enabled sources."),
    ("search.role", "Only match messages from this speaker (any, user, or assistant)."),
    ("search.since", "Only include messages from this UTC date or time onward; empty means no bound."),
    ("search.subagents", "Also search subagents and headless runs."),
    ("search.threads", "Number of worker threads for reading files; 0 uses half of the processors."),
    ("search.timeout_seconds", "Stop searching this computer after N seconds; 0 means no limit."),
    ("search.until", "Only include messages up to this UTC date or time; empty means no bound."),
    ("serve.archive", "Allow remote callers to search archived conversations and archive folders."),
    ("serve.cache", "Folder where `serve` caches facts about unchanged transcripts; empty disables."),
    ("serve.exclude_file", "Path to an exclusion rules file enforced on every `serve` request."),
    ("serve.hidden", "Allow remote callers to see injected instructions, thinking, and tool text."),
    ("serve.hide_parents", "Hide a parent conversation when a subagent is hidden by folder, origin, or login."),
    ("serve.index", "Folder for the index of `serve`; empty disables."),
    ("serve.login_of", "File or command mapping conversations or roots to login names."),
    ("serve.logins", "Only allow remote callers to see conversations belonging to these logins."),
    ("serve.max_results", "Maximum conversations `serve` returns in one response."),
    ("serve.max_seconds", "Maximum seconds `serve` spends on one request."),
    ("serve.only_under", "Only allow remote callers to see conversations under these folders."),
    ("serve.request_kb", "Maximum request size in kilobytes accepted by `serve`."),
    ("serve.sources", "Only allow remote callers to search these sources; empty allows all."),
    ("serve.strict", "Hide any conversation whose folder, origin, or records cannot be fully verified."),
    ("serve.subagents", "Allow remote callers to see subagents and headless runs."),
    ("serve.totals", "Tell remote callers searched and excluded counts even when guarded."),
    ("serve.variables", "Tool environment variables (such as CODEX_HOME) allowed to count in `serve`."),
    ("serve.worktrees", "Extra folders where deleted T3 Code worktrees can still map to their project."),
    ("ssh.connect_seconds", "Seconds to wait for an SSH connection to a remote host."),
    ("ssh.options", "Extra command-line options passed to every SSH invocation."),
    ("ssh.parallel", "Maximum number of remote hosts queried at the same time."),
    ("ssh.program", "SSH executable name or path used for remote hosts."),
    ("ssh.timeout_seconds", "Seconds to wait for a complete response from a remote host."),
];

/// Lists all settings (optionally filtered by substring) and built-in profiles.
pub fn list_settings(filter: Option<&str>, as_json: bool) -> String {
    let singles = single_settings();
    let needle = filter.map(str::to_lowercase);
    let docs: BTreeMap<&str, &str> = SETTING_DOCS.iter().copied().collect();
    let rows: Vec<_> = singles
        .iter()
        .filter_map(|(key, default)| {
            let desc = docs.get(key.as_str()).copied().unwrap_or("");
            if let Some(ref f) = needle
                && !key.to_lowercase().contains(f)
                && !desc.to_lowercase().contains(f)
            {
                return None;
            }
            let env = if key.starts_with("serve.") { None } else { Some(env_name(key)) };
            Some((key.clone(), default.to_string(), env, desc.to_owned()))
        })
        .collect();
    if as_json {
        #[derive(Serialize)]
        struct Entry {
            key: String,
            default: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            env: Option<String>,
            description: String,
        }
        #[derive(Serialize)]
        struct ProfileEntry {
            name: &'static str,
            description: &'static str,
        }
        #[derive(Serialize)]
        struct Out {
            settings: Vec<Entry>,
            profiles: Vec<ProfileEntry>,
        }
        let out = Out {
            settings: rows
                .into_iter()
                .map(|(key, default, env, description)| Entry { key, default, env, description })
                .collect(),
            profiles: BUILTIN_PROFILES.iter().map(|(name, description)| ProfileEntry { name, description }).collect(),
        };
        return crate::output::json(&out);
    }
    let mut out = String::new();
    for (key, default, env, desc) in &rows {
        let env_part = env.as_deref().map(|e| format!("  [{e}]")).unwrap_or_default();
        out.push_str(&format!("{key} = {default}{env_part}\n    {desc}\n"));
    }
    if rows.is_empty() {
        out.push_str("No matching settings.\n");
    }
    if needle.is_none() {
        out.push_str("\nBuilt-in profiles:\n");
        for (name, desc) in BUILTIN_PROFILES {
            out.push_str(&format!("  {name:10} {desc}\n"));
        }
    }
    out
}

/// Appends a "Did you mean ..." hint when a TOML deserialization error names an
/// unknown field alongside its expected list.
fn with_toml_suggestion(err: String) -> String {
    let Some((_, after_unk)) = err.split_once("unknown field `") else {
        return err;
    };
    let Some((bad, rest)) = after_unk.split_once('`') else {
        return err;
    };
    let Some((_, after_exp)) = rest.split_once("expected one of ") else {
        return err;
    };
    let mut choices = Vec::new();
    let mut cur = after_exp;
    while let Some((_, after_tick)) = cur.split_once('`') {
        if let Some((name, tail)) = after_tick.split_once('`') {
            choices.push(name);
            cur = tail;
        } else {
            break;
        }
    }
    let max = if bad.len() <= 3 { 1 } else { 3 };
    if let Some((_, best)) =
        choices.iter().filter_map(|c| crate::text::distance(bad, c, max).map(|d| (d, *c))).min_by_key(|(d, _)| *d)
    {
        format!("{err}\nDid you mean \"{best}\"?")
    } else {
        err
    }
}

fn nearest<'a>(needle: &str, choices: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let max = if needle.len() <= 3 { 1 } else { 3 };
    choices
        .into_iter()
        .filter_map(|c| crate::text::distance(needle, c, max).map(|d| (d, c)))
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

/// Reads the text of a flag or a variable as the type that the setting has.
fn typed(key: &str, sample: Option<&Value>, text: &str) -> Value {
    let parsed = || toml::from_str::<toml::Table>(&format!("v = {text}")).ok().and_then(|mut t| t.remove("v"));
    match sample {
        // A path, or a command as a list.
        Some(Value::String(_)) if key == "serve.login_of" => {
            parsed().filter(Value::is_array).unwrap_or_else(|| Value::String(text.to_owned()))
        }
        Some(Value::String(_)) => Value::String(text.to_owned()),
        Some(Value::Array(_)) => match parsed() {
            Some(list @ Value::Array(_)) => list,
            _ => Value::Array(
                text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| Value::String(s.into())).collect(),
            ),
        },
        Some(Value::Float(_)) => match parsed() {
            Some(Value::Integer(i)) => Value::Float(i as f64),
            other => other.unwrap_or_else(|| Value::String(text.to_owned())),
        },
        _ => parsed().unwrap_or_else(|| Value::String(text.to_owned())),
    }
}

/// Reads `--set key=value`.
pub fn parse_set(text: &str) -> Result<Override, String> {
    let (key, value) = text.split_once('=').ok_or_else(|| format!("--set {text}: write it as key=value"))?;
    let key = key.trim();
    let singles = single_settings();
    Ok((key.to_owned(), typed(key, singles.get(key), value.trim()), format!("--set {key}")))
}

/// Applies one complete precedence layer to `table`, `origins`, and `destination`.
///
/// Rules enforced uniformly for every layer (file, each profile in an `extends`
/// chain, saved search, environment variables, flags):
/// - `search.days` and `search.since` are a single lower-bound setting: both
///   active in the same layer is an error; either one active clears the other;
///   an explicit `days = 0` or `since = ""` clears any earlier layer's lower bound.
/// - `search.local` and `explicit_dest` (e.g. `saved.hosts` or `--host`) are a
///   single destination choice: the later layer wins.
fn apply_layer(
    table: &mut toml::Table,
    mut origins: Option<&mut BTreeMap<String, Origin>>,
    destination: &mut Destination,
    entries: &[(String, Value, Origin)],
    explicit_dest: Option<&Destination>,
    layer_label: &str,
) -> Result<(), String> {
    let mut last_days: Option<(i64, Origin)> = None;
    let mut last_since: Option<(String, Origin)> = None;
    let mut raw_days: Option<(Value, Origin)> = None;
    let mut raw_since: Option<(Value, Origin)> = None;

    for (key, value, origin) in entries {
        if key == "search.days" {
            if let Some(n) = value.as_integer() {
                last_days = Some((n, origin.clone()));
            } else {
                raw_days = Some((value.clone(), origin.clone()));
            }
            continue;
        }
        if key == "search.since" {
            if let Some(s) = value.as_str() {
                last_since = Some((s.to_owned(), origin.clone()));
            } else {
                raw_since = Some((value.clone(), origin.clone()));
            }
            continue;
        }
        if key == "search.local"
            && let Some(local) = value.as_bool()
        {
            *destination = if local { Destination::LocalOnly } else { Destination::All };
        }
        put(table, key, value.clone())?;
        if let Some(orig) = &mut origins {
            orig.insert(key.clone(), origin.clone());
        }
    }

    // Preserve any wrong-typed `search.days` or `search.since` so `check_one` / serde reports the type error.
    if let Some((val, origin)) = raw_days {
        put(table, "search.days", val)?;
        if let Some(orig) = &mut origins {
            orig.insert("search.days".into(), origin);
        }
    }
    if let Some((val, origin)) = raw_since {
        put(table, "search.since", val)?;
        if let Some(orig) = &mut origins {
            orig.insert("search.since".into(), origin);
        }
    }

    let active_days = last_days.as_ref().filter(|(n, _)| *n > 0);
    let active_since = last_since.as_ref().filter(|(s, _)| !s.is_empty());
    if active_days.is_some() && active_since.is_some() {
        return Err(format!("{layer_label}: set either `days` or `since`, not both"));
    }
    if let Some((n, origin)) = active_days {
        put(table, "search.days", Value::Integer(*n))?;
        put(table, "search.since", Value::String(String::new()))?;
        if let Some(orig) = &mut origins {
            orig.insert("search.days".into(), origin.clone());
            orig.insert("search.since".into(), origin.clone());
        }
    } else if let Some((s, origin)) = active_since {
        put(table, "search.since", Value::String(s.clone()))?;
        put(table, "search.days", Value::Integer(0))?;
        if let Some(orig) = &mut origins {
            orig.insert("search.since".into(), origin.clone());
            orig.insert("search.days".into(), origin.clone());
        }
    } else if let Some((_, origin)) = last_days.or_else(|| last_since.map(|(_, o)| (0, o))) {
        // Explicit `days = 0` or `since = ""` clears any lower bound from earlier layers.
        put(table, "search.days", Value::Integer(0))?;
        put(table, "search.since", Value::String(String::new()))?;
        if let Some(orig) = &mut origins {
            orig.insert("search.days".into(), origin.clone());
            orig.insert("search.since".into(), origin);
        }
    }

    if let Some(dest) = explicit_dest {
        *destination = dest.clone();
    }
    Ok(())
}

fn put(table: &mut toml::Table, key: &str, value: Value) -> Result<(), String> {
    let mut parts: Vec<&str> = key.split('.').collect();
    let last = parts.pop().unwrap_or_default();
    let mut at = table;
    for part in parts {
        at = at
            .entry(part)
            .or_insert_with(|| Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| format!("{key}: {part} is not a section"))?;
    }
    at.insert(last.to_owned(), value);
    Ok(())
}

/// The line of every key in the file, by its dotted path.
fn lines_of(text: &str) -> BTreeMap<String, usize> {
    use toml::de::{DeTable, DeValue};
    let newlines: Vec<usize> = memchr::memchr_iter(b'\n', text.as_bytes()).collect();
    let line_of = |at: usize| newlines.partition_point(|&pos| pos < at) + 1;
    fn table(prefix: &str, t: &DeTable, line_of: &impl Fn(usize) -> usize, out: &mut BTreeMap<String, usize>) {
        for (k, v) in t {
            let key = if prefix.is_empty() { k.get_ref().to_string() } else { format!("{prefix}.{}", k.get_ref()) };
            out.insert(key.clone(), line_of(k.span().start));
            value(&key, v.get_ref(), line_of, out);
        }
    }
    fn value(key: &str, v: &DeValue, line_of: &impl Fn(usize) -> usize, out: &mut BTreeMap<String, usize>) {
        match v {
            DeValue::Table(t) => table(key, t, line_of, out),
            DeValue::Array(all) => {
                for (i, v) in all.iter().enumerate() {
                    out.insert(format!("{key}[{i}]"), line_of(v.span().start));
                    value(&format!("{key}[{i}]"), v.get_ref(), line_of, out);
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeMap::new();
    if let Ok(t) = DeTable::parse(text) {
        table("", t.get_ref(), &line_of, &mut out);
    }
    out
}

/// Loads and merges all layers. `use_env` is false when the environment should
/// be ignored. For `threadgrep serve`, use [`load_for_serve`], which also ignores
/// profiles.
pub fn load(env: &Env, path: Option<&str>, flags: &[Override], use_env: bool) -> Result<Loaded, String> {
    load_inner(env, path, None, &[], flags, use_env, true)
}

/// Loads and merges all layers including a named saved search and explicit `--host`
/// flags in one pass: defaults -> file -> profile -> saved search -> variables -> flags.
pub fn load_with_saved(
    env: &Env,
    path: Option<&str>,
    saved: Option<&str>,
    explicit_hosts: &[String],
    flags: &[Override],
    use_env: bool,
) -> Result<Loaded, String> {
    load_inner(env, path, saved, explicit_hosts, flags, use_env, true)
}

/// Loads config for `threadgrep serve`: ignores environment variables and never
/// applies any profile, while still validating the entire file (including
/// `[profiles.*]`).
pub fn load_for_serve(env: &Env, path: Option<&str>, flags: &[Override]) -> Result<Loaded, String> {
    load_inner(env, path, None, &[], flags, false, false)
}

fn load_inner(
    env: &Env,
    path: Option<&str>,
    saved: Option<&str>,
    explicit_hosts: &[String],
    flags: &[Override],
    use_env: bool,
    apply_profile: bool,
) -> Result<Loaded, String> {
    let chosen = path.or_else(|| env.var("THREADGREP_CONFIG").filter(|_| use_env));
    let file = chosen.map_or_else(|| default_path(env), |p| env.expand(p));
    let text = match crate::lines::small_file(&file) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && chosen.is_none() => None,
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    merge_inner(env, file, text.as_deref(), saved, explicit_hosts, flags, use_env, apply_profile)
}

pub fn merge(
    env: &Env,
    path: PathBuf,
    text: Option<&str>,
    flags: &[Override],
    use_env: bool,
) -> Result<Loaded, String> {
    merge_inner(env, path, text, None, &[], flags, use_env, true)
}

#[allow(clippy::too_many_arguments)]
fn merge_inner(
    env: &Env,
    path: PathBuf,
    text: Option<&str>,
    saved_name: Option<&str>,
    explicit_hosts: &[String],
    flags: &[Override],
    use_env: bool,
    apply_profile: bool,
) -> Result<Loaded, String> {
    let mut origins = BTreeMap::new();
    let mut table = toml::Table::new();
    let mut file_lines = BTreeMap::new();
    let mut user_profiles = BTreeMap::new();
    let mut user_searches = BTreeMap::new();
    let mut file_profile: Option<String> = None;
    let mut destination = Destination::All;

    if let Some(text) = text {
        // Read the file on its own first: this error can name a line.
        let parsed: Settings = toml::from_str(text)
            .map_err(|e| with_toml_suggestion(format!("{}: {}", path.display(), e.to_string().trim_end())))?;
        file_lines = lines_of(text);
        if parsed.search.days > 0 && !parsed.search.since.is_empty() {
            let line = file_lines.get("search.since").or_else(|| file_lines.get("search.days")).copied().unwrap_or(1);
            return Err(format!("{}, line {line}: search: set either `days` or `since`, not both", path.display()));
        }
        validate_all_profiles(&parsed.profiles, &file_lines, &path, &parsed.name, &parsed.custom, &parsed.hosts)?;
        user_profiles = parsed.profiles;
        user_searches = parsed.searches;
        table = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
        if table.contains_key("profile") {
            file_profile = Some(parsed.profile);
        }
        if parsed.search.local {
            destination = Destination::LocalOnly;
        }
        for (k, line) in &file_lines {
            origins.insert(k.clone(), Origin::File(*line));
        }
    }

    let saved_search = match saved_name {
        Some(name) => match user_searches.get(name) {
            Some(s) => Some((name.to_owned(), s.clone())),
            None => {
                let choices: Vec<&str> = user_searches.keys().map(String::as_str).collect();
                let msg = if choices.is_empty() {
                    format!(
                        "--saved: there is no saved search \"{name}\". Add a [searches.{name}] section to the config"
                    )
                } else {
                    format!("--saved: {}", suggest_kind("saved search", name, &choices))
                };
                return Err(msg);
            }
        },
        None => None,
    };

    let singles = single_settings();

    // Determine active profile: file -> saved search -> env -> flag.
    let mut chosen_profile = file_profile.unwrap_or_else(|| "balanced".into());
    let mut profile_origin_override: Option<Origin> = None;

    if let Some((ref sname, ref saved)) = saved_search
        && let Some(ref sp) = saved.profile
    {
        chosen_profile = sp.clone();
        profile_origin_override = Some(Origin::Saved(sname.clone()));
    }
    if use_env && let Some(p) = env.vars.get("THREADGREP_PROFILE") {
        chosen_profile = p.clone();
        profile_origin_override = Some(Origin::Env("THREADGREP_PROFILE".into()));
    }
    for (key, value, flag) in flags {
        if key == "profile" {
            let name = value.as_str().ok_or_else(|| format!("{flag}: profile must be a string"))?;
            chosen_profile = name.to_owned();
            profile_origin_override = Some(Origin::Flag(flag.clone()));
        }
    }

    // Order: defaults -> file -> profile (ancestor -> child) -> saved search -> variables -> flags.
    if apply_profile {
        if chosen_profile.is_empty() {
            return Err("profile: name is empty".into());
        }
        let layers = resolve_profile_layers(&chosen_profile, &user_profiles, &file_lines).map_err(|e| {
            match &profile_origin_override {
                Some(o) => format!("{o}: {e}"),
                None => match file_lines.get("profile") {
                    Some(line) => format!("{}, line {line}: profile: {e}", path.display()),
                    None => format!("profile: {e}"),
                },
            }
        })?;
        for (pname, entries) in layers {
            apply_layer(
                &mut table,
                Some(&mut origins),
                &mut destination,
                &entries,
                None,
                &format!("profiles.{pname}"),
            )?;
        }
        if let Some(origin) = profile_origin_override {
            put(&mut table, "profile", Value::String(chosen_profile.clone()))?;
            origins.insert("profile".into(), origin);
        }
    }

    if let Some((sname, saved)) = saved_search {
        let dest = saved
            .hosts
            .as_ref()
            .map(|hosts| if hosts.is_empty() { Destination::All } else { Destination::Hosts(hosts.clone()) });
        let entries: Vec<(String, Value, Origin)> =
            saved.overrides().into_iter().map(|(k, v)| (k, v, Origin::Saved(sname.clone()))).collect();
        apply_layer(
            &mut table,
            Some(&mut origins),
            &mut destination,
            &entries,
            dest.as_ref(),
            &format!("searches.{sname}"),
        )?;
    }

    if use_env {
        let mut env_entries = Vec::new();
        for (key, sample) in &singles {
            if key == "profile" {
                continue;
            }
            let name = env_name(key);
            if let Some(text) = env.vars.get(&name) {
                let val = typed(key, Some(sample), text);
                env_entries.push((key.clone(), val, Origin::Env(name)));
            }
        }
        let known = |name: &str| {
            name == "THREADGREP_CONFIG" || name == "THREADGREP_PROFILE" || singles.keys().any(|k| env_name(k) == name)
        };
        if let Some(name) = env.vars.keys().find(|n| n.starts_with("THREADGREP_") && !known(n)) {
            let candidates: Vec<String> = ["THREADGREP_CONFIG".to_owned(), "THREADGREP_PROFILE".to_owned()]
                .into_iter()
                .chain(singles.keys().map(|k| env_name(k)))
                .collect();
            let hint = nearest(name, candidates.iter().map(String::as_str))
                .map(|best| format!(" Did you mean \"{best}\"?"))
                .unwrap_or_default();
            return Err(format!(
                "{name}: unknown setting.{hint} Unset this variable or find the setting in `threadgrep config example`"
            ));
        }
        // Validate each env variable's type before merging so errors name the variable.
        for (key, val, origin) in &env_entries {
            let mut probe = table.clone();
            put(&mut probe, key, val.clone())?;
            if let Origin::Env(name) = origin {
                check_one(key, &probe).map_err(|e| format!("{name}: {e}"))?;
            }
        }
        apply_layer(
            &mut table,
            Some(&mut origins),
            &mut destination,
            &env_entries,
            None,
            "THREADGREP_SEARCH_DAYS and THREADGREP_SEARCH_SINCE",
        )?;
    }

    let mut flag_entries = Vec::new();
    for (key, value, flag) in flags {
        if key == "profile" {
            continue;
        }
        let mut probe = table.clone();
        put(&mut probe, key, value.clone())?;
        check_one(key, &probe).map_err(|e| {
            let hint = if !singles.contains_key(key) {
                nearest(key, singles.keys().map(String::as_str))
                    .map(|best| format!(" Did you mean \"{best}\"?"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            format!("{flag}: {e}{hint}")
        })?;
        flag_entries.push((key.clone(), value.clone(), Origin::Flag(flag.clone())));
    }
    let flag_dest = (!explicit_hosts.is_empty()).then(|| Destination::Hosts(explicit_hosts.to_vec()));
    apply_layer(&mut table, Some(&mut origins), &mut destination, &flag_entries, flag_dest.as_ref(), "flags")?;

    let settings: Settings = Value::Table(table).try_into().map_err(|e: toml::de::Error| e.message().to_owned())?;

    let loaded = Loaded { settings, origins, path, exists: text.is_some(), destination };
    let problems = loaded.problems();
    if problems.is_empty() { Ok(loaded) } else { Err(problems.join("\n")) }
}

/// Everything merged so far was valid, so a new error belongs to `key`.
fn check_one(key: &str, table: &toml::Table) -> Result<(), String> {
    match Settings::deserialize(Value::Table(table.clone())) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{key}: {}", e.message())),
    }
}

impl Loaded {
    pub fn origin(&self, key: &str) -> Origin {
        self.origins.get(key).cloned().unwrap_or(Origin::Default)
    }

    /// Resolves the complete execution plan for a search: destinations, one
    /// [`SearchRequest`] for every computer, and global result ordering.
    pub fn plan_search(&self, queries: &[String], env: &Env) -> Result<SearchPlan, String> {
        let (here, remotes): (bool, Vec<Host>) = match &self.destination {
            Destination::LocalOnly => (true, vec![]),
            Destination::All => {
                let others = self.settings.hosts.iter().filter(|h| h.enabled && !self.settings.is_here(&h.name));
                (true, others.cloned().collect())
            }
            Destination::Hosts(names) => {
                let mut hosts = Vec::new();
                let mut here = false;
                for name in names {
                    if self.settings.is_here(name) {
                        here = true;
                    } else {
                        let host = self.settings.hosts.iter().find(|h| h.name == *name);
                        hosts.push(
                            host.ok_or_else(|| {
                                let known: Vec<_> = self.settings.hosts.iter().map(|h| h.name.as_str()).collect();
                                if known.is_empty() {
                                    format!(
                                        "--host {name}: add a [[hosts]] entry to the config. See `threadgrep config example`"
                                    )
                                } else {
                                    format!("--host {name}: not in the config. Known: {}", known.join(", "))
                                }
                            })?
                            .clone(),
                        );
                    }
                }
                (here, hosts)
            }
        };
        let global_sort = self.settings.output.sort;
        let global_limit = self.settings.search.limit;
        let request = build_target_request(queries, &self.settings, global_sort, env);
        Ok(SearchPlan {
            global_sort,
            global_limit,
            request,
            local_name: here.then(|| self.settings.shown_name().to_owned()),
            remotes,
        })
    }

    /// Values that have the right type and still make no sense.
    fn problems(&self) -> Vec<String> {
        let is_alone = !self.settings.hosts.iter().any(|h| h.enabled && h.name != self.settings.name);
        self.problems_inner(true, is_alone)
    }

    fn problems_inner(&self, check_top_level: bool, is_alone: bool) -> Vec<String> {
        let s = &self.settings;
        let mut out = Vec::new();
        let mut bad = |key: &str, why: String| {
            let mut at = key;
            // A missing key is reported at the line of the section around it.
            let origin = loop {
                if let Some(o) = self.origins.get(at) {
                    break o.clone();
                }
                match at.rfind(['.', '[']) {
                    Some(i) => at = &at[..i],
                    None => break Origin::Default,
                }
            };
            out.push(match origin {
                Origin::File(line) => format!("{}, line {line}: {key}: {why}", self.path.display()),
                Origin::Default => format!("{key}: {why}"),
                other => format!("{other}: {why}"),
            });
        };
        let known = crate::sources::ids();
        // An empty flag is a mistake, for example a variable that is not set.
        if s.serve.exclude_file.is_empty() && matches!(self.origins.get("serve.exclude_file"), Some(Origin::Flag(_))) {
            bad("serve.exclude_file", "names no file".into());
        }
        for entry in &s.search.exclude_conversations {
            let is_message = entry.rsplit_once('@').is_some_and(|(_, n)| n.parse::<u64>().is_ok());
            let why = match entry {
                _ if entry.is_empty() => "is empty. Write source:id or remove the entry",
                _ if entry.trim() != entry => "has a space around it. Remove the surrounding spaces",
                _ if is_message => {
                    "ends like a message reference. Omit the `@` and number for a message. \
                    If they are part of the id, this setting cannot name it. Use exclude_folders to omit its whole folder"
                }
                _ => continue,
            };
            bad("search.exclude_conversations", format!("\"{entry}\" {why}"));
        }
        let folder_problem = |entry: &str| {
            let is_home = entry.starts_with('~') && entry != "~" && !entry.starts_with("~/");
            let why = match entry {
                _ if entry.is_empty() => "is empty. Remove this entry or use `exclude_folders = []`",
                _ if entry.trim() != entry => "has a space around it. Remove the surrounding spaces",
                _ if entry.split('/').any(|part| matches!(part, "." | "..")) => {
                    "has `.` or `..` in it. Write the whole path without these parts"
                }
                _ if is_home => "names the home folder of another account. Write the whole path",
                _ => return None,
            };
            Some(format!("\"{entry}\" {why}"))
        };
        for entry in &s.search.exclude_folders {
            if let Some(why) = folder_problem(entry) {
                bad("search.exclude_folders", why);
            }
        }
        if !(s.serve.cache.is_empty() || s.serve.cache.starts_with(['/', '~'])) {
            bad("serve.cache", "must start with / or ~".into());
        }
        for (key, folder) in [("index.folder", &s.index.folder), ("serve.index", &s.serve.index)] {
            if !(folder.is_empty() || folder.starts_with(['/', '~'])) {
                bad(key, "must start with / or ~".into());
            }
        }
        if s.serve.worktrees.iter().any(|path| !path.starts_with(['/', '~'])) {
            bad("serve.worktrees", "each folder must start with / or ~".into());
        }
        if s.serve.logins.iter().any(|l| l.trim().is_empty()) {
            bad("serve.logins", "has an empty name".into());
        }
        match &s.serve.login_of {
            LoginOf::Command(words) if words.first().is_none_or(String::is_empty) => {
                bad("serve.login_of", "names no command".into());
            }
            of if s.serve.logins.is_empty() && *of != LoginOf::default() => {
                bad("serve.login_of", "has no effect without serve.logins".into());
            }
            _ => {}
        }

        for (key, value, low, high) in [
            ("search.limit", s.search.limit as f64, 1.0, 1000.0),
            ("search.hits", s.search.hits as f64, 1.0, 50.0),
            ("search.threads", s.search.threads as f64, 0.0, 256.0),
            ("search.days", s.search.days as f64, 0.0, 100_000.0),
            ("search.timeout_seconds", s.search.timeout_seconds as f64, 0.0, 86_400.0),
            ("scoring.min_share", s.scoring.min_share, 0.0, 1.0),
            ("scoring.context_weight", s.scoring.context_weight, 0.0, 1.0),
            ("scoring.phrase_boost", s.scoring.phrase_boost, 0.0, 100.0),
            ("scoring.user_boost", s.scoring.user_boost, 0.0, 100.0),
            ("scoring.length_penalty", s.scoring.length_penalty, 0.0, 100.0),
            ("scoring.length_unit", s.scoring.length_unit, 1.0, 1e9),
            ("scoring.whole_word_below", s.scoring.whole_word_below as f64, 0.0, 100.0),
            ("scoring.typo_min_length", s.scoring.typo_min_length as f64, 4.0, 100.0),
            ("scoring.typo_weight", s.scoring.typo_weight, 0.0, 1.0),
            ("scoring.form_weight", s.scoring.form_weight, 0.0, 1.0),
            ("loose.below", s.loose.below as f64, 0.0, 1000.0),
            ("loose.limit", s.loose.limit as f64, 1.0, 1000.0),
            ("loose.keep_mb", s.loose.keep_mb as f64, 0.0, 65536.0),
            ("loose.keep_database_mb", s.loose.keep_database_mb as f64, 0.0, 65536.0),
            ("loose.min_score", s.loose.min_score, 0.0, 1.0),
            ("output.snippet_chars", s.output.snippet_chars as f64, 20.0, 10_000.0),
            ("output.title_chars", s.output.title_chars as f64, 10.0, 1000.0),
            ("output.context", s.output.context as f64, 0.0, 1000.0),
            ("limits.line_mb", s.limits.line_mb as f64, 1.0, 1024.0),
            ("limits.unpacked_mb", s.limits.unpacked_mb as f64, 1.0, 1_048_576.0),
            ("limits.answer_mb", s.limits.answer_mb as f64, 1.0, 1024.0),
            ("ssh.connect_seconds", s.ssh.connect_seconds as f64, 1.0, 600.0),
            ("ssh.timeout_seconds", s.ssh.timeout_seconds as f64, 1.0, 3600.0),
            ("ssh.parallel", s.ssh.parallel as f64, 1.0, 64.0),
            ("serve.max_seconds", s.serve.max_seconds as f64, 1.0, 3600.0),
            ("serve.max_results", s.serve.max_results as f64, 1.0, 1000.0),
            ("serve.request_kb", s.serve.request_kb as f64, 1.0, 1024.0),
        ] {
            if !(low..=high).contains(&value) {
                bad(key, format!("{value} is out of range. Use {low} to {high}"));
            }
        }
        if s.ssh.program.is_empty() {
            bad("ssh.program", "is empty".into());
        }
        if !s.search.since.is_empty() && parse_date(&s.search.since, false).is_none() {
            bad("search.since", "write it as 2030-01-31, 2030-01-31T15:00, yesterday, or 7d".into());
        }
        if !s.search.until.is_empty() && parse_date(&s.search.until, true).is_none() {
            bad("search.until", "write it as 2030-01-31, 2030-01-31T15:00, yesterday, or 7d".into());
        }
        if !s.output.template.is_empty()
            && let Err(why) = check_output_template(&s.output.template)
        {
            bad("output.template", why);
        }
        for col in &s.output.columns {
            if !OUTPUT_COLUMNS.contains(&col.as_str()) {
                bad("output.columns", suggest_kind("column", col, &OUTPUT_COLUMNS));
            }
        }
        for (name, saved) in &s.searches {
            let key = format!("searches.{name}");
            if name.is_empty()
                || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
            {
                bad(&key, "use only a-z, 0-9, - and _ in the name".into());
            }
            if let Some(p) = &saved.profile {
                if p.is_empty() {
                    bad(&format!("{key}.profile"), "is empty".into());
                } else if !is_builtin_profile(p) && !s.profiles.contains_key(p) {
                    let choices = known_profiles(&s.profiles);
                    bad(&format!("{key}.profile"), suggest_kind("profile", p, &choices));
                }
            }
            if saved.days.is_some_and(|d| d > 0) && saved.since.as_deref().is_some_and(|v| !v.is_empty()) {
                bad(&key, "set either `days` or `since`, not both".into());
            }
            if let Some(since) = &saved.since
                && !since.is_empty()
                && parse_date(since, false).is_none()
            {
                bad(&format!("{key}.since"), "write it as 2030-01-31, 2030-01-31T15:00, yesterday, or 7d".into());
            }
            if let Some(until) = &saved.until
                && !until.is_empty()
                && parse_date(until, true).is_none()
            {
                bad(&format!("{key}.until"), "write it as 2030-01-31, 2030-01-31T15:00, yesterday, or 7d".into());
            }
            if let Some(limit) = saved.limit
                && !(1..=1000).contains(&limit)
            {
                bad(&format!("{key}.limit"), format!("{limit} is out of range. Use 1 to 1000"));
            }
            if let Some(days) = saved.days
                && days > 100_000
            {
                bad(&format!("{key}.days"), format!("{days} is out of range. Use 0 to 100000"));
            }
            for entry in saved.exclude_folders.iter().flatten() {
                if let Some(why) = folder_problem(entry) {
                    bad(&format!("{key}.exclude_folders"), why);
                }
            }
            if let Some(hosts) = &saved.hosts {
                for h in hosts {
                    if !s.is_here(h) && !s.hosts.iter().any(|x| x.name == *h) {
                        bad(&format!("{key}.hosts"), format!("there is no host named \"{h}\" in [[hosts]]"));
                    }
                }
            }
        }
        for lang in &s.language.languages {
            if lang != "auto" && crate::text::stop_words(lang).is_none() {
                bad(
                    "language.languages",
                    format!("there is no word list \"{lang}\". Known: auto, {}", crate::text::LANGUAGES.join(", ")),
                );
            }
        }
        for name in &s.serve.variables {
            if name == "HOME" {
                bad("serve.variables", "use --home for the home folder".into());
            } else if name.is_empty() || name.starts_with("THREADGREP_") {
                bad("serve.variables", format!("\"{name}\" is not a variable of a tool"));
            }
        }
        // Another computer can have a source of its own, and judges the name itself.
        let own = if is_alone { &s.search.only_sources[..] } else { &[] };
        for (key, ids) in [("search.only_sources", own), ("serve.sources", &s.serve.sources[..])] {
            for id in ids.iter().filter(|id| !s.is_source(id)) {
                bad(key, s.suggest_source(id));
            }
        }
        if !check_top_level {
            return out;
        }
        for id in s.sources.keys().filter(|id| !known.contains(&id.as_str())) {
            bad(&format!("sources.{id}"), suggest(id, &known));
        }
        for (id, c) in &s.custom {
            let key = format!("custom.{id}");
            if known.contains(&id.as_str()) {
                bad(&key, format!("\"{id}\" is a built-in source. Choose another name"));
            }
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
                bad(&key, "use only a-z, 0-9 and - in the name".into());
            }
            if c.roots.is_empty() {
                bad(&format!("{key}.roots"), "is empty".into());
            }
            for (path, why) in crate::sources::custom::check(c) {
                bad(&format!("{key}.{path}"), why);
            }
        }
        for (key, templates) in s
            .sources
            .iter()
            .map(|(id, c)| (format!("sources.{id}"), (&c.link, &c.resume)))
            .chain(s.custom.iter().map(|(id, c)| (format!("custom.{id}"), (&c.link, &c.resume))))
        {
            if let Some(Err(why)) =
                templates.0.as_ref().filter(|t| !t.is_empty()).map(|t| crate::sources::template::check(t))
            {
                bad(&format!("{key}.link"), why);
            }
            if let Some(Err(why)) =
                templates.1.as_ref().filter(|t| !t.is_empty()).map(|t| crate::sources::template::words(t))
            {
                bad(&format!("{key}.resume"), why);
            }
        }
        // Every result begins with such a name.
        let is_odd = |name: &str| name.chars().any(crate::text::is_steering);
        if is_odd(&s.name) {
            bad("name", "has control characters or marks that reorder text".into());
        }
        let mut names = std::collections::HashSet::new();
        for (i, h) in s.hosts.iter().enumerate() {
            if h.name.is_empty() || is_odd(&h.name) {
                let why = "is empty or has control characters or marks that reorder text";
                bad(&format!("hosts[{i}].name"), why.into());
            }
            if !names.insert(&h.name) {
                bad(&format!("hosts[{i}].name"), format!("\"{}\" is listed twice", h.name));
            }
            let names = h.aliases().into_iter().map(|a| ("ssh", a)).chain(h.via.as_deref().map(|v| ("via", v)));
            for (key, alias) in names {
                if alias.is_empty() || alias.starts_with('-') || alias.contains(char::is_whitespace) {
                    bad(&format!("hosts[{i}].{key}"), format!("\"{alias}\" is not an ssh host name"));
                }
            }
            if h.command.trim().is_empty() {
                bad(&format!("hosts[{i}].command"), "is empty".into());
            }
            for (key, value, high) in
                [("connect_seconds", h.connect_seconds, 600), ("timeout_seconds", h.timeout_seconds, 3600)]
            {
                if let Some(value) = value.filter(|v| !(1..=high).contains(v)) {
                    bad(&format!("hosts[{i}].{key}"), format!("{value} is out of range. Use 1 to {high}"));
                }
            }
        }
        for (i, a) in s.archives.iter().enumerate() {
            if !s.is_source(&a.source) {
                bad(&format!("archives[{i}].source"), s.suggest_source(&a.source));
            } else if !crate::sources::reads_files(&a.source, s) {
                bad(&format!("archives[{i}].source"), format!("\"{}\" keeps a database, not text files", a.source));
            }
            for file in &a.files {
                let place = file.rfind("{name}").filter(|at| file.find("{name}") == Some(*at));
                let what = if !crate::sources::is_pack(file) {
                    file.contains("{name}").then_some("{name} is only for a .tar.gz file")
                } else if !crate::sources::reads_packs(&a.source) {
                    Some("a .tar.gz of this source cannot be read")
                } else if place.is_none_or(|at| file[at..].contains('/')) {
                    Some(
                        "write {name} once in the file name, where the name of the transcript is, as in \"{name}.*.tar.gz\"",
                    )
                } else {
                    None
                };
                if let Some(what) = what {
                    bad(&format!("archives[{i}].files"), format!("\"{file}\": {what}"));
                }
            }
            if let Some(host) = a.host.as_ref().filter(|h| !s.hosts.iter().any(|x| x.name == **h)) {
                bad(&format!("archives[{i}].host"), format!("there is no host named \"{host}\" in [[hosts]]"));
            }
        }
        out
    }

    /// Things that are allowed and probably not intended.
    pub fn doubts(&self, env: &Env) -> Vec<String> {
        let s = &self.settings;
        let mut out = Vec::new();
        let mut folder = |key: String, path: &str| {
            let full = env.expand(path);
            if !full.is_absolute() {
                out.push(format!("{key}: \"{path}\" is relative to the folder you start threadgrep in"));
            } else if path.contains(['*', '?']) && (key.ends_with(".roots") || key == "archives.path") {
                out.push(format!("{key}: run `threadgrep sources` to check the pattern \"{path}\""));
            } else if !full.exists() {
                out.push(format!("{key}: \"{path}\" does not exist on this computer"));
            }
        };
        for (id, source) in &s.sources {
            source.roots.iter().for_each(|r| folder(format!("sources.{id}.roots"), r));
        }
        for (id, custom) in &s.custom {
            custom.roots.iter().for_each(|r| folder(format!("custom.{id}.roots"), r));
        }
        for a in s.archives.iter().filter(|a| a.host.is_none()) {
            folder("archives.path".into(), &a.path);
        }
        for h in &s.hosts {
            h.rules.iter().for_each(|r| folder(format!("hosts.{}.rules", h.name), r));
        }
        if !s.serve.exclude_file.is_empty() {
            folder("serve.exclude_file".into(), &s.serve.exclude_file);
        }
        if let LoginOf::File(path) = &s.serve.login_of
            && !path.is_empty()
        {
            folder("serve.login_of".into(), path);
        }
        s.serve.only_under.iter().for_each(|r| folder("serve.only_under".into(), r));
        out
    }

    /// View of every effective value and where it came from (not a file to save and reload).
    pub fn show(&self) -> String {
        let whole = Value::try_from(&self.settings).expect("settings are plain data");
        let mut out = format!(
            "# Effective settings (view only; not a file to save and reload)\n# {} {}\n",
            self.path.display(),
            if self.exists { "" } else { "(does not exist, so the defaults apply)" }
        );
        let table = whole.as_table().cloned().unwrap_or_default();
        self.section("", "", &table, &mut out);
        out
    }

    fn section(&self, header: &str, path: &str, table: &toml::Table, out: &mut String) {
        let join = |k: &str| if path.is_empty() { k.to_owned() } else { format!("{path}.{k}") };
        let name = |k: &str| {
            let quoted = Value::String(k.into()).to_string();
            let bare = k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') && !k.is_empty();
            let k = if bare { k.to_owned() } else { quoted };
            if header.is_empty() { k } else { format!("{header}.{k}") }
        };
        let nested = |v: &Value| v.is_table() || v.as_array().is_some_and(|a| a.first().is_some_and(Value::is_table));
        for (k, v) in table.iter().filter(|(_, v)| !nested(v)) {
            let bare = k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            let k2 = if bare { k.clone() } else { Value::String(k.clone()).to_string() };
            out.push_str(&format!("{k2} = {v}  # {}\n", self.origin(&join(k))));
        }
        for (k, v) in table.iter().filter(|(_, v)| nested(v)) {
            match v {
                Value::Table(t) if !t.is_empty() => {
                    out.push_str(&format!("\n[{}]\n", name(k)));
                    self.section(&name(k), &join(k), t, out);
                }
                Value::Array(all) => {
                    for (i, t) in all.iter().enumerate() {
                        out.push_str(&format!("\n[[{}]]\n", name(k)));
                        if let Some(t) = t.as_table() {
                            self.section(&name(k), &format!("{}[{i}]", join(k)), t, out);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn current_conversations(env: &Env) -> Vec<String> {
    [("T3CODE_THREAD_ID", "t3code"), ("CLAUDE_CODE_SESSION_ID", "claude"), ("CODEX_THREAD_ID", "codex")]
        .iter()
        .filter_map(|(var, source)| Some(format!("{source}:{}", env.var(var)?)))
        .collect()
}

/// Number of top score-ranked matches fetched per computer when ordering by date.
pub const DATE_SORT_POOL: usize = 100;

fn build_target_request(
    queries: &[String],
    settings: &Settings,
    global_sort: Sort,
    env: &Env,
) -> crate::protocol::SearchRequest {
    let s = &settings.search;
    let mut skip = s.exclude_conversations.clone();
    if !s.current {
        skip.extend(current_conversations(env));
    }
    let since = if !s.since.is_empty() {
        parse_date(&s.since, false)
    } else if s.days > 0 {
        Some(crate::time::now() - i64::from(s.days) * crate::time::DAY_MS)
    } else {
        None
    };
    let until = if !s.until.is_empty() { parse_date(&s.until, true) } else { None };
    let limit = if !queries.is_empty() && global_sort != Sort::Score { s.limit.max(DATE_SORT_POOL) } else { s.limit };
    crate::protocol::SearchRequest {
        queries: queries.to_vec(),
        since,
        until,
        sources: s.only_sources.clone(),
        folders: s.folders.clone(),
        exclude_folders: s.exclude_folders.clone(),
        exclude_conversations: skip,
        role: s.role,
        archived: s.archived,
        subagents: s.subagents,
        hidden: s.hidden,
        limit,
        hits: s.hits,
        snippet_chars: settings.output.snippet_chars,
        title_chars: settings.output.title_chars,
        seconds: None,
        scoring: settings.scoring.clone(),
        language: settings.language.clone(),
        archives: vec![],
        is_own: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &[(&str, &str)]) -> Env {
        Env { home: "/home/me".into(), vars: vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    fn merged(text: &str, vars: &[(&str, &str)], flags: &[Override]) -> Result<Loaded, String> {
        merge(&env(vars), "c.toml".into(), Some(text), flags, true)
    }

    #[test]
    fn a_flag_beats_a_variable_beats_the_file_beats_the_default() {
        let file = "[search]\nlimit = 4\nhits = 5\ndays = 6\n";
        let vars = [("THREADGREP_SEARCH_LIMIT", "7"), ("THREADGREP_SEARCH_HITS", "8")];
        let got = merged(file, &vars, &[parse_set("search.limit=9").unwrap()]).unwrap();
        let s = &got.settings.search;
        assert_eq!((s.limit, s.hits, s.days, s.threads), (9, 8, 6, 0));
        assert_eq!(got.origin("search.limit"), Origin::Flag("--set search.limit".into()));
        assert_eq!(got.origin("search.hits"), Origin::Env("THREADGREP_SEARCH_HITS".into()));
        assert_eq!(got.origin("search.days"), Origin::File(4));
        assert_eq!(got.origin("search.threads"), Origin::Default);
    }

    #[test]
    fn the_environment_can_be_ignored() {
        let vars = env(&[("THREADGREP_SERVE_ARCHIVE", "true"), ("THREADGREP_NONSENSE", "1")]);
        let got = merge(&vars, "c".into(), Some("[serve]\narchive = false"), &[], false).unwrap();
        assert!(!got.settings.serve.archive);
    }

    #[test]
    fn lists_and_numbers_are_read_from_plain_text() {
        let vars = [
            ("THREADGREP_SEARCH_ONLY_SOURCES", "claude, codex"),
            ("THREADGREP_LANGUAGE_LANGUAGES", "[\"en\"]"),
            ("THREADGREP_SCORING_MIN_SHARE", "1"),
            ("THREADGREP_NAME", "007"),
        ];
        let s = merged("", &vars, &[]).unwrap().settings;
        assert_eq!(s.search.only_sources, ["claude", "codex"]);
        assert_eq!(s.language.languages, ["en"]);
        assert_eq!(s.scoring.min_share, 1.0);
        assert_eq!(s.name, "007");
    }

    #[test]
    fn errors_name_the_line_or_the_variable() {
        for (text, wants) in [
            ("[search]\n\nlimt = 4\n", vec!["line 3", "limt", "limit"]),
            ("[search]\nlimit = \"many\"\n", vec!["line 2"]),
            ("[search\n", vec!["line 1"]),
            ("\n[sources.claud]\n", vec!["line 2", "Did you mean \"claude\""]),
            ("[scoring]\nmin_share = 3\n", vec!["line 2", "0 to 1"]),
            ("[scoring]\ncontext_weight = -1\n", vec!["line 2", "0 to 1"]),
            ("[[hosts]]\nname = \"a\"\n[[hosts]]\nname = \"a\"\n", vec!["line 4", "twice"]),
            ("[[hosts]]\nname = \"a\"\nssh = \"-oProxyCommand=x\"\n", vec!["line 3", "not an ssh host name"]),
            ("[[archives]]\npath = \"/x\"\nsource = \"claude\"\nhost = \"b\"\n", vec!["line 4", "no host named"]),
            ("[[archives]]\npath = \"/x\"\nsource = \"t3code\"\n", vec!["line 3", "database"]),
            ("[sources.claude]\nresume = \"go {idd}\"\n", vec!["line 2", "{idd}"]),
            ("[[hosts]]\nname = \"a\"\nvia = \"-x\"\n", vec!["line 3", "via"]),
            ("[[hosts]]\nname = \"a\"\ntimeout_seconds = 9999999999999\n", vec!["line 3", "timeout_seconds", "3600"]),
            ("[[hosts]]\nname = \"a\"\nconnect_seconds = 0\n", vec!["line 3", "connect_seconds"]),
            ("[search]\ntimeout_seconds = 9999999999999\n", vec!["line 2", "out of range"]),
        ] {
            let error = merged(text, &[], &[]).unwrap_err();
            for want in wants {
                assert!(error.contains(want), "{text:?} gave {error:?}, without {want:?}");
            }
        }
        let error = merged("", &[("THREADGREP_SEARCH_LIMIT", "many")], &[]).unwrap_err();
        assert!(error.contains("THREADGREP_SEARCH_LIMIT"), "{error}");
        let error = merged("", &[("THREADGREP_SERCH_LIMIT", "1")], &[]).unwrap_err();
        assert!(error.contains("THREADGREP_SERCH_LIMIT") && error.contains("config example"), "{error}");
        let error = merged("", &[], &[parse_set("search.limt=1").unwrap()]).unwrap_err();
        assert!(error.contains("--set search.limt"), "{error}");
    }

    #[test]
    fn a_source_typo_can_suggest_a_custom_tool() {
        let file = r#"[custom.notes]
kind = "jsonl"
roots = ["~/.notes"]
fields = { text = "text", role = "role" }"#;
        let error = merged(file, &[], &[parse_set("search.only_sources=note").unwrap()]).unwrap_err();
        assert!(error.contains("Did you mean \"notes\""), "{error}");
        let error = merged(file, &[], &[parse_set("search.only_sources=unknown").unwrap()]).unwrap_err();
        assert!(error.contains("notes"), "{error}");
    }

    #[test]
    fn a_root_pattern_is_not_reported_as_a_missing_file() {
        let home = tempfile::tempdir().unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        std::fs::create_dir_all(env.home.join("profiles/one/claude")).unwrap();
        let file = r#"[sources.claude]
roots = ["~/profiles/*/claude", "~/absent"]"#;
        let notes = merged(file, &[], &[]).unwrap().doubts(&env);
        assert!(notes.iter().any(|n| n.contains("absent") && n.contains("does not exist")));
        assert!(!notes.iter().any(|n| n.contains("profiles") && n.contains("does not exist")), "{notes:?}");
    }

    #[test]
    fn the_example_is_valid_and_mentions_every_setting() {
        merged(EXAMPLE, &[], &[]).unwrap();
        // The same file with its commented settings switched on.
        let on: String =
            EXAMPLE.lines().map(|l| l.strip_prefix("#: ").unwrap_or(l)).map(|l| format!("{l}\n")).collect();
        let all = merged(&on, &[], &[]).unwrap();
        for key in single_settings().keys() {
            assert_ne!(all.origin(key), Origin::Default, "{key} is not in the example");
        }
        let source = Value::try_from(Source {
            files: vec!["x".into()],
            exclude_files: vec!["x".into()],
            link: Some("x".into()),
            resume: Some("x".into()),
            ..Source::default()
        })
        .unwrap();
        for key in source.as_table().unwrap().keys() {
            assert!(all.origins.keys().any(|k| k.starts_with("sources.") && k.ends_with(&format!(".{key}"))), "{key}");
        }
    }

    #[test]
    fn the_example_names_every_key_of_a_list_or_a_custom_source() {
        let some = || Some("x".to_owned());
        let fields = Fields { id: some(), title: some(), folder: some(), time: some(), role: some(), text: some() };
        let custom = Custom {
            kind: Kind::Jsonl,
            enabled: true,
            name: some(),
            roots: vec![],
            files: vec!["x".into()],
            exclude_files: vec!["x".into()],
            link: some(),
            resume: some(),
            query: some(),
            fields,
            only: BTreeMap::from([("x".into(), vec![])]),
            roles: Roles { user: vec![], assistant: vec![] },
        };
        let host = Host {
            name: "x".into(),
            ssh: OneOrMany::One("x".into()),
            command: "x".into(),
            via: some(),
            rules: some(),
            enabled: true,
            options: vec!["x".into()],
            connect_seconds: Some(1),
            timeout_seconds: Some(1),
        };
        let archive = Archive { path: "x".into(), source: "x".into(), files: vec!["x".into()], host: some() };
        fn keys(v: &Value, out: &mut Vec<String>) {
            for (k, v) in v.as_table().into_iter().flatten() {
                out.push(k.clone());
                keys(v, out);
            }
        }
        for (start, value) in [
            ("#: [custom.", Value::try_from(custom)),
            ("#: [[hosts]]", Value::try_from(host)),
            ("#: [[archives]]", Value::try_from(archive)),
        ] {
            let mut wanted = Vec::new();
            keys(&value.unwrap(), &mut wanted);
            // The sections with this heading, each up to the next empty line.
            let text: String = EXAMPLE.split("\n\n").filter(|part| part.contains(start)).collect();
            for key in wanted.iter().filter(|k| *k != "x") {
                let named = [format!("#: {key} = "), format!(" {key} = ")].iter().any(|k| text.contains(k));
                assert!(named, "{key} is not in a section {start}");
            }
        }
    }

    #[test]
    fn an_empty_link_or_resume_switches_the_line_off() {
        let file = "[sources.claude]\nresume = \"\"\n[custom.notes]\nkind = \"jsonl\"\nroots = [\"/n\"]\nlink = \"\"\nresume = \"\"\n\
                    fields = { text = \"t\", role = \"r\" }\n";
        let settings = merged(file, &[], &[]).unwrap().settings;
        for source in crate::sources::configured(&settings, &env(&[])) {
            if ["claude", "notes"].contains(&source.adapter.id()) {
                assert_eq!((source.link, source.resume), (None, None));
            }
        }
    }

    #[test]
    fn example_values_are_the_defaults() {
        let on: String =
            EXAMPLE.lines().map(|l| l.strip_prefix("#: ").unwrap_or(l)).map(|l| format!("{l}\n")).collect();
        let shown = Value::try_from(merged(&on, &[], &[]).unwrap().settings).unwrap();
        for (key, value) in single_settings() {
            let mut at = &shown;
            for part in key.split('.') {
                at = &at[part];
            }
            // The example gives lists and names something to look at.
            if !matches!(value, Value::Array(_) | Value::String(_)) {
                assert_eq!(*at, value, "{key}");
            }
        }
    }

    #[test]
    fn builtin_profiles_and_precedence_order() {
        // Balanced equals exact defaults.
        let bal = merged("", &[], &[("profile".into(), Value::String("balanced".into()), "--profile".into())]).unwrap();
        assert_eq!(bal.settings, Settings::default());

        // Order: defaults -> file -> profile -> variables -> flags.
        let file = "\
[search]
limit = 15
hits = 4
only_sources = [\"claude\"]
[scoring]
typos = true
";
        let vars = [("THREADGREP_SEARCH_HITS", "6")];
        let flags = [
            ("profile".into(), Value::String("fast".into()), "--profile".into()),
            parse_set("search.limit=8").unwrap(),
        ];
        let got = merged(file, &vars, &flags).unwrap();
        assert_eq!(got.settings.profile, "fast");
        // Flag beats env, profile, file.
        assert_eq!(got.settings.search.limit, 8);
        assert_eq!(got.origin("search.limit"), Origin::Flag("--set search.limit".into()));
        // Env beats profile (fast sets hits = 2) and file (hits = 4).
        assert_eq!(got.settings.search.hits, 6);
        assert_eq!(got.origin("search.hits"), Origin::Env("THREADGREP_SEARCH_HITS".into()));
        // Profile beats file (file had typos = true, fast sets typos = false).
        assert!(!got.settings.scoring.typos);
        assert_eq!(got.origin("scoring.typos"), Origin::Profile { name: "fast".into(), line: None });
        // File beats default for keys not touched by profile.
        assert_eq!(got.settings.search.only_sources, ["claude"]);
        assert_eq!(got.origin("search.only_sources"), Origin::File(4));
        // `config show` prints the profile origin.
        let shown = got.show();
        assert!(shown.contains("profile \"fast\" (built-in)"), "{shown}");
    }

    #[test]
    fn custom_profile_inheritance_and_list_replacement() {
        let file = "\
profile = \"deep\"
[search]
only_sources = [\"claude\", \"codex\"]
[profiles.deep]
extends = \"thorough\"
[profiles.deep.search]
limit = 25
only_sources = []
";
        let got = merged(file, &[], &[]).unwrap();
        assert_eq!(got.settings.search.limit, 25);
        assert!(got.settings.search.subagents);
        assert!(got.settings.search.hidden);
        assert_eq!(got.settings.scoring.min_share, 0.35);
        // Empty list in profile replaces list from file.
        assert!(got.settings.search.only_sources.is_empty());
        assert_eq!(got.origin("search.limit"), Origin::Profile { name: "deep".into(), line: Some(7) });
        assert_eq!(got.origin("search.subagents"), Origin::Profile { name: "thorough".into(), line: None });
    }

    #[test]
    fn invalid_profiles_are_rejected() {
        // No [serve] in profile under any spelling.
        for bad in [
            "[profiles.x.serve]\narchive = true\n",
            "[profiles.x.\"serve\"]\ntotals = true\n",
            "[profiles.x]\nonly_under = []\n",
            "[profiles.x.sources.claude]\nenabled = false\n",
        ] {
            assert!(merged(bad, &[], &[]).is_err(), "{bad}");
        }
        // Wrong name, empty name, capitals, cycle, redefining built-in.
        assert!(merged("profile = \"wrok\"\n", &[], &[]).is_err());
        assert!(merged("profile = \"\"\n", &[], &[]).is_err());
        assert!(merged("profile = \"Fast\"\n", &[], &[]).is_err());
        assert!(merged("[profiles.Fast]\n", &[], &[]).is_err());
        assert!(merged("[profiles.fast]\n", &[], &[]).is_err());
        let cycle = "[profiles.a]\nextends = \"b\"\n[profiles.b]\nextends = \"a\"\n";
        let err = merged(cycle, &[], &[]).unwrap_err();
        assert!(err.contains("cycle"), "{err}");
    }

    #[test]
    fn serve_flags_win_over_config_and_serve_ignores_env() {
        let file = "[serve]\narchive = false\nmax_seconds = 20\n";
        let got = merged(file, &[], &[parse_set("serve.max_seconds=30").unwrap()]).unwrap();
        assert_eq!(got.settings.serve.max_seconds, 30);
        let vars = env(&[("THREADGREP_SERVE_ARCHIVE", "true"), ("THREADGREP_PROFILE", "fast")]);
        let served = merge_inner(&vars, "c.toml".into(), Some(file), None, &[], &[], false, false).unwrap();
        assert!(!served.settings.serve.archive);
    }

    #[test]
    fn host_profile_key_is_rejected_as_unknown() {
        let file = "[[hosts]]\nname = \"box1\"\nprofile = \"fast\"\n";
        let err = merged(file, &[], &[]).unwrap_err();
        assert!(err.contains("unknown field `profile`"), "{err}");
    }

    #[test]
    fn show_marks_output_as_view_only() {
        let got = merged("profile = \"fast\"\n", &[], &[parse_set("search.hits=8").unwrap()]).unwrap();
        let shown = got.show();
        assert!(shown.starts_with("# Effective settings (view only; not a file to save and reload)\n"), "{shown}");
        assert!(shown.contains("hits = 8  # flag, --set search.hits"), "{shown}");
    }

    #[test]
    fn every_single_setting_has_a_doc_entry() {
        let singles = single_settings();
        let docs: BTreeMap<&str, &str> = SETTING_DOCS.iter().copied().collect();
        for key in singles.keys() {
            assert!(docs.contains_key(key.as_str()), "{key} is missing from SETTING_DOCS");
            assert!(!docs[key.as_str()].trim().is_empty(), "{key} has an empty description");
        }
        for key in docs.keys() {
            assert!(singles.contains_key(*key), "{key} in SETTING_DOCS is not a setting");
        }
    }

    #[test]
    fn mistyped_settings_suggest_nearest_name() {
        let err = merged("[search]\nlimt = 4\n", &[], &[]).unwrap_err();
        assert!(err.contains("Did you mean \"limit\""), "{err}");
        let err = merged("", &[("THREADGREP_SERCH_LIMIT", "1")], &[]).unwrap_err();
        assert!(err.contains("Did you mean \"THREADGREP_SEARCH_LIMIT\""), "{err}");
        let err = merged("", &[], &[parse_set("search.limt=1").unwrap()]).unwrap_err();
        assert!(err.contains("Did you mean \"search.limit\""), "{err}");
    }

    #[test]
    fn non_ascii_dates_do_not_panic() {
        for bad in ["昨日", "é", "7日", "昨日d", "🎉", "2025年01月01日", "a\u{0301}"] {
            assert_eq!(parse_date(bad, false), None, "{bad:?}");
            assert_eq!(parse_date(bad, true), None, "{bad:?}");
        }
    }

    #[test]
    fn relative_months_use_calendar_months_clamping_month_end() {
        // 2024 is a leap year: March 31 - 1 month = Feb 29.
        let mar31_2024 = crate::time::parse("2024-03-31T12:00:00Z").unwrap();
        let feb29_2024 = crate::time::parse("2024-02-29").unwrap();
        assert_eq!(parse_date_at("last month", false, mar31_2024), Some(feb29_2024));
        assert_eq!(parse_date_at("1 month ago", false, mar31_2024), Some(feb29_2024));
        assert_eq!(parse_date_at("last month", true, mar31_2024), Some(feb29_2024 + crate::time::DAY_MS));

        // 2025 is not a leap year: March 31 - 1 month = Feb 28.
        let mar31_2025 = crate::time::parse("2025-03-31T12:00:00Z").unwrap();
        let feb28_2025 = crate::time::parse("2025-02-28").unwrap();
        assert_eq!(parse_date_at("last month", false, mar31_2025), Some(feb28_2025));
        assert_eq!(parse_date_at("1 month ago", false, mar31_2025), Some(feb28_2025));

        // Across year boundary: Jan 31, 2025 - 1 month = Dec 31, 2024; - 11 months = Feb 29, 2024.
        let jan31_2025 = crate::time::parse("2025-01-31T08:00:00Z").unwrap();
        assert_eq!(parse_date_at("last month", false, jan31_2025), crate::time::parse("2024-12-31"));
        assert_eq!(parse_date_at("11 months ago", false, jan31_2025), Some(feb29_2024));

        // May 31 - 1 month = April 30.
        let may31_2025 = crate::time::parse("2025-05-31T08:00:00Z").unwrap();
        assert_eq!(parse_date_at("1 month ago", false, may31_2025), crate::time::parse("2025-04-30"));
    }

    proptest::proptest! {
        #[test]
        fn parse_date_never_panics_on_unicode(s in "\\PC{0,48}", inclusive in proptest::prelude::any::<bool>()) {
            let _ = parse_date(&s, inclusive);
        }

        #[test]
        fn check_output_template_never_panics_on_unicode(s in "\\PC{0,64}") {
            let _ = check_output_template(&s);
        }
    }

    /// Generated matrix test covering EVERY pair `(lower, higher)` of the 6 precedence
    /// layers (file < parent profile < child profile < saved search < env < flags)
    /// across scalar, list (set & cleared), unified `days`/`since` (all 4 transitions),
    /// destination (`local`/`hosts`), and client-global `output.sort` with profiles.
    #[test]
    fn precedence_matrix_all_layer_pairs() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Layer {
            File,
            ParentProfile,
            ChildProfile,
            Saved,
            Env,
            Flags,
        }
        const ALL: [Layer; 6] =
            [Layer::File, Layer::ParentProfile, Layer::ChildProfile, Layer::Saved, Layer::Env, Layer::Flags];

        #[derive(Clone, Debug)]
        enum Action {
            Limit(usize),
            Folders(Vec<&'static str>),
            Days(u32),
            Since(&'static str),
            Local(bool),
            Hosts(Vec<&'static str>),
        }

        let run_pair = |lo_layer: Layer, lo: Action, hi_layer: Layer, hi: Action| -> (Loaded, SearchPlan) {
            let mut file_search = Vec::new();
            let mut parent_search = Vec::new();
            let mut child_search = Vec::new();
            let mut saved_lines = Vec::new();
            let mut env_pairs: Vec<(&str, String)> = Vec::new();
            let mut flag_overrides: Vec<Override> = Vec::new();
            let mut explicit_hosts: Vec<String> = Vec::new();
            let mut use_child = false;
            let mut use_saved = false;

            let mut inject = |layer: Layer, act: Action| {
                let toml_list = |xs: &[&str]| {
                    let inner: Vec<String> = xs.iter().map(|s| format!("\"{s}\"")).collect();
                    format!("[{}]", inner.join(", "))
                };
                match layer {
                    Layer::File => match act {
                        Action::Limit(n) => file_search.push(format!("limit = {n}")),
                        Action::Folders(v) => file_search.push(format!("folders = {}", toml_list(&v))),
                        Action::Days(d) => file_search.push(format!("days = {d}")),
                        Action::Since(s) => file_search.push(format!("since = \"{s}\"")),
                        Action::Local(b) => file_search.push(format!("local = {b}")),
                        Action::Hosts(_) => unreachable!(),
                    },
                    Layer::ParentProfile => {
                        use_child = true;
                        match act {
                            Action::Limit(n) => parent_search.push(format!("limit = {n}")),
                            Action::Folders(v) => parent_search.push(format!("folders = {}", toml_list(&v))),
                            Action::Days(d) => parent_search.push(format!("days = {d}")),
                            Action::Since(s) => parent_search.push(format!("since = \"{s}\"")),
                            Action::Local(b) => parent_search.push(format!("local = {b}")),
                            Action::Hosts(_) => unreachable!(),
                        }
                    }
                    Layer::ChildProfile => {
                        use_child = true;
                        match act {
                            Action::Limit(n) => child_search.push(format!("limit = {n}")),
                            Action::Folders(v) => child_search.push(format!("folders = {}", toml_list(&v))),
                            Action::Days(d) => child_search.push(format!("days = {d}")),
                            Action::Since(s) => child_search.push(format!("since = \"{s}\"")),
                            Action::Local(b) => child_search.push(format!("local = {b}")),
                            Action::Hosts(_) => unreachable!(),
                        }
                    }
                    Layer::Saved => {
                        use_saved = true;
                        match act {
                            Action::Limit(n) => saved_lines.push(format!("limit = {n}")),
                            Action::Folders(v) => saved_lines.push(format!("folders = {}", toml_list(&v))),
                            Action::Days(d) => saved_lines.push(format!("days = {d}")),
                            Action::Since(s) => saved_lines.push(format!("since = \"{s}\"")),
                            Action::Hosts(v) => saved_lines.push(format!("hosts = {}", toml_list(&v))),
                            Action::Local(_) => unreachable!(),
                        }
                    }
                    Layer::Env => match act {
                        Action::Limit(n) => env_pairs.push(("THREADGREP_SEARCH_LIMIT", n.to_string())),
                        Action::Folders(v) => env_pairs.push(("THREADGREP_SEARCH_FOLDERS", toml_list(&v))),
                        Action::Days(d) => env_pairs.push(("THREADGREP_SEARCH_DAYS", d.to_string())),
                        Action::Since(s) => env_pairs.push(("THREADGREP_SEARCH_SINCE", s.to_owned())),
                        Action::Local(b) => env_pairs.push(("THREADGREP_SEARCH_LOCAL", b.to_string())),
                        Action::Hosts(_) => unreachable!(),
                    },
                    Layer::Flags => match act {
                        Action::Limit(n) => flag_overrides.push(parse_set(&format!("search.limit={n}")).unwrap()),
                        Action::Folders(v) => {
                            flag_overrides.push(parse_set(&format!("search.folders={}", toml_list(&v))).unwrap())
                        }
                        Action::Days(d) => flag_overrides.push(parse_set(&format!("search.days={d}")).unwrap()),
                        Action::Since(s) => flag_overrides.push(parse_set(&format!("search.since={s}")).unwrap()),
                        Action::Local(b) => flag_overrides.push(parse_set(&format!("search.local={b}")).unwrap()),
                        Action::Hosts(v) => explicit_hosts = v.into_iter().map(str::to_owned).collect(),
                    },
                }
            };

            inject(lo_layer, lo);
            inject(hi_layer, hi);

            let mut toml = String::from("name = \"me\"\n");
            if use_child {
                toml.push_str("profile = \"child\"\n");
            }
            toml.push_str("[[hosts]]\nname = \"away\"\n");
            if !file_search.is_empty() {
                toml.push_str("[search]\n");
                for l in &file_search {
                    toml.push_str(l);
                    toml.push('\n');
                }
            }
            if use_child {
                toml.push_str("[profiles.parent.search]\n");
                for l in &parent_search {
                    toml.push_str(l);
                    toml.push('\n');
                }
                toml.push_str("[profiles.child]\nextends = \"parent\"\n[profiles.child.search]\n");
                for l in &child_search {
                    toml.push_str(l);
                    toml.push('\n');
                }
            }
            if use_saved {
                toml.push_str("[searches.pick]\n");
                for l in &saved_lines {
                    toml.push_str(l);
                    toml.push('\n');
                }
            }
            let env_refs: Vec<(&str, &str)> = env_pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let env_obj = env(&env_refs);
            let loaded = merge_inner(
                &env_obj,
                "config.toml".into(),
                Some(&toml),
                use_saved.then_some("pick"),
                &explicit_hosts,
                &flag_overrides,
                true,
                true,
            )
            .unwrap_or_else(|e| panic!("merge failed for ({lo_layer:?}, {hi_layer:?}): {e}\nTOML:\n{toml}"));
            let plan = loaded
                .plan_search(&["lantern".into()], &env_obj)
                .unwrap_or_else(|e| panic!("plan_search failed for ({lo_layer:?}, {hi_layer:?}): {e}"));
            (loaded, plan)
        };

        for (i, &lo) in ALL.iter().enumerate() {
            for &hi in &ALL[i + 1..] {
                // 1. Scalar: higher wins.
                let (_, plan) = run_pair(lo, Action::Limit(11), hi, Action::Limit(22));
                assert_eq!(plan.global_limit, 22, "scalar ({lo:?} < {hi:?})");

                // 2. List set vs set: higher replaces.
                let (_, plan) = run_pair(lo, Action::Folders(vec!["alpha"]), hi, Action::Folders(vec!["beta"]));
                assert_eq!(plan.request.folders, vec!["beta"], "list replace ({lo:?} < {hi:?})");

                // 3. List set vs empty: higher clears.
                let (_, plan) = run_pair(lo, Action::Folders(vec!["alpha"]), hi, Action::Folders(vec![]));
                assert!(plan.request.folders.is_empty(), "list clear ({lo:?} < {hi:?})");

                // 4. Lower bound: days -> since.
                let (loaded, _) = run_pair(lo, Action::Days(7), hi, Action::Since("2025-01-01"));
                let s = &loaded.settings.search;
                assert_eq!((s.days, s.since.as_str()), (0, "2025-01-01"), "days->since ({lo:?} < {hi:?})");

                // 5. Lower bound: since -> days.
                let (loaded, _) = run_pair(lo, Action::Since("2025-01-01"), hi, Action::Days(7));
                let s = &loaded.settings.search;
                assert_eq!((s.days, s.since.as_str()), (7, ""), "since->days ({lo:?} < {hi:?})");

                // 6. Lower bound: since -> days=0 (explicit zero clears since).
                let (loaded, _) = run_pair(lo, Action::Since("2025-01-01"), hi, Action::Days(0));
                let s = &loaded.settings.search;
                assert_eq!((s.days, s.since.as_str()), (0, ""), "since->days=0 ({lo:?} < {hi:?})");

                // 7. Lower bound: days -> since="" (explicit empty clears days).
                let (loaded, _) = run_pair(lo, Action::Days(7), hi, Action::Since(""));
                let s = &loaded.settings.search;
                assert_eq!((s.days, s.since.as_str()), (0, ""), "days->since='' ({lo:?} < {hi:?})");

                // 8. Destination: local=true vs local=false / hosts.
                let lo_dest = if lo == Layer::Saved { Action::Hosts(vec!["away"]) } else { Action::Local(true) };
                let hi_dest = if hi == Layer::Saved { Action::Hosts(vec!["away"]) } else { Action::Local(false) };
                let (_, plan) = run_pair(lo, lo_dest, hi, hi_dest);
                if hi == Layer::Saved {
                    assert!(plan.local_name.is_none() && plan.remotes.len() == 1, "dest saved hosts ({lo:?} < {hi:?})");
                } else {
                    assert!(plan.local_name.is_some() && plan.remotes.len() == 1, "dest all ({lo:?} < {hi:?})");
                }
                if lo == Layer::Saved && matches!(hi, Layer::Env | Layer::Flags) {
                    let (_, plan) = run_pair(lo, Action::Hosts(vec!["away"]), hi, Action::Local(true));
                    assert!(
                        plan.local_name.is_some() && plan.remotes.is_empty(),
                        "local beats saved hosts ({lo:?} < {hi:?})"
                    );
                }
                if hi == Layer::Flags {
                    let lo_d = if lo == Layer::Saved { Action::Hosts(vec!["me"]) } else { Action::Local(true) };
                    let (_, plan) = run_pair(lo, lo_d, hi, Action::Hosts(vec!["away"]));
                    assert!(
                        plan.local_name.is_none() && plan.remotes.len() == 1,
                        "--host beats lower ({lo:?} < {hi:?})"
                    );
                }
            }
        }
    }
}
