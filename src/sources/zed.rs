//! Zed agent threads: one SQLite database, `threads/threads.db`, with each
//! thread as one JSON document, plain or compressed with zstd.
//!
//! Format, in <https://github.com/zed-industries/zed>:
//! - folder: `data_dir` in `crates/paths/src/paths.rs`
//! - table, and threads of version 0.3.0: `crates/agent/src/db.rs` and
//!   `crates/agent/src/thread.rs`
//! - threads of version 0.2.0, 0.1.0 and without a version:
//!   `crates/agent/src/legacy_thread.rs`
//! - archived threads and titles that the user gave: `sidebar_threads` in
//!   `crates/agent_ui/src/thread_metadata_store.rs`, in the database that
//!   `crates/db/src/db.rs` keeps for each release channel
//!
//! Zed stores no time for a message. Each one gets the time of the thread's last
//! change, so that a date filter works on whole threads.

use super::{Adapter, Ask, Unit};
use crate::context::{Ctx, Env};
use crate::db;
use crate::exclude::Spot;
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use crate::time;
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde::Deserialize;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

pub struct Zed;

const ID: &str = "zed";

const TABLES: [(&str, &[&str]); 1] = [("threads", &["id", "summary", "updated_at", "data_type", "data"])];

/// Titles that Zed shows for a thread without one.
const PLACEHOLDERS: [&str; 2] = ["New Thread", "New Agent Thread"];

/// A larger thread is skipped, so that a damaged one cannot fill the memory.
const MAX_THREAD: u64 = 512 << 20;

#[derive(Deserialize)]
struct Thread<'a> {
    #[serde(borrow)]
    version: Raw<'a>,
    #[serde(borrow)]
    messages: Raw<'a>,
    #[serde(borrow)]
    initial_project_snapshot: Raw<'a>,
    #[serde(borrow)]
    subagent_context: Raw<'a>,
}

impl Adapter for Zed {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Zed"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = vec![env.home.join("Library/Application Support/Zed")];
        roots.extend(env.var("FLATPAK_XDG_DATA_HOME").map(|d| Path::new(d).join("zed")));
        roots.push(env.xdg("XDG_DATA_HOME", ".local/share", "zed"));
        roots
    }

    fn files(&self) -> Vec<String> {
        vec!["threads/threads.db".into()]
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        None
    }

    fn unreadable(&self, env: &Env) -> Vec<(PathBuf, String)> {
        let mut out = Vec::new();
        for root in self.default_roots(env) {
            // From before June 2025. Zed removes it once it has converted it.
            let old = root.join("threads/threads-db.1.mdb");
            if old.exists() {
                out.push((old, "is from an older Zed. Start a version from June 2025 or later to convert it".into()));
            }
            out.extend(text_threads(root.join("conversations")));
        }
        out.extend(text_threads(env.home.join(".config/zed/conversations")));
        out
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let ids: Vec<&str> = ask.id.as_deref().into_iter().collect();
        self.read_ids(unit, &ids, ask, ctx, sink);
    }

    fn read_family(
        &self,
        unit: &Unit,
        ids: &[&str],
        ask: &Ask,
        ctx: &Ctx,
        sink: &mut dyn FnMut(Conversation),
        _fresh_links: &mut Vec<super::Link>,
    ) -> bool {
        self.read_ids(unit, ids, ask, ctx, sink);
        true
    }
}

impl Zed {
    fn read_ids(&self, unit: &Unit, ids: &[&str], ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let path = Some(unit.path.as_path());
        let homes = unit.homes(unit.path.parent().and_then(Path::parent));
        let sidebars: Vec<_> = homes.iter().map(|data| sidebar(data, ctx.doubts_all() || ask.whole, ctx)).collect();
        let result = db::listen_and_read_many(ID, &unit.path, &OWNERS, ids, ctx, |db, part| {
            let mut all: Vec<Conversation> = Vec::new();
            let mut trouble = Trouble::default();
            let mut known = true;
            if ids.is_empty() {
                known = rows(db, ask, part, &mut trouble, &mut |c| all.push(c))?;
            } else {
                for &id in ids {
                    let one = Ask { id: Some(id.to_owned()), ..ask.clone() };
                    known &= rows(db, &one, part, &mut trouble, &mut |c| all.push(c))?;
                }
            }
            Ok((known, trouble, all))
        });
        let (trouble, all) = match result {
            Ok((true, trouble, all)) => (trouble, all),
            Ok((false, trouble, all)) => {
                ctx.warn(ID, "the database has an unknown layout, probably from another version", path);
                (trouble, all)
            }
            Err(why) => {
                ctx.warn(ID, format!("the database {why}"), path);
                (Trouble::default(), Vec::new())
            }
        };
        ctx.warn_many(ID, "threads have no id and were skipped", path, trouble.nameless);
        ctx.note(ID, "threads are damaged and were skipped", path, trouble.threads);
        ctx.note(ID, "threads are larger than 512 MB and were skipped", path, trouble.large);
        ctx.note(ID, "threads have an unknown version, so something in them may be missing", path, trouble.versions);
        ctx.note(ID, "messages are not in a known form and were skipped", path, trouble.messages);
        for mut c in all {
            c.is_unsure = sidebars.iter().any(|(_, is_unsure)| *is_unsure);
            let entries: Vec<&Entry> = sidebars.iter().filter_map(|(entries, _)| entries.get(&c.id)).collect();
            for entry in entries {
                c.archived |= entry.archived;
                c.titles.extend(entry.titles.iter().chain(&c.title).cloned());
                c.title = title(entry.named.clone()).or(c.title);
                entry.folders.iter().for_each(|f| c.add_folder(f));
            }
            sink(c);
        }
    }
}

