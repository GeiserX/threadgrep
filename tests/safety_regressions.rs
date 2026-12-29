//! What once got past the rules of `threadgrep serve`, or was hidden without a
//! reason. All names and conversations are invented.

mod common;
use common::Home;
use serde_json::{Value, json};

fn search_lantern() -> Vec<u8> {
    json!({
        "version": 1,
        "search": {
            "queries": ["lantern"],
            "limit": 100,
            "subagents": true,
            "hidden": true
        }
    })
    .to_string()
    .into_bytes()
}

fn refs(v: &Value) -> Vec<&str> {
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let mut out: Vec<&str> = all.iter().map(|c| c["ref"].as_str().unwrap()).collect();
    out.sort();
    out
}

/// A name below four levels: an HTML entity, a link, and JSON twice.
#[test]
fn nested_four_level_escape_html_url_json_twice_is_hidden() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    // Level 1 (HTML entity): J&#117;niper Bay
    // Level 2 (URL):         J%26%23117%3Bniper%20Bay
    // Level 3 (JSON \u):     J\u002526\u002523117\u00253Bniper\u002520Bay
    // Level 4 (JSON escape): J\\u002526\\u002523117\\u00253Bniper\\u002520Bay
    let payload = r"J\\u002526\\u002523117\\u00253Bniper\\u002520Bay";
    home.claude("leak", &open_str, &["a lantern", payload]);

    let (v, code) = home.serve(
        &[
            "--only-under",
            &open_str,
            "--exclude-file",
            &list,
            "--strict",
            "--hide-parents",
            "--no-subagents",
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "blocked name leaked through 4-level escape (HTML -> URL -> JSON -> JSON): {v:#}");
}

/// A doubled backslash before `n`, and `\/` in a text that a pattern looks for.
#[test]
fn json_backslash_and_slash_escapes_are_hidden() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home
        .write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\npatterns = ['cedar/creek']\n")
        .display()
        .to_string();

    home.claude("eat-n", &open_str, &["a lantern", r"J\\u0075\\niper Bay"]);
    home.claude("slash", &open_str, &["a lantern", r"cedar\/creek"]);

    let (v, code) = home.serve(
        &[
            "--only-under",
            &open_str,
            "--exclude-file",
            &list,
            "--strict",
            "--hide-parents",
            "--no-subagents",
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "blocked names leaked through JSON \\\\ / \\/ escapes: {v:#}");
}

/// Names of HTML for signs, such as `&percnt;`, can begin the next escape.
#[test]
fn html5_named_punctuation_entities_in_nested_escapes_are_hidden() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    home.claude("percnt", &open_str, &["a lantern", "J&percnt;75niper Bay"]);
    home.claude("numsemi", &open_str, &["a lantern", "J&amp;&num;117&semi;niper Bay"]);

    let (v, code) = home.serve(
        &[
            "--only-under",
            &open_str,
            "--exclude-file",
            &list,
            "--strict",
            "--hide-parents",
            "--no-subagents",
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "blocked name leaked through HTML5 named entities: {v:#}");
}

