//! Decides which conversations a restricted caller of `serve` may see.
//!
//! This takes two steps. [`Gate::survey`] reads the messages of every store
//! once and learns which conversations belong together, whatever the request asks
//! for. [`Gate::check`] then reads everything that is stored about a few of them:
//! those that would be returned, with all that belongs to them.

use crate::config::Settings;
use crate::context::{Ctx, Lost};
use crate::engine::{Engine, Job};
use crate::exclude::{Exclusions, Left};
use crate::model::Conversation;
use crate::policy::Policy;
use crate::protocol::{Code, Failure};
use crate::sources::{self, Adapter, Ask, Configured, Link, Place, Unit};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// What the survey learned about one record of a conversation.
struct Record {
    /// Its own name first, then those that it belongs together with.
    names: Vec<String>,
    source: usize,
    job: usize,
    left: Left,
    refused: bool,
    /// It is refused only for being archived, or for being a subagent. That says
    /// nothing against the same conversation in another tool.
    is_mild: bool,
    is_archived: bool,
    /// The conversation that started this subagent.
    parent: Option<String>,
    /// Those that started it or that it was copied from.
    origins: Vec<String>,
    /// Its other names. These are the same conversation.
    copies: Vec<String>,
    /// Something started it that was not a person in this tool.
    is_started: bool,
    is_subagent: bool,
    /// Its folder is not known, or its login is not allowed.
    is_barred: bool,
    /// Nothing tells its login.
    is_nobody: bool,
    /// Never shown, so it does not count as left out.
    gone: bool,
    /// Messages that a caller can search.
    messages: u64,
}

pub struct Gate<'a> {
    policy: &'a Policy,
    list: Option<Arc<Exclusions>>,
    /// One conversation can decide about others.
    is_guarded: bool,
    threads: usize,
    /// Its warnings go nowhere: they can come from what the caller may not see.
    quiet: Ctx,
    /// Every source that is switched on, also one that the policy leaves out:
    /// its titles and words count too.
    pub all: Arc<Vec<Configured>>,
    pub jobs: Vec<Job>,
    /// The older states of packed conversations, for each source, by the file of
    /// the newest one. A word in them counts too.
    older: Vec<HashMap<PathBuf, Vec<Unit>>>,
    /// By the conversation of the other tool.
    pub links: HashMap<String, Vec<Link>>,
    /// For each source, where links lead to, with the places of these links.
    aliases: Vec<HashMap<PathBuf, Vec<PathBuf>>>,
    lost: Lost,
    /// Something could not be read, so more is hidden than the list names.
    pub has_holes: bool,
    /// A folder or a file cannot be read, and nobody knows whose it is. That says
    /// nothing about a single conversation, so the caller may know it.
    pub has_unknown: bool,
    families: Families,
    /// For each family, its records as a job and an id.
    members: HashMap<usize, Vec<(usize, String)>>,
    /// For each family, the names of which there is no record.
    absent: HashMap<usize, Vec<String>>,
    /// Conversations that the survey left out, wholly or in part.
    pub excluded: u64,
    /// Conversations and messages that it did not leave out, for each source.
    pub counts: BTreeMap<usize, (u64, u64)>,
}

fn unknown() -> Failure {
    Failure::new(
        Code::Broken,
        "a conversation store could not be read to check what may be shown, so nothing was searched",
    )
}

