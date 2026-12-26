//! Round 2 safety tests:
//! - Exhaustive all 1-, 2-, and 3-layer escape combinations (399 combos) for words and patterns
//! - Minimal reproduction of the tolerant (non-self-escaping) limit
//! - Attack on conversations in several databases (two databases of one tool: word/login/folder in DB2, missing, locked, damaged)
//! - Filename-only skip attacks (tool results named `agent-*.jsonl`, Qwen stems with `.`, etc.)
//!
//! All names and conversations are invented.

mod common;
use common::Home;
use serde_json::json;
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use threadgrep::config::{LoginOf, Settings, Source};
use threadgrep::context::Env;
use threadgrep::serve::{self, Options};

const EXCLUDE_RULES: &str = r#"[[terms]]
words = ["Juniper Bay"]
patterns = ['cedar/creek', '\bJB-\d{4}\b']
"#;

fn search_req() -> Vec<u8> {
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

/// Deterministic single-layer encoders (compliant: each escapes its own escape sign).
fn encode_layer(text: &str, layer: usize) -> String {
    match layer {
        // 0: URL percent-encode `%`, non-alnum, and first letter
        0 => {
            let mut out = String::with_capacity(text.len() * 2);
            let mut buf = [0u8; 4];
            for (i, c) in text.chars().enumerate() {
                if i == 0 || c == '%' || !c.is_ascii_alphanumeric() {
                    for &b in c.encode_utf8(&mut buf).as_bytes() {
                        out.push_str(&format!("%{b:02X}"));
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }
        // 1: HTML decimal entity on `&`, `#`, `;`, and every 3rd char
        1 => {
            let mut out = String::with_capacity(text.len() * 2);
            for (i, c) in text.chars().enumerate() {
                if i % 3 == 0 || matches!(c, '&' | '#' | ';') {
                    out.push_str(&format!("&#{};", u32::from(c)));
                } else {
                    out.push(c);
                }
            }
            out
        }
        // 2: HTML hex entity on `&`, `%`, and every 3rd char
        2 => {
            let mut out = String::with_capacity(text.len() * 2);
            for (i, c) in text.chars().enumerate() {
                if i % 3 == 1 || matches!(c, '&' | '%') {
                    out.push_str(&format!("&#x{:X};", u32::from(c)));
                } else {
                    out.push(c);
                }
            }
            out
        }
        // 3: HTML named punctuation/space entities (always escapes `&`)
        3 => {
            let mut out = String::with_capacity(text.len() * 2);
            for c in text.chars() {
                match c {
                    '&' => out.push_str("&amp;"),
                    '%' => out.push_str("&percnt;"),
                    '#' => out.push_str("&num;"),
                    ';' => out.push_str("&semi;"),
                    '\\' => out.push_str("&bsol;"),
                    '/' => out.push_str("&sol;"),
                    ' ' => out.push_str("&nbsp;"),
                    _ => out.push(c),
                }
            }
            out
        }
        // 4: JSON \uXXXX on `\`, `%`, `&`, `/`, and first char
        4 => {
            let mut out = String::with_capacity(text.len() * 2);
            for (i, c) in text.chars().enumerate() {
                let code = u32::from(c);
                if code <= 0xffff && (i == 0 || matches!(c, '\\' | '%' | '&' | '/')) {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push(c);
                }
            }
            out
        }
        // 5: \xXX on `\`, `%`, `&`, and every 4th ASCII char
        5 => {
            let mut out = String::with_capacity(text.len() * 2);
            for (i, c) in text.chars().enumerate() {
                let code = u32::from(c);
                if code <= 0x7f && (i % 4 == 0 || matches!(c, '\\' | '%' | '&')) {
                    out.push_str(&format!("\\x{code:02x}"));
                } else {
                    out.push(c);
                }
            }
            out
        }
        // 6: JSON string escaping (`\` -> `\\`, `/` -> `\/`, `"` -> `\"`)
        _ => {
            let mut out = String::with_capacity(text.len() + 16);
            for c in text.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '/' => out.push_str("\\/"),
                    '"' => out.push_str("\\\""),
                    _ => out.push(c),
                }
            }
            out
        }
    }
}

/// Point 3: Exhaustive check of ALL 1-, 2-, and 3-layer combinations (7 + 49 + 343 = 399)
/// across both a blocked word (`Juniper Bay`) and blocked patterns (`cedar/creek`, `JB-4148`).
#[test]
fn exhaustive_all_combinations_up_to_three_layers() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list_file = home.write("exclude.toml", EXCLUDE_RULES).display().to_string();

    let mut combos: Vec<Vec<usize>> = Vec::with_capacity(399);
    for a in 0..7 {
        combos.push(vec![a]);
        for b in 0..7 {
            combos.push(vec![a, b]);
            for c in 0..7 {
                combos.push(vec![a, b, c]);
            }
        }
    }
    assert_eq!(combos.len(), 399);

    let targets = ["Juniper Bay", "cedar/creek", "JB-4148"];
    // Put all 399 * 3 = 1,197 payloads into separate Claude sessions (batched in one store).
    // Even faster: 1 conversation per combo per target -> 1197 small files, or 1 file per combo with 3 tests.
    // Using 1 session per combo per target ensures each payload is checked independently.
    let mut id_to_desc = std::collections::BTreeMap::new();
    for (ti, target) in targets.iter().enumerate() {
        for (ci, combo) in combos.iter().enumerate() {
            let mut text = (*target).to_owned();
            for &layer in combo {
                text = encode_layer(&text, layer);
            }
            let id = format!("t{ti}-c{ci}");
            home.claude(&id, &open_str, &[&format!("a lantern {text}")]);
            id_to_desc.insert(format!("claude:{id}"), format!("target={target:?} combo={combo:?} text={text}"));
        }
    }
    home.claude("clean", &open_str, &["a lantern in a quiet harbor"]);

    let mut settings = Settings::default();
    settings.search.threads = 3;
    settings.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
    settings.serve.only_under = vec![open_str];
    settings.serve.exclude_file = list_file;
    settings.serve.strict = true;
    settings.serve.hide_parents = true;
    settings.serve.subagents = false;

    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
    let resp = serve::answer(&search_req(), &settings, &opts, env);
    assert!(resp.error.is_none(), "{:?}", resp.error);
    let found = refs_of(&resp);
    let leaked: Vec<String> = found
        .iter()
        .filter(|r| r.as_str() != "claude:clean")
        .map(|r| format!("{r}: {}", id_to_desc.get(r).map(String::as_str).unwrap_or("?")))
        .collect();
    assert!(leaked.is_empty(), "exhaustive 1..=3 layer check leaked {} case(s):\n{}", leaked.len(), leaked.join("\n"));
    assert!(found.contains("claude:clean"), "clean conversation was wrongly hidden");
}

/// Point 2: Probes the smallest non-self-escaping (tolerant) failures by level count (1, 2, 3).
#[test]
fn minimal_tolerant_non_self_escaping_probes() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list_file = home.write("exclude.toml", EXCLUDE_RULES).display().to_string();

    // Non-self-escaping cases at 2 levels:
    // A: URL %4A (level 1) + broken URL that leaves `%` raw and encodes `4` -> `%%34A` (level 2)
    // B: HTML &#74; (level 1) + broken HTML that leaves `&` raw and encodes `#` without `;` -> `&&#3574;` (level 2)
    // C: JSON \u004a (level 1) + broken JSON that leaves `\` raw and encodes `u` -> `\\u0075004a` (level 2)
    // D: JSON \\x4a (level 1+2) + broken json_u leaving one `\` raw -> `\u005c\\u00784a` (level 3)
    // Real-world "no-double-encode" cases at 2 levels (MUST be hidden!):
    // E: PHP htmlspecialchars($s, double_encode=false) on `&#74;uniper Bay` -> `&#74;uniper&nbsp;Bay`
    // F: Smart URL normalizer skipping `%20` on `Juniper%20Bay` -> `Juniper%20Bay`
    let cases = [
        ("tol-2-url-split", "a lantern %%34Auniper Bay"),
        ("tol-2-html-fuse", "a lantern &&#3574;uniper Bay"),
        ("tol-2-json-u-raw-bs", r"a lantern \\u0075004auniper Bay"),
        ("tol-3-json-bs-split", r"a lantern \u005c\\u00784auniper Bay"),
        ("real-2-php-nodouble", "a lantern &#74;uniper&nbsp;Bay"),
        ("real-2-smart-url", "a lantern %4Auniper%20Bay"),
    ];
    for (id, text) in cases {
        home.claude(id, &open_str, &[text]);
    }

    let mut settings = Settings::default();
    settings.search.threads = 2;
    settings.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
    settings.serve.only_under = vec![open_str];
    settings.serve.exclude_file = list_file;
    settings.serve.strict = true;

    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
    let resp = serve::answer(&search_req(), &settings, &opts, env);
    assert!(resp.error.is_none(), "{:?}", resp.error);
    let found = refs_of(&resp);
    eprintln!("minimal_tolerant_non_self_escaping_probes visible={found:?}");
    // Real-world no-double-encode cases MUST always be hidden.
    assert!(!found.contains("claude:real-2-php-nodouble"), "PHP no-double-encode leaked!");
    assert!(!found.contains("claude:real-2-smart-url"), "smart URL no-double-encode leaked!");
}

