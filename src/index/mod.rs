//! An optional index that makes repeated searches faster. It is off by default.
//!
//! Almost all of a transcript is text of tools, which a search leaves out. For every
//! transcript that is one plain file, the index remembers where the other lines are.
//! The next search reads only those lines, from the transcript itself, and works on
//! them as it always does. So the index cannot change what matches.
//!
//! It holds no text, title, folder, id, query, rule or verdict: only numbers. What it
//! says about a file counts only while the file is in exactly the same state. The check
//! of what `serve` may show never uses it. The [folder](store) is this program's own.

mod lines;
mod store;

pub use lines::{Pick, Picked};
pub use store::{OWN, is_reserved};

use crate::config::Settings;
use crate::context::Ctx;
use crate::model::Conversation;
use crate::policy;
use crate::sources::{self, Adapter, Ask, Unit};
use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use store::{Folder, Stored};

/// A file that changed so short ago can change again with the same time.
const SETTLED: i128 = 2_000_000_000;

/// What tells one state of a file from another. A program can set the size and the time
/// of the last change of the content back, but not that of the last change of the entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    dev: u64,
    ino: u64,
    len: u64,
    written: i128,
    changed: i128,
}

impl State {
    pub fn new(meta: &Metadata) -> Self {
        let time = |seconds: i64, more: i64| i128::from(seconds) * 1_000_000_000 + i128::from(more);
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            written: time(meta.mtime(), meta.mtime_nsec()),
            changed: time(meta.ctime(), meta.ctime_nsec()),
        }
    }

    fn of(path: &Path) -> Option<Self> {
        Some(Self::new(&path.metadata().ok()?))
    }

    fn is_settled(&self) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128);
        now - self.changed > SETTLED && now - self.written > SETTLED
    }
}

/// The lines of one file that a search needs.
#[derive(Debug)]
pub struct Picks {
    pub state: State,
    pub lines: Vec<Pick>,
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    state: State,
    /// The length of the longest line in the whole file. With a smaller limit, a search
    /// would report that it skips this line.
    longest: u64,
    lines: Vec<Pick>,
}

pub struct Index {
    folder: Folder,
    /// Names the computer, the account and the program that wrote it.
    head: u64,
    old: Stored,
    new: Mutex<New>,
    /// The files that somebody asked for.
    seen: Mutex<HashSet<u64>>,
}

/// What a search learned. It is as large in memory as in the file, and has the same limit.
#[derive(Default)]
struct New {
    /// Each entry as it is in the file. `None` for a file that is not as the old index says.
    entries: HashMap<u64, Option<Vec<u8>>>,
    size: u64,
}

