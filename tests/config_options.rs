//! Integration tests for new 0.3.0 configuration options: date ranges in config,
//! sorting, grouping, compact format, output templates, columns, and saved searches.

mod common;

use common::Home;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;

fn dated_home() -> Home {
    let home = Home::new();
    home.write(
        ".claude/projects/p/old.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/alpha","timestamp":"2030-01-01T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern lantern lantern"}]}}"#,
            "\n"
        ),
    );
    home.write(
        ".claude/projects/p/mid.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/beta","timestamp":"2030-01-05T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern check"}]}}"#,
            "\n"
        ),
    );
    home.write(
        ".claude/projects/p/new.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/alpha","timestamp":"2030-01-10T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern"}]}}"#,
            "\n"
        ),
    );
    home
}

#[test]
fn config_date_ranges_filter_results() {
    let home = dated_home();
    home.config("[search]\nsince = \"2030-01-02\"\nuntil = \"2030-01-09\"\n");
    let v = home.json(&["lantern"]);
    let refs: Vec<&str> = v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:mid"]);
}

#[test]
fn sort_newest_and_oldest_order_results_by_date() {
    let home = dated_home();
    let by_date = home.json(&["--sort", "date", "lantern"]);
    let refs: Vec<&str> =
        by_date["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:new", "claude:mid", "claude:old"]);

    let by_setting = home.json(&["--set", "output.sort=date", "lantern"]);
    let refs: Vec<&str> =
        by_setting["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:new", "claude:mid", "claude:old"]);

    let newest = home.json(&["--sort", "newest", "lantern"]);
    let refs: Vec<&str> =
        newest["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:new", "claude:mid", "claude:old"]);

    let oldest = home.json(&["--sort", "oldest", "lantern"]);
    let refs: Vec<&str> =
        oldest["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:old", "claude:mid", "claude:new"]);
}

#[test]
fn group_compact_template_and_columns_format_output() {
    let home = dated_home();
    let grouped = home.run(&["--group", "folder", "--sort", "newest", "lantern"]);
    assert_eq!(grouped.code, 0, "{grouped:?}");
    assert!(grouped.out.contains("=== /work/alpha ==="), "{}", grouped.out);
    assert!(grouped.out.contains("=== /work/beta ==="), "{}", grouped.out);

    let compact = home.run(&["--format", "compact", "--sort", "newest", "lantern"]);
    assert_eq!(compact.code, 0, "{compact:?}");
    assert!(compact.out.contains("claude:new") && compact.out.contains("2030-01-10 10:00 UTC"), "{}", compact.out);

    let templated = home.run(&["--set", "output.template={ref}|{folder}", "--sort", "newest", "lantern"]);
    assert_eq!(templated.code, 0, "{templated:?}");
    let lines: Vec<&str> = templated.out.lines().collect();
    assert_eq!(lines, ["claude:new|/work/alpha", "claude:mid|/work/beta", "claude:old|/work/alpha"]);

    let cols = home.run(&["--set", "output.columns=ref,title", "lantern"]);
    assert_eq!(cols.code, 0, "{cols:?}");
    assert!(cols.out.contains("claude:new"), "{}", cols.out);
    assert!(!cols.out.contains("SEARCHED:"), "{}", cols.out);
    assert!(!cols.out.contains("read: threadgrep show"), "{}", cols.out);
}

#[test]
fn saved_searches_apply_queries_profile_and_filters() {
    let home = dated_home();
    home.config(
        "[searches.alpha-only]\n\
         queries = [\"lantern\"]\n\
         profile = \"fast\"\n\
         folders = [\"/work/alpha\"]\n\
         since = \"2030-01-02\"\n",
    );
    let v = home.json(&["--saved", "alpha-only"]);
    let refs: Vec<&str> = v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:new"]);

    // Unknown saved search fails with exit 2 and suggestion.
    let bad = home.run(&["--saved", "alpha-onl"]);
    assert_eq!(bad.code, 2, "{bad:?}");
    assert!(bad.err.contains("Did you mean \"alpha-only\""), "{}", bad.err);
}

