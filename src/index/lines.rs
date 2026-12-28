//! Reads chosen lines of a text file.

use super::{Picks, State};
use crate::context::Ctx;
use crate::handles::Direct;
use crate::lines::{self, Line, Lines};
use std::io::{self, ErrorKind};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;

/// Lines that are no further apart than this are read together.
const GAP: u64 = 16 << 10;
/// Unless they are longer than this.
const TOGETHER: u64 = 1 << 20;

/// One line of a file, with the line break after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pick {
    pub number: u64,
    pub at: u64,
    pub len: u64,
}

impl Pick {
    fn end(&self) -> Option<u64> {
        self.at.checked_add(self.len)
    }
}

/// The lines of a file: all of them, or the chosen ones.
pub enum Picked {
    All(Lines),
    Some(Box<Chosen>),
}

pub struct Chosen {
    file: Direct,
    picks: Arc<Picks>,
    next: usize,
    /// A part of the file, and where it begins.
    part: Vec<u8>,
    at: u64,
    deadline: Option<std::time::Instant>,
    #[cfg(test)]
    path: std::path::PathBuf,
}

fn changed() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "it is not as the index says")
}

impl Picked {
    pub fn open(path: &Path, ctx: &Ctx) -> io::Result<Self> {
        let Some(picks) = &ctx.picks else {
            let file = lines::file(path)?;
            if ctx.is_noted || ctx.is_survey {
                ctx.opened(State::new(&file.file()?.metadata()?));
            }
            return Ok(Self::All(Lines::new(lines::read(file, ctx.guard())?, ctx.max_line)));
        };
        if !path.metadata()?.is_file() {
            return Err(changed());
        }
        let mut file = Direct::open(path)?;
        let mut start = [0; 4];
        let have = file.file()?.read_at(&mut start, 0)?;
        file.begins_with(&start[..have]);
        if State::new(&file.file()?.metadata()?) != picks.state || lines::is_compressed(&start) {
            return Err(changed());
        }
        ctx.opened(picks.state);
        let (picks, deadline) = (picks.clone(), ctx.deadline);
        Ok(Self::Some(Box::new(Chosen {
            file,
            picks,
            next: 0,
            part: vec![],
            at: 0,
            deadline,
            #[cfg(test)]
            path: path.to_owned(),
        })))
    }

    pub fn next_line(&mut self) -> io::Result<Option<Line<'_>>> {
        match self {
            Self::All(lines) => lines.next_line(),
            Self::Some(chosen) => chosen.next_line(),
        }
    }

    /// The last line, when the whole file is read.
    pub fn last(&self) -> Option<Pick> {
        match self {
            Self::All(lines) => Some(lines.last()),
            Self::Some(_) => None,
        }
    }

    /// The length of the longest line, when the whole file is read.
    pub fn longest(&self) -> Option<u64> {
        match self {
            Self::All(lines) => Some(lines.longest()),
            Self::Some(_) => None,
        }
    }
}

impl Chosen {
    fn next_line(&mut self) -> io::Result<Option<Line<'_>>> {
        let Some(&pick) = self.picks.lines.get(self.next) else { return Ok(None) };
        self.next += 1;
        #[cfg(test)]
        if self.next == 2 {
            super::tests::meanwhile("read", &self.path);
        }
        // The byte before it is the end of the line before it.
        let from = pick.at.saturating_sub(1);
        let to = pick.end().filter(|end| *end <= self.picks.state.len && pick.len > 0).ok_or_else(changed)?;
        if from < self.at || to > self.at + self.part.len() as u64 {
            self.fill(from, to)?;
        }
        let line = &self.part[(from - self.at) as usize..(to - self.at) as usize];
        let line = if pick.at == 0 { line } else { line.strip_prefix(b"\n").ok_or_else(changed)? };
        let bytes = line.strip_suffix(b"\n").ok_or_else(changed)?;
        if memchr::memchr(b'\n', bytes).is_some() {
            return Err(changed());
        }
        Ok(Some(Line::Text { number: pick.number, bytes, ended: true }))
    }

    /// Reads this part of the file and the lines that follow closely.
    fn fill(&mut self, from: u64, mut to: u64) -> io::Result<()> {
        if self.deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return Err(ErrorKind::TimedOut.into());
        }
        for pick in &self.picks.lines[self.next..] {
            match pick.end() {
                Some(end) if pick.at >= to && pick.at - to <= GAP && end - from <= TOGETHER => to = end,
                _ => break,
            }
        }
        if to > self.picks.state.len {
            return Err(changed());
        }
        self.part.clear();
        self.part.resize((to - from) as usize, 0);
        self.at = from;
        #[cfg(test)]
        super::tests::count(self.part.len());
        self.file.file()?.read_exact_at(&mut self.part, from)
    }
}
