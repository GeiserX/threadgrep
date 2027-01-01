//! Opens somebody else's SQLite database without changing it.

use crate::context::Ctx;
use crate::exclude::{Spot, is_folder};
use crate::handles::{self, Counted, uses_wal};
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::{Deref, DerefMut};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

/// Bounded queue limits between the single SQLite reader thread and the
/// parallel exclusion/JSON worker threads during full-table scans.
const SCAN_QUEUE_ROWS: usize = 64;
const SCAN_QUEUE_BYTES: usize = 32 << 20;

/// Maximum number of ids bound in a single `IN (?1, ..., ?N)` indexed lookup.
const INDEX_CHUNK: usize = 256;
/// Maximum distinct values of the leading column in a 2-column index before falling back to scan.
const MAX_SKIP_SCAN_KEYS: usize = 64;

/// The file that a link leads to. SQLite puts the log beside it, and not beside the link.
fn behind(path: &Path) -> PathBuf {
    let real = if path.is_symlink() { path.canonicalize().ok() } else { None };
    real.unwrap_or_else(|| path.to_owned())
}

/// For the tests, which start the real program: with this variable, a debug build writes to its
/// error output which database could not be read, and the code of the error. An answer can be
/// without a conversation for that reason and say nothing. A release build has none of this.
#[cfg(debug_assertions)]
mod reasons {
    use std::cell::RefCell;
    use std::path::Path;

    const VARIABLE: &str = "THREADGREP_TEST_REASONS";

    thread_local! {
        static LAST: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// The last error of this thread. Its message can have a part of a query, so only codes.
    pub fn note(code: String) {
        LAST.set(Some(code));
    }

    /// Also before each database: the code of an earlier one says nothing about it.
    pub fn take() -> Option<String> {
        LAST.take()
    }

    /// `why` is the text for a warning. What comes after its colon can be from the database.
    pub fn tell(path: &Path, why: &str) {
        let code = take().unwrap_or_else(|| "no error code".to_owned());
        if std::env::var_os(VARIABLE).is_some() {
            let why = why.split(':').next().unwrap_or_default();
            eprintln!("not read: {}: {why} ({code})", path.display());
        }
    }
}

/// Runs `work` on the file that `name` leads to, and again when a link leads to another one
/// by then. The program that changes a link can remove the old file, or first only its log.
fn follow<T>(
    name: &Path,
    deadline: Option<Instant>,
    work: impl FnMut(&Path) -> Result<T, String>,
) -> Result<T, String> {
    #[cfg(debug_assertions)]
    reasons::take();
    let out = follow_link(name, deadline, work);
    #[cfg(debug_assertions)]
    if let Err(why) = &out {
        reasons::tell(name, why);
    }
    out
}

fn follow_link<T>(
    name: &Path,
    deadline: Option<Instant>,
    mut work: impl FnMut(&Path) -> Result<T, String>,
) -> Result<T, String> {
    const MAX_MOVES: usize = 100;
    for _ in 0..MAX_MOVES {
        let path = behind(name);
        #[cfg(test)]
        tests::the_link_changes();
        let result = work(&path);
        if behind(name) == path {
            UNREAD.set(UNREAD.get() || result.is_err());
            return result;
        }
        // This try does not count, and neither does its error.
        #[cfg(debug_assertions)]
        reasons::take();
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err("was not read to the end: the time limit passed".to_owned());
        }
    }
    UNREAD.set(true);
    Err("changed while it was being checked".to_owned())
}

thread_local! {
    /// A database could not be read on this thread.
    static UNREAD: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread could not read a database since the last call.
pub fn take_unread() -> bool {
    UNREAD.replace(false)
}

pub const IS_LOCKED: &str = "is locked by another program";

/// Reads a little of a database in the same way as a check, and closes it.
pub fn read_a_little(path: &Path, deadline: Option<Instant>) -> Result<(), String> {
    in_one_transaction(path, deadline, |_, _, _| Ok(()))
}

/// The file that this path leads to now.
pub fn file_key(path: &Path) -> Option<InodeKey> {
    path.metadata().ok().map(|m| (m.dev(), m.ino()))
}

/// True when there is no entry with this name, not even a link that leads nowhere, and no
/// folder above it is such a link.
pub fn is_absent(path: &Path) -> bool {
    let entry = path.ancestors().find_map(|above| match above.symlink_metadata() {
        Ok(_) => Some(above != path && above.exists()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(false),
    });
    entry.unwrap_or(false)
}

fn side_file(path: &Path, suffix: &str) -> PathBuf {
    let mut name = behind(path).into_os_string();
    name.push(suffix);
    name.into()
}

pub type InodeKey = (u64, u64);

/// A connection that is counted. The order of the fields closes it before the count goes down.
pub(crate) struct GuardedConn {
    conn: Connection,
    _counted: Counted,
}

impl Deref for GuardedConn {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.conn
    }
}

impl DerefMut for GuardedConn {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

/// A path is only bytes, and need not be UTF-8.
fn uri(path: &Path, options: &str) -> String {
    let mut out = String::from("file:");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/._-~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out.push('?');
    out.push_str(options);
    out
}

thread_local! {
    /// When the request of this thread must end, and since when it waits for a lock.
    static WAIT: Cell<(Option<Instant>, Option<Instant>)> = const { Cell::new((None, None)) };
}

/// How long a reading waits for a lock, and a request with a gate for all locks together.
const PATIENCE: Duration = Duration::from_secs(5);

thread_local! {
    /// What the request of this thread shares, if it has a gate. A thread that has just ended does
    /// not keep it.
    static REQUEST: RefCell<Weak<RequestCache>> = const { RefCell::new(Weak::new()) };
}

/// From now on, this thread waits for locks as a part of this request.
pub fn wait_with(ctx: &Ctx) {
    REQUEST.set(ctx.db_cache.as_ref().map(Arc::downgrade).unwrap_or_default());
}

/// SQLite asks this while another program has locked the database: true to try again. Like
/// `busy_timeout` with 5 seconds, but it never waits past the time limit of the request. When a
/// request with a gate has waited that long, each later reading asks once. So what it finds out
/// about a lock is from the same time, whatever it had to check.
fn wait_for_lock(tries: i32) -> bool {
    let now = Instant::now();
    let (deadline, since) = WAIT.get();
    let since = since.filter(|_| tries > 0).unwrap_or(now);
    WAIT.set((deadline, Some(since)));
    let request = REQUEST.with_borrow(Weak::upgrade);
    let waited = request.as_ref().map_or(now - since, |all| all.waited(None));
    let left = PATIENCE.saturating_sub(waited);
    let left = deadline.map_or(left, |d| left.min(d.saturating_duration_since(now)));
    std::thread::sleep(left.min(Duration::from_millis(1 + tries.clamp(0, 49) as u64)));
    request.inspect(|all| _ = all.waited(Some(now)));
    !left.is_zero()
}

/// The caller sets `WAIT` before.
pub(crate) fn open(path: &Path, immutable: bool) -> Result<GuardedConn, String> {
    // SQLite would wait for a writer of a pipe, and no time limit ends that.
    let is_odd = |end: &&str| side_file(path, end).metadata().is_ok_and(|meta| !meta.is_file());
    if let Some(end) = ["-wal", "-shm", "-journal"].into_iter().filter(|_| !immutable).find(is_odd) {
        return Err(format!("cannot be read: the file beside it that ends with {end} is not a regular file"));
    }
    let uri = uri(path, if immutable { "mode=ro&immutable=1" } else { "mode=ro" });
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let (conn, _counted) = handles::connect(&uri, flags).map_err(explain)?;
    let mut conn = GuardedConn { conn, _counted };
    conn.busy_handler(Some(wait_for_lock)).map_err(explain)?;
    conn.pragma_update(None, "query_only", true).map_err(explain)?;
    // Sorting must not write to a folder that a variable names.
    conn.pragma_update(None, "temp_store", "memory").map_err(explain)?;
    conn.set_prepared_statement_cache_capacity(200);
    Ok(conn)
}

thread_local! {
    /// The last connection of this thread, keyed by path and inode so a database
    /// replaced by rename never reuses a connection on the unlinked inode.
    static LAST: RefCell<Option<(PathBuf, InodeKey, GuardedConn)>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn clear_last_conn() {
    LAST.take();
}

/// Runs `read` on a read-only connection. It may be used again, so `read` leaves
/// no setting behind.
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
    follow(path, deadline, |path| read_file(path, deadline, &mut read))
}

fn read_file<T>(
    path: &Path,
    deadline: Option<Instant>,
    mut read: impl FnMut(&mut Connection) -> rusqlite::Result<T>,
) -> Result<T, String> {
    #[cfg(test)]
    tests::a_reading_fails(path)?;
    let wal = uses_wal(path).inspect_err(note_io).map_err(|e| match e.kind() {
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData => "is not a SQLite database".to_owned(),
        _ => format!("cannot be read: {}", e.kind()),
    })?;
    let log = side_file(path, "-wal");
    WAIT.set((deadline, None));
    let mut run = |immutable: bool| -> Result<T, String> {
        let key = path.metadata().ok().map(|m| (m.dev(), m.ino()));
        // One that takes the file for unchanging must not outlive this call.
        let kept = LAST.take().filter(|(of, k, _)| !immutable && of == path && Some(*k) == key);
        let mut db = kept.map_or_else(|| open(path, immutable), |(_, _, db)| Ok(db))?;
        let late = deadline.map(|deadline| move || Instant::now() >= deadline);
        db.progress_handler(10_000, late).map_err(explain)?;
        let out = read(&mut db).map_err(explain)?;
        if !immutable
            && let Some(k) = key
            && path.metadata().ok().map(|m| (m.dev(), m.ino())) == Some(k)
        {
            LAST.set(Some((path.to_owned(), k, db)));
        }
        Ok(out)
    };
    if wal && !log.exists() {
        let before = stamps(path);
        let result = run(true);
        if stamps(path) == before {
            return result;
        }
    }
    run(false)
}

/// Runs one query for each of `items` and gives the results in their order. The
/// rows of a conversation lie all over a large database, and one connection waits
/// for the disk at each of them. So several connections read at the same time.
pub fn read_each<I: Sync, T: Send>(
    path: &Path,
    ctx: &Ctx,
    query: &str,
    items: &[I],
    each: impl Fn(&mut rusqlite::Statement, &I) -> rusqlite::Result<T> + Sync,
) -> Result<Vec<T>, String> {
    let next = AtomicUsize::new(0);
    let work = || {
        wait_with(ctx);
        let mut own: Vec<usize> = Vec::new();
        let res = read(path, ctx.deadline, |db| {
            let mut stmt = db.prepare_cached(query)?;
            let mut out = Vec::new();
            // `read` can start again, and then it needs the same items.
            while let Some(i) = own.get(out.len()).copied().or_else(|| {
                own.push(next.fetch_add(1, Ordering::Relaxed));
                own.last().copied()
            }) && let Some(item) = items.get(i)
            {
                out.push((i, each(&mut stmt, item)?));
            }
            Ok(out)
        });
        ctx.pass_on_fd_flags();
        res
    };
    if items.len() < 2 {
        return Ok(work()?.into_iter().map(|(_, found)| found).collect());
    }
    let parts: Vec<_> = std::thread::scope(|scope| {
        let all: Vec<_> = (0..ctx.threads.clamp(1, items.len())).map(|_| scope.spawn(work)).collect();
        all.into_iter().map(|t| t.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    });
    let mut out = Vec::with_capacity(items.len());
    for part in parts {
        out.extend(part?);
    }
    out.sort_unstable_by_key(|(i, _)| *i);
    Ok(out.into_iter().map(|(_, found)| found).collect())
}

/// For `reasons` alone.
fn note_io(_e: &std::io::Error) {
    #[cfg(debug_assertions)]
    reasons::note(format!("{:?}, system code {:?}", _e.kind(), _e.raw_os_error()));
}

fn explain(e: rusqlite::Error) -> String {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseCorrupt, DatabaseLocked, NotADatabase, OperationInterrupted};
    #[cfg(debug_assertions)]
    reasons::note(e.sqlite_error().map_or_else(
        || "an error without a code".to_owned(),
        |e| format!("SQLite code {}, {}", e.extended_code, rusqlite::ffi::code_to_str(e.extended_code.into())),
    ));
    if handles::is_fd_exhausted_sqlite(&e) {
        handles::mark_fd_exhausted_thread();
    } else if handles::is_sqlite_cantopen(&e) {
        handles::mark_cantopen_thread();
    }
    match e.sqlite_error_code() {
        Some(DatabaseBusy | DatabaseLocked) => IS_LOCKED.into(),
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

/// Runs a query that the user wrote in the config inside one pinned transaction.
/// SQLite itself refuses everything except reading: no writes, no `attach`,
/// no `pragma`, no loading of extensions. `read_rows` may run again if the file
/// is replaced or a writer opens a closed WAL database mid-read, so it returns
/// the full result of one attempt and discards any earlier one.
pub fn read_guarded<T>(
    path: &Path,
    query: &str,
    deadline: Option<Instant>,
    mut read_rows: impl FnMut(rusqlite::Rows<'_>) -> rusqlite::Result<T>,
) -> Result<T, String> {
    use rusqlite::hooks::{AuthContext, Authorization};
    in_one_transaction(path, deadline, |db, _, _| {
        guard(db)?;
        let out = (|| {
            let mut stmt = single(db, query)?;
            let rows = stmt.query([])?;
            read_rows(rows)
        })();
        let _ = db.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        out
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
    /// Tables with one row for each message or a part of one, and the column with
    /// the key that the adapter gives to that message.
    pub messages: &'a [(&'a str, &'a str)],
    /// A table, its column with the id of a message, and the table of messages.
    pub through: &'a [(&'a str, &'a str, &'a str)],
}

fn same_inode(path: &Path, stamp: Option<FileStamp>) -> bool {
    matches!((stamp, file_stamp(path)), (Some((d0, i0, ..)), Some((d1, i1, ..))) if d0 == d1 && i0 == i1)
}

/// Runs `work` on one read-only connection pinned to one SQLite snapshot
/// (`BEGIN DEFERRED` + read mark, or `immutable=1` for a closed WAL database).
/// Retries if the file inode is replaced or if an `immutable` attempt sees the
/// stamps change (including when `open` or `work` fails because the file changed).
fn in_one_transaction<T>(
    path: &Path,
    deadline: Option<Instant>,
    mut work: impl FnMut(&mut Connection, (Option<FileStamp>, Option<FileStamp>), bool) -> rusqlite::Result<T>,
) -> Result<T, String> {
    follow(path, deadline, |path| file_in_one_transaction(path, deadline, &mut work))
}

fn file_in_one_transaction<T>(
    path: &Path,
    deadline: Option<Instant>,
    mut work: impl FnMut(&mut Connection, (Option<FileStamp>, Option<FileStamp>), bool) -> rusqlite::Result<T>,
) -> Result<T, String> {
    const MAX_ATTEMPTS: usize = 4;
    WAIT.set((deadline, None));
    for attempt in 0..MAX_ATTEMPTS {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err("was not read to the end: the time limit passed".to_owned());
        }
        let before = stamps(path);
        #[cfg(test)]
        tests::another_program_writes();
        let wal = uses_wal(path).inspect_err(note_io).map_err(|e| match e.kind() {
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData => {
                "is not a SQLite database".to_owned()
            }
            _ => format!("cannot be read: {}", e.kind()),
        })?;
        let immutable = attempt == 0 && wal && before.1.is_none();
        let mut db = match open(path, immutable) {
            Ok(db) => db,
            Err(why) => {
                if immutable && stamps(path) != before && deadline.is_none_or(|d| Instant::now() < d) {
                    continue;
                }
                return Err(why);
            }
        };
        let late = deadline.map(|d| move || Instant::now() >= d);
        db.progress_handler(10_000, late).map_err(explain)?;
        if !immutable {
            db.execute_batch("BEGIN DEFERRED;").map_err(explain)?;
        }
        // Also in immutable mode: if the file was truncated to empty between
        // `uses_wal` and `open`, SQLite treats it as a new empty database with
        // no rows in `sqlite_master`. Treat that as a changed file and retry.
        let has_schema: Option<i64> =
            match db.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |r| r.get(0)).optional() {
                Ok(row) => row,
                Err(why) => {
                    if !immutable {
                        let _ = db.execute_batch("ROLLBACK;");
                    }
                    if immutable && stamps(path) != before && deadline.is_none_or(|d| Instant::now() < d) {
                        continue;
                    }
                    return Err(explain(why));
                }
            };
        if has_schema.is_none() {
            if !immutable {
                let _ = db.execute_batch("ROLLBACK;");
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err("was not read to the end: the time limit passed".to_owned());
            }
            continue;
        }
        let out = work(&mut db, before, immutable);
        if !immutable {
            let _ = db.execute_batch("ROLLBACK;");
        }
        match out {
            Ok(val) => {
                let changed = if immutable { stamps(path) != before } else { !same_inode(path, before.0) };
                if !changed {
                    return Ok(val);
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return Err("was not read to the end: the time limit passed".to_owned());
                }
            }
            Err(why) => {
                if immutable && stamps(path) != before && deadline.is_none_or(|d| Instant::now() < d) {
                    continue;
                }
                return Err(explain(why));
            }
        }
    }
    Err("changed while it was being checked".to_owned())
}

/// Checks every conversation in `ids` and runs `read(db, &part)` inside ONE
/// single SQLite transaction on ONE connection, so every member's exclusion
/// check and every read conversation/link comes from the exact same snapshot.
pub fn listen_and_read_many<T>(
    source: &str,
    path: &Path,
    owners: &Owners,
    ids: &[&str],
    ctx: &Ctx,
    mut read: impl FnMut(&mut Connection, &Ctx) -> rusqlite::Result<T>,
) -> Result<T, String> {
    let check = !ids.is_empty() && ctx.checks() && !ctx.is_told && !ctx.is_cancelled();
    let id_set: HashSet<String> =
        if check && ids.len() > 1 { ids.iter().map(|s| (*s).to_owned()).collect() } else { HashSet::new() };
    let mut heard = ctx.one();
    let res = in_one_transaction(path, ctx.deadline, |db, before_stamp, _| {
        let part = ctx.attempt();
        let check_res: rusqlite::Result<()> = if !check {
            Ok(())
        } else if ids.len() == 1 {
            let id = ids[0];
            rows_about(db, owners, id)
                .and_then(|all| all.iter().try_for_each(|about| hear(db, about, id, source, &part)))
        } else {
            let keep_going = |p: &Ctx| usize::from(p.surely_hidden().is_empty());
            match listen_many_on(db, before_stamp, source, path, owners, &id_set, ctx, &part, &keep_going)? {
                Some(_) => Ok(()),
                None => ids.iter().try_for_each(|id| {
                    rows_about(db, owners, id)
                        .and_then(|all| all.iter().try_for_each(|about| hear(db, about, id, source, &part)))
                }),
            }
        };
        let out = check_res.and_then(|()| read(db, &part));
        heard = part;
        out
    });
    ctx.accept(&heard);
    res
}

/// Lets the exclusion list hear every text that is stored about one conversation,
/// in any table and column, and runs `read` inside the same single SQLite
/// transaction on one connection. Every text read by `read` comes from the exact
/// snapshot that passed the exclusion check.
pub fn listen_and_read<T>(
    source: &str,
    path: &Path,
    owners: &Owners,
    id: Option<&str>,
    ctx: &Ctx,
    read: impl FnMut(&mut Connection, &Ctx) -> rusqlite::Result<T>,
) -> Result<T, String> {
    match id {
        Some(id) => listen_and_read_many(source, path, owners, &[id], ctx, read),
        None => listen_and_read_many(source, path, owners, &[], ctx, read),
    }
}

/// Lets the exclusion list hear every text that is stored about one conversation,
/// in any table and column. It does not depend on what an adapter knows. Without
/// a list, or without an id, it does nothing.
pub fn listen(source: &str, path: &Path, owners: &Owners, id: Option<&str>, ctx: &Ctx) {
    let Some(id) = id.filter(|_| ctx.checks() && !ctx.is_told && !ctx.is_cancelled()) else { return };
    if let Err(why) = listen_and_read(source, path, owners, Some(id), ctx, |_, _| Ok(())) {
        ctx.warn(source, format!("the database {why}"), Some(path));
    }
}

/// Two separate scalar subqueries let SQLite seek the leftmost and rightmost
/// B-tree leaves in O(log N) instead of doing a full table scan as
/// `select min(_rowid_), max(_rowid_) from t` does. `number` is from `row_number`.
fn row_numbers_query(table: &str, number: &str) -> String {
    let quoted = name(table);
    format!("select (select min({number}) from {quoted}), (select max({number}) from {quoted})")
}

/// The name that gives SQLite's own number of a row in this table. A column of the
/// table can have the same name, in any case, and then the name gives that column.
/// None when all names are taken, and for a view or a table without such numbers.
pub fn row_number(db: &Connection, table: &str) -> rusqlite::Result<Option<&'static str>> {
    let has_numbers: bool = db
        .prepare_cached(
            "select exists(select 1 from pragma_table_list(?1) where schema = 'main' and type = 'table' and wr = 0)",
        )?
        .query_row([table], |r| r.get(0))?;
    let columns = columns_of(db, table)?;
    let is_free = |name: &&str| !columns.iter().any(|c| c.eq_ignore_ascii_case(name));
    Ok(["_rowid_", "rowid", "oid"].into_iter().find(is_free).filter(|_| has_numbers))
}

/// All columns, also generated ones, which `pragma_table_info` leaves out.
fn columns_of(db: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    db.prepare_cached("select name from pragma_table_xinfo(?1)")?.query_map([table], |r| r.get(0))?.collect()
}

/// The name of SQLite's own row number, and the first and the last number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowNumbers {
    pub name: &'static str,
    pub first: Option<i64>,
    pub last: Option<i64>,
}

type ScannedTable = (Option<FileStamp>, Option<FileStamp>, Arc<HashSet<String>>, Arc<Ctx>);
/// A table, and the columns with an id that one scan compares.
type ScanKey = (PathBuf, String, Vec<String>);
type CachedMessages = HashMap<String, Vec<Option<crate::model::Message>>>;

/// Maximum number of full rescans of one unindexed table in a single request
/// when a busy database keeps changing its stamp; beyond this, fall back to per-id queries.
const MAX_RESCANS_PER_TABLE: usize = 2;

/// Per-request cache so unindexed tables are scanned at most once per request
/// for all known candidate ids, without ever treating an unscanned id as clean.
/// Each cached scan is tied to the database and `-wal` file stamps. Also lets
/// T3 Code share a single message-table scan between `links` and `read` when
/// the message table fits within the memory budget.
#[derive(Default)]
pub struct RequestCache {
    wanted: Mutex<HashMap<String, Arc<HashSet<String>>>>,
    scanned: Mutex<HashMap<ScanKey, ScannedTable>>,
    rescan_counts: Mutex<HashMap<ScanKey, usize>>,
    read_ahead_done: Mutex<HashSet<PathBuf>>,
    t3_messages: Mutex<HashMap<BoundsKey, CachedMessages>>,
    /// How long this request has waited for locks, and until when that is counted.
    waited: Mutex<(Duration, Option<Instant>)>,
}

impl RequestCache {
    /// Counts the time since then. What several threads wait at the same time counts once.
    fn waited(&self, since: Option<Instant>) -> Duration {
        let mut waited = self.waited.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(since) = since {
            let now = Instant::now();
            let from = waited.1.replace(now).map_or(since, |until| until.max(since));
            waited.0 += now.saturating_duration_since(from);
        }
        waited.0
    }

    /// Registers all candidate ids known up front for `source` in this request.
    pub fn register_wanted(&self, source: String, ids: HashSet<String>) {
        self.wanted.lock().unwrap_or_else(|e| e.into_inner()).insert(source, Arc::new(ids));
    }

    /// Stores a completed T3 message-table read for reuse by `T3Code::read` in the
    /// same request, keyed by the database and WAL file stamps captured before reading.
    /// Does nothing if the stamps changed during the read.
    pub fn put_t3_messages(
        &self,
        path: &Path,
        before: (Option<FileStamp>, Option<FileStamp>),
        messages: CachedMessages,
    ) {
        let after = stamps(path);
        if before != after {
            return;
        }
        let key = (path.to_path_buf(), after.0, after.1);
        self.t3_messages.lock().unwrap_or_else(|e| e.into_inner()).insert(key, messages);
    }

    /// Consumes cached T3 messages if the database and WAL stamps still match.
    pub fn take_t3_messages(&self, path: &Path) -> Option<CachedMessages> {
        let (db, log) = stamps(path);
        let key = (path.to_path_buf(), db, log);
        self.t3_messages.lock().unwrap_or_else(|e| e.into_inner()).remove(&key)
    }

    fn scan_ids(&self, source: &str, ids: &HashSet<String>) -> Arc<HashSet<String>> {
        let wanted = self.wanted.lock().unwrap_or_else(|e| e.into_inner()).get(source).cloned();
        match wanted {
            Some(w) if ids.iter().all(|id| w.contains(id)) => w,
            Some(w) => {
                let mut combined = (*w).clone();
                combined.extend(ids.iter().cloned());
                Arc::new(combined)
            }
            None => Arc::new(ids.clone()),
        }
    }

    fn get_scanned(&self, key: &ScanKey, ids: &HashSet<String>) -> Option<Arc<Ctx>> {
        let path = &key.0;
        let (db_stamp, wal_stamp) = stamps(path);
        let map = self.scanned.lock().unwrap_or_else(|e| e.into_inner());
        let (s_db, s_wal, scanned_ids, heard) = map.get(key)?;
        if *s_db == db_stamp && *s_wal == wal_stamp && ids.iter().all(|id| scanned_ids.contains(id)) {
            Some(heard.clone())
        } else {
            None
        }
    }

    fn put_scanned(
        &self,
        key: ScanKey,
        before: (Option<FileStamp>, Option<FileStamp>),
        scanned_ids: Arc<HashSet<String>>,
        heard: Arc<Ctx>,
    ) {
        let after = stamps(&key.0);
        if before != after {
            return;
        }
        let mut scanned = self.scanned.lock().unwrap_or_else(|e| e.into_inner());
        scanned.insert(key, (after.0, after.1, scanned_ids, heard));
    }

    /// Increments the scan count for these columns of a table and returns `true` if they
    /// have exceeded `MAX_RESCANS_PER_TABLE` and should fall back to per-id queries.
    fn record_scan_and_exceeded(&self, key: &ScanKey) -> bool {
        let mut counts = self.rescan_counts.lock().unwrap_or_else(|e| e.into_inner());
        let n = counts.entry(key.clone()).or_insert(0);
        *n += 1;
        *n > MAX_RESCANS_PER_TABLE
    }

    fn mark_read_ahead(&self, path: &Path) -> bool {
        self.read_ahead_done.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_path_buf())
    }
}

