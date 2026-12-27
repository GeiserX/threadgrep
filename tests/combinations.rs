//! `threadgrep serve` with several rules at once. A caller must not be able to tell
//! a store with hidden conversations from one that never had them. All names are
//! invented.

mod common;
use common::{Home, TOTALS, claude, pack, whole_t3};
use proptest::prelude::*;
use serde_json::{Value, json};

const LIST: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const PROJECTS: [&str; 3] = ["open", "secret", "gone"];

fn search(more: Value) -> Vec<u8> {
    let mut search = json!({"queries": ["lantern"], "limit": 100, "subagents": true, "hidden": true});
    search.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    json!({"version": 1, "search": search}).to_string().into_bytes()
}

fn show(id: &str) -> Vec<u8> {
    json!({"version": 1, "show": {"ref": id, "before": 100, "after": 100, "hidden": true}}).to_string().into_bytes()
}

fn refs(v: &Value) -> Vec<String> {
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let mut out: Vec<String> = all.iter().map(|c| c["ref"].as_str().unwrap().into()).collect();
    out.sort();
    out
}

/// The same with the other names of each: a thread and its session are one.
fn names(v: &Value) -> Vec<String> {
    let mut out = refs(v);
    let all = v["search"]["conversations"].as_array().unwrap().iter();
    out.extend(all.flat_map(|c| c["also"].as_array().unwrap()).map(|n| n.as_str().unwrap().to_owned()));
    out.sort();
    out
}

/// Every store and folder is there, and no conversation. `gone` is not there.
struct Site {
    home: Home,
    base: String,
    db: rusqlite::Connection,
}

fn site() -> Site {
    let home = Home::new();
    for folder in ["open", "secret", "packs", ".claude/projects/p", ".codex/sessions"] {
        std::fs::create_dir_all(home.path(folder)).unwrap();
    }
    home.config("[[archives]]\npath = \"~/packs\"\nsource = \"claude\"\nfiles = [\"{name}.*.tar.gz\"]\n");
    let base = home.dir.path().canonicalize().unwrap().display().to_string();
    let db = whole_t3(&home, "human");
    db.execute_batch(
        "delete from orchestration_v2_projection_threads; delete from orchestration_v2_projection_messages;
         delete from orchestration_v2_projection_provider_threads; delete from projection_projects;",
    )
    .unwrap();
    for name in PROJECTS {
        db.execute("insert into projection_projects values(?1, ?2)", [name, &format!("{base}/{name}")]).unwrap();
    }
    Site { home, base, db }
}

impl Site {
    fn at(&self, folder: &str) -> String {
        format!("{}/{folder}", self.base)
    }

    fn lines(&self, folder: &str, more: Value, text: &str) -> String {
        let line = claude(&self.at(folder), &[text]);
        let mut line: Value = serde_json::from_str(&line).unwrap();
        line.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        format!("{line}\n")
    }

    fn session(&self, path: &str, folder: &str, more: Value) {
        self.write(&format!(".claude/projects/p/{path}.jsonl"), &self.lines(folder, more, "a lantern"));
    }

    fn thread(&self, id: &str, project: &str, payload: Value, text: &str) {
        let add = "insert into orchestration_v2_projection_threads values(?1, ?2, 'Thread', null, null, ?3)";
        self.db.execute(add, [id, project, &payload.to_string()]).unwrap();
        let add = "insert into orchestration_v2_projection_messages values('m-' || ?1, ?1, 'user', '2030-01-02T10:00:00.000Z', ?2)";
        self.db.execute(add, [id, &json!({"text": text}).to_string()]).unwrap();
    }

    fn drives(&self, id: &str, login: &str) {
        self.drives_as(id, id, login);
    }

    /// The thread runs a session with another id.
    fn drives_as(&self, id: &str, session: &str, login: &str) {
        let payload = json!({"nativeThreadRef": {"nativeId": session}, "providerInstanceId": login});
        let add = "insert into orchestration_v2_projection_provider_threads values(?1, ?1, 'claudeAgent', ?2)";
        self.db.execute(add, [id, &payload.to_string()]).unwrap();
    }

    fn write(&self, rel: &str, text: &str) -> String {
        self.home.write(rel, text).display().to_string()
    }

    fn list(&self) -> String {
        self.write("list.toml", LIST)
    }

    /// The answer without what differs between two home folders.
    fn ask(&self, args: &[&str], request: &[u8]) -> (Value, i32) {
        let (v, code) = self.home.serve(args, request);
        let text = v.to_string().replace(&self.base, "HOME").replace(self.home.dir.path().to_str().unwrap(), "HOME");
        (serde_json::from_str(&text).unwrap(), code)
    }

    fn found(&self, args: &[&str]) -> Vec<String> {
        let got = refs(&self.ask(args, &search(json!({}))).0);
        for id in &got {
            assert_eq!(self.ask(args, &show(id)).1, 0, "{id} {args:?}");
        }
        got
    }
}

