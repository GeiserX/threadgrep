//! The binary on one computer.

mod common;
use common::{Home, claude, snapshot, t3};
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
    let normal = "loose.subagents=false";
    assert_eq!(home.run(&["--set", normal, "cart"]).code, 1);
    assert_eq!(home.run(&["--set", normal, "--source", "claude", "cart"]).code, 1);
    // The second search may show it, and says what it is.
    let v = home.json(&["cart"]);
    assert_eq!(
        (&v["conversations"][0]["weak"], &v["conversations"][0]["subagent"]),
        (&json!(true), &json!(true)),
        "{v:#}"
    );
    assert_eq!(titles(&home.json(&["--subagents", "cart"])).len(), 1);
}

#[test]
fn a_thread_archived_in_one_tool_is_archived_in_the_other() {
    let home = shop();
    t3(&home, "human");
    assert_eq!(home.run(&["--archived", "exclude", "cart"]).code, 0, "the control");
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch("update orchestration_v2_projection_threads set archived_at = '2030-01-03'").unwrap();
    assert_eq!(home.run(&["--archived", "exclude", "cart"]).code, 1);
}

#[test]
fn two_sources_can_read_the_same_file() {
    let home = Home::new();
    rusqlite::Connection::open(home.path("app.db"))
        .unwrap()
        .execute_batch("create table a(t); insert into a values('walrus in a'); create table b(t); insert into b values('walrus in b')")
        .unwrap();
    let source = |id: &str, table: &str| {
        format!(
            "[custom.{id}]\nkind = \"sqlite\"\nroots = [\"~/app.db\"]\n\
             query = \"select 'x@y' id, 'user' role, t text from {table}\"\n"
        )
    };
    home.config(&(source("one", "a") + &source("two", "b")));
    let mut got = titles(&home.json(&["walrus"]));
    got.sort();
    assert_eq!(got, ["one:x@y", "two:x@y"]);
    // An id with an @ opens with and without a message.
    assert_eq!(home.run(&["show", "two:x@y"]).code, 0);
    assert_eq!(home.run(&["show", "two:x@y@1"]).code, 0);
}

#[test]
fn a_folder_can_be_relative() {
    let home = Home::new();
    let shop = home.dir.path().canonicalize().unwrap().join("shop");
    std::fs::create_dir_all(shop.join("sub")).unwrap();
    home.claude("s", shop.to_str().unwrap(), &["walrus"]);
    let run = |dir: &str, folder: &str| {
        home.command(&["walrus", "--folder", folder]).current_dir(home.path(dir)).output().unwrap().status.code()
    };
    assert_eq!([run("shop", "."), run("shop/sub", "../"), run("shop", "./sub")], [Some(0), Some(0), Some(1)]);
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
        .arg(format!("{{ '{exe}' cart; echo \"code $?\" >&2; }} | true"))
        .env_clear()
        .env("HOME", home.dir.path())
        .env("PATH", "/usr/bin:/bin");
    let out = sh.output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stderr), "code 0\n");
}

#[test]
fn every_tool_names_the_conversation_it_runs_in() {
    let home = shop();
    let id = "00000000-0000-4000-8000-000000000001";
    home.write(
        &format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{id}.jsonl"),
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"zeppelin"}]}}"#,
    );
    let code =
        |query: &str, var: &str, value: &str| home.command(&[query]).env(var, value).output().unwrap().status.code();
    assert_eq!((code("zeppelin", "X", id), code("zeppelin", "CODEX_THREAD_ID", id)), (Some(0), Some(1)));
    t3(&home, "human");
    // The Claude session of the thread is the same conversation.
    assert_eq!((code("cart", "X", "t1"), code("cart", "T3CODE_THREAD_ID", "t1")), (Some(0), Some(1)));
}

#[test]
fn sources_and_files_can_be_switched_off() {
    let home = shop();
    home.config("[sources.claude]\nenabled = false\n");
    assert_eq!(home.run(&["cart"]).code, 3);
    home.config("[sources.claude]\nexclude_files = [\"projects/*/s1.jsonl\"]\n");
    assert_eq!((home.run(&["cart"]).code, home.run(&["tomato"]).code), (1, 0));
}

#[test]
fn days_count_back_from_now() {
    let home = Home::new();
    let old = claude("/w", &["cart"]);
    home.write(".claude/projects/p/old.jsonl", old.replace("2030-01-02", "2020-01-02"));
    home.write(".claude/projects/p/new.jsonl", old);
    assert_eq!(home.json(&["cart"])["conversations"].as_array().unwrap().len(), 2);
    assert_eq!(titles(&home.json(&["--days", "30", "cart"])), ["claude:new"]);
}

