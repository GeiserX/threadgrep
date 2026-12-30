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
    assert!(run.out.contains("the first search skipped a linked subagent file"), "{run:?}");
    assert!(run.out.contains("--subagents"), "{run:?}");
    // Two files can belong to the same conversation.
    home.write(".claude/projects/q/s1.jsonl", common::claude("/w/shop", &["another copy"]));
    let v = home.json(&["marvera threshold"]);
    let warnings = v["hosts"][0]["coverage"]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{v}");
    assert_eq!(warnings[0]["source"], "subagents");
    assert_eq!(warnings[0]["count"], 2);
    assert!(v["hosts"][0]["coverage"]["weak"].get("warnings").is_none(), "{v}");
}

#[test]
fn a_search_that_asks_for_subagents_does_not_say_it() {
    let home = site();
    let run = home.run(&["search", "marvera threshold", "--subagents", "--color", "never"]);
    assert_eq!(run.code, 0, "{run:?}");
    assert!(!run.out.contains("subagents:"), "{run:?}");
    let v = home.json(&["recent"]);
    assert_eq!(v["hosts"][0]["coverage"]["warnings"], json!([]), "{v}");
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
        v["search"]["searched"]["warnings"].clone()
    };
    let with_file = [ask(false), ask(true)];
    std::fs::remove_file(home.path(".claude/projects/p/s1.jsonl")).unwrap();
    assert_eq!(with_file, [ask(false), ask(true)]);
    assert_eq!(with_file, [json!([]), json!([])]);
}
