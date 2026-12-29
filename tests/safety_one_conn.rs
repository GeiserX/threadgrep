//! External-writer and `db::read`-retry safety tests for one-connection snapshot reads.
//!
//! All names and conversations are invented.

use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufReader, Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use threadgrep::config::{Custom, Kind, Settings, Source};
use threadgrep::context::Env;
use threadgrep::protocol::Response;
use threadgrep::serve::{self, Options};

const WORD: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";

/// A test proves nothing if the other program commits less than this during its requests.
const LEAST_COMMITS: usize = 10;

/// Another program that writes. It is killed and reaped even if the test panics.
struct Writer {
    child: Child,
    commits: Arc<AtomicUsize>,
    has_ended: Arc<AtomicBool>,
}

impl Writer {
    /// Starts a helper test of this file and waits for its first commit.
    fn start(command: &mut Command) -> Self {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let writer = Self { child, commits: Arc::default(), has_ended: Arc::default() };
        let (commits, has_ended) = (writer.commits.clone(), writer.has_ended.clone());
        std::thread::spawn(move || {
            for byte in out.bytes().map_while(Result::ok) {
                commits.fetch_add(usize::from(byte == COMMIT), Ordering::Relaxed);
            }
            has_ended.store(true, Ordering::Relaxed);
        });
        let end = Instant::now() + Duration::from_secs(60);
        while writer.commits() == 0 {
            writer.must_run();
            assert!(Instant::now() < end, "the writer committed nothing");
            std::thread::sleep(Duration::from_millis(1));
        }
        writer
    }

    fn commits(&self) -> usize {
        self.commits.load(Ordering::Relaxed)
    }

    fn must_run(&self) {
        assert!(!self.has_ended.load(Ordering::Relaxed), "the writer has stopped after {} commits", self.commits());
    }

    /// Counts to `least`, and further until the writer has committed often enough meanwhile.
    fn rounds(&self, least: usize) -> impl Iterator<Item = usize> {
        let (before, end) = (self.commits(), Instant::now() + Duration::from_secs(60));
        (0..).take_while(move |round| {
            self.must_run();
            let commits = self.commits() - before;
            let is_enough = commits >= LEAST_COMMITS;
            assert!(is_enough || Instant::now() < end, "only {commits} commits during {round} rounds");
            *round < least || !is_enough
        })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What a writer prints for each commit. The test runner prints no such byte.
const COMMIT: u8 = b'+';

/// Tells the test about a commit that changed a row. After an error, the next transaction
/// can start again.
fn report<T>(db: &Connection, result: rusqlite::Result<T>) {
    if result.is_ok() && db.changes() > 0 {
        report_commit();
    } else if !db.is_autocommit() {
        let _ = db.execute_batch("rollback;");
    }
}

fn report_commit() {
    // `print!` would be captured by the test runner.
    let mut out = std::io::stdout();
    let _ = out.write_all(&[COMMIT]).and_then(|()| out.flush());
}

/// Stops an external writer automatically when its parent exits (stdin EOF) or
/// after `max_secs` (overridable via `THREADGREP_WRITER_MAX_SECS`).
fn start_writer_watchdog(default_max_secs: u64) -> (Arc<AtomicBool>, Instant) {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16];
        while let Ok(n) = std::io::stdin().read(&mut buf) {
            if n == 0 {
                break;
            }
        }
        flag.store(true, Ordering::Relaxed);
    });
    let max_secs = std::env::var("THREADGREP_WRITER_MAX_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(default_max_secs);
    (stop, Instant::now() + Duration::from_secs(max_secs))
}

struct Home {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        let _dir = tempfile::tempdir().unwrap();
        let root = _dir.path().canonicalize().unwrap();
        let home = Self { _dir, root };
        home.folder("open");
        home
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn folder(&self, rel: &str) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn write(&self, rel: &str, text: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn env(&self) -> Env {
        Env { home: self.root.clone(), ..Env::default() }
    }

    fn ask(&self, settings: &Settings) -> Response {
        serve::answer(
            &search(true),
            settings,
            &Options { allow_caller_roots: false, allow_caller_rules: false },
            self.env(),
        )
    }

    fn found(&self, settings: &Settings) -> BTreeSet<String> {
        let answer = self.ask(settings);
        assert!(answer.error.is_none(), "{:?}", answer.error);
        refs(&answer)
    }
}

fn search(subagents: bool) -> Vec<u8> {
    json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100, "subagents": subagents}})
        .to_string()
        .into_bytes()
}

fn refs(answer: &Response) -> BTreeSet<String> {
    answer.search.iter().flat_map(|s| s.conversations.iter().chain(&s.weak)).map(|c| c.reference.clone()).collect()
}

fn t3(home: &Home, notes: usize, threads: usize, indexed: bool) -> (PathBuf, Connection) {
    let path = home.path(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut db = Connection::open(&path).unwrap();
    db.execute_batch(
        "pragma journal_mode = wal;
         create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(
             thread_id text primary key, project_id text, title text,
             archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(
             message_id text primary key, thread_id text, role text, created_at text, payload_json text);
         create index idx_m on orchestration_v2_projection_messages(thread_id);
         create table orchestration_v2_projection_provider_threads(
             provider_thread_id text primary key, thread_id text, driver text, payload_json text);
         create index idx_p on orchestration_v2_projection_provider_threads(thread_id);
         create table aa_notes(n integer primary key, thread_id text, body text);
         create table zz_notes(n integer primary key, thread_id text, body text);",
    )
    .unwrap();
    if indexed {
        db.execute_batch(
            "create index idx_aa on aa_notes(thread_id);
             create index idx_zz on zz_notes(thread_id);",
        )
        .unwrap();
    }
    let tx = db.transaction().unwrap();
    tx.execute("insert into projection_projects values ('p1', ?1)", [home.path("open").display().to_string()]).unwrap();
    for i in 0..threads {
        let tid = format!("t-{i:03}");
        tx.execute(
            "insert into orchestration_v2_projection_threads values (?1, 'p1', ?2, null, null, '{}')",
            [&tid, &format!("Thread {i}")],
        )
        .unwrap();
        let msg = json!({"text": format!("a lantern in {tid}")}).to_string();
        tx.execute(
            "insert into orchestration_v2_projection_messages values (?1, ?2, 'user', '2030-01-02T10:00:00Z', ?3)",
            [&format!("m-{i:03}"), &tid, &msg],
        )
        .unwrap();
        tx.execute(
            "insert into orchestration_v2_projection_provider_threads values (?1, ?2, 'claudeAgent', '{}')",
            [&format!("pt-{i:03}"), &tid],
        )
        .unwrap();
    }
    for n in 1..=notes {
        let tid = format!("t-{:03}", (n - 1) % threads);
        tx.execute("insert into aa_notes values (?1, ?2, 'nothing here')", rusqlite::params![n as i64, &tid]).unwrap();
        tx.execute("insert into zz_notes values (?1, ?2, 'nothing here')", rusqlite::params![n as i64, &tid]).unwrap();
    }
    tx.commit().unwrap();
    (path, db)
}

fn t3_settings(home: &Home, threads: usize) -> Settings {
    let mut s = Settings::default();
    s.search.threads = threads;
    s.serve.exclude_file = home.write("list.toml", WORD).display().to_string();
    s.sources.insert(
        "t3code".into(),
        Source {
            enabled: true,
            default_roots: false,
            roots: vec![home.path(".t3").display().to_string()],
            ..Source::default()
        },
    );
    s
}

/// Helper writer process for the external-writer snapshot tests below.
#[test]
#[ignore = "the writer of the tests below"]
fn writer_in_another_program() {
    let Some(path) = std::env::var_os("THREADGREP_WRITER_DB") else { return };
    let db = Connection::open(path).unwrap();
    db.busy_timeout(Duration::from_secs(10)).unwrap();
    let sync = if std::env::var_os("THREADGREP_WRITER_SLOW").is_some() {
        "pragma synchronous = full; pragma fullfsync = 1;"
    } else {
        "pragma synchronous = off;"
    };
    db.execute_batch(sync).unwrap();
    let (stop, deadline) = start_writer_watchdog(120);
    for (from, to) in [("aa_notes", "zz_notes"), ("zz_notes", "aa_notes")].into_iter().cycle() {
        if stop.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        db.execute_batch(&format!(
            "begin immediate; update {from} set body = 'nothing here' where n = 6;
             update {to} set body = 'Juniper Bay' where n = 6;
             update orchestration_v2_projection_provider_threads set driver = 'claudeAgent'; commit;"
        ))
        .unwrap();
        report_commit();
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn shown_beside_another_program(journal: &str) -> (usize, usize) {
    let home = Home::new();
    let (path, db) = t3(&home, 20_000, 40, true);
    db.execute("update aa_notes set body = 'Juniper Bay' where n = 6", []).unwrap();
    let now: String = db.query_row(&format!("pragma journal_mode = {journal}"), [], |r| r.get(0)).unwrap();
    assert_eq!(now, journal);
    drop(db);
    let list = home.write("list.toml", WORD).display().to_string();
    let ask = || -> BTreeSet<String> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_threadgrep"))
            .env_clear()
            .env("HOME", &home.root)
            .args(["serve", "--home", home.root.to_str().unwrap(), "--exclude-file", &list])
            .args(["--only-source", "t3code"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&search(true)).unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        let all = answer["search"]["conversations"].as_array().unwrap();
        all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect()
    };
    let before = ask();
    assert!(before.contains("t3code:t-004") && !before.contains("t3code:t-005"), "{before:?}");
    let seconds = std::env::var("THREADGREP_SAFETY_SECONDS").ok().and_then(|n| n.parse().ok()).unwrap_or(25);
    let mut writer = Command::new(std::env::current_exe().unwrap());
    writer
        .args(["--exact", "writer_in_another_program", "--ignored"])
        .env("THREADGREP_WRITER_DB", path)
        .env("THREADGREP_WRITER_MAX_SECS", (seconds + 30).to_string());
    if journal == "wal" {
        writer.env("THREADGREP_WRITER_SLOW", "1");
    }
    let writer = Writer::start(&mut writer);
    let before = writer.commits();
    let (started, shown, asked) = (Instant::now(), AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while started.elapsed() < Duration::from_secs(seconds) {
                    asked.fetch_add(1, Ordering::Relaxed);
                    shown.fetch_add(usize::from(ask().contains("t3code:t-005")), Ordering::Relaxed);
                }
            });
        }
    });
    writer.must_run();
    let commits = writer.commits() - before;
    assert!(commits >= LEAST_COMMITS, "only {commits} commits");
    drop(writer);
    (shown.into_inner(), asked.into_inner())
}

