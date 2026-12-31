//! The words of a request that nobody wrote, when others of them were found.
mod common;
use common::Home;
use serde_json::{Value, json};

fn site() -> Home {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["the lantern is open", "the zorvalo overlay is wrong"]);
    home
}

fn hints(v: &Value) -> Value {
    v["hosts"][0]["coverage"].get("hints").cloned().unwrap_or(json!([]))
}

#[test]
fn a_word_that_no_conversation_has_is_named() {
    let home = site();
    let v = home.json(&["lantern", "Zeppelin", "zeppelin", "quokka"]);
    assert_eq!(v["hosts"][0]["coverage"]["warnings"], json!([]));
    let message = r#"no direct match for "zeppelin", "quokka""#;
    assert_eq!(hints(&v), json!([{"source": "search", "message": message, "count": 2}]));
    let run = home.run(&["lantern", "zeppelin", "quokka"]);
    assert_eq!(run.code, 0, "{run:?}");
    assert!(run.out.contains(&format!("NOTE: this computer: {message}\n")), "{run:?}");
    assert!(!run.out.contains("WARNING"), "{run:?}");
}

/// One rare word that is missing can be enough for no normal result. Then its name helps most.
#[test]
fn it_is_named_also_when_the_others_are_not_enough_for_a_result() {
    let home = site();
    let v = home.json(&["--set", "loose.below=0", "lantern zeppelin quokka"]);
    assert_eq!(v["conversations"], json!([]));
    assert_eq!(hints(&v)[0]["message"], r#"no direct match for "zeppelin", "quokka""#);
}

/// A script can take any text on stderr for a failure.
#[test]
fn a_hint_is_never_on_stderr() {
    let home = site();
    for args in [&["--json"][..], &["--format", "compact"], &["--set", "output.columns=ref"], &[]] {
        let run = home.run(&[args, &["lantern", "zeppelin"]].concat());
        assert_eq!((run.code, run.err.as_str()), (0, ""), "{args:?}: {run:?}");
    }
}

#[test]
fn no_word_is_named_when_everything_matches_or_nothing_does() {
    let home = site();
    // A slip of one letter is a match.
    for words in [&["lantern"][..], &["lantren", "overlay"], &["zeppelin"], &["zeppelin", "quokka"]] {
        let v = home.json(&[&["--set", "loose.below=0"], words].concat());
        assert_eq!(hints(&v), json!([]), "{words:?}: {v}");
    }
}

#[test]
fn an_unreadable_source_does_not_look_like_an_absent_word() {
    let home = site();
    home.write(".claude/projects/p/broken.jsonl", "not json\n");
    let v = home.json(&["lantern", "zeppelin"]);
    assert!(!v["conversations"].as_array().unwrap().is_empty());
    let warnings = v["hosts"][0]["coverage"]["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w["source"] == "claude"), "{v}");
    assert_eq!(hints(&v), json!([]), "{v}");
}
