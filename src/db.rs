//! Opens somebody else's SQLite database without changing it.

use crate::context::Ctx;
use crate::exclude::{Spot, is_folder};
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Fewer conversations than this are read one by one.
const FEW: usize = 32;
/// A table is read in about this many pieces, several at the same time.
const PIECES: i64 = 128;

fn side_file(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// The database keeps its changes in a write-ahead log (byte 18 of the header).
fn uses_wal(path: &Path) -> std::io::Result<bool> {
    let mut head = [0u8; 20];
    File::open(path)?.read_exact(&mut head)?;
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

fn open(path: &Path, immutable: bool) -> Result<Connection, String> {
    let uri = uri(path, immutable).ok_or("the path is not UTF-8")?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(uri, flags).map_err(explain)?;
    db.busy_timeout(Duration::from_secs(5)).map_err(explain)?;
    db.pragma_update(None, "query_only", true).map_err(explain)?;
    // Sorting must not write to a folder that a variable names.
    db.pragma_update(None, "temp_store", "memory").map_err(explain)?;
    db.set_prepared_statement_cache_capacity(200);
    Ok(db)
}

thread_local! {
    /// The last connection of this thread. A database with a large schema takes
    /// longer to open than to ask about one conversation.
    static LAST: RefCell<Option<(PathBuf, Connection)>> = const { RefCell::new(None) };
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
    let wal = uses_wal(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::UnexpectedEof => "not a SQLite database".to_owned(),
        _ => format!("cannot be read: {}", e.kind()),
    })?;
    let log = side_file(path, "-wal");
    let mut run = |immutable: bool| -> Result<T, String> {
        // One that takes the file for unchanging must not outlive this call.
        let kept = LAST.take().filter(|(of, _)| !immutable && of == path);
        let mut db = kept.map_or_else(|| open(path, immutable), |(_, db)| Ok(db))?;
        let late = deadline.map(|deadline| move || Instant::now() >= deadline);
        db.progress_handler(10_000, late).map_err(explain)?;
        let out = read(&mut db).map_err(explain)?;
        if !immutable {
            LAST.set(Some((path.to_owned(), db)));
        }
        Ok(out)
    };
    if wal && !log.exists() {
        let result = run(true);
        if !log.exists() {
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
        let mut own: Vec<usize> = Vec::new();
        read(path, ctx.deadline, |db| {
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
        })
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
    let result = read(path, deadline, |db| {
        guard(db)?;
        let mut stmt = single(db, query)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if !each(row)? {
                break;
            }
        }
        Ok(())
    });
    // Its rules would hold for the next one too.
    LAST.set(None);
    result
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

/// Lets the exclusion list hear every text that is stored about one conversation,
/// in any table and column. It does not depend on what an adapter knows. Without
/// a list, or without an id, it does nothing.
pub fn listen(source: &str, path: &Path, owners: &Owners, id: Option<&str>, ctx: &Ctx) {
    let Some(id) = id.filter(|_| ctx.checks() && !ctx.is_told) else { return };
    let result =
        read(path, ctx.deadline, |db| rows_about(db, owners)?.iter().try_for_each(|q| hear(db, q, id, source, ctx)));
    if let Err(why) = result {
        ctx.warn(source, format!("the database {why}"), Some(path));
    }
}

/// The same for many conversations at once. The rows of each one lie all over the
/// file, so for a large part of them it is much faster to read the tables from start
/// to end. `left` gets what each part told and says how many conversations still
/// matter. False when there are too few of them, or when a table does not name them:
/// then nothing is known about any of them.
pub fn listen_to_many(
    source: &str,
    path: &Path,
    owners: &Owners,
    ids: &HashSet<String>,
    ctx: &Ctx,
    left: &(dyn Fn(&Ctx) -> usize + Sync),
) -> bool {
    /// A table, its column with the id, and a range of rows.
    type Work = (String, String, Option<(i64, i64)>);
    if !ctx.checks() || ids.len() < FEW {
        return false;
    }
    // Here only SQLite can say which id a row has, so these tables are asked for each
    // conversation, like in `listen`.
    let odd = Mutex::new(HashSet::new());
    let odd = || odd.lock().unwrap_or_else(|e| e.into_inner());
    let plan = read(path, ctx.deadline, |db| {
        let (mut out, mut tails): (Vec<Work>, Vec<Work>) = Default::default();
        let mut known = 0;
        for (table, column, main) in tables_about(db, owners)? {
            let Some(column) = column else { return Ok(None) };
            // Two ids that differ can be equal for this column.
            if db.column_metadata(None, table.as_str(), column.as_str())?.1.is_none_or(|c| c != c"BINARY") {
                odd().insert(table);
                continue;
            }
            if main {
                known += db.query_row(&format!("select count(*) from {}", name(&table)), [], |r| r.get::<_, i64>(0))?;
            }
            // A table without row numbers is read in one piece.
            let ends = format!("select min(_rowid_), max(_rowid_) from {}", name(&table));
            let ends = db.query_row(&ends, [], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?)));
            match ends {
                Ok((Some(first), Some(last))) => {
                    let step = (last.saturating_sub(first) / PIECES).max(256);
                    // A row that is replaced meanwhile gets a new number, behind all others.
                    if last < i64::MAX {
                        tails.push((table.clone(), column.clone(), Some((last + 1, i64::MAX))));
                    }
                    let mut from = first;
                    loop {
                        let to = from.saturating_add(step);
                        out.push((table.clone(), column.clone(), Some((from, to.min(last)))));
                        if to >= last {
                            break;
                        }
                        from = to + 1;
                    }
                }
                Ok(_) => tails.push((table, column, Some((i64::MIN, i64::MAX)))),
                Err(_) => out.push((table, column, None)),
            }
        }
        Ok((ids.len() as i64 >= known / 8).then_some(([out, tails], known / 8)))
    });
    let (plan, few) = match plan {
        Ok(Some(plan)) => plan,
        Ok(None) => return false,
        Err(why) => {
            ctx.warn(source, format!("the database {why}"), Some(path));
            return true;
        }
    };
    let messages = |table: &str| owners.messages.iter().find(|(t, _)| *t == table).map(|(_, column)| *column);
    let is_main = |table: &str| owners.main.iter().any(|(t, _)| *t == table);
    read_ahead(path, ctx);
    let is_over = AtomicBool::new(false);
    let take = |done: Result<Ctx, String>| match done {
        Ok(part) => {
            ctx.absorb(&part, None);
            let left = left(&part);
            if left < FEW || (left as i64) < few {
                is_over.store(true, Ordering::Relaxed);
            }
        }
        Err(why) => ctx.warn(source, format!("the database {why}"), Some(path)),
    };
    let hear_piece = |(table, column, rows): &Work| {
        take(read(path, ctx.deadline, |db| {
            // `read` can start again.
            let part = ctx.one();
            let place = if rows.is_some() { " where t._rowid_ between ?1 and ?2" } else { "" };
            let mut stmt = db.prepare_cached(&format!("select t.* from {} t{place}", name(table)))?;
            let hearer = Hearer::new(&stmt, messages(table), is_main(table));
            let own = hearer.columns.iter().position(|c| c == column);
            let mut found = match rows {
                Some((from, to)) => stmt.query([from, to])?,
                None => stmt.query([])?,
            };
            while let Some(row) = found.next()? {
                if part.expired() {
                    break;
                }
                let id = match own.map(|i| row.get_ref(i)).transpose()? {
                    Some(ValueRef::Text(id)) => id,
                    Some(ValueRef::Null) => continue,
                    // The number 12345 can be equal to the text "012345".
                    _ => {
                        odd().insert(table.clone());
                        continue;
                    }
                };
                if let Some(id) = std::str::from_utf8(id).ok().filter(|id| ids.contains(*id)) {
                    hearer.hear(row, id, source, &part)?;
                }
            }
            Ok(part)
        }));
    };
    for pieces in &plan {
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..ctx.threads.min(pieces.len()).max(1) {
                scope.spawn(|| {
                    while !is_over.load(Ordering::Relaxed)
                        && let Some(piece) = pieces.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        hear_piece(piece);
                    }
                });
            }
        });
    }
    let odd = std::mem::take(&mut *odd());
    if !odd.is_empty() && !is_over.load(Ordering::Relaxed) {
        take(read(path, ctx.deadline, |db| {
            let part = ctx.one();
            for about in rows_about(db, owners)?.iter().filter(|about| odd.contains(&about.table)) {
                ids.iter().try_for_each(|id| hear(db, about, id, source, &part))?;
            }
            Ok(part)
        }));
    }
    !is_over.into_inner()
}

