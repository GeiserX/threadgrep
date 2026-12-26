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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use unicode_normalization::UnicodeNormalization;

/// Maximum database file size for combining `links` and `read` into a single
/// cached in-memory read of `orchestration_v2_projection_messages`.
const MAX_COMBINED_DB_BYTES: u64 = 256 << 20;
/// Maximum total message text bytes kept in the one-shot per-request cache
/// between `T3Code::links` and `T3Code::read`.
const MAX_CACHED_MSG_BYTES: usize = 128 << 20;
/// Number of pieces for parallel sequential scans of `MESSAGES`.
const MSG_PIECES: i64 = 64;
/// Minimum thread count before choosing a parallel table scan over per-thread lookups.
const MIN_SCAN_THREADS: usize = 32;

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
            let not_typed = if threads.is_empty() {
                HashMap::new()
            } else if unit.size <= MAX_COMBINED_DB_BYTES && ctx.db_cache.is_some() {
                links_and_cache_messages(&unit.path, ctx, &threads)?
            } else {
                not_typed_user_messages(&unit.path, ctx, &threads)?
            };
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
            let cached = if ask.id.is_none() {
                ctx.db_cache.as_ref().and_then(|c| c.take_t3_messages(&unit.path))
            } else {
                None
            };
            let texts = match cached {
                Some(mut by_thread) => found.iter().map(|c| by_thread.remove(&c.id).unwrap_or_default()).collect(),
                None => {
                    let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
                    let use_scan = ids.len() >= MIN_SCAN_THREADS
                        && ((ask.id.is_none() && ctx.is_ruled && ask.subagents)
                            || should_scan_messages(&unit.path, ctx, ids.len()));
                    if use_scan {
                        messages_by_scan(&unit.path, ctx, &ids)?
                    } else {
                        messages(&unit.path, ctx, &ids, "")?
                    }
                }
            };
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
        let mut places = Vec::new();
        for table in ["orchestration_events", "orchestration_v2_events"] {
            if db::has_columns(db, &[(table, &["payload_json"])])? {
                places.extend(db::owner_columns(db, &OWNERS, table)?.into_iter().map(|column| (table, column)));
            }
        }
        for (table, thread) in &places {
            let (about, ids) = match &ask.id {
                Some(id) => (
                    db::is_about(db, table, thread)?,
                    db::stored_forms(db, table, thread, id)?.into_iter().map(Some).collect(),
                ),
                None => (vec!["?1 is null".to_owned()], vec![None]),
            };
            for (about, stored) in about.iter().flat_map(|about| ids.iter().map(move |id| (about, id))) {
                let query = format!(
                    "select distinct t.{thread}, case when json_valid(t.payload_json) then json_extract(t.payload_json,'$.title') end \
                 from {table} t where {about} and t.payload_json like '%\"title\"%'"
                );
                let mut stmt = db.prepare_cached(&query)?;
                let mut rows = stmt.query([stored])?;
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
            // The id can be stored with its accents in another form.
            let one = |id: &str| id.nfc().collect::<String>();
            let ids: Vec<Option<String>> = match &ask.id {
                Some(id) => db::stored_forms(db, NATIVE, "thread_id", id)?.into_iter().map(Some).collect(),
                None => vec![None],
            };
            for stored in &ids {
                let mut rows = stmt.query([stored])?;
                while let Some(row) = rows.next()? {
                    let id = ask.id.clone().map_or_else(|| row.get(0), Ok)?;
                    logins.entry(one(&id)).or_default().push(row.get(1).unwrap_or_default());
                }
            }
            out.iter_mut().for_each(|c| c.logins.extend(logins.get(&one(&c.id)).into_iter().flatten().cloned()));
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

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagePayload<'a> {
    #[serde(borrow)]
    created_by: json::Raw<'a>,
    #[serde(borrow)]
    text: json::Raw<'a>,
}

/// Parses one row `(message_id, role, created_at, payload_json)` starting at column `base`.
fn parse_message_row(row: &rusqlite::Row, base: usize) -> Option<Message> {
    let key = row.get::<_, String>(base).ok()?;
    let role = row.get::<_, String>(base + 1).ok()?;
    let when = row.get::<_, String>(base + 2).ok().and_then(|t| time::parse(&t));
    let payload = String::from_utf8_lossy(row.get_ref(base + 3).ok()?.as_bytes().ok()?);
    let payload: MessagePayload = serde_json::from_str(&payload).ok()?;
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
}

/// Returns `Some(mark)` if a `role = 'user'` payload was not typed by a user.
fn not_typed_mark(row: &rusqlite::Row, payload_col: usize) -> Option<u64> {
    let bytes = row.get_ref(payload_col).ok()?.as_bytes().ok()?;
    let payload = String::from_utf8_lossy(bytes);
    // Fast skip: if neither `createdBy` nor a `\u` escape appears, `created_by` is None (user-typed).
    if !payload.contains("createdBy") && !payload.contains("\\u") {
        return None;
    }
    let payload: MessagePayload = serde_json::from_str(&payload).ok()?;
    let by = payload.created_by?;
    if json::cow(Some(by))? == "user" {
        return None;
    }
    let text = json::string(payload.text)?;
    Some(super::mark(&text))
}

fn should_scan_messages(path: &Path, ctx: &Ctx, wanted_threads: usize) -> bool {
    let total = db::read(path, ctx.deadline, |db| {
        db.query_row(&format!("select count(*) from {THREADS}"), [], |r| r.get::<_, i64>(0))
    });
    match total {
        Ok(total) if total > 0 => (wanted_threads as i64).saturating_mul(4) >= total.saturating_mul(3),
        _ => false,
    }
}

/// The name of the row number, and the first and the last one of a piece.
type RowRange = Option<(&'static str, i64, i64)>;
type PiecePlan = [Vec<RowRange>; 2];
type OrderedMsg = (Option<String>, i64, Option<Message>);
type RowItem = (String, Option<String>, i64, Option<Message>);
type LinkScanPart = (HashMap<String, HashSet<u64>>, Vec<RowItem>);

fn message_pieces(path: &Path, ctx: &Ctx) -> Result<PiecePlan, String> {
    let numbers = db::read(path, ctx.deadline, |db| Ok(db::row_numbers(db, MESSAGES)))?;
    let (mut main, mut tails) = (Vec::new(), Vec::new());
    match numbers {
        Some(db::RowNumbers { name, first: Some(first), last: Some(last) }) => {
            let step = (last.saturating_sub(first) / MSG_PIECES).max(256);
            if last < i64::MAX {
                tails.push(Some((name, last + 1, i64::MAX)));
            }
            let mut from = first;
            loop {
                let to = from.saturating_add(step);
                main.push(Some((name, from, to.min(last))));
                if to >= last {
                    break;
                }
                from = to + 1;
            }
        }
        Some(numbers) => tails.push(Some((numbers.name, i64::MIN, i64::MAX))),
        None => main.push(None),
    }
    Ok([main, tails])
}

/// Reads `MESSAGES` once for both `T3Code::links` and `T3Code::read` on small/medium
/// databases, storing the parsed messages in `ctx.db_cache` if they fit within
/// `MAX_CACHED_MSG_BYTES`.
fn links_and_cache_messages(
    path: &Path,
    ctx: &Ctx,
    wanted_threads: &[&str],
) -> Result<HashMap<String, Arc<HashSet<u64>>>, String> {
    let before_stamp = db::stamps(path);
    let wanted: HashSet<&str> = wanted_threads.iter().copied().collect();
    let plan = message_pieces(path, ctx)?;
    let bytes_used = AtomicUsize::new(0);
    let over_budget = AtomicBool::new(false);

    let mut all_marks: HashMap<String, HashSet<u64>> = HashMap::new();
    let mut all_rows: Vec<RowItem> = Vec::new();

    for pieces in &plan {
        if pieces.is_empty() || ctx.expired() {
            continue;
        }
        let next = AtomicUsize::new(0);
        let parts: Vec<Result<LinkScanPart, String>> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..ctx.threads.min(pieces.len()).max(1))
                .map(|_| {
                    scope.spawn(|| {
                        let mut local_marks: HashMap<String, HashSet<u64>> = HashMap::new();
                        let mut local_rows: Vec<RowItem> = Vec::new();
                        while !ctx.expired()
                            && let Some(range) = pieces.get(next.fetch_add(1, Ordering::Relaxed))
                        {
                            let kept = local_rows.len();
                            db::read(path, ctx.deadline, |db| {
                                // `read` can start again.
                                local_rows.truncate(kept);
                                let (sql, has_range) = match range {
                                    Some((number, ..)) => (
                                        format!(
                                            "select thread_id, message_id, role, created_at, payload_json, {number} \
                                             from {MESSAGES} where {number} between ?1 and ?2"
                                        ),
                                        true,
                                    ),
                                    None => (
                                        format!(
                                            "select thread_id, message_id, role, created_at, payload_json, 0 \
                                             from {MESSAGES}"
                                        ),
                                        false,
                                    ),
                                };
                                let mut stmt = db.prepare_cached(&sql)?;
                                let mut rows = match range {
                                    Some((_, from, to)) if has_range => stmt.query([from, to])?,
                                    _ => stmt.query([])?,
                                };
                                while !ctx.expired() {
                                    match rows.next() {
                                        Ok(Some(row)) => {
                                            let Ok(tid) = row.get::<_, String>(0) else { continue };
                                            let created_at = row.get::<_, String>(3).ok();
                                            let rowid = row.get::<_, i64>(5).unwrap_or(0);
                                            let msg = parse_message_row(row, 1);
                                            if wanted.contains(tid.as_str())
                                                && row.get::<_, String>(2).is_ok_and(|r| r == "user")
                                                && let Some(m) = msg.as_ref().filter(|m| m.hidden)
                                            {
                                                local_marks
                                                    .entry(tid.clone())
                                                    .or_default()
                                                    .insert(super::mark(&m.text));
                                            }
                                            if !over_budget.load(Ordering::Relaxed) {
                                                let sz = msg.as_ref().map_or(0, |m| m.text.len()) + 64;
                                                if bytes_used.fetch_add(sz, Ordering::Relaxed) + sz
                                                    > MAX_CACHED_MSG_BYTES
                                                {
                                                    over_budget.store(true, Ordering::Relaxed);
                                                    local_rows.clear();
                                                } else {
                                                    local_rows.push((tid, created_at, rowid, msg));
                                                }
                                            }
                                        }
                                        Ok(None) => break,
                                        Err(_) if ctx.expired() => break,
                                        Err(why) => return Err(why),
                                    }
                                }
                                Ok(())
                            })?;
                        }
                        Ok((local_marks, local_rows))
                    })
                })
                .collect();
            workers.into_iter().map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect()
        });
        for part in parts {
            let (marks, rows) = part?;
            for (tid, set) in marks {
                all_marks.entry(tid).or_default().extend(set);
            }
            if !over_budget.load(Ordering::Relaxed) {
                all_rows.extend(rows);
            } else {
                all_rows.clear();
            }
        }
    }

    if !over_budget.load(Ordering::Relaxed)
        && !ctx.expired()
        && let Some(cache) = &ctx.db_cache
    {
        let mut grouped: HashMap<String, Vec<OrderedMsg>> = HashMap::new();
        for (tid, created_at, rowid, msg) in all_rows {
            grouped.entry(tid).or_default().push((created_at, rowid, msg));
        }
        let mut cached: HashMap<String, Vec<Option<Message>>> = HashMap::with_capacity(grouped.len());
        for (tid, mut items) in grouped {
            items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
            cached.insert(tid, items.into_iter().map(|(_, _, m)| m).collect());
        }
        cache.put_t3_messages(path, before_stamp, cached);
    }

    Ok(wanted_threads
        .iter()
        .map(|t| (format!("{ID}:{t}"), Arc::new(all_marks.remove(*t).unwrap_or_default())))
        .collect())
}

