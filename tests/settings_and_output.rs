//! How settings from different places work together, and what searches print with them.

mod common;

use common::Home;
use std::os::unix::fs::PermissionsExt;

fn fake_ssh(home: &Home, dump: &std::path::Path) -> std::path::PathBuf {
    let script = home.write(
        "fake-ssh.sh",
        format!(
            "#!/bin/sh\ncat > '{}'\nprintf '{{\"version\":1,\"tool\":\"threadgrep 0.2.0\",\"search\":{{\"conversations\":[],\"searched\":{{\"conversations\":0,\"messages\":0,\"sources\":[],\"incomplete\":false,\"outside_folder\":0,\"unknown_folder\":0,\"warnings\":[]}}}}}}\\n'\n",
            dump.display()
        ),
    );
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[test]
fn local_and_all_hosts_override_the_hosts_of_a_saved_search() {
    let home = Home::new();
    home.claude("local1", "/work/shop", &["lantern local"]);
    let dump = home.path("ssh-called.json");
    let ssh = fake_ssh(&home, &dump);
    home.config(&format!(
        "[ssh]\nprogram = \"{}\"\n\
         [[hosts]]\nname = \"away\"\n\
         [searches.box]\nhosts = [\"away\"]\nqueries = [\"lantern\"]\n",
        ssh.display()
    ));

    // `--saved box --local` must search local only and NEVER invoke ssh.
    let v = home.json(&["--saved", "box", "--local"]);
    assert!(!dump.exists(), "ssh was invoked despite --local");
    let refs: Vec<&str> = v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:local1"]);

    // `--saved box --all-hosts` must include this computer as well as `away`.
    let v_all = home.json(&["--saved", "box", "--all-hosts"]);
    let hosts: Vec<&str> = v_all["hosts"].as_array().unwrap().iter().map(|h| h["host"].as_str().unwrap()).collect();
    assert!(hosts.contains(&"this computer") && hosts.contains(&"away"), "{hosts:?}");
}

#[test]
fn an_empty_list_in_a_saved_search_clears_the_one_of_the_file_and_a_variable_wins() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern in shop"]);
    home.claude("s2", "/work/other", &["lantern in other"]);
    home.config(
        "[search]\nfolders = [\"shop\"]\n\
         [searches.clear]\nqueries = [\"lantern\"]\nfolders = []\n\
         [searches.shoponly]\nqueries = [\"lantern\"]\nfolders = [\"shop\"]\n",
    );

    // Explicit `folders = []` in saved search clears `[search] folders = ["shop"]`.
    let cleared = home.json(&["--saved", "clear"]);
    let mut refs: Vec<&str> =
        cleared["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    refs.sort();
    assert_eq!(refs, ["claude:s1", "claude:s2"]);

    // Environment variable beats saved search (order: defaults -> file -> profile -> saved -> env -> flags).
    let out =
        home.command(&["--json", "--saved", "shoponly"]).env("THREADGREP_SEARCH_FOLDERS", "other").output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let refs: Vec<&str> = v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:s2"]);
}

#[test]
fn date_sort_uses_the_shown_hits_and_displays_that_date() {
    let home = Home::new();
    // Conversation A: strong 2020 hit + weaker 2030 hit.
    home.write(
        ".claude/projects/p/a.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/shop","timestamp":"2020-01-01T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern lantern lantern"}]}}"#,
            "\n",
            r#"{"type":"assistant","cwd":"/work/shop","timestamp":"2030-06-15T12:00:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"a long note mentioning lantern once among many other words here"}]}}"#,
            "\n"
        ),
    );
    // Conversation B: single 2025 hit.
    home.write(
        ".claude/projects/p/b.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/shop","timestamp":"2025-05-01T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern"}]}}"#,
            "\n"
        ),
    );

    // With search.hits=1 only the stronger 2020 hit is returned, so B (2025) comes first.
    let r1 =
        home.run(&["--sort", "date", "--set", "search.hits=1", "--set", "output.template={ref} {date}", "lantern"]);
    assert_eq!(r1.code, 0, "{r1:?}");
    let lines1: Vec<&str> = r1.out.lines().collect();
    assert_eq!(lines1[0], "claude:b 2025-05-01 10:00 UTC", "{lines1:?}");
    assert_eq!(lines1[1], "claude:a 2020-01-01 10:00 UTC", "{lines1:?}");

    // With search.hits=2 both hits are returned, so A's 2030 hit puts A first for `date`
    // and A's 2020 hit puts A first for `oldest` (and `{date}` matches the ordering date).
    let r2 =
        home.run(&["--sort", "date", "--set", "search.hits=2", "--set", "output.template={ref} {date}", "lantern"]);
    assert_eq!(r2.code, 0, "{r2:?}");
    let lines2: Vec<&str> = r2.out.lines().collect();
    assert_eq!(lines2[0], "claude:a 2030-06-15 12:00 UTC", "{lines2:?}");
    assert_eq!(lines2[1], "claude:b 2025-05-01 10:00 UTC", "{lines2:?}");

    let r_old =
        home.run(&["--sort", "oldest", "--set", "search.hits=2", "--set", "output.template={ref} {date}", "lantern"]);
    assert_eq!(r_old.code, 0, "{r_old:?}");
    let lines_old: Vec<&str> = r_old.out.lines().collect();
    assert_eq!(lines_old[0], "claude:a 2020-01-01 10:00 UTC", "{lines_old:?}");
    assert_eq!(lines_old[1], "claude:b 2025-05-01 10:00 UTC", "{lines_old:?}");
}

