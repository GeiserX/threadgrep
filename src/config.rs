//! Settings, merged from four layers: defaults, the config file, environment
//! variables and flags. Every value remembers which layer it came from.

use crate::context::Env;
use crate::model::Role;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use toml::Value;

pub const EXAMPLE: &str = include_str!("../docs/config.example.toml");

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub name: String,
    pub search: Search,
    pub scoring: Scoring,
    pub language: Language,
    pub output: Output,
    pub limits: Limits,
    pub ssh: Ssh,
    pub serve: Serve,
    pub sources: BTreeMap<String, Source>,
    pub custom: BTreeMap<String, Custom>,
    pub archives: Vec<Archive>,
    pub hosts: Vec<Host>,
}

fn suggest(id: &str, choices: &[&str]) -> String {
    let near = choices.iter().filter_map(|k| crate::text::distance(id, k, 2).map(|d| (d, k)));
    match near.min_by_key(|(d, _)| *d) {
        Some((_, k)) => format!("there is no source \"{id}\". Did you mean \"{k}\"?"),
        None => format!("there is no source \"{id}\". Known: {}", choices.join(", ")),
    }
}

impl Settings {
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
        match self.threads {
            // Half of the processors, so that the computer stays usable.
            0 => std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2)).min(16),
            n => n,
        }
    }
}

