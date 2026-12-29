//! The index changes how long a search takes, and nothing else.
//!
//! Every answer with an index is compared byte for byte with the answer without one: while
//! the index is made, once it is there, and after files changed. All conversations are invented.
//!
//! `THREADGREP_INDEX_STORES` sets the number of random stores (default 24).

mod common;
use common::{Home, Run, claude, snapshot, whole_t3};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// Until a file counts as settled. See `SETTLED` in `src/index/mod.rs`.
const SETTLE: Duration = Duration::from_millis(2300);

/// The folder that threadgrep makes in the one that the config names, here `index`.
const OWN: &str = "index/.threadgrep-index";
const FILE: &str = "index/.threadgrep-index/lines.index";
/// How long the header of that file is.
const HEAD: usize = 24;
const MARK: &str = "made-by-threadgrep";

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_1dd1) >> 33) as usize % n
    }

    fn chance(&mut self, of: usize) -> bool {
        self.below(of) == 0
    }

    fn pick<'a, T>(&mut self, all: &'a [T]) -> &'a T {
        &all[self.below(all.len())]
    }
}

const SAID: &[&str] = &[
    "the lantern report is late",
    "Straße and café, naïve résumé",
    "reports about lanterns",
    "a lanten reprot with slips",
    "ask Juniper Bay first",
    "nothing of interest here",
    "日本語のテスト lantern",
    "the note about zz-4812",
];
const FOLDERS: &[&str] = &["/work/shop", "/work/shop/web", "/work/vault", "/work/lab"];
const QUERIES: &[&[&str]] = &[&["lantern report"], &["cafe resume"], &["lantrn", "strasse"], &["Juniper Bay"]];
const LISTS: &[&str] = &[
    "",
    "folders = [\"vault\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\n",
    "titles = [\"secret plan\"]\n[[terms]]\npatterns = ['\\bzz-\\d{4}\\b']\n[[terms]]\nwords = [\"naïve\"]\nhide = \"messages\"\n",
];

fn when(n: usize) -> String {
    format!("2030-01-{:02}T10:{:02}:00.000Z", 1 + n / 60 % 28, n % 60)
}

fn claude_line(r: &mut Rng, session: &str, n: usize) -> String {
    // A folder can stand only in a line of a tool.
    let folder = if r.chance(8) { *r.pick(FOLDERS) } else { FOLDERS[0] };
    let said = *r.pick(SAID);
    let base = |kind: &str, content: serde_json::Value| {
        json!({"type": kind, "cwd": folder, "sessionId": session, "timestamp": when(n),
               "entrypoint": "cli", "message": {"role": kind, "content": content}})
    };
    match r.below(12) {
        0..=2 => base("user", json!(said)),
        3 | 4 => base("assistant", json!([{"type": "text", "text": said}])),
        5 | 6 => base("assistant", json!([{"type": "tool_use", "name": "Bash", "input": {"command": said.repeat(9)}}])),
        7 | 8 => {
            base("user", json!([{"type": "tool_result", "content": format!("{} {said}", "x".repeat(r.below(40_000)))}]))
        }
        9 => json!({"type": "ai-title", "aiTitle": if r.chance(4) { "secret plan" } else { said }}),
        10 => json!({"type": "user", "isMeta": true, "sessionId": "other", "message": {"content": said}}),
        _ => json!({"type": "file-history-snapshot", "snapshot": {"text": said}}),
    }
    .to_string()
}

fn codex_line(r: &mut Rng, id: &str, n: usize) -> String {
    let said = *r.pick(SAID);
    let of = |kind: &str, payload: serde_json::Value| json!({"type": kind, "timestamp": when(n), "payload": payload});
    match if n == 0 { 0 } else { 1 + r.below(8) } {
        0 => of("session_meta", json!({"id": id, "cwd": r.pick(FOLDERS), "originator": "codex_cli", "source": "cli"})),
        1 | 2 => of(
            "response_item",
            json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": said}]}),
        ),
        3 => of(
            "response_item",
            json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": said}]}),
        ),
        4 => of("event_msg", json!({"type": "agent_message", "message": said})),
        5 => of("turn_context", json!({"cwd": r.pick(FOLDERS)})),
        6 => of("event_msg", json!({"type": "thread_name_updated", "thread_name": said})),
        _ => of(
            "response_item",
            json!({"type": "function_call_output", "output": format!("{said} {}", "y".repeat(r.below(20_000)))}),
        ),
    }
    .to_string()
}

