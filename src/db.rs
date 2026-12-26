//! Opens somebody else's SQLite database without changing it.

use crate::context::Ctx;
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::{Connection, OpenFlags};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn side_file(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// The database keeps its changes in a write-ahead log (byte 18 of the header).
fn uses_wal(path: &Path) -> std::io::Result<bool> {
    let mut head = [0u8; 20];
    std::fs::File::open(path)?.read_exact(&mut head)?;
    Ok(head[18] == 2)
}

fn uri(path: &Path, immutable: bool) -> Option<String> {
    let mut out = String::from("file:");
    for b in path.to_str()?.bytes() {
        if b.is_ascii_alphanumeric() || b"/._-~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out.push_str(if immutable { "?mode=ro&immutable=1" } else { "?mode=ro" });
    Some(out)
}

/// Runs `read` on a read-only connection.
///
/// A write-ahead-log database with no log beside it has no writer. SQLite would
/// still create the log files to read it, so it is opened as immutable instead.
/// If a writer appears meanwhile, the read is repeated the normal way.
///
/// SQLite stops inside a long query when `deadline` passes.
pub fn read<T>(
    path: &Path,
    deadline: Option<Instant>,
    mut read: impl FnMut(&mut Connection) -> rusqlite::Result<T>,
) -> Result<T, String> {
    let wal = uses_wal(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::UnexpectedEof => "not a SQLite database".to_owned(),
        _ => format!("cannot be read: {}", e.kind()),
    })?;
    let log = side_file(path, "-wal");
    let mut run = |immutable: bool| -> Result<T, String> {
        let uri = uri(path, immutable).ok_or("the path is not UTF-8")?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut db = Connection::open_with_flags(uri, flags).map_err(explain)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(explain)?;
        db.pragma_update(None, "query_only", true).map_err(explain)?;
        // Sorting must not write to a folder that a variable names.
        db.pragma_update(None, "temp_store", "memory").map_err(explain)?;
        if let Some(deadline) = deadline {
            db.progress_handler(10_000, Some(move || Instant::now() >= deadline)).map_err(explain)?;
        }
        read(&mut db).map_err(explain)
    };
    if wal && !log.exists() {
        let result = run(true);
        if !log.exists() {
            return result;
        }
    }
    run(false)
}

fn explain(e: rusqlite::Error) -> String {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseCorrupt, DatabaseLocked, NotADatabase, OperationInterrupted};
    match e.sqlite_error_code() {
        Some(DatabaseBusy | DatabaseLocked) => "is locked by another program".into(),
        Some(DatabaseCorrupt) => "is damaged".into(),
        Some(OperationInterrupted) => "was not read to the end: the time limit passed".into(),
        Some(NotADatabase) => "is not a SQLite database".into(),
        _ => match e {
            // Without the query, which can be long and private.
            rusqlite::Error::SqlInputError { msg, .. } => format!("cannot be read: {msg}"),
            other => format!("cannot be read: {other}"),
        },
    }
}

/// Runs a query that the user wrote in the config. SQLite itself refuses
/// everything except reading: no writes, no `attach`, no `pragma`, no loading
/// of extensions. `each` gets every row and returns false to stop.
pub fn read_guarded(
    path: &Path,
    query: &str,
    deadline: Option<Instant>,
    mut each: impl FnMut(&rusqlite::Row) -> rusqlite::Result<bool>,
) -> Result<(), String> {
    read(path, deadline, |db| {
        guard(db)?;
        let mut stmt = single(db, query)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if !each(row)? {
                break;
            }
        }
        Ok(())
    })
}

/// Prepares a query that must be one reading statement and nothing after it.
fn single<'a>(db: &'a Connection, query: &'a str) -> rusqlite::Result<rusqlite::Statement<'a>> {
    let mut all = rusqlite::Batch::new(db, query);
    let first = all.next()?.filter(|s| s.readonly() && s.column_count() > 0).ok_or(rusqlite::Error::InvalidQuery)?;
    match all.next() {
        Ok(None) => Ok(first),
        _ => Err(rusqlite::Error::MultipleStatement),
    }
}

/// They load code. Everything else that SQLite calls a function may run.
const NO_FUNCTIONS: [&str; 2] = ["load_extension", "fts3_tokenizer"];

fn guard(db: &mut Connection) -> rusqlite::Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    db.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Select | AuthAction::Read { .. } | AuthAction::Recursive => Authorization::Allow,
        AuthAction::Function { function_name }
            if !NO_FUNCTIONS.iter().any(|f| function_name.eq_ignore_ascii_case(f)) =>
        {
            Authorization::Allow
        }
        _ => Authorization::Deny,
    }))
}

