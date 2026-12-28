//! A database can be a link to a file on another disk. SQLite keeps the newest rows in a log
//! beside the real file, and the rules of `serve` count for them too.
#![cfg(unix)]

mod common;

use common::Home;
use rusqlite::Connection;
use serde_json::json;

const LIST: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";

/// A live database that a link in the folder of the tool leads to.
fn linked(home: &Home, at: &str, tables: &str) -> Connection {
    let real = home.write(&format!("disk/{}", at.replace('/', "-")), "");
    let link = home.path(at);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, link).unwrap();
    let db = Connection::open(real).unwrap();
    db.execute_batch(&format!("pragma journal_mode = wal; {tables} pragma wal_checkpoint(truncate);")).unwrap();
    db
}

/// The title and the archive of a thread are in another database than its text.
fn zed(home: &Home) -> Connection {
    let thread = json!({"title": "Cart", "messages": [{"User": {"id": "u1", "content": [{"Text": "a lantern"}]}}],
        "updated_at": "2030-01-02T10:00:00Z", "version": "0.3.0"});
    let threads = Connection::open(home.write(".local/share/zed/threads/threads.db", "")).unwrap();
    threads
        .execute_batch(&format!(
            "create table threads(id text primary key, summary text not null, updated_at text not null,
               data_type text not null, data blob not null);
             insert into threads values('z1', 'Cart', '2030-01-02T10:00:00+00:00', 'json', '{thread}');"
        ))
        .unwrap();
    linked(
        home,
        ".local/share/zed/db/0-stable/db.sqlite",
        "create table sidebar_threads(thread_id blob primary key, session_id text, title text, archived integer,
           folder_paths text, folder_paths_order text, title_override text);
         insert into sidebar_threads values(x'01', 'z1', 'Cart', 0, '/w', '0', null);",
    )
}

/// The session and its text are in files, and the database beside them knows what is archived.
fn opencode(home: &Home) -> Connection {
    let at = ".local/share/opencode/storage";
    let time = json!({"created": 1893456000000i64, "updated": 1893456000000i64});
    let session = json!({"id": "s1", "directory": "/w", "title": "Cart", "version": "1", "time": time});
    home.write(&format!("{at}/session/p/s1.json"), session.to_string());
    let message = json!({"id": "m1", "sessionID": "s1", "role": "user", "time": time});
    home.write(&format!("{at}/message/s1/m1.json"), message.to_string());
    let part = json!({"id": "p1", "messageID": "m1", "sessionID": "s1", "type": "text", "text": "a lantern"});
    home.write(&format!("{at}/part/m1/p1.json"), part.to_string());
    linked(
        home,
        ".local/share/opencode/opencode.db",
        "create table session(id text primary key, project_id text, parent_id text, directory text, title text,
           time_created integer, time_updated integer, time_archived integer);
         create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
         create table part(id text primary key, message_id text, session_id text, time_created integer,
           time_updated integer, data text);
         insert into session values('s1', 'global', null, '/w', 'Cart', 1893456000000, 1893456000000, null);",
    )
}

/// An old session file. Goose imports it into the database later.
fn goose(home: &Home) -> Connection {
    let head = json!({"working_dir": "/w", "description": "Cart", "message_count": 1});
    let said = json!({"role": "user", "created": 1893456000, "content": [{"type": "text", "text": "a lantern"}]});
    home.write(".local/share/goose/sessions/s1.jsonl", format!("{head}\n{said}\n"));
    linked(
        home,
        ".local/share/goose/sessions/sessions.db",
        "create table sessions(id text primary key, name text, description text, working_dir text, archived_at text);
         create table messages(id integer primary key, session_id text, role text, content_json text,
           created_timestamp integer);",
    )
}

fn t3(home: &Home) -> Connection {
    linked(
        home,
        ".t3/userdata/statev2.sqlite",
        "create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(thread_id text primary key, project_id text,
           title text, archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(message_id text primary key, thread_id text,
           role text, created_at text, payload_json text);
         create table orchestration_v2_projection_provider_threads(thread_id text, driver text, payload_json text);
         insert into projection_projects values('p', '/w');
         insert into orchestration_v2_projection_threads values('root', 'p', 'Cart', null, null, '{}');
         insert into orchestration_v2_projection_messages
           values('m1', 'root', 'user', '2030-01-02T10:00:00Z', '{\"text\": \"a lantern\"}');",
    )
}