fn uuid(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

/// The transcripts of a random store, with the number that names each of them.
fn store(home: &Home, r: &mut Rng) -> Vec<PathBuf> {
    let mut out = vec![];
    for n in 0..4 + r.below(5) {
        let id = uuid(n);
        let is_codex = r.chance(3);
        let lines: Vec<String> = (0..1 + r.below(25))
            .map(|i| if is_codex { codex_line(r, &id, i) } else { claude_line(r, &id, i) })
            .collect();
        let rel = match r.below(5) {
            _ if is_codex => format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{id}.jsonl"),
            0 => format!(".claude/projects/p/{}/subagents/agent-{n}.jsonl", uuid(0)),
            _ => format!(".claude/projects/p/{id}.jsonl"),
        };
        out.push(home.write(&rel, lines.join("\n") + "\n"));
    }
    if r.chance(2) {
        whole_t3(home, "root");
    }
    out
}

/// Every way in which a file can change, some with the same size.
fn change(home: &Home, r: &mut Rng, path: &Path) {
    let Ok(mut text) = fs::read(path) else { return };
    let line = claude_line(r, "changed", 7);
    match r.below(11) {
        // With the same size, a line that a search leaves out becomes one that it reads.
        10 => text = String::from_utf8_lossy(&text).replace("\"isMeta\":true", "\"isMeta\":null").into_bytes(),
        0 | 1 => text.extend(format!("{line}\n").bytes()),
        2 => text = String::from_utf8_lossy(&text).replace("lantern", "Juniper").into_bytes(),
        3 => text = String::from_utf8_lossy(&text).replace("/work/shop", "/work/vault").into_bytes(),
        4 => text.truncate(text.len() / 2),
        5 => text.splice(0..0, format!("{line}\n").bytes()).for_each(drop),
        6 => return fs::remove_file(path).unwrap(),
        7 => {
            // A new file with the old name.
            let other = home.write("other", String::from_utf8_lossy(&text).replace("late", "Juniper Bay"));
            return fs::rename(other, path).unwrap();
        }
        8 => {
            let packed = zstd::encode_all(&text[..], 1).unwrap();
            text = packed;
        }
        _ => text.extend(b"{\"type\":\"user\",\"mess"),
    }
    fs::write(path, text).unwrap();
}

/// With more threads, chance decides which damaged file a warning names.
const ONE: &str = "[search]\nthreads = 1\n";
const QUIET: &str = "[search]\nthreads = 2\n";

/// Asks everything without an index and with it. The answers must be the same bytes.
fn compare(home: &Home, what: &str) {
    let own = format!("index.folder={}", home.path("index/own").display());
    let served = format!("serve.index={}", home.path("index/serve").display());
    let same = |plain: Run, indexed: Run, how: &str| {
        let lines = plain.out.lines().zip(indexed.out.lines());
        let other: Vec<_> = lines.filter(|(a, b)| a != b).take(5).collect();
        assert!(plain.code == indexed.code && plain.out == indexed.out, "{what}, {how}: {other:#?}");
    };
    for (i, queries) in QUERIES.iter().enumerate() {
        let options: &[&[&str]] = &[
            &["--folder", "vault"],
            &["--subagents"],
            &["--since", "2030-01-01T10:09"],
            &["--include-hidden", "--exclude-folder", "lab"],
        ];
        for option in [&[][..], options[i], options[(i + 1) % 4]] {
            let args = [&["--json", "search"], option, queries].concat();
            same(home.run(&args), home.run(&[&["--set", &own], &args[..]].concat()), &format!("{args:?}"));
        }
        let search = json!({"version": 1, "search": {"queries": queries, "subagents": i % 2 == 0}}).to_string();
        for (n, list) in LISTS.iter().enumerate().filter(|(n, _)| *n == 0 || (n + i) % 2 == 0) {
            let file = home.write(&format!("list-{n}.toml"), list);
            let rules = if n == 0 { vec![] } else { vec!["--exclude-file", file.to_str().unwrap()] };
            let indexed = [&rules[..], &["--set", &served]].concat();
            let (plain, indexed) =
                (home.serve_raw(&rules, search.as_bytes()), home.serve_raw(&indexed, search.as_bytes()));
            same(plain, indexed, &format!("serve {n} {search}"));
        }
    }
}

fn entries(home: &Home, which: &str) -> usize {
    let set = format!("index.folder={}", home.path(&format!("index/{which}")).display());
    let run = home.run(&["--set", &set, "index", "state"]);
    let count = run.out.split(": ").nth(2).and_then(|t| t.split(' ').next()).and_then(|n| n.parse().ok());
    count.unwrap_or(0)
}

#[test]
fn every_answer_is_the_same_with_an_index() {
    let count = std::env::var("THREADGREP_INDEX_STORES").ok().and_then(|n| n.parse().ok()).unwrap_or(24);
    let threads = 6;
    std::thread::scope(|scope| {
        for t in 0..threads {
            scope.spawn(move || {
                let mut all: Vec<_> = (t..count)
                    .step_by(threads)
                    .map(|n| {
                        let (home, mut r) = (Home::new(), Rng(0x9e37 + n as u64 * 7919));
                        home.config(ONE);
                        let files = store(&home, &mut r);
                        (n, home, r, files)
                    })
                    .collect();
                std::thread::sleep(SETTLE);
                for (n, home, ..) in &all {
                    compare(home, &format!("store {n}, no index yet"));
                    assert!(entries(home, "own") > 0 && entries(home, "serve") > 0, "store {n}: nothing was learned");
                    compare(home, &format!("store {n}, with an index"));
                }
                for round in 0..2 {
                    for (n, home, r, files) in &mut all {
                        for _ in 0..1 + r.below(3) {
                            let path = r.pick(files).clone();
                            change(home, r, &path);
                        }
                        compare(home, &format!("store {n}, round {round}, just changed"));
                    }
                    std::thread::sleep(SETTLE);
                    for (n, home, ..) in &all {
                        compare(home, &format!("store {n}, round {round}, changed"));
                        compare(home, &format!("store {n}, round {round}, learned again"));
                    }
                }
            });
        }
    });
}

/// A store in which one session is hidden for its folder and one for a word that only a
/// tool wrote, with an index that knows all of them.
fn known() -> (Home, String) {
    let home = Home::new();
    home.config(QUIET);
    home.claude("open", "/work/shop", &["the lantern report", "it is late"]);
    home.claude("closed", "/work/vault", &["the lantern report of the vault", "it is late"]);
    let tool = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"Juniper Bay"}]}}"#;
    home.write(
        ".claude/projects/p/told.jsonl",
        claude("/work/shop", &["the lantern report from a tool"]) + tool + "\n",
    );
    home.write("list.toml", LISTS[1]);
    std::thread::sleep(SETTLE);
    let set = format!("serve.index={}", home.path("index").display());
    let run = home.run(&["--set", &set, "index", "build"]);
    assert!(run.out.contains("index.folder: off\n") && run.out.contains(": 3 transcripts, "), "{run:?}");
    (home, set)
}

/// Another program can keep other lines, also when it has the same version.
#[test]
fn an_index_of_another_program_is_not_used() {
    let (home, set) = known();
    let other = home.path("other");
    fs::copy(env!("CARGO_BIN_EXE_threadgrep"), &other).unwrap();
    let dir = other.parent().unwrap();
    let ask = |program: &Path, args: &[&str]| -> Run {
        let mut run = std::process::Command::new(program);
        run.env_clear().env("HOME", dir).args(["--set", &set]).args(args).output().unwrap().into()
    };
    let own = Path::new(env!("CARGO_BIN_EXE_threadgrep"));
    let (state, build) = (["index", "state"], ["index", "build"]);
    assert!(ask(own, &state).out.contains(": 3 transcripts, "), "{:?}", ask(own, &state));
    assert!(!ask(&other, &state).out.contains("3 transcripts"), "{:?}", ask(&other, &state));
    assert!(ask(&other, &build).out.contains(": 3 transcripts, "));
    assert!(!ask(own, &state).out.contains("3 transcripts"), "{:?}", ask(own, &state));
}

const ASKED: &[u8] = br#"{"version":1,"search":{"queries":["lantern report"]}}"#;

fn guarded(home: &Home, set: &str) -> Run {
    home.serve_raw(&["--exclude-file", home.path("list.toml").to_str().unwrap(), "--set", set], ASKED)
}

/// What the guarded search has to say about the store of [`known`].
fn check_guarded(run: &Run, what: &str) {
    assert!(run.out.contains("claude:open"), "{what}: {run:?}");
    assert!(!run.out.contains("claude:closed") && !run.out.contains("claude:told"), "{what}: {run:?}");
}