/// What came out of a conversation that a folder rule hides holds its text.
#[test]
fn a_refused_conversation_takes_along_what_came_out_of_it() {
    let s = site();
    let open = s.at("open");
    s.session("ok", "open", json!({}));
    s.session("ok-fork", "open", json!({"forkedFrom": {"sessionId": "ok"}}));
    s.session("far", "secret", json!({}));
    s.session("fork", "open", json!({"forkedFrom": {"sessionId": "far"}}));
    s.session("fork-of-fork", "open", json!({"forkedFrom": {"sessionId": "fork"}}));
    s.session("far/subagents/agent-a", "open", json!({"sessionId": "far"}));
    s.thread("t1", "secret", json!({}), "a lantern");
    s.thread("t2", "open", json!({"forkedFrom": {"type": "thread", "threadId": "t1"}}), "a lantern");
    let logins = s.write("logins", "~/.claude me\n");
    let want = ["claude:ok", "claude:ok-fork"];
    assert_eq!(s.found(&["--only-under", &open]).len(), 6, "the control: each is judged by its own folder");
    for more in [&["--strict"][..], &["--exclude-file", &s.list()], &["--only-login", "me", "--login-of", &logins]] {
        assert_eq!(s.found(&[&["--only-under", &open], more].concat()), want, "{more:?}");
    }

    // The same for an archived origin, unless the conversation is also live.
    let s = site();
    s.home.write("packs/old.1.tar.gz", pack(&[("old.jsonl", &s.lines("open", json!({}), "a lantern"), 9)]));
    s.session("fork", "open", json!({"forkedFrom": {"sessionId": "old"}}));
    assert_eq!(s.found(&["--strict"]), ["claude:fork", "claude:old"], "the control");
    assert_eq!(s.found(&["--strict", "--no-archive"]), [""; 0]);
    s.session("old", "open", json!({}));
    assert_eq!(s.found(&["--strict", "--no-archive"]), ["claude:fork", "claude:old"]);
    // A file that is not packed is a record of its own.
    s.home.config("[[archives]]\npath = \"~/packs\"\nsource = \"claude\"\n");
    s.write("packs/old.jsonl", &s.lines("open", json!({}), "a lantern"));
    assert_eq!(s.found(&["--strict", "--no-archive"]), ["claude:fork", "claude:old"]);
    std::fs::remove_file(s.home.path(".claude/projects/p/old.jsonl")).unwrap();
    assert_eq!(s.found(&["--strict", "--no-archive"]), [""; 0]);

    // And for a fork of a subagent where none may pass.
    let s = site();
    s.session("ok", "open", json!({}));
    s.session("ok/subagents/agent-a", "open", json!({"sessionId": "ok"}));
    s.session("fork", "open", json!({"forkedFrom": {"sessionId": "agent-a"}}));
    assert_eq!(s.found(&["--strict"]).len(), 3, "the control");
    assert_eq!(s.found(&["--strict", "--no-subagents"]), ["claude:ok"]);
}

#[test]
fn an_older_state_can_break_every_rule() {
    let s = site();
    let open = s.at("open");
    let good = s.lines("open", json!({}), "a lantern");
    s.session("ok", "open", json!({}));
    let logins = s.write("logins", "~/packs/new me\n~/packs/old other\n~/packs/more me\n~/.claude me\n");
    s.home.config("[[archives]]\npath = \"~/packs\"\nsource = \"claude\"\nfiles = [\"**/{name}.*.tar.gz\"]\n");
    let login = ["--only-login", "me", "--login-of", &logins];
    let folder = ["--only-under", &open, "--strict"];
    let cases: [(&str, &[&str], &str, String); 6] = [
        ("the folder", &folder, "more", s.lines("secret", json!({}), "a lantern")),
        ("no folder", &["--strict"], "more", good.replace("\"cwd\"", "\"dir\"")),
        ("a folder that is gone", &["--strict"], "more", s.lines("gone", json!({}), "a lantern")),
        ("the login", &login, "old", good.clone()),
        ("an unknown login", &login, "nobody", good.clone()),
        ("the origin", &["--strict"], "more", s.lines("open", json!({"sessionId": "lost"}), "a lantern")),
    ];
    let mut wrong = Vec::new();
    for (what, args, place, older) in cases {
        let _ = std::fs::remove_dir_all(s.home.path("packs"));
        s.home.write("packs/new/s1.2.tar.gz", pack(&[("s1.jsonl", &good, 20)]));
        assert_eq!(s.found(args), ["claude:ok", "claude:s1"], "the control: {what}");
        s.home.write(&format!("packs/{place}/s1.1.tar.gz"), pack(&[("s1.jsonl", &older, 10)]));
        assert_eq!(s.found(&[]), ["claude:ok", "claude:s1"], "the control: {what}");
        if s.found(args) != ["claude:ok"] {
            wrong.push(what);
        }
    }
    assert_eq!(wrong, [""; 0]);
}

/// A store with only hidden conversations answers like one without any.
#[test]
fn a_store_with_only_hidden_conversations_looks_empty() {
    let (full, clean) = (site(), site());
    let named = full.lines("open", json!({}), "a lantern for Juniper Bay");
    full.home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &named, 9)]));
    full.write(".codex/sessions/rollout-x.jsonl", "{\"type\":\"session_me\n");
    full.home.config(&(std::fs::read_to_string(full.home.path(".config/threadgrep/config.toml")).unwrap()));
    for s in [&full, &clean] {
        std::fs::remove_file(s.home.path(".t3/userdata/statev2.sqlite")).unwrap();
    }
    let (a, b) = (full.list(), clean.list());
    for more in [
        json!({}),
        json!({"archived": "exclude"}),
        json!({"archived": "only"}),
        json!({"sources": ["claude"]}),
        json!({"sources": ["codex"]}),
        json!({"sources": ["t3code"]}),
    ] {
        let request = search(more.clone());
        let got = full.ask(&["--exclude-file", &a], &request);
        assert_eq!(got, clean.ask(&["--exclude-file", &b], &request), "{more}");
        assert_eq!(got.1, 0, "{more}: {}", got.0);
    }
}