#[test]
fn the_rules_count_for_what_is_only_in_the_log_of_a_linked_database() {
    type Case<'a> = (&'a str, fn(&Home) -> Connection, &'a [&'a str], &'a str);
    let list: &[&str] = &["--exclude-file", "list.toml"];
    let cases: [Case; 8] = [
        ("zed, a word", zed, list, "update sidebar_threads set title_override = 'Juniper Bay'"),
        ("zed, a folder", zed, list, "update sidebar_threads set folder_paths = '/w/Juniper Bay'"),
        ("zed, archived", zed, &["--no-archive"], "update sidebar_threads set archived = 1"),
        ("opencode, archived", opencode, &["--no-archive"], "update session set time_archived = 1"),
        ("opencode, a word", opencode, list, "update session set title = 'Juniper Bay'"),
        (
            "goose, archived",
            goose,
            &["--no-archive"],
            "insert into sessions values('s1', 'Cart', 'Cart', '/w', '2030-01-02');
             insert into messages values(1, 's1', 'user', '[{\"type\": \"text\", \"text\": \"a lantern\"}]', 1893456000);",
        ),
        (
            "t3code, a word",
            t3,
            list,
            "insert into orchestration_v2_projection_messages values('m2', 'root', 'user', '2030-01-02T10:00:05Z',
               '{\"text\": \"in Juniper Bay\"}')",
        ),
        (
            "t3code, archived",
            t3,
            &["--no-archive"],
            "update orchestration_v2_projection_threads set archived_at = '2030-01-02'",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, make, rules, change) in cases {
        let home = Home::new();
        let list = home.write("list.toml", LIST);
        let rules: Vec<&str> =
            rules.iter().map(|r| if *r == "list.toml" { list.to_str().unwrap() } else { r }).collect();
        let db = make(&home);
        let ask = |ask: serde_json::Value| home.serve(&rules, ask.to_string().as_bytes()).0;
        let search = json!({"version": 1, "search": {"queries": ["lantern"]}});
        let before = ask(search.clone());
        let reference = &before["search"]["conversations"][0]["ref"];
        let show = json!({"version": 1, "show": {"ref": reference}});
        assert!(ask(show.clone())["show"].is_object(), "{name}: {before}");
        db.execute_batch(change).unwrap();
        let is_found = ask(search)["search"]["conversations"] != json!([]);
        if is_found || ask(show)["error"]["code"] != "not_found" {
            wrong.push(name);
        }
    }
    assert!(wrong.is_empty(), "shown although the log says that they are hidden: {wrong:?}");
}

type Break = fn(&std::path::Path);

/// What can be in the place of a database that nobody can read.
const BROKEN: [(&str, Break); 8] = [
    ("no database", |at| std::fs::write(at, "hello ".repeat(2000)).unwrap()),
    ("no byte", |at| std::fs::write(at, "").unwrap()),
    ("half a file", |at| std::fs::write(at, b"SQLite format 3\0\x10\0\x01\x01\0\x40\x20\x20half").unwrap()),
    ("no right to read", |at| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(at, "").unwrap();
        std::fs::set_permissions(at, PermissionsExt::from_mode(0o000)).unwrap();
    }),
    ("a folder", |at| std::fs::create_dir(at).unwrap()),
    ("a pipe", |at| assert!(std::process::Command::new("mkfifo").arg(at).status().unwrap().success())),
    ("a link to nowhere", |at| std::os::unix::fs::symlink("/nowhere/x", at).unwrap()),
    ("a link in a circle", |at| std::os::unix::fs::symlink(at, at).unwrap()),
];

type Tool = (&'static str, fn(&Home) -> Connection, &'static str);

const TOOLS: [Tool; 3] = [
    ("zed", zed, ".local/share/zed/db/0-stable/db.sqlite"),
    ("opencode", opencode, ".local/share/opencode/opencode.db"),
    ("goose", goose, ".local/share/goose/sessions/sessions.db"),
];

/// Whether a search and `show` give the conversation, and what the search says beside it.
fn asked(home: &Home, tool: &str, rules: &[&str]) -> (bool, bool, String) {
    let ask = |ask: serde_json::Value| home.serve(rules, ask.to_string().as_bytes()).0;
    let found = ask(json!({"version": 1, "search": {"queries": ["lantern"]}}));
    let reference = if tool == "zed" { "zed:z1".into() } else { format!("{tool}:s1") };
    let shown = ask(json!({"version": 1, "show": {"ref": reference}}));
    let is_shown = shown.to_string().contains("a lantern");
    assert!(is_shown || shown["error"]["code"] == "not_found", "{shown}");
    // The one in another tool stays.
    assert!(found.to_string().contains("another lantern"), "{found}");
    (found.to_string().contains("a lantern"), is_shown, found["search"]["searched"]["warnings"].to_string())
}

