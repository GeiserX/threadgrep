//! The second, looser search: what it finds, how it is marked, and what it must not tell.
//!
//! All names and conversations are invented.

mod common;

use common::{Home, claude};
use serde_json::{Value, json};

const MAIN: &str = "00000000-aaaa-4bbb-8ccc-000000000001";
const OFF: [&str; 2] = ["--set", "loose.below=0"];

fn found(v: &Value) -> Vec<(String, bool)> {
    let list = v["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    list.iter().map(|c| (c["ref"].as_str().unwrap().to_owned(), c["weak"] == json!(true))).collect()
}

fn weak(id: &str) -> (String, bool) {
    (format!("claude:{id}"), true)
}

fn normal(id: &str) -> (String, bool) {
    (format!("claude:{id}"), false)
}

/// A line with the call of a tool, or with what it gave back.
fn tool(folder: &str, block: Value) -> String {
    let role = if block["type"] == "tool_use" { "assistant" } else { "user" };
    let line = json!({"type": role, "cwd": folder, "timestamp": "2030-01-02T11:00:00.000Z",
        "message": {"role": role, "content": [block]}});
    format!("{line}\n")
}

fn call(folder: &str, command: &str) -> String {
    tool(folder, json!({"type": "tool_use", "id": "x", "name": "Bash", "input": {"command": command}}))
}

fn output(folder: &str, text: &str) -> String {
    tool(folder, json!({"type": "tool_result", "tool_use_id": "x", "content": text}))
}

fn agent(folder: &str, said: &[&str]) -> String {
    let lines = claude(folder, said);
    let lines = lines.lines().map(|line| {
        let mut line: Value = serde_json::from_str(line).unwrap();
        line["sessionId"] = MAIN.into();
        line["isSidechain"] = true.into();
        format!("{line}\n")
    });
    lines.collect()
}

fn agent_file(name: &str) -> String {
    format!(".claude/projects/p/{MAIN}/subagents/agent-{name}.jsonl")
}

/// Both lists of an answer of `serve`, the weak ones with their mark.
fn both(search: &Value) -> Vec<(String, bool)> {
    let names = |list: &Value| {
        let list = list.as_array().into_iter().flatten();
        list.map(|c| (c["ref"].as_str().unwrap().to_owned(), c["weak"] == json!(true))).collect::<Vec<_>>()
    };
    let (normal, weak) = (names(&search["conversations"]), names(&search["weak"]));
    // The place in the answer is the mark.
    assert!(normal.iter().chain(&weak).all(|(_, marked)| !marked), "{search:#}");
    normal.into_iter().chain(weak.into_iter().map(|(name, _)| (name, true))).collect()
}

/// What `serve` answers, as its bytes.
fn ask(home: &Home, args: &[&str], query: &str, more: Value) -> String {
    let mut search = json!({"queries": [query]});
    more.as_object().unwrap().iter().for_each(|(k, v)| search[k] = v.clone());
    home.serve_raw(args, json!({"version": 1, "search": search}).to_string().as_bytes()).out
}

fn served(home: &Home, args: &[&str], query: &str, more: Value) -> Vec<(String, bool)> {
    let out = ask(home, args, query, more);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v["error"].is_null() || v["error"]["code"] == "nothing_to_search", "{v:#}");
    if v["error"].is_null() { both(&v["search"]) } else { vec![] }
}

// What it finds.

#[test]
fn another_word_for_it_is_found_and_marked() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["The invoice of May was paid twice", "I refunded one of them"]);
    home.claude("b", "/w/shop", &["Which paint is good for a fence?"]);
    let query = ["la factura pagada dos veces"];
    assert_eq!(found(&home.json(&query)), [weak("a")]);
    for columns in ["title,ref", "title", "ref,hits", "hits,read", "score", "read"] {
        let out = home.run(&["--set", &format!("output.columns={columns}"), query[0]]).out;
        assert_eq!(out.matches("(weak match)").count(), 1, "{columns}: {out}");
    }
    assert!(home.run(&query).out.contains("(weak match)"));
    assert!(found(&home.json(&[&OFF[..], &query].concat())).is_empty());
}

#[test]
fn normal_results_stay_the_same_and_come_first() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["the lantern of the harbour is broken"]);
    home.claude("b", "/w/shop", &["the lanternn near the harbor", "nothing else"]);
    home.claude("c", "/w/lantern-harbour", &["Which paint is good for a fence?"]);
    let query = ["lantern harbour"];
    let (with, without) = (home.json(&query), home.json(&[&OFF[..], &query].concat()));
    let n = found(&without).len();
    assert!(n > 0 && found(&without).iter().all(|(_, weak)| !weak));
    assert!(found(&with).len() > n && found(&with)[n..].iter().all(|(_, weak)| *weak), "{with:#}");
    assert_eq!(with["conversations"].as_array().unwrap()[..n], without["conversations"].as_array().unwrap()[..]);
}

/// Also when the weak one has the better score.
#[test]
fn a_better_weak_result_does_not_pass_a_normal_one() {
    let home = Home::new();
    home.claude(
        "a",
        "/w/shop",
        &["Which paint is good for a fence?", &format!("the auth is old{}", ", as everybody knows".repeat(30))],
    );
    home.claude("b", "/w/harbor-auth", &["Which paint is good for a fence?"]);
    home.claude("c", "/w/shop", &["one", "two", "three", "four", "five", "six", "seven", "eight"]);
    let v = home.json(&["harbor auth"]);
    assert_eq!(found(&v), [normal("a"), weak("b")]);
    let score = |i: usize| v["conversations"][i]["score"].as_f64().unwrap();
    assert!(score(0) < score(1), "the control: {v:#}");
}

#[test]
fn enough_good_results_need_no_second_look() {
    let home = Home::new();
    for id in ["a", "b", "c"] {
        home.claude(id, "/w/shop", &["the lantern of the harbour"]);
    }
    home.claude("d", "/w/lantern", &["Which paint is good for a fence?"]);
    assert_eq!(found(&home.json(&["lantern harbour"])).len(), 3);
}

/// The size of the store counts in what is a good result, and the help has to say so.
#[test]
fn good_results_can_have_a_low_score_on_the_screen() {
    let home = Home::new();
    for name in ["a", "b", "c"] {
        home.claude(name, "/w/shop", &["invoice"]);
    }
    home.claude("d", "/w/shop", &["factura"]);
    for i in 0..60 {
        home.claude(&format!("o{i}"), "/w/shop", &["ordinary"]);
    }
    let v = home.json(&["invoice quokka"]);
    assert_eq!(found(&v).iter().filter(|(_, weak)| *weak).count(), 0, "{v}");
    let scores: Vec<_> = v["conversations"].as_array().unwrap().iter().map(|c| c["score"].as_f64().unwrap()).collect();
    assert!(scores.len() == 3 && scores.iter().all(|s| *s < 0.6), "{scores:?}");
    let help = include_str!("../docs/config.example.toml");
    let below = help.split("\n[loose]\n").nth(1).unwrap().split("#: below").next().unwrap();
    assert!(below.contains("the size of the store counts"), "{below}");
}

#[test]
fn a_command_is_found_and_its_output_only_on_request() {
    let home = Home::new();
    let said = claude("/w/shop", &["Which paint is good for a fence?"]);
    home.write(".claude/projects/p/a.jsonl", format!("{said}{}", call("/w/shop", "cat scripts/moonraker.sh")));
    home.write(".claude/projects/p/b.jsonl", format!("{said}{}", output("/w/shop", "zanzibar.csv")));
    let query = ["moonraker.sh"];
    assert_eq!(found(&home.json(&query)), [weak("a")]);
    assert!(
        home.run(&query).out.contains("show --include-hidden 'claude:a@2'")
            || home.run(&query).out.contains("show --include-hidden claude:a@2")
    );
    assert!(found(&home.json(&["--set", "loose.tools=none", "moonraker.sh"])).is_empty());
    assert!(found(&home.json(&["zanzibar.csv"])).is_empty());
    assert_eq!(found(&home.json(&["--set", "loose.tools=all", "zanzibar.csv"])), [weak("b")]);
}

/// Here the reader gives calls and output, and the search tells them apart.
#[test]
fn output_is_told_from_a_call_in_every_source() {
    let home = Home::new();
    let lines = [
        r#"{"sessionId":"11111111-aaaa-4bbb-8ccc-000000000001","projectHash":"g","startTime":"2030-01-02T10:00:00Z"}"#,
        r#"{"id":"u1","type":"user","timestamp":"2030-01-02T10:00:00Z","content":"Which paint is good for a fence?"}"#,
        r#"{"id":"g1","type":"gemini","timestamp":"2030-01-02T10:01:00Z","content":"Blue.","toolCalls":[{"id":"t","name":"read_file","args":{"path":"moonraker.sh"},"result":[{"functionResponse":{"response":{"output":"zanzibar"}}}]}]}"#,
    ];
    home.write(".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111.jsonl", lines.join("\n") + "\n");
    assert_eq!(found(&home.json(&["moonraker.sh"])).len(), 1);
    assert!(found(&home.json(&["zanzibar"])).is_empty());
    assert_eq!(found(&home.json(&["--set", "loose.tools=all", "zanzibar"])).len(), 1);
}

