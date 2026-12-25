//! The binary on one computer.

mod common;
use common::{Home, claude, snapshot};
use serde_json::json;

fn titles(v: &serde_json::Value) -> Vec<String> {
    v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect()
}

fn shop() -> Home {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["Why is the cart empty after login?", "The session cookie expired."]);
    home.claude("s2", "/work/garden", &["Plan the tomato beds", "Rotate the tomato beds every year."]);
    home
}

#[test]
fn finds_the_right_conversation_and_says_how_to_go_on() {
    let home = shop();
    let run = home.run(&["empty cart login"]);
    assert_eq!(run.code, 0, "{run:?}");
    assert!(run.out.contains("claude:s1  /work/shop"), "{}", run.out);
    assert!(run.out.contains("2030-01-02 10:00 UTC  you: Why is the cart empty after login?"));
    assert!(run.out.contains("cd /work/shop && claude --resume s1"));
    assert!(run.out.contains("threadgrep show claude:s1@1"));
    assert!(run.out.contains("SEARCHED: this computer (2 conversations, 4 messages)"));
    assert!(!run.out.contains("tomato"));
}

#[test]
fn exit_codes_tell_the_outcomes_apart() {
    let home = shop();
    assert_eq!(home.run(&["cart"]).code, 0);
    let none = home.run(&["submarine"]);
    assert_eq!(none.code, 1);
    assert!(none.out.contains("No match") && none.out.contains("SEARCHED: this computer (2"));
    for bad in [
        &["search"][..],
        &["--days", "x", "cart"],
        &["?!"],
        &["--set", "search.limt=1", "cart"],
        &["--source", "nope", "cart"],
        &["--host", "nope", "cart"],
    ] {
        let run = home.run(bad);
        assert_eq!(run.code, 2, "{bad:?} {run:?}");
        assert!(!run.err.is_empty());
    }
    let empty = Home::new().run(&["cart"]);
    assert_eq!(empty.code, 3);
    assert!(
        empty.out.contains("SEARCHED: nothing")
            && empty.out.contains("NOT SEARCHED: this computer: no conversation store found")
    );
}

