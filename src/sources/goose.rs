//! Goose: one SQLite database, `sessions.db`. Before September 2025 it was one
//! JSONL file per session. Those files stay on disk after Goose imports them.
//!
//! Format, in <https://github.com/aaif-goose/goose>:
//! - folders: `crates/goose/src/config/paths.rs`. On macOS it is the XDG folder
//!   too, because `choose_app_strategy` of the `etcetera` crate says so
//! - tables and migrations 1 to 18: `crates/goose/src/session/session_manager.rs`.
//!   The tables `threads` and `thread_messages` belong to versions from April and
//!   May 2026: `crates/goose/src/session/thread_manager.rs` at commit `dd95b7bb85`
//! - messages: `crates/oi-kit-provider-types/src/conversation/message.rs`
//! - JSONL files: `crates/goose/src/session/legacy.rs`, before that
//!   `crates/goose/src/session/storage.rs` at `757ceb6109`,
//!   `crates/goose-cli/src/session.rs` and `crates/goose/src/message.rs` at
//!   `v1.0.0`, and `packages/exchange/src/exchange/message.py` at `v0.9.11`

use super::{Adapter, Ask, Named, Unit, records, stem};
use crate::context::{Ctx, Env};
use crate::db;
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use crate::time;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::value::RawValue;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

pub struct Goose;

const ID: &str = "goose";
const DATABASE: &str = "sessions.db";

/// What every version of the database has.
const TABLES: [(&str, &[&str]); 2] = [
    ("sessions", &["id", "description", "working_dir"]),
    ("messages", &["id", "session_id", "role", "content_json", "created_timestamp"]),
];

/// Names that Goose gives a session before it knows a better one.
const PLACEHOLDERS: [&str; 3] = ["CLI Session", "ACP Session", "New Chat"];

const OWNERS: db::Owners =
    db::Owners { main: &[("sessions", "id")], columns: &["session_id"], messages: &[("messages", "id")], through: &[] };

/// An object split into its fields.
type Fields<'a> = BTreeMap<String, &'a RawValue>;

impl Adapter for Goose {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Goose"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        // Goose ignores a relative path in either variable.
        let absolute = |name: &str| env.var(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let mut roots: Vec<PathBuf> = absolute("GOOSE_PATH_ROOT").into_iter().collect();
        roots.push(absolute("XDG_DATA_HOME").unwrap_or_else(|| env.home.join(".local/share")).join("goose"));
        // Versions up to 1.0.5, and the first Goose, which was written in Python.
        roots.push(env.home.join(".config/goose"));
        roots
    }

    fn files(&self) -> Vec<String> {
        // `GOOSE_PATH_ROOT` holds the data folder one level deeper.
        ["sessions/sessions.db", "sessions/*.jsonl", "data/sessions/sessions.db", "data/sessions/*.jsonl"]
            .map(String::from)
            .to_vec()
    }

    fn has_database_beside_files(&self) -> bool {
        true
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        None
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        !is_text(unit) || stem(&unit.path) == id
    }

    fn named(&self, unit: &Unit) -> Option<Named> {
        is_text(unit).then(|| Named::Whole(stem(&unit.path)))
    }

    fn owners(&self, unit: &Unit) -> Option<Vec<String>> {
        is_text(unit).then(|| vec![format!("{ID}:{}", stem(&unit.path))])
    }

    fn resume(&self) -> Option<&str> {
        Some("goose session --resume --session-id {id}")
    }

    fn root_variable(&self) -> Option<&str> {
        Some("GOOSE_PATH_ROOT")
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        if is_text(unit) {
            read_file(unit, ask, ctx, sink)
        } else {
            let ids: Vec<&str> = ask.id.as_deref().into_iter().collect();
            read_database(unit, &ids, ask, ctx, sink)
        }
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
        if is_text(unit) {
            return false;
        }
        read_database(unit, ids, ask, ctx, sink);
        true
    }
}

fn is_text(unit: &Unit) -> bool {
    super::plain(&unit.path).extension().is_some_and(|e| e == "jsonl")
}

/// The database holds this session, with everything that was said since. None when there is
/// a database that cannot be read or has unknown tables. That is reported when it is read as a unit.
fn imported(unit: &Unit, id: &str, ctx: &Ctx) -> Option<bool> {
    let mut places: Vec<PathBuf> = vec![unit.path.with_file_name(DATABASE)];
    // The file can be a link in the folder with the database.
    for root in unit.homes(None) {
        places.extend(["sessions", "data/sessions"].map(|folder| root.join(folder).join(DATABASE)));
    }
    places.sort();
    places.dedup();
    places.retain(|path| !ctx.is_absent(path));
    let all: Option<Vec<bool>> = places.iter().map(|path| is_in(path, id, ctx)).collect();
    all.map(|all| all.contains(&true))
}

fn is_in(path: &Path, id: &str, ctx: &Ctx) -> Option<bool> {
    let read = db::read(path, ctx.deadline, |db| {
        if !db::has_columns(db, &TABLES)? {
            return Ok(None);
        }
        let query = "select exists(select 1 from sessions s join messages m on m.session_id = s.id where s.id = ?1)";
        db.query_row(query, [id], |r| r.get(0)).map(Some)
    });
    read.ok().flatten()
}

