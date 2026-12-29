//! Many tools leave an older copy of a conversation behind: beside a new database, in
//! a list of what was typed, or in an archive. A word that only such a copy has counts
//! for the rules. All names are invented.

mod common;
use common::{Home, claude, gzip, pack};
use serde_json::{Value, json};

/// What the older copy says, and the same without the word. The word is written as
/// tools write it: plain, or with escapes inside of the text.
const WORDS: [(&str, &str); 5] = [
    ("for Juniper Bay", "for nobody"),
    ("for Juniper%20Bay", "for%20nobody"),
    ("for J&#117;niper Bay", "for n&#111;body"),
    ("for \\u004auniper Bay", "for \\u006eobody"),
    ("for J&amp;#117;niper\\nBay", "for n&amp;#111;body\\n"),
];

type Files = Vec<(String, Vec<u8>)>;

struct Case {
    what: &'static str,
    id: &'static str,
    config: &'static str,
    /// The conversation as it is now, in a folder.
    now: fn(&str) -> Files,
    /// The older copy with this text.
    older: fn(&str, &str) -> Files,
}

const ID: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const OPENCODE: &str = ".local/share/opencode";
const SAID: &str = "a lantern";

fn lines(all: &[Value]) -> Vec<u8> {
    all.iter().map(|v| format!("{v}\n")).collect::<String>().into_bytes()
}

fn file(path: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Files {
    vec![(path.into(), bytes.into())]
}

/// A database that this SQL makes.
fn database(path: &str, sql: &str) -> Files {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("a.db");
    rusqlite::Connection::open(&at).unwrap().execute_batch(sql).unwrap();
    file(path, std::fs::read(at).unwrap())
}

fn goose_database(folder: &str) -> Files {
    let content = json!([{"type": "text", "text": SAID}]);
    database(
        ".local/share/goose/sessions/sessions.db",
        &format!(
            "create table sessions(id text primary key, description text not null default '', working_dir text not null);
             create table messages(id integer primary key, session_id text, role text, content_json text, created_timestamp integer);
             insert into sessions values('s1', 'Cart', '{folder}');
             insert into messages values(1, 's1', 'user', '{content}', 1893456000);"
        ),
    )
}

fn goose_file(folder: &str, text: &str) -> Files {
    let head = json!({"working_dir": folder, "description": "Cart", "message_count": 1});
    let said = json!({"role": "user", "created": 1893456000, "content": [{"type": "text", "text": text}]});
    file(".local/share/goose/sessions/s1.jsonl", lines(&[head, said]))
}

fn opencode_database(folder: &str) -> Files {
    let (message, part) =
        (json!({"role": "user", "time": {"created": 1893456000000i64}}), json!({"type": "text", "text": SAID}));
    database(
        ".local/share/opencode/opencode.db",
        &format!(
            "create table session(id text primary key, project_id text, parent_id text, slug text, directory text,
               title text, version text, time_created integer, time_updated integer, time_archived integer);
             create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
             create table part(id text primary key, message_id text, session_id text, time_created integer, time_updated integer, data text);
             insert into session values('s1', 'global', null, 'x', '{folder}', 'Cart', '1', 1893456000000, 1893456000000, null);
             insert into message values('m1', 's1', 1893456000000, 1893456000000, '{message}');
             insert into part values('p1', 'm1', 's1', 1, 1, '{part}');"
        ),
    )
}

fn opencode_files(folder: &str, text: &str, is_first: bool) -> Files {
    let time = json!({"created": 1893456000000i64, "updated": 1893456000000i64});
    let session = json!({"id": "s1", "directory": folder, "title": "Cart", "version": "1", "time": time});
    let message = json!({"id": "m1", "sessionID": "s1", "role": "user", "time": time});
    let part = json!({"id": "p1", "messageID": "m1", "sessionID": "s1", "type": "text", "text": text});
    let paths = if is_first {
        let at = format!("{OPENCODE}/project/w/storage/session");
        [format!("{at}/info/s1.json"), format!("{at}/message/s1/m1.json"), format!("{at}/part/s1/m1/p1.json")]
    } else {
        let at = format!("{OPENCODE}/storage");
        [format!("{at}/session/p/s1.json"), format!("{at}/message/s1/m1.json"), format!("{at}/part/m1/p1.json")]
    };
    paths.into_iter().zip([session, message, part]).map(|(path, v)| (path, v.to_string().into_bytes())).collect()
}

fn gemini(folder: &str, text: &str) -> Vec<u8> {
    lines(&[
        json!({"sessionId": ID, "projectHash": "x", "startTime": "2030-01-02T10:00:00Z", "kind": "main", "directories": [folder]}),
        json!({"id": "u1", "timestamp": "2030-01-02T10:00:01Z", "type": "user", "content": [{"text": text}]}),
    ])
}

fn gemini_now(folder: &str) -> Files {
    let mut out = file(".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111.jsonl", gemini(folder, SAID));
    out.extend(file(".gemini/tmp/g/.project_root", folder));
    out
}

fn typed(home: &str, folder: &str, text: &str) -> Files {
    let entry =
        json!({"sessionId": ID, "messageId": 0, "type": "user", "message": text, "timestamp": "2030-01-02T10:00:01Z"});
    let mut out = file(format!("{home}/tmp/g/logs.json"), json!([entry]).to_string());
    out.extend(file(format!("{home}/tmp/g/.project_root"), folder));
    out
}

fn qwen(folder: &str, text: &str) -> Vec<u8> {
    let message = json!({"role": "user", "parts": [{"text": text}]});
    lines(&[
        json!({"uuid": "a", "sessionId": ID, "timestamp": "2030-01-02T10:00:00Z", "type": "user", "cwd": folder, "message": message}),
    ])
}

