//! `threadgrep serve` with strict mode, logins, no subagents, and the parts of the
//! exclusion list that look beside a transcript. Each rule is tried without it
//! first, so that a case that never leaked is noticed. All names are invented.

mod common;
use common::{Home, claude, whole_t3};
use proptest::prelude::*;
use serde_json::{Value, json};

const LIST: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";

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

fn found(home: &Home, args: &[&str]) -> Vec<String> {
    let got = refs(&home.serve(args, &search(json!({}))).0);
    // `show` must agree about each of them.
    for id in &got {
        assert_eq!(home.serve(args, &show(id)).1, 0, "{id} {args:?}");
    }
    got
}

/// A home folder with a folder to work in, a T3 Code store and one session that no
/// rule here hides.
struct Site {
    home: Home,
    shop: String,
    db: rusqlite::Connection,
}

fn site() -> Site {
    let home = Home::new();
    std::fs::create_dir_all(home.path("shop")).unwrap();
    let shop = home.path("shop").canonicalize().unwrap().display().to_string();
    let db = whole_t3(&home, "human");
    db.execute_batch(
        "delete from orchestration_v2_projection_threads; delete from orchestration_v2_projection_messages;
         delete from orchestration_v2_projection_provider_threads; alter table projection_projects add column title text;",
    )
    .unwrap();
    db.execute("update projection_projects set workspace_root = ?1, title = 'The shop'", [&shop]).unwrap();
    home.claude("ok", &shop, &["a lantern for all"]);
    Site { home, shop, db }
}

impl Site {
    fn thread(&self, id: &str, payload: Value, text: &str) {
        let add = "insert into orchestration_v2_projection_threads values(?1, 'p1', 'Thread', null, null, ?2)";
        self.db.execute(add, [id, &payload.to_string()]).unwrap();
        if !text.is_empty() {
            self.message(id, text);
        }
    }

    fn message(&self, id: &str, text: &str) {
        let add = "insert into orchestration_v2_projection_messages values('m-' || ?1, ?1, 'user', '2030-01-02T10:00:00.000Z', ?2)";
        self.db.execute(add, [id, &json!({"text": text}).to_string()]).unwrap();
    }

    fn drives(&self, thread: &str, session: &str, login: Option<&str>) {
        let payload = json!({"nativeThreadRef": {"nativeId": session}, "providerInstanceId": login});
        let add = "insert into orchestration_v2_projection_provider_threads values(?1 || ?2, ?1, 'claudeAgent', ?3)";
        self.db.execute(add, [thread, session, &payload.to_string()]).unwrap();
    }

    /// Claude Code records with more fields in each of them.
    fn session(&self, path: &str, more: Value, text: &str) {
        let line = json!({"type": "user", "cwd": self.shop, "timestamp": "2030-01-02T11:00:00.000Z",
            "message": {"role": "user", "content": [{"type": "text", "text": text}]}});
        let mut line = line.as_object().unwrap().clone();
        line.extend(more.as_object().unwrap().clone());
        self.home.write(&format!(".claude/projects/p/{path}.jsonl"), format!("{}\n", json!(line)));
    }

    fn codex(&self, id: &str, more: Value) {
        let mut meta = json!({"id": id, "cwd": self.shop});
        meta.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let said = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "a lantern"}]});
        let lines =
            [json!({"type": "session_meta", "payload": meta}), json!({"type": "response_item", "payload": said})];
        self.home.write(&format!(".codex/sessions/rollout-{id}.jsonl"), format!("{}\n{}\n", lines[0], lines[1]));
    }

    fn write(&self, rel: &str, text: &str) -> String {
        self.home.write(rel, text).display().to_string()
    }
}

/// Writes something that must be hidden.
type Put<'a> = &'a dyn Fn(&Site);

/// Each case is found without the rule and not with it. The other session stays.
fn hides(cases: &[(&str, Put)], without: &[&str], with: &[&str]) {
    let mut wrong = Vec::new();
    for (what, put) in cases {
        let site = site();
        put(&site);
        let before = found(&site.home, without);
        assert!(before.len() > 1 && before.contains(&"claude:ok".into()), "the control: {what}: {before:?}");
        let after = found(&site.home, with);
        if after != ["claude:ok"] {
            wrong.push((*what, after));
        }
        for id in before.iter().filter(|id| *id != "claude:ok") {
            let hidden = site.home.serve(with, &show(id)).0;
            assert_eq!(hidden, site.home.serve(with, &show("claude:nothing")).0, "{what}");
        }
    }
    assert_eq!(wrong, []);
}