/// The number of statements. A `;` in a text, a name or a comment ends none.
fn statements(query: &str) -> usize {
    let (mut count, mut inside) = (0, false);
    let mut rest = query;
    while let Some(c) = rest.chars().next() {
        let end = match c {
            _ if rest.starts_with("--") => rest.find('\n').unwrap_or(rest.len()),
            _ if rest.starts_with("/*") => rest[2..].find("*/").map_or(rest.len(), |i| i + 4),
            '\'' | '"' | '`' | '[' => {
                inside = true;
                let close = if c == '[' { ']' } else { c };
                rest[1..].find(close).map_or(rest.len(), |i| i + 2)
            }
            ';' => {
                count += usize::from(inside);
                inside = false;
                1
            }
            _ => {
                inside |= !c.is_whitespace();
                c.len_utf8()
            }
        };
        rest = &rest[end..];
    }
    count + usize::from(inside)
}

/// Compiles a config query against an empty database. This finds a statement
/// that is not a plain `select`; a missing table is not an error here.
pub fn check_query(query: &str) -> Result<(), String> {
    let first = query.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    if !matches!(first.as_str(), "select" | "with") {
        return Err("may only read. Write one select statement".into());
    }
    if statements(query) > 1 {
        return Err("must be one statement".into());
    }
    let has =
        |word: &str| query.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| w.eq_ignore_ascii_case(word));
    if query.to_ascii_lowercase().contains("pragma_") {
        return Err("may only read tables, not a pragma_ function".into());
    }
    // SQLite says so only when it knows the tables.
    if let Some(name) = NO_FUNCTIONS.iter().find(|name| has(name)) {
        return Err(format!("may only read, so it cannot use {name}"));
    }
    if !query.contains('*')
        && let Some(name) = ["id", "role", "text"].into_iter().find(|n| !has(n))
    {
        return Err(format!("has no column named {name}. Write `... as {name}`"));
    }
    let mut db = Connection::open_in_memory().map_err(explain)?;
    guard(&mut db).map_err(explain)?;
    match single(&db, query).map(|_| ()) {
        Ok(()) => Ok(()),
        Err(e) => {
            let text = e.to_string();
            if text.contains("no such") {
                Ok(())
            } else if text.contains("not authorized") {
                Err("may only read. Write one select statement".into())
            } else {
                Err(text)
            }
        }
    }
}

/// Where a database says to which conversation a row belongs.
pub struct Owners<'a> {
    /// Tables with one row for each conversation, and the column with its id.
    pub main: &'a [(&'a str, &'a str)],
    /// Columns with the id of a conversation, in any table.
    pub columns: &'a [&'a str],
    /// A table, its column with the id of a message, and the table of messages.
    pub through: &'a [(&'a str, &'a str, &'a str)],
}

/// Lets the exclusion list hear every text that is stored about a conversation,
/// in any table and column. It does not depend on what an adapter knows. Without
/// a list it does nothing.
pub fn listen(source: &str, path: &Path, owners: &Owners, ctx: &Ctx) {
    if !ctx.listens() {
        return;
    }
    let result = read(path, ctx.deadline, |db| parts(db, owners)).and_then(|parts| {
        let next = AtomicUsize::new(0);
        // Each thread takes the next part, on a connection of its own.
        let work = || {
            let mut mine: Vec<&String> = Vec::new();
            read(path, ctx.deadline, |db| {
                // When a read is repeated, so are the parts that it had done.
                mine.iter().try_for_each(|part| hear(db, part, ctx))?;
                while let Some(part) = parts.get(next.fetch_add(1, Ordering::Relaxed)) {
                    mine.push(part);
                    hear(db, part, ctx)?;
                }
                Ok(())
            })
        };
        std::thread::scope(|scope| {
            let others: Vec<_> = (1..ctx.threads.min(parts.len())).map(|_| scope.spawn(work)).collect();
            let mut result = work();
            for other in others {
                result = result.and(other.join().unwrap_or_else(|_| Err("cannot be read".into())));
            }
            result
        })
    });
    if let Err(why) = result {
        ctx.warn(source, format!("the database {why}"), Some(path));
    }
}

