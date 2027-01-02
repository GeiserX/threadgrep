//! Decides which conversations a restricted caller of `serve` may see.
//!
//! This takes two steps. [`Gate::survey`] reads the messages of every store
//! once and learns which conversations belong together, whatever the request asks
//! for. [`Gate::check`] then reads everything that is stored about a few of them:
//! those that would be returned, with all that belongs to them.

use crate::config::Settings;
use crate::context::{Ctx, Lost};
use crate::copies::{ids_inside, lost_whole, without_message};
use crate::db::{InodeKey, file_key};
use crate::engine::{Engine, Job};
use crate::exclude::{Exclusions, Helper, Left, Spare};
use crate::facts::{Before, Facts};
use crate::lines;
use crate::model::{Conversation, Message};
use crate::policy::Policy;
use crate::protocol::{Code, Failure};
use crate::sources::{self, Adapter, Ask, Configured, Link, Named, Names, Place, Unit, alike, all_alike};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use unicode_normalization::UnicodeNormalization;

/// Fresh conversations and live link metadata read from one single-transaction
/// check of a family per database.
pub type FreshFamily = (Vec<(Job, Conversation, Left)>, HashMap<String, Link>);

/// What one record said before the last check looked at anything that decides about it.
#[derive(Default)]
struct Early {
    titles: HashSet<String>,
    folders: HashSet<String>,
    /// How often it had each message, by a hash of all that is shown of it except its name.
    /// A tool that writes its file anew can move the lines, and with them the names.
    messages: HashMap<u64, usize>,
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
    /// It hides every copy of the conversation in this tool.
    bars: bool,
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
    spare: Arc<Spare>,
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
    /// Where each file with such links stands in the order in which they were found. When two
    /// of them know the same session, the last one counts.
    order: HashMap<PathBuf, usize>,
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
    /// The databases that can speak for more than one conversation, each with its source and
    /// the file that it was at the start. Some tools have one more, which no source lists.
    databases: Vec<(Option<usize>, PathBuf, Option<InodeKey>)>,
    /// Families that did not pass, and one of their databases could not be read.
    unread: Mutex<HashSet<usize>>,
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
        // Asked once: it depends on how many files are open just then.
        let threads = engine.threads();
        let mut gate = Self {
            policy,
            threads,
            spare: Arc::new(Spare::new(threads)),
            quiet: ctx.quiet(list.clone().filter(|l| l.needs_hidden_text())),
            list,
            is_guarded,
            all: Arc::new(all),
            jobs: vec![],
            older: vec![],
            links: HashMap::new(),
            order: HashMap::new(),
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
            databases: vec![],
            unread: Mutex::default(),
        };
        gate.quiet.set_ruled(is_guarded);
        gate.quiet.gives_copies = policy.judges_copies();
        gate.quiet.db_cache = Some(Arc::default());
        crate::db::wait_with(&gate.quiet);
        crate::handles::clear_fd_exhausted();
        for (i, s) in gate.all.iter().enumerate() {
            let ctx = gate.quiet.one();
            let mut seen = HashSet::new();
            let mut units = s.units(&ctx, &mut seen);
            if policy.archive() || is_guarded || policy.judges_copies() {
                for a in engine.settings.archives.iter().filter(|a| a.host.is_none() && a.source == s.adapter.id()) {
                    units.extend(s.archive(&ctx.env.expand(&a.path), &a.files, &ctx, &mut seen));
                }
            }
            let walked = ctx.lost().own;
            if s.adapter.drives_others() {
                for unit in &units {
                    gate.order.insert(unit.path.clone(), gate.order.len());
                }
                for link in units.iter().flat_map(|u| s.adapter.links(u, &ctx)) {
                    gate.links.entry(link.inner.clone()).or_default().push(link);
                }
                let is_unknown = ctx.copy_warnings().keys().any(|(_, message)| message == crate::engine::UNKNOWN_LINKS);
                engine.ctx.note(s.adapter.id(), crate::engine::UNKNOWN_LINKS, None, is_unknown.into());
                gate.worktrees.append(&mut deleted_worktrees(
                    &*s.adapter,
                    &units,
                    &engine.settings.serve.worktrees,
                    &ctx,
                ));
            }
            gate.older.push(sources::take_older(s, &mut units, &ctx));
            let mut missed = ctx.lost();
            if !is_guarded {
                // A folder rule needs no link, so a damaged one hides nothing.
                missed.names = walked;
            }
            gate.has_holes |= missed != Lost::default();
            gate.has_unknown |= missed.unit || !missed.absent.is_empty();
            // A damaged link that names no session.
            gate.has_unknown |= s.adapter.drives_others() && !missed.sources.is_empty();
            if missed.unit {
                if s.adapter.drives_others() && is_guarded {
                    if crate::handles::take_fd_exhausted() || ctx.take_fd_real() {
                        return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
                    }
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
            if ctx.take_fd_real() {
                gate.quiet.mark_fd_real();
            }
        }
        if crate::handles::take_fd_exhausted() || gate.quiet.take_fd_real() {
            return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
        }
        gate.jobs.sort_by_key(|(_, u)| std::cmp::Reverse(u.size));
        let shared = gate.jobs.iter().filter(|(source, unit)| gate.is_shared(*source, unit));
        gate.databases = shared.map(|(i, u)| (Some(*i), u.path.clone(), file_key(&u.path))).collect();
        Ok(gate)
    }

    /// For `show`: an archive that is not searched is read only for the copies of what the
    /// caller asks for. The name of the file tells them.
    pub fn leave_other_copies(&mut self, asked: &str) -> Result<(), Failure> {
        if self.is_guarded || self.policy.archive() {
            return Ok(());
        }
        let (all, quiet, asked) = (&self.all, &self.quiet, alike(asked));
        self.jobs.retain(|(i, unit)| {
            let id = all[*i].adapter.id_in_name(unit).filter(|_| unit.place == Place::Archive);
            id.is_none_or(|id| asked.contains(&alike(&id)))
                // A pack also has the subagents of its session.
                || unit.pack.is_some() && asked.contains(":agent-")
                || ids_inside(&all[*i], unit, quiet).is_none_or(|ids| ids.iter().any(|id| asked.contains(&alike(id))))
        });
        if crate::handles::take_fd_exhausted() || quiet.take_fd_real() {
            return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
        }
        Ok(())
    }

    /// Reads every conversation once, without tool text. What this learns, and
    /// the time it takes, say nothing about the request. `visit` gets each one
    /// that the policy allows and the list does not hide, with its source and file,
    /// except those that are not `wanted`, when they are in `facts`. `wanted` also gets the
    /// number of the job. It can get something twice, when the job is read once more.
    pub fn survey<T: Send>(
        &mut self,
        hidden: bool,
        wanted: impl Fn(usize, &Conversation, Option<i64>, Option<i64>) -> bool + Sync,
        new: impl Fn() -> T + Sync,
        visit: impl Fn(&Job, Conversation, Left, &mut T) + Sync,
    ) -> Result<Vec<T>, Failure> {
        self.shows_hidden = hidden;
        let ask = Ask { hidden, subagents: true, ..Ask::default() };
        let next = AtomicUsize::new(0);
        let results = Mutex::new((Vec::new(), std::mem::take(&mut self.lost), false, false));
        let more = Mutex::new(HashMap::new());
        let mentioned = Mutex::new(HashMap::<String, Vec<usize>>::new());
        // Copies that nobody can judge, by what their paths tell.
        let silent = Mutex::new(Vec::new());
        let look_silent = |unit: &Unit, part: &Ctx, given: &HashSet<String>, source: usize| {
            let named = self.policy.judges_copies().then(|| without_message(&self.all[source], unit, part, given));
            named.flatten().map(|named| (self.all[source].adapter.id().to_owned(), named))
        };
        // Nothing listens here: that is the work of `check`.
        let quiet = self.quiet.survey();
        let retry_jobs: Mutex<Vec<usize>> = Mutex::default();
        let run_job = |number: usize, solo: bool, own: &mut T, records: &mut Vec<Record>| -> bool {
            let job = &self.jobs[number];
            crate::handles::clear_fd_exhausted();
            let ctx = quiet.one();
            let (source, unit) = job;
            let adapter = &self.all[*source].adapter;
            let files = ways_to(unit.file(), &self.aliases[*source]);
            let first = records.len();
            // An older state can tell another origin, folder or title.
            let older = self.older[*source].get(&unit.path).into_iter().flatten();
            // What a refused file seems to say of a copy must go with its records.
            let (mut unheard, mut unnamed) = (Vec::new(), Vec::new());
            for older in older.filter(|_| self.is_guarded || self.policy.judges_copies()) {
                let files = ways_to(older.file(), &self.aliases[*source]);
                let older_ctx = quiet.one();
                let mut given = HashSet::new();
                sources::read(&**adapter, older, &ask, &older_ctx, &mut |mut c| {
                    given.extend((!c.messages.is_empty()).then(|| c.key()));
                    records.push(self.record(number, Some(older), &mut c, &files, true));
                });
                unheard.extend(look_silent(older, &older_ctx, &given, *source));
                unnamed.extend(lost_whole(&self.all[*source], &older_ctx, &given));
                let (real, retry) = older_ctx.take_fd_flags();
                if real {
                    ctx.mark_fd_real();
                } else if retry {
                    ctx.mark_fd_retry();
                }
            }
            let hit = if solo {
                crate::handles::take_fd_exhausted() || ctx.take_fd_real()
            } else {
                crate::handles::take_fd_retry() || ctx.take_fd_retry()
            };
            if hit {
                records.truncate(first);
                return false;
            }
            let facts = self.facts.as_ref().filter(|_| adapter.is_one_file() && unit.pack.is_none());
            // Without a time, nobody knows whether it has a message at all.
            let has_no_time = |all: &[(Conversation, Option<i64>, Option<i64>)]| {
                self.policy.judges_copies() && all.iter().all(|(_, earliest, _)| earliest.is_none())
            };
            let publish = |unheard: Vec<(String, Named)>, unnamed: Vec<String>| {
                silent.lock().unwrap_or_else(|e| e.into_inner()).extend(unheard);
                if !unnamed.is_empty() {
                    results.lock().unwrap_or_else(|e| e.into_inner()).1.names.extend(unnamed);
                }
            };
            let known = facts.and_then(|f| f.get(adapter.id(), unit));
            if let Some(known) = known.filter(|all| {
                !all.is_empty() && !has_no_time(all) && !all.iter().any(|(c, e, l)| wanted(number, c, *e, *l))
            }) {
                records.extend(known.into_iter().map(|(mut c, _, _)| self.record(number, None, &mut c, &files, true)));
                publish(unheard, unnamed);
                return true;
            }
            let own_first = records.len();
            let before = facts.and_then(|_| Before::new(&unit.path));
            #[cfg(test)]
            crate::index::tests::meanwhile("facts", &unit.path);
            let mut learned = Vec::new();
            let mut staged: Vec<(Conversation, Left)> = Vec::new();
            let mut whole = HashSet::new();
            sources::read(&**adapter, unit, &ask, &ctx, &mut |mut c| {
                whole.extend((!c.messages.is_empty()).then(|| c.key()));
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
                let want = wanted(number, &c, earliest, latest);
                let is_wanted = self.policy.totals || c.gone || want;
                let record = self.record(number, None, &mut c, &files, is_wanted);
                let shown = is_wanted && record.left != Left::Nothing && !record.gone && !record.refused;
                let left = record.left;
                records.push(record);
                if shown {
                    staged.push((c, left));
                }
            });
            unheard.extend(look_silent(unit, &ctx, &whole, *source));
            let hit = if solo {
                crate::handles::take_fd_exhausted() || ctx.take_fd_real()
            } else {
                crate::handles::take_fd_retry() || ctx.take_fd_retry()
            };
            if hit {
                records.truncate(first);
                return false;
            }
            publish(unheard, unnamed);
            for (c, left) in staged {
                visit(job, c, left, own);
            }
            #[cfg(test)]
            crate::index::tests::meanwhile("put", &unit.path);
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
            if !self.is_guarded {
                // Only a copy that nobody could read counts, and not a damaged line.
                missed.names = lost_whole(&self.all[*source], &ctx, &whole).into_iter().collect();
            }
            let named = ctx.named();
            let is_silent = records.len() == own_first && named.is_empty() && !ctx.is_left_out();
            if is_silent && missed == Lost::default() && !quiet.expired() && self.needs_account(job) {
                // No reader may skip a file without a word, so a test ends here.
                let what = format!("{}: nothing says why {} was left out", adapter.id(), unit.path.display());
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
            true
        };
        std::thread::scope(|scope| {
            for _ in 0..self.threads.min(self.jobs.len()).max(1) {
                scope.spawn(|| {
                    crate::db::wait_with(&quiet);
                    let mut own = new();
                    let mut records = Vec::new();
                    loop {
                        let number = next.fetch_add(1, Ordering::Relaxed);
                        if number >= self.jobs.len() || quiet.expired() {
                            break;
                        }
                        if !run_job(number, false, &mut own, &mut records) {
                            retry_jobs.lock().unwrap_or_else(|e| e.into_inner()).push(number);
                        }
                    }
                    let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
                    results.0.push((records, own));
                });
            }
        });
        let retry_jobs = retry_jobs.into_inner().unwrap_or_else(|e| e.into_inner());
        if !retry_jobs.is_empty() && !quiet.expired() {
            crate::handles::drain_waiting();
            let mut own = new();
            let mut records = Vec::new();
            for number in retry_jobs {
                if quiet.expired() {
                    break;
                }
                if !run_job(number, true, &mut own, &mut records) {
                    return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
                }
            }
            results.lock().unwrap_or_else(|e| e.into_inner()).0.push((records, own));
        }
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
        for path in self.quiet.seen_below(Path::new("/")) {
            if !self.databases.iter().any(|(_, known, _)| *known == path) {
                self.databases.push((None, path.clone(), file_key(&path)));
            }
        }
        // The survey has said what one means that nobody can read, and it is no database at all
        // when it is a folder or has only the name of one. A lock and a new file are different.
        for (source, path, file) in std::mem::take(&mut self.databases) {
            let Some(read) = self.read_a_little(&path) else {
                return Err(Failure::new(Code::Broken, crate::handles::TOO_MANY_OPEN_FILES));
            };
            if read.map_or_else(|why| why == crate::db::IS_LOCKED, |()| true) || file_key(&path) != file {
                self.databases.push((source, path, file));
            }
        }
        let (parts, lost, holes, has_unknown) = results.into_inner().unwrap_or_else(|e| e.into_inner());
        let (records, own): (Vec<Vec<Record>>, Vec<T>) = parts.into_iter().unzip();
        let silent = silent.into_inner().unwrap_or_else(|e| e.into_inner());
        self.settle(records.into_iter().flatten().collect(), lost, &silent, holes, has_unknown)?;
        Ok(own)
    }

    fn settle(
        &mut self,
        records: Vec<Record>,
        mut lost: Lost,
        silent: &[(String, Named)],
        holes: bool,
        has_unknown: bool,
    ) -> Result<(), Failure> {
        let given: HashSet<String> = records.iter().map(|r| r.names[0].clone()).collect();
        let table = Names::new(&given);
        let named = |(source, named): &(String, Named)| named.of(source, &table);
        lost.names.extend(lost.like.iter().flat_map(named).collect::<Vec<_>>());
        let silent: HashSet<String> = silent.iter().flat_map(named).collect();
        // An archived copy does not count for being archived, and every other rule does.
        let copies = records.iter().filter(|r| r.bars).map(|r| r.names[0].as_str());
        let copies = copies.chain(silent.iter().map(String::as_str));
        if !self.is_guarded {
            // Folders are recorded in the conversation, so nothing else counts.
            self.families = Families::new(&records, &[], &Lost::default());
            if self.policy.judges_copies() {
                let barred = copies.chain(lost.names.iter().map(String::as_str));
                let barred: HashSet<&String> = all_alike(given.iter(), barred).collect();
                self.families.open.retain(|name| !barred.contains(name));
            }
            return Ok(());
        }
        if lost.unit {
            return Err(unknown());
        }
        // Only these rules let a conversation hide the one that started it.
        if self.policy.exclusions().is_some() || self.policy.hide_parents {
            self.has_unknown |= !lost.kin.is_empty();
            lost.sources.append(&mut lost.kin);
        }
        self.has_unknown |= has_unknown;
        self.has_holes |= holes;
        let mut pairs: Vec<_> = self.links.values().flatten().map(|l| [l.inner.clone(), l.outer.clone()]).collect();
        // A list of prompts, or a record that cannot be read, can also name one in another form.
        let told = records.iter().flat_map(|r| &r.names).chain(pairs.iter().flatten());
        pairs.extend(other_forms(told.chain(self.mentioned.keys()).chain(&lost.names)));
        self.families = Families::new(&records, &pairs, &lost);
        self.lost = lost;
        let mut barred = self.barred(&records, &pairs);
        barred.extend(all_alike(given.iter(), copies).map(String::as_str));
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
            // It can be in the folder of one session and name another one.
            let origins = r.origins.iter().filter(|_| r.is_subagent);
            r.parent.iter().chain(origins).for_each(|p| parents.entry(name).or_default().push(p));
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
        let bars = !is_mild || self.policy.is_doubtful(c, link);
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
            bars,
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

    /// What the rules leave of a conversation that was not `wanted` in the survey, as the
    /// survey would have said it.
    pub fn judge(&self, job: usize, c: &mut Conversation) -> Left {
        let (source, unit) = &self.jobs[job];
        let record = self.record(job, None, c, &ways_to(unit.file(), &self.aliases[*source]), true);
        if record.gone || record.refused { Left::Nothing } else { record.left }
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
            link.not_typed = sources::all_not_typed(links);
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

    /// Groups all `(job, id)` work for `families` by `(family_idx, job)`,
    /// deduplicating ids per job so each database job checks and reads an entire
    /// family in one single transaction.
    fn family_work<'b>(&'b self, families: &[usize]) -> Vec<(usize, usize, Vec<&'b str>)> {
        let mut shared: HashMap<&str, Vec<usize>> = HashMap::new();
        for (number, job) in self.jobs.iter().enumerate().filter(|(_, (source, unit))| self.is_shared(*source, unit)) {
            shared.entry(self.all[job.0].adapter.id()).or_default().push(number);
        }
        let mut by_job: BTreeMap<(usize, usize), Vec<&'b str>> = BTreeMap::new();
        let mut add = |at: usize, job: usize, id: &'b str| {
            let list = by_job.entry((at, job)).or_default();
            if !list.contains(&id) {
                list.push(id);
            }
        };
        for (at, family) in families.iter().enumerate() {
            for (job, id) in self.members.get(family).into_iter().flatten() {
                add(at, *job, id.as_str());
            }
            for name in self.names.get(family).into_iter().flatten() {
                let Some((source, id)) = name.split_once(':') else { continue };
                let jobs = shared.get(source).into_iter().chain(self.mentioned.get(name)).flatten();
                for job in jobs.filter(|job| !self.is_member(*family, **job, id)) {
                    add(at, *job, id);
                }
            }
        }
        let mut grouped: Vec<(usize, usize, Vec<&str>)> =
            by_job.into_iter().map(|((at, job), ids)| (at, job, ids)).collect();
        grouped.sort_by_key(|(_, job, _)| std::cmp::Reverse(self.jobs[*job].1.size));
        grouped
    }

    /// The places of the threads for so many checks, one for each. The others can help.
    pub fn places(&self, checks: usize) -> Vec<Helper<'_>> {
        (0..self.threads.min(checks).max(1)).map(|_| self.spare.work()).collect()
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
        let grouped = self.family_work(families);
        let mut grouped_by_family: HashMap<usize, Vec<(usize, Vec<&str>)>> = HashMap::new();
        for &(at, job, ref ids) in &grouped {
            grouped_by_family.entry(at).or_default().push((job, ids.clone()));
        }
        let flat: Vec<(usize, usize, &str)> =
            grouped.iter().flat_map(|(at, job, ids)| ids.iter().map(move |id| (*at, *job, *id))).collect();
        let closed: Vec<Arc<AtomicBool>> = families.iter().map(|_| Arc::new(AtomicBool::new(false))).collect();
        let done: Vec<Mutex<Vec<T>>> = families.iter().map(|_| Mutex::default()).collect();
        let retry_families: Mutex<HashSet<usize>> = Mutex::default();
        crate::handles::clear_fd_exhausted();
        let _ = self.quiet.take_fd_retry();
        let told = self.told(families, &flat, &closed);
        let told_fd_hit = crate::handles::take_fd_retry() || self.quiet.take_fd_retry();
        if told_fd_hit {
            let mut rf = retry_families.lock().unwrap_or_else(|e| e.into_inner());
            rf.extend(0..families.len());
        }
        let files: Vec<_> = families.iter().map(|family| self.files(*family)).collect();
        if !told_fd_hit {
            let next = AtomicUsize::new(0);
            let places = self.places(grouped.len());
            std::thread::scope(|scope| {
                for place in places {
                    scope.spawn(|| {
                        crate::db::wait_with(&self.quiet);
                        let _place = place;
                        while let Some((at, job, ids)) = grouped.get(next.fetch_add(1, Ordering::Relaxed)) {
                            if closed[*at].load(Ordering::Relaxed) {
                                continue;
                            }
                            crate::handles::clear_fd_exhausted();
                            let mut own = new();
                            let family = families[*at];
                            let is_clear = self.check_job_members(
                                (family, &files[*at], &closed[*at]),
                                *job,
                                ids,
                                told.get(job),
                                None,
                                Some(&mut |c, left, is_shown| {
                                    if is_shown {
                                        visit(&self.jobs[*job], c, left, &mut own);
                                    }
                                }),
                                None,
                            );
                            if crate::handles::take_fd_retry() {
                                retry_families.lock().unwrap_or_else(|e| e.into_inner()).insert(*at);
                                closed[*at].store(true, Ordering::Relaxed);
                            } else if is_clear {
                                done[*at].lock().unwrap_or_else(|e| e.into_inner()).push(own);
                            } else {
                                closed[*at].store(true, Ordering::Relaxed);
                            }
                        }
                    });
                }
            });
        }
        let mut to_retry: Vec<usize> =
            retry_families.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().collect();
        to_retry.sort_unstable();
        if !to_retry.is_empty() {
            let _place = self.places(1);
            crate::handles::drain_waiting();
            for at in to_retry {
                done[at].lock().unwrap_or_else(|e| e.into_inner()).clear();
                closed[at].store(false, Ordering::Relaxed);
                let family = families[at];
                let Some(jobs_for_fam) = grouped_by_family.get(&at) else { continue };
                for (job, ids) in jobs_for_fam {
                    if closed[at].load(Ordering::Relaxed) {
                        break;
                    }
                    crate::handles::clear_fd_exhausted();
                    let mut own = new();
                    let is_clear = self.check_job_members(
                        (family, &files[at], &closed[at]),
                        *job,
                        ids,
                        None,
                        None,
                        Some(&mut |c, left, is_shown| {
                            if is_shown {
                                visit(&self.jobs[*job], c, left, &mut own);
                            }
                        }),
                        None,
                    );
                    if crate::handles::take_fd_exhausted() {
                        self.quiet.mark_fd_exhausted();
                        closed[at].store(true, Ordering::Relaxed);
                        break;
                    } else if is_clear {
                        done[at].lock().unwrap_or_else(|e| e.into_inner()).push(own);
                    } else {
                        closed[at].store(true, Ordering::Relaxed);
                    }
                }
                if self.was_fd_exhausted() {
                    break;
                }
            }
        }
        for (family, _) in families.iter().zip(&closed).filter(|(_, closed)| !closed.load(Ordering::Relaxed)) {
            self.unread().remove(family);
        }
        let done = done.into_iter().map(|d| d.into_inner().unwrap_or_else(|e| e.into_inner()));
        done.zip(closed).map(|(d, closed)| (!closed.load(Ordering::Relaxed)).then_some(d)).collect()
    }

    /// What the databases say about all the conversations in `work`, by job, where
    /// reading it at once is faster. It closes the families that it hides, and it
    /// stops when hardly any is left.
    fn told(
        &self,
        families: &[usize],
        work: &[(usize, usize, &str)],
        closed: &[Arc<AtomicBool>],
    ) -> HashMap<usize, Ctx> {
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
            let is_told = self.all[*source].adapter.hear_all(unit, &ids, &ctx, &left);
            if ctx.was_unread() {
                self.unread().extend(owners.values().flatten().map(|at| families[*at]));
            }
            if ctx.fd_flags().1 {
                self.quiet.absorb_fd_flags(&ctx);
            } else if is_told {
                told.insert(job, ctx);
            }
        }
        told
    }

