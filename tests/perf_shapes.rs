//! Synthetic performance benchmark generator and small-scale speed test.
//!
//! Generates made-up conversation stores matching the six shapes that make
//! `threadgrep serve` slow when hiding rules are active:
//! 1. `giant_family`: one family with many subagents (4,096 at full scale)
//! 2. `many_families`: many families with 50 subagents each
//! 3. `nested_json`: heavily nested/escaped JSON in tool output
//! 4. `non_ascii`: heavy non-ASCII UTF-8 text with `\b` regex rules
//! 5. `many_old_files`: many small old files with a `since` limit (65,536 at full scale)
//! 6. `three_of_200`: 200 matching families where only 3 are allowed
//!
//! By default (`cargo test --test perf_shapes`), runs at a small scale in under
//! a minute and verifies that every shape succeeds and returns valid results.
//!
//! For benchmarking with larger stores, set:
//! - `THREADGREP_PERF_DIR`: directory to write/reuse generated stores
//! - `THREADGREP_PERF_SCALE`: `small` (default), `quarter`, `half`, or `full`
//! - `THREADGREP_PERF_BIN`: path to `threadgrep` binary (default: built binary)
//! - `THREADGREP_PERF_SHAPES`: optional comma-separated subset of shapes
//! - `THREADGREP_PERF_THREADS`: worker threads (default: 6)

use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const QUERY: &str = "lantern calibration";
const SECRET_WORD: &str = "cobalt orchid";
const SECRET_PATTERN_HIT: &str = "zz-9842";

const EXCLUDE_TOML: &str = r#"
folders = ["secret-project"]
titles = ["confidential roadmap"]

[[terms]]
words = ["cobalt orchid", "velvet compass", "amber ledger", "obsidian vault", "crimson beacon"]

[[terms]]
words = ["qx", "zv"]
whole_words = true

[[terms]]
patterns = [
    '\bzz-\d{4}\b',
    '\bsecret[-_ ]?token\b',
    '\bprivate[-_ ]?key[-_ ]?[a-z0-9]{4,}\b',
    '\bconfigur\b',
    '\bdisen\b',
    '\banalis\b',
    '\bstrass\b',
    '\bnaiv\b',
    '\bresum\b',
    '\bcaf\b',
    '\btecn\b',
    '\bblo\b',
    '\bcodif\b',
]
"#;

#[derive(Clone, Copy)]
struct Scale {
    name: &'static str,
    giant_subagents: usize,
    giant_kb: usize,
    many_fam_count: usize,
    many_fam_subagents: usize,
    many_fam_kb: usize,
    nested_convos: usize,
    nested_kb: usize,
    non_ascii_convos: usize,
    non_ascii_kb: usize,
    old_files: usize,
    old_kb: usize,
    three_total: usize,
    three_subagents: usize,
    three_kb: usize,
    codex_roots: usize,
    codex_per_root: usize,
    codex_kb: usize,
    t3_threads: usize,
    t3_events_per_thread: usize,
    t3_event_kb: usize,
}

impl Scale {
    fn from_name(name: &str) -> Self {
        match name {
            "full" => Self {
                name: "full",
                giant_subagents: 4_096,
                giant_kb: 180,
                many_fam_count: 50,
                many_fam_subagents: 50,
                many_fam_kb: 200,
                nested_convos: 120,
                nested_kb: 4_000,
                non_ascii_convos: 120,
                non_ascii_kb: 4_000,
                old_files: 65_536,
                old_kb: 6,
                three_total: 200,
                three_subagents: 15,
                three_kb: 120,
                codex_roots: 16,
                codex_per_root: 200,
                codex_kb: 200,
                t3_threads: 2_000,
                t3_events_per_thread: 40,
                t3_event_kb: 24,
            },
            "half" => Self {
                name: "half",
                giant_subagents: 2_048,
                giant_kb: 180,
                many_fam_count: 25,
                many_fam_subagents: 50,
                many_fam_kb: 200,
                nested_convos: 60,
                nested_kb: 4_000,
                non_ascii_convos: 60,
                non_ascii_kb: 4_000,
                old_files: 32_768,
                old_kb: 6,
                three_total: 100,
                three_subagents: 15,
                three_kb: 120,
                codex_roots: 8,
                codex_per_root: 200,
                codex_kb: 200,
                t3_threads: 1_000,
                t3_events_per_thread: 40,
                t3_event_kb: 24,
            },
            "quarter" => Self {
                name: "quarter",
                giant_subagents: 1_024,
                giant_kb: 180,
                many_fam_count: 13,
                many_fam_subagents: 50,
                many_fam_kb: 200,
                nested_convos: 30,
                nested_kb: 4_000,
                non_ascii_convos: 30,
                non_ascii_kb: 4_000,
                old_files: 16_384,
                old_kb: 6,
                three_total: 50,
                three_subagents: 15,
                three_kb: 120,
                codex_roots: 4,
                codex_per_root: 200,
                codex_kb: 200,
                t3_threads: 500,
                t3_events_per_thread: 40,
                t3_event_kb: 24,
            },
            _ => Self {
                name: "small",
                giant_subagents: 80,
                giant_kb: 12,
                many_fam_count: 8,
                many_fam_subagents: 10,
                many_fam_kb: 12,
                nested_convos: 12,
                nested_kb: 120,
                non_ascii_convos: 12,
                non_ascii_kb: 120,
                old_files: 400,
                old_kb: 4,
                three_total: 24,
                three_subagents: 4,
                three_kb: 12,
                codex_roots: 4,
                codex_per_root: 20,
                codex_kb: 12,
                t3_threads: 60,
                t3_events_per_thread: 8,
                t3_event_kb: 4,
            },
        }
    }
}

