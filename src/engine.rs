//! Searches this computer: reads the units in parallel, scores every message,
//! and joins the records that belong to one conversation.

use crate::config::{Archived, Loose, Scoring, Settings, Tools};
use crate::context::{Ctx, Lost, Warning};
use crate::copies::Copies;
use crate::exclude::{Helper, Left};
use crate::gate::{FreshFamily, Gate};
use crate::index::Index;
use crate::loose::{self, Kind, Low, Worth};
use crate::model::{Conversation, Message, Resume, Role};
use crate::policy::{Policy, Refusal};
use crate::protocol::{
    ArchiveRoot, Code, Coverage, Failure, Found, Hit, MAX_QUERIES, MAX_QUERY_CHARS, SearchAnswer, SearchRequest,
    ShowAnswer, ShowRequest, Shown, SourceCount, Speaker, WeakCoverage,
};
use crate::sources::{self, Adapter, Ask, Configured, Link, Place, Unit};
use crate::text::{self, Finder, Seek, Seen, Slips};
use crate::time;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Texts of matches that are kept until the scores are known.
const MAX_KEPT: usize = 256 << 20;
/// Stands for the number of messages here where the real one could tell something
/// about hidden conversations. It decides how much more a rare word counts.
const USUAL_SIZE: u64 = 20_000;
/// How long an answer waits at most while the index is written.
const KEEPING: Duration = Duration::from_secs(5);
/// For a computer without conversations and for one whose rules hide all of them: the same words.
const NONE_LEFT: &str = "no conversation to show: there is none here, or the options leave all of them out";
/// With fewer results than this, a search says that it skipped subagent files.
const FEW: usize = 3;
/// How many missing words a search names. It counts the others.
const MOST_NAMED: usize = 10;
const TOO_MANY: &str = "too many messages match. Use rarer words, fewer wordings or a date";
const LATE: &str = "the time limit passed before it was checked what may be shown, so nothing is returned";
const UNDATED: &str = "messages have no date, so the date filter left them out";

/// Does not say how many or which: that can come from what the caller may not see.
pub const UNCHECKED: &str = "some data could not be read to check what may be shown. Conversations that it can belong to \
                         were left out, but a change during this request can be missing. Ask again, or look at \
                         `threadgrep sources` on that computer";

/// Says nothing about the conversations there.
pub const UNKNOWN_LINKS: &str = "this version of T3 Code stores its links to other tools in a way that threadgrep does \
                                 not know, so update threadgrep";

/// For a source whose files can hold a copy that their names do not tell.
pub const LATE_COPIES: &str = "the time ended before all copies were checked, so conversations of this tool can be \
                               missing. A longer time limit helps";

const NOT_FOR_YOU: &str = "no such conversation here, or it may not be shown, or the time was too short";

/// Not "no such conversation": whoever reads that stops looking.
fn unchecked() -> Failure {
    Failure::new(Code::Broken, UNCHECKED)
}

/// Whether a tool that drives others has a database that is there and cannot be opened.
fn has_lost_database(ctx: &Ctx, all: &[Configured]) -> bool {
    let lost = ctx.lost();
    lost.unit || all.iter().any(|s| s.enabled && s.adapter.drives_others() && lost.sources.contains(s.adapter.id()))
}

/// One bit per distinct term of all wordings.
type Mask = [u64; 4];
const MAX_TERMS: usize = 256;

fn set(mask: &mut Mask, i: usize) {
    mask[i / 64] |= 1 << (i % 64);
}

fn has(mask: &Mask, i: usize) -> bool {
    mask[i / 64] >> (i % 64) & 1 == 1
}

struct Wording {
    /// The whole wording, normalized, for the exact phrase.
    phrase: String,
    /// Indexes into the list of all terms.
    terms: Vec<usize>,
    /// One word is written like the name of a file, a path or a code.
    has_name: bool,
    /// The possible misspellings of its own terms, for the excerpt.
    slips: Slips,
}

struct Matcher {
    browse: bool,
    browse_oldest: bool,
    wordings: Vec<Wording>,
    finders: Vec<Finder>,
    slips: Slips,
    fold: bool,
    snippet_chars: usize,
    /// The second search. Then the finders and the slips are not used.
    loose: Option<loose::Matcher>,
}

/// The same wording twice finds nothing more, but its excerpts would be kept twice.
fn different(queries: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    queries.iter().filter(|q| seen.insert(q.trim())).cloned().collect()
}

/// A bad wording is wrong on every computer, so it is a mistake in the command.
pub fn check(request: &SearchRequest) -> Result<(), String> {
    Matcher::new(request).map(|_| ())
}

impl Matcher {
    fn browse(request: &SearchRequest, oldest: bool) -> Self {
        Self {
            browse: true,
            browse_oldest: oldest,
            wordings: Vec::new(),
            finders: Vec::new(),
            slips: Slips::new(&[], &request.scoring),
            fold: request.scoring.fold_accents,
            snippet_chars: request.snippet_chars,
            loose: None,
        }
    }

    fn new(request: &SearchRequest) -> Result<Self, String> {
        let s = &request.scoring;
        if request.queries.is_empty() {
            return Err("give at least one wording".into());
        }
        if request.queries.len() > MAX_QUERIES {
            return Err(format!("give at most {MAX_QUERIES} wordings"));
        }
        let mut all: Vec<String> = Vec::new();
        let mut wordings = Vec::new();
        for query in different(&request.queries) {
            if query.chars().count() > MAX_QUERY_CHARS {
                return Err(format!("a wording has more than {MAX_QUERY_CHARS} characters"));
            }
            let terms = text::terms(&query, &request.language, s.fold_accents);
            if terms.is_empty() {
                return Err(format!("\"{}\" has no letters or digits to search for", text::shorten(&query, 40)));
            }
            let slips = Slips::new(&terms, s);
            let terms = terms
                .into_iter()
                .map(|t| {
                    all.iter().position(|a| *a == t).unwrap_or_else(|| {
                        all.push(t);
                        all.len() - 1
                    })
                })
                .collect();
            let has_name = loose::has_name(&query, &request.language, s);
            wordings.push(Wording { phrase: text::normalize(query.trim(), s.fold_accents), terms, has_name, slips });
        }
        if all.len() > MAX_TERMS {
            return Err(format!("the wordings have more than {MAX_TERMS} different words"));
        }
        Ok(Self {
            browse: false,
            browse_oldest: false,
            wordings,
            finders: all.iter().map(|t| Finder::new(t, s.whole_word_below, s.word_forms)).collect(),
            slips: Slips::new(&all, s),
            fold: s.fold_accents,
            snippet_chars: request.snippet_chars,
            loose: None,
        })
    }

    /// One bit for each wording of which there is something in the message or its title.
    fn wordings_in(&self, m: &Match) -> u32 {
        let is_in = |w: &Wording| w.terms.iter().any(|t| has(&m.terms.exact, *t) || has(&m.terms.near, *t));
        match &self.loose {
            Some(_) => m.there,
            None => self.wordings.iter().enumerate().fold(0, |all, (i, w)| all | u32::from(is_in(w)) << i),
        }
    }

    /// The same wordings for the second search.
    fn loosened(mut self, request: &SearchRequest, settings: &Loose) -> Self {
        let own = loose::Matcher::new(&different(&request.queries), &request.language, &request.scoring, settings);
        self.loose = Some(own);
        self
    }

    /// The text as it is compared.
    fn low(&self, text: &str) -> Low {
        match self.loose {
            Some(_) => Low::new(text, self.fold),
            None => Low::plain(text, self.fold),
        }
    }

    fn whole_phrases(&self, low: &str) -> u32 {
        let has = |(_, w): &(usize, &Wording)| w.terms.len() > 1 && low.contains(&w.phrase);
        self.wordings.iter().enumerate().filter(has).fold(0, |all, (i, _)| all | 1 << i)
    }

    fn numbers(&self) -> Numbers {
        let (terms, words) = (self.finders.len(), self.loose.as_ref().map_or(0, |l| l.len()));
        Numbers { exact: vec![0; terms], near: vec![0; terms], kinds: vec![Default::default(); words] }
    }

    /// The terms in a message, and the wordings that it contains whole.
    fn look(&self, low: &str) -> (Terms, u32) {
        let Terms { mut exact, mut forms, mut near } = Terms::default();
        for (i, finder) in self.finders.iter().enumerate() {
            let Some(seen) = finder.seen(low) else { continue };
            set(&mut exact, i);
            if seen == Seen::OtherForm {
                set(&mut forms, i);
            }
        }
        self.slips.scan(low, |term, _| set(&mut near, term));
        let mut phrases = 0;
        for (i, w) in self.wordings.iter().enumerate() {
            if w.terms.len() > 1 && w.terms.iter().any(|t| has(&exact, *t)) && low.contains(&w.phrase) {
                phrases |= 1 << i;
            }
        }
        (Terms { exact, forms, near }, phrases)
    }
}

/// The terms in a message.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Terms {
    /// As written or in another form.
    exact: Mask,
    /// Only in another form.
    forms: Mask,
    /// As a possible misspelling.
    near: Mask,
}

/// How many messages contain each term, as written, nearly, and for the looser search.
#[derive(Clone, Default)]
struct Numbers {
    exact: Vec<u64>,
    near: Vec<u64>,
    kinds: loose::Counts,
}

impl Numbers {
    fn add(&mut self, other: Self) {
        self.exact.iter_mut().zip(other.exact).for_each(|(a, b)| *a += b);
        self.near.iter_mut().zip(other.near).for_each(|(a, b)| *a += b);
        self.kinds.iter_mut().flatten().zip(other.kinds.into_iter().flatten()).for_each(|(a, b)| *a += b);
    }

    fn count(&mut self, terms: &Terms) {
        for i in 0..self.exact.len() {
            self.exact[i] += u64::from(has(&terms.exact, i));
            self.near[i] += u64::from(has(&terms.exact, i) || has(&terms.near, i));
        }
    }
}

/// A message with at least one term.
struct Match {
    key: String,
    time: Option<i64>,
    role: Role,
    chars: usize,
    terms: Terms,
    /// For the looser search, what there is of each term.
    kinds: Box<[Kind]>,
    /// Said in a subagent that is recorded in the file of its parent.
    sidechain: bool,
    /// One bit for each wording of which there is something in the message or in the title. The
    /// normal search does not ask, so there it is all of them.
    there: u32,
    /// The same without the title.
    own: u32,
    phrases: u32,
    /// For each wording with a term in it: its number and the text to show.
    snippets: Vec<(u8, String)>,
}

impl Match {
    /// Whether a text was kept for one of these wordings.
    fn has_text(&self, asked: u32) -> bool {
        self.own & asked != 0 && self.snippets.iter().any(|(i, _)| asked >> i & 1 == 1)
    }
}

/// One bit for each wording that counts. The others are not asked for, see `find_wordings`.
fn asked(full: &[f64]) -> u32 {
    full.iter().enumerate().fold(0, |all, (i, full)| all | u32::from(*full > 0.0) << i)
}

/// The same when all of them count.
fn every(matcher: &Matcher) -> u32 {
    asked(&vec![1.0; matcher.wordings.len()])
}

/// A conversation with at least one match.
#[derive(Clone)]
struct Talk {
    /// Messages left by the filters, including those with no matching words.
    messages: u64,
    head: Head,
    matches: Arc<Vec<Match>>,
    undated: u64,
    /// The terms in the folder that is shown, for the looser search.
    in_folder: Box<[Kind]>,
}

#[derive(Clone)]
struct Head {
    source: usize,
    source_id: String,
    id: String,
    title: String,
    folder: Option<String>,
    archived: bool,
    subagent: bool,
    link: Option<String>,
    resume: Option<Resume>,
    unpack: Option<String>,
    /// Every name of the conversation, its own first.
    keys: Vec<String>,
    mark: Mark,
    latest: i64,
    file: std::path::PathBuf,
    /// The conversation that started this subagent.
    parent: Option<String>,
    /// The subagent that said it, when this is the one that started it.
    spoken_by: Option<Speaker>,
    typed: Vec<u64>,
}

/// The conversations that other tools run, by their names there.
struct Links {
    all: HashMap<String, Link>,
    /// False when one of the databases could not be read.
    is_known: bool,
    /// What their damaged records can be about.
    lost: Lost,
}

/// What the tools that drive others say after the text was read.
#[derive(Default)]
struct Late {
    /// False when one of their databases could not be read.
    is_known: bool,
    /// The same at the start, and nothing was damaged since then.
    is_whole: bool,
    drivers: HashSet<String>,
    /// What their damaged records can be about.
    lost: Lost,
    /// The tools that they can run.
    driven: HashSet<String>,
    /// By the conversation of the other tool.
    links: HashMap<String, Link>,
    /// Their own conversations by name and database. Two databases can have the same name.
    own: HashMap<(String, std::path::PathBuf), Conversation>,
}

impl Late {
    /// Whether the caller may still see this conversation from this file. `early` is what the
    /// text was filtered with, and `typed` has the marks of the texts that must be typed ones.
    fn allows(&self, policy: &Policy, (name, file): (&str, &Path), typed: &[u64], early: &Links) -> bool {
        if !policy.knows(name, &self.lost) {
            return false;
        }
        let source = name.split_once(':').map_or(name, |(source, _)| source);
        let drives = self.drivers.contains(source);
        // Without an answer, what no such tool knew at the start stays. One of them can have run
        // it since then, and the answer says that this could not be read. When the start could
        // not be read either, one of them can have run anything that it can run.
        if !self.is_known {
            let is_free = if early.is_known { !early.all.contains_key(name) } else { !self.driven.contains(source) };
            return !drives && is_free;
        }
        let link = self.links.get(name);
        if drives {
            let mut copies = self.own.iter().filter(|((own, _), _)| own == name).map(|(_, c)| c);
            if policy.judges_copies() && copies.any(|c| policy.bars(c, link)) {
                return false;
            }
            // Another database can have a thread with the same id. Its archive counts by itself.
            let own = self.own.get(&(name.to_owned(), file.to_owned()));
            return own.is_some_and(|c| policy.check(c).is_ok() && policy.admits(c, link));
        }
        match link {
            // Whether a person used it is known only with the link.
            None => !(policy.no_subagents && early.all.contains_key(name)),
            Some(link) => {
                let is_barred = link.archived && !policy.archive() || link.subagent && policy.no_subagents;
                !is_barred && !typed.iter().any(|mark| link.not_typed.contains(mark))
            }
        }
    }
}

#[derive(Default)]
struct Part {
    /// Bytes of the texts that are kept to be shown.
    kept: std::sync::Arc<AtomicUsize>,
    talks: Vec<Talk>,
    counts: BTreeMap<usize, (u64, u64)>,
    numbers: Numbers,
    outside: u64,
    unknown: u64,
    undated: u64,
    marks: Marks,
    /// What waits until every copy of a conversation is known, by its name.
    apart: Vec<(String, Part)>,
    /// Counts and matches that wait until every excluded conversation is known.
    deferred: Vec<(Vec<String>, Option<String>, Part)>,
}

/// The marks of all conversations whose id is not unique by itself. With each one, a bit for
/// each wording that is there. Only the subagents that were read because of a wording have it,
/// so that a wording which finds nothing makes no name longer. The others have all bits.
#[derive(Clone, Default)]
struct Marks(HashMap<String, HashMap<Mark, u32>>);

impl Marks {
    fn add(&mut self, name: String, mark: Mark, there: u32) {
        *self.0.entry(name).or_default().entry(mark).or_default() |= there;
    }

    fn extend(&mut self, more: Self) {
        for (name, marks) in more.0 {
            marks.into_iter().for_each(|(mark, there)| self.add(name.clone(), mark, there));
        }
    }

    /// Those with this name, when there are several of these wordings.
    fn several(&self, name: &str, asked: u32) -> Option<HashSet<Mark>> {
        let all = self.0.get(name)?.iter().filter(|(_, there)| **there & asked != 0).map(|(mark, _)| *mark);
        Some(all.collect::<HashSet<_>>()).filter(|all| all.len() > 1)
    }
}

pub struct Engine<'a> {
    pub settings: &'a Settings,
    pub policy: &'a Policy,
    pub ctx: &'a Ctx,
}

impl Part {
    fn new(matcher: &Matcher, kept: Arc<AtomicUsize>) -> Self {
        Self { kept, numbers: matcher.numbers(), ..Self::default() }
    }

    fn add(&mut self, part: Self) {
        self.talks.extend(part.talks);
        for (source, (c, m)) in part.counts {
            let sum = self.counts.entry(source).or_default();
            *sum = (sum.0 + c, sum.1 + m);
        }
        self.numbers.add(part.numbers);
        self.outside += part.outside;
        self.unknown += part.unknown;
        self.undated += part.undated;
        self.marks.extend(part.marks);
        self.apart.extend(part.apart);
        self.deferred.extend(part.deferred);
    }

    fn discard_texts(&self) {
        let texts = self.talks.iter().flat_map(|t| t.matches.iter()).flat_map(|m| &m.snippets);
        self.kept.fetch_sub(texts.map(|s| s.1.len()).sum(), Ordering::Relaxed);
        self.deferred.iter().for_each(|(_, _, part)| part.discard_texts());
    }

    /// Adds what waited, without the conversations that a copy hides. Nothing about them
    /// counts, because each count changes the scores of the others.
    fn settle(&mut self, barred: &HashSet<String>, tells: bool) {
        for (name, part) in std::mem::take(&mut self.apart) {
            if !barred.contains(&name) {
                self.add(part);
                continue;
            }
            part.discard_texts();
            if tells {
                self.outside += part.outside;
                self.unknown += part.unknown;
            }
        }
    }
}

/// Gives a longer name to each conversation whose id another one has too.
fn name_apart(found: &mut [Found], marks: &Marks, asked: u32) {
    for f in found {
        if let Some(all) = marks.several(&f.reference, asked) {
            let own = marked(&f.reference, Mark::of(f).among(&all));
            for hit in f.hits.iter_mut().filter(|hit| hit.reference.starts_with(&format!("{}@", f.reference))) {
                hit.reference.replace_range(..f.reference.len(), &own);
            }
            f.reference = own;
        }
    }
}

/// A place in the order in which conversations are checked.
struct Next {
    score: f64,
    /// See `Scored`, for when it turns out that a wording says little.
    each: Vec<f64>,
    latest: i64,
    /// Source and id.
    name: (usize, String),
    what: Candidate,
}

enum Candidate {
    /// It matches, and its family is not checked yet.
    Family(usize),
    Checked(Box<Talk>),
}

/// What the wordings count when only this one is asked for.
fn only(wording: usize, wordings: usize) -> Vec<f64> {
    (0..wordings).map(|i| if i == wording { 1.0 } else { 0.0 }).collect()
}

/// The score when every word that is there counts as one, also with a typo or in another message,
/// with the real limit for what is a result. This only tells whether a wording counts.
fn alike(talk: &Talk, matcher: &Matcher, s: &Scoring, full: &[f64]) -> Option<Scored> {
    match &matcher.loose {
        Some(l) => score_loosely(talk, l, &LooseWeights { worth: l.plain(), top: 1.0 }, full, s),
        None => {
            let context_weight = if s.context_weight > 0.0 { 1.0 } else { 0.0 };
            let s = Scoring { context_weight, ..s.clone() };
            score_talk(talk, matcher, &vec![(1.0, 1.0); matcher.finders.len()], full, &s)
        }
    }
}

/// The score of a conversation without the numbers of others. Every term counts the same.
fn guess(talk: &Talk, matcher: &Matcher, s: &Scoring, full: &[f64]) -> Option<Scored> {
    if let Some(l) = &matcher.loose {
        let all = LooseWeights { worth: l.alike(), top: 1.0 };
        return score_loosely(talk, l, &all, full, s);
    }
    let weights = vec![(1.0, s.typo_weight); matcher.finders.len()];
    score_talk(talk, matcher, &weights, full, &Scoring { min_share: 0.0, ..s.clone() })
}

impl Next {
    fn new(talk: &Talk, family: Option<usize>, matcher: &Matcher, s: &Scoring, full: &[f64]) -> Option<Self> {
        let scored = guess(talk, matcher, s, full)?;
        let (latest, name) = (talk.head.latest, (talk.head.source, talk.head.id.clone()));
        Some(Self {
            score: scored.score,
            each: scored.each,
            latest,
            name,
            what: family.map_or_else(|| Candidate::Checked(Box::new(talk.clone())), Candidate::Family),
        })
    }

    /// The same one with another weight for each wording.
    fn again(mut self, full: &[f64]) -> Self {
        self.score = self.each.iter().zip(full).map(|(score, full)| score * full).fold(0.0, f64::max);
        self
    }
}

/// The candidates that were checked and may be shown.
struct Checked {
    passed: Vec<Talk>,
    /// How often each term is there.
    numbers: Numbers,
    /// The number of messages there, when nothing was left to check.
    sample: Option<u64>,
}

impl Ord for Next {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let by_score = self.score.total_cmp(&other.score).then(self.latest.cmp(&other.latest));
        by_score.then_with(|| other.name.cmp(&self.name))
    }
}

impl PartialOrd for Next {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Next {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Next {}

/// A unit with the index of its source.
pub type Job = (usize, Unit);

impl Engine<'_> {
    pub fn sources(&self) -> Vec<Configured> {
        let mut all = sources::configured(self.settings, &self.ctx.env);
        all.retain(|s| s.enabled && self.policy.source(s.adapter.id()));
        all
    }

    /// Everything there is to read, the largest first.
    pub fn jobs(&self, all: &[Configured], only: &[String], archived: Archived, extra: &[ArchiveRoot]) -> Vec<Job> {
        self.states(all, only, archived, extra).0
    }

    /// Also returns the older states of packed conversations.
    fn states(
        &self,
        all: &[Configured],
        only: &[String],
        archived: Archived,
        extra: &[ArchiveRoot],
    ) -> (Vec<Job>, Vec<Job>) {
        let mut older = Vec::new();
        // One set for each source: two of them can read the same file.
        let mut seen: Vec<HashSet<_>> = vec![HashSet::new(); all.len()];
        let mut jobs: Vec<Job> = Vec::new();
        let wanted = |s: &Configured| only.is_empty() || only.iter().any(|o| o == s.adapter.id());
        for (i, s) in all.iter().enumerate().filter(|(_, s)| wanted(s)) {
            jobs.extend(s.units(self.ctx, &mut seen[i]).into_iter().map(|u| (i, u)));
        }
        if self.policy.archive() && archived != Archived::Exclude {
            jobs.extend(self.archived(all, wanted, extra, &mut seen));
        }
        for (i, s) in all.iter().enumerate() {
            let (own, rest): (Vec<Job>, Vec<Job>) = jobs.into_iter().partition(|(j, _)| *j == i);
            let mut own = own.into_iter().map(|(_, u)| u).collect();
            older.extend(sources::take_older(s, &mut own, self.ctx).into_values().flatten().map(|u| (i, u)));
            jobs = rest;
            jobs.extend(own.into_iter().map(|u| (i, u)));
        }
        jobs.sort_by_key(|(_, u)| std::cmp::Reverse(u.size));
        (jobs, older)
    }

    /// Everything in the archives on this computer, whether the policy allows it or not.
    fn archived(
        &self,
        all: &[Configured],
        wanted: impl Fn(&Configured) -> bool,
        extra: &[ArchiveRoot],
        seen: &mut [HashSet<std::path::PathBuf>],
    ) -> Vec<Job> {
        let mut jobs = Vec::new();
        let own = self
            .settings
            .archives
            .iter()
            .filter(|a| a.host.is_none())
            .map(|a| (&a.path, &a.source, &a.files))
            .chain(extra.iter().map(|a| (&a.path, &a.source, &a.files)));
        for (path, source, files) in own {
            let Some((i, s)) = all.iter().enumerate().find(|(_, s)| s.adapter.id() == source) else { continue };
            if wanted(s) {
                let root = self.ctx.env.expand(path);
                jobs.extend(s.archive(&root, files, self.ctx, &mut seen[i]).into_iter().map(|u| (i, u)));
            }
        }
        jobs
    }

    /// What a search reads, and the copies that it leaves out, with the names of those that
    /// cannot be reached. An archive that is not searched is read without a warning.
    fn jobs_and_copies(&self, all: &[Configured], request: &SearchRequest) -> (Vec<Job>, Vec<Job>, Lost) {
        let (part, quiet) = (self.ctx.one(), self.ctx.quiet(None));
        let walk = Engine { ctx: &part, ..*self };
        let (jobs, mut rest) = walk.states(all, &request.sources, request.archived, &request.archives);
        if !self.policy.archive() || request.archived == Archived::Exclude {
            let wanted =
                |s: &Configured| request.sources.is_empty() || request.sources.iter().any(|o| o == s.adapter.id());
            rest.extend(Engine { ctx: &quiet, ..*self }.archived(
                all,
                wanted,
                &[],
                &mut vec![HashSet::new(); all.len()],
            ));
        }
        self.ctx.absorb(&part, None);
        let mut lost = part.lost();
        lost.add(quiet.lost());
        (jobs, rest, lost)
    }

    /// Links are read even when the search or the policy leaves their source
    /// out, so that a subagent or an archived thread of one tool is known as such
    /// in the files of the other. What the policy hides has no name here.
    fn links(&self) -> Links {
        let links = self.all_links();
        if self.policy.needs_links() && links.lost != Lost::default() {
            self.ctx.note("search", UNCHECKED, None, 1);
        }
        Links { all: self.allowed(links.all), ..links }
    }

    /// Asks once more about these conversations. The text is there already, so a message that
    /// came after a change of its thread is never shown without that change.
    fn late(&self, names: &HashSet<String>, early: &Links) -> Late {
        #[cfg(test)]
        another_program_writes();
        let mut late = Late::default();
        let quiet = self.ctx.quiet(None);
        late.is_known = self.ask_again(&quiet, names, &mut late).is_some();
        self.ctx.absorb_fd_flags(&quiet);
        // What was damaged at the start has its warning already. All damage counts, not only that
        // of what was found.
        let is_old = late.lost.names.is_subset(&early.lost.names) && late.lost.sources.is_subset(&early.lost.sources);
        late.is_whole = early.is_known && late.is_known && (is_old || !self.policy.needs_links());
        // Past the time limit, the answer says that it is incomplete.
        // When the first reading failed, each answer says so: whether this one fails depends on
        // what was found.
        if !(late.is_whole || self.ctx.expired()) {
            self.ctx.note("search", UNCHECKED, None, 1);
        }
        late
    }

    /// What was found is kept, also when a later step or another database fails.
    fn ask_again(&self, quiet: &Ctx, names: &HashSet<String>, late: &mut Late) -> Option<()> {
        let mut all = sources::configured(self.settings, &self.ctx.env);
        all.retain(|s| s.enabled && s.adapter.drives_others());
        late.driven = all.iter().flat_map(|s| s.adapter.can_run()).map(|id| (*id).to_owned()).collect();
        late.drivers = all.iter().map(|s| s.adapter.id().to_owned()).collect();
        let (mut is_known, mut linked) = (true, Vec::new());
        for s in &all {
            for unit in s.units(quiet, &mut HashSet::new()) {
                let state = s.adapter.state(&unit, names, quiet);
                late.lost.add(state.lost);
                linked.extend(state.linked);
                is_known &= state.found.is_some();
                let (own, links) = state.found.unwrap_or_default();
                late.own.extend(own.into_iter().map(|c| ((c.key(), unit.path.clone()), c)));
                for mut link in links.into_iter().filter(|l| !l.deleted) {
                    link.not_typed = sources::all_not_typed(late.links.get(&link.inner).into_iter().chain([&link]));
                    late.links.insert(link.inner.clone(), link);
                }
            }
        }
        // Half an answer can miss a change. Nobody knows then what a link allows, so what it leads
        // to is lost. That is every link: this look also counts for results that come later.
        let is_known = is_known && !quiet.expired() && !has_lost_database(quiet, &all);
        if !is_known {
            late.lost.names.extend(linked);
        }
        is_known.then_some(())
    }

    fn allowed(&self, mut links: HashMap<String, Link>) -> HashMap<String, Link> {
        for link in links.values_mut() {
            let (source, id) = link.outer.split_once(':').unwrap_or_default();
            let mut outer = Conversation::new(source, id);
            outer.archived = link.archived;
            link.folder.iter().for_each(|f| outer.add_folder(f));
            if !self.policy.source(source) || self.policy.check(&outer).is_err() {
                link.outer.clear();
                link.title = None;
            }
        }
        links
    }

    fn all_links(&self) -> Links {
        let all = sources::configured(self.settings, &self.ctx.env);
        let quiet = self.ctx.quiet(None);
        let mut out: HashMap<String, Link> = HashMap::new();
        let (mut is_known, mut lost) = (true, Lost::default());
        for s in all.iter().filter(|s| s.enabled && s.adapter.drives_others()) {
            for unit in s.units(&quiet, &mut HashSet::new()) {
                let part = self.ctx.one();
                let links = s.adapter.links(&unit, &part);
                is_known &= !part.lost().unit;
                lost.add(part.lost());
                self.ctx.absorb(&part, None);
                for mut link in links.into_iter().filter(|l| !l.deleted) {
                    link.not_typed = sources::all_not_typed(out.get(&link.inner).into_iter().chain([&link]));
                    out.insert(link.inner.clone(), link);
                }
            }
        }
        is_known &= !has_lost_database(&quiet, &all);
        self.ctx.absorb_fd_flags(&quiet);
        Links { all: out, is_known, lost }
    }

    pub fn threads(&self) -> usize {
        self.settings.search.workers()
    }

    pub fn search(&self, request: &SearchRequest) -> Result<SearchAnswer, Failure> {
        let bad = |why: String| Failure::new(Code::BadRequest, why);
        let matcher = Matcher::new(request).map_err(bad)?;
        self.search_with_matcher(request, matcher)
    }

    /// Browses recent conversations through the same engine pipeline as [`Self::search`],
    /// without requiring search words. Not available under serving restrictions.
    pub fn recent(&self, request: &SearchRequest, sort: crate::config::Sort) -> Result<SearchAnswer, Failure> {
        if self.policy.is_restricted() || self.policy.is_guarded() {
            return Err(Failure::new(Code::Refused, "recent is not available under serving restrictions"));
        }
        let matcher = Matcher::browse(request, sort == crate::config::Sort::Oldest);
        self.search_with_matcher(request, matcher)
    }

    fn search_with_matcher(&self, request: &SearchRequest, matcher: Matcher) -> Result<SearchAnswer, Failure> {
        let bad = |why: String| Failure::new(Code::BadRequest, why);
        let all = self.sources();
        for id in &request.sources {
            if !all.iter().any(|s| s.adapter.id() == id) {
                let why = if !self.policy.source(id) {
                    "is not allowed here"
                } else if self.policy.is_restricted() {
                    // The caller must not learn which names the config has.
                    "is not available here"
                } else if sources::ids().contains(&id.as_str()) || self.settings.custom.contains_key(id) {
                    "is switched off in the config here"
                } else {
                    "is not known here"
                };
                return Err(Failure::new(Code::Refused, format!("source \"{id}\" {why}")));
            }
        }
        // Before anything depends on what is there.
        if self.policy.is_guarded() {
            if self.settings.loose.below == 0 || matcher.browse {
                return self.search_checked(request, &[&matcher]);
            }
            let looser = Matcher::new(request).map_err(bad)?.loosened(request, &self.settings.loose);
            return self.search_checked(request, &[&matcher, &looser]);
        }
        self.with_all_files(|engine| engine.search_unchecked(request, &matcher, &all))
    }

    /// Runs a request that no gate checks. With restrictions, the answer cannot name what is
    /// missing in it. So when the system refuses to open a file, all of it runs once more with
    /// one thread, and when that fails too, the request does.
    fn with_all_files<T>(&self, run: impl Fn(&Engine) -> Result<T, Failure>) -> Result<T, Failure> {
        use crate::handles::{TOO_MANY_OPEN_FILES, clear_fd_exhausted, drain_waiting, take_fd_flags};
        if !self.policy.is_restricted() || self.policy.is_guarded() {
            return run(self);
        }
        let flags = |ctx: &Ctx| {
            let (own, helpers) = (take_fd_flags(), ctx.take_fd_flags());
            (own.0 || helpers.0, own.1 || helpers.1)
        };
        crate::db::wait_with(self.ctx);
        let before = self.ctx.copy_warnings();
        clear_fd_exhausted();
        flags(self.ctx);
        let answer = run(self);
        let (is_refused, is_doubtful) = flags(self.ctx);
        // The survey of `show` ends with this error itself.
        if !is_doubtful && !answer.as_ref().is_err_and(|e| e.message == TOO_MANY_OPEN_FILES) {
            return answer;
        }
        let too_many = || Err(Failure::new(Code::Broken, TOO_MANY_OPEN_FILES));
        if self.ctx.expired() {
            return if is_refused { too_many() } else { answer };
        }
        drain_waiting();
        self.ctx.reset_warnings(before);
        let mut settings = self.settings.clone();
        settings.search.threads = 1;
        let mut ctx = self.ctx.one();
        ctx.threads = 1;
        let answer = run(&Engine { settings: &settings, policy: self.policy, ctx: &ctx });
        // Without the time to finish, that is no whole answer either.
        if flags(&ctx).0 || is_refused && ctx.expired() { too_many() } else { answer }
    }

    /// The search without an exclusion list. All that one search keeps for the next one is made
    /// here, so when this runs again, it uses nothing of the time before.
    fn search_unchecked(
        &self,
        request: &SearchRequest,
        matcher: &Matcher,
        all: &[Configured],
    ) -> Result<SearchAnswer, Failure> {
        let kept = Kept::new(self.links());
        #[cfg(test)]
        another_program_writes();
        let mut found = self.search_with(request, matcher, all, Extra::default(), &kept)?;
        #[cfg(test)]
        tests::between_the_searches(1);
        if !matcher.browse {
            self.search_again(request, all, &mut found, &kept)?;
            // A copy of the first results can be new, or another one, since they were judged.
            let barred = kept.barred.lock().unwrap_or_else(|e| e.into_inner());
            // The own record of a tool that drives others counts only where its text is shown.
            let is_inner = |name: &&String| kept.links.all.contains_key(*name);
            let is_open =
                |f: &Found| !f.also.iter().filter(is_inner).chain([&f.reference]).any(|name| barred.contains(name));
            found.answer.conversations.retain(is_open);
        }
        kept.databases().clear();
        if self.policy.needs_late_look() {
            self.late_look(&mut found, &kept.links);
            let searched = &mut found.answer.searched;
            // Past the time limit it can leave out more than it has to.
            searched.incomplete |= self.ctx.expired();
            for warning in self.warnings() {
                let is_told = |w: &Warning| w.source == warning.source && w.message == warning.message;
                if !searched.warnings.iter().chain(&searched.weak.warnings).any(is_told) {
                    searched.warnings.push(warning);
                }
            }
        }
        let Ranked { mut answer, marks, weak_marks, .. } = found;
        name_apart(&mut answer.conversations, &marks, u32::MAX);
        name_apart(&mut answer.weak, &weak_marks, u32::MAX);
        Ok(answer)
    }

    /// The last check of a search without an exclusion list. It comes once, after all searches.
    /// What the caller may not see any more is left out, and the next one takes its place.
    fn late_look(&self, found: &mut Ranked, early: &Links) {
        let answer = &mut found.answer;
        let mut some = [std::mem::take(&mut answer.conversations), std::mem::take(&mut answer.weak)];
        let mut lists = [&mut answer.conversations, &mut answer.weak];
        let places = some.each_ref().map(Vec::len);
        // There are weak ones only when the first search left room, and then nothing waits there.
        let waits = usize::from(places[1] > 0);
        let mut rest = std::mem::take(&mut found.rest).into_iter();
        let mut last: Option<Late> = None;
        loop {
            let names = |f: &Found| {
                let speaker = f.spoken_by.iter().flat_map(|by| by.names.clone());
                f.also.iter().chain([&f.reference]).cloned().chain(speaker).collect::<Vec<_>>()
            };
            let names = some.iter().flatten().flat_map(names).collect();
            // One that failed is not tried again: each time can wait for a lock.
            let late = last.take().filter(|l| !l.is_known).unwrap_or_else(|| self.late(&names, early));
            // The own record of a tool that drives others counts only where its text is shown.
            let is_inner = |name: &&String| early.all.contains_key(*name) || late.links.contains_key(*name);
            let allows =
                |name: &String, file: &Path, typed: &[u64]| late.allows(self.policy, (name, file), typed, early);
            let is_allowed = |f: &Found| {
                let mut own = f.also.iter().filter(is_inner).chain([&f.reference]);
                own.all(|name| allows(name, &f.file, &f.typed))
                    && f.spoken_by.iter().all(|by| {
                        let mut names = by.names.iter().take(1).chain(by.names.iter().skip(1).filter(is_inner));
                        names.all(|name| allows(name, &by.file, &by.typed))
                    })
            };
            for (list, some) in lists.iter_mut().zip(&mut some) {
                list.extend(some.drain(..).filter(is_allowed));
            }
            let free = places[waits] - lists[waits].len();
            if free == 0 || rest.len() == 0 || self.ctx.expired() {
                break;
            }
            some[waits].extend(rest.by_ref().take(free));
            last = Some(late);
        }
    }

    /// Whether the check could look at everything. If not, there is an error and no answer: one
    /// in part would depend on how many hidden ones were in the way, and what nobody could read
    /// would look as if it was not there.
    fn is_whole(&self, gate: &Gate) -> Result<(), Failure> {
        if gate.was_fd_exhausted() {
            return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
        }
        if gate.was_stopped() || self.ctx.expired() {
            return Err(Failure::new(Code::Broken, LATE));
        }
        Ok(())
    }

    /// How many weak results there is room for. None when the first search found enough. This
    /// depends only on its answer, and so on what the caller sees.
    fn room(&self, request: &SearchRequest, first: &SearchAnswer) -> usize {
        let settings = &self.settings.loose;
        let good = first.conversations.iter().filter(|f| f.usual_score >= loose::GOOD).count();
        if good >= settings.below || first.searched.incomplete { 0 } else { self.free(request, first) }
    }

    /// How many places are free for weak results.
    fn free(&self, request: &SearchRequest, first: &SearchAnswer) -> usize {
        let free = request.limit.saturating_sub(first.conversations.len()).min(self.settings.loose.limit);
        free.saturating_sub(first.weak.len())
    }

    /// The least score of a result, before other results are known.
    fn least(&self, matcher: &Matcher) -> f64 {
        if matcher.loose.is_some() { self.settings.loose.min_score.max(0.0) } else { 0.0 }
    }

    /// When the search found little, the same request is asked once more, with looser rules
    /// for what is a hit. It takes the same way as the first one, with every filter and
    /// every check.
    fn search_again(
        &self,
        request: &SearchRequest,
        all: &[Configured],
        found: &mut Ranked,
        kept: &Kept,
    ) -> Result<(), Failure> {
        let first = &mut found.answer;
        let settings = &self.settings.loose;
        let room = self.room(request, first);
        if room == 0 {
            return Ok(());
        }
        let again = SearchRequest {
            // Those of the first search can come up again.
            limit: room + first.conversations.len(),
            hidden: request.hidden || request.is_own && settings.tools != Tools::None,
            subagents: request.subagents || request.is_own && settings.subagents,
            ..request.clone()
        };
        let calls_only = !request.hidden && settings.tools == Tools::Calls;
        let alone = self.room(request, &SearchAnswer::default());
        let extra = Extra { tools_only: !request.hidden, calls_only, to_parent: !request.subagents, alone };
        let bad = |why: String| Failure::new(Code::BadRequest, why);
        let matcher = Matcher::new(request).map_err(bad)?.loosened(request, settings);
        let mut second = match self.search_with(&again, &matcher, all, extra, kept) {
            Ok(second) => second,
            Err(e) if e.code == Code::BadRequest => {
                first.searched.weak = WeakCoverage::full();
                return Ok(());
            }
            // The time ended. What the first search found is still true.
            Err(_) if self.ctx.expired() => {
                first.searched.weak.incomplete = true;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let new = std::mem::take(&mut second.answer.conversations).into_iter().chain(second.rest).collect();
        found.rest = add_weak(first, new, room, self.settings.loose.min_score);
        found.weak_marks = second.marks;
        let second = second.answer;
        // The time can also have ended after the last file.
        first.searched.weak.incomplete = second.searched.incomplete || self.ctx.expired();
        for warning in second.searched.warnings {
            let is_told = |w: &Warning| w.source == warning.source && w.message == warning.message;
            if !first.searched.warnings.iter().any(is_told) {
                first.searched.weak.warnings.push(warning);
            }
        }
        Ok(())
    }

    fn search_with(
        &self,
        request: &SearchRequest,
        matcher: &Matcher,
        all: &[Configured],
        extra: Extra,
        read_before: &Kept,
    ) -> Result<Ranked, Failure> {
        let bad = |why: String| Failure::new(Code::BadRequest, why);
        let archived = request.archived;
        let judges = self.policy.judges_copies();
        let (mut jobs, mut rest, lost) = if judges {
            self.jobs_and_copies(all, request)
        } else {
            (self.jobs(all, &request.sources, archived, &request.archives), vec![], Lost::default())
        };
        let absent = |is_there: &dyn Fn(&str) -> bool| -> Vec<Warning> {
            let missing = request.sources.iter().filter(|id| !is_there(id));
            let what = "was not searched: no conversations of it were found here";
            missing.map(|id| Warning { source: id.clone(), message: what.into(), count: 1, example: None }).collect()
        };
        // With a rule that hides some, a tool whose conversations are all hidden is like one that is not there. When
        // there is nothing else, the answer is empty in both cases, as it is with a list.
        let is_quiet = self.policy.needs_late_look() && !self.policy.totals;
        let has_jobs = |id: &str| jobs.iter().any(|(i, _)| all[*i].adapter.id() == id);
        let mut missing = absent(&has_jobs);
        if jobs.is_empty() && !is_quiet {
            let mut warnings = self.warnings();
            warnings.extend(missing);
            return Err(Failure { warnings, ..Failure::new(Code::NothingToSearch, "no conversation store found") });
        }
        let read: BTreeMap<usize, (u64, u64)> = jobs.iter().map(|(i, _)| (*i, (0, 0))).collect();
        let early = &read_before.links;
        let links = &early.all;
        let filter = Filter { lost: Some(&early.lost), ..self.filter(request, links, all, false, extra) };
        #[cfg(test)]
        tests::age_units(&mut jobs);
        // An old parent can exclude a recent subagent. Read it before filtering messages
        // by date. With restrictions the refusal count must also be independent of the date.
        let since = request
            .since
            .filter(|_| !self.policy.is_restricted() && filter.skip.is_empty() && filter.exclude.is_empty());
        let mut older = Vec::new();
        if let Some(since) = since {
            // A date in the future says nothing about files.
            if since < time::now() {
                let mut kept = Vec::with_capacity(jobs.len());
                for job in jobs {
                    if may_be_since(&*all[job.0].adapter, &job.1, since) {
                        kept.push(job);
                    } else if extra.to_parent && !judges {
                        older.push(job);
                    }
                }
                jobs = kept;
            }
        }
        let before = jobs.len();
        if !request.subagents {
            // One tool can start hundreds of subagents in another. Their files
            // would be read only to be dropped.
            let left_out = jobs.extract_if(.., |(i, u)| {
                let s = &all[*i].adapter;
                let link = s.id_in_name(u).and_then(|id| links.get(&format!("{}:{id}", s.id())));
                link.is_some_and(|l| l.subagent)
            });
            rest.extend(left_out.filter(|_| judges));
        }
        let skipped = before - jobs.len();
        let hidden = self.policy.hidden(request.hidden);
        // What the second search can need from the same files. The filter leaves it out here.
        let loose = &self.settings.loose;
        let is_first = matcher.loose.is_none() && loose.below > 0 && !matcher.browse;
        let calls_only = extra.calls_only;
        let ask = Ask { hidden, calls_only, subagents: request.subagents, since, ..Ask::default() };
        let wants_calls =
            is_first && !hidden && request.is_own && loose.tools != Tools::None && self.policy.hidden(true);
        let calls_only = calls_only || wants_calls && loose.tools == Tools::Calls;
        let for_both = Ask { hidden: hidden || wants_calls, calls_only, ..ask.clone() };

        // The last look does not ask whether a message of T3 Code itself is still a typed one. So
        // when that is a rule, the second search reads it again.
        let may_hold = self.policy.hidden(true);
        let holds = may_hold && loose.below > 0 && loose.keep_database_mb > 0 && !matcher.browse;

        let kept = std::sync::Arc::new(AtomicUsize::new(0));
        let copies = judges.then(|| Copies::new(self.policy, all, links));
        copies.iter().for_each(|copies| copies.lose(lost.clone()));
        let next = AtomicUsize::new(0);
        let parts = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..self.threads().min(jobs.len()).max(1) {
                scope.spawn(|| {
                    let mut part = Part::new(matcher, kept.clone());
                    loop {
                        let number = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job @ (source, unit)) = jobs.get(number) else { break };
                        if self.ctx.expired() {
                            break;
                        }
                        let adapter = &all[*source].adapter;
                        // Such a file has one conversation, whoever asks, and more of its text
                        // changes nothing else. In other sources it can: it comes from more files,
                        // or a hidden text stands for a message that is there twice. How much
                        // can be kept makes no difference to what is asked for.
                        let keeps = is_first && adapter.is_one_file();
                        let ask = if keeps { &for_both } else { &ask };
                        // With a rule about copies, a database is read again for each search, so that
                        // each one judges all of its conversations.
                        if let Some(copies) = &copies {
                            let mut take = |mut c: Conversation| {
                                let (name, mark) = (c.key(), mark_of(&c, self.policy));
                                let mut own = Part::new(matcher, kept.clone());
                                filter.take(*source, unit, &mut c, mark, Left::All, matcher, &mut own);
                                part.apart.push((name, own));
                            };
                            if let Some(known) = read_before.take(*source, unit) {
                                copies.again(job, known, number, &mut take);
                                continue;
                            }
                            copies.read(job, ask, self.ctx, Some(number), &mut |c| {
                                if keeps {
                                    read_before.add(*source, unit, &c, loose.keep_mb);
                                }
                                take(c);
                            });
                            continue;
                        }
                        // The reader has all texts of a database in memory in any case. They stay
                        // there until no search needs them any more.
                        if holds && adapter.shows_all_text() {
                            let place = (*source, unit.path.clone());
                            let held = read_before.databases().remove(&place);
                            let mut take = |c: &mut Conversation, mark: Mark| {
                                filter.take(*source, unit, c, mark, Left::All, matcher, &mut part);
                            };
                            let only_subagents = held.is_some();
                            let mut database = held.unwrap_or_default();
                            database.all.iter_mut().for_each(|(mark, c)| take(c, *mark));
                            if !only_subagents || ask.subagents && !database.subagents {
                                database.subagents = ask.subagents;
                                let ask = Ask { only_subagents, ..ask.clone() };
                                sources::read(&**adapter, unit, &ask, self.ctx, &mut |mut c| {
                                    let mark = mark_of(&c, self.policy);
                                    take(&mut c, mark);
                                    read_before.hold(&mut database, mark, c, loose.keep_database_mb);
                                });
                            }
                            // One that gave nothing can have been locked, and is read again.
                            if !database.all.is_empty() {
                                read_before.databases().insert(place, database);
                            }
                            continue;
                        }
                        let mut take = |mut c: Conversation| {
                            let mark = mark_of(&c, self.policy);
                            filter.take(*source, unit, &mut c, mark, Left::All, matcher, &mut part);
                        };
                        if let Some(known) = read_before.take(*source, unit) {
                            known.into_iter().for_each(take);
                            continue;
                        }
                        sources::read(&**adapter, unit, ask, self.ctx, &mut |c| {
                            if keeps {
                                read_before.add(*source, unit, &c, loose.keep_mb);
                            }
                            take(c);
                        });
                    }
                    self.ctx.pass_on_fd_flags();
                    parts.lock().unwrap_or_else(|e| e.into_inner()).push(part);
                });
            }
        });
        let mut whole = Part { counts: read, ..Part::new(matcher, kept.clone()) };
        for part in parts.into_inner().unwrap_or_else(|e| e.into_inner()) {
            whole.add(part);
        }
        #[cfg(test)]
        begins(COPIES);
        if let Some(copies) = copies {
            let names: HashSet<String> = whole.apart.iter().map(|(name, _)| name.clone()).collect();
            let barred = copies.finish(&jobs, rest, &names, self.threads(), self.ctx);
            let mut all = read_before.barred.lock().unwrap_or_else(|e| e.into_inner());
            all.extend(barred);
            whole.settle(&all, self.policy.totals);
        }
        if !whole.deferred.is_empty() {
            let mut left_out = filter.left_out.lock().unwrap_or_else(|e| e.into_inner());
            left_out.settle();
            for (names, parent, own) in std::mem::take(&mut whole.deferred) {
                if left_out.has(&names, parent.as_ref()) {
                    own.discard_texts();
                } else {
                    whole.add(own);
                }
            }
        }
        filter.drop_left_out(&mut whole.talks);
        let messages: u64 = whole.counts.values().map(|c| c.1).sum();
        // A weak result is a guess either way. With the same size here and in a search with
        // rules, a list that hides nothing does not change which ones there are.
        let size = if matcher.loose.is_some() { USUAL_SIZE } else { messages };
        // Nobody has judged the copies of a parent, so with such a rule a subagent stays what it is.
        let read = |name: &str| if judges { None } else { self.parent(name, &jobs, &older, &filter) };
        let mut parents = HashMap::new();
        let mut lead = |talks: &mut Vec<Talk>, full: &[f64], limit: usize| {
            if extra.to_parent {
                let judge = Judge::new(matcher, size, &whole.numbers, &request.scoring, full);
                to_parents(talks, &judge, limit, &whole.marks, &mut parents, read);
            }
        };
        // A wording that finds nothing alone changes nothing: one word that it shares with another
        // one is no reason to look at it. So the search goes on as if there were only the others.
        let (count, least) = (matcher.wordings.len(), self.least(matcher));
        let has = |talks: &[Talk], full: &[f64], i: usize, is_wanted: fn(&Talk) -> bool| {
            let judge = Judge::new(matcher, size, &whole.numbers, &request.scoring, full);
            talks.iter().filter(|t| is_wanted(t)).any(|t| judge.score(t).is_some_and(|s| s.each[i] >= least))
        };
        let mut finds = |i: usize| {
            let full = only(i, count);
            if !extra.to_parent {
                return has(&whole.talks, &full, i, |_| true);
            }
            // What a subagent has can count less for the one that started it.
            has(&whole.talks, &full, i, |t| !t.head.subagent)
                || has(&whole.talks, &full, i, |t| t.head.subagent) && {
                    let mut talks = whole.talks.clone();
                    lead(&mut talks, &full, extra.alone);
                    has(&talks, &full, i, |_| true)
                }
        };
        let on: Vec<bool> = (0..count).map(|i| count < 2 || finds(i)).collect();
        let is_full = whole.kept.load(Ordering::Relaxed) > MAX_KEPT;
        if is_full && on.contains(&true) && on.contains(&false) {
            // The texts for the wordings that find nothing took the space.
            let queries = different(&request.queries).into_iter().zip(&on).filter(|(_, on)| **on).map(|(q, _)| q);
            let request = SearchRequest { queries: queries.collect(), ..request.clone() };
            let own = Matcher::new(&request).map_err(bad)?;
            let own = if matcher.loose.is_some() { own.loosened(&request, loose) } else { own };
            // The words that only the others have are still missing.
            let absent = self.absent(matcher, &whole.numbers);
            let mut found = self.search_with(&request, &own, all, extra, read_before)?;
            let searched = &mut found.answer.searched;
            if !searched.incomplete && searched.warnings.is_empty() {
                searched.hints.retain(|h| h.source != "search");
                searched.hints.splice(..0, absent);
            }
            return Ok(found);
        }
        self.ctx.note("search", UNDATED, None, whole.undated);
        if is_full {
            return Err(bad(TOO_MANY.into()));
        }
        let full = fullness(matcher, messages, &whole.numbers, &request.scoring, Counted::Store, &on);
        lead(&mut whole.talks, &full, request.limit);
        let mut found = ranked(whole.talks, matcher, request, size, &whole.numbers, None, &full);
        let mut rest = found.split_off(found.len().min(request.limit));
        if !self.policy.needs_late_look() {
            rest.clear();
        }
        if is_quiet {
            if !early.is_known {
                // Nobody knows which of these the late look hides.
                let everything = sources::builtin();
                let drivers: Vec<_> = everything.iter().filter(|a| a.drives_others()).collect();
                let unsure = |id: &str| drivers.iter().any(|a| a.id() == id || a.can_run().contains(&id));
                whole.counts.retain(|i, _| !unsure(all[*i].adapter.id()));
            }
            whole.counts.retain(|_, (conversations, _)| *conversations > 0);
            missing = absent(&|id| whole.counts.keys().any(|i| all[*i].adapter.id() == id));
            if whole.counts.is_empty() {
                // It says no more than the empty `sources` of this answer. With a list, `serve` keeps that back.
                missing.push(Warning { source: "serve".into(), message: NONE_LEFT.into(), count: 1, example: None });
            }
        }
        let messages = whole.counts.values().map(|c| c.1).sum();
        let mut warnings = self.warnings();
        warnings.extend(missing);
        let mut hints = Vec::new();
        if !self.ctx.was_stopped() && warnings.is_empty() {
            hints.extend(self.absent(matcher, &whole.numbers));
        }
        // The file count comes from before the access checks. A restricted caller must
        // learn nothing about those files, even when it asks to include subagents. With
        // enough results, it would only repeat itself in every search.
        if self.may_hint(matcher) && skipped > 0 && found.len() < FEW.min(request.limit) {
            let files = if skipped == 1 { "file" } else { "files" };
            hints.push(Warning {
                source: "subagents".into(),
                message: format!("skipped {skipped} linked subagent {files}. Use --subagents to search them too"),
                count: skipped as u64,
                example: None,
            });
        }
        let answer = SearchAnswer {
            conversations: found,
            weak: vec![],
            searched: Coverage {
                totals_withheld: false,
                conversations: whole.counts.values().map(|c| c.0).sum(),
                messages,
                sources: whole
                    .counts
                    .into_iter()
                    .map(|(i, (conversations, messages))| SourceCount {
                        source: all[i].adapter.id().to_owned(),
                        conversations,
                        messages,
                    })
                    .collect(),
                incomplete: self.ctx.was_stopped(),
                outside_folder: whole.outside,
                unknown_folder: whole.unknown,
                excluded: 0,
                warnings,
                hints,
                weak: WeakCoverage::default(),
            },
        };
        Ok(Ranked { answer, rest, marks: whole.marks, weak_marks: Marks::default() })
    }

    /// A caller with restrictions gets no hints, because they can come from what it may not see.
    fn may_hint(&self, matcher: &Matcher) -> bool {
        !self.policy.is_restricted() && !matcher.browse
    }

    /// Names the words that no message has, when others of the request were found. When all of
    /// them are missing, the answer is empty and says enough.
    fn absent(&self, matcher: &Matcher, numbers: &Numbers) -> Option<Warning> {
        // The near count includes exact hits and other forms of the word.
        let words = matcher.finders.iter().zip(&numbers.near).filter(|(_, hits)| **hits == 0);
        let words: Vec<_> = words.map(|(finder, _)| format!("\"{}\"", finder.word())).collect();
        let is_part = !words.is_empty() && words.len() < matcher.finders.len();
        let more = words.len().saturating_sub(MOST_NAMED);
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        (is_part && self.may_hint(matcher)).then(|| Warning {
            source: "search".into(),
            message: format!("no direct match for {}{more}", words[..words.len().min(MOST_NAMED)].join(", ")),
            count: words.len() as u64,
            example: None,
        })
    }

    /// The head of a conversation that started a subagent, when it passes every filter itself.
    fn parent(&self, name: &str, jobs: &[Job], older: &[Job], filter: &Filter) -> Option<Head> {
        let (source, id) = name.split_once(':')?;
        let ask = Ask { subagents: true, id: Some(id.to_owned()), ..Ask::default() };
        let mut all: Vec<Head> = Vec::new();
        for (i, unit) in jobs.iter().chain(older).filter(|(i, _)| filter.sources[*i].adapter.id() == source) {
            let adapter = &filter.sources[*i].adapter;
            if !adapter.may_hold(unit, id) {
                continue;
            }
            sources::read(&**adapter, unit, &ask, self.ctx, &mut |mut c| {
                let mark = mark_of(&c, self.policy);
                if c.id == id && filter.admits(*i, unit, &mut c, mark, &mut Part::default()) {
                    all.push(filter.head(*i, unit, &c, mark, Left::All));
                }
            });
            if self.ctx.expired() {
                return None;
            }
        }
        // It can be in the store and in an archive.
        all.into_iter().min_by(|a, b| (a.archived, &a.file).cmp(&(b.archived, &b.file)))
    }

    fn filter<'b>(
        &'b self,
        request: &'b SearchRequest,
        links: &'b HashMap<String, Link>,
        sources: &'b [Configured],
        is_first: bool,
        extra: Extra,
    ) -> Filter<'b> {
        let exclude = self.excluded(request, sources);
        self.filter_without(exclude, request, links, sources, is_first, extra)
    }

    /// The folders to leave out, with the worktrees that T3 Code made for a project in one of them.
    fn excluded(&self, request: &SearchRequest, sources: &[Configured]) -> Vec<String> {
        let mut out = [&self.settings.search.exclude_folders[..], &request.exclude_folders].concat();
        if out.is_empty() {
            return out;
        }
        let real = self.really_excluded();
        let quiet = self.ctx.quiet(None);
        for s in sources.iter().filter(|s| s.enabled && s.adapter.drives_others()) {
            for unit in s.units(&quiet, &mut HashSet::new()) {
                let all = s.adapter.worktrees(&unit, &quiet).into_iter();
                let of_project =
                    |root: &str| out.iter().any(|f| is_under(&self.ctx.env, root, f)) || is_really_under(root, &real);
                let more: Vec<String> =
                    all.filter(|(_, root)| root.as_deref().is_some_and(of_project)).map(|w| w.0).collect();
                out.extend(more);
            }
        }
        self.ctx.absorb_fd_flags(&quiet);
        out
    }

    /// Where the folders of the user's own setting really are. Not those of a caller: what it
    /// finds must not tell it where the links on this computer go.
    fn really_excluded(&self) -> Vec<PathBuf> {
        let all = self.settings.search.exclude_folders.iter();
        all.filter_map(|f| crate::policy::resolve(&self.ctx.env.expand(f))).collect()
    }

    fn filter_without<'b>(
        &'b self,
        exclude: Vec<String>,
        request: &'b SearchRequest,
        links: &'b HashMap<String, Link>,
        sources: &'b [Configured],
        is_first: bool,
        extra: Extra,
    ) -> Filter<'b> {
        let search = &self.settings.search;
        let mut skip: HashSet<&str> =
            search.exclude_conversations.iter().chain(&request.exclude_conversations).map(String::as_str).collect();
        // The record of the tool that ran a conversation is the same conversation. A subagent
        // can have started another one.
        loop {
            let is_new = |l: &&Link| {
                let is_part = [&l.inner, &l.outer, &l.parent].iter().any(|name| skip.contains(name.as_str()));
                is_part && !l.outer.is_empty() && !skip.contains(l.outer.as_str())
            };
            let more: Vec<&str> = links.values().filter(is_new).map(|l| l.outer.as_str()).collect();
            if more.is_empty() {
                break;
            }
            skip.extend(more);
        }
        let really_excluded = self.really_excluded();
        let mut left_out = LeftOut::default();
        if !exclude.is_empty() {
            for l in links.values().filter(|l| !l.outer.is_empty()) {
                if let Some(folder) = &l.folder
                    && (exclude.iter().any(|f| is_under(&self.ctx.env, folder, f))
                        || is_really_under(folder, &really_excluded))
                {
                    left_out.parents.insert(l.outer.clone());
                }
            }
        }
        Filter {
            request,
            policy: self.policy,
            archived: request.archived,
            hidden: self.policy.hidden(request.hidden),
            links,
            lost: None,
            sources,
            exclude,
            really_excluded,
            really_out: Mutex::default(),
            skip,
            left_out: left_out.into(),
            is_first,
            extra,
            ctx: self.ctx,
        }
    }

    /// The search with an exclusion list. Every conversation is ranked by its own
    /// text alone, and then checked from the best one down, until enough of them
    /// passed. The final order and the scores come from those that passed. So the
    /// answer is the same as if the hidden ones did not exist.
    ///
    /// The second matcher is the one of the looser search. Both have the same request, because
    /// a caller gets tools and subagents only when it asks for them. So one reading finds the
    /// candidates of both, and what the check of a family says counts for both.
    fn search_checked(&self, request: &SearchRequest, matchers: &[&Matcher]) -> Result<SearchAnswer, Failure> {
        let mut gate = Gate::new(self, None)?;
        let links = self.allowed(gate.live_links());
        let all = gate.all.clone();
        let first = self.filter(request, &links, &all, true, Extra::default());
        let (strict, looser) = (matchers[0], matchers.get(1).copied());
        // What the survey has read stays here until the first search is known to leave room.
        let later = Later::new(self.settings.loose.keep_mb);
        let unwanted: Mutex<Vec<(usize, Conversation)>> = Mutex::default();
        let parts = gate.survey(
            first.hidden,
            // The filter leaves the others out, whatever is in them.
            |job, c, earliest, latest| {
                first.leaves_out(c, mark_of(c, self.policy));
                let is_agent = c.subagent || links.get(&c.key()).is_some_and(|l| l.subagent);
                // Something else that is found can have the same id, and then needs its mark.
                let is_apart = is_unique(&c.key()) || c.id.starts_with("agent-");
                if is_agent && !request.subagents && is_apart {
                    return false;
                }
                if !first.hidden && is_apart {
                    if request.since.is_some_and(|s| latest.is_none_or(|t| t < s)) {
                        return false;
                    }
                    if request.until.is_some_and(|u| earliest.is_none_or(|t| t >= u)) {
                        return false;
                    }
                }
                if c.messages.is_empty() || self.policy.totals || !is_apart || first.may_match(c, strict) {
                    return true;
                }
                let Some(looser) = looser else { return false };
                if later.takes(c) {
                    unwanted.lock().unwrap_or_else(|e| e.into_inner()).push((job, c.clone()));
                    return false;
                }
                first.may_match(c, looser)
            },
            || Both::new(matchers),
            |job, c, left, both| first.take_both(job, c, left, matchers, &later, both),
        )?;
        if gate.has_unknown || gate.has_holes && self.policy.totals {
            self.ctx.note("search", UNCHECKED, None, 1);
        }
        let mut unwanted = unwanted.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut marks: Vec<Marks> = matchers.iter().map(|_| Marks::default()).collect();
        let mut candidates: Vec<Vec<Talk>> = matchers.iter().map(|_| vec![]).collect();
        let mut waiting = Vec::new();
        for both in parts {
            for ((part, own), marks) in both.parts.into_iter().zip(&mut candidates).zip(&mut marks) {
                marks.extend(part.marks);
                own.extend(part.talks.into_iter().filter(|talk| gate.is_open(&talk.head.keys[0])));
            }
            waiting.extend(both.later);
        }
        candidates.iter_mut().for_each(|talks| first.drop_left_out(talks));
        let mut families: HashSet<usize> = HashSet::new();
        let mut looser_marks = Marks::default();
        let left_out = first.left_out.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let second =
            Filter { left_out: left_out.into(), ..self.filter(request, &links, &all, false, Extra::default()) };
        let mut known = Known { later, ..Known::default() };
        let (mut answer, mut weak) = (SearchAnswer::default(), WeakCoverage::default());
        #[cfg(test)]
        begins(FIRST_CHECK);
        // Every request takes all rounds twice, whatever could not be read. A second time only for
        // what matches would tell that something hidden does. What was checked is known by then,
        // so this only puts it in order again.
        for is_second in [false, true] {
            // A matcher that found too much is not asked again in this try.
            let mut is_full = vec![false; matchers.len()];
            // Each round only collects and ranks. The last check comes once, after all of them.
            let mut round = |at: usize, limit: usize, wanted: u32| {
                if is_full[at] {
                    return Ok((vec![], 0));
                }
                #[cfg(test)]
                tests::ROUNDS.set(tests::ROUNDS.get() + 1);
                let mut own = std::mem::take(&mut candidates[at]);
                if at > 0 {
                    let (waiting, unwanted) = (std::mem::take(&mut waiting), std::mem::take(&mut unwanted));
                    let (mut talks, marks) = self.look_again(&gate, &first, matchers[at], waiting, unwanted);
                    first.drop_left_out(&mut talks);
                    own.extend(talks);
                    looser_marks.extend(marks);
                }
                families.extend(own.iter().filter_map(|talk| gate.family(&talk.head.keys[0])));
                gate.register_candidates(&families.iter().copied().collect::<Vec<_>>());
                let request = SearchRequest { limit, ..request.clone() };
                let found = self.check_in_order(&request, (matchers, at), wanted, &own, &gate, &second, &mut known);
                is_full[at] = found.is_err();
                candidates[at] = own;
                found
            };
            // Without what could not be read, the first try can find too much. The second one says.
            let (found, is_over) = match round(0, request.limit, every(strict)) {
                Err(e) if !is_second && e.code == Code::BadRequest => ((vec![], every(strict)), true),
                found => (found?, false),
            };
            let (conversations, counted) = found;
            answer = SearchAnswer { conversations, ..SearchAnswer::default() };
            #[cfg(test)]
            tests::between_the_searches(1);
            weak = WeakCoverage::default();
            let mut more = |answer: &SearchAnswer, at: usize, room: usize, wanted: u32| {
                match round(at, room + answer.conversations.len() + answer.weak.len(), wanted) {
                    // Only what may be shown takes the space, so this tells nothing about the rest.
                    Err(e) if e.code == Code::BadRequest => {
                        weak = WeakCoverage::full();
                        Ok(vec![])
                    }
                    found => found.map(|(found, _)| found),
                }
            };
            if matchers.len() > 1 && !is_over {
                let least = self.settings.loose.min_score;
                // That a wording has too few of its words is an estimate, and it can be wrong for a
                // rare word. So what such wordings find alone takes places that are free.
                let room = self.free(request, &answer);
                if room > 0 && counted != every(strict) {
                    let mut found = Vec::new();
                    for i in (0..strict.wordings.len()).filter(|i| counted >> i & 1 == 0) {
                        found.extend(more(&answer, 0, room, 1 << i)?);
                    }
                    add_weak(&mut answer, found, room, least);
                    #[cfg(test)]
                    tests::between_the_searches(2);
                }
                let room = self.room(request, &answer);
                if room > 0 {
                    let found = more(&answer, 1, room, every(strict))?;
                    add_weak(&mut answer, found, room, least);
                }
            }
            if is_second {
                // There is no third try.
                gate.take_unread();
                break;
            }
            #[cfg(test)]
            begins(SECOND_TRY);
            // Before the second try. After it, the time of this would depend on what matches.
            known.can_read = gate.can_read(|i| second.wants(i));
            self.is_whole(&gate)?;
            // Some could not be read at the first try. What passes now changes the scores and how
            // much room is left.
            known.unread = gate.take_unread();
            known.checked.retain(|family, _| !known.unread.contains(family));
            known.rounds.clear();
        }
        // The names of the looser search come after those of the first one.
        let mut names = vec![std::mem::take(&mut marks[0])];
        if looser.is_some() {
            looser_marks.extend(std::mem::take(&mut marks[1]));
            looser_marks.extend(names[0].clone());
            names.push(looser_marks);
        }
        let is_whole = self.last_check(request, matchers, &gate, &second, (&known, &names), &mut answer)?;
        let warnings = self.warnings();
        if !self.policy.totals {
            // These would tell that something hidden is there, or when it changes.
            answer.searched =
                Coverage { incomplete: !is_whole, totals_withheld: true, warnings, weak, ..Coverage::default() };
            return Ok(answer);
        }
        let searched = gate.jobs.iter().map(|(i, _)| *i).collect::<std::collections::BTreeSet<_>>();
        let searched = searched.into_iter().filter(|i| second.wants(*i));
        let sources: Vec<SourceCount> = searched
            .map(|i| {
                let (conversations, messages) = gate.counts.get(&i).copied().unwrap_or_default();
                SourceCount { source: all[i].adapter.id().to_owned(), conversations, messages }
            })
            .collect();
        answer.searched = Coverage {
            conversations: sources.iter().map(|s| s.conversations).sum(),
            messages: sources.iter().map(|s| s.messages).sum(),
            sources,
            incomplete: !is_whole,
            excluded: gate.excluded,
            warnings,
            weak,
            ..Coverage::default()
        };
        Ok(answer)
    }

    /// The candidates of the looser search in what the survey put aside: first what a rule was
    /// asked about already, then what the first search did not want.
    fn look_again(
        &self,
        gate: &Gate,
        filter: &Filter,
        matcher: &Matcher,
        waiting: Vec<Waiting>,
        unwanted: Vec<(usize, Conversation)>,
    ) -> (Vec<Talk>, Marks) {
        let judged = waiting.into_iter().map(|w| (w, None));
        let rest = unwanted.into_iter().map(|(job, c)| {
            let mark = mark_of(&c, self.policy);
            ((gate.jobs[job].clone(), c, Left::All, mark), Some(job))
        });
        let all: Mutex<Vec<_>> = Mutex::new(judged.chain(rest).collect());
        let found = Mutex::new((Vec::new(), Marks::default()));
        std::thread::scope(|scope| {
            for _ in 0..self.threads() {
                scope.spawn(|| {
                    let mut part = Part::new(matcher, Arc::default());
                    while !self.ctx.expired() {
                        let Some(next) = all.lock().unwrap_or_else(|e| e.into_inner()).pop() else { break };
                        let (((source, unit), mut c, mut left, mark), job) = next;
                        if !gate.is_open(&c.key()) {
                            continue;
                        }
                        if let Some(job) = job {
                            left = gate.judge(job, &mut c);
                        }
                        if left != Left::Nothing {
                            filter.take(source, &unit, &mut c, mark, left, matcher, &mut part);
                        }
                    }
                    let mut found = found.lock().unwrap_or_else(|e| e.into_inner());
                    found.0.extend(part.talks);
                    found.1.extend(part.marks);
                });
            }
        });
        found.into_inner().unwrap_or_else(|e| e.into_inner())
    }

    /// Which wordings something that may be shown has enough of. The others change nothing, as if
    /// nobody had asked for them. When there is enough of none, one word is enough. It is also
    /// enough when only the wordings that were left out before are `wanted`: then the score, which
    /// knows how rare a word is, decides about each result.
    ///
    /// The words count the same here. Only a search for the wording alone would tell what each
    /// one counts, and that can check many conversations against the rules. So this is not always
    /// the same as "it finds something alone", which the search without rules asks: a wording
    /// that has just enough words and only common ones still counts, and one that finds something
    /// only because of a single rare word does not when another wording has enough.
    #[allow(clippy::too_many_arguments)]
    fn find_wordings(
        &self,
        candidates: &[Talk],
        scoring: &Scoring,
        (matchers, at): (&[&Matcher], usize),
        wanted: u32,
        gate: &Gate,
        second: &Filter,
        known: &mut Known,
    ) -> Result<Vec<bool>, Failure> {
        let matcher = matchers[at];
        let full: Vec<f64> = (0..matcher.wordings.len()).map(|i| f64::from(wanted >> i & 1)).collect();
        if full.len() < 2 {
            return Ok(vec![true; full.len()]);
        }
        let least = self.least(matcher);
        let over = |scored: Option<Scored>, least: f64| -> Vec<bool> {
            scored.map(|s| s.each.iter().map(|score| *score >= least).collect()).unwrap_or_default()
        };
        if wanted == every(matcher) {
            let enough = |talk: &Talk| over(alike(talk, matcher, scoring, &full), least);
            let on = self.wordings_with(enough, candidates, scoring, (matchers, at), gate, second, known)?;
            if on.contains(&true) {
                return Ok(on);
            }
        }
        let any = |talk: &Talk| over(guess(talk, matcher, scoring, &full), 0.0);
        self.wordings_with(any, candidates, scoring, (matchers, at), gate, second, known)
    }

    /// For each wording whether something that may be shown `has` it. It checks the best
    /// candidate of each one, which the search mostly needs anyway, and more only when a rule
    /// hides that one.
    #[allow(clippy::too_many_arguments)]
    fn wordings_with(
        &self,
        has: impl Fn(&Talk) -> Vec<bool>,
        candidates: &[Talk],
        scoring: &Scoring,
        (matchers, at): (&[&Matcher], usize),
        gate: &Gate,
        second: &Filter,
        known: &mut Known,
    ) -> Result<Vec<bool>, Failure> {
        let (matcher, count) = (matchers[at], matchers[at].wordings.len());
        let mut on = vec![false; count];
        let add = |on: &mut Vec<bool>, talk: &Talk| on.iter_mut().zip(has(talk)).for_each(|(on, has)| *on |= has);
        let mut open: Vec<std::collections::BinaryHeap<Next>> = on.iter().map(|_| Default::default()).collect();
        for talk in candidates {
            let family = gate.family(&talk.head.keys[0]);
            if family.is_none() {
                add(&mut on, talk);
                continue;
            }
            for (i, _) in has(talk).into_iter().enumerate().filter(|(_, has)| *has) {
                open[i].extend(Next::new(talk, family, matcher, scoring, &only(i, count)));
            }
        }
        // First the best one of each wording, and then as many as there are threads.
        let mut each = 1;
        loop {
            let mut families = Vec::new();
            for (own, _) in open.iter_mut().zip(&on).filter(|(_, on)| !**on) {
                for next in std::iter::from_fn(|| own.pop()).take(each) {
                    if let Candidate::Family(family) = next.what
                        && !families.contains(&family)
                    {
                        families.push(family);
                    }
                }
            }
            if families.is_empty() {
                return Ok(on);
            }
            check_families(&families, gate, second, (matchers, at), known);
            self.is_whole(gate)?;
            for family in families {
                let Some(Some((from, both))) = known.checked.get_mut(&family) else { continue };
                for talk in second.ready(both, at - *from, matcher).into_iter().flatten() {
                    add(&mut on, talk);
                }
            }
            each = self.threads().max(1);
        }
    }

    /// The results of the matcher with the number `at` from its own candidates, and the wordings
    /// that they come from. They can only be shown after [`Self::last_check`].
    #[allow(clippy::too_many_arguments)]
    fn check_in_order(
        &self,
        request: &SearchRequest,
        (matchers, at): (&[&Matcher], usize),
        wanted: u32,
        candidates: &[Talk],
        gate: &Gate,
        second: &Filter,
        known: &mut Known,
    ) -> Result<(Vec<Found>, u32), Failure> {
        let (matcher, scoring) = (matchers[at], &request.scoring);
        let on = self.find_wordings(candidates, scoring, (matchers, at), wanted, gate, second, known)?;
        if !on.contains(&true) {
            return Ok((vec![], 0));
        }
        // These get only free places, so many conversations with a common word are not worth it.
        let is_brief = wanted != every(matcher);
        let full: Vec<f64> = on.iter().map(|on| f64::from(u8::from(*on))).collect();
        let Checked { passed, numbers, sample } =
            self.check_wordings(request, (matchers, at), candidates, (&full, is_brief), gate, second, known)?;
        let (mut undated, mut size) = (0, 0);
        for talk in &passed {
            undated += talk.undated;
            for m in talk.matches.iter() {
                size += m.snippets.iter().filter(|(i, _)| on[usize::from(*i)]).map(|s| s.1.len()).sum::<usize>();
            }
        }
        #[cfg(not(test))]
        let most = MAX_KEPT;
        #[cfg(test)]
        let most = tests::MOST_KEPT.get();
        if size > most {
            return Err(Failure::new(Code::BadRequest, TOO_MANY));
        }
        self.ctx.note("search", UNDATED, None, undated);
        let sum = passed.iter().map(|t| t.messages).sum();
        let full = fullness(matcher, sum, &numbers, scoring, Counted::Checked, &on);
        let round = Round { at, full, numbers, sample };
        let mut found = round.score(passed, matcher, request);
        found.iter_mut().for_each(|f| f.round = known.rounds.len());
        let asked = asked(&round.full);
        known.rounds.push(round);
        Ok((found, asked))
    }

    /// The last check of a search with rules, which gives the texts that are shown. It comes once,
    /// after all rounds, for everything in the answer, so nothing gets older while a later round
    /// goes on. What is not allowed any more is left out, and nothing takes its place. The result
    /// is false when a database could not be read, whatever is in it.
    fn last_check(
        &self,
        request: &SearchRequest,
        matchers: &[&Matcher],
        gate: &Gate,
        second: &Filter,
        (known, names): (&Known, &[Marks]),
        answer: &mut SearchAnswer,
    ) -> Result<bool, Failure> {
        #[cfg(test)]
        begins(LAST_CHECK);
        // Each family once, with the matchers of the rounds that found something in it.
        let mut to_refresh: Vec<(usize, Vec<bool>)> = Vec::new();
        for f in answer.conversations.iter().chain(&answer.weak) {
            let Some(family) = gate.family(&f.reference) else { continue };
            let place = to_refresh.iter().position(|(known, _)| *known == family).unwrap_or_else(|| {
                to_refresh.push((family, vec![false; matchers.len()]));
                to_refresh.len() - 1
            });
            to_refresh[place].1[known.rounds[f.round].at] = true;
        }
        // Different families are read at the same time, each with its own connection and
        // transaction. Only what the answer needs is kept. The whole texts of a family are gone
        // before the same thread reads the next one.
        let refresh = |(family, wanted): &(usize, Vec<bool>), place: &Helper| -> Option<Vec<Vec<Talk>>> {
            let (convs, raw_links) = read_again(gate, *family, place)?;
            let fresh_links = self.allowed(raw_links);
            let exclude = second.exclude.clone();
            let fresh_filter =
                self.filter_without(exclude, request, &fresh_links, second.sources, false, Extra::default());
            {
                let prior = second.left_out.lock().unwrap_or_else(|e| e.into_inner());
                fresh_filter.left_out.lock().unwrap_or_else(|e| e.into_inner()).extend(&prior);
            }
            let mut parts = Both::new(matchers).parts;
            for ((source, unit), mut c, left) in convs {
                let mark = mark_of(&c, self.policy);
                for ((matcher, part), _) in matchers.iter().zip(&mut parts).zip(wanted).filter(|(_, wanted)| **wanted) {
                    fresh_filter.take(source, &unit, &mut c, mark, left, matcher, part);
                }
            }
            Some(
                parts
                    .into_iter()
                    .map(|mut part| {
                        fresh_filter.drop_left_out(&mut part.talks);
                        part.talks
                    })
                    .collect(),
            )
        };
        let mut fresh: HashMap<usize, Option<Vec<Vec<Talk>>>> = HashMap::new();
        // The normal results come last, so that a long weak one does not make them older.
        let normal: HashSet<usize> = answer.conversations.iter().filter_map(|f| gate.family(&f.reference)).collect();
        let (last, first): (Vec<_>, Vec<_>) = to_refresh.into_iter().partition(|(family, _)| normal.contains(family));
        let groups = [first, last];
        for some in &groups {
            // A family for which too many files were open is read once more, alone.
            let mut alone = Vec::new();
            {
                // Given back before a family is read alone, which needs a place of its own.
                let places = gate.places(some.len());
                if let [place] = &places[..] {
                    for one in some {
                        crate::handles::clear_fd_exhausted();
                        let res = refresh(one, place);
                        if crate::handles::take_fd_retry() {
                            alone.push(one);
                        } else {
                            fresh.insert(one.0, res);
                        }
                    }
                } else {
                    let next = AtomicUsize::new(0);
                    let out = Mutex::new((&mut fresh, &mut alone));
                    std::thread::scope(|scope| {
                        for place in places {
                            scope.spawn(|| {
                                let own = place;
                                while !self.ctx.expired() && !gate.was_stopped() {
                                    let Some(one) = some.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                                    crate::handles::clear_fd_exhausted();
                                    let res = refresh(one, &own);
                                    let is_refused = crate::handles::take_fd_retry();
                                    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
                                    if is_refused {
                                        out.1.push(one);
                                    } else {
                                        out.0.insert(one.0, res);
                                    }
                                }
                            });
                        }
                    });
                }
            }
            if !alone.is_empty() && !self.ctx.expired() && !gate.was_stopped() {
                crate::handles::drain_waiting();
                let place = &gate.places(1)[0];
                for one in alone {
                    crate::handles::clear_fd_exhausted();
                    let res = refresh(one, place);
                    if crate::handles::take_fd_exhausted() {
                        gate.mark_fd_exhausted();
                        break;
                    }
                    fresh.insert(one.0, res);
                }
            }
            self.is_whole(gate)?;
        }
        // Some could not be read just now, and get one more try.
        let mut unread = known.unread.clone();
        for family in gate.take_unread() {
            unread.push(family);
            let Some(one) = groups.iter().flatten().find(|(known, _)| *known == family) else { continue };
            crate::handles::clear_fd_exhausted();
            fresh.insert(family, refresh(one, &gate.places(1)[0]));
            if crate::handles::take_fd_exhausted() {
                gate.mark_fd_exhausted();
            }
        }
        // What got a link to something else since the survey is not shown. This is asked after the
        // last text was read.
        let linked = gate.newly_linked();
        let is_same = gate.is_same(|i| second.wants(i));
        self.is_whole(gate)?;
        // Asked in every search, so this does not tell that something was found.
        let is_whole = known.can_read && linked.is_some();
        if !is_whole {
            self.ctx.note("search", UNCHECKED, None, 1);
        }
        // The limit counts for the whole answer. An edit can put another record of the family
        // before the one that was found.
        let every = SearchRequest { limit: usize::MAX, ..request.clone() };
        let mut scored: HashMap<(usize, usize), Vec<Found>> = HashMap::new();
        look_at_all(answer, |f| {
            let family = gate.family(&f.reference)?;
            if linked.as_ref().is_none_or(|new| new.contains(&family)) || !is_same && unread.contains(&family) {
                return None;
            }
            let round = &known.rounds[f.round];
            let talks = fresh.get(&family)?.as_ref()?;
            let entries = scored
                .entry((family, f.round))
                .or_insert_with(|| round.score(talks[round.at].clone(), matchers[round.at], &every));
            Some(Found { round: f.round, ..again(entries, &f)?.clone() })
        });
        answer.weak.retain(|f| f.score >= self.settings.loose.min_score);
        for f in answer.conversations.iter_mut().chain(&mut answer.weak) {
            let round = &known.rounds[f.round];
            name_apart(std::slice::from_mut(f), &names[round.at], asked(&round.full));
        }
        self.is_whole(gate).map(|()| is_whole)
    }

    /// Checks the candidates for the wordings that count, from the best one down, until enough of
    /// them passed. When it `is_brief`, it does not go on when these were not good.
    #[allow(clippy::too_many_arguments)]
    fn check_wordings(
        &self,
        request: &SearchRequest,
        (matchers, at): (&[&Matcher], usize),
        candidates: &[Talk],
        (full, is_brief): (&[f64], bool),
        gate: &Gate,
        second: &Filter,
        known: &mut Known,
    ) -> Result<Checked, Failure> {
        let (matcher, scoring) = (matchers[at], &request.scoring);
        let mut heap = std::collections::BinaryHeap::new();
        let on: Vec<bool> = full.iter().map(|full| *full > 0.0).collect();
        // What each wording counts, as far as it is known.
        let mut full = full.to_vec();
        let mut orders = 1;
        for talk in candidates {
            let family = gate.family(&talk.head.keys[0]);
            heap.extend(Next::new(talk, family, matcher, scoring, &full));
        }
        // How much each term counts, from what passed alone.
        let weigh = |passed: &[Talk]| {
            let mut numbers = matcher.numbers();
            for m in passed.iter().flat_map(|talk| &*talk.matches) {
                numbers.count(&m.terms);
                matcher.loose.iter().for_each(|l| l.count(&m.kinds, &mut numbers.kinds));
            }
            for talk in passed {
                matcher.loose.iter().for_each(|l| l.count(&talk.in_folder, &mut numbers.kinds));
            }
            numbers
        };
        let messages = |passed: &[Talk]| passed.iter().map(|t| t.messages).sum::<u64>();
        // More than asked for, so that the final order has something to choose from.
        let step = (3 * request.limit).max(30);
        let mut enough = step;
        let mut done: HashSet<usize> = HashSet::new();
        let mut names: HashSet<String> = HashSet::new();
        let mut passed: Vec<Talk> = Vec::new();
        let mut count = 0;
        loop {
            if count >= enough && is_brief {
                break;
            }
            if count >= enough {
                // The first order is a guess. Some of these can hold too little of
                // a wording, now that the weights are known.
                let numbers = weigh(&passed);
                let now = fullness(matcher, messages(&passed), &numbers, scoring, Counted::Soon, &on);
                let is_new = now.iter().zip(&full).any(|(now, full)| (*now < 1.0) != (*full < 1.0));
                if is_new && orders <= on.iter().filter(|on| **on).count() {
                    // Until now a common word alone was as good as a long wording. What it
                    // found can hide the others, so the next ones come in a better order.
                    orders += 1;
                    full = now;
                    heap = heap.into_iter().map(|next: Next| next.again(&full)).collect();
                } else {
                    let judge = Judge::new(matcher, USUAL_SIZE, &numbers, scoring, &full);
                    let good = passed.iter().filter(|t| judge.score(t).is_some());
                    // One conversation can have a record in two tools.
                    if good.take(step).count() >= 2 * request.limit {
                        break;
                    }
                }
                enough += step;
            }
            let Some(next) = heap.pop() else { break };
            let family = match next.what {
                Candidate::Checked(talk) => {
                    // The records of one conversation in two tools count once.
                    count += usize::from(!talk.head.keys.iter().any(|k| names.contains(k)));
                    names.extend(talk.head.keys.iter().cloned());
                    passed.push(*talk);
                    continue;
                }
                Candidate::Family(family) if done.contains(&family) => continue,
                Candidate::Family(family) => family,
            };
            // The next ones are checked at the same time, to use every thread, but
            // capped by member count and remaining need so a giant family runs alone
            // instead of holding up small ones or being pulled in past `enough`.
            let (mut families, mut back) = (vec![family], Vec::new());
            let mut work_size = gate.family_size(family);
            let max_members = (self.threads() * 8).max(32);
            let max_families = self.threads().min(enough.saturating_sub(count).max(1));
            while families.len() < max_families && work_size < max_members && back.len() < 4 * step {
                let Some(next) = heap.pop() else { break };
                match next.what {
                    Candidate::Family(f) if done.contains(&f) || families.contains(&f) => {}
                    Candidate::Family(f) => {
                        let sz = gate.family_size(f);
                        if work_size + sz > max_members {
                            back.push(next);
                            break;
                        }
                        work_size += sz;
                        families.push(f);
                    }
                    Candidate::Checked(_) => back.push(next),
                }
            }
            heap.extend(back);
            check_families(&families, gate, second, (matchers, at), known);
            self.is_whole(gate)?;
            for family in &families {
                // They stay there, because the search for the next wordings needs them too.
                let passed = known.checked.get_mut(family).and_then(Option::as_mut);
                let talks = passed.and_then(|(from, both)| second.ready(both, at - *from, matcher));
                for talk in talks.into_iter().flatten() {
                    heap.extend(Next::new(talk, None, matcher, scoring, &full));
                }
            }
            done.extend(families);
        }
        self.is_whole(gate)?;
        // The other records of these conversations add a link or a command.
        passed.extend(heap.into_iter().filter_map(|next| match next.what {
            Candidate::Checked(talk) if talk.head.keys.iter().any(|k| names.contains(k)) => Some(*talk),
            _ => None,
        }));
        let numbers = weigh(&passed);
        // If the queue ran out before we had enough hits, we checked every
        // candidate. With few visible matches, USUAL_SIZE can give rare words
        // almost the same weight as common ones. Only use the messages that
        // passed the full check to estimate the size of the sample. A brief search does the same
        // for what it has read: its stop says only how much is read.
        let is_all = count < enough || is_brief;
        let sample = (matcher.loose.is_none() && is_all && scoring.min_share > 0.0).then(|| messages(&passed));
        Ok(Checked { passed, numbers, sample })
    }

    /// A restricted caller learns only that something could not be read: a path,
    /// a number or an error text can come from what it may not see.
    fn warnings(&self) -> Vec<Warning> {
        let all = self.ctx.warnings();
        if !self.policy.is_restricted() {
            return all;
        }
        const SKIPPED: &str = "some data was skipped. `threadgrep sources` on that computer names it";
        let as_is = |said: &str| [UNCHECKED, UNKNOWN_LINKS, LATE_COPIES].into_iter().find(|known| *known == said);
        let known = |w: Warning| (w.source, as_is(&w.message).unwrap_or(SKIPPED));
        let kinds: std::collections::BTreeSet<_> = all.into_iter().map(known).collect();
        let warning =
            |(source, message): (_, &str)| Warning { source, message: message.into(), count: 1, example: None };
        kinds.into_iter().map(warning).collect()
    }

    pub fn show(&self, request: &ShowRequest) -> Result<ShowAnswer, Failure> {
        let said = self.with_all_files(|engine| engine.show_once(request));
        // The last look is not whole then. Each name gets this, or it would tell which one is there.
        if self.policy.needs_late_look() && self.ctx.expired() {
            return Err(Failure::new(Code::Broken, LATE));
        }
        said
    }

    fn show_once(&self, request: &ShowRequest) -> Result<ShowAnswer, Failure> {
        // An id can contain an @ or end like a mark, so each reading is tried.
        let whole = request.reference.as_str();
        let split = whole.rsplit_once('@').map(|(name, message)| (name, Some(message)));
        let source = whole.split_once(':').filter(|(s, i)| !s.is_empty() && !i.is_empty()).map(|(s, _)| s);
        // Nothing is looked for in a source that is not allowed.
        if source.is_some_and(|s| !self.policy.source(s)) {
            return Err(Failure::new(Code::NotFound, NOT_FOR_YOU));
        }
        // Decided before the conversation is looked for. A hidden one then costs
        // about the same time as one that does not exist.
        let gate = source
            .filter(|_| self.policy.is_restricted())
            .map(|s| {
                let mut gate = Gate::new(self, Some(s))?;
                gate.leave_other_copies(whole)?;
                gate.survey(self.policy.hidden(request.hidden), |_, _, _, _| false, || (), |_, _, _, _| ())?;
                if gate.has_unknown || gate.has_holes && self.policy.totals {
                    self.ctx.note("search", UNCHECKED, None, 1);
                }
                Ok(gate)
            })
            .transpose()?;
        // With a gate that checks all, the list has seen the links already.
        let early = if self.policy.is_guarded() { None } else { Some(self.links()) };
        #[cfg(test)]
        if early.is_some() {
            another_program_writes();
        }
        let look = || {
            let mut first = None;
            for (name, message) in split.into_iter().chain([(whole, None)]) {
                let read = unmarked(name).map(|(name, mark)| (name, Some(mark))).into_iter().chain([(name, None)]);
                for (name, mark) in read {
                    match self.show_message(request, gate.as_ref(), early.as_ref(), name, mark, message) {
                        Err(e) if e.code == Code::NotFound => first = first.or(Some(e)),
                        other => return other,
                    }
                }
            }
            Err(first.unwrap_or_else(|| Failure::new(Code::NotFound, "no such conversation here")))
        };
        let is_missing = |shown: &Result<_, Failure>| {
            shown.as_ref().is_err_and(|e| e.code == Code::NotFound || e.message == UNCHECKED)
        };
        #[cfg(test)]
        begins(FIRST_CHECK);
        let mut shown = look();
        if !is_missing(&shown) {
            return shown;
        }
        // The same for each name, or the answer would tell that this one is there.
        if let Some(gate) = gate.as_ref().filter(|_| self.policy.is_guarded()) {
            #[cfg(test)]
            begins(SECOND_TRY);
            let can_read = gate.can_read(|_| true);
            if !gate.take_unread().is_empty() {
                shown = look();
                if !is_missing(&shown) && gate.is_same(|_| true) {
                    return shown;
                }
                // Only a conversation that is there has a second try, so its error says nothing.
                shown = Err(Failure::new(Code::NotFound, NOT_FOR_YOU));
            }
            self.is_whole(gate)?;
            if !can_read {
                return Err(unchecked());
            }
        }
        let can_look_again = self.can_look_again(gate.as_ref(), early.as_ref());
        match &gate {
            Some(gate) => self.is_whole(gate)?,
            None if self.ctx.expired() => return Err(Failure::new(Code::Broken, LATE)),
            None => {}
        }
        if can_look_again { shown } else { Err(unchecked()) }
    }

    /// Whether what T3 Code runs can be read at the end of a request. When the time is up, the
    /// answer says that itself.
    fn can_look_again(&self, gate: Option<&Gate>, early: Option<&Links>) -> bool {
        let can = match (gate, early) {
            (Some(gate), None) => gate.newly_linked().is_some(),
            (_, Some(early)) if self.policy.needs_late_look() => self.late(&HashSet::new(), early).is_whole,
            _ => true,
        };
        can || self.ctx.expired()
    }

    fn show_message(
        &self,
        request: &ShowRequest,
        gate: Option<&Gate>,
        early: Option<&Links>,
        name: &str,
        mark: Option<&str>,
        message: Option<&str>,
    ) -> Result<ShowAnswer, Failure> {
        let restricted = self.policy.is_restricted();
        // The same words for "does not exist", "not for you" and "no time left".
        let missing = || {
            let why = if restricted { NOT_FOR_YOU } else { "no such conversation here" };
            Failure::new(Code::NotFound, why)
        };
        let (source, id) = name.split_once(':').filter(|(s, i)| !s.is_empty() && !i.is_empty()).ok_or_else(|| {
            Failure::new(Code::BadRequest, "write the conversation as source:id or source:id@message")
        })?;
        if gate.is_some_and(|g| !g.is_open(name)) {
            return Err(missing());
        }
        let checked = gate.filter(|_| self.policy.is_guarded());
        let own = self.sources();
        let all = checked.map_or(&own, |g| &*g.all);
        let hidden = self.policy.hidden(request.hidden);
        let live = checked.map(|gate| self.allowed(gate.live_links())).unwrap_or_default();
        let links = early.map_or(&live, |early| &early.all);
        // More than one when several conversations have this id.
        let mut found: Vec<(Conversation, Job, Left, Mark)> = Vec::new();
        let mut take = |mut c: Conversation, job: &Job, left: Left, links: &HashMap<String, Link>| {
            c.archived |= job.1.place == Place::Archive || links.get(&c.key()).is_some_and(|l| l.archived);
            let is_allowed =
                checked.is_some() || self.policy.check(&c).is_ok() && self.policy.admits(&c, links.get(&c.key()));
            if c.id != id || !is_allowed {
                return;
            }
            let own = mark_of(&c, self.policy);
            if mark.is_some_and(|m| !own.all().any(|own| hex(own).starts_with(m))) {
                return;
            }
            match found.iter_mut().find(|f| f.3 == own || is_unique(name)) {
                // A live file and its archived copy: take the longer one.
                Some(same) if same.0.messages.len() < c.messages.len() => *same = (c, job.clone(), left, own),
                Some(_) => {}
                None => found.push((c, job.clone(), left, own)),
            }
        };
        let mut fresh_links: Option<HashMap<String, Link>> = None;
        if let Some(gate) = checked {
            let family = gate.family(name).ok_or_else(missing)?;
            let own = gate.check(&[family], Vec::new, |job, c, left, own| {
                if c.key() == name && self.policy.source(source) {
                    own.push((c, job.clone(), left));
                }
            });
            if gate.was_fd_exhausted() {
                return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
            }
            #[cfg(test)]
            begins(LAST_CHECK);
            let mut own: Vec<_> = own.into_iter().flatten().flatten().flatten().collect();
            if !own.is_empty() {
                let place = &gate.places(1)[0];
                crate::handles::clear_fd_exhausted();
                let mut refreshed = read_again(gate, family, place);
                if crate::handles::take_fd_retry() {
                    crate::handles::drain_waiting();
                    crate::handles::clear_fd_exhausted();
                    refreshed = read_again(gate, family, place);
                    if crate::handles::take_fd_exhausted() {
                        return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
                    }
                }
                let Some((convs, raw_links)) = refreshed else {
                    return Err(missing());
                };
                fresh_links = Some(self.allowed(raw_links));
                own = convs
                    .into_iter()
                    .filter(|(_, c, _)| c.key() == name && self.policy.source(source))
                    .map(|(job, c, left)| (c, job, left))
                    .collect();
            }
            // It is hidden. An error of the next look would tell that it is there.
            if own.is_empty() {
                return Err(missing());
            }
            let new = gate.newly_linked();
            if gate.was_fd_exhausted() {
                return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
            }
            match new {
                None if !self.ctx.expired() => return Err(unchecked()),
                Some(new) if !new.contains(&family) => {}
                _ => return Err(missing()),
            }
            own.sort_by(|a, b| (a.1.0, &a.1.1.path).cmp(&(b.1.0, &b.1.1.path)));
            // Only the newest link counts: the older one can say that it is archived.
            let links = fresh_links.as_ref().unwrap_or(links);
            own.into_iter().for_each(|(c, job, left)| take(c, &job, left, links));
        } else {
            let ask = Ask { hidden, subagents: true, id: Some(id.to_owned()), ..Ask::default() };
            let mut jobs = self.jobs(all, &[source.to_owned()], Archived::Include, &request.archives);
            // Of two databases with an equal copy the first one counts, and not the larger one.
            // For files, the order by size stays: an archived copy can be the first by its path.
            if jobs.first().is_some_and(|(i, _)| all[*i].adapter.drives_others()) {
                jobs.sort_by(|a, b| (a.0, &a.1.path).cmp(&(b.0, &b.1.path)));
            }
            // Some adapters look into the file for it.
            let in_time = jobs.iter().take_while(|_| !self.ctx.expired());
            for job in in_time.filter(|(i, u)| all[*i].adapter.may_hold(u, id)) {
                sources::read(&*all[job.0].adapter, &job.1, &ask, self.ctx, &mut |c| {
                    // Half a conversation does not name all of its folders.
                    if !restricted || !self.ctx.expired() {
                        take(c, job, Left::All, links);
                    }
                });
                if self.ctx.expired() {
                    break;
                }
            }
        }
        if self.ctx.was_stopped() && mark.is_none() && !is_unique(name) {
            // There can be another one in what was not read.
            found.clear();
        }
        if let (Some(m), true) = (mark, found.len() > 1) {
            // The mark of a conversation can also be the older mark of a subagent.
            let all: HashSet<Mark> = found.iter().map(|f| f.3).collect();
            if found.iter().any(|f| hex(f.3.among(&all)).starts_with(m)) {
                found.retain(|f| hex(f.3.among(&all)).starts_with(m));
            }
        }
        if found.len() > 1 {
            let message = message.map(|m| format!("@{m}")).unwrap_or_default();
            let all: HashSet<Mark> = found.iter().map(|f| f.3).collect();
            let names: Vec<String> = found.iter().take(5).map(|f| marked(name, f.3.among(&all)) + &message).collect();
            let why = format!("{} conversations have this name. Write one of: {}", found.len(), names.join(", "));
            return Err(Failure::new(Code::BadRequest, why));
        }
        let Some((mut c, (i, unit), left, _)) = found.pop() else {
            return Err(if self.ctx.was_stopped() && !restricted {
                Failure::new(Code::Broken, "the time limit passed before the conversation was found")
            } else {
                missing()
            });
        };
        let link = fresh_links.as_ref().unwrap_or(links).get(&c.key());
        c.archived |= unit.place == Place::Archive || link.is_some_and(|l| l.archived);
        hide_not_typed(&mut c, link);
        if let Some(early) = early.filter(|_| self.policy.needs_late_look()) {
            let key = c.key();
            let late = self.late(&HashSet::from([key.clone()]), early);
            if !late.allows(self.policy, (&key, &unit.path), &[], early) {
                let is_whole = late.is_whole || self.ctx.expired();
                return Err(if is_whole { missing() } else { unchecked() });
            }
            hide_not_typed(&mut c, late.links.get(&key));
        }
        c.messages.retain(|m| (hidden || !m.hidden) && !(m.sidechain && self.policy.no_subagents));
        let mut head = head(i, &all[i], &unit, &c, link, 200, left, self.policy.no_subagents);
        head.unpack = head.unpack.map(|file| self.policy.unpack(file));
        // Several messages can share one line of a file.
        let first = message.and_then(|key| c.messages.iter().position(|m| m.key == key));
        if message.is_some() && first.is_none() {
            return Err(Failure::new(Code::NotFound, "the conversation has no such message"));
        }
        let (from, to) = match first {
            Some(at) => {
                let same = c.messages[at..].iter().take_while(|m| Some(m.key.as_str()) == message).count();
                (
                    at.saturating_sub(request.before),
                    at.saturating_add(same).saturating_add(request.after).min(c.messages.len()),
                )
            }
            None => (0, c.messages.len().min(request.before.saturating_add(request.after).saturating_add(1))),
        };
        let warnings = self.warnings();
        Ok(ShowAnswer {
            reference: mark.map_or_else(|| c.key(), |mark| format!("{name}~{mark}")),
            source: c.source.clone(),
            title: head.title,
            folder: head.folder,
            archived: c.archived,
            subagent: c.subagent,
            link: head.link,
            resume: head.resume,
            unpack: head.unpack,
            earlier: from as u64,
            later: (c.messages.len() - to) as u64,
            messages: c.messages[from..to]
                .iter()
                .map(|m| Shown {
                    message: m.key.clone(),
                    time: m.time.map(time::iso),
                    role: m.role,
                    text: text::clean(&m.text),
                    target: Some(m.key.as_str()) == message,
                })
                .collect(),
            warnings,
        })
    }
}

/// One line of `threadgrep sources`.
#[derive(Debug, Default, serde::Serialize)]
pub struct Inventory {
    pub source: String,
    pub name: String,
    pub enabled: bool,
    pub roots: Vec<String>,
    pub files: u64,
    pub bytes: u64,
    pub conversations: u64,
    pub messages: u64,
}

impl Engine<'_> {
    /// Writes what the index learned after a search, when there is time for it. It is only for
    /// speed: a slow disk does not keep the answer, and an error is none for the search.
    pub fn keep_index(&self) {
        let Some(index) = self.ctx.index.clone().filter(|index| index.is_old()) else { return };
        let limit = Instant::now() + KEEPING;
        let limit = self.ctx.deadline.map_or(limit, |d| d.min(limit));
        let left = limit.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        let (settings, mut ctx) = (self.settings.clone(), self.ctx.quiet(None));
        ctx.deadline = Some(limit);
        let (done, wait) = std::sync::mpsc::channel();
        let work = move || {
            let _ = Engine { settings: &settings, policy: &Policy::default(), ctx: &ctx }.save_index(&index);
            let _ = done.send(());
        };
        if std::thread::Builder::new().spawn(work).is_ok() {
            let _ = wait.recv_timeout(left);
        }
    }

    /// Writes what the index learned, without the files that are gone.
    fn save_index(&self, index: &Index) -> std::io::Result<()> {
        if !index.is_old() {
            return Ok(());
        }
        let quiet = self.ctx.quiet(None);
        let engine = Engine { settings: self.settings, policy: &Policy::default(), ctx: &quiet };
        let all = sources::configured(self.settings, &quiet.env);
        let (jobs, older) = engine.states(&all, &[], Archived::Include, &[]);
        if quiet.expired() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        let is_on = |(i, _): &&Job| all[*i].enabled;
        let keys = |(i, unit): &Job| crate::index::keys(all[*i].adapter.id(), &unit.path);
        index.save(&jobs.iter().chain(&older).filter(is_on).flat_map(keys).collect(), quiet.deadline)
    }

    /// Reads every transcript once, so that the index knows all of them. The one for `is_own`
    /// searches also has the calls of tools, when these searches can need them.
    pub fn build_index(&self, index: &Index, is_own: bool) -> std::io::Result<()> {
        let all = sources::configured(self.settings, &self.ctx.env);
        let (jobs, older) = self.states(&all, &[], Archived::Include, &[]);
        let jobs: Vec<Job> = jobs.into_iter().chain(older).filter(|(i, _)| all[*i].adapter.is_one_file()).collect();
        let next = AtomicUsize::new(0);
        let loose = &self.settings.loose;
        let hidden = is_own && loose.below > 0 && loose.tools == Tools::Calls;
        let ask = Ask { subagents: true, hidden, calls_only: hidden, ..Ask::default() };
        std::thread::scope(|scope| {
            for _ in 0..self.threads() {
                scope.spawn(|| {
                    while let Some((i, unit)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if all[*i].enabled {
                            sources::read(&*all[*i].adapter, unit, &ask, self.ctx, &mut drop);
                        }
                    }
                });
            }
        });
        self.save_index(index)
    }

    /// Reads everything once and counts it.
    pub fn inventory(&self) -> Vec<Inventory> {
        let all = sources::configured(self.settings, &self.ctx.env);
        // Somebody looks here for what a rule could not check, so it names the same.
        let ruled = self.ctx.ruled();
        let (mut jobs, mut older) = Engine { ctx: &ruled, ..*self }.states(&all, &[], Archived::Include, &[]);
        self.all_links();
        for s in all.iter().filter(|s| s.enabled) {
            for unit in s.units(&ruled.quiet(None), &mut HashSet::new()) {
                for place in s.adapter.damaged(&unit, self.ctx) {
                    let why = format!("{place} cannot be read, so `threadgrep serve` can hide more than its rules say");
                    self.ctx.note(s.adapter.id(), why, Some(&unit.path), 1);
                }
            }
        }
        jobs.retain(|(i, _)| all[*i].enabled);
        older.retain(|(i, _)| all[*i].enabled);
        let counts: Vec<[AtomicUsize; 2]> = all.iter().map(|_| Default::default()).collect();
        let next = AtomicUsize::new(0);
        let ask = Ask { subagents: true, whole: true, ..Ask::default() };
        let quiet = self.ctx.quiet(None);
        std::thread::scope(|scope| {
            for _ in 0..self.threads() {
                scope.spawn(|| {
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        // Older states do not count, but damage in them hides the conversation.
                        let Some((i, unit)) = jobs.get(at).or_else(|| older.get(at - jobs.len())) else { break };
                        sources::read(&*all[*i].adapter, unit, &ask, self.ctx, &mut |c| {
                            if at >= jobs.len() {
                                return;
                            }
                            let messages = c.messages.iter().filter(|m| !m.hidden).count();
                            if messages > 0 {
                                counts[*i][0].fetch_add(1, Ordering::Relaxed);
                                counts[*i][1].fetch_add(messages, Ordering::Relaxed);
                            }
                        });
                    }
                });
            }
        });
        all.iter()
            .enumerate()
            .map(|(i, s)| {
                let own = || jobs.iter().filter(move |(j, _)| *j == i).map(|(_, u)| u);
                Inventory {
                    source: s.adapter.id().to_owned(),
                    name: s.adapter.label().to_owned(),
                    enabled: s.enabled,
                    roots: s
                        .roots(&quiet)
                        .iter()
                        .filter(|(r, _)| r.exists())
                        .map(|(r, _)| r.display().to_string())
                        .collect(),
                    files: own().count() as u64,
                    bytes: own().map(|u| u.size).sum(),
                    conversations: counts[i][0].load(Ordering::Relaxed) as u64,
                    messages: counts[i][1].load(Ordering::Relaxed) as u64,
                }
            })
            .collect()
    }
}

/// What the searches without an exclusion list found, before the last look at it.
struct Ranked {
    answer: SearchAnswer,
    /// The next ones after the last list of the answer, when one can still lose its place.
    rest: Vec<Found>,
    marks: Marks,
    weak_marks: Marks,
}

/// The conversations that the first search has read, for the second one.
struct Kept {
    /// What the other tools said before any text was read. It judges every text of the request,
    /// also one that was kept: a newer look can miss a mark that was there with the text.
    links: Links,
    all: Mutex<HashMap<(usize, std::path::PathBuf), Vec<Conversation>>>,
    size: AtomicUsize,
    /// What a copy hides in any search of this request.
    barred: Mutex<HashSet<String>>,
    /// The databases whose reader gives the same texts to both searches.
    databases: Mutex<HashMap<(usize, std::path::PathBuf), Database>>,
    size_of_databases: AtomicUsize,
}

/// All conversations of a database, with the marks they had when they were read.
#[derive(Default)]
struct Database {
    subagents: bool,
    all: Vec<(Mark, Conversation)>,
    size: usize,
    is_too_large: bool,
}

impl Kept {
    fn new(links: Links) -> Self {
        Self {
            links,
            all: Mutex::default(),
            size: AtomicUsize::new(0),
            barred: Mutex::default(),
            databases: Mutex::default(),
            size_of_databases: AtomicUsize::new(0),
        }
    }

    fn databases(&self) -> std::sync::MutexGuard<'_, HashMap<(usize, std::path::PathBuf), Database>> {
        self.databases.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps one more conversation of a database. Without the space for all of them, none stays.
    fn hold(&self, database: &mut Database, mark: Mark, c: Conversation, most_mb: u64) {
        if database.is_too_large {
            return;
        }
        if fits(&self.size_of_databases, &c, most_mb) {
            database.size += size_of_text(&c);
            database.all.push((mark, c));
        } else {
            self.size_of_databases.fetch_sub(database.size, Ordering::Relaxed);
            *database = Database { is_too_large: true, subagents: database.subagents, ..Database::default() };
        }
    }

    fn all(&self) -> std::sync::MutexGuard<'_, HashMap<(usize, std::path::PathBuf), Vec<Conversation>>> {
        self.all.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, source: usize, unit: &Unit, c: &Conversation, most_mb: u64) {
        if !fits(&self.size, c, most_mb) {
            return;
        }
        self.all().entry((source, unit.path.clone())).or_default().push(c.clone());
    }

    fn take(&self, source: usize, unit: &Unit) -> Option<Vec<Conversation>> {
        self.all().remove(&(source, unit.path.clone()))
    }
}

fn size_of_text(c: &Conversation) -> usize {
    c.messages.iter().map(|m| m.text.len() + size_of::<Message>()).sum()
}

/// Whether there is space for one more conversation. It then counts.
fn fits(sum: &AtomicUsize, c: &Conversation, most_mb: u64) -> bool {
    let size = size_of_text(c);
    let fits = sum.fetch_add(size, Ordering::Relaxed) + size <= (most_mb as usize) << 20;
    if !fits {
        sum.fetch_sub(size, Ordering::Relaxed);
    }
    fits
}

/// How much text of a search with rules waits until the first search is known to leave room.
/// What does not fit is looked at at once, with the same result.
#[derive(Default)]
struct Later {
    size: AtomicUsize,
    most_mb: u64,
}

impl Later {
    fn new(most_mb: u64) -> Self {
        Self { size: AtomicUsize::new(0), most_mb }
    }

    fn takes(&self, c: &Conversation) -> bool {
        fits(&self.size, c, self.most_mb)
    }
}

/// A conversation with its file, what a rule leaves of it, and its mark.
type Waiting = (Job, Conversation, Left, Mark);

/// What each matcher found, and what waits for the second one.
struct Both {
    parts: Vec<Part>,
    later: Vec<Waiting>,
}

impl Both {
    fn new(matchers: &[&Matcher]) -> Self {
        Self { parts: matchers.iter().map(|m| Part::new(m, Arc::default())).collect(), later: vec![] }
    }

    /// What several threads found.
    fn join(all: Vec<Self>) -> Self {
        let mut all = all.into_iter();
        let mut out = all.next().unwrap_or(Self { parts: vec![], later: vec![] });
        for more in all {
            out.parts.iter_mut().zip(more.parts).for_each(|(own, part)| own.talks.extend(part.talks));
            out.later.extend(more.later);
        }
        out
    }
}

/// What the checks of a search with rules said, for the second one: for each family that
/// passed, the number of the first matcher that looked, and what there is for it and the next.
#[derive(Default)]
struct Known {
    later: Later,
    checked: HashMap<usize, Option<(usize, Both)>>,
    rounds: Vec<Round>,
    /// The families that had a second try, because one of their databases could not be read.
    unread: Vec<usize>,
    /// Whether every database could be read before that.
    can_read: bool,
}

/// What gave the results of one round their scores. The last check uses the same for a text that
/// it has read again.
struct Round {
    /// The number of its matcher.
    at: usize,
    /// What each wording counts.
    full: Vec<f64>,
    numbers: Numbers,
    sample: Option<u64>,
}

impl Round {
    fn score(&self, talks: Vec<Talk>, matcher: &Matcher, request: &SearchRequest) -> Vec<Found> {
        score(talks, matcher, request, USUAL_SIZE, &self.numbers, self.sample, &self.full)
    }
}

/// What each result of the answer became, whichever round found it, or nothing when it may not be
/// shown any more. The text of some can have changed, and their scores with it.
fn look_at_all(answer: &mut SearchAnswer, mut look: impl FnMut(Found) -> Option<Found>) {
    let mut seen: HashSet<(String, Mark)> = HashSet::new();
    for list in [&mut answer.conversations, &mut answer.weak] {
        let all = std::mem::take(list).into_iter().filter_map(&mut look);
        list.extend(all.filter(|f| seen.insert(name_of(f))));
        list.sort_by(best_found);
    }
}

/// Adds what later searches found and the ones before did not, unless it is much worse than the
/// best of these. Those that found no place come back.
fn add_weak(first: &mut SearchAnswer, mut second: Vec<Found>, room: usize, min_score: f64) -> Vec<Found> {
    let bare = |f: &Found| unmarked(&f.reference).map_or(f.reference.clone(), |(name, _)| name.to_owned());
    let is_one = |old: &Found, new: &Found| {
        let is_same = bare(old) == bare(new) && (same_mark(old, new) || is_unique(&bare(old)));
        is_same || old.also.contains(&new.reference) || new.also.contains(&old.reference)
    };
    second.sort_by(best_found);
    let mut new: Vec<Found> = Vec::new();
    for f in second {
        if !first.conversations.iter().chain(&first.weak).chain(&new).any(|old| is_one(old, &f)) {
            new.push(f);
        }
    }
    // An exact name stands far above the others, but it need not be what somebody looked for.
    let best = new.iter().map(|f| f.score).fold(0.0, f64::max).min(1.0);
    new.retain(|f| f.score >= min_score.max(loose::MIN_RATIO * best));
    let rest = new.split_off(new.len().min(room));
    first.weak.extend(new);
    first.weak.sort_by(best_found);
    rest
}

/// What the second search looks at without being asked for it.
#[derive(Clone, Copy, Default)]
struct Extra {
    /// Of the hidden texts, only those of tools.
    tools_only: bool,
    /// And of those, only how they were called.
    calls_only: bool,
    /// A hit in a subagent leads to the conversation that started it.
    to_parent: bool,
    /// How many results a wording would have at most if it was the only one.
    alone: usize,
}

fn has_term(matcher: &Matcher, low: &Low, ctx: &Ctx) -> bool {
    if let Some(l) = &matcher.loose {
        return l.look(low, &|| ctx.expired()).iter().any(|k| *k != Kind::None);
    }
    let (terms, _) = matcher.look(&low.text);
    terms.exact != Mask::default() || terms.near != Mask::default()
}

/// What belongs to something that the request leaves out can come from another file.
#[derive(Clone, Default)]
struct LeftOut {
    names: HashSet<String>,
    /// A child names only its parent's id, even when the search left out a specific mark.
    parents: HashSet<String>,
    /// The names of the others, and who started them.
    started: Vec<(Vec<String>, String)>,
}

impl LeftOut {
    fn has_parent(&self, parent: &str) -> bool {
        self.names.contains(parent) || self.parents.contains(parent)
    }

    fn has<'a>(&self, names: impl IntoIterator<Item = &'a String>, parent: Option<&String>) -> bool {
        names.into_iter().any(|name| self.names.contains(name)) || parent.is_some_and(|p| self.has_parent(p))
    }

    fn extend(&mut self, other: &Self) {
        self.names.extend(other.names.iter().cloned());
        self.parents.extend(other.parents.iter().cloned());
        self.started.extend(other.started.iter().cloned());
    }

    /// Adds what the subagents of something that is left out started, after everything was read.
    fn settle(&mut self) {
        let mut before = usize::MAX;
        while (!self.names.is_empty() || !self.parents.is_empty()) && self.started.len() < before {
            before = self.started.len();
            let (more, rest) = std::mem::take(&mut self.started)
                .into_iter()
                .partition(|(names, parent)| self.has(names, Some(parent)));
            self.started = rest;
            let more: Vec<(Vec<String>, String)> = more;
            self.names.extend(more.into_iter().flat_map(|(names, _)| names));
        }
    }
}

struct Filter<'a> {
    request: &'a SearchRequest,
    policy: &'a Policy,
    archived: Archived,
    hidden: bool,
    links: &'a HashMap<String, Link>,
    /// What the damaged records of other tools can be about.
    lost: Option<&'a Lost>,
    sources: &'a [Configured],
    exclude: Vec<String>,
    really_excluded: Vec<PathBuf>,
    /// Whether a recorded folder is really in one of them. Many conversations have the same one.
    really_out: Mutex<HashMap<String, bool>>,
    skip: HashSet<&'a str>,
    left_out: Mutex<LeftOut>,
    /// With an exclusion list, everything is matched twice. The first time only
    /// ranks: its text is not checked yet, so none of it is kept.
    is_first: bool,
    extra: Extra,
    ctx: &'a Ctx,
}

impl Filter<'_> {
    /// Whether the request and this side let the caller see this message at all.
    fn is_shown(&self, m: &Message) -> bool {
        (!m.hidden
            || self.hidden && (!self.extra.tools_only || m.role == Role::Tool) && !(self.extra.calls_only && m.output))
            && (self.request.subagents || !m.sidechain)
            && self.request.role.admits(m.role)
            && !m.text.trim().is_empty()
    }

    /// Whether a turn that another agent wrote can be shown. The looser search can look at hidden
    /// texts of tools for somebody who did not ask for hidden text, and that is less.
    fn shows_not_typed(&self) -> bool {
        self.hidden && !self.extra.tools_only
    }

    /// The last names of the folder that the answer shows, and of no other one.
    fn folder_text(&self, c: &Conversation, left: Left, matcher: &Matcher) -> Option<Low> {
        if c.no_folder || matches!(left, Left::Some { folder: false, .. }) {
            return None;
        }
        let folder = c.folders.first()?;
        let own = Path::new(folder).strip_prefix(&self.ctx.env.home).unwrap_or(Path::new(folder)).to_string_lossy();
        let names: Vec<&str> = own.split('/').filter(|n| !n.is_empty()).collect();
        Some(matcher.low(&names[names.len().saturating_sub(3)..].join(" ")))
    }

    /// Quick conservative check whether a conversation can produce any search hit.
    /// Used in `survey` (when totals are withheld) to skip running exclusion rules
    /// on conversations that cannot match the query; `Gate::check` still checks
    /// every member of any candidate family in full.
    fn may_match(&self, c: &Conversation, matcher: &Matcher) -> bool {
        if matcher.browse {
            return true;
        }
        let link = self.links.get(&c.key());
        let dated = self.request.since.is_some() || self.request.until.is_some();
        let title = title_of(c, link, Left::All).map(|t| matcher.low(t)).filter(|t| !t.text.is_empty());
        let folder = matcher.loose.as_ref().and_then(|_| self.folder_text(c, Left::All, matcher));
        let title_hit = title.iter().chain(&folder).any(|t| has_term(matcher, t, self.ctx));
        for m in &c.messages {
            if !self.is_shown(m) {
                continue;
            }
            if dated {
                let Some(t) = m.time else { continue };
                if self.request.since.is_some_and(|s| t < s) || self.request.until.is_some_and(|u| t >= u) {
                    continue;
                }
            }
            if title_hit {
                return true;
            }
            if has_term(matcher, &matcher.low(&m.text), self.ctx) {
                return true;
            }
        }
        false
    }

    /// Looks at a conversation for the first matcher, and for the second one at once or later.
    fn take_both(
        &self,
        job: &Job,
        mut c: Conversation,
        left: Left,
        matchers: &[&Matcher],
        later: &Later,
        both: &mut Both,
    ) {
        let mark = mark_of(&c, self.policy);
        self.take(job.0, &job.1, &mut c, mark, left, matchers[0], &mut both.parts[0]);
        if let Some(looser) = matchers.get(1) {
            if later.takes(&c) {
                both.later.push((job.clone(), c, left, mark));
            } else {
                self.take(job.0, &job.1, &mut c, mark, left, looser, &mut both.parts[1]);
            }
        }
    }

    /// What the matcher with this number found, also in what waited for it. It stays there.
    fn ready<'b>(&self, both: &'b mut Both, at: usize, matcher: &Matcher) -> Option<&'b mut Vec<Talk>> {
        if at > 0 {
            for ((source, unit), mut c, left, mark) in std::mem::take(&mut both.later) {
                self.take(source, &unit, &mut c, mark, left, matcher, &mut both.parts[at]);
            }
        }
        let talks = &mut both.parts.get_mut(at)?.talks;
        self.drop_left_out(talks);
        Some(talks)
    }

    /// Checks one conversation, then counts and matches its messages. What the
    /// policy refuses is dropped before anything about it is counted, because
    /// the counts influence the scores.
    #[allow(clippy::too_many_arguments)]
    fn take(
        &self,
        source: usize,
        unit: &Unit,
        c: &mut Conversation,
        mark: Mark,
        left: Left,
        matcher: &Matcher,
        part: &mut Part,
    ) {
        if !self.admits(source, unit, c, mark, part) {
            return;
        }
        // The guarded search already knows the families before it scores anything.
        if !self.policy.is_guarded() && !(self.skip.is_empty() && self.exclude.is_empty()) {
            let key = c.key();
            let link = self.link_of(&key);
            let parent = self.parent_of(&key, c.parent.as_ref()).cloned();
            let mut names = vec![key];
            names.extend(c.aliases.iter().cloned());
            names.extend(link.map(|l| l.outer.clone()));
            let mut own = Part::new(matcher, part.kept.clone());
            self.look(source, unit, c, mark, left, matcher, &mut own);
            part.deferred.push((names, parent, own));
        } else {
            self.look(source, unit, c, mark, left, matcher, part);
        }
    }

    /// Whether the policy and the request let this conversation through. `mark` is the one it
    /// had before anything in it was hidden here.
    fn admits(&self, source: usize, unit: &Unit, c: &mut Conversation, mark: Mark, part: &mut Part) -> bool {
        // Half a conversation does not name all of its folders.
        if self.policy.is_restricted() && self.ctx.expired() {
            return false;
        }
        if !self.wants(source) {
            self.leaves_out(c, mark);
            return false;
        }
        let link = self.links.get(&c.key());
        c.archived |= unit.place == Place::Archive || link.is_some_and(|l| l.archived);
        // The gate asked this already. A rule can have removed the folder since.
        let checked = if self.policy.is_guarded() { Ok(()) } else { self.policy.check(c) };
        match checked {
            Ok(()) => {}
            Err(Refusal::Archived) => return false,
            Err(Refusal::Outside) => {
                part.outside += 1;
                return false;
            }
            Err(Refusal::UnknownFolder) => {
                part.unknown += 1;
                return false;
            }
            Err(Refusal::Unsure) => {
                self.ctx.note("search", UNCHECKED, None, 1);
                return false;
            }
        }
        let is_known = self.lost.is_none_or(|lost| self.policy.knows(&c.key(), lost));
        if !is_known || !self.policy.admits(c, link) {
            return false;
        }
        if !is_unique(&c.key()) {
            // The survey of a search with rules leaves out a subagent with no word of the request.
            let is_by_word =
                self.is_first && !self.policy.totals && c.id.starts_with("agent-") && !c.messages.is_empty();
            part.marks.add(c.key(), mark, if is_by_word { 0 } else { u32::MAX });
        }
        let subagent = c.subagent || link.is_some_and(|l| l.subagent);
        let is_left_out = self.leaves_out(c, mark);
        let is_out = (subagent && !self.request.subagents)
            || self.archived == (if c.archived { Archived::Exclude } else { Archived::Only })
            || is_left_out
            || !self.folder(c);
        if !is_out {
            hide_not_typed(c, link);
        }
        !is_out
    }

    /// The allowed link of a conversation, when another tool drives it.
    fn link_of(&self, key: &str) -> Option<&Link> {
        self.links.get(key).filter(|l| !l.outer.is_empty())
    }

    /// Who started this conversation, from its own record or from the tool that drives it.
    fn parent_of<'a>(&'a self, key: &str, own: Option<&'a String>) -> Option<&'a String> {
        own.or_else(|| self.link_of(key).map(|l| &l.parent).filter(|p| !p.is_empty()))
    }

    /// Whether the request leaves it out by name or by folder. Its names are remembered then.
    fn leaves_out(&self, c: &Conversation, mark: Mark) -> bool {
        if self.skip.is_empty() && self.exclude.is_empty() {
            return false;
        }
        let key = c.key();
        let link = self.link_of(&key);
        let outer = link.map(|l| &l.outer);
        let parent = self.parent_of(&key, c.parent.as_ref());
        let skipped = |name: &str| self.skip.contains(name);
        let mut left_out = self.left_out.lock().unwrap_or_else(|e| e.into_inner());
        let is_skipped = skipped(&key)
            || skipped(&c.id)
            || c.aliases.iter().chain(parent).chain(outer).any(|name| skipped(name))
            || left_out.has(c.aliases.iter().chain(outer).chain([&key]), parent);
        let by_mark = !is_skipped && mark.all().any(|mark| skipped(&marked(&key, mark)));
        let link_folder = link.and_then(|l| l.folder.as_ref());
        let is_out = is_skipped
            || by_mark
            || c.folders
                .iter()
                .chain(link_folder)
                .any(|f| self.exclude.iter().any(|w| is_under(&self.ctx.env, f, w)) || self.is_really_out(f));
        let mut names: Vec<String> = c.aliases.iter().chain(outer).cloned().collect();
        // Two conversations can have one name when it is not unique.
        if is_unique(&key) || !c.id.starts_with("agent-") && (is_skipped || !is_out) {
            names.push(key);
        } else if is_out && !c.id.starts_with("agent-") {
            left_out.parents.insert(key);
        }
        if is_out {
            left_out.names.extend(names);
        } else if let Some(parent) = parent {
            left_out.started.push((names, parent.clone()));
        }
        is_out
    }

    fn head(&self, source: usize, unit: &Unit, c: &Conversation, mark: Mark, left: Left) -> Head {
        let link = self.links.get(&c.key());
        let mut head = head(
            source,
            &self.sources[source],
            unit,
            c,
            link,
            self.request.title_chars,
            left,
            self.policy.no_subagents,
        );
        head.unpack = head.unpack.map(|file| self.policy.unpack(file));
        head.mark = mark;
        head.subagent = c.subagent || link.is_some_and(|l| l.subagent);
        if self.policy.needs_late_look() && !self.shows_not_typed() {
            // It can be the title.
            head.typed = typed(c).take(1).map(|m| sources::mark(&m.text)).collect();
        }
        head
    }

    #[allow(clippy::too_many_arguments)]
    fn look(
        &self,
        source: usize,
        unit: &Unit,
        c: &Conversation,
        mark: Mark,
        left: Left,
        matcher: &Matcher,
        part: &mut Part,
    ) {
        let link = self.links.get(&c.key());
        let subagent = c.subagent || link.is_some_and(|l| l.subagent);
        let is_late = || self.ctx.expired();
        let dated = self.request.since.is_some() || self.request.until.is_some();
        let mut undated = 0;
        let folder = matcher.loose.as_ref().and_then(|l| Some(l.look(&self.folder_text(c, left, matcher)?, &is_late)));
        let in_folder = folder.unwrap_or_default();
        let folder_hit = in_folder.iter().any(|k| *k != Kind::None);
        let title = title_of(c, link, left).map(|t| matcher.low(t)).filter(|t| !t.text.is_empty());
        let no_title = Low::default();
        let title_hit = title.as_ref().is_some_and(|t| has_term(matcher, t, self.ctx));
        let mut matches: Vec<Match> = Vec::new();
        // Messages with the same terms differ only by length in the end, so the
        // text of a few of them is enough.
        let mut best: HashMap<_, Vec<(usize, usize)>> = HashMap::new();
        let (mut count, mut latest) = (0, i64::MIN);
        let mut browse_best: Option<&Message> = None;
        for (i, m) in c.messages.iter().filter(|m| self.is_shown(m)).enumerate() {
            if (i % 256 == 255 || matcher.loose.is_some()) && self.ctx.expired() {
                break;
            }
            if dated {
                let Some(t) = m.time else {
                    undated += 1;
                    continue;
                };
                if self.request.since.is_some_and(|s| t < s) || self.request.until.is_some_and(|u| t >= u) {
                    continue;
                }
            }
            count += 1;
            latest = latest.max(m.time.unwrap_or(i64::MIN));
            if matcher.browse {
                if browse_best.is_none_or(|b| m.time.unwrap_or(i64::MIN) >= b.time.unwrap_or(i64::MIN)) {
                    browse_best = Some(m);
                }
                continue;
            }
            let own = matcher.low(&m.text);
            let low = title.as_ref().unwrap_or(&no_title).and(&own);
            let (terms, kinds, phrases) = if let Some(l) = &matcher.loose {
                let kinds = l.look(&low, &is_late);
                l.count(&kinds, &mut part.numbers.kinds);
                // The folder alone can be what somebody remembers. Then the first message stands for it.
                if kinds.iter().all(|k| *k == Kind::None) && !(folder_hit && matches.is_empty()) {
                    continue;
                }
                (Terms::default(), kinds, matcher.whole_phrases(&low.text))
            } else {
                let (terms, phrases) = matcher.look(&low.text);
                part.numbers.count(&terms);
                if terms.exact == Mask::default() && terms.near == Mask::default() {
                    continue;
                }
                (terms, Box::default(), phrases)
            };
            let Terms { exact, near, .. } = terms;
            // A look at the text alone is only needed when the title could be all there is. The
            // answer does not show the title of a subagent, so there the message is shown.
            let is_folder_only = matcher.loose.is_some() && kinds.iter().all(|k| *k == Kind::None);
            let (there, own_there) = match &matcher.loose {
                None => (u32::MAX, u32::MAX),
                Some(_) if is_folder_only => (0, 0),
                Some(l) if !title_hit || subagent && self.extra.to_parent => {
                    (l.wordings_in(&kinds), l.wordings_in(&kinds))
                }
                Some(l) => (l.wordings_in(&kinds), l.wordings_in(&l.look(&own, &is_late))),
            };
            let is_own = own_there != 0;
            let chars = low.text.chars().count();
            let weight = if self.request.scoring.length_penalty > 0.0 { chars } else { 0 };
            // The looser search counts the call of a tool for less than what somebody said.
            let speaker = (m.role == Role::User, matcher.loose.is_some() && m.role == Role::Tool);
            let kept = best.entry((terms, kinds.clone(), own_there, phrases, speaker)).or_default();
            let place = kept.partition_point(|(w, _)| *w <= weight);
            let wanted =
                is_own && !self.is_first && place < self.request.hits && part.kept.load(Ordering::Relaxed) <= MAX_KEPT;
            if wanted {
                kept.insert(place, (weight, matches.len()));
                if kept.len() > self.request.hits
                    && let Some((_, worst)) = kept.pop()
                {
                    let freed = std::mem::take(&mut matches[worst].snippets);
                    part.kept.fetch_sub(freed.iter().map(|s| s.1.len()).sum(), Ordering::Relaxed);
                }
            }
            let snippets: Vec<(u8, String)> = matcher
                .wordings
                .iter()
                .enumerate()
                .filter(|(i, w)| match &matcher.loose {
                    _ if !wanted => false,
                    Some(l) => {
                        let w = &l.wordings[*i];
                        w.terms.iter().chain(&w.names).any(|t| kinds[*t] != Kind::None)
                    }
                    None => w.terms.iter().any(|t| has(&exact, *t) || has(&near, *t)),
                })
                .map(|(i, w)| {
                    if let Some(l) = &matcher.loose {
                        let places = l.places(&m.text, &own, i, &is_late);
                        return (
                            i as u8,
                            text::snippet(&m.text, &places.seek(), None, matcher.fold, matcher.snippet_chars),
                        );
                    }
                    let finders: Vec<Seek> = w.terms.iter().map(|t| Seek::Term(&matcher.finders[*t])).collect();
                    (i as u8, text::snippet(&m.text, &finders, Some(&w.slips), matcher.fold, matcher.snippet_chars))
                })
                .collect();
            part.kept.fetch_add(snippets.iter().map(|s| s.1.len()).sum(), Ordering::Relaxed);
            matches.push(Match {
                key: m.key.clone(),
                time: m.time,
                role: m.role,
                chars,
                terms,
                kinds,
                sidechain: m.sidechain,
                there,
                own: own_there,
                phrases,
                snippets,
            });
        }
        if matcher.browse
            && let Some(m) = browse_best
        {
            let snippet = if self.is_first || part.kept.load(Ordering::Relaxed) > MAX_KEPT {
                String::new()
            } else {
                let s = text::shorten(&text::clean_line(&m.text), matcher.snippet_chars);
                part.kept.fetch_add(s.len(), Ordering::Relaxed);
                s
            };
            matches.push(Match {
                key: m.key.clone(),
                time: m.time,
                role: m.role,
                chars: 0,
                terms: Terms::default(),
                kinds: Box::default(),
                sidechain: m.sidechain,
                there: u32::MAX,
                own: u32::MAX,
                phrases: 0,
                snippets: vec![(0, snippet)],
            });
        }
        part.undated += undated;
        if count == 0 {
            return;
        }
        let sum = part.counts.entry(source).or_default();
        *sum = (sum.0 + 1, sum.1 + count);
        if !matches.is_empty() {
            if folder_hit && let Some(l) = &matcher.loose {
                l.count(&in_folder, &mut part.numbers.kinds);
            }
            if self.is_first && c.id.starts_with("agent-") {
                part.marks.add(c.key(), mark, matches.iter().fold(0, |all, m| all | matcher.wordings_in(m)));
            }
            let mut head = Head { latest, ..self.head(source, unit, c, mark, left) };
            if self.policy.needs_late_look() {
                let keys: HashSet<&str> = matches.iter().map(|m| m.key.as_str()).collect();
                // Who gets hidden text of any role gets it also when nobody typed it.
                if !(self.shows_not_typed() && self.request.role.admits(Role::System)) {
                    let shown = typed(c).filter(|m| keys.contains(m.key.as_str()));
                    head.typed.extend(shown.map(|m| sources::mark(&m.text)));
                }
            }
            part.talks.push(Talk { head, matches: Arc::new(matches), undated, messages: count, in_folder });
        }
    }

    /// The caller asked for this source and may have it.
    fn wants(&self, source: usize) -> bool {
        let id = self.sources[source].adapter.id();
        self.policy.source(id) && (self.request.sources.is_empty() || self.request.sources.iter().any(|s| s == id))
    }

    fn folder(&self, c: &Conversation) -> bool {
        self.request.folders.is_empty() || self.request.folders.iter().any(|f| self.ran_in(c, f))
    }

    fn ran_in(&self, c: &Conversation, wanted: &str) -> bool {
        c.folders.iter().any(|f| is_under(&self.ctx.env, f, wanted))
    }

    /// Whether a recorded folder is in an excluded folder written in another way, as through a link.
    fn is_really_out(&self, folder: &str) -> bool {
        if self.really_excluded.is_empty() {
            return false;
        }
        let mut known = self.really_out.lock().unwrap_or_else(|e| e.into_inner());
        match known.get(folder) {
            Some(is_out) => *is_out,
            None => *known.entry(folder.to_owned()).or_insert(is_really_under(folder, &self.really_excluded)),
        }
    }

    /// Removes what belongs to something that the request leaves out: another record of it, and
    /// what its subagents started.
    fn drop_left_out(&self, talks: &mut Vec<Talk>) {
        let mut left_out = self.left_out.lock().unwrap_or_else(|e| e.into_inner());
        left_out.settle();
        talks.retain(|t| !left_out.has(&t.head.keys, self.parent_of(&t.head.keys[0], t.head.parent.as_ref())));
    }
}

fn is_under(env: &crate::context::Env, folder: &str, wanted: &str) -> bool {
    let full = env.expand(wanted);
    if full.is_absolute() {
        return Path::new(folder).starts_with(&full);
    }
    // A bare name matches a folder with that name on the way.
    let parts: Vec<&str> = folder.split('/').filter(|p| !p.is_empty()).collect();
    let want: Vec<&str> = wanted.split('/').filter(|p| !p.is_empty()).collect();
    !want.is_empty() && parts.windows(want.len()).any(|w| w == want)
}

/// Whether a recorded folder is in one of these, which are real places, after following links.
fn is_really_under(folder: &str, real: &[PathBuf]) -> bool {
    !real.is_empty() && crate::policy::resolve(Path::new(folder)).is_some_and(|f| real.iter().any(|r| f.starts_with(r)))
}

/// Another agent wrote these in the user's name.
/// The messages that a person seems to have typed.
fn typed(c: &Conversation) -> impl Iterator<Item = &Message> {
    c.messages.iter().filter(|m| !m.hidden && m.role == Role::User)
}

fn hide_not_typed(c: &mut Conversation, link: Option<&Link>) {
    let Some(link) = link.filter(|l| !l.not_typed.is_empty()) else { return };
    for m in c.messages.iter_mut().filter(|m| m.role == Role::User) {
        if link.not_typed.contains(&sources::mark(&m.text)) {
            m.role = Role::System;
            m.hidden = true;
        }
    }
}

/// The title that is searched and shown: the conversation's own, or that of the
/// conversation in another tool that drives it.
fn title_of<'a>(c: &'a Conversation, link: Option<&'a Link>, left: Left) -> Option<&'a str> {
    if matches!(left, Left::Some { title: false, .. }) {
        return None;
    }
    let real = |t: &&str| !t.trim().is_empty();
    c.title.as_deref().filter(real).or_else(|| link.and_then(|l| l.title.as_deref()).filter(real))
}

#[allow(clippy::too_many_arguments)]
fn head(
    index: usize,
    s: &Configured,
    unit: &Unit,
    c: &Conversation,
    link: Option<&Link>,
    title_chars: usize,
    left: Left,
    no_subagents: bool,
) -> Head {
    let may_folder = !matches!(left, Left::Some { folder: false, .. });
    let given = title_of(c, link, left).map(str::to_owned);
    let first = || {
        // What a subagent in the same file was asked comes last.
        let shown = || c.messages.iter().filter(|m| !m.hidden);
        let own = || shown().filter(|m| !m.sidechain);
        let any = || shown().next().filter(|_| !no_subagents);
        own().find(|m| m.role == Role::User).or_else(|| own().next()).or_else(any).map(|m| m.text.clone())
    };
    let title = given.or_else(first).map_or_else(|| "(no title)".into(), |t| text::shorten(&t, title_chars));
    let own = c.folders.first().filter(|_| !c.no_folder);
    let folder = own.map(|f| text::clean_line(f));
    let mut vars: BTreeMap<&str, String> = c.vars.iter().map(|(k, v)| (*k, v.clone())).collect();
    vars.insert("id", c.id.clone());
    vars.insert("source", c.source.clone());
    vars.insert("title", title.clone());
    vars.insert("root", unit.root.display().to_string());
    if let Some(f) = own {
        vars.insert("folder", f.clone());
    }
    // An archived file is not where its tool looks for it.
    // A command with a folder in it can tell what the folder rule hides.
    let live = unit.place != Place::Archive && may_folder;
    let mut resume =
        s.resume.as_ref().filter(|_| live && !c.no_resume).and_then(|t| sources::template::resume(t, &vars));
    if let (Some(r), Some(name), Place::Extra) = (&mut resume, s.adapter.root_variable(), unit.place) {
        r.env.entry(name.to_owned()).or_insert_with(|| unit.root.display().to_string());
    }
    let must_unpack = resume.is_some() && sources::is_compressed(&unit.path) && !s.adapter.opens_compressed(&unit.path);
    let mut keys = vec![c.key()];
    keys.extend(c.aliases.iter().cloned());
    keys.extend(link.map(|l| l.outer.clone()).filter(|o| !o.is_empty()));
    Head {
        source: index,
        source_id: c.source.clone(),
        id: c.id.clone(),
        title,
        folder,
        archived: c.archived,
        subagent: c.subagent,
        link: s.link.as_ref().filter(|_| live).and_then(|t| sources::template::link(t, &vars)),
        unpack: must_unpack.then(|| unit.path.display().to_string()),
        resume,
        keys,
        mark: Mark::default(),
        latest: i64::MIN,
        file: unit.path.clone(),
        parent: c.parent.clone(),
        spoken_by: None,
        typed: vec![],
    }
}

/// Shows hits in subagents as those of the conversation that started them, when that one
/// passes every filter by itself. Otherwise a subagent stays what it is. Only for the best
/// ones `read` looks up who started them, because each one can be another file.
fn to_parents(
    talks: &mut [Talk],
    judge: &Judge,
    limit: usize,
    marks: &Marks,
    known: &mut HashMap<String, Option<Head>>,
    read: impl Fn(&str) -> Option<Head>,
) {
    let mut scores: Vec<Option<f64>> = talks.iter().map(|t| Some(judge.score(t)?.score)).collect();
    let mut asked = vec![false; talks.len()];
    loop {
        let mut order: Vec<usize> = (0..talks.len()).filter(|i| scores[*i].is_some()).collect();
        let place = |i: usize| (scores[i].unwrap_or(0.0), &talks[i].head);
        order.sort_by(|a, b| best_talk_first(place(*a), place(*b)));
        let mut names = HashSet::new();
        // Records of two tools can become one, so a few more than asked for.
        let is_near = |i: &usize| {
            names.insert((talks[*i].head.source, talks[*i].head.id.clone()));
            names.len() <= 2 * limit
        };
        let near: Vec<usize> = order.into_iter().take_while(is_near).collect();
        let new: Vec<usize> = near.into_iter().filter(|i| talks[*i].head.subagent && !asked[*i]).collect();
        if new.is_empty() {
            return;
        }
        for i in new {
            asked[i] = true;
            let mut parent = talks[i].head.parent.clone();
            // A subagent can start another one.
            for _ in 0..8 {
                let Some(name) = parent else { break };
                let Some(up) = known.entry(name.clone()).or_insert_with(|| read(&name)).clone() else { break };
                if !up.subagent {
                    lead_to(&mut talks[i], up, marks);
                    scores[i] = judge.score(&talks[i]).map(|s| s.score);
                    break;
                }
                parent = up.parent;
            }
        }
    }
}

/// Checks the families that are not known yet, for the matcher with the number `at` and the ones
/// after it. When the time is over, nothing is added.
fn check_families(
    families: &[usize],
    gate: &Gate,
    second: &Filter,
    (matchers, at): (&[&Matcher], usize),
    known: &mut Known,
) {
    // One that only a later matcher has looked at is checked again for this one.
    let is_known = |f: &usize| known.checked.get(f).is_some_and(|k| k.as_ref().is_none_or(|(from, _)| *from <= at));
    let new: Vec<usize> = families.iter().copied().filter(|f| !is_known(f)).collect();
    // Nobody comes after the last matcher who could need the same family.
    let own = &matchers[at..];
    let checked = gate.check(
        &new,
        || Both::new(own),
        |job, c, left, both| second.take_both(job, c, left, own, &known.later, both),
    );
    if gate.was_stopped() || gate.was_fd_exhausted() {
        return;
    }
    for (family, parts) in new.into_iter().zip(checked) {
        known.checked.insert(family, parts.map(|parts| (at, Both::join(parts))));
    }
}

fn lead_to(talk: &mut Talk, up: Head, marks: &Marks) {
    let own = format!("{}:{}", talk.head.source_id, talk.head.id);
    // Two sessions can have a subagent with the same id.
    let own = match marks.several(&own, u32::MAX) {
        Some(all) => marked(&own, talk.head.mark.among(&all)),
        None => own,
    };
    // The answer shows the folder of the parent, so only that one can be a reason.
    if talk.head.folder != up.folder {
        talk.in_folder = Box::default();
    }
    let spoken_by = Speaker {
        reference: own,
        names: std::mem::take(&mut talk.head.keys),
        file: std::mem::take(&mut talk.head.file),
        typed: std::mem::take(&mut talk.head.typed),
    };
    talk.head = Head { spoken_by: Some(spoken_by), latest: talk.head.latest, ..up };
}

struct Scored {
    score: f64,
    /// Score, match and wording of the messages, best first.
    hits: Vec<(f64, usize, u8)>,
    /// The best score of each wording, before it counts less than another one. Below 0 for one
    /// that is not found or not asked for.
    each: Vec<f64>,
}

/// The score of a message for a wording is the share of the wording that it
/// contains, with rare terms counting more, then adjusted for an exact phrase,
/// for the speaker and for the length.
fn score_talk(talk: &Talk, matcher: &Matcher, weights: &[(f64, f64)], full: &[f64], s: &Scoring) -> Option<Scored> {
    // Count each term once across the messages that passed the filters.
    // A typo alone cannot supply a detail from another message.
    let mut covered = Mask::default();
    let mut written = Mask::default();
    if s.context_weight > 0.0 && talk.matches.len() > 1 {
        for m in talk.matches.iter() {
            for i in 0..covered.len() {
                covered[i] |= m.terms.exact[i];
                written[i] |= m.terms.exact[i] & !m.terms.forms[i];
            }
        }
    }
    let (mut hits, mut each) = (Vec::new(), vec![-1.0f64; full.len()]);
    for (at, m) in talk.matches.iter().enumerate() {
        let mut best: Option<(f64, u8)> = None;
        for (i, w) in matcher.wordings.iter().enumerate().filter(|(i, _)| full[*i] > 0.0) {
            // Another form of a word lowers the score, not the share.
            let (mut sum, mut total, mut lower) = (0.0, 0.0, 0.0);
            let (mut here, mut elsewhere, mut other_forms) = (0, 0.0, 0.0);
            for t in &w.terms {
                let (full, slip) = weights[*t];
                total += full;
                if has(&m.terms.exact, *t) {
                    here += 1;
                    sum += full;
                    if has(&m.terms.forms, *t) {
                        lower += full * (1.0 - s.form_weight);
                    }
                } else if has(&covered, *t) {
                    elsewhere += full;
                    if !has(&written, *t) {
                        other_forms += full;
                    }
                } else if has(&m.terms.near, *t) {
                    sum += slip;
                }
            }
            // Require three distinct terms together before borrowing any others.
            if here >= 3 {
                sum += s.context_weight * elsewhere;
                lower += s.context_weight * other_forms * (1.0 - s.form_weight);
            }
            let share = if total > 0.0 { sum / total } else { 0.0 };
            if share <= 0.0 || share < s.min_share {
                continue;
            }
            let mut score = (sum - lower) / total;
            if m.phrases >> i & 1 == 1 {
                score *= s.phrase_boost;
            }
            if m.role == Role::User {
                score *= s.user_boost;
            }
            score /= 1.0 + s.length_penalty * (1.0 + m.chars as f64 / s.length_unit).ln();
            each[i] = score.max(each[i]);
            score *= full[i];
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, i as u8));
            }
        }
        hits.extend(best.map(|(score, wording)| (score, at, wording)));
    }
    // Of equal ones, those come first whose text was kept.
    let asked = asked(full);
    let has_text = |at: usize| talk.matches[at].has_text(asked);
    hits.sort_by(|a, b| b.0.total_cmp(&a.0).then(has_text(b.1).cmp(&has_text(a.1))).then(a.1.cmp(&b.1)));
    Some(Scored { score: hits.first()?.0, hits, each })
}

/// A wording counts in full when it has this part of what the one with the most has.
const FULL_WORDING: f64 = 0.5;
/// Or when it has a word that is worth this part of the most that a word can count.
const TELLING_WORD: f64 = 0.6;
/// A store is taken for so many times what a search with rules has checked. This is a rough
/// estimate, because only that sample is counted.
const SAMPLE_PART: u64 = 4;

/// Where the numbers of the words are from.
#[derive(Clone, Copy, PartialEq)]
enum Counted {
    Store,
    /// With rules: the candidates that were checked and may be shown.
    Checked,
    /// The same, to choose which candidates to check next. A word that none of them has can be
    /// in one of those. No score comes from this.
    Soon,
}

/// What each wording counts next to the others. A single common word is found whole all over a
/// store, and must not stand above most of a long wording. How rare the words are decides that
/// and not their number, so one rare name counts in full. A single wording always does.
///
/// With rules, `messages` are only those of the conversations that were checked and may be
/// shown, so the score tells nothing about the others. These were chosen because they have some
/// of the words, so each word looks more common there than it is. They count as a part of a
/// larger store, and it is enough that a word is written like a name.
///
/// A word that nobody wrote says nothing about the other wordings, so it does not count. With
/// rules, that is a word that was not in what was checked.
///
/// `on` tells which wordings are asked for. The others count nothing and change nothing.
fn fullness(matcher: &Matcher, messages: u64, n: &Numbers, s: &Scoring, from: Counted, on: &[bool]) -> Vec<f64> {
    if on.iter().filter(|on| **on).count() < 2 {
        return on.iter().map(|on| f64::from(u8::from(*on))).collect();
    }
    let is_sample = from != Counted::Store;
    let messages = if is_sample { SAMPLE_PART * messages } else { messages };
    let is_there = |wording: usize, n: u64| on[wording] && (n > 0 || from == Counted::Soon);
    let top = (1.0 + messages as f64).ln();
    let mut has_rare_name = vec![false; matcher.wordings.len()];
    let words: Vec<Vec<f64>> = match &matcher.loose {
        Some(l) => {
            let worth = l.weigh(messages, &n.kinds);
            let is_rare = |t: &usize| worth[*t].whole >= loose::RARE_NAME * top;
            has_rare_name = l.wordings.iter().map(|w| w.names.iter().any(is_rare)).collect();
            let whole = |i, t: usize| if is_there(i, n.kinds[t].iter().sum()) { worth[t].whole } else { 0.0 };
            let of = |(i, w): (usize, &loose::Wording)| w.terms.iter().map(|t| whole(i, *t)).collect();
            l.wordings.iter().enumerate().map(of).collect()
        }
        None => {
            let worth = weights(messages, &n.exact, &n.near, s);
            let whole = |i, t: usize| if is_there(i, n.exact[t] + n.near[t]) { worth[t].0 } else { 0.0 };
            let of = |(i, w): (usize, &Wording)| w.terms.iter().map(|t| whole(i, *t)).collect();
            matcher.wordings.iter().enumerate().map(of).collect()
        }
    };
    let sum = |w: &Vec<f64>| w.iter().sum::<f64>();
    let most = words.iter().map(sum).fold(0.0, f64::max);
    let part = |(((w, wording), named), on): (((&Vec<f64>, &Wording), bool), &bool)| {
        if !on {
            return 0.0;
        }
        // Many calls can be about the same file, so a name need not be as rare as a word.
        let least = top * if wording.has_name { loose::RARE_NAME } else { TELLING_WORD };
        let is_telling = named || w.iter().any(|one| *one >= least) || is_sample && wording.has_name;
        if is_telling || most <= 0.0 { 1.0 } else { (sum(w) / (FULL_WORDING * most)).min(1.0) }
    };
    words.iter().zip(&matcher.wordings).zip(has_rare_name).zip(on).map(part).collect()
}

struct LooseWeights {
    worth: Vec<Worth>,
    /// The most that a word can count.
    top: f64,
}

/// The same for the looser search. A term counts by how it is there: as a word, in
/// another form, as another word for it, misspelled, or only in part.
fn score_loosely(talk: &Talk, matcher: &loose::Matcher, w: &LooseWeights, full: &[f64], s: &Scoring) -> Option<Scored> {
    let worth = |t: usize, kinds: &[Kind]| kinds.get(t).map_or(0.0, |k| w.worth[t].by_kind[*k as usize]);
    let around: Vec<f64> =
        (0..matcher.len()).map(|t| talk.matches.iter().map(|m| worth(t, &m.kinds)).fold(0.0, f64::max)).collect();
    let (mut hits, mut each) = (Vec::new(), vec![-1.0f64; full.len()]);
    let asked = asked(full);
    // A message with no word of these wordings can only be the first one, which stands for the folder.
    for (at, m) in talk.matches.iter().enumerate().filter(|(at, m)| *at == 0 || m.there & asked != 0) {
        let mut best: Option<(f64, u8)> = None;
        for (i, wording) in matcher.wordings.iter().enumerate().filter(|(i, _)| full[*i] > 0.0) {
            let (mut sum, mut total, mut is_rare) = (0.0, 0.0, false);
            let (mut different, mut telling) = (0, 0);
            for &t in &wording.terms {
                total += w.worth[t].whole;
                let here = worth(t, &m.kinds);
                let folder = loose::FOLDER * worth(t, &talk.in_folder);
                let other = (loose::CONTEXT * around[t]).max(folder);
                sum += here.max(other);
                different += usize::from(here > 0.0 || folder > 0.0);
                telling += usize::from(here.max(other) > 0.0 && !matcher.is_common(t));
                is_rare |= w.worth[t].is_rare && here.max(folder) >= 0.6 * w.worth[t].whole;
            }
            let share = if total > 0.0 { sum / total } else { 0.0 };
            // One word of a long wording is there by chance. For a shorter one it can be a rare one.
            let is_enough = different > 1 || wording.says < 3 || is_rare;
            let is_told = telling > 1 || wording.says < loose::MANY;
            let is_exact = |t: &&usize| w.worth[**t].whole >= loose::RARE_NAME * w.top;
            let exact = || wording.names.iter().filter(is_exact);
            let names = exact().filter(|t| worth(**t, &m.kinds) > 0.0).count();
            let is_named = names > 0 || exact().any(|t| worth(*t, &talk.in_folder) > 0.0);
            if share <= 0.0 || different == 0 || !(is_named || is_enough && is_told) {
                continue;
            }
            // Words that are together say more than the same ones all over a conversation.
            let together = different as f64 / wording.terms.len() as f64;
            let mut score = share * (1.0 - loose::TOGETHER * (1.0 - together));
            if m.phrases >> i & 1 == 1 {
                score *= s.phrase_boost;
            }
            if m.role == Role::User {
                score *= s.user_boost;
            }
            if m.role == Role::Tool {
                score *= loose::TOOL;
            }
            score /= 1.0 + s.length_penalty * (1.0 + m.chars as f64 / s.length_unit).ln();
            if names > 0 {
                score += loose::NAME * (1.0 + names as f64 / wording.names.len() as f64);
            }
            each[i] = score.max(each[i]);
            score *= full[i];
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, i as u8));
            }
        }
        hits.extend(best.map(|(score, wording)| (score, at, wording)));
    }
    let has_text = |at: usize| talk.matches[at].has_text(asked);
    hits.sort_by(|a, b| b.0.total_cmp(&a.0).then(has_text(b.1).cmp(&has_text(a.1))).then(a.1.cmp(&b.1)));
    Some(Scored { score: hits.first()?.0, hits, each })
}

/// Scores conversations with what is known about how often each term is there.
struct Judge<'a> {
    matcher: &'a Matcher,
    weights: Vec<(f64, f64)>,
    /// What each wording counts.
    full: &'a [f64],
    loose: LooseWeights,
    scoring: &'a Scoring,
}

impl<'a> Judge<'a> {
    fn new(matcher: &'a Matcher, messages: u64, n: &Numbers, scoring: &'a Scoring, full: &'a [f64]) -> Self {
        let worth = matcher.loose.as_ref().map(|l| l.weigh(messages, &n.kinds)).unwrap_or_default();
        let weights = weights(messages, &n.exact, &n.near, scoring);
        Self { matcher, weights, full, loose: LooseWeights { worth, top: (1.0 + messages as f64).ln() }, scoring }
    }

    fn score(&self, talk: &Talk) -> Option<Scored> {
        match &self.matcher.loose {
            Some(l) => score_loosely(talk, l, &self.loose, self.full, self.scoring),
            None => score_talk(talk, self.matcher, &self.weights, self.full, self.scoring),
        }
    }
}

/// The same for the answer. A search with rules that checked every candidate asks once more, with
/// the size of what it checked.
struct Final<'a>(Judge<'a>, Option<Judge<'a>>);

impl<'a> Final<'a> {
    fn new(
        matcher: &'a Matcher,
        messages: u64,
        n: &Numbers,
        s: &'a Scoring,
        sample: Option<u64>,
        full: &'a [f64],
    ) -> Self {
        let judge = |messages| Judge::new(matcher, messages, n, s, full);
        Self(judge(messages), sample.map(judge))
    }

    /// Keeps the original score of every hit and the requested cutoff.
    fn score(&self, talk: &Talk) -> Option<Scored> {
        self.0.score(talk).or_else(|| self.1.as_ref()?.score(talk))
    }
}

/// What each term counts, and what a possible misspelling of it does.
fn weights(messages: u64, exact: &[u64], near: &[u64], s: &Scoring) -> Vec<(f64, f64)> {
    let weigh = |n: u64| (1.0 + messages as f64 / (1.0 + n as f64)).ln();
    // A near match counts only for a term that nobody wrote that way.
    let both = exact.iter().zip(near);
    both.map(|(&e, &n)| if e == 0 && n > 0 { (weigh(n), weigh(n) * s.typo_weight) } else { (weigh(e), 0.0) }).collect()
}

/// The order of an answer: by score, then the newest, then by source and by id. Several
/// records can have the same id. Then their first message decides, and a live one is before its
/// copy in an archive. The file comes last, so that the order never depends on the threads.
type Rank<'a> = (f64, (i64, usize), &'a str, (Mark, bool, &'a std::path::Path));

impl Head {
    fn place(&self, score: f64, latest: i64) -> Rank<'_> {
        (score, (latest, self.source), &self.id, (self.mark, self.archived, &self.file))
    }
}

fn best_first(a: Rank, b: Rank) -> std::cmp::Ordering {
    let ((x, (latest_a, source_a), id_a, record_a), (y, (latest_b, source_b), id_b, record_b)) = (a, b);
    let by_place = y.total_cmp(&x).then(latest_b.cmp(&latest_a)).then(source_a.cmp(&source_b));
    by_place.then_with(|| (id_a, record_a).cmp(&(id_b, record_b)))
}

fn best_found(a: &Found, b: &Found) -> std::cmp::Ordering {
    fn place(f: &Found) -> Rank<'_> {
        (f.score, f.newest, &f.reference, (Mark::of(f), f.archived, &f.file))
    }
    best_first(place(a), place(b))
}

/// The same for two records, of which several can be shown as one conversation: what two of its
/// subagents said is in one file.
fn best_talk_first((x, a): (f64, &Head), (y, b): (f64, &Head)) -> std::cmp::Ordering {
    best_first(a.place(x, a.latest), b.place(y, b.latest)).then_with(|| {
        let name = |by: &Speaker| by.reference.clone();
        a.spoken_by.as_ref().map(name).cmp(&b.spoken_by.as_ref().map(name))
    })
}

/// The best conversations, not more than the limit.
fn score(
    talks: Vec<Talk>,
    matcher: &Matcher,
    request: &SearchRequest,
    messages: u64,
    numbers: &Numbers,
    sample: Option<u64>,
    full: &[f64],
) -> Vec<Found> {
    let mut out = ranked(talks, matcher, request, messages, numbers, sample, full);
    out.truncate(request.limit);
    out
}

/// All conversations that fit, the best first.
fn ranked(
    talks: Vec<Talk>,
    matcher: &Matcher,
    request: &SearchRequest,
    messages: u64,
    numbers: &Numbers,
    sample: Option<u64>,
    full: &[f64],
) -> Vec<Found> {
    if matcher.browse {
        let by_time = |a: Option<i64>, b: Option<i64>| {
            if matcher.browse_oldest { (a.is_none(), a).cmp(&(b.is_none(), b)) } else { b.cmp(&a) }
        };
        let mut talks = talks;
        talks.sort_by(|a, b| {
            let time = |t: &Talk| t.matches.first().and_then(|m| m.time);
            by_time(time(a), time(b)).then_with(|| best_first(a.head.place(0.0, 0), b.head.place(0.0, 0)))
        });
        let found = talks.into_iter().map(|talk| {
            let Talk { head, matches, messages, .. } = talk;
            let reference = format!("{}:{}", head.source_id, head.id);
            let hits: Vec<Hit> = matches
                .iter()
                .take(1)
                .map(|m| Hit {
                    reference: format!("{reference}@{}", m.key),
                    subagent: false,
                    time: m.time.map(time::iso),
                    role: m.role,
                    text: m.snippets.last().map_or_else(String::new, |(_, t)| t.clone()),
                })
                .collect();
            Found {
                round: 0,
                spoken_by: None,
                usual_score: 0.0,
                also: head.keys.into_iter().skip(1).collect(),
                mark: hex(head.mark.first),
                parent_mark: head.mark.parent.map(hex),
                file: head.file,
                newest: (head.latest, head.source),
                reference,
                source: head.source_id,
                title: head.title,
                folder: head.folder,
                archived: head.archived,
                subagent: head.subagent,
                weak: false,
                score: 0.0,
                link: head.link,
                resume: head.resume,
                unpack: head.unpack,
                more: messages.saturating_sub(hits.len() as u64),
                hits,
                typed: head.typed,
            }
        });
        let mut out = join(found);
        // A copy with more messages gives its own message, which can have another time.
        out.sort_by_cached_key(|f| (f.newest.1, f.reference.clone(), f.mark.clone(), f.archived, f.file.clone()));
        let time = |f: &Found| f.hits.first().and_then(|h| time::parse(h.time.as_deref()?));
        out.sort_by(|a, b| by_time(time(a), time(b)));
        return out;
    }
    let s = &request.scoring;
    let judge = Final::new(matcher, messages, numbers, s, sample, full);
    let usual = Judge::new(matcher, USUAL_SIZE, numbers, s, full);
    let mut scored: Vec<(Talk, Scored)> = talks
        .into_iter()
        .filter_map(|t| {
            let hit = judge.score(&t)?;
            Some((t, hit))
        })
        .collect();
    scored.sort_by(|(a, x), (b, y)| best_talk_first((x.score, &a.head), (y.score, &b.head)));
    let (is_loose, asked) = (matcher.loose.is_some(), asked(full));
    let found = scored.into_iter().map(|(talk, scored)| {
        let usual_score = usual.score(&talk).map_or(0.0, |s| s.score);
        let Talk { head, matches, .. } = talk;
        let reference = format!("{}:{}", head.source_id, head.id);
        // An excerpt of a guess that has no searched word tells nothing. When only the title has
        // one, one hit without a text names the place where reading can begin.
        let mut own: Vec<_> = scored.hits.iter().filter(|(_, at, _)| matches[*at].own & asked != 0).collect();
        if own.is_empty() {
            own.extend(scored.hits.first());
        }
        let more = own.len().saturating_sub(request.hits) as u64;
        let hits: Vec<Hit> = own
            .into_iter()
            .take(request.hits)
            .map(|(_, at, wording)| {
                let m = &matches[*at];
                let text = m.snippets.iter().find(|(i, _)| i == wording && m.own & asked != 0).map(|(_, t)| t.clone());
                Hit {
                    reference: format!("{}@{}", head.spoken_by.as_ref().map_or(&reference, |by| &by.reference), m.key),
                    subagent: head.spoken_by.is_some() || is_loose && m.sidechain,
                    time: m.time.map(time::iso),
                    role: m.role,
                    text: text.unwrap_or_default(),
                }
            })
            .collect();
        Found {
            round: 0,
            spoken_by: head.spoken_by,
            usual_score,
            also: head.keys.into_iter().skip(1).collect(),
            mark: hex(head.mark.first),
            parent_mark: head.mark.parent.map(hex),
            file: head.file,
            newest: (head.latest, head.source),
            typed: head.typed,
            reference,
            source: head.source_id,
            title: head.title,
            folder: head.folder,
            archived: head.archived,
            subagent: head.subagent,
            weak: false,
            score: scored.score,
            link: head.link,
            resume: head.resume,
            unpack: head.unpack,
            more,
            hits,
        }
    });
    join(found)
}

/// False when every message in this file is certainly older. The clock of the
/// computer that wrote a message can be ahead, so a day is added. A database can
/// have newer rows in its log and is always read.
fn may_be_since(adapter: &dyn Adapter, unit: &Unit, since: i64) -> bool {
    !adapter.dated_by_file() || unit.changed.saturating_add(time::DAY_MS) >= since
}

/// The name of a conversation with the start of its mark, for an id that several
/// conversations have.
fn marked(reference: &str, mark: u64) -> String {
    format!("{reference}~{}", &hex(mark)[..8])
}

/// Splits what `marked` made. An id can also end like that by itself.
fn unmarked(reference: &str) -> Option<(&str, &str)> {
    let (name, mark) = reference.rsplit_once('~')?;
    (mark.len() == 8 && mark.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some((name, mark))
}

/// What tells two conversations with the same id apart.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Mark {
    /// The first message and its time.
    first: u64,
    /// The same with who started it, for a subagent whose id is not unique: several can start
    /// with the same words at the same time. An archived copy names the same one.
    parent: Option<u64>,
}

impl Mark {
    /// The one to write into a reference, next to the others with this id. Where the first
    /// message is enough, it is what older versions write too.
    fn among(self, all: &HashSet<Self>) -> u64 {
        let is_enough = all.iter().all(|other| *other == self || other.first != self.first);
        if is_enough { self.first } else { self.parent.unwrap_or(self.first) }
    }

    /// Whether `name` with this mark can stand for the conversation.
    fn all(self) -> impl Iterator<Item = u64> {
        std::iter::once(self.first).chain(self.parent)
    }

    fn of(found: &Found) -> Self {
        let number = |hex: &str| u64::from_str_radix(hex, 16).unwrap_or_default();
        Self { first: number(&found.mark), parent: found.parent_mark.as_deref().map(number) }
    }
}

fn hex(mark: u64) -> String {
    format!("{mark:016x}")
}

fn mark_of(c: &Conversation, policy: &Policy) -> Mark {
    let first = c.messages.iter().find(|m| !m.hidden);
    let first =
        first.map_or(0, |m| sources::mark(&m.text) ^ (m.time.unwrap_or(0) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let parent = c.parent.as_deref().filter(|_| c.subagent && !is_unique(&c.key()) && policy.may_tell_parent());
    Mark { first, parent: parent.map(|parent| sources::mark(&(hex(first) + parent))) }
}

/// Whether two records with the same id are one conversation. A computer with an older version
/// does not say who started a subagent.
fn same_mark(a: &Found, b: &Found) -> bool {
    match (&a.parent_mark, &b.parent_mark) {
        (Some(a), Some(b)) => a == b,
        _ => a.mark == b.mark,
    }
}

/// An id that no other conversation has, on any computer.
fn is_unique(reference: &str) -> bool {
    let id = reference.split_once(':').map_or(reference, |(_, id)| id);
    id.len() == 36 && id.split('-').map(str::len).eq([8, 4, 4, 4, 12])
}

/// The last check, which gives the text that is shown.
fn read_again(gate: &Gate, family: usize, place: &Helper) -> Option<FreshFamily> {
    #[cfg(test)]
    another_program_writes();
    gate.check_family_fresh(family, place)
}

fn name_of(found: &Found) -> (String, Mark) {
    (found.reference.clone(), Mark::of(found))
}

/// The record that `old` became when it was read again. Its first message can have
/// changed, and with it the mark. Another conversation with the same id does not count,
/// unless a session joined both of them to one record.
fn again<'a>(all: &'a [Found], old: &Found) -> Option<&'a Found> {
    let rank = |new: &Found| match (new.reference == old.reference, new.file == old.file, same_mark(new, old)) {
        (true, true, true) => Some(0),
        (true, true, false) => Some(1),
        (true, false, true) => Some(2),
        (true, false, false) => {
            (is_unique(&new.reference) || new.also.iter().any(|name| old.also.contains(name))).then_some(3)
        }
        _ => (new.also.contains(&old.reference) || old.also.contains(&new.reference)).then_some(3),
    };
    all.iter().filter_map(|new| Some((rank(new)?, new))).min_by_key(|(rank, _)| *rank).map(|(_, new)| new)
}

/// Two records with the same reference are the same conversation when they also
/// start with the same message. Some tools count their ids from 1.
fn same(a: &Found, b: &Found) -> bool {
    a.reference == b.reference && (same_mark(a, b) || is_unique(&a.reference))
}

/// Joins the records of one conversation. The list is sorted, so the best
/// record comes first and keeps its hits. The others add a link, a command and
/// their names.
pub fn join(sorted: impl IntoIterator<Item = Found>) -> Vec<Found> {
    let mut out: Vec<Option<Found>> = Vec::new();
    // Places of the records with this name, their own or another one.
    let mut own: HashMap<String, Vec<usize>> = HashMap::new();
    let mut other: HashMap<String, Vec<usize>> = HashMap::new();
    for found in sorted {
        let at = |map: &HashMap<String, Vec<usize>>, name: &str| map.get(name).cloned().unwrap_or_default();
        let mut places: Vec<usize> = at(&own, &found.reference)
            .into_iter()
            .filter(|p| out[*p].as_ref().is_some_and(|o| o.reference != found.reference || same(o, &found)))
            .chain(at(&other, &found.reference))
            .chain(found.also.iter().flat_map(|n| at(&own, n).into_iter().chain(at(&other, n))))
            .filter(|p| out[*p].is_some())
            .collect();
        places.sort_unstable();
        places.dedup();
        let first = places.first().copied().unwrap_or(out.len());
        own.entry(found.reference.clone()).or_default().push(first);
        for name in &found.also {
            other.entry(name.clone()).or_default().push(first);
        }
        if places.is_empty() {
            out.push(Some(found));
            continue;
        }
        // This record can connect records that looked separate until now.
        let more: Vec<Found> = places[1..].iter().filter_map(|p| out[*p].take()).chain([found]).collect();
        let Some(keep) = out[first].as_mut() else { continue };
        for mut late in more {
            if late.reference == keep.reference {
                // A live file and its old copy.
                keep.archived &= late.archived;
                if late.hits.len() as u64 + late.more > keep.hits.len() as u64 + keep.more {
                    std::mem::swap(&mut keep.hits, &mut late.hits);
                    std::mem::swap(&mut keep.more, &mut late.more);
                    std::mem::swap(&mut keep.spoken_by, &mut late.spoken_by);
                }
            }
            keep.link = keep.link.take().or(late.link);
            if keep.resume.is_none() {
                (keep.resume, keep.unpack) = (late.resume, late.unpack);
            }
            keep.folder = keep.folder.take().or(late.folder);
            keep.typed.append(&mut late.typed);
            for name in std::iter::once(late.reference).chain(late.also) {
                own.entry(name.clone()).or_default().push(first);
                if name != keep.reference && !keep.also.contains(&name) {
                    keep.also.push(name);
                }
            }
        }
    }
    out.into_iter().flatten().collect()
}

/// Returns the effective hit timestamp string for `found` under `sort`.
/// Under `oldest`, picks the oldest timestamp among the returned `hits`;
/// otherwise picks the newest timestamp among the returned `hits`.
/// Uses only the returned `hits`, with no other fallback.
pub fn hit_date(found: &Found, sort: crate::config::Sort) -> Option<&str> {
    let dated = found.hits.iter().filter_map(|h| {
        let raw = h.time.as_deref()?;
        Some((time::parse(raw)?, raw))
    });
    let best = match sort {
        crate::config::Sort::Oldest => dated.min_by_key(|(ms, _)| *ms),
        crate::config::Sort::Date | crate::config::Sort::Score => dated.max_by_key(|(ms, _)| *ms),
    };
    best.map(|(_, raw)| raw)
}

/// Whether two records have the same hits and no others. Anything less can be another subagent.
fn has_same_hits(a: &Found, b: &Found) -> bool {
    let count = |of: &Found, hit: &Hit| {
        of.hits.iter().filter(|h| (&h.time, h.role, &h.text) == (&hit.time, hit.role, &hit.text)).count()
    };
    let is_whole = |f: &Found| !f.hits.is_empty() && f.more == 0;
    is_whole(a) && is_whole(b) && a.hits.len() == b.hits.len() && a.hits.iter().all(|h| count(a, h) == count(b, h))
}

/// Joins what several computers found, each list already joined. Only the same
/// record on two computers is one entry, and it stays as one of them sent it: a
/// computer cannot change what another one says.
pub fn join_hosts_for<T>(mut all: Vec<T>, sort: crate::config::Sort, found: impl Fn(&T) -> (&Found, bool)) -> Vec<T> {
    let match_time = |f: &Found| hit_date(f, sort).and_then(time::parse);
    let order = |fa: &Found, fb: &Found| match sort {
        crate::config::Sort::Score => fb.score.total_cmp(&fa.score),
        crate::config::Sort::Date => match_time(fb).cmp(&match_time(fa)).then_with(|| fb.score.total_cmp(&fa.score)),
        crate::config::Sort::Oldest => {
            let key = |f: &Found| match match_time(f) {
                Some(t) => (0u8, t),
                None => (1u8, 0),
            };
            key(fa).cmp(&key(fb)).then_with(|| fb.score.total_cmp(&fa.score))
        }
    };
    // The normal results of all computers before the weak ones: a guess on this computer must
    // not hide what another one has found word for word. Then this computer first, so that no
    // other one can take its place, and between two others the order decides.
    all.sort_by(|a, b| {
        let ((a, a_remote), (b, b_remote)) = (found(a), found(b));
        a.weak.cmp(&b.weak).then(a_remote.cmp(&b_remote)).then_with(|| order(a, b))
    });
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (at, item) in all.iter().enumerate() {
        let new = found(item).0;
        // One computer can have to tell two conversations apart and another not.
        let name = unmarked(&new.reference).map_or(new.reference.as_str(), |(name, _)| name);
        by_name.entry(name.to_owned()).or_default().push(at);
    }
    let mut is_shown = vec![false; all.len()];
    for (name, places) in by_name {
        // Who may not have told all that tells it from another one with the same id and the same
        // first message: an older version, or a computer whose rules hide who started it.
        let is_vague = |new: &Found| new.subagent && new.parent_mark.is_none() && !is_unique(&name);
        let (vague, clear): (Vec<usize>, Vec<usize>) = places.into_iter().partition(|at| is_vague(found(&all[*at]).0));
        // Each entry with all of its rows, the best place first. The vague ones find theirs
        // when all others are known, so the order of the computers makes no difference.
        let mut entries: Vec<Vec<usize>> = Vec::new();
        for at in clear.into_iter().chain(vague) {
            let (new, remote) = found(&all[at]);
            let is_same = |old: &Found| {
                let is_known = !is_vague(new) && !is_vague(old);
                same_mark(old, new) && !old.mark.is_empty() && (is_known || has_same_hits(old, new))
            };
            // Two records of this computer are two conversations.
            let is_twin = |rows: &Vec<usize>| {
                let mut rows = rows.iter().map(|other| found(&all[*other]));
                rows.clone().all(|(_, old_remote)| remote || old_remote) && rows.any(|(old, _)| is_same(old))
            };
            let twins: Vec<usize> = (0..entries.len()).filter(|i| is_twin(&entries[*i])).collect();
            match twins[..] {
                // It can be a copy of each of them, or of none. Rather twice than not at all.
                [_, _, ..] if is_vague(new) => entries.push(vec![at]),
                [one, ..] => entries[one].push(at),
                [] => entries.push(vec![at]),
            }
        }
        entries.iter().filter_map(|rows| rows.iter().min()).for_each(|at| is_shown[*at] = true);
    }
    let mut is_shown = is_shown.into_iter();
    all.retain(|_| is_shown.next().unwrap_or_default());
    let mut out = all;
    // Weak results come last, whatever the order is.
    out.sort_by(|a, b| {
        let ((a, a_remote), (b, b_remote)) = (found(a), found(b));
        a.weak.cmp(&b.weak).then_with(|| order(a, b)).then(a_remote.cmp(&b_remote))
    });
    out
}

#[cfg(test)]
pub use tests::{BETWEEN, COPIES, FIRST_CHECK, LAST_CHECK, SECOND_TRY, a_step_ends, another_program_writes, begins};

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use serde_json::json;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    type Write = Box<dyn FnOnce()>;

    thread_local! {
        static WRITE: RefCell<Option<(usize, Write)>> = RefCell::default();
        /// How many steps of the last look at T3 Code still work.
        static STEPS: Cell<Option<usize>> = Cell::default();
        /// The databases of this test are in WAL mode. Each one has a connection here that keeps
        /// its log alive, as T3 Code does while it runs.
        static LOGS: RefCell<Option<Vec<(PathBuf, Connection)>>> = RefCell::default();
    }

    /// In place of the number of a reading: when everything was checked once, and nobody has
    /// asked yet what needs a last check. It does not depend on how often something is read.
    pub const LAST_CHECK: usize = usize::MAX;
    /// The same after the first round of a search with rules, and after the one for free places.
    const ROUND_1: usize = usize::MAX - 1;
    const ROUND_2: usize = usize::MAX - 2;
    /// After the survey, and before anything is checked.
    pub const FIRST_CHECK: usize = usize::MAX - 3;
    /// After the first check, and before anyone asks which databases can be read.
    pub const SECOND_TRY: usize = usize::MAX - 4;
    /// When all files of a search were read, and before anyone looks at the copies.
    pub const COPIES: usize = usize::MAX - 5;
    /// Between the two readings of the last look at T3 Code, which must be one moment.
    pub const BETWEEN: usize = usize::MAX - 6;

    pub fn a_step_ends() -> rusqlite::Result<()> {
        let Some(left) = STEPS.get() else { return Ok(()) };
        STEPS.set(Some(left.saturating_sub(1)));
        if left == 0 { Err(rusqlite::Error::InvalidQuery) } else { Ok(()) }
    }

    pub fn begins(moment: usize) {
        if let Some((_, write)) = WRITE.with_borrow_mut(|write| write.take_if(|(at, _)| *at == moment)) {
            write();
        }
    }

    /// Runs a test with all its databases in WAL mode.
    fn in_wal_mode(test: fn()) {
        struct End;
        impl Drop for End {
            fn drop(&mut self) {
                LOGS.set(None);
            }
        }
        let _end = End;
        LOGS.set(Some(Vec::new()));
        test();
    }

    fn open(path: PathBuf) -> Connection {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = Connection::open(&path).unwrap();
        LOGS.with_borrow_mut(|logs| {
            let Some(logs) = logs else { return };
            let mode: String = db.query_row("pragma journal_mode = wal", [], |r| r.get(0)).unwrap();
            assert_eq!(mode, "wal");
            let keeper = Connection::open(&path).unwrap();
            let count =
                |db: &Connection| db.query_row("select count(*) from sqlite_schema", [], |r| r.get::<_, i64>(0));
            assert_eq!(count(&keeper), Ok(0));
            // Those of homes that are gone would use up the files that a process may open.
            logs.retain(|(path, _)| path.exists());
            logs.push((path, keeper));
        });
        db
    }

    fn check_logs() {
        let is_there = |path: &Path, end: &str| Path::new(&format!("{}{end}", path.display())).exists();
        LOGS.with_borrow(|logs| {
            for (path, _) in logs.iter().flatten().filter(|(path, _)| path.exists()) {
                assert!(is_there(path, "-wal") && is_there(path, "-shm"), "the control: {} has no log", path.display());
            }
        });
    }

    /// Does once what a test wants before the last check, or before one of its readings.
    pub fn another_program_writes() {
        let now = WRITE.with_borrow_mut(|write| match write {
            Some((BETWEEN.., _)) => None,
            Some((0, _)) => write.take(),
            Some((later, _)) => {
                *later -= 1;
                None
            }
            None => None,
        });
        if let Some((_, write)) = now {
            write();
        }
    }

    const SESSION: &str = "00000000-aaaa-4bbb-8ccc-000000000001";

    /// A database of T3 Code with these threads: id and text. Each one runs a session.
    fn t3(home: &Path, folder: &str, threads: &[[&str; 2]]) -> Connection {
        let db = open(home.join(folder).join("userdata/statev2.sqlite"));
        db.execute_batch(
            "create table projection_projects(project_id text primary key, workspace_root text);
             create table orchestration_v2_projection_threads(thread_id text primary key, project_id text,
                 title text, archived_at text, deleted_at text, payload_json text);
             create table orchestration_v2_projection_messages(message_id text primary key, thread_id text,
                 role text, created_at text, payload_json text);
             create table orchestration_v2_projection_provider_threads(thread_id text, driver text,
                 payload_json text);
             insert into projection_projects values('p', '/w/open');",
        )
        .unwrap();
        for (i, [id, text]) in threads.iter().enumerate() {
            let sql = "insert into orchestration_v2_projection_threads values(?1, 'p', 'cart', null, null, '{}')";
            db.execute(sql, [id]).unwrap();
            let sql = "insert into orchestration_v2_projection_messages
                 values(?1, ?1, 'user', '2030-01-02T10:00:00Z', ?2)";
            db.execute(sql, [*id, &json!({"text": text}).to_string()]).unwrap();
            let native = SESSION.replace("001", &format!("{:03}", i + 1));
            let native = json!({"nativeThreadRef": {"nativeId": native}}).to_string();
            let sql = "insert into orchestration_v2_projection_provider_threads values(?1, 'claudeAgent', ?2)";
            db.execute(sql, [*id, &native]).unwrap();
        }
        db
    }

    fn say(db: &Connection, id: &str, text: &str) {
        let sql = "update orchestration_v2_projection_messages set payload_json = ?2 where thread_id = ?1";
        assert_eq!(db.execute(sql, [id, &json!({"text": text}).to_string()]).unwrap(), 1);
    }

    thread_local! {
        static LIMIT: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    }

    /// Waits until the time limit that a test has set here, or another program writes.
    pub(super) fn between_the_searches(round: usize) {
        begins(usize::MAX - round);
        if let Some(end) = LIMIT.take() {
            std::thread::sleep(end.saturating_duration_since(std::time::Instant::now()));
        }
    }

    /// Both searches have one time limit. When it ends in the second one, a guarded
    /// answer is an error, because it would depend on how much hidden text there is.
    #[test]
    fn a_time_limit_in_the_second_search_is_an_error_when_guarded() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(".claude/projects/p");
        std::fs::create_dir_all(&folder).unwrap();
        let line = json!({"type": "user", "cwd": "/w/open", "message": {"role": "user", "content": "la factura"}});
        std::fs::write(folder.join("a.jsonl"), format!("{line}\n")).unwrap();
        let env = crate::context::Env { home: home.path().into(), ..Default::default() };
        let settings = Settings::default();
        let request = SearchRequest { queries: vec!["invoice".into()], ..SearchRequest::default() };
        let all = sources::configured(&settings, &env);
        let mut guarded = Policy::default();
        guarded.hide_parents = true;
        for (policy, is_late) in
            [(&guarded, true), (&guarded, false), (&Policy::default(), true), (&Policy::default(), false)]
        {
            // Long enough for the first search, which finds nothing.
            let limit = std::time::Duration::from_millis(if policy.is_guarded() { 1500 } else { 0 });
            let late = is_late.then(|| std::time::Instant::now() + limit);
            let ctx = Ctx::new(env.clone(), late);
            let engine = Engine { settings: &settings, policy, ctx: &ctx };
            let got = if policy.is_guarded() {
                LIMIT.set(late);
                let got = engine.search(&request);
                assert!(LIMIT.take().is_none(), "the second search was reached");
                got
            } else {
                let (marks, weak_marks) = Default::default();
                let mut found = Ranked { answer: SearchAnswer::default(), rest: vec![], marks, weak_marks };
                let kept = Kept::new(engine.links());
                engine.search_again(&request, &all, &mut found, &kept).map(|()| found.answer)
            };
            match (policy.is_guarded(), is_late) {
                (true, true) => assert!(got.is_err()),
                (false, true) => {
                    let searched = got.unwrap().searched;
                    assert!(searched.weak.incomplete && !searched.incomplete, "the first one was whole");
                }
                _ => assert_eq!(got.unwrap().weak.len(), 1),
            }
        }
    }

    /// A Codex file can have another id than its name says. When there is no time to look, only a
    /// rule about copies leaves out the conversations of Codex, and the answer says so.
    #[test]
    fn a_late_look_at_the_copies_costs_only_codex_and_says_so() {
        const OTHER: &str = "00000000-aaaa-4bbb-8ccc-000000000002";
        let both = [format!("claude:{SESSION}"), format!("codex:{SESSION}")];
        let [claude_only, none] = [&both[..1], &[]];
        // Whether there is a rule, the seconds after the limit, the name of the Codex file and what it
        // says, the sources that are asked, what is found and whether the answer names Codex.
        let cases = [
            (true, 0, SESSION, "a lantern", vec![], &both[..], false),
            (true, 1, SESSION, "a lantern", vec![], claude_only, true),
            (false, 1, SESSION, "a lantern", vec![], &both[..], false),
            // The answer does not tell whether there was a result.
            (true, 1, SESSION, "wool", vec![], claude_only, true),
            (true, 1, SESSION, "a lantern", vec!["codex".to_owned()], none, true),
            (true, 1, SESSION, "a lantern", vec!["claude".to_owned()], claude_only, false),
            // Without an id in the name of the file that is searched, another file can still have two.
            (true, 1, "mine", "a lantern", vec![], claude_only, true),
        ];
        type Case<'a> = (bool, u64, &'a str, &'a str, Vec<String>, &'a [String], bool);
        let ask = |case: Case| {
            let (has_rule, after, name, said, sources, found, is_told) = case;
            let home = tempfile::tempdir().unwrap();
            claude(home.path(), SESSION, "a lantern");
            let files = [(".codex/sessions/2030/01/02", name, said), ("archive", OTHER, "wool")];
            for (folder, id, said) in files {
                let file = home.path().join(folder).join(format!("rollout-{id}.jsonl"));
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                let first = json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w/open"}});
                let content = json!([{"type": "input_text", "text": said}]);
                let said = json!({"type": "message", "role": "user", "content": content});
                let said = json!({"type": "response_item", "payload": said});
                std::fs::write(file, format!("{first}\n{said}\n")).unwrap();
            }
            let mut settings: Settings =
                toml::from_str("[[archives]]\npath = \"~/archive\"\nsource = \"codex\"\n").unwrap();
            settings.serve.subagents = !has_rule;
            let env = crate::context::Env { home: home.path().into(), ..Default::default() };
            let policy = Policy::new(&settings.serve, &env).unwrap();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
            let ctx = Ctx::new(env, Some(end));
            let (tell, in_time) = std::sync::mpsc::channel();
            let wait = move || {
                tell.send(std::time::Instant::now() < end).unwrap();
                let until = end + std::time::Duration::from_secs(after);
                std::thread::sleep(until.saturating_duration_since(std::time::Instant::now()));
            };
            WRITE.set(Some((COPIES, Box::new(wait))));
            let queries = vec!["lantern".into()];
            let request = SearchRequest { queries, sources, archived: Archived::Exclude, ..SearchRequest::default() };
            let answer = Engine { settings: &settings, policy: &policy, ctx: &ctx }.search(&request).unwrap();
            let is_slow = after == 0 && end.elapsed() >= std::time::Duration::from_secs(1);
            if !in_time.try_recv().expect("the end of the first search was reached") || is_slow {
                return false;
            }
            let mut names: Vec<String> = answer.conversations.iter().map(|c| c.reference.clone()).collect();
            names.sort();
            let case = format!("{has_rule}, {after}, {name}, {said}, {:?}", request.sources);
            assert_eq!(names, found, "{case}");
            assert!(answer.searched.incomplete || !has_rule, "{case}");
            let told: Vec<&str> =
                answer.searched.warnings.iter().filter(|w| w.message == LATE_COPIES).map(|w| &*w.source).collect();
            assert_eq!(told, if is_told { vec!["codex"] } else { vec![] }, "{case}");
            true
        };
        // On a busy computer, the time can be over too early.
        let run = &|case: Case| assert!((0..20).any(|_| ask(case.clone())), "it was always too slow");
        std::thread::scope(|scope| cases.into_iter().for_each(|case| _ = scope.spawn(move || run(case))));
    }

    /// Sessions that were opened and never used are normal. With four times as many conversations and
    /// as many such files, names are compared about four times as often, and not sixteen times.
    #[test]
    fn files_without_a_message_are_not_compared_with_each_conversation() {
        let id = |n: usize| format!("{n:08x}-aaaa-4bbb-8ccc-{n:012x}");
        // A name of Gemini CLI has only the start of the id.
        let place = |tool: &str, folder: &str, id: &str| match tool {
            "claude" => format!("{}/{id}.jsonl", if folder.is_empty() { ".claude/projects/p" } else { folder }),
            _ => format!(
                "{folder}{}/p/chats/session-2030-01-02T10-00-{}.json",
                if folder.is_empty() { ".gemini/tmp" } else { "" },
                &id[..8]
            ),
        };
        let steps = |tool: &str, (has_folder, has_list): (bool, bool), many: usize| {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().canonicalize().unwrap();
            let put = |file: String, text: String| {
                std::fs::create_dir_all(home.join(&file).parent().unwrap()).unwrap();
                std::fs::write(home.join(file), text).unwrap();
            };
            std::fs::create_dir(home.join("open")).unwrap();
            put("list.toml".into(), "[[terms]]\nwords = [\"juniper\"]\n".into());
            for folder in [".gemini/tmp/p", "attic/p"] {
                put(format!("{folder}/.project_root"), home.join("open").display().to_string());
            }
            let time = "2030-01-02T10:00:00.000Z";
            let talk = |id: &str, is_empty: bool| match tool {
                "claude" if is_empty => json!({"type": "file-history-snapshot", "messageId": id, "snapshot": {}}),
                "claude" => json!({"type": "user", "cwd": home.join("open"), "timestamp": time, "sessionId": id,
                    "message": {"role": "user", "content": "a lantern"}}),
                _ => {
                    let said = json!([{"id": "m", "timestamp": time, "type": "user", "content": "a lantern"}]);
                    json!({"sessionId": id, "projectHash": "p", "startTime": time, "lastUpdated": time,
                        "messages": if is_empty { json!([]) } else { said }})
                }
            };
            for n in 0..many {
                put(place(tool, "", &id(n)), format!("{}\n", talk(&id(n), false)));
                // One half of them is left out by the request.
                let folder = if n % 2 == 0 { "" } else { "attic" };
                put(place(tool, folder, &id(many + n)), format!("{}\n", talk(&id(many + n), true)));
            }
            let mut settings: Settings =
                toml::from_str(&format!("[[archives]]\npath = \"~/attic\"\nsource = \"{tool}\"\n")).unwrap();
            settings.search.threads = 1;
            if has_folder {
                settings.serve.only_under = vec![home.join("open").display().to_string()];
            }
            if has_list {
                settings.serve.exclude_file = home.join("list.toml").display().to_string();
            }
            let env = crate::context::Env { home: home.clone(), ..Default::default() };
            let policy = Policy::new(&settings.serve, &env).unwrap();
            [true, false].map(|is_search| {
                let ctx = Ctx::new(env.clone(), None);
                let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
                sources::ALIKE.set(0);
                if is_search {
                    let queries = vec!["lantern".into()];
                    let request = SearchRequest { queries, archived: Archived::Exclude, ..SearchRequest::default() };
                    assert!(!engine.search(&request).unwrap().conversations.is_empty(), "{tool}");
                } else {
                    let ask = json!({"ref": format!("{tool}:{}", id(1))});
                    engine.show(&serde_json::from_value(ask).unwrap()).map_err(|e| e.message).unwrap();
                }
                sources::ALIKE.get()
            })
        };
        for tool in ["claude", "gemini"] {
            for rules in [(true, false), (false, true), (true, true)] {
                let (few, many) = (steps(tool, rules, 50), steps(tool, rules, 200));
                for (what, few, many) in [("search", few[0], many[0]), ("show", few[1], many[1])] {
                    assert!(few > 0 && many <= 6 * few, "{tool}, {what}, {rules:?}: {few} steps, then {many}");
                }
            }
        }
    }

    type Heard = Arc<Mutex<Vec<(PathBuf, Ask)>>>;

    /// Notes what each reading asks for.
    struct Listens(Box<dyn sources::Adapter>, Heard);

    /// The sources of this home, where the readings of one of them are noted.
    fn listening(settings: &Settings, env: &crate::context::Env, id: &str) -> (Vec<Configured>, Heard) {
        let mut all = sources::configured(settings, env);
        let heard: Arc<Mutex<Vec<_>>> = Arc::default();
        let at = all.iter_mut().find(|s| s.adapter.id() == id).unwrap();
        let own = std::mem::replace(&mut at.adapter, sources::builtin().remove(0));
        at.adapter = Box::new(Listens(own, heard.clone()));
        (all, heard)
    }

    impl sources::Adapter for Listens {
        fn id(&self) -> &str {
            self.0.id()
        }
        fn label(&self) -> &str {
            self.0.label()
        }
        fn default_roots(&self, env: &crate::context::Env) -> Vec<std::path::PathBuf> {
            self.0.default_roots(env)
        }
        fn files(&self) -> Vec<String> {
            self.0.files()
        }
        fn is_one_file(&self) -> bool {
            self.0.is_one_file()
        }
        fn shows_all_text(&self) -> bool {
            self.0.shows_all_text()
        }
        fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
            self.1.lock().unwrap().push((unit.path.clone(), ask.clone()));
            self.0.read(unit, ask, ctx, sink);
        }
    }

    /// The setting is about memory. What was read once can then be used for something else,
    /// whatever it is set to.
    #[test]
    fn the_first_search_asks_for_the_same_text_whatever_is_kept() {
        let home = tempfile::tempdir().unwrap();
        for i in 0..4 {
            claude(home.path(), &format!("s{i}"), &"a lantern ".repeat(60_000));
        }
        let env = crate::context::Env { home: home.path().into(), ..Default::default() };
        let request = SearchRequest { queries: vec!["lantern".into()], is_own: true, ..SearchRequest::default() };
        for keep_mb in [0, 1, 32] {
            let mut settings = Settings::default();
            settings.loose.keep_mb = keep_mb;
            let (all, heard) = listening(&settings, &env, "claude");
            let (policy, ctx) = (Policy::default(), Ctx::new(env.clone(), None));
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let matcher = Matcher::new(&request).unwrap();
            let found =
                engine.search_with(&request, &matcher, &all, Extra::default(), &Kept::new(engine.links())).unwrap();
            assert_eq!(found.answer.conversations.len(), 4);
            let heard: Vec<_> = heard.lock().unwrap().iter().map(|(_, a)| (a.hidden, a.calls_only)).collect();
            assert_eq!(heard, [(true, true); 4], "keep_mb = {keep_mb}");
        }
    }

    /// Two databases of T3 Code. In each one, a person and a subagent say another word for it. The
    /// person says it as often as wanted.
    fn two_databases(home: &Path, times: [usize; 2]) -> crate::context::Env {
        for (folder, times) in [".t3", "two"].into_iter().zip(times) {
            let ids = ["main", "agent", "other"].map(|name| format!("{folder}-{name}"));
            let text = "la factura del puerto ".repeat(times);
            let db = t3(home, folder, &[[&ids[0], &text], [&ids[1], "the bill is late"], [&ids[2], "a lantern"]]);
            let agent = json!({"lineage": {"relationshipToParent": "subagent", "parentThreadId": ids[2]}});
            let sql = "update orchestration_v2_projection_threads set payload_json = ?2 where thread_id = ?1";
            assert_eq!(db.execute(sql, [&ids[1], &agent.to_string()]).unwrap(), 1);
        }
        let mut env = crate::context::Env { home: home.into(), ..Default::default() };
        env.vars.insert("T3CODE_HOME".into(), home.join("two").display().to_string());
        env
    }

    /// The second search reads only what the first one left out: the subagents. All databases
    /// together have one limit, and one that is too large for it is read again as a whole.
    #[test]
    fn a_database_is_read_once_for_both_searches() {
        // Whether subagents are asked for, and whether nothing else is.
        let (whole, wider, rest) = ((false, false), (true, false), (true, true));
        let (once, again) = (vec![whole, rest], vec![whole, wider]);
        // About 1.3 MB.
        const LARGE: usize = 60_000;
        for times in [[1, 9], [LARGE, 1], [1, LARGE], [LARGE, LARGE]] {
            let home = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(home.path()).unwrap();
            let env = two_databases(home.path(), times);
            let request = SearchRequest { queries: vec!["invoice".into()], is_own: true, ..SearchRequest::default() };
            let mut answers = vec![];
            for (below, keep_database_mb) in [(3, 256), (3, 2), (3, 1), (3, 0), (0, 256)] {
                let mut settings = Settings::default();
                (settings.loose.below, settings.loose.keep_database_mb) = (below, keep_database_mb);
                // With more threads, it can be either of two databases that has no space.
                settings.search.threads = 1;
                let (all, heard) = listening(&settings, &env, "t3code");
                let (policy, ctx) = (Policy::default(), Ctx::new(env.clone(), None));
                let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
                let answer = engine.search_unchecked(&request, &Matcher::new(&request).unwrap(), &all).unwrap();
                let heard = heard.lock().unwrap();
                let asked = |folder: &str| -> Vec<_> {
                    // The parent of a subagent is looked up by its id.
                    let of = heard.iter().filter(|(path, a)| path.starts_with(root.join(folder)) && a.id.is_none());
                    of.map(|(_, a)| (a.subagents, a.only_subagents)).collect()
                };
                let (mut got, mb) = ([asked(".t3"), asked("two")], keep_database_mb);
                let mut wanted = times.map(|n| if mb == 0 || mb == 1 && n == LARGE { &again } else { &once }.clone());
                if below == 0 {
                    wanted = [vec![whole], vec![whole]];
                } else if mb == 2 && times == [LARGE, LARGE] {
                    wanted = [once.clone(), again.clone()];
                    got.sort_by_key(|asked| *asked == again);
                }
                assert_eq!(got, wanted, "{times:?}, below = {below}, keep_database_mb = {mb}");
                assert_eq!(answer.weak.len(), if below == 0 { 0 } else { 4 });
                answers.push(answer.weak);
            }
            assert!(answers[..4].iter().all(|a| *a == answers[0]), "{times:?}");
        }
    }

    /// A database that turns out to be too large leaves its space to the next one.
    #[test]
    fn a_database_that_does_not_fit_takes_no_space() {
        let kept = Kept::new(Links { all: HashMap::new(), is_known: true, lost: Lost::default() });
        let half = || {
            let mut c = Conversation::new("t3code", "a");
            let text = "x".repeat(600 << 10);
            let (key, role) = ("m".into(), Role::User);
            c.messages.push(Message { key, role, text, time: None, hidden: false, output: false, sidechain: false });
            c
        };
        let (mut large, mut small) = (Database::default(), Database::default());
        for wanted in [1, 0, 0] {
            kept.hold(&mut large, Mark::default(), half(), 1);
            assert_eq!(large.all.len(), wanted);
        }
        kept.hold(&mut small, Mark::default(), half(), 1);
        assert_eq!(small.all.len(), 1);
    }

    /// With too many excerpts, a search runs once more with fewer wordings.
    #[test]
    fn a_search_that_runs_once_more_reads_no_database_again() {
        let home = tempfile::tempdir().unwrap();
        let env = two_databases(home.path(), [1, 1]);
        std::fs::remove_dir_all(home.path().join("two")).unwrap();
        let request = SearchRequest { queries: vec!["factura".into()], ..SearchRequest::default() };
        let settings = Settings::default();
        let (all, heard) = listening(&settings, &env, "t3code");
        let (policy, ctx) = (Policy::default(), Ctx::new(env.clone(), None));
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let (matcher, kept) = (Matcher::new(&request).unwrap(), Kept::new(engine.links()));
        let ask = || engine.search_with(&request, &matcher, &all, Extra::default(), &kept).unwrap().answer;
        let first = format!("{:?}", ask().conversations);
        assert!(first.contains(".t3-main"), "{first}");
        assert_eq!(format!("{:?}", ask().conversations), first);
        assert_eq!(heard.lock().unwrap().len(), 1);
    }

    /// The answer when another program writes before the last check.
    fn answer(home: &Path, ask: serde_json::Value, write: impl FnOnce() + 'static) -> crate::protocol::Response {
        answer_at(0, home, ask, write).expect("there was no last check")
    }

    /// The same when it writes before this reading of the last check. `None` when there are
    /// fewer.
    fn answer_at(
        reading: usize,
        home: &Path,
        ask: serde_json::Value,
        write: impl FnOnce() + 'static,
    ) -> Option<crate::protocol::Response> {
        answer_with(|_| (), reading, home, ask, write)
    }

    /// The same with other settings.
    fn answer_with(
        change: impl FnOnce(&mut Settings),
        reading: usize,
        home: &Path,
        ask: serde_json::Value,
        write: impl FnOnce() + 'static,
    ) -> Option<crate::protocol::Response> {
        let mut settings = Settings::default();
        settings.search.threads = 1;
        let list = home.join("list.toml");
        std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        settings.serve.exclude_file = list.display().to_string();
        let second = home.join("second");
        let more = crate::config::Source {
            enabled: true,
            roots: second.exists().then(|| second.display().to_string()).into_iter().collect(),
            ..Default::default()
        };
        settings.sources.insert("t3code".into(), more);
        let roots = ["crush-1", "crush-2"].map(|f| home.join(f)).into_iter().filter(|f| f.exists());
        let roots: Vec<_> = roots.map(|f| f.display().to_string()).collect();
        if !roots.is_empty() {
            settings
                .sources
                .insert("crush".into(), crate::config::Source { enabled: true, roots, ..Default::default() });
        }
        settings.serve.hidden = false;
        change(&mut settings);
        let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        WRITE.set(Some((reading, Box::new(write))));
        check_logs();
        let answer = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
        check_logs();
        WRITE.take().is_none().then_some(answer)
    }

    fn texts(answer: crate::protocol::Response) -> Vec<String> {
        let all = answer.search.unwrap().conversations;
        all.into_iter().map(|f| f.hits[0].text.clone()).collect()
    }

    #[test]
    fn a_database_that_is_gone_later_in_a_request_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".t3");
        let settings = Settings::default();
        let env = crate::context::Env { home: dir.path().to_owned(), ..Default::default() };
        let all = sources::configured(&settings, &env);
        let source = all.iter().find(|s| s.adapter.id() == "t3code").unwrap();
        let looks = |ctx: &Ctx| {
            let quiet = ctx.quiet(None);
            let units = source.units(&quiet, &mut HashSet::new()).len();
            (units, quiet.lost().sources.contains("t3code"))
        };
        for gone in ["userdata/statev2.sqlite", "userdata", ""] {
            std::fs::create_dir_all(root.join("userdata")).unwrap();
            let ctx = Ctx::new(env.clone(), None);
            assert_eq!(looks(&ctx), (0, false));
            std::fs::write(root.join("userdata/statev2.sqlite"), "").unwrap();
            assert_eq!(looks(&ctx), (1, false));
            std::fs::rename(root.join(gone), dir.path().join("away")).unwrap();
            assert_eq!(looks(&ctx), (0, true), "{gone}");
            // Another request has not seen it.
            assert_eq!(looks(&Ctx::new(env.clone(), None)), (0, false), "{gone}");
            let away = dir.path().join("away");
            let _ = if away.is_dir() { std::fs::remove_dir_all(&away) } else { std::fs::remove_file(&away) };
        }
    }

    #[test]
    fn the_last_check_finds_a_thread_with_the_same_id_in_its_own_database() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        t3(home, ".t3", &[["root", "a lantern one"]]);
        let second = t3(home, "second", &[["root", "a lantern two and more words"]]);
        let ask = json!({"version": 1, "search": {"queries": ["lantern"]}});
        let got = texts(answer(home, ask, move || say(&second, "root", "a lantern three and more words")));
        assert_eq!(got, ["a lantern one", "a lantern three and more words"]);
    }

    fn claude(home: &Path, session: &str, text: &str) {
        let path = home.join(".claude/projects/p").join(session).with_extension("jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let said = json!({"type": "user", "cwd": "/w/open", "timestamp": "2030-01-02T10:00:00.000Z",
            "sessionId": session, "message": {"role": "user", "content": text}});
        std::fs::write(path, format!("{said}\n")).unwrap();
    }

    /// Two databases have the same id, and both threads ran one session. This is one record,
    /// with the text of the better one. Here the other one becomes better, as it also happens
    /// by the order of the threads when both are equally good.
    #[test]
    fn a_record_of_two_threads_with_one_session_is_found_when_the_other_one_is_better() {
        let long =
            &*format!("a lantern{}", " with many more words after it, so that it counts for less".repeat(6)).leak();
        for is_first in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let first = t3(home, ".t3", &[["root", "a lantern one"]]);
            let second = t3(home, "second", &[["root", "a lantern two and more words"]]);
            claude(home, SESSION, &format!("{long}, in the session"));
            let (db, now) = if is_first { (first, "a lantern two and more words") } else { (second, "a lantern one") };
            let ask = json!({"version": 1, "search": {"queries": ["lantern"]}});
            assert_eq!(texts(answer(home, ask, move || say(&db, "root", long))), [now]);
        }
    }

    /// Nothing joins them, so an edit in one of them does not lose it or show the other one twice.
    #[test]
    fn two_threads_with_the_same_id_and_no_common_session_stay_two() {
        let edited = &*format!("a lantern three{}", " and even some more words".repeat(6)).leak();
        for is_first in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let first = t3(home, ".t3", &[["root", "a lantern one"]]);
            let second = t3(home, "second", &[["root", "a lantern two and more"]]);
            let (db, other) = if is_first { (first, "a lantern two and more") } else { (second, "a lantern one") };
            let ask = json!({"version": 1, "search": {"queries": ["lantern"]}});
            assert_eq!(texts(answer(home, ask, move || say(&db, "root", edited))), [other, edited]);
        }
    }

    /// The edit puts the other fork first, and only one of them is in the answer.
    #[test]
    fn an_edited_fork_is_found_again_behind_another_one() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let db = t3(home, ".t3", &[["root", "a lantern one"], ["fork", "a lantern two and more words"]]);
        let sql = "update orchestration_v2_projection_threads set payload_json = ?1 where thread_id = 'fork'";
        db.execute(sql, [json!({"forkedFrom": {"threadId": "root"}}).to_string()]).unwrap();
        let long = "a lantern three with many more words after it, so that it counts for less";
        let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 1}});
        assert_eq!(texts(answer(home, ask, move || say(&db, "root", long))), [long]);
    }

    #[test]
    fn a_record_is_found_again_only_by_a_name_that_joined_it() {
        let with = |file: &str, mark: &str, also: &[&str]| Found {
            file: file.into(),
            mark: mark.into(),
            ..found("t3code:t0", also, 0.5)
        };
        let old = with("/a", "1", &["opencode:s0"]);
        let get = |all: &[Found]| again(all, &old).map(|new| new.mark.clone());
        assert_eq!(get(&[with("/b", "2", &["opencode:s0"])]).as_deref(), Some("2"));
        assert_eq!(get(&[with("/b", "2", &["opencode:s1"])]), None);
        assert_eq!(get(&[with("/b", "2", &[])]), None);
        // Its own file goes first.
        assert_eq!(get(&[with("/b", "2", &["opencode:s0"]), with("/a", "3", &[])]).as_deref(), Some("3"));
    }

    /// Without a list, a rule can depend on the record of T3 Code. That record changes after it
    /// was read, and then a new turn comes into the session.
    #[test]
    fn a_turn_after_a_change_in_t3_code_is_never_shown_without_a_list() {
        const THREADS: &str = "orchestration_v2_projection_threads";
        type Rule = fn(&mut crate::config::Serve);
        let rules: [(&str, Rule); 4] = [
            ("archive", |s| s.archive = false),
            ("subagents", |s| s.subagents = false),
            ("hidden", |s| s.hidden = false),
            ("under", |s| s.only_under = vec!["~/open".into()]),
        ];
        let changes = [
            ("archive", format!("update {THREADS} set archived_at = '2030-01-02'")),
            (
                "subagents",
                format!(
                    "update {THREADS} set payload_json = '{{\"lineage\":{{\"parentThreadId\":\"x\",\"relationshipToParent\":\"subagent\"}}}}'"
                ),
            ),
            ("hidden", String::new()),
            ("under", String::new()),
        ];
        let mut wrong = Vec::new();
        for ((rule, set), (_, change)) in rules.iter().zip(&changes) {
            for (is_new_link, is_show) in [(false, false), (false, true), (true, false), (true, true)] {
                let mut readings = 0;
                loop {
                    let home = tempfile::tempdir().unwrap();
                    let home = home.path();
                    let open = home.join("open").canonicalize().unwrap_or_else(|_| {
                        std::fs::create_dir(home.join("open")).unwrap();
                        home.join("open").canonicalize().unwrap()
                    });
                    let db = t3(home, ".t3", &[["root", "a lantern"]]);
                    db.execute("update projection_projects set workspace_root = ?1", [open.to_str().unwrap()]).unwrap();
                    let links = "orchestration_v2_projection_provider_threads";
                    if is_new_link {
                        db.execute_batch(&format!("create table kept as select * from {links}; delete from {links}"))
                            .unwrap();
                        db.execute_batch(change).unwrap();
                    }
                    let line = |text: &str| {
                        let said = json!({"type": "user", "cwd": open, "timestamp": "2030-01-02T10:00:01.000Z",
                            "sessionId": SESSION, "message": {"role": "user", "content": text}});
                        format!("{said}\n")
                    };
                    let file = home.join(".claude/projects/p").join(SESSION).with_extension("jsonl");
                    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                    std::fs::write(&file, line("a lantern")).unwrap();
                    let (late, change, rule) = (line("late lantern"), change.clone(), *rule);
                    let write = move || {
                        if is_new_link {
                            db.execute_batch(&format!("insert into {links} select * from kept")).unwrap();
                        } else {
                            db.execute_batch(&change).unwrap();
                        }
                        if rule == "hidden" || rule == "under" {
                            inject(&db, "late lantern");
                        }
                        let mut old = std::fs::read_to_string(&file).unwrap();
                        old.push_str(&late);
                        std::fs::write(&file, old).unwrap();
                    };
                    let ask = if is_show {
                        json!({"version": 1, "show": {"ref": format!("claude:{SESSION}"), "after": 9}})
                    } else {
                        json!({"version": 1, "search": {"queries": ["lantern"], "sources": ["claude"], "hits": 9}})
                    };
                    let mut settings = Settings::default();
                    settings.search.threads = 1;
                    set(&mut settings.serve);
                    let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                    let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                    let ask = ask.to_string();
                    WRITE.set(Some((readings, Box::new(write))));
                    let answer = crate::serve::answer(ask.as_bytes(), &settings, &options, env);
                    if WRITE.take().is_some() {
                        assert!(format!("{answer:?}").contains("a lantern"), "{rule}: {answer:?}");
                        break;
                    }
                    if format!("{answer:?}").contains("late lantern") {
                        wrong.push(format!("{rule}, new link: {is_new_link}, show: {is_show}, reading {readings}"));
                    }
                    readings += 1;
                }
                assert!(readings >= 2, "{rule}: {readings}");
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The search reads a thread and its messages one after the other, on another thread.
    #[test]
    fn the_late_look_knows_a_thread_that_changed_or_cannot_be_read() {
        const SET: &str = "update orchestration_v2_projection_threads set";
        let inner = format!("claude:{SESSION}");
        let subagent = json!({"lineage": {"relationshipToParent": "subagent"}});
        for (change, [thread, session, other]) in [
            (String::new(), [true, true, true]),
            (format!("{SET} archived_at = '2030-01-02'"), [false, false, true]),
            (format!("{SET} payload_json = '{subagent}'"), [false, false, true]),
            (format!("{SET} deleted_at = '2030-01-02'"), [false, false, true]),
            ("drop table orchestration_v2_projection_threads".into(), [false, false, true]),
        ] {
            let home = tempfile::tempdir().unwrap();
            let db = t3(home.path(), ".t3", &[["root", "a lantern"]]);
            let mut settings = Settings::default();
            (settings.serve.archive, settings.serve.subagents) = (false, false);
            let env = crate::context::Env { home: home.path().to_owned(), ..Default::default() };
            let policy = Policy::new(&settings.serve, &env).unwrap();
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let early = engine.links();
            assert!(early.is_known && early.all.contains_key(&inner));
            db.execute_batch(&change).unwrap();
            let names = ["t3code:root", &inner, "claude:other"];
            let late = engine.late(&names.map(str::to_owned).into(), &early);
            let file = home.path().canonicalize().unwrap().join(".t3/userdata/statev2.sqlite");
            let allowed = names.map(|name| late.allows(&policy, (name, &file), &[], &early));
            assert_eq!(allowed, [thread, session, other], "{change}");
        }
    }

    /// A database that stays damaged must not hide conversations without a word, and the
    /// words must not tell whether something matched.
    #[test]
    fn a_late_look_that_fails_says_so_whatever_matched() {
        let ask = |word: &str, sources: &[&str], reading: usize, change: &'static str, seconds: u64| {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "a lantern"]]);
            let file = home.join(".claude/projects/p").join(SESSION).with_extension("jsonl");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let said = |id: &str, text: &str| {
                json!({"type": "user", "timestamp": "2030-01-02T10:00:01.000Z", "sessionId": id,
                    "message": {"role": "user", "content": text}})
                .to_string()
            };
            std::fs::write(&file, said(SESSION, "a lantern")).unwrap();
            let own = SESSION.replace("001", "777");
            std::fs::write(file.with_file_name(&own).with_extension("jsonl"), said(&own, "a kettle")).unwrap();
            let write = move || {
                db.execute_batch(change).unwrap();
                if seconds == 1 {
                    std::thread::sleep(std::time::Duration::from_millis(1100));
                }
            };
            let mut settings = Settings::default();
            settings.search.threads = 1;
            settings.serve.archive = false;
            let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
            let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
            let ask = json!({"version": 1, "search": {"queries": [word], "sources": sources, "seconds": seconds}});
            WRITE.set(Some((reading, Box::new(write))));
            let start = std::time::Instant::now();
            let answer = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
            if WRITE.take().is_some() {
                assert!(start.elapsed().as_secs() >= seconds, "there was no such reading");
                return None;
            }
            let found = answer.search.unwrap();
            let names: Vec<String> = found.conversations.into_iter().map(|f| f.reference).collect();
            let warnings: Vec<String> = found.searched.warnings.into_iter().map(|w| w.message).collect();
            Some((names, warnings, found.searched.incomplete))
        };
        // On a busy computer, one second can be over before this reading.
        let ask = |word: &str, sources: &[&str], reading: usize, change: &'static str, seconds: u64| {
            let mut tries = (0..20).filter_map(|_| ask(word, sources, reading, change, seconds));
            tries.next().expect("the time was always over before")
        };
        // The first reading of the links does not need this column.
        const DAMAGE: &str = "alter table orchestration_v2_projection_messages rename column created_at to other";
        let kettle = format!("claude:{}", SESSION.replace("001", "777"));
        let lantern = format!("claude:{SESSION}");
        for reading in [0, 1] {
            for (word, names) in [("lantern", vec![]), ("kettle", vec![kettle.clone()]), ("nothing", vec![])] {
                let answer = ask(word, &["claude"], reading, DAMAGE, 60);
                assert_eq!(answer, (names, vec![UNCHECKED.to_owned()], false), "{word}, {reading}");
            }
        }
        assert_eq!(ask("lantern", &["claude"], 1, "", 60), (vec![lantern], vec![], false));
        for word in ["lantern", "nothing"] {
            assert_eq!(ask(word, &["claude"], 1, "", 1), (vec![], vec![], true), "{word}");
        }

        let home = tempfile::tempdir().unwrap();
        t3(home.path(), ".t3", &[["root", "a lantern"]]).execute_batch(DAMAGE).unwrap();
        let ctx = Ctx::new(crate::context::Env { home: home.path().to_owned(), ..Default::default() }, None);
        Engine { settings: &Settings::default(), policy: &Policy::default(), ctx: &ctx }.inventory();
        let named = |w: &Warning| w.example.as_deref().is_some_and(|path| path.ends_with("statev2.sqlite"));
        assert!(ctx.warnings().iter().any(named), "`threadgrep sources` names the file");
    }

    /// Without a list. The answer when another program writes before this reading.
    fn plain(home: &Path, set: impl Fn(&mut Settings), search: serde_json::Value, write: Write) -> SearchAnswer {
        let mut settings = Settings::default();
        settings.search.threads = 1;
        set(&mut settings);
        let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        WRITE.set(Some((1, write)));
        let ask = json!({"version": 1, "search": search}).to_string();
        let answer = crate::serve::answer(ask.as_bytes(), &settings, &options, env);
        let is_unused = WRITE.take().is_some();
        let found = answer.search.unwrap_or_else(|| panic!("{:?}", answer.error));
        assert!(!is_unused, "there was no late look");
        found
    }

    fn names(answer: &SearchAnswer) -> Vec<&str> {
        answer.conversations.iter().map(|f| f.reference.as_str()).collect()
    }

    fn session(home: &Path, place: &str, id: &str, text: &str) {
        let file = home.join(place).join(id).with_extension("jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let said = json!({"type": "user", "timestamp": "2030-01-02T10:00:01.000Z", "sessionId": id,
            "message": {"role": "user", "content": text}});
        std::fs::write(file, said.to_string()).unwrap();
    }

    /// Two databases can have a thread with the same id. Each one is archived by itself, and
    /// for the other rules both must pass, also when one of them changes during the request.
    #[test]
    fn the_late_look_judges_a_thread_by_its_own_database() {
        const SET: &str = "update orchestration_v2_projection_threads set";
        let subagent = json!({"lineage": {"relationshipToParent": "subagent"}});
        type Rule = fn(&mut Settings, &Path);
        let cases: [(String, Rule); 3] = [
            (format!("{SET} archived_at = '2030-01-02'"), |s, _| s.serve.archive = false),
            (format!("{SET} payload_json = '{subagent}'"), |s, _| s.serve.subagents = false),
            ("update projection_projects set workspace_root = '/w/shut'".into(), |s, home| {
                s.serve.only_under = vec![home.join("open").display().to_string()]
            }),
        ];
        for (what, rule) in &cases {
            let change = what;
            for (limit, is_late) in [(1, false), (9, false), (9, true)] {
                let home = tempfile::tempdir().unwrap();
                let home = &home.path().canonicalize().unwrap();
                std::fs::create_dir(home.join("open")).unwrap();
                let sql = format!("update projection_projects set workspace_root = '{}'", home.join("open").display());
                t3(home, "one", &[["root", "a lantern in one"]]).execute_batch(&sql).unwrap();
                let two = t3(home, "two", &[["root", "a lantern in two"]]);
                two.execute_batch(&if is_late { sql } else { format!("{sql};{change}") }).unwrap();
                let change = change.clone();
                let write = move || {
                    if is_late {
                        two.execute_batch(&change).unwrap();
                    }
                };
                let roots = ["one", "two"].map(|r| home.join(r).display().to_string());
                let set = |s: &mut Settings| {
                    rule(s, home);
                    s.sources.entry("t3code".into()).or_default().roots = roots.to_vec();
                };
                let ask = json!({"queries": ["lantern"], "limit": limit});
                let found = plain(home, set, ask, Box::new(write));
                // When all is hidden from the start, the answer says so. Later it has counted some.
                let warnings: Vec<_> = found.searched.warnings.iter().map(|w| w.message.as_str()).collect();
                let none_left: &[&str] = if what.contains("archived_at") || is_late { &[] } else { &[NONE_LEFT] };
                assert_eq!(warnings, none_left, "{what}, {limit}, {is_late}");
                if !what.contains("archived_at") {
                    assert_eq!(names(&found), [""; 0], "{what}, {limit}, {is_late}");
                    continue;
                }
                let names = names(&found);
                // A thread that was still there at the start gives the other one a longer name.
                assert!(names.len() == 1 && names[0].starts_with("t3code:root"), "{names:?}, {limit}, {is_late}");
                assert_eq!(found.conversations[0].hits[0].text, "a lantern in one");
            }
        }
    }

    #[test]
    fn the_next_conversation_takes_the_place_of_one_that_the_late_look_refuses() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let texts = ["lantern lantern lantern", "lantern lantern", "a lantern", "one lantern of many other words"];
        let ids = ["a", "b", "c", "d"];
        let threads: Vec<[&str; 2]> = ids.into_iter().zip(texts).map(|(id, text)| [id, text]).collect();
        let ask = json!({"queries": ["lantern"], "limit": 2});
        let set = |s: &mut Settings| s.serve.archive = false;
        let db = t3(home, ".t3", &threads);
        let found = plain(home, set, ask.clone(), Box::new(|| ()));
        let before: Vec<String> = names(&found).into_iter().map(str::to_owned).collect();
        assert_eq!(before.len(), 2);
        let gone = before.iter().map(|name| format!("'{}'", &name[7..])).collect::<Vec<_>>().join(", ");
        let sql = format!(
            "update orchestration_v2_projection_threads set archived_at = '2030-01-02' where thread_id in ({gone})"
        );
        let found = plain(home, set, ask, Box::new(move || db.execute_batch(&sql).unwrap()));
        let after = names(&found);
        assert!(after.len() == 2 && !after.iter().any(|name| before.iter().any(|b| b == name)), "{before:?} {after:?}");
    }

    /// Nobody asked about this text, so nothing in the answer may come from the damage.
    #[test]
    fn a_damaged_answer_of_an_agent_does_not_change_the_late_look() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let db = t3(home, ".t3", &[["root", "a lantern"]]);
        let long = json!({"text": "7".repeat(30_000)}).to_string();
        let sql = "insert into orchestration_v2_projection_messages values('m', 'root', 'assistant', '2030-01-02', ?1)";
        db.execute(sql, [&long]).unwrap();
        drop(db);
        let path = home.join(".t3/userdata/statev2.sqlite");
        let mut bytes = std::fs::read(&path).unwrap();
        let page = bytes.chunks_mut(4096).find(|page| page[4..].iter().all(|b| *b == b'7')).unwrap();
        page[..4].fill(0xff);
        std::fs::write(&path, bytes).unwrap();
        session(home, ".claude/projects/p", SESSION, "a lantern");
        let set = |s: &mut Settings| s.serve.archive = false;
        let ask = |word: &str| {
            let ask = json!({"queries": [word], "sources": ["claude"]});
            let found = plain(home, set, ask, Box::new(|| ()));
            (found.conversations.len(), found.searched.warnings.len())
        };
        assert_eq!([ask("lantern").0, ask("nothing").0], [1, 0]);
        assert_eq!(ask("lantern").1, ask("nothing").1);
    }

    /// A row that gets damaged after the first reading hides its session too.
    #[test]
    fn a_link_that_is_damaged_later_in_a_request_hides() {
        let damages = [
            "",
            "update LINKS set payload_json = '{bad'",
            "drop table LINKS",
            "alter table LINKS rename column driver to other",
        ];
        for ((rule, set), damage) in LATE_RULES.into_iter().flat_map(|rule| damages.map(|damage| (rule, damage))) {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "a lantern"]]);
            session(home, ".claude/projects/p", SESSION, "a lantern");
            let sql = damage.replace("LINKS", LINKS);
            let write = move || db.execute_batch(&sql).unwrap();
            let ask = json!({"queries": ["lantern"], "sources": ["claude"]});
            let found = plain(home, set, ask, Box::new(write));
            assert_eq!(names(&found).len(), usize::from(damage.is_empty()), "{rule}: {damage}");
        }
    }

    const THREADS: &str = "orchestration_v2_projection_threads";
    const LINKS: &str = "orchestration_v2_projection_provider_threads";
    type Rule = fn(&mut Settings);
    /// Each rule that asks T3 Code once more, and how it is called.
    const LATE_RULES: [(&str, Rule); 3] = [
        ("archive", |s| s.serve.archive = false),
        ("subagents", |s| s.serve.subagents = false),
        ("hidden", |s| s.serve.hidden = false),
    ];

    fn serve_with(home: &Path, set: impl Fn(&mut Settings), ask: serde_json::Value) -> crate::protocol::Response {
        let mut settings = Settings::default();
        settings.search.threads = 1;
        set(&mut settings);
        let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        let mut ask = ask;
        ask["version"] = json!(1);
        crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env)
    }

    /// The last look reads the links and what they lead to. A thread that is archived before it
    /// must not be missed because its row, or that of its link, gets damaged between the two. And
    /// what happens after that moment counts from the next request on.
    #[test]
    fn the_last_look_at_t3_code_sees_one_moment() {
        in_wal_mode(|| {
            let subagent = json!({"lineage": {"relationshipToParent": "subagent"}});
            let archive = format!("update {THREADS} set archived_at = '2030-01-02';");
            let hides = [archive.clone(), format!("update {THREADS} set payload_json = '{subagent}';")];
            let damages = [
                format!("update {THREADS} set payload_json = '{{bad';"),
                format!("update {LINKS} set payload_json = '{{bad';"),
                format!("update {LINKS} set payload_json = null;"),
                format!("update {LINKS} set driver = cast(driver as blob);"),
                format!("update {LINKS} set thread_id = cast(thread_id as blob);"),
            ];
            let native = |id: serde_json::Value| {
                let link = json!({"nativeThreadRef": {"nativeId": id}});
                format!("update {LINKS} set payload_json = '{link}';")
            };
            let moved = format!(
                "insert into {THREADS} values('next', 'p', 'cart', null, null, '{{}}');
                 update {LINKS} set thread_id = 'next';"
            );
            // What T3 Code writes in normal use, and whether the conversation still has a link then.
            let normal = [
                (native(json!("another")), false),
                (native(json!(null)), false),
                (format!("update {THREADS} set deleted_at = '2030-01-02';"), false),
                (moved.clone(), true),
            ];
            let mut wrong = Vec::new();
            for ((rule, set), hide) in LATE_RULES.into_iter().zip(&hides) {
                let none = String::new();
                let mut cases = vec![(none.clone(), none.clone(), true)];
                cases.extend([(hide.clone(), none.clone(), false), (none.clone(), hide.clone(), true)]);
                cases.push((format!("{moved}{hide}"), none.clone(), false));
                for damage in &damages {
                    cases.extend([
                        (hide.clone(), damage.clone(), false),
                        (damage.clone(), none.clone(), false),
                        (format!("{hide}{damage}"), none.clone(), false),
                        (none.clone(), format!("{hide}{damage}"), true),
                    ]);
                }
                for (write, has_link) in &normal {
                    // Without its link, nobody knows whether a person used it.
                    cases.push((write.clone(), none.clone(), *has_link || rule != "subagents"));
                    cases.push((none.clone(), write.clone(), true));
                }
                for ((before, between, is_visible), is_show) in
                    cases.into_iter().flat_map(|case| [(case.clone(), false), (case, true)])
                {
                    let home = tempfile::tempdir().unwrap();
                    let home = home.path();
                    let db = t3(home, ".t3", &[["root", "a lantern"]]);
                    session(home, ".claude/projects/p", SESSION, "a lantern");
                    let (first, second) = (before.clone(), between.clone());
                    let write = move || {
                        db.execute_batch(&first).unwrap();
                        let write = move || db.execute_batch(&second).unwrap();
                        WRITE.set(Some((BETWEEN, Box::new(write))));
                    };
                    WRITE.set(Some((1, Box::new(write))));
                    let name = format!("claude:{SESSION}");
                    let ask = if is_show {
                        json!({"show": {"ref": name}})
                    } else {
                        json!({"search": {"queries": ["lantern"], "sources": ["claude"]}})
                    };
                    let said = serve_with(home, set, ask);
                    assert!(WRITE.take().is_none(), "there was no last look: {said:?}");
                    let is_shown =
                        said.show.is_some() || said.search.is_some_and(|s| names(&s).contains(&name.as_str()));
                    if is_shown != is_visible {
                        wrong.push(format!("{rule}, show: {is_show}, before: {before} between: {between} {is_shown}"));
                    }
                }
            }
            assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        });
    }

    /// A new link, and a later step that fails: a missing column, an error, or another database.
    /// What was known by then still hides, and the answer does not tell it.
    #[test]
    fn the_last_look_keeps_what_it_found_when_it_fails() {
        let other = SESSION.replace("001", "777");
        let link = json!({"nativeThreadRef": {"nativeId": SESSION}});
        let runs = format!(
            "insert into {LINKS} values('root', 'claudeAgent', '{link}');
             update {THREADS} set archived_at = '2030-01-02';"
        );
        let fails = [
            format!("alter table {THREADS} rename column title to other;"),
            "drop table projection_projects;
             create view projection_projects as select project_id, workspace_root from nowhere;"
                .into(),
        ];
        // What was found, and whether each of the two conversations is still visible.
        let all_found = [
            (String::new(), [true, true]),
            (runs.clone(), [false, true]),
            (format!("{runs} update {THREADS} set payload_json = '{{bad';"), [false, true]),
            (format!("insert into {LINKS} values('root', 'claudeAgent', '{{bad');"), [false, false]),
        ];
        let mut wrong = Vec::new();
        for (rule, set) in LATE_RULES {
            // The database that fails, and the one where something was found.
            for (failed, known) in [("one", "one"), ("one", "two"), ("two", "one")] {
                for (fail, (found, visible)) in fails.iter().flat_map(|fail| all_found.iter().map(move |f| (fail, f))) {
                    let ask = |ask: serde_json::Value| {
                        let home = tempfile::tempdir().unwrap();
                        let home = home.path();
                        let roots: BTreeSet<&str> = [failed, known].into();
                        let mut dbs: HashMap<&str, Connection> =
                            roots.iter().map(|root| (*root, t3(home, root, &[["root", "wool"]]))).collect();
                        dbs.values().for_each(|db| db.execute_batch(&format!("delete from {LINKS}")).unwrap());
                        session(home, ".claude/projects/p", SESSION, "a lantern");
                        session(home, ".claude/projects/p", &other, "a kettle");
                        let (found, fail) = (found.clone(), fail.clone());
                        let write = move || {
                            dbs[known].execute_batch(&found).unwrap();
                            dbs.remove(failed).unwrap().execute_batch(&fail).unwrap();
                        };
                        WRITE.set(Some((1, Box::new(write))));
                        let set = |s: &mut Settings| {
                            set(s);
                            s.sources.entry("t3code".into()).or_default().roots =
                                roots.iter().map(|root| home.join(root).display().to_string()).collect();
                        };
                        let said = serve_with(home, set, ask);
                        assert!(WRITE.take().is_none(), "there was no last look: {said:?}");
                        said
                    };
                    let place = format!("{rule}, {failed} fails with {fail} and {known} has {found}");
                    let search = |word: &str| {
                        let found = ask(json!({"search": {"queries": [word], "sources": ["claude"]}})).search.unwrap();
                        let told: Vec<_> =
                            found.searched.warnings.iter().map(|w| (w.count, w.message.clone())).collect();
                        assert_eq!(told, [(1, UNCHECKED.to_owned())], "{place}, {word}");
                        !found.conversations.is_empty()
                    };
                    let show = |name: &str| {
                        let said = ask(json!({"show": {"ref": format!("claude:{name}")}}));
                        let failure = said.error.map(|e| (e.code, e.message));
                        assert!(failure.is_none() || failure == Some((Code::Broken, UNCHECKED.to_owned())), "{place}");
                        said.show.is_some()
                    };
                    assert_eq!([search("nothing"), show("nobody")], [false, false], "{place}");
                    let got = [[search("lantern"), search("kettle")], [show(SESSION), show(&other)]];
                    if got != [*visible, *visible] {
                        wrong.push(format!("{place}: {got:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// What T3 Code runs is missing then, also when nothing about it changed: nobody knows whether
    /// it did.
    #[test]
    fn a_last_look_that_fails_at_any_step_leaves_out_what_has_a_link() {
        struct End;
        impl Drop for End {
            fn drop(&mut self) {
                STEPS.set(None);
            }
        }
        let _end = End;
        let id = |i: usize| SESSION.replace("001", &format!("{i:03}"));
        let names_of = |all: &[usize]| all.iter().map(|i| format!("claude:{}", id(*i))).collect::<BTreeSet<_>>();
        let threads: Vec<String> = (1..=12).map(|i| format!("root-{i}")).collect();
        let threads: Vec<[&str; 2]> = threads.iter().map(|id| [id.as_str(), "wool"]).collect();
        let old: Vec<usize> = (1..=12).collect();
        // The new link is the first one that is read. The damage is looked for before that.
        let link = json!({"nativeThreadRef": {"nativeId": id(500)}});
        let takes = format!(
            "insert into {THREADS} values('new', 'p', 'cart', '2030-01-02', null, '{{}}');
             insert into {LINKS}(rowid, thread_id, driver, payload_json) values(-1, 'new', 'claudeAgent', '{link}');"
        );
        for (rule, set) in LATE_RULES {
            for steps in 0..99 {
                let home = tempfile::tempdir().unwrap();
                let home = home.path();
                let db = t3(home, ".t3", &threads);
                for i in old.iter().copied().chain([500, 777]) {
                    session(home, ".claude/projects/p", &id(i), "a lantern");
                }
                let takes = takes.clone();
                let write = move || {
                    db.execute_batch(&takes).unwrap();
                    STEPS.set(Some(steps));
                };
                let ask = json!({"queries": ["lantern"], "sources": ["claude"], "limit": 50});
                let found = plain(home, set, ask, Box::new(write));
                STEPS.set(None);
                let shown: BTreeSet<String> = names(&found).into_iter().map(str::to_owned).collect();
                let told: Vec<_> = found.searched.warnings.iter().map(|w| w.message.as_str()).collect();
                if told.is_empty() {
                    let new: &[usize] = if rule == "archive" { &[] } else { &[500] };
                    assert_eq!(shown, names_of(&[&old[..], &[777], new].concat()), "{rule}: nothing failed");
                    assert!(steps > 2 * old.len(), "{rule}: only {steps} steps");
                    break;
                }
                assert!(told == [UNCHECKED] && steps < 98, "{rule}, {steps}: {told:?}");
                // Before the first link is read, nobody knows of the new one.
                let new: &[usize] = if steps < 2 { &[500] } else { &[] };
                assert_eq!(shown, names_of(&[&[777], new].concat()), "{rule}, {steps}");
            }
        }
    }

    /// When a result is left out, the next one takes its place, and the look that failed is not
    /// repeated. What it knew counts for that one too.
    #[test]
    fn a_last_look_that_fails_counts_for_the_next_results_too() {
        let ids = [SESSION.to_owned(), SESSION.replace("001", "002"), SESSION.replace("001", "003")];
        for (rule, set) in LATE_RULES {
            for (failed, known) in [("one", "two"), ("two", "one")] {
                // The first two get a link to an archived thread.
                for is_linked in [true, false] {
                    let home = tempfile::tempdir().unwrap();
                    let home = home.path();
                    let [broken, good] =
                        [failed, known].map(|root| t3(home, root, &[["root", "wool"], ["next", "wool"]]));
                    for db in [&broken, &good] {
                        db.execute_batch(&format!("delete from {LINKS}")).unwrap();
                    }
                    ids.iter().for_each(|id| session(home, ".claude/projects/p", id, "a lantern"));
                    let takes = ["root", "next"].iter().zip(&ids).map(|(thread, id)| {
                        let link = json!({"nativeThreadRef": {"nativeId": id}});
                        format!("insert into {LINKS} values('{thread}', 'claudeAgent', '{link}');")
                    });
                    let takes = takes.collect::<String>() + &format!("update {THREADS} set archived_at = '2030-01-02'");
                    let write = move || {
                        if is_linked {
                            good.execute_batch(&takes).unwrap();
                        }
                        broken.execute_batch(&format!("alter table {THREADS} rename column title to other")).unwrap();
                    };
                    let set = |s: &mut Settings| {
                        set(s);
                        let roots = ["one", "two"].map(|root| home.join(root).display().to_string());
                        s.sources.entry("t3code".into()).or_default().roots = roots.to_vec();
                    };
                    let ask = json!({"queries": ["lantern"], "sources": ["claude"], "limit": 1});
                    let found = plain(home, set, ask, Box::new(write));
                    let first = if is_linked { &ids[2] } else { &ids[0] };
                    assert_eq!(names(&found), [format!("claude:{first}")], "{rule}, {failed} fails");
                    let told: Vec<_> = found.searched.warnings.iter().map(|w| w.message.as_str()).collect();
                    assert_eq!(told, [UNCHECKED], "{rule}, {failed} fails");
                }
            }
        }
    }

    /// The last look is not whole then, so nobody knows whether the conversation may be shown.
    #[test]
    fn show_says_when_the_time_ends_during_the_last_look() {
        let ask = |set: Rule, name: &str, sql: &str| {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "wool"]]);
            session(home, ".claude/projects/p", SESSION, "a lantern");
            session(home, ".claude/projects/p", &SESSION.replace("001", "777"), "a kettle");
            let sql = sql.to_owned();
            let write = move || {
                db.execute_batch(&sql).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(1100));
            };
            WRITE.set(Some((1, Box::new(write))));
            let limit = |s: &mut Settings| {
                set(s);
                s.serve.max_seconds = 1;
            };
            let said = serve_with(home, limit, json!({"show": {"ref": name}}));
            assert!(WRITE.take().is_none(), "there was no last look: {said:?}");
            assert!(said.show.is_none(), "{name}: {said:?}");
            said.error.map(|e| (e.code, e.message))
        };
        let archive = format!("update {THREADS} set archived_at = '2030-01-02'");
        let id = |number: &str| format!("claude:{}", SESSION.replace("001", number));
        std::thread::scope(|scope| {
            for (rule, set) in LATE_RULES {
                for (name, sql) in [(id("001"), ""), (id("001"), &archive), (id("777"), ""), (id("999"), "")] {
                    let ask = &ask;
                    scope.spawn(move || {
                        assert_eq!(
                            ask(set, &name, sql),
                            Some((Code::Broken, LATE.to_owned())),
                            "{rule}, {name}, {sql}"
                        );
                    });
                }
            }
        });
    }

    /// A database without a log is read again when it changes meanwhile. Only the last reading
    /// counts, or all of them when that one failed.
    #[test]
    fn a_last_look_that_is_repeated_counts_the_last_answer() {
        let link = json!({"nativeThreadRef": {"nativeId": SESSION}});
        let damaged = format!(
            "insert into {LINKS} values('root', 'claudeAgent', '{link}');
             update {THREADS} set archived_at = '2030-01-02', payload_json = '{{bad';"
        );
        let fail = format!("alter table {THREADS} rename column title to other;");
        let works = format!("alter table {THREADS} rename column other to title;");
        let repair = format!("update {THREADS} set archived_at = null, payload_json = '{{}}';");
        let gone = format!("{repair} delete from {LINKS};");
        for (first, second, is_visible, is_told) in [
            (format!("{damaged}{fail}"), format!("{repair}{works}"), true, false),
            (damaged.clone(), repair.clone(), true, false),
            (damaged.clone(), format!("{gone}{fail}"), false, true),
            (String::new(), format!("{damaged}{fail}"), false, true),
        ] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let path = home.join(".t3/userdata/statev2.sqlite");
            let db = t3(home, ".t3", &[["root", "wool"]]);
            db.execute_batch(&format!("delete from {LINKS}; pragma journal_mode = wal;")).unwrap();
            drop(db);
            session(home, ".claude/projects/p", SESSION, "a lantern");
            let place = format!("{first} and then {second}");
            let write = move || {
                Connection::open(&path).unwrap().execute_batch(&first).unwrap();
                assert!(!path.with_extension("sqlite-wal").exists(), "the control: it is read without a lock");
                let write = move || Connection::open(&path).unwrap().execute_batch(&second).unwrap();
                WRITE.set(Some((BETWEEN, Box::new(write))));
            };
            let ask = json!({"queries": ["lantern"], "sources": ["claude"]});
            let found = plain(home, |s| s.serve.archive = false, ask, Box::new(write));
            assert_eq!(
                [!names(&found).is_empty(), !found.searched.warnings.is_empty()],
                [is_visible, is_told],
                "{place}"
            );
        }
    }

    /// The warning must be the same whether something matched or not, and whether it is hidden.
    #[test]
    fn damage_during_a_request_is_told_whatever_was_found() {
        let id = |number: &str| SESSION.replace("001", number);
        let name = |number: &str| format!("claude:{}", id(number));
        let damage = format!("update {THREADS} set payload_json = '{{bad' where thread_id = 'root'");
        let ask = |set: Option<Rule>, reading: usize, sql: &str, ask: &serde_json::Value| {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "wool"], ["old", "wool"]]);
            db.execute_batch(&format!("update {THREADS} set archived_at = '2030-01-02' where thread_id = 'old'"))
                .unwrap();
            for (number, text) in [("001", "a lantern"), ("002", "a hidden carrot"), ("777", "a kettle")] {
                session(home, ".claude/projects/p", &id(number), text);
            }
            let sql = sql.to_owned();
            WRITE.set(Some((reading, Box::new(move || db.execute_batch(&sql).unwrap()))));
            let said = match set {
                Some(set) => serve_with(home, set, ask.clone()),
                // As the command of a person on this computer.
                None => {
                    let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                    let ctx = Ctx::new(env, None);
                    let engine = Engine { settings: &Settings::default(), policy: &Policy::default(), ctx: &ctx };
                    let said = if ask["show"].is_null() {
                        engine.search(&serde_json::from_value(ask["search"].clone()).unwrap()).map(Ok)
                    } else {
                        engine.show(&serde_json::from_value(ask["show"].clone()).unwrap()).map(Err)
                    };
                    let mut all = crate::protocol::Response::new();
                    match said {
                        Ok(Ok(found)) => all.search = Some(found),
                        Ok(Err(shown)) => all.show = Some(shown),
                        Err(why) => all.error = Some(why),
                    }
                    all
                }
            };
            assert!(WRITE.take().is_none(), "nothing was written: {said:?}");
            said
        };
        let search = |word: &str| json!({"search": {"queries": [word], "sources": ["claude"]}});
        let show = |name: &str| json!({"show": {"ref": name}});
        let found = |said: crate::protocol::Response| {
            let found = said.search.unwrap();
            let told: Vec<String> =
                found.searched.warnings.iter().map(|w| format!("{} {}", w.count, w.message)).collect();
            (names(&found).into_iter().map(str::to_owned).collect::<Vec<_>>(), told)
        };
        for (rule, set) in LATE_RULES {
            let hidden = if rule == "archive" { vec![] } else { vec![name("002")] };
            for (word, before, after) in [
                ("lantern", vec![name("001")], vec![]),
                ("carrot", hidden.clone(), hidden),
                ("kettle", vec![name("777")], vec![name("777")]),
                ("nothing", vec![], vec![]),
            ] {
                assert_eq!(found(ask(Some(set), 1, "", &search(word))), (before, vec![]), "{rule}, {word}");
                for reading in [0, 1] {
                    let told = vec![format!("1 {UNCHECKED}")];
                    let got = found(ask(Some(set), reading, &damage, &search(word)));
                    assert_eq!(got, (after.clone(), told), "{rule}, {word}, {reading}");
                }
            }
            let failure =
                |sql: &str, name: &str| ask(Some(set), 0, sql, &show(name)).error.map(|e| (e.code, e.message));
            let missing = failure("", "claude:nobody");
            assert_eq!(missing, Some((Code::NotFound, NOT_FOR_YOU.to_owned())));
            assert_eq!([failure("", &name("001")), failure(&damage, &name("777"))], [None, None], "{rule}");
            for name in [name("001"), "claude:nobody".into(), "t3code:nobody".into(), "qwen:nobody".into()] {
                assert_eq!(failure(&damage, &name), Some((Code::Broken, UNCHECKED.to_owned())), "{rule}, {name}");
            }
        }
        // Without a rule nothing is left out, so there is nothing to say.
        assert_eq!(found(ask(None, 0, &damage, &search("lantern"))), (vec![name("001")], vec![]));
        assert_eq!(found(ask(None, 0, &damage, &search("nothing"))), (vec![], vec![]));
        assert!(ask(None, 0, &damage, &show(&name("001"))).show.is_some());
    }

    /// A hidden thread can take over a conversation in the same moment in which its own row or the
    /// new link gets damaged. Nobody has checked the two together then.
    #[test]
    fn a_damaged_thread_that_takes_over_a_conversation_hides_it() {
        const THREADS: &str = "orchestration_v2_projection_threads";
        const LINKS: &str = "orchestration_v2_projection_provider_threads";
        let other = SESSION.replace("001", "777");
        let damages = [
            String::new(),
            format!("update {THREADS} set payload_json = '{{bad'"),
            format!("alter table {THREADS} rename column payload_json to other"),
            format!("update {LINKS} set driver = cast(driver as blob)"),
            format!("update {LINKS} set thread_id = cast(thread_id as blob)"),
            format!("update {LINKS} set payload_json = '{{bad'"),
            format!("drop table {LINKS}"),
            format!("alter table {LINKS} rename column driver to other"),
            format!("drop table {THREADS}"),
            format!("drop table {LINKS}; drop table {THREADS}"),
        ];
        let writes = std::iter::once(None).chain(damages.into_iter().map(Some));
        let mut wrong = Vec::new();
        for write in writes {
            for ask in [
                json!({"version": 1, "search": {"queries": ["lantern"]}}),
                json!({"version": 1, "show": {"ref": format!("claude:{SESSION}")}}),
            ] {
                let home = tempfile::tempdir().unwrap();
                let home = home.path();
                let db = t3(home, ".t3", &[["root", "wool"]]);
                db.execute_batch(&format!("delete from {LINKS}")).unwrap();
                session(home, ".claude/projects/p", SESSION, "a lantern");
                session(home, ".claude/projects/p", &other, "a lantern alone");
                let link = json!({"nativeThreadRef": {"nativeId": SESSION}});
                let sql = write.as_ref().map(|damage| {
                    format!(
                        "update {THREADS} set title = 'Juniper Bay';
                         insert into {LINKS} values('root', 'claudeAgent', '{link}');
                         {damage};"
                    )
                });
                let said = answer(home, ask.clone(), move || sql.iter().for_each(|sql| db.execute_batch(sql).unwrap()));
                let shown = match &said.search {
                    Some(found) => names(found),
                    None => said.show.iter().map(|c| c.reference.as_str()).collect(),
                };
                let is_shown = shown.contains(&format!("claude:{SESSION}").as_str());
                if is_shown != write.is_none() {
                    wrong.push(format!("{write:?} {ask}: {shown:?}"));
                }
                // The other one stays, or the answer says why nothing can be checked.
                let is_told = format!("{said:?}").contains(UNCHECKED);
                let has_other = shown.contains(&format!("claude:{other}").as_str());
                assert!(said.show.is_some() || said.error.is_some() || has_other || is_told, "{write:?}: {said:?}");
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Another version of T3 Code can keep its links somewhere else. Then nobody knows which
    /// conversations its threads run. The answer says why, whatever matches.
    #[test]
    fn threads_without_a_table_of_links_hide_all_that_they_can_run() {
        let list: (&str, Rule) = ("list", |_| ());
        let damages = ["", "drop table LINKS"].map(str::to_owned).into_iter().chain(
            ["thread_id", "driver", "payload_json"].map(|c| format!("alter table LINKS rename column {c} to other")),
        );
        for damage in damages {
            for (rule, set) in LATE_RULES.into_iter().chain([list]) {
                let home = tempfile::tempdir().unwrap();
                let home = home.path();
                let db = t3(home, ".t3", &[["root", "a lantern"]]);
                db.execute_batch(&damage.replace("LINKS", LINKS)).unwrap();
                claude(home, SESSION, "a lantern");
                // T3 Code does not run this tool.
                let said = json!({"type": "user", "cwd": "/w/open", "sessionId": "alone",
                    "message": {"role": "user", "parts": [{"text": "a lantern"}]}});
                let file = home.join(".qwen/projects/p/chats/alone.jsonl");
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, said.to_string()).unwrap();
                std::fs::write(home.join("list.toml"), "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
                let ask = |ask: serde_json::Value| {
                    let set = |s: &mut Settings| {
                        s.serve.exclude_file =
                            if rule == "list" { home.join("list.toml").display().to_string() } else { String::new() };
                        set(s);
                    };
                    serve_with(home, set, ask)
                };
                let case = format!("{rule}: {damage}");
                let [found, none] =
                    ["lantern", "nothing"].map(|word| ask(json!({"search": {"queries": [word]}})).search.unwrap());
                let is_there = |name: &str| {
                    found.conversations.iter().any(|f| f.reference == name || f.also.iter().any(|n| n == name))
                };
                assert!(is_there("qwen:alone"), "{case}: {found:?}");
                for name in ["t3code:root", &format!("claude:{SESSION}")] {
                    assert_eq!(is_there(name), damage.is_empty(), "{case}: {found:?}");
                    assert_eq!(ask(json!({"show": {"ref": name}})).show.is_some(), damage.is_empty(), "{case}");
                }
                let told = |found: &SearchAnswer| {
                    found.searched.warnings.iter().map(|w| w.message.clone()).collect::<Vec<_>>()
                };
                let told_why = told(&found).iter().filter(|why| *why == UNKNOWN_LINKS).count();
                assert_eq!(told_why, usize::from(!damage.is_empty()), "{case}: {found:?}");
                assert_eq!(told(&found), told(&none), "{case}");
            }
        }
    }

    /// When it starts for the first time, T3 Code copies its old database, and makes the new tables
    /// after that. This is no damage, and the answer says already that it does not know the layout.
    #[test]
    fn a_database_without_threads_and_links_hides_no_session() {
        for (rule, set) in LATE_RULES {
            let home = tempfile::tempdir().unwrap();
            let db = t3(home.path(), ".t3", &[["root", "a lantern"]]);
            db.execute_batch(&format!("drop table {LINKS}; drop table {THREADS}")).unwrap();
            claude(home.path(), SESSION, "a lantern");
            let found = serve_with(home.path(), set, json!({"search": {"queries": ["lantern"]}})).search.unwrap();
            assert_eq!(names(&found), [format!("claude:{SESSION}")], "{rule}");
            assert!(!format!("{found:?}").contains(UNKNOWN_LINKS), "{rule}: {found:?}");
        }
    }

    /// What was damaged all the time hides what it can be about, and nothing more.
    #[test]
    fn damage_from_before_the_request_is_not_new_at_its_end() {
        const THREADS: &str = "orchestration_v2_projection_threads";
        const LINKS: &str = "orchestration_v2_projection_provider_threads";
        for damage in [
            String::new(),
            format!("update {THREADS} set payload_json = '{{bad'"),
            format!("update {THREADS} set thread_id = cast(thread_id as blob)"),
            format!("update {LINKS} set driver = cast(driver as blob)"),
            format!("update {LINKS} set thread_id = cast(thread_id as blob)"),
            format!("update {LINKS} set payload_json = '{{bad'"),
        ] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "a lantern"]]);
            db.execute_batch(&damage).unwrap();
            session(home, ".claude/projects/p", SESSION, "a lantern");
            // T3 Code does not run this tool.
            let said = json!({"type": "user", "sessionId": "alone", "message": {"role": "user", "parts": [{"text": "a lantern"}]}});
            let file = home.join(".qwen/projects/p/chats/alone.jsonl");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, said.to_string()).unwrap();
            let ask = json!({"version": 1, "search": {"queries": ["lantern"]}});
            let found = answer(home, ask, || ()).search.unwrap();
            let is_there = |name: &str| names(&found).contains(&name);
            assert!(is_there("qwen:alone"), "{damage}: {found:?}");
            assert_eq!(is_there(&format!("claude:{SESSION}")), damage.is_empty(), "{damage}");
            let ask = json!({"version": 1, "show": {"ref": "qwen:alone"}});
            assert!(answer(home, ask, || ()).show.is_some(), "{damage}");
        }
    }

    /// A tool call is read only for a conversation that matches. A warning about it would tell
    /// that something hidden is there.
    #[test]
    fn damage_that_only_a_match_shows_gives_no_warning() {
        for (record, shown) in [(r#"{"output": "wool"}"#, 1), (r#"{"output": "wo"#, 0)] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "a lantern"], ["other", "a cart"]]);
            db.execute_batch(
                "create table orchestration_v2_projection_tool_calls(id text primary key, thread_id text, payload_json text)",
            )
            .unwrap();
            db.execute("insert into orchestration_v2_projection_tool_calls values('c', 'root', ?1)", [record]).unwrap();
            let [there, nowhere] = ["lantern", "nothing"].map(|word| {
                let ask = json!({"version": 1, "search": {"queries": [word]}});
                let found = answer(home, ask, || ()).search.unwrap();
                let told: Vec<_> = found.searched.warnings.iter().map(|w| (w.message.clone(), w.count)).collect();
                (names(&found).len(), told)
            });
            assert_eq!((there.0, nowhere.0), (shown, 0), "{record}");
            assert_eq!(there.1, nowhere.1, "{record}");
        }
    }

    /// The first reading fails on the title of this thread, and the late one does not need it.
    #[test]
    fn a_late_reading_of_the_links_that_works_is_used() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let db = t3(home, ".t3", &[["root", "a lantern"]]);
        db.execute_batch(
            "update orchestration_v2_projection_threads set archived_at = '2030-01-02';
             insert into orchestration_v2_projection_threads(thread_id, project_id, title, payload_json)
               values('other', 'p', x'ff', '{}');
             insert into orchestration_v2_projection_provider_threads
               values('other', 'claudeAgent', '{\"nativeThreadRef\": {\"nativeId\": \"any\"}}');",
        )
        .unwrap();
        let own = SESSION.replace("001", "777");
        session(home, ".claude/projects/p", SESSION, "a lantern");
        session(home, ".claude/projects/p", &own, "a lantern alone");
        for (word, all) in [("lantern", vec![format!("claude:{own}")]), ("nothing", vec![])] {
            let ask = json!({"queries": [word], "sources": ["claude"]});
            let found = plain(home, |s| s.serve.archive = false, ask, Box::new(|| ()));
            assert_eq!(names(&found), all);
            let told: Vec<u64> =
                found.searched.warnings.iter().filter(|w| w.message == UNCHECKED).map(|w| w.count).collect();
            assert_eq!(told, [1], "{word}");
        }
    }

    /// Nobody knows then which sessions T3 Code runs, so each one that it can run is left out.
    #[test]
    fn links_that_can_never_be_read_hide_what_t3_code_can_run() {
        for is_damaged in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "a lantern"]]);
            db.execute_batch("update orchestration_v2_projection_threads set archived_at = '2030-01-02'").unwrap();
            if is_damaged {
                let sql =
                    "insert into orchestration_v2_projection_provider_threads values('other', cast(x'ff' as text), ?1)";
                db.execute(sql, [json!({"nativeThreadRef": {"nativeId": "any"}}).to_string()]).unwrap();
            }
            session(home, ".claude/projects/p", SESSION, "a lantern");
            session(home, ".claude/projects/p", &SESSION.replace("001", "777"), "a lantern alone");
            let said = json!({"type": "user", "sessionId": "alone", "message": {"role": "user", "parts": [{"text": "a lantern"}]}});
            let file = home.join(".qwen/projects/p/chats/alone.jsonl");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, said.to_string()).unwrap();
            let rules: [fn(&mut Settings); 4] = [
                |s| s.serve.archive = false,
                |s| s.serve.subagents = false,
                |s| s.serve.hidden = false,
                |s| s.serve.only_under = vec!["/".into()],
            ];
            for rule in rules {
                for (word, sources) in [("lantern", &["claude"][..]), ("nothing", &["claude"]), ("lantern", &[])] {
                    let ask = json!({"queries": [word], "sources": sources, "limit": 1});
                    let found = plain(home, rule, ask, Box::new(|| ()));
                    let has_claude = names(&found).iter().any(|name| name.starts_with("claude:"));
                    let told = found.searched.warnings.iter().filter(|w| w.message == UNCHECKED);
                    // The count must not tell how much matched.
                    assert_eq!(told.map(|w| w.count).sum::<u64>(), u64::from(is_damaged), "{word}");
                    assert!(!(is_damaged && has_claude), "{:?}", names(&found));
                }
            }
            let ask = json!({"queries": ["lantern"], "limit": 9});
            let found = plain(home, |s| s.serve.archive = false, ask, Box::new(|| ()));
            let own = format!("claude:{}", SESSION.replace("001", "777"));
            let all = names(&found);
            assert_eq!(all.contains(&own.as_str()), !is_damaged, "{all:?}");
            assert!(!all.contains(&format!("claude:{SESSION}").as_str()), "{all:?}");
            assert!(all.iter().any(|name| name.starts_with("qwen:")), "T3 Code cannot run it: {all:?}");
        }
    }

    /// A caller stops looking after "nothing found", so a last look that fails never says that.
    /// It fails for each name and word in the same way, or it would tell that something is there.
    #[test]
    fn a_last_look_that_fails_never_looks_like_nothing_found() {
        // It belongs to no conversation here, so only a look at all links meets it.
        let native = json!({"nativeThreadRef": {"nativeId": "any"}});
        let bad = format!(
            "insert into orchestration_v2_projection_provider_threads values('other', cast(x'ff' as text), '{native}')"
        );
        let hidden = SESSION.replace("001", "002");
        let refs =
            [format!("claude:{SESSION}"), "t3code:root".into(), format!("claude:{hidden}"), "claude:none".into()];
        let mut asks: Vec<_> = refs.iter().map(|r| json!({"version": 1, "show": {"ref": r}})).collect();
        asks.extend(["lantern", "nothing"].map(|word| json!({"version": 1, "search": {"queries": [word]}})));
        for is_guarded in [false, true] {
            for ask in &asks {
                let mut fails = 0;
                for reading in 0.. {
                    let home = tempfile::tempdir().unwrap();
                    let home = home.path();
                    let db = t3(home, ".t3", &[["root", "a lantern"], ["shut", "a lantern in Juniper Bay"]]);
                    let sql =
                        "update orchestration_v2_projection_threads set archived_at = '2030' where thread_id = 'shut'";
                    db.execute_batch(sql).unwrap();
                    session(home, ".claude/projects/p", SESSION, "a lantern");
                    session(home, ".claude/projects/p", &hidden, "a lantern");
                    let mut settings = Settings::default();
                    settings.search.threads = 1;
                    settings.serve.archive = false;
                    if is_guarded {
                        let list = home.join("list.toml");
                        std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
                        settings.serve.exclude_file = list.display().to_string();
                    }
                    let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                    let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                    let bad = bad.clone();
                    WRITE.set(Some((reading, Box::new(move || db.execute_batch(&bad).unwrap()))));
                    let answer = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
                    if WRITE.take().is_some() {
                        break;
                    }
                    let told = answer.search.iter().flat_map(|s| &s.searched.warnings).any(|w| w.message == UNCHECKED)
                        || answer.error.as_ref().is_some_and(|e| e.code == Code::Broken && e.message == UNCHECKED);
                    assert!(told, "{ask}, {is_guarded}, {reading}: {answer:?}");
                    assert!(!format!("{answer:?}").contains("a lantern"), "{ask}, {is_guarded}, {reading}");
                    fails += 1;
                }
                assert!(fails > 0, "{ask}, {is_guarded}: there was no last look");
            }
        }
    }

    /// The look that failed counts, also when the next one works.
    #[test]
    fn a_last_look_of_show_that_fails_once_is_no_missing_conversation() {
        for is_guarded in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "a lantern"]]);
            session(home, ".claude/projects/p", SESSION, "a lantern");
            let mut settings = Settings::default();
            settings.search.threads = 1;
            settings.serve.archive = false;
            settings.serve.hide_parents = is_guarded;
            let ask = json!({"version": 1, "show": {"ref": format!("claude:{SESSION}")}}).to_string();
            let mut told = Vec::new();
            let second = Connection::open(db.path().unwrap()).unwrap();
            for reading in 0.. {
                let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                let native = json!({"nativeThreadRef": {"nativeId": "any"}});
                let bad = format!(
                    "insert into orchestration_v2_projection_provider_threads values('other', cast(x'ff' as text), '{native}')"
                );
                let db = Connection::open(db.path().unwrap()).unwrap();
                let write = move || {
                    db.execute_batch(&bad).unwrap();
                    let gone = "delete from orchestration_v2_projection_provider_threads where thread_id = 'other'";
                    WRITE.set(Some((0, Box::new(move || db.execute_batch(gone).unwrap()))));
                };
                WRITE.set(Some((reading, Box::new(write))));
                let answer = crate::serve::answer(ask.as_bytes(), &settings, &options, env);
                let unused = WRITE.take();
                let gone = "delete from orchestration_v2_projection_provider_threads where thread_id = 'other'";
                if second.execute(gone, []).unwrap() == 0 && unused.is_some() {
                    break;
                }
                assert!(answer.error.as_ref().is_none_or(|e| e.code != Code::NotFound), "{reading}: {answer:?}");
                told.push(answer.error.is_some_and(|e| e.message == UNCHECKED));
            }
            assert!(told.contains(&true), "{is_guarded}: {told:?}");
        }
    }

    /// Only the look at the end may fail for a hidden conversation, as for a name that is not
    /// there. Any other error tells that it is there.
    #[test]
    fn a_look_that_fails_once_does_not_tell_a_hidden_conversation_from_none() {
        let name = |n: usize| format!("claude:{}", SESSION.replace("001", &format!("{n:03}")));
        // One may be shown. The next ones are hidden: by the text of a thread, by their own text,
        // and because their thread was archived. Nothing has the last name.
        for (has_list, names) in [
            (true, vec![name(1), name(2), name(7), name(3), name(9)]),
            (false, vec![name(1), name(3), "t3code:shut".into(), name(9)]),
        ] {
            let said = names.iter().map(|name| {
                let mut said = Vec::new();
                for reading in 0.. {
                    let home = tempfile::tempdir().unwrap();
                    let home = home.path();
                    let db = t3(home, ".t3", &[["root", "wool"], ["word", "wool from Juniper Bay"], ["shut", "wool"]]);
                    db.execute_batch("update orchestration_v2_projection_threads set archived_at = '2030' where thread_id = 'shut'").unwrap();
                    for (n, text) in [(1, "a lantern"), (2, "a lantern"), (3, "a lantern"), (7, "a lantern in Juniper Bay")] {
                        claude(home, &SESSION.replace("001", &format!("{n:03}")), text);
                    }
                    let native = json!({"nativeThreadRef": {"nativeId": "any"}});
                    let bad = format!(
                        "insert into orchestration_v2_projection_provider_threads values('other', cast(x'ff' as text), '{native}')"
                    );
                    let was_reached = std::rc::Rc::new(std::cell::Cell::new(false));
                    let reached = was_reached.clone();
                    let write = move || {
                        reached.set(true);
                        db.execute_batch(&bad).unwrap();
                        let gone = "delete from orchestration_v2_projection_provider_threads where thread_id = 'other'";
                        WRITE.set(Some((0, Box::new(move || db.execute_batch(gone).unwrap()))));
                    };
                    let mut settings = Settings::default();
                    settings.search.threads = 1;
                    settings.serve.archive = false;
                    if has_list {
                        let list = home.join("list.toml");
                        std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
                        settings.serve.exclude_file = list.display().to_string();
                    }
                    let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                    let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                    let ask = json!({"version": 1, "show": {"ref": name}}).to_string();
                    WRITE.set(Some((reading, Box::new(write))));
                    let answer = crate::serve::answer(ask.as_bytes(), &settings, &options, env);
                    WRITE.take();
                    if !was_reached.get() {
                        break;
                    }
                    said.push(answer.error.map(|e| e.message));
                }
                said
            });
            let said: Vec<_> = said.collect();
            let count = |of: &[Option<String>], what: &str| of.iter().flatten().filter(|m| *m == what).count();
            let [shown, hidden @ .., none] = &said[..] else { panic!() };
            assert!(count(shown, UNCHECKED) > 0 && count(shown, NOT_FOR_YOU) == 0, "{has_list}: {shown:?}");
            assert!(count(none, UNCHECKED) > 0, "the control: {has_list}: {none:?}");
            for (name, said) in names[1..].iter().zip(hidden) {
                assert_eq!(count(said, UNCHECKED), count(none, UNCHECKED), "{has_list}, {name}: {said:?}, {none:?}");
                assert_eq!(
                    count(said, NOT_FOR_YOU) + count(said, UNCHECKED),
                    said.len(),
                    "{has_list}, {name}: {said:?}"
                );
            }
        }
    }

    /// Another program locks the database before one of the readings and keeps it.
    #[test]
    fn a_lock_does_not_hold_up_the_answer_past_the_time_limit() {
        let asks = [json!({"search": {"queries": ["lantern"]}}), json!({"show": {"ref": format!("claude:{SESSION}")}})];
        let run = |is_guarded: bool, ask: &serde_json::Value| {
            // The answer to a request with this time limit, how long it took, and how many of
            // these readings it did not come to.
            let answer = |seconds, reading, is_locked: bool| {
                let home = tempfile::tempdir().unwrap();
                let home = home.path();
                let db = t3(home, ".t3", &[["root", "a lantern"]]);
                session(home, ".claude/projects/p", SESSION, "a lantern");
                let mut settings = Settings::default();
                settings.search.threads = 1;
                settings.serve.max_seconds = seconds;
                settings.serve.archive = false;
                if is_guarded {
                    let list = home.join("list.toml");
                    std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
                    settings.serve.exclude_file = list.display().to_string();
                }
                let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                let mut ask = ask.clone();
                ask["version"] = json!(1);
                let (keep, _lock) = std::sync::mpsc::channel();
                let write = move || {
                    if is_locked {
                        db.execute_batch("begin exclusive").unwrap();
                    }
                    keep.send(db).unwrap();
                };
                WRITE.set(Some((reading, Box::new(write))));
                let start = std::time::Instant::now();
                let answer = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
                (answer, start.elapsed(), WRITE.take().map(|(left, _)| left))
            };
            const MANY: usize = 1000;
            let readings = MANY - answer(600, MANY, false).2.unwrap();
            assert!(readings > 0, "{ask}, {is_guarded}: there was no last look");
            for reading in 0..readings {
                // On a busy computer, the second can be over before this reading.
                let mut tries = (0..20).map(|_| answer(1, reading, true));
                let (answer, took, _) = tries
                    .find(|(answer, took, left)| {
                        let is_late = took.as_secs() >= 1;
                        assert!(left.is_none() || is_late, "{ask}, {is_guarded}, {reading}: not read: {answer:?}");
                        left.is_none()
                    })
                    .unwrap_or_else(|| panic!("{ask}, {is_guarded}, {reading}: the second was always over before"));
                assert!(took < std::time::Duration::from_secs(3), "{ask}, {is_guarded}, {reading}: {took:?}");
                let is_told = answer.search.as_ref().is_some_and(|s| s.searched.incomplete)
                    || answer.error.as_ref().is_some_and(|e| e.message == LATE || e.message == NOT_FOR_YOU);
                assert!(is_told, "{ask}, {is_guarded}, {reading}: {answer:?}");
            }
        };
        std::thread::scope(|scope| {
            for (is_guarded, ask) in [false, true].into_iter().flat_map(|g| asks.iter().map(move |ask| (g, ask))) {
                scope.spawn(move || run(is_guarded, ask));
            }
        });
    }

    /// Another agent writes this turn in the thread `root`.
    fn inject(db: &Connection, text: &str) {
        let sql = "insert into orchestration_v2_projection_messages values('m', 'root', 'user', '2030-01-02', ?1)";
        db.execute(sql, [json!({"text": text, "createdBy": "agent"}).to_string()]).unwrap();
    }

    /// Two databases run the same session. One of them learns or forgets during the
    /// request that another agent wrote a turn.
    #[test]
    fn a_turn_is_hidden_when_any_link_said_during_the_request_that_nobody_typed_it() {
        for (knows, is_new, is_show) in (0..8).map(|i| (i & 1, i >> 1 & 1 == 1, i >> 2 == 1)) {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let mut both = [t3(home, ".t3", &[["root", "wool"]]), t3(home, "second", &[["root", "wool"]])];
            let db = std::mem::replace(&mut both[knows], Connection::open_in_memory().unwrap());
            // The other turn is typed, so there is always something for the last check.
            claude(home, SESSION, "a lantern");
            let path = home.join(".claude/projects/p").join(SESSION).with_extension("jsonl");
            let first = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, format!("{first}\n{}\n", first.replace("a lantern", "typed lantern"))).unwrap();
            if !is_new {
                inject(&db, "a lantern");
            }
            let write = move || {
                if is_new {
                    inject(&db, "a lantern");
                } else {
                    db.execute("delete from orchestration_v2_projection_messages where message_id = 'm'", []).unwrap();
                }
            };
            let ask = if is_show {
                json!({"version": 1, "show": {"ref": format!("claude:{SESSION}")}})
            } else {
                json!({"version": 1, "search": {"queries": ["lantern"]}})
            };
            let got = format!("{:?}", answer(home, ask, write));
            assert!(got.contains("typed lantern"), "{got}");
            assert!(!got.contains("a lantern"), "database {knows}, new: {is_new}, show: {is_show}: {got}");
        }
    }

    /// Another agent turns out to have written the turn that matched, while the request runs. Who
    /// may see hidden text keeps the conversation, as in the next request. Nobody else gets it.
    #[test]
    fn a_turn_that_nobody_typed_stays_in_a_search_that_may_show_it() {
        for (rule, set) in LATE_RULES {
            for (hidden, role) in [true, false].into_iter().flat_map(|h| ["any", "user", "assistant"].map(|r| (h, r))) {
                let home = tempfile::tempdir().unwrap();
                let home = home.path();
                let db = t3(home, ".t3", &[["root", "wool"]]);
                claude(home, SESSION, "a lantern");
                let path = home.join(".claude/projects/p").join(SESSION).with_extension("jsonl");
                let first = std::fs::read_to_string(&path).unwrap();
                let reply = first.replace("\"user\"", "\"assistant\"").replace("a lantern", "a reply");
                std::fs::write(&path, first + &reply).unwrap();
                let word = if role == "assistant" { "reply" } else { "lantern" };
                let ask = json!({"search": {"queries": [word], "sources": ["claude"], "hidden": hidden, "role": role}});
                WRITE.set(Some((0, Box::new(move || inject(&db, "a lantern")))));
                let during = serve_with(home, set, ask.clone()).search.unwrap();
                assert!(WRITE.take().is_none(), "there was no last check");
                assert_eq!(during.searched.warnings.len(), 0);
                let after = serve_with(home, set, ask).search.unwrap();
                let case = format!("{rule}, hidden: {hidden}, role: {role}");
                let is_kept = hidden && rule != "hidden" && role != "user";
                assert_eq!(during.conversations.len(), usize::from(is_kept), "{case}: {during:?}");
                if is_kept {
                    assert_eq!(during.conversations[0].hits[0].text, after.conversations[0].hits[0].text, "{case}");
                }
            }
        }
    }

    /// The looser search looks at tool calls for the person at this computer, who did not ask for
    /// hidden text. A turn that nobody typed is still hidden there. With hidden text it stays.
    #[test]
    fn a_turn_that_nobody_typed_is_no_weak_result_only_because_tools_are_searched() {
        for (hidden, changes) in [(false, false), (false, true), (true, false), (true, true)] {
            let home = tempfile::tempdir().unwrap();
            let db = t3(home.path(), ".t3", &[["root", "wool"]]);
            claude(home.path(), SESSION, "a factura");
            let env = crate::context::Env { home: home.path().into(), ..Default::default() };
            let mut settings = Settings::default();
            settings.serve.archive = false;
            let policy = Policy::new(&settings.serve, &env).unwrap();
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let request =
                SearchRequest { queries: vec!["invoice".into()], is_own: true, hidden, ..SearchRequest::default() };
            let write = move || {
                if changes {
                    inject(&db, "a factura");
                }
            };
            WRITE.set(Some((ROUND_1, Box::new(write))));
            let got = engine.search(&request).unwrap();
            assert!(WRITE.take().is_none(), "there was no second search");
            assert_eq!(got.weak.len(), usize::from(hidden || !changes), "{hidden}, {changes}: {:?}", got.weak);
        }
    }

    const OPENCODE: &str = r#"create table session(id text primary key, project_id text, parent_id text, slug text,
            directory text, title text, version text, time_created integer, time_updated integer, time_archived integer);
        create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
        create table part(id text primary key, message_id text, session_id text, time_created integer,
            time_updated integer, data text);
        insert into session values('s1', 'global', null, 'x', '/w/open', 'cart', '1', 1, 1, null);
        insert into message values('m1', 's1', 1, 1, '{"role":"user","time":{"created":1}}');
        insert into part values('p1', 'm1', 's1', 1, 1, '{"type":"text","text":"a lantern"}');"#;
    const OPENCODE_TURN: &str = r#"insert into message values('m2', 's1', 2, 2, '{"role":"user","time":{"created":2}}');
        insert into part values('p2', 'm2', 's1', 2, 2, '{"type":"text","text":"TEXT"}');"#;
    const CRUSH: &str = r#"create table sessions(id text primary key, parent_session_id text, title text not null,
            message_count integer not null default 0, updated_at integer not null, created_at integer not null);
        create table messages(id text primary key, session_id text not null, role text not null,
            parts text not null default '[]', model text, created_at integer not null, updated_at integer not null,
            finished_at integer);
        insert into sessions values('s1', null, 'cart', 1, 1, 1);
        insert into messages values('m1', 's1', 'user', '[{"type":"text","data":{"text":"a lantern"}}]', null, 1, 1, null);"#;
    const CRUSH_TURN: &str = r#"insert into messages
        values('m2', 's1', 'user', '[{"type":"text","data":{"text":"TEXT"}}]', null, 2, 2, null);"#;

    fn database(home: &Path, path: &str, schema: &str) -> Connection {
        let db = open(home.join(path));
        db.execute_batch(schema).unwrap();
        db
    }

    /// Another program puts the word into one record and then writes a new turn into another
    /// one. No state has both the turn and a rule that allows it, so nobody may see it,
    /// whatever was read in between.
    #[test]
    fn a_turn_after_the_word_is_never_shown() {
        let mut wrong = Vec::new();
        let second = SESSION.replace("001", "002");
        let line = |session: &str, text: &str, more: serde_json::Value| {
            let mut said = json!({"type": "user", "cwd": "/w/open", "timestamp": "2030-01-02T10:00:00.000Z",
                "sessionId": session, "message": {"role": "user", "content": text}});
            said.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            format!("{said}\n")
        };
        let cases = [
            "title",
            "word",
            "injected",
            "fork",
            "database 1",
            "database 2",
            "empty",
            "link",
            "session",
            "thread",
            "opencode",
            "crush 1",
            "crush 2",
        ];
        for (case, is_show) in cases.into_iter().flat_map(|case| [(case, false), (case, true)]) {
            let mut readings = 0;
            loop {
                let home = tempfile::tempdir().unwrap();
                let home = home.path();
                let project = home.join(".claude/projects/p");
                let file = project.join(SESSION).with_extension("jsonl");
                let add = |path: &Path, text: String| {
                    use std::io::Write;
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    let mut file = std::fs::File::options().create(true).append(true).open(path).unwrap();
                    file.write_all(text.as_bytes()).unwrap();
                };
                add(&file, line(SESSION, "a lantern", json!({})));
                let has_t3 = !case.starts_with("crush");
                let mut dbs = Vec::new();
                if has_t3 {
                    let threads = [["root", "a lantern"], ["fork", "a lantern"]];
                    dbs.push(t3(home, ".t3", &threads[..if case == "fork" { 2 } else { 1 }]));
                    if case.starts_with("database") || case == "empty" {
                        dbs.push(t3(home, "second", &[["other", "a lantern"]]));
                    }
                    // It runs another session until now.
                    if ["link", "session"].contains(&case) {
                        let sql = "update orchestration_v2_projection_provider_threads set payload_json = ?1";
                        let native = json!({"nativeThreadRef": {"nativeId": second}}).to_string();
                        dbs[0].execute(sql, [native]).unwrap();
                        if case == "link" {
                            say(&dbs[0], "root", "Juniper Bay");
                        } else {
                            add(&file, line(SESSION, "Juniper Bay", json!({})));
                        }
                    }
                    // This thread has no message, so only the session shows its title.
                    if case == "empty" {
                        dbs[1].execute("delete from orchestration_v2_projection_messages", []).unwrap();
                    }
                }
                if case == "opencode" {
                    let native = json!({"nativeThreadRef": {"nativeId": "s1"}}).to_string();
                    let sql = "update orchestration_v2_projection_provider_threads
                         set driver = 'opencode', payload_json = ?1";
                    dbs[0].execute(sql, [native]).unwrap();
                    dbs.push(database(home, ".local/share/opencode/opencode.db", OPENCODE));
                } else if case.starts_with("crush") {
                    dbs.extend(["crush-1", "crush-2"].map(|f| database(home, &format!("{f}/crush.db"), CRUSH)));
                }
                if case == "fork" {
                    let sql =
                        "update orchestration_v2_projection_threads set payload_json = ?1 where thread_id = 'fork'";
                    dbs[0].execute(sql, [json!({"forkedFrom": {"threadId": "root"}}).to_string()]).unwrap();
                    add(&project.join(&second).with_extension("jsonl"), line(&second, "a lantern", json!({})));
                }
                let name = match case {
                    "database 1" => "t3code:other".to_owned(),
                    "database 2" | "session" | "thread" => "t3code:root".to_owned(),
                    "fork" => format!("claude:{second}"),
                    "opencode" => "opencode:s1".to_owned(),
                    "crush 1" | "crush 2" => "crush:s1".to_owned(),
                    _ => format!("claude:{SESSION}"),
                };
                let new = "a lantern that is late";
                let write = {
                    let (second, project, file) = (second.clone(), project.clone(), file.clone());
                    move || {
                        let late = |db: &Connection, id: &str| {
                            let sql = "insert into orchestration_v2_projection_messages
                                 values('late', ?1, 'user', '2030-01-02T10:00:01Z', ?2)";
                            db.execute(sql, [id, &json!({"text": new}).to_string()]).unwrap();
                        };
                        match case {
                            "title" => {
                                let sql = "update orchestration_v2_projection_threads set title = 'Juniper Bay'";
                                dbs[0].execute(sql, []).unwrap();
                            }
                            "word" | "fork" | "database 1" | "empty" | "opencode" => {
                                say(&dbs[0], "root", "Juniper Bay")
                            }
                            "database 2" => say(&dbs[1], "other", "Juniper Bay"),
                            "injected" => inject(&dbs[0], new),
                            "crush 1" => dbs[0].execute_batch(&CRUSH_TURN.replace("TEXT", "Juniper Bay")).unwrap(),
                            "crush 2" => dbs[1].execute_batch(&CRUSH_TURN.replace("TEXT", "Juniper Bay")).unwrap(),
                            "link" | "session" => {
                                let native = json!({"nativeThreadRef": {"nativeId": SESSION}}).to_string();
                                let sql = "insert into orchestration_v2_projection_provider_threads
                                     values('root', 'claudeAgent', ?1)";
                                dbs[0].execute(sql, [native]).unwrap();
                            }
                            _ => add(&file, line(SESSION, "Juniper Bay", json!({}))),
                        }
                        match case {
                            "database 1" => late(&dbs[1], "other"),
                            "opencode" => dbs[1].execute_batch(&OPENCODE_TURN.replace("TEXT", new)).unwrap(),
                            "crush 1" => dbs[1].execute_batch(&CRUSH_TURN.replace("TEXT", new)).unwrap(),
                            "crush 2" => dbs[0].execute_batch(&CRUSH_TURN.replace("TEXT", new)).unwrap(),
                            "empty" => {
                                let sql = "update orchestration_v2_projection_threads set title = ?1";
                                dbs[1].execute(sql, [new]).unwrap();
                            }
                            "database 2" | "session" | "thread" => late(&dbs[0], "root"),
                            "fork" => {
                                add(&project.join(&second).with_extension("jsonl"), line(&second, new, json!({})))
                            }
                            _ => add(&file, line(SESSION, new, json!({}))),
                        }
                    }
                };
                let ask = if is_show {
                    json!({"version": 1, "show": {"ref": name, "before": 9, "after": 9}})
                } else {
                    json!({"version": 1, "search": {"queries": ["lantern"], "subagents": true, "hits": 9}})
                };
                let Some(got) = answer_at(readings, home, ask, write) else { break };
                let got = format!("{got:?}");
                if got.contains(new) {
                    wrong.push(format!("{case}, show: {is_show}, before reading {readings}"));
                }
                readings += 1;
            }
            // Before the check, each text, and then each rule. Without a link, only the last look.
            let least = match case {
                "link" => 1,
                "session" => 3,
                _ => 4,
            };
            assert!(readings >= least, "{case}: {readings}");
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// What another program writes into the session after its text was read for the first
    /// time does not change the answer: no count, order, time, mark, title or folder.
    #[test]
    fn what_arrives_after_the_first_reading_changes_nothing_in_the_answer() {
        let line = |second: u8, text: &str, folder: &str| {
            let said = json!({"type": "user", "cwd": folder, "timestamp": format!("2030-01-02T10:00:{second:02}.000Z"),
                "sessionId": SESSION, "message": {"role": "user", "content": text}});
            format!("{said}\n")
        };
        let old = [line(1, "a lantern", "/w/open"), line(2, "wool", "/w/open"), line(3, "a lantern", "/w/open")];
        let title = json!({"type": "custom-title", "sessionId": SESSION, "customTitle": "velvet"});
        let cases = [
            ("new", format!("{}{}", old.concat(), line(9, "lantern", "/w/open"))),
            ("the same again", format!("{0}{1}{1}", old.concat(), old[2])),
            ("moved", format!("{}\n{}{title}\n", line(0, "lantern", "/w/velvet"), old.concat())),
            ("title and folder", format!("{}{title}\n{}", old.concat(), line(9, "lantern", "/w/velvet"))),
            ("gone for a moment", old.concat()),
        ];
        let asks = [
            json!({"version": 1, "search": {"queries": ["lantern"], "hits": 1}}),
            json!({"version": 1, "search": {"queries": ["lantern"], "hits": 9}}),
            json!({"version": 1, "show": {"ref": format!("claude:{SESSION}"), "before": 9, "after": 9}}),
        ];
        // The names of the messages are those of the last reading.
        let without_names = |mut answer: crate::protocol::Response| {
            answer.search.iter_mut().flat_map(|s| &mut s.conversations).flat_map(|c| &mut c.hits).for_each(|hit| {
                hit.reference = String::new();
            });
            answer.show.iter_mut().flat_map(|s| &mut s.messages).for_each(|m| m.message = String::new());
            serde_json::to_string(&answer).unwrap()
        };
        for ((case, new), ask) in cases.iter().flat_map(|case| asks.iter().map(move |ask| (case, ask))) {
            let get = |reading: usize| {
                let home = tempfile::tempdir().unwrap();
                let db = t3(home.path(), ".t3", &[["root", "wool"]]);
                let file = home.path().join(".claude/projects/p").join(SESSION).with_extension("jsonl");
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, old.concat()).unwrap();
                let (new, is_gone) = (new.clone(), *case == "gone for a moment");
                let write = move || {
                    let _db = db;
                    if is_gone {
                        std::fs::write(&file, "").unwrap();
                        WRITE.set(Some((0, Box::new(move || std::fs::write(&file, new).unwrap()))));
                    } else {
                        std::fs::write(&file, new).unwrap();
                    }
                };
                let base = home.path().display().to_string();
                Some(without_names(answer_at(reading, home.path(), ask.clone(), write)?).replace(&base, ""))
            };
            // Before reading 1 the first text is read, then T3 Code (2), then the file again (3),
            // and the links (4). One case also writes before the reading that comes next.
            let last = 4 - usize::from(*case == "gone for a moment");
            assert_eq!([last, last + 1].map(|at| get(at).is_some()), [true, false], "{case}: the readings");
            if *case == "gone for a moment" {
                let got = get(1).unwrap();
                assert!(!got.contains("a lantern"), "a text that the first reading did not see: {got}");
                continue;
            }
            let quiet = {
                let home = tempfile::tempdir().unwrap();
                let _db = t3(home.path(), ".t3", &[["root", "wool"]]);
                let file = home.path().join(".claude/projects/p").join(SESSION).with_extension("jsonl");
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, old.concat()).unwrap();
                without_names(answer(home.path(), ask.clone(), || ()))
            };
            assert!(quiet.contains("a lantern"), "{quiet}");
            for reading in 2..=last {
                assert_eq!(get(reading).unwrap(), quiet, "{case}, before reading {reading}: {ask}");
            }
            assert_ne!(get(1).unwrap(), quiet, "{case}: the control, it is there in both readings: {ask}");
        }
    }

    fn claude_file(home: &Path) -> PathBuf {
        let file = home.join(".claude/projects/p").join(SESSION).with_extension("jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        file
    }

    fn claude_line(text: &str) -> String {
        json!({"type": "user", "cwd": "/w/open", "timestamp": "2030-01-02T10:00:01.000Z", "sessionId": SESSION,
            "message": {"role": "user", "content": text}})
        .to_string()
    }

    /// Neither the reading before the last check nor the check itself uses the index. A list
    /// that does not ask for hidden text leaves only the guard for a reading that decides.
    #[test]
    fn no_reading_of_the_last_check_uses_the_index() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let db = std::rc::Rc::new(t3(home, ".t3", &[["root", "wool"]]));
        std::fs::write(claude_file(home), ["a lantern", "a second lantern"].map(|t| claude_line(t) + "\n").concat())
            .unwrap();
        let (list, index) = (home.join("quiet.toml"), home.join("index").display().to_string());
        std::fs::write(&list, "hidden_text = false\n[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        let ask = json!({"version": 1, "search": {"queries": ["lantern"], "sources": ["claude"], "hits": 9}});
        let get = |index: &str, list: &str, reading: usize| {
            say(&db, "root", "wool");
            let change = |settings: &mut Settings| {
                settings.serve.index = index.to_owned();
                settings.serve.exclude_file = list.to_owned();
            };
            let db = db.clone();
            let write = move || say(&db, "root", "ask Juniper Bay");
            Some(serde_json::to_string(&answer_with(change, reading, home, ask.clone(), write)?).unwrap())
        };
        let list = list.display().to_string();
        let without: Vec<_> = (0..).map_while(|reading| get("", &list, reading)).collect();
        // Before the first reading, that one, the one of T3 Code, the last one, and the links.
        let is_shown: Vec<_> = without.iter().map(|got| got.contains("a second lantern")).collect();
        assert_eq!(is_shown, [false, false, false, true, true]);
        // Until the file counts as settled.
        std::thread::sleep(Duration::from_millis(2300));
        for (reading, want) in without.iter().enumerate() {
            assert_eq!(get(&index, &list, reading).as_ref(), Some(want), "before reading {reading}");
        }
        let mut settings = Settings::default();
        settings.serve.index = index.clone();
        crate::index::tests::forget_the_rest(&settings, home);
        for (reading, want) in without.iter().enumerate() {
            assert_eq!(get(&index, &list, reading).as_ref(), Some(want), "a poor index, before reading {reading}");
        }
        // Without a list there is no last check: only T3 Code is read before the text and after it.
        assert!(get(&index, "", 1).is_some() && get(&index, "", 2).is_none());
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
        let open = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
        let open = serde_json::to_string(&open).unwrap();
        assert!(open.contains("a lantern") && !open.contains("a second lantern"), "the control: {open}");
    }

    /// A long file changes during the last check. Several threads and one see the same in it.
    #[test]
    fn several_threads_and_one_come_to_the_same_last_check() {
        const HARD: &str = "a text that is hard to read";
        const TERM: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let aside = |kind: &str, text: &str| json!({"type": kind, "data": text}).to_string();
        let wool = "wool ".repeat(60_000);
        let mut old = vec![claude_line("a lantern")];
        old.resize(16, aside("progress", &wool));
        assert!(old.iter().map(String::len).sum::<usize>() > crate::exclude::LONG);
        let with = |at: usize, line: String| {
            let mut new = old.clone();
            new[at] = line;
            new
        };
        let mut unclear = with(1, aside("progress", "Juniper Bay"));
        // More levels than the threads may judge on their own.
        unclear[2] = aside("pr-link", &format!("hello %{}3Athere", "25".repeat(64)));
        let elsewhere = format!("{TERM}folders = [\"/w/elsewhere\"]\n");
        let cases = [
            ("a word", TERM, with(7, aside("progress", &format!("{wool} Juniper Bay"))), false),
            ("nothing of interest", TERM, with(7, aside("progress", &format!("{wool} silk"))), true),
            (HARD, elsewhere.as_str(), unclear, true),
        ];
        let ask = json!({"version": 1, "search": {"queries": ["lantern"], "sources": ["claude"]}});
        for (case, rule, new, stays) in &cases {
            let get = |threads: usize, reading: usize| {
                let home = tempfile::tempdir().unwrap();
                let home = home.path();
                let db = t3(home, ".t3", &[["root", "wool"]]);
                let (file, list) = (claude_file(home), home.join("rule.toml"));
                std::fs::write(&file, old.join("\n") + "\n").unwrap();
                std::fs::write(&list, rule).unwrap();
                let change = |settings: &mut Settings| {
                    settings.search.threads = threads;
                    settings.serve.exclude_file = list.display().to_string();
                };
                let new = new.join("\n") + "\n";
                // Several threads hide a file with such a text when it changed a moment before.
                let must_wait = *case == HARD && threads > 1;
                let write = move || {
                    let _db = db;
                    std::fs::write(&file, new).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(if must_wait { 2100 } else { 0 }));
                };
                let got = answer_with(change, reading, home, ask.clone(), write)?;
                Some(serde_json::to_string(&got).unwrap().replace(&home.display().to_string(), ""))
            };
            // Before the check, after the first reading, and after the last one.
            for reading in [0, 1, 2, 3, 4] {
                let one = get(1, reading).unwrap();
                assert_eq!(
                    one.contains("a lantern"),
                    *stays || reading == 4,
                    "{case}, before reading {reading}: {one}"
                );
                assert_eq!(get(4, reading).unwrap(), one, "{case}, before reading {reading}");
            }
        }
    }

    /// A hidden word that comes after the first check, and before the last one, hides all of the
    /// family. No answer may be made of what was true at the first check alone.
    #[test]
    fn a_word_that_comes_before_the_last_check_hides_the_family() {
        let mut wrong = Vec::new();
        let places = ["nowhere", "thread", "title", "session", "thread alone", "title alone"];
        for (place, is_show) in places.into_iter().flat_map(|place| [(place, false), (place, true)]) {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["root", "a lantern"]]);
            let file = claude_file(home);
            // Without a session, the database has all of the family.
            let has_session = !place.ends_with("alone");
            if has_session {
                std::fs::write(&file, claude_line("a lantern") + "\n").unwrap();
            }
            let write = move || match place {
                "nowhere" => {}
                "session" => {
                    std::fs::write(&file, [claude_line("a lantern"), claude_line("Juniper Bay")].join("\n") + "\n")
                        .unwrap()
                }
                "thread" | "thread alone" => {
                    let sql = "insert into orchestration_v2_projection_messages
                         values('word', 'root', 'user', '2030-01-02T10:00:01Z', '{\"text\":\"Juniper Bay\"}')";
                    db.execute(sql, []).unwrap();
                }
                _ => {
                    let sql = "update orchestration_v2_projection_threads set title = 'Juniper Bay'";
                    db.execute(sql, []).unwrap();
                }
            };
            let ask = if is_show {
                let name = if has_session { format!("claude:{SESSION}") } else { "t3code:root".to_owned() };
                json!({"version": 1, "show": {"ref": name}})
            } else {
                json!({"version": 1, "search": {"queries": ["lantern"]}})
            };
            let got = format!("{:?}", answer_at(LAST_CHECK, home, ask, write).expect("nothing was checked"));
            if got.contains("a lantern") != (place == "nowhere") {
                wrong.push(format!("{place}, show: {is_show}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The same for a word that comes while a later round runs. What an earlier round found, and
    /// checked, is checked again after all of them, also when no weak result is shown.
    #[test]
    fn a_word_that_comes_during_a_later_round_hides_what_was_found_before() {
        let file = SESSION.replace("001", "700");
        let (one, two) = (vec!["invoice"], vec!["payment declined", "card charge Stripe"]);
        let mut wrong = Vec::new();
        for (round, queries, at) in [("looser", &one, ROUND_1), ("free", &two, ROUND_1), ("third", &two, ROUND_2)] {
            for place in ["nowhere", "title", "session", "weak"] {
                for has_weak in [true, false] {
                    if place == "weak" && !(has_weak && round == "third") {
                        continue;
                    }
                    let home = tempfile::tempdir().unwrap();
                    let home = home.path();
                    let text = if round == "looser" { "an invoice" } else { "payment declined while syncing" };
                    let db = t3(home, ".t3", &[["root", text]]);
                    claude(home, &file, text);
                    if has_weak && round == "looser" {
                        claude(home, "weak", "a factura");
                    } else if has_weak {
                        claude(home, "weak", "Stripe webhook rejects the transaction");
                        for i in 0..4 {
                            claude(home, &format!("c{i}"), ["which card did you use", "where is the charge"][i % 2]);
                        }
                    }
                    let (path, name) = (home.to_owned(), file.clone());
                    let write = move || match place {
                        "title" => {
                            let sql = "update orchestration_v2_projection_threads set title = 'Juniper Bay'";
                            db.execute(sql, []).unwrap();
                        }
                        "session" => claude(&path, &name, &format!("{text} at Juniper Bay")),
                        "weak" => claude(&path, "weak", "Stripe webhook at Juniper Bay"),
                        _ => {}
                    };
                    let ask = json!({"version": 1, "search": {"queries": queries, "limit": 10}});
                    let got = answer_at(at, home, ask, write).expect("this round was not reached").search.unwrap();
                    let is_there = |all: &[Found], name: &str| all.iter().any(|f| f.reference.ends_with(name));
                    let good = &got.conversations;
                    let shown = [is_there(good, ":root"), is_there(good, &file), is_there(&got.weak, ":weak")];
                    let wanted = [place != "title", place != "session", has_weak && place != "weak"];
                    if shown != wanted {
                        wrong.push(format!("{round}, {place}, weak: {has_weak}: {shown:?} and not {wanted:?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The last check reads the normal results after the weak ones, which can be long.
    #[test]
    fn a_weak_result_does_not_make_a_normal_one_older() {
        // Two hooks for each thread, and one for the links.
        for (reading, stays) in [(0, false), (1, false), (2, false), (3, false), (4, true)] {
            let home = tempfile::tempdir().unwrap();
            let db = t3(home.path(), ".t3", &[["one", "an invoice"], ["two", "a factura"]]);
            let write = move || {
                let sql =
                    "update orchestration_v2_projection_threads set title = 'Juniper Bay' where thread_id = 'one'";
                assert_eq!(db.execute(sql, []).unwrap(), 1);
            };
            let ask = json!({"version": 1, "search": {"queries": ["invoice"]}});
            let got = answer_at(reading, home.path(), ask, write).unwrap().search.unwrap();
            assert_eq!((got.conversations.len(), got.weak.len()), (usize::from(stays), 1), "before reading {reading}");
        }
    }

    /// One reading of a file is enough for both searches. T3 Code said that nobody typed a turn in
    /// it. Then the turn leaves the file, and after that the mark leaves T3 Code. At no moment
    /// might the text be shown.
    #[test]
    fn a_text_that_was_kept_is_judged_by_what_was_known_when_it_was_read() {
        for (is_restricted, is_marked) in [(false, false), (false, true), (true, false), (true, true)] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().to_owned();
            let db = t3(&path, ".t3", &[["root", "wool"]]);
            if is_marked {
                inject(&db, "a factura");
            }
            claude(&path, SESSION, "a factura");
            let env = crate::context::Env { home: path.clone(), ..Default::default() };
            let mut settings = Settings::default();
            settings.serve.hidden = !is_restricted;
            let policy = Policy::new(&settings.serve, &env).unwrap();
            assert_eq!((policy.is_restricted(), policy.is_guarded()), (is_restricted, false));
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let request = SearchRequest { queries: vec!["invoice".into()], ..SearchRequest::default() };
            let write = move || {
                if is_marked {
                    claude(&path, SESSION, "silk");
                    let sql = "delete from orchestration_v2_projection_messages where message_id = 'm'";
                    assert_eq!(db.execute(sql, []).unwrap(), 1);
                }
            };
            WRITE.set(Some((ROUND_1, Box::new(write))));
            let got = engine.search(&request).unwrap();
            assert!(WRITE.take().is_none(), "there was no second search");
            assert!(got.conversations.is_empty());
            assert_eq!(got.weak.len(), usize::from(!is_marked), "restricted: {is_restricted}: {:?}", got.weak);
        }
    }

    /// Every copy is judged in both searches: for a weak result, whose text the first search has
    /// kept, and for a normal one, when its other copy is only there for the second search.
    #[test]
    fn a_copy_hides_in_every_search() {
        type Rule = fn(&mut crate::config::Serve, &Path);
        let folder: Rule = |s, home| s.only_under = vec![home.join("open").display().to_string()];
        let agents: Rule = |s, _| s.subagents = false;
        let said = |id: &str, folder: &Path, text: &str| {
            let said = json!({"type": "user", "cwd": folder, "timestamp": "2030-01-02T10:00:00.000Z",
                "sessionId": id, "message": {"role": "user", "content": text}});
            format!("{said}\n")
        };
        let mut wrong = Vec::new();
        for (rule, is_empty) in [(folder, false), (folder, true), (agents, true)] {
            for (text, is_weak) in [("an invoice", false), ("a factura", true)] {
                for (at, archived) in [(".claude/projects/q", "include"), ("attic", "include"), ("attic", "exclude")] {
                    for when in [None, Some(0), Some(1)] {
                        let home = tempfile::tempdir().unwrap();
                        let home = home.path().canonicalize().unwrap();
                        for folder in ["attic", "open", "shut", ".claude/projects/p"] {
                            std::fs::create_dir_all(home.join(folder)).unwrap();
                        }
                        let ids = [SESSION.to_owned(), SESSION.replace("001", "002")];
                        for id in &ids {
                            let file = home.join(".claude/projects/p").join(id).with_extension("jsonl");
                            std::fs::write(file, said(id, &home.join("open"), text)).unwrap();
                        }
                        let copy = home.join(at).join(SESSION).with_extension("jsonl");
                        let copied = if is_empty { String::new() } else { said(SESSION, &home.join("shut"), text) };
                        let write = move || {
                            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
                            std::fs::write(&copy, copied).unwrap();
                        };
                        let mut settings: Settings =
                            toml::from_str("[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n").unwrap();
                        rule(&mut settings.serve, &home);
                        let ask = json!({"version": 1, "search": {"queries": ["invoice"], "archived": archived}});
                        let write: Box<dyn FnOnce()> = match when {
                            Some(0) => {
                                write();
                                Box::new(|| ())
                            }
                            Some(_) => Box::new(write),
                            None => Box::new(|| ()),
                        };
                        WRITE.set(Some((ROUND_1, write)));
                        let env = crate::context::Env { home, ..Default::default() };
                        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                        let got = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
                        assert!(WRITE.take().is_none(), "the control: there was no second search: {got:?}");
                        let got = got.search.expect("an answer");
                        let names = |all: &[Found]| all.iter().map(|f| f.reference.clone()).collect::<Vec<_>>();
                        let (own, none) =
                            if is_weak { (&got.weak, &got.conversations) } else { (&got.conversations, &got.weak) };
                        let mut own = names(own);
                        own.sort();
                        let mut want: Vec<String> = ids.iter().map(|id| format!("claude:{id}")).collect();
                        if when.is_some() {
                            want.remove(0);
                        }
                        if own != want || !none.is_empty() {
                            wrong.push(format!(
                                "{text}, empty: {is_empty}, {at}, {archived}, {when:?}: {own:?}, {none:?}"
                            ));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
    }

    /// The first search reads a pack to the end of its transcript and keeps that. When the file of
    /// a subagent comes before the second one, its copy in the pack still counts.
    #[test]
    fn a_copy_in_a_kept_pack_hides_in_the_second_search() {
        let mut got = Vec::new();
        // Without the session itself, the pack is searched and kept. Beside it, it is only a copy.
        for (folder, is_alone) in [("open", true), ("shut", true), ("open", false), ("shut", false)] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path().canonicalize().unwrap();
            let own = home.join(".claude/projects/p").join(SESSION);
            for folder in [&home.join("attic"), &home.join("open"), &home.join("shut"), &own.join("subagents")] {
                std::fs::create_dir_all(folder).unwrap();
            }
            let said = |folder: &str, text: &str| {
                let said = json!({"type": "user", "cwd": home.join(folder), "timestamp": "2030-01-02T10:00:00.000Z",
                    "sessionId": SESSION, "message": {"role": "user", "content": text}});
                format!("{said}\n")
            };
            let session = said("open", "a kettle");
            if !is_alone {
                std::fs::write(own.with_extension("jsonl"), &session).unwrap();
            }
            let (agent, text) = (own.join("subagents/agent-x.jsonl"), said("open", "a factura"));
            let write = move || std::fs::write(agent, text).unwrap();
            let pack = std::fs::File::create(home.join("attic").join(format!("{SESSION}.1.tar.gz"))).unwrap();
            let mut pack = flate2::write::GzEncoder::new(pack, flate2::Compression::fast());
            let agent = format!("{SESSION}/subagents/agent-x.jsonl");
            for (name, text) in [(format!("{SESSION}.jsonl"), session.clone()), (agent, said(folder, "a factura"))] {
                std::io::Write::write_all(&mut pack, &crate::pack::tests::entry(b'0', &name, text.as_bytes())).unwrap();
            }
            std::io::Write::write_all(&mut pack, &[0; 1024]).unwrap();
            pack.finish().unwrap();
            let mut settings: Settings = toml::from_str(
                "[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\nfiles = [\"{name}.*.tar.gz\"]\n",
            )
            .unwrap();
            settings.serve.only_under = vec![home.join("open").display().to_string()];
            let ask =
                json!({"version": 1, "search": {"queries": ["invoice"], "subagents": true, "archived": "include"}});
            WRITE.set(Some((ROUND_1, Box::new(write))));
            let env = crate::context::Env { home, ..Default::default() };
            let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
            let answer = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
            assert!(WRITE.take().is_none(), "the control: there was no second search: {answer:?}");
            let answer = answer.search.expect("an answer");
            assert!(answer.conversations.is_empty(), "{:?}", answer.conversations);
            got.push(answer.weak.iter().map(|f| f.reference.clone()).collect::<Vec<_>>());
        }
        let shown = vec!["claude:agent-x".to_owned()];
        assert_eq!(got, [shown.clone(), vec![], shown, vec![]]);
    }

    /// The same for a thread in two databases of T3 Code. Their text stays in memory for the second
    /// search only without a rule that looks at every copy.
    #[test]
    fn a_thread_in_two_databases_hides_in_every_search() {
        type Rule = fn(&mut crate::config::Serve, &Path);
        let folder: Rule = |s, home| s.only_under = vec![home.join("open").display().to_string()];
        let agents: Rule = |s, _| s.subagents = false;
        let archive: Rule = |s, _| s.archive = false;
        let agent = json!({"lineage": {"relationshipToParent": "subagent", "parentThreadId": "lamp"}});
        let shut = |home: &Path| json!({"worktreePath": home.join("shut")});
        let mut wrong = Vec::new();
        // An empty thread has a row that can be read, so it hides only when the row does not pass.
        let cases = [
            ("folder", folder, false, true),
            ("folder", folder, true, true),
            ("agent", agents, false, true),
            ("agent", agents, true, true),
            ("", folder, true, false),
            ("", agents, true, false),
            ("archive", archive, false, false),
        ];
        for (what, rule, is_empty, hides) in cases {
            for (text, is_weak) in [("an invoice", false), ("a factura", true)] {
                // Whether the copy is there and passes, whether it goes wrong from the start, or later.
                // The last one is wrong at the start and gone before the second search.
                for (is_there, when) in
                    [(true, None), (true, Some(0)), (true, Some(1)), (false, Some(1)), (true, Some(2))]
                {
                    let home = tempfile::tempdir().unwrap();
                    let home = home.path().canonicalize().unwrap();
                    ["open", "shut"].iter().for_each(|folder| std::fs::create_dir_all(home.join(folder)).unwrap());
                    let own = t3(&home, ".t3", &[["one", text], ["two", text]]);
                    let mut threads = vec![["lamp", "a lantern"]];
                    threads.extend(is_there.then_some(["one", text]));
                    let other = std::rc::Rc::new(t3(&home, "two", &threads));
                    let again = other.clone();
                    other.execute("delete from orchestration_v2_projection_provider_threads", []).unwrap();
                    for db in [&own, &*other] {
                        let open = home.join("open").display().to_string();
                        db.execute("update projection_projects set workspace_root = ?1", [open]).unwrap();
                    }
                    let payload = match what {
                        "folder" => shut(&home),
                        "agent" => agent.clone(),
                        _ => json!({}),
                    };
                    let write = move || {
                        let archived = (what == "archive").then_some("2030-01-03");
                        let sql = "insert or replace into orchestration_v2_projection_threads
                            values('one', 'p', 'cart', ?1, null, ?2)";
                        other.execute(sql, rusqlite::params![archived, payload.to_string()]).unwrap();
                        let sql = if is_empty {
                            "delete from orchestration_v2_projection_messages where thread_id = 'one'"
                        } else {
                            "insert or replace into orchestration_v2_projection_messages
                                select 'one', 'one', role, created_at, payload_json
                                from orchestration_v2_projection_messages where thread_id = 'lamp'"
                        };
                        other.execute(sql, []).unwrap();
                    };
                    let mut settings = Settings::default();
                    rule(&mut settings.serve, &home);
                    let ask = json!({"version": 1, "search": {"queries": ["invoice"]}});
                    let write: Box<dyn FnOnce()> = match when {
                        Some(0) => {
                            write();
                            Box::new(|| ())
                        }
                        Some(1) => Box::new(write),
                        Some(_) => {
                            write();
                            Box::new(move || {
                                let sql = "delete from orchestration_v2_projection_threads where thread_id = 'one'";
                                assert_eq!(again.execute(sql, []).unwrap(), 1);
                            })
                        }
                        None => Box::new(|| ()),
                    };
                    WRITE.set(Some((ROUND_1, write)));
                    let mut env = crate::context::Env { home: home.clone(), ..Default::default() };
                    env.vars.insert("T3CODE_HOME".into(), home.join("two").display().to_string());
                    let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                    let got = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
                    assert!(WRITE.take().is_none(), "the control: there was no second search: {got:?}");
                    let got = got.search.expect("an answer");
                    let names = |all: &[Found]| {
                        let mut all: Vec<_> = all.iter().map(|f| f.reference.clone()).collect();
                        all.sort();
                        all.dedup();
                        all
                    };
                    let (own, none) =
                        if is_weak { (&got.weak, &got.conversations) } else { (&got.conversations, &got.weak) };
                    let want: &[&str] =
                        if hides && when.is_some() { &["t3code:two"] } else { &["t3code:one", "t3code:two"] };
                    if names(own) != want || !none.is_empty() {
                        wrong.push(format!(
                            "{what}, empty: {is_empty}, {text}, {is_there}, {when:?}: {:?}, {:?}",
                            names(own),
                            names(none)
                        ));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
    }

    /// Between the searches, T3 Code says that nobody typed a message. When hidden text is
    /// forbidden, the second search sees that.
    #[test]
    fn a_message_that_nobody_typed_is_not_kept_for_the_second_search() {
        for changes in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let db = t3(home.path(), ".t3", &[["one", "a factura"]]);
            let env = crate::context::Env { home: home.path().into(), ..Default::default() };
            let mut settings = Settings::default();
            settings.serve.hidden = false;
            let policy = Policy::new(&settings.serve, &env).unwrap();
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let request = SearchRequest { queries: vec!["invoice".into()], ..SearchRequest::default() };
            let write = move || {
                let sql = "update orchestration_v2_projection_messages
                     set payload_json = json_set(payload_json, '$.createdBy', 'agent') where ?1";
                assert_eq!(db.execute(sql, [changes]).unwrap(), usize::from(changes));
            };
            WRITE.set(Some((ROUND_1, Box::new(write))));
            let got = engine.search(&request).unwrap();
            assert!(WRITE.take().is_none(), "there was no second search");
            assert_eq!(got.weak.len(), usize::from(!changes), "{:?}", got.weak);
        }
    }

    /// Without a list too, the last look comes after all searches and is about all results.
    #[test]
    fn a_thread_that_goes_to_the_archive_during_the_second_search_is_not_shown() {
        for goes in [None, Some("one"), Some("two")] {
            let home = tempfile::tempdir().unwrap();
            let db = t3(home.path(), ".t3", &[["one", "an invoice"], ["two", "a factura"]]);
            let env = crate::context::Env { home: home.path().into(), ..Default::default() };
            let mut settings = Settings::default();
            settings.serve.archive = false;
            let policy = Policy::new(&settings.serve, &env).unwrap();
            assert!(policy.needs_late_look());
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let request = SearchRequest { queries: vec!["invoice".into()], ..SearchRequest::default() };
            let write = move || {
                let sql =
                    "update orchestration_v2_projection_threads set archived_at = '2030-01-03' where thread_id = ?1";
                assert_eq!(db.execute(sql, [goes]).unwrap(), usize::from(goes.is_some()));
            };
            WRITE.set(Some((ROUND_1, Box::new(write))));
            let got = engine.search(&request).unwrap();
            assert!(WRITE.take().is_none(), "there was no second search");
            let shown = [&got.conversations, &got.weak].map(|all| all.iter().map(|f| f.reference.as_str()).collect());
            let wanted = |id: &'static str| if goes == Some(id) { vec![] } else { vec![format!("t3code:{id}")] };
            assert_eq!(shown.map(|all: Vec<&str>| all.join(" ")), ["one", "two"].map(|id| wanted(id).join(" ")));
        }
    }

    /// What a subagent said stands under its parent. The last look asks about both, and the next
    /// result takes the place of one that is gone.
    #[test]
    fn the_last_look_asks_about_the_subagent_that_said_what_is_shown() {
        let home = tempfile::tempdir().unwrap();
        let db = t3(home.path(), ".t3", &[["root", "wool"], ["child", "silk"]]);
        let sql = "insert into orchestration_v2_projection_messages values('m', 'child', 'user', '2030-01-02', ?1)";
        db.execute(sql, [json!({"text": "a factura", "createdBy": "agent"}).to_string()]).unwrap();
        let env = crate::context::Env { home: home.path().into(), ..Default::default() };
        let mut settings = Settings::default();
        settings.serve.hidden = false;
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let name = |id: &str| format!("claude:{}", SESSION.replace("001", id));
        let result = |id: &str, speaker: Option<(&str, &str)>| Found {
            reference: name(id),
            spoken_by: speaker.map(|(id, text)| crate::protocol::Speaker {
                names: vec![name(id)],
                typed: vec![sources::mark(text)],
                ..Default::default()
            }),
            ..Found::default()
        };
        let cases = [(None, "001"), (Some(("002", "a lantern")), "001"), (Some(("002", "a factura")), "900")];
        for (speaker, want) in cases {
            for is_weak in [false, true] {
                let mut answer = SearchAnswer::default();
                let list = if is_weak { &mut answer.weak } else { &mut answer.conversations };
                list.push(result("001", speaker));
                let (marks, weak_marks) = Default::default();
                let mut found = Ranked { answer, rest: vec![result("900", None)], marks, weak_marks };
                engine.late_look(&mut found, &engine.links());
                let (list, other) = (found.answer.conversations, found.answer.weak);
                let (list, other) = if is_weak { (other, list) } else { (list, other) };
                let shown: Vec<_> = list.iter().map(|f| f.reference.clone()).collect();
                assert_eq!((shown, other.len()), (vec![name(want)], 0), "{speaker:?}, weak: {is_weak}");
            }
        }
    }

    /// The answer shows the parent of a subagent, with what the subagent said. Whatever is asked
    /// about the result later has to be asked about both.
    #[test]
    fn a_result_knows_the_subagent_that_said_what_it_shows() {
        for has_own in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().canonicalize().unwrap();
            claude(&home, SESSION, if has_own { "a factura" } else { "wool" });
            let file = home.join(".claude/projects/p").join(SESSION).join("subagents/agent-7.jsonl");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let said = ["the factura", "one more factura"].map(|text| {
                json!({"type": "user", "cwd": "/w/open", "timestamp": "2030-01-02T10:00:00.000Z", "sessionId": SESSION,
                    "agentId": "7", "isSidechain": true, "uuid": text, "message": {"role": "user", "content": text}})
            });
            std::fs::write(&file, said.map(|line| format!("{line}\n")).concat()).unwrap();
            let env = crate::context::Env { home: home.clone(), ..Default::default() };
            let (settings, policy, ctx) = (Settings::default(), Policy::default(), Ctx::new(env, None));
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let request = SearchRequest { queries: vec!["invoice".into()], is_own: true, ..SearchRequest::default() };
            let got = engine.search(&request).unwrap().weak;
            assert_eq!(got.len(), 1, "{got:?}");
            assert_eq!(got[0].reference, format!("claude:{SESSION}"));
            assert!(
                got[0].hits.iter().all(|hit| hit.subagent && hit.reference.starts_with("claude:agent-7@")),
                "{got:?}"
            );
            let by = got[0].spoken_by.as_ref().expect("the name of the subagent");
            assert_eq!((by.names[0].as_str(), &by.file), ("claude:agent-7", &file));
        }
    }

    /// The same tests with a database that has a log, which is what T3 Code uses. Such a
    /// database can be read in another way, so the others say nothing about it.
    mod with_a_log {
        macro_rules! again {
            ($($name:ident)*) => {
                $(#[test]
                fn $name() {
                    super::in_wal_mode(super::$name);
                })*
            };
        }
        again! {
            a_word_that_comes_before_the_last_check_hides_the_family
            a_word_that_comes_during_a_later_round_hides_what_was_found_before
            the_last_check_finds_a_thread_with_the_same_id_in_its_own_database
            a_record_of_two_threads_with_one_session_is_found_when_the_other_one_is_better
            two_threads_with_the_same_id_and_no_common_session_stay_two
            an_edited_fork_is_found_again_behind_another_one
            a_turn_is_hidden_when_any_link_said_during_the_request_that_nobody_typed_it
            a_turn_after_the_word_is_never_shown
            what_arrives_after_the_first_reading_changes_nothing_in_the_answer
            no_reading_of_the_last_check_uses_the_index
            several_threads_and_one_come_to_the_same_last_check
            a_new_title_takes_the_same_title_from_no_other_session
            a_turn_that_nobody_typed_does_not_push_out_another_conversation
            a_session_that_leaves_the_archive_before_the_last_check_is_not_shown_as_archived
            what_changed_before_the_last_check_is_put_in_order_again
        }
    }

    /// A title that a thread gets during the last check is not shown yet. Another session of the
    /// family that has the same title for long keeps it, also when both threads run one session.
    #[test]
    fn a_new_title_takes_the_same_title_from_no_other_session() {
        let other = SESSION.replace("001", "002");
        for is_one_session in [false, true] {
            let get = |reading: usize, ask: &serde_json::Value| {
                let home = tempfile::tempdir().unwrap();
                let _first = t3(home.path(), ".t3", &[["old", "wool"]]);
                let db = t3(home.path(), "second", &[["old", "wool"], ["fork", "wool"]]);
                let threads = "orchestration_v2_projection_threads";
                db.execute_batch(&format!("update {threads} set title = 'velvet' where thread_id = 'old'")).unwrap();
                let fork = json!({"forkedFrom": {"type": "thread", "threadId": "old"}}).to_string();
                db.execute(&format!("update {threads} set payload_json = ?1 where thread_id = 'fork'"), [fork])
                    .unwrap();
                if is_one_session {
                    // The session takes its title from the last link, and this is the one of the old thread.
                    let links = "orchestration_v2_projection_provider_threads";
                    db.execute_batch(&format!(
                        "update {links} set payload_json = replace(payload_json, '{other}', '{SESSION}');
                         update {links} set rowid = 9 where thread_id = 'old'"
                    ))
                    .unwrap();
                }
                for session in [SESSION, &other] {
                    let said = json!({"type": "user", "cwd": "/w/open", "timestamp": "2030-01-02T10:00:01.000Z",
                        "sessionId": session, "message": {"role": "user", "content": "a lantern"}});
                    let file = home.path().join(".claude/projects/p").join(session).with_extension("jsonl");
                    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                    std::fs::write(file, format!("{said}\n")).unwrap();
                }
                let write = move || {
                    let sql = format!("update {threads} set title = 'velvet' where thread_id = 'fork'");
                    db.execute_batch(&sql).unwrap();
                };
                Some(serde_json::to_string(&answer_at(reading, home.path(), ask.clone(), write)?).unwrap())
            };
            let show = |id: &str| json!({"version": 1, "show": {"ref": format!("claude:{id}")}});
            let search = json!({"version": 1, "search": {"queries": ["velvet"], "sources": ["claude"]}});
            let mut readings = 0;
            while let Some(shown) = get(readings, &show(SESSION)) {
                let at = format!("one session: {is_one_session}, before reading {readings}");
                assert!(shown.contains("velvet"), "{at}: {shown}");
                let found = get(readings, &search).unwrap();
                assert!(found.contains(SESSION), "{at}: {found}");
                if !is_one_session {
                    // Only a title that is in both readings is shown.
                    let is_early = readings < 2;
                    assert_eq!(get(readings, &show(&other)).unwrap().contains("velvet"), is_early, "{at}");
                    // The search was over before the last check.
                    assert!(!found.contains(&other), "{at}: {found}");
                }
                readings += 1;
            }
            assert!(readings >= 4, "{readings}");
        }
    }

    /// The injected turn must not take the only place in the answer.
    #[test]
    fn a_turn_that_nobody_typed_does_not_push_out_another_conversation() {
        for knows in [0, 1] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let threads = [["root", "wool"], ["other", "wool"]];
            let both = [t3(home, ".t3", &threads), t3(home, "second", &threads)];
            inject(&both[knows], "a lantern");
            claude(home, SESSION, "a lantern");
            let typed = "a lantern with many more words after it, so that it counts for less";
            claude(home, &SESSION.replace("001", "002"), typed);
            let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 1}});
            assert_eq!(texts(answer(home, ask, || ())), [typed], "database {knows}");
        }
    }

    #[test]
    fn a_session_that_leaves_the_archive_before_the_last_check_is_not_shown_as_archived() {
        for is_archived in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let home = home.path();
            let db = t3(home, ".t3", &[["t-1", "wool"]]);
            db.execute("update orchestration_v2_projection_threads set archived_at = '2030-01-03'", []).unwrap();
            claude(home, SESSION, "a lantern");
            let sql = "update orchestration_v2_projection_threads set archived_at = null where ?1";
            let ask = json!({"version": 1, "show": {"ref": format!("claude:{SESSION}")}});
            let got = answer(home, ask, move || assert!(db.execute(sql, [!is_archived]).is_ok()));
            assert_eq!(got.show.unwrap().archived, is_archived);
        }
    }

    #[test]
    fn what_changed_before_the_last_check_is_put_in_order_again() {
        let ask = || json!({"version": 1, "search": {"queries": ["lantern"]}});
        let long = "a lantern one with many more words after it, so that it counts for less";
        let first = [["t-1", "a lantern one"], ["t-2", "a lantern two"]];
        let home = tempfile::tempdir().unwrap();
        let db = t3(home.path(), ".t3", &first);
        assert_eq!(texts(answer(home.path(), ask(), || ())), ["a lantern one", "a lantern two"]);
        let got = texts(answer(home.path(), ask(), move || say(&db, "t-1", long)));
        assert_eq!(got, ["a lantern two", long]);

        // With the same score, the newest comes first.
        let home = tempfile::tempdir().unwrap();
        let db = t3(home.path(), ".t3", &first);
        let sql = "update orchestration_v2_projection_messages set created_at = '2030-01-03T10:00:00Z'
             where thread_id = 't-2'";
        let got = texts(answer(home.path(), ask(), move || assert_eq!(db.execute(sql, []).unwrap(), 1)));
        assert_eq!(got, ["a lantern two", "a lantern one"]);
    }

    fn found(reference: &str, also: &[&str], score: f64) -> Found {
        Found {
            reference: reference.into(),
            also: also.iter().map(|s| s.to_string()).collect(),
            score,
            ..Found::default()
        }
    }

    #[test]
    fn the_same_counted_id_can_be_two_conversations() {
        let with = |reference: &str, mark: &str, score| Found { mark: mark.into(), ..found(reference, &[], score) };
        assert_eq!(join([with("goose:1", "a", 0.9), with("goose:1", "b", 0.8), with("goose:1", "a", 0.7)]).len(), 2);
        let uuid = "claude:5f0c2f8e-0000-4000-8000-000000000001";
        assert_eq!(join([with(uuid, "a", 0.9), with(uuid, "b", 0.8)]).len(), 1);
    }

    #[test]
    fn a_file_is_skipped_only_when_its_messages_are_certainly_older() {
        let unit = |changed| Unit {
            path: "/x".into(),
            root: "/".into(),
            place: Place::Default,
            size: 1,
            changed,
            pack: None,
            listed: Default::default(),
            ways: vec![],
            is_archived: false,
            tool: Default::default(),
        };
        let since = 100 * time::DAY_MS;
        for adapter in sources::builtin() {
            let own = matches!(adapter.id(), "claude" | "codex" | "pi");
            assert!(may_be_since(&*adapter, &unit(since), since));
            // The clock of the computer that wrote it can be ahead.
            assert!(may_be_since(&*adapter, &unit(since - time::DAY_MS), since));
            let skipped = !may_be_since(&*adapter, &unit(since - 2 * time::DAY_MS), since);
            assert!(skipped || !own, "{}", adapter.id());
            // The messages of these are in other files, or in the log of a database.
            assert!(!skipped || !matches!(adapter.id(), "cline" | "kimi" | "t3code" | "opencode"), "{}", adapter.id());
        }
    }

    thread_local! {
        static AGED: std::cell::RefCell<Option<(String, i64)>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn age_units(jobs: &mut [Job]) {
        AGED.with_borrow(|aged| {
            if let Some((needle, changed)) = aged {
                for (_, unit) in jobs.iter_mut() {
                    if unit.path.file_name().is_some_and(|n| n.to_string_lossy().contains(needle)) {
                        unit.changed = *changed;
                    }
                }
            }
        });
    }

    #[test]
    fn since_still_loads_older_parent_for_recent_subagent() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let since = time::now() - 10 * time::DAY_MS;
        let old_time = time::iso(since - 5 * time::DAY_MS);
        let new_time = time::iso(since + 5 * time::DAY_MS);
        let proj = home.join(".claude/projects/p");
        std::fs::create_dir_all(proj.join("parent1/subagents")).unwrap();
        std::fs::write(
            proj.join("parent1.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "user",
                    "cwd": "/w/parent",
                    "sessionId": "parent1",
                    "timestamp": old_time,
                    "message": {"role": "user", "content": "Initial parent setup"}
                })
            ),
        )
        .unwrap();
        std::fs::write(
            proj.join("parent1/subagents/agent-sub1.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "user",
                    "cwd": "/w/parent",
                    "sessionId": "parent1",
                    "agentId": "sub1",
                    "isSidechain": true,
                    "timestamp": new_time,
                    "message": {"role": "user", "content": "Recent subagent zeppelin finding"}
                })
            ),
        )
        .unwrap();
        let settings = Settings::default();
        let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
        let ctx = Ctx::new(env.clone(), None);
        let engine = Engine { settings: &settings, policy: &Policy::default(), ctx: &ctx };
        AGED.replace(Some(("parent1.jsonl".into(), since - 5 * time::DAY_MS)));
        let res = engine.search(&SearchRequest {
            queries: vec!["zeppelin".into()],
            since: Some(since),
            is_own: true,
            ..SearchRequest::default()
        });
        AGED.replace(None);
        let answer = res.unwrap();
        assert_eq!(answer.weak.len(), 1, "{answer:?}");
        assert_eq!(answer.weak[0].reference, "claude:parent1");
        assert!(!answer.weak[0].subagent);
        assert_eq!(answer.weak[0].title, "Initial parent setup");
    }

    #[test]
    fn older_excluded_parent_never_shows_for_recent_subagent_under_since() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let since = time::now() - 10 * time::DAY_MS;
        let old_time = time::iso(since - 5 * time::DAY_MS);
        let new_time = time::iso(since + 5 * time::DAY_MS);
        let proj = home.join(".claude/projects/p");
        for (parent, folder, text, sub) in [
            ("parent_open", "/w/open", "Open parent setup", "sub_open"),
            ("parent_secret", "/w/secret", "Secret parent Juniper Bay", "sub_secret"),
        ] {
            std::fs::create_dir_all(proj.join(format!("{parent}/subagents"))).unwrap();
            std::fs::write(
                proj.join(format!("{parent}.jsonl")),
                format!(
                    "{}\n",
                    serde_json::json!({
                        "type": "user",
                        "cwd": folder,
                        "sessionId": parent,
                        "timestamp": old_time,
                        "message": {"role": "user", "content": text}
                    })
                ),
            )
            .unwrap();
            std::fs::write(
                proj.join(format!("{parent}/subagents/agent-{sub}.jsonl")),
                format!(
                    "{}\n",
                    serde_json::json!({
                        "type": "user",
                        "cwd": "/w/open",
                        "sessionId": parent,
                        "agentId": sub,
                        "isSidechain": true,
                        "timestamp": new_time,
                        "message": {"role": "user", "content": "Recent subagent zeppelin finding"}
                    })
                ),
            )
            .unwrap();
        }
        let settings = Settings::default();
        let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
        let ctx = Ctx::new(env.clone(), None);
        let run = |policy: &Policy, req: SearchRequest| {
            let engine = Engine { settings: &settings, policy, ctx: &ctx };
            AGED.replace(Some(("parent_".into(), since - 5 * time::DAY_MS)));
            let res = engine.search(&req);
            AGED.replace(None);
            let ans = res.unwrap();
            let mut refs: Vec<String> = ans.conversations.into_iter().chain(ans.weak).map(|f| f.reference).collect();
            refs.sort();
            refs
        };
        let base = SearchRequest {
            queries: vec!["zeppelin".into()],
            since: Some(since),
            is_own: true,
            ..SearchRequest::default()
        };
        // Without exclusions, both older parents are loaded via `older` and promote their subagents.
        assert_eq!(run(&Policy::default(), base.clone()), ["claude:parent_open", "claude:parent_secret"]);
        // Folder exclusion on the older parent hides both the parent and its recent subagent.
        assert_eq!(
            run(&Policy::default(), SearchRequest { exclude_folders: vec!["/w/secret".into()], ..base.clone() }),
            ["claude:parent_open"]
        );
        // Conversation exclusion on the older parent hides both the parent and its recent subagent.
        assert_eq!(
            run(
                &Policy::default(),
                SearchRequest { exclude_conversations: vec!["claude:parent_secret".into()], ..base.clone() }
            ),
            ["claude:parent_open"]
        );
        // A serve exclusion list on the older parent also hides both the parent and its subagent.
        // Under a guarded policy (`serve` with exclusions), `is_own` is false so weak results are off
        // unless `subagents: true` is asked; with `subagents: true`, the secret subagent is still hidden.
        let rules_path = home.join("exclude.toml");
        std::fs::write(&rules_path, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        let serve =
            crate::config::Serve { exclude_file: rules_path.display().to_string(), ..crate::config::Serve::default() };
        let policy = Policy::new(&serve, &env).unwrap();
        assert_eq!(run(&policy, SearchRequest { subagents: true, is_own: false, ..base }), ["claude:agent-sub_open"]);
    }

    #[test]
    fn a_mark_is_joined_with_the_same_id_on_another_computer() {
        let with = |reference: &str, mark: &str| Found { mark: mark.into(), ..found(reference, &[], 0.5) };
        let one = [with("n:1~0123abcd", "a"), with("n:1~4567abcd", "b"), with("n:1", "a")];
        assert_eq!(
            join_hosts_for(
                vec![(&one[0], false), (&one[1], false), (&one[2], true)],
                crate::config::Sort::Score,
                |i| *i
            )
            .len(),
            2
        );
    }

    /// A row about the subagent `child`, from a computer that says who started it or not.
    fn agent_row(child: &str, says_parent: bool, more: &[&str]) -> Found {
        let hit = |text: &str| Hit {
            reference: "claude:agent-x@1".into(),
            time: Some("2030-01-02T10:00:00Z".into()),
            role: Role::User,
            text: text.into(),
            subagent: false,
        };
        Found {
            subagent: true,
            mark: "m".into(),
            parent_mark: says_parent.then(|| child.to_owned()),
            hits: std::iter::once(child).chain(more.iter().copied()).map(hit).collect(),
            ..found("claude:agent-x", &[], 0.5)
        }
    }

    /// Who is shown when these rows come from another computer each, the first from this one
    /// when `here` is set.
    fn joined(rows: &[Found], here: bool) -> Vec<(String, usize)> {
        let all: Vec<_> = rows.iter().enumerate().map(|(i, row)| (row, !here || i > 0, i)).collect();
        let mut out: Vec<_> = join_hosts_for(all, crate::config::Sort::Score, |x| (x.0, x.1))
            .iter()
            .map(|x| (x.0.hits[0].text.clone(), x.2))
            .collect();
        out.sort_unstable();
        out
    }

    /// Each side can be an older version, which does not send who started a subagent.
    #[test]
    fn a_subagent_is_joined_with_its_copy_whichever_version_sent_it() {
        for here in [true, false] {
            for (one, two) in [(true, true), (true, false), (false, true), (false, false)] {
                let rows = [agent_row("a", one, &[]), agent_row("a", two, &[])];
                assert_eq!(joined(&rows, here), [("a".into(), 0)], "{here} {one} {two}");
                // The other one can have an older state of it, or a newer one. When one of them
                // does not say who started it, that can as well be another subagent.
                let shown = if one && two { 1 } else { 2 };
                for (x, y) in [
                    (&["b"][..], &[][..]),
                    (&[], &["b"]),
                    (&["b"], &["c"]),
                    (&["b", "b"], &["b"]),
                    (&["a", "b"], &["b", "b"]),
                ] {
                    let rows = [agent_row("a", one, x), agent_row("a", two, y)];
                    assert_eq!(joined(&rows, here).len(), shown, "{here} {one} {two} {x:?} {y:?}");
                }
                let mut rows = [agent_row("a", one, &["b", "c"]), agent_row("a", two, &["c", "b"])];
                assert_eq!(joined(&rows, here), [("a".into(), 0)], "{here} {one} {two}");
                // Nobody knows what the others are.
                rows.iter_mut().for_each(|row| row.more = 1);
                assert_eq!(joined(&rows, here).len(), shown, "{here} {one} {two}");
            }
        }
    }

    /// Two subagents with the same id and the same first message, in each order of the computers.
    #[test]
    fn a_subagent_does_not_hide_another_one_whichever_version_sent_it() {
        let (a, b) = (|says| agent_row("a", says, &[]), |says| agent_row("b", says, &[]));
        let names = |rows: &[Found], here| joined(rows, here).into_iter().map(|x| x.0).collect::<Vec<_>>();
        for here in [true, false] {
            for rows in [
                vec![a(false), a(true), b(true)],
                vec![a(true), a(false), b(true)],
                vec![a(true), b(true), a(false)],
                vec![b(true), a(true), a(false)],
                vec![b(true), a(false), a(true)],
                vec![a(false), b(true), a(true)],
                vec![a(true), b(true)],
                vec![a(false), b(true)],
                vec![a(true), b(false)],
                vec![a(false), b(false)],
                vec![a(false), b(false), b(true)],
                vec![a(false), b(true), a(false), b(false), a(true)],
            ] {
                let who: Vec<_> = rows.iter().map(|r| (&r.parent_mark, &r.hits[0].text)).collect();
                assert_eq!(names(&rows, here), ["a", "b"], "{here} {who:?}");
            }
        }
        // All that was found is in both, so nothing tells whose copy the last one is.
        let mut rows = [a(true), b(true), a(false)];
        rows.iter_mut().for_each(|r| r.hits[0].text = "the same start".into());
        assert_eq!(joined(&rows, true).len(), 3);
        // Two rows of one computer are two subagents.
        let rows = [(a(true), false), (a(false), false)];
        assert_eq!(join_hosts_for(rows.to_vec(), crate::config::Sort::Score, |x| (&x.0, x.1)).len(), 2);
    }

    #[test]
    fn a_live_record_is_not_archived_by_its_old_copy() {
        let old = Found { archived: true, more: 1, ..found("claude:a", &[], 0.9) };
        let live = Found { more: 5, ..found("claude:a", &[], 0.8) };
        let got = join([old, live]);
        assert_eq!((got.len(), got[0].archived, got[0].more), (1, false, 5));
    }

    #[test]
    fn another_computer_cannot_replace_or_change_a_record() {
        let mark = |mut f: Found| {
            f.mark = "m".into();
            f
        };
        let own = mark(found("claude:a", &[], 0.5));
        let copy = Found { link: Some("evil".into()), ..mark(found("claude:a", &["claude:b"], 9.0)) };
        let claims = mark(found("claude:e", &["claude:a", "claude:b"], 8.0));
        let own_b = mark(found("claude:b", &[], 0.4));
        let got = join_hosts_for(
            vec![(copy, true), (own.clone(), false), (claims, true), (own_b.clone(), false)],
            crate::config::Sort::Score,
            |x| (&x.0, x.1),
        );
        let refs: Vec<_> = got.iter().map(|x| (x.0.reference.as_str(), x.1)).collect();
        assert_eq!(refs, [("claude:e", true), ("claude:a", false), ("claude:b", false)]);
        assert_eq!((&got[1].0, &got[2].0), (&own, &own_b));
    }

    #[test]
    fn another_computer_cannot_replace_local_under_date_or_oldest() {
        let hit = |t: &str| Hit {
            reference: "claude:a@1".into(),
            time: Some(t.into()),
            role: Role::User,
            text: "lantern".into(),
            subagent: false,
        };
        let local = Found {
            title: "local title".into(),
            mark: "m1".into(),
            hits: vec![hit("2025-01-01T10:00:00.000Z")],
            ..found("claude:a", &[], 0.5)
        };
        let remote_newer = Found {
            title: "spoofed remote title".into(),
            link: Some("https://evil.example".into()),
            mark: "m1".into(),
            hits: vec![hit("2031-01-01T10:00:00.000Z")],
            ..found("claude:a", &[], 9.0)
        };
        let remote_older = Found {
            title: "spoofed old remote title".into(),
            mark: "m1".into(),
            hits: vec![hit("2019-01-01T10:00:00.000Z")],
            ..found("claude:a", &[], 9.0)
        };
        for sort in [crate::config::Sort::Score, crate::config::Sort::Date, crate::config::Sort::Oldest] {
            let got = join_hosts_for(
                vec![(remote_newer.clone(), true), (remote_older.clone(), true), (local.clone(), false)],
                sort,
                |x| (&x.0, x.1),
            );
            assert_eq!(got.len(), 1, "sort={sort:?}");
            assert!(!got[0].1, "remote replaced local under sort={sort:?}");
            assert_eq!(got[0].0.title, "local title", "sort={sort:?}");
            assert_eq!(got[0].0.link, None, "sort={sort:?}");
        }
    }

    #[test]
    fn records_with_a_common_name_become_one() {
        let mut link = found("t3code:t", &[], 0.5);
        link.link = Some("open".into());
        let got = join([
            found("claude:a", &["t3code:t"], 0.9),
            found("claude:z", &[], 0.8),
            found("codex:b", &["t3code:t"], 0.7),
            link,
        ]);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].reference.as_str(), got[0].link.as_deref()), ("claude:a", Some("open")));
        assert_eq!(got[0].also, ["t3code:t", "codex:b"]);
    }

    #[test]
    fn a_late_record_connects_two_earlier_ones() {
        let got = join([
            found("a:1", &[], 0.9),
            found("b:1", &[], 0.8),
            found("c:1", &["a:1", "b:1"], 0.7),
            found("b:1", &[], 0.1),
        ]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].also, ["b:1", "c:1"]);
    }

    #[test]
    fn recent_is_refused_when_the_policy_has_restrictions() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let _db = t3(home, ".t3", &[["t1", "a lantern open"]]);
        let list = home.join("rules.toml");
        std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        let mut settings = Settings::default();
        settings.serve.exclude_file = list.display().to_string();
        let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let eng = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let err = eng.recent(&SearchRequest::default(), crate::config::Sort::Date).unwrap_err();
        assert_eq!(err.code, Code::Refused, "{err:?}");
    }

    /// Deterministic tests for all three silent-drop sites under `EMFILE`:
    /// 1 = `early`, 2/3 = `check_unit_members` (T3 DB & Claude file), 4 = `newly_linked`.
    /// Transient `EMFILE` retries alone and succeeds; persistent `EMFILE` returns one
    /// general error for the whole request (both `search` and `show`).
    #[test]
    fn emfile_in_early_check_and_newly_linked_retries_then_returns_general_error() {
        let line = json!({
            "type": "user",
            "sessionId": SESSION,
            "cwd": "/w/open",
            "timestamp": "2030-01-01T00:00:01Z",
            "message": {"role": "user", "content": "a lantern"}
        });
        let asks = [
            ("search", json!({"version": 1, "search": {"queries": ["lantern"], "limit": 10}})),
            ("show", json!({"version": 1, "show": {"ref": format!("claude:{SESSION}"), "before": 5, "after": 5}})),
        ];
        // Reading numbers in `check_family_fresh` + `newly_linked`:
        // 1 = `early` (Claude file), 2 = T3 DB check, 3 = Claude file check, 4 = `newly_linked`.
        for (place, reading) in [("early", 1usize), ("check_db", 2), ("check_file", 3), ("newly_linked", 4)] {
            for (kind, ask) in &asks {
                let home = tempfile::tempdir().unwrap();
                let _db = t3(home.path(), ".t3", &[["root", "wool"]]);
                let file = home.path().join(".claude/projects/p").join(SESSION).with_extension("jsonl");
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, format!("{line}\n")).unwrap();

                // Persistent EMFILE -> general error, never a silent drop or empty answer.
                let resp = answer_at(reading, home.path(), ask.clone(), || {
                    crate::db::clear_last_conn();
                    crate::handles::drain_waiting();
                    crate::handles::inject_emfile(100);
                });
                crate::handles::inject_emfile(0);
                let resp = resp.unwrap_or_else(|| panic!("{place} ({kind}): reading {reading} was not reached"));
                let err = resp
                    .error
                    .as_ref()
                    .unwrap_or_else(|| panic!("{place} ({kind}): expected general error, got {resp:?}"));
                assert_eq!(err.code, Code::Broken, "{place} ({kind}): {err:?}");
                assert_eq!(err.message, crate::handles::TOO_MANY_OPEN_FILES, "{place} ({kind}): {err:?}");

                // Transient EMFILE (first open fails, retry succeeds) -> full answer returned.
                let resp_ok = answer_at(reading, home.path(), ask.clone(), || {
                    crate::db::clear_last_conn();
                    crate::handles::drain_waiting();
                    crate::handles::inject_emfile(1);
                });
                crate::handles::inject_emfile(0);
                let resp_ok =
                    resp_ok.unwrap_or_else(|| panic!("{place} ({kind}): transient reading {reading} not reached"));
                assert!(resp_ok.error.is_none(), "{place} ({kind}): transient retry failed: {:?}", resp_ok.error);
                if *kind == "search" {
                    let convs = &resp_ok.search.as_ref().unwrap().conversations;
                    assert_eq!(convs.len(), 1, "{place} ({kind}): transient retry dropped conversation");
                } else {
                    let show = resp_ok.show.as_ref().unwrap();
                    assert!(!show.messages.is_empty(), "{place} ({kind}): transient retry dropped messages");
                }
            }
        }
    }

    /// A file that the system refuses in the free places or in the second search ends the request
    /// with the error. Without it, the answer would say that nobody wrote about this.
    #[test]
    fn a_refused_file_in_the_second_search_is_an_error_and_not_an_empty_answer() {
        use crate::handles::{TOO_MANY_OPEN_FILES, inject_emfile};
        use crate::index::tests::{before, is_waiting};
        let dir = tempfile::tempdir().unwrap();
        let home = &*dir.path().canonicalize().unwrap();
        (0..3).for_each(|i| claude(home, &format!("a{i}"), &format!("payment declined while syncing {i}")));
        claude(home, "b", "Stripe webhook rejects the transaction");
        for i in 0..4 {
            claude(home, &format!("c{i}"), &format!("which card did you use {i}"));
            claude(home, &format!("d{i}"), &format!("where is the charge {i}"));
        }
        claude(home, "f", "la factura");
        let ask = |queries: &[&str]| json!({"version": 1, "search": {"queries": queries, "limit": 10}});
        let text = |answer: &crate::protocol::Response| serde_json::to_string(answer).unwrap();
        // The first one is found alone in a free place, and the other one by the looser rules.
        for (id, ask) in [("b", ask(&["payment declined", "card charge Stripe"])), ("f", ask(&["invoice"]))] {
            let path = home.join(".claude/projects/p").join(id).with_extension("jsonl");
            let refuse = || before("check", &path, || inject_emfile(100));
            let normal = answer(home, ask.clone(), || ());
            let weak = &normal.search.as_ref().unwrap().weak;
            assert!(weak.len() == 1 && weak[0].reference == format!("claude:{id}"), "the control: {weak:?}");
            // Refused again and again.
            refuse();
            refuse();
            let only_first = answer_with(|s| s.loose.below = 0, 0, home, ask.clone(), || ()).unwrap();
            assert!(only_first.error.is_none() && is_waiting(&path), "the control: the first search does not check it");
            let got = answer_at(ROUND_1, home, ask.clone(), || ()).unwrap();
            inject_emfile(0);
            let error = got.error.as_ref().unwrap_or_else(|| panic!("{id}: {}", text(&got)));
            assert_eq!((error.code, error.message.as_str()), (Code::Broken, TOO_MANY_OPEN_FILES), "{id}");
            assert!(!is_waiting(&path) && got.search.is_none(), "{id}");
            // Only once.
            refuse();
            assert_eq!(text(&answer(home, ask, || ())), text(&normal), "{id}");
            assert!(!is_waiting(&path), "{id}");
        }
    }

    /// The same for each reading of the last check of a weak result, and of the links after it.
    #[test]
    fn a_refused_file_in_the_last_check_of_a_weak_result_is_an_error() {
        use crate::handles::{TOO_MANY_OPEN_FILES, inject_emfile};
        let home = tempfile::tempdir().unwrap();
        let _db = t3(home.path(), ".t3", &[["root", "wool"]]);
        claude(home.path(), SESSION, "la factura");
        let ask = json!({"version": 1, "search": {"queries": ["invoice"], "limit": 10}});
        let text = |answer: &crate::protocol::Response| serde_json::to_string(answer).unwrap();
        let normal = answer(home.path(), ask.clone(), || ());
        assert_eq!(normal.search.as_ref().unwrap().weak.len(), 1, "the control: {}", text(&normal));
        let refused = |reading: usize, count: usize| {
            let got = answer_at(reading, home.path(), ask.clone(), move || {
                crate::db::clear_last_conn();
                crate::handles::drain_waiting();
                inject_emfile(count);
            });
            inject_emfile(0);
            got
        };
        let mut readings = 0;
        while let Some(got) = refused(readings, 100) {
            let error = got.error.as_ref().unwrap_or_else(|| panic!("{readings}: {}", text(&got)));
            assert_eq!((error.code, error.message.as_str()), (Code::Broken, TOO_MANY_OPEN_FILES), "{readings}");
            assert_eq!(text(&refused(readings, 1).unwrap()), text(&normal), "{readings}");
            readings += 1;
        }
        // The start of the last check and its three readings, and the links.
        assert_eq!(readings, 5);
    }

    /// The last look for a name that is not there: the system refuses to open a file, and that
    /// is not data that cannot be read.
    #[test]
    fn a_refused_file_is_not_a_damaged_one_when_nothing_has_the_name() {
        let ask = json!({"version": 1, "show": {"ref": "claude:nothing"}});
        for (count, want) in [(1, "not_found"), (100, crate::handles::TOO_MANY_OPEN_FILES)] {
            let home = tempfile::tempdir().unwrap();
            let _db = t3(home.path(), ".t3", &[["root", "wool"]]);
            claude(home.path(), SESSION, "a lantern");
            let got = answer(home.path(), ask.clone(), move || {
                crate::db::clear_last_conn();
                crate::handles::drain_waiting();
                crate::handles::inject_emfile(count);
            });
            crate::handles::inject_emfile(0);
            let got = serde_json::to_string(&got).unwrap();
            assert!(got.contains(want), "{count} refused: {got}");
        }
    }

    /// Without a list, no gate checks the answer, and the last look at T3 Code decides. The
    /// system refuses each opening in turn, on any thread, and with a list too. That is never told as something that is damaged or
    /// not there, and nothing is left out without a word.
    #[test]
    fn a_refused_file_gives_the_whole_answer_or_the_error_also_without_a_list() {
        use crate::handles::{TOO_MANY_OPEN_FILES, drain_waiting, inject_emfile_under, injected_under};
        type Rule = fn(&mut crate::config::Serve);
        let rules: [(&str, Rule); 5] = [
            ("a list", |s| s.exclude_file = "~/exclude.toml".into()),
            ("a folder", |s| s.only_under = vec!["/".into()]),
            ("no archive", |s| s.archive = false),
            ("no subagents", |s| s.subagents = false),
            ("no hidden texts", |s| s.hidden = false),
        ];
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let db = t3(home, ".t3", &[["root", "a lantern of the thread"], ["next", "wool"], ["last", "wool"]]);
        // A list hears this too, and without an index all of the table is read.
        db.execute_batch("create table notes(thread_id text, body text); insert into notes values('root', 'wool');")
            .unwrap();
        std::fs::write(home.join("exclude.toml"), "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        claude(home, SESSION, "a lantern of the session");
        claude(home, &SESSION.replace("001", "009"), "a lantern alone");
        let show = |name: &str| json!({"version": 1, "show": {"ref": name}});
        let asks = [
            json!({"version": 1, "search": {"queries": ["lantern"], "limit": 10}}),
            show("t3code:root"),
            show(&format!("claude:{SESSION}")),
        ];
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        let mut wrong = Vec::new();
        let cases = rules.iter().flat_map(|rule| asks.iter().map(move |ask| (rule, ask)));
        for (((name, set), ask), threads) in cases.flat_map(|case| [1, 4].map(|threads| (case, threads))) {
            let rule = format!("{name}, {threads} threads");
            let mut settings = Settings::default();
            settings.search.threads = threads;
            settings.serve.hidden = true;
            set(&mut settings.serve);
            let answer = |opens: usize, count: usize| {
                crate::db::clear_last_conn();
                drain_waiting();
                inject_emfile_under(home, opens, count);
                let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                let answer = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
                (answer, injected_under(home))
            };
            let want = answer(0, 0).0;
            assert!(want.error.is_none(), "the control: {rule}, {ask}: {want:?}");
            let want = serde_json::to_string(&want).unwrap();
            for (count, is_transient) in [(1, true), (3, false), (10_000, false)] {
                let mut errors = 0;
                for opens in 0.. {
                    let (got, left) = answer(opens, count);
                    if left.0 > 0 || left == (0, count) {
                        assert!(opens > 1, "the control: {rule}, {ask}: some files were refused");
                        break;
                    }
                    let is_told = got.error.as_ref().is_some_and(|e| e.message == TOO_MANY_OPEN_FILES);
                    errors += usize::from(is_told);
                    let got = serde_json::to_string(&got).unwrap();
                    // With a list, the first look at the stores ends the request at once.
                    if got != want && (!is_told || is_transient && *name != "a list") {
                        wrong.push(format!("{rule}, {ask}: {count} refused after {opens}: {got}"));
                    }
                }
                assert!(errors > 0 || count < 10_000, "the control: {rule}, {ask}: some requests fail");
            }
        }
        assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
    }

    /// The same for the other copies of a conversation. One that the system refuses has no message,
    /// and a copy without a message hides the conversation, so it must be read again.
    #[test]
    fn a_refused_copy_is_no_copy_without_a_message() {
        use crate::handles::{TOO_MANY_OPEN_FILES, drain_waiting, inject_emfile_under, injected_under};
        type Rule = fn(&mut crate::config::Serve);
        let rules: [(&str, Rule); 4] = [
            ("a folder", |s| s.only_under = vec!["/".into()]),
            ("no subagents", |s| s.subagents = false),
            ("no archive and a folder", |s| (s.archive, s.only_under) = (false, vec!["/".into()])),
            ("a list", |s| (s.exclude_file, s.only_under) = ("~/exclude.toml".into(), vec!["/".into()])),
        ];
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        std::fs::write(home.join("exclude.toml"), "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        let sessions: Vec<String> = (1..=3).map(|n| SESSION.replace("001", &format!("00{n}"))).collect();
        let (first, more) = (home.join(".claude/projects/p"), [home.join(".claude/projects/q"), home.join("attic")]);
        for (n, session) in sessions.iter().enumerate() {
            claude(home, session, &format!("a lantern {n}"));
            let name = Path::new(session).with_extension("jsonl");
            for folder in &more {
                std::fs::create_dir_all(folder).unwrap();
                std::fs::copy(first.join(&name), folder.join(&name)).unwrap();
            }
        }
        // This copy has only what a caller must ask for.
        let result = json!({"type": "user", "cwd": "/w/open", "timestamp": "2030-01-02T10:00:00.000Z",
            "sessionId": sessions[0], "message": {"role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "t", "content": "wool"}]}});
        std::fs::write(more[1].join(&sessions[0]).with_extension("jsonl"), format!("{result}\n")).unwrap();
        let asks = [
            json!({"version": 1, "search": {"queries": ["lantern"], "limit": 10}}),
            json!({"version": 1, "search": {"queries": ["lantern"], "limit": 10, "archived": "exclude"}}),
            json!({"version": 1, "show": {"ref": format!("claude:{}", sessions[0])}}),
            json!({"version": 1, "show": {"ref": format!("claude:{}", sessions[1])}}),
        ];
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        let mut wrong = Vec::new();
        let cases = rules.iter().flat_map(|rule| asks.iter().map(move |ask| (rule, ask)));
        for (((name, set), ask), threads) in cases.flat_map(|case| [1, 4].map(|threads| (case, threads))) {
            let mut settings: Settings =
                toml::from_str("[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n").unwrap();
            settings.search.threads = threads;
            settings.serve.hidden = true;
            set(&mut settings.serve);
            let answer = |opens: usize, count: usize| {
                crate::db::clear_last_conn();
                drain_waiting();
                inject_emfile_under(home, opens, count);
                let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                let answer = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
                (answer, injected_under(home))
            };
            let want = answer(0, 0).0;
            let is_all = want.search.as_ref().is_none_or(|s| s.conversations.len() == sessions.len());
            assert!(want.error.is_none() && is_all, "the control: {name}, {ask}: {want:?}");
            let want = serde_json::to_string(&want).unwrap();
            for (count, is_transient) in [(1, true), (3, false), (10_000, false)] {
                for opens in 0.. {
                    let (got, left) = answer(opens, count);
                    if left.0 > 0 || left == (0, count) {
                        assert!(opens > 1, "the control: {name}, {ask}: some files were refused");
                        break;
                    }
                    let is_told = got.error.as_ref().is_some_and(|e| e.message == TOO_MANY_OPEN_FILES);
                    let got = serde_json::to_string(&got).unwrap();
                    if got != want && (!is_told || is_transient && *name != "a list") {
                        wrong.push(format!("{name}, {threads} threads, {ask}: {count} refused after {opens}: {got}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
    }

    /// The same for a transcript that another thread reads.
    #[test]
    fn a_transcript_that_the_system_refuses_is_read_again_also_without_a_list() {
        use crate::handles::{TOO_MANY_OPEN_FILES, inject_emfile};
        use crate::index::tests::{before, is_waiting};
        let home = tempfile::tempdir().unwrap();
        let home = &*home.path().canonicalize().unwrap();
        claude(home, SESSION, "a lantern of the session");
        claude(home, &SESSION.replace("001", "009"), "a lantern alone");
        let path = home.join(".claude/projects/p").join(SESSION).with_extension("jsonl");
        let mut settings = Settings::default();
        settings.search.threads = 2;
        settings.serve.only_under = vec!["/".into()];
        // With the index, a test can act before a file is opened.
        settings.serve.index = home.join("index").display().to_string();
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        let answer = |settings: &Settings| {
            let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 10}}).to_string();
            let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
            crate::serve::answer(ask.as_bytes(), settings, &options, env)
        };
        let want = answer(&settings);
        assert_eq!(want.search.as_ref().unwrap().conversations.len(), 2, "the control: {want:?}");
        before("state", &path, || inject_emfile(100));
        let text = |answer| serde_json::to_string::<crate::protocol::Response>(&answer).unwrap();
        assert_eq!(text(answer(&settings)), text(want));
        assert!(!is_waiting(&path), "the control: it was refused");
        // Each try reads it twice, because a transcript without a message can be a copy to judge.
        (0..4).for_each(|_| before("state", &path, || inject_emfile(100)));
        let got = answer(&settings);
        assert!(!is_waiting(&path), "the control: it was refused twice");
        assert_eq!(got.error.map(|e| e.message).as_deref(), Some(TOO_MANY_OPEN_FILES));
        // The second try has only the time that is left of the request.
        settings.serve.max_seconds = 2;
        let start = std::time::Instant::now();
        (0..2).for_each(|_| before("state", &path, || inject_emfile(100)));
        before("state", &path, || std::thread::sleep(Duration::from_millis(2100)));
        let got = answer(&settings);
        assert!(!is_waiting(&path) && start.elapsed() < Duration::from_secs(20), "the control: it was read twice");
        assert_eq!(got.error.map(|e| e.message).as_deref(), Some(TOO_MANY_OPEN_FILES), "{:?}", got.search);
    }

    /// A WAL database whose folder is read-only (no `-shm` can be created) fails with
    /// `SQLITE_CANTOPEN` even though the database file itself is readable. It must NOT be
    /// misclassified as FD exhaustion and must not block other healthy sources.
    #[test]
    fn unopenable_wal_db_in_readonly_folder_does_not_report_fd_exhaustion() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let oc_dir = home.path().join(".local/share/opencode");
        std::fs::create_dir_all(&oc_dir).unwrap();
        let db_path = oc_dir.join("opencode.db");
        {
            let db = Connection::open(&db_path).unwrap();
            db.execute_batch(
                "pragma journal_mode = wal;
                 create table session(id text primary key, title text, directory text, time_created integer, time_updated integer);
                 insert into session values('s1', 't', '/w/open', 1, 1);",
            )
            .unwrap();
        }
        // Snapshot db + wal bytes, remove -shm, rewrite db + wal, then make folder read-only.
        let db_bytes = std::fs::read(&db_path).unwrap();
        let wal_path = oc_dir.join("opencode.db-wal");
        let wal_bytes = if wal_path.exists() { std::fs::read(&wal_path).unwrap() } else { vec![0u8; 32] };
        let _ = std::fs::remove_file(oc_dir.join("opencode.db-shm"));
        std::fs::write(&db_path, &db_bytes).unwrap();
        std::fs::write(&wal_path, &wal_bytes).unwrap();
        std::fs::set_permissions(&oc_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        struct Restore(std::path::PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let _restore = Restore(oc_dir.clone());

        claude(home.path(), SESSION, "a visible lantern");
        let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 10}});
        let mut settings = Settings::default();
        settings.search.threads = 2;
        let list = home.path().join("list.toml");
        std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        settings.serve.exclude_file = list.display().to_string();
        settings.serve.hidden = false;
        let env = crate::context::Env { home: home.path().to_owned(), ..Default::default() };
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        let resp = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
        assert!(resp.error.is_none(), "healthy Claude source must not fail with error: {:?}", resp.error);
        let convs = &resp.search.as_ref().unwrap().conversations;
        assert_eq!(convs.len(), 1, "healthy Claude session must stay visible");
    }

    /// When the time ends while `show` asks T3 Code for the last time, the error says so. Another one
    /// would tell a person not to ask again.
    #[test]
    fn a_show_that_ends_in_its_last_look_says_that_the_time_is_over() {
        let list: Rule = |s| s.serve.exclude_file = "~/list.toml".into();
        // How often each rule reads the links before that.
        for (what, rule, before) in [("a list", list, 0), ("no archive", |s| s.serve.archive = false, 1)] {
            for name in ["claude:nobody", "t3code:root"] {
                // On a busy computer, the time can be over before the last look. Then there is more.
                let ends_there = [1, 8, 60].into_iter().any(|seconds| {
                    let home = tempfile::tempdir().unwrap();
                    let db = t3(home.path(), ".t3", &[["root", "Juniper Bay"]]);
                    db.execute(&format!("update {THREADS} set archived_at = '2030-01-02'"), []).unwrap();
                    std::fs::write(home.path().join("list.toml"), "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
                    let mut settings = Settings::default();
                    rule(&mut settings);
                    let env = crate::context::Env { home: home.path().to_owned(), ..Default::default() };
                    let policy = Policy::new(&settings.serve, &env).unwrap();
                    let end = std::time::Instant::now() + Duration::from_secs(seconds);
                    let ctx = Ctx::new(env, Some(end));
                    let wait = move || {
                        std::thread::sleep(end.saturating_duration_since(std::time::Instant::now()));
                    };
                    WRITE.set(Some((before, Box::new(wait))));
                    let ask = ShowRequest { reference: name.into(), ..ShowRequest::default() };
                    let shown = Engine { settings: &settings, policy: &policy, ctx: &ctx }.show(&ask);
                    let error = shown.expect_err("a hidden or missing conversation");
                    assert_eq!((error.code, error.message.as_str()), (Code::Broken, LATE), "{what}, {name}");
                    WRITE.take().is_none()
                });
                assert!(ends_there, "the control: {what}, {name}");
            }
        }
    }

    thread_local! {
        /// How many rounds the searches of this thread took.
        pub(super) static ROUNDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// In place of [`MAX_KEPT`] for one round, which no small store reaches.
        pub(super) static MOST_KEPT: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_KEPT) };
    }

    const OPENCODE_AT: &str = ".local/share/opencode/opencode.db";
    const T3_AT: &str = ".t3/userdata/statev2.sqlite";

    /// Three sessions of OpenCode. One is visible, and two have a word of the list: in the output
    /// of a tool, which only the check reads, or in a text.
    fn opencode_with_a_hidden_word(home: &Path) -> PathBuf {
        let path = home.join(OPENCODE_AT);
        let db = open(path.clone());
        db.execute_batch(
            r#"create table session(id text primary key, parent_id text, directory text, title text,
                   time_created integer, time_updated integer, time_archived integer);
               create table message(id text primary key, session_id text, time_created integer, data text);
               create table part(id text primary key, message_id text, session_id text, time_created integer,
                   data text);"#,
        )
        .unwrap();
        let text = |text: &str| json!({"type": "text", "text": text}).to_string();
        let output = json!({"type": "tool", "tool": "bash", "callID": "c", "state":
            {"status": "completed", "input": {"command": "ls"}, "output": "Juniper Bay"}});
        let all = [
            ("open", vec![text("a lantern")]),
            ("tool", vec![text("an orchid"), output.to_string()]),
            ("text", vec![text("a violet at Juniper Bay")]),
        ];
        for (id, parts) in all {
            db.execute("insert into session values(?1, null, '/w/open', 'cart', 1, 1, null)", [id]).unwrap();
            let user = r#"{"role":"user","time":{"created":1893578400000}}"#;
            db.execute("insert into message values(?1, ?1, 1, ?2)", [id, user]).unwrap();
            for (n, part) in parts.iter().enumerate() {
                db.execute("insert into part values(?1 || ?2, ?1, ?1, ?2, ?3)", (id, n as i64, part)).unwrap();
            }
        }
        path
    }

    /// Answers with a list of the word above, on this thread alone.
    fn ask_with_list(home: &Path, ask: &serde_json::Value) -> crate::protocol::Response {
        ask_with_threads(1, home, ask)
    }

    fn ask_with_threads(threads: usize, home: &Path, ask: &serde_json::Value) -> crate::protocol::Response {
        let list = home.join("list.toml");
        std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        let mut settings = Settings::default();
        settings.search.threads = threads;
        settings.serve.exclude_file = list.display().to_string();
        let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
        let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
        let mut ask = ask.clone();
        ask["version"] = json!(1);
        crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env)
    }

    fn search_for(word: &str) -> serde_json::Value {
        json!({"search": {"queries": [word]}})
    }

    /// The names in an answer to a search, and whether it says that something is missing.
    fn found_and_told(answer: &crate::protocol::Response) -> (Vec<String>, bool) {
        let search = answer.search.as_ref().unwrap_or_else(|| panic!("{answer:?}"));
        let is_told = search.searched.warnings.iter().any(|w| w.message == UNCHECKED);
        assert_eq!(search.searched.incomplete, is_told, "{answer:?}");
        (search.conversations.iter().map(|c| c.reference.clone()).collect(), is_told)
    }

    /// Another program locks the database when the first check begins, for this many
    /// milliseconds or until the answer.
    fn lock_for(path: &Path, millis: Option<u64>) {
        lock_at(FIRST_CHECK, path, millis);
    }

    fn lock_at(moment: usize, path: &Path, millis: Option<u64>) {
        let path = path.to_owned();
        let write = move || {
            let db = Connection::open(&path).unwrap();
            db.execute_batch("begin exclusive").unwrap();
            // Without a time, the program that has the lock ends after the test.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(millis.unwrap_or(20_000)));
                drop(db);
            });
        };
        WRITE.set(Some((moment, Box::new(write))));
    }

    /// Whether the answer says that something is missing depends on the lock, and not on what
    /// matches. What is hidden is never shown.
    #[test]
    fn a_warning_about_a_lock_does_not_depend_on_what_matches() {
        const SHORT: Option<u64> = Some(1500);
        // Long enough that nobody waits for its end. On a busy computer it can be over all the
        // same before somebody looks. Then nothing is missing, and the request is made again.
        const LONG: Option<u64> = Some(7000);
        let tries = |millis| if millis == LONG { 3 } else { 1 };
        let words = ["lantern", "orchid", "violet", "nothing"];
        let run = |millis: Option<u64>, word: &str| {
            let home = tempfile::tempdir().unwrap();
            let path = opencode_with_a_hidden_word(home.path());
            lock_for(&path, millis);
            let (found, is_told) = found_and_told(&ask_with_list(home.path(), &search_for(word)));
            assert!(WRITE.take().is_none(), "nothing was locked");
            let is_visible = word == "lantern";
            let wanted = if is_visible { vec!["opencode:open".to_owned()] } else { vec![] };
            assert!(found == wanted || found.is_empty() && is_told, "{word}, {millis:?}: {found:?}, {is_told}");
            is_told
        };
        let show = |millis: Option<u64>| {
            let answers = ["open", "tool", "text", "nobody"].map(|id| {
                std::thread::spawn(move || {
                    let ask = || {
                        let home = tempfile::tempdir().unwrap();
                        lock_for(&opencode_with_a_hidden_word(home.path()), millis);
                        let shown = ask_with_list(home.path(), &json!({"show": {"ref": format!("opencode:{id}")}}));
                        shown.error.map(|e| (e.code, e.message))
                    };
                    let is_nothing_missing = |said: &Option<(Code, String)>| match said {
                        None => id == "open",
                        Some((code, why)) => id != "open" && *code == Code::NotFound && why == NOT_FOR_YOU,
                    };
                    let mut said = ask();
                    for _ in 1..tries(millis) {
                        if is_nothing_missing(&said) {
                            said = ask();
                        }
                    }
                    said
                })
            });
            let [open, hidden @ ..] = answers.map(|t| t.join().unwrap());
            let same = if millis == SHORT { (Code::NotFound, NOT_FOR_YOU) } else { (Code::Broken, UNCHECKED) };
            let same = Some((same.0, same.1.to_owned()));
            assert_eq!(open, same.clone().filter(|_| millis != SHORT), "{millis:?}");
            assert!(hidden.iter().all(|e| *e == same), "{millis:?}: {hidden:?}");
        };
        std::thread::scope(|scope| {
            for millis in [SHORT, Some(4500), Some(5000), Some(5100), LONG, None] {
                for word in words {
                    scope.spawn(move || {
                        let is_told = (0..tries(millis)).any(|_| run(millis, word));
                        // After 5 seconds nobody waits any more, so either can happen near that.
                        if !millis.is_some_and(|ms| (4500..=5100).contains(&ms)) {
                            assert_eq!(is_told, millis != SHORT, "{word}, {millis:?}");
                        }
                    });
                }
            }
            for millis in [SHORT, LONG, None] {
                scope.spawn(move || show(millis));
            }
        });
    }

    /// Another program puts this file in the place of the database when `from` begins, and the
    /// database is back when `to` begins.
    fn is_broken_between(path: PathBuf, from: usize, to: usize) {
        let away = path.with_extension("away");
        let write = move || {
            std::fs::rename(&path, &away).unwrap();
            std::fs::write(&path, "this is no database, and longer than the header of one: ".repeat(9)).unwrap();
            WRITE.set(Some((to, Box::new(move || std::fs::rename(&away, &path).unwrap()))));
        };
        WRITE.set(Some((from, Box::new(write))));
    }

    #[test]
    fn a_database_that_can_be_read_again_is_checked_once_more() {
        for (word, wanted) in [("lantern", vec!["opencode:open"]), ("orchid", vec![]), ("nothing", vec![])] {
            let home = tempfile::tempdir().unwrap();
            is_broken_between(opencode_with_a_hidden_word(home.path()), FIRST_CHECK, SECOND_TRY);
            let (found, is_told) = found_and_told(&ask_with_list(home.path(), &search_for(word)));
            assert!(WRITE.take().is_none());
            assert_eq!(found, wanted, "{word}");
            assert!(!is_told, "{word}");
        }
        for (id, wanted) in [("open", None), ("tool", Some(Code::NotFound)), ("nobody", Some(Code::NotFound))] {
            let home = tempfile::tempdir().unwrap();
            is_broken_between(opencode_with_a_hidden_word(home.path()), FIRST_CHECK, SECOND_TRY);
            let answer = ask_with_list(home.path(), &json!({"show": {"ref": format!("opencode:{id}")}}));
            assert_eq!((WRITE.take().is_none(), answer.error.map(|e| e.code)), (true, wanted), "{id}");
        }
        // In the last check: 0 is its first try, 1 reads the texts of OpenCode, and 2 can be the
        // rest of this try or the second one.
        for (broken, at) in [("the texts", OPENCODE_AT), ("the thread", T3_AT)] {
            let home = tempfile::tempdir().unwrap();
            opencode_with_a_hidden_word(home.path());
            let db = t3(home.path(), ".t3", &[["root", "wool"]]);
            let link = json!({"nativeThreadRef": {"nativeId": "open"}}).to_string();
            let sql = "update orchestration_v2_projection_provider_threads set driver = 'opencode', payload_json = ?1";
            db.execute(sql, [link]).unwrap();
            drop(db);
            let search = search_for("lantern");
            let (wanted, _) = found_and_told(&ask_with_list(home.path(), &search));
            assert_eq!(wanted, ["opencode:open"], "the control");
            is_broken_between(home.path().join(at), LAST_CHECK, if at == T3_AT { 3 } else { 2 });
            assert_eq!(found_and_told(&ask_with_list(home.path(), &search)), (wanted, false), "{broken}");
            assert!(WRITE.take().is_none());
        }
    }

    /// Every reading before the last check fails once, also those of the threads that help.
    #[test]
    fn one_reading_that_fails_loses_no_conversation_without_a_word() {
        const VISIBLE: [&str; 3] = ["one", "two", "z\u{fc}rich"];
        let shapes = [
            ("an index", "create table notes(thread_id text, body text); create index i on notes(thread_id);"),
            ("no index", "create table notes(thread_id text, body text);"),
            ("no type", "create table notes(thread_id, body text);"),
        ];
        for ((shape, notes), workers) in shapes.into_iter().flat_map(|shape| [(shape, 1), (shape, 4)]) {
            let run = |later: Option<usize>| {
                let home = tempfile::tempdir().unwrap();
                let threads = VISIBLE.iter().chain(&["hidden"]).map(|id| [*id, "a lantern"]).collect::<Vec<_>>();
                let db = t3(home.path(), ".t3", &threads);
                db.execute_batch(notes).unwrap();
                for [id, _] in &threads {
                    let body = if *id == "hidden" { "Juniper Bay" } else { "wool" };
                    db.execute("insert into notes values(?1, ?2)", [id, &body]).unwrap();
                }
                drop(db);
                let path = home.path().join(T3_AT).canonicalize().unwrap();
                if let Some(later) = later {
                    let path = path.clone();
                    WRITE.set(Some((FIRST_CHECK, Box::new(move || crate::db::tests::fail_once(&path, later)))));
                }
                let (mut found, is_told) =
                    found_and_told(&ask_with_threads(workers, home.path(), &search_for("lantern")));
                assert!(WRITE.take().is_none());
                found.sort_unstable();
                (found, is_told, crate::db::tests::has_not_failed(&path))
            };
            let all: Vec<String> = VISIBLE.iter().map(|id| format!("t3code:{id}")).collect();
            assert_eq!(run(None), (all.clone(), false, false), "the control: {shape}, threads: {workers}");
            let mut failed = 0;
            loop {
                let (found, is_told, is_over) = run(Some(failed));
                assert!(is_told || found == all, "{shape}, threads: {workers}, reading {failed}: {found:?}");
                assert!(!found.contains(&"t3code:hidden".to_owned()), "{shape}, threads: {workers}, reading {failed}");
                if is_over {
                    break;
                }
                failed += 1;
            }
            assert!(failed > 3, "the control: {shape}, threads: {workers}, only {failed} readings");
        }
    }

    /// The second try has read it, and then another program puts a new file in its place.
    #[test]
    fn a_second_try_counts_only_for_the_file_from_the_start() {
        let show = json!({"show": {"ref": "opencode:open"}});
        for (is_replaced, ask) in
            [false, true].into_iter().flat_map(|r| [(r, search_for("lantern")), (r, show.clone())])
        {
            let home = tempfile::tempdir().unwrap();
            let path = opencode_with_a_hidden_word(home.path());
            let (away, copy) = (path.with_extension("away"), path.with_extension("copy"));
            std::fs::copy(&path, &copy).unwrap();
            let write = move || {
                std::fs::rename(&path, &away).unwrap();
                std::fs::write(&path, "no database, and longer than the header of one. ".repeat(9)).unwrap();
                let back = move || {
                    std::fs::rename(&away, &path).unwrap();
                    let replace: Write = Box::new(move || std::fs::rename(&copy, &path).unwrap());
                    WRITE.set(is_replaced.then_some((LAST_CHECK, replace)));
                };
                WRITE.set(Some((SECOND_TRY, Box::new(back))));
            };
            WRITE.set(Some((FIRST_CHECK, Box::new(write))));
            let answer = ask_with_list(home.path(), &ask);
            assert!(WRITE.take().is_none());
            if answer.search.is_some() {
                assert_eq!(
                    found_and_told(&answer),
                    (vec!["opencode:open".to_owned(); usize::from(!is_replaced)], false)
                );
            } else {
                let error = answer.error.map(|e| (e.code, e.message));
                assert_eq!(error, is_replaced.then(|| (Code::NotFound, NOT_FOR_YOU.to_owned())));
            }
        }
    }

    /// The survey knows only what was in the old file.
    #[test]
    fn a_database_that_is_another_file_at_the_end_is_told_whatever_matches() {
        for word in ["lantern", "orchid", "violet", "nothing"] {
            let home = tempfile::tempdir().unwrap();
            let path = opencode_with_a_hidden_word(home.path());
            let write = move || {
                let copy = path.with_extension("copy");
                std::fs::copy(&path, &copy).unwrap();
                std::fs::rename(&copy, &path).unwrap();
            };
            WRITE.set(Some((FIRST_CHECK, Box::new(write))));
            let (found, is_told) = found_and_told(&ask_with_list(home.path(), &search_for(word)));
            assert_eq!(found.len(), usize::from(word == "lantern"), "{word}");
            assert!(is_told, "{word}");
        }
    }

    /// Only the databases of the sources in the request count, with those that they depend on.
    #[test]
    fn a_locked_database_of_another_source_is_not_told() {
        for (source, wanted) in [("claude", false), ("opencode", true)] {
            let home = tempfile::tempdir().unwrap();
            session(home.path(), ".claude/projects/p", SESSION, "a lantern");
            lock_for(&opencode_with_a_hidden_word(home.path()), None);
            let mut ask = search_for("nothing");
            ask["search"]["sources"] = json!([source]);
            assert_eq!(found_and_told(&ask_with_list(home.path(), &ask)), (vec![], wanted), "{source}");
        }
    }

    /// Whether something hidden matches changes neither the answer nor a warning: not when the
    /// database is locked from the start, and not when the lock begins after all of them were asked.
    #[test]
    fn search_warning_under_locked_opencode_is_independent_of_matches() {
        let run = |moment: usize, word: &'static str, is_there: bool| {
            let home = tempfile::tempdir().unwrap();
            let path = opencode_with_a_hidden_word(home.path());
            let db = Connection::open(&path).unwrap();
            if is_there {
                // Now both hidden sessions match everything that the visible one does.
                let more = json!({"type": "text", "text": "a lantern"}).to_string();
                for id in ["tool", "text"] {
                    db.execute("insert into part values(?1 || 'more', ?1, ?1, 9, ?2)", [id, &more]).unwrap();
                }
            }
            drop(db);
            // The last check reads the visible one again because of its thread.
            let db = t3(home.path(), ".t3", &[["root", "wool"]]);
            let link = json!({"nativeThreadRef": {"nativeId": "open"}}).to_string();
            let sql = "update orchestration_v2_projection_provider_threads set driver = 'opencode', payload_json = ?1";
            db.execute(sql, [link]).unwrap();
            drop(db);
            lock_at(moment, &path, None);
            let answer = ask_with_list(home.path(), &search_for(word));
            assert!(WRITE.take().is_none(), "nothing was locked");
            let (_, is_told) = found_and_told(&answer);
            (serde_json::to_string(&answer.search).unwrap(), is_told)
        };
        std::thread::scope(|scope| {
            for moment in [FIRST_CHECK, LAST_CHECK] {
                let ask = |word, is_there| scope.spawn(move || run(moment, word, is_there));
                let same = [ask("nothing", false), ask("orchid", false), ask("violet", false)];
                let both = [ask("lantern", false), ask("lantern", true)];
                let [none, tool, text] = same.map(|t| t.join().unwrap());
                assert_eq!(none.1, moment == FIRST_CHECK, "the warning about a lock from the start");
                assert_eq!(none, tool, "a hidden word in a tool");
                assert_eq!(none, text, "a hidden word in a text");
                let [alone, beside] = both.map(|t| t.join().unwrap());
                assert_eq!(alone, beside, "a hidden match beside a visible one");
            }
        });
    }

    /// How often a search goes over what it found must not tell that something hidden matches.
    #[test]
    fn a_hidden_match_that_cannot_be_read_causes_no_more_rounds() {
        let rounds = |word: &str, is_broken: bool| {
            let home = tempfile::tempdir().unwrap();
            let path = opencode_with_a_hidden_word(home.path());
            if is_broken {
                is_broken_between(path, FIRST_CHECK, SECOND_TRY);
            }
            ROUNDS.set(0);
            assert_eq!(found_and_told(&ask_with_list(home.path(), &search_for(word))), (vec![], false), "{word}");
            assert!(WRITE.take().is_none());
            ROUNDS.get()
        };
        let none = rounds("nothing", false);
        assert!(none > 0);
        for word in ["nothing", "orchid", "violet"] {
            assert_eq!([rounds(word, false), rounds(word, true)], [none; 2], "{word}");
        }
    }

    /// The second pass must meet the same limit as the first one, and say so again.
    #[test]
    fn a_round_with_too_much_text_is_told_and_takes_nothing_else_away() {
        // With two wordings, the second one alone finds too much for the free places, and the
        // looser round does too. With one, only the looser round finds anything.
        for (queries, wanted) in [(&["lantern", "wool factura cedar"][..], 1), (&["la factura pagada dos veces"], 0)] {
            for is_broken in [false, true] {
                let home = tempfile::tempdir().unwrap();
                let path = opencode_with_a_hidden_word(home.path());
                for n in 2..8 {
                    let text =
                        if wanted == 0 { "the invoice was paid twice" } else { "a cart with wool and an invoice" };
                    session(home.path(), ".claude/projects/p", &SESSION.replace("001", &format!("{n:03}")), text);
                }
                if is_broken {
                    is_broken_between(path, FIRST_CHECK, SECOND_TRY);
                }
                let ask = |most: usize| {
                    MOST_KEPT.set(most);
                    let answer = ask_with_list(home.path(), &json!({"search": {"queries": queries}}));
                    MOST_KEPT.set(MAX_KEPT);
                    answer.search.unwrap_or_else(|| panic!("{queries:?}: {:?}", answer.error))
                };
                let little = ask(60);
                assert!(WRITE.take().is_none());
                assert_eq!(little.searched.weak, WeakCoverage::full(), "{queries:?}, {is_broken}");
                assert_eq!(little.conversations.len(), wanted, "{queries:?}, {is_broken}");
                let all = ask(MAX_KEPT);
                assert_eq!(all.searched.weak, WeakCoverage::default(), "the control: {queries:?}");
                assert!(all.conversations.len() == wanted && !all.weak.is_empty(), "the control: {all:?}");
            }
        }
    }

    /// The files of one conversation with this title, or another one, and these messages.
    fn files_of(tool: &str, title: Option<&str>, said: &[&str]) -> Vec<(String, String)> {
        let lines = |all: Vec<serde_json::Value>| all.iter().map(|line| format!("{line}\n")).collect::<String>();
        let each = |of: &dyn Fn(&str) -> serde_json::Value| said.iter().map(|text| of(text)).collect::<Vec<_>>();
        // As long as the forbidden one, so that nothing moves when it is written over this one.
        let title = title.unwrap_or("Walnut Tree");
        let entry = json!({"id": SESSION, "ts": 1, "task": title});
        let task = || {
            let said = each(&|text| json!({"ts": 1, "type": "say", "say": "text", "text": text}));
            (format!(".cline/data/tasks/{SESSION}/ui_messages.json"), json!(said).to_string())
        };
        match tool {
            "kimi" => vec![
                (
                    format!(".kimi/sessions/p/{SESSION}/context.jsonl"),
                    lines(each(&|text| json!({"role": "user", "content": text}))),
                ),
                (format!(".kimi/sessions/p/{SESSION}/state.json"), json!({"custom_title": title}).to_string()),
            ],
            "codex" => {
                let of = |text: &str| {
                    let content = json!([{"type": "input_text", "text": text}]);
                    json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": content}})
                };
                let index = lines(vec![json!({"id": SESSION, "thread_name": title})]);
                vec![
                    (format!(".codex/sessions/rollout-{SESSION}.jsonl"), lines(each(&of))),
                    (".codex/session_index.jsonl".into(), index),
                ]
            }
            "cline" => vec![task(), (format!(".cline/data/tasks/{SESSION}/history_item.json"), entry.to_string())],
            "cline, in the list" => {
                vec![task(), (".cline/data/state/taskHistory.json".into(), json!([entry]).to_string())]
            }
            "qwen" => {
                let reference = json!({"domain": "session_metadata", "recordRef": {"resourceId": "t", "kind": "meta"}});
                let event = json!({"type": "system", "subtype": "managed_session_event_v1", "cwd": "/w/open",
                    "managedSession": {"kind": "domain.committed", "payload": reference}});
                let mut all =
                    each(&|text| json!({"type": "user", "cwd": "/w/open", "message": {"parts": [{"text": text}]}}));
                all.insert(1, event);
                vec![
                    (format!(".qwen/projects/p/chats/{SESSION}.jsonl"), lines(all)),
                    (format!(".qwen/projects/p/resources/{SESSION}/meta/t"), json!({"title": title}).to_string()),
                ]
            }
            "opencode" => {
                let at = ".local/share/opencode/storage";
                let session = json!({"id": SESSION, "projectID": "p", "directory": "/w/open", "title": title,
                    "time": {"created": 1, "updated": 1}});
                let message = json!({"id": "m", "sessionID": SESSION, "role": "user", "time": {"created": 1}});
                let mut all = vec![
                    (format!("{at}/session/p/{SESSION}.json"), session.to_string()),
                    (format!("{at}/message/{SESSION}/m.json"), message.to_string()),
                ];
                for (i, text) in [said[0], said.get(1).unwrap_or(&"nothing yet")].iter().enumerate() {
                    let part = json!({"id": i.to_string(), "messageID": "m", "sessionID": SESSION, "type": "text",
                        "text": text});
                    all.push((format!("{at}/part/m/{i}.json"), part.to_string()));
                }
                all
            }
            "claude, a large file" => {
                let of = |role: &str, text: &str| json!({"type": role, "cwd": "/w/open", "message": {"role": role, "content": text}});
                let mut all = vec![json!({"type": "custom-title", "customTitle": title}), of("user", said[0])];
                // More than one reading of the file takes at once.
                all.extend((0..300).map(|_| of("assistant", &"padding ".repeat(128))));
                all.extend(said[1..].iter().map(|text| of("user", text)));
                vec![(format!(".claude/projects/p/{SESSION}.jsonl"), lines(all))]
            }
            _ => unreachable!(),
        }
    }

    /// Something that a list forbids is written, and only then something new. No state of the files
    /// has the new text without the other one, but one reading of them can: it takes one file after
    /// the other, and a large one piece by piece. Here both are written before each of the readings
    /// that a request does.
    #[test]
    fn nothing_new_is_shown_without_what_was_written_before_it() {
        use crate::index::tests::{before, is_waiting};
        const OLD: &str = "an invoice of old";
        const NEW: &str = "an invoice of the new plan";
        const BAD: &str = "Juniper Bay";
        type State = (Option<&'static str>, &'static [&'static str]);
        let changes: [&[State]; 3] = [
            &[(Some(BAD), &[OLD]), (Some(BAD), &[OLD, NEW])],
            &[(None, &[OLD, BAD]), (Some(NEW), &[OLD, BAD])],
            // One that forbids nothing comes first, and the others one reading later.
            &[(Some("Maple Grove"), &[OLD]), (Some(BAD), &[OLD]), (Some(BAD), &[OLD, NEW])],
        ];
        let tools = [
            ("kimi", "kimi"),
            ("codex", "codex"),
            ("cline", "cline"),
            ("cline, in the list", "cline"),
            ("qwen", "qwen"),
            ("opencode", "opencode"),
            ("claude, a large file", "claude"),
        ];
        let write = |home: &Path, tool: &str, (title, said): State| {
            for (path, text) in files_of(tool, title, said) {
                let path = home.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                if !std::fs::read_to_string(&path).is_ok_and(|old| old == text) {
                    std::fs::write(path, text).unwrap();
                }
            }
        };
        let wrong: Mutex<Vec<String>> = Mutex::default();
        let run = |tool: &str, source: &str| {
            let asks = [
                ("search", json!({"search": {"queries": ["invoice"]}})),
                ("limit 1", json!({"search": {"queries": ["invoice"], "limit": 1}})),
                ("weak", json!({"search": {"queries": ["factura"]}})),
                ("show", json!({"show": {"ref": format!("{source}:{SESSION}"), "after": 500}})),
            ];
            for (kind, mut ask) in asks {
                ask["version"] = json!(1);
                for (which, change) in changes.iter().enumerate() {
                    for at in 0..files_of(tool, None, &[OLD]).len() {
                        for turn in 0.. {
                            let home = tempfile::tempdir().unwrap();
                            let home = &*home.path().canonicalize().unwrap();
                            write(home, tool, (None, &[OLD]));
                            std::fs::write(home.join("list.toml"), format!("[[terms]]\nwords = [\"{BAD}\"]\n"))
                                .unwrap();
                            let path = home.join(&files_of(tool, None, &[OLD])[at].0);
                            (0..turn).for_each(|_| before("read", &path, || ()));
                            let (first, rest) = change.split_at(change.len() - 2);
                            for states in [first, rest].into_iter().filter(|states| !states.is_empty()) {
                                let (home, tool) = (home.to_owned(), tool.to_owned());
                                before("read", &path, move || {
                                    states.iter().for_each(|state| write(&home, &tool, *state));
                                });
                            }
                            let mut settings = Settings::default();
                            settings.search.threads = 1;
                            settings.serve.exclude_file = "~/list.toml".into();
                            let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                            let options =
                                crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                            let answer = crate::serve::answer(ask.to_string().as_bytes(), &settings, &options, env);
                            let is_weak = answer.search.as_ref().is_some_and(|search| !search.weak.is_empty());
                            let mut answer = serde_json::to_string(&answer).unwrap();
                            let [has_old, has_new] = [OLD, NEW].map(|text| answer.contains(text));
                            answer.truncate(300);
                            let what = format!("{tool}, {kind}, change {which}, file {at}, reading {turn}");
                            if is_waiting(&path) {
                                // The control: all is as at the start. A list of titles can be read once for
                                // all, and the text is read each time.
                                assert!(
                                    turn > (if at == 0 { 3 } else { 0 }) && has_old && !has_new,
                                    "{what}: {answer}"
                                );
                                assert_eq!(is_weak, kind == "weak", "{what}: {answer}");
                                break;
                            }
                            if has_new {
                                wrong.lock().unwrap().push(what);
                            }
                        }
                    }
                }
            }
        };
        std::thread::scope(|s| tools.iter().for_each(|(tool, source)| _ = s.spawn(|| run(tool, source))));
        let wrong = wrong.into_inner().unwrap();
        assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
    }

    /// The same, when a list says something about two conversations, and is written while the other
    /// one is checked. What was read of it for that one is old by then.
    #[test]
    fn a_list_that_changes_after_the_check_of_another_conversation_hides() {
        use crate::index::tests::{before, is_waiting};
        const IDS: [&str; 2] = ["11111111-aaaa-4bbb-8ccc-000000000001", "22222222-aaaa-4bbb-8ccc-000000000002"];
        const OLD: &str = "an invoice of old";
        const NEW: &str = "an invoice of the new plan";
        // The list, with this folder or title for each of the two.
        let list_of = |tool: &str, of: [&str; 2]| match tool {
            "gemini" | "qwen" => {
                (0..2).map(|at| (format!(".{tool}/tmp/p{at}/.project_root"), format!("/w/{}", of[at]))).collect()
            }
            "gemini, projects" => {
                // One folder has one name, so these two are never the same.
                let all: serde_json::Map<_, _> =
                    (0..2).map(|at| (format!("/w/{at}/{}", of[at]), json!(format!("p{at}")))).collect();
                vec![(".gemini/projects.json".to_owned(), json!({"projects": all}).to_string())]
            }
            "codex" => {
                let line = |at: usize| format!("{}\n", json!({"id": IDS[at], "thread_name": of[at]}));
                vec![(".codex/session_index.jsonl".to_owned(), line(0) + &line(1))]
            }
            _ => {
                let entry = |at: usize| json!({"id": IDS[at], "ts": 1, "task": of[at]});
                let all = json!([entry(0), entry(1)]).to_string();
                vec![(".cline/data/state/taskHistory.json".to_owned(), all)]
            }
        };
        let talk_of = |tool: &str, at: usize, said: &[&str]| {
            let id = IDS[at];
            let each = |of: &dyn Fn(&str) -> serde_json::Value| said.iter().map(|text| of(text)).collect::<Vec<_>>();
            match tool.split(',').next().unwrap() {
                "codex" => {
                    let of = |text: &str| {
                        let content = json!([{"type": "input_text", "text": text}]);
                        json!({"type": "response_item",
                            "payload": {"type": "message", "role": "user", "content": content}})
                    };
                    let lines = each(&of).iter().map(|line| format!("{line}\n")).collect();
                    (format!(".codex/sessions/rollout-{id}.jsonl"), lines)
                }
                "cline" => {
                    let all = each(&|text| json!({"ts": 1, "type": "say", "say": "text", "text": text}));
                    (format!(".cline/data/tasks/{id}/ui_messages.json"), json!(all).to_string())
                }
                tool => {
                    let all = each(&|text| json!({"id": text, "type": "user", "content": text}));
                    let name = format!(".{tool}/tmp/p{at}/chats/session-2030-01-02T10-00-{}.json", &id[..8]);
                    (name, json!({"sessionId": id, "messages": all}).to_string())
                }
            }
        };
        let put = |home: &Path, (path, text): (String, String)| {
            let path = home.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let wrong: Mutex<Vec<String>> = Mutex::default();
        let run = |tool: &'static str| {
            for (word, changed) in [("invoice", 0), ("invoice", 1), ("factura", 0), ("factura", 1)] {
                for turn in 0.. {
                    let home = tempfile::tempdir().unwrap();
                    let home = &*home.path().canonicalize().unwrap();
                    list_of(tool, ["open", "open"]).into_iter().for_each(|file| put(home, file));
                    (0..2).for_each(|at| put(home, talk_of(tool, at, &[OLD])));
                    std::fs::write(home.join("list.toml"), "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
                    let path = home.join(talk_of(tool, 1 - changed, &[]).0);
                    (0..turn).for_each(|_| before("read", &path, || ()));
                    let mut of = ["open", "open"];
                    of[changed] = "Juniper Bay";
                    let all: Vec<_> =
                        list_of(tool, of).into_iter().chain([talk_of(tool, changed, &[OLD, NEW])]).collect();
                    let to = home.to_owned();
                    before("read", &path, move || all.into_iter().for_each(|file| put(&to, file)));
                    let mut settings = Settings::default();
                    settings.search.threads = 1;
                    settings.serve.exclude_file = "~/list.toml".into();
                    let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                    let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                    let ask = json!({"version": 1, "search": {"queries": [word]}}).to_string();
                    let found = crate::serve::answer(ask.as_bytes(), &settings, &options, env).search.unwrap();
                    let answer = serde_json::to_string(&found).unwrap();
                    let what = format!("{tool}, {word}, conversation {changed}, reading {turn}");
                    if is_waiting(&path) {
                        // The control: all is as at the start.
                        let count = if word == "invoice" { found.conversations.len() } else { found.weak.len() };
                        assert!(turn > 3 && count == 2 && !answer.contains(NEW), "{what}: {answer}");
                        break;
                    }
                    if answer.contains(NEW) {
                        wrong.lock().unwrap().push(what);
                    }
                }
            }
        };
        let tools = ["gemini", "gemini, projects", "qwen", "codex", "cline"];
        std::thread::scope(|s| tools.iter().for_each(|tool| _ = s.spawn(|| run(tool))));
        let wrong = wrong.into_inner().unwrap();
        assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
    }

    /// The same with a second copy, when only the list of that one says that its folder is closed now.
    /// The list keeps its size and its time.
    #[test]
    fn a_list_that_changes_the_folder_of_another_copy_hides() {
        use crate::index::tests::{before, is_waiting};
        const IDS: [&str; 2] = ["11111111-aaaa-4bbb-8ccc-000000000001", "22222222-aaaa-4bbb-8ccc-000000000002"];
        const OLD: &str = "an invoice of old";
        const NEW: &str = "an invoice of the new plan";
        // Each of the two conversations has a copy in both places.
        let copy_of = |home: &Path, tool: &str, place: &str, at: usize, said: &[&str]| {
            let (id, open) = (IDS[at], home.join("open"));
            let each = |of: &dyn Fn(&str) -> serde_json::Value| said.iter().map(|text| of(text)).collect::<Vec<_>>();
            let (path, text) = match tool {
                "cline" => {
                    let all = each(&|text| json!({"ts": 1, "type": "say", "say": "text", "text": text}));
                    (format!("tasks/{id}/ui_messages.json"), json!(all))
                }
                "continue" => {
                    let all = each(&|text| json!({"message": {"role": "user", "content": text}}));
                    (
                        format!("sessions/{id}.json"),
                        json!({"sessionId": id, "workspaceDirectory": open, "history": all}),
                    )
                }
                _ => {
                    let all = each(&|text| json!({"id": text, "type": "user", "content": text}));
                    let name = format!("tmp/{place}{at}/chats/session-2030-01-02T10-00-{}.json", &id[..8]);
                    (name, json!({"sessionId": id, "messages": all}))
                }
            };
            (home.join(place).join(path), text.to_string())
        };
        let list_of = |home: &Path, tool: &str, place: &str, folders: [&str; 2]| {
            let of = |at: usize| home.join(folders[at]);
            let entry = |at: usize| match tool {
                "cline" => json!({"id": IDS[at], "ts": 1, "task": "cart", "cwdOnTaskInitialization": of(at)}),
                _ => json!({"sessionId": IDS[at], "title": "cart", "workspaceDirectory": of(at)}),
            };
            let all = json!([entry(0), entry(1)]).to_string();
            let files = match tool {
                "cline" => vec![("state/taskHistory.json".to_owned(), all)],
                "continue" => vec![("sessions/sessions.json".to_owned(), all)],
                _ => {
                    (0..2).map(|at| (format!("tmp/{place}{at}/.project_root"), of(at).display().to_string())).collect()
                }
            };
            files.into_iter().map(|(path, text)| (home.join(place).join(path), text)).collect::<Vec<_>>()
        };
        let put = |(path, text): (PathBuf, String)| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(1_893_578_400);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        };
        let wrong: Mutex<Vec<String>> = Mutex::default();
        let run = |tool: &'static str, word: &'static str| {
            let moments = (0..2).flat_map(|changed| [0, 1].map(|at| (changed, at)));
            for ((changed, at), place) in moments.flat_map(|moment| ["a", "b"].map(|place| (moment, place))) {
                for turn in 0.. {
                    let home = tempfile::tempdir().unwrap();
                    let home = &*home.path().canonicalize().unwrap();
                    ["open", "shut"].iter().for_each(|folder| std::fs::create_dir(home.join(folder)).unwrap());
                    for place in ["a", "b"] {
                        list_of(home, tool, place, ["open"; 2]).into_iter().for_each(put);
                        (0..2).for_each(|at| put(copy_of(home, tool, place, at, &[OLD])));
                    }
                    std::fs::write(home.join("list.toml"), "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
                    let path = copy_of(home, tool, place, at, &[]).0;
                    (0..turn).for_each(|_| before("read", &path, || ()));
                    let mut folders = ["open"; 2];
                    folders[changed] = "shut";
                    let mut all = list_of(home, tool, "b", folders);
                    all.push(copy_of(home, tool, "a", changed, &[OLD, NEW]));
                    before("read", &path, move || all.into_iter().for_each(put));
                    let mut settings = Settings::default();
                    settings.search.threads = 1;
                    settings.serve.exclude_file = "~/list.toml".into();
                    settings.serve.only_under = vec!["~/open".into()];
                    let roots = vec!["~/a".into(), "~/b".into()];
                    let source = crate::config::Source { default_roots: false, roots, ..Default::default() };
                    settings.sources.insert(tool.into(), source);
                    let env = crate::context::Env { home: home.to_owned(), ..Default::default() };
                    let options = crate::serve::Options { allow_caller_roots: false, allow_caller_rules: false };
                    let ask = json!({"version": 1, "search": {"queries": [word]}}).to_string();
                    let found = crate::serve::answer(ask.as_bytes(), &settings, &options, env).search.unwrap();
                    let answer = serde_json::to_string(&found).unwrap();
                    let what = format!("{tool}, {word}, conversation {changed}, reading {turn} of {at} in {place}");
                    if is_waiting(&path) {
                        // The control: all is as at the start.
                        let count = if word == "invoice" { found.conversations.len() } else { found.weak.len() };
                        assert!(turn > 2 && count == 2 && !answer.contains(NEW), "{what}: {answer}");
                        break;
                    }
                    if answer.contains(NEW) {
                        wrong.lock().unwrap().push(what);
                    }
                }
            }
        };
        let tools = ["gemini", "qwen", "cline", "continue"].into_iter();
        std::thread::scope(|s| {
            for (tool, word) in tools.flat_map(|tool| ["invoice", "factura"].map(|word| (tool, word))) {
                let run = &run;
                s.spawn(move || run(tool, word));
            }
        });
        let wrong = wrong.into_inner().unwrap();
        assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
    }

    /// The looser round can be the first one that checks a conversation. The second pass can then
    /// ask for it with the first matcher, for which nothing is kept.
    #[test]
    fn what_only_the_looser_round_checked_is_checked_again_for_the_first_one() {
        let home = tempfile::tempdir().unwrap();
        opencode_with_a_hidden_word(home.path());
        let list = home.path().join("list.toml");
        std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
        let mut settings = Settings::default();
        settings.search.threads = 1;
        settings.serve.exclude_file = list.display().to_string();
        let env = crate::context::Env { home: home.path().to_owned(), ..Default::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let request = SearchRequest { queries: vec!["lantern".into()], limit: 10, ..SearchRequest::default() };
        let strict = Matcher::new(&request).unwrap();
        let looser = Matcher::new(&request).unwrap().loosened(&request, &settings.loose);
        let matchers = [&strict, &looser];
        let mut gate = Gate::new(&engine, None).unwrap();
        gate.survey(false, |_, _, _, _| true, || (), |_, _, _, _| ()).unwrap();
        let (links, all) = (HashMap::new(), gate.all.clone());
        let second = engine.filter(&request, &links, &all, false, Extra::default());
        let family = |id: &str| gate.family(&format!("opencode:{id}")).unwrap();
        let (open, hidden) = (family("open"), family("tool"));
        let mut known = Known::default();
        check_families(&[open, hidden], &gate, &second, (&matchers, 1), &mut known);
        let kept =
            |known: &Known, family| known.checked[&family].as_ref().map(|(from, both)| (*from, both.parts.len()));
        assert_eq!((kept(&known, open), kept(&known, hidden)), (Some((1, 1)), None));
        check_families(&[open, hidden], &gate, &second, (&matchers, 0), &mut known);
        assert_eq!((kept(&known, open), kept(&known, hidden)), (Some((0, 2)), None));
        let (_, both) = known.checked.get_mut(&open).unwrap().as_mut().unwrap();
        for (at, matcher) in matchers.into_iter().enumerate() {
            assert_eq!(second.ready(both, at, matcher).map(|talks| talks.len()), Some(1), "{at}");
        }
    }

    /// What the second try finds changes the scores and how much room there is. So the answer is
    /// the one that comes when nothing was wrong, with every round.
    #[test]
    fn a_second_try_gives_the_same_answer_as_a_first_one_that_worked() {
        let (mut weak, mut full) = (0, 0);
        for queries in
            [&["lantern"][..], &["lantrn"], &["lantern", "wool socks"], &["orchid"], &["wool lantern orchid"]]
        {
            let ask = json!({"search": {"queries": queries}});
            let answers = [false, true].map(|is_broken| {
                let home = tempfile::tempdir().unwrap();
                let path = opencode_with_a_hidden_word(home.path());
                session(home.path(), ".claude/projects/p", SESSION, "a lanterns shop with one wool sock");
                if is_broken {
                    is_broken_between(path, FIRST_CHECK, SECOND_TRY);
                }
                let answer = ask_with_list(home.path(), &ask);
                assert!(WRITE.take().is_none(), "{queries:?}: a moment did not come");
                let search = answer.search.unwrap_or_else(|| panic!("{queries:?}: {:?}", answer.error));
                assert!(!search.searched.incomplete, "{queries:?}");
                let is_ours = |f: &Found| f.reference == "opencode:open";
                full += usize::from(search.conversations.iter().any(is_ours));
                weak += usize::from(search.weak.iter().any(is_ours));
                serde_json::to_value(search).unwrap().to_string().replace(&home.path().display().to_string(), "")
            });
            assert_eq!(answers[0], answers[1], "{queries:?}");
        }
        assert!(full > 0 && weak > 0, "the control: {full}, {weak}");
    }

    #[test]
    fn a_search_that_was_stopped_names_no_missing_word() {
        let home = tempfile::tempdir().unwrap();
        claude(home.path(), SESSION, "a lantern");
        let env = crate::context::Env { home: home.path().into(), ..Default::default() };
        let (settings, policy) = (Settings::default(), Policy::default());
        let queries = vec!["lantern".into(), "zeppelin".into()];
        let request = SearchRequest { queries, ..SearchRequest::default() };
        for is_late in [false, true] {
            let ctx = Ctx::new(env.clone(), None);
            let mut end = ctx.one();
            end.deadline = is_late.then(Instant::now);
            WRITE.set(Some((COPIES, Box::new(move || assert_eq!(end.expired(), is_late)))));
            let answer = Engine { settings: &settings, policy: &policy, ctx: &ctx }.search(&request).unwrap();
            assert_eq!((answer.conversations.len(), answer.searched.incomplete), (1, is_late));
            assert_eq!(answer.searched.hints.len(), usize::from(!is_late), "{:?}", answer.searched);
        }
    }

    #[test]
    fn a_parent_moving_into_an_excluded_folder_drops_its_subagent_in_guarded_search() {
        let line = |folder: &str, text: &str| {
            json!({"type": "user", "cwd": folder, "timestamp": "2030-01-02T10:00:00Z",
                "message": {"role": "user", "content": text}})
            .to_string()
                + "\n"
        };
        for parent in [SESSION, "ses_parent"] {
            for moment in [LAST_CHECK, FIRST_CHECK] {
                let home = tempfile::tempdir().unwrap();
                let dir = home.path().join(".claude/projects/p");
                let sub = dir.join(parent).join("subagents");
                std::fs::create_dir_all(&sub).unwrap();
                let parent_path = dir.join(format!("{parent}.jsonl"));
                std::fs::write(&parent_path, line("/w/garden", "parent")).unwrap();
                // Larger than the parent so family_work reads the child first.
                std::fs::write(sub.join("agent-one.jsonl"), line("/w/garden", &format!("lantern {}", "x".repeat(500))))
                    .unwrap();
                let backup = "0190a000-0000-7000-8000-000000000099";
                std::fs::write(
                    dir.join(format!("{backup}.jsonl")),
                    line("/w/garden", &format!("lantern {}", "word ".repeat(300))),
                )
                .unwrap();
                let ask = json!({
                    "search": {
                        "queries": ["lantern"],
                        "subagents": true,
                        "exclude_folders": ["/w/shop"],
                        "limit": 1,
                    }
                });
                // Control: parent stays in /w/garden, so the higher-scoring child wins.
                let control = ask_with_list(home.path(), &ask);
                let control_refs = found_and_told(&control).0;
                assert_eq!(control_refs, ["claude:agent-one"], "control {parent} {moment}");

                // Move parent into /w/shop right before FIRST_CHECK or LAST_CHECK.
                let moved = parent_path.clone();
                let moved_text = line("/w/shop", "parent");
                WRITE.set(Some((moment, Box::new(move || std::fs::write(&moved, &moved_text).unwrap()))));
                let answer = ask_with_list(home.path(), &ask);
                assert!(WRITE.take().is_none(), "moment {moment} did not fire for {parent}");
                let search = answer.search.as_ref().unwrap_or_else(|| panic!("{answer:?}"));
                let all_refs: Vec<&str> =
                    search.conversations.iter().chain(&search.weak).map(|c| c.reference.as_str()).collect();
                assert!(!all_refs.contains(&"claude:agent-one"), "{parent} at {moment}: {all_refs:?}");
                if moment == FIRST_CHECK {
                    assert_eq!(all_refs, [format!("claude:{backup}")], "sibling slot {parent}");
                }
            }
        }
    }
}
