//! Round 3 safety tests:
//! - Point 4: Ranking merge byte-for-byte indistinguishability (with vs without hidden conversations)
//! - Point 1: Filename-only skip audit across all remaining sources + known limits (line_mb, unread folders)
//! - Point 2: Two databases at once for OpenCode, Goose, Zed, Crush, and custom SQL
//! - Point 3: Remote `--source` filtering and warning/count/error/exit-code side channels
//!
//! All names, paths, and conversations are synthetic.

mod common;
use common::Home;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;
use threadgrep::config::{Custom, Fields, Kind, LoginOf, Roles, Settings, Source};
use threadgrep::context::Env;
use threadgrep::protocol::Code;
use threadgrep::serve::{self, Options};

const EXCLUDE_RULES: &str = r#"[[terms]]
words = ["Juniper Bay"]
patterns = ['\bJB-\d{4}\b']
"#;

fn search_req(queries: &[&str], sources: &[&str], limit: usize) -> Vec<u8> {
    json!({
        "version": 1,
        "search": {
            "queries": queries,
            "sources": sources,
            "limit": limit,
            "hits": 5,
            "subagents": true,
            "hidden": false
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
            "hidden": false
        }
    })
    .to_string()
    .into_bytes()
}

fn refs_of(resp: &threadgrep::protocol::Response) -> BTreeSet<String> {
    let v = serde_json::to_value(resp).unwrap();
    let mut out = BTreeSet::new();
    for c in v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}")) {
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
    out
}

/// Two answers that are errors would be equal too.
fn canonical_json(resp: &threadgrep::protocol::Response, home: &Path) -> String {
    assert!(resp.error.is_none() && resp.search.is_some(), "{resp:?}");
    let raw = serde_json::to_string(resp).unwrap();
    let home_s = home.display().to_string();
    let canon = home.canonicalize().unwrap_or_else(|_| home.to_path_buf()).display().to_string();
    raw.replace(&canon, "<HOME>").replace(&home_s, "<HOME>")
}

fn canonical_convs(resp: &threadgrep::protocol::Response, home: &Path) -> String {
    assert!(resp.error.is_none() && resp.search.is_some(), "{resp:?}");
    let v = serde_json::to_value(resp).unwrap();
    let raw = serde_json::to_string(&v["search"]["conversations"]).unwrap();
    let home_s = home.display().to_string();
    let canon = home.canonicalize().unwrap_or_else(|_| home.to_path_buf()).display().to_string();
    raw.replace(&canon, "<HOME>").replace(&home_s, "<HOME>")
}

fn disable_t3(settings: &mut Settings) {
    settings.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
}

fn write_claude(home: &Home, project: &str, id: &str, cwd: &Path, lines: &[serde_json::Value]) {
    let mut body = String::new();
    for line in lines {
        let mut obj = line.clone();
        if obj.get("cwd").is_none() {
            obj["cwd"] = json!(cwd.display().to_string());
        }
        if obj.get("sessionId").is_none() {
            obj["sessionId"] = json!(id);
        }
        body.push_str(&obj.to_string());
        body.push('\n');
    }
    home.write(&format!(".claude/projects/{project}/{id}.jsonl"), &body);
}

fn write_codex(home: &Home, id: &str, cwd: &Path, msgs: &[(&str, &str)]) {
    let mut body = json!({
        "type": "session_meta",
        "payload": { "id": id, "cwd": cwd.display().to_string() }
    })
    .to_string();
    body.push('\n');
    for (role, text) in msgs {
        body.push_str(
            &json!({
                "type": "response_item",
                "timestamp": "2030-01-05T10:00:00Z",
                "payload": {
                    "type": "message",
                    "role": role,
                    "content": [{"type": "input_text", "text": text}]
                }
            })
            .to_string(),
        );
        body.push('\n');
    }
    home.write(&format!(".codex/sessions/rollout-2030-01-05T10-00-00-{id}.jsonl"), &body);
}

fn claude_msg(role: &str, text: &str, ts: &str) -> serde_json::Value {
    json!({
        "type": role,
        "timestamp": ts,
        "message": { "role": role, "content": text }
    })
}

fn claude_tool_result(text: &str, ts: &str) -> serde_json::Value {
    json!({
        "type": "user",
        "timestamp": ts,
        "message": {
            "role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "t1", "content": text}]
        }
    })
}

// ============================================================================
// POINT 4: Ranking merge byte-for-byte indistinguishability
// ============================================================================

