//! Searches this computer: reads the units in parallel, scores every message,
//! and joins the records that belong to one conversation.

use crate::config::{Archived, Scoring, Settings};
use crate::context::{Ctx, Lost, Warning};
use crate::exclude::{Helper, Left};
use crate::gate::{FreshFamily, Gate};
use crate::index::Index;
use crate::model::{Conversation, Message, Resume, Role};
use crate::policy::{Policy, Refusal};
use crate::protocol::{
    ArchiveRoot, Code, Coverage, Failure, Found, Hit, MAX_QUERIES, MAX_QUERY_CHARS, SearchAnswer, SearchRequest,
    ShowAnswer, ShowRequest, Shown, SourceCount,
};
use crate::sources::{self, Adapter, Ask, Configured, Link, Place, Unit};
use crate::text::{self, Finder, Seen, Slips};
use crate::time;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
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
}

struct Matcher {
    browse: bool,
    browse_oldest: bool,
    wordings: Vec<Wording>,
    finders: Vec<Finder>,
    slips: Slips,
    fold: bool,
    snippet_chars: usize,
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
        for query in &request.queries {
            if query.chars().count() > MAX_QUERY_CHARS {
                return Err(format!("a wording has more than {MAX_QUERY_CHARS} characters"));
            }
            let terms = text::terms(query, &request.language, s.fold_accents);
            if terms.is_empty() {
                return Err(format!("\"{}\" has no letters or digits to search for", text::shorten(query, 40)));
            }
            let terms = terms
                .into_iter()
                .map(|t| {
                    all.iter().position(|a| *a == t).unwrap_or_else(|| {
                        all.push(t);
                        all.len() - 1
                    })
                })
                .collect();
            wordings.push(Wording { phrase: text::normalize(query.trim(), s.fold_accents), terms });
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
        })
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

/// A message with at least one term.
struct Match {
    key: String,
    time: Option<i64>,
    role: Role,
    chars: usize,
    terms: Terms,
    phrases: u32,
    /// For each wording with a term in it: its number and the text to show.
    snippets: Vec<(u8, String)>,
}

/// A conversation with at least one match.
struct Talk {
    /// Messages left by the filters, including those with no matching words.
    messages: u64,
    head: Head,
    matches: Vec<Match>,
    undated: u64,
}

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
    mark: String,
    latest: i64,
    file: std::path::PathBuf,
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
            // Another database can have a thread with the same id, and that one counts by itself.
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
    /// Messages that contain each term, as written and nearly.
    exact: Vec<u64>,
    near: Vec<u64>,
    outside: u64,
    unknown: u64,
    undated: u64,
    /// The marks of all conversations whose id is not unique by itself.
    marks: HashMap<String, HashSet<u64>>,
}

pub struct Engine<'a> {
    pub settings: &'a Settings,
    pub policy: &'a Policy,
    pub ctx: &'a Ctx,
}

impl Part {
    fn new(matcher: &Matcher, kept: Arc<AtomicUsize>) -> Self {
        let terms = matcher.finders.len();
        Self { kept, exact: vec![0; terms], near: vec![0; terms], ..Self::default() }
    }
}

/// Gives a longer name to each conversation whose id another one has too.
fn name_apart(found: &mut [Found], marks: &HashMap<String, HashSet<u64>>) {
    for f in found {
        if marks.get(&f.reference).is_some_and(|marks| marks.len() > 1) {
            let own = marked(&f.reference, u64::from_str_radix(&f.mark, 16).unwrap_or_default());
            for hit in &mut f.hits {
                hit.reference.replace_range(..f.reference.len(), &own);
            }
            f.reference = own;
        }
    }
}

/// A place in the order in which conversations are checked.
struct Next {
    score: f64,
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

impl Next {
    fn new(talk: Talk, family: Option<usize>, matcher: &Matcher, s: &Scoring) -> Option<Self> {
        // Without the numbers of other conversations, every term counts the same.
        let weights = vec![(1.0, s.typo_weight); matcher.finders.len()];
        let score = score_talk(&talk, matcher, &weights, &Scoring { min_share: 0.0, ..s.clone() })?.score;
        let (latest, name) = (talk.head.latest, (talk.head.source, talk.head.id.clone()));
        Some(Self {
            score,
            latest,
            name,
            what: family.map_or_else(|| Candidate::Checked(Box::new(talk)), Candidate::Family),
        })
    }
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
        late.is_known = self.look_again(&quiet, names, &mut late).is_some();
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
    fn look_again(&self, quiet: &Ctx, names: &HashSet<String>, late: &mut Late) -> Option<()> {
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
        self.search_with_matcher(request, &matcher)
    }

    /// Browses recent conversations through the same engine pipeline as [`Self::search`],
    /// without requiring search words. Not available under serving restrictions.
    pub fn recent(&self, request: &SearchRequest, sort: crate::config::Sort) -> Result<SearchAnswer, Failure> {
        if self.policy.is_restricted() || self.policy.is_guarded() {
            return Err(Failure::new(Code::Refused, "recent is not available under serving restrictions"));
        }
        let matcher = Matcher::browse(request, sort == crate::config::Sort::Oldest);
        self.search_with_matcher(request, &matcher)
    }

    fn search_with_matcher(&self, request: &SearchRequest, matcher: &Matcher) -> Result<SearchAnswer, Failure> {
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
            return self.search_checked(request, matcher);
        }
        self.with_all_files(|engine| engine.search_unchecked(request, matcher, &all))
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