/// The caller cannot choose a time limit that some hidden conversations use up.
#[test]
fn a_short_time_limit_gives_no_answer_in_part() {
    let (full, clean) = (site(), site());
    // One long text with many names, so that the disk holds it once.
    let text = "some words that the tool wrote ".repeat(250_000);
    let long = full.write("long.txt", &format!("{text} for Juniper Bay"));
    for i in 0..80 {
        full.session(&format!("h{i}"), "open", json!({}));
        let beside = full.home.path(&format!(".claude/projects/p/h{i}/tool-results"));
        std::fs::create_dir_all(&beside).unwrap();
        std::fs::hard_link(&long, beside.join("a.txt")).unwrap();
    }
    for s in [&full, &clean] {
        s.session("ok", "open", json!({}));
        s.write(".claude/projects/p/ok.jsonl", &s.lines("open", json!({}), "it is about a lantern in the end"));
    }
    let request = search(json!({"seconds": 1}));
    let got = full.ask(&["--exclude-file", &full.list()], &request);
    assert_eq!(got, clean.ask(&["--exclude-file", &clean.list()], &request));
    // With the limit of the owner, it is an answer to everything or to nothing.
    let (v, _) = full.ask(&["--exclude-file", &full.list(), "--max-seconds", "1"], &request);
    assert!(v["error"]["code"] == "broken" || v == got.0, "{v:#}");
}

/// Nothing is read for a source that the caller may not ask for, so nothing about
/// it can show, not even that it is damaged.
#[test]
fn a_forbidden_source_is_not_looked_at() {
    let s = site();
    s.session("ok", "open", json!({}));
    s.thread("t1", "open", json!({}), "a lantern for Juniper Bay");
    let list = s.list();
    let args = ["--exclude-file", &list, "--only-source", "claude"];
    let count = |s: &Site| {
        s.ask(&[&TOTALS[..], &args].concat(), &search(json!({}))).0["search"]["searched"]["excluded"].clone()
    };
    assert_eq!(count(&s), 0);
    s.write(".claude/projects/p/named.jsonl", &s.lines("open", json!({}), "a lantern for Juniper Bay"));
    assert_eq!(count(&s), 1, "the control");
    let nothing = s.ask(&args, &show("claude:nothing"));
    assert_eq!(s.ask(&args, &show("t3code:t1")), nothing);
    s.db.execute_batch("drop table orchestration_v2_projection_messages").unwrap();
    assert_eq!(s.ask(&args, &show("claude:ok")).0["error"]["code"], "broken", "the control");
    assert_eq!(s.ask(&args, &show("t3code:t1")), nothing);
}

#[test]
fn a_name_is_heard_in_a_long_path_and_beside_a_zero_byte() {
    let deep = "folder-with-a-name/".repeat(12);
    let random = "Zk3vQ9xT1bLw8RfY2mHc7NpD4sGj6KaU5eWoXiBq0tVyCrEnSlMzPhFdAgJuOI";
    let encoded = format!("{}/{}", random.repeat(4), random.repeat(4));
    let cases = [
        ("a path", format!("/{deep}juniper-bay/x"), true),
        ("a path with random names", format!("/{random}/{random}/{random}/juniper-bay-{random}/x"), true),
        ("a short name in a path", format!("/{deep}JB/x"), true),
        ("one word", format!("{}/JuniperBay", "a".repeat(220)), true),
        // Encoded data can hold a short word by chance.
        ("encoded data", format!("{encoded}/jb+/{encoded}"), false),
    ];
    for (what, path, is_hidden) in cases {
        let s = site();
        s.session("ok", "open", json!({}));
        s.session("a", "open", json!({"odd": path}));
        let list = s.write("list.toml", &format!("{LIST}[[terms]]\nwords = [\"JB\"]\nwhole_words = true\n"));
        assert_eq!(s.found(&["--exclude-file", &list]).len(), if is_hidden { 1 } else { 2 }, "{what}");
    }
    // SQLite keeps a text with a zero byte in it.
    let s = site();
    s.session("ok", "open", json!({}));
    s.thread("t1", "open", json!({}), "a lantern");
    s.db.execute_batch("create table orchestration_v2_projection_notes(thread_id text, note)").unwrap();
    let add = "insert into orchestration_v2_projection_notes values('t1', ?1)";
    s.db.execute(add, ["a\0b"]).unwrap();
    assert_eq!(s.found(&["--exclude-file", &s.list()]).len(), 2, "the control");
    s.db.execute(add, ["a\0b for Juniper Bay"]).unwrap();
    assert_eq!(s.found(&["--exclude-file", &s.list()]), ["claude:ok"]);
}

