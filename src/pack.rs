//! Reads a `.tar.gz` that holds one conversation: its transcript and the files
//! beside it. Nothing is unpacked to the disk. The `tar` crate lends its reader to
//! one entry at a time, which an adapter cannot keep, so this reads the format
//! itself: <https://www.gnu.org/software/tar/manual/html_node/Standard.html>.

use crate::lines::{self, Guard};
use std::io::{self, BufRead, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

const BLOCK: usize = 512;
/// A longer name, or a longer list of attributes, is not from a real tool.
const MAX_ATTRIBUTES: u64 = 1 << 20;
/// No system opens a longer path. One name can count for every entry after it.
const MAX_PATH: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    /// A link or a device.
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// Without `./` at the start.
    pub path: String,
    pub kind: Kind,
    /// In UTC seconds.
    pub modified: i64,
}

impl Entry {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or_default()
    }

    /// The transcript lies beside the folder with its name, not in it.
    pub fn is_transcript(&self, name: &str) -> bool {
        self.kind == Kind::File
            && self.name().strip_suffix(".jsonl") == Some(name)
            && !self.path.split('/').any(|part| part == name)
    }
}

struct Inner {
    from: Box<dyn BufRead + Send>,
    /// What is left of the current file, and the filling after it.
    left: u64,
    filling: u64,
    failed: bool,
    /// What a `g` header says about every entry after it.
    global: Attributes,
}

/// What a header says about an entry in the place of its own fields.
#[derive(Clone, Default)]
struct Attributes {
    path: Option<String>,
    size: Option<u64>,
    modified: Option<i64>,
}

impl Attributes {
    fn add(&mut self, bytes: &[u8]) -> io::Result<()> {
        for (key, value) in attributes(bytes)? {
            match &*key {
                "path" => self.path = Some(a_path(value)?),
                "size" => self.size = Some(value.parse().map_err(|_| damaged("not a number"))?),
                "mtime" => self.modified = value.split('.').next().and_then(|t| t.parse().ok()),
                _ if key.starts_with("GNU.sparse") => return Err(damaged("a file is stored with holes")),
                _ => {}
            }
        }
        Ok(())
    }
}

/// An open pack. As a reader, it gives the file that [`Pack::next`] stopped at.
#[derive(Clone)]
pub struct Pack(Arc<Mutex<Inner>>);

impl std::fmt::Debug for Pack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pack")
    }
}

fn a_path(path: String) -> io::Result<String> {
    if path.len() > MAX_PATH { Err(damaged("a name is too long")) } else { Ok(path) }
}

fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn number(field: &[u8]) -> io::Result<u64> {
    // GNU tar writes a number that is too large for the field in binary.
    if field[0] & 0x80 != 0 {
        let first = u64::from(field[0] & 0x7f);
        return field[1..].iter().try_fold(first, |sum, b| {
            sum.checked_mul(256).map(|s| s + u64::from(*b)).ok_or_else(|| damaged("a number is too large"))
        });
    }
    let text = std::str::from_utf8(field).map_err(|_| damaged("not a number"))?;
    let text = text.trim_matches(|c| c == '\0' || c == ' ');
    if text.is_empty() { Ok(0) } else { u64::from_str_radix(text, 8).map_err(|_| damaged("not a number")) }
}

fn text(field: &[u8]) -> String {
    String::from_utf8_lossy(field.split(|b| *b == 0).next().unwrap_or_default()).into_owned()
}

impl Inner {
    fn block(&mut self) -> io::Result<[u8; BLOCK]> {
        let mut block = [0; BLOCK];
        self.from.read_exact(&mut block)?;
        Ok(block)
    }