#[test]
fn a_hit_in_a_subagent_leads_to_the_conversation_that_started_it() {
    let home = Home::new();
    home.claude(MAIN, "/w/shop", &["Which paint is good for a fence?"]);
    home.write(&agent_file("x"), agent("/w/shop", &["the moonraker holds the key"]));
    let v = home.json(&["moonraker key"]);
    assert_eq!(found(&v), [weak(MAIN)]);
    let hit = &v["conversations"][0]["hits"][0];
    assert_eq!((&hit["ref"], &hit["subagent"]), (&json!("claude:agent-x@1"), &json!(true)));
    let shown = home.run(&["show", "claude:agent-x@1"]);
    assert!(shown.code == 0 && shown.out.contains("moonraker"), "{shown:?}");
    assert!(found(&home.json(&["--set", "loose.subagents=false", "moonraker key"])).is_empty());
    // Asked for subagents, each one stands for itself, as before.
    assert_eq!(found(&home.json(&["--subagents", "moonraker key"])), [normal("agent-x")]);
}

/// A normal hit in the title shows messages of the conversation, as it always did. A weak one
/// does not, because nothing says that they have to do with the question.
#[test]
fn a_weak_hit_in_the_title_shows_no_other_text() {
    let home = Home::new();
    let title = json!({"type": "custom-title", "customTitle": "The invoice of May", "sessionId": "a"});
    let said = claude("/w/shop", &["Which paint is good?", "Blue is good", "And the weather?"]);
    home.write(".claude/projects/p/a.jsonl", format!("{said}{title}\n"));
    let texts = |query: &str| -> Vec<Value> {
        let v = home.json(&[query]);
        v["conversations"][0]["hits"].as_array().unwrap().iter().map(|h| h["text"].clone()).collect()
    };
    assert_eq!(texts("invoice"), ["And the weather?", "Which paint is good?", "Blue is good"]);
    assert_eq!(found(&home.json(&["factura"])), [weak("a")]);
    assert_eq!(texts("factura"), [""]);
    assert!(!home.run(&["factura"]).out.contains("weather"));
}

#[test]
fn of_results_with_the_same_score_the_newest_comes_first() {
    let home = Home::new();
    for (id, day) in [("a", 3), ("b", 9), ("c", 5)] {
        let text = claude("/w/shop", &["the lantern"]).replace("2030-01-02", &format!("2030-01-0{day}"));
        home.write(&format!(".claude/projects/p/{id}.jsonl"), text);
    }
    let order: Vec<_> = found(&home.json(&["lantern"])).into_iter().map(|(id, _)| id).collect();
    assert_eq!(order, ["claude:b", "claude:c", "claude:a"]);
}

// What it must not tell.

/// Only the folder that the answer shows, and only when it shows one.
#[test]
fn only_the_shown_folder_is_searched() {
    let home = Home::new();
    let first = claude("/w/moonraker", &["Which paint is good for a fence?"]);
    let later = claude("/w/zanzibar", &["Thanks"]);
    home.write(".claude/projects/p/a.jsonl", format!("{first}{later}"));
    assert_eq!(found(&home.json(&["moonraker"])), [weak("a")]);
    assert!(found(&home.json(&["zanzibar"])).is_empty(), "nobody sees that it was also there");
    assert_eq!(served(&home, &[], "moonraker", json!({})), [weak("a")]);
    assert!(served(&home, &[], "zanzibar", json!({})).is_empty());
    // A rule that keeps the conversation and takes its folder away.
    let list = home.write("list.toml", "hide = \"messages\"\n[[terms]]\nwords = [\"moonraker\"]\n");
    let rules = ["--exclude-file", list.to_str().unwrap()];
    let out = ask(&home, &rules, "moonraker", json!({}));
    assert!(!out.contains("moonraker") && !out.contains("claude:a"), "{out}");
}

/// Every filter holds in the second search too.
#[test]
fn each_filter_holds_in_the_second_search() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["Which paint is good for a fence?", "la factura de la primavera"]);
    home.write(".claude/projects/p/b.jsonl", call("/w/moonraker", "cat invoice"));
    home.claude(MAIN, "/w/shop", &["hello"]);
    home.write(&agent_file("x"), agent("/w/shop", &["la factura"]));
    let day = 86_400_000_i64;
    let when = 1_893_578_400_000_i64; // 2030-01-02T10:00Z
    let everything = served(&home, &[], "invoice", json!({}));
    assert_eq!(everything, [weak("a")]);
    for (name, filter, finds) in [
        ("role", json!({"role": "user"}), false),
        ("role", json!({"role": "assistant"}), true),
        ("since", json!({"since": when + day}), false),
        ("since", json!({"since": when - day}), true),
        ("until", json!({"until": when - day}), false),
        ("source", json!({"sources": ["codex"]}), false),
        ("folder", json!({"folders": ["/w/other"]}), false),
        ("folder", json!({"folders": ["/w/shop"]}), true),
        ("exclude folder", json!({"exclude_folders": ["/w/shop"]}), false),
        ("exclude conversation", json!({"exclude_conversations": ["claude:a"]}), false),
        ("archived", json!({"archived": "only"}), false),
    ] {
        for guard in [&[][..], &["--no-archive"], &["--no-hidden"]] {
            let got = served(&home, guard, "invoice", filter.clone());
            assert_eq!(!got.is_empty(), finds, "{name} {filter} {guard:?}: {got:?}");
        }
    }
}

/// Both sides must allow tools and subagents, whatever the settings say.
#[test]
fn a_request_gets_tools_and_subagents_only_when_both_sides_agree() {
    let home = Home::new();
    let said = claude("/w/shop", &["Which paint is good for a fence?"]);
    home.write(".claude/projects/p/a.jsonl", format!("{said}{}", call("/w/shop", "cat moonraker.sh")));
    home.claude(MAIN, "/w/shop", &["hello"]);
    home.write(&agent_file("x"), agent("/w/shop", &["zanzibar"]));
    let fields = [("moonraker", "hidden", "--no-hidden"), ("zanzibar", "subagents", "--no-subagents")];
    // What the first search kept has no tool text, so each search also has to read by itself.
    for ((query, field, forbid), keep) in
        fields.iter().flat_map(|f| [(*f, "loose.keep_mb=32"), (*f, "loose.keep_mb=0")])
    {
        let on = ["--set", "loose.tools=all", "--set", "loose.subagents=true", "--set", keep];
        assert!(served(&home, &on, query, json!({})).is_empty(), "{query} was not asked for");
        assert_eq!(served(&home, &on, query, json!({field: true})).len(), 1, "{query}");
        assert!(served(&home, &[&on[..], &[forbid]].concat(), query, json!({field: true})).is_empty(), "{forbid}");
    }
}

/// A request can neither switch it on nor say who asks.
#[test]
fn a_request_cannot_choose_the_second_search() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["la factura"]);
    for field in ["loose", "is_own", "weak"] {
        let out = ask(&home, &[], "invoice", json!({field: true}));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(
            v["search"].is_null() && v["error"]["code"] == "bad-request" || v["error"].is_object(),
            "{field}: {out}"
        );
    }
    assert_eq!(served(&home, &[], "invoice", json!({})), [weak("a")]);
    assert!(served(&home, &OFF, "invoice", json!({})).is_empty());
}

/// `me` asks `far` over a script that stands for ssh. Each side has its own program.
fn asks(me: &Home, far: &Home, host: &str) {
    let ssh = me.write("ssh", format!("#!/bin/sh\nexec '{host}' serve --home '{}'\n", far.dir.path().display()));
    std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    me.config(&format!("[ssh]\nprogram = \"{}\"\n[[hosts]]\nname = \"far\"\n", ssh.display()));
}

const NEW: &str = env!("CARGO_BIN_EXE_threadgrep");

/// Weak results have a list of their own. So a caller that does not know them shows none, and
/// never one without its mark.
#[test]
fn weak_results_are_not_among_the_conversations_of_an_answer() {
    let (me, far) = (Home::new(), Home::new());
    far.claude("a", "/w/shop", &["la factura"]);
    let v: Value = serde_json::from_str(&ask(&far, &[], "invoice", json!({}))).unwrap();
    assert_eq!(
        (&v["search"]["conversations"], v["search"]["weak"].as_array().unwrap().len()),
        (&json!([]), 1),
        "{v:#}"
    );
    let v: Value = serde_json::from_str(&ask(&far, &OFF, "invoice", json!({}))).unwrap();
    assert!(v["search"].get("weak").is_none(), "off is as before: {v:#}");
    asks(&me, &far, NEW);
    let query = ["--host", "far", "invoice"];
    assert_eq!(found(&me.json(&query)), [weak("a")]);
    assert!(me.run(&query).out.contains("(weak match)"));
    // Who switched the second search off here does not want what another computer guesses.
    let off = [&OFF[..], &query].concat();
    assert!(found(&me.json(&off)).is_empty());
}