/// `--no-subagents` alone says nothing against the one that started them, at any depth.
#[test]
fn nested_subagent_with_no_subagents_and_hide_parents_does_not_hide_visible_parent() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();

    // Parent session in open/
    home.claude("root", &open_str, &["a lantern"]);
    // First-level subagent of root, in open/
    let mut a1: Value = serde_json::from_str(common::claude(&open_str, &["a lantern"]).trim()).unwrap();
    a1["sessionId"] = "root".into();
    home.write(".claude/projects/p/root/subagents/agent-1.jsonl", format!("{a1}\n"));
    // Second-level subagent of agent-1, in open/
    let mut a2: Value = serde_json::from_str(common::claude(&open_str, &["a lantern"]).trim()).unwrap();
    a2["sessionId"] = "agent-1".into();
    home.write(".claude/projects/p/agent-1/subagents/agent-2.jsonl", format!("{a2}\n"));

    let (v, code) = home.serve(
        &[
            "--only-under",
            &open_str,
            "--strict",
            "--hide-parents",
            "--no-subagents",
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(
        refs(&v),
        ["claude:root"],
        "visible parent was wrongly hidden by nested subagent under --no-subagents --hide-parents: {v:#}"
    );
}

/// Others could read what is in such a cache, so it is not used.
#[test]
fn world_readable_cache_is_ignored() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let cache_dir = home.path("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    // Make cache dir world-readable (0o755)
    std::fs::set_permissions(&cache_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    home.claude("ok", &open_str, &["a lantern"]);
    std::thread::sleep(std::time::Duration::from_millis(2100));

    let cache_arg = format!("serve.cache={}", cache_dir.display());
    let (v, code) = home.serve(
        &[
            "--set",
            &cache_arg,
            "--only-under",
            &open_str,
            "--exclude-file",
            &list,
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(refs(&v), ["claude:ok"]);
    assert!(
        !cache_dir.join("facts.json").exists(),
        "world-readable (0o755) cache directory should be ignored, not populated with facts.json"
    );
}

/// To open a pipe waits until somebody writes to it.
#[test]
fn a_pipe_in_the_place_of_the_cache_is_not_opened() {
    let home = Home::new();
    home.claude("ok", "/usr", &["a lantern"]);
    std::fs::create_dir_all(home.path("cache")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(home.path("cache"), std::fs::Permissions::from_mode(0o700)).unwrap();
    // As private as the real one, so that only its kind is wrong.
    let mut make = std::process::Command::new("mkfifo");
    assert!(make.args(["-m", "600"]).arg(home.path("cache/facts.json")).status().unwrap().success());
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let cache = format!("serve.cache={}", home.path("cache").display());
    let args = ["--set", &cache, "--set", "serve.max_seconds=20", "--exclude-file", &list];
    let (v, code) = home.serve(&args, &search_lantern());
    assert_eq!((refs(&v), code), (vec!["claude:ok"], 0), "{v:#}");
}

/// A folder rule alone lets a conversation with a damaged line through, also in `show`.
#[test]
fn folder_only_mode_search_and_show_agree_on_damaged_line() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();

    let damaged = format!("{}not valid json\n", common::claude(&open_str, &["a lantern"]));
    home.write(".claude/projects/p/damaged.jsonl", damaged);

    let args = ["--only-under", &open_str, "--set", "sources.t3code.enabled=false"];
    let (sv, sc) = home.serve(&args, &search_lantern());
    assert_eq!(sc, 0, "{sv:#}");
    assert_eq!(refs(&sv), ["claude:damaged"], "control: search returns claude:damaged in --only-under mode");

    let show_req =
        json!({"version": 1, "show": {"ref": "claude:damaged", "before": 10, "after": 10}}).to_string().into_bytes();
    let (show_v, show_c) = home.serve(&args, &show_req);
    assert_eq!(show_c, 0, "show refused a conversation that search returned: {show_v:#}");
}

/// HTML reads many entities also without a `;`.
#[test]
fn html_entities_without_semicolon_are_hidden() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    home.claude("nosemi-dec", &open_str, &["a lantern", "J&#117 niper Bay"]);
    home.claude("nosemi-hex", &open_str, &["a lantern", "J&#x75 niper Bay"]);
    home.claude("nosemi-named", &open_str, &["a lantern", "Juniper&nbsp Bay"]);
    home.claude("nosemi-amp", &open_str, &["a lantern", "J&amp#117;niper Bay"]);

    let (v, code) = home.serve(
        &[
            "--only-under",
            &open_str,
            "--exclude-file",
            &list,
            "--strict",
            "--hide-parents",
            "--no-subagents",
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "blocked name leaked through semicolon-less HTML entities: {v:#}");
}

/// A damaged file of another conversation says nothing about a fork whose origin is gone.
#[test]
fn unrelated_damaged_pi_file_does_not_hide_visible_pi_fork() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    // Unrelated damaged Pi session.
    let damaged = format!(
        "{}\n{}\n{{cut off json\n",
        json!({"type": "session", "version": 3, "id": "other", "cwd": open_str}),
        json!({"type": "message", "timestamp": "2030-01-02T10:00:00.000Z", "message": {"role": "user", "content": "a lantern"}}),
    );
    home.write(".pi/agent/sessions/2030-01-02T10-00-00-000Z_other.jsonl", damaged);

    // Clean, visible Pi fork whose origin was deleted (non-strict mode).
    let visible = format!(
        "{}\n{}\n",
        json!({"type": "session", "version": 3, "id": "vis", "cwd": open_str, "parentSession": "/x/2030-01-02T10-00-00-000Z_deleted-origin.jsonl"}),
        json!({"type": "message", "timestamp": "2030-01-02T10:00:00.000Z", "message": {"role": "user", "content": "a lantern"}}),
    );
    home.write(".pi/agent/sessions/2030-01-02T10-00-00-000Z_vis.jsonl", visible);

    let (v, code) = home.serve(
        &["--only-under", &open_str, "--exclude-file", &list, "--set", "sources.t3code.enabled=false"],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(refs(&v), ["pi:vis"], "unrelated damaged Pi file wrongly hid visible Pi fork: {v:#}");
}

/// `--hide-parents` as the only rule counts in `show` too.
#[test]
fn hide_parents_alone_hides_in_show() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();

    home.claude("parent", &open_str, &["a lantern"]);
    home.write(".claude/projects/p/parent/subagents/agent-dmg.jsonl", "{\"type\n");

    let args = ["--hide-parents", "--set", "sources.t3code.enabled=false"];
    let (sv, sc) = home.serve(&args, &search_lantern());
    assert_eq!(sc, 0, "{sv:#}");
    assert!(refs(&sv).is_empty(), "control: search hides parent with damaged subagent under --hide-parents");

    let show_req =
        json!({"version": 1, "show": {"ref": "claude:parent", "before": 10, "after": 10}}).to_string().into_bytes();
    let (show_v, show_c) = home.serve(&args, &show_req);
    assert_eq!(show_c, 2, "show leaked parent when --hide-parents was the only rule: {show_v:#}");
}

/// Finding 9 (High): `Beside::new` (`src/sources/mod.rs:841`)
/// skips any file matching `name.starts_with("agent-") && name.contains(".jsonl")` anywhere
/// inside a session's side folder (not only under `subagents/`), and for ALL `records_while`
/// tools (not only Claude). As a result:
/// - Claude tool results at `<session>/tool-results/agent-output.jsonl` (and `agent-report.jsonl.txt`)
///   are skipped by `Beside::new` and not linked to `<session>`.
/// - Codex side files at `<rollout>/agent-output.jsonl` are skipped by `Beside::new` and never
///   matched by Codex's `rollout-*.jsonl` glob, so they are never checked at all.
#[test]
fn beside_side_files_named_agent_jsonl_are_checked() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    home.claude("cr-txt", &open_str, &["a lantern"]);
    home.write(".claude/projects/p/cr-txt/tool-results/agent-report.jsonl.txt", "secret Juniper Bay\n");

    home.claude("cr-jsonl", &open_str, &["a lantern"]);
    home.write(
        ".claude/projects/p/cr-jsonl/tool-results/agent-output.jsonl",
        "{\"type\":\"note\",\"text\":\"secret Juniper Bay\"}\n",
    );

    let cid = "00000000-0000-4000-8000-000000000077";
    let codex_body = format!(
        "{}\n{}\n",
        json!({"type": "session_meta", "timestamp": "2030-01-02T10:00:00.000Z", "payload": {"id": cid, "cwd": open_str, "source": "cli"}}),
        json!({"type": "response_item", "timestamp": "2030-01-02T10:00:01.000Z", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "a lantern"}]}}),
    );
    home.write(&format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{cid}.jsonl"), codex_body);
    home.write(
        &format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{cid}/agent-output.jsonl"),
        "secret Juniper Bay\n",
    );

    let (v, code) = home.serve(
        &[
            "--only-under",
            &open_str,
            "--exclude-file",
            &list,
            "--strict",
            "--hide-parents",
            "--no-subagents",
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "side files named agent-*.jsonl leaked parent conversations: {v:#}");
}

/// Finding 10 (High): `Qwen::read` (`src/sources/qwen.rs:187`)
/// returns immediately on `name == "journal" || name.contains('.')` without reading or calling
/// `ctx.hear`. A Qwen subagent file with a dot in its stem (e.g. `subagents/q1/agent-v1.0.jsonl`)
/// is never checked by `Qwen::read` or `Beside::new`, leaking its parent `qwen:q1`.
#[test]
fn qwen_subagent_with_dot_in_stem_is_checked() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let q_parent = json!({
        "type": "user",
        "sessionId": "q1",
        "cwd": open_str,
        "timestamp": "2030-01-02T10:00:00.000Z",
        "message": {"parts": [{"text": "a lantern"}]}
    });
    let q_sub = json!({
        "type": "user",
        "sessionId": "q1",
        "cwd": open_str,
        "timestamp": "2030-01-02T10:01:00.000Z",
        "message": {"parts": [{"text": "a lantern in Juniper Bay"}]}
    });
    home.write(".qwen/projects/-work/chats/q1.jsonl", format!("{q_parent}\n"));
    home.write(".qwen/projects/-work/subagents/q1/agent-v1.0.jsonl", format!("{q_sub}\n"));

    let (v, code) = home.serve(
        &[
            "--only-under",
            &open_str,
            "--exclude-file",
            &list,
            "--strict",
            "--hide-parents",
            "--no-subagents",
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "Qwen subagent with dot in stem leaked parent qwen:q1: {v:#}");
}

/// The database took this session over, and its old file still says something.
#[test]
fn goose_imported_jsonl_is_checked_when_in_db() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let db_path = home.path(".local/share/goose/sessions/sessions.db");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, description TEXT NOT NULL DEFAULT '', working_dir TEXT NOT NULL);
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL);",
    )
    .unwrap();
    db.execute("INSERT INTO sessions VALUES ('s1', 'Work', ?1)", [&open_str]).unwrap();
    db.execute(
        "INSERT INTO messages (session_id, role, content_json, created_timestamp) VALUES ('s1', 'user', '[{\"type\":\"text\",\"text\":\"a lantern in db\"}]', 1893456000)",
        [],
    )
    .unwrap();
    drop(db);

    let jsonl = format!(
        "{{\"description\":\"Work\",\"working_dir\":\"{open_str}\"}}\n{{\"role\":\"user\",\"created\":1893456000,\"content\":[{{\"type\":\"text\",\"text\":\"secret Juniper Bay only in jsonl\"}}]}}\n"
    );
    home.write(".local/share/goose/sessions/s1.jsonl", jsonl);

    let (v, code) =
        home.serve(&["--exclude-file", &list, "--strict", "--set", "sources.t3code.enabled=false"], &search_lantern());
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "goose:s1 leaked despite blocked word in imported s1.jsonl: {v:#}");
}

