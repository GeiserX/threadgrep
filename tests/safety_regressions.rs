//! Failing regression tests for safety findings in `threadgrep serve`.
//! Each test is marked `#[ignore]` with its reason until the fix lands.
//! All names and conversations are invented.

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

/// Finding 1 (High): A blocked name nested in four levels of escapes
/// (HTML entity -> URL -> JSON \u -> JSON backslash-doubling) bypasses
/// `Exclusions` because `unescaped()` in `src/exclude.rs` does not unescape
/// `\\` -> `\`, leaving a stray backslash before `%` that breaks HTML entity
/// decoding on the next round.
#[test]
#[ignore = "Finding 1 (High): unescaped() leaves stray backslash on \\\\uXXXX, breaking nested HTML+URL+JSONx2"]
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

/// Finding 1b (High, same root cause): `unescaped()` does not handle `\\` or `\/`.
/// A JSON-escaped `\\n` (`J\\u0075\\niper Bay`) loses the `n` when `\n` is turned into a space,
/// and `juniper\/bay` bypasses a regex pattern `juniper/bay`.
#[test]
#[ignore = "Finding 1 (High): unescaped() does not handle \\\\ or \\/, eating letters and bypassing regex patterns"]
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

/// Finding 2 (High): HTML5 named punctuation entities (`&num;`, `&semi;`, `&percnt;`, `&bsol;`)
/// are mapped to `' '` by `entity()` in `src/exclude.rs:133-150`, breaking nested escapes like
/// `J&percnt;75niper Bay` or `J&amp;&num;117&semi;niper Bay`.
#[test]
#[ignore = "Finding 2 (High): entity() maps &percnt;/&num;/&semi;/&bsol; to space, bypassing nested escapes"]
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

/// Finding 3 (Medium): Over-hiding in strictest mode (`--strict --hide-parents --no-subagents`).
/// A visible parent conversation whose subagent spawns a nested subagent (all in allowed folder,
/// no excluded words) is wrongly hidden because `Gate::barred` promotes children of `mild`
/// (subagent refused only by `--no-subagents`) into `todo`, and `--hide-parents` then walks
/// `parents` all the way back up to the visible root.
#[test]
#[ignore = "Finding 3 (Medium): nested subagent under --no-subagents --hide-parents wrongly hides visible parent"]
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

/// Finding 4 (Low): `Facts::open` (`src/facts.rs:126-128`) checks `mode & 0o022 == 0`
/// (write bits only) instead of `mode & 0o077 == 0`, so a world-readable (`0o644`)
/// cache file or (`0o755`) cache directory is still accepted and used, contradicting
/// `docs/security.md` ("If another account owns them or can read them ... it is ignored").
#[test]
#[ignore = "Finding 4 (Low): facts.rs is_own() checks 0o022 instead of 0o077, accepting world-readable cache"]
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

/// Finding 5 (Medium): In folder-only mode (`--only-under`, not guarded), `search` returns
/// a conversation with a damaged line (per `docs/security.md`: "With an exclusion list or in
/// strict mode, the whole conversation is hidden instead"), but `show` on that exact `ref`
/// refuses it with `not_found` because `Engine::show` runs `Gate::survey` for any restricted
/// policy and `Gate::survey` sets `r.left = Left::Nothing` on `missed.unit`, closing the
/// conversation in `Families::new`.
#[test]
#[ignore = "Finding 5 (Medium): in --only-under mode, search returns damaged-line conversation but show refuses it"]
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

/// Finding 6 (High): HTML entities without a trailing semicolon (`&#117`, `&#x75`,
/// `&nbsp`, `&uacute`, `&amp#117;`) are ignored by `entity_end()` in `src/squeeze.rs:123-126`
/// because it requires `rest[end] == b';'`. A blocked name written with semicolon-less HTML
/// entities leaks through in strictest mode.
#[test]
#[ignore = "Finding 6 (High): entity_end() requires trailing semicolon, missing HTML5 semicolon-less entities"]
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

/// Finding 7 (Low): When a Pi (or Qwen) fork has a deleted origin in non-strict mode
/// with `--exclude-file`, `Gate::check` (`src/gate.rs:551-558`) scans every file of that
/// tool because `Pi` and `Qwen` do not implement `id_in_name()` or `owners()`. If any
/// unrelated file of that tool has a damaged line, `is_clear()` returns false and wrongly
/// hides the visible fork.
#[test]
#[ignore = "Finding 7 (Low): unrelated damaged Pi file hides visible Pi fork with deleted origin"]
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

/// Finding 8 (High):
/// When `--hide-parents` is the ONLY rule set, `Serve::is_restricted()` in `src/config.rs`
/// returned false, so `Engine::show` skipped `Gate` and leaked a parent conversation whose
/// subagent was damaged even though `search` hid it.
#[test]
#[ignore = "Finding 8 (High): --hide-parents alone skipped Gate in show"]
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
