//! What puts one conversation above another, and that each setting for it works.

mod common;
use common::{Home, claude, whole_t3};

/// The ids in the order of the results. All conversations are equally old.
/// The order of the normal results.
fn order(home: &Home, args: &[&str]) -> Vec<String> {
    let v = home.json(&[&["--set", "loose.below=0"], args].concat());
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
    let query = ["--set", "scoring.min_share=0.7", "plant tomato beds compost"];
    assert!(order(&home, &query).is_empty());
    // At most a guess, and marked as one.
    let v = home.json(&query);
    let all = v["conversations"].as_array().unwrap();
    assert!(all.len() == 1 && all[0]["weak"] == true, "{v:#}");
}

#[test]
fn a_word_in_another_message_counts_once_and_keeps_its_form_weight() {
    let home = Home::new();
    home.claude("a", "/w", &["plant tomato beds", "mulching", "mulching"]);
    home.claude("b", "/w", &["plant tomato beds", "mulched", "done"]);
    first(&home, "plant tomato beds mulched", "b", "scoring.form_weight=1.0");
}

#[test]
fn a_small_visible_store_keeps_the_weight_of_rare_words() {
    let home = Home::new();
    home.claude("a", "/w", &["lavender planter"]);
    home.claude("b", "/w", &["garden"; 4]);
    home.claude("c", "/w", &["tomato"; 4]);
    let rules = home.write("rules.toml", "[[terms]]\nwords = ['quarry']\n");
    let guarded = ["--exclude-file", rules.to_str().unwrap()];
    let search = |args: &[&str], min: f64| {
        let req = serde_json::json!({"version":1,"search":{
            "queries":["lavender plamter garden tomato onion"], "scoring":{"min_share":min}
        }});
        let run = home.serve_raw(args, req.to_string().as_bytes());
        assert_eq!(run.code, 0, "{run:?}");
        run.out
    };
    let hits = |out: &str| serde_json::from_str::<serde_json::Value>(out).unwrap()["search"]["conversations"].clone();
    let local = hits(&search(&[], 0.4));
    assert_eq!(local[0]["ref"], "claude:a");
    let before = search(&guarded, 0.4);
    let loose = search(&guarded, 0.0);
    assert_eq!(hits(&loose)[0]["ref"], "claude:a");
    for i in 0..40 {
        home.claude(&format!("hidden{i}"), "/w", &["lavender plamter garden tomato onion quarry"]);
    }
    for (cutoff, expected) in [(0.4, &before), (0.0, &loose)] {
        assert_eq!(&search(&guarded, cutoff), expected);
    }
    assert_eq!(hits(&before), local);
}

#[test]
fn a_rare_word_can_carry_a_short_guarded_query() {
    // This is about the weights of the normal results.
    const NORMAL: [&str; 2] = ["--set", "loose.below=0"];
    let mut lost = Vec::new();
    for size in [2, 5, 7] {
        let home = Home::new();
        home.claude("answer", "/w", &["lavender"]);
        // The other two words recur, but never together in one message.
        for i in 1..size {
            let messages = ["garden", "tomato"].repeat(if size == 2 { 4 } else { 1 });
            home.claude(&format!("other{i}"), "/w", &messages);
        }
        let rules = home.write("rules.toml", "[[terms]]\nwords = ['quarry']\n");
        let args = ["--exclude-file", rules.to_str().unwrap()];
        let search = |args: &[&str], cutoff: f64| {
            let request = serde_json::json!({"version":1,"search":{
                "queries":["lavender garden tomato"],"scoring":{"min_share":cutoff}
            }});
            let (answer, code) = home.serve(&[args, &NORMAL].concat(), request.to_string().as_bytes());
            assert_eq!(code, 0, "{answer}");
            answer["search"]["conversations"].clone()
        };
        let local = search(&[], 0.4);
        assert_eq!(local.as_array().unwrap().len(), 1);
        assert_eq!(local[0]["ref"], "claude:answer");
        let loose = search(&args, 0.0);
        assert_eq!(loose.as_array().unwrap().len(), size);
        assert_eq!(loose[0]["ref"], "claude:answer");
        assert!(search(&args, 0.6).as_array().unwrap().is_empty());
        let before = search(&args, 0.4);
        for i in 0..10 {
            home.claude(&format!("hidden{i}"), "/w", &["quarry lavender"; 4]);
        }
        assert_eq!(search(&args, 0.4), before);
        if before != local {
            lost.push(size);
        }
    }
    assert!(lost.is_empty(), "different answers with {lost:?} visible conversations");
}

