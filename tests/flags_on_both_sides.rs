//! Flags that are accepted before and after the command word. clap keeps only the ones of the
//! innermost command, so the first ones were ignored without a word.

mod common;

use common::Home;
use serde_json::Value;

const ASK: &str = r#"{"version": 1, "search": {"queries": ["lantern"], "limit": 9}}"#;

fn home() -> Home {
    let home = Home::new();
    for (id, folder) in [("one", "open"), ("two", "open"), ("three", "shut"), ("four", "shut")] {
        std::fs::create_dir_all(home.path(folder)).unwrap();
        let folder = home.path(folder).canonicalize().unwrap().display().to_string();
        home.claude(id, &folder, &["a lantern", "a second lantern", "a third lantern", "more", "and more"]);
    }
    home
}

fn run(home: &Home, args: &[&str]) -> common::Run {
    let ask = home.write("ask.json", ASK);
    home.command(args).stdin(std::fs::File::open(ask).unwrap()).output().unwrap().into()
}

fn len(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

fn is_on(v: &Value, source: &str) -> bool {
    let all = v["sources"].as_array().unwrap();
    all.iter().find(|s| s["source"] == source).unwrap()["enabled"].as_bool().unwrap()
}

type Look = fn(&Value) -> [bool; 2];

#[test]
fn every_set_counts_wherever_it_stands() {
    let home = home();
    let own = home.path("").display().to_string();
    let open = format!("serve.only_under=[{:?}]", home.path("open").canonicalize().unwrap());
    // Each command with two settings, and whether its answer follows each of them.
    let commands: [(&[&str], [&str; 2], Look); 5] = [
        (&["search", "lantern", "--json"], ["search.limit=3", "search.hits=1"], |v| {
            let all = &v["conversations"];
            [len(all) == 3, len(&all[0]["hits"]) == 1]
        }),
        (&["show", "claude:one", "--json"], ["output.context=1", "name=box"], |v| {
            [len(&v["messages"]) == 3, v["host"] == "box"]
        }),
        (&["sources", "--json"], ["sources.claude.enabled=false", "sources.codex.enabled=false"], |v| {
            [!is_on(v, "claude"), !is_on(v, "codex")]
        }),
        (&["serve", "--home", &own], [&open, "serve.max_results=1"], |v| {
            let all = v["search"]["conversations"].as_array().unwrap();
            let is_open = |c: &Value| c["folder"].as_str().unwrap().ends_with("/open");
            [all.iter().all(is_open), all.len() == 1]
        }),
        (&["serve", "--home", &own], ["serve.sources=[\"codex\"]", "name=box"], |v| {
            [v["error"]["code"] == "nothing_to_search", true]
        }),
    ];
    let mut wrong = Vec::new();
    for (command, [a, b], look) in commands {
        let answer = |before: &[&str], after: &[&str]| {
            let args = [before, command, after].concat();
            let run = run(&home, &args);
            look(&serde_json::from_str(&run.out).unwrap_or_else(|e| panic!("{e}: {args:?}: {run:?}")))
        };
        assert!(!answer(&[], &[])[0], "{command:?}: {a} changes nothing");
        assert!(answer(&[], &["--set", a])[0] && answer(&["--set", a], &[])[0], "{command:?}: {a}");
        let (glued_a, glued_b) = (format!("--set={a}"), format!("--set={b}"));
        for (before, after) in [
            (&["--set", a, "--set", b][..], &[][..]),
            (&[], &["--set", a, "--set", b]),
            (&["--set", a], &["--set", b]),
            (&["--set", b], &["--set", a]),
            (&[&glued_a], &[&glued_b]),
            (&[&glued_b], &["--set", a]),
        ] {
            if answer(before, after) != [true, true] {
                wrong.push(format!("{before:?} {command:?} {after:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_last_set_of_a_setting_wins() {
    let home = home();
    let own = home.path("").display().to_string();
    let limit = |args: &[&str]| {
        let shown = home.run(args);
        assert_eq!(shown.code, 0, "{args:?}: {shown:?}");
        // Another section has a limit too.
        let mut search = shown.out.lines().skip_while(|l| !l.starts_with("[search]"));
        search.find(|l| l.starts_with("limit = ")).unwrap().to_owned()
    };
    let (three, four) = ("search.limit=3", "search.limit=4");
    for args in [
        &["--set", three, "--set", four, "config", "show"][..],
        &["--set", three, "config", "show", "--set", four],
        &["--set", three, "config", "--set", four, "show"],
        &["config", "--set", three, "show", "--set", four],
        &["config", "show", "--set", three, "--set", four],
    ] {
        assert!(limit(args).starts_with("limit = 4 "), "{args:?}: {}", limit(args));
    }

    // A list is replaced and not joined.
    let under = |name: &str| format!("serve.only_under=[{:?}]", home.path(name).canonicalize().unwrap());
    let (open, shut) = (under("open"), under("shut"));
    let found = |before: &[&str], after: &[&str]| {
        let out = run(&home, &[before, &["serve", "--home", &own], after].concat()).out;
        ["claude:one", "claude:three"].map(|name| out.contains(name))
    };
    assert_eq!(found(&[], &[]), [true, true]);
    assert_eq!(found(&["--set", &open], &["--set", &shut]), [false, true]);
    assert_eq!(found(&["--set", &shut], &["--set", &open]), [true, false]);
    assert_eq!(found(&["--set", &shut, "--set", &open], &["--set", "name=box"]), [true, false]);
}

#[test]
fn a_mistake_in_any_set_is_told_and_a_wording_is_no_set() {
    let home = home();
    let good = "search.limit=1";
    for args in [
        &["--set", "search.nothing=1", "search", "lantern", "--set", good][..],
        &["--set", good, "search", "lantern", "--set", "search.nothing=1"],
    ] {
        let run = home.run(args);
        assert!(run.code == 2 && run.err.contains("nothing"), "{args:?}: {run:?}");
    }
    let count = |args: &[&str]| len(&home.json(args)["conversations"]);
    assert_eq!(count(&["--set", good, "search", "--", "lantern", "--set", "no.such=1", "--config"]), 1);
    // The short form without the word `search`.
    assert_eq!(count(&["--set", good, "lantern", "--set", "search.hits=1"]), 1);
}

/// Only one file is read, so a rule in the other one would not count.
#[test]
fn a_config_on_both_sides_is_refused() {
    let home = home();
    let own = home.path("").display().to_string();
    let rule = home.write("rule.toml", "[serve]\nsources = [\"codex\"]\n").display().to_string();
    let open = home.write("open.toml", "[search]\nlimit = 3\n").display().to_string();
    let glued = format!("--config={rule}");
    let serve = &["serve", "--home", &own][..];
    for command in [&["search", "lantern"][..], &["show", "claude:one"], &["sources"], serve] {
        for (before, after) in [([&rule[..]], [&open[..]]), ([&open], [&rule])] {
            let args = [&["--config"], &before[..], command, &["--config"], &after].concat();
            let run = run(&home, &args);
            assert!(run.code == 2 && run.out.is_empty(), "{args:?}: {run:?}");
            assert!(run.err.contains("--config can be given only once"), "{run:?}");
        }
    }
    let twice = run(&home, &[&[&glued[..]], serve, &["--config", &open]].concat());
    assert!(twice.code == 2 && twice.err.contains("only once"), "{twice:?}");
    for args in [[&["--config", &rule], serve].concat(), [serve, &["--config", &rule]].concat()] {
        assert!(!run(&home, &args).out.contains("claude:one"), "{args:?}");
    }
}

/// These exist only after `serve`. In front of it, each one is an error and never lost.
#[test]
fn a_restriction_in_front_of_serve_is_an_error() {
    let home = home();
    let own = home.path("").display().to_string();
    let serve = ["serve", "--home", &own];
    assert!(run(&home, &serve).out.contains("claude:one"));
    for flag in [
        &["--exclude-file", "list.toml"][..],
        &["--strict"],
        &["--only-login", "a"],
        &["--login-of", "a.toml"],
        &["--only-under", "/w/shop"],
        &["--only-source", "codex"],
        &["--no-archive"],
        &["--no-subagents"],
        &["--no-hidden"],
        &["--hide-parents"],
        &["--max-seconds", "9"],
    ] {
        let run = run(&home, &[flag, &serve].concat());
        assert!(run.code == 2 && run.out.is_empty() && run.err.contains(flag[0]), "{flag:?}: {run:?}");
    }
}