/// With a real older program: `THREADGREP_OLD=/path/to/threadgrep cargo test -- --ignored`.
#[test]
#[ignore = "needs an older program"]
fn an_older_program_and_this_one_work_together() {
    let old = std::env::var("THREADGREP_OLD").unwrap();
    let (me, far) = (Home::new(), Home::new());
    let version =
        std::process::Command::new(&old).arg("--version").env_clear().env("HOME", me.dir.path()).output().unwrap();
    assert!(version.status.success(), "{version:?}");
    let version = std::str::from_utf8(&version.stdout).unwrap().trim().strip_prefix("threadgrep ").unwrap();
    let mut parts = version.split('.').map(|part| part.parse::<u64>().unwrap());
    let supports_weak = (parts.next().unwrap(), parts.next().unwrap()) >= (0, 3);
    far.claude("a", "/w/shop", &["la factura"]);
    far.claude("b", "/w/shop", &["the walrus is late"]);
    let run = |program: &str, args: &[&str]| {
        let args = [&["--host", "far"], args].concat();
        let done = std::process::Command::new(program).args(args).env_clear().env("HOME", me.dir.path()).output();
        let done = done.unwrap();
        (done.status.code(), String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap())
    };
    let json_of = |program: &str, query: &str| -> Value {
        let (_, out, err) = run(program, &["--json", query]);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out} {err}"))
    };
    for (caller, host) in [(old.as_str(), NEW), (NEW, old.as_str()), (old.as_str(), old.as_str())] {
        asks(&me, &far, host);
        let v = json_of(caller, "invoice");
        assert_eq!(v["hosts"][0]["ok"], json!(true), "{caller} {host}: {v:#}");
        let (code, out, err) = run(caller, &["invoice"]);
        if supports_weak {
            assert_eq!(found(&v), [weak("a")], "{caller} {host}: {v:#}");
            assert_eq!(code, Some(0), "{caller} {host}: {out} {err}");
            assert!(out.contains("factura") && out.contains("(weak match)"), "{caller} {host}: {out} {err}");
        } else {
            assert_eq!(v["conversations"], json!([]), "{caller} {host}: {v:#}");
            assert!(code == Some(1) && !out.contains("factura"), "{caller} {host}: {out} {err}");
        }
        assert_eq!(found(&json_of(caller, "walrus")), [normal("b")], "{caller} {host}");
        assert!(run(caller, &["walrus"]).1.contains("the walrus is late"), "{caller} {host}");
    }
    asks(&me, &far, NEW);
    assert_eq!(found(&json_of(NEW, "invoice")), [weak("a")], "the control");
    assert!(run(NEW, &["invoice"]).1.contains("(weak match)"));
}

/// A rule means its own words, and not what is like them.
#[test]
fn rules_do_not_become_looser() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["the harbour decides about the lantern"]);
    home.claude("b", "/w/shop", &["the harbour and the decision about the lantern"]);
    let list = home.write("list.toml", "[[terms]]\nwords = [\"decision\"]\n");
    let rules = ["--exclude-file", list.to_str().unwrap()];
    assert_eq!(served(&home, &rules, "lantern", json!({})), [normal("a")]);
    // The one that is only like the word of the rule is still found by the second search.
    assert_eq!(served(&home, &rules, "decidir", json!({})), [weak("a")]);
}

/// The weights with few visible matches come from the visible conversations alone.
#[test]
fn hidden_conversations_do_not_change_the_sample() {
    let (with, without) = (Home::new(), Home::new());
    for home in [&with, &without] {
        home.claude("v1", "/usr/share", &["the lamp of the port", "a big parcel", "and a small one"]);
        home.claude("v2", "/usr/share/harbour", &["Which paint is good for a fence?", "the parcl is late"]);
        home.claude("v3", "/usr/share", &["el puerto", "decided"]);
    }
    for n in 0..60 {
        let folder = "/var/secret/harbour";
        let text = "lantern harbour package parcel decision lanterns parcl";
        with.claude(&format!("h{n}"), folder, &[text, "harbour", "package", text, "lamp"]);
        with.write(&format!(".claude/projects/p/{MAIN}/subagents/agent-h{n}.jsonl"), agent(folder, &[text]));
    }
    let rules = |home: &Home| home.write("list.toml", "folders = [\"/var/secret\"]\n").display().to_string();
    let (hides, twin) = (rules(&with), rules(&without));
    let mut hits = 0;
    for query in
        ["lantern harbour", "package late", "parcel", "decision harbour", "parcle", "harbour lantern package paint"]
    {
        for more in [json!({}), json!({"limit": 1}), json!({"hidden": true, "subagents": true})] {
            let (a, b) = (
                ask(&with, &["--exclude-file", &hides], query, more.clone()),
                ask(&without, &["--exclude-file", &twin], query, more),
            );
            assert_eq!(a, b, "{query}");
            hits += usize::from(a.contains("\"weak\":["));
        }
    }
    assert!(hits > 5, "the control: the second search ran, {hits}");
}

/// What the first search kept is the same as what the second one would have read.
#[test]
fn a_kept_text_gives_the_same_answer_as_a_file_read_twice() {
    let home = Home::new();
    let said = claude("/w/shop", &["Which paint is good for a fence?", "la factura"]);
    let more = format!("{}{}not a record\n", call("/w/shop", "cat moonraker.sh"), output("/w/shop", "zanzibar.csv"));
    home.write(".claude/projects/p/a.jsonl", format!("{said}{more}"));
    home.claude(MAIN, "/w/shop", &["hello", "nothing here"]);
    home.write(&agent_file("x"), agent("/w/shop", &["the invoice of the subagent"]));
    let mut hits = 0;
    for query in ["invoice", "moonraker.sh", "zanzibar.csv", "fence shop", "fatura"] {
        for more in
            [&[][..], &["--subagents"], &["--include-hidden"], &["--role", "assistant"], &["--set", "loose.tools=all"]]
        {
            let ask = |keep: &str| home.json(&[&["--set", keep], more, &[query]].concat());
            let (kept, read) = (ask("loose.keep_mb=32"), ask("loose.keep_mb=0"));
            assert_eq!(kept, read, "{query} {more:?}");
            hits += found(&kept).iter().filter(|(_, weak)| *weak).count();
        }
    }
    assert!(hits > 8, "the control: {hits}");
}

/// A list that hides nothing changes no weak result. The normal ones can differ, because their
/// weights know the size of the store only without a list. With more matches than the first
/// 30 that are checked, the counts of the words can differ too, so this store is smaller.
#[test]
fn a_list_that_hides_nothing_changes_no_weak_result() {
    let home = Home::new();
    let list = include_str!("../src/synonyms.txt").lines().filter(|l| !l.starts_with('#'));
    let list: Vec<&str> = list.flat_map(str::split_whitespace).collect();
    let mut state = 7u64;
    let mut pick = |n: usize| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) as usize % n
    };
    // Some words are common and most are rare, as in a real store.
    let mut text = |n: usize| {
        let words = (0..n).map(|_| {
            let most = [30, 300, list.len()][pick(3)];
            list[pick(most) * 7 % list.len()]
        });
        words.collect::<Vec<_>>().join(" ")
    };
    for i in 0..28 {
        let said: Vec<String> = (0..2 + i % 9).map(|_| text(12)).collect();
        home.claude(&format!("c{i:02}"), "/w/shop", &said.iter().map(String::as_str).collect::<Vec<_>>());
    }
    let rules = home.write("list.toml", "folders = [\"/w/shut\"]\n").display().to_string();
    let (mut same, mut weak_ones) = (0, 0);
    for _ in 0..200 {
        let query = text(3);
        let plain = served(&home, &[], &query, json!({}));
        let checked = served(&home, &["--exclude-file", &rules], &query, json!({}));
        let sorted = |all: &[(String, bool)], weak: bool| {
            let mut names: Vec<_> = all.iter().filter(|(_, w)| *w == weak).map(|(n, _)| n.clone()).collect();
            names.sort();
            names
        };
        if sorted(&plain, false) == sorted(&checked, false) {
            same += 1;
            weak_ones += sorted(&plain, true).len();
            assert_eq!(sorted(&plain, true), sorted(&checked, true), "{query}");
        }
    }
    assert!(same > 100 && weak_ones > 100, "the control: {same} {weak_ones}");
}

