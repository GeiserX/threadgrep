//! One conversation can be there several times: in two folders of its tool, or in an archive too.
//! The copies can differ in their folder and their origin. With a rule about these, a
//! conversation is shown only when every copy passes, also one that is not searched.

use crate::context::{Ctx, Lost};
use crate::engine::{Job, LATE_COPIES};
use crate::model::Conversation;
use crate::policy::Policy;
use crate::sources::{self, Ask, Configured, Link, Named, Names, Unit, alike, all_alike};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// After the time limit, a request may still take so long to learn which ids are in the files that
/// it did not read. The time counts from the limit, so all searches of the request share it.
const EXTRA: Duration = Duration::from_secs(1);

/// What a search without a list learns about all copies.
pub struct Copies<'a> {
    pub policy: &'a Policy,
    pub all: &'a [Configured],
    pub links: &'a HashMap<String, Link>,
    found: Mutex<Found>,
    /// Whether these folders pass. Many conversations have the same, and each look asks the disk.
    folders: Mutex<HashMap<(bool, Vec<String>), bool>>,
}

#[derive(Default)]
struct Found {
    /// The names with a copy that does not pass, or that cannot be read.
    barred: HashSet<String>,
    /// What says that something of a conversation was not read, when no whole name is known.
    like: Vec<(String, Named)>,
    /// Units that gave no message, or not every copy in them.
    silent: Vec<Silent>,
    /// Units that were read to their end.
    whole: HashSet<usize>,
    /// What each name of a conversation begins with, when all of these are barred. There can be
    /// thousands of files after that, and each would look at every name again.
    all_of: HashSet<String>,
}

struct Silent {
    /// Its place among the units that are searched.
    number: usize,
    has_skipped: bool,
    is_empty: bool,
}

/// The name of a copy in this unit that nobody could read. None when only its text tells the name.
pub fn unread(s: &Configured, unit: &Unit) -> Option<String> {
    s.adapter.id_in_name(unit).map(|id| format!("{}:{id}", s.adapter.id()))
}

/// The names of the conversations in a file whose own name can be wrong. Only its start is read.
/// None when there was no time for it.
pub fn ids_inside(s: &Configured, unit: &Unit, ctx: &Ctx) -> Option<BTreeSet<String>> {
    if !s.adapter.can_have_two_ids(Some(unit)) {
        return Some(BTreeSet::new());
    }
    if ctx.expired() {
        return None;
    }
    let part = ctx.quiet(None);
    sources::read(&*s.adapter, unit, &Ask { only_id: true, ..Ask::default() }, &part, &mut |_| ());
    ctx.absorb_fd_flags(&part);
    (!part.expired()).then(|| part.lost().own)
}

/// Whether this look at a unit gave nothing of the conversation that it stands for. A pack also has
/// subagents, and these say nothing about it.
fn is_silent(s: &Configured, unit: &Unit, given: &HashSet<String>) -> bool {
    let own = unit.pack.as_ref().and_then(|_| unread(s, unit));
    own.map_or(given.is_empty(), |own| !given.contains(&own))
}

/// What this look at a unit lost of the conversations that it did not give. One without any
/// message is not given: nothing says that its folder and its origin were read.
pub fn lost_whole(s: &Configured, ctx: &Ctx, given: &HashSet<String>) -> Vec<String> {
    let own = |name: &String| name.split_once(':').is_some_and(|(source, _)| source == s.adapter.id());
    ctx.lost().own.into_iter().filter(own).filter(|name| !given.contains(name)).collect()
}

/// What the path tells of the conversation in this file, when the file gave no message and
/// nothing says why. `part` is the look that `given` came from. Nobody can judge such a copy.
pub fn without_message(s: &Configured, unit: &Unit, part: &Ctx, given: &HashSet<String>) -> Option<Named> {
    if !is_silent(s, unit, given) || part.is_answered() || part.expired() {
        return None;
    }
    let named = s.adapter.named(unit)?;
    // A copy can have only what the caller has to ask for.
    let (quiet, mut hidden) = (part.quiet(None), HashSet::new());
    let ask = Ask { hidden: true, subagents: true, ..Ask::default() };
    sources::read(&*s.adapter, unit, &ask, &quiet, &mut |c| {
        if !c.messages.is_empty() {
            hidden.insert(c.key());
        }
    });
    is_silent(s, unit, &hidden).then_some(named)
}

