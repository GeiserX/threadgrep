//! Gemini CLI: one file per session, JSON until April 2026 and JSONL since.
//!
//! Source, all below `packages/core/src` in
//! <https://github.com/google-gemini/gemini-cli>:
//! - `services/chatRecordingService.ts`, `services/chatRecordingTypes.ts`: the
//!   session files `tmp/<project>/chats/session-<time>-<id>.json` or `.jsonl`,
//!   and `chats/<parent id>/<id>.jsonl` for subagents.
//! - `core/logger.ts`: `tmp/<project>/logs.json`, the typed messages of every
//!   session, and `checkpoint-<tag>.json`, what `/chat save` writes.
//! - `config/storage.ts`, `config/projectRegistry.ts`, `utils/paths.ts`: the
//!   folders. `<project>` is the SHA-256 of the working folder, or since
//!   February 2026 a short name listed in `projects.json` and `.project_root`.
//! - `packages/cli/src/config/config.ts` and `utils/sessionUtils.ts` beside it:
//!   `--resume` takes a number, `latest` or the full id. `--help` does not name
//!   the id, but the error for an unknown session does.
//!
//! Qwen Code began as a fork and wrote the same files, so `qwen.rs` uses the
//! readers here too.

use super::{Adapter, Ask, Named, Place, Unit, copies, file_part, is_compressed, names_in, records, stem};
use crate::context::{Ctx, Env};
use crate::exclude::Spot;
use crate::injected;
use crate::json::{self, Raw};
use crate::lines::{self, Guard};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub struct Gemini;

const ID: &str = "gemini";

/// What differs between Gemini CLI and its fork.
pub(super) struct Family {
    pub id: &'static str,
    /// Further places to look for the names of working folders.
    pub homes: Vec<PathBuf>,
    /// Working folders that only this tool knows of.
    pub folders: fn(&Path, &mut bool) -> Vec<String>,
    /// True when the session has a file elsewhere, so that the bare list of
    /// typed messages is not needed.
    pub recorded: fn(home: &Path, folder: &str, id: &str) -> bool,
}

/// A line of a session file, a whole session, a message or a change to one of
/// them. The writer tells them apart by the fields that are present.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(borrow)]
    id: Raw<'a>,
    #[serde(borrow, rename = "type")]
    speaker: Raw<'a>,
    #[serde(borrow)]
    timestamp: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    display_content: Raw<'a>,
    #[serde(borrow)]
    tool_calls: Raw<'a>,
    #[serde(borrow)]
    thoughts: Raw<'a>,
    #[serde(borrow)]
    session_id: Raw<'a>,
    #[serde(borrow)]
    project_hash: Raw<'a>,
    #[serde(borrow)]
    messages: Raw<'a>,
    #[serde(borrow)]
    summary: Raw<'a>,
    #[serde(borrow)]
    directories: Raw<'a>,
    #[serde(borrow)]
    kind: Raw<'a>,
    #[serde(borrow)]
    subagent_metadata: Raw<'a>,
    #[serde(borrow)]
    parent_session_id: Raw<'a>,
    #[serde(borrow, rename = "$set")]
    set: Raw<'a>,
    #[serde(borrow, rename = "$patch")]
    patch: Raw<'a>,
    #[serde(borrow)]
    updates: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part<'a> {
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    thought: Raw<'a>,
    #[serde(borrow)]
    function_call: Raw<'a>,
    #[serde(borrow)]
    function_response: Raw<'a>,
}

#[derive(Deserialize)]
struct ToolCall<'a> {
    #[serde(borrow)]
    args: Raw<'a>,
    #[serde(borrow)]
    result: Raw<'a>,
}

#[derive(Deserialize)]
struct Thought<'a> {
    #[serde(borrow)]
    subject: Raw<'a>,
    #[serde(borrow)]
    description: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogEntry<'a> {
    #[serde(borrow)]
    session_id: Raw<'a>,
    #[serde(borrow)]
    message_id: Raw<'a>,
    #[serde(borrow, rename = "type")]
    speaker: Raw<'a>,
    #[serde(borrow)]
    message: Raw<'a>,
    #[serde(borrow)]
    timestamp: Raw<'a>,
}

#[derive(Deserialize)]
struct Turn<'a> {
    #[serde(borrow)]
    role: Raw<'a>,
    #[serde(borrow)]
    parts: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    history: Raw<'a>,
}

impl Adapter for Gemini {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Gemini CLI"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        // The variable replaces the home folder, not the folder inside it.
        let homes = [Some(env.home.clone()), env.var("GEMINI_CLI_HOME").map(|v| env.expand(v))];
        // Inside the macOS sandbox the tool writes below `.cache`.
        homes.iter().flatten().flat_map(|h| [h.join(".gemini"), h.join(".cache/.gemini")]).collect()
    }

    fn files(&self) -> Vec<String> {
        [
            "tmp/*/chats/session-*.json",
            "tmp/*/chats/session-*.jsonl",
            "tmp/*/chats/*/*.json",
            "tmp/*/chats/*/*.jsonl",
            "tmp/*/logs.json",
            "tmp/*/checkpoint*.json",
        ]
        .map(String::from)
        .to_vec()
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        let mut out = archive_patterns();
        out.extend(["", ".zst", ".gz"].map(|end| format!("**/chats/*/*.json{end}")));
        Some(out)
    }

    // There is no `root_variable`: GEMINI_CLI_HOME names the parent of a root.

    fn resume(&self) -> Option<&str> {
        Some("gemini --resume {id}")
    }

    fn beside(&self, unit: &Unit, id: &str, ctx: &Ctx) -> Vec<PathBuf> {
        beside(unit, id, ctx)
    }

    fn is_one_state(&self, unit: &Unit) -> bool {
        stem(&unit.path) != LOGS
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        may_hold(unit, id)
    }

    fn named(&self, unit: &Unit) -> Option<Named> {
        named(unit)
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let family =
            Family { id: ID, homes: self.default_roots(&ctx.env), folders: |_, _| vec![], recorded: |_, _, _| false };
        read(&family, unit, ask, ctx, sink);
    }
}

pub(super) fn archive_patterns() -> Vec<String> {
    let mut out = Vec::new();
    for end in ["", ".zst", ".gz"] {
        out.extend(
            ["**/*.jsonl", "**/session-*.json", "**/logs.json", "**/checkpoint*.json"].map(|p| format!("{p}{end}")),
        );
    }
    out
}

/// Whether the session that this folder belongs to is checked with the same family.
/// Its file has the first part of the id in its name.
fn has_session(folder: &Path, ctx: &Ctx) -> bool {
    let id = folder.file_name().unwrap_or_default().to_string_lossy();
    let start: String = id.chars().take(8).collect();
    ctx.checked.iter().any(|p| p.parent() == folder.parent() && stem(p).ends_with(&format!("-{start}")))
}

/// The subagents of a session are in a folder with its whole id. The lists of typed
/// messages and the saved states have no folder.
pub(super) fn beside(unit: &Unit, id: &str, ctx: &Ctx) -> Vec<PathBuf> {
    let name = stem(&unit.path);
    if name == LOGS || name.starts_with("checkpoint") {
        return vec![];
    }
    let mut out = vec![unit.path.with_file_name(&name), unit.path.with_file_name(file_part(id))];
    // Without its session, nobody else checks what lies beside a subagent.
    let session = unit.path.parent().filter(|f| f.parent().is_some_and(|p| p.ends_with("chats")));
    out.extend(session.filter(|s| !has_session(s, ctx)).map(Path::to_owned));
    out
}

