//! What `hide = "messages"` takes out of a conversation, apart from the message with the word.
//! All names are invented.

mod common;
use common::{Home, claude};
use serde_json::{Value, json};

const RULE: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"\n";
const AT: i64 = 1_893_578_400_000;

/// What `show` and a search give for a conversation under the rule, without it as a control.
fn answers(home: &Home, id: &str) -> [(Value, Value); 2] {
    let rules = home.write("rules.toml", RULE).display().to_string();
    let show = json!({"version": 1, "show": {"ref": id, "before": 9, "after": 9}}).to_string();
    let search = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
    [&[][..], &["--exclude-file", &rules]].map(|args| {
        let of = |ask: &str| home.serve(args, ask.as_bytes()).0;
        (of(&show)["show"].clone(), of(&search)["search"]["conversations"].clone())
    })
}

fn lines(all: &[Value]) -> String {
    all.iter().map(|one| format!("{one}\n")).collect()
}

/// A tool stores what it read in the same record as its answer.
#[test]
fn a_message_goes_with_the_tool_text_in_its_record() {
    const ONE: &str = "a lantern one";
    const TWO: &str = "a lantern two, the code is 4411";
    const READ: &str = "notes about Juniper Bay";
    let time = "2030-01-02T10:00:00.000Z";
    let result = json!([{"functionResponse": {"response": {"output": READ}}}]);
    let gemini = json!({"sessionId": "s1", "projectHash": "p", "messages": [
        {"id": "u1", "type": "user", "timestamp": time, "content": ONE},
        {"id": "g2", "type": "gemini", "timestamp": time, "content": TWO,
            "toolCalls": [{"id": "1", "name": "read", "args": {}, "result": result}]}]});
    let continued = json!({"sessionId": "s1", "title": "x", "workspaceDirectory": "/w", "history": [
        {"message": {"role": "user", "content": ONE}, "contextItems": []},
        {"message": {"role": "user", "content": TWO},
            "contextItems": [{"name": "plan.md", "description": "d", "content": READ}]}]});
    let cline = json!({"version": 1, "sessionId": "s1", "messages": [
        {"id": "m1", "role": "user", "ts": AT, "content": [{"type": "text", "text": ONE}]},
        {"id": "m2", "role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": READ}, {"type": "text", "text": TWO}]}]});
    for (id, path, text) in [
        ("gemini:s1", ".gemini/tmp/p/chats/session-2030-s1.json", gemini),
        ("continue:s1", ".continue/sessions/s1.json", continued),
        ("cline:s1", ".cline/data/sessions/s1/s1.messages.json", cline),
    ] {
        let home = Home::new();
        home.write(path, text.to_string());
        let [open, ruled] = answers(&home, id);
        assert!(open.0.to_string().contains("4411") && open.1.to_string().contains("lantern two"), "{id}: {open:?}");
        assert!(ruled.0.to_string().contains(ONE), "{id}: {ruled:?}");
        assert!(!format!("{ruled:?}").contains("4411"), "{id}: {ruled:?}");
    }
}

/// Some titles are the start of the first message.
#[test]
fn the_title_of_a_tool_does_not_tell_a_hidden_message() {
    let secret = "the vault code is 4411, ask for it at the desk of Juniper Bay";
    let reply = "a lantern reply";
    let said = |role: &str, text: &str| json!({"role": role, "content": text});
    let text = |role: &str, text: &str| json!({"role": role, "created": AT / 1000, "content": [{"type": "text", "text": text}]});
    let cut = format!("{}...", &secret[..41]);
    for (title, want) in [(&*cut, reply), ("The plan", "The plan"), ("the vault plan", "the vault plan")] {
        for id in ["kimi:s1", "goose:s1", "claude:s1"] {
            let home = Home::new();
            match id {
                "kimi:s1" => {
                    home.write(
                        ".kimi/sessions/a/s1/context.jsonl",
                        lines(&[said("user", secret), said("assistant", reply)]),
                    );
                    home.write(".kimi/sessions/a/s1/metadata.json", json!({"title": title}).to_string());
                }
                "goose:s1" => {
                    let head = json!({"working_dir": "/w", "description": title});
                    let all = lines(&[head, text("user", secret), text("assistant", reply)]);
                    home.write(".local/share/goose/sessions/s1.jsonl", all);
                }
                _ => {
                    // Here, only the attachment after the message has the word.
                    let named = json!({"type": "ai-title", "aiTitle": title});
                    let file = json!({"type": "attachment", "cwd": "/w", "timestamp": "2030-01-02T10:00:00.000Z",
                        "attachment": {"type": "file", "path": "Juniper Bay.pdf"}});
                    let all = claude("/w", &[&secret[..50], reply]);
                    let (first, rest) = all.split_once('\n').unwrap();
                    home.write(".claude/projects/p/s1.jsonl", format!("{first}\n{file}\n{rest}{named}\n"));
                }
            }
            let [open, ruled] = answers(&home, id);
            assert_eq!(open.0["title"], title, "{id}: {open:?}");
            assert_eq!((&ruled.0["title"], &ruled.1[0]["title"]), (&json!(want), &json!(want)), "{id}: {ruled:?}");
            assert!(!format!("{ruled:?}").contains("4411"), "{id}: {ruled:?}");
        }
    }
}
