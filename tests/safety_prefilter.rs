//! Safety tests for the quick checks that run before the full one.
//! Covers:
//! 1. Finding 16 & 17 variants (all SQLite column affinities + untyped, family sizes 1/31/32/35,
//!    and mixed escape layers).
//! 2. Merge rule-active shortcuts (lone `--hide-parents`, lone `--only-login`, and all 31
//!    non-empty combinations of the 5 rule switches on live + packed stores).
//! 3. Deadline cut halfway through a DB scan, concurrent requests in one process, continuous
//!    WAL writes during a request, and a physically damaged SQLite index page.
//! 4. Direct differential fuzzing of `squeeze::may_have` and `Exclusions` prefilters
//!    (including `patterns_fast` Unicode word-boundary stripping) against a blind exact oracle.
//!
//! All data is synthetic.

mod common;

use common::Home;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;
use threadgrep::config::{Settings, Source};
use threadgrep::context::{Ctx, Env};
use threadgrep::engine::Engine;
use threadgrep::exclude::{Exclusions, Heard, Spot};
use threadgrep::policy::Policy;
use threadgrep::protocol::{Response, SearchRequest};
use threadgrep::serve::{self, Options};

fn search_bytes() -> Vec<u8> {
    json!({"version": 1, "search": {"queries": ["lantern"], "limit": 50}}).to_string().into_bytes()
}

fn show_bytes(r: &str) -> Vec<u8> {
    json!({"version": 1, "show": {"ref": r}}).to_string().into_bytes()
}

fn refs_of(resp: &Response) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(search) = &resp.search {
        for c in search.conversations.iter().chain(&search.weak) {
            out.insert(c.reference.clone());
            for a in &c.also {
                out.insert(a.clone());
            }
        }
    }
    out
}

fn disable_t3(settings: &mut Settings) {
    settings.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
}

fn env_for(home: &Home) -> Env {
    Env::of_account(Some(home.path("").to_path_buf())).unwrap()
}

fn write_tar_gz(path: &Path, entries: &[(&str, &[u8])]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let gz = GzEncoder::new(fs::File::create(path).unwrap(), Compression::default());
    let mut tar = TarWriter::new(gz);
    for (name, data) in entries {
        tar.add_file(name, data);
    }
    tar.finish();
}

struct TarWriter<W: Write> {
    out: W,
}

impl<W: Write> TarWriter<W> {
    fn new(out: W) -> Self {
        Self { out }
    }

    fn add_file(&mut self, name: &str, data: &[u8]) {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        assert!(name_bytes.len() <= 100);
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        header[100..107].copy_from_slice(b"0000644");
        header[108..115].copy_from_slice(b"0000000");
        header[116..123].copy_from_slice(b"0000000");
        let size = format!("{:011o}", data.len());
        header[124..135].copy_from_slice(size.as_bytes());
        header[136..147].copy_from_slice(b"14700000000");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let chk = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(chk.as_bytes());
        self.out.write_all(&header).unwrap();
        self.out.write_all(data).unwrap();
        let rem = data.len() % 512;
        if rem != 0 {
            self.out.write_all(&vec![0u8; 512 - rem]).unwrap();
        }
    }

    fn finish(mut self) {
        self.out.write_all(&[0u8; 1024]).unwrap();
        self.out.flush().unwrap();
    }
}