/// What strict mode needs and what is not there: T3 Code, which says which
/// conversations of other tools belong together, every source that the policy
/// names, and every root in the config.
pub fn missing(settings: &Settings, ctx: &Ctx) -> Vec<String> {
    let serve = &settings.serve;
    if !serve.strict {
        return vec![];
    }
    let mut out = Vec::new();
    let quiet = ctx.quiet(None);
    let all = sources::configured(settings, &ctx.env);
    for id in serve.sources.iter().filter(|id| !all.iter().any(|s| s.enabled && s.adapter.id() == **id)) {
        out.push(format!("{id}: it is allowed in serve.sources and switched off"));
    }
    for s in all.iter().filter(|s| s.enabled) {
        let id = s.adapter.id();
        out.extend(s.missing_roots(&quiet).into_iter().map(|r| format!("{id}: {} is not there", r.display())));
        // Whether there are conversations is not for the caller to know. A database
        // is there also without any.
        let is_missing = if s.adapter.drives_others() {
            s.units(&quiet, &mut HashSet::new()).is_empty()
        } else {
            serve.sources.iter().any(|o| o == id) && !s.has_store(&quiet)
        };
        if is_missing {
            let off = format!("If this computer has none, write `enabled = false` under [sources.{id}]");
            out.push(format!("{id}: no store was found. {off}"));
        }
    }
    for a in settings.archives.iter().filter(|a| a.host.is_none() && serve.archive) {
        let root = ctx.env.expand(&a.path);
        let source = all.iter().find(|s| s.enabled && s.adapter.id() == a.source);
        if source.is_some_and(|s| s.lacks_archive(&root, &quiet)) {
            out.push(format!("archives: {} is not there", a.path));
        }
    }
    out
}

/// A folder that is on this computer.
fn is_known(folder: &str) -> bool {
    let path = Path::new(folder);
    path.is_absolute() && path.is_dir()
}

impl<'a> Gate<'a> {
    /// Finds everything there is to read. With `only`, nothing but that source.
    pub fn new(engine: &Engine<'a>, only: Option<&str>) -> Result<Self, Failure> {
        let (policy, ctx) = (engine.policy, engine.ctx);
        let list = policy.exclusions().cloned();
        let is_guarded = policy.is_guarded();
        if !missing(engine.settings, ctx).is_empty() {
            return Err(unknown());
        }
        let mut all = sources::configured(engine.settings, &ctx.env);
        all.retain(|s| {
            let id = s.adapter.id();
            let tells = policy.no_subagents && s.adapter.drives_others();
            s.enabled && (is_guarded || tells || policy.source(id) && only.is_none_or(|o| o == id))
        });
        let mut gate = Self {
            policy,
            threads: engine.threads(),
            quiet: ctx.quiet(list.clone().filter(|l| l.needs_hidden_text())),
            list,
            is_guarded,
            all: Arc::new(all),
            jobs: vec![],
            older: vec![],
            links: HashMap::new(),
            aliases: vec![],
            lost: Lost::default(),
            has_holes: false,
            has_unknown: false,
            families: Families::default(),
            members: HashMap::new(),
            absent: HashMap::new(),
            excluded: 0,
            counts: BTreeMap::new(),
        };
        gate.quiet.strict = policy.strict;
        for (i, s) in gate.all.iter().enumerate() {
            let ctx = gate.quiet.one();
            let mut seen = HashSet::new();
            let mut units = s.units(&ctx, &mut seen);
            if policy.archive() || is_guarded {
                for a in engine.settings.archives.iter().filter(|a| a.host.is_none() && a.source == s.adapter.id()) {
                    units.extend(s.archive(&ctx.env.expand(&a.path), &a.files, &ctx, &mut seen));
                }
            }
            if s.adapter.drives_others() {
                for link in units.iter().flat_map(|u| s.adapter.links(u, &ctx)) {
                    gate.links.entry(link.inner.clone()).or_default().push(link);
                }
            }
            gate.older.push(sources::take_older(s, &mut units, &ctx));
            let missed = ctx.lost();
            gate.has_holes |= missed != Lost::default();
            gate.has_unknown |= missed.unit || !missed.absent.is_empty();
            if missed.unit {
                if s.adapter.drives_others() && is_guarded {
                    return Err(unknown());
                }
                gate.lost.sources.insert(s.adapter.id().to_owned());
            }
            gate.lost.add(missed);
            let mut led: HashMap<_, Vec<_>> = HashMap::new();
            for (from, to) in ctx.followed() {
                led.entry(to).or_default().push(from);
            }
            gate.aliases.push(led);
            gate.jobs.extend(units.into_iter().map(|u| (i, u)));
        }
        gate.jobs.sort_by_key(|(_, u)| std::cmp::Reverse(u.size));
        Ok(gate)
    }

