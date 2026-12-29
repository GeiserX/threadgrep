//! What `threadgrep serve` reads and writes: one JSON object each way.
//! `docs/json.md` describes it.

use crate::config::{Archived, Language, RoleFilter, Scoring};
use crate::context::Warning;
use crate::model::{Resume, Role};
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const MAX_QUERIES: usize = 16;
pub const MAX_QUERY_CHARS: usize = 1000;

/// A field that this version does not know is an error. Otherwise an old
/// serving side would ignore a filter that a new caller relies on.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    /// An exclusion list for this request alone, in the format of `docs/security.md`.
    /// It is added to the rules of the serving side. `null` is an error: the caller
    /// wanted rules and has none.
    #[serde(default, deserialize_with = "text", skip_serializing_if = "Option::is_none")]
    pub rules: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show: Option<ShowRequest>,
}

fn text<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
    String::deserialize(from).map(Some)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SearchRequest {
    pub queries: Vec<String>,
    /// UTC milliseconds since 1970.
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub sources: Vec<String>,
    pub folders: Vec<String>,
    pub exclude_folders: Vec<String>,
    pub exclude_conversations: Vec<String>,
    pub role: RoleFilter,
    pub archived: Archived,
    pub subagents: bool,
    pub hidden: bool,
    pub limit: usize,
    pub hits: usize,
    pub snippet_chars: usize,
    pub title_chars: usize,
    pub seconds: Option<u64>,
    pub scoring: Scoring,
    pub language: Language,
    /// Archive folders on the serving side. Refused unless it allows them.
    pub archives: Vec<ArchiveRoot>,
}

impl Default for SearchRequest {
    fn default() -> Self {
        Self {
            queries: vec![],
            since: None,
            until: None,
            sources: vec![],
            folders: vec![],
            exclude_folders: vec![],
            exclude_conversations: vec![],
            role: RoleFilter::Any,
            archived: Archived::Include,
            subagents: false,
            hidden: false,
            limit: 10,
            hits: 3,
            snippet_chars: 260,
            title_chars: 100,
            seconds: None,
            scoring: Scoring::default(),
            language: Language::default(),
            archives: vec![],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveRoot {
    pub path: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShowRequest {
    /// `source:id` or `source:id@message`.
    #[serde(rename = "ref")]
    pub reference: String,
    pub before: usize,
    pub after: usize,
    pub hidden: bool,
    pub seconds: Option<u64>,
    pub archives: Vec<ArchiveRoot>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show: Option<ShowAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
}

impl Response {
    pub fn new() -> Self {
        Self { version: VERSION, tool: format!("threadgrep {}", env!("CARGO_PKG_VERSION")), ..Self::default() }
    }

    pub fn failure(code: Code, message: impl Into<String>) -> Self {
        Self { error: Some(Failure::new(code, message)), ..Self::new() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// The request is not valid.
    BadRequest,
    /// The serving side does not allow this.
    Refused,
    /// The serving side found no conversation store it can read.
    NothingToSearch,
    /// `show`: no such conversation, or not one the caller may see.
    NotFound,
    /// The serving side cannot work, for example because of its config.
    Broken,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub code: Code,
    pub message: String,
    /// What was found on the way, such as a folder that cannot be read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Warning>,
}

impl Failure {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), warnings: vec![] }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchAnswer {
    pub conversations: Vec<Found>,
    pub searched: Coverage,
}

/// What was read, so that "nothing found" can be trusted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    pub conversations: u64,
    pub messages: u64,
    pub sources: Vec<SourceCount>,
    /// True when the time limit ended the search early, or when a serving side with rules that
    /// need every text could not read a database.
    pub incomplete: bool,
    /// Left out by a folder rule of the serving side.
    pub outside_folder: u64,
    pub unknown_folder: u64,
    /// The serving side does not tell how much it searched and left out, or that
    /// something could not be read. The numbers are then 0.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub totals_withheld: bool,
    /// With an exclusion list: all conversations that were left out, wholly or
    /// in part, without those that only their tool text hides. `outside_folder` and
    /// `unknown_folder` are then 0. It is the same for every request, because a number that
    /// follows the query would tell what is hidden.
    #[serde(default)]
    pub excluded: u64,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceCount {
    pub source: String,
    pub conversations: u64,
    pub messages: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Found {
    /// `source:id`, for `threadgrep show`.
    #[serde(rename = "ref")]
    pub reference: String,
    pub source: String,
    pub title: String,
    pub folder: Option<String>,
    pub archived: bool,
    pub subagent: bool,
    pub score: f64,
    pub link: Option<String>,
    pub resume: Option<Resume>,
    /// The compressed file that must be unpacked before `resume` works.
    /// Only its ending, such as `.zst`, when that computer has restrictions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpack: Option<String>,
    /// Marks the first message. Some tools give the same id to different
    /// conversations, and this tells them apart.
    #[serde(default)]
    pub mark: String,
    /// The same conversation in other sources, as `source:id`.
    pub also: Vec<String>,
    pub hits: Vec<Hit>,
    /// Matching messages that are not listed in `hits`.
    pub more: u64,
    /// The file or database of this record. It never leaves this computer.
    #[serde(skip)]
    pub file: std::path::PathBuf,
    /// The time of the newest message and the number of the source, for the order.
    #[serde(skip)]
    pub newest: (i64, usize),
    /// Marks of the texts in it that a person seems to have typed. Another tool can know more.
    #[serde(skip)]
    pub typed: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    /// `source:id@message`, for `threadgrep show`.
    #[serde(rename = "ref")]
    pub reference: String,
    pub time: Option<String>,
    pub role: Role,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShowAnswer {
    #[serde(rename = "ref")]
    pub reference: String,
    pub source: String,
    pub title: String,
    pub folder: Option<String>,
    pub archived: bool,
    pub subagent: bool,
    pub link: Option<String>,
    pub resume: Option<Resume>,
    /// The compressed file that must be unpacked before `resume` works.
    /// Only its ending, such as `.zst`, when that computer has restrictions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpack: Option<String>,
    pub messages: Vec<Shown>,
    /// Messages before and after the ones listed.
    pub earlier: u64,
    pub later: u64,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub message: String,
    pub time: Option<String>,
    pub role: Role,
    pub text: String,
    /// The message that the reference names.
    pub target: bool,
}