#[test]
fn days_and_since_replace_each_other_across_layers_and_conflict_in_one_layer() {
    let home = Home::new();
    home.write(
        ".claude/projects/p/old.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/shop","timestamp":"2020-01-01T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern old"}]}}"#,
            "\n"
        ),
    );
    home.config(
        "[search]\nsince = \"2010-01-01\"\n\
         [searches.now]\nqueries = [\"lantern\"]\ndays = 1\n",
    );

    // Higher-layer `days = 1` must replace file `since = "2010-01-01"` in --set, env, and --saved.
    let via_set = home.json(&["--set", "search.days=1", "lantern"]);
    assert!(via_set["conversations"].as_array().unwrap().is_empty(), "{via_set:#}");

    let via_env = home.command(&["--json", "lantern"]).env("THREADGREP_SEARCH_DAYS", "1").output().unwrap();
    let v_env: serde_json::Value = serde_json::from_slice(&via_env.stdout).unwrap();
    assert!(v_env["conversations"].as_array().unwrap().is_empty(), "{v_env:#}");

    let via_saved = home.json(&["--saved", "now"]);
    assert!(via_saved["conversations"].as_array().unwrap().is_empty(), "{via_saved:#}");

    // Both `days` and `since` in the same layer must fail with exit 2.
    home.config("[search]\ndays = 7\nsince = \"2020-01-01\"\n");
    let both = home.run(&["config", "check"]);
    assert_eq!(both.code, 2, "{both:?}");
}

#[test]
fn template_and_columns_report_failed_hosts_on_stderr() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern"]);
    home.config("[ssh]\nprogram = \"/no/such/ssh-binary\"\n[[hosts]]\nname = \"down\"\n");

    let tmpl = home.run(&["--set", "output.template={ref}", "lantern"]);
    assert_eq!(tmpl.code, 0, "{tmpl:?}");
    assert!(tmpl.out.contains("claude:s1"), "{}", tmpl.out);
    assert!(tmpl.err.contains("NOT SEARCHED: down"), "stderr missing failed host: {tmpl:?}");

    let cols = home.run(&["--set", "output.columns=ref", "lantern"]);
    assert_eq!(cols.code, 0, "{cols:?}");
    assert!(cols.err.contains("NOT SEARCHED: down"), "stderr missing failed host: {cols:?}");

    let only_down = home.run(&["--host", "down", "--set", "output.template={ref}", "lantern"]);
    assert_eq!(only_down.code, 3, "{only_down:?}");
    assert!(only_down.err.contains("NOT SEARCHED: down"), "stderr missing failed host: {only_down:?}");
}

#[test]
fn flags_of_serve_win_over_the_config_and_variables_about_serve_are_accepted() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern"]);
    home.config("[serve]\nmax_seconds = 5\nmax_results = 3\n");
    let ask = serde_json::json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();

    // Flags of `serve` win over the config.
    let (v, code) = home.serve(&["--max-seconds", "10", "--set", "serve.max_results=5"], ask.as_bytes());
    assert_eq!(code, 0, "{v:#}");

    // Local command with THREADGREP_SERVE_MAX_SECONDS=5 stays exit 0 (not exit 2).
    let out = home.command(&["lantern"]).env("THREADGREP_SERVE_MAX_SECONDS", "5").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn config_check_validates_unused_profiles_and_the_hosts_of_saved_searches() {
    let home = Home::new();
    // Invalid unused profile (limit = 0).
    home.config("[profiles.bad.search]\nlimit = 0\n");
    let c1 = home.run(&["config", "check"]);
    assert_eq!(c1.code, 2, "unused bad profile should fail config check: {c1:?}");

    // Invalid unused profile (unknown output column).
    home.config("[profiles.bad.output]\ncolumns = [\"fake\"]\n");
    let c2 = home.run(&["config", "check"]);
    assert_eq!(c2.code, 2, "unused bad column should fail config check: {c2:?}");

    // Unknown host in saved search.
    home.config("[searches.s]\nqueries = [\"x\"]\nhosts = [\"ghost\"]\n");
    let c3 = home.run(&["config", "check"]);
    assert_eq!(c3.code, 2, "unknown saved host should fail config check: {c3:?}");
}

#[test]
fn config_check_validates_the_folders_of_an_unused_saved_search() {
    let home = Home::new();
    for (folder, valid) in [("./shop", false), ("", false), (" shop", false), ("~other/shop", false), ("~/shop", true)]
    {
        home.config(&format!("[searches.pick]\nqueries = ['lantern']\nexclude_folders = ['{folder}']\n"));
        let checked = home.run(&["config", "check"]);
        assert_eq!(checked.code, if valid { 0 } else { 2 }, "{checked:?}");
        if !valid {
            assert!(checked.err.contains("searches.pick.exclude_folders"), "{checked:?}");
        }
    }
}

/// The same number of profiles, once in one long chain and once without a chain. Only the
/// ratio counts, because a busy computer makes both slower.
#[test]
fn a_long_chain_of_profiles_is_checked_in_linear_time() {
    let homes = [Home::new(), Home::new()];
    for (home, is_chain) in homes.iter().zip([true, false]) {
        let mut cfg = String::from("[profiles.p0.search]\nlimit = 10\n");
        for i in 1..1200 {
            cfg.push_str(&format!("[profiles.p{i}]\nextends = \"p{}\"\n", if is_chain { i - 1 } else { 0 }));
        }
        home.config(&cfg);
    }
    let mut best = [std::time::Duration::MAX; 2];
    for _ in 0..3 {
        for (home, best) in homes.iter().zip(&mut best) {
            let start = std::time::Instant::now();
            let check = home.run(&["config", "check"]);
            *best = start.elapsed().min(*best);
            assert_eq!(check.code, 0, "{check:?}");
        }
    }
    let [chain, flat] = best;
    assert!(chain < flat * 5, "a chain of 1200 profiles took {chain:?}, and without a chain {flat:?}");
}

#[test]
fn highlighting_finds_words_beside_unicode_punctuation_and_underscores() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["—mit— and mit_test mit and “go”"]);

    let r1 = home.run(&["--color", "always", "mit"]);
    assert_eq!(r1.code, 0, "{r1:?}");
    assert!(r1.out.contains("—\x1b[1;33mmit\x1b[0m—"), "em-dash boundary missed: {}", r1.out);
    assert!(r1.out.contains("mit_test \x1b[1;33mmit\x1b[0m"), "underscore should be a word char: {}", r1.out);

    let r2 = home.run(&["--color", "always", "go"]);
    assert_eq!(r2.code, 0, "{r2:?}");
    assert!(r2.out.contains("“\x1b[1;33mgo\x1b[0m”"), "smart-quote boundary missed: {}", r2.out);
}

