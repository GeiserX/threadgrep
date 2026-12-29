//! What must stay true when `serve` gets a memory on disk, a looser search or profiles.
//!
//! Each test asks the program without any memory and with each of [`modes`], and
//! compares the bytes of the answers. To test a new index, add it to `modes` or run
//!
//! ```sh
//! THREADGREP_CONDITIONS='--set index.folder={dir}' cargo test --test conditions
//! ```
//!
//! `{dir}` is a folder of its own that is not there yet. `THREADGREP_CONDITIONS_FILL`
//! holds the arguments of a command that fills it, when `serve` does not do so itself.
//! It runs before each request that may be answered from the index.
//!
//! All names and conversations are invented.

mod common;

use common::{Home, claude};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, SystemTime};

const WORD: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const OTHER: &str = "[[terms]]\nwords = [\"nobody wrote this\"]\n";
const T3: &str = ".t3/userdata/statev2.sqlite";
const MAIN: &str = "00000000-aaaa-4bbb-8ccc-000000000001";

struct Mode {
    name: &'static str,
    args: Vec<String>,
    fill: Vec<String>,
    dir: PathBuf,
    /// A changed byte in it must be noticed. The cache of today notices only what is no JSON.
    has_checksum: bool,
    /// It holds no text, and is never made in a folder that is searched.
    is_index: bool,
}

fn modes(base: &Path) -> Vec<Mode> {
    let words = |text: &str, dir: &Path| {
        text.split_whitespace().map(|a| a.replace("{dir}", dir.to_str().unwrap())).collect::<Vec<_>>()
    };
    let env = |name| std::env::var(name).unwrap_or_default();
    let mode = |name, args: &str, fill: &str, has_checksum| {
        let dir = base.join(name);
        let is_index = args.contains("index");
        Mode { name, args: words(args, &dir), fill: words(fill, &dir), dir, has_checksum, is_index }
    };
    let mut all =
        vec![mode("cache", "--set serve.cache={dir}", "", false), mode("index", "--set serve.index={dir}", "", true)];
    let own = env("THREADGREP_CONDITIONS");
    if !own.is_empty() {
        all.push(mode("own", &own, &env("THREADGREP_CONDITIONS_FILL"), true));
    }
    all
}

struct Rig {
    home: Home,
    /// Outside the home, so that it can be compared before and after.
    base: tempfile::TempDir,
    modes: Vec<Mode>,
}

impl Rig {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        Self { home: Home::new(), modes: modes(base.path()), base }
    }

    fn list(&self, rules: &str) -> String {
        let path = self.base.path().join("list.toml");
        std::fs::write(&path, rules).unwrap();
        path.display().to_string()
    }

    /// The answer without a memory. With one, it must have the same bytes.
    fn raw(&self, args: &[&str], ask: &Value) -> String {
        let plain = self.home.serve_raw(args, ask.to_string().as_bytes()).out;
        for m in &self.modes {
            let out = self.with(m, args, ask);
            assert_eq!(out, plain, "{} differs with {args:?} {ask}", m.name);
        }
        plain
    }

    fn with(&self, m: &Mode, args: &[&str], ask: &Value) -> String {
        if !m.fill.is_empty() {
            let fill: Vec<&str> = m.fill.iter().map(String::as_str).collect();
            let run = self.home.run(&fill);
            assert_eq!(run.code, 0, "{} could not be filled: {run:?}", m.name);
        }
        let own = m.args.iter().map(String::as_str);
        self.home.serve_raw(&own.chain(args.iter().copied()).collect::<Vec<_>>(), ask.to_string().as_bytes()).out
    }

    /// The ids that a search finds, with the list and the arguments.
    fn found(&self, rules: &str, more: &[&str]) -> Vec<String> {
        let list = self.list(rules);
        let args = [&["--exclude-file", list.as_str()], more].concat();
        let all = ids(&self.raw(&args, &search(json!({}))));
        // The cache of today is read only for a transcript that the request leaves out.
        let some = ids(&self.raw(&args, &search(json!({"subagents": false}))));
        assert!(some.iter().all(|id| all.contains(id)), "{some:?} {all:?}");
        all
    }

    /// Fills the memories, and makes sure that they are used from now on.
    fn warm(&self, rules: &str, more: &[&str]) -> Vec<String> {
        settle();
        self.found(rules, more);
        let found = self.found(rules, more);
        for m in &self.modes {
            let is_full = |f: &PathBuf| f.metadata().is_ok_and(|m| m.len() > 0);
            let has_any = if m.is_index { !entries(&m.dir).is_empty() } else { files(&m.dir).iter().any(is_full) };
            assert!(has_any, "the control: {} remembers nothing", m.name);
        }
        // A database is never in an index.
        if found.iter().any(|id| id.starts_with("claude:")) {
            self.reuses(rules, more, &found);
        }
        found
    }

    /// Makes sure that a search believes an index: one that knows no lines finds less.
    fn reuses(&self, rules: &str, more: &[&str], found: &[String]) {
        let list = self.list(rules);
        let args = [&["--exclude-file", list.as_str()], more].concat();
        for m in self.modes.iter().filter(|m| m.is_index) {
            let file = m.dir.join(".threadgrep-index/lines.index");
            let good = std::fs::read(&file).unwrap();
            std::fs::write(&file, without_lines(&good)).unwrap();
            let less = ids(&self.with(m, &args, &search(json!({}))));
            std::fs::write(&file, good).unwrap();
            assert!(less.len() < found.len(), "the control: {} is not used: {less:?} {found:?}", m.name);
        }
    }

    fn agent(&self, name: &str, folder: &str, said: &[&str]) -> PathBuf {
        self.home.write(&format!(".claude/projects/p/{MAIN}/subagents/agent-{name}.jsonl"), agent(MAIN, folder, said))
    }
}

/// A file that has just changed is never remembered.
fn settle() {
    std::thread::sleep(Duration::from_millis(2100));
}

fn search(more: Value) -> Value {
    let mut ask = json!({"queries": ["lantern"], "subagents": true, "limit": 100});
    for (key, value) in more.as_object().unwrap() {
        ask[key] = value.clone();
    }
    json!({"version": 1, "search": ask})
}

fn ids(out: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(out).unwrap();
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let weak = v["search"]["weak"].as_array().into_iter().flatten();
    let mut all: Vec<String> = all.iter().chain(weak).map(|c| c["ref"].as_str().unwrap().to_owned()).collect();
    all.sort();
    all
}

fn agent(main: &str, folder: &str, said: &[&str]) -> String {
    let lines = claude(folder, said);
    let lines = lines.lines().map(|line| {
        let mut line: Value = serde_json::from_str(line).unwrap();
        line["sessionId"] = main.into();
        line["isSidechain"] = true.into();
        format!("{line}\n")
    });
    lines.collect()
}

fn files(dir: &Path) -> Vec<PathBuf> {
    if dir.is_dir() { common::snapshot(dir).into_iter().map(|(path, _)| path).collect() } else { vec![] }
}

