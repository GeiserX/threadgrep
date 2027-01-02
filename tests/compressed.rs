//! Somebody can compress a file in the folder where a tool keeps it. It is found there,
//! and the rules look into it. All names are invented.

mod common;
use common::{Home, claude, gzip, whole_t3};
use serde_json::{Value, json};
use std::io::Write;

const RULES: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const NOBODY: &str = "[[terms]]\nwords = [\"Maple Bay\"]\n";
const CLEAN: &str = "a lantern for nobody";
const NAMED: &str = "a lantern for Juniper Bay";
const ID: &str = "11111111-aaaa-4bbb-8ccc-000000000001";

fn zstd(text: impl AsRef<[u8]>) -> Vec<u8> {
    zstd::encode_all(text.as_ref(), 3).unwrap()
}

type Pack = fn(&[u8]) -> Vec<u8>;
const PACKS: [(&str, Pack); 2] = [("zst", |b| zstd(b)), ("gz", gzip)];

fn lines(all: &[Value]) -> String {
    all.iter().map(|v| format!("{v}\n")).collect()
}

struct Tool {
    id: &'static str,
    path: &'static str,
    text: fn(&str) -> String,
    /// The start of its line about how to continue, when a tool has such a command.
    can_resume: bool,
}

const CLINE: &str = "1893578400000";

fn gemini_lines(text: &str) -> String {
    lines(&[
        json!({"sessionId": ID, "projectHash": "x", "startTime": "2030-01-02T10:00:00Z", "kind": "main"}),
        json!({"id": "u1", "timestamp": "2030-01-02T10:00:01Z", "type": "user", "content": [{"text": text}]}),
    ])
}

fn gemini_whole(text: &str) -> String {
    let said = json!({"id": "m1", "type": "user", "timestamp": "2030-01-02T10:00:00Z", "content": text});
    json!({"sessionId": ID, "projectHash": "x", "messages": [said]}).to_string()
}

fn typed(text: &str) -> String {
    json!([{"sessionId": ID, "messageId": 0, "type": "user", "message": text, "timestamp": "2030-01-02T10:00:01Z"}])
        .to_string()
}

fn kimi(text: &str) -> String {
    lines(&[json!({"role": "user", "content": text})])
}

const TOOLS: &[Tool] = &[
    Tool { id: "claude:s1", path: ".claude/projects/p/s1.jsonl", text: |t| claude("/w/shop", &[t]), can_resume: true },
    Tool {
        id: "codex:11111111-aaaa-4bbb-8ccc-000000000001",
        path: ".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-11111111-aaaa-4bbb-8ccc-000000000001.jsonl",
        text: |t| {
            let content = json!([{"type": "input_text", "text": t}]);
            lines(&[
                json!({"type": "session_meta", "payload": {"id": ID, "cwd": "/w/shop"}}),
                json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": content}}),
            ])
        },
        can_resume: true,
    },
    Tool {
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        path: ".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111.jsonl",
        text: gemini_lines,
        can_resume: true,
    },
    Tool {
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        path: ".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111.json",
        text: gemini_whole,
        can_resume: true,
    },
    Tool {
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        path: ".gemini/tmp/g/logs.json",
        text: typed,
        can_resume: false,
    },
    Tool {
        id: "gemini:checkpoint-a-g",
        path: ".gemini/tmp/g/checkpoint-a.json",
        text: |t| json!([{"role": "user", "parts": [{"text": t}]}]).to_string(),
        can_resume: false,
    },
    Tool {
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        path: ".qwen/projects/w/chats/11111111-aaaa-4bbb-8ccc-000000000001.jsonl",
        text: |t| {
            let message = json!({"role": "user", "parts": [{"text": t}]});
            lines(&[
                json!({"uuid": "a", "sessionId": ID, "timestamp": "2030-01-02T10:00:00Z", "type": "user", "cwd": "/w", "message": message}),
            ])
        },
        can_resume: true,
    },
    Tool {
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        path: ".qwen/tmp/g/logs.json",
        text: typed,
        can_resume: false,
    },
    Tool {
        id: "goose:s1",
        path: ".local/share/goose/sessions/s1.jsonl",
        text: |t| {
            lines(&[
                json!({"working_dir": "/w/shop", "description": "Cart", "message_count": 1}),
                json!({"role": "user", "created": 1893456000, "content": [{"type": "text", "text": t}]}),
            ])
        },
        can_resume: true,
    },
    Tool { id: "kimi:s1", path: ".kimi/sessions/h/s1/context.jsonl", text: kimi, can_resume: true },
    Tool {
        id: "kimi:s1",
        path: ".kimi/sessions/h/s1/wire.jsonl",
        text: |t| {
            let message = json!({"type": "TurnBegin", "payload": {"user_input": t}});
            lines(&[json!({"timestamp": 1893578400.0, "message": message})])
        },
        can_resume: true,
    },
    Tool {
        id: "pi:s1",
        path: ".pi/agent/sessions/--w--/2030-01-02T10-00-00-000Z_s1.jsonl",
        text: |t| {
            lines(&[
                json!({"type": "session", "version": 3, "id": "s1", "timestamp": "2030-01-02T10:00:00.000Z", "cwd": "/w/shop"}),
                json!({"type": "message", "id": "a1", "timestamp": "2030-01-02T10:00:02.000Z", "message": {"role": "user", "content": t}}),
            ])
        },
        can_resume: true,
    },
    Tool {
        id: "cline:1893578400000",
        path: ".cline/data/tasks/1893578400000/ui_messages.json",
        text: |t| json!([{"ts": 1893578400000i64, "type": "say", "say": "text", "text": t}]).to_string(),
        can_resume: false,
    },
    Tool {
        id: "cline:1893578400000",
        path: ".cline/data/tasks/1893578400000/api_conversation_history.json",
        text: |t| {
            let text = format!("<task>\n{t}\n</task>");
            json!([{"role": "user", "content": [{"type": "text", "text": text}]}]).to_string()
        },
        can_resume: false,
    },
    Tool {
        id: "cline:1893578400000",
        path: ".cline/data/sessions/1893578400000/1893578400000.messages.json",
        text: |t| {
            let said =
                json!([{"id": "m1", "role": "user", "ts": 1893578400000i64, "content": [{"type": "text", "text": t}]}]);
            json!({"version": 1, "sessionId": CLINE, "messages": said}).to_string()
        },
        can_resume: true,
    },
    Tool {
        id: "continue:s1",
        path: ".continue/sessions/s1.json",
        text: |t| {
            let said = json!({"message": {"role": "user", "content": t}, "contextItems": []});
            json!({"sessionId": "s1", "title": "Cart", "workspaceDirectory": "/w/shop", "history": [said]}).to_string()
        },
        can_resume: false,
    },
];