#[test]
fn hints_and_errors_have_no_control_characters() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern"]);

    // Hostile --folder in no-match message.
    let bad_folder = home.run(&["--folder", "nope\n\x1b[31mred", "lantern"]);
    assert_eq!(bad_folder.code, 1, "{bad_folder:?}");
    assert!(!bad_folder.out.contains('\x1b'), "ANSI leaked into no-match output: {:?}", bad_folder.out);

    // Hostile output.columns in error message.
    let bad_col = home.run(&["--set", "output.columns=bad\x1b[31mcol", "lantern"]);
    assert_eq!(bad_col.code, 2, "{bad_col:?}");
    assert!(!bad_col.err.contains('\x1b'), "ANSI leaked into stderr: {:?}", bad_col.err);
}

#[test]
fn completions_name_every_flag_and_the_word_alone_stays_a_search() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["completions bash tutorial"]);

    // `threadgrep completions bash` stays a search, not a subcommand.
    let searched = home.run(&["completions", "bash"]);
    assert_eq!(searched.code, 0, "{searched:?}");
    assert!(searched.out.contains("claude:s1"), "{}", searched.out);

    // `threadgrep config completions <shell>` walks the real command tree.
    let bash = home.run(&["config", "completions", "bash"]);
    assert_eq!(bash.code, 0, "{bash:?}");
    assert!(bash.out.contains("--limit") && bash.out.contains("--force"), "{}", bash.out);

    let fish = home.run(&["config", "completions", "fish"]);
    assert_eq!(fish.code, 0, "{fish:?}");
    assert!(fish.out.contains("-l limit") && fish.out.contains("-l force"), "{}", fish.out);

    // `--format json config list sort` returns JSON just like `--json`.
    let by_format = home.run(&["--format", "json", "config", "list", "sort"]);
    assert_eq!(by_format.code, 0, "{by_format:?}");
    let parsed: serde_json::Value = serde_json::from_str(&by_format.out).expect("expected JSON from --format json");
    assert!(!parsed["settings"].as_array().unwrap().is_empty());
}