/// What an index says about each transcript, by the key of the transcript.
fn entries(dir: &Path) -> BTreeMap<u64, Vec<u8>> {
    let bytes = std::fs::read(dir.join(".threadgrep-index/lines.index")).unwrap_or_default();
    let number = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let (mut out, mut at) = (BTreeMap::new(), 24);
    while at < bytes.len() {
        let end = at + 24 + number(at + 16) as usize;
        assert!(out.insert(number(at), bytes[at..end].to_vec()).is_none(), "a transcript is in it twice");
        at = end;
    }
    out
}

/// The same index with good checksums, whose entries name no line of their transcripts.
fn without_lines(good: &[u8]) -> Vec<u8> {
    let step = |h: u64, b: &u8| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    let sum =
        |parts: [&[u8]; 2]| parts.iter().fold(0xcbf2_9ce4_8422_2325, |h, part| step(part.iter().fold(h, step), &0xff));
    let (mut out, mut at) = (good[..24].to_vec(), 24);
    while at < good.len() {
        let len = u64::from_le_bytes(good[at + 16..at + 24].try_into().unwrap()) as usize;
        let (key, body) = (&good[at..at + 8], &good[at + 24..at + 24 + len]);
        assert_eq!(good[at + 8..at + 16], sum([key, body]).to_le_bytes(), "the control: this is the checksum");
        // The state of the file, and the length of its longest line.
        let end = 57 + body[56..].iter().position(|b| *b < 0x80).unwrap();
        out.extend([key, &sum([key, &body[..end]]).to_le_bytes(), &(end as u64).to_le_bytes(), &body[..end]].concat());
        at += 24 + len;
    }
    out
}

fn holds(dir: &Path, word: &str) -> bool {
    let word = word.to_lowercase();
    dir.is_dir()
        && common::snapshot(dir).iter().any(|(_, bytes)| String::from_utf8_lossy(bytes).to_lowercase().contains(&word))
}

/// Makes a T3 Code database with these threads: id, title and text.
fn threads(home: &Home, path: &str, all: &[[&str; 3]]) -> Connection {
    let path = home.path(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text,
             archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text,
             created_at text, payload_json text);
         create table orchestration_v2_projection_provider_threads(thread_id text, driver text, payload_json text);
         insert into projection_projects values('p', '/w/open');",
    )
    .unwrap();
    for thread in all {
        add(&db, thread);
    }
    db
}

fn add(db: &Connection, [id, title, text]: &[&str; 3]) {
    let sql = "insert into orchestration_v2_projection_threads values(?1, 'p', ?2, null, null, '{}')";
    db.execute(sql, [id, title]).unwrap();
    let sql = "insert into orchestration_v2_projection_messages values(?1, ?1, 'user', '2030-01-02T10:00:00Z', ?2)";
    db.execute(sql, [*id, &json!({"text": text}).to_string()]).unwrap();
}

// What a hidden conversation must not change.

const QUERIES: [&str; 14] = [
    "lantern",
    "lanterns",
    "lanterm",
    "lantern harbour",
    "copper kettle",
    "coper ketle",
    "zeppelin",
    "zepelin",
    "var",
    "/var/secretplace",
    "secretplace",
    "share",
    "toolword",
    "how do ships find the coast at night",
];

/// A folder that is there on every computer, as strict mode and `only-under` need one.
const OPEN: &str = "/usr/share";

fn visible(home: &Home) {
    home.claude(MAIN, OPEN, &["we lit the lanterns", "near the old harbour", "and went home"]);
    home.claude("v2", "/usr/share/deep", &["one lantern in the harbour", "a copper pot"]);
    home.claude("v3", OPEN, &["a kettle without a lid", "the lantern was blue"]);
    home.claude("v4", OPEN, &["a light on the coast guides the ships at night"]);
    home.write(
        &format!(".claude/projects/p/{MAIN}/subagents/agent-ok.jsonl"),
        agent(MAIN, OPEN, &["a lantern for the subagent"]),
    );
    threads(home, T3, &[["t-ok", "Harbour lights", "a lantern in a thread"]]);
}

/// A transcript that says `more` and every word of the queries.
fn loud(folder: &str, more: &str) -> String {
    let text = format!("lantern lanterns harbour copper kettle zeppelin zeppelin zeppelin ships coast night {more}");
    claude(folder, &[&text, "lantern harbour zeppelin copper kettle"])
}

type Hide = fn(&Home, usize);

/// How something can be hidden: the name, the rules, the arguments, and what adds it.
fn ways() -> Vec<(&'static str, String, Vec<&'static str>, Hide)> {
    vec![
        ("word", WORD.into(), vec![], |home, n| {
            home.write(&format!(".claude/projects/p/hidden-{n}.jsonl"), loud(OPEN, "Juniper Bay"));
        }),
        ("tool text", WORD.into(), vec![], |home, n| {
            let block = json!({"type": "tool_result", "tool_use_id": "x", "content": "toolword Juniper Bay"});
            let line = json!({"type": "user", "cwd": OPEN, "timestamp": "2030-01-02T11:00:00.000Z",
                "message": {"role": "user", "content": [block]}});
            let text = format!("{}{line}\n", loud(OPEN, ""));
            home.write(&format!(".claude/projects/p/hidden-{n}.jsonl"), text);
        }),
        ("folder", "folders = [\"/var/secretplace\"]\n".into(), vec![], |home, n| {
            home.write(&format!(".claude/projects/p/hidden-{n}.jsonl"), loud("/var/secretplace", ""));
        }),
        ("title", "titles = [\"*Juniper Bay*\"]\n".into(), vec![], |home, n| {
            let id = format!("hidden-{n}");
            let title = json!({"type": "custom-title", "customTitle": "lantern Juniper Bay", "sessionId": id});
            home.write(&format!(".claude/projects/p/{id}.jsonl"), format!("{}{title}\n", loud(OPEN, "")));
        }),
        ("subagent with the word of a hidden one", WORD.into(), vec![], |home, n| {
            home.write(&format!(".claude/projects/p/hidden-{n}.jsonl"), loud(OPEN, ""));
            home.write(
                &format!(".claude/projects/p/hidden-{n}/subagents/agent-h{n}.jsonl"),
                agent(&format!("hidden-{n}"), OPEN, &["Juniper Bay"]),
            );
        }),
        // Here the parent stays visible. Nothing in the answer may come from the subagent.
        ("subagent in a hidden folder", OTHER.into(), vec!["--only-under", OPEN], |home, n| {
            home.write(
                &format!(".claude/projects/p/{MAIN}/subagents/agent-h{n}.jsonl"),
                agent(MAIN, "/var/secretplace", &["zeppelin zeppelin lantern copper kettle", "toolword lantern"]),
            );
        }),
        ("subagents are off", OTHER.into(), vec!["--no-subagents"], |home, n| {
            home.write(
                &format!(".claude/projects/p/{MAIN}/subagents/agent-h{n}.jsonl"),
                agent(MAIN, OPEN, &["zeppelin zeppelin lantern copper kettle", "toolword lantern"]),
            );
        }),
        ("thread", WORD.into(), vec![], |home, n| {
            let db = Connection::open(home.path(T3)).unwrap();
            add(&db, &[&format!("hidden-{n}"), "zeppelin lantern", "lantern copper kettle zeppelin Juniper Bay"]);
        }),
        ("strict", OTHER.into(), vec!["--strict"], |home, n| {
            home.write(&format!(".claude/projects/p/hidden-{n}.jsonl"), loud("not/a/known/place", ""));
        }),
        // Tool text that the caller may not ask for.
        ("no hidden text", OTHER.into(), vec!["--no-hidden"], |home, n| {
            let block = json!({"type": "tool_result", "tool_use_id": "x", "content": "toolword zeppelin lantern"});
            let line = json!({"type": "user", "cwd": OPEN, "timestamp": "2030-01-02T10:00:00.000Z",
                "message": {"role": "user", "content": [block]}});
            let path = home.path(".claude/projects/p/v4.jsonl");
            let text = std::fs::read_to_string(&path).unwrap();
            if n == 0 {
                std::fs::write(path, format!("{text}{line}\n")).unwrap();
            }
        }),
        ("one message", format!("{WORD}hide = \"messages\"\n"), vec![], |home, n| {
            let path = home.path(".claude/projects/p/v3.jsonl");
            let text = std::fs::read_to_string(&path).unwrap();
            let line = json!({"type": "user", "cwd": OPEN, "timestamp": "2030-01-02T10:01:00.000Z",
                "message": {"role": "user", "content": "zeppelin harbour copper kettle Juniper Bay"}});
            if n == 0 {
                std::fs::write(path, format!("{text}{line}\n")).unwrap();
            }
        }),
    ]
}