#[test]
fn a_damaged_index_changes_no_answer() {
    let (home, set) = known();
    let file = home.path(FILE);
    let good = fs::read(&file).unwrap();
    let want = guarded(&home, &set);
    check_guarded(&want, "whole");
    let mut r = Rng(77);
    // The same file for the user's own search, which shows what it reads with the index.
    let own = set.replace("serve.index", "index.folder");
    let own = || home.run(&["--json", "--set", &own, "lantern report"]).out;
    let mine = own();
    let try_with = |what: &str, bytes: Vec<u8>| {
        fs::write(&file, &bytes).unwrap();
        assert_eq!(own(), mine, "{what}");
        fs::write(&file, bytes).unwrap();
        assert_eq!(guarded(&home, &set).out, want.out, "{what}");
        // The search has replaced what was bad, if it could still be told that it is an index.
        assert_eq!(guarded(&home, &set).out, want.out, "{what}, again");
        let is_known = fs::read(&file).unwrap().starts_with(&good[..HEAD]);
        let state = home.run(&["--set", &set, "index", "state"]).out;
        assert_eq!(state.contains(": 3 transcripts, "), is_known, "{what}: {state}");
        assert_eq!(state.contains(&format!("{}: no index", file.display())), !is_known, "{what}: {state}");
    };
    for at in 0..good.len() {
        let mut bytes = good.clone();
        bytes[at] ^= 1 << r.below(8);
        try_with(&format!("byte {at}"), bytes);
    }
    for round in 0..30 {
        let (a, b) = (r.below(good.len()), r.below(good.len() - 8));
        let mut bytes = good.clone();
        match round % 3 {
            0 => bytes.truncate(a),
            // Lengths and counts that are far too large.
            1 => bytes[b..b + 8].fill(0xff),
            _ => bytes.splice(a.min(b)..a.max(b), []).for_each(drop),
        }
        try_with(&format!("round {round}"), bytes);
    }
}

/// A session that does not say its id can be any session, so it hides them all when a part of
/// it was not read. Here that part is a line of spaces, longer than the limit of today.
#[test]
fn a_blank_line_that_is_too_long_still_hides() {
    let home = Home::new();
    let rollout = |n: usize| format!(".codex/sessions/rollout-{}.jsonl", uuid(n));
    let said = |n: usize, text: &str| {
        let content = json!([{"type": "input_text", "text": text}]);
        json!({"type": "response_item", "timestamp": when(n),
               "payload": {"type": "message", "role": "user", "content": content}})
    };
    let meta = json!({"type": "session_meta", "timestamp": when(0),
                      "payload": {"id": uuid(2), "cwd": "/work/shop", "originator": "codex_cli", "source": "cli"}});
    home.write(&rollout(1), format!("{}\n{}\n", said(1, "a cart"), " ".repeat(1_100_000)));
    home.write(&rollout(2), format!("{meta}\n{}\n", said(2, "the lantern report")));
    home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    std::thread::sleep(SETTLE);
    let set = format!("serve.index={}", home.path("index").display());
    let built = home.run(&["--set", &set, "index", "build"]);
    assert!(built.out.contains(": 2 transcripts, "), "{built:?}");
    let ask = |more: &[&str]| {
        let list = home.path("list.toml").display().to_string();
        home.serve_raw(&[&["--exclude-file", &list], more].concat(), ASKED).out
    };
    let short = ["--set", "limits.line_mb=1"];
    assert!(ask(&["--set", &set]).contains(&uuid(2)));
    let full = ask(&short);
    assert!(!full.contains(&uuid(2)), "{full}");
    assert_eq!(ask(&[&short[..], &["--set", &set]].concat()), full);
}

#[test]
fn a_changed_list_counts_at_once() {
    let (home, set) = known();
    check_guarded(&guarded(&home, &set), "the first list");
    home.write("list.toml", "[[terms]]\nwords = [\"late\"]\n");
    let run = guarded(&home, &set);
    assert!(run.out.contains("claude:told") && !run.out.contains("claude:open"), "{run:?}");
    home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    let run = guarded(&home, &set);
    assert!(run.out.contains("claude:closed") && !run.out.contains("claude:told"), "{run:?}");
}

#[test]
fn it_holds_no_text_and_no_name() {
    let (home, _) = known();
    let bytes = fs::read(home.path(FILE)).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    for word in ["lantern", "Juniper", "work", "vault", "closed", "projects", "jsonl"] {
        assert!(!text.contains(word), "{word}");
    }
}

#[test]
fn a_removed_conversation_leaves_it() {
    let (home, set) = known();
    fs::remove_file(home.path(".claude/projects/p/closed.jsonl")).unwrap();
    guarded(&home, &set);
    let state = home.run(&["--set", &set, "index", "state"]);
    assert!(state.out.contains(": 2 transcripts, "), "{state:?}");
    // A search that looks only at new files does not take the others for gone.
    let own = set.replace("serve.index", "index.folder");
    home.run(&["--set", &own, "--since", "2100-01-01", "lantern"]);
    let state = home.run(&["--set", &set, "index", "state"]);
    assert!(state.out.contains(": 2 transcripts, "), "{state:?}");
    // One source is switched off.
    home.claude("last", "/work/shop", &["the last one"]);
    home.write(&format!(".codex/sessions/rollout-{}.jsonl", uuid(1)), codex_line(&mut Rng(1), &uuid(1), 0) + "\n");
    std::thread::sleep(SETTLE);
    let state = home.run(&["--set", &set, "--set", "sources.claude.enabled=false", "index", "build"]);
    assert!(state.out.contains(": 1 transcripts, "), "{state:?}");
}

#[test]
fn it_is_private_and_can_be_deleted() {
    let (home, set) = known();
    let mode = |rel: &str| home.path(rel).metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!((mode("index"), mode(OWN), mode(FILE)), (0o700, 0o700, 0o600));
    let part = home.write(&format!("{FILE}.{:032x}.part", 1234), "left by a search that was stopped");
    fs::set_permissions(part, fs::Permissions::from_mode(0o600)).unwrap();
    let run = home.run(&["--set", &set, "index", "delete"]);
    assert!(run.code == 0 && run.out.contains("no index"), "{run:?}");
    // The folder that the config names is the user's.
    assert!(home.path("index").is_dir() && !home.path(OWN).exists());
}