const A: &str = "0199aaaa-0000-4000-8000-000000000001";

#[test]
fn strict_hides_what_is_not_fully_known() {
    let damaged = |site: &Site, table: &str| {
        site.thread("t1", json!({}), "a lantern");
        let sql = format!(
            "create table {table}(thread_id text, payload_json text); insert into {table} values('t1', '{{\"a\":')"
        );
        site.db.execute_batch(&sql).unwrap();
    };
    hides(
        &[
            ("no folder", &|s| s.session("a", json!({"cwd": null}), "a lantern")),
            ("a folder that is gone", &|s| s.session("a", json!({"cwd": "/no/such/folder"}), "a lantern")),
            ("one folder of two is gone", &|s| {
                let text = claude(&s.shop, &["a lantern"]) + &claude("/no/such/folder", &["a lantern"]);
                s.write(".claude/projects/p/a.jsonl", &text);
            }),
            ("a resumed session without its origin", &|s| s.session("a", json!({"sessionId": "gone"}), "a lantern")),
            ("a fork without its origin", &|s| {
                s.session("a", json!({"forkedFrom": {"sessionId": "gone"}}), "a lantern")
            }),
            ("a fork of a fork whose origin is gone", &|s| {
                s.session("a", json!({"forkedFrom": {"sessionId": "gone"}}), "a lantern");
                s.session("b", json!({"forkedFrom": {"sessionId": "a"}}), "a lantern");
            }),
            ("a subagent without its session", &|s| {
                s.session("gone/subagents/agent-a", json!({"sessionId": "gone"}), "a lantern")
            }),
            ("a subagent of a session whose folder is gone", &|s| {
                s.session("a", json!({"cwd": "/no/such/folder"}), "a lantern");
                s.session("a/subagents/agent-b", json!({"sessionId": "a"}), "a lantern");
            }),
            ("a script", &|s| s.session("a", json!({"entrypoint": "sdk-cli"}), "a lantern")),
            ("another program", &|s| s.session("a", json!({"entrypoint": "sdk-ts"}), "a lantern")),
            ("Codex, another program", &|s| s.codex(A, json!({"originator": "Some App"}))),
            ("Codex, a run without a person", &|s| s.codex(A, json!({"source": "exec"}))),
            ("Codex, a fork without its origin", &|s| s.codex(A, json!({"forked_from_id": "gone"}))),
            ("a thread that was deleted", &|s| {
                s.thread("t1", json!({}), "a lantern");
                s.db.execute("update orchestration_v2_projection_threads set deleted_at = '2030-01-03'", []).unwrap();
                s.drives("t1", "a", None);
                s.session("a", json!({"entrypoint": "sdk-ts"}), "a lantern");
            }),
            ("a thread that was emptied", &|s| {
                s.thread("t1", json!({}), "");
                s.drives("t1", "a", None);
                s.session("a", json!({"entrypoint": "sdk-ts"}), "a lantern");
            }),
            ("a thread without a record", &|s| {
                s.drives("t1", "a", None);
                s.session("a", json!({"entrypoint": "sdk-ts"}), "a lantern");
            }),
            ("a subagent of a deleted thread", &|s| {
                s.thread("t1", json!({}), "a lantern");
                s.db.execute("update orchestration_v2_projection_threads set deleted_at = '2030-01-03'", []).unwrap();
                s.thread(
                    "t2",
                    json!({"lineage": {"parentThreadId": "t1", "relationshipToParent": "subagent"}}),
                    "a lantern",
                );
            }),
            ("a thread of a parent on another computer", &|s| {
                s.thread("t1", json!({"delegatedFrom": {"threadId": "elsewhere"}}), "a lantern")
            }),
            ("a session that a deleted project ran in", &|s| {
                s.thread("t1", json!({}), "a lantern");
                s.db.execute("delete from projection_projects", []).unwrap();
            }),
            ("a damaged tool record", &|s| damaged(s, "orchestration_v2_projection_tool_calls")),
            ("a damaged thread", &|s| {
                s.session("a", json!({}), "a lantern");
                s.drives("t1", "a", None);
                let add = "insert into orchestration_v2_projection_threads values('t1', 'p1', 'x', null, null, '{')";
                s.db.execute(add, []).unwrap();
            }),
            ("a damaged line", &|s| {
                s.write(".claude/projects/p/a.jsonl", &(claude(&s.shop, &["a lantern"]) + "{\"type\":\n"));
            }),
        ],
        &[],
        &["--strict"],
    );
}