/// The answers for a home with hidden conversations and for one without them.
fn twins(count: usize, queries: &[&str], is_part: impl Fn(usize) -> bool) {
    let part = ways().into_iter().enumerate().filter(|(i, _)| is_part(*i));
    for (_, (name, rules, args, hide)) in part {
        let (with, without) = (Rig::new(), Rig::new());
        visible(&with.home);
        visible(&without.home);
        (0..count).for_each(|n| hide(&with.home, n));
        settle();
        let mut hits = 0;
        // The second time from what is remembered.
        for _ in 0..2 {
            for query in queries {
                for more in [
                    json!({}),
                    json!({"limit": 2, "hits": 1}),
                    json!({"subagents": false, "hits": 50}),
                    json!({"hidden": true}),
                    json!({"scoring": {"context_weight": 0.9, "typos": true}}),
                ] {
                    let mut ask = search(more);
                    ask["search"]["queries"] = json!([query]);
                    let answer = |rig: &Rig| {
                        let list = rig.list(&rules);
                        rig.raw(&[&["--exclude-file", list.as_str()], &args[..]].concat(), &ask)
                    };
                    let (a, b) = (answer(&with), answer(&without));
                    assert_eq!(a, b, "{name}, {count}: something hidden changes the answer to {ask}");
                    hits += ids(&a).len();
                }
            }
        }
        assert!(hits > 0, "the control: {name} finds something");
        // Without the rule, the twin is another one.
        let all = |rig: &Rig| rig.home.serve_raw(&[], search(json!({"hidden": true})).to_string().as_bytes()).out;
        assert_ne!(all(&with), all(&without), "the control: {name} hides something");
    }
}

/// One test for each part of the ways, so that they run at the same time.
macro_rules! parts {
    ($($name:ident $part:literal)*) => {$(
        #[test]
        fn $name() {
            twins(1, &QUERIES, |i| i % 6 == $part);
        }
    )*};
}
parts! {
    hidden_conversations_change_no_byte_0 0
    hidden_conversations_change_no_byte_1 1
    hidden_conversations_change_no_byte_2 2
    hidden_conversations_change_no_byte_3 3
    hidden_conversations_change_no_byte_4 4
    hidden_conversations_change_no_byte_5 5
}

#[test]
fn many_hidden_conversations_change_no_byte_1() {
    twins(60, &["lantern", "zepelin"], |i| i % 2 == 0);
}

#[test]
fn many_hidden_conversations_change_no_byte_2() {
    twins(60, &["lantern", "zepelin"], |i| i % 2 == 1);
}

/// With few matches, their messages are the sample that says how rare a word is. Here two
/// records have only the rare word, and enter the answer by a second look with that sample.
/// `min_share` is set to the last value with which they do. One message more or less in the
/// sample then takes them out, or lets them in with the next value.
fn samples(count: usize, is_part: impl Fn(usize) -> bool) {
    let part = ways().into_iter().enumerate().filter(|(i, _)| is_part(*i));
    for (_, (name, rules, args, hide)) in part {
        let (with, without) = (Rig::new(), Rig::new());
        for rig in [&with, &without] {
            visible(&rig.home);
            rig.home.claude("crowd", OPEN, &["harbour lantern copper kettle"; 20]);
            rig.home.claude("rare", OPEN, &["a zeppelin"]);
            // This one is read again after the search, and gets its score there.
            let db = Connection::open(rig.home.path(T3)).unwrap();
            add(&db, &["rare", "a thread", "a zeppelin"]);
        }
        (0..count).for_each(|n| hide(&with.home, n));
        settle();
        let ask = |share: f64| {
            let queries = ["harbour lantern copper kettle zeppelin"];
            search(json!({"queries": queries, "scoring": {"min_share": share}}))
        };
        let list = [&with, &without].map(|rig| rig.list(&rules));
        let args = |i: usize| [&["--exclude-file", list[i].as_str()], &args[..]].concat();
        let rare = |out: &str| ids(out).iter().filter(|id| id.ends_with(":rare")).count();
        // Two rules leave only things in a real folder, so not the thread.
        let all = rare(&without.home.serve_raw(&args(1), ask(0.01).to_string().as_bytes()).out);
        assert_eq!(all, if args(1).iter().any(|a| ["--strict", "--only-under"].contains(a)) { 1 } else { 2 }, "{name}");
        let (mut most, mut over) = (0.0, 1.0);
        for _ in 0..24 {
            let share = (most + over) / 2.0;
            let out = without.home.serve_raw(&args(1), ask(share).to_string().as_bytes()).out;
            *(if rare(&out) == all { &mut most } else { &mut over }) = share;
        }
        // With the usual size of a store in place of the sample, it is about 0.25.
        assert!((0.35..0.7).contains(&most), "the control: {name} needs the sample, {most}");
        for (share, want) in [(most, all), (over, 0)] {
            let (a, b) = (with.raw(&args(0), &ask(share)), without.raw(&args(1), &ask(share)));
            assert_eq!(
                (rare(&a), rare(&b)),
                (want, want),
                "{name}, {count}: something hidden is in the sample, {share}"
            );
            assert_eq!(a, b, "{name}, {count}");
        }
    }
}

#[test]
fn one_hidden_conversation_is_not_in_the_sample() {
    samples(1, |i| i % 2 == 0);
}

#[test]
fn another_hidden_conversation_is_not_in_the_sample() {
    samples(1, |i| i % 2 == 1);
}

/// More than the search looks for, so that it could also take them for enough matches.
#[test]
fn many_hidden_conversations_are_not_in_the_sample_1() {
    samples(320, |i| i % 2 == 0);
}

#[test]
fn many_hidden_conversations_are_not_in_the_sample_2() {
    samples(320, |i| i % 2 == 1);
}

