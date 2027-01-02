//! A rule also counts when a part of a tool's data is in another place: behind a link, or moved
//! to an archive. All names are invented.

mod common;
use common::{Home, claude, pack};
use serde_json::json;

const ID: &str = "0190a000-0000-7000-8000-000000000001";
const NAME: &str = "rollout-2030-01-02T10-00-00-0190a000-0000-7000-8000-000000000001.jsonl";

fn codex() -> String {
    let said = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "lantern"}]});
    [("session_meta", json!({"id": ID, "cwd": "/w/shop"})), ("response_item", said)]
        .map(|(kind, payload)| {
            json!({"timestamp": "2030-01-02T10:00:00.000Z", "type": kind, "payload": payload}).to_string() + "\n"
        })
        .concat()
}

fn link(home: &Home, link: &str, to: &str) {
    let link = home.path(link);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(home.path(to), link).unwrap();
}

/// How many conversations about the lantern a caller gets.
fn found(home: &Home, args: &[&str]) -> usize {
    let (answer, _) = home.serve(args, br#"{"version": 1, "search": {"queries": ["lantern"], "subagents": true}}"#);
    answer["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{answer}")).len()
}

#[test]
fn a_link_to_the_archive_of_a_tool_is_the_archive() {
    let qwen = json!({"sessionId": ID, "type": "user", "timestamp": "2030-01-02T10:00:00.000Z", "cwd": "/w/shop",
        "message": {"role": "user", "parts": [{"text": "lantern"}]}});
    let (codex, qwen) = (codex(), format!("{qwen}\n"));
    let file = format!("{ID}.jsonl");
    for (live, archive, name, text) in [
        (".codex/sessions", ".codex/archived_sessions", NAME, &codex),
        (".qwen/projects/p/chats", ".qwen/projects/p/chats/archive", &*file, &qwen),
    ] {
        let at = |folder: &str| format!("{folder}/{name}");
        type Place<'a> = &'a dyn Fn(&Home);
        let places: [(&str, usize, Place); 6] = [
            ("not archived", 1, &|home| _ = home.write(&at(live), text)),
            ("a linked folder that is not archived", 1, &|home| {
                home.write(&at("disk"), text);
                link(home, &at(live), &at("disk"));
            }),
            ("archived", 0, &|home| _ = home.write(&at(archive), text)),
            ("a linked folder", 0, &|home| {
                home.write(&at("disk"), text);
                link(home, archive, "disk");
            }),
            ("a linked file", 0, &|home| {
                home.write(&at("disk"), text);
                link(home, &at(archive), &at("disk"));
            }),
            ("found in both ways", 0, &|home| {
                home.write(&at("disk"), text);
                link(home, &at(live), &at("disk"));
                link(home, archive, "disk");
            }),
        ];
        for (what, want, place) in places {
            let home = Home::new();
            place(&home);
            assert_eq!(found(&home, &[]), 1, "{archive}, {what}, without the restriction");
            assert_eq!(found(&home, &["--no-archive"]), want, "{archive}, {what}");
        }
    }
}

#[test]
fn a_word_in_the_folder_of_a_session_counts_wherever_its_transcript_is() {
    let result = ".claude/projects/p/s1/tool-results/r.txt";
    let archive = "[[archives]]\npath = \"~/arch\"\nsource = \"claude\"\n";
    let said = claude("/w/shop", &["lantern", "ok"]);
    type Place<'a> = &'a dyn Fn(&Home);
    let places: [(&str, Place); 5] = [
        ("beside it", &|home| _ = home.write(".claude/projects/p/s1.jsonl", &said)),
        ("in another project", &|home| _ = home.write(".claude/projects/other/s1.jsonl", &said)),
        ("behind a link", &|home| {
            home.write("disk/s1.jsonl", &said);
            link(home, ".claude/projects/p/s1.jsonl", "disk/s1.jsonl");
        }),
        ("in an archive", &|home| {
            home.config(archive);
            home.write("arch/s1.jsonl", &said);
        }),
        ("in a pack", &|home| {
            home.config(&format!("{archive}files = [\"**/{{name}}.*.tar.gz\"]\n"));
            home.write("arch/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 10)]));
        }),
    ];
    for (what, place) in places {
        for (text, want) in [("a plan", 1), ("the Juniper Bay plan", 0)] {
            let home = Home::new();
            place(&home);
            home.write(result, text);
            let rules = home.write("rules.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
            assert_eq!(found(&home, &["--exclude-file", rules.to_str().unwrap()]), want, "{what}: {text}");
        }
    }
}

#[test]
fn a_title_in_the_list_of_a_tool_counts_for_a_session_that_was_moved() {
    let session = json!({"sessionId": ID, "title": "x", "workspaceDirectory": "/w/shop",
        "history": [{"message": {"role": "user", "content": "lantern"}}]});
    let task = json!([{"ts": 1893578400000_i64, "type": "say", "say": "text", "text": "lantern"}]);
    let codex_list = |title: &str| json!({"id": ID, "thread_name": title}).to_string();
    let continue_list =
        |title: &str| json!([{"sessionId": ID, "title": title, "workspaceDirectory": "/w/shop"}]).to_string();
    let cline_list = |title: &str| {
        json!([{"id": "1893578400000", "ts": 1893578400000_i64, "task": title, "cwdOnTaskInitialization": "/w/shop"}])
            .to_string()
    };
    type List<'a> = &'a dyn Fn(&str) -> String;
    let tools: [(&str, &str, String, &str, List); 3] = [
        ("codex", NAME, codex(), ".codex/session_index.jsonl", &codex_list),
        ("continue", &format!("{ID}.json"), session.to_string(), ".continue/sessions/sessions.json", &continue_list),
        (
            "cline",
            "1893578400000/ui_messages.json",
            task.to_string(),
            ".cline/data/state/taskHistory.json",
            &cline_list,
        ),
    ];
    for (source, name, text, list, entry) in tools {
        for place in ["[[archives]]\npath = \"~/arch\"\nsource = \"{}\"\n", "[sources.{}]\nroots = [\"~/arch\"]\n"] {
            let folder = if place.contains("archives") {
                "arch"
            } else {
                // Where the tool itself has them, but below the other root.
                match source {
                    "codex" => "arch/sessions/2030/01/02",
                    "continue" => "arch/sessions",
                    _ => "arch/tasks",
                }
            };
            for (title, want) in [("a plan", 1), ("the Juniper Bay plan", 0)] {
                let home = Home::new();
                home.config(&place.replace("{}", source));
                home.write(&format!("{folder}/{name}"), &text);
                home.write(list, entry(title));
                let rules = home.write("rules.toml", "titles = [\"Juniper Bay\"]\n");
                let found = found(&home, &["--exclude-file", rules.to_str().unwrap()]);
                assert_eq!(found, want, "{source}, {place}, {title}");
            }
        }
    }
}