/// SQLite's 5 column affinity rules: only TEXT affinity keeps a bound text
/// parameter as text without numeric coercion and stores inserted numbers as
/// text. INTEGER, REAL, NUMERIC, BLOB, and undeclared ("") columns fall back
/// to SQLite's own `=` via per-id queries (`TablePlan::PerId`).
fn is_text_affinity(decl_type: &str) -> bool {
    let u = decl_type.to_ascii_uppercase();
    !u.contains("INT") && (u.contains("CHAR") || u.contains("CLOB") || u.contains("TEXT"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TablePlan {
    /// Leading-column non-partial BINARY index on a TEXT-affinity column with only text/null ids.
    Indexed,
    /// Two-column non-partial BINARY index `(first, column)` on a TEXT-affinity column
    /// with few distinct `first` values and only text/null ids.
    IndexedTwoCol { first: String, can_be_null: bool },
    /// TEXT-affinity column without a safe index: full-scan in pieces of row numbers + open-ended tail,
    /// or in one piece without them
    /// (falls back to `PerId` if any non-text id is seen while scanning).
    Scan(Option<RowNumbers>),
    /// Non-TEXT affinity or table holding a non-text id: use SQLite's original per-id `=` query.
    PerId,
}

pub type FileStamp = (u64, u64, u64, i128, i128);
type BoundsKey = (PathBuf, Option<FileStamp>, Option<FileStamp>);
type TablePlans = Vec<(String, String, TablePlan)>;
/// Beside each plan is the `schema_version` of the tables that it was made for.
type BoundsCache = HashMap<BoundsKey, (i64, Option<TablePlans>)>;

static BOUNDS_CACHE: LazyLock<Mutex<BoundsCache>> = LazyLock::new(Mutex::default);

/// SQLite changes this number with each change of a table. Inside a transaction it is
/// that of the snapshot.
fn schema_version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("pragma schema_version", [], |r| r.get(0))
}

pub fn stamps(path: &Path) -> (Option<FileStamp>, Option<FileStamp>) {
    // Both of the same database, also when a link leads elsewhere in between.
    let path = &*behind(path);
    (file_stamp(path), file_stamp(&side_file(path, "-wal")))
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let m = path.metadata().ok()?;
    let time = |s: i64, ns: i64| i128::from(s) * 1_000_000_000 + i128::from(ns);
    Some((m.dev(), m.ino(), m.len(), time(m.mtime(), m.mtime_nsec()), time(m.ctime(), m.ctime_nsec())))
}

/// Seeks the first and the last row number of `table` in O(log N) via two scalar
/// subqueries. None when the table must be read in one piece.
pub fn row_numbers(db: &Connection, table: &str) -> Option<RowNumbers> {
    let name = row_number(db, table).ok()??;
    db.query_row(&row_numbers_query(table, name), [], |r| Ok(RowNumbers { name, first: r.get(0)?, last: r.get(1)? }))
        .ok()
}

/// Checks in O(log N) via two index seeks whether a BINARY-indexed column holds
/// any non-text, non-null value. In SQLite BINARY sort order, INTEGER/REAL sort
/// before TEXT and BLOB sorts after TEXT, so checking the min and max non-null
/// values is exact.
fn indexed_col_is_all_text(db: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let (q_table, q_col) = (name(table), name(column));
    let sql = format!(
        "select \
         (select typeof({q_col}) from {q_table} where {q_col} is not null order by {q_col} collate binary asc limit 1), \
         (select typeof({q_col}) from {q_table} where {q_col} is not null order by {q_col} collate binary desc limit 1)"
    );
    let (min_t, max_t): (Option<String>, Option<String>) = db.query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(min_t.as_deref().is_none_or(|t| t == "text") && max_t.as_deref().is_none_or(|t| t == "text"))
}

fn classify_table(db: &Connection, table: &str, column: &str) -> rusqlite::Result<TablePlan> {
    let decl_type: Option<String> = db
        .prepare_cached("select type from pragma_table_xinfo(?1) where name = ?2")?
        .query_row([table, column], |r| r.get(0))
        .ok();
    let Some(decl_type) = decl_type else {
        return Ok(TablePlan::PerId);
    };
    if !is_text_affinity(&decl_type) {
        return Ok(TablePlan::PerId);
    }
    // Two ids that differ can be equal for such a column.
    if db.column_metadata(None, table, column)?.1.is_none_or(|c| c != c"BINARY") {
        return Ok(TablePlan::PerId);
    }
    let mut idx_stmt = db.prepare_cached("select name from pragma_index_list(?1) where partial = 0")?;
    let indexes: Vec<String> = idx_stmt.query_map([table], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut two_col: Option<String> = None;
    for idx in indexes {
        let mut col_stmt = db
            .prepare_cached("select seqno, cid, name, coll from pragma_index_xinfo(?1) where key = 1 order by seqno")?;
        let cols: Vec<(i64, i64, Option<String>, String)> = col_stmt
            .query_map([&idx], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        if let Some((_, cid, Some(col_name), coll)) = cols.first()
            && *cid >= 0
            && col_name == column
            && coll.eq_ignore_ascii_case("BINARY")
        {
            return if indexed_col_is_all_text(db, table, column)? {
                Ok(TablePlan::Indexed)
            } else {
                Ok(TablePlan::PerId)
            };
        }
        if two_col.is_none()
            && let (Some((_, cid0, Some(first), coll0)), Some((_, cid1, Some(second), coll1))) =
                (cols.first(), cols.get(1))
            && *cid0 >= 0
            && *cid1 >= 0
            && second == column
            && coll0.eq_ignore_ascii_case("BINARY")
            && coll1.eq_ignore_ascii_case("BINARY")
        {
            two_col = Some(first.clone());
        }
    }
    if let Some(first) = two_col {
        let (q_first, q_table, q_col) = (name(&first), name(table), name(column));
        let probe = format!(
            "with recursive k(x) as (select min({q_first}) from {q_table} union all \
             select (select min({q_first}) from {q_table} where {q_first} > k.x) from k where k.x is not null) \
             select count(*) from (select x from k where x is not null limit {})",
            MAX_SKIP_SCAN_KEYS + 1
        );
        if let Ok(distinct) = db.query_row(&probe, [], |r| r.get::<_, i64>(0))
            && distinct <= MAX_SKIP_SCAN_KEYS as i64
        {
            let can_be_null: bool = db
                .prepare_cached("select \"notnull\" = 0 from pragma_table_xinfo(?1) where name = ?2")?
                .query_row([table, &first], |r| r.get(0))?;
            let non_text_probe = format!(
                "with recursive k(x) as (select min({q_first}) from {q_table} union all \
                 select (select min({q_first}) from {q_table} where {q_first} > k.x) from k where k.x is not null) \
                 select exists(\
                   select 1 from k where k.x is not null and (\
                     (select typeof({q_col}) from {q_table} where {q_first} = k.x and {q_col} is not null order by {q_col} collate binary asc limit 1) != 'text' or \
                     (select typeof({q_col}) from {q_table} where {q_first} = k.x and {q_col} is not null order by {q_col} collate binary desc limit 1) != 'text'\
                   )\
                 ) or exists(\
                   select 1 from (select 1) where ?1 and (\
                     (select typeof({q_col}) from {q_table} where {q_first} is null and {q_col} is not null order by {q_col} collate binary asc limit 1) != 'text' or \
                     (select typeof({q_col}) from {q_table} where {q_first} is null and {q_col} is not null order by {q_col} collate binary desc limit 1) != 'text'\
                   )\
                 )"
            );
            let has_non_text: bool = db.query_row(&non_text_probe, [can_be_null], |r| r.get(0))?;
            if has_non_text {
                return Ok(TablePlan::PerId);
            }
            return Ok(TablePlan::IndexedTwoCol { first, can_be_null });
        }
    }
    Ok(TablePlan::Scan(row_numbers(db, table)))
}

const PIECES: i64 = 64;
type Work = Option<(i64, i64)>;

/// Minimum family id count and database size before `listen_many_on` spawns
/// read-ahead helper connections to warm the OS page cache ahead of the main
/// single-transaction read.
const PREFETCH_MIN_IDS: usize = 64;
const PREFETCH_MIN_DB_BYTES: u64 = 64 << 20;
/// About what a block holds, so that small conversations do not get a query each.
const PREFETCH_BLOCK_BYTES: u64 = 1 << 20;
const MAX_PREFETCH_WORKERS: usize = 6;
/// Maximum prefetched column bytes held ahead of the main transactions, for all checks of
/// this process together.
/// SQLite pages are roughly 3x the raw column bytes, so 128 MiB of column data keeps
/// the file-cache footprint around a few hundred MiB.
const PREFETCH_MAX_INFLIGHT_BYTES: usize = 128 << 20;
/// Per-helper byte batch before updating the shared in-flight budget.
const PREFETCH_FLUSH_BYTES: usize = 256 << 10;
/// Secondary block lead cap when conversations are tiny or empty.
const PREFETCH_MAX_AHEAD_BLOCKS: usize = 512;

static PREFETCH_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static PREFETCH_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
thread_local! {
    /// The system refuses the thread with this number.
    static REFUSED: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}
/// The files that the helpers opened.
#[cfg(test)]
static PREFETCH_FILES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
static PREFETCH_LAST_PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Claims up to `want` prefetch helper slots from `counter` so concurrent families
/// never exceed `MAX_PREFETCH_WORKERS` extra read-only connections.
struct PrefetchSlots<'a> {
    counter: &'a AtomicUsize,
    count: usize,
}

impl PrefetchSlots<'static> {
    fn acquire(want: usize) -> Self {
        Self::acquire_from(&PREFETCH_ACTIVE, want)
    }
}

impl<'a> PrefetchSlots<'a> {
    fn acquire_from(counter: &'a AtomicUsize, want: usize) -> Self {
        let mut got = 0;
        while got < want {
            let cur = counter.load(Ordering::Relaxed);
            if cur >= MAX_PREFETCH_WORKERS {
                break;
            }
            if counter.compare_exchange_weak(cur, cur + 1, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                got += 1;
            }
        }
        Self { counter, count: got }
    }

    /// Splits one slot off for a single helper thread so it is returned as soon
    /// as that helper exits or panics.
    fn take_one(&mut self) -> Option<Self> {
        if self.count == 0 {
            return None;
        }
        self.count -= 1;
        Some(Self { counter: self.counter, count: 1 })
    }
}

impl Drop for PrefetchSlots<'_> {
    fn drop(&mut self) {
        if self.count > 0 {
            self.counter.fetch_sub(self.count, Ordering::Relaxed);
        }
    }
}

struct PrefetchState {
    main_pos: usize,
    in_flight_bytes: usize,
    peak_in_flight_bytes: usize,
    block_bytes: Vec<usize>,
}

/// Bounds read-ahead helpers by total unconsumed column bytes (and a secondary
/// block cap) ahead of the main single-transaction cursor.
struct PrefetchWindow<'a> {
    state: (Mutex<PrefetchState>, Condvar),
    /// The bytes of all windows. Another one that frees some does not wake the helpers of
    /// this one, so they look again after a short time.
    total: &'a AtomicUsize,
    done: Arc<AtomicBool>,
    max_inflight_bytes: usize,
    max_ahead_blocks: usize,
}

impl<'a> PrefetchWindow<'a> {
    fn new(jobs: usize, total: &'a AtomicUsize, max_inflight_bytes: usize, max_ahead_blocks: usize) -> Self {
        Self {
            total,
            state: (
                Mutex::new(PrefetchState {
                    main_pos: 0,
                    in_flight_bytes: 0,
                    peak_in_flight_bytes: 0,
                    block_bytes: vec![0; jobs],
                }),
                Condvar::new(),
            ),
            done: Arc::new(AtomicBool::new(false)),
            max_inflight_bytes,
            max_ahead_blocks,
        }
    }

    fn expired(deadline: Option<Instant>) -> bool {
        deadline.is_some_and(|d| Instant::now() >= d)
    }

    /// Advances the main cursor to `idx`, releasing all prefetched bytes up to
    /// and including `idx`, and wakes any helpers waiting on the byte budget.
    fn advance_main(&self, idx: usize) {
        let mut st = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        let prev = st.main_pos;
        if idx > prev {
            let end = idx.min(st.block_bytes.len().saturating_sub(1));
            let mut freed = 0usize;
            for slot in &mut st.block_bytes[(prev + 1)..=end] {
                freed = freed.saturating_add(*slot);
                *slot = 0;
            }
            self.free(&mut st, freed);
            st.main_pos = idx;
            self.state.1.notify_all();
        }
    }

    fn free(&self, st: &mut PrefetchState, bytes: usize) {
        st.in_flight_bytes -= bytes;
        self.total.fetch_sub(bytes, Ordering::Relaxed);
    }

    fn is_full(&self) -> bool {
        self.total.load(Ordering::Relaxed) >= self.max_inflight_bytes
    }

    /// Waits until `idx` is within the block and byte lead limits, returning
    /// `false` if reading `idx` should be skipped or stopped.
    fn wait_for_slot(&self, idx: usize, deadline: Option<Instant>) -> bool {
        let mut st = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        while !self.done.load(Ordering::Relaxed)
            && !Self::expired(deadline)
            && idx > st.main_pos
            && (idx > st.main_pos + self.max_ahead_blocks || self.is_full())
        {
            let (g, _) = self.state.1.wait_timeout(st, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner());
            st = g;
        }
        !self.done.load(Ordering::Relaxed) && !Self::expired(deadline) && idx > st.main_pos
    }

    /// Accounts `bytes` read by a helper for block `idx` and pauses if the total
    /// unconsumed bytes of all windows reached `max_inflight_bytes`.
    fn record_bytes(&self, idx: usize, bytes: usize, deadline: Option<Instant>) -> bool {
        let mut st = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if self.done.load(Ordering::Relaxed) || Self::expired(deadline) || idx <= st.main_pos {
            return false;
        }
        if let Some(slot) = st.block_bytes.get_mut(idx) {
            *slot += bytes;
            st.in_flight_bytes += bytes;
            self.total.fetch_add(bytes, Ordering::Relaxed);
            if st.in_flight_bytes > st.peak_in_flight_bytes {
                st.peak_in_flight_bytes = st.in_flight_bytes;
            }
        }
        while !self.done.load(Ordering::Relaxed) && !Self::expired(deadline) && idx > st.main_pos && self.is_full() {
            let (g, _) = self.state.1.wait_timeout(st, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner());
            st = g;
        }
        !self.done.load(Ordering::Relaxed) && !Self::expired(deadline) && idx > st.main_pos
    }

    /// Releases any unconsumed bytes recorded for `idx` (used when a helper
    /// panics mid-block so its budget is returned immediately).
    fn release_block(&self, idx: usize) {
        let mut st = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = st.block_bytes.get_mut(idx).map(std::mem::take).unwrap_or(0);
        if bytes > 0 {
            self.free(&mut st, bytes);
            self.state.1.notify_all();
        }
    }

    #[cfg(test)]
    fn peak_in_flight_bytes(&self) -> usize {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner()).peak_in_flight_bytes
    }

    #[cfg(test)]
    fn in_flight_bytes(&self) -> usize {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner()).in_flight_bytes
    }
}

/// The helpers are gone by then. A main read that stopped early never passed their last blocks.
impl Drop for PrefetchWindow<'_> {
    fn drop(&mut self) {
        let left = self.state.0.get_mut().unwrap_or_else(|e| e.into_inner()).in_flight_bytes;
        self.total.fetch_sub(left, Ordering::Relaxed);
    }
}

/// Signals `done` and wakes all waiting prefetch helpers on every exit path,
/// including panics, before `std::thread::scope` joins the helpers.
struct PrefetchDone<'a>(&'a PrefetchWindow<'a>);

