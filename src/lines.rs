//! Reads text files line by line, compressed or not, with a cap on line size.

use crate::facts::{Stamp, is_settled, stamp};
use crate::handles::Direct;
use crate::index::Pick;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::Metadata;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

/// A longer line is skipped and counted. A tool result with an embedded
/// image makes a long line, but one far below this.
pub const MAX_LINE: usize = 64 << 20;
pub const MAX_UNPACKED: u64 = 4096 << 20;

/// What stops the reading of one file.
#[derive(Clone, Copy, Debug)]
pub struct Guard {
    pub deadline: Option<Instant>,
    pub max_unpacked: u64,
}

/// Checks the time and the size at every step, because a small compressed file
/// can unpack to any size without a single line break.
struct Guarded<R> {
    inner: R,
    left: Option<u64>,
    deadline: Option<Instant>,
}

impl<R: Read> Read for Guarded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let n = self.inner.read(buf)?;
        if let Some(left) = &mut self.left {
            *left = left.checked_sub(n as u64).ok_or(io::ErrorKind::FileTooLarge)?;
        }
        Ok(n)
    }
}

/// A decompressor with the limits of `guard`.
pub fn unpacked<R: Read>(decoder: R, guard: Guard) -> impl Read + use<R> {
    Guarded { inner: decoder, left: Some(guard.max_unpacked), deadline: guard.deadline }
}

/// Why a file was not read to its end.
pub fn why(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::FileTooLarge => "it unpacks to more than limits.unpacked_mb".into(),
        io::ErrorKind::TimedOut => "the time limit passed".into(),
        kind => kind.to_string(),
    }
}

thread_local! {
    /// Kept between files. Growing a new buffer for every file with a long
    /// line kept hundreds of megabytes in use on a large history.
    static SPARE: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

impl Drop for Lines {
    fn drop(&mut self) {
        SPARE.set(std::mem::take(&mut self.buf));
    }
}

pub struct Lines {
    reader: Box<dyn BufRead + Send>,
    buf: Vec<u8>,
    number: u64,
    /// Where the last line begins and where the next one does.
    place: (u64, u64),
    longest: u64,
    max: usize,
}

pub enum Line<'a> {
    /// `ended` is false for a last line without a line break, which usually
    /// means that the program is still writing it.
    Text {
        number: u64,
        bytes: &'a [u8],
        ended: bool,
    },
    TooLong {
        number: u64,
    },
}

/// Whether [`open`] would unpack a file that begins like this.
pub fn is_compressed(magic: &[u8; 4]) -> bool {
    matches!(magic, [0x1f, 0x8b, ..] | [0x28, 0xb5, 0x2f, 0xfd])
}

/// A file or a folder at the moment when it was opened, before anything was read.
pub struct Opened {
    path: PathBuf,
    /// None when it could not be opened.
    state: Option<Stamp>,
    /// Asked at that moment: later, a change right after it would look old enough too.
    is_settled: bool,
}

thread_local! {
    /// What this thread opened, while [`watched`] runs.
    static OPENED: RefCell<Option<Vec<Opened>>> = const { RefCell::new(None) };
}

/// Tells what `read` opened: transcripts, packs, the files beside them, and the folders whose
/// names it listed. Databases are not among them.
pub fn watched<T>(read: impl FnOnce() -> T) -> (T, Vec<Opened>) {
    let before = OPENED.replace(Some(Vec::new()));
    let out = read();
    (out, OPENED.replace(before).unwrap_or_default())
}

/// Opens something and remembers it for [`watched`]. `open` also gives its state.
pub fn opened<T>(path: &Path, open: impl FnOnce() -> io::Result<(T, Metadata)>) -> io::Result<T> {
    let now = SystemTime::now();
    let (out, state) = match open() {
        Ok((out, meta)) => (Ok(out), Some(stamp(&meta))),
        Err(e) => (Err(e), None),
    };
    OPENED.with_borrow_mut(|all| {
        let is_settled = state.is_none_or(|state| is_settled(&state, now));
        all.iter_mut().for_each(|all| all.push(Opened { path: path.to_owned(), state, is_settled }));
    });
    out
}

/// True when everything that the first reading opened is certainly the same after the second
/// one, and the second one did not open another file at one of these paths.
pub fn is_unchanged(first: &[Opened], second: &[Opened]) -> bool {
    let now = |path: &Path| path.metadata().ok().map(|meta| stamp(&meta));
    let known: HashMap<&Path, Option<Stamp>> = first.iter().map(|f| (f.path.as_path(), now(&f.path))).collect();
    let is_same = |file: &Opened| known.get(file.path.as_path()).is_none_or(|now| *now == file.state);
    !first.is_empty() && first.iter().all(|f| f.is_settled) && first.iter().chain(second).all(is_same)
}