/// The name of a session file ends with the first eight characters of the id.
pub(super) fn may_hold(unit: &Unit, id: &str) -> bool {
    let name = stem(&unit.path);
    if unit.place == Place::Archive || name == LOGS {
        return true;
    }
    if name.starts_with("checkpoint") {
        return id.starts_with(&format!("{}-", name.replace('@', "_")));
    }
    let safe = file_part(id);
    name == safe || name == id || name.starts_with("session-") && name.ends_with(&short_ending(&safe))
}

/// What the name of a file tells of the session in it. A list has several.
pub(super) fn named(unit: &Unit) -> Option<Named> {
    let name = stem(&unit.path);
    if name == LOGS {
        return None;
    }
    if name.starts_with("checkpoint") {
        // The project follows.
        return Some(Named::start(&name.replace('@', "_"), "-"));
    }
    Some(if name.starts_with("session-") { Named::Short(name) } else { Named::Safe(name) })
}

fn short_ending(safe: &str) -> String {
    format!("-{}", safe.chars().take(8).collect::<String>())
}

pub(super) fn read(family: &Family, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
    let name = stem(&unit.path);
    if name == LOGS {
        logs(family, unit, ctx, sink);
    } else if name.starts_with("checkpoint") {
        checkpoint(family, unit, ask, ctx, sink);
    } else {
        session(family, unit, ask, ctx, sink);
    }
}

#[derive(Default)]
struct Session {
    id: Option<String>,
    hash: Option<String>,
    title: Option<String>,
    titles: Vec<String>,
    directories: Vec<String>,
    subagent: bool,
    parent: Option<String>,
    entries: Vec<Entry>,
    /// Where the entry with this id is.
    places: HashMap<String, usize>,
    last_typed: String,
}

struct Entry {
    speaker: String,
    messages: Vec<Message>,
}

impl Entry {
    fn is_visible(&self) -> bool {
        self.messages.iter().any(|m| !m.hidden)
    }
}

fn session(family: &Family, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
    let mut s = Session::default();
    if is_json(&unit.path) {
        let Some(text) = whole(family.id, unit, ctx) else { return };
        ctx.hear(&text, Spot::Whole);
        ctx.done(&unit.path);
        let Ok(r) = serde_json::from_str::<Record>(&text) else {
            return ctx.warn(family.id, "a file is not valid JSON and was skipped", Some(&unit.path));
        };
        if r.session_id.is_none() || r.messages.is_none() {
            return ctx.warn(family.id, "a file has an unknown shape and was skipped", Some(&unit.path));
        }
        s.apply(&r, 1, ask);
    } else {
        records(family.id, unit, ctx, |number, line| {
            s.apply(&serde_json::from_str(line).ok()?, number, ask);
            Some(())
        });
    }
    if s.id.is_none() && ctx.lost().unit {
        // The first line also tells which session started this one.
        ctx.lose_source(family.id);
    }
    let name = stem(&unit.path);
    // A subagent lies in a folder named after the session that started it.
    // Before that, its file carried the id of that session as its own.
    let above = unit.path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
    let nested = above.filter(|n| n != "chats" && !name.starts_with("session-"));
    let own = s.id.unwrap_or_else(|| name.clone());
    let subagent = s.subagent || nested.is_some();
    if subagent && !ask.subagents {
        return;
    }
    let (id, parent) = match (subagent, &nested) {
        (false, _) => (own, None),
        (true, Some(folder)) => (own, Some(s.parent.unwrap_or_else(|| folder.clone()))),
        (true, None) => (name, Some(s.parent.unwrap_or(own))),
    };
    let mut c = Conversation::new(family.id, id);
    c.title = s.title;
    c.titles = s.titles;
    c.subagent = subagent;
    c.parent = parent.map(|p| format!("{}:{p}", family.id));
    // The record can name another subagent, whose file is gone.
    nested.iter().for_each(|session| c.relate(session));
    let project = project(unit);
    let folders = project.map(|p| folders(family, p, s.hash.as_deref(), ctx)).unwrap_or_default();
    folders.iter().for_each(|f| c.add_folder(f));
    s.directories.iter().for_each(|d| c.add_folder(d));
    c.lost_folder = is_unexplained(project, s.hash.as_deref(), &c.folders);
    c.messages = s.entries.into_iter().flat_map(|e| e.messages).collect();
    sink(c);
}

impl Session {
    fn apply(&mut self, r: &Record, number: u64, ask: &Ask) {
        let inner = |raw: Raw<'_>, f: &mut dyn FnMut(&Record)| {
            if let Some(r) = raw.and_then(|v| serde_json::from_str::<Record>(v.get()).ok()) {
                f(&r);
            }
        };
        if r.patch.is_some() {
            return inner(r.patch, &mut |p| {
                self.patch(p, ask);
                json::list(p.updates).into_iter().for_each(|u| inner(Some(u), &mut |u| self.patch(u, ask)));
            });
        }
        if let Some(id) = json::string(r.id) {
            return self.entry(id, r, ask);
        }
        // `$rewindTo` and removed messages are not applied: the person said
        // them, and compaction removes messages the same way.
        inner(r.set, &mut |set| self.about(set, number, ask));
        self.about(r, number, ask);
    }

    /// The first line, a later change to it, or a whole session.
    fn about(&mut self, r: &Record, number: u64, ask: &Ask) {
        self.id = json::string(r.session_id).filter(|i| !i.is_empty()).or(self.id.take());
        self.hash = json::string(r.project_hash).or(self.hash.take());
        if let Some(title) = json::string(r.summary).filter(|t| !t.trim().is_empty()) {
            self.titles.extend(self.title.replace(title));
        }
        self.directories.extend(json::list(r.directories).into_iter().filter_map(|d| json::string(Some(d))));
        self.subagent |= json::cow(r.kind).is_some_and(|k| k == "subagent");
        if let Some(meta) = r.subagent_metadata.and_then(|m| serde_json::from_str::<Record>(m.get()).ok()) {
            let parent = json::string(meta.parent_session_id).filter(|p| !p.trim().is_empty());
            self.parent = parent.or(self.parent.take());
        }
        for (i, m) in json::list(r.messages).into_iter().enumerate() {
            if let Ok(m) = serde_json::from_str::<Record>(m.get()) {
                self.entry(json::string(m.id).unwrap_or_else(|| format!("{number}.{}", i + 1)), &m, ask);
            }
        }
    }

    /// A message is written again when tool calls are added to it.
    fn entry(&mut self, id: String, r: &Record, ask: &Ask) {
        let speaker = json::string(r.speaker).unwrap_or_default();
        let mut entry = Entry { messages: messages(&id, &speaker, r, ask), speaker };
        if let Some(at) = self.places.get(&id) {
            // A later copy can lack text that was dropped to save space, and have the
            // result of a tool that came since.
            let old = &mut self.entries[*at];
            if entry.is_visible() || !old.is_visible() {
                *old = entry;
            } else {
                let is_new = |m: &Message| !old.messages.iter().any(|o| o.hidden && o.text == m.text);
                let new: Vec<_> = entry.messages.into_iter().filter(is_new).collect();
                old.messages.extend(new);
            }
            return;
        }
        if entry.speaker == "user"
            && let Some(typed) = entry.messages.iter().find(|m| !m.hidden).map(|m| m.text.clone())
        {
            // When the tool sends something on its own in the same turn, it
            // stores the person's last message beside it once more. What was sent is
            // then something else.
            let sent = || self::typed(&Said::new(r.content, true).text);
            if r.display_content.is_some() && typed == self.last_typed && sent().as_ref() != Some(&typed) {
                entry.messages.retain(|m| m.hidden);
            }
            self.last_typed = typed;
        }
        self.places.insert(id, self.entries.len());
        self.entries.push(entry);
    }

    /// Most patches shorten a text, so only a message without one takes it.
    fn patch(&mut self, r: &Record, ask: &Ask) {
        let Some(id) = json::string(r.id) else { return };
        let Some(entry) = self.places.get(&id).map(|at| &mut self.entries[*at]) else { return };
        if r.content.is_some() && !entry.is_visible() {
            let time = entry.messages.first().and_then(|m| m.time);
            let mut new = messages(&id, &entry.speaker, r, ask);
            new.iter_mut().for_each(|m| m.time = time);
            entry.messages.extend(new.into_iter().filter(|m| !m.hidden));
        }
    }
}

