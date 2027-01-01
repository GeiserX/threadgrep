//! Every small file that an adapter opens by a fixed name, plain and compressed, and every
//! field of an answer that can hold a path.
//!
//! All names and conversations are invented.

mod common;

use common::{Home, claude, gzip};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::os::unix::fs::{PermissionsExt, symlink};

const ID: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const TASK: &str = "1893578400000";
const SAID: &str = "a lantern for nobody";
const WORD: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const NOBODY: &str = "[[terms]]\nwords = [\"Maple Bay\"]\n";
/// MD5 of `/w/open`, `/w/shut` and `/w/Juniper Bay`: Kimi names its folders like this.
const HASHES: [(&str, &str); 3] = [
    ("/w/open", "4672653f52965249f8b1d1033daccf70"),
    ("/w/shut", "55c78fd42c1740b0b527e48d06cdae0e"),
    ("/w/Juniper Bay", "5551bf912a39fce4cd4ae571ecd21f25"),
];

const SHA: [(&str, &str); 3] = [
    ("/w/open", "23088cac9b4b480a4abade4e4f0747fdd46315cf834352902ad08c1afade4a67"),
    ("/w/shut", "438605c040090f27bfd9a07dbe1ec7030cb2bc37a8cfab6b09e0ad571d608b55"),
    ("/w/Juniper Bay", "f5f4f6291ee80c90d631d89fdf4e86ffc7e48b8929add3f2d1d1ce32aaee7274"),
];

fn zst(b: &[u8]) -> Vec<u8> {
    zstd::encode_all(b, 3).unwrap()
}

fn lines(all: &[Value]) -> String {
    all.iter().map(|v| format!("{v}\n")).collect()
}

/// What a small file says. A plain one says `/w/open` and `Cart`.
#[derive(Clone, Copy)]
struct Says {
    folder: &'static str,
    title: &'static str,
    note: &'static str,
    archived: bool,
}

const GOOD: Says = Says { folder: "/w/open", title: "Cart", note: "nothing", archived: false };

struct Row {
    name: &'static str,
    id: &'static str,
    files: fn(Says) -> Vec<(String, String)>,
    path: fn(Says) -> String,
    text: fn(Says) -> String,
    has: &'static str,
}

fn cline_task(_: Says) -> Vec<(String, String)> {
    let said = json!([{"ts": 1893578400000i64, "type": "say", "say": "text", "text": SAID}]);
    vec![(format!(".cline/data/tasks/{TASK}/ui_messages.json"), said.to_string())]
}

fn cline_session(_: Says) -> Vec<(String, String)> {
    let said = json!({"version": 1, "sessionId": TASK, "messages": [{"role": "user", "content": SAID, "ts": 1893578400000i64}]});
    vec![(format!(".cline/data/sessions/{TASK}/{TASK}.messages.json"), said.to_string())]
}

fn cline_both(s: Says) -> Vec<(String, String)> {
    [cline_session(s), cline_task(s)].concat()
}

fn continued(_: Says) -> Vec<(String, String)> {
    let said = json!({"sessionId": "s1", "title": "", "workspaceDirectory": "file:///w/open",
        "history": [{"message": {"role": "user", "content": SAID}}]});
    vec![(".continue/sessions/s1.json".into(), said.to_string())]
}