/// The same for the JSON files from before the database.
#[test]
fn opencode_migrated_json_is_checked_when_in_db() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let db_path = home.path(".local/share/opencode/opencode.db");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE project (id text PRIMARY KEY, worktree text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, sandboxes text NOT NULL);
         CREATE TABLE session (id text PRIMARY KEY, project_id text NOT NULL, parent_id text, slug text NOT NULL, directory text NOT NULL, title text NOT NULL, version text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, time_archived integer);
         CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
         CREATE TABLE part (id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
         INSERT INTO project VALUES ('p1', '/', 1, 1, '[]');",
    )
    .unwrap();
    db.execute(
        "INSERT INTO session VALUES ('ses_1', 'p1', null, 's', ?1, 'Work', '1.2', 1893456000000, 1893456000000, null)",
        [&open_str],
    )
    .unwrap();
    db.execute(
        "INSERT INTO message VALUES ('m1', 'ses_1', 1893456000000, 1893456000000, '{\"role\":\"user\",\"time\":{\"created\":1893456000000}}')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO part VALUES ('pt1', 'm1', 'ses_1', 1893456000000, 1893456000000, '{\"type\":\"text\",\"text\":\"a lantern in opencode db\"}')",
        [],
    )
    .unwrap();
    drop(db);

    home.write(
        ".local/share/opencode/storage/session/p1/ses_1.json",
        json!({"id": "ses_1", "directory": open_str, "title": "Juniper Bay legacy", "time": {"created": 1893456000000i64}}).to_string(),
    );
    home.write(
        ".local/share/opencode/storage/message/ses_1/m1.json",
        json!({"role": "user", "time": {"created": 1893456000000i64}}).to_string(),
    );
    home.write(
        ".local/share/opencode/storage/part/m1/pt1.json",
        json!({"type": "text", "text": "secret Juniper Bay only in json"}).to_string(),
    );

    let (v, code) =
        home.serve(&["--exclude-file", &list, "--strict", "--set", "sources.t3code.enabled=false"], &search_lantern());
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "opencode:ses_1 leaked despite blocked word in migrated JSON: {v:#}");
}