impl<'a> Copies<'a> {
    pub fn new(policy: &'a Policy, all: &'a [Configured], links: &'a HashMap<String, Link>) -> Self {
        Self { policy, all, links, found: Mutex::default(), folders: Mutex::default() }
    }

    fn found(&self) -> std::sync::MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Something of these was not found while the folders were read.
    pub fn lose(&self, lost: Lost) {
        let mut found = self.found();
        found.barred.extend(lost.own);
        found.like.extend(lost.like);
    }

    fn bar(&self, names: impl IntoIterator<Item = String>) {
        self.found().barred.extend(names);
    }

    fn bars(&self, c: &Conversation) -> bool {
        let folders = (c.sure_folders().is_empty(), c.folders.clone());
        let known = self.folders.lock().unwrap_or_else(|e| e.into_inner()).get(&folders).copied();
        let is_outside = known.unwrap_or_else(|| {
            let is_outside = self.policy.check_folders(c).is_err();
            self.folders.lock().unwrap_or_else(|e| e.into_inner()).insert(folders, is_outside);
            is_outside
        });
        is_outside || self.policy.is_doubtful(c, self.links.get(&c.key()))
    }

    /// Reads one unit and judges each conversation in it before `sink` gets it.
    /// `number` is its place among the units that are searched.
    pub fn read(
        &self,
        (source, unit): &Job,
        ask: &Ask,
        ctx: &Ctx,
        number: Option<usize>,
        sink: &mut dyn FnMut(Conversation),
    ) {
        let s = &self.all[*source];
        // The text of such a unit alone tells whose copies it has, so nothing is left out. A
        // database also has records that nobody sees, and one of them can be a copy.
        let is_database = s.adapter.named(unit).is_none();
        let is_wider = is_database || !ask.subagents && s.adapter.id_in_name(unit).is_none();
        let wide = Ask { subagents: ask.subagents || is_wider, ..ask.clone() };
        let mut part = if is_wider { ctx.aside() } else { ctx.one() };
        part.gives_copies |= is_database;
        let mut given = HashSet::new();
        sources::read(&*s.adapter, unit, &wide, &part, &mut |c| {
            self.judge(&c, &mut given);
            if !c.gone {
                sink(c);
            }
        });
        if is_wider && part.has_warnings() {
            // The caller hears only of damage in what the request asks for.
            let again = ctx.one();
            sources::read(&*s.adapter, unit, ask, &again, &mut |_| ());
            ctx.absorb_fd_flags(&again);
        }
        self.bar(lost_whole(s, &part, &given));
        let (has_skipped, is_empty) = (part.has_skipped(), is_silent(s, unit, &given));
        match number {
            Some(number) if is_empty || has_skipped => {
                self.found().silent.push(Silent { number, has_skipped, is_empty });
            }
            None => {
                let named = without_message(s, unit, &part, &given);
                self.found().like.extend(named.map(|named| (s.adapter.id().to_owned(), named)));
            }
            Some(_) => {}
        }
        if !ctx.expired() {
            self.found().whole.extend(number);
        }
        ctx.absorb(&part, None);
    }

    /// The same for what an earlier search of this request has read and kept. What else the file
    /// said of a copy is in the names that the earlier search barred. Only a pack is not known to
    /// its end: this search can be the first one that finds a subagent with a copy in it.
    pub fn again(
        &self,
        (source, unit): &Job,
        known: Vec<Conversation>,
        number: usize,
        sink: &mut dyn FnMut(Conversation),
    ) {
        let mut given = HashSet::new();
        for c in known {
            self.judge(&c, &mut given);
            sink(c);
        }
        let mut found = self.found();
        let (has_skipped, is_empty) = (unit.pack.is_some(), is_silent(&self.all[*source], unit, &given));
        if is_empty || has_skipped {
            found.silent.push(Silent { number, has_skipped, is_empty });
        }
        found.whole.insert(number);
    }

    fn judge(&self, c: &Conversation, given: &mut HashSet<String>) {
        if self.bars(c) {
            self.bar([c.key()]);
        }
        if !c.messages.is_empty() {
            given.insert(c.key());
        }
    }

