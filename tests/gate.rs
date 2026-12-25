//! `threadgrep serve` with an exclusion list: what cannot be read, what a tool
//! recorded without showing it, and what the caller brings along. All names are
//! invented.

mod common;
use common::{Home, claude, whole_t3};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Stdio;
use std::time::Instant;

const TERM: &str = "[[terms]]\nwords = [\"Juniper Bay\"]";

fn search(queries: &[&str]) -> Vec<u8> {
    json!({"version": 1, "search": {"queries": queries, "limit": 100, "subagents": true}}).to_string().into_bytes()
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

/// What a caller finds with the word that is in every conversation here.
fn found(home: &Home, rules: &str) -> Vec<String> {
    let list = home.write("exclude.toml", rules).display().to_string();
    refs(&home.serve(&["--exclude-file", &list], &search(&["lantern"])).0)
}

fn lock(home: &Home, rel: &str, mode: u32) {
    std::fs::set_permissions(home.path(rel), std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Root can read everything, for example in a container.
fn is_root() -> bool {
    nix::unistd::getuid().is_root()
}

/// Two tools, T3 Code driving a session of the first, and one of each that has
/// nothing to do with it.
fn site() -> Home {
    let home = Home::new();
    let db = whole_t3(&home, "human");
    db.execute(
        "insert into orchestration_v2_projection_messages values('m5','t1','user','2030-01-02T10:03:00.000Z','{\"text\":\"a lantern in the cart\"}')",
        [],
    )
    .unwrap();
    home.claude("s1", "/w/shop", &["a lantern in the cart", "it is for Juniper Bay"]);
    home.claude("other", "/w/shop", &["another lantern"]);
    home.write(".claude/projects/q/far.jsonl", claude("/w/shop", &["a far lantern"]));
    home.write(".codex/sessions/rollout-1.jsonl", codex("cx", "a lantern in codex"));
    home
}

fn codex(id: &str, text: &str) -> String {
    format!(
        "{}\n{}\n",
        json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w/shop"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}})
    )
}

#[test]
fn a_file_that_cannot_be_read_hides_all_that_it_can_belong_to() {
    let home = site();
    let control = refs(&home.serve(&[], &search(&["lantern"])).0);
    assert_eq!(control, ["claude:far", "claude:other", "codex:rollout-1", "t3code:t1"], "s1 and t1 are one");
    let rest = ["claude:far", "claude:other", "codex:rollout-1"];
    assert_eq!(found(&home, TERM), rest, "all readable");

    if !is_root() {
        lock(&home, ".claude/projects/p/s1.jsonl", 0);
        assert_eq!(found(&home, TERM), rest, "the file");
        let list = home.path("exclude.toml").display().to_string();
        let (v, _) = home.serve(&["--exclude-file", &list], &search(&["lantern"]));
        let warnings = v["search"]["searched"]["warnings"].to_string();
        assert!(warnings.contains("could not be read to check the exclusion list"), "{warnings}");
        assert!(!warnings.contains("s1"), "a restricted caller learns no name: {warnings}");
        // Here, the owner sees which file it is.
        assert!(home.run(&["sources"]).out.contains("s1.jsonl"));
        lock(&home, ".claude/projects/p/s1.jsonl", 0o644);

        // Nobody knows which sessions are in a folder that is closed.
        lock(&home, ".claude/projects/p", 0);
        let got = found(&home, TERM);
        lock(&home, ".claude/projects/p", 0o755);
        assert_eq!(got, ["codex:rollout-1"], "the folder");
    }

    // A line that is cut off, a link that leads nowhere, a damaged archive.
    let good = std::fs::read(home.path(".claude/projects/p/s1.jsonl")).unwrap();
    let harmless = claude("/w/shop", &["a lantern in the cart"]);
    home.write(".claude/projects/p/s1.jsonl", format!("{harmless}{{\"type\":\"user\",\"mess\n"));
    assert_eq!(found(&home, TERM), rest, "a damaged line");
    home.write(".claude/projects/p/s1.jsonl", good);
    symlink(home.path("nowhere"), home.path(".claude/projects/p/s9.jsonl")).unwrap();
    assert_eq!(found(&home, TERM), rest, "a link whose name tells the session");
    symlink(home.path("nowhere"), home.path(".claude/projects/r")).unwrap();
    assert_eq!(found(&home, TERM), ["codex:rollout-1"], "a link that can be a folder");
    std::fs::remove_file(home.path(".claude/projects/r")).unwrap();
    // The first line of a Codex file is lost, and with it the name.
    home.write(".codex/sessions/rollout-2.jsonl", "{\"type\":\"session_me\n");
    assert_eq!(found(&home, TERM), ["claude:far", "claude:other"], "a file without a name");
}

#[test]
fn without_the_links_nothing_is_searched() {
    let home = site();
    let list = home.write("exclude.toml", TERM).display().to_string();
    let ask = || home.serve(&["--exclude-file", &list], &search(&["lantern"])).0;
    assert!(ask()["error"].is_null(), "the control");
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();

    // One damaged link hides what it can lead to, and no more.
    db.execute("insert into orchestration_v2_projection_provider_threads values('y','t1','codex','{\"nativeThr')", [])
        .unwrap();
    assert_eq!(refs(&ask()), ["claude:far", "claude:other"]);

    db.execute_batch("drop table orchestration_v2_projection_messages").unwrap();
    assert_eq!(ask()["error"]["code"], "broken");
    drop(db);
    if !is_root() {
        lock(&home, ".t3/userdata", 0);
        let v = ask();
        lock(&home, ".t3/userdata", 0o755);
        assert_eq!(v["error"]["code"], "broken", "{v:#}");
    }
}

#[test]
fn a_link_out_of_an_excluded_folder_is_followed_back() {
    let home = Home::new();
    home.config("[sources.claude]\nroots = [\"~/.claude-work\"]\n");
    home.claude("s0", "/w/shop", &["a lantern here"]);
    home.write("store/s1.jsonl", claude("/w/shop", &["a lantern at work"]));
    home.write("store/deep/projects/x/s2.jsonl", claude("/w/shop", &["a deep lantern"]));
    std::fs::create_dir_all(home.path(".claude-work/projects/p")).unwrap();
    symlink(home.path("store/s1.jsonl"), home.path(".claude-work/projects/p/s1.jsonl")).unwrap();
    symlink(home.path("store/deep/projects/x"), home.path(".claude-work/projects/x")).unwrap();
    assert_eq!(found(&home, TERM), ["claude:s0", "claude:s1", "claude:s2"], "the control");
    assert_eq!(found(&home, "roots = [\"~/.claude-work\"]"), ["claude:s0"], "as configured");
    assert_eq!(found(&home, "roots = [\"~/store\"]"), ["claude:s0"], "as resolved");
}

#[test]
fn a_word_counts_wherever_the_tool_recorded_it() {
    let line = |more: Value| {
        let mut v = json!({"type": "user", "cwd": "/w/shop", "timestamp": "2030-01-02T11:00:00.000Z"});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        format!("{v}\n")
    };
    let said = |text: &str| line(json!({"message": {"role": "user", "content": [{"type": "text", "text": text}]}}));
    for (what, more) in [
        ("a reminder inside a message", said("look <system-reminder>for Juniper Bay</system-reminder> here")),
        (
            "an attachment",
            line(json!({"type": "attachment", "attachment": {"type": "file", "content": "Juniper Bay"}})),
        ),
        ("a field that no version had yet", line(json!({"type": "news", "x": [{"y": "Juniper Bay"}]}))),
        ("a branch", line(json!({"gitBranch": "feat/juniper-bay"}))),
        ("HTML", said("for Juniper&nbsp;Bay")),
        ("HTML numbers", said("for J&#117;niper Bay")),
        ("wide letters", said("for Ｊｕｎｉｐｅｒ Ｂａｙ")),
    ] {
        let home = Home::new();
        home.claude("ok", "/w/shop", &["a lantern"]);
        home.write(".claude/projects/p/s1.jsonl", claude("/w/shop", &["a lantern too"]) + &more);
        assert_eq!(refs(&home.serve(&[], &search(&["lantern"])).0), ["claude:ok", "claude:s1"], "the control: {what}");
        assert_eq!(found(&home, TERM), ["claude:ok"], "{what}");
    }
}

#[test]
fn every_title_counts_and_not_only_the_last() {
    let home = Home::new();
    let titles = [
        json!({"type": "ai-title", "aiTitle": "Payroll of the year"}),
        json!({"type": "custom-title", "customTitle": "Some numbers"}),
    ];
    let text = claude("/w/shop", &["a lantern"]);
    home.write(".claude/projects/p/s1.jsonl", format!("{text}{}\n{}\n", titles[0], titles[1]));
    assert_eq!(found(&home, "titles = [\"some numbers\"]"), [""; 0]);
    assert_eq!(found(&home, "titles = [\"payroll\"]"), [""; 0]);
    assert_eq!(found(&home, "titles = [\"pay day\"]"), ["claude:s1"], "the control");

    // T3 Code keeps the titles from before only in its log.
    let home = site();
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(
        "create table orchestration_v2_events(thread_id text, event_type text, payload_json text);
         insert into orchestration_v2_events values('t1', 'thread.created', '{\"title\":\"Payroll\"}');",
    )
    .unwrap();
    assert_eq!(found(&home, "titles = [\"payroll\"]"), ["claude:far", "claude:other", "codex:rollout-1"]);
    assert_eq!(found(&home, "titles = [\"pay day\"]").len(), 4, "the control");
}

#[test]
fn a_small_file_that_unpacks_without_end_is_named_and_hidden() {
    let home = Home::new();
    home.config("[limits]\nunpacked_mb = 1\n[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n");
    home.claude("ok", "/w/shop", &["a lantern"]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(claude("/w/shop", &["a packed lantern"]).as_bytes()).unwrap();
    for _ in 0..8 {
        gz.write_all(&vec![b'a'; 1 << 20]).unwrap();
    }
    home.write("attic/s1.jsonl.gz", gz.finish().unwrap());
    let run = home.run(&["lantern"]);
    assert!(run.out.contains("unpacks to more than limits.unpacked_mb"), "{run:?}");
    assert_eq!(found(&home, TERM), ["claude:ok"]);
}

/// Seconds for the fastest of a few tries of each request, which take turns: other
/// programs then slow all of them down.
fn times_of(home: &Home, args: &[&str], requests: [&[u8]; 2], want: &str) -> [f64; 2] {
    let mut best = [f64::MAX; 2];
    for _ in 0..5 {
        for (request, best) in requests.iter().zip(&mut best) {
            let start = Instant::now();
            let (v, _) = home.serve(args, request);
            assert!(v.to_string().contains(want), "{v:#}");
            *best = best.min(start.elapsed().as_secs_f64());
        }
    }
    best
}

#[test]
fn show_takes_the_same_time_for_hidden_and_missing() {
    let home = Home::new();
    home.claude("ok", "/w/shop", &["a lantern"]);
    let long = "many words of no meaning ".repeat(400);
    home.claude("big", "/w/hidden", &vec![long.as_str(); 60]);
    for _ in 0..4 {
        let text = std::fs::read(home.path(".claude/projects/p/big.jsonl")).unwrap();
        home.write(".claude/projects/p/big.jsonl", [text.clone(), text].concat());
    }
    std::fs::create_dir_all(home.path("w")).unwrap();
    let under = home.path("w").canonicalize().unwrap().display().to_string();
    let args = ["--only-under", under.as_str()];
    let [hidden, missing] = times_of(&home, &args, [&show("claude:big"), &show("claude:nothing")], "not_found");
    assert_eq!(home.serve(&args, &show("claude:big")).0, home.serve(&args, &show("claude:nothing")).0);
    assert!(hidden < missing * 1.5 + 0.02 && missing < hidden * 1.5 + 0.02, "{hidden} s and {missing} s");
}

fn serve_with(home: &Home, args: &[&str], vars: &[(&str, String)], request: &[u8]) -> Value {
    let mut c = home.command(&[&["serve"], args].concat());
    c.envs(vars.iter().map(|(k, v)| (*k, v))).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = c.spawn().unwrap();
    child.stdin.take().unwrap().write_all(request).unwrap();
    serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap()
}

#[test]
fn a_variable_of_the_session_leads_nowhere() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["a lantern"]);
    home.write("loose/projects/p/s2.jsonl", claude("/w/shop", &["a loose lantern"]));
    home.write("loose/sessions/rollout-1.jsonl", codex("cx", "a loose lantern"));
    // There is no config in the home folder, so that only the variable has one.
    home.write("loose/threadgrep/config.toml", "[sources.claude]\ndefault_roots = false\nroots = [\"~/loose\"]\n");
    let loose = home.path("loose").display().to_string();
    let own = home.dir.path().display().to_string();
    let vars = ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "T3CODE_HOME", "HOME"];
    let vars = vars.map(|name| (name, loose.clone()));
    let v = serve_with(&home, &["--home", &own], &vars, &search(&["lantern"]));
    assert_eq!(refs(&v), ["claude:s1"], "{v:#}");
    // The serving side can name the ones that count, in a flag or the config.
    let v = serve_with(&home, &["--home", &own, "--variable", "CLAUDE_CONFIG_DIR"], &vars, &search(&["lantern"]));
    assert_eq!(refs(&v), ["claude:s1", "claude:s2"], "{v:#}");
    home.config("[serve]\nvariables = [\"CODEX_HOME\"]\n");
    let v = serve_with(&home, &["--home", &own], &vars, &search(&["lantern"]));
    assert_eq!(refs(&v).len(), 2, "{v:#}");
    home.config("[serve]\nvariables = [\"HOME\"]\n");
    let v = serve_with(&home, &["--home", &own], &vars, &search(&["lantern"]));
    assert_eq!(v["error"]["code"], "broken", "{v:#}");
}

/// Without `--home`, the home folder is that of the account. No built-in source
/// is on here, so nothing of the person who runs this test is read.
#[test]
fn the_home_folder_is_not_taken_from_the_session() {
    let home = Home::new();
    let folder = format!("threadgrep-test-{}", std::process::id());
    home.write(&format!("{folder}/a.jsonl"), "{\"who\":\"me\",\"said\":\"a lantern\"}\n");
    let mut config: String =
        threadgrep::sources::ids().iter().map(|id| format!("[sources.{id}]\nenabled = false\n")).collect();
    config += &format!(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/{folder}\"]\nroles = {{ user = [\"me\"], assistant = [\"it\"] }}\n\
         fields = {{ role = \"who\", text = \"said\" }}\n"
    );
    let file = home.write("config.toml", config).display().to_string();
    let own = home.dir.path().display().to_string();
    let v = serve_with(&home, &["--home", &own, "--config", &file], &[], &search(&["lantern"]));
    assert_eq!(refs(&v).len(), 1, "the control: {v:#}");
    let v = serve_with(&home, &["--config", &file], &[("HOME", own)], &search(&["lantern"]));
    assert_eq!(v["error"]["code"], "nothing_to_search", "{v:#}");
}

#[test]
fn a_tool_whose_files_have_no_names_is_judged_by_what_was_read() {
    let home = Home::new();
    let config = |id: &str| {
        home.config(&format!(
            "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nfields = {{ role = \"who\", text = \"text\"{id} }}\n"
        ));
    };
    config("");
    let line = |chat: &str| format!("{}\n", json!({"who": "user", "text": "a lantern", "chat": chat}));
    home.claude("ok", "/w/shop", &["a lantern"]);
    home.write("notes/a.jsonl", line("x"));
    home.write("notes/b.jsonl", line("y"));
    assert_eq!(found(&home, TERM), ["claude:ok", "notes:a", "notes:b"], "the control");
    // One conversation for each file: the damaged one is known.
    home.write("notes/b.jsonl", line("y") + "{\"who\n");
    assert_eq!(found(&home, TERM), ["claude:ok", "notes:a"], "a damaged line");
    // Nothing in the file could be read, so nobody knows what it was.
    home.write("notes/b.jsonl", "{\"who\n");
    assert_eq!(found(&home, TERM), ["claude:ok"], "a damaged file");
    // Several conversations in a file: the line can belong to any.
    config(", id = \"chat\"");
    home.write("notes/b.jsonl", line("y") + "{\"who\n");
    assert_eq!(found(&home, TERM), ["claude:ok"], "a file of several");
}
