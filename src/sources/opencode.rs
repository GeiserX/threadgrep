//! OpenCode. Three layouts exist, and one data folder can hold all of them,
//! because each version copies the older data and leaves it in place:
//!
//! - until 1.1, a JSON file for each session, message and part, first below
//!   `project/<name>/storage/session`, later below `storage`;
//! - from 1.2, SQLite with the tables `session`, `message` and `part`;
//! - from 2.0, the tables `session_v2`, `session_message` and `session_part`.
//!
//! Format, in <https://github.com/anomalyco/opencode>: `packages/core/src/database/migration`,
//! `packages/core/src/database/v1-migration.bun.ts`, `packages/core/src/session/sql.ts`,
//! `packages/schema/src/session-message.ts`, `packages/schema/src/v1/session.ts` and
//! `packages/cli/src/database-path.ts`. For the JSON files, `packages/opencode/src/storage/storage.ts`
//! and `packages/opencode/src/session/message.ts` at the tags v0.1.40 to v1.1.30, and
//! `packages/opencode/src/storage/json-migration.ts` at v1.2.24.

use super::{Adapter, Ask, Unit, copies, names_in, side_file, stem};
use crate::context::{Ctx, Env};
use crate::db;
use crate::exclude::Spot;
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub struct OpenCode;

const ID: &str = "opencode";

impl Adapter for OpenCode {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "OpenCode"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let data = env.xdg("XDG_DATA_HOME", ".local/share", "opencode");
        // The variable names a database file, relative to the data folder.
        let file = env.var("OPENCODE_DB").filter(|f| *f != ":memory:").map(|f| data.join(f));
        std::iter::once(data).chain(file).collect()
    }

    /// Test channels of OpenCode put their name into the database's name.
    fn files(&self) -> Vec<String> {
        ["opencode*.db", "storage/session/*/*.json", "project/*/storage/session/info/*.json"].map(String::from).to_vec()
    }

    fn has_database_beside_files(&self) -> bool {
        true
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        None
    }

    fn resume(&self) -> Option<&str> {
        Some("opencode --session {id}")
    }

    fn id_in_name(&self, unit: &Unit) -> Option<String> {
        is_json(&unit.path).then(|| stem(&unit.path))
    }

    fn looks_beside(&self) -> bool {
        true
    }

    /// Every message has a folder for its parts.
    fn beside(&self, unit: &Unit, id: &str, ctx: &Ctx) -> Vec<PathBuf> {
        let Some((messages, parts, _, first)) = folders(&unit.path, id).filter(|_| is_json(&unit.path)) else {
            return vec![];
        };
        let mut out = vec![unit.path.with_file_name(id)];
        if first {
            out.push(parts);
        } else {
            out.extend(names_in(ID, &messages, ctx).iter().map(|name| parts.join(stem(Path::new(name)))));
        }
        out.push(messages);
        out
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        if is_json(&unit.path) {
            if let Some(c) = session_file(unit, ask, ctx) {
                sink(c);
            }
            return;
        }
        let ids: Vec<&str> = ask.id.as_deref().into_iter().collect();
        read_database_ids(unit, &ids, ask, ctx, sink);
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
        if is_json(&unit.path) {
            return false;
        }
        read_database_ids(unit, ids, ask, ctx, sink);
        true
    }
}

fn read_database_ids(unit: &Unit, ids: &[&str], ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
    let path = Some(unit.path.as_path());
    let result = db::listen_and_read_many(ID, &unit.path, &OWNERS, ids, ctx, |db, part| {
        let mut found = Found::default();
        if ids.is_empty() {
            database(db, ask, part, &mut found)?;
            leave_to_files(db, unit, ask, part, &mut found.all)?;
        } else {
            for &id in ids {
                let one = Ask { id: Some(id.to_owned()), ..ask.clone() };
                let before = found.all.len();
                database(db, &one, part, &mut found)?;
                if found.all.len() > before {
                    let mut added = found.all.split_off(before);
                    leave_to_files(db, unit, &one, part, &mut added)?;
                    found.all.extend(added);
                }
            }
        }
        Ok(found)
    });
    let found = match result {
        Ok(found) => found,
        Err(why) => {
            ctx.warn(ID, format!("the database {why}"), path);
            Found::default()
        }
    };
    if found.strange {
        ctx.warn(ID, "the database has an unknown layout, probably from another version", path);
    }
    ctx.note(ID, "records in the database are damaged and were skipped", path, found.bad);
    ctx.note(ID, "messages have an unknown kind and were skipped", path, found.unknown);
    found.all.into_iter().for_each(sink);
}
/// Somebody can have compressed the file.
fn is_json(path: &Path) -> bool {
    super::plain(path).extension().is_some_and(|e| e == "json")
}

/// The title that a session has until it gets a real one.
fn is_no_title(title: &str) -> bool {
    let rest = ["New session - ", "New Session - ", "Child session - "].iter().find_map(|p| title.strip_prefix(p));
    title.trim().is_empty()
        || rest.is_some_and(|r| r.len() == 24 && r.ends_with('Z') && crate::time::parse(r).is_some())
}

fn session(id: String, parent: Option<String>, folder: &str, title: Option<String>, archived: bool) -> Conversation {
    let mut c = Conversation::new(ID, id);
    c.parent = parent.filter(|p| !p.is_empty()).map(|p| format!("{ID}:{p}"));
    // Only a subagent has a parent. A fork records its origin elsewhere.
    c.subagent = c.parent.is_some();
    c.titles.extend(title.clone());
    c.title = title.filter(|t| !is_no_title(t));
    c.archived = archived;
    c.add_folder(folder);
    c
}

const OWNERS: db::Owners = db::Owners {
    main: &[("session", "id"), ("session_v2", "id")],
    // The log of all changes names the session in `aggregate_id`.
    columns: &["session_id", "aggregate_id"],
    messages: &[("message", "id"), ("session_message", "id"), ("part", "message_id"), ("session_part", "message_id")],
    through: &[("part", "message_id", "message"), ("session_part", "message_id", "session_message")],
};

/// Collects the messages of one conversation.
struct Talk<'a> {
    c: &'a mut Conversation,
    hidden: bool,
    /// Every reply repeats the system prompt. It is kept once.
    system: String,
    /// Folders that no shown message names first, such as those of a copy.
    more: Vec<String>,
}

impl Talk<'_> {
    /// They can hide the conversation. They do not make its folder known.
    fn add_more(self) {
        if !self.c.folders.is_empty() {
            self.more.iter().for_each(|f| self.c.add_folder(f));
        }
    }

    fn say(&mut self, key: &str, when: Option<i64>, role: Role, text: String) {
        if !text.trim().is_empty() {
            self.c.messages.push(Message::new(key, when, role, text));
        }
    }

    fn hide(&mut self, key: &str, when: Option<i64>, role: Role, text: Option<String>) {
        if let Some(text) = text.filter(|t| self.hidden && !t.trim().is_empty()) {
            self.c.messages.push(Message::new(key, when, role, text).hidden());
        }
    }

    fn output(&mut self, key: &str, when: Option<i64>, text: Option<String>) {
        if let Some(text) = text.filter(|t| self.hidden && !t.trim().is_empty()) {
            self.c.messages.push(Message::new(key, when, Role::Tool, text).output());
        }
    }

    fn user(&mut self, key: &str, when: Option<i64>, text: String) {
        match injected::typed(&text).map(|t| t.into_owned()) {
            Some(typed) => {
                self.say(key, when, Role::User, typed);
                self.hide(key, when, Role::System, Some(injected::added(&text)));
            }
            None => self.hide(key, when, Role::System, Some(text)),
        }
    }

    fn tool(&mut self, key: &str, when: Option<i64>, state: Raw) {
        if !self.hidden {
            return;
        }
        let Some(s) = state.and_then(|s| serde_json::from_str::<ToolState>(s.get()).ok()) else { return };
        for raw in [s.input, s.args] {
            self.hide(key, when, Role::Tool, plain(raw));
        }
        for raw in [s.output, s.result, s.error] {
            self.output(key, when, plain(raw));
        }
        self.output(key, when, Some(texts(s.content)));
    }
}

/// A text as it is, anything else as JSON.
fn plain(raw: Raw) -> Option<String> {
    json::string(raw).or_else(|| Some(raw?.get().to_owned()))
}

/// The texts in a list of strings or of parts.
fn texts(list: Raw) -> String {
    let text =
        |raw| json::string(Some(raw)).or_else(|| json::string(serde_json::from_str::<Part>(raw.get()).ok()?.text));
    json::list(list).into_iter().filter_map(text).collect::<Vec<_>>().join("\n")
}

