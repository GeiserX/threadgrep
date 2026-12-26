//! T3 Code: one SQLite database, `statev2.sqlite`.
//! Format: `apps/server/src/persistence/Migrations/055_OrchestrationV2.ts` and
//! later migrations in <https://github.com/pingdotgg/t3code>.

use super::{Adapter, Ask, Link, Unit};
use crate::context::{Ctx, Env};
use crate::db;
use crate::json;
use crate::model::{Conversation, Message, Role};
use crate::time;
use std::collections::{BTreeSet, HashMap, HashSet};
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
    let root = if has_projects(db)? { ROOT } else { "null" };
    Ok(format!("coalesce(json_extract(t.payload_json,'$.worktreePath'), {root})"))
}

const ROOT: &str = "(select p.workspace_root from projection_projects p where p.project_id = t.project_id)";

fn has_projects(db: &rusqlite::Connection) -> rusqlite::Result<bool> {
    db::has_columns(db, &[("projection_projects", &["project_id", "workspace_root"])])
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
                    coalesce(t.thread_id, n.thread_id), t.title, case when json_valid(t.payload_json) then {SUBAGENT} end, \
                    t.archived_at is not null, case when json_valid(t.payload_json) then {folder} end, \
                    t.thread_id is null or t.deleted_at is not null, json_valid(n.payload_json) is 1, \
                    t.thread_id is null or json_valid(t.payload_json) is 1, \
                    case when json_valid(n.payload_json) then json_extract(n.payload_json,'$.providerInstanceId') end \
             from {NATIVE} n left join {THREADS} t on t.thread_id = n.thread_id where n.thread_id is not null"
            )
        };
        let read = db::read(&unit.path, ctx.deadline, |db| {
            if !db::has_columns(db, &[(NATIVE, &["thread_id", "driver", "payload_json"])])? {
                return Ok(vec![]);
            }
            let mut stmt = db.prepare_cached(&query(&folder(db)?))?;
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
                        not_typed: Arc::default(),
                        outer: format!("{ID}:{thread}"),
                        title: row.get(3)?,
                        subagent: row.get::<_, Option<bool>>(4)?.unwrap_or_default(),
                        archived: row.get(5)?,
                        folder: row.get(6).unwrap_or_default(),
                        deleted: row.get(7)?,
                        login: row.get::<_, Option<String>>(10).unwrap_or_default().unwrap_or_default(),
                    });
                }
            }
            Ok(out)
        });
        let read = read.and_then(|mut links| {
            let threads: Vec<&str> = links
                .iter()
                .filter(|l| !l.subagent && !l.deleted)
                .filter_map(|l| l.outer.split_once(':'))
                .map(|(_, thread)| thread)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let written = messages(&unit.path, ctx, &threads, "and role = 'user'")?;
            let by_others = |all: Vec<Option<Message>>| {
                let marks = all.iter().flatten().filter(|m| m.hidden).map(|m| super::mark(&m.text));
                Arc::new(marks.collect::<HashSet<u64>>())
            };
            let not_typed: HashMap<String, _> =
                threads.iter().map(|t| format!("{ID}:{t}")).zip(written.into_iter().map(by_others)).collect();
            for link in &mut links {
                link.not_typed = not_typed.get(&link.outer).cloned().unwrap_or_default();
            }
            Ok(links)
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

    fn worktrees(&self, unit: &Unit, ctx: &Ctx) -> Vec<(String, Option<String>)> {
        // A project id with two folders proves nothing.
        let root = "case when (select count(distinct p.workspace_root) from projection_projects p \
             where p.project_id = t.project_id) = 1 then";
        // Also those of deleted threads: a path can have served two projects.
        let query = format!(
            "select distinct json_extract(t.payload_json,'$.worktreePath') w, {root} {ROOT} end \
             from {THREADS} t where json_valid(t.payload_json) and typeof(w) = 'text'"
        );
        // Without an answer, a folder that is gone stays unknown.
        let read = db::read(&unit.path, ctx.deadline, |db| {
            if !has_projects(db)? {
                return Ok(vec![]);
            }
            db.prepare(&query)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        });
        read.unwrap_or_default()
    }

    fn worktree_folder(&self, unit: &Unit) -> Option<PathBuf> {
        // `<home>/userdata/statev2.sqlite` and `<home>/worktrees`.
        Some(unit.path.ancestors().nth(2)?.join("worktrees"))
    }

    fn projects(&self, unit: &Unit, ctx: &Ctx) -> Vec<String> {
        let query = "select workspace_root from projection_projects where workspace_root is not null";
        let read = db::read(&unit.path, ctx.deadline, |db| {
            db.prepare(query)?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()
        });
        read.unwrap_or_default()
    }

    fn hear_all(&self, unit: &Unit, ids: &HashSet<String>, ctx: &Ctx, left: &(dyn Fn(&Ctx) -> usize + Sync)) -> bool {
        db::listen_to_many(ID, &unit.path, &OWNERS, ids, ctx, left)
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
        db::listen(ID, &unit.path, &OWNERS, ask.id.as_deref(), ctx);
        let result = threads(&unit.path, ask, ctx).and_then(|found| {
            let Some(found) = found else { return Ok(false) };
            let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
            let texts = messages(&unit.path, ctx, &ids, "")?;
            for (mut c, texts) in found.into_iter().zip(texts) {
                c.gone |= texts.is_empty();
                let damaged = texts.iter().filter(|m| m.is_none()).count() as u64;
                if damaged > 0 {
                    ctx.lose(c.key());
                    ctx.note(ID, "messages are damaged or have no text and were skipped", Some(&unit.path), damaged);
                }
                c.messages = texts.into_iter().flatten().collect();
                all.extend(Some(c).filter(|c| ctx.is_ruled || !c.gone));
            }
            Ok(true)
        });
        let mut titles = if ask.old_titles { old_titles(unit, ask, ctx) } else { HashMap::new() };
        match result {
            Ok(true) => {}
            Ok(false) => {
                ctx.warn(ID, "the database has an unknown layout, probably from another version", Some(&unit.path))
            }
            Err(why) => ctx.warn(ID, format!("the database {why}"), Some(&unit.path)),
        }
        for c in &mut all {
            c.titles.extend(titles.remove(&c.id).unwrap_or_default());
        }
        if ctx.is_ruled {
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

const OWNERS: db::Owners = db::Owners {
    main: &[
        (THREADS, "thread_id"),
        ("projection_threads", "thread_id"),
        ("projection_thread_pull_requests", "thread_id"),
    ],
    columns: &["thread_id", "stream_id"],
    messages: &[(MESSAGES, "message_id")],
    through: &[],
};

/// The titles that a thread had before are only in the log of events.
fn old_titles(unit: &Unit, ask: &Ask, ctx: &Ctx) -> HashMap<String, Vec<String>> {
    let read = db::read(&unit.path, ctx.deadline, |db| {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for (table, thread) in [("orchestration_events", "stream_id"), ("orchestration_v2_events", "thread_id")] {
            if !db::has_columns(db, &[(table, &[thread, "payload_json"])])? {
                continue;
            }
            let about = match ask.id {
                Some(_) => db::is_about(db, table, thread)?,
                None => vec!["?1 is null".to_owned()],
            };
            for about in about {
                let query = format!(
                    "select distinct t.{thread}, case when json_valid(t.payload_json) then json_extract(t.payload_json,'$.title') end \
                 from {table} t where {about} and t.payload_json like '%\"title\"%'"
                );
                let mut stmt = db.prepare_cached(&query)?;
                let mut rows = stmt.query([&ask.id])?;
                while let Some(row) = rows.next()? {
                    // SQLite has compared the id, and it can be equal in another form.
                    let id = ask.id.clone().map_or_else(|| row.get(0), Ok);
                    if let (Ok(id), Ok(title)) = (id, lossy(row, 1)) {
                        out.entry(id).or_default().push(title);
                    }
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

/// The threads without their messages. `None` when the layout is not known.
fn threads(path: &Path, ask: &Ask, ctx: &Ctx) -> Result<Option<Vec<Conversation>>, String> {
    let wanted: [(&str, &[&str]); 2] = [
        (THREADS, &["thread_id", "project_id", "title", "archived_at", "deleted_at", "payload_json"]),
        (MESSAGES, &["thread_id", "message_id", "role", "created_at", "payload_json"]),
    ];
    db::read(path, ctx.deadline, |db| {
        if !db::has_columns(db, &wanted)? {
            return Ok(None);
        }
        // The title of the project is never shown, but it can hold a name.
        let project = if db::has_columns(db, &[("projection_projects", &["project_id", "title"])])? {
            "(select p.title from projection_projects p where p.project_id = t.project_id)"
        } else {
            "null"
        };
        // `?2 is null or` would keep SQLite from using its index.
        let own = if ask.id.is_some() { "t.thread_id = ?2" } else { "?2 is null" };
        let query = format!(
            "select t.thread_id, t.title, t.archived_at is not null, {SUBAGENT}, {}, \
                    json_extract(t.payload_json,'$.lineage.parentThreadId'), \
                    json_extract(t.payload_json,'$.lineage.rootThreadId'), \
                    json_extract(t.payload_json,'$.forkedFrom.threadId'), \
                    json_extract(t.payload_json,'$.delegatedFrom.threadId'), \
                    t.deleted_at is not null, json_extract(t.payload_json,'$.providerInstanceId'), {project} \
             from {THREADS} t where (?3 or t.deleted_at is null) and json_valid(t.payload_json) \
               and (?1 or not {SUBAGENT}) and {own} order by t.rowid",
            folder(db)?
        );
        let mut stmt = db.prepare_cached(&query)?;
        let mut rows = stmt.query(rusqlite::params![ask.subagents || ask.id.is_some(), ask.id, ctx.is_ruled])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let mut c = Conversation::new(ID, row.get::<_, String>(0)?);
            c.title = row.get(1).unwrap_or_default();
            c.archived = row.get(2)?;
            c.subagent = row.get(3)?;
            if let Some(folder) = row.get::<_, Option<String>>(4).unwrap_or_default() {
                c.add_folder(&folder);
            }
            let key = c.key();
            let origin = |i| db::origin(row, i, &key, ctx);
            c.parent = origin(5).map(|p| format!("{ID}:{p}"));
            for i in 6..9 {
                origin(i).iter().for_each(|other| c.relate(other));
            }
            // A delegated thread can name the one that started it only there.
            let delegated = origin(8);
            c.parent = c.parent.or(delegated.filter(|_| c.subagent).map(|p| format!("{ID}:{p}")));
            c.gone = row.get(9)?;
            c.logins.extend(row.get::<_, Option<String>>(10).unwrap_or_default());
            c.titles.extend(row.get::<_, Option<String>>(11).unwrap_or_default());
            out.push(c);
        }
        if ctx.is_ruled && db::has_columns(db, &[(NATIVE, &["thread_id", "payload_json"])])? {
            // A thread can have moved from one account to another.
            let own = if ask.id.is_some() { "thread_id = ?1" } else { "?1 is null" };
            let query = format!(
                "select distinct thread_id, coalesce(json_extract(payload_json,'$.providerInstanceId'),'') \
                 from {NATIVE} where json_valid(payload_json) and thread_id is not null and {own}"
            );
            let mut logins: HashMap<String, Vec<String>> = HashMap::new();
            let mut stmt = db.prepare_cached(&query)?;
            let mut rows = stmt.query([&ask.id])?;
            while let Some(row) = rows.next()? {
                let id = ask.id.clone().map_or_else(|| row.get(0), Ok)?;
                logins.entry(id).or_default().push(row.get(1).unwrap_or_default());
            }
            out.iter_mut().for_each(|c| c.logins.extend(logins.remove(&c.id).unwrap_or_default()));
        }
        let shown = if ctx.is_ruled { "" } else { "deleted_at is null and" };
        let query = format!(
            "select t.thread_id from {THREADS} t where {shown} json_valid(t.payload_json) is not 1 and {}",
            own.replace("?2", "?1")
        );
        let mut stmt = db.prepare_cached(&query)?;
        let mut rows = stmt.query([&ask.id])?;
        while let Some(row) = rows.next()? {
            ctx.lose(format!("{ID}:{}", row.get::<_, String>(0)?));
            ctx.note(ID, "threads have damaged records and were skipped", Some(path), 1);
        }
        Ok(Some(out))
    })
}

/// The messages of each of these threads, with `None` for a damaged one. When the
/// time limit passes, the later threads have none.
fn messages(path: &Path, ctx: &Ctx, threads: &[&str], only: &str) -> Result<Vec<Vec<Option<Message>>>, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Payload<'a> {
        #[serde(borrow)]
        created_by: json::Raw<'a>,
        #[serde(borrow)]
        text: json::Raw<'a>,
    }
    // A value can have another type in a damaged row.
    let message = |row: &rusqlite::Row| {
        let key = row.get::<_, String>(0).ok()?;
        let role = row.get::<_, String>(1).ok()?;
        let when = row.get::<_, String>(2).ok().and_then(|t| time::parse(&t));
        let payload = String::from_utf8_lossy(row.get_ref(3).ok()?.as_bytes().ok()?);
        let payload: Payload = serde_json::from_str(&payload).ok()?;
        let text = json::string(payload.text)?;
        let typed = match payload.created_by {
            Some(by) => json::cow(Some(by))? == "user",
            None => true,
        };
        Some(match role.as_str() {
            "assistant" => Message::new(key, when, Role::Assistant, text),
            "user" if typed => Message::new(key, when, Role::User, text),
            // Another agent, a schedule or T3 Code itself wrote this turn.
            _ => Message::new(key, when, Role::System, text).hidden(),
        })
    };
    let query = format!(
        "select message_id, role, created_at, payload_json from {MESSAGES} where thread_id = ?1 {only} \
         order by created_at, rowid"
    );
    db::read_each(path, ctx, &query, threads, |stmt, thread| {
        let mut out = Vec::new();
        let mut rows = stmt.query([thread])?;
        while !ctx.expired() {
            match rows.next() {
                Ok(Some(row)) => out.push(message(row)),
                Ok(None) => break,
                // What was read until now still counts, and the answer says that it is incomplete.
                Err(_) if ctx.expired() => break,
                Err(why) => return Err(why),
            }
        }
        Ok(out)
    })
}