/// Strict mode is of no use if it hides what is in order.
#[test]
fn strict_keeps_what_is_known() {
    let s = site();
    s.thread("t1", json!({}), "a lantern");
    s.drives("t1", "a", None);
    s.session("a", json!({"entrypoint": "sdk-ts"}), "a lantern");
    s.session("a/subagents/agent-b", json!({"sessionId": "a"}), "a lantern");
    s.session("fork", json!({"forkedFrom": {"sessionId": "ok"}}), "a lantern");
    s.thread("t2", json!({"lineage": {"parentThreadId": "t1", "relationshipToParent": "subagent"}}), "a lantern");
    s.codex(A, json!({"originator": "codex-tui"}));
    let codex = format!("codex:{A}");
    // The session of the thread is the same conversation, so it shows once.
    let all = ["claude:agent-b", "claude:fork", "claude:ok", &codex, "t3code:t2"];
    let is_all = |got: Vec<String>| {
        assert!(all.iter().all(|id| got.iter().any(|g| g == id)) && got.len() == all.len() + 1, "{got:?}");
    };
    is_all(found(&s.home, &["--strict"]));
    is_all(found(&s.home, &["--strict", "--exclude-file", &s.write("list.toml", LIST)]));
}

#[test]
fn strict_refuses_without_a_store() {
    let ask = |home: &Home, args: &[&str]| home.serve(args, &search(json!({}))).0["error"]["code"].clone();
    let s = site();
    assert!(ask(&s.home, &["--strict"]).is_null(), "the control");
    assert_eq!(
        ask(&s.home, &["--strict", "--only-source", "claude", "--only-source", "codex"]),
        "broken",
        "an allowed source without data"
    );
    assert!(ask(&s.home, &["--strict", "--only-source", "claude"]).is_null());
    s.home.config("[sources.claude]\nroots = [\"~/.claude-work\"]\n");
    assert_eq!(ask(&s.home, &["--strict"]), "broken", "a root");
    s.home.config("[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n");
    assert_eq!(ask(&s.home, &["--strict"]), "broken", "an archive");
    let home = Home::new();
    home.claude("ok", &s.shop, &["a lantern"]);
    assert!(ask(&home, &[]).is_null(), "the control");
    assert_eq!(ask(&home, &["--strict"]), "broken", "T3 Code");
    let check = home.run(&["config", "check", "--set", "serve.strict=true"]);
    assert!(check.code != 0 && check.err.contains("sources.t3code"), "{check:?}");
    home.config("[sources.t3code]\nenabled = false\n");
    assert!(ask(&home, &["--strict"]).is_null(), "the owner says that there is none");
}

