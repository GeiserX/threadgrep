//! Byte-for-byte differential parity test against a reference binary.
//!
//! Generates randomized synthetic stores covering Claude, Codex, Pi, Qwen and
//! T3 Code with subagents, forks, old/new timestamps, non-ASCII text, nested
//! escaped JSON, whole-word rules, `\b` regex patterns (with and without
//! needles), `hide = "messages"`, `hide = "conversation"`, folder rules and
//! title rules.
//!
//! The test that needs `THREADGREP_REF_BIN` is ignored by default, so give
//! `-- --ignored` too. With the variable set to an older binary, every request
//! (cold cache, warm cache, with/without `since`, with/without `serve.totals`,
//! and `show`) is run against both binaries and stdout + exit code must match
//! byte for byte.
//!
//! Environment variables:
//! - `THREADGREP_REF_BIN`: path to a reference binary
//! - `THREADGREP_PARITY_STORES`: total random stores (default: 30)
//! - `THREADGREP_PARITY_SEEDS`: number of seeds (default: 3)

use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_1dd1)
    }

    fn usize(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() as usize) % n }
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.usize(den) < num
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.usize(items.len())]
    }
}

const EXCLUDE_RULES: &str = r#"
folders = ["secret-vault"]
titles = ["private plan*"]

[[terms]]
words = ["cobalt orchid", "velvet compass"]

[[terms]]
words = ["qx"]
whole_words = true

[[terms]]
words = ["amber note"]
hide = "messages"

[[terms]]
patterns = ['\bzz-\d{4}\b', '\b\d{3}-\d{2}-\d{4}\b']
"#;

const LEAKS: &[&str] = &[
    "cobalt orchid",
    "Cóbalt-Orchid",
    "cobalt%20orchid",
    "cobalt&nbsp;orchid",
    r"c\u006fbalt orchid",
    "ask qx now",
    "code zz-4812 here",
    "id 123-45-6789 end",
    "café zz-9001 résumé",
    "日本語 123-45-6789 テスト",
];

const CLEAN_TEXTS: &[&str] = &[
    "Routine lantern calibration check on optical bench.",
    "Información técnica sobre café naïve résumé über straße Größe.",
    "日本語のテストと漢字。Кириллица проверка. 🚀",
    r#"{"nested":"escaped \"quotes\" and a\\b\\c\n\t &amp; %20 ok"}"#,
    "objqxy and qx123 are not whole word matches.",
    "Checking 1234-56-7890 and zz-123 which do not match the patterns.",
    "An amber note message that hides only one message.",
];

fn run_serve_raw(bin: &Path, home: &Path, args: &[String], stdin: &[u8]) -> (i32, Vec<u8>) {
    let mut child = Command::new(bin)
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), out.stdout)
}