const OWNERS: db::Owners = db::Owners { main: &[("threads", "id")], columns: &[], messages: &[], through: &[] };

/// The older chat of Zed, one file per conversation. It is another format.
fn text_threads(folder: PathBuf) -> Option<(PathBuf, String)> {
    let any =
        std::fs::read_dir(&folder).ok()?.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".zed.json"));
    any.then(|| (folder, "holds text threads, which are not supported. Agent threads are".into()))
}

#[derive(Default)]
struct Trouble {
    nameless: u64,
    threads: u64,
    large: u64,
    versions: u64,
    messages: u64,
}

#[derive(Default)]
struct Entry {
    archived: bool,
    /// What the user called it, in the first release channel that has a name.
    named: Option<String>,
    /// All titles, in every release channel.
    titles: Vec<String>,
    folders: Vec<String>,
}

fn title(given: Option<String>) -> Option<String> {
    given.filter(|t| !t.trim().is_empty() && !PLACEHOLDERS.contains(&t.as_str()))
}

/// What the sidebars of the installed release channels say about the threads.
/// All channels share the threads. A channel archives most of what it finds on
/// its first start, so a thread counts as archived only when all of them agree.
/// Also tells whether one of them is there and cannot be read.
fn sidebar(data: &Path, is_named: bool, ctx: &Ctx) -> (HashMap<String, Entry>, bool) {
    let mut out: HashMap<String, Entry> = HashMap::new();
    let mut is_unsure = false;
    for channel in ["stable", "preview", "nightly", "dev"] {
        let path = data.join(format!("db/0-{channel}/db.sqlite"));
        if ctx.is_absent(&path) {
            continue;
        }
        let read = db::read(&path, ctx.deadline, |db| {
            // Zed has an archive since March 2026.
            let wanted = ["session_id", "archived", "folder_paths", "folder_paths_order"];
            // Only what the last try has heard counts: another one can have read another file.
            let part = ctx.one();
            if !db::has_columns(db, &[("sidebar_threads", &wanted)])? {
                return Ok((vec![], part));
            }
            let own = db::has_columns(db, &[("sidebar_threads", &["title_override"])])?;
            let own = if own { "title_override" } else { "null" };
            let given = db::has_columns(db, &[("sidebar_threads", &["title"])])?;
            let given = if given { "title" } else { "null" };
            let query = format!(
                "select session_id, coalesce(archived, 0) <> 0, {own}, folder_paths, folder_paths_order, {given}, * \
                 from sidebar_threads where session_id is not null"
            );
            let mut stmt = db.prepare(&query)?;
            let columns = stmt.column_count();
            let found = stmt.query_map([], |r| {
                let (paths, order) = (text(r, 3).unwrap_or_default(), text(r, 4).unwrap_or_default());
                let folders = in_order(&paths, &order).into_iter().map(str::to_owned).collect();
                let id = r.get::<_, String>(0)?;
                for column in 6..columns {
                    if let ValueRef::Text(t) | ValueRef::Blob(t) = r.get_ref(column)? {
                        part.hear_about(&id, &String::from_utf8_lossy(t), Spot::Whole);
                    }
                }
                let named = text(r, 2);
                Ok((
                    id,
                    Entry {
                        archived: r.get(1)?,
                        titles: [&named, &text(r, 5)].into_iter().flatten().cloned().collect(),
                        named,
                        folders,
                    },
                ))
            })?;
            let found: rusqlite::Result<Vec<_>> = found.collect();
            Ok((found?, part))
        });
        match read {
            Ok((found, part)) => {
                ctx.absorb(&part, None);
                for (id, new) in found {
                    let entry = out.entry(id).or_insert(Entry { archived: true, ..Entry::default() });
                    entry.archived &= new.archived;
                    entry.named = entry.named.take().or(new.named);
                    entry.titles.extend(new.titles);
                    entry.folders.extend(new.folders);
                }
            }
            Err(why) => {
                is_unsure = true;
                // A link that leads nowhere counts only for a rule, and `threadgrep sources` names it.
                if is_named || !matches!(path.try_exists(), Ok(false)) {
                    let what = format!("which threads are archived is not known: the sidebar database {why}");
                    ctx.warn(ID, what, Some(&path));
                }
            }
        }
    }
    (out, is_unsure)
}

/// A column as text. Another type reads as missing, so that one damaged row
/// does not end the whole read.
fn text(row: &rusqlite::Row, column: usize) -> Option<String> {
    row.get::<_, Option<String>>(column).ok().flatten()
}