/// Keeping what the first search read is a shortcut, and must not hide that a file is broken.
/// The answer is that of a search that reads everything twice, whatever is broken and however
/// many threads there are, and with a list the conversation stays hidden in both searches. A
/// file without its first line has no known folder, and that hides it.
#[test]
fn a_broken_file_is_as_broken_for_the_second_search() {
    let line = |kind: &str, payload: Value| {
        format!("{}\n", json!({"timestamp": "2030-01-02T10:00:00.000Z", "type": kind, "payload": payload}))
    };
    let head = line("session_meta", json!({"id": "x1", "cwd": "/w/shop"}));
    let say = |role: &str, text: &str| {
        line(
            "response_item",
            json!({"type": "message", "role": role, "content": [{"type": "input_text", "text": text}]}),
        )
    };
    let run = line(
        "response_item",
        json!({"type": "function_call", "name": "shell", "arguments": "{\"command\":\"cat moonraker.sh\"}", "call_id": "c"}),
    );
    let good = format!("{head}{}{run}{}", say("user", "la factura"), say("assistant", "hecho"));
    let cut = good.as_bytes()[..good.len() - 30].to_vec();
    let bytes = [good.as_bytes(), b"{\"type\":\"response_item\",\"payload\":{\"text\":\"\xff\xfe\"\n"].concat();
    let packed = zstd::encode_all(good.repeat(400).as_bytes(), 3).unwrap();
    let cases: [(&str, &str, Vec<u8>); 5] = [
        ("a line that ends early", "", cut),
        (
            "a line that is no JSON",
            "",
            format!("{head}{{\"type\": oops\n{}{run}", say("user", "la factura")).into_bytes(),
        ),
        ("bytes that are no text", "", bytes),
        ("no first line", "", good.as_bytes()[head.len()..].to_vec()),
        ("a damaged compressed file", ".zst", packed[..packed.len() * 2 / 3].to_vec()),
    ];
    for (name, end, bytes) in cases {
        let home = Home::new();
        home.claude("good", "/w/shop", &["the invoice list", "la factura", "cat moonraker.sh"]);
        let id = "019b0000-aaaa-7bbb-8ccc-000000000001";
        home.write(&format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{id}.jsonl{end}"), bytes);
        let list = home
            .write("list.toml", "folders = [\"/w/shut\"]\n[[terms]]\nwords = [\"juniper bay\"]\n")
            .display()
            .to_string();
        let mut weak_ones = 0;
        for query in ["bill", "moonraker", "factura"] {
            let local = |keep: &str, threads: &str| home.json(&["--set", keep, "--set", threads, query]);
            let whole = local("loose.keep_mb=0", "search.threads=1");
            weak_ones += found(&whole).iter().filter(|(_, weak)| *weak).count();
            for threads in ["search.threads=1", "search.threads=8"] {
                assert_eq!(local("loose.keep_mb=32", threads), whole, "{name}: {query} {threads}");
                let ask = |keep: &str| {
                    ask(
                        &home,
                        &["--exclude-file", &list, "--set", keep, "--set", threads],
                        query,
                        json!({"hidden": true}),
                    )
                };
                let (kept, read) = (ask("loose.keep_mb=32"), ask("loose.keep_mb=0"));
                assert_eq!(kept, read, "{name}: {query} {threads}");
                assert!(kept.contains("claude:good") && !kept.contains("codex:"), "{name}: {query} {kept}");
            }
        }
        assert!(weak_ones > 0, "the control, {name}: {weak_ones}");
    }
}

/// With rules, both searches share one reading and each check. What each of them finds, how
/// many threads there are and what is hidden must not change that.
#[test]
fn one_reading_serves_both_searches() {
    let (home, twin) = (Home::new(), Home::new());
    for i in 0..45 {
        let said = [["the invoice of the harbour", "paid"], ["la factura", "pagada"], ["a parcel", "the bill is late"]];
        for home in [&home, &twin] {
            home.claude(&format!("c{i:02}"), "/w/shop", &said[i % 3]);
        }
    }
    for i in 0..45 {
        home.claude(&format!("h{i:02}"), "/w/shut", &["the invoice of the harbour, a bill, la factura"]);
        // Only the check sees the word in what a tool gave back.
        let said = claude("/w/shop", &["the invoice of the harbour, a bill, la factura"]);
        let text = format!("{said}{}", output("/w/shop", "juniper bay"));
        home.write(&format!(".claude/projects/p/t{i:02}.jsonl"), text);
    }
    let rules = "folders = [\"/w/shut\"]\n[[terms]]\nwords = [\"juniper bay\"]\n";
    let list = |home: &Home| home.write("list.toml", rules).display().to_string();
    let (hides, same) = (list(&home), list(&twin));
    let mut kinds = (0, 0);
    for query in ["invoice", "facturado", "harbour facturado", "parcle", "bill harbour paid", "billed"] {
        for limit in [1, 3, 10, 50] {
            let more = json!({"limit": limit});
            let one = ask(&home, &["--exclude-file", &hides, "--set", "search.threads=1"], query, more.clone());
            let many = ask(&home, &["--exclude-file", &hides, "--set", "search.threads=8"], query, more.clone());
            let clean = ask(&twin, &["--exclude-file", &same, "--set", "search.threads=8"], query, more);
            assert_eq!(one, many, "threads: {query} {limit}");
            assert_eq!(one, clean, "hidden ones: {query} {limit}");
            let v: Value = serde_json::from_str(&one).unwrap();
            let all = both(&v["search"]);
            kinds.0 += usize::from(all.iter().any(|(_, weak)| *weak));
            kinds.1 += usize::from(all.iter().any(|(_, weak)| !weak));
            let names: std::collections::HashSet<_> = all.iter().map(|(name, _)| name).collect();
            assert_eq!(names.len(), all.len(), "one conversation is there once: {all:?}");
        }
    }
    assert!(kinds.0 > 5 && kinds.1 > 5, "the control: {kinds:?}");
}

// Several computers.

/// The copy here can be older, and only another word for the searched one. It must not take
/// the place of the copy with the word itself.
#[test]
fn a_weak_copy_does_not_hide_the_normal_one_of_another_computer() {
    let (me, far) = (Home::new(), Home::new());
    me.claude("a", "/w/shop", &["the same beginning", "la factura"]);
    far.claude("a", "/w/shop", &["the same beginning", "the invoice"]);
    asks(&me, &far, NEW);
    let on = me.json(&["invoice"]);
    assert_eq!((found(&on), &on["conversations"][0]["host"]), (vec![normal("a")], &json!("far")), "{on:#}");
    assert_eq!(on["conversations"], me.json(&[&OFF[..], &["invoice"]].concat())["conversations"]);
    // Both are weak: then the one here is shown, as with normal copies.
    let v = me.json(&["cobro factura invoices"]);
    assert_eq!(v["conversations"].as_array().unwrap().len(), 1, "{v:#}");
}

#[test]
fn the_limit_of_weak_results_is_for_all_computers_together() {
    let (me, far) = (Home::new(), Home::new());
    for i in 0..7 {
        me.claude(&format!("m{i}"), "/w/shop", &["la factura"]);
        far.claude(&format!("f{i}"), "/w/shop", &["la factura", "the walrus"]);
    }
    asks(&me, &far, NEW);
    for (args, n) in [(&["--limit", "50", "invoice"][..], 5), (&["--limit", "3", "invoice"], 3)] {
        assert_eq!(found(&me.json(args)).len(), n, "{args:?}");
    }
    assert_eq!(found(&me.json(&["--limit", "50", "--set", "loose.limit=9", "invoice"])).len(), 9);
    let v = me.json(&["--limit", "50", "walrus"]);
    assert_eq!(found(&v).iter().filter(|(_, weak)| !weak).count(), 7, "normal ones do not count: {v:#}");
}

// What a hit shows.

/// The words are in a message and in three calls. The message is why the conversation is
/// there, so the calls must not take its place.
#[test]
fn a_call_does_not_push_out_the_message_that_counts() {
    let home = Home::new();
    let said = claude("/w/shop", &["Which paint is good for a fence?", "la factura era para una mesa"]);
    home.write(".claude/projects/p/a.jsonl", format!("{said}{}", call("/w/shop", "cat factura").repeat(5)));
    for hits in ["search.hits=1", "search.hits=3"] {
        let v = home.json(&["--set", hits, "invoice"]);
        assert_eq!(v["conversations"][0]["hits"][0]["text"], "la factura era para una mesa", "{hits}: {v:#}");
    }
}

/// A subagent can be a file of its own or be inside the file of the conversation.
#[test]
fn a_subagent_inside_the_conversation_is_marked() {
    let home = Home::new();
    let mut inside: Value = serde_json::from_str(&claude("/w/shop", &["the moonraker"])).unwrap();
    inside["isSidechain"] = json!(true);
    home.write(".claude/projects/p/a.jsonl", claude("/w/shop", &["Which paint is good?"]) + &format!("{inside}\n"));
    let v = home.json(&["moonraker"]);
    assert_eq!(found(&v), [weak("a")]);
    assert_eq!(v["conversations"][0]["hits"][0]["subagent"], json!(true), "{v:#}");
    assert!(home.run(&["moonraker"]).out.contains("(subagent)"));
}

/// Two conversations can have a subagent with the same id, so the reference has a mark then.
#[test]
fn the_reference_of_a_subagent_leads_to_that_one() {
    let home = Home::new();
    let other = MAIN.replace("001", "002");
    for (i, main) in [MAIN, &other].into_iter().enumerate() {
        home.claude(main, "/w/shop", &["Which paint is good for a fence?"]);
        let text = agent("/w/shop", &[&format!("the moonraker {}", ["one", "two"][i])]).replace(MAIN, main);
        home.write(&format!(".claude/projects/p/{main}/subagents/agent-x.jsonl"), text);
    }
    let v = home.json(&["moonraker"]);
    assert_eq!(found(&v).len(), 2, "{v:#}");
    for c in v["conversations"].as_array().unwrap() {
        let hit = &c["hits"][0];
        let shown = home.run(&["show", hit["ref"].as_str().unwrap()]);
        assert!(shown.code == 0 && shown.out.contains(hit["text"].as_str().unwrap()), "{hit}: {shown:?}");
    }
}

/// The same when both subagents start with the same words at the same time. A copy of one of
/// them in an archive is still the same conversation.
#[test]
fn two_subagents_that_start_alike_are_told_apart() {
    let home = Home::new();
    let other = MAIN.replace("001", "002");
    let text =
        |main: &str, n: usize| agent("/w/shop", &["the same start", &format!("the moonraker {n}")]).replace(MAIN, main);
    for (n, main) in [MAIN, &other].into_iter().enumerate() {
        home.claude(main, "/w/shop", &["Which paint is good for a fence?"]);
        home.write(&format!(".claude/projects/p/{main}/subagents/agent-x.jsonl"), text(main, n));
    }
    home.write(&format!("old/p/{MAIN}/subagents/agent-x.jsonl"), text(MAIN, 0));
    home.config("[[archives]]\npath = \"~/old\"\nsource = \"claude\"\n");
    for args in [&["--archived", "include", "moonraker"][..], &["--archived", "include", "--subagents", "moonraker"]] {
        let v = home.json(args);
        let mut texts = Vec::new();
        for c in v["conversations"].as_array().unwrap() {
            let hit = &c["hits"][0];
            let shown = home.run(&["show", hit["ref"].as_str().unwrap()]);
            assert!(shown.code == 0 && shown.out.contains(hit["text"].as_str().unwrap()), "{hit}: {shown:?}");
            texts.push(hit["text"].as_str().unwrap().to_owned());
        }
        texts.sort();
        assert_eq!(texts, ["the moonraker 0", "the moonraker 1"], "{args:?}: {v:#}");
    }
}

/// One id is a conversation in one database and a subagent in another one, and both start alike.
/// `folders` and `words` are for the two of them.
fn twice_in_crush(folders: [&str; 2], words: [&str; 2]) -> Home {
    let home = Home::new();
    for (n, parent) in [None, Some("p")].into_iter().enumerate() {
        let path = home.path(&format!("{}/.crush/crush.db", folders[n]));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(
            "create table sessions(id text primary key, parent_session_id text, title text);
             create table messages(id text primary key, session_id text, role text, parts text, created_at integer);",
        )
        .unwrap();
        db.execute("insert into sessions values('s1', ?1, 'cart')", [parent]).unwrap();
        for (at, text) in ["the same start", &format!("the moonraker {n} {}", words[n])].into_iter().enumerate() {
            let parts = json!([{"type": "text", "data": {"text": text}}]).to_string();
            let sql = "insert into messages values(?1, 's1', 'user', ?2, ?3)";
            db.execute(sql, rusqlite::params![format!("m{at}"), parts, 1_893_578_400 + at as i64]).unwrap();
        }
    }
    let roots = folders.map(|folder| format!("\"~/{folder}/.crush\"")).join(", ");
    home.config(&format!("[sources.crush]\nroots = [{roots}]\n"));
    home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    home
}

/// Each reference in an answer must open the one that it stands for.
#[test]
fn a_reference_opens_also_beside_a_subagent_with_the_same_start() {
    let home = twice_in_crush(["open/a", "open/b"], ["anchor", "beacon"]);
    let list = home.path("list.toml").display().to_string();
    for (n, word) in ["anchor", "beacon"].into_iter().enumerate() {
        let text = format!("the moonraker {n} {word}");
        let command = home.json(&["--subagents", word]);
        assert_eq!(command["conversations"].as_array().unwrap().len(), 1, "{command:#}");
        let reference = command["conversations"][0]["hits"][0]["ref"].as_str().unwrap();
        let shown = home.run(&["show", reference]);
        assert!(shown.code == 0 && shown.out.contains(&text), "{reference}: {shown:?}");
        for args in [&[][..], &["--exclude-file", &list]] {
            let ask = json!({"version": 1, "search": {"queries": [word], "subagents": true}}).to_string();
            let (found, _) = home.serve(args, ask.as_bytes());
            let reference = &found["search"]["conversations"][0]["ref"];
            let ask = json!({"version": 1, "show": {"ref": reference}}).to_string();
            let (answer, code) = home.serve(args, ask.as_bytes());
            let folder = answer["show"]["folder"].as_str().unwrap_or_default();
            assert!(code == 0 && folder.ends_with(["open/a", "open/b"][n]), "{args:?} {word} {reference}: {answer}");
        }
    }
    // The name alone still stands for both.
    assert_eq!(both_in_crush(&home).len(), 2);
}

/// The two references that `show` offers for the name alone.
fn both_in_crush(home: &Home) -> Vec<String> {
    let (answer, _) = home.serve(&[], br#"{"version": 1, "show": {"ref": "crush:s1"}}"#);
    let why = answer["error"]["message"].as_str().unwrap_or_else(|| panic!("{answer}"));
    why.split_once("Write one of: ").unwrap().1.split(", ").map(str::to_owned).collect()
}

/// When one of them or both are hidden, no form of the reference tells more than an id that
/// does not exist.
#[test]
fn a_reference_says_nothing_about_a_hidden_twin() {
    let marks = both_in_crush(&twice_in_crush(["open/a", "open/b"], ["", ""]));
    assert!(marks.len() == 2 && marks[0] != marks[1] && marks.iter().all(|m| m.contains('~')), "{marks:?}");
    const BAD: &str = "Juniper Bay";
    for (is_word, bad) in
        [(false, [0, 1]), (true, [0, 1]), (false, [1, 0]), (true, [1, 0]), (false, [1, 1]), (true, [1, 1])]
    {
        let folders =
            if is_word { ["open/a", "open/b"] } else { [["open/a", "shut/a"][bad[0]], ["open/b", "shut/b"][bad[1]]] };
        // The folder of the rule must exist, also when both are elsewhere.
        let home = twice_in_crush(folders, if is_word { bad.map(|b| ["", BAD][b]) } else { ["", ""] });
        std::fs::create_dir_all(home.path("open")).unwrap();
        let (list, open) = (home.path("list.toml").display().to_string(), home.path("open").display().to_string());
        let args = if is_word { ["--exclude-file", &list] } else { ["--only-under", &open] };
        let show = |reference: &str| {
            let (answer, code) =
                home.serve(&args, json!({"version": 1, "show": {"ref": reference}}).to_string().as_bytes());
            (answer.to_string(), code)
        };
        let nothing = show("crush:s2");
        assert!(nothing.1 != 0 && nothing.0.contains("not_found"), "{nothing:?}");
        for reference in [&marks[0], &marks[1], "crush:s1", "crush:s1~00000000"] {
            assert_eq!(show(reference), nothing, "{args:?} {bad:?} {reference}");
        }
    }
}

/// Eight subagents say the same. Which one is shown must not depend on what was read first.
#[test]
fn the_shown_subagent_is_the_same_in_each_run() {
    let home = Home::new();
    home.claude(MAIN, "/w/shop", &["Which paint is good for a fence?"]);
    for i in 0..8 {
        home.write(&agent_file(&i.to_string()), agent("/w/shop", &["the moonraker"]));
    }
    for threads in ["search.threads=1", "search.threads=3", "search.threads=8"] {
        for _ in 0..8 {
            let v = home.json(&["--set", threads, "moonraker"]);
            assert_eq!(v["conversations"][0]["hits"][0]["ref"], "claude:agent-0@1", "{threads}");
        }
    }
}

/// The folder in the answer is the one of the conversation. Where the subagent worked is not
/// told, so it is no reason to show the conversation.
#[test]
fn only_a_folder_that_is_shown_is_a_reason() {
    let home = Home::new();
    home.claude(MAIN, "/w/shop", &["Which paint is good for a fence?"]);
    home.write(&agent_file("x"), agent("/w/moonraker", &["Blue."]));
    assert!(found(&home.json(&["moonraker"])).is_empty());
    home.claude("b", "/w/moonraker", &["Which paint is good for a fence?"]);
    assert_eq!(found(&home.json(&["moonraker"])), [weak("b")], "the control");
}

// How much a match counts.

#[test]
fn a_call_counts_less_than_a_message() {
    let home = Home::new();
    home.write(".claude/projects/p/a.jsonl", call("/w/shop", "cat factura"));
    let said = json!({"type": "assistant", "cwd": "/w/shop", "timestamp": "2030-01-02T10:00:00.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "{\"command\": \"cat factura\"}"}]}});
    home.write(".claude/projects/p/b.jsonl", format!("{said}\n"));
    let v = home.json(&["invoice"]);
    let score = |id: &str| {
        let all = v["conversations"].as_array().unwrap();
        all.iter().find(|c| c["ref"] == id).unwrap_or_else(|| panic!("{v:#}"))["score"].as_f64().unwrap()
    };
    let (call, said) = (score("claude:a"), score("claude:b"));
    assert!((call / said - 0.7).abs() < 0.01, "{call} {said}");
}