/// The second try starts when fewer than 30 conversations passed. Neither that nor the
/// number of messages it counts may tell that something is hidden.
#[test]
fn hidden_conversations_do_not_decide_about_the_second_try() {
    let query = "lavender garden tomato";
    let rules = "[[terms]]\nwords = ['quarry']\n[[terms]]\nwords = ['pebble']\nhide = 'messages'\n";
    let mut found = Vec::new();
    for visible in [10, 28, 29, 30, 31, 60] {
        let home = Home::new();
        let rules = home.write("rules.toml", rules);
        // Only the second try finds this one.
        home.claude("answer", "/w", &["lavender"]);
        for i in 1..visible {
            home.claude(&format!("v{i:02}"), "/w", &["garden tomato"]);
        }
        let search = || {
            let request = serde_json::json!({"version":1,"search":{
                "queries":[query],"limit":10,"scoring":{"min_share":0.5}
            }});
            let run = home.serve_raw(&["--exclude-file", rules.to_str().unwrap()], request.to_string().as_bytes());
            assert_eq!(run.code, 0, "{run:?}");
            run.out
        };
        let before = search();
        found.push(before.contains("claude:answer"));
        // Some rank above everything visible, and some below. Only the full check finds
        // the word, so all of them are candidates until then.
        for i in 0..35 {
            for (name, text) in [(format!("best{i}"), query), (format!("last{i}"), "garden")] {
                home.claude(&name, "/w", &[text]);
                home.write(&format!(".claude/projects/p/{name}/tool-results/a.txt"), "quarry");
            }
        }
        assert_eq!(search(), before, "{visible} visible, whole conversations hidden");
        home.claude("v01", "/w", &[&["garden tomato"][..], &["pebble garden"; 200]].concat());
        assert_eq!(search(), before, "{visible} visible, messages hidden");
    }
    assert_eq!(found, [true, true, true, false, false, false], "where the second try ends");
}

/// Conversations that are all about a common word, and one that answers a long wording in part.
fn with_a_common_word() -> Home {
    let home = Home::new();
    for i in 0..45 {
        home.claude(&format!("c{i:02}"), "/w", &["report"]);
        home.claude(&format!("o{i:02}"), "/w", &["ordinary"]);
    }
    let said = claude("/w", &["hello", "the harbour crane stopped, because the storm flooded its motor"]);
    home.write(".claude/projects/p/x.jsonl", said);
    home
}

/// Hides the folder of a conversation, or a word that only the output of a tool has. The search
/// finds out about the second one after it has chosen what to check.
const RULES: &str = "folders = [\"/w/shut\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\n";

fn hidden_word() -> String {
    let content = serde_json::json!([{"type": "tool_result", "tool_use_id": "c", "content": "Juniper Bay"}]);
    let line = serde_json::json!({"type": "user", "cwd": "/w", "timestamp": "2030-01-02T10:40:00.000Z",
        "message": {"role": "user", "content": content}});
    format!("{line}\n")
}

const LONG: &str = "harbour crane stopped storm cable engineer";

/// What `serve` answers with rules that hide nothing of it.
fn guarded(home: &Home, queries: &[&str]) -> Vec<(String, f64)> {
    let rules = home.write("list.toml", RULES).display().to_string();
    let ask = serde_json::json!({"version": 1, "search": {"queries": queries}});
    let (v, _) = home.serve(&["--exclude-file", &rules, "--set", "loose.below=0"], ask.to_string().as_bytes());
    scores(&v["search"])
}

fn plain(home: &Home, queries: &[&str]) -> Vec<(String, f64)> {
    scores(&home.json(&[&["--set", "loose.below=0"], queries].concat()))
}

fn scores(v: &serde_json::Value) -> Vec<(String, f64)> {
    let all = v["conversations"].as_array().unwrap();
    let one = |c: &serde_json::Value| (c["ref"].as_str().unwrap().replace("claude:", ""), c["score"].as_f64().unwrap());
    all.iter().map(one).collect()
}

/// All of a wording of one common word is in many conversations.
#[test]
fn a_common_word_as_a_wording_does_not_hide_the_better_one() {
    let home = with_a_common_word();
    for ask in [plain, guarded] {
        let alone = ask(&home, &[LONG]);
        assert_eq!(alone[0].0, "x");
        for queries in [&["report", LONG][..], &[LONG, "report"], &["report", LONG, "report", LONG]] {
            let all = ask(&home, queries);
            assert_eq!(all[0], alone[0], "{queries:?}");
            assert_eq!(all.len(), 10, "the others are still there");
        }
        assert_eq!(ask(&home, &["report", LONG]), ask(&home, &[LONG, "report", LONG]), "order and repetition");
    }
}

/// How rare it is decides, and not how short the wording is.
#[test]
fn a_rare_name_as_a_wording_keeps_its_score() {
    let home = with_a_common_word();
    home.claude("m", "/w", &["is moonraker up again"]);
    home.claude("n", "/w", &["what probe-07.yaml does"]);
    for ask in [plain, guarded] {
        for name in ["moonraker", "probe-07.yaml"] {
            let alone = ask(&home, &[name]);
            assert_eq!(alone.len(), 1);
            for queries in [[name, LONG], [LONG, name]] {
                let all = ask(&home, &queries);
                assert!(all.contains(&alone[0]), "{queries:?}: {all:?} {alone:?}");
            }
        }
    }
}

/// A name in a file that somebody works on all day is no rare word any more. With rules, what
/// was checked is too little to tell.
#[test]
fn a_name_in_many_messages_keeps_its_score_with_rules() {
    let home = with_a_common_word();
    for i in 0..40 {
        home.claude(&format!("m{i:02}"), "/w", &["probe-07.yaml"]);
    }
    let alone = guarded(&home, &["probe-07.yaml"]);
    let both = guarded(&home, &["probe-07.yaml", LONG]);
    assert_eq!(alone[..9], both[..9]);
}