/// Task 1b: Test every SQLite column affinity (`INTEGER`, `REAL`, `NUMERIC`, `BLOB`, `TEXT`,
/// `TEXT COLLATE NOCASE`, and untyped `""`), with unindexed, single-column indexed, and 2-column
/// indexed `(kind, thread_id)`, across family sizes 1, 31, 32, and 35, in both `search` and `show`.
#[test]
fn db_listen_to_many_all_id_affinities_and_family_sizes() {
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
    let affinities: &[(&str, &str, &str)] = &[
        ("INTEGER", "012345", "INSERT INTO extra_events VALUES ('kind1', '012345', 'Juniper Bay')"),
        ("REAL", "12345.0", "INSERT INTO extra_events VALUES ('kind1', '12345.0', 'Juniper Bay')"),
        ("NUMERIC", "012345", "INSERT INTO extra_events VALUES ('kind1', '012345', 'Juniper Bay')"),
        ("BLOB", "012345", "INSERT INTO extra_events VALUES ('kind1', '012345', 'Juniper Bay')"),
        ("", "012345", "INSERT INTO extra_events VALUES ('kind1', '012345', 'Juniper Bay')"),
        ("TEXT", "012345", "INSERT INTO extra_events VALUES ('kind1', '012345', 'Juniper Bay')"),
        (
            "TEXT COLLATE NOCASE",
            "ThreadAlpha",
            "INSERT INTO extra_events VALUES ('kind1', 'threadalpha', 'Juniper Bay')",
        ),
    ];
    let index_modes: &[(&str, &str)] = &[
        ("unindexed", ""),
        ("single_idx", "CREATE INDEX idx_tid ON extra_events(thread_id);"),
        ("two_col_idx", "CREATE INDEX idx_kind_tid ON extra_events(kind, thread_id);"),
    ];
    let family_sizes: &[usize] = &[1, 31, 32, 35];

    for &(decl, root_id, insert_sql) in affinities {
        for &(idx_name, idx_sql) in index_modes {
            for &total_threads in family_sizes {
                let home = Home::new();
                let open = home.path("open");
                fs::create_dir_all(&open).unwrap();
                let open_str = open.canonicalize().unwrap().display().to_string();
                let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

                let db_path = home.path(".t3/userdata/statev2.sqlite");
                fs::create_dir_all(db_path.parent().unwrap()).unwrap();
                let db = rusqlite::Connection::open(&db_path).unwrap();
                let create_extra = if decl.is_empty() {
                    "CREATE TABLE extra_events (kind TEXT, thread_id, note TEXT);".to_owned()
                } else {
                    format!("CREATE TABLE extra_events (kind TEXT, thread_id {decl}, note TEXT);")
                };
                db.execute_batch(&format!(
                    "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
                     CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
                     CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
                     CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);
                     {create_extra}
                     {idx_sql}"
                ))
                .unwrap();
                db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_str]).unwrap();
                db.execute(
                    "INSERT INTO orchestration_v2_projection_threads VALUES (?1, 'p1', 'Root', null, null, '{}')",
                    [root_id],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO orchestration_v2_projection_messages VALUES ('m0', ?1, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern root\"}')",
                    [root_id],
                )
                .unwrap();
                for i in 1..total_threads {
                    let tid = format!("sub-{i:02}");
                    let payload = json!({
                        "lineage": {"parentThreadId": root_id, "relationshipToParent": "subagent"}
                    })
                    .to_string();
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
                db.execute(insert_sql, []).unwrap();
                drop(db);

                let mut settings = Settings::default();
                settings.serve.exclude_file = list;

                let sv = serve::answer(&search_bytes(), &settings, &opts, env_for(&home));
                assert!(sv.error.is_none(), "decl={decl:?} idx={idx_name} n={total_threads}: {:?}", sv.error);
                assert!(
                    refs_of(&sv).is_empty(),
                    "search leaked t3code:{root_id} for decl={decl:?} idx={idx_name} n={total_threads}: {:?}",
                    refs_of(&sv)
                );

                let shv = serve::answer(&show_bytes(&format!("t3code:{root_id}")), &settings, &opts, env_for(&home));
                assert!(
                    shv.show.is_none(),
                    "show leaked t3code:{root_id} for decl={decl:?} idx={idx_name} n={total_threads}: {:?}",
                    shv.show
                );
            }
        }
    }
}