#[test]
fn ranking_merge_hidden_conversations_do_not_change_visible_answers() {
    let full = Home::new();
    let clean = Home::new();

    for h in [&full, &clean] {
        std::fs::create_dir_all(h.path("open")).unwrap();
        std::fs::create_dir_all(h.path("secret")).unwrap();
        h.write("exclude.toml", EXCLUDE_RULES);
        h.write("exclude_msg.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"\n");
    }

    // 35 visible Claude conversations (exceeds `step = 30` with `limit = 10`) + 5 visible Codex
    // conversations, covering multi-message `context_weight` (3+ terms in one message, 4th in
    // another), rare words, typos, word forms, and phrase matches.
    for h in [&full, &clean] {
        let open = h.path("open");
        for i in 0..35usize {
            let id = format!("00000000-0000-4000-8000-{:012}", i + 1);
            let ts1 = format!("2030-01-{:02}T10:00:00Z", (i % 28) + 1);
            let ts2 = format!("2030-01-{:02}T10:05:00Z", (i % 28) + 1);
            let msg1 = match i % 5 {
                0 => "harbor lantern compass signal drifting northward",
                1 => "harbor lantern compass",
                2 => "harbor lanterns compasses",
                3 => "harbor lanter compass",
                _ => "harbor beacon lantern",
            };
            let msg2 = if i % 2 == 0 {
                "extra clue: lighthouse quartz anchor"
            } else {
                "ordinary follow-up without extra clue"
            };
            write_claude(
                h,
                "open-proj",
                &id,
                &open,
                &[claude_msg("user", msg1, &ts1), claude_msg("assistant", msg2, &ts2)],
            );
        }
        for i in 0..5usize {
            let id = format!("00000000-0000-4000-8100-{:012}", i + 1);
            write_codex(
                h,
                &id,
                &open,
                &[("user", "harbor lantern compass"), ("assistant", "lighthouse quartz anchor")],
            );
        }
    }

    // Add 15 hidden conversations ONLY to `full` (high-scoring matches on all query terms):
    // visible-message word, tool_result word (survives survey, dropped in gate.check),
    // beside side-file, forbidden folder, damaged line, and hidden Codex session.
    {
        let open = full.path("open");
        let secret = full.path("secret");
        for i in 0..15usize {
            let id = format!("00000000-0000-4000-9000-{:012}", i + 1);
            let ts = format!("2030-02-{:02}T12:00:00Z", (i % 28) + 1);
            let high_score = "harbor lantern compass signal lighthouse quartz anchor";
            match i % 5 {
                0 => write_claude(
                    &full,
                    "open-proj",
                    &id,
                    &open,
                    &[claude_msg("user", &format!("{high_score} Juniper Bay"), &ts)],
                ),
                1 => write_claude(
                    &full,
                    "open-proj",
                    &id,
                    &open,
                    &[claude_msg("user", high_score, &ts), claude_tool_result("Juniper Bay", &ts)],
                ),
                2 => {
                    write_claude(&full, "open-proj", &id, &open, &[claude_msg("user", high_score, &ts)]);
                    full.write(&format!(".claude/projects/open-proj/{id}/side.txt"), "JB-9999");
                }
                3 => write_claude(&full, "secret-proj", &id, &secret, &[claude_msg("user", high_score, &ts)]),
                _ => {
                    let mut body = claude_msg("user", high_score, &ts).to_string();
                    body.push_str("\n{not valid json\n");
                    full.write(&format!(".claude/projects/open-proj/{id}.jsonl"), &body);
                }
            }
        }
        write_codex(
            &full,
            "00000000-0000-4000-9100-000000000001",
            &secret,
            &[("user", "harbor lantern compass signal lighthouse quartz anchor")],
        );
    }

    let queries: &[&[&str]] =
        &[&["harbor lantern compass lighthouse"], &["harbor lantern compass signal"], &["harbor quartz"], &["lanter"]];

    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    // 1. Guarded strict mode (`totals = false`): ENTIRE Response JSON must be byte-for-byte identical.
    for q in queries {
        let req = search_req(q, &[], 10);
        let run = |h: &Home| {
            let mut s = Settings::default();
            disable_t3(&mut s);
            s.serve.exclude_file = h.path("exclude.toml").display().to_string();
            s.serve.only_under = vec![h.path("open").display().to_string()];
            s.serve.strict = true;
            s.serve.hide_parents = true;
            s.serve.subagents = false;
            s.serve.totals = false;
            let env = Env { home: h.dir.path().to_path_buf(), ..Env::default() };
            canonical_json(&serve::answer(&req, &s, &opts, env), h.dir.path())
        };
        assert_eq!(run(&full), run(&clean), "guarded strict response differed for query {q:?}");
    }

    // 2. Guarded mode with `totals = true`: conversations array (scores, order, snippets, more, mark)
    //    must be byte-for-byte identical.
    for q in queries {
        let req = search_req(q, &[], 10);
        let run = |h: &Home| {
            let mut s = Settings::default();
            disable_t3(&mut s);
            s.serve.exclude_file = h.path("exclude.toml").display().to_string();
            s.serve.only_under = vec![h.path("open").display().to_string()];
            s.serve.totals = true;
            let env = Env { home: h.dir.path().to_path_buf(), ..Env::default() };
            canonical_convs(&serve::answer(&req, &s, &opts, env), h.dir.path())
        };
        assert_eq!(run(&full), run(&clean), "totals=true conversations differed for query {q:?}");
    }

    // 3. Unguarded folder-only mode (`--only-under /open` alone): conversations array must be
    //    byte-for-byte identical when hidden conversations exist only outside `/open`.
    let folder_full = Home::new();
    let folder_clean = Home::new();
    for h in [&folder_full, &folder_clean] {
        std::fs::create_dir_all(h.path("open")).unwrap();
        std::fs::create_dir_all(h.path("secret")).unwrap();
        let open = h.path("open");
        write_claude(
            h,
            "open-proj",
            "00000000-0000-4000-8000-0000000000aa",
            &open,
            &[
                claude_msg("user", "harbor lantern compass", "2030-01-02T10:00:00Z"),
                claude_msg("assistant", "lighthouse quartz anchor", "2030-01-02T10:01:00Z"),
            ],
        );
    }
    write_claude(
        &folder_full,
        "secret-proj",
        "00000000-0000-4000-8000-0000000000bb",
        &folder_full.path("secret"),
        &[claude_msg("user", "harbor lantern compass lighthouse quartz anchor", "2030-01-03T10:00:00Z")],
    );
    for q in queries {
        let req = search_req(q, &[], 10);
        let run = |h: &Home| {
            let mut s = Settings::default();
            disable_t3(&mut s);
            s.serve.only_under = vec![h.path("open").display().to_string()];
            let env = Env { home: h.dir.path().to_path_buf(), ..Env::default() };
            canonical_convs(&serve::answer(&req, &s, &opts, env), h.dir.path())
        };
        assert_eq!(run(&folder_full), run(&folder_clean), "folder-only conversations differed for {q:?}");
    }

    // 4. `hide = "messages"`: a hidden message containing a 4th query term must not contribute
    //    to `context_weight` or change score/snippets compared to a store without that message.
    let msg_full = Home::new();
    let msg_clean = Home::new();
    for h in [&msg_full, &msg_clean] {
        std::fs::create_dir_all(h.path("open")).unwrap();
        h.write("exclude_msg.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"\n");
    }
    write_claude(
        &msg_clean,
        "open-proj",
        "00000000-0000-4000-8000-0000000000cc",
        &msg_clean.path("open"),
        &[claude_msg("user", "harbor lantern compass", "2030-01-02T10:00:00Z")],
    );
    write_claude(
        &msg_full,
        "open-proj",
        "00000000-0000-4000-8000-0000000000cc",
        &msg_full.path("open"),
        &[
            claude_msg("user", "harbor lantern compass", "2030-01-02T10:00:00Z"),
            claude_msg("assistant", "lighthouse quartz anchor in Juniper Bay", "2030-01-02T10:01:00Z"),
        ],
    );
    let req = search_req(&["harbor lantern compass lighthouse"], &[], 10);
    let run_msg = |h: &Home| {
        let mut s = Settings::default();
        disable_t3(&mut s);
        s.serve.exclude_file = h.path("exclude_msg.toml").display().to_string();
        let env = Env { home: h.dir.path().to_path_buf(), ..Env::default() };
        canonical_json(&serve::answer(&req, &s, &opts, env), h.dir.path())
    };
    assert_eq!(run_msg(&msg_full), run_msg(&msg_clean), "hide=messages leaked hidden term into context_weight");
}

// ============================================================================
// POINT 1: Filename-only skip audit across remaining sources + known limits
// ============================================================================

/// Every file-based source checks files in the conversation's folder regardless of name
/// (e.g., `agent-report.jsonl.txt`), covering Gemini, Continue, OpenCode JSON, Cline, Kimi,
/// Goose JSONL, and custom JSONL.
#[test]
fn beside_files_any_name_checked_across_all_file_sources() {
    let home = Home::new();
    std::fs::create_dir_all(home.path("open")).unwrap();
    home.write("exclude.toml", EXCLUDE_RULES);
    let open_s = home.path("open").display().to_string();

    // 1. Gemini CLI: chats/<id>/agent-report.jsonl.txt
    let gid = "11112222-0000-4000-8000-000000000001";
    home.write(".gemini/tmp/gproj/.project_root", &open_s);
    home.write(
        ".gemini/tmp/gproj/chats/session-2030-01-02T10-00-11112222.json",
        json!({
            "sessionId": gid,
            "messages": [{"id": "1", "type": "user", "timestamp": "2030-01-02T10:00:00Z", "content": "lantern gemini"}]
        })
        .to_string(),
    );
    home.write(&format!(".gemini/tmp/gproj/chats/{gid}/agent-report.jsonl.txt"), "Juniper Bay");

    // 2. Continue: sessions/<id>/agent-report.jsonl.txt
    home.write(
        ".continue/sessions/cont-1.json",
        json!({
            "title": "Work",
            "workspaceDirectory": open_s,
            "history": [{"message": {"role": "user", "content": "lantern continue"}}]
        })
        .to_string(),
    );
    home.write(".continue/sessions/cont-1/agent-report.jsonl.txt", "Juniper Bay");

    // 3. OpenCode JSON: storage/message/<id>/agent-report.jsonl.txt
    home.write(
        ".local/share/opencode/storage/session/p1/oc-json-1.json",
        json!({ "id": "oc-json-1", "directory": open_s, "title": "Work", "time": {"created": 1893456000000i64} })
            .to_string(),
    );
    home.write(
        ".local/share/opencode/storage/message/oc-json-1/m1.json",
        json!({ "role": "user", "time": {"created": 1893456000000i64} }).to_string(),
    );
    home.write(
        ".local/share/opencode/storage/part/m1/p1.json",
        json!({ "type": "text", "text": "lantern opencode json" }).to_string(),
    );
    home.write(".local/share/opencode/storage/message/oc-json-1/agent-report.jsonl.txt", "Juniper Bay");

    // 4. Cline task: tasks/<id>/agent-report.jsonl.txt
    home.write(
        ".cline/data/tasks/ctask1/ui_messages.json",
        json!([{"ts": 1893456000000i64, "say": "text", "text": "lantern cline"}]).to_string(),
    );
    home.write(
        ".cline/data/tasks/ctask1/history_item.json",
        json!({"id": "ctask1", "task": "Work", "cwdOnTaskInitialization": open_s}).to_string(),
    );
    home.write(".cline/data/tasks/ctask1/agent-report.jsonl.txt", "Juniper Bay");

    // 5. Kimi CLI: sessions/<proj>/<id>/agent-report.jsonl.txt
    home.write(".kimi/sessions/projhash/kimi1/context.jsonl", "{\"role\":\"user\",\"content\":\"lantern kimi\"}\n");
    home.write(".kimi/sessions/projhash/kimi1/agent-report.jsonl.txt", "Juniper Bay");

    // 6. Goose JSONL: sessions/<id>/agent-report.jsonl.txt
    home.write(
        ".local/share/goose/sessions/goose-legacy.jsonl",
        format!(
            "{{\"description\":\"Work\",\"working_dir\":\"{open_s}\"}}\n{{\"role\":\"user\",\"created\":1893456000,\"content\":[{{\"type\":\"text\",\"text\":\"lantern goose\"}}]}}\n"
        ),
    );
    home.write(".local/share/goose/sessions/goose-legacy/agent-report.jsonl.txt", "Juniper Bay");

    // 7. Custom JSONL: <id>/agent-report.jsonl.txt
    home.write(
        "custom_jsonl/cust1.jsonl",
        format!("{{\"role\":\"user\",\"text\":\"lantern custom\",\"folder\":\"{open_s}\"}}\n"),
    );
    home.write("custom_jsonl/cust1/agent-report.jsonl.txt", "Juniper Bay");

    let mut s = Settings::default();
    disable_t3(&mut s);
    s.serve.exclude_file = home.path("exclude.toml").display().to_string();
    s.custom.insert(
        "myjsonl".into(),
        Custom {
            kind: Kind::Jsonl,
            enabled: true,
            name: None,
            roots: vec![home.path("custom_jsonl").display().to_string()],
            files: vec![],
            exclude_files: vec![],
            link: None,
            resume: None,
            query: None,
            fields: Fields {
                role: Some("role".into()),
                text: Some("text".into()),
                folder: Some("folder".into()),
                ..Fields::default()
            },
            only: Default::default(),
            roles: Roles { user: vec!["user".into()], assistant: vec!["assistant".into()] },
        },
    );

    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
    let resp = serve::answer(&search_req(&["lantern"], &[], 50), &s, &opts, env.clone());
    assert!(refs_of(&resp).is_empty(), "expected all 7 file sources hidden by beside file, got: {:?}", refs_of(&resp));

    for r in [
        format!("gemini:{gid}"),
        "continue:cont-1".into(),
        "opencode:oc-json-1".into(),
        "cline:ctask1".into(),
        "kimi:kimi1".into(),
        "goose:goose-legacy".into(),
        "myjsonl:cust1".into(),
    ] {
        let shown = serve::answer(&show_req(&r), &s, &opts, env.clone());
        assert!(shown.show.is_none(), "show leaked {r} despite beside file");
    }
}

/// Point 1 known limits:
/// (a) A file over `limits.line_mb` hides its conversation (never leaks).
/// (b) Unread folders (Claude `file-history/`, T3 `userdata/attachments/`) never produce hits or show text.
#[test]
fn known_limits_line_mb_hides_and_unread_folders_never_show_in_hits() {
    let home = Home::new();
    std::fs::create_dir_all(home.path("open")).unwrap();
    home.write("exclude.toml", EXCLUDE_RULES);
    let open = home.path("open");

    let id_big = "00000000-0000-4000-8000-0000000000a1";
    write_claude(&home, "open-proj", id_big, &open, &[claude_msg("user", "lantern oversize", "2030-01-02T10:00:00Z")]);
    let big = "x".repeat((1 << 20) + 1024);
    home.write(&format!(".claude/projects/open-proj/{id_big}/huge.txt"), &big);

    let id_vis = "00000000-0000-4000-8000-0000000000a2";
    write_claude(&home, "open-proj", id_vis, &open, &[claude_msg("user", "lantern clean", "2030-01-02T10:00:00Z")]);
    home.write(&format!(".claude/file-history/{id_vis}/v1"), "UNREAD_FILE_HISTORY_TOKEN Juniper Bay");
    home.write(".t3/userdata/attachments/t1/note.txt", "UNREAD_T3_ATTACHMENT_TOKEN Juniper Bay");

    let mut s = Settings::default();
    disable_t3(&mut s);
    s.limits.line_mb = 1;
    s.serve.exclude_file = home.path("exclude.toml").display().to_string();
    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    let resp = serve::answer(&search_req(&["lantern"], &[], 10), &s, &opts, env.clone());
    let refs = refs_of(&resp);
    assert!(!refs.contains(&format!("claude:{id_big}")), "oversize side file must hide conversation");
    assert!(refs.contains(&format!("claude:{id_vis}")), "visible conversation should remain visible");

    for token in ["UNREAD_FILE_HISTORY_TOKEN", "UNREAD_T3_ATTACHMENT_TOKEN"] {
        let r = serve::answer(&search_req(&[token], &[], 10), &s, &opts, env.clone());
        assert!(refs_of(&r).is_empty(), "unread folder token {token} must never appear in hits");
    }
    let shown = serve::answer(&show_req(&format!("claude:{id_vis}")), &s, &opts, env);
    let shown_json = serde_json::to_string(&shown).unwrap();
    assert!(!shown_json.contains("UNREAD_FILE_HISTORY_TOKEN"));
    assert!(!shown_json.contains("UNREAD_T3_ATTACHMENT_TOKEN"));
}

// ============================================================================
// POINT 2: Two databases at once for OpenCode, Goose, Zed, Crush, custom SQL
// ============================================================================

fn make_opencode_db(path: &Path, id: &str, folder: &str, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE project (id text PRIMARY KEY, worktree text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, sandboxes text NOT NULL);
         CREATE TABLE session (id text PRIMARY KEY, project_id text NOT NULL, parent_id text, slug text NOT NULL, directory text NOT NULL, title text NOT NULL, version text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, time_archived integer);
         CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
         CREATE TABLE part (id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
         INSERT INTO project VALUES ('p1', '/', 1, 1, '[]');",
    )
    .unwrap();
    db.execute(
        "INSERT INTO session VALUES (?1, 'p1', null, 's', ?2, 'Work', '1.2', 1893456000000, 1893456000000, null)",
        [id, folder],
    )
    .unwrap();
    db.execute(
        "INSERT INTO message VALUES ('m1', ?1, 1893456000000, 1893456000000, '{\"role\":\"user\",\"time\":{\"created\":1893456000000}}')",
        [id],
    )
    .unwrap();
    let part = json!({"type": "text", "text": text}).to_string();
    db.execute("INSERT INTO part VALUES ('pt1', 'm1', ?1, 1893456000000, 1893456000000, ?2)", [id, &part]).unwrap();
}

fn make_goose_db(path: &Path, id: &str, folder: &str, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, description TEXT NOT NULL DEFAULT '', working_dir TEXT NOT NULL);
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL);",
    )
    .unwrap();
    db.execute("INSERT INTO sessions VALUES (?1, 'Work', ?2)", [id, folder]).unwrap();
    let content = json!([{"type": "text", "text": text}]).to_string();
    db.execute(
        "INSERT INTO messages (session_id, role, content_json, created_timestamp) VALUES (?1, 'user', ?2, 1893456000)",
        [id, &content],
    )
    .unwrap();
}

