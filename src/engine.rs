//! Searches this computer: reads the units in parallel, scores every message,
//! and joins the records that belong to one conversation.

use crate::config::{Archived, Scoring, Settings};
use crate::context::Ctx;
use crate::exclude::{Exclusions, Left};
use crate::model::{Conversation, Message, Resume, Role};
use crate::policy::{Policy, Refusal};
use crate::protocol::{
    ArchiveRoot, Code, Coverage, Failure, Found, Hit, MAX_QUERIES, MAX_QUERY_CHARS, SearchAnswer, SearchRequest,
    ShowAnswer, ShowRequest, Shown, SourceCount,
};
use crate::sources::{self, Ask, Configured, Link, Place, Unit};
use crate::text::{self, Finder, Slips};
use crate::time;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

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
    wordings: Vec<Wording>,
    finders: Vec<Finder>,
    slips: Slips,
    fold: bool,
    snippet_chars: usize,
}

impl Matcher {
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
            wordings,
            finders: all.iter().map(|t| Finder::new(t, s.whole_word_below, s.word_forms)).collect(),
            slips: Slips::new(&all, s),
            fold: s.fold_accents,
            snippet_chars: request.snippet_chars,
        })
    }

    /// The terms in a message, as written and as a possible misspelling, and
    /// the wordings that it contains whole.
    fn look(&self, low: &str) -> (Mask, Mask, u32) {
        let (mut exact, mut near) = (Mask::default(), Mask::default());
        for (i, finder) in self.finders.iter().enumerate() {
            if finder.find(low).is_some() {
                set(&mut exact, i);
            }
        }
        self.slips.scan(low, |term, _| set(&mut near, term));
        let mut phrases = 0;
        for (i, w) in self.wordings.iter().enumerate() {
            if w.terms.len() > 1 && w.terms.iter().any(|t| has(&exact, *t)) && low.contains(&w.phrase) {
                phrases |= 1 << i;
            }
        }
        (exact, near, phrases)
    }
}

/// A message with at least one term.
struct Match {
    key: String,
    time: Option<i64>,
    role: Role,
    chars: usize,
    exact: Mask,
    near: Mask,
    phrases: u32,
    /// For each wording with a term in it: its number and the text to show.
    snippets: Vec<(u8, String)>,
}

/// A conversation with at least one match.
struct Talk {
    head: Head,
    matches: Vec<Match>,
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
    /// Every name of the conversation, its own first.
    keys: Vec<String>,
    latest: i64,
}

#[derive(Default)]
struct Part {
    talks: Vec<Talk>,
    counts: BTreeMap<usize, (u64, u64)>,
    /// Messages that contain each term, as written and nearly.
    exact: Vec<u64>,
    near: Vec<u64>,
    outside: u64,
    unknown: u64,
    undated: u64,
}

pub struct Engine<'a> {
    pub settings: &'a Settings,
    pub policy: &'a Policy,
    pub ctx: &'a Ctx,
}

/// A unit with the index of its source.
type Job = (usize, Unit);