#[test]
#[ignore = "slow: runs external writer process"]
fn another_program_that_writes_without_a_log_never_makes_a_thread_shown() {
    let (shown, asked) = shown_beside_another_program("delete");
    eprintln!("shown {shown} of {asked}");
    assert_eq!(shown, 0, "of {asked}");
}

#[test]
#[ignore = "slow: runs external writer process"]
fn another_program_that_writes_a_log_never_makes_a_thread_shown() {
    let (shown, asked) = shown_beside_another_program("wal");
    eprintln!("shown {shown} of {asked}");
    assert_eq!(shown, 0, "of {asked}");
}

#[test]
#[ignore = "slow: runs external writer process"]
fn two_requests_in_one_process_beside_another_program_never_show_a_hidden_thread() {
    let seconds = std::env::var("THREADGREP_SAFETY_SECONDS").ok().and_then(|n| n.parse().ok()).unwrap_or(25);
    for journal in ["delete", "wal"] {
        let home = Home::new();
        let (path, db) = t3(&home, 20_000, 40, true);
        db.execute("update aa_notes set body = 'Juniper Bay' where n = 6", []).unwrap();
        let now: String = db.query_row(&format!("pragma journal_mode = {journal}"), [], |r| r.get(0)).unwrap();
        assert_eq!(now, journal);
        drop(db);
        let settings = t3_settings(&home, 4);
        let before = home.found(&settings);
        assert!(before.contains("t3code:t-004") && !before.contains("t3code:t-005"), "{journal}: {before:?}");
        let mut writer = Command::new(std::env::current_exe().unwrap());
        writer
            .args(["--exact", "writer_in_another_program", "--ignored"])
            .env("THREADGREP_WRITER_DB", &path)
            .env("THREADGREP_WRITER_MAX_SECS", (seconds + 30).to_string());
        if journal == "wal" {
            writer.env("THREADGREP_WRITER_SLOW", "1");
        }
        let writer = Writer::start(&mut writer);
        let before = writer.commits();
        let (started, shown, asked) = (Instant::now(), AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let (home, settings, shown, asked) = (&home, &settings, &shown, &asked);
                scope.spawn(move || {
                    while started.elapsed() < Duration::from_secs(seconds) {
                        asked.fetch_add(1, Ordering::Relaxed);
                        let got = refs(&home.ask(settings));
                        shown.fetch_add(usize::from(got.contains("t3code:t-005")), Ordering::Relaxed);
                    }
                });
            }
        });
        writer.must_run();
        let commits = writer.commits() - before;
        assert!(commits >= LEAST_COMMITS, "{journal}: only {commits} commits");
        drop(writer);
        let (shown, asked) = (shown.into_inner(), asked.into_inner());
        eprintln!("in-process two requests ({journal}): shown {shown} of {asked}");
        assert_eq!(shown, 0, "{journal}: shown {shown} of {asked}");
    }
}

#[test]
#[ignore = "helper writer for the closed WAL database test"]
fn wal_reopen_writer_in_another_program() {
    let Some(path) = std::env::var_os("THREADGREP_REOPEN_DB") else { return };
    let (stop, deadline) = start_writer_watchdog(300);
    let mut n = 0u64;
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        n += 1;
        if let Ok(db) = Connection::open(&path) {
            let _ = db.busy_timeout(Duration::from_secs(5));
            report(&db, db.execute("update pulse set n = ?1", [n as i64]));
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_writer_opening_a_closed_wal_database_never_duplicates_rows() {
    let home = Home::new();
    let db_path = home.path("custom/chat.sqlite");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    {
        let mut db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "pragma journal_mode = wal;
             create table pulse(n integer);
             insert into pulse values (0);
             create table msgs(id text, k text, role text, text text);",
        )
        .unwrap();
        let tx = db.transaction().unwrap();
        let mut ins = tx.prepare("insert into msgs values ('c1', ?1, ?2, ?3)").unwrap();
        for i in 0..3_000usize {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            ins.execute([format!("k-{i:04}"), role.to_owned(), format!("lantern line {i:04} {}", "x".repeat(40))])
                .unwrap();
        }
        drop(ins);
        tx.commit().unwrap();
    }
    assert!(!db_path.with_extension("sqlite-wal").exists());

    let mut settings = Settings::default();
    settings.search.threads = 4;
    settings.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
    settings.custom.insert(
        "mycustom".into(),
        Custom {
            kind: Kind::Sqlite,
            enabled: true,
            name: Some("My Custom".into()),
            roots: vec![home.path("custom").display().to_string()],
            files: vec!["*.sqlite".into()],
            exclude_files: vec![],
            link: None,
            resume: None,
            query: Some("select id, k as key, role, text from msgs".into()),
            fields: Default::default(),
            only: Default::default(),
            roles: Default::default(),
        },
    );

    let show_req = json!({"version": 1, "show": {"ref": "mycustom:c1"}}).to_string().into_bytes();
    let writer = Writer::start(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "wal_reopen_writer_in_another_program", "--ignored"])
            .env("THREADGREP_REOPEN_DB", &db_path),
    );

    let mut checked = 0usize;
    for _ in writer.rounds(80) {
        let ans = serve::answer(
            &show_req,
            &settings,
            &Options { allow_caller_roots: false, allow_caller_rules: false },
            home.env(),
        );
        assert!(ans.error.is_none(), "{:?}", ans.error);
        if let Some(shown) = ans.show {
            checked += 1;
            let total = shown.messages.len() as u64 + shown.earlier + shown.later;
            assert_eq!(total, 3_000, "custom SQLite source duplicated rows on db::read retry");
        }
    }
    drop(writer);
    assert!(checked > 0, "expected at least one show answer");

    let home2 = Home::new();
    let (t3_path, db) = t3(&home2, 100, 10, true);
    db.execute_batch("create table pulse(n integer); insert into pulse values (0);").unwrap();
    db.execute("update aa_notes set body = 'Juniper Bay' where n = 6", []).unwrap();
    drop(db);
    let settings2 = t3_settings(&home2, 4);
    let writer2 = Writer::start(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "wal_reopen_writer_in_another_program", "--ignored"])
            .env("THREADGREP_REOPEN_DB", &t3_path),
    );
    for _ in writer2.rounds(40) {
        let got = refs(&home2.ask(&settings2));
        assert!(!got.contains("t3code:t-005"), "hidden thread leaked during WAL reopen");
    }
    drop(writer2);
}

const SECRET_WORD: &str = "Juniper Bay";
const HIDDEN_MARKER: &str = "HIDDEN_ONLY_MARKER_7741";

fn crush_schema(db: &Connection, journal: &str, body: &str, extra_body: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table sessions(id text primary key, parent_session_id text, title text);
         create table messages(id text primary key, session_id text, role text, parts text, created_at real);
         create table notes(id integer primary key, session_id text, body text);"
    ))
    .unwrap();
    db.execute("insert into sessions values ('s1', '', 'Lantern session')", []).unwrap();
    let parts = json!([{"type": "text", "data": {"text": body}}]).to_string();
    db.execute("insert into messages values ('m1', 's1', 'user', ?1, 1700000000.0)", [&parts]).unwrap();
    db.execute("insert into notes values (1, 's1', ?1)", [extra_body]).unwrap();
}

fn opencode_schema(db: &Connection, journal: &str, folder: &str, body: &str, extra_body: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table project(id text primary key, worktree text);
         create table session(id text primary key, project_id text, parent_id text, title text, directory text, time_created integer, time_updated integer, time_archived integer);
         create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
         create table part(id text primary key, message_id text, session_id text, time_created integer, time_updated integer, data text);
         create table notes(id integer primary key, session_id text, body text);"
    ))
    .unwrap();
    db.execute("insert into project values ('p1', ?1)", [folder]).unwrap();
    db.execute(
        "insert into session values ('s1', 'p1', null, 'Lantern session', ?1, 1700000000000, 1700000000000, null)",
        [folder],
    )
    .unwrap();
    let msg_data = json!({"role": "user", "time": {"created": 1700000000000i64}}).to_string();
    let part_data = json!({"type": "text", "text": body}).to_string();
    db.execute("insert into message values ('m1', 's1', 1700000000000, 1700000000000, ?1)", [&msg_data]).unwrap();
    db.execute("insert into part values ('p1', 'm1', 's1', 1700000000000, 1700000000000, ?1)", [&part_data]).unwrap();
    db.execute("insert into notes values (1, 's1', ?1)", [extra_body]).unwrap();
}

fn custom_schema(db: &Connection, journal: &str, folder: &str, body: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table msgs(id text, k text, role text, folder text, text text);"
    ))
    .unwrap();
    db.execute("insert into msgs values ('c1', 'k1', 'user', ?1, ?2)", [folder, body]).unwrap();
}

fn t3_single_schema(db: &Connection, journal: &str, folder: &str, body: &str, extra_body: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(
             thread_id text primary key, project_id text, title text,
             archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(
             message_id text primary key, thread_id text, role text, created_at text, payload_json text);
         create index idx_m on orchestration_v2_projection_messages(thread_id);
         create table orchestration_v2_projection_provider_threads(
             provider_thread_id text primary key, thread_id text, driver text, payload_json text);
         create table notes(id integer primary key, thread_id text, body text);"
    ))
    .unwrap();
    db.execute("insert into projection_projects values ('p1', ?1)", [folder]).unwrap();
    db.execute(
        "insert into orchestration_v2_projection_threads values ('t1', 'p1', 'Lantern thread', null, null, '{}')",
        [],
    )
    .unwrap();
    let msg = json!({"text": body}).to_string();
    db.execute(
        "insert into orchestration_v2_projection_messages values ('m1', 't1', 'user', '2030-01-02T10:00:00Z', ?1)",
        [&msg],
    )
    .unwrap();
    db.execute("insert into notes values (1, 't1', ?1)", [extra_body]).unwrap();
}

fn restricted_settings(home: &Home, only_source: &str, root: Option<PathBuf>) -> Settings {
    let rules = home.write("rules.toml", WORD);
    let mut settings = Settings::default();
    settings.search.threads = 2;
    for src in [
        "claude", "codex", "gemini", "opencode", "t3code", "crush", "goose", "zed", "aider", "cline", "continue",
        "kimi", "qwen", "vibe",
    ] {
        settings.sources.insert(src.into(), Source { enabled: src == only_source, ..Source::default() });
    }
    if let Some(r) = root {
        settings.sources.insert(
            only_source.into(),
            Source { enabled: true, roots: vec![r.display().to_string()], ..Source::default() },
        );
    }
    settings.serve.only_under = vec![home.path("open").display().to_string()];
    settings.serve.exclude_file = rules.display().to_string();
    settings.serve.sources = vec![only_source.to_owned()];
    settings.serve.totals = false;
    settings
}

