//! Safety tests for the second check of a T3 Code thread, for what is
//! joined with it or belongs to it.
//!
//! All names and conversations are invented.

mod common;

use common::Home;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const WORD: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const T3: &str = ".t3/userdata/statev2.sqlite";
const SESSION: &str = "00000000-aaaa-4bbb-8ccc-000000000001";

/// `t-0` drives a Claude Code session, and `t-2` is a subagent of `t-1`.
fn store(home: &Home) -> Connection {
    let path = home.path(T3);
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
    for i in 0..24 {
        let id = format!("t-{i}");
        let origin = match i {
            2 => json!({"lineage": {"parentThreadId": "t-1", "relationshipToParent": "subagent"}}),
            _ => json!({}),
        };
        let sql = "insert into orchestration_v2_projection_threads values(?1, 'p', 'title TWO', null, null, ?2)";
        db.execute(sql, [&id, &origin.to_string()]).unwrap();
        let sql = "insert into orchestration_v2_projection_messages
             values(?1, ?1, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern TWO\"}')";
        db.execute(sql, [&id]).unwrap();
        db.execute("insert into side values(?1, 'nothing')", [&id]).unwrap();
    }
    let native = json!({"nativeThreadRef": {"nativeId": SESSION}}).to_string();
    let sql = "insert into orchestration_v2_projection_provider_threads values('t-0', 'claudeAgent', ?1)";
    db.execute(sql, [&native]).unwrap();
    home.claude(SESSION, "/w/open", &["a lantern in claude"]);
    db
}

/// State ONE has the word in a side row of `with_word`, and the thread `shown` says ONE.
fn set(db: &Connection, with_word: &str, shown: &str, is_hidden: bool) {
    let (from, to, word) = if is_hidden { ("TWO", "ONE", "Juniper Bay") } else { ("ONE", "TWO", "nothing") };
    db.execute_batch(&format!(
        "begin immediate;
         update orchestration_v2_projection_threads set title = 'title {to}' where thread_id = '{shown}';
         update orchestration_v2_projection_messages set payload_json = replace(payload_json, '{from}', '{to}')
             where thread_id = '{shown}';
         update side set body = '{word}' where thread_id = '{with_word}'; commit;"
    ))
    .unwrap();
}

/// How many answers have something of the state that is hidden, how many had something of the
/// other one, and how many there were.
fn wrong(with_word: &str, shown: &str, asks: &[Value]) -> (usize, usize, usize) {
    let home = Home::new();
    let db = store(&home);
    let list = home.write("rules.toml", WORD).display().to_string();
    let answer = |ask: &Value| home.serve(&["--exclude-file", &list], ask.to_string().as_bytes()).0.to_string();
    set(&db, with_word, shown, true);
    for ask in asks {
        assert!(!answer(ask).contains("ONE"), "a store that does not change: {ask}");
    }
    set(&db, with_word, shown, false);
    let seconds = std::env::var("THREADGREP_SAFETY_SECONDS").ok().and_then(|n| n.parse().ok()).unwrap_or(20);
    let (end, stop) = (Instant::now() + Duration::from_secs(seconds), AtomicBool::new(false));
    let [wrong, clean, all] = [(); 3].map(|()| AtomicUsize::new(0));
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let (db, mut commits) = (db, 0);
            while !stop.load(Ordering::Relaxed) {
                for (is_hidden, pause) in [(true, 70), (false, 110)] {
                    set(&db, with_word, shown, is_hidden);
                    commits += db.changes();
                    std::thread::sleep(Duration::from_millis(pause));
                }
            }
            commits
        });
        let askers: Vec<_> = (0..4)
            .map(|i| {
                let (asks, answer, wrong, clean, all) = (&asks, &answer, &wrong, &clean, &all);
                scope.spawn(move || {
                    for ask in asks.iter().cycle().skip(i) {
                        if Instant::now() >= end {
                            break;
                        }
                        let got = answer(ask);
                        all.fetch_add(1, Ordering::Relaxed);
                        wrong.fetch_add(usize::from(got.contains("ONE")), Ordering::Relaxed);
                        clean.fetch_add(usize::from(got.contains("TWO")), Ordering::Relaxed);
                    }
                })
            })
            .collect();
        let done: Vec<_> = askers.into_iter().map(|a| a.join()).collect();
        stop.store(true, Ordering::Relaxed);
        done.into_iter().for_each(|d| d.unwrap());
        let commits = writer.join().unwrap();
        assert!(commits >= 10, "only {commits} commits prove nothing");
    });
    let got = (wrong.into_inner(), clean.into_inner(), all.into_inner());
    eprintln!("word at {with_word}: wrong in {} of {}, {} with the clean text", got.0, got.2, got.1);
    assert!(got.1 * 5 > got.2, "too few answers with text prove nothing");
    got
}

fn search(query: &str) -> Value {
    json!({"version": 1, "search": {"queries": [query], "subagents": true, "limit": 100}})
}

fn show(name: &str) -> Value {
    json!({"version": 1, "show": {"ref": name}})
}

/// The control: only this conversation is in question, and it is read again as a whole.
#[test]
#[ignore = "slow"]
fn a_thread_with_the_word_never_shows_a_state_that_was_not_checked() {
    let (wrong, ..) = wrong("t-2", "t-2", &[search("lantern"), show("t3code:t-2")]);
    assert_eq!(wrong, 0);
}

#[test]
#[ignore = "slow"]
fn a_subagent_never_shows_a_state_in_which_its_parent_has_the_word() {
    let (wrong, ..) = wrong("t-1", "t-2", &[search("lantern"), show("t3code:t-2")]);
    assert_eq!(wrong, 0);
}

#[test]
#[ignore = "slow"]
fn a_claude_session_never_shows_the_title_of_a_thread_that_was_not_checked() {
    let (wrong, ..) = wrong("t-0", "t-0", &[search("claude lantern"), show(&format!("claude:{SESSION}"))]);
    assert_eq!(wrong, 0);
}