impl Drop for PrefetchDone<'_> {
    fn drop(&mut self) {
        self.0.done.store(true, Ordering::Relaxed);
        {
            let _g = self.0.state.0.lock().unwrap_or_else(|e| e.into_inner());
        }
        self.0.state.1.notify_all();
    }
}

/// `Builder` gives an error when the system refuses a thread, and `spawn` panics.
fn builder(_number: usize) -> std::thread::Builder {
    let builder = std::thread::Builder::new();
    // No system has room for this.
    #[cfg(test)]
    let builder = if REFUSED.get() == Some(_number) { builder.stack_size(1 << 50) } else { builder };
    builder
}

/// Runs `main` alongside up to `helpers` scoped prefetch workers. Any panic in
/// a helper is caught so the main read continues unaffected, and the helper's
/// slot (and any bytes it releases on unwind) are returned immediately. When the system
/// refuses a thread, those that run go on, and `main` gets their number.
fn run_scoped_prefetch<R>(
    slots: &mut PrefetchSlots<'_>,
    helpers: usize,
    window: &PrefetchWindow,
    worker: impl Fn(usize) + Sync,
    main: impl FnOnce(usize) -> R,
) -> R {
    std::thread::scope(|scope| {
        // Before the first helper, or one that waits would hold up a panic here for ever.
        let _finish = PrefetchDone(window);
        let mut started = 0;
        for worker_id in 0..helpers {
            let slot = slots.take_one();
            let worker = &worker;
            let helper = builder(worker_id).spawn_scoped(scope, move || {
                let _slot = slot;
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker(worker_id)));
            });
            if helper.is_err() {
                break;
            }
            started += 1;
        }
        main(started)
    })
}

/// Releases a helper's recorded bytes for `idx` if the helper unwinds mid-block.
struct PrefetchBlockGuard<'a> {
    window: &'a PrefetchWindow<'a>,
    idx: usize,
    armed: bool,
}

impl<'a> PrefetchBlockGuard<'a> {
    fn new(window: &'a PrefetchWindow<'a>, idx: usize) -> Self {
        Self { window, idx, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PrefetchBlockGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.window.release_block(self.idx);
        }
    }
}

/// Touches every column of `row` to fault leaf and overflow pages into the OS
/// page cache and returns the approximate bytes read.
fn prefetch_row_bytes(row: &rusqlite::Row, cols: usize) -> usize {
    let mut bytes = 64usize;
    for i in 0..cols {
        if let Ok(val) = row.get_ref(i) {
            bytes += match val {
                ValueRef::Text(b) | ValueRef::Blob(b) => b.len(),
                ValueRef::Integer(_) | ValueRef::Real(_) => 8,
                ValueRef::Null => 0,
            };
        }
    }
    bytes
}

fn indexed_queries(table: &str, column: &str, plan: &TablePlan, chunk_len: usize) -> Vec<String> {
    let ph = placeholders(chunk_len);
    let (q_table, q_col) = (name(table), name(column));
    match plan {
        TablePlan::Indexed => vec![format!("select t.* from {q_table} t where t.{q_col} collate binary in ({ph})")],
        TablePlan::IndexedTwoCol { first, can_be_null } => {
            let q_first = name(first);
            let mut qs = vec![format!(
                "select t.* from {q_table} t where t.{q_first} in (\
                 with recursive k(x) as (select min({q_first}) from {q_table} union all \
                 select (select min({q_first}) from {q_table} where {q_first} > k.x) from k where k.x is not null) \
                 select x from k where x is not null) and t.{q_col} collate binary in ({ph})"
            )];
            if *can_be_null {
                qs.push(format!(
                    "select t.* from {q_table} t where t.{q_first} is null and t.{q_col} collate binary in ({ph})"
                ));
            }
            qs
        }
        TablePlan::Scan(_) | TablePlan::PerId => unreachable!(),
    }
}

fn build_pieces(numbers: Option<RowNumbers>) -> [Vec<Work>; 2] {
    let (mut out, mut tails): (Vec<Work>, Vec<Work>) = Default::default();
    match numbers {
        Some(RowNumbers { first: Some(first), last: Some(last), .. }) => {
            let step = (last.saturating_sub(first) / PIECES).max(256);
            // A row that is replaced meanwhile gets a new number, behind all others.
            if last < i64::MAX {
                tails.push(Some((last + 1, i64::MAX)));
            }
            let mut from = first;
            loop {
                let to = from.saturating_add(step);
                out.push(Some((from, to.min(last))));
                if to >= last {
                    break;
                }
                from = to + 1;
            }
        }
        Some(_) => tails.push(Some((i64::MIN, i64::MAX))),
        None => out.push(None),
    }
    [out, tails]
}

fn placeholders(n: usize) -> String {
    let mut s = String::with_capacity(n.saturating_mul(2));
    for i in 0..n {
        if i > 0 {
            s.push(',');
        }
        s.push('?');
    }
    s
}

/// The same for many conversations at once, using several connections in parallel
/// for the first-pass filter. Every family touched by this path is re-checked and
/// re-read in one single transaction via `check_family_fresh` (`listen_and_read_many`)
/// before anything is returned to the caller.
///
/// `left` gets what each part told and says how many conversations still matter.
/// Returns false when `ids` is empty, when a table does not name conversations
/// directly, or when all conversations were already hidden and reading stopped early.
pub fn listen_to_many(
    source: &str,
    path: &Path,
    owners: &Owners,
    ids: &HashSet<String>,
    ctx: &Ctx,
    left: &(dyn Fn(&Ctx) -> usize + Sync),
) -> bool {
    if !ctx.checks() || ids.is_empty() {
        return false;
    }
    let (plain, non_ascii): (HashSet<String>, HashSet<String>) = ids.iter().cloned().partition(|id| id.is_ascii());
    let is_over = AtomicBool::new(false);

    // 0. Non-ASCII ids may be stored in another Unicode form.
    for id in &non_ascii {
        if is_over.load(Ordering::Relaxed) || ctx.expired() {
            break;
        }
        let done = read(path, ctx.deadline, |db| {
            let part = ctx.one();
            for about in rows_about(db, owners, id)? {
                hear(db, &about, id, source, &part)?;
            }
            Ok(part)
        });
        match done {
            Ok(part) => {
                ctx.absorb(&part, None);
                if left(&part) == 0 {
                    is_over.store(true, Ordering::Relaxed);
                }
            }
            Err(why) => {
                ctx.mark_unread();
                ctx.warn(source, format!("the database {why}"), Some(path));
            }
        }
    }
    if plain.is_empty() || is_over.load(Ordering::Relaxed) || ctx.expired() {
        return !is_over.into_inner();
    }

    let (m_db, m_wal) = stamps(path);
    let cache_key = (path.to_path_buf(), m_db, m_wal);
    let cached = BOUNDS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&cache_key).cloned();
    let plan = match cached {
        Some((_, plans)) => Ok(plans),
        None => read(path, ctx.deadline, |db| {
            let version = schema_version(db)?;
            let mut plans: TablePlans = Vec::new();
            for Table { name, columns, through, .. } in tables_about(db, owners)? {
                if through.is_some() {
                    if stamps(path) == (cache_key.1, cache_key.2) {
                        BOUNDS_CACHE
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(cache_key.clone(), (version, None));
                    }
                    return Ok(None);
                }
                for column in columns {
                    let plan = classify_table(db, &name, &column)?;
                    plans.push((name.clone(), column, plan));
                }
            }
            if !ctx.expired() && stamps(path) == (cache_key.1, cache_key.2) {
                BOUNDS_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(cache_key.clone(), (version, Some(plans.clone())));
            }
            Ok(Some(plans))
        }),
    };
    let plans = match plan {
        Ok(Some(plans)) => plans,
        Ok(None) => return false,
        Err(why) => {
            ctx.mark_unread();
            ctx.warn(source, format!("the database {why}"), Some(path));
            return true;
        }
    };
    let messages = |table: &str| owners.messages.iter().find(|(t, _)| *t == table).map(|(_, column)| *column);
    let is_main = |table: &str| owners.main.iter().any(|(t, _)| *t == table);

    // 1. Query indexed tables only for the current batch's ids, in parallel chunks.
    let mut id_list: Vec<&str> = plain.iter().map(String::as_str).collect();
    id_list.sort_unstable();
    let indexed_jobs: Vec<(&str, &str, &TablePlan, &[&str])> = plans
        .iter()
        .filter(|(_, _, p)| matches!(p, TablePlan::Indexed | TablePlan::IndexedTwoCol { .. }))
        .flat_map(|(t, c, p)| id_list.chunks(INDEX_CHUNK).map(move |chunk| (t.as_str(), c.as_str(), p, chunk)))
        .collect();

    if !indexed_jobs.is_empty() {
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..ctx.threads.min(indexed_jobs.len()).max(1) {
                scope.spawn(|| {
                    wait_with(ctx);
                    while !is_over.load(Ordering::Relaxed)
                        && let Some((table, column, plan, chunk)) = indexed_jobs.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        let done = read(path, ctx.deadline, |db| {
                            let part = ctx.one();
                            let ph = placeholders(chunk.len());
                            let (q_table, q_col) = (name(table), name(column));
                            let queries: Vec<String> = match plan {
                                TablePlan::Indexed => vec![format!(
                                    "select t.* from {q_table} t where t.{q_col} collate binary in ({ph})"
                                )],
                                TablePlan::IndexedTwoCol { first, can_be_null } => {
                                    let q_first = name(first);
                                    let mut qs = vec![format!(
                                        "select t.* from {q_table} t where t.{q_first} in (\
                                         with recursive k(x) as (select min({q_first}) from {q_table} union all \
                                         select (select min({q_first}) from {q_table} where {q_first} > k.x) from k where k.x is not null) \
                                         select x from k where x is not null) and t.{q_col} collate binary in ({ph})"
                                    )];
                                    if *can_be_null {
                                        qs.push(format!(
                                            "select t.* from {q_table} t where t.{q_first} is null and t.{q_col} collate binary in ({ph})"
                                        ));
                                    }
                                    qs
                                }
                                TablePlan::Scan(_) | TablePlan::PerId => unreachable!(),
                            };
                            for query in &queries {
                                let mut stmt = db.prepare_cached(query)?;
                                let hearer = Hearer::new(&stmt, messages(table), is_main(table));
                                let own = hearer.columns.iter().position(|c| c == *column);
                                let mut found = stmt.query(rusqlite::params_from_iter(chunk.iter().copied()))?;
                                while let Some(row) = found.next()? {
                                    if part.expired() {
                                        break;
                                    }
                                    let Some(ValueRef::Text(id)) = own.map(|i| row.get_ref(i)).transpose()? else {
                                        continue;
                                    };
                                    if let Some(id) = std::str::from_utf8(id).ok().filter(|id| plain.contains(*id)) {
                                        hearer.hear(row, id, source, &part)?;
                                    }
                                }
                            }
                            Ok(part)
                        });
                        match done {
                            Ok(part) => {
                                ctx.absorb(&part, None);
                                if left(&part) == 0 {
                                    is_over.store(true, Ordering::Relaxed);
                                }
                            }
                            Err(why) => {
                                ctx.pass_on_fd_flags();
                                ctx.mark_unread();
                                ctx.warn(source, format!("the database {why}"), Some(path));
                            }
                        }
                    }
                });
            }
        });
    }
    if is_over.load(Ordering::Relaxed) || ctx.expired() {
        return !is_over.into_inner();
    }

    // 2. Unindexed tables: reuse a completed per-request scan when stamps match;
    // otherwise scan in parallel row-number pieces and cache per request.
    let mut scans: BTreeMap<&str, (Option<RowNumbers>, Vec<String>)> = BTreeMap::new();
    let mut per_id_tables: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (table, column, plan) in &plans {
        match plan {
            TablePlan::PerId => per_id_tables.entry(table).or_default().push(column.clone()),
            TablePlan::Scan(numbers) => {
                scans.entry(table).or_insert_with(|| (*numbers, Vec::new())).1.push(column.clone());
            }
            TablePlan::Indexed | TablePlan::IndexedTwoCol { .. } => {}
        }
    }
    let mut to_scan: Vec<(ScanKey, Option<RowNumbers>)> = Vec::new();
    for (table, (numbers, columns)) in scans {
        let key = (path.to_path_buf(), table.to_owned(), columns);
        if let Some(cached) = ctx.db_cache.as_ref().and_then(|c| c.get_scanned(&key, &plain)) {
            for id in &plain {
                ctx.absorb(&cached, Some(id));
            }
            if left(&cached) == 0 {
                return false;
            }
        } else if ctx.db_cache.as_ref().is_some_and(|c| c.record_scan_and_exceeded(&key)) {
            per_id_tables.entry(table).or_default().extend(key.2);
        } else {
            to_scan.push((key, numbers));
        }
    }

    if !to_scan.is_empty() {
        let tables = plans.iter().map(|(table, ..)| table).collect::<HashSet<_>>().len();
        if to_scan.len() * 2 >= tables && ctx.db_cache.as_ref().is_none_or(|c| c.mark_read_ahead(path)) {
            read_ahead(path, ctx);
        }
        let scan_ids: Arc<HashSet<String>> = match &ctx.db_cache {
            Some(cache) => cache.scan_ids(source, &plain),
            None => Arc::new(plain.clone()),
        };
        for (key, numbers) in to_scan {
            let (_, table, columns) = &key;
            if is_over.load(Ordering::Relaxed) || ctx.expired() {
                break;
            }
            let before_stamp = stamps(path);
            let table_pieces = build_pieces(numbers);
            let mut table_ctx = ctx.one();
            // The cache keeps this, so it must not keep the cache.
            table_ctx.db_cache = None;
            let had_error = AtomicBool::new(false);
            let saw_non_text = AtomicBool::new(false);
            let hear_piece = |rows: &Work| {
                let done = read(path, ctx.deadline, |db| {
                    // `read` can start again.
                    let part = ctx.one();
                    let place = numbers
                        .filter(|_| rows.is_some())
                        .map_or(String::new(), |n| format!(" where t.{} between ?1 and ?2", n.name));
                    let mut stmt = db.prepare_cached(&format!("select t.* from {} t{place}", name(table)))?;
                    let hearer = Hearer::new(&stmt, messages(table), is_main(table));
                    let place_of = |column| hearer.columns.iter().position(|c| c == column);
                    let own: Vec<usize> = columns.iter().filter_map(place_of).collect();
                    let mut found = match rows {
                        Some((from, to)) => stmt.query([from, to])?,
                        None => stmt.query([])?,
                    };
                    while let Some(row) = found.next()? {
                        if part.expired() || saw_non_text.load(Ordering::Relaxed) {
                            break;
                        }
                        for (n, i) in own.iter().enumerate() {
                            match row.get_ref(*i)? {
                                ValueRef::Text(id) => {
                                    let mut before = own[..n].iter().filter_map(|b| row.get_ref(*b).ok());
                                    if let Some(id) = std::str::from_utf8(id).ok().filter(|id| scan_ids.contains(*id))
                                        && !before.any(|b| b == ValueRef::Text(id.as_bytes()))
                                    {
                                        hearer.hear(row, id, source, &part)?;
                                    }
                                }
                                ValueRef::Null => {}
                                _ => saw_non_text.store(true, Ordering::Relaxed),
                            }
                        }
                    }
                    Ok(part)
                });
                match done {
                    Ok(part) => {
                        if !saw_non_text.load(Ordering::Relaxed) {
                            table_ctx.absorb(&part, None);
                            ctx.absorb(&part, None);
                            if left(&part) == 0 {
                                is_over.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                    Err(why) => {
                        ctx.pass_on_fd_flags();
                        had_error.store(true, Ordering::Relaxed);
                        ctx.mark_unread();
                        ctx.warn(source, format!("the database {why}"), Some(path));
                    }
                }
            };
            for pieces in &table_pieces {
                let next = AtomicUsize::new(0);
                std::thread::scope(|scope| {
                    for _ in 0..ctx.threads.min(pieces.len()).max(1) {
                        scope.spawn(|| {
                            wait_with(ctx);
                            while !is_over.load(Ordering::Relaxed)
                                && !saw_non_text.load(Ordering::Relaxed)
                                && let Some(piece) = pieces.get(next.fetch_add(1, Ordering::Relaxed))
                            {
                                hear_piece(piece);
                            }
                        });
                    }
                });
            }
            if saw_non_text.load(Ordering::Relaxed) {
                let table = plans.iter().map(|(t, ..)| t.as_str()).find(|t| t == table);
                table.into_iter().for_each(|t| per_id_tables.entry(t).or_default().extend(columns.iter().cloned()));
            } else if !is_over.load(Ordering::Relaxed)
                && !ctx.expired()
                && !had_error.load(Ordering::Relaxed)
                && let Some(cache) = &ctx.db_cache
            {
                cache.put_scanned(key, before_stamp, scan_ids.clone(), Arc::new(table_ctx));
            }
        }
    }

    // 3. Any table whose id column lacks TEXT affinity or holds a non-text id uses
    // the original per-id `=` query so SQLite performs its own type conversions.
    if !per_id_tables.is_empty() && !is_over.load(Ordering::Relaxed) {
        let per_id_jobs: Vec<(&str, &[String], &str)> = per_id_tables
            .iter()
            .flat_map(|(table, columns)| id_list.iter().map(move |id| (*table, columns.as_slice(), *id)))
            .collect();
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..ctx.threads.min(per_id_jobs.len()).max(1) {
                scope.spawn(|| {
                    wait_with(ctx);
                    while !is_over.load(Ordering::Relaxed)
                        && let Some(&(table, columns, id)) = per_id_jobs.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        let done = read(path, ctx.deadline, |db| {
                            let part = ctx.one();
                            for condition in conditions(db, table, columns)? {
                                let about = About {
                                    query: format!("select t.* from {} t where {condition}", name(table)),
                                    ids: vec![id.to_owned()],
                                    message: messages(table).map(str::to_owned),
                                    is_main: is_main(table),
                                };
                                hear(db, &about, id, source, &part)?;
                            }
                            Ok(part)
                        });
                        match done {
                            Ok(part) => {
                                ctx.absorb(&part, None);
                                if left(&part) == 0 {
                                    is_over.store(true, Ordering::Relaxed);
                                }
                            }
                            Err(why) => {
                                ctx.pass_on_fd_flags();
                                ctx.mark_unread();
                                ctx.warn(source, format!("the database {why}"), Some(path));
                            }
                        }
                    }
                });
            }
        });
    }
    !is_over.into_inner()
}