fn make_zed_db(path: &Path, id: &str, folder: &str, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, summary TEXT NOT NULL, updated_at TEXT NOT NULL, data_type TEXT NOT NULL, data BLOB NOT NULL, parent_id TEXT, folder_paths TEXT, folder_paths_order TEXT);",
    )
    .unwrap();
    let doc = json!({
        "title": "Work",
        "version": "0.3.0",
        "updated_at": "2030-01-02T10:00:00Z",
        "messages": [{"User": {"id": "u1", "content": [{"Text": text}]}}]
    })
    .to_string();
    db.execute(
        "INSERT INTO threads VALUES (?1, 'Work', '2030-01-02T10:00:00Z', 'json', ?2, null, ?3, '0')",
        rusqlite::params![id, doc.as_bytes(), folder],
    )
    .unwrap();
}

fn make_crush_db(path: &Path, id: &str, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT NOT NULL, message_count INTEGER NOT NULL DEFAULT 1, prompt_tokens INTEGER NOT NULL DEFAULT 0, completion_tokens INTEGER NOT NULL DEFAULT 0, cost REAL NOT NULL DEFAULT 0.0, updated_at INTEGER NOT NULL, created_at INTEGER NOT NULL);
         CREATE TABLE messages (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL, parts TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);",
    )
    .unwrap();
    db.execute("INSERT INTO sessions VALUES (?1, null, 'Work', 1, 0, 0, 0.0, 1893456000, 1893456000)", [id]).unwrap();
    let parts = json!([{"type": "text", "data": {"text": text}}]).to_string();
    db.execute("INSERT INTO messages VALUES ('m1', ?1, 'user', ?2, 1893456000, 1893456000)", [id, &parts]).unwrap();
}