fn read_file(unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
    let id = stem(&unit.path);
    let known = imported(unit, &id, ctx);
    let is_older = known == Some(true);
    if is_older && ctx.may_leave_out() {
        return;
    }
    let mut c = Conversation::new(ID, id);
    c.gone = is_older;
    if known.is_none() {
        c.is_unsure = true;
        ctx.lose(c.key());
    }
    records(ID, unit, ctx, |number, line| {
        let r: Fields = serde_json::from_str(line).ok()?;
        let get = |name: &str| r.get(name).copied();
        let Some(role) = json::cow(get("role")) else {
            // The first line describes the session. The oldest versions have none.
            if !["description", "name", "working_dir", "message_count"].iter().any(|k| r.contains_key(*k)) {
                return None;
            }
            c.titles.extend([get("name"), get("description")].into_iter().filter_map(json::string));
            c.title = title(json::string(get("name"))).or_else(|| title(json::string(get("description"))));
            if let Some(folder) = json::cow(get("working_dir")) {
                c.add_folder(&folder);
            }
            // A schedule started it. Nobody typed in it.
            c.subagent |= json::cow(get("schedule_id")).is_some();
            return Some(());
        };
        let when = json::time(get("created"));
        messages(&role, get("content"), get("metadata"), &number.to_string(), when, ask, &mut c.messages)
    });
    if !c.subagent || ask.subagents {
        sink(c);
    }
}

fn title(name: Option<String>) -> Option<String> {
    name.filter(|n| !n.trim().is_empty() && !PLACEHOLDERS.contains(&n.as_str()))
}

/// What reading a database gave, apart from the conversations.
struct Outcome {
    known: bool,
    /// Rows that do not say to which session they belong.
    nameless: u64,
    damaged: u64,
}