#[allow(clippy::too_many_arguments)]
fn listen_many_on(
    db: &mut Connection,
    before_stamp: (Option<FileStamp>, Option<FileStamp>),
    source: &str,
    path: &Path,
    owners: &Owners,
    ids: &HashSet<String>,
    ctx: &Ctx,
    attempt: &Ctx,
    left: &(dyn Fn(&Ctx) -> usize + Sync),
) -> rusqlite::Result<Option<bool>> {
    let (plain, non_ascii): (HashSet<String>, HashSet<String>) = ids.iter().cloned().partition(|id| id.is_ascii());
    let mut id_list: Vec<&str> = plain.iter().map(String::as_str).collect();
    id_list.sort_unstable();
    let messages = |table: &str| owners.messages.iter().find(|(t, _)| *t == table).map(|(_, column)| *column);
    let is_main = |table: &str| owners.main.iter().any(|(t, _)| *t == table);
    let mut is_over = false;

    // 0. Non-ASCII ids may be stored in another Unicode form.
    for id in &non_ascii {
        if is_over || ctx.expired() {
            break;
        }
        let part = attempt.one();
        let r = rows_about(db, owners, id)
            .and_then(|all| all.iter().try_for_each(|about| hear(db, about, id, source, &part)));
        attempt.absorb(&part, None);
        r?;
        if left(&part) == 0 {
            is_over = true;
        }
    }
    if id_list.is_empty() || is_over || ctx.expired() {
        return Ok(Some(!is_over));
    }

    let cache_key = (path.to_path_buf(), before_stamp.0, before_stamp.1);
    let cached = BOUNDS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&cache_key).cloned();
    // The stamps are older than the snapshot. A plan of older tables would miss a new one.
    let version = schema_version(db)?;
    let cached = cached.filter(|(of, _)| *of == version && stamps(path) == before_stamp);
    let plans = match cached {
        Some((_, Some(plans))) => plans,
        Some((_, None)) => return Ok(None),
        None => {
            let mut plans: TablePlans = Vec::new();
            for Table { name, columns, through, .. } in tables_about(db, owners)? {
                if through.is_some() {
                    if stamps(path) == before_stamp {
                        BOUNDS_CACHE
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(cache_key.clone(), (version, None));
                    }
                    return Ok(None);
                }
                for column in columns {
                    let plan = classify_table(db, &name, &column)?;
                    plans.push((name.clone(), column, plan));
                }
            }
            if !ctx.expired() && stamps(path) == before_stamp {
                BOUNDS_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(cache_key.clone(), (version, Some(plans.clone())));
            }
            plans
        }
    };

    // 1. Indexed tables: query only the current batch's ids in chunks.
    // For large families on large databases, spawn a bounded number of read-only
    // helper connections that read upcoming chunks ahead into the OS page cache
    // and discard the rows. The answer comes strictly from `db`'s single transaction.
    let indexed_plans: Vec<(&str, &str, &TablePlan)> = plans
        .iter()
        .filter(|(_, _, p)| matches!(p, TablePlan::Indexed | TablePlan::IndexedTwoCol { .. }))
        .map(|(t, c, p)| (t.as_str(), c.as_str(), p))
        .collect();

    if !indexed_plans.is_empty() {
        // The file of this connection. A link can lead to another one by now.
        let path = &*db.path().map_or_else(|| behind(path), PathBuf::from);
        let db_bytes = path.metadata().map(|m| m.len()).unwrap_or(0);
        let avail_workers = handles::max_workers(ctx.threads);
        let want_helpers =
            if id_list.len() >= PREFETCH_MIN_IDS && db_bytes >= PREFETCH_MIN_DB_BYTES && avail_workers > 1 {
                (avail_workers - 1).min(MAX_PREFETCH_WORKERS)
            } else {
                0
            };
        let mut slots = PrefetchSlots::acquire(want_helpers);
        let in_a_block = id_list.len() as u64 * PREFETCH_BLOCK_BYTES / db_bytes.max(1);
        let chunk_size = if slots.count > 0 { in_a_block.clamp(1, INDEX_CHUNK as u64) as usize } else { INDEX_CHUNK };
        let in_chunks = |size: usize| {
            let queries: Vec<Vec<String>> =
                indexed_plans.iter().map(|&(t, c, p)| indexed_queries(t, c, p, size)).collect();
            let plans = 0..indexed_plans.len();
            let in_plan = |plan| id_list.chunks(size).map(move |chunk| (plan, chunk));
            (queries, plans.flat_map(in_plan).collect::<Vec<(usize, &[&str])>>())
        };
        let chunks = in_chunks(chunk_size);
        let (plan_queries, indexed_jobs) = &chunks;
        let helpers = if indexed_jobs.len() >= 2 { slots.count } else { 0 };
        let window = PrefetchWindow::new(
            indexed_jobs.len(),
            &PREFETCH_IN_FLIGHT,
            PREFETCH_MAX_INFLIGHT_BYTES,
            PREFETCH_MAX_AHEAD_BLOCKS,
        );
        let helper_next = AtomicUsize::new(1);

        let phase1_res: rusqlite::Result<()> = run_scoped_prefetch(
            &mut slots,
            helpers,
            &window,
            |_| {
                let immutable = uses_wal(path).unwrap_or(false) && !side_file(path, "-wal").exists();
                let Ok(mut hdb) = open(path, immutable) else { return };
                #[cfg(test)]
                PREFETCH_FILES.lock().unwrap().extend(hdb.path().map(PathBuf::from));
                // The answer waits for the end of each helper, so none waits for a lock.
                if hdb.busy_timeout(Duration::ZERO).is_err() {
                    return;
                }
                let stop = Arc::clone(&window.done);
                let deadline = ctx.deadline;
                let _ = hdb.progress_handler(
                    10_000,
                    Some(move || stop.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d)),
                );
                while !window.done.load(Ordering::Relaxed) && !ctx.expired() {
                    let idx = helper_next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(plan_idx, chunk)) = indexed_jobs.get(idx) else { break };
                    if !window.wait_for_slot(idx, ctx.deadline) {
                        continue;
                    }
                    let mut block_guard = PrefetchBlockGuard::new(&window, idx);
                    let tail_queries;
                    let queries: &[String] = if chunk.len() == chunk_size {
                        &plan_queries[plan_idx]
                    } else {
                        let (table, column, plan) = indexed_plans[plan_idx];
                        tail_queries = indexed_queries(table, column, plan, chunk.len());
                        &tail_queries
                    };
                    let mut pending_bytes = 0usize;
                    let mut keep_going = true;
                    // Discard all rows and ignore all errors: helpers only warm OS pages.
                    for query in queries {
                        if !keep_going || window.done.load(Ordering::Relaxed) || ctx.expired() {
                            break;
                        }
                        let Ok(mut stmt) = hdb.prepare_cached(query) else { continue };
                        let cols = stmt.column_count();
                        let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(chunk.iter().copied())) else {
                            continue;
                        };
                        while let Ok(Some(row)) = rows.next() {
                            if window.done.load(Ordering::Relaxed) || ctx.expired() {
                                keep_going = false;
                                break;
                            }
                            pending_bytes = pending_bytes.saturating_add(prefetch_row_bytes(row, cols));
                            if pending_bytes >= PREFETCH_FLUSH_BYTES {
                                let batch = std::mem::take(&mut pending_bytes);
                                if !window.record_bytes(idx, batch, ctx.deadline) {
                                    keep_going = false;
                                    break;
                                }
                            }
                        }
                    }
                    if keep_going && pending_bytes > 0 {
                        let _ = window.record_bytes(idx, pending_bytes, ctx.deadline);
                    }
                    block_guard.disarm();
                }
            },
            |started| {
                // Without a helper, small blocks would only cost time.
                let large = (helpers > 0 && started == 0).then(|| in_chunks(INDEX_CHUNK));
                let chunk_size = if large.is_some() { INDEX_CHUNK } else { chunk_size };
                let (plan_queries, indexed_jobs) = large.as_ref().unwrap_or(&chunks);
                let mut cached_plan: Option<usize> = None;
                let mut hearers: Vec<(Hearer, Option<usize>)> = Vec::new();
                for (idx, &(plan_idx, chunk)) in indexed_jobs.iter().enumerate() {
                    if is_over || ctx.expired() {
                        break;
                    }
                    if started > 0 {
                        window.advance_main(idx);
                    }
                    let (table, column, plan) = indexed_plans[plan_idx];
                    let tail_queries;
                    let queries: &[String] = if chunk.len() == chunk_size {
                        &plan_queries[plan_idx]
                    } else {
                        tail_queries = indexed_queries(table, column, plan, chunk.len());
                        &tail_queries
                    };
                    if cached_plan != Some(plan_idx) {
                        hearers.clear();
                        for query in queries {
                            let stmt = db.prepare_cached(query)?;
                            let hearer = Hearer::new(&stmt, messages(table), is_main(table));
                            let own = hearer.columns.iter().position(|c| c == column);
                            hearers.push((hearer, own));
                        }
                        cached_plan = Some(plan_idx);
                    }
                    // Only what is new: all matches so far would be looked at once for each block.
                    let part = attempt.one();
                    let heard: rusqlite::Result<()> = (|| {
                        for (query, (hearer, own)) in queries.iter().zip(hearers.iter()) {
                            let mut stmt = db.prepare_cached(query)?;
                            let mut found = stmt.query(rusqlite::params_from_iter(chunk.iter().copied()))?;
                            while let Some(row) = found.next()? {
                                if part.expired() {
                                    break;
                                }
                                let Some(ValueRef::Text(id)) = own.map(|i| row.get_ref(i)).transpose()? else {
                                    continue;
                                };
                                if let Some(id) = std::str::from_utf8(id).ok().filter(|id| plain.contains(*id)) {
                                    hearer.hear(row, id, source, &part)?;
                                }
                            }
                        }
                        Ok(())
                    })();
                    attempt.absorb(&part, None);
                    heard?;
                    if left(&part) == 0 {
                        is_over = true;
                    }
                }
                Ok(())
            },
        );
        #[cfg(test)]
        if helpers > 0 {
            PREFETCH_LAST_PEAK_BYTES.store(window.peak_in_flight_bytes(), Ordering::Relaxed);
        }
        drop(slots);
        phase1_res?;
    }
    if is_over || ctx.expired() {
        return Ok(Some(!is_over));
    }

    // 2. Unindexed tables: scan sequentially on the same pinned transaction,
    // strictly for this family's own ids (`plain`), without consulting `db_cache`.
    let mut scans: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut per_id_tables: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (table, column, plan) in &plans {
        match plan {
            TablePlan::PerId => per_id_tables.entry(table).or_default().push(column.clone()),
            TablePlan::Scan(_) => scans.entry(table).or_default().push(column.clone()),
            TablePlan::Indexed | TablePlan::IndexedTwoCol { .. } => {}
        }
    }
    let to_scan: Vec<(&str, Vec<String>)> = scans.into_iter().collect();

    if !to_scan.is_empty() {
        for (table, columns) in to_scan {
            if is_over || ctx.expired() {
                break;
            }
            let saw_non_text = AtomicBool::new(false);
            let mut stmt = db.prepare_cached(&format!("select t.* from {} t", name(table)))?;
            let hearer = Hearer::new(&stmt, messages(table), is_main(table));
            let own: Vec<usize> =
                columns.iter().filter_map(|col| hearer.columns.iter().position(|c| c == col)).collect();
            let mut found = stmt.query([])?;
            if ctx.threads <= 1 {
                while let Some(row) = found.next()? {
                    if ctx.expired() || is_over || saw_non_text.load(Ordering::Relaxed) {
                        break;
                    }
                    let part = attempt.one();
                    for (n, i) in own.iter().enumerate() {
                        match row.get_ref(*i)? {
                            ValueRef::Text(id) => {
                                let mut before = own[..n].iter().filter_map(|b| row.get_ref(*b).ok());
                                if let Some(id) = std::str::from_utf8(id).ok().filter(|id| plain.contains(*id))
                                    && !before.any(|b| b == ValueRef::Text(id.as_bytes()))
                                {
                                    hearer.hear(row, id, source, &part)?;
                                }
                            }
                            ValueRef::Null => {}
                            _ => saw_non_text.store(true, Ordering::Relaxed),
                        }
                    }
                    if !saw_non_text.load(Ordering::Relaxed) {
                        attempt.absorb(&part, None);
                        if left(&part) == 0 {
                            is_over = true;
                        }
                    }
                }
            } else {
                let over_flag = AtomicBool::new(false);
                let queue = ScanQueue::new(SCAN_QUEUE_ROWS, SCAN_QUEUE_BYTES);
                let hear_row = |captured: &CapturedRow| {
                    if ctx.expired() || over_flag.load(Ordering::Relaxed) || saw_non_text.load(Ordering::Relaxed) {
                        return;
                    }
                    let part = attempt.one();
                    hearer.hear_captured(captured, source, &part);
                    if !saw_non_text.load(Ordering::Relaxed) {
                        attempt.absorb(&part, None);
                        if left(&part) == 0 {
                            over_flag.store(true, Ordering::Relaxed);
                        }
                    }
                };
                let read_err: rusqlite::Result<()> =
                    run_scoped_scan(&queue, ctx.threads.clamp(1, 8), hear_row, |pass_on| {
                        let mut matched = Vec::new();
                        while let Some(row) = found.next()? {
                            if ctx.expired()
                                || over_flag.load(Ordering::Relaxed)
                                || saw_non_text.load(Ordering::Relaxed)
                            {
                                break;
                            }
                            matched.clear();
                            for (n, i) in own.iter().enumerate() {
                                match row.get_ref(*i)? {
                                    ValueRef::Text(id) => {
                                        let mut before = own[..n].iter().filter_map(|b| row.get_ref(*b).ok());
                                        if let Some(id) = std::str::from_utf8(id).ok().filter(|id| plain.contains(*id))
                                            && !before.any(|b| b == ValueRef::Text(id.as_bytes()))
                                        {
                                            matched.push(id.to_owned());
                                        }
                                    }
                                    ValueRef::Null => {}
                                    _ => saw_non_text.store(true, Ordering::Relaxed),
                                }
                            }
                            if !matched.is_empty() && !saw_non_text.load(Ordering::Relaxed) {
                                let captured = hearer.capture(row, std::mem::take(&mut matched))?;
                                if !pass_on(captured) {
                                    break;
                                }
                            }
                        }
                        Ok(())
                    });
                read_err?;
                is_over = over_flag.load(Ordering::Relaxed);
            }
            if saw_non_text.load(Ordering::Relaxed) {
                per_id_tables.entry(table).or_default().extend(columns);
            }
        }
    }

    // 3. Non-TEXT affinity or non-text id tables: SQLite's own `=` per-id query.
    for (table, columns) in &per_id_tables {
        for id in &id_list {
            if is_over || ctx.expired() {
                break;
            }
            let part = attempt.one();
            let r: rusqlite::Result<()> = (|| {
                for condition in conditions(db, table, columns)? {
                    let about = About {
                        query: format!("select t.* from {} t where {condition}", name(table)),
                        ids: vec![(*id).to_owned()],
                        message: messages(table).map(str::to_owned),
                        is_main: is_main(table),
                    };
                    hear(db, &about, id, source, &part)?;
                }
                Ok(())
            })();
            attempt.absorb(&part, None);
            r?;
            if left(&part) == 0 {
                is_over = true;
            }
        }
    }

    Ok(Some(!is_over))
}

/// SQLite asks for a page of a few KB at a time, and the pages of a table lie all over
/// the file. Read before in large pieces, they are in the memory of the system. This
/// is only for speed, so an error here is none. When the system refuses a thread, those
/// that run go on, and without any the pages are read when SQLite asks for them.
pub(crate) fn read_ahead(path: &Path, ctx: &Ctx) {
    const PIECE: usize = 4 << 20;
    let Ok(direct) = handles::Direct::open(path) else { return };
    let Ok(file) = direct.file() else { return };
    let next = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for number in 0..ctx.threads.max(1) {
            let helper = builder(number).spawn_scoped(scope, || {
                let mut piece = vec![0; PIECE];
                while !ctx.expired()
                    && file.read_at(&mut piece, next.fetch_add(PIECE as u64, Ordering::Relaxed)).is_ok_and(|n| n > 0)
                {
                }
            });
            if helper.is_err() {
                break;
            }
        }
    });
}

/// How to read what one table has about a conversation.
struct About {
    query: String,
    /// The forms in which the id is stored. The query is asked for each.
    ids: Vec<String>,
    /// The column with the key of the message that a row is about.
    message: Option<String>,
    /// A row describes the conversation as a whole.
    is_main: bool,
}

/// A table that says to which conversation its rows belong.
struct Table<'a> {
    name: String,
    /// Every column with an id of a conversation. A row belongs to each one that is named.
    columns: Vec<String>,
    /// The column with the id of a message, and the table of messages.
    through: Option<(&'a str, &'a str)>,
    is_main: bool,
}

fn tables_about<'a>(db: &Connection, owners: &Owners<'a>) -> rusqlite::Result<Vec<Table<'a>>> {
    let mut stmt = db.prepare_cached("select name from sqlite_master where type = 'table' and name not like 'sqlite!_%' escape '!' and sql not like 'create virtual%'")?;
    let tables: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for name in &tables {
        let columns = owner_columns(db, owners, name)?;
        let through = owners.through.iter().find(|(t, _, messages)| t == name && tables.iter().any(|t| t == messages));
        if !columns.is_empty() || through.is_some() {
            out.push(Table {
                name: name.clone(),
                columns,
                through: through.map(|(_, message, messages)| (*message, *messages)),
                is_main: owners.main.iter().any(|(t, _)| t == name),
            });
        }
    }
    Ok(out)
}

/// The columns of a table that can hold the id of a conversation, as the table spells them.
pub fn owner_columns(db: &Connection, owners: &Owners, table: &str) -> rusqlite::Result<Vec<String>> {
    let main = owners.main.iter().filter(|(t, _)| *t == table).map(|(_, column)| *column);
    let wanted: Vec<&str> = main.chain(owners.columns.iter().copied()).collect();
    let mut all = columns_of(db, table)?;
    all.retain(|c| wanted.iter().any(|w| w.eq_ignore_ascii_case(c)));
    Ok(all)
}

/// Queries that together give every row about this conversation.
fn rows_about(db: &Connection, owners: &Owners, id: &str) -> rusqlite::Result<Vec<About>> {
    let mut out = Vec::new();
    for Table { name: table, columns, through, is_main } in tables_about(db, owners)? {
        let message = owners.messages.iter().find(|(t, _)| *t == table).map(|(_, column)| (*column).to_owned());
        let mut add = |condition: String, ids: Vec<String>| {
            let query = format!("select t.* from {} t where {condition}", name(&table));
            out.push(About { query, ids, message: message.clone(), is_main });
        };
        let mut ids = Vec::new();
        for column in &columns {
            ids.extend(stored_forms(db, &table, column, id)?);
        }
        ids.sort();
        ids.dedup();
        for condition in conditions(db, &table, &columns)? {
            add(condition, ids.clone());
        }
        // The row can name another conversation than its message, or none.
        if let Some((message, messages)) = through {
            let condition = format!(
                "t.{} in (select m.id from {} m where m.session_id = ?1){}",
                name(message),
                name(messages),
                without(&columns)
            );
            add(condition, stored_forms(db, messages, "session_id", id)?);
        }
    }
    Ok(out)
}

/// The id, and all other ways in which this column stores it with its accents and
/// marks. SQLite compares only bytes.
pub fn stored_forms(db: &Connection, table: &str, column: &str, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut out = vec![id.to_owned()];
    if !id.is_ascii() {
        let (column, table) = (name(column), name(table));
        let query = format!("select distinct t.{column} from {table} t where t.{column} glob '*[^ -~]*'");
        let mut stmt = db.prepare_cached(&query)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if let ValueRef::Text(other) = row.get_ref(0)?
                && let Ok(other) = std::str::from_utf8(other)
                && other != id
                && is_same_id(other, id)
            {
                out.push(other.to_owned());
            }
        }
    }
    Ok(out)
}

fn is_same_id(one: &str, two: &str) -> bool {
    one == two || !two.is_ascii() && one.nfc().eq(two.nfc())
}

fn name(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Conditions that together give the rows once that name the conversation `?1` in any
/// of these columns. All columns without an index are compared in one scan.
fn conditions(db: &Connection, table: &str, columns: &[String]) -> rusqlite::Result<Vec<String>> {
    let (mut out, mut sought, mut scanned) = (Vec::new(), Vec::new(), Vec::new());
    for column in columns {
        match seek(db, table, column)? {
            Some(all) => {
                out.extend(all.into_iter().map(|condition| condition + &without(&sought)));
                sought.push(column.clone());
            }
            None => scanned.push(format!("t.{} = ?1", name(column))),
        }
    }
    if !scanned.is_empty() {
        out.push(format!("({}){}", scanned.join(" or "), without(&sought)));
    }
    Ok(out)
}

/// Leaves out the rows that another query gives, because they name `?1` in these columns.
fn without(columns: &[String]) -> String {
    columns.iter().map(|c| format!(" and t.{} is not ?1", name(c))).collect()
}

/// The same for one column.
pub fn is_about(db: &Connection, table: &str, column: &str) -> rusqlite::Result<Vec<String>> {
    Ok(seek(db, table, column)?.unwrap_or_else(|| vec![format!("t.{} = ?1", name(column))]))
}

/// Conditions for one column that use an index. `None` when there is none. SQLite does not use an index by its second column
/// on its own, and the largest table can have only such an index.
fn seek(db: &Connection, table: &str, column: &str) -> rusqlite::Result<Option<Vec<String>>> {
    let own = format!("t.{} = ?1", name(column));
    let mut stmt = db.prepare_cached(
        "select group_concat(c.name, char(0)) from (select name from pragma_index_list(?1) where partial = 0) i, \
         pragma_index_info(i.name) c where c.seqno < 2 group by i.name",
    )?;
    let indexes: Vec<String> =
        stmt.query_map([table], |r| r.get::<_, Option<String>>(0))?.flatten().flatten().collect();
    if indexes.iter().any(|i| i.split('\0').next() == Some(column)) {
        return Ok(Some(vec![own]));
    }
    let first = indexes.iter().find_map(|i| i.split_once('\0').filter(|(_, second)| *second == column));
    let Some((first, _)) = first else { return Ok(None) };
    let query = "select \"notnull\" = 0 from pragma_table_xinfo(?1) where name = ?2";
    let can_be_null: bool = db.query_row(query, [table, first], |r| r.get(0))?;
    let (first, table) = (name(first), name(table));
    let mut out = vec![
        // The recursion jumps from one value of the first column to the next.
        format!(
            "t.{first} in (with recursive k(x) as (select min({first}) from {table} union all \
             select (select min({first}) from {table} where {first} > k.x) from k where k.x is not null) \
             select x from k where x is not null) and {own}"
        ),
    ];
    if can_be_null {
        // Joined with `or`, SQLite would read the whole table.
        out.push(format!("t.{first} is null and {own}"));
    }
    Ok(Some(out))
}

fn hear(db: &Connection, about: &About, id: &str, source: &str, ctx: &Ctx) -> rusqlite::Result<()> {
    if ctx.is_cancelled() {
        return Ok(());
    }
    let mut stmt = db.prepare_cached(&about.query)?;
    let hearer = Hearer::new(&stmt, about.message.as_deref(), about.is_main);
    for stored in &about.ids {
        let mut rows = stmt.query([stored])?;
        while let Some(row) = rows.next()? {
            if ctx.expired() || ctx.is_cancelled() {
                return Ok(());
            }
            hearer.hear(row, id, source, ctx)?;
            ctx.cancel_if_hidden(id);
        }
    }
    Ok(())
}

/// Hears the rows of a query about a conversation that they do not name. `?1` stands for `stored`.
pub fn hear_rows(
    db: &Connection,
    query: &str,
    stored: &str,
    id: &str,
    source: &str,
    ctx: &Ctx,
) -> rusqlite::Result<()> {
    let about = About { query: query.to_owned(), ids: vec![stored.to_owned()], message: None, is_main: false };
    hear(db, &about, id, source, ctx)
}

/// Owned text/blob columns of one matching row, handed to a worker thread.
struct CapturedRow {
    ids: Vec<String>,
    key: Option<String>,
    cells: Vec<(usize, bool, Vec<u8>)>,
    bytes: usize,
}

struct ScanQueueState {
    rows: VecDeque<CapturedRow>,
    bytes: usize,
    closed: bool,
    aborted: bool,
    workers: usize,
}

/// Bounded queue (by both row count and byte size) between the SQLite reader
/// thread and worker threads. Tracks live workers via [`ScanWorkerGuard`] so
/// any panicking worker immediately wakes a blocked producer and other workers
/// instead of hanging.
struct ScanQueue {
    state: Mutex<ScanQueueState>,
    not_full: Condvar,
    not_empty: Condvar,
    max_rows: usize,
    max_bytes: usize,
}

struct ScanWorkerGuard<'a>(&'a ScanQueue);

