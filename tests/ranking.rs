//! What puts one conversation above another, and that each setting for it works.

mod common;
use common::{Home, claude};

/// The ids in the order of the results. All conversations are equally old.
fn order(home: &Home, args: &[&str]) -> Vec<String> {
    let v = home.json(args);
    let all = v["conversations"].as_array().unwrap();
    all.iter().map(|c| c["ref"].as_str().unwrap().replace("claude:", "")).collect()
}

/// Conversations of one message each. `said` holds the id, whether the agent
/// said it, and the text.
fn home(said: &[(&str, bool, &str)]) -> Home {
    let home = Home::new();
    for (id, agent, text) in said {
        let text = if *agent { claude("/w", &["hello", text]) } else { claude("/w", &[text]) };
        home.write(&format!(".claude/projects/p/{id}.jsonl"), text);
    }
    home
}

/// Without the setting the order is the other way round, because equal scores
/// are sorted by id.
fn first(home: &Home, query: &str, on: &str, off: &str) {
    assert_eq!(order(home, &[query])[0], on, "{query}");
    assert_eq!(order(home, &["--set", off, query])[0], "a", "{query} with {off}");
}

#[test]
fn the_exact_wording_comes_first() {
    let home = home(&[("a", false, "beds tomato paths"), ("b", false, "tomato beds paths")]);
    first(&home, "tomato beds", "b", "scoring.phrase_boost=1.0");
}

#[test]
fn your_own_message_comes_first() {
    let home = home(&[("a", true, "water the tomato"), ("b", false, "water the tomato")]);
    // The agent's message is later, so only the boost can put it second.
    first(&home, "tomato", "b", "scoring.user_boost=1.0");
}

#[test]
fn a_short_message_comes_first() {
    let long = format!("tomato {}", "some other words that go on ".repeat(200));
    let home = home(&[("a", false, &long), ("b", false, "tomato")]);
    first(&home, "tomato", "b", "scoring.length_penalty=0.0");
}

#[test]
fn the_rare_word_counts_more() {
    let home = home(&[("a", false, "shed roof"), ("b", false, "tomato roof")]);
    for i in 0..8 {
        home.claude(&format!("c{i}"), "/w", &["shed door"]);
    }
    assert_eq!(order(&home, &["shed tomato"])[0], "b");
}

#[test]
fn of_two_equal_matches_the_later_one_comes_first() {
    let home = home(&[("a", false, "tomato")]);
    home.write(".claude/projects/p/b.jsonl", claude("/w", &["tomato"]).replace("2030-01-02", "2030-01-03"));
    assert_eq!(order(&home, &["tomato"]), ["b", "a"]);
}

#[test]
fn a_typo_counts_less_than_the_word() {
    let home = home(&[("a", false, "the tomatto beds"), ("b", false, "the carrot beds")]);
    let score = |args: &[&str]| home.json(args)["conversations"][0]["score"].as_f64().unwrap();
    assert!(score(&["tomato"]) < score(&["--set", "scoring.typo_weight=1.0", "tomato"]));
}

#[test]
fn the_word_itself_comes_before_another_form() {
    let home = home(&[("a", false, "the deploy fails"), ("b", false, "the deploy failing")]);
    first(&home, "deploy failing now", "b", "scoring.form_weight=1.0");
    // The share decides whether it is a hit, and does not get smaller.
    let args = ["--set", "scoring.form_weight=0.1", "--set", "scoring.min_share=0.9", "deploy failing"];
    assert_eq!(order(&home, &args), ["b", "a"]);
}

#[test]
fn a_reply_can_supply_the_missing_detail() {
    let home = Home::new();
    home.claude("a", "/w", &["plant tomato beds", "use gravel"]);
    home.claude("b", "/w", &["plant tomato beds", "use compost"]);
    let query = "plant tomato beds compost";
    assert_eq!(order(&home, &["--set", "scoring.min_share=0.8", query]), ["b"]);
    assert_eq!(order(&home, &[query]), ["b", "a"]);
    assert_eq!(order(&home, &["--role", "user", query]), ["a", "b"]);
    assert_eq!(order(&home, &["--set", "scoring.context_weight=0", query]), ["a", "b"]);
}

#[test]
fn hidden_conversations_cannot_change_scores_or_order() {
    let home = Home::new();
    home.claude("a", "/w", &["plant tomato beds", "use gravel"]);
    home.claude("b", "/w", &["plant tomato beds", "use compost"]);
    let rules = home.write("rules.toml", "[[terms]]\nwords = ['quarry']\n");
    let search = |args: &[&str]| {
        let request = br#"{"version":1,"search":{"queries":["plant tomato beds compost"]}}"#;
        let (answer, code) = home.serve(args, request);
        assert_eq!(code, 0, "{answer}");
        answer["search"].clone()
    };
    let args = ["--exclude-file", rules.to_str().unwrap()];
    let before = search(&args);
    assert_eq!(before["conversations"].as_array().unwrap().len(), 2);
    assert_eq!(before["conversations"][0]["ref"], "claude:b");
    assert!(before["conversations"][0]["score"].as_f64().unwrap() > 0.0);
    for i in 0..8 {
        home.claude(&format!("extra{i}"), "/w", &["compost", "plant tomato compost for the quarry"]);
    }
    assert_eq!(search(&args), before);
    assert!(search(&[])["conversations"].as_array().unwrap().len() > 2);
}

#[test]
fn scattered_words_alone_are_not_a_match() {
    let home = Home::new();
    home.claude("a", "/w", &["tomato beds", "compost", "plant"]);
    assert!(order(&home, &["--set", "scoring.min_share=0.7", "plant tomato beds compost"]).is_empty());
}

#[test]
fn a_word_in_another_message_counts_once_and_keeps_its_form_weight() {
    let home = Home::new();
    home.claude("a", "/w", &["plant tomato beds", "mulching", "mulching"]);
    home.claude("b", "/w", &["plant tomato beds", "mulched", "done"]);
    first(&home, "plant tomato beds mulched", "b", "scoring.form_weight=1.0");
}
