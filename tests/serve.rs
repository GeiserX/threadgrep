//! `threadgrep serve` against a caller who wants more than it may have.

mod common;
use common::{Home, claude, snapshot, t3};
use serde_json::{Value, json};
use std::os::unix::fs::symlink;
use std::sync::{Mutex, MutexGuard, PoisonError};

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
        // The random name of the folder can have a "t1" too.
        let said = v.to_string().replace(&open, "");
        assert!(!said.contains("t1") && !said.contains("Cart bug"), "{v:#}");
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
    let args = ["--only-under", s.open.as_str(), "--set", "serve.totals=true"];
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
    // The longer ones are for a slow or busy computer.
    for ms in [2, 5, 10, 20, 40, 80, 160, 320, 640, 1280, 2560, 10_000] {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let ctx = Ctx::new(env.clone(), Some(end));
        let request = SearchRequest { queries: vec!["confidential".into()], ..SearchRequest::default() };
        if let Ok(v) = (Engine { settings: &settings, policy: &policy, ctx: &ctx }).search(&request) {
            assert!(v.conversations.is_empty() && v.weak.is_empty(), "{ms} ms: {v:?}");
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
    assert_eq!((c["unknown_folder"].as_u64(), c["outside_folder"].as_u64()), (Some(0), Some(0)), "{c:#}");
    let args = [&args[..], &["--set", "serve.totals=true"]].concat();
    let told = &s.home.serve(&args, &ask(&["harbour", "secret"])).0["search"]["searched"];
    assert_eq!((told["unknown_folder"].as_u64(), told["outside_folder"].as_u64()), (Some(2), Some(5)), "{told:#}");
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

/// The answer of `serve` when it may have only so many files open. `None` when it cannot
/// even start.
fn with_open_files(limit: u32, home: &Home, args: &[&str], ask: &str) -> Option<Value> {
    serde_json::from_slice(&run_with_open_files(limit, home, args, ask).stdout).ok()
}

/// The same with its error output, where a debug build names each database that it could not
/// read.
fn run_with_open_files(limit: u32, home: &Home, args: &[&str], ask: &str) -> std::process::Output {
    let whole = home.serve_command(args);
    let mut limited = std::process::Command::new("sh");
    // Another test that starts a program at the same moment can leave a pipe open in this one: a
    // Mac cannot make a pipe that no program inherits in one step. The limit would count it.
    let close = "exec 3<&- 4<&- 5<&- 6<&- 7<&- 8<&- 9<&-";
    limited.args(["-c", &format!("{close}; ulimit -n {limit} && exec \"$0\" \"$@\"")]);
    limited.arg(whole.get_program()).args(whole.get_args());
    limited.env_clear().envs(whole.get_envs().filter_map(|(k, v)| Some((k, v?)))).env(REASONS, "1");
    let ask = home.write("ask.json", ask);
    limited.stdin(std::fs::File::open(ask).unwrap()).output().unwrap()
}

const REASONS: &str = "THREADGREP_TEST_REASONS";

/// Threads of T3 Code with the names `w0`, `w1` and so on.
fn t3_threads(home: &Home, count: usize) {
    t3(home, "root");
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    for i in 0..count {
        db.execute_batch(&format!(
            r#"insert into orchestration_v2_projection_threads values('w{i}','p1','Garden',null,null,'{{}}');
               insert into orchestration_v2_projection_messages
                 values('wm{i}','w{i}','user','2030-01-02T10:00:00.000Z','{{"text":"a lantern","createdBy":"user"}}');"#
        ))
        .unwrap();
    }
}

/// A database, or its shared memory, can have the name of a transcript. It is then read as
/// text, and beside a database that is open its handle must not close.
#[test]
fn databases_that_are_read_as_text_need_few_open_files() {
    const ASK: &str = r#"{"version": 1, "search": {"queries": ["lantern"], "limit": 100}}"#;
    let home = Home::new();
    let at = home.path("plain").display().to_string();
    t3_threads(&home, 2);
    home.claude("s1", &at, &["a lantern"]);
    // The memory is there only while somebody has the database open.
    let db = rusqlite::Connection::open(home.path("one.sqlite")).unwrap();
    db.execute_batch(
        "pragma journal_mode = wal; create table t(a);
         insert into t values(char(10) || '{\"id\":\"inside\",\"role\":\"user\",\"text\":\"a lantern\"}' || char(10));",
    )
    .unwrap();
    db.execute_batch("pragma wal_checkpoint; insert into t values('more');").unwrap();
    for i in 0..60 {
        for (from, to) in [
            ("one.sqlite", format!(".claude/projects/p/00000000-0000-4000-8000-{i:012}.jsonl")),
            ("one.sqlite", format!("many/{i}.sqlite")),
            ("one.sqlite-wal", format!("many/{i}.sqlite-wal")),
            ("one.sqlite-shm", format!("many/{i}.sqlite-shm")),
        ] {
            let bytes = std::fs::read(home.path(from)).unwrap();
            home.write(&to, bytes);
        }
    }
    home.write("many/talk.jsonl", "{\"id\":\"talk\",\"role\":\"user\",\"text\":\"a lantern\"}\n");
    home.config(&format!(
        "[custom.my]\nkind = \"jsonl\"\nroots = [{:?}]\nfiles = [\"*\"]\nfields = {{ id = \"id\", role = \"role\", text = \"text\" }}\n",
        home.path("many").display().to_string()
    ));
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    for (args, wanted) in [
        (&[][..], ["claude:s1", "my:inside", "my:talk", "t3code:w0", "t3code:w1"].as_slice()),
        // A file with lines that are no records can belong to any conversation of its source.
        (&["--exclude-file", &list], &["t3code:w0", "t3code:w1"]),
    ] {
        let mut free = with_open_files(1024, &home, args, ASK).unwrap();
        let mut few = with_open_files(48, &home, args, ASK).unwrap();
        for answer in [&mut free, &mut few] {
            answer.as_object_mut().unwrap().remove("elapsed_ms");
            // Which file is the example depends on the threads.
            for warning in answer["search"]["searched"]["warnings"].as_array_mut().into_iter().flatten() {
                warning.as_object_mut().unwrap().remove("example");
            }
        }
        let all = few["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{args:?}: {few:#}"));
        let mut names: Vec<_> = all.iter().map(|c| c["ref"].as_str().unwrap()).collect();
        names.sort();
        assert_eq!(names, wanted, "{args:?}");
        assert_eq!(few, free, "{args:?}: the answer and the warnings must not depend on the limit");
    }
}

/// A Mac allows 256 open files, and a request can read more databases than that.
#[test]
fn many_databases_need_few_open_files() {
    for mode in ["delete", "wal"] {
        let home = Home::new();
        std::fs::create_dir_all(home.path("many")).unwrap();
        for i in 0..100 {
            let db = rusqlite::Connection::open(home.path(&format!("many/{i}.sqlite"))).unwrap();
            db.execute_batch(&format!(
                "pragma journal_mode = {mode}; pragma synchronous = off; create table msgs(id, k, role, text);
                 insert into msgs values('c{i}', 'k', 'user', 'a lantern');"
            ))
            .unwrap();
        }
        home.config(&format!(
            "[sources.t3code]\nenabled = false\n[custom.my]\nkind = \"sqlite\"\nroots = [{:?}]\n\
             files = [\"*.sqlite\"]\nquery = \"select id, k as key, role, text from msgs\"\n",
            home.path("many").display().to_string()
        ));
        let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
        let ask = r#"{"version": 1, "search": {"queries": ["lantern"], "limit": 100}}"#;
        let missing = || {
            let out = run_with_open_files(48, &home, &["--exclude-file", &list], ask);
            let mut answer: Value = serde_json::from_slice(&out.stdout).unwrap();
            let found = answer["search"]["conversations"].take();
            let found = found.as_array().unwrap_or_else(|| panic!("{mode}: {answer:#}"));
            let is_there = |name: &String| found.iter().any(|c| c["ref"] == name.as_str());
            let missing: Vec<_> = (0..100).map(|i| format!("my:c{i}")).filter(|name| !is_there(name)).collect();
            (missing, answer, String::from_utf8_lossy(&out.stderr).into_owned())
        };
        let (names, answer, reasons) = missing();
        // The second answer tells whether the database is to blame or only the moment.
        assert!(
            names.is_empty(),
            "{mode}: {names:?} missing in {answer:#}\n{reasons}\nand when asked again: {:?}",
            missing()
        );
    }
}

/// The test above needs a reason when a conversation is missing. It names the file and the
/// code of the error, and nothing that is in the file.
#[test]
#[cfg(debug_assertions)]
fn a_debug_build_tells_a_test_which_database_it_could_not_read() {
    let home = Home::new();
    std::fs::create_dir_all(home.path("many")).unwrap();
    let make = |name: &str, sql: &str| {
        let db = rusqlite::Connection::open(home.path(&format!("many/{name}.sqlite"))).unwrap();
        db.execute_batch(sql).unwrap();
    };
    let table = "create table msgs(id, k, role, text);";
    make("whole", &format!("{table} insert into msgs values('c', 'k', 'user', 'a lantern');"));
    make("no-table", "create table walnut(silk); insert into walnut values('Copper Kettle');");
    let damaged = [b"SQLite format 3\0".as_slice(), &b"Copper Kettle ".repeat(400)].concat();
    std::fs::write(home.path("many/damaged.sqlite"), damaged).unwrap();
    home.config(&format!(
        "[sources.t3code]\nenabled = false\n[custom.my]\nkind = \"sqlite\"\nroots = [{:?}]\n\
         files = [\"*.sqlite\"]\nquery = \"select id, k as key, role, text from msgs\"\n",
        home.path("many").display().to_string()
    ));
    let ask = r#"{"version": 1, "search": {"queries": ["lantern"]}}"#;
    let told = String::from_utf8(run_with_open_files(1024, &home, &[], ask).stderr).unwrap();
    let line = |name: &str| {
        let path = home.path(&format!("many/{name}.sqlite")).canonicalize().unwrap().display().to_string();
        told.lines().find(|l| l.contains(&path)).unwrap_or_default().replace(&path, "FILE")
    };
    assert_eq!(line("damaged"), "not read: FILE: is not a SQLite database (SQLite code 26, file is not a database)");
    assert_eq!(line("no-table"), "not read: FILE: cannot be read (SQLite code 1, SQL logic error)");
    assert_eq!(line("whole"), "");
    assert!(!told.contains("Kettle") && !told.contains("msgs"), "{told}");
    let without = home.serve_raw(&[], ask.as_bytes());
    assert_eq!(without.err, "", "only for a test that asks for it");
}

/// The tests that keep many databases open take turns. Together they would need more open
/// files than a Mac allows this process.
fn many_open() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// High `search.threads` under the macOS default limit of 256 open files must
/// bound concurrency by free handles and never drop a conversation.
#[test]
fn high_threads_at_256_open_files_drops_no_conversation() {
    let _turn = many_open();
    let home = Home::new();
    std::fs::create_dir_all(home.path("many")).unwrap();
    let mut writers = Vec::new();
    for i in 0..60 {
        let db = rusqlite::Connection::open(home.path(&format!("many/{i}.sqlite"))).unwrap();
        db.execute_batch(
            "pragma journal_mode = wal; pragma synchronous = off; create table msgs(id, k, role, text);
             insert into msgs values('c', 'k', 'user', 'a lantern');",
        )
        .unwrap();
        db.execute("update msgs set id = ?1", [format!("c{i}")]).unwrap();
        writers.push(db);
    }
    home.config(&format!(
        "[search]\nthreads = 64\n[sources.t3code]\nenabled = false\n[custom.my]\nkind = \"sqlite\"\nroots = [{:?}]\n\
         files = [\"*.sqlite\"]\nquery = \"select id, k as key, role, text from msgs\"\n",
        home.path("many").display().to_string()
    ));
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let ask = r#"{"version": 1, "search": {"queries": ["lantern"], "limit": 100}}"#;
    let answer = with_open_files(256, &home, &["--exclude-file", &list], ask).unwrap();
    assert_eq!(answer["search"]["conversations"].as_array().map(Vec::len), Some(60), "{answer:#}");
    drop(writers);
}

/// At `ulimit -n 6`, bounding concurrency and zero-FD draining lets all 40 WAL
/// databases succeed instead of silently dropping 39/40. At `ulimit -n 5`
/// (physically impossible for a 3-FD WAL database), the whole request fails with
/// one general error for both `search` and `show` instead of a partial answer.
#[test]
fn too_few_open_files_returns_general_error_for_search_and_show() {
    let _turn = many_open();
    let home = Home::new();
    std::fs::create_dir_all(home.path("many")).unwrap();
    let mut writers = Vec::new();
    for i in 0..40 {
        let db = rusqlite::Connection::open(home.path(&format!("many/{i}.sqlite"))).unwrap();
        db.execute_batch(
            "pragma journal_mode = wal; pragma synchronous = off; create table msgs(id, k, role, text);
             insert into msgs values('c', 'k', 'user', 'a lantern');",
        )
        .unwrap();
        db.execute("update msgs set id = ?1", [format!("c{i}")]).unwrap();
        writers.push(db);
    }
    home.config(&format!(
        "[sources.t3code]\nenabled = false\n[custom.my]\nkind = \"sqlite\"\nroots = [{:?}]\n\
         files = [\"*.sqlite\"]\nquery = \"select id, k as key, role, text from msgs\"\n",
        home.path("many").display().to_string()
    ));
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let search_ask = r#"{"version": 1, "search": {"queries": ["lantern"], "limit": 40}}"#;
    let at_six = with_open_files(6, &home, &["--exclude-file", &list], search_ask).unwrap();
    assert_eq!(at_six["search"]["conversations"].as_array().map(Vec::len), Some(40), "at 6 FDs: {at_six:#}");
    for ask in [search_ask, r#"{"version": 1, "show": {"ref": "my:c0"}}"#] {
        let answer = with_open_files(5, &home, &["--exclude-file", &list], ask).unwrap();
        assert_eq!(
            answer["error"]["message"].as_str(),
            Some("too many files are open to check safely; ask again"),
            "ulimit -n 5 must return general error, not partial answer: {answer:#}"
        );
    }
    drop(writers);
}