/// Wordings with about the same content are compared as before.
#[test]
fn short_wordings_keep_their_scores() {
    let home = home(&[
        ("a", false, "tomato beds"),
        ("b", false, "shed roof"),
        ("c", true, "tomato paths"),
        ("d", false, "nothing"),
        ("e", false, "nothing"),
        ("f", false, "nothing"),
    ]);
    for ask in [plain, guarded] {
        let (one, two) = (ask(&home, &["tomato"]), ask(&home, &["shed"]));
        let all = ask(&home, &["tomato", "shed"]);
        assert!(one.len() == 2 && two.len() == 1 && all.len() == 3);
        assert!(one.iter().chain(&two).all(|c| all.contains(c)), "{all:?} {one:?} {two:?}");
    }
}

/// How rare a word is comes from what may be shown, so a hidden conversation changes nothing.
#[test]
fn hidden_conversations_do_not_change_what_a_wording_counts() {
    let (home, twin) = (with_a_common_word(), with_a_common_word());
    for i in 0..60 {
        let said = ["report harbour crane", "the moonraker report", "storm cable engineer stopped"][i % 3];
        home.claude(&format!("h{i:02}"), "/w/shut", &[said, said]);
    }
    let mut thin = 0;
    for queries in [&["report", LONG][..], &["harbour", LONG], &["moonraker", "report"], &["storm", "report", LONG]] {
        let all = guarded(&home, queries);
        assert_eq!(all, guarded(&twin, queries), "{queries:?}");
        thin += usize::from(all[0].0 == "x" && all.len() > 1 && all[1].1 < all[0].1);
    }
    assert!(thin > 1, "the control: {thin}");
}

/// With rules only conversations with a hit are checked, and each word is common among those.
#[test]
fn a_word_is_not_taken_for_a_common_one_because_of_the_rules() {
    let home = Home::new();
    for i in 0..10 {
        home.claude(&format!("a{i}"), "/w", &["tomato"]);
    }
    home.claude("b", "/w", &["shed"]);
    for i in 0..60 {
        home.claude(&format!("o{i:02}"), "/w", &["ordinary"]);
    }
    let (one, all) = (guarded(&home, &["tomato"]), guarded(&home, &["tomato", "shed"]));
    assert!(all.len() == 10 && all.iter().all(|c| c.0 == "b" || c.1 == one[0].1), "{all:?} {one:?}");
}

/// Nobody wrote the other word, so there is nothing to compare with.
#[test]
fn a_wording_that_finds_nothing_changes_no_score() {
    let home = Home::new();
    for i in 0..12 {
        home.claude(&format!("c{i:02}"), "/w", &["fence"]);
    }
    home.claude("d", "/w", &["ordinary"]);
    for ask in [plain, guarded] {
        for other in ["giraffe", "giraffe volcano trumpet teapot"] {
            assert_eq!(ask(&home, &["fence", other]), ask(&home, &["fence"]), "{other}");
        }
    }
}

/// With rules the check ends after a round of candidates. That a word was not among them is no
/// proof that nobody wrote it, also when the last round was full.
#[test]
fn a_wording_that_finds_nothing_changes_no_score_where_a_round_ends() {
    let home = Home::new();
    home.claude("other", "/w", &["ordinary"]);
    let rules = home.write("rules.toml", RULES).display().to_string();
    let ask = |queries: &[&str], limit: u32| {
        let ask = serde_json::json!({"version": 1, "search": {"queries": queries, "limit": limit}});
        let (v, _) = home.serve(&["--exclude-file", &rules, "--set", "loose.below=0"], ask.to_string().as_bytes());
        scores(&v["search"])
    };
    let mut there = 0;
    for count in [29, 30, 31, 59, 60, 61, 90, 100] {
        for i in there..count {
            home.claude(&format!("c{i:03}"), "/w", &["fence"]);
        }
        there = count;
        for limit in [1, 10, 11, 20] {
            let alone = ask(&["fence"], limit);
            assert_eq!(alone.len(), limit as usize);
            for more in ["giraffe volcano trumpet teapot", "giraffe"] {
                assert_eq!(ask(&["fence", more], limit), alone, "{count} {limit} {more}");
            }
        }
    }
}

/// A few numbers that are the same in each run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }

    fn one<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }
}

/// Wordings of which something is found in `any_store`, some only in part or in another form.
const THERE: &[&str] = &[
    "fence",
    "E0609",
    "report",
    "probe-07.yaml",
    "harbour crane stopped storm cable engineer",
    "fence reason",
    "harbour",
    "factura",
    "crane reports",
    "lighthouse",
];
/// Words that nobody wrote. Two are other forms of a common word that nobody wrote either.
const NOWHERE: &[&str] = &[
    "giraffe volcano trumpet teapot",
    "giraffe",
    "unheardF3.vue",
    "reasons giraffe",
    "giraffe volcanoes E7777 teapotLid trumpets",
    "reasons",
];
/// These are only in hidden conversations.
const HIDDEN: &[&str] = &["moonraker", "moonraker walrus submarine periscope", "glacier-9.toml walrus"];

/// Words for wordings that share some with others. A wording of these can find nothing alone and
/// still have a word that is all over the store.
const WORDS: &[&str] = &[
    "fence",
    "E0609",
    "report",
    "harbour",
    "crane",
    "storm",
    "invoice",
    "invoices",
    "invocxe",
    "factura",
    "printer",
    "printers",
    "lighthouse",
    "decision",
    "tools",
    "probe-07.yaml",
    "giraffe",
    "volcano",
    "trumpet",
    "teapot",
    "reason",
    "reasons",
    "moonraker",
    "walrus",
    "submarine",
    "zanzibar",
];