    fn search_unchecked(
        &self,
        request: &SearchRequest,
        matcher: &Matcher,
        all: &[Configured],
    ) -> Result<SearchAnswer, Failure> {
        let archived = request.archived;
        let mut jobs = self.jobs(all, &request.sources, archived, &request.archives);
        let absent: Vec<Warning> = request
            .sources
            .iter()
            .filter(|id| !jobs.iter().any(|(i, _)| all[*i].adapter.id() == **id))
            .map(|id| Warning {
                source: id.clone(),
                message: "was not searched: no conversations of it were found here".into(),
                count: 1,
                example: None,
            })
            .collect();
        if jobs.is_empty() {
            let mut warnings = self.warnings();
            warnings.extend(absent);
            return Err(Failure { warnings, ..Failure::new(Code::NothingToSearch, "no conversation store found") });
        }
        let read: BTreeMap<usize, (u64, u64)> = jobs.iter().map(|(i, _)| (*i, (0, 0))).collect();
        // The number of refused conversations must not follow the date, because it
        // would tell when each of them changed.
        let since = request.since.filter(|_| !self.policy.is_restricted());
        if let Some(since) = since {
            // A date in the future says nothing about files.
            if since < time::now() {
                jobs.retain(|(i, u)| may_be_since(&*all[*i].adapter, u, since));
            }
        }
        let early = self.links();
        let links = &early.all;
        #[cfg(test)]
        another_program_writes();
        if !request.subagents {
            // One tool can start hundreds of subagents in another. Their files
            // would be read only to be dropped.
            jobs.retain(|(i, u)| {
                let s = &all[*i].adapter;
                let link = s.id_in_name(u).and_then(|id| links.get(&format!("{}:{id}", s.id())));
                !link.is_some_and(|l| l.subagent)
            });
        }
        let hidden = self.policy.hidden(request.hidden);
        let filter = Filter { lost: Some(&early.lost), ..self.filter(request, links, all, false) };
        let ask = Ask { hidden, subagents: request.subagents, since, ..Ask::default() };

        let kept = std::sync::Arc::new(AtomicUsize::new(0));
        let next = AtomicUsize::new(0);
        let parts = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..self.threads().min(jobs.len()).max(1) {
                scope.spawn(|| {
                    let mut part = Part::new(matcher, kept.clone());
                    while let Some((source, unit)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if self.ctx.expired() {
                            break;
                        }
                        let adapter = &all[*source].adapter;
                        sources::read(&**adapter, unit, &ask, self.ctx, &mut |c| {
                            filter.take(*source, unit, c, Left::All, matcher, &mut part);
                        });
                    }
                    self.ctx.pass_on_fd_flags();
                    parts.lock().unwrap_or_else(|e| e.into_inner()).push(part);
                });
            }
        });
        let mut whole = Part { counts: read, ..Part::new(matcher, kept.clone()) };
        for part in parts.into_inner().unwrap_or_else(|e| e.into_inner()) {
            whole.talks.extend(part.talks);
            for (source, (c, m)) in part.counts {
                let sum = whole.counts.entry(source).or_default();
                *sum = (sum.0 + c, sum.1 + m);
            }
            whole.exact.iter_mut().zip(part.exact).for_each(|(a, b)| *a += b);
            whole.near.iter_mut().zip(part.near).for_each(|(a, b)| *a += b);
            whole.outside += part.outside;
            whole.unknown += part.unknown;
            whole.undated += part.undated;
            for (name, marks) in part.marks {
                whole.marks.entry(name).or_default().extend(marks);
            }
        }
        self.ctx.note("search", UNDATED, None, whole.undated);
        let messages: u64 = whole.counts.values().map(|c| c.1).sum();
        let mut found = ranked(whole.talks, matcher, request, messages, &whole.exact, &whole.near, None);
        if self.policy.needs_late_look() {
            let mut rest = std::mem::take(&mut found).into_iter();
            let mut last: Option<Late> = None;
            loop {
                // The next ones take the place of what is not allowed any more.
                let mut some: Vec<Found> = rest.by_ref().take(request.limit - found.len()).collect();
                let names = some.iter().flat_map(|f| f.also.iter().chain([&f.reference])).cloned().collect();
                // One that failed is not tried again: each time can wait for a lock.
                let late = last.take().filter(|l| !l.is_known).unwrap_or_else(|| self.late(&names, &early));
                some.retain(|f| {
                    // The own record of a tool that drives others counts only where its text is shown.
                    let inner =
                        f.also.iter().filter(|name| links.contains_key(*name) || late.links.contains_key(*name));
                    let mut all = inner.chain([&f.reference]);
                    all.all(|name| late.allows(self.policy, (name, &f.file), &f.typed, &early))
                });
                found.extend(some);
                last = Some(late);
                if found.len() >= request.limit || rest.len() == 0 || self.ctx.expired() {
                    break;
                }
            }
        }
        found.truncate(request.limit);
        name_apart(&mut found, &whole.marks);
        if whole.kept.load(Ordering::Relaxed) > MAX_KEPT {
            return Err(Failure::new(Code::BadRequest, TOO_MANY));
        }
        let mut warnings = self.warnings();
        warnings.extend(absent);
        Ok(SearchAnswer {
            conversations: found,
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
            },
        })
    }

    fn filter<'b>(
        &'b self,
        request: &'b SearchRequest,
        links: &'b HashMap<String, Link>,
        sources: &'b [Configured],
        is_first: bool,
    ) -> Filter<'b> {
        let search = &self.settings.search;
        let all = |own: &'b [String], more: &'b [String]| own.iter().chain(more).map(String::as_str).collect();
        Filter {
            request,
            policy: self.policy,
            archived: request.archived,
            hidden: self.policy.hidden(request.hidden),
            links,
            lost: None,
            sources,
            exclude: all(&search.exclude_folders, &request.exclude_folders),
            skip: all(&search.exclude_conversations, &request.exclude_conversations),
            is_first,
            ctx: self.ctx,
        }
    }

    /// The search with an exclusion list. Every conversation is ranked by its own
    /// text alone, and then checked from the best one down, until enough of them
    /// passed. The final order and the scores come from those that passed. So the
    /// answer is the same as if the hidden ones did not exist.
    fn search_checked(&self, request: &SearchRequest, matcher: &Matcher) -> Result<SearchAnswer, Failure> {
        let mut gate = Gate::new(self, None)?;
        let links = self.allowed(gate.live_links());
        let all = gate.all.clone();
        let kept = || Arc::new(AtomicUsize::new(0));
        let first = self.filter(request, &links, &all, true);
        let parts = gate.survey(
            first.hidden,
            // The filter leaves the others out, whatever is in them.
            |c, earliest, latest| {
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
                c.messages.is_empty() || self.policy.totals || !is_apart || first.may_match(c, matcher)
            },
            || Part::new(matcher, kept()),
            |(source, unit), c, left, part| first.take(*source, unit, c, left, matcher, part),
        )?;
        if gate.has_unknown || gate.has_holes && self.policy.totals {
            self.ctx.note("search", UNCHECKED, None, 1);
        }
        #[cfg(test)]
        begins(FIRST_CHECK);
        let second = self.filter(request, &links, &all, false);
        let scoring = &request.scoring;
        let mut marks: HashMap<String, HashSet<u64>> = HashMap::new();
        let mut heap = std::collections::BinaryHeap::new();
        let mut candidate_families = HashSet::new();
        for part in parts {
            for (name, more) in part.marks {
                marks.entry(name).or_default().extend(more);
            }
            for talk in part.talks {
                let key = &talk.head.keys[0];
                if gate.is_open(key) {
                    let family = gate.family(key);
                    if let Some(f) = family {
                        candidate_families.insert(f);
                    }
                    heap.extend(Next::new(talk, family, matcher, scoring));
                }
            }
        }
        let candidate_families: Vec<usize> = candidate_families.into_iter().collect();
        gate.register_candidates(&candidate_families);
        // How much each term counts, from what passed alone.
        let weigh = |passed: &[Talk]| {
            let (mut exact, mut near) = (vec![0; matcher.finders.len()], vec![0; matcher.finders.len()]);
            for m in passed.iter().flat_map(|talk| &talk.matches) {
                for i in 0..matcher.finders.len() {
                    exact[i] += u64::from(has(&m.terms.exact, i));
                    near[i] += u64::from(has(&m.terms.exact, i) || has(&m.terms.near, i));
                }
            }
            (exact, near)
        };
        // More than asked for, so that the final order has something to choose from.
        let step = (3 * request.limit).max(30);
        let mut enough = step;
        let mut done: HashSet<usize> = HashSet::new();
        let mut names: HashSet<String> = HashSet::new();
        let mut passed: Vec<Talk> = Vec::new();
        let mut count = 0;
        loop {
            if count >= enough {
                // The first order is a guess. Some of these can hold too little of
                // a wording, now that the weights are known.
                let (exact, near) = weigh(&passed);
                let weights = weights(USUAL_SIZE, &exact, &near, scoring);
                let good = passed.iter().filter(|t| score_talk(t, matcher, &weights, scoring).is_some());
                // One conversation can have a record in two tools.
                if good.take(step).count() >= 2 * request.limit {
                    break;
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
            let checked = gate.check(
                &families,
                || Part::new(matcher, kept()),
                |(source, unit), c, left, part| second.take(*source, unit, c, left, matcher, part),
            );
            // An answer in part would depend on how many hidden ones were in the way.
            if gate.was_stopped() || gate.was_fd_exhausted() {
                break;
            }
            done.extend(families);
            for talk in checked.into_iter().flatten().flatten().flat_map(|part| part.talks) {
                heap.extend(Next::new(talk, None, matcher, scoring));
            }
        }
        if gate.was_fd_exhausted() {
            return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
        }
        if gate.was_stopped() || self.ctx.expired() {
            return Err(Failure::new(Code::Broken, LATE));
        }
        #[cfg(test)]
        begins(SECOND_TRY);
        // Before the second try. After it, the time of this would depend on what matches.
        let can_read = gate.can_read(|i| second.wants(i));
        // Some could not be read at the first try. This is the second one, and it has no third.
        let mut unread = gate.take_unread();
        if !unread.is_empty() {
            let checked = gate.check(
                &unread,
                || Part::new(matcher, kept()),
                |(source, unit), c, left, part| second.take(*source, unit, c, left, matcher, part),
            );
            for talk in checked.into_iter().flatten().flatten().flat_map(|part| part.talks) {
                names.extend(talk.head.keys.iter().cloned());
                passed.push(talk);
            }
            gate.take_unread();
        }
        // The other records of these conversations add a link or a command.
        passed.extend(heap.into_iter().filter_map(|next| match next.what {
            Candidate::Checked(talk) if talk.head.keys.iter().any(|k| names.contains(k)) => Some(*talk),
            _ => None,
        }));
        let (exact, near) = weigh(&passed);
        let (mut undated, mut size) = (0, 0);
        for talk in &passed {
            undated += talk.undated;
            for m in &talk.matches {
                size += m.snippets.iter().map(|s| s.1.len()).sum::<usize>();
            }
        }
        if size > MAX_KEPT {
            return Err(Failure::new(Code::BadRequest, TOO_MANY));
        }
        self.ctx.note("search", UNDATED, None, undated);
        #[cfg(test)]
        begins(LAST_CHECK);
        // If the queue ran out before we had enough hits, we checked every
        // candidate. With few visible matches, USUAL_SIZE can give rare words
        // almost the same weight as common ones. Only use the messages that
        // passed the full check to estimate the size of the sample.
        let sample = (count < enough && scoring.min_share > 0.0).then(|| passed.iter().map(|t| t.messages).sum());
        let mut found = score(passed, matcher, request, USUAL_SIZE, &exact, &near, sample);
        // Collect unique families that need a final single-transaction check and run
        // different families in parallel, each with its own connection and transaction,
        // then rebuild entries in the original ranked order.
        let mut to_refresh: Vec<usize> = Vec::new();
        for f in &found {
            if let Some(family) = gate.family(&f.reference)
                && gate.family_needs_fresh(family)
                && !to_refresh.contains(&family)
            {
                to_refresh.push(family);
            }
        }
        // Only what the answer needs is kept. The whole texts of a family are gone before
        // the same thread reads the next one.
        let refresh = |family: usize, place: &Helper| -> Option<Vec<Found>> {
            let (convs, raw_links) = read_again(&gate, family, place)?;
            let fresh_links = self.allowed(raw_links);
            let fresh_filter = self.filter(request, &fresh_links, &all, false);
            let mut part = Part::new(matcher, kept());
            for ((source, unit), c, left) in convs {
                fresh_filter.take(source, &unit, c, left, matcher, &mut part);
            }
            // The limit counts for the whole answer. An edit can put another record of the
            // family before the one that was found.
            let every = SearchRequest { limit: usize::MAX, ..request.clone() };
            let mut entries = score(part.talks, matcher, &every, USUAL_SIZE, &exact, &near, sample);
            let of_family = found.iter().filter(|f| gate.family(&f.reference) == Some(family));
            let wanted: HashSet<_> = of_family.filter_map(|f| Some(name_of(again(&entries, f)?))).collect();
            entries.retain(|e| wanted.contains(&name_of(e)));
            Some(entries)
        };
        let mut places = gate.places(to_refresh.len());
        let mut fresh: HashMap<usize, Option<Vec<Found>>> = if let [place] = &places[..] {
            let mut out = HashMap::with_capacity(to_refresh.len());
            for fam in to_refresh {
                crate::handles::clear_fd_exhausted();
                let mut res = refresh(fam, place);
                if crate::handles::take_fd_retry() {
                    crate::handles::drain_waiting();
                    crate::handles::clear_fd_exhausted();
                    res = refresh(fam, place);
                    if crate::handles::take_fd_exhausted() {
                        gate.mark_fd_exhausted();
                        break;
                    }
                }
                out.insert(fam, res);
            }
            out
        } else {
            let next = AtomicUsize::new(0);
            let out = Mutex::new(HashMap::with_capacity(to_refresh.len()));
            let retry_alone: Mutex<Vec<usize>> = Mutex::default();
            std::thread::scope(|scope| {
                for place in places.drain(..) {
                    scope.spawn(|| {
                        let own = place;
                        while !self.ctx.expired() && !gate.was_stopped() {
                            let Some(&fam) = to_refresh.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                            crate::handles::clear_fd_exhausted();
                            let res = refresh(fam, &own);
                            if crate::handles::take_fd_retry() {
                                retry_alone.lock().unwrap_or_else(|e| e.into_inner()).push(fam);
                            } else {
                                out.lock().unwrap_or_else(|e| e.into_inner()).insert(fam, res);
                            }
                        }
                    });
                }
            });
            let mut out = out.into_inner().unwrap_or_else(|e| e.into_inner());
            let retry_alone = retry_alone.into_inner().unwrap_or_else(|e| e.into_inner());
            if !retry_alone.is_empty() && !self.ctx.expired() && !gate.was_stopped() {
                crate::handles::drain_waiting();
                let place = &gate.places(1)[0];
                for fam in retry_alone {
                    crate::handles::clear_fd_exhausted();
                    let res = refresh(fam, place);
                    if crate::handles::take_fd_exhausted() {
                        gate.mark_fd_exhausted();
                        break;
                    }
                    out.insert(fam, res);
                }
            }
            out
        };
        if gate.was_fd_exhausted() {
            return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
        }
        places.clear();
        for family in gate.take_unread() {
            unread.push(family);
            crate::handles::clear_fd_exhausted();
            fresh.insert(family, refresh(family, &gate.places(1)[0]));
            if crate::handles::take_fd_exhausted() {
                gate.mark_fd_exhausted();
            }
        }
        let linked = gate.newly_linked();
        let is_same = gate.is_same(|i| second.wants(i));
        if gate.was_fd_exhausted() {
            return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
        }
        // Asked in every search, so this does not tell that something was found.
        let is_whole = can_read && linked.is_some();
        if !is_whole && !self.ctx.expired() {
            self.ctx.note("search", UNCHECKED, None, 1);
        }
        let mut verified = Vec::with_capacity(found.len());
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for f in found {
            let Some(family) = gate.family(&f.reference) else {
                if seen.insert(name_of(&f)) {
                    verified.push(f);
                }
                continue;
            };
            if linked.as_ref().is_none_or(|new| new.contains(&family)) || !is_same && unread.contains(&family) {
                continue;
            }
            if !gate.family_needs_fresh(family) {
                if seen.insert(name_of(&f)) {
                    verified.push(f);
                }
                continue;
            }
            if let Some(entries) = fresh.get(&family).and_then(Option::as_ref)
                && let Some(g) = again(entries, &f)
                && seen.insert(name_of(g))
            {
                verified.push(g.clone());
            }
        }
        if gate.was_stopped() || self.ctx.expired() {
            return Err(Failure::new(Code::Broken, LATE));
        }
        found = verified;
        // The text of some can have changed, and their scores with it.
        fn place(f: &Found) -> Rank<'_> {
            (f.score, f.newest, &f.reference, (&f.mark, f.archived, &f.file))
        }
        found.sort_by(|a, b| best_first(place(a), place(b)));
        name_apart(&mut found, &marks);
        let warnings = self.warnings();
        if !self.policy.totals {
            // These would tell that something hidden is there, or when it changes.
            let searched = Coverage { incomplete: !is_whole, totals_withheld: true, warnings, ..Coverage::default() };
            return Ok(SearchAnswer { conversations: found, searched });
        }
        let searched = gate.jobs.iter().map(|(i, _)| *i).collect::<std::collections::BTreeSet<_>>();
        let searched = searched.into_iter().filter(|i| second.wants(*i));
        let sources: Vec<SourceCount> = searched
            .map(|i| {
                let (conversations, messages) = gate.counts.get(&i).copied().unwrap_or_default();
                SourceCount { source: all[i].adapter.id().to_owned(), conversations, messages }
            })
            .collect();
        Ok(SearchAnswer {
            conversations: found,
            searched: Coverage {
                conversations: sources.iter().map(|s| s.conversations).sum(),
                messages: sources.iter().map(|s| s.messages).sum(),
                sources,
                incomplete: !is_whole,
                excluded: gate.excluded,
                warnings,
                ..Coverage::default()
            },
        })
    }

    /// A restricted caller learns only that something could not be read: a path,
    /// a number or an error text can come from what it may not see.
    fn warnings(&self) -> Vec<Warning> {
        let all = self.ctx.warnings();
        if !self.policy.is_restricted() {
            return all;
        }
        const SKIPPED: &str = "some data was skipped. `threadgrep sources` on that computer names it";
        let as_is = |said: &str| [UNCHECKED, UNKNOWN_LINKS].into_iter().find(|known| *known == said);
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
                gate.survey(self.policy.hidden(request.hidden), |_, _, _| false, || (), |_, _, _, _| ())?;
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
            if gate.was_fd_exhausted() {
                return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
            }
            if self.ctx.expired() || gate.was_stopped() {
                return Err(Failure::new(Code::Broken, LATE));
            }
            if !can_read {
                return Err(unchecked());
            }
        }
        if !self.can_look_again(gate.as_ref(), early.as_ref()) {
            if gate.is_some_and(|g| g.was_fd_exhausted()) {
                return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
            }
            return Err(unchecked());
        }
        shown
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
        let mut found: Vec<(Conversation, Job, Left, u64)> = Vec::new();
        let mut take = |mut c: Conversation, job: &Job, left: Left, links: &HashMap<String, Link>| {
            c.archived |= job.1.place == Place::Archive || links.get(&c.key()).is_some_and(|l| l.archived);
            let is_allowed =
                checked.is_some() || self.policy.check(&c).is_ok() && self.policy.admits(&c, links.get(&c.key()));
            if c.id != id || !is_allowed {
                return;
            }
            let own = mark_of(&c);
            if mark.is_some_and(|m| !marked("", own).ends_with(m)) {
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
            if !own.is_empty() && gate.family_needs_fresh(family) {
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
        if found.len() > 1 {
            let message = message.map(|m| format!("@{m}")).unwrap_or_default();
            let names: Vec<String> = found.iter().take(5).map(|f| marked(name, f.3) + &message).collect();
            let why = format!("{} conversations have this name. Write one of: {}", found.len(), names.join(", "));
            return Err(Failure::new(Code::BadRequest, why));
        }
        let Some((mut c, (i, unit), left, own)) = found.pop() else {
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
        let mut head = head(i, &all[i], &unit, &c, link, 200, left);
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
            reference: if mark.is_some() { marked(name, own) } else { c.key() },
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
        let key = |(i, unit): &Job| crate::index::key(all[*i].adapter.id(), &unit.path);
        index.save(&jobs.iter().chain(&older).filter(is_on).map(key).collect(), quiet.deadline)
    }

    /// Reads every transcript once, so that the index knows all of them.
    pub fn build_index(&self, index: &Index) -> std::io::Result<()> {
        let all = sources::configured(self.settings, &self.ctx.env);
        let (jobs, older) = self.states(&all, &[], Archived::Include, &[]);
        let jobs: Vec<Job> = jobs.into_iter().chain(older).filter(|(i, _)| all[*i].adapter.is_one_file()).collect();
        let next = AtomicUsize::new(0);
        let ask = Ask { subagents: true, ..Ask::default() };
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

struct Filter<'a> {
    request: &'a SearchRequest,
    policy: &'a Policy,
    archived: Archived,
    hidden: bool,
    links: &'a HashMap<String, Link>,
    /// What the damaged records of other tools can be about.
    lost: Option<&'a Lost>,
    sources: &'a [Configured],
    exclude: Vec<&'a str>,
    skip: Vec<&'a str>,
    /// With an exclusion list, everything is matched twice. The first time only
    /// ranks: its text is not checked yet, so none of it is kept.
    is_first: bool,
    ctx: &'a Ctx,
}

impl Filter<'_> {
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
        let title = title_of(c, link, Left::All).map(|t| text::normalize(t, matcher.fold)).filter(|t| !t.is_empty());
        let title_hit = title.as_deref().is_some_and(|t| {
            let (terms, _) = matcher.look(t);
            terms.exact != Mask::default() || terms.near != Mask::default()
        });
        for m in &c.messages {
            if (!self.hidden && m.hidden)
                || (!self.request.subagents && m.sidechain)
                || !self.request.role.admits(m.role)
                || m.text.trim().is_empty()
            {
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
            let low = text::normalize(&m.text, matcher.fold);
            let (terms, _) = matcher.look(&low);
            if terms.exact != Mask::default() || terms.near != Mask::default() {
                return true;
            }
        }
        false
    }

    /// Checks one conversation, then counts and matches its messages. What the
    /// policy refuses is dropped before anything about it is counted, because
    /// the counts influence the scores.
    fn take(&self, source: usize, unit: &Unit, mut c: Conversation, left: Left, matcher: &Matcher, part: &mut Part) {
        if !self.wants(source) {
            return;
        }
        // Half a conversation does not name all of its folders.
        if self.policy.is_restricted() && self.ctx.expired() {
            return;
        }
        let link = self.links.get(&c.key());
        c.archived |= unit.place == Place::Archive || link.is_some_and(|l| l.archived);
        // The gate asked this already. A rule can have removed the folder since.
        let checked = if self.policy.is_guarded() { Ok(()) } else { self.policy.check(&c) };
        match checked {
            Ok(()) => {}
            Err(Refusal::Archived) => return,
            Err(Refusal::Outside) => return part.outside += 1,
            Err(Refusal::UnknownFolder) => return part.unknown += 1,
            Err(Refusal::Unsure) => return self.ctx.note("search", UNCHECKED, None, 1),
        }
        let is_known = self.lost.is_none_or(|lost| self.policy.knows(&c.key(), lost));
        if !is_known || !self.policy.admits(&c, link) {
            return;
        }
        let mark = mark_of(&c);
        if !is_unique(&c.key()) {
            part.marks.entry(c.key()).or_default().insert(mark);
        }
        let subagent = c.subagent || link.is_some_and(|l| l.subagent);
        let names: Vec<&str> = c
            .aliases
            .iter()
            .map(String::as_str)
            .chain(c.parent.as_deref())
            .chain(link.map(|l| l.outer.as_str()).filter(|o| !o.is_empty()))
            .collect();
        let skipped = |name: &str| self.skip.contains(&name);
        if (subagent && !self.request.subagents)
            || self.archived == (if c.archived { Archived::Exclude } else { Archived::Only })
            || skipped(&c.key())
            || skipped(&marked(&c.key(), mark))
            || skipped(&c.id)
            || names.iter().any(|n| skipped(n))
            || !self.folder(&c)
        {
            return;
        }
        hide_not_typed(&mut c, link);
        let dated = self.request.since.is_some() || self.request.until.is_some();
        let mut undated = 0;
        let said = |m: &Message| {
            (self.hidden || !m.hidden)
                && (self.request.subagents || !m.sidechain)
                && self.request.role.admits(m.role)
                && !m.text.trim().is_empty()
        };
        let title = title_of(&c, link, left).map(|t| text::normalize(t, matcher.fold)).filter(|t| !t.is_empty());
        let mut matches: Vec<Match> = Vec::new();
        // Messages with the same terms differ only by length in the end, so the
        // text of a few of them is enough.
        let mut best: HashMap<_, Vec<(usize, usize)>> = HashMap::new();
        let (mut count, mut latest) = (0, i64::MIN);
        let mut browse_best: Option<&Message> = None;
        for (i, m) in c.messages.iter().filter(|m| said(m)).enumerate() {
            if i % 256 == 255 && self.ctx.expired() {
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
            let mut low = title.clone().unwrap_or_default();
            low.push('\n');
            low.push_str(&text::normalize(&m.text, matcher.fold));
            let (terms, phrases) = matcher.look(&low);
            let Terms { exact, near, .. } = terms;
            for i in 0..matcher.finders.len() {
                part.exact[i] += u64::from(has(&exact, i));
                part.near[i] += u64::from(has(&exact, i) || has(&near, i));
            }
            if exact == Mask::default() && near == Mask::default() {
                continue;
            }
            let chars = low.chars().count();
            let weight = if self.request.scoring.length_penalty > 0.0 { chars } else { 0 };
            let kept = best.entry((terms, phrases, m.role == Role::User)).or_default();
            let place = kept.partition_point(|(w, _)| *w <= weight);
            let wanted = !self.is_first && place < self.request.hits && part.kept.load(Ordering::Relaxed) <= MAX_KEPT;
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
                .filter(|(_, w)| wanted && w.terms.iter().any(|t| has(&exact, *t) || has(&near, *t)))
                .map(|(i, w)| {
                    let finders: Vec<&Finder> = w.terms.iter().map(|t| &matcher.finders[*t]).collect();
                    (
                        i as u8,
                        text::snippet(&m.text, &finders, Some(&matcher.slips), matcher.fold, matcher.snippet_chars),
                    )
                })
                .collect();
            part.kept.fetch_add(snippets.iter().map(|s| s.1.len()).sum(), Ordering::Relaxed);
            matches.push(Match { key: m.key.clone(), time: m.time, role: m.role, chars, terms, phrases, snippets });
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
            let mut head = head(source, &self.sources[source], unit, &c, link, self.request.title_chars, left);
            head.latest = latest;
            head.unpack = head.unpack.map(|file| self.policy.unpack(file));
            head.mark = format!("{mark:016x}");
            head.subagent = subagent;
            if self.policy.needs_late_look() {
                // The first one can be the title.
                let typed = c.messages.iter().filter(|m| !m.hidden && m.role == Role::User);
                let keys: HashSet<&str> = matches.iter().map(|m| m.key.as_str()).collect();
                // Who gets hidden text of any role gets it also when nobody typed it.
                let may_stay = self.hidden && self.request.role.admits(Role::System);
                let decides = |(i, m): &(usize, &Message)| {
                    !may_stay && (*i == 0 && !self.hidden || keys.contains(m.key.as_str()))
                };
                let shown = typed.enumerate().filter(decides);
                head.typed = shown.map(|(_, m)| sources::mark(&m.text)).collect();
            }
            part.talks.push(Talk { head, matches, undated, messages: count });
        }
    }

    /// The caller asked for this source and may have it.
    fn wants(&self, source: usize) -> bool {
        let id = self.sources[source].adapter.id();
        self.policy.source(id) && (self.request.sources.is_empty() || self.request.sources.iter().any(|s| s == id))
    }

    fn folder(&self, c: &Conversation) -> bool {
        let under = |wanted: &str| {
            let full = self.ctx.env.expand(wanted);
            c.folders.iter().any(|f| {
                if full.is_absolute() {
                    Path::new(f).starts_with(&full)
                } else {
                    // A bare name matches a folder with that name on the way.
                    let parts: Vec<&str> = f.split('/').filter(|p| !p.is_empty()).collect();
                    let want: Vec<&str> = wanted.split('/').filter(|p| !p.is_empty()).collect();
                    !want.is_empty() && parts.windows(want.len()).any(|w| w == want)
                }
            })
        };
        (self.request.folders.is_empty() || self.request.folders.iter().any(|f| under(f)))
            && !self.exclude.iter().any(|f| under(f))
    }
}

/// Another agent wrote these in the user's name.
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

fn head(
    index: usize,
    s: &Configured,
    unit: &Unit,
    c: &Conversation,
    link: Option<&Link>,
    title_chars: usize,
    left: Left,
) -> Head {
    let may_folder = !matches!(left, Left::Some { folder: false, .. });
    let given = title_of(c, link, left).map(str::to_owned);
    let first = || {
        let typed = |m: &&Message| !m.hidden && m.role == Role::User;
        c.messages.iter().find(typed).or_else(|| c.messages.iter().find(|m| !m.hidden)).map(|m| m.text.clone())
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
        mark: String::new(),
        latest: i64::MIN,
        file: unit.path.clone(),
        typed: vec![],
    }
}

struct Scored {
    score: f64,
    /// Score, match and wording of the messages, best first.
    hits: Vec<(f64, usize, u8)>,
}

/// The score of a message for a wording is the share of the wording that it
/// contains, with rare terms counting more, then adjusted for an exact phrase,
/// for the speaker and for the length.
fn score_talk(talk: &Talk, matcher: &Matcher, weights: &[(f64, f64)], s: &Scoring) -> Option<Scored> {
    // Count each term once across the messages that passed the filters.
    // A typo alone cannot supply a detail from another message.
    let mut covered = Mask::default();
    let mut written = Mask::default();
    if s.context_weight > 0.0 && talk.matches.len() > 1 {
        for m in &talk.matches {
            for i in 0..covered.len() {
                covered[i] |= m.terms.exact[i];
                written[i] |= m.terms.exact[i] & !m.terms.forms[i];
            }
        }
    }
    let mut hits = Vec::new();
    for (at, m) in talk.matches.iter().enumerate() {
        let mut best: Option<(f64, u8)> = None;
        for (i, w) in matcher.wordings.iter().enumerate() {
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
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, i as u8));
            }
        }
        hits.extend(best.map(|(score, wording)| (score, at, wording)));
    }
    // Of equal ones, those come first whose text was kept.
    let has_text = |at: usize| !talk.matches[at].snippets.is_empty();
    hits.sort_by(|a, b| b.0.total_cmp(&a.0).then(has_text(b.1).cmp(&has_text(a.1))).then(a.1.cmp(&b.1)));
    Some(Scored { score: hits.first()?.0, hits })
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
type Rank<'a> = (f64, (i64, usize), &'a str, (&'a str, bool, &'a std::path::Path));

impl Head {
    fn place(&self, score: f64, latest: i64) -> Rank<'_> {
        (score, (latest, self.source), &self.id, (&self.mark, self.archived, &self.file))
    }
}

