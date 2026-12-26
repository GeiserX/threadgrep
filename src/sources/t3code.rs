//! T3 Code: one SQLite database, `statev2.sqlite`.
//! Format: `apps/server/src/persistence/Migrations/055_OrchestrationV2.ts` and
//! later migrations in <https://github.com/pingdotgg/t3code>.

use super::{Adapter, Ask, Link, Unit};
use crate::context::{Ctx, Env};
use crate::db;
use crate::model::{Conversation, Message, Role};
use crate::time;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct T3Code;

const ID: &str = "t3code";
const THREADS: &str = "orchestration_v2_projection_threads";
const MESSAGES: &str = "orchestration_v2_projection_messages";
const NATIVE: &str = "orchestration_v2_projection_provider_threads";

/// A thread that an agent started. The user never typed in it.
const SUBAGENT: &str = "(json_extract(t.payload_json,'$.lineage.relationshipToParent') is 'subagent' \
     or json_type(t.payload_json,'$.delegatedFrom') is 'object')";

/// The name that T3 Code uses for each tool it drives, and ours.
const DRIVERS: [(&str, &str); 4] =
    [("claudeAgent", "claude"), ("codex", "codex"), ("gemini", "gemini"), ("opencode", "opencode")];

fn ours(driver: &str) -> Option<&'static str> {
    DRIVERS.iter().find(|(name, _)| *name == driver).map(|(_, id)| *id)
}

/// Where a thread runs: its worktree or the folder of its project. Without the
/// table of projects the folder stays unknown.
fn folder(db: &rusqlite::Connection) -> rusqlite::Result<String> {
    let projects = db::has_columns(db, &[("projection_projects", &["project_id", "workspace_root"])])?;
    let root = if projects {
        "(select p.workspace_root from projection_projects p where p.project_id = t.project_id)"
    } else {
        "null"
    };
    Ok(format!("coalesce(json_extract(t.payload_json,'$.worktreePath'), {root})"))
}