fn response_leaks_secret(ans: &Response) -> bool {
    let text = serde_json::to_string(ans).unwrap();
    text.contains(SECRET_WORD) || text.to_ascii_lowercase().contains("juniper bay") || text.contains(HIDDEN_MARKER)
}

#[test]
fn empty_and_non_sqlite_files_are_hidden() {
    for payload in [&b""[..], &b"not a sqlite file at all"[..]] {
        let home = Home::new();
        let crush_dir = home.folder("open/.crush");
        let crush_db = crush_dir.join("crush.db");
        fs::write(&crush_db, payload).unwrap();
        let settings = restricted_settings(&home, "crush", Some(crush_dir));
        let ans = home.ask(&settings);
        assert!(ans.error.is_none(), "{:?}", ans.error);
        assert!(refs(&ans).is_empty());

        let home2 = Home::new();
        let t3_db = home2.path(".t3/userdata/statev2.sqlite");
        fs::create_dir_all(t3_db.parent().unwrap()).unwrap();
        fs::write(&t3_db, payload).unwrap();
        let settings2 = restricted_settings(&home2, "t3code", None);
        let ans2 = home2.ask(&settings2);
        // T3 Code drives other tools, so an unreadable database fails closed with Broken.
        assert!(ans2.error.is_some(), "expected fail-closed Broken error on unreadable T3 db");
        assert!(refs(&ans2).is_empty());
    }
}

#[test]
fn replaced_database_inode_is_never_reused_from_last() {
    let home = Home::new();
    let crush_dir = home.folder("open/.crush");
    let live = crush_dir.join("crush.db");
    let hidden_tmp = crush_dir.join("crush.hidden.tmp");

    {
        let db = Connection::open(&live).unwrap();
        crush_schema(&db, "delete", "a clean lantern message", "clean note");
    }
    {
        let db = Connection::open(&hidden_tmp).unwrap();
        crush_schema(&db, "delete", &format!("a lantern message with {SECRET_WORD}"), "clean note");
    }

    let settings = restricted_settings(&home, "crush", Some(crush_dir));
    let before = home.found(&settings);
    assert!(before.contains("crush:s1"), "clean db should be visible");

    // Atomic rename replaces the inode while LAST holds a connection to the old inode.
    fs::rename(&hidden_tmp, &live).unwrap();

    let after = home.ask(&settings);
    assert!(after.error.is_none(), "{:?}", after.error);
    assert!(refs(&after).is_empty(), "hidden replacement leaked via stale LAST inode");
    assert!(!response_leaks_secret(&after));
}

#[test]
#[ignore = "helper writer for the test of one transaction"]
fn external_writer_process() {
    let mode = std::env::var("TG_SINGLE_MODE").unwrap();
    let source = std::env::var("TG_SINGLE_SOURCE").unwrap();
    let journal = std::env::var("TG_SINGLE_JOURNAL").unwrap();
    let live = PathBuf::from(std::env::var("TG_SINGLE_DB").unwrap());
    let folder = std::env::var("TG_SINGLE_FOLDER").unwrap_or_else(|_| "/open".to_owned());
    let (stop, deadline) = start_writer_watchdog(300);
    let clean_body = "lantern clean message";
    let hidden_body = format!("lantern {HIDDEN_MARKER} message");
    let mut toggle = false;

    if mode == "rename" || mode == "empty_rename" {
        let dir = live.parent().unwrap();
        let clean_src = dir.join("seed_clean.db");
        let secret_src = dir.join("seed_secret.db");
        let empty_src = dir.join("seed_empty.db");
        let build = |p: &PathBuf, body: &str, extra: &str| {
            let _ = fs::remove_file(p);
            let db = Connection::open(p).unwrap();
            match source.as_str() {
                "crush" => crush_schema(&db, &journal, body, extra),
                "opencode" => opencode_schema(&db, &journal, &folder, body, extra),
                "t3code" => t3_single_schema(&db, &journal, &folder, body, extra),
                "custom" => custom_schema(&db, &journal, &folder, &format!("{body} {extra}")),
                other => panic!("unknown source {other}"),
            }
        };
        build(&clean_src, clean_body, "ok");
        build(&secret_src, &hidden_body, SECRET_WORD);
        fs::write(&empty_src, b"").unwrap();
        let stage = dir.join("stage.tmp");
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            toggle = !toggle;
            let src = if mode == "empty_rename" {
                if toggle { &empty_src } else { &secret_src }
            } else if toggle {
                &secret_src
            } else {
                &clean_src
            };
            if fs::copy(src, &stage).and_then(|_| fs::rename(&stage, &live)).is_ok() {
                report_commit();
            }
            std::thread::sleep(Duration::from_micros(300));
        }
    } else {
        let db = Connection::open(&live).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            toggle = !toggle;
            let (body, extra) = if toggle { (hidden_body.as_str(), SECRET_WORD) } else { (clean_body, "ok") };
            let result = match source.as_str() {
                "crush" => {
                    let parts = json!([{"type": "text", "data": {"text": body}}]).to_string();
                    db.execute_batch("begin immediate;")
                        .and_then(|_| db.execute("update messages set parts = ?1 where id = 'm1'", [&parts]))
                        .and_then(|_| db.execute("update notes set body = ?1 where id = 1", [extra]))
                        .and_then(|_| db.execute_batch("commit;"))
                }
                "opencode" => {
                    let part_data = json!({"type": "text", "text": body}).to_string();
                    db.execute_batch("begin immediate;")
                        .and_then(|_| db.execute("update part set data = ?1 where id = 'p1'", [&part_data]))
                        .and_then(|_| db.execute("update notes set body = ?1 where id = 1", [extra]))
                        .and_then(|_| db.execute_batch("commit;"))
                }
                "t3code" => {
                    let msg = json!({"text": body}).to_string();
                    db.execute_batch("begin immediate;")
                        .and_then(|_| {
                            db.execute(
                                "update orchestration_v2_projection_messages set payload_json = ?1 where message_id = 'm1'",
                                [&msg],
                            )
                        })
                        .and_then(|_| db.execute("update notes set body = ?1 where id = 1", [extra]))
                        .and_then(|_| db.execute_batch("commit;"))
                }
                "custom" => {
                    let text = format!("{body} {extra}");
                    db.execute("update msgs set text = ?1 where id = 'c1'", [text]).map(|_| ())
                }
                other => panic!("unknown source {other}"),
            };
            report(&db, result);
            std::thread::sleep(Duration::from_micros(300));
        }
    }
}

#[test]
fn check_and_read_share_one_transaction_under_external_writer() {
    for source in ["crush", "opencode", "t3code", "custom"] {
        for mode in ["rename", "inplace", "empty_rename"] {
            for journal in ["delete", "wal"] {
                let home = Home::new();
                let open_str = home.path("open").display().to_string();
                let (db_path, settings, show_ref) = match source {
                    "crush" => {
                        let dir = home.folder("open/.crush");
                        let p = dir.join("crush.db");
                        {
                            let db = Connection::open(&p).unwrap();
                            crush_schema(&db, journal, "lantern clean message", "ok");
                        }
                        (p, restricted_settings(&home, "crush", Some(dir)), "crush:s1")
                    }
                    "opencode" => {
                        let dir = home.folder("opencode");
                        let p = dir.join("opencode.db");
                        {
                            let db = Connection::open(&p).unwrap();
                            opencode_schema(&db, journal, &open_str, "lantern clean message", "ok");
                        }
                        (p, restricted_settings(&home, "opencode", Some(dir)), "opencode:s1")
                    }
                    "t3code" => {
                        let p = home.path(".t3/userdata/statev2.sqlite");
                        fs::create_dir_all(p.parent().unwrap()).unwrap();
                        {
                            let db = Connection::open(&p).unwrap();
                            t3_single_schema(&db, journal, &open_str, "lantern clean message", "ok");
                        }
                        (p, restricted_settings(&home, "t3code", None), "t3code:t1")
                    }
                    "custom" => {
                        let dir = home.folder("custom");
                        let p = dir.join("chat.sqlite");
                        {
                            let db = Connection::open(&p).unwrap();
                            custom_schema(&db, journal, &open_str, "lantern clean message");
                        }
                        let mut s = restricted_settings(&home, "custom", None);
                        s.serve.sources = vec!["mycustom".to_owned()];
                        s.custom.insert(
                            "mycustom".into(),
                            Custom {
                                kind: Kind::Sqlite,
                                enabled: true,
                                name: Some("My Custom".into()),
                                roots: vec![dir.display().to_string()],
                                files: vec!["*.sqlite".into()],
                                exclude_files: vec![],
                                link: None,
                                resume: None,
                                query: Some("select id, k as key, role, folder, text from msgs".into()),
                                fields: Default::default(),
                                only: Default::default(),
                                roles: Default::default(),
                            },
                        );
                        (p, s, "mycustom:c1")
                    }
                    _ => unreachable!(),
                };

                let before = home.found(&settings);
                assert!(
                    before.contains(show_ref),
                    "baseline clean db for {source}/{mode}/{journal} did not show {show_ref}: {before:?}"
                );

                let writer = Writer::start(
                    Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", "external_writer_process", "--ignored"])
                        .env("TG_SINGLE_MODE", mode)
                        .env("TG_SINGLE_SOURCE", source)
                        .env("TG_SINGLE_JOURNAL", journal)
                        .env("TG_SINGLE_DB", &db_path)
                        .env("TG_SINGLE_FOLDER", &open_str)
                        .stderr(Stdio::null()),
                );

                let show_req = json!({"version": 1, "show": {"ref": show_ref}}).to_string().into_bytes();
                for _ in writer.rounds(25) {
                    let ans = home.ask(&settings);
                    if mode != "empty_rename" || source != "t3code" {
                        assert!(ans.error.is_none(), "unexpected error for {source}/{mode}/{journal}: {:?}", ans.error);
                    }
                    assert!(
                        !response_leaks_secret(&ans),
                        "search leaked secret for {source}/{mode}/{journal}: {ans:?}"
                    );
                    let show_ans = serve::answer(
                        &show_req,
                        &settings,
                        &Options { allow_caller_roots: false, allow_caller_rules: false },
                        home.env(),
                    );
                    assert!(
                        !response_leaks_secret(&show_ans),
                        "show leaked secret for {source}/{mode}/{journal}: {show_ans:?}"
                    );
                }

                drop(writer);
            }
        }
    }
}

const OLD_T3_TITLE: &str = "Title ONE secret_title_9921";
const NEW_T3_TITLE: &str = "Title TWO clean";