/// Queries that together give every row with an owner once. The first column is
/// the id of the conversation.
fn parts(db: &Connection, owners: &Owners) -> rusqlite::Result<Vec<String>> {
    /// Rows in one part of a large table.
    const ROWS: i64 = 4096;
    let name = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
    let mut stmt = db.prepare("select name from sqlite_master where type = 'table' and name not like 'sqlite!_%' escape '!' and sql not like 'create virtual%'")?;
    let tables: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for table in &tables {
        let main = owners.main.iter().find(|(t, _)| t == table).map(|(_, column)| *column);
        let mut own = None;
        for column in main.into_iter().chain(owners.columns.iter().copied()) {
            if own.is_none() && has_columns(db, &[(table, &[column])])? {
                own = Some(column);
            }
        }
        let through = owners.through.iter().find(|(t, ..)| t == table);
        let query = match (own, through) {
            (Some(column), _) => format!("select t.{}, t.* from {} t", name(column), name(table)),
            (None, Some((_, message, messages))) if tables.iter().any(|t| t == messages) => format!(
                "select m.session_id, t.* from {} t join {} m on m.id = t.{}",
                name(table),
                name(messages),
                name(message)
            ),
            _ => continue,
        };
        // Some tables have no row numbers, or a column with that name.
        let range = match has_columns(db, &[(table, &["_rowid_"])])? {
            true => None,
            false => db
                .query_row(&format!("select min(_rowid_), max(_rowid_) from {}", name(table)), [], |r| {
                    Ok(r.get::<_, i64>(0)?.checked_add(ROWS).zip(Some(r.get::<_, i64>(1)?)))
                })
                .ok()
                .flatten(),
        };
        let Some((first, last)) = range.filter(|(first, last)| first <= last) else {
            out.push(query);
            continue;
        };
        // Row numbers can have large holes.
        let step = ROWS.max(last.saturating_sub(first) / 512);
        // The ends are open, for rows that a program adds meanwhile.
        out.push(format!("{query} where t._rowid_ < {first}"));
        let mut from = first;
        while let Some(to) = from.checked_add(step).filter(|to| *to <= last) {
            out.push(format!("{query} where t._rowid_ >= {from} and t._rowid_ < {to}"));
            from = to;
        }
        out.push(format!("{query} where t._rowid_ >= {from}"));
    }
    Ok(out)
}

fn hear(db: &Connection, query: &str, ctx: &Ctx) -> rusqlite::Result<()> {
    use rusqlite::types::ValueRef;
    let mut stmt = db.prepare(query)?;
    let columns = stmt.column_count();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if ctx.expired() {
            return Ok(());
        }
        let ValueRef::Text(id) = row.get_ref(0)? else { continue };
        let id = String::from_utf8_lossy(id);
        for i in 1..columns {
            if let ValueRef::Text(text) | ValueRef::Blob(text) = row.get_ref(i)?
                && text != id.as_bytes()
                && !text.contains(&0)
            {
                ctx.hear_about(&id, &String::from_utf8_lossy(text));
            }
        }
    }
    Ok(())
}

