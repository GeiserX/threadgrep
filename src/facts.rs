//! The memory of `serve` for what the survey learns about a transcript, beside its text.
//!
//! A computer can hold many gigabytes of subagents that nobody asked for. The survey
//! needs to know only where they belong: this remembers it, when the config names a
//! folder. It never holds a rule, a verdict, a title or a message. So a changed rule
//! has nothing old to find here, and [`crate::gate::Gate::check`] still reads the
//! transcripts of all that it lets through.

use crate::context::{Ctx, Lost};
use crate::index::fnv;
use crate::model::Conversation;
use crate::sources::Unit;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::HashMap;
use std::fs::Metadata;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Raise it when the meaning of anything in the file changes.
const FORMAT: u32 = 4;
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

/// Only this account may have written it, and may read it.
fn is_own(meta: &Metadata) -> bool {
    meta.uid() == nix::unistd::getuid().as_raw() && meta.mode() & 0o077 == 0
}

fn key(source: &str, unit: &Unit) -> Option<String> {
    Some(format!("{source}:{}", unit.path.to_str()?))
}

/// Whether the last change was so long before `now` that the next one gets another time. A
/// time that is still to come tells nothing.
pub fn is_settled(&(.., written, changed): &Stamp, now: SystemTime) -> bool {
    let now = now.duration_since(UNIX_EPOCH).map_or(0, |now| now.as_nanos() as i128);
    now - written > SETTLED && now - changed > SETTLED
}

/// A state of a file, from before it was read.
pub struct Before(Stamp);

impl Before {
    pub fn new(path: &Path) -> Option<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_nanos() as i128;
        let stamp = stamp(&path.metadata().ok()?);
        (now - stamp.4 > SETTLED).then_some(Self(stamp))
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

    /// Remembers a file that was read to its end, without loss, while it did not change.
    pub fn put(&self, source: &str, unit: &Unit, before: Option<Before>, found: Vec<Cached>, ctx: &Ctx) {
        let is_whole = !ctx.expired() && ctx.lost() == Lost::default();
        let after = unit.path.metadata().ok().map(|m| stamp(&m));
        let (Some(key), Some(Before(stamp)), true) = (key(source, unit), before, is_whole) else { return };
        if after != Some(stamp) {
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
        let part = self.file.with_file_name(format!("facts.{}", std::process::id()));
        let _ = std::fs::remove_file(&part);
        let made = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part);
        let done = made.and_then(|mut f| f.write_all(&bytes)).and_then(|()| std::fs::rename(&part, &self.file));
        if done.is_err() {
            let _ = std::fs::remove_file(&part);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Env;
    use crate::sources::testing::unit_at;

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
        let before = Before(stamp(&path.metadata().unwrap()));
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
}
