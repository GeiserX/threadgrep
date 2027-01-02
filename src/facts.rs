//! The memory of `serve` for what the survey learns about a transcript, beside its text.
//!
//! A computer can hold many gigabytes of subagents that nobody asked for. The survey
//! needs to know only where they belong: this remembers it, when the config names a
//! folder. It never holds a rule, a verdict, a title or a message. So a changed rule
//! has nothing old to find here, and [`crate::gate::Gate::check`] still reads the
//! transcripts of all that it lets through.

use crate::context::{Ctx, Lost};
use crate::index::{State, fnv};
use crate::model::Conversation;
use crate::sources::Unit;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::fs::Metadata;
use std::hash::BuildHasher;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Raise it when the meaning of anything in the file changes.
const FORMAT: u32 = 5;
/// A file that changed so short ago can change again with the same time.
const SETTLED: i128 = 2_000_000_000;

/// A cached conversation shell with its earliest and latest message timestamps.
pub type Cached = (Conversation, Option<i64>, Option<i64>);

/// What tells one state of a file from another. A program can set the size and the
/// time of the last change of the content back, but not the time of the last change
/// of the entry, which is the last value.
pub type Stamp = (u64, u64, u64, i128, i128);

pub fn stamp(meta: &Metadata) -> Stamp {
    let time = |seconds: i64, more: i64| i128::from(seconds) * 1_000_000_000 + i128::from(more);
    let (written, changed) = (time(meta.mtime(), meta.mtime_nsec()), time(meta.ctime(), meta.ctime_nsec()));
    (meta.dev(), meta.ino(), meta.len(), written, changed)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fact {
    id: String,
    folders: Vec<String>,
    archived: bool,
    subagent: bool,
    driven: bool,
    logins: Vec<String>,
    parent: Option<String>,
    aliases: Vec<String>,
    family: Vec<String>,
    gone: bool,
    lost_folder: bool,
    /// Earliest and latest message timestamps in UTC milliseconds, for skipping
    /// out-of-range files in `survey` without storing any text.
    earliest: Option<i64>,
    latest: Option<i64>,
}

impl Fact {
    /// Each field is named, so that a new one cannot be forgotten.
    fn new(c: &Conversation, earliest: Option<i64>, latest: Option<i64>) -> Self {
        let Conversation {
            source: _,
            id,
            title: _,
            titles: _,
            folders,
            archived,
            subagent,
            driven,
            logins,
            parent,
            aliases,
            family,
            gone,
            no_folder: _,
            lost_folder,
            // Such a file has lost something, so it is not remembered.
            is_unsure: _,
            no_resume: _,
            vars: _,
            messages: _,
        } = c;
        Self {
            id: id.clone(),
            folders: folders.clone(),
            archived: *archived,
            subagent: *subagent,
            driven: *driven,
            logins: logins.clone(),
            parent: parent.clone(),
            aliases: aliases.clone(),
            family: family.clone(),
            gone: *gone,
            lost_folder: *lost_folder,
            earliest,
            latest,
        }
    }

    fn conversation(self, source: &str) -> (Conversation, Option<i64>, Option<i64>) {
        let (earliest, latest) = (self.earliest, self.latest);
        let c = Conversation {
            folders: self.folders,
            archived: self.archived,
            subagent: self.subagent,
            driven: self.driven,
            logins: self.logins,
            parent: self.parent,
            aliases: self.aliases,
            family: self.family,
            gone: self.gone,
            lost_folder: self.lost_folder,
            ..Conversation::new(source, self.id)
        };
        (c, earliest, latest)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    stamp: Stamp,
    found: Vec<Fact>,
}

/// An [`Entry`] as it was written, with its checksum. One changed byte can leave valid JSON.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sealed {
    sum: u64,
    entry: Box<RawValue>,
}

impl Sealed {
    fn sum(head: &str, key: &str, entry: &RawValue) -> u64 {
        fnv(&[head.as_bytes(), key.as_bytes(), entry.get().as_bytes()])
    }

    fn new(head: &str, key: &str, entry: &Entry) -> Option<Self> {
        let entry = serde_json::value::to_raw_value(entry).ok()?;
        Some(Self { sum: Self::sum(head, key, &entry), entry })
    }

    fn open(self, head: &str, key: &str) -> Option<Entry> {
        (self.sum == Self::sum(head, key, &self.entry)).then(|| serde_json::from_str(self.entry.get()).ok())?
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    head: String,
    /// By source and path.
    files: HashMap<String, Sealed>,
}

pub struct Facts {
    file: PathBuf,
    head: String,
    /// Existing entries paired with a lock-free flag set when still present.
    old: HashMap<String, (Entry, AtomicBool)>,
    new: Mutex<HashMap<String, Entry>>,
}

/// The name of a file that is not written to its end, before the number of the process.
const PART: &str = "facts.json.part-";

/// Removes what requests left which were stopped while they wrote.
fn remove_parts(folder: &Path) {
    const STALE: Duration = Duration::from_secs(60 * 60);
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let number = name.to_str().and_then(|name| name.strip_prefix(PART));
        let is_part = number.is_some_and(|n| match n.split_once('-') {
            Some((pid, tag)) => {
                pid.parse::<u32>().is_ok() && tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit())
            }
            None => n.parse::<u32>().is_ok(),
        });
        let is_stale = |m: &Metadata| m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|age| age > STALE));
        if is_part && entry.metadata().is_ok_and(|m| m.is_file() && is_own(&m) && is_stale(&m)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Only this account may have written it, and may read it.
fn is_own(meta: &Metadata) -> bool {
    meta.uid() == nix::unistd::getuid().as_raw() && meta.mode() & 0o077 == 0
}

fn key(source: &str, unit: &Unit) -> Option<String> {
    let archive = if unit.is_archived { "archive:" } else { "" };
    Some(format!("{source}:{archive}{}", unit.path.to_str()?))
}

/// Whether the last change was so long before `now` that the next one gets another time. A
/// time that is still to come tells nothing.
pub fn is_settled(&(.., written, changed): &Stamp, now: SystemTime) -> bool {
    let now = now.duration_since(UNIX_EPOCH).map_or(0, |now| now.as_nanos() as i128);
    now - written > SETTLED && now - changed > SETTLED
}

/// A state of a file, from before it was read.
pub struct Before(Stamp, State);

impl Before {
    pub fn new(path: &Path) -> Option<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_nanos() as i128;
        let meta = path.metadata().ok()?;
        let stamp = stamp(&meta);
        (now - stamp.4 > SETTLED).then_some(Self(stamp, State::new(&meta)))
    }
}

