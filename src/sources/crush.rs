//! Crush: one SQLite database, `crush.db`, in the data folder of each project
//! (`.crush` unless the project says otherwise). A registry, `projects.json`,
//! lists these folders.
//! Format: `internal/db/migrations`, `internal/message/content.go`,
//! `internal/projects/projects.go` and `internal/config/load.go` in
//! <https://github.com/charmbracelet/crush>.

use super::{Adapter, Ask, Unit, copies, is_nowhere, plain};
use crate::context::{Ctx, Env};
use crate::db;
use crate::injected;
use crate::json::{self, Raw};
use crate::lines::{self, Guard};
use crate::model::{Conversation, Message, Role};
use crate::policy::resolve;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::io::Read as _;
use std::path::{Path, PathBuf};

pub struct Crush;

const ID: &str = "crush";
const DATABASE: &str = "crush.db";
const REGISTRY: &str = "projects.json";

/// Crush writes these as a user turn, without a mark, when it goes on by itself.
const OWN_PROMPTS: [&str; 3] = [
    "The previous session was interrupted because it got too long, the initial user request was: `",
    "Your last reply wrote a tool call as plain text, so nothing ran.",
    // A message that a connected server sent into the session.
    "<channel source=",
];

/// The titles of a session that has no title yet.
const NO_TITLE: [&str; 3] = ["New Session", "Untitled Session", "Generate a title"];

const OWNERS: db::Owners =
    db::Owners { main: &[("sessions", "id")], columns: &["session_id"], messages: &[("messages", "id")], through: &[] };

/// The folders that hold the registry.
fn registries(env: &Env) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = env.var("CRUSH_GLOBAL_DATA").map(|p| env.expand(p)).into_iter().collect();
    out.push(env.xdg("XDG_DATA_HOME", ".local/share", "crush"));
    out
}

/// Every copy of the registry that is there: its projects, or `None` when it cannot be read.
fn registered(env: &Env) -> impl Iterator<Item = Option<Vec<Project>>> {
    let files = registries(env).into_iter().flat_map(|r| copies(&r.join(REGISTRY)));
    files.filter(|file| !file.metadata().is_err_and(|e| is_nowhere(&e))).map(|file| projects(&file))
}

struct Project {
    // `None` when the entry does not say it.
    path: Option<String>,
    data: Option<PathBuf>,
}

