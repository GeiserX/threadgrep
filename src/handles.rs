//! Keeps the locks of SQLite when this program also reads a database file directly.
//!
//! POSIX drops every lock of a process on a file as soon as the process closes any handle
//! on it, and SQLite does not notice. A program that writes could then change a database
//! between the check of a conversation and the read of its text. SQLite takes care of its
//! own handles. The others must not close while a connection is open.

use nix::errno::Errno;
use nix::sys::resource::{Resource, getrlimit};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, RwLock};

/// General error returned for the whole request when file handles run out even
/// after retrying alone. It names no family. That it comes can still show that something
/// hidden matches, see `docs/security.md`.
pub const TOO_MANY_OPEN_FILES: &str = "too many files are open to check safely; ask again";

/// With this many handles waiting, those that SQLite does not need are closed. A process
/// may have only 256 files open on a Mac.
const ENOUGH: usize = 8;

/// Direct `fstat` scan bound used when the soft `RLIMIT_NOFILE` is small. Uses zero free
/// file descriptors.
const DIRECT_SCAN_CAP: i32 = 4096;

thread_local! {
    /// Set on the current thread when an `EMFILE` or `ENFILE` persisted even after
    /// draining waiting handles (confirmed via `errno` or `/dev/null`).
    static FD_EXHAUSTED: Cell<bool> = const { Cell::new(false) };
    /// Set on the current thread when SQLite reported `SQLITE_CANTOPEN` (which may
    /// be a brief descriptor shortage whose `errno` already cleared). Triggers one
    /// solo retry; if that still fails and `/dev/null` opens, it is a real DB error.
    static CANTOPEN_RETRY: Cell<bool> = const { Cell::new(false) };
}

pub fn clear_fd_exhausted() {
    FD_EXHAUSTED.set(false);
    CANTOPEN_RETRY.set(false);
}

pub fn mark_fd_exhausted_thread() {
    FD_EXHAUSTED.set(true);
    CANTOPEN_RETRY.set(true);
}

pub fn mark_cantopen_thread() {
    CANTOPEN_RETRY.set(true);
}

/// Returns `(real_fd_exhausted, should_retry)` and clears both thread-local flags.
pub fn take_fd_flags() -> (bool, bool) {
    let real = FD_EXHAUSTED.replace(false);
    let cantopen = CANTOPEN_RETRY.replace(false);
    (real, real || cantopen)
}

/// True iff either a confirmed `EMFILE`/`ENFILE` or a `SQLITE_CANTOPEN` occurred
/// on this thread (used after the first attempt to decide whether to retry alone).
pub fn take_fd_retry() -> bool {
    take_fd_flags().1
}

/// True iff a confirmed `EMFILE`/`ENFILE` occurred on this thread (used after a
/// solo retry to decide whether to fail the whole request with `TOO_MANY_OPEN_FILES`).
pub fn take_fd_exhausted() -> bool {
    take_fd_flags().0
}

pub fn is_fd_exhausted_io(e: &Error) -> bool {
    matches!(e.raw_os_error(), Some(code) if code == Errno::EMFILE as i32 || code == Errno::ENFILE as i32)
}

pub fn is_sqlite_cantopen(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(ErrorCode::CannotOpen)
}

/// True iff a SQLite error was genuinely caused by `EMFILE` or `ENFILE` (checked
/// via `errno` or `/dev/null`, never by opening the database file itself).
pub fn is_fd_exhausted_sqlite(e: &rusqlite::Error) -> bool {
    if !is_sqlite_cantopen(e) {
        return false;
    }
    if is_fd_exhausted_io(&Error::last_os_error()) {
        return true;
    }
    // SQLite's own cleanup inside `sqlite3_open_v2` can overwrite `errno`;
    // probing `/dev/null` checks whether descriptors are genuinely exhausted.
    match File::open("/dev/null") {
        Ok(f) => {
            drop(f);
            false
        }
        Err(err) => is_fd_exhausted_io(&err),
    }
}

fn soft_nofile() -> Option<u64> {
    getrlimit(Resource::RLIMIT_NOFILE).ok().map(|(soft, _)| soft)
}

