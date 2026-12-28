//! The file of the index: a few numbers for each transcript, and a checksum for them.
//!
//! It lies in a folder of its own, which this program makes in the one that the config names
//! and marks as its own. Nothing outside of that folder is ever written or removed, and
//! nothing in it is ever read as a conversation.

use super::{Entry, Pick, State, fnv};
use crate::context::Env;
use nix::unistd::getuid;
use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, Stat, fchmod, fstat, fsync, mkdirat, openat, renameat, statat, unlinkat,
};
use rustix::io::Errno;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The folder of the index, in the one that the config names. The name is reserved: a folder
/// that has it is no place for conversations.
pub const OWN: &str = ".threadgrep-index";
/// Says that this program made the folder. Without it, the folder belongs to somebody else.
const MARK: &str = "made-by-threadgrep";
const MARKED: &[u8] = b"threadgrep made this folder for its search index. See docs/search-index.md\n";
const NAME: &str = "lines.index";
/// Raise it when the meaning of anything in the file changes.
const FORMAT: u32 = 1;
const MAGIC: &[u8; 8] = b"tg-lines";
/// The whole file is in memory during a search. So much is enough for 200 000 transcripts.
/// What does not fit is not remembered.
const MAX: u64 = if cfg!(test) { 1 << 20 } else { 64 << 20 };
/// The length of a [`header`].
const HEAD: usize = 24;
/// The head of an entry: its key, checksum and length.
const FRAME: usize = 24;
/// Nobody writes for so long.
const STALE: Duration = Duration::from_secs(3600);

/// Whether this path is, or is in, a folder that only an index has. No search reads it, also
/// when the index is off or damaged. A file with the name is like all others.
pub fn is_reserved(path: &Path, is_folder: bool) -> bool {
    let folder = if is_folder { Some(path) } else { path.parent() };
    // Many disks do not tell upper from lower case.
    folder.is_some_and(|f| f.components().any(|part| part.as_os_str().eq_ignore_ascii_case(OWN)))
}

/// How each file begins that this program writes: [`MAGIC`], what [`head`] says, and a
/// checksum for both.
fn header(head: u64) -> [u8; HEAD] {
    let mut out = [0; HEAD];
    out[..8].copy_from_slice(MAGIC);
    out[8..16].copy_from_slice(&head.to_le_bytes());
    let sum = fnv(&[&out[..16]]);
    out[16..].copy_from_slice(&sum.to_le_bytes());
    out
}

/// Whether this program wrote the file, or another version of it did.
fn has_header(mut file: File) -> bool {
    let mut start = [0; HEAD];
    file.read_exact(&mut start).is_ok() && number(&start[8..]).is_some_and(|head| start == header(head))
}

/// The name of the file while this program writes it. Nobody else can know it before.
fn part() -> String {
    let random = || RandomState::new().build_hasher().finish();
    format!("{NAME}.{:016x}{:016x}.part", random(), random())
}

fn is_part(name: &str) -> bool {
    let id = name.strip_prefix(NAME).and_then(|n| n.strip_prefix('.')).and_then(|n| n.strip_suffix(".part"));
    id.is_some_and(|id| id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// What the system says about a file or a folder.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    id: (u64, u64),
    /// With the kind.
    mode: u32,
    account: u32,
    links: u64,
}

impl Look {
    // The types are other ones on each system.
    #[allow(clippy::unnecessary_cast)]
    fn new(s: &Stat) -> Self {
        Self {
            id: (s.st_dev as u64, s.st_ino as u64),
            mode: s.st_mode as u32,
            account: s.st_uid,
            links: s.st_nlink as u64,
        }
    }

    fn of(file: &File) -> io::Result<Self> {
        Ok(Self::new(&fstat(file)?))
    }

    /// Of this account, of this kind and with exactly this mode.
    #[allow(clippy::unnecessary_cast)]
    fn is(&self, kind: FileType, mode: u32) -> bool {
        self.account == getuid().as_raw() && self.mode == kind.as_raw_mode() as u32 | mode
    }

    /// A file as this program makes it. One with a second name is also somewhere else.
    fn is_own(&self) -> bool {
        self.is(FileType::RegularFile, 0o600) && self.links == 1
    }
}

/// Opens something in a folder, and never through a link.
fn open_in(folder: &File, name: &str, flags: OFlags) -> io::Result<File> {
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat(folder, name, flags, Mode::RUSR | Mode::WUSR)?.into())
}