/// The folder name of Qwen Code for a project.
fn dashed(folder: &str) -> String {
    folder.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn codex(folder: &str, text: &str) -> Vec<u8> {
    let content = json!([{"type": "input_text", "text": text}]);
    lines(&[
        json!({"type": "session_meta", "payload": {"id": ID, "cwd": folder}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": content}}),
    ])
}

fn pi(folder: &str, text: &str) -> Vec<u8> {
    lines(&[
        json!({"type": "session", "version": 3, "id": "s1", "timestamp": "2030-01-02T10:00:00.000Z", "cwd": folder}),
        json!({"type": "message", "id": "a1", "timestamp": "2030-01-02T10:00:02.000Z", "message": {"role": "user", "content": text}}),
    ])
}

fn kimi(text: &str) -> Vec<u8> {
    lines(&[json!({"role": "user", "content": text})])
}

fn cline_task(folder: &str, text: &str) -> Files {
    let said = json!([{"ts": 1893578400000i64, "type": "say", "say": "text", "text": text}]);
    let item =
        json!({"id": "1893578400000", "ts": 1893578400000i64, "task": "Cart", "cwdOnTaskInitialization": folder});
    let at = ".cline/data/tasks/1893578400000";
    let mut out = file(format!("{at}/ui_messages.json"), said.to_string());
    out.extend(file(format!("{at}/history_item.json"), item.to_string()));
    out
}

fn cline_session(folder: &str, text: &str) -> Files {
    let said =
        json!([{"id": "m1", "role": "user", "ts": 1893578400000i64, "content": [{"type": "text", "text": text}]}]);
    let at = ".cline/data/sessions/1893578400000/1893578400000";
    let mut out = file(
        format!("{at}.messages.json"),
        json!({"version": 1, "sessionId": "1893578400000", "messages": said}).to_string(),
    );
    out.extend(file(format!("{at}.json"), json!({"cwd": folder}).to_string()));
    out
}

fn packed(name: &str, transcript: &[u8], time: i64) -> Vec<u8> {
    pack(&[(&format!("{name}.jsonl"), std::str::from_utf8(transcript).unwrap(), time)])
}

/// The same files below another root.
fn moved(files: Files, from: &str) -> Files {
    files.into_iter().map(|(path, bytes)| (format!("two{}", path.strip_prefix(from).unwrap()), bytes)).collect()
}

fn continued(folder: &str, text: &str) -> Files {
    let said = json!({"message": {"role": "user", "content": text}, "contextItems": []});
    let session = json!({"sessionId": "s1", "title": "Cart", "workspaceDirectory": folder, "history": [said]});
    file(".continue/sessions/s1.json", session.to_string())
}

const ROLLOUT: &str = "rollout-2030-01-02T10-00-00-11111111-aaaa-4bbb-8ccc-000000000001";
const PI: &str = "2030-01-02T10-00-00-000Z_s1";

/// Files that are no conversation themselves. The one beside them answers for them.
const BESIDE: &[Case] = &[
    Case {
        what: "claude, the journal of a workflow",
        id: "claude:s1",
        config: "",
        now: |f| file(".claude/projects/p/s1.jsonl", claude(f, &[SAID])),
        older: |_, t| {
            file(".claude/projects/p/s1/subagents/workflows/w/journal.jsonl", lines(&[json!({"type": "x", "for": t})]))
        },
    },
    Case {
        what: "qwen, a file with a further ending",
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        config: "",
        now: |f| file(format!(".qwen/projects/{}/chats/{ID}.jsonl", dashed(f)), qwen(f, SAID)),
        older: |f, t| file(format!(".qwen/projects/{}/chats/{ID}.notes.jsonl", dashed(f)), lines(&[json!({"for": t})])),
    },
    Case {
        what: "gemini, a list without a typed message",
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        config: "",
        now: gemini_now,
        older: |_, t| {
            let entry = json!({"sessionId": ID, "messageId": 0, "type": "info", "message": t, "timestamp": "2030-01-02T10:00:01Z"});
            file(".gemini/tmp/g/logs.json", json!([entry]).to_string())
        },
    },
    Case {
        what: "continue, the list of the sessions",
        id: "continue:s1",
        config: "",
        now: |f| continued(f, SAID),
        older: |f, t| {
            let entry = json!({"sessionId": "s1", "title": t, "dateCreated": "1893578400000", "workspaceDirectory": f});
            file(".continue/sessions/sessions.json", json!([entry]).to_string())
        },
    },
    Case {
        what: "cline, what a task sent",
        id: "cline:1893578400000",
        config: "",
        now: |f| cline_task(f, SAID),
        older: |_, t| {
            let said = json!([{"role": "user", "content": [{"type": "text", "text": t}]}]);
            file(".cline/data/tasks/1893578400000/api_conversation_history.json", said.to_string())
        },
    },
    Case {
        what: "kimi, the wire beside a context",
        id: "kimi:s1",
        config: "",
        now: |_| file(".kimi/sessions/h/s1/context.jsonl", kimi(SAID)),
        older: |_, t| {
            file(
                ".kimi/sessions/h/s1/wire.jsonl",
                lines(&[json!({"timestamp": 1893456000.0, "message": {"type": "x", "payload": {"for": t}}})]),
            )
        },
    },
];

const CASES: &[Case] = &[
    Case { what: "goose, imported", id: "goose:s1", config: "", now: goose_database, older: goose_file },
    Case {
        what: "opencode, migrated",
        id: "opencode:s1",
        config: "",
        now: opencode_database,
        older: |f, t| opencode_files(f, t, false),
    },
    Case {
        what: "opencode, first layout beside a database",
        id: "opencode:s1",
        config: "",
        now: opencode_database,
        older: |f, t| opencode_files(f, t, true),
    },
    Case {
        what: "opencode, first layout beside the second",
        id: "opencode:s1",
        config: "",
        now: |f| opencode_files(f, SAID, false),
        older: |f, t| opencode_files(f, t, true),
    },
    Case {
        what: "gemini, typed messages",
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        config: "",
        now: gemini_now,
        older: |f, t| typed(".gemini", f, t),
    },
    Case {
        what: "gemini, an archive",
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        config: "[[archives]]\npath = \"~/old\"\nsource = \"gemini\"\n",
        now: gemini_now,
        older: |f, t| file("old/session-2030-01-02T10-00-11111111.jsonl", gemini(f, t)),
    },
    Case {
        what: "qwen, typed messages",
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        config: "",
        now: |f| file(format!(".qwen/projects/{}/chats/{ID}.jsonl", dashed(f)), qwen(f, SAID)),
        older: |f, t| typed(".qwen", f, t),
    },
    Case {
        what: "qwen, the archive of the tool",
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        config: "",
        now: |f| file(format!(".qwen/projects/{}/chats/{ID}.jsonl", dashed(f)), qwen(f, SAID)),
        older: |f, t| file(format!(".qwen/projects/{}/chats/archive/{ID}.jsonl", dashed(f)), qwen(f, t)),
    },
    Case {
        what: "cline, a task that a session continues",
        id: "cline:1893578400000",
        config: "",
        now: |f| cline_session(f, SAID),
        older: cline_task,
    },
    Case {
        what: "kimi, an older context",
        id: "kimi:s1",
        config: "",
        now: |_| file(".kimi/sessions/h/s1/context.jsonl", kimi(SAID)),
        older: |_, t| file(".kimi/sessions/h/s1/context_1.jsonl", kimi(t)),
    },
    Case {
        what: "codex, archived by the tool",
        id: "codex:11111111-aaaa-4bbb-8ccc-000000000001",
        config: "",
        now: |f| file(format!(".codex/sessions/{ROLLOUT}.jsonl"), codex(f, SAID)),
        older: |f, t| file(format!(".codex/archived_sessions/{ROLLOUT}.jsonl"), codex(f, t)),
    },
    Case {
        what: "codex, before a revert, in a pack",
        id: "codex:11111111-aaaa-4bbb-8ccc-000000000001",
        config: "[[archives]]\npath = \"~/old\"\nsource = \"codex\"\nfiles = [\"{name}.tar.gz\"]\n",
        now: |f| file(format!(".codex/sessions/{ROLLOUT}_22222222-aaaa-4bbb-8ccc-000000000002.jsonl"), codex(f, SAID)),
        older: |f, t| file(format!("old/{ROLLOUT}.tar.gz"), packed(ROLLOUT, &codex(f, t), 9)),
    },
    Case {
        what: "claude, a pack beside the session",
        id: "claude:s1",
        config: "[[archives]]\npath = \"~/old\"\nsource = \"claude\"\nfiles = [\"{name}.tar.gz\"]\n",
        now: |f| file(".claude/projects/p/s1.jsonl", claude(f, &[SAID])),
        older: |f, t| file("old/s1.tar.gz", packed("s1", claude(f, &[t]).as_bytes(), 9)),
    },
    Case {
        what: "claude, an older pack",
        id: "claude:s1",
        config: "[[archives]]\npath = \"~/old\"\nsource = \"claude\"\nfiles = [\"{name}.*.tar.gz\"]\n",
        now: |f| file("old/s1.2.tar.gz", packed("s1", claude(f, &[SAID]).as_bytes(), 9)),
        older: |f, t| file("old/s1.1.tar.gz", packed("s1", claude(f, &[t]).as_bytes(), 8)),
    },
    Case {
        what: "claude, a copy in an archive",
        id: "claude:s1",
        config: "[[archives]]\npath = \"~/old\"\nsource = \"claude\"\n",
        now: |f| file(".claude/projects/p/s1.jsonl", claude(f, &[SAID])),
        older: |f, t| file("old/s1.jsonl", claude(f, &[t])),
    },
    Case {
        what: "pi, an older pack with another name",
        id: "pi:s1",
        config: "[[archives]]\npath = \"~/old\"\nsource = \"pi\"\nfiles = [\"{name}.tar.gz\"]\n",
        now: |f| file(format!(".pi/agent/sessions/--w--/{PI}.jsonl"), pi(f, SAID)),
        older: |f, t| file("old/mine.tar.gz", packed("mine", &pi(f, t), 8)),
    },
    Case {
        what: "custom, a copy in an archive",
        id: "notes:s1",
        config: "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = { user = [\"me\"], assistant = [] }
fields = { role = \"who\", text = \"text\", folder = \"dir\" }\n[[archives]]\npath = \"~/old\"\nsource = \"notes\"\n",
        now: |f| file("notes/s1.jsonl", lines(&[json!({"who": "me", "dir": f, "text": SAID})])),
        older: |f, t| file("old/s1.jsonl", lines(&[json!({"who": "me", "dir": f, "text": t})])),
    },
    Case {
        what: "pi, another root",
        id: "pi:s1",
        config: "[sources.pi]\nroots = [\"~/two\"]\n",
        now: |f| file(format!(".pi/agent/sessions/--w--/{PI}.jsonl"), pi(f, SAID)),
        older: |f, t| file(format!("two/--w--/{PI}.jsonl"), pi(f, t)),
    },
    Case {
        what: "custom, ids in the records of a compressed file",
        id: "notes:s1",
        config: "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = { user = [\"me\"], assistant = [] }
fields = { id = \"id\", role = \"who\", text = \"text\", folder = \"dir\" }\n",
        now: |f| file("notes/all.jsonl", lines(&[json!({"id": "s1", "who": "me", "dir": f, "text": SAID})])),
        older: |f, t| {
            let line = lines(&[json!({"id": "s1", "who": "me", "dir": f, "text": t})]);
            file("notes/all.jsonl.gz", gzip(&line))
        },
    },
    Case {
        what: "kimi, another root",
        id: "kimi:s1",
        config: "[sources.kimi]\nroots = [\"~/two\"]\n",
        now: |_| file(".kimi/sessions/h/s1/context.jsonl", kimi(SAID)),
        older: |_, t| file("two/sessions/h/s1/context.jsonl", kimi(t)),
    },
    Case {
        what: "continue, another root",
        id: "continue:s1",
        config: "[sources.continue]\nroots = [\"~/two\"]\n",
        now: |f| continued(f, SAID),
        older: |f, t| moved(continued(f, t), ".continue"),
    },
    Case {
        what: "cline, a task in another root",
        id: "cline:1893578400000",
        config: "[sources.cline]\nroots = [\"~/two\"]\n",
        now: |f| cline_task(f, SAID),
        older: |f, t| moved(cline_task(f, t), ".cline/data"),
    },
    Case {
        what: "cline, a session in another root",
        id: "cline:1893578400000",
        config: "[sources.cline]\nroots = [\"~/two\"]\n",
        now: |f| cline_session(f, SAID),
        older: |f, t| moved(cline_session(f, t), ".cline/data"),
    },
    Case {
        what: "goose, a file in another root",
        id: "goose:s1",
        config: "[sources.goose]\nroots = [\"~/two\"]\n",
        now: |f| goose_file(f, SAID),
        older: |f, t| moved(goose_file(f, t), ".local/share/goose"),
    },
    Case {
        what: "opencode, files in another root",
        id: "opencode:s1",
        config: "[sources.opencode]\nroots = [\"~/two\"]\n",
        now: |f| opencode_files(f, SAID, false),
        older: |f, t| moved(opencode_files(f, t, false), OPENCODE),
    },
];

fn is_shown(home: &Home, case: &Case, args: &[&str]) -> bool {
    let list = home.write("exclude.toml", "[[terms]]\nwords = [\"Juniper Bay\"]").display().to_string();
    let args = [&["--exclude-file", &list, "--set", "sources.t3code.enabled=false"], args].concat();
    let search = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100, "subagents": true}});
    let v = home.serve(&args, search.to_string().as_bytes()).0;
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{}: {v:#}", case.what));
    let found = all.iter().find_map(|c| c["ref"].as_str().filter(|r| r.starts_with(case.id)));
    let show = json!({"version": 1, "show": {"ref": found.unwrap_or(case.id), "before": 100, "after": 100}});
    let (shown, code) = home.serve(&args, show.to_string().as_bytes());
    assert_eq!(found.is_some(), code == 0, "{}: search and show agree: {shown:#}", case.what);
    code == 0
}

#[test]
fn a_word_that_only_an_older_copy_has_hides_the_conversation() {
    check(CASES);
}

#[test]
fn a_file_without_a_conversation_hides_the_one_beside_it_only_for_a_word() {
    check(BESIDE);
}

/// The same with a rule about copies: another file answers for these.
#[test]
fn a_file_without_a_conversation_is_no_copy() {
    for case in BESIDE {
        let home = Home::new();
        home.config(case.config);
        home.write("shop/readme", "");
        let folder = home.path("shop").canonicalize().unwrap().display().to_string();
        let files = (case.now)(&folder).into_iter().chain((case.older)(&folder, "for nobody"));
        files.for_each(|(path, bytes)| _ = home.write(&path, bytes));
        assert!(is_shown(&home, case, &["--no-subagents"]), "{}, with a list", case.what);
        let show = json!({"version": 1, "show": {"ref": case.id}});
        let (v, code) = home.serve(&["--no-subagents"], show.to_string().as_bytes());
        assert_eq!(code, 0, "{}: {v:#}", case.what);
        let search = json!({"version": 1, "search": {"queries": ["lantern"]}});
        let v = home.serve(&["--no-subagents"], search.to_string().as_bytes()).0;
        assert_eq!(v["search"]["conversations"].as_array().map(Vec::len), Some(1), "{}: {v:#}", case.what);
    }
}

/// Pi: a file of another program says nothing about a session.
#[test]
fn a_file_of_another_program_hides_nothing() {
    let home = Home::new();
    home.write("shop/readme", "");
    let folder = home.path("shop").canonicalize().unwrap().display().to_string();
    home.write(&format!(".pi/agent/sessions/--w--/{PI}.jsonl"), pi(&folder, SAID));
    home.write(".pi/agent/events.jsonl", lines(&[json!({"type": "started"})]));
    let case = CASES.iter().find(|c| c.id == "pi:s1").unwrap();
    for mode in [&[][..], &["--strict", "--hide-parents"]] {
        assert!(is_shown(&home, case, mode), "{mode:?}");
    }
}

fn check(cases: &[Case]) {
    let wrong = |case: &Case| {
        let mut wrong = vec![];
        for (word, other) in WORDS {
            let home = Home::new();
            home.config(case.config);
            home.write("shop/readme", "");
            let folder = home.path("shop").canonicalize().unwrap().display().to_string();
            let put = |files: Files| files.iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
            put((case.now)(&folder));
            // Kimi does not tell its folder here, and a file of Pi that the user named has
            // an origin that nobody knows. Strict mode refuses both.
            let modes: &[&[&str]] = if ["kimi", "pi"].iter().any(|s| case.id.starts_with(s)) {
                &[&[]]
            } else {
                &[&[], &["--strict", "--hide-parents"]]
            };
            for mode in modes {
                put((case.older)(&folder, other));
                if !is_shown(&home, case, mode) {
                    wrong.push(format!("hidden without the word: {} {other:?} {mode:?}", case.what));
                }
                put((case.older)(&folder, word));
                if is_shown(&home, case, mode) {
                    wrong.push(format!("shown with the word: {} {word:?} {mode:?}", case.what));
                }
            }
        }
        wrong
    };
    let all: Vec<String> = std::thread::scope(|scope| {
        let parts = cases.chunks(cases.len().div_ceil(4));
        let threads: Vec<_> =
            parts.map(|some| scope.spawn(move || some.iter().flat_map(wrong).collect::<Vec<_>>())).collect();
        threads.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(all, Vec::<String>::new());
}

/// What is wrong with a copy.
const WRONG: [&str; 12] = [
    "nothing",
    "another folder",
    "empty",
    "damaged",
    "cut off",
    "a long line",
    "no permission",
    "a dead link",
    "a link to itself",
    "a pipe",
    "a link into a folder without permission",
    "a folder without permission",
];

/// Each older copy is judged as if it was the only one. In a folder that is not allowed it
/// hides, and so does a file that gives no message. That is so for each tool, with a list and
/// without one. When only the text of a file has the id, nobody knows whose copy it is.
#[test]
#[cfg(unix)]
fn an_older_copy_must_pass_the_rules_too() {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut wrong = vec![];
        while let Some(case) = CASES.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
            // The path of these files has no id.
            let is_nameless =
                ["typed messages", "another name", "a compressed file"].iter().any(|s| case.what.ends_with(s));
            // This one is a part of the conversation, like a line of its file.
            if case.what == "kimi, an older context" {
                continue;
            }
            for what in WRONG {
                let is_there = match what {
                    // Some have no folder of their own.
                    "another folder" => (case.older)("/a", SAID) != (case.older)("/b", SAID),
                    // Only these keep each conversation in a folder with its name.
                    "a folder without permission" => {
                        ["kimi, another", "cline, "].iter().any(|s| case.what.starts_with(s))
                    }
                    _ => true,
                };
                if is_there {
                    wrong.extend(judged(case, what, is_nameless));
                }
            }
        }
        wrong
    };
    let wrong: Vec<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4).map(|_| scope.spawn(work)).collect();
        threads.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[cfg(unix)]
fn judged(case: &Case, what: &str, is_nameless: bool) -> Vec<String> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = Home::new();
    home.config(case.config);
    let list = home.write("list.toml", "[[terms]]\nwords = [\"nobody wrote this\"]\n").display().to_string();
    let [shop, shut] = ["shop", "shut"].map(|name| {
        home.write(&format!("{name}/readme"), "");
        home.path(name).canonicalize().unwrap().display().to_string()
    });
    (case.now)(&shop).iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
    let older = (case.older)(if what == "another folder" { &shut } else { &shop }, SAID);
    older.iter().skip(1).for_each(|(path, bytes)| _ = home.write(path, bytes));
    let (path, bytes) = &older[0];
    let at = home.write(path, bytes);
    match what {
        "empty" => std::fs::write(&at, "").unwrap(),
        "damaged" => std::fs::write(&at, "{\"type\n").unwrap(),
        "cut off" => std::fs::write(&at, &bytes[..bytes.len() / 3]).unwrap(),
        "a long line" if !path.ends_with(".gz") => {
            let text = String::from_utf8(bytes.clone()).unwrap();
            let long: String = text.lines().map(|line| format!("{}{line}\n", " ".repeat(1_100_000))).collect();
            std::fs::write(&at, long).unwrap();
        }
        "a long line" => return vec![],
        "no permission" => std::fs::set_permissions(&at, PermissionsExt::from_mode(0o000)).unwrap(),
        "a folder without permission" => {
            std::fs::set_permissions(at.parent().unwrap(), PermissionsExt::from_mode(0o000)).unwrap();
        }
        "a pipe" => {
            std::fs::remove_file(&at).unwrap();
            assert!(std::process::Command::new("mkfifo").arg(&at).status().unwrap().success());
        }
        "a link into a folder without permission" => {
            // The link has the name that counts. Nobody can see what it leads to.
            let there = home.write("locked/file", bytes);
            std::fs::remove_file(&at).unwrap();
            symlink(&there, &at).unwrap();
            std::fs::set_permissions(there.parent().unwrap(), PermissionsExt::from_mode(0o000)).unwrap();
        }
        "a dead link" | "a link to itself" => {
            std::fs::remove_file(&at).unwrap();
            symlink(if what == "a dead link" { "/nowhere/at/all".as_ref() } else { at.as_path() }, &at).unwrap();
        }
        _ => {}
    }
    let mut wrong = vec![];
    for rules in [&["--only-under", &shop][..], &["--no-subagents"]] {
        // Kimi does not tell its folder here.
        if case.id.starts_with("kimi") && rules.len() == 2 {
            continue;
        }
        for list in [&[][..], &["--exclude-file", &list]] {
            let args = [rules, list, &["--set", "limits.line_mb=1"]].concat();
            let search = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100}});
            let v = home.serve(&args, search.to_string().as_bytes()).0;
            let is_found = v["search"]["conversations"].as_array().is_some_and(|all| !all.is_empty());
            let show = json!({"version": 1, "show": {"ref": case.id}});
            let got = (is_found, home.serve(&args, show.to_string().as_bytes()).1 == 0);
            let is_good = what == "nothing" || what == "another folder" && rules.len() == 1;
            // With a list, some of these hide all of the tool.
            let is_limit = is_nameless && what != "another folder" && (list.is_empty() || got == (true, true));
            if got != (is_good || is_limit, is_good || is_limit) {
                wrong.push(format!("{}, {what}, {}, a list: {}: {got:?}", case.what, rules[0], !list.is_empty()));
            }
        }
    }
    if what == "a link into a folder without permission" {
        std::fs::set_permissions(home.path("locked"), PermissionsExt::from_mode(0o755)).unwrap();
    }
    if what == "a folder without permission" {
        std::fs::set_permissions(at.parent().unwrap(), PermissionsExt::from_mode(0o755)).unwrap();
    }
    wrong
}