/// One value inside a JSON object.
fn inner(raw: Raw, path: &str) -> Option<serde_json::Value> {
    json::value(raw)?.pointer(path).cloned()
}

fn inner_text(raw: Raw, path: &str) -> Option<String> {
    inner(raw, path)?.as_str().map(str::to_owned)
}

#[derive(Deserialize)]
struct ToolState<'a> {
    #[serde(borrow)]
    input: Raw<'a>,
    #[serde(borrow)]
    output: Raw<'a>,
    #[serde(borrow)]
    error: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    // The names of early 2025.
    #[serde(borrow)]
    args: Raw<'a>,
    #[serde(borrow)]
    result: Raw<'a>,
}

#[derive(Deserialize)]
struct Part<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    synthetic: Raw<'a>,
    #[serde(borrow)]
    ignored: Raw<'a>,
    #[serde(borrow)]
    prompt: Raw<'a>,
    #[serde(borrow)]
    state: Raw<'a>,
    #[serde(borrow, rename = "toolInvocation")]
    invocation: Raw<'a>,
}

/// A message of version 1, from a file or from the table `message`.
#[derive(Deserialize)]
struct Info<'a> {
    #[serde(borrow)]
    role: Raw<'a>,
    #[serde(borrow)]
    time: Raw<'a>,
    #[serde(borrow)]
    path: Raw<'a>,
    #[serde(borrow)]
    summary: Raw<'a>,
    #[serde(borrow)]
    system: Raw<'a>,
    // Early 2025: the parts are in the message, and the rest is one level down.
    #[serde(borrow)]
    metadata: Raw<'a>,
    #[serde(borrow)]
    parts: Raw<'a>,
}

impl Info<'_> {
    fn created(&self) -> Option<i64> {
        let time = inner(self.time, "/created").or_else(|| inner(self.metadata, "/time/created"));
        json::value_time(time.as_ref())
    }

    fn folders(&self) -> impl Iterator<Item = String> {
        [inner_text(self.path, "/cwd"), inner_text(self.metadata, "/assistant/path/cwd")].into_iter().flatten()
    }
}

/// Adds what a message of version 1 says about the conversation, and returns
/// how to read its parts. `None` when it has no role.
fn info(talk: &mut Talk, key: &str, when: Option<i64>, m: &Info) -> Option<Reader> {
    let role = json::cow(m.role);
    let user = role.as_deref() == Some("user");
    let mut folders = m.folders();
    if !user && role.as_deref() != Some("assistant") {
        talk.more.extend(folders);
        return None;
    }
    folders.next().iter().for_each(|f| talk.c.add_folder(f));
    talk.more.extend(folders);
    if talk.hidden {
        let old = inner(m.metadata, "/assistant/system")
            .map(|v| v.as_array().into_iter().flatten().filter_map(|t| t.as_str()).collect::<Vec<_>>().join("\n"));
        let system = json::string(m.system).or(old).unwrap_or_else(|| texts(m.system));
        if system != talk.system {
            talk.hide(key, when, Role::System, Some(system.clone()));
            talk.system = system;
        }
    }
    // For a user message, `summary` is an object about changed files.
    let summary = json::flag(m.summary) || inner(m.metadata, "/assistant/summary").is_some_and(|s| s == true);
    Some(Reader { user, summary })
}

struct Reader {
    user: bool,
    summary: bool,
}

impl Reader {
    /// `None` when the part is not valid.
    fn part(&self, talk: &mut Talk, key: &str, when: Option<i64>, part: &str) -> Option<()> {
        let p: Part = serde_json::from_str(part).ok()?;
        match &*json::cow(p.kind)? {
            "text" => {
                let text = json::string(p.text)?;
                if self.summary || json::flag(p.synthetic) || json::flag(p.ignored) {
                    talk.hide(key, when, Role::System, Some(text));
                } else if self.user {
                    talk.user(key, when, text);
                } else {
                    talk.say(key, when, Role::Assistant, text);
                }
            }
            "reasoning" => talk.hide(key, when, Role::Assistant, json::string(p.text)),
            // The prompt that a command gave to a subagent.
            "subtask" => talk.hide(key, when, Role::System, json::string(p.prompt)),
            "tool" => talk.tool(key, when, p.state),
            "tool-invocation" => talk.tool(key, when, p.invocation),
            // Files, snapshots and step marks have no text of their own.
            _ => {}
        }
        Some(())
    }
}

/// The data of a message of version 2, without its type.
#[derive(Deserialize)]
struct Data<'a> {
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    command: Raw<'a>,
    #[serde(borrow)]
    output: Raw<'a>,
    #[serde(borrow)]
    summary: Raw<'a>,
    #[serde(borrow)]
    location: Raw<'a>,
    #[serde(borrow)]
    previous: Raw<'a>,
}

#[derive(Default)]
struct Found {
    all: Vec<Conversation>,
    /// A table is there, but not as this adapter knows it.
    strange: bool,
    bad: u64,
    unknown: u64,
}

impl Found {
    fn trouble(&self) -> u64 {
        self.bad + self.unknown
    }
}

const SESSION: &[&str] = &["id", "parent_id", "directory", "title", "time_updated", "time_archived"];
const PROJECTED: &[&str] = &["id", "session_id", "type", "time_created", "data"];
/// Version 2 parks messages here while it converts an older database.
const PARKED: &str = "migration_v1_api_message";

/// Whether this table has these columns. None when there is no such table.
fn is_known(db: &Connection, table: &str, columns: &[&str]) -> rusqlite::Result<Option<bool>> {
    let sql = "select exists(select 1 from sqlite_master where type = 'table' and name = ?1)";
    let is_there: bool = db.query_row(sql, [table], |r| r.get(0))?;
    is_there.then(|| db::has_columns(db, &[(table, columns)])).transpose()
}

/// Adds the titles that a session had before, from the log of all changes.
fn old_titles(db: &Connection, c: &mut Conversation) -> rusqlite::Result<()> {
    let mut stmt = db.prepare_cached(
        "select case when json_valid(data) then json_extract(data, '$.info.title') end \
         from event where aggregate_id = ?1 and data like '%\"title\"%'",
    )?;
    let mut rows = stmt.query([&c.id])?;
    while let Some(row) = rows.next()? {
        // Half an emoji in the JSON makes a text that is not valid UTF-8.
        if let rusqlite::types::ValueRef::Text(title) = row.get_ref(0)? {
            c.titles.push(String::from_utf8_lossy(title).into_owned());
        }
    }
    Ok(())
}

fn database(db: &Connection, ask: &Ask, ctx: &Ctx, found: &mut Found) -> rusqlite::Result<()> {
    let mut known = |table: &str, columns: &[&str]| -> rusqlite::Result<bool> {
        let ok = is_known(db, table, columns)?;
        found.strange |= ok == Some(false);
        Ok(ok == Some(true))
    };
    let new = known("session_v2", SESSION)?;
    let old = known("session", SESSION)?;
    let projected = known("session_message", PROJECTED)?;
    let parts = known("session_part", &["message_id", "ordinal", "data"])?;
    let messages = known("message", &["id", "session_id", "time_created", "data"])?
        && known("part", &["id", "message_id", "data"])?;
    let parked = known(PARKED, PROJECTED)?;
    let kv = new && known("kv", &["key", "value", "time_updated"])?;
    found.strange |= !(new && projected || old && (messages || projected));

    let run = Run { db, ask, ctx };
    let logs = ask.old_titles && db::has_columns(db, &[("event", &["aggregate_id", "data"])])?;
    if new && projected {
        for mut c in run.sessions("session_v2", "0")? {
            let before = found.trouble();
            if logs {
                old_titles(db, &mut c)?;
            }
            run.projected("session_message", parts, &mut c, found)?;
            if found.trouble() > before {
                ctx.lose(c.key());
            }
            found.all.push(c);
        }
    }
    if !old {
        return Ok(());
    }
    // Version 2 converts each session once and keeps the old row. After that,
    // an old row without a new one belongs to a session that was deleted. But
    // a version 1 that still runs on this database goes on writing old rows.
    let done = "select time_updated from kv where key = 'migration.v1-v2' and value like '%\"completed\"%'";
    let done: Option<i64> = if kv { db.query_row(done, [], |r| r.get(0)).optional()? } else { None };
    let gone = match done {
        Some(done) => format!("s.time_updated <= {done}"),
        None if new => "s.id in (select id from session_v2)".into(),
        None => "0".into(),
    };
    for mut c in run.sessions("session", &gone)? {
        let before = found.trouble();
        if logs {
            old_titles(db, &mut c)?;
        }
        let mut any = messages && run.messages(&mut c, found)?;
        // Sessions of the first version 2 are only here.
        for (table, there) in [("session_message", projected), (PARKED, parked)] {
            any = any || there && run.projected(table, false, &mut c, found)?;
        }
        if found.trouble() > before {
            ctx.lose(c.key());
        }
        found.all.push(c);
    }
    Ok(())
}