/// The highest soft limit that anything here has seen. On Linux, another program can change the
/// limit of this one while it runs, and the files that are open keep their numbers. It is looked at
/// before and after SQLite opens a database. So a database has a number above it only when the
/// limit goes up and down again during that one opening.
fn highest_nofile() -> u64 {
    static HIGHEST: AtomicU64 = AtomicU64::new(0);
    let soft = soft_nofile().unwrap_or(u64::MAX);
    HIGHEST.fetch_max(soft, Ordering::Relaxed).max(soft)
}

/// Bounds worker concurrency by the free file descriptors under `RLIMIT_NOFILE`
/// so high thread counts (e.g. `search.threads = 64` at `ulimit -n 256`) or low
/// open-file limits do not exhaust descriptors.
pub fn max_workers(requested: usize) -> usize {
    let requested = requested.max(1);
    let Some(soft) = soft_nofile() else { return requested };
    if soft >= 1024 {
        return requested;
    }
    let scan = (soft as i32).min(DIRECT_SCAN_CAP);
    let mut open_now = 0u64;
    for fd in 0..scan {
        if nix::sys::stat::fstat(fd).is_ok() {
            open_now += 1;
        }
    }
    // Reserve descriptors for stdio, `WAITING`, and read-ahead helpers; each
    // worker on an active WAL database can hold ~6 descriptors transiently.
    let free = soft.saturating_sub(open_now).saturating_sub(24);
    let cap = (free / 6).max(1) as usize;
    requested.min(cap)
}

/// Immediately closes waiting `Direct` handles that SQLite no longer needs.
pub fn drain_waiting() {
    let mut all = waiting();
    if all.connections == 0 {
        all.by_inode.clear();
        all.others.clear();
        all.databases.clear();
    } else {
        all.close_unneeded();
    }
}

/// The device and the inode of a file.
type Key = (u64, u64);

fn key_of(meta: &Metadata) -> Key {
    (meta.dev(), meta.ino())
}

/// A path can name another file at any moment, so nobody can say for sure which file a
/// connection has open. Therefore the connections are counted for all files together.
#[derive(Default)]
struct Waiting {
    connections: usize,
    by_inode: HashMap<Key, Arc<File>>,
    /// Opened at the same moment as the one in `by_inode`.
    others: Vec<Arc<File>>,
    /// The databases of the shared memories in `by_inode`.
    databases: HashMap<Key, PathBuf>,
}

impl Waiting {
    /// Closes each handle on a file that SQLite does not have open. The system knows which
    /// files are open, whatever happened to their paths. When it does not tell, all stay.
    fn close_unneeded(&mut self) {
        // No connection gets a database file from here to the end.
        let _still = OPENING.write().unwrap_or_else(|e| e.into_inner());
        let own: HashSet<i32> = self.by_inode.values().chain(&self.others).map(|f| f.as_raw_fd()).collect();
        let Ok(needed) = open_files(&own) else { return };
        let databases = &self.databases;
        // SQLite opens the shared memory later than the database, so the database counts too.
        let is_needed = |key: &Key| {
            needed.contains(key)
                || databases.get(key).is_some_and(|db| db.metadata().is_ok_and(|m| needed.contains(&key_of(&m))))
        };
        self.others.retain(|f| f.metadata().map_or(true, |m| is_needed(&key_of(&m))));
        self.by_inode.retain(|key, _| is_needed(key));
        let left: HashSet<Key> = self.by_inode.keys().copied().collect();
        self.databases.retain(|key, _| left.contains(key));
    }
}