/// True when every listed table has every listed column. An adapter checks this
/// first and reports an unknown version instead of a confusing SQL error.
pub fn has_columns(db: &Connection, wanted: &[(&str, &[&str])]) -> rusqlite::Result<bool> {
    for (table, columns) in wanted {
        let mut stmt = db.prepare("select name from pragma_table_info(?1)")?;
        let have: Vec<String> = stmt.query_map([table], |r| r.get(0))?.collect::<Result<_, _>>()?;
        if !columns.iter().all(|c| have.iter().any(|h| h == c)) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(path: &Path) -> Result<i64, String> {
        read(path, None, |db| db.query_row("select count(*) from t", [], |r| r.get(0)))
    }

    fn listing(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut all: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .map(|p| (p.display().to_string(), std::fs::read(&p).unwrap()))
            .collect();
        all.sort();
        all
    }

    #[test]
    fn the_parts_of_a_table_have_every_row_once() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "create table a(thread, x); create table b(thread text primary key, x) without rowid;
             create table c(thread, _rowid_); create table d(thread, x); create table e(other); create table f(thread, x);",
        )
        .unwrap();
        for i in [i64::MIN, -5, 0, 1, 4096, 4097, 4098, 9000, 1 << 40, i64::MAX] {
            for query in [
                "insert into a(rowid, thread) values(?1, ?1)",
                "insert into b values(?1, 0)",
                "insert into c values(?1, null)",
            ] {
                db.execute(query, [i]).unwrap();
            }
        }
        db.execute_batch(
            "with recursive n(i) as (select 1 union all select i + 1 from n where i < 20000) insert into d select i, 0 from n",
        )
        .unwrap();
        let owners = Owners { main: &[], columns: &["thread"], through: &[] };
        let mut got: Vec<String> = Vec::new();
        let parts = parts(&db, &owners).unwrap();
        for query in &parts {
            let table = query.split(" from ").nth(1).unwrap().split(' ').next().unwrap();
            let mut stmt = db.prepare(query).unwrap();
            let rows = stmt.query_map([], |r| Ok(format!("{table} {:?}", r.get_ref(0)?.as_i64().ok()))).unwrap();
            got.extend(rows.map(Result::unwrap).map(|r| r.replace("None", "Some")));
        }
        let count = |table: &str| got.iter().filter(|r| r.starts_with(table)).count();
        assert_eq!((count("\"a\""), count("\"b\""), count("\"c\""), count("\"d\"")), (10, 10, 10, 20000));
        got.sort();
        got.dedup();
        assert_eq!(got.iter().filter(|r| r.starts_with("\"d\"")).count(), 20000);
        assert!((8..1100).contains(&parts.len()), "{}", parts.len());
    }

    #[test]
    fn reading_a_closed_wal_database_leaves_no_trace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a b?#%.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("pragma journal_mode=wal; create table t(x); insert into t values(1)").unwrap();
        drop(db);
        let before = listing(dir.path());
        assert_eq!(before.len(), 1);
        assert_eq!(count(&path), Ok(1));
        assert_eq!(listing(dir.path()), before);
    }

    #[test]
    fn sees_what_a_live_writer_has_committed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("pragma journal_mode=wal; create table t(x); insert into t values(1)").unwrap();
        db.execute_batch("begin immediate; insert into t values(2)").unwrap();
        assert_eq!(count(&path), Ok(1));
        db.execute_batch("commit").unwrap();
        assert_eq!(count(&path), Ok(2));
    }

    #[test]
    fn explains_what_is_wrong() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        assert!(count(&path).is_err());
        std::fs::write(&path, "short").unwrap();
        assert_eq!(count(&path), Err("not a SQLite database".into()));
        std::fs::write(&path, "long enough but still not a database at all").unwrap();
        assert_eq!(count(&path), Err("is not a SQLite database".into()));
    }

    #[test]
    fn a_config_query_can_only_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        let other = dir.path().join("b.sqlite");
        Connection::open(&path).unwrap().execute_batch("create table t(x); insert into t values(1)").unwrap();
        let before = listing(dir.path());
        let run = |q: &str| {
            let mut n = 0;
            read_guarded(&path, q, None, |_| {
                n += 1;
                Ok(true)
            })
            .map(|()| n)
        };
        assert_eq!(run("with r as (select x from t) select upper(x) from r"), Ok(1));
        for bad in [
            format!("attach '{}' as b", other.display()),
            "insert into t values(2)".into(),
            "delete from t returning x".into(),
            "create temp table u(x)".into(),
            "pragma journal_mode=wal".into(),
            "vacuum".into(),
            "select load_extension('x')".into(),
            "select fts3_tokenizer('simple')".into(),
            "select 1; drop table t".into(),
            "begin".into(),
            "".into(),
        ] {
            assert!(run(&bad).is_err(), "{bad}");
            assert!(check_query(&bad).is_err(), "{bad}");
        }
        for call in ["load_extension('x')", "FTS3_Tokenizer('simple')", "\"load_extension\" /* */ ('x')"] {
            let query = format!("select id, role, {call} as text from missing");
            assert!(check_query(&query).unwrap_err().contains("may only read"), "{query}");
        }
        assert_eq!(check_query("select id, role, 'a;b' as text /* ; */ from missing; -- the end;\n"), Ok(()));
        assert_eq!(check_query("select * from missing"), Ok(()));
        for (bad, why) in [
            ("select id, role, text from missing; select 1", "one statement"),
            ("select id, role, body from missing", "no column named text"),
            ("select name as id, 1 as role, 2 as text from pragma_table_list", "pragma_"),
        ] {
            assert!(check_query(bad).unwrap_err().contains(why), "{bad}");
        }
        assert_eq!(listing(dir.path()), before);
    }

    #[test]
    fn the_time_limit_ends_an_endless_query() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        Connection::open(&path).unwrap().execute_batch("create table t(x)").unwrap();
        let endless = "with recursive r(n) as (select 1 union all select n + 1 from r) select max(n) from r";
        let soon = Instant::now() + Duration::from_millis(50);
        let error = read_guarded(&path, endless, Some(soon), |_| Ok(true)).unwrap_err();
        assert!(error.contains("time limit"), "{error}");
    }

    #[test]
    fn an_exclusive_lock_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("create table t(x); begin exclusive").unwrap();
        assert_eq!(count(&path), Err("is locked by another program".into()));
    }
}
