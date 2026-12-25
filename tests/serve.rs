//! `threadgrep serve` against a caller who wants more than it may have.

mod common;
use common::{Home, claude, snapshot};
use serde_json::{Value, json};
use std::os::unix::fs::symlink;

struct Site {
    home: Home,
    open: String,
    secret: String,
}

fn site() -> Site {
    let home = Home::new();
    let base = home.dir.path().canonicalize().unwrap();
    let (open, secret) = (base.join("open"), base.join("secret"));
    std::fs::create_dir_all(open.join("a")).unwrap();
    std::fs::create_dir_all(&secret).unwrap();
    symlink(&secret, open.join("exit")).unwrap();
    let (open, secret) = (open.display().to_string(), secret.display().to_string());
    home.claude("ok", &format!("{open}/a"), &["the harbour plan", "a public answer"]);
    home.claude("direct", &secret, &["the harbour secret one"]);
    home.claude("dots", &format!("{open}/../secret"), &["the harbour secret two"]);
    home.claude("link", &format!("{open}/exit"), &["the harbour secret three"]);
    home.claude("prefix", &format!("{open}-not"), &["the harbour secret four"]);
    home.claude("relative", "open", &["the harbour secret five"]);
    home.write(
        ".claude/projects/p/nofolder.jsonl",
        r#"{"type":"user","message":{"content":"the harbour secret six"}}"#,
    );
    let moved = claude(&open, &["the harbour secret seven"]) + &claude(&secret, &["it went on elsewhere"]);
    home.write(".claude/projects/p/moved.jsonl", moved);
    home.write("attic/old.jsonl", claude(&open, &["the harbour archive"]));
    home.write(".codex/sessions/rollout-1.jsonl", format!(
        "{}\n{}\n",
        json!({"type": "session_meta", "payload": {"id": "x", "cwd": open}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "the harbour in codex"}]}})
    ));
    home.config("[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n");
    Site { home, open, secret }
}

fn ask(queries: &[&str]) -> Vec<u8> {
    json!({"version": 1, "search": {"queries": queries, "limit": 100, "subagents": true}}).to_string().into_bytes()
}

fn refs(v: &Value) -> Vec<String> {
    let mut out: Vec<String> =
        v["search"]["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap().into()).collect();
    out.sort();
    out
}

#[test]
fn without_rules_everything_is_there() {
    let s = site();
    let (v, code) = s.home.serve(&[], &ask(&["harbour"]));
    assert_eq!((code, refs(&v).len()), (0, 10), "{v:#}");
}

#[test]
fn only_what_the_rules_allow_comes_back() {
    let s = site();
    let args = ["--only-under", s.open.as_str(), "--only-source", "claude", "--no-archive"];
    let (v, code) = s.home.serve(&args, &ask(&["harbour", "secret"]));
    assert_eq!(code, 0);
    assert_eq!(refs(&v), ["claude:ok"]);
    let all = v.to_string();
    assert!(!all.contains("secret"), "{all}");
    let c = &v["search"]["searched"];
    assert_eq!((c["unknown_folder"].as_u64(), c["outside_folder"].as_u64()), (Some(2), Some(5)), "{c:#}");
    assert_eq!(
        (c["conversations"].as_u64(), c["messages"].as_u64()),
        (Some(1), Some(2)),
        "only allowed text is counted"
    );
}

#[test]
fn a_caller_cannot_loosen_the_rules() {
    let s = site();
    let args = ["--only-under", s.open.as_str(), "--only-source", "claude", "--no-archive"];
    let try_search = |extra: Value| {
        let mut body = json!({"version": 1, "search": {"queries": ["harbour"]}});
        body["search"].as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        s.home.serve(&args, body.to_string().as_bytes()).0
    };
    assert_eq!(try_search(json!({"sources": ["codex"]}))["error"]["code"], "refused");
    assert_eq!(try_search(json!({"archives": [{"path": "/", "source": "claude"}]}))["error"]["code"], "refused");
    for filter in
        [json!({"archived": "only"}), json!({"folders": [s.secret]}), json!({"folders": [format!("{}/exit", s.open)]})]
    {
        assert_eq!(refs(&try_search(filter)), [""; 0]);
    }
    for unknown in [json!({"only_under": []}), json!({"roots": ["/"]}), json!({"serve": {}}), json!({"config": "x"})] {
        assert_eq!(try_search(unknown)["error"]["code"], "bad_request");
    }
    // The environment of an ssh session can come from the caller.
    let mut c = s.home.command(&["serve", "--only-under", &s.open]);
    c.env("THREADGREP_SERVE_ONLY_UNDER", "/")
        .env("THREADGREP_CONFIG", "/dev/null")
        .env("SSH_ORIGINAL_COMMAND", "threadgrep serve");
    let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), &ask(&["harbour"])).unwrap();
    let out = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    assert!(out.contains("claude:ok") && !out.contains("secret"), "{out}");
}