fn refs(v: &Value) -> Vec<String> {
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect()
}

fn asked(home: &Home, rules: &str) -> Vec<String> {
    let list = home.write("list.toml", rules).display().to_string();
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 50, "subagents": true}});
    refs(&home.serve(&["--exclude-file", &list], ask.to_string().as_bytes()).0)
}

#[test]
fn a_compressed_file_is_found_where_the_tool_keeps_it() {
    let mut wrong = Vec::new();
    for tool in TOOLS {
        for (end, pack) in PACKS {
            let home = Home::new();
            let file = home.write(&format!("{}.{end}", tool.path), pack((tool.text)(CLEAN).as_bytes()));
            let run = home.run(&["lantern"]);
            let got = asked(&home, NOBODY);
            if got != [tool.id] {
                wrong.push(format!("{} {end}: {got:?}\n{}{}", tool.path, run.out, run.err));
                continue;
            }
            // Codex opens the files that it has compressed itself.
            let is_own = tool.id.starts_with("codex") && end == "zst";
            let unpack = if end == "gz" { "gzip -dk --" } else { "zstd -d --long=27 --" };
            let says = run.out.contains(&format!("unpack it first: {unpack} "));
            if says != (tool.can_resume && !is_own) || (says || run.out.contains("continue: ")) != tool.can_resume {
                wrong.push(format!("{} {end}: {}", tool.path, run.out));
            }
            assert!(!says || run.out.contains(file.file_name().unwrap().to_str().unwrap()), "{}", run.out);
            home.write(&format!("{}.{end}", tool.path), pack((tool.text)(NAMED).as_bytes()));
            let got = asked(&home, RULES);
            if !got.is_empty() {
                wrong.push(format!("{} {end}, with the word: {got:?}", tool.path));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The plain file and its compressed copy are one conversation, and both count for the rules.
#[test]
fn a_file_and_its_compressed_copy_are_one_conversation() {
    let mut wrong = Vec::new();
    for tool in TOOLS {
        for (end, pack) in PACKS {
            for (now, before, count) in [(CLEAN, CLEAN, 1), (CLEAN, NAMED, 0), (NAMED, CLEAN, 0)] {
                let home = Home::new();
                home.write(tool.path, (tool.text)(now));
                home.write(&format!("{}.{end}", tool.path), pack((tool.text)(before).as_bytes()));
                let run = home.run(&["lantern"]);
                let (open, got) = (asked(&home, NOBODY), asked(&home, RULES));
                if open != [tool.id] || got.len() != count || run.out.contains("unpack it first") {
                    wrong.push(format!("{} {end} {now:?} {before:?}: {open:?} {got:?} {}", tool.path, run.out));
                }
                if before == NAMED && run.out.contains("Juniper") {
                    wrong.push(format!("{} {end}: the older text is shown", tool.path));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// With two compressed copies, the later one is shown.
/// Beside a file, a link with the name of a copy can lead back to that file. It is no copy.
#[test]
fn a_link_to_the_same_file_hides_no_conversation() {
    let packed = |end: &str, text: &str| match end {
        "" => text.as_bytes().to_vec(),
        end => PACKS.iter().find(|(e, _)| end.ends_with(e)).unwrap().1(text.as_bytes()),
    };
    let mut wrong = Vec::new();
    // Cline does not find its files beside such a link yet, as in 0.1.0.
    for tool in TOOLS.iter().filter(|tool| !tool.id.starts_with("cline")) {
        for (end, link) in [(".gz", ""), (".zst", ""), (".gz", ".zst"), (".zst", ".gz"), ("", ".gz"), ("", ".zst")] {
            let home = Home::new();
            let path = format!("{}{end}", tool.path);
            let file = home.write(&path, packed(end, &(tool.text)(CLEAN)));
            std::os::unix::fs::symlink(file.file_name().unwrap(), home.path(&format!("{}{link}", tool.path))).unwrap();
            let shown = home.run(&["show", tool.id]).out.matches(CLEAN).count();
            let (plain, got) = (home.json(&["lantern"]), asked(&home, NOBODY));
            let found = plain["conversations"].as_array().unwrap().len();
            if (found, got.as_slice(), shown > 0) != (1, &[tool.id.to_owned()][..], true) {
                wrong.push(format!("{path}, link {link:?}: {found} {got:?} {shown}"));
            }
            home.write(&path, packed(end, &(tool.text)(NAMED)));
            let got = asked(&home, RULES);
            if !got.is_empty() {
                wrong.push(format!("{path}, link {link:?}, with the word: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_newest_of_two_compressed_copies_is_shown() {
    for (first, second) in [("zst", "gz"), ("gz", "zst")] {
        let home = Home::new();
        for (end, text, age) in [(first, "an old lantern", 100), (second, "a new lantern", 10)] {
            let pack = PACKS.iter().find(|(e, _)| *e == end).unwrap().1;
            let path =
                home.write(&format!(".claude/projects/p/s1.jsonl.{end}"), pack(claude("/w", &[text]).as_bytes()));
            let time = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
            std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        }
        let v = home.json(&["lantern"])["conversations"].clone();
        assert_eq!(v.as_array().unwrap().len(), 1, "{v:#}");
        assert!(v[0]["hits"][0]["text"].as_str().unwrap().contains("new"), "{first} {second}: {v:#}");
    }
}

/// Another list of typed messages can have other sessions, and they stay.
#[test]
fn a_compressed_list_can_have_other_sessions() {
    let home = Home::new();
    let entry = |id: &str, text: &str| json!({"sessionId": id, "messageId": 0, "type": "user", "message": text, "timestamp": "2030-01-02T10:00:01Z"});
    home.write(".gemini/tmp/g/logs.json", json!([entry("a", CLEAN), entry("b", CLEAN)]).to_string());
    let older = json!([entry("b", CLEAN), entry("c", CLEAN)]).to_string();
    home.write(".gemini/tmp/g/logs.json.gz", gzip(older.as_bytes()));
    let mut got = asked(&home, NOBODY);
    got.sort();
    assert_eq!(got, ["gemini:a", "gemini:b", "gemini:c"]);
}

/// A session, its subagent and the thread that ran it: the word in one of them, in a
/// compressed file, hides them all.
#[test]
fn a_word_in_a_compressed_file_hides_the_whole_family() {
    const MAIN: &str = ".claude/projects/p/s1.jsonl";
    const AGENT: &str = ".claude/projects/p/s1/subagents/agent-x.jsonl";
    let agent = |text: &str| {
        claude("/work/shop", &[text]).replacen('{', "{\"isSidechain\":true,\"sessionId\":\"s1\",\"agentId\":\"x\",", 1)
    };
    for (end, pack) in PACKS {
        for with_plain in [false, true] {
            for (main, sub) in [(CLEAN, CLEAN), (NAMED, CLEAN), (CLEAN, NAMED)] {
                let home = Home::new();
                whole_t3(&home, "human")
                    .execute(
                        "update orchestration_v2_projection_messages set payload_json = '{\"text\":\"a lantern\"}'",
                        [],
                    )
                    .unwrap();
                home.write(&format!("{MAIN}.{end}"), pack(claude("/work/shop", &[main]).as_bytes()));
                home.write(&format!("{AGENT}.{end}"), pack(agent(sub).as_bytes()));
                if with_plain {
                    home.write(MAIN, claude("/work/shop", &[CLEAN]));
                    home.write(AGENT, agent(CLEAN));
                }
                let open = asked(&home, NOBODY);
                assert!(open.contains(&"t3code:t1".into()) && open.contains(&"claude:agent-x".into()), "{open:?}");
                let got = asked(&home, RULES);
                let is_clean = (main, sub) == (CLEAN, CLEAN);
                assert_eq!(
                    got.len(),
                    if is_clean { open.len() } else { 0 },
                    "{end} {with_plain} {main} {sub}: {got:?}"
                );
                let list = home.path("list.toml").display().to_string();
                for id in ["t3code:t1", "claude:s1", "claude:agent-x"] {
                    let ask = json!({"version": 1, "show": {"ref": id}}).to_string();
                    let code = home.serve(&["--exclude-file", &list], ask.as_bytes()).1;
                    assert_eq!(code == 0, is_clean, "{end} {with_plain} {main} {sub}: {id}");
                }
            }
        }
    }
}

/// The same folder can also be named as an archive, as people did before this was read.
#[test]
fn an_archive_of_the_same_folder_changes_nothing() {
    for (end, pack) in PACKS {
        let home = Home::new();
        whole_t3(&home, "human");
        home.write(&format!(".claude/projects/p/s1.jsonl.{end}"), pack(claude("/work/shop", &[NAMED]).as_bytes()));
        home.config(&format!(
            "[[archives]]\npath = \"~/.claude/projects\"\nsource = \"claude\"\nfiles = [\"**/*.jsonl.{end}\"]\n"
        ));
        assert_eq!(asked(&home, NOBODY).iter().filter(|r| *r == "claude:s1").count(), 1, "{end}");
        assert!(asked(&home, RULES).is_empty(), "{end}");
    }
}

/// `zstd --long=27` needs a window of 128 MB to unpack.
#[test]
fn a_file_with_a_long_window_is_read() {
    let home = Home::new();
    let mut packer = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
    packer.long_distance_matching(true).unwrap();
    packer.window_log(27).unwrap();
    packer.write_all(claude("/w/shop", &[CLEAN]).as_bytes()).unwrap();
    let bytes = packer.finish().unwrap();
    // The byte after the head says how large the window is: 2 to the power of 10 + 17.
    assert_eq!((bytes[4] & 0x20, bytes[5] >> 3), (0, 17), "the window is written down");
    home.write(".claude/projects/p/s1.jsonl.zst", bytes);
    assert_eq!(asked(&home, RULES), ["claude:s1"]);
}

/// Before version 0.8, zstd wrote another format. No tool packs transcripts that way, and the
/// old C code that unpacks it is not for files from elsewhere.
#[test]
fn the_formats_before_zstd_0_8_are_not_unpacked() {
    let text = claude("/w/shop", &["a zeppelin"]);
    // The head of version 0.7, one block that is stored as it is, and the end.
    let mut old = vec![0x27, 0xb5, 0x2f, 0xfd, 0, 0x30, 1 << 6, (text.len() >> 8) as u8, text.len() as u8];
    old.extend(text.as_bytes());
    old.extend([3 << 6, 0, 0]);
    for (next, is_read) in [(old, false), (zstd(&text), true)] {
        let home = Home::new();
        let first = zstd(claude("/w/shop", &[CLEAN]));
        home.write(".claude/projects/p/s1.jsonl.zst", [first, next].concat());
        let found = home.json(&["zeppelin"]);
        assert_eq!(!found["conversations"].as_array().unwrap().is_empty(), is_read, "{found:#}");
        let warnings = found["hosts"][0]["coverage"]["warnings"].as_array().unwrap();
        assert_eq!(warnings.is_empty(), is_read, "{found:#}");
    }
}

/// A damaged file can hold the word, so it hides what belongs to it. So does a plain one.
#[test]
fn a_damaged_compressed_file_hides_its_family() {
    let text = claude("/work/shop", &[CLEAN, &"more ".repeat(5000)]);
    for (end, pack) in PACKS {
        let whole = pack(text.as_bytes());
        let mut broken = whole.clone();
        let middle = broken.len() / 2;
        broken[middle..].iter_mut().for_each(|b| *b = !*b);
        for (bytes, is_open) in [(whole.clone(), true), (whole[..whole.len() / 2].to_vec(), false), (broken, false)] {
            for with_plain in [false, true] {
                let home = Home::new();
                whole_t3(&home, "human");
                if with_plain {
                    home.claude("s1", "/work/shop", &[CLEAN]);
                }
                home.claude("s2", "/work/shop", &[CLEAN]);
                home.write(&format!(".claude/projects/p/s1.jsonl.{end}"), &bytes);
                asked(&home, RULES);
                let list = home.path("list.toml").display().to_string();
                for (id, is_open) in [("t3code:t1", is_open), ("claude:s1", is_open), ("claude:s2", true)] {
                    let ask = json!({"version": 1, "show": {"ref": id}}).to_string();
                    let code = home.serve(&["--exclude-file", &list], ask.as_bytes()).1;
                    assert_eq!(code == 0, is_open, "{end} {with_plain} {} bytes: {id}", bytes.len());
                }
            }
        }
    }
}

/// A pattern that leaves out a file also leaves out its compressed form.
#[test]
fn an_excluded_file_stays_excluded_when_it_is_compressed() {
    let home = Home::new();
    home.config("[sources.claude]\nexclude_files = [\"projects/p/s1.jsonl\"]\n");
    home.write(".claude/projects/p/s1.jsonl.zst", zstd(claude("/w", &[CLEAN])));
    home.write(".claude/projects/p/s2.jsonl.zst", zstd(claude("/w", &[CLEAN])));
    assert_eq!(asked(&home, NOBODY), ["claude:s2"]);
}

/// Some tools keep the names or folders of all conversations in one list. A word in a
/// compressed copy of it hides the conversation, with and without the plain list.
#[test]
fn a_word_in_a_compressed_list_hides_the_conversation() {
    type List = fn(&str, &str) -> String;
    let codex: List = |id, t| lines(&[json!({"id": id, "thread_name": t})]);
    let cline: List = |id, t| json!([{"id": id, "ts": 1893578400000i64, "task": t}]).to_string();
    let list_of_continue: List = |id, t| json!([{"sessionId": id, "title": t}]).to_string();
    let lists = [
        ("codex:", ID, ".codex/session_index.jsonl", codex),
        ("cline:", CLINE, ".cline/data/state/taskHistory.json", cline),
        ("continue:", "s1", ".continue/sessions/sessions.json", list_of_continue),
    ];
    let mut wrong = Vec::new();
    for (source, id, path, list) in lists {
        let tool = TOOLS.iter().find(|t| t.id.starts_with(source) && !t.path.contains("sessions/1893")).unwrap();
        for (end, pack) in PACKS {
            for plain in [None, Some(id), Some("another")] {
                for (title, count) in [("Cart", 1), ("Cart for Juniper Bay", 0)] {
                    let home = Home::new();
                    home.write(tool.path, (tool.text)(CLEAN));
                    if let Some(id) = plain {
                        home.write(path, list(id, "Basket"));
                    }
                    home.write(&format!("{path}.{end}"), pack(list(id, title).as_bytes()));
                    let (open, got) = (asked(&home, NOBODY), asked(&home, RULES));
                    if open != [tool.id] || got.len() != count {
                        wrong.push(format!("{path}.{end}, plain {plain:?}, {title}: {open:?} {got:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The plain list is the current one, and a compressed copy gives a name that it lacks.
#[test]
fn the_name_in_the_plain_list_counts() {
    let tool = TOOLS.iter().find(|t| t.id.starts_with("codex:")).unwrap();
    let list = |id: &str, name: &str| lines(&[json!({"id": id, "thread_name": name})]);
    for (id, title) in [(ID, "New name"), ("another", "Old name")] {
        let home = Home::new();
        home.write(tool.path, (tool.text)(CLEAN));
        home.write(".codex/session_index.jsonl", list(id, "New name"));
        home.write(".codex/session_index.jsonl.gz", gzip(list(ID, "Old name").as_bytes()));
        assert_eq!(home.json(&["lantern"])["conversations"][0]["title"], title);
    }
}

/// A caller with restrictions learns that the file is compressed, and not where it is.
#[test]
fn a_restricted_answer_does_not_tell_where_a_compressed_file_is() {
    for (end, pack) in PACKS {
        let home = Home::new();
        home.write("shop/cart.txt", "");
        let shop = home.path("shop").canonicalize().unwrap().display().to_string();
        let text = claude(&shop, &[CLEAN]);
        let file = home.write(&format!(".claude/projects/p/s1.jsonl.{end}"), pack(text.as_bytes()));
        let list = home.write("list.toml", NOBODY).display().to_string();
        let whole = file.canonicalize().unwrap().display().to_string();
        let ending = format!(".{end}");
        let restricted: [&[&str]; 5] = [
            &["--only-under", &shop],
            &["--only-source", "claude"],
            &["--no-hidden"],
            &["--exclude-file", &list],
            &["--no-subagents"],
        ];
        let all = restricted.iter().map(|args| (*args, &ending)).chain([(&[][..], &whole)]);
        for (args, unpack) in all {
            let search = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
            let found = home.serve(args, search.as_bytes()).0["search"]["conversations"][0].clone();
            let show = json!({"version": 1, "show": {"ref": "claude:s1"}}).to_string();
            let shown = home.serve(args, show.as_bytes()).0["show"].clone();
            for answer in [found, shown] {
                assert_eq!(answer["unpack"], **unpack, "{args:?}: {answer:#}");
                assert!(answer["resume"].is_object(), "{args:?}: {answer:#}");
                assert_eq!(answer.to_string().contains(".claude/projects"), args.is_empty(), "{args:?}: {answer:#}");
            }
        }
    }
}

/// A damaged list can hold a word about each conversation of its tool.
#[test]
fn a_damaged_compressed_list_hides_the_conversations_of_its_tool() {
    let lists = [
        ("codex:", ".codex/session_index.jsonl"),
        ("cline:", ".cline/data/state/taskHistory.json"),
        ("continue:", ".continue/sessions/sessions.json"),
    ];
    for (source, path) in lists {
        let tool = TOOLS.iter().find(|t| t.id.starts_with(source)).unwrap();
        for (end, pack) in PACKS {
            let home = Home::new();
            home.write(tool.path, (tool.text)(CLEAN));
            home.claude("s2", "/work/shop", &[CLEAN]);
            let whole = pack("[]\n".repeat(5000).as_bytes());
            home.write(&format!("{path}.{end}"), &whole[..whole.len() / 2]);
            assert_eq!(asked(&home, RULES), ["claude:s2"], "{path}.{end}");
        }
    }
}

/// Files that say where a conversation ran, or that it is archived, count when they are compressed.
#[test]
fn compressed_files_about_a_conversation_are_read() {
    type About = (&'static str, &'static str, String);
    let shop = |folder: &str| -> [About; 5] {
        [
            ("cline:", "tasks/", json!({"id": CLINE, "ts": 1, "cwdOnTaskInitialization": folder}).to_string()),
            ("cline:", "state/", json!([{"id": CLINE, "ts": 1, "cwdOnTaskInitialization": folder}]).to_string()),
            ("cline:", "sessions/", json!({"version": 1, "session_id": CLINE, "cwd": folder}).to_string()),
            ("gemini:", "projects", json!({"projects": {folder: "g"}}).to_string()),
            ("gemini:", ".project_root", folder.to_owned()),
        ]
    };
    let paths = [
        ".cline/data/tasks/1893578400000/history_item.json",
        ".cline/data/state/taskHistory.json",
        ".cline/data/sessions/1893578400000/1893578400000.json",
        ".gemini/projects.json",
        ".gemini/tmp/g/.project_root",
    ];
    for (end, pack) in PACKS {
        for (i, path) in paths.iter().enumerate() {
            let home = Home::new();
            home.write("shop/cart.txt", "");
            let folder = home.path("shop").canonicalize().unwrap().display().to_string();
            let (source, part, text) = shop(&folder)[i].clone();
            let is_session = part == "sessions/";
            let of_tool = |t: &&Tool| t.id.starts_with(source) && t.path.contains("sessions/1893") == is_session;
            let tool = TOOLS.iter().find(of_tool).unwrap();
            home.write(tool.path, (tool.text)(CLEAN));
            home.write(&format!("{path}.{end}"), pack(text.as_bytes()));
            let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
            let v = home.serve(&["--only-under", &folder], ask.as_bytes()).0;
            assert_eq!(refs(&v), [tool.id], "{path}.{end}: {v:#}");
        }
        let home = Home::new();
        let tool = TOOLS.iter().find(|t| t.id == "kimi:s1").unwrap();
        home.write(tool.path, (tool.text)(CLEAN));
        let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
        for (archived, count) in [(false, 1), (true, 0)] {
            let state = json!({"version": 1, "archived": archived}).to_string();
            home.write(&format!(".kimi/sessions/h/s1/state.json.{end}"), pack(state.as_bytes()));
            let v = home.serve(&["--no-archive"], ask.as_bytes()).0;
            assert_eq!(refs(&v).len(), count, "state.json.{end}, archived {archived}: {v:#}");
        }
    }
}

/// A warning about a damaged compressed file does not tell a restricted caller where it is.
#[test]
fn a_warning_about_a_compressed_file_does_not_tell_where_it_is() {
    for (end, pack) in PACKS {
        let home = Home::new();
        home.write("shop/cart.txt", "");
        let folder = home.path("shop").canonicalize().unwrap().display().to_string();
        let whole = pack(claude(&folder, &[CLEAN, &"more ".repeat(5000)]).as_bytes());
        home.write(&format!(".claude/projects/p/s1.jsonl.{end}"), &whole[..whole.len() / 2]);
        home.write(&format!(".codex/session_index.jsonl.{end}"), &whole[..whole.len() / 2]);
        let codex = TOOLS.iter().find(|t| t.id.starts_with("codex:")).unwrap();
        home.write(codex.path, (codex.text)(CLEAN).replace("/w/shop", &folder));
        let list = home.write("list.toml", RULES).display().to_string();
        for request in [json!({"search": {"queries": ["lantern"]}}), json!({"show": {"ref": "claude:s1"}})] {
            let mut ask = request;
            ask["version"] = json!(1);
            for args in [&["--only-under", folder.as_str()][..], &["--no-hidden"], &["--exclude-file", &list]] {
                let v = home.serve(args, ask.to_string().as_bytes()).0.to_string();
                assert!(!v.contains(".claude") && !v.contains(".codex"), "{args:?}: {v}");
            }
        }
    }
}

/// The file of a task says what is shown. When it is compressed, the common list still counts.
#[test]
fn the_list_of_cline_counts_beside_a_compressed_file_of_the_task() {
    let tool = TOOLS.iter().find(|t| t.id.starts_with("cline:")).unwrap();
    let item =
        |folder: &str, title: &str| json!({"id": CLINE, "ts": 1, "cwdOnTaskInitialization": folder, "task": title});
    let rules = "titles = [\"*Cedar*\"]\nfolders = [\"/w/shut\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\n";
    for end in ["", ".zst", ".gz"] {
        let bytes = item("/w/shop", "Cart").to_string().into_bytes();
        let own = PACKS.iter().find(|(e, _)| end.ends_with(e)).map_or(bytes.clone(), |(_, pack)| pack(&bytes));
        for (listed, count) in [
            (item("/w/shop", "Cart"), 1),
            (item("/w/shop", "Cart for Juniper Bay"), 0),
            (item("/w/shop", "Cedar plan"), 0),
            (item("/w/shut", "Cart"), 0),
        ] {
            let home = Home::new();
            home.write(tool.path, (tool.text)(CLEAN));
            home.write(&format!(".cline/data/tasks/{CLINE}/history_item.json{end}"), &own);
            home.write(".cline/data/state/taskHistory.json", json!([listed]).to_string());
            assert_eq!(asked(&home, rules).len(), count, "{end:?} {listed}");
        }
    }
}

/// A file of a source from the config can hold several conversations, so a compressed file
/// beside it can have others.
#[test]
fn a_compressed_file_of_a_custom_source_can_have_other_conversations() {
    let said = |id: &str| json!({"id": id, "who": "me", "text": CLEAN});
    for (fields, all) in [(", id = \"id\"", vec!["notes:a", "notes:b", "notes:c"]), ("", vec!["notes:talk"])] {
        let home = Home::new();
        home.config(&format!(
            "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = {{ user = [\"me\"], assistant = [] }}\nfields = {{ role = \"who\", text = \"text\"{fields} }}\n"
        ));
        home.write("notes/talk.jsonl", lines(&[said("a"), said("b")]));
        home.write("notes/talk.jsonl.gz", gzip(lines(&[said("b"), said("c")]).as_bytes()));
        let mut got = asked(&home, NOBODY);
        got.sort();
        assert_eq!(got, all);
    }
}

/// With an id in each record, each conversation has one state: the plain file, or else the
/// copy that was compressed last. What only an older state says is not found, and hides.
#[test]
fn an_older_state_of_a_conversation_of_a_custom_source_is_not_found() {
    let said = |id: &str, text: &str| json!({"id": id, "who": "me", "text": text});
    let old = lines(&[said("a", "a kettle"), said("b", "a kettle"), said("c", "a kettle")]);
    let new = lines(&[said("a", "a teapot"), said("b", "a teapot and a kettle")]);
    let word = "[[terms]]\nwords = [\"kettle\"]\n";
    let messages = "[[terms]]\nwords = [\"kettle\"]\nhide = \"messages\"\n";
    for (newer, older, more) in [
        ("", ".gz", ""),
        ("", ".zst", ""),
        (".gz", ".zst", ""),
        (".zst", ".gz", ""),
        ("", ".gz", "files = [\"*.jsonl\", \"*.gz\"]\n"),
        // The newer file is not read, so the other one is the only state.
        (".zst", ".gz", "exclude_files = [\"*.jsonl.zst\"]\n"),
        ("", ".gz", "files = [\"*.jsonl.gz\"]\n"),
    ] {
        let home = Home::new();
        home.config(&format!(
            "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = {{ user = [\"me\"] }}\nfields = {{ id = \"id\", role = \"who\", text = \"text\" }}\n{more}"
        ));
        let write = |end: &str, text: &str| {
            let packed = match end {
                ".gz" => gzip(text.as_bytes()),
                ".zst" => zstd::encode_all(text.as_bytes(), 3).unwrap(),
                _ => text.as_bytes().to_vec(),
            };
            home.write(&format!("notes/talk.jsonl{end}"), packed)
        };
        let file = std::fs::File::options().append(true).open(write(older, &old)).unwrap();
        file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
        write(newer, &new);
        let refs = |word: &str| -> Vec<String> {
            let v = home.json(&[word]);
            let mut all: Vec<String> =
                v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect();
            all.sort();
            all
        };
        let is_alone = more.contains("exclude") || more.contains("[\"*.jsonl.gz\"]");
        let all: &[&str] = if is_alone { &["notes:a", "notes:b", "notes:c"] } else { &["notes:b", "notes:c"] };
        assert_eq!(refs("kettle"), all, "{newer:?} {older:?} {more}");
        if !is_alone {
            assert_eq!(refs("teapot"), ["notes:a", "notes:b"], "{newer:?} {older:?} {more}");
            for rules in [word, messages] {
                home.write("list.toml", rules);
                let list = home.path("list.toml").display().to_string();
                let ask = json!({"version": 1, "search": {"queries": ["teapot"]}}).to_string();
                let (v, _) = home.serve(&["--exclude-file", &list], ask.as_bytes());
                assert_eq!(v["search"]["conversations"], json!([]), "{newer:?} {older:?} {more} {rules}: {v:#}");
            }
        }
    }
}

/// An archive folder can read other files than the source. A newer copy that it does not read
/// takes nothing away.
#[test]
fn a_copy_that_an_archive_does_not_read_takes_nothing_from_it() {
    let said = |id: &str| json!({"id": id, "who": "me", "text": "a kettle"});
    for (own, files, all) in [
        ("", "files = [\"*.jsonl.gz\"]\n", &["notes:a", "notes:b"][..]),
        ("", "files = [\"*.jsonl\", \"*.jsonl.gz\"]\n", &["notes:b"]),
        ("", "", &["notes:b"]),
        // The source itself reads only the compressed files, and the archive both.
        ("files = [\"*.jsonl.gz\"]\n", "files = [\"*.jsonl*\"]\n", &["notes:b"]),
    ] {
        let home = Home::new();
        home.config(&format!(
            "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = {{ user = [\"me\"] }}\nfields = {{ id = \"id\", role = \"who\", text = \"text\" }}\n{own}[[archives]]\npath = \"~/old\"\nsource = \"notes\"\n{files}"
        ));
        home.write("notes/other.txt", "");
        home.write("old/f.jsonl.gz", gzip(lines(&[said("a"), said("b")]).as_bytes()));
        // The newer state of the first one has another text.
        home.write("old/f.jsonl", lines(&[json!({"id": "a", "who": "me", "text": "a teapot"})]));
        let v = home.json(&["kettle"]);
        let mut found: Vec<&str> =
            v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
        found.sort();
        assert_eq!(found, all, "{own}{files}: {v:#}");
    }
}

/// A link leads to a compressed file in another folder. The newer copy there counts only when
/// the source reads it too.
#[test]
fn a_copy_beside_the_target_of_a_link_counts_only_when_it_is_read() {
    use std::os::unix::fs::symlink;
    let said = |id: &str, text: &str| json!({"id": id, "who": "me", "text": text});
    for (what, links, all) in [
        ("only the compressed file", &["f.jsonl.gz"][..], &["notes:a", "notes:b"][..]),
        ("both files", &["f.jsonl.gz", "f.jsonl"], &["notes:b"]),
        ("the folder", &["."], &["notes:b"]),
    ] {
        let home = Home::new();
        home.config(
            "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = { user = [\"me\"] }\nfields = { id = \"id\", role = \"who\", text = \"text\" }\n",
        );
        home.write("notes/other.txt", "");
        home.write("place/f.jsonl.gz", gzip(lines(&[said("a", "a kettle"), said("b", "a kettle")]).as_bytes()));
        // The newer state of the first one has another text.
        home.write("place/f.jsonl", lines(&[said("a", "a teapot")]));
        for name in links {
            let link = if *name == "." { "notes/all" } else { &format!("notes/{name}") };
            symlink(home.path("place").join(name), home.path(link)).unwrap();
        }
        let v = home.json(&["kettle"]);
        let mut found: Vec<&str> =
            v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
        found.sort();
        assert_eq!(found, all, "{what}: {v:#}");
    }
}

/// A link that leads back to the compressed file itself is no newer copy of it.
#[test]
fn a_link_to_the_same_file_takes_nothing_from_a_custom_source() {
    use std::os::unix::fs::symlink;
    let said = |id: &str| json!({"id": id, "who": "me", "text": "a kettle"});
    for (end, other) in [(".gz", ""), (".gz", ".zst"), (".zst", ""), (".zst", ".gz")] {
        let home = Home::new();
        home.config(
            "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = { user = [\"me\"] }\nfields = { id = \"id\", role = \"who\", text = \"text\" }\n",
        );
        let text = lines(&[said("a"), said("b")]);
        let packed = if end == ".gz" { gzip(text.as_bytes()) } else { zstd::encode_all(text.as_bytes(), 3).unwrap() };
        home.write(&format!("notes/f.jsonl{end}"), packed);
        symlink(format!("f.jsonl{end}"), home.path(&format!("notes/f.jsonl{other}"))).unwrap();
        let v = home.json(&["kettle"]);
        assert_eq!(v["conversations"].as_array().unwrap().len(), 2, "{end} {other}: {v:#}");
    }
}

/// The command must name the file that was found.
#[test]
fn two_spaces_in_a_path_stay_in_the_command() {
    let home = Home::new();
    let text = claude("/w/my  shop", &[CLEAN]);
    let file = home.write("chat  store/projects/p/s1.jsonl.gz", gzip(text.as_bytes()));
    home.config(&format!("[sources.claude]\nroots = [\"{}\"]\n", home.path("chat  store").display()));
    for args in [&["lantern"][..], &["show", "claude:s1"]] {
        let run = home.run(args);
        let command = format!("gzip -dk -- '{}' && cd '/w/my  shop'", file.canonicalize().unwrap().display());
        assert!(run.out.contains(&command), "{args:?}: {}", run.out);
    }
}

/// A tool puts a reminder into what the person typed. The two are told apart in every tool,
/// and hidden text has the reminder. Without its end, the tag is the person's own text.
#[test]
fn a_reminder_inside_a_typed_message_is_hidden_text() {
    const MIXED: &str = "a cart<system-reminder>a lantern</system-reminder>";
    const OPEN: &str = "<system-reminder> why this lantern?";
    let mut wrong = Vec::new();
    let mut judge = |home: &Home, name: &str, text: &str, has_reminders: bool| {
        let (plain, all) = (home.run(&["lantern"]).out, home.run(&["--include-hidden", "lantern"]).out);
        let (plain, all) = (plain.contains("lantern"), all.contains("a lantern"));
        let good = if text == OPEN { plain } else { !plain && all == has_reminders };
        if !good || !home.run(&["cart"]).out.contains("a cart") && text != OPEN {
            wrong.push(format!("{name} {text}: {plain} {all}"));
        }
    };
    for text in [MIXED, OPEN] {
        for tool in TOOLS {
            let home = Home::new();
            home.write(tool.path, (tool.text)(text));
            // These lists have only what a person typed.
            judge(&home, tool.path, text, !tool.path.ends_with("logs.json"));
        }
        let home = Home::new();
        home.config("[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nroles = { user = [\"me\"] }\nfields = { role = \"who\", text = \"text\" }\n");
        home.write("notes/a.jsonl", lines(&[json!({"who": "me", "text": text})]));
        judge(&home, "custom", text, true);

        let home = Home::new();
        let db = rusqlite::Connection::open(home.write(".local/share/crush/crush.db", "")).unwrap();
        db.execute_batch(
            "create table sessions(id text, parent_session_id text, title text, summary_message_id text);
             create table messages(id text, session_id text, role text, parts text, created_at integer);
             insert into sessions values('s1', null, 'Cart', null);",
        )
        .unwrap();
        let parts = json!([{"type": "text", "data": {"text": text}}]).to_string();
        db.execute("insert into messages values('m1', 's1', 'user', ?1, 1893578400)", [parts]).unwrap();
        judge(&home, "crush", text, true);

        let home = Home::new();
        let at = ".local/share/opencode/storage";
        home.write(
            &format!("{at}/session/p/s1.json"),
            json!({"id": "s1", "directory": "/w", "title": "x"}).to_string(),
        );
        home.write(&format!("{at}/message/s1/m1.json"), json!({"id": "m1", "role": "user"}).to_string());
        home.write(&format!("{at}/part/m1/p1.json"), json!({"id": "p1", "type": "text", "text": text}).to_string());
        judge(&home, "opencode", text, true);

        let home = Home::new();
        let thread = json!({"title": "x", "messages": [{"User": {"id": "u1", "content": [{"Text": text}]}}],
            "updated_at": "2030-01-02T10:00:00Z", "version": "0.3.0"});
        let file = home.write(".local/share/zed/threads/threads.db", "");
        let db = rusqlite::Connection::open(file).unwrap();
        db.execute_batch(
            "create table threads(id text primary key, summary text not null, updated_at text not null,
               data_type text not null, data blob not null);",
        )
        .unwrap();
        db.execute(
            "insert into threads values('z1', 'x', '2030-01-02T10:00:00+00:00', 'json', ?1)",
            [thread.to_string()],
        )
        .unwrap();
        judge(&home, "zed", text, true);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
