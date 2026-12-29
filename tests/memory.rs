//! How much memory one answer of `serve` needs. The only test in this file, because the
//! system tells only the largest peak of all programs that a test program has started.
//!
//! All names and conversations are invented.

mod common;

use common::Home;
use nix::sys::resource::{UsageWho, getrusage};
use serde_json::json;

const SIZE: usize = 1 << 20;

/// The most memory that a program needed which this one has started and waited for.
fn peak() -> usize {
    let most = getrusage(UsageWho::RUSAGE_CHILDREN).unwrap().max_rss() as usize;
    // macOS counts in bytes, Linux in KiB.
    if cfg!(target_os = "macos") { most } else { most * 1024 }
}

/// The peak of `serve` when it answers with this many conversations of 1 MiB each. The first
/// search can keep some text for the second one, and `keep_mb` says how much.
fn peak_with(sessions: usize, keep_mb: usize) -> usize {
    let home = Home::new();
    let path = home.path(".t3/userdata/statev2.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text,
             archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text,
             created_at text, payload_json text);
         create table orchestration_v2_projection_provider_threads(thread_id text, driver text, payload_json text);
         insert into projection_projects values('p', '/w/open');",
    )
    .unwrap();
    // Many short messages, so that no single one is long.
    let filler = "wool ".repeat(200);
    let mut said = vec!["a lantern"];
    said.resize(SIZE / filler.len(), &filler);
    for i in 0..sessions {
        let id = format!("00000000-aaaa-4bbb-8ccc-{i:012}");
        home.claude(&id, "/w/open", &said);
        let sql = "insert into orchestration_v2_projection_threads values(?1, 'p', 'cart', null, null, '{}')";
        db.execute(sql, [format!("t-{i}")]).unwrap();
        let native = json!({"nativeThreadRef": {"nativeId": id}}).to_string();
        let sql = "insert into orchestration_v2_projection_provider_threads values(?1, 'claudeAgent', ?2)";
        db.execute(sql, [format!("t-{i}"), native]).unwrap();
    }
    drop(db);

    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 200}}).to_string();
    let keep = format!("loose.keep_mb={keep_mb}");
    // This test is about memory. A busy computer may take as long as it needs.
    let time = "serve.max_seconds=600";
    let args = ["--set", "search.threads=2", "--set", &keep, "--set", time, "--exclude-file", list.to_str().unwrap()];
    let (answer, code) = home.serve(&args, ask.as_bytes());
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["search"]["conversations"].as_array().unwrap().len(), sessions);
    peak()
}

/// The last check reads each conversation again. It must not keep the whole text of one
/// while it reads the others.
#[test]
fn the_last_check_does_not_hold_all_conversations_at_once() {
    const SESSIONS: usize = 100;
    // The smaller ones first, because the peak never goes down.
    let few = peak_with(4, 0);
    for keep_mb in [0, 32] {
        let many = peak_with(SESSIONS, keep_mb);
        eprintln!("peak: {} MiB, then {} MiB with {keep_mb} kept", few >> 20, many >> 20);
        let most = (20 + keep_mb) * SIZE;
        assert!(most < SESSIONS * SIZE * 2 / 3);
        assert!(many - few < most, "{} MiB more for {SESSIONS} conversations, {keep_mb} kept", (many - few) >> 20);
    }
}