/// 2026-11-20, between the two dates of the stores, so that no result follows the clock.
const SINCE: i64 = 1_795_132_800_000;

fn setup_base(root: &Path, threads: usize) -> (PathBuf, PathBuf) {
    let open = root.join("work/open-project");
    let secret = root.join("work/secret-project");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&secret).unwrap();
    fs::create_dir_all(root.join(".claude/projects/p")).unwrap();
    fs::create_dir_all(root.join(".t3/userdata")).unwrap();
    fs::write(root.join(".t3/userdata/environment-id"), "env-perf\n").unwrap();
    let db = rusqlite::Connection::open(root.join(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(
        "create table if not exists orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
         create table if not exists orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text, created_at text, payload_json text);
         create table if not exists orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text, driver text, payload_json text);
         create table if not exists projection_projects(project_id text, workspace_root text);",
    )
    .unwrap();
    fs::write(root.join("exclude.toml"), EXCLUDE_TOML).unwrap();
    fs::create_dir_all(root.join(".config/threadgrep")).unwrap();
    let cfg = format!(
        "[search]\nthreads = {threads}\n\n[serve]\nmax_seconds = 600\n\n[sources.codex]\nenabled = false\n[sources.gemini]\nenabled = false\n[sources.opencode]\nenabled = false\n[sources.qwen]\nenabled = false\n[sources.crush]\nenabled = false\n[sources.goose]\nenabled = false\n[sources.zed]\nenabled = false\n[sources.cline]\nenabled = false\n[sources.continue]\nenabled = false\n[sources.pi]\nenabled = false\n[sources.kimi]\nenabled = false\n[sources.aider]\nenabled = false\n"
    );
    fs::write(root.join(".config/threadgrep/config.toml"), cfg).unwrap();
    (open, secret)
}

fn write_claude_jsonl(
    path: &Path,
    session_id: &str,
    cwd: &str,
    timestamp: &str,
    user_text: &str,
    tool_chunks: &[String],
) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut w = BufWriter::new(File::create(path).unwrap());
    let u = json!({
        "type": "user",
        "sessionId": session_id,
        "cwd": cwd,
        "timestamp": timestamp,
        "message": {"role": "user", "content": [{"type": "text", "text": user_text}]}
    });
    writeln!(w, "{u}").unwrap();
    for (i, chunk) in tool_chunks.iter().enumerate() {
        let a = json!({
            "type": "assistant",
            "sessionId": session_id,
            "cwd": cwd,
            "timestamp": timestamp,
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": format!("Checked step {i} for routine diagnostics.")},
                    {"type": "tool_use", "id": format!("toolu_01perf{i:016}"), "name": "bash", "input": {"command": "echo status"}},
                    {"type": "tool_result", "tool_use_id": format!("toolu_01perf{i:016}"), "content": chunk}
                ]
            }
        });
        writeln!(w, "{a}").unwrap();
    }
    w.flush().unwrap();
}

fn filler_ascii(target_kb: usize, tag: usize) -> Vec<String> {
    let base = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu 0123456789. ";
    let target_bytes = target_kb * 1024;
    let chunk_bytes = 8 * 1024;
    let count = (target_bytes / chunk_bytes).max(1);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut s = String::with_capacity(chunk_bytes + 64);
        s.push_str(&format!("log-{tag}-{i}: "));
        while s.len() < chunk_bytes {
            s.push_str(base);
        }
        out.push(s);
    }
    out
}

fn filler_nested_json(target_kb: usize, tag: usize) -> Vec<String> {
    let inner = json!({
        "status": "ok",
        "path": "C:\\Users\\dev\\logs\\run\nline2\tcol",
        "url": "https://example.invalid/api?a=1&mode=fast&page=2",
        "html": "<div>status &amp; metrics &lt;ok&gt;</div>",
        "items": (0..12).map(|k| format!("entry-{k}-item")).collect::<Vec<_>>(),
    })
    .to_string();
    let mid = json!({"layer": 2, "tag": tag, "raw": inner, "note": "escaped \"quotes\" and %20 values"}).to_string();
    let outer = json!({"layer": 3, "payload": mid, "meta": {"escaped": "a\\b\\c\n\tok"}}).to_string();
    let target_bytes = target_kb * 1024;
    let chunk_bytes = 16 * 1024;
    let count = (target_bytes / chunk_bytes).max(1);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut s = String::with_capacity(chunk_bytes + outer.len());
        s.push_str(&format!("{{\"chunk\":{i},\"records\":["));
        let mut first = true;
        while s.len() < chunk_bytes {
            if !first {
                s.push(',');
            }
            first = false;
            s.push_str(&outer);
        }
        s.push_str("]}");
        out.push(s);
    }
    out
}