impl Default for Search {
    fn default() -> Self {
        Self {
            limit: 10,
            hits: 3,
            days: 0,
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
    pub snippet_chars: usize,
    pub title_chars: usize,
    pub context: usize,
}

impl Default for Output {
    fn default() -> Self {
        Self { format: Format::Text, color: Color::Auto, snippet_chars: 260, title_chars: 100, context: 3 }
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
    File(usize),
    Env(String),
    Flag(String),
}

impl std::fmt::Display for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Default => write!(f, "default"),
            Self::File(line) => write!(f, "config file, line {line}"),
            Self::Env(name) => write!(f, "environment, {name}"),
            Self::Flag(name) => write!(f, "flag, {name}"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Loaded {
    pub settings: Settings,
    pub origins: BTreeMap<String, Origin>,
    pub path: PathBuf,
    pub exists: bool,
}

/// One value set by a flag: the setting, the value and the flag's name.
pub type Override = (String, Value, String);

pub fn default_path(env: &Env) -> PathBuf {
    env.xdg("XDG_CONFIG_HOME", ".config", "threadgrep/config.toml")
}

/// The settings that a single environment variable can hold, such as
/// `search.limit` in `THREADGREP_SEARCH_LIMIT`.
fn single_settings() -> BTreeMap<String, Value> {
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

fn line_of(text: &str, at: usize) -> usize {
    text.as_bytes()[..at.min(text.len())].iter().filter(|&&b| b == b'\n').count() + 1
}

/// The line of every key in the file, by its dotted path.
fn lines_of(text: &str) -> BTreeMap<String, usize> {
    use toml::de::{DeTable, DeValue};
    fn table(prefix: &str, t: &DeTable, text: &str, out: &mut BTreeMap<String, usize>) {
        for (k, v) in t {
            let key = if prefix.is_empty() { k.get_ref().to_string() } else { format!("{prefix}.{}", k.get_ref()) };
            out.insert(key.clone(), line_of(text, k.span().start));
            value(&key, v.get_ref(), text, out);
        }
    }
    fn value(key: &str, v: &DeValue, text: &str, out: &mut BTreeMap<String, usize>) {
        match v {
            DeValue::Table(t) => table(key, t, text, out),
            DeValue::Array(all) => {
                for (i, v) in all.iter().enumerate() {
                    out.insert(format!("{key}[{i}]"), line_of(text, v.span().start));
                    value(&format!("{key}[{i}]"), v.get_ref(), text, out);
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeMap::new();
    if let Ok(t) = DeTable::parse(text) {
        table("", t.get_ref(), text, &mut out);
    }
    out
}

/// Loads and merges all layers. `use_env` is false for `serve`, because the
/// environment of an ssh session can come from the caller. Its `env` is
/// [`Env::of_account`], so the config is in the home folder of the account.
pub fn load(env: &Env, path: Option<&str>, flags: &[Override], use_env: bool) -> Result<Loaded, String> {
    let chosen = path.or_else(|| env.var("THREADGREP_CONFIG").filter(|_| use_env));
    let file = chosen.map_or_else(|| default_path(env), |p| env.expand(p));
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && chosen.is_none() => None,
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    merge(env, file, text.as_deref(), flags, use_env)
}

pub fn merge(
    env: &Env,
    path: PathBuf,
    text: Option<&str>,
    flags: &[Override],
    use_env: bool,
) -> Result<Loaded, String> {
    let mut origins = BTreeMap::new();
    let mut table = toml::Table::new();
    if let Some(text) = text {
        // Read the file on its own first: this error can name a line.
        toml::from_str::<Settings>(text).map_err(|e| format!("{}: {}", path.display(), e.to_string().trim_end()))?;
        table = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
        origins.extend(lines_of(text).into_iter().map(|(k, line)| (k, Origin::File(line))));
    }
    let singles = single_settings();
    if use_env {
        for (key, sample) in &singles {
            let name = env_name(key);
            if let Some(text) = env.vars.get(&name) {
                put(&mut table, key, typed(key, Some(sample), text))?;
                check_one(key, &table).map_err(|e| format!("{name}: {e}"))?;
                origins.insert(key.clone(), Origin::Env(name));
            }
        }
        let known = |name: &str| name == "THREADGREP_CONFIG" || singles.keys().any(|k| env_name(k) == name);
        if let Some(name) = env.vars.keys().find(|n| n.starts_with("THREADGREP_") && !known(n)) {
            return Err(format!(
                "{name}: unknown setting. Unset this variable or find the setting in `threadgrep config example`"
            ));
        }
    }
    for (key, value, flag) in flags {
        put(&mut table, key, value.clone())?;
        check_one(key, &table).map_err(|e| format!("{flag}: {e}"))?;
        origins.insert(key.clone(), Origin::Flag(flag.clone()));
    }
    let settings: Settings = Value::Table(table).try_into().map_err(|e: toml::de::Error| e.message().to_owned())?;
    let loaded = Loaded { settings, origins, path, exists: text.is_some() };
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

    /// Values that have the right type and still make no sense.
    fn problems(&self) -> Vec<String> {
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
        if !(s.serve.cache.is_empty() || s.serve.cache.starts_with(['/', '~'])) {
            bad("serve.cache", "must start with / or ~".into());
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
        let is_alone = !s.hosts.iter().any(|h| h.enabled && h.name != s.name);
        let own = if is_alone { &s.search.only_sources[..] } else { &[] };
        for (key, ids) in [("search.only_sources", own), ("serve.sources", &s.serve.sources[..])] {
            for id in ids.iter().filter(|id| !s.is_source(id)) {
                bad(key, s.suggest_source(id));
            }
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
        let mut names = std::collections::HashSet::new();
        for (i, h) in s.hosts.iter().enumerate() {
            if h.name.is_empty() || h.name.chars().any(char::is_control) {
                bad(&format!("hosts[{i}].name"), "is empty or has control characters".into());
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

    /// Every effective value with its origin, as text that is valid TOML.
    pub fn show(&self) -> String {
        let whole = Value::try_from(&self.settings).expect("settings are plain data");
        let mut out = format!(
            "# {} {}\n",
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
                Value::Table(t) => {
                    if !t.is_empty() {
                        out.push_str(&format!("\n[{}]\n", name(k)));
                        self.section(&name(k), &join(k), t, out);
                    }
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
    fn what_show_prints_loads_again_unchanged() {
        let file = "name = \"a\"\n[sources.claude]\nroots = [\"~/b\"]\n[[hosts]]\nname = \"c\"\nssh = [\"d\", \"e\"]\n\
                    [custom.notes]\nkind = \"jsonl\"\nroots = [\"/n\"]\nfields = { text = \"t\", role = \"r\" }\nonly = { \"a.b\" = [\"x\"] }\n";
        let first = merged(file, &[], &[]).unwrap();
        let shown = first.show();
        assert!(shown.contains("line 3"), "{shown}");
        assert_eq!(merged(&shown, &[], &[]).unwrap().settings, first.settings, "{shown}");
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
}