fn rows(
    db: &Connection,
    ask: &Ask,
    ctx: &Ctx,
    trouble: &mut Trouble,
    sink: &mut dyn FnMut(Conversation),
) -> rusqlite::Result<bool> {
    if !db::has_columns(db, &TABLES)? {
        return Ok(false);
    }
    let column = |name: &'static str| -> rusqlite::Result<&'static str> {
        Ok(if db::has_columns(db, &[("threads", &[name])])? { name } else { "null" })
    };
    let (parent, folders, order) = (column("parent_id")?, column("folder_paths")?, column("folder_paths_order")?);
    let query = format!(
        "select id, summary, updated_at, {parent}, {folders}, {order}, data_type, data from threads \
         where (?1 is null or id = ?1) order by rowid"
    );
    let mut stmt = db.prepare(&query)?;
    let mut rows = stmt.query([&ask.id])?;
    while let Some(row) = rows.next()? {
        if ctx.expired() {
            break;
        }
        let Some(id) = text(row, 0) else {
            trouble.nameless += 1;
            continue;
        };
        let when = text(row, 2).and_then(|t| time::parse(&t));
        let wanted = ask.subagents || ask.id.is_some();
        let mut c = Conversation::new(ID, id);
        c.titles.extend(text(row, 1));
        c.title = title(text(row, 1));
        c.parent = db::origin(row, 3, &c.key(), ctx).filter(|p| !p.is_empty());
        // One that cannot be read still belongs to the thread that started it.
        let skip = |mut c: Conversation, sink: &mut dyn FnMut(Conversation)| {
            if !ctx.may_leave_out() {
                c.gone = true;
                c.parent = c.parent.map(|p| format!("{ID}:{p}"));
                sink(c);
            }
        };
        // Most of the work is in the document, so look at the columns first.
        if (c.parent.is_some() && !wanted) || matches!((ask.since, when), (Some(s), Some(w)) if w < s) {
            continue;
        }
        for folder in in_order(&text(row, 4).unwrap_or_default(), &text(row, 5).unwrap_or_default()) {
            c.add_folder(folder);
        }
        let json = match document(text(row, 6).as_deref(), row.get_ref(7)?, ctx) {
            Ok(Some(json)) => json,
            Ok(None) => {
                ctx.lose(c.key());
                skip(c, sink);
                trouble.large += 1;
                continue;
            }
            Err(()) => {
                ctx.lose(c.key());
                skip(c, sink);
                trouble.threads += 1;
                continue;
            }
        };
        ctx.hear_about(&c.id, &json, Spot::Whole);
        let Ok(thread) = serde_json::from_str::<Thread>(&json) else {
            ctx.lose(c.key());
            skip(c, sink);
            trouble.threads += 1;
            continue;
        };
        if thread.messages.is_none_or(|m| !m.get().starts_with('[')) {
            ctx.lose(c.key());
            skip(c, sink);
            trouble.threads += 1;
            continue;
        }
        if thread.version.is_some_and(|v| !matches!(v.get(), "\"0.1.0\"" | "\"0.2.0\"" | "\"0.3.0\"" | "null")) {
            ctx.lose(c.key());
            trouble.versions += 1;
        }
        if c.parent.is_none() {
            // Subagents are older than the column that names their parent.
            c.parent = json::value(thread.subagent_context)
                .and_then(|s| Some(s.get("parent_thread_id")?.as_str()?.to_owned()));
        }
        c.subagent = c.parent.is_some();
        c.parent = c.parent.map(|p| format!("{ID}:{p}"));
        if c.subagent && !wanted {
            continue;
        }
        if c.folders.is_empty() {
            // Threads from before February 2026 name their folders only here.
            let snapshot = json::value(thread.initial_project_snapshot);
            let trees = snapshot.as_ref().and_then(|s| s.get("worktree_snapshots")?.as_array());
            for path in trees.into_iter().flatten().filter_map(|t| t.get("worktree_path")?.as_str()) {
                c.add_folder(path);
            }
        }
        for (at, raw) in json::list(thread.messages).into_iter().enumerate() {
            let message = json::value(Some(raw));
            let mut out = Out { key: at + 1, when, hidden: ask.hidden, messages: &mut c.messages };
            if message
                .and_then(|m| if m.get("role").is_some() { old(&m, &mut out) } else { new(&m, &mut out) })
                .is_none()
            {
                ctx.lose(format!("{ID}:{}", c.id));
                trouble.messages += 1;
            }
        }
        sink(c);
    }
    Ok(true)
}

/// The paths are stored sorted. The order says where each one stood.
fn in_order<'a>(paths: &'a str, order: &str) -> Vec<&'a str> {
    let paths: Vec<&str> = paths.split('\n').filter(|p| !p.is_empty()).collect();
    let order: Vec<usize> = order.split(',').filter_map(|n| n.parse().ok()).collect();
    if order.len() != paths.len() {
        return paths;
    }
    let mut both: Vec<(usize, &str)> = order.into_iter().zip(paths).collect();
    both.sort_by_key(|(at, _)| *at);
    both.into_iter().map(|(_, path)| path).collect()
}