fn codex(_: Says) -> Vec<(String, String)> {
    let text = lines(&[
        json!({"type": "session_meta", "payload": {"id": ID, "cwd": "/w/open"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": SAID}]}}),
    ]);
    vec![(format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{ID}.jsonl"), text)]
}

fn gemini_like(home: &str) -> Vec<(String, String)> {
    let said = json!([{"sessionId": ID, "messageId": 0, "type": "user", "message": SAID, "timestamp": "2030-01-02T10:00:01Z"}]);
    vec![(format!("{home}/tmp/g/logs.json"), said.to_string())]
}

/// The oldest layout names the folder of a project by the SHA-256 of its path.
fn hashed(home: &str, s: Says) -> Vec<(String, String)> {
    let (_, sha) = SHA.iter().find(|(f, _)| *f == s.folder).unwrap();
    vec![(format!("{home}/tmp/{sha}/logs.json"), gemini_like(home).remove(0).1)]
}

fn hash(folder: &str) -> &'static str {
    HASHES.iter().find(|(f, _)| *f == folder).unwrap().1
}

fn kimi(text: &str) -> String {
    lines(&[json!({"role": "user", "content": text})])
}

fn kimi_known(s: Says) -> String {
    json!({"work_dirs": [{"path": s.folder, "kaos": "local"}]}).to_string()
}

fn kimi_session(s: Says) -> Vec<(String, String)> {
    let known = Says { folder: "/w/open", ..s };
    vec![
        (format!(".kimi/sessions/{}/s1/context.jsonl", hash("/w/open")), kimi(SAID)),
        (".kimi/kimi.json".into(), kimi_known(known)),
    ]
}

fn kimi_agent(s: Says) -> Vec<(String, String)> {
    let agent = (format!(".kimi/sessions/{}/s1/subagents/a1/context.jsonl", hash("/w/open")), kimi("a lantern too"));
    [kimi_session(s), vec![agent]].concat()
}

fn item(s: Says) -> Value {
    json!({"id": TASK, "ts": 1, "cwdOnTaskInitialization": s.folder, "task": s.title, "note": s.note})
}

/// `has` tells what a file can say: a note (n), a folder (f), a title (t), an archive mark (a).
const ROWS: &[Row] = &[
    Row {
        name: "codex session_index.jsonl",
        id: "codex:11111111-aaaa-4bbb-8ccc-000000000001",
        files: codex,
        path: |_| ".codex/session_index.jsonl".into(),
        text: |s| lines(&[json!({"id": ID, "thread_name": s.title, "note": s.note})]),
        has: "nt",
    },
    Row {
        name: "cline history_item.json",
        id: "cline:1893578400000",
        files: cline_task,
        path: |_| format!(".cline/data/tasks/{TASK}/history_item.json"),
        text: |s| item(s).to_string(),
        has: "nft",
    },
    Row {
        name: "cline taskHistory.json",
        id: "cline:1893578400000",
        files: cline_task,
        path: |_| ".cline/data/state/taskHistory.json".into(),
        text: |s| json!([item(s)]).to_string(),
        has: "nft",
    },
    Row {
        name: "cline taskHistory.json beside history_item.json",
        id: "cline:1893578400000",
        files: |s| {
            [cline_task(s), vec![(format!(".cline/data/tasks/{TASK}/history_item.json"), item(GOOD).to_string())]]
                .concat()
        },
        path: |_| ".cline/data/state/taskHistory.json".into(),
        text: |s| json!([item(s)]).to_string(),
        has: "nft",
    },
    Row {
        name: "cline taskHistory.json beside a compressed history_item.json",
        id: "cline:1893578400000",
        files: |s| {
            let own = (format!(".cline/data/tasks/{TASK}/history_item.json.gz"), item(GOOD).to_string());
            [cline_task(s), vec![own]].concat()
        },
        path: |_| ".cline/data/state/taskHistory.json".into(),
        text: |s| json!([item(s)]).to_string(),
        has: "nft",
    },
    Row {
        name: "cline manifest",
        id: "cline:1893578400000",
        files: cline_session,
        path: |_| format!(".cline/data/sessions/{TASK}/{TASK}.json"),
        text: |s| {
            json!({"version": 1, "session_id": TASK, "cwd": s.folder, "note": s.note, "metadata": {"title": s.title}})
                .to_string()
        },
        has: "nft",
    },
    Row {
        name: "cline history_item.json of a continued task",
        id: "cline:1893578400000",
        files: cline_both,
        path: |_| format!(".cline/data/tasks/{TASK}/history_item.json"),
        text: |s| item(s).to_string(),
        has: "nft",
    },
    Row {
        name: "cline taskHistory.json of a continued task",
        id: "cline:1893578400000",
        files: cline_both,
        path: |_| ".cline/data/state/taskHistory.json".into(),
        text: |s| json!([item(s)]).to_string(),
        has: "nft",
    },
    Row {
        name: "continue sessions.json",
        id: "continue:s1",
        files: continued,
        path: |_| ".continue/sessions/sessions.json".into(),
        text: |s| {
            json!([{"sessionId": "s1", "title": s.title, "workspaceDirectory": s.folder, "note": s.note}]).to_string()
        },
        has: "nft",
    },
    Row {
        name: "gemini projects.json",
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        files: |_| gemini_like(".gemini"),
        path: |_| ".gemini/projects.json".into(),
        text: |s| json!({"projects": {s.folder: "g"}}).to_string(),
        has: "f",
    },
    Row {
        name: "gemini tmp .project_root",
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        files: |_| gemini_like(".gemini"),
        path: |_| ".gemini/tmp/g/.project_root".into(),
        text: |s| s.folder.into(),
        has: "f",
    },
    Row {
        name: "gemini history .project_root",
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        files: |_| gemini_like(".gemini"),
        path: |_| ".gemini/history/g/.project_root".into(),
        text: |s| s.folder.into(),
        has: "f",
    },
    Row {
        name: "qwen projects.json",
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        files: |_| gemini_like(".qwen"),
        path: |_| ".qwen/projects.json".into(),
        text: |s| json!({"projects": {s.folder: "g"}}).to_string(),
        has: "f",
    },
    Row {
        name: "qwen .project_root",
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        files: |_| gemini_like(".qwen"),
        path: |_| ".qwen/tmp/g/.project_root".into(),
        text: |s| s.folder.into(),
        has: "f",
    },
    Row {
        name: "gemini trustedFolders.json",
        id: "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
        files: |s| hashed(".gemini", s),
        path: |_| ".gemini/trustedFolders.json".into(),
        text: |s| json!({s.folder: "TRUST_FOLDER"}).to_string(),
        has: "f",
    },
    Row {
        name: "qwen trustedFolders.json",
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        files: |s| hashed(".qwen", s),
        path: |_| ".qwen/trustedFolders.json".into(),
        text: |s| json!({s.folder: "TRUST_FOLDER"}).to_string(),
        has: "f",
    },
    Row {
        name: "kimi state.json",
        id: "kimi:s1",
        files: kimi_session,
        path: |_| format!(".kimi/sessions/{}/s1/state.json", hash("/w/open")),
        text: |s| {
            json!({"custom_title": s.title, "archived": s.archived, "additional_dirs": [s.folder], "note": s.note})
                .to_string()
        },
        has: "nfta",
    },
    Row {
        name: "kimi metadata.json",
        id: "kimi:s1",
        files: kimi_session,
        path: |_| format!(".kimi/sessions/{}/s1/metadata.json", hash("/w/open")),
        text: |s| json!({"title": s.title, "archived": s.archived, "note": s.note}).to_string(),
        has: "nta",
    },
    Row {
        name: "kimi meta.json of a subagent",
        id: "kimi:a1",
        files: kimi_agent,
        path: |_| format!(".kimi/sessions/{}/s1/subagents/a1/meta.json", hash("/w/open")),
        text: |s| json!({"description": s.title, "note": s.note}).to_string(),
        has: "nt",
    },
    Row {
        name: "kimi kimi.json",
        id: "kimi:s1",
        files: |s| vec![(format!(".kimi/sessions/{}/s1/context.jsonl", hash(s.folder)), kimi(SAID))],
        path: |_| ".kimi/kimi.json".into(),
        text: kimi_known,
        has: "f",
    },
];

/// The state of each copy: `""` is the plain file.
type Layout = &'static [(&'static str, bool)];
const LAYOUTS: &[Layout] = &[
    &[("", true)],
    &[(".zst", true)],
    &[(".gz", true)],
    &[("", false), (".zst", true)],
    &[("", false), (".gz", true)],
    &[("", true), (".zst", false)],
    &[("", true), (".gz", false)],
    &[(".zst", false), (".gz", true)],
    &[(".zst", true), (".gz", false)],
    &[("", false), (".zst", false), (".gz", true)],
];

fn pack(end: &str, text: &str) -> Vec<u8> {
    match end {
        ".zst" => zst(text.as_bytes()),
        ".gz" => gzip(text.as_bytes()),
        _ => text.as_bytes().to_vec(),
    }
}

fn found(home: &Home, args: &[&str]) -> BTreeSet<String> {
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 50, "subagents": true}});
    let (v, _) = home.serve(args, ask.to_string().as_bytes());
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect()
}