#[test]
fn a_date_that_is_not_ascii_is_an_error_and_no_panic() {
    let home = Home::new();
    home.config("[profiles.locale.search]\nsince = \"昨日\"\n");
    let out = home.serve_raw(&[], br#"{"version":1,"search":{"queries":["lantern"]}}"#);
    assert_eq!(out.code, 2, "{out:?}");
    assert!(!out.err.contains("panicked"), "serve panicked: {}", out.err);
    assert!(!out.err.contains("昨日"), "serve leaked config value: {}", out.err);
    let parsed: serde_json::Value = serde_json::from_str(&out.out).expect("expected JSON error from serve");
    assert_eq!(parsed["error"]["code"], "broken");
    assert!(!out.out.contains("昨日"), "serve leaked config value to stdout: {}", out.out);

    let cli = home.run(&["--since", "昨日", "lantern"]);
    assert_eq!(cli.code, 2, "{cli:?}");
    assert!(!cli.err.contains("panicked"), "cli panicked: {}", cli.err);
}

#[test]
fn local_from_set_or_a_variable_beats_the_hosts_of_a_saved_search() {
    let home = Home::new();
    home.claude("local1", "/work/shop", &["lantern"]);
    let dump = home.path("sent.json");
    let fake_ssh = home.write("fake-ssh.sh", format!("#!/bin/sh\necho called > '{}'\nexit 1\n", dump.display()));
    std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    home.config(&format!(
        "[ssh]\nprogram = \"{}\"\n[[hosts]]\nname = \"away\"\n[searches.box]\nhosts = [\"away\"]\n",
        fake_ssh.display()
    ));

    let via_set = home.run(&["--saved", "box", "--set", "search.local=true", "lantern"]);
    assert_eq!(via_set.code, 0, "{via_set:?}");
    assert!(!dump.exists(), "--set search.local=true should not invoke ssh");
    assert!(via_set.out.contains("claude:local1"), "{}", via_set.out);

    let via_env: common::Run =
        home.command(&["--saved", "box", "lantern"]).env("THREADGREP_SEARCH_LOCAL", "true").output().unwrap().into();
    assert_eq!(via_env.code, 0, "{via_env:?}");
    assert!(!dump.exists(), "THREADGREP_SEARCH_LOCAL=true should not invoke ssh");
    assert!(via_env.out.contains("claude:local1"), "{}", via_env.out);
}

#[test]
fn days_of_a_profile_beat_an_inherited_since_and_zero_days_clear_it() {
    let home = Home::new();
    home.write(
        ".claude/projects/p/old.jsonl",
        "{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"2020-01-02T10:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"lantern\"}]}}\n",
    );
    home.config(
        "profile = \"child\"\n\
         [profiles.parent.search]\nsince = \"2010-01-01\"\n\
         [profiles.child]\nextends = \"parent\"\n\
         [profiles.child.search]\ndays = 1\n",
    );
    let r = home.run(&["lantern"]);
    assert_eq!(r.code, 1, "child days=1 must beat parent since=2010-01-01: {r:?}");

    // Clearing a future `since` via `--set search.days=0` and `THREADGREP_SEARCH_DAYS=0`.
    home.config("[search]\nsince = \"2099-01-01\"\n");
    let via_set = home.run(&["--set", "search.days=0", "lantern"]);
    assert_eq!(via_set.code, 0, "--set search.days=0 must clear since: {via_set:?}");

    let via_env: common::Run = home.command(&["lantern"]).env("THREADGREP_SEARCH_DAYS", "0").output().unwrap().into();
    assert_eq!(via_env.code, 0, "THREADGREP_SEARCH_DAYS=0 must clear since: {via_env:?}");
}

#[test]
fn a_profile_can_name_custom_sources_and_those_of_other_computers() {
    let home = Home::new();
    let notes_dir = home.path("notes");
    std::fs::create_dir_all(&notes_dir).unwrap();
    home.config(&format!(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"{}\"]\nfiles = [\"*.jsonl\"]\nfields = {{ role = \"role\", text = \"text\" }}\n\
         [profiles.p.search]\nonly_sources = [\"notes\"]\n",
        notes_dir.display()
    ));
    let check_custom = home.run(&["config", "check"]);
    assert_eq!(check_custom.code, 0, "{check_custom:?}");

    home.config(
        "[profiles.notes.search]\nonly_sources = [\"notes\"]\n\
         [[hosts]]\nname = \"away\"\n",
    );
    let check_remote = home.run(&["config", "check"]);
    assert_eq!(check_remote.code, 0, "{check_remote:?}");
}

#[test]
fn the_order_by_date_does_not_depend_on_the_limit_and_says_how_many_were_compared() {
    let home = Home::new();
    // 105 matches: 100 stronger matches with varied dates (including ties and undated) + 5 weaker matches.
    for i in 0..100 {
        let ts = if i == 99 {
            None
        } else {
            let day = 1 + (i % 28);
            let month = 1 + (i / 28);
            Some(format!("2025-{month:02}-{day:02}T10:00:00.000Z"))
        };
        let line = match ts {
            Some(t) => format!(
                "{{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"{t}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"lantern quartz {i}\"}}]}}}}\n"
            ),
            None => format!(
                "{{\"type\":\"user\",\"cwd\":\"/work/shop\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"lantern quartz {i}\"}}]}}}}\n"
            ),
        };
        home.write(&format!(".claude/projects/p/a{i:03}.jsonl"), line);
    }
    let filler = " other".repeat(120);
    for i in 0..5 {
        home.write(
            &format!(".claude/projects/p/w{i:02}.jsonl"),
            format!(
                "{{\"type\":\"assistant\",\"cwd\":\"/work/shop\",\"timestamp\":\"2030-01-0{d}T10:00:00.000Z\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"lantern quartz{filler}\"}}]}}}}\n",
                d = i + 1
            ),
        );
    }

    for sort in ["date", "oldest"] {
        let base = home.json(&["--sort", sort, "--limit", "100", "lantern quartz"]);
        let base_refs: Vec<&str> =
            base["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
        assert_eq!(base_refs.len(), 100);
        for n in [1usize, 5, 20] {
            let sub = home.json(&["--sort", sort, "--limit", &n.to_string(), "lantern quartz"]);
            let sub_refs: Vec<&str> =
                sub["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
            assert_eq!(sub_refs, &base_refs[..n], "sort={sort} limit={n} differed from limit=100 prefix");
        }
        // Text output notes the 100-match pool when full.
        let txt = home.run(&["--sort", sort, "--limit", "1", "lantern quartz"]);
        assert_eq!(txt.code, 0, "{txt:?}");
        let want = if sort == "oldest" { "oldest of the 100 best matches" } else { "newest of the 100 best matches" };
        assert!(txt.out.contains(want), "missing pool note '{want}' in:\n{}", txt.out);
    }
}

#[test]
fn recent_with_a_template_reports_an_empty_store_and_a_damaged_record_on_stderr() {
    let empty = Home::new();
    let r_empty = empty.run(&["--set", "output.template={ref}", "recent"]);
    assert_eq!(r_empty.code, 3, "{r_empty:?}");
    assert!(r_empty.err.contains("NOT SEARCHED"), "expected empty store error on stderr: {r_empty:?}");

    let damaged = Home::new();
    damaged.claude("ok1", "/work/shop", &["lantern"]);
    damaged.write(".claude/projects/p/broken.jsonl", "{not valid json\n");
    let r_dmg = damaged.run(&["--set", "output.template={ref}", "recent"]);
    assert_eq!(r_dmg.code, 0, "{r_dmg:?}");
    assert!(r_dmg.out.contains("claude:ok1"), "{r_dmg:?}");
    assert!(r_dmg.err.contains("WARNING:"), "expected damaged record warning on stderr: {r_dmg:?}");
}

#[test]
fn recent_respects_the_role_and_prints_how_to_resume() {
    let home = Home::new();
    home.write(
        ".claude/projects/p/assist.jsonl",
        "{\"type\":\"assistant\",\"cwd\":\"/work/shop\",\"timestamp\":\"2030-01-02T10:00:00.000Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"reply only\"}]}}\n",
    );
    home.config("[search]\nrole = \"user\"\n");
    let filtered = home.run(&["recent"]);
    assert_eq!(filtered.code, 1, "recent must respect search.role = user: {filtered:?}");

    home.config("");
    home.claude("user1", "/work/shop", &["hello there"]);
    let with_resume = home.run(&["--set", "output.columns=resume", "recent"]);
    assert_eq!(with_resume.code, 0, "{with_resume:?}");
    assert!(with_resume.out.contains("claude --resume user1"), "recent must populate resume command: {with_resume:?}");
}

#[test]
fn recent_gives_equal_ids_names_that_show_accepts() {
    let home = Home::new();
    home.write(
        ".claude/projects/p1/dup.jsonl",
        "{\"type\":\"user\",\"cwd\":\"/work/one\",\"timestamp\":\"2030-01-02T10:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"first copy\"}]}}\n",
    );
    home.write(
        ".claude/projects/p2/dup.jsonl",
        "{\"type\":\"user\",\"cwd\":\"/work/two\",\"timestamp\":\"2030-01-03T10:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"second copy\"}]}}\n",
    );
    let recent = home.json(&["recent"]);
    let convs = recent["conversations"].as_array().unwrap();
    assert_eq!(convs.len(), 2, "{recent:#}");
    let r0 = convs[0]["ref"].as_str().unwrap();
    let r1 = convs[1]["ref"].as_str().unwrap();
    assert_ne!(r0, r1, "duplicate IDs must be disambiguated: {recent:#}");
    for r in [r0, r1] {
        let shown = home.run(&["show", r]);
        assert_eq!(shown.code, 0, "show {r} failed: {shown:?}");
    }
}

#[test]
fn serve_search_time_starts_after_request_arrives() {
    use std::io::Write;
    use std::process::Stdio;
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern"]);
    home.config("[serve]\nmax_seconds = 1\n");

    let ask = || {
        let mut child = home
            .command(&["serve", "--home", home.dir.path().to_str().unwrap(), "--max-seconds", "1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(4));
        stdin.write_all(b"{\"version\":1,\"search\":{\"queries\":[\"lantern\"]}}\n").unwrap();
        drop(stdin);

        let out = child.wait_with_output().unwrap();
        let code = out.status.code().unwrap_or(-1);
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json (code={code}): {e}\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (code, v)
    };
    // On a busy computer, one second can be too short for the search itself.
    let is_over = |v: &serde_json::Value| {
        v["search"]["searched"]["incomplete"] == true
            || v["error"]["message"].as_str().is_some_and(|why| why.contains("time limit"))
    };
    let mut tries = std::iter::repeat_with(ask).take(5);
    let (code, v) = tries.find(|(_, v)| !is_over(v)).expect("the second was always over");
    assert_eq!(code, 0, "serve with max_seconds=1 should still answer a request arriving after 4s: {v:#}");
    assert_eq!(v["search"]["conversations"][0]["ref"], "claude:s1", "{v:#}");
}

#[test]
fn a_template_keeps_tabs_and_quoted_spaces() {
    let home = Home::new();
    home.claude("s1", "/work/two  spaces", &["lantern"]);
    let r = home.run(&["--set", "output.template={ref}\t{resume}\t{title}", "lantern"]);
    assert_eq!(r.code, 0, "{r:?}");
    let line = r.out.trim_end_matches('\n');
    let cols: Vec<&str> = line.split('\t').collect();
    assert_eq!(cols.len(), 3, "expected 3 tab-separated columns, got: {line:?}");
    assert_eq!(cols[0], "claude:s1");
    assert!(cols[1].contains("'/work/two  spaces'"), "resume path lost double space: {:?}", cols[1]);
}

/// What the output calls a conversation goes back into `show`, as in the example with `fzf`.
#[test]
fn a_printed_name_leads_to_its_own_conversation_or_to_none() {
    let home = Home::new();
    let ids = ["a b", "a  b", "a   b", "a\tb", "a\nb", "a\u{202e}b"];
    for id in ids {
        home.claude(id, "/work/shop", &[&format!("lantern {id:?}")]);
    }
    let run = home.run(&["--limit", "10", "--set", "output.template={ref}\t{title}", "lantern"]);
    assert_eq!((run.code, run.out.lines().count()), (0, ids.len()), "{run:?}");
    for line in run.out.lines() {
        let (name, title) = line.split_once('\t').unwrap();
        let shown = home.run(&["show", name]);
        if title.ends_with("\"a b\"") {
            continue;
        }
        assert!(name.contains('\u{fffd}') && shown.code == 1 && shown.out.is_empty(), "{line:?}: {shown:?}");
    }
    for id in ["a b", "a  b", "a   b"] {
        let name = format!("claude:{id}");
        assert!(run.out.lines().any(|line| line.starts_with(&format!("{name}\t"))), "{run:?}");
        let shown = home.run(&["show", &name]);
        assert!(shown.code == 0 && shown.out.contains(&format!("lantern {id:?}")), "{shown:?}");
    }
    // The other formats print the same name.
    let text = home.run(&["--limit", "10", "lantern"]).out;
    let compact = home.run(&["--limit", "10", "--format", "compact", "lantern"]).out;
    assert!(text.contains("show 'claude:a  b@1'") && compact.contains("claude:a  b"), "{text}\n{compact}");
}

/// Whoever can put a file into a history folder chooses its id, and must not choose an option.
#[test]
fn an_id_or_a_title_is_never_an_option_of_the_tool() {
    let home = Home::new();
    let folder = home.dir.path().to_str().unwrap();
    for id in ["--skip-all", "s1"] {
        home.claude(id, folder, &["lantern"]);
    }
    home.write("notes/n1.jsonl", "{\"role\":\"user\",\"text\":\"-rf lantern\"}\n");
    home.write("notes/n2.jsonl", "{\"role\":\"user\",\"text\":\"lantern -rf\"}\n");
    home.config(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nfields = { text = \"text\", role = \"role\" }\nresume = \"claude {title}\"\n",
    );
    let tool = home.write("bin/claude", "#!/bin/sh\nprintf '[%s]' \"$@\"\n");
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", home.path("bin").display());
    for (name, want) in
        [("claude:s1", "[--resume][s1]"), ("notes:n2", "[lantern -rf]"), ("claude:--skip-all", ""), ("notes:n1", "")]
    {
        let run: common::Run = home.command(&["resume", name]).env("PATH", &path).output().unwrap().into();
        assert_eq!((run.code, run.out.as_str()), (if want.is_empty() { 2 } else { 0 }, want), "{name}: {run:?}");
        let printed = home.run(&["resume", "--print", name]);
        assert_eq!(printed.out.is_empty(), want.is_empty(), "{name}: {printed:?}");
    }
    let run = home.run(&["lantern"]);
    assert_eq!(run.out.matches("continue: ").count(), 2, "{run:?}");
}

/// The characters that [`threadgrep::text::clean`] takes out, without line breaks.
const STEERING: &str =
    "\u{7f}\u{80}\u{85}\u{9b}\u{9d}\u{9f}\u{61c}\u{200e}\u{200f}\u{202a}\u{202e}\u{2066}\u{2069}\u{2028}\u{2029}";

fn is_plain(text: &str) -> bool {
    text.chars().all(|c| matches!(c, '\n' | '\t') || !c.is_control() && !STEERING.contains(c))
}

/// A program gets the exact value, and a terminal gets nothing that it obeys.
#[test]
fn json_escapes_what_could_drive_a_terminal() {
    let home = Home::new();
    let (id, folder) = (format!("a{STEERING}é😀"), format!("/w/{STEERING}"));
    home.claude(&id, &folder, &["lantern"]);
    let root = home.path(&format!("r{STEERING}")).display().to_string();
    let quoted = serde_json::json!(root).to_string().replace('\u{7f}', "\\u007f");
    home.config(&format!("[sources.claude]\nroots = [\"~/.claude\", {quoted}]\n"));
    home.write(&format!("r{STEERING}/projects/p/b.jsonl"), common::claude("/w", &["roses"]));
    let name = format!("claude:{id}");
    let wording = format!("lantern {STEERING}");
    for args in [&[wording.as_str()][..], &["recent"], &["show", &name], &["sources"], &["config", "list"]] {
        let run = home.run(&[&["--json"], args].concat());
        assert!(run.code == 0 && is_plain(&run.out), "{args:?}: {run:?}");
        let v: serde_json::Value = serde_json::from_str(&run.out).unwrap();
        let found = match args[0] {
            "show" => &v,
            "recent" => v["conversations"].as_array().unwrap().iter().find(|c| c["ref"] == name.as_str()).unwrap(),
            "config" => continue,
            "sources" => {
                let claude = v["sources"].as_array().unwrap().iter().find(|s| s["source"] == "claude").unwrap();
                assert!(claude["roots"].as_array().unwrap().iter().any(|r| r == root.as_str()), "{claude:#}");
                continue;
            }
            _ => {
                assert_eq!(v["queries"][0], wording.as_str());
                &v["conversations"][0]
            }
        };
        assert_eq!(found["ref"], name.as_str());
        assert_eq!(found["resume"]["folder"], folder.as_str());
        assert_eq!(found["resume"]["argv"][2], id.as_str());
    }
    // Other letters stay as they are.
    assert!(home.run(&["--json", "lantern"]).out.contains("é😀"));
}

/// An argument or a value of the config can come from somebody else. Line breaks stay.
#[test]
fn errors_and_output_about_the_config_cannot_drive_the_terminal() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern"]);
    let bad = format!("x\x1b[2J\x1b]52;c;QQ==\x07{STEERING}");
    let mut raw = Vec::new();
    let mut check = |what: &str, run: &common::Run, code: i32| {
        if run.code != code || !is_plain(&run.out) || !is_plain(&run.err) {
            raw.push(format!("{what}: {run:?}"));
        }
    };
    let flag = format!("--{bad}");
    for args in [
        &["--host", &bad, "x"][..],
        &["--saved", &bad, "x"],
        &["--set", &bad, "x"],
        &["--config", &bad, "x"],
        &["--since", &bad, "x"],
        &[&flag],
    ] {
        check(args[0], &home.run(args), 2);
        // Also when the parser of the arguments uses colours.
        check(args[0], &home.command(args).env("CLICOLOR_FORCE", "1").output().unwrap().into(), 2);
    }
    let init = home.path(&format!("new {bad}")).display().to_string();
    check("config init", &home.run(&["--config", &init, "config", "init"]), 0);
    let quoted = serde_json::json!(format!("~/{bad}")).to_string().replace('\u{7f}', "\\u007f");
    for (config, args, code) in [
        (format!("[index]\nfolder = {quoted}\n"), &["index", "state"][..], 0),
        (format!("[index]\nfolder = {quoted}\n"), &["config", "show"], 0),
        (format!("[sources.claude]\nroots = [{quoted}]\n"), &["config", "check"], 0),
        (format!("[custom.{quoted}]\nkind = \"jsonl\"\n"), &["lantern"], 2),
        (format!("name = {quoted}\n"), &["lantern"], 2),
        (format!("[[hosts]]\nname = {quoted}\nenabled = false\n"), &["lantern"], 2),
        ("[[hosts]]\nname = \"a\\u202eb\"\nenabled = false\n".into(), &["lantern"], 2),
    ] {
        home.config(&config);
        check(&format!("{} {args:?}", config.lines().next().unwrap()), &home.run(args), code);
    }
    assert!(raw.is_empty(), "{raw:#?}");

    home.config("[search]\nlimit = \n");
    assert!(home.run(&["lantern"]).err.lines().count() > 2, "an error over several lines keeps them");
    home.config("");
    let coloured: common::Run = home.command(&["--since"]).env("CLICOLOR_FORCE", "1").output().unwrap().into();
    assert!(coloured.err.contains("\x1b["), "{coloured:?}");
}

#[test]
fn sources_gives_one_hint_for_each_claude_folder_and_none_for_damaged_settings() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern"]);
    let claude_dir = home.path(".claude");

    // Duplicate root via CLAUDE_CONFIG_DIR == ~/.claude must print hint only once.
    let dup: common::Run = home.command(&["sources"]).env("CLAUDE_CONFIG_DIR", &claude_dir).output().unwrap().into();
    assert_eq!(dup.code, 0, "{dup:?}");
    let count = dup.out.lines().filter(|l| l.contains("cleanupPeriodDays")).count();
    assert_eq!(count, 1, "expected 1 cleanup hint, got {count}:\n{}", dup.out);

    // Invalid settings.json must NOT be reported as the default 30-day setting.
    home.write(".claude/settings.json", "{not valid json");
    let bad = home.run(&["sources"]);
    assert_eq!(bad.code, 0, "{bad:?}");
    assert!(
        !bad.out.contains("30 days by default"),
        "invalid settings.json must not be reported as 30-day default:\n{}",
        bad.out
    );
}

#[test]
fn no_match_lists_the_active_filters_without_guessing_the_cause() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern"]);

    // Active filters: folder, exclude-folder, days AND until.
    let r = home.run(&[
        "--folder",
        "shop",
        "--exclude-folder",
        "shop",
        "--days",
        "5000",
        "--until",
        "2019-01-01",
        "lantern",
    ]);
    assert_eq!(r.code, 1, "{r:?}");
    // Must NOT falsely claim "no conversation in a folder named shop" (it DOES exist, other filters excluded it).
    assert!(!r.out.contains("no conversation in a folder"), "no-match guessed cause: {}", r.out);
    assert!(r.out.contains("shop"), "missing active folder filter: {}", r.out);
    assert!(r.out.contains("excluding folder"), "missing exclude-folder filter: {}", r.out);
    assert!(r.out.contains("5000"), "missing active days filter: {}", r.out);
    assert!(r.out.contains("2019-01-01"), "missing active until filter alongside days: {}", r.out);
}

#[test]
fn a_saved_search_can_name_this_computer() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["lantern"]);
    home.config("[searches.local_only]\nqueries = [\"lantern\"]\nhosts = [\"this computer\"]\n");
    let check = home.run(&["config", "check"]);
    assert_eq!(check.code, 0, "config check rejected hosts=[\"this computer\"]: {check:?}");
    let run = home.run(&["--saved", "local_only"]);
    assert_eq!(run.code, 0, "--saved local_only failed: {run:?}");
    assert!(run.out.contains("claude:s1"), "{}", run.out);
}

/// Results call a computer without a name like this. Another one can really have that name.
#[test]
fn a_host_called_like_this_computer_is_asked() {
    let (here, there) = (Home::new(), Home::new());
    here.claude("near", "/work/shop", &["lantern"]);
    there.claude("far", "/work/shop", &["lantern"]);
    let ssh = here.write(
        "fake-ssh.sh",
        format!(
            "#!/bin/sh\nexec '{}' serve --home '{}'\n",
            env!("CARGO_BIN_EXE_threadgrep"),
            there.dir.path().display()
        ),
    );
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config =
        format!("[ssh]\nprogram = \"{}\"\n[[hosts]]\nname = \"this computer\"\nssh = \"far\"\n", ssh.display());
    here.config(&config);
    let refs = |args: &[&str]| -> Vec<String> {
        let found = here.json(args);
        let all = found["conversations"].as_array().unwrap_or_else(|| panic!("{found:#}"));
        let mut refs: Vec<String> = all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect();
        refs.sort();
        refs
    };
    assert_eq!(refs(&["lantern"]), ["claude:far", "claude:near"]);
    assert_eq!(refs(&["--host", "this computer", "lantern"]), ["claude:far"]);
    assert_eq!(refs(&["--local", "lantern"]), ["claude:near"]);
    assert_eq!(here.run(&["show", "--host", "this computer", "claude:far"]).code, 0);
    assert_eq!(here.run(&["show", "claude:near"]).code, 0);

    // With that name in the config, the entry is the one of this computer.
    here.config(&format!("name = \"this computer\"\n{config}"));
    assert_eq!(refs(&["lantern"]), ["claude:near"]);
}

#[test]
fn the_copy_that_date_sort_keeps_does_not_depend_on_the_limit() {
    let local = Home::new();
    let remote = Home::new();
    let bin = env!("CARGO_BIN_EXE_threadgrep");
    let ssh = local.write(
        "fake-ssh-remote.sh",
        format!("#!/bin/sh\nexec '{}' serve --home '{}'\n", bin, remote.dir.path().display()),
    );
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    local.config(&format!("[ssh]\nprogram = \"{}\"\n[[hosts]]\nname = \"away\"\n", ssh.display()));

    // Date sort: local has common (2020, local title) and middle (2025);
    // remote has common (same mark, 2020 + 2031, different title).
    // Local copy must always win over remote copy, and first N must be identical for every limit.
    let base_line = "{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"2020-01-01T10:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"lantern original\"}]}}\n";
    let newer_line = "{\"type\":\"assistant\",\"cwd\":\"/work/shop\",\"timestamp\":\"2031-01-01T10:00:00.000Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"lantern spoofed\"}]}}\n";
    local.write(".claude/projects/p/common.jsonl", base_line);
    local.write(
        ".claude/projects/p/middle.jsonl",
        "{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"2025-01-01T10:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"lantern middle\"}]}}\n",
    );
    remote.write(".claude/projects/p/common.jsonl", format!("{base_line}{newer_line}"));

    let mut first_results = Vec::new();
    for limit in ["1", "2", "3"] {
        let v = local.json(&["--sort", "date", "--limit", limit, "lantern"]);
        let convs = v["conversations"].as_array().unwrap();
        assert!(!convs.is_empty(), "limit={limit}: {v:#}");
        assert!(convs[0].get("matched_at").is_none(), "matched_at must not be emitted: {v:#}");
        let newest_hit =
            convs[0]["hits"].as_array().unwrap().iter().filter_map(|h| h["time"].as_str()).max().unwrap().to_owned();
        first_results.push((
            convs[0]["host"].as_str().unwrap().to_owned(),
            convs[0]["ref"].as_str().unwrap().to_owned(),
            newest_hit,
        ));
    }
    assert_eq!(
        first_results[0],
        ("this computer".into(), "claude:middle".into(), "2025-01-01T10:00:00.000Z".into()),
        "all limits: {first_results:?}"
    );
    assert_eq!(first_results[0], first_results[1], "limit 1 vs 2 differed: {first_results:?}");
    assert_eq!(first_results[1], first_results[2], "limit 2 vs 3 differed: {first_results:?}");

    // Verify `claude:common` kept the local copy (2020, "this computer"), not the 2031 remote copy.
    let all = local.json(&["--sort", "date", "--limit", "5", "lantern"]);
    let convs = all["conversations"].as_array().unwrap();
    assert_eq!(convs.len(), 2, "{all:#}");
    assert_eq!(convs[1]["ref"], "claude:common");
    assert_eq!(convs[1]["host"], "this computer", "remote copy replaced local under date sort: {all:#}");
    assert_eq!(convs[1]["hits"][0]["time"], "2020-01-01T10:00:00.000Z");

    let oldest = local.json(&["--sort", "oldest", "--limit", "5", "lantern"]);
    let convs_old = oldest["conversations"].as_array().unwrap();
    assert_eq!(convs_old[0]["ref"], "claude:common");
    assert_eq!(convs_old[0]["host"], "this computer", "remote copy replaced local under oldest sort: {oldest:#}");
}

#[test]
fn recent_shows_the_newest_message_of_a_conversation() {
    let home = Home::new();
    home.write(
        ".claude/projects/p/long.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/shop","timestamp":"2020-01-01T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern first"}]}}"#,
            "\n",
            r#"{"type":"assistant","cwd":"/work/shop","timestamp":"2030-01-01T10:00:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"lantern last"}]}}"#,
            "\n"
        ),
    );
    home.write(
        ".claude/projects/p/mid.jsonl",
        "{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"2025-01-01T10:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"lantern middle\"}]}}\n",
    );
    let v = home.json(&["recent", "--limit", "1"]);
    let convs = v["conversations"].as_array().unwrap();
    assert_eq!(convs.len(), 1, "{v:#}");
    assert_eq!(convs[0]["ref"], "claude:long", "{v:#}");
    assert_eq!(convs[0]["hits"][0]["time"], "2030-01-01T10:00:00.000Z", "{v:#}");
    assert_eq!(convs[0]["hits"][0]["text"], "lantern last", "{v:#}");
}