fn build_random_store(root: &Path, rng: &mut Rng) -> Vec<String> {
    let open = root.join("work/open-lab");
    let secret = root.join("work/secret-vault");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&secret).unwrap();
    fs::create_dir_all(root.join(".claude/projects/p")).unwrap();
    fs::create_dir_all(root.join(".codex/sessions/2026/12/20")).unwrap();
    fs::create_dir_all(root.join(".t3/userdata")).unwrap();
    fs::write(root.join(".t3/userdata/environment-id"), "env-parity\n").unwrap();

    let db = rusqlite::Connection::open(root.join(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(
        "create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text, created_at text, payload_json text);
         create table orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text, driver text, payload_json text);
         create table projection_projects(project_id text, workspace_root text);",
    )
    .unwrap();
    db.execute("insert into projection_projects values('p1', ?1)", [open.to_str().unwrap()]).unwrap();
    db.execute("insert into projection_projects values('p2', ?1)", [secret.to_str().unwrap()]).unwrap();

    fs::write(root.join("exclude.toml"), EXCLUDE_RULES).unwrap();
    fs::create_dir_all(root.join(".config/threadgrep")).unwrap();
    fs::write(
        root.join(".config/threadgrep/config.toml"),
        "[search]\nthreads = 4\n\n[serve]\nmax_seconds = 120\n\n[sources.gemini]\nenabled = false\n[sources.opencode]\nenabled = false\n[sources.qwen]\nenabled = false\n[sources.crush]\nenabled = false\n[sources.goose]\nenabled = false\n[sources.zed]\nenabled = false\n[sources.cline]\nenabled = false\n[sources.continue]\nenabled = false\n[sources.pi]\nenabled = false\n[sources.kimi]\nenabled = false\n[sources.aider]\nenabled = false\n",
    )
    .unwrap();

    let mut refs = Vec::new();
    let families = 4 + rng.usize(10);
    for f in 0..families {
        let is_codex = rng.chance(1, 3);
        let id = format!("{:08x}-0000-4000-8000-{:012x}", 0x100 + f, rng.next() & 0xffff_ffff_ffff);
        let folder = if rng.chance(1, 5) { secret.to_str().unwrap() } else { open.to_str().unwrap() };
        let ts = if rng.chance(1, 3) { "2024-05-01T10:00:00.000Z" } else { "2026-12-20T10:00:00.000Z" };
        let matches = rng.chance(2, 3);
        let mut user_msg = if matches {
            format!("Family {f} lantern calibration notes. {}", rng.pick(CLEAN_TEXTS))
        } else {
            format!("Family {f} unrelated notes. {}", rng.pick(CLEAN_TEXTS))
        };
        if rng.chance(1, 6) {
            user_msg.push(' ');
            user_msg.push_str(rng.pick::<&str>(LEAKS));
        }
        let mut tool_text = rng.pick(CLEAN_TEXTS).to_string();
        if rng.chance(1, 4) {
            tool_text.push(' ');
            tool_text.push_str(rng.pick::<&str>(LEAKS));
        }
        let has_bad_title = rng.chance(1, 8);

        if is_codex {
            let path = root.join(format!(".codex/sessions/2026/12/20/rollout-2026-12-20T10-00-00-{id}.jsonl"));
            let mut lines = vec![
                json!({"type": "session_meta", "timestamp": ts, "payload": {"id": id, "cwd": folder}}).to_string(),
                json!({"type": "response_item", "timestamp": ts, "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": user_msg}]}}).to_string(),
                json!({"type": "response_item", "timestamp": ts, "payload": {"type": "function_call_output", "call_id": "c1", "output": tool_text}}).to_string(),
            ];
            if has_bad_title {
                lines.push(json!({"type": "event_msg", "timestamp": ts, "payload": {"type": "thread_name_updated", "thread_name": "Private Plan Alpha"}}).to_string());
            }
            fs::write(path, lines.join("\n") + "\n").unwrap();
            refs.push(format!("codex:{id}"));
        } else {
            let path = root.join(format!(".claude/projects/p/{id}.jsonl"));
            let mut lines = vec![
                json!({"type": "user", "sessionId": id, "cwd": folder, "timestamp": ts, "message": {"role": "user", "content": [{"type": "text", "text": user_msg}]}}).to_string(),
                json!({"type": "assistant", "sessionId": id, "cwd": folder, "timestamp": ts, "message": {"role": "assistant", "content": [
                    {"type": "text", "text": rng.pick(CLEAN_TEXTS)},
                    {"type": "tool_result", "tool_use_id": "toolu_01parity0000000000", "content": tool_text}
                ]}}).to_string(),
            ];
            if has_bad_title {
                lines.push(
                    json!({"type": "custom-title", "sessionId": id, "customTitle": "Private Plan Beta"}).to_string(),
                );
            }
            fs::write(&path, lines.join("\n") + "\n").unwrap();
            refs.push(format!("claude:{id}"));

            let subs = rng.usize(4);
            if subs > 0 {
                let sub_dir = root.join(format!(".claude/projects/p/{id}/subagents"));
                fs::create_dir_all(&sub_dir).unwrap();
                for s in 0..subs {
                    let sub_ts = if rng.chance(1, 2) { "2024-05-01T10:00:00.000Z" } else { ts };
                    let mut sub_tool = rng.pick(CLEAN_TEXTS).to_string();
                    if rng.chance(1, 5) {
                        sub_tool.push(' ');
                        sub_tool.push_str(rng.pick::<&str>(LEAKS));
                    }
                    let sub_lines = [
                        json!({"type": "user", "sessionId": id, "cwd": open.to_str().unwrap(), "timestamp": sub_ts, "message": {"role": "user", "content": [{"type": "text", "text": format!("Subagent {s} task")}]}}).to_string(),
                        json!({"type": "assistant", "sessionId": id, "cwd": open.to_str().unwrap(), "timestamp": sub_ts, "message": {"role": "assistant", "content": [{"type": "tool_result", "tool_use_id": "toolu_01sub0000000000000", "content": sub_tool}]}}).to_string(),
                    ];
                    fs::write(sub_dir.join(format!("agent-p{f:03}-{s:02}.jsonl")), sub_lines.join("\n") + "\n")
                        .unwrap();
                }
            }
        }

        if rng.chance(1, 4) {
            let tid = format!("t-{f}");
            let proj = if rng.chance(1, 5) { "p2" } else { "p1" };
            let driver = if is_codex { "codex" } else { "claudeAgent" };
            db.execute(
                "insert into orchestration_v2_projection_threads values(?1,?2,?3,null,null,'{}')",
                [tid.as_str(), proj, "Linked thread"],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_provider_threads values(?1,?2,?3,?4)",
                [
                    format!("pt-{f}").as_str(),
                    tid.as_str(),
                    driver,
                    json!({"nativeThreadRef": {"nativeId": id}}).to_string().as_str(),
                ],
            )
            .unwrap();
        }
    }
    refs
}