/// The JSON text of a thread, `None` when it is too large.
fn document<'a>(kind: Option<&str>, data: ValueRef<'a>, ctx: &Ctx) -> Result<Option<Cow<'a, str>>, ()> {
    let (ValueRef::Blob(bytes) | ValueRef::Text(bytes)) = data else { return Err(()) };
    match kind {
        Some("json") if bytes.len() as u64 > MAX_THREAD => Ok(None),
        Some("json") => Ok(Some(String::from_utf8_lossy(bytes))),
        Some("zstd") => {
            let mut out = Vec::new();
            let reader = zstd::stream::read::Decoder::new(bytes).map_err(|_| ())?;
            crate::lines::unpacked(reader, ctx.guard()).take(MAX_THREAD + 1).read_to_end(&mut out).map_err(|_| ())?;
            if out.len() as u64 > MAX_THREAD {
                return Ok(None);
            }
            Ok(Some(Cow::Owned(String::from_utf8_lossy(&out).into_owned())))
        }
        _ => Err(()),
    }
}

/// Collects what one stored message turns into.
struct Out<'a> {
    /// The place of the message in its thread. Only some have an id.
    key: usize,
    when: Option<i64>,
    hidden: bool,
    messages: &'a mut Vec<Message>,
}

impl Out<'_> {
    fn say(&mut self, role: Role, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        if role != Role::User {
            self.messages.push(Message::new(self.key, self.when, role, text));
        } else if let Some(typed) = injected::typed(text) {
            self.messages.push(Message::new(self.key, self.when, role, typed));
            self.hide(Role::System, &injected::added(text));
        } else {
            self.hide(Role::System, text);
        }
    }

    fn output(&mut self, text: &str) {
        if self.hidden && !text.trim().is_empty() {
            self.messages.push(Message::new(self.key, self.when, Role::Tool, text).output());
        }
    }

    fn hide(&mut self, role: Role, text: &str) {
        if self.hidden && !text.trim().is_empty() {
            self.messages.push(Message::new(self.key, self.when, role, text).hidden());
        }
    }
}

/// A message of version 0.3.0, such as `{"User":{"content":[{"Text":"…"}]}}`.
fn new(message: &Value, out: &mut Out) -> Option<()> {
    if message == "Resume" {
        return Some(());
    }
    let (kind, body) = message.as_object()?.iter().next()?;
    match kind.as_str() {
        "User" => {
            let content = body.get("content")?.as_array()?;
            let mut said = String::new();
            let mut after_text = false;
            for part in content {
                if let Some(text) = part.get("Text").and_then(Value::as_str) {
                    if after_text {
                        said.push('\n');
                    }
                    said.push_str(text);
                    after_text = true;
                } else if let Some(mention) = part.get("Mention") {
                    // The user typed the name. Zed added what it stands for.
                    said.push('@');
                    said.push_str(&mentioned(mention.get("uri")));
                    after_text = false;
                }
            }
            out.say(Role::User, &said);
            for mention in content.iter().filter_map(|p| p.get("Mention")?.get("content")?.as_str()) {
                out.hide(Role::System, mention);
            }
        }
        "Agent" => {
            let content = body.get("content")?.as_array()?;
            let texts: Vec<&str> = content.iter().filter_map(|p| p.get("Text")?.as_str()).collect();
            out.say(Role::Assistant, &texts.join("\n"));
            for part in content {
                if let Some(thought) = part.get("Thinking").and_then(|t| t.get("text")?.as_str()) {
                    out.hide(Role::Assistant, thought);
                } else if let Some(tool) = part.get("ToolUse") {
                    tool_use(tool, out);
                }
            }
            for result in body.get("tool_results").and_then(Value::as_object).into_iter().flat_map(|r| r.values()) {
                tool_result(result, out);
            }
        }
        "Compaction" => {
            if let Some(summary) = body.get("Summary").and_then(Value::as_str) {
                out.hide(Role::System, summary);
            }
        }
        _ => return None,
    }
    Some(())
}

/// The name that Zed shows for a mention: `{"File":{"abs_path":"…"}}`.
fn mentioned(uri: Option<&Value>) -> String {
    let Some((kind, body)) = uri.and_then(Value::as_object).and_then(|u| u.iter().next()) else {
        return String::new();
    };
    let field = |name: &str| body.get(name).and_then(Value::as_str);
    let file = |path: &str| path.rsplit(['/', '\\']).find(|p| !p.is_empty()).unwrap_or(path).to_owned();
    field("name")
        .or_else(|| field("url"))
        .or_else(|| field("base_ref"))
        .map(str::to_owned)
        .or_else(|| field("abs_path").or_else(|| field("file_path")).map(file))
        .unwrap_or_else(|| kind.clone())
}