fn make_custom_sql_db(path: &Path, id: &str, folder: &str, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE chats (id TEXT, role TEXT, text TEXT, folder TEXT, time INTEGER);").unwrap();
    db.execute("INSERT INTO chats VALUES (?1, 'user', ?2, ?3, 1893456000)", [id, text, folder]).unwrap();
}

#[test]
fn two_databases_for_opencode_goose_zed_crush_and_custom_sql() {
    #[derive(Clone, Copy)]
    enum Tool {
        OpenCode,
        Goose,
        Zed,
        Crush,
        CustomSql,
    }
    let tools = [
        (Tool::OpenCode, "opencode", "opencode.db"),
        (Tool::Goose, "goose", "sessions/sessions.db"),
        (Tool::Zed, "zed", "threads/threads.db"),
        (Tool::Crush, "crush", ".crush/crush.db"),
        (Tool::CustomSql, "mysql", "chats.db"),
    ];
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    for (tool, id_name, rel_db) in tools {
        for case in ["word_in_db2", "folder_in_db2", "login_in_db2", "missing_db2_strict", "damaged_db2", "locked_db2"]
        {
            let home = Home::new();
            std::fs::create_dir_all(home.path("open")).unwrap();
            std::fs::create_dir_all(home.path("secret")).unwrap();
            home.write("exclude.toml", EXCLUDE_RULES);
            let open_s = home.path("open").display().to_string();
            let secret_s = home.path("secret").display().to_string();

            let (r1, r2) = match tool {
                Tool::Crush => (
                    home.path("open/.crush"),
                    home.path(if case == "folder_in_db2" { "secret/.crush" } else { "open/p2/.crush" }),
                ),
                _ => (home.path("db1"), home.path("db2")),
            };
            let db1 = match tool {
                Tool::Crush => r1.join("crush.db"),
                _ => r1.join(rel_db),
            };
            let db2 = match tool {
                Tool::Crush => r2.join("crush.db"),
                _ => r2.join(rel_db),
            };

            let write = |path: &Path, folder: &str, text: &str| match tool {
                Tool::OpenCode => make_opencode_db(path, "conv1", folder, text),
                Tool::Goose => make_goose_db(path, "conv1", folder, text),
                Tool::Zed => make_zed_db(path, "conv1", folder, text),
                Tool::Crush => make_crush_db(path, "conv1", text),
                Tool::CustomSql => make_custom_sql_db(path, "conv1", folder, text),
            };

            write(&db1, &open_s, "lantern visible in db1");
            let mut lock_conn: Option<Connection> = None;
            match case {
                "word_in_db2" => write(&db2, &open_s, "Juniper Bay only in db2"),
                "folder_in_db2" => write(&db2, &secret_s, "lantern in db2"),
                "login_in_db2" => write(&db2, &open_s, "lantern in db2"),
                "missing_db2_strict" => {}
                "damaged_db2" => {
                    std::fs::create_dir_all(db2.parent().unwrap()).unwrap();
                    std::fs::write(&db2, b"not a valid sqlite database").unwrap();
                }
                "locked_db2" => {
                    write(&db2, &open_s, "Juniper Bay locked in db2");
                    let c = Connection::open(&db2).unwrap();
                    c.execute_batch("BEGIN EXCLUSIVE;").unwrap();
                    lock_conn = Some(c);
                }
                _ => unreachable!(),
            }

            let mut s = Settings::default();
            disable_t3(&mut s);
            s.serve.max_seconds = if case == "locked_db2" { 2 } else { 30 };
            if matches!(tool, Tool::CustomSql) {
                s.custom.insert(
                    "mysql".into(),
                    Custom {
                        kind: Kind::Sqlite,
                        enabled: true,
                        name: None,
                        roots: vec![r1.display().to_string(), r2.display().to_string()],
                        files: vec![],
                        exclude_files: vec![],
                        link: None,
                        resume: None,
                        query: Some("SELECT id, role, text, folder, time FROM chats".into()),
                        fields: Fields::default(),
                        only: Default::default(),
                        roles: Roles { user: vec!["user".into()], assistant: vec!["assistant".into()] },
                    },
                );
            } else {
                s.sources.insert(
                    id_name.into(),
                    Source {
                        enabled: true,
                        default_roots: false,
                        roots: vec![r1.display().to_string(), r2.display().to_string()],
                        ..Source::default()
                    },
                );
            }

            match case {
                "word_in_db2" | "damaged_db2" | "locked_db2" => {
                    s.serve.exclude_file = home.path("exclude.toml").display().to_string();
                    s.serve.strict = true;
                }
                "folder_in_db2" => {
                    s.serve.only_under = vec![open_s.clone()];
                    s.serve.strict = true;
                }
                "login_in_db2" => {
                    let list = home.path("logins.txt");
                    std::fs::write(&list, format!("{} alice\n{} bob\n", r1.display(), r2.display())).unwrap();
                    s.serve.logins = vec!["alice".into()];
                    s.serve.login_of = LoginOf::File(list.display().to_string());
                }
                "missing_db2_strict" => {
                    s.serve.strict = true;
                    s.serve.exclude_file = home.path("exclude.toml").display().to_string();
                }
                _ => unreachable!(),
            }

            let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
            let resp = serve::answer(&search_req(&["lantern"], &[id_name], 10), &s, &opts, env.clone());
            let shown = serve::answer(&show_req(&format!("{id_name}:conv1")), &s, &opts, env);
            drop(lock_conn);

            if case == "missing_db2_strict" {
                assert_eq!(resp.error.as_ref().map(|e| e.code), Some(Code::Broken), "{id_name}/{case}: {resp:?}");
                assert_eq!(shown.error.as_ref().map(|e| e.code), Some(Code::Broken), "{id_name}/{case}: {shown:?}");
            } else {
                if let Some(search) = &resp.search {
                    assert!(
                        search.conversations.is_empty() && search.weak.is_empty(),
                        "{id_name}/{case} leaked in search: {resp:?}"
                    );
                }
                assert!(shown.show.is_none(), "{id_name}/{case} leaked in show: {shown:?}");
            }
        }
    }
}

