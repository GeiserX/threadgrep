//! Only an unrestricted search can report skipped files.
mod common;
use common::Home;
use serde_json::json;

fn site() -> Home {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["the marvera threshold is 12"]);
    common::whole_t3(&home, "subagent");
    home
}

#[test]
fn a_search_without_subagents_says_it_left_them_out() {
    let home = site();
    let run = home.run(&["search", "marvera threshold", "--color", "never"]);
    assert!(run.out.contains("NOTE: this computer: skipped 1 linked subagent file. Use --subagents"), "{run:?}");
    // Two files can belong to the same conversation.
    home.write(".claude/projects/q/s1.jsonl", common::claude("/w/shop", &["another copy"]));
    let v = home.json(&["marvera threshold"]);
    let hints = v["hosts"][0]["coverage"]["hints"].as_array().unwrap();
    assert_eq!(hints.len(), 1, "{v}");
    assert_eq!(hints[0]["source"], "subagents");
    assert_eq!(hints[0]["count"], 2);
    assert_eq!(hints[0]["message"], "skipped 2 linked subagent files. Use --subagents to search them too");
    assert!(v["hosts"][0]["coverage"]["weak"].get("warnings").is_none(), "{v}");
}

/// It would stand below every search of somebody who uses subagents a lot.
#[test]
fn a_search_with_enough_results_does_not_say_it() {
    let home = site();
    let told = |args: &[&str]| {
        let v = home.json(&[args, &["lantern"]].concat());
        (v["conversations"].as_array().unwrap().len(), v["hosts"][0]["coverage"].get("hints").is_some())
    };
    for i in 1..=3 {
        home.claude(&format!("c{i}"), "/w/shop", &[&format!("lantern number {i}")]);
        assert_eq!(told(&[]), (i, i < 3));
    }
    assert_eq!(told(&["--limit", "2"]), (2, false));
}

#[test]
fn a_search_that_asks_for_subagents_does_not_say_it() {
    let home = site();
    let run = home.run(&["search", "marvera threshold", "--subagents", "--color", "never"]);
    assert_eq!(run.code, 0, "{run:?}");
    assert!(!run.out.contains("linked subagent"), "{run:?}");
    let v = home.json(&["recent"]);
    assert!(v["hosts"][0]["coverage"].get("hints").is_none(), "{v}");
}

#[test]
fn a_restricted_answer_does_not_reveal_hidden_files() {
    let home = site();
    home.claude("visible", "/w/shop", &["a lantern"]);
    let ask = |include| {
        let request = json!({"version": 1, "search": {"queries": ["lantern", "zeppelin"], "subagents": include}});
        let (v, code) = home.serve(&["--no-subagents"], request.to_string().as_bytes());
        assert_eq!(code, 0, "{v}");
        assert_eq!(v["search"]["conversations"].as_array().unwrap().len(), 1, "{v}");
        let coverage = &v["search"]["searched"];
        assert!(coverage.get("hints").is_none(), "{v}");
        coverage["warnings"].clone()
    };
    let with_file = [ask(false), ask(true)];
    std::fs::remove_file(home.path(".claude/projects/p/s1.jsonl")).unwrap();
    assert_eq!(with_file, [ask(false), ask(true)]);
    assert_eq!(with_file, [json!([]), json!([])]);
}

#[test]
fn folder_and_exclusion_rules_also_suppress_hints() {
    let home = site();
    let open = home.dir.path().canonicalize().unwrap();
    home.claude("visible", open.to_str().unwrap(), &["a lantern"]);
    let rules = "folders = [\"/w/shop\"]\n";
    let file = home.write("list.toml", rules);
    for args in [
        ["--only-under", open.to_str().unwrap()].as_slice(),
        &["--exclude-file", file.to_str().unwrap()],
        &["--allow-caller-rules"],
    ] {
        let mut request = json!({"version": 1, "search": {"queries": ["lantern", "zeppelin"]}});
        if args[0] == "--allow-caller-rules" {
            request["rules"] = rules.into();
        }
        let (v, code) = home.serve(args, request.to_string().as_bytes());
        assert_eq!(code, 0, "{args:?}: {v}");
        assert_eq!(v["search"]["conversations"].as_array().unwrap().len(), 1, "{args:?}: {v}");
        assert!(v["search"]["searched"].get("hints").is_none(), "{args:?}: {v}");
    }
}

/// Each kind of rule alone. The search without rules shows that there is something to say.
#[test]
fn every_kind_of_restriction_suppresses_hints() {
    let home = site();
    let open = home.dir.path().canonicalize().unwrap().display().to_string();
    home.claude("visible", &open, &["a lantern"]);
    let ask = json!({"version": 1, "search": {"queries": ["lantern", "zeppelin"]}}).to_string();
    for (args, expected) in [
        (&[][..], 2),
        (&["--only-source", "claude"], 0),
        (&["--no-archive"], 0),
        (&["--no-hidden"], 0),
        (&["--no-subagents"], 0),
        (&["--only-under", &open], 0),
    ] {
        let (v, code) = home.serve(args, ask.as_bytes());
        assert_eq!((code, v["search"]["conversations"].as_array().unwrap().len()), (0, 1), "{args:?}: {v}");
        let hints = v["search"]["searched"]["hints"].as_array().map_or(0, Vec::len);
        assert_eq!(hints, expected, "{args:?}: {v}");
    }
}
