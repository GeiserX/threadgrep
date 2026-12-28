//! `threadgrep serve` with an exclusion list and a file that several threads check. All
//! names are invented.

mod common;
use common::Home;
use serde_json::{Value, json};
use std::time::Duration;

const SEARCH: &[u8] = br#"{"version": 1, "search": {"queries": ["lantern"], "limit": 100, "hits": 50}}"#;

fn record(role: &str, content: Value) -> String {
    json!({"type": role, "cwd": "/w/shop", "message": {"role": role, "content": content}}).to_string()
}

/// A record that belongs to no message, so that only the threads that listen see it.
fn aside(text: &str) -> String {
    json!({"type": "progress", "data": text}).to_string()
}

/// Several threads hide a file with a text that nobody can read when it changed less than
/// 2 seconds before. One thread has no need of that. So the files get old enough first.
fn wait_until_old() {
    std::thread::sleep(Duration::from_millis(2100));
}

fn store(records: &[String], rule: &str) -> Home {
    let home = Home::new();
    home.write(".claude/projects/p/long.jsonl", records.join("\n") + "\n");
    home.claude("short", "/w/shop", &["another lantern"]);
    home.write("exclude.toml", rule);
    home
}

fn answer(records: &[String], rule: &str) -> Value {
    answer_of(&store(records, rule))
}

/// The answer for this store, which must not depend on the number of threads.
fn answer_of(home: &Home) -> Value {
    let list = home.path("exclude.toml").display().to_string();
    let run = |threads: &str| {
        let threads = format!("search.threads={threads}");
        let run = home.serve_raw(&["--exclude-file", &list, "--set", &threads], SEARCH);
        assert_eq!(run.code, 0, "{run:?}");
        run.out
    };
    let one = run("1");
    for threads in ["2", "6", "30"] {
        assert_eq!(run(threads), one, "{threads} threads");
    }
    serde_json::from_str(&one).unwrap()
}

fn refs(v: &Value) -> Vec<&str> {
    let mut out: Vec<&str> =
        v["search"]["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    out.sort();
    out
}

#[test]
fn a_word_anywhere_in_a_long_file_hides_it() {
    const TERM: &str = "[[terms]]\nwords = [\"Juniper Bay\"]";
    let wool = "wool ".repeat(60_000);
    let plain = || {
        let mut records = vec![record("user", json!("a lantern in the cart"))];
        records.resize(24, aside(&wool));
        records
    };
    assert_eq!(refs(&answer(&plain(), TERM)), ["claude:long", "claude:short"]);
    for at in [1, 3, 4, 12, 23] {
        let mut records = plain();
        records[at] = aside(&format!("{wool} for Juniper Bay"));
        assert_eq!(refs(&answer(&records, TERM)), ["claude:short"], "record {at}");
    }
    // A record that is longer than what goes to a thread at once.
    let mut records = plain();
    records.push(aside(&format!("{}Juniper Bay {wool}", wool.repeat(4))));
    assert_eq!(refs(&answer(&records, TERM)), ["claude:short"]);
}

#[test]
fn a_word_in_a_long_conversation_hides_only_its_message() {
    const TERM: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"";
    let wool = "wool ".repeat(60_000);
    let say = |text: &str| record("user", json!(text));
    let mut records: Vec<String> = (0..24).map(|i| say(&format!("lantern {i} {wool}"))).collect();
    records[5] = say(&format!("lantern five {wool} for Juniper Bay"));
    records[23] = say("lantern last, for Juniper Bay");
    let found = answer(&records, TERM);
    assert_eq!(refs(&found), ["claude:long", "claude:short"]);
    let text = found.to_string();
    assert!(text.contains("lantern 4") && text.contains("lantern 22"), "{found:#}");
    assert!(!text.contains("lantern five") && !text.contains("lantern last"), "{found:#}");
}

/// A text with too many levels of escapes hides a conversation only while a rule still waits
/// for its word. Here the only rule was heard before, and does not count in this folder.
#[test]
fn a_text_that_nobody_can_read_counts_as_with_one_thread() {
    let term = |more: &str| format!("[[terms]]\nwords = [\"Juniper Bay\"]\nfolders = [\"/w/elsewhere\"]\n{more}");
    let deep = aside(&format!("hello %{}3Athere", "25".repeat(80)));
    let mut records = vec![record("user", json!("a lantern in the cart")), aside("Juniper Bay")];
    records.resize(24, aside(&"wool ".repeat(60_000)));
    records.push(deep.clone());
    let mut late = records.clone();
    late.swap(1, 24);
    let known = store(&records, &term(""));
    // The word comes only after it, or another rule still waits.
    let others = [store(&late, &term("")), store(&records, &term("[[terms]]\nwords = [\"walnut\"]\n"))];
    wait_until_old();
    assert_eq!(refs(&answer_of(&known)), ["claude:long", "claude:short"]);
    others.iter().for_each(|home| assert_eq!(refs(&answer_of(home)), ["claude:short"]));
}

/// A record of its own for the rules, which they hear at once while others still wait.
fn about(text: &str) -> String {
    json!({"type": "pr-link", "data": text}).to_string()
}

fn deep(levels: usize) -> String {
    format!("hello %{}3Athere", "25".repeat(levels))
}

/// The word is in a line that still waits for a thread when a record about the whole
/// conversation is heard.
#[test]
fn a_record_that_is_heard_at_once_does_not_overtake_the_lines_before_it() {
    const TERM: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\nfolders = [\"/w/elsewhere\"]\n";
    let wool = aside(&"wool ".repeat(100_000));
    let both = ["claude:long", "claude:short"];
    let mut cases = Vec::new();
    for levels in [62, 63, 64, 65, 80] {
        for record in [about, aside] {
            let mut records = vec![record_of("a lantern"), aside("Juniper Bay"), record(&deep(levels))];
            records.resize(12, wool.clone());
            cases.push((store(&records, TERM), &both[..], format!("{levels} levels")));
            // Before the word, a text that nobody can read hides the conversation.
            records.swap(1, 2);
            let want = if levels < 63 { &both[..] } else { &both[1..] };
            cases.push((store(&records, TERM), want, format!("{levels} levels, before the word")));
        }
    }
    wait_until_old();
    for (home, want, what) in cases {
        assert_eq!(refs(&answer_of(&home)), want, "{what}");
    }
}

fn record_of(text: &str) -> String {
    record("user", json!(text))
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_1dd1) >> 33) as usize % n
    }
}