// ============================================================================
// POINT 3: Remote `--source` filtering and side channels
// ============================================================================

#[test]
fn remote_source_filter_and_side_channel_checks() {
    let empty_home = Home::new();
    let hidden_home = Home::new();
    for h in [&empty_home, &hidden_home] {
        std::fs::create_dir_all(h.path("open")).unwrap();
        h.write("exclude.toml", EXCLUDE_RULES);
    }
    write_claude(
        &hidden_home,
        "open-proj",
        "00000000-0000-4000-8000-0000000000f1",
        &hidden_home.path("open"),
        &[claude_msg("user", "lantern Juniper Bay", "2030-01-02T10:00:00Z")],
    );
    // Also add a damaged single-conversation file to `hidden_home`: under `totals = false`,
    // no warning may leak.
    hidden_home.write(
        ".claude/projects/open-proj/00000000-0000-4000-8000-0000000000f2.jsonl",
        "{\"type\":\"user\",\"sessionId\":\"00000000-0000-4000-8000-0000000000f2\",\"message\":{\"role\":\"user\",\"content\":\"lantern\"}}\n{damaged\n",
    );

    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    // 1. Disallowed source cannot be bypassed; real vs bogus disallowed source give identical error class
    let mut s = Settings::default();
    disable_t3(&mut s);
    s.serve.sources = vec!["claude".into()];
    s.serve.exclude_file = hidden_home.path("exclude.toml").display().to_string();
    let env = Env { home: hidden_home.dir.path().to_path_buf(), ..Env::default() };

    let r_codex = serve::answer(&search_req(&["lantern"], &["codex"], 10), &s, &opts, env.clone());
    let r_bogus = serve::answer(&search_req(&["lantern"], &["no_such_tool"], 10), &s, &opts, env.clone());
    assert_eq!(r_codex.error.as_ref().map(|e| e.code), Some(Code::Refused));
    assert_eq!(r_bogus.error.as_ref().map(|e| e.code), Some(Code::Refused));
    assert!(r_codex.error.as_ref().unwrap().message.contains("is not allowed here"));
    assert!(r_bogus.error.as_ref().unwrap().message.contains("is not allowed here"));

    // 2. `show` on disallowed source vs hidden conversation vs nonexistent conversation: identical JSON
    let sh_disallowed = serve::answer(&show_req("codex:anything"), &s, &opts, env.clone());
    let sh_hidden = serve::answer(&show_req("claude:00000000-0000-4000-8000-0000000000f1"), &s, &opts, env.clone());
    let sh_missing = serve::answer(&show_req("claude:00000000-0000-4000-8000-0000000000ff"), &s, &opts, env.clone());
    assert_eq!(serde_json::to_string(&sh_disallowed).unwrap(), serde_json::to_string(&sh_hidden).unwrap());
    assert_eq!(serde_json::to_string(&sh_hidden).unwrap(), serde_json::to_string(&sh_missing).unwrap());

    // 3. Allowed source with ONLY hidden + damaged conversations vs empty store:
    //    byte-for-byte identical JSON and identical CLI exit codes (0 for search, 2 for show).
    let list_e = empty_home.path("exclude.toml").display().to_string();
    let list_h = hidden_home.path("exclude.toml").display().to_string();
    let (ve, ce) = empty_home.serve(
        &["--only-source", "claude", "--exclude-file", &list_e, "--set", "sources.t3code.enabled=false"],
        &search_req(&["lantern"], &["claude"], 10),
    );
    let (vh, ch) = hidden_home.serve(
        &["--only-source", "claude", "--exclude-file", &list_h, "--set", "sources.t3code.enabled=false"],
        &search_req(&["lantern"], &["claude"], 10),
    );
    assert_eq!(ce, 0);
    assert_eq!(ch, 0);
    assert_eq!(ve, vh);

    let (she, cse) = empty_home.serve(
        &["--only-source", "claude", "--exclude-file", &list_e, "--set", "sources.t3code.enabled=false"],
        &show_req("claude:00000000-0000-4000-8000-0000000000f1"),
    );
    let (shh, csh) = hidden_home.serve(
        &["--only-source", "claude", "--exclude-file", &list_h, "--set", "sources.t3code.enabled=false"],
        &show_req("claude:00000000-0000-4000-8000-0000000000f1"),
    );
    assert_eq!(cse, 2);
    assert_eq!(csh, 2);
    assert_eq!(she, shh);
}