fn filler_non_ascii(target_kb: usize, tag: usize) -> Vec<String> {
    let base = "Información técnica sobre configuración, diseño y análisis de codificación: café naïve résumé über straße Größe. 日本語のテキストと漢字のテスト。中文测试内容和标点符号。Кириллица проверка текста и кодировки. 🚀🔧✨ ";
    let target_bytes = target_kb * 1024;
    let chunk_bytes = 8 * 1024;
    let count = (target_bytes / chunk_bytes).max(1);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut s = String::with_capacity(chunk_bytes + 128);
        s.push_str(&format!("bloque-{tag}-{i}: "));
        while s.len() < chunk_bytes {
            s.push_str(base);
        }
        out.push(s);
    }
    out
}

fn uuid_id(kind: u32, idx: usize) -> String {
    format!("{kind:08x}-0000-4000-8000-{idx:012x}")
}

fn write_codex_jsonl(
    path: &Path,
    id: &str,
    parent_id: Option<&str>,
    cwd: &str,
    timestamp: &str,
    user_text: &str,
    tool_chunks: &[String],
) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut w = BufWriter::new(File::create(path).unwrap());
    let meta = match parent_id {
        Some(p) => json!({
            "type": "session_meta",
            "timestamp": timestamp,
            "payload": {
                "id": id,
                "cwd": cwd,
                "thread_source": "subagent",
                "source": {"subagent": {"thread_spawn": {"parent_thread_id": p, "depth": 1}}}
            }
        }),
        None => json!({
            "type": "session_meta",
            "timestamp": timestamp,
            "payload": {"id": id, "cwd": cwd, "source": "cli", "thread_source": "user"}
        }),
    };
    writeln!(w, "{meta}").unwrap();
    let u = json!({
        "type": "response_item",
        "timestamp": timestamp,
        "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": user_text}]}
    });
    writeln!(w, "{u}").unwrap();
    for (i, chunk) in tool_chunks.iter().enumerate() {
        let a = json!({
            "type": "response_item",
            "timestamp": timestamp,
            "payload": {"type": "function_call_output", "call_id": format!("call_{i:04}"), "output": chunk}
        });
        writeln!(w, "{a}").unwrap();
        let m = json!({
            "type": "event_msg",
            "timestamp": timestamp,
            "payload": {"type": "agent_message", "message": format!("Step {i} complete for routine diagnostics.")}
        });
        writeln!(w, "{m}").unwrap();
    }
    w.flush().unwrap();
}

