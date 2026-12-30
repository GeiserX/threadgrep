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
    /// The person at this computer asks, so the looser search may look at tool calls and
    /// subagents without being told. It is never in a request.
    #[serde(skip)]
    pub is_own: bool,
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
            is_own: false,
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
    /// What only the looser search found. A caller that does not know the list shows none of
    /// it, and cannot take one of these for a normal result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weak: Vec<Found>,
    pub searched: Coverage,
}

impl SearchAnswer {
    /// All results, with a mark on the weak ones. They come last.
    pub fn marked(self) -> impl Iterator<Item = Found> {
        let mark = |weak| move |f| Found { weak, ..f };
        self.conversations.into_iter().map(mark(false)).chain(self.weak.into_iter().map(mark(true)))
    }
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
    /// What the first search skipped or missed on a host without restrictions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<Warning>,
    /// What went wrong only in the second, looser search. Nothing of it touches the normal
    /// results, so who does not want weak ones need not know it.
    #[serde(default, skip_serializing_if = "WeakCoverage::is_whole")]
    pub weak: WeakCoverage,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WeakCoverage {
    /// True when weak results can be missing.
    pub incomplete: bool,
    pub warnings: Vec<Warning>,
}

impl WeakCoverage {
    fn is_whole(&self) -> bool {
        *self == Self::default()
    }

    /// There was no room for the weak results.
    pub fn full() -> Self {
        let message = "too many messages match loosely, so weak results are missing. Use rarer words or fewer wordings";
        let warning = Warning { source: "search".into(), message: message.into(), count: 1, example: None };
        Self { incomplete: true, warnings: vec![warning] }
    }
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
    /// Only the looser search found it, so it can be about something else. The side that
    /// shows it sets this, see [`SearchAnswer::weak`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub weak: bool,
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
    /// The same with the conversation that started it, for a subagent whose id is not unique.
    /// An older version knows only `mark`, so two records are compared by this when both have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_mark: Option<String>,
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
    /// The score with a fixed number of messages in place of the real one. With rules, only
    /// this one is known, so it decides whether to search again.
    #[serde(skip)]
    pub usual_score: f64,
    /// The subagent that said what `hits` shows, when this is the conversation that started it.
    #[serde(skip)]
    pub spoken_by: Option<Speaker>,
    /// The number of the round of a search with rules that found it.
    #[serde(skip)]
    pub round: usize,
    /// Marks of the texts in it that a person must have typed. Another tool can know more.
    #[serde(skip)]
    pub typed: Vec<u64>,
}

/// A subagent whose text is shown under the conversation that started it. What may be shown can
/// change during a request, so a last look at a result has to ask about this one too.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Speaker {
    /// Its name in the references of the hits.
    pub reference: String,
    /// Every name that it has, its own first.
    pub names: Vec<String>,
    pub file: std::path::PathBuf,
    /// Marks of its texts, as in [`Found::typed`].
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
    /// A subagent of this conversation said it. The reference names the subagent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagent: bool,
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