fn any_wording(dice: &mut Dice) -> String {
    match dice.below(6) {
        0 => dice.one(THERE).into(),
        1 => dice.one(NOWHERE).into(),
        2 => dice.one(HIDDEN).into(),
        // Nobody wrote most of it.
        3 => format!("{} {}", dice.one(THERE), NOWHERE[0]),
        _ => (0..1 + dice.below(6)).map(|_| dice.one(WORDS)).collect::<Vec<_>>().join(" "),
    }
}

fn any_store(dice: &mut Dice) -> Home {
    let home = Home::new();
    let write = |dice: &mut Dice, id: String, folder: &str, text: &str| {
        let pad = " pad".repeat([0, 0, 0, 3, 40, 430][dice.below(6)]);
        let (day, text) = (1 + dice.below(25), format!("{text}{pad}"));
        let folder = format!("{folder}{}", ["", "", "", "", "/harbour-tools", "/fence"][dice.below(6)]);
        let mut said = match dice.below(4) {
            0 => claude(&folder, &["hello", &text]),
            1 => claude(&folder, &[&text, "ordinary", dice.one(WORDS)]),
            _ => claude(&folder, &[&text]),
        };
        if dice.below(8) == 0 {
            said += &format!("{}\n", serde_json::json!({"type": "ai-title", "aiTitle": dice.one(WORDS)}));
        }
        if dice.below(8) == 0 {
            let call = serde_json::json!([{"type": "tool_use", "id": "c", "name": "Bash",
                "input": {"command": dice.one(WORDS)}}]);
            let line = serde_json::json!({"type": "assistant", "cwd": folder, "timestamp": "2030-01-02T10:30:00.000Z",
                "message": {"role": "assistant", "content": call}});
            said += &format!("{line}\n");
        }
        if id.starts_with('s') && dice.below(2) == 0 {
            said = said.replace("/w/shut", "/w") + &hidden_word();
        }
        let dated = |said: String| said.replace("2030-01-02", &format!("2030-01-{day:02}"));
        home.write(&format!(".claude/projects/p/{id}.jsonl"), dated(said));
        if dice.below(12) == 0 {
            // Several conversations have a subagent with the same id. A hidden one with such an id
            // would close the others too.
            let name = if folder.starts_with("/w/shut") { "agent-3" } else { ["agent-1", "agent-2"][dice.below(2)] };
            let said = claude(&folder, &[dice.one(WORDS), dice.one(THERE)]);
            home.write(&format!(".claude/projects/p/{id}/subagents/{name}.jsonl"), dated(said));
        }
    };
    // The numbers are around those where a round of checks ends.
    for i in 0..[3, 9, 29, 31, 45, 70, 95][dice.below(7)] {
        write(dice, format!("f{i:03}"), "/w", &format!("fence {i}"));
    }
    for (name, text) in [
        ("e", "E0609"),
        ("r", "the report"),
        ("p", "open probe-07.yaml"),
        ("h", "the harbour crane stopped, because the storm flooded it"),
        ("w", "harbour lighthouse"),
        ("i", "the invoice is late"),
        ("x", "invocxe"),
        ("g", "printing"),
        ("o", "ordinary"),
    ] {
        for i in 0..[0, 1, 4, 5, 12, 35][dice.below(6)] {
            write(dice, format!("{name}{i:03}"), "/w", text);
        }
    }
    for i in 0..[0, 2, 40][dice.below(3)] {
        let text = dice.one(&["moonraker", "walrus submarine", "moonraker fence", "glacier-9.toml E0609 walrus"]);
        write(dice, format!("s{i:03}"), "/w/shut", text);
    }
    home
}

