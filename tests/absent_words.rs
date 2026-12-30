//! The first search can match only part of a request.
mod common;
use common::Home;
use serde_json::json;

fn site() -> Home {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["the lantern is open", "the zorvalo overlay is wrong"]);
    home
}

#[test]
fn a_word_that_no_conversation_has_is_named() {
    let home = site();
    let run = home.run(&["search", "lantern", "zeppelin", "--color", "never"]);
    assert_eq!(run.code, 0, "{run:?}");
    assert!(run.out.contains("the first search found no match for \"zeppelin\""), "{run:?}");
    assert!(!run.out.contains("no match for \"lantern\""), "{run:?}");
    assert!(!run.err.contains("zeppelin"), "{run:?}");
    let json = home.run(&["--json", "lantern", "zeppelin"]);
    assert_eq!(json.code, 0, "{json:?}");
    assert!(!json.err.contains("zeppelin"), "{json:?}");
    let columns = home.run(&["--set", "output.columns=ref", "lantern", "zeppelin"]);
    assert_eq!(columns.code, 0, "{columns:?}");
    assert!(!columns.out.contains("WARNING"), "{columns:?}");
    assert!(columns.err.contains("no match for \"zeppelin\""), "{columns:?}");
    let v = home.json(&["--limit", "1", "lantern", "Zeppelin", "zeppelin"]);
    assert_eq!(v["hosts"][0]["coverage"]["warnings"], json!([]));
    assert_eq!(
        v["hosts"][0]["coverage"]["hints"],
        json!([{
            "source": "search", "message": "the first search found no match for \"zeppelin\"", "count": 1
        }])
    );
}

#[test]
fn no_word_warning_when_everything_matches_or_nothing_does() {
    let home = site();
    for word in ["lantern", "zeppelin"] {
        let v = home.json(&["--set", "loose.below=0", word]);
        assert_eq!(v["conversations"].as_array().unwrap().len(), usize::from(word == "lantern"));
        assert!(v["hosts"][0]["coverage"].get("hints").is_none(), "{v}");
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
    assert!(v["hosts"][0]["coverage"].get("hints").is_none(), "{v}");
}