#[test]
fn filters_narrow_the_search() {
    let home = shop();
    home.write(".claude/projects/p/s1/subagents/agent-x.jsonl", claude("/work/shop", &["check the cart code"]));
    home.write(".codex/archived_sessions/rollout-2030-01-05T10-00-00-c1.jsonl", concat!(
        r#"{"type":"session_meta","payload":{"id":"c1","cwd":"/work/shop/api"}}"#, "\n",
        r#"{"timestamp":"2030-01-05T10:00:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"cart totals"}]}}"#, "\n"));
    let codex = "codex:rollout-2030-01-05T10-00-00-c1";
    let find = |args: &[&str]| {
        let mut all = titles(&home.json(&[args, &["cart"]].concat()));
        all.sort();
        all
    };
    assert_eq!(find(&[]), ["claude:s1", codex]);
    assert_eq!(find(&["--subagents"]), ["claude:agent-x", "claude:s1", codex]);
    assert_eq!(find(&["--source", "codex"]), [codex]);
    assert_eq!(find(&["--archived", "exclude"]), ["claude:s1"]);
    assert_eq!(find(&["--archived", "only"]), [codex]);
    assert_eq!(find(&["--since", "2030-01-05"]), [codex]);
    assert_eq!(find(&["--until", "2030-01-02"]), ["claude:s1"]);
    assert_eq!(find(&["--until", "2030-01-02T10:00"]), [""; 0]);
    assert_eq!(find(&["--folder", "/work/shop/api"]), [codex]);
    assert_eq!(find(&["--folder", "shop"]), ["claude:s1", codex]);
    assert_eq!(find(&["--folder", "sho"]), [""; 0]);
    assert_eq!(find(&["--exclude-folder", "api"]), ["claude:s1"]);
    assert_eq!(find(&["--role", "assistant"]), [""; 0]);
    assert_eq!(find(&["--limit", "1"]).len(), 1);
}

#[test]
fn the_calling_conversation_is_left_out() {
    let home = shop();
    let run = |args: &[&str]| home.command(args).env("CLAUDE_CODE_SESSION_ID", "s1").output().unwrap().status.code();
    assert_eq!(run(&["cart"]), Some(1));
    assert_eq!(run(&["--include-current", "cart"]), Some(0));
}

#[test]
fn a_misspelled_word_still_finds_its_conversation() {
    let home = shop();
    assert_eq!(titles(&home.json(&["seesion cokie"])), ["claude:s1"]);
    assert_eq!(home.run(&["--set", "scoring.typos=false", "seesion cokie"]).code, 1);
    // The word exists as written, so nobody misspelled it.
    home.claude("s3", "/w", &["cokie is the name of the dog"]);
    assert_eq!(titles(&home.json(&["cokie"])), ["claude:s3"]);
}

#[test]
fn one_conversation_in_two_tools_is_shown_once() {
    let home = shop();
    t3(&home, "human");
    let v = home.json(&["cart empty"]);
    assert_eq!(v["conversations"].as_array().unwrap().len(), 1, "{v:#}");
    let c = &v["conversations"][0];
    let names = [c["ref"].as_str().unwrap(), c["also"][0].as_str().unwrap()];
    assert!(names.contains(&"claude:s1") && names.contains(&"t3code:t1"), "{c:#}");
    assert_eq!(c["link"], "t3-thread://v2/env-1/t1");
    assert_eq!(c["resume"]["argv"], json!(["claude", "--resume", "s1"]));
}

#[test]
fn a_turn_that_another_agent_wrote_is_not_yours_in_either_copy() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["Submarine from\nanother agent", "cart fixed"]);
    t3(&home, "human");
    assert_eq!(home.run(&["submarine"]).code, 1);
    // Without T3 Code's record there is no way to know.
    std::fs::remove_dir_all(home.path(".t3")).unwrap();
    assert_eq!(home.run(&["submarine"]).code, 0);
}

#[test]
fn a_subagent_of_one_tool_is_a_subagent_in_the_other() {
    let home = shop();
    t3(&home, "subagent");
    assert_eq!(home.run(&["cart"]).code, 1);
    assert_eq!(home.run(&["--source", "claude", "cart"]).code, 1);
    assert_eq!(titles(&home.json(&["--subagents", "cart"])).len(), 1);
}

/// A T3 Code database with one thread that drives the Claude session s1.
fn t3(home: &Home, relation: &str) {
    std::fs::create_dir_all(home.path(".t3/userdata")).unwrap();
    home.write(".t3/userdata/environment-id", "env-1\n");
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(&format!(
        r#"create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
        create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text, created_at text, payload_json text);
        create table orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text, driver text, payload_json text);
        create table projection_projects(project_id text, workspace_root text);
        insert into projection_projects values('p1', '/work/shop');
        insert into orchestration_v2_projection_threads values('t1','p1','Cart bug',null,null,'{{"lineage":{{"relationshipToParent":"{relation}"}}}}');
        insert into orchestration_v2_projection_threads values('t2','p1','Gone',null,'2030-01-01','{{}}');
        insert into orchestration_v2_projection_messages values('m1','t1','user','2030-01-02T10:00:00.000Z','{{"text":"Why is the cart empty after login?","createdBy":"user"}}');
        insert into orchestration_v2_projection_messages values('m2','t1','user','2030-01-02T10:01:00.000Z','{{"text":"Submarine from another agent","createdBy":"agent"}}');
        insert into orchestration_v2_projection_messages values('m3','t2','user','2030-01-02T10:01:00.000Z','{{"text":"deleted zeppelin"}}');
        insert into orchestration_v2_projection_messages values('m4','t1','user','2030-01-02T10:01:00.000Z','not json');
        insert into orchestration_v2_projection_provider_threads values('x','t1','claudeAgent','{{"nativeThreadRef":{{"nativeId":"s1"}}}}');"#
    ))
    .unwrap();
}

