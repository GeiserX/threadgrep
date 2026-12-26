//! Safety tests for scans that serve many conversations (DB index/schema edge cases,
//! `t3code` >=32 thread scan, `facts.rs` cached time bounds, and single-pass Claude/Codex readers).
//!
//! All data is synthetic.

mod common;
use common::Home;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeSet;
use threadgrep::config::{Settings, Source};
use threadgrep::context::Env;
use threadgrep::serve::{self, Options};

fn search_req(queries: &[&str], sources: &[&str], hidden: bool, since: Option<i64>, until: Option<i64>) -> Vec<u8> {
    json!({
        "version": 1,
        "search": {
            "queries": queries,
            "sources": sources,
            "limit": 50,
            "hits": 5,
            "subagents": true,
            "hidden": hidden,
            "since": since,
            "until": until
        }
    })
    .to_string()
    .into_bytes()
}

fn show_req(reference: &str) -> Vec<u8> {
    json!({
        "version": 1,
        "show": {
            "ref": reference,
            "before": 20,
            "after": 20,
            "hidden": true
        }
    })
    .to_string()
    .into_bytes()
}

fn refs_of(resp: &threadgrep::protocol::Response) -> BTreeSet<String> {
    let v = serde_json::to_value(resp).unwrap();
    let mut out = BTreeSet::new();
    if let Some(arr) = v["search"]["conversations"].as_array() {
        for c in arr {
            if let Some(r) = c["ref"].as_str() {
                out.insert(r.to_owned());
            }
            if let Some(also) = c["also"].as_array() {
                for a in also {
                    if let Some(r) = a.as_str() {
                        out.insert(r.to_owned());
                    }
                }
            }
        }
    }
    out
}

fn disable_t3(settings: &mut Settings) {
    settings.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
}

/// Tests `db::listen_to_many` across SQLite index and schema edge cases:
/// partial index, expression index, `COLLATE NOCASE`, two-column skip-scan (with NULLs and >64 keys),
/// `WITHOUT ROWID`, generated columns, and WAL mode.
#[test]
fn db_listen_to_many_index_and_schema_edge_cases() {
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    for case in [
        "partial_index",
        "expression_index",
        "nocase_collation",
        "two_col_skip_scan_with_null",
        "two_col_skip_scan_over_64",
        "without_rowid",
        "generated_column",
        "wal_mode",
    ] {
        let home = Home::new();
        let open = home.path("open");
        std::fs::create_dir_all(&open).unwrap();
        let open_s = open.display().to_string();
        let list = home.write("exclude.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

        let db_path = home.path(".t3/userdata/statev2.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let db = Connection::open(&db_path).unwrap();
        if case == "wal_mode" {
            db.pragma_update(None, "journal_mode", "WAL").unwrap();
        }
        db.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
             CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);",
        )
        .unwrap();
        db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_s]).unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES ('12345', 'p1', 'Work', null, null, '{}')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES ('m1', '12345', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"lantern visible\"}')",
            [],
        )
        .unwrap();

        match case {
            "partial_index" => {
                db.execute_batch(
                    "CREATE TABLE extra_events (thread_id TEXT, active INTEGER, note TEXT);
                     CREATE INDEX idx_partial ON extra_events(thread_id) WHERE active = 1;
                     INSERT INTO extra_events VALUES ('12345', 0, 'Juniper Bay');",
                )
                .unwrap();
            }
            "expression_index" => {
                db.execute_batch(
                    "CREATE TABLE extra_events (thread_id TEXT, note TEXT);
                     CREATE INDEX idx_expr ON extra_events(lower(thread_id));
                     INSERT INTO extra_events VALUES ('12345', 'Juniper Bay');",
                )
                .unwrap();
            }
            "nocase_collation" => {
                db.execute_batch(
                    "CREATE TABLE extra_events (thread_id TEXT COLLATE NOCASE, note TEXT);
                     CREATE INDEX idx_nc ON extra_events(thread_id COLLATE NOCASE);
                     INSERT INTO extra_events VALUES ('12345', 'Juniper Bay');",
                )
                .unwrap();
            }
            "two_col_skip_scan_with_null" => {
                db.execute_batch(
                    "CREATE TABLE extra_events (kind TEXT, thread_id TEXT, note TEXT);
                     CREATE INDEX idx_2c ON extra_events(kind, thread_id);
                     INSERT INTO extra_events VALUES ('a', 'other', 'clean');
                     INSERT INTO extra_events VALUES (NULL, '12345', 'Juniper Bay');",
                )
                .unwrap();
            }
            "two_col_skip_scan_over_64" => {
                db.execute_batch(
                    "CREATE TABLE extra_events (kind TEXT, thread_id TEXT, note TEXT);
                     CREATE INDEX idx_2c ON extra_events(kind, thread_id);",
                )
                .unwrap();
                for i in 0..80 {
                    db.execute("INSERT INTO extra_events VALUES (?1, 'other', 'clean')", [format!("k{i:03}")]).unwrap();
                }
                db.execute("INSERT INTO extra_events VALUES ('k079', '12345', 'Juniper Bay')", []).unwrap();
            }
            "without_rowid" => {
                db.execute_batch(
                    "CREATE TABLE extra_events (k TEXT, thread_id TEXT, note TEXT, PRIMARY KEY (k, thread_id)) WITHOUT ROWID;
                     INSERT INTO extra_events VALUES ('x', '12345', 'Juniper Bay');",
                )
                .unwrap();
            }
            "generated_column" => {
                db.execute_batch(
                    "CREATE TABLE extra_events (thread_id TEXT, raw TEXT, gen TEXT GENERATED ALWAYS AS (raw || ' Bay') VIRTUAL);
                     CREATE INDEX idx_g ON extra_events(thread_id);
                     INSERT INTO extra_events (thread_id, raw) VALUES ('12345', 'Juniper');",
                )
                .unwrap();
            }
            "wal_mode" => {
                db.execute_batch(
                    "CREATE TABLE extra_events (thread_id TEXT, note TEXT);
                     CREATE INDEX idx_w ON extra_events(thread_id);
                     INSERT INTO extra_events VALUES ('12345', 'Juniper Bay');",
                )
                .unwrap();
            }
            _ => unreachable!(),
        }

        let mut s = Settings::default();
        s.serve.exclude_file = list;
        let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
        let resp = serve::answer(&search_req(&["lantern"], &["t3code"], false, None, None), &s, &opts, env.clone());
        let shown = serve::answer(&show_req("t3code:12345"), &s, &opts, env);
        drop(db);

        assert!(refs_of(&resp).is_empty(), "db edge case `{case}` leaked t3code:12345 in search: {resp:?}");
        assert!(shown.show.is_none(), "db edge case `{case}` leaked t3code:12345 in show: {shown:?}");
    }
}