/// Computes `not_typed` marks for `T3Code::links` by reading only `role = 'user'`
/// rows (without `ORDER BY` and without touching `role = 'assistant'` overflow pages).
fn not_typed_user_messages(
    path: &Path,
    ctx: &Ctx,
    threads: &[&str],
) -> Result<HashMap<String, Arc<HashSet<u64>>>, String> {
    if threads.len() >= MIN_SCAN_THREADS && should_scan_messages(path, ctx, threads.len()) {
        let wanted: HashSet<&str> = threads.iter().copied().collect();
        let plan = message_pieces(path, ctx)?;
        let mut all_marks: HashMap<String, HashSet<u64>> = HashMap::new();
        for pieces in &plan {
            if pieces.is_empty() || ctx.expired() {
                continue;
            }
            let next = AtomicUsize::new(0);
            let parts: Vec<Result<HashMap<String, HashSet<u64>>, String>> = std::thread::scope(|scope| {
                let workers: Vec<_> = (0..ctx.threads.min(pieces.len()).max(1))
                    .map(|_| {
                        scope.spawn(|| {
                            let mut local: HashMap<String, HashSet<u64>> = HashMap::new();
                            while !ctx.expired()
                                && let Some(range) = pieces.get(next.fetch_add(1, Ordering::Relaxed))
                            {
                                db::read(path, ctx.deadline, |db| {
                                    let (sql, has_range) = match range {
                                        Some((number, ..)) => (
                                            format!(
                                                "select thread_id, payload_json from {MESSAGES} \
                                                 where {number} between ?1 and ?2 and role = 'user'"
                                            ),
                                            true,
                                        ),
                                        None => (
                                            format!(
                                                "select thread_id, payload_json from {MESSAGES} where role = 'user'"
                                            ),
                                            false,
                                        ),
                                    };
                                    let mut stmt = db.prepare_cached(&sql)?;
                                    let mut rows = match range {
                                        Some((_, from, to)) if has_range => stmt.query([from, to])?,
                                        _ => stmt.query([])?,
                                    };
                                    while !ctx.expired() {
                                        match rows.next() {
                                            Ok(Some(row)) => {
                                                let Ok(tid) = row.get::<_, String>(0) else { continue };
                                                if wanted.contains(tid.as_str())
                                                    && let Some(mark) = not_typed_mark(row, 1)
                                                {
                                                    local.entry(tid).or_default().insert(mark);
                                                }
                                            }
                                            Ok(None) => break,
                                            Err(_) if ctx.expired() => break,
                                            Err(why) => return Err(why),
                                        }
                                    }
                                    Ok(())
                                })?;
                            }
                            Ok(local)
                        })
                    })
                    .collect();
                workers.into_iter().map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect()
            });
            for part in parts {
                for (tid, set) in part? {
                    all_marks.entry(tid).or_default().extend(set);
                }
            }
        }
        return Ok(threads
            .iter()
            .map(|t| (format!("{ID}:{t}"), Arc::new(all_marks.remove(*t).unwrap_or_default())))
            .collect());
    }
    let query = format!("select payload_json from {MESSAGES} where thread_id = ?1 and role = 'user'");
    let marks = db::read_each(path, ctx, &query, threads, |stmt, thread| {
        let mut out = HashSet::new();
        let mut rows = stmt.query([thread])?;
        while !ctx.expired() {
            match rows.next() {
                Ok(Some(row)) => {
                    if let Some(mark) = not_typed_mark(row, 0) {
                        out.insert(mark);
                    }
                }
                Ok(None) => break,
                Err(_) if ctx.expired() => break,
                Err(why) => return Err(why),
            }
        }
        Ok(Arc::new(out))
    })?;
    Ok(threads.iter().map(|t| format!("{ID}:{t}")).zip(marks).collect())
}

