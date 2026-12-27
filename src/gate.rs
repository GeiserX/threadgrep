//! Decides which conversations a restricted caller of `serve` may see.
//!
//! This takes two steps. [`Gate::survey`] reads the messages of every store
//! once and learns which conversations belong together, whatever the request asks
//! for. [`Gate::check`] then reads everything that is stored about a few of them:
//! those that would be returned, with all that belongs to them.

use crate::config::Settings;
use crate::context::{Ctx, Lost};
use crate::db::{self, FileStamp};
use crate::engine::{Engine, Job};
use crate::exclude::{Exclusions, Heard, Left};
use crate::facts::{Before, Facts};
use crate::model::Conversation;
use crate::policy::Policy;
use crate::protocol::{Code, Failure};
use crate::sources::{self, Adapter, Ask, Configured, Link, Place, Unit};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use unicode_normalization::UnicodeNormalization;

/// What tells that a database changed: its file and the log beside it.
type Stamps = (Option<FileStamp>, Option<FileStamp>);

/// What a check heard about one conversation in a database, and when.
struct Look {
    family: usize,
    source: usize,
    unit: Unit,
    id: String,
    before: Stamps,
    heard: Heard,
}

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
    aliases: Vec<Aliases>,
    /// Deleted worktrees that a tool made, with the folder of their project.
    worktrees: BTreeMap<PathBuf, String>,
    lost: Lost,
    /// Something could not be read, so more is hidden than the list names.
    pub has_holes: bool,
    /// A folder or a file cannot be read, and nobody knows whose it is. That says
    /// nothing about a single conversation, so the caller may know it.
    pub has_unknown: bool,
    /// Not with totals: these count the messages.
    facts: Option<Facts>,
    families: Families,
    /// The names that a rule about folders or logins or strict mode hides already.
    barred: HashSet<String>,
    /// The names whose login was not known in the survey.
    nameless: HashSet<String>,
    /// The caller gets hidden messages too, so the rules look at them.
    shows_hidden: bool,
    /// For each family, its records as a job and an id.
    members: HashMap<usize, Vec<(usize, String)>>,
    /// The files that a job read beside its own one.
    more: HashMap<usize, Vec<PathBuf>>,
    /// For each family, the names of its conversations, also of those without a record.
    names: HashMap<usize, Vec<String>>,
    /// Whether a file without an account ends the program, as in every test.
    is_loud: bool,
    /// The jobs that name a conversation without giving it.
    mentioned: HashMap<String, Vec<usize>>,
    /// Conversations that the survey left out, wholly or in part.
    pub excluded: u64,
    /// Conversations and messages that it did not leave out, for each source.
    pub counts: BTreeMap<usize, (u64, u64)>,
    looked: Mutex<Vec<Look>>,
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