/// The registered projects. `None` when the file is not a registry.
fn projects(file: &Path) -> Option<Vec<Project>> {
    // `read` opens the same file as a unit, and there every problem is named.
    // The parsed list takes about a hundred times the memory of its text.
    const MOST: u64 = 4 << 20;
    let guard = Guard { deadline: None, max_unpacked: 1 << 30 };
    let mut bytes = Vec::new();
    lines::open(file, guard).ok()?.take(MOST + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MOST {
        return None;
    }
    let list: serde_json::Value = serde_json::from_str(&crate::json::text_of(bytes)).ok()?;
    let list = list.get("projects")?;
    if list.is_null() {
        return Some(vec![]);
    }
    let project = |p: &serde_json::Value| {
        let path = p.get("path").and_then(|p| p.as_str()).filter(|p| !p.is_empty());
        // Without a slash at the end, so that one project has one spelling.
        let path = path.map(|p| Path::new(p).components().collect::<PathBuf>().display().to_string());
        // An old entry can be relative to the project.
        let data = p.get("data_dir").and_then(|d| d.as_str());
        let data =
            data.map(|data| Path::new(path.as_deref().unwrap_or_default()).join(data)).filter(|d| d.is_absolute());
        Project { path, data }
    };
    Some(list.as_array()?.iter().map(project).collect())
}

/// The projects that a data folder belongs to. The database does not say it, and the rules
/// look at all of them.
struct Owned {
    paths: Vec<String>,
    /// The first path is the one to show.
    is_sure: bool,
    /// The registry can name no further project.
    is_whole: bool,
}

fn projects_of(data: &Path, env: &Env) -> Owned {
    let own = data.parent().filter(|_| data.file_name().is_some_and(|n| n == ".crush"));
    let real = resolve(data);
    let is_same = |d: &PathBuf| d == data || real.is_some() && resolve(d) == real;
    let mut is_whole = true;
    let mut paths = Vec::new();
    for list in registered(env) {
        is_whole &= list.is_some();
        for project in list.into_iter().flatten().filter(|p| p.data.as_ref().is_none_or(is_same)) {
            is_whole &= project.path.is_some() && project.data.is_some();
            paths.extend(project.path.filter(|_| project.data.is_some()));
        }
    }
    paths.sort();
    paths.dedup();
    // Projects that share one folder cannot be told apart, except by the folder itself.
    let is_sure = own.is_some() || paths.len() == 1;
    let paths = own.map(|p| p.display().to_string()).into_iter().chain(paths).collect();
    Owned { paths, is_sure, is_whole }
}

impl Adapter for Crush {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Crush"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = registries(env);
        roots.extend(registered(env).flatten().flatten().filter_map(|p| p.data));
        // A relative value counts from the folder where Crush is started.
        roots.extend(env.var("CRUSH_DATA_DIR").map(|p| env.expand(p)).filter(|p| p.is_absolute()));
        let mut seen = std::collections::HashSet::new();
        roots.retain(|r| seen.insert(r.clone()));
        roots
    }

    /// The registry holds no conversations. It is read so that a damaged one is
    /// reported: without it, the projects in it are not searched.
    fn files(&self) -> Vec<String> {
        vec![DATABASE.into(), REGISTRY.into()]
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        None
    }

    /// Crush finds its data folder from the project folder. Without a known
    /// folder there is no command, because it would look in the wrong place.
    fn resume(&self) -> Option<&str> {
        Some("crush --cwd {folder} --session {id}")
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

impl Crush {
    fn read_ids(&self, unit: &Unit, ids: &[&str], ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let path = Some(unit.path.as_path());
        if plain(&unit.path).file_name().is_some_and(|n| n == REGISTRY) {
            if projects(&unit.path).is_none() {
                ctx.warn(ID, "the list of projects cannot be read, so their conversations are missing", path);
            }
            return;
        }
        let result = db::listen_and_read_many(ID, &unit.path, &OWNERS, ids, ctx, |db, part| {
            let mut found = Found::default();
            let mut known = true;
            if ids.is_empty() {
                known = rows(db, ask, part, &mut found)?;
            } else {
                for &id in ids {
                    let one = Ask { id: Some(id.to_owned()), ..ask.clone() };
                    known &= rows(db, &one, part, &mut found)?;
                }
            }
            Ok((known, found))
        });
        let found = match result {
            Ok((true, found)) => found,
            Ok((false, found)) => {
                ctx.warn(ID, "the database has an unknown layout, probably from another version", path);
                found
            }
            Err(why) => {
                ctx.warn(ID, format!("the database {why}"), path);
                Found::default()
            }
        };
        ctx.warn_many(ID, "sessions have damaged records and were skipped", path, found.nameless);
        ctx.note(ID, "messages have damaged records and were skipped", path, found.bad);
        ctx.note(ID, "message parts have an unknown kind and were skipped", path, found.unknown);
        let real = unit.path.parent().unwrap_or(&unit.path);
        // The root is how the user writes the folder, without resolved links.
        let as_written = unit.root.canonicalize().is_ok_and(|r| r == real);
        let owned = projects_of(if as_written { &unit.root } else { real }, &ctx.env);
        if !owned.is_whole {
            ctx.warn(ID, "the list of projects cannot tell whose this database is, so a folder is missing", path);
        }
        for mut c in found.all {
            owned.paths.iter().for_each(|f| c.add_folder(f));
            c.no_folder = !owned.is_sure;
            sink(c);
        }
    }
}

#[derive(Default)]
struct Found {
    all: Vec<Conversation>,
    /// Rows that do not say to which session they belong.
    nameless: u64,
    bad: u64,
    unknown: u64,
}

fn rows(db: &Connection, ask: &Ask, ctx: &Ctx, found: &mut Found) -> rusqlite::Result<bool> {
    let wanted: [(&str, &[&str]); 2] = [
        ("sessions", &["id", "parent_session_id", "title"]),
        ("messages", &["id", "session_id", "role", "parts", "created_at"]),
    ];
    if !db::has_columns(db, &wanted)? {
        return Ok(false);
    }
    // Two marks for a summary. Older databases have one or none of them.
    let mut summary = Vec::new();
    if db::has_columns(db, &[("sessions", &["summary_message_id"])])? {
        summary.push("m.id is s.summary_message_id");
    }
    if db::has_columns(db, &[("messages", &["is_summary_message"])])? {
        summary.push("m.is_summary_message is 1");
    }
    let summary = if summary.is_empty() { "0".to_owned() } else { summary.join(" or ") };
    // Both joins read sessions first, so that skipped ones cost nothing.
    let join = if ctx.may_leave_out() { "cross" } else { "left" };
    let query = format!(
        "select s.id, s.title, s.parent_session_id, m.id, m.role, m.created_at, {summary}, m.parts, m.session_id is null \
         from sessions s {join} join messages m on m.session_id = s.id \
         where (?1 or coalesce(s.parent_session_id, '') = '') and (?2 is null or s.id = ?2) \
         order by s.rowid, s.id, m.created_at, m.rowid"
    );
    let mut stmt = db.prepare(&query)?;
    let mut rows = stmt.query(rusqlite::params![ask.subagents || ask.id.is_some(), ask.id])?;
    while let Some(row) = rows.next()? {
        if ctx.expired() {
            break;
        }
        let gone: bool = row.get(8)?;
        let key = if gone { Ok(String::new()) } else { row.get(3) };
        let (Ok(id), Ok(key)) = (row.get::<_, String>(0), key) else {
            found.nameless += 1;
            continue;
        };
        if found.all.last().is_none_or(|c| c.id != id) {
            let mut c = Conversation::new(ID, id);
            let title: Option<String> = row.get(1).ok().flatten();
            c.titles.extend(title.clone());
            c.title = title.filter(|t| !t.trim().is_empty() && !NO_TITLE.contains(&t.as_str()));
            let parent = db::origin(row, 2, &c.key(), ctx);
            c.parent = parent.filter(|p| !p.is_empty()).map(|p| format!("{ID}:{p}"));
            c.subagent = c.parent.is_some();
            c.gone = gone;
            found.all.push(c);
        }
        if gone {
            continue;
        }
        let role = row.get_ref(4)?.as_str().unwrap_or("");
        let when = row.get::<_, f64>(5).ok().and_then(crate::time::from_epoch);
        let summary: bool = row.get(6)?;
        let parts = row.get_ref(7)?.as_str().ok().and_then(|t| serde_json::from_str::<Vec<&RawValue>>(t).ok());
        let (Some(parts), Some(c)) = (parts, found.all.last_mut()) else {
            found.bad += 1;
            found.all.iter().last().into_iter().for_each(|c| ctx.lose(c.key()));
            continue;
        };
        for part in parts {
            match read_part(part.get(), role, summary, ask.hidden) {
                Read::Known(said) => {
                    c.messages.extend(said.into_iter().map(|m| Message { key: key.to_string(), time: when, ..m }));
                }
                Read::Unknown => {
                    found.unknown += 1;
                    ctx.lose(c.key());
                }
                Read::Bad => {
                    found.bad += 1;
                    ctx.lose(c.key());
                }
            }
        }
    }
    Ok(true)
}

enum Read {
    /// What the part says, still without its place and time.
    Known(Vec<Message>),
    Unknown,
    Bad,
}

#[derive(Deserialize)]
struct Part<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    data: Raw<'a>,
}

#[derive(Deserialize)]
struct Data<'a> {
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    hidden: Raw<'a>,
    #[serde(borrow)]
    context: Raw<'a>,
    #[serde(borrow)]
    thinking: Raw<'a>,
    #[serde(borrow)]
    input: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    command: Raw<'a>,
    #[serde(borrow)]
    output: Raw<'a>,
}

