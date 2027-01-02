//! What a search run shares: where it may look, how long, and what went wrong.

use crate::exclude::{self, Exclusions, Heard, Spare, Spot};
use crate::index::{Index, Pick, Picks, State};
use crate::lines::Guard;
use crate::sources::Named;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// The environment, passed in so that tests can replace it.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub home: PathBuf,
    pub vars: BTreeMap<String, String>,
}

impl Env {
    pub fn real() -> Self {
        let vars: BTreeMap<_, _> =
            std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
        Self { home: vars.get("HOME").map(PathBuf::from).unwrap_or_default(), vars }
    }

    /// The environment of `serve`. An ssh server can accept variables from the
    /// caller, so the home folder comes from the account, and a variable counts
    /// only after [`Env::keep`] was told its name by the serving side.
    pub fn of_account(home: Option<PathBuf>) -> Option<Self> {
        let account = || Some(nix::unistd::User::from_uid(nix::unistd::getuid()).ok()??.dir);
        Some(Self { home: home.or_else(account).filter(|h| h.is_absolute())?, vars: BTreeMap::new() })
    }

    /// Takes over the variables with these names.
    pub fn keep(&mut self, names: &[String], from: &Env) {
        self.vars = from.vars.iter().filter(|(k, _)| names.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
    }

    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// Replaces a leading `~`.
    pub fn expand(&self, path: &str) -> PathBuf {
        match path.strip_prefix('~') {
            Some("") => self.home.clone(),
            Some(rest) if rest.starts_with('/') => self.home.join(rest.trim_start_matches('/')),
            _ => PathBuf::from(path),
        }
    }

    /// A folder below an XDG base folder, or below its default in the home folder.
    pub fn xdg(&self, var: &str, default: &str, rest: &str) -> PathBuf {
        self.var(var).map_or_else(|| self.home.join(default), PathBuf::from).join(rest)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Warning {
    pub source: String,
    pub message: String,
    /// How many times it happened.
    pub count: u64,
    /// One file it happened in. Left out when the serving side is restricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
}

/// Source and message, with the count and one example.
pub type Warnings = BTreeMap<(String, String), (u64, Option<String>)>;

/// Collects problems from all threads and joins the ones that are alike.
#[derive(Default)]
struct Report {
    warnings: Mutex<Warnings>,
}

impl Report {
    fn add(&self, source: &str, message: impl Into<String>, path: Option<&Path>, count: u64) {
        let mut all = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
        let entry = all.entry((source.to_owned(), message.into())).or_default();
        entry.0 += count;
        if entry.1.is_none() {
            entry.1 = path.map(|p| p.display().to_string());
        }
    }

    fn is_empty(&self) -> bool {
        self.warnings.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    fn take(&self) -> Vec<Warning> {
        let mut all = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *all)
            .into_iter()
            .map(|((source, message), (count, example))| Warning { source, message, count, example })
            .collect()
    }
}

/// What could not be read. The exclusion list hides everything that it could
/// belong to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lost {
    /// Something in the file or folder that is being read.
    pub unit: bool,
    /// Something that can belong to any conversation of these sources.
    pub sources: BTreeSet<String>,
    /// Something of these conversations, as `source:id`.
    pub names: BTreeSet<String>,
    /// Those of `names` that something was lost of themselves, and not only of a subagent.
    pub own: BTreeSet<String>,
    /// Transcripts of these sources can be in a place that cannot be read. So one
    /// that another tool names and that was not found can be there.
    pub absent: BTreeSet<String>,
    /// Nobody knows which conversations of these sources something hidden belongs to.
    pub kin: BTreeSet<String>,
    /// The same as `own`, by source, when a file name does not tell the whole id.
    pub like: BTreeSet<(String, Named)>,
}

impl Lost {
    /// Not `unit`: that one is about another file or folder.
    pub fn add(&mut self, other: Lost) {
        self.sources.extend(other.sources);
        self.names.extend(other.names);
        self.own.extend(other.own);
        self.absent.extend(other.absent);
        self.kin.extend(other.kin);
        self.like.extend(other.like);
    }
}

/// What one reading of a file learned beside the conversations in it.
#[derive(Default)]
struct Notes {
    lost: Lost,
    /// The rules with a word somewhere in the file.
    heard: Heard,
    /// The same for one conversation of a file that holds several, by its id.
    heard_by_id: HashMap<String, Heard>,
    /// Links that were followed: where each stood and where it led.
    followed: Vec<(PathBuf, PathBuf)>,
    /// Every file that was read to its end for a conversation.
    files: Vec<PathBuf>,
    /// The ids of all conversations that a file with several of them names.
    named: HashSet<String>,
    /// Why nothing came out of a file, although nothing is wrong with it.
    left_out: Option<&'static str>,
    is_empty: bool,
    /// An older copy was skipped, because this pass has no use for it.
    has_skipped: bool,
    /// The lines that told something, and the length of the longest line.
    picks: (Vec<Pick>, u64),
    /// The files that were read for the index or the survey, as they were when they were opened.
    opened: Vec<State>,
}

/// Passed to every adapter call.
///
/// There are two ways to report a problem, and the exclusion list of `serve`
/// depends on the difference. After [`Ctx::warn`], everything that the file
/// could belong to is hidden. [`Ctx::note`] is only for a problem that hides no
/// text, title or folder, or whose conversation was named with [`Ctx::lose`].
/// When in doubt, use `warn`.
pub struct Ctx {
    pub env: Arc<Env>,
    pub deadline: Option<Instant>,
    /// A longer line in a text file is skipped with a warning.
    pub max_line: usize,
    /// A compressed file is read up to this size.
    pub max_unpacked: u64,
    /// How many connections may read one database at the same time.
    pub threads: usize,
    report: Arc<Report>,
    stopped: Arc<AtomicBool>,
    /// Databases that some look in this request has seen, also when they are gone by now.
    there: Arc<Mutex<BTreeSet<PathBuf>>>,
    fd_retry: Arc<AtomicBool>,
    unread: Arc<AtomicBool>,
    fd_real: Arc<AtomicBool>,
    fd_exhausted: Arc<AtomicBool>,
    list: Option<Arc<Exclusions>>,
    /// Some rule that looks at more than one record is active in this request. Then
    /// nothing may be skipped without a reason that has a name: see [`Ctx::leave_out`].
    ///
    /// Adapters cannot see it, because rules without a list need copies too. They ask
    /// [`Ctx::may_leave_out`], [`Ctx::hears_all`] or [`Ctx::doubts_all`].
    is_ruled: bool,
    /// This pass only learns which conversations belong together. What it does not look
    /// at, such as a long tool result, is read again for each candidate.
    pub is_survey: bool,
    /// Every copy is passed on although no rule looks at more than one record.
    pub gives_copies: bool,
    /// The database was already heard, all at once.
    pub is_told: bool,
    /// Files that are checked with other conversations of the same family. The rest
    /// of what lies in the folders of a conversation is checked with it.
    pub checked: Arc<HashSet<PathBuf>>,
    /// Set once the family being checked is already known to be hidden.
    pub cancel: Option<Arc<AtomicBool>>,
    /// The same flag outside of an [`Ctx::attempt`], which only reads it.
    outer: Option<Arc<AtomicBool>>,
    /// Per-request cache for database unindexed table scans.
    pub db_cache: Option<Arc<crate::db::RequestCache>>,
    /// The threads that may help to listen to a long file.
    pub spare: Option<Arc<Spare>>,
    /// Other threads can listen to the present file now, so its lines are not heard in order.
    is_shared: AtomicBool,
    /// A text had too many levels of escapes at such a moment. That ends this reading and
    /// nothing else: see [`Ctx::is_in_doubt`].
    in_doubt: AtomicBool,
    /// Tells which lines of an unchanged file a search needs.
    pub index: Option<Arc<Index>>,
    /// Only these lines of the file are read.
    pub picks: Option<Arc<Picks>>,
    /// The index wants to know which lines told something.
    pub is_noted: bool,
    /// The reader found something in the present line.
    keeps: AtomicBool,
    notes: Mutex<Notes>,
}

impl Ctx {
    pub fn new(env: impl Into<Arc<Env>>, deadline: Option<Instant>) -> Self {
        Self {
            env: env.into(),
            deadline,
            max_line: crate::lines::MAX_LINE,
            max_unpacked: crate::lines::MAX_UNPACKED,
            threads: 1,
            report: Arc::default(),
            stopped: Arc::default(),
            there: Arc::default(),
            fd_retry: Arc::default(),
            unread: Arc::default(),
            fd_real: Arc::default(),
            fd_exhausted: Arc::default(),
            list: None,
            is_ruled: false,
            is_survey: false,
            gives_copies: false,
            is_told: false,
            checked: Arc::default(),
            cancel: None,
            outer: None,
            db_cache: None,
            spare: None,
            is_shared: AtomicBool::new(false),
            in_doubt: AtomicBool::new(false),
            index: None,
            picks: None,
            is_noted: false,
            keeps: AtomicBool::new(false),
            notes: Mutex::default(),
        }
    }

    /// For one file or folder: the same limits and warnings, and its own notes.
    pub fn one(&self) -> Self {
        Self {
            env: self.env.clone(),
            deadline: self.deadline,
            max_line: self.max_line,
            max_unpacked: self.max_unpacked,
            threads: self.threads,
            report: self.report.clone(),
            stopped: self.stopped.clone(),
            there: self.there.clone(),
            fd_retry: Arc::default(),
            unread: Arc::default(),
            fd_real: Arc::default(),
            fd_exhausted: self.fd_exhausted.clone(),
            list: self.list.clone(),
            is_ruled: self.is_ruled,
            is_survey: self.is_survey,
            gives_copies: self.gives_copies,
            is_told: false,
            checked: self.checked.clone(),
            cancel: self.cancel.clone(),
            outer: self.outer.clone(),
            db_cache: self.db_cache.clone(),
            spare: None,
            is_shared: AtomicBool::new(false),
            in_doubt: AtomicBool::new(false),
            index: self.index.clone(),
            picks: None,
            is_noted: false,
            keeps: AtomicBool::new(false),
            notes: Mutex::default(),
        }
    }

    /// Whether a rule of this request looks at more than one record.
    pub fn set_ruled(&mut self, is_ruled: bool) {
        self.is_ruled = is_ruled;
    }

    /// The same as [`Ctx::one`], for a look that sees what a rule depends on.
    pub fn ruled(&self) -> Self {
        Self { is_ruled: true, ..self.one() }
    }

    /// For one attempt to read a database, which can be thrown away. What it hears does not
    /// cancel the check of the family before [`Ctx::accept`].
    pub fn attempt(&self) -> Self {
        Self { cancel: self.cancel.as_ref().map(|_| Arc::default()), outer: self.cancel.clone(), ..self.one() }
    }

    /// Takes over everything that the last attempt heard.
    pub fn accept(&self, attempt: &Ctx) {
        self.absorb(attempt, None);
        if let Some(cancel) = self.cancel.as_ref().filter(|_| attempt.is_cancelled()) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The same limits with warnings of its own, which nobody sees. With a list,
    /// it listens for the words in it.
    pub fn quiet(&self, list: Option<Arc<Exclusions>>) -> Self {
        let is_ruled = self.is_ruled || list.is_some();
        Self { report: Arc::default(), stopped: Arc::default(), list, is_ruled, ..self.one() }
    }

    /// The same for the pass that only learns what belongs together.
    pub fn survey(&self) -> Self {
        Self { is_survey: true, ..self.quiet(None) }
    }

    /// For one reading with the index, which can be thrown away: with warnings of its own.
    pub fn apart(&self, picks: Option<Arc<Picks>>) -> Self {
        Self { report: Arc::default(), index: None, is_noted: picks.is_none(), picks, ..self.one() }
    }

    /// For a reading of more than the caller asked for: with warnings of its own.
    pub fn aside(&self) -> Self {
        Self { report: Arc::default(), ..self.one() }
    }

    pub fn has_warnings(&self) -> bool {
        !self.report.is_empty()
    }

    /// Nothing at all went wrong.
    pub fn is_clean(&self) -> bool {
        !self.expired() && !self.is_cancelled() && self.lost() == Lost::default() && self.report.is_empty()
    }

    /// Both learned the same beside the conversations.
    pub fn is_like(&self, other: &Ctx) -> bool {
        let (a, b) = (self.notes(), other.notes());
        (&a.files, &a.named, a.left_out, &a.followed) == (&b.files, &b.named, b.left_out, &b.followed)
    }

    /// Takes over everything from a reading [`Ctx::apart`].
    pub fn take_over(&self, part: &Ctx) {
        let (from, mut to) = (std::mem::take(&mut *part.notes()), self.notes());
        to.lost.unit |= from.lost.unit;
        to.lost.add(from.lost);
        to.files.extend(from.files);
        to.named.extend(from.named);
        to.followed.extend(from.followed);
        to.opened.extend(from.opened);
        to.left_out = from.left_out.or(to.left_out);
        to.is_empty |= from.is_empty;
        to.has_skipped |= from.has_skipped;
        for w in part.warnings() {
            self.report.add(&w.source, w.message, w.example.as_deref().map(Path::new), w.count);
        }
        self.absorb_fd_flags(part);
    }

    /// What the present line said counts for the conversation. The index remembers its place.
    pub fn keep(&self) {
        self.keeps.store(true, Ordering::Relaxed);
    }

    /// The present line was read. `is_first` counts too: it shows that the file is not empty.
    pub fn picked(&self, line: Pick, is_first: bool) {
        let is_kept = self.keeps.swap(false, Ordering::Relaxed);
        if is_kept || is_first {
            self.notes().picks.0.push(line);
        }
    }

    /// The file was read. This is the length of its longest line.
    pub fn measured(&self, longest: u64) {
        self.notes().picks.1 = longest;
    }

    pub fn opened(&self, file: State) {
        self.notes().opened.push(file);
    }

    /// Something was read, and all of it is this file. A reader that does not say what it
    /// opened teaches nothing. A folder on the way can be another one for a moment.
    pub fn has_read_only(&self, file: State) -> bool {
        let notes = self.notes();
        !notes.opened.is_empty() && notes.opened.iter().all(|opened| *opened == file)
    }

    pub fn picks(&self) -> (Vec<Pick>, u64) {
        std::mem::take(&mut self.notes().picks)
    }

    /// Some rule waits for what the files say.
    pub fn listens(&self) -> bool {
        self.list.is_some()
    }

    pub fn guard(&self) -> Guard {
        Guard { deadline: self.deadline, max_unpacked: self.max_unpacked }
    }

    pub fn mark_fd_retry(&self) {
        self.fd_retry.store(true, Ordering::Relaxed);
    }

    pub fn mark_fd_real(&self) {
        self.fd_real.store(true, Ordering::Relaxed);
        self.fd_retry.store(true, Ordering::Relaxed);
    }

    pub fn fd_flags(&self) -> (bool, bool) {
        let real = self.fd_real.load(Ordering::Relaxed);
        let retry = self.fd_retry.load(Ordering::Relaxed);
        (real, real || retry)
    }

    pub fn absorb_fd_flags(&self, from: &Ctx) {
        let (real, retry) = from.fd_flags();
        if real {
            self.mark_fd_real();
        } else if retry {
            self.mark_fd_retry();
        }
    }

    pub fn take_fd_flags(&self) -> (bool, bool) {
        let real = self.fd_real.swap(false, Ordering::Relaxed);
        let retry = self.fd_retry.swap(false, Ordering::Relaxed);
        (real, real || retry)
    }

    /// What the system refused to this thread counts for all who share these limits.
    pub fn pass_on_fd_flags(&self) {
        let (real, retry) = crate::handles::take_fd_flags();
        if real {
            self.mark_fd_real();
        } else if retry {
            self.mark_fd_retry();
        }
    }

    /// Some thread could not read a database for this look.
    pub fn mark_unread(&self) {
        self.unread.store(true, Ordering::Relaxed);
    }

    pub fn was_unread(&self) -> bool {
        self.unread.load(Ordering::Relaxed)
    }

    pub fn take_fd_retry(&self) -> bool {
        self.take_fd_flags().1
    }

    pub fn take_fd_real(&self) -> bool {
        self.take_fd_flags().0
    }

    pub fn mark_fd_exhausted(&self) {
        self.fd_exhausted.store(true, Ordering::Relaxed);
    }

    pub fn was_fd_exhausted(&self) -> bool {
        self.fd_exhausted.load(Ordering::Relaxed)
    }

    fn notes(&self) -> MutexGuard<'_, Notes> {
        self.notes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Something was not read.
    pub fn warn(&self, source: &str, message: impl Into<String>, path: Option<&Path>) {
        self.warn_many(source, message, path, 1);
    }

    pub fn warn_many(&self, source: &str, message: impl Into<String>, path: Option<&Path>, count: u64) {
        if count > 0 {
            self.notes().lost.unit = true;
            self.report.add(source, message, path, count);
        }
    }

    /// A problem that leaves nothing out, or only what [`Ctx::lose`] named.
    pub fn note(&self, source: &str, message: impl Into<String>, path: Option<&Path>, count: u64) {
        if count > 0 {
            self.report.add(source, message, path, count);
        }
    }

    /// A part of this conversation, `source:id`, was not read.
    pub fn lose(&self, name: impl Into<String>) {
        let (name, mut notes) = (name.into(), self.notes());
        notes.lost.own.insert(name.clone());
        notes.lost.names.insert(name);
    }

    /// Something that belongs to this conversation was not read, for example a subagent. The
    /// text of the conversation itself is there.
    pub fn lose_family(&self, name: impl Into<String>) {
        self.notes().lost.names.insert(name.into());
    }

    /// The same for what the name of its file tells.
    pub fn lose_named(&self, source: &str, named: Named) {
        if let Named::Whole(id) = &named {
            self.lose(format!("{source}:{id}"));
        }
        self.notes().lost.like.insert((source.to_owned(), named));
    }

    /// Something was not read, and it can belong to any conversation of a source.
    pub fn lose_source(&self, source: &str) {
        self.notes().lost.sources.insert(source.to_owned());
    }

    /// A conversation of this source was not read, and it can belong to any other one of it.
    pub fn lose_kin(&self, source: &str) {
        self.notes().lost.kin.insert(source.to_owned());
    }

    /// A folder that can hold any transcript of a source cannot be read.
    pub fn lose_absent(&self, source: &str) {
        self.notes().lost.absent.insert(source.to_owned());
    }

    /// There is a database with this name, whatever it is and whether it can be read.
    pub fn saw(&self, path: &Path) {
        self.there.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_owned());
    }

    /// True when nothing in this request has seen a database there.
    pub fn is_absent(&self, path: &Path) -> bool {
        if !crate::db::is_absent(path) {
            self.saw(path);
        }
        !self.there.lock().unwrap_or_else(|e| e.into_inner()).contains(path)
    }

    /// The databases in this folder that something in this request has seen.
    pub fn seen_in(&self, folder: &Path) -> Vec<PathBuf> {
        let there = self.there.lock().unwrap_or_else(|e| e.into_inner());
        there.iter().filter(|path| path.parent() == Some(folder)).cloned().collect()
    }

    /// The same for this folder and all folders in it.
    pub fn seen_below(&self, folder: &Path) -> Vec<PathBuf> {
        let there = self.there.lock().unwrap_or_else(|e| e.into_inner());
        there.iter().filter(|path| path.starts_with(folder)).cloned().collect()
    }

    pub fn lost(&self) -> Lost {
        self.notes().lost.clone()
    }

    pub fn warnings(&self) -> Vec<Warning> {
        self.report.take()
    }

    /// All warnings until now, for [`Ctx::reset_warnings`].
    pub fn copy_warnings(&self) -> Warnings {
        self.report.warnings.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Forgets the warnings of an attempt that counts no more.
    pub fn reset_warnings(&self, to: Warnings) {
        *self.report.warnings.lock().unwrap_or_else(|e| e.into_inner()) = to;
    }

    /// True when this pass decides about a conversation, so that everything that belongs
    /// to it is read. It does not depend on which rule is active.
    pub fn checks(&self) -> bool {
        self.is_ruled && !self.is_survey
    }

    /// True when nothing can depend on a record that nobody sees, so that its reader may leave it
    /// out: an older copy, a conversation that the tool deleted, or one without a message. The
    /// folder in it can hide another copy. Ask only when there is one, or for a whole database.
    /// Otherwise the reader passes it on as [`Conversation::gone`].
    ///
    /// [`Conversation::gone`]: crate::model::Conversation::gone
    pub fn may_leave_out(&self) -> bool {
        let may_skip = !self.is_ruled && !self.gives_copies;
        self.notes().has_skipped |= may_skip;
        may_skip
    }

    /// True when a rule needs the names and words of every record, also of one that nobody asked
    /// for. This does not decide what is passed on: see [`Ctx::may_leave_out`].
    pub fn hears_all(&self) -> bool {
        self.is_ruled
    }

    /// True when a list of the tool that cannot be read counts against every conversation, and not
    /// only against those that it leaves without a folder.
    pub fn doubts_all(&self) -> bool {
        self.is_ruled
    }

    pub fn has_skipped(&self) -> bool {
        self.notes().has_skipped
    }

    /// Nothing comes out of this file, and `why` says who checks it instead or why
    /// nobody has to. Without a reason, the rules treat it as a file that cannot be read.
    pub fn leave_out(&self, why: &'static str) {
        self.notes().left_out = Some(why);
    }

    pub fn is_left_out(&self) -> bool {
        self.notes().left_out.is_some()
    }

    /// The same for a file with the name of a conversation and nothing of it inside.
    pub fn leave_empty(&self, why: &'static str) {
        self.leave_out(why);
        self.notes().is_empty = true;
    }

    /// Another file answers for this one.
    pub fn is_answered(&self) -> bool {
        let notes = self.notes();
        notes.left_out.is_some() && !notes.is_empty
    }

    pub fn named(&self) -> HashSet<String> {
        std::mem::take(&mut self.notes().named)
    }

    /// True when the family being checked is already known to be hidden, or when only another
    /// reading can tell.
    pub fn is_cancelled(&self) -> bool {
        self.is_in_doubt() || self.cancel.iter().chain(&self.outer).any(|c| c.load(Ordering::Relaxed))
    }

    /// Takes a record as it was stored, before anything is left out of it. It
    /// counts for every conversation in the file.
    pub fn hear(&self, record: &str, spot: Spot) {
        if self.is_cancelled() {
            return;
        }
        if let Some(list) = &self.list {
            let mut notes = self.notes();
            let heard = list.listen(record, spot, &notes.heard);
            self.add(list, &mut notes, heard);
        }
    }

    fn add(&self, list: &Exclusions, notes: &mut Notes, mut heard: Heard) {
        // Lines from before this record can still wait for a thread. The words in it count.
        if heard.is_unclear() && self.is_shared.load(Ordering::Relaxed) {
            self.in_doubt.store(true, Ordering::Relaxed);
            heard = heard.hits();
        }
        notes.heard.add(heard);
        if let Some(cancel) = &self.cancel
            && list.hides_anywhere(&notes.heard)
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Runs `read`, which passes on the lines of a file of this size. Other threads listen to
    /// a long one, when there are some to spare.
    pub fn hear_lines<T>(&self, size: u64, read: impl FnOnce(&mut dyn FnMut(u64, &str)) -> T) -> T {
        match (&self.list, &self.spare) {
            (Some(list), Some(spare)) if size >= exclude::LONG as u64 => {
                let add = |heard: Heard| self.add(list, &mut self.notes(), heard);
                self.is_shared.store(true, Ordering::Relaxed);
                let out = list.listen_beside(spare, &add, read);
                self.is_shared.store(false, Ordering::Relaxed);
                out
            }
            _ => read(&mut |number, line| self.hear(line, Spot::Line(number))),
        }
    }

    /// Only one thread can tell what this file says, from its first line to its last. Of this
    /// reading, only the words count that it found: see [`Ctx::hits`].
    ///
    /// A rule that has its word is not looked for again, and what nobody looks for cannot be
    /// unclear. One thread knows the words of all lines before a record. With several, some of
    /// them are not known yet, so more rules look, and never fewer: a word that is found is
    /// found with one thread too, but a text can be unclear only here.
    pub fn is_in_doubt(&self) -> bool {
        self.in_doubt.load(Ordering::Relaxed)
    }

    /// The words that this reading found, in the file and by the id of a conversation. Only
    /// one thread hears the latter, so a text that is unclear there stays so.
    pub fn hits(&self) -> (Heard, HashMap<String, Heard>) {
        let notes = self.notes();
        (notes.heard.hits(), notes.heard_by_id.clone())
    }

    /// Adds the words of an earlier reading, because a file can have changed since. Only
    /// after this reading: a rule that has its word is not looked for again, and then a text
    /// that nobody can read would count for nothing.
    pub fn add_hits(&self, (heard, by_id): (Heard, HashMap<String, Heard>)) {
        let mut notes = self.notes();
        notes.heard.add(heard);
        by_id.into_iter().for_each(|(id, h)| notes.heard_by_id.entry(id).or_default().add(h));
    }

    /// This file was read to its end, and all of it was passed on.
    pub fn done(&self, path: &Path) {
        self.notes().files.push(path.to_owned());
    }

    pub fn files(&self) -> Vec<PathBuf> {
        std::mem::take(&mut self.notes().files)
    }

    /// True for a file that is checked somewhere else, or was already.
    pub fn is_checked(&self, path: &Path) -> bool {
        self.checked.contains(path) || self.notes().files.iter().any(|f| f == path)
    }

    /// The same for one conversation in a file that holds several.
    pub fn hear_about(&self, id: &str, record: &str, spot: Spot) {
        if self.is_ruled {
            let mut notes = self.notes();
            if !notes.named.contains(id) {
                notes.named.insert(id.to_owned());
            }
        }
        if self.is_cancelled() {
            return;
        }
        let Some(list) = &self.list else { return };
        let mut notes = self.notes();
        let heard = match notes.heard_by_id.get(id) {
            Some(known) => list.listen(record, spot, known),
            None => list.listen(record, spot, &Heard::default()),
        };
        if !heard.is_empty() {
            notes.heard_by_id.entry(id.to_owned()).or_default().add(heard);
        }
    }

    /// Adds already-heard exclusion state for one conversation id.
    pub fn add_heard(&self, id: &str, heard: Heard) {
        if !heard.is_empty() {
            self.notes().heard_by_id.entry(id.to_owned()).or_default().add(heard);
        }
    }

    /// Cancels the current family check if `id` is already unconditionally hidden.
    pub fn cancel_if_hidden(&self, id: &str) {
        let (Some(list), Some(cancel)) = (&self.list, &self.cancel) else { return };
        if self.notes().heard_by_id.get(id).is_some_and(|h| list.hides_anywhere(h)) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Takes over what a part of the file told about a conversation of its own.
    pub fn adopt(&self, id: &str, part: &Ctx) {
        self.absorb_fd_flags(part);
        let (heard, lost) = (part.heard(id), part.lost());
        let mut notes = self.notes();
        notes.lost.unit |= lost.unit;
        notes.lost.add(lost);
        if !id.is_empty() {
            notes.heard_by_id.entry(id.to_owned()).or_default().add(heard);
        }
    }

    /// Takes over all that a file told which belongs to every conversation here.
    pub fn adopt_all(&self, part: &Ctx) {
        self.absorb_fd_flags(part);
        let mut all = part.notes().heard.clone();
        part.notes().heard_by_id.values().for_each(|h| all.add(h.clone()));
        self.notes().heard.add(all.as_whole());
    }

    /// Takes over what several conversations of a database told, or one of them.
    pub fn absorb(&self, part: &Ctx, id: Option<&str>) {
        self.absorb_fd_flags(part);
        let (lost, heard) = {
            let part = part.notes();
            let one = |id: &str| part.heard_by_id.get(id).map(|h| (id.to_owned(), h.clone()));
            let all = || part.heard_by_id.iter().map(|(id, h)| (id.clone(), h.clone())).collect();
            (part.lost.clone(), id.map_or_else(all, |id| one(id).into_iter().collect::<Vec<_>>()))
        };
        let mut notes = self.notes();
        notes.lost.unit |= lost.unit;
        notes.lost.add(lost);
        heard.into_iter().for_each(|(id, h)| notes.heard_by_id.entry(id).or_default().add(h));
    }

    /// The same for a reading that was only about this conversation.
    pub fn absorb_as(&self, part: &Ctx, id: &str) {
        self.absorb(part, None);
        self.notes().heard_by_id.entry(id.to_owned()).or_default().add(part.heard(id));
    }

    /// The record on this line only gives a title, so it belongs to no message.
    pub fn title_at(&self, line: u64) {
        if self.list.is_some() {
            self.notes().heard.title_at(line);
        }
    }

    pub fn heard(&self, id: &str) -> Heard {
        let notes = self.notes();
        let mut all = notes.heard.clone();
        notes.heard_by_id.get(id).into_iter().for_each(|h| all.add(h.clone()));
        all
    }

    /// Only what was heard about this conversation by its id.
    pub fn heard_about(&self, id: &str) -> Heard {
        self.notes().heard_by_id.get(id).cloned().unwrap_or_default()
    }

    /// The conversations that these rules hide whatever their folders are.
    pub fn surely_hidden(&self) -> Vec<String> {
        let Some(list) = &self.list else { return vec![] };
        let notes = self.notes();
        notes.heard_by_id.iter().filter(|(_, h)| list.hides_anywhere(h)).map(|(id, _)| id.clone()).collect()
    }

    pub fn follow(&self, from: PathBuf, to: PathBuf) {
        self.notes().followed.push((from, to));
    }

    pub fn followed(&self) -> Vec<(PathBuf, PathBuf)> {
        std::mem::take(&mut self.notes().followed)
    }

    /// True once the time limit has passed. An adapter that gets `true` stops
    /// and returns what it has. The engine then marks the result incomplete.
    pub fn expired(&self) -> bool {
        if self.stopped.load(Ordering::Relaxed) {
            return true;
        }
        let late = self.deadline.is_some_and(|d| Instant::now() >= d);
        if late {
            self.stopped.store(true, Ordering::Relaxed);
        }
        late
    }

    pub fn was_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    /// Two worker threads that each hit a refused reading must both observe their own
    /// retry mark rather than one stealing the other's through a shared atomic.
    #[test]
    fn two_worker_threads_do_not_steal_each_others_fd_retry_mark() {
        let base = Ctx::new(Env::default(), None);
        let ready = Arc::new(Barrier::new(2));
        let marked = Arc::new(Barrier::new(2));
        let got: Vec<bool> = std::thread::scope(|s| {
            let mut handles = Vec::new();
            for _ in 0..2 {
                let ctx = base.one();
                let ready = Arc::clone(&ready);
                let marked = Arc::clone(&marked);
                handles.push(s.spawn(move || {
                    ready.wait();
                    ctx.mark_fd_retry();
                    marked.wait();
                    ctx.take_fd_retry()
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(got, vec![true, true], "both threads must observe their own refused-reading mark");
    }
}