#[test]
fn the_text_marks_what_is_special() {
    let home = Home::new();
    home.claude("s1", "/w", &["cart one", "cart two", "cart three", "cart four", "cart five"]);
    home.write(
        ".codex/archived_sessions/rollout-2030-01-05T10-00-00-c1.jsonl",
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"old cart"}]}}"#,
    );
    let run = home.run(&["cart"]);
    assert!(run.out.contains("+2 more matching messages") && run.out.contains("(archived)"), "{}", run.out);
    assert!(!run.out.contains('\u{1b}'));
    assert!(home.run(&["--color", "always", "cart"]).out.contains('\u{1b}'));
    assert_eq!(home.json(&["cart"])["version"], 1);
    assert_eq!(home.json(&["show", "claude:s1"])["version"], 1);
}

#[test]
fn a_custom_source_in_two_folders_keeps_its_files_apart() {
    let home = Home::new();
    for part in ["red", "blue"] {
        home.write(&format!("notes/{part}/log.jsonl"), format!(r#"{{"who":"user","text":"cart in {part}"}}"#));
    }
    home.config(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nfields = { role = \"who\", text = \"text\" }\n",
    );
    let mut found = titles(&home.json(&["cart"]));
    found.sort();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(home.run(&["show", &found[0]]).out.contains("cart in blue"), "{found:?}");
}

#[test]
fn a_damaged_thread_does_not_hide_the_others() {
    let home = Home::new();
    t3(&home, "human");
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(
        "insert into orchestration_v2_projection_threads values('t3', 7, x'ff00', null, null, 5);
         insert into orchestration_v2_projection_messages values('m9', 't3', x'00', 12, x'ff');",
    )
    .unwrap();
    let run = home.run(&["cart empty"]);
    assert!(run.code == 0 && run.out.contains("t3code:t1"), "{run:?}");
}

#[test]
fn the_same_counted_id_in_two_profiles_is_two_conversations() {
    let home = Home::new();
    for (root, said) in [(".config/goose", "cart in red"), ("work", "cart in blue")] {
        home.write(
            &format!("{root}/sessions/20300102_1.jsonl"),
            format!(
                "{{\"working_dir\":\"/w\",\"description\":\"\"}}\n{{\"role\":\"user\",\"created\":1893578400,\"content\":[{{\"type\":\"text\",\"text\":\"{said}\"}}]}}\n"
            ),
        );
    }
    home.config("[sources.goose]\nroots = [\"~/work\"]\n");
    each_can_be_opened(&home, "goose:20300102_1");
}

/// Both conversations with this id are found under a name of their own, and
/// that name opens the right one.
fn each_can_be_opened(home: &Home, name: &str) {
    let found = home.json(&["cart"]);
    let refs = titles(&found);
    assert!(refs.len() == 2 && refs[0] != refs[1], "{refs:?}");
    for c in found["conversations"].as_array().unwrap() {
        let (own, hit) = (c["ref"].as_str().unwrap(), &c["hits"][0]);
        assert!(own.starts_with(&format!("{name}~")), "{own}");
        for reference in [own, hit["ref"].as_str().unwrap()] {
            let shown = home.json(&["show", reference]);
            assert_eq!(shown["ref"], own);
            assert_eq!(shown["messages"][0]["text"], hit["text"]);
        }
    }
    let both = home.run(&["show", name]);
    assert_eq!(both.code, 2, "{both:?}");
    assert!(refs.iter().all(|r| both.err.contains(r.as_str())), "{both:?}");
}

const NOTES: &str =
    "[custom.n]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nfields = { id = \"id\", role = \"who\", text = \"text\" }\n";

#[test]
fn two_files_with_one_id_are_two_conversations() {
    let home = Home::new();
    home.config(NOTES);
    for part in ["red", "blue"] {
        home.write(&format!("notes/{part}.jsonl"), format!(r#"{{"id":"1","who":"user","text":"cart in {part}"}}"#));
    }
    each_can_be_opened(&home, "n:1");
    let both = titles(&home.json(&["cart"]));
    for (omit, keep) in [(&both[0], &both[1]), (&both[1], &both[0])] {
        let rule = format!("search.exclude_conversations={}", json!([omit]));
        for query in ["cart", "recent"] {
            assert_eq!(titles(&home.json(&["--set", &rule, query])), std::slice::from_ref(keep));
        }
    }
    assert!(titles(&home.json(&["--set", r#"search.exclude_conversations=["n:1"]"#, "cart"])).is_empty());
}

#[test]
fn an_id_can_end_like_a_mark() {
    let home = Home::new();
    home.config(NOTES);
    home.write("notes/a.jsonl", r#"{"id":"1~0123abcd","who":"user","text":"cart"}"#);
    assert_eq!(titles(&home.json(&["cart"])), ["n:1~0123abcd"]);
    assert_eq!(home.json(&["show", "n:1~0123abcd@1"])["ref"], "n:1~0123abcd");
}

#[test]
fn a_requested_source_that_is_not_here_is_named() {
    let home = shop();
    let run = home.run(&["--source", "claude", "--source", "goose", "cart"]);
    assert!(run.code == 0 && run.out.contains("claude:s1"), "{run:?}");
    assert!(run.out.contains("goose: was not searched"), "{run:?}");
    assert!(!run.out.contains("claude: was not searched"), "{run:?}");
    let found = home.json(&["--source", "claude", "--source", "goose", "cart"]);
    let warnings = found["hosts"][0]["coverage"]["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w["source"] == "goose"), "{warnings:?}");
}

#[test]
fn what_went_wrong_is_told_when_there_is_nothing_to_search() {
    let home = Home::new();
    home.config("[sources.claude]\nroots = [\"~/gone\"]\n");
    let run = home.run(&["--source", "claude", "cart"]);
    assert_eq!(run.code, 3, "{run:?}");
    assert!(run.out.contains("no conversation store found"), "{run:?}");
    assert!(run.out.contains("root") && run.out.contains("claude: was not searched"), "{run:?}");
    let host = &home.json(&["--source", "claude", "cart"])["hosts"][0];
    assert!(host["warnings"].as_array().unwrap().len() >= 2, "{host:#}");
}

/// A restored or copied file can be older than the messages in it.
#[test]
fn an_old_file_time_does_not_hide_a_newer_message() {
    let home = Home::new();
    let file = home.claude("s1", "/w", &["the cart is empty"]);
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    std::fs::File::options().write(true).open(file).unwrap().set_modified(old).unwrap();
    assert_eq!(titles(&home.json(&["--since", "2024-01-01", "cart"])), ["claude:s1"]);
}

#[test]
fn the_title_of_the_thread_that_drives_a_conversation_finds_it() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["a lantern"]);
    t3(&home, "human");
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute("update orchestration_v2_projection_threads set title = 'Zeppelin garden'", []).unwrap();
    drop(db);
    let found = home.json(&["--source", "claude", "zeppelin"]);
    assert_eq!(titles(&found), ["claude:s1"]);
    assert_eq!(found["conversations"][0]["title"], "Zeppelin garden");
    assert_eq!(home.json(&["show", "claude:s1"])["title"], "Zeppelin garden");
}

#[test]
fn damaged_messages_of_a_thread_are_counted() {
    let home = Home::new();
    t3(&home, "human");
    let run = home.run(&["cart empty"]);
    assert!(run.out.contains("t3code:t1") && run.out.contains("t3code: messages are damaged"), "{run:?}");
}

#[test]
fn archives_of_the_other_tools_can_be_compressed() {
    use std::io::Write;
    let home = Home::new();
    let zip = |text: &str| {
        let mut z = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        z.write_all(text.as_bytes()).unwrap();
        z.finish().unwrap()
    };
    let id = "11111111-2222-4333-8444-555555555555";
    let session = json!({"sessionId": id, "title": "T", "workspaceDirectory": "/w",
        "history": [{"message": {"role": "user", "content": "a cart in continue"}}]});
    home.write(&format!("attic/continue/{id}.json.gz"), zip(&session.to_string()));
    let logs = json!([{"sessionId": "g1", "messageId": 0, "type": "user", "message": "a cart in gemini",
        "timestamp": "2030-01-02T10:00:00.000Z"}]);
    home.write("attic/gemini/x/logs.json.gz", zip(&logs.to_string()));
    home.config(
        "[[archives]]\npath = \"~/attic/continue\"\nsource = \"continue\"\n[[archives]]\npath = \"~/attic/gemini\"\nsource = \"gemini\"\n",
    );
    let mut found = titles(&home.json(&["--archived", "include", "cart"]));
    found.sort();
    assert_eq!(found, [format!("continue:{id}"), "gemini:g1".into()]);
}

#[test]
fn a_date_filter_looks_into_a_file_whose_times_are_beside_it() {
    let home = Home::new();
    let dir = ".kimi/sessions/00000000000000000000000000000000/s1";
    let context = home.write(&format!("{dir}/context.jsonl"), "{\"role\":\"user\",\"content\":\"cart\"}\n");
    let now = std::time::SystemTime::now();
    let when = now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    home.write(
        &format!("{dir}/wire.jsonl"),
        format!("{{\"timestamp\":{when}.0,\"message\":{{\"type\":\"TurnBegin\",\"payload\":{{\"user_input\":\"cart\"}}}}}}\n"),
    );
    let long_ago = now - std::time::Duration::from_secs(90 * 86_400);
    std::fs::File::options().write(true).open(context).unwrap().set_modified(long_ago).unwrap();
    assert_eq!(titles(&home.json(&["--days", "2", "cart"])), ["kimi:s1"]);
}

#[test]
fn a_subagent_has_no_command_to_continue_it() {
    let home = shop();
    home.write(".claude/projects/p/s1/subagents/agent-x.jsonl", claude("/work/shop", &["submarine"]));
    let v = home.json(&["--subagents", "submarine"]);
    assert_eq!(
        (&v["conversations"][0]["ref"], &v["conversations"][0]["resume"]),
        (&json!("claude:agent-x"), &json!(null))
    );
}

#[test]
fn the_best_messages_are_kept_however_many_match() {
    let home = Home::new();
    let said: Vec<String> = (0..50).map(|i| format!("cart {}", "filler ".repeat(400 - 8 * i))).collect();
    home.claude("s1", "/w", &said.iter().map(String::as_str).collect::<Vec<_>>());
    let v = home.json(&["cart"]);
    let hits = v["conversations"][0]["hits"].as_array().unwrap();
    // The user speaks in every second message, and the last ones are the shortest.
    assert_eq!(
        hits.iter().map(|h| h["ref"].as_str().unwrap()).collect::<Vec<_>>(),
        ["claude:s1@49", "claude:s1@47", "claude:s1@45"]
    );
    assert!(hits.iter().all(|h| h["text"].as_str().unwrap().starts_with("cart")));
    assert_eq!(v["conversations"][0]["more"], 47);
}

#[test]
fn one_pattern_covers_all_profiles() {
    let home = Home::new();
    for (profile, id) in [("one", "p1"), ("two", "p2")] {
        home.write(&format!("profiles/{profile}/claude/projects/p/{id}.jsonl"), claude("/w", &["a lantern"]));
    }
    home.write("profiles/three/notes.txt", "nothing");
    home.write("profiles/file", "nothing");
    home.config("[sources.claude]\nroots = [\"~/profiles/*/claude\"]\n[[archives]]\npath = \"~/attic-?\"\nsource = \"claude\"\n");
    home.write("attic-1/old.jsonl", claude("/w", &["a lantern"]));
    let v = home.json(&["lantern"]);
    let mut names: Vec<_> = v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].to_string()).collect();
    names.sort();
    assert_eq!(names, ["\"claude:old\"", "\"claude:p1\"", "\"claude:p2\""]);
    assert!(!home.run(&["lantern"]).out.contains("WARNING"));
    let one = v["conversations"].as_array().unwrap().iter().find(|c| c["ref"] == "claude:p1").unwrap();
    assert!(one["resume"]["env"]["CLAUDE_CONFIG_DIR"].as_str().unwrap().ends_with("profiles/one/claude"), "{one}");
    let sources = home.run(&["sources"]).out;
    assert!(sources.contains("profiles/one/claude") && !sources.contains('*'), "{sources}");

    home.config("[sources.claude]\nroots = [\"~/profile/*/claude\"]\n");
    assert!(home.run(&["sources"]).out.contains("no folder matches this root"));
    // A folder can have such a name.
    home.write("a*b/projects/p/star.jsonl", claude("/w", &["a lantern"]));
    home.write("axb/projects/p/other.jsonl", claude("/w", &["a lantern"]));
    home.config("[sources.claude]\nroots = [\"~/a*b\"]\n");
    let v = home.json(&["lantern"]);
    assert_eq!(
        (v["conversations"].as_array().unwrap().len(), &v["conversations"][0]["ref"]),
        (1, &"claude:star".into())
    );
}

#[test]
fn sources_say_how_to_name_another_folder() {
    let out = shop().run(&["sources"]).out;
    assert!(out.contains("[sources.t3code]") && out.contains("roots = ["), "{out}");
}

#[test]
fn a_command_name_can_be_searched() {
    let home = Home::new();
    home.claude("s1", "/w", &["the config is wrong"]);
    assert!(home.run(&["search", "config"]).out.contains("claude:s1"));
    assert!(home.run(&["--help"]).out.contains("threadgrep search config"));
}

/// Without a weight for what the user typed, all of it scores the same. The hit that is
/// shown must be one whose text was kept.
#[test]
fn the_only_hit_has_a_text_when_all_score_the_same() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &[&format!("a lantern {}", "and more words ".repeat(20)), "yes", "a lantern"]);
    home.config("[search]\nhits = 1\n[scoring]\nuser_boost = 0.0\n");
    let run = home.run(&["--json", "lantern"]);
    let v: serde_json::Value = serde_json::from_str(&run.out).unwrap();
    assert!(v["conversations"][0]["hits"][0]["text"].as_str().unwrap().contains("lantern"), "{v:#}");
}