fn read_database(unit: &Unit, ids: &[&str], ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
    let result = db::listen_and_read_many(ID, &unit.path, &OWNERS, ids, ctx, |db, part| {
        let mut all: Vec<Conversation> = Vec::new();
        let mut outcome = Outcome { known: true, nameless: 0, damaged: 0 };
        let mut heard_threads = HashMap::new();
        if ids.is_empty() {
            outcome = rows(db, ask, part, &mut heard_threads, &mut |c| all.push(c))?;
        } else {
            for &id in ids {
                let one = Ask { id: Some(id.to_owned()), ..ask.clone() };
                let o = rows(db, &one, part, &mut heard_threads, &mut |c| all.push(c))?;
                outcome.known &= o.known;
                outcome.nameless += o.nameless;
                outcome.damaged += o.damaged;
            }
        }
        Ok((outcome, all))
    });
    let path = Some(unit.path.as_path());
    let all = match result {
        Ok((Outcome { known: false, .. }, all)) => {
            ctx.warn(ID, "the database has an unknown layout, probably from another version", path);
            all
        }
        Ok((o, all)) => {
            ctx.warn_many(ID, "sessions have damaged records and were skipped", path, o.nameless);
            ctx.note(ID, "messages are damaged and were skipped, whole or in part", path, o.damaged);
            all
        }
        Err(why) => {
            ctx.warn(ID, format!("the database {why}"), path);
            Vec::new()
        }
    };
    all.into_iter().for_each(sink);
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
    heard_threads: &mut HashMap<String, (crate::exclude::Heard, bool)>,
    sink: &mut dyn FnMut(Conversation),
) -> rusqlite::Result<Outcome> {
    if !db::has_columns(db, &TABLES)? {
        return Ok(Outcome { known: false, nameless: 0, damaged: 0 });
    }
    // Later versions added columns. A missing one reads as null.
    let column = |table: &str, name: &str, short: &str| -> rusqlite::Result<String> {
        let there = db::has_columns(db, &[(table, &[name])])?;
        Ok(if there { format!("{short}.{name}") } else { "null".into() })
    };
    let kind = column("sessions", "session_type", "s")?;
    let schedule = column("sessions", "schedule_id", "s")?;
    let name = column("sessions", "name", "s")?;
    let archived = column("sessions", "archived_at", "s")?;
    let parent = column("sessions", "parent_session_id", "s")?;
    let metadata = column("messages", "metadata_json", "m")?;
    // For two months a thread held the title and the archive mark of its session.
    let threads = db::has_columns(
        db,
        &[("sessions", &["thread_id"]), ("threads", &["id", "name", "working_dir", "archived_at"])],
    )?;
    let (thread, join) = if threads {
        ("t.name, t.working_dir, t.archived_at, s.thread_id", "left join threads t on t.id = s.thread_id")
    } else {
        ("null, null, null, null", "")
    };
    let thread_rows = [
        ("threads", "id", "select t.* from threads t where t.id = ?1"),
        ("thread_messages", "thread_id", "select t.* from thread_messages t where t.thread_id = ?1"),
    ];
    let mut about_thread = Vec::new();
    for (table, column, query) in thread_rows.into_iter().filter(|_| threads && ctx.checks()) {
        about_thread.extend(db::has_columns(db, &[(table, &[column])])?.then_some(query));
    }
    // Sessions of one thread belong together, and only a message of the thread names one.
    let mut by_thread: HashMap<String, Vec<String>> = HashMap::new();
    let may_skip = ctx.may_leave_out();
    if threads && !may_skip {
        let mut stmt = db.prepare("select thread_id, id from sessions where thread_id is not null")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if let (Some(thread), Some(id)) = (text(row, 0), text(row, 1)) {
                by_thread.entry(thread).or_default().push(id);
            }
        }
    }
    // Subagents, schedules and `goose run --no-session`: nobody typed in them.
    // A schedule from before `session_type` has the type `user`.
    let subagent =
        format!("(coalesce({kind}, 'user') in ('sub_agent', 'scheduled', 'hidden') or coalesce({schedule}, '') <> '')");
    let all = if may_skip { "cross" } else { "left" };
    // Some messages have their time in seconds and some in milliseconds.
    let query = format!(
        "select s.id, {name}, s.description, s.working_dir, {subagent}, {archived} is not null, {parent}, \
                m.id, m.role, m.content_json, m.created_timestamp, {metadata}, {thread} \
         from sessions s {join} {all} join messages m on m.session_id = s.id \
         where (?1 or not {subagent}) and (?2 is null or s.id = ?2) \
         order by s.rowid, s.id, \
                  case when m.created_timestamp > 10000000000 then m.created_timestamp / 1000.0 \
                       else m.created_timestamp end, m.id"
    );
    let mut stmt = db.prepare(&query)?;
    let mut rows = stmt.query(rusqlite::params![ask.subagents || ask.id.is_some(), ask.id])?;
    let mut current: Option<Conversation> = None;
    let (mut nameless, mut damaged) = (0, 0);
    while let Some(row) = rows.next()? {
        if ctx.expired() {
            break;
        }
        let Some(id) = text(row, 0) else {
            nameless += 1;
            continue;
        };
        if current.as_ref().is_none_or(|c| c.id != id) {
            current.take().into_iter().for_each(&mut *sink);
            let mut c = Conversation::new(ID, id);
            c.titles = [1, 2, 12].into_iter().filter_map(|i| text(row, i)).collect();
            c.title = title(text(row, 1)).or_else(|| title(text(row, 2))).or_else(|| title(text(row, 12)));
            c.subagent = row.get(4)?;
            c.archived = row.get::<_, bool>(5)? || text(row, 14).is_some();
            c.parent = db::origin(row, 6, &c.key(), ctx).filter(|p| !p.is_empty()).map(|p| format!("{ID}:{p}"));
            for folder in [text(row, 3), text(row, 13)].into_iter().flatten() {
                c.add_folder(&folder);
            }
            if let Some(thread) = text(row, 15) {
                by_thread.get(&thread).into_iter().flatten().for_each(|id| c.relate(id));
                if !about_thread.is_empty() {
                    let (heard, is_lost) = if let Some(cached) = heard_threads.get(&thread) {
                        cached.clone()
                    } else {
                        let once = ctx.one();
                        for query in &about_thread {
                            db::hear_rows(db, query, &thread, &thread, ID, &once)?;
                        }
                        ctx.absorb_fd_flags(&once);
                        let entry = (once.heard_about(&thread), !once.lost().names.is_empty());
                        if !once.expired() && !once.is_cancelled() {
                            heard_threads.insert(thread, entry.clone());
                        }
                        entry
                    };
                    if is_lost {
                        ctx.lose(c.key());
                    }
                    ctx.add_heard(&c.id, heard);
                    ctx.cancel_if_hidden(&c.id);
                }
            }
            current = Some(c);
        }
        let Some(c) = current.as_mut() else { continue };
        // A session without a message.
        let Some(key) = row.get::<_, Option<i64>>(7)? else {
            c.gone = true;
            continue;
        };
        let when = row.get::<_, f64>(10).ok().and_then(time::from_epoch);
        let content = text(row, 9);
        let content = content.as_deref().and_then(|t| serde_json::from_str::<&RawValue>(t).ok());
        let metadata = text(row, 11);
        let metadata = metadata.as_deref().and_then(|t| serde_json::from_str::<&RawValue>(t).ok());
        let role = text(row, 8).unwrap_or_default();
        if messages(&role, content, metadata, &key.to_string(), when, ask, &mut c.messages).is_none() {
            ctx.lose(c.key());
            damaged += 1;
        }
    }
    current.into_iter().for_each(sink);
    Ok(Outcome { known: true, nameless, damaged })
}

