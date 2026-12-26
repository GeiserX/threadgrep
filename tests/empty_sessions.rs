//! What a tool leaves when it is opened and closed at once is normal. It hides no other
//! conversation of the same tool. All names are invented.

mod common;
use common::{Home, claude};
use serde_json::{Value, json};

const ID: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const NEW: &str = "22222222-aaaa-4bbb-8ccc-000000000002";

type Files = Vec<(String, String)>;

fn lines(all: &[Value]) -> String {
    all.iter().map(|v| format!("{v}\n")).collect()
}

fn file(path: impl Into<String>, text: impl Into<String>) -> Files {
    vec![(path.into(), text.into())]
}

fn codex(id: &str, folder: &str, said: bool) -> Files {
    let content = json!([{"type": "input_text", "text": "a lantern"}]);
    let mut all = vec![json!({"type": "session_meta", "payload": {"id": id, "cwd": folder}})];
    all.extend(
        said.then(
            || json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": content}}),
        ),
    );
    file(format!(".codex/sessions/rollout-2030-01-02T10-00-00-{id}.jsonl"), lines(&all))
}

fn pi(id: &str, folder: &str, said: bool) -> Files {
    let mut all = vec![json!({"type": "session", "version": 3, "id": id, "cwd": folder})];
    all.extend(said.then(|| {
        json!({"type": "message", "id": "a1", "timestamp": "2030-01-02T10:00:02.000Z", "message": {"role": "user", "content": "a lantern"}})
    }));
    file(format!(".pi/agent/sessions/--w--/2030-01-02T10-00-00-000Z_{id}.jsonl"), lines(&all))
}

fn gemini(id: &str, folder: &str, said: bool) -> Files {
    let mut all = vec![
        json!({"sessionId": id, "projectHash": "x", "startTime": "2030-01-02T10:00:00Z", "kind": "main", "directories": [folder]}),
    ];
    all.extend(said.then(
        || json!({"id": "u1", "timestamp": "2030-01-02T10:00:01Z", "type": "user", "content": [{"text": "a lantern"}]}),
    ));
    let mut out = file(format!(".gemini/tmp/g/chats/session-2030-01-02T10-00-{}.jsonl", &id[..8]), lines(&all));
    out.extend(file(".gemini/tmp/g/.project_root", folder));
    out
}

fn qwen(folder: &str) -> Files {
    let said = json!({"role": "user", "parts": [{"text": "a lantern"}]});
    let line = json!({"uuid": "a", "sessionId": ID, "timestamp": "2030-01-02T10:00:00Z", "type": "user", "cwd": folder, "message": said});
    file(format!(".qwen/projects/p/chats/{ID}.jsonl"), lines(&[line]))
}

fn cline_task(id: &str, folder: &str, said: Value) -> Files {
    let at = format!(".cline/data/tasks/{id}");
    let mut out = file(format!("{at}/ui_messages.json"), said.to_string());
    out.extend(file(
        format!("{at}/history_item.json"),
        json!({"id": id, "cwdOnTaskInitialization": folder}).to_string(),
    ));
    out
}

fn cline_session(id: &str, folder: &str) -> Files {
    let at = format!(".cline/data/sessions/{id}/{id}");
    let mut out =
        file(format!("{at}.messages.json"), json!({"version": 1, "sessionId": id, "messages": []}).to_string());
    out.extend(file(format!("{at}.json"), json!({"cwd": folder}).to_string()));
    out
}

fn cline(folder: &str) -> Files {
    cline_task(
        "1893578400000",
        folder,
        json!([{"ts": 1893578400000i64, "type": "say", "say": "text", "text": "a lantern"}]),
    )
}

fn continued(id: &str, folder: &str, history: Value) -> Files {
    let session = json!({"sessionId": id, "title": "New Session", "workspaceDirectory": folder, "history": history});
    file(format!(".continue/sessions/{id}.json"), session.to_string())
}

fn goose(id: &str, folder: &str, said: bool) -> Files {
    let mut all = vec![json!({"working_dir": folder, "description": "", "message_count": 0})];
    all.extend(
        said.then(
            || json!({"role": "user", "created": 1893456000, "content": [{"type": "text", "text": "a lantern"}]}),
        ),
    );
    file(format!(".local/share/goose/sessions/{id}.jsonl"), lines(&all))
}

fn opencode(id: &str, folder: &str, said: bool) -> Files {
    let time = json!({"created": 1893456000000i64, "updated": 1893456000000i64});
    let at = ".local/share/opencode/storage";
    let mut out = file(
        format!("{at}/session/p/{id}.json"),
        json!({"id": id, "directory": folder, "title": "Cart", "version": "1", "time": time}).to_string(),
    );
    if said {
        let message = json!({"id": "m1", "sessionID": id, "role": "user", "time": time});
        out.extend(file(format!("{at}/message/{id}/m1.json"), message.to_string()));
        let part = json!({"id": "p1", "messageID": "m1", "sessionID": id, "type": "text", "text": "a lantern"});
        out.extend(file(format!("{at}/part/m1/p1.json"), part.to_string()));
    }
    out
}

const AIDER: &str = "# aider chat started at 2030-01-02 10:00:00\n";
const AIDER_CONFIG: &str = "[sources.aider]\nroots = [\"~/shop\", \"~/bank\"]\n";
const CUSTOM: &str =
    "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = { user = [\"me\"], assistant = [] }