/// What there is of an index, for its owner.
pub struct Status {
    pub file: PathBuf,
    /// The number of transcripts in it, its size and when it was written, in UTC milliseconds.
    /// `None` when there is none that this program can use on this computer.
    pub holds: Option<(usize, u64, i64)>,
    /// Something else is in its place, and stays there.
    pub is_taken: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// FNV-1a.
pub fn fnv(parts: &[&[u8]]) -> u64 {
    let step = |hash: u64, b: &u8| (hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    parts.iter().fold(0xcbf2_9ce4_8422_2325, |hash, part| step(part.iter().fold(hash, step), &0xff))
}

/// Names a transcript, for an entry with the lines of what was said, and for one that has the
/// lines of the calls of tools too. The path itself is not stored.
pub fn keys(source: &str, path: &Path) -> [u64; 2] {
    let of = |more: &[&[u8]]| fnv(&[&[source.as_bytes(), path.as_os_str().as_encoded_bytes()], more].concat());
    [of(&[]), of(&[b"calls"])]
}

/// Whether the index may stand in for a part of this reading. A reading that decides what
/// may be shown never uses it, and neither does one that wants more than visible text and the
/// calls of tools.
pub fn serves(adapter: &dyn Adapter, unit: &Unit, ask: &Ask, ctx: &Ctx) -> bool {
    adapter.is_one_file()
        && unit.pack.is_none()
        && !(ask.everything() || ask.whole || ask.only_id)
        && !ctx.checks()
        && !ctx.listens()
}

impl Index {
    /// The index in this folder, which is made when it is not there. Without one that can be
    /// used, everything is read.
    pub fn open(folder: &str, settings: &Settings, ctx: &Ctx) -> Result<Self, String> {
        let folder = Folder::make(&place(folder, settings, ctx)?)?;
        folder.tidy();
        let head = store::head(&ctx.env).ok_or("this program or the home folder cannot be looked at")?;
        let old = Stored::read(&folder, head).unwrap_or_default();
        Ok(Self { folder, head, old, new: Mutex::default(), seen: Mutex::default() })
    }

    /// The same for a search, which goes on without an index.
    pub fn start(folder: &str, settings: &Settings, ctx: &Ctx) -> Option<Arc<Self>> {
        (!folder.is_empty()).then(|| Self::open(folder, settings, ctx).ok().map(Arc::new))?
    }

    /// What is there now. It makes nothing.
    pub fn status(folder: &str, settings: &Settings, ctx: &Ctx) -> Result<Status, String> {
        let path = place(folder, settings, ctx)?;
        let folder = Folder::open(&path)?;
        let holds = folder.as_ref().and_then(|folder| {
            let (size, written) = folder.about()?;
            Some((Stored::read(folder, store::head(&ctx.env)?)?.len(), size, written))
        });
        Ok(Status { file: store::file(&path), holds, is_taken: folder.is_some_and(|f| f.is_taken()) })
    }

    /// Deletes it, with what an interrupted search left of it. Tells the names of what stays
    /// in the folder, because this program did not make it.
    pub fn delete(folder: &str, settings: &Settings, ctx: &Ctx) -> Result<Vec<String>, String> {
        Folder::open(&place(folder, settings, ctx)?)?.map_or(Ok(vec![]), Folder::delete)
    }

    /// Reads one unit, and only the lines that are needed when they are known.
    pub fn read(&self, adapter: &dyn Adapter, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let [said, calls] = keys(adapter.id(), &unit.path);
        lock(&self.seen).extend([said, calls]);
        let key = if ask.hidden { calls } else { said };
        // Until something better is known about it, a file that changed is unknown.
        let forget = || [said, calls].into_iter().for_each(|key| self.remember(key, None));
        let Some(state) = State::of(&unit.path) else {
            forget();
            return adapter.read(unit, ask, ctx, sink);
        };
        #[cfg(test)]
        tests::meanwhile("state", &unit.path);
        let read = |part: &Ctx| {
            let mut found = Vec::new();
            adapter.read(unit, ask, part, &mut |c| found.push(c));
            found
        };
        // An entry with more lines than this reading needs gives the same.
        let entry = [key, calls].into_iter().find_map(|key| self.old.get(key).filter(|e| e.state == state));
        let is_short = |e: &Entry| e.longest <= ctx.max_line as u64;
        // With another limit, it can be used again.
        let stays = entry.as_ref().is_some_and(|e| !is_short(e));
        if let Some(entry) = entry.filter(is_short) {
            let part = ctx.apart(Some(Arc::new(Picks { state, lines: entry.lines })));
            let found = read(&part);
            // After any trouble, the whole file is read as if there was no index.
            if part.is_clean() && State::of(&unit.path) == Some(state) {
                ctx.take_over(&part);
                return found.into_iter().for_each(sink);
            }
        }
        if !stays {
            forget();
        }
        let part = ctx.apart(None);
        let found = read(&part);
        if !found.is_empty() && state.is_settled() && part.is_clean() && part.has_read_only(state) {
            let (lines, longest) = part.picks();
            let lines = Arc::new(Picks { state, lines });
            // It is remembered only when these lines alone give the same.
            let again = ctx.apart(Some(lines.clone()));
            let same = read(&again) == found && again.is_clean() && again.is_like(&part);
            if same && State::of(&unit.path) == Some(state) {
                drop(again);
                if let Some(Picks { lines, .. }) = Arc::into_inner(lines) {
                    self.remember(key, Some(Entry { state, longest, lines }));
                }
            }
        }
        ctx.take_over(&part);
        found.into_iter().for_each(sink);
    }

    /// What does not fit into the file any more is not kept in memory either.
    fn remember(&self, key: u64, entry: Option<Entry>) {
        let body = entry.map(|entry| store::encode(&entry));
        let mut new = lock(&self.new);
        if let Some(Some(before)) = new.entries.remove(&key) {
            new.size -= store::room_of(&before);
        }
        let body = body.filter(|body| new.size + store::room_of(body) <= store::ROOM);
        new.size += body.as_deref().map_or(0, store::room_of);
        if body.is_some() || self.old.has(key) {
            new.entries.insert(key, body);
        }
    }

    /// Something was learned, or nobody asked for a file that the index knows. That one can be gone.
    pub fn is_old(&self) -> bool {
        !lock(&self.new).entries.is_empty() || !self.old.keys().all(|key| lock(&self.seen).contains(key))
    }

    /// Writes what is known about the files in `present`. The rest is gone, so it leaves.
    pub fn save(&self, present: &HashSet<u64>, deadline: Option<Instant>) -> std::io::Result<()> {
        let new = &lock(&self.new).entries;
        if new.is_empty() && self.old.keys().all(|key| present.contains(key)) {
            return Ok(());
        }
        store::write(&self.folder, self.head, &self.old, new, present, deadline)
    }
}

/// The folder that the config names. It cannot be in one that is searched: nothing of this
/// program belongs into the folders of other tools.
fn place(folder: &str, settings: &Settings, ctx: &Ctx) -> Result<PathBuf, String> {
    let folder = ctx.env.expand(folder);
    if !folder.is_absolute() {
        return Err("it must start with / or ~".into());
    }
    let real = |path: &Path| policy::resolve(path);
    let file = store::file(&real(&folder).ok_or("nobody knows where this folder is")?);
    let home = real(&ctx.env.home).unwrap_or_default();
    let quiet = ctx.quiet(None);
    let sources = sources::configured(settings, &ctx.env);
    let mut roots: Vec<PathBuf> = sources.iter().flat_map(|s| s.roots(&quiet)).map(|(root, _)| root).collect();
    roots.extend(settings.archives.iter().filter(|a| a.host.is_none()).map(|a| ctx.env.expand(&a.path)));
    // A root can be the home folder. An index is left out there, whatever the pattern.
    let holds = |root: &PathBuf| real(root).is_some_and(|r| file.starts_with(&r) && !home.starts_with(&r));
    match roots.iter().find(|root| holds(root)) {
        Some(root) => Err(format!("it is inside of {}, which is searched", root.display())),
        None => Ok(folder),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::context::Env;
    use crate::engine::Engine;
    use crate::protocol::SearchRequest;
    use crate::serve::{Options, answer};
    use crate::sources::testing::unit_at;
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::{Config, TestRunner};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    static READ: AtomicUsize = AtomicUsize::new(0);

    type Others = Vec<(&'static str, PathBuf, Box<dyn FnOnce() + Send>)>;
    /// What another program does while this one works.
    static OTHERS: Mutex<Others> = Mutex::new(Vec::new());

    /// Does something once, when the work on this path has come to this point.
    pub fn before(point: &'static str, path: &Path, does: impl FnOnce() + Send + 'static) {
        lock(&OTHERS).push((point, path.to_owned(), Box::new(does)));
    }

    /// Gives each of two folders the name of the other one. Nothing in them changes by that.
    pub fn swap(a: &Path, b: &Path) -> impl FnOnce() + Send + 'static {
        let (a, b, aside) = (a.to_owned(), b.to_owned(), b.with_file_name("aside"));
        move || [(&a, &aside), (&b, &a), (&aside, &b)].iter().for_each(|(from, to)| std::fs::rename(from, to).unwrap())
    }

    /// Something on this path did not happen yet.
    pub fn is_waiting(path: &Path) -> bool {
        lock(&OTHERS).iter().any(|o| o.1 == path)
    }

    pub fn meanwhile(point: &str, path: &Path) {
        let at = |others: &mut Others| {
            let at = others.iter().position(|o| o.0 == point && o.1 == path)?;
            Some(others.remove(at).2)
        };
        let does = at(&mut lock(&OTHERS));
        if let Some(does) = does {
            does();
        }
    }

    /// Makes the index say that only the first of its lines in each transcript matter.
    pub fn forget_the_rest(settings: &Settings, home: &Path) {
        let ctx = Ctx::new(Env { home: home.to_owned(), ..Default::default() }, None);
        let index = Index::open(&settings.serve.index, settings, &ctx).unwrap();
        let known: HashSet<u64> = index.old.keys().copied().collect();
        assert!(!known.is_empty(), "the control: it is warm");
        for key in &known {
            let mut entry = index.old.get(*key).unwrap();
            assert!(entry.lines.len() > 1, "the control: there are more");
            entry.lines.truncate(1);
            index.remember(*key, Some(entry));
        }
        index.save(&known, None).unwrap();
    }

    /// A reader that opens its file itself. It can say which one that was.
    pub struct Teller(pub bool);

    impl Adapter for Teller {
        fn id(&self) -> &str {
            "claude"
        }
        fn label(&self) -> &str {
            "Teller"
        }
        fn default_roots(&self, _: &Env) -> Vec<PathBuf> {
            vec![]
        }
        fn files(&self) -> Vec<String> {
            vec![]
        }
        fn is_one_file(&self) -> bool {
            true
        }
        fn read(&self, unit: &Unit, _: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
            let file = std::fs::File::open(&unit.path).unwrap();
            if self.0 {
                ctx.opened(State::new(&file.metadata().unwrap()));
            }
            sink(Conversation::new("claude", "s"));
        }
    }

    /// Nobody can compare a file that a reader does not name with the one that is there.
    #[test]
    fn a_reader_that_does_not_name_its_file_teaches_nothing() {
        let home = tempfile::tempdir().unwrap();
        let home = &*home.path().canonicalize().unwrap();
        let path = home.join("s.jsonl");
        std::fs::write(&path, "{}\n").unwrap();
        std::thread::sleep(Duration::from_millis(2100));
        let settings = Settings::default();
        let ctx = Ctx::new(Env { home: home.to_owned(), ..Env::default() }, None);
        for is_named in [false, true] {
            let index = Index::open(&home.join("index").display().to_string(), &settings, &ctx).unwrap();
            let mut found = 0;
            index.read(&Teller(is_named), &unit_at(&path, home), &Ask::default(), &ctx.one(), &mut |_| found += 1);
            assert_eq!(found, 1);
            let is_known = lock(&index.new).entries.values().any(Option::is_some);
            assert_eq!(is_known, is_named);
        }
    }

    /// Counts what is read from transcripts.
    pub fn count(bytes: usize) {
        READ.fetch_add(bytes, Ordering::Relaxed);
    }

    fn talk(home: &Path, id: &str, folder: &str, said: &str) {
        let line = |kind: &str, text: &str| {
            json!({"type": kind, "cwd": folder, "sessionId": id, "message": {"role": kind, "content": text}})
                .to_string()
        };
        let tool = json!({"type": "user", "cwd": folder, "message": {"role": "user", "content":
            [{"type": "tool_result", "tool_use_id": "x", "content": "wool ".repeat(20_000)}]}});
        let mut lines = vec![line("user", said), line("assistant", "it is done")];
        lines.resize(12, tool.to_string());
        let dir = home.join(".claude/projects/p");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.jsonl")), lines.join("\n") + "\n").unwrap();
    }

    /// Runs the test with this name again in a process of its own, because other tests read too.
    /// Says whether this is that process.
    fn is_alone(name: &str) -> bool {
        const ALONE: &str = "THREADGREP_TEST_ALONE";
        if std::env::var_os(ALONE).is_some() {
            return true;
        }
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("index::tests::{name}"), "--nocapture"])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&run.stdout);
        let is_good = run.status.success() && said.contains("1 passed");
        assert!(is_good, "{said}{}", String::from_utf8_lossy(&run.stderr));
        false
    }