#[test]
fn config_init_writes_valid_file_and_refuses_overwrite_without_force() {
    let home = Home::new();
    let run = home.run(&["config", "init", "--profile", "fast"]);
    assert_eq!(run.code, 0, "{run:?}");
    let path = home.path(".config/threadgrep/config.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\nprofile = \"fast\"\n"), "{text}");

    // Refuses overwrite without --force.
    let again = home.run(&["config", "init"]);
    assert_eq!(again.code, 2, "{again:?}");
    assert!(again.err.contains("--force"), "{}", again.err);

    // Overwrites with --force.
    let forced = home.run(&["config", "init", "--force"]);
    assert_eq!(forced.code, 0, "{forced:?}");

    // Written file passes `config check`.
    let check = home.run(&["config", "check"]);
    assert_eq!(check.code, 0, "{check:?}");
}

/// What `config init` leaves in the folder of the config, with the rights of each file.
fn left_in(folder: &std::path::Path) -> Vec<(String, u32)> {
    let entries = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap());
    let one = |e: std::fs::DirEntry| {
        (e.file_name().into_string().unwrap(), e.path().symlink_metadata().unwrap().permissions().mode() & 0o777)
    };
    let mut all: Vec<_> = entries.map(one).collect();
    all.sort();
    all
}

#[test]
fn config_init_replaces_the_file_in_one_step_and_keeps_its_rights() {
    let home = Home::new();
    home.config("# the old one\n");
    let path = home.path(".config/threadgrep/config.toml");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664)).unwrap();
    // A program that has begun to read still gets all of the old one.
    let mut reader = std::fs::File::open(&path).unwrap();
    assert_eq!(home.run(&["config", "init", "--force"]).code, 0);
    let mut text = String::new();
    reader.read_to_string(&mut text).unwrap();
    assert_eq!(text, "# the old one\n");
    assert!(std::fs::read_to_string(&path).unwrap().contains("[search]"));
    assert_eq!(left_in(path.parent().unwrap()), [("config.toml".to_owned(), 0o664)]);

    // A new one is only for its owner.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(home.run(&["config", "init"]).code, 0);
    assert_eq!(left_in(path.parent().unwrap()), [("config.toml".to_owned(), 0o600)]);
}

/// The step that puts the file in place fails, not only a check before it.
#[test]
fn only_one_of_several_config_inits_writes_the_file() {
    for _ in 0..10 {
        let home = Home::new();
        let start = |_| home.command(&["config", "init"]).stderr(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        let all: Vec<_> = (0..12).map(start).collect();
        let all: Vec<_> = all.into_iter().map(|c| c.wait_with_output().unwrap()).collect();
        assert_eq!(all.iter().filter(|o| o.status.success()).count(), 1, "{all:?}");
        for refused in all.iter().filter(|o| !o.status.success()) {
            let why = String::from_utf8_lossy(&refused.stderr);
            assert!(refused.status.code() == Some(2) && why.contains("--force"), "{why}");
        }
        assert_eq!(left_in(&home.path(".config/threadgrep")).len(), 1);
    }
}

#[test]
fn config_init_writes_through_a_link_and_keeps_it() {
    let home = Home::new();
    let link = home.path(".config/threadgrep/config.toml");
    let target = home.path("dotfiles/threadgrep.toml");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    // One link leads to the next, and one of them counts from its own folder.
    std::os::unix::fs::symlink("../../dotfiles/second", &link).unwrap();
    std::os::unix::fs::symlink(&target, home.path("dotfiles/second")).unwrap();
    let is_kept = || link.is_symlink() && home.path("dotfiles/second").is_symlink();
    let names = |rel: &str| left_in(&home.path(rel)).into_iter().map(|(name, _)| name).collect::<Vec<_>>();

    // Without a file at its end, the file is made there.
    assert_eq!(home.run(&["config", "init"]).code, 0);
    assert!(is_kept() && std::fs::read_to_string(&target).unwrap().contains("[search]"));

    std::fs::write(&target, "# mine\n").unwrap();
    assert_eq!(home.run(&["config", "init"]).code, 2);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "# mine\n");

    assert_eq!(home.run(&["config", "init", "--force"]).code, 0);
    assert!(is_kept() && std::fs::read_to_string(&target).unwrap().contains("[search]"));
    assert_eq!(names("dotfiles"), ["second", "threadgrep.toml"]);
    assert_eq!(names(".config/threadgrep"), ["config.toml"]);

    // Links that lead in a circle have no end.
    std::fs::remove_file(&target).unwrap();
    std::os::unix::fs::symlink(&link, &target).unwrap();
    for args in [&["config", "init"][..], &["config", "init", "--force"]] {
        let run = home.run(args);
        assert!(run.code == 2 && is_kept() && target.is_symlink(), "{run:?}");
    }
}