/// A weak result needs half of the score of the best weak one. A normal one is no measure.
#[test]
fn a_weak_result_far_behind_the_best_weak_one_is_left_out() {
    let home = Home::new();
    for i in 0..20 {
        home.claude(&format!("x{i}"), "/w/shop", &["Which paint is good for a fence?"]);
    }
    let far = format!("madera{}", " and more words that say nothing about it".repeat(400));
    home.claude("behind", "/w/shop", &["hello", &far]);
    let query = ["--limit", "50", "wood invoice"];
    assert_eq!(found(&home.json(&query)), [weak("behind")]);
    home.claude("normal", "/w/shop", &["the wood"]);
    assert_eq!(found(&home.json(&query)), [normal("normal"), weak("behind")]);
    home.claude("best", "/w/shop", &["madera, factura"]);
    assert_eq!(found(&home.json(&query)), [normal("normal"), weak("best")]);
}

/// Whoever finds the one with the other also finds the other with the one.
#[test]
fn another_form_of_another_word_is_found_from_both_sides() {
    for (a, b) in [("facturadas", "invoice"), ("invoiced", "facturando"), ("deleted", "borrando")] {
        for (query, text) in [(a, b), (b, a)] {
            let home = Home::new();
            home.claude("a", "/w/shop", &[text]);
            assert_eq!(found(&home.json(&[query])), [weak("a")], "{query} {text}");
        }
    }
}

/// Of a long wording one word is there by chance. An exact name is not.
#[test]
fn one_word_of_many_is_no_weak_result() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["the harbour is closed in winter"]);
    home.claude("b", "/w/shop", &["what probe_rollout does"]);
    for i in 0..30 {
        home.claude(&format!("o{i}"), "/w/shop", &["ordinary"]);
    }
    let all = ["--set", "loose.min_score=0", "--set", "scoring.min_share=1"];
    let ask = |query: &str| found(&home.json(&[&all[..], &[query]].concat()));
    assert!(ask("harbour giraffe volcano trumpet").is_empty());
    assert_eq!(ask("harbour winter volcano trumpet"), [weak("a")], "two of them");
    assert_eq!(ask("harbour giraffe volcano"), [weak("a")], "a shorter wording");
    assert_eq!(ask("probe_rollout giraffe volcano trumpet"), [weak("b")], "an exact name");
}