    /// Your own search reads the calls of tools together with the rest, for a second search.
    #[test]
    fn a_search_that_can_need_tool_calls_uses_it_too() {
        if !is_alone("a_search_that_can_need_tool_calls_uses_it_too") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        talk(home, "said", "/w/open", "a lantern in the cart");
        let call = json!({"type": "assistant", "cwd": "/w/open", "message": {"role": "assistant", "content":
            [{"type": "tool_use", "name": "Bash", "input": {"command": "cat zeppelin.toml"}}]}});
        let path = home.join(".claude/projects/p/said.jsonl");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{text}{call}\n")).unwrap();
        std::thread::sleep(Duration::from_millis(2300));

        let folder = home.join("index").display().to_string();
        let ask = |word: &str, below: usize| {
            let mut settings = Settings::default();
            settings.loose.below = below;
            let mut ctx = Ctx::new(Env { home: home.to_owned(), ..Env::default() }, None);
            ctx.index = Index::start(&folder, &settings, &ctx);
            let engine = Engine { settings: &settings, policy: &policy::Policy::default(), ctx: &ctx };
            let queries = vec![word.to_owned()];
            READ.store(0, Ordering::Relaxed);
            let found = engine.search(&SearchRequest { queries, is_own: true, ..SearchRequest::default() }).unwrap();
            engine.keep_index();
            (found.conversations.len(), found.weak.len(), READ.load(Ordering::Relaxed))
        };
        let count = || {
            let ctx = Ctx::new(Env { home: home.to_owned(), ..Env::default() }, None);
            Index::status(&folder, &Settings::default(), &ctx).unwrap().holds.unwrap().0
        };
        let is_full = |got: (usize, usize, usize), want: (usize, usize)| {
            assert_eq!((got.0, got.1), want);
            got.2 > 1_000_000
        };
        // Without the second search, nobody needs the calls.
        assert!(is_full(ask("lantern", 0), (1, 0)) && !is_full(ask("lantern", 0), (1, 0)));
        assert!(is_full(ask("zeppelin", 3), (0, 1)), "the control: the calls are not in it yet");
        assert!(!is_full(ask("zeppelin", 3), (0, 1)) && !is_full(ask("lantern", 3), (1, 0)));
        // The same entry is good for both.
        assert!(!is_full(ask("lantern", 0), (1, 0)));
        assert_eq!(count(), 1);
    }

