//! Keeps the locks of SQLite when this program also reads a database file directly.
//!
//! POSIX drops every lock of a process on a file as soon as the process closes any handle
//! on it, and SQLite does not notice. A program that writes could then change a database
//! between the check of a conversation and the read of its text. SQLite takes care of its
//! own handles. The others must not close while a connection is open.

use rusqlite::{Connection, OpenFlags};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, RwLock};

/// With this many handles waiting, those that SQLite does not need are closed. A process
/// may have only 256 files open on a Mac.
const ENOUGH: usize = 8;

/// A path can name another file at any moment, so nobody can say for sure which file a
/// connection has open. Therefore the connections are counted for all files together.
#[derive(Default)]
struct Waiting {
    connections: usize,
    by_inode: HashMap<(u64, u64), Arc<File>>,
    /// Opened at the same moment as the one in `by_inode`.
    others: Vec<Arc<File>>,
    /// The databases of the shared memories in `by_inode`.
    databases: HashMap<u64, PathBuf>,
}

impl Waiting {
    /// Closes each handle on a file that SQLite does not have open. The system knows which
    /// files are open, whatever happened to their paths. When it does not tell, all stay.
    fn close_unneeded(&mut self) {
        // No connection gets a database file from here to the end.
        let _still = OPENING.write().unwrap_or_else(|e| e.into_inner());
        let own: HashSet<i32> = self.by_inode.values().chain(&self.others).map(|f| f.as_raw_fd()).collect();
        let Ok(needed) = open_inodes(&own) else { return };
        let databases = &self.databases;
        // SQLite opens the shared memory later than the database, so the database counts too.
        let is_needed = |inode: &u64| {
            needed.contains(inode)
                || databases.get(inode).is_some_and(|db| db.metadata().is_ok_and(|m| needed.contains(&m.ino())))
        };
        self.others.retain(|f| f.metadata().map_or(true, |m| is_needed(&m.ino())));
        self.by_inode.retain(|(_, inode), _| is_needed(inode));
        let left: HashSet<u64> = self.by_inode.keys().map(|(_, inode)| *inode).collect();
        self.databases.retain(|inode, _| left.contains(inode));
    }
}

/// The inodes of all open files of this process, without the handles in `own`. The number
/// of the device is not the real one on a Mac. An inode alone can only keep too much.
fn open_inodes(own: &HashSet<i32>) -> Result<HashSet<u64>> {
    let mut out = HashSet::new();
    for entry in std::fs::read_dir("/dev/fd")? {
        let entry = entry?;
        if entry.file_name().to_str().and_then(|n| n.parse().ok()).is_some_and(|n| own.contains(&n)) {
            continue;
        }
        match std::fs::metadata(entry.path()) {
            Ok(meta) => _ = out.insert(meta.ino()),
            // Another thread has just closed it.
            Err(e) if e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(nix::errno::Errno::EBADF as i32) => {}
            Err(e) => return Err(e),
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

/// The only way to open a file with SQLite. The count goes up first.
pub fn connect(uri: &str, flags: OpenFlags) -> rusqlite::Result<(Connection, Counted)> {
    waiting().connections += 1;
    let counted = Counted(());
    let _opening = OPENING.read().unwrap_or_else(|e| e.into_inner());
    Ok((Connection::open_with_flags(uri, flags)?, counted))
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

impl Direct {
    pub fn open(path: &Path) -> Result<Self> {
        let meta = path.metadata()?;
        let known = waiting().by_inode.get(&(meta.dev(), meta.ino())).cloned();
        #[cfg(test)]
        tests::another_program_writes();
        let file = known.map_or_else(|| File::open(path).map(Arc::new), Ok)?;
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
        let n = self.file()?.read_at(buf, self.at)?;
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
        let key = file.metadata().map(|m| (m.dev(), m.ino())).ok();
        if self.is_memory
            && let Some((_, inode)) = key
            && let Ok(real) = self.path.canonicalize()
            && let Some(database) = real.to_str().and_then(|p| p.strip_suffix("-shm"))
        {
            all.databases.insert(inode, database.into());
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
    use std::io::{BufRead, BufReader, Write};
    use std::path::PathBuf;
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    thread_local! {
        static WRITE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::default();
    }

    /// Does once what a test wants between the look at a path and the opening of the file.
    pub(super) fn another_program_writes() {
        if let Some(write) = WRITE.take() {
            write();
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

    /// Two databases that take turns at the same path, until `end`.
    fn swapped(during: impl FnOnce(&Path, &Path, &AtomicBool)) {
        let dir = tempfile::tempdir().unwrap();
        let [a, b, path] = ["a", "b", "live"].map(|name| dir.path().join(name));
        make(&a, "delete");
        make(&b, "delete");
        std::fs::hard_link(&a, &path).unwrap();
        let is_over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let end = Instant::now() + Duration::from_secs(3);
                let next = dir.path().join("next");
                for from in [&b, &a].into_iter().cycle().take_while(|_| Instant::now() < end) {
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
        swapped(|b, path, is_over| {
            let mut other = Other::new(b);
            let db = reading(b);
            look_at(b);
            let mut lost = 0;
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        while !is_over.load(Ordering::Relaxed) {
                            look_at(path);
                        }
                    });
                }
                while !is_over.load(Ordering::Relaxed) {
                    lost += usize::from(other.may_write());
                }
            });
            assert_eq!(lost, 0, "the lock was lost");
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
    fn a_connection_to_a_file_that_was_replaced_while_it_opened_keeps_its_lock() {
        swapped(|b, path, is_over| {
            let mut other = Other::new(b);
            let (mut lost, mut looks) = (0, 0);
            while !is_over.load(Ordering::Relaxed) {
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

    /// Only what SQLite has open stays, however many files are read.
    #[test]
    fn handles_that_sqlite_does_not_need_are_closed() {
        let is_kept = |path: &Path| {
            let meta = path.metadata().unwrap();
            waiting().by_inode.contains_key(&(meta.dev(), meta.ino()))
        };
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