fn generate_shape(root: &Path, shape: &str, scale: Scale, threads: usize) {
    let marker = root.join(format!(".ready-{}-{}", shape, scale.name));
    if marker.exists() {
        return;
    }
    if root.exists() {
        fs::remove_dir_all(root).unwrap();
    }
    let (open, _secret) = setup_base(root, threads);
    let open_str = open.to_str().unwrap();
    let proj = root.join(".claude/projects/p");
    let recent_ts = "2026-12-20T10:00:00.000Z";
    let old_ts = "2024-06-15T10:00:00.000Z";

    match shape {
        "giant_family" => {
            let parent = uuid_id(1, 0);
            write_claude_jsonl(
                &proj.join(format!("{parent}.jsonl")),
                &parent,
                open_str,
                recent_ts,
                &format!("We need to run {QUERY} on the main optical bench."),
                &filler_ascii(scale.giant_kb, 0),
            );
            let sub_dir = proj.join(&parent).join("subagents");
            fs::create_dir_all(&sub_dir).unwrap();
            let base_chunks = filler_ascii(scale.giant_kb, 1);
            for i in 0..scale.giant_subagents {
                write_claude_jsonl(
                    &sub_dir.join(format!("agent-{i:04}.jsonl")),
                    &parent,
                    open_str,
                    recent_ts,
                    &format!("Subagent {i} inspecting bench alignment."),
                    &base_chunks,
                );
            }
            for i in 1..=20 {
                let id = uuid_id(1, i);
                let text = if i <= 5 {
                    format!("Routine {QUERY} note number {i}.")
                } else {
                    format!("Unrelated build log {i}.")
                };
                write_claude_jsonl(
                    &proj.join(format!("{id}.jsonl")),
                    &id,
                    open_str,
                    recent_ts,
                    &text,
                    &filler_ascii(16, i),
                );
            }
        }
        "many_families" => {
            let base_chunks = filler_ascii(scale.many_fam_kb, 2);
            for f in 0..scale.many_fam_count {
                let parent = uuid_id(2, f);
                let matches = f < 15;
                let hidden = matches && (f % 2 == 0);
                let text = if matches {
                    format!("Family {f} discussing {QUERY} parameters.")
                } else {
                    format!("Family {f} routine maintenance.")
                };
                write_claude_jsonl(
                    &proj.join(format!("{parent}.jsonl")),
                    &parent,
                    open_str,
                    recent_ts,
                    &text,
                    &base_chunks,
                );
                let sub_dir = proj.join(&parent).join("subagents");
                fs::create_dir_all(&sub_dir).unwrap();
                for s in 0..scale.many_fam_subagents {
                    let mut chunks = base_chunks.clone();
                    if hidden && s == scale.many_fam_subagents / 2 {
                        chunks[0].push_str(&format!(" note: {SECRET_WORD} "));
                    }
                    write_claude_jsonl(
                        &sub_dir.join(format!("agent-f{f:04}-{s:04}.jsonl")),
                        &parent,
                        open_str,
                        recent_ts,
                        &format!("Subagent {s} of family {f}."),
                        &chunks,
                    );
                }
            }
        }
        "nested_json" => {
            let base_chunks = filler_nested_json(scale.nested_kb, 3);
            for i in 0..scale.nested_convos {
                let id = uuid_id(3, i);
                let matches = i < 15;
                let hidden = matches && i < 6;
                let text = if matches {
                    format!("Nested tool payload {i} for {QUERY}.")
                } else {
                    format!("Nested tool payload {i} without match.")
                };
                let mut chunks = base_chunks.clone();
                if hidden {
                    let last = chunks.len() - 1;
                    chunks[last].push_str(&format!(" {SECRET_WORD}"));
                }
                write_claude_jsonl(&proj.join(format!("{id}.jsonl")), &id, open_str, recent_ts, &text, &chunks);
            }
        }
        "non_ascii" => {
            // Add a digit-only \b pattern (no fixed-letter needle), as in SSN/ID rules,
            // so the regex engine runs on every non-ASCII text.
            let mut rules = EXCLUDE_TOML.to_owned();
            rules.push_str("\n[[terms]]\npatterns = ['\\b\\d{3}-\\d{2}-\\d{4}\\b']\n");
            fs::write(root.join("exclude.toml"), rules).unwrap();
            let base_chunks = filler_non_ascii(scale.non_ascii_kb, 4);
            for i in 0..scale.non_ascii_convos {
                let id = uuid_id(4, i);
                let matches = i < 15;
                let hidden = matches && i < 6;
                let text = if matches {
                    format!("Revisión técnica {i} para {QUERY} en español.")
                } else {
                    format!("Revisión técnica {i} sin coincidencia.")
                };
                let mut chunks = base_chunks.clone();
                if hidden {
                    let last = chunks.len() - 1;
                    chunks[last].push_str(&format!(" código {SECRET_PATTERN_HIT} "));
                }
                write_claude_jsonl(&proj.join(format!("{id}.jsonl")), &id, open_str, recent_ts, &text, &chunks);
            }
        }
        "many_old_files" => {
            let old_chunks = filler_ascii(scale.old_kb, 5);
            for i in 0..scale.old_files {
                let id = uuid_id(5, i);
                write_claude_jsonl(
                    &proj.join(format!("{id}.jsonl")),
                    &id,
                    open_str,
                    old_ts,
                    &format!("Historical log {i} from two years ago about {QUERY}."),
                    &old_chunks,
                );
            }
            for i in 0..12 {
                let id = uuid_id(50, i);
                write_claude_jsonl(
                    &proj.join(format!("{id}.jsonl")),
                    &id,
                    open_str,
                    recent_ts,
                    &format!("Recent note {i} about {QUERY}."),
                    &old_chunks,
                );
            }
        }
        "three_of_200" => {
            let base_chunks = filler_ascii(scale.three_kb, 6);
            for f in 0..scale.three_total {
                let parent = uuid_id(6, f);
                let allowed = f < 3;
                let hide_in_parent = !allowed && (f % 2 == 0);
                let hide_in_sub = !allowed && !hide_in_parent;
                let mut p_chunks = base_chunks.clone();
                if hide_in_parent {
                    let last = p_chunks.len() - 1;
                    p_chunks[last].push_str(&format!(" {SECRET_WORD} "));
                }
                write_claude_jsonl(
                    &proj.join(format!("{parent}.jsonl")),
                    &parent,
                    open_str,
                    recent_ts,
                    &format!("Candidate {f} for {QUERY} check."),
                    &p_chunks,
                );
                let sub_dir = proj.join(&parent).join("subagents");
                fs::create_dir_all(&sub_dir).unwrap();
                for s in 0..scale.three_subagents {
                    let mut chunks = base_chunks.clone();
                    if hide_in_sub && s == scale.three_subagents - 1 {
                        let last = chunks.len() - 1;
                        chunks[last].push_str(&format!(" {SECRET_WORD} "));
                    }
                    write_claude_jsonl(
                        &sub_dir.join(format!("agent-c{f:04}-{s:04}.jsonl")),
                        &parent,
                        open_str,
                        recent_ts,
                        &format!("Subagent {s} of candidate {f}."),
                        &chunks,
                    );
                }
            }
        }
        "codex_many_roots" => {
            let mut roots = Vec::new();
            let base_chunks = filler_ascii(scale.codex_kb, 7);
            for a in 0..scale.codex_roots {
                let acct = root.join(format!(".codex-acct-{a:02}"));
                let sess = acct.join("sessions/2026/12/20");
                fs::create_dir_all(&sess).unwrap();
                roots.push(acct.to_str().unwrap().to_owned());
                let mut idx_w = BufWriter::new(File::create(acct.join("session_index.jsonl")).unwrap());
                // Also add extra index lines for conversations without a file.
                for extra in 0..(scale.codex_per_root * 4) {
                    let eid = uuid_id(700 + a as u32, extra);
                    writeln!(idx_w, "{{\"id\":\"{eid}\",\"thread_name\":\"Archived note {extra}\"}}").unwrap();
                }
                for i in 0..scale.codex_per_root {
                    let id = uuid_id(70 + a as u32, i);
                    let is_sub = i % 5 != 0;
                    let parent = is_sub.then(|| uuid_id(70 + a as u32, (i / 5) * 5));
                    let matches = !is_sub && a < 4 && i < 10;
                    let hidden = matches && (a % 2 == 0);
                    let text = if matches {
                        format!("Account {a} session {i} running {QUERY} checks.")
                    } else {
                        format!("Account {a} session {i} routine work.")
                    };
                    let mut chunks = base_chunks.clone();
                    if hidden {
                        let last = chunks.len() - 1;
                        chunks[last].push_str(&format!(" {SECRET_WORD} "));
                    }
                    write_codex_jsonl(
                        &sess.join(format!("rollout-2026-12-20T10-00-00-{id}.jsonl")),
                        &id,
                        parent.as_deref(),
                        open_str,
                        recent_ts,
                        &text,
                        &chunks,
                    );
                    writeln!(idx_w, "{{\"id\":\"{id}\",\"thread_name\":\"Session {a}-{i}\"}}").unwrap();
                }
                idx_w.flush().unwrap();
            }
            let roots_toml: Vec<String> = roots.iter().map(|r| format!("\"{r}\"")).collect();
            let cfg = format!(
                "[search]\nthreads = {threads}\n\n[serve]\nmax_seconds = 600\n\n[sources.codex]\nenabled = true\ndefault_roots = false\nroots = [{}]\n\n[sources.claude]\nenabled = false\n[sources.gemini]\nenabled = false\n[sources.opencode]\nenabled = false\n[sources.qwen]\nenabled = false\n[sources.crush]\nenabled = false\n[sources.goose]\nenabled = false\n[sources.zed]\nenabled = false\n[sources.cline]\nenabled = false\n[sources.continue]\nenabled = false\n[sources.pi]\nenabled = false\n[sources.kimi]\nenabled = false\n[sources.aider]\nenabled = false\n",
                roots_toml.join(", ")
            );
            fs::write(root.join(".config/threadgrep/config.toml"), cfg).unwrap();
        }
        "t3_large_db" => {
            let db_path = root.join(".t3/userdata/statev2.sqlite");
            let mut db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "pragma journal_mode = WAL;
                 pragma synchronous = OFF;
                 create table if not exists orchestration_v2_events(event_id integer primary key, thread_id text, payload_json text);
                 create index if not exists idx_v2_msg_thread on orchestration_v2_projection_messages(thread_id);
                 create index if not exists idx_v2_evt_thread on orchestration_v2_events(thread_id);
                 insert or ignore into projection_projects values('p1', 'OPEN_PLACEHOLDER');",
            )
            .unwrap();
            db.execute("update projection_projects set workspace_root = ?1 where project_id = 'p1'", [open_str])
                .unwrap();
            let base_pad = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november "
                .repeat(scale.t3_event_kb * 12);
            let tx = db.transaction().unwrap();
            {
                let mut ins_t = tx
                    .prepare("insert into orchestration_v2_projection_threads values(?1,'p1',?2,null,null,?3)")
                    .unwrap();
                let mut ins_m =
                    tx.prepare("insert into orchestration_v2_projection_messages values(?1,?2,?3,?4,?5)").unwrap();
                let mut ins_e =
                    tx.prepare("insert into orchestration_v2_events(thread_id, payload_json) values(?1,?2)").unwrap();
                let mut ins_p = tx
                    .prepare("insert into orchestration_v2_projection_provider_threads values(?1,?2,'claudeAgent',?3)")
                    .unwrap();
                for t in 0..scale.t3_threads {
                    let tid = format!("t3-{t:05}");
                    let is_sub = t % 10 != 0;
                    let parent = format!("t3-{:05}", (t / 10) * 10);
                    let payload = if is_sub {
                        format!(
                            "{{\"lineage\":{{\"relationshipToParent\":\"subagent\",\"parentThreadId\":\"{parent}\"}}}}"
                        )
                    } else {
                        "{}".to_owned()
                    };
                    ins_t.execute([tid.as_str(), &format!("Thread {t}"), payload.as_str()]).unwrap();
                    let cid = uuid_id(80, t);
                    ins_p
                        .execute([
                            format!("pt-{t:05}").as_str(),
                            tid.as_str(),
                            format!("{{\"nativeThreadRef\":{{\"nativeId\":\"{cid}\"}}}}").as_str(),
                        ])
                        .unwrap();
                    let matches = !is_sub && t < 150;
                    let hidden = matches && t < (scale.t3_threads / 2).min(60);
                    let u_text = if matches {
                        format!("T3 thread {t} investigating {QUERY} metrics.")
                    } else {
                        format!("T3 thread {t} normal build notes.")
                    };
                    ins_m
                        .execute([
                            format!("m-{t:05}-u").as_str(),
                            tid.as_str(),
                            "user",
                            recent_ts,
                            &json!({"text": u_text, "createdBy": "user"}).to_string(),
                        ])
                        .unwrap();
                    ins_m
                        .execute([
                            format!("m-{t:05}-a").as_str(),
                            tid.as_str(),
                            "assistant",
                            recent_ts,
                            &json!({"text": format!("Assistant reply for thread {t}.")}).to_string(),
                        ])
                        .unwrap();
                    for e in 0..scale.t3_events_per_thread {
                        let extra = if hidden && e == scale.t3_events_per_thread - 1 {
                            format!(" {SECRET_WORD}")
                        } else {
                            String::new()
                        };
                        let ev = format!("{{\"kind\":\"tool_output\",\"step\":{e},\"data\":\"{base_pad}{extra}\"}}");
                        ins_e.execute([tid.as_str(), ev.as_str()]).unwrap();
                    }
                }
            }
            tx.commit().unwrap();
            db.execute_batch("pragma wal_checkpoint(TRUNCATE);").unwrap();
        }
        "mixed_store" => {
            // Many Codex roots and many Claude families in one store,
            // to surface any O(files * families) cost.
            let mut roots = Vec::new();
            let codex_chunks = filler_ascii(1_000, 9);
            for a in 0..16usize {
                let acct = root.join(format!(".codex-acct-{a:02}"));
                let sess = acct.join("sessions/2026/12/20");
                fs::create_dir_all(&sess).unwrap();
                roots.push(acct.to_str().unwrap().to_owned());
                let mut idx_w = BufWriter::new(File::create(acct.join("session_index.jsonl")).unwrap());
                for i in 0..512usize {
                    let id = uuid_id(90 + a as u32, i);
                    let is_sub = i % 10 != 0;
                    let parent = is_sub.then(|| uuid_id(90 + a as u32, (i / 10) * 10));
                    let matches = !is_sub && a < 4 && i < 30;
                    let text = if matches {
                        format!("Huge codex {a}-{i} for {QUERY}.")
                    } else {
                        format!("Huge codex {a}-{i} routine.")
                    };
                    write_codex_jsonl(
                        &sess.join(format!("rollout-2026-12-20T10-00-00-{id}.jsonl")),
                        &id,
                        parent.as_deref(),
                        open_str,
                        recent_ts,
                        &text,
                        &codex_chunks,
                    );
                    writeln!(idx_w, "{{\"id\":\"{id}\",\"thread_name\":\"Huge {a}-{i}\"}}").unwrap();
                }
                idx_w.flush().unwrap();
            }
            let claude_chunks = filler_ascii(1_000, 10);
            for f in 0..256usize {
                let parent = uuid_id(95, f);
                let matches = f < 12;
                let text = if matches {
                    format!("Huge claude family {f} for {QUERY}.")
                } else {
                    format!("Huge claude family {f} routine.")
                };
                write_claude_jsonl(
                    &proj.join(format!("{parent}.jsonl")),
                    &parent,
                    open_str,
                    recent_ts,
                    &text,
                    &claude_chunks,
                );
                let sub_dir = proj.join(&parent).join("subagents");
                fs::create_dir_all(&sub_dir).unwrap();
                for s in 0..49usize {
                    write_claude_jsonl(
                        &sub_dir.join(format!("agent-h{f:04}-{s:03}.jsonl")),
                        &parent,
                        open_str,
                        recent_ts,
                        &format!("Huge sub {f}-{s}."),
                        &claude_chunks,
                    );
                }
            }
            let roots_toml: Vec<String> = roots.iter().map(|r| format!("\"{r}\"")).collect();
            let cfg = format!(
                "[search]\nthreads = {threads}\n\n[serve]\nmax_seconds = 600\n\n[sources.codex]\nenabled = true\ndefault_roots = false\nroots = [{}]\n\n[sources.gemini]\nenabled = false\n[sources.opencode]\nenabled = false\n[sources.qwen]\nenabled = false\n[sources.crush]\nenabled = false\n[sources.goose]\nenabled = false\n[sources.zed]\nenabled = false\n[sources.cline]\nenabled = false\n[sources.continue]\nenabled = false\n[sources.pi]\nenabled = false\n[sources.kimi]\nenabled = false\n[sources.aider]\nenabled = false\n",
                roots_toml.join(", ")
            );
            fs::write(root.join(".config/threadgrep/config.toml"), cfg).unwrap();
        }
        "t3_indexed_db" => {
            // T3 SQLite DB (indexed messages + indexed events +
            // unindexed large audit_log) + few candidate families (1 giant family
            // with Claude transcripts + 10 small families of 10 records each).
            let (total_threads, giant_subs, msg_kb, evt_rows, evt_kb, audit_rows, audit_kb, claude_kb) =
                if scale.name == "full" {
                    (8_192usize, 2_048usize, 64usize, 8usize, 64usize, 4usize, 64usize, 256usize)
                } else {
                    (120usize, 40usize, 4usize, 4usize, 4usize, 2usize, 4usize, 8usize)
                };
            let db_path = root.join(".t3/userdata/statev2.sqlite");
            let mut db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "pragma journal_mode = OFF;
                 pragma synchronous = OFF;
                 pragma temp_store = MEMORY;
                 create table if not exists orchestration_v2_events(event_id integer primary key, thread_id text, payload_json text);
                 create table if not exists orchestration_v2_audit_log(audit_id integer primary key, thread_id text, payload_json text);
                 create index if not exists idx_v2_msg_thread on orchestration_v2_projection_messages(thread_id);
                 create index if not exists idx_v2_evt_thread on orchestration_v2_events(thread_id);
                 insert or ignore into projection_projects values('p1', 'OPEN_PLACEHOLDER');",
            )
            .unwrap();
            db.execute("update projection_projects set workspace_root = ?1 where project_id = 'p1'", [open_str])
                .unwrap();

            let make_pad = |kb: usize, tag: &str| {
                let unit = format!(
                    "{tag} alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november "
                );
                let target = kb * 1024;
                let mut s = String::with_capacity(target + unit.len());
                while s.len() < target {
                    s.push_str(&unit);
                }
                s.truncate(target);
                s
            };
            let msg_pad = make_pad(msg_kb, "msg");
            let evt_pad = make_pad(evt_kb, "evt");
            let audit_pad = make_pad(audit_kb, "aud");
            let evt_clean_json = format!("{{\"kind\":\"tool_output\",\"data\":\"{evt_pad}\"}}");
            let evt_secret_json = format!("{{\"kind\":\"tool_output\",\"data\":\"{evt_pad} {SECRET_WORD}\"}}");
            let audit_clean_json = format!("{{\"kind\":\"audit\",\"data\":\"{audit_pad}\"}}");
            let audit_secret_json = format!("{{\"kind\":\"audit\",\"data\":\"{audit_pad} {SECRET_WORD}\"}}");
            let msg_bg_json = json!({"text": format!("Routine assistant turn: {msg_pad}")}).to_string();

            let tx = db.transaction().unwrap();
            {
                let mut ins_t = tx
                    .prepare("insert into orchestration_v2_projection_threads values(?1,'p1',?2,null,null,?3)")
                    .unwrap();
                let mut ins_m =
                    tx.prepare("insert into orchestration_v2_projection_messages values(?1,?2,?3,?4,?5)").unwrap();
                let mut ins_e =
                    tx.prepare("insert into orchestration_v2_events(thread_id, payload_json) values(?1,?2)").unwrap();
                let mut ins_a = tx
                    .prepare("insert into orchestration_v2_audit_log(thread_id, payload_json) values(?1,?2)")
                    .unwrap();
                let mut ins_p = tx
                    .prepare("insert into orchestration_v2_projection_provider_threads values(?1,?2,'claudeAgent',?3)")
                    .unwrap();

                let small_start = giant_subs + 1;
                let small_end = small_start + 100; // 10 families x 10 records
                for t in 0..total_threads {
                    let tid = format!("t3-{t:05}");
                    let (_is_sub, parent, matches, hide_in_evt, hide_in_audit) = if t == 0 {
                        (false, None, true, false, false)
                    } else if t <= giant_subs {
                        (true, Some("t3-00000".to_owned()), false, false, false)
                    } else if t < small_end {
                        let rel = t - small_start;
                        let fam = rel / 10;
                        let is_s = rel % 10 != 0;
                        let par = format!("t3-{:05}", small_start + fam * 10);
                        // 2 of the 10 small families are hidden (one in indexed events, one in unindexed audit_log)
                        (is_s, is_s.then_some(par), !is_s, !is_s && fam == 1, !is_s && fam == 2)
                    } else {
                        (false, None, false, false, false)
                    };
                    let payload = match &parent {
                        Some(p) => format!(
                            "{{\"lineage\":{{\"relationshipToParent\":\"subagent\",\"parentThreadId\":\"{p}\"}}}}"
                        ),
                        None => "{}".to_owned(),
                    };
                    ins_t.execute([tid.as_str(), &format!("Thread {t}"), payload.as_str()]).unwrap();
                    let native_id = if t > 0 && t <= giant_subs { format!("agent-r{t:05}") } else { uuid_id(99, t) };
                    ins_p
                        .execute([
                            format!("pt-{t:05}").as_str(),
                            tid.as_str(),
                            format!("{{\"nativeThreadRef\":{{\"nativeId\":\"{native_id}\"}}}}").as_str(),
                        ])
                        .unwrap();
                    let u_text = if matches {
                        format!("Thread {t} investigating {QUERY} calibration report.")
                    } else {
                        format!("Thread {t} routine build notes.")
                    };
                    ins_m
                        .execute([
                            format!("m-{t:05}-u").as_str(),
                            tid.as_str(),
                            "user",
                            recent_ts,
                            &json!({"text": u_text, "createdBy": "user"}).to_string(),
                        ])
                        .unwrap();
                    ins_m
                        .execute([
                            format!("m-{t:05}-a").as_str(),
                            tid.as_str(),
                            "assistant",
                            recent_ts,
                            msg_bg_json.as_str(),
                        ])
                        .unwrap();
                    for e in 0..evt_rows {
                        let ev = if hide_in_evt && e == evt_rows - 1 {
                            evt_secret_json.as_str()
                        } else {
                            evt_clean_json.as_str()
                        };
                        ins_e.execute([tid.as_str(), ev]).unwrap();
                    }
                    for a in 0..audit_rows {
                        let au = if hide_in_audit && a == audit_rows - 1 {
                            audit_secret_json.as_str()
                        } else {
                            audit_clean_json.as_str()
                        };
                        ins_a.execute([tid.as_str(), au]).unwrap();
                    }
                }
            }
            tx.commit().unwrap();
            db.execute_batch("pragma journal_mode = WAL; pragma wal_checkpoint(TRUNCATE);").unwrap();

            // Write Claude transcripts for the giant family (parent + giant_subs subagents)
            // and the 10 small candidate families so Gate::check also reads transcripts.
            let claude_chunks = filler_ascii(claude_kb, 99);
            let giant_cid = uuid_id(99, 0);
            write_claude_jsonl(
                &proj.join(format!("{giant_cid}.jsonl")),
                &giant_cid,
                open_str,
                recent_ts,
                &format!("Giant parent investigating {QUERY} calibration report."),
                &claude_chunks,
            );
            let giant_sub_dir = proj.join(&giant_cid).join("subagents");
            fs::create_dir_all(&giant_sub_dir).unwrap();
            for s in 1..=giant_subs {
                write_claude_jsonl(
                    &giant_sub_dir.join(format!("agent-r{s:05}.jsonl")),
                    &giant_cid,
                    open_str,
                    recent_ts,
                    &format!("Giant subagent {s} routine."),
                    &claude_chunks,
                );
            }
        }
        other => panic!("unknown shape: {other}"),
    }
    fs::write(marker, "ok\n").unwrap();
}