#[test]
fn the_least_score_of_a_weak_result_can_be_set() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["the harbour is closed in winter"]);
    let query = "harbour winter volcano trumpet giraffe teapot lantern anvil dolphin velvet pepper saddle mirror cactus ribbon walnut";
    let ask = |least: &str| home.json(&["--set", &format!("loose.min_score={least}"), query]);
    let v = ask("0");
    assert_eq!(found(&v), [weak("a")]);
    let score = v["conversations"][0]["score"].as_f64().unwrap();
    assert!(score < 0.25, "the control: {score}");
    assert_eq!(found(&ask(&format!("{}", score * 0.9))), [weak("a")]);
    assert!(found(&ask(&format!("{}", score * 1.1))).is_empty());
    assert!(found(&home.json(&[query])).is_empty(), "the default is 0.25");
}

/// The words of a path are everywhere, and the path is in one call.
#[test]
fn an_exact_name_stands_above_its_parts() {
    let home = Home::new();
    for i in 0..30 {
        home.claude(&format!("o{i}"), "/w/shop", &["ordinary"]);
    }
    for (name, query) in [
        ("deploy/probe-rollout.yaml", "why broke deploy/probe-rollout.yaml yesterday evening again"),
        ("probeRolloutGate", "why broke probeRolloutGate yesterday evening again"),
        ("probe-rollout-07", "why broke probe-rollout-07 yesterday evening again"),
    ] {
        home.write(".claude/projects/p/a.jsonl", call("/w/shop", &format!("cat {name}")));
        let said = "yesterday the rollout gate of the probe, the 07 yaml one, broke in the evening";
        home.claude("b", "/w/shop", &[said, "deploy it"]);
        let all = found(&home.json(&["--set", "scoring.min_share=1", query]));
        assert_eq!(all, [weak("a"), weak("b")], "{name}");
    }
}

#[test]
fn a_part_of_a_longer_name_is_not_that_name() {
    let home = Home::new();
    home.write(".claude/projects/p/a.jsonl", call("/w/shop", "cat probe_rollout_old.yaml"));
    home.claude("b", "/w/shop", &["the rollout of the probe broke in the evening"]);
    let query = "why broke probe_rollout yesterday evening again";
    let all = found(&home.json(&["--set", "scoring.min_share=1", query]));
    assert_eq!(all[0], weak("b"), "{all:?}");
}

/// In small letters `invoiceTotal` is one word.
#[test]
fn the_parts_of_a_name_are_words() {
    for (text, query) in [
        ("why is invoiceTotal zero", "factura"),
        ("why is invoiceTotal zero", "invoices"),
        ("the HTTPInvoice is empty", "factura"),
        ("the invoice is empty", "facturaVacia"),
        ("the invoice_total is zero", "factura"),
        ("the invoice-total is zero", "factura"),
        ("the bank account", "cuentaBanco"),
    ] {
        let home = Home::new();
        home.claude("a", "/w/shop", &[text]);
        assert_eq!(found(&home.json(&["--set", "scoring.min_share=1", query])).len(), 1, "{query} {text}");
    }
    let home = Home::new();
    home.claude("a", "/w/invoiceTotal", &["ordinary"]);
    assert_eq!(found(&home.json(&["factura"])), [weak("a")], "the folder");
    home.write(".claude/projects/p/b.jsonl", call("/w/shop", "open shipmentLabel"));
    assert_eq!(found(&home.json(&["envio"])), [weak("b")], "a call");
}

/// Each conversation about a common word has all of a wording of that word.
#[test]
fn a_common_word_as_a_wording_does_not_hide_a_better_weak_result() {
    let home = Home::new();
    for i in 0..45 {
        home.claude(&format!("c{i:02}"), "/w/shop", &["report"]);
        home.claude(&format!("o{i:02}"), "/w/shop", &["ordinary"]);
    }
    home.claude("x", "/w/shop", &["hello", "the invoice for the printer came in our holiday"]);
    let rules = home.write("list.toml", "folders = [\"/w/shut\"]\n").display().to_string();
    let queries = json!(["informe", "factura impresora vacaciones volcan"]);
    for args in [&[][..], &["--exclude-file", &rules]] {
        let all = served(&home, args, "", json!({"queries": queries}));
        assert_eq!(all[0], weak("x"), "{args:?}: {all:?}");
    }
}

#[test]
fn the_list_of_words_can_be_switched_off() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["la factura"]);
    home.claude("b", "/w/shop", &["ein Beuteltier"]);
    let none = ["--set", "loose.builtin_synonyms=false"];
    assert_eq!(found(&home.json(&["invoice"])), [weak("a")]);
    assert!(found(&home.json(&[&none[..], &["invoice"]].concat())).is_empty());
    home.config("[loose]\nbuiltin_synonyms = false\nsynonyms = [\"wombat Beuteltier\"]\n");
    assert!(found(&home.json(&["invoice"])).is_empty());
    assert_eq!(found(&home.json(&["wombat"])), [weak("b")], "own groups stay");
}

/// Plain words of software and of daily work, each the same in the other language.
#[test]
fn everyday_words_are_found_in_the_other_language() {
    let pairs =
        [("compatibilidad estado", "state"), ("verano", "summer"), ("comprar", "buy"), ("entorno", "environment")];
    for (query, text) in pairs {
        let home = Home::new();
        home.claude("a", "/w/shop", &[text]);
        assert_eq!(found(&home.json(&["--set", "loose.min_score=0", query])), [weak("a")], "{query} {text}");
    }
}

/// "Iniciar sesion" is a login, but "iniciar" alone is any start.
#[test]
fn a_piece_of_a_phrase_stands_for_nothing_else() {
    let pieces = [
        ("login", "iniciar"),
        ("notice", "darse"),
        ("timezone", "zona"),
        ("average", "media"),
        ("correct", "right"),
        ("database", "datos"),
        ("logout", "desconectar"),
        ("scheduler", "programador"),
        ("worker", "background"),
        ("footer", "pie"),
        ("printer", "plotter"),
        ("court", "pista"),
        ("number", "contar"),
        ("degree", "carrera"),
        ("ticket", "entrada"),
        ("log", "registro"),
    ];
    for (a, b) in pieces {
        for (query, text) in [(a, b), (b, a)] {
            let home = Home::new();
            home.claude("a", "/w/shop", &[text]);
            assert!(found(&home.json(&[query])).is_empty(), "{query} {text}");
        }
    }
}

/// A year is not a date.
#[test]
fn a_part_of_a_date_is_no_match() {
    let home = Home::new();
    home.claude("a", "/w/shop", &["done on 2024-05-01"]);
    for query in ["2024-10-25", "20241025", "2024/05/02"] {
        assert!(found(&home.json(&[query])).is_empty(), "{query}");
    }
    assert_eq!(found(&home.json(&["2024-05-01"])), [normal("a")]);
}

// Limits.

/// The excerpts of weak matches have a limit. When it is reached, the answer says that weak
/// results are missing, and the normal ones are there.
#[test]
fn an_answer_without_room_for_weak_results_says_so() {
    let home = Home::new();
    let text = format!("factura {}", "pineberry ".repeat(204));
    let said = claude("/w/shop", &vec![text.as_str(); 100]);
    for i in 0..90 {
        home.write(&format!(".claude/projects/p/c{i}.jsonl"), &said);
    }
    home.claude("normal", "/w/shop", &["the invoice"]);
    let rules = home.write("list.toml", "folders = [\"/w/shut\"]\n").display().to_string();
    let wide = ["--set", "search.hits=50", "--set", "output.snippet_chars=2000"];
    let many: Vec<String> =
        (0..16).map(|i| format!("invoice {}", ["kiwi", "plum", "pear", "fig"][i % 4].repeat(1 + i / 4))).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    for (queries, is_full) in [(vec!["invoice"; 16], false), (many, true)] {
        let v = home.json(&[&wide[..], &queries].concat());
        assert_eq!(found(&v)[0], normal("normal"));
        assert_eq!(found(&v).len() == 1, is_full, "{:?}", found(&v));
        let coverage = &v["hosts"][0]["coverage"];
        // The normal results are all there.
        assert_eq!((&coverage["incomplete"], &coverage["warnings"]), (&json!(false), &json!([])));
        // The words that nobody wrote are one hint together.
        let expected = usize::from(is_full);
        // Also those of the wordings that were dropped to save space.
        if is_full {
            assert_eq!(coverage["hints"][0]["count"], queries.len(), "{coverage}");
        }
        assert_eq!(coverage["hints"].as_array().map_or(0, Vec::len), expected, "{coverage}");
        assert_eq!(coverage["weak"]["incomplete"] == json!(true), is_full, "{coverage}");
        assert_eq!(coverage["weak"].to_string().contains("weak results are missing"), is_full, "{coverage}");
        let out = home.run(&[&wide[..], &queries].concat()).out;
        assert_eq!(out.contains("INCOMPLETE: this computer: only the second search"), is_full, "{out}");
        // Who switched the second search off is not told about it, whoever has the conversations.
        let me = Home::new();
        asks(&me, &home, NEW);
        for (args, is_told) in [(&[][..], is_full), (&OFF[..], false)] {
            let args = [&["--host", "far"], args, &wide[..], &queries].concat();
            let (v, out) = (me.json(&args), me.run(&args).out);
            assert_eq!(v["hosts"][0]["coverage"]["hints"].as_array().map_or(0, Vec::len), expected, "{v}");
            assert_eq!(v["hosts"][0]["coverage"].get("weak").is_some(), is_told, "{args:?}: {v:#}");
            assert_eq!(out.contains("weak results") || out.contains("INCOMPLETE"), is_told, "{args:?}: {out}");
        }
        let search = json!({"queries": queries, "hits": 50, "snippet_chars": 2000});
        let request = json!({"version": 1, "search": search}).to_string();
        let v = home.serve(&["--exclude-file", &rules], request.as_bytes()).0;
        assert_eq!(both(&v["search"])[0], normal("normal"), "{v:#}");
        // Here the first matches that may be shown are enough, so there can be room. What must
        // not happen is that weak results are missing without a word.
        let weak = &v["search"]["searched"]["weak"];
        assert_eq!(weak["incomplete"] == json!(true), both(&v["search"]).len() == 1, "{weak}");
    }
}

