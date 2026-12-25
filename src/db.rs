//! Opens somebody else's SQLite database without changing it.

use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::{Connection, OpenFlags};
use std::io::Read;
use std::path::{Path, PathBuf};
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

fn guard(db: &mut Connection) -> rusqlite::Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    db.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Select | AuthAction::Read { .. } | AuthAction::Recursive => Authorization::Allow,
        AuthAction::Function { function_name } if !function_name.eq_ignore_ascii_case("load_extension") => {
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
            "select 1; drop table t".into(),
            "begin".into(),
            "".into(),
        ] {
            assert!(run(&bad).is_err(), "{bad}");
            assert!(check_query(&bad).is_err(), "{bad}");
        }
        assert_eq!(check_query("select id, role, 'a;b' as text /* ; */ from missing; -- the end;\n"), Ok(()));
        assert_eq!(check_query("select * from missing"), Ok(()));
        for (bad, why) in [
            ("select id, role, text from missing; select 1", "one statement"),
            ("select id, role, body from missing", "no column named text"),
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