struct Run<'a> {
    db: &'a Connection,
    ask: &'a Ask,
    ctx: &'a Ctx,
}

impl Run<'_> {
    /// `gone` is the condition for a session that is not shown.
    fn sessions(&self, table: &str, gone: &str) -> rusqlite::Result<Vec<Conversation>> {
        // Version 1 does not record the origin of a fork.
        let fork = db::has_columns(self.db, &[(table, &["fork_session_id"])])?;
        let fork = if fork { "s.fork_session_id" } else { "null" };
        let query = format!(
            "select s.id, s.parent_id, s.directory, s.title, s.time_archived is not null, {fork}, {gone} from {table} s \
             where (?1 or s.parent_id is null) and (?2 is null or s.id = ?2) and (?3 or not {gone}) order by s.rowid"
        );
        let mut stmt = self.db.prepare(&query)?;
        let subagents = self.ask.subagents || self.ask.id.is_some();
        let rows = stmt.query_map(rusqlite::params![subagents, self.ask.id, !self.ctx.may_leave_out()], |row| {
            // A value of another type reads as missing.
            let text = |i| row.get::<_, Option<String>>(i).ok().flatten();
            let id: String = row.get(0)?;
            let key = format!("{ID}:{id}");
            let origin = |i| db::origin(row, i, &key, self.ctx);
            let mut c = session(id, origin(1), &text(2).unwrap_or_default(), text(3), row.get(4)?);
            origin(5).into_iter().for_each(|origin| c.relate(&origin));
            c.gone = row.get(6)?;
            Ok(c)
        })?;
        rows.collect()
    }

    /// False when the caller wants only newer messages than this session has.
    fn wanted(&self, table: &str, id: &str) -> rusqlite::Result<bool> {
        let Some(since) = self.ask.since else { return Ok(!self.ctx.expired()) };
        let query = format!(
            "select exists(select 1 from {table} where session_id = ?1 and \
             (typeof(time_created) not in ('integer', 'real') or time_created <= 0 or time_created >= ?2 \
              or (time_created < 100000000000 and time_created * 1000 >= ?2)))"
        );
        Ok(!self.ctx.expired()
            && self.db.prepare_cached(&query)?.query_row(rusqlite::params![id, since], |r| r.get(0))?)
    }

    /// Reads messages of version 1. False when the session has none.
    fn messages(&self, c: &mut Conversation, found: &mut Found) -> rusqlite::Result<bool> {
        let id = c.id.clone();
        if !self.wanted("message", &id)? {
            return Ok(false);
        }
        let query = "select id, time_created, data from message where session_id = ?1 order by time_created, id";
        let mut stmt = self.db.prepare_cached(query)?;
        let mut parts = self.db.prepare_cached("select data from part where message_id = ?1 order by id")?;
        let mut rows = stmt.query([&id])?;
        let mut talk = Talk { c, hidden: self.ask.hidden, system: String::new(), more: vec![] };
        let mut any = false;
        while let Some(row) = rows.next()? {
            any = true;
            if self.ctx.expired() {
                break;
            }
            let when = row.get::<_, f64>(1).ok().and_then(crate::time::from_epoch);
            let read = row.get::<_, String>(0).ok().and_then(|key| {
                let m: Info = serde_json::from_str(row.get_ref(2).ok()?.as_str().ok()?).ok()?;
                let when = when.or_else(|| m.created());
                Some((info(&mut talk, &key, when, &m)?, key, when))
            });
            let Some((reader, key, when)) = read else {
                found.bad += 1;
                continue;
            };
            let mut rows = parts.query([&key])?;
            while let Some(row) = rows.next()? {
                let text = row.get_ref(0)?.as_str().ok();
                if text.and_then(|t| reader.part(&mut talk, &key, when, t)).is_none() {
                    found.bad += 1;
                }
            }
        }
        talk.add_more();
        Ok(any)
    }

    /// Reads messages of version 2. False when the session has none.
    fn projected(&self, table: &str, parts: bool, c: &mut Conversation, found: &mut Found) -> rusqlite::Result<bool> {
        let id = c.id.clone();
        if !self.wanted(table, &id)? {
            return Ok(false);
        }
        let order = if db::has_columns(self.db, &[(table, &["seq"])])? { "seq" } else { "time_created, id" };
        let query = format!("select id, time_created, type, data from {table} where session_id = ?1 order by {order}");
        let mut stmt = self.db.prepare_cached(&query)?;
        let query = "select data from session_part where message_id = ?1 order by ordinal";
        let mut parts = if parts { Some(self.db.prepare_cached(query)?) } else { None };
        let mut rows = stmt.query([&id])?;
        let mut talk = Talk { c, hidden: self.ask.hidden, system: String::new(), more: vec![] };
        let mut any = false;
        while let Some(row) = rows.next()? {
            any = true;
            if self.ctx.expired() {
                break;
            }
            let when = row.get::<_, f64>(1).ok().and_then(crate::time::from_epoch);
            let kind: Option<String> = row.get(2).ok();
            let data = row.get_ref(3)?.as_str().ok().and_then(|t| serde_json::from_str::<Data>(t).ok());
            let (Ok(key), Some(kind), Some(d)) = (row.get::<_, String>(0), kind, data) else {
                found.bad += 1;
                continue;
            };
            match kind.as_str() {
                "user" => match json::string(d.text) {
                    Some(text) => talk.user(&key, when, text),
                    None => found.bad += 1,
                },
                "assistant" => {
                    // The parts have a table of their own since late 2026.
                    let reader = Reader { user: false, summary: false };
                    if let Some(parts) = &mut parts {
                        let mut rows = parts.query([&key])?;
                        while let Some(row) = rows.next()? {
                            let text = row.get_ref(0)?.as_str().ok();
                            if text.and_then(|t| reader.part(&mut talk, &key, when, t)).is_none() {
                                found.bad += 1;
                            }
                        }
                    }
                    for part in json::list(d.content) {
                        if reader.part(&mut talk, &key, when, part.get()).is_none() {
                            found.bad += 1;
                        }
                    }
                }
                "synthetic" | "system" | "skill" => talk.hide(&key, when, Role::System, json::string(d.text)),
                "compaction" => talk.hide(&key, when, Role::System, json::string(d.summary)),
                // A command that the person ran from the prompt with `!`.
                "shell" => {
                    if let Some(command) = json::string(d.command) {
                        talk.say(&key, when, Role::User, command);
                    }
                    let output = inner_text(d.output, "/output").or_else(|| plain(d.output));
                    talk.output(&key, when, output);
                }
                "location-switched" => {
                    let folders = [inner_text(d.previous, "/location/directory"), inner_text(d.location, "/directory")];
                    folders.into_iter().flatten().for_each(|f| talk.c.add_folder(&f));
                }
                "agent-switched" | "model-switched" | "idle" => {}
                _ => found.unknown += 1,
            }
        }
        Ok(any)
    }
}

#[derive(Deserialize)]
struct SessionFile<'a> {
    #[serde(borrow, rename = "parentID")]
    parent: Raw<'a>,
    #[serde(borrow)]
    directory: Raw<'a>,
    #[serde(borrow)]
    title: Raw<'a>,
    #[serde(borrow)]
    time: Raw<'a>,
}

/// The folder with the messages of a session, the one with the folders of their parts,
/// the data folder, and whether this is the layout of the first versions. The file is
/// `storage/session/<project>/<id>.json`, or `project/<name>/storage/session/info/<id>.json`
/// in the first versions.
fn folders<'a>(path: &'a Path, id: &str) -> Option<(PathBuf, PathBuf, &'a Path, bool)> {
    let session_folder = path.ancestors().nth(2)?;
    let storage = path.ancestors().nth(3)?;
    let first = path.ancestors().nth(5).and_then(Path::file_name).is_some_and(|n| n == "project")
        && path.parent()?.file_name().is_some_and(|n| n == "info");
    Some(if first {
        let own = |name: &str| session_folder.join(name).join(id);
        (own("message"), own("part"), path.ancestors().nth(6)?, true)
    } else {
        (storage.join("message").join(id), storage.join("part"), storage.parent()?, false)
    })
}