    /// Without the text of tools, little is left to read. So a caller could see from the
    /// work whether a word is in a conversation that is hidden.
    #[test]
    fn a_word_that_only_hidden_conversations_have_costs_no_reading() {
        if !is_alone("a_word_that_only_hidden_conversations_have_costs_no_reading") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        talk(home, "open", "/w/open", "a lantern in the cart");
        talk(home, "word", "/w/open", "a zeppelin for Juniper Bay");
        talk(home, "folder", "/w/shut", "a zeppelin in the cart");
        std::fs::write(home.join("list"), "folders = [\"/w/shut\"]\n[[terms]]\nwords = [\"Juniper Bay\"]").unwrap();
        std::thread::sleep(Duration::from_millis(2300));

        let mut settings = Settings::default();
        settings.serve.exclude_file = home.join("list").display().to_string();
        settings.serve.index = home.join("index").display().to_string();
        let ask = |word: &str| {
            let request = json!({"version": 1, "search": {"queries": [word]}}).to_string();
            let env = Env { home: home.to_owned(), ..Env::default() };
            READ.store(0, Ordering::Relaxed);
            let options = Options { allow_caller_roots: false, allow_caller_rules: false };
            let found = answer(request.as_bytes(), &settings, &options, env).search.unwrap().conversations.len();
            (found, READ.load(Ordering::Relaxed))
        };
        let first = ask("nowhere");
        let unknown = ask("nowhere");
        assert!(first.1 > 3_000_000 && unknown.1 < 10_000, "the index is used: {first:?} {unknown:?}");
        for _ in 0..10 {
            assert_eq!(ask("zeppelin"), unknown);
            assert_eq!(ask("nowhere"), unknown);
        }
        let open = ask("lantern");
        assert!(open.0 == 1 && open.1 > 1_000_000, "what is shown is read in full: {open:?}");
    }