    /// Re-checks every member of `family`, grouped by database, with `told = None`
    /// so every database checks all members of the family and reads all shown
    /// conversations and fresh link metadata in ONE single transaction.
    ///
    /// Several files and databases cannot be read at one moment, so every text is read first
    /// ([`Self::early`]), and then everything once more. Only a text that is in both readings
    /// is shown. This makes the transaction of the first T3 Code database a moment at which
    /// all of it was true:
    /// - A text of another file or database was there before this moment and after it. A rule
    ///   that came before the text is seen at this moment or in the reading after it.
    /// - A text of T3 Code is from this moment. The others passed the rules earlier in the
    ///   request, and pass them again after it.
    ///
    /// Every family that is shown comes here, also one with a single job, whatever its reader is:
    /// the title can be in another file than the text, and a large file that is written anew can
    /// be read half old and half new.
    ///
    /// No file times are needed. The limit is a record that changes twice within a request.
    ///
    /// Returns `None` if any job fails the check, if a previously-live link's
    /// outer thread disappeared or was deleted, or if the deadline passes.
    ///
    /// The thread that calls it has its place already: see [`Self::places`].
    pub fn check_family_fresh(&self, family: usize, _place: &Helper) -> Option<FreshFamily> {
        crate::db::wait_with(&self.quiet);
        let grouped = self.family_work(&[family]);
        let files = self.files(family);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut drivers = Vec::new();
        let mut others = Vec::new();
        for (_, job, ids) in grouped {
            if self.all[self.jobs[job].0].adapter.drives_others() {
                drivers.push((job, ids));
            } else {
                others.push((job, ids));
            }
        }
        // The text of the first of these databases needs no reading before: it is from the same
        // transaction as its rules, and everything else is read after it.
        let hasher = RandomState::new();
        let later = drivers.iter().skip(1).chain(others.iter());
        let mut early: HashMap<usize, HashMap<String, Early>> = HashMap::new();
        for (job, ids) in later {
            let read = self.early((family, &files), *job, ids, &hasher)?;
            early.insert(*job, read);
        }
        // The check of another family can have read them before the text of this one.
        sources::forget_lists();
        let mut out_convs: Vec<(Job, Conversation, Left)> = Vec::new();
        let mut fresh_links_vec: Vec<Link> = Vec::new();
        // For each of them, the place of its database in the order of the survey.
        let mut places: Vec<usize> = Vec::new();
        let mut outer_left: HashMap<String, Left> = HashMap::new();
        // With the session and its thread: another one can have the same title for long.
        let mut new_titles: HashSet<[String; 3]> = HashSet::new();
        let keep = |job: usize, mut c: Conversation, left: Left, is_shown: bool, out: &mut Vec<_>| {
            if !is_shown {
                return;
            }
            if let Some(early) = early.get(&job) {
                // The rules have seen what is left out here.
                let Some(known) = early.get(&c.id) else { return };
                let mut left = known.messages.clone();
                c.messages.retain(|m| {
                    let count = left.get_mut(&shown_hash(&hasher, m)).filter(|count| **count > 0);
                    count.is_some_and(|count| {
                        *count -= 1;
                        true
                    })
                });
                c.title = c.title.filter(|t| known.titles.contains(t));
                c.folders.retain(|f| known.folders.contains(f));
            }
            out.push((self.jobs[job].clone(), c, left));
        };
        for (job, ids) in drivers {
            #[cfg(test)]
            crate::engine::another_program_writes();
            let before = fresh_links_vec.len();
            let ok = self.check_job_members(
                (family, &files, &cancel),
                job,
                &ids,
                None,
                None,
                Some(&mut |c, left, is_shown| {
                    // Also for a thread that is not shown, such as one without messages: the
                    // session has its title. Two databases can have this thread. What one
                    // withholds stays withheld. No answer shows this folder today, so for the
                    // folder this is only a precaution.
                    let both = match (outer_left.get(&c.key()), left) {
                        (None | Some(Left::All), left) => left,
                        (Some(before), Left::All) => *before,
                        (Some(Left::Some { title: a, folder: b }), Left::Some { title, folder }) => {
                            Left::Some { title: *a && title, folder: *b && folder }
                        }
                        _ => Left::Nothing,
                    };
                    outer_left.insert(c.key(), both);
                    keep(job, c, left, is_shown, &mut out_convs);
                }),
                Some(&mut fresh_links_vec),
            );
            if !ok || self.was_stopped() {
                return None;
            }
            places.resize(fresh_links_vec.len(), self.order.get(&self.jobs[job].1.path).copied().unwrap_or(usize::MAX));
            // The session shows this title, also when its thread is not shown itself.
            if let Some(early) = early.get(&job) {
                let known = |l: &Link| l.outer.split_once(':').and_then(|(_, id)| early.get(id));
                for l in &fresh_links_vec[before..] {
                    let Some(title) = &l.title else { continue };
                    if known(l).is_none_or(|k| !k.titles.contains(title)) {
                        new_titles.insert([l.inner.clone(), l.outer.clone(), title.clone()]);
                    }
                }
            }
        }
        // Fail closed if a previously-live link's outer thread disappeared or was
        // deleted between the survey and the final check (prevents opening a
        // subagent or folder/login-restricted conversation).
        for name in self.names.get(&family).into_iter().flatten() {
            let had_live = self.links.get(name).is_some_and(|ls| ls.iter().any(|l| !l.deleted));
            if had_live && !fresh_links_vec.iter().any(|l| &l.inner == name && !l.deleted) {
                return None;
            }
        }
        // Judge driven sessions with the full link titles and folders, then strip
        // withheld titles/folders only in the returned `live` map.
        let mut by_inner: HashMap<String, Vec<Link>> = HashMap::new();
        // The databases were read by their size, which can change with each message.
        let mut in_order: Vec<(usize, Link)> = places.into_iter().zip(fresh_links_vec).collect();
        in_order.sort_by_key(|(place, _)| *place);
        for (_, link) in in_order {
            by_inner.entry(link.inner.clone()).or_default().push(link);
        }
        for (job, ids) in others {
            #[cfg(test)]
            crate::engine::another_program_writes();
            let ok = self.check_job_members(
                (family, &files, &cancel),
                job,
                &ids,
                None,
                Some(&by_inner),
                Some(&mut |c, left, is_shown| keep(job, c, left, is_shown, &mut out_convs)),
                None,
            );
            if !ok || self.was_stopped() {
                return None;
            }
        }
        let live: HashMap<String, Link> = by_inner
            .into_iter()
            .filter_map(|(k, ls)| {
                // Also what the survey found, because a record can be gone since then.
                let before = self.links.get(&k).into_iter().flatten();
                let not_typed = sources::all_not_typed(ls.iter().chain(before));
                let mut link = ls.into_iter().rfind(|l| !l.deleted)?;
                link.not_typed = not_typed;
                link.title = link.title.filter(|t| !new_titles.contains(&[k.clone(), link.outer.clone(), t.clone()]));
                link.folder = link.folder.map(|f| self.project(&f).cloned().unwrap_or(f));
                if let Some(left) = outer_left.get(&link.outer) {
                    if matches!(left, Left::Some { title: false, .. }) {
                        link.title = None;
                    }
                    if matches!(left, Left::Some { folder: false, .. }) {
                        link.folder = None;
                    }
                }
                Some((k, link))
            })
            .collect();
        self.unread().remove(&family);
        Some((out_convs, live))
    }