    fn skip(&mut self, bytes: u64) -> io::Result<()> {
        let got = io::copy(&mut (&mut self.from).take(bytes), &mut io::sink())?;
        if got == bytes { Ok(()) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
    }

    /// The content of an entry that describes the next one.
    fn attributes(&mut self, size: u64) -> io::Result<Vec<u8>> {
        if size > MAX_ATTRIBUTES {
            return Err(damaged("an entry has too many attributes"));
        }
        let mut bytes = vec![0; size as usize];
        self.from.read_exact(&mut bytes)?;
        self.skip(size.next_multiple_of(BLOCK as u64) - size)?;
        Ok(bytes)
    }

    fn next(&mut self) -> io::Result<Option<Entry>> {
        self.skip(self.left + self.filling)?;
        (self.left, self.filling) = (0, 0);
        let mut own = Attributes::default();
        loop {
            let head = self.block()?;
            if head.iter().all(|b| *b == 0) {
                // The checksum of gzip comes after everything.
                io::copy(&mut self.from, &mut io::sink())?;
                return Ok(None);
            }
            let sum: u64 =
                head.iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { u64::from(*b) }).sum();
            if number(&head[148..156])? != sum {
                return Err(damaged("an entry has a wrong checksum"));
            }
            let bytes = number(&head[124..136])?;
            match head[156] {
                b'L' => own.path = Some(a_path(text(&self.attributes(bytes)?))?),
                b'x' | b'X' => own.add(&self.attributes(bytes)?)?,
                b'g' => {
                    let more = self.attributes(bytes)?;
                    self.global.add(&more)?;
                }
                // About a long target of a link.
                b'K' => drop(self.attributes(bytes)?),
                b'S' => return Err(damaged("a file is stored with holes")),
                raw_kind => {
                    let (name, folder) = (text(&head[..100]), text(&head[345..500]));
                    // GNU tar uses the field of the folder for other things.
                    let is_split = &head[257..263] == b"ustar\0" && !folder.is_empty();
                    let all = self.global.clone();
                    let path =
                        own.path.or(all.path).unwrap_or(if is_split { format!("{folder}/{name}") } else { name });
                    let kind = match raw_kind {
                        // Old programs mark a folder only with a slash.
                        b'0' | 0 if path.ends_with('/') => Kind::Folder,
                        b'0' | b'7' | 0 => Kind::File,
                        b'5' => Kind::Folder,
                        _ => Kind::Other,
                    };
                    let size = own.size.or(all.size).unwrap_or(bytes);
                    let has_body =
                        kind == Kind::File || (kind == Kind::Other && !matches!(raw_kind, b'1'..=b'6' | b'V'));
                    let aligned = if has_body {
                        size.checked_next_multiple_of(BLOCK as u64).ok_or_else(|| damaged("a number is too large"))?
                    } else {
                        0
                    };
                    self.left = if kind == Kind::File { size } else { 0 };
                    self.filling = aligned - self.left;
                    let modified = own.modified.or(all.modified).unwrap_or(number(&head[136..148])? as i64);
                    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
                    return Ok(Some(Entry { path: parts.join("/"), kind, modified }));
                }
            }
        }
    }
}

/// Lines such as `18 path=some/name`. The number is the length of the line.
fn attributes(mut bytes: &[u8]) -> io::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let line = bytes.iter().position(|b| *b == b' ').and_then(|space| {
            let len: usize = std::str::from_utf8(&bytes[..space]).ok()?.parse().ok()?;
            let line = bytes.get(space + 1..len)?.strip_suffix(b"\n")?;
            let equals = line.iter().position(|b| *b == b'=')?;
            Some((len, &line[..equals], &line[equals + 1..]))
        });
        let (len, key, value) = line.ok_or_else(|| damaged("an attribute has an unknown form"))?;
        out.push((String::from_utf8_lossy(key).into_owned(), String::from_utf8_lossy(value).into_owned()));
        bytes = &bytes[len..];
    }
    Ok(out)
}

impl Pack {
    pub fn open(path: &Path, guard: Guard) -> io::Result<Self> {
        let from = lines::open(path, guard)?;
        Ok(Self(Arc::new(Mutex::new(Inner {
            from,
            left: 0,
            filling: 0,
            failed: false,
            global: Attributes::default(),
        }))))
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Goes on to the next file or folder. After the last one, the whole pack has
    /// been checked.
    pub fn next(&self) -> io::Result<Option<Entry>> {
        self.inner().next()
    }

    /// What was read from it makes no sense.
    pub fn fail(&self) {
        self.inner().failed = true;
    }

    /// True when a file could not be read to its end, or after [`Pack::fail`].
    pub fn has_failed(&self) -> bool {
        self.inner().failed
    }

    /// When the transcript with this name was last changed.
    pub fn time_of(path: &Path, name: &str, guard: Guard) -> io::Result<Option<i64>> {
        let pack = Self::open(path, guard)?;
        while let Some(entry) = pack.next()? {
            if entry.is_transcript(name) {
                return Ok(Some(entry.modified));
            }
        }
        Ok(None)
    }
}

impl Read for Pack {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut inner = self.inner();
        let most = buf.len().min(usize::try_from(inner.left).unwrap_or(usize::MAX));
        if most == 0 {
            return Ok(0);
        }
        let got = match inner.from.read(&mut buf[..most]) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            other => other,
        };
        match &got {
            Ok(n) => inner.left -= *n as u64,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => inner.failed = true,
        }
        got
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    const FREE: Guard = Guard { deadline: None, max_unpacked: lines::MAX_UNPACKED };

    /// One file in a `tar`.
    pub(crate) fn entry(kind: u8, name: &str, text: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; BLOCK];
        out[..name.len()].copy_from_slice(name.as_bytes());
        out[124..135].copy_from_slice(format!("{:011o}", text.len()).as_bytes());
        out[136..147].copy_from_slice(b"00000000144");
        out[156] = kind;
        out[148..156].fill(b' ');
        let sum: u32 = out.iter().map(|b| u32::from(*b)).sum();
        out[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        out.extend(text);
        out.resize(out.len().next_multiple_of(BLOCK), 0);
        out
    }