#[test]
fn t3_code_messages_keep_their_author() {
    let home = Home::new();
    t3(&home, "human");
    assert_eq!(home.run(&["submarine"]).code, 1);
    assert_eq!(home.run(&["--include-hidden", "submarine"]).code, 0);
    assert_eq!(home.run(&["--include-hidden", "zeppelin"]).code, 1);
    let v = home.json(&["cart"]);
    assert_eq!(v["conversations"][0]["folder"], "/work/shop");
    assert_eq!(v["conversations"][0]["title"], "Cart bug");
}

#[test]
fn problems_are_named_and_the_rest_is_searched() {
    let home = shop();
    home.write(".claude/projects/p/s3.jsonl", format!("garbage\n{}{{\"type\":\"us", claude("/w", &["cart again"])));
    home.write(".t3/userdata/statev2.sqlite", "this is not a database, whatever its name says");
    let run = home.run(&["cart"]);
    assert_eq!(run.code, 0);
    for want in [
        "claude:s3",
        "claude: lines are not valid records",
        "last lines are unfinished",
        "t3code: the database is not a SQLite database",
    ] {
        assert!(run.out.contains(want), "no {want:?} in {}", run.out);
    }
    let old = Home::new();
    std::fs::create_dir_all(old.path(".t3/userdata")).unwrap();
    rusqlite::Connection::open(old.path(".t3/userdata/statev2.sqlite"))
        .unwrap()
        .execute_batch("create table other(x)")
        .unwrap();
    let run = old.run(&["cart"]);
    assert!(run.out.contains("unknown layout"), "{}", run.out);
}

#[test]
fn archives_and_further_roots_are_searched() {
    let home = shop();
    let old = claude("/work/old", &["cart of 2029"]);
    home.write("attic/2029/a1.jsonl.zst", zstd::encode_all(old.as_bytes(), 3).unwrap());
    home.write("attic/s1.jsonl", claude("/work/shop", &["Why is the cart empty after login?"]));
    home.write("work-profile/projects/p/w1.jsonl", claude("/work/other", &["cart in another profile"]));
    home.config(
        "[sources.claude]\nroots = [\"~/work-profile\"]\n[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n",
    );
    let v = home.json(&["cart"]);
    let mut names = titles(&v);
    names.sort();
    assert_eq!(names, ["claude:a1", "claude:s1", "claude:w1"]);
    let by = |id: &str| v["conversations"].as_array().unwrap().iter().find(|c| c["ref"] == id).unwrap().clone();
    assert_eq!((&by("claude:a1")["archived"], &by("claude:a1")["resume"]), (&json!(true), &json!(null)));
    assert_eq!(by("claude:w1")["resume"]["env"]["CLAUDE_CONFIG_DIR"], home.path("work-profile").display().to_string());
    assert_eq!(home.run(&["show", "claude:a1"]).code, 0);
    let mut live = titles(&home.json(&["--archived", "exclude", "cart"]));
    live.sort();
    assert_eq!(live, ["claude:s1", "claude:w1"]);
}