#[test]
fn config_init_leaves_nothing_behind_after_an_error() {
    let home = Home::new();
    let folder = home.path(".config/threadgrep/config.toml");
    std::fs::create_dir_all(&folder).unwrap();
    let run = home.run(&["config", "init", "--force"]);
    assert!(run.code == 2 && run.err.contains("not a regular file"), "{run:?}");
    assert_eq!(left_in(folder.parent().unwrap()).len(), 1);
}

#[test]
fn config_list_and_shell_completions_work() {
    let home = Home::new();
    let list = home.run(&["config", "list"]);
    assert_eq!(list.code, 0, "{list:?}");
    assert!(list.out.contains("search.limit = 10"), "{}", list.out);
    assert!(list.out.contains("Built-in profiles:"), "{}", list.out);
    assert!(list.out.contains("fast") && list.out.contains("thorough"), "{}", list.out);

    let filtered = home.run(&["config", "list", "sort"]);
    assert_eq!(filtered.code, 0, "{filtered:?}");
    assert!(filtered.out.contains("output.sort"), "{}", filtered.out);
    assert!(!filtered.out.contains("ssh.program"), "{}", filtered.out);

    let json_list = home.json(&["config", "list"]);
    assert!(json_list["settings"].as_array().unwrap().len() > 20);
    assert_eq!(json_list["profiles"].as_array().unwrap().len(), 3);

    for (shell, marker) in [
        ("bash", "complete -F _threadgrep threadgrep"),
        ("zsh", "#compdef threadgrep"),
        ("fish", "complete -c threadgrep"),
    ] {
        let comp = home.run(&["config", "completions", shell]);
        assert_eq!(comp.code, 0, "{shell}: {comp:?}");
        assert!(comp.out.contains(marker), "{shell}: {}", comp.out);
    }
}