/// The same for the list of typed messages beside a session file.
#[test]
fn gemini_logs_json_is_checked_when_session_exists() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let sid = "abcd1234-0000-4000-8000-000000000001";
    home.write(".gemini/tmp/proj1/.project_root", &open_str);
    home.write(
        ".gemini/tmp/proj1/chats/session-2030-01-02T10-00-abcd1234.json",
        json!({
            "sessionId": sid,
            "projectHash": "proj1",
            "messages": [{"id": "m1", "type": "user", "timestamp": "2030-01-02T10:00:00Z", "content": "a lantern in gemini session"}]
        })
        .to_string(),
    );
    home.write(
        ".gemini/tmp/proj1/logs.json",
        json!([{
            "sessionId": sid,
            "messageId": 1,
            "type": "user",
            "message": "secret Juniper Bay only in logs.json",
            "timestamp": "2030-01-02T10:00:00Z"
        }])
        .to_string(),
    );

    let (v, code) =
        home.serve(&["--exclude-file", &list, "--strict", "--set", "sources.t3code.enabled=false"], &search_lantern());
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "gemini:{sid} leaked despite blocked word in logs.json: {v:#}");
}

/// Which rule is active does not change what of a pack is read.
#[test]
fn packed_subagent_in_forbidden_folder_hides_parent_under_hide_parents() {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    let tar_entry = |name: &str, body: &[u8]| {
        let mut head = vec![0u8; 512];
        head[..name.len()].copy_from_slice(name.as_bytes());
        head[100..108].copy_from_slice(b"0000644\0");
        head[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
        head[136..147].copy_from_slice(b"00000000144");
        head[156] = b'0';
        head[257..263].copy_from_slice(b"ustar\0");
        head[263..265].copy_from_slice(b"00");
        head[148..156].fill(b' ');
        let sum: u32 = head.iter().map(|b| u32::from(*b)).sum();
        head[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        let mut out = head;
        out.extend_from_slice(body);
        let pad = (512 - out.len() % 512) % 512;
        out.resize(out.len() + pad, 0);
        out
    };

    let home = Home::new();
    let open = home.path("open");
    let secret = home.path("secret");
    std::fs::create_dir_all(&open).unwrap();
    std::fs::create_dir_all(&secret).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let secret_str = secret.canonicalize().unwrap().display().to_string();

    let main_line = format!(
        "{}\n",
        json!({"type": "user", "sessionId": "s1", "cwd": open_str, "timestamp": "2030-01-02T10:00:00Z", "message": {"role": "user", "content": "a lantern packed parent"}})
    );
    let sub_line = format!(
        "{}\n",
        json!({"type": "user", "sessionId": "s1", "cwd": secret_str, "isSidechain": true, "timestamp": "2030-01-02T10:00:01Z", "message": {"role": "user", "content": "subagent in secret"}})
    );
    let mut raw = Vec::new();
    raw.extend_from_slice(&tar_entry("s1.jsonl", main_line.as_bytes()));
    raw.extend_from_slice(&tar_entry("s1/subagents/agent-a1.jsonl", sub_line.as_bytes()));
    raw.resize(raw.len() + 1024, 0);
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&raw).unwrap();
    home.write("packs/s1.1.tar.gz", gz.finish().unwrap());
    home.config(&format!(
        "[[archives]]\npath = \"{}\"\nsource = \"claude\"\nfiles = [\"{{name}}.*.tar.gz\"]\n",
        home.path("packs").display()
    ));

    let (v, code) = home.serve(
        &["--only-under", &open_str, "--hide-parents", "--set", "sources.t3code.enabled=false"],
        &search_lantern(),
    );
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "packed parent claude:s1 leaked despite subagent in /secret: {v:#}");
}