/// What is in a folder with this name.
fn look(folder: &File, name: &str) -> io::Result<Look> {
    Ok(Look::new(&statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)?))
}

/// A new file, which only this account can open.
fn create(folder: &File, name: &str) -> io::Result<File> {
    let file = open_in(folder, name, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)?;
    fchmod(&file, Mode::RUSR | Mode::WUSR)?;
    Ok(file)
}

/// Removes a file that this program has just made, while the name still leads to it.
fn take_back(folder: &File, name: &str, file: &File) {
    if look(folder, name).is_ok_and(|named| Look::of(file).is_ok_and(|own| own == named)) {
        let _ = unlinkat(folder, name, AtFlags::empty());
    }
}

/// Removes a folder, while its name leads to it and nothing is in it.
fn remove_folder(above: &File, handle: &File) -> bool {
    look(above, OWN).is_ok_and(|named| Look::of(handle).is_ok_and(|own| own == named))
        && unlinkat(above, OWN, AtFlags::REMOVEDIR).is_ok()
}

fn put_mark(handle: &File) -> io::Result<()> {
    let mut file = create(handle, MARK)?;
    file.write_all(MARKED).inspect_err(|_| take_back(handle, MARK, &file))
}

/// The folder that the config names. It is the user's, so it may be a link.
fn above(path: &Path) -> Result<Option<File>, String> {
    match OpenOptions::new().read(true).custom_flags(OFlags::DIRECTORY.bits() as i32).open(path) {
        Ok(folder) => Ok(Some(folder)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The folder of the index, opened once and checked. Everything in it is reached through
/// this handle, so another folder that takes its name changes nothing.
pub struct Folder {
    path: PathBuf,
    above: File,
    handle: File,
}

impl Folder {
    /// The folder of the index in this one. Both are made when they are not there.
    pub fn make(parent: &Path) -> Result<Self, String> {
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent);
        let cannot = || "it cannot be made".to_owned();
        let above = above(parent)?.ok_or_else(cannot)?;
        match mkdirat(&above, OWN, Mode::RWXU) {
            Ok(()) => Self::begin(&above, parent).map_err(|e| e.to_string())?,
            // Whose it is, the mark says.
            Err(Errno::EXIST) => {}
            Err(e) => return Err(e.to_string()),
        }
        Self::open(parent)?.ok_or_else(cannot)
    }

    /// Marks the folder that was just made. When that fails, nothing stays.
    fn begin(above: &File, _parent: &Path) -> io::Result<()> {
        #[cfg(test)]
        super::tests::meanwhile("made", _parent);
        let handle = open_in(above, OWN, OFlags::RDONLY | OFlags::DIRECTORY)?;
        if !names(&handle)?.is_empty() {
            // Another one took its name.
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mark = || {
            fchmod(&handle, Mode::RWXU)?;
            put_mark(&handle)
        };
        mark().inspect_err(|_| {
            remove_folder(above, &handle);
        })
    }

    /// `None` when there is nothing with this name.
    pub fn open(parent: &Path) -> Result<Option<Self>, String> {
        let Some(above) = above(parent)? else { return Ok(None) };
        let handle = match open_in(&above, OWN, OFlags::RDONLY | OFlags::DIRECTORY) {
            Ok(handle) => handle,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e)
                if [Errno::LOOP, Errno::NOTDIR]
                    .map(Errno::raw_os_error)
                    .iter()
                    .any(|n| e.raw_os_error() == Some(*n)) =>
            {
                return Err("it is not a folder, or it is a link to one".into());
            }
            Err(e) => return Err(e.to_string()),
        };
        let folder = Self { path: parent.join(OWN), above, handle };
        folder.check()?;
        Ok(Some(folder))
    }

    /// Only this account can open the folder, it still has its name, and this program made
    /// it. That can change at any time, so it is asked before each step.
    fn check(&self) -> Result<(), String> {
        let own = Look::of(&self.handle).map_err(|e| e.to_string())?;
        if !own.is(FileType::Directory, 0o700) {
            return Err("it is not a folder that only your account can open. Make it private with chmod 700".into());
        }
        let named = self.path.symlink_metadata().map_err(|e| e.to_string())?;
        if (named.dev(), named.ino()) != own.id {
            return Err("another folder took its place".into());
        }
        let mut mark = Vec::new();
        let read = self.own(MARK).and_then(|f| f.take(MARKED.len() as u64 + 1).read_to_end(&mut mark));
        if read.is_err() || mark != MARKED {
            return Err(format!(
                "threadgrep did not make this folder, or its file {MARK} was changed. So it stays as it is. \
                 Remove it, or name another folder"
            ));
        }
        Ok(())
    }

    /// Opens a file of this program.
    fn own(&self, name: &str) -> io::Result<File> {
        // To open a pipe would wait for a writer.
        let file = open_in(&self.handle, name, OFlags::RDONLY | OFlags::NONBLOCK)?;
        let own = Look::of(&file)?;
        if !own.is_own() || look(&self.handle, name)? != own {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(file)
    }

    /// Removes a file if it is one of ours. False when it is something else.
    fn remove(&self, name: &str) -> Result<bool, String> {
        self.check()?;
        match look(&self.handle, name) {
            Ok(s) if s.is_own() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(true),
            _ => return Ok(false),
        }
        match unlinkat(&self.handle, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(true),
            Err(e) => Err(e.to_string()),
        }
    }

    /// An index may only take the place of another one, or of nothing.
    fn is_free(&self) -> io::Result<()> {
        if look(&self.handle, NAME).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
            return Ok(());
        }
        has_header(self.own(NAME)?).then_some(()).ok_or_else(|| ErrorKind::PermissionDenied.into())
    }

    /// Something is in the place of the index that this program will not replace.
    pub fn is_taken(&self) -> bool {
        self.is_free().is_err()
    }

    /// Removes the parts that programs left which were stopped while they wrote. One without
    /// a whole header can be something else, and stays until somebody deletes the index.
    pub fn tidy(&self) {
        let is_stale =
            |f: &File| f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > STALE));
        for name in names(&self.handle).unwrap_or_default().iter().filter(|n| is_part(n)) {
            if self.own(name).is_ok_and(|f| is_stale(&f) && has_header(f)) {
                let _ = self.remove(name);
            }
        }
    }

    /// Deletes the index. Tells the names of what stays, because this program did not make it.
    pub fn delete(self) -> Result<Vec<String>, String> {
        let mut left = Vec::new();
        for name in names(&self.handle).map_err(|e| e.to_string())? {
            if name != MARK && !((name == NAME || is_part(&name)) && self.remove(&name)?) {
                left.push(name);
            }
        }
        left.sort();
        if left.is_empty() && self.remove(MARK)? {
            #[cfg(test)]
            super::tests::meanwhile("unmarked", &self.path);
            if !remove_folder(&self.above, &self.handle) {
                // A search has begun to write. The folder is still ours.
                let _ = put_mark(&self.handle);
            }
        }
        Ok(left)
    }

    /// The size of the index and when it was written.
    pub fn about(&self) -> Option<(u64, i64)> {
        let meta = self.own(NAME).ok()?.metadata().ok()?;
        Some((meta.len(), meta.mtime() * 1000))
    }
}

