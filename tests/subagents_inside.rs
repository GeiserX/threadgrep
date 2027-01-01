//! What a file tells about a subagent that is in it, or in a folder beside it. All names are
//! invented.

mod common;
use common::{Home, claude};
use serde_json::{Value, json};

/// Records of Claude Code with more fields.
fn records(folder: &str, said: &[&str], more: Value) -> String {
    let with = |line: &str| {
        let mut record: Value = serde_json::from_str(line).unwrap();
        more.as_object().unwrap().iter().for_each(|(k, v)| record[k] = v.clone());
        format!("{record}\n")
    };
    claude(folder, said).lines().map(with).collect()
}

fn refs(answer: &Value) -> Vec<&str> {
    let all = answer["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{answer}"));
    all.iter().map(|c| c["ref"].as_str().unwrap()).collect()
}

const SEARCH: &[u8] = br#"{"version": 1, "search": {"queries": ["lantern"], "subagents": true}}"#;

#[test]
fn the_title_and_the_folder_are_not_those_of_a_subagent_in_the_same_file() {
    let side = records("/w/quarry", &["the secret task", "its answer"], json!({"isSidechain": true}));
    let own = claude("/w/shop", &["lantern one", "ok"]);
    let named = "{\"type\":\"ai-title\",\"aiTitle\":\"Plan\"}\n";
    for (what, text, title) in [
        ("first", format!("{side}{own}"), "lantern one"),
        ("after a title", format!("{named}{side}{own}"), "Plan"),
        ("last", format!("{own}{side}"), "lantern one"),
    ] {
        let home = Home::new();
        home.write(".claude/projects/p/s1.jsonl", text);
        let show = br#"{"version": 1, "show": {"ref": "claude:s1", "before": 9, "after": 9}}"#;
        for args in [&["--no-subagents"][..], &[]] {
            let (found, shown) = (home.serve(args, SEARCH).0, home.serve(args, show).0);
            for one in [&found["search"]["conversations"][0], &shown["show"]] {
                assert_eq!((&one["title"], &one["folder"]), (&json!(title), &json!("/w/shop")), "{what}: {one}");
                assert!(args.is_empty() || !one.to_string().contains("quarry"), "{what}: {one}");
            }
        }
    }
    // With nothing else in it.
    let home = Home::new();
    home.write(".claude/projects/p/lantern.jsonl", format!("{named}{side}").replace("Plan", "The lantern"));
    let (answer, _) = home.serve(&["--no-subagents"], SEARCH);
    assert!(!answer.to_string().contains("secret"), "{answer}");
}

#[test]
fn a_subagent_belongs_to_the_session_whose_folder_it_is_in() {
    for (rule, is_strict, folder, said) in [
        ("[[terms]]\nwords = [\"Juniper Bay\"]\n", false, "shop", "lantern at Juniper Bay"),
        ("folders = [\"quarry\"]\n", false, "quarry", "lantern"),
        ("", true, "quarry", "lantern"),
    ] {
        for named in ["s1", "s0"] {
            let home = Home::new();
            let at = |name: &str| {
                std::fs::create_dir_all(home.path(name)).unwrap();
                home.path(name).canonicalize().unwrap().display().to_string()
            };
            let (shop, folder) = (at("shop"), at(folder));
            home.claude("s1", &folder, &[said, "ok"]);
            home.claude("s0", &shop, &["lantern", "ok"]);
            let sub = records(&shop, &["the lantern task"], json!({"sessionId": named}));
            home.write(".claude/projects/p/s1/subagents/agent-a.jsonl", sub);
            let rules = home.write("rules.toml", rule).display().to_string();
            let strict = ["--strict", "--only-under", &*shop, "--set", "sources.t3code.enabled=false"];
            let list = ["--exclude-file", &*rules];
            let answer = home.serve(if is_strict { &strict } else { &list }, SEARCH).0;
            let found = refs(&answer);
            assert!(!found.contains(&"claude:agent-a") && !found.contains(&"claude:s1"), "{rule} {named}: {found:?}");
            assert!(named == "s0" || found == ["claude:s0"], "{rule} {named}: {found:?}");
        }
    }
    // The other way round, when the subagent takes the one that started it with it.
    for named in ["s1", "s0"] {
        let home = Home::new();
        home.claude("s1", "/w/shop", &["lantern", "ok"]);
        let sub = records("/w/quarry", &["the lantern task"], json!({"sessionId": named}));
        home.write(".claude/projects/p/s1/subagents/agent-a.jsonl", sub);
        let rules = home.write("rules.toml", "folders = [\"quarry\"]\n").display().to_string();
        let (answer, _) = home.serve(&["--exclude-file", &rules, "--hide-parents"], SEARCH);
        assert!(refs(&answer).is_empty(), "{named}: {answer}");
    }
}

/// The records of a subagent of Qwen Code and of Gemini CLI can name another one as well.
#[test]
fn a_subagent_of_another_tool_belongs_to_the_session_of_its_folder_too() {
    let (s1, gone, sub) = (format!("{:036}", 1), format!("{:036}", 2), format!("{:036}", 3));
    for named in [&s1, &gone, &sub] {
        let home = Home::new();
        let qwen = |session: &str, said: &str| {
            let parts = json!({"role": "user", "parts": [{"text": said}]});
            json!({"uuid": "u", "sessionId": session, "type": "user", "cwd": "/w", "message": parts}).to_string() + "\n"
        };
        home.write(&format!(".qwen/projects/p/chats/{s1}.jsonl"), qwen(&s1, "at Juniper Bay"));
        home.write(&format!(".qwen/projects/p/subagents/{s1}/agent-1.jsonl"), qwen(named, "the lantern"));

        let gemini = |mut head: Value, said: &str| {
            head["projectHash"] = json!("0");
            format!("{head}\n{}\n", json!({"id": "u", "type": "user", "content": said}))
        };
        home.write(".gemini/tmp/g/.project_root", "/w");
        let first = gemini(json!({"sessionId": s1}), "at Juniper Bay");
        home.write(".gemini/tmp/g/chats/session-2030-01-02T10-00-00000000.jsonl", first);
        let by = json!({"sessionId": sub, "kind": "subagent", "subagentMetadata": {"parentSessionId": named}});
        home.write(&format!(".gemini/tmp/g/chats/{s1}/{sub}.jsonl"), gemini(by, "the lantern"));

        for (word, is_found) in [("Maple Bay", true), ("Juniper Bay", false)] {
            let rules = home.write("rules.toml", format!("[[terms]]\nwords = [\"{word}\"]\n")).display().to_string();
            let (answer, _) = home.serve(&["--exclude-file", &rules], SEARCH);
            assert_eq!(refs(&answer).len(), if is_found { 2 } else { 0 }, "{word}, {named}: {answer}");
        }
    }
}