#[test]
fn strict_refuses_when_no_folder_matches_an_archive() {
    let s = site();
    s.session("ok", "open", json!({}));
    for (path, is_there) in [("~/pack*", true), ("~/attic-?", false), ("~/attic", false)] {
        s.home.config(&format!("[[archives]]\npath = \"{path}\"\nsource = \"claude\"\n"));
        let (v, code) = s.ask(&["--strict"], &search(json!({})));
        assert_eq!(code, if is_there { 0 } else { 2 }, "{path}: {v:#}");
    }
    // An empty store is there, and the caller cannot tell it from a hidden one.
    s.home.config("");
    assert_eq!(s.ask(&["--strict", "--only-source", "codex"], &search(json!({}))).1, 0);
    std::fs::remove_dir_all(s.home.path(".codex")).unwrap();
    assert_eq!(s.ask(&["--strict", "--only-source", "codex"], &search(json!({}))).1, 2);
}

/// Without the option, the answer of the subagent stays visible in its parent.
#[test]
fn a_subagent_can_hide_the_one_that_started_it() {
    type Put<'a> = &'a dyn Fn(&Site);
    let elsewhere = json!({"sessionId": "a"});
    let cases: [(&str, Put); 7] = [
        ("the folder", &|s| s.session("a/subagents/agent-b", "secret", elsewhere.clone())),
        ("a folder that is gone", &|s| s.session("a/subagents/agent-b", "gone", elsewhere.clone())),
        ("the origin", &|s| {
            s.session("a/subagents/agent-b", "open", json!({"sessionId": "a", "forkedFrom": {"sessionId": "lost"}}))
        }),
        ("the login", &|s| s.session("a/subagents/agent-bad", "open", elsewhere.clone())),
        ("a subagent of a subagent", &|s| {
            s.session("a/subagents/agent-b", "open", elsewhere.clone());
            s.session("agent-b/subagents/agent-c", "secret", json!({"sessionId": "agent-b"}));
        }),
        ("a delegated thread", &|s| {
            s.thread("a", "open", json!({"providerInstanceId": "me"}), "a lantern");
            s.drives("a", "me");
            s.thread(
                "t2",
                "secret",
                json!({"providerInstanceId": "me", "delegatedFrom": {"threadId": "a"}}),
                "a lantern",
            );
        }),
        ("a subagent in a pack", &|s| {
            std::fs::remove_file(s.home.path(".claude/projects/p/a.jsonl")).unwrap();
            let (own, agent) = (s.lines("open", json!({}), "a lantern"), s.lines("secret", elsewhere.clone(), "x"));
            let files = [("a.jsonl", own.as_str(), 9), ("a/subagents/agent-b.jsonl", &agent, 9)];
            s.home.write("packs/a.1.tar.gz", pack(&files));
        }),
    ];
    for (what, put) in cases {
        let s = site();
        s.session("ok", "open", json!({}));
        s.session("ok/subagents/agent-ok", "open", json!({"sessionId": "ok"}));
        s.session("a", "open", json!({}));
        s.session("fork", "open", json!({"forkedFrom": {"sessionId": "a"}}));
        put(&s);
        let (open, logins) = (s.at("open"), s.write("logins", "agent-bad other\n~/.claude me\n~/packs me\n"));
        let args = ["--strict", "--only-under", &open, "--only-login", "me", "--login-of", &logins];
        let without = s.found(&args);
        assert!(without.iter().any(|id| id == "claude:a" || id == "t3code:a"), "stays without it: {what}: {without:?}");
        let with = s.found(&[&args[..], &["--hide-parents"]].concat());
        assert_eq!(with, ["claude:agent-ok", "claude:ok"], "{what}");
    }
    // It also works with nothing but a folder rule.
    let s = site();
    s.session("a", "open", json!({}));
    s.session("a/subagents/agent-b", "secret", elsewhere.clone());
    let open = s.at("open");
    assert_eq!(s.found(&["--only-under", &open]), ["claude:a"]);
    assert_eq!(s.found(&["--only-under", &open, "--hide-parents"]), [""; 0]);
    // `show` hides the same as a search, also when this is the only rule.
    let s = site();
    s.session("a", "open", json!({}));
    s.session("ok", "open", json!({}));
    s.write(".claude/projects/p/a/subagents/agent-b.jsonl", "{\"type\n");
    assert_eq!(s.found(&["--hide-parents"]), ["claude:ok"]);
    assert_eq!(s.ask(&["--hide-parents"], &show("claude:a")).1, 2);
    assert_eq!(s.ask(&["--hide-parents"], &show("claude:ok")).1, 0);
    // A forbidden subagent says nothing against its parent.
    let s = site();
    s.session("ok", "open", json!({}));
    s.session("ok/subagents/agent-ok", "open", json!({"sessionId": "ok"}));
    assert_eq!(s.found(&["--strict", "--hide-parents", "--no-subagents"]), ["claude:ok"]);
    // Neither does one that it started itself, unless that breaks a rule.
    let rules = ["--strict", "--hide-parents", "--no-subagents", "--only-under", &s.at("open")];
    let below = |folder| {
        let mut nested = s.lines(folder, json!({"sessionId": "agent-ok"}), "a lantern");
        nested.push_str(&s.lines(folder, json!({"sessionId": "ok"}), "a lantern"));
        s.write(".claude/projects/p/ok/subagents/agent-ok/subagents/agent-deep.jsonl", &nested);
        s.found(&rules)
    };
    assert_eq!(below("open"), ["claude:ok"]);
    assert_eq!(below("secret"), [""; 0]);
}