/// `threadgrep index build delete` is a search, and `config init list` is an error. The options
/// can still follow.
#[test]
fn completions_offer_only_options_after_a_second_command() {
    let home = Home::new();
    // What the shell offers for the last of these words. `compgen` ends with 1 when nothing fits.
    let bash = r#"source "$0" || exit; COMP_WORDS=("$@"); COMP_CWORD=$(($# - 1))
        _threadgrep || [ "$?${COMPREPLY[*]}" = 1 ] || exit; echo "${COMPREPLY[@]}""#;
    // In place of the functions of zsh that find the words and show what is offered.
    let zsh = r#"_arguments() {
            state=args; line=("${(@)all[2,-1]}"); words=("${(@)all[2,-1]}"); CURRENT=$#words
            if [[ $all[-1] == -* ]]; then print -r -- "${(@)${(@M)@:#--*}%%\[*}"; fi
        }
        _values() { shift; print -r -- "$@" }
        all=("$@"); source "$0""#;
    for (shell, script) in [("bash", bash), ("zsh", zsh)] {
        let file = home.write(shell, home.run(&["config", "completions", shell]).out);
        let offered = |words: &[&str]| {
            let mut run = std::process::Command::new(shell);
            run.arg(if shell == "zsh" { "-fc" } else { "-c" }).arg(script).arg(&file).arg("threadgrep").args(words);
            let out = run.output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{shell}, {words:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().split_whitespace().map(str::to_owned).collect::<Vec<_>>()
        };
        if std::process::Command::new(shell).args(["-c", ":"]).output().is_err() {
            assert!(shell == "zsh" && !cfg!(target_os = "macos"), "there is no {shell}");
            continue;
        }
        for (first, some) in [("index", "delete"), ("config", "list")] {
            let seconds: Vec<_> = offered(&[first, ""]).into_iter().filter(|w| !w.starts_with('-')).collect();
            assert!(seconds.len() > 2 && seconds.iter().any(|w| w == some), "{shell}, {first}: {seconds:?}");
            for second in seconds.iter().filter(|second| *second != "completions") {
                let after = offered(&[first, second, ""]);
                assert!(!after.iter().any(|w| seconds.contains(w)), "{shell}, {first} {second}: {after:?}");
                let options = offered(&[first, second, "-"]);
                assert!(options.iter().any(|w| w == "--config"), "{shell}, {first} {second}: {options:?}");
            }
        }
        assert!(offered(&["config", "init", ""]).contains(&"--force".to_owned()), "{shell}");
        if shell == "bash" {
            assert_eq!(offered(&["index", "d"]), ["delete"]);
            assert_eq!(offered(&["index", "build", "d"]), Vec::<String>::new());
        }
    }
    let fish = home.run(&["config", "completions", "fish"]).out;
    let line = fish.lines().find(|line| line.contains("-a 'delete'")).unwrap();
    assert!(line.contains("_from index; and not __fish_seen_subcommand_from state build delete'"), "{line}");
}

#[test]
fn no_match_explains_active_filters_and_suggests_options() {
    let home = dated_home();
    // Folder filter removes everything.
    let by_folder = home.run(&["--folder", "nope", "lantern"]);
    assert_eq!(by_folder.code, 1, "{by_folder:?}");
    assert!(by_folder.out.contains("nope") && by_folder.out.contains("--folder"), "{}", by_folder.out);

    // Date filter removes everything (message from 2020 is older than 14 days).
    let old_home = Home::new();
    old_home.write(
        ".claude/projects/p/ancient.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/alpha","timestamp":"2020-01-01T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern"}]}}"#,
            "\n"
        ),
    );
    let by_days = old_home.run(&["--days", "14", "lantern"]);
    assert_eq!(by_days.code, 1, "{by_days:?}");
    assert!(by_days.out.contains("14 days") && by_days.out.contains("--days"), "{}", by_days.out);

    // No filter, word not found: suggests --include-hidden and --subagents.
    let plain = home.run(&["nonexistentword"]);
    assert_eq!(plain.code, 1, "{plain:?}");
    assert!(plain.out.contains("--include-hidden") && plain.out.contains("--subagents"), "{}", plain.out);
}

#[test]
fn matched_words_are_highlighted_only_when_color_is_on() {
    let home = dated_home();
    let colored = home.run(&["--color", "always", "lantern"]);
    assert_eq!(colored.code, 0, "{colored:?}");
    assert!(colored.out.contains("\x1b[1;33mlantern\x1b[0m"), "{}", colored.out);

    let plain = home.run(&["--color", "never", "lantern"]);
    assert_eq!(plain.code, 0, "{plain:?}");
    assert!(!plain.out.contains('\x1b'), "{}", plain.out);
}