/// A store with only hidden conversations answers like an empty one, and `show`
/// says the same about a hidden one as about one that is not there.
#[test]
fn only_hidden_conversations_are_like_none() {
    let (full, empty) = (Rig::new(), Rig::new());
    full.home.write(".claude/projects/p/hidden.jsonl", loud("/w/open", "Juniper Bay"));
    std::fs::create_dir_all(empty.home.path(".claude/projects/p")).unwrap();
    settle();
    for _ in 0..2 {
        for query in QUERIES {
            let ask = json!({"version": 1, "search": {"queries": [query], "hidden": true}});
            let answer = |rig: &Rig| rig.raw(&["--exclude-file", &rig.list(WORD)], &ask);
            assert_eq!(answer(&full), answer(&empty), "{query}");
        }
        let show =
            |id: &str| full.raw(&["--exclude-file", &full.list(WORD)], &json!({"version": 1, "show": {"ref": id}}));
        assert_eq!(show("claude:hidden").replace("hidden", "nobody"), show("claude:nobody"));
    }
}

// What the memory may decide.

/// The same memory with one list after another. Nothing old may count.
#[test]
fn a_changed_rule_counts_at_once() {
    let rig = Rig::new();
    visible(&rig.home);
    rig.home.claude("bay", "/w/open", &["a lantern", "in Juniper Bay"]);
    rig.home.claude("shut", "/w/shut", &["a lantern"]);
    let has = |found: &[String], id: &str| found.contains(&format!("claude:{id}"));
    let all = rig.warm(OTHER, &[]);
    assert!(has(&all, "bay") && has(&all, "shut"));
    for _ in 0..2 {
        let found = rig.found(WORD, &[]);
        assert!(!has(&found, "bay") && has(&found, "shut"), "{found:?}");
        rig.reuses(WORD, &[], &found);
        let found = rig.found("folders = [\"/w/shut\"]\n", &[]);
        assert!(has(&found, "bay") && !has(&found, "shut"), "{found:?}");
        let found = rig.found("[[terms]]\npatterns = [\"juniper.bay\"]\n", &[]);
        assert!(!has(&found, "bay"), "{found:?}");
        // No letters that a pattern always has, so nothing can be proven from letters.
        let found = rig.found("[[terms]]\npatterns = ['[J][^a-t]n']\n", &[]);
        assert!(!has(&found, "bay"), "{found:?}");
        let found = rig.found("titles = [\"a lantern\"]\n", &[]);
        assert!(!has(&found, "bay") && !has(&found, "shut"), "{found:?}");
        let found = rig.found(OTHER, &["--strict"]);
        assert!(!has(&found, "bay") && has(&found, MAIN), "one of them has no folder: {found:?}");
        assert!(!rig.found(OTHER, &["--no-subagents"]).iter().any(|id| id.contains("agent")));
        assert_eq!(rig.found(OTHER, &[]), all);
    }
}

/// Files that were not there when the memory was made.
#[test]
fn a_new_file_hides_what_it_belongs_to() {
    let rig = Rig::new();
    visible(&rig.home);
    let main = format!("claude:{MAIN}");
    let before = rig.warm(WORD, &[]);
    assert!(before.contains(&main));
    let folder = format!(".claude/projects/p/{MAIN}");
    let changes: [(&str, String, Vec<u8>); 4] = [
        ("subagent", format!("{folder}/subagents/agent-new.jsonl"), agent(MAIN, "/w/open", &["Juniper Bay"]).into()),
        ("tool result", format!("{folder}/tool-results/out.txt"), "Juniper Bay".into()),
        ("older copy", format!("{folder}.jsonl.gz"), common::gzip(claude("/w/open", &["Juniper Bay"]).as_bytes())),
        ("fork", ".claude/projects/p/fork.jsonl".into(), {
            let mut line: Value = serde_json::from_str(claude("/w/open", &["Juniper Bay"]).trim()).unwrap();
            line["forkedFrom"] = json!({"sessionId": MAIN});
            format!("{line}\n").into()
        }),
    ];
    for (name, path, bytes) in changes {
        let path = rig.home.write(&path, bytes);
        assert!(!rig.found(WORD, &[]).contains(&main), "a new {name}");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(rig.found(WORD, &[]), before, "the {name} is gone");
    }
}

/// The same length and the same date, and older states that come back.
#[test]
fn a_file_with_its_old_date_is_a_changed_file() {
    let rig = Rig::new();
    let path = rig.home.claude("s", "/w/open", &["a lantern", "in Harbour Bay"]);
    rig.home.claude("other", "/w/open", &["a lantern"]);
    let time = path.metadata().unwrap().modified().unwrap();
    let (clean, bad) =
        (claude("/w/open", &["a lantern", "in Harbour Bay"]), claude("/w/open", &["a lantern", "in Juniper Bay"]));
    assert_eq!(clean.len(), bad.len());
    let as_before = |path: &Path| std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    assert_eq!(rig.warm(WORD, &[]).len(), 2);
    for (text, want) in [(&bad, 1), (&clean, 2), (&bad, 1)] {
        std::fs::write(&path, text).unwrap();
        as_before(&path);
        assert_eq!(rig.found(WORD, &[]).len(), want, "in place");
        assert_eq!(rig.warm(WORD, &[]).len(), want);
    }
    for (text, want) in [(&clean, 2), (&bad, 1)] {
        let next = rig.home.write("next", text);
        as_before(&next);
        std::fs::rename(&next, &path).unwrap();
        assert_eq!(rig.found(WORD, &[]).len(), want, "replaced");
        assert_eq!(rig.warm(WORD, &[]).len(), want);
    }
    // Dates of long ago and of the future.
    for years in [-40, 40] {
        let far = Duration::from_secs(365 * 86400 * 40);
        let time = if years < 0 { SystemTime::now() - far } else { SystemTime::now() + far };
        std::fs::write(&path, &clean).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        assert_eq!(rig.warm(WORD, &[]).len(), 2);
        std::fs::write(&path, &bad).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        assert_eq!(rig.found(WORD, &[]).len(), 1);
    }
}

/// A subagent and a fork of it. The fork is hidden when the subagent ran elsewhere. For a
/// request without subagents, today only the memory says where that was.
fn forked(rig: &Rig) -> PathBuf {
    rig.home.claude(MAIN, OPEN, &["a lantern"]);
    let path = rig.agent("1", OPEN, &["a lantern"]);
    let mut fork: Value = serde_json::from_str(claude(OPEN, &["a lantern"]).trim()).unwrap();
    fork["forkedFrom"] = json!({"sessionId": "agent-1"});
    rig.home.write(".claude/projects/p/fork.jsonl", format!("{fork}\n"));
    path
}