fn dir_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                if let Ok(m) = p.symlink_metadata() {
                    if m.is_dir() {
                        stack.push(p);
                    } else {
                        total += m.len();
                    }
                }
            }
        }
    }
    total
}

fn run_serve(bin: &Path, home: &Path, guarded: bool, cache: bool, since: Option<i64>) -> (Duration, Value) {
    let mut args = vec!["serve".to_owned(), "--home".to_owned(), home.to_str().unwrap().to_owned()];
    if guarded {
        args.extend([
            "--strict".to_owned(),
            "--exclude-file".to_owned(),
            home.join("exclude.toml").to_str().unwrap().to_owned(),
            "--hide-parents".to_owned(),
            "--no-subagents".to_owned(),
        ]);
        if cache {
            args.extend(["--set".to_owned(), format!("serve.cache={}", home.join("cache").display())]);
        }
    }
    let mut search = json!({
        "queries": [QUERY],
        "limit": 10,
    });
    if let Some(s) = since {
        search["since"] = json!(s);
    }
    let req = json!({"version": 1, "search": search}).to_string() + "\n";

    let start = Instant::now();
    let mut child = Command::new(bin)
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(req.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let elapsed = start.elapsed();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "serve failed (guarded={guarded}): stdout={stdout} stderr={stderr}");
    let val: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("bad json: {e}: {stdout}"));
    assert!(val["error"].is_null(), "serve returned error: {val}");
    (elapsed, val)
}