/// Turns one stored message into ours. `None` when it has no readable content.
fn messages(
    role: &str,
    content: Raw,
    metadata: Raw,
    key: &str,
    when: Option<i64>,
    ask: &Ask,
    out: &mut Vec<Message>,
) -> Option<()> {
    let content = content?;
    let blocks: Vec<&RawValue> = serde_json::from_str(content.get()).ok()?;
    // Goose marks what it adds for the model alone: context, retries, summaries.
    let unseen = metadata
        .and_then(|m| serde_json::from_str::<Fields>(m.get()).ok())
        .is_some_and(|m| m.get("userVisible").is_some_and(|v| v.get() == "false"));
    let mut said: Vec<String> = Vec::new();
    let mut hidden: Vec<Message> = Vec::new();
    let hide = |role, text: String| Message::new(key, when, role, text).hidden();
    let mut bad = false;
    for block in blocks {
        let Some((kind, fields)) = block_of(block) else {
            bad = true;
            continue;
        };
        let get = |name: &str| fields.get(name).copied();
        match kind.as_str() {
            "text" => match json::string(get("text")) {
                Some(text) if unseen || !for_user(get("annotations")) => hidden.push(hide(Role::System, text)),
                Some(text) => said.push(text),
                None => bad = true,
            },
            _ if !ask.hidden => {}
            "thinking" => hidden.extend(json::string(get("thinking")).map(|t| hide(Role::Assistant, t))),
            "reasoning" => hidden.extend(json::string(get("text")).map(|t| hide(Role::Assistant, t))),
            "toolResponse" | "toolResult" => {
                let mut texts = Vec::new();
                if let Some(value) = json::value(Some(block)) {
                    collect(&value, &mut texts);
                }
                hidden.push(Message::new(key, when, Role::Tool, texts.join("\n")).output());
            }
            "image" | "document" | "redactedThinking" => {}
            "toolRequest" | "toolUse" | "frontendToolRequest" | "toolConfirmationRequest" | "actionRequired" => {
                hidden.push(hide(Role::Tool, block.get().to_owned()));
            }
            // Notices to the user, such as an error or a finished compaction.
            _ => hidden.extend(
                json::string(get("msg")).or_else(|| json::string(get("message"))).map(|t| hide(Role::System, t)),
            ),
        }
    }
    let said = said.join("\n");
    match role {
        "assistant" if !said.trim().is_empty() => {
            out.push(Message::new(key, when, Role::Assistant, said));
        }
        "user" => match injected::typed(&said) {
            Some(typed) => {
                out.push(Message::new(key, when, Role::User, typed));
                hidden.push(hide(Role::System, injected::added(&said)));
            }
            None => hidden.push(hide(Role::System, said)),
        },
        _ => hidden.push(hide(Role::System, said)),
    }
    if ask.hidden {
        out.extend(hidden.into_iter().filter(|m| !m.text.trim().is_empty()));
    }
    (!bad).then_some(())
}

/// The kind and the fields of a block. Now it is `{"type":"text","text":…}`,
/// version 0.9 wrote `{"type":"Text",…}` and 1.0 wrote `{"Text":{"text":…}}`.
fn block_of(block: &RawValue) -> Option<(String, Fields<'_>)> {
    let fields: Fields = serde_json::from_str(block.get()).ok()?;
    let (kind, fields) = match fields.get("type") {
        Some(kind) => (json::string(Some(*kind))?, fields),
        None => {
            let (kind, inner) = fields.into_iter().next()?;
            (kind, serde_json::from_str(inner.get()).ok()?)
        }
    };
    let mut letters = kind.chars();
    let first = letters.next()?.to_ascii_lowercase();
    Some((std::iter::once(first).chain(letters).collect(), fields))
}

/// False for a text whose audience is the model alone.
fn for_user(annotations: Raw) -> bool {
    json::value(annotations)
        .and_then(|a| Some(a.get("audience")?.as_array()?.iter().any(|w| w == "user")))
        .unwrap_or(true)
}