/// Opens a file, choosing the decompressor from its first bytes and not from
/// its name, so that a renamed file still reads.
pub fn open(path: &Path, guard: Guard) -> io::Result<Box<dyn BufRead + Send>> {
    read(file(path)?, guard)
}

/// Reads a small file that a tool keeps. To open a pipe would wait for a writer.
pub fn small_regular_file(path: &Path) -> io::Result<String> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    small_file(path)
}

/// Reads a small file of settings. A link to something without an end, such as `/dev/zero`,
/// would fill the memory. A pipe is allowed, because a shell gives one for `<(command)`.
pub fn small_file(path: &Path) -> io::Result<String> {
    const MOST: u64 = 4 << 20;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(MOST + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MOST {
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "it is larger than 4 MB"));
    }
    String::from_utf8(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "it is not valid UTF-8"))
}

pub fn file(path: &Path) -> io::Result<Direct> {
    opened(path, || {
        // Asked first, because to open a pipe waits until somebody writes into it.
        if !path.metadata()?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        // Any file can be a database, for example when a pattern of the config matches one.
        let file = Direct::open(path)?;
        let meta = file.file()?.metadata()?;
        Ok((file, meta))
    })
}

pub fn read(mut file: Direct, guard: Guard) -> io::Result<Box<dyn BufRead + Send>> {
    let mut magic = [0u8; 4];
    let mut have = 0;
    while have < 4 {
        match file.read(&mut magic[have..])? {
            0 => break,
            n => have += n,
        }
    }
    file.begins_with(&magic[..have]);
    let whole = io::Cursor::new(magic[..have].to_vec()).chain(file);
    fn buffered(reader: impl Read + Send + 'static) -> Box<dyn BufRead + Send> {
        Box::new(BufReader::with_capacity(1 << 18, reader))
    }
    Ok(match magic {
        [0x1f, 0x8b, ..] => buffered(unpacked(flate2::read::MultiGzDecoder::new(whole), guard)),
        [0x28, 0xb5, 0x2f, 0xfd] => buffered(unpacked(zstd::stream::read::Decoder::new(whole)?, guard)),
        _ => buffered(Guarded { inner: whole, left: None, deadline: guard.deadline }),
    })
}

impl Lines {
    pub fn open(path: &Path, max: usize, guard: Guard) -> io::Result<Self> {
        Ok(Self::new(open(path, guard)?, max))
    }

    pub fn new(reader: Box<dyn BufRead + Send>, max: usize) -> Self {
        Self { reader, buf: SPARE.take(), number: 0, place: (0, 0), longest: 0, max }
    }

    /// The number and the place of the last line, for the index.
    pub fn last(&self) -> Pick {
        Pick { number: self.number, at: self.place.0, len: self.place.1 - self.place.0 }
    }

    /// The length of the longest line so far. This includes the lines that are left out for
    /// their length or because they are blank: with a smaller limit, each of them is reported.
    pub fn longest(&self) -> u64 {
        self.longest
    }

