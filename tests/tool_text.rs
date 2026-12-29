//! The second search looks at the calls of tools and not at what they gave back. Each source
//! has a conversation here with one word that is only in a call and one that is only in the
//! output. All of it is invented.

mod common;

use common::{Home, claude};
use serde_json::{Value, json};

const SAID: &str = "Which paint is good for a fence?";
const CALL: &str = "moonraker";
const OUTPUT: &str = "zanzibar";
const AT: i64 = 1_893_578_400_000;
const DAY: &str = "2030-01-02T10:00:00Z";

fn lines(all: &[Value]) -> String {
    all.iter().map(|v| format!("{v}\n")).collect()
}

fn database(home: &Home, path: &str, sql: &str) {
    let path = home.write(path, "");
    rusqlite::Connection::open(path).unwrap().execute_batch(sql).unwrap();
}

/// Every source that keeps the calls and the output of tools, by itself.
fn sources() -> Vec<(&'static str, Home)> {
    let mut all = Vec::new();
    let mut add = |name, write: &dyn Fn(&Home)| {
        let home = Home::new();
        write(&home);
        all.push((name, home));
    };
    add("claude", &|h| {
        let call = json!({"type": "assistant", "cwd": "/w", "timestamp": DAY, "message": {"role": "assistant",
            "content": [{"type": "tool_use", "id": "x", "name": "Bash", "input": {"command": CALL}}]}});
        let output = json!({"type": "user", "cwd": "/w", "timestamp": DAY, "message": {"role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "x", "content": OUTPUT}]}});
        h.write(".claude/projects/p/a.jsonl", claude("/w", &[SAID]) + &lines(&[call, output]));
    });
    add("codex", &|h| {
        let id = "00000000-0000-4000-8000-000000000001";
        let item = |payload: Value| json!({"timestamp": DAY, "type": "response_item", "payload": payload});
        let all = [
            json!({"timestamp": DAY, "type": "session_meta", "payload": {"id": id, "cwd": "/w"}}),
            item(json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": SAID}]})),
            item(json!({"type": "function_call", "name": "shell", "arguments": json!({"command": CALL}).to_string()})),
            item(json!({"type": "function_call_output", "output": OUTPUT})),
        ];
        h.write(&format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{id}.jsonl"), lines(&all));
    });
    add("gemini", &|h| {
        let result = json!([{"functionResponse": {"response": {"output": OUTPUT}}}]);
        let all = [
            json!({"sessionId": "11111111-aaaa-4bbb-8ccc-000000000001", "projectHash": "g", "startTime": DAY}),
            json!({"id": "u1", "type": "user", "timestamp": DAY, "content": SAID}),
            json!({"id": "g1", "type": "gemini", "timestamp": DAY, "content": "Blue.",
                "toolCalls": [{"id": "t", "name": "read_file", "args": {"path": CALL}, "result": result}]}),
        ];
        h.write(".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111.jsonl", lines(&all));
    });
    add("qwen", &|h| {
        let of = |kind: &str, role: &str, part: Value| {
            json!({"uuid": kind, "sessionId": "s1", "timestamp": DAY, "type": kind, "cwd": "/w",
                "message": {"role": role, "parts": [part]}})
        };
        let all = [
            of("user", "user", json!({"text": SAID})),
            of("assistant", "model", json!({"functionCall": {"name": "edit", "args": {"file": CALL}}})),
            of("tool_result", "user", json!({"functionResponse": {"name": "edit", "response": {"output": OUTPUT}}})),
        ];
        h.write(".qwen/projects/-w/chats/s1.jsonl", lines(&all));
    });
    add("pi", &|h| {
        let of = |id: &str, message: Value| json!({"type": "message", "id": id, "timestamp": DAY, "message": message});
        let call = json!([{"type": "toolCall", "id": "t1", "name": "bash", "arguments": {"command": CALL}}]);
        let all = [
            json!({"type": "session", "version": 3, "id": "s1", "timestamp": DAY, "cwd": "/w"}),
            of("a1", json!({"role": "user", "content": SAID})),
            of("a2", json!({"role": "assistant", "content": call})),
            of(
                "a3",
                json!({"role": "toolResult", "toolCallId": "t1", "toolName": "bash",
                "content": [{"type": "text", "text": OUTPUT}]}),
            ),
        ];
        h.write(".pi/agent/sessions/--w--/2030-01-02T10-00-00-000Z_s1.jsonl", lines(&all));
    });
    add("kimi", &|h| {
        let call = json!({"type": "function", "id": "t1", "function": {"name": "Shell", "arguments": CALL}});
        let all = [
            json!({"role": "user", "content": SAID}),
            json!({"role": "assistant", "content": "", "tool_calls": [call]}),
            json!({"role": "tool", "content": [{"type": "text", "text": OUTPUT}], "tool_call_id": "t1"}),
        ];
        h.write(".kimi/sessions/abc/s1/context.jsonl", lines(&all));
    });
    add("kimi, the log", &|h| {
        let of =
            |kind: &str, payload: Value| json!({"timestamp": AT / 1000, "message": {"type": kind, "payload": payload}});
        let all = [
            json!({"type": "metadata", "protocol_version": "1.9"}),
            of("TurnBegin", json!({"user_input": SAID})),
            of("ToolCall", json!({"type": "function", "id": "t1", "function": {"name": "Shell", "arguments": CALL}})),
            of("ToolResult", json!({"tool_call_id": "t1", "return_value": {"is_error": false, "output": OUTPUT}})),
        ];
        h.write(".kimi/sessions/abc/s1/wire.jsonl", lines(&all));
    });
    add("continue", &|h| {
        let call = json!({"id": "t", "function": {"name": "read_file", "arguments": CALL}});
        let history = json!([
            {"message": {"role": "user", "content": SAID}, "contextItems": []},
            {"message": {"role": "assistant", "content": "Blue.", "toolCalls": [call]}, "contextItems": [],
                "toolCallStates": [{"toolCallId": "t", "status": "done", "toolCall": call, "output": [{"content": OUTPUT}]}]},
            {"message": {"role": "tool", "content": OUTPUT, "toolCallId": "t"}, "contextItems": []},
        ]);
        let session = json!({"sessionId": "s1", "title": "x", "workspaceDirectory": "/w", "history": history});
        h.write(".continue/sessions/s1.json", session.to_string());
    });
    add("cline, a session", &|h| {
        let said = json!([
            {"id": "m1", "role": "user", "ts": AT, "content": [{"type": "text", "text": SAID}]},
            {"id": "m2", "role": "assistant", "ts": AT,
                "content": [{"type": "tool_use", "id": "t1", "name": "read_files", "input": {"path": CALL}}]},
            {"id": "m3", "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "t1", "name": "read_files", "content": OUTPUT}]},
        ]);
        let session = json!({"version": 1, "sessionId": "1893578400000", "messages": said});
        let at = ".cline/data/sessions/1893578400000/1893578400000";
        h.write(&format!("{at}.messages.json"), session.to_string());
        h.write(&format!("{at}.json"), json!({"cwd": "/w"}).to_string());
    });
    add("cline, a task", &|h| {
        let ui = json!([
            {"ts": AT, "type": "say", "say": "text", "text": SAID},
            {"ts": AT + 1, "type": "ask", "ask": "tool", "text": json!({"tool": "readFile", "path": CALL}).to_string()},
            {"ts": AT + 2, "type": "say", "say": "command_output", "text": OUTPUT},
        ]);
        let api = json!([
            {"role": "user", "content": [{"type": "text", "text": format!("<task>\n{SAID}\n</task>")}]},
            {"role": "user", "content": [
                {"type": "text", "text": "[read_file for 'x'] Result:"}, {"type": "text", "text": OUTPUT}]},
        ]);
        let at = ".cline/data/tasks/1893578400000";
        h.write(&format!("{at}/ui_messages.json"), ui.to_string());
        h.write(&format!("{at}/api_conversation_history.json"), api.to_string());
    });
    add("goose", &|h| {
        let call = json!({"type": "toolRequest", "id": "t1",
            "toolCall": {"status": "success", "value": {"name": "shell", "arguments": {"command": CALL}}}});
        let output = json!({"type": "toolResponse", "id": "t1",
            "toolResult": {"status": "success", "value": [{"type": "text", "text": OUTPUT}]}});
        let all = [
            json!({"working_dir": "/w", "description": "x"}),
            json!({"role": "user", "created": AT / 1000, "content": [{"type": "text", "text": SAID}]}),
            json!({"role": "assistant", "created": AT / 1000, "content": [call]}),
            json!({"role": "user", "created": AT / 1000, "content": [output]}),
        ];
        h.write(".local/share/goose/sessions/g1.jsonl", lines(&all));
    });
    add("aider", &|h| {
        // Aider has no calls. Its notices are what commands gave back.
        let talk = format!("\n# aider chat started at 2030-01-02 10:00:00\n\n\n#### {SAID}  \n> {OUTPUT}  \n");
        h.write(".aider.chat.history.md", talk);
    });
    add("crush", &|h| {
        let of = |kind: &str, data: Value| json!([{"type": kind, "data": data}]).to_string();
        database(
            h,
            ".local/share/crush/crush.db",
            &format!(
                "create table sessions(id text primary key, parent_session_id text, title text, updated_at integer, created_at integer);
                 create table messages(id text primary key, session_id text, role text, parts text, created_at integer);
                 insert into sessions values('s1', null, 'x', 1893578400, 1893578400);
                 insert into messages values('m1', 's1', 'user', '{}', 1893578400),
                   ('m2', 's1', 'assistant', '{}', 1893578401), ('m3', 's1', 'tool', '{}', 1893578402);",
                of("text", json!({"text": SAID})),
                of("tool_call", json!({"id": "c1", "name": "view", "input": CALL, "finished": true})),
                of("tool_result", json!({"tool_call_id": "c1", "name": "view", "content": OUTPUT})),
            ),
        );
        let list = json!({"projects": [{"path": "/w", "data_dir": h.path(".local/share/crush")}]});
        h.write(".local/share/crush/projects.json", list.to_string());
    });
    add("opencode", &|h| {
        let tool = json!({"type": "tool", "callID": "c", "tool": "bash", "state": {"status": "completed",
            "input": {"command": CALL}, "output": OUTPUT, "title": "", "metadata": {}}});
        let (user, reply) = (
            json!({"role": "user", "time": {"created": AT}}),
            json!({"role": "assistant", "time": {"created": AT + 1}, "path": {"cwd": "/w", "root": "/w"}}),
        );
        let text = json!({"type": "text", "text": SAID});
        database(
            h,
            ".local/share/opencode/opencode.db",
            &format!(
                "create table project(id text primary key, worktree text);
                 create table session(id text primary key, project_id text, parent_id text, title text, directory text,
                   time_created integer, time_updated integer, time_archived integer);
                 create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
                 create table part(id text primary key, message_id text, session_id text, time_created integer, time_updated integer, data text);
                 insert into project values('p', '/w');
                 insert into session values('s1', 'p', null, 'x', '/w', {AT}, {AT}, null);
                 insert into message values('m1', 's1', {AT}, {AT}, '{user}'), ('m2', 's1', {AT} + 1, {AT}, '{reply}');
                 insert into part values('p1', 'm1', 's1', {AT}, {AT}, '{text}'), ('p2', 'm2', 's1', {AT}, {AT}, '{tool}');"
            ),
        );
    });
    add("zed", &|h| {
        let agent = json!({"Agent": {"content": [{"ToolUse": {"id": "t1", "name": "grep", "input": {"Json": {"regex": CALL}}}}],
            "tool_results": {"t1": {"tool_use_id": "t1", "tool_name": "grep", "content": [{"Text": OUTPUT}], "output": null}}}});
        let thread = json!({"title": "x", "updated_at": DAY, "version": "0.3.0",
            "messages": [{"User": {"id": "u1", "content": [{"Text": SAID}]}}, agent]});
        database(
            h,
            ".local/share/zed/threads/threads.db",
            &format!(
                "create table threads(id text primary key, summary text, updated_at text, data_type text, data blob,
                   parent_id text, folder_paths text, folder_paths_order text);
                 insert into threads values('z1', 'x', '{DAY}', 'json', '{thread}', null, '/w', '0');"
            ),
        );
    });
    all
}

/// The number of normal and of weak results.
fn found(home: &Home, args: &[&str], word: &str, hidden: bool) -> (usize, usize) {
    let request = json!({"version": 1, "search": {"queries": [word], "hidden": hidden}});
    // `serve` of the tests puts both lists into one.
    let v: Value = serde_json::from_str(&home.serve_raw(args, request.to_string().as_bytes()).out).unwrap();
    let count = |list: &str| v["search"][list].as_array().map_or(0, Vec::len);
    assert!(v["error"].is_null(), "{v:#}");
    (count("conversations"), count("weak"))
}

fn local(home: &Home, args: &[&str]) -> Vec<bool> {
    let v = home.json(args);
    v["conversations"].as_array().unwrap().iter().map(|c| c["weak"] == json!(true)).collect()
}

#[test]
fn a_call_is_searched_and_its_output_only_on_request() {
    let mut leaks = Vec::new();
    for (name, home) in sources() {
        assert_eq!(local(&home, &["fence"]), [false], "{name}: the control");
        let call: &[bool] = if name == "aider" { &[] } else { &[true] };
        assert_eq!(local(&home, &[CALL]), call, "{name}: the call");
        if !local(&home, &[OUTPUT]).is_empty() {
            leaks.push(name);
        }
        assert_eq!(local(&home, &["--set", "loose.tools=all", OUTPUT]), [true], "{name}: the output on request");
        assert!(local(&home, &["--set", "loose.tools=none", CALL]).is_empty(), "{name}");
        assert_eq!(local(&home, &["--include-hidden", OUTPUT]), [false], "{name}: hidden text counts as normal then");
    }
    assert!(leaks.is_empty(), "the output was searched as a call: {leaks:?}");
}

/// Another computer gets such text when it asks for hidden text and this one allows it.
#[test]
fn no_text_of_a_tool_leaves_where_hidden_text_is_forbidden() {
    let all = ["--set", "loose.tools=all"];
    for (name, home) in sources() {
        for word in [CALL, OUTPUT] {
            if name == "aider" && word == CALL {
                continue;
            }
            assert_eq!(found(&home, &all, word, true), (1, 0), "{name} {word}: the control");
            assert_eq!(found(&home, &all, word, false), (0, 0), "{name} {word}: not asked for");
            let shut = [&["--no-hidden"], &all[..]].concat();
            assert_eq!(found(&home, &shut, word, true), (0, 0), "{name} {word}: forbidden");
        }
    }
}

/// With the second search on, the first one gives what it gave without it: the same messages,
/// and the same warnings about what could not be read.
#[test]
fn the_first_search_is_the_same_with_the_second_one_on() {
    let both = |home: &Home, args: &[&str]| {
        let part = |mut v: Value| {
            let list = v["conversations"].as_array_mut().unwrap();
            list.retain(|c| c["weak"] != json!(true));
            (v["conversations"].take(), v["hosts"][0]["coverage"].take())
        };
        let on = part(home.json(args));
        assert_eq!(on, part(home.json(&[&["--set", "loose.below=0"], args].concat())), "{args:?}");
        on
    };
    for (name, home) in sources() {
        for query in ["fence", CALL, OUTPUT] {
            let n = both(&home, &[query]).0.as_array().unwrap().len();
            assert_eq!(n, usize::from(query == "fence"), "{name}: {query}");
        }
    }
    // Kimi keeps a copy of the context, and there the word came from a tool.
    let home = Home::new();
    let of = |role: &str, text: &str| json!({"role": role, "content": text});
    let at = ".kimi/sessions/abc/s1";
    home.write(&format!("{at}/context_1.jsonl"), lines(&[of("user", SAID), of("tool", "lantern")]));
    home.write(&format!("{at}/context.jsonl"), lines(&[of("user", "lantern")]));
    for args in [&["lantern"][..], &["--role", "user", "lantern"], &["--set", "loose.tools=none", "lantern"]] {
        assert_eq!(both(&home, args).0.as_array().unwrap().len(), 1, "{args:?}");
    }
    // A call with the same text as an earlier output is still a call.
    let home = Home::new();
    let same = json!({"command": "moonraker"}).to_string();
    let call = json!({"function": {"name": "shell", "arguments": same}});
    home.write(&format!("{at}/context_1.jsonl"), lines(&[of("user", SAID), of("tool", &same)]));
    let next = json!({"role": "assistant", "content": "", "tool_calls": [call]});
    home.write(&format!("{at}/context.jsonl"), lines(&[next, of("user", "more")]));
    assert_eq!(local(&home, &[CALL]), [true]);
    // Cline keeps what tools said in another file, which nobody needs here.
    let home = Home::new();
    let said = json!([{"ts": AT, "type": "say", "say": "text", "text": "a lantern"}]);
    for n in 1..4 {
        home.write(&format!(".cline/data/tasks/{n}/ui_messages.json"), said.to_string());
        home.write(&format!(".cline/data/tasks/{n}/api_conversation_history.json"), "[broken");
    }
    let (found, coverage) = both(&home, &["lantern"]);
    assert_eq!((found.as_array().unwrap().len(), &coverage["warnings"]), (3, &json!([])));
    // With one hit the second search reads that file, and says that it was the one.
    std::fs::remove_dir_all(home.path(".cline/data/tasks/2")).unwrap();
    std::fs::remove_dir_all(home.path(".cline/data/tasks/3")).unwrap();
    let v = home.json(&["lantern"]);
    let coverage = &v["hosts"][0]["coverage"];
    assert_eq!((&coverage["incomplete"], &coverage["warnings"]), (&json!(false), &json!([])), "{coverage:#}");
    assert_eq!(coverage["weak"]["warnings"][0]["source"], "cline", "{coverage:#}");
    assert!(home.run(&["lantern"]).out.contains("WARNING: this computer: in the second search: cline"));
}