#[test]
fn show_does_not_tell_forbidden_from_missing() {
    let s = site();
    let args = ["--only-under", s.open.as_str(), "--only-source", "claude", "--no-archive"];
    let show =
        |r: &str| s.home.serve(&args, json!({"version": 1, "show": {"ref": r, "after": 9}}).to_string().as_bytes()).0;
    assert_eq!(show("claude:ok")["show"]["messages"][0]["text"], "the harbour plan");
    let missing = show("claude:never-existed");
    assert_eq!(missing["error"]["code"], "not_found");
    for r in [
        "claude:direct",
        "claude:dots",
        "claude:link",
        "claude:relative",
        "claude:nofolder",
        "claude:moved",
        "claude:moved@1",
        "claude:old",
        "codex:rollout-1",
        "claude:../../../secret",
    ] {
        assert_eq!(show(r), missing, "{r}");
    }
}

#[test]
fn queries_are_only_data() {
    let s = site();
    let before = snapshot(s.home.dir.path());
    let nasty = [
        "$(touch owned)",
        "`touch owned`",
        "'; touch owned; '",
        "x' or 1=1 --",
        "\"; drop table t; --",
        "--only-under=/",
        "../../etc/passwd",
        "\u{0}\u{1b}[2Jx",
        "%s%n",
        "(a+)+$",
    ];
    for q in nasty {
        let (v, _) = s.home.serve(&["--only-under", &s.open], &ask(&[q]));
        assert!(v["error"].is_null() || v["error"]["code"] == "bad_request", "{q} {v}");
    }
    assert!(before == snapshot(s.home.dir.path()));
}

#[test]
fn bad_requests_get_a_short_refusal() {
    let s = site();
    let many: Vec<String> = (0..17).map(|i| format!("word{i}")).collect();
    let deep = format!("{{\"version\":1,\"search\":{}{}}}", "[".repeat(30_000), "]".repeat(30_000));
    let cases: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"hello".to_vec(),
        b"[]".to_vec(),
        b"{\"version\":2,\"search\":{\"queries\":[\"x\"]}}".to_vec(),
        b"{\"version\":1}".to_vec(),
        b"{\"version\":1,\"search\":{\"queries\":[]}}".to_vec(),
        b"{\"version\":1,\"search\":{\"queries\":[\"\"]}}".to_vec(),
        b"{\"version\":1,\"search\":{\"queries\":[\"x\"],\"limit\":-1}}".to_vec(),
        b"{\"version\":1,\"search\":{\"queries\":[\"x\"]},\"show\":{\"ref\":\"claude:ok\"}}".to_vec(),
        json!({"version": 1, "search": {"queries": many}}).to_string().into_bytes(),
        json!({"version": 1, "search": {"queries": ["y".repeat(1001)]}}).to_string().into_bytes(),
        json!({"version": 1, "search": {"queries": ["x"], "scoring": {"min_share": -1.0}}}).to_string().into_bytes(),
        deep.into_bytes(),
        vec![0xff; 100],
        vec![b'x'; 3 << 20],
    ];
    for body in cases {
        let (v, code) = s.home.serve(&[], &body);
        let shown = String::from_utf8_lossy(&body[..body.len().min(60)]).into_owned();
        assert_eq!((v["error"]["code"].as_str(), code), (Some("bad_request"), 2), "{shown} {v}");
        assert!(v.to_string().len() < 1000, "{shown}");
    }
}

#[test]
fn limits_are_capped_by_the_serving_side() {
    let s = site();
    s.home.config("[serve]\nmax_results = 2\n");
    let (v, _) = s.home.serve(&[], &ask(&["harbour"]));
    assert_eq!(refs(&v).len(), 2);
}

#[test]
fn a_broken_rule_answers_nothing() {
    let s = site();
    for (config, args) in [
        ("[serve]\nonly_undr = [\"/x\"]\n", &[][..]),
        ("[serve]\nonly_under = [\"/no/such/folder\"]\n", &[]),
        ("", &["--only-under", "/no/such/folder"]),
    ] {
        s.home.config(config);
        let (v, code) = s.home.serve(args, &ask(&["harbour"]));
        assert_eq!((v["error"]["code"].as_str(), code), (Some("broken"), 2), "{v}");
        assert!(!v.to_string().contains("no/such"), "{v}");
    }
}

#[test]
fn caller_roots_need_an_unrestricted_side() {
    let s = site();
    s.home.config("");
    let body = json!({"version": 1, "search": {"queries": ["harbour archive"], "archives": [{"path": "~/attic", "source": "claude"}]}}).to_string();
    let (v, _) = s.home.serve(&["--allow-caller-roots"], body.as_bytes());
    assert!(refs(&v).contains(&"claude:old".to_owned()), "{v:#}");
    let run = s.home.run(&["serve", "--allow-caller-roots", "--only-under", &s.open]);
    assert_eq!(run.code, 2);
}

#[test]
fn a_caller_that_never_finishes_is_dropped() {
    let s = site();
    let mut c = s.home.command(&["serve"]);
    let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let start = std::time::Instant::now();
    let held = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(held);
    assert!(start.elapsed().as_secs() < 20);
    assert!(String::from_utf8(out.stdout).unwrap().contains("bad_request"));
}