fields = { role = \"who\", text = \"text\", folder = \"dir\" }\nonly = { \"kind\" = [\"said\"] }\n";

fn note(folder: &str, kind: &str) -> String {
    lines(&[json!({"kind": kind, "who": "me", "dir": folder, "text": "a lantern"})])
}

type Put = fn(&str) -> Files;

#[test]
fn an_empty_session_hides_no_other_one() {
    let cases: Vec<(&str, &str, Put, Put)> = vec![
        (
            "claude, no line",
            "",
            |f| file(".claude/projects/p/s1.jsonl", claude(f, &["a lantern"])),
            |_| file(".claude/projects/p/s2.jsonl", ""),
        ),
        (
            "claude, only a mode",
            "",
            |f| file(".claude/projects/p/s1.jsonl", claude(f, &["a lantern"])),
            |_| {
                file(
                    ".claude/projects/p/s2.jsonl",
                    lines(&[json!({"type": "mode", "mode": "normal", "sessionId": "s2"})]),
                )
            },
        ),
        (
            "codex, no line",
            "",
            |f| codex(ID, f, true),
            |_| file(format!(".codex/sessions/rollout-2030-01-02T10-00-00-{NEW}.jsonl"), ""),
        ),
        ("codex, no message", "", |f| codex(ID, f, true), |f| codex(NEW, f, false)),
        (
            "pi, no line",
            "",
            |f| pi(ID, f, true),
            |_| file(format!(".pi/agent/sessions/--w--/2030-01-02T10-00-00-000Z_{NEW}.jsonl"), ""),
        ),
        ("pi, no message", "", |f| pi(ID, f, true), |f| pi(NEW, f, false)),
        (
            "gemini, no line",
            "",
            |f| gemini(ID, f, true),
            |_| file(".gemini/tmp/g/chats/session-2030-01-02T10-00-22222222.jsonl", ""),
        ),
        ("gemini, no message", "", |f| gemini(ID, f, true), |f| gemini(NEW, f, false)),
        ("gemini, an empty list", "", |f| gemini(ID, f, true), |_| file(".gemini/tmp/g/logs.json", "[]")),
        ("qwen, no line", "", qwen, |_| file(format!(".qwen/projects/p/chats/{NEW}.jsonl"), "")),
        ("qwen, an empty list", "", qwen, |_| file(".qwen/tmp/g/logs.json", "[]")),
        ("cline, an empty task", "", cline, |f| cline_task("1893578400001", f, json!([]))),
        ("cline, an empty session", "", cline, |f| cline_session("1893578400001", f)),
        (
            "continue, no message",
            "",
            |f| continued("s1", f, json!([{"message": {"role": "user", "content": "a lantern"}, "contextItems": []}])),
            |f| continued("s2", f, json!([])),
        ),
        ("goose, no line", "", |f| goose("s1", f, true), |_| file(".local/share/goose/sessions/s2.jsonl", "")),
        ("goose, no message", "", |f| goose("s1", f, true), |f| goose("s2", f, false)),
        ("opencode, no message", "", |f| opencode("s1", f, true), |f| opencode("s2", f, false)),
        (
            "kimi, no line",
            "",
            |_| file(".kimi/sessions/h/s1/context.jsonl", lines(&[json!({"role": "user", "content": "a lantern"})])),
            |_| {
                let mut out = file(".kimi/sessions/h/s2/context.jsonl", "");
                out.extend(file(".kimi/sessions/h/s2/wire.jsonl", ""));
                out
            },
        ),
        (
            "aider, only a heading",
            AIDER_CONFIG,
            |_| file("shop/.aider.chat.history.md", format!("{AIDER}\n#### a lantern\n\nYes.\n")),
            |_| file("bank/.aider.chat.history.md", AIDER),
        ),
        (
            "aider, no line",
            AIDER_CONFIG,
            |_| file("shop/.aider.chat.history.md", format!("{AIDER}\n#### a lantern\n\nYes.\n")),
            |_| file("bank/.aider.chat.history.md", ""),
        ),
        ("custom, no line", CUSTOM, |f| file("notes/s1.jsonl", note(f, "said")), |_| file("notes/s2.jsonl", "")),
        (
            "custom, no wanted line",
            CUSTOM,
            |f| file("notes/s1.jsonl", note(f, "said")),
            |f| file("notes/s2.jsonl", note(f, "other")),
        ),
    ];
    let mut wrong = vec![];
    for (what, config, now, new) in cases {
        let home = Home::new();
        home.config(config);
        home.write("shop/readme", "");
        home.write("bank/readme", "");
        let folder = home.path("shop").canonicalize().unwrap().display().to_string();
        let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
        let count = |rules: &[&str]| {
            let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100}}).to_string();
            let args = [&["--set", "sources.t3code.enabled=false"], rules].concat();
            let v = home.serve(&args, ask.as_bytes()).0;
            v["search"]["conversations"].as_array().map_or(0, Vec::len)
        };
        now(&folder).iter().for_each(|(path, text)| _ = home.write(path, text));
        let rules: [&[&str]; 4] =
            [&["--exclude-file", &list], &["--hide-parents"], &["--strict"], &["--strict", "--exclude-file", &list]];
        let before = rules.map(count);
        assert_eq!(before[..2], [1, 1], "the control: {what}");
        new(&folder).iter().for_each(|(path, text)| _ = home.write(path, text));
        if rules.map(count) != before {
            wrong.push(format!("{what}: {before:?} became {:?}", rules.map(count)));
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
}