/// A broken link or a file that cannot be read hides what it belongs to, and
/// nothing else.
#[test]
fn a_broken_link_hides_only_its_own_conversation() {
    use std::os::unix::fs::symlink;
    let fill = |s: &Site| {
        for id in ["s1", "s2", "s3"] {
            s.session(id, "open", json!({}));
        }
        s.session("s1/subagents/agent-a", "open", json!({"sessionId": "s1"}));
        // One thread has its transcript here, and one no longer.
        for (thread, session) in [("t3", "s3"), ("t9", "deleted")] {
            s.thread(thread, "open", json!({"providerInstanceId": "me"}), "a lantern");
            s.drives_as(thread, session, "me");
        }
    };
    let all = ["claude:agent-a", "claude:s1", "claude:s2", "claude:s3", "t3code:t3", "t3code:t9"];
    let without = |gone: &[&str]| all.into_iter().filter(|id| !gone.contains(id)).collect::<Vec<_>>();
    let root = ".claude/projects";
    let cases: [(&str, &[&str]); 8] = [
        ("p/notes", &[]),
        ("latest", &[]),
        ("p/x.jsonl", &[]),
        ("p/deleted.jsonl", &["t3code:t9"]),
        ("p/s2/subagents", &["claude:s2"]),
        ("p/s2/subagents/agent-b.jsonl", &["claude:s2"]),
        ("p/s1/tool-results/a.txt", &["claude:s1", "claude:agent-a"]),
        ("p/s3/tool-results", &["claude:s3", "t3code:t3"]),
    ];
    for (link, gone) in cases {
        for to in ["nowhere", "itself"] {
            let s = site();
            fill(&s);
            let path = s.home.path(&format!("{root}/{link}"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(if to == "itself" { path.clone() } else { s.home.path("nowhere") }, &path).unwrap();
            for args in [&["--strict"][..], &["--exclude-file", &s.list()], &["--strict", "--hide-parents"]] {
                let (v, _) = s.ask(args, &search(json!({})));
                assert_eq!(names(&v), without(gone), "{link} {to} {args:?}");
                assert_eq!(v["search"]["searched"]["warnings"], json!([]), "{link}");
            }
        }
    }
}

/// A hidden fork does not hide its origin, also when there is an older state of it.
#[test]
fn an_older_state_of_a_hidden_fork_leaves_the_origin() {
    let s = site();
    let from = json!({"forkedFrom": {"sessionId": "s1"}});
    s.session("s1", "open", json!({}));
    s.session("fork", "open", from.clone());
    let logins = s.write("logins", "claude:s1 me\nclaude:fork other\n");
    let rules = ["--only-login", "me", "--login-of", &logins];
    assert_eq!(s.found(&rules), ["claude:s1"], "the control");
    let older = s.lines("open", from.clone(), "a lantern");
    s.home.write("packs/fork.1.tar.gz", pack(&[("fork.jsonl", &older, 10)]));
    assert_eq!(s.found(&rules), ["claude:s1"]);
    assert_eq!(s.ask(&rules, &show("claude:s1")).1, 0);

    // The same when only the older state breaks a rule, for its folder.
    let s = site();
    s.session("s1", "open", json!({}));
    s.session("fork", "open", from.clone());
    let (open, list) = (s.at("open"), s.list());
    let rules = ["--only-under", &open, "--exclude-file", &list];
    assert_eq!(s.found(&rules), ["claude:fork", "claude:s1"], "the control");
    s.home.write("packs/fork.1.tar.gz", pack(&[("fork.jsonl", &s.lines("secret", from.clone(), "a lantern"), 10)]));
    assert_eq!(s.found(&rules), ["claude:s1"]);
    // A name in it hides both.
    s.home.write("packs/fork.1.tar.gz", pack(&[("fork.jsonl", &s.lines("open", from, "for Juniper Bay"), 10)]));
    assert_eq!(s.found(&rules), [""; 0]);
}

/// With a folder rule alone, a damaged line hides nothing, in a search and in `show`.
#[test]
fn a_damaged_line_counts_the_same_for_show() {
    let s = site();
    s.write(".claude/projects/p/s1.jsonl", &(s.lines("open", json!({}), "a lantern") + "{\"type\n"));
    let open = s.at("open");
    assert_eq!(s.found(&["--only-under", &open]), ["claude:s1"]);
    assert_eq!(s.ask(&["--only-under", &open], &show("claude:s1")).1, 0);
    assert_eq!(s.found(&["--only-under", &open, "--strict"]), [""; 0]);
    assert_eq!(s.ask(&["--only-under", &open, "--strict"], &show("claude:s1")).1, 2);
}

/// A fork of a deleted conversation has nothing to do with another damaged file.
#[test]
fn a_damaged_file_says_nothing_about_a_deleted_origin() {
    let s = site();
    let pi = |id: &str, more: Value, end: &str| {
        let mut first = json!({"type": "session", "version": 3, "id": id, "cwd": s.at("open")});
        first.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let said = json!({"type": "message", "timestamp": "2030-01-02T10:00:00.000Z", "message": {"role": "user", "content": "a lantern"}});
        s.write(&format!(".pi/agent/sessions/2030-01-02T10-00-00-000Z_{id}.jsonl"), &format!("{first}\n{said}\n{end}"));
    };
    pi("fork", json!({"parentSession": "/x/2030-01-02T10-00-00-000Z_deleted.jsonl"}), "");
    pi("other", json!({}), "{\"type\n");
    assert_eq!(s.found(&["--exclude-file", &s.list()]), ["pi:fork"]);
    assert_eq!(s.found(&["--exclude-file", &s.list(), "--strict"]), [""; 0], "its origin is not known");
}

/// What is there and cannot be read hides everything that can be in it.
#[test]
fn an_unreadable_folder_hides_what_can_be_in_it() {
    use std::os::unix::fs::PermissionsExt;
    let close = |path: &std::path::Path, mode| std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
    let s = site();
    s.session("s1", "open", json!({}));
    s.session("s2", "open", json!({}));
    s.session("s2/subagents/agent-a", "open", json!({"sessionId": "s2"}));
    s.write(".claude/projects/q/s3.jsonl", &s.lines("open", json!({}), "a lantern for Juniper Bay"));
    for (thread, session) in [("t1", "s1"), ("t3", "s3")] {
        s.thread(thread, "open", json!({"providerInstanceId": "me"}), "a lantern");
        s.drives_as(thread, session, "me");
    }
    let list = s.list();
    let folder = s.home.path(".claude/projects/q");
    let all = ["claude:agent-a", "claude:s1", "claude:s2", "t3code:t1"];
    for args in [&["--exclude-file", &list][..], &["--exclude-file", &list, "--strict"]] {
        assert_eq!(s.ask(args, &search(json!({}))).0["search"]["searched"]["warnings"], json!([]), "the control");
        // Root can read everything, for example in a container.
        if nix::unistd::getuid().is_root() {
            continue;
        }
        close(&folder, 0o000);
        let (v, _) = s.ask(args, &search(json!({})));
        close(&folder, 0o755);
        // The thread names a session that can be in there.
        assert_eq!(names(&v), all, "{args:?}");
        assert!(v["search"]["searched"]["warnings"].to_string().contains("could not be read"), "{v:#}");
        let own = s.home.path(".claude/projects/p/s2/subagents");
        close(&own, 0o000);
        let (v, _) = s.ask(args, &search(json!({})));
        close(&own, 0o755);
        assert_eq!(names(&v), ["claude:s1", "t3code:t1"], "{args:?}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    Live,
    Packed,
    /// Only a thread, or a thread with its session.
    Thread,
    Driven,
    Codex,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Origin {
    None,
    Agent(usize),
    Fork(usize),
    Lost,
}

/// Where the hidden name is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Name {
    None,
    Said,
    Tool,
    Beside,
    Title,
}

#[derive(Clone, Debug)]
struct Talk {
    form: Form,
    origin: Origin,
    name: Name,
    /// In `PROJECTS`.
    place: usize,
    /// The folder of its thread, which can be another one.
    thread: usize,
    /// 0 the allowed one, 1 another, 2 not known.
    login: u8,
    is_damaged: bool,
    /// An older state in an archive: 0 none, 1 in order, 2 with the name, 3 in
    /// another folder, 4 damaged.
    older: u8,
}

#[derive(Clone, Debug)]
struct Rules {
    list: bool,
    strict: bool,
    under: bool,
    logins: bool,
    no_archive: bool,
    no_agents: bool,
    hide_parents: bool,
    /// 0 all, 1 Claude Code, 2 Codex, 3 T3 Code
    source: u8,
}

fn talk() -> impl Strategy<Value = Talk> {
    use prop::sample::select;
    let form = select(vec![
        Form::Live,
        Form::Live,
        Form::Live,
        Form::Packed,
        Form::Packed,
        Form::Thread,
        Form::Driven,
        Form::Codex,
    ]);
    let origin = prop_oneof![
        2 => Just(Origin::None),
        3 => (0..6usize).prop_map(Origin::Agent),
        3 => (0..6usize).prop_map(Origin::Fork),
        1 => Just(Origin::Lost),
    ];
    let name = prop_oneof![8 => Just(Name::None), 1 => select(vec![Name::Said, Name::Tool, Name::Beside, Name::Title])];
    let place = || prop_oneof![5 => Just(0usize), 2 => Just(1), 1 => Just(2)];
    let login = prop_oneof![5 => Just(0u8), 1 => Just(1), 1 => Just(2)];
    let older = prop_oneof![6 => Just(0u8), 1 => 1..5u8];
    let places = (place(), place());
    (form, origin, name, places, login, prop::bool::weighted(0.04), older).prop_map(
        |(form, origin, name, (place, thread), login, is_damaged, older)| {
            let thread = if form == Form::Driven { thread } else { place };
            Talk { form, origin, name, place, thread, login, is_damaged, older }
        },
    )
}

/// Brings what cannot be stored into a form that can.
fn settle(mut talks: Vec<Talk>) -> Vec<Talk> {
    for i in 0..talks.len() {
        let is_session = |t: &Talk| {
            matches!(t.form, Form::Live | Form::Packed | Form::Driven) && !matches!(t.origin, Origin::Agent(_))
        };
        // The next one that another one can come from.
        let from = |of: usize| (0..i).map(|n| (of + n) % i).find(|n| is_session(&talks[*n]));
        let origin = match talks[i].origin {
            Origin::Agent(of) => from(of).map_or(Origin::None, Origin::Agent),
            Origin::Fork(of) => from(of).map_or(Origin::None, Origin::Fork),
            other => other,
        };
        let t = &mut talks[i];
        t.origin = if matches!(t.form, Form::Thread | Form::Codex) { Origin::None } else { origin };
        if matches!(t.origin, Origin::Agent(_)) {
            (t.form, t.thread) = (Form::Live, t.place);
        }
        // A thread has no such place, and a subagent and Codex have no packs here.
        if t.form == Form::Thread || t.form == Form::Codex {
            t.name = if t.name == Name::None { Name::None } else { Name::Said };
        }
        if !is_session(t) {
            t.older = 0;
        }
        if t.form == Form::Thread {
            t.is_damaged = false;
        }
    }
    talks
}

fn rules() -> impl Strategy<Value = Rules> {
    let some = || prop::bool::weighted(0.5);
    let source = prop_oneof![4 => Just(0u8), 1 => 1..4u8];
    (some(), some(), some(), some(), some(), some(), some(), source).prop_map(
        |(list, strict, under, logins, no_archive, no_agents, hide_parents, source)| Rules {
            // One of the four that check a conversation by what others say.
            list: list || !strict && !logins && !hide_parents,
            strict,
            under,
            logins,
            no_archive,
            no_agents,
            hide_parents,
            source,
        },
    )
}

fn name_of(talks: &[Talk], i: usize) -> String {
    if matches!(talks[i].origin, Origin::Agent(_)) { format!("agent-c{i}") } else { format!("c{i}") }
}

fn build(s: &Site, talks: &[Talk], is_there: impl Fn(usize) -> bool) {
    // The same list of logins for both, because only the store differs.
    let mut logins = String::new();
    for (i, t) in talks.iter().enumerate() {
        let name = name_of(talks, i);
        if t.login < 2 {
            let source = if t.form == Form::Codex { "codex:rollout-" } else { "claude:" };
            logins += &format!("{source}{name} {}\n", ["me", "other"][usize::from(t.login)]);
        }
        if !is_there(i) {
            continue;
        }
        let place = PROJECTS[t.place];
        let text =
            if t.name == Name::Said { format!("a lantern {i} for Juniper Bay") } else { format!("a lantern {i}") };
        if matches!(t.form, Form::Thread | Form::Driven) {
            // T3 Code names the account itself.
            let login = ["me", "other", ""][usize::from(t.login)];
            s.thread(&name, PROJECTS[t.thread], json!({"providerInstanceId": login}), &text);
            if t.form == Form::Thread {
                continue;
            }
            s.drives(&name, login);
        }
        if t.form == Form::Codex {
            let said = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]});
            let mut lines =
                format!("{}\n", json!({"type": "session_meta", "payload": {"id": name, "cwd": s.at(place)}}));
            lines += &format!("{}\n", json!({"type": "response_item", "payload": said}));
            lines += if t.is_damaged { "{\"type\n" } else { "" };
            s.write(&format!(".codex/sessions/rollout-{name}.jsonl"), &lines);
            continue;
        }
        let (mut more, mut path) = (json!({}), name.clone());
        match t.origin {
            Origin::None => {}
            Origin::Agent(of) => {
                more = json!({"sessionId": format!("c{of}")});
                path = format!("c{of}/subagents/{name}");
            }
            Origin::Fork(of) => more = json!({"forkedFrom": {"sessionId": format!("c{of}")}}),
            Origin::Lost => more = json!({"forkedFrom": {"sessionId": format!("lost{i}")}}),
        }
        let mut lines = s.lines(place, more.clone(), &text);
        if t.name == Name::Tool {
            let result = json!([{"type": "tool_result", "content": "to Juniper Bay"}]);
            lines += &format!("{}\n", json!({"type": "user", "cwd": s.at(place), "message": {"content": result}}));
        }
        if t.name == Name::Title {
            lines += &format!("{}\n", json!({"type": "custom-title", "customTitle": "Juniper Bay lantern"}));
        }
        if t.is_damaged {
            lines += "{\"type\n";
        }
        let beside = (t.name == Name::Beside).then_some("for Juniper Bay");
        if t.form == Form::Packed {
            let mut files = vec![(format!("{name}.jsonl"), lines, 20)];
            files.extend(beside.map(|text| (format!("{name}/tool-results/r.txt"), text.to_owned(), 20)));
            let files: Vec<(&str, &str, i64)> = files.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), *c)).collect();
            s.home.write(&format!("packs/{name}.2.tar.gz"), pack(&files));
        } else {
            s.write(&format!(".claude/projects/p/{path}.jsonl"), &lines);
            if let Some(text) = beside {
                s.write(&format!(".claude/projects/p/{path}/tool-results/r.txt"), text);
            }
        }
        let older = match t.older {
            0 => continue,
            2 => s.lines("open", more, "for Juniper Bay"),
            3 => s.lines("gone", more, "a lantern"),
            4 => s.lines("open", more, "a lantern") + "{\"type\n",
            _ => s.lines("open", more, "a lantern"),
        };
        s.home.write(&format!("packs/{name}.1.tar.gz"), pack(&[(&format!("{name}.jsonl"), &older, 10)]));
    }
    s.write("logins", &logins);
    s.list();
}