fn messages(key: &str, speaker: &str, r: &Record, ask: &Ask) -> Vec<Message> {
    let when = json::time(r.timestamp);
    let mut out = Vec::new();
    let said = Said::new(r.content, speaker == "user");
    match speaker {
        "user" => {
            let shown = r.display_content.map(|d| Said::new(Some(d), false).text);
            user(key, when, &said, shown.as_deref(), ask, &mut out);
        }
        "gemini" | "qwen" => {
            assistant(key, when, &said.text, ask, &mut out);
            if ask.hidden {
                for t in json::list(r.thoughts) {
                    let Ok(t) = serde_json::from_str::<Thought>(t.get()) else { continue };
                    let words: Vec<_> = [t.subject, t.description].into_iter().filter_map(json::string).collect();
                    out.push(Message::new(key, when, Role::Assistant, words.join("\n")).hidden());
                }
                for call in json::list(r.tool_calls) {
                    let Ok(call) = serde_json::from_str::<ToolCall>(call.get()) else { continue };
                    let args = call.args.map(|a| a.get().to_owned());
                    let result = Said::new(call.result, false);
                    let text = Some(result.text).filter(|t| !t.is_empty());
                    out.extend(args.map(|t| Message::new(key, when, Role::Tool, t).hidden()));
                    let output = result.results.into_iter().chain(text);
                    out.extend(output.map(|t| Message::new(key, when, Role::Tool, t).output()));
                }
            }
        }
        _ if ask.hidden && !said.text.trim().is_empty() => {
            out.push(Message::new(key, when, Role::System, said.text.as_str()).hidden());
        }
        _ => {}
    }
    if ask.hidden {
        // The calls are also in `toolCalls`, unless the record comes from the
        // history that was sent to the model.
        let calls = if r.tool_calls.is_some() { vec![] } else { said.calls };
        said.thoughts.into_iter().for_each(|t| out.push(Message::new(key, when, Role::Assistant, t).hidden()));
        calls.into_iter().for_each(|t| out.push(Message::new(key, when, Role::Tool, t).hidden()));
        said.results.into_iter().for_each(|t| out.push(Message::new(key, when, Role::Tool, t).output()));
    }
    out
}

/// The content of a message in the form of the Gemini API: a string, a part or
/// a list of both.
#[derive(Default)]
pub(super) struct Said {
    pub text: String,
    /// Parts of a user message that a tool wrote.
    pub notes: Vec<String>,
    pub thoughts: Vec<String>,
    pub calls: Vec<String>,
    pub results: Vec<String>,
}

impl Said {
    pub fn new(content: Raw, by_user: bool) -> Self {
        let mut out = Self::default();
        let Some(raw) = content else { return out };
        if raw.get().starts_with('[') {
            json::list(content).into_iter().for_each(|p| out.add(p, by_user));
        } else {
            out.add(raw, by_user);
        }
        out
    }

    fn add_text(&mut self, text: &str, by_user: bool) {
        if by_user && (injected::is_injected(text) || is_own_prompt(text)) {
            self.notes.push(text.to_owned());
        } else {
            self.text.push_str(text);
        }
    }

    fn add(&mut self, part: &RawValue, by_user: bool) {
        if let Some(text) = json::cow(Some(part)) {
            return self.add_text(&text, by_user);
        }
        let Ok(part) = serde_json::from_str::<Part>(part.get()) else { return };
        if let Some(call) = part.function_call {
            self.calls.push(call.get().to_owned());
        }
        if let Some(result) = part.function_response {
            self.results.push(output(result));
        }
        let text = json::cow(part.text).unwrap_or_default();
        if part.thought.is_some_and(|t| t.get() != "false") {
            // The mark is `true`, or in old versions the thought itself.
            let thought = if text.is_empty() { json::cow(part.thought).unwrap_or_default() } else { text };
            if !thought.trim().is_empty() {
                self.thoughts.push(thought.into_owned());
            }
        } else {
            self.add_text(&text, by_user);
        }
    }
}

/// The text a tool returned, or the whole record when it has another shape.
fn output(result: &RawValue) -> String {
    let value: Option<Value> = json::value(Some(result));
    let text = value.as_ref().and_then(|v| {
        let response = v.get("response")?;
        ["output", "error", "content"].iter().find_map(|k| response.get(k)?.as_str())
    });
    text.map_or_else(|| result.get().to_owned(), str::to_owned)
}

/// `shown` is what the tool shows as the person's words, when that is not all
/// of the text that it sent.
pub(super) fn user(key: &str, when: Option<i64>, said: &Said, shown: Option<&str>, ask: &Ask, out: &mut Vec<Message>) {
    let full = said.text.trim();
    // What the tool sends on its own can carry the person's last words along.
    let own = full.is_empty() && !said.notes.is_empty();
    let typed = if own { None } else { typed(shown.unwrap_or(full)) };
    let rest = !full.is_empty() && typed.as_deref() != Some(full);
    out.extend(typed.map(|t| Message::new(key, when, Role::User, t)));
    if ask.hidden {
        let texts = said.notes.iter().map(String::as_str).chain(rest.then_some(full));
        out.extend(texts.map(|t| Message::new(key, when, Role::System, t).hidden()));
    }
}

pub(super) fn assistant(key: &str, when: Option<i64>, text: &str, ask: &Ask, out: &mut Vec<Message>) {
    /// Put in to keep the turns in order. The model never said them.
    const FILLERS: [&str; 5] = [
        "Got it. Thanks for the context!",
        "Got it. Thanks for the additional context!",
        "[The previous response was interrupted before it completed.]",
        "[Continuing from previous AI thoughts...]",
        "Binary content received. Proceeding with analysis.",
    ];
    if FILLERS.contains(&text.trim()) {
        if ask.hidden {
            out.push(Message::new(key, when, Role::System, text).hidden());
        }
    } else if !text.trim().is_empty() {
        out.push(Message::new(key, when, Role::Assistant, text));
    }
}

