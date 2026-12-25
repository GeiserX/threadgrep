//! Reads text files line by line, compressed or not, with a cap on line size.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

/// A longer line is skipped and counted. The largest real lines seen are about
/// 15 MB (a tool result with an embedded image).
pub const MAX_LINE: usize = 64 << 20;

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
    reader: Box<dyn BufRead>,
    buf: Vec<u8>,
    number: u64,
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

/// Opens a file, choosing the decompressor from its first bytes and not from
/// its name, so that a renamed file still reads.
pub fn open(path: &Path) -> io::Result<Box<dyn BufRead>> {
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut magic = [0u8; 4];
    let mut have = 0;
    while have < 4 {
        match file.read(&mut magic[have..])? {
            0 => break,
            n => have += n,
        }
    }
    let whole = io::Cursor::new(magic[..have].to_vec()).chain(file);
    Ok(match magic {
        [0x1f, 0x8b, ..] => Box::new(BufReader::with_capacity(1 << 18, flate2::read::MultiGzDecoder::new(whole))),
        [0x28, 0xb5, 0x2f, 0xfd] => {
            Box::new(BufReader::with_capacity(1 << 18, zstd::stream::read::Decoder::new(whole)?))
        }
        _ => Box::new(BufReader::with_capacity(1 << 18, whole)),
    })
}

impl Lines {
    pub fn open(path: &Path, max: usize) -> io::Result<Self> {
        Ok(Self::new(open(path)?, max))
    }

    pub fn new(reader: Box<dyn BufRead>, max: usize) -> Self {
        Self { reader, buf: SPARE.take(), number: 0, max }
    }

    /// The next non-empty line, or `None` at the end of the file.
    pub fn next_line(&mut self) -> io::Result<Option<Line<'_>>> {
        loop {
            self.buf.clear();
            let (mut ended, mut too_long, mut any) = (false, false, false);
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
                if ended {
                    break;
                }
            }
            if !any {
                return Ok(None);
            }
            self.number += 1;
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
        assert_eq!(collect(Lines::open(&path, MAX_LINE).unwrap()), ["1:x:true", "2:y:true"]);
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all(b"x\ny\n").unwrap();
        std::fs::write(&path, gz.finish().unwrap()).unwrap();
        assert_eq!(collect(Lines::open(&path, MAX_LINE).unwrap()), ["1:x:true", "2:y:true"]);
        std::fs::write(&path, zstd::encode_all(&b"x\ny\n"[..], 1).unwrap()).unwrap();
        assert_eq!(collect(Lines::open(&path, MAX_LINE).unwrap()), ["1:x:true", "2:y:true"]);
    }

    #[test]
    fn a_cut_archive_is_an_error_after_the_lines_that_were_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl.gz");
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::none());
        gz.write_all("line of text\n".repeat(50_000).as_bytes()).unwrap();
        let whole = gz.finish().unwrap();
        std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        let mut lines = Lines::open(&path, MAX_LINE).unwrap();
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
        assert!(open(tempfile::tempdir().unwrap().path()).is_err());
    }
}