/// Aider writes a heading also when it is closed without a message.
#[test]
fn aider_heading_only_file_does_not_panic_or_hide_other_sessions() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    home.write(
        "open/p1/.aider.chat.history.md",
        "# aider chat started at 2030-01-02 10:00:00\n\n#### a lantern visible  \n\nAnswer here.\n",
    );
    home.write("open/p2/.aider.chat.history.md", "# aider chat started at 2030-01-03 10:00:00\n");
    home.config(&format!(
        "[sources.t3code]\nenabled = false\n[sources.aider]\ndefault_roots = false\nroots = [\"{}\", \"{}\"]\n",
        home.path("open/p1").display(),
        home.path("open/p2").display()
    ));

    let (v, code) = home.serve(&["--exclude-file", &list], &search_lantern());
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(refs(&v).len(), 1, "heading-only Aider file hid valid Aider conversation: {v:#}");
}

/// Finding 16 (High / Blocker): `squeeze::may_have` (`src/squeeze.rs:166-203, 259-279`)
/// only tests all inert HTML entities and `%XX` escapes dropped together or all kept together,
/// never a mix where `%20` decodes while `&amp;` is still literal. For `words = ["amp Bay"]` and
/// `"a lantern &amp; %20Bay"`, the full check hides the conversation, so the quick one must not skip it.
#[test]
fn squeeze_may_have_inert_entity_plus_percent_mix_is_hidden() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"amp Bay\"]\n").display().to_string();
    home.claude("s1", &open_str, &["a lantern &amp; %20Bay"]);

    let (v, code) = home.serve(&["--exclude-file", &list, "--set", "sources.t3code.enabled=false"], &search_lantern());
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "squeeze::may_have leaked claude:s1 on `&amp; %20Bay`: {v:#}");
}