impl Adapter for T3Code {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "T3 Code"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = env.var("T3CODE_HOME").map(|h| env.expand(h)).into_iter().collect();
        roots.push(env.home.join(".t3"));
        roots
    }

    fn files(&self) -> Vec<String> {
        vec!["userdata/statev2.sqlite".into(), "statev2.sqlite".into()]
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        None
    }

    fn drives_others(&self) -> bool {
        true
    }

    fn link(&self) -> Option<&str> {
        Some("t3-thread://v2/{environment}/{id}")
    }

    fn unreadable(&self, env: &Env) -> Vec<(PathBuf, String)> {
        let old = |root: PathBuf| root.join("userdata/state.sqlite");
        self.default_roots(env)
            .into_iter()
            .filter(|r| !r.join("userdata/statev2.sqlite").exists() && old(r.clone()).exists())
            .map(|r| (old(r), "is from an older T3 Code. Start a current version once to convert it".into()))
            .collect()
    }

    fn links(&self, unit: &Unit, ctx: &Ctx) -> Vec<Link> {
        let query = |folder: &str| {
            format!(
                "select n.driver, case when json_valid(n.payload_json) then json_extract(n.payload_json,'$.nativeThreadRef.nativeId') end, \
                    n.thread_id, t.title, case when json_valid(t.payload_json) then {SUBAGENT} end, \
                    t.archived_at is not null, case when json_valid(t.payload_json) then {folder} end, \
                    t.thread_id is null or t.deleted_at is not null, json_valid(n.payload_json) is 1, \
                    t.thread_id is null or json_valid(t.payload_json) is 1 \
             from {NATIVE} n left join {THREADS} t on t.thread_id = n.thread_id where n.thread_id is not null"
            )
        };
        let by_others = format!(
            "select t.thread_id, json_extract(m.payload_json,'$.text') from {THREADS} t cross join {MESSAGES} m using(thread_id) \
             where t.deleted_at is null and m.role = 'user' and json_valid(m.payload_json) and json_valid(t.payload_json) \
               and not {SUBAGENT} and json_extract(m.payload_json,'$.createdBy') is not null \
               and json_extract(m.payload_json,'$.createdBy') <> 'user'"
        );
        let read = db::read(&unit.path, ctx.deadline, |db| {
            if !db::has_columns(db, &[(NATIVE, &["thread_id", "driver", "payload_json"])])? {
                return Ok(vec![]);
            }
            let mut not_typed: HashMap<String, HashSet<u64>> = HashMap::new();
            let mut stmt = db.prepare(&by_others)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if let Ok(Some(text)) = row.get::<_, Option<String>>(1) {
                    not_typed.entry(row.get(0)?).or_default().insert(super::mark(&text));
                }
            }
            let not_typed: HashMap<String, Arc<HashSet<u64>>> =
                not_typed.into_iter().map(|(k, v)| (k, Arc::new(v))).collect();
            let mut stmt = db.prepare(&query(&folder(db)?))?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let (driver, native): (Option<String>, Option<String>) = (row.get(0)?, row.get(1)?);
                let thread: String = row.get(2)?;
                let (link_valid, thread_valid): (bool, bool) = (row.get(8)?, row.get(9)?);
                let source = driver.as_deref().and_then(ours);
                if !link_valid || !thread_valid {
                    ctx.lose(format!("{ID}:{thread}"));
                    match (source, &native) {
                        (Some(source), Some(native)) => ctx.lose(format!("{source}:{native}")),
                        (Some(source), None) if !link_valid => ctx.lose_source(source),
                        (None, _) if driver.is_none() => DRIVERS.iter().for_each(|(_, ours)| ctx.lose_source(ours)),
                        _ => {}
                    }
                    ctx.note(ID, "links to other tools are damaged and were skipped", Some(&unit.path), 1);
                    continue;
                }
                if let (Some(source), Some(native)) = (source, native) {
                    out.push(Link {
                        inner: format!("{source}:{native}"),
                        not_typed: not_typed.get(&thread).cloned().unwrap_or_default(),
                        outer: format!("{ID}:{thread}"),
                        title: row.get(3)?,
                        subagent: row.get::<_, Option<bool>>(4)?.unwrap_or_default(),
                        archived: row.get(5)?,
                        folder: row.get(6).unwrap_or_default(),
                        deleted: row.get(7)?,
                    });
                }
            }
            Ok(out)
        });
        read.unwrap_or_else(|why| {
            ctx.warn(
                ID,
                format!("the links to other tools could not be read, so a conversation may show twice: {why}"),
                Some(&unit.path),
            );
            vec![]
        })
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        // Only for a link that opens the thread.
        let environment = unit
            .path
            .parent()
            .and_then(|p| std::fs::read_to_string(p.join("environment-id")).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let mut all: Vec<Conversation> = Vec::new();
        db::listen(ID, &unit.path, &OWNERS, ctx);
        let result = db::read(&unit.path, ctx.deadline, |db| {
            all.clear();
            rows(db, ask, ctx, &unit.path, &mut |c| all.push(c))
        });
        let mut titles = if ask.old_titles { old_titles(unit, ctx) } else { HashMap::new() };
        match result {
            Ok(true) => {}
            Ok(false) => {
                ctx.warn(ID, "the database has an unknown layout, probably from another version", Some(&unit.path))
            }
            Err(why) => ctx.warn(ID, format!("the database {why}"), Some(&unit.path)),
        }
        for c in &mut all {
            c.titles = titles.remove(&c.id).unwrap_or_default();
        }
        if ask.every {
            // The log can know a thread that has no record any more.
            all.extend(titles.into_iter().map(|(id, titles)| Conversation {
                titles,
                gone: true,
                ..Conversation::new(ID, id)
            }));
        }
        for mut c in all {
            if let Some(e) = &environment {
                c.vars.insert("environment", e.clone());
            }
            sink(c);
        }
    }
}

const OWNERS: db::Owners = db::Owners { main: &[], columns: &["thread_id", "stream_id"], through: &[] };

/// The titles that a thread had before are only in the log of events.
fn old_titles(unit: &Unit, ctx: &Ctx) -> HashMap<String, Vec<String>> {
    let read = db::read(&unit.path, ctx.deadline, |db| {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for (table, thread) in [("orchestration_events", "stream_id"), ("orchestration_v2_events", "thread_id")] {
            if !db::has_columns(db, &[(table, &[thread, "payload_json"])])? {
                continue;
            }
            let query = format!(
                "select distinct {thread}, case when json_valid(payload_json) then json_extract(payload_json,'$.title') end \
                 from {table} where payload_json like '%\"title\"%'"
            );
            let mut stmt = db.prepare(&query)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if let (Ok(id), Ok(title)) = (row.get::<_, String>(0), lossy(row, 1)) {
                    out.entry(id).or_default().push(title);
                }
            }
        }
        Ok(out)
    });
    read.unwrap_or_else(|why| {
        ctx.warn(ID, format!("the database {why}"), Some(&unit.path));
        HashMap::new()
    })
}