/// The longer copy of a conversation gives the message, so its time decides the place.
#[test]
fn recent_sorts_by_the_time_that_it_shows() {
    let home = Home::new();
    let said = |all: &[(&str, &str)]| -> String {
        let line = |(day, text): &(&str, &str)| {
            let message = serde_json::json!({"role": "user", "content": [{"type": "text", "text": text}]});
            let time = format!("{day}T10:00:00.000Z");
            format!("{}\n", serde_json::json!({"type": "user", "cwd": "/w", "timestamp": time, "message": message}))
        };
        all.iter().map(line).collect()
    };
    let first = ("2020-01-01", "lantern");
    home.write(".claude/projects/p/two.jsonl", said(&[first, ("2031-01-01", "newest")]));
    home.write("old/p/two.jsonl", said(&[first, ("2021-01-01", "older"), ("2022-01-01", "old")]));
    for id in ["b", "a", "c"] {
        home.write(&format!(".claude/projects/p/{id}.jsonl"), said(&[("2025-01-01", id)]));
    }
    home.config("[[archives]]\nsource = \"claude\"\npath = \"~/old\"\n");
    let recent = |args: &[&str]| -> Vec<(String, String)> {
        let found = home.json(&[&["recent"], args].concat());
        let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
        let all = found["conversations"].as_array().unwrap().iter();
        all.map(|c| (text(&c["ref"]), text(&c["hits"][0]["text"]))).collect()
    };
    let names = |all: Vec<(String, String)>| all.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    let all = recent(&[]);
    assert_eq!(all.last().unwrap(), &("claude:two".to_owned(), "old".to_owned()), "{all:?}");
    assert_eq!(names(all), ["claude:a", "claude:b", "claude:c", "claude:two"]);
    assert_eq!(names(recent(&["--limit", "1"])), ["claude:a"]);
    assert_eq!(names(recent(&["--set", "output.sort=oldest", "--limit", "1"])), ["claude:two"]);
}