/// The database beside the text knows what is archived and what the user called it. When it
/// is there and cannot be read, nobody knows whether a rule hides the conversation.
#[test]
fn a_database_that_cannot_be_read_hides_what_it_knows_more_about() {
    let mut wrong = Vec::new();
    for (tool, make, at) in TOOLS {
        for (what, put) in BROKEN {
            let home = Home::new();
            let list = home.write("list.toml", LIST);
            home.claude("11111111-2222-4333-8444-555555555555", "/w", &["another lantern"]);
            drop(make(&home));
            std::fs::remove_file(home.path(at)).unwrap();
            let without = ["--no-archive", "--no-subagents"].map(|rule| asked(&home, tool, &[rule]));
            assert!(without.iter().all(|w| w.0 && w.1 && w.2 == "[]"), "{tool}: {without:?}");
            put(&home.path(at));
            for rules in [&["--no-archive"][..], &["--no-subagents"], &["--exclude-file", list.to_str().unwrap()]] {
                let (is_found, is_shown, warnings) = asked(&home, tool, rules);
                if is_found || is_shown || !warnings.contains("that it can belong to were left out") {
                    wrong.push(format!("{tool}, {what}, {rules:?}: {is_found} {is_shown} {warnings}"));
                }
            }
            // Without a rule about it, nothing is left out.
            for rules in [&[][..], &["--no-hidden"]] {
                let (is_found, is_shown, _) = asked(&home, tool, rules);
                assert!(is_found && is_shown, "{tool}, {what}, {rules:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The index was made while the database was not there, or while it could be read. It knows
/// nothing about this database, so with it every answer is the one without it.
#[test]
fn a_database_that_cannot_be_read_hides_the_same_with_an_index() {
    let mut homes = Vec::new();
    for (tool, make, at) in TOOLS {
        for (what, put) in BROKEN {
            for was_there in [true, false] {
                let home = Home::new();
                home.write("list.toml", LIST);
                home.claude("11111111-2222-4333-8444-555555555555", "/w", &["another lantern"]);
                drop(make(&home));
                if !was_there {
                    std::fs::remove_file(home.path(at)).unwrap();
                }
                homes.push((home, tool, at, what, put, was_there));
            }
        }
    }
    // Only a file that did not change for two seconds is remembered.
    std::thread::sleep(std::time::Duration::from_millis(2300));
    let mut wrong = Vec::new();
    for (home, tool, at, what, put, was_there) in &homes {
        let list = home.path("list.toml");
        let set = format!("serve.index={}", home.path("index").display());
        let rules = [&["--no-archive"][..], &["--exclude-file", list.to_str().unwrap()]];
        let with = |rules: &[&str]| asked(home, tool, &[rules, &["--set", &set]].concat());
        for rules in rules {
            let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
            let first = home.serve(&[rules, &["--set", &set]].concat(), ask.as_bytes()).0;
            assert!(first.to_string().contains("a lantern"), "the control: {tool}, {what}, {rules:?}: {first}");
        }
        let state = home.run(&["--set", &set, "index", "state"]).out;
        assert!(state.contains(": 1 transcripts, "), "the control, the index is made: {state}");
        let _ = std::fs::remove_file(home.path(at));
        put(&home.path(at));
        for rules in rules {
            let (got, want) = (with(rules), asked(home, tool, rules));
            if got != want || got.0 || got.1 || !got.2.contains("that it can belong to were left out") {
                wrong.push(format!("{tool}, {what}, was there: {was_there}, {rules:?}: {got:?} and not {want:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Zed keeps its sidebar in another folder, which can be a link to a disk that is not there.
#[test]
fn a_folder_of_the_sidebar_that_leads_nowhere_hides_the_threads() {
    let home = Home::new();
    let list = home.write("list.toml", LIST);
    home.claude("11111111-2222-4333-8444-555555555555", "/w", &["another lantern"]);
    drop(zed(&home));
    let folder = home.path(".local/share/zed/db");
    std::fs::remove_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink("/nowhere/db", folder).unwrap();
    for rules in [&["--no-archive"][..], &["--exclude-file", list.to_str().unwrap()]] {
        let (is_found, is_shown, _) = asked(&home, "zed", rules);
        assert!(!is_found && !is_shown, "{rules:?}");
    }
}

/// T3 Code knows what is archived, a subagent or not typed in the sessions of the tools that
/// it runs. A database of it that is there and cannot be read is not the same as none.
#[test]
fn a_database_of_t3_code_that_cannot_be_read_hides_what_it_can_run() {
    let session = "11111111-2222-4333-8444-555555555555";
    let at = ".t3/userdata/statev2.sqlite";
    let mut places: Vec<(String, Break, &str)> =
        BROKEN.iter().map(|(what, put)| ((*what).to_owned(), *put, at)).collect();
    let nowhere = BROKEN.iter().find(|(what, _)| *what == "a link to nowhere").unwrap().1;
    places.push(("the folder leads nowhere".into(), nowhere, ".t3/userdata"));
    places.push(("the root leads nowhere".into(), nowhere, ".t3"));
    let mut wrong = Vec::new();
    for (what, put, at) in places {
        let home = Home::new();
        let list = home.write("list.toml", LIST);
        std::fs::create_dir(home.path("w")).unwrap();
        let folder = home.path("w").canonicalize().unwrap();
        home.claude(session, folder.to_str().unwrap(), &["a lantern"]);
        // T3 Code does not run Goose.
        drop(goose(&home));
        std::fs::remove_file(home.path(".local/share/goose/sessions/sessions.db")).unwrap();
        let ask = |rules: &[&str], ask: serde_json::Value| home.serve(rules, ask.to_string().as_bytes()).0;
        let search = json!({"version": 1, "search": {"queries": ["lantern"]}});
        let show = |name: &str| json!({"version": 1, "show": {"ref": name}});
        let claude = format!("claude:{session}");
        let rules: [&[&str]; 5] = [
            &["--no-archive"],
            &["--no-subagents"],
            &["--no-hidden"],
            &["--only-under", folder.to_str().unwrap()],
            &["--exclude-file", list.to_str().unwrap()],
        ];
        for rules in rules {
            let found = ask(rules, search.clone()).to_string();
            assert!(found.contains(&claude) && !found.contains("could not be read"), "{rules:?}: {found}");
        }
        std::fs::create_dir_all(home.path(at).parent().unwrap()).unwrap();
        put(&home.path(at));
        for (number, rules) in rules.into_iter().enumerate() {
            let (found, shown) = (ask(rules, search.clone()), ask(rules, show(&claude)));
            let is_right = if number == 4 {
                found["error"]["code"] == "broken" && shown["error"]["code"] == "broken"
            } else {
                let found = found.to_string();
                let is_other_there = rules[0] == "--only-under" || found.contains("goose:s1");
                !found.contains(&claude)
                    && is_other_there
                    && found.contains("were left out")
                    && shown["error"].is_object()
            };
            if !is_right || shown.to_string().contains("a lantern") {
                wrong.push(format!("{what}, {rules:?}: {found} {shown}"));
            }
        }
        // Without a rule about it, nothing is left out.
        assert!(ask(&[], search.clone()).to_string().contains(&claude), "{what}");
        assert!(ask(&[], show(&claude))["show"].is_object(), "{what}");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Tables from another version can say anything. An old Zed has no archive, so it is not here.
#[test]
fn a_database_with_unknown_tables_counts_as_one_that_cannot_be_read() {
    for (tool, make, at) in TOOLS.into_iter().filter(|(tool, ..)| *tool != "zed") {
        let home = Home::new();
        let list = home.write("list.toml", LIST);
        home.claude("11111111-2222-4333-8444-555555555555", "/w", &["another lantern"]);
        drop(make(&home));
        std::fs::remove_file(home.path(at)).unwrap();
        Connection::open(home.path(at)).unwrap().execute_batch("create table notes(id text)").unwrap();
        for rules in [&["--no-archive"][..], &["--no-subagents"], &["--exclude-file", list.to_str().unwrap()]] {
            let (is_found, is_shown, warnings) = asked(&home, tool, rules);
            assert!(!is_found && !is_shown && warnings.contains("were left out"), "{tool}, {rules:?}: {warnings}");
        }
        let (is_found, is_shown, _) = asked(&home, tool, &[]);
        assert!(is_found && is_shown, "{tool}");
    }
}

/// The folder with the text, or the file itself, is a link to another disk. The database that
/// knows what is archived stays in the folder of the tool.
#[test]
fn a_linked_text_is_known_by_the_database_of_the_tool() {
    const MARKS: [(&str, &str, &str); 4] = [
        ("zed", ".local/share/zed/threads", "update sidebar_threads set archived = 1"),
        ("zed", ".local/share/zed/threads/threads.db", "update sidebar_threads set archived = 1"),
        ("opencode", ".local/share/opencode/storage", "update session set time_archived = 1"),
        (
            "goose",
            ".local/share/goose/sessions/s1.jsonl",
            "insert into sessions values('s1', 'Cart', 'Cart', '/w', '2030-01-02');
             insert into messages values(1, 's1', 'user', '[{\"type\": \"text\", \"text\": \"a lantern\"}]', 1893456000);",
        ),
    ];
    let mut wrong = Vec::new();
    for (tool, at, mark) in MARKS {
        let (_, make, database) = TOOLS.into_iter().find(|t| t.0 == tool).unwrap();
        let home = Home::new();
        home.claude("11111111-2222-4333-8444-555555555555", "/w", &["another lantern"]);
        let db = make(&home);
        let far = home.path("far/away").join(std::path::Path::new(at).file_name().unwrap());
        std::fs::create_dir_all(far.parent().unwrap()).unwrap();
        std::fs::rename(home.path(at), &far).unwrap();
        std::os::unix::fs::symlink(&far, home.path(at)).unwrap();
        let open = asked(&home, tool, &["--no-archive"]);
        db.execute_batch(mark).unwrap();
        let archived = asked(&home, tool, &["--no-archive"]);
        std::fs::remove_file(home.path(database)).unwrap();
        std::fs::write(home.path(database), "not a database").unwrap();
        let lost = asked(&home, tool, &["--no-archive"]);
        if !open.0 || !open.1 || archived.0 || archived.1 || lost.0 || lost.1 {
            wrong.push(format!("{at}: open {open:?}, archived {archived:?}, lost {lost:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The database of OpenCode has the session without its text, so there is one conversation.
#[test]
fn a_session_beside_a_linked_database_is_one_conversation() {
    let home = Home::new();
    let _db = opencode(&home);
    let list = home.write("list.toml", LIST);
    for rules in [&[][..], &["--no-archive"], &["--exclude-file", list.to_str().unwrap()]] {
        for reference in ["opencode:s1", "opencode:s1@m1"] {
            let shown = home.serve(rules, json!({"version": 1, "show": {"ref": reference}}).to_string().as_bytes()).0;
            assert!(shown.to_string().contains("a lantern"), "{rules:?}: {shown}");
        }
    }
}

/// The warning for a caller says that this command names what could not be read.
#[test]
fn the_overview_names_what_a_rule_could_not_check() {
    let at = ".t3/userdata/statev2.sqlite";
    let tools = TOOLS.into_iter().chain([("t3code", t3 as fn(&Home) -> Connection, at)]);
    let mut wrong = Vec::new();
    for (tool, make, at) in tools {
        for (what, put) in BROKEN {
            let home = Home::new();
            drop(make(&home));
            std::fs::remove_file(home.path(at)).unwrap();
            put(&home.path(at));
            let said = home.json(&["sources"])["warnings"].to_string();
            if !said.contains(at.rsplit('/').next().unwrap()) {
                wrong.push(format!("{tool}, {what}: {said}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    let home = Home::new();
    let row = "insert into orchestration_v2_projection_provider_threads values('root', cast(x'ff' as text),
        '{\"nativeThreadRef\": {\"nativeId\": \"any\"}}')";
    t3(&home).execute_batch(row).unwrap();
    let said = home.json(&["sources"])["warnings"].to_string();
    assert!(said.contains("(table orchestration_v2_projection_provider_threads)"), "{said}");
}

/// The sidebar of Zed is not one of its stores, so no list of these names it.
#[test]
fn a_locked_database_beside_a_store_is_told_whatever_matches() {
    let answers = ["a lantern", "nowhere"].map(|word| {
        std::thread::spawn(move || {
            let home = Home::new();
            let list = home.write("list.toml", LIST);
            let sidebar = zed(&home);
            let search = json!({"version": 1, "search": {"queries": [word]}}).to_string();
            let ask = || home.serve(&["--exclude-file", list.to_str().unwrap()], search.as_bytes()).0;
            assert_eq!(ask()["search"]["searched"]["incomplete"], false);
            // With a log, a lock keeps nobody from reading.
            sidebar.execute_batch("pragma journal_mode = delete; begin exclusive").unwrap();
            ask()["search"].take()
        })
    });
    let [found, none] = answers.map(|t| t.join().unwrap());
    assert_eq!(found["searched"]["incomplete"], true, "{found}");
    assert_eq!(found, none);
}
