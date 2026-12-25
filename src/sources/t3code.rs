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
                "select n.driver, json_extract(n.payload_json,'$.nativeThreadRef.nativeId'), t.thread_id, t.title, {SUBAGENT}, \
                    t.archived_at is not null, {folder} \
             from {NATIVE} n join {THREADS} t using(thread_id) \
             where t.deleted_at is null and json_valid(n.payload_json) and json_valid(t.payload_json)"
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
                if let (Some(source), Some(native)) = (driver.as_deref().and_then(ours), native) {
                    let thread: String = row.get(2)?;
                    out.push(Link {
                        inner: format!("{source}:{native}"),
                        not_typed: not_typed.get(&thread).cloned().unwrap_or_default(),
                        outer: format!("{ID}:{thread}"),
                        title: row.get(3)?,
                        subagent: row.get(4)?,
                        archived: row.get(5)?,
                        folder: row.get(6).unwrap_or_default(),
                    });
                }
            }
            Ok(out)
        });
        read.unwrap_or_else(|why| {
            ctx.report.warn(
                ID,
                format!("the links to other tools could not be read, so a conversation may show twice: {why}"),
                Some(&unit.path),
            );
            vec![]
        })
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let environment = unit
            .path
            .parent()
            .and_then(|p| std::fs::read_to_string(p.join("environment-id")).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let mut all: Vec<Conversation> = Vec::new();
        let result = db::read(&unit.path, ctx.deadline, |db| {
            all.clear();
            rows(db, ask, ctx, &unit.path, &mut |c| all.push(c))
        });
        match result {
            Ok(true) => {}
            Ok(false) => ctx.report.warn(
                ID,
                "the database has an unknown layout, probably from another version",
                Some(&unit.path),
            ),
            Err(why) => ctx.report.warn(ID, format!("the database {why}"), Some(&unit.path)),
        }
        for mut c in all {
            if let Some(e) = &environment {
                c.vars.insert("environment", e.clone());
            }
            sink(c);
        }
    }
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
    // The cross join reads threads first. Without subagents most messages are
    // then never touched, and they are most of the database.
    let query = format!(
        "select t.thread_id, t.title, t.archived_at is not null, {SUBAGENT}, \
                {folder}, \
                json_extract(t.payload_json,'$.lineage.parentThreadId'), \
                m.message_id, m.role, m.created_at, \
                case when json_valid(m.payload_json) then coalesce(json_extract(m.payload_json,'$.createdBy'),'user') end, \
                case when json_valid(m.payload_json) then json_extract(m.payload_json,'$.text') end \
         from {THREADS} t cross join {MESSAGES} m using(thread_id) \
         where t.deleted_at is null and json_valid(t.payload_json) \
           and (?1 or not {SUBAGENT}) and (?2 is null or t.thread_id = ?2) \
         order by t.rowid, m.created_at, m.rowid"
    );
    let mut stmt = db.prepare(&query)?;
    let mut rows = stmt.query(rusqlite::params![ask.subagents || ask.id.is_some(), ask.id])?;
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
            current = Some(c);
        }
        let Some(c) = current.as_mut() else { continue };
        // A value can have another type in a damaged row. That row is skipped.
        let text = |i: usize| row.get::<_, String>(i);
        let (Ok(key), Ok(role), Ok(by), Ok(text)) = (text(6), text(7), text(9), lossy(row, 10)) else {
            ctx.report.warn(ID, "messages are damaged or have no text and were skipped", Some(path));
            continue;
        };
        let when = row.get::<_, String>(8).ok().and_then(|t| time::parse(&t));
        c.messages.push(match role.as_str() {
            "assistant" => Message::new(key, when, Role::Assistant, text),
            "user" if by == "user" => Message::new(key, when, Role::User, text),
            // Another agent, a schedule or T3 Code itself wrote this turn.
            _ => Message::new(key, when, Role::System, text).hidden(),
        });
    }
    current.into_iter().for_each(sink);
    let broken: i64 = db.query_row(
        &format!("select count(*) from {THREADS} where deleted_at is null and not json_valid(payload_json)"),
        [],
        |r| r.get(0),
    )?;
    ctx.report.warn_many(ID, "threads have damaged records and were skipped", Some(path), broken.max(0) as u64);
    Ok(true)
}
