//! What lies in the folders of a conversation counts for the rules, whatever the
//! name of the file is. All names are invented.

mod common;
use common::{Home, claude};
use serde_json::{Value, json};

const CONFIG: &str = "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nfiles = [\"*.jsonl\", \"*.log\"]
roles = { user = [\"me\"], assistant = [] }\nfields = { role = \"who\", text = \"text\" }\n";

const RULES: &str = "[[terms]]\nwords = [\"Juniper Bay\"]";

/// Names that a tool uses for something else, that no tool uses, and a deep one.
const NAMES: [&str; 11] = [
    "agent-output.jsonl",
    "agent-report.jsonl.txt",
    "agent-v1.0.jsonl",
    "agent-x.jsonl.gz.bak",
    "journal.jsonl",
    ".hidden",
    "notes",
    "context_old.txt",
    "logs.json.old",
    "result.bin",
    "sub/deep.er/agent-1.meta.json",
];

struct Case {
    /// The conversation as `show` names it.
    id: &'static str,
    files: Vec<(&'static str, String)>,
    /// Every folder that belongs to it, or the start of a name.
    places: &'static [&'static str],
}

fn lines(all: &[Value]) -> String {
    all.iter().map(|v| format!("{v}\n")).collect()
}

fn codex() -> String {
    let content = json!([{"type": "input_text", "text": "a lantern"}]);
    lines(&[
        json!({"type": "session_meta", "payload": {"id": "s1", "cwd": "/w/shop"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": content}}),
    ])
}

fn gemini(id: &str) -> String {
    lines(&[
        json!({"sessionId": id, "projectHash": "x", "startTime": "2030-01-02T10:00:00Z", "kind": "main"}),
        json!({"id": "u1", "timestamp": "2030-01-02T10:00:01Z", "type": "user", "content": [{"text": "a lantern"}]}),
    ])
}

fn qwen(id: &str) -> String {
    let message = json!({"role": "user", "parts": [{"text": "a lantern"}]});
    lines(&[
        json!({"uuid": "a", "sessionId": id, "timestamp": "2030-01-02T10:00:00Z", "type": "user", "cwd": "/w", "message": message}),
    ])
}

fn pi() -> String {
    lines(&[
        json!({"type": "session", "version": 3, "id": "s1", "timestamp": "2030-01-02T10:00:00.000Z", "cwd": "/w/shop"}),
        json!({"type": "message", "id": "a1", "parentId": null, "timestamp": "2030-01-02T10:00:02.000Z",
            "message": {"role": "user", "content": [{"type": "text", "text": "a lantern"}]}}),
    ])
}

/// One conversation of each tool that keeps files. A new tool has no entry here, and
/// then the test fails.
fn cases(source: &str) -> Vec<Case> {
    let case = |id, files: Vec<(&'static str, String)>, places| Case { id, files, places };
    let kimi = lines(&[json!({"role": "user", "content": "a lantern"})]);
    let said = || claude("/w/shop", &["a lantern"]);
    match source {
        "claude" => vec![
            case(
                "claude:s1",
                vec![(".claude/projects/p/s1.jsonl", said())],
                &[
                    ".claude/projects/p/s1",
                    ".claude/projects/p/s1/tool-results",
                    ".claude/projects/p/s1/subagents",
                    ".claude/projects/p/s1/subagents/workflows/wf_1",
                ],
            ),
            // The transcript of the session is gone.
            case(
                "claude:agent-a1",
                vec![(".claude/projects/p/s2/subagents/agent-a1.jsonl", said())],
                &[
                    ".claude/projects/p/s2",
                    ".claude/projects/p/s2/tool-results",
                    ".claude/projects/p/s2/subagents",
                    ".claude/projects/p/s2/subagents/agent-a1",
                ],
            ),
        ],
        "codex" => {
            vec![case(
                "codex:rollout-1",
                vec![(".codex/sessions/rollout-1.jsonl", codex())],
                &[".codex/sessions/rollout-1"],
            )]
        }
        "gemini" => {
            let id = "11111111-aaaa-4bbb-8ccc-000000000001";
            vec![case(
                "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
                vec![(".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111.jsonl", gemini(id))],
                &[
                    ".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111",
                    ".gemini/tmp/g/chats/11111111-aaaa-4bbb-8ccc-000000000001",
                ],
            )]
        }
        "qwen" => vec![
            case(
                "qwen:s1",
                vec![(".qwen/projects/-w/chats/s1.jsonl", qwen("s1"))],
                &[
                    ".qwen/projects/-w/chats/s1",
                    ".qwen/projects/-w/subagents/s1",
                    ".qwen/projects/-w/resources/s1",
                    ".qwen/projects/-w/resources/s1/managed-message",
                    // A name with a further ending, beside the transcript.
                    ".qwen/projects/-w/chats/s1.",
                ],
            ),
            case(
                "qwen:agent-a1",
                vec![(".qwen/projects/-w/subagents/s2/agent-a1.jsonl", qwen("s2"))],
                &[".qwen/projects/-w/subagents/s2", ".qwen/projects/-w/subagents/s2/agent-a1"],
            ),
        ],
        "opencode" => {
            let session = json!({"id": "ses_1", "slug": "x", "projectID": "p1", "directory": "/w/shop", "title": "Cart",
                "version": "1.1.30", "time": {"created": 1893456000000i64, "updated": 1893456000000i64}});
            let message =
                json!({"id": "msg_1", "sessionID": "ses_1", "role": "user", "time": {"created": 1893456000000i64}});
            let part =
                json!({"id": "prt_1", "messageID": "msg_1", "sessionID": "ses_1", "type": "text", "text": "a lantern"});
            vec![
                case(
                    "opencode:ses_1",
                    vec![
                        (".local/share/opencode/storage/session/p1/ses_1.json", session.to_string()),
                        (".local/share/opencode/storage/message/ses_1/msg_1.json", message.to_string()),
                        (".local/share/opencode/storage/part/msg_1/prt_1.json", part.to_string()),
                    ],
                    &[
                        ".local/share/opencode/storage/session/p1/ses_1",
                        ".local/share/opencode/storage/message/ses_1",
                        ".local/share/opencode/storage/part/msg_1",
                    ],
                ),
                case(
                    "opencode:ses_1",
                    vec![
                        (".local/share/opencode/project/w/storage/session/info/ses_1.json", session.to_string()),
                        (
                            ".local/share/opencode/project/w/storage/session/message/ses_1/msg_1.json",
                            message.to_string(),
                        ),
                        (
                            ".local/share/opencode/project/w/storage/session/part/ses_1/msg_1/prt_1.json",
                            part.to_string(),
                        ),
                    ],
                    &[
                        ".local/share/opencode/project/w/storage/session/message/ses_1",
                        ".local/share/opencode/project/w/storage/session/part/ses_1",
                        ".local/share/opencode/project/w/storage/session/part/ses_1/msg_1",
                    ],
                ),
            ]
        }
        "cline" => {
            let task = json!([{"ts": 1893578400000i64, "type": "say", "say": "text", "text": "a lantern"}]);
            let session = json!({"version": 1, "sessionId": "1893578400000_abcde", "messages": [
                {"id": "msg_1", "role": "user", "ts": 1893578400000i64, "content": [{"type": "text", "text": "a lantern"}]}]});
            vec![
                case(
                    "cline:1893578400000",
                    vec![(".cline/data/tasks/1893578400000/ui_messages.json", task.to_string())],
                    &[".cline/data/tasks/1893578400000", ".cline/data/tasks/1893578400000/checkpoints"],
                ),
                case(
                    "cline:1893578400000_abcde",
                    vec![(
                        ".cline/data/sessions/1893578400000_abcde/1893578400000_abcde.messages.json",
                        session.to_string(),
                    )],
                    &[".cline/data/sessions/1893578400000_abcde"],
                ),
            ]
        }
        "continue" => {
            let text = json!({"sessionId": "s1", "title": "Cart", "workspaceDirectory": "file:///w/shop",
                "history": [{"message": {"role": "user", "content": "a lantern"}, "contextItems": []}]});
            vec![case(
                "continue:s1",
                vec![(".continue/sessions/s1.json", text.to_string())],
                &[".continue/sessions/s1"],
            )]
        }
        "pi" => {
            let name = ".pi/agent/sessions/--w--/2030-01-02T10-00-00-000Z_s1.jsonl";
            vec![case("pi:s1", vec![(name, pi())], &[".pi/agent/sessions/--w--/2030-01-02T10-00-00-000Z_s1"])]
        }
        "kimi" => vec![
            case(
                "kimi:s1",
                vec![(".kimi/sessions/h/s1/context.jsonl", kimi.clone())],
                &[".kimi/sessions/h/s1", ".kimi/sessions/h/s1/subagents", ".kimi/sessions/h/s1/subagents/a1"],
            ),
            case("kimi:s1", vec![(".kimi/sessions/h/s1.jsonl", kimi)], &[".kimi/sessions/h/s1"]),
        ],
        "goose" => {
            let text = lines(&[
                json!({"working_dir": "/w/shop", "description": "Cart", "message_count": 1}),
                json!({"role": "user", "created": 1893456000, "content": [{"type": "text", "text": "a lantern"}]}),
            ]);
            vec![case(
                "goose:s1",
                vec![(".local/share/goose/sessions/s1.jsonl", text)],
                &[".local/share/goose/sessions/s1"],
            )]
        }
        // A source from the config.
        "notes" => {
            let text = lines(&[json!({"who": "me", "text": "a lantern"})]);
            vec![
                case("notes:s1", vec![("notes/s1.jsonl", text.clone())], &["notes/s1"]),
                case("notes:s1.log", vec![("notes/s1.log", text)], &["notes/s1"]),
            ]
        }
        // These keep all of it in one database or in one file of a project.
        "t3code" | "crush" | "zed" | "aider" => vec![],
        _ => panic!("say here which folders belong to a conversation of {source}"),
    }
}

fn is_shown(home: &Home, id: &str) -> bool {
    let list = home.write("exclude.toml", RULES).display().to_string();
    let request = json!({"version": 1, "show": {"ref": id, "before": 100, "after": 100, "hidden": true}});
    let (v, _) = home.serve(&["--exclude-file", &list], request.to_string().as_bytes());
    let search = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100, "subagents": true}});
    let (found, _) = home.serve(&["--exclude-file", &list], search.to_string().as_bytes());
    let found = found["search"]["conversations"].as_array().unwrap().iter().any(|c| c["ref"] == id);
    let shown = v["show"].is_object();
    assert_eq!(shown, found, "{id}: search and show agree: {v:#}");
    shown
}

fn place(folder: &str, name: &str) -> String {
    if folder.ends_with('.') { format!("{folder}{name}") } else { format!("{folder}/{name}") }
}

#[test]
fn no_name_keeps_a_file_from_being_checked() {
    let home = Home::new();
    home.config(CONFIG);
    let sources = home.json(&["sources"]);
    let sources = sources["sources"].as_array().unwrap_or_else(|| panic!("{sources:#}"));
    assert!(sources.len() >= 15, "{sources:?}");
    let sources: Vec<String> = sources.iter().map(|s| s["source"].as_str().unwrap().to_owned()).collect();
    let mut wrong = vec![];
    std::thread::scope(|scope| {
        let all: Vec<_> = sources.iter().map(|source| scope.spawn(move || check(source))).collect();
        wrong.extend(all.into_iter().flat_map(|t| t.join().unwrap()));
    });
    assert_eq!(wrong, Vec::<String>::new());
}

fn check(source: &str) -> Vec<String> {
    let mut wrong = vec![];
    for case in cases(source) {
        let home = Home::new();
        home.config(CONFIG);
        for (path, text) in &case.files {
            home.write(path, text);
        }
        assert!(is_shown(&home, case.id), "{} without anything beside it", case.id);
        for folder in case.places {
            for name in NAMES {
                // A valid record of no conversation. A damaged one hides anyway.
                let path = home.write(&place(folder, name), "{\"type\":\"note\",\"for\":\"Juniper Bay\"}\n");
                if is_shown(&home, case.id) {
                    wrong.push(format!("{} in {}", name, folder));
                }
                std::fs::write(&path, "{\"type\":\"note\",\"for\":\"nobody\"}\n").unwrap();
                if !is_shown(&home, case.id) {
                    wrong.push(format!("without the word: {} in {}", name, folder));
                }
                std::fs::remove_file(&path).unwrap();
            }
        }
    }
    wrong
}

/// A subagent that is read as a conversation loses its own message, and nothing beside
/// it. A file that is read as none hides the session that has it in its folder.
#[test]
fn a_linked_subagent_is_checked_once() {
    let home = Home::new();
    let list = home.write("exclude.toml", RULES.to_owned() + "\nhide = \"messages\"").display().to_string();
    let found = || -> Vec<String> {
        let search = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100, "subagents": true}});
        let (v, _) = home.serve(&["--exclude-file", &list], search.to_string().as_bytes());
        let all = v["search"]["conversations"].as_array().unwrap();
        let mut out: Vec<String> = all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect();
        out.sort();
        out
    };
    home.claude("s1", "/w/shop", &["a lantern"]);
    home.claude("s2", "/w/shop", &["a lantern"]);
    home.write(".claude/projects/p/s1/subagents/agent-a1.jsonl", claude("/w/shop", &["a lantern", "for Juniper Bay"]));
    home.write(".qwen/projects/-w/chats/q1.jsonl", qwen("q1"));
    let said = qwen("q1") + &qwen("q1").replace("a lantern", "for Juniper Bay");
    home.write(".qwen/projects/-w/subagents/q1/agent-b1.jsonl", said);
    home.write(".qwen/projects/-w/chats/q2.jsonl", qwen("q2"));
    assert_eq!(found(), ["claude:agent-a1", "claude:s1", "claude:s2", "qwen:agent-b1", "qwen:q1", "qwen:q2"]);
    home.write(".claude/projects/p/s1/tool-results/agent-output.jsonl", claude("/w/shop", &["for Juniper Bay"]));
    home.write(".qwen/projects/-w/subagents/q1/agent-v1.0.jsonl", "Juniper Bay\n");
    assert_eq!(found(), ["claude:s2", "qwen:q2"]);
}