/// SQLite asks for a page of a few KB at a time, and the pages of a table lie all over
/// the file. Read before in large pieces, they are in the memory of the system. This
/// is only for speed, so an error here is none.
fn read_ahead(path: &Path, ctx: &Ctx) {
    const PIECE: usize = 4 << 20;
    let Ok(file) = File::open(path) else { return };
    // Closing it would end the locks that SQLite holds on the same file.
    let file = std::mem::ManuallyDrop::new(file);
    let next = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for _ in 0..ctx.threads.max(1) {
            scope.spawn(|| {
                let mut piece = vec![0; PIECE];
                while !ctx.expired()
                    && file.read_at(&mut piece, next.fetch_add(PIECE as u64, Ordering::Relaxed)).is_ok_and(|n| n > 0)
                {
                }
            });
        }
    });
}

/// How to read what one table has about a conversation.
struct About {
    table: String,
    query: String,
    /// The column with the key of the message that a row is about.
    message: Option<String>,
    /// A row describes the conversation as a whole.
    is_main: bool,
}

/// Every table that says to which conversation its rows belong, with the column that
/// does, and whether it has one row for each. `None` when another table must tell.
fn tables_about(db: &Connection, owners: &Owners) -> rusqlite::Result<Vec<(String, Option<String>, bool)>> {
    let mut stmt = db.prepare_cached("select name from sqlite_master where type = 'table' and name not like 'sqlite!_%' escape '!' and sql not like 'create virtual%'")?;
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
        if own.is_some() || through.is_some_and(|(.., messages)| tables.iter().any(|t| t == messages)) {
            out.push((table.clone(), own.map(str::to_owned), main.is_some()));
        }
    }
    Ok(out)
}