/// Texts that the tool sends in the user's name, without any mark.
fn is_own_prompt(text: &str) -> bool {
    const STARTS: [&str; 8] = [
        "This is the Gemini CLI. We are setting up the context for our chat.",
        "This is the Qwen Code. We are setting up the context for our chat.",
        "Here is the user's editor context as a JSON object. This is for your information only.",
        "Here is a summary of changes in the user's editor context, in JSON format.",
        "System: Potential loop detected. Details:",
        // Summaries that replace the history, old and new.
        "<state_snapshot>",
        "<scratchpad>",
        "{\"active_tasks\":",
    ];
    let text = text.trim();
    matches!(text, "Please continue." | "[Continuing from previous AI thoughts...]")
        || text.ends_with("</state_snapshot>")
        || STARTS.iter().any(|s| text.starts_with(s))
}

/// What the person typed, without the files and notes added to it.
fn typed(text: &str) -> Option<String> {
    const FILES: &str = "\n--- Content from ";
    const FILES_END: &str = "--- End of content ---";
    let mut text = text.to_owned();
    for (open, close) in [("<hook_context>", "</hook_context>"), ("<system_note>", "</system_note>")] {
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.find(open)
            && let Some(end) = rest[at..].find(close)
        {
            out.push_str(&rest[..at]);
            rest = &rest[at + end + close.len()..];
        }
        if rest.len() < text.len() {
            text = out + rest;
        }
    }
    if let Some(at) = text.find(FILES) {
        // An added file can hold the end mark too, so the last one counts.
        let end = text[at..].rfind(FILES_END).map_or(text.len(), |end| at + end + FILES_END.len());
        text.replace_range(at..end, "");
    }
    injected::typed(&text).map(|t| t.trim().to_owned())
}

/// The name of the list that `logs` reads.
pub(super) const LOGS: &str = "logs";

/// The sessions that the plain list has, for a compressed one beside it.
fn in_plain_list(unit: &Unit, ctx: &Ctx) -> HashSet<String> {
    let path = super::plain(&unit.path);
    // The plain name can be a link that leads back to the compressed file.
    let is_same = path.canonicalize().is_ok_and(|real| real == unit.path);
    let bytes = if is_same { None } else { read_capped(&path, ctx.max_line, ctx.guard()).ok().flatten() };
    let list =
        bytes.and_then(|b| serde_json::from_str::<Vec<serde_json::Value>>(&json::text_of(b)).ok()).unwrap_or_default();
    list.iter().filter_map(|entry| Some(entry.get("sessionId")?.as_str()?.to_owned())).collect()
}

/// The list of everything typed in a project. Old versions kept nothing else,
/// and it outlives sessions that were deleted for their age.
fn logs(family: &Family, unit: &Unit, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
    let Some(text) = whole(family.id, unit, ctx) else { return };
    let Ok(list) = serde_json::from_str::<Vec<&RawValue>>(&text) else {
        return ctx.warn(family.id, "a file is not valid JSON and was skipped", Some(&unit.path));
    };
    let mut sessions: BTreeMap<String, Vec<Message>> = BTreeMap::new();
    let mut bad = 0;
    for (i, entry) in list.iter().enumerate() {
        let entry = serde_json::from_str::<LogEntry>(entry.get()).ok();
        let Some((id, e)) = entry.and_then(|e| Some((json::string(e.session_id)?, e))) else {
            bad += 1;
            continue;
        };
        ctx.hear_about(&id, list[i].get(), Spot::Whole);
        if json::cow(e.speaker).is_some_and(|s| s == "user")
            && let Some(text) = json::cow(e.message).and_then(|t| typed(&t))
        {
            let key = e.message_id.map_or_else(|| format!("line{}", i + 1), |k| k.get().to_owned());
            sessions.entry(id).or_default().push(Message::new(key, json::time(e.timestamp), Role::User, text));
        }
    }
    ctx.warn_many(family.id, "entries are not valid records and were skipped", Some(&unit.path), bad);
    if bad > 0 {
        // They do not say to which session they belong.
        ctx.lose_source(family.id);
    }
    if sessions.is_empty() {
        ctx.leave_out("it has no message of a person, and what it says about a session is checked with it");
    }
    let Some(project) = unit.path.parent() else { return };
    let files: Vec<String> = names_in(family.id, &project.join("chats"), ctx);
    let folders = folders(family, project, None, ctx);
    let newer = in_plain_list(unit, ctx);
    for (id, messages) in sessions {
        let ending = format!("{}.json", short_ending(&file_part(&id)));
        let home = home_of(project);
        let twice = newer.contains(&id)
            || files.iter().any(|f| f.starts_with("session-") && f.contains(&ending))
            || home.is_some_and(|h| folders.iter().any(|f| (family.recorded)(h, f, &id)));
        if twice && ctx.may_leave_out() {
            continue;
        }
        let mut c = Conversation::new(family.id, id);
        c.gone = twice;
        folders.iter().for_each(|f| c.add_folder(f));
        c.lost_folder = is_unexplained(Some(project), None, &folders);
        c.messages = messages;
        c.no_resume = true;
        sink(c);
    }
}

/// A conversation saved under a name with `/chat save`.
fn checkpoint(family: &Family, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
    let Some(text) = whole(family.id, unit, ctx) else { return };
    ctx.hear(&text, Spot::Whole);
    ctx.done(&unit.path);
    let turns = match serde_json::from_str::<&RawValue>(&text) {
        // At first the file was only the list.
        Ok(raw) if raw.get().starts_with('[') => json::list(Some(raw)),
        Ok(raw) => match serde_json::from_str::<Turn>(raw.get()) {
            Ok(Turn { history: Some(h), .. }) if h.get().starts_with('[') => json::list(Some(h)),
            _ => return ctx.warn(family.id, "a file has an unknown shape and was skipped", Some(&unit.path)),
        },
        Err(_) => return ctx.warn(family.id, "a file is not valid JSON and was skipped", Some(&unit.path)),
    };
    let name = stem(&unit.path);
    let folders = unit.path.parent().map(|p| folders(family, p, None, ctx)).unwrap_or_default();
    // The same name can be used in every project. A project that got a short
    // name keeps a copy below its hash, so both get the hash.
    let project = unit.path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
    let project = folders.first().map(|f| sha256(f)).or(project).unwrap_or_default().replace('@', "_");
    let mut c = Conversation::new(family.id, format!("{}-{project}", name.replace('@', "_")));
    c.title = name.strip_prefix("checkpoint-").map(str::to_owned);
    // `/chat resume <name>` opens it, inside the tool.
    c.no_resume = true;
    folders.iter().for_each(|f| c.add_folder(f));
    c.lost_folder = is_unexplained(unit.path.parent(), None, &folders);
    let mut bad = 0;
    for (i, turn) in turns.into_iter().enumerate() {
        let Ok(mut t) = serde_json::from_str::<Turn>(turn.get()) else {
            bad += 1;
            continue;
        };
        if let Some(inner) = t.content.and_then(|c| serde_json::from_str::<Turn>(c.get()).ok()) {
            t = inner;
        }
        let by_user = json::cow(t.role).is_some_and(|r| r == "user");
        let said = Said::new(t.parts, by_user);
        let key = (i + 1).to_string();
        if by_user {
            user(&key, None, &said, None, ask, &mut c.messages);
        } else {
            assistant(&key, None, &said.text, ask, &mut c.messages);
        }
        if ask.hidden {
            let thoughts = said.thoughts.into_iter().map(|t| (Role::Assistant, t));
            let calls = said.calls.into_iter().map(|t| (Role::Tool, t));
            c.messages.extend(thoughts.chain(calls).map(|(role, t)| Message::new(&key, None, role, t).hidden()));
            c.messages.extend(said.results.into_iter().map(|t| Message::new(&key, None, Role::Tool, t).output()));
        }
    }
    ctx.warn_many(family.id, "entries are not valid records and were skipped", Some(&unit.path), bad);
    sink(c);
}