/// Reads one session of the JSON layouts from its own file and from the
/// folders with its messages and their parts.
fn session_file(unit: &Unit, ask: &Ask, ctx: &Ctx) -> Option<Conversation> {
    let path = &unit.path;
    let id = stem(path);
    if ask.id.as_ref().is_some_and(|wanted| *wanted != id) {
        return None;
    }
    let (messages, parts, data, first) = folders(path, &id)?;
    // The newest copy counts. An older one does not know that the session was
    // archived or went on since.
    let homes = unit.homes(Some(data));
    let mut rows = Vec::new();
    let mut is_unsure = false;
    for data in &homes {
        let (found, is_lost) = in_databases(data, &id, &unit.listed, ctx);
        rows.extend(found);
        is_unsure |= is_lost;
    }
    let is_moved = first && homes.iter().any(|data| data.join("storage/message").join(&id).is_dir());
    let is_older = is_moved || rows.iter().any(|row| row.has_messages);
    if is_older && ctx.may_leave_out() {
        return None;
    }
    let text = file(path, ctx)?;
    let Ok(s) = serde_json::from_str::<SessionFile>(&text) else {
        not_json(path, ctx);
        return None;
    };
    // The database knows it better.
    let archived = match &rows[..] {
        [] => inner(s.time, "/archived").is_some_and(|t| !t.is_null()),
        rows => rows.iter().any(|row| row.is_archived),
    };
    let folder = json::string(s.directory).unwrap_or_default();
    let parent =
        json::string(s.parent).filter(|p| !p.is_empty()).or_else(|| rows.iter().find_map(|row| row.parent.clone()));
    let mut c = session(id, parent, &folder, json::string(s.title), archived);
    c.gone = is_older;
    if is_unsure {
        c.is_unsure = true;
        ctx.lose(c.key());
    }
    rows.iter().filter_map(|row| row.folder.as_ref()).for_each(|f| c.add_folder(f));
    c.titles.extend(rows.into_iter().flat_map(|row| row.titles));
    if c.subagent && !ask.subagents && ask.id.is_none() {
        return None;
    }
    let mut all: Vec<(Option<i64>, String, PathBuf, String)> = Vec::new();
    let mut older: Vec<String> = Vec::new();
    let mut hear = |copy: &str| older.extend(serde_json::from_str::<Info>(copy).iter().flat_map(Info::folders));
    for path in listing(&messages, ctx, &mut hear) {
        if ctx.expired() {
            break;
        }
        let Some(text) = file(&path, ctx) else { continue };
        match serde_json::from_str::<Info>(&text) {
            Ok(m) => all.push((m.created(), stem(&path), path, text)),
            Err(_) => not_json(&path, ctx),
        }
    }
    if ask.since.is_some_and(|since| all.iter().all(|m| m.0.is_some_and(|t| t < since))) {
        return None;
    }
    all.sort();
    let mut talk = Talk { c: &mut c, hidden: ask.hidden, system: String::new(), more: older };
    for (when, key, path, text) in &all {
        let Ok(m) = serde_json::from_str::<Info>(text) else { continue };
        let Some(reader) = info(&mut talk, key, *when, &m) else {
            not_json(path, ctx);
            continue;
        };
        for part in json::list(m.parts) {
            if reader.part(&mut talk, key, *when, part.get()).is_none() {
                not_json(path, ctx);
            }
        }
        for path in listing(&parts.join(key), ctx, &mut |_| ()) {
            if ctx.expired() {
                break;
            }
            let Some(text) = file(&path, ctx) else { continue };
            if reader.part(&mut talk, key, *when, &text).is_none() {
                not_json(&path, ctx);
            }
        }
    }
    talk.add_more();
    Some(c)
}

fn not_json(path: &Path, ctx: &Ctx) {
    ctx.warn(ID, "files are not valid records and were skipped", Some(path));
}

fn file(path: &Path, ctx: &Ctx) -> Option<String> {
    let text = json::text_of(side_file(ID, path, ctx)?);
    ctx.hear(&text, Spot::Whole);
    ctx.done(path);
    Some(text)
}

/// The JSON files in a folder, oldest first: the names begin with the time. `older` gets the
/// text of each compressed copy beside a file that is shown.
fn listing(folder: &Path, ctx: &Ctx, older: &mut dyn FnMut(&str)) -> Vec<PathBuf> {
    // A message without parts has no folder for them.
    let names = names_in(ID, folder, ctx).into_iter().map(|name| folder.join(name));
    let mut out: Vec<PathBuf> = names.filter(|p| is_json(p)).collect();
    out.sort();
    // The rules hear a compressed copy, and the plain file comes first and is shown.
    out.dedup_by(|copy, first| {
        let text = if stem(copy) == stem(first) { file(copy, ctx) } else { None };
        if text.as_ref().is_some_and(|t| serde_json::from_str::<HashMap<String, IgnoredAny>>(t).is_err()) {
            not_json(copy, ctx);
        }
        text.iter().for_each(|t| older(t));
        text.is_some()
    });
    out
}

/// The row of a session in a database beside the files.
struct Row {
    folder: Option<String>,
    parent: Option<String>,
    /// Those of the old row and of the new one.
    titles: Vec<String>,
    is_archived: bool,
    /// Otherwise only the files have them.
    has_messages: bool,
}

/// The row of this session in each database beside the files, and whether one of these
/// cannot be read or has unknown tables. That is reported when it is read as a unit.
fn in_databases(data: &Path, id: &str, listed: &HashSet<PathBuf>, ctx: &Ctx) -> (Vec<Row>, bool) {
    // Another tool can have its database in the same folder. One with another name is ours when
    // the config names it, so that this source has found it.
    let has_our_name = |name: &str| name.starts_with("opencode") && name.ends_with(".db");
    let is_ours = |p: &PathBuf| listed.contains(p) || p.file_name().is_some_and(|n| has_our_name(&n.to_string_lossy()));
    names_in(ID, data, ctx).iter().filter(|name| has_our_name(name)).for_each(|name| ctx.saw(&data.join(name)));
    let ours = ctx.seen_in(data).into_iter().filter(is_ours);
    let mut is_unsure = false;
    let mut rows = Vec::new();
    for path in ours {
        // Only what the last try has heard counts: another one can have read another file.
        let read = db::read(&path, ctx.deadline, |db| {
            let part = ctx.one();
            // The old row stays beside the new one and does not know what happened since.
            let tables = [is_known(db, "session_v2", SESSION)?, is_known(db, "session", SESSION)?];
            let is_known = tables.contains(&Some(true)) && !tables.contains(&Some(false));
            let mut row = row(db, id, &part)?;
            for table in ["session_v2", "session"].into_iter().zip(tables).filter(|(_, t)| *t == Some(true)) {
                let mut stmt = db.prepare(&format!("select title from {} where id = ?1", table.0))?;
                let titles =
                    stmt.query_map([id], |r| Ok(r.get::<_, String>(0).ok()))?.collect::<Result<Vec<_>, _>>()?;
                row.iter_mut().for_each(|row| row.titles.extend(titles.iter().flatten().cloned()));
            }
            Ok((is_known, row, part))
        });
        // Tables that nobody knows can say anything.
        is_unsure |= !matches!(read, Ok((true, ..)));
        if let Ok((_, row, part)) = read {
            ctx.absorb(&part, None);
            rows.extend(row);
        }
    }
    (rows, is_unsure)
}

/// A session whose messages are only in the files comes from there. The rules still hear its row.
fn leave_to_files(
    db: &Connection,
    unit: &Unit,
    ask: &Ask,
    ctx: &Ctx,
    all: &mut Vec<Conversation>,
) -> rusqlite::Result<()> {
    // One look at the folders is enough for all sessions.
    let mut in_files: Option<HashSet<String>> = None;
    for c in all.iter_mut().filter(|c| c.messages.is_empty() && !c.gone) {
        if row(db, &c.id, ctx)?.is_some_and(|row| !row.has_messages) {
            let look = || {
                let homes = unit.homes(unit.path.parent());
                homes.iter().flat_map(|data| sessions_in_files(data, ask, ctx, |f| unit.listed.contains(f))).collect()
            };
            c.gone = in_files.get_or_insert_with(look).contains(&c.id);
        }
    }
    all.retain(|c| !c.gone || !ctx.may_leave_out());
    Ok(())
}

/// The ids of the sessions that have a JSON file, or only the one that is asked for.
fn sessions_in_files(data: &Path, ask: &Ask, ctx: &Ctx, reads: impl Fn(&Path) -> bool) -> HashSet<String> {
    let mut out = HashSet::new();
    for (folder, below) in [(data.join("storage/session"), ""), (data.join("project"), "storage/session/info")] {
        for name in names_in(ID, &folder, ctx) {
            let folder = folder.join(name).join(below);
            let files: Vec<PathBuf> = match &ask.id {
                Some(id) => copies(&folder.join(format!("{id}.json"))).into(),
                None => names_in(ID, &folder, ctx).iter().map(|name| folder.join(name)).collect(),
            };
            let is_read = |f: &&PathBuf| is_json(f) && f.canonicalize().is_ok_and(|f| f.is_file() && reads(&f));
            out.extend(files.iter().filter(is_read).map(|f| stem(f)));
        }
    }
    out
}