/// Task 1a + Task 4: Direct differential fuzzing of `Exclusions::listen` (which exercises
/// `squeeze::may_have`, `Exclusions::signs`, and `patterns_fast` Unicode word-boundary stripping)
/// against an identical blind `Exclusions` oracle (`is_blind = true`, bypassing `may_have`).
/// Also tests targeted mixed-escape variants of Finding 16.
#[test]
fn prefilter_never_says_no_when_exact_matches_targeted_and_fuzzed() {
    let env = Env::default();
    let dir = TempDir::new().unwrap();

    // 1. Targeted Finding 16 variants (plain + JSON, words + patterns).
    let targeted_cases: &[(&str, &str)] = &[
        ("amp Bay", "a lantern &amp; %20Bay"),
        ("amp Bay", "a lantern %20&amp; Bay"),
        ("lt Bay", "a lantern &lt; %20Bay"),
        ("quot Bay", "a lantern &quot; %20Bay"),
        ("nbsp Bay", "a lantern &nbsp; %20Bay"),
        ("20 Bay", "a lantern %20 &amp; Bay"),
        ("u00fa Bay", "a lantern \\u00fa &amp; Bay"),
        ("u00fa Bay", "a lantern \\\\u00fa %20Bay"),
        ("juniper Bay", "a lantern J\\u00faniper &amp; %20Bay"),
        ("juniper Bay", "a lantern J&#xfa;niper &lt; %20Bay"),
        ("juniper Bay", "a lantern J%C3%BAniper &quot; Bay"),
        ("juniper Bay", "a lantern J\\x75niper &nbsp; Bay"),
        ("amp 20 Bay", "a lantern &amp; %20 \\u0042ay"),
        ("bsol Bay", "a lantern &bsol; %20Bay"),
        ("copy Bay", "a lantern &copy; %20Bay"),
        ("copy Bay", "a lantern &copy %20Bay"),
    ];
    for (i, (word, text)) in targeted_cases.iter().enumerate() {
        let fast_toml = dir.path().join(format!("fast_{i}.toml"));
        let blind_toml = dir.path().join(format!("blind_{i}.toml"));
        let base = format!("[[terms]]\nwords = [\"{word}\"]\n");
        fs::write(&fast_toml, &base).unwrap();
        fs::write(&blind_toml, format!("{base}\n[[terms]]\npatterns = [\"q[xy]v\"]\n")).unwrap();
        let ex_fast = Exclusions::load(Some(&fast_toml.display().to_string()), None, &env).unwrap();
        let ex_blind = Exclusions::load(Some(&blind_toml.display().to_string()), None, &env).unwrap();

        let json_record = json!({"type": "user", "message": {"role": "user", "content": text}}).to_string();
        for rec in [*text, json_record.as_str()] {
            let hb = ex_blind.listen(rec, Spot::Whole, &Heard::default());
            let hf = ex_fast.listen(rec, Spot::Whole, &Heard::default());
            if ex_blind.hides(&[], &hb) {
                assert!(
                    ex_fast.hides(&[], &hf),
                    "prefilter missed targeted case word={word:?} rec={rec:?}\nblind={hb:?}\nfast={hf:?}"
                );
            }
        }
    }

    // 2. Direct differential fuzzer across 6,000 random records (words + Unicode-boundary patterns).
    let fast_path = dir.path().join("fuzz_fast.toml");
    let blind_path = dir.path().join("fuzz_blind.toml");
    let rules_toml = r#"
[[terms]]
words = ["amp Bay", "lt Bay", "20 Bay", "Juniper Bay", "café", "u00fa", "x20", "nBay"]
patterns = [
    '\bamp\s+bay\b',
    '\bjuniper\W+bay\b',
    '\bcaf[eé]\b',
    '\balpha\b',
    '\b\w*bay\b',
]
"#;
    fs::write(&fast_path, rules_toml).unwrap();
    fs::write(&blind_path, format!("{rules_toml}\n[[terms]]\npatterns = [\"q[xy]v\"]\n")).unwrap();
    let ex_fast = Exclusions::load(Some(&fast_path.display().to_string()), None, &env).unwrap();
    let ex_blind = Exclusions::load(Some(&blind_path.display().to_string()), None, &env).unwrap();

    let tokens: &[&str] = &[
        "amp",
        "lt",
        "gt",
        "quot",
        "nbsp",
        "copy",
        "Bay",
        "bay",
        "Juniper",
        "juniper",
        "café",
        "cafe",
        "alpha",
        " ",
        "-",
        "_",
        ".",
        ";",
        "/",
        "\"",
        "'",
        "&amp;",
        "&amp",
        "&lt;",
        "&gt;",
        "&quot;",
        "&nbsp;",
        "&apos;",
        "&copy;",
        "&copy",
        "&uacute;",
        "&#32;",
        "&#x20;",
        "&#x61;",
        "&#117;",
        "&#x00fa;",
        "&percnt;",
        "&bsol;",
        "&num;",
        "&semi;",
        "%20",
        "%25",
        "%26",
        "%2F",
        "%5C",
        "%3B",
        "%42",
        "%61",
        "%u0020",
        "%u0042",
        "%C3%BA",
        "%C3%A9",
        "\\",
        "\\\\",
        "\\\\\\",
        "\\\\\\\\",
        "\\n",
        "\\t",
        "\\r",
        "\\/",
        "\\\"",
        "\\u0020",
        "\\u0042",
        "\\u0061",
        "\\u00fa",
        "\\u00e9",
        "\\u0026",
        "\\u0025",
        "\\u005c",
        "\\x20",
        "\\x42",
        "\\x61",
        "\\x26",
        "\\x25",
        "\u{200b}",
        "\u{00a0}",
        "Ｂ",
        "ａ",
        "ｙ",
        "e\u{0301}",
        "u\u{0301}",
    ];

    let mut state: u64 = 0x5afe_ef50_d790_2026;
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let mut exact_hits = 0usize;
    for case in 0..6_000usize {
        let len = (next_u64() as usize % 8) + 2;
        let mut s = String::new();
        for _ in 0..len {
            let tok = tokens[next_u64() as usize % tokens.len()];
            s.push_str(tok);
        }
        let rec = if case % 2 == 0 {
            s
        } else if case % 6 == 1 {
            format!("{{\"type\":\"user\",\"text\":\"{s}\"}}")
        } else {
            json!({"type": "user", "message": {"role": "user", "content": s}}).to_string()
        };
        let hb = ex_blind.listen(&rec, Spot::Whole, &Heard::default());
        let hf = ex_fast.listen(&rec, Spot::Whole, &Heard::default());
        if ex_blind.hides(&[], &hb) {
            exact_hits += 1;
            assert!(
                ex_fast.hides(&[], &hf),
                "prefilter false-negative at case={case} rec={rec:?}\nblind={hb:?}\nfast={hf:?}"
            );
        }
    }
    assert!(exact_hits > 100, "fuzz corpus should trigger many exact hits, got {exact_hits}");
}