/// All open files of this process, without the handles in `own`.
///
/// Only the numbers come from `/dev/fd`. On a Mac, a look at `/dev/fd/N` can fail for an
/// open file while another program looks at its own N. And to open it makes a second
/// handle, whose close drops the locks.
fn open_files(own: &HashSet<i32>) -> Result<HashSet<Key>> {
    let mut out = HashSet::new();
    // When the soft limit was always small, scan descriptor numbers directly with `fstat`:
    // this needs zero free file descriptors and works even when `EMFILE` is active.
    let highest = highest_nofile();
    if highest <= DIRECT_SCAN_CAP as u64 {
        for number in 0..(highest as i32) {
            if own.contains(&number) {
                continue;
            }
            #[allow(clippy::unnecessary_cast)]
            match nix::sys::stat::fstat(number) {
                Ok(stat) => _ = out.insert((stat.st_dev as u64, stat.st_ino)),
                Err(Errno::EBADF) => {}
                Err(e) => return Err(e.into()),
            }
        }
        return Ok(out);
    }
    // When the system refuses the list, nobody knows which files are open: with such a limit,
    // their numbers can be above every bound. The error leaves all handles as they are.
    for entry in std::fs::read_dir("/dev/fd")? {
        let number = entry?.file_name().to_str().and_then(|n| n.parse().ok()).ok_or(ErrorKind::InvalidData)?;
        if own.contains(&number) {
            continue;
        }
        // The type of the device number is another one on a Mac.
        #[allow(clippy::unnecessary_cast)]
        match nix::sys::stat::fstat(number) {
            Ok(stat) => _ = out.insert((stat.st_dev as u64, stat.st_ino)),
            // Another thread has just closed it.
            Err(Errno::EBADF) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(out)
}

static WAITING: LazyLock<Mutex<Waiting>> = LazyLock::new(Mutex::default);
/// Read while SQLite opens a database.
static OPENING: RwLock<()> = RwLock::new(());

fn waiting() -> MutexGuard<'static, Waiting> {
    WAITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Counts one connection. It must exist until SQLite has closed the file.
pub struct Counted(());

#[cfg(test)]
thread_local! {
    /// How many files this thread can still open, and how many are refused after them. Other
    /// tests run beside this one.
    static INJECT_EMFILE: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// Test-only helper: causes the next `count` file or SQLite opens of this thread to fail with `EMFILE`.
#[cfg(test)]
pub(crate) fn inject_emfile(count: usize) {
    inject_emfile_after(0, count);
}

/// The same after `opens` more that succeed.
#[cfg(test)]
pub(crate) fn inject_emfile_after(opens: usize, count: usize) {
    INJECT_EMFILE.set((opens, count));
}

/// A part of a path, how many files with it can still be opened, and how many are refused
/// after them.
#[cfg(test)]
static INJECT_UNDER: Mutex<Vec<(String, usize, usize)>> = Mutex::new(Vec::new());

/// Test-only helper: refuses `count` openings under `path` on any thread, after `opens` more
/// that succeed. Other tests run beside this one, and they have other files.
#[cfg(test)]
pub(crate) fn inject_emfile_under(path: &Path, opens: usize, count: usize) {
    let path = path.display().to_string();
    let mut all = INJECT_UNDER.lock().unwrap();
    all.retain(|(under, ..)| *under != path);
    all.push((path, opens, count));
}

/// Ends it, and gives what is left of it.
#[cfg(test)]
pub(crate) fn injected_under(path: &Path) -> (usize, usize) {
    let path = path.display().to_string();
    let mut all = INJECT_UNDER.lock().unwrap();
    let at = all.iter().position(|(under, ..)| *under == path).unwrap();
    let (_, opens, count) = all.swap_remove(at);
    (opens, count)
}

/// `name` is a path, or the address for SQLite with that path in it.
#[cfg(test)]
fn take_injected_emfile(name: &str) -> bool {
    let (opens, count) = INJECT_EMFILE.get();
    INJECT_EMFILE.set(if opens > 0 { (opens - 1, count) } else { (0, count.saturating_sub(1)) });
    if opens == 0 && count > 0 {
        return true;
    }
    let mut all = INJECT_UNDER.lock().unwrap();
    let Some((_, opens, count)) = all.iter_mut().find(|(under, ..)| name.contains(&**under)) else { return false };
    if *opens > 0 {
        *opens -= 1;
        return false;
    }
    let is_refused = *count > 0;
    *count = count.saturating_sub(1);
    is_refused
}

/// The only way to open a file with SQLite. The count goes up first.
pub fn connect(uri: &str, flags: OpenFlags) -> rusqlite::Result<(Connection, Counted)> {
    #[cfg(test)]
    if take_injected_emfile(uri) {
        mark_fd_exhausted_thread();
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some("injected EMFILE".into()),
        ));
    }
    waiting().connections += 1;
    let counted = Counted(());
    let open = || {
        let _opening = OPENING.read().unwrap_or_else(|e| e.into_inner());
        highest_nofile();
        let opened = Connection::open_with_flags(uri, flags);
        highest_nofile();
        opened
    };
    match open() {
        Ok(conn) => Ok((conn, counted)),
        Err(e) if is_sqlite_cantopen(&e) => {
            drain_waiting();
            let second = open();
            if let Err(ref e2) = second {
                if is_fd_exhausted_sqlite(e2) {
                    mark_fd_exhausted_thread();
                } else if is_sqlite_cantopen(e2) {
                    mark_cantopen_thread();
                }
            }
            Ok((second?, counted))
        }
        Err(e) => Err(e),
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let mut all = waiting();
        all.connections -= 1;
        if all.connections == 0 {
            // They close here, before a new connection can be counted.
            all.by_inode.clear();
            all.others.clear();
            all.databases.clear();
        }
    }
}

/// A file that can be a database. While any connection is open, its handle stays open.
pub struct Direct {
    /// None only while it is dropped.
    file: Option<Arc<File>>,
    at: u64,
    may_close: bool,
    path: PathBuf,
    is_memory: bool,
}

/// Opens `path` without waiting on a pipe and refuses anything that is not a
/// regular file (following links).
fn open_regular(path: &Path) -> Result<File> {
    #[cfg(test)]
    if take_injected_emfile(&path.display().to_string()) {
        return Err(Error::from_raw_os_error(Errno::EMFILE as i32));
    }
    let file = OpenOptions::new().read(true).custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits()).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}