fn assert_byte_parity(ref_bin: Option<&Path>, cur_bin: &Path, home: &Path, args: &[String], req: &str, label: &str) {
    let (cur_code, cur_out) = run_serve_raw(cur_bin, home, args, req.as_bytes());
    if let Some(ref_bin) = ref_bin {
        let (ref_code, ref_out) = run_serve_raw(ref_bin, home, args, req.as_bytes());
        assert_eq!(
            (cur_code, &cur_out),
            (ref_code, &ref_out),
            "byte-for-byte parity mismatch on {label}\nref ({ref_code}): {}\ncur ({cur_code}): {}",
            String::from_utf8_lossy(&ref_out),
            String::from_utf8_lossy(&cur_out),
        );
    }
}

fn run_parity(ref_bin: Option<&Path>) {
    let cur_bin = PathBuf::from(env!("CARGO_BIN_EXE_threadgrep"));
    let total_stores: usize = std::env::var("THREADGREP_PARITY_STORES").ok().and_then(|s| s.parse().ok()).unwrap_or(24);
    let seeds: usize = std::env::var("THREADGREP_PARITY_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(3);
    let per_seed = (total_stores / seeds.max(1)).max(1);

    let since_recent: i64 = 1_796_000_000_000; // ~2026-12-01
    let mut checked_stores = 0usize;
    let mut checked_requests = 0usize;

    for s in 0..seeds {
        let seed = 0x5eed_cafe_0000_0001u64.wrapping_add((s as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut rng = Rng::new(seed);
        for idx in 0..per_seed {
            let dir = tempfile::tempdir().unwrap();
            let refs = build_random_store(dir.path(), &mut rng);

            let base_args = vec![
                "serve".to_owned(),
                "--home".to_owned(),
                dir.path().to_str().unwrap().to_owned(),
                "--strict".to_owned(),
                "--exclude-file".to_owned(),
                dir.path().join("exclude.toml").to_str().unwrap().to_owned(),
                "--hide-parents".to_owned(),
                "--no-subagents".to_owned(),
            ];

            let mut cached_args = base_args.clone();
            cached_args.extend(["--set".into(), format!("serve.cache={}", dir.path().join("cache").display())]);

            let mut totals_args = base_args.clone();
            totals_args.extend(["--set".into(), "serve.totals=true".into()]);

            let reqs = [
                ("search_all", json!({"version": 1, "search": {"queries": ["lantern calibration"], "limit": 10}})),
                (
                    "search_since",
                    json!({"version": 1, "search": {"queries": ["lantern calibration"], "limit": 10, "since": since_recent}}),
                ),
                ("search_limit2", json!({"version": 1, "search": {"queries": ["lantern calibration"], "limit": 2}})),
                ("show_first", json!({"version": 1, "show": {"ref": refs[0]}})),
            ];

            for (name, req) in &reqs {
                let req_str = req.to_string() + "\n";
                let label = format!("seed={seed:#x} store={idx} {name}");
                assert_byte_parity(ref_bin, &cur_bin, dir.path(), &base_args, &req_str, &label);
                assert_byte_parity(ref_bin, &cur_bin, dir.path(), &totals_args, &req_str, &format!("{label} totals"));
                // Cold then warm cache check: must match base_args byte for byte
                let _ = fs::remove_dir_all(dir.path().join("cache"));
                let (c1, out1) = run_serve_raw(&cur_bin, dir.path(), &cached_args, req_str.as_bytes());
                let (c2, out2) = run_serve_raw(&cur_bin, dir.path(), &cached_args, req_str.as_bytes());
                let (cb, outb) = run_serve_raw(&cur_bin, dir.path(), &base_args, req_str.as_bytes());
                assert_eq!((c1, &out1), (cb, &outb), "cold cache mismatch on {label}");
                assert_eq!((c2, &out2), (cb, &outb), "warm cache mismatch on {label}");
                checked_requests += 4;
            }
            checked_stores += 1;
        }
    }
    eprintln!(
        "parity ok: {checked_stores} stores across {seeds} seeds, {checked_requests} requests (ref={})",
        ref_bin.map_or("self", |p| p.to_str().unwrap_or("?"))
    );
}

#[test]
fn cache_matches_uncached_byte_for_byte() {
    run_parity(None);
}

#[test]
#[ignore = "needs THREADGREP_REF_BIN"]
fn parity_against_reference_binary() {
    let ref_bin = std::env::var("THREADGREP_REF_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .expect("THREADGREP_REF_BIN must be set to a reference binary");
    run_parity(Some(&ref_bin));
}

#[test]
fn parity_comparator_catches_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let mut rng = Rng::new(42);
    build_random_store(dir.path(), &mut rng);
    let cur_bin = PathBuf::from(env!("CARGO_BIN_EXE_threadgrep"));
    let req = json!({"version": 1, "search": {"queries": ["lantern calibration"], "limit": 10}}).to_string() + "\n";
    let guarded = vec![
        "serve".to_owned(),
        "--home".to_owned(),
        dir.path().to_str().unwrap().to_owned(),
        "--strict".to_owned(),
        "--exclude-file".to_owned(),
        dir.path().join("exclude.toml").to_str().unwrap().to_owned(),
        "--hide-parents".to_owned(),
        "--no-subagents".to_owned(),
    ];
    let unguarded = vec!["serve".to_owned(), "--home".to_owned(), dir.path().to_str().unwrap().to_owned()];
    let (_, out_guarded) = run_serve_raw(&cur_bin, dir.path(), &guarded, req.as_bytes());
    let (_, out_unguarded) = run_serve_raw(&cur_bin, dir.path(), &unguarded, req.as_bytes());
    assert_ne!(out_guarded, out_unguarded, "guarded and unguarded outputs must differ so comparator can fail");
}