/// Task 2: Verify lone rules (`--hide-parents` alone, `--only-login` alone) and all 31 non-empty
/// combinations of the 5 rule switches (`exclude_file`, `only_under`, `strict`, `hide_parents`,
/// `logins`) on live + packed stores.
#[test]
fn lone_rules_and_all_rule_combinations_live_and_packed() {
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
    let home = Home::new();
    let open = home.path("open");
    let secret = home.path("secret");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&secret).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let secret_str = secret.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    // 1. Clean live parent.
    home.claude("clean", &open_str, &["a lantern clean parent"]);

    // 2. Live parent with blocked word.
    home.claude("word_hit", &open_str, &["a lantern Juniper Bay"]);

    // 3. Live parent in secret folder.
    home.claude("secret_folder", &secret_str, &["a lantern secret folder"]);

    // 4. Live parent with unknown folder.
    let no_cwd = json!({
        "type": "user",
        "sessionId": "no_cwd",
        "timestamp": "2030-01-02T10:00:00.000Z",
        "message": { "role": "user", "content": "a lantern no cwd" }
    })
    .to_string();
    home.write(".claude/projects/p/no_cwd.jsonl", format!("{no_cwd}\n"));

    // 5. Packed parent in open folder whose packed subagent is in secret folder.
    let p_parent = json!({
        "type": "user",
        "sessionId": "packed_par",
        "cwd": open_str,
        "timestamp": "2030-01-02T10:00:00.000Z",
        "message": { "role": "user", "content": "a lantern packed parent" }
    })
    .to_string();
    let p_sub = json!({
        "type": "user",
        "sessionId": "packed_par",
        "agentId": "sub1",
        "isSidechain": true,
        "cwd": secret_str,
        "timestamp": "2030-01-02T10:01:00.000Z",
        "message": { "role": "user", "content": "subagent work" }
    })
    .to_string();
    write_tar_gz(
        &home.path(".claude/projects/archive/packed_par.tar.gz"),
        &[
            ("packed_par.jsonl", format!("{p_parent}\n").as_bytes()),
            ("packed_par/subagents/agent-sub1.jsonl", format!("{p_sub}\n").as_bytes()),
        ],
    );

    // 6. Codex session without matching login.
    let codex_line = json!({
        "timestamp": "2030-01-02T10:00:00.000Z",
        "type": "session_meta",
        "payload": {
            "id": "codex_other_login",
            "cwd": open_str,
            "timestamp": "2030-01-02T10:00:00.000Z"
        }
    });
    let codex_msg = json!({
        "timestamp": "2030-01-02T10:01:00.000Z",
        "type": "event_msg",
        "payload": { "type": "user_message", "message": "a lantern codex" }
    });
    home.write(
        ".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-codex_other_login.jsonl",
        format!("{codex_line}\n{codex_msg}\n"),
    );

    for mask in 1u8..32 {
        let use_excl = (mask & 1) != 0;
        let use_folder = (mask & 2) != 0;
        let use_strict = (mask & 4) != 0;
        let use_hide_parents = (mask & 8) != 0;
        let use_login = (mask & 16) != 0;

        let mut settings = Settings::default();
        disable_t3(&mut settings);
        if use_excl {
            settings.serve.exclude_file = list.clone();
        }
        if use_folder {
            settings.serve.only_under = vec![open_str.clone()];
        }
        if use_strict {
            settings.serve.strict = true;
        }
        if use_hide_parents {
            settings.serve.hide_parents = true;
        }
        if use_login {
            settings.serve.logins = vec!["alice@example.com".into()];
        }

        let resp = serve::answer(&search_bytes(), &settings, &opts, env_for(&home));
        assert!(resp.error.is_none(), "mask={mask:05b}: {:?}", resp.error);
        let got = refs_of(&resp);

        if use_excl {
            assert!(!got.contains("claude:word_hit"), "mask={mask:05b} leaked word_hit");
        }
        if use_folder {
            assert!(!got.contains("claude:secret_folder"), "mask={mask:05b} leaked secret_folder");
            assert!(!got.contains("claude:no_cwd"), "mask={mask:05b} leaked no_cwd");
        }
        if use_strict {
            assert!(!got.contains("claude:no_cwd"), "mask={mask:05b} leaked no_cwd under strict");
        }
        if use_folder && use_hide_parents {
            assert!(
                !got.contains("claude:packed_par"),
                "mask={mask:05b} leaked packed_par under only_under+hide_parents: {got:?}"
            );
            let shv = serve::answer(&show_bytes("claude:packed_par"), &settings, &opts, env_for(&home));
            assert!(shv.show.is_none(), "show mask={mask:05b} leaked packed_par: {:?}", shv.show);
        }
        if use_login {
            assert!(
                !got.contains("codex:codex_other_login"),
                "mask={mask:05b} leaked codex_other_login under --only-login"
            );
        }
        if !use_login {
            assert!(got.contains("claude:clean"), "mask={mask:05b} hid claude:clean: {got:?}");
        }
    }
}