#[test]
fn only_known_and_allowed_logins_pass() {
    let args = |site: &Site| {
        let file = site.write("logins", "claude:ok me\nbad other\norigin other\n~/.claude-work work\n");
        ["--only-login".into(), "me".into(), "--login-of".into(), file]
    };
    let cases: [(&str, Put); 9] = [
        ("a login that nobody knows", &|s| s.session("a", json!({}), "a lantern")),
        ("another login", &|s| s.session("bad", json!({}), "a lantern")),
        ("a fork of another login", &|s| {
            s.session("bad", json!({}), "a lantern");
            s.session("a", json!({"forkedFrom": {"sessionId": "bad"}}), "a lantern");
        }),
        ("a subagent of another login", &|s| {
            s.session("bad", json!({}), "a lantern");
            s.session("bad/subagents/agent-b", json!({"sessionId": "bad"}), "a lantern");
        }),
        ("a subagent whose session is gone", &|s| {
            s.session("x/subagents/agent-b", json!({"sessionId": "x"}), "a lantern")
        }),
        ("a thread of another login", &|s| s.thread("t1", json!({"providerInstanceId": "other"}), "a lantern")),
        ("a thread that had another login", &|s| {
            s.thread("t1", json!({"providerInstanceId": "me"}), "a lantern");
            s.drives("t1", "x", Some("other"));
        }),
        ("a session that a thread ran with another login", &|s| {
            s.thread("t1", json!({"providerInstanceId": "other"}), "a lantern");
            s.drives("t1", "a", Some("other"));
            s.session("a", json!({}), "a lantern");
        }),
        ("a store of another login", &|s| {
            s.home.config("[sources.claude]\nroots = [\"~/.claude-work\"]\n");
            s.write(".claude-work/projects/p/w.jsonl", &claude(&s.shop, &["a lantern"]));
        }),
    ];
    for (what, put) in cases {
        let site = site();
        put(&site);
        assert!(found(&site.home, &["--no-archive"]).len() > 1, "the control: {what}");
        let args = args(&site);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        assert_eq!(found(&site.home, &args), ["claude:ok"], "{what}");
    }
    // What is allowed comes with its subagents.
    let s = site();
    s.session("ok/subagents/agent-b", json!({"sessionId": "ok"}), "a lantern");
    s.thread("t1", json!({"providerInstanceId": "me-2"}), "a lantern");
    let args = args(&s);
    let args: Vec<&str> = args.iter().map(String::as_str).chain(["--only-login", "me-*"]).collect();
    assert_eq!(found(&s.home, &args), ["claude:agent-b", "claude:ok", "t3code:t1"]);
    // A command instead of the file. A failure refuses.
    s.home.config("[serve]\nlogins = [\"me\"]\nlogin_of = [\"/bin/echo\", \"claude:ok me\"]\n");
    assert_eq!(found(&s.home, &[]), ["claude:agent-b", "claude:ok"]);
    s.home.config("[serve]\nlogins = [\"me\"]\nlogin_of = [\"/no/such/command\"]\n");
    assert_eq!(s.home.serve(&[], &search(json!({}))).0["error"]["code"], "broken");
}

#[test]
fn a_caller_cannot_ask_for_subagents_that_are_forbidden() {
    hides(
        &[
            ("a subagent", &|s| s.session("ok/subagents/agent-b", json!({"sessionId": "ok"}), "a lantern")),
            ("a script", &|s| s.session("a", json!({"entrypoint": "sdk-cli"}), "a lantern")),
            ("another program without a thread", &|s| s.session("a", json!({"entrypoint": "sdk-ts"}), "a lantern")),
            ("Codex, a run without a person", &|s| s.codex(A, json!({"source": "exec"}))),
            ("a thread that an agent started", &|s| {
                s.thread("t1", json!({"lineage": {"relationshipToParent": "subagent"}}), "a lantern")
            }),
            ("the session of such a thread", &|s| {
                s.thread("t1", json!({"delegatedFrom": {"threadId": "x"}}), "");
                s.drives("t1", "a", None);
                s.session("a", json!({"entrypoint": "sdk-ts"}), "a lantern");
            }),
        ],
        &["--no-archive"],
        &["--no-subagents"],
    );
    // A subagent can also be a part of the file of its session.
    let s = site();
    let side = json!({"type": "assistant", "isSidechain": true, "cwd": s.shop,
        "message": {"role": "assistant", "content": [{"type": "text", "text": "a zeppelin"}]}});
    s.write(".claude/projects/p/ok.jsonl", &(claude(&s.shop, &["a lantern"]) + &format!("{side}\n")));
    let text = |args: &[&str]| {
        let found = s.home.serve(args, &search(json!({"queries": ["zeppelin"]}))).0;
        (refs(&found).len(), s.home.serve(args, &show("claude:ok")).0.to_string().contains("zeppelin"))
    };
    assert_eq!(text(&[]), (1, true), "the control");
    assert_eq!(text(&["--no-subagents"]), (0, false));
    // A person can have used the other program, and its thread says so.
    s.thread("t1", json!({}), "a lantern");
    s.drives("t1", "a", None);
    s.session("a", json!({"entrypoint": "sdk-ts"}), "a lantern");
    assert_eq!(found(&s.home, &["--no-subagents"]).len(), 2);
}