#[test]
fn recent_browses_conversations_without_a_query_and_respects_filters() {
    let home = dated_home();
    let all = home.json(&["recent"]);
    let refs: Vec<&str> = all["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:new", "claude:mid", "claude:old"]);

    let filtered = home.json(&["recent", "--folder", "alpha", "--limit", "1"]);
    let refs: Vec<&str> =
        filtered["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:new"]);

    let ranged = home.json(&["recent", "--since", "2030-01-02", "--until", "2030-01-08"]);
    let refs: Vec<&str> =
        ranged["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:mid"]);
}

#[test]
fn show_accepts_bare_and_prefix_ids_and_lists_ambiguous_choices() {
    let home = Home::new();
    home.claude("abc11111", "/work/shop", &["first session about lanterns"]);
    home.claude("abc22222", "/work/shop", &["second session about lanterns"]);
    home.claude("xyz99999", "/work/shop", &["unique session about roses"]);

    // Bare exact id works.
    let exact = home.run(&["show", "xyz99999"]);
    assert_eq!(exact.code, 0, "{exact:?}");
    assert!(exact.out.contains("unique session about roses"), "{}", exact.out);

    // Clear prefix works (bare and with source:).
    let pref = home.run(&["show", "xyz9"]);
    assert_eq!(pref.code, 0, "{pref:?}");
    assert!(pref.out.contains("unique session about roses"), "{}", pref.out);

    let scoped = home.run(&["show", "claude:abc1"]);
    assert_eq!(scoped.code, 0, "{scoped:?}");
    assert!(scoped.out.contains("first session"), "{}", scoped.out);

    // Ambiguous prefix fails with exit 2 and lists both visible choices.
    let ambig = home.run(&["show", "abc"]);
    assert_eq!(ambig.code, 2, "{ambig:?}");
    assert!(ambig.err.contains("claude:abc11111") && ambig.err.contains("claude:abc22222"), "{}", ambig.err);
}

#[test]
fn an_id_with_an_at_sign_is_found_with_and_without_a_message() {
    let home = Home::new();
    home.claude("shop@home", "/work/shop", &["a lantern", "a rose"]);
    home.claude("plain", "/work/shop", &["a tulip", "a daisy"]);
    for name in ["shop@home", "shop@h", "shop@home@1", "sho@1"] {
        let run = home.run(&["show", name]);
        assert!(run.code == 0 && run.out.contains("a lantern"), "{name}: {run:?}");
    }
    let run = home.run(&["show", "plai@2"]);
    assert!(run.code == 0 && run.out.contains("a daisy"), "{run:?}");
}

/// Two sources can read the same file.
#[test]
fn an_id_is_looked_for_in_each_source_and_in_the_archives() {
    let home = Home::new();
    home.claude("abc111", "/work/shop", &["a lantern"]);
    home.write("old/p/def222.jsonl", common::claude("/work/shop", &["a rose"]));
    home.config(&format!(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/.claude/projects/p\"]\nfields = {{ text = \"type\", role = \"type\" }}\n\
         [[archives]]\nsource = \"claude\"\npath = \"{}\"\n",
        home.path("old").display()
    ));
    let both = home.run(&["show", "abc1"]);
    assert_eq!(both.code, 2, "{both:?}");
    assert!(both.err.contains("claude:abc111") && both.err.contains("notes:"), "{both:?}");
    for name in ["def222", "def", "claude:def"] {
        let run = home.run(&["show", name]);
        assert!(run.code == 0 && run.out.contains("a rose"), "{name}: {run:?}");
    }

    // The settings can leave it out. Its whole name still works.
    let hidden = home.run(&["--set", "search.archived=exclude", "show", "def222"]);
    assert_eq!(hidden.code, 2, "{hidden:?}");
    assert_eq!(home.run(&["show", "claude:nothing"]).code, 1);
    assert!(hidden.err.contains("no visible conversation") && hidden.err.contains("source:id"), "{hidden:?}");
    assert_eq!(home.run(&["--set", "search.archived=exclude", "show", "claude:def222"]).code, 0);
    assert_eq!(home.run(&["--set", "search.archived=only", "show", "def222"]).code, 0);
}

