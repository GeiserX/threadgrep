//! How much memory one answer of `serve` needs. The only test in this file, because it
//! counts what the whole program holds.
//!
//! All names and conversations are invented.

mod common;

use common::Home;
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use threadgrep::config::Settings;
use threadgrep::context::Env;
use threadgrep::serve::{self, Options};

/// The usual allocator, which also counts the bytes that are in use.
struct Counting;

static USED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let used = USED.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(used, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        USED.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// The last check reads each conversation again. It must not keep the whole text of one
/// while it reads the others.
#[test]
fn the_last_check_does_not_hold_all_conversations_at_once() {
    const SESSIONS: usize = 40;
    const SIZE: usize = 1 << 20;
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
    for i in 0..SESSIONS {
        let id = format!("00000000-aaaa-4bbb-8ccc-{i:012}");
        home.claude(&id, "/w/open", &said);
        let sql = "insert into orchestration_v2_projection_threads values(?1, 'p', 'cart', null, null, '{}')";
        db.execute(sql, [format!("t-{i}")]).unwrap();
        let native = json!({"nativeThreadRef": {"nativeId": id}}).to_string();
        let sql = "insert into orchestration_v2_projection_provider_threads values(?1, 'claudeAgent', ?2)";
        db.execute(sql, [format!("t-{i}"), native]).unwrap();
    }
    drop(db);

    let mut settings = Settings::default();
    settings.search.threads = 2;
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    settings.serve.exclude_file = list.display().to_string();
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100}}).to_string();
    let env = Env { home: home.path(""), ..Env::default() };
    let options = Options { allow_caller_roots: false, allow_caller_rules: false };

    let before = USED.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let answer = serve::answer(ask.as_bytes(), &settings, &options, env);
    let peak = PEAK.load(Ordering::Relaxed) - before;

    assert_eq!(answer.search.unwrap().conversations.len(), SESSIONS);
    eprintln!("peak: {} MiB", peak >> 20);
    assert!(peak < SESSIONS * SIZE / 2, "{} MiB for {SESSIONS} conversations of 1 MiB", peak >> 20);
}