    /// Reads every conversation once, without tool text. What this learns, and
    /// the time it takes, say nothing about the request. `visit` gets each one
    /// that the policy allows and the list does not hide, with its source and file.
    pub fn survey<T: Send>(
        &mut self,
        hidden: bool,
        new: impl Fn() -> T + Sync,
        visit: impl Fn(&Job, Conversation, Left, &mut T) + Sync,
    ) -> Result<Vec<T>, Failure> {
        let ask = Ask { hidden, subagents: true, every: self.is_guarded, ..Ask::default() };
        let next = AtomicUsize::new(0);
        let results = Mutex::new((Vec::new(), std::mem::take(&mut self.lost), false, false));
        // Nothing listens here: that is the work of `check`.
        let quiet = self.quiet.quiet(None);
        std::thread::scope(|scope| {
            for _ in 0..self.threads.min(self.jobs.len()).max(1) {
                scope.spawn(|| {
                    let mut own = new();
                    let mut records = Vec::new();
                    loop {
                        let number = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = self.jobs.get(number) else { break };
                        if quiet.expired() {
                            break;
                        }
                        let ctx = quiet.one();
                        let (source, unit) = job;
                        let adapter = &self.all[*source].adapter;
                        let files = ways_to(unit.file(), &self.aliases[*source]);
                        let first = records.len();
                        sources::read(&**adapter, unit, &ask, &ctx, &mut |mut c| {
                            let record = self.record(number, &mut c, &files);
                            let shown = record.left != Left::Nothing && !record.gone && !record.refused;
                            let left = record.left;
                            records.push(record);
                            if shown {
                                visit(job, c, left, &mut own);
                            }
                        });
                        // Only now everything in the file is known.
                        let missed = self.missed(&**adapter, unit, &ctx);
                        if missed.unit {
                            records[first..].iter_mut().for_each(|r| r.left = Left::Nothing);
                        }
                        if missed != Lost::default() {
                            let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
                            results.1.unit |= missed.unit && adapter.drives_others();
                            // A file of one conversation has just told its names.
                            let told = records.len() > first && adapter.archive_files().is_some();
                            if missed.unit && adapter.owners(unit).is_none() && !told {
                                results.1.sources.insert(adapter.id().to_owned());
                                results.3 = true;
                            }
                            results.1.add(missed);
                            results.2 = true;
                        }
                    }
                    let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
                    results.0.push((records, own));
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
        let (parts, lost, holes, has_unknown) = results.into_inner().unwrap_or_else(|e| e.into_inner());
        let (records, own): (Vec<Vec<Record>>, Vec<T>) = parts.into_iter().unzip();
        self.settle(records.into_iter().flatten().collect(), lost, holes, has_unknown)?;
        Ok(own)
    }

    fn settle(&mut self, records: Vec<Record>, lost: Lost, holes: bool, has_unknown: bool) -> Result<(), Failure> {
        if !self.is_guarded {
            // Folders are recorded in the conversation, so nothing else counts.
            self.families = Families::new(&records, &[], &Lost::default());
            return Ok(());
        }
        if lost.unit {
            return Err(unknown());
        }
        self.has_unknown |= has_unknown;
        self.has_holes |= holes;
        let pairs: Vec<_> = self.links.values().flatten().map(|l| [l.inner.clone(), l.outer.clone()]).collect();
        self.families = Families::new(&records, &pairs, &lost);
        let barred = self.barred(&records, &pairs);
        self.families.open.retain(|name| !barred.contains(name.as_str()));
        let mut out = HashSet::new();
        for r in &records {
            let name = r.names[0].as_str();
            let Some(family) = self.families.of(name) else { continue };
            let closed = self.families.closed.contains(&family);
            let refused = r.refused || barred.contains(name);
            // A source that the caller may not ask for is not its business.
            let is_ours = self.policy.source(self.all[r.source].adapter.id());
            if is_ours && !r.gone && (closed || refused || r.left != Left::All) {
                out.insert(name);
            }
            if is_ours && !r.gone && !closed && !refused && r.messages > 0 {
                let sum = self.counts.entry(r.source).or_default();
                *sum = (sum.0 + 1, sum.1 + r.messages);
            }
            let id = name.split_once(':').map_or(name, |(_, id)| id).to_owned();
            let members = self.members.entry(family).or_default();
            // A file can hold two conversations with one id, and is read once.
            if !members.contains(&(r.job, id.clone())) {
                members.push((r.job, id));
            }
        }
        let own: HashSet<&str> = records.iter().map(|r| r.names[0].as_str()).collect();
        for (name, family) in self.families.names() {
            if !own.contains(name) {
                self.absent.entry(family).or_default().push(name.to_owned());
            }
        }
        self.excluded = out.len() as u64;
        Ok(())
    }

    /// The conversations that a rule about folders or logins or strict mode keeps
    /// from the caller. What came out of a hidden one is hidden too, because it can
    /// hold the same text. So are its copies. The one that it came from stays,
    /// unless `hide_parents` is set and this is a subagent.
    fn barred<'r>(&self, records: &'r [Record], pairs: &'r [[String; 2]]) -> HashSet<&'r str> {
        let mut out: HashSet<&str> = HashSet::new();
        let there: HashSet<&str> = records.iter().filter(|r| !r.gone).map(|r| r.names[0].as_str()).collect();
        let mut leads: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut todo = Vec::new();
        let mut mild = Vec::new();
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
        let live: HashSet<&str> = records
            .iter()
            .filter(|r| !r.is_archived && !r.gone)
            .flat_map(|r| r.copies.iter().chain([&r.names[0]]).map(String::as_str))
            .collect();
        for r in records {
            let name = r.names[0].as_str();
            r.origins.iter().for_each(|o| children.entry(o).or_default().push(name));
            r.parent.iter().for_each(|p| parents.entry(name).or_default().push(p));
            for copy in &r.copies {
                leads.entry(copy).or_default().push(name);
                leads.entry(name).or_default().push(copy);
            }
            let has_origin = r.origins.iter().any(|o| there.contains(o.as_str()));
            let is_orphan = r.is_started && !has_origin || r.origins.iter().any(|o| !there.contains(o.as_str()));
            // A subagent works on the login of the one that started it.
            let is_nobody = r.is_nobody && !(r.is_subagent && has_origin);
            if r.refused && !r.is_mild || r.is_barred || is_nobody || self.policy.strict && is_orphan {
                todo.push(name);
            } else if r.refused && !(r.is_archived && live.contains(name)) {
                mild.push(name);
            }
        }
        for [inner, outer] in pairs {
            leads.entry(inner).or_default().push(outer);
            leads.entry(outer).or_default().push(inner);
        }
        todo.extend(mild.iter().filter_map(|name| children.get(name)).flatten());
        while let Some(name) = todo.pop() {
            if out.insert(name) {
                todo.extend(leads.get(name).into_iter().chain(children.get(name)).flatten());
                if self.policy.hide_parents {
                    todo.extend(parents.get(name).into_iter().flatten());
                }
            }
        }
        out
    }

    /// Whether it breaks a rule about folders or logins by itself, and whether
    /// its login is not known.
    fn is_barred(&self, c: &Conversation, links: &[Link], files: &[PathBuf]) -> (bool, bool) {
        let told: Vec<&str> = links.iter().map(|l| l.login.as_str()).collect();
        let allowed = self.policy.logins.as_ref().map(|l| l.allows(c, files, &told));
        let is_lost = self.policy.strict && (c.folders.is_empty() || !c.folders.iter().all(|f| is_known(f)));
        (is_lost || allowed == Some(Some(false)), allowed == Some(None))
    }

    /// What the rules say about a conversation as far as the survey reads it.
    fn record(&self, job: usize, c: &mut Conversation, files: &[PathBuf]) -> Record {
        let (source, unit) = &self.jobs[job];
        let known = self.links.get(&c.key()).map_or(&[][..], Vec::as_slice);
        c.archived |= unit.place == Place::Archive || known.iter().any(|l| l.archived && !l.deleted);
        let mut names = vec![c.key()];
        names.extend(c.aliases.iter().chain(&c.parent).chain(&c.family).cloned());
        let link = known.iter().rfind(|l| !l.deleted);
        let refused = self.policy.check(c).is_err() || !self.policy.admits(c, link);
        let is_mild = self.policy.check_folders(c).is_ok();
        let is_agent = c.subagent || link.is_some_and(|l| l.subagent);
        let mut origins: Vec<String> = c.parent.iter().chain(&c.family).cloned().collect();
        origins.extend(known.iter().map(|l| l.outer.clone()));
        let (is_barred, is_nobody) = self.is_barred(c, known, files);
        let titles: Vec<&str> = known.iter().filter_map(|l| l.title.as_deref()).collect();
        // Text that was asked for in addition waits for `check`, so that the
        // counts are the same for every request.
        let (hidden, seen) = std::mem::take(&mut c.messages).into_iter().partition(|m| m.hidden);
        c.messages = seen;
        let left = self.list.as_ref().map_or(Left::All, |l| l.apply(c, &titles, files));
        let messages = c.messages.iter().filter(|m| !m.text.trim().is_empty()).count() as u64;
        c.messages.extend::<Vec<_>>(hidden);
        Record {
            names,
            source: *source,
            job,
            left,
            refused,
            is_mild,
            is_archived: c.archived,
            parent: c.parent.clone().filter(|_| is_agent),
            origins,
            copies: c.aliases.clone(),
            is_started: c.subagent || c.driven,
            is_subagent: c.subagent,
            is_barred,
            is_nobody,
            gone: c.gone,
            messages,
        }
    }

    fn missed(&self, adapter: &dyn Adapter, unit: &Unit, ctx: &Ctx) -> Lost {
        let mut missed = ctx.lost();
        if missed.unit {
            missed.names.extend(adapter.owners(unit).into_iter().flatten());
        }
        missed
    }

    /// The conversations of other tools that a thread drives which still exists.
    pub fn live_links(&self) -> HashMap<String, Link> {
        let live = |links: &Vec<Link>| links.iter().rfind(|l| !l.deleted).map(|l| (l.inner.clone(), l.clone()));
        self.links.values().filter_map(live).collect()
    }

    /// False as well for a conversation that appeared after the survey.
    pub fn is_open(&self, key: &str) -> bool {
        self.families.open.contains(key)
    }

    pub fn family(&self, key: &str) -> Option<usize> {
        self.families.of(key)
    }

    /// Reads everything that is stored about these families. The result is
    /// `None` for a family with something in it that a rule hides or that
    /// cannot be read. Otherwise `visit` got each of its conversations, with
    /// tool text, and without the messages that a rule hides.
    pub fn check<T: Send>(
        &self,
        families: &[usize],
        new: impl Fn() -> T + Sync,
        visit: impl Fn(&Job, Conversation, Left, &mut T) + Sync,
    ) -> Vec<Option<Vec<T>>> {
        let mut work: Vec<(usize, usize, &str)> = Vec::new();
        for (at, family) in families.iter().enumerate() {
            let own = self.members.get(family).into_iter().flatten();
            work.extend(own.map(|(job, id)| (at, *job, id.as_str())));
            // A database can have something about a conversation without a record.
            for (source, id) in self.absent.get(family).into_iter().flatten().filter_map(|n| n.split_once(':')) {
                let holds = |(i, u): &&Job| {
                    let adapter = &self.all[*i].adapter;
                    adapter.id() == source && adapter.id_in_name(u).is_none() && adapter.owners(u).is_none()
                };
                let jobs = self.jobs.iter().enumerate().filter(|(_, job)| holds(job));
                work.extend(jobs.map(|(job, _)| (at, job, id)));
            }
        }
        work.sort_by_key(|(_, job, _)| std::cmp::Reverse(self.jobs[*job].1.size));
        let closed: Vec<AtomicBool> = families.iter().map(|_| AtomicBool::new(false)).collect();
        let done: Vec<Mutex<Vec<T>>> = families.iter().map(|_| Mutex::default()).collect();
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..self.threads.min(work.len()).max(1) {
                scope.spawn(|| {
                    while let Some((at, job, id)) = work.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if closed[*at].load(Ordering::Relaxed) {
                            continue;
                        }
                        let mut own = new();
                        let (family, (source, unit)) = (families[*at], &self.jobs[*job]);
                        let mut older = self.older[*source].get(&unit.path).into_iter().flatten();
                        let is_clear = self.is_clear(
                            family,
                            *source,
                            unit,
                            id,
                            Some(&mut |c, left| visit(&self.jobs[*job], c, left, &mut own)),
                        );
                        if is_clear && older.all(|unit| self.is_clear(family, *source, unit, id, None)) {
                            done[*at].lock().unwrap_or_else(|e| e.into_inner()).push(own);
                        } else {
                            closed[*at].store(true, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        let done = done.into_iter().map(|d| d.into_inner().unwrap_or_else(|e| e.into_inner()));
        done.zip(closed).map(|(d, closed)| (!closed.into_inner()).then_some(d)).collect()
    }

    /// True when the time limit ended a check.
    pub fn was_stopped(&self) -> bool {
        self.quiet.was_stopped()
    }

    /// Without `visit`, this is an older state. Its folders, its login and its origin
    /// then count as well, because the survey has not seen them.
    fn is_clear(
        &self,
        family: usize,
        source: usize,
        unit: &Unit,
        id: &str,
        mut visit: Option<&mut dyn FnMut(Conversation, Left)>,
    ) -> bool {
        let adapter = &self.all[source].adapter;
        let ctx = self.quiet.one();
        let ask = Ask {
            hidden: true,
            subagents: true,
            old_titles: self.list.as_ref().is_some_and(|l| l.needs_old_titles()),
            every: true,
            id: Some(id.to_owned()),
            ..Ask::default()
        };
        let mut found = Vec::new();
        sources::read(&**adapter, unit, &ask, &ctx, &mut |c| {
            // The subagents in a pack have no other record.
            if c.id == id || unit.pack.is_some() && c.gone {
                found.push(c);
            }
        });
        let missed = ctx.lost();
        let is_ours = |name: &String| self.families.of(name) == Some(family);
        if ctx.expired() || missed.unit || !missed.sources.is_empty() || missed.names.iter().any(is_ours) {
            return false;
        }
        if found.is_empty() {
            // Its folder is not known. A record that the survey saw is gone now.
            let absent = self.absent.get(&family).into_iter().flatten();
            let is_absent = absent.filter_map(|n| n.split_once(':')).any(|n| n == (adapter.id(), id));
            return is_absent && !self.list.as_ref().is_some_and(|l| l.hides(&[], &ctx.heard_about(id)));
        }
        let files = ways_to(unit.file(), &self.aliases[source]);
        for mut c in found {
            let heard = if c.id == id { ctx.heard(id) } else { ctx.heard_about(&c.id) };
            let known = self.links.get(&c.key()).map_or(&[][..], Vec::as_slice);
            c.archived |= unit.place == Place::Archive || known.iter().any(|l| l.archived && !l.deleted);
            let titles: Vec<&str> = known.iter().filter_map(|l| l.title.as_deref()).collect();
            let (is_barred, is_nobody) = self.is_barred(&c, known, &files);
            let is_agent = c.id != id;
            let counts = if is_agent { self.policy.hide_parents } else { visit.is_none() };
            if counts
                && (is_barred
                    || is_nobody && !is_agent
                    || self.policy.check_folders(&c).is_err()
                    || !c.parent.iter().chain(&c.family).all(is_ours))
            {
                return false;
            }
            // Asked again, because it can have moved since the survey, and before a
            // rule takes the folder away.
            let is_open = self.is_open(&c.key())
                && self.policy.check(&c).is_ok()
                && self.policy.admits(&c, known.iter().rfind(|l| !l.deleted))
                && !is_barred;
            let mut left = Left::All;
            if let Some(list) = &self.list {
                if list.hides(&c.folders, &heard) || !list.mute(&mut c, &titles, &heard) {
                    return false;
                }
                left = list.apply(&mut c, &titles, &files);
            }
            if left == Left::Nothing {
                return false;
            }
            if let Some(visit) = visit.as_mut().filter(|_| !c.gone && is_open) {
                visit(c, left);
            }
        }
        true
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

/// Conversations that belong together: copies of one in several tools, its
/// subagents, its forks and the one that started it.
#[derive(Default)]
struct Families {
    /// The number of the family of each name.
    of: HashMap<String, usize>,
    closed: HashSet<usize>,
    open: HashSet<String>,
}

impl Families {
    /// Records with a common name belong together. One hidden record hides them
    /// all. So does something lost that can belong to one of them. A name without
    /// an id names nothing, so it joins nothing.
    fn new(records: &[Record], pairs: &[[String; 2]], lost: &Lost) -> Self {
        fn find(up: &mut [usize], mut i: usize) -> usize {
            while up[i] != i {
                up[i] = up[up[i]];
                i = up[i];
            }
            i
        }
        let mut of: HashMap<String, usize> = HashMap::new();
        let mut up: Vec<usize> = Vec::new();
        let is_real = |name: &&String| name.split_once(':').is_some_and(|(_, id)| !id.trim().is_empty());
        // The own name of a record always counts: `is_open` is asked for it.
        let names = records.iter().map(|r| r.names.split_at(1));
        for (own, others) in names.chain(pairs.iter().map(|pair| (&[][..], &pair[..]))) {
            let mut first = None;
            for name in own.iter().chain(others.iter().filter(is_real)) {
                let i = *of.entry(name.clone()).or_insert_with(|| {
                    up.push(up.len());
                    up.len() - 1
                });
                let (a, b) = (find(&mut up, i), find(&mut up, *first.get_or_insert(i)));
                up[a] = b;
            }
        }
        of.values_mut().for_each(|i| *i = find(&mut up, *i));
        let mut closed: HashSet<usize> =
            records.iter().filter(|r| r.left == Left::Nothing).map(|r| of[&r.names[0]]).collect();
        let there: HashSet<&str> = records.iter().map(|r| r.names[0].as_str()).collect();
        for (name, family) in &of {
            let source = name.split_once(':').map_or("", |(source, _)| source);
            let is_absent = lost.absent.contains(source) && !there.contains(name.as_str());
            if lost.names.contains(name) || lost.sources.contains(source) || is_absent {
                closed.insert(*family);
            }
        }
        // An archived copy that is refused does not close the live record.
        let open = records.iter().filter(|r| !r.refused && !r.gone && !closed.contains(&of[&r.names[0]]));
        let open = open.map(|r| r.names[0].clone()).collect();
        Self { of, closed, open }
    }

    fn of(&self, name: &str) -> Option<usize> {
        self.of.get(name).copied()
    }

    fn names(&self) -> impl Iterator<Item = (&str, usize)> {
        self.of.iter().map(|(name, family)| (name.as_str(), *family))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_name_with_an_id_joins_records() {
        let record = |names: &[&str], left| Record {
            names: names.iter().map(|n| n.to_string()).collect(),
            source: 0,
            job: 0,
            left,
            refused: false,
            is_mild: true,
            is_archived: false,
            parent: None,
            origins: vec![],
            copies: vec![],
            is_started: false,
            is_subagent: false,
            is_barred: false,
            is_nobody: false,
            gone: false,
            messages: 1,
        };
        let records = [
            record(&["a:1", "a:", "a: "], Left::Nothing),
            record(&["a:2", "a:", "a: "], Left::All),
            record(&["a:3", "a:x:y"], Left::Nothing),
            record(&["a:4", "a:x:y"], Left::All),
            // Both answer to the same name, so one of them hides the other.
            record(&["b:"], Left::Nothing),
            record(&["b:"], Left::All),
        ];
        let pairs = [["c:", "a:1"], ["c:", "a:2"]].map(|pair| pair.map(String::from));
        let families = Families::new(&records, &pairs, &Lost::default());
        let open = |name: &str| families.open.contains(name);
        assert_eq!(["a:1", "a:2", "a:3", "a:4", "b:"].map(open), [false, true, false, false, false]);
    }
}