fn names(folder: &File) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    for entry in Dir::read_from(folder)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name != "." && name != ".." {
            out.push(name);
        }
    }
    Ok(out)
}

/// The index in the folder that the config names.
pub fn file(parent: &Path) -> PathBuf {
    parent.join(OWN).join(NAME)
}

/// Another program, also one with the same version, can read a transcript in another way.
pub fn head(env: &Env) -> Option<u64> {
    let program = State::new(&std::env::current_exe().and_then(std::fs::metadata).ok()?);
    let home = std::fs::metadata(&env.home).ok()?;
    let host = nix::sys::utsname::uname().ok()?;
    let about = format!("{FORMAT} {} {program:?} {} {}", env!("CARGO_PKG_VERSION"), home.dev(), home.ino());
    Some(fnv(&[about.as_bytes(), env.home.as_os_str().as_encoded_bytes(), host.nodename().as_encoded_bytes()]))
}

/// An index as it was read. An entry is looked at when somebody asks for it.
#[derive(Default)]
pub struct Stored {
    bytes: Vec<u8>,
    /// Where the entry of a key begins and ends, without its head.
    places: HashMap<u64, (usize, usize)>,
}

fn number(bytes: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?))
}

impl Stored {
    pub fn read(folder: &Folder, head: u64) -> Option<Self> {
        folder.check().ok()?;
        let from = folder.own(NAME).ok()?;
        let len = from.metadata().ok().map(|m| m.len()).filter(|len| *len <= MAX)?;
        let mut bytes = Vec::with_capacity(len as usize);
        from.take(len).read_to_end(&mut bytes).ok()?;
        if bytes.get(..HEAD)? != header(head) {
            return None;
        }
        let mut places = HashMap::new();
        let mut at = HEAD;
        while let Some((key, len)) = bytes.get(at..).and_then(|b| Some((number(b)?, number(b.get(16..)?)?))) {
            let begin = at + FRAME;
            let Some(end) = usize::try_from(len).ok().and_then(|n| begin.checked_add(n)) else { break };
            if end > bytes.len() {
                break;
            }
            places.insert(key, (begin, end));
            at = end;
        }
        Some(Self { bytes, places })
    }