fn read_part(part: &str, role: &str, summary: bool, hidden: bool) -> Read {
    let Ok(part) = serde_json::from_str::<Part>(part) else { return Read::Bad };
    let Some(kind) = json::cow(part.kind) else { return Read::Bad };
    if matches!(&*kind, "image_url" | "binary" | "finish") {
        return Read::Known(vec![]);
    }
    let Some(d) = part.data.and_then(|d| serde_json::from_str::<Data>(d.get()).ok()) else { return Read::Bad };
    let mut out = Vec::new();
    let new = |role, text| Message::new("", None, role, text);
    let mut hide = |role, text: Raw| {
        if hidden {
            out.extend(json::string(text).map(|t| new(role, t).hidden()));
        }
    };
    match &*kind {
        "text" => {
            hide(Role::System, d.context);
            let Some(text) = json::string(d.text) else { return Read::Bad };
            let own = json::flag(d.hidden) || OWN_PROMPTS.iter().any(|p| text.starts_with(p));
            match role {
                "assistant" if !summary => out.push(new(Role::Assistant, text)),
                "user" if !summary && !own => match injected::typed(&text) {
                    Some(typed) => {
                        out.push(new(Role::User, typed.into_owned()));
                        let added = injected::added(&text);
                        out.extend(Some(new(Role::System, added).hidden()).filter(|m| hidden && !m.text.is_empty()));
                    }
                    None => hide(Role::System, d.text),
                },
                "tool" if hidden => out.push(new(Role::Tool, text).output()),
                "tool" => {}
                _ => hide(Role::System, d.text),
            }
        }
        "reasoning" => hide(Role::Assistant, d.thinking),
        "tool_call" => hide(Role::Tool, d.input),
        "tool_result" => out.extend(json::string(d.content).filter(|_| hidden).map(|t| new(Role::Tool, t).output())),
        // A command that the person ran from the prompt with `!`.
        "shell_command" => {
            out.extend(json::string(d.command).map(|command| new(Role::User, command)));
            out.extend(json::string(d.output).filter(|_| hidden).map(|t| new(Role::Tool, t).output()));
        }
        "sub_agent_report" => hide(Role::System, d.output),
        _ => return Read::Unknown,
    }
    out.retain(|m| !m.text.trim().is_empty());
    Read::Known(out)
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    /// `20250424200609_initial.sql` without the triggers and the files table.
    const FIRST: &str = "
        CREATE TABLE IF NOT EXISTS sessions (
            id TEXT PRIMARY KEY,
            parent_session_id TEXT,
            title TEXT NOT NULL,
            message_count INTEGER NOT NULL DEFAULT 0 CHECK (message_count >= 0),
            prompt_tokens  INTEGER NOT NULL DEFAULT 0 CHECK (prompt_tokens >= 0),
            completion_tokens  INTEGER NOT NULL DEFAULT 0 CHECK (completion_tokens>= 0),
            cost REAL NOT NULL DEFAULT 0.0 CHECK (cost >= 0.0),
            updated_at INTEGER NOT NULL,  -- Unix timestamp in seconds
            created_at INTEGER NOT NULL   -- Unix timestamp in seconds
        );
        CREATE TABLE IF NOT EXISTS messages (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            role TEXT NOT NULL,
            parts TEXT NOT NULL default '[]',
            model TEXT,
            created_at INTEGER NOT NULL,  -- Unix timestamp in seconds
            updated_at INTEGER NOT NULL,  -- Unix timestamp in seconds
            finished_at INTEGER,  -- Unix timestamp in seconds
            FOREIGN KEY (session_id) REFERENCES sessions (id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_messages_session_id ON messages (session_id);";

    /// The later migrations that change these two tables, in order.
    const LATER: &str = "
        ALTER TABLE sessions ADD COLUMN summary_message_id TEXT;
        ALTER TABLE messages ADD COLUMN provider TEXT;
        ALTER TABLE messages ADD COLUMN is_summary_message INTEGER DEFAULT 0 NOT NULL;
        ALTER TABLE sessions ADD COLUMN todos TEXT;
        ALTER TABLE messages ADD COLUMN prism_model_id TEXT;
        ALTER TABLE messages ADD COLUMN prism_model_name TEXT;
        ALTER TABLE messages ADD COLUMN prism_hypercredit_savings REAL;
        ALTER TABLE messages ADD COLUMN prism_dollar_savings REAL;
        ALTER TABLE sessions ADD COLUMN channel TEXT;
        ALTER TABLE messages ADD COLUMN model_name TEXT;
        ALTER TABLE messages ADD COLUMN prism_model_effort_id TEXT;
        ALTER TABLE messages ADD COLUMN prism_model_effort_name TEXT;
        ALTER TABLE sessions ADD COLUMN summary_cut_message_id TEXT;
        ALTER TABLE sessions ADD COLUMN prev_summary_message_id TEXT;
        ALTER TABLE sessions ADD COLUMN prev_summary_cut_message_id TEXT;";

    fn make(folder: &Path, schema: &[&str]) -> Connection {
        std::fs::create_dir_all(folder).unwrap();
        let db = Connection::open(folder.join(DATABASE)).unwrap();
        db.execute_batch("pragma journal_mode=wal").unwrap();
        schema.iter().for_each(|s| db.execute_batch(s).unwrap());
        db
    }

    fn session(db: &Connection, id: &str, parent: Option<&str>, title: &str) {
        db.execute(
            "insert into sessions(id, parent_session_id, title, updated_at, created_at) values(?1, ?2, ?3, 1893456000, 1893456000)",
            rusqlite::params![id, parent, title],
        )
        .unwrap();
    }

    fn message(db: &Connection, session: &str, id: &str, role: &str, parts: &str) {
        db.execute(
            "insert into messages(id, session_id, role, parts, created_at, updated_at) values(?1, ?2, ?3, ?4, 1893456000, 1893456000)",
            [id, session, role, parts],
        )
        .unwrap();
    }

    fn fill(db: &Connection) {
        session(db, "s1", None, "Tomato beds");
        let user = r#"[{"type":"text","data":{"text":"Where do tomatoes go?","context":"host notes"}},{"type":"binary","data":{"Path":"a.png","MIMEType":"image/png","Data":""}},{"type":"finish","data":{"reason":"stop","time":0}}]"#;
        message(db, "s1", "m1", "user", user);
        let reply = r#"[{"type":"reasoning","data":{"thinking":"sun or shade"}},{"type":"text","data":{"text":"In the south bed."}},{"type":"tool_call","data":{"id":"c1","name":"view","input":"{\"file_path\":\"beds.md\"}","finished":true}}]"#;
        message(db, "s1", "m2", "assistant", reply);
        let result = r#"[{"type":"tool_result","data":{"tool_call_id":"c1","name":"view","content":"south: free"}}]"#;
        message(db, "s1", "m3", "tool", result);
        let shell = r#"[{"type":"shell_command","data":{"command":"ls beds","output":"south","exit_code":0}}]"#;
        message(db, "s1", "m4", "user", shell);
        let report = r#"[{"type":"sub_agent_report","data":{"label":"soil","output":"soil is fine"}}]"#;
        message(db, "s1", "m5", "user", report);
        let hidden = r#"[{"type":"text","data":{"text":"keep going","hidden":true}}]"#;
        message(db, "s1", "m6", "user", hidden);
        let resumed = r#"[{"type":"text","data":{"text":"The previous session was interrupted because it got too long, the initial user request was: `Where do tomatoes go?`"}}]"#;
        message(db, "s1", "m7", "user", resumed);
        session(db, "m2$$c1", Some("s1"), "New Session");
        message(db, "m2$$c1", "k1", "user", r#"[{"type":"text","data":{"text":"Check the soil"}}]"#);
    }

    const SAID: [&str; 3] = ["User: Where do tomatoes go?", "Assistant: In the south bed.", "User: ls beds"];

    #[test]
    fn reads_the_first_and_the_newest_layout() {
        for schema in [&[FIRST][..], &[FIRST, LATER]] {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("garden/.crush");
            fill(&make(&data, schema));
            let (all, warnings) = read_root(&Crush, &data, &Ask::default());
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(all.len(), 1);
            assert_eq!(visible(&all[0]), SAID);
            assert_eq!(all[0].messages.len(), 3);
            assert_eq!(all[0].title.as_deref(), Some("Tomato beds"));
            assert_eq!(all[0].folders, [dir.path().join("garden").display().to_string()]);
            assert_eq!(all[0].messages[0].key, "m1");
            assert_eq!(all[0].messages[0].time, Some(1_893_456_000_000));
        }
    }

    #[test]
    fn hidden_text_and_subagents_come_only_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        fill(&make(dir.path(), &[FIRST, LATER]));
        let ask = Ask { hidden: true, subagents: true, ..Ask::default() };
        let (all, _) = read_root(&Crush, dir.path(), &ask);
        assert_eq!(visible(&all[1]), SAID);
        let hidden: Vec<&str> = all[1].messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect();
        assert_eq!(hidden.len(), 8, "{hidden:?}");
        assert!(hidden.contains(&"host notes") && hidden.contains(&"soil is fine") && hidden.contains(&"keep going"));
        let child = &all[0];
        assert_eq!((child.subagent, child.parent.as_deref()), (true, Some("crush:s1")));
        assert_eq!(child.title, None);
        // The folder has another name and no project claims it.
        assert!(child.folders.is_empty());
        let ask = Ask { id: Some("m2$$c1".into()), ..Ask::default() };
        assert_eq!(read_root(&Crush, dir.path(), &ask).0.len(), 1);
    }

    #[test]
    fn a_summary_is_hidden_by_either_mark() {
        for mark in ["update sessions set summary_message_id = 'm1'", "update messages set is_summary_message = 1"] {
            let dir = tempfile::tempdir().unwrap();
            let db = make(dir.path(), &[FIRST, LATER]);
            session(&db, "s1", None, "x");
            message(&db, "s1", "m1", "assistant", r#"[{"type":"text","data":{"text":"So far: beds"}}]"#);
            db.execute_batch(mark).unwrap();
            let (all, _) = read_root(&Crush, dir.path(), &Ask::default());
            assert!(all[0].messages.is_empty(), "{mark}");
        }
    }

    #[test]
    fn damaged_messages_are_counted_and_the_rest_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let db = make(dir.path(), &[FIRST, LATER]);
        fill(&db);
        message(&db, "s1", "b1", "user", "[{\"type\":\"te");
        message(&db, "s1", "b2", "user", r#"[{"type":"text","data":{"text":7}},{"type":"hologram","data":{}}]"#);
        db.execute_batch("insert into messages values('b3','s1','user',x'00ff',null,1,1,null,null,0,null,null,null,null,null,null,null)")
            .unwrap();
        let (all, warnings) = read_root(&Crush, dir.path(), &Ask::default());
        assert_eq!(visible(&all[0]), SAID);
        assert_eq!(
            warnings,
            [
                "1 message parts have an unknown kind and were skipped",
                "3 messages have damaged records and were skipped"
            ]
        );
    }

    #[test]
    fn an_unknown_layout_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        make(dir.path(), &["create table sessions(id text, name text); create table messages(id text)"]);
        let (all, warnings) = read_root(&Crush, dir.path(), &Ask::default());
        assert!(all.is_empty());
        assert_eq!(warnings, ["1 the database has an unknown layout, probably from another version"]);
    }

    #[test]
    fn the_registry_leads_to_the_projects() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env { home: dir.path().into(), ..Env::default() };
        let folder = dir.path().join(".local/share/crush");
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(Crush.default_roots(&env), std::slice::from_ref(&folder));
        let list = r#"{"projects":[
            {"path":"/work/garden","data_dir":"/work/garden/.crush","last_accessed":"2030-01-01T00:00:00Z"},
            {"path":"/work/garden/web","data_dir":"/work/garden/.crush","last_accessed":"2030-01-01T00:00:00Z"},
            {"path":"/work/shop","data_dir":"/data/shop","last_accessed":"2030-01-01T00:00:00Z"},
            {"path":7,"data_dir":"/data/odd"}]}"#;
        std::fs::write(folder.join(REGISTRY), list).unwrap();
        let want = [folder.clone(), "/work/garden/.crush".into(), "/data/shop".into(), "/data/odd".into()];
        assert_eq!(Crush.default_roots(&env), want);
        let of = |data: &str| {
            let owned = projects_of(Path::new(data), &env);
            (owned.paths, owned.is_sure, owned.is_whole)
        };
        assert_eq!(
            of("/work/garden/.crush"),
            (vec!["/work/garden".into(), "/work/garden".into(), "/work/garden/web".into()], true, true)
        );
        assert_eq!(of("/data/shop"), (vec!["/work/shop".into()], true, true));
        assert_eq!(of("/data/other"), (vec![], false, true));
        assert_eq!(of("/data/odd"), (vec![], false, false));
        assert!(read_root(&Crush, &folder, &Ask::default()).1.is_empty());
        std::fs::write(folder.join(REGISTRY), &list[..40]).unwrap();
        let (_, warnings) = read_root(&Crush, &folder, &Ask::default());
        assert_eq!(warnings, ["1 the list of projects cannot be read, so their conversations are missing"]);
    }

    #[test]
    fn variables_move_the_folders() {
        let vars = [("XDG_DATA_HOME", "/x"), ("CRUSH_GLOBAL_DATA", "/g"), ("CRUSH_DATA_DIR", "/d")];
        let vars = vars.map(|(k, v)| (k.to_owned(), v.to_owned())).into();
        let env = Env { home: "/home/me".into(), vars };
        assert_eq!(Crush.default_roots(&env), ["/g", "/x/crush", "/d"].map(PathBuf::from));
    }

    #[test]
    fn the_exclusion_list_hears_every_column() {
        let dir = tempfile::tempdir().unwrap();
        let db = make(dir.path(), &[FIRST, LATER]);
        for id in ["a", "b", "c", "d"] {
            session(&db, id, None, "x");
            message(&db, id, &format!("m{id}"), "user", r#"[{"type":"text","data":{"text":"hello"}}]"#);
        }
        assert_eq!(listen(dir.path()), (vec![], vec![]), "the control");
        db.execute("update sessions set todos = '[{\"content\":\"Juniper Bay\"}]' where id = 'a'", []).unwrap();
        db.execute(
            "update messages set parts = '[{\"type\":\"news\",\"x\":\"juniper bay\"}]' where session_id = 'b'",
            [],
        )
        .unwrap();
        db.execute("update messages set parts = 'no json' where session_id = 'c'", []).unwrap();
        assert_eq!(listen(dir.path()), (vec!["a".into(), "b".into()], vec!["crush:b".into(), "crush:c".into()]));
    }

    fn listen(root: &Path) -> (Vec<String>, Vec<String>) {
        let (heard, lost) = listen_to(&Crush, root);
        assert!(!lost.unit && lost.sources.is_empty(), "{lost:?}");
        (heard, lost.names.into_iter().collect())
    }

    #[test]
    fn registry_with_bom_or_lone_surrogate_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(REGISTRY);
        std::fs::write(
            &file,
            "\u{feff}{\"projects\":[{\"path\":\"/work/shop\",\"data_dir\":\"/data/shop\",\"note\":\"\\ud83d\"}]}",
        )
        .unwrap();
        let found = projects(&file).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path.as_deref(), Some("/work/shop"));
    }
}