fn t3_linked_schema(
    db: &Connection,
    journal: &str,
    folder: &str,
    driver: &str,
    native_id: &str,
    title: &str,
    extra_body: &str,
) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(
             thread_id text primary key, project_id text, title text,
             archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(
             message_id text primary key, thread_id text, role text, created_at text, payload_json text);
         create index idx_m on orchestration_v2_projection_messages(thread_id);
         create table orchestration_v2_projection_provider_threads(
             provider_thread_id text primary key, thread_id text, driver text, payload_json text);
         create index idx_p on orchestration_v2_projection_provider_threads(thread_id);
         create table notes(id integer primary key, thread_id text, body text);"
    ))
    .unwrap();
    db.execute("insert into projection_projects values ('p1', ?1)", [folder]).unwrap();
    db.execute("insert into orchestration_v2_projection_threads values ('t-000', 'p1', ?1, null, null, '{}')", [title])
        .unwrap();
    let msg = json!({"text": "brief note"}).to_string();
    db.execute(
        "insert into orchestration_v2_projection_messages values ('m1', 't-000', 'user', '2030-01-02T10:00:00Z', ?1)",
        [&msg],
    )
    .unwrap();
    let link_payload = json!({"nativeThreadRef": {"nativeId": native_id}}).to_string();
    db.execute(
        "insert into orchestration_v2_projection_provider_threads values ('pt1', 't-000', ?1, ?2)",
        [driver, &link_payload],
    )
    .unwrap();
    db.execute("insert into notes values (1, 't-000', ?1)", [extra_body]).unwrap();
}

#[test]
#[ignore = "helper writer for the linked title test"]
fn linked_writer_process() {
    let mode = std::env::var("TG_LINKED_MODE").unwrap();
    let journal = std::env::var("TG_LINKED_JOURNAL").unwrap();
    let live = PathBuf::from(std::env::var("TG_LINKED_DB").unwrap());
    let folder = std::env::var("TG_LINKED_FOLDER").unwrap();
    let driver = std::env::var("TG_LINKED_DRIVER").unwrap();
    let native_id = std::env::var("TG_LINKED_NATIVE").unwrap();
    let (stop, deadline) = start_writer_watchdog(300);
    let mut toggle = false;

    if mode == "rename" {
        let dir = live.parent().unwrap();
        let state1 = dir.join("state1.db");
        let state2 = dir.join("state2.db");
        let build = |p: &PathBuf, title: &str, extra: &str| {
            let _ = fs::remove_file(p);
            let db = Connection::open(p).unwrap();
            t3_linked_schema(&db, &journal, &folder, &driver, &native_id, title, extra);
        };
        build(&state1, OLD_T3_TITLE, SECRET_WORD);
        build(&state2, NEW_T3_TITLE, "ok");
        let stage = dir.join("stage.tmp");
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            toggle = !toggle;
            let src = if toggle { &state1 } else { &state2 };
            if fs::copy(src, &stage).and_then(|_| fs::rename(&stage, &live)).is_ok() {
                report_commit();
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    } else {
        let db = Connection::open(&live).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            toggle = !toggle;
            let (title, extra) = if toggle { (OLD_T3_TITLE, SECRET_WORD) } else { (NEW_T3_TITLE, "ok") };
            let result = db
                .execute_batch("begin immediate;")
                .and_then(|_| {
                    db.execute(
                        "update orchestration_v2_projection_threads set title = ?1 where thread_id = 't-000'",
                        [title],
                    )
                })
                .and_then(|_| db.execute("update notes set body = ?1 where id = 1", [extra]))
                .and_then(|_| db.execute_batch("commit;"));
            report(&db, result);
            std::thread::sleep(Duration::from_millis(4));
        }
    }
}

#[test]
fn linked_t3_title_never_leaks_under_external_writer() {
    for (driver, inner_src, native_id) in [("claudeAgent", "claude", "c-000"), ("opencode", "opencode", "oc-000")] {
        for mode in ["rename", "inplace"] {
            for journal in ["delete", "wal"] {
                let home = Home::new();
                let open_str = home.path("open").display().to_string();
                let t3_path = home.path(".t3/userdata/statev2.sqlite");
                fs::create_dir_all(t3_path.parent().unwrap()).unwrap();
                {
                    let db = Connection::open(&t3_path).unwrap();
                    t3_linked_schema(&db, journal, &open_str, driver, native_id, NEW_T3_TITLE, "ok");
                }

                let mut settings = restricted_settings(&home, inner_src, None);
                settings.serve.sources = vec![inner_src.to_owned(), "t3code".to_owned()];
                settings.sources.insert("t3code".into(), Source { enabled: true, ..Source::default() });
                if inner_src == "claude" {
                    let c_path = home.path(".claude/projects/p1/c-000.jsonl");
                    fs::create_dir_all(c_path.parent().unwrap()).unwrap();
                    let line = json!({
                        "type": "user",
                        "sessionId": native_id,
                        "cwd": open_str,
                        "timestamp": "2030-01-02T10:00:00Z",
                        "message": {"role": "user", "content": "lantern lantern lantern in claude session"}
                    });
                    fs::write(&c_path, format!("{line}\n")).unwrap();
                } else {
                    let oc_dir = home.folder("opencode");
                    let oc_db = oc_dir.join("opencode.db");
                    let db = Connection::open(&oc_db).unwrap();
                    opencode_schema(&db, journal, &open_str, "lantern lantern lantern in opencode session", "ok");
                    db.execute("update session set id = ?1, title = '' where id = 's1'", [native_id]).unwrap();
                    db.execute("update message set session_id = ?1 where session_id = 's1'", [native_id]).unwrap();
                    db.execute("update part set session_id = ?1 where session_id = 's1'", [native_id]).unwrap();
                    db.execute("update notes set session_id = ?1 where session_id = 's1'", [native_id]).unwrap();
                    settings.sources.insert(
                        "opencode".into(),
                        Source { enabled: true, roots: vec![oc_dir.display().to_string()], ..Source::default() },
                    );
                }

                let show_ref = format!("{inner_src}:{native_id}");
                let before = home.found(&settings);
                assert!(before.contains(&show_ref), "baseline did not show {show_ref}: {before:?}");

                let writer = Writer::start(
                    Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", "linked_writer_process", "--ignored"])
                        .env("TG_LINKED_MODE", mode)
                        .env("TG_LINKED_JOURNAL", journal)
                        .env("TG_LINKED_DB", &t3_path)
                        .env("TG_LINKED_FOLDER", &open_str)
                        .env("TG_LINKED_DRIVER", driver)
                        .env("TG_LINKED_NATIVE", native_id)
                        .stderr(Stdio::null()),
                );

                let title_query = |word: &str| {
                    json!({"version": 1, "search": {"queries": [word], "limit": 10}}).to_string().into_bytes()
                };
                // Both titles have the word "title", which the looser search takes as a hit of its
                // own. So it gets a word that only the hidden title has.
                let mut strict = settings.clone();
                strict.loose.below = 0;
                let show_req = json!({"version": 1, "show": {"ref": show_ref}}).to_string().into_bytes();
                for _ in writer.rounds(25) {
                    let ans = home.ask(&settings);
                    let txt = serde_json::to_string(&ans).unwrap();
                    assert!(
                        !txt.contains("secret_title_9921") && !txt.contains(SECRET_WORD),
                        "search leaked old T3 title for {inner_src}/{mode}/{journal}: {txt}"
                    );
                    for (word, settings) in [("secret_title_9921", &strict), ("9921", &settings)] {
                        let title_ans = serve::answer(
                            &title_query(word),
                            settings,
                            &Options { allow_caller_roots: false, allow_caller_rules: false },
                            home.env(),
                        );
                        assert!(
                            refs(&title_ans).is_empty(),
                            "title-only search matched old hidden T3 title for {inner_src}/{mode}/{journal}: {title_ans:?}"
                        );
                    }
                    let show_ans = serve::answer(
                        &show_req,
                        &settings,
                        &Options { allow_caller_roots: false, allow_caller_rules: false },
                        home.env(),
                    );
                    let show_txt = serde_json::to_string(&show_ans).unwrap();
                    assert!(
                        !show_txt.contains("secret_title_9921") && !show_txt.contains(SECRET_WORD),
                        "show leaked old T3 title for {inner_src}/{mode}/{journal}: {show_txt}"
                    );
                }

                drop(writer);
            }
        }
    }
}

const SUBAGENT_STATE_ONE: &str = "STATE_ONE_SUBAGENT_8831";

fn family_t3_schema(db: &Connection, journal: &str, folder: &str, sub_body: &str, parent_note: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(
             thread_id text primary key, project_id text, title text,
             archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(
             message_id text primary key, thread_id text, role text, created_at text, payload_json text);
         create index idx_m on orchestration_v2_projection_messages(thread_id);
         create table orchestration_v2_projection_provider_threads(
             provider_thread_id text primary key, thread_id text, driver text, payload_json text);
         create table notes(id integer primary key, thread_id text, body text);"
    ))
    .unwrap();
    db.execute("insert into projection_projects values ('p1', ?1)", [folder]).unwrap();
    db.execute(
        "insert into orchestration_v2_projection_threads values ('t-parent', 'p1', 'Parent', null, null, '{}')",
        [],
    )
    .unwrap();
    let sub_payload =
        json!({"lineage": {"relationshipToParent": "subagent", "parentThreadId": "t-parent", "rootThreadId": "t-parent"}})
            .to_string();
    db.execute(
        "insert into orchestration_v2_projection_threads values ('t-sub', 'p1', 'Sub', null, null, ?1)",
        [&sub_payload],
    )
    .unwrap();
    db.execute(
        "insert into orchestration_v2_projection_messages values ('mp1', 't-parent', 'user', '2030-01-02T10:00:00Z', ?1)",
        [json!({"text": "parent message"}).to_string()],
    )
    .unwrap();
    db.execute(
        "insert into orchestration_v2_projection_messages values ('ms1', 't-sub', 'user', '2030-01-02T10:01:00Z', ?1)",
        [json!({"text": sub_body}).to_string()],
    )
    .unwrap();
    db.execute("insert into notes values (1, 't-parent', ?1)", [parent_note]).unwrap();
}

fn family_crush_schema(db: &Connection, journal: &str, sub_body: &str, parent_note: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table sessions(id text primary key, parent_session_id text, title text);
         create table messages(id text primary key, session_id text, role text, parts text, created_at real);
         create table notes(id integer primary key, session_id text, body text);"
    ))
    .unwrap();
    db.execute("insert into sessions values ('s-parent', '', 'Parent')", []).unwrap();
    db.execute("insert into sessions values ('s-sub', 's-parent', 'Sub')", []).unwrap();
    let p_parts = json!([{"type": "text", "data": {"text": "parent message"}}]).to_string();
    let s_parts = json!([{"type": "text", "data": {"text": sub_body}}]).to_string();
    db.execute("insert into messages values ('mp1', 's-parent', 'user', ?1, 1700000000.0)", [&p_parts]).unwrap();
    db.execute("insert into messages values ('ms1', 's-sub', 'user', ?1, 1700000001.0)", [&s_parts]).unwrap();
    db.execute("insert into notes values (1, 's-parent', ?1)", [parent_note]).unwrap();
}