/// The worktrees that are gone and whose project is still there and beyond doubt:
/// every record of the path names the same one, and no project was in it. The path must
/// be in a folder where the tool makes its worktrees, or in one that the config names.
/// Elsewhere, something else can have been there.
fn deleted_worktrees(adapter: &dyn Adapter, units: &[Unit], named: &[String], ctx: &Ctx) -> BTreeMap<PathBuf, String> {
    let mut all: BTreeMap<PathBuf, HashSet<Option<String>>> = BTreeMap::new();
    for (path, root) in units.iter().flat_map(|u| adapter.worktrees(u, ctx)) {
        all.entry(path.into()).or_default().insert(root);
    }
    let made: Vec<PathBuf> = units
        .iter()
        .filter_map(|u| adapter.worktree_folder(u))
        .chain(named.iter().map(|path| ctx.env.expand(path)))
        .flat_map(|folder| [crate::policy::resolve(&folder), Some(folder)])
        .flatten()
        .collect();
    let is_made = |path: &Path| made.iter().any(|folder| path != folder && path.starts_with(folder));
    let projects: Vec<PathBuf> = units.iter().flat_map(|u| adapter.projects(u, ctx)).map(PathBuf::from).collect();
    let is_gone = |path: &Path| path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let is_plain = |path: &Path| path.is_absolute() && !path.components().any(|c| c == Component::ParentDir);
    all.retain(|path, _| {
        is_plain(path) && is_made(path) && is_gone(path) && !projects.iter().any(|p| p.starts_with(path))
    });
    let only = |roots: HashSet<Option<String>>| {
        let mut roots = roots.into_iter();
        roots.next().flatten().filter(|root| roots.next().is_none() && is_known(root))
    };
    all.into_iter().filter_map(|(path, roots)| Some((path, only(roots)?))).collect()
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
            worktrees: BTreeMap::new(),
            lost: Lost::default(),
            has_holes: false,
            has_unknown: false,
            facts: Some(engine.settings.serve.cache.as_str())
                .filter(|folder| is_guarded && !policy.totals && !folder.is_empty())
                .and_then(|folder| Facts::open(folder, ctx)),
            families: Families::default(),
            barred: HashSet::new(),
            nameless: HashSet::new(),
            shows_hidden: false,
            members: HashMap::new(),
            more: HashMap::new(),
            names: HashMap::new(),
            mentioned: HashMap::new(),
            is_loud: cfg!(debug_assertions),
            excluded: 0,
            counts: BTreeMap::new(),
            looked: Mutex::default(),
        };
        gate.quiet.is_ruled = is_guarded;
        gate.quiet.db_cache = Some(Arc::default());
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
                gate.worktrees.append(&mut deleted_worktrees(
                    &*s.adapter,
                    &units,
                    &engine.settings.serve.worktrees,
                    &ctx,
                ));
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
            gate.aliases.push(Aliases::new(led));
            gate.jobs.extend(units.into_iter().map(|u| (i, u)));
        }
        gate.jobs.sort_by_key(|(_, u)| std::cmp::Reverse(u.size));
        Ok(gate)
    }

    /// Reads every conversation once, without tool text. What this learns, and
    /// the time it takes, say nothing about the request. `visit` gets each one
    /// that the policy allows and the list does not hide, with its source and file,
    /// except those that are not `wanted`, when they are in `facts`.
    pub fn survey<T: Send>(
        &mut self,
        hidden: bool,
        wanted: impl Fn(&Conversation, Option<i64>, Option<i64>) -> bool + Sync,
        new: impl Fn() -> T + Sync,
        visit: impl Fn(&Job, Conversation, Left, &mut T) + Sync,
    ) -> Result<Vec<T>, Failure> {
        self.shows_hidden = hidden;
        let ask = Ask { hidden, subagents: true, ..Ask::default() };
        let next = AtomicUsize::new(0);
        let results = Mutex::new((Vec::new(), std::mem::take(&mut self.lost), false, false));
        let more = Mutex::new(HashMap::new());
        let mentioned = Mutex::new(HashMap::<String, Vec<usize>>::new());
        // Nothing listens here: that is the work of `check`.
        let quiet = self.quiet.survey();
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
                        // An older state can tell another origin, folder or title.
                        let older = self.older[*source].get(&unit.path).into_iter().flatten();
                        for older in older.filter(|_| self.is_guarded) {
                            let files = ways_to(older.file(), &self.aliases[*source]);
                            sources::read(&**adapter, older, &ask, &quiet.one(), &mut |mut c| {
                                records.push(self.record(number, Some(older), &mut c, &files, true));
                            });
                        }
                        let facts = self.facts.as_ref().filter(|_| adapter.is_one_file() && unit.pack.is_none());
                        let known = facts.and_then(|f| f.get(adapter.id(), unit));
                        if let Some(known) =
                            known.filter(|all| !all.is_empty() && !all.iter().any(|(c, e, l)| wanted(c, *e, *l)))
                        {
                            records.extend(
                                known.into_iter().map(|(mut c, _, _)| self.record(number, None, &mut c, &files, true)),
                            );
                            continue;
                        }
                        let own_first = records.len();
                        let before = facts.and_then(|_| Before::new(&unit.path));
                        let mut learned = Vec::new();
                        sources::read(&**adapter, unit, &ask, &ctx, &mut |mut c| {
                            let (mut earliest, mut latest) = (None::<i64>, None::<i64>);
                            if facts.is_some() || !self.policy.totals {
                                for t in c.messages.iter().filter_map(|m| m.time) {
                                    earliest = Some(earliest.map_or(t, |e| e.min(t)));
                                    latest = Some(latest.map_or(t, |l| l.max(t)));
                                }
                            }
                            if facts.is_some() {
                                let messages = std::mem::take(&mut c.messages);
                                learned.push((c.clone(), earliest, latest));
                                c.messages = messages;
                            }
                            let is_wanted = self.policy.totals || c.gone || wanted(&c, earliest, latest);
                            let record = self.record(number, None, &mut c, &files, is_wanted);
                            let shown = is_wanted && record.left != Left::Nothing && !record.gone && !record.refused;
                            let left = record.left;
                            records.push(record);
                            if shown {
                                visit(job, c, left, &mut own);
                            }
                        });
                        if let Some(facts) = facts {
                            facts.put(adapter.id(), unit, before, learned, &ctx);
                        }
                        let mut read = ctx.files();
                        read.retain(|path| *path != unit.path);
                        if !read.is_empty() {
                            more.lock().unwrap_or_else(|e| e.into_inner()).insert(number, read);
                        }
                        // Only now everything in the file is known.
                        let mut missed = self.missed(&**adapter, unit, &ctx);
                        let named = ctx.named();
                        let is_silent = records.len() == own_first && named.is_empty() && !ctx.is_left_out();
                        if is_silent && missed == Lost::default() && !quiet.expired() && self.needs_account(job) {
                            // No reader may skip a file without a word, so a test ends here.
                            let what =
                                format!("{}: nothing says why {} was left out", adapter.id(), unit.path.display());
                            if self.is_loud {
                                panic!("{what}");
                            }
                            missed.unit = true;
                            missed.names.extend(adapter.owners(unit).into_iter().flatten());
                        }
                        let given: HashSet<&str> = records[own_first..].iter().map(|r| r.names[0].as_str()).collect();
                        let named = named.into_iter().map(|id| format!("{}:{id}", adapter.id()));
                        let named: Vec<_> = named.filter(|name| !given.contains(name.as_str())).collect();
                        if !named.is_empty() && !self.is_shared(job.0, &job.1) {
                            let mut mentioned = mentioned.lock().unwrap_or_else(|e| e.into_inner());
                            named.into_iter().for_each(|name| mentioned.entry(name).or_default().push(number));
                        }
                        if missed.unit && self.is_guarded {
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
        self.more = more.into_inner().unwrap_or_else(|e| e.into_inner());
        self.mentioned = mentioned.into_inner().unwrap_or_else(|e| e.into_inner());
        if let Some(facts) = self.facts.take() {
            facts.save();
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
        let mut pairs: Vec<_> = self.links.values().flatten().map(|l| [l.inner.clone(), l.outer.clone()]).collect();
        // A list of prompts, or a record that cannot be read, can also name one in another form.
        let told = records.iter().flat_map(|r| &r.names).chain(pairs.iter().flatten());
        pairs.extend(other_forms(told.chain(self.mentioned.keys()).chain(&lost.names)));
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
        for (name, family) in self.families.names() {
            self.names.entry(family).or_default().push(name.to_owned());
        }
        self.excluded = out.len() as u64;
        self.barred = barred.into_iter().map(str::to_owned).collect();
        self.nameless = records.iter().filter(|r| r.is_nobody && !r.gone).map(|r| r.names[0].clone()).collect();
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
        // An archive or a subagent that the caller may not ask for counts against
        // what came out of it, but not against the one that it came from.
        let below = mild.iter().filter_map(|name| children.get(name)).flatten().copied().collect();
        for (mut todo, goes_up) in [(todo, self.policy.hide_parents), (below, false)] {
            while let Some(name) = todo.pop() {
                if out.insert(name) {
                    todo.extend(leads.get(name).into_iter().chain(children.get(name)).flatten());
                    todo.extend(parents.get(name).into_iter().flatten().filter(|_| goes_up));
                }
            }
        }
        out
    }

    /// The folder of the project, for a folder in a deleted worktree.
    fn project(&self, folder: &str) -> Option<&String> {
        let folder = Path::new(folder);
        let is_plain = !folder.components().any(|c| c == Component::ParentDir);
        folder.ancestors().filter(|_| is_plain).find_map(|a| self.worktrees.get(a))
    }

    /// A deleted worktree is a part of its project, so the list judges both folders.
    fn add_projects(&self, c: &mut Conversation) {
        let projects: Vec<&String> = c.folders.iter().filter_map(|f| self.project(f)).collect();
        projects.into_iter().for_each(|p| c.add_folder(p));
    }

    /// What a rule about folders judges: a project in the place of its worktree.
    fn in_projects(&self, c: &Conversation) -> Conversation {
        let mut out = Conversation::new(&*c.source, &*c.id);
        out.archived = c.archived;
        out.lost_folder = c.lost_folder;
        c.folders.iter().for_each(|f| out.add_folder(self.project(f).unwrap_or(f)));
        out
    }

    /// Whether it breaks a rule about folders or logins by itself, and whether
    /// its login is not known.
    fn is_barred(&self, c: &Conversation, links: &[Link], files: &[PathBuf]) -> (bool, bool) {
        let told: Vec<&str> = links.iter().map(|l| l.login.as_str()).collect();
        let allowed = self.policy.logins.as_ref().map(|l| l.allows(c, files, &told));
        let is_lost = self.policy.strict
            && (c.sure_folders().is_empty() || !c.folders.iter().all(|f| is_known(f) || self.project(f).is_some()));
        (is_lost || allowed == Some(Some(false)), allowed == Some(None))
    }

    /// What the rules say about a conversation as far as the survey reads it.
    fn record(
        &self,
        job: usize,
        older: Option<&Unit>,
        c: &mut Conversation,
        files: &[PathBuf],
        check_text: bool,
    ) -> Record {
        let (source, unit) = &self.jobs[job];
        let unit = older.unwrap_or(unit);
        let known = self.links.get(&c.key()).map_or(&[][..], Vec::as_slice);
        c.archived |= unit.place == Place::Archive || known.iter().any(|l| l.archived && !l.deleted);
        let mut names = vec![c.key()];
        names.extend(c.aliases.iter().chain(&c.parent).chain(&c.family).cloned());
        let link = known.iter().rfind(|l| !l.deleted);
        self.add_projects(c);
        let judged = self.in_projects(c);
        let refused = self.policy.check(&judged).is_err() || !self.policy.admits(c, link);
        let is_mild = self.policy.check_folders(&judged).is_ok();
        let is_agent = c.subagent || link.is_some_and(|l| l.subagent);
        let mut origins: Vec<String> = c.parent.iter().chain(&c.family).cloned().collect();
        origins.extend(known.iter().map(|l| l.outer.clone()));
        let (is_barred, is_nobody) = self.is_barred(c, known, files);
        let titles: Vec<&str> = known.iter().filter_map(|l| l.title.as_deref()).collect();
        // Text that was asked for in addition waits for `check`, so that the
        // counts are the same for every request.
        let (hidden, seen) = std::mem::take(&mut c.messages).into_iter().partition(|m| m.hidden);
        c.messages = seen;
        let mut left =
            if check_text { self.list.as_ref().map_or(Left::All, |l| l.apply(c, &titles, files)) } else { Left::All };
        // Nobody sees which message it is, so it counts for the whole conversation.
        let is_packed = unit.pack.is_some() || sources::is_compressed(&unit.path);
        if left != Left::All && (older.is_some() || is_packed && c.gone) {
            left = Left::Nothing;
        }
        let messages =
            if self.policy.totals { c.messages.iter().filter(|m| !m.text.trim().is_empty()).count() as u64 } else { 0 };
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
            gone: c.gone || older.is_some(),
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
        let live = |links: &Vec<Link>| {
            let mut link = links.iter().rfind(|l| !l.deleted)?.clone();
            link.folder = link.folder.map(|f| self.project(&f).cloned().unwrap_or(f));
            Some((link.inner.clone(), link))
        };
        self.links.values().filter_map(live).collect()
    }

    /// False as well for a conversation that appeared after the survey.
    pub fn is_open(&self, key: &str) -> bool {
        self.families.open.contains(key)
    }

    pub fn family(&self, key: &str) -> Option<usize> {
        self.families.of(key)
    }

    /// Number of known member records in `family`, used to cap check batches so a
    /// giant family runs alone instead of holding up small ones.
    pub fn family_size(&self, family: usize) -> usize {
        self.members.get(&family).map_or(1, Vec::len)
    }

    /// Records every candidate family that may be checked in this request, so
    /// unindexed database tables can be scanned once for all of them.
    pub fn register_candidates(&self, families: &[usize]) {
        let Some(cache) = &self.quiet.db_cache else { return };
        let mut by_source: HashMap<String, HashSet<String>> = HashMap::new();
        for family in families {
            for (job, id) in self.members.get(family).into_iter().flatten() {
                let source = self.all[self.jobs[*job].0].adapter.id();
                by_source.entry(source.to_owned()).or_default().insert(id.clone());
            }
            for name in self.names.get(family).into_iter().flatten() {
                if let Some((source, id)) = name.split_once(':') {
                    by_source.entry(source.to_owned()).or_default().insert(id.to_owned());
                }
            }
        }
        for (source, ids) in by_source {
            cache.register_wanted(source, ids);
        }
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
        let mut shared: HashMap<&str, Vec<usize>> = HashMap::new();
        for (number, job) in self.jobs.iter().enumerate().filter(|(_, (source, unit))| self.is_shared(*source, unit)) {
            shared.entry(self.all[job.0].adapter.id()).or_default().push(number);
        }
        let mut work: Vec<(usize, usize, &str)> = Vec::new();
        for (at, family) in families.iter().enumerate() {
            let own = self.members.get(family).into_iter().flatten();
            work.extend(own.map(|(job, id)| (at, *job, id.as_str())));
            for name in self.names.get(family).into_iter().flatten() {
                let Some((source, id)) = name.split_once(':') else { continue };
                let jobs = shared.get(source).into_iter().chain(self.mentioned.get(name)).flatten();
                work.extend(jobs.filter(|job| !self.is_member(*family, **job, id)).map(|job| (at, *job, id)));
            }
        }
        work.sort_by_key(|(_, job, _)| std::cmp::Reverse(self.jobs[*job].1.size));
        let closed: Vec<Arc<AtomicBool>> = families.iter().map(|_| Arc::new(AtomicBool::new(false))).collect();
        let done: Vec<Mutex<Vec<T>>> = families.iter().map(|_| Mutex::default()).collect();
        let told = self.told(&work, &closed);
        let files: Vec<_> = families.iter().map(|family| self.files(*family)).collect();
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
                        let is_member = self.is_member(family, *job, id);
                        let mut older = self.older[*source].get(&unit.path).into_iter().flatten();
                        let is_clear = self.is_clear(
                            (family, &files[*at], &closed[*at]),
                            *source,
                            unit,
                            (id, is_member, told.get(job)),
                            Some(&mut |c, left| visit(&self.jobs[*job], c, left, &mut own)),
                        );
                        if is_clear
                            && older.all(|unit| {
                                self.is_clear(
                                    (family, &files[*at], &closed[*at]),
                                    *source,
                                    unit,
                                    (id, is_member, None),
                                    None,
                                )
                            })
                        {
                            done[*at].lock().unwrap_or_else(|e| e.into_inner()).push(own);
                        } else {
                            closed[*at].store(true, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        let done = done.into_iter().map(|d| d.into_inner().unwrap_or_else(|e| e.into_inner()));
        done.zip(closed).map(|(d, closed)| (!closed.load(Ordering::Relaxed)).then_some(d)).collect()
    }

    /// What the databases say about all the conversations in `work`, by job, where
    /// reading it at once is faster. It closes the families that it hides, and it
    /// stops when hardly any is left.
    fn told(&self, work: &[(usize, usize, &str)], closed: &[Arc<AtomicBool>]) -> HashMap<usize, (Ctx, Stamps)> {
        let mut jobs: HashMap<usize, HashMap<&str, Vec<usize>>> = HashMap::new();
        for (at, job, id) in work {
            jobs.entry(*job).or_default().entry(id).or_default().push(*at);
        }
        let mut told = HashMap::new();
        for (job, owners) in jobs {
            let ((source, unit), ctx) = (&self.jobs[job], self.quiet.one());
            let is_closed = |at: &usize| closed[*at].load(Ordering::Relaxed);
            let left = |part: &Ctx| {
                let hidden = part.surely_hidden();
                for at in hidden.iter().filter_map(|id| owners.get(id.as_str())).flatten() {
                    closed[*at].store(true, Ordering::Relaxed);
                }
                owners.values().filter(|families| !families.iter().all(is_closed)).count()
            };
            let ids = owners.keys().map(|id| (*id).to_owned()).collect();
            let before = db::stamps(&unit.path);
            if self.all[*source].adapter.hear_all(unit, &ids, &ctx, &left) {
                told.insert(job, (ctx, before));
            }
        }
        told
    }

    fn ask(&self, id: &str) -> Ask {
        Ask {
            // With `hidden_text = false`, the owner does not want it to count.
            hidden: self.shows_hidden || self.policy.strict || self.list.as_ref().is_none_or(|l| l.needs_hidden_text()),
            subagents: true,
            old_titles: self.list.as_ref().is_some_and(|l| l.needs_old_titles()),
            id: Some(id.to_owned()),
            ..Ask::default()
        }
    }

    /// Those of these checked families that a rule has another word in by now. A tool can
    /// write to its database while the families are checked, so a database that changed
    /// since is read once more, only for them.
    pub fn closed_since(&self, families: &HashSet<usize>) -> HashSet<usize> {
        let looked = self.looked.lock().unwrap_or_else(|e| e.into_inner());
        let mut again: HashMap<(usize, &Path), Vec<&Look>> = HashMap::new();
        for look in looked.iter().filter(|look| families.contains(&look.family)) {
            again.entry((look.source, &look.unit.path)).or_default().push(look);
        }
        let mut closed = HashSet::new();
        for ((source, path), looks) in again {
            let now = db::stamps(path);
            if looks.iter().all(|look| look.before == now) {
                continue;
            }
            let (adapter, unit) = (&self.all[source].adapter, &looks[0].unit);
            let mut ctx = self.quiet.one();
            // What it holds is from before the change.
            ctx.db_cache = None;
            let ids: HashSet<String> = looks.iter().map(|look| look.id.clone()).collect();
            if !adapter.hear_all(unit, &ids, &ctx, &|_| ids.len()) {
                for id in &ids {
                    let one = ctx.one();
                    sources::read(&**adapter, unit, &self.ask(id), &one, &mut |_| ());
                    ctx.absorb_as(&one, id);
                }
            }
            let missed = ctx.lost();
            let is_lost = |family: usize| {
                ctx.expired()
                    || missed.unit
                    || !missed.sources.is_empty()
                    || missed.names.iter().any(|name| self.families.of(name) == Some(family))
            };
            let is_closed = |look: &&&Look| ctx.heard(&look.id).is_more_than(&look.heard) || is_lost(look.family);
            closed.extend(looks.iter().filter(is_closed).map(|look| look.family));
        }
        closed
    }

    /// A database can have something about a conversation whose record is in another
    /// one or nowhere, so it is read for each family of its source. A file of one
    /// conversation speaks for itself alone.
    fn is_shared(&self, source: usize, unit: &Unit) -> bool {
        let adapter = &self.all[source].adapter;
        adapter.archive_files().is_none() && adapter.id_in_name(unit).is_none() && adapter.owners(unit).is_none()
    }

    /// Whether the survey must have learned something from this file: a conversation,
    /// the name of one, a problem or a reason why nothing comes out of it. All of
    /// these lead to a check. A file that gives none of them could hide a word.
    ///
    /// The limit: a file that gives one conversation and says nothing about another one
    /// in it passes. Only its adapter can know that, so an adapter for such files names
    /// the conversation of every record with [`Ctx::hear_about`] before it leaves one out.
    fn needs_account(&self, job: &Job) -> bool {
        self.is_guarded && !self.is_shared(job.0, &job.1)
    }

    /// Every file that is read when this family is checked.
    fn files(&self, family: usize) -> Arc<HashSet<PathBuf>> {
        let jobs = self.members.get(&family).into_iter().flatten().map(|(job, _)| *job);
        let read = |job: usize| self.more.get(&job).into_iter().flatten().chain([&self.jobs[job].1.path]);
        Arc::new(jobs.flat_map(read).cloned().collect())
    }

    /// Whether the survey saw a record of this conversation in this file.
    fn is_member(&self, family: usize, job: usize, id: &str) -> bool {
        self.members.get(&family).is_some_and(|own| own.iter().any(|(j, i)| *j == job && i == id))
    }

    /// True when the time limit ended a check.
    pub fn was_stopped(&self) -> bool {
        self.quiet.was_stopped()
    }

    /// Without `visit`, this is an older state. Its folders, its login and its origin
    /// then count as well, because the survey has not seen them.
    fn is_clear(
        &self,
        (family, files, cancel): (usize, &Arc<HashSet<PathBuf>>, &Arc<AtomicBool>),
        source: usize,
        unit: &Unit,
        (id, is_member, told): (&str, bool, Option<&(Ctx, Stamps)>),
        mut visit: Option<&mut dyn FnMut(Conversation, Left)>,
    ) -> bool {
        let adapter = &self.all[source].adapter;
        let mut ctx = self.quiet.one();
        let before = told.map_or_else(|| db::stamps(&unit.path), |(_, before)| *before);
        ctx.is_told = told.is_some();
        ctx.checked = files.clone();
        ctx.cancel = Some(cancel.clone());
        told.into_iter().for_each(|(told, _)| ctx.absorb(told, Some(id)));
        let ask = self.ask(id);
        let mut found = Vec::new();
        sources::read(&**adapter, unit, &ask, &ctx, &mut |c| {
            // The subagents in a pack have no other record.
            if c.id == id || unit.pack.is_some() && c.gone {
                found.push(c);
            }
        });
        if self.list.is_some() && self.is_shared(source, unit) {
            let heard = ctx.heard(id);
            let look = Look { family, source, unit: unit.clone(), id: id.to_owned(), before, heard };
            self.looked.lock().unwrap_or_else(|e| e.into_inner()).push(look);
        }
        let missed = ctx.lost();
        let is_ours = |name: &String| self.families.of(name) == Some(family);
        if ctx.is_cancelled()
            || ctx.expired()
            || missed.unit
            || !missed.sources.is_empty()
            || missed.names.iter().any(is_ours)
        {
            return false;
        }
        if found.is_empty() {
            // Its folder is not known. A record that the survey saw is gone now.
            let heard = ctx.heard_about(id);
            let mut nobody = Conversation::new(adapter.id(), id);
            let is_named = |l: &Arc<Exclusions>| l.hides(&[], &heard) || !l.mute(&mut nobody, &[], &heard);
            return !is_member && !self.list.as_ref().is_some_and(is_named);
        }
        let files = ways_to(unit.file(), &self.aliases[source]);
        for mut c in found {
            let heard = if c.id == id { ctx.heard(id) } else { ctx.heard_about(&c.id) };
            let known = self.links.get(&c.key()).map_or(&[][..], Vec::as_slice);
            c.archived |= unit.place == Place::Archive || known.iter().any(|l| l.archived && !l.deleted);
            let titles: Vec<&str> = known.iter().filter_map(|l| l.title.as_deref()).collect();
            self.add_projects(&mut c);
            let judged = self.in_projects(&c);
            let (is_barred, is_nobody) = self.is_barred(&c, known, &files);
            let is_agent = c.id != id;
            // What such an older state can hide is hidden already, except above a subagent.
            let is_settled = self.barred.contains(&c.key()) && !c.subagent && !known.iter().any(|l| l.subagent);
            let counts = if is_agent { self.policy.hide_parents } else { visit.is_none() && !is_settled };
            if counts
                && (is_barred
                    || is_nobody && !is_agent
                    || self.policy.check_folders(&judged).is_err()
                    || !c.parent.iter().chain(&c.family).all(is_ours))
            {
                return false;
            }
            // Its folder or its login can have gone or changed since the survey. What belongs
            // to it was judged by them.
            let key = c.key();
            let is_outside = self.policy.check_folders(&judged).is_err();
            if self.is_open(&key) && (is_barred || is_outside || is_nobody && !self.nameless.contains(&key)) {
                return false;
            }
            // Asked again, because it can have moved since the survey, and before a
            // rule takes the folder away.
            let is_open = self.is_open(&c.key())
                && self.policy.check(&judged).is_ok()
                && self.policy.admits(&c, known.iter().rfind(|l| !l.deleted))
                && !is_barred;
            let mut left = Left::All;
            if let Some(list) = &self.list {
                // A word in an older state or in a subagent that only the pack has
                // counts for the whole conversation, whatever the rule hides.
                let (is_aside, before) = (visit.is_none() || is_agent, c.messages.len());
                if list.hides(c.sure_folders(), &heard)
                    || !list.mute(&mut c, &titles, &heard)
                    || is_aside && c.messages.len() != before
                {
                    return false;
                }
                left = list.apply(&mut c, &titles, &files);
                if is_aside && left != Left::All {
                    return false;
                }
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

/// The names that differ only in how their accents are stored. They are one name.
fn other_forms<'a>(names: impl Iterator<Item = &'a String>) -> Vec<[String; 2]> {
    let mut first: HashMap<String, &String> = HashMap::new();
    let mut out = Vec::new();
    for name in names.filter(|n| !n.is_ascii()) {
        let one = *first.entry(name.nfc().collect()).or_insert(name);
        if one != name {
            out.push([one.clone(), name.clone()]);
        }
    }
    out
}

/// Where links lead to, with the places of these links.
struct Aliases {
    led: HashMap<PathBuf, Vec<PathBuf>>,
    /// The parts of the longest path in `led`.
    deepest: usize,
}

impl Aliases {
    fn new(led: HashMap<PathBuf, Vec<PathBuf>>) -> Self {
        let deepest = led.keys().map(|to| to.components().count()).max().unwrap_or(0);
        Self { led, deepest }
    }
}

/// Every path that leads to a file, with the links on the way.
fn ways_to(file: &Path, Aliases { led, deepest }: &Aliases) -> Vec<PathBuf> {
    let mut out = vec![file.to_owned()];
    let mut seen: HashSet<PathBuf> = out.iter().cloned().collect();
    let mut at = 0;
    // A loop of links ends, because each path is taken once. The limits are for
    // links that contain each other. No system opens a longer path.
    const LONGEST: usize = 4096;
    while at < out.len() && out.len() < 1000 {
        let path = out[at].clone();
        // A loop makes long paths, and no link leads to the long ones.
        let too_deep = path.components().count().saturating_sub(*deepest);
        for to in path.ancestors().skip(too_deep) {
            for from in led.get(to).into_iter().flatten() {
                let way = path.strip_prefix(to).ok().filter(|r| !r.as_os_str().is_empty());
                let way = way.map_or_else(|| from.clone(), |rest| from.join(rest));
                if way.as_os_str().len() <= LONGEST && seen.insert(way.clone()) {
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
    /// The same for names with accents, each in one form.
    composed: HashMap<String, usize>,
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
        let composed = of.iter().filter(|(name, _)| !name.is_ascii()).map(|(name, i)| (name.nfc().collect(), *i));
        Self { composed: composed.collect(), of, closed, open }
    }

    fn of(&self, name: &str) -> Option<usize> {
        let other = || self.composed.get(&name.nfc().collect::<String>()).filter(|_| !name.is_ascii());
        self.of.get(name).or_else(other).copied()
    }

    fn names(&self) -> impl Iterator<Item = (&str, usize)> {
        self.of.iter().map(|(name, family)| (name.as_str(), *family))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LoginOf, Serve};
    use crate::context::Env;

    /// The plain way to find them: every folder above every path.
    fn plain_ways_to(file: &Path, led: &HashMap<PathBuf, Vec<PathBuf>>) -> Vec<PathBuf> {
        let mut out = vec![file.to_owned()];
        let mut at = 0;
        while at < out.len() && out.len() < 1000 {
            let path = out[at].clone();
            for to in path.ancestors() {
                for from in led.get(to).into_iter().flatten() {
                    let rest = path.strip_prefix(to).unwrap();
                    let way = if rest.as_os_str().is_empty() { from.clone() } else { from.join(rest) };
                    if way.as_os_str().len() <= 4096 && !out.contains(&way) {
                        out.push(way);
                    }
                }
            }
            at += 1;
        }
        out
    }

    #[test]
    fn no_way_to_a_file_is_missed() {
        // Long names, so that a loop reaches the limit after a few rounds.
        let name = |first: &str| format!("{first}{}", "n".repeat(200));
        let [back, juniper] = ["back", "Juniper"].map(|n| format!("/s/p/{}", name(n)));
        let bay = format!("/s/{}", name("Bay"));
        let odd = format!("/s//p/{}/", name("odd"));
        let deep = format!("/s/{}/{}", name("a"), name("b"));
        // From, and where it leads to.
        let cases: [&[(&str, &str)]; 8] = [
            &[],
            &[("/link", "/s/p/a")],
            &[("/link", "/s"), ("/other", "/s/p"), ("/third", "/link/p")],
            &[(&back, "/s")],
            &[(&juniper, "/s"), (&bay, "/s/p")],
            &[(&odd, "/s"), ("/x/./y", "/s/p")],
            &[(&back, "/s"), (&deep, "/s/p"), (&bay, "/")],
            &[("/a", "/b"), ("/b", "/a"), ("/b", "/s")],
        ];
        for links in cases {
            let mut led: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
            links.iter().for_each(|(from, to)| led.entry(to.into()).or_default().push(from.into()));
            for file in ["/s/p/a", "/s/a", "/s/p/q/r/a", "/elsewhere/a", "/s//p/a"] {
                let want = plain_ways_to(Path::new(file), &led);
                assert_eq!(ways_to(Path::new(file), &Aliases::new(led.clone())), want, "{links:?} {file}");
            }
        }
    }

    /// A reader that skips one of its files and says nothing.
    struct Silent;

    impl Adapter for Silent {
        fn id(&self) -> &str {
            "claude"
        }
        fn label(&self) -> &str {
            "Silent"
        }
        fn default_roots(&self, _: &Env) -> Vec<PathBuf> {
            vec![]
        }
        fn files(&self) -> Vec<String> {
            vec![]
        }
        fn owners(&self, unit: &Unit) -> Option<Vec<String>> {
            let name = sources::stem(&unit.path);
            (!name.starts_with("lost")).then(|| vec![format!("claude:{}", name.trim_start_matches("old-"))])
        }
        fn read(&self, unit: &Unit, _: &Ask, _: &Ctx, sink: &mut dyn FnMut(Conversation)) {
            let name = sources::stem(&unit.path);
            if name.starts_with('s') {
                let mut c = Conversation::new("claude", name);
                c.add_folder("/usr");
                sink(c);
            }
        }
    }

    /// The file counts like one that cannot be read, without any help from the reader.
    #[test]
    fn a_file_that_a_reader_skips_without_a_word_hides_what_it_can_be_about() {
        let open = |file: Option<&str>, strict: bool, is_loud: bool| {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().canonicalize().unwrap();
            let folder = home.join(".claude/projects/p");
            std::fs::create_dir_all(&folder).unwrap();
            for name in ["s1", "s2"].into_iter().chain(file) {
                std::fs::write(folder.join(format!("{name}.jsonl")), "{}\n").unwrap();
            }
            let serve = Serve { strict, hide_parents: true, ..Serve::default() };
            let mut settings = Settings { serve, ..Settings::default() };
            settings.sources.insert("t3code".into(), crate::config::Source { enabled: false, ..Default::default() });
            let env = Env { home, ..Env::default() };
            let policy = Policy::new(&settings.serve, &env).unwrap();
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let mut gate = Gate::new(&engine, None).unwrap();
            let all = Arc::get_mut(&mut gate.all).unwrap();
            all.iter_mut().find(|s| s.adapter.id() == "claude").unwrap().adapter = Box::new(Silent);
            gate.is_loud = is_loud;
            gate.survey(false, |_, _, _| false, || (), |_, _, _, _| ()).map_err(|e| e.message)?;
            Ok::<_, String>(["claude:s1", "claude:s2"].map(|key| gate.is_open(key)))
        };
        for strict in [false, true] {
            assert_eq!(open(None, strict, true), Ok([true, true]));
            assert_eq!(open(Some("old-s1"), strict, false), Ok([false, true]), "it can be about one");
            let lost = open(Some("lost"), strict, false);
            assert!(lost.as_ref().map_or(strict, |open| *open == [false, false]), "it can be about any: {lost:?}");
        }
        let loud = std::panic::catch_unwind(|| open(Some("old-s1"), false, true));
        assert!(loud.is_err(), "a test names the file");
    }

    /// Something can change between the survey and the check. A conversation that was
    /// judged by its folder or its login then hides what came out of it.
    #[test]
    fn what_goes_after_the_survey_hides_the_family() {
        for what in ["nothing", "the folder", "the login"] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().canonicalize().unwrap();
            let (first, second) = (home.join("first"), home.join("second"));
            [&first, &second].iter().for_each(|f| std::fs::create_dir_all(f).unwrap());
            let sessions = home.join(".codex/sessions");
            std::fs::create_dir_all(&sessions).unwrap();
            let write = |id: &str, folder: &Path, more: &str| {
                let said = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"a lantern"}]}}"#;
                let folder = folder.display();
                let head = format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"{folder}"{more}}}}}"#);
                std::fs::write(
                    sessions.join(format!("rollout-2030-01-02T10-00-00-{id}.jsonl")),
                    format!("{head}\n{said}\n"),
                )
                .unwrap();
            };
            let (origin, fork) = ("00000000-0000-4000-8000-000000000001", "00000000-0000-4000-8000-000000000002");
            write(origin, &first, "");
            write(fork, &second, &format!(r#","forked_from_id":"{origin}""#));
            let mut settings = Settings::default();
            settings.search.threads = 1;
            settings.serve = Serve { strict: what != "the login", ..Serve::default() };
            settings.sources.insert("t3code".into(), crate::config::Source { enabled: false, ..Default::default() });
            if what == "the login" {
                let list = home.join("logins");
                // The first one gets its login from the place where it is.
                std::fs::create_dir_all(home.join("old")).unwrap();
                let file = format!("rollout-2030-01-02T10-00-00-{origin}.jsonl");
                std::fs::rename(sessions.join(&file), home.join("old").join(&file)).unwrap();
                std::os::unix::fs::symlink(home.join("old").join(&file), sessions.join(&file)).unwrap();
                std::fs::write(&list, format!("{fork} me\n{} me\n", home.join("old").display())).unwrap();
                settings.serve.logins = vec!["me".into()];
                settings.serve.login_of = LoginOf::File(list.display().to_string());
            }
            let env = Env { home: home.clone(), ..Env::default() };
            let policy = Policy::new(&settings.serve, &env).unwrap();
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let mut gate = Gate::new(&engine, None).unwrap();
            gate.survey(false, |_, _, _| false, || (), |_, _, _, _| ()).unwrap();
            let key = format!("codex:{fork}");
            assert!(gate.is_open(&key), "{what}");
            match what {
                "the folder" => std::fs::remove_dir(&first).unwrap(),
                "the login" => gate.aliases.iter_mut().for_each(|a| a.led.clear()),
                _ => {}
            }
            if what == "the login" {
                for (_, unit) in &mut gate.jobs {
                    // As if it had moved to a place that the list does not name.
                    if unit.path.starts_with(home.join("old")) {
                        let to = home.join(unit.path.file_name().unwrap());
                        std::fs::rename(&unit.path, &to).unwrap();
                        unit.path = to;
                    }
                }
            }
            let family = gate.family(&key).unwrap();
            let got = gate.check(&[family], || 0, |_, _, _, n| *n += 1);
            assert_eq!(got[0].is_some(), what == "nothing", "{what}");
        }
    }

    /// The folder of a subagent can change between the survey and the check. Its parent
    /// was judged by it.
    #[test]
    fn a_subagent_that_moves_after_the_survey_hides_its_parent() {
        for (to, hide_parents) in [("first", true), ("second", true), ("second", false)] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().canonicalize().unwrap();
            ["first", "second", ".claude/projects/p/s1/subagents"]
                .iter()
                .for_each(|f| std::fs::create_dir_all(home.join(f)).unwrap());
            let write = |file: &str, more: &str, folder: &str| {
                let cwd = home.join(folder).display().to_string();
                let line = format!(
                    r#"{{"type":"user","sessionId":"s1","cwd":"{cwd}"{more},"timestamp":"2030-01-02T10:00:00.000Z","message":{{"role":"user","content":"a lantern"}}}}"#
                );
                std::fs::write(home.join(".claude/projects/p").join(file), line + "\n").unwrap();
            };
            let agent = |folder| write("s1/subagents/agent-a.jsonl", r#","agentId":"a","isSidechain":true"#, folder);
            write("s1.jsonl", "", "first");
            agent("first");
            let mut settings = Settings::default();
            settings.search.threads = 1;
            settings.serve =
                Serve { only_under: vec![home.join("first").display().to_string()], hide_parents, ..Serve::default() };
            // A guard, so that the check happens at all.
            settings.serve.strict = true;
            settings.sources.insert("t3code".into(), crate::config::Source { enabled: false, ..Default::default() });
            let env = Env { home: home.clone(), ..Env::default() };
            let policy = Policy::new(&settings.serve, &env).unwrap();
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let mut gate = Gate::new(&engine, None).unwrap();
            gate.survey(false, |_, _, _| false, || (), |_, _, _, _| ()).unwrap();
            assert!(gate.is_open("claude:s1") && gate.is_open("claude:agent-a"));
            agent(to);
            let family = gate.family("claude:s1").unwrap();
            let got = gate.check(&[family], || 0, |_, _, _, n| *n += 1);
            assert_eq!(got[0].is_some(), to == "first", "{to}, hide_parents {hide_parents}: {got:?}");
        }
    }

    /// T3 Code can write a blocked word into any table while families are checked.
    #[test]
    fn a_word_that_a_database_gets_after_the_check_closes_the_family() {
        for (id, text, want) in
            [("t1", "for Juniper Bay", true), ("t1", "for nobody", false), ("t2", "for Juniper Bay", false)]
        {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().canonicalize().unwrap();
            std::fs::create_dir_all(home.join(".t3/userdata")).unwrap();
            let db = rusqlite::Connection::open(home.join(".t3/userdata/statev2.sqlite")).unwrap();
            db.execute_batch(
                r#"pragma journal_mode = wal;
                create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
                create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                create table projection_projects(project_id text, workspace_root text);
                create table notes(thread_id text, said text);
                insert into projection_projects values('p1', '/w/shop');
                insert into orchestration_v2_projection_threads values('t1', 'p1', 'One', null, null, '{}'), ('t2', 'p1', 'Two', null, null, '{}');
                insert into orchestration_v2_projection_messages values
                ('m1', 't1', 'user', '2030-01-02T10:00:00.000Z', '{"text":"a lantern"}'),
                ('m2', 't2', 'user', '2030-01-02T10:00:00.000Z', '{"text":"a lantern"}');"#,
            )
            .unwrap();
            let list = home.join("list.toml");
            std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();
            let serve = Serve { exclude_file: list.display().to_string(), ..Serve::default() };
            let settings = Settings { serve, ..Settings::default() };
            let env = Env { home, ..Env::default() };
            let policy = Policy::new(&settings.serve, &env).unwrap();
            let ctx = Ctx::new(env, None);
            let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
            let mut gate = Gate::new(&engine, None).unwrap();
            gate.survey(false, |_, _, _| false, || (), |_, _, _, _| ()).unwrap();
            let family = gate.family("t3code:t1").unwrap();
            let got = gate.check(&[family], || 0, |_, _, _, n| *n += 1);
            assert!(got[0].is_some());
            assert!(gate.closed_since(&HashSet::from([family])).is_empty());
            db.execute("insert into notes values(?1, ?2)", [id, text]).unwrap();
            assert_eq!(gate.closed_since(&HashSet::from([family])).contains(&family), want, "{id} {text}");
        }
    }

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