    /// The next non-empty line, or `None` at the end of the file.
    pub fn next_line(&mut self) -> io::Result<Option<Line<'_>>> {
        loop {
            self.buf.clear();
            let (mut ended, mut too_long, mut any) = (false, false, false);
            self.place.0 = self.place.1;
            loop {
                let chunk = match self.reader.fill_buf() {
                    Ok(chunk) => chunk,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                if chunk.is_empty() {
                    break;
                }
                any = true;
                let (take, used) = match memchr::memchr(b'\n', chunk) {
                    Some(i) => {
                        ended = true;
                        (i, i + 1)
                    }
                    None => (chunk.len(), chunk.len()),
                };
                if too_long || self.buf.len() + take > self.max {
                    too_long = true;
                    self.buf.clear();
                } else {
                    self.buf.extend_from_slice(&chunk[..take]);
                }
                self.reader.consume(used);
                self.place.1 += used as u64;
                if ended {
                    break;
                }
            }
            if !any {
                return Ok(None);
            }
            self.number += 1;
            self.longest = self.longest.max(self.place.1 - self.place.0 - u64::from(ended));
            let number = self.number;
            if too_long {
                return Ok(Some(Line::TooLong { number }));
            }
            if self.buf.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            return Ok(Some(Line::Text { number, bytes: &self.buf, ended }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Duration;

    const FREE: Guard = Guard { deadline: None, max_unpacked: MAX_UNPACKED };

    /// Longer than it takes until the last change of a file is old enough.
    const OLD: Duration = Duration::from_millis(2100);

    /// Whether the files `a` and `b` in a folder count as unchanged after two readings of both,
    /// with `wait` before the first one and `between` after it.
    fn is_same(wait: Duration, between: impl Fn(&Path), after: impl Fn(&Path)) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        ["a", "b"].iter().for_each(|name| std::fs::write(folder.join(name), "one\n").unwrap());
        std::thread::sleep(wait);
        let read = || {
            // The third one is never there, and that is a state too.
            let read = |name| open(&folder.join(name), FREE).map(|mut file| io::copy(&mut file, &mut io::sink()));
            watched(|| ["a", "b", "none"].map(|name| read(name).is_ok())).1
        };
        let first = read();
        assert_eq!(first.len(), 3);
        between(&folder);
        let second = read();
        after(&folder);
        is_unchanged(&first, &second)
    }

    #[test]
    fn only_a_file_that_nobody_touched_is_unchanged() {
        type Act<'a> = &'a (dyn Fn(&Path) + Sync);
        let nothing: Act = &|_| ();
        let (none, old) = (Duration::ZERO, OLD);
        // Keeps the size and the time of the last change of the content.
        let rewrite = |path: &Path, text: &str| {
            let time = path.metadata().unwrap().modified().unwrap();
            std::fs::write(path, text).unwrap();
            std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        };
        let swap = |folder: &Path, from: &str, to: &str| {
            std::fs::rename(folder, folder.with_file_name(from)).unwrap();
            let other = folder.with_file_name(to);
            if !other.exists() {
                std::fs::create_dir(&other).unwrap();
                ["a", "b"].iter().for_each(|name| std::fs::write(other.join(name), "two\n").unwrap());
            }
            std::fs::rename(other, folder).unwrap();
        };
        let cases: [(&str, Duration, Act, Act, bool); 9] = [
            ("nothing happens", old, nothing, nothing, true),
            // At the end they look old enough, but a change in between can have the same time.
            ("they are new at the first opening", none, &|_| std::thread::sleep(OLD), nothing, false),
            ("one gets longer", old, &|f| std::fs::write(f.join("a"), "one\ntwo\n").unwrap(), nothing, false),
            ("the other one gets longer", old, &|f| std::fs::write(f.join("b"), "one\ntwo\n").unwrap(), nothing, false),
            ("one is written with its old time", old, &|f| rewrite(&f.join("a"), "two\n"), nothing, false),
            ("one goes", old, &|f| std::fs::remove_file(f.join("a")).unwrap(), nothing, false),
            ("one comes", old, &|f| std::fs::write(f.join("none"), "one\n").unwrap(), nothing, false),
            ("one changes at the end", old, nothing, &|f| rewrite(&f.join("b"), "two\n"), false),
            // The files are the same ones again, and only the second reading saw others.
            ("the folder is another one for a while", old, &|f| swap(f, "x", "y"), &|f| swap(f, "y", "x"), false),
        ];
        std::thread::scope(|s| {
            for (what, wait, between, after, expected) in cases {
                s.spawn(move || assert_eq!(is_same(wait, between, after), expected, "{what}"));
            }
        });
        assert!(!is_unchanged(&[], &[]), "nobody knows what was read");
    }

    /// The time of the content and the time of the entry both have to be old.
    #[test]
    fn a_time_that_is_new_or_still_to_come_is_not_old() {
        let is_same = |time: SystemTime, wait| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a");
            std::fs::File::create(&path).unwrap().set_modified(time).unwrap();
            std::thread::sleep(wait);
            let read = || watched(|| open(&path, FREE).is_ok()).1;
            is_unchanged(&read(), &read())
        };
        let hour = Duration::from_secs(3600);
        assert!(is_same(SystemTime::now() - hour, OLD));
        assert!(!is_same(SystemTime::now() + hour, OLD));
        assert!(!is_same(SystemTime::now() - hour, Duration::ZERO), "the time was set a moment ago");
    }

    /// A folder and a pack are remembered like a file. Without [`watched`], nothing is.
    #[test]
    fn folders_and_packs_are_watched_too() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, pack) = (dir.path().join("folder"), dir.path().join("a.tar.gz"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("note.txt"), "wool").unwrap();
        std::fs::write(&pack, "one").unwrap();
        std::thread::sleep(OLD);
        let ctx = crate::context::Ctx::new(crate::context::Env::default(), None);
        let list = || crate::sources::names_in("claude", &folder, &ctx).len();
        let open_pack = || usize::from(crate::pack::Pack::open(&pack, FREE).is_ok());
        assert_eq!((list(), open_pack()), (1, 1));
        let read = || [watched(list), watched(open_pack)];
        let is_same = |first: &[(usize, Vec<Opened>); 2]| {
            let second = read();
            [0, 1].map(|i| is_unchanged(&first[i].1, &second[i].1))
        };
        let first = read();
        assert_eq!(first.each_ref().map(|(n, all)| (*n, all.len())), [(1, 1), (1, 1)]);
        assert_eq!(is_same(&first), [true, true]);
        std::fs::remove_file(folder.join("note.txt")).unwrap();
        std::fs::write(dir.path().join("b"), "two").unwrap();
        std::fs::rename(dir.path().join("b"), &pack).unwrap();
        assert_eq!(is_same(&first), [false, false]);
    }

    /// 200 MB without a line break, in a few hundred KB.
    #[test]
    fn a_small_file_cannot_unpack_without_end() {
        let dir = tempfile::tempdir().unwrap();
        let packed = zstd::encode_all(io::repeat(b'a').take(200 << 20), 1).unwrap();
        let path = dir.path().join("a.jsonl.zst");
        std::fs::write(&path, packed).unwrap();
        let read = |guard| match Lines::open(&path, 1 << 20, guard).unwrap().next_line() {
            Ok(_) => "read to the end".to_owned(),
            Err(e) => why(&e),
        };
        let small = Guard { max_unpacked: 10 << 20, ..FREE };
        assert_eq!(read(small), "it unpacks to more than limits.unpacked_mb");
        let start = Instant::now();
        let late = Guard { deadline: Some(start + Duration::from_millis(5)), ..FREE };
        assert_eq!(read(late), "the time limit passed");
        assert_eq!(read(FREE), "read to the end");
    }

    fn collect(mut lines: Lines) -> Vec<String> {
        let mut out = vec![];
        while let Some(line) = lines.next_line().unwrap() {
            out.push(match line {
                Line::Text { number, bytes, ended } => {
                    format!("{number}:{}:{ended}", String::from_utf8_lossy(bytes))
                }
                Line::TooLong { number } => format!("{number}:long"),
            });
        }
        out
    }

    #[test]
    fn keeps_line_numbers_and_skips_only_the_long_line() {
        let data = b"one\n\n0123456789ABC\nfour\nhalf".to_vec();
        for capacity in [1, 3, 64] {
            let reader = Box::new(BufReader::with_capacity(capacity, io::Cursor::new(data.clone())));
            assert_eq!(collect(Lines::new(reader, 10)), ["1:one:true", "3:long", "4:four:true", "5:half:false"]);
        }
    }

    #[test]
    fn reads_plain_gzip_and_zstd_whatever_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        std::fs::write(&path, "x\ny\n").unwrap();
        assert_eq!(collect(Lines::open(&path, MAX_LINE, FREE).unwrap()), ["1:x:true", "2:y:true"]);
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all(b"x\ny\n").unwrap();
        std::fs::write(&path, gz.finish().unwrap()).unwrap();
        assert_eq!(collect(Lines::open(&path, MAX_LINE, FREE).unwrap()), ["1:x:true", "2:y:true"]);
        std::fs::write(&path, zstd::encode_all(&b"x\ny\n"[..], 1).unwrap()).unwrap();
        assert_eq!(collect(Lines::open(&path, MAX_LINE, FREE).unwrap()), ["1:x:true", "2:y:true"]);
    }

    #[test]
    fn a_cut_archive_is_an_error_after_the_lines_that_were_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl.gz");
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::none());
        gz.write_all("line of text\n".repeat(50_000).as_bytes()).unwrap();
        let whole = gz.finish().unwrap();
        std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        let mut lines = Lines::open(&path, MAX_LINE, FREE).unwrap();
        let mut good = 0;
        let failed = loop {
            match lines.next_line() {
                Ok(Some(_)) => good += 1,
                Ok(None) => break false,
                Err(_) => break true,
            }
        };
        assert!(failed && good > 1000, "{failed} {good}");
    }

    #[test]
    fn refuses_a_folder() {
        assert!(open(tempfile::tempdir().unwrap().path(), FREE).is_err());
    }
}