/// The rules by hand: the conversations that must not show.
fn hidden(talks: &[Talk], r: &Rules) -> Vec<bool> {
    let origin = |i: usize| match talks[i].origin {
        Origin::Agent(of) | Origin::Fork(of) => Some(of),
        _ => None,
    };
    let is_agent = |i: usize| matches!(talks[i].origin, Origin::Agent(_));
    // A rule about the conversation itself. What came out of it goes with it.
    let is_bad = |i: usize| {
        let t = &talks[i];
        let is_lost = r.strict && (t.origin == Origin::Lost || t.place == 2 || t.thread == 2);
        // A subagent has the login of its parent when nothing tells its own.
        is_lost
            || r.under && (t.place != 0 || t.thread != 0)
            || t.older == 3 && (r.strict || r.under)
            || r.logins && (t.login == 1 || t.login == 2 && !is_agent(i))
    };
    let is_archived = |i: usize| r.no_archive && talks[i].form == Form::Packed;
    let mut out: Vec<bool> = (0..talks.len()).map(|i| is_bad(i) || is_archived(i)).collect();
    // It goes up only for a reason that counts against the parent.
    let mut goes_up: Vec<bool> = (0..talks.len()).map(is_bad).collect();
    for _ in 0..2 * talks.len() {
        for i in 0..talks.len() {
            let Some(of) = origin(i) else { continue };
            if out[of] {
                (out[i], goes_up[i]) = (true, true);
            }
            if r.hide_parents && is_agent(i) && goes_up[i] {
                (out[of], goes_up[of]) = (true, true);
            }
        }
    }
    // What cannot be checked, and a name, hide all that belongs together.
    let root = |mut i: usize| {
        while let Some(of) = origin(i) {
            i = of;
        }
        i
    };
    let closes = |j: usize| {
        let t = &talks[j];
        t.is_damaged || r.list && (t.name != Name::None || t.older == 2) || t.older == 4
    };
    for (i, out) in out.iter_mut().enumerate() {
        *out |= (0..talks.len()).any(|j| root(j) == root(i) && closes(j));
        *out |= r.no_agents && is_agent(i);
    }
    out
}