/// The same for the folder of a subagent, which hides the fork of it.
#[test]
fn a_subagent_that_moved_hides_its_fork() {
    let rig = Rig::new();
    let path = forked(&rig);
    let time = path.metadata().unwrap().modified().unwrap();
    let (open, shut) = (agent(MAIN, OPEN, &["a lantern"]), agent(MAIN, "/var/share", &["a lantern"]));
    assert_eq!(open.len(), shut.len());
    let has_fork = |found: &[String]| found.contains(&"claude:fork".to_owned());
    let under = ["--only-under", OPEN];
    assert!(has_fork(&rig.warm(OTHER, &under)));
    for is_new in [false, true] {
        for (text, want) in [(&shut, false), (&open, true)] {
            let to = if is_new { rig.home.path("next") } else { path.clone() };
            std::fs::write(&to, text).unwrap();
            std::fs::File::options().write(true).open(&to).unwrap().set_modified(time).unwrap();
            if is_new {
                std::fs::rename(&to, &path).unwrap();
            }
            assert_eq!(has_fork(&rig.found(OTHER, &under)), want);
            assert_eq!(has_fork(&rig.warm(OTHER, &under)), want);
        }
    }
}

/// What a file could not tell when the memory was made is not "nothing".
#[test]
fn trouble_is_not_remembered_as_clean() {
    let rig = Rig::new();
    visible(&rig.home);
    let main = format!("claude:{MAIN}");
    let path = rig.agent("closed", "/w/open", &["Juniper Bay"]);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
    assert!(!rig.warm(WORD, &[]).contains(&main), "it cannot be read");
    assert!(!rig.found(WORD, &[]).contains(&main));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!rig.found(WORD, &[]).contains(&main), "it has the word");
    assert!(rig.found(OTHER, &[]).contains(&main));
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, &good[..good.len() / 2]).unwrap();
    for _ in 0..2 {
        assert!(!rig.found(OTHER, &["--strict"]).contains(&main));
        assert!(!rig.warm(OTHER, &[]).contains(&main), "half a line");
    }
}

/// Things that are not in the transcript decide too.
#[test]
fn what_is_outside_a_transcript_counts_as_it_is_now() {
    let rig = Rig::new();
    let base = rig.home.dir.path().canonicalize().unwrap();
    let place = |name: &str| base.join(name).display().to_string();
    for dir in ["work/shop", "work/tree", "secret/shop/.git/worktrees/tree", "work/clean/.git/worktrees/tree"] {
        std::fs::create_dir_all(base.join(dir)).unwrap();
    }
    std::fs::create_dir_all(base.join("work/shop/.git")).unwrap();
    symlink(base.join("work/shop"), base.join("link")).unwrap();
    rig.home.claude("shop", &place("work/shop"), &["a lantern"]);
    rig.home.claude("tree", &place("work/tree"), &["a lantern"]);
    rig.home.claude("link", &place("link"), &["a lantern"]);
    let point = |to: &str| rig.home.write("work/tree/.git", format!("gitdir: {}/.git/worktrees/tree\n", place(to)));
    let origin = |url: &str| rig.home.write("work/shop/.git/config", format!("[remote \"origin\"]\n\turl = {url}\n"));
    point("work/clean");
    origin("https://example.com/open/shop.git");
    let rules = "folders = [\"secret\"]\n";
    let has = |found: &[String], id: &str| found.contains(&format!("claude:{id}"));
    assert_eq!(rig.warm(rules, &[]).len(), 3);
    for _ in 0..2 {
        point("secret/shop");
        assert!(!has(&rig.found(rules, &[]), "tree"), "a worktree of another repository");
        point("work/clean");
        assert_eq!(rig.found(rules, &[]).len(), 3);
        origin("https://example.com/secret/shop.git");
        assert!(!has(&rig.found(rules, &[]), "shop"), "another origin");
        origin("https://example.com/open/shop.git");
        assert_eq!(rig.found(rules, &[]).len(), 3);
        std::fs::remove_file(base.join("link")).unwrap();
        symlink(base.join("secret/shop"), base.join("link")).unwrap();
        assert!(!has(&rig.found(rules, &[]), "link"), "the link leads elsewhere");
        let under = place("work");
        assert!(!has(&rig.found(OTHER, &["--only-under", &under]), "link"));
        std::fs::remove_file(base.join("link")).unwrap();
        symlink(base.join("work/shop"), base.join("link")).unwrap();
        assert!(has(&rig.found(OTHER, &["--only-under", &under]), "link"));
    }
}

// Databases.

