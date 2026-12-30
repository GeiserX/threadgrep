//! A search that answers "no match" for one word of the request has to say which word: a
//! misspelling and an empty folder look the same otherwise. All names are invented.
mod common;
use common::Home;

fn site() -> Home {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["the lantern is open", "the zorvalo overlay is wrong"]);
    home
}

#[test]
fn a_word_that_no_conversation_has_is_named() {
    let home = site();
    let run = home.run(&["search", "lantern", "zeppelin", "--color", "never"]);
    assert!(run.out.contains("no conversation in this search has \"zeppelin\""), "{run:?}");
    assert!(!run.out.contains("no conversation in this search has \"lantern\""), "{run:?}");
}

#[test]
fn a_word_every_conversation_has_is_not_named() {
    let home = site();
    let run = home.run(&["search", "lantern", "--color", "never"]);
    assert!(!run.out.contains("no conversation in this search has"), "{run:?}");
}