/// A message up to version 0.2.0: `{"role":"user","segments":[…]}`, and before
/// there was a version `{"role":"user","text":"…"}`.
fn old(message: &Value, out: &mut Out) -> Option<()> {
    let list = |name: &str| message.get(name).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let segments = list("segments");
    if message.get("text").is_none() && message.get("segments").is_none() {
        return None;
    }
    let plain = |s: &&Value| s.get("type").is_some_and(|t| t == "text");
    let mut texts: Vec<&str> = message.get("text").and_then(Value::as_str).into_iter().collect();
    texts.extend(segments.iter().filter(plain).filter_map(|s| s.get("text")?.as_str()));
    let said = texts.join("\n");
    let results = list("tool_results");
    let by_zed = message.get("is_hidden").is_some_and(|h| h == true);
    match message.get("role")?.as_str()? {
        // Until 0.1.0 a turn of Zed's own carried the results of the tools.
        "user" if by_zed || !results.is_empty() => out.hide(Role::System, &said),
        "user" => out.say(Role::User, &said),
        "assistant" if by_zed => out.hide(Role::Assistant, &said),
        "assistant" => out.say(Role::Assistant, &said),
        _ => out.hide(Role::System, &said),
    }
    out.hide(Role::System, message.get("context").and_then(Value::as_str).unwrap_or_default());
    for thought in segments.iter().filter(|s| !plain(s)).filter_map(|s| s.get("text")?.as_str()) {
        out.hide(Role::Assistant, thought);
    }
    list("tool_uses").iter().for_each(|t| tool_use(t, out));
    results.iter().for_each(|r| tool_result(r, out));
    Some(())
}

fn tool_use(tool: &Value, out: &mut Out) {
    if out.hidden {
        let input = tool.get("input").map(Value::to_string).unwrap_or_default();
        out.hide(Role::Tool, &format!("{} {input}", tool.get("name").and_then(Value::as_str).unwrap_or_default()));
    }
}