#[test]
fn a_tool_from_the_config_is_searched_like_any_other() {
    let home = Home::new();
    home.write("notes/a.jsonl", r#"{"chat":"n1","who":"human","body":{"text":"cart notes"},"at":1893456000}"#);
    home.config(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nresume = \"notes open {id}\"\nlink = \"notes://{id}\"\n\
         fields = { id = \"chat\", role = \"who\", text = \"body.text\", time = \"at\" }\n",
    );
    let v = home.json(&["cart"]);
    assert_eq!(v["conversations"][0]["ref"], "notes:n1");
    assert_eq!(v["conversations"][0]["link"], "notes://n1");
    assert_eq!(v["conversations"][0]["resume"]["argv"], json!(["notes", "open", "n1"]));
    assert_eq!(v["conversations"][0]["hits"][0]["time"], "2030-01-01T00:00:00.000Z");
}

#[test]
fn show_prints_the_messages_around_a_hit() {
    let home = Home::new();
    home.claude("s1", "/w", &["zero", "one", "two", "three", "four"]);
    let run = home.run(&["show", "claude:s1@3", "-C", "1"]);
    assert_eq!(run.code, 0, "{run:?}");
    assert!(run.out.contains("… 1 earlier messages") && run.out.contains("… 1 later messages"));
    assert!(run.out.contains("> 2030-01-02 10:02 UTC  you  @3\ntwo"), "{}", run.out);
    assert!(!run.out.contains("zero\n\n") && !run.out.contains("four"));
    assert_eq!(home.run(&["show", "claude:s1@99"]).code, 1);
    assert_eq!(home.run(&["show", "claude:none"]).code, 1);
    assert_eq!(home.run(&["show", "nonsense"]).code, 2);
}

#[test]
fn control_characters_never_reach_the_terminal() {
    let home = Home::new();
    home.claude("s1", "/w\u{1b}[31m", &["cart \u{1b}]0;owned\u{7}\u{1b}[2J \u{9b}31m \u{202e}text\r\u{8}"]);
    for args in [&["cart"][..], &["show", "claude:s1"], &["--json", "cart"], &["--json", "show", "claude:s1"]] {
        let run = home.run(args);
        assert_eq!(run.code, 0);
        assert!(run.out.chars().all(|c| !c.is_control() || c == '\n'), "{args:?} {:?}", run.out);
        assert!(!run.out.contains("owned") && !run.out.contains('\u{202e}'));
    }
}

#[test]
fn nothing_in_the_home_folder_changes() {
    let home = shop();
    t3(&home, "human");
    let before = snapshot(home.dir.path());
    for args in [&["cart"][..], &["sources"], &["show", "t3code:t1"], &["config", "show"], &["config", "check"]] {
        assert_eq!(home.run(args).code, 0, "{args:?}");
    }
    assert!(before == snapshot(home.dir.path()), "a file was added, changed or removed");
}

#[test]
fn sources_say_what_is_there_and_what_cannot_be_read() {
    let home = shop();
    home.write(".gemini/antigravity/x", "");
    home.write(".t3/userdata/state.sqlite", "");
    let run = home.run(&["doctor"]);
    assert_eq!(run.code, 0);
    assert!(run.out.contains("claude  Claude Code: 2 conversations, 4 messages in 2 files"), "{}", run.out);
    assert!(run.out.contains("CANNOT READ: Antigravity") && run.out.contains("older T3 Code"), "{}", run.out);
    assert_eq!(Home::new().run(&["sources"]).code, 3);
}

#[test]
fn config_commands_explain_themselves() {
    let home = shop();
    home.config("[search]\nlimit = 3\nhit = 2\n");
    let run = home.run(&["config", "check"]);
    assert_eq!(run.code, 2);
    assert!(run.err.contains("line 3") && run.err.contains("hit"), "{}", run.err);
    assert_eq!(home.run(&["cart"]).code, 2, "a search must not run with half a config");
    home.config("[search]\nlimit = 3\n");
    let run = home
        .command(&["config", "show", "--set", "search.hits=2"])
        .env("THREADGREP_SEARCH_DAYS", "9")
        .output()
        .unwrap();
    let out = String::from_utf8(run.stdout).unwrap();
    for want in [
        "limit = 3  # config file, line 2",
        "hits = 2  # flag, --set search.hits",
        "days = 9  # environment, THREADGREP_SEARCH_DAYS",
        "role = \"any\"  # default",
    ] {
        assert!(out.contains(want), "no {want:?} in {out}");
    }
    home.config(&home.run(&["config", "example"]).out);
    assert_eq!(home.run(&["config", "check"]).code, 0);
}

#[test]
fn a_closed_pipe_is_not_an_error() {
    let home = shop();
    let exe = env!("CARGO_BIN_EXE_threadgrep");
    let mut sh = std::process::Command::new("sh");
    sh.arg("-c")
        .arg(format!("'{exe}' cart | true"))
        .env_clear()
        .env("HOME", home.dir.path())
        .env("PATH", "/usr/bin:/bin");
    let out = sh.output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
}