#[test]
fn perf_shapes_smoke_and_bench() {
    let scale_name = std::env::var("THREADGREP_PERF_SCALE").unwrap_or_else(|_| "small".into());
    let scale = Scale::from_name(&scale_name);
    let threads: usize = std::env::var("THREADGREP_PERF_THREADS").ok().and_then(|s| s.parse().ok()).unwrap_or(6);
    let bin = std::env::var("THREADGREP_PERF_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_BIN_EXE_threadgrep")));

    let all_shapes = [
        "giant_family",
        "many_families",
        "nested_json",
        "non_ascii",
        "many_old_files",
        "three_of_200",
        "codex_many_roots",
        "t3_large_db",
    ];
    let selected: Vec<String> = match std::env::var("THREADGREP_PERF_SHAPES") {
        Ok(s) if !s.is_empty() => s.split(',').map(|x| x.trim().to_owned()).collect(),
        _ => all_shapes.iter().map(|s| (*s).to_owned()).collect(),
    };

    let tmp;
    let base_dir = match std::env::var("THREADGREP_PERF_DIR") {
        Ok(d) if !d.is_empty() => {
            let p = PathBuf::from(d);
            fs::create_dir_all(&p).unwrap();
            p
        }
        _ => {
            tmp = tempfile::tempdir().unwrap();
            tmp.path().to_path_buf()
        }
    };

    let total_start = Instant::now();
    eprintln!("\n=== perf_shapes scale={} threads={} bin={} ===", scale.name, threads, bin.display());
    eprintln!(
        "{:<16} {:>8} {:>10} {:>10} {:>10} {:>7} {:>6}",
        "shape", "MB", "no_rules", "cold", "warm", "ratio", "hits"
    );

    for shape in &selected {
        let store_dir = base_dir.join(format!("{}-{}", shape, scale.name));
        generate_shape(&store_dir, shape, scale, threads);
        let mb = dir_bytes(&store_dir) as f64 / (1024.0 * 1024.0);
        let since = if shape == "many_old_files" { Some(SINCE) } else { None };

        // Clear cache before cold run
        let _ = fs::remove_dir_all(store_dir.join("cache"));

        let (t_plain, v_plain) = run_serve(&bin, &store_dir, false, false, since);
        let (t_cold, v_cold) = run_serve(&bin, &store_dir, true, true, since);
        let (t_warm, v_warm) = run_serve(&bin, &store_dir, true, true, since);

        let hits_cold = v_cold["search"]["conversations"].as_array().unwrap().len();
        assert_eq!(v_cold, v_warm, "cold vs warm mismatch on {shape}");
        assert!(hits_cold > 0, "expected hits on {shape}, plain={}", v_plain["search"]["conversations"]);
        if shape == "three_of_200" {
            assert_eq!(hits_cold, 3, "expected exactly 3 allowed hits on three_of_200");
        }
        let ratio = t_cold.as_secs_f64() / t_plain.as_secs_f64().max(1e-6);
        eprintln!(
            "{:<16} {:>8.1} {:>9.3}s {:>9.3}s {:>9.3}s {:>6.2}x {:>6}",
            shape,
            mb,
            t_plain.as_secs_f64(),
            t_cold.as_secs_f64(),
            t_warm.as_secs_f64(),
            ratio,
            hits_cold
        );
    }
    eprintln!("total elapsed: {:.2}s", total_start.elapsed().as_secs_f64());
}
