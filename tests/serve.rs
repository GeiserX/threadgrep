//! `threadgrep serve` against a caller who wants more than it may have.

mod common;
use common::{Home, claude, snapshot, t3};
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

/// A thread of T3 Code can drive a session that the caller may see.
#[test]
fn a_link_does_not_name_a_thread_that_is_not_allowed() {
    for archived in [false, true] {
        let home = Home::new();
        let open = home.dir.path().canonicalize().unwrap().display().to_string();
        home.claude("s1", &open, &["the harbour plan"]);
        t3(&home, "human");
        if archived {
            let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
            db.execute_batch("update orchestration_v2_projection_threads set archived_at = '2030-01-03'").unwrap();
        }
        let control = home.serve(&[], &ask(&["harbour"])).0;
        assert!(control.to_string().contains("t3code:t1"), "{control:#}");
        let args = ["--only-under", open.as_str()];
        let (v, _) = home.serve(if archived { &["--no-archive"] } else { &args }, &ask(&["harbour"]));
        assert!(!v.to_string().contains("t1") && !v.to_string().contains("Cart bug"), "{v:#}");
        assert_eq!(refs(&v).len(), usize::from(!archived), "an archived thread archives its session");
    }
}

#[test]
fn a_restricted_caller_learns_nothing_from_dates_warnings_or_queries() {
    let s = site();
    let bad = claude(&s.secret, &["the harbour"]) + "damaged\ndamaged\n";
    s.home.write(".claude/projects/p/bad.jsonl", bad);
    s.home.write("x.db", "");
    let db = rusqlite::Connection::open(s.home.path("x.db")).unwrap();
    db.execute_batch("create table t(a)").unwrap();
    s.home.config(
        "[custom.x]\nkind = \"sqlite\"\nroots = [\"~/x.db\"]\n\
         query = \"select id, role, text from t where a <> 'PRIVATE'\"\n",
    );
    let args = ["--only-under", s.open.as_str()];
    let of = |since: i64| {
        let r = json!({"version": 1, "search": {"queries": ["harbour"], "subagents": true, "since": since}});
        s.home.serve(&args, r.to_string().as_bytes()).0["search"]["searched"].clone()
    };
    let (old, new) = (of(0), of(threadgrep::time::now() - 1000));
    assert_eq!(old["outside_folder"], new["outside_folder"]);
    let warnings = old["warnings"].to_string();
    assert!(!warnings.contains("PRIVATE") && !warnings.contains("valid records"), "{warnings}");
    assert!(old["warnings"].as_array().unwrap().iter().all(|w| w["count"] == 1), "{warnings}");
}

/// The time limit must not cut a conversation before the folder that forbids it.
#[test]
fn half_a_conversation_is_not_judged() {
    use threadgrep::context::{Ctx, Env};
    use threadgrep::protocol::SearchRequest;
    use threadgrep::{config::Settings, engine::Engine, policy::Policy};
    let s = site();
    // Long enough to pass the limit in the middle.
    let mut text = claude(&s.open, &["the harbour CONFIDENTIAL"]);
    text.push_str(&"{\"type\":\"assistant\",\"message\":{\"content\":\"x\"}}\n".repeat(200_000));
    text.push_str(&claude(&s.secret, &["the end"]));
    s.home.write(".claude/projects/p/long.jsonl", text);
    let env = Env { home: s.home.dir.path().into(), ..Env::default() };
    let mut settings = Settings::default();
    settings.serve.only_under = vec![s.open.clone()];
    let policy = Policy::new(&settings.serve, &env).unwrap();
    let mut early = 0;
    for ms in [2, 5, 10, 20, 40, 80, 10_000] {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let ctx = Ctx::new(env.clone(), Some(end));
        let request = SearchRequest { queries: vec!["confidential".into()], ..SearchRequest::default() };
        if let Ok(v) = (Engine { settings: &settings, policy: &policy, ctx: &ctx }).search(&request) {
            assert!(v.conversations.is_empty(), "{ms} ms: {v:?}");
            early += u32::from(v.searched.incomplete);
        }
    }
    assert!(early > 0, "no limit passed in the middle, so this showed nothing");
}

#[test]
fn a_home_config_wins_over_one_that_the_session_names() {
    let s = site();
    s.home.config(&format!("[serve]\nonly_under = [\"{}\"]\n", s.open));
    s.home.write("loose/threadgrep/config.toml", "");
    use std::io::Write;
    use std::process::Stdio;
    let mut c = s.home.serve_command(&[]);
    c.env("XDG_CONFIG_HOME", s.home.path("loose")).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = c.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&ask(&["harbour"])).unwrap();
    let out = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    assert!(out.contains("claude:ok") && !out.contains("secret"), "{out}");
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
    let mut c = s.home.serve_command(&["--only-under", &s.open]);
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
    let run = s.home.run(&[
        "serve",
        "--home",
        s.home.dir.path().to_str().unwrap(),
        "--allow-caller-roots",
        "--only-under",
        &s.open,
    ]);
    assert_eq!(run.code, 2);
}

#[test]
fn a_caller_that_never_finishes_is_dropped() {
    let s = site();
    let mut c = s.home.serve_command(&[]);
    let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let start = std::time::Instant::now();
    let held = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(held);
    assert!(start.elapsed().as_secs() < 20);
    assert!(String::from_utf8(out.stdout).unwrap().contains("bad_request"));
}

#[test]
fn a_caller_cannot_tell_a_source_that_is_off_from_an_unknown_one() {
    let s = site();
    let custom = "[custom.quarry]\nenabled = false\nroots = [\"~/quarry\"]\nkind = \"jsonl\"\nfields = { role = \"who\", text = \"text\" }\n";
    let said = |rules: &str, source: &str| {
        s.home.config(&format!("{rules}{custom}"));
        let mut body: Value = serde_json::from_slice(&ask(&["harbour"])).unwrap();
        body["search"]["sources"] = json!([source]);
        s.home.serve(&[], body.to_string().as_bytes()).0.to_string().replace(source, "SOURCE")
    };
    let rules = format!("[serve]\nonly_under = [{:?}]\n", s.open);
    let (off, unknown) = (said(&rules, "quarry"), said(&rules, "nowhere"));
    assert!(off.contains("is not available here"), "{off}");
    assert_eq!(off, unknown);
    assert_ne!(said("", "quarry"), said("", "nowhere"), "without rules, the reason helps");
}