fn family_opencode_schema(db: &Connection, journal: &str, folder: &str, sub_body: &str, parent_note: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table project(id text primary key, worktree text);
         create table session(id text primary key, project_id text, parent_id text, title text, directory text, time_created integer, time_updated integer, time_archived integer);
         create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
         create table part(id text primary key, message_id text, session_id text, time_created integer, time_updated integer, data text);
         create table notes(id integer primary key, session_id text, body text);"
    ))
    .unwrap();
    db.execute("insert into project values ('p1', ?1)", [folder]).unwrap();
    db.execute(
        "insert into session values ('s-parent', 'p1', null, 'Parent', ?1, 1700000000000, 1700000000000, null)",
        [folder],
    )
    .unwrap();
    db.execute(
        "insert into session values ('s-sub', 'p1', 's-parent', 'Sub', ?1, 1700000001000, 1700000001000, null)",
        [folder],
    )
    .unwrap();
    let mdata = json!({"role": "user", "time": {"created": 1700000000000i64}}).to_string();
    db.execute("insert into message values ('mp1', 's-parent', 1700000000000, 1700000000000, ?1)", [&mdata]).unwrap();
    db.execute("insert into message values ('ms1', 's-sub', 1700000001000, 1700000001000, ?1)", [&mdata]).unwrap();
    db.execute(
        "insert into part values ('pp1', 'mp1', 's-parent', 1700000000000, 1700000000000, ?1)",
        [json!({"type": "text", "text": "parent message"}).to_string()],
    )
    .unwrap();
    db.execute(
        "insert into part values ('ps1', 'ms1', 's-sub', 1700000001000, 1700000001000, ?1)",
        [json!({"type": "text", "text": sub_body}).to_string()],
    )
    .unwrap();
    db.execute("insert into notes values (1, 's-parent', ?1)", [parent_note]).unwrap();
}

fn family_goose_schema(db: &Connection, journal: &str, folder: &str, sub_body: &str, parent_note: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table sessions(id text primary key, description text, working_dir text, parent_session_id text);
         create table messages(id integer primary key, session_id text, role text, content_json text, created_timestamp real);
         create table notes(id integer primary key, session_id text, body text);"
    ))
    .unwrap();
    db.execute("insert into sessions values ('s-parent', 'Parent', ?1, null)", [folder]).unwrap();
    db.execute("insert into sessions values ('s-sub', 'Sub', ?1, 's-parent')", [folder]).unwrap();
    let p_content = json!([{"type": "text", "text": "parent message"}]).to_string();
    let s_content = json!([{"type": "text", "text": sub_body}]).to_string();
    db.execute("insert into messages values (1, 's-parent', 'user', ?1, 1700000000.0)", [&p_content]).unwrap();
    db.execute("insert into messages values (2, 's-sub', 'user', ?1, 1700000001.0)", [&s_content]).unwrap();
    db.execute("insert into notes values (1, 's-parent', ?1)", [parent_note]).unwrap();
}

fn family_zed_schema(db: &Connection, journal: &str, folder: &str, sub_body: &str, parent_note: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table threads(id text primary key, summary text, updated_at text, parent_id text, folder_paths text, folder_paths_order text, data_type text, data text);
         create table notes(id integer primary key, id_ref text, body text);"
    ))
    .unwrap();
    let p_doc = json!({
        "version": "0.3.0",
        "messages": [{"User": {"id": "mp1", "content": [{"Text": "parent message"}]}}]
    })
    .to_string();
    let s_doc = json!({
        "version": "0.3.0",
        "messages": [{"User": {"id": "ms1", "content": [{"Text": sub_body}]}}]
    })
    .to_string();
    db.execute(
        "insert into threads values ('z-parent', 'Parent', '2030-01-02T10:00:00Z', null, ?1, '0', 'json', ?2)",
        [folder, &p_doc],
    )
    .unwrap();
    db.execute(
        "insert into threads values ('z-sub', 'Sub', '2030-01-02T10:01:00Z', 'z-parent', ?1, '0', 'json', ?2)",
        [folder, &s_doc],
    )
    .unwrap();
    // Put the side text in a column of `threads` itself (Zed's OWNERS is main=[("threads","id")]).
    db.execute("alter table threads add column extra text", []).unwrap();
    db.execute("update threads set extra = ?1 where id = 'z-parent'", [parent_note]).unwrap();
}

fn family_custom_schema(db: &Connection, journal: &str, folder: &str, sub_body: &str, parent_note: &str) {
    db.execute_batch(&format!(
        "pragma journal_mode = {journal};
         create table msgs(id text, k text, role text, folder text, text text, extra text);"
    ))
    .unwrap();
    db.execute("insert into msgs values ('c1', 'k1', 'user', ?1, ?2, ?3)", [folder, sub_body, parent_note]).unwrap();
}

#[test]
#[ignore = "helper writer for the family test"]
fn family_writer_process() {
    let source = std::env::var("TG_FAMILY_SOURCE").unwrap();
    let _journal = std::env::var("TG_FAMILY_JOURNAL").unwrap();
    let live = PathBuf::from(std::env::var("TG_FAMILY_DB").unwrap());
    let (stop, deadline) = start_writer_watchdog(300);
    let db = Connection::open(&live).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let mut toggle = false;
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        toggle = !toggle;
        let (sub_body, parent_note) = if toggle {
            (format!("lantern {SUBAGENT_STATE_ONE}"), SECRET_WORD)
        } else {
            ("lantern STATE_TWO_CLEAN".to_owned(), "ok")
        };
        let result = db
            .execute_batch("begin immediate;")
            .and_then(|_| match source.as_str() {
                "t3code" => db
                    .execute(
                        "update orchestration_v2_projection_messages set payload_json = ?1 where message_id = 'ms1'",
                        [json!({"text": sub_body}).to_string()],
                    )
                    .and_then(|_| db.execute("update notes set body = ?1 where id = 1", [parent_note])),
                "crush" => db
                    .execute(
                        "update messages set parts = ?1 where id = 'ms1'",
                        [json!([{"type": "text", "data": {"text": sub_body}}]).to_string()],
                    )
                    .and_then(|_| db.execute("update notes set body = ?1 where id = 1", [parent_note])),
                "opencode" => db
                    .execute(
                        "update part set data = ?1 where id = 'ps1'",
                        [json!({"type": "text", "text": sub_body}).to_string()],
                    )
                    .and_then(|_| db.execute("update notes set body = ?1 where id = 1", [parent_note])),
                "goose" => db
                    .execute(
                        "update messages set content_json = ?1 where id = 2",
                        [json!([{"type": "text", "text": sub_body}]).to_string()],
                    )
                    .and_then(|_| db.execute("update notes set body = ?1 where id = 1", [parent_note])),
                "zed" => {
                    let s_doc = json!({
                        "version": "0.3.0",
                        "messages": [{"User": {"id": "ms1", "content": [{"Text": sub_body}]}}]
                    })
                    .to_string();
                    db.execute("update threads set data = ?1 where id = 'z-sub'", [&s_doc])
                        .and_then(|_| db.execute("update threads set extra = ?1 where id = 'z-parent'", [parent_note]))
                }
                "custom" => {
                    db.execute("update msgs set text = ?1, extra = ?2 where id = 'c1'", [&sub_body, parent_note])
                }
                other => panic!("unknown source {other}"),
            })
            .and_then(|_| db.execute_batch("commit;"));
        report(&db, result);
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[test]
fn parent_and_subagent_share_one_transaction_under_external_writer() {
    for source in ["t3code", "crush", "opencode", "goose", "zed", "custom"] {
        for journal in ["wal", "delete"] {
            let home = Home::new();
            let open_str = home.path("open").display().to_string();
            let (db_path, mut settings, sub_ref, sub_msg_ref) = match source {
                "t3code" => {
                    let p = home.path(".t3/userdata/statev2.sqlite");
                    fs::create_dir_all(p.parent().unwrap()).unwrap();
                    {
                        let db = Connection::open(&p).unwrap();
                        family_t3_schema(&db, journal, &open_str, "lantern STATE_TWO_CLEAN", "ok");
                    }
                    (p, restricted_settings(&home, "t3code", None), "t3code:t-sub", "t3code:t-sub@ms1")
                }
                "crush" => {
                    let dir = home.folder("open/.crush");
                    let p = dir.join("crush.db");
                    {
                        let db = Connection::open(&p).unwrap();
                        family_crush_schema(&db, journal, "lantern STATE_TWO_CLEAN", "ok");
                    }
                    (p, restricted_settings(&home, "crush", Some(dir)), "crush:s-sub", "crush:s-sub@ms1")
                }
                "opencode" => {
                    let dir = home.folder("opencode");
                    let p = dir.join("opencode.db");
                    {
                        let db = Connection::open(&p).unwrap();
                        family_opencode_schema(&db, journal, &open_str, "lantern STATE_TWO_CLEAN", "ok");
                    }
                    (p, restricted_settings(&home, "opencode", Some(dir)), "opencode:s-sub", "opencode:s-sub@ms1")
                }
                "goose" => {
                    let dir = home.folder("goose");
                    let p = dir.join("sessions/sessions.db");
                    fs::create_dir_all(p.parent().unwrap()).unwrap();
                    {
                        let db = Connection::open(&p).unwrap();
                        family_goose_schema(&db, journal, &open_str, "lantern STATE_TWO_CLEAN", "ok");
                    }
                    (p, restricted_settings(&home, "goose", Some(dir)), "goose:s-sub", "goose:s-sub@2")
                }
                "zed" => {
                    let dir = home.folder("zed");
                    let p = dir.join("threads/threads.db");
                    fs::create_dir_all(p.parent().unwrap()).unwrap();
                    {
                        let db = Connection::open(&p).unwrap();
                        family_zed_schema(&db, journal, &open_str, "lantern STATE_TWO_CLEAN", "ok");
                    }
                    (p, restricted_settings(&home, "zed", Some(dir)), "zed:z-sub", "zed:z-sub@ms1")
                }
                "custom" => {
                    let dir = home.folder("custom");
                    let p = dir.join("chat.sqlite");
                    {
                        let db = Connection::open(&p).unwrap();
                        family_custom_schema(&db, journal, &open_str, "lantern STATE_TWO_CLEAN", "ok");
                    }
                    let mut s = restricted_settings(&home, "custom", None);
                    s.serve.sources = vec!["mycustom".to_owned()];
                    s.custom.insert(
                        "mycustom".into(),
                        Custom {
                            kind: Kind::Sqlite,
                            enabled: true,
                            name: Some("My Custom".into()),
                            roots: vec![dir.display().to_string()],
                            files: vec!["*.sqlite".into()],
                            exclude_files: vec![],
                            link: None,
                            resume: None,
                            query: Some("select id, k as key, role, folder, text, extra from msgs".into()),
                            fields: Default::default(),
                            only: Default::default(),
                            roles: Default::default(),
                        },
                    );
                    (p, s, "mycustom:c1", "mycustom:c1@k1")
                }
                _ => unreachable!(),
            };
            settings.serve.hide_parents = true;

            let before = home.found(&settings);
            assert!(before.contains(sub_ref), "baseline {source}/{journal} missing {sub_ref}: {before:?}");

            let writer = Writer::start(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "family_writer_process", "--ignored"])
                    .env("TG_FAMILY_SOURCE", source)
                    .env("TG_FAMILY_JOURNAL", journal)
                    .env("TG_FAMILY_DB", &db_path)
                    .stderr(Stdio::null()),
            );

            let show_sub = json!({"version": 1, "show": {"ref": sub_ref}}).to_string().into_bytes();
            let show_msg = json!({"version": 1, "show": {"ref": sub_msg_ref}}).to_string().into_bytes();
            for _ in writer.rounds(30) {
                for req in [search(true), show_sub.clone(), show_msg.clone()] {
                    let ans = serve::answer(
                        &req,
                        &settings,
                        &Options { allow_caller_roots: false, allow_caller_rules: false },
                        home.env(),
                    );
                    let txt = serde_json::to_string(&ans).unwrap();
                    assert!(
                        !txt.contains(SUBAGENT_STATE_ONE) && !txt.contains(SECRET_WORD),
                        "leak in {source}/{journal}: {txt}"
                    );
                }
            }
            drop(writer);
        }
    }
}