fn store(row: &Row, layout: Layout, bad: Says) -> Home {
    let home = Home::new();
    for (path, text) in (row.files)(bad) {
        let end = if path.ends_with(".gz") { ".gz" } else { "" };
        home.write(&path, pack(end, &text));
    }
    for (end, is_bad) in layout {
        let says = if *is_bad { bad } else { GOOD };
        home.write(&format!("{}{end}", (row.path)(bad)), pack(end, &(row.text)(says)));
    }
    home
}

fn is_shown(home: &Home, rules: &str, more: &[&str], id: &str) -> bool {
    let list = home.write("list.toml", rules).display().to_string();
    let args = [&["--exclude-file", list.as_str()][..], more].concat();
    let shown = found(home, &args).contains(id);
    let show = json!({"version": 1, "show": {"ref": id, "hidden": true}}).to_string();
    let (v, _) = home.serve(&args, show.as_bytes());
    assert_eq!(v["error"].is_null(), shown, "search and show differ for {id}: {v:#}");
    shown
}

/// What each layout gets wrong: a conversation that is shown although a copy says `bad`,
/// or hidden although none does.
fn judge(kind: char, bad: Says, rules: &str, more: &[&str]) -> Vec<String> {
    let mut wrong = Vec::new();
    for row in ROWS.iter().filter(|r| r.has.contains(kind)) {
        for layout in LAYOUTS {
            let home = store(row, layout, bad);
            if !is_shown(&home, NOBODY, &[], row.id) {
                wrong.push(format!("{}, {layout:?}: hidden without a reason", row.name));
            }
            if is_shown(&home, rules, more, row.id) {
                wrong.push(format!("{}, {layout:?}: SHOWN", row.name));
            }
        }
        for good in [&[("", false)][..], &[(".zst", false)], &[(".gz", false)], &[("", false), (".zst", false)]] {
            let home = store(row, good, GOOD);
            if !is_shown(&home, rules, more, row.id) {
                wrong.push(format!("{}, {good:?}: hidden without a reason by {rules}", row.name));
            }
        }
    }
    wrong
}