/// Finding 17 (High / Blocker):
/// `db::listen_to_many` skips any row whose ID column is `ValueRef::Integer` instead of `ValueRef::Text`
/// (`src/db.rs`), whereas `db::listen` matches
/// `INTEGER`-stored IDs via SQLite's `= ?1` coercion.
#[test]
fn db_listen_to_many_integer_stored_id_is_checked() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let db_path = home.path(".t3/userdata/statev2.sqlite");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);
         CREATE TABLE extra_events (thread_id INTEGER, note TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_str]).unwrap();
    db.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('012345', 'p1', 'Root', null, null, '{}')", [])
        .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES ('m0', '012345', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern root\"}')",
        [],
    )
    .unwrap();
    for i in 1..=34usize {
        let tid = format!("sub-{i:02}");
        let payload = json!({"lineage": {"parentThreadId": "012345", "relationshipToParent": "subagent"}}).to_string();
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (?1, 'p1', 'Sub', null, null, ?2)",
            [&tid, &payload],
        )
        .unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES (?1, ?2, 'user', '2030-01-02T10:01:00Z', '{\"text\":\"sub work\"}')",
            [format!("ms-{i}"), tid],
        )
        .unwrap();
    }
    db.execute("INSERT INTO extra_events VALUES ('012345', 'Juniper Bay')", []).unwrap();
    drop(db);

    let (v, code) = home.serve(&["--exclude-file", &list], &search_lantern());
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "db::listen_to_many leaked t3code:012345 with INTEGER-stored id: {v:#}");
}

/// Finding 18 (High / Blocker): 3-level correct encoding (`\u`/`\x` -> JSON `\u`/`\x`
/// -> HTML/URL on a hex digit of level 2) produces `\\\u&#48;0750063reek`. `is_ambiguous`
/// (`src/exclude.rs:345`) does not recognize unfinished `\u`/`\x` escapes after a doubled backslash,
/// so `Step::Backslashes` runs first and eats the inner backslash before `&#48;` decodes.
#[test]
fn escaped_hex_digit_inside_doubled_backslash_unicode_escape_is_hidden() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Cedar Creek\"]\n").display().to_string();
    home.claude("s1", &open_str, &["a lantern", r"cedar \\\u&#48;0750063reek"]);

    let (v, code) = home.serve(&["--exclude-file", &list, "--set", "sources.t3code.enabled=false"], &search_lantern());
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "3-level escaped-digit \\\\\\u leaked claude:s1: {v:#}");
}

/// Finding 19 (High / Blocker): `is_unfinished` (`src/exclude.rs:302`) caps `&` at
/// 32 characters, so an HTML numeric entity with >=33 leading zeros whose digit is escaped after
/// a backslash (`\&#000...00012&#48;;2F`) is treated as unambiguous and leaks.
#[test]
fn leading_zero_html_entity_with_escaped_digit_after_backslash_is_hidden() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\npatterns = ['cedar/creek']\n").display().to_string();
    home.claude("s1", &open_str, &["a lantern", r"cedar\&#00000000000000000000000000000000012&#48;;2Fcreek"]);

    let (v, code) = home.serve(&["--exclude-file", &list, "--set", "sources.t3code.enabled=false"], &search_lantern());
    assert_eq!(code, 0, "{v:#}");
    assert!(refs(&v).is_empty(), "33-leading-zero HTML entity after backslash leaked claude:s1: {v:#}");
}