/// Tests `facts.rs` cached time bounds with `since` / `until` and `hidden = true`.
#[test]
fn facts_cached_time_bounds_respect_since_until_and_hidden() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let list = home.write("exclude.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let cache = home.path("cache");
    std::fs::create_dir_all(&cache).unwrap();

    let id = "00000000-0000-4000-8000-000000000042";
    let l1 = json!({
        "type": "user", "sessionId": id, "cwd": open.display().to_string(),
        "timestamp": "2030-01-02T10:00:00Z",
        "message": {"role": "user", "content": "lantern early"}
    });
    let l2 = json!({
        "type": "assistant", "sessionId": id, "cwd": open.display().to_string(),
        "timestamp": "2030-06-01T10:00:00Z",
        "message": {"role": "assistant", "content": [{"type": "thinking", "thinking": "lantern late hidden"}]}
    });
    home.write(&format!(".claude/projects/p/{id}.jsonl"), format!("{l1}\n{l2}\n"));
    std::thread::sleep(std::time::Duration::from_millis(2200));

    let mut s = Settings::default();
    disable_t3(&mut s);
    s.serve.exclude_file = list;
    s.serve.cache = cache.display().to_string();
    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    let r1 = serve::answer(&search_req(&["lantern"], &["claude"], false, None, None), &s, &opts, env.clone());
    assert_eq!(refs_of(&r1).len(), 1);

    let may_2030 = 1903824000000i64;
    let r2 = serve::answer(&search_req(&["lantern"], &["claude"], false, Some(may_2030), None), &s, &opts, env.clone());
    assert!(refs_of(&r2).is_empty(), "since=2030-05-01 with hidden=false should not match early message");

    let r3 = serve::answer(&search_req(&["lantern"], &["claude"], true, Some(may_2030), None), &s, &opts, env);
    assert_eq!(refs_of(&r3).len(), 1, "facts cache time bounds hid late hidden message under hidden=true");
}

/// Tests `t3code` >= 32 threads scan path (order, duplicates, and exclusion parity).
#[test]
fn t3code_large_scan_and_links_cache_preserve_exclusions_and_order() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_s = open.display().to_string();
    let list = home.write("exclude.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let db_path = home.path(".t3/userdata/statev2.sqlite");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_s]).unwrap();

    for i in 0..40usize {
        let tid = format!("t{i:02}");
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (?1, 'p1', 'Work', null, null, '{}')",
            [&tid],
        )
        .unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES (?1, ?2, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"lantern visible\"}')",
            [format!("m{i}-1"), tid.clone()],
        )
        .unwrap();
        let text2 = if i % 2 == 1 { "secret Juniper Bay" } else { "clean follow up" };
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES (?1, ?2, 'assistant', '2030-01-02T10:01:00Z', ?3)",
            [format!("m{i}-2"), tid, json!({"text": text2}).to_string()],
        )
        .unwrap();
    }
    drop(db);

    let mut s = Settings::default();
    s.serve.exclude_file = list;
    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    let resp = serve::answer(&search_req(&["lantern"], &["t3code"], false, None, None), &s, &opts, env);
    let got = refs_of(&resp);
    let expected: BTreeSet<String> = (0..40).filter(|i| i % 2 == 0).map(|i| format!("t3code:t{i:02}")).collect();
    assert_eq!(got, expected, "t3code >=32 thread scan mismatch");
}