/// Whatever is in the folder that the config names, it is not ours.
#[test]
fn the_folder_of_the_config_is_not_touched() {
    let home = Home::new();
    home.claude("open", "/work/shop", &["the lantern report"]);
    let transcript = home.path(".claude/projects/p/open.jsonl");
    fs::set_permissions(&transcript, fs::Permissions::from_mode(0o600)).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(7200);
    for name in ["lines.index", "lines.index.123.part", MARK, "notes"] {
        let path = home.write(&format!("index/{name}"), "of somebody else");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::File::open(&path).unwrap().set_modified(old).unwrap();
    }
    fs::hard_link(&transcript, home.path("index/second")).unwrap();
    fs::set_permissions(home.path("index"), fs::Permissions::from_mode(0o755)).unwrap();
    std::thread::sleep(SETTLE);
    let state = || {
        let all = snapshot(&home.path("index")).into_iter().filter(|(path, _)| !path.starts_with(home.path(OWN)));
        let meta = transcript.metadata().unwrap();
        (all.collect::<Vec<_>>(), meta.nlink(), meta.ctime_nsec())
    };
    let before = state();
    let set = format!("serve.index={}", home.path("index").display());
    for _ in 0..2 {
        assert!(home.serve_raw(&["--set", &set], ASKED).out.contains("claude:open"));
        assert!(home.path(FILE).exists() && state() == before);
    }
    let run = home.run(&["--set", &set, "index", "delete"]);
    assert!(run.code == 0 && !home.path(OWN).exists() && state() == before, "{run:?}");
}

/// Somebody else has the name that is reserved, or the mark is not whole.
#[test]
fn a_folder_that_threadgrep_did_not_make_is_left_alone() {
    let (home, set) = known();
    let want = || home.serve_raw(&["--exclude-file", home.path("list.toml").to_str().unwrap()], ASKED).out;
    let mark = home.path(&format!("{OWN}/{MARK}"));
    let good = fs::read(&mark).unwrap();
    let state = || snapshot(&home.path("index"));
    for case in ["no mark", "another mark", "a mark that others can read", "a link"] {
        match case {
            "no mark" => fs::remove_file(&mark).unwrap(),
            "another mark" => {
                fs::write(&mark, "x").unwrap();
                fs::set_permissions(&mark, fs::Permissions::from_mode(0o600)).unwrap();
            }
            "a mark that others can read" => {
                fs::write(&mark, &good).unwrap();
                fs::set_permissions(&mark, fs::Permissions::from_mode(0o644)).unwrap();
            }
            _ => {
                fs::set_permissions(&mark, fs::Permissions::from_mode(0o600)).unwrap();
                fs::rename(home.path(OWN), home.path("real")).unwrap();
                symlink(home.path("real"), home.path(OWN)).unwrap();
            }
        }
        home.claude("more", "/work/shop", &["one more", case]);
        std::thread::sleep(SETTLE);
        let before = (state(), fs::read_dir(home.path("real")).map_or(0, |all| all.count()));
        assert_eq!(guarded(&home, &set).out, want(), "{case}");
        for action in ["state", "build", "delete"] {
            let run = home.run(&["--set", &set, "index", action]);
            assert!(run.code != 0 && run.out.contains(".threadgrep-index: "), "{case}, {action}: {run:?}");
        }
        assert!((state(), fs::read_dir(home.path("real")).map_or(0, |all| all.count())) == before, "{case}");
    }
}