/// The content is one part or a list. A part is a string, `{"Text":"…"}` or
/// `{"type":"text","text":"…"}`.
fn tool_result(result: &Value, out: &mut Out) {
    let part = |p: &Value| {
        let text = p.as_str().or_else(|| p.get("Text")?.as_str()).or_else(|| p.get("text")?.as_str());
        text.map(str::to_owned)
    };
    let texts: Vec<String> = match result.get("content") {
        Some(Value::Array(parts)) => parts.iter().filter_map(part).collect(),
        Some(one) => part(one).into_iter().collect(),
        None => vec![],
    };
    out.output(&texts.join("\n"));
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    /// As `ThreadsDatabase::new` creates it. The later columns came one by one.
    const FIRST: &str = "CREATE TABLE IF NOT EXISTS threads (
        id TEXT PRIMARY KEY, summary TEXT NOT NULL, updated_at TEXT NOT NULL, data_type TEXT NOT NULL, data BLOB NOT NULL);";
    const LATER: &str = "ALTER TABLE threads ADD COLUMN parent_id TEXT;
        ALTER TABLE threads ADD COLUMN folder_paths TEXT;
        ALTER TABLE threads ADD COLUMN folder_paths_order TEXT;
        ALTER TABLE threads ADD COLUMN created_at TEXT;
        CREATE INDEX IF NOT EXISTS threads_list_metadata ON threads (
            updated_at, created_at, id, parent_id, folder_paths, folder_paths_order, summary);";

    /// `sidebar_threads` after all migrations.
    const SIDEBAR: &str = "CREATE TABLE sidebar_threads(
            thread_id BLOB PRIMARY KEY, session_id TEXT, agent_id TEXT, title TEXT NOT NULL, updated_at TEXT NOT NULL,
            created_at TEXT, folder_paths TEXT, folder_paths_order TEXT, archived INTEGER DEFAULT 0,
            main_worktree_paths TEXT, main_worktree_paths_order TEXT, remote_connection TEXT) STRICT;
        ALTER TABLE sidebar_threads ADD COLUMN interacted_at TEXT;
        ALTER TABLE sidebar_threads ADD COLUMN title_override TEXT;
        ALTER TABLE sidebar_threads ADD COLUMN delta_clones TEXT;";

    const NOW: &str = r#"{"title":"Empty cart","messages":[
        {"User":{"id":"u1","content":[{"Text":"Why does "},{"Mention":{"uri":{"File":{"abs_path":"/work/shop/cart.rs"}},"content":"fn cart() {}"}},{"Text":" lose items?"},{"Image":{"source":"aGk="}}]}},
        {"Agent":{"content":[{"Thinking":{"text":"look first","signature":null}},{"Text":"The cookie expired."},{"RedactedThinking":"x"},{"ToolUse":{"id":"t1","name":"grep","raw_input":"{}","input":{"Json":{"regex":"cookie"}},"is_input_complete":true,"thought_signature":null}}],"tool_results":{"t1":{"tool_use_id":"t1","tool_name":"grep","is_error":false,"content":[{"Text":"cart.rs:7"}],"output":null}},"reasoning_details":null}},
        "Resume",
        {"Compaction":{"Summary":"we spoke of carts"}},
        {"User":{"id":"u2","content":[{"Text":"Renew it"}]}}],
        "updated_at":"2030-01-02T10:00:00Z","version":"0.3.0"}"#;

    const V2: &str = r#"{"version":"0.2.0","summary":"Empty cart","updated_at":"2030-01-02T10:00:00Z","messages":[
        {"id":0,"role":"user","segments":[{"type":"text","text":"Why is it empty?"}],"context":"<context>fn cart()</context>"},
        {"id":1,"role":"assistant","segments":[{"type":"thinking","text":"look first"},{"type":"text","text":"The cookie expired."},{"type":"RedactedThinking","data":"x"}],
         "tool_uses":[{"id":"t","name":"grep","input":{"regex":"cookie"}}],"tool_results":[{"tool_use_id":"t","is_error":false,"content":"cart.rs:7","output":null}]},
        {"id":2,"role":"user","segments":[{"type":"text","text":"Continue where you left off"}],"is_hidden":true},
        {"id":3,"role":"system","segments":[{"type":"text","text":"be brief"}]}],
        "initial_project_snapshot":{"worktree_snapshots":[{"worktree_path":"/work/shop","git_state":null}],"timestamp":"2030-01-02T10:00:00Z"}}"#;

    /// Version 0.1.0 had the shape of 0.2.0, but tool results came in a turn of
    /// the user. The version before it had one text per message.
    const V1: &str = r#"{"version":"0.1.0","summary":"Empty cart","updated_at":"2030-01-02T10:00:00Z","messages":[
        {"id":0,"role":"user","segments":[{"type":"text","text":"Why is it empty?"}]},
        {"id":1,"role":"assistant","segments":[{"type":"text","text":"The cookie expired."}],"tool_uses":[{"id":"t","name":"grep","input":null}]},
        {"id":2,"role":"user","segments":[{"type":"text","text":"Here are the tool results."}],"tool_results":[{"tool_use_id":"t","is_error":false,"content":{"type":"text","text":"cart.rs:7"},"output":null}]}]}"#;
    const V0: &str = r#"{"summary":"Empty cart","updated_at":"2030-01-02T10:00:00Z","messages":[
        {"id":0,"role":"user","text":"Why is it empty?"},
        {"id":1,"role":"assistant","text":"The cookie expired.","tool_uses":[{"id":"t","name":"grep","input":null}]},
        {"id":2,"role":"user","text":"Here are the tool results.","tool_results":[{"tool_use_id":"t","is_error":false,"content":"cart.rs:7"}]}]}"#;

    struct Store(tempfile::TempDir, Connection);

    impl Store {
        fn new(sql: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("threads")).unwrap();
            let db = Connection::open(dir.path().join("threads/threads.db")).unwrap();
            db.execute_batch(sql).unwrap();
            Self(dir, db)
        }

        fn add(&self, id: &str, kind: &str, data: &[u8]) {
            let insert = "insert into threads(id, summary, updated_at, data_type, data) values(?1, 'Empty cart', \
                          '2030-01-02T10:00:00+00:00', ?2, ?3)";
            self.1.execute(insert, rusqlite::params![id, kind, data]).unwrap();
        }

        fn sidebar(&self, channel: &str, sql: &str) {
            let folder = self.0.path().join(format!("db/0-{channel}"));
            std::fs::create_dir_all(&folder).unwrap();
            Connection::open(folder.join("db.sqlite")).unwrap().execute_batch(sql).unwrap();
        }

        fn read(&self, ask: &Ask) -> (Vec<Conversation>, Vec<String>) {
            read_root(&Zed, self.0.path(), ask)
        }
    }

    fn zstd(text: &str) -> Vec<u8> {
        zstd::encode_all(text.as_bytes(), 3).unwrap()
    }

    fn hidden(c: &Conversation) -> Vec<&str> {
        c.messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect()
    }

    /// The word and the folder of a rule must not come from two files.
    #[test]
    fn only_the_last_reading_of_a_moving_link_is_heard() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir_all(at("db/0-stable")).unwrap();
        for (name, title) in [("old", "Juniper Bay"), ("new", "Cart")] {
            let row = format!("insert into sidebar_threads values(x'01', 'a', '{title}', 0, '/{name}', '0', null);");
            let tables = "create table sidebar_threads(thread_id blob primary key, session_id text, title text,
                archived integer, folder_paths text, folder_paths_order text, title_override text);";
            Connection::open(at(name)).unwrap().execute_batch(&format!("{tables}{row}")).unwrap();
            std::os::unix::fs::symlink(at(name), at(&format!("to-{name}"))).unwrap();
        }
        let link = at("db/0-stable/db.sqlite");
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap();
        let list = std::sync::Arc::new(list);
        for (is_moved, folder) in [(false, "/old"), (true, "/new")] {
            std::fs::rename(at("to-old"), &link).unwrap();
            if is_moved {
                let (next, link) = (at("to-new"), link.clone());
                db::when_a_link_is_followed(Some(Box::new(move || _ = std::fs::rename(&next, &link))));
            } else {
                std::os::unix::fs::symlink(at("old"), at("to-old")).unwrap();
            }
            let ctx = Ctx::new(Env::default(), None).quiet(Some(list.clone()));
            let (all, is_unsure) = sidebar(dir.path(), false, &ctx);
            db::when_a_link_is_followed(None);
            assert_eq!((&all["a"].folders[..], is_unsure), (&[folder.to_owned()][..], false));
            assert_eq!(ctx.heard_about("a").is_empty(), is_moved);
        }
    }

    #[test]
    fn reads_current_threads_plain_and_compressed() {
        let store = Store::new(&format!("{FIRST}{LATER}"));
        store.add("a", "json", NOW.as_bytes());
        store.add("b", "zstd", &zstd(NOW));
        store
            .1
            .execute("update threads set folder_paths = '/work/api\n/work/shop', folder_paths_order = '1,0'", [])
            .unwrap();
        let (all, warnings) = store.read(&Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 2);
        for c in &all {
            assert_eq!((c.title.as_deref(), c.archived, c.subagent), (Some("Empty cart"), false, false));
            assert_eq!(c.folders, ["/work/shop", "/work/api"]);
            assert_eq!(
                visible(c),
                ["User: Why does @cart.rs lose items?", "Assistant: The cookie expired.", "User: Renew it"]
            );
            assert_eq!(c.messages.len(), 3);
            assert_eq!((c.messages[2].key.as_str(), c.messages[2].time), ("5", time::parse("2030-01-02T10:00:00Z")));
        }
    }

    #[test]
    fn hidden_text_comes_only_when_asked() {
        let store = Store::new(FIRST);
        store.add("a", "zstd", &zstd(NOW));
        let (all, _) = store.read(&Ask { hidden: true, ..Ask::default() });
        assert_eq!(
            hidden(&all[0]),
            ["fn cart() {}", "look first", "grep {\"Json\":{\"regex\":\"cookie\"}}", "cart.rs:7", "we spoke of carts"]
        );
        assert_eq!(visible(&all[0]).len(), 3);
    }

    #[test]
    fn reads_every_older_version() {
        for (text, extra) in [
            (
                V2,
                vec![
                    "<context>fn cart()</context>",
                    "look first",
                    "grep {\"regex\":\"cookie\"}",
                    "cart.rs:7",
                    "Continue where you left off",
                    "be brief",
                ],
            ),
            (V1, vec!["grep null", "Here are the tool results.", "cart.rs:7"]),
            (V0, vec!["grep null", "Here are the tool results.", "cart.rs:7"]),
        ] {
            let store = Store::new(FIRST);
            store.add("a", "json", text.as_bytes());
            let (all, warnings) = store.read(&Ask { hidden: true, ..Ask::default() });
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(visible(&all[0]), ["User: Why is it empty?", "Assistant: The cookie expired."]);
            assert_eq!(hidden(&all[0]), extra);
            assert_eq!(store.read(&Ask::default()).0[0].messages.len(), 2);
            assert_eq!(all[0].folders, if text == V2 { vec!["/work/shop"] } else { vec![] });
        }
    }

    #[test]
    fn subagents_know_their_parent() {
        let store = Store::new(&format!("{FIRST}{LATER}"));
        store.add("a", "json", NOW.as_bytes());
        store.add("b", "json", NOW.as_bytes());
        store.1.execute("update threads set parent_id = 'a' where id = 'b'", []).unwrap();
        let inside = NOW.replacen('{', r#"{"subagent_context":{"parent_thread_id":"a","depth":1},"#, 1);
        store.add("c", "zstd", &zstd(&inside));
        let (all, _) = store.read(&Ask::default());
        assert_eq!(all.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a"]);
        let (all, _) = store.read(&Ask { subagents: true, ..Ask::default() });
        assert_eq!(all.len(), 3);
        assert!(all[1..].iter().all(|c| c.subagent && c.parent.as_deref() == Some("zed:a")));
        let (all, _) = store.read(&Ask { id: Some("b".into()), ..Ask::default() });
        assert_eq!(all.len(), 1);
    }

    #[test]
    fn the_sidebar_knows_archived_threads_and_given_titles() {
        let store = Store::new(&format!("{FIRST}{LATER}"));
        for id in ["a", "b", "c"] {
            store.add(id, "json", NOW.as_bytes());
        }
        let row = |id: &str, archived: u8, own: &str| {
            format!(
                "insert into sidebar_threads(thread_id, session_id, title, updated_at, archived, title_override, \
                 folder_paths, folder_paths_order) \
                 values(randomblob(16), '{id}', 'Empty cart', '2030-01-02T10:00:00Z', {archived}, {own}, '/work/{id}', '0');"
            )
        };
        store.sidebar("stable", &format!("{SIDEBAR}{}{}", row("a", 1, "'My cart'"), row("b", 0, "null")));
        store.sidebar("preview", &format!("{SIDEBAR}{}{}", row("a", 1, "null"), row("b", 1, "null")));
        store.sidebar("nightly", "create table other(x)");
        let (all, warnings) = store.read(&Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.iter().map(|c| c.archived).collect::<Vec<_>>(), [true, false, false]);
        assert_eq!((all[0].title.as_deref(), all[1].title.as_deref()), (Some("My cart"), Some("Empty cart")));
        assert_eq!((all[0].folders.len(), all[1].folders[0].as_str()), (1, "/work/b"));

        std::fs::write(store.0.path().join("db/0-stable/db.sqlite"), "this file is not a database at all").unwrap();
        let (all, warnings) = store.read(&Ask::default());
        assert_eq!(all.len(), 3);
        assert!(warnings[0].contains("which threads are archived is not known"), "{warnings:?}");
    }

    #[test]
    fn old_threads_are_left_out_only_with_a_date() {
        let store = Store::new(FIRST);
        store.add("a", "json", NOW.as_bytes());
        let since = |t: &str| Ask { since: time::parse(t), ..Ask::default() };
        assert_eq!(store.read(&since("2030-01-02")).0.len(), 1);
        assert_eq!(store.read(&since("2030-01-03")).0.len(), 0);
    }

    #[test]
    fn an_unknown_database_or_version_is_reported() {
        let store = Store::new("create table threads(id text primary key, body blob)");
        let (all, warnings) = store.read(&Ask::default());
        assert!(all.is_empty());
        assert_eq!(warnings, ["1 the database has an unknown layout, probably from another version"]);

        let store = Store::new(FIRST);
        store.add("a", "json", NOW.replace("0.3.0", "0.9.0").as_bytes());
        let (all, warnings) = store.read(&Ask::default());
        assert_eq!(visible(&all[0]).len(), 3);
        assert_eq!(warnings, ["1 threads have an unknown version, so something in them may be missing"]);
    }

    #[test]
    fn damaged_records_are_counted_and_the_rest_is_read() {
        let store = Store::new(FIRST);
        store.add("a", "json", b"{\"messages\":[");
        store.add("b", "zstd", b"not zstd");
        store.add("c", "lz4", NOW.as_bytes());
        store.add("d", "zstd", &zstd(NOW)[..60]);
        store.add("e", "json", b"{\"version\":\"0.3.0\"}");
        store.add(
            "f",
            "json",
            br#"{"version":"0.3.0","messages":[7,{"Robot":{}},{"User":{"content":[{"Text":"good"}]}}]}"#,
        );
        let (all, warnings) = store.read(&Ask::default());
        assert_eq!(all.len(), 1);
        assert_eq!(visible(&all[0]), ["User: good"]);
        assert_eq!(
            warnings,
            ["2 messages are not in a known form and were skipped", "5 threads are damaged and were skipped"]
        );
    }

    #[test]
    fn what_cannot_be_read_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env { home: dir.path().to_owned(), ..Env::default() };
        assert!(Zed.unreadable(&env).is_empty());
        std::fs::create_dir_all(dir.path().join(".local/share/zed/threads/threads-db.1.mdb")).unwrap();
        std::fs::create_dir_all(dir.path().join(".config/zed/conversations")).unwrap();
        assert_eq!(Zed.unreadable(&env).len(), 1);
        std::fs::write(dir.path().join(".config/zed/conversations/Pond - 1.zed.json"), "{}").unwrap();
        assert_eq!(Zed.unreadable(&env).len(), 2);
    }

    /// The document is text, so it gets the damage. The database stays whole.
    #[test]
    fn damage_is_survived() {
        let ask = Ask { hidden: true, subagents: true, ..Ask::default() };
        for good in [NOW, V2, V1, V0] {
            let store = Store::new(FIRST);
            for at in (0..good.len()).step_by(7) {
                let mut bytes = good.as_bytes().to_vec();
                bytes.truncate(at);
                store.add(&format!("cut{at}"), "json", &bytes);
                bytes = good.as_bytes().to_vec();
                bytes[at] = b"\xff\"{[7"[at % 5];
                store.add(&format!("bad{at}"), "json", &bytes);
                let mut packed = zstd(good);
                let place = at % packed.len();
                packed[place] ^= 0x55;
                store.add(&format!("zst{at}"), "zstd", &packed);
            }
            for (from, to) in [("\":\"", "\":7,\"x\":\""), ("\":{", "\":[],\"x\":{"), ("\":[", "\":null,\"x\":[")] {
                for (at, _) in good.match_indices(from) {
                    let text = format!("{}{to}{}", &good[..at], &good[at + from.len()..]);
                    store.add(&format!("swap{at}{to}"), "json", text.as_bytes());
                }
            }
            let (all, warnings) = store.read(&ask);
            assert!(!all.is_empty() && !warnings.is_empty());
        }
    }

    #[test]
    fn the_exclusion_list_hears_every_column() {
        let store = Store::new(&format!("{FIRST}{LATER}"));
        store.add("a", "zstd", &zstd(&NOW.replacen('{', "{\"odd\":\"Juniper Bay\",", 1)));
        store.add("b", "json", NOW.as_bytes());
        store.add("c", "zstd", b"no zstd");
        let (heard, lost) = listen_to(&Zed, store.0.path());
        assert_eq!(heard, ["a"]);
        assert!(!lost.unit && lost.names.iter().eq(["zed:c"]), "{lost:?}");
        // The sidebar has folders and titles, so without it nothing is sure.
        store.sidebar("stable", "create table t(x)");
        std::fs::write(store.0.path().join("db/0-stable/db.sqlite"), "no database, whatever the name says").unwrap();
        assert!(listen_to(&Zed, store.0.path()).1.unit);
    }
}