impl Drop for ScanWorkerGuard<'_> {
    fn drop(&mut self) {
        let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        s.workers = s.workers.saturating_sub(1);
        if std::thread::panicking() {
            s.aborted = true;
            self.0.not_full.notify_all();
            self.0.not_empty.notify_all();
        } else if s.workers == 0 {
            self.0.not_full.notify_all();
        }
    }
}

impl ScanQueue {
    fn new(max_rows: usize, max_bytes: usize) -> Self {
        Self {
            state: Mutex::new(ScanQueueState {
                rows: VecDeque::new(),
                bytes: 0,
                closed: false,
                aborted: false,
                workers: 0,
            }),
            not_full: Condvar::new(),
            not_empty: Condvar::new(),
            max_rows,
            max_bytes,
        }
    }

    /// Counts a worker until the guard is dropped.
    fn worker_guard(&self) -> ScanWorkerGuard<'_> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).workers += 1;
        ScanWorkerGuard(self)
    }

    /// Enqueues `row`, waiting while over the row count limit or while any row
    /// is queued/in-flight and adding `row` would exceed the byte budget.
    /// Returns `false` if any worker panicked or all workers have exited.
    fn push(&self, row: CapturedRow) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !s.aborted
            && s.workers > 0
            && (s.rows.len() >= self.max_rows || (s.bytes > 0 && s.bytes.saturating_add(row.bytes) > self.max_bytes))
        {
            s = self.not_full.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if s.aborted || s.workers == 0 {
            return false;
        }
        s.bytes = s.bytes.saturating_add(row.bytes);
        s.rows.push_back(row);
        self.not_empty.notify_one();
        true
    }

    fn pop(&self) -> Option<CapturedRow> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while s.rows.is_empty() && !s.closed && !s.aborted {
            s = self.not_empty.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        if s.aborted {
            return None;
        }
        let row = s.rows.pop_front()?;
        self.not_full.notify_one();
        Some(row)
    }

    /// Releases the byte budget for a row after the worker has dropped it.
    fn release(&self, bytes: usize) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.bytes = s.bytes.saturating_sub(bytes);
        self.not_full.notify_one();
    }

    fn close(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.closed = true;
        self.not_empty.notify_all();
    }
}

/// Closes the queue when it is dropped, also by a panic.
struct ScanDone<'a>(&'a ScanQueue);

impl Drop for ScanDone<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Runs `main` beside up to `workers` threads that do `work` with each row that it passes on.
/// When the system refuses a thread, those that run go on. Without any, `main` does the work.
fn run_scoped_scan<R>(
    queue: &ScanQueue,
    workers: usize,
    work: impl Fn(&CapturedRow) + Sync,
    main: impl FnOnce(&dyn Fn(CapturedRow) -> bool) -> R,
) -> R {
    std::thread::scope(|scope| {
        // Before the first worker, or one that waits would hold up a panic here for ever.
        let _done = ScanDone(queue);
        let work = &work;
        let mut started = 0;
        for worker_id in 0..workers {
            // Counted before the first row, and not any more when the thread is refused.
            let guard = queue.worker_guard();
            let worker = builder(worker_id).spawn_scoped(scope, move || {
                let _guard = guard;
                while let Some(captured) = queue.pop() {
                    let bytes = captured.bytes;
                    work(&captured);
                    drop(captured);
                    queue.release(bytes);
                }
            });
            if worker.is_err() {
                break;
            }
            started += 1;
        }
        main(&|captured| {
            if started > 0 {
                return queue.push(captured);
            }
            work(&captured);
            true
        })
    })
}

/// Passes on the texts in the rows of one table.
struct Hearer {
    columns: Vec<String>,
    /// The column with the key of the message that a row is about.
    key: Option<usize>,
    is_main: bool,
}

impl Hearer {
    fn new(stmt: &rusqlite::Statement, message: Option<&str>, is_main: bool) -> Self {
        let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let key = message.and_then(|m| columns.iter().position(|c| c == m));
        Self { columns, key, is_main }
    }

    fn hear_cell(
        &self,
        (i, is_value_text, raw): (usize, bool, &[u8]),
        key: Option<&str>,
        id: &str,
        source: &str,
        ctx: &Ctx,
    ) {
        if std::str::from_utf8(raw).is_ok_and(|text| is_same_id(text, id)) {
            return;
        }
        // A text can hold a NUL. Only a blob can be a picture or compressed.
        let is_text = is_value_text || std::str::from_utf8(raw).is_ok();
        let (is_binary, text) = (!is_text && raw.contains(&0), String::from_utf8_lossy(raw));
        let column = &self.columns[i];
        // Nobody knows what the missing part of a damaged record said.
        if column.ends_with("_json") && !text.is_empty() && !crate::json::is_whole(&text) {
            ctx.lose(format!("{source}:{id}"));
        }
        if is_binary {
            return;
        }
        let named;
        let spot = match key {
            Some(key) => Spot::Message(key),
            None if self.is_main && is_folder(column) => Spot::Folder,
            None if self.is_main => Spot::About,
            None => {
                named = crate::json::message_id(&text);
                named.as_deref().map_or(Spot::Aside, Spot::Message)
            }
        };
        ctx.hear_about(id, &text, spot);
    }

    fn capture(&self, row: &rusqlite::Row, ids: Vec<String>) -> rusqlite::Result<CapturedRow> {
        let key = match self.key.map(|i| row.get_ref(i)).transpose()? {
            Some(ValueRef::Text(t)) => Some(String::from_utf8_lossy(t).into_owned()),
            Some(ValueRef::Integer(i)) => Some(i.to_string()),
            _ => None,
        };
        let mut bytes = ids.iter().map(String::len).sum::<usize>() + key.as_ref().map_or(0, String::len);
        let mut cells = Vec::new();
        for i in 0..self.columns.len() {
            match row.get_ref(i)? {
                ValueRef::Text(t) => {
                    bytes = bytes.saturating_add(t.len());
                    cells.push((i, true, t.to_vec()));
                }
                ValueRef::Blob(b) => {
                    bytes = bytes.saturating_add(b.len());
                    cells.push((i, false, b.to_vec()));
                }
                _ => {}
            }
        }
        Ok(CapturedRow { ids, key, cells, bytes })
    }

    fn hear_captured(&self, captured: &CapturedRow, source: &str, ctx: &Ctx) {
        for id in &captured.ids {
            for (i, is_value_text, raw) in &captured.cells {
                self.hear_cell((*i, *is_value_text, raw), captured.key.as_deref(), id, source, ctx);
            }
        }
    }

    fn hear(&self, row: &rusqlite::Row, id: &str, source: &str, ctx: &Ctx) -> rusqlite::Result<()> {
        let key = match self.key.map(|i| row.get_ref(i)).transpose()? {
            Some(ValueRef::Text(t)) => Some(String::from_utf8_lossy(t).into_owned()),
            Some(ValueRef::Integer(i)) => Some(i.to_string()),
            _ => None,
        };
        for i in 0..self.columns.len() {
            let value = row.get_ref(i)?;
            let (ValueRef::Text(raw) | ValueRef::Blob(raw)) = value else { continue };
            self.hear_cell((i, matches!(value, ValueRef::Text(_)), raw), key.as_deref(), id, source, ctx);
        }
        Ok(())
    }
}

/// The id of another conversation in this column. One that is not a text cannot be
/// compared with the others, so nobody knows what `key` belongs to.
pub fn origin(row: &rusqlite::Row, column: usize, key: &str, ctx: &Ctx) -> Option<String> {
    match row.get_ref(column) {
        Ok(ValueRef::Null) => None,
        Ok(ValueRef::Text(id)) => Some(String::from_utf8_lossy(id).into_owned()),
        _ => {
            ctx.lose(key);
            None
        }
    }
}