/// Queries that together give every row about the conversation `?1`.
fn rows_about(db: &Connection, owners: &Owners) -> rusqlite::Result<Vec<About>> {
    let mut out = Vec::new();
    for (table, own, is_main) in &tables_about(db, owners)? {
        let through = owners.through.iter().find(|(t, ..)| t == table);
        let queries = match (own, through) {
            (Some(column), _) => is_about(db, table, column)?
                .iter()
                .map(|condition| format!("select t.* from {} t where {condition}", name(table)))
                .collect(),
            (None, Some((_, message, messages))) => vec![format!(
                "select t.* from {} m cross join {} t on t.{} = m.id where m.session_id = ?1",
                name(messages),
                name(table),
                name(message)
            )],
            (None, None) => continue,
        };
        let message = owners.messages.iter().find(|(t, _)| t == table).map(|(_, column)| (*column).to_owned());
        out.extend(queries.into_iter().map(|query| About {
            table: table.clone(),
            query,
            message: message.clone(),
            is_main: *is_main,
        }));
    }
    Ok(out)
}

fn name(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Conditions that together give the rows of the conversation `?1` once. They use
/// an index when there is one. SQLite does not use an index by its second column
/// on its own, and the largest table can have only such an index.
pub fn is_about(db: &Connection, table: &str, column: &str) -> rusqlite::Result<Vec<String>> {
    let own = format!("t.{} = ?1", name(column));
    let mut stmt = db.prepare_cached(
        "select group_concat(c.name, char(0)) from (select name from pragma_index_list(?1) where partial = 0) i, \
         pragma_index_info(i.name) c where c.seqno < 2 group by i.name",
    )?;
    let indexes: Vec<String> =
        stmt.query_map([table], |r| r.get::<_, Option<String>>(0))?.flatten().flatten().collect();
    if indexes.iter().any(|i| i.split('\0').next() == Some(column)) {
        return Ok(vec![own]);
    }
    let first = indexes.iter().find_map(|i| i.split_once('\0').filter(|(_, second)| *second == column));
    let Some((first, _)) = first else { return Ok(vec![own]) };
    let query = "select \"notnull\" = 0 from pragma_table_info(?1) where name = ?2";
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
    Ok(out)
}

fn hear(db: &Connection, about: &About, id: &str, source: &str, ctx: &Ctx) -> rusqlite::Result<()> {
    let mut stmt = db.prepare_cached(&about.query)?;
    let hearer = Hearer::new(&stmt, about.message.as_deref(), about.is_main);
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        if ctx.expired() {
            return Ok(());
        }
        hearer.hear(row, id, source, ctx)?;
    }
    Ok(())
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

    fn hear(&self, row: &rusqlite::Row, id: &str, source: &str, ctx: &Ctx) -> rusqlite::Result<()> {
        let key = match self.key.map(|i| row.get_ref(i)).transpose()? {
            Some(ValueRef::Text(t)) => Some(String::from_utf8_lossy(t).into_owned()),
            Some(ValueRef::Integer(i)) => Some(i.to_string()),
            _ => None,
        };
        for (i, column) in self.columns.iter().enumerate() {
            let value = row.get_ref(i)?;
            let (ValueRef::Text(text) | ValueRef::Blob(text)) = value else { continue };
            if text == id.as_bytes() {
                continue;
            }
            // A text can hold a NUL. Only a blob can be a picture or compressed.
            let is_text = matches!(value, ValueRef::Text(_)) || std::str::from_utf8(text).is_ok();
            let (is_binary, text) = (!is_text && text.contains(&0), String::from_utf8_lossy(text));
            // Nobody knows what the missing part of a damaged record said.
            if column.ends_with("_json") && !text.is_empty() && !crate::json::is_whole(&text) {
                ctx.lose(format!("{source}:{id}"));
            }
            if is_binary {
                continue;
            }
            let named;
            let spot = match &key {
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
        let mut stmt = db.prepare_cached("select name from pragma_table_info(?1)")?;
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
    use crate::context::Env;
    use std::sync::Arc;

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
        // It ends early when hardly any is left, and then it has told nothing.
        assert!(!listen_to_many("t", &path, &owners, &ids, &ctx.one(), &|_| 0));
        let few = ids.into_iter().take(FEW - 1).collect();
        assert!(!listen_to_many("t", &path, &owners, &few, &ctx.one(), &never));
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
        for about in rows_about(&db, &owners).unwrap() {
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