    /// The families with a link that leads out of them or into them only since the survey.
    /// Nobody checked the conversation at its other end with them. It is asked after the last
    /// text was read, so a word came after the text if its link is not there yet. `None` when
    /// the links cannot be read, so each family can have a new one.
    ///
    /// Every record that says which thread runs which conversation, and that the start did not
    /// know, counts as a new link, also when it or its thread is damaged. What can no longer be
    /// read counts as "cannot be checked", and never as "nothing new". That goes for the database,
    /// for a table or a column that is gone, and for such a record, which can also count as a new
    /// link. What was already lost at the start does not count again: `settle()` has applied the
    /// rules to it. The answer depends only on these records, never on what the request matched.
    pub fn newly_linked(&self) -> Option<HashSet<usize>> {
        #[cfg(test)]
        crate::engine::another_program_writes();
        let mut new = HashSet::new();
        for (source, unit) in self.jobs.iter().filter(|(source, _)| self.all[*source].adapter.drives_others()) {
            crate::handles::clear_fd_exhausted();
            let _ = self.quiet.take_fd_retry();
            let linked = match self.all[*source].adapter.linked(unit, &self.quiet) {
                Some(v) => v,
                None if crate::handles::take_fd_retry() || self.quiet.take_fd_retry() => {
                    crate::handles::drain_waiting();
                    crate::handles::clear_fd_exhausted();
                    let _ = self.quiet.take_fd_retry();
                    match self.all[*source].adapter.linked(unit, &self.quiet) {
                        Some(v) => v,
                        None => {
                            if crate::handles::take_fd_exhausted() || self.quiet.take_fd_real() {
                                self.quiet.mark_fd_exhausted();
                            }
                            return None;
                        }
                    }
                }
                None => return None,
            };
            for [inner, outer] in linked {
                let ends = [self.families.of(&inner), self.families.of(&outer)];
                if [&inner, &outer].iter().all(names_one) && ends[0] != ends[1] {
                    new.extend(ends.into_iter().flatten());
                }
            }
        }
        // What is damaged only now can be a new link too.
        let lost = self.quiet.lost();
        if !lost.sources.is_subset(&self.lost.sources) {
            return None;
        }
        new.extend(lost.names.difference(&self.lost.names).filter_map(|name| self.families.of(name)));
        Some(new)
    }