#[test]
fn resume_and_output_template_never_pass_transcript_text_to_shell_or_emit_control_chars() {
    let home = Home::new();
    let marker = home.path("pwned");
    let hostile_dir = home.path("work/$(touch pwned);`touch pwned`");
    std::fs::create_dir_all(&hostile_dir).unwrap();
    let hostile_title = format!("hi \x1b[31mcrimson\x1b[0m $(touch {})", marker.display());
    let hostile_id = "hostile1";
    home.claude(hostile_id, hostile_dir.to_str().unwrap(), &[&hostile_title]);

    // Configure a custom resume binary (a tiny script that writes its argv to a file)
    // so we prove resume executes argv directly with zero shell interpretation.
    let argv_dump = home.path("argv.txt");
    let fake_bin =
        home.write("fake-resume.sh", format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", argv_dump.display()));
    std::fs::set_permissions(&fake_bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    home.config(&format!("[sources.claude]\nresume = \"{} --id {{id}} --dir {{folder}}\"\n", fake_bin.display()));

    // `resume --print` quotes safely and emits no control chars.
    let printed = home.run(&["resume", "--print", "hostile1"]);
    assert_eq!(printed.code, 0, "{printed:?}");
    assert!(!printed.out.contains('\x1b'), "{}", printed.out);
    assert!(!marker.exists(), "shell command executed during --print");

    // `resume` runs argv directly without a shell; hostile folder is passed verbatim, not executed.
    let ran = home.run(&["resume", "hostile1"]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert!(!marker.exists(), "shell metacharacters in folder/title executed!");
    let got_argv = std::fs::read_to_string(&argv_dump).unwrap();
    assert!(got_argv.contains("hostile1") && got_argv.contains("$(touch pwned)"), "{got_argv}");

    // `output.template` strips control characters from hostile titles and folders.
    let templated = home.run(&["--set", "output.template={ref}|{title}|{folder}|{resume}", "crimson"]);
    assert_eq!(templated.code, 0, "{templated:?}");
    assert!(!templated.out.contains('\x1b'), "ANSI escape leaked into output.template: {:?}", templated.out);
}

#[test]
fn plain_relative_dates_work_in_since_until_and_config() {
    let home = Home::new();
    let now = threadgrep::time::now();
    let today_iso = threadgrep::time::iso(now - 60_000);
    let old_iso = threadgrep::time::iso(now - 10 * threadgrep::time::DAY_MS);
    home.write(
        ".claude/projects/p/now.jsonl",
        format!(
            "{{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"{today_iso}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"lantern now\"}}]}}}}\n"
        ),
    );
    home.write(
        ".claude/projects/p/old.jsonl",
        format!(
            "{{\"type\":\"user\",\"cwd\":\"/work/shop\",\"timestamp\":\"{old_iso}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"lantern old\"}}]}}}}\n"
        ),
    );
    let v = home.json(&["--since", "yesterday", "lantern"]);
    let refs: Vec<&str> = v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs, ["claude:now"]);

    let v2 = home.json(&["--until", "3 days ago", "lantern"]);
    let refs2: Vec<&str> = v2["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs2, ["claude:old"]);

    // Also accepted in config file.
    home.config("[search]\nsince = \"2d\"\nuntil = \"today\"\n");
    let v3 = home.json(&["lantern"]);
    let refs3: Vec<&str> = v3["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs3, ["claude:now"]);
}

#[test]
fn mistyped_or_unknown_command_hints_on_stderr_but_still_searches() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["searhc and list both appear here"]);

    let typo = home.run(&["searhc"]);
    assert_eq!(typo.code, 0, "{typo:?}");
    assert!(typo.out.contains("claude:s1"), "{}", typo.out);
    assert!(typo.err.contains("Did you mean") && typo.err.contains("search"), "{}", typo.err);

    let rival = home.run(&["list"]);
    assert_eq!(rival.code, 0, "{rival:?}");
    assert!(rival.out.contains("claude:s1"), "{}", rival.out);
    assert!(rival.err.contains("recent"), "{}", rival.err);

    // Explicit `threadgrep search list` prints no hint.
    let explicit = home.run(&["search", "list"]);
    assert_eq!(explicit.code, 0, "{explicit:?}");
    assert!(explicit.err.is_empty(), "{}", explicit.err);
}

#[test]
fn compact_format_omits_long_links_and_keeps_one_line_per_result() {
    let home = dated_home();
    home.config("[sources.claude]\nlink = \"https://example.com/very/long/t3/environment/path/{id}\"\n");
    let compact = home.run(&["--format", "compact", "lantern"]);
    assert_eq!(compact.code, 0, "{compact:?}");
    assert!(!compact.out.contains("https://example.com/very/long"), "{}", compact.out);
    let result_lines = compact.out.lines().filter(|l| l.contains("claude:")).count();
    assert_eq!(result_lines, 3, "{}", compact.out);
}

#[test]
fn sources_hints_about_claude_cleanup_period_without_modifying_settings() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["hello"]);

    // Default (no settings.json): hints about 30-day default.
    let run = home.run(&["sources"]);
    assert_eq!(run.code, 0, "{run:?}");
    assert!(run.out.contains("cleanupPeriodDays") && run.out.contains("30 days"), "{}", run.out);
    assert!(!home.path(".claude/settings.json").exists(), "must never create settings.json");

    // Explicit short period (14 days): hints with 14 days and leaves file untouched.
    let before = r#"{"cleanupPeriodDays": 14}"#;
    home.write(".claude/settings.json", before);
    let short = home.run(&["sources"]);
    assert_eq!(short.code, 0, "{short:?}");
    assert!(short.out.contains("14 days") && short.out.contains("cleanupPeriodDays"), "{}", short.out);
    assert_eq!(std::fs::read_to_string(home.path(".claude/settings.json")).unwrap(), before);

    // Large period (99999): no hint.
    home.write(".claude/settings.json", r#"{"cleanupPeriodDays": 99999}"#);
    let long = home.run(&["sources"]);
    assert_eq!(long.code, 0, "{long:?}");
    assert!(!long.out.contains("cleanupPeriodDays"), "{}", long.out);
}

#[test]
fn sort_date_with_limit_picks_newest_not_just_top_n_by_score() {
    let home = Home::new();
    // Old conversation has a much higher score (exact phrase + repeated term).
    home.write(
        ".claude/projects/p/high_score_old.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/a","timestamp":"2030-01-01T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern beacon lantern beacon"}]}}"#,
            "\n"
        ),
    );
    // Newer conversation matches only one term (lower score, still above min_share).
    home.write(
        ".claude/projects/p/low_score_new.jsonl",
        concat!(
            r#"{"type":"user","cwd":"/work/a","timestamp":"2030-01-20T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"lantern in a long unrelated paragraph of text about other things"}]}}"#,
            "\n"
        ),
    );
    let by_score = home.json(&["--limit", "1", "lantern beacon"]);
    assert_eq!(by_score["conversations"][0]["ref"], "claude:high_score_old");

    let by_date = home.json(&["--limit", "1", "--sort", "date", "lantern beacon"]);
    assert_eq!(by_date["conversations"][0]["ref"], "claude:low_score_new");
}