    fn raw(&self, key: u64) -> Option<&[u8]> {
        let (begin, end) = *self.places.get(&key)?;
        let body = &self.bytes[begin..end];
        (number(&self.bytes[begin - 16..])? == fnv(&[&key.to_le_bytes(), body])).then_some(body)
    }

    pub fn get(&self, key: u64) -> Option<Entry> {
        decode(self.raw(key)?)
    }

    /// Also when it is damaged.
    pub fn has(&self, key: u64) -> bool {
        self.places.contains_key(&key)
    }

    pub fn keys(&self) -> impl Iterator<Item = &u64> {
        self.places.keys()
    }

    pub fn len(&self) -> usize {
        self.places.len()
    }
}

fn put(out: &mut Vec<u8>, mut n: u64) {
    while n > 0x7f {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn take(from: &mut &[u8]) -> Option<u64> {
    let mut n = 0;
    for shift in (0..64).step_by(7) {
        let (first, rest) = from.split_first()?;
        *from = rest;
        n |= u64::from(first & 0x7f) << shift;
        if first & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}

/// An entry as it is in the file, without its head.
pub fn encode(e: &Entry) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + 6 * e.lines.len());
    [e.state.dev, e.state.ino, e.state.len].iter().for_each(|n| out.extend(n.to_le_bytes()));
    [e.state.written, e.state.changed].iter().for_each(|n| out.extend(n.to_le_bytes()));
    put(&mut out, e.longest);
    let (mut end, mut last) = (0, 0);
    for p in &e.lines {
        put(&mut out, p.at - end);
        put(&mut out, p.len);
        put(&mut out, p.number - last);
        (end, last) = (p.at + p.len, p.number);
    }
    out.shrink_to_fit();
    out
}

/// How much room entries have in the file, and how much this one needs.
pub const ROOM: u64 = MAX - HEAD as u64;

pub fn room_of(body: &[u8]) -> u64 {
    (FRAME + body.len()) as u64
}

fn decode(bytes: &[u8]) -> Option<Entry> {
    let (state, mut rest) = bytes.split_at_checked(56)?;
    let time = |at: usize| Some(i128::from_le_bytes(state.get(at..at + 16)?.try_into().ok()?));
    let state = State {
        dev: number(state)?,
        ino: number(&state[8..])?,
        len: number(&state[16..])?,
        written: time(24)?,
        changed: time(40)?,
    };
    let longest = take(&mut rest)?;
    let mut lines = Vec::new();
    let (mut end, mut last) = (0u64, 0u64);
    while !rest.is_empty() {
        let (gap, len, more) = (take(&mut rest)?, take(&mut rest)?, take(&mut rest)?);
        let p = Pick { at: end.checked_add(gap)?, len, number: last.checked_add(more)? };
        end = p.at.checked_add(len)?;
        last = p.number;
        lines.push(p);
    }
    Some(Entry { state, longest, lines })
}

/// Writes the whole index beside the old one and then puts it in its place. A reader never
/// sees half of it. When two write at the same time, one of them wins. After the deadline,
/// the old one stays.
pub fn write(
    folder: &Folder,
    head: u64,
    old: &Stored,
    new: &HashMap<u64, Option<Vec<u8>>>,
    present: &HashSet<u64>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let refused = |_| io::Error::from(ErrorKind::PermissionDenied);
    let in_time = || match deadline {
        Some(d) if Instant::now() >= d => Err(io::Error::from(ErrorKind::TimedOut)),
        _ => Ok(()),
    };
    folder.check().map_err(refused)?;
    // Only to save the work: what counts is the look before the last step.
    folder.is_free()?;
    let part = part();
    let file = create(&folder.handle, &part)?;
    let make = || {
        // At once, so that what is left of an interrupted writing can be told from other files.
        (&file).write_all(&header(head))?;
        #[cfg(test)]
        super::tests::meanwhile("begun", &folder.path);
        let mut to = io::BufWriter::new(&file);
        let mut left = ROOM;
        let mut add = |key: u64, body: &[u8]| {
            let Some(rest) = left.checked_sub(room_of(body)) else { return Ok(()) };
            left = rest;
            in_time()?;
            to.write_all(&key.to_le_bytes())?;
            to.write_all(&fnv(&[&key.to_le_bytes(), body]).to_le_bytes())?;
            to.write_all(&(body.len() as u64).to_le_bytes())?;
            to.write_all(body)
        };
        for (key, body) in new.iter().filter(|(k, _)| present.contains(k)) {
            if let Some(body) = body {
                add(*key, body)?;
            }
        }
        for key in old.places.keys().filter(|k| present.contains(k) && !new.contains_key(k)) {
            if let Some(body) = old.raw(*key) {
                add(*key, body)?;
            }
        }
        to.flush()?;
        // After a power cut, a file without its start would keep the place. Not every disk
        // can do this.
        let _ = fsync(&file);
        #[cfg(test)]
        super::tests::meanwhile("written", &folder.path);
        in_time()?;
        // The last look at everything that the next step depends on.
        folder.check().map_err(refused)?;
        let own = Look::of(&file)?;
        if !own.is_own() || look(&folder.handle, &part)? != own {
            return Err(ErrorKind::PermissionDenied.into());
        }
        folder.is_free()?;
        Ok(renameat(&folder.handle, part.as_str(), &folder.handle, NAME)?)
    };
    make().inspect_err(|_| take_back(&folder.handle, &part, &file))
}

#[cfg(test)]
mod tests {
    use super::super::tests::before;
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn entry(lines: u64) -> Option<Entry> {
        let state = State { dev: 1, ino: 2, len: 3, written: 4, changed: 5 };
        let lines = (0..lines).map(|n| Pick { number: n + 1, at: n * 300, len: 200 }).collect();
        Some(Entry { state, longest: 200, lines })
    }

    fn encoded(lines: u64) -> Option<Vec<u8>> {
        entry(lines).map(|e| encode(&e))
    }

    fn put_one(folder: &Folder, deadline: Option<Instant>) -> io::Result<()> {
        write(folder, 7, &Stored::default(), &HashMap::from([(1, encoded(3))]), &HashSet::from([1]), deadline)
    }

    fn names(path: &Path) -> Vec<String> {
        let mut all: Vec<_> =
            std::fs::read_dir(path).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }

    #[test]
    fn a_folder_that_opens_while_it_is_used_gets_nothing() {
        let home = tempfile::tempdir().unwrap();
        let folder = Folder::make(&home.path().join("index")).unwrap();
        let path = folder.path.clone();
        let mode = |mode| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        mode(0o755);
        assert!(put_one(&folder, None).is_err() && names(&path) == [MARK]);
        // Now it happens after the first look.
        mode(0o700);
        let own = path.clone();
        before("written", &path, move || {
            assert!(names(&own).iter().any(|n| is_part(n)), "{:?}", names(&own));
            std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
        });
        assert!(put_one(&folder, None).is_err());
        assert_eq!(names(&path), [MARK]);
        mode(0o700);
        put_one(&folder, None).unwrap();
        assert_eq!(names(&path), [NAME, MARK]);
        assert_eq!(Stored::read(&folder, 7).unwrap().get(1), entry(3));
        // With any other mode, it is neither read nor deleted, through the same handle too.
        for other in [0o755, 0o500, 0o600, 0o1700] {
            mode(other);
            assert!(Stored::read(&folder, 7).is_none(), "{other:o}");
            assert!(folder.remove(NAME).is_err(), "{other:o}");
            assert!(Folder::open(&home.path().join("index")).is_err(), "{other:o}");
        }
        mode(0o755);
        assert!(folder.delete().is_err());
        mode(0o700);
        assert_eq!(names(&path), [NAME, MARK]);
    }

    /// Only the mark says whose a folder is. Its name, its account and its mode do not.
    #[test]
    fn a_folder_without_the_mark_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let parent = home.path().join("index");
        let path = parent.join(OWN);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mark = path.join(MARK);
        assert!(Folder::make(&parent).is_err() && names(&path).is_empty());
        let put = |bytes: &[u8], mode| {
            let _ = std::fs::remove_file(&mark);
            std::fs::write(&mark, bytes).unwrap();
            std::fs::set_permissions(&mark, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        for (what, bytes, mode) in [
            ("empty", &b""[..], 0o600),
            ("longer", &[MARKED, &b"."[..]].concat()[..], 0o600),
            ("open to others", MARKED, 0o644),
        ] {
            put(bytes, mode);
            assert!(Folder::make(&parent).is_err(), "{what}");
            assert_eq!(std::fs::read(&mark).unwrap(), bytes, "{what}");
        }
        put(MARKED, 0o600);
        let folder = Folder::make(&parent).unwrap();
        put_one(&folder, None).unwrap();
        // It can go at any time.
        std::fs::remove_file(&mark).unwrap();
        assert!(Stored::read(&folder, 7).is_none() && put_one(&folder, None).is_err());
        assert!(folder.remove(NAME).is_err() && folder.delete().is_err());
        assert_eq!(names(&path), [NAME]);
    }

    /// Something can take the place of the index, or of the file that will become it, while
    /// that is written.
    #[test]
    fn only_an_index_is_replaced_and_only_by_the_file_that_was_written() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let folder = Folder::make(&home.path().join("index")).unwrap();
        let (path, other) = (folder.path.clone(), home.path().join("other"));
        let name = path.join(NAME);
        let mode = |path: &Path, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        std::fs::write(&other, "keep").unwrap();
        mode(&other, 0o600);
        let part_in = |path: &Path| path.join(names(path).into_iter().find(|n| is_part(n)).unwrap());
        for old in [false, true] {
            let kept = || std::fs::read(&other).unwrap() == b"keep" && other.metadata().unwrap().nlink() == 1;
            for case in 0..6 {
                let _ = std::fs::remove_file(&name);
                if old {
                    put_one(&folder, None).unwrap();
                }
                let (dir, file, target) = (path.clone(), name.clone(), other.clone());
                before("written", &path, move || {
                    let part = part_in(&dir);
                    let _ = if case < 4 { std::fs::remove_file(&file) } else { std::fs::remove_file(&part) };
                    match case {
                        0 | 1 => {
                            std::fs::write(&file, "of somebody else").unwrap();
                            mode(&file, [0o600, 0o644][case]);
                        }
                        2 => symlink(&target, &file).unwrap(),
                        3 => std::fs::hard_link(&target, &file).unwrap(),
                        4 => symlink(&target, &part).unwrap(),
                        _ => std::fs::rename(&target, &part).unwrap(),
                    }
                });
                assert!(put_one(&folder, None).is_err(), "case {case}");
                match case {
                    0 | 1 => assert_eq!(std::fs::read(&name).unwrap(), b"of somebody else", "case {case}"),
                    2 => assert!(name.is_symlink() && kept()),
                    3 => {
                        assert_eq!(std::fs::read(&name).unwrap(), b"keep");
                        std::fs::remove_file(&name).unwrap();
                        assert!(kept());
                    }
                    4 => {
                        assert!(!name.is_symlink() && part_in(&path).is_symlink() && kept());
                        std::fs::remove_file(part_in(&path)).unwrap();
                    }
                    _ => {
                        assert_eq!(std::fs::read(part_in(&path)).unwrap(), b"keep", "it was in the place of our part");
                        std::fs::rename(part_in(&path), &other).unwrap();
                    }
                }
                assert!(!names(&path).iter().any(|n| is_part(n)), "case {case}: {:?}", names(&path));
                if case >= 4 {
                    assert_eq!(name.exists(), old, "case {case}");
                }
            }
        }
        // What is there from the start stays too, and is known as something else. That it
        // begins like an index is not enough.
        put_one(&folder, None).unwrap();
        let good = std::fs::read(&name).unwrap();
        let notes = [MAGIC, &b"\nnotes that somebody wrote about lines"[..]].concat();
        for other in [b"of somebody else", &notes[..], b"", MAGIC, &good[..HEAD - 1]] {
            std::fs::remove_file(&name).unwrap();
            std::fs::write(&name, other).unwrap();
            mode(&name, 0o600);
            assert!(folder.is_taken() && put_one(&folder, None).is_err(), "{other:?}");
            assert_eq!(std::fs::read(&name).unwrap(), other);
        }
        // One of another version has a whole header too.
        std::fs::write(&name, header(8)).unwrap();
        assert!(!folder.is_taken() && Stored::read(&folder, 7).is_none());
        put_one(&folder, None).unwrap();
        assert!(std::fs::read(&name).unwrap() == good);
    }

    /// A program can be stopped at any moment.
    #[test]
    fn a_part_can_be_told_from_other_files_from_the_start() {
        let home = tempfile::tempdir().unwrap();
        let folder = Folder::make(&home.path().join("index")).unwrap();
        let (path, left) = (folder.path.clone(), folder.path.join(format!("{NAME}.{:032x}.part", 1)));
        let to = left.clone();
        before("begun", &folder.path, move || {
            let part = names(&path).into_iter().find(|n| is_part(n)).unwrap();
            std::fs::copy(path.join(part), to).unwrap();
        });
        put_one(&folder, None).unwrap();
        assert_eq!(std::fs::read(&left).unwrap(), header(7));
        folder.tidy();
        assert!(left.exists(), "its program can still write");
        File::open(&left).unwrap().set_modified(std::time::SystemTime::now() - 2 * STALE).unwrap();
        folder.tidy();
        assert_eq!(names(&folder.path), [NAME, MARK]);
    }

    #[test]
    fn a_folder_that_takes_its_name_is_not_deleted() {
        let home = tempfile::tempdir().unwrap();
        let parent = home.path().join("index");
        let folder = Folder::make(&parent).unwrap();
        put_one(&folder, None).unwrap();
        let (path, moved) = (folder.path.clone(), home.path().join("moved"));
        std::fs::rename(&path, &moved).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(folder.delete().is_err());
        assert!(path.is_dir() && names(&moved) == [NAME, MARK]);
        // A file with a second name is also somewhere else, and stays.
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&moved, &path).unwrap();
        std::fs::hard_link(path.join(NAME), home.path().join("second")).unwrap();
        let folder = Folder::make(&parent).unwrap();
        assert!(Stored::read(&folder, 7).is_none());
        assert_eq!(folder.delete().unwrap(), [NAME]);
        std::fs::remove_file(home.path().join("second")).unwrap();
        assert_eq!(Folder::make(&parent).unwrap().delete().unwrap(), [""; 0]);
        assert!(parent.is_dir() && !path.exists());
    }

    /// A search that writes while the index is deleted keeps nobody from using it later.
    #[test]
    fn a_folder_that_cannot_be_deleted_keeps_its_mark() {
        let home = tempfile::tempdir().unwrap();
        let parent = home.path().join("index");
        let folder = Folder::make(&parent).unwrap();
        let path = folder.path.clone();
        let late = path.join("late");
        before("unmarked", &path, move || std::fs::write(late, "x").unwrap());
        assert_eq!(folder.delete().unwrap(), [""; 0]);
        assert_eq!(names(&path), ["late", MARK]);
        assert!(Folder::make(&parent).is_ok());
    }

    /// The same moments when another folder takes the name.
    #[test]
    fn another_folder_is_neither_marked_nor_removed() {
        let home = tempfile::tempdir().unwrap();
        let (parent, away) = (home.path().join("index"), home.path().join("away"));
        let path = parent.join(OWN);
        let swap = |files: &'static [&'static str]| {
            let (path, away) = (path.clone(), away.clone());
            move || {
                std::fs::rename(&path, &away).unwrap();
                std::fs::create_dir(&path).unwrap();
                files.iter().for_each(|name| std::fs::write(path.join(name), "x").unwrap());
            }
        };
        before("made", &parent, swap(&["notes"]));
        assert!(Folder::make(&parent).is_err());
        assert_eq!(names(&path), ["notes"]);
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::remove_dir_all(&away).unwrap();
        let folder = Folder::make(&parent).unwrap();
        before("unmarked", &path, swap(&[]));
        assert_eq!(folder.delete().unwrap(), [""; 0]);
        assert!(path.is_dir() && names(&path).is_empty());
    }

    #[test]
    fn another_folder_with_its_name_is_not_used() {
        let home = tempfile::tempdir().unwrap();
        let (parent, away) = (home.path().join("index"), home.path().join("away"));
        let path = parent.join(OWN);
        let swap = |path: &Path, away: &Path| {
            std::fs::rename(path, away).unwrap();
            std::fs::create_dir(path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        let folder = Folder::make(&parent).unwrap();
        put_one(&folder, None).unwrap();
        swap(&path, &away);
        std::fs::copy(away.join(NAME), path.join(NAME)).unwrap();
        assert!(Stored::read(&folder, 7).is_none());
        std::fs::remove_file(path.join(NAME)).unwrap();
        assert!(put_one(&folder, None).is_err());
        assert_eq!((names(&path), names(&away)), (vec![], vec![NAME.to_owned(), MARK.to_owned()]));
        // The same between the writing and the last step.
        std::fs::remove_dir_all(&path).unwrap();
        let folder = Folder::make(&parent).unwrap();
        let (own, other) = (path.clone(), home.path().join("other"));
        before("written", &path, move || swap(&own, &other));
        assert!(put_one(&folder, None).is_err());
        assert_eq!((names(&path), names(&home.path().join("other"))), (vec![], vec![MARK.to_owned()]));
    }

    #[test]
    fn an_index_has_a_limit() {
        let home = tempfile::tempdir().unwrap();
        let folder = Folder::make(&home.path().join("index")).unwrap();
        let new: HashMap<u64, Option<Vec<u8>>> = (1..=4).map(|key| (key, encoded(80_000))).collect();
        write(&folder, 7, &Stored::default(), &new, &(1..=4).collect(), None).unwrap();
        let stored = Stored::read(&folder, 7).expect("what is written can be read");
        assert!(folder.about().unwrap().0 <= MAX);
        assert_eq!((stored.len(), stored.keys().filter(|k| stored.get(**k) == entry(80_000)).count()), (3, 3));
        // The rest of the file is not read before its size is known.
        let file = OpenOptions::new().append(true).open(folder.path.join(NAME)).unwrap();
        file.set_len(MAX).unwrap();
        assert!(Stored::read(&folder, 7).is_some());
        file.set_len(MAX + 1).unwrap();
        assert!(Stored::read(&folder, 7).is_none());
    }

    #[test]
    fn after_the_deadline_the_old_index_stays() {
        let home = tempfile::tempdir().unwrap();
        let folder = Folder::make(&home.path().join("index")).unwrap();
        put_one(&folder, None).unwrap();
        let old = std::fs::read(folder.path.join(NAME)).unwrap();
        let write = |deadline| {
            let new = HashMap::from([(2, encoded(9))]);
            write(&folder, 7, &Stored::default(), &new, &HashSet::from([2]), Some(deadline))
        };
        assert!(write(Instant::now()).is_err());
        let soon = Duration::from_millis(300);
        before("written", &folder.path, move || std::thread::sleep(soon));
        assert!(write(Instant::now() + soon).is_err());
        assert_eq!(names(&folder.path), [NAME, MARK]);
        assert!(std::fs::read(folder.path.join(NAME)).unwrap() == old);
        write(Instant::now() + Duration::from_secs(60)).unwrap();
        assert!(std::fs::read(folder.path.join(NAME)).unwrap() != old);
    }
}