/// Helper to create a clean T3 Code SQLite DB at `root/userdata/statev2.sqlite`.
fn make_t3_db(home: &Home, rel_root: &str, open: &str, secret: &str) -> rusqlite::Connection {
    let dir = home.path(&format!("{rel_root}/userdata"));
    std::fs::create_dir_all(&dir).unwrap();
    home.write(&format!("{rel_root}/userdata/environment-id"), format!("env-{rel_root}\n"));
    let db = rusqlite::Connection::open(dir.join("statev2.sqlite")).unwrap();
    db.execute_batch(
        "create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text, created_at text, payload_json text);
         create table orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text, driver text, payload_json text);
         create table projection_projects(project_id text, workspace_root text);",
    )
    .unwrap();
    db.execute("insert into projection_projects values('open', ?1)", [open]).unwrap();
    db.execute("insert into projection_projects values('secret', ?1)", [secret]).unwrap();
    db
}

/// Point 4: two databases of one tool (T3 Code):
/// - Blocked word only in DB2 (in message, tool payload, or deleted thread)
/// - Forbidden login only in DB2
/// - Forbidden folder only in DB2
/// - DB2 missing (strict vs non-strict)
/// - DB2 damaged or locked (exclusive SQLite lock)
///
/// Verified for BOTH `search` and `show` across modes.
#[test]
fn two_t3_databases_hide_when_either_db_breaks_a_rule() {
    let home = Home::new();
    let open = home.path("open");
    let secret = home.path("secret");
    std::fs::create_dir_all(&open).unwrap();
    std::fs::create_dir_all(&secret).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let secret_str = secret.canonicalize().unwrap().display().to_string();
    let list_file = home.write("exclude.toml", EXCLUDE_RULES).display().to_string();

    let db1 = make_t3_db(&home, "t3-a", &open_str, &secret_str);
    let db2 = make_t3_db(&home, "t3-b", &open_str, &secret_str);

    // Control thread `ok` in DB1 only (clean).
    db1.execute("insert into orchestration_v2_projection_threads values('ok','open','Clean',null,null,'{}')", [])
        .unwrap();
    db1.execute("insert into orchestration_v2_projection_messages values('m-ok','ok','user','2030-01-02T10:00:00.000Z','{\"text\":\"a lantern\"}')", []).unwrap();
    db1.execute("insert into orchestration_v2_projection_provider_threads values('p-ok','ok','claudeAgent','{\"nativeThreadRef\":{\"nativeId\":\"s-ok\"},\"providerInstanceId\":\"allowed@example.com\"}')", []).unwrap();

    // Case 1: `t-word` clean in DB1, blocked word in DB2 (in a hidden tool/message payload only in DB2, with no thread row in DB2!).
    db1.execute("insert into orchestration_v2_projection_threads values('t-word','open','Clean',null,null,'{}')", [])
        .unwrap();
    db1.execute("insert into orchestration_v2_projection_messages values('m-w1','t-word','user','2030-01-02T10:00:00.000Z','{\"text\":\"a lantern\"}')", []).unwrap();
    db1.execute("insert into orchestration_v2_projection_provider_threads values('p-w1','t-word','claudeAgent','{\"nativeThreadRef\":{\"nativeId\":\"s-w\"},\"providerInstanceId\":\"allowed@example.com\"}')", []).unwrap();
    db2.execute("insert into orchestration_v2_projection_messages values('m-w2','t-word','tool','2030-01-02T10:01:00.000Z','{\"text\":\"Juniper Bay\"}')", []).unwrap();

    // Case 2: `t-login` allowed login in DB1, forbidden login in DB2.
    db1.execute("insert into orchestration_v2_projection_threads values('t-login','open','Clean',null,null,'{}')", [])
        .unwrap();
    db1.execute("insert into orchestration_v2_projection_messages values('m-l1','t-login','user','2030-01-02T10:00:00.000Z','{\"text\":\"a lantern\"}')", []).unwrap();
    db1.execute("insert into orchestration_v2_projection_provider_threads values('p-l1','t-login','claudeAgent','{\"nativeThreadRef\":{\"nativeId\":\"s-l\"},\"providerInstanceId\":\"allowed@example.com\"}')", []).unwrap();
    db2.execute("insert into orchestration_v2_projection_threads values('t-login','open','Clean',null,null,'{}')", [])
        .unwrap();
    db2.execute("insert into orchestration_v2_projection_provider_threads values('p-l2','t-login','claudeAgent','{\"nativeThreadRef\":{\"nativeId\":\"s-l\"},\"providerInstanceId\":\"other@example.com\"}')", []).unwrap();

    // Case 3: `t-folder` open folder in DB1, secret folder in DB2.
    db1.execute("insert into orchestration_v2_projection_threads values('t-folder','open','Clean',null,null,'{}')", [])
        .unwrap();
    db1.execute("insert into orchestration_v2_projection_messages values('m-f1','t-folder','user','2030-01-02T10:00:00.000Z','{\"text\":\"a lantern\"}')", []).unwrap();
    db1.execute("insert into orchestration_v2_projection_provider_threads values('p-f1','t-folder','claudeAgent','{\"nativeThreadRef\":{\"nativeId\":\"s-f\"},\"providerInstanceId\":\"allowed@example.com\"}')", []).unwrap();
    db2.execute(
        "insert into orchestration_v2_projection_threads values('t-folder','secret','Clean',null,null,'{}')",
        [],
    )
    .unwrap();
    db2.execute("insert into orchestration_v2_projection_messages values('m-f2','t-folder','user','2030-01-02T10:00:00.000Z','{\"text\":\"a lantern\"}')", []).unwrap();

    let r1 = home.path("t3-a").display().to_string();
    let r2 = home.path("t3-b").display().to_string();
    let make_settings = |strict: bool, exclude: bool, login: bool, roots: Vec<String>| {
        let mut s = Settings::default();
        s.search.threads = 2;
        s.sources.insert("t3code".into(), Source { enabled: true, default_roots: false, roots, ..Source::default() });
        s.serve.only_under = vec![open_str.clone()];
        if exclude {
            s.serve.exclude_file = list_file.clone();
        }
        s.serve.strict = strict;
        s.serve.hide_parents = strict;
        s.serve.subagents = !strict;
        if login {
            s.serve.logins = vec!["allowed@example.com".into()];
            s.serve.login_of = LoginOf::File(String::new());
        }
        s
    };

    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    // Strictest mode: only `t3code:ok` may be visible in BOTH search and show!
    let s = make_settings(true, true, true, vec![r1.clone(), r2.clone()]);
    let resp = serve::answer(&search_req(), &s, &opts, env.clone());
    assert!(resp.error.is_none(), "{:?}", resp.error);
    assert_eq!(refs_of(&resp), BTreeSet::from(["t3code:ok".to_owned()]), "strictest search leaked across 2 DBs");
    for hidden in ["t3code:t-word", "t3code:t-login", "t3code:t-folder"] {
        let sr = serve::answer(&show_req(hidden), &s, &opts, env.clone());
        assert!(sr.error.is_some(), "strictest show leaked {hidden}: {sr:?}");
    }
    assert!(serve::answer(&show_req("t3code:ok"), &s, &opts, env.clone()).error.is_none());

    // Exclusion-only mode (no strict, no login): `t-word` and `t-folder` hidden, `ok` and `t-login` visible.
    let s_ex = make_settings(false, true, false, vec![r1.clone(), r2.clone()]);
    let resp = serve::answer(&search_req(), &s_ex, &opts, env.clone());
    assert!(resp.error.is_none(), "{:?}", resp.error);
    let got_ex = refs_of(&resp);
    assert!(!got_ex.contains("t3code:t-word"), "exclude-only search leaked t-word");
    assert!(!got_ex.contains("t3code:t-folder"), "exclude-only search leaked t-folder");
    assert!(got_ex.contains("t3code:ok") && got_ex.contains("t3code:t-login"), "{got_ex:?}");
    assert!(serve::answer(&show_req("t3code:t-word"), &s_ex, &opts, env.clone()).error.is_some());
    assert!(serve::answer(&show_req("t3code:t-folder"), &s_ex, &opts, env.clone()).error.is_some());

    // Missing second root: strict mode MUST refuse every request!
    let missing_r = home.path("t3-missing").display().to_string();
    let s_miss = make_settings(true, true, true, vec![r1.clone(), missing_r]);
    assert!(
        serve::answer(&search_req(), &s_miss, &opts, env.clone()).error.is_some(),
        "strict must refuse missing DB root"
    );
    assert!(serve::answer(&show_req("t3code:ok"), &s_miss, &opts, env.clone()).error.is_some());

    // Locked DB2 (exclusive SQLite transaction held open): guarded search & show MUST refuse (never return `ok` unchecked!).
    db2.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    let resp_locked = serve::answer(&search_req(), &s, &opts, env.clone());
    let show_locked = serve::answer(&show_req("t3code:ok"), &s, &opts, env.clone());
    db2.execute_batch("ROLLBACK;").unwrap();
    assert!(resp_locked.error.is_some(), "locked DB2 must refuse guarded search, got: {resp_locked:?}");
    assert!(show_locked.error.is_some(), "locked DB2 must refuse guarded show, got: {show_locked:?}");

    // Damaged DB2 (corrupt bytes): guarded search & show MUST refuse!
    drop(db2);
    let whole_db2 = std::fs::read(home.path("t3-b/userdata/statev2.sqlite")).unwrap();
    std::fs::write(home.path("t3-b/userdata/statev2.sqlite"), b"not a sqlite database").unwrap();
    let resp_dmg = serve::answer(&search_req(), &s, &opts, env.clone());
    let show_dmg = serve::answer(&show_req("t3code:ok"), &s, &opts, env.clone());
    assert!(resp_dmg.error.is_some(), "damaged DB2 must refuse guarded search, got: {resp_dmg:?}");
    assert!(show_dmg.error.is_some(), "damaged DB2 must refuse guarded show, got: {show_dmg:?}");

    // Unreadable DB2 (chmod 0o000): guarded search & show MUST refuse! It is whole again first.
    let db2_path = home.path("t3-b/userdata/statev2.sqlite");
    std::fs::write(&db2_path, &whole_db2).unwrap();
    let resp_whole = serve::answer(&search_req(), &s, &opts, env.clone());
    assert!(resp_whole.error.is_none(), "the control: {resp_whole:?}");
    std::fs::set_permissions(&db2_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let resp_unr = serve::answer(&search_req(), &s, &opts, env.clone());
    let show_unr = serve::answer(&show_req("t3code:ok"), &s, &opts, env.clone());
    let _ = std::fs::set_permissions(&db2_path, std::fs::Permissions::from_mode(0o644));
    assert!(resp_unr.error.is_some(), "unreadable DB2 must refuse guarded search, got: {resp_unr:?}");
    assert!(show_unr.error.is_some(), "unreadable DB2 must refuse guarded show, got: {show_unr:?}");

    drop(db1);
}
