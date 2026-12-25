//! Searches this computer: reads the units in parallel, scores every message,
//! and joins the records that belong to one conversation.

use crate::config::{Archived, Scoring, Settings};
use crate::context::{Ctx, Lost, Warning};
use crate::exclude::{Exclusions, Left};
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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Texts of matches that are kept until the scores are known.
const MAX_KEPT: usize = 256 << 20;

/// Does not say how many or which: that can come from what the caller may not see.
const UNCHECKED: &str = "some data could not be read to check the exclusion list, so every conversation that it can \
                         belong to was left out. `threadgrep sources` on that computer names it";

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
    mark: String,
    latest: i64,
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
        jobs.sort_by_key(|(_, u)| std::cmp::Reverse(u.size));
        jobs
    }

    /// Links are read even when the search or the policy leaves their source
    /// out, so that a subagent or an archived thread of one tool is known as such
    /// in the files of the other. What the policy hides has no name here.
    fn links(&self) -> HashMap<String, Link> {
        let mut links = self.all_links();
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

    fn all_links(&self) -> HashMap<String, Link> {
        let all = sources::configured(self.settings, &self.ctx.env);
        let quiet = self.ctx.quiet(None);
        let mut out = HashMap::new();
        for s in all.iter().filter(|s| s.enabled && s.adapter.drives_others()) {
            for unit in s.units(&quiet, &mut HashSet::new()) {
                let links = s.adapter.links(&unit, self.ctx).into_iter().filter(|l| !l.deleted);
                out.extend(links.map(|l| (l.inner.clone(), l)));
            }
        }
        out
    }

    /// Finds out which conversations a restricted caller may see, whatever the
    /// request asks for, so that the answer and the time say nothing about the
    /// others.
    ///
    /// With an exclusion list, everything that is stored here is read. A rule can
    /// match only one record of a conversation, such as the title in one tool,
    /// and must hide the other records too. What cannot be read hides every
    /// conversation that it can belong to. Without a list, only the folders
    /// count, and `only` names the source to read.
    fn gate(&self, list: Option<&Arc<Exclusions>>, only: Option<&str>, hidden: bool) -> Result<Gate, Failure> {
        let unknown = || {
            Failure::new(
                Code::Broken,
                "a conversation store could not be read to check the exclusion list, so nothing was searched",
            )
        };
        let mut all = sources::configured(self.settings, &self.ctx.env);
        // With a list, also what the policy leaves out: its titles count here.
        all.retain(|s| {
            let id = s.adapter.id();
            s.enabled && (list.is_some() || self.policy.source(id) && only.is_none_or(|o| o == id))
        });
        let deep = list.filter(|l| l.needs_hidden_text());
        let mut quiet = self.ctx.quiet(deep.cloned());
        quiet.threads = self.threads();
        let mut lost = Lost::default();
        let mut holes = false;
        let mut links: HashMap<String, Vec<Link>> = HashMap::new();
        let mut jobs: Vec<Job> = Vec::new();
        // For each source, where links lead to, with the places of these links.
        let mut aliases: Vec<HashMap<PathBuf, Vec<PathBuf>>> = Vec::new();
        for (i, s) in all.iter().enumerate() {
            let ctx = quiet.one();
            let mut seen = HashSet::new();
            let mut units = s.units(&ctx, &mut seen);
            if self.policy.archive() || list.is_some() {
                for a in self.settings.archives.iter().filter(|a| a.host.is_none() && a.source == s.adapter.id()) {
                    units.extend(s.archive(&ctx.env.expand(&a.path), &a.files, &ctx, &mut seen));
                }
            }
            if s.adapter.drives_others() {
                for link in units.iter().flat_map(|u| s.adapter.links(u, &ctx)) {
                    links.entry(link.inner.clone()).or_default().push(link);
                }
            }
            let missed = ctx.lost();
            if missed.unit {
                holes = true;
                if s.adapter.drives_others() && list.is_some() {
                    return Err(unknown());
                }
                lost.sources.insert(s.adapter.id().to_owned());
            }
            lost.add(missed);
            let mut led: HashMap<_, Vec<_>> = HashMap::new();
            for (from, to) in ctx.followed() {
                led.entry(to).or_default().push(from);
            }
            aliases.push(led);
            jobs.extend(units.into_iter().map(|u| (i, u)));
        }
        jobs.sort_by_key(|(_, u)| std::cmp::Reverse(u.size));

        let ask = Ask {
            hidden: hidden || deep.is_some(),
            subagents: true,
            old_titles: list.is_some_and(|l| l.needs_old_titles()),
            every: list.is_some(),
            ..Ask::default()
        };
        let next = AtomicUsize::new(0);
        let results = Mutex::new((Vec::new(), lost, holes));
        std::thread::scope(|scope| {
            for _ in 0..self.threads().min(jobs.len()).max(1) {
                scope.spawn(|| {
                    while let Some((source, unit)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if quiet.expired() {
                            break;
                        }
                        let ctx = quiet.one();
                        let adapter = &all[*source].adapter;
                        let files = ways_to(&unit.path, &aliases[*source]);
                        let mut judged = Vec::new();
                        adapter.read(unit, &ask, &ctx, &mut |mut c| {
                            let known = links.get(&c.key()).map_or(&[][..], Vec::as_slice);
                            c.archived |=
                                unit.place == Place::Archive || known.iter().any(|l| l.archived && !l.deleted);
                            let mut names = vec![c.key()];
                            names.extend(c.aliases.iter().chain(&c.parent).chain(&c.family).cloned());
                            let refused = self.policy.check(&c).is_err();
                            let titles: Vec<&str> = known.iter().filter_map(|l| l.title.as_deref()).collect();
                            let (id, folders, gone) = (c.id.clone(), c.folders.clone(), c.gone);
                            let left = list.map_or(Left::All, |l| l.apply(&mut c, &titles, &files));
                            judged.push((Judged { names, left, refused, gone }, id, folders));
                        });
                        // Only now everything in the file is known.
                        let mut missed = ctx.lost();
                        if missed.unit {
                            match adapter.owners(unit) {
                                Some(names) => missed.names.extend(names),
                                // A file of one conversation has just told its names.
                                None if !judged.is_empty() && adapter.archive_files().is_some() => {}
                                None => ctx.lose_source(adapter.id()),
                            }
                            missed.sources = ctx.lost().sources;
                        }
                        for (j, id, folders) in &mut judged {
                            if missed.unit || list.is_some_and(|l| l.hides(folders, &ctx.heard(id))) {
                                j.left = Left::Nothing;
                            }
                        }
                        // The adapter can know nothing of a conversation that the
                        // tool still has something about. Its folder is not known.
                        let mut closed = ctx.heard_ids();
                        let known: HashSet<&str> = judged.iter().map(|(_, id, _)| id.as_str()).collect();
                        closed.retain(|heard| {
                            !known.contains(heard.as_str()) && list.is_some_and(|l| l.hides(&[], &ctx.heard(heard)))
                        });
                        let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
                        results.0.extend(judged.into_iter().map(|(j, ..)| j));
                        results.2 |= missed != Lost::default();
                        if missed.unit && adapter.drives_others() {
                            results.1.unit = true;
                        }
                        results.1.add(missed);
                        results.1.names.extend(closed.iter().map(|id| format!("{}:{id}", adapter.id())));
                    }
                });
            }
        });
        // Half a check would let through what the other half hides.
        if quiet.expired() {
            return Err(Failure::new(
                Code::Broken,
                "the time limit passed before it was checked what may be shown, so nothing was searched",
            ));
        }
        let (judged, lost, holes) = results.into_inner().unwrap_or_else(|e| e.into_inner());
        if list.is_none() {
            // Folders are recorded in the conversation, so nothing else counts.
            let judged = judged.into_iter().map(|j| Judged { left: Left::All, ..j }).collect();
            return Ok(Gate::new(judged, &[], &Lost::default()));
        }
        if lost.unit {
            return Err(unknown());
        }
        if holes {
            self.ctx.note("search", UNCHECKED, None, 1);
        }
        let pairs: Vec<_> = links.into_values().flatten().map(|l| [l.inner, l.outer]).collect();
        Ok(Gate::new(judged, &pairs, &lost))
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
        if let Some(since) = request.since.filter(|_| !self.policy.is_restricted()) {
            // A date in the future says nothing about files.
            if since < time::now() {
                jobs.retain(|(i, u)| may_be_since(&*all[*i].adapter, u, since));
            }
        }
        let links = self.links();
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
        let gate = self.policy.exclusions().map(|l| self.gate(Some(l), None, hidden).map(|g| (&**l, g))).transpose()?;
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
        let deep = hidden || self.policy.exclusions().is_some_and(|l| l.needs_hidden_text());
        let ask = Ask { hidden: deep, subagents: request.subagents, since: request.since, ..Ask::default() };

        let kept = std::sync::Arc::new(AtomicUsize::new(0));
        let next = AtomicUsize::new(0);
        let parts = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..self.threads().min(jobs.len()).max(1) {
                scope.spawn(|| {
                    let mut part = Part {
                        kept: kept.clone(),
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
            kept: kept.clone(),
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
            for (name, marks) in part.marks {
                whole.marks.entry(name).or_default().extend(marks);
            }
        }
        self.ctx.note("search", "messages have no date, so the date filter left them out", None, whole.undated);
        let messages: u64 = whole.counts.values().map(|c| c.1).sum();
        let mut found = score(whole.talks, &matcher, request, messages, &whole.exact, &whole.near);
        for f in &mut found {
            if whole.marks.get(&f.reference).is_some_and(|marks| marks.len() > 1) {
                let own = marked(&f.reference, u64::from_str_radix(&f.mark, 16).unwrap_or_default());
                for hit in &mut f.hits {
                    hit.reference.replace_range(..f.reference.len(), &own);
                }
                f.reference = own;
            }
        }
        if whole.kept.load(Ordering::Relaxed) > MAX_KEPT {
            return Err(bad("too many messages match. Use rarer words, fewer wordings or a date".into()));
        }
        let mut warnings = self.warnings();
        warnings.extend(absent);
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

    /// A restricted caller learns only that something could not be read: a path,
    /// a number or an error text can come from what it may not see.
    fn warnings(&self) -> Vec<Warning> {
        let all = self.ctx.warnings();
        if !self.policy.is_restricted() {
            return all;
        }
        const SKIPPED: &str = "some data was skipped. `threadgrep sources` on that computer names it";
        let known = |w: Warning| (w.source, if w.message == UNCHECKED { UNCHECKED } else { SKIPPED });
        let kinds: std::collections::BTreeSet<_> = all.into_iter().map(known).collect();
        let warning =
            |(source, message): (_, &str)| Warning { source, message: message.into(), count: 1, example: None };
        kinds.into_iter().map(warning).collect()
    }

    pub fn show(&self, request: &ShowRequest) -> Result<ShowAnswer, Failure> {
        // An id can contain an @ or end like a mark, so each reading is tried.
        let whole = request.reference.as_str();
        let split = whole.rsplit_once('@').map(|(name, message)| (name, Some(message)));
        let source = whole.split_once(':').filter(|(s, i)| !s.is_empty() && !i.is_empty()).map(|(s, _)| s);
        // Decided before the conversation is looked for. A hidden one then costs
        // the same time as one that does not exist.
        let gate = source
            .filter(|_| self.policy.is_restricted())
            .map(|s| self.gate(self.policy.exclusions(), Some(s), self.policy.hidden(request.hidden)))
            .transpose()?;
        let mut first = None;
        for (name, message) in split.into_iter().chain([(whole, None)]) {
            let read = unmarked(name).map(|(name, mark)| (name, Some(mark))).into_iter().chain([(name, None)]);
            for (name, mark) in read {
                match self.show_message(request, gate.as_ref(), name, mark, message) {
                    Err(e) if e.code == Code::NotFound => first = first.or(Some(e)),
                    other => return other,
                }
            }
        }
        Err(first.unwrap_or_else(|| Failure::new(Code::NotFound, "no such conversation here")))
    }

    fn show_message(
        &self,
        request: &ShowRequest,
        gate: Option<&Gate>,
        name: &str,
        mark: Option<&str>,
        message: Option<&str>,
    ) -> Result<ShowAnswer, Failure> {
        let restricted = self.policy.is_restricted();
        // The same words for "does not exist", "not for you" and "no time left".
        let missing = || {
            let why = if restricted {
                "no such conversation here, or it may not be shown, or the time was too short"
            } else {
                "no such conversation here"
            };
            Failure::new(Code::NotFound, why)
        };
        let (source, id) = name.split_once(':').filter(|(s, i)| !s.is_empty() && !i.is_empty()).ok_or_else(|| {
            Failure::new(Code::BadRequest, "write the conversation as source:id or source:id@message")
        })?;
        if gate.is_some_and(|g| !g.open(name)) {
            return Err(missing());
        }
        let all = self.sources();
        let hidden = self.policy.hidden(request.hidden);
        let list = self.policy.exclusions();
        let links = self.links();
        // The rules can need text that the caller does not get.
        let deep = hidden || list.is_some_and(|l| l.needs_hidden_text());
        let ask = Ask { hidden: deep, subagents: true, id: Some(id.to_owned()), ..Ask::default() };
        let jobs = self.jobs(&all, &[source.to_owned()], Archived::Include, &request.archives);
        // More than one when several conversations have this id.
        let mut found: Vec<(Conversation, &Job, Left, u64)> = Vec::new();
        for job in jobs.iter().filter(|(i, u)| all[*i].adapter.may_hold(u, id)) {
            all[job.0].adapter.read(&job.1, &ask, self.ctx, &mut |mut c| {
                // Half a conversation does not name all of its folders.
                if restricted && self.ctx.expired() {
                    return;
                }
                c.archived |= job.1.place == Place::Archive || links.get(&c.key()).is_some_and(|l| l.archived);
                if c.id == id && self.policy.check(&c).is_ok() {
                    let title = links.get(&c.key()).and_then(|l| l.title.as_deref());
                    let left = list
                        .map_or(Left::All, |l| l.apply(&mut c, title.as_slice(), std::slice::from_ref(&job.1.path)));
                    if left == Left::Nothing {
                        return;
                    }
                    let own = mark_of(&c);
                    if mark.is_some_and(|m| !marked("", own).ends_with(m)) {
                        return;
                    }
                    match found.iter_mut().find(|f| f.3 == own || is_unique(name)) {
                        // A live file and its archived copy: take the longer one.
                        Some(same) if same.0.messages.len() < c.messages.len() => *same = (c, job, left, own),
                        Some(_) => {}
                        None => found.push((c, job, left, own)),
                    }
                }
            });
            if self.ctx.expired() {
                break;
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
        c.messages.retain(|m| hidden || !m.hidden);
        let head = head(*i, &all[*i], unit, &c, links.get(&c.key()), 200, left);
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
        let quiet = self.ctx.quiet(None);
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

/// Every path that leads to a file, with the links on the way.
fn ways_to(file: &Path, led: &HashMap<PathBuf, Vec<PathBuf>>) -> Vec<PathBuf> {
    let mut out = vec![file.to_owned()];
    let mut at = 0;
    // A loop of links ends, because each path is taken once. The limit is for
    // links that contain each other.
    while at < out.len() && out.len() < 1000 {
        let path = out[at].clone();
        for to in path.ancestors() {
            for from in led.get(to).into_iter().flatten() {
                let way = path.strip_prefix(to).ok().filter(|r| !r.as_os_str().is_empty());
                let way = way.map_or_else(|| from.clone(), |rest| from.join(rest));
                if !out.contains(&way) {
                    out.push(way);
                }
            }
        }
        at += 1;
    }
    out
}

/// What the rules say about one record of a conversation.
struct Judged {
    /// Its own name first.
    names: Vec<String>,
    left: Left,
    /// Outside the allowed folders, or archived.
    refused: bool,
    /// Never shown, so it does not count as left out.
    gone: bool,
}

/// The names of the conversations that a restricted caller may see.
struct Gate {
    open: HashSet<String>,
    /// Conversations left out by any rule, wholly or in part.
    count: u64,
}

impl Gate {
    /// Records with a common name belong together: copies of a conversation in
    /// several tools, and its subagents. One hidden record hides them all. So
    /// does something lost that can belong to one of them. A name without an id
    /// names nothing, so it joins nothing.
    fn new(judged: Vec<Judged>, pairs: &[[String; 2]], lost: &Lost) -> Self {
        fn find(up: &mut [usize], mut i: usize) -> usize {
            while up[i] != i {
                up[i] = up[up[i]];
                i = up[i];
            }
            i
        }
        let mut number: HashMap<&str, usize> = HashMap::new();
        let mut up: Vec<usize> = Vec::new();
        let is_real = |name: &&String| name.split_once(':').is_some_and(|(_, id)| !id.trim().is_empty());
        // The own name of a record always counts: `open` is asked for it.
        let records = judged.iter().map(|j| j.names.split_at(1));
        for (own, others) in records.chain(pairs.iter().map(|pair| (&[][..], &pair[..]))) {
            let mut first = None;
            for name in own.iter().chain(others.iter().filter(is_real)) {
                let i = *number.entry(name).or_insert_with(|| {
                    up.push(up.len());
                    up.len() - 1
                });
                let (a, b) = (find(&mut up, i), find(&mut up, *first.get_or_insert(i)));
                up[a] = b;
            }
        }
        let mut closed = HashSet::new();
        for j in judged.iter().filter(|j| j.left == Left::Nothing) {
            closed.insert(find(&mut up, number[j.names[0].as_str()]));
        }
        for (name, i) in &number {
            let source = name.split_once(':').map_or("", |(source, _)| source);
            if lost.names.contains(*name) || lost.sources.contains(source) {
                closed.insert(find(&mut up, *i));
            }
        }
        let (mut open, mut out) = (HashSet::new(), HashSet::new());
        for j in &judged {
            let name = j.names[0].as_str();
            let hidden = closed.contains(&find(&mut up, number[name]));
            if !j.gone && (hidden || j.refused || j.left != Left::All) {
                out.insert(name);
            }
            // An archived copy that is refused does not close the live record.
            if !hidden && !j.refused && !j.gone {
                open.insert(name.to_owned());
            }
        }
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
        // Half a conversation does not name all of its folders.
        if self.policy.is_restricted() && self.ctx.expired() {
            return;
        }
        let link = self.links.get(&c.key());
        c.archived |= unit.place == Place::Archive || link.is_some_and(|l| l.archived);
        match self.policy.check(&c) {
            Ok(()) => {}
            Err(Refusal::Archived) => return,
            Err(Refusal::Outside) => return part.outside += 1,
            Err(Refusal::UnknownFolder) => return part.unknown += 1,
        }
        let mut left = Left::All;
        if let Some((list, gate)) = self.gate {
            // The rules again: the conversation can have grown since the check.
            left =
                list.apply(&mut c, link.and_then(|l| l.title.as_deref()).as_slice(), std::slice::from_ref(&unit.path));
            if left == Left::Nothing || !gate.open(&c.key()) {
                return;
            }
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
        let title = title_of(&c, link, left).map(|t| text::normalize(t, matcher.fold)).filter(|t| !t.is_empty());
        let mut matches: Vec<Match> = Vec::new();
        // Messages with the same terms differ only by length in the end, so the
        // text of a few of them is enough.
        let mut best: HashMap<_, Vec<(usize, usize)>> = HashMap::new();
        let (mut count, mut latest) = (0, i64::MIN);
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
            let wanted = place < self.request.hits && part.kept.load(Ordering::Relaxed) <= MAX_KEPT;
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
        part.undated += undated;
        if count == 0 {
            return;
        }
        let sum = part.counts.entry(source).or_default();
        *sum = (sum.0 + 1, sum.1 + count);
        if !matches.is_empty() {
            let mut head = head(source, &self.sources[source], unit, &c, link, self.request.title_chars, left);
            head.latest = latest;
            head.mark = format!("{mark:016x}");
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
    let mut resume =
        s.resume.as_ref().filter(|_| live && !c.no_resume).and_then(|t| sources::template::resume(t, &vars));
    if let (Some(r), Some(name), Place::Extra) = (&mut resume, s.adapter.root_variable(), unit.place) {
        r.env.entry(name.to_owned()).or_insert_with(|| unit.root.display().to_string());
    }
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
        resume,
        keys,
        mark: String::new(),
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
            // Another form of a word lowers the score, not the share.
            let (mut sum, mut total, mut lower) = (0.0, 0.0, 0.0);
            for t in &w.terms {
                let (full, slip) = weights[*t];
                total += full;
                if has(&m.terms.exact, *t) {
                    sum += full;
                    if has(&m.terms.forms, *t) {
                        lower += full * (1.0 - s.form_weight);
                    }
                } else if has(&m.terms.near, *t) {
                    sum += slip;
                }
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
            mark: head.mark,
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
            keep.resume = keep.resume.take().or(late.resume);
            keep.folder = keep.folder.take().or(late.folder);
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

/// Joins what several computers found, each list already joined. Only the same
/// record on two computers is one entry, and it stays as one of them sent it: a
/// computer cannot change what another one says.
pub fn join_hosts<T>(mut all: Vec<T>, found: impl Fn(&T) -> (&Found, bool)) -> Vec<T> {
    // This computer first, so that no other one can take its place.
    all.sort_by(|a, b| {
        let ((a, a_remote), (b, b_remote)) = (found(a), found(b));
        a_remote.cmp(&b_remote).then(b.score.total_cmp(&a.score))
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
    out.sort_by(|a, b| found(b).0.score.total_cmp(&found(a).0.score));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_name_with_an_id_joins_records() {
        let judged = |names: &[&str], left| Judged {
            names: names.iter().map(|n| n.to_string()).collect(),
            left,
            refused: false,
            gone: false,
        };
        let records = vec![
            judged(&["a:1", "a:", "a: "], Left::Nothing),
            judged(&["a:2", "a:", "a: "], Left::All),
            judged(&["a:3", "a:x:y"], Left::Nothing),
            judged(&["a:4", "a:x:y"], Left::All),
            // Both answer to the same name, so one of them hides the other.
            judged(&["b:"], Left::Nothing),
            judged(&["b:"], Left::All),
        ];
        let pairs = [["c:", "a:1"], ["c:", "a:2"]].map(|pair| pair.map(String::from));
        let gate = Gate::new(records, &pairs, &Lost::default());
        let open = |name: &str| gate.open(name);
        assert_eq!(["a:1", "a:2", "a:3", "a:4", "b:"].map(open), [false, true, false, false, false]);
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
        let unit = |changed| Unit { path: "/x".into(), root: "/".into(), place: Place::Default, size: 1, changed };
        let since = 100 * time::DAY_MS;
        for adapter in sources::builtin() {
            let own = matches!(adapter.id(), "claude" | "codex" | "pi");
            assert!(may_be_since(&*adapter, &unit(since), since));
            // The clock of the computer that wrote it can be ahead.
            assert!(may_be_since(&*adapter, &unit(since - time::DAY_MS), since));
            let skipped = !may_be_since(&*adapter, &unit(since - 2 * time::DAY_MS), since);
            assert!(skipped || !own, "{}", adapter.id());
            // The messages of these are in other files, or in the log of a database.
            assert!(!skipped || !matches!(adapter.id(), "kimi" | "t3code" | "opencode"), "{}", adapter.id());
        }
    }

    #[test]
    fn a_mark_is_joined_with_the_same_id_on_another_computer() {
        let with = |reference: &str, mark: &str| Found { mark: mark.into(), ..found(reference, &[], 0.5) };
        let one = [with("n:1~0123abcd", "a"), with("n:1~4567abcd", "b"), with("n:1", "a")];
        assert_eq!(join_hosts(vec![(&one[0], false), (&one[1], false), (&one[2], true)], |i| *i).len(), 2);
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
        let got = join_hosts(vec![(copy, true), (own.clone(), false), (claims, true), (own_b.clone(), false)], |x| {
            (&x.0, x.1)
        });
        let refs: Vec<_> = got.iter().map(|x| (x.0.reference.as_str(), x.1)).collect();
        assert_eq!(refs, [("claude:e", true), ("claude:a", false), ("claude:b", false)]);
        assert_eq!((&got[1].0, &got[2].0), (&own, &own_b));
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