    /// Every file with its content, or the error.
    fn read(tar: &[u8]) -> io::Result<Vec<(Entry, String)>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("a.tar.gz");
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all(tar)?;
        std::fs::write(&path, gz.finish()?)?;
        let (mut pack, mut out) = (Pack::open(&path, FREE)?, Vec::new());
        while let Some(entry) = pack.next()? {
            let mut bytes = Vec::new();
            pack.read_to_end(&mut bytes)?;
            out.push((entry, String::from_utf8_lossy(&bytes).into_owned()));
        }
        Ok(out)
    }

    /// A long name for all entries would be copied for each of them.
    #[test]
    fn a_name_has_a_limit() {
        for (kind, len, is_read) in [(b'L', 3000, true), (b'L', 5000, false), (b'x', 5000, false), (b'g', 5000, false)]
        {
            let name = "n".repeat(len);
            let long = if kind == b'L' { name } else { format!("{} path={name}\n", len + 11) };
            let tar = [entry(kind, "x", long.as_bytes()), entry(b'0', "a", b"text"), vec![0; 2 * BLOCK]].concat();
            let found = read(&tar);
            assert_eq!(found.is_ok(), is_read, "{kind} {len}: {found:?}");
            assert!(is_read || found.unwrap_err().to_string().contains("too long"));
        }
    }

    #[test]
    fn attributes_for_all_entries_count_until_an_entry_has_its_own() {
        let tar = [
            entry(b'0', "a", b""),
            entry(b'g', "all", b"13 mtime=7.5\n"),
            entry(b'0', "b", b""),
            entry(b'x', "one", b"11 mtime=9\n"),
            entry(b'0', "c", b""),
            entry(b'0', "d", b""),
            vec![0; 2 * BLOCK],
        ]
        .concat();
        let times: Vec<_> = read(&tar).unwrap().iter().map(|(e, _)| e.modified).collect();
        assert_eq!(times, [100, 7, 9, 7]);
        let sparse = [entry(b'g', "all", b"22 GNU.sparse.major=1\n"), entry(b'0', "a", b"")].concat();
        assert!(read(&sparse).unwrap_err().to_string().contains("holes"));
    }

    #[test]
    fn reads_long_names_times_and_links() {
        let long = "x/".repeat(80) + "s1.jsonl";
        let line = format!(" path={long}\n");
        let line = format!("{}{line}", line.len() + 3);
        let end = [0; 2 * BLOCK];
        let tar = [
            entry(b'x', "attributes", &[line.as_bytes(), b"13 mtime=7.5\n"].concat()),
            entry(b'0', "short", b"one"),
            entry(b'L', "././@LongLink", format!("{long}\0").as_bytes()),
            entry(b'0', "short", b"two"),
            entry(b'5', "./s1/", b""),
            entry(b'2', "s1/link", b""),
            end.to_vec(),
        ]
        .concat();
        let got = read(&tar).unwrap();
        let got: Vec<_> = got.iter().map(|(e, text)| (e.path.as_str(), e.kind, e.modified, text.as_str())).collect();
        assert_eq!(
            got,
            [
                (long.as_str(), Kind::File, 7, "one"),
                (long.as_str(), Kind::File, 100, "two"),
                ("s1", Kind::Folder, 100, ""),
                ("s1/link", Kind::Other, 100, ""),
            ]
        );
    }

    #[test]
    fn damage_is_an_error_and_never_a_panic() {
        let tar = [entry(b'x', "a", b"12 mtime=99\n"), entry(b'0', "s1.jsonl", &[b'a'; 900]), vec![0; BLOCK]].concat();
        assert_eq!(read(&tar).unwrap().len(), 1, "the control");
        for len in 0..tar.len() {
            assert!(read(&tar[..len]).is_err(), "{len}");
        }
        // Every byte that means something, in each of the two heads.
        for at in (0..160).chain(1024..1184) {
            for to in [0xff, b'9'] {
                let mut wrong = tar.clone();
                wrong[at] = to;
                assert!(wrong == tar || read(&wrong).is_err(), "{at}");
            }
        }
        for (kind, text) in [(b'S', "x"), (b'x', "99 path=x\n"), (b'x', "path"), (b'x', "22 GNU.sparse.size=1\n")] {
            assert!(read(&[entry(kind, "a", text.as_bytes()), entry(b'0', "b", b""), vec![0; 1024]].concat()).is_err());
        }
    }

    #[test]
    fn skips_payload_of_non_file_entries() {
        let tar = [
            entry(b'D', "dir/", b"Yfoo\0Nbar\0"),
            entry(b'X', "pax", b"11 mtime=9\n"),
            entry(b'0', "s1.jsonl", b"hello"),
            vec![0; 2 * BLOCK],
        ]
        .concat();
        let got = read(&tar).unwrap();
        let got: Vec<_> = got.iter().map(|(e, text)| (e.path.as_str(), e.kind, e.modified, text.as_str())).collect();
        assert_eq!(got, [("dir", Kind::Other, 100, ""), ("s1.jsonl", Kind::File, 9, "hello")]);
    }
}