#[test]
fn fresh_link_keeps_real_login_and_deleted_outer_thread_never_opens() {
    // 1. Login rule: a Claude session driven by a T3 thread with a disallowed
    // providerInstanceId stays hidden; an allowed one stays visible.
    for (login, should_show) in [("acct-blocked", false), ("acct-allowed", true)] {
        let home = Home::new();
        let open_str = home.path("open").display().to_string();
        let t3_path = home.path(".t3/userdata/statev2.sqlite");
        fs::create_dir_all(t3_path.parent().unwrap()).unwrap();
        {
            let db = Connection::open(&t3_path).unwrap();
            t3_linked_schema(&db, "wal", &open_str, "claudeAgent", "c-login", "Login thread", "ok");
            let link_payload = json!({
                "nativeThreadRef": {"nativeId": "c-login"},
                "providerInstanceId": login
            })
            .to_string();
            db.execute(
                "update orchestration_v2_projection_provider_threads set payload_json = ?1 where provider_thread_id = 'pt1'",
                [&link_payload],
            )
            .unwrap();
        }
        let c_path = home.path(".claude/projects/p1/c-login.jsonl");
        fs::create_dir_all(c_path.parent().unwrap()).unwrap();
        let line = json!({
            "type": "user",
            "sessionId": "c-login",
            "cwd": open_str,
            "timestamp": "2030-01-02T10:00:00Z",
            "message": {"role": "user", "content": "lantern login check"}
        });
        fs::write(&c_path, format!("{line}\n")).unwrap();

        let mut settings = restricted_settings(&home, "claude", None);
        settings.serve.sources = vec!["claude".into(), "t3code".into()];
        settings.sources.insert("t3code".into(), Source { enabled: true, ..Source::default() });
        settings.serve.logins = vec!["acct-allowed".into()];

        let got = home.found(&settings);
        assert_eq!(got.contains("claude:c-login"), should_show, "login={login}: {got:?}");
    }

    // 2. Deleted outer thread between survey and final check: with --no-subagents
    // and a folder rule, deleting the outer subagent thread never opens the inner session.
    let home = Home::new();
    let open_str = home.path("open").display().to_string();
    let t3_path = home.path(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(t3_path.parent().unwrap()).unwrap();
    {
        let db = Connection::open(&t3_path).unwrap();
        t3_linked_schema(&db, "wal", &open_str, "claudeAgent", "c-del", "Sub thread", "ok");
        let sub_payload =
            json!({"lineage": {"relationshipToParent": "subagent", "parentThreadId": "t-root"}}).to_string();
        db.execute(
            "update orchestration_v2_projection_threads set payload_json = ?1 where thread_id = 't-000'",
            [&sub_payload],
        )
        .unwrap();
    }
    let c_path = home.path(".claude/projects/p1/c-del.jsonl");
    fs::create_dir_all(c_path.parent().unwrap()).unwrap();
    let line = json!({
        "type": "user",
        "sessionId": "c-del",
        "cwd": open_str,
        "timestamp": "2030-01-02T10:00:00Z",
        "message": {"role": "user", "content": "lantern subagent check"}
    });
    fs::write(&c_path, format!("{line}\n")).unwrap();

    let mut settings = restricted_settings(&home, "claude", None);
    settings.serve.sources = vec!["claude".into(), "t3code".into()];
    settings.sources.insert("t3code".into(), Source { enabled: true, ..Source::default() });
    settings.serve.subagents = false;
    // Before deletion: hidden by no_subagents via T3 link.
    assert!(home.found(&settings).is_empty());
    // Mark outer T3 thread deleted: still hidden (and if deleted mid-request, check_family_fresh fails closed).
    {
        let db = Connection::open(&t3_path).unwrap();
        db.execute("update orchestration_v2_projection_threads set deleted_at = '2030-01-03T00:00:00Z' where thread_id = 't-000'", []).unwrap();
    }
    assert!(!home.found(&settings).contains("t3code:t-000"));
}

#[test]
fn read_family_fallback_no_duplicates_and_hide_messages_isolation() {
    let home = Home::new();
    let open_str = home.path("open").display().to_string();
    let dir = home.folder("custom_jsonl");
    let jsonl = dir.join("chats.jsonl");

    // Three NFC/NFD-equivalent IDs in one custom JSONL file join into one family
    // via `other_forms`, so `sources::read_family` falls back to looping over `ids`.
    // Include a fourth unrelated conversation so IDF/scores change if the family is duplicated.
    let id1 = "e\u{0301}-e\u{0301}";
    let id2 = "\u{00e9}-e\u{0301}";
    let id3 = "e\u{0301}-\u{00e9}";
    let lines = [
        json!({"id": id1, "role": "user", "folder": open_str, "text": "lantern alpha"}),
        json!({"id": id2, "role": "user", "folder": open_str, "text": "lantern beta"}),
        json!({"id": id3, "role": "user", "folder": open_str, "text": "lantern gamma"}),
        json!({"id": "other", "role": "user", "folder": open_str, "text": "lantern delta"}),
    ];
    fs::write(&jsonl, lines.iter().map(|v| format!("{v}\n")).collect::<String>()).unwrap();

    let mut settings = restricted_settings(&home, "myjsonl", None);
    settings.serve.sources = vec!["myjsonl".into()];
    settings.custom.insert(
        "myjsonl".into(),
        Custom {
            kind: Kind::Jsonl,
            enabled: true,
            name: Some("My JSONL".into()),
            roots: vec![dir.display().to_string()],
            files: vec!["*.jsonl".into()],
            exclude_files: vec![],
            link: None,
            resume: None,
            query: None,
            fields: threadgrep::config::Fields {
                id: Some("id".into()),
                role: Some("role".into()),
                folder: Some("folder".into()),
                text: Some("text".into()),
                ..Default::default()
            },
            only: Default::default(),
            roles: Default::default(),
        },
    );

    let q = json!({"version": 1, "search": {"queries": ["lantern alpha"], "limit": 100, "subagents": true}})
        .to_string()
        .into_bytes();
    let ans =
        serve::answer(&q, &settings, &Options { allow_caller_roots: false, allow_caller_rules: false }, home.env());
    let val = serde_json::to_value(&ans).unwrap();
    let results = val["search"]["conversations"].as_array().expect("search conversations");
    assert_eq!(results.len(), 4, "expected 4 distinct conversations, no duplicates: {val}");
    let refs: std::collections::HashSet<String> =
        results.iter().filter_map(|r| r["ref"].as_str().map(str::to_owned)).collect();
    assert_eq!(refs.len(), 4, "expected 4 unique refs: {results:?}");
    for r in results {
        assert_eq!(r["hits"].as_array().map(Vec::len), Some(1), "expected 1 hit per conversation: {r}");
    }

    // Compare scores and hits against the same 4 conversations in 4 separate files
    // (where each unit has 1 id, so `read_family` cannot duplicate conversations).
    let home_sep = Home::new();
    let sep_open = home_sep.path("open").display().to_string();
    let sep_dir = home_sep.folder("custom_jsonl");
    for (idx, (id, word)) in [(id1, "alpha"), (id2, "beta"), (id3, "gamma"), ("other", "delta")].into_iter().enumerate()
    {
        let line = json!({"id": id, "role": "user", "folder": sep_open, "text": format!("lantern {word}")});
        fs::write(sep_dir.join(format!("c{idx}.jsonl")), format!("{line}\n")).unwrap();
    }
    let mut sep_settings = restricted_settings(&home_sep, "myjsonl", None);
    sep_settings.serve.sources = vec!["myjsonl".into()];
    sep_settings.custom.insert(
        "myjsonl".into(),
        Custom {
            kind: Kind::Jsonl,
            enabled: true,
            name: Some("My JSONL".into()),
            roots: vec![sep_dir.display().to_string()],
            files: vec!["*.jsonl".into()],
            exclude_files: vec![],
            link: None,
            resume: None,
            query: None,
            fields: threadgrep::config::Fields {
                id: Some("id".into()),
                role: Some("role".into()),
                folder: Some("folder".into()),
                text: Some("text".into()),
                ..Default::default()
            },
            only: Default::default(),
            roles: Default::default(),
        },
    );
    let sep_ans = serve::answer(
        &q,
        &sep_settings,
        &Options { allow_caller_roots: false, allow_caller_rules: false },
        home_sep.env(),
    );
    let sep_val = serde_json::to_value(&sep_ans).unwrap();
    let sep_results = sep_val["search"]["conversations"].as_array().expect("sep search conversations");
    let scores = |arr: &[serde_json::Value]| -> std::collections::BTreeMap<String, (usize, u64)> {
        arr.iter()
            .map(|r| {
                let k = r["ref"].as_str().unwrap().to_owned();
                let h = r["hits"].as_array().unwrap().len();
                let s = (r["score"].as_f64().unwrap() * 1e6).round() as u64;
                (k, (h, s))
            })
            .collect()
    };
    assert_eq!(
        scores(results),
        scores(sep_results),
        "single-file custom JSONL must match separate-file scores and hit counts (no duplicates)"
    );

    let show_req = json!({"version": 1, "show": {"ref": format!("myjsonl:{id2}")}}).to_string().into_bytes();
    let show_ans = serve::answer(
        &show_req,
        &settings,
        &Options { allow_caller_roots: false, allow_caller_rules: false },
        home.env(),
    );
    let show_val = serde_json::to_value(&show_ans).unwrap();
    assert_eq!(
        show_val["show"]["messages"].as_array().map(Vec::len),
        Some(1),
        "show should have 1 message: {show_val}"
    );

    // Now test `hide = "messages"`: excluded word in id1 on line 1 must not hide id2's message on line 2.
    fs::write(&settings.serve.exclude_file, format!("[[terms]]\nhide = \"messages\"\nwords = [\"{SECRET_WORD}\"]\n"))
        .unwrap();
    let lines_hide = [
        json!({"id": id1, "role": "user", "folder": open_str, "text": format!("secret {SECRET_WORD}")}),
        json!({"id": id2, "role": "user", "folder": open_str, "text": "lantern clean beta"}),
        json!({"id": id1, "role": "user", "folder": open_str, "text": "lantern clean alpha"}),
    ];
    fs::write(&jsonl, lines_hide.iter().map(|v| format!("{v}\n")).collect::<String>()).unwrap();

    let ans2 = serve::answer(
        &search(true),
        &settings,
        &Options { allow_caller_roots: false, allow_caller_rules: false },
        home.env(),
    );
    let txt2 = serde_json::to_string(&ans2).unwrap();
    assert!(!txt2.contains(SECRET_WORD), "secret leaked: {txt2}");
    let val2 = serde_json::to_value(&ans2).unwrap();
    let res2 = val2["search"]["conversations"].as_array().expect("search conversations");
    assert_eq!(res2.len(), 2, "both id1 (clean line 3) and id2 (clean line 2) should appear: {val2}");

    let show_ans2 = serve::answer(
        &show_req,
        &settings,
        &Options { allow_caller_roots: false, allow_caller_rules: false },
        home.env(),
    );
    let show_val2 = serde_json::to_value(&show_ans2).unwrap();
    assert_eq!(
        show_val2["show"]["messages"].as_array().map(Vec::len),
        Some(1),
        "id2's message must not be hidden by id1's excluded line: {show_val2}"
    );
}

#[test]
fn two_live_t3_threads_driving_same_session_follow_table_order() {
    for (first_id, second_id) in [("t-a", "t-b"), ("t-b", "t-a")] {
        let home = Home::new();
        let open_str = home.path("open").display().to_string();
        let t3_path = home.path(".t3/userdata/statev2.sqlite");
        fs::create_dir_all(t3_path.parent().unwrap()).unwrap();
        {
            let db = Connection::open(&t3_path).unwrap();
            db.execute_batch(
                "create table projection_projects(project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads(
                     thread_id text primary key, project_id text, title text,
                     archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages(
                     message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads(
                     provider_thread_id text primary key, thread_id text, driver text, payload_json text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [&open_str]).unwrap();
            let link_payload = json!({"nativeThreadRef": {"nativeId": "c-two"}}).to_string();
            // Always insert threads in fixed order (t-a, t-b) so `members` order is fixed,
            // while varying insertion order in `NATIVE` (table order).
            for (idx, tid) in ["t-a", "t-b"].into_iter().enumerate() {
                let title = if tid == first_id { "Title First" } else { "Title Second" };
                db.execute(
                    "insert into orchestration_v2_projection_threads values (?1, 'p1', ?2, null, null, '{}')",
                    rusqlite::params![tid, title],
                )
                .unwrap();
                db.execute(
                    "insert into orchestration_v2_projection_messages values (?1, ?2, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"hello\"}')",
                    rusqlite::params![format!("m{idx}"), tid],
                )
                .unwrap();
            }
            for (idx, tid) in [first_id, second_id].into_iter().enumerate() {
                db.execute(
                    "insert into orchestration_v2_projection_provider_threads values (?1, ?2, 'claudeAgent', ?3)",
                    rusqlite::params![format!("pt{idx}"), tid, &link_payload],
                )
                .unwrap();
            }
        }
        let c_path = home.path(".claude/projects/p1/c-two.jsonl");
        fs::create_dir_all(c_path.parent().unwrap()).unwrap();
        let line = json!({
            "type": "user",
            "sessionId": "c-two",
            "cwd": open_str,
            "timestamp": "2030-01-02T10:00:00Z",
            "message": {"role": "user", "content": "lantern two links"}
        });
        fs::write(&c_path, format!("{line}\n")).unwrap();

        let mut settings = restricted_settings(&home, "claude", None);
        settings.serve.sources = vec!["claude".into(), "t3code".into()];
        settings.sources.insert("t3code".into(), Source { enabled: true, ..Source::default() });

        let ans = serve::answer(
            &search(true),
            &settings,
            &Options { allow_caller_roots: false, allow_caller_rules: false },
            home.env(),
        );
        let val = serde_json::to_value(&ans).unwrap();
        let entry = val["search"]["conversations"]
            .as_array()
            .and_then(|a| a.iter().find(|r| r["ref"].as_str() == Some("claude:c-two")))
            .expect("claude:c-two in search");
        assert_eq!(
            entry["title"].as_str(),
            Some("Title Second"),
            "search order ({first_id}, {second_id}) must pick last link in table order: {entry}"
        );

        let show_req = json!({"version": 1, "show": {"ref": "claude:c-two"}}).to_string().into_bytes();
        let show_ans = serve::answer(
            &show_req,
            &settings,
            &Options { allow_caller_roots: false, allow_caller_rules: false },
            home.env(),
        );
        let show_val = serde_json::to_value(&show_ans).unwrap();
        assert_eq!(
            show_val["show"]["title"].as_str(),
            Some("Title Second"),
            "show order ({first_id}, {second_id}) must pick last link in table order: {show_val}"
        );
    }
}

#[test]
fn zero_message_t3_thread_hide_messages_hides_title_and_folder() {
    for (case, thread_title, thread_folder_sub, claude_folder_sub) in [
        ("word_in_title", format!("Title {SECRET_WORD}"), "clean", "clean"),
        ("word_in_thread_folder_only", "Clean Title".into(), SECRET_WORD, "clean"),
        ("word_in_both_folders", "Clean Title".into(), SECRET_WORD, SECRET_WORD),
    ] {
        let home = Home::new();
        let thread_folder = home.path(&format!("open/{thread_folder_sub}"));
        let claude_folder = home.path(&format!("open/{claude_folder_sub}"));
        fs::create_dir_all(&thread_folder).unwrap();
        fs::create_dir_all(&claude_folder).unwrap();

        let t3_path = home.path(".t3/userdata/statev2.sqlite");
        fs::create_dir_all(t3_path.parent().unwrap()).unwrap();
        {
            let db = Connection::open(&t3_path).unwrap();
            db.execute_batch(
                "create table projection_projects(project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads(
                     thread_id text primary key, project_id text, title text,
                     archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages(
                     message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads(
                     provider_thread_id text primary key, thread_id text, driver text, payload_json text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [thread_folder.display().to_string()])
                .unwrap();
            // Zero messages in orchestration_v2_projection_messages -> c.gone = true.
            db.execute(
                "insert into orchestration_v2_projection_threads values ('t-zero', 'p1', ?1, null, null, '{}')",
                [&thread_title],
            )
            .unwrap();
            let link_payload = json!({"nativeThreadRef": {"nativeId": "c-zero"}}).to_string();
            db.execute(
                "insert into orchestration_v2_projection_provider_threads values ('pt1', 't-zero', 'claudeAgent', ?1)",
                [&link_payload],
            )
            .unwrap();
        }
        let c_path = home.path(".claude/projects/p1/c-zero.jsonl");
        fs::create_dir_all(c_path.parent().unwrap()).unwrap();
        let line = json!({
            "type": "user",
            "sessionId": "c-zero",
            "cwd": claude_folder.display().to_string(),
            "timestamp": "2030-01-02T10:00:00Z",
            "message": {"role": "user", "content": "lantern zero check"}
        });
        fs::write(&c_path, format!("{line}\n")).unwrap();

        let mut settings = restricted_settings(&home, "claude", None);
        fs::write(
            &settings.serve.exclude_file,
            format!("[[terms]]\nhide = \"messages\"\nwords = [\"{SECRET_WORD}\"]\n"),
        )
        .unwrap();
        settings.serve.sources = vec!["claude".into(), "t3code".into()];
        settings.sources.insert("t3code".into(), Source { enabled: true, ..Source::default() });

        let ans = serve::answer(
            &search(true),
            &settings,
            &Options { allow_caller_roots: false, allow_caller_rules: false },
            home.env(),
        );
        let txt = serde_json::to_string(&ans).unwrap();
        assert!(!txt.contains(SECRET_WORD), "search leaked in {case}: {txt}");
        let val = serde_json::to_value(&ans).unwrap();
        assert!(
            val["search"]["conversations"]
                .as_array()
                .is_some_and(|a| a.iter().any(|r| r["ref"].as_str() == Some("claude:c-zero"))),
            "claude:c-zero should stay visible in search ({case}): {val}"
        );

        let show_req = json!({"version": 1, "show": {"ref": "claude:c-zero"}}).to_string().into_bytes();
        let show_ans = serve::answer(
            &show_req,
            &settings,
            &Options { allow_caller_roots: false, allow_caller_rules: false },
            home.env(),
        );
        let show_txt = serde_json::to_string(&show_ans).unwrap();
        assert!(!show_txt.contains(SECRET_WORD), "show leaked in {case}: {show_txt}");
        let show_val = serde_json::to_value(&show_ans).unwrap();
        assert_eq!(show_val["show"]["ref"].as_str(), Some("claude:c-zero"), "show ({case}): {show_val}");
    }
}

#[test]
fn same_t3_thread_id_in_two_databases_keeps_both_copies() {
    let home = Home::new();
    let open_str = home.path("open").display().to_string();
    let make_db = |root_rel: &str, text: &str| {
        let root = home.path(root_rel);
        let db_path = root.join("userdata/statev2.sqlite");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "create table projection_projects(project_id text primary key, workspace_root text);
             create table orchestration_v2_projection_threads(
                 thread_id text primary key, project_id text, title text,
                 archived_at text, deleted_at text, payload_json text);
             create table orchestration_v2_projection_messages(
                 message_id text primary key, thread_id text, role text, created_at text, payload_json text);
             create table orchestration_v2_projection_provider_threads(
                 provider_thread_id text primary key, thread_id text, driver text, payload_json text);",
        )
        .unwrap();
        db.execute("insert into projection_projects values ('p1', ?1)", [&open_str]).unwrap();
        db.execute("insert into orchestration_v2_projection_threads values ('t0', 'p1', ?1, null, null, '{}')", [text])
            .unwrap();
        let msg = json!({"text": format!("lantern {text}")}).to_string();
        db.execute(
            "insert into orchestration_v2_projection_messages values ('m1', 't0', 'user', '2030-01-02T10:00:00Z', ?1)",
            [&msg],
        )
        .unwrap();
        root
    };
    let root_a = make_db(".t3", "first");
    let root_b = make_db("t3_second", "second");

    let mut settings = restricted_settings(&home, "t3code", None);
    settings.serve.sources = vec!["t3code".into()];
    settings.sources.insert(
        "t3code".into(),
        Source {
            enabled: true,
            roots: vec![root_a.display().to_string(), root_b.display().to_string()],
            ..Source::default()
        },
    );

    let ans = serve::answer(
        &search(true),
        &settings,
        &Options { allow_caller_roots: false, allow_caller_rules: false },
        home.env(),
    );
    let val = serde_json::to_value(&ans).unwrap();
    let convs = val["search"]["conversations"].as_array().expect("search conversations");
    assert_eq!(convs.len(), 2, "expected both copies of t0: {val}");
    let titles: BTreeSet<&str> = convs.iter().filter_map(|c| c["title"].as_str()).collect();
    assert_eq!(titles, BTreeSet::from(["first", "second"]), "must keep both copies, not duplicate first: {val}");
    let refs: BTreeSet<&str> = convs.iter().filter_map(|c| c["ref"].as_str()).collect();
    assert_eq!(refs.len(), 2, "expected two distinct disambiguated refs: {val}");
}

#[test]
fn hide_messages_with_driven_session_own_title_stays_listed_and_withholds_title() {
    for has_thread_msg in [true, false] {
        let home = Home::new();
        let open_str = home.path("open").display().to_string();
        let t3_path = home.path(".t3/userdata/statev2.sqlite");
        fs::create_dir_all(t3_path.parent().unwrap()).unwrap();
        {
            let db = Connection::open(&t3_path).unwrap();
            db.execute_batch(
                "create table projection_projects(project_id text primary key, workspace_root text);
                 create table orchestration_v2_projection_threads(
                     thread_id text primary key, project_id text, title text,
                     archived_at text, deleted_at text, payload_json text);
                 create table orchestration_v2_projection_messages(
                     message_id text primary key, thread_id text, role text, created_at text, payload_json text);
                 create table orchestration_v2_projection_provider_threads(
                     provider_thread_id text primary key, thread_id text, driver text, payload_json text);",
            )
            .unwrap();
            db.execute("insert into projection_projects values ('p1', ?1)", [&open_str]).unwrap();
            db.execute(
                "insert into orchestration_v2_projection_threads values ('t-drv', 'p1', ?1, null, null, '{}')",
                [format!("driver {SECRET_WORD}")],
            )
            .unwrap();
            if has_thread_msg {
                db.execute(
                    "insert into orchestration_v2_projection_messages values ('m1', 't-drv', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"lantern in thread\"}')",
                    [],
                )
                .unwrap();
            }
            let link_payload = json!({"nativeThreadRef": {"nativeId": "c-named"}}).to_string();
            db.execute(
                "insert into orchestration_v2_projection_provider_threads values ('pt1', 't-drv', 'claudeAgent', ?1)",
                [&link_payload],
            )
            .unwrap();
        }
        let c_path = home.path(".claude/projects/p1/c-named.jsonl");
        fs::create_dir_all(c_path.parent().unwrap()).unwrap();
        let l1 = json!({"type": "custom-title", "sessionId": "c-named", "customTitle": "named cart"});
        let l2 = json!({
            "type": "user",
            "sessionId": "c-named",
            "cwd": open_str,
            "timestamp": "2030-01-02T10:00:00Z",
            "message": {"role": "user", "content": "lantern session body"}
        });
        fs::write(&c_path, format!("{l1}\n{l2}\n")).unwrap();

        let mut settings = restricted_settings(&home, "claude", None);
        fs::write(
            &settings.serve.exclude_file,
            format!("[[terms]]\nhide = \"messages\"\nwords = [\"{SECRET_WORD}\"]\n"),
        )
        .unwrap();
        settings.serve.sources = vec!["claude".into(), "t3code".into()];
        settings.sources.insert("t3code".into(), Source { enabled: true, ..Source::default() });

        let ans = serve::answer(
            &search(true),
            &settings,
            &Options { allow_caller_roots: false, allow_caller_rules: false },
            home.env(),
        );
        let txt = serde_json::to_string(&ans).unwrap();
        assert!(!txt.contains(SECRET_WORD), "search leaked secret (has_msg={has_thread_msg}): {txt}");
        let val = serde_json::to_value(&ans).unwrap();
        let convs = val["search"]["conversations"].as_array().expect("search conversations");
        assert_eq!(convs.len(), 1, "driven session must stay listed (has_msg={has_thread_msg}): {val}");
        assert_ne!(
            convs[0]["title"].as_str(),
            Some("named cart"),
            "search must withhold own title when link title matched rule (has_msg={has_thread_msg}): {val}"
        );

        let show_req = json!({"version": 1, "show": {"ref": "claude:c-named"}}).to_string().into_bytes();
        let show_ans = serve::answer(
            &show_req,
            &settings,
            &Options { allow_caller_roots: false, allow_caller_rules: false },
            home.env(),
        );
        let show_txt = serde_json::to_string(&show_ans).unwrap();
        assert!(!show_txt.contains(SECRET_WORD), "show leaked secret (has_msg={has_thread_msg}): {show_txt}");
        let show_val = serde_json::to_value(&show_ans).unwrap();
        assert_eq!(show_val["show"]["ref"].as_str(), Some("claude:c-named"));
        assert_ne!(
            show_val["show"]["title"].as_str(),
            Some("named cart"),
            "show must withhold own title when link title matched rule (has_msg={has_thread_msg}): {show_val}"
        );
    }
}

#[test]
fn unindexed_table_hiding_one_thread_does_not_drop_other_forked_families() {
    let home = Home::new();
    let open_str = home.path("open").display().to_string();
    let t3_path = home.path(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(t3_path.parent().unwrap()).unwrap();
    {
        let db = Connection::open(&t3_path).unwrap();
        db.execute_batch(
            "create table projection_projects(project_id text primary key, workspace_root text);
             create table orchestration_v2_projection_threads(
                 thread_id text primary key, project_id text, title text,
                 archived_at text, deleted_at text, payload_json text);
             create table orchestration_v2_projection_messages(
                 message_id text primary key, thread_id text, role text, created_at text, payload_json text);
             create table orchestration_v2_projection_provider_threads(
                 provider_thread_id text primary key, thread_id text, driver text, payload_json text);
             create table dual_events(thread_id text, stream_id text, note text);",
        )
        .unwrap();
        db.execute("insert into projection_projects values ('p1', ?1)", [&open_str]).unwrap();
        let fork_payload = json!({"forkedFrom": {"threadId": "root"}}).to_string();
        for (tid, title, payload) in [("root", "Root", "{}"), ("f1", "Fork 1", &fork_payload), ("t1", "Hidden", "{}")] {
            db.execute(
                "insert into orchestration_v2_projection_threads values (?1, 'p1', ?2, null, null, ?3)",
                [tid, title, payload],
            )
            .unwrap();
            let msg = json!({"text": format!("lantern in {tid}")}).to_string();
            db.execute(
                "insert into orchestration_v2_projection_messages values (?1, ?2, 'user', '2030-01-02T10:00:00Z', ?3)",
                [format!("m-{tid}"), tid.to_owned(), msg],
            )
            .unwrap();
        }
        db.execute("insert into dual_events values ('t1', null, ?1)", [SECRET_WORD]).unwrap();
    }

    let mut settings = restricted_settings(&home, "t3code", None);
    settings.serve.sources = vec!["t3code".into()];
    let got = home.found(&settings);
    assert!(got.contains("t3code:root"), "visible root disappeared: {got:?}");
    assert!(got.contains("t3code:f1"), "visible fork disappeared: {got:?}");
    assert!(!got.contains("t3code:t1"), "hidden t1 leaked: {got:?}");
}

#[test]
fn t3code_same_row_hides_both_main_table_extra_id_and_large_allowed_stays_visible() {
    let home = Home::new();
    let open_str = home.path("open").display().to_string();
    let db_path = home.path(".t3/userdata/statev2.sqlite");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let mut db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, stream_id TEXT, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);
         CREATE TABLE dual_events (thread_id TEXT, stream_id TEXT, note TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_str]).unwrap();
    let tx = db.transaction().unwrap();
    for (tid, stream_id, title) in [
        ("t1", None, "One"),
        ("t2", None, "Two"),
        ("t3", None, "Three"),
        ("t_carrier", Some("t3"), SECRET_WORD),
        ("allowed_root", None, "Allowed"),
    ] {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (?1, ?2, 'p1', ?3, null, null, '{}')",
            rusqlite::params![tid, stream_id, title],
        )
        .unwrap();
        if tid != "t_carrier" {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES (?1, ?2, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern msg\"}')",
                [format!("m-{tid}"), tid.to_owned()],
            )
            .unwrap();
        }
    }
    for i in 1..40usize {
        let tid = format!("allow-fork-{i:02}");
        let payload = json!({"forkedFrom": {"threadId": "allowed_root"}}).to_string();
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (?1, null, 'p1', 'Fork', null, null, ?2)",
            [&tid, &payload],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES (?1, ?2, 'user', '2030-01-02T10:01:00Z', '{\"text\":\"fork work\"}')",
            [format!("mf-{i}"), tid],
        )
        .unwrap();
    }
    tx.execute("INSERT INTO dual_events VALUES ('t1', 't2', ?1)", [SECRET_WORD]).unwrap();
    tx.execute("INSERT INTO dual_events VALUES ('allowed_root', 'allowed_root', 'clean note')", []).unwrap();
    tx.commit().unwrap();
    drop(db);

    let mut settings = restricted_settings(&home, "t3code", None);
    settings.serve.sources = vec!["t3code".into()];
    let got = home.found(&settings);
    assert!(!got.contains("t3code:t1"), "same-row dual_events leaked t1: {got:?}");
    assert!(!got.contains("t3code:t2"), "same-row dual_events leaked t2: {got:?}");
    assert!(!got.contains("t3code:t3"), "main-table extra stream_id leaked t3: {got:?}");
    assert!(got.contains("t3code:allowed_root"), "large allowed family disappeared: {got:?}");
}