pub(super) fn is_json(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = name.strip_suffix(".zst").or_else(|| name.strip_suffix(".gz")).unwrap_or(&name);
    name.ends_with(".json")
}

/// Reads a file that has to be parsed in one piece.
fn whole(source: &str, unit: &Unit, ctx: &Ctx) -> Option<String> {
    match read_capped(&unit.path, ctx.max_line, ctx.guard()) {
        Ok(Some(bytes)) => Some(text_of(bytes)),
        Ok(None) => {
            ctx.warn(source, "a file is larger than limits.line_mb and was skipped", Some(&unit.path));
            None
        }
        Err(e) => {
            ctx.warn(source, format!("a file cannot be read: {}", lines::why(&e)), Some(&unit.path));
            None
        }
    }
}

pub(super) fn text_of(bytes: Vec<u8>) -> String {
    json::text_of(bytes)
}

/// `None` when the file is larger than the cap.
pub(super) fn read_capped(path: &Path, max: usize, guard: Guard) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    lines::open(path, guard)?.take(max as u64 + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() <= max).then_some(bytes))
}

/// The names in a folder. `whole` becomes false when some cannot be read.
pub(super) fn names(folder: &Path, whole: &mut bool) -> Vec<String> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) => {
            *whole &= is_missing(&e);
            return vec![];
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => out.push(entry.file_name().to_string_lossy().into_owned()),
            Err(_) => *whole = false,
        }
    }
    out
}

pub(super) fn is_missing(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
}

/// What the small files beside the sessions may cost.
pub(super) const SMALL: Guard = Guard { deadline: None, max_unpacked: 1 << 30 };

/// `tmp/<project>` of a session file.
fn project(unit: &Unit) -> Option<&Path> {
    unit.path.ancestors().find(|a| a.file_name().is_some_and(|n| n == "chats"))?.parent()
}