// One conversation on two computers.

const OTHER: &str = "00000000-aaaa-4bbb-8ccc-000000000002";

/// The same conversation with the same subagent.
fn with_an_agent(home: &Home, main: &str) {
    home.claude(main, "/w/shop", &["Which paint is good for a fence?"]);
    let text = agent("/w/shop", &["the same start", "the moonraker"]).replace(MAIN, main);
    home.write(&format!(".claude/projects/p/{main}/subagents/agent-x.jsonl"), text);
}

/// An older version compares the mark, so it stays what it was. Who started the subagent is a
/// field of its own.
#[test]
fn the_mark_of_a_subagent_is_the_one_that_older_versions_know() {
    let home = Home::new();
    for main in [MAIN, OTHER] {
        with_an_agent(&home, main);
    }
    let v = home.json(&["--subagents", "moonraker"]);
    let all = v["conversations"].as_array().unwrap();
    let field = |name: &str| all.iter().map(|c| c[name].as_str().map(str::to_owned)).collect::<Vec<_>>();
    let (marks, parents) = (field("mark"), field("parent_mark"));
    assert!(marks.len() == 2 && marks[0].is_some() && marks[0] == marks[1], "{v:#}");
    assert!(parents[0].is_some() && parents[1].is_some() && parents[0] != parents[1], "{v:#}");
    let v = home.json(&["paint"]);
    assert!(v["conversations"][0].get("parent_mark").is_none(), "only where it is needed: {v:#}");
}

/// With a rule about folders alone, a subagent can be shown whose conversation is hidden. Then
/// nothing in the answer depends on which one that is.
#[test]
fn an_answer_does_not_tell_which_hidden_conversation_started_a_subagent() {
    let answers = [MAIN, OTHER].map(|main| {
        let home = Home::new();
        home.claude(main, "/usr/lib", &["Which paint is good for a fence?"]);
        let text = agent("/usr/share", &["the moonraker"]).replace(MAIN, main);
        home.write(&format!(".claude/projects/p/{main}/subagents/agent-x.jsonl"), text);
        let list = home.write("list.toml", "folders = [\"/var/secret\"]\n").display().to_string();
        let more = json!({"subagents": true});
        let under = ["--only-under", "/usr/share"];
        let [rule, none, exclude] =
            [&under[..], &[], &["--exclude-file", &list]].map(|args| ask(&home, args, "moonraker", more.clone()));
        assert!(rule.contains("agent-x") && !rule.contains("parent_mark"), "{rule}");
        // Otherwise a conversation that is hidden hides its subagents too.
        assert!(none.contains("parent_mark") && exclude.contains("parent_mark"), "{none} {exclude}");
        rule
    });
    assert_eq!(answers[0], answers[1]);
}

#[test]
fn a_subagent_on_two_computers_is_shown_once() {
    let (me, far) = (Home::new(), Home::new());
    with_an_agent(&me, MAIN);
    with_an_agent(&far, MAIN);
    asks(&me, &far, NEW);
    assert_eq!(found(&me.json(&["--subagents", "moonraker"])), [normal("agent-x")]);
    // Another conversation there started one with the same name and the same first words.
    with_an_agent(&far, OTHER);
    assert_eq!(found(&me.json(&["--subagents", "moonraker"])).len(), 2);
}

/// The same with a real older program on either side: `THREADGREP_OLD=... -- --ignored`.
#[test]
#[ignore = "needs an older program"]
fn a_subagent_on_two_computers_is_shown_once_by_each_version() {
    let old = std::env::var("THREADGREP_OLD").unwrap();
    let (me, far) = (Home::new(), Home::new());
    with_an_agent(&me, MAIN);
    with_an_agent(&far, MAIN);
    for (caller, host) in [(old.as_str(), old.as_str()), (&old, NEW), (NEW, &old), (NEW, NEW)] {
        asks(&me, &far, host);
        let args = ["--json", "--subagents", "moonraker"];
        let done = std::process::Command::new(caller).args(args).env_clear().env("HOME", me.dir.path()).output();
        let v: Value = serde_json::from_slice(&done.unwrap().stdout).unwrap();
        assert!(v["hosts"].as_array().unwrap().iter().all(|h| h["ok"] == json!(true)), "{v:#}");
        assert_eq!(found(&v), [normal("agent-x")], "{caller} {host}: {v:#}");
    }
}

// Several wordings and several spellings.

/// Each spelling is looked for, whichever comes first, and says as much as one of them.
#[test]
fn the_order_of_two_spellings_makes_no_difference() {
    let home = Home::new();
    for (i, name) in
        ["ticket9", "ticketable", "ticketCount", "tickett", "invoice9", "invoicexx", "batteryx"].iter().enumerate()
    {
        home.write(&format!(".claude/projects/p/c{i}.jsonl"), claude("/w", &["ordinary"]) + &call("/w", name));
    }
    let all = ["--limit", "50", "--set", "loose.limit=50", "--set", "loose.min_score=0"];
    let answer = |queries: &[&str]| home.json(&[&all[..], queries].concat())["conversations"].clone();
    for (one, two, name) in [("ticket", "tickets", "c0"), ("invoice", "invoices", "c4"), ("battery", "batteries", "c6")]
    {
        let wanted = answer(&[one, two]);
        assert!(wanted.as_array().unwrap().iter().any(|c| c["ref"] == format!("claude:{name}")), "{wanted:#}");
        for queries in [&[two, one][..], &[one, two, one, two], &[two, two, one]] {
            assert_eq!(answer(queries), wanted, "{queries:?}");
        }
        // The same inside one wording.
        let (a, b) = (format!("{one} {two}"), format!("{two} {one}"));
        let scores = |v: Value| -> Vec<(Value, Value)> {
            v.as_array().unwrap().iter().map(|c| (c["ref"].clone(), c["score"].clone())).collect()
        };
        assert_eq!(scores(answer(&[&a])), scores(answer(&[&b])), "{a}");
    }
}

/// Weak results do not depend on the order of wordings with other words either.
#[test]
fn the_order_of_the_wordings_makes_no_difference_to_weak_results() {
    let home = Home::new();
    let said = ["the invoice is late", "a parcel for the harbour", "the printer has no ink", "tickets for the ferry"];
    for (i, text) in said.iter().enumerate() {
        home.claude(&format!("c{i}"), "/w", &["ordinary", text]);
    }
    let answer = |queries: &[&str]| home.json(queries)["conversations"].clone();
    let (a, b, c) = ("factura tarde", "paquete puerto", "impresora tinta");
    let wanted = answer(&[a, b, c]);
    assert_eq!(wanted.as_array().unwrap().len(), 3, "{wanted:#}");
    for queries in [&[c, b, a][..], &[b, a, c], &[a, b, c, a], &[c, c, a, b, b]] {
        assert_eq!(answer(queries), wanted, "{queries:?}");
    }
}

/// "reason" says little and "reasons" is in no list. Nobody wrote either, so neither says how much
/// the other one counts.
#[test]
fn another_form_of_a_common_word_changes_no_weak_result() {
    let home = Home::new();
    home.claude("a", "/w", &["ordinary", "the invoice is late"]);
    home.claude("b", "/w", &["ordinary", "nothing"]);
    let answer = |queries: &[&str]| home.json(queries)["conversations"].clone();
    for (one, other) in [("factura reason", "reasons"), ("factura reasons", "reason giraffe")] {
        let alone = answer(&[one]);
        assert_eq!(alone.as_array().unwrap().len(), 1, "{alone:#}");
        assert_eq!(answer(&[one, other]), alone, "{one} {other}");
        assert_eq!(answer(&[other, one])[0]["score"], alone[0]["score"], "{one} {other}");
    }
}

// Names.

/// `E0609` is not there when only `prefixE0609` is.
#[test]
fn a_part_of_a_name_is_no_exact_name() {
    let home = Home::new();
    for i in 0..20 {
        home.claude(&format!("o{i}"), "/w", &["ordinary"]);
    }
    let write = |id: &str, command: &str| {
        home.write(&format!(".claude/projects/p/{id}.jsonl"), claude("/w", &["ordinary"]) + &call("/w", command));
    };
    write("right", "check the compiler error E0609 in the main Rust crate");
    for text in ["prefixE0609", "fooE0609Bar", "E0609Suffix"] {
        write("wrong", text);
        let v = home.json(&["E0609 volcano lantern trumpet giraffe"]);
        assert_eq!(found(&v)[0], weak("right"), "{text}: {v:#}");
        let scores: Vec<f64> =
            v["conversations"].as_array().unwrap().iter().map(|c| c["score"].as_f64().unwrap()).collect();
        assert!(scores[1..].iter().all(|s| s + 1.0 < scores[0]), "{text}: {scores:?}");
    }
}

/// Such a long run of letters is no word, but as a whole name it is there.
#[test]
fn a_long_name_is_found_as_a_whole() {
    let home = Home::new();
    for base in ["invoiceTotal", "invoice_total", "invoice.total", "api-vendor", "main/Receipt"] {
        long_name(&home, base);
    }
}