/// Reads messages for many threads via a parallel scan of `MESSAGES`,
/// sorting each thread's rows by `(created_at, rowid)` to match SQLite ordering.
fn messages_by_scan(path: &Path, ctx: &Ctx, threads: &[&str]) -> Result<Vec<Vec<Option<Message>>>, String> {
    let index: HashMap<&str, usize> = threads.iter().enumerate().map(|(i, t)| (*t, i)).collect();
    let plan = message_pieces(path, ctx)?;
    type Item = (usize, Option<String>, i64, Option<Message>);
    let mut grouped: Vec<Vec<OrderedMsg>> = vec![Vec::new(); threads.len()];

    for pieces in &plan {
        if pieces.is_empty() || ctx.expired() {
            continue;
        }
        let next = AtomicUsize::new(0);
        let parts: Vec<Result<Vec<Item>, String>> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..ctx.threads.min(pieces.len()).max(1))
                .map(|_| {
                    scope.spawn(|| {
                        let mut local = Vec::new();
                        while !ctx.expired()
                            && let Some(range) = pieces.get(next.fetch_add(1, Ordering::Relaxed))
                        {
                            let kept = local.len();
                            db::read(path, ctx.deadline, |db| {
                                // `read` can start again.
                                local.truncate(kept);
                                let (sql, has_range) = match range {
                                    Some((number, ..)) => (
                                        format!(
                                            "select thread_id, message_id, role, created_at, payload_json, {number} \
                                             from {MESSAGES} where {number} between ?1 and ?2"
                                        ),
                                        true,
                                    ),
                                    None => (
                                        format!(
                                            "select thread_id, message_id, role, created_at, payload_json, 0 \
                                             from {MESSAGES}"
                                        ),
                                        false,
                                    ),
                                };
                                let mut stmt = db.prepare_cached(&sql)?;
                                let mut rows = match range {
                                    Some((_, from, to)) if has_range => stmt.query([from, to])?,
                                    _ => stmt.query([])?,
                                };
                                while !ctx.expired() {
                                    match rows.next() {
                                        Ok(Some(row)) => {
                                            let Ok(tid) = row.get::<_, String>(0) else { continue };
                                            let Some(&slot) = index.get(tid.as_str()) else { continue };
                                            let created_at = row.get::<_, String>(3).ok();
                                            let rowid = row.get::<_, i64>(5).unwrap_or(0);
                                            local.push((slot, created_at, rowid, parse_message_row(row, 1)));
                                        }
                                        Ok(None) => break,
                                        Err(_) if ctx.expired() => break,
                                        Err(why) => return Err(why),
                                    }
                                }
                                Ok(())
                            })?;
                        }
                        Ok(local)
                    })
                })
                .collect();
            workers.into_iter().map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect()
        });
        for part in parts {
            for (slot, created_at, rowid, msg) in part? {
                grouped[slot].push((created_at, rowid, msg));
            }
        }
    }

    Ok(grouped
        .into_iter()
        .map(|mut items| {
            items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
            items.into_iter().map(|(_, _, m)| m).collect()
        })
        .collect())
}

/// The messages of each of these threads, with `None` for a damaged one. When the
/// time limit passes, the later threads have none.
fn messages(path: &Path, ctx: &Ctx, threads: &[&str], only: &str) -> Result<Vec<Vec<Option<Message>>>, String> {
    let number = db::read(path, ctx.deadline, |db| db::row_number(db, MESSAGES))?;
    let then = number.map_or(String::new(), |n| format!(", {n}"));
    let query = format!(
        "select message_id, role, created_at, payload_json from {MESSAGES} where thread_id = ?1 {only} \
         order by created_at{then}"
    );
    db::read_each(path, ctx, &query, threads, |stmt, thread| {
        let mut out = Vec::new();
        let mut rows = stmt.query([thread])?;
        while !ctx.expired() {
            match rows.next() {
                Ok(Some(row)) => out.push(parse_message_row(row, 0)),
                Ok(None) => break,
                // What was read until now still counts, and the answer says that it is incomplete.
                Err(_) if ctx.expired() => break,
                Err(why) => return Err(why),
            }
        }
        Ok(out)
    })
}