/// A command can have a second word, so there are three places for a flag.
#[test]
fn every_set_counts_around_a_command_of_two_words() {
    let home = Home::new();
    let run = |args: &[&str]| {
        let run = home.run(args);
        assert_eq!(run.code, 0, "{args:?}: {run:?}");
        run.out
    };
    let (a, b, c) = ("search.limit=3", "search.hits=4", "output.context=5");
    for args in [
        &["--set", a, "config", "--set", b, "show", "--set", c][..],
        &["--set=search.limit=3", "config", "--set=search.hits=4", "show", "--set=output.context=5"],
        &["config", "--set", a, "--json", "--set", b, "show", "--color", "never", "--set", c],
    ] {
        let shown = run(args);
        for line in ["limit = 3  # flag", "hits = 4  # flag", "context = 5  # flag"] {
            assert!(shown.contains(line), "{args:?}: {line} is not in {shown}");
        }
    }

    home.claude("one", "/w/shop", &["a lantern"]);
    let [own, served] = ["index.folder", "serve.index"].map(|key| format!("{key}={}", home.path(key).display()));
    let is_there = || ["index.folder", "serve.index"].map(|f| home.path(f).join(".threadgrep-index").exists());
    for (action, there) in [("build", true), ("state", true), ("delete", false)] {
        for args in [
            &["--set", &own, "index", "--set", &served, action][..],
            &["--set", &own, "index", action, "--set", &served],
            &["index", "--set", &own, action, "--set", &served],
        ] {
            if action == "delete" {
                run(&["--set", &own, "--set", &served, "index", "build"]);
            }
            let out = run(args);
            assert!(!out.contains(": off"), "{args:?}: {out}");
            assert_eq!(is_there(), [there; 2], "{args:?}");
        }
    }
}

