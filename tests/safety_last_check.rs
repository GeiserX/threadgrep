//! Safety tests for the last check of a search: it must not lose or double a
//! result, and it must see a relative that the first read did not see.
//!
//! All names and conversations are invented.

mod common;

use common::Home;
use rusqlite::Connection;
use serde_json::json;
use std::time::{Duration, Instant};

const WORD: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const T3: &str = ".t3/userdata/statev2.sqlite";
const SESSION: &str = "00000000-aaaa-4bbb-8ccc-000000000001";

/// Makes a database of T3 Code with these threads: id, title and text.
fn store(home: &Home, path: &str, threads: &[[&str; 3]]) -> Connection {
    let path = home.path(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.busy_timeout(Duration::from_secs(10)).unwrap();
    db.execute_batch(
        "pragma synchronous = off;
         create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text,
             archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text,
             created_at text, payload_json text);
         create table orchestration_v2_projection_provider_threads(thread_id text, driver text, payload_json text);
         create table side(thread_id text, body text);
         create index m on orchestration_v2_projection_messages(thread_id);
         create index s on side(thread_id);
         insert into projection_projects values('p', '/w/open');",
    )
    .unwrap();
    for [id, title, text] in threads {
        let sql = "insert into orchestration_v2_projection_threads values(?1, 'p', ?2, null, null, '{}')";
        db.execute(sql, [id, title]).unwrap();
        let sql = "insert into orchestration_v2_projection_messages values(?1, ?1, 'user', '2030-01-02T10:00:00Z', ?2)";
        db.execute(sql, [*id, &json!({"text": text}).to_string()]).unwrap();
    }
    db
}

/// The title of each conversation in the answer, in order.
fn titles(home: &Home, rules: &str, more: &[&str]) -> Vec<String> {
    let list = home.write("list.toml", rules).display().to_string();
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "subagents": true, "limit": 100}}).to_string();
    let (v, _) = home.serve(&[&["--exclude-file", list.as_str()], more].concat(), ask.as_bytes());
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let mut all: Vec<String> = all.iter().map(|c| c["title"].as_str().unwrap().to_owned()).collect();
    all.sort();
    all
}

/// Two databases can have the same thread, each with its own text.
#[test]
fn a_thread_in_two_databases_is_found_in_both() {
    let home = Home::new();
    store(&home, T3, &[["t-0", "first", "a lantern one"]]);
    store(&home, "second/userdata/statev2.sqlite", &[["t-0", "second", "a lantern two"]]);
    home.config(&format!("[sources.t3code]\nroots = [{:?}]\n", home.path("second").display().to_string()));
    for rules in [WORD, "folders = [\"/w/none\"]\n"] {
        assert_eq!(titles(&home, rules, &[]), ["first", "second"], "{rules}");
    }
}

/// The rule hides the title of the thread and nothing else, so the session stays.
#[test]
fn a_session_is_found_when_only_the_title_of_its_thread_is_hidden() {
    let home = Home::new();
    let db = store(
        &home,
        T3,
        &[["t-0", "driver Juniper Bay", &format!("a lantern in the thread{}", " and more".repeat(30))]],
    );
    let native = json!({"nativeThreadRef": {"nativeId": SESSION}}).to_string();
    let sql = "insert into orchestration_v2_projection_provider_threads values('t-0', 'claudeAgent', ?1)";
    db.execute(sql, [&native]).unwrap();
    let path = home.claude(SESSION, "/w/open", &["a lantern in claude"]);
    let named = json!({"type": "custom-title", "customTitle": "named cart", "sessionId": SESSION});
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}{named}\n")).unwrap();
    let rules = format!("{WORD}hide = \"messages\"\n");
    let found = titles(&home, &rules, &[]);
    assert!(found.contains(&"a lantern in claude".to_owned()), "{found:?}");
    assert!(!found.contains(&"named cart".to_owned()), "a rule hides the title: {found:?}");
}

/// The subagent moves between a parent with the word and one without it. It says ONE exactly
/// while its parent has the word.
#[test]
#[ignore = "slow"]
fn a_new_parent_with_the_word_hides_the_subagent() {
    let home = Home::new();
    let all = [["t-0", "with", "x Juniper Bay"], ["t-1", "without", "x"], ["t-2", "title TWO", "a lantern"]];
    let db = store(&home, T3, &all);
    let mut wrong = 0;
    // The writer looks at the clock itself. If a request panics, nothing else would stop it.
    let start = Instant::now();
    let is_time = move || start.elapsed() < Duration::from_secs(8);
    std::thread::scope(|s| {
        let writer = s.spawn(move || {
            let mut commits = 0;
            for i in (0..2).cycle().take_while(|_| is_time()) {
                let origin =
                    json!({"lineage": {"parentThreadId": format!("t-{i}"), "relationshipToParent": "subagent"}});
                let title = ["title ONE", "title TWO"][i];
                let sql = "update orchestration_v2_projection_threads set title = ?1, payload_json = ?2
                     where thread_id = 't-2'";
                commits += db.execute(sql, [title, &origin.to_string()]).unwrap();
                std::thread::sleep(Duration::from_millis(7));
            }
            commits
        });
        while is_time() {
            wrong += usize::from(titles(&home, WORD, &["--hide-parents"]).contains(&"title ONE".to_owned()));
        }
        let commits = writer.join().unwrap();
        assert!(commits >= 10, "only {commits} commits prove nothing");
    });
    assert_eq!(wrong, 0);
}