impl Engine<'_> {
    fn sources(&self) -> Vec<Configured> {
        let mut all = sources::configured(self.settings, &self.ctx.env);
        all.retain(|s| s.enabled && self.policy.source(s.adapter.id()));
        all
    }

    /// Everything there is to read, the largest first.
    fn jobs(&self, all: &[Configured], only: &[String], archived: Archived, extra: &[ArchiveRoot]) -> Vec<Job> {
        let mut seen = HashSet::new();
        let mut jobs: Vec<Job> = Vec::new();
        let wanted = |s: &Configured| only.is_empty() || only.iter().any(|o| o == s.adapter.id());
        for (i, s) in all.iter().enumerate().filter(|(_, s)| wanted(s)) {
            jobs.extend(s.units(self.ctx, &mut seen).into_iter().map(|u| (i, u)));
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
                    jobs.extend(s.archive(&root, files, self.ctx, &mut seen).into_iter().map(|u| (i, u)));
                }
            }
        }
        jobs.sort_by_key(|(_, u)| std::cmp::Reverse(u.size));
        jobs
    }

    /// Links are read even when the search leaves their source out, so that a
    /// subagent of one tool is known as such in the files of the other.
    fn links(&self, all: &[Configured]) -> HashMap<String, Link> {
        let quiet = Ctx::new(self.ctx.env.clone(), self.ctx.deadline);
        let mut out = HashMap::new();
        // Only tools with a database of their own drive other tools.
        for s in all.iter().filter(|s| s.adapter.archive_files().is_none()) {
            for unit in s.units(&quiet, &mut HashSet::new()) {
                for link in s.adapter.links(&unit, self.ctx) {
                    out.insert(link.inner.clone(), link);
                }
            }
        }
        out
    }

    /// Applies the exclusion list to everything that is stored here, whatever
    /// the request asks for. A rule can match only one record of a conversation,
    /// such as the title in one tool, and must hide the other records too.
    fn gate(&self, list: &Exclusions, hidden: bool) -> Result<Gate, Failure> {
        let all: Vec<Configured> =
            sources::configured(self.settings, &self.ctx.env).into_iter().filter(|s| s.enabled).collect();
        // Also from tools that the policy leaves out: their titles count here.
        let links = self.links(&all);
        let mut quiet = Ctx::new(self.ctx.env.clone(), self.ctx.deadline);
        quiet.max_line = self.ctx.max_line;
        let jobs = self.all_jobs(&all, &quiet);
        let ask = Ask { hidden: hidden || list.needs_hidden_text(), subagents: true, since: None, id: None };
        let next = AtomicUsize::new(0);
        let judged = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..self.threads().min(jobs.len()).max(1) {
                scope.spawn(|| {
                    while let Some((source, unit)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if quiet.expired() {
                            break;
                        }
                        all[*source].adapter.read(unit, &ask, &quiet, &mut |mut c| {
                            c.archived |= unit.place == Place::Archive;
                            let link = links.get(&c.key());
                            let mut names = vec![c.key()];
                            names.extend(c.aliases.iter().chain(&c.parent).cloned());
                            names.extend(link.map(|l| l.outer.clone()));
                            let refused = self.policy.check(&c).is_err();
                            let left = list.apply(&mut c, link.and_then(|l| l.title.as_deref()), &unit.path);
                            judged.lock().unwrap_or_else(|e| e.into_inner()).push((names, left, refused));
                        });
                    }
                });
            }
        });
        // Half a check would let through what the other half hides.
        if quiet.expired() {
            return Err(Failure::new(
                Code::Broken,
                "the time limit passed before the exclusion list was checked, so nothing was searched",
            ));
        }
        let lost = |w: &str| w.starts_with("the database ") || w.starts_with("a root cannot be read");
        if quiet.report.take().iter().any(|w| lost(&w.message)) {
            return Err(Failure::new(
                Code::Broken,
                "a conversation store could not be read to check the exclusion list, so nothing was searched",
            ));
        }
        Ok(Gate::new(judged.into_inner().unwrap_or_else(|e| e.into_inner())))
    }

    /// Every file and database here, archives included, whatever the policy.
    fn all_jobs(&self, all: &[Configured], ctx: &Ctx) -> Vec<Job> {
        let mut seen = HashSet::new();
        let mut jobs: Vec<Job> = Vec::new();
        for (i, s) in all.iter().enumerate() {
            jobs.extend(s.units(ctx, &mut seen).into_iter().map(|u| (i, u)));
            for a in self.settings.archives.iter().filter(|a| a.host.is_none() && a.source == s.adapter.id()) {
                let root = ctx.env.expand(&a.path);
                jobs.extend(s.archive(&root, &a.files, ctx, &mut seen).into_iter().map(|u| (i, u)));
            }
        }
        jobs.sort_by_key(|(_, u)| std::cmp::Reverse(u.size));
        jobs
    }

    fn threads(&self) -> usize {
        match self.settings.search.threads {
            // Half of the processors, so that the computer stays usable.
            0 => std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2)).min(16),
            n => n,
        }
    }

    pub fn search(&self, request: &SearchRequest) -> Result<SearchAnswer, Failure> {
        let bad = |why: String| Failure::new(Code::BadRequest, why);
        let matcher = Matcher::new(request).map_err(bad)?;
        let all = self.sources();
        for id in &request.sources {
            if !all.iter().any(|s| s.adapter.id() == id) {
                let why = if !self.policy.source(id) {
                    "is not allowed here"
                } else if sources::ids().contains(&id.as_str()) || self.settings.custom.contains_key(id) {
                    "is switched off in the config here"
                } else {
                    "is not known here"
                };
                return Err(Failure::new(Code::Refused, format!("source \"{id}\" {why}")));
            }
        }
        let archived = request.archived;
        let mut jobs = self.jobs(&all, &request.sources, archived, &request.archives);
        if jobs.is_empty() {
            return Err(Failure::new(Code::NothingToSearch, "no conversation store found"));
        }
        let read: BTreeMap<usize, (u64, u64)> = jobs.iter().map(|(i, _)| (*i, (0, 0))).collect();
        if let Some(since) = request.since {
            // A text file is not older than the last message in it. A database
            // can have newer rows in its log, so it is always read. A date in the
            // future says nothing about files.
            let past = since < time::now();
            jobs.retain(|(i, u)| !past || all[*i].adapter.archive_files().is_none() || u.modified >= since);
        }
        let links = self.links(&all);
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
        let gate = self.policy.exclusions().map(|l| self.gate(l, hidden).map(|g| (l, g))).transpose()?;
        if let Some((_, gate)) = &gate {
            jobs.retain(|(i, u)| {
                let s = &all[*i].adapter;
                s.id_in_name(u).is_none_or(|id| gate.open(&format!("{}:{id}", s.id())))
            });
        }
        let filter = Filter {
            request,
            gate: gate.as_ref(),
            policy: self.policy,
            archived,
            hidden,
            links: &links,
            sources: &all,
            exclude: self
                .settings
                .search
                .exclude_folders
                .iter()
                .chain(&request.exclude_folders)
                .map(String::as_str)
                .collect(),
            skip: self
                .settings
                .search
                .exclude_conversations
                .iter()
                .chain(&request.exclude_conversations)
                .map(String::as_str)
                .collect(),
            ctx: self.ctx,
        };
        let deep = hidden || self.policy.exclusions().is_some_and(Exclusions::needs_hidden_text);
        let ask = Ask { hidden: deep, subagents: request.subagents, since: request.since, id: None };

        let next = AtomicUsize::new(0);
        let parts = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..self.threads().min(jobs.len()).max(1) {
                scope.spawn(|| {
                    let mut part = Part {
                        counts: BTreeMap::new(),
                        exact: vec![0; matcher.finders.len()],
                        near: vec![0; matcher.finders.len()],
                        ..Part::default()
                    };
                    while let Some((source, unit)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if self.ctx.expired() {
                            break;
                        }
                        let adapter = &all[*source].adapter;
                        adapter.read(unit, &ask, self.ctx, &mut |c| {
                            filter.take(*source, unit, c, &matcher, &mut part);
                        });
                    }
                    parts.lock().unwrap_or_else(|e| e.into_inner()).push(part);
                });
            }
        });
        let mut whole = Part {
            counts: read,
            exact: vec![0; matcher.finders.len()],
            near: vec![0; matcher.finders.len()],
            ..Part::default()
        };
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
        }
        self.ctx.report.warn_many(
            "search",
            "messages have no date, so the date filter left them out",
            None,
            whole.undated,
        );
        let messages: u64 = whole.counts.values().map(|c| c.1).sum();
        let found = score(whole.talks, &matcher, request, messages, &whole.exact, &whole.near);
        let mut warnings = self.ctx.report.take();
        if self.policy.is_restricted() {
            // A path can name something that the caller may not know about.
            warnings.iter_mut().for_each(|w| w.example = None);
        }
        Ok(SearchAnswer {
            conversations: found,
            searched: Coverage {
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
                outside_folder: if gate.is_some() { 0 } else { whole.outside },
                unknown_folder: if gate.is_some() { 0 } else { whole.unknown },
                excluded: gate.as_ref().map_or(0, |(_, g)| g.count),
                warnings,
            },
        })
    }

    pub fn show(&self, request: &ShowRequest) -> Result<ShowAnswer, Failure> {
        // The same words for "does not exist" and "not for you".
        let missing = || Failure::new(Code::NotFound, "no such conversation here");
        let (name, message) = match request.reference.split_once('@') {
            Some((name, message)) => (name, Some(message)),
            None => (request.reference.as_str(), None),
        };
        let (source, id) = name.split_once(':').filter(|(s, i)| !s.is_empty() && !i.is_empty()).ok_or_else(|| {
            Failure::new(Code::BadRequest, "write the conversation as source:id or source:id@message")
        })?;
        let all = self.sources();
        let hidden = self.policy.hidden(request.hidden);
        let list = self.policy.exclusions();
        let links = if list.is_some() { self.links(&all) } else { HashMap::new() };
        if let Some(list) = list
            && !self.gate(list, hidden)?.open(name)
        {
            return Err(missing());
        }
        // The rules can need text that the caller does not get.
        let deep = hidden || list.is_some_and(Exclusions::needs_hidden_text);
        let ask = Ask { hidden: deep, subagents: true, since: None, id: Some(id.to_owned()) };
        let jobs = self.jobs(&all, &[source.to_owned()], Archived::Include, &request.archives);
        let mut best: Option<(Conversation, &Job, Left)> = None;
        for job in jobs.iter().filter(|(i, u)| all[*i].adapter.may_hold(u, id)) {
            all[job.0].adapter.read(&job.1, &ask, self.ctx, &mut |mut c| {
                c.archived |= job.1.place == Place::Archive;
                if c.id == id && self.policy.check(&c).is_ok() {
                    let title = links.get(&c.key()).and_then(|l| l.title.as_deref());
                    let left = list.map_or(Left::All, |l| l.apply(&mut c, title, &job.1.path));
                    if left == Left::Nothing {
                        return;
                    }
                    // A live file and its archived copy: take the longer one.
                    if best.as_ref().is_none_or(|(b, ..)| b.messages.len() < c.messages.len()) {
                        best = Some((c, job, left));
                    }
                }
            });
            if self.ctx.expired() {
                break;
            }
        }
        let Some((mut c, (i, unit), left)) = best else {
            return Err(if self.ctx.was_stopped() {
                Failure::new(Code::Broken, "the time limit passed before the conversation was found")
            } else {
                missing()
            });
        };
        c.messages.retain(|m| hidden || !m.hidden);
        let head = head(*i, &all[*i], unit, &c, None, 200, left);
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
        let mut warnings = self.ctx.report.take();
        if self.policy.is_restricted() {
            warnings.iter_mut().for_each(|w| w.example = None);
        }
        Ok(ShowAnswer {
            reference: c.key(),
            source: c.source.clone(),
            title: head.title,
            folder: head.folder,
            archived: c.archived,
            subagent: c.subagent,
            link: head.link,
            resume: head.resume,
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
    /// Reads everything once and counts it.
    pub fn inventory(&self) -> Vec<Inventory> {
        let all = sources::configured(self.settings, &self.ctx.env);
        let mut jobs = self.jobs(&all, &[], Archived::Include, &[]);
        jobs.retain(|(i, _)| all[*i].enabled);
        let counts: Vec<[AtomicUsize; 2]> = all.iter().map(|_| Default::default()).collect();
        let next = AtomicUsize::new(0);
        let ask = Ask { subagents: true, ..Ask::default() };
        std::thread::scope(|scope| {
            for _ in 0..self.threads() {
                scope.spawn(|| {
                    while let Some((i, unit)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        all[*i].adapter.read(unit, &ask, self.ctx, &mut |c| {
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
                    roots: s.roots().filter(|(r, _)| r.exists()).map(|(r, _)| r.display().to_string()).collect(),
                    files: own().count() as u64,
                    bytes: own().map(|u| u.size).sum(),
                    conversations: counts[i][0].load(Ordering::Relaxed) as u64,
                    messages: counts[i][1].load(Ordering::Relaxed) as u64,
                }
            })
            .collect()
    }
}

/// The names of the conversations that the exclusion list lets through.
struct Gate {
    open: HashSet<String>,
    /// Conversations left out by any rule, wholly or in part.
    count: u64,
}

impl Gate {
    /// Records with a common name belong together: copies of a conversation in
    /// several tools, and its subagents. One hidden record hides them all.
    fn new(judged: Vec<(Vec<String>, Left, bool)>) -> Self {
        fn find(up: &mut [usize], mut i: usize) -> usize {
            while up[i] != i {
                up[i] = up[up[i]];
                i = up[i];
            }
            i
        }
        let mut number: HashMap<&str, usize> = HashMap::new();
        let mut up: Vec<usize> = Vec::new();
        for (names, ..) in &judged {
            let mut first = None;
            for name in names {
                let i = *number.entry(name).or_insert_with(|| {
                    up.push(up.len());
                    up.len() - 1
                });
                let (a, b) = (find(&mut up, i), find(&mut up, *first.get_or_insert(i)));
                up[a] = b;
            }
        }
        let mut closed = HashSet::new();
        for (names, left, _) in &judged {
            if *left == Left::Nothing {
                closed.insert(find(&mut up, number[names[0].as_str()]));
            }
        }
        let (mut open, mut out) = (HashSet::new(), HashSet::new());
        for (names, left, refused) in &judged {
            let hidden = closed.contains(&find(&mut up, number[names[0].as_str()]));
            if hidden || *refused || *left != Left::All {
                out.insert(names[0].as_str());
            }
            if !hidden {
                open.insert(names[0].clone());
            }
        }
        // An archived copy that is refused does not close the live record.
        Self { count: out.len() as u64, open }
    }

    /// False as well for a conversation that appeared after the check.
    fn open(&self, key: &str) -> bool {
        self.open.contains(key)
    }
}

struct Filter<'a> {
    request: &'a SearchRequest,
    gate: Option<&'a (&'a Exclusions, Gate)>,
    policy: &'a Policy,
    archived: Archived,
    hidden: bool,
    links: &'a HashMap<String, Link>,
    sources: &'a [Configured],
    exclude: Vec<&'a str>,
    skip: Vec<&'a str>,
    ctx: &'a Ctx,
}

impl Filter<'_> {
    /// Checks one conversation, then counts and matches its messages. What the
    /// policy refuses is dropped before anything about it is counted, because
    /// the counts influence the scores.
    fn take(&self, source: usize, unit: &Unit, mut c: Conversation, matcher: &Matcher, part: &mut Part) {
        c.archived |= unit.place == Place::Archive;
        match self.policy.check(&c) {
            Ok(()) => {}
            Err(Refusal::Archived) => return,
            Err(Refusal::Outside) => return part.outside += 1,
            Err(Refusal::UnknownFolder) => return part.unknown += 1,
        }
        let link = self.links.get(&c.key());
        let mut left = Left::All;
        if let Some((list, gate)) = self.gate {
            // The rules again: the conversation can have grown since the check.
            left = list.apply(&mut c, link.and_then(|l| l.title.as_deref()), &unit.path);
            if left == Left::Nothing || !gate.open(&c.key()) {
                return;
            }
        }
        let subagent = c.subagent || link.is_some_and(|l| l.subagent);
        let names: Vec<&str> = c
            .aliases
            .iter()
            .map(String::as_str)
            .chain(c.parent.as_deref())
            .chain(link.map(|l| l.outer.as_str()))
            .collect();
        let skipped = |name: &str| self.skip.contains(&name);
        if (subagent && !self.request.subagents)
            || self.archived == (if c.archived { Archived::Exclude } else { Archived::Only })
            || skipped(&c.key())
            || skipped(&c.id)
            || names.iter().any(|n| skipped(n))
            || !self.folder(&c)
        {
            return;
        }
        if let Some(link) = link.filter(|l| !l.not_typed.is_empty()) {
            for m in c.messages.iter_mut().filter(|m| m.role == Role::User) {
                if link.not_typed.contains(&sources::mark(&m.text)) {
                    m.role = Role::System;
                    m.hidden = true;
                }
            }
        }
        let dated = self.request.since.is_some() || self.request.until.is_some();
        let mut undated = 0;
        let said = |m: &Message| {
            (self.hidden || !m.hidden)
                && (self.request.subagents || !m.sidechain)
                && self.request.role.admits(m.role)
                && !m.text.trim().is_empty()
        };
        let title = c.title.as_deref().map(|t| text::normalize(t, matcher.fold)).filter(|t| !t.is_empty());
        let mut matches = Vec::new();
        let (mut count, mut latest) = (0, i64::MIN);
        for m in c.messages.iter().filter(|m| said(m)) {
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
            let mut low = title.clone().unwrap_or_default();
            low.push('\n');
            low.push_str(&text::normalize(&m.text, matcher.fold));
            let (exact, near, phrases) = matcher.look(&low);
            for i in 0..matcher.finders.len() {
                part.exact[i] += u64::from(has(&exact, i));
                part.near[i] += u64::from(has(&exact, i) || has(&near, i));
            }
            if exact == Mask::default() && near == Mask::default() {
                continue;
            }
            let snippets = matcher
                .wordings
                .iter()
                .enumerate()
                .filter(|(_, w)| w.terms.iter().any(|t| has(&exact, *t) || has(&near, *t)))
                .map(|(i, w)| {
                    let finders: Vec<&Finder> = w.terms.iter().map(|t| &matcher.finders[*t]).collect();
                    (
                        i as u8,
                        text::snippet(&m.text, &finders, Some(&matcher.slips), matcher.fold, matcher.snippet_chars),
                    )
                })
                .collect();
            matches.push(Match {
                key: m.key.clone(),
                time: m.time,
                role: m.role,
                chars: low.chars().count(),
                exact,
                near,
                phrases,
                snippets,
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
            head.subagent = subagent;
            part.talks.push(Talk { head, matches });
        }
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

fn head(
    index: usize,
    s: &Configured,
    unit: &Unit,
    c: &Conversation,
    link: Option<&Link>,
    title_chars: usize,
    left: Left,
) -> Head {
    let (may_title, may_folder) = match left {
        Left::Some { title, folder } => (title, folder),
        _ => (true, true),
    };
    let given = c
        .title
        .clone()
        .or_else(|| link.and_then(|l| l.title.clone()))
        .filter(|_| may_title)
        .filter(|t| !t.trim().is_empty());
    let first = || {
        let typed = |m: &&Message| !m.hidden && m.role == Role::User;
        c.messages.iter().find(typed).or_else(|| c.messages.iter().find(|m| !m.hidden)).map(|m| m.text.clone())
    };
    let title = given.or_else(first).map_or_else(|| "(no title)".into(), |t| text::shorten(&t, title_chars));
    let folder = c.folders.first().map(|f| text::clean_line(f));
    let mut vars: BTreeMap<&str, String> = c.vars.iter().map(|(k, v)| (*k, v.clone())).collect();
    vars.insert("id", c.id.clone());
    vars.insert("source", c.source.clone());
    vars.insert("title", title.clone());
    vars.insert("root", unit.root.display().to_string());
    if let Some(f) = c.folders.first() {
        vars.insert("folder", f.clone());
    }
    // An archived file is not where its tool looks for it.
    // A command with a folder in it can tell what the folder rule hides.
    let live = unit.place != Place::Archive && may_folder;
    let mut resume = s.resume.as_ref().filter(|_| live).and_then(|t| sources::template::resume(t, &vars));
    if let (Some(r), Some(name), Place::Extra) = (&mut resume, s.adapter.root_variable(), unit.place) {
        r.env.entry(name.to_owned()).or_insert_with(|| unit.root.display().to_string());
    }
    let mut keys = vec![c.key()];
    keys.extend(c.aliases.iter().cloned());
    keys.extend(link.map(|l| l.outer.clone()));
    Head {
        source: index,
        source_id: c.source.clone(),
        id: c.id.clone(),
        title,
        folder,
        archived: c.archived,
        subagent: c.subagent,
        link: s.link.as_ref().filter(|_| live).and_then(|t| sources::template::link(t, &vars)),
        resume,
        keys,
        latest: i64::MIN,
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
    let mut hits = Vec::new();
    for (at, m) in talk.matches.iter().enumerate() {
        let mut best: Option<(f64, u8)> = None;
        for (i, w) in matcher.wordings.iter().enumerate() {
            let (mut sum, mut total) = (0.0, 0.0);
            for t in &w.terms {
                let (full, slip) = weights[*t];
                total += full;
                if has(&m.exact, *t) {
                    sum += full;
                } else if has(&m.near, *t) {
                    sum += slip;
                }
            }
            let share = if total > 0.0 { sum / total } else { 0.0 };
            if share <= 0.0 || share < s.min_share {
                continue;
            }
            let mut score = share;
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
    hits.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    Some(Scored { score: hits.first()?.0, hits })
}

fn score(
    talks: Vec<Talk>,
    matcher: &Matcher,
    request: &SearchRequest,
    messages: u64,
    exact: &[u64],
    near: &[u64],
) -> Vec<Found> {
    let s = &request.scoring;
    let weigh = |n: u64| (1.0 + messages as f64 / (1.0 + n as f64)).ln();
    // A near match counts only for a term that nobody wrote that way.
    let weights: Vec<(f64, f64)> = exact
        .iter()
        .zip(near)
        .map(|(&e, &n)| if e == 0 && n > 0 { (weigh(n), weigh(n) * s.typo_weight) } else { (weigh(e), 0.0) })
        .collect();
    let mut scored: Vec<(Talk, Scored)> =
        talks.into_iter().filter_map(|t| score_talk(&t, matcher, &weights, s).map(|x| (t, x))).collect();
    scored.sort_by(|(a, x), (b, y)| {
        y.score
            .total_cmp(&x.score)
            .then(b.head.latest.cmp(&a.head.latest))
            .then(a.head.source.cmp(&b.head.source))
            .then_with(|| a.head.id.cmp(&b.head.id))
    });
    let found = scored.into_iter().map(|(talk, scored)| {
        let Talk { head, mut matches } = talk;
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
            reference,
            source: head.source_id,
            title: head.title,
            folder: head.folder,
            archived: head.archived,
            subagent: head.subagent,
            score: scored.score,
            link: head.link,
            resume: head.resume,
            more: (scored.hits.len() - hits.len()) as u64,
            hits,
        }
    });
    let mut out = join(found);
    out.truncate(request.limit);
    out
}

/// Joins the records of one conversation. The list is sorted, so the best
/// record comes first and keeps its hits. The others add a link, a command and
/// their names.
pub fn join(sorted: impl IntoIterator<Item = Found>) -> Vec<Found> {
    let mut out: Vec<Option<Found>> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for found in sorted {
        let names: Vec<String> = std::iter::once(&found.reference).chain(&found.also).cloned().collect();
        let mut places: Vec<usize> = names.iter().filter_map(|n| by_name.get(n).copied()).collect();
        places.sort_unstable();
        places.dedup();
        let Some((&first, rest)) = places.split_first() else {
            names.into_iter().for_each(|n| {
                by_name.insert(n, out.len());
            });
            out.push(Some(found));
            continue;
        };
        // This record can connect records that looked separate until now.
        let more: Vec<Found> = rest.iter().filter_map(|p| out[*p].take()).chain([found]).collect();
        let Some(keep) = out[first].as_mut() else { continue };
        for other in more {
            keep.link = keep.link.take().or(other.link);
            keep.resume = keep.resume.take().or(other.resume);
            keep.folder = keep.folder.take().or(other.folder);
            for name in std::iter::once(other.reference).chain(other.also) {
                by_name.insert(name.clone(), first);
                if name != keep.reference && !keep.also.contains(&name) {
                    keep.also.push(name);
                }
            }
        }
    }
    out.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(reference: &str, also: &[&str], score: f64) -> Found {
        Found {
            reference: reference.into(),
            also: also.iter().map(|s| s.to_string()).collect(),
            score,
            ..Found::default()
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
}