/// A wording that finds nothing alone changes nothing: not the results, not their order and not
/// their scores, also when it shares words with the others. With rules this is an estimate for a
/// wording that has just about enough of its words, because the exact answer costs many checks.
/// But it never depends on hidden conversations. Set `THREADGREP_STORES` for more stores.
#[test]
fn a_wording_that_finds_nothing_changes_no_result_of_any_store() {
    let stores = std::env::var("THREADGREP_STORES").ok().and_then(|n| n.parse().ok()).unwrap_or(24);
    let first = std::env::var("THREADGREP_FIRST_STORE").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    let (mut wrong, mut near) = (Vec::new(), Vec::new());
    let (mut plain, mut guarded) = (0, 0);
    for seed in first..first + stores {
        let mut dice = Dice(0x9e37_79b9_7f4a_7c15 ^ ((seed + 1) * 0x1_0000_01b3));
        let home = any_store(&mut dice);
        let list = home.write("rules.toml", RULES).display().to_string();
        let ask = |queries: &[String], threads: usize, (way, below, more, limit): (usize, usize, bool, usize)| {
            let (threads, below) = (format!("search.threads={threads}"), format!("loose.below={below}"));
            let set = ["--set", &threads, "--set", &below];
            if way == 0 {
                let more: &[&str] = if more { &["--subagents", "--include-hidden"] } else { &[] };
                let queries: Vec<&str> = queries.iter().map(String::as_str).collect();
                let v = home.json(&[more, &set, &["--limit", &limit.to_string(), "--"], &queries].concat());
                assert!(v["conversations"].is_array(), "{v}");
                return v["conversations"].clone();
            }
            let ask = serde_json::json!({"version": 1, "search":
                {"queries": queries, "limit": limit, "subagents": more, "hidden": more}});
            let rules: &[&str] = if way > 1 { &["--exclude-file", &list] } else { &[] };
            let (v, _) = home.serve(&[rules, &set].concat(), ask.to_string().as_bytes());
            assert!(v["search"]["conversations"].is_array(), "{v}");
            v["search"]["conversations"].clone()
        };
        let mut told = Vec::new();
        for limit in [1, 9, 10, 11, 20] {
            // With rules more can go wrong, so there are more of those.
            let how = (dice.below(4), [0, 3, 3][dice.below(3)], dice.below(3) == 0, limit);
            let is_guarded = how.0 > 1;
            let all: Vec<String> = (0..2 + dice.below(3)).map(|_| any_wording(&mut dice)).collect();
            let answer = ask(&all, 1, how);
            for threads in [2, 4, 8] {
                if ask(&all, threads, how) != answer {
                    wrong.push(format!("store {seed}, {threads} threads: {how:?} {all:?}"));
                }
            }
            let finds = |q: &&String| ask(std::slice::from_ref(*q), 1, how).as_array().is_some_and(|a| !a.is_empty());
            let some: Vec<String> = all.iter().filter(finds).cloned().collect();
            if some.len() < all.len() && !some.is_empty() {
                *(if is_guarded { &mut guarded } else { &mut plain }) += 1;
                let without = ask(&some, 1, how);
                if without != answer {
                    let top = |v: &serde_json::Value| -> Vec<_> { (0..3).map(|i| v[i]["ref"].clone()).collect() };
                    let is_top = top(&without) != top(&answer);
                    let what = format!("store {seed}: {how:?} {all:?} without {some:?}, in the first three: {is_top}");
                    (if is_guarded { &mut near } else { &mut wrong }).push(what);
                }
            }
            if is_guarded {
                told.push((all, how, answer));
            }
        }
        // The same without the hidden conversations.
        for file in std::fs::read_dir(home.path(".claude/projects/p")).unwrap().map(|file| file.unwrap().path()) {
            if file.file_name().unwrap().to_str().unwrap().starts_with('s') {
                if file.is_dir() { std::fs::remove_dir_all(file).unwrap() } else { std::fs::remove_file(file).unwrap() }
            }
        }
        for (all, how, answer) in told {
            if ask(&all, 1, how) != answer {
                wrong.push(format!("store {seed}, hidden ones count: {how:?} {all:?}"));
            }
        }
    }
    println!("{plain} without rules, {guarded} with rules, {} of these differ:\n{}", near.len(), near.join("\n"));
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong[..wrong.len().min(20)].join("\n"));
    assert!(plain * 2 > stores && guarded * 2 > stores, "the control: {plain} {guarded}");
    assert!(near.len() as u64 * 10 <= guarded.max(20), "{} of {guarded}:\n{}", near.len(), near.join("\n"));
}

/// One word that it shares with the others is no reason to look at such a wording.
#[test]
fn a_wording_with_a_shared_word_that_finds_nothing_changes_nothing() {
    let home = Home::new();
    let write = |id: String, day: usize, text: &str| {
        let said = claude("/w", &[text]).replace("2030-01-02", &format!("2030-01-{day:02}"));
        home.write(&format!(".claude/projects/p/{id}.jsonl"), said);
    };
    (0..70).for_each(|i| write(format!("f{i:02}"), 1 + i % 25, &format!("fence {i}")));
    (0..4).for_each(|i| write(format!("m{i}"), 1, &format!("E0609{}", " pad".repeat(if i == 3 { 430 } else { 0 }))));
    // The rules hide these.
    let said = ["moonraker walrus submarine periscope", "fence E0609 zanzibar"];
    home.write(".claude/projects/p/s0.jsonl", claude("/w/shut", &said));
    (1..3)
        .for_each(|i| _ = home.write(&format!(".claude/projects/p/s{i}.jsonl"), claude("/w", &said) + &hidden_word()));
    for (ask, has_rules) in [(plain as fn(&Home, &[&str]) -> _, false), (guarded, true)] {
        for other in [
            "giraffe volcano trumpet teapot",
            "fence giraffe volcano trumpet teapot",
            "E0609 giraffe volcano trumpet teapot",
            "E0609 fence giraffe volcano trumpet teapot",
            "moonraker walrus submarine periscope",
            "zanzibar periscope submarine",
        ] {
            if !has_rules && !other.contains("giraffe") {
                continue;
            }
            assert!(ask(&home, &[other]).is_empty());
            let alone = ask(&home, &["fence", "E0609"]);
            assert_eq!(alone.len(), 10);
            for all in [&["fence", "E0609", other][..], &[other, "fence", other, "E0609"]] {
                assert_eq!(ask(&home, all), alone, "{all:?}");
            }
        }
    }
}