fn row(db: &Connection, id: &str, ctx: &Ctx) -> rusqlite::Result<Option<Row>> {
    let new: &[(&str, &[&str])] = &[("session_message", PROJECTED)];
    let first = &[("message", &["session_id", "data"][..]), ("part", &["message_id", "data"])];
    // Version 2 keeps the old row, which does not know what happened since. The messages
    // are looked for in the same tables as in `database`.
    for (table, stores) in [("session_v2", &[new][..]), ("session", &[new, &[(PARKED, PROJECTED)], first])] {
        let sql = format!("select directory, time_archived is not null, parent_id from {table} where id = ?1");
        let read = |r: &rusqlite::Row| {
            let parent = db::origin(r, 2, &format!("{ID}:{id}"), ctx);
            Ok(Row { folder: r.get(0).ok(), parent, titles: vec![], is_archived: r.get(1)?, has_messages: false })
        };
        if !db::has_columns(db, &[(table, SESSION)])? {
            continue;
        }
        let Some(mut row) = db.query_row(&sql, [id], read).optional()? else { continue };
        for store in stores {
            let sql = format!("select exists(select 1 from {} where session_id = ?1)", store[0].0);
            row.has_messages |= db::has_columns(db, store)? && db.query_row(&sql, [id], |r| r.get(0))?;
        }
        return Ok(Some(row));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    /// `20260127222353_familiar_lady_ursula.ts`, the first database: the tables
    /// about conversations.
    const FIRST: &str = "
        CREATE TABLE `project` (`id` text PRIMARY KEY, `worktree` text NOT NULL, `vcs` text, `name` text,
          `icon_url` text, `icon_color` text, `time_created` integer NOT NULL, `time_updated` integer NOT NULL,
          `time_initialized` integer, `sandboxes` text NOT NULL);
        CREATE TABLE `message` (`id` text PRIMARY KEY, `session_id` text NOT NULL, `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL, `data` text NOT NULL,
          CONSTRAINT `fk_message_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE);
        CREATE TABLE `part` (`id` text PRIMARY KEY, `message_id` text NOT NULL, `session_id` text NOT NULL,
          `time_created` integer NOT NULL, `time_updated` integer NOT NULL, `data` text NOT NULL,
          CONSTRAINT `fk_part_message_id_message_id_fk` FOREIGN KEY (`message_id`) REFERENCES `message`(`id`) ON DELETE CASCADE);
        CREATE TABLE `session` (`id` text PRIMARY KEY, `project_id` text NOT NULL, `parent_id` text, `slug` text NOT NULL,
          `directory` text NOT NULL, `title` text NOT NULL, `version` text NOT NULL, `share_url` text,
          `summary_additions` integer, `summary_deletions` integer, `summary_files` integer, `summary_diffs` text,
          `revert` text, `permission` text, `time_created` integer NOT NULL, `time_updated` integer NOT NULL,
          `time_compacting` integer, `time_archived` integer,
          CONSTRAINT `fk_session_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE);
        CREATE INDEX `message_session_idx` ON `message` (`session_id`);
        CREATE INDEX `part_message_idx` ON `part` (`message_id`);
        INSERT INTO project VALUES('global','/',null,null,null,null,1,1,null,'[]');";

    /// `20260427172553_slow_nightmare.ts` and
    /// `20260603040000_session_message_projection_order.ts`.
    const PROJECTION: &str = "
        CREATE TABLE `session_message` (`id` text PRIMARY KEY, `session_id` text NOT NULL, `type` text NOT NULL,
          `time_created` integer NOT NULL, `time_updated` integer NOT NULL, `data` text NOT NULL,
          CONSTRAINT `fk_session_message_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE);
        ALTER TABLE `session_message` ADD COLUMN `seq` integer NOT NULL;";

    /// `schema.gen.ts`: the tables of version 2.
    const SECOND: &str = "
        CREATE TABLE `kv` (`key` text PRIMARY KEY, `value` text NOT NULL, `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL);
        CREATE TABLE `session_message` (`id` text PRIMARY KEY, `session_id` text NOT NULL, `type` text NOT NULL,
          `seq` integer NOT NULL, `time_created` integer NOT NULL, `time_updated` integer NOT NULL, `data` text NOT NULL,
          CONSTRAINT `fk_session_message_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE);
        CREATE TABLE `session_v2` (`id` text PRIMARY KEY, `project_id` text NOT NULL, `workspace_id` text, `parent_id` text,
          `fork_session_id` text, `fork_boundary` text, `slug` text NOT NULL, `directory` text NOT NULL, `path` text,
          `title` text, `version` text NOT NULL, `share_url` text, `summary_additions` integer, `summary_deletions` integer,
          `summary_files` integer, `summary_diffs` text, `metadata` text, `cost` real DEFAULT 0 NOT NULL,
          `tokens_input` integer DEFAULT 0 NOT NULL, `tokens_output` integer DEFAULT 0 NOT NULL,
          `tokens_reasoning` integer DEFAULT 0 NOT NULL, `tokens_cache_read` integer DEFAULT 0 NOT NULL,
          `tokens_cache_write` integer DEFAULT 0 NOT NULL, `revert` text, `permission` text, `agent` text, `model` text,
          `time_created` integer NOT NULL, `time_updated` integer NOT NULL, `time_busy` integer, `time_idle` integer,
          `time_viewed` integer, `idle_outcome` text, `time_compacting` integer, `time_archived` integer,
          `time_suspended` integer, `resume_attempts` integer DEFAULT 0 NOT NULL, `doorbell` integer DEFAULT false NOT NULL,
          CONSTRAINT `fk_session_v2_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE);";

    /// `20261029002625_session_part.ts`.
    const PARTS: &str = "
        CREATE TABLE `session_part` (`message_id` text NOT NULL, `session_id` text NOT NULL, `ordinal` integer NOT NULL,
          `type` text NOT NULL, `call_id` text, `time_created` integer NOT NULL, `time_updated` integer NOT NULL,
          `data` text NOT NULL, CONSTRAINT `session_part_pk` PRIMARY KEY(`message_id`, `ordinal`),
          CONSTRAINT `fk_session_part_message_id_session_message_id_fk` FOREIGN KEY (`message_id`) REFERENCES `session_message`(`id`) ON DELETE CASCADE,
          CONSTRAINT `fk_session_part_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE);";

    const T: i64 = 1_893_456_000_000;

    fn make(file: &Path, schema: &[&str]) -> Connection {
        let db = Connection::open(file).unwrap();
        db.execute_batch("pragma journal_mode=wal").unwrap();
        schema.iter().for_each(|s| db.execute_batch(s).unwrap());
        db
    }

    fn session_row(db: &Connection, table: &str, id: &str, parent: Option<&str>, title: &str, updated: i64) {
        let sql = format!(
            "insert into {table}(id, project_id, parent_id, slug, directory, title, version, time_created, time_updated) \
             values(?1, 'global', ?2, 'x', '/work/shop', ?3, '1', ?4, ?4)"
        );
        db.execute(&sql, rusqlite::params![id, parent, title, updated]).unwrap();
    }

    fn message_row(db: &Connection, session: &str, id: &str, at: i64, data: &str) {
        let sql = "insert into message values(?1, ?2, ?3, ?3, ?4)";
        db.execute(sql, rusqlite::params![id, session, at, data]).unwrap();
    }

    fn part_row(db: &Connection, session: &str, message: &str, id: &str, data: &str) {
        db.execute("insert into part values(?1, ?2, ?3, 1, 1, ?4)", [id, message, session, data]).unwrap();
    }

    fn projected_row(db: &Connection, session: &str, id: &str, kind: &str, seq: i64, data: &str) {
        let sql = "insert into session_message(id, session_id, type, seq, time_created, time_updated, data) \
                   values(?1, ?2, ?3, ?4, ?5, ?5, ?6)";
        db.execute(sql, rusqlite::params![id, session, kind, seq, T + seq, data]).unwrap();
    }

    const USER: &str = r#"{"role":"user","time":{"created":1893456000000},"agent":"build","summary":{"diffs":[]}}"#;
    const REPLY: &str = r#"{"role":"assistant","time":{"created":1893456001000},"parentID":"msg_1","path":{"cwd":"/work/shop/web","root":"/work/shop"}}"#;
    const SUMMARY: &str = r#"{"role":"assistant","time":{"created":1893456002000},"parentID":"msg_1","summary":true}"#;

    /// Message, part and data of one conversation in the shape of version 1.
    const V1: [(&str, &str, &str); 9] = [
        ("msg_1", "prt_1", r#"{"type":"text","text":"Why is the cart empty?"}"#),
        ("msg_1", "prt_2", r#"{"type":"text","text":"Called the Read tool","synthetic":true}"#),
        ("msg_1", "prt_3", r#"{"type":"subtask","prompt":"look at carts","description":"d","agent":"a"}"#),
        ("msg_2", "prt_4", r#"{"type":"step-start"}"#),
        ("msg_2", "prt_5", r#"{"type":"reasoning","text":"thinking hard","time":{"start":1}}"#),
        (
            "msg_2",
            "prt_6",
            r#"{"type":"tool","callID":"c","tool":"bash","state":{"status":"completed","input":{"command":"ls"},"output":"cart.json","title":"","metadata":{}}}"#,
        ),
        ("msg_2", "prt_7", r#"{"type":"text","text":"The cookie expired."}"#),
        ("msg_3", "prt_8", r#"{"type":"text","text":"So far: carts"}"#),
        ("msg_3", "prt_9", r#"{"type":"compaction","auto":true}"#),
    ];
    const SAID: [&str; 2] = ["User: Why is the cart empty?", "Assistant: The cookie expired."];

    fn fill_v1(db: &Connection) {
        session_row(db, "session", "ses_1", None, "Empty cart", T);
        message_row(db, "ses_1", "msg_1", T, USER);
        message_row(db, "ses_1", "msg_2", T + 1000, REPLY);
        message_row(db, "ses_1", "msg_3", T + 2000, SUMMARY);
        V1.iter().for_each(|(message, id, data)| part_row(db, "ses_1", message, id, data));
        session_row(db, "session", "ses_2", Some("ses_1"), "Child session - 2030-01-01T00:00:00.000Z", T);
        message_row(db, "ses_2", "msg_9", T, USER);
        part_row(db, "ses_2", "msg_9", "prt_99", r#"{"type":"text","text":"Look at the carts"}"#);
    }

    fn all() -> Ask {
        Ask { hidden: true, subagents: true, ..Ask::default() }
    }

    fn hidden(c: &Conversation) -> Vec<&str> {
        c.messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect()
    }

    const V1_HIDDEN: [&str; 6] =
        ["Called the Read tool", "look at carts", "thinking hard", r#"{"command":"ls"}"#, "cart.json", "So far: carts"];

    #[test]
    fn a_database_of_another_tool_beside_it_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        for (name, is_unsure) in [("sessions.db", false), ("opencode-next.db", true)] {
            std::fs::write(dir.path().join(name), "not a database").unwrap();
            let ctx = Ctx::new(Env::default(), None);
            ctx.saw(&dir.path().join(name));
            assert_eq!(in_databases(dir.path(), "a", &HashSet::new(), &ctx).1, is_unsure, "{name}");
        }
    }

    #[test]
    fn an_unknown_table_beside_the_old_row_counts_as_unknown() {
        for (change, is_unsure) in [("", false), ("alter table session_v2 rename column time_archived to gone", true)] {
            let dir = tempfile::tempdir().unwrap();
            let db = make(&dir.path().join("opencode.db"), &[FIRST, SECOND, change]);
            session_row(&db, "session", "a", None, "Cart", T);
            assert_eq!(
                in_databases(dir.path(), "a", &HashSet::new(), &Ctx::new(Env::default(), None)).1,
                is_unsure,
                "{change}"
            );
        }
    }

    /// The first file does not tell what the session belongs to. The second one does.
    #[test]
    fn only_the_last_reading_of_a_moving_link_counts() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in ["old", "new"] {
            let db = make(&at(name), &[FIRST]);
            session_row(&db, "session", "a", None, "Cart", T);
            if name == "old" {
                db.execute_batch("update session set parent_id = x'00'").unwrap();
            }
        }
        let link = at("opencode.db");
        for is_moved in [false, true] {
            std::os::unix::fs::symlink(at("old"), at("to-old")).unwrap();
            std::os::unix::fs::symlink(at("new"), at("to-new")).unwrap();
            std::fs::rename(at("to-old"), &link).unwrap();
            if is_moved {
                let (next, link) = (at("to-new"), link.clone());
                db::when_a_link_is_followed(Some(Box::new(move || _ = std::fs::rename(&next, &link))));
            }
            let ctx = Ctx::new(Env::default(), None);
            let (rows, is_unsure) = in_databases(dir.path(), "a", &HashSet::new(), &ctx);
            db::when_a_link_is_followed(None);
            assert_eq!((rows.len(), is_unsure), (1, false));
            assert_eq!(ctx.lost().names.is_empty(), is_moved);
            _ = std::fs::remove_file(at("to-new"));
        }
    }

    #[test]
    fn a_database_that_was_seen_once_counts_as_there() {
        let session = r#"{"id":"a","directory":"/w","title":"Cart","time":{"created":1,"updated":1}}"#;
        unsure_once_the_database_is_gone(&OpenCode, &[("storage/session/p/a.json", session)], "opencode.db");
    }

    #[test]
    fn reads_the_first_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = make(&dir.path().join("opencode.db"), &[FIRST]);
        fill_v1(&db);
        let (got, warnings) = read_root(&OpenCode, dir.path(), &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(got.len(), 1);
        assert_eq!(visible(&got[0]), SAID);
        assert_eq!(got[0].messages.len(), 2);
        assert_eq!((got[0].title.as_deref(), got[0].archived), (Some("Empty cart"), false));
        assert_eq!(got[0].folders, ["/work/shop", "/work/shop/web"]);
        assert_eq!((got[0].messages[1].key.as_str(), got[0].messages[1].time), ("msg_2", Some(T + 1000)));

        db.execute_batch("update session set time_archived = 5").unwrap();
        let (got, _) = read_root(&OpenCode, dir.path(), &all());
        assert_eq!(hidden(&got[0]), V1_HIDDEN);
        assert!(got[0].archived && got[1].subagent);
        assert_eq!((got[1].parent.as_deref(), got[1].title.as_deref()), (Some("opencode:ses_1"), None));

        let late = Ask { since: Some(T + 5000), ..Ask::default() };
        assert!(read_root(&OpenCode, dir.path(), &late).0[0].messages.is_empty());
        let one = Ask { id: Some("ses_2".into()), ..Ask::default() };
        assert_eq!(visible(&read_root(&OpenCode, dir.path(), &one).0[0]), ["User: Look at the carts"]);
    }

    /// Fills the tables of version 2. The assistant's words are in the part
    /// table or, before late 2026, in the message.
    fn fill_v2(db: &Connection, sessions: &str, parts: bool) {
        session_row(db, sessions, "ses_1", None, "Garden plan", T);
        let text = r#"{"type":"text","text":"In the south bed."}"#;
        let thought = r#"{"type":"reasoning","text":"sun or shade"}"#;
        let tool = r#"{"type":"tool","id":"c","name":"read","state":{"status":"completed","input":{"path":"beds.md"},"content":[{"type":"text","text":"south: free"}]},"time":{"created":1}}"#;
        let rows = [
            ("user", r#"{"text":"Where do tomatoes go?","time":{"created":1}}"#.to_owned()),
            (
                "assistant",
                format!(r#"{{"content":[{}]}}"#, if parts { String::new() } else { [thought, tool, text].join(",") }),
            ),
            ("synthetic", r#"{"text":"<background-result>done</background-result>"}"#.into()),
            ("system", r#"{"text":"date changed"}"#.into()),
            ("skill", r#"{"skill":"s","name":"s","text":"how to plant"}"#.into()),
            (
                "shell",
                r#"{"shellID":"sh_1","command":"ls beds","status":"exited","output":{"output":"south","cursor":5}}"#
                    .into(),
            ),
            ("compaction", r#"{"status":"completed","reason":"auto","summary":"So far: beds"}"#.into()),
            (
                "location-switched",
                r#"{"location":{"directory":"/work/garden"},"previous":{"location":{"directory":"/work/shop"}}}"#
                    .into(),
            ),
            ("idle", r#"{"outcome":"succeeded"}"#.into()),
        ];
        for (seq, (kind, data)) in rows.iter().enumerate() {
            projected_row(db, "ses_1", &format!("msg_{seq}"), kind, seq as i64, data);
        }
        if parts {
            for (i, data) in [thought, tool, text].iter().enumerate() {
                let sql = "insert into session_part values('msg_1', 'ses_1', ?1, 'x', null, 1, 1, ?2)";
                db.execute(sql, rusqlite::params![i as i64, data]).unwrap();
            }
        }
        session_row(db, sessions, "ses_2", Some("ses_1"), "Soil", T);
        projected_row(db, "ses_2", "msg_x", "user", 0, r#"{"text":"Check the soil"}"#);
    }

    #[test]
    fn reads_every_form_of_version_2() {
        let forms: [(&[&str], &str, bool); 3] = [
            (&[FIRST, PROJECTION], "session", false),
            (&[FIRST, SECOND], "session_v2", false),
            (&[FIRST, SECOND, PARTS], "session_v2", true),
        ];
        for (schema, sessions, parts) in forms {
            let dir = tempfile::tempdir().unwrap();
            // The name of a test channel.
            let db = make(&dir.path().join("opencode-next.db"), schema);
            fill_v2(&db, sessions, parts);
            let (got, warnings) = read_root(&OpenCode, dir.path(), &all());
            assert!(warnings.is_empty(), "{warnings:?}");
            let want = ["User: Where do tomatoes go?", "Assistant: In the south bed.", "User: ls beds"];
            assert_eq!(visible(&got[0]), want);
            let want = [
                "sun or shade",
                r#"{"path":"beds.md"}"#,
                "south: free",
                "<background-result>done</background-result>",
                "date changed",
                "how to plant",
                "south",
                "So far: beds",
            ];
            assert_eq!(hidden(&got[0]), want);
            assert_eq!(got[0].folders, ["/work/shop", "/work/garden"]);
            assert_eq!(got[0].messages[0].time, Some(T));
            assert_eq!((got[1].subagent, got[1].parent.as_deref()), (true, Some("opencode:ses_1")));
            let (got, _) = read_root(&OpenCode, dir.path(), &Ask::default());
            assert_eq!((got.len(), got[0].messages.len()), (1, 3));
        }
    }

    #[test]
    fn a_converted_session_is_read_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = make(&dir.path().join("opencode.db"), &[FIRST, SECOND, PARTS]);
        let old = |id: &str, updated: i64, text: &str| {
            session_row(&db, "session", id, None, "Old", updated);
            message_row(&db, id, &format!("msg_{id}"), T, USER);
            part_row(
                &db,
                id,
                &format!("msg_{id}"),
                &format!("prt_{id}"),
                &format!(r#"{{"type":"text","text":"{text}"}}"#),
            );
        };
        old("a", 10, "converted");
        old("b", 10, "not converted yet");
        session_row(&db, "session_v2", "a", None, "New", T);
        projected_row(&db, "a", "msg_new", "user", 0, r#"{"text":"converted"}"#);
        let said = || {
            let (got, warnings) = read_root(&OpenCode, dir.path(), &Ask::default());
            assert!(warnings.is_empty(), "{warnings:?}");
            got.iter()
                .map(|c| format!("{} {}", c.title.as_deref().unwrap_or(""), visible(c).join(" ")))
                .collect::<Vec<_>>()
        };
        assert_eq!(said(), ["New User: converted", "Old User: not converted yet"]);
        // Once everything is converted, a missing session was deleted.
        db.execute_batch(r#"insert into kv values('migration.v1-v2', '{"phase":"completed"}', 1, 20)"#).unwrap();
        assert_eq!(said(), ["New User: converted"]);
        old("c", 30, "written later by version 1");
        assert_eq!(said(), ["New User: converted", "Old User: written later by version 1"]);
    }

    #[test]
    fn damaged_rows_are_counted_and_the_rest_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let db = make(&dir.path().join("opencode.db"), &[FIRST]);
        fill_v1(&db);
        message_row(&db, "ses_1", "msg_4", T, "{\"role\":");
        message_row(&db, "ses_1", "msg_5", T, "{}");
        part_row(&db, "ses_1", "msg_1", "prt_0", "[]");
        part_row(&db, "ses_1", "msg_1", "prt_00", r#"{"type":"text","text":7}"#);
        db.execute_batch("insert into part values('prt_b', 'msg_1', 'ses_1', 1, 1, x'00ff')").unwrap();
        let other = make(&dir.path().join("opencode-dev.db"), &[FIRST, SECOND, PARTS]);
        session_row(&other, "session_v2", "ses_7", None, "Beds", T);
        projected_row(&other, "ses_7", "m1", "user", 0, r#"{"text":"Which bed?"}"#);
        projected_row(&other, "ses_7", "m2", "hologram", 1, "{}");
        projected_row(&other, "ses_7", "m3", "user", 2, "nothing");
        let (got, warnings) = read_root(&OpenCode, dir.path(), &Ask::default());
        assert_eq!(visible(&got[0]), SAID);
        assert_eq!(visible(&got[1]), ["User: Which bed?"]);
        assert_eq!(
            warnings,
            [
                "1 messages have an unknown kind and were skipped",
                "6 records in the database are damaged and were skipped"
            ]
        );
    }

    #[test]
    fn an_unknown_layout_is_reported() {
        let strange: [&[&str]; 5] = [
            &["create table notes(id text)"],
            &["create table session_v3(id text primary key)"],
            &["create table session(id text, name text)"],
            &[FIRST, "alter table message rename column data to body"],
            &[FIRST, SECOND, PARTS, "alter table session_part rename column data to body"],
        ];
        for schema in strange {
            let dir = tempfile::tempdir().unwrap();
            make(&dir.path().join("opencode.db"), schema);
            let (_, warnings) = read_root(&OpenCode, dir.path(), &Ask::default());
            assert_eq!(warnings, ["1 the database has an unknown layout, probably from another version"], "{schema:?}");
        }
    }

    const SESSION_FILE: &str = r#"{"id":"ses_1","slug":"x","projectID":"p1","directory":"/work/shop","title":"Empty cart","version":"1.1.30","time":{"created":1893456000000,"updated":1893456000000}}"#;

    /// The files of one conversation in the layout from 0.6 to 1.1.
    fn json_files() -> Vec<(String, String)> {
        let mut out = vec![("storage/session/p1/ses_1.json".to_owned(), SESSION_FILE.to_owned())];
        for (id, data) in [("msg_1", USER), ("msg_2", REPLY), ("msg_3", SUMMARY)] {
            out.push((format!("storage/message/ses_1/{id}.json"), data.into()));
        }
        out.extend(V1.iter().map(|(m, id, data)| (format!("storage/part/{m}/{id}.json"), (*data).to_owned())));
        out
    }

    fn read_json(files: &[(String, String)], ask: &Ask) -> (Vec<Conversation>, Vec<String>) {
        let files: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), d.as_bytes())).collect();
        read_files(&OpenCode, &files, ask)
    }

    #[test]
    fn reads_json_files() {
        let mut files = json_files();
        files.push((
            "storage/session/p1/ses_2.json".into(),
            r#"{"id":"ses_2","parentID":"ses_1","title":"Child session - 2030-01-01T00:00:00.000Z","time":{"archived":5}}"#.into(),
        ));
        let (got, warnings) = read_json(&files, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(got.len(), 1);
        assert_eq!(visible(&got[0]), SAID);
        assert_eq!(got[0].messages.len(), 2);
        assert_eq!(got[0].title.as_deref(), Some("Empty cart"));
        assert_eq!(got[0].folders, ["/work/shop", "/work/shop/web"]);
        assert_eq!((got[0].messages[0].key.as_str(), got[0].messages[0].time), ("msg_1", Some(T)));
        let (got, _) = read_json(&files, &all());
        assert_eq!(hidden(&got[0]), V1_HIDDEN);
        assert!(got[1].subagent && got[1].archived && got[1].title.is_none());
        assert_eq!(got[1].parent.as_deref(), Some("opencode:ses_1"));
        assert!(read_json(&files, &Ask { since: Some(T + 9000), ..Ask::default() }).0.is_empty());
    }

    const OLD: &str = "project/work-shop/storage/session";

    #[test]
    fn reads_the_first_json_files() {
        let session = r#"{"id":"ses_1","title":"Empty cart","time":{"created":1,"updated":1}}"#;
        // The first versions: the parts are in the message.
        let user = r#"{"id":"msg_1","role":"user","parts":[{"type":"text","text":"Why is the cart empty?"}],"metadata":{"time":{"created":1893456000000},"sessionID":"ses_1","tool":{}}}"#;
        let reply = r#"{"id":"msg_2","role":"assistant","parts":[{"type":"step-start"},{"type":"tool-invocation","toolInvocation":{"state":"result","toolCallId":"c","toolName":"bash","args":{"command":"ls"},"result":"cart.json"}},{"type":"text","text":"The cookie expired."}],"metadata":{"time":{"created":1893456001000},"sessionID":"ses_1","tool":{},"assistant":{"system":["You are","helpful"],"path":{"cwd":"/work/shop","root":"/work/shop"},"summary":false}}}"#;
        let summary = r#"{"id":"msg_3","role":"assistant","parts":[{"type":"text","text":"So far: carts"}],"metadata":{"time":{"created":1893456002000},"assistant":{"system":["You are","helpful"],"summary":true}}}"#;
        let files = [
            (format!("{OLD}/info/ses_1.json"), session.to_owned()),
            (format!("{OLD}/message/ses_1/msg_1.json"), user.into()),
            (format!("{OLD}/message/ses_1/msg_2.json"), reply.into()),
            (format!("{OLD}/message/ses_1/msg_3.json"), summary.into()),
        ];
        let (got, warnings) = read_json(&files, &all());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(visible(&got[0]), SAID);
        assert_eq!(hidden(&got[0]), ["You are\nhelpful", r#"{"command":"ls"}"#, "cart.json", "So far: carts"]);
        assert_eq!(got[0].folders, ["/work/shop"]);
        assert_eq!(got[0].messages[0].time, Some(T));

        // Later ones, until 0.5: the parts have their own files.
        let mut files = vec![(format!("{OLD}/info/ses_1.json"), session.to_owned())];
        for (id, data) in [("msg_1", USER), ("msg_2", REPLY), ("msg_3", SUMMARY)] {
            files.push((format!("{OLD}/message/ses_1/{id}.json"), data.into()));
        }
        files.extend(V1.iter().map(|(m, id, data)| (format!("{OLD}/part/ses_1/{m}/{id}.json"), (*data).to_owned())));
        let (got, warnings) = read_json(&files, &all());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!((visible(&got[0]), hidden(&got[0])), (SAID.map(String::from).to_vec(), V1_HIDDEN.to_vec()));

        // The later copy of the same session replaces it.
        files.extend(json_files());
        assert_eq!(read_json(&files, &Ask::default()).0.len(), 1);
    }

    #[test]
    fn files_that_were_copied_into_the_database_are_not_read_again() {
        let dir = tempfile::tempdir().unwrap();
        for (name, data) in json_files() {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        let db = make(&dir.path().join("opencode.db"), &[FIRST]);
        assert_eq!(visible(&read_root(&OpenCode, dir.path(), &Ask::default()).0[0]), SAID);
        fill_v1(&db);
        db.execute_batch("update session set time_archived = 5").unwrap();
        let (got, _) = read_root(&OpenCode, dir.path(), &Ask::default());
        assert_eq!((got.len(), got[0].archived), (1, true));
    }

    #[test]
    fn damaged_files_are_counted_and_the_rest_is_read() {
        let mut files = json_files();
        files.push(("storage/session/p1/ses_3.json".into(), "{\"id\":".into()));
        files.push(("storage/message/ses_1/msg_4.json".into(), "".into()));
        files.push(("storage/message/ses_1/msg_5.json".into(), "{}".into()));
        files.push(("storage/part/msg_1/prt_0.json".into(), "[7]".into()));
        let (got, warnings) = read_json(&files, &Ask::default());
        assert_eq!(visible(&got[0]), SAID);
        assert_eq!(warnings, ["4 files are not valid records and were skipped"]);
    }

    #[test]
    fn damage_is_survived() {
        survives_damage(&OpenCode, "storage/session/p1/ses_1.json", SESSION_FILE.as_bytes());
        // The helper writes one file. Here the damage is in one of several.
        let good = json_files();
        for i in 1..good.len() {
            for at in (0..good[i].1.len()).step_by(17) {
                let mut files = good.clone();
                files[i].1.truncate(at);
                files[i].1.push_str(["", "\"", "}", "[{", "null}"][at % 5]);
                read_json(&files, &all());
            }
        }
    }

    #[test]
    fn variables_move_the_folder() {
        let env = |vars: &[(&str, &str)]| Env {
            home: "/home/me".into(),
            vars: vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        };
        let roots = |vars: &[(&str, &str)]| OpenCode.default_roots(&env(vars));
        assert_eq!(roots(&[]), [PathBuf::from("/home/me/.local/share/opencode")]);
        assert_eq!(roots(&[("OPENCODE_DB", ":memory:")]).len(), 1);
        let got = roots(&[("XDG_DATA_HOME", "/x"), ("OPENCODE_DB", "mine.db")]);
        assert_eq!(got, ["/x/opencode", "/x/opencode/mine.db"].map(PathBuf::from));
        assert_eq!(roots(&[("OPENCODE_DB", "/y/a.db")])[1], PathBuf::from("/y/a.db"));
    }

    #[test]
    fn the_exclusion_list_hears_every_column() {
        let dir = tempfile::tempdir().unwrap();
        let db = make(&dir.path().join("opencode.db"), &[FIRST]);
        for id in ["a", "b", "c"] {
            session_row(&db, "session", id, None, "x", T);
            message_row(&db, id, &format!("m{id}"), T, USER);
            part_row(&db, id, &format!("m{id}"), &format!("p{id}"), r#"{"type":"text","text":"hello"}"#);
        }
        db.execute("update session set share_url = 'https://x/juniper-bay' where id = 'a'", []).unwrap();
        db.execute("update part set data = '{\"type\":\"file\",\"filename\":\"juniper_bay.md\"}' where id = 'pb'", [])
            .unwrap();
        db.execute("update message set data = 'no json' where id = 'mc'", []).unwrap();
        let (heard, lost) = listen_to(&OpenCode, dir.path());
        assert_eq!(heard, ["a", "b"]);
        assert!(!lost.unit && lost.names.iter().eq(["opencode:c"]), "{lost:?}");
    }

    #[test]
    fn since_uses_the_same_json_date_as_an_unfiltered_search() {
        let dir = tempfile::tempdir().unwrap();
        let db = make(&dir.path().join("opencode.db"), &[FIRST]);
        session_row(&db, "session", "s", None, "Title", T);
        message_row(&db, "s", "m", 0, &format!(r#"{{"role":"user","time":{{"created":{T}}}}}"#));
        part_row(&db, "s", "m", "p", r#"{"type":"text","text":"lantern"}"#);
        for since in [None, Some(T)] {
            let (all, warnings) = read_root(&OpenCode, dir.path(), &Ask { since, ..Ask::default() });
            assert!(warnings.is_empty(), "{warnings:?}");
            let times: Vec<_> = all.iter().flat_map(|c| &c.messages).map(|m| m.time).collect();
            assert_eq!(times, [Some(T)], "{since:?}");
        }
    }

    #[test]
    fn since_keeps_sessions_with_seconds_or_null_time_created() {
        let dir = tempfile::tempdir().unwrap();
        let db = make(&dir.path().join("opencode.db"), &[
            "CREATE TABLE session (id text PRIMARY KEY, project_id text, parent_id text, slug text, directory text, title text, version text, share_url text, time_created integer, time_updated integer, time_archived integer);
             CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL, time_created integer, time_updated integer, data text NOT NULL);
             CREATE TABLE part (id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL, time_created integer, time_updated integer, data text NOT NULL);",
        ]);
        let sec = T / 1000;
        db.execute("INSERT INTO session VALUES ('s_sec','p',NULL,'s','/w','Sec','1',NULL,?1,?1,NULL)", [sec]).unwrap();
        db.execute("INSERT INTO message VALUES ('m_sec','s_sec',?1,?1,'{\"role\":\"user\"}')", [sec]).unwrap();
        db.execute(
            "INSERT INTO part VALUES ('p_sec','m_sec','s_sec',?1,?1,'{\"type\":\"text\",\"text\":\"sec msg\"}')",
            [sec],
        )
        .unwrap();
        db.execute("INSERT INTO session VALUES ('s_null','p',NULL,'s','/w','Null','1',NULL,?1,?1,NULL)", [T]).unwrap();
        let data = format!(r#"{{"role":"user","time":{{"created":{T}}}}}"#);
        db.execute("INSERT INTO message VALUES ('m_null','s_null',NULL,NULL,?1)", [&data]).unwrap();
        db.execute("INSERT INTO part VALUES ('p_null','m_null','s_null',NULL,NULL,'{\"type\":\"text\",\"text\":\"null msg\"}')", []).unwrap();
        let ask = Ask { since: Some(T - 1000), ..Ask::default() };
        let (all, warnings) = read_root(&OpenCode, dir.path(), &ask);
        assert!(warnings.is_empty(), "{warnings:?}");
        let got: Vec<_> = all.iter().filter(|c| !c.messages.is_empty()).map(|c| c.id.as_str()).collect();
        assert_eq!(got, ["s_null", "s_sec"]);
        for c in &all {
            assert_eq!(c.messages[0].time, Some(T), "{}", c.id);
        }
    }
}