    /// The lines are read one after the other, so a file can change between two of them.
    #[test]
    fn a_file_that_changes_while_it_is_read_is_read_again() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("a.jsonl");
        let line = |text: &str| {
            json!({"type": "user", "cwd": "/w/open", "message": {"role": "user", "content": text}}).to_string() + "\n"
        };
        let tool = json!({"type": "progress", "data": "wool ".repeat(8000)}).to_string() + "\n";
        let text = |a: &str, b: &str| [&line(a), &tool, &line(b)].map(String::as_str).concat();
        let settings = Settings::default();
        let ctx = Ctx::new(Env { home: home.path().to_owned(), ..Env::default() }, None);
        let sources = sources::configured(&settings, &ctx.env);
        let adapter = &*sources.iter().find(|s| s.adapter.id() == "claude").unwrap().adapter;
        let ask = Ask::default();
        std::fs::write(&path, text("a lantern", "a cart")).unwrap();
        std::thread::sleep(Duration::from_millis(2100));
        let unit = unit_at(&path, home.path());
        let open = || Index::open(&home.path().join("index").display().to_string(), &settings, &ctx).unwrap();
        let read = |index: &Index| {
            let mut said = Vec::new();
            index.read(adapter, &unit, &ask, &ctx, &mut |c| said.extend(c.messages.into_iter().map(|m| m.text)));
            said
        };
        let first = open();
        read(&first);
        first.save(&HashSet::from(keys("claude", &path)), None).unwrap();
        let index = open();
        READ.store(0, Ordering::Relaxed);
        assert_eq!(read(&index), ["a lantern", "a cart"]);
        // The new lines are as long as the old ones, so nothing but the state shows it.
        let (file, new) = (path.clone(), text("a shovel!", "a door"));
        before("read", &path, move || std::fs::write(file, new).unwrap());
        assert_eq!(read(&index), ["a shovel!", "a door"]);
        assert!(!lock(&OTHERS).iter().any(|o| o.1 == path), "it changed during the reading");
    }

    /// Another folder has the name of this one only while a transcript in it is read, and no
    /// file changes by that. The lines of the other transcript say nothing about the one that is
    /// there before and after it.
    #[test]
    fn a_folder_that_is_another_one_for_a_moment_teaches_nothing() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let line = |kind: &str, text: &str| {
            json!({"type": kind, "cwd": "/w/open", "message": {"role": kind, "content": text}}).to_string() + "\n"
        };
        let (one, two) = (home.join("one"), home.join("two"));
        [&one, &two].iter().for_each(|folder| std::fs::create_dir(folder).unwrap());
        let path = one.join("a.jsonl");
        std::fs::write(&path, line("user", "a lantern") + &line("user", "a cart")).unwrap();
        std::fs::write(two.join("a.jsonl"), line("user", "a lantern")).unwrap();
        std::thread::sleep(Duration::from_millis(2100));
        let settings = Settings::default();
        let ctx = Ctx::new(Env { home: home.to_owned(), ..Env::default() }, None);
        let sources = sources::configured(&settings, &ctx.env);
        let adapter = &*sources.iter().find(|s| s.adapter.id() == "claude").unwrap().adapter;
        let unit = unit_at(&path, home);
        let read = || {
            let index = Index::open(&home.join("index").display().to_string(), &settings, &ctx).unwrap();
            let mut said = Vec::new();
            index.read(adapter, &unit, &Ask::default(), &ctx, &mut |c| {
                said.extend(c.messages.into_iter().map(|m| m.text))
            });
            index.save(&HashSet::from(keys("claude", &path)), None).unwrap();
            (said, index.old.len())
        };
        before("state", &path, swap(&one, &two));
        before("line", &path, swap(&one, &two));
        assert_eq!(read(), (vec!["a lantern".to_owned()], 0), "the control: the other file was read");
        let all = vec!["a lantern".to_owned(), "a cart".to_owned()];
        assert_eq!(read(), (all.clone(), 0));
        assert_eq!(read(), (all, 1), "nothing else happens, so it is remembered");
        assert!(!is_waiting(&path));
    }

    /// An entry knows one file. A tool that keeps more about a conversation in a database
    /// beside it is read as without an index, or what the database says would not count.
    #[test]
    fn no_tool_with_a_database_is_served() {
        let ctx = Ctx::new(Env::default(), None);
        let all = sources::configured(&Settings::default(), &ctx.env);
        let unit = Unit { path: "/none".into(), ..unit_at(Path::new("/"), Path::new("/")) };
        let served = |ctx: &Ctx| -> Vec<&str> {
            let is_served = |s: &&sources::Configured| serves(&*s.adapter, &unit, &Ask::default(), ctx);
            all.iter().filter(is_served).map(|s| s.adapter.id()).collect()
        };
        assert_eq!(served(&ctx), ["claude", "codex"]);
        let list = crate::exclude::Exclusions::load(None, Some("folders = [\"/w\"]"), &ctx.env).unwrap();
        assert!(served(&ctx.quiet(Some(Arc::new(list)))).is_empty());
        let has_database = |s: &&sources::Configured| s.adapter.has_database_beside_files();
        assert!(all.iter().filter(has_database).all(|s| !s.adapter.is_one_file()));
    }

    /// The system refuses to open a file: the transcript, or the list of titles beside it, at
    /// any point of the reading. That is never remembered as a transcript in which nothing is.
    #[test]
    fn a_file_that_the_system_refuses_teaches_nothing() {
        use crate::handles::{inject_emfile, inject_emfile_after};
        let home = tempfile::tempdir().unwrap();
        let home = &*home.path().canonicalize().unwrap();
        let id = "00000000-0000-4000-8000-000000000001";
        let line =
            |kind: &str, payload: serde_json::Value| json!({"type": kind, "payload": payload}).to_string() + "\n";
        let said = |text: &str| {
            let content = json!([{"type": "input_text", "text": text}]);
            line("response_item", json!({"type": "message", "role": "user", "content": content}))
        };
        let meta =
            line("session_meta", json!({"id": id, "cwd": "/w/open", "originator": "codex_cli", "source": "cli"}));
        let tool = line("response_item", json!({"type": "function_call_output", "output": "wool ".repeat(8000)}));
        let path = home.join(format!("sessions/2030/01/02/rollout-2030-01-02T10-00-00-{id}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, meta + &said("a lantern") + &tool + &said("a cart")).unwrap();
        let titles = json!({"id": id, "thread_name": "the title"}).to_string() + "\n";
        std::fs::write(home.join("session_index.jsonl"), titles).unwrap();
        std::thread::sleep(Duration::from_millis(2100));
        let settings = Settings::default();
        let ctx = Ctx::new(Env { home: home.to_owned(), ..Env::default() }, None);
        let sources = sources::configured(&settings, &ctx.env);
        let adapter = &*sources.iter().find(|s| s.adapter.id() == "codex").unwrap().adapter;
        let unit = unit_at(&path, home);
        let folder = home.join("index");
        // What a reading finds, whether it says that something is missing, and what is known then.
        let read = |refuse: &dyn Fn()| {
            let index = Index::open(&folder.display().to_string(), &settings, &ctx).unwrap();
            let own = ctx.quiet(None);
            let mut found = Vec::new();
            refuse();
            index.read(adapter, &unit, &Ask::default(), &own, &mut |c| found.push(c));
            inject_emfile(0);
            index.save(&HashSet::from(keys("codex", &path)), None).unwrap();
            let index = Index::open(&folder.display().to_string(), &settings, &ctx).unwrap();
            (found, own.is_clean(), index.old.get(keys("codex", &path)[0]))
        };
        let nothing = || {};
        let (want, is_clean, known) = read(&nothing);
        assert!(is_clean && want.len() == 1 && known.is_some(), "the control: {want:?}");
        let mut refused = [0, 0];
        for is_known in [false, true] {
            for opens in 0..6 {
                for count in [2, 4, 100] {
                    std::fs::remove_dir_all(&folder).unwrap();
                    std::fs::create_dir(&folder).unwrap();
                    std::fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
                    if is_known {
                        assert_eq!(read(&nothing).2, known);
                    }
                    let what = format!("{count} refused after {opens}, known before: {is_known}");
                    let (found, is_clean, now) = read(&|| inject_emfile_after(opens, count));
                    assert!(found == want || !is_clean, "{what}: something is missing, and nobody says so");
                    assert!(now.is_none() || now == known, "{what}: {now:?}");
                    refused[usize::from(is_known)] += usize::from(now.is_none());
                    let (found, is_clean, now) = read(&nothing);
                    assert!(found == want && is_clean && now == known, "{what}, and then: {now:?}");
                }
            }
        }
        assert!(refused.iter().all(|n| *n > 0), "the control: {refused:?}");
    }

    /// What was read until then is not all that the file says.
    #[test]
    fn a_reading_that_the_time_limit_ends_is_not_remembered() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("a.jsonl");
        let line = |text: &str| {
            json!({"type": "user", "cwd": "/w/open", "message": {"role": "user", "content": text}}).to_string() + "\n"
        };
        let tool = json!({"type": "progress", "data": "wool ".repeat(8000)}).to_string() + "\n";
        std::fs::write(&path, line("a cart") + &tool + &line("a lantern")).unwrap();
        std::thread::sleep(Duration::from_millis(2100));
        let settings = Settings::default();
        let mut ctx = Ctx::new(Env { home: home.path().to_owned(), ..Env::default() }, None);
        let sources = sources::configured(&settings, &ctx.env);
        let adapter = &*sources.iter().find(|s| s.adapter.id() == "claude").unwrap().adapter;
        let unit = unit_at(&path, home.path());
        let folder = home.path().join("index").display().to_string();
        let limit = Duration::from_millis(500);
        // On a busy computer, the time can be over before the first line.
        let is_cut = (0..20).any(|_| {
            let index = Index::open(&folder, &settings, &ctx).unwrap();
            assert_eq!(index.old.len(), 0);
            before("line", &path, move || std::thread::sleep(limit));
            ctx.deadline = Some(Instant::now() + limit);
            let mut said = 0;
            index.read(adapter, &unit, &Ask::default(), &ctx, &mut |c| said += c.messages.len());
            ctx.deadline = None;
            lock(&OTHERS).retain(|o| o.1 != path);
            assert!(lock(&index.new).entries.is_empty() && said < 2);
            said == 1
        });
        assert!(is_cut, "no reading ended between the lines");
    }

    /// The disk is slow. The answer is there in time, and the old index stays.
    #[test]
    fn an_answer_does_not_wait_for_a_slow_disk() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        talk(home, "open", "/w/open", "a lantern in the cart");
        std::fs::write(home.join("list"), "[[terms]]\nwords = [\"Juniper Bay\"]").unwrap();
        std::thread::sleep(Duration::from_millis(2100));
        let mut settings = Settings::default();
        settings.serve.exclude_file = home.join("list").display().to_string();
        let ask = |settings: &Settings, seconds: u64| {
            let mut settings = settings.clone();
            settings.serve.max_seconds = seconds;
            let env = Env { home: home.to_owned(), ..Env::default() };
            let options = Options { allow_caller_roots: false, allow_caller_rules: false };
            let request = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
            serde_json::to_string(&answer(request.as_bytes(), &settings, &options, env)).unwrap()
        };
        let want = ask(&settings, 60);
        assert!(want.contains("claude:open"));
        let folder = home.join("index");
        settings.serve.index = folder.display().to_string();
        let own = folder.join(OWN);
        let files = || std::fs::read_dir(&own).unwrap().count();
        // Without the time limit of the request, an answer waits five seconds for its index.
        let mut times = Vec::new();
        let is_in_time = (0..10).any(|_| {
            let (answered, wait) = std::sync::mpsc::channel();
            let (tell, told) = std::sync::mpsc::channel();
            // The disk works until the answer is there. It gives up when the answer waits for it.
            before("written", &own, move || {
                tell.send(wait.recv_timeout(Duration::from_secs(20)).is_ok()).unwrap();
            });
            let start = Instant::now();
            let got = ask(&settings, 2);
            times.push(start.elapsed());
            lock(&OTHERS).retain(|o| o.1 != own);
            let _ = answered.send(());
            // On a busy computer, the time can be over before the disk has anything to write.
            let Ok(is_first) = told.recv() else { return false };
            assert!(is_first, "the answer waited for the disk");
            assert_eq!(got, want);
            times.last().unwrap() < &Duration::from_millis(4500)
        });
        assert!(is_in_time, "{times:?}");
        let start = Instant::now();
        while files() > 1 && start.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(files(), 1, "it came too late: only the mark is there");
        assert_eq!(ask(&settings, 60), want);
        assert_eq!(files(), 2);
    }

    /// The limit counts while a search learns, and not only when it writes.
    #[test]
    fn what_does_not_fit_is_not_kept_in_memory() {
        let home = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(Env { home: home.path().to_owned(), ..Env::default() }, None);
        let open =
            || Index::open(&home.path().join("index").display().to_string(), &Settings::default(), &ctx).unwrap();
        let entry = |lines: u64| {
            let state = State { dev: 1, ino: 2, len: 3, written: 4, changed: 5 };
            let lines = (0..lines).map(|n| Pick { number: n + 1, at: n * 300, len: 200 }).collect();
            Some(Entry { state, longest: 200, lines })
        };
        let held = |index: &Index| {
            let new = lock(&index.new);
            let all: u64 = new.entries.values().flatten().map(|body| store::room_of(body)).sum();
            assert!(all == new.size && all <= store::ROOM, "{all} of {}", new.size);
            new.entries.values().flatten().count()
        };
        let index = open();
        (1..=9).for_each(|key| index.remember(key, entry(80_000)));
        assert_eq!(held(&index), 3);
        // One that became smaller makes room, and one that is learned again counts once.
        index.remember(1, entry(3));
        (0..5).for_each(|_| index.remember(2, entry(80_000)));
        index.remember(9, entry(80_000));
        assert_eq!(held(&index), 4);
        index.save(&(1..=9).collect(), None).unwrap();
        let index = open();
        assert_eq!(index.old.len(), 4);
        // What the file says about this one is wrong now, so it leaves, although it does not fit.
        (11..=13).for_each(|key| index.remember(key, entry(80_000)));
        index.remember(2, entry(80_001));
        assert_eq!((held(&index), lock(&index.new).entries.get(&2)), (3, Some(&None)));
    }

    /// Lines that tell a reader something, and lines that seem to tell nothing. An index
    /// leaves most of them out, and must not lose what they say.
    fn odd_lines(id: &str) -> Vec<Vec<u8>> {
        let wool = "wool ".repeat(60);
        let claude = |kind: &str, text: &str| json!({"type": kind, "cwd": "/w/open", "sessionId": id, "message": {"role": kind, "content": text}});
        let codex = |kind: &str, payload: serde_json::Value| json!({"type": kind, "payload": payload});
        let said = |role: &str, kind: &str, text: &str| {
            let content = json!([{"type": kind, "text": text}]);
            codex("response_item", json!({"type": "message", "role": role, "content": content}))
        };
        let json = [
            claude("user", "a lantern"),
            claude("assistant", &wool),
            json!({"type": "user", "isMeta": true, "sessionId": "other", "message": {"content": wool}}),
            json!({"type": "user", "cwd": "/w/other", "message": {"content": [{"type": "tool_result", "content": wool}]}}),
            json!({"type": "ai-title", "aiTitle": "one title"}),
            json!({"type": "ai-title", "aiTitle": "another title"}),
            json!({"type": "progress", "data": wool}),
            json!({"type": "user", "isSidechain": true, "sessionId": id, "message": {"role": "user", "content": wool}}),
            codex("session_meta", json!({"id": id, "source": {"subagent": "review"}})),
            codex("session_meta", json!({"id": id, "cwd": "/w/open", "originator": "codex_cli", "source": "cli"})),
            codex("turn_context", json!({"cwd": "/w/other"})),
            said("user", "input_text", "a lantern"),
            said("assistant", "output_text", &wool),
            codex("event_msg", json!({"type": "agent_message", "message": wool})),
            codex("event_msg", json!({"type": "thread_name_updated", "thread_name": "one title"})),
            codex("response_item", json!({"type": "function_call_output", "output": wool})),
            claude("assistant", "")
                .as_object()
                .map(|line| {
                    let content = json!([{"type": "tool_use", "name": "Bash", "input": {"command": "cat a.toml"}}]);
                    let mut line = line.clone();
                    line["message"]["content"] = content;
                    line.into()
                })
                .unwrap(),
            codex("response_item", json!({"type": "function_call", "name": "shell", "arguments": "cat a.toml"})),
        ];
        let mut all: Vec<Vec<u8>> = json.iter().map(|v| v.to_string().into_bytes()).collect();
        let good = all[0].clone();
        all.extend([
            vec![],
            b" \t".to_vec(),
            b"\r".to_vec(),
            b" ".repeat(700),
            b"\x0b\x0c".to_vec(),
            "\u{a0}\u{2003}".into(),
            [&good[..], b"\r"].concat(),
            [&good[..], &b" ".repeat(900)].concat(),
            [&b" ".repeat(400), &good[..]].concat(),
            [b"\xef\xbb\xbf", &good[..]].concat(),
            [&good[..], b"\0"].concat(),
            b"\0\0\0".to_vec(),
            b"\"\xff\xfe\"".to_vec(),
            b"null".to_vec(),
            b"{}".to_vec(),
            b"[1".to_vec(),
            good[..20].to_vec(),
            [&good[..], &good[..]].concat(),
        ]);
        all
    }

    /// Everything that the reader learns from a line, whether or not the index remembers it:
    /// with an index and with any limit for a line, the reading ends with the same.
    #[test]
    fn a_line_that_is_left_out_told_nothing() {
        let home = tempfile::tempdir().unwrap();
        let settings = Settings::default();
        let ctx = Ctx::new(Env { home: home.path().join("home"), ..Env::default() }, None);
        std::fs::create_dir(home.path().join("home")).unwrap();
        let sources = sources::configured(&settings, &ctx.env);
        let adapter = |id: &str| &*sources.iter().find(|s| s.adapter.id() == id).unwrap().adapter;

        // Each line at the end, at the start and in the middle, and then any lines.
        let count = odd_lines("").len();
        let mut plans: Vec<(Vec<usize>, bool)> = Vec::new();
        for at in 0..count {
            for ended in [true, false] {
                plans.extend([vec![0, 11, at], vec![at, 0, 11], vec![9, 0, 11, at, 0, 11]].map(|p| (p, ended)));
                plans.push((vec![at], ended));
            }
        }
        plans.push((vec![], false));
        let any = (prop::collection::vec(0..count, 1..9), any::<bool>());
        let mut runner = TestRunner::new(Config::default());
        plans.extend((0..300).map(|_| any.new_tree(&mut runner).unwrap().current()));

        let mut files = Vec::new();
        for (nr, (plan, ended)) in plans.iter().enumerate() {
            let id = format!("00000000-0000-4000-8000-{nr:012}");
            let lines = odd_lines(&id);
            let mut bytes = plan.iter().map(|at| &lines[*at][..]).collect::<Vec<_>>().join(&b'\n');
            bytes.extend(ended.then_some(b'\n'));
            for (source, name) in [("claude", format!("{id}.jsonl")), ("codex", format!("rollout-{id}.jsonl"))] {
                let path = home.path().join(name);
                std::fs::write(&path, &bytes).unwrap();
                let mut limits: Vec<usize> = plan.iter().map(|at| lines[*at].len()).collect();
                limits.sort();
                limits.dedup();
                let limits: Vec<usize> = limits.iter().flat_map(|n| [n.saturating_sub(1), *n, n + 1]).collect();
                files.push((source, unit_at(&path, home.path()), limits, plan));
            }
        }
        std::thread::sleep(Duration::from_millis(2100));

        let open = || Index::open(&home.path().join("index").display().to_string(), &settings, &ctx).unwrap();
        let read = |source: &str, unit: &Unit, ask: &Ask, limit: usize, index: Option<&Index>| {
            let mut own = ctx.quiet(None);
            own.max_line = limit;
            let mut found = Vec::new();
            match index {
                Some(index) => index.read(adapter(source), unit, ask, &own, &mut |c| found.push(c)),
                None => adapter(source).read(unit, ask, &own, &mut |c| found.push(c)),
            }
            (found, own)
        };
        let asks = [
            Ask { subagents: true, ..Ask::default() },
            Ask::default(),
            Ask { since: Some(1), ..Ask::default() },
            Ask { old_titles: true, ..Ask::default() },
            Ask { hidden: true, calls_only: true, subagents: true, ..Ask::default() },
        ];
        let mut known = 0;
        for (learn, with) in [(crate::lines::MAX_LINE, &asks[0]), (1000, &asks[1]), (1000, &asks[4])] {
            let first = open();
            for (source, unit, ..) in &files {
                read(source, unit, with, learn, Some(&first));
            }
            let present = files.iter().flat_map(|(source, unit, ..)| keys(source, &unit.path)).collect();
            first.save(&present, None).unwrap();
            let index = open();
            known += index.old.len();
            for (source, unit, limits, plan) in &files {
                for limit in limits.iter().copied().chain([crate::lines::MAX_LINE]) {
                    let ask = &asks[limit % asks.len()];
                    let (full, a) = read(source, unit, ask, limit, None);
                    let (found, b) = read(source, unit, ask, limit, Some(&index));
                    let what = || format!("{source}, lines {plan:?}, limit {limit}");
                    assert_eq!(found, full, "{}", what());
                    assert_eq!(b.warnings(), a.warnings(), "{}", what());
                    assert!(b.lost() == a.lost() && b.is_like(&a), "{}", what());
                }
            }
            std::fs::remove_dir_all(home.path().join("index")).unwrap();
        }
        assert!(known > files.len() / 4, "{known} of {} files are in an index", 2 * files.len());
    }
}
