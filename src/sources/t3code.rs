//! T3 Code: one SQLite database, `statev2.sqlite`.
//! Format: `apps/server/src/persistence/Migrations/055_OrchestrationV2.ts` and
//! later migrations in <https://github.com/pingdotgg/t3code>.

use super::{Adapter, Ask, Link, State, Unit};
use crate::context::{Ctx, Env};
use crate::db;
use crate::json;
use crate::model::{Conversation, Message, Role};
use crate::time;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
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

/// The conversation of the other tool. It is null before that tool has started one.
const NATIVE_ID: &str = "case when not json_valid(n.payload_json) then null \
     when json_type(n.payload_json,'$.nativeThreadRef.nativeId') = 'text' \
     then json_extract(n.payload_json,'$.nativeThreadRef.nativeId') end";

/// True for a thread whose payload can be read. T3 Code always writes an object.
const IS_READABLE: &str = "case when json_valid(t.payload_json) then json_type(t.payload_json) = 'object' else 0 end";

/// True for a link that names both ends and whose thread can be read.
const IS_WHOLE: &str = "typeof(n.thread_id) = 'text' and typeof(n.driver) = 'text' and typeof(native) = 'text' \
     and (t.thread_id is null or case when json_valid(t.payload_json) then json_type(t.payload_json) = 'object' else 0 end)";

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

/// The thread that started this one. A delegated thread can name it only in the second place.
const PARENT: &str = "coalesce(json_extract(t.payload_json,'$.lineage.parentThreadId'), \
     json_extract(t.payload_json,'$.delegatedFrom.threadId'))";

const ROOT: &str = "(select p.workspace_root from projection_projects p where p.project_id = t.project_id)";