impl Direct {
    pub fn open(path: &Path) -> Result<Self> {
        // Before the lock, or all threads wait for each other at every file.
        let key = key_of(&path.metadata()?);
        #[cfg(test)]
        tests::another_program_acts(&tests::MOVE);
        // The file can be gone since then, and its number can belong to another file. So a hit
        // counts only if the path still leads there. This look is under the lock.
        let is_there = |_: &Arc<File>| path.metadata().is_ok_and(|m| key_of(&m) == key);
        let known = waiting().by_inode.get(&key).cloned().filter(is_there);
        #[cfg(test)]
        tests::another_program_acts(&tests::WRITE);
        let file = match known {
            Some(f) => f,
            None => match open_regular(path) {
                Ok(f) => Arc::new(f),
                Err(e) if is_fd_exhausted_io(&e) => {
                    drain_waiting();
                    match open_regular(path) {
                        Ok(f) => Arc::new(f),
                        Err(e2) => {
                            if is_fd_exhausted_io(&e2) {
                                mark_fd_exhausted_thread();
                            }
                            return Err(e2);
                        }
                    }
                }
                Err(e) => return Err(e),
            },
        };
        Ok(Self { file: Some(file), at: 0, may_close: false, path: path.to_owned(), is_memory: false })
    }

    /// Tells how the file begins. What is certainly no database, and not the shared memory
    /// of one, has no locks to lose.
    pub fn begins_with(&mut self, start: &[u8]) {
        const SHARED_MEMORY: u32 = 3_007_000;
        self.is_memory = start.first_chunk().is_some_and(|n| u32::from_ne_bytes(*n) == SHARED_MEMORY);
        self.may_close = !start.starts_with(b"SQLi") && !self.is_memory;
    }

    pub fn file(&self) -> Result<&File> {
        self.file.as_deref().ok_or_else(|| ErrorKind::NotFound.into())
    }
}

impl Read for Direct {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        #[cfg(test)]
        crate::index::tests::meanwhile("read", &self.path);
        let n = self.file()?.read_at(buf, self.at)?;
        #[cfg(test)]
        crate::index::tests::count(n);
        self.at += n as u64;
        Ok(n)
    }
}

impl Drop for Direct {
    fn drop(&mut self) {
        let Some(file) = self.file.take().filter(|_| !self.may_close) else { return };
        let mut all = waiting();
        if all.connections == 0 {
            // It closes here, before a new connection can be counted.
            drop(file);
            return;
        }
        let key = file.metadata().map(|m| key_of(&m)).ok();
        if self.is_memory
            && let Some(key) = key
            && let Ok(real) = self.path.canonicalize()
            && let Some(database) = real.as_os_str().as_bytes().strip_suffix(b"-shm")
        {
            all.databases.insert(key, OsStr::from_bytes(database).into());
        }
        match key.map(|key| all.by_inode.entry(key).or_insert_with(|| file.clone()).clone()) {
            // Before the others can close: this must not become the last one later.
            Some(kept) if Arc::ptr_eq(&kept, &file) => drop(file),
            _ => all.others.push(file),
        }
        if all.by_inode.len() + all.others.len() > ENOUGH {
            all.close_unneeded();
        }
    }
}