    /// What this job says about these conversations, by id. It decides nothing, so it does
    /// not look for the words of the list. Returns `None` if file handles ran out so the
    /// caller retries instead of treating all messages as new.
    fn early(
        &self,
        (family, files): (usize, &Arc<HashSet<PathBuf>>),
        job: usize,
        ids: &[&str],
        hasher: &RandomState,
    ) -> Option<HashMap<String, Early>> {
        let mut all: HashMap<String, Early> = HashMap::new();
        // Nothing of this family is shown from a file that the survey found nothing in.
        let ids: Vec<&str> = ids.iter().copied().filter(|id| self.is_member(family, job, id)).collect();
        if ids.is_empty() {
            return Some(all);
        }
        #[cfg(test)]
        crate::engine::another_program_writes();
        let (source, unit) = &self.jobs[job];
        let mut ctx = self.quiet.quiet(None);
        ctx.checked = files.clone();
        crate::handles::clear_fd_exhausted();
        crate::db::take_unread();
        let mut take = |mut c: Conversation| {
            self.add_projects(&mut c);
            let known = all.entry(c.id).or_default();
            known.titles.extend(c.title);
            known.folders.extend(c.folders);
            for m in &c.messages {
                *known.messages.entry(shown_hash(hasher, m)).or_default() += 1;
            }
        };
        sources::read_family(&*self.all[*source].adapter, unit, &ids, &self.ask(), &ctx, &mut take, &mut vec![]);
        let is_unread = crate::db::take_unread();
        if is_unread {
            self.unread().insert(family);
        }
        let (real, retry) = crate::handles::take_fd_flags();
        let (ctx_real, ctx_retry) = ctx.take_fd_flags();
        if real || ctx_real {
            crate::handles::mark_fd_exhausted_thread();
            return None;
        }
        if retry || ctx_retry {
            crate::handles::mark_cantopen_thread();
            return None;
        }
        (!is_unread).then_some(all)
    }