/// The row of a session is in the database, with or without its messages. It decides whether
/// the session is archived and what the rules hear. Messages that only the files have are found.
#[test]
fn a_row_without_messages_counts_and_the_files_have_the_messages() {
    let said = r#"{"text":"a lantern"}"#;
    let mut wrong = vec![];
    for table in ["session", "session_v2"] {
        for store in ["", "session_message", "message"] {
            for has_messages in [false, true] {
                // Version 2 has no messages in this table.
                if store.is_empty() && has_messages || table == "session_v2" && store == "message" {
                    continue;
                }
                for (row, folder, title, mark) in [
                    ("plain", "shop", "Cart", "null"),
                    ("archived", "shop", "Cart", "1"),
                    ("title", "shop", "Juniper Bay", "null"),
                    ("folder", "Juniper Bay", "Cart", "null"),
                ] {
                    let home = Home::new();
                    let at = |name: &str| {
                        home.write(&format!("{name}/readme"), "");
                        home.path(name).canonicalize().unwrap().display().to_string()
                    };
                    let (shop, folder, bay) = (at("shop"), at(folder), at("Juniper Bay"));
                    let mut sql = format!(
                        "create table {table}(id text primary key, parent_id text, fork_session_id text, directory text,
                           title text, time_created integer, time_updated integer, time_archived integer);
                         insert into {table} values('s1', null, null, '{folder}', '{title}', 1, 1, {mark});"
                    );
                    if !store.is_empty() {
                        sql += &format!(
                            "create table {store}(id text primary key, session_id text, type text, time_created integer, data text);
                             create table part(id text primary key, message_id text, session_id text, data text);"
                        );
                    }
                    if has_messages {
                        let data = if store == "message" { r#"{"role":"user"}"# } else { said };
                        sql += &format!(
                            r#"insert into {store} values('m1', 's1', 'user', 1, '{data}');
                               insert into part values('p1', 'm1', 's1', '{{"type":"text","text":"a lantern"}}');"#
                        );
                    }
                    opencode_files(&shop, SAID, false).iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
                    let word = home.write("word.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
                    let place = home.write("place.toml", format!("folders = [{bay:?}]\n")).display().to_string();
                    let answers = |flags: &[&str]| {
                        let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
                        let v = home.serve(flags, ask.as_bytes()).0;
                        let count = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}")).len();
                        let show = json!({"version": 1, "show": {"ref": "opencode:s1"}}).to_string();
                        let v = home.serve(flags, show.as_bytes()).0;
                        // The title is in the row and in the file.
                        let ask = json!({"version": 1, "search": {"queries": ["cart"]}}).to_string();
                        let titled = home.serve(flags, ask.as_bytes()).0;
                        let titled = titled["search"]["conversations"].as_array().unwrap();
                        assert!(titled.len() <= 1, "{titled:#?}");
                        // Two states of one session would have a longer name.
                        assert!(titled.iter().all(|c| c["ref"] == "opencode:s1"), "{titled:#?}");
                        (count, v.to_string().matches("a lantern").count())
                    };
                    let word = ["--exclude-file", &word];
                    let place = ["--exclude-file", &place];
                    assert_eq!(answers(&word), (1, 1), "control: only the files");
                    let (path, bytes) = &database(&format!("{OPENCODE}/opencode.db"), &sql)[0];
                    home.write(path, bytes);
                    for (flags, is_shown) in [
                        (&[][..], true),
                        (&["--no-archive"], row != "archived"),
                        (&word, !matches!(row, "title" | "folder")),
                        (&place, row != "folder"),
                        (&["--only-under", &shop], row != "folder"),
                    ] {
                        // Without a table of messages the layout is unknown, and then a rule hides.
                        let is_known = !store.is_empty() || flags.first() != Some(&"--exclude-file");
                        let (got, want) = (answers(flags), if is_shown && is_known { (1, 1) } else { (0, 0) });
                        if got != want {
                            wrong.push(format!(
                                "{table} {store:?} messages {has_messages}, {row}, {flags:?}: {got:?}, not {want:?}"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The old row of a session stays beside the new one. A rule about titles counts for both, also
/// when only the files have the messages and there is no table for them.
#[test]
fn each_title_of_a_session_of_opencode_can_hide() {
    for hidden in ["", "session", "session_v2"] {
        for has_messages in [false, true] {
            let home = Home::new();
            home.write("shop/readme", "");
            let shop = home.path("shop").canonicalize().unwrap().display().to_string();
            let mut sql = String::new();
            for table in ["session", "session_v2"] {
                let title = if table == hidden { "Juniper Bay" } else { "Cart" };
                sql += &format!(
                    "create table {table}(id text primary key, parent_id text, directory text, title text,
                       time_created integer, time_updated integer, time_archived integer);
                     insert into {table} values('s1', null, '{shop}', '{title}', 1, 1, null);"
                );
            }
            sql += "create table message(id text primary key, session_id text, time_created integer, data text);
                    create table part(id text primary key, message_id text, session_id text, data text);";
            if has_messages {
                sql += "create table session_message(id text primary key, session_id text, type text,
                          time_created integer, data text);";
            }
            opencode_files(&shop, SAID, false).iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
            let (path, bytes) = &database(&format!("{OPENCODE}/opencode.db"), &sql)[0];
            home.write(path, bytes);
            let list = home.write("titles.toml", "titles = [\"Juniper Bay\"]\n").display().to_string();
            let ask = |ask: Value| home.serve(&["--exclude-file", &list], ask.to_string().as_bytes()).0;
            let found = ask(json!({"version": 1, "search": {"queries": ["lantern"]}}));
            let show = ask(json!({"version": 1, "show": {"ref": "opencode:s1"}}));
            let got = (found["search"]["conversations"].as_array().unwrap().len(), show["show"].is_object());
            assert_eq!(got, (usize::from(hidden.is_empty()), hidden.is_empty()), "{hidden:?}, {has_messages}");
        }
    }
}

/// A compressed copy beside a plain file can be opened, and what is in it is no record.
#[test]
fn a_damaged_copy_of_a_file_of_opencode_hides() {
    let mut wrong = vec![];
    for is_first in [false, true] {
        for kind in ["/message/", "/part/"] {
            for (text, is_shown) in
                [("{}", true), ("{\"text\": \"a lan", false), ("", false), ("[]", false), ("7", false)]
            {
                let home = Home::new();
                for (path, bytes) in opencode_files("/w/shop", SAID, is_first) {
                    home.write(&path, bytes);
                    if path.contains(kind) {
                        home.write(&format!("{path}.gz"), gzip(text.as_bytes()));
                    }
                }
                let word = home.write("word.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
                let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
                for (flags, want) in [(&[][..], true), (&["--exclude-file", &word], is_shown)] {
                    let v = home.serve(flags, ask.as_bytes()).0;
                    if v["search"]["conversations"].as_array().unwrap().len() != usize::from(want) {
                        wrong.push(format!("{is_first} {kind} {text:?} {flags:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The config leaves out the JSON files, so the row in the database is all there is.
#[test]
fn a_row_of_opencode_is_shown_when_the_files_are_left_out() {
    for is_first in [false, true] {
        for (config, has_messages) in [
            ("", true),
            ("exclude_files = [\"other/**\"]", true),
            ("exclude_files = [\"storage/session/*/*.json\", \"project/**\"]", false),
            ("exclude_files = [\"storage\", \"project\"]", false),
            ("exclude_files = [\"**/s1.json\"]", false),
            ("files = [\"opencode*.db\"]", false),
        ] {
            let home = Home::new();
            home.config(&format!("[sources.opencode]\n{config}\n"));
            opencode_files("/w/shop", SAID, is_first).iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
            let sql = "create table session(id text primary key, parent_id text, directory text, title text,
                         time_created integer, time_updated integer, time_archived integer);
                       create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
                       insert into session values('s1', null, '/w/shop', 'Cart', 1, 1, null);";
            let (path, bytes) = &database(&format!("{OPENCODE}/opencode.db"), sql)[0];
            home.write(path, bytes);
            let run = home.run(&["show", "opencode:s1"]);
            assert_eq!((run.code, run.out.contains(SAID)), (0, has_messages), "{is_first} {config}: {run:?}");
        }
    }
}

/// Beside a file, a link with the name of a copy can lead back to that file. It is no copy.
#[test]
fn a_link_to_the_same_file_of_opencode_hides_nothing() {
    for is_first in [false, true] {
        for (end, link) in [(".gz", ""), (".zst", ""), (".gz", ".zst"), (".zst", ".gz"), ("", ".gz"), ("", ".zst")] {
            let home = Home::new();
            for (path, bytes) in opencode_files("/w/shop", SAID, is_first) {
                let packed = match end {
                    ".gz" => gzip(&bytes),
                    ".zst" => zstd::encode_all(&bytes[..], 3).unwrap(),
                    _ => bytes,
                };
                let file = home.write(&format!("{path}{end}"), packed);
                std::os::unix::fs::symlink(file.file_name().unwrap(), home.path(&format!("{path}{link}"))).unwrap();
            }
            let word = home.write("word.toml", "[[terms]]\nwords = [\"Maple Bay\"]\n").display().to_string();
            let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
            let v = home.serve(&["--exclude-file", &word], ask.as_bytes()).0;
            let found = home.json(&["lantern"])["conversations"].as_array().unwrap().len();
            let shown = home.run(&["show", "opencode:s1"]).out.matches(SAID).count();
            let served = v["search"]["conversations"].as_array().map_or(9, Vec::len);
            assert_eq!((found, served, shown), (1, 1, 1), "{is_first} {end:?} {link:?}: {v:#}");
        }
    }
}

/// The patterns count from the root in the config, which can lie above the data folder.
#[test]
fn the_patterns_for_opencode_count_from_the_root() {
    const DB: &str = "\"work/opencode*.db\"";
    const JSON: &str = "\"work/storage/session/*/*.json\", \"work/project/*/storage/session/info/*.json\"";
    let row = |folder: &str| {
        let sql = format!(
            "create table session(id text primary key, parent_id text, directory text, title text,
               time_created integer, time_updated integer, time_archived integer);
             create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
             insert into session values('s1', null, '{folder}', 'Cart', 1, 1, null);"
        );
        database("opencode.db", &sql).remove(0).1
    };
    let mut wrong = Vec::new();
    for is_first in [false, true] {
        for (config, has_messages) in [
            (format!("roots = [\"~/stores\"]\nfiles = [{DB}, {JSON}]"), true),
            ("roots = [\"~/stores\"]\nfiles = [\"**/opencode*.db\", \"**/*1.json\"]".to_owned(), true),
            ("roots = [\"~/stores/work\"]".to_owned(), true),
            ("roots = [\"~/stores/*\"]".to_owned(), true),
            (format!("roots = [\"~/stores\"]\nfiles = [{DB}]"), false),
            // This names nothing below the root.
            (
                format!("roots = [\"~/stores\"]\nfiles = [{DB}, {JSON}]\nexclude_files = [\"storage\", \"project\"]"),
                true,
            ),
            (
                format!(
                    "roots = [\"~/stores\"]\nfiles = [{DB}, {JSON}]\nexclude_files = [\"work/storage\", \"work/project\"]"
                ),
                false,
            ),
        ] {
            for (own, other) in [("shop", "shop"), ("shop", "bank")] {
                let home = Home::new();
                home.config(&format!("[sources.t3code]\nenabled = false\n[sources.opencode]\n{config}\n"));
                for name in ["shop/readme", "bank/readme"] {
                    home.write(name, "");
                }
                let at = |name: &str| home.path(name).canonicalize().unwrap().display().to_string();
                for (path, bytes) in opencode_files(&at(own), SAID, is_first) {
                    home.write(&path.replace(OPENCODE, "stores/work"), bytes);
                }
                // Only the row names the second folder.
                home.write("stores/work/opencode.db", row(&at(other)));
                let mut judge = |what: &str, got: usize, want: usize| {
                    if got != want {
                        wrong.push(format!("{is_first} {other} {what}: {got}, not {want}: {config}"));
                    }
                };
                let run = home.run(&["show", "opencode:s1"]);
                judge("show fails", usize::from(run.code != 0), 0);
                judge("show", run.out.matches(SAID).count(), usize::from(has_messages));
                let found = &home.json(&["lantern"])["conversations"];
                judge("search", found.as_array().unwrap().len(), usize::from(has_messages));
                judge("name", usize::from(!has_messages || found[0]["ref"] == "opencode:s1"), 1);
                let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
                let list = home.write("bank.toml", format!("folders = [\"{}\"]\n", at("bank"))).display().to_string();
                let is_shown = usize::from(has_messages && other == "shop");
                for flags in [&["--exclude-file", &list][..], &["--only-under", &at("shop")]] {
                    for strict in [&[][..], &["--strict"]] {
                        let v = home.serve(&[flags, strict].concat(), ask.as_bytes()).0;
                        let got = v["search"]["conversations"].as_array().map_or(9, Vec::len);
                        judge(&format!("{} {strict:?}", flags[0]), got, is_shown);
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A variable can name the database, which is then a root of its own beside the files.
#[test]
fn a_database_of_opencode_with_another_name_leaves_the_messages_to_the_files() {
    let sql = "create table session(id text primary key, parent_id text, directory text, title text,
                 time_created integer, time_updated integer, time_archived integer);
               create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
               insert into session values('s1', null, '/w/shop', 'Cart', 1, 1, null);";
    for (config, has_messages) in [("", true), ("exclude_files = [\"storage\", \"project\"]", false)] {
        for is_first in [false, true] {
            let home = Home::new();
            home.config(&format!("[sources.opencode]\n{config}\n"));
            opencode_files("/w/shop", SAID, is_first).iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
            home.write(&format!("{OPENCODE}/own.db"), &database("own.db", sql)[0].1);
            let run = home.command(&["show", "opencode:s1"]).env("OPENCODE_DB", "own.db").output().unwrap();
            let out = String::from_utf8_lossy(&run.stdout);
            let got = (run.status.code(), out.matches(SAID).count());
            assert_eq!(got, (Some(0), usize::from(has_messages)), "{is_first} {config}: {out}");
        }
    }
}

/// The config can name a database that has another name. Only its row knows that the session was
/// archived, or got a title with a word of the list.
#[test]
fn a_database_of_opencode_with_another_name_counts_for_the_files_beside_it() {
    let list = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
    let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
    let changes = [
        ("", [1, 1]),
        ("update session set time_archived = 1", [0, 1]),
        ("update session set title = 'Juniper Bay'", [1, 0]),
    ];
    let configs = [
        ("files = [\"*.db\", \"storage/session/*/*.json\", \"project/*/storage/session/info/*.json\"]", false),
        ("files = [\"*.db\", \"storage/session/*/*.json\", \"project/*/storage/session/info/*.json\"]", true),
    ];
    let mut wrong = Vec::new();
    for (config, is_link) in configs {
        for is_first in [false, true] {
            for (change, want) in changes {
                let home = Home::new();
                home.config(&format!("[sources.opencode]\n{config}\n"));
                let list = home.write("list.toml", list).display().to_string();
                opencode_files("/w/shop", SAID, is_first).iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
                let sql = format!(
                    "create table session(id text primary key, parent_id text, directory text, title text,
                       time_created integer, time_updated integer, time_archived integer);
                     create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
                     insert into session values('s1', null, '/w/shop', 'Cart', 1, 1, null); {change};"
                );
                let own = format!("{OPENCODE}/own.db");
                let real = home.write(if is_link { "disk/a.db" } else { &own }, &database("own.db", &sql)[0].1);
                if is_link {
                    std::os::unix::fs::symlink(real, home.path(&own)).unwrap();
                }
                for (rule, want) in [&["--no-archive"][..], &["--exclude-file", &list]].into_iter().zip(want) {
                    let v = home.serve(rule, ask.as_bytes()).0;
                    let got = v["search"]["conversations"].as_array().map_or(9, Vec::len);
                    if got != want {
                        wrong.push(format!(
                            "{config} link {is_link} {is_first} {change} {}: {got}, not {want}",
                            rule[0]
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The database of one tool is not a lost one for another source that reads the same folder.
#[test]
fn two_sources_on_one_folder_both_show_their_conversations() {
    let own = |kind: &str| {
        format!(
            "[custom.notes]\nkind = \"sqlite\"\nroots = [\"~/{kind}\"]\nfiles = [\"**/*.db\"]\nquery = \"select * from chats\"\n"
        )
    };
    let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
    for (folder, files) in [(".local/share/goose", goose_database("/w/shop")), (OPENCODE, opencode_database("/w/shop"))]
    {
        let home = Home::new();
        home.config(&own(folder));
        let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
        for (path, bytes) in &files {
            let db = rusqlite::Connection::open(home.write(path, bytes)).unwrap();
            db.execute_batch(
                "create table chats(id text, role text, text text, folder text);
                 insert into chats values('n1', 'user', 'a lantern in a note', '/w/shop');",
            )
            .unwrap();
        }
        for rule in [&["--exclude-file", &list][..], &["--hide-parents"], &["--no-archive"], &[]] {
            let v = home.serve(rule, ask.as_bytes()).0;
            let found = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{folder} {rule:?}: {v:#}"));
            let mut names: Vec<&str> = found.iter().map(|c| c["ref"].as_str().unwrap()).collect();
            names.sort_unstable();
            assert_eq!(names.len(), 2, "{folder} {rule:?}: {v:#}");
            assert!(names.contains(&"notes:n1"), "{folder} {rule:?}: {names:?}");
        }
    }
}

/// A source can leave out the database of another tool in its folder. It is then not a lost one.
#[test]
fn a_database_that_a_source_excludes_is_not_lost_for_it() {
    let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
    for (place, exclude) in
        [("", "opencode.db"), ("other/", "other/opencode.db"), ("other/", "other"), ("a/other/", "a")]
    {
        let home = Home::new();
        home.config(&format!(
            "[sources.goose]\ndefault_roots = false\nroots = [\"~/all\"]\nfiles = [\"**/*.db\", \"**/*.jsonl\"]\nexclude_files = [\"{exclude}\"]\n\
             [sources.opencode]\ndefault_roots = false\nroots = [\"~/all\"]\nfiles = [\"**/opencode.db\"]\n"
        ));
        let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
        home.write("all/sessions/sessions.db", &goose_database("/w/shop")[0].1);
        home.write(&format!("all/{place}opencode.db"), &opencode_database("/w/shop")[0].1);
        for rule in [&["--exclude-file", &list][..], &["--hide-parents"], &["--no-archive"], &[]] {
            let v = home.serve(rule, ask.as_bytes()).0;
            let found = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{exclude} {rule:?}: {v:#}"));
            let mut names: Vec<&str> = found.iter().map(|c| c["ref"].as_str().unwrap()).collect();
            names.sort_unstable();
            assert_eq!(names, ["goose:s1", "opencode:s1"], "{exclude} {rule:?}: {v:#}");
        }
    }
}

/// Only the row of a session tells that it is a subagent. Its messages are only in the files.
#[test]
fn a_subagent_that_only_the_database_knows_is_left_out() {
    for table in ["session", "session_v2"] {
        for is_first in [false, true] {
            let home = Home::new();
            opencode_files("/w/shop", SAID, is_first).iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
            let ask = json!({"version": 1, "search": {"queries": ["lantern"], "subagents": true}}).to_string();
            let count = |flags: &[&str]| {
                let v = home.serve(flags, ask.as_bytes()).0;
                v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}")).len()
            };
            for (parent, left) in [("null", 1), ("'s0'", 0)] {
                let sql = format!(
                    "create table {table}(id text primary key, parent_id text, directory text, title text,
                       time_created integer, time_updated integer, time_archived integer);
                     create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
                     insert into {table} values('s1', {parent}, '/w/shop', 'Cart', 1, 1, null);"
                );
                let (path, bytes) = &database(&format!("{OPENCODE}/opencode.db"), &sql)[0];
                home.write(path, bytes);
                assert_eq!((count(&[]), count(&["--no-subagents"])), (1, left), "{table} {is_first} {parent}");
            }
        }
    }
}

/// The database knows that a conversation was archived, or moved to another folder. The
/// JSON files that OpenCode wrote before do not know it, whatever tables the database has.
#[test]
fn an_older_copy_of_opencode_does_not_come_back() {
    let columns = "(id text primary key, parent_id text, fork_session_id text, directory text, title text,
        time_created integer, time_updated integer, time_archived integer)";
    let messages = "(id text primary key, session_id text, type text, time_created integer, data text)";
    let said = r#"{"text":"a lantern"}"#;
    let mut wrong = vec![];
    for (table, store) in [
        ("session_v2", "session_message"),
        ("session", "session_message"),
        ("session", "migration_v1_api_message"),
        ("session", "message"),
    ] {
        for is_first in [false, true] {
            for (is_moved, archived, is_shown) in [(false, "null", true), (false, "1", false), (true, "null", false)] {
                let home = Home::new();
                home.write("shop/readme", "");
                home.write("bank/readme", "");
                let at = |name: &str| home.path(name).canonicalize().unwrap().display().to_string();
                let (old, now) = (at("shop"), at(if is_moved { "bank" } else { "shop" }));
                let mut sql = format!(
                    "create table {table}{columns}; insert into {table} values('s1', null, null, '{now}', 'Cart', 1, 1, {archived});"
                );
                sql += &if store == "message" {
                    r#"create table message(id text primary key, session_id text, time_created integer, data text);
                       create table part(id text primary key, message_id text, session_id text, data text);
                       insert into message values('m1', 's1', 1, '{"role":"user"}');
                       insert into part values('p1', 'm1', 's1', '{"type":"text","text":"a lantern"}');"#
                        .to_owned()
                } else {
                    format!(
                        "create table {store}{messages}; insert into {store} values('m1', 's1', 'user', 1, '{said}');"
                    )
                };
                let files = [database(&format!("{OPENCODE}/opencode.db"), &sql), opencode_files(&old, SAID, is_first)];
                files.concat().iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
                let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
                let v = home.serve(&["--no-archive", "--only-under", &old], ask.as_bytes()).0;
                let count = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}")).len();
                let show = json!({"version": 1, "show": {"ref": "opencode:s1"}}).to_string();
                let code = home.serve(&["--no-archive", "--only-under", &old], show.as_bytes()).1;
                if (count, code == 0) != (usize::from(is_shown), is_shown) {
                    wrong.push(format!(
                        "{table} {store} {is_first} moved {is_moved} archived {archived}: {count} {code}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The plain file of a session names an open folder, and only a compressed one beside it
/// has the word, the title, the folder or the other session.
#[test]
fn a_compressed_session_file_of_opencode_beside_the_plain_one_counts() {
    let session = |more: Value| {
        let mut v = json!({"id": "ses_1", "projectID": "p1", "directory": "/w/open", "title": "Cart",
            "version": "1.1.30", "time": {"created": 1893456000000i64, "updated": 1893456000000i64}});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v.to_string()
    };
    let word = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
    let cases = [
        (json!({"note": "at Juniper Bay"}), word),
        (json!({"title": "At Juniper Bay"}), word),
        (json!({"directory": "/w/Juniper Bay"}), word),
        (json!({"directory": "/w/shut"}), "folders = [\"/w/shut\"]\n"),
        (json!({"title": "Cedar plan"}), "titles = [\"*Cedar*\"]\n"),
        (json!({"parentID": "ses_2"}), "folders = [\"/w/other\"]\n"),
    ];
    let first = (
        "project/w/storage/session/info",
        "project/w/storage/session/message/ses_1",
        "project/w/storage/session/part/ses_1/msg_1",
    );
    let later = ("storage/session/p1", "storage/message/ses_1", "storage/part/msg_1");
    for (own, messages, parts) in [first, later] {
        for (says, rules) in &cases {
            for (end, is_bad) in [(".zst", true), (".gz", true), (".zst", false), (".gz", false)] {
                let home = Home::new();
                let data = ".local/share/opencode";
                let message =
                    json!({"id": "msg_1", "sessionID": "ses_1", "role": "user", "time": {"created": 1893456000000i64}});
                let part = json!({"id": "prt_1", "messageID": "msg_1", "sessionID": "ses_1", "type": "text", "text": "a lantern"});
                home.write(&format!("{data}/{messages}/msg_1.json"), message.to_string());
                home.write(&format!("{data}/{parts}/prt_1.json"), part.to_string());
                home.write(&format!("{data}/{own}/ses_1.json"), session(json!({})));
                let other = session(json!({"id": "ses_2", "directory": "/w/other"}));
                home.write(&format!("{data}/{own}/ses_2.json"), other);
                let copy = session(if is_bad { says.clone() } else { json!({}) });
                let packed =
                    if end == ".gz" { gzip(copy.as_bytes()) } else { zstd::encode_all(copy.as_bytes(), 3).unwrap() };
                home.write(&format!("{data}/{own}/ses_1.json{end}"), packed);
                let list = home.write("list.toml", rules).display().to_string();
                let args = ["--exclude-file", &list];
                for ask in [
                    json!({"version": 1, "search": {"queries": ["lantern"]}}),
                    json!({"version": 1, "show": {"ref": "opencode:ses_1"}}),
                ] {
                    let (v, _) = home.serve(&args, ask.to_string().as_bytes());
                    assert_ne!(v.to_string().contains("a lantern"), is_bad, "{own} {says} {end} {ask}: {v:#}");
                }
            }
        }
    }
}

/// Each message of OpenCode names the folder that it ran in, and so does a compressed copy
/// beside it.
#[test]
fn a_folder_in_a_compressed_copy_of_a_message_counts() {
    let mut wrong = vec![];
    for is_first in [false, true] {
        for end in [".zst", ".gz"] {
            for has_metadata in [false, true] {
                let home = Home::new();
                let folder = |name: &str| {
                    home.write(&format!("{name}/a"), "");
                    home.path(name).canonicalize().unwrap().display().to_string()
                };
                let (open, shut) = (folder("open"), folder("shut"));
                home.config("[sources.t3code]\nenabled = false\n");
                let files = opencode_files(&open, SAID, is_first);
                files.iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
                let (path, bytes) = files.iter().find(|(path, _)| path.contains("/message/")).unwrap();
                let copy = |folder: &str| {
                    let mut v: Value = serde_json::from_slice(bytes).unwrap();
                    if has_metadata {
                        v["metadata"] = json!({"assistant": {"path": {"cwd": folder}}});
                    } else {
                        v["path"] = json!({"cwd": folder});
                    }
                    let text = v.to_string();
                    let packed = if end == ".gz" {
                        gzip(text.as_bytes())
                    } else {
                        zstd::encode_all(text.as_bytes(), 3).unwrap()
                    };
                    home.write(&format!("{path}{end}"), packed);
                };
                let list = home.write("list.toml", format!("folders = [\"{shut}\"]\n")).display().to_string();
                let word = home.write("word.toml", "[[terms]]\nwords = [\"Maple Bay\"]\n").display().to_string();
                for (named, is_shown) in [(&open, true), (&shut, false)] {
                    copy(named);
                    for args in [
                        &["--exclude-file", &list][..],
                        &["--only-under", &open, "--exclude-file", &word],
                        &["--only-under", &open, "--strict"],
                        &["--only-under", &open, "--hide-parents"],
                    ] {
                        for ask in [
                            json!({"version": 1, "search": {"queries": ["lantern"]}}),
                            json!({"version": 1, "show": {"ref": "opencode:s1"}}),
                        ] {
                            let (v, _) = home.serve(args, ask.to_string().as_bytes());
                            if v.to_string().contains(SAID) != is_shown {
                                wrong.push(format!("{is_first} {end} {has_metadata} {is_shown} {args:?} {ask}"));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join("\n"));
}

/// What only a compressed copy of a message says about the folder can hide a conversation. It
/// allows nothing, and it is not the folder that is shown.
#[test]
fn a_folder_that_only_a_compressed_copy_has_allows_nothing() {
    let mut wrong = vec![];
    for is_first in [false, true] {
        for end in [".zst", ".gz"] {
            let home = Home::new();
            let folder = |name: &str| {
                home.write(&format!("{name}/a"), "");
                home.path(name).canonicalize().unwrap().display().to_string()
            };
            let (open, more, shut) = (folder("open"), folder("open/more"), folder("shut"));
            home.config("[sources.t3code]\nenabled = false\n");
            let list = home.write("list.toml", format!("folders = [\"{shut}\"]\n")).display().to_string();
            for (path, bytes) in opencode_files(&open, SAID, is_first) {
                let mut v: Value = serde_json::from_slice(&bytes).unwrap();
                v.as_object_mut().unwrap().remove("directory");
                home.write(&path, v.to_string());
            }
            let files = opencode_files(&open, SAID, is_first);
            let (path, bytes) = files.iter().find(|(path, _)| path.contains("/message/")).unwrap();
            let message = |folder: Option<&String>| {
                let mut v: Value = serde_json::from_slice(bytes).unwrap();
                folder.into_iter().for_each(|f| v["path"] = json!({"cwd": f}));
                v.to_string().into_bytes()
            };
            for (plain, copy, is_shown) in [
                (None, &open, false),
                (None, &shut, false),
                (Some(&open), &open, true),
                (Some(&open), &more, true),
                (Some(&open), &shut, false),
                (Some(&shut), &open, false),
            ] {
                home.write(path, message(plain));
                let copy = message(Some(copy));
                let packed = if end == ".gz" { gzip(&copy) } else { zstd::encode_all(&copy[..], 3).unwrap() };
                home.write(&format!("{path}{end}"), packed);
                let all = home.json(&["lantern"]);
                let own = &all["conversations"][0];
                if own["ref"] != "opencode:s1" || own["folder"].as_str() != plain.map(String::as_str) {
                    wrong.push(format!("{is_first} {end} {plain:?}: {own}"));
                }
                for args in [
                    &["--exclude-file", &list][..],
                    &["--only-under", &open],
                    &["--strict"],
                    &["--only-under", &open, "--strict"],
                ] {
                    // Strict mode alone forbids no folder. It only wants to know it.
                    let is_shown = is_shown || args == ["--strict"] && plain.is_some();
                    for ask in [
                        json!({"version": 1, "search": {"queries": ["lantern"]}}),
                        json!({"version": 1, "show": {"ref": "opencode:s1"}}),
                    ] {
                        let (v, _) = home.serve(args, ask.to_string().as_bytes());
                        if v.to_string().contains(SAID) != is_shown {
                            wrong.push(format!("{is_first} {end} {plain:?} {is_shown} {args:?} {ask}"));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join("\n"));
}

/// A message of OpenCode can name a second folder, or have a role that threadgrep does not
/// know. Such a folder can hide the conversation too, and it allows nothing.
#[test]
fn every_folder_in_a_message_of_opencode_can_hide() {
    let mut wrong = vec![];
    for store in ["files", "first files", "database"] {
        for what in ["second folder", "unknown role"] {
            let home = Home::new();
            let folder = |name: &str| {
                home.write(&format!("{name}/a"), "");
                home.path(name).canonicalize().unwrap().display().to_string()
            };
            let (open, more, shut) = (folder("open"), folder("open/more"), folder("shut"));
            // The folder of the session, the first one of the message, and the one in question.
            for (own, first, last, is_shown) in [
                (Some(&open), None, &shut, false),
                (Some(&open), None, &more, true),
                (Some(&open), Some(&open), &shut, false),
                (Some(&open), Some(&open), &more, true),
                (None, Some(&open), &shut, false),
                (None, Some(&open), &more, true),
                (None, Some(&shut), &open, false),
                (None, None, &open, false),
            ] {
                // Alone in its message, such a folder is the first one.
                if what == "second folder" && first.is_none() {
                    continue;
                }
                let mut files = opencode_files(&open, SAID, store == "first files");
                let mut message: Value = serde_json::from_slice(&files[1].1).unwrap();
                first.into_iter().for_each(|f| message["path"] = json!({"cwd": f}));
                let mut other = message.clone();
                (other["id"], other["role"]) = (json!("m0"), json!("narrator"));
                other["path"] = json!({"cwd": last});
                if what == "second folder" {
                    message["metadata"] = json!({"assistant": {"path": {"cwd": last}}});
                }
                if store == "database" {
                    let (own, part) =
                        (own.map_or("null".into(), |f| format!("'{f}'")), String::from_utf8_lossy(&files[2].1));
                    let mut sql = format!(
                        "create table session(id text primary key, parent_id text, directory text, title text,
                           time_created integer, time_updated integer, time_archived integer);
                         create table message(id text, session_id text, time_created integer, data text);
                         create table part(id text, message_id text, session_id text, data text);
                         insert into session values('s1', null, {own}, 'Cart', 1, 1, null);
                         insert into message values('m1', 's1', 2, '{message}');
                         insert into part values('p1', 'm1', 's1', '{part}');"
                    );
                    if what == "unknown role" {
                        sql += &format!("insert into message values('m0', 's1', 1, '{other}');");
                    }
                    files = database(&format!("{OPENCODE}/opencode.db"), &sql);
                } else {
                    let mut session: Value = serde_json::from_slice(&files[0].1).unwrap();
                    session["directory"] = json!(own);
                    files[0].1 = session.to_string().into_bytes();
                    files[1].1 = message.to_string().into_bytes();
                    if what == "unknown role" {
                        files.push((files[1].0.replace("m1.json", "m0.json"), other.to_string().into_bytes()));
                    }
                }
                files.iter().for_each(|(path, bytes)| _ = home.write(path, bytes));
                let case = format!("{store}, {what}: {own:?} {first:?} {last}");
                let found = home.json(&["lantern"]);
                if found["conversations"][0]["folder"].as_str() != own.or(first).map(String::as_str) {
                    wrong.push(format!("{case}: {found}"));
                }
                for ask in [
                    json!({"version": 1, "search": {"queries": ["lantern"]}}),
                    json!({"version": 1, "show": {"ref": "opencode:s1"}}),
                ] {
                    let (v, _) = home.serve(&["--only-under", &open], ask.to_string().as_bytes());
                    if v.to_string().contains(SAID) != is_shown {
                        wrong.push(format!("{case} {is_shown} {ask}"));
                    }
                }
                std::fs::remove_dir_all(home.path(OPENCODE)).unwrap();
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join("\n"));
}

/// Somebody compressed the session file, or all files, and removed the plain ones or not.
/// A row in the database without messages neither hides the conversation nor stands beside it.
#[test]
fn compressed_files_of_opencode_are_read_like_plain_ones() {
    let mut wrong = vec![];
    for is_first in [false, true] {
        for end in [".zst", ".gz"] {
            for what in ["session", "message", "part", "all"] {
                for (has_plain, has_row) in [(false, false), (false, true), (true, false), (true, true)] {
                    for text in [SAID, "a lantern for Juniper Bay"] {
                        let home = Home::new();
                        // The word is in the compressed files only.
                        for ((path, bytes), (_, clean)) in opencode_files("/w/shop", text, is_first)
                            .into_iter()
                            .zip(opencode_files("/w/shop", SAID, is_first))
                        {
                            let kind = if path.contains("/part/") {
                                "part"
                            } else if path.contains("/message/") {
                                "message"
                            } else {
                                "session"
                            };
                            let is_packed = what == "all" || what == kind;
                            if is_packed {
                                home.write(
                                    &format!("{path}{end}"),
                                    if end == ".gz" { gzip(&bytes) } else { zstd::encode_all(&bytes[..], 3).unwrap() },
                                );
                            }
                            if !is_packed || has_plain {
                                home.write(&path, clean);
                            }
                        }
                        if has_row {
                            let sql =
                                "create table session(id text primary key, parent_id text, directory text, title text,
                                         time_created integer, time_updated integer, time_archived integer);
                                       create table message(id text, session_id text, time_created integer, data text);
                                       create table part(id text, message_id text, session_id text, data text);
                                       insert into session values('s1', null, '/w/shop', 'Cart', 1, 1, null);";
                            let (path, bytes) = &database(&format!("{OPENCODE}/opencode.db"), sql)[0];
                            home.write(path, bytes);
                        }
                        let word =
                            home.write("word.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
                        let has_word = text != SAID && matches!(what, "part" | "all");
                        for (flags, is_shown) in [(&[][..], true), (&["--exclude-file", &word], !has_word)] {
                            for query in ["lantern", "cart"] {
                                let ask = json!({"version": 1, "search": {"queries": [query]}}).to_string();
                                let v = home.serve(flags, ask.as_bytes()).0;
                                let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
                                // The title is no text, so not every tool finds it.
                                let is_right = if query == "lantern" {
                                    all.len() == usize::from(is_shown)
                                } else {
                                    all.len() <= usize::from(is_shown)
                                };
                                if !is_right {
                                    wrong.push(format!(
                                        "{is_first} {end} {what} plain {has_plain} row {has_row} {text}, {flags:?}: {}",
                                        all.len()
                                    ));
                                }
                            }
                            let show = json!({"version": 1, "show": {"ref": "opencode:s1"}}).to_string();
                            let v = home.serve(flags, show.as_bytes()).0.to_string();
                            if v.matches("a lantern").count() != usize::from(is_shown)
                                || has_plain && v.contains("Juniper")
                            {
                                wrong.push(format!("show {is_first} {end} {what} plain {has_plain} row {has_row} {text}, {flags:?}: {v}"));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join("\n"));
}