/// One of the two values would be ignored without a word. On one side it was always an error.
#[test]
fn a_flag_with_one_value_is_refused_on_both_sides() {
    let home = Home::new();
    home.claude("one", "/w/shop", &["a lantern"]);
    let [first, second] = ["first", "second"].map(|name| home.write(&format!("{name}.toml"), "").display().to_string());
    let flags = [
        ("--config", [&first[..], &second]),
        ("--profile", ["fast", "thorough"]),
        ("--format", ["json", "text"]),
        ("--color", ["never", "always"]),
    ];
    let commands: [&[&str]; 11] = [
        &["search", "lantern"],
        &["lantern"],
        &["recent"],
        &["show", "claude:one"],
        &["resume", "claude:one", "--print"],
        &["sources"],
        &["index", "state"],
        &["index", "build"],
        &["config", "show"],
        &["config", "list"],
        &["config", "check"],
    ];
    for (command, (flag, [a, b])) in commands.into_iter().flat_map(|c| flags.map(move |f| (c, f))) {
        let run = |before: &[&str], command: &[&str], after: &[&str]| {
            let args = [before, command, after].concat();
            (home.run(&args), args.join(" "))
        };
        for (alone, args) in [run(&[flag, a], command, &[]), run(&[], command, &[flag, b])] {
            assert_eq!(alone.code, 0, "{args}: {alone:?}");
        }
        let [glued_a, glued_b] = [a, b].map(|value| format!("{flag}={value}"));
        let mut both = vec![
            run(&[flag, a], command, &[flag, b]),
            run(&[flag, a], command, &[flag, a]),
            run(&[&glued_a], command, &[&glued_b]),
        ];
        if let [word @ ("index" | "config"), more] = command {
            both.push(run(&[word, flag, a], &[more], &[flag, b]));
            both.push(run(&[flag, a], &[word, flag, b], &[more]));
        }
        for (refused, args) in both {
            assert!(refused.code == 2 && refused.out.is_empty(), "{args}: {refused:?}");
            assert!(refused.err.contains(&format!("{flag} can be given only once")), "{args}: {refused:?}");
        }
    }
    for args in [
        &["--json", "search", "lantern", "--format", "text"][..],
        &["--format", "text", "search", "lantern", "--json"],
        &["search", "lantern", "--format", "text", "--json"],
    ] {
        let run = home.run(args);
        assert!(run.code == 2 && run.out.is_empty(), "{args:?}: {run:?}");
        assert!(run.err.contains("cannot be used with"), "{args:?}: {run:?}");
    }
    // After `--`, it is a wording.
    assert_eq!(home.run(&["--profile", "fast", "search", "lantern", "--", "--profile", "deep"]).code, 0);
}