#[test]
fn an_empty_since_clears_days_and_until_filters() {
    let home = Home::new();
    home.write(
        ".claude/projects/p/old.jsonl",
        "{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"2020-01-01T10:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"lantern\"}]}}\n",
    );
    home.config("[search]\ndays = 1\n");
    let cleared = home.run(&["--set", "search.since=", "lantern"]);
    assert_eq!(cleared.code, 0, "--set search.since= must clear days=1: {cleared:?}");

    home.config("");
    let excluded = home.run(&["--until", "2019-01-01", "lantern"]);
    assert_eq!(excluded.code, 1, "--until 2019-01-01 must exclude 2020 message: {excluded:?}");
}

#[test]
fn json_and_stderr_say_how_many_were_compared_and_config_show_names_a_saved_search() {
    let home = Home::new();
    for i in 0..99 {
        home.write(
            &format!(".claude/projects/p/s{i:03}.jsonl"),
            format!(
                r#"{{"type":"user","cwd":"/work/shop","timestamp":"2024-03-{:02}T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"lantern item {i}"}}]}}}}"#,
                1 + (i % 20)
            ) + "\n",
        );
    }

    // Score sort omits `sorted`.
    let score_json = home.json(&["--limit", "1", "lantern"]);
    assert!(score_json.get("sorted").is_none(), "score sort must omit sorted: {score_json:#}");

    // 99 matches: pool=100, full=false.
    let under_json = home.json(&["--sort", "date", "--limit", "1", "lantern"]);
    assert_eq!(under_json["sorted"], serde_json::json!({"by": "date", "pool": 100, "full": false}));

    // 100th match: pool=100, full=true.
    home.write(
        ".claude/projects/p/s100.jsonl",
        "{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"2024-03-22T10:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"lantern item 100\"}]}}\n",
    );
    let full_json = home.run(&["--json", "--sort", "oldest", "--limit", "1", "lantern"]);
    assert_eq!(full_json.code, 0, "{full_json:?}");
    let v: serde_json::Value = serde_json::from_str(&full_json.out).unwrap();
    assert_eq!(v["sorted"], serde_json::json!({"by": "oldest", "pool": 100, "full": true}));
    assert!(!full_json.err.contains("best matches"), "json must not duplicate pool note on stderr: {}", full_json.err);

    // Template and columns without coverage emit the pool note to stderr, not stdout.
    for extra in ["--set", "output.template={ref}", "--set", "output.columns=ref"].chunks(2) {
        let r = home.run(&["--sort", "date", "--limit", "1", extra[0], extra[1], "lantern"]);
        assert_eq!(r.code, 0, "{r:?}");
        assert!(!r.out.contains("best matches"), "template/columns stdout must stay clean: {}", r.out);
        assert!(
            r.err.contains("NOTE: newest of the 100 best matches (at least one computer returned 100 matches)."),
            "stderr must carry pool note for {extra:?}: {}",
            r.err
        );
    }

    // `config show --saved NAME` shows the saved search's values and origin.
    home.config(
        "[search]\nlimit = 17\n\
         [searches.pick]\nqueries = [\"lantern\"]\nlimit = 2\nfolders = [\"shop\"]\n",
    );
    let shown = home.run(&["config", "show", "--saved", "pick"]);
    assert_eq!(shown.code, 0, "{shown:?}");
    assert!(shown.out.contains("limit = 2  # saved search \"pick\""), "{}", shown.out);
    assert!(shown.out.contains("folders = [\"shop\"]  # saved search \"pick\""), "{}", shown.out);
}