/// The whole answer for these wordings, with rules or without.
fn answer(home: &Home, is_guarded: bool, more: serde_json::Value, queries: &[&str]) -> serde_json::Value {
    if !is_guarded {
        return home.json(queries)["conversations"].clone();
    }
    let rules = home.write("rules.toml", RULES).display().to_string();
    let mut ask = serde_json::json!({"version": 1, "search": {"queries": queries}});
    ask["search"].as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    home.serve(&["--exclude-file", &rules], ask.to_string().as_bytes()).0["search"]["conversations"].clone()
}

/// Nothing alone, but each has a word of the texts below.
const PARTS: [&str; 2] = ["harbour giraffe volcano trumpet teapot", "giraffe volcano harbour teapot trumpet walrus"];

/// When only the title or the folder has a word, the shown message depends on that wording alone.
#[test]
fn a_word_of_another_wording_does_not_change_what_a_title_or_a_folder_shows() {
    let long = "ordinary".repeat(60);
    let texts: [&[&str]; 4] = [
        // As long as the first one, shorter, and longer.
        &["ordinary", "ok", "harbour."],
        &["ordinary", "ok", "harbour"],
        &["ordinary", "ok", "the old harbour is here"],
        &[&long, "ok", "harbour"],
    ];
    for (folder, title) in [("/w", "invoice"), ("/w/invoice", "nothing")] {
        for said in texts {
            let home = Home::new();
            let title = serde_json::json!({"type": "ai-title", "aiTitle": title});
            home.write(".claude/projects/p/a.jsonl", claude(folder, said) + &format!("{title}\n"));
            for is_guarded in [false, true] {
                let ask = |queries: &[&str]| answer(&home, is_guarded, serde_json::json!({}), queries);
                let alone = ask(&["factura"]);
                assert_eq!(alone.as_array().unwrap().len(), 1, "{folder}");
                for part in PARTS {
                    assert!(ask(&[part]).as_array().unwrap().is_empty());
                    assert_eq!(ask(&["factura", part]), alone, "{folder} {said:?}");
                    assert_eq!(ask(&[part, "factura"]), alone, "{folder} {said:?}");
                }
            }
        }
    }
}

/// Two subagents have the same id, and only the request finds out about the second one.
#[test]
fn a_wording_that_finds_nothing_makes_no_name_longer() {
    let home = Home::new();
    for (i, text) in ["the invoice", "the harbour"].iter().enumerate() {
        let id = format!("00000000-aaaa-4bbb-8ccc-00000000000{i}");
        home.claude(&id, "/w", &["ordinary"]);
        home.write(&format!(".claude/projects/p/{id}/subagents/agent-x.jsonl"), claude("/w", &[text]));
    }
    let ask = |queries: &[&str]| answer(&home, true, serde_json::json!({"subagents": true}), queries);
    let alone = ask(&["invoice"]);
    assert_eq!(alone[0]["ref"], "claude:agent-x");
    assert_eq!(ask(&["invoice", PARTS[0]]), alone);
    assert!(ask(&["invoice", "harbour"])[0]["ref"].as_str().unwrap().starts_with("claude:agent-x~"));
}

/// A subagent stands for the conversation that started it, whose folder does not have the words.
#[test]
fn a_wording_that_only_the_folder_of_a_subagent_has_changes_nothing() {
    let home = Home::new();
    (0..70).for_each(|i| _ = home.claude(&format!("f{i:02}"), "/w", &[&format!("factura {i}")]));
    let id = "00000000-aaaa-4bbb-8ccc-000000000001";
    home.claude(id, "/w", &["ordinary"]);
    let text = claude("/w/lighthouse-crane", &["ordinary"]);
    let line = text.replace("\"type\"", &format!("\"sessionId\":\"{id}\",\"isSidechain\":true,\"type\""));
    home.write(&format!(".claude/projects/p/{id}/subagents/agent-x.jsonl"), line);
    let ask = |queries: &[&str]| home.json(queries)["conversations"].clone();
    let folder = home.json(&["--subagents", "lighthouse crane"]);
    assert_eq!(folder["conversations"][0]["ref"], "claude:agent-x", "the control: {folder:#}");
    assert!(ask(&["lighthouse crane"]).as_array().unwrap().is_empty());
    let alone = ask(&["invoice"]);
    assert_eq!(alone.as_array().unwrap().len(), 5);
    assert_eq!(ask(&["invoice", "lighthouse crane"]), alone);
}

/// A slip counts by the word that it is one of. "invocxe" is one of "invoice" and none of
/// "invoices", where it would be a surer one because the word is longer.
#[test]
fn a_plural_that_nobody_wrote_does_not_change_the_best_weak_result() {
    let home = Home::new();
    home.claude("a", "/w", &["ordinary", "invocxe"]);
    home.claude("b", "/w", &["ordinary", "printing"]);
    let rules = home.write("rules.toml", RULES).display().to_string();
    for is_guarded in [false, true] {
        let ask = |queries: &[&str]| {
            if !is_guarded {
                return scores(&home.json(&[&["--limit", "1"], queries].concat()));
            }
            let ask = serde_json::json!({"version": 1, "search": {"queries": queries, "limit": 1}});
            scores(&home.serve(&["--exclude-file", &rules], ask.to_string().as_bytes()).0["search"])
        };
        assert!(ask(&["invoices"]).is_empty());
        assert!(ask(&["invoice"])[0].0 == "a" && ask(&["printer"])[0].0 == "b");
        let alone = ask(&["invoice", "printer"]);
        assert_eq!(alone[0].0, "b");
        assert_eq!(ask(&["invoice", "printer", "invoices"]), alone);
        assert_eq!(ask(&["invoices", "printer", "invoice"]), alone);
        // The same in one wording, where the two are one word.
        assert_eq!(ask(&["invoice invoices", "printer"])[0].0, "b");
    }
}