/// Any order of messages, progress and records about the conversation, with words and with
/// texts near the limit of escapes. `THREADGREP_LONG_STORES` sets the number of stores.
#[test]
fn any_mix_of_records_counts_as_with_one_thread() {
    const BAY: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
    const WALNUT: &str = "[[terms]]\nwords = [\"walnut\"]\n";
    const ELSEWHERE: &str = "folders = [\"/w/elsewhere\"]\n";
    let count = std::env::var("THREADGREP_LONG_STORES").ok().and_then(|n| n.parse().ok()).unwrap_or(16);
    let (mut shown, mut hidden) = (0, 0);
    let files = 4;
    let make = |store: u64| {
        let mut r = Rng(0x51ab + store * 7919);
        let home = Home::new();
        for file in 0..files {
            let mut records: Vec<String> = (0..9).map(|_| aside(&"wool ".repeat(80_000 + r.below(40_000)))).collect();
            for _ in 0..3 + r.below(5) {
                let text = match r.below(8) {
                    0..=2 => "it is for Juniper Bay".into(),
                    3 => "a walnut".into(),
                    4..=6 => deep(61 + r.below(5)),
                    _ => format!("{} Juniper Bay", deep(61 + r.below(5))),
                };
                let kind = [record_of, aside, about][r.below(3)];
                // Most are close together, so that one is heard while another still waits.
                let near = if r.below(4) > 0 { 5 } else { records.len() };
                records.insert(r.below(near), kind(&text));
            }
            // In half of the files, the word is there before any text that nobody can read.
            if r.below(2) == 0 {
                records.insert(0, [record_of, aside][r.below(2)]("Juniper Bay"));
            }
            records.insert(r.below(3), record_of("a lantern in the cart"));
            home.write(&format!(".claude/projects/p/long-{file}.jsonl"), records.join("\n") + "\n");
        }
        let rules = match r.below(8) {
            0..=3 => format!("{BAY}{ELSEWHERE}"),
            4 => format!("{BAY}{ELSEWHERE}{WALNUT}"),
            5 => format!("{BAY}{ELSEWHERE}{WALNUT}{ELSEWHERE}"),
            6 => format!("{BAY}hide = \"messages\"\n{WALNUT}{ELSEWHERE}"),
            _ => format!("{BAY}hide = \"messages\"\n{ELSEWHERE}{WALNUT}{ELSEWHERE}"),
        };
        home.write("exclude.toml", rules.as_str());
        (store, home, rules)
    };
    // A few at a time, because each one has some megabytes.
    for first in (0..count).step_by(8) {
        let stores: Vec<_> = (first..count.min(first + 8)).map(make).collect();
        wait_until_old();
        for (store, home, rules) in stores {
            let list = home.path("exclude.toml").display().to_string();
            let run = |threads: usize| {
                let threads = format!("search.threads={threads}");
                home.serve_raw(&["--exclude-file", &list, "--set", &threads], SEARCH).out
            };
            let one = run(1);
            let found = refs(&serde_json::from_str(&one).unwrap()).len();
            (shown, hidden) = (shown + found, hidden + files - found);
            for threads in [2, 6, 30] {
                assert_eq!(run(threads), one, "store {store}, {threads} threads: {rules}");
            }
        }
    }
    assert!(shown.min(hidden) * 5 > count as usize, "the control: {shown} shown, {hidden} hidden");
}