/// True when every listed table has every listed column. An adapter checks this
/// first and reports an unknown version instead of a confusing SQL error.
pub fn has_columns(db: &Connection, wanted: &[(&str, &[&str])]) -> rusqlite::Result<bool> {
    for (table, columns) in wanted {
        let have = columns_of(db, table)?;
        if !columns.iter().all(|c| have.iter().any(|h| h.eq_ignore_ascii_case(c))) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Runs `change` each time after a link was followed on this thread.
#[cfg(test)]
pub(crate) fn when_a_link_is_followed(change: Option<Box<dyn FnMut()>>) {
    tests::MOVE.set(change);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::context::Env;
    use std::sync::Arc;

    thread_local! {
        static WRITE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::default();
        pub(super) static MOVE: std::cell::RefCell<Option<Box<dyn FnMut()>>> = std::cell::RefCell::default();
    }

    /// Does what a test wants each time after a link was followed.
    pub(super) fn the_link_changes() {
        MOVE.with_borrow_mut(|change| change.iter_mut().for_each(|change| change()));
    }

    /// Does once what a test wants between the stamps of a file and its snapshot.
    pub(super) fn another_program_writes() {
        if let Some(write) = WRITE.take() {
            write();
        }
    }

    /// For each database, how many readings by any thread are left before one that fails.
    static FAILS: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());

    /// The reading of this database after `later` others fails once.
    pub(crate) fn fail_once(path: &Path, later: usize) {
        FAILS.lock().unwrap().insert(path.to_owned(), later);
    }

    /// Whether that reading is still to come. It does not fail any more then.
    pub(crate) fn has_not_failed(path: &Path) -> bool {
        FAILS.lock().unwrap().remove(path).is_some()
    }

    pub(super) fn a_reading_fails(path: &Path) -> Result<(), String> {
        let mut fails = FAILS.lock().unwrap();
        match fails.get_mut(path) {
            Some(0) => {
                fails.remove(path);
                Err("failed for a test".to_owned())
            }
            Some(later) => {
                *later -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }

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

    /// A table is read in pieces, so the last row and rows far apart count too.
    #[test]
    fn many_conversations_are_heard_like_each_one_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "create table main(id text, title, a_json); create table said(id integer primary key, thread text, x, key text);
             create table keyed(thread text primary key, x) without rowid; create table other(x);
             with recursive n(i) as (select 0 union all select i + 1 from n where i < 99)
                insert into main select 'c' || i, 'plain', '{}' from n;
             with recursive n(i) as (select 0 union all select i + 1 from n where i < 4999)
                insert into said select i * 7 - 300, 'c' || (i % 100), 'text ' || i, 'k' || i from n;
             insert into said values (-9223372036854775807, 'c3', 'at Juniper Bay', 'k'), (9223372036854775807, 'c4', 'Juniper-Bay', 'k'),
                (99999999, 'c5', cast('juniper bay' as blob), 'k5'), (88888, 'c6', x'00ff', 'k6'), (77777, 'c200', 'Juniper Bay', 'k7');
             insert into keyed values ('c7', '{\"a\": \"Juniper\\u0020Bay\"}'), ('c8', 'c8');
             insert into other values ('Juniper Bay'); update main set title = 'Juniper Bay' where id = 'c9';
             update main set a_json = '{\"half' where id = 'c10';",
        )
        .unwrap();
        let owners =
            Owners { main: &[("main", "id")], columns: &["thread"], messages: &[("said", "key")], through: &[] };
        let text = "[[terms]]\nwords = [\"Juniper Bay\"]\n[[terms]]\nwords = [\"Juniper\"]\nhide = \"messages\"\n";
        let list = crate::exclude::Exclusions::load(None, Some(text), &Env::default()).unwrap();
        let mut ctx = Ctx::new(Env::default(), None).quiet(Some(Arc::new(list)));
        ctx.threads = 3;
        let ids: HashSet<String> = (0..100).map(|i| format!("c{i}")).collect();
        let (all, never) = (ctx.one(), |_: &Ctx| 100);
        assert!(listen_to_many("t", &path, &owners, &ids, &all, &never));
        let mut heard = 0;
        for id in &ids {
            let alone = ctx.one();
            listen("t", &path, &owners, Some(id), &alone);
            assert_eq!(all.heard_about(id), alone.heard_about(id), "{id}");
            assert!(alone.lost().names.iter().all(|n| all.lost().names.contains(n)));
            heard += usize::from(!alone.heard_about(id).is_empty());
        }
        assert_eq!((heard, all.lost().names.len(), all.lost().unit), (5, 1, false));
        // It ends early when none are left, and then it has told nothing.
        assert!(!listen_to_many("t", &path, &owners, &ids, &ctx.one(), &|_| 0));
        assert!(!listen_to_many("t", &path, &owners, &HashSet::new(), &ctx.one(), &never));
    }

    #[test]
    fn per_table_index_vs_scan_matches_per_id_listen_on_all_edge_cases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edge.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "create table idx_text(thread text, body text);
             create index i_idx_text on idx_text(thread);
             create table idx_text_with_blob(thread text, body text);
             create index i_idx_text_blob on idx_text_with_blob(thread);
             create table idx_twocol(kind text, thread text, body text);
             create index i_idx_twocol on idx_twocol(kind, thread);
             create table idx_int_col(thread integer, body text);
             create index i_idx_int on idx_int_col(thread);
             create table idx_real_col(thread real, body text);
             create index i_idx_real on idx_real_col(thread);
             create table idx_num_col(thread numeric, body text);
             create index i_idx_num on idx_num_col(thread);
             create table idx_blob_col(thread blob, body text);
             create table idx_undecl_col(thread, body text);
             create table idx_nocase_col(thread text collate nocase, body text);
             create index i_idx_nocase_col on idx_nocase_col(thread);
             create table idx_nocase_idx(thread text, body text);
             create index i_idx_nocase_idx on idx_nocase_idx(thread collate nocase);
             create table idx_partial(thread text, flag int, body text);
             create index i_idx_partial on idx_partial(thread) where flag = 1;
             create table idx_expr(thread text, body text);
             create index i_idx_expr on idx_expr(lower(thread));
             create table unidx_text_with_blob(thread text, body text);
             create table wr_indexed(thread text primary key, body text) without rowid;
             create table wr_scan(k1 text, k2 text, thread text, body text, primary key(k1, k2, thread)) without rowid;

             insert into idx_text values
                ('123', 'Juniper Bay'),
                (null, 'Juniper Bay'),
                ('CaseId', 'Juniper Bay'),
                ('caseid', 'plain');
             insert into idx_text_with_blob values
                ('tb1', 'Juniper Bay'),
                (cast('c_blob' as blob), 'Juniper Bay');
             insert into idx_twocol values
                ('k1', 'tw1', 'Juniper Bay'),
                (null, 'tw2', 'Juniper Bay'),
                ('k2', 'tw3', 'plain');
             insert into idx_int_col values
                (12345, 'Juniper Bay'),
                ('int_text', 'Juniper Bay');
             insert into idx_real_col values
                (100000000000000000000.0, 'Juniper Bay'),
                (9007199254740992.0, 'Juniper Bay'),
                (42.5, 'Juniper Bay');
             insert into idx_num_col values
                (7, 'Juniper Bay'),
                ('007a', 'Juniper Bay');
             insert into idx_blob_col values
                ('bl1', 'Juniper Bay'),
                (cast('bl2' as blob), 'Juniper Bay');
             insert into idx_undecl_col values
                (98765, 'Juniper Bay'),
                ('u_text', 'Juniper Bay');
             insert into idx_nocase_col values
                ('NC1', 'Juniper Bay');
             insert into idx_nocase_idx values
                ('NC2', 'Juniper Bay'),
                ('nc2', 'plain');
             insert into idx_partial values
                ('part_in', 1, 'Juniper Bay'),
                ('part_out', 0, 'Juniper Bay');
             insert into idx_expr values
                ('Expr1', 'Juniper Bay');
             insert into unidx_text_with_blob values
                ('ub1', 'Juniper Bay'),
                (cast('ub_blob' as blob), 'Juniper Bay');
             insert into wr_indexed values
                ('wri1', 'Juniper Bay'),
                ('wri2', 'plain');
             insert into wr_scan values
                ('a', 'x', 'wrs1', 'Juniper Bay'),
                ('b', 'y', 'wrs2', 'plain');",
        )
        .unwrap();

        // Verify table classification decisions explicitly.
        assert_eq!(classify_table(&db, "idx_text", "thread").unwrap(), TablePlan::Indexed);
        assert_eq!(classify_table(&db, "idx_text_with_blob", "thread").unwrap(), TablePlan::PerId);
        assert!(matches!(
            classify_table(&db, "idx_twocol", "thread").unwrap(),
            TablePlan::IndexedTwoCol { can_be_null: true, .. }
        ));
        assert_eq!(classify_table(&db, "idx_int_col", "thread").unwrap(), TablePlan::PerId);
        assert_eq!(classify_table(&db, "idx_real_col", "thread").unwrap(), TablePlan::PerId);
        assert_eq!(classify_table(&db, "idx_num_col", "thread").unwrap(), TablePlan::PerId);
        assert_eq!(classify_table(&db, "idx_blob_col", "thread").unwrap(), TablePlan::PerId);
        assert_eq!(classify_table(&db, "idx_undecl_col", "thread").unwrap(), TablePlan::PerId);
        assert_eq!(classify_table(&db, "idx_nocase_col", "thread").unwrap(), TablePlan::PerId);
        assert!(matches!(classify_table(&db, "idx_nocase_idx", "thread").unwrap(), TablePlan::Scan(_)));
        assert!(matches!(classify_table(&db, "idx_partial", "thread").unwrap(), TablePlan::Scan(_)));
        assert!(matches!(classify_table(&db, "idx_expr", "thread").unwrap(), TablePlan::Scan(_)));
        assert_eq!(classify_table(&db, "wr_indexed", "thread").unwrap(), TablePlan::Indexed);
        assert!(matches!(classify_table(&db, "wr_scan", "thread").unwrap(), TablePlan::Scan(None)));
        drop(db);

        let owners = Owners { main: &[], columns: &["thread"], messages: &[], through: &[] };
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap();
        let mut ctx = Ctx::new(Env::default(), None).quiet(Some(Arc::new(list)));
        ctx.threads = 3;
        let ids: HashSet<String> = [
            "123",
            "tb1",
            "c_blob",
            "CaseId",
            "caseid",
            "tw1",
            "tw2",
            "tw3",
            // INTEGER affinity: '12345', leading zeros '012345', spaces ' 12345 ' all match INTEGER 12345 via SQLite `=`!
            "12345",
            "012345",
            " 12345 ",
            "int_text",
            // REAL affinity: >i64::MAX loses precision to 1e20 in SQLite `=`, while 9007199254740992/9007199254740993 stay distinct!
            "100000000000000000000",
            "100000000000000000001",
            "9007199254740992",
            "9007199254740993",
            "42.5",
            "042.50",
            // NUMERIC affinity: '007' and ' 7 ' match INTEGER 7 via SQLite `=`!
            "7",
            "007",
            " 7 ",
            "007a",
            // BLOB and undeclared
            "bl1",
            "bl2",
            "98765",
            "u_text",
            // COLLATE NOCASE column: 'nc1' must match 'NC1'!
            "NC1",
            "nc1",
            "NC2",
            "nc2",
            "part_in",
            "part_out",
            "Expr1",
            "ub1",
            "ub_blob",
            "wri1",
            "wri2",
            "wrs1",
            "wrs2",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let all = ctx.one();
        assert!(listen_to_many("t", &path, &owners, &ids, &all, &|_| ids.len()));

        // Every single id must match the original per-id `listen()` byte for byte!
        for id in &ids {
            let alone = ctx.one();
            listen("t", &path, &owners, Some(id), &alone);
            assert_eq!(all.heard_about(id), alone.heard_about(id), "listen_to_many vs listen mismatch for id={id:?}");
        }
        // Spot-check ids that SQLite compares as numbers:
        for must_hear in [
            "12345",
            "012345",
            " 12345 ",
            "100000000000000000001",
            "9007199254740992",
            "007",
            " 7 ",
            "nc1",
            "tb1",
            "ub1",
        ] {
            assert!(!all.heard_about(must_hear).is_empty(), "expected hit for {must_hear:?}");
        }
    }

    #[test]
    fn normal_t3_schema_has_zero_per_id_tables() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
             create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text, created_at text, payload_json text);
             create index idx_v2_msg_thread on orchestration_v2_projection_messages(thread_id);
             create table orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text, driver text, payload_json text);
             create index idx_v2_prov_thread on orchestration_v2_projection_provider_threads(thread_id);
             create table orchestration_v2_events(event_id integer primary key, thread_id text, payload_json text);
             create index idx_v2_evt_thread on orchestration_v2_events(thread_id);
             insert into orchestration_v2_projection_threads values('t1','p1','hi',null,null,'{}');
             insert into orchestration_v2_projection_messages values('m1','t1','user','2026-01-01','{}');
             insert into orchestration_v2_events(thread_id, payload_json) values('t1','{}');",
        )
        .unwrap();
        for (table, col) in [
            ("orchestration_v2_projection_threads", "thread_id"),
            ("orchestration_v2_projection_messages", "thread_id"),
            ("orchestration_v2_projection_provider_threads", "thread_id"),
            ("orchestration_v2_events", "thread_id"),
        ] {
            let plan = classify_table(&db, table, col).unwrap();
            assert_eq!(plan, TablePlan::Indexed, "T3 table {table} fell out of fast Indexed path: {plan:?}");
        }
    }

    #[test]
    fn rows_arriving_after_cached_bounds_and_live_wal_updates_are_heard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "pragma journal_mode = WAL;
             create table unidx(id integer primary key, thread text, body text);
             create table idxed(id integer primary key, thread text, body text);
             create index i_idxed on idxed(thread);
             insert into unidx values (1, 'c1', 'plain'), (2, 'c2', 'plain');
             insert into idxed values (1, 'c1', 'plain'), (2, 'c2', 'plain');",
        )
        .unwrap();

        let owners = Owners { main: &[], columns: &["thread"], messages: &[], through: &[] };
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap();
        let mut ctx = Ctx::new(Env::default(), None).quiet(Some(Arc::new(list)));
        ctx.threads = 2;
        let ids: HashSet<String> = ["c1", "c2", "c3"].into_iter().map(str::to_owned).collect();

        // First call populates BOUNDS_CACHE with last rowid = 2.
        let first = ctx.one();
        assert!(listen_to_many("t", &path, &owners, &ids, &first, &|_| 3));
        assert!(first.heard_about("c2").is_empty());
        assert!(first.heard_about("c3").is_empty());

        // Now force the same cache entry key? Even if the WAL stamp didn't change (e.g.
        // coarse filesystem mtime), the open-ended tail (last+1..=i64::MAX) must read new rows.
        // Also simulate a row added AND a row replaced with a higher rowid while reading.
        db.execute_batch(
            "delete from unidx where id = 2;
             insert into unidx values (100, 'c2', 'Juniper Bay'), (101, 'c3', 'Juniper Bay');
             insert into idxed values (100, 'c3', 'Juniper Bay');",
        )
        .unwrap();

        // Also pin a stale BOUNDS_CACHE entry (last rowid = 2) under the current
        // file stamps to prove the open-ended tail (last + 1..=i64::MAX) reads rows
        // 100 and 101 even if a coarse filesystem timestamp caused a cache hit.
        let stale_key = (path.clone(), file_stamp(&path), file_stamp(&side_file(&path, "-wal")));
        BOUNDS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(
            stale_key,
            (
                schema_version(&db).unwrap(),
                Some(vec![
                    (
                        "unidx".into(),
                        "thread".into(),
                        TablePlan::Scan(Some(RowNumbers { name: "_rowid_", first: Some(1), last: Some(2) })),
                    ),
                    ("idxed".into(), "thread".into(), TablePlan::Indexed),
                ]),
            ),
        );

        let second = ctx.one();
        assert!(listen_to_many("t", &path, &owners, &ids, &second, &|_| 3));
        assert!(second.heard_about("c1").is_empty());
        assert!(!second.heard_about("c2").is_empty(), "replaced row in unindexed tail must be heard");
        assert!(!second.heard_about("c3").is_empty(), "new row after cached bounds must be heard");
    }

    #[test]
    fn request_cache_never_treats_unscanned_id_as_clean() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "create table unidx(id integer primary key, thread text, body text);
             insert into unidx values (1, 'c1', 'plain'), (2, 'c2', 'Juniper Bay'), (3, 'c3', 'Juniper Bay');",
        )
        .unwrap();
        drop(db);

        let owners = Owners { main: &[], columns: &["thread"], messages: &[], through: &[] };
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap();
        let mut ctx = Ctx::new(Env::default(), None).quiet(Some(Arc::new(list)));
        ctx.threads = 2;
        let cache = Arc::new(RequestCache::default());
        cache.register_wanted("t".into(), ["c1", "c2"].into_iter().map(str::to_owned).collect());
        ctx.db_cache = Some(cache);

        // Batch 1 asks for c1; scan covers {c1, c2} and caches the scan.
        let b1 = ctx.one();
        let ids1: HashSet<String> = ["c1".into()].into_iter().collect();
        assert!(listen_to_many("t", &path, &owners, &ids1, &b1, &|_| 1));
        assert!(b1.heard_about("c1").is_empty());

        // Batch 2 asks for c2 (which WAS in wanted): reuses cached scan and still hears c2.
        let b2 = ctx.one();
        let ids2: HashSet<String> = ["c2".into()].into_iter().collect();
        assert!(listen_to_many("t", &path, &owners, &ids2, &b2, &|_| 1));
        assert!(!b2.heard_about("c2").is_empty());

        // Batch 3 asks for c3 (which was NOT in wanted): MUST NOT treat c3 as clean; must rescan and hear c3.
        let b3 = ctx.one();
        let ids3: HashSet<String> = ["c3".into()].into_iter().collect();
        assert!(listen_to_many("t", &path, &owners, &ids3, &b3, &|_| 1));
        assert!(!b3.heard_about("c3").is_empty(), "unscanned id must never be treated as clean");

        // What it keeps goes with the last one that uses it.
        let kept = Arc::downgrade(ctx.db_cache.as_ref().unwrap());
        drop((ctx, b1, b2, b3));
        assert!(kept.upgrade().is_none());
    }

    #[test]
    fn a_thread_keeps_nothing_of_a_request_that_is_over() {
        let mut ctx = Ctx::new(Env::default(), None);
        ctx.db_cache = Some(Arc::default());
        let kept = Arc::downgrade(ctx.db_cache.as_ref().unwrap());
        wait_with(&ctx);
        assert!(REQUEST.with_borrow(Weak::upgrade).is_some(), "a part of the request until then");
        drop(ctx);
        assert!(kept.upgrade().is_none());
    }

    #[test]
    fn request_cache_invalidates_when_db_changes_and_caps_busy_rescans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "pragma journal_mode = WAL;
             create table unidx(id integer primary key, thread text, body text);
             insert into unidx values (1, 'c1', 'plain'), (2, 'c2', 'plain'), (3, 'c3', 'plain');",
        )
        .unwrap();

        let owners = Owners { main: &[], columns: &["thread"], messages: &[], through: &[] };
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap();
        let mut ctx = Ctx::new(Env::default(), None).quiet(Some(Arc::new(list)));
        ctx.threads = 2;
        let cache = Arc::new(RequestCache::default());
        cache.register_wanted("t".into(), ["c1", "c2", "c3"].into_iter().map(str::to_owned).collect());
        ctx.db_cache = Some(cache.clone());

        // Batch 1 scans and caches {c1, c2, c3} at stamp S1.
        let b1 = ctx.one();
        assert!(listen_to_many("t", &path, &owners, &HashSet::from(["c1".into()]), &b1, &|_| 1));
        assert!(b1.heard_about("c1").is_empty());

        // A live writer commits a secret row to c2 between batches (WAL grows -> stamp S2 != S1).
        db.execute("insert into unidx values (10, 'c2', 'Juniper Bay')", []).unwrap();
        let b2 = ctx.one();
        assert!(listen_to_many("t", &path, &owners, &HashSet::from(["c2".into()]), &b2, &|_| 1));
        assert!(!b2.heard_about("c2").is_empty(), "batch 2 must invalidate stale scan when WAL changed");

        // Another write triggers a 3rd miss (> MAX_RESCANS_PER_TABLE = 2), falling back to per-id query
        // instead of rescanning endlessly, and still hearing c3.
        db.execute("insert into unidx values (11, 'c3', 'Juniper Bay')", []).unwrap();
        let b3 = ctx.one();
        assert!(listen_to_many("t", &path, &owners, &HashSet::from(["c3".into()]), &b3, &|_| 1));
        assert!(!b3.heard_about("c3").is_empty(), "per-id fallback after rescan cap must still hear c3");
    }

    #[test]
    fn deadline_or_error_halfway_leaves_nothing_in_caches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cut.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "create table unidx(id integer primary key, thread text, body text);
             insert into unidx values (1, 'c1', 'Juniper Bay');",
        )
        .unwrap();
        drop(db);

        let owners = Owners { main: &[], columns: &["thread"], messages: &[], through: &[] };
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap());

        // 1. Already-expired deadline leaves nothing in BOUNDS_CACHE or RequestCache.
        let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
        let mut expired_ctx = Ctx::new(Env::default(), Some(past)).quiet(Some(list.clone()));
        let cache = Arc::new(RequestCache::default());
        expired_ctx.db_cache = Some(cache.clone());
        let ids = HashSet::from(["c1".to_owned()]);
        let _ = listen_to_many("t", &path, &owners, &ids, &expired_ctx, &|_| 1);
        assert!(
            cache.get_scanned(&(path.clone(), "unidx".into(), vec!["thread".into()]), &ids).is_none(),
            "expired scan must not populate RequestCache"
        );
        let bkey = (path.clone(), file_stamp(&path), file_stamp(&side_file(&path, "-wal")));
        assert!(
            !BOUNDS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&bkey),
            "expired call must not populate BOUNDS_CACHE"
        );

        // 2. Exclusive lock error leaves nothing in RequestCache or BOUNDS_CACHE.
        let locker = Connection::open(&path).unwrap();
        locker.execute_batch("begin exclusive").unwrap();
        let mut err_ctx = Ctx::new(Env::default(), None).quiet(Some(list));
        let err_cache = Arc::new(RequestCache::default());
        err_ctx.db_cache = Some(err_cache.clone());
        let _ = listen_to_many("t", &path, &owners, &ids, &err_ctx, &|_| 1);
        assert!(
            err_cache.get_scanned(&(path.clone(), "unidx".into(), vec!["thread".into()]), &ids).is_none(),
            "error scan must not populate RequestCache"
        );
        assert!(
            !BOUNDS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&bkey),
            "errored call must not populate BOUNDS_CACHE"
        );
    }

    #[test]
    fn every_row_about_a_conversation_is_found_with_an_index() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "create table a(thread, x); create table b(thread text primary key, x) without rowid;
             create table c(kind text, thread text, x); create unique index c1 on c(kind, thread, x);
             create table g(kind text not null, thread text not null, x); create index g1 on g(kind, thread);
             create table d(thread, x); create index d1 on d(thread) where x > 5; create table e(other);
             create table \"f \"\"\"(thread, x); create index f1 on \"f \"\"\"(thread, x);
             create table part(id, message_id, x); create index p1 on part(message_id);
             create table message(id primary key, session_id); create index m1 on message(session_id);
             insert into a values('1', 1), ('2', 2); insert into b values('1', 3), ('2', 4); insert into d values('1', 6);
             insert into c values('k', '1', 7), ('l', '1', 8), ('l', '2', 9), (null, '1', 10), ('', '1', 11);
             insert into \"f \"\"\" values('1', 12); insert into message values('m', '1'), ('n', '2');
             insert into g values('k', '1', 15), ('l', '1', 16), ('l', '2', 17);
             insert into part values('p', 'm', 13), ('q', 'n', 14);",
        )
        .unwrap();
        let owners =
            Owners { main: &[], columns: &["thread"], messages: &[], through: &[("part", "message_id", "message")] };
        let mut got: Vec<i64> = Vec::new();
        for about in rows_about(&db, &owners, "1").unwrap() {
            let mut stmt = db.prepare(&about.query).unwrap();
            got.extend(stmt.query_map(["1"], |r| r.get::<_, i64>("x")).unwrap().map(Result::unwrap));
            let plan = format!("explain query plan {}", about.query);
            let mut stmt = db.prepare(&plan).unwrap();
            let steps: Vec<String> = stmt.query_map(["1"], |r| r.get(3)).unwrap().map(Result::unwrap).collect();
            let scans = steps.iter().any(|s| s.starts_with("SCAN t"));
            assert_eq!(scans, about.query.contains("\"a\"") || about.query.contains("\"d\""), "{steps:?}");
        }
        got.sort();
        assert_eq!(got, [1, 3, 6, 7, 8, 10, 11, 12, 13, 15, 16]);
    }

    /// SQLite puts the log beside the file that a link leads to. What is only in the log is
    /// not seen when somebody looks for it beside the link.
    #[cfg(unix)]
    #[test]
    fn the_log_of_a_database_behind_a_link_is_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("disk")).unwrap();
        let (path, link) = (dir.path().join("disk/a.sqlite"), dir.path().join("b.sqlite"));
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "pragma journal_mode = wal; create table t(id text, x text); pragma wal_checkpoint(truncate);",
        )
        .unwrap();
        let ctx = Ctx::new(Env::default(), None);
        let owners = Owners { main: &[], columns: &["id"], messages: &[], through: &[] };
        for rows in 1..4 {
            db.execute("insert into t values('a', 'x')", []).unwrap();
            assert_eq!((count(&link), count(&path)), (Ok(rows), Ok(rows)));
            for path in [&link, &path] {
                let all = listen_and_read_many("x", path, &owners, &["a"], &ctx, |db, _| {
                    db.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
                });
                assert_eq!(all, Ok(rows));
            }
            assert!(stamps(&link).1.is_some() && stamps(&link) == stamps(&path));
        }
    }

    /// A database with one row in the file and this many more in its log.
    #[cfg(unix)]
    fn with_log(path: &Path, more: usize) -> Connection {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "pragma journal_mode = wal; create table t(id text, x text);
             insert into t values('a', 'x'); pragma wal_checkpoint(truncate);",
        )
        .unwrap();
        (0..more).for_each(|_| assert_eq!(db.execute("insert into t values('a', 'x')", []).unwrap(), 1));
        db
    }

    #[cfg(unix)]
    #[test]
    fn the_log_is_found_through_every_kind_of_link() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let _live = with_log(&at("disk/a.sqlite"), 2);
        std::fs::create_dir(at("other")).unwrap();
        symlink("disk/a.sqlite", at("relative")).unwrap();
        symlink("../relative", at("other/to-a-link")).unwrap();
        symlink("disk", at("folder")).unwrap();
        symlink(at("folder/a.sqlite"), at("through-a-folder")).unwrap();
        let ctx = Ctx::new(Env::default(), None);
        let owners = Owners { main: &[], columns: &["id"], messages: &[], through: &[] };
        let rows = |path: &Path| {
            listen_and_read_many("x", path, &owners, &["a"], &ctx, |db, _| {
                db.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
            })
        };
        for name in ["disk/a.sqlite", "relative", "other/to-a-link", "folder/a.sqlite", "through-a-folder"] {
            assert_eq!((count(&at(name)), rows(&at(name))), (Ok(3), Ok(3)), "{name}");
            assert_eq!(stamps(&at(name)), stamps(&at("disk/a.sqlite")), "{name}");
        }
        symlink("gone.sqlite", at("dangling")).unwrap();
        symlink("circle", at("circle")).unwrap();
        for name in ["dangling", "circle"] {
            assert!(count(&at(name)).is_err() && rows(&at(name)).is_err(), "{name}");
            assert_eq!(stamps(&at(name)), (None, None), "{name}");
        }
        assert!(!at("gone.sqlite").exists());
    }

    /// Another program changes the link before the snapshot, or while it is read.
    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_elsewhere_meanwhile_is_followed_again() {
        use std::os::unix::fs::symlink;
        for is_before in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (link, next) = (dir.path().join("link"), dir.path().join("next"));
            let _live = [("one", 1), ("two", 4)].map(|(name, more)| with_log(&dir.path().join(name), more));
            symlink(dir.path().join("one"), &link).unwrap();
            symlink(dir.path().join("two"), &next).unwrap();
            let at = link.clone();
            let mut change = Some(move || std::fs::rename(&next, &at).unwrap());
            if is_before && let Some(change) = change.take() {
                WRITE.set(Some(Box::new(change)));
            }
            let mut seen = Vec::new();
            let rows = in_one_transaction(&link, None, |db, _, _| {
                if let Some(change) = change.take() {
                    change();
                }
                seen.push(db.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))?);
                Ok(*seen.last().unwrap())
            });
            assert_eq!((rows, seen), (Ok(5), vec![2, 5]), "{is_before}");
        }
    }

    /// Another program changes the link right after it was followed, and removes the old file
    /// with its log, or only the log.
    #[cfg(unix)]
    #[test]
    fn a_link_is_followed_again_when_the_old_file_is_gone() {
        use std::os::unix::fs::symlink;
        for (is_whole, is_check) in [(true, true), (true, false), (false, true), (false, false)] {
            let dir = tempfile::tempdir().unwrap();
            let at = |name: &str| dir.path().join(name);
            let _live = [("one", 1), ("two", 4)].map(|(name, more)| with_log(&at(name), more));
            symlink(at("one"), at("link")).unwrap();
            symlink(at("two"), at("next")).unwrap();
            let folder = dir.path().to_owned();
            let mut is_done = false;
            MOVE.set(Some(Box::new(move || {
                if !std::mem::replace(&mut is_done, true) {
                    std::fs::rename(folder.join("next"), folder.join("link")).unwrap();
                    let gone = if is_whole { &["one", "one-wal", "one-shm"][..] } else { &["one-wal", "one-shm"] };
                    gone.iter().for_each(|name| std::fs::remove_file(folder.join(name)).unwrap());
                }
            })));
            let rows = if is_check {
                in_one_transaction(&at("link"), None, |db, _, _| {
                    db.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
                })
            } else {
                count(&at("link"))
            };
            MOVE.set(None);
            assert_eq!(rows, Ok(5), "whole file: {is_whole}, check: {is_check}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_never_rests_ends_with_an_error() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let _live = [("one", 1), ("two", 4)].map(|(name, more)| with_log(&dir.path().join(name), more));
        let link = dir.path().join("link");
        symlink(dir.path().join("one"), &link).unwrap();
        let turns = std::rc::Rc::new(std::cell::Cell::new(0));
        let (folder, turn) = (dir.path().to_owned(), turns.clone());
        MOVE.set(Some(Box::new(move || {
            turn.set(turn.get() + 1);
            let to = if turn.get() % 2 == 1 { "two" } else { "one" };
            symlink(folder.join(to), folder.join("next")).unwrap();
            std::fs::rename(folder.join("next"), folder.join("link")).unwrap();
        })));
        let endless = count(&link);
        let all = turns.replace(0);
        let late = read(&link, Some(Instant::now()), |db| db.query_row("select count(*) from t", [], |r| r.get(0)));
        MOVE.set(None);
        assert_eq!((endless, all), (Err("changed while it was being checked".into()), 100));
        assert_eq!((late.map(|n: i64| n).is_err(), turns.get()), (true, 1));
    }

    #[test]
    fn a_path_is_given_to_sqlite_by_its_bytes() {
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/a\xff b?%.db"));
        assert_eq!(uri(path, "mode=ro"), "file:/a%FF%20b%3F%25.db?mode=ro");
    }

    /// A Mac refuses such names.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_to_a_path_that_is_not_utf_8_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(std::ffi::OsStr::from_bytes(b"disk\xff"));
        let (path, link) = (folder.join("a.sqlite"), dir.path().join("link"));
        // SQLite takes such a path from this program only as bytes too.
        let first = with_log(&dir.path().join("first.sqlite"), 2);
        std::fs::create_dir(&folder).unwrap();
        for end in ["", "-wal"] {
            std::fs::copy(side_file(&dir.path().join("first.sqlite"), end), side_file(&path, end)).unwrap();
        }
        drop(first);
        std::os::unix::fs::symlink(&path, &link).unwrap();
        for path in [&link, &path] {
            assert_eq!(count(path), Ok(3));
            let checked = in_one_transaction(path, None, |db, _, _| {
                db.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
            });
            assert_eq!(checked, Ok(3));
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_name_without_an_entry_is_absent() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir(at("folder")).unwrap();
        std::fs::write(at("file"), "").unwrap();
        symlink("folder", at("to-the-folder")).unwrap();
        symlink("gone", at("nowhere")).unwrap();
        symlink("circle", at("circle")).unwrap();
        for name in ["none", "folder/none", "none/none", "to-the-folder/none"] {
            assert!(is_absent(&at(name)), "{name}");
        }
        for name in ["folder", "file", "to-the-folder", "nowhere", "circle", "nowhere/x", "circle/x", "file/x"] {
            assert!(!is_absent(&at(name)), "{name}");
        }
    }

    /// The link leads elsewhere when the check has begun. It stays with its own file, and so
    /// do the helpers that read ahead for it.
    #[cfg(unix)]
    #[test]
    fn the_helpers_read_the_file_that_is_checked() {
        let _alone = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let body = |i| if i == 137 { "contains Juniper Bay here" } else { "clean text" };
        let (path, ids, owners) = store_for_prefetch(dir.path(), body);
        let (real, link) = (path.canonicalize().unwrap(), dir.path().join("link"));
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let _other = with_log(&dir.path().join("other"), 1);
        let ids: HashSet<String> = ids.into_iter().collect();
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap());
        let mut ctx = Ctx::new(Env::default(), None).quiet(Some(list));
        ctx.threads = 4;
        let attempt = ctx.attempt();
        PREFETCH_FILES.lock().unwrap().clear();
        let mut is_first = true;
        let _ = in_one_transaction(&link, None, |db, stamp, _| {
            if !std::mem::take(&mut is_first) {
                return Ok(None);
            }
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(dir.path().join("other"), &link).unwrap();
            listen_many_on(db, stamp, "t3code", &link, &owners, &ids, &ctx, &attempt, &|_| 1)
        });
        assert_eq!(attempt.surely_hidden().len(), 1);
        let opened = PREFETCH_FILES.lock().unwrap().clone();
        assert!(!opened.is_empty() && opened.iter().all(|file| *file == real), "{opened:?}");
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
        assert_eq!(count(&path), Err("is not a SQLite database".into()));
        std::fs::write(&path, "long enough but still not a database at all").unwrap();
        assert_eq!(count(&path), Err("is not a SQLite database".into()));
    }

    /// A reading can fail at first and then work. Its code must not stand beside the next database.
    #[test]
    #[cfg(debug_assertions)]
    fn the_code_of_an_error_is_only_about_its_own_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        Connection::open(&path).unwrap().execute_batch("create table t(x); insert into t values(1)").unwrap();
        reasons::note("of another database".to_owned());
        assert_eq!(count(&path), Ok(1));
        assert_eq!(reasons::take(), None);
    }

    /// When the link changed meanwhile, a try counts for nothing. Its code must not stand beside
    /// what is said in the end.
    #[cfg(unix)]
    #[test]
    #[cfg(debug_assertions)]
    fn the_code_of_a_try_that_does_not_count_is_forgotten() {
        use std::os::unix::fs::symlink;
        let ends = [
            (1, None, "the next try failed without a code"),
            (1, Some(Instant::now()), "was not read to the end: the time limit passed"),
            (usize::MAX, None, "changed while it was being checked"),
        ];
        for (changes, deadline, why) in ends {
            let dir = tempfile::tempdir().unwrap();
            let link = dir.path().join("link");
            ["one", "two"].iter().for_each(|name| std::fs::write(dir.path().join(name), "").unwrap());
            symlink(dir.path().join("one"), &link).unwrap();
            let (folder, mut turn) = (dir.path().to_owned(), 0);
            MOVE.set(Some(Box::new(move || {
                if turn < changes {
                    turn += 1;
                    symlink(folder.join(if turn % 2 == 1 { "two" } else { "one" }), folder.join("next")).unwrap();
                    std::fs::rename(folder.join("next"), folder.join("link")).unwrap();
                }
            })));
            let mut tries = 0;
            let said = follow_link(&link, deadline, |_| -> Result<(), String> {
                tries += 1;
                if tries <= changes {
                    reasons::note("of a try that does not count".to_owned());
                }
                Err("the next try failed without a code".to_owned())
            });
            MOVE.set(None);
            assert_eq!((said, reasons::take()), (Err(why.to_owned()), None));
        }
    }

    #[test]
    fn a_config_query_can_only_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        let other = dir.path().join("b.sqlite");
        Connection::open(&path).unwrap().execute_batch("create table t(x); insert into t values(1)").unwrap();
        let before = listing(dir.path());
        let run = |q: &str| {
            read_guarded(&path, q, None, |mut rows| {
                let mut n = 0;
                while rows.next()?.is_some() {
                    n += 1;
                }
                Ok(n)
            })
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
        let error = read_guarded(&path, endless, Some(soon), |mut rows| {
            while rows.next()?.is_some() {}
            Ok(())
        })
        .unwrap_err();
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

    #[test]
    fn row_numbers_are_sought_and_not_scanned() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "create table t(id integer primary key, payload text);
             create table empty_t(id integer primary key, payload text);",
        )
        .unwrap();
        {
            let mut ins = db.prepare("insert into t(payload) values(?1)").unwrap();
            for i in 0..5000 {
                ins.execute([format!("row-{i}")]).unwrap();
            }
        }
        let explain = |sql: &str| -> Vec<String> {
            let mut stmt = db.prepare(&format!("explain query plan {sql}")).unwrap();
            stmt.query_map([], |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect()
        };
        let new_sql = row_numbers_query("t", "_rowid_");
        let new_plan = explain(&new_sql);
        assert!(
            !new_plan.iter().any(|p| p.starts_with("SCAN t"))
                && new_plan.iter().filter(|p| p.starts_with("SEARCH t")).count() == 2,
            "expected two B-tree seeks without full table scan, got: {new_plan:?}"
        );
        let bounds: (Option<i64>, Option<i64>) = db.query_row(&new_sql, [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(bounds, (Some(1), Some(5000)));

        let empty_bounds: (Option<i64>, Option<i64>) =
            db.query_row(&row_numbers_query("empty_t", "_rowid_"), [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(empty_bounds, (None, None));

        // Prove the assertion fails on the old single-SELECT min/max query.
        let old_plan = explain("select min(_rowid_), max(_rowid_) from \"t\"");
        assert!(
            old_plan.iter().any(|p| p.starts_with("SCAN t")),
            "expected old query to trigger full table SCAN, got: {old_plan:?}"
        );
    }

    #[test]
    fn error_mid_check_still_keeps_words_heard_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("damaged.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "create table aa_good(id integer primary key, thread text, body text);
             create index idx_aa on aa_good(thread);
             create table zz_bad(id integer primary key, thread text, body text);
             insert into aa_good values (1, 'c1', 'secret at Juniper Bay');
             insert into zz_bad values (1, 'c1', 'CORRUPT_MARKER_PAGE');",
        )
        .unwrap();
        let page_size = db.query_row("pragma page_size", [], |r| r.get::<_, i64>(0)).unwrap() as usize;
        drop(db);
        // Corrupt the page holding zz_bad while keeping aa_good intact.
        let mut bytes = std::fs::read(&path).unwrap();
        let pos = bytes.windows(19).rposition(|w| w == b"CORRUPT_MARKER_PAGE").unwrap();
        let page = (pos / page_size) * page_size;
        bytes[page..page + 128].fill(0xff);
        std::fs::write(&path, bytes).unwrap();

        let owners = Owners { main: &[], columns: &["thread"], messages: &[], through: &[] };
        let list = Arc::new(
            crate::exclude::Exclusions::load(None, Some("[[terms]]\nwords = [\"Juniper Bay\"]\n"), &Env::default())
                .unwrap(),
        );

        let ctx_one = Ctx::new(Env::default(), None).quiet(Some(list.clone()));
        listen("t", &path, &owners, Some("c1"), &ctx_one);
        assert!(
            ctx_one.surely_hidden().iter().any(|id| id == "c1"),
            "listen must keep words heard in healthy tables even when a later table errors"
        );

        let ctx_many = Ctx::new(Env::default(), None).quiet(Some(list));
        let _ = listen_to_many("t", &path, &owners, &HashSet::from(["c1".to_owned()]), &ctx_many, &|_| 1);
        assert!(
            ctx_many.surely_hidden().iter().any(|id| id == "c1"),
            "listen_to_many must keep words heard in healthy tables even when a later table errors"
        );
    }

    #[test]
    fn immutable_error_retries_when_file_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.sqlite");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch("pragma journal_mode = wal; create table t(x int); insert into t values(1);").unwrap();
        }
        assert!(!side_file(&path, "-wal").exists());

        let mut tries = 0usize;
        let res = in_one_transaction(&path, None, |db, _, immutable| {
            tries += 1;
            if tries == 1 {
                assert!(immutable, "closed WAL db must start in immutable mode");
                // Simulate a writer appearing mid-read and causing SQLITE_CORRUPT in immutable mode.
                let w = Connection::open(&path).unwrap();
                w.execute("insert into t values(2)", []).unwrap();
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                    None,
                ));
            }
            let n: i64 = db.query_row("select count(*) from t", [], |r| r.get(0))?;
            Ok(n)
        });
        assert_eq!(tries, 2, "immutable error after file change must retry");
        assert_eq!(res, Ok(2));

        // Also verify db::read retries an immutable error when the file changed.
        let path2 = dir.path().join("wal2.sqlite");
        {
            let db = Connection::open(&path2).unwrap();
            db.execute_batch("pragma journal_mode = wal; create table t(x int); insert into t values(1);").unwrap();
        }
        assert!(!side_file(&path2, "-wal").exists());
        let mut r_tries = 0usize;
        let res2 = read(&path2, None, |db| {
            r_tries += 1;
            if r_tries == 1 {
                let w = Connection::open(&path2).unwrap();
                w.execute("insert into t values(2)", []).unwrap();
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                    None,
                ));
            }
            db.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
        });
        assert_eq!(r_tries, 2);
        assert_eq!(res2, Ok(2));
    }

    #[test]
    fn scan_queue_wakes_producer_when_workers_panic_and_enforces_byte_budget() {
        let make = |n: usize| CapturedRow { ids: vec!["c1".into()], key: None, cells: vec![], bytes: n };

        // 1. Worker panic must wake a producer blocked on a full queue instead of hanging.
        let q = ScanQueue::new(2, 1024);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::thread::scope(|scope| {
                let (q, guard) = (&q, q.worker_guard());
                scope.spawn(move || {
                    let _g = guard;
                    let _ = q.pop();
                    panic!("simulated worker panic");
                });
                let mut stopped = false;
                for _ in 0..100 {
                    if !q.push(make(16)) {
                        stopped = true;
                        break;
                    }
                }
                q.close();
                assert!(stopped, "producer must observe worker death instead of hanging");
            });
        }));
        assert!(panicked.is_err(), "worker panic must propagate out of thread::scope");

        // 2. Byte budget: with 32 MiB limit, pushing a second 20 MiB row blocks until popped.
        let q2 = ScanQueue::new(64, 32 << 20);
        let popped = Arc::new(AtomicBool::new(false));
        let popped_w = popped.clone();
        std::thread::scope(|scope| {
            let (q2, guard) = (&q2, q2.worker_guard());
            scope.spawn(move || {
                let _g = guard;
                std::thread::sleep(Duration::from_millis(30));
                let first = q2.pop().unwrap();
                popped_w.store(true, Ordering::SeqCst);
                q2.release(first.bytes);
                let second = q2.pop().unwrap();
                q2.release(second.bytes);
            });
            assert!(q2.push(make(20 << 20)));
            assert!(q2.push(make(20 << 20)));
            assert!(popped.load(Ordering::SeqCst), "second 20 MiB row must wait until first is popped");
            q2.close();
        });

        // 3. Two workers + two 20 MiB rows: worker 1 pops row 1 and panics without calling
        // `release` while worker 2 is still alive; producer pushing row 2 must return false
        // immediately instead of hanging on the unreleased byte budget.
        let q3 = ScanQueue::new(64, 32 << 20);
        let first_taken = AtomicBool::new(false);
        let panicked2 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::thread::scope(|scope| {
                let (q3, first_taken) = (&q3, &first_taken);
                let guards = (q3.worker_guard(), q3.worker_guard());
                scope.spawn(move || {
                    let _g = guards.0;
                    let _row = q3.pop().unwrap();
                    first_taken.store(true, Ordering::SeqCst);
                    panic!("worker 1 panics before calling release");
                });
                scope.spawn(move || {
                    let _g = guards.1;
                    while !first_taken.load(Ordering::SeqCst) {
                        std::thread::yield_now();
                    }
                    // Healthy worker stays alive waiting on pop; must exit cleanly on abort.
                    let _ = q3.pop();
                });
                assert!(q3.push(make(20 << 20)));
                assert!(!q3.push(make(20 << 20)), "push must return false as soon as one worker panics");
                q3.close();
            });
        }));
        assert!(panicked2.is_err(), "worker 1 panic must propagate out of thread::scope");
    }

    /// Ends with an answer instead of waiting for ever, also when `main` panics.
    #[test]
    fn a_scan_goes_on_when_the_system_refuses_a_thread() {
        for (refused, panics) in [(None, false), (Some(0), false), (Some(2), false), (None, true), (Some(2), true)] {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                REFUSED.set(refused);
                let (queue, seen) = (ScanQueue::new(2, 1024), AtomicUsize::new(0));
                let row = |bytes| CapturedRow { ids: vec![], key: None, cells: vec![], bytes };
                let work = |row: &CapturedRow| {
                    seen.fetch_add(row.bytes, Ordering::Relaxed);
                };
                let run = || {
                    run_scoped_scan(&queue, 4, work, |pass_on| {
                        assert!((1..=50).all(|bytes| pass_on(row(bytes))));
                        assert!(!panics);
                    })
                };
                let is_done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_ok();
                let _ = tx.send((is_done, seen.into_inner()));
            });
            let done = rx.recv_timeout(Duration::from_secs(20));
            assert_eq!(done, Ok((!panics, 50 * 51 / 2)), "{refused:?}, {panics}: the scan hangs or lost a row");
        }
    }

    /// Runs itself again in a program where the system refuses every thread.
    #[test]
    fn reading_ahead_goes_on_when_the_system_refuses_a_thread() {
        const FILE: &str = "THREADGREP_TEST_READ_AHEAD";
        if let Some(file) = std::env::var_os(FILE) {
            assert!(std::thread::Builder::new().spawn(|| ()).is_err(), "the system gives a thread");
            read_ahead(Path::new(&file), &Ctx::new(Env::default(), None));
            println!("went on");
            return;
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "some pages").unwrap();
        let own = "db::tests::reading_ahead_goes_on_when_the_system_refuses_a_thread";
        // With one test at a time, the test runs without a thread of its own.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([own, "--exact", "--nocapture", "--test-threads=1"])
            .envs([(FILE, file.path().as_os_str()), ("RUST_MIN_STACK", "1125899906842624".as_ref())])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && said.contains("went on"), "{said}{}", String::from_utf8_lossy(&child.stderr));
    }

    #[test]
    fn a_table_without_an_index_hides_the_same_when_the_system_refuses_a_thread() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scan.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("create table events(thread_id text, body text)").unwrap();
        let ids: HashSet<String> = (0..40).map(|n| format!("t-{n}")).collect();
        for id in &ids {
            let body = if id.ends_with('7') { "a note on Juniper Bay" } else { "a note" };
            db.execute("insert into events values(?1, ?2)", [id.as_str(), body]).unwrap();
        }
        drop(db);
        let owners = Owners { main: &[], columns: &["thread_id"], messages: &[], through: &[] };
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap());
        for refused in [None, Some(0), Some(2)] {
            REFUSED.set(refused);
            let mut ctx = Ctx::new(Env::default(), None).quiet(Some(Arc::clone(&list)));
            ctx.threads = 4;
            let attempt = ctx.attempt();
            in_one_transaction(&path, None, |db, stamp, _| {
                listen_many_on(db, stamp, "t3code", &path, &owners, &ids, &ctx, &attempt, &|_| 1)
            })
            .unwrap();
            assert_eq!(attempt.surely_hidden().len(), 4, "{refused:?}");
        }
        REFUSED.set(None);
    }

    #[test]
    fn empty_schema_retries_and_errors_instead_of_returning_clean() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty_schema.sqlite");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch("create table t(x); drop table t; vacuum;").unwrap();
        }
        assert!(uses_wal(&path).is_ok(), "file must have a valid SQLite header");
        let res = in_one_transaction(&path, None, |_, _, _| Ok(1));
        assert!(res.is_err(), "empty sqlite_master must fail closed, got {res:?}");
    }

    #[test]
    fn inode_change_during_read_retries_and_reads_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.sqlite");
        let next = dir.path().join("next.sqlite");
        Connection::open(&path).unwrap().execute_batch("create table t(v int); insert into t values(1);").unwrap();
        Connection::open(&next).unwrap().execute_batch("create table t(v int); insert into t values(2);").unwrap();

        let mut swapped = false;
        let val: i64 = in_one_transaction(&path, None, |db, _, _| {
            let v: i64 = db.query_row("select v from t", [], |r| r.get(0))?;
            if !swapped {
                swapped = true;
                std::fs::rename(&next, &path).unwrap();
            }
            Ok(v)
        })
        .unwrap();
        assert_eq!(val, 2, "must retry after inode replacement and return the new file's value");
    }

    /// The file is replaced while it is read, so only the second read counts.
    #[test]
    fn only_the_accepted_read_can_cancel_the_check() {
        let list =
            crate::exclude::Exclusions::load(None, Some("[[terms]]\nwords = [\"Juniper Bay\"]\n"), &Env::default());
        let list = Arc::new(list.unwrap());
        let owners = Owners { main: &[("main", "id")], columns: &[], messages: &[], through: &[] };
        for ids in [&["c1"][..], &["c1", "c2"]] {
            for [first, second] in [["at Juniper Bay", "wool"], ["wool", "at Juniper Bay"], ["wool", "wool"]] {
                let dir = tempfile::tempdir().unwrap();
                let (path, next) = (dir.path().join("live.sqlite"), dir.path().join("next.sqlite"));
                for (path, title) in [(&path, first), (&next, second)] {
                    let db = Connection::open(path).unwrap();
                    db.execute_batch("create table main(id text primary key, title)").unwrap();
                    db.execute("insert into main values('c1', ?1), ('c2', 'cart')", [title]).unwrap();
                }
                let mut ctx = Ctx::new(Env::default(), None).quiet(Some(list.clone()));
                ctx.cancel = Some(Arc::default());
                let mut reads = 0;
                let read = listen_and_read_many("t", &path, &owners, ids, &ctx, |_, _| {
                    reads += 1;
                    if reads == 1 {
                        std::fs::rename(&next, &path).unwrap();
                    }
                    Ok(())
                });
                assert_eq!((read, reads), (Ok(()), 2));
                let is_hidden = second != "wool";
                let told = ctx.surely_hidden() == ["c1"];
                assert_eq!(
                    (told, ctx.is_cancelled()),
                    (is_hidden, is_hidden && ids.len() == 1),
                    "{first}, {second}, {ids:?}"
                );
            }
        }
    }

    /// A plan of older tables does not name a table that came later.
    #[test]
    fn a_plan_from_before_the_snapshot_does_not_count() {
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap());
        let owners = Owners { main: &[("main", "id")], columns: &["thread"], messages: &[], through: &[] };
        let more = "create table more(thread text, body text); insert into more values('c1', 'Juniper Bay');";
        let new = |path: &Path, sql: &str| {
            let db = Connection::open(path).unwrap();
            db.execute_batch("create table main(id text primary key); insert into main values('c1'), ('c2');").unwrap();
            db.execute_batch(sql).unwrap();
        };
        for case in ["another table", "the same stamps", "the same schema version"] {
            let dir = tempfile::tempdir().unwrap();
            let (path, next) = (dir.path().join("live.sqlite"), dir.path().join("next.sqlite"));
            new(&path, "create table wool(body text);");
            new(&next, more);
            let hidden = || {
                let ctx = Ctx::new(Env::default(), None).quiet(Some(list.clone()));
                listen_and_read_many("t", &path, &owners, &["c1", "c2"], &ctx, |_, _| Ok(())).unwrap();
                ctx.surely_hidden()
            };
            assert!(hidden().is_empty());
            let key = |(db, wal)| (path.clone(), db, wal);
            let old = BOUNDS_CACHE.lock().unwrap()[&key(stamps(&path))].clone();
            let at = path.clone();
            match case {
                "another table" => WRITE.set(Some(Box::new(move || {
                    Connection::open(at).unwrap().execute_batch(more).unwrap();
                }))),
                // The clock of the file system did not move between two changes.
                "the same stamps" => {
                    Connection::open(at).unwrap().execute_batch(more).unwrap();
                    BOUNDS_CACHE.lock().unwrap().insert(key(stamps(&path)), old);
                }
                // A copy is written over the file.
                _ => WRITE.set(Some(Box::new(move || {
                    let version = |path| schema_version(&Connection::open(path).unwrap()).unwrap();
                    assert_eq!(version(&at), version(&next));
                    std::fs::write(at, std::fs::read(next).unwrap()).unwrap();
                }))),
            }
            assert_eq!(hidden(), ["c1"], "{case}");
            assert!(WRITE.take().is_none());
        }
    }

    #[test]
    fn immutable_stamp_change_during_read_retries_and_reads_updated_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.sqlite");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch("pragma journal_mode = wal; create table t(v int); insert into t values(1);").unwrap();
        }
        assert!(!side_file(&path, "-wal").exists(), "closed WAL db should have no -wal side file");

        let mut mutated = false;
        let mut saw_immutable = false;
        let val: i64 = in_one_transaction(&path, None, |db, _, immutable| {
            let v: i64 = db.query_row("select v from t", [], |r| r.get(0))?;
            if immutable && !mutated {
                saw_immutable = true;
                mutated = true;
                let w = Connection::open(&path).unwrap();
                w.execute("update t set v = 2", []).unwrap();
            }
            Ok(v)
        })
        .unwrap();
        assert!(saw_immutable, "first attempt on closed WAL db must be immutable");
        assert_eq!(val, 2, "must retry after stamp change in immutable mode and read updated row");
    }

    #[test]
    fn prefetch_slots_cap_and_release() {
        let counter = AtomicUsize::new(0);
        let a = PrefetchSlots::acquire_from(&counter, MAX_PREFETCH_WORKERS + 4);
        assert_eq!(a.count, MAX_PREFETCH_WORKERS);
        let b = PrefetchSlots::acquire_from(&counter, 2);
        assert_eq!(b.count, 0, "prefetch cap must hold across concurrent callers");
        drop(b);
        drop(a);
        assert_eq!(counter.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn prefetch_done_guard_wakes_waiting_helpers_on_panic() {
        let total = AtomicUsize::new(0);
        let window = PrefetchWindow::new(20, &total, 1024, 4);
        let end = Instant::now() + Duration::from_secs(20);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::thread::scope(|scope| {
                let window = &window;
                scope.spawn(move || {
                    // Block 10 exceeds max_ahead_blocks (4) so this waits until main wakes it.
                    let _ = window.wait_for_slot(10, Some(end));
                });
                let _finish = PrefetchDone(window);
                std::thread::sleep(Duration::from_millis(10));
                panic!("simulated main read panic");
            });
        }));
        assert!(caught.is_err(), "panic must propagate out of scope");
        assert!(window.done.load(Ordering::Relaxed), "guard Drop must set done");
        assert!(Instant::now() < end, "waiting helper must wake on panic, not at its deadline");
    }

    #[test]
    fn prefetch_window_bounds_bytes_in_flight_with_uneven_blocks() {
        // Uneven block sizes: tiny blocks (4 KiB), medium (1 MiB), and giant blocks (12 MiB)
        // against a 4 MiB byte budget across 6 helper threads.
        let budget = 4 << 20;
        let flush = 256 << 10;
        let sizes: Vec<usize> = (0..40)
            .map(|i| match i % 5 {
                0 => 12 << 20, // giant block: 3x the whole budget
                1 => 4 << 10,  // tiny block
                2 => 1 << 20,  // medium block
                3 => 8 << 10,  // tiny block
                _ => 2 << 20,  // large block
            })
            .collect();
        let total = AtomicUsize::new(0);
        let window = PrefetchWindow::new(sizes.len(), &total, budget, PREFETCH_MAX_AHEAD_BLOCKS);
        let helper_next = AtomicUsize::new(1);

        std::thread::scope(|scope| {
            for _ in 0..MAX_PREFETCH_WORKERS {
                let (sizes, window, helper_next) = (&sizes, &window, &helper_next);
                scope.spawn(move || {
                    while !window.done.load(Ordering::Relaxed) {
                        let idx = helper_next.fetch_add(1, Ordering::Relaxed);
                        let Some(&size) = sizes.get(idx) else { break };
                        if !window.wait_for_slot(idx, None) {
                            continue;
                        }
                        let mut left = size;
                        while left > 0 {
                            let step = left.min(flush);
                            left -= step;
                            if !window.record_bytes(idx, step, None) {
                                break;
                            }
                        }
                    }
                });
            }
            let _finish = PrefetchDone(&window);
            for idx in 0..sizes.len() {
                window.advance_main(idx);
                std::thread::sleep(Duration::from_millis(2));
            }
        });

        // Each of the 6 helpers can flush at most one `flush` batch before pausing.
        let hard_ceiling = budget + MAX_PREFETCH_WORKERS * flush;
        let peak = window.peak_in_flight_bytes();
        assert!(peak > 0, "helpers must have prefetched bytes");
        assert!(
            peak <= hard_ceiling,
            "peak in-flight bytes ({peak}) exceeded budget + worker flush ceiling ({hard_ceiling})"
        );
        assert_eq!(window.in_flight_bytes(), 0, "all in-flight bytes must be freed after main passes every block");
    }

    #[test]
    #[ignore = "slow: builds ~640 MiB uneven SQLite store to verify real PREFETCH_MAX_INFLIGHT_BYTES cap"]
    fn listen_and_read_many_bounds_in_flight_bytes_on_large_uneven_store() {
        let _alone = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uneven.sqlite");
        let n_ids = 320usize; // 20 blocks of 16 IDs
        let chunk_text = "alpha bravo charlie delta echo foxtrot golf hotel ".repeat(200); // ~10 KB
        let payload = format!(r#"{{"body":"{chunk_text}"}}"#);
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "pragma journal_mode = wal;
                 pragma synchronous = off;
                 create table turn_items(item_id text primary key, thread_id text, payload_json text);
                 create index idx_ti_thread on turn_items(thread_id);",
            )
            .unwrap();
            let tx = db.unchecked_transaction().unwrap();
            let mut stmt = tx.prepare("insert into turn_items values(?1, ?2, ?3)").unwrap();
            let mut seq = 0usize;
            // Very uneven distribution: 4 giant conversations (~90 MiB each),
            // 16 medium conversations (~15 MiB each), and 300 tiny conversations (~10 KB each).
            for i in 0..n_ids {
                let id = format!("t-{i:04}");
                let rows = if matches!(i, 20 | 85 | 150 | 240) {
                    9_000 // ~90 MiB in one conversation
                } else if i % 20 == 5 {
                    1_500 // ~15 MiB
                } else {
                    1 // ~10 KB
                };
                for _ in 0..rows {
                    seq += 1;
                    stmt.execute(rusqlite::params![format!("i-{seq}"), &id, &payload]).unwrap();
                }
            }
            drop(stmt);
            tx.commit().unwrap();
        }
        let db_bytes = path.metadata().unwrap().len();
        assert!(db_bytes > (PREFETCH_MAX_INFLIGHT_BYTES as u64) * 2, "store must be > 2x budget: {db_bytes}");

        let owners = Owners { main: &[], columns: &["thread_id"], messages: &[], through: &[] };
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap());
        let owned_ids: Vec<String> = (0..n_ids).map(|i| format!("t-{i:04}")).collect();
        let ids: Vec<&str> = owned_ids.iter().map(String::as_str).collect();

        PREFETCH_LAST_PEAK_BYTES.store(0, Ordering::Relaxed);
        let mut ctx = Ctx::new(Env::default(), None).quiet(Some(list));
        ctx.threads = 7; // 6 helpers
        listen_and_read_many("t3code", &path, &owners, &ids, &ctx, |_, _| Ok(())).unwrap();

        let peak = PREFETCH_LAST_PEAK_BYTES.load(Ordering::Relaxed);
        // By design the helpers fill the budget. Each one can add one more batch before it waits,
        // and a batch ends only after the row that fills it. The rest of a row is short.
        let row = payload.len() + 256;
        let ceiling = PREFETCH_MAX_INFLIGHT_BYTES + MAX_PREFETCH_WORKERS * (PREFETCH_FLUSH_BYTES + row);
        eprintln!(
            "uneven store: db={:.1} MiB, budget={:.1} MiB, peak_in_flight={:.2} MiB, ceiling={:.2} MiB",
            db_bytes as f64 / (1024.0 * 1024.0),
            PREFETCH_MAX_INFLIGHT_BYTES as f64 / (1024.0 * 1024.0),
            peak as f64 / (1024.0 * 1024.0),
            ceiling as f64 / (1024.0 * 1024.0),
        );
        assert!(peak > 0, "prefetch helpers must have run");
        assert!(peak <= ceiling, "peak in-flight bytes ({peak}) exceeded ceiling ({ceiling})");
        assert_eq!(PREFETCH_ACTIVE.load(Ordering::Relaxed), 0);
    }

    /// The last window counts what it holds until its end, also when nobody read that far.
    #[test]
    fn all_windows_share_one_budget() {
        let total = AtomicUsize::new(0);
        let a = PrefetchWindow::new(8, &total, 100, 4);
        let b = PrefetchWindow::new(8, &total, 100, 4);
        let soon = || Some(Instant::now() + Duration::from_millis(20));
        assert!(a.record_bytes(3, 99, None) && b.wait_for_slot(1, soon()));
        assert!(!b.record_bytes(1, 1, soon()), "both together have 100 bytes");
        assert!(!b.wait_for_slot(2, soon()) && !a.wait_for_slot(4, soon()));
        a.advance_main(3);
        assert!(a.wait_for_slot(4, None) && b.wait_for_slot(2, None));
        assert_eq!(total.load(Ordering::Relaxed), 1);
        assert!(a.record_bytes(5, 7, None));
        drop(a);
        assert_eq!(total.load(Ordering::Relaxed), 1);
        drop(b);
        assert_eq!(total.load(Ordering::Relaxed), 0);
    }

    /// The system can refuse a thread at any time. The others wait for the main read then.
    #[test]
    fn a_helper_that_cannot_start_does_not_stop_the_read() {
        for refused in [0, 1, MAX_PREFETCH_WORKERS - 1] {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let (counter, total) = (AtomicUsize::new(0), AtomicUsize::new(0));
                let mut slots = PrefetchSlots::acquire_from(&counter, MAX_PREFETCH_WORKERS);
                let window = PrefetchWindow::new(20, &total, 1024, 4);
                REFUSED.set(Some(refused));
                let waits = |_| {
                    window.wait_for_slot(10, None);
                };
                let started = run_scoped_prefetch(&mut slots, MAX_PREFETCH_WORKERS, &window, waits, |n| n);
                drop(slots);
                let _ = tx.send((started, counter.load(Ordering::Relaxed)));
            });
            let done = rx.recv_timeout(Duration::from_secs(20));
            assert_eq!(done, Ok((refused, 0)), "the read hangs or ended without an answer");
        }
    }

    /// The shortest of up to three times, or the first one below the limit. Whoever waits too
    /// long does it each time, and a busy computer does not.
    fn quickest(limit: Duration, time: impl FnMut() -> Duration) -> Duration {
        let mut best = Duration::MAX;
        for took in std::iter::repeat_with(time).take(3) {
            best = best.min(took);
            if best < limit {
                break;
            }
        }
        best
    }

    /// The wait for a lock ends with the time limit, and before it when the lock is gone.
    #[test]
    fn a_locked_database_is_waited_for_only_inside_the_time_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked.sqlite");
        let other = Connection::open(&path).unwrap();
        other.execute_batch("create table t(a); insert into t values(1); begin exclusive").unwrap();
        let sql = "select count(*) from t";
        for is_check in [false, true] {
            let time = || {
                let start = Instant::now();
                let deadline = Some(start + Duration::from_millis(400));
                let result: Result<i64, String> = if is_check {
                    in_one_transaction(&path, deadline, |db, _, _| db.query_row(sql, [], |r| r.get(0)))
                } else {
                    read(&path, deadline, |db| db.query_row(sql, [], |r| r.get(0)))
                };
                assert!(result.is_err());
                start.elapsed()
            };
            let took = quickest(Duration::from_secs(3), time);
            assert!((Duration::from_millis(350)..Duration::from_secs(3)).contains(&took), "{is_check}: {took:?}");
        }
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                other.execute_batch("commit").unwrap();
            });
            assert_eq!(count(&path), Ok(1));
        });
    }

    #[test]
    fn a_request_with_a_gate_waits_for_all_locks_together() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["a", "b"].map(|name| dir.path().join(name));
        let lock = |path: &PathBuf| {
            let db = Connection::open(path).unwrap();
            db.execute_batch("create table if not exists t(a); begin exclusive").unwrap();
            db
        };
        let mut ctx = Ctx::new(crate::context::Env::default(), None);
        ctx.db_cache = Some(Arc::default());
        let (ctx, start) = (&ctx, Instant::now());
        let waited = || ctx.db_cache.as_ref().unwrap().waited(None);
        // Two threads that wait at the same time. On a busy computer, they can begin late.
        let locks = paths.each_ref().map(lock);
        std::thread::scope(|scope| {
            for path in &paths {
                scope.spawn(move || {
                    wait_with(ctx);
                    assert_eq!(read_a_little(path, None), Ok(()));
                });
            }
            std::thread::sleep(Duration::from_millis(500));
            while waited() <= Duration::from_millis(300) && start.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(locks);
        });
        let waited = waited();
        assert!(waited > Duration::from_millis(300) && waited <= start.elapsed(), "{waited:?}");
        // The first one uses up what is left, and the second one does not wait.
        let _locks = paths.each_ref().map(lock);
        wait_with(ctx);
        assert!(read_a_little(&paths[0], None).is_err());
        let time = || {
            let start = Instant::now();
            assert!(read_a_little(&paths[1], None).is_err());
            start.elapsed()
        };
        let took = quickest(Duration::from_secs(3), time);
        assert!(took < Duration::from_secs(3), "{took:?}");
        // Without a gate, each one waits for itself.
        wait_with(&Ctx::new(crate::context::Env::default(), None));
        let start = Instant::now();
        assert!(read_a_little(&paths[1], None).is_err());
        assert!(start.elapsed() > Duration::from_secs(4));
    }

    /// These tests count the helpers of the whole process.
    static HELPERS: Mutex<()> = Mutex::new(());

    /// A program that is about to write lets nobody begin to read. The check reads already.
    #[test]
    fn a_helper_that_meets_a_lock_does_not_delay_the_answer() {
        const LIMIT: Duration = Duration::from_secs(3);
        let _alone = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
        let time = quickest(LIMIT, time_beside_a_writer);
        assert!(time < LIMIT, "{time:?}");
    }

    fn time_beside_a_writer() -> Duration {
        let dir = tempfile::tempdir().unwrap();
        let body = |i| if i == 137 { "contains Juniper Bay here" } else { "clean text" };
        let (path, owned_ids, owners) = store_for_prefetch(dir.path(), body);
        let other = Connection::open(&path).unwrap();
        other.pragma_update(None, "journal_mode", "delete").unwrap();
        other.busy_timeout(Duration::from_secs(30)).unwrap();
        let mut other = Some(other);
        let ids: HashSet<String> = owned_ids.into_iter().collect();
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap());
        let mut ctx = Ctx::new(Env::default(), None).quiet(Some(list));
        ctx.threads = 4;
        let attempt = ctx.attempt();
        let mut writer = None;
        let time = in_one_transaction(&path, None, |db, stamp, _| {
            db.query_row("select count(*) from events", [], |_| Ok(()))?;
            if let Some(other) = other.take() {
                writer = Some(std::thread::spawn(move || other.execute("insert into events values('t-000', 'x')", [])));
            }
            let begins = |path| {
                let db = open(path, false).unwrap();
                db.busy_timeout(Duration::ZERO).unwrap();
                db.query_row("select 1 from events", [], |_| Ok(()))
            };
            let start = Instant::now();
            while begins(&path).is_ok() {
                assert!(start.elapsed() < Duration::from_secs(20), "the writer never waits");
                std::thread::sleep(Duration::from_millis(5));
            }
            let start = Instant::now();
            listen_many_on(db, stamp, "t3code", &path, &owners, &ids, &ctx, &attempt, &|_| 1)?;
            Ok(start.elapsed())
        })
        .unwrap();
        writer.unwrap().join().unwrap().unwrap();
        assert_eq!(attempt.surely_hidden(), ["t-137"]);
        time
    }

    /// A family of thousands would otherwise be looked at once for each conversation in it.
    #[test]
    fn each_match_is_looked_at_once() {
        let _alone = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let (path, owned_ids, owners) = store_for_prefetch(dir.path(), |_| "contains Juniper Bay here");
        let ids: HashSet<String> = owned_ids.into_iter().collect();
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap());
        for refused in [None, Some(0), Some(2)] {
            REFUSED.set(refused);
            let mut ctx = Ctx::new(Env::default(), None).quiet(Some(Arc::clone(&list)));
            ctx.threads = 4;
            let looked_at = AtomicUsize::new(0);
            let left = |part: &Ctx| {
                looked_at.fetch_add(part.surely_hidden().len(), Ordering::Relaxed);
                1
            };
            let attempt = ctx.attempt();
            in_one_transaction(&path, None, |db, stamp, _| {
                listen_many_on(db, stamp, "t3code", &path, &owners, &ids, &ctx, &attempt, &left)
            })
            .unwrap();
            assert_eq!(attempt.surely_hidden().len(), ids.len());
            assert_eq!(looked_at.into_inner(), ids.len(), "{refused:?}");
        }
        REFUSED.set(None);
    }

    /// A database that is large enough for helpers.
    fn store_for_prefetch(dir: &Path, body: impl Fn(usize) -> &'static str) -> (PathBuf, Vec<String>, Owners<'static>) {
        let path = dir.join("big.sqlite");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "pragma journal_mode = wal;
                 create table pad(b blob);
                 insert into pad values(zeroblob(68157440));
                 create table events(thread_id text, body text);
                 create index idx_events_thread on events(thread_id);",
            )
            .unwrap();
            let tx = db.unchecked_transaction().unwrap();
            for i in 0..160 {
                tx.execute("insert into events values(?1, ?2)", [&format!("t-{i:03}"), body(i)]).unwrap();
            }
            tx.commit().unwrap();
        }
        assert!(path.metadata().unwrap().len() >= PREFETCH_MIN_DB_BYTES);
        let owners = Owners { main: &[], columns: &["thread_id"], messages: &[], through: &[] };
        (path, (0..160).map(|i| format!("t-{i:03}")).collect(), owners)
    }

    #[test]
    fn listen_and_read_many_with_prefetch_matches_single_thread_and_releases_slots() {
        let _alone = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let body = |i| if i == 137 { "contains Juniper Bay here" } else { "clean text" };
        let (path, owned_ids, owners) = store_for_prefetch(dir.path(), body);
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &Env::default()).unwrap());
        let ids: Vec<&str> = owned_ids.iter().map(String::as_str).collect();

        let mut single = Ctx::new(Env::default(), None).quiet(Some(Arc::clone(&list)));
        single.threads = 1;
        listen_and_read_many("t3code", &path, &owners, &ids, &single, |_, _| Ok(())).unwrap();

        for refused in [None, Some(0), Some(1), Some(2)] {
            REFUSED.set(refused);
            let mut multi = Ctx::new(Env::default(), None).quiet(Some(Arc::clone(&list)));
            multi.threads = 4;
            listen_and_read_many("t3code", &path, &owners, &ids, &multi, |_, _| Ok(())).unwrap();

            assert_eq!(single.surely_hidden(), multi.surely_hidden(), "{refused:?}");
            assert!(multi.surely_hidden().iter().any(|s| s == "t-137"));
            assert_eq!(PREFETCH_ACTIVE.load(Ordering::Relaxed), 0, "all prefetch slots must be released on return");
            assert_eq!(PREFETCH_IN_FLIGHT.load(Ordering::Relaxed), 0);
        }
        REFUSED.set(None);
    }

    #[test]
    fn prefetch_helper_panic_does_not_fail_read_and_releases_slot_and_bytes() {
        let counter = AtomicUsize::new(0);
        let mut slots = PrefetchSlots::acquire_from(&counter, 2);
        let total = AtomicUsize::new(0);
        let window = PrefetchWindow::new(8, &total, 4 << 20, 4);
        let (tx, rx) = std::sync::mpsc::channel();

        let answer = run_scoped_prefetch(
            &mut slots,
            2,
            &window,
            |worker_id| {
                if worker_id == 0 {
                    let _guard = PrefetchBlockGuard::new(&window, 3);
                    assert!(window.record_bytes(3, 1 << 20, None));
                    let _ = tx.send(());
                    panic!("simulated prefetch helper panic");
                }
            },
            |_| {
                rx.recv_timeout(Duration::from_secs(20)).unwrap();
                // Wait for helper 0's unwind to drop its slot and block guard
                // while main is still running.
                let start = Instant::now();
                while (counter.load(Ordering::Relaxed) > 0 || window.in_flight_bytes() > 0)
                    && start.elapsed() < Duration::from_secs(20)
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert_eq!(counter.load(Ordering::Relaxed), 0, "panicked helper must release its slot promptly");
                assert_eq!(window.in_flight_bytes(), 0, "panicked helper must release its recorded bytes promptly");
                42usize
            },
        );
        drop(slots);
        assert_eq!(answer, 42);
        assert_eq!(counter.load(Ordering::Relaxed), 0);
        assert_eq!(window.in_flight_bytes(), 0);
    }

    #[test]
    fn database_replaced_by_pipe_fails_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.sqlite");
        let pipe = dir.path().join("pipe.sqlite");
        let target = dir.path().join("real.sqlite");
        let link = dir.path().join("link.sqlite");
        for p in [&path, &target] {
            let db = Connection::open(p).unwrap();
            db.execute_batch("pragma journal_mode = wal; create table t(v int); insert into t values(7);").unwrap();
        }
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        std::os::unix::fs::symlink(&target, &link).unwrap();

        // Control: symlink to a regular SQLite database works.
        assert!(uses_wal(&link).unwrap());
        let linked_val: i64 = read(&link, None, |db| db.query_row("select v from t", [], |r| r.get(0))).unwrap();
        assert_eq!(linked_val, 7);

        // Replace live database with a pipe during a read so retry hits with_direct_file / uses_wal.
        let (tx, rx) = std::sync::mpsc::channel();
        let path_bg = path.clone();
        let pipe_bg = pipe.clone();
        let handle = std::thread::spawn(move || {
            let mut swapped = false;
            let res: Result<i64, String> = in_one_transaction(&path_bg, None, |db, _, _| {
                let v: i64 = db.query_row("select v from t", [], |r| r.get(0))?;
                if !swapped {
                    swapped = true;
                    std::fs::rename(&pipe_bg, &path_bg).unwrap();
                }
                Ok(v)
            });
            let _ = tx.send(res);
        });
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(res) => {
                handle.join().unwrap();
                assert!(res.is_err(), "database replaced by a pipe must fail closed, got {res:?}");
            }
            Err(_) => {
                // Unblock the hung open() on the pipe so the test exits cleanly instead of hanging.
                let _unblock = std::fs::OpenOptions::new().write(true).open(&path);
                let _ = handle.join();
                panic!("reading a database replaced by a pipe blocked for over 20 seconds");
            }
        }
    }
}