/// The excerpt of a wording shows what this one has found.
#[test]
fn a_typo_of_another_wording_does_not_move_the_excerpt() {
    let home = Home::new();
    let far = " pad".repeat(100);
    home.claude("a", "/w", &[&format!("a lihgthouse and a lighthuose{far} some hydralic pumps{far}")]);
    let text = |queries: &[&str]| home.json(queries)["conversations"][0]["hits"][0]["text"].clone();
    let alone = text(&["hydraulic"]);
    assert!(alone.as_str().unwrap().contains("hydralic"), "{alone}");
    assert_eq!(text(&["hydraulic", "lighthouse giraffe volcano trumpet teapot"]), alone);
}

/// Whether a wording counts depends on how many of its words are there, and a typo is one of them.
/// Only the final score is lower for it.
#[test]
fn a_typo_does_not_lose_the_answer_of_another_wording() {
    for (long, text) in [
        ("Stripe rejection card charge account", "Stripe rejectiom fix for the webshop"),
        ("Stripe rejectiom card charge account", "Stripe rejection fix for the webshop"),
    ] {
        let home = Home::new();
        home.claude("a", "/w", &["payment declined"]);
        home.claude("b", "/w", &[text]);
        for i in 0..2 {
            let said = ["which card did you use", "where is the charge", "my account"].map(|s| format!("{s} {i}"));
            home.claude(&format!("c{i}"), "/w", &said.each_ref().map(String::as_str));
        }
        for queries in [["payment declined", long], [long, "payment declined"]] {
            // Among the normal results: `guarded` asks without weak ones.
            let all = guarded(&home, &queries);
            assert_eq!(all.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["a", "b"], "{all:?}");
        }
        // One of five words is still too few, with a typo or without.
        for part in ["Stripe walrus giraffe volcano trumpet", "rejectoin walrus giraffe volcano trumpet"] {
            let alone = answer(&home, true, serde_json::json!({}), &["payment declined"]);
            assert_eq!(answer(&home, true, serde_json::json!({}), &["payment declined", part]), alone, "{part}");
        }
    }
}

/// With rules it is an estimate that a wording has too few of its words. So the weak search looks
/// for it when places are free, also when the other wordings found enough.
#[test]
fn a_wording_with_one_rare_word_is_looked_for_in_the_free_places() {
    let home = Home::new();
    (0..3).for_each(|i| _ = home.claude(&format!("a{i}"), "/w", &[&format!("payment declined while syncing {i}")]));
    home.claude("b", "/w", &["Stripe webhook rejects the transaction"]);
    for i in 0..4 {
        let said = ["which card did you use", "where is the charge"].map(|s| format!("{s} {i}"));
        home.claude(&format!("c{i}"), "/w", &said.each_ref().map(String::as_str));
    }
    let rules = home.write("rules.toml", RULES).display().to_string();
    let ask = |queries: &[&str], limit: usize, set: &str| {
        let ask = serde_json::json!({"version": 1, "search": {"queries": queries, "limit": limit}});
        let run = home.serve_raw(&["--exclude-file", &rules, "--set", set], ask.to_string().as_bytes());
        let v: serde_json::Value = serde_json::from_str(&run.out).unwrap();
        let weak = serde_json::json!({"conversations": v["search"]["weak"].as_array().cloned().unwrap_or_default()});
        (scores(&v["search"]), scores(&weak))
    };
    let usual = "loose.below=3";
    let (alone, none) = ask(&["payment declined"], 10, usual);
    assert!(alone.len() == 3 && none.is_empty(), "the control: {alone:?} {none:?}");
    for queries in [["payment declined", "card charge Stripe"], ["card charge Stripe", "payment declined"]] {
        let (good, weak) = ask(&queries, 10, usual);
        assert_eq!(good, alone);
        assert_eq!(weak.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["b"], "{weak:?}");
        // No free place, and no second search.
        assert_eq!(ask(&queries, 3, usual), (alone.clone(), vec![]));
        assert_eq!(ask(&queries, 10, "loose.below=0"), (alone.clone(), vec![]));
    }
    // Hidden conversations do not use up what this search looks at, and it does not show them.
    let both = ["payment declined", "card charge Stripe"];
    let before = ask(&both, 10, usual);
    for i in 0..40 {
        // Only the check of the whole conversation tells that these are hidden.
        let text = claude("/w", &["the card", "a card and a charge"]) + &hidden_word();
        home.write(&format!(".claude/projects/p/s{i}.jsonl"), text.replace("2030-01-02", "2030-01-09"));
    }
    assert_eq!(ask(&both, 10, usual), before);
    // A wording that finds nothing alone adds nothing.
    for other in
        ["giraffe volcano trumpet", "transaction giraffe volcano trumpet teapot", "syncing walrus giraffe teapot"]
    {
        assert_eq!(ask(&[other], 10, usual), (vec![], vec![]), "the control: {other}");
        assert_eq!(ask(&["payment declined", other], 10, usual), (alone.clone(), vec![]), "{other}");
    }
}