    /// Reads the copies that were not searched, when they can belong to one of these names, and
    /// gives every name that must not be shown. Nobody hears of damage in them, because it
    /// would tell that there is something.
    pub fn finish(
        self,
        jobs: &[Job],
        rest: Vec<Job>,
        names: &HashSet<String>,
        threads: usize,
        ctx: &Ctx,
    ) -> HashSet<String> {
        let (silent, whole) = {
            let mut found = self.found();
            (std::mem::take(&mut found.silent), std::mem::take(&mut found.whole))
        };
        let mut extra = ctx.quiet(None);
        extra.deadline = ctx.deadline.map(|end| end + EXTRA);
        // A disk can change how the name of a file is written.
        let forms: HashSet<String> = names.iter().map(|name| alike(name)).collect();
        let table = Names::new(names);
        // What there was no time for can be a copy of these.
        let late = jobs.iter().enumerate().filter(|(i, _)| !whole.contains(i));
        late.for_each(|(_, job)| self.bar_unread(job, names, &extra));
        let silent = silent.into_iter().map(|silent| (&jobs[silent.number], silent));
        // Without a name in its path and without a message, nobody knows whose copy it is.
        let is_named = |(i, unit): &Job| {
            let adapter = &self.all[*i].adapter;
            adapter.named(unit).is_some_and(|named| !named.of(adapter.id(), &table).is_empty())
        };
        // A pack was read up to the end of its transcript. The subagents come after it.
        let with_agents: HashSet<&str> =
            names.iter().filter_map(|name| name.split_once(":agent-")).map(|(source, _)| source).collect();
        let has_subagent = |i: usize| with_agents.contains(self.all[i].adapter.id());
        let silent = silent.filter(|(job, silent)| match job.1.pack {
            Some(_) if !silent.is_empty => has_subagent(job.0),
            _ => silent.has_skipped || is_named(job),
        });
        let silent = silent.map(|(job, _)| job);
        let sources: HashSet<&str> = names.iter().filter_map(|n| n.split_once(':')).map(|(s, _)| s).collect();
        let mut quiet = ctx.quiet(None);
        quiet.gives_copies = true;
        let can_be = |(i, unit): &Job| match unread(&self.all[*i], unit) {
            Some(name) => forms.contains(&alike(&name)) || unit.pack.is_some() && has_subagent(*i),
            None => sources.contains(self.all[*i].adapter.id()),
        };
        // To know what else such a file holds, it must be opened, and there can be thousands.
        let has_other = |(i, unit): &Job| {
            let s = &self.all[*i];
            sources.contains(s.adapter.id()) && s.adapter.can_have_two_ids(Some(unit))
        };
        let holds_one = |(i, unit): &Job| {
            let ids = ids_inside(&self.all[*i], unit, &quiet);
            ids.is_none_or(|ids| ids.iter().any(|id| forms.contains(&alike(id))))
        };
        let todo: Vec<&Job> = rest.iter().chain(silent).filter(|job| can_be(job) || has_other(job)).collect();
        let ask = Ask { subagents: true, ..Ask::default() };
        let next = AtomicUsize::new(0);
        let work = || {
            while let Some(job) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                if !quiet.expired() && (can_be(job) || holds_one(job)) {
                    self.read(job, &ask, &quiet, None, &mut |_| ());
                }
                if quiet.expired() {
                    // Half a copy does not name all of its folders.
                    self.bar_unread(job, names, &extra);
                }
            }
            // A file that the system refused is no copy without a message: the whole search runs again.
            quiet.pass_on_fd_flags();
        };
        std::thread::scope(|scope| {
            (1..threads.min(todo.len())).for_each(|_| {
                // A thread that the system refuses only makes this slower.
                let _ = std::thread::Builder::new().spawn_scoped(scope, work);
            });
            work();
        });
        ctx.absorb_fd_flags(&quiet);
        ctx.absorb_fd_flags(&extra);
        if ctx.expired() && extra.expired() {
            // Also when no such conversation was found, or the answer would tell that one was.
            let searched: HashSet<usize> = jobs.iter().map(|(i, _)| *i).collect();
            let tools = searched.into_iter().map(|i| &self.all[i].adapter).filter(|a| a.can_have_two_ids(None));
            tools.map(|a| a.id()).for_each(|tool| ctx.note(tool, LATE_COPIES, None, 1));
        }
        let found = self.found.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut barred = found.barred;
        barred.extend(found.like.iter().flat_map(|(source, named)| named.of(source, &table)));
        let others: Vec<String> = all_alike(names.iter(), barred.iter()).cloned().collect();
        barred.extend(others);
        barred
    }

    /// There was no time for this unit, so each of these names that it can hold is barred.
    fn bar_unread(&self, (source, unit): &Job, names: &HashSet<String>, extra: &Ctx) {
        let s = &self.all[*source];
        let mut start = format!("{}:", s.adapter.id());
        if let Some((name, ids)) = unread(s, unit).zip(ids_inside(s, unit, extra)) {
            self.bar(ids.into_iter().chain([name]));
            if unit.pack.is_none() {
                return;
            }
            start.push_str("agent-");
        }
        if self.found().all_of.insert(start.clone()) {
            self.bar(names.iter().filter(|n| n.starts_with(&start)).cloned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::context::Env;

    /// What there was no time for can be a copy that does not pass.
    #[test]
    fn a_copy_that_was_not_read_in_time_hides() {
        let home = tempfile::tempdir().unwrap();
        let at = home.path().join(".claude/projects/p/one.jsonl");
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        let line = r#"{"type":"user","sessionId":"one","message":{"role":"user","content":"a lantern"}}"#;
        std::fs::write(&at, format!("{line}\n")).unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        let settings = Settings::default();
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let all = sources::configured(&settings, &env);
        let links = HashMap::new();
        let names: HashSet<String> = ["claude:one", "claude:two"].map(str::to_owned).into();
        for (is_late, is_searched) in [(false, true), (true, true), (true, false)] {
            let ctx = Ctx::new(env.clone(), is_late.then(std::time::Instant::now));
            let quiet = Ctx::new(env.clone(), None);
            let walk = |s: &Configured| s.units(&quiet, &mut HashSet::new());
            let jobs: Vec<Job> =
                all.iter().enumerate().flat_map(|(i, s)| walk(s).into_iter().map(move |u| (i, u))).collect();
            assert_eq!(jobs.len(), 1);
            let copies = Copies::new(&policy, &all, &links);
            let (jobs, rest) = if is_searched { (jobs, vec![]) } else { (vec![], jobs) };
            if !is_late {
                copies.read(&jobs[0], &Ask::default(), &ctx, Some(0), &mut |_| ());
            }
            let barred = copies.finish(&jobs, rest, &names, 2, &ctx);
            let want: HashSet<String> = is_late.then(|| "claude:one".to_owned()).into_iter().collect();
            assert_eq!(barred, want, "{is_late}, {is_searched}");
        }
    }

    /// A pack can have a copy of any subagent in it, and a Codex file one of the id inside.
    #[test]
    fn what_else_an_unread_file_can_hold_is_barred() {
        let home = tempfile::tempdir().unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        let settings = Settings::default();
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let (all, links) = (sources::configured(&settings, &env), HashMap::new());
        let [a, b] = [1, 2].map(|n| format!("00000000-0000-4000-8000-00000000000{n}"));
        let path = home.path().join(format!("rollout-{a}.jsonl"));
        std::fs::write(&path, format!(r#"{{"type":"session_meta","payload":{{"id":"{b}"}}}}{}"#, '\n')).unwrap();
        let job = |source: &str, path: std::path::PathBuf, is_pack: bool| -> Job {
            let pack = is_pack.then(|| sources::Packed { file: path.clone(), open: None });
            let (root, place) = (home.path().to_owned(), sources::Place::Default);
            let unit = Unit {
                path,
                root,
                place,
                size: 1,
                changed: 0,
                pack,
                listed: Default::default(),
                ways: vec![],
                is_archived: false,
                tool: Default::default(),
            };
            (all.iter().position(|s| s.adapter.id() == source).unwrap(), unit)
        };
        let of = |all: &[&str]| -> HashSet<String> { all.iter().map(|name| (*name).to_owned()).collect() };
        let codex = [a, b].map(|id| format!("codex:{id}"));
        let names = of(&[
            "claude:one",
            "claude:two",
            "claude:caf\u{e9}",
            "claude:agent-x",
            "codex:agent-x",
            "codex:c",
            &codex[0],
            &codex[1],
        ]);
        let ctx = Ctx::new(env.clone(), Some(std::time::Instant::now()));
        for (job, want) in [
            (job("claude", home.path().join("one.jsonl"), true), of(&["claude:one", "claude:agent-x"])),
            (job("claude", home.path().join("one.jsonl"), false), of(&["claude:one"])),
            // A disk can change the case or the accents of a name.
            (job("claude", home.path().join("ONE.jsonl"), false), of(&["claude:one"])),
            (job("claude", home.path().join("cafe\u{301}.jsonl"), false), of(&["claude:caf\u{e9}"])),
            (job("codex", path, false), of(&[&codex[0], &codex[1]])),
        ] {
            for is_searched in [true, false] {
                let (jobs, rest) = if is_searched { (vec![job.clone()], vec![]) } else { (vec![], vec![job.clone()]) };
                let barred = Copies::new(&policy, &all, &links).finish(&jobs, rest, &names, 2, &ctx);
                let is_pack = job.1.pack.is_some();
                assert_eq!(
                    barred.intersection(&names).cloned().collect::<HashSet<_>>(),
                    want,
                    "{is_searched}, {is_pack}"
                );
            }
        }
    }

    /// When the time is over, there can be as many files as conversations.
    #[test]
    fn what_was_not_read_in_time_is_compared_once_for_each_name() {
        let home = tempfile::tempdir().unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        let settings = Settings::default();
        let policy = Policy::new(&settings.serve, &env).unwrap();
        let (all, links) = (sources::configured(&settings, &env), HashMap::new());
        const MANY: usize = 300;
        let source = all.iter().position(|s| s.adapter.id() == "claude").unwrap();
        let job = |n: usize| -> Job {
            let (path, root) = (home.path().join(format!("S{n}.jsonl")), home.path().to_owned());
            let place = sources::Place::Default;
            (
                source,
                Unit {
                    path,
                    root,
                    place,
                    size: 1,
                    changed: 0,
                    pack: None,
                    listed: Default::default(),
                    ways: vec![],
                    is_archived: false,
                    tool: Default::default(),
                },
            )
        };
        let names: HashSet<String> = (0..MANY).map(|n| format!("claude:s{n}")).collect();
        let ctx = Ctx::new(env.clone(), Some(std::time::Instant::now()));
        for is_searched in [true, false] {
            let some: Vec<Job> = (0..MANY).map(job).collect();
            let (jobs, rest) = if is_searched { (some, vec![]) } else { (vec![], some) };
            sources::ALIKE.set(0);
            let barred = Copies::new(&policy, &all, &links).finish(&jobs, rest, &names, 1, &ctx);
            assert!(names.is_subset(&barred), "{is_searched}");
            let steps = sources::ALIKE.get();
            assert!((1..=10 * MANY).contains(&steps), "{is_searched}: {steps} steps");
        }
    }

    /// Only the start of a file is read for the ids in it, whatever kind of lines it has.
    #[test]
    fn a_codex_file_is_not_read_to_its_end_for_its_ids() {
        let home = tempfile::tempdir().unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        let all = sources::configured(&Settings::default(), &env);
        let codex = all.iter().find(|s| s.adapter.id() == "codex").unwrap();
        let [a, b] = [1, 2].map(|n| format!("00000000-0000-4000-8000-00000000000{n}"));
        let path = home.path().join(format!("rollout-{a}.jsonl"));
        let meta = format!(r#"{{"type":"session_meta","payload":{{"id":"{b}"}}}}"#);
        for line in [
            // Versions of early 2025 had no `payload`.
            r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"a lantern"}]}"#,
            r#"{"type":"response_item","payload":7}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[]}}"#,
            "no record",
        ] {
            for (before, count) in [(0, 2), (50, 2), (5000, 0)] {
                std::fs::write(&path, format!("{}{meta}\n", format!("{line}\n").repeat(before))).unwrap();
                let (root, place) = (home.path().to_owned(), sources::Place::Default);
                let path = path.clone();
                let unit = Unit {
                    path,
                    root,
                    place,
                    size: 1,
                    changed: 0,
                    pack: None,
                    listed: Default::default(),
                    ways: vec![],
                    is_archived: false,
                    tool: Default::default(),
                };
                let ids = ids_inside(codex, &unit, &Ctx::new(env.clone(), None)).unwrap();
                assert_eq!(ids.len(), count, "{before} times {line}: {ids:?}");
            }
        }
    }
}