/// The database keeps its changes in a write-ahead log (byte 18 of the header).
pub fn uses_wal(path: &Path) -> Result<bool> {
    let mut head = Vec::with_capacity(20);
    Direct::open(path)?.take(20).read_to_end(&mut head)?;
    if head.len() < 20 {
        return Err(Error::new(ErrorKind::UnexpectedEof, "short SQLite header"));
    }
    if &head[..16] != b"SQLite format 3\0" {
        return Err(Error::new(ErrorKind::InvalidData, "not a SQLite database"));
    }
    Ok(head[18] == 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::resource::setrlimit;
    use std::io::{BufRead, BufReader, Write};
    use std::path::PathBuf;
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    type Act = std::cell::RefCell<Option<Box<dyn FnOnce()>>>;
    thread_local! {
        /// Between the look at a path and the look in the list.
        pub(super) static MOVE: Act = Act::default();
        /// Between the look in the list and the opening of the file.
        pub(super) static WRITE: Act = Act::default();
    }

    /// Does once what a test wants at this moment.
    pub(super) fn another_program_acts(now: &'static std::thread::LocalKey<Act>) {
        if let Some(act) = now.take() {
            act();
        }
    }

    /// Another program, which can tell whether this one still has its lock on a database.
    struct Other(Child, BufReader<ChildStdout>);

    impl Other {
        fn new(path: &Path) -> Self {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "handles::tests::the_other_program", "--nocapture"])
                .env("THREADGREP_LOCKED_DB", path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let out = BufReader::new(child.stdout.take().unwrap());
            Self(child, out)
        }

        /// True when this other program could change what our connection reads.
        fn may_write(&mut self) -> bool {
            writeln!(self.0.stdin.as_mut().unwrap()).unwrap();
            let mut line = String::new();
            while !line.contains("may write") {
                line.clear();
                assert_ne!(self.1.read_line(&mut line).unwrap(), 0, "the other program has stopped");
            }
            line.contains("yes")
        }
    }

    impl Drop for Other {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// No test of its own: `Other` starts it as another program.
    #[test]
    fn the_other_program() {
        let Some(path) = std::env::var_os("THREADGREP_LOCKED_DB") else { return };
        let db = Connection::open(path).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        let mode: String = db.query_row("pragma journal_mode", [], |r| r.get(0)).unwrap();
        for _ in std::io::stdin().lines().map_while(Result::ok) {
            let may_write = if mode == "wal" {
                // The log can start again only when nobody reads it.
                db.query_row("pragma wal_checkpoint(truncate)", [], |r| r.get::<_, i64>(0)).is_ok_and(|busy| busy == 0)
            } else {
                db.execute_batch("begin exclusive; rollback;").is_ok()
            };
            println!("\nmay write: {}", if may_write { "yes" } else { "no" });
        }
    }

    fn make(path: &Path, mode: &str) {
        let db = Connection::open(path).unwrap();
        db.execute_batch(&format!("pragma journal_mode = {mode}; create table t(a); insert into t values('{mode}');"))
            .unwrap();
    }

    /// A connection of this program in the middle of a read.
    fn reading(path: &Path) -> crate::db::GuardedConn {
        let db = crate::db::open(path, false).unwrap();
        db.execute_batch("begin deferred").unwrap();
        let _: i64 = db.query_row("select count(*) from t", [], |r| r.get(0)).unwrap();
        db
    }

    fn look_at(path: &Path) {
        drop(Direct::open(path));
    }

    fn read_as_text(path: &Path) {
        let guard = crate::lines::Guard { deadline: None, max_unpacked: 1 << 20 };
        crate::lines::open(path, guard).unwrap().read_to_end(&mut Vec::new()).unwrap();
    }

    #[test]
    fn a_look_at_the_file_leaves_the_lock_of_a_connection() {
        for mode in ["delete", "wal"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.sqlite");
            make(&path, mode);
            // This keeps the log there.
            let writer = Connection::open(&path).unwrap();
            writer.execute("insert into t values('more')", []).unwrap();
            let mut other = Other::new(&path);
            assert!(other.may_write(), "{mode}: nobody reads");
            writer.execute("insert into t values('more')", []).unwrap();
            let db = reading(&path);
            assert!(!other.may_write(), "{mode}: somebody reads");
            let memory = PathBuf::from(format!("{}-shm", path.display()));
            for round in 0..2 {
                read_as_text(&path);
                assert!(!other.may_write(), "{mode} {round}: after it was read as text");
                assert_eq!(uses_wal(&path).unwrap(), mode == "wal");
                assert!(!other.may_write(), "{mode} {round}: after the look at the header");
                crate::db::read_ahead(&path, &crate::context::Ctx::new(crate::context::Env::default(), None));
                assert!(!other.may_write(), "{mode} {round}: after the read-ahead");
                if mode == "wal" {
                    read_as_text(&memory);
                    assert!(!other.may_write(), "{mode} {round}: after its shared memory was read as text");
                }
            }
            // The check itself can fail: this is what a direct handle does.
            drop(File::open(if mode == "wal" { &memory } else { &path }).unwrap());
            assert!(other.may_write(), "{mode}: the lock is lost");
            drop(db);
        }
    }

    /// Two databases that take turns at the same path, until `during` says so or the time is over.
    fn swapped(most: Duration, during: impl FnOnce(&Path, &Path, &AtomicBool)) {
        let dir = tempfile::tempdir().unwrap();
        let [a, b, path] = ["a", "b", "live"].map(|name| dir.path().join(name));
        make(&a, "delete");
        make(&b, "delete");
        std::fs::hard_link(&a, &path).unwrap();
        let is_over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let end = Instant::now() + most;
                let is_on = || Instant::now() < end && !is_over.load(Ordering::Relaxed);
                let next = dir.path().join("next");
                for from in [&b, &a].into_iter().cycle().take_while(|_| is_on()) {
                    std::fs::hard_link(from, &next).unwrap();
                    std::fs::rename(&next, &path).unwrap();
                    std::thread::sleep(Duration::from_micros(200));
                }
                is_over.store(true, Ordering::Relaxed);
            });
            during(&b, &path, &is_over);
        });
    }

    #[test]
    fn a_look_at_a_file_that_is_replaced_leaves_the_lock_of_the_new_one() {
        swapped(Duration::from_secs(3), |b, path, is_over| {
            let mut other = Other::new(b);
            let db = reading(b);
            look_at(b);
            let mut lost = 0;
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        while !is_over.load(Ordering::Relaxed) {
                            look_at(path);
                            if waiting().others.len() >= 16 {
                                is_over.store(true, Ordering::Relaxed);
                            }
                        }
                    });
                }
                while !is_over.load(Ordering::Relaxed) {
                    lost += usize::from(other.may_write());
                }
            });
            assert_eq!(lost, 0, "the lock was lost");
            // The others can be done before the first look above. A lost lock does not come back.
            assert!(!other.may_write(), "the lock was lost");
            drop(db);
        });
    }

    /// The same at the only moment that matters, for a file whose handle is kept already.
    #[test]
    fn a_second_handle_on_a_kept_file_does_not_close() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = ["a", "b"].map(|name| dir.path().join(name));
        make(&a, "delete");
        make(&b, "delete");
        let mut other = Other::new(&b);
        let db = reading(&b);
        look_at(&b);
        let (from, to) = (b.clone(), a.clone());
        WRITE.set(Some(Box::new(move || {
            std::fs::remove_file(&to).unwrap();
            std::fs::hard_link(from, to).unwrap();
        })));
        look_at(&a);
        assert!(WRITE.take().is_none());
        assert!(!other.may_write(), "the lock was lost");
        drop(db);
    }

    #[test]
    fn a_kept_file_is_not_read_for_a_path_that_leads_to_another_one_now() {
        let dir = tempfile::tempdir().unwrap();
        let [path, other] = ["a", "b"].map(|name| dir.path().join(name));
        make(&path, "delete");
        std::fs::write(&other, "another file").unwrap();
        let db = reading(&path);
        look_at(&path);
        let to = path.clone();
        MOVE.set(Some(Box::new(move || std::fs::rename(other, to).unwrap())));
        let mut text = Vec::new();
        Direct::open(&path).unwrap().read_to_end(&mut text).unwrap();
        assert!(MOVE.take().is_none());
        assert_eq!(text, b"another file");
        drop(db);
    }

    #[test]
    fn a_connection_to_a_file_that_was_replaced_while_it_opened_keeps_its_lock() {
        swapped(Duration::from_secs(30), |b, path, is_over| {
            let mut other = Other::new(b);
            let (mut lost, mut looks) = (0, 0);
            let start = Instant::now();
            while !is_over.load(Ordering::Relaxed) {
                // A busy computer needs longer for this number.
                if looks >= 10 && start.elapsed() >= Duration::from_secs(3) {
                    is_over.store(true, Ordering::Relaxed);
                }
                let Ok(db) = crate::db::open(path, false) else { continue };
                let read = db.execute_batch("begin deferred; select * from t;");
                if read.is_ok() && !other.may_write() {
                    // It has the second file open.
                    look_at(b);
                    looks += 1;
                    lost += usize::from(other.may_write());
                }
            }
            assert!(looks >= 10, "only {looks} looks prove nothing");
            assert_eq!(lost, 0, "of {looks}, the lock was lost");
        });
    }

    /// Other programs look at the same numbers in `/dev/fd` all the time, as two requests at
    /// the same time do. The lock stays, however often the waiting handles are looked through.
    #[test]
    fn other_programs_that_list_their_files_do_not_cost_a_lock() {
        const NAME: &str = "handles::tests::other_programs_that_list_their_files_do_not_cost_a_lock";
        if std::env::var_os("THREADGREP_LISTS").is_some() {
            // The fault needs the same numbers to be open in both programs.
            let _open: Vec<File> = (0..24).map(|_| File::open("/dev/null").unwrap()).collect();
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(20) {
                for number in 0..24 {
                    let _ = std::fs::metadata(format!("/dev/fd/{number}"));
                }
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        make(&path("held"), "delete");
        let many: Vec<_> = (0..3 * ENOUGH).map(|i| path(&i.to_string())).collect();
        many.iter().for_each(|file| make(file, "delete"));
        let mut other = Other::new(&path("held"));
        let db = reading(&path("held"));
        look_at(&path("held"));
        let mut programs: Vec<Child> = (0..4)
            .map(|_| {
                let mut program = Command::new(std::env::current_exe().unwrap());
                program.args(["--exact", NAME]).env("THREADGREP_LISTS", "1").stdout(Stdio::null()).spawn().unwrap()
            })
            .collect();
        let (start, mut looks) = (Instant::now(), 0);
        let mut is_lost = false;
        while !is_lost && start.elapsed() < Duration::from_secs(3) {
            many.iter().for_each(|file| look_at(file));
            looks += many.len();
            is_lost = other.may_write();
        }
        for program in &mut programs {
            let _ = program.kill();
            let _ = program.wait();
        }
        assert!(!is_lost, "the lock was lost after {looks} looks");
        drop(db);
    }

    /// True in a program of its own that runs only this test, with this soft limit. The test starts
    /// it here and ends when that one has ended. Whether it could run is always in the output.
    fn is_alone(name: &str, limit: u64) -> bool {
        let (_, hard) = getrlimit(Resource::RLIMIT_NOFILE).unwrap();
        if std::env::var_os("THREADGREP_ALONE").is_some() {
            setrlimit(Resource::RLIMIT_NOFILE, limit, hard).unwrap();
            return true;
        }
        let end = if hard < limit {
            format!("SKIPPED: it needs {limit} open files, and the hard limit is {hard}")
        } else {
            let mut program = Command::new(std::env::current_exe().unwrap());
            let run = program.args(["--exact", name, "--nocapture"]).env("THREADGREP_ALONE", "1").output().unwrap();
            let said = String::from_utf8_lossy(&run.stdout);
            assert!(run.status.success(), "{said}{}", String::from_utf8_lossy(&run.stderr));
            assert!(said.contains("1 passed"), "{said}");
            format!("ran with a limit of {limit} open files")
        };
        // The tests keep what `println!` says to themselves when they pass.
        writeln!(std::io::stderr(), "{name}: {end}").unwrap();
        false
    }

    /// Another program can lower the limit of this one below the number of an open database.
    #[test]
    fn a_limit_that_gets_lower_costs_no_lock() {
        if !is_alone("handles::tests::a_limit_that_gets_lower_costs_no_lock", 256) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        make(&path, "delete");
        let mut other = Other::new(&path);
        let many: Vec<File> = (0..100).map(|_| File::open("/dev/null").unwrap()).collect();
        let db = reading(&path);
        look_at(&path);
        assert!(!other.may_write(), "the control: somebody reads");
        let (_, hard) = getrlimit(Resource::RLIMIT_NOFILE).unwrap();
        setrlimit(Resource::RLIMIT_NOFILE, 64, hard).unwrap();
        assert!(File::open("/dev/null").is_err(), "the control: every number below the limit is in use");
        drain_waiting();
        assert!(!other.may_write(), "the lock is lost");
        drop((db, many));
    }

    /// With a high limit, the numbers of the open files are not known when the system refuses
    /// to list them. The database can then be behind those that were looked at.
    #[test]
    fn a_list_of_open_files_that_is_not_whole_costs_no_lock() {
        const NAME: &str = "handles::tests::a_list_of_open_files_that_is_not_whole_costs_no_lock";
        let limit = DIRECT_SCAN_CAP as u64 + 200;
        if !is_alone(NAME, limit) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sqlite");
        make(&path, "delete");
        let mut other = Other::new(&path);
        let many: Vec<File> = (0..DIRECT_SCAN_CAP).map(|_| File::open("/dev/null").unwrap()).collect();
        let db = reading(&path);
        look_at(&path);
        assert!(!other.may_write(), "the control: somebody reads");
        let rest: Vec<File> = std::iter::from_fn(|| File::open("/dev/null").ok()).collect();
        assert!(std::fs::read_dir("/dev/fd").is_err(), "the control: the system refuses the list");
        drain_waiting();
        drop(rest);
        assert!(!other.may_write(), "the lock is lost");
        drop((db, many));
    }

    /// Only what SQLite has open stays, however many files are read.
    #[test]
    fn handles_that_sqlite_does_not_need_are_closed() {
        let is_kept = |path: &Path| waiting().by_inode.contains_key(&key_of(&path.metadata().unwrap()));
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let open = path("open");
        make(&open, "wal");
        let writer = Connection::open(&open).unwrap();
        writer.execute("insert into t values('more')", []).unwrap();
        let mut other = Other::new(&open);
        assert!(other.may_write());
        writer.execute("insert into t values('more')", []).unwrap();
        // Only the other program has the memory open, and it is read before our connection
        // opens it.
        drop(writer);
        let db = crate::db::open(&open, false).unwrap();
        let memory = path("open-shm");
        // A copy has the memory of no open database.
        std::fs::copy(&memory, path("copy-shm")).unwrap();
        make(&path("copy"), "delete");
        for file in [&open, &memory, &path("copy"), &path("copy-shm")] {
            read_as_text(file);
        }
        let many: Vec<_> = (0..3 * ENOUGH).map(|i| path(&format!("{i}"))).collect();
        for file in &many {
            make(file, "delete");
            read_as_text(file);
        }
        assert!(is_kept(&memory), "the connection can still open the memory");
        db.execute_batch("begin deferred").unwrap();
        let _: i64 = db.query_row("select count(*) from t", [], |r| r.get(0)).unwrap();
        assert!(!other.may_write(), "somebody reads");
        for file in many.iter().chain([&open, &memory]) {
            read_as_text(file);
            assert!(!other.may_write(), "{}: the lock was lost", file.display());
        }
        assert!(is_kept(&open) && is_kept(&memory));
        assert!(!is_kept(&path("copy")) && !is_kept(&path("copy-shm")));
        let left = many.iter().filter(|file| is_kept(file)).count();
        assert!(left <= ENOUGH, "{left} handles are left");
        drop(db);
    }
}