fn long_name(home: &Home, base: &str) {
    let mut before = 0.0;
    for n in [64, 65, 100, 500] {
        let name = format!("{base}{}", "x".repeat(n - base.len()));
        home.write(".claude/projects/p/a.jsonl", claude("/w", &["ordinary"]) + &call("/w", &name));
        for query in [name.clone(), format!("{name} volcano lantern trumpet giraffe")] {
            assert_eq!(found(&home.json(&[&query])), [weak("a")], "{n}");
        }
        let score = home.json(&[&name])["conversations"][0]["score"].as_f64().unwrap();
        assert!(score > 1.5 && (before == 0.0 || (score - before).abs() < 0.3), "{n}: {score} {before}");
        before = score;
    }
}

/// Also one that gets no bonus as an exact name, because it is written like `GitHub`.
#[test]
fn a_long_name_with_a_capital_or_a_short_part_is_found_as_a_whole() {
    let home = Home::new();
    for base in ["InvoiceTotal", "HTTPInvoice", "aCase", "caf\u{e9}Invoice", "invoiceID"] {
        let mut scores = Vec::new();
        for n in [64, 65, 66, 100, 500] {
            let name = format!("{base}{}", "x".repeat(n - base.len()));
            home.write(".claude/projects/p/a.jsonl", claude("/w", &["ordinary"]) + &call("/w", &name));
            let v = home.json(&[&name]);
            assert_eq!(found(&v), [weak("a")], "{base} {n}");
            assert!(v["conversations"][0]["hits"][0]["text"].as_str().unwrap().contains(base), "{base} {n}");
            scores.push(v["conversations"][0]["score"].as_f64().unwrap());
            // A part of a longer name is not that name.
            home.write(".claude/projects/p/a.jsonl", claude("/w", &["ordinary"]) + &call("/w", &format!("{name}y")));
            assert!(n < 66 || found(&home.json(&[&name])).is_empty(), "{base} {n}");
        }
        assert!(scores.iter().all(|s| (s - scores[0]).abs() < 0.1), "{base}: {scores:?}");
    }
}

/// The excerpt begins near the name whose part was found.
#[test]
fn an_excerpt_shows_the_name_whose_part_was_found() {
    let home = Home::new();
    for name in ["invoiceTotal", "HTTPInvoice", "invoice_total", "caf\u{e9}Invoice", "cafe\u{301}Invoice"] {
        home.claude("a", "/w", &["ordinary", &format!("{}{name} at the end", "boring prefix ".repeat(45))]);
        let v = home.json(&["--set", "output.snippet_chars=80", "factura"]);
        let text = v["conversations"][0]["hits"][0]["text"].as_str().unwrap_or_default();
        assert!(text.to_lowercase().contains("invoice"), "{name}: {v:#}");
    }
}

/// The place that is shown is the one that was found, and not an earlier one that looks alike.
#[test]
fn an_excerpt_shows_the_place_that_was_found() {
    let home = Home::new();
    let shown = |query: &str, before: &str, name: &str| {
        for (far, pad) in [("near", 45), ("far", 12_000)] {
            let text = format!("{before} {}critical {name} at the end", "boring ".repeat(pad));
            home.claude("a", "/w", &["ordinary", &text]);
            let v = home.json(&["--set", "output.snippet_chars=80", query]);
            let text = v["conversations"][0]["hits"][0]["text"].as_str().unwrap_or_default();
            assert!(text.contains("critical"), "{query} {before} {name} {far}: {text}");
        }
    };
    for name in ["invoiceTotal", "HTTPInvoice", "caf\u{e9}Invoice", "cafe\u{301}Invoice"] {
        let low = name.to_lowercase();
        // In small letters nobody can tell where a part begins, so none of these is a match.
        for before in [format!("pre{low}ity"), low.clone(), format!("{low}x"), format!("abc_{low}_foo")] {
            shown("factura", &before, name);
        }
    }
    // Its parts are "preinvoice" and "total".
    shown("factura", "preinvoiceTotal", "invoiceTotal");
    shown("volcano lantern trumpet src/probe", "src/probe-old", "src/probe");
    shown("volcano lantern trumpet probe_rollout", "probe_rollout_old", "probe_rollout");
}

/// Its parts can stand before it, near enough to begin there and too far to show the name.
#[test]
fn an_excerpt_shows_the_whole_exact_name() {
    let home = Home::new();
    for (query, before) in [("invoiceTotal", "invoice"), ("invoiceTotal", "total"), ("probe_rollout", "probe rollout")]
    {
        for pad in [0, 5, 8, 15, 25, 33, 200, 6_000, 12_000] {
            let text = format!("{before}{} critical {query} at the end", " boring".repeat(pad));
            home.write(".claude/projects/p/a.jsonl", claude("/w", &["ordinary"]) + &call("/w", &text));
            let v = home.json(&["--set", "output.snippet_chars=80", query]);
            let text = v["conversations"][0]["hits"][0]["text"].as_str().unwrap();
            assert!(text.contains(query), "{query} {before} {pad}: {text}");
        }
    }
    // It just fits, so there is no place for words before it.
    for long in [60, 61, 78, 80] {
        let name = format!("invoiceTotal{}", "x".repeat(long - 12));
        let text = format!("invoice{} critical {name} at the end", " boring".repeat(15));
        home.write(".claude/projects/p/a.jsonl", claude("/w", &["ordinary"]) + &call("/w", &text));
        let v = home.json(&["--set", "output.snippet_chars=80", &name]);
        let text = v["conversations"][0]["hits"][0]["text"].as_str().unwrap();
        assert!(text.contains(&name), "{long}: {text}");
    }
}

/// However the accent is stored.
#[test]
fn a_name_with_an_accent_has_parts() {
    let home = Home::new();
    for name in ["cafeInvoice", "caf\u{e9}Invoice", "cafe\u{301}Invoice", "a\u{f1}\u{c1}rea\u{c9}liteInvoice"] {
        home.claude("a", "/w", &["ordinary", name]);
        assert_eq!(found(&home.json(&["factura"])), [weak("a")], "{name}");
    }
    home.claude("a", "/w", &["ordinary", "the factura"]);
    assert_eq!(found(&home.json(&["caf\u{e9}Invoice"])), [weak("a")]);
}

/// Two words that both only look like words of one group have nothing to do with each other.
#[test]
fn two_words_do_not_meet_through_their_endings_alone() {
    let home = Home::new();
    home.claude("a", "/w", &["ordinary", "cargo build --release"]);
    home.claude("b", "/w", &["ordinary", "charge the card"]);
    assert!(found(&home.json(&["charge"])).iter().all(|f| f.0 != "claude:a"));
    assert!(found(&home.json(&["cargo"])).iter().all(|f| f.0 != "claude:b"));
    // "correo" is mail, and "correr" is to run.
    home.claude("c", "/w", &["ordinary", "running late"]);
    assert!(found(&home.json(&["email"])).is_empty());
    // The same with a group of one's own.
    home.claude("d", "/w", &["ordinary", "on the ledge"]);
    home.claude("e", "/w", &["ordinary", "the registro"]);
    let ask = |query| found(&home.json(&["--set", "loose.synonyms=[\"ledger registrador\"]", query]));
    assert!(!ask("registro").contains(&weak("d")) && !ask("ledge").contains(&weak("e")));
    // One side is a word of the group, so the other one may be of its family.
    assert!(ask("registrador").contains(&weak("d")) && ask("ledger").contains(&weak("e")));
}

/// Two forms of one word, although one of them also looks like another word or they have little
/// in common.
#[test]
fn a_word_is_found_in_its_own_forms_that_look_like_another_word() {
    let home = Home::new();
    for (query, text) in [
        ("cargar", "cargo la imagen"),
        ("cargo", "cargar la imagen"),
        ("desplegar", "el desplegable"),
        ("desplegable", "desplegar la app"),
        ("borrar", "un borrador"),
        ("borrador", "borrar la tabla"),
        ("bebida", "bebe agua"),
        ("bebe", "una bebida"),
    ] {
        home.claude("a", "/w", &["ordinary", text]);
        assert_eq!(found(&home.json(&[query])), [weak("a")], "{query} {text}");
    }
    let own = "loose.synonyms=[\"charger cargador\"]";
    for (query, text) in [
        ("cargo", "charge the card"),
        ("charge", "cargo build"),
        ("load", "cargo build"),
        ("baby", "beber agua"),
        ("baby", "una bebida"),
        ("drink", "bebe"),
        ("delete", "un borrador"),
        ("email", "correr"),
    ] {
        home.claude("a", "/w", &["ordinary", text]);
        for args in [&[][..], &["--set", own]] {
            assert!(found(&home.json(&[args, &[query]].concat())).is_empty(), "{query} {text}");
        }
    }
}

/// The same first letters alone do not make one family.
#[test]
fn words_with_the_same_start_are_not_one_family() {
    let home = Home::new();
    for (one, other) in [("plant", "planning"), ("button", "butter"), ("audio", "auditor"), ("sal", "salto")] {
        for (query, text) in [(one, other), (other, one)] {
            home.claude("a", "/w", &["ordinary", &format!("the {text} is here")]);
            assert!(found(&home.json(&[query])).is_empty(), "{query} {text}");
        }
    }
    // The translation is what somebody means.
    for (query, right, wrong) in [
        ("sal", "add a pinch of salt to the soup", "el perro dio un salto"),
        ("salto", "the dog made a big jump over it", "pon sal en la sopa"),
    ] {
        home.claude("a", "/w", &["ordinary", wrong]);
        home.claude("b", "/w", &["ordinary", right]);
        let all = found(&home.json(&[query]));
        assert_eq!(all, [weak("b")], "{query}");
    }
}