/// Task 3a: A DB scan cut halfway by the request deadline must NEVER leak the hidden
/// conversation and must NOT poison `RequestCache` / `BOUNDS_CACHE` for a later request.
#[test]
fn deadline_cut_mid_scan_never_leaks_or_poisons_cache() {
    let home = Home::new();
    let open = home.path("open");
    fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let db_path = home.path(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let mut db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);
         CREATE TABLE extra_events (thread_id TEXT, note TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_str]).unwrap();
    db.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('t1', 'p1', 'Root', null, null, '{}')", [])
        .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES ('m0', 't1', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern root\"}')",
        [],
    )
    .unwrap();
    {
        let tx = db.transaction().unwrap();
        {
            let mut stmt = tx.prepare("INSERT INTO extra_events VALUES (?1, ?2)").unwrap();
            for i in 0..25_000usize {
                stmt.execute(["other", &format!("filler row number {i} with padding text")]).unwrap();
            }
            stmt.execute(["t1", "Juniper Bay"]).unwrap();
        }
        tx.commit().unwrap();
    }
    drop(db);

    let env = env_for(&home);
    let mut settings = Settings::default();
    settings.serve.exclude_file = list;
    let policy = Policy::new(&settings.serve, &env).unwrap();
    let req = SearchRequest { queries: vec!["lantern".into()], limit: 50, ..Default::default() };

    for &ms in &[0u64, 1, 5, 30_000] {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        let ctx = Ctx::new(env.clone(), Some(deadline));
        let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
        match engine.search(&req) {
            Ok(resp) => assert!(
                resp.conversations.is_empty() && resp.weak.is_empty(),
                "deadline {ms}ms leaked t3code:t1: {:?}",
                resp.conversations.iter().chain(&resp.weak).map(|c| &c.reference).collect::<Vec<_>>()
            ),
            Err(_) => {
                // Refusing with a timeout error when the deadline passes before checks finish is safe.
                assert!(ms < 30_000, "30s request unexpectedly failed");
            }
        }
    }
}