/// A repository with this configuration.
fn repository(s: &Site, folder: &str, config: &str) -> String {
    s.write(&format!("{folder}/.git/config"), config);
    s.home.path(folder).canonicalize().unwrap().display().to_string()
}

#[test]
fn a_name_counts_beside_the_conversation() {
    let remote = "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@example.com:juniper-bay/api.git\n";
    let at = |s: &Site, folder: &str| s.session("a", json!({"cwd": folder}), "a lantern");
    let cases: [(&str, Put); 9] = [
        ("a remote", &|s| at(s, &repository(s, "one", remote))),
        ("a remote of the repository around the folder", &|s| {
            let folder = repository(s, "one", remote);
            std::fs::create_dir_all(s.home.path("one/src/deep")).unwrap();
            at(s, &format!("{folder}/src/deep"));
        }),
        ("the name of a remote", &|s| at(s, &repository(s, "one", "[remote \"juniper-bay\"]\n\turl = x\n"))),
        ("an address that replaces another", &|s| {
            at(s, &repository(s, "one", "[url \"https://example.com/juniper-bay/\"]\n\tinsteadOf = jb:\n"))
        }),
        ("a worktree", &|s| {
            let main = repository(s, "one", remote);
            s.write("one/.git/worktrees/w/commondir", "../..\n");
            s.write("tree/.git", &format!("gitdir: {main}/.git/worktrees/w\n"));
            at(s, &s.home.path("tree").canonicalize().unwrap().display().to_string());
        }),
        ("a submodule", &|s| {
            s.write("one/.git/modules/m/config", remote);
            s.write("one/m/.git", "gitdir: ../.git/modules/m\n");
            at(s, &s.home.path("one/m").canonicalize().unwrap().display().to_string());
        }),
        ("the title of the project in T3 Code", &|s| {
            s.db.execute("update projection_projects set title = 'Juniper Bay'", []).unwrap();
            s.thread("t1", json!({}), "a lantern");
        }),
        ("a long tool result", &|s| {
            at(s, &s.shop);
            s.write(".claude/projects/p/a/tool-results/x1.txt", "a line\nfor Juniper Bay\n");
        }),
        ("the description of a subagent", &|s| {
            at(s, &s.shop);
            s.write(".claude/projects/p/a/subagents/agent-b.meta.json", r#"{"description":"to Juniper Bay"}"#);
        }),
    ];
    for (what, put) in cases {
        let site = site();
        put(&site);
        let list = |text: &str| site.write("list.toml", text);
        let other = LIST.replace("Juniper", "Maple");
        assert_eq!(found(&site.home, &["--exclude-file", &list(&other)]).len(), 2, "the control: {what}");
        assert_eq!(found(&site.home, &["--exclude-file", &list(LIST)]), ["claude:ok"], "{what}");
    }
    // A folder rule with a bare name looks there too.
    let s = site();
    at(&s, &repository(&s, "one", remote));
    let rule = s.write("list.toml", "folders = [\"juniper-*\"]\n");
    assert_eq!(found(&s.home, &["--exclude-file", &rule]), ["claude:ok"]);
    // A configuration that is there and cannot be read hides.
    let s = site();
    std::fs::create_dir_all(s.home.path("one/.git/config")).unwrap();
    at(&s, &s.home.path("one").canonicalize().unwrap().display().to_string());
    assert_eq!(found(&s.home, &["--exclude-file", &s.write("list.toml", LIST)]), ["claude:ok"]);
}

/// With `hide = "messages"`, a long tool result takes away the message that names
/// its file, and nothing else.
#[test]
fn a_long_tool_result_hides_its_message() {
    let s = site();
    let line = |v: Value| format!("{v}\n");
    let result = json!({"type": "user", "cwd": s.shop, "message": {"role": "user", "content":
        [{"type": "text", "text": "a second lantern"}, {"type": "tool_result", "content": "saved to /x/ok/tool-results/x1.txt"}]}});
    s.write(
        ".claude/projects/p/ok.jsonl",
        &(claude(&s.shop, &["a first lantern"]) + &line(result) + &claude(&s.shop, &["a third lantern"])),
    );
    s.write(".claude/projects/p/ok/tool-results/x1.txt", "for Juniper Bay");
    let list = s.write("list.toml", &format!("{LIST}hide = \"messages\"\n"));
    let v = s.home.serve(&["--exclude-file", &list], &show("claude:ok")).0;
    let texts: Vec<&str> =
        v["show"]["messages"].as_array().unwrap().iter().filter_map(|m| m["text"].as_str()).collect();
    assert_eq!(texts, ["a first lantern", "a third lantern"], "{v:#}");
}

#[test]
fn a_pattern_hides_and_a_bad_one_refuses() {
    let list = |s: &Site, pattern: &str| s.write("list.toml", &format!("[[terms]]\npatterns = ['{pattern}']\n"));
    for (what, text) in [
        ("plain", "a lantern for JB-2041"),
        ("capitals", "a lantern for jb-2041"),
        ("escaped", "a lantern for JB&#45;2041"),
        ("wide letters", "a lantern for ＪＢ-２０４１"),
    ] {
        let s = site();
        s.session("a", json!({}), text);
        assert_eq!(found(&s.home, &["--exclude-file", &list(&s, r"\bKB-\d{4}\b")]).len(), 2, "the control: {what}");
        assert_eq!(found(&s.home, &["--exclude-file", &list(&s, r"\bJB-\d{4}\b")]), ["claude:ok"], "{what}");
    }
    // Where only the tool wrote it.
    let s = site();
    s.session("a", json!({"attachment": {"content": "JB-2041"}}), "a lantern");
    assert_eq!(found(&s.home, &["--exclude-file", &list(&s, r"\bJB-\d{4}\b")]), ["claude:ok"]);
    for bad in ["(", "a**{", "x*", "", r"(\w{200}){200}", r"(a)\1", "(?=a)"] {
        let file = list(&s, bad);
        let v = s.home.serve(&["--exclude-file", &file], &search(json!({}))).0;
        assert_eq!(v["error"]["code"], "broken", "{bad}");
        assert!(!v.to_string().contains("pattern"), "the caller learns nothing about it: {v}");
        let check = s.home.run(&["config", "check", "--set", &format!("serve.exclude_file={file}")]);
        assert!(check.code != 0 && check.err.contains("terms section 1, patterns"), "{bad}: {check:?}");
    }
}

/// How the name of the hidden project got into a conversation.
#[derive(Clone, Debug)]
struct Talk {
    /// 0 a session, 1 a subagent, 2 a fork, 3 a thread, 4 the session of a thread
    kind: u8,
    /// The conversation that a subagent or a fork came from.
    of: usize,
    /// 0 nowhere, 1 a message, 2 a tool result, 3 a side file, 4 the title, 5 the remote
    name: u8,
    /// 0 fine, 1 the folder is gone, 2 a damaged line
    flaw: u8,
}

fn talks() -> impl Strategy<Value = Vec<Talk>> {
    let talk = (0..5u8, 0..6usize, 0..6u8, prop_oneof![4 => Just(0u8), 1 => 1..3u8]);
    prop::collection::vec(talk.prop_map(|(kind, of, name, flaw)| Talk { kind, of, name, flaw }), 1..6)
}

fn build(s: &Site, talks: &[Talk], with_name: bool) {
    let remote = |name: &str| format!("[remote \"origin\"]\n\turl = https://example.com/{name}/api\n");
    let named = repository(s, "named", &remote("juniper-bay"));
    for (i, t) in talks.iter().enumerate() {
        if !with_name && is_hidden(talks, i) {
            continue;
        }
        let of = format!("c{}", t.of % (i + 1));
        let id = format!("c{i}");
        let mut more = json!({"cwd": s.shop});
        let mut set = |key: &str, value: Value| {
            more[key] = value;
        };
        if t.name == 5 {
            set("cwd", json!(named));
        }
        if t.flaw == 1 {
            set("cwd", json!("/no/such/folder"));
        }
        let text = if t.name == 1 || t.name != 0 && t.kind == 3 { "a lantern for Juniper Bay" } else { "a lantern" };
        let mut path = id.clone();
        match t.kind {
            1 => {
                path = format!("{of}/subagents/agent-{id}");
                set("sessionId", json!(of));
            }
            2 => set("forkedFrom", json!({"sessionId": of})),
            3 | 4 => {
                s.thread(&id, json!({}), text);
                if t.kind == 3 {
                    continue;
                }
                s.drives(&id, &id, None);
            }
            _ => {}
        }
        s.session(&path, more, text);
        let file = format!(".claude/projects/p/{path}.jsonl");
        let mut lines = std::fs::read_to_string(s.home.path(&file)).unwrap();
        if t.name == 2 {
            let result = json!([{"type": "tool_result", "content": "to Juniper Bay"}]);
            lines += &format!("{}\n", json!({"type": "user", "cwd": s.shop, "message": {"content": result}}));
        }
        if t.name == 4 {
            lines += &format!("{}\n", json!({"type": "custom-title", "customTitle": "Juniper Bay lantern"}));
        }
        if t.flaw == 2 {
            lines += "{\"type\n";
        }
        s.write(&file, &lines);
        if t.name == 3 {
            s.write(&format!(".claude/projects/p/{path}/tool-results/r.txt"), "Juniper Bay");
        }
    }
}

/// The same by hand. A name or a damaged line hides all that belongs together, and
/// what is not known hides what came out of it.
fn is_hidden(talks: &[Talk], i: usize) -> bool {
    // A fork that names itself is no fork.
    let origin = |i: usize| {
        let of = talks[i].of % (i + 1);
        (matches!(talks[i].kind, 1 | 2) && (of != i || talks[i].kind == 1)).then_some(of)
    };
    // The session with this name can be a subagent or a thread, or missing.
    let is_there = |i: usize, of: usize| of != i && !matches!(talks[of].kind, 1 | 3);
    let is_lost = |i: usize| talks[i].flaw == 1 && talks[i].kind != 3;
    let mut at = i;
    loop {
        if is_lost(at) {
            return true;
        }
        match origin(at) {
            Some(of) if is_there(at, of) => at = of,
            Some(_) => return true,
            None => break,
        }
    }
    let root = |mut i: usize| {
        while let Some(of) = origin(i).filter(|of| is_there(i, *of)) {
            i = of;
        }
        i
    };
    // A folder that is gone has no remote any more.
    let is_named = |t: &Talk| t.name != 0 && !(t.name == 5 && t.flaw == 1 && t.kind != 3) || t.flaw == 2 && t.kind != 3;
    (0..talks.len()).any(|j| root(j) == root(i) && is_named(&talks[j]))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    /// With strict mode and a list of names, a caller cannot tell a store with
    /// hidden conversations from one without them, except by the one number that is
    /// the same for every request.
    #[test]
    fn nothing_tells_that_a_hidden_conversation_exists(talks in talks()) {
        let (full, clean) = (site(), site());
        build(&full, &talks, true);
        build(&clean, &talks, false);
        let (a, b) = (full.write("list.toml", LIST), clean.write("list.toml", LIST));
        let mut left_out = std::collections::BTreeSet::new();
        for more in [json!({}), json!({"queries": ["Juniper Bay"]}), json!({"queries": ["zeppelin"]})] {
            let mut answers = [(&full, &a), (&clean, &b)].map(|(s, list)| {
                let v = s.home.serve(&["--strict", "--exclude-file", list], &search(more.clone())).0;
                // Each home folder has a path and a time of its own.
                let text = v.to_string().replace(&s.shop, "SHOP");
                serde_json::from_str::<Value>(&text).unwrap()
            });
            left_out.insert(answers[0]["search"]["searched"]["excluded"].as_u64());
            for v in &mut answers {
                let searched = v["search"]["searched"].as_object_mut().unwrap();
                // Of what only the tool text hides, the totals still hold the number.
                for key in ["excluded", "conversations", "messages", "sources", "warnings"] {
                    searched.remove(key);
                }
            }
            prop_assert!(!answers[0].to_string().to_lowercase().contains("juniper"), "{:#}", answers[0]);
            prop_assert_eq!(&answers[0], &answers[1], "{}", more);
        }
        prop_assert_eq!(left_out.len(), 1);
        for i in (0..talks.len()).filter(|i| is_hidden(&talks, *i)) {
            for id in [format!("claude:c{i}"), format!("claude:agent-c{i}"), format!("t3code:c{i}")] {
                let args = ["--strict", "--exclude-file", &a];
                let ask = |id: &str| full.home.serve(&args, &show(id)).0;
                prop_assert_eq!(ask(&id), ask("claude:nothing"));
            }
        }
    }
}