impl Facts {
    /// `None` when the folder cannot be used. Everything is then read.
    pub fn open(folder: &str, ctx: &Ctx) -> Option<Self> {
        let folder = ctx.env.expand(folder);
        if !folder.is_absolute() {
            return None;
        }
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder);
        if !folder.metadata().is_ok_and(|m| m.is_dir() && is_own(&m)) {
            return None;
        }
        remove_parts(&folder);
        // Another program, also one with the same version, can read a transcript
        // in another way, and another limit can leave something out.
        let program = std::env::current_exe().and_then(std::fs::metadata).ok()?;
        let (version, limits) = (env!("CARGO_PKG_VERSION"), (ctx.max_line, ctx.max_unpacked));
        let head = format!("{FORMAT} {version} {:?} {limits:?}", stamp(&program));
        let file = folder.join("facts.json");
        let read = || {
            // To open a pipe would wait for a writer.
            file.symlink_metadata().ok().filter(|m| m.is_file() && is_own(m))?;
            let stored: Stored = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
            (stored.head == head).then_some(stored.files)
        };
        let good = |(k, v): (String, Sealed)| Some((v.open(&head, &k)?, k));
        let old = read().unwrap_or_default().into_iter().filter_map(good);
        let old = old.map(|(v, k)| (k, (v, AtomicBool::new(false)))).collect();
        Some(Self { file, head, old, new: Mutex::default() })
    }

    /// What is known about a file that did not change since. The conversations have
    /// no title and no message, paired with their earliest and latest message times.
    pub fn get(&self, source: &str, unit: &Unit) -> Option<Vec<Cached>> {
        let key = key(source, unit)?;
        let (entry, seen) = self.old.get(&key)?;
        if unit.path.metadata().ok().map(|m| stamp(&m)) != Some(entry.stamp) {
            return None;
        }
        seen.store(true, Ordering::Relaxed);
        Some(entry.found.iter().map(|f| f.clone().conversation(source)).collect())
    }

    /// Remembers a file that was read to its end, without loss, while it did not change. What
    /// was read must be this file: a folder on the way can be another one for a moment.
    pub fn put(&self, source: &str, unit: &Unit, before: Option<Before>, found: Vec<Cached>, ctx: &Ctx) {
        let is_whole = !ctx.expired() && ctx.lost() == Lost::default();
        let after = unit.path.metadata().ok().map(|m| stamp(&m));
        let (Some(key), Some(Before(stamp, state)), true) = (key(source, unit), before, is_whole) else { return };
        if after != Some(stamp) || !ctx.has_read_only(state) {
            return;
        }
        if let Some((old, seen)) = self.old.get(&key)
            && old.stamp == stamp
        {
            seen.store(true, Ordering::Relaxed);
            return;
        }
        let mut new = self.new.lock().unwrap_or_else(|e| e.into_inner());
        new.entry(key)
            .or_insert_with(|| Entry { stamp, found: found.iter().map(|(c, e, l)| Fact::new(c, *e, *l)).collect() });
    }

    /// Writes what is still there. It is only for speed, so an error here is none.
    pub fn save(self) {
        let new = self.new.into_inner().unwrap_or_else(|e| e.into_inner());
        let old_len = self.old.len();
        let mut files: HashMap<String, Entry> =
            self.old.into_iter().filter_map(|(k, (e, seen))| seen.into_inner().then_some((k, e))).collect();
        let is_new = !new.is_empty();
        files.extend(new);
        if !is_new && files.len() == old_len {
            return;
        }
        let seal = |(k, e): (String, Entry)| Some((Sealed::new(&self.head, &k, &e)?, k));
        let files = files.into_iter().filter_map(seal).map(|(e, k)| (k, e)).collect();
        let Ok(bytes) = serde_json::to_vec(&Stored { head: self.head, files }) else { return };
        // Another request can write at the same time. A reader never sees half a file.
        static NEXT_PART: AtomicU64 = AtomicU64::new(0);
        let tag = RandomState::new().hash_one(NEXT_PART.fetch_add(1, Ordering::Relaxed));
        let part = self.file.with_file_name(format!("{PART}{}-{tag:016x}", std::process::id()));
        let made = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part);
        // A part that is there already belongs to somebody else, or is from a request that was stopped.
        let Ok(mut made) = made else { return };
        let done = made.write_all(&bytes).and_then(|()| std::fs::rename(&part, &self.file));
        if done.is_err() {
            let _ = std::fs::remove_file(&part);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Env;
    use crate::sources::{Ask, testing::unit_at};

    /// Whatever byte changes, a fact is as it was written or it is not there.
    #[test]
    fn a_changed_byte_is_never_believed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        std::fs::write(&path, "one line").unwrap();
        let unit = unit_at(&path, dir.path());
        let folder = dir.path().join("cache");
        let ctx = Ctx::new(Env { home: dir.path().into(), ..Env::default() }, None);
        let open = || Facts::open(folder.to_str().unwrap(), &ctx).unwrap();
        let mut c = Conversation::new("claude", "agent-7");
        c.add_folder("/work/vault");
        c.subagent = true;
        c.parent = Some("claude:s1".into());
        let facts = open();
        let meta = path.metadata().unwrap();
        let before = Before(stamp(&meta), State::new(&meta));
        ctx.opened(State::new(&meta));
        facts.put("claude", &unit, Some(before), vec![(c.clone(), Some(1), Some(2))], &ctx);
        facts.save();
        let want = vec![(c, Some(1), Some(2))];
        assert_eq!(open().get("claude", &unit).as_ref(), Some(&want));
        let file = folder.join("facts.json");
        let good = std::fs::read(&file).unwrap();
        for at in 0..good.len() {
            for bit in 0..8 {
                let mut bytes = good.clone();
                bytes[at] ^= 1 << bit;
                std::fs::write(&file, bytes).unwrap();
                if let Some(got) = open().get("claude", &unit) {
                    assert_eq!(got, want, "byte {at}, bit {bit}");
                }
            }
        }
    }

    #[test]
    fn what_a_stopped_request_left_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("cache");
        let ctx = Ctx::new(Env { home: dir.path().to_owned(), ..Env::default() }, None);
        let open = || Facts::open(folder.to_str().unwrap(), &ctx).unwrap();
        open();
        let put = |name: &str, age: u64| {
            let mut made = std::fs::OpenOptions::new();
            let file = made.write(true).create_new(true).mode(0o600).open(folder.join(name)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        };
        put(&format!("{PART}1"), 2 * 60 * 60);
        put(&format!("{PART}1-0123456789abcdef"), 2 * 60 * 60);
        put(&format!("{PART}2"), 60);
        put(&format!("{PART}2-0123456789abcdef"), 60);
        put(&format!("{PART}a"), 2 * 60 * 60);
        put(&format!("{PART}1-bad"), 2 * 60 * 60);
        put(&format!("{PART}1-nothex"), 2 * 60 * 60);
        put("facts.1", 2 * 60 * 60);
        open();
        let mut left: Vec<String> =
            std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(
            left,
            [
                "facts.1",
                &format!("{PART}1-bad"),
                &format!("{PART}1-nothex"),
                &format!("{PART}2"),
                &format!("{PART}2-0123456789abcdef"),
                &format!("{PART}a"),
            ]
        );
    }

    #[test]
    fn a_leftover_part_file_with_the_same_pid_does_not_block_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        std::fs::write(&path, "one line").unwrap();
        let (unit, folder) = (unit_at(&path, dir.path()), dir.path().join("cache"));
        let ctx = Ctx::new(Env { home: dir.path().into(), ..Env::default() }, None);
        let open = || Facts::open(folder.to_str().unwrap(), &ctx).unwrap();
        let facts = open();
        // A leftover part file from a stopped process whose PID was reused.
        let leftover = folder.join(format!("{PART}{}", std::process::id()));
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&leftover).unwrap();
        let meta = path.metadata().unwrap();
        let before = Before(stamp(&meta), State::new(&meta));
        ctx.opened(State::new(&meta));
        let want = vec![(Conversation::new("claude", "s1"), Some(1), Some(2))];
        facts.put("claude", &unit, Some(before), want.clone(), &ctx);
        facts.save();
        assert_eq!(open().get("claude", &unit), Some(want));
    }

    /// Format 4 could hold what another file said.
    #[test]
    fn an_older_format_is_not_believed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        std::fs::write(&path, "one line").unwrap();
        let (unit, folder) = (unit_at(&path, dir.path()), dir.path().join("cache"));
        let ctx = Ctx::new(Env { home: dir.path().into(), ..Env::default() }, None);
        let open = || Facts::open(folder.to_str().unwrap(), &ctx).unwrap();
        for (format, is_known) in [("5 ", true), ("4 ", false)] {
            let mut facts = open();
            facts.head = facts.head.replacen("5 ", format, 1);
            let meta = path.metadata().unwrap();
            let before = Before(stamp(&meta), State::new(&meta));
            facts.old.clear();
            ctx.opened(State::new(&meta));
            facts.put("claude", &unit, Some(before), vec![(Conversation::new("claude", "s1"), None, None)], &ctx);
            facts.save();
            assert_eq!(open().get("claude", &unit).is_some(), is_known, "format {format}");
        }
    }

    /// Nobody can compare a file that a reader does not name with the one that is there.
    #[test]
    fn a_reader_that_does_not_name_its_file_teaches_nothing() {
        use crate::index::tests::Teller;
        use crate::sources::{self, Adapter};
        use serde_json::json;
        use std::io::Write;

        let id = "00000000-0000-4000-8000-000000000001";
        let own =
            json!({"type": "user", "cwd": "/w", "sessionId": id, "message": {"role": "user", "content": "a cart"}});
        let codex = [
            json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w", "originator": "codex_cli", "source": "cli"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "a cart"}]}}),
        ];
        let codex = codex.map(|line| line.to_string() + "\n").concat();
        let own = own.to_string() + "\n";
        let gzip = |text: &str| {
            let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            out.write_all(text.as_bytes()).unwrap();
            out.finish().unwrap()
        };
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(Env { home: dir.path().into(), ..Env::default() }, None);
        let all = sources::configured(&crate::config::Settings::default(), &ctx.env);
        let reader = |id: &str| &*all.iter().find(|s| s.adapter.id() == id).unwrap().adapter;
        let rollout = format!("rollout-2030-01-02T10-00-00-{id}.jsonl");
        let cases: [(&str, &dyn Adapter, String, &str, bool); 4] = [
            ("silent", &Teller(false), format!("{id}.jsonl"), &own, false),
            ("the control", &Teller(true), format!("{id}.jsonl"), &own, true),
            // Those that `serve` remembers today.
            ("claude", reader("claude"), format!("{id}.jsonl"), &own, true),
            ("codex", reader("codex"), rollout, &codex, true),
        ];
        for (what, adapter, name, text, is_known) in cases {
            for (end, bytes) in [
                ("", text.as_bytes().to_vec()),
                (".gz", gzip(text)),
                (".zst", zstd::encode_all(text.as_bytes(), 3).unwrap()),
            ] {
                let root = dir.path().join(format!("{what}{end}"));
                std::fs::create_dir(&root).unwrap();
                let path = root.join(format!("{name}{end}"));
                std::fs::write(&path, bytes).unwrap();
                let (unit, meta) = (unit_at(&path, &root), path.metadata().unwrap());
                let folder = root.join("cache");
                let open = || Facts::open(folder.to_str().unwrap(), &ctx).unwrap();
                // As `serve` reads it.
                let (facts, own, mut found) = (open(), ctx.survey().one(), Vec::new());
                sources::read(adapter, &unit, &Ask::default(), &own, &mut |c| found.push((c, None, None)));
                assert_eq!(found.len(), 1, "the control: {what}{end}");
                facts.put(adapter.id(), &unit, Some(Before(stamp(&meta), State::new(&meta))), found, &own);
                facts.save();
                assert_eq!(open().get(adapter.id(), &unit).is_some(), is_known, "{what}{end}");
            }
        }
    }

    /// Another folder has the name of this one only while `serve` reads a transcript in it, and
    /// no file changes by that. What the other transcript says about its folder and its origin
    /// is not true for the one that is there before and after it.
    #[test]
    fn a_folder_that_is_another_one_for_a_moment_teaches_nothing() {
        use crate::config::Settings;
        use crate::index::tests::{before, is_waiting, swap};
        use crate::serve::{Options, answer};
        use serde_json::json;

        let line = |id: &str, folder: &str, more: serde_json::Value| {
            // The answer to a search is only about the others, so the cache may speak for this one.
            let time = if id == "s" { "2020-01-02T10:00:00Z" } else { "2030-01-02T10:00:00Z" };
            let mut line = json!({"type": "user", "cwd": folder, "sessionId": id, "timestamp": time,
                "message": {"role": "user", "content": "a lantern"}});
            line.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            line.to_string() + "\n"
        };
        let fork = json!({"forkedFrom": {"sessionId": "origin", "messageUuid": "x"}});
        let is_driven = json!({"entrypoint": "sdk-cli"});
        // What the file says that is there, what the other one says, and where the origin ran.
        let cases = [
            ("folder", line("s", "/w/shut", json!({})), line("s", "/w/open", json!({})), "/w/shut"),
            ("origin", line("s", "/w/open", fork.clone()), line("s", "/w/open", json!({})), "/w/shut"),
            ("start", line("s", "/w/open", is_driven), line("s", "/w/open", json!({})), "/w/shut"),
            // The origin is hidden only for the folder of its fork.
            ("a hidden fork", line("s", "/w/shut", fork), line("s", "/w/shut", json!({})), "/w/open"),
        ];
        let homes = cases.map(|(name, own, other, origin)| {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path();
            let write = |at: &str, text: String| {
                let path = home.join(at);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            };
            write(".claude/projects/p/s.jsonl", own);
            write("other/s.jsonl", other);
            write(".claude/projects/q/origin.jsonl", line("origin", origin, json!({})));
            write(".claude/projects/q/free.jsonl", line("free", "/w/open", json!({})));
            (name, dir)
        });
        std::thread::sleep(std::time::Duration::from_millis(2100));
        let mut wrong = Vec::new();
        for ((name, dir), has_index) in homes.iter().flat_map(|home| [(home, false), (home, true)]) {
            // As the search finds it, without any link.
            let home = &*dir.path().canonicalize().unwrap();
            let path = home.join(".claude/projects/p/s.jsonl");
            let mut settings = Settings::default();
            settings.serve.cache = home.join("cache").display().to_string();
            let env = Env { home: home.to_owned(), ..Env::default() };
            let ask = |settings: &Settings| {
                let search = json!({"search": {"queries": ["lantern"], "since": 1_735_689_600_000_i64}});
                let show = |id: &str| json!({"show": {"ref": format!("claude:{id}")}});
                [search, show("s"), show("origin"), show("free")].map(|mut request| {
                    request["version"] = json!(1);
                    request["rules"] = json!("folders = [\"/w/shut\"]\n");
                    let options = Options { allow_caller_roots: false, allow_caller_rules: true };
                    let answer = answer(request.to_string().as_bytes(), settings, &options, env.clone());
                    serde_json::to_string(&answer).unwrap()
                })
            };
            let (folder, other) = (path.parent().unwrap(), home.join("other"));
            if has_index {
                // The index knows the other file already, so only some lines of it are read.
                std::fs::remove_dir_all(home.join("cache")).unwrap();
                let cache = std::mem::take(&mut settings.serve.cache);
                settings.serve.index = home.join("index").display().to_string();
                swap(folder, &other)();
                ask(&settings);
                swap(folder, &other)();
                settings.serve.cache = cache;
            }
            let known = || {
                let facts = Facts::open(&settings.serve.cache, &Ctx::new(env.clone(), None)).unwrap();
                let known = facts.get("claude", &unit_at(&path, home));
                known.map(|all| {
                    all.into_iter().map(|(c, ..)| (c.folders, c.family, c.parent, c.driven)).collect::<Vec<_>>()
                })
            };
            before("facts", &path, swap(folder, &other));
            before(if has_index { "put" } else { "line" }, &path, swap(folder, &other));
            ask(&settings);
            assert!(!is_waiting(&path), "the control: {name}, the other file was read");
            let learned = known();
            let (got, want) = (ask(&settings), ask(&Settings::default()));
            let truth = {
                std::fs::remove_dir_all(home.join("cache")).unwrap();
                ask(&settings);
                known()
            };
            assert!(truth.is_some(), "the control: {name}, it is remembered when nothing else happens");
            assert!(want[0].contains("claude:free") && want[3].contains("a lantern"), "the control: {want:?}");
            let other: Vec<_> = got.iter().zip(&want).filter(|(got, want)| got != want).collect();
            // A later request can have learned it from the right file.
            if learned.is_some() && learned != truth || !other.is_empty() {
                wrong.push(format!(
                    "{name}, index: {has_index}: {learned:?} and not {truth:?}, other answers: {other:#?}"
                ));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The system refuses to open a transcript once, and then `serve` reads it again alone. The
    /// cache has what the second reading found, and not that there is nothing.
    #[test]
    fn a_file_that_the_system_refuses_teaches_nothing() {
        use crate::config::Settings;
        use crate::handles::{TOO_MANY_OPEN_FILES, inject_emfile};
        use crate::index::tests::{before, is_waiting};
        use crate::serve::{Options, answer};
        use serde_json::json;

        let line = |id: &str, folder: &str, fork: Option<&str>| {
            let fork = fork.map(|id| json!({"sessionId": id, "messageUuid": "x"}));
            json!({"type": "user", "cwd": folder, "sessionId": id, "forkedFrom": fork,
                "message": {"role": "user", "content": "a lantern"}})
            .to_string()
                + "\n"
        };
        let homes = [false, true].map(|has_index| {
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().join(".claude/projects/p");
            std::fs::create_dir_all(&project).unwrap();
            // The origin is hidden only for the folder of its fork.
            std::fs::write(project.join("s.jsonl"), line("s", "/w/shut", Some("origin"))).unwrap();
            std::fs::write(project.join("origin.jsonl"), line("origin", "/w/open", None)).unwrap();
            std::fs::write(project.join("free.jsonl"), line("free", "/w/open", None)).unwrap();
            (has_index, dir)
        });
        std::thread::sleep(std::time::Duration::from_millis(2100));
        for (has_index, dir) in &homes {
            let home = &*dir.path().canonicalize().unwrap();
            let path = home.join(".claude/projects/p/s.jsonl");
            let env = Env { home: home.to_owned(), ..Env::default() };
            let ask = |settings: &Settings| {
                let request =
                    json!({"version": 1, "show": {"ref": "claude:origin"}, "rules": "folders = [\"/w/shut\"]\n"});
                let options = Options { allow_caller_roots: false, allow_caller_rules: true };
                serde_json::to_string(&answer(request.to_string().as_bytes(), settings, &options, env.clone())).unwrap()
            };
            let want = ask(&Settings::default());
            assert!(want.contains("not_found"), "the control: {want}");
            let mut settings = Settings::default();
            if *has_index {
                settings.serve.index = home.join("index").display().to_string();
                assert_eq!(ask(&settings), want);
            }
            settings.serve.cache = home.join("cache").display().to_string();
            let known = || {
                let facts = Facts::open(&settings.serve.cache, &Ctx::new(env.clone(), None)).unwrap();
                let known = facts.get("claude", &unit_at(&path, home));
                known.map(|all| all.into_iter().map(|(c, ..)| (c.folders, c.family)).collect::<Vec<_>>())
            };
            // Again and again: the whole request fails, and nothing is remembered.
            before("facts", &path, || inject_emfile(100));
            before("facts", &path, || inject_emfile(100));
            let got = ask(&settings);
            inject_emfile(0);
            assert!(got.contains(TOO_MANY_OPEN_FILES) && !is_waiting(&path), "index: {has_index}: {got}");
            assert_eq!(known(), None);
            // Only the first time.
            before("facts", &path, || inject_emfile(100));
            let got = ask(&settings);
            assert!(got == want && !is_waiting(&path), "index: {has_index}: {got}");
            let truth = Some(vec![(vec!["/w/shut".to_owned()], vec!["claude:origin".to_owned()])]);
            assert_eq!(known(), truth, "index: {has_index}");
            assert_eq!(ask(&settings), want);
        }
    }
}