    /// What a check reads.
    fn ask(&self) -> Ask {
        Ask {
            // With `hidden_text = false`, the owner does not want it to count.
            hidden: self.shows_hidden || self.policy.strict || self.list.as_ref().is_none_or(|l| l.needs_hidden_text()),
            subagents: true,
            old_titles: self.list.as_ref().is_some_and(|l| l.needs_old_titles()),
            ..Ask::default()
        }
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

    fn unread(&self) -> MutexGuard<'_, HashSet<usize>> {
        self.unread.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The families to try once more, because one of their databases could not be read.
    pub fn take_unread(&self) -> Vec<usize> {
        self.unread().drain().collect()
    }

    /// The databases that can say something about these sources, whatever matches.
    fn databases_of(&self, wants: impl Fn(usize) -> bool) -> impl Iterator<Item = (&PathBuf, Option<InodeKey>)> {
        let drivers = || self.jobs.iter().map(|(i, _)| &self.all[*i].adapter).filter(|a| a.drives_others());
        let counts = move |i: usize| {
            let own = &self.all[i].adapter;
            wants(i) || own.drives_others() || drivers().any(|a| a.can_run().contains(&own.id()))
        };
        let all = self.databases.iter().filter(move |(source, ..)| source.is_none_or(&counts));
        all.map(|(_, path, file)| (path, *file))
    }

    /// Whether each of these is still the file that it was at the start. The families and the
    /// links come from that one.
    pub fn is_same(&self, wants: impl Fn(usize) -> bool) -> bool {
        self.databases_of(wants).all(|(path, file)| file_key(path) == file)
    }

    /// Whether each of these can be read and is the same. Every request asks it, so the caller
    /// may know the answer.
    pub fn can_read(&self, wants: impl Fn(usize) -> bool) -> bool {
        let mut can_all = true;
        for (path, file) in self.databases_of(wants) {
            let Some(read) = self.read_a_little(path) else { return false };
            can_all &= read.is_ok() && file_key(path) == file;
        }
        can_all
    }

    /// Reads a little of a database, and once more when the system refuses to open a file.
    /// `None` when it does so again.
    fn read_a_little(&self, path: &Path) -> Option<Result<(), String>> {
        crate::handles::clear_fd_exhausted();
        let read = crate::db::read_a_little(path, self.quiet.deadline);
        if !crate::handles::take_fd_retry() {
            return Some(read);
        }
        crate::handles::drain_waiting();
        let read = crate::db::read_a_little(path, self.quiet.deadline);
        if crate::handles::take_fd_exhausted() {
            self.quiet.mark_fd_exhausted();
            return None;
        }
        Some(read)
    }

    /// True when the time limit ended a check.
    pub fn was_stopped(&self) -> bool {
        self.quiet.was_stopped()
    }

    /// True when file handles ran out even after retrying alone.
    pub fn was_fd_exhausted(&self) -> bool {
        self.quiet.was_fd_exhausted()
    }

    pub fn mark_fd_exhausted(&self) {
        self.quiet.mark_fd_exhausted();
    }

    #[allow(clippy::too_many_arguments)]
    fn check_job_members(
        &self,
        (family, files, cancel): (usize, &Arc<HashSet<PathBuf>>, &Arc<AtomicBool>),
        job: usize,
        ids: &[&str],
        told: Option<&Ctx>,
        override_links: Option<&HashMap<String, Vec<Link>>>,
        visit: Option<&mut dyn FnMut(Conversation, Left, bool)>,
        fresh_links: Option<&mut Vec<Link>>,
    ) -> bool {
        let (source, unit) = &self.jobs[job];
        #[cfg(test)]
        crate::index::tests::meanwhile("check", &unit.path);
        crate::db::take_unread();
        let ok = self.check_unit_members(
            (family, files, cancel),
            *source,
            job,
            unit,
            ids,
            told,
            override_links,
            visit,
            fresh_links,
        );
        let is_clear = ok
            && self.older[*source].get(&unit.path).into_iter().flatten().all(|older_unit| {
                self.check_unit_members(
                    (family, files, cancel),
                    *source,
                    job,
                    older_unit,
                    ids,
                    None,
                    override_links,
                    None,
                    None,
                )
            });
        if !is_clear && crate::db::take_unread() {
            self.unread().insert(family);
        }
        is_clear
    }

    /// `visit` gets each conversation, and whether it may be shown itself.
    /// Without `visit`, this is an older state. Its folders, its login and its origin
    /// then count as well, because the survey has not seen them.
    #[allow(clippy::too_many_arguments)]
    fn check_unit_members(
        &self,
        (family, files, cancel): (usize, &Arc<HashSet<PathBuf>>, &Arc<AtomicBool>),
        source: usize,
        job: usize,
        unit: &Unit,
        ids: &[&str],
        told: Option<&Ctx>,
        override_links: Option<&HashMap<String, Vec<Link>>>,
        mut visit: Option<&mut dyn FnMut(Conversation, Left, bool)>,
        fresh_links: Option<&mut Vec<Link>>,
    ) -> bool {
        let adapter = &self.all[source].adapter;
        let ask = self.ask();
        let wanted: HashSet<&str> = ids.iter().copied().collect();
        let once = |spare: Option<Arc<Spare>>| {
            let mut ctx = self.quiet.one();
            ctx.is_told = told.is_some();
            ctx.checked = files.clone();
            ctx.cancel = Some(cancel.clone());
            ctx.spare = spare;
            if let Some(told) = told {
                for &id in ids {
                    ctx.absorb(told, Some(id));
                }
            }
            let (mut found, mut links_out) = (Vec::new(), Vec::new());
            let mut keep = |c: Conversation| {
                // The subagents in a pack have no other record.
                if wanted.contains(c.id.as_str()) || unit.pack.is_some() && c.gone {
                    found.push(c);
                }
            };
            sources::read_family(&**adapter, unit, ids, &ask, &ctx, &mut keep, &mut links_out);
            (ctx, found, links_out)
        };
        let read = |spare| lines::watched(|| once(spare));
        // With one thread in the settings nobody can help, so it hears each line in order.
        let (mut got, first) = read((self.threads > 1).then(|| self.spare.clone()));
        if got.0.is_in_doubt() && !cancel.load(Ordering::Relaxed) {
            let (hits, second);
            hits = got.0.hits();
            let (own, helpers) = (crate::handles::take_fd_flags(), got.0.take_fd_flags());
            drop(got);
            (got, second) = read(None);
            got.0.add_hits(hits);
            // One thread could have had to stop at the text that nobody can read. Only the same
            // files can tell now whether it knew the words by then.
            if !lines::is_unchanged(&first, &second) {
                cancel.store(true, Ordering::Relaxed);
                // A file that the system refused looks like one that was not there, so this
                // is checked once more alone.
                if own.0 || helpers.0 {
                    crate::handles::mark_fd_exhausted_thread();
                } else if own.1 || helpers.1 {
                    crate::handles::mark_cantopen_thread();
                }
            }
        }
        let (ctx, found, links_out) = got;
        let (ctx_real, ctx_retry) = ctx.take_fd_flags();
        if ctx_real {
            crate::handles::mark_fd_exhausted_thread();
        } else if ctx_retry {
            crate::handles::mark_cantopen_thread();
        }
        if let Some(out) = fresh_links {
            out.extend(links_out);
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
        let seen_ids: HashSet<String> = found.iter().map(|c| c.id.clone()).collect();
        for &id in ids {
            if !seen_ids.contains(id) {
                // Its folder is not known. A record that the survey saw is gone now.
                let heard = ctx.heard_about(id);
                let mut nobody = Conversation::new(adapter.id(), id);
                let is_named = |l: &Arc<Exclusions>| l.hides(&[], &heard) || l.mute(&mut nobody, &[], &heard).is_none();
                if self.is_member(family, job, id) || self.list.as_ref().is_some_and(is_named) {
                    return false;
                }
            }
        }
        let ways = ways_to(unit.file(), &self.aliases[source]);
        for mut c in found {
            let is_agent = !wanted.contains(c.id.as_str());
            let heard = if !is_agent { ctx.heard(&c.id) } else { ctx.heard_about(&c.id) };
            let known: &[Link] = match override_links {
                Some(map) => map.get(&c.key()).map_or(&[][..], Vec::as_slice),
                None => self.links.get(&c.key()).map_or(&[][..], Vec::as_slice),
            };
            c.archived |= unit.place == Place::Archive || known.iter().any(|l| l.archived && !l.deleted);
            let titles: Vec<&str> = known.iter().filter_map(|l| l.title.as_deref()).collect();
            self.add_projects(&mut c);
            let judged = self.in_projects(&c);
            let (is_barred, is_nobody) = self.is_barred(&c, known, &ways);
            // A conversation whose parent or family changed after the survey may now
            // belong to a hidden conversation that was not checked with this family.
            if !c.parent.iter().chain(&c.family).filter(names_one).all(is_ours) {
                return false;
            }
            // What such an older state can hide is hidden already, except above a subagent.
            let is_settled = self.barred.contains(&c.key()) && !c.subagent && !known.iter().any(|l| l.subagent);
            let counts = if is_agent { self.policy.hide_parents } else { visit.is_none() && !is_settled };
            if counts && (is_barred || is_nobody && !is_agent || self.policy.check_folders(&judged).is_err()) {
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
                if list.hides(c.sure_folders(), &heard) {
                    return false;
                }
                let Some(muted) =
                    list.mute(&mut c, &titles, &heard).filter(|_| !is_aside || c.messages.len() == before)
                else {
                    return false;
                };
                left = list.apply_with(&self.spare, &mut c, &titles, &ways, &muted);
                if is_aside && left != Left::All {
                    return false;
                }
            }
            if left == Left::Nothing {
                return false;
            }
            if let Some(visit) = visit.as_mut() {
                let is_shown = !c.gone && is_open;
                visit(c, left, is_shown);
            }
        }
        true
    }
}

/// A name without an id names no conversation, so it joins nothing.
fn names_one(name: &&String) -> bool {
    name.split_once(':').is_some_and(|(_, id)| !id.trim().is_empty())
}

fn shown_hash(hasher: &RandomState, m: &Message) -> u64 {
    hasher.hash_one((m.role as u8, m.time, m.hidden, m.sidechain, &m.text))
}

/// The names that differ only in their case or in how their accents are stored. A disk can change
/// both, so they are one name.
fn other_forms<'a>(names: impl Iterator<Item = &'a String>) -> Vec<[String; 2]> {
    let mut first: HashMap<String, &String> = HashMap::new();
    let mut out = Vec::new();
    for name in names {
        let one = *first.entry(alike(name)).or_insert(name);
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
        // The own name of a record always counts: `is_open` is asked for it.
        let names = records.iter().map(|r| r.names.split_at(1));
        for (own, others) in names.chain(pairs.iter().map(|pair| (&[][..], &pair[..]))) {
            let mut first = None;
            for name in own.iter().chain(others.iter().filter(names_one)) {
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
    use crate::exclude::Spot;
    use std::time::Duration;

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
            gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).map_err(|e| e.message)?;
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

    /// Longer than it takes until the last change of a file is old enough.
    const OLD: Duration = Duration::from_millis(2100);

    /// What happens while the long file is checked: before the first reading (1) and after it
    /// (2), before the second one (3) and after it (4).
    type Act = Box<dyn Fn(usize, &Path, &Ctx) + Send + Sync>;

    /// Says how often it reads a file whose name begins with `long`. A file with `said` in its
    /// name is short, but its messages are long.
    struct Talker(Arc<AtomicUsize>, Act);

    impl Adapter for Talker {
        fn id(&self) -> &str {
            "claude"
        }
        fn label(&self) -> &str {
            "Talker"
        }
        fn default_roots(&self, _: &Env) -> Vec<PathBuf> {
            vec![]
        }
        fn files(&self) -> Vec<String> {
            vec![]
        }
        fn read(&self, unit: &Unit, _: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
            let name = sources::stem(&unit.path);
            let is_long = name.starts_with("long");
            let before = 2 * self.0.fetch_add(usize::from(is_long), Ordering::Relaxed);
            let act = |step| {
                if is_long && ctx.checks() {
                    self.1(before + step, &unit.path, ctx);
                }
            };
            act(1);
            sources::records("claude", unit, ctx, |_, _| Some(()));
            act(2);
            let mut c = Conversation::new("claude", name.as_str());
            c.add_folder("/usr");
            let wool = "wool ".repeat(if name.contains("said") { crate::exclude::LONG / 50 } else { 1 });
            c.messages.extend((0..20).map(|i| Message::new(i, None, crate::model::Role::User, wool.as_str())));
            sink(c);
        }
    }

    /// Checks these files of [`Talker`], each a family of its own, with a rule for a word that
    /// was heard before and does not count in their folder. `new` is asked before each check.
    /// Gives how many were clear, and how often the long one was read.
    fn talk(files: &[(&str, String)], threads: usize, new: impl Fn(&Gate) + Sync) -> (usize, usize) {
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\nfolders = [\"/w/elsewhere\"]\n";
        let (clear, _, times) = talk_with(rules, Box::new(|_, _, _| ()), files, threads, new);
        (clear, times)
    }

    /// The same with this list, and with something that happens while the long file is
    /// checked. Also gives how many messages are left, of 20 in each file.
    fn talk_with(
        rules: &str,
        act: Act,
        files: &[(&str, String)],
        threads: usize,
        new: impl Fn(&Gate) + Sync,
    ) -> (usize, usize, usize) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let folder = home.join(".claude/projects/p");
        std::fs::create_dir_all(&folder).unwrap();
        for (name, text) in files {
            std::fs::write(folder.join(format!("{name}.jsonl")), text).unwrap();
        }
        let list = home.join("list.toml");
        std::fs::write(&list, rules).unwrap();
        let serve = Serve { exclude_file: list.display().to_string(), ..Serve::default() };
        let mut settings = Settings { serve, ..Settings::default() };
        settings.search.threads = threads;
        settings.sources.insert("t3code".into(), crate::config::Source { enabled: false, ..Default::default() });
        let env = Env { home, ..Env::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let mut gate = Gate::new(&engine, None).unwrap();
        let read = Arc::new(AtomicUsize::new(0));
        let all = Arc::get_mut(&mut gate.all).unwrap();
        all.iter_mut().find(|s| s.adapter.id() == "claude").unwrap().adapter = Box::new(Talker(read.clone(), act));
        gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();
        let families: Vec<usize> =
            files.iter().map(|(name, _)| gate.family(&format!("claude:{name}")).unwrap()).collect();
        read.store(0, Ordering::Relaxed);
        let new = || {
            new(&gate);
            0
        };
        let left = gate.check(&families, new, |_, c, _, n| *n += c.messages.len());
        assert_eq!(gate.spare.left(), threads as isize, "every place was given back");
        let clear: Vec<Vec<usize>> = left.into_iter().flatten().collect();
        (clear.len(), clear.iter().flatten().sum(), read.load(Ordering::Relaxed))
    }

    fn progress(text: &str) -> String {
        serde_json::json!({"type": "progress", "data": text}).to_string() + "\n"
    }

    /// A check that has not begun yet has its place already, so a helper cannot take it. Else
    /// one more thread would work than the settings allow.
    #[test]
    fn a_thread_has_its_place_before_it_begins() {
        let heard = progress(&"wool ".repeat(crate::exclude::LONG / 40)).repeat(9);
        for long in [("long-heard", heard), ("long-said", progress("wool"))] {
            let files = [long, ("s1", progress("wool")), ("s2", progress("wool")), ("s3", progress("wool"))];
            for (threads, free) in [(1, 0), (2, 0), (4, 0), (6, 2)] {
                // Later, some have given it back, because nothing is left to check.
                let first = Mutex::new(None);
                let new = |gate: &Gate| {
                    first.lock().unwrap().get_or_insert(gate.spare.left());
                };
                assert_eq!(talk(&files, threads, new).0, files.len());
                assert_eq!(first.into_inner().unwrap(), Some(free), "{}, {threads} threads", files[0].0);
            }
        }
    }

    /// Only a file that several threads can listen to can need a second reading. In every other
    /// one, and with one thread in the settings, each line is heard after the lines before it.
    #[test]
    fn a_text_that_nobody_can_read_needs_a_second_reading_only_in_a_long_file() {
        let deep = progress(&format!("hello %{}3Athere", "25".repeat(80)));
        let wool = progress(&"wool ".repeat(crate::exclude::LONG / 40)).repeat(9);
        let word = progress("Juniper Bay");
        let cases = [
            ("short", deep.clone(), 0, 1),
            ("short, after the word", format!("{word}{deep}"), 1, 1),
            ("long", format!("{wool}{deep}"), 0, 2),
            ("long, after the word", format!("{word}{wool}{deep}"), 1, 2),
        ];
        std::thread::scope(|s| {
            for (what, text, clear, times) in &cases {
                for (threads, times) in [(1, 1), (3, *times)] {
                    s.spawn(move || {
                        let got = talk(&[("long", text.clone())], threads, |_| std::thread::sleep(OLD));
                        assert_eq!(got, (*clear, times), "{what}, {threads} threads");
                    });
                }
            }
        });
    }

    /// A long file with a text that nobody can read has a second reading. One thread would have
    /// stopped in the first one, so what changes until the end of the second one hides it.
    #[test]
    fn what_changes_until_the_second_reading_hides_the_conversation() {
        let deep = format!("hello %{}3Athere", "25".repeat(80));
        let wool = progress(&"wool ".repeat(crate::exclude::LONG / 40)).repeat(9);
        let bay = progress("Juniper Bay");
        let both = serde_json::json!({"type": "progress", "data": ["Juniper Bay", deep]}).to_string() + "\n";
        let (before, after) = (format!("{wool}{both}"), format!("{wool}{}", progress(&deep)));
        // The word is known before the text, so an unchanged file is shown.
        let known = format!("{bay}{after}");
        let word = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
        // Nobody finds this one, so the text is not clear also after the first word.
        let other = "[[terms]]\nwords = [\"Copper Kettle\"]\n";
        let elsewhere = format!("{word}folders = [\"/w\"]\n");
        let only_messages = format!("{word}hide = \"messages\"\n");
        let nothing: Act = Box::new(|_, _, _| ());
        let write = |text: &str| -> Act {
            let text = text.to_owned();
            Box::new(move |step, path, _| {
                if step == 2 {
                    std::fs::write(path, &text).unwrap();
                }
            })
        };
        // Only the second reading sees another folder. Then the first one is back.
        let swap: Act = Box::new({
            let known = known.clone();
            move |step, path, _| {
                let folder = path.parent().unwrap();
                let [first, second] = ["first", "second"].map(|name| folder.with_file_name(name));
                if step == 2 {
                    std::fs::create_dir(&second).unwrap();
                    std::fs::write(second.join(path.file_name().unwrap()), &known).unwrap();
                    std::fs::rename(folder, first).unwrap();
                    std::fs::rename(second, folder).unwrap();
                } else if step == 4 {
                    std::fs::rename(folder, second).unwrap();
                    std::fs::rename(first, folder).unwrap();
                }
            }
        });
        // Before the long file, this reads a small one, which is another one after that.
        let small = |next: Option<&'static str>| -> Act {
            Box::new(move |step, path, ctx| {
                let small = path.with_file_name("small.txt");
                match next {
                    _ if step % 2 == 1 => drop(lines::open(&small, ctx.guard()).unwrap()),
                    Some(next) if step == 2 => std::fs::write(small, next).unwrap(),
                    _ => {}
                }
            })
        };
        // The system opens the small file only later. To the comparison, it was not there.
        let refused: Act = Box::new(|step, path, ctx| {
            if step % 2 == 1 {
                crate::handles::inject_emfile(if step == 1 { 2 } else { 0 });
                let small = lines::open(&path.with_file_name("small.txt"), ctx.guard());
                assert_eq!(small.is_err(), step == 1);
                crate::handles::inject_emfile(0);
            }
        });
        // Like a database, which nobody compares: only the first reading hears the text.
        let once: Act = Box::new({
            let deep = deep.clone();
            move |step, _, ctx| {
                if step == 1 {
                    ctx.hear_about("long", &deep, Spot::Whole);
                }
            }
        });
        // It is old enough at the end, but a change in between could have the same time.
        let new: Act = Box::new({
            let known = known.clone();
            move |step, path, _| match step {
                1 => std::fs::write(path, &known).unwrap(),
                2 => std::thread::sleep(OLD),
                _ => {}
            }
        });
        let here = format!("{word}folders = [\"/usr\"]\n{other}");
        let cases = [
            ("everywhere", format!("{word}{other}"), &before, write(&wool), 0, 1),
            ("in this folder", here, &before, write(&wool), 0, 2),
            ("in another folder", format!("{elsewhere}{other}"), &before, write(&wool), 0, 2),
            ("only messages", format!("{only_messages}{other}"), &before, write(&wool), 0, 2),
            ("no word", other.to_owned(), &after, write(&wool), 0, 2),
            ("the text stays", elsewhere.clone(), &known, write(&after), 0, 2),
            ("nothing changes", elsewhere.clone(), &known, nothing, 20, 2),
            ("a new file", elsewhere.clone(), &known, new, 0, 2),
            ("another folder for a while", elsewhere.clone(), &known, swap, 0, 2),
            ("a small file stays", elsewhere.clone(), &known, small(None), 20, 2),
            ("a small file changes", elsewhere.clone(), &known, small(Some("silk")), 0, 2),
            // It is checked again from the start, with two more readings.
            ("a small file is refused once", elsewhere.clone(), &known, refused, 20, 4),
            ("a text that is heard once", elsewhere, &known, once, 0, 2),
        ];
        std::thread::scope(|s| {
            for (what, rules, text, act, messages, times) in cases {
                s.spawn(move || {
                    let files = [("long", text.clone())];
                    let got = talk_with(&rules, act, &files, 3, |gate| {
                        let folder = gate.quiet.env.home.join(".claude/projects/p");
                        std::fs::write(folder.join("small.txt"), "wool").unwrap();
                        std::thread::sleep(OLD);
                    });
                    assert_eq!(got, (messages.min(1), messages, times), "{what}");
                });
            }
        });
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
            gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();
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
            gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();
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
                create table orchestration_v2_projection_provider_threads(thread_id text, driver text, payload_json text);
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
            gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();
            let family = gate.family("t3code:t1").unwrap();
            let got = gate.check(&[family], || 0, |_, _, _, n| *n += 1);
            assert!(got[0].is_some());
            assert!(gate.check_family_fresh(family, &gate.places(1)[0]).is_some());
            db.execute("insert into notes values(?1, ?2)", [id, text]).unwrap();
            assert_eq!(gate.check_family_fresh(family, &gate.places(1)[0]).is_none(), want, "{id} {text}");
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
            bars: false,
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

    #[test]
    fn recheck_shown_reads_all_jobs_of_source_when_only_one_was_told() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let open = home.join("open");
        std::fs::create_dir_all(&open).unwrap();
        let rules = home.join("rules.toml");
        std::fs::write(&rules, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();

        let make_db = |sub: &str, tid: &str| {
            let root = home.join(sub);
            let db_path = root.join("userdata/statev2.sqlite");
            std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "create table projection_projects(project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads(
                     thread_id text primary key, project_id text, title text,
                     archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages(
                     message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads(
                     provider_thread_id text primary key, thread_id text, driver text, payload_json text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [open.display().to_string()]).unwrap();
            db.execute(
                "insert into orchestration_v2_projection_threads values (?1, 'p1', 'Clean thread', null, null, '{}')",
                [tid],
            )
            .unwrap();
            let msg = format!(r#"{{"text":"lantern in {tid}"}}"#);
            db.execute(
                "insert into orchestration_v2_projection_messages values ('m1', ?1, 'user', '2030-01-02T10:00:00Z', ?2)",
                [tid, &msg],
            )
            .unwrap();
            root
        };
        let root_a = make_db("t3_a", "t-a");
        let root_b = make_db("t3_b", "t-b");

        let mut settings = Settings::default();
        settings.serve.only_under = vec![open.display().to_string()];
        settings.serve.exclude_file = rules.display().to_string();
        settings.serve.sources = vec!["t3code".into()];
        settings.serve.totals = false;
        settings.sources.insert(
            "t3code".into(),
            crate::config::Source {
                enabled: true,
                roots: vec![root_a.display().to_string(), root_b.display().to_string()],
                ..Default::default()
            },
        );

        let env = Env { home, ..Env::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let mut gate = Gate::new(&engine, Some("t3code")).unwrap();
        gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();

        let t3_jobs: Vec<usize> = gate
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, (src, _))| gate.all[*src].adapter.id() == "t3code")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(t3_jobs.len(), 2, "expected two t3code database jobs");

        let fam_a = gate.family("t3code:t-a").unwrap();
        let fam_b = gate.family("t3code:t-b").unwrap();
        let (got_a, _) = gate.check_family_fresh(fam_a, &gate.places(1)[0]).expect("t-a should pass recheck");
        let (got_b, _) = gate.check_family_fresh(fam_b, &gate.places(1)[0]).expect("t-b should pass recheck");
        assert!(got_a.iter().any(|(_, c, _)| c.key() == "t3code:t-a"), "missing t-a");
        assert!(got_b.iter().any(|(_, c, _)| c.key() == "t3code:t-b"), "missing t-b");
    }

    #[test]
    fn deleted_outer_thread_mid_request_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let open = home.join("open");
        std::fs::create_dir_all(&open).unwrap();
        let rules = home.join("rules.toml");
        std::fs::write(&rules, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();

        let db_path = home.join(".t3/userdata/statev2.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "create table projection_projects(project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads(
                     thread_id text primary key, project_id text, title text,
                     archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages(
                     message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads(
                     provider_thread_id text primary key, thread_id text, driver text, payload_json text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [open.display().to_string()]).unwrap();
            db.execute(
                "insert into orchestration_v2_projection_threads values ('t-000', 'p1', 'Outer', null, null, '{}')",
                [],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_messages values ('m1', 't-000', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"hello\"}')",
                [],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_provider_threads values ('pt1', 't-000', 'claudeAgent', '{\"nativeThreadRef\":{\"nativeId\":\"c-del\"}}')",
                [],
            )
            .unwrap();
        }
        let c_path = home.join(".claude/projects/p1/c-del.jsonl");
        std::fs::create_dir_all(c_path.parent().unwrap()).unwrap();
        let line = serde_json::json!({
            "type": "user",
            "sessionId": "c-del",
            "cwd": open.display().to_string(),
            "timestamp": "2030-01-02T10:00:00Z",
            "message": {"role": "user", "content": "lantern check"}
        });
        std::fs::write(&c_path, format!("{line}\n")).unwrap();

        let mut settings = Settings::default();
        settings.serve.only_under = vec![open.display().to_string()];
        settings.serve.exclude_file = rules.display().to_string();
        settings.serve.sources = vec!["claude".into(), "t3code".into()];
        settings.serve.totals = false;

        let env = Env { home, ..Env::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let mut gate = Gate::new(&engine, None).unwrap();
        gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();
        let fam = gate.family("claude:c-del").unwrap();
        assert!(gate.check_family_fresh(fam, &gate.places(1)[0]).is_some(), "live outer thread should pass");

        // Delete the outer T3 thread between survey and final check: must fail closed.
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute(
            "update orchestration_v2_projection_threads set deleted_at = '2030-01-03T00:00:00Z' where thread_id = 't-000'",
            [],
        )
        .unwrap();
        drop(db);
        assert!(gate.check_family_fresh(fam, &gate.places(1)[0]).is_none(), "deleted outer thread must fail closed");
    }

    #[test]
    fn also_member_hidden_between_check_and_fresh_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let open = home.join("open");
        std::fs::create_dir_all(&open).unwrap();
        let rules = home.join("rules.toml");
        std::fs::write(&rules, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();

        let db_path = home.join(".t3/userdata/statev2.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "create table projection_projects(project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads(
                     thread_id text primary key, project_id text, title text,
                     archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages(
                     message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads(
                     provider_thread_id text primary key, thread_id text, driver text, payload_json text);
                 create table side(thread_id text, body text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [open.display().to_string()]).unwrap();
            db.execute(
                "insert into orchestration_v2_projection_threads values ('t-000', 'p1', 'Linked', null, null, '{}')",
                [],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_messages values ('m1', 't-000', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"hello\"}')",
                [],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_provider_threads values ('pt1', 't-000', 'claudeAgent', '{\"nativeThreadRef\":{\"nativeId\":\"c-also\"}}')",
                [],
            )
            .unwrap();
            db.execute("insert into side values ('t-000', 'clean')", []).unwrap();
        }
        let c_path = home.join(".claude/projects/p1/c-also.jsonl");
        std::fs::create_dir_all(c_path.parent().unwrap()).unwrap();
        let line = serde_json::json!({
            "type": "user",
            "sessionId": "c-also",
            "cwd": open.display().to_string(),
            "timestamp": "2030-01-02T10:00:00Z",
            "message": {"role": "user", "content": "lantern check"}
        });
        std::fs::write(&c_path, format!("{line}\n")).unwrap();

        let mut settings = Settings::default();
        settings.serve.only_under = vec![open.display().to_string()];
        settings.serve.exclude_file = rules.display().to_string();
        settings.serve.sources = vec!["claude".into(), "t3code".into()];
        settings.serve.totals = false;

        let env = Env { home, ..Env::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let mut gate = Gate::new(&engine, None).unwrap();
        gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();
        let fam = gate.family("claude:c-also").unwrap();
        assert!(gate.check(&[fam], || (), |_, _, _, _| ())[0].is_some(), "initial check should pass");

        // Now hide the linked `also` T3 thread before the final fresh check.
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute("update side set body = 'Juniper Bay' where thread_id = 't-000'", []).unwrap();
        drop(db);
        assert!(
            gate.check_family_fresh(fam, &gate.places(1)[0]).is_none(),
            "hidden `also` member must drop the family"
        );
    }

    #[test]
    fn new_parent_or_family_mid_request_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let open = home.join("open");
        std::fs::create_dir_all(&open).unwrap();
        let rules = home.join("rules.toml");
        std::fs::write(&rules, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();

        let db_path = home.join(".t3/userdata/statev2.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "create table projection_projects(project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads(
                     thread_id text primary key, project_id text, title text,
                     archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages(
                     message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads(
                     provider_thread_id text primary key, thread_id text, driver text, payload_json text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [open.display().to_string()]).unwrap();
            db.execute(
                "insert into orchestration_v2_projection_threads values ('t-child', 'p1', 'Child', null, null, '{}')",
                [],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_messages values ('m1', 't-child', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"lantern\"}')",
                [],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_threads values ('t-new-parent', 'p1', 'Secret Juniper Bay', null, null, '{}')",
                [],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_messages values ('m2', 't-new-parent', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"Juniper Bay\"}')",
                [],
            )
            .unwrap();
        }

        let mut settings = Settings::default();
        settings.serve.only_under = vec![open.display().to_string()];
        settings.serve.exclude_file = rules.display().to_string();
        settings.serve.sources = vec!["t3code".into()];
        settings.serve.hide_parents = true;
        settings.serve.totals = false;

        let env = Env { home, ..Env::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let mut gate = Gate::new(&engine, Some("t3code")).unwrap();
        gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();
        let fam = gate.family("t3code:t-child").unwrap();
        assert!(gate.check(&[fam], || 0, |_, _, _, n| *n += 1)[0].is_some());

        // Mid-request: `t-child` gets a new parent `t-new-parent` that is not in `fam`.
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute(
            "update orchestration_v2_projection_threads set payload_json = '{\"lineage\":{\"relationshipToParent\":\"subagent\",\"parentThreadId\":\"t-new-parent\"}}' where thread_id = 't-child'",
            [],
        )
        .unwrap();
        drop(db);
        assert!(
            gate.check(&[fam], || 0, |_, _, _, n| *n += 1)[0].is_none(),
            "new parent outside family mid-request must fail closed"
        );
        assert!(
            gate.check_family_fresh(fam, &gate.places(1)[0]).is_none(),
            "fresh check must also fail closed when parent changes mid-request"
        );
    }

    #[test]
    fn what_a_check_of_several_at_once_passed_passes_the_last_one() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let open = home.join("open");
        std::fs::create_dir_all(&open).unwrap();
        let rules = home.join("rules.toml");
        std::fs::write(&rules, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();

        let db_path = home.join(".t3/userdata/statev2.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "create table projection_projects(project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads(
                     thread_id text primary key, project_id text, title text,
                     archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages(
                     message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads(
                     provider_thread_id text primary key, thread_id text, driver text, payload_json text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [open.display().to_string()]).unwrap();
            for tid in ["t-1", "t-2"] {
                db.execute(
                    "insert into orchestration_v2_projection_threads values (?1, 'p1', 'Clean', null, null, '{}')",
                    [tid],
                )
                .unwrap();
                db.execute(
                    "insert into orchestration_v2_projection_messages values (?1, ?2, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"lantern\"}')",
                    [format!("m-{tid}"), tid.to_owned()],
                )
                .unwrap();
            }
        }
        let mut settings = Settings::default();
        settings.serve.only_under = vec![open.display().to_string()];
        settings.serve.exclude_file = rules.display().to_string();
        settings.serve.sources = vec!["t3code".into()];
        settings.serve.totals = false;

        let env = Env { home, ..Env::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let mut gate = Gate::new(&engine, Some("t3code")).unwrap();
        gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();

        let f1 = gate.family("t3code:t-1").unwrap();
        let f2 = gate.family("t3code:t-2").unwrap();
        let checked = gate.check(&[f1, f2], || 0, |_, _, _, n| *n += 1);
        assert!(checked[0].is_some() && checked[1].is_some());
        assert!([f1, f2].iter().all(|family| gate.check_family_fresh(*family, &gate.places(1)[0]).is_some()));
    }

    /// A refused open inside `Gate::told()` (batched `hear_all` worker thread) must
    /// never be lost: `Gate::check` must retry all affected families alone and return
    /// both visible families (or `was_fd_exhausted`), never silently dropping them.
    #[test]
    fn told_refusal_in_helper_retries_all_families_without_silent_loss() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let open = home.join("open");
        std::fs::create_dir_all(&open).unwrap();
        let rules = home.join("exclude.toml");
        std::fs::write(&rules, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();

        let db_path = home.join(".t3/userdata/statev2.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "create table projection_projects (project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads (thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages (message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads (thread_id text, driver text, payload_json text);
                 create table notes (thread_id text, body text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [open.display().to_string()]).unwrap();
            for tid in ["t-1", "t-2"] {
                db.execute(
                    "insert into orchestration_v2_projection_threads values (?1, 'p1', 'Clean', null, null, '{}')",
                    [tid],
                )
                .unwrap();
                db.execute(
                    "insert into orchestration_v2_projection_messages values (?1, ?2, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"lantern\"}')",
                    [format!("m-{tid}"), tid.to_owned()],
                )
                .unwrap();
                db.execute("insert into notes values (?1, 'wool')", [tid]).unwrap();
            }
        }
        let mut settings = Settings::default();
        settings.search.threads = 2;
        settings.serve.only_under = vec![open.display().to_string()];
        settings.serve.exclude_file = rules.display().to_string();
        settings.serve.sources = vec!["t3code".into()];
        settings.serve.totals = false;

        let env = Env { home, ..Env::default() };
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let ctx = Ctx::new(env, None);
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        let mut gate = Gate::new(&engine, Some("t3code")).unwrap();
        gate.survey(false, |_, _, _, _| false, || (), |_, _, _, _| ()).unwrap();

        let f1 = gate.family("t3code:t-1").unwrap();
        let f2 = gate.family("t3code:t-2").unwrap();
        // Skip the main-thread `uses_wal` open in `told()` (`listen_to_many`), then refuse
        // the worker thread's open so only the worker's `ctx` receives the refusal mark.
        crate::db::read(&db_path, None, |_| Ok(())).unwrap();
        crate::handles::drain_waiting();
        crate::handles::inject_emfile_under(&db_path, 1, 2);
        let checked = gate.check(&[f1, f2], || 0, |_, _, _, n| *n += 1);
        assert_eq!(crate::handles::injected_under(&db_path), (0, 0), "the control: they were refused");
        assert!(
            checked[0].is_some() && checked[1].is_some() && !gate.was_fd_exhausted(),
            "refusal inside told() must retry and keep both families, got checked={checked:?}, fd_exhausted={}",
            gate.was_fd_exhausted()
        );
    }
}