fn best_first(a: Rank, b: Rank) -> std::cmp::Ordering {
    let ((x, (latest_a, source_a), id_a, record_a), (y, (latest_b, source_b), id_b, record_b)) = (a, b);
    let by_place = y.total_cmp(&x).then(latest_b.cmp(&latest_a)).then(source_a.cmp(&source_b));
    by_place.then_with(|| (id_a, record_a).cmp(&(id_b, record_b)))
}

/// The best conversations, not more than the limit.
fn score(
    talks: Vec<Talk>,
    matcher: &Matcher,
    request: &SearchRequest,
    messages: u64,
    exact: &[u64],
    near: &[u64],
    sample: Option<u64>,
) -> Vec<Found> {
    let mut out = ranked(talks, matcher, request, messages, exact, near, sample);
    out.truncate(request.limit);
    out
}

/// All conversations that fit, the best first.
fn ranked(
    talks: Vec<Talk>,
    matcher: &Matcher,
    request: &SearchRequest,
    messages: u64,
    exact: &[u64],
    near: &[u64],
    sample: Option<u64>,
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
            let Talk { head, mut matches, messages, .. } = talk;
            let reference = format!("{}:{}", head.source_id, head.id);
            let hits: Vec<Hit> = matches
                .drain(..)
                .take(1)
                .map(|mut m| Hit {
                    reference: format!("{reference}@{}", m.key),
                    time: m.time.map(time::iso),
                    role: m.role,
                    text: m.snippets.pop().map_or_else(String::new, |(_, t)| t),
                })
                .collect();
            Found {
                also: head.keys.into_iter().skip(1).collect(),
                mark: head.mark,
                file: head.file,
                newest: (head.latest, head.source),
                reference,
                source: head.source_id,
                title: head.title,
                folder: head.folder,
                archived: head.archived,
                subagent: head.subagent,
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
    let retry = sample.map(|n| weights(n, exact, near, s));
    let weights = weights(messages, exact, near, s);
    let mut scored: Vec<(Talk, Scored)> = talks
        .into_iter()
        .filter_map(|t| {
            // Keep the original score of every hit and the requested cutoff.
            let hit = score_talk(&t, matcher, &weights, s).or_else(|| score_talk(&t, matcher, retry.as_deref()?, s))?;
            Some((t, hit))
        })
        .collect();
    scored.sort_by(|(a, x), (b, y)| {
        let ((a, x), (b, y)) = ((&a.head, x.score), (&b.head, y.score));
        best_first(a.place(x, a.latest), b.place(y, b.latest))
    });
    let found = scored.into_iter().map(|(talk, scored)| {
        let Talk { head, mut matches, .. } = talk;
        let reference = format!("{}:{}", head.source_id, head.id);
        let hits: Vec<Hit> = scored
            .hits
            .iter()
            .take(request.hits)
            .map(|(_, at, wording)| {
                let m = &mut matches[*at];
                let text = m.snippets.iter_mut().find(|(i, _)| i == wording).map(|(_, t)| std::mem::take(t));
                Hit {
                    reference: format!("{reference}@{}", m.key),
                    time: m.time.map(time::iso),
                    role: m.role,
                    text: text.unwrap_or_default(),
                }
            })
            .collect();
        Found {
            also: head.keys.into_iter().skip(1).collect(),
            mark: head.mark,
            file: head.file,
            newest: (head.latest, head.source),
            typed: head.typed,
            reference,
            source: head.source_id,
            title: head.title,
            folder: head.folder,
            archived: head.archived,
            subagent: head.subagent,
            score: scored.score,
            link: head.link,
            resume: head.resume,
            unpack: head.unpack,
            more: (scored.hits.len() - hits.len()) as u64,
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
    format!("{reference}~{}", &format!("{mark:016x}")[..8])
}

/// Splits what `marked` made. An id can also end like that by itself.
fn unmarked(reference: &str) -> Option<(&str, &str)> {
    let (name, mark) = reference.rsplit_once('~')?;
    (mark.len() == 8 && mark.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some((name, mark))
}

/// What tells two conversations with the same id apart: the first message and
/// its time.
fn mark_of(c: &Conversation) -> u64 {
    let first = c.messages.iter().find(|m| !m.hidden);
    first.map_or(0, |m| sources::mark(&m.text) ^ (m.time.unwrap_or(0) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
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

fn name_of(found: &Found) -> (String, String) {
    (found.reference.clone(), found.mark.clone())
}

/// The record that `old` became when it was read again. Its first message can have
/// changed, and with it the mark. Another conversation with the same id does not count,
/// unless a session joined both of them to one record.
fn again<'a>(all: &'a [Found], old: &Found) -> Option<&'a Found> {
    let rank = |new: &Found| match (new.reference == old.reference, new.file == old.file, new.mark == old.mark) {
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
    a.reference == b.reference && (a.mark == b.mark || is_unique(&a.reference))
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
    // First decide the copies: local first, and between two remote copies the order decides.
    all.sort_by(|a, b| {
        let ((fa, a_remote), (fb, b_remote)) = (found(a), found(b));
        a_remote.cmp(&b_remote).then_with(|| order(fa, fb))
    });
    let mut out: Vec<T> = Vec::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for item in all {
        let (new, remote) = found(&item);
        // One computer can have to tell two conversations apart and another not.
        let name = unmarked(&new.reference).map_or(new.reference.as_str(), |(name, _)| name);
        let known = by_name.entry(name.to_owned()).or_default();
        let twin = |i: &usize| {
            let (old, _) = found(&out[*i]);
            !old.mark.is_empty() && old.mark == new.mark
        };
        if remote && known.iter().any(twin) {
            continue;
        }
        known.push(out.len());
        out.push(item);
    }
    out.sort_by(|a, b| {
        let ((fa, a_remote), (fb, b_remote)) = (found(a), found(b));
        order(fa, fb).then_with(|| a_remote.cmp(&b_remote))
    });
    out
}

#[cfg(test)]
pub use tests::{BETWEEN, FIRST_CHECK, LAST_CHECK, SECOND_TRY, a_step_ends, another_program_writes, begins};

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
    /// After the survey, and before anything is checked.
    pub const FIRST_CHECK: usize = usize::MAX - 1;
    /// After the first check, and before anyone asks which databases can be read.
    pub const SECOND_TRY: usize = usize::MAX - 2;
    /// Between the two readings of the last look at T3 Code, which must be one moment.
    pub const BETWEEN: usize = usize::MAX - 3;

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
        let long = "a lantern with many more words after it, so that it counts for less";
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
        let edited = "a lantern three and even some more words";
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

    /// Two databases can have a thread with the same id. Each one counts by itself.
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
        for (change, rule) in &cases {
            for limit in [1, 9] {
                let home = tempfile::tempdir().unwrap();
                let home = &home.path().canonicalize().unwrap();
                std::fs::create_dir(home.join("open")).unwrap();
                let sql = format!("update projection_projects set workspace_root = '{}'", home.join("open").display());
                t3(home, "one", &[["root", "a lantern in one"]]).execute_batch(&sql).unwrap();
                t3(home, "two", &[["root", "a lantern in two"]]).execute_batch(&format!("{sql};{change}")).unwrap();
                let roots = ["one", "two"].map(|r| home.join(r).display().to_string());
                let set = |s: &mut Settings| {
                    rule(s, home);
                    s.sources.entry("t3code".into()).or_default().roots = roots.to_vec();
                };
                let ask = json!({"queries": ["lantern"], "limit": limit});
                let found = plain(home, set, ask, Box::new(|| ()));
                assert_eq!(names(&found), ["t3code:root"], "{change}, {limit}");
                assert_eq!(found.conversations[0].hits[0].text, "a lantern in one");
                assert!(found.searched.warnings.is_empty());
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
            // and the links (4).
            assert!(get(5).is_none(), "{case}: there are more readings");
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
            for reading in [2, 3] {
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
        before("state", &path, || inject_emfile(100));
        before("state", &path, || inject_emfile(100));
        let got = answer(&settings);
        assert!(!is_waiting(&path), "the control: it was refused twice");
        assert_eq!(got.error.map(|e| e.message).as_deref(), Some(TOO_MANY_OPEN_FILES));
        // The second try has only the time that is left of the request.
        settings.serve.max_seconds = 2;
        let start = std::time::Instant::now();
        before("state", &path, || inject_emfile(100));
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
        WRITE.set(Some((FIRST_CHECK, Box::new(write))));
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
}