fn parent_in(row: &rusqlite::Row, at: usize) -> String {
    row.get::<_, Option<String>>(at).ok().flatten().map(|id| format!("{ID}:{id}")).unwrap_or_default()
}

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

    fn has_database_beside_files(&self) -> bool {
        true
    }

    fn can_run(&self) -> &[&str] {
        &["claude", "codex", "gemini", "opencode"]
    }

    fn state(&self, unit: &Unit, names: &HashSet<String>, ctx: &Ctx) -> State {
        let mut state = State::default();
        let ask = |id: &str| Ask { subagents: true, id: Some(id.to_owned()), ..Ask::default() };
        let quiet = ctx.quiet(None);
        // Without a list it hears nothing, so it needs no ids.
        let read = db::listen_and_read_many(ID, &unit.path, &OWNERS, &[], &quiet, |db, part| {
            let all = part.one();
            let mut linked = Vec::new();
            let is_read = linked_on(db, &all, &mut linked);
            // Kept also when a later step fails.
            state.lost.add(all.lost());
            state.linked.extend(linked.iter().map(|[inner, _]| inner.clone()));
            is_read?;
            #[cfg(test)]
            crate::engine::begins(crate::engine::BETWEEN);
            let outer = linked.iter().filter(|[inner, _]| names.contains(inner)).map(|[_, outer]| outer);
            let ids = outer.chain(names).filter_map(|name| name.strip_prefix(ID)?.strip_prefix(':'));
            // Also without any conversation, or a warning would tell that one was found.
            let ids: Vec<&str> = ids.chain([""]).collect::<BTreeSet<_>>().into_iter().collect();
            let mut own = Vec::new();
            for id in &ids {
                let Some(found) = threads_on(db, &ask(id), part)? else { return Ok(None) };
                own.extend(found);
                #[cfg(test)]
                crate::engine::a_step_ends()?;
            }
            let mut links = links_on(db, &ids, &HashMap::new(), part)?;
            // Like `links`: the turns count only where the thread runs a conversation.
            let runs = links.iter().filter(|l| !l.subagent && !l.deleted).filter_map(|l| l.outer.split_once(':'));
            let runs: Vec<String> = runs.map(|(_, id)| id.to_owned()).collect::<BTreeSet<_>>().into_iter().collect();
            let runs: Vec<&str> = runs.iter().map(String::as_str).collect();
            #[cfg(test)]
            crate::engine::a_step_ends()?;
            let (_, not_typed) = messages_on(db, part, &runs, "and role = 'user'")?;
            #[cfg(test)]
            crate::engine::a_step_ends()?;
            for link in &mut links {
                link.not_typed = not_typed.get(&link.outer).cloned().unwrap_or_default();
            }
            let linked = linked.into_iter().map(|[inner, _]| inner).collect();
            Ok(Some(State { lost: all.lost(), linked, found: Some((own, links)) }))
        });
        ctx.absorb_fd_flags(&quiet);
        // An attempt that was repeated counts only when the last one failed too.
        read.ok().flatten().unwrap_or(state)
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
                "select n.driver, {NATIVE_ID} native, coalesce(t.thread_id, n.thread_id), t.title, {SUBAGENT}, \
                    t.archived_at is not null, {folder}, t.thread_id is null or t.deleted_at is not null, \
                    json_extract(n.payload_json,'$.providerInstanceId'), {PARENT} \
             from {NATIVE} n left join {THREADS} t on t.thread_id = n.thread_id where {IS_WHOLE}"
            )
        };
        let read = db::read(&unit.path, ctx.deadline, |db| {
            let part = ctx.one();
            let damaged = damage(db, None, &part)?.iter().filter(|d| d.is_skipped).count() as u64;
            part.note(ID, "records of threads are damaged and were skipped", Some(&unit.path), damaged);
            if !db::has_columns(db, &[(NATIVE, &["thread_id", "driver", "payload_json"])])? {
                let has_threads = db::has_columns(db, &[(THREADS, &["thread_id"])])?;
                part.note(ID, crate::engine::UNKNOWN_LINKS, Some(&unit.path), has_threads.into());
                return Ok((vec![], part));
            }
            let mut stmt = db.prepare_cached(&query(&folder(db)?))?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let (driver, native): (String, String) = (row.get(0)?, row.get(1)?);
                let thread: String = row.get(2)?;
                if let Some(source) = ours(&driver) {
                    out.push(Link {
                        inner: format!("{source}:{native}"),
                        not_typed: Arc::default(),
                        outer: format!("{ID}:{thread}"),
                        parent: parent_in(row, 9),
                        title: row.get(3)?,
                        subagent: row.get::<_, Option<bool>>(4)?.unwrap_or_default(),
                        archived: row.get(5)?,
                        folder: row.get(6).unwrap_or_default(),
                        deleted: row.get(7)?,
                        login: row.get::<_, Option<String>>(8).unwrap_or_default().unwrap_or_default(),
                    });
                }
            }
            Ok((out, part))
        });
        let read = read.and_then(|(mut links, part)| {
            ctx.absorb(&part, None);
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
                format!(
                    "the links to other tools (table {NATIVE}) could not be read, so a conversation may show twice: {why}"
                ),
                Some(&unit.path),
            );
            vec![]
        })
    }

    fn linked(&self, unit: &Unit, ctx: &Ctx) -> Option<Vec<[String; 2]>> {
        let read = |db: &mut rusqlite::Connection| {
            let mut out = Vec::new();
            linked_on(db, ctx, &mut out).map(|()| out)
        };
        db::read(&unit.path, ctx.deadline, read).ok()
    }

    fn damaged(&self, unit: &Unit, ctx: &Ctx) -> Vec<String> {
        let read = db::read(&unit.path, ctx.deadline, |db| damage(db, None, &ctx.quiet(None)));
        // Whether the database can be read is said where its links are read.
        let mut rows: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for d in read.unwrap_or_default() {
            rows.entry(d.table)
                .or_default()
                .push(d.row.map_or_else(|| "without a number".into(), |row| row.to_string()));
        }
        let place = |(table, rows): (&str, Vec<String>)| {
            let more = if rows.len() > 10 { format!(" and {} more", rows.len() - 10) } else { String::new() };
            format!("the table {table}, row {}{more}", rows[..rows.len().min(10)].join(", "))
        };
        rows.into_iter().map(place).collect()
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

    fn shows_all_text(&self) -> bool {
        true
    }

    fn read_family(
        &self,
        unit: &Unit,
        ids: &[&str],
        ask: &Ask,
        ctx: &Ctx,
        sink: &mut dyn FnMut(Conversation),
        fresh_links: &mut Vec<Link>,
    ) -> bool {
        read_ids_in_tx(unit, ids, ask, ctx, sink, Some(fresh_links));
        true
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        if let Some(id) = ask.id.as_deref() {
            read_ids_in_tx(unit, &[id], ask, ctx, sink, None);
            return;
        }
        // Only for a link that opens the thread.
        let environment = environment(unit);
        let mut all: Vec<Conversation> = Vec::new();
        let result = threads(&unit.path, ask, ctx).and_then(|found| {
            let Some(found) = found else { return Ok(false) };
            let cached = ctx.db_cache.as_ref().and_then(|c| c.take_t3_messages(&unit.path));
            let texts = match cached {
                Some(mut by_thread) => found.iter().map(|c| by_thread.remove(&c.id).unwrap_or_default()).collect(),
                None => {
                    let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
                    let use_scan = ids.len() >= MIN_SCAN_THREADS
                        && ((ctx.hears_all() && ask.subagents) || should_scan_messages(&unit.path, ctx, ids.len()));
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
                all.extend(Some(c).filter(|c| !c.gone || !ctx.may_leave_out()));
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
        if ctx.hears_all() {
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

fn environment(unit: &Unit) -> Option<String> {
    let file = unit.path.parent()?.join("environment-id");
    // To open a pipe would wait for a writer.
    let text = file.is_file().then(|| crate::lines::small_file(&file).ok())?;
    text.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn read_ids_in_tx(
    unit: &Unit,
    ids: &[&str],
    ask: &Ask,
    ctx: &Ctx,
    sink: &mut dyn FnMut(Conversation),
    fresh_links: Option<&mut Vec<Link>>,
) {
    let environment = environment(unit);
    let want_links = fresh_links.is_some();
    let res = db::listen_and_read_many(ID, &unit.path, &OWNERS, ids, ctx, |db, part| {
        if !part.surely_hidden().is_empty() {
            return Ok((true, Vec::new(), HashMap::new(), Vec::new()));
        }
        let mut found = Vec::new();
        let mut known = true;
        for &id in ids {
            let one = Ask { id: Some(id.to_owned()), ..ask.clone() };
            match threads_on(db, &one, part)? {
                Some(rows) => found.extend(rows),
                None => known = false,
            }
        }
        let mut titles: HashMap<String, Vec<String>> = HashMap::new();
        if ask.old_titles {
            for &id in ids {
                let one = Ask { id: Some(id.to_owned()), ..ask.clone() };
                for (k, v) in old_titles_on(db, &one)? {
                    titles.entry(k).or_default().extend(v);
                }
            }
        }
        if !known {
            return Ok((false, Vec::new(), titles, Vec::new()));
        }
        let found_ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
        let (texts, not_typed) = messages_on(db, part, &found_ids, "")?;
        let mut all = Vec::new();
        for (mut c, texts) in found.into_iter().zip(texts) {
            c.gone |= texts.is_empty();
            let damaged = texts.iter().filter(|m| m.is_none()).count() as u64;
            if damaged > 0 {
                part.lose(c.key());
                part.note(ID, "messages are damaged or have no text and were skipped", Some(&unit.path), damaged);
            }
            c.messages = texts.into_iter().flatten().collect();
            all.extend(Some(c).filter(|c| !c.gone || !part.may_leave_out()));
        }
        let links = if want_links { links_on(db, ids, &not_typed, part)? } else { Vec::new() };
        Ok((true, all, titles, links))
    });
    let (result, mut all, mut titles, links) = match res {
        Ok((known, all, titles, links)) => (Ok(known), all, titles, links),
        Err(why) => (Err(why), Vec::new(), HashMap::new(), Vec::new()),
    };
    if let Some(out) = fresh_links {
        out.extend(links);
    }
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
    if ctx.hears_all() {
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

/// A row that another program damaged.
struct Damaged {
    table: &'static str,
    /// SQLite's own number of the row, where it has one.
    row: Option<i64>,
    /// False when only what the thread belongs to cannot be read.
    is_skipped: bool,
}

/// True in SQL for a value in the JSON of a row that is there and is neither of this type nor null.
fn odd_type(row: &str, path: &str, kind: &str) -> String {
    format!("coalesce(json_type({row}.payload_json,'$.{path}'),'null') not in ('{kind}','null')")
}

/// Finds the rows of threads, and of their links to other tools, that cannot be read, and loses
/// all that they can be about. Every reading of these tables asks here, so a rule sees the same
/// damage each time. What another program is still writing is not in the database yet.
fn damage(db: &rusqlite::Connection, ids: Option<&[&str]>, ctx: &Ctx) -> rusqlite::Result<Vec<Damaged>> {
    let all = || DRIVERS.iter().map(|(_, ours)| *ours);
    let row_of = |table| Ok::<_, rusqlite::Error>(db::row_number(db, table)?.unwrap_or("null"));
    let own = |id: &str| if ids.is_some() { format!("{id} = ?1") } else { "?1 is null".to_owned() };
    let ids: Vec<Option<&str>> = ids.map_or_else(|| vec![None], |ids| ids.iter().copied().map(Some).collect());
    let (mut out, mut threads) = (Vec::new(), Vec::new());
    if db::has_columns(db, &[(THREADS, &["thread_id", "payload_json"])])? {
        let not_text = [
            "lineage.parentThreadId",
            "lineage.rootThreadId",
            "lineage.relationshipToParent",
            "forkedFrom.threadId",
            "delegatedFrom.threadId",
        ]
        .map(|path| odd_type("t", path, "text"));
        let not_object = ["lineage", "forkedFrom", "delegatedFrom"].map(|path| odd_type("t", path, "object"));
        let query = format!(
            "select {}, t.thread_id, {IS_READABLE} from {THREADS} t where {} \
               and case when {IS_READABLE} then typeof(t.thread_id) <> 'text' or {} else 1 end",
            row_of(THREADS)?,
            own("t.thread_id"),
            [&not_text[..], &not_object].concat().join(" or ")
        );
        let mut stmt = db.prepare_cached(&query)?;
        for id in &ids {
            let mut rows = stmt.query([id])?;
            while let Some(row) = rows.next()? {
                match row.get::<_, String>(1) {
                    Ok(thread) => {
                        ctx.lose(format!("{ID}:{thread}"));
                        threads.push(thread);
                    }
                    // Any link can lead to it.
                    Err(_) => all().chain([ID]).for_each(|source| ctx.lose_source(source)),
                }
                ctx.lose_kin(ID);
                let is_skipped = !row.get::<_, bool>(2)? || row.get::<_, String>(1).is_err();
                out.push(Damaged { table: THREADS, row: row.get(0)?, is_skipped });
            }
        }
    }
    if !db::has_columns(db, &[(NATIVE, &["thread_id", "driver", "payload_json"])])? {
        // There are threads, and nobody can tell what they run.
        if db::has_columns(db, &[(THREADS, &["thread_id"])])? {
            all().chain([ID]).for_each(|source| ctx.lose_source(source));
        }
        return Ok(out);
    }
    // A null is only a value that is not there yet. T3 Code always writes the driver.
    let is_odd = format!(
        "case when json_valid(n.payload_json) then coalesce(typeof(n.thread_id) <> 'text' or json_type(n.payload_json) <> 'object' \
           or typeof(n.driver) not in ('text','null') or typeof(n.driver) = 'null' and {NATIVE_ID} is not null or {} or {}, 0) else 1 end",
        odd_type("n", "nativeThreadRef", "object"),
        odd_type("n", "nativeThreadRef.nativeId", "text"),
    );
    let row = row_of(NATIVE)?;
    let query = |which: &str| {
        format!(
            "select {row}, n.thread_id, n.driver, {NATIVE_ID}, {is_odd} from {NATIVE} n \
             where n.thread_id is not null and {which}"
        )
    };
    let (odd, of_thread) = (query(&format!("{} and {is_odd}", own("n.thread_id"))), query("n.thread_id = ?1"));
    let odd = ids.iter().map(|id| (&odd, *id, true));
    for (query, id, is_first) in odd.chain(threads.iter().map(|id| (&of_thread, Some(id.as_str()), false))) {
        let mut stmt = db.prepare_cached(query)?;
        let mut rows = stmt.query([id])?;
        while let Some(row) = rows.next()? {
            let is_odd: bool = row.get(4)?;
            let tools: Vec<&str> = match row.get::<_, String>(2) {
                Ok(driver) => ours(&driver).into_iter().collect(),
                Err(_) => all().collect(),
            };
            match row.get::<_, String>(3) {
                Ok(native) => tools.iter().for_each(|tool| ctx.lose(format!("{tool}:{native}"))),
                Err(_) if is_odd => tools.iter().for_each(|tool| ctx.lose_source(tool)),
                Err(_) => {}
            }
            if is_odd {
                match row.get::<_, String>(1) {
                    Ok(thread) => ctx.lose(format!("{ID}:{thread}")),
                    Err(_) => ctx.lose_source(ID),
                }
            }
            if is_first {
                out.push(Damaged { table: NATIVE, row: row.get(0)?, is_skipped: true });
            }
        }
    }
    Ok(out)
}

/// The names of both ends of every link. What a damaged row can be about is lost.
/// Both are kept when a later step fails.
fn linked_on(db: &rusqlite::Connection, ctx: &Ctx, out: &mut Vec<[String; 2]>) -> rusqlite::Result<()> {
    #[cfg(test)]
    crate::engine::a_step_ends()?;
    damage(db, None, ctx)?;
    #[cfg(test)]
    crate::engine::a_step_ends()?;
    if !db::has_columns(db, &[(THREADS, &["thread_id"])])? {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    // All of it is lost already.
    if !db::has_columns(db, &[(NATIVE, &["thread_id", "driver", "payload_json"])])? {
        return Ok(());
    }
    // The same join as in `links`, or an old link would look like a new one. A link whose
    // thread is damaged counts too: it can be a new one.
    let mut stmt = db.prepare_cached(&format!(
        "select n.driver, {NATIVE_ID} native, coalesce(t.thread_id, n.thread_id) \
         from {NATIVE} n left join {THREADS} t on t.thread_id = n.thread_id \
         where typeof(n.thread_id) = 'text' and typeof(n.driver) = 'text' and typeof(native) = 'text'"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(source) = ours(&row.get::<_, String>(0)?) {
            let (native, thread): (String, String) = (row.get(1)?, row.get(2)?);
            out.push([format!("{source}:{native}"), format!("{ID}:{thread}")]);
        }
        #[cfg(test)]
        crate::engine::a_step_ends()?;
    }
    Ok(())
}

fn links_on(
    db: &rusqlite::Connection,
    ids: &[&str],
    not_typed: &HashMap<String, Arc<HashSet<u64>>>,
    part: &Ctx,
) -> rusqlite::Result<Vec<Link>> {
    damage(db, Some(ids), part)?;
    if !db::has_columns(db, &[(NATIVE, &["thread_id", "driver", "payload_json"])])? {
        return Ok(vec![]);
    }
    let number = db::row_number(db, NATIVE)?;
    let order_col = number.map_or("0".to_owned(), |n| format!("n.{n}"));
    let query = format!(
        "select n.driver, {NATIVE_ID} native, coalesce(t.thread_id, n.thread_id), t.title, {SUBAGENT}, \
            t.archived_at is not null, {}, t.thread_id is null or t.deleted_at is not null, \
            json_extract(n.payload_json,'$.providerInstanceId'), {order_col}, {PARENT} \
         from {NATIVE} n left join {THREADS} t on t.thread_id = n.thread_id where n.thread_id = ?1 and {IS_WHOLE}",
        folder(db)?
    );
    let mut stmt = db.prepare_cached(&query)?;
    let mut out: Vec<(i64, Link)> = Vec::new();
    for &id in ids {
        let mut rows = stmt.query([id])?;
        while let Some(row) = rows.next()? {
            let (driver, native): (String, String) = (row.get(0)?, row.get(1)?);
            let thread: String = row.get(2)?;
            if let Some(source) = ours(&driver) {
                let outer = format!("{ID}:{thread}");
                let rowid: i64 = row.get(9).unwrap_or(0);
                out.push((
                    rowid,
                    Link {
                        inner: format!("{source}:{native}"),
                        not_typed: not_typed.get(&outer).cloned().unwrap_or_default(),
                        outer,
                        parent: parent_in(row, 10),
                        title: row.get(3)?,
                        subagent: row.get::<_, Option<bool>>(4)?.unwrap_or_default(),
                        archived: row.get(5)?,
                        folder: row.get(6).unwrap_or_default(),
                        deleted: row.get(7)?,
                        login: row.get::<_, Option<String>>(8).unwrap_or_default().unwrap_or_default(),
                    },
                ));
            }
        }
    }
    if number.is_some() {
        out.sort_by_key(|(rowid, _)| *rowid);
    }
    Ok(out.into_iter().map(|(_, l)| l).collect())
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
    let read = db::read(&unit.path, ctx.deadline, |db| old_titles_on(db, ask));
    read.unwrap_or_else(|why| {
        ctx.warn(ID, format!("the database {why}"), Some(&unit.path));
        HashMap::new()
    })
}

fn old_titles_on(db: &rusqlite::Connection, ask: &Ask) -> rusqlite::Result<HashMap<String, Vec<String>>> {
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
    db::read(path, ctx.deadline, |db| threads_on(db, ask, ctx))
}

fn threads_on(db: &rusqlite::Connection, ask: &Ask, ctx: &Ctx) -> rusqlite::Result<Option<Vec<Conversation>>> {
    let wanted: [(&str, &[&str]); 2] = [
        (THREADS, &["thread_id", "project_id", "title", "archived_at", "deleted_at", "payload_json"]),
        (MESSAGES, &["thread_id", "message_id", "role", "created_at", "payload_json"]),
    ];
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
         from {THREADS} t where (?3 or t.deleted_at is null) and {IS_READABLE} \
           and typeof(t.thread_id) = 'text' and (?1 or not {SUBAGENT}) and (not ?4 or {SUBAGENT}) and {own} order by t.rowid",
        folder(db)?
    );
    let mut stmt = db.prepare_cached(&query)?;
    let gives_all = !ctx.may_leave_out();
    let mut rows =
        stmt.query(rusqlite::params![ask.subagents || ask.id.is_some(), ask.id, gives_all, ask.only_subagents])?;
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
    if ctx.hears_all() && db::has_columns(db, &[(NATIVE, &["thread_id", "payload_json"])])? {
        // A thread can have moved from one account to another.
        let own = if ask.id.is_some() { "thread_id = ?1" } else { "?1 is null" };
        let query = format!(
            "select distinct thread_id, coalesce(json_extract(payload_json,'$.providerInstanceId'),'') \
             from {NATIVE} where json_valid(payload_json) and typeof(thread_id) = 'text' and {own}"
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
    let one = ask.id.as_deref().map(|id| [id]);
    damage(db, one.as_ref().map(|one| &one[..]), ctx)?;
    Ok(Some(out))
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
type LinkScanPart = (HashMap<String, HashSet<u64>>, Vec<(String, OrderedMsg)>);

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

/// Reads `MESSAGES` in pieces on several threads. `take` gets each row, with the number of
/// the row after `columns`. Each piece has a result of its own.
fn scan_messages<T: Default + Send>(
    path: &Path,
    ctx: &Ctx,
    (columns, only): (&str, Option<&str>),
    take: impl Fn(&rusqlite::Row, &mut T) -> rusqlite::Result<()> + Sync,
) -> Result<Vec<T>, String> {
    let read = |range: &RowRange| {
        let number = range.map_or("0", |(name, ..)| name);
        let place = range.map(|(name, ..)| format!("{name} between ?1 and ?2"));
        let which: Vec<&str> = place.as_deref().into_iter().chain(only).collect();
        let which = if which.is_empty() { String::new() } else { format!("where {}", which.join(" and ")) };
        let query = format!("select {columns}, {number} from {MESSAGES} {which}");
        db::read(path, ctx.deadline, |db| {
            // `read` can start again.
            let mut part = T::default();
            let mut stmt = db.prepare_cached(&query)?;
            let mut rows = match range {
                Some((_, from, to)) => stmt.query([from, to])?,
                None => stmt.query([])?,
            };
            while !ctx.expired() {
                match rows.next() {
                    Ok(Some(row)) => take(row, &mut part)?,
                    Ok(None) => break,
                    Err(_) if ctx.expired() => break,
                    Err(why) => return Err(why),
                }
            }
            Ok(part)
        })
    };
    let mut all = Vec::new();
    for pieces in &message_pieces(path, ctx)? {
        let next = AtomicUsize::new(0);
        let work = || {
            db::wait_with(ctx);
            let mut own = Vec::new();
            while !ctx.expired()
                && let Some(range) = pieces.get(next.fetch_add(1, Ordering::Relaxed))
            {
                let read = read(range);
                ctx.pass_on_fd_flags();
                own.push(read?);
            }
            Ok(own)
        };
        let parts: Vec<Result<Vec<T>, String>> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..ctx.threads.min(pieces.len())).map(|_| scope.spawn(work)).collect();
            workers.into_iter().map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect()
        });
        for part in parts {
            all.extend(part?);
        }
    }
    Ok(all)
}

/// The messages in the order that SQLite gives them for one thread.
fn in_order(mut items: Vec<OrderedMsg>) -> Vec<Option<Message>> {
    items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    items.into_iter().map(|(_, _, m)| m).collect()
}

/// The marks of each of these threads, by its name in other tools.
fn by_thread(threads: &[&str], mut marks: HashMap<String, HashSet<u64>>) -> HashMap<String, Arc<HashSet<u64>>> {
    let mut marks = |t: &&str| Arc::new(marks.remove(*t).unwrap_or_default());
    threads.iter().map(|t| (format!("{ID}:{t}"), marks(t))).collect()
}

const WHOLE: &str = "thread_id, message_id, role, created_at, payload_json";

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
    let bytes_used = AtomicUsize::new(0);
    let is_over = || bytes_used.load(Ordering::Relaxed) > MAX_CACHED_MSG_BYTES;
    let parts = scan_messages(path, ctx, (WHOLE, None), |row, (marks, rows): &mut LinkScanPart| {
        let Ok(thread) = row.get::<_, String>(0) else { return Ok(()) };
        let message = parse_message_row(row, 1);
        if wanted.contains(thread.as_str())
            && row.get::<_, String>(2).is_ok_and(|r| r == "user")
            && let Some(m) = message.as_ref().filter(|m| m.hidden)
        {
            marks.entry(thread.clone()).or_default().insert(super::mark(&m.text));
        }
        if is_over() {
            rows.clear();
        } else {
            bytes_used.fetch_add(message.as_ref().map_or(0, |m| m.text.len()) + 64, Ordering::Relaxed);
            rows.push((thread, (row.get(3).ok(), row.get(5).unwrap_or(0), message)));
        }
        Ok(())
    })?;
    let mut all_marks: HashMap<String, HashSet<u64>> = HashMap::new();
    let mut grouped: HashMap<String, Vec<OrderedMsg>> = HashMap::new();
    for (marks, rows) in parts {
        marks.into_iter().for_each(|(thread, set)| all_marks.entry(thread).or_default().extend(set));
        if !is_over() {
            rows.into_iter().for_each(|(thread, row)| grouped.entry(thread).or_default().push(row));
        }
    }
    if let Some(cache) = ctx.db_cache.as_ref().filter(|_| !is_over() && !ctx.expired()) {
        let cached = grouped.into_iter().map(|(thread, items)| (thread, in_order(items))).collect();
        cache.put_t3_messages(path, before_stamp, cached);
    }
    Ok(by_thread(wanted_threads, all_marks))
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
        type Marks = HashMap<String, HashSet<u64>>;
        let what = ("thread_id, payload_json", Some("role = 'user'"));
        let parts = scan_messages(path, ctx, what, |row, marks: &mut Marks| {
            if let Ok(thread) = row.get::<_, String>(0)
                && wanted.contains(thread.as_str())
                && let Some(mark) = not_typed_mark(row, 1)
            {
                marks.entry(thread).or_default().insert(mark);
            }
            Ok(())
        })?;
        let mut all = Marks::new();
        parts.into_iter().flatten().for_each(|(thread, set)| all.entry(thread).or_default().extend(set));
        return Ok(by_thread(threads, all));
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
    let parts = scan_messages(path, ctx, (WHOLE, None), |row, rows: &mut Vec<(usize, OrderedMsg)>| {
        if let Ok(thread) = row.get::<_, String>(0)
            && let Some(slot) = index.get(thread.as_str())
        {
            rows.push((*slot, (row.get(3).ok(), row.get(5).unwrap_or(0), parse_message_row(row, 1))));
        }
        Ok(())
    })?;
    let mut grouped: Vec<Vec<OrderedMsg>> = vec![Vec::new(); threads.len()];
    parts.into_iter().flatten().for_each(|(slot, row)| grouped[slot].push(row));
    Ok(grouped.into_iter().map(in_order).collect())
}

type MessagesWithMarks = (Vec<Vec<Option<Message>>>, HashMap<String, Arc<HashSet<u64>>>);

fn messages_on(
    db: &rusqlite::Connection,
    ctx: &Ctx,
    threads: &[&str],
    only: &str,
) -> rusqlite::Result<MessagesWithMarks> {
    let number = db::row_number(db, MESSAGES)?;
    let then = number.map_or(String::new(), |n| format!(", {n}"));
    let query = format!(
        "select message_id, role, created_at, payload_json from {MESSAGES} where thread_id = ?1 {only} \
         order by created_at{then}"
    );
    let mut stmt = db.prepare_cached(&query)?;
    let mut all = Vec::with_capacity(threads.len());
    let mut not_typed: HashMap<String, Arc<HashSet<u64>>> = HashMap::new();
    for thread in threads {
        let mut out = Vec::new();
        let mut marks = HashSet::new();
        let mut rows = stmt.query([thread])?;
        while !ctx.expired() {
            match rows.next() {
                Ok(Some(row)) => {
                    let msg = parse_message_row(row, 0);
                    if row.get::<_, String>(1).is_ok_and(|r| r == "user")
                        && let Some(m) = msg.as_ref().filter(|m| m.hidden)
                    {
                        marks.insert(super::mark(&m.text));
                    }
                    out.push(msg);
                }
                Ok(None) => break,
                Err(_) if ctx.expired() => break,
                Err(why) => return Err(why),
            }
        }
        if !marks.is_empty() {
            not_typed.insert(format!("{ID}:{thread}"), Arc::new(marks));
        }
        all.push(out);
    }
    Ok((all, not_typed))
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