/// Whether it can be the hash of a folder. The name of a project is one or a short name.
fn is_hash(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Nobody can turn a hash back. So the name of a project or the hash in its session names an
/// unknown folder when it is the hash of none of these.
fn is_unexplained(project: Option<&Path>, hash: Option<&str>, folders: &[String]) -> bool {
    let name = project.and_then(Path::file_name).and_then(|n| n.to_str());
    name.into_iter().chain(hash).any(|hash| is_hash(hash) && !folders.iter().any(|f| sha256(f) == hash))
}

/// The folder that holds `tmp`.
fn home_of(project: &Path) -> Option<&Path> {
    project.parent()?.parent()
}

/// A working folder that is written down somewhere.
struct Known {
    /// The short name of its project.
    name: Option<String>,
    hash: String,
    folder: String,
}

#[derive(Default)]
struct Folders {
    all: Vec<Known>,
    /// Some place for them could not be read.
    has_gap: bool,
    /// A list is valid and has another shape. It only counts with a rule.
    is_strange: bool,
    /// The projects for which a copy of a file could not be read. It can name another
    /// folder than the one that is known. `None` stands for every project.
    damaged: HashSet<Option<String>>,
}

/// The tool and its folder.
type Home = (&'static str, PathBuf);

thread_local! {
    /// Many session files share a home, and finding its folders takes many reads.
    static KNOWN: RefCell<HashMap<Home, Rc<Folders>>> = RefCell::default();
}

/// The next session reads the lists of folders again.
pub(super) fn forget() {
    KNOWN.with_borrow_mut(HashMap::clear);
}

/// The working folders behind `tmp/<name>`: one, unless a copy of a list names another.
/// A hash cannot be turned back, so it is compared with the hashes of all folders that
/// the tool wrote down.
fn folders(family: &Family, project: &Path, hash: Option<&str>, ctx: &Ctx) -> Vec<String> {
    let (found, is_whole) = look_up(family, project, hash, ctx.doubts_all());
    if !is_whole {
        ctx.warn(family.id, "a list of working folders cannot be read, so a folder is missing", Some(project));
    }
    found
}

/// The folders, and false when something that could not be read can name another one.
fn look_up(family: &Family, project: &Path, hash: Option<&str>, doubts_all: bool) -> (Vec<String>, bool) {
    let (Some(name), Some(home)) = (project.file_name(), home_of(project)) else { return (vec![], true) };
    let name = name.to_string_lossy().into_owned();
    let homes = std::iter::once(home).chain(family.homes.iter().map(PathBuf::as_path));
    let homes: Vec<Rc<Folders>> = homes.map(|home| known(family, home)).collect();
    let near = &homes[0];
    let has_gap = homes.iter().any(|all| all.has_gap || doubts_all && all.is_strange);
    // The hash of a folder that is known is no doubt, whatever a damaged list says.
    let is_sure = if is_hash(&name) {
        !has_gap || homes.iter().flat_map(|all| &all.all).any(|k| k.hash == name)
    } else {
        !(near.damaged.contains(&None) || doubts_all && near.is_strange)
    };
    let is_whole = is_sure && !near.damaged.contains(&Some(name.clone()));
    let of = |is: &dyn Fn(&Known) -> bool, all: &Folders| -> Vec<String> {
        all.all.iter().filter(|k| is(k)).map(|k| k.folder.clone()).collect()
    };
    let mut found = of(&|k| k.name.as_ref() == Some(&name), near);
    // A session can also have the hash of another folder than its project has now.
    homes.iter().for_each(|all| found.extend(of(&|k| k.hash == name || hash == Some(&*k.hash), all)));
    let is_lost = |hash: &str| !homes.iter().flat_map(|all| &all.all).any(|k| k.hash == hash);
    let has_doubt = found.is_empty() || doubts_all && hash.is_some_and(is_lost);
    (found, is_whole && !(has_doubt && has_gap))
}

/// Every copy of a small file, the plain one first, and whether all could be read.
fn texts(path: &Path) -> (Vec<(PathBuf, String)>, bool) {
    let (mut out, mut is_whole) = (Vec::new(), true);
    for path in copies(path) {
        match read_capped(&path, 4 << 20, SMALL) {
            Ok(Some(bytes)) => out.push((path, text_of(bytes))),
            Ok(None) => is_whole = false,
            Err(e) => is_whole &= is_missing(&e),
        }
    }
    (out, is_whole)
}

fn known(family: &Family, home: &Path) -> Rc<Folders> {
    let key = (family.id, home.to_owned());
    if let Some(found) = KNOWN.with_borrow(|k| k.get(&key).cloned()) {
        return found;
    }
    let mut out = Folders::default();
    let mut found: Vec<(Option<String>, String)> = Vec::new();
    let mut is_whole = true;
    for place in ["tmp", "history"] {
        for name in names(&home.join(place), &mut is_whole) {
            let (all, is_read) = texts(&home.join(place).join(&name).join(".project_root"));
            found.extend(all.into_iter().map(|(_, folder)| (Some(name.clone()), folder.trim().to_owned())));
            if !is_read {
                out.has_gap = true;
                out.damaged.insert(Some(name));
            }
        }
    }
    let mut objects = |file: &str, may_have_comments: bool| {
        let (all, mut is_whole) = texts(&home.join(file));
        let mut maps = Vec::new();
        for (path, text) in all {
            match serde_json::from_str(&text) {
                Ok(Value::Object(map)) => maps.push(map),
                _ => {
                    out.has_gap = true;
                    // The tool allows comments in it, and a person can write some.
                    is_whole &= may_have_comments && !is_compressed(&path);
                }
            }
        }
        if !is_whole {
            out.has_gap = true;
            out.damaged.insert(None);
        }
        maps
    };
    let mut is_strange = false;
    for mut map in objects("projects.json", false) {
        match map.remove("projects") {
            Some(Value::Object(map)) => {
                is_strange |= map.values().any(|name| !name.is_string());
                found.extend(map.into_iter().map(|(folder, name)| (name.as_str().map(str::to_owned), folder)));
            }
            None if map.is_empty() => {}
            _ => is_strange = true,
        }
    }
    let trusted = objects("trustedFolders.json", true);
    found.extend(trusted.into_iter().flatten().map(|(folder, _)| (None, folder)));
    found.extend((family.folders)(home, &mut is_whole).into_iter().map(|f| (None, f)));
    found.retain(|(_, folder)| !folder.is_empty());
    out.has_gap |= !is_whole;
    out.is_strange = is_strange;
    out.all = found.into_iter().map(|(name, folder)| Known { name, hash: sha256(&folder), folder }).collect();
    let all = Rc::new(out);
    KNOWN.with_borrow_mut(|k| k.insert(key, all.clone()));
    all
}

/// SHA-256 as hex text. Only used to compare names, never for security.
pub(super) fn sha256(text: &str) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut data = text.as_bytes().to_vec();
    let bits = data.len() as u64 * 8;
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend(bits.to_be_bytes());
    for block in data.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let (a, b) = (w[i - 15], w[i - 2]);
            let s0 = a.rotate_right(7) ^ a.rotate_right(18) ^ a >> 3;
            let s1 = b.rotate_right(17) ^ b.rotate_right(19) ^ b >> 10;
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (k, w) in K.iter().zip(w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = h.wrapping_add(s1).wrapping_add(e & f ^ !e & g).wrapping_add(*k).wrapping_add(w);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add(a & b ^ a & c ^ b & c);
            (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (all, new) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *all = all.wrapping_add(new);
        }
    }
    state.iter().map(|w| format!("{w:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::super::testing::{read_files, read_root, survives_damage, visible};
    use super::*;

    const ID1: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
    const FILE: &str = "tmp/garden/chats/session-2026-05-01T10-00-11111111.jsonl";
    const OLD: &str = "tmp/garden/chats/session-2025-10-01T10-00-11111111.json";

    fn all() -> Ask {
        Ask { hidden: true, subagents: true, ..Ask::default() }
    }

    fn jsonl(lines: &[&str]) -> Vec<u8> {
        let head =
            format!(r#"{{"sessionId":"{ID1}","projectHash":"x","startTime":"2026-05-01T10:00:00Z","kind":"main"}}"#);
        format!("{head}\n{}\n", lines.join("\n")).into_bytes()
    }

    const TURN: [&str; 2] = [
        r#"{"id":"u1","timestamp":"2026-05-01T10:00:01Z","type":"user","content":[{"text":"Plan the garden beds"}]}"#,
        concat!(
            r#"{"id":"g1","timestamp":"2026-05-01T10:00:02Z","type":"gemini","content":"Tomatoes go south.","#,
            r#""thoughts":[{"subject":"Sun","description":"south side"}],"#,
            r#""toolCalls":[{"id":"t","name":"read_file","args":{"path":"beds.txt"},"#,
            r#""result":[{"functionResponse":{"response":{"output":"four beds"}}}]}]}"#
        ),
    ];

    const JSON: &str = r#"{"sessionId":"11111111-aaaa-4bbb-8ccc-000000000001","projectHash":"x","summary":"Shopping cart",
        "directories":["/work/shared"],"messages":[
        {"id":"u1","timestamp":"2025-10-01T10:00:01Z","type":"user","content":"Add a cart total"},
        {"id":"i1","timestamp":"2025-10-01T10:00:02Z","type":"info","content":"Update available"},
        {"id":"g1","timestamp":"2025-10-01T10:00:03Z","type":"gemini","content":"The total is added."}]}"#;

    #[test]
    fn reads_jsonl_sessions() {
        let (all_c, warnings) = read_files(&Gemini, &[(FILE, &jsonl(&TURN))], &Ask::default());
        assert_eq!(warnings, Vec::<String>::new());
        assert_eq!(all_c[0].id, ID1);
        assert_eq!(visible(&all_c[0]), ["User: Plan the garden beds", "Assistant: Tomatoes go south."]);
        assert_eq!(all_c[0].messages.len(), 2, "nothing hidden unless asked");
        assert_eq!(all_c[0].messages[0].key, "u1");
        assert!(all_c[0].messages[0].time < all_c[0].messages[1].time);
    }

    #[test]
    fn reads_json_sessions() {
        let (c, warnings) = read_files(&Gemini, &[(OLD, JSON.as_bytes())], &Ask::default());
        assert_eq!(warnings, Vec::<String>::new());
        assert_eq!(visible(&c[0]), ["User: Add a cart total", "Assistant: The total is added."]);
        assert_eq!(c[0].messages.len(), 2);
        assert_eq!(c[0].title.as_deref(), Some("Shopping cart"));
        assert!(c[0].folders.iter().any(|f| f == "/work/shared"));
        let (c, _) = read_files(&Gemini, &[(OLD, JSON.as_bytes())], &all());
        assert!(c[0].messages.iter().any(|m| m.hidden && m.text == "Update available"));
    }

    #[test]
    fn hidden_parts_come_when_asked() {
        let (c, _) = read_files(&Gemini, &[(FILE, &jsonl(&TURN))], &all());
        let hidden: Vec<_> = c[0].messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect();
        assert_eq!(hidden, ["Sun\nsouth side", r#"{"path":"beds.txt"}"#, "four beds"]);
    }

    #[test]
    fn applies_later_records() {
        let lines = [
            TURN[0],
            r#"{"id":"g1","type":"gemini","content":""}"#,
            r#"{"$patch":{"id":"g1","content":"Beans go north."}}"#,
            r#"{"id":"u2","type":"user","content":"And herbs?"}"#,
            r#"{"id":"u2","type":"user","content":"And herbs?"}"#,
            r#"{"$rewindTo":"u2"}"#,
            r#"{"$set":{"summary":"Garden beds","directories":["/work/seeds"]}}"#,
        ];
        let (c, warnings) = read_files(&Gemini, &[(FILE, &jsonl(&lines))], &Ask::default());
        assert_eq!(warnings, Vec::<String>::new());
        // A rewound message was still said.
        assert_eq!(visible(&c[0]), ["User: Plan the garden beds", "Assistant: Beans go north.", "User: And herbs?"]);
        assert_eq!(c[0].title.as_deref(), Some("Garden beds"));
        assert_eq!(c[0].folders, ["/work/seeds"]);
    }

    #[test]
    fn a_later_copy_of_a_message_replaces_it() {
        let lines = [
            r#"{"id":"g1","type":"gemini","content":"Beans"}"#,
            r#"{"id":"g1","type":"gemini","content":"Beans go north."}"#,
            r#"{"id":"g1","type":"gemini","content":""}"#,
        ];
        let (c, _) = read_files(&Gemini, &[(FILE, &jsonl(&lines))], &Ask::default());
        assert_eq!(visible(&c[0]), ["Assistant: Beans go north."]);
    }

    #[test]
    fn a_later_copy_adds_the_result_of_a_tool() {
        let lines = [
            r#"{"id":"g1","type":"gemini","content":"Beans go north.","toolCalls":[{"args":{"at":"bed"}}]}"#,
            r#"{"id":"g1","type":"gemini","content":"","toolCalls":[{"args":{"at":"bed"},"result":"wet soil"}]}"#,
        ];
        let (c, _) = read_files(&Gemini, &[(FILE, &jsonl(&lines))], &all());
        let texts: Vec<_> = c[0].messages.iter().map(|m| (m.hidden, m.text.as_str())).collect();
        assert_eq!(texts, [(false, "Beans go north."), (true, r#"{"at":"bed"}"#), (true, "wet soil")]);
    }

    #[test]
    fn the_same_prompt_twice_is_two_messages() {
        let lines = [
            r#"{"id":"u1","type":"user","content":"Plan @a.txt","displayContent":"Plan @a.txt"}"#,
            r#"{"id":"g1","type":"gemini","content":"Beans"}"#,
            // The tool goes on by itself.
            r#"{"id":"u2","type":"user","content":"Please continue.","displayContent":"Plan @a.txt"}"#,
            r#"{"id":"u3","type":"user","content":[{"functionResponse":{"response":{"output":"x"}}}],"displayContent":"Plan @a.txt"}"#,
            r#"{"$rewindTo":"u1"}"#,
            r#"{"id":"u4","type":"user","content":"Plan @a.txt\n--- Content from a ---\nx\n--- End of content ---","displayContent":"Plan @a.txt"}"#,
        ];
        let (c, _) = read_files(&Gemini, &[(FILE, &jsonl(&lines))], &Ask::default());
        assert_eq!(visible(&c[0]), ["User: Plan @a.txt", "Assistant: Beans", "User: Plan @a.txt"]);
    }

    #[test]
    fn hides_what_the_tool_added() {
        let lines = [
            r#"{"id":"a","type":"user","content":"Water the beds<hook_context>rain today</hook_context>"}"#,
            concat!(
                r#"{"id":"b","type":"user","content":[{"text":"Read @beds.txt"},"#,
                r#"{"text":"\n--- Content from referenced files ---"},{"text":"secret bed"},"#,
                r#"{"text":"\n--- End of content ---"}]}"#
            ),
            r#"{"id":"c","type":"user","content":"expanded command text","displayContent":"/plant beans"}"#,
            r#"{"id":"d","type":"user","content":"Please continue."}"#,
            r#"{"id":"e","type":"user","content":[{"text":"<session_context>\nToday is Monday\n</session_context>"}]}"#,
        ];
        let data = jsonl(&lines);
        let (c, _) = read_files(&Gemini, &[(FILE, &data)], &Ask::default());
        assert_eq!(visible(&c[0]), ["User: Water the beds", "User: Read @beds.txt", "User: /plant beans"]);
        assert_eq!(c[0].messages.len(), 3);
        let (c, _) = read_files(&Gemini, &[(FILE, &data)], &all());
        for text in ["rain today", "secret bed", "expanded command text", "Please continue.", "Today is Monday"] {
            assert!(c[0].messages.iter().any(|m| m.hidden && m.text.contains(text)), "{text}");
        }
    }

    #[test]
    fn subagents_name_their_parent() {
        let nested = format!("tmp/garden/chats/{ID1}/helper-1.jsonl");
        let nested_data = br#"{"sessionId":"helper-1","projectHash":"x","kind":"subagent"}
{"id":"u","type":"user","content":"Count seeds"}
"#;
        let flat = "tmp/garden/chats/session-2026-03-01T10-00-22222222.json";
        let flat_data = format!(
            r#"{{"sessionId":"{ID1}","kind":"subagent","messages":[{{"id":"u","type":"user","content":"Count pots"}}]}}"#
        );
        let files: [(&str, &[u8]); 2] = [(&nested, nested_data), (flat, flat_data.as_bytes())];
        assert!(read_files(&Gemini, &files, &Ask::default()).0.is_empty());
        let (c, _) = read_files(&Gemini, &files, &Ask { subagents: true, ..Ask::default() });
        assert_eq!(
            c.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["helper-1", "session-2026-03-01T10-00-22222222"]
        );
        assert!(c.iter().all(|c| c.subagent && c.parent == Some(format!("gemini:{ID1}"))));
    }

    #[test]
    fn finds_the_working_folder() {
        let folder = |project: &str, extra: &[(&str, &[u8])]| {
            let path = format!("tmp/{project}/chats/session-2026-05-01T10-00-11111111.jsonl");
            let data = jsonl(&TURN);
            let mut files = vec![(path.as_str(), data.as_slice())];
            files.extend(extra);
            read_files(&Gemini, &files, &Ask::default()).0.remove(0).folders
        };
        let registry: &[u8] = br#"{"projects":{"/work/garden":"garden-1"}}"#;
        assert_eq!(folder("garden", &[("tmp/garden/.project_root", b"/work/garden\n")]), ["/work/garden"]);
        assert_eq!(folder("garden", &[("history/garden/.project_root", b"/work/garden")]), ["/work/garden"]);
        assert_eq!(folder("garden-1", &[("projects.json", registry)]), ["/work/garden"]);
        assert_eq!(folder(&sha256("/work/garden"), &[("projects.json", registry)]), ["/work/garden"]);
        let trusted: &[u8] = br#"{"/work/garden":"TRUST_FOLDER"}"#;
        assert_eq!(folder(&sha256("/work/garden"), &[("trustedFolders.json", trusted)]), ["/work/garden"]);
        assert!(folder("unknown", &[("projects.json", registry)]).is_empty());
        // The hash inside the file counts when the project has an unlisted name.
        let data = format!(r#"{{"sessionId":"{ID1}","projectHash":"{}"}}"#, sha256("/work/garden"));
        let files: [(&str, &[u8]); 2] = [(FILE, data.as_bytes()), ("projects.json", registry)];
        assert_eq!(read_files(&Gemini, &files, &Ask::default()).0[0].folders, ["/work/garden"]);
    }

    #[test]
    fn logs_give_sessions_without_a_file() {
        let logs = format!(
            r#"[{{"sessionId":"{ID1}","messageId":0,"type":"user","message":"Plan the garden beds"}},
            {{"sessionId":"lost","messageId":0,"type":"user","message":"Sort the seeds","timestamp":"2025-07-01T08:00:00Z"}},
            7]"#
        );
        let files: [(&str, &[u8]); 2] = [("tmp/garden/logs.json", logs.as_bytes()), (FILE, &jsonl(&TURN))];
        let (c, warnings) = read_files(&Gemini, &files, &Ask::default());
        assert_eq!(c.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), [ID1, "lost"]);
        assert_eq!(visible(&c[1]), ["User: Sort the seeds"]);
        assert!(c[1].messages[0].time.is_some());
        assert_eq!(warnings, ["1 entries are not valid records and were skipped"]);
    }

    #[test]
    fn reads_both_forms_of_checkpoints() {
        let list = r#"[{"role":"user","parts":[{"text":"Draw the pond"}]},
            {"role":"model","parts":[{"text":"wide?","thought":true},{"text":"Here is the pond."}]}]"#;
        let object = format!(r#"{{"history":{list},"authType":"x"}}"#);
        let hash = sha256("/work/garden");
        let old = format!("tmp/{hash}/checkpoint-pond.json");
        let files: [(&str, &[u8]); 3] = [
            (&old, list.as_bytes()),
            ("tmp/garden/checkpoint-pond.json", object.as_bytes()),
            ("tmp/garden/.project_root", b"/work/garden"),
        ];
        let (c, warnings) = read_files(&Gemini, &files, &Ask::default());
        assert_eq!(warnings, Vec::<String>::new());
        assert_eq!(c.len(), 2);
        for c in &c {
            assert_eq!(c.id, format!("checkpoint-pond-{hash}"));
            assert_eq!(c.title.as_deref(), Some("pond"));
            assert_eq!(visible(c), ["User: Draw the pond", "Assistant: Here is the pond."]);
        }
        let (c, _) = read_files(&Gemini, &files, &all());
        assert!(c[0].messages.iter().any(|m| m.hidden && m.text == "wide?"));
    }

    #[test]
    fn warns_about_files_it_cannot_read() {
        let warned = |name: &str, data: &[u8]| {
            let (c, warnings) = read_files(&Gemini, &[(name, data)], &Ask::default());
            assert!(c.is_empty());
            warnings
        };
        let cut = &JSON.as_bytes()[..200];
        assert_eq!(warned(OLD, cut), ["1 a file is not valid JSON and was skipped"]);
        assert_eq!(warned("tmp/garden/logs.json", b"[{"), ["1 a file is not valid JSON and was skipped"]);
        assert_eq!(warned("tmp/garden/checkpoint-a.json", b"{"), ["1 a file is not valid JSON and was skipped"]);
        assert_eq!(warned(OLD, br#"{"version":9}"#), ["1 a file has an unknown shape and was skipped"]);
        let checkpoint = "tmp/garden/checkpoint-a.json";
        assert_eq!(warned(checkpoint, br#"{"version":9}"#), ["1 a file has an unknown shape and was skipped"]);
    }

    #[test]
    fn counts_bad_lines_and_reads_the_rest() {
        let (c, warnings) = read_files(&Gemini, &[(FILE, &jsonl(&[TURN[0], "{oops}", TURN[1]]))], &Ask::default());
        assert_eq!(visible(&c[0]).len(), 2);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("1 "), "{warnings:?}");
    }

    #[test]
    fn default_roots_follow_the_variable() {
        let mut env = Env { home: "/home/me".into(), ..Env::default() };
        assert_eq!(Gemini.default_roots(&env)[0], Path::new("/home/me/.gemini"));
        env.vars.insert("GEMINI_CLI_HOME".into(), "/data/g".into());
        assert!(Gemini.default_roots(&env).contains(&PathBuf::from("/data/g/.gemini")));
    }

    #[test]
    fn may_hold_goes_by_the_name() {
        let unit = |path: &str, place| Unit {
            path: path.into(),
            root: "/r".into(),
            place,
            size: 1,
            changed: 0,
            pack: None,
            listed: Default::default(),
            ways: vec![],
            is_archived: false,
            tool: Default::default(),
        };
        let name = format!("/r/{FILE}");
        assert!(may_hold(&unit(&name, Place::Default), ID1));
        assert!(!may_hold(&unit(&name, Place::Default), "22222222-aaaa"));
        assert!(may_hold(&unit(&name, Place::Archive), "22222222-aaaa"));
        assert!(may_hold(&unit("/r/tmp/garden/logs.json", Place::Default), ID1));
        assert!(may_hold(&unit("/r/tmp/g/checkpoint-a.json", Place::Default), "checkpoint-a-g"));
        assert!(may_hold(&unit("/r/tmp/g/checkpoint-v1@home.json", Place::Default), "checkpoint-v1_home-g"));
        assert!(!may_hold(&unit("/r/tmp/g/checkpoint-a.json", Place::Default), ID1));
    }

    #[test]
    fn reads_a_root_without_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_root(&Gemini, dir.path(), &Ask::default()).0.is_empty());
    }

    #[test]
    fn sha256_matches_known_values() {
        assert_eq!(sha256(""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        // Around the length where the padding needs a further block.
        for (n, hash) in [
            (55, "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"),
            (56, "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"),
            (63, "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34"),
            (64, "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"),
            (119, "31eba51c313a5c08226adf18d4a359cfdfd8d2e816b13f4af952f7ea6584dcfb"),
            (120, "2f3d335432c70b580af0e8e1b3674a7c020d683aa5f73aaaedfdc55af904c21c"),
        ] {
            assert_eq!(sha256(&"a".repeat(n)), hash, "{n}");
        }
    }

    #[test]
    fn damage_does_not_panic() {
        survives_damage(&Gemini, FILE, &jsonl(&TURN));
        survives_damage(&Gemini, OLD, JSON.as_bytes());
        let logs = br#"[{"sessionId":"lost","messageId":0,"type":"user","message":"Sort the seeds"}]"#;
        survives_damage(&Gemini, "tmp/garden/logs.json", logs);
        let saved = br#"{"history":[{"role":"user","parts":[{"text":"Draw the pond"}]}]}"#;
        survives_damage(&Gemini, "tmp/garden/checkpoint-pond.json", saved);
    }

    #[test]
    fn compressed_logs_skip_sessions_present_in_plain_logs_with_surrogate() {
        let plain = r#"[{"sessionId":"g1","messageId":0,"type":"user","message":"Plain \ud83d","timestamp":"2030-01-01T00:00:00Z"}]"#;
        let old = r#"[{"sessionId":"g1","messageId":0,"type":"user","message":"Stale compressed","timestamp":"2030-01-01T00:00:00Z"}]"#;
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, old.as_bytes()).unwrap();
        let gz_bytes = gz.finish().unwrap();
        let (all, warnings) = read_files(
            &Gemini,
            &[("tmp/garden/logs.json", plain.as_bytes()), ("tmp/garden/logs.json.gz", &gz_bytes)],
            &Ask::default(),
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 1);
        assert_eq!(visible(&all[0]), ["User: Plain \u{fffd}"]);
    }
}