#[test]
fn a_changed_row_counts_at_once() {
    let rig = Rig::new();
    let db = threads(&rig.home, T3, &[["t1", "one", "a lantern"], ["t2", "two", "a lantern"]]);
    db.query_row("pragma journal_mode = wal", [], |_| Ok(())).unwrap();
    db.execute_batch("pragma wal_autocheckpoint = 0").unwrap();
    // A transcript, so that each memory has something in it.
    rig.home.claude(MAIN, "/w/open", &["a lantern"]);
    db.execute(
        "insert into orchestration_v2_projection_provider_threads values('t2', 'claudeAgent', ?1)",
        [json!({"nativeThreadRef": {"nativeId": MAIN}}).to_string()],
    )
    .unwrap();
    let path = rig.home.path(T3);
    let has = |found: &[String], id: &str| found.iter().any(|f| f.contains(id));
    let start = rig.warm(WORD, &[]);
    assert!(has(&start, ":t1") && has(&start, ":t2"), "{start:?}");
    let main = path.metadata().unwrap().modified().unwrap();
    let text = "update orchestration_v2_projection_messages set payload_json = ?1 where message_id = 't1'";
    let title = "update orchestration_v2_projection_threads set title = ?1 where thread_id = 't2'";
    for _ in 0..2 {
        db.execute(text, [r#"{"text":"a lantern Juniper Bay"}"#]).unwrap();
        assert!(!has(&rig.found(WORD, &[]), ":t1"), "a text, in the WAL only");
        db.execute(text, [r#"{"text":"a lantern"}"#]).unwrap();
        db.execute(title, ["Juniper Bay"]).unwrap();
        let found = rig.found(WORD, &[]);
        assert!(has(&found, ":t1") && !has(&found, ":t2"), "a title: {found:?}");
        assert!(!has(&found, MAIN), "the session of that thread");
        db.execute(title, ["two"]).unwrap();
        assert_eq!(rig.found(WORD, &[]), start);
    }
    assert_eq!(path.metadata().unwrap().modified().unwrap(), main, "the control: only the WAL changed");
    // The last row goes, and another one gets its number.
    let last = "select max(rowid) from orchestration_v2_projection_messages";
    let number: i64 = db.query_row(last, [], |r| r.get(0)).unwrap();
    db.execute_batch(
        "delete from orchestration_v2_projection_messages where thread_id = 't2';
         delete from orchestration_v2_projection_threads where thread_id = 't2';",
    )
    .unwrap();
    add(&db, &["t3", "three", "a lantern Juniper Bay"]);
    assert_eq!(db.query_row(last, [], |r| r.get::<_, i64>(0)).unwrap(), number, "the control");
    let found = rig.found(WORD, &[]);
    assert!(!has(&found, ":t3") && !has(&found, ":t2") && has(&found, ":t1"), "{found:?}");
    assert!(has(&rig.found(OTHER, &[]), ":t3"));
}

#[test]
fn a_replaced_database_is_another_one() {
    let rig = Rig::new();
    rig.home.claude(MAIN, "/w/open", &["a lantern"]);
    drop(threads(&rig.home, "old.sqlite", &[["t1", "one", "a lantern Juniper Bay"]]));
    drop(threads(&rig.home, "new.sqlite", &[["t1", "one", "a lantern Harbour Bay"]]));
    let (old, new, path) = (rig.home.path("old.sqlite"), rig.home.path("new.sqlite"), rig.home.path(T3));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(&new, &path).unwrap();
    let time = path.metadata().unwrap().modified().unwrap();
    assert_eq!(old.metadata().unwrap().len(), new.metadata().unwrap().len());
    assert_eq!(rig.warm(WORD, &[]).len(), 2);
    for (from, want) in [(&old, 1), (&new, 2), (&old, 1)] {
        std::fs::write(&path, std::fs::read(from).unwrap()).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        assert_eq!(rig.found(WORD, &[]).len(), want, "written over");
        assert_eq!(rig.warm(WORD, &[]).len(), want);
    }
    for (from, want) in [(&new, 2), (&old, 1)] {
        let next = rig.home.path("next");
        std::fs::copy(from, &next).unwrap();
        std::fs::rename(&next, &path).unwrap();
        assert_eq!(rig.found(WORD, &[]).len(), want, "renamed");
        assert_eq!(rig.warm(WORD, &[]).len(), want);
    }
}

#[test]
fn one_id_in_two_places_is_two_conversations() {
    let rig = Rig::new();
    let second = rig.home.path("second").display().to_string();
    rig.home.config(&format!("[sources.t3code]\nroots = [{second:?}]\n[sources.claude]\nroots = [{second:?}]\n"));
    let _one = threads(&rig.home, T3, &[["t1", "one", "a lantern"]]);
    let two = threads(&rig.home, "second/userdata/statev2.sqlite", &[["t1", "two", "a lantern again"]]);
    rig.home.claude("s", "/w/open", &["a lantern"]);
    let path = rig.home.write("second/projects/p/s.jsonl", claude("/w/open", &["a lantern again"]));
    let count = |rules| rig.found(rules, &[]).len();
    let all = rig.warm(WORD, &[]);
    assert_eq!(all.len(), 4, "{all:?}");
    two.execute("update orchestration_v2_projection_threads set title = 'Juniper Bay'", []).unwrap();
    std::fs::write(&path, claude("/w/open", &["a lantern again", "Juniper Bay"])).unwrap();
    let hidden = count(WORD);
    assert!(hidden < 4, "{hidden}");
    assert_eq!(count(OTHER), 4);
}

// A proof that no word of the list is in a file. The memory is made while another list
// counts. Each text is a way to write the word that the program recognizes.

#[test]
fn every_way_to_write_a_word_is_found_from_the_memory() {
    let long = format!("Juniper {}Bay", " \u{200b}".repeat(3000));
    let nested = json!({"arguments": json!({"cmd": json!({"q": "Juniper Bay"}).to_string()}).to_string()}).to_string();
    let texts = [
        "Juniper Bay",
        "xxJUNIPERbayxx",
        "J\u{fa}n\u{ed}per-B\u{e1}y",
        "Ju\u{301}niper\u{200b} B\u{ad}ay",
        "\u{ff2a}\u{ff55}\u{ff4e}\u{ff49}\u{ff50}\u{ff45}\u{ff52} \u{24b7}ay",
        "Juniper\nBay",
        "Juniper_Bay/x",
        "https://example.com/?q=Juniper%20Bay",
        "https://example.com/?q=%4auniper%2520%42ay",
        "Juniper&nbsp;&#66;ay",
        "&#x4a;uniper &amp;#66;ay",
        r"\u004auniper \u0042ay",
        r"\\u004auniper\\nBay",
        &nested,
        &long,
    ];
    let rig = Rig::new();
    for (i, text) in texts.iter().enumerate() {
        rig.home.claude(&format!("said-{i}"), "/w/open", &["a lantern", text]);
        // In a text that the caller never gets.
        let block = json!({"type": "tool_result", "tool_use_id": "x", "content": text});
        let line = json!({"type": "user", "cwd": "/w/open", "message": {"role": "user", "content": [block]}});
        let path = format!(".claude/projects/p/tool-{i}.jsonl");
        rig.home.write(&path, format!("{}{line}\n", claude("/w/open", &["a lantern"])));
        // In a name of a field. One of letters alone counts as a name.
        if text.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let line = json!({"type": "other", "cwd": "/w/open", "data": {*text: 1}});
        rig.home.write(
            &format!(".claude/projects/p/name-{i}.jsonl"),
            format!("{}{line}\n", claude("/w/open", &["a lantern"])),
        );
    }
    // Two pieces of one message. Codex keeps them apart, and the reader joins them.
    let said = |pieces: &[&str]| {
        let content: Vec<_> = pieces.iter().map(|text| json!({"type": "output_text", "text": text})).collect();
        let line = |kind: &str, payload: Value| {
            format!("{}\n", json!({"timestamp": "2030-01-02T10:00:00.000Z", "type": kind, "payload": payload}))
        };
        line("session_meta", json!({"id": "joined", "cwd": "/w/open"}))
            + &line("response_item", json!({"type": "message", "role": "assistant", "content": content}))
    };
    let path = ".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-joined.jsonl";
    rig.home.write(path, said(&["a lantern in Juniper", "Bay"]));
    rig.home.claude("Juniper-Bay", "/w/open", &["a lantern"]);
    rig.home.claude("clean", "/w/open", &["a lantern", "Juniper", "Bay"]);
    let all = 3 * texts.len() + 2;
    assert_eq!(rig.warm(OTHER, &[]).len(), all);
    for rules in
        [WORD, "[[terms]]\nwords = [\"bay\", \"JUNIPER--bay\"]\n", "[[terms]]\npatterns = ['juniper(\\W|_)*bay']\n"]
    {
        let found = rig.found(rules, &[]);
        assert!(found.iter().all(|id| id == "claude:clean"), "{rules}: {found:?}");
    }
    // Two letters: fewer than any index of three has.
    let short = "[[terms]]\nwords = [\"xx\"]\nwhole_words = true\n";
    rig.home.claude("short", "/w/open", &["a lantern", "an XX here"]);
    rig.warm(OTHER, &[]);
    assert!(!rig.found(short, &[]).contains(&"claude:short".to_owned()));
}

// The files of the memory.

fn small() -> Rig {
    let rig = Rig::new();
    rig.home.claude(MAIN, "/w/open", &["a lantern"]);
    rig.agent("open", "/w/open", &["a lantern"]);
    rig.home.claude("other", "/w/open", &["a lantern"]);
    rig.home.write(".claude/projects/p/other/subagents/agent-shut.jsonl", agent("other", "/w/shut", &["a lantern"]));
    rig.home.claude("bay", "/w/open", &["a lantern Juniper Bay"]);
    rig
}

const BOTH: &str = "folders = [\"/w/shut\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\n";

#[test]
fn a_damaged_memory_changes_no_answer() {
    let rig = small();
    forked(&rig);
    let list = rig.list(BOTH);
    let args = ["--exclude-file", list.as_str(), "--only-under", OPEN];
    assert_eq!(rig.warm(BOTH, &args[2..]).len(), 3);
    let request = search(json!({"subagents": false}));
    let plain = rig.home.serve_raw(&args, request.to_string().as_bytes()).out;
    for m in &rig.modes {
        let good = common::snapshot(&m.dir);
        let ask = |what: &str, is_equal: bool| {
            let out = rig.with(m, &args, &request);
            assert!(!is_equal || out == plain, "{}: {what}\n{out}", m.name);
            assert!(!out.contains(m.dir.to_str().unwrap()), "{out}");
            for (path, bytes) in &good {
                std::fs::write(path, bytes).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
        };
        for (path, bytes) in &good {
            for i in 0..20 {
                std::fs::write(path, &bytes[..bytes.len() * i / 20]).unwrap();
                ask("cut", true);
            }
            for i in 0..100 {
                let mut bad = bytes.clone();
                let at = (bytes.len() - 1) * i / 99;
                bad[at] ^= 1 << (i % 7);
                std::fs::write(path, bad).unwrap();
                ask(&format!("byte {at}"), m.has_checksum);
            }
            std::fs::write(path, [&bytes[..], bytes].concat()).unwrap();
            ask("doubled", true);
        }
    }
}

/// A link, a pipe or a folder in place of a file, and files that others can read.
#[test]
fn a_memory_that_is_not_an_own_file_is_left_alone() {
    let rig = small();
    let list = rig.list(BOTH);
    let args = ["--exclude-file", list.as_str()];
    rig.warm(BOTH, &[]);
    for m in &rig.modes {
        for file in files(&m.dir) {
            let good = std::fs::read(&file).unwrap();
            let victim = rig.base.path().join("victim");
            std::fs::write(&victim, "not yours").unwrap();
            std::fs::remove_file(&file).unwrap();
            symlink(&victim, &file).unwrap();
            rig.found(BOTH, &[]);
            assert_eq!(std::fs::read(&victim).unwrap(), b"not yours", "{}: written through a link", m.name);

            let _ = std::fs::remove_file(&file);
            nix::unistd::mkfifo(&file, nix::sys::stat::Mode::S_IRWXU).unwrap();
            let mut child = start(&rig, m, &args);
            let is_done = (0..200).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                child.try_wait().unwrap().is_some()
            });
            let _ = child.kill();
            assert!(is_done, "{}: it waits for a pipe", m.name);
            let _ = std::fs::remove_file(&file);

            std::fs::create_dir(&file).unwrap();
            rig.found(BOTH, &[]);
            let _ = std::fs::remove_dir_all(&file);
            std::fs::write(&file, &good).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            rig.found(BOTH, &[]);
        }
        // A folder that nobody can write to.
        std::fs::set_permissions(&m.dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        rig.found(BOTH, &[]);
        std::fs::set_permissions(&m.dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // The place is a file.
        std::fs::remove_dir_all(&m.dir).unwrap();
        std::fs::write(&m.dir, "x").unwrap();
        rig.found(BOTH, &[]);
        assert_eq!(std::fs::read(&m.dir).unwrap(), b"x");
    }
}

fn start(rig: &Rig, m: &Mode, args: &[&str]) -> Child {
    use std::io::Write;
    let own = m.args.iter().map(String::as_str);
    let mut child = rig
        .home
        .serve_command(&own.chain(args.iter().copied()).collect::<Vec<_>>())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(search(json!({})).to_string().as_bytes()).unwrap();
    child
}

#[test]
fn only_this_account_can_read_a_memory() {
    let rig = small();
    settle();
    let program = env!("CARGO_BIN_EXE_threadgrep");
    let home = rig.home.dir.path().to_str().unwrap();
    for m in &rig.modes {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "umask 0; exec \"$0\" \"$@\"", program, "serve", "--home", home])
            .args(&m.args)
            .args(["--exclude-file", &rig.list(BOTH)])
            .env_clear()
            .env("HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), search(json!({})).to_string().as_bytes()).unwrap();
        child.wait().unwrap();
        rig.with(m, &["--strict"], &search(json!({})));
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&m.dir), 0o700, "{}", m.name);
        assert!(!files(&m.dir).is_empty());
        files(&m.dir).iter().for_each(|f| assert_eq!(mode(f), 0o600, "{f:?}"));
    }
}

/// The memory of another home, where files with the same names say other things.
#[test]
fn a_memory_of_another_home_is_not_used() {
    let (a, b) = (small(), small());
    b.agent("open", "/w/shut", &["a lantern"]);
    b.home.claude(MAIN, "/w/open", &["a lantern", "in Juniper Bay"]);
    b.home.claude("other", "/w/shut", &["a lantern"]);
    a.warm(OTHER, &[]);
    b.warm(OTHER, &[]);
    for (from, to) in a.modes.iter().zip(&b.modes) {
        for (path, bytes) in common::snapshot(&from.dir) {
            std::fs::write(to.dir.join(path.strip_prefix(&from.dir).unwrap()), bytes).unwrap();
        }
    }
    assert!(a.found(BOTH, &[]).len() == 2 && b.found(BOTH, &[]).is_empty());
}

/// Several requests at once with different lists, and some that are killed.
#[test]
fn requests_at_the_same_time_do_not_mix() {
    let rig = small();
    let path = rig.home.path(".claude/projects/p/new.jsonl");
    let lists: Vec<(String, usize)> = [(BOTH, 3), (OTHER, 6), (WORD, 5)]
        .iter()
        .enumerate()
        .map(|(i, (rules, count))| {
            let list = rig.base.path().join(format!("{i}.toml"));
            std::fs::write(&list, rules).unwrap();
            (list.display().to_string(), *count)
        })
        .collect();
    std::fs::write(&path, claude("/w/open", &["a lantern"])).unwrap();
    settle();
    for m in &rig.modes {
        for round in 0..12u64 {
            // Each round has to write the memory again.
            if round % 3 == 0 {
                let _ = std::fs::remove_dir_all(&m.dir);
            }
            let mut killed = start(&rig, m, &["--exclude-file", &lists[0].0]);
            let all: Vec<_> =
                (0..6).map(|i| &lists[i % 3]).map(|l| (start(&rig, m, &["--exclude-file", &l.0]), l.1)).collect();
            std::thread::sleep(Duration::from_millis(round * 3));
            let _ = killed.kill();
            let _ = killed.wait();
            for (child, count) in all {
                let out = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
                assert_eq!(ids(&out).len(), count, "{}: {out}", m.name);
            }
        }
        assert_eq!(ids(&rig.with(m, &["--exclude-file", &lists[0].0], &search(json!({})))).len(), 3);
    }
}

// What stays in it.

#[test]
fn deleted_conversations_leave_no_bytes_behind() {
    let rig = small();
    // The cache of today holds folders and ids. An index has only numbers, so its entries count.
    let gone = rig.home.claude("gone-quillfeather", "/w/marzipan", &["a lantern and a wombatparade"]);
    let agent = rig.agent("sprocketry", "/w/open", &["a lantern"]);
    rig.warm(OTHER, &[]);
    let old: Vec<_> = rig.modes.iter().map(|m| entries(&m.dir)).collect();
    for (m, old) in rig.modes.iter().zip(&old) {
        let has_names = holds(&m.dir, "quillfeather") && holds(&m.dir, "marzipan");
        assert_eq!((has_names, old.len()), if m.is_index { (false, 7) } else { (true, 0) }, "the control: {}", m.name);
    }
    std::fs::remove_file(&gone).unwrap();
    std::fs::remove_file(&agent).unwrap();
    rig.found(OTHER, &[]);
    for (m, old) in rig.modes.iter().zip(&old) {
        for word in ["quillfeather", "marzipan", "wombatparade", "sprocketry"] {
            assert!(!holds(&m.dir, word), "{} still has {word}", m.name);
        }
        let new = entries(&m.dir);
        assert!(new.len() == old.len().saturating_sub(2) && new.iter().all(|(key, entry)| old[key] == *entry));
    }
}

#[test]
fn a_request_leaves_the_stores_and_its_own_words_alone() {
    let rig = small();
    let db = threads(&rig.home, T3, &[["t1", "one", "a lantern"]]);
    db.query_row("pragma journal_mode = wal", [], |_| Ok(())).unwrap();
    db.execute("update orchestration_v2_projection_threads set title = 'uno'", []).unwrap();
    settle();
    let state = || {
        let mut all = common::snapshot(rig.home.dir.path());
        // Every reader of a WAL marks its place there.
        all.retain(|(path, _)| !path.to_string_lossy().ends_with("-shm"));
        all.into_iter()
            .map(|(path, bytes)| (path.metadata().unwrap().modified().unwrap(), path, bytes))
            .collect::<Vec<_>>()
    };
    let before = state();
    let list = rig.list(OTHER);
    let args = ["--exclude-file", list.as_str(), "--allow-caller-rules"];
    for _ in 0..2 {
        for query in ["quokkabasket", "lantern"] {
            let mut ask = search(json!({"queries": [query]}));
            ask["rules"] = json!("[[terms]]\nwords = [\"pangolinteapot\"]\n");
            rig.raw(&args, &ask);
        }
    }
    assert!(before == state(), "a file changed, or there is a new one");
    for word in ["quokkabasket", "pangolinteapot"] {
        assert!(!holds(rig.base.path(), word), "{word}");
    }
}

/// The memory lies where the program looks for conversations.
#[test]
fn a_memory_is_not_a_conversation() {
    let mut rig = small();
    let inside = rig.home.path(".claude/projects/p");
    rig.modes = modes(&inside);
    let before = rig.found(BOTH, &[]);
    settle();
    (0..2).for_each(|_| assert_eq!(rig.found(BOTH, &[]), before));
    for m in &rig.modes {
        assert!(m.dir.starts_with(&inside));
        if m.is_index {
            assert!(!m.dir.exists(), "{} is made in the folder of another tool", m.name);
            continue;
        }
        assert!(!files(&m.dir).is_empty(), "the control: {} remembers nothing", m.name);
        for file in files(&m.dir) {
            let id = format!("claude:{}", file.file_stem().unwrap().to_str().unwrap());
            let v: Value = serde_json::from_str(
                &rig.raw(&["--exclude-file", &rig.list(BOTH)], &json!({"version": 1, "show": {"ref": id}})),
            )
            .unwrap();
            assert_eq!(v["error"]["code"], "not_found", "{v}");
        }
    }
}

// What the caller may ask for, and profiles.

#[test]
fn a_request_cannot_choose_how_it_is_served() {
    let rig = small();
    let list = rig.list(BOTH);
    let args = ["--exclude-file", list.as_str()];
    for field in
        ["profile", "profiles", "index", "cache", "model", "totals", "strict", "only_under", "exclude_file", "serve"]
    {
        for value in [json!("x"), json!(true), json!({}), Value::Null] {
            let mut inside = search(json!({}));
            inside["search"][field] = value.clone();
            let mut beside = search(json!({}));
            beside[field] = value;
            for ask in [inside, beside] {
                let v: Value = serde_json::from_str(&rig.raw(&args, &ask)).unwrap();
                assert_eq!(v["error"]["code"], "bad_request", "{ask}: {v}");
            }
        }
    }
    let plain = rig.raw(&args, &search(json!({})));
    let ask = search(json!({})).to_string();
    for name in
        ["PROFILE", "INDEX", "MODEL", "CONFIG", "SERVE_TOTALS", "SERVE_EXCLUDE_FILE", "SERVE_ONLY_UNDER", "SERVE_CACHE"]
    {
        let mut command = rig.home.serve_command(&args);
        command.env(format!("THREADGREP_{name}"), "x").stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), ask.as_bytes()).unwrap();
        assert_eq!(String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap(), plain, "{name}");
    }
}