/// The texts inside a tool result, whose shape changed with almost every version.
fn collect(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(list) => list.iter().for_each(|v| collect(v, out)),
        Value::Object(fields) => {
            for (name, v) in fields {
                match v {
                    Value::String(s) if matches!(name.as_str(), "text" | "output" | "error" | "Err") => {
                        out.push(s.clone());
                    }
                    Value::String(_) => {}
                    v => collect(v, out),
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use std::path::Path;

    /// The first database, from commit `dc292883b7`.
    const FIRST: &str = "
        CREATE TABLE schema_version (version INTEGER PRIMARY KEY, applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE sessions (
            id TEXT PRIMARY KEY, description TEXT NOT NULL DEFAULT '', working_dir TEXT NOT NULL,
            created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            extension_data TEXT DEFAULT '{}', total_tokens INTEGER, input_tokens INTEGER, output_tokens INTEGER,
            accumulated_total_tokens INTEGER, accumulated_input_tokens INTEGER, accumulated_output_tokens INTEGER,
            schedule_id TEXT, recipe_json TEXT);
        CREATE TABLE messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES sessions(id),
            role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL,
            timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP, tokens INTEGER);
        CREATE INDEX idx_messages_session ON messages(session_id);";

    /// Migrations 2 to 9.
    const TO_9: &str = "
        ALTER TABLE sessions ADD COLUMN user_recipe_values_json TEXT;
        ALTER TABLE messages ADD COLUMN metadata_json TEXT;
        ALTER TABLE sessions ADD COLUMN name TEXT DEFAULT '';
        ALTER TABLE sessions ADD COLUMN user_set_name BOOLEAN DEFAULT FALSE;
        ALTER TABLE sessions ADD COLUMN session_type TEXT NOT NULL DEFAULT 'user';
        ALTER TABLE sessions ADD COLUMN provider_name TEXT;
        ALTER TABLE sessions ADD COLUMN model_config_json TEXT;
        ALTER TABLE messages ADD COLUMN message_id TEXT;
        ALTER TABLE sessions ADD COLUMN goose_mode TEXT NOT NULL DEFAULT 'auto';";

    /// Migration 10.
    const THREADS: &str = "
        ALTER TABLE sessions ADD COLUMN thread_id TEXT;
        CREATE TABLE threads (
            id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT 'New Chat', user_set_name BOOLEAN DEFAULT FALSE,
            working_dir TEXT, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, archived_at TIMESTAMP, metadata_json TEXT DEFAULT '{}');
        CREATE TABLE thread_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT, thread_id TEXT NOT NULL REFERENCES threads(id), session_id TEXT,
            message_id TEXT, role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL,
            metadata_json TEXT DEFAULT '{}');";

    /// The tables of a new database at version 18.
    const NOW: &str = "
        CREATE TABLE sessions (
            id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', description TEXT NOT NULL DEFAULT '',
            user_set_name BOOLEAN DEFAULT FALSE, session_type TEXT NOT NULL DEFAULT 'user',
            working_dir TEXT NOT NULL, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, extension_data TEXT DEFAULT '{}',
            total_tokens INTEGER, input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER,
            cache_write_tokens INTEGER, accumulated_total_tokens INTEGER, accumulated_input_tokens INTEGER,
            accumulated_output_tokens INTEGER, accumulated_cache_read_tokens INTEGER,
            accumulated_cache_write_tokens INTEGER, accumulated_cost REAL, schedule_id TEXT, recipe_json TEXT,
            user_recipe_values_json TEXT, provider_name TEXT, model_config_json TEXT,
            goose_mode TEXT NOT NULL DEFAULT 'auto', archived_at TIMESTAMP, project_id TEXT, parent_session_id TEXT,
            system_prompt_override TEXT, system_prompt_extras_json TEXT, container_id TEXT);
        CREATE TABLE messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT, message_id TEXT, session_id TEXT NOT NULL REFERENCES sessions(id),
            role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL,
            timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP, tokens INTEGER, metadata_json TEXT);
        CREATE INDEX idx_messages_session_created ON messages(session_id, created_timestamp, id);";

    const FILE: &str = r#"{"working_dir":"/work/garden","description":"Bed planner","schedule_id":null,"message_count":4,"total_tokens":9}
{"id":"m1","role":"user","created":1893578400,"content":[{"type":"text","text":"Where do the beans go?"}]}
{"id":null,"role":"assistant","created":1893578405,"content":[{"type":"thinking","thinking":"sun first","signature":"s"},{"type":"text","text":"Next to the wall."},{"type":"toolRequest","id":"t1","toolCall":{"status":"success","value":{"name":"shell","arguments":{"command":"cat beds"}}}}]}
{"role":"user","created":1893578406,"content":[{"type":"toolResponse","id":"t1","toolResult":{"status":"success","value":[{"type":"text","text":"bed one"}]}}]}
{"role":"user","created":1893578407,"content":[{"type":"text","text":"only for the model","annotations":{"audience":["assistant"]}},{"type":"text","text":"And the peas?","annotations":{"audience":["user"]}}],"metadata":{"userVisible":true,"agentVisible":true}}
{"role":"user","created":1893578408,"content":[{"type":"text","text":"summary so far"}],"metadata":{"userVisible":false,"agentVisible":true}}
"#;

    fn database(dir: &Path, sql: &str) {
        let path = dir.join("sessions/sessions.db");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        Connection::open(path).unwrap().execute_batch(sql).unwrap();
    }

    fn read_sql(sql: &str, ask: &Ask) -> (Vec<Conversation>, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        database(dir.path(), sql);
        read_root(&Goose, dir.path(), ask)
    }

    fn hidden(c: &Conversation) -> Vec<&str> {
        c.messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect()
    }

    #[test]
    fn a_database_that_was_seen_once_counts_as_there() {
        let said = r#"{"role":"user","created":1,"content":[{"type":"text","text":"a lantern"}]}"#;
        unsure_once_the_database_is_gone(&Goose, &[("sessions/a.jsonl", said)], "sessions/sessions.db");
    }

    #[test]
    fn reads_a_session_file() {
        let (all, warnings) = read_files(&Goose, &[("sessions/20300102_1.jsonl", FILE.as_bytes())], &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        let c = &all[0];
        assert_eq!((c.id.as_str(), c.title.as_deref(), c.subagent), ("20300102_1", Some("Bed planner"), false));
        assert_eq!(c.folders, ["/work/garden"]);
        assert_eq!(visible(c), ["User: Where do the beans go?", "Assistant: Next to the wall.", "User: And the peas?"]);
        assert_eq!((c.messages[0].key.as_str(), c.messages[0].time), ("2", time::parse("2030-01-02T10:00:00Z")));
        assert_eq!(c.messages.len(), 3);
    }

    #[test]
    fn hidden_text_comes_only_when_asked() {
        let ask = Ask { hidden: true, ..Ask::default() };
        let (all, _) = read_files(&Goose, &[("sessions/a.jsonl", FILE.as_bytes())], &ask);
        let got = hidden(&all[0]);
        assert_eq!((got[0], got[2], got[3], got[4]), ("sun first", "bed one", "only for the model", "summary so far"));
        assert!(got[1].contains("cat beds"));
        assert_eq!(got.len(), 5);
        assert_eq!(visible(&all[0]).len(), 3);
    }

    #[test]
    fn reads_files_from_before_there_was_a_first_line() {
        let python = r#"{"role":"user","id":"msg_1","created":1893578400,"content":[{"text":"Plan a pond","type":"Text"}]}
{"role":"assistant","id":"msg_2","created":1893578401,"content":[{"text":"How deep?","type":"Text"},{"id":"t","name":"shell","parameters":{"command":"ls ponds"},"is_error":false,"error_message":null,"type":"ToolUse"}]}
{"role":"user","id":"msg_3","created":1893578402,"content":[{"tool_use_id":"t","output":"pond.txt","is_error":false,"type":"ToolResult"}]}
"#;
        let one = r#"{"role":"user","created":1893578400,"content":[{"Text":{"text":"Plan a pond","annotations":null}}]}
{"role":"assistant","created":1893578401,"content":[{"Text":{"text":"How deep?"}},{"ToolRequest":{"id":"t","tool_call":{"status":"success","value":{"name":"shell","arguments":{"command":"ls ponds"}}}}}]}
{"role":"user","created":1893578402,"content":[{"ToolResponse":{"id":"t","tool_result":{"status":"success","value":[{"type":"text","text":"pond.txt"}]}}}]}
"#;
        for text in [python, one] {
            let ask = Ask { hidden: true, ..Ask::default() };
            let (all, warnings) = read_files(&Goose, &[("sessions/pond.jsonl", text.as_bytes())], &ask);
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(visible(&all[0]), ["User: Plan a pond", "Assistant: How deep?"]);
            let got = hidden(&all[0]);
            assert!(got.len() == 2 && got[0].contains("ls ponds") && got[1] == "pond.txt", "{got:?}");
            assert_eq!(all[0].title, None);
        }
    }

    #[test]
    fn reads_the_first_database() {
        let rows = r#"insert into sessions(id, description, working_dir) values('s1', 'Bed planner', '/work/garden');
            insert into sessions(id, description, working_dir, schedule_id) values('s2', 'Nightly', '/work', 'job');
            insert into messages(session_id, role, content_json, created_timestamp) values
              ('s1', 'assistant', '[{"type":"text","text":"By the wall."}]', 1893578405),
              ('s1', 'user', '[{"type":"text","text":"Where do the beans go?"}]', 1893578400000),
              ('s2', 'user', '[{"type":"text","text":"water them"}]', 1893578400);"#;
        for later in ["", TO_9] {
            let (all, warnings) = read_sql(&format!("{FIRST}{later}{rows}"), &Ask::default());
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].title.as_deref(), Some("Bed planner"));
            assert_eq!(all[0].folders, ["/work/garden"]);
            assert_eq!(visible(&all[0]), ["User: Where do the beans go?", "Assistant: By the wall."]);
            assert_eq!(all[0].messages[0].time, time::parse("2030-01-02T10:00:00Z"));
            assert_eq!(all[0].messages[0].key, "2");
        }
    }

    #[test]
    fn a_thread_names_and_archives_its_session() {
        let rows = r#"insert into threads(id, name, working_dir, archived_at) values('t1', 'Pond', '/work/pond', '2030-01-03');
            insert into sessions(id, name, working_dir, session_type, thread_id) values('s1', 'ACP Session', '/work', 'acp', 't1');
            insert into sessions(id, name, working_dir) values('s2', 'CLI Session', '/work');
            insert into messages(session_id, role, content_json, created_timestamp) values
              ('s1', 'user', '[{"type":"text","text":"How deep?"}]', 1893578400),
              ('s2', 'user', '[{"type":"text","text":"Hello"}]', 1893578400);"#;
        let (all, warnings) = read_sql(&format!("{FIRST}{TO_9}{THREADS}{rows}"), &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!((all[0].title.as_deref(), all[0].archived), (Some("Pond"), true));
        assert_eq!(all[0].folders, ["/work", "/work/pond"]);
        assert_eq!((all[1].title.as_deref(), all[1].archived), (None, false));
    }

    #[test]
    fn only_a_search_that_needs_relations_collects_the_other_sessions_of_a_thread() {
        let db = Connection::open_in_memory().unwrap();
        let data = r#"insert into threads(id) values('t1');
            insert into sessions(id, working_dir, thread_id) values('s1', '/w', 't1'), ('s2', '/w', 't1');
            insert into messages(session_id, role, content_json, created_timestamp) values
              ('s1', 'user', '[{"type":"text","text":"A pond"}]', 1893578400);"#;
        db.execute_batch(&format!("{FIRST}{TO_9}{THREADS}{data}")).unwrap();
        let family = |ctx: &Ctx| {
            let mut found = Vec::new();
            rows(&db, &Ask::default(), ctx, &mut HashMap::new(), &mut |c| found.push(c)).unwrap();
            assert_eq!(found[0].id, "s1");
            found.remove(0).family
        };
        let ctx = Ctx::new(Env::default(), None);
        assert_eq!(family(&ctx.ruled()), ["goose:s2"]);
        assert!(family(&ctx).is_empty());
    }

    const CURRENT_ROWS: &str = r#"
        insert into sessions(id, name, working_dir, archived_at) values('s1', 'Beans', '/work/garden', '2030-01-03 10:00:00');
        insert into sessions(id, name, working_dir, session_type, parent_session_id) values('s2', 'helper', '/work', 'sub_agent', 's1');
        insert into sessions(id, name, working_dir, session_type) values('s3', 'CLI Session', '/work', 'hidden');
        insert into messages(session_id, role, content_json, created_timestamp, metadata_json) values
          ('s1', 'user', '[{"type":"text","text":"<turn-context>noon</turn-context>"}]', 1893578399, '{"userVisible":false,"agentVisible":true,"turnContext":true}'),
          ('s1', 'user', '[{"type":"text","text":"Where?"}]', 1893578400, '{"userVisible":true,"agentVisible":false}'),
          ('s1', 'assistant', '[{"type":"systemNotification","notificationType":"inlineMessage","msg":"compacted"},{"type":"text","text":"There."}]', 1893578401, null),
          ('s1', 'user', '[{"type":"toolResponse","id":"t","toolResult":{"status":"success","value":{"content":[{"type":"text","text":"bed one"}],"isError":false}}}]', 1893578402, null),
          ('s2', 'user', '[{"type":"text","text":"look"}]', 1893578403, null),
          ('s3', 'user', '[{"type":"text","text":"probe"}]', 1893578403, null);"#;

    #[test]
    fn reads_the_current_database() {
        let sql = format!("{NOW}{CURRENT_ROWS}");
        let (all, warnings) = read_sql(&sql, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].title.as_deref(), all[0].archived, all[0].subagent), (Some("Beans"), true, false));
        assert_eq!(visible(&all[0]), ["User: Where?", "Assistant: There."]);
        assert_eq!(all[0].messages.len(), 2);

        let (all, _) = read_sql(&sql, &Ask { hidden: true, subagents: true, ..Ask::default() });
        assert_eq!(hidden(&all[0]), ["<turn-context>noon</turn-context>", "compacted", "bed one"]);
        assert_eq!((all[1].subagent, all[1].parent.as_deref()), (true, Some("goose:s1")));
        assert!(all[2].subagent);

        let (all, _) = read_sql(&sql, &Ask { id: Some("s2".into()), ..Ask::default() });
        assert_eq!(all.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["s2"]);
    }

    #[test]
    fn an_imported_file_is_not_read_twice() {
        let dir = tempfile::tempdir().unwrap();
        database(
            dir.path(),
            &format!("{NOW}{CURRENT_ROWS}insert into sessions(id, working_dir) values('empty', '/w');"),
        );
        for name in ["s1", "empty", "other"] {
            std::fs::write(dir.path().join(format!("sessions/{name}.jsonl")), FILE).unwrap();
        }
        let (all, _) = read_root(&Goose, dir.path(), &Ask::default());
        let got: Vec<_> = all.iter().map(|c| (c.id.as_str(), c.archived)).collect();
        assert_eq!(got, [("empty", false), ("other", false), ("s1", true)]);
    }

    #[test]
    fn an_unknown_database_is_reported() {
        let (all, warnings) = read_sql("create table sessions(id text, blob text)", &Ask::default());
        assert!(all.is_empty());
        assert_eq!(warnings, ["1 the database has an unknown layout, probably from another version"]);
        let (_, warnings) =
            read_files(&Goose, &[("sessions/sessions.db", b"not a database at all, just text")], &Ask::default());
        assert_eq!(warnings, ["1 the database is not a SQLite database"]);
    }

    #[test]
    fn damaged_records_are_counted_and_the_rest_is_read() {
        let rows = r#"insert into sessions(id, name, working_dir) values('s1', 'Beans', x'ff00');
            insert into messages(session_id, role, content_json, created_timestamp) values
              ('s1', 'user', '[{"type":"text"', 1893578400),
              ('s1', 'user', x'00ff', 1893578400),
              ('s1', 'user', '{}', 'soon'),
              ('s1', 'user', '[{"type":"text","text":"good"}]', 1893578401);"#;
        let (all, warnings) = read_sql(&format!("{NOW}{rows}"), &Ask::default());
        assert_eq!(visible(&all[0]), ["User: good"]);
        assert_eq!(warnings, ["3 messages are damaged and were skipped, whole or in part"]);

        let text = "{\"working_dir\":\"/w\"}\nnot json\n{\"x\":1}\n{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"good\"}]}\n{\"role\":\"us";
        let (all, warnings) = read_files(&Goose, &[("sessions/s.jsonl", text.as_bytes())], &Ask::default());
        assert_eq!(visible(&all[0]), ["User: good"]);
        assert!(warnings.iter().any(|w| w.starts_with("1 last lines")), "{warnings:?}");
        assert!(warnings.iter().any(|w| w.starts_with("2 lines")), "{warnings:?}");
    }

    #[test]
    fn a_scheduled_file_counts_as_a_subagent() {
        let text = FILE.replace("\"schedule_id\":null", "\"schedule_id\":\"job\"");
        let files = [("data/sessions/a.jsonl", text.as_bytes())];
        assert!(read_files(&Goose, &files, &Ask::default()).0.is_empty());
        assert!(read_files(&Goose, &files, &Ask { subagents: true, ..Ask::default() }).0[0].subagent);
    }

    #[test]
    fn finds_the_folders() {
        let mut env = Env { home: "/home/me".into(), ..Env::default() };
        assert_eq!(
            Goose.default_roots(&env),
            ["/home/me/.local/share/goose", "/home/me/.config/goose"].map(PathBuf::from)
        );
        env.vars = [("GOOSE_PATH_ROOT", "/g"), ("XDG_DATA_HOME", "/d")].map(|(k, v)| (k.into(), v.into())).into();
        assert_eq!(Goose.default_roots(&env), ["/g", "/d/goose", "/home/me/.config/goose"].map(PathBuf::from));
        env.vars = [("GOOSE_PATH_ROOT", "g"), ("XDG_DATA_HOME", "d")].map(|(k, v)| (k.into(), v.into())).into();
        assert_eq!(Goose.default_roots(&env).len(), 2);
    }

    #[test]
    fn damage_is_survived() {
        survives_damage(&Goose, "sessions/a.jsonl", FILE.as_bytes());
    }

    #[test]
    fn the_exclusion_list_hears_every_column() {
        let dir = tempfile::tempdir().unwrap();
        let row = |id: &str, recipe: &str, content: &str| {
            format!(
                "insert into sessions(id, working_dir, recipe_json) values('{id}', '/w', '{recipe}');
                 insert into messages(session_id, role, content_json, created_timestamp) values('{id}', 'user', '{content}', 1);"
            )
        };
        let hello = r#"[{"type":"text","text":"hello"}]"#;
        let rows = [
            row("a", "\"Juniper Bay\"", hello),
            row("b", "", hello),
            row("c", "", "no json"),
            row("d", "{\"x\":\"Juni", hello),
        ]
        .concat();
        database(dir.path(), &format!("{FIRST}{rows}"));
        let (heard, lost) = listen_to(&Goose, dir.path());
        assert_eq!(heard, ["a"]);
        assert!(!lost.unit && lost.names.iter().eq(["goose:c", "goose:d"]), "{lost:?}");
    }

    #[test]
    fn thread_rows_are_heard_once_per_database_read_and_applied_to_each_session() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut db = Connection::open_in_memory().unwrap();
        let data = r#"
            insert into threads(id, name, working_dir) values('t1', 'Shared', '/w/garden');
            insert into threads(id, name, working_dir) values('t2', 'Damaged', '/w/garden');
            insert into thread_messages(thread_id, session_id, role, content_json, created_timestamp) values
              ('t1', 's1', 'user', '[{"type":"text","text":"Juniper Bay"}]', 1),
              ('t2', 's4', 'user', '{"broken":', 1);
            insert into sessions(id, working_dir, thread_id) values
              ('s1', '/w/garden', 't1'),
              ('s2', '/w/garden', 't1'),
              ('s3', '/w/garden', 't1'),
              ('s4', '/w/garden', 't2'),
              ('s5', '/w/garden', 't2');
            insert into messages(session_id, role, content_json, created_timestamp) values
              ('s1', 'user', '[{"type":"text","text":"one"}]', 1),
              ('s2', 'user', '[{"type":"text","text":"two"}]', 2),
              ('s3', 'user', '[{"type":"text","text":"three"}]', 3),
              ('s4', 'user', '[{"type":"text","text":"four"}]', 4),
              ('s5', 'user', '[{"type":"text","text":"five"}]', 5);"#;
        db.execute_batch(&format!("{FIRST}{TO_9}{THREADS}{data}")).unwrap();

        let thread_msg_queries = Arc::new(AtomicUsize::new(0));
        let counter = thread_msg_queries.clone();
        db.set_prepared_statement_cache_capacity(0);
        db.authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
            if let rusqlite::hooks::AuthAction::Read { table_name, column_name } = ctx.action
                && table_name == "thread_messages"
                && column_name == "content_json"
            {
                counter.fetch_add(1, Ordering::Relaxed);
            }
            rusqlite::hooks::Authorization::Allow
        }))
        .unwrap();

        let list = Arc::new(
            crate::exclude::Exclusions::load(None, Some("[[terms]]\nwords = [\"Juniper Bay\"]\n"), &Env::default())
                .unwrap(),
        );
        let ctx = Ctx::new(Env::default(), None).quiet(Some(list));
        let mut found = Vec::new();
        let mut heard_threads = HashMap::new();
        for id in ["s1", "s2", "s3", "s4", "s5"] {
            let one = Ask { id: Some(id.to_owned()), ..Ask::default() };
            rows(&db, &one, &ctx, &mut heard_threads, &mut |c| found.push(c)).unwrap();
        }
        assert_eq!(found.len(), 5);
        // Each session in t1 gets its own heard state; t2's sessions get lost markers without t1's word.
        for id in ["s1", "s2", "s3"] {
            assert!(!ctx.heard(id).is_empty(), "{id} should hear thread word");
        }
        for id in ["s4", "s5"] {
            assert!(ctx.heard(id).is_empty(), "{id} should not inherit t1 word");
        }
        let lost = ctx.lost();
        assert!(lost.names.contains("goose:s4") && lost.names.contains("goose:s5"), "{lost:?}");
        assert!(!lost.names.contains("goose:s1"), "{lost:?}");
        // Two threads => thread_messages queried once per thread, not once per session.
        assert_eq!(thread_msg_queries.load(Ordering::Relaxed), 2);
    }
}