#[test]
fn a_word_in_any_copy_of_a_small_file_hides_its_conversation() {
    let mut wrong = judge('n', Says { note: "at Juniper Bay", ..GOOD }, WORD, &[]);
    wrong.extend(judge('t', Says { title: "At Juniper Bay", ..GOOD }, WORD, &[]));
    wrong.extend(judge('f', Says { folder: "/w/Juniper Bay", ..GOOD }, WORD, &[]));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_folder_a_title_or_an_archive_mark_in_any_copy_decides() {
    let mut wrong = judge('f', Says { folder: "/w/shut", ..GOOD }, "folders = [\"/w/shut\"]\n", &[]);
    wrong.extend(judge('t', Says { title: "Cedar plan", ..GOOD }, "titles = [\"*Cedar*\"]\n", &[]));
    wrong.extend(judge('a', Says { archived: true, ..GOOD }, NOBODY, &["--no-archive"]));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Files that hold the messages. `tests/compressed.rs` and the tests of the adapters have them.
const TALKS: &str = ".aider.chat.history.md projects/**/*.jsonl **/*.messages.json **/api_conversation_history.json
    **/claude_messages.json **/ui_messages.json */*.messages.json .messages.json api_conversation_history.json
    claude_messages.json sessions/*/*.messages.json tasks/*/api_conversation_history.json
    tasks/*/claude_messages.json tasks/*/ui_messages.json ui_messages.json {d}/**/rollout-*.jsonl
    **/*-*-*-*-*.json **/sessions/*.json sessions/*.json **/*.jsonl **/*.jsonl.gz **/*.jsonl.zst
    **/chats/*/*.json{end} **/checkpoint*.json **/logs.json **/session-*.json tmp/*/chats/*/*.json
    tmp/*/chats/*/*.jsonl tmp/*/chats/session-*.json tmp/*/chats/session-*.jsonl tmp/*/checkpoint*.json
    tmp/*/logs.json data/sessions/*.jsonl sessions/*.jsonl sessions/*/*.jsonl {session}/{file}.jsonl {name}.jsonl
    project/*/storage/session/info/*.json storage/session/*/*.json *.jsonl --*--/*.jsonl sessions/**/*.jsonl
    projects/*/chats/*.jsonl projects/*/chats/archive/*.jsonl projects/*/subagents/*/agent-*.jsonl {id}.jsonl
    {id}{SESSION} {name}.{end} {}.{end} {name}{end} .json .jsonl {}.json {id}.json";

/// Databases. No tool compresses them, and `tests/two_databases.rs` has their copies.
const DATABASES: &str = "crush.db **/*.db **/*.sqlite **/*.sqlite3 data/sessions/sessions.db sessions.db
    sessions/sessions.db .db .sqlite opencode*.db statev2.sqlite userdata/state.sqlite userdata/statev2.sqlite
    db/0-{channel}/db.sqlite threads/threads-db.1.mdb threads/threads.db";

/// Files that say nothing about a conversation: a store in another place (`tests/settings.rs`), the name of this
/// installation for a link, and the text threads of Zed, which are only reported.
const OTHERS: &str = "settings.json environment-id .zed.json";

const FOLDERS: &str = ".claude .cline/data .vscode-mock/global-storage User/globalStorage data sessions tasks .codex
    .continue .cache/.gemini .gemini chats .config/goose .local/share goose .kimi .kimi-code message part
    storage/message storage/session project .pi/agent .qwen archive projects resources subagents .t3 worktrees
    .config/zed/conversations conversations zed";

/// Where a name is no text in the code: the adapter, what stands there, and why no small
/// file is forgotten.
const VARIABLES: &[(&str, &str, &str)] = &[
    ("aider", "FILE", "a constant, and its text is checked"),
    ("cline", "API n name", "constants with the names of the transcripts of a task"),
    ("cline", "editor s e id", "folders of editors and of one conversation"),
    ("crush", "REGISTRY", "a constant, and its text is checked"),
    ("crush", "data", "the folder of a project, from the registry"),
    ("goose", "DATABASE", "a constant, and its text is checked"),
    ("goose", "folder", "the two folders with the database, whose names are checked"),
    ("gemini", "place &name file", "constants, and the names that a folder has. Their texts are checked"),
    ("gemini", "&name file_part(id", "the folder beside a conversation, where every file is checked"),
    ("kimi", "name n", "transcripts of one session"),
    (
        "opencode",
        "f below name key id &id stem(Path::new(name",
        "a record of its own, or the folder of one conversation",
    ),
    (
        "qwen",
        "session n id &r.kind &r.resource_id &name file name folder.chars(",
        "a session, its folder or a project, by its name",
    ),
    ("claude custom kimi qwen mod", "stem(&unit.path", "the folder beside a transcript, where every file is checked"),
    (
        "mod",
        "p n &rel &name &entry.path fixed(f name",
        "from a folder, or from the patterns of an adapter, which are checked",
    ),
    ("mod", "part &part", "a part of a path, to follow the links in it"),
    ("mod", "stem(way", "the folder beside a link to a transcript, where every file is checked"),
];

/// The file names in the code of an adapter: each text with the ending of a file, and each
/// text that becomes part of a path. The second list has what is no text there.
fn names(code: &str) -> [BTreeSet<String>; 2] {
    let code = code.split("\n#[cfg(test)]").next().unwrap();
    let code: Vec<&str> = code.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
    let code = code.join("\n");
    let all = |pattern: &str| -> BTreeSet<String> {
        regex::Regex::new(pattern).unwrap().captures_iter(&code).map(|c| c[1].to_owned()).collect()
    };
    let mut texts =
        all(r#""([^"\s]*(?:\.(?:jsonl?|toml|ya?ml|db|sqlite3?|mdb|txt|md|log|lock|ini)\b|\.\w+_root|\*\.\w)[^"\s]*)""#);
    texts.extend(all(r#"\.(?:join|with_file_name|with_extension)\(\s*(?:&?format!\(\s*)?"([^"\s\\]+)""#));
    texts.extend(all(r#"format!\(\s*"([^"\s]*\.\w[^"\s]*)""#));
    let mut others = all(r#"\.(?:join|with_file_name|with_extension)\(\s*([^"\s),][^\s),]*)"#);
    others.retain(|arg| !arg.contains("format!"));
    [texts, others]
}

/// Whoever adds a file to an adapter also adds it to `ROWS`, or says here what it is. This
/// sees a text with a known ending or a pattern, each text that becomes part of a path, and
/// each other argument there. It cannot see a new value in a variable that is already known.
#[test]
fn every_file_that_an_adapter_opens_is_known_here() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sources");
    let known: BTreeSet<&str> = [TALKS, DATABASES, OTHERS, FOLDERS].iter().flat_map(|l| l.split_whitespace()).collect();
    let variables: BTreeSet<(&str, &str)> = VARIABLES
        .iter()
        .flat_map(|(adapters, args, _)| {
            adapters.split(' ').flat_map(|adapter| args.split(' ').map(move |arg| (adapter, arg)))
        })
        .collect();
    let mut wrong = Vec::new();
    let (mut seen, mut seen_variables) = (BTreeSet::new(), BTreeSet::new());
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let adapter = path.file_stem().unwrap().to_string_lossy().replace("continue_dev", "continue");
        let [texts, others] = names(&std::fs::read_to_string(&path).unwrap());
        for name in texts {
            let file = name.rsplit('/').next().unwrap().replace("{root}", TASK);
            let of_adapter = |r: &&Row| r.name.split(' ').next() == Some(&*adapter);
            let has_row = ROWS.iter().filter(of_adapter).any(|r| (r.path)(GOOD).ends_with(&format!("/{file}")));
            // Crush keeps the places of its stores in a file that has the name of a list of Gemini CLI.
            let is_known = known.contains(&*name) || (&*adapter, &*name) == ("crush", "projects.json");
            if !has_row && !is_known {
                wrong.push(format!("{adapter}: {name}"));
            }
            seen.insert(name);
        }
        for arg in others {
            if !variables.contains(&(&*adapter, &*arg)) {
                wrong.push(format!("{adapter}: the variable {arg}"));
            }
            seen_variables.insert((adapter.clone(), arg));
        }
    }
    let mut gone: Vec<_> = known.iter().filter(|n| !seen.contains(**n)).map(|n| (*n).to_owned()).collect();
    let is_gone =
        |(adapter, arg): &&(&str, &str)| !seen_variables.contains(&((*adapter).to_owned(), (*arg).to_owned()));
    gone.extend(variables.iter().filter(is_gone).map(|(adapter, arg)| format!("{adapter}: {arg}")));
    assert!(wrong.is_empty() && gone.is_empty(), "not in ROWS: {wrong:#?}\nno longer in the code: {gone:?}");
}

/// The test above is worth no more than what `names` sees.
#[test]
fn a_new_file_name_is_seen_in_each_form() {
    for (code, texts, others) in [
        (r#"a.join("new-list")"#, 1, 0),
        (r#"let n = "notes.json";"#, 1, 0),
        (r#"path.with_file_name("marks")"#, 1, 0),
        (r#"path.with_extension("meta")"#, 1, 0),
        (r#"let n = format!("{id}.meta");"#, 1, 0),
        (r#"vec!["*/*.index".into()]"#, 1, 0),
        ("a.join(\n    \"marks\",\n)", 1, 0),
        (r#"a.join(format!("{id}-marks"))"#, 1, 0),
        ("a.join(MARKS)", 0, 1),
        ("a.with_file_name(&marks)", 0, 1),
        ("a.join(marks(id))", 0, 1),
        ("thread.join().unwrap()", 0, 0),
        ("// a.join(\"old\")", 0, 0),
    ] {
        let [t, o] = names(code);
        assert_eq!((t.len(), o.len()), (texts, others), "{code}: {t:?} {o:?}");
    }
}

#[test]
fn a_copy_that_cannot_be_read_hides_and_a_link_to_nowhere_does_not_leak() {
    let bad = Says { note: "at Juniper Bay", folder: "/w/shut", ..GOOD };
    let rules = "folders = [\"/w/shut\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\n";
    let mut wrong = Vec::new();
    for row in ROWS {
        for end in [".zst", ".gz"] {
            for with_plain in [false, true] {
                for harm in ["cut", "text", "mode", "nowhere", "folder"] {
                    let home = store(row, if with_plain { &[("", false)] } else { &[] }, bad);
                    let path = format!("{}{end}", (row.path)(bad));
                    let long = format!("{}{}", (row.text)(bad), " ".repeat(200_000));
                    let whole = pack(end, &long);
                    match harm {
                        "cut" => _ = home.write(&path, &whole[..whole.len() / 2]),
                        "text" => _ = home.write(&path, (row.text)(bad)),
                        "mode" => {
                            let file = home.write(&path, &whole);
                            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o000)).unwrap();
                        }
                        "nowhere" => {
                            let at = home.path(&path);
                            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                            symlink(home.path("gone"), at).unwrap();
                        }
                        _ => std::fs::create_dir_all(home.path(&path)).unwrap(),
                    }
                    // A link to nowhere and a folder say no more than a file that was deleted.
                    let shown = is_shown(&home, rules, &[], row.id);
                    let must_hide = !matches!(harm, "nowhere" | "folder");
                    if shown && must_hide {
                        wrong.push(format!("{}{end}, plain {with_plain}, {harm}: SHOWN", row.name));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A plain list was started afresh, and only the compressed copy names the folder of an
/// older conversation. The word is in that folder.
#[test]
fn a_word_in_a_folder_that_only_the_compressed_list_names_hides_with_a_fresh_plain_list() {
    let word = "/w/Juniper Bay";
    let lists: [(&str, &str, String, String, String, String); 5] = [
        (
            "kimi kimi.json",
            "kimi:s1",
            format!(".kimi/sessions/{}/s1/context.jsonl", hash(word)),
            ".kimi/kimi.json".into(),
            kimi_known(GOOD),
            kimi_known(Says { folder: word, ..GOOD }),
        ),
        (
            "gemini projects.json",
            "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
            ".gemini/tmp/g/logs.json".into(),
            ".gemini/projects.json".into(),
            json!({"projects": {"/w/open": "other"}}).to_string(),
            json!({"projects": {word: "g"}}).to_string(),
        ),
        (
            "gemini trustedFolders.json",
            "gemini:11111111-aaaa-4bbb-8ccc-000000000001",
            format!(".gemini/tmp/{}/logs.json", SHA[2].1),
            ".gemini/trustedFolders.json".into(),
            json!({"/w/open": "TRUST_FOLDER"}).to_string(),
            json!({word: "TRUST_FOLDER"}).to_string(),
        ),
        (
            "qwen projects.json",
            "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
            ".qwen/tmp/g/logs.json".into(),
            ".qwen/projects.json".into(),
            json!({"projects": {"/w/open": "other"}}).to_string(),
            json!({"projects": {word: "g"}}).to_string(),
        ),
        (
            "qwen trustedFolders.json",
            "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
            format!(".qwen/tmp/{}/logs.json", SHA[2].1),
            ".qwen/trustedFolders.json".into(),
            json!({"/w/open": "TRUST_FOLDER"}).to_string(),
            json!({word: "TRUST_FOLDER"}).to_string(),
        ),
    ];
    let mut wrong = Vec::new();
    for (name, id, talk, list, fresh, old) in lists {
        for (end, plain) in [("", false), (".zst", false), (".gz", false), (".zst", true), (".gz", true)] {
            let home = Home::new();
            let text = if name.starts_with("kimi") { kimi(SAID) } else { gemini_like("x").remove(0).1 };
            home.write(&talk, text);
            if plain {
                home.write(&list, &fresh);
            }
            home.write(&format!("{list}{end}"), pack(end, &old));
            assert!(is_shown(&home, NOBODY, &[], id), "{name}");
            if is_shown(&home, WORD, &[], id) {
                wrong.push(format!("{name}{end}, fresh plain list {plain}: SHOWN"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Every text in an answer, with the way to it.
fn texts(v: &Value, at: &str, out: &mut Vec<(String, String)>) {
    match v {
        Value::String(s) => out.push((at.to_owned(), s.clone())),
        Value::Array(all) => all.iter().for_each(|v| texts(v, at, out)),
        Value::Object(all) => all.iter().for_each(|(k, v)| {
            out.push((format!("{at}.key"), k.clone()));
            texts(v, &format!("{at}.{k}"), out)
        }),
        _ => {}
    }
}

#[test]
fn no_field_tells_a_restricted_caller_where_a_transcript_is() {
    let mut wrong = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for (end, is_extra) in [("", false), (".zst", false), (".gz", false), ("", true), (".zst", true), (".gz", true)] {
        let home = Home::new();
        let shop = home.path("shop");
        std::fs::create_dir_all(&shop).unwrap();
        let shop = shop.canonicalize().unwrap().display().to_string();
        let store = if is_extra { "vault/keep" } else { ".claude" };
        home.write(&format!("{store}/projects/p/s1.jsonl{end}"), pack(end, &claude(&shop, &[SAID])));
        let cut = pack(".zst", &claude(&shop, &[&"a lantern and more ".repeat(5000)]));
        home.write(&format!("{store}/projects/p/s2.jsonl.zst"), &cut[..cut.len() / 2]);
        home.write(&format!("{store}/projects/p/s3.jsonl"), "{\"type\":\"user\",\"message\":\n");
        home.write("logins.txt", "claude:s1 me@example.com\n");
        home.write("list.toml", NOBODY);
        if is_extra {
            home.config(&format!("[sources.claude]\nroots = [\"{}\"]\n", home.path(store).display()));
        }
        let (list, logins) =
            (home.path("list.toml").display().to_string(), home.path("logins.txt").display().to_string());
        let cases: [(&str, Vec<&str>); 9] = [
            ("only-under", vec!["--only-under", &shop]),
            ("only-source", vec!["--only-source", "claude"]),
            ("no-hidden", vec!["--no-hidden"]),
            ("no-archive", vec!["--no-archive"]),
            ("exclude-file", vec!["--exclude-file", &list]),
            ("no-subagents", vec!["--no-subagents"]),
            ("strict", vec!["--strict"]),
            ("hide-parents", vec!["--hide-parents"]),
            ("logins", vec!["--only-login", "me@example.com", "--login-of", &logins]),
        ];
        for (name, args) in cases {
            for ask in [
                json!({"version": 1, "search": {"queries": ["lantern"], "hidden": true}}),
                json!({"version": 1, "show": {"ref": "claude:s1", "hidden": true}}),
                json!({"version": 1, "show": {"ref": "claude:s2"}}),
                json!({"version": 1, "show": {"ref": "claude:nobody"}}),
                json!({"version": 1, "search": {"queries": ["lantern"], "archives": [{"path": "/nowhere", "source": "claude"}]}}),
                json!({"version": 1, "rules": "folders = 1", "search": {"queries": ["lantern"]}}),
                json!({"version": 1, "search": {"queries": ["lantern"], "sources": ["codex"]}}),
            ] {
                for more in [&[][..], &["--set", "serve.totals=true"]] {
                    let (v, _) = home.serve(&[&args[..], more].concat(), ask.to_string().as_bytes());
                    let mut all = Vec::new();
                    texts(&v, "", &mut all);
                    for (at, text) in all {
                        if text.contains('/') {
                            seen.insert(at.clone());
                        }
                        let base = home.path("").display().to_string();
                        let tells = [".claude", "vault", "projects/p", "list.toml", "logins.txt"];
                        // The caller needs it to continue the conversation.
                        if at.ends_with("resume.env.CLAUDE_CONFIG_DIR") {
                            assert!(is_extra);
                            continue;
                        }
                        if tells.iter().any(|t| text.contains(t))
                            || text.contains(base.trim_end_matches('/')) && !text.contains("/shop")
                        {
                            wrong.insert(format!("{name}, extra root {is_extra}, {end:?}: {at}"));
                        }
                    }
                }
            }
        }
    }
    eprintln!("fields with a path: {seen:?}");
    assert!(wrong.is_empty(), "{}", wrong.into_iter().collect::<Vec<_>>().join("\n"));
}

/// Qwen Code goes on with an old conversation in a new file. The old one does not come back
/// when somebody archived and compressed the new one.
#[test]
fn an_old_file_of_qwen_knows_a_compressed_session() {
    let word = "/w/open";
    for end in ["", ".zst", ".gz"] {
        for (place, count) in [("", 1), ("archive/", 0)] {
            let home = Home::new();
            for (path, text) in gemini_like(".qwen") {
                home.write(&path, text);
            }
            home.write(".qwen/tmp/g/.project_root", word);
            let message = json!({"role": "user", "parts": [{"text": SAID}]});
            let session = lines(&[
                json!({"uuid": "a", "sessionId": ID, "timestamp": "2030-01-02T10:00:00Z", "type": "user", "cwd": word, "message": message}),
            ]);
            home.write(&format!(".qwen/projects/-w-open/chats/{place}{ID}.jsonl{end}"), pack(end, &session));
            assert_eq!(found(&home, &["--no-archive"]).len(), count, "{place:?} {end:?}");
        }
    }
}

/// Cline and Continue can write a second entry for a conversation. The last one says what
/// is shown, and all of them count for the rules.
#[test]
fn the_last_entry_of_a_list_is_shown_and_all_count() {
    let entry = |folder: &str, title: &str, day: &str| {
        let day = format!("{day}T10:00:00.000Z");
        json!({"id": TASK, "ts": 1, "cwdOnTaskInitialization": folder, "workspaceDirectory": folder, "sessionId": "s1", "title": title, "dateCreated": day})
    };
    let all = json!([
        entry("/w/first", "First", "2030-01-02"),
        entry("/w/shut", "Cedar plan", "2030-01-03"),
        entry("/w/last", "Last", "2030-01-04"),
    ]);
    let home = Home::new();
    for (path, text) in cline_task(GOOD).into_iter().chain(continued(GOOD)) {
        home.write(&path, text);
    }
    home.write(".cline/data/state/taskHistory.json", all.to_string());
    home.write(".continue/sessions/sessions.json", all.to_string());
    let found = home.json(&["lantern"]);
    let of = |id: &str| found["conversations"].as_array().unwrap().iter().find(|c| c["ref"] == id).unwrap();
    assert_eq!(of("cline:1893578400000")["folder"], "/w/last");
    assert_eq!(of("continue:s1")["hits"][0]["time"], "2030-01-04T10:00:00.000Z");
    assert!(!is_shown(&home, "folders = [\"/w/shut\"]\n", &[], "cline:1893578400000"));
    assert!(!is_shown(&home, "titles = [\"*Cedar*\"]\n", &[], "continue:s1"));
    let open = home.write("open/a", "").parent().unwrap().display().to_string();
    // The list can keep a folder that the session had before, also when its own file has one.
    let said = json!({"sessionId": "s1", "title": "", "workspaceDirectory": format!("file://{open}"),
        "history": [{"message": {"role": "user", "content": SAID}}]});
    home.write(".continue/sessions/s1.json", said.to_string());
    assert!(!is_shown(&home, "folders = [\"/w/shut\"]\n", &[], "continue:s1"));
    assert!(!is_shown(&home, NOBODY, &["--only-under", &open], "continue:s1"));
    home.write(".continue/sessions/sessions.json", json!([entry(&open, "Cart", "2030-01-02")]).to_string());
    assert!(is_shown(&home, "folders = [\"/w/shut\"]\n", &["--only-under", &open], "continue:s1"));
    // The list can be old, so it does not make a folder known.
    let own = json!({"sessionId": "s1", "title": "", "history": said["history"]});
    let none = json!({"sessionId": "s1", "title": "", "history": said["history"], "workspaceDirectory": ""});
    for text in [own, none] {
        home.write(".continue/sessions/s1.json", text.to_string());
        assert!(!is_shown(&home, NOBODY, &["--only-under", &open], "continue:s1"));
        assert!(!is_shown(&home, "folders = [\"/w/shut\"]\n", &[], "continue:s1"));
        assert!(is_shown(&home, NOBODY, &[], "continue:s1"));
        let found = home.json(&["lantern"]);
        let own = found["conversations"].as_array().unwrap().iter().find(|c| c["ref"] == "continue:s1").unwrap();
        assert_eq!(own["folder"], Value::Null);
    }
    let odd = said.to_string().replace(&format!("\"file://{open}\""), "{\"path\": \"/w/shut\"}");
    home.write(".continue/sessions/s1.json", odd);
    assert!(!is_shown(&home, "folders = [\"/w/shut\"]\n", &[], "continue:s1"));
    assert!(is_shown(&home, NOBODY, &[], "continue:s1"));
}

/// A folder that is no text is a folder that nobody knows. The plain entry beside it names
/// another one.
#[test]
fn a_folder_that_is_no_text_is_an_unknown_folder() {
    let mut wrong = Vec::new();
    for name in ["cline taskHistory.json", "cline history_item.json", "continue sessions.json"] {
        let row = ROWS.iter().find(|r| r.name == name).unwrap();
        let good: Value = serde_json::from_str(&(row.text)(GOOD)).unwrap();
        for (folder, is_known) in
            [(json!({"path": "/w/shut"}), false), (json!(["/w/shut"]), false), (json!(null), true)]
        {
            let mut odd = if good.is_array() { good[0].clone() } else { good.clone() };
            let field = if name.starts_with("cline") { "cwdOnTaskInitialization" } else { "workspaceDirectory" };
            assert_eq!(odd[field], "/w/open", "{name}");
            odd[field] = folder.clone();
            let home = store(row, &[("", false)], GOOD);
            // A list has both entries. A file of one task has a compressed copy.
            let list = if good.is_array() { json!([good[0], odd]).to_string() } else { odd.to_string() };
            let end = if good.is_array() { "" } else { ".gz" };
            home.write(&format!("{}{end}", (row.path)(GOOD)), pack(end, &list));
            for (rules, more, want) in [
                ("folders = [\"/w/shut\"]\n", &[][..], is_known),
                (NOBODY, &["--only-under", "/"], is_known),
                (NOBODY, &[], true),
            ] {
                if is_shown(&home, rules, more, row.id) != want {
                    wrong.push(format!("{name} {folder} {rules} {more:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Part of a shared list has a shape that no version is known to write. Nobody can tell
/// which conversation it is about, so with a rule it hides. Without one it says nothing.
#[test]
fn an_unknown_shape_in_a_shared_list_hides_only_with_a_rule() {
    let odd = json!({"key": "x", "at": "/w/shut"});
    let cases = [
        ("cline taskHistory.json", json!([item(GOOD), odd])),
        ("continue sessions.json", json!([{"sessionId": "s1", "title": "Cart"}, odd])),
        ("gemini projects.json", json!({"projects": {"/w/open": "g", "/w/shut": {"name": "g"}}})),
        ("gemini projects.json", json!({"projects": [odd]})),
        ("gemini projects.json", json!({"folders": {"/w/shut": "g"}})),
        ("qwen projects.json", json!({"folders": {"/w/shut": "g"}})),
        ("kimi kimi.json", json!({"work_dirs": [odd]})),
        ("kimi kimi.json", json!({"work_dirs": {"/w/shut": "local"}})),
        ("kimi kimi.json", json!({"folders": [odd]})),
    ];
    let mut wrong = Vec::new();
    for (name, list) in cases {
        let row = ROWS.iter().find(|r| r.name == name).unwrap();
        for end in ["", ".gz"] {
            let home = store(row, &[], GOOD);
            home.write(&format!("{}{end}", (row.path)(GOOD)), pack(end, &list.to_string()));
            if is_shown(&home, NOBODY, &[], row.id) {
                wrong.push(format!("{name}{end} {list}: SHOWN"));
            }
            let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
            let (v, _) = home.serve(&[], ask.as_bytes());
            assert!(v.to_string().contains(row.id), "{name}{end} {list}: {v:#}");
            assert!(!v.to_string().contains("shape") && !v.to_string().contains("damaged"), "{name}{end}: {v:#}");
        }
        // A list without an entry is not one of another version.
        for list in ["{}", "[]"] {
            let home = store(row, &[], GOOD);
            let is_object = !matches!(name, "cline taskHistory.json" | "continue sessions.json");
            if is_object == (list == "{}") {
                home.write(&(row.path)(GOOD), list);
                assert!(is_shown(&home, NOBODY, &[], row.id), "{name} {list}");
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The oldest layout names a folder by the hash of its path. When a list that can be read
/// has a folder with that hash, no damaged list can name another one.
#[test]
fn a_folder_with_a_known_hash_is_not_in_doubt() {
    const ID: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
    for tool in ["gemini", "qwen"] {
        for (project, trusted, shown) in [
            (SHA[0].1, "/w/open", true),
            // The hash is of a folder that no list names.
            (SHA[0].1, "/w/else", false),
            // A short name comes from the damaged list.
            ("g", "/w/open", false),
        ] {
            for harm in ["{\"projects\": {\"/w/op", "[]"] {
                let home = Home::new();
                let folder = format!(".{tool}");
                home.write(&format!("{folder}/tmp/{project}/logs.json"), gemini_like(&folder).remove(0).1);
                home.write(&format!("{folder}/trustedFolders.json"), json!({trusted: "TRUST_FOLDER"}).to_string());
                home.write(&format!("{folder}/projects.json"), harm);
                let id = format!("{tool}:{ID}");
                assert_eq!(is_shown(&home, NOBODY, &[], &id), shown, "{tool} {project} {trusted} {harm}");
                assert!(!is_shown(&home, "folders = [\"/w/open\"]\n", &[], &id), "{tool} {project} {trusted} {harm}");
            }
        }
    }
}