/// Half an emoji in the JSON makes a text that is not valid UTF-8.
fn lossy(row: &rusqlite::Row, i: usize) -> rusqlite::Result<String> {
    match row.get_ref(i)? {
        rusqlite::types::ValueRef::Text(bytes) => Ok(String::from_utf8_lossy(bytes).into_owned()),
        _ => row.get(i),
    }
}

fn rows(
    db: &rusqlite::Connection,
    ask: &Ask,
    ctx: &Ctx,
    path: &Path,
    sink: &mut dyn FnMut(Conversation),
) -> rusqlite::Result<bool> {
    let wanted: [(&str, &[&str]); 2] = [
        (THREADS, &["thread_id", "project_id", "title", "archived_at", "deleted_at", "payload_json"]),
        (MESSAGES, &["thread_id", "message_id", "role", "created_at", "payload_json"]),
    ];
    if !db::has_columns(db, &wanted)? {
        return Ok(false);
    }
    let folder = folder(db)?;
    let join = if ask.every { "left" } else { "cross" };
    // Both joins read threads first. Without subagents most messages are
    // then never touched, and they are most of the database.
    let query = format!(
        "select t.thread_id, t.title, t.archived_at is not null, {SUBAGENT}, \
                {folder}, \
                json_extract(t.payload_json,'$.lineage.parentThreadId'), \
                json_extract(t.payload_json,'$.lineage.rootThreadId'), \
                json_extract(t.payload_json,'$.forkedFrom.threadId'), \
                json_extract(t.payload_json,'$.delegatedFrom.threadId'), \
                t.deleted_at is not null or m.rowid is null, m.rowid is null, \
                m.message_id, m.role, m.created_at, \
                case when json_valid(m.payload_json) then coalesce(json_extract(m.payload_json,'$.createdBy'),'user') end, \
                case when json_valid(m.payload_json) then json_extract(m.payload_json,'$.text') end \
         from {THREADS} t {join} join {MESSAGES} m on m.thread_id = t.thread_id \
         where (?3 or t.deleted_at is null) and json_valid(t.payload_json) \
           and (?1 or not {SUBAGENT}) and (?2 is null or t.thread_id = ?2) \
         order by t.rowid, m.created_at, m.rowid"
    );
    let mut stmt = db.prepare(&query)?;
    let mut rows = stmt.query(rusqlite::params![ask.subagents || ask.id.is_some(), ask.id, ask.every])?;
    let mut current: Option<Conversation> = None;
    while let Some(row) = rows.next()? {
        if ctx.expired() {
            break;
        }
        let id: String = row.get(0)?;
        if current.as_ref().is_none_or(|c| c.id != id) {
            current.take().into_iter().for_each(&mut *sink);
            let mut c = Conversation::new(ID, id);
            c.title = row.get(1).unwrap_or_default();
            c.archived = row.get(2)?;
            c.subagent = row.get(3)?;
            if let Some(folder) = row.get::<_, Option<String>>(4).unwrap_or_default() {
                c.add_folder(&folder);
            }
            c.parent = row.get::<_, Option<String>>(5).unwrap_or_default().map(|p| format!("{ID}:{p}"));
            for i in 6..9 {
                row.get::<_, Option<String>>(i).unwrap_or_default().iter().for_each(|other| c.relate(other));
            }
            c.gone = row.get(9)?;
            current = Some(c);
        }
        if row.get(10)? {
            continue;
        }
        let Some(c) = current.as_mut() else { continue };
        // A value can have another type in a damaged row. That row is skipped.
        let text = |i: usize| row.get::<_, String>(i);
        let (Ok(key), Ok(role), Ok(by), Ok(text)) = (text(11), text(12), text(14), lossy(row, 15)) else {
            ctx.lose(c.key());
            ctx.note(ID, "messages are damaged or have no text and were skipped", Some(path), 1);
            continue;
        };
        let when = row.get::<_, String>(13).ok().and_then(|t| time::parse(&t));
        c.messages.push(match role.as_str() {
            "assistant" => Message::new(key, when, Role::Assistant, text),
            "user" if by == "user" => Message::new(key, when, Role::User, text),
            // Another agent, a schedule or T3 Code itself wrote this turn.
            _ => Message::new(key, when, Role::System, text).hidden(),
        });
    }
    current.into_iter().for_each(sink);
    let shown = if ask.every { "" } else { "deleted_at is null and" };
    let query = format!("select thread_id from {THREADS} where {shown} json_valid(payload_json) is not 1");
    let mut stmt = db.prepare(&query)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        ctx.lose(format!("{ID}:{}", row.get::<_, String>(0)?));
        ctx.note(ID, "threads have damaged records and were skipped", Some(path), 1);
    }
    Ok(true)
}