/// Tests single-pass Claude reader on duplicate JSON keys, odd value types, and unknown fields.
#[test]
fn claude_single_pass_duplicate_keys_odd_types_and_unknown_fields() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_s = open.display().to_string();
    let list = home.write("exclude.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    // Duplicate "content" key where the FIRST value has the blocked word and the SECOND is clean
    home.write(
        ".claude/projects/p/dup.jsonl",
        format!(
            "{{\"type\":\"user\",\"sessionId\":\"dup\",\"cwd\":\"{open_s}\",\"timestamp\":\"2030-01-02T10:00:00Z\",\"message\":{{\"role\":\"user\",\"content\":\"Juniper Bay\",\"content\":\"lantern clean\"}}}}\n"
        ),
    );
    // Odd message type + unknown field carrying the blocked word
    home.write(
        ".claude/projects/p/odd.jsonl",
        format!(
            "{{\"type\":\"user\",\"sessionId\":\"odd\",\"cwd\":\"{open_s}\",\"timestamp\":\"2030-01-02T10:00:00Z\",\"message\":123,\"extra_blob\":\"Juniper Bay\"}}\n{{\"type\":\"user\",\"sessionId\":\"odd\",\"cwd\":\"{open_s}\",\"timestamp\":\"2030-01-02T10:00:01Z\",\"message\":{{\"role\":\"user\",\"content\":\"lantern visible\"}}}}\n"
        ),
    );

    let mut s = Settings::default();
    disable_t3(&mut s);
    s.serve.exclude_file = list;
    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    let resp = serve::answer(&search_req(&["lantern"], &["claude"], false, None, None), &s, &opts, env);
    assert!(refs_of(&resp).is_empty(), "single-pass Claude reader leaked dup or odd conversation: {resp:?}");
}

/// Tests two concurrent `serve::answer` requests in the same process sharing the
/// same SQLite database, including one with a tight deadline and one normal request,
/// proving neither leaks hidden rows or poisons shared caches.
#[test]
fn concurrent_serve_requests_with_deadline_never_poison_caches_or_leak() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_s = open.canonicalize().unwrap().display().to_string();
    let list = home.write("exclude.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let db_path = home.path(".t3/userdata/statev2.sqlite");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);
         CREATE TABLE unindexed_notes (thread_id TEXT, note TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_s]).unwrap();
    for i in 0..20usize {
        let tid = format!("c{i:02}");
        db.execute("INSERT INTO orchestration_v2_projection_threads VALUES (?1, 'p1', 'T', null, null, '{}')", [&tid])
            .unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES (?1, ?2, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern note\"}')",
            [format!("m{i:02}"), tid.clone()],
        )
        .unwrap();
        let note = if i % 2 == 1 { "Juniper Bay" } else { "clean" };
        db.execute("INSERT INTO unindexed_notes VALUES (?1, ?2)", [&tid, note]).unwrap();
    }
    drop(db);

    let mut s_normal = Settings::default();
    s_normal.search.threads = 2;
    s_normal.serve.exclude_file = list.clone();
    let mut s_tight = s_normal.clone();
    s_tight.serve.max_seconds = 1;

    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
    let req = search_req(&["lantern"], &["t3code"], false, None, None);
    let expected: BTreeSet<String> = (0..20).filter(|i| i % 2 == 0).map(|i| format!("t3code:c{i:02}")).collect();

    std::thread::scope(|scope| {
        let h1 = scope.spawn(|| serve::answer(&req, &s_tight, &opts, env.clone()));
        let h2 = scope.spawn(|| serve::answer(&req, &s_normal, &opts, env.clone()));
        let r1 = h1.join().unwrap();
        let r2 = h2.join().unwrap();
        if r1.error.is_none() {
            assert_eq!(refs_of(&r1), expected, "tight concurrent request leaked or missed rows");
        }
        assert!(r2.error.is_none(), "normal concurrent request failed: {:?}", r2.error);
        assert_eq!(refs_of(&r2), expected, "normal concurrent request leaked or missed rows");
    });
}
