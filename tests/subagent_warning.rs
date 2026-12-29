//! A search that leaves subagent transcripts out has to say so: a "no match" that never
//! looked at them is not a "no match". All names are invented.
mod common;
use common::Home;

fn site() -> Home {
    let home = Home::new();
    home.claude("s1", "/demo", &["the zorvalo overlay is wrong", "fixed the zorvalo overlay"]);
    home.write(
        ".claude/projects/p/s1/subagents/agent-beltro.jsonl",
        common::claude("/demo", &["check the marvera threshold", "the marvera threshold is 12"]),
    );
    home
}

#[test]
fn a_search_without_subagents_says_it_left_them_out() {
    let home = site();
    let run = home.run(&["search", "marvera threshold", "--color", "never"]);
    assert!(
        run.out.contains("subagents: left out") && run.out.contains("--subagents"),
        "a search that left subagents out has to say it: {run:?}"
    );
}

#[test]
fn a_search_that_asks_for_subagents_does_not_say_it() {
    let home = site();
    let run = home.run(&["search", "marvera threshold", "--subagents", "--color", "never"]);
    assert!(!run.out.contains("subagents: left out"), "nothing was left out: {run:?}");
}