fn arguments(s: &Site, r: &Rules) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |on: bool, words: &[&str]| out.extend(words.iter().filter(|_| on).map(|w| w.to_string()));
    add(r.list, &["--exclude-file", &s.home.path("list.toml").display().to_string()]);
    add(r.strict, &["--strict"]);
    add(r.under, &["--only-under", &s.at("open")]);
    add(r.logins, &["--only-login", "me", "--login-of", &s.home.path("logins").display().to_string()]);
    add(r.no_archive, &["--no-archive"]);
    add(r.no_agents, &["--no-subagents"]);
    add(r.hide_parents, &["--hide-parents"]);
    add(r.source > 0, &["--only-source", ["claude", "codex", "t3code"][usize::from(r.source.max(1)) - 1]]);
    out
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    /// The whole answer is the same: results, scores, totals, warnings, errors,
    /// the exit code and `incomplete`.
    #[test]
    fn a_store_with_hidden_conversations_answers_like_one_without(
        talks in prop::collection::vec(talk(), 1..6).prop_map(settle),
        r in rules(),
    ) {
        let hidden = hidden(&talks, &r);
        let (full, clean) = (site(), site());
        // Without T3 Code, a store with only hidden conversations is an empty one.
        if !r.strict && !talks.iter().any(|t| matches!(t.form, Form::Thread | Form::Driven)) {
            for s in [&full, &clean] {
                std::fs::remove_file(s.home.path(".t3/userdata/statev2.sqlite")).unwrap();
            }
        }
        build(&full, &talks, |_| true);
        build(&clean, &talks, |i| !hidden[i]);
        let (a, b) = (arguments(&full, &r), arguments(&clean, &r));
        let ask = |s: &Site, own: &[String], request: &[u8]| {
            s.ask(&own.iter().map(String::as_str).collect::<Vec<_>>(), request)
        };
        for more in [
            json!({}),
            json!({"queries": ["Juniper Bay"]}),
            json!({"queries": ["zeppelin"], "seconds": 1}),
            json!({"archived": "exclude"}),
            json!({"archived": "only", "subagents": false}),
            json!({"sources": ["codex"]}),
            json!({"sources": ["claude"], "limit": 1, "hidden": false}),
        ] {
            let request = search(more.clone());
            let (got, want) = (ask(&full, &a, &request), ask(&clean, &b, &request));
            prop_assert!(!r.list || !got.0.to_string().to_lowercase().contains("juniper"), "{more}: {:#}", got.0);
            prop_assert_eq!(got, want, "{} hidden: {:?}", more, hidden);
        }
        let nothing = ask(&full, &a, &show("claude:nothing"));
        for (i, talk) in talks.iter().enumerate() {
            let name = name_of(&talks, i);
            for id in [format!("claude:{name}"), format!("t3code:{name}"), format!("codex:rollout-{name}")] {
                let got = ask(&full, &a, &show(&id));
                if hidden[i] {
                    prop_assert_eq!(&got, &nothing, "{}", id);
                } else {
                    prop_assert_eq!(&got, &ask(&clean, &b, &show(&id)), "{} {:?}", id, talk);
                }
            }
        }
    }
}