/// A profile either makes the whole config invalid, and `serve` then refuses, or it changes
/// nothing in `serve`. A version without profiles does the first for all of them.
#[test]
fn a_profile_does_not_reach_serve() {
    let home = Home::new();
    let native = json!({"nativeThreadRef": {"nativeId": MAIN}}).to_string();
    let db = threads(&home, T3, &[["t1", "Juniper Bay", "a lantern"]]);
    db.execute("insert into orchestration_v2_projection_provider_threads values('t1', 'claudeAgent', ?1)", [native])
        .unwrap();
    home.claude(MAIN, "/w/open", &["a lantern of the thread"]);
    home.claude("bay", "/w/open", &["a lantern Juniper Bay"]);
    home.claude("shut", "/w/shut", &["a lantern"]);
    home.claude("clean", "/w/open", &["a lantern"]);
    let list = home.write("list.toml", BOTH).display().to_string();
    let serve = format!("[serve]\nexclude_file = {list:?}\n");
    let ask = search(json!({})).to_string();
    let answer = |config: &str| {
        home.config(config);
        home.serve_raw(&[], ask.as_bytes()).out
    };
    let plain = answer(&serve);
    assert_eq!(ids(&plain), ["claude:clean"]);
    // The thread and its session are one entry.
    assert_eq!(ids(&answer("")).len(), 4, "the control");
    // The names that come to mind, also as the default.
    let mut same = 0;
    for table in ["profiles.work-pangolin", "profile.work-pangolin", "profiles.default", "profiles.serve"] {
        for start in ["", "profile = \"work-pangolin\"\n", "default_profile = \"work-pangolin\"\n"] {
            // Whatever is about `serve` must be refused.
            for (body, is_loose) in [
                ("search.limit = 7", false),
                ("sources.t3code.enabled = false", false),
                ("sources.claude.exclude_files = [\"*clean*\"]", false),
                ("serve.exclude_file = \"\"", true),
                ("serve.totals = true", true),
                ("serve = {}", true),
                ("exclude_file = \"\"", true),
                ("only_under = []", true),
                ("\"serve\".\"exclude_file\" = \"\"", true),
            ] {
                let out = answer(&format!("{start}{serve}[{table}]\n{body}\n"));
                let v: Value = serde_json::from_str(&out).unwrap();
                let is_refused = v["error"]["code"] == "broken";
                assert!(is_refused || !is_loose && out == plain, "{start}[{table}] {body}: {out}");
                assert!(!out.contains("pangolin"), "it quotes the config: {out}");
                same += usize::from(!is_refused);
            }
        }
    }
    println!("{same} configs with a profile were accepted");
}
