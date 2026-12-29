//! What every source is turned into.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    /// Injected instructions, notices and other text that nobody typed.
    System,
    /// Tool input and output.
    Tool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// Names the message inside its conversation: the line number in a text
    /// file, the row's own id in a database.
    pub key: String,
    pub time: Option<i64>,
    pub role: Role,
    /// Left out unless the caller asks for hidden text.
    pub hidden: bool,
    /// What a tool gave back, and not how it was called. Only set by the sources that tell
    /// the two apart.
    pub output: bool,
    /// Said inside a subagent that is recorded in its parent's file.
    pub sidechain: bool,
    pub text: String,
}

impl Message {
    pub fn new(key: impl ToString, time: Option<i64>, role: Role, text: impl Into<String>) -> Self {
        Self { key: key.to_string(), time, role, hidden: false, output: false, sidechain: false, text: text.into() }
    }

    pub fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    /// Hidden text that a tool gave back.
    pub fn output(mut self) -> Self {
        self.output = true;
        self.hidden()
    }
}

/// A command that continues a conversation in its own tool.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resume {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub argv: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Conversation {
    pub source: String,
    pub id: String,
    /// A title the tool or its user gave. Leave it empty when there is none:
    /// the first message is then shown as the title, and is not searched twice.
    pub title: Option<String>,
    /// Titles that it had before, and those that are not shown. The exclusion
    /// list of `serve` looks at them.
    pub titles: Vec<String>,
    /// Every working folder the conversation recorded, the first one first.
    pub folders: Vec<String>,
    /// Nobody knows in which of these folders it ran, so none is shown. The rules look at
    /// all of them.
    pub no_folder: bool,
    /// It recorded one more folder, and nobody knows which one.
    pub lost_folder: bool,
    pub archived: bool,
    /// Another database knows more about it, such as that it is archived, and that one
    /// cannot be read.
    pub is_unsure: bool,
    pub subagent: bool,
    /// Another program started it, although a person can have typed in it.
    pub driven: bool,
    /// The accounts that it ran on, when the tool records them.
    pub logins: Vec<String>,
    /// The conversation that started this one, as `source:id`.
    pub parent: Option<String>,
    /// Other names of the same conversation, as `source:id`.
    pub aliases: Vec<String>,
    /// Other conversations that this one was copied from or belongs to, as
    /// `source:id`. The exclusion list of `serve` hides all of them together.
    pub family: Vec<String>,
    /// It is never shown: deleted, or without a message. Only [`Ask::every`]
    /// gives such a conversation.
    ///
    /// [`Ask::every`]: crate::sources::Ask::every
    pub gone: bool,
    /// The tool cannot continue this one by its id.
    pub no_resume: bool,
    /// More values for the link and resume templates.
    pub vars: BTreeMap<&'static str, String>,
    pub messages: Vec<Message>,
}

impl Conversation {
    pub fn new(source: impl Into<String>, id: impl Into<String>) -> Self {
        Self { source: source.into(), id: id.into(), ..Self::default() }
    }

    pub fn key(&self) -> String {
        format!("{}:{}", self.source, self.id)
    }

    /// Records another conversation of the same source that this one was copied
    /// from or belongs to.
    pub fn relate(&mut self, id: &str) {
        let is = |name: &String| {
            name.strip_prefix(self.source.as_str()).and_then(|n| n.strip_prefix(':')).is_some_and(|n| n == id)
        };
        // Every record of a file can name the same one.
        if !id.is_empty() && id != self.id && !self.family.last().is_some_and(is) && !self.family.iter().any(is) {
            self.family.push(format!("{}:{id}", self.source));
        }
    }

    /// Gives it another title and remembers the one before.
    pub fn retitle(&mut self, title: Option<String>) {
        self.titles.extend(std::mem::replace(&mut self.title, title));
    }

    /// The folders for a rule. Empty when one of them is not known, because a rule cannot
    /// allow that one.
    pub fn sure_folders(&self) -> &[String] {
        if self.lost_folder { &[] } else { &self.folders }
    }

    /// Records a working folder once.
    pub fn add_folder(&mut self, folder: &str) {
        if !folder.is_empty() && !self.folders.iter().any(|f| f == folder) {
            self.folders.push(folder.to_owned());
        }
    }
}