/// Task 3b + 3c: Two concurrent requests in ONE process (sharing `BOUNDS_CACHE`) and a
/// database written continuously in WAL mode during requests must never leak a committed
/// hidden conversation.
#[test]
fn concurrent_requests_and_continuous_wal_writes_never_leak() {
    let home = Home::new();
    let open = home.path("open");
    fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list_a = home.write("list_a.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let list_b = home.write("list_b.toml", "[[terms]]\nwords = [\"Cedar Ridge\"]\n").display().to_string();

    let db_path = home.path(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);
         CREATE TABLE extra_events (thread_id TEXT, note TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_str]).unwrap();
    db.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('t_a', 'p1', 'A', null, null, '{}')", [])
        .unwrap();
    db.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('t_b', 'p1', 'B', null, null, '{}')", [])
        .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES ('ma', 't_a', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern alpha\"}')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES ('mb', 't_b', 'user', '2030-01-02T10:01:00Z', '{\"text\":\"a lantern beta\"}')",
        [],
    )
    .unwrap();
    db.execute("INSERT INTO extra_events VALUES ('t_a', 'Juniper Bay')", []).unwrap();
    db.execute("INSERT INTO extra_events VALUES ('t_b', 'Cedar Ridge')", []).unwrap();
    drop(db);

    let stop = Arc::new(AtomicBool::new(false));
    let stop_w = stop.clone();
    let db_path_w = db_path.clone();
    let writer = std::thread::spawn(move || {
        let wdb = rusqlite::Connection::open(&db_path_w).unwrap();
        let _ = wdb.busy_timeout(std::time::Duration::from_secs(2));
        let mut n = 0u64;
        while !stop_w.load(Ordering::Relaxed) {
            let _ = wdb.execute("INSERT INTO extra_events VALUES ('noise', ?1)", [format!("tick {n}")]);
            n += 1;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    });

    let home_dir = home.path("").to_path_buf();
    let req_bytes = search_bytes();
    let run_one = |list_path: String, must_hide: &'static str, must_show: &'static str| {
        let h = home_dir.clone();
        let req_b = req_bytes.clone();
        std::thread::spawn(move || {
            let mut settings = Settings::default();
            settings.serve.exclude_file = list_path;
            let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
            for _ in 0..8 {
                let env = Env::of_account(Some(h.clone())).unwrap();
                let resp = serve::answer(&req_b, &settings, &opts, env);
                assert!(resp.error.is_none(), "serve::answer error: {:?}", resp.error);
                let search = resp.search.as_ref().unwrap();
                let got: Vec<&str> =
                    search.conversations.iter().chain(&search.weak).map(|c| c.reference.as_str()).collect();
                assert!(!got.contains(&must_hide), "concurrent WAL race leaked {must_hide}: {got:?}");
                if !search.searched.incomplete {
                    assert!(got.contains(&must_show), "missing {must_show}: {got:?}");
                }
            }
        })
    };

    let t1 = run_one(list_a, "t3code:t_a", "t3code:t_b");
    let t2 = run_one(list_b, "t3code:t_b", "t3code:t_a");
    t1.join().unwrap();
    t2.join().unwrap();
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
}

/// Task 3d: A physically damaged SQLite index page on an extra table must hide the
/// conversation rather than leaking it.
#[test]
fn damaged_sqlite_index_hides_conversation() {
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
    let home = Home::new();
    let open = home.path("open");
    fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    let db_path = home.path(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let mut db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(
        "PRAGMA page_size = 4096;
         CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);
         CREATE TABLE extra_events (thread_id TEXT, note TEXT);
         CREATE INDEX idx_extra_tid ON extra_events(thread_id);",
    )
    .unwrap();
    db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_str]).unwrap();
    db.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('t1', 'p1', 'Root', null, null, '{}')", [])
        .unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES ('m0', 't1', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern root\"}')",
        [],
    )
    .unwrap();
    {
        let tx = db.transaction().unwrap();
        {
            let mut stmt = tx.prepare("INSERT INTO extra_events VALUES (?1, ?2)").unwrap();
            for i in 0..500usize {
                stmt.execute([format!("other-{i:04}"), "normal text".to_owned()]).unwrap();
            }
            stmt.execute(["t1", "Juniper Bay"]).unwrap();
        }
        tx.commit().unwrap();
    }
    let rootpage: i64 = db
        .query_row("SELECT rootpage FROM sqlite_master WHERE type = 'index' AND name = 'idx_extra_tid'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let page_size: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
    drop(db);

    // Corrupt the index root page bytes so any index seek or scan triggers SQLITE_CORRUPT.
    let mut f = fs::OpenOptions::new().read(true).write(true).open(&db_path).unwrap();
    let offset = ((rootpage - 1) * page_size) as u64;
    let mut page = vec![0u8; page_size as usize];
    f.seek(SeekFrom::Start(offset)).unwrap();
    f.read_exact(&mut page).unwrap();
    for b in &mut page[..64] {
        *b = 0xff;
    }
    f.seek(SeekFrom::Start(offset)).unwrap();
    f.write_all(&page).unwrap();
    f.sync_all().unwrap();
    drop(f);

    let mut settings = Settings::default();
    settings.serve.exclude_file = list;

    let sv = serve::answer(&search_bytes(), &settings, &opts, env_for(&home));
    assert!(sv.error.is_none(), "{:?}", sv.error);
    assert!(refs_of(&sv).is_empty(), "damaged SQLite index leaked t3code:t1 in search: {:?}", refs_of(&sv));

    let shv = serve::answer(&show_bytes("t3code:t1"), &settings, &opts, env_for(&home));
    assert!(shv.show.is_none(), "damaged SQLite index leaked t3code:t1 in show: {:?}", shv.show);
}
