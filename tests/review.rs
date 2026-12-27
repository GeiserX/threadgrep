//! Rules that a review found to say too much or too little. All names are invented.

mod common;
use common::{Home, claude, whole_t3};
use serde_json::{Value, json};
use std::process::Command;

const MESSAGES: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"\n";

fn search(home: &Home, rules: &str, word: &str, hidden: bool) -> Value {
    let list = home.write("exclude.toml", rules).display().to_string();
    let request =
        json!({"version": 1, "search": {"queries": [word], "limit": 100, "subagents": true, "hidden": hidden}});
    home.serve(&["--exclude-file", &list], request.to_string().as_bytes()).0
}

fn found(home: &Home, rules: &str, word: &str) -> Vec<String> {
    let v = search(home, rules, word, false);
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect()
}

fn show(home: &Home, rules: &str, id: &str, hidden: bool) -> (Value, i32) {
    let list = home.write("exclude.toml", rules).display().to_string();
    let request = json!({"version": 1, "show": {"ref": id, "before": 100, "after": 100, "hidden": hidden}});
    home.serve(&["--exclude-file", &list], request.to_string().as_bytes())
}

fn tool(text: &str) -> String {
    let content = json!([{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": text}}]);
    let message = json!({"role": "assistant", "content": content});
    format!("{}\n", json!({"type": "assistant", "cwd": "/w/shop", "message": message}))
}

/// The second database has a message of the thread and no record of it.
#[test]
fn a_message_without_its_thread_hides_the_thread() {
    let home = Home::new();
    drop(whole_t3(&home, "human"));
    std::fs::create_dir_all(home.path("second/userdata")).unwrap();
    let second = home.path("second/userdata/statev2.sqlite");
    std::fs::copy(home.path(".t3/userdata/statev2.sqlite"), &second).unwrap();
    let db = rusqlite::Connection::open(&second).unwrap();
    db.execute_batch(
        "delete from orchestration_v2_projection_threads; delete from orchestration_v2_projection_messages;
         delete from orchestration_v2_projection_provider_threads;",
    )
    .unwrap();
    home.config("[sources.t3code]\nroots = [\"~/second\"]\n");
    assert_eq!(found(&home, MESSAGES, "cart"), ["t3code:t1"]);
    db.execute_batch(
        "insert into orchestration_v2_projection_messages values('m9','t1','user','2030-01-02T10:04:00.000Z','{\"text\":\"for Juniper Bay\"}');",
    )
    .unwrap();
    assert_eq!(found(&home, MESSAGES, "cart"), [""; 0]);
}

#[test]
fn a_fact_about_the_session_is_not_a_message() {
    let home = Home::new();
    let link = |title: &str| format!("{}\n", json!({"type": "pr-link", "prNumber": 7, "title": title}));
    let said = claude("/w/shop", &["a lantern", "for Juniper Bay", "and a cart"]);
    home.write(".claude/projects/p/s1.jsonl", said.clone() + &link("another"));
    assert_eq!(found(&home, MESSAGES, "lantern"), ["claude:s1"], "one message is hidden");
    home.write(".claude/projects/p/s1.jsonl", said + &link("for Juniper Bay"));
    assert_eq!(found(&home, MESSAGES, "lantern"), [""; 0]);
}

/// The name of the folder is hidden, and the messages stay. The same text as the
/// content of a file is a different thing.
#[test]
fn the_folder_is_known_by_its_field() {
    let home = Home::new();
    let folder = "/w/Juniper Bay";
    let said = claude(folder, &["a lantern", "a cart"]);
    home.write(".claude/projects/p/s1.jsonl", &said);
    assert_eq!(found(&home, MESSAGES, "cart"), ["claude:s1"]);
    let file = json!({"type": "attachment", "attachment": {"type": "file", "filename": "a.txt", "content": folder}});
    home.write(".claude/projects/p/s1.jsonl", format!("{said}{file}\n"));
    assert_eq!(found(&home, MESSAGES, "cart"), [""; 0], "the message with the attachment");
    assert_eq!(found(&home, MESSAGES, "lantern"), ["claude:s1"]);

    home.config(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = { user = [\"me\"], assistant = [] }
fields = { role = \"who\", text = \"text\", folder = \"at.place\" }\n",
    );
    let note = |text: &str, more: &str| {
        format!("{}\n", json!({"who": "me", "text": text, "at": {"place": folder}, "more": more}))
    };
    home.write("notes/n1.jsonl", note("a kettle", "") + &note("a pan", folder));
    assert_eq!(found(&home, MESSAGES, "kettle"), ["notes:n1"]);
    assert_eq!(found(&home, MESSAGES, "pan"), [""; 0]);
}

#[test]
fn text_that_does_not_count_hides_nothing() {
    let home = Home::new();
    home.write(".claude/projects/p/s1.jsonl", claude("/w/shop", &["a lantern"]) + &tool("make for Juniper Bay"));
    home.write(".claude/projects/p/s2.jsonl", claude("/w/shop", &["a lantern"]) + &tool("make for nobody"));
    let term = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
    let off = "hidden_text = false\n".to_owned() + term;
    let both = ["claude:s1", "claude:s2"];
    let sorted = |mut all: Vec<String>| {
        all.sort();
        all
    };
    assert_eq!(sorted(found(&home, term, "lantern")), ["claude:s2"]);
    assert_eq!(sorted(found(&home, &off, "lantern")), both);
    assert_eq!(show(&home, &off, "claude:s1", false).1, 0);
    // A caller who gets tool text does not get the word.
    for text in [search(&home, &off, "make", true).to_string(), show(&home, &off, "claude:s1", true).0.to_string()] {
        assert!(!text.contains("Juniper"), "{text}");
    }
    // Whether the word is only in hidden text or nowhere, the answer is the same.
    let answer = |word: &str| search(&home, &off, word, false).to_string();
    assert_eq!(answer("Juniper"), answer("Hemlock"));
}

/// The same for a source from the config, with a reminder in a typed message and with a tool.
#[test]
fn text_that_does_not_count_hides_nothing_in_a_custom_source() {
    let word = "Juniper Bay";
    let off = format!("hidden_text = false\n[[terms]]\nwords = [\"{word}\"]\n");
    for (role, text) in [("me", format!("q <system-reminder>{word}</system-reminder>")), ("tool", word.to_owned())] {
        for kind in ["jsonl", "sqlite"] {
            let home = Home::new();
            let roles = "roles = { user = [\"me\"], assistant = [] }";
            let how = if kind == "jsonl" {
                home.write(
                    "notes/n1",
                    format!("{}\n{}\n", json!({"who": "me", "text": "a lantern"}), json!({"who": role, "text": text})),
                );
                "fields = { role = \"who\", text = \"text\" }"
            } else {
                let db = rusqlite::Connection::open(home.write("notes/n1", "")).unwrap();
                db.execute_batch("create table n(who text, text text); insert into n values('me', 'a lantern');")
                    .unwrap();
                db.execute("insert into n values(?1, ?2)", [role, &text]).unwrap();
                "query = \"select 'n1' id, who role, text from n order by rowid\""
            };
            home.config(&format!(
                "[custom.notes]\nkind = \"{kind}\"\nroots = [\"~/notes\"]\nfiles = [\"n1\"]\n{roles}\n{how}\n"
            ));
            assert_eq!(found(&home, &off, "lantern"), ["notes:n1"], "{kind} {role}");
            assert_eq!(found(&home, &off.replace("false", "true"), "lantern"), [""; 0], "{kind} {role}");
            let answer = search(&home, &off, "lantern", true).to_string();
            assert!(!answer.contains(word), "{kind} {role}: {answer}");
        }
    }
}

/// Qwen Code can keep a message in a file of its own.
#[test]
fn a_stored_message_is_hidden_alone() {
    let home = Home::new();
    let said = |id: &str, text: &str| {
        let message = json!({"role": "user", "parts": [{"text": text}]});
        json!({"uuid": id, "sessionId": "s1", "timestamp": "2030-01-02T10:00:00Z", "type": "user", "cwd": "/w", "message": message})
    };
    let mut stored = said("b", "a cart");
    stored["note"] = "for Juniper Bay".into();
    let payload = json!({"contentRef": {"resourceId": "m1", "kind": "message"}});
    let event = json!({"type": "system", "subtype": "managed_session_event_v1", "cwd": "/w",
        "managedSession": {"kind": "message.committed", "payload": payload}});
    home.write(".qwen/projects/-w/chats/s1.jsonl", format!("{}\n{event}\n", said("a", "a lantern")));
    home.write(".qwen/projects/-w/resources/s1/message/m1", stored.to_string());
    assert_eq!(found(&home, MESSAGES, "lantern"), ["qwen:s1"]);
    assert_eq!(found(&home, MESSAGES, "cart"), [""; 0]);
}

#[test]
fn the_address_of_a_single_worktree_counts() {
    let home = Home::new();
    let git = |args: &[&str]| {
        let mut c = Command::new("git");
        c.args(["-c", "user.name=a", "-c", "user.email=a@example.com"]).args(args).current_dir(home.path("shop"));
        assert!(
            c.env_remove("XDG_CONFIG_HOME")
                .env("HOME", home.dir.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap()
                .status
                .success(),
            "{args:?}"
        );
    };
    std::fs::create_dir_all(home.path("shop")).unwrap();
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "x"]);
    git(&["worktree", "add", "-q", "../tree"]);
    git(&["config", "extensions.worktreeConfig", "true"]);
    let place = |name: &str| home.path(name).canonicalize().unwrap().display().to_string();
    home.claude("main", &place("shop"), &["a lantern"]);
    home.claude("tree", &place("tree"), &["a lantern"]);
    let rules = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
    assert_eq!(found(&home, rules, "lantern").len(), 2);
    let address = "https://example.com/juniper-bay/x.git";
    git(&["-C", "../tree", "config", "--worktree", "remote.origin.url", address]);
    assert_eq!(found(&home, rules, "lantern"), ["claude:main"]);
    git(&["-C", "../tree", "config", "--worktree", "--unset", "remote.origin.url"]);
    git(&["config", "--worktree", "remote.origin.url", address]);
    assert_eq!(found(&home, rules, "lantern"), ["claude:tree"]);
}

#[test]
fn a_pattern_can_mean_a_single_letter() {
    let home = Home::new();
    home.write(".claude/projects/p/s1.jsonl", claude("/w/shop", &["a lantern"]) + &tool("X"));
    home.write(".claude/projects/p/s2.jsonl", claude("/w/shop", &["a lantern"]) + &tool("Y"));
    assert_eq!(found(&home, "[[terms]]\npatterns = ['^X$']\n", "lantern"), ["claude:s2"]);
}

#[test]
fn a_flag_can_name_a_command_for_the_logins() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["a lantern"]);
    home.claude("s2", "/w/shop", &["a lantern"]);
    let request = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 10, "subagents": true}}).to_string();
    let ask = |login_of: &str| {
        let set = format!("serve.login_of={login_of}");
        home.serve(&["--only-login", "me", "--set", &set], request.as_bytes()).0
    };
    let v = ask(r#"["/bin/echo", "claude:s1 me"]"#);
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    assert_eq!((all.len(), &all[0]["ref"]), (1, &json!("claude:s1")));
    let list = home.write("[logins]", "claude:s2 me\n").display().to_string();
    assert_eq!(ask(&list)["search"]["conversations"][0]["ref"], "claude:s2", "a path stays a path");
}

/// The rules of a request are added to the rules of this side, which are read one time.
#[test]
fn a_request_with_rules_runs_the_login_command_once() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["a lantern"]);
    home.claude("s2", "/w/shop", &["a lantern for Juniper Bay"]);
    let program =
        home.write("logins.sh", "#!/bin/sh\necho run >> \"$HOME/runs\"\necho claude:s1 me\necho claude:s2 me\n");
    let login_of = format!("serve.login_of={}", json!(["/bin/sh", program.display().to_string()]));
    let ask = |rules: &str| {
        let search = json!({"queries": ["lantern"], "limit": 10});
        let request = json!({"version": 1, "rules": rules, "search": search}).to_string();
        let args = ["--allow-caller-rules", "--only-login", "me", "--set", &login_of];
        let v = home.serve(&args, request.as_bytes()).0;
        let runs = std::fs::read_to_string(home.path("runs")).unwrap_or_default().lines().count();
        let _ = std::fs::remove_file(home.path("runs"));
        (v, runs)
    };
    let (v, runs) = ask("[[terms]]\nwords = [\"Juniper Bay\"]\n");
    let refs: Vec<_> = v["search"]["conversations"].as_array().unwrap().iter().map(|c| &c["ref"]).collect();
    assert_eq!((refs, runs), (vec![&json!("claude:s1")], 1), "{v:#}");
    // The caller learns nothing about a command that fails, not even in a later run.
    home.write("logins.sh", "#!/bin/sh\necho run >> \"$HOME/runs\"\nexit 1\n");
    let (v, _) = ask("[[terms]]\nwords = [\"Juniper Bay\"]\n");
    assert_eq!(v["error"], json!({"code": "broken", "message": "a rule of the serving side is not valid"}));
    home.write("logins.sh", "#!/bin/sh\n[ -e \"$HOME/ran\" ] && exit 1\n: > \"$HOME/ran\"\necho claude:s1 me\n");
    let (v, _) = ask("[[terms]]\nwords = [\"Juniper Bay\"]\n");
    assert!(!v.to_string().contains("logins.sh") && v["search"].is_object(), "{v:#}");
    let (v, _) = ask("[[terms]]\nwords = [\"!\"]\n");
    assert_eq!(v["error"]["code"], "bad_request", "{v:#}");
    assert!(v["error"]["message"].as_str().unwrap().starts_with("rules: terms section 1"), "{v:#}");
}