/// The folder is the owner's. Something else can be in it, also with a similar name.
#[test]
fn what_threadgrep_did_not_make_stays() {
    let (home, set) = known();
    let dir = home.path(OWN);
    let old = std::time::SystemTime::now() - Duration::from_secs(7200);
    let put = |name: &str, mode| {
        let path = home.write(&format!("{OWN}/{name}"), "of somebody else");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        fs::File::open(&path).unwrap().set_modified(old).unwrap();
    };
    let part = |n: usize| format!("lines.index.{n:032x}.part");
    let mut foreign: Vec<String> = ["backup", "notes", "part", "12a.part", ".part", "+5.part", "7.part.old"]
        .map(|end| format!("lines.index.{end}"))
        .to_vec();
    foreign.push("notes".into());
    foreign.iter().for_each(|name| put(name, 0o600));
    for (name, mode) in [(part(70), 0o644), (part(71), 0o400), (part(72), 0o700)] {
        put(&name, mode);
        foreign.push(name);
    }
    symlink(home.path("list.toml"), dir.join(part(73))).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(dir.join(part(74))).status().unwrap().success());
    fs::create_dir(dir.join(part(75))).unwrap();
    // It is also somewhere else.
    put(&part(76), 0o600);
    fs::hard_link(dir.join(part(76)), home.path("second")).unwrap();
    foreign.extend((73..77).map(part));
    foreign.sort();
    let names = || {
        let mut all: Vec<_> =
            fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    };
    // These two are left from searches that were stopped, and the second one can still go on.
    // Without a whole header, nobody knows that of the others.
    let index = fs::read(dir.join("lines.index")).unwrap();
    let notes = "tg-lines\nnotes that somebody wrote about lines";
    let parts = [&index[..HEAD + 9], &index[..HEAD + 9], b"", &index[..HEAD - 1], notes.as_bytes(), b"notes"];
    for (n, bytes) in (80..).zip(parts) {
        put(&part(n), 0o600);
        fs::write(dir.join(part(n)), bytes).unwrap();
        let time = if n == 81 { std::time::SystemTime::now() } else { old };
        fs::File::open(dir.join(part(n))).unwrap().set_modified(time).unwrap();
    }

    // Nothing has to be written in this search.
    check_guarded(&guarded(&home, &set), "with other files");
    assert!(fs::read(dir.join("lines.index")).unwrap() == index);
    let own = |more: &[&str]| {
        let mut all = foreign.clone();
        all.extend(more.iter().map(|s| s.to_string()));
        all.push(MARK.into());
        all.sort();
        all
    };
    let stay: Vec<String> = (81..86).map(part).collect();
    let stay: Vec<&str> = stay.iter().map(String::as_str).collect();
    assert_eq!(names(), own(&[&["lines.index"], &stay[..]].concat()));
    // The same for what has the name of the index, also when there is something to write.
    fs::write(dir.join("lines.index"), notes).unwrap();
    check_guarded(&guarded(&home, &set), "with notes in its place");
    assert_eq!(fs::read_to_string(dir.join("lines.index")).unwrap(), notes);
    // Somebody who deletes the index means these names.
    let run = home.run(&["--set", &set, "index", "delete"]);
    assert!(run.code == 0 && run.out.contains("no index"), "{run:?}");
    assert!(run.out.contains(r#"threadgrep did not make it: "lines.index.+5.part", "#), "{run:?}");
    assert!(run.out.contains(&format!("and {} more", foreign.len() - 5)), "{run:?}");
    assert_eq!(names(), own(&[]));
}

/// No search replaces a file whose first bytes are damaged, so its owner has to know what to do.
#[test]
fn the_state_of_a_damaged_index_says_what_to_do() {
    let (home, set) = known();
    let file = home.path(FILE);
    let run = |action: &str| home.run(&["--set", &set, "index", action]).out;
    let advice = "in its place. To delete it, run `threadgrep index delete`\n";
    assert!(!run("state").contains(advice), "the control: it is good");
    let mut bytes = fs::read(&file).unwrap();
    bytes[HEAD - 1] ^= 1;
    fs::write(&file, &bytes).unwrap();
    check_guarded(&guarded(&home, &set), "a damaged header");
    assert!(fs::read(&file).unwrap() == bytes, "the control: a search leaves it there");
    assert!(run("state").contains(advice), "{}", run("state"));
    run("delete");
    assert!(!file.exists() && !run("state").contains("in its place"));
    check_guarded(&guarded(&home, &set), "after it was deleted");
    assert!(run("state").contains(": 3 transcripts, "), "{}", run("state"));
}

/// It is written with one mode, so with any other it is not the file that was written.
#[test]
fn an_index_with_another_mode_is_not_used() {
    let (home, set) = known();
    let file = home.path(FILE);
    let good = fs::read(&file).unwrap();
    for mode in [0o400, 0o700, 0o640, 0o604, 0o4600] {
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        let state = home.run(&["--set", &set, "index", "state"]);
        assert!(state.out.contains("no index that this program can use"), "{mode:o}: {state:?}");
        assert!(state.out.contains("To delete it, run `threadgrep index delete`"), "{mode:o}: {state:?}");
        fs::remove_file(home.path(".claude/projects/p/more.jsonl")).ok();
        check_guarded(&guarded(&home, &set), "another mode");
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o7777, mode);
        let gone = home.run(&["--set", &set, "index", "delete"]);
        assert!(gone.out.contains(r#"did not make it: "lines.index""#) && file.exists(), "{gone:?}");
        assert!(!gone.out.contains("To delete it"), "it was no help: {gone:?}");
    }
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(home.run(&["--set", &set, "index", "state"]).out.contains(": 3 transcripts, "));
    assert!(fs::read(&file).unwrap() == good);
}

/// A source of the config can look into any folder, with any pattern.
#[test]
fn it_is_never_read_as_a_conversation() {
    let home = Home::new();
    home.claude("open", "/work/shop", &["the lantern report"]);
    let notes = |text: &str| format!("{}\n", json!({"role": "user", "text": text}));
    home.write("idx/said.jsonl", notes("a lantern report in the notes"));
    // The names of the index, and how it begins, are nothing special anywhere else.
    home.write("idx/lines.index", "tg-lines\n".to_owned() + &notes("a lantern report in a line"));
    home.write("idx.jsonl", notes("a lantern report beside a folder"));
    home.config(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~\"]\nfiles = [\"idx/**\", \"idx.jsonl\", \"link/*\", \"linked\"]\n\
         fields = { role = \"role\", text = \"text\" }\n\
         [custom.more]\nkind = \"jsonl\"\nroots = [\"~/idx/*/\"]\nfiles = [\"*\"]\n\
         fields = { role = \"role\", text = \"text\" }\n",
    );
    std::thread::sleep(SETTLE);
    let show = |id: &str| format!(r#"{{"version":1,"show":{{"ref":"{id}"}}}}"#).into_bytes();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let ids = ["notes:idx/said", "notes:idx/lines.index", "notes:idx/.threadgrep-index/lines.index", "notes:linked"];
    let requests: Vec<_> = [ASKED.to_vec()].into_iter().chain(ids.map(show)).collect();
    let answers = |set: &[&str]| {
        let mut all: Vec<String> = requests.iter().map(|r| home.serve_raw(set, r).out).collect();
        let ruled = [set, &["--exclude-file", &list]].concat();
        all.extend(requests.iter().map(|r| home.serve_raw(&ruled, r).out));
        all.push(home.run(&[set, &["--json", "lantern report"]].concat()).out);
        all.push(home.run(&[set, &["show", "notes:idx/lines.index"]].concat()).out);
        all.push(home.run(&[set, &["sources"]].concat()).out);
        all
    };
    let want = answers(&[]);
    for id in ["claude:open", "notes:idx/said", "notes:idx/lines.index", "notes:idx\""] {
        assert!(want[0].contains(id), "{id}: {}", want[0]);
    }
    assert!(want[1].contains("in the notes") && want[2].contains("in a line"), "{want:?}");
    let (own, serve) =
        ["index.folder", "serve.index"].map(|key| format!("{key}={}", home.path("idx").display())).into();
    let set = ["--set", &own, "--set", &serve];
    assert!(home.run(&[&set[..], &["index", "build"]].concat()).out.contains(": 1 transcripts, "));
    let index = home.path("idx/.threadgrep-index");
    let file = index.join("lines.index");
    // Links lead there too, and another search writes at this moment.
    symlink(&index, home.path("link")).unwrap();
    symlink(&file, home.path("linked")).unwrap();
    for (n, text) in [(1, String::new()), (2, "tg-lines".into()), (3, notes("a lantern report of a part"))] {
        let part = home.write(&format!("idx/.threadgrep-index/lines.index.{n:032x}.part"), text);
        fs::set_permissions(part, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let good = fs::read(&file).unwrap();
    let said = notes("a lantern report for Juniper Bay in the place of the index");
    for bytes in [&good[..], &[&b"X"[..], &good[1..]].concat(), said.as_bytes(), b""] {
        for set in [&set[..], &[]] {
            fs::write(&file, bytes).unwrap();
            assert_eq!(answers(set), want, "{:?}, {set:?}", &bytes[..bytes.len().min(8)]);
        }
    }
    let state = home.run(&[&set[..], &["index", "state"]].concat());
    assert_eq!(state.out.matches(&format!("{}: no index", file.display())).count(), 2, "{state:?}");
    let run = home.run(&[&set[..], &["index", "delete"]].concat());
    assert!(run.code == 0 && !index.exists() && home.path("idx/lines.index").exists(), "{run:?}");
    // Nobody has to have an index for this.
    for name in ["said.jsonl", "lines.index"] {
        home.write(&format!("idx/.threadgrep-index/{name}"), &said);
    }
    assert_eq!(answers(&[]), want);
    // Not even when the config names it.
    let more = "[custom.last]\nkind = \"jsonl\"\nroots = [\"~/linked\", \"~/link\", \"~/idx/.threadgrep-index/said.jsonl\"]\n\
                files = [\"*\"]\nfields = { role = \"role\", text = \"text\" }\n";
    let config = home.path(".config/threadgrep/config.toml");
    home.config(&(fs::read_to_string(config).unwrap() + more));
    for answer in answers(&[]) {
        assert!(!answer.contains("last:") && !answer.contains("place of the index"), "{answer}");
    }
}

/// A folder with the name is left out, and so is a link with it that leads to a folder. A file
/// is no index.
#[test]
fn only_a_folder_can_have_its_name() {
    let fields = "fields = { role = \"role\", text = \"text\" }\n";
    let custom = |name: &str, root: &str, files: &str| {
        format!("[custom.{name}]\nkind = \"jsonl\"\nroots = [\"{root}\"]\nfiles = [\"{files}\"]\n{fields}")
    };
    let notes = json!({"role": "user", "text": "the lantern report"}).to_string() + "\n";
    for (case, is_read) in [("file", true), ("link to a file", true), ("folder", false), ("link to a folder", false)] {
        for name in [".threadgrep-index", ".Threadgrep-Index"] {
            let home = Home::new();
            home.config(
                &[
                    custom("inside", "~", "idx/**"),
                    custom("named", &format!("~/idx/{name}"), "*"),
                    custom("some", "~/idx/.*", "*"),
                    custom("linked", "~/other", "*"),
                ]
                .concat(),
            );
            home.write("idx/said.jsonl", &notes);
            let own = home.path("idx").join(name);
            match case {
                "file" => drop(home.write(&format!("idx/{name}"), &notes)),
                "link to a file" => symlink(home.write("else", &notes), &own).unwrap(),
                "folder" => drop(home.write(&format!("idx/{name}/a.jsonl"), &notes)),
                _ => {
                    home.write("else/a.jsonl", &notes);
                    symlink(home.path("else"), &own).unwrap();
                }
            }
            symlink(&own, home.path("other")).unwrap();
            let set = format!("serve.index={}", home.path("idx").display());
            for set in [&[][..], &["--set", &set]] {
                let run = home.serve_raw(set, ASKED);
                let has = |id: &str| run.out.contains(&format!("\"{id}"));
                assert!(has("inside:idx/said"), "the control: {case}: {run:?}");
                // A file has the name that a link leads to.
                assert_eq!(has("inside:idx/.") || has("inside:else"), is_read, "{case}, {name}: {run:?}");
                for id in ["named:", "some:"] {
                    assert_eq!(has(id), is_read, "{case}, {name}, {id}: {run:?}");
                }
                // Another way to the folder of a link does not have the name.
                assert_eq!(has("linked:"), case != "folder", "{case}, {name}: {run:?}");
            }
        }
    }
}

/// A program can set the date back that it finds. That is seen.
#[test]
fn a_change_with_the_same_size_and_date_counts() {
    let home = Home::new();
    let meta =
        json!({"type": "user", "isMeta": true, "cwd": "/work/shop", "message": {"content": "the lantern report"}});
    let path =
        home.write(".claude/projects/p/open.jsonl", claude("/work/shop", &["a cart"]) + &meta.to_string() + "\n");
    std::thread::sleep(SETTLE);
    let set = format!("index.folder={}", home.path("index").display());
    assert!(home.run(&["--set", &set, "index", "build"]).out.contains(": 1 transcripts, "));
    let ask = |set: &[&str]| home.run(&[set, &["--json", "lantern report"]].concat()).out;
    assert!(!ask(&["--set", &set]).contains("claude:open"));
    let (before, text) = (path.metadata().unwrap(), fs::read_to_string(&path).unwrap());
    fs::write(&path, text.replace("true", "null")).unwrap();
    fs::File::options().append(true).open(&path).unwrap().set_modified(before.modified().unwrap()).unwrap();
    let now = path.metadata().unwrap();
    assert_eq!((now.len(), now.modified().unwrap()), (before.len(), before.modified().unwrap()));
    let want = ask(&[]);
    assert!(want.contains("claude:open"));
    assert_eq!(ask(&["--set", &set]), want);
}

/// What cannot be remembered any more leaves the index too.
#[test]
fn a_transcript_that_is_damaged_now_leaves_it() {
    let (home, set) = known();
    let count = || home.run(&["--set", &set, "index", "state"]).out;
    let path = home.path(".claude/projects/p/open.jsonl");
    let good = fs::read_to_string(&path).unwrap();
    let guarded_with = |text: &str| {
        fs::write(&path, text).unwrap();
        std::thread::sleep(SETTLE);
        guarded(&home, &set);
    };
    guarded_with(&format!("{good}{{\"type\":"));
    assert!(count().contains(": 2 transcripts, "), "{}", count());
    guarded_with(&good);
    assert!(count().contains(": 3 transcripts, "), "{}", count());
    // With a smaller limit for a line, it is not used. It is still right.
    let long = json!({"type": "progress", "data": "wool ".repeat(300_000)}).to_string();
    guarded_with(&format!("{good}{long}\n"));
    let list = home.path("list.toml").display().to_string();
    let run = home.serve_raw(&["--exclude-file", &list, "--set", &set, "--set", "limits.line_mb=1"], ASKED);
    assert!(!run.out.contains("claude:open"), "{run:?}");
    assert!(count().contains(": 3 transcripts, "), "{}", count());
}

#[test]
fn without_the_setting_nothing_is_written() {
    let home = Home::new();
    home.claude("open", "/work/shop", &["the lantern report"]);
    std::thread::sleep(SETTLE);
    let before = snapshot(home.dir.path());
    home.run(&["--json", "lantern"]);
    home.serve_raw(&[], ASKED);
    assert_eq!(home.run(&["index", "build"]).out, "index.folder: off\nserve.index: off\n");
    assert!(snapshot(home.dir.path()) == before);
}

#[test]
fn a_caller_cannot_ask_for_an_index() {
    let home = Home::new();
    home.claude("open", "/work/shop", &["the lantern report"]);
    for more in [r#""index":"/tmp/x""#, r#""search":{"queries":["a"],"index":true}"#] {
        let (answer, _) = home.serve(&[], format!("{{\"version\":1,{more}}}").as_bytes());
        assert_eq!(answer["error"]["code"], "bad_request", "{answer}");
    }
}

#[test]
fn a_place_that_is_not_private_is_not_used() {
    let (home, set) = known();
    let (folder, file) = (home.path(OWN), home.path(FILE));
    let good = fs::read(&file).unwrap();
    let mode = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    // Something was learned that has to be written, if the place was good.
    let ask = |what: &str| {
        home.claude("more", "/work/shop", &["one more", what]);
        std::thread::sleep(SETTLE);
        check_guarded(&guarded(&home, &set), what);
        home.run(&["--set", &set, "index", "build"])
    };

    for other in [0o755, 0o500, 0o701, 0o1700] {
        mode(&folder, other);
        let run = ask(&format!("mode {other:o}"));
        assert!(run.code != 0 && run.out.contains("chmod 700"), "{other:o}: {run:?}");
        for action in ["state", "delete"] {
            assert!(home.run(&["--set", &set, "index", action]).out.contains("chmod 700"), "{other:o}, {action}");
        }
        mode(&folder, 0o700);
        assert_eq!(fs::read(&file).unwrap(), good);
    }

    mode(&file, 0o644);
    ask("an open file");
    assert_eq!(fs::read(&file).unwrap(), good);
    fs::remove_file(&file).unwrap();

    let target = home.write("elsewhere", &good);
    symlink(&target, &file).unwrap();
    ask("a link");
    assert!(file.is_symlink() && fs::read(&target).unwrap() == good);
    fs::remove_file(&file).unwrap();

    assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
    ask("a pipe");
    fs::remove_file(&file).unwrap();

    fs::rename(&folder, home.path("real")).unwrap();
    symlink(home.path("real"), &folder).unwrap();
    let run = ask("a link to a folder");
    assert!(run.code != 0 && fs::read_dir(home.path("real")).unwrap().count() == 1, "{run:?}");
}

#[test]
fn a_folder_that_is_searched_cannot_hold_it() {
    let home = Home::new();
    home.claude("open", "/work/shop", &["the lantern report"]);
    symlink(home.path(".claude"), home.path("link")).unwrap();
    for folder in [".claude/index", "link/projects/p/open"] {
        let set = format!("index.folder={}", home.path(folder).display());
        let run = home.run(&["--set", &set, "index", "build"]);
        assert!(run.code != 0 && run.out.contains("which is searched"), "{run:?}");
        assert!(home.run(&["--json", "--set", &set, "lantern"]).out.contains("claude:open"));
        assert!(!home.path(folder).exists());
    }
}

#[test]
fn many_searches_can_use_it_at_once_and_be_stopped() {
    let (home, set) = known();
    let want = guarded(&home, &set).out;
    fs::remove_file(home.path(FILE)).unwrap();
    std::thread::scope(|scope| {
        for t in 0..6u64 {
            let (home, set, want) = (&home, &set, &want);
            scope.spawn(move || {
                for i in 0..12u64 {
                    if t == 0 {
                        // A new file, so that somebody always has something to write.
                        home.claude(&format!("x{i}"), "/work/lab", &["nothing"]);
                    }
                    let list = home.path("list.toml");
                    let mut child = home
                        .serve_command(&["--exclude-file", list.to_str().unwrap(), "--set", set])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap();
                    let _ = child.stdin.take().unwrap().write_all(ASKED);
                    if t % 2 == 1 {
                        std::thread::sleep(Duration::from_millis(3 * i));
                        let _ = child.kill();
                        child.wait().unwrap();
                    } else {
                        let out = child.wait_with_output().unwrap().stdout;
                        assert_eq!(String::from_utf8(out).unwrap(), *want);
                    }
                }
            });
        }
    });
    assert_eq!(guarded(&home, &set).out, want);
}

#[test]
fn a_full_disk_changes_no_answer() {
    let (home, set) = known();
    let file = home.path(FILE);
    let want = guarded(&home, &set).out;
    // No file can grow. The signal for that is ignored, so that writing fails instead.
    let serve = home.serve_command(&["--exclude-file", home.path("list.toml").to_str().unwrap(), "--set", &set]);
    let ask = || {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$0\" \"$@\""])
            .arg(serve.get_program())
            .args(serve.get_args())
            .env_clear()
            .env("HOME", home.dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(ASKED).unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    fs::remove_file(&file).unwrap();
    assert_eq!(ask(), want);
    assert_eq!(fs::read_dir(home.path(OWN)).unwrap().count(), 1, "nothing is left, except the mark");
    // The mark cannot be written either. A folder without it would never be used.
    fs::remove_dir_all(home.path(OWN)).unwrap();
    assert_eq!(ask(), want);
    assert_eq!(fs::read_dir(home.path("index")).unwrap().count(), 0, "nothing is left");
    assert_eq!(guarded(&home, &set).out, want);
    assert!(file.exists());
}

fn varint(from: &[u8], at: &mut usize) -> u64 {
    let (mut n, mut shift) = (0, 0);
    loop {
        let b = from[*at];
        *at += 1;
        n |= u64::from(b & 0x7f) << shift;
        shift += 7;
        if b < 0x80 {
            return n;
        }
    }
}

/// An index with good checksums, made by hand, that knows only the first line of every
/// transcript.
fn forged(good: &[u8]) -> Vec<u8> {
    let number = |at: usize| u64::from_le_bytes(good[at..at + 8].try_into().unwrap());
    let sum = |key: &[u8], body: &[u8]| {
        let step = |h: u64, b: &u8| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        [key, body].iter().fold(0xcbf2_9ce4_8422_2325, |h, part| step(part.iter().fold(h, step), &0xff))
    };
    let (mut out, mut at) = (good[..HEAD].to_vec(), HEAD);
    while at < good.len() {
        let (key, len) = (&good[at..at + 8], number(at + 16) as usize);
        let body = &good[at + 24..at + 24 + len];
        assert_eq!(number(at + 8), sum(key, body), "the control: this is how a checksum is made");
        // After the state: the longest line, and three numbers for a line.
        let mut end = 56;
        for _ in 0..4 {
            varint(body, &mut end);
        }
        assert!(end < len, "the control: there are more lines");
        let body = &body[..end];
        out.extend_from_slice(key);
        out.extend(sum(key, body).to_le_bytes());
        out.extend((end as u64).to_le_bytes());
        out.extend_from_slice(body);
        at += 24 + len;
    }
    out
}

/// What the index says decides nothing about what may be shown, and the text of an answer
/// never comes from the reading that used it. The same goes for the entries with the calls of
/// tools, which a search of the user makes.
#[test]
fn an_index_made_by_hand_shows_nothing_hidden() {
    let homes = [false, true].map(|has_calls| {
        let home = Home::new();
        home.config(QUIET);
        let late = |folder: &str, said: &str| {
            claude("/work/shop", &["the lantern report"]) + &claude(folder, &["it is late", said])
        };
        let file = |id: &str| format!(".claude/projects/p/{id}.jsonl");
        home.write(&file("open"), late("/work/shop", "a report on the second lantern"));
        home.write(&file("closed"), late("/work/vault", "nothing"));
        home.write(&file("told"), late("/work/shop", "ask Juniper Bay"));
        home.write("list.toml", LISTS[1]);
        (home, has_calls)
    });
    std::thread::sleep(SETTLE);
    for (home, has_calls) in &homes {
        let set = format!("serve.index={}", home.path("index").display());
        // Without the second search, a search of the user needs no calls.
        let below = if *has_calls { "loose.below=3" } else { "loose.below=0" };
        let folder = set.replace("serve.index", "index.folder");
        let own = || home.run(&["--json", "--set", &folder, "--set", below, "second lantern"]);
        if *has_calls {
            assert!(own().out.contains("a report on the second"), "the control: {:?}", own());
        }
        let want = guarded(home, &set);
        check_guarded(&want, "a good index");
        let index = home.path(FILE);
        let bad = forged(&fs::read(&index).unwrap());
        fs::write(&index, &bad).unwrap();
        let own = own();
        assert!(!own.out.contains("a report on the second"), "the control: this index is believed: {own:?}");
        let run = guarded(home, &set);
        check_guarded(&run, "made by hand");
        assert_eq!(run.out, want.out, "calls: {has_calls}");
        assert_eq!(fs::read(&index).unwrap(), bad, "the control: it was used and not replaced");
    }
}

#[test]
fn few_open_files_are_enough() {
    let home = Home::new();
    home.config("[search]\nthreads = 6\n");
    (0..80).for_each(|n| drop(home.claude(&format!("s{n}"), "/work/shop", &["the lantern report"])));
    home.write("list.toml", LISTS[1]);
    whole_t3(&home, "root");
    std::thread::sleep(SETTLE);
    let list = home.path("list.toml");
    let ask = |more: &[&str]| {
        let serve = home.serve_command(&[&["--exclude-file", list.to_str().unwrap()], more].concat());
        let mut child = std::process::Command::new("sh")
            .args(["-c", "ulimit -n 40; exec \"$0\" \"$@\""])
            .arg(serve.get_program())
            .args(serve.get_args())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(ASKED).unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    let want = ask(&[]);
    assert!(want.contains("claude:s0"), "{want}");
    let set = format!("serve.index={}", home.path("index").display());
    for what in ["it is made", "it is used"] {
        assert_eq!(ask(&["--set", &set]), want, "{what}");
    }
    assert!(home.path(FILE).exists());
}

/// The user's own searches and `serve` have an index each, and no program stays behind.
#[test]
fn each_index_has_its_own_folder_and_nothing_goes_on() {
    use std::os::unix::process::CommandExt;
    let (home, set) = known();
    let own = format!("index.folder={}", home.path("own").display());
    fs::remove_dir_all(home.path("index")).unwrap();
    let mut command = home.command(&["--json", "--set", &own, "--set", &set, "lantern"]);
    let child = command.process_group(0).stdout(Stdio::null()).spawn().unwrap();
    let group = child.id().to_string();
    child.wait_with_output().unwrap();
    let left = std::process::Command::new("pgrep").args(["-g", &group]).output().unwrap();
    assert!(left.stdout.is_empty(), "{left:?}");
    assert!(home.path("own/.threadgrep-index/lines.index").exists() && !home.path("index").exists());
    home.run(&["--set", &own, "index", "delete"]);
    home.serve_raw(&["--set", &own, "--set", &set], ASKED);
    assert!(!home.path("own/.threadgrep-index").exists() && home.path(FILE).exists());
}

/// Transcripts that are equal in score, time and id are in one order, which no thread and no
/// index changes. The limit cuts between them, so the order also decides which ones are there.
#[test]
fn equal_transcripts_are_in_one_order_with_and_without_an_index() {
    let home = Home::new();
    for folder in ["d", "b", "a", "c"] {
        for id in 0..8 {
            let (file, said) = (format!(".claude/projects/{folder}/s{id}.jsonl"), format!("a lantern {folder}"));
            home.write(&file, claude(&format!("/w/{folder}"), &[&said]));
        }
    }
    let list = home.write("list.toml", LISTS[1]).display().to_string();
    std::thread::sleep(SETTLE);
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 9}}).to_string();
    let index = |which: &str| {
        ["index.folder", "serve.index"].map(|key| format!("{key}={}", home.path(&format!("{which}/{key}")).display()))
    };
    let searches: [&[&str]; 6] = [
        &["--json", "--limit", "9", "lantern"],
        &["--json", "--limit", "9", "--sort", "date", "lantern"],
        &["--json", "--limit", "9", "--sort", "oldest", "lantern"],
        &["recent", "--json", "--limit", "9"],
        &["recent", "--json", "--limit", "9", "--set", "output.sort=oldest"],
        &["recent", "--limit", "9"],
    ];
    let lists: [&[&str]; 2] = [&[], &["--exclude-file", &list]];
    let get = |threads: &str, index: Option<&[String; 2]>| -> Vec<String> {
        let threads = format!("search.threads={threads}");
        let mut set = vec!["--set", &threads];
        index.into_iter().flatten().for_each(|key| set.extend(["--set", key]));
        let own = searches.iter().map(|search| home.run(&[&set[..], search].concat()));
        let served = lists.iter().map(|list| home.serve_raw(&[&set[..], list].concat(), ask.as_bytes()));
        let done = |run: Run| {
            assert_eq!(run.code, 0, "{run:?}");
            run.out
        };
        own.chain(served).map(done).collect()
    };
    let want = get("1", None);
    for (i, got) in want.iter().enumerate() {
        // Each has it as its title and as its text. Of the third id, only one is left.
        assert_eq!(got.matches("a lantern ").count(), 2 * 9, "{i}: {got}");
        assert!(["a", "b", "c", "d"].iter().all(|f| got.contains(&format!("a lantern {f}"))), "{i}: {got}");
    }
    for round in 0..5 {
        let new = index(&format!("index-{round}"));
        for threads in ["1", "2", "6"] {
            // With an index, first while it is made and then while it is used.
            for (what, index) in [("without", None), ("with", Some(&new)), ("again with", Some(&new))] {
                for (i, (got, want)) in get(threads, index).iter().zip(&want).enumerate() {
                    assert_eq!(got, want, "{what} an index, {threads} threads, command {i}");
                }
            }
        }
        for key in ["index.folder", "serve.index"] {
            assert!(home.path(&format!("index-{round}/{key}/.threadgrep-index/lines.index")).exists(), "{key}");
        }
    }
}