/// The search for the free places reads at most 30 conversations here. That says only how many it
/// reads: what it has read counts the same as in a search for the wording alone.
#[test]
fn the_stop_in_the_free_places_loses_nothing_that_was_read() {
    let (first, second) = ("payment declined", "card charge Stripe");
    for count in 1..=40 {
        // Each conversation has one word of the second wording, so the shorter ones are read first.
        for (is_first, text) in [(true, "Stripe webhook"), (false, "Stripe webhook rejects the transaction")] {
            let home = Home::new();
            (0..3).for_each(|i| _ = home.claude(&format!("a{i}"), "/w", &[&format!("{first} while syncing {i}")]));
            home.claude("b", "/w", &[text]);
            for i in 1..count {
                let said = ["which card did you use", "where is the charge"][i % 2];
                home.claude(&format!("c{i:02}"), "/w", &[&format!("{said} {i}")]);
            }
            let rules = home.write("rules.toml", RULES).display().to_string();
            let ask = |queries: &[&str]| {
                let ask = serde_json::json!({"version": 1, "search": {"queries": queries, "limit": 10}});
                let run = home.serve_raw(&["--exclude-file", &rules], ask.to_string().as_bytes());
                let v: serde_json::Value = serde_json::from_str(&run.out).unwrap();
                let weak = v["search"]["weak"].as_array().cloned().unwrap_or_default();
                (scores(&v["search"]), scores(&serde_json::json!({"conversations": weak})))
            };
            let mut exact = ask(&[second]).0;
            exact.truncate(5);
            let (good, weak) = ask(&[first, second]);
            let what = format!("{count} conversations, read first: {is_first}");
            assert!(good.len() == 3 && good.iter().all(|c| c.0.starts_with('a')), "{what}: {good:?}");
            assert_eq!(ask(&[second, first]), (good, weak.clone()), "{what}");
            let refs = |all: &[(String, f64)]| all.iter().map(|c| c.0.clone()).collect::<Vec<_>>();
            if count <= 30 {
                assert_eq!(weak, exact, "{what}");
            }
            if count >= 29 {
                assert_eq!(refs(&exact), ["b"], "the control: {what}");
                // After the stop, what is read last is not there.
                assert_eq!(refs(&weak) == ["b"], is_first || count <= 30, "{what}: {weak:?}");
            }
        }
    }
}

/// Several wordings that were left out share the free places by the score of what they find.
#[test]
fn the_order_of_the_wordings_does_not_decide_who_gets_the_free_places() {
    let home = Home::new();
    (0..8).for_each(|i| _ = home.claude(&format!("a{i}"), "/w", &[&format!("payment declined while syncing {i}")]));
    for (id, text) in [("b", "Stripe"), ("c", "Stripe webhook again"), ("d", "Grafana"), ("e", "Grafana board again")] {
        home.claude(id, "/w", &[text]);
    }
    for i in 0..20 {
        let said =
            ["which card did you use", "where is the charge", "the alert", "a panel"].map(|s| format!("{s} {i}"));
        home.claude(&format!("f{i}"), "/w", &said.each_ref().map(String::as_str));
    }
    let ask = |queries: &[&str]| answer(&home, true, serde_json::json!({}), queries);
    let (one, two) = ("card charge Stripe", "alert panel Grafana");
    let all = ask(&["payment declined", one, two]);
    let refs: Vec<&str> = all.as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert_eq!(refs.len(), 10, "{refs:?}");
    assert!(ask(&["payment declined", one]).to_string().contains("claude:c"), "the control: this one alone fills them");
    assert!(refs[8..].contains(&"claude:b") && refs[8..].contains(&"claude:d"), "{refs:?}");
    assert_eq!(ask(&["payment declined", two, one]), all);
    assert_eq!(ask(&[two, one, "payment declined"]), all);
}

/// Two results of one family, which is read once more before it is shown. The second search for
/// it needs the same reading again.
#[test]
fn a_free_place_can_get_a_relative_of_a_normal_result() {
    let home = Home::new();
    whole_t3(&home, "human");
    home.claude("s1", "/w", &["ordinary"]);
    let agent = |name: &str, text: &str| {
        let line = claude("/w", &[text]).replace("\"type\"", "\"sessionId\":\"s1\",\"isSidechain\":true,\"type\"");
        home.write(&format!(".claude/projects/p/s1/subagents/agent-{name}.jsonl"), line);
    };
    agent("a", "payment declined");
    agent("b", "check the Stripe webhook");
    // With so many good results there is no looser search, which can find it too.
    (0..2).for_each(|i| _ = home.claude(&format!("a{i}"), "/w", &[&format!("payment declined {i}")]));
    for i in 0..4 {
        let said = ["which card did you use", "where is the charge"].map(|s| format!("{s} {i}"));
        home.claude(&format!("c{i}"), "/w", &said.each_ref().map(String::as_str));
    }
    let all = answer(&home, true, serde_json::json!({"subagents": true}), &["payment declined", "card charge Stripe"]);
    let refs: Vec<&str> = all.as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
    assert!(refs.len() == 4 && refs.contains(&"claude:agent-a") && refs[3] == "claude:agent-b", "{all:#}");
}
