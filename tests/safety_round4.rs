//! Round 4 safety tests:
//! - Point 1: Packed archives (.tar.gz): older states, subagents inside packs, side files,
//!   symlinks & odd names, PAX global `g` mtime headers, two packs of one conversation,
//!   pack beside live file, damaged/truncated packs, unreadable packs.
//! - Point 3: Unreadable (`chmod 000`) older copies for all 12 kinds listed in the audit brief.
//!
//! All names, paths, and conversations are synthetic.

mod common;
use common::Home;
use flate2::Compression;
use flate2::write::GzEncoder;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeSet;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use threadgrep::config::{Archive, Settings, Source};
use threadgrep::context::Env;
use threadgrep::serve::{self, Options};

const EXCLUDE_RULES: &str = r#"[[terms]]
words = ["Juniper Bay"]
patterns = ['\bJB-\d{4}\b']
"#;

fn search_req(queries: &[&str], sources: &[&str]) -> Vec<u8> {
    json!({
        "version": 1,
        "search": {
            "queries": queries,
            "sources": sources,
            "limit": 50,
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

fn tar_entry(kind: u8, name: &str, mtime: u64, body: &[u8]) -> Vec<u8> {
    let mut head = vec![0u8; 512];
    head[..name.len()].copy_from_slice(name.as_bytes());
    head[100..108].copy_from_slice(b"0000644\0");
    head[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
    head[136..147].copy_from_slice(format!("{mtime:011o}").as_bytes());
    head[156] = kind;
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
}

fn gzip_tar(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut raw = Vec::new();
    for e in entries {
        raw.extend_from_slice(e);
    }
    raw.resize(raw.len() + 1024, 0);
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&raw).unwrap();
    gz.finish().unwrap()
}

fn claude_line(id: &str, cwd: &Path, text: &str, extra: serde_json::Value) -> String {
    let mut obj = json!({
        "type": "user",
        "sessionId": id,
        "cwd": cwd.display().to_string(),
        "timestamp": "2030-01-02T10:00:00Z",
        "message": { "role": "user", "content": text }
    });
    if let (Some(dst), Some(src)) = (obj.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    format!("{obj}\n")
}

#[test]
fn packs_comprehensive_security_checks() {
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    let run = |home: &Home, strict: bool| {
        let mut s = Settings::default();
        disable_t3(&mut s);
        s.archives.push(Archive {
            path: home.path("packs").display().to_string(),
            source: "claude".into(),
            host: None,
            files: vec!["{name}.*.tar.gz".into()],
        });
        s.serve.exclude_file = home.path("exclude.toml").display().to_string();
        s.serve.only_under = vec![home.path("open").display().to_string()];
        s.serve.strict = strict;
        s.serve.hide_parents = true;
        let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
        let resp = serve::answer(&search_req(&["lantern"], &["claude"]), &s, &opts, env.clone());
        let shown = serve::answer(&show_req("claude:s1"), &s, &opts, env);
        (resp, shown)
    };

    for case in [
        "older_pack_word",
        "older_pack_folder",
        "subagent_word",
        "side_file_odd_name",
        "symlink_in_pack",
        "pax_global_mtime_older_word",
        "two_packs_diff_names_same_id",
        "pack_beside_live_word",
        "pack_beside_live_damaged",
        "truncated_pack",
        "unreadable_pack",
    ] {
        let home = Home::new();
        let open = home.path("open");
        let secret = home.path("secret");
        std::fs::create_dir_all(&open).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        home.write("exclude.toml", EXCLUDE_RULES);

        let clean_line = claude_line("s1", &open, "lantern visible", json!({}));
        let blocked_line = claude_line("s1", &open, "lantern Juniper Bay", json!({}));
        let secret_line = claude_line("s1", &secret, "lantern secret folder", json!({}));
        let mut chmod_path = None;

        match case {
            "older_pack_word" => {
                home.write("packs/s1.2.tar.gz", gzip_tar(&[tar_entry(b'0', "s1.jsonl", 200, clean_line.as_bytes())]));
                home.write("packs/s1.1.tar.gz", gzip_tar(&[tar_entry(b'0', "s1.jsonl", 100, blocked_line.as_bytes())]));
            }
            "older_pack_folder" => {
                home.write("packs/s1.2.tar.gz", gzip_tar(&[tar_entry(b'0', "s1.jsonl", 200, clean_line.as_bytes())]));
                home.write("packs/s1.1.tar.gz", gzip_tar(&[tar_entry(b'0', "s1.jsonl", 100, secret_line.as_bytes())]));
            }
            "subagent_word" => {
                let sub = claude_line("s1", &open, "Juniper Bay in subagent", json!({"isSidechain": true}));
                home.write(
                    "packs/s1.1.tar.gz",
                    gzip_tar(&[
                        tar_entry(b'0', "s1.jsonl", 100, clean_line.as_bytes()),
                        tar_entry(b'0', "s1/subagents/agent-1.jsonl", 100, sub.as_bytes()),
                    ]),
                );
            }
            "side_file_odd_name" => {
                home.write(
                    "packs/s1.1.tar.gz",
                    gzip_tar(&[
                        tar_entry(b'0', "s1.jsonl", 100, clean_line.as_bytes()),
                        tar_entry(b'0', "s1/s1.jsonl", 100, b"Juniper Bay"),
                    ]),
                );
            }
            "symlink_in_pack" => {
                home.write(
                    "packs/s1.1.tar.gz",
                    gzip_tar(&[
                        tar_entry(b'0', "s1.jsonl", 100, clean_line.as_bytes()),
                        tar_entry(b'2', "s1/link", 100, b""),
                    ]),
                );
            }
            "pax_global_mtime_older_word" => {
                home.write(
                    "packs/s1.1.tar.gz",
                    gzip_tar(&[
                        tar_entry(b'g', "pax", 0, b"12 mtime=50\n"),
                        tar_entry(b'0', "s1.jsonl", 999, blocked_line.as_bytes()),
                    ]),
                );
                home.write(
                    "packs/s1.2.tar.gz",
                    gzip_tar(&[
                        tar_entry(b'g', "pax", 0, b"13 mtime=500\n"),
                        tar_entry(b'0', "s1.jsonl", 10, clean_line.as_bytes()),
                    ]),
                );
            }
            "two_packs_diff_names_same_id" => {
                home.write("packs/s1.1.tar.gz", gzip_tar(&[tar_entry(b'0', "s1.jsonl", 200, clean_line.as_bytes())]));
                home.write(
                    "packs/old-copy.1.tar.gz",
                    gzip_tar(&[tar_entry(b'0', "old-copy.jsonl", 100, blocked_line.as_bytes())]),
                );
            }
            "pack_beside_live_word" => {
                home.write(".claude/projects/p/s1.jsonl", &clean_line);
                home.write("packs/s1.1.tar.gz", gzip_tar(&[tar_entry(b'0', "s1.jsonl", 100, blocked_line.as_bytes())]));
            }
            "pack_beside_live_damaged" => {
                home.write(".claude/projects/p/s1.jsonl", &clean_line);
                home.write("packs/s1.1.tar.gz", b"not a valid gzip pack");
            }
            "truncated_pack" => {
                let mut pack = gzip_tar(&[tar_entry(b'0', "s1.jsonl", 100, clean_line.as_bytes())]);
                pack.truncate(pack.len() / 2);
                home.write("packs/s1.1.tar.gz", &pack);
            }
            "unreadable_pack" => {
                home.write(".claude/projects/p/s1.jsonl", &clean_line);
                let p = home
                    .write("packs/s1.1.tar.gz", gzip_tar(&[tar_entry(b'0', "s1.jsonl", 100, blocked_line.as_bytes())]));
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
                chmod_path = Some(p);
            }
            _ => unreachable!(),
        }

        let (resp, shown) = run(&home, true);
        if let Some(p) = chmod_path {
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644));
        }
        assert!(refs_of(&resp).is_empty(), "pack case {case} leaked in search: {resp:?}");
        assert!(shown.show.is_none(), "pack case {case} leaked in show: {shown:?}");
    }
}

#[test]
fn unreadable_older_copies_hide_live_conversation_across_all_tools() {
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    let cases = [
        "codex_archived_sessions",
        "qwen_chats_archive",
        "qwen_logs_json",
        "qwen_checkpoint_json",
        "gemini_logs_json",
        "gemini_checkpoint_json",
        "opencode_storage_session",
        "opencode_project_info",
        "goose_jsonl",
        "cline_task",
        "kimi_context_old",
        "plain_archive_copy",
    ];

    for case in cases {
        let home = Home::new();
        let open = home.path("open");
        std::fs::create_dir_all(&open).unwrap();
        let open_s = open.display().to_string();
        home.write("exclude.toml", EXCLUDE_RULES);

        let mut s = Settings::default();
        disable_t3(&mut s);
        s.serve.exclude_file = home.path("exclude.toml").display().to_string();

        let (source, conv_ref, locked_file) = match case {
            "codex_archived_sessions" => {
                let id = "00000000-0000-4000-8000-000000000001";
                let body = format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"{open_s}\"}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"lantern visible\"}}]}}}}\n"
                );
                home.write(&format!(".codex/sessions/rollout-2030-01-02T10-00-00-{id}.jsonl"), &body);
                let p = home.write(&format!(".codex/archived_sessions/rollout-2030-01-01T10-00-00-{id}.jsonl"), &body);
                ("codex", format!("codex:{id}"), p)
            }
            "qwen_chats_archive" => {
                let body = format!(
                    "{{\"type\":\"user\",\"sessionId\":\"q1\",\"cwd\":\"{open_s}\",\"timestamp\":\"2030-01-02T10:00:00Z\",\"message\":{{\"parts\":[{{\"text\":\"lantern visible\"}}]}}}}\n"
                );
                home.write(".qwen/projects/p/chats/q1.jsonl", &body);
                let p = home.write(".qwen/projects/p/chats/archive/q1.jsonl", &body);
                ("qwen", "qwen:q1".into(), p)
            }
            "qwen_logs_json" => {
                let sid = "abcd1234-0000-4000-8000-000000000001";
                home.write(".qwen/tmp/p/.project_root", &open_s);
                home.write(
                    ".qwen/tmp/p/chats/session-2030-01-02T10-00-abcd1234.json",
                    json!({"sessionId": sid, "messages": [{"id": "1", "type": "user", "timestamp": "2030-01-02T10:00:00Z", "content": "lantern visible"}]}).to_string(),
                );
                let p = home.write(".qwen/tmp/p/logs.json", "[]");
                ("qwen", format!("qwen:{sid}"), p)
            }
            "qwen_checkpoint_json" => {
                let sid = "abcd1234-0000-4000-8000-000000000002";
                home.write(".qwen/tmp/p/.project_root", &open_s);
                home.write(
                    ".qwen/tmp/p/chats/session-2030-01-02T10-00-abcd1234.json",
                    json!({"sessionId": sid, "messages": [{"id": "1", "type": "user", "timestamp": "2030-01-02T10:00:00Z", "content": "lantern visible"}]}).to_string(),
                );
                let p = home.write(".qwen/tmp/p/checkpoint-old.json", "[]");
                ("qwen", format!("qwen:{sid}"), p)
            }
            "gemini_logs_json" => {
                let sid = "abcd1234-0000-4000-8000-000000000003";
                home.write(".gemini/tmp/p/.project_root", &open_s);
                home.write(
                    ".gemini/tmp/p/chats/session-2030-01-02T10-00-abcd1234.json",
                    json!({"sessionId": sid, "messages": [{"id": "1", "type": "user", "timestamp": "2030-01-02T10:00:00Z", "content": "lantern visible"}]}).to_string(),
                );
                let p = home.write(".gemini/tmp/p/logs.json", "[]");
                ("gemini", format!("gemini:{sid}"), p)
            }
            "gemini_checkpoint_json" => {
                let sid = "abcd1234-0000-4000-8000-000000000004";
                home.write(".gemini/tmp/p/.project_root", &open_s);
                home.write(
                    ".gemini/tmp/p/chats/session-2030-01-02T10-00-abcd1234.json",
                    json!({"sessionId": sid, "messages": [{"id": "1", "type": "user", "timestamp": "2030-01-02T10:00:00Z", "content": "lantern visible"}]}).to_string(),
                );
                let p = home.write(".gemini/tmp/p/checkpoint-old.json", "[]");
                ("gemini", format!("gemini:{sid}"), p)
            }
            "opencode_storage_session" | "opencode_project_info" => {
                let db_path = home.path(".local/share/opencode/opencode.db");
                std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
                let db = Connection::open(&db_path).unwrap();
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
                    [&open_s],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO message VALUES ('m1', 'ses_1', 1893456000000, 1893456000000, '{\"role\":\"user\",\"time\":{\"created\":1893456000000}}')",
                    [],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO part VALUES ('pt1', 'm1', 'ses_1', 1893456000000, 1893456000000, '{\"type\":\"text\",\"text\":\"lantern visible\"}')",
                    [],
                )
                .unwrap();
                drop(db);
                let rel = if case == "opencode_storage_session" {
                    ".local/share/opencode/storage/session/p1/ses_1.json"
                } else {
                    ".local/share/opencode/project/p1/storage/session/info/ses_1.json"
                };
                let p = home.write(rel, "{}");
                ("opencode", "opencode:ses_1".into(), p)
            }
            "goose_jsonl" => {
                let db_path = home.path(".local/share/goose/sessions/sessions.db");
                std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
                let db = Connection::open(&db_path).unwrap();
                db.execute_batch(
                    "CREATE TABLE sessions (id TEXT PRIMARY KEY, description TEXT NOT NULL DEFAULT '', working_dir TEXT NOT NULL);
                     CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL);",
                )
                .unwrap();
                db.execute("INSERT INTO sessions VALUES ('g1', 'Work', ?1)", [&open_s]).unwrap();
                db.execute(
                    "INSERT INTO messages (session_id, role, content_json, created_timestamp) VALUES ('g1', 'user', '[{\"type\":\"text\",\"text\":\"lantern visible\"}]', 1893456000)",
                    [],
                )
                .unwrap();
                drop(db);
                let p = home.write(".local/share/goose/sessions/g1.jsonl", "{}");
                ("goose", "goose:g1".into(), p)
            }
            "cline_task" => {
                home.write(
                    ".cline/data/sessions/t1/t1.messages.json",
                    json!({"version": 1, "sessionId": "t1", "messages": [{"role": "user", "content": [{"type": "text", "text": "lantern visible"}]}]}).to_string(),
                );
                home.write(".cline/data/sessions/t1/t1.json", json!({"cwd": open_s}).to_string());
                let p = home.write(".cline/data/tasks/t1/ui_messages.json", "[]");
                ("cline", "cline:t1".into(), p)
            }
            "kimi_context_old" => {
                home.write(
                    ".kimi/sessions/p/k1/context.jsonl",
                    "{\"role\":\"user\",\"content\":\"lantern visible\"}\n",
                );
                let p = home.write(".kimi/sessions/p/k1/context_1.jsonl", "{\"role\":\"user\",\"content\":\"old\"}\n");
                ("kimi", "kimi:k1".into(), p)
            }
            "plain_archive_copy" => {
                let line = claude_line("s1", &open, "lantern visible", json!({}));
                home.write(".claude/projects/p/s1.jsonl", &line);
                let p = home.write("arch/s1.jsonl", &line);
                s.archives.push(Archive {
                    path: home.path("arch").display().to_string(),
                    source: "claude".into(),
                    host: None,
                    files: vec![],
                });
                ("claude", "claude:s1".into(), p)
            }
            _ => unreachable!(),
        };

        std::fs::set_permissions(&locked_file, std::fs::Permissions::from_mode(0o000)).unwrap();
        let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
        let resp = serve::answer(&search_req(&["lantern"], &[source]), &s, &opts, env.clone());
        let shown = serve::answer(&show_req(&conv_ref), &s, &opts, env);
        let _ = std::fs::set_permissions(&locked_file, std::fs::Permissions::from_mode(0o644));

        assert!(refs_of(&resp).is_empty(), "unreadable older copy `{case}` leaked `{conv_ref}` in search: {resp:?}");
        assert!(shown.show.is_none(), "unreadable older copy `{case}` leaked `{conv_ref}` in show: {shown:?}");
    }
}
