//! Files that name a further folder for the conversations of a tool. When one of them
//! cannot be read, a conversation in that folder is not checked.
//!
//! All names and conversations are invented.

mod common;

use common::{Home, gzip};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::os::unix::fs::{PermissionsExt, symlink};

const RULES: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const ID: &str = "11111111-aaaa-4bbb-8ccc-000000000001";

fn lines(all: &[Value]) -> String {
    all.iter().map(|v| format!("{v}\n")).collect()
}

fn pi(text: &str) -> String {
    lines(&[
        json!({"type": "session", "version": 3, "id": "s1", "timestamp": "2030-01-02T10:00:00.000Z", "cwd": "/w/shop"}),
        json!({"type": "message", "id": "a1", "timestamp": "2030-01-02T10:00:02.000Z", "message": {"role": "user", "content": text}}),
    ])
}

fn qwen(text: &str) -> String {
    let message = json!({"role": "user", "parts": [{"text": text}]});
    lines(&[
        json!({"uuid": "a", "sessionId": ID, "timestamp": "2030-01-02T10:00:00Z", "type": "user", "cwd": "/w", "message": message}),
    ])
}

struct Tool {
    id: &'static str,
    settings: &'static str,
    /// The same conversation in the usual folder and in the one that the settings name.
    usual: &'static str,
    other: &'static str,
    talk: fn(&str) -> String,
    says: fn(&str) -> Value,
}

const TOOLS: [Tool; 2] = [
    Tool {
        id: "pi:s1",
        settings: ".pi/agent/settings.json",
        usual: ".pi/agent/sessions/--w--/2030-01-02T10-00-00-000Z_s1.jsonl",
        other: "other/2030-01-02T10-00-00-000Z_s1.jsonl",
        talk: pi,
        says: |folder| json!({"theme": "dark // not a comment", "sessionDir": folder}),
    },
    Tool {
        id: "qwen:11111111-aaaa-4bbb-8ccc-000000000001",
        settings: ".qwen/settings.json",
        usual: ".qwen/projects/w/chats/11111111-aaaa-4bbb-8ccc-000000000001.jsonl",
        other: "other/projects/w/chats/11111111-aaaa-4bbb-8ccc-000000000001.jsonl",
        talk: qwen,
        says: |folder| json!({"advanced": {"runtimeOutputDir": folder}}),
    },
];

fn pack(end: &str, text: &str) -> Vec<u8> {
    match end {
        ".zst" => zstd::encode_all(text.as_bytes(), 3).unwrap(),
        ".gz" => gzip(text.as_bytes()),
        _ => text.into(),
    }
}

/// The conversations that were found, and all warnings.
fn answer(home: &Home, args: &[&str]) -> (BTreeSet<String>, String) {
    let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
    let (v, _) = home.serve(args, ask.as_bytes());
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    (
        all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect(),
        v["search"]["searched"]["warnings"].to_string(),
    )
}

/// The usual folder has a clean copy, and the other one has the copy with the word.
fn store(tool: &Tool) -> (Home, String) {
    let home = Home::new();
    home.write(tool.usual, (tool.talk)("a lantern"));
    home.write(tool.other, (tool.talk)("a lantern for Juniper Bay"));
    home.write("list.toml", RULES);
    let says = (tool.says)(&home.path("other").display().to_string()).to_string();
    (home, says)
}

#[test]
fn every_copy_of_the_settings_leads_to_a_store() {
    for tool in &TOOLS {
        for end in ["", ".zst", ".gz"] {
            for plain in [false, true] {
                let (home, says) = store(tool);
                let list = home.path("list.toml").display().to_string();
                assert_eq!(answer(&home, &["--exclude-file", &list]).0.len(), 1, "{}: control", tool.id);
                if plain {
                    home.write(tool.settings, "// nothing here\n{\"other\": /* no */ 1}");
                }
                home.write(&format!("{}{end}", tool.settings), pack(end, &format!("// for me\n{says}")));
                let (found, warnings) = answer(&home, &["--exclude-file", &list]);
                assert!(found.is_empty(), "{} {end:?}, plain {plain}", tool.id);
                assert_eq!(warnings, "[]");
            }
        }
    }
}

#[test]
fn settings_that_cannot_be_read_hide_the_conversations_of_their_tool() {
    let mut wrong = Vec::new();
    for tool in &TOOLS {
        for end in ["", ".zst", ".gz"] {
            for harm in ["cut", "text", "mode", "kind", "nowhere", "folder", "empty"] {
                let (home, says) = store(tool);
                home.claude("s2", "/w/shop", &["a lantern"]);
                let list = home.path("list.toml").display().to_string();
                let path = format!("{}{end}", tool.settings);
                let long = pack(end, &format!("{says}{}", " ".repeat(200_000)));
                match harm {
                    "cut" if end.is_empty() => _ = home.write(&path, &says[..says.len() / 2]),
                    "cut" => _ = home.write(&path, &long[..long.len() / 2]),
                    "text" => _ = home.write(&path, "no settings"),
                    "mode" => {
                        let file = home.write(&path, &long);
                        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o000)).unwrap();
                    }
                    "kind" => {
                        _ = home.write(&path, pack(end, &says.replace(&format!("{:?}", home.path("other")), "[7]")))
                    }
                    "nowhere" => symlink(home.path("gone"), home.path(&path)).unwrap(),
                    "folder" => std::fs::create_dir_all(home.path(&path)).unwrap(),
                    _ => _ = home.write(&path, pack(end, " \n")),
                }
                // These say no more than settings that somebody deleted.
                let is_harmless = matches!(harm, "nowhere" | "folder" | "empty");
                let (found, warnings) = answer(&home, &["--exclude-file", &list]);
                if found.contains(tool.id) != is_harmless || !found.contains("claude:s2") {
                    wrong.push(format!("{}{end}, {harm}: {found:?}", tool.settings));
                }
                let (found, open) = answer(&home, &[]);
                let is_told = open.contains("the settings");
                if found.len() != 2 || is_told == is_harmless {
                    wrong.push(format!("{}{end}, {harm}, without a list: {found:?} {open}", tool.settings));
                }
                assert!(!warnings.contains(tool.settings), "{warnings}");
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The settings have a text where an object with the folder belongs.
#[test]
fn a_text_in_the_place_of_an_object_is_no_folder() {
    let (home, _) = store(&TOOLS[1]);
    let other = home.path("other").display().to_string();
    home.write(TOOLS[1].settings, json!({"advanced": other}).to_string());
    let list = home.path("list.toml").display().to_string();
    assert!(answer(&home, &["--exclude-file", &list]).0.is_empty(), "nobody knows which folder it is");
    let (found, warnings) = answer(&home, &[]);
    assert!(found.len() == 1 && warnings.contains("the settings name no valid folder"), "{found:?} {warnings}");
}

/// Crush keeps the folders of all projects in one list.
#[test]
fn every_copy_of_the_registry_of_crush_leads_to_a_store() {
    let list = ".local/share/crush/projects.json";
    for end in ["", ".zst", ".gz"] {
        for plain in [false, true] {
            let home = Home::new();
            home.write("list.toml", RULES);
            for (place, text) in [(".local/share/crush", "a lantern"), ("shop/.crush", "a lantern for Juniper Bay")] {
                let db = home.write(&format!("{place}/crush.db"), "");
                let db = rusqlite::Connection::open(db).unwrap();
                db.execute_batch(
                    "create table sessions(id text, parent_session_id text, title text, summary_message_id text);
                     create table messages(id text, session_id text, role text, parts text, created_at integer);
                     insert into sessions values('s1', null, 'Cart', null);",
                )
                .unwrap();
                let parts = json!([{"type": "text", "data": {"text": text}}]).to_string();
                db.execute("insert into messages values('m1', 's1', 'user', ?1, 1893578400)", [parts]).unwrap();
            }
            let file = home.path("list.toml").display().to_string();
            let args = ["--exclude-file", file.as_str()];
            assert_eq!(answer(&home, &args).0.len(), 1, "control");
            if plain {
                home.write(list, r#"{"projects": []}"#);
                assert_eq!(answer(&home, &args).0.len(), 1, "an empty list");
            }
            let shop = home.path("shop").display().to_string();
            let says = json!({"projects": [{"path": shop, "data_dir": format!("{shop}/.crush")}]}).to_string();
            home.write(&format!("{list}{end}"), pack(end, &says));
            let (found, warnings) = answer(&home, &args);
            assert!(found.is_empty(), "{end:?}, plain {plain}: {found:?}");
            assert_eq!(warnings, "[]");
            home.write(&format!("{list}{end}"), &pack(end, &says)[..20]);
            assert!(answer(&home, &args).0.is_empty(), "{end:?}, plain {plain}, damaged");
        }
    }
}

/// A link leads to a session as if it were a subagent, where only some of its files count.
/// The same folder is also reached in the usual way, where all of them do.
#[test]
fn a_folder_that_two_ways_lead_to_is_read_for_both() {
    let kimi = |text: &str| lines(&[json!({"role": "user", "content": text})]);
    for (link, usual) in [("a0", "z2"), ("z0", "a2")] {
        let home = Home::new();
        home.write("list.toml", RULES);
        home.write(".kimi/sessions/h1/x1/context.jsonl", kimi("a lantern"));
        home.write("store/h2/s2/context.jsonl", kimi("a cart"));
        home.write("store/h2/s2/subagents/x1/context.jsonl", kimi("a lantern for Juniper Bay"));
        home.write(&format!(".kimi/sessions/{link}/s9/context.jsonl"), kimi("a pond"));
        std::fs::create_dir_all(home.path(&format!(".kimi/sessions/{link}/s9/subagents"))).unwrap();
        let list = home.path("list.toml").display().to_string();
        assert!(answer(&home, &["--exclude-file", &list]).0.contains("kimi:x1"), "control");
        symlink(home.path("store/h2/s2"), home.path(&format!(".kimi/sessions/{link}/s9/subagents/q"))).unwrap();
        symlink(home.path("store/h2"), home.path(&format!(".kimi/sessions/{usual}"))).unwrap();
        let (found, _) = answer(&home, &["--exclude-file", &list]);
        assert!(!found.contains("kimi:x1"), "{link}, {usual}: {found:?}");
        // A circle of links still ends.
        symlink(home.path(".kimi/sessions"), home.path(".kimi/sessions/h1/x1/subagents")).unwrap();
        assert!(!answer(&home, &["--exclude-file", &list]).0.contains("kimi:x1"));
    }
}

/// Projects can share one data folder, and then nobody knows in which of them a
/// conversation ran. The rules look at all of them, and no folder is shown.
#[test]
fn every_project_of_a_data_folder_of_crush_counts() {
    let (bay, other) = ("/w/Juniper Bay", "/w/other");
    let list = |paths: &[&str], data: &str| {
        let all: Vec<Value> = paths.iter().map(|p| json!({"path": p, "data_dir": data})).collect();
        json!({ "projects": all }).to_string()
    };
    let word = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
    let folder = "folders = [\"/w/Juniper Bay\"]\n";
    // The plain list, the compressed one, whether one of them has the name, and what is shown.
    let cases: [(&[&str], &[&str], bool, Value); 8] = [
        (&[bay], &[other], true, Value::Null),
        (&[other], &[bay], true, Value::Null),
        (&[other, bay], &[], true, Value::Null),
        (&[], &[bay, other], true, Value::Null),
        (&[bay], &[], true, bay.into()),
        (&[other], &["/w/third"], false, Value::Null),
        (&[other, "/w/third"], &[], false, Value::Null),
        (&[other], &[other], false, other.into()),
    ];
    let mut wrong = Vec::new();
    for (plain, packed, is_bad, shown) in cases {
        for (place, is_own) in [("data", false), ("shop/.crush", true)] {
            for end in [".zst", ".gz"] {
                let home = Home::new();
                let db = home.write(&format!("{place}/crush.db"), "");
                rusqlite::Connection::open(db)
                    .unwrap()
                    .execute_batch(
                        "create table sessions(id text, parent_session_id text, title text, summary_message_id text);
                         create table messages(id text, session_id text, role text, parts text, created_at integer);
                         insert into sessions values('s1', null, 'Cart', null);
                         insert into messages values('m1', 's1', 'user',
                           '[{\"type\": \"text\", \"data\": {\"text\": \"a lantern\"}}]', 1893578400);",
                    )
                    .unwrap();
                let data = home.path(place).display().to_string();
                let at = ".local/share/crush/projects.json";
                if !plain.is_empty() {
                    home.write(at, list(plain, &data));
                }
                if !packed.is_empty() {
                    home.write(&format!("{at}{end}"), pack(end, &list(packed, &data)));
                }
                let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
                let (v, _) = home.serve(&[], ask.as_bytes());
                let c = &v["search"]["conversations"][0];
                let shown = if is_own { json!(home.path("shop").display().to_string()) } else { shown.clone() };
                assert_eq!(c["folder"], shown, "{plain:?} {packed:?} {place}: {v:#}");
                assert_eq!(c["resume"].is_null(), shown.is_null(), "{plain:?} {packed:?} {place}: {v:#}");
                for rules in [word, folder] {
                    let file = home.write("list.toml", rules).display().to_string();
                    let is_shown = answer(&home, &["--exclude-file", &file]).0.contains("crush:s1");
                    if is_shown == is_bad {
                        wrong.push(format!("{plain:?} {packed:?} {place} {end} {rules:?}: shown {is_shown}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The config names a data folder by its real place, and the list of projects by a link, or
/// the other way round.
#[test]
fn a_data_folder_of_crush_with_two_paths_is_one_folder() {
    for (config, listed) in [("real", "link"), ("link", "real"), ("real", "real")] {
        let home = Home::new();
        let db = home.write("real/talks/crush.db", "");
        rusqlite::Connection::open(db)
            .unwrap()
            .execute_batch(
                "create table sessions(id text, parent_session_id text, title text, summary_message_id text);
                 create table messages(id text, session_id text, role text, parts text, created_at integer);
                 insert into sessions values('s1', null, 'Cart', null);
                 insert into messages values('m1', 's1', 'user',
                   '[{\"type\": \"text\", \"data\": {\"text\": \"a lantern\"}}]', 1893578400);",
            )
            .unwrap();
        symlink(home.path("real"), home.path("link")).unwrap();
        let at = |way: &str| home.path(way).join("talks").display().to_string();
        home.config(&format!("[sources.crush]\ndefault_roots = false\nroots = [\"{}\"]\n", at(config)));
        let list = json!({"projects": [{"path": "/w/Juniper Bay", "data_dir": at(listed)}]});
        home.write(".local/share/crush/projects.json", list.to_string());
        for (rules, is_shown) in [
            ("[[terms]]\nwords = [\"Juniper Bay\"]\n", false),
            ("folders = [\"/w/Juniper Bay\"]\n", false),
            ("[[terms]]\nwords = [\"Maple Bay\"]\n", true),
            ("folders = [\"/w/other\"]\n", true),
        ] {
            let file = home.write("list.toml", rules).display().to_string();
            let found = answer(&home, &["--exclude-file", &file]).0;
            assert_eq!(found.contains("crush:s1"), is_shown, "{config}, {listed}, {rules}: {found:?}");
        }
    }
}

/// Gemini CLI gives a project a short name, and a session also has the hash of the folder
/// it ran in. When they lead to two folders, both count.
#[test]
fn the_folder_of_a_session_counts_beside_that_of_its_project() {
    // SHA-256 of `/w/shut`.
    let hash = "438605c040090f27bfd9a07dbe1ec7030cb2bc37a8cfab6b09e0ad571d608b55";
    let home = Home::new();
    home.write(".gemini/projects.json", json!({"projects": {"/w/open": "g"}}).to_string());
    let text = lines(&[
        json!({"sessionId": "11111111-aaaa-4bbb-8ccc-000000000001", "projectHash": hash}),
        json!({"id": "u1", "type": "user", "content": "a lantern"}),
    ]);
    home.write(".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111.jsonl", text);
    let file = home.write("list.toml", "folders = [\"/w/shut\"]\n").display().to_string();
    let args = ["--exclude-file", file.as_str()];
    assert!(answer(&home, &args).0.is_empty(), "no list has the other folder");
    home.write(".gemini/trustedFolders.json", json!({"/w/shut": "TRUST_FOLDER"}).to_string());
    assert!(answer(&home, &args).0.is_empty());
    // Something that could tell the folder of the hash cannot be read. That hides with every
    // rule, and a hash that nothing explains only with one about folders.
    let file = home.write("list.toml", RULES).display().to_string();
    let args = ["--exclude-file", file.as_str()];
    let list = home.path(".gemini/trustedFolders.json");
    std::fs::write(&list, "{\"/w/shut\": ").unwrap();
    assert!(answer(&home, &args).0.is_empty());
    std::fs::remove_file(&list).unwrap();
    for place in ["tmp", "history"] {
        let root = home.write(&format!(".gemini/{place}/other/.project_root.gz"), &pack(".gz", "/w/shut")[..12]);
        assert!(answer(&home, &args).0.is_empty(), "{place}");
        std::fs::remove_file(root).unwrap();
        assert_eq!(answer(&home, &args).0.len(), 1, "control: {place}");
    }
}

/// Nobody can turn a hash back. So a session with a hash that no list explains ran in an
/// unknown folder, although its project has a known one.
#[test]
fn a_hash_that_nothing_explains_is_an_unknown_folder() {
    // SHA-256 of `/w/open`, `/w/shut` and `/w/shut/inner`.
    const OPEN: &str = "23088cac9b4b480a4abade4e4f0747fdd46315cf834352902ad08c1afade4a67";
    const SHUT: &str = "438605c040090f27bfd9a07dbe1ec7030cb2bc37a8cfab6b09e0ad571d608b55";
    const INNER: &str = "b8b159fd58a247a3b14069833745c65056dab1e73010dd48812b9a84401e9c21";
    let list = |tool: &str| (format!(".{tool}/projects.json"), json!({"projects": {"/w/open": "g"}}).to_string());
    let root = |tool: &str, place: &str| (format!(".{tool}/{place}/g/.project_root"), "/w/open".to_owned());
    let mut wrong = Vec::new();
    for tool in ["gemini", "qwen"] {
        for (project, hash, folders, files, is_known) in [
            ("g", SHUT, json!(null), vec![list(tool)], false),
            ("g", INNER, json!(null), vec![list(tool)], false),
            (OPEN, SHUT, json!(null), vec![list(tool)], false),
            (SHUT, OPEN, json!(null), vec![list(tool)], false),
            ("g", SHUT, json!(["/w/open"]), vec![list(tool)], false),
            // What the tool writes. It has the folder of a project in more than one place.
            ("g", OPEN, json!(null), vec![list(tool)], true),
            ("g", OPEN, json!(null), vec![root(tool, "tmp")], true),
            ("g", OPEN, json!(null), vec![root(tool, "history")], true),
            (OPEN, OPEN, json!(null), vec![list(tool)], true),
            // Only the session tells its folder.
            (OPEN, OPEN, json!(["/w/open"]), vec![], true),
        ] {
            // The JSONL files of Qwen Code have another format and no hash.
            let ends = if tool == "gemini" { &["json", "jsonl"][..] } else { &["json"] };
            for end in ends {
                let home = Home::new();
                let said = json!({"id": "u1", "type": "user", "content": "a lantern"});
                let mut head = json!({"sessionId": ID, "projectHash": hash, "directories": folders, "note": "cedar"});
                let text = if *end == "json" {
                    head["messages"] = json!([said]);
                    head.to_string()
                } else {
                    lines(&[head, said])
                };
                home.write(&format!(".{tool}/tmp/{project}/chats/session-2030-01-02T10-00-11111111.{end}"), text);
                files.iter().for_each(|(path, text)| drop(home.write(path, text.as_str())));
                let is_shown = |rules: &str, more: &[&str]| {
                    let file = home.write("list.toml", rules).display().to_string();
                    let (found, warnings) = answer(&home, &[&["--exclude-file", file.as_str()], more].concat());
                    assert_eq!(warnings, "[]");
                    found.len() == 1
                };
                for (rules, more, want) in [
                    ("folders = [\"/w/shut\"]\n", &[][..], is_known),
                    (RULES, &["--only-under", "/"], is_known),
                    ("[[terms]]\nwords = [\"lantern\"]\nexcept_folders = [\"/w/open\"]\n", &[], is_known),
                    ("[[terms]]\nwords = [\"lantern\"]\nfolders = [\"/w/shut\"]\n", &[], is_known),
                    ("[[terms]]\nwords = [\"cedar\"]\nexcept_folders = [\"/w/open\"]\n", &[], is_known),
                    (RULES, &[], true),
                ] {
                    if is_shown(rules, more) != want {
                        wrong.push(format!("{tool} {project} {hash} {folders} {end}, {more:?} {rules}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join(""));

    // Strict mode wants each folder to be there. The first hash is SHA-256 of `/`.
    for (hash, want) in [("8a5edab282632443219e051e4ade2d1d5bbc671c781051bf1437897cbdfea0f1", 1), (SHUT, 0)] {
        let home = Home::new();
        home.config("[sources.t3code]\nenabled = false\n");
        let head = json!({"sessionId": ID, "projectHash": hash, "directories": ["/"]});
        let said = json!({"id": "u1", "type": "user", "content": "a lantern"});
        home.write(".gemini/tmp/g/chats/session-2030-01-02T10-00-11111111.jsonl", lines(&[head, said]));
        assert_eq!(answer(&home, &["--strict"]).0.len(), want, "{hash}");
    }
}

/// What the three kinds of rules about folders do with the only conversation. `/` is the one
/// folder that each of them allows.
fn shown_in_root(home: &Home) -> [bool; 4] {
    home.config("[sources.t3code]\nenabled = false\n");
    let shut = home.write("shut.toml", "folders = [\"/w/shut\"]\n").display().to_string();
    let words = home.write("words.toml", RULES).display().to_string();
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "subagents": true}}).to_string();
    [&["--exclude-file", &shut][..], &["--only-under", "/"], &["--strict"], &["--exclude-file", &words]].map(|args| {
        let (v, _) = home.serve(args, ask.as_bytes());
        let is_shown = v["search"]["conversations"].as_array().unwrap().len() == 1;
        // Without a list, an answer with nothing left says so.
        let none_left = "no conversation to show: there is none here, or the options leave all of them out";
        let says_so = !is_shown && args[0] == "--only-under";
        let want = if says_so { json!([{"source": "serve", "message": none_left, "count": 1}]) } else { json!([]) };
        assert_eq!(v["search"]["searched"]["warnings"], want, "{args:?}: {v:#}");
        is_shown
    })
}

/// The list of typed messages and a saved chat have no folder of their own. Only the name of
/// the project tells it, and a hash there can be of another folder than the lists say.
#[test]
fn the_other_files_of_a_project_with_an_unknown_hash_have_an_unknown_folder() {
    // SHA-256 of `/` and `/w/shut`.
    const ROOT: &str = "8a5edab282632443219e051e4ade2d1d5bbc671c781051bf1437897cbdfea0f1";
    const SHUT: &str = "438605c040090f27bfd9a07dbe1ec7030cb2bc37a8cfab6b09e0ad571d608b55";
    let typed = json!([{"sessionId": ID, "messageId": 0, "type": "user", "message": "a lantern", "timestamp": "2030-01-02T10:00:01Z"}]);
    let turns = json!([{"role": "user", "parts": [{"text": "a lantern"}]}]);
    let mut wrong = Vec::new();
    for tool in ["gemini", "qwen"] {
        for (file, text) in [
            ("logs.json", typed.to_string()),
            ("checkpoint-pond.json", turns.to_string()),
            ("checkpoint-pond.json", json!({"history": turns}).to_string()),
        ] {
            for end in ["", ".gz"] {
                for in_list in [false, true] {
                    for (project, is_known) in [(SHUT, false), (ROOT, true), ("g", true)] {
                        let home = Home::new();
                        let text = if end.is_empty() { text.clone().into_bytes() } else { gzip(text.as_bytes()) };
                        home.write(&format!(".{tool}/tmp/{project}/{file}{end}"), text);
                        if in_list {
                            home.write(
                                &format!(".{tool}/projects.json"),
                                json!({"projects": {"/": project}}).to_string(),
                            );
                        } else {
                            home.write(&format!(".{tool}/tmp/{project}/.project_root"), "/");
                        }
                        let got = shown_in_root(&home);
                        if got != [is_known, is_known, is_known, true] {
                            wrong.push(format!("{tool} {file}{end}, in the list {in_list}, {project}: {got:?}"));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join("\n"));
}

/// Kimi CLI names the folder of a project by a hash and keeps the further folders of a session
/// in another file. Those do not tell where the session ran.
#[test]
fn a_further_folder_of_kimi_does_not_make_an_unknown_hash_known() {
    // MD5 of `/` and `/w/shut`.
    const ROOT: &str = "6666cd76f96956469e7be39d750cc7d9";
    const SHUT: &str = "55c78fd42c1740b0b527e48d06cdae0e";
    let context = json!({"role": "user", "content": "a lantern"});
    let wire =
        json!({"timestamp": 1893578400, "message": {"type": "TurnBegin", "payload": {"user_input": "a lantern"}}});
    let mut wrong = Vec::new();
    for (file, said) in [
        ("context", &context),
        ("wire", &wire),
        ("context_sub_1", &context),
        ("subagents/a1/context", &context),
        ("subagents/a1/wire", &wire),
    ] {
        for end in ["", ".gz"] {
            for (start, project, is_known) in
                [("", SHUT, false), ("box_", SHUT, false), ("", ROOT, true), ("box_", ROOT, true)]
            {
                let home = Home::new();
                let pack = |v: &Value| {
                    let text = format!("{v}\n").into_bytes();
                    if end.is_empty() { text } else { gzip(&text) }
                };
                let session = format!(".kimi/sessions/{start}{project}/s1");
                if !matches!(file, "context" | "wire") {
                    // Strict mode wants the session of a subagent to be there.
                    home.write(&format!("{session}/context.jsonl"), "{\"role\":\"user\",\"content\":\"a pond\"}\n");
                }
                home.write(&format!("{session}/{file}.jsonl{end}"), pack(said));
                home.write(&format!("{session}/state.json{end}"), pack(&json!({"additional_dirs": ["/"]})));
                home.write(".kimi/kimi.json", json!({"work_dirs": [{"path": "/", "kaos": "local"}]}).to_string());
                let got = shown_in_root(&home);
                if got != [is_known, is_known, is_known, true] {
                    wrong.push(format!("{file}{end}, {start}{project}: {got:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join("\n"));
    // An imported session has no project at all.
    let home = Home::new();
    home.write(".kimi/imported_sessions/s1/context.jsonl", format!("{context}\n"));
    home.write(".kimi/imported_sessions/s1/state.json", json!({"additional_dirs": ["/"]}).to_string());
    assert_eq!(shown_in_root(&home), [false, false, false, true]);
}

/// Qwen Code writes `-` for each sign of a path that is no letter or digit, so two projects
/// can share one folder. An old session has only the hash of its folder, and any of the
/// sessions there can tell which folder that is.
#[test]
fn a_folder_of_qwen_that_two_projects_share_names_both() {
    let (open, shut) = ("/w/公开花园小", "/w/秘密花园小");
    // SHA-256 of the second one.
    let hash = "2b666830fccfd82231c4ce57e68191161b43604a5811bebc1c4a8043929ab0fe";
    let ids: Vec<String> = (2..=4).map(|n| format!("{n}{}", &ID[1..])).collect();
    let session = |id: &str, folder: &str| {
        let message = json!({"role": "user", "parts": [{"text": "a cart"}]});
        lines(&[
            json!({"uuid": "a", "sessionId": id, "timestamp": "2030-01-02T10:00:00Z", "type": "user", "cwd": folder, "message": message}),
        ])
    };
    let old = json!({"sessionId": ID, "projectHash": hash, "messages": [
        {"id": "m1", "type": "user", "timestamp": "2030-01-02T10:00:00Z", "content": "a lantern"}]});
    let mut wrong = Vec::new();
    // Every pair of names, because the disk gives them in any order.
    for (a, b) in ids.iter().flat_map(|a| ids.iter().map(move |b| (a, b))).filter(|(a, b)| a != b) {
        for (first, second) in [("chats", "chats"), ("chats", "chats/archive")] {
            for end in ["", ".gz"] {
                let home = Home::new();
                let folder = ".qwen/projects/-w------";
                home.write(&format!("{folder}/{first}/{a}.jsonl{end}"), pack(end, &session(a, open)));
                home.write(&format!(".qwen/tmp/{hash}/chats/session-2030-01-02T10-00-11111111.json"), old.to_string());
                let is_shown = |rules: &str| {
                    let file = home.write("list.toml", rules).display().to_string();
                    answer(&home, &["--exclude-file", &file]).0.len() == 1
                };
                let word = "[[terms]]\nwords = [\"秘密花园小\"]\n";
                assert!(is_shown(word), "control: no session names the folder");
                home.write(&format!("{folder}/{second}/{b}.jsonl"), session(b, shut));
                for (rules, good) in [
                    (word, false),
                    ("folders = [\"/w/秘密花园小\"]\n", false),
                    ("folders = [\"/w/公开花园小\"]\n", true),
                    ("[[terms]]\nwords = [\"公开花园小\"]\n", true),
                ] {
                    if is_shown(rules) != good {
                        wrong.push(format!("{a} {b} {second} {end:?} {rules}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), wrong.join(""));

    // A session that does not tell its folder can be the one with the name.
    let home = Home::new();
    home.write(&format!(".qwen/tmp/{hash}/chats/session-2030-01-02T10-00-11111111.json"), old.to_string());
    let good = session(&ids[0], open);
    home.write(&format!(".qwen/projects/-w------/chats/{}.jsonl", ids[0]), &*good);
    let file = home.write("list.toml", "[[terms]]\nwords = [\"秘密花园小\"]\n").display().to_string();
    let count = || answer(&home, &["--exclude-file", &file]).0.len();
    assert_eq!(count(), 1, "control: every session tells its folder");
    for text in ["", "\n", "{}\n", &format!("{{\"cwd\":\n{good}")] {
        home.write(&format!(".qwen/projects/-w------/chats/{}.jsonl", ids[1]), text);
        assert_eq!(count(), 0, "{text:?}");
    }
}

fn crush(home: &Home, place: &str) {
    rusqlite::Connection::open(home.write(&format!("{place}/crush.db"), ""))
        .unwrap()
        .execute_batch(
            "create table sessions(id text, parent_session_id text, title text, summary_message_id text);
             create table messages(id text, session_id text, role text, parts text, created_at integer);
             insert into sessions values('s1', null, 'Cart', null);
             insert into messages values('m1', 's1', 'user',
               '[{\"type\": \"text\", \"data\": {\"text\": \"a lantern\"}}]', 1893578400);",
        )
        .unwrap();
}

/// The store comes from the config, and the list of projects cannot tell whose it is. Then a
/// rule cannot know its folder, and the conversation is hidden.
#[test]
fn a_list_of_crush_that_cannot_tell_the_project_hides() {
    let good = |data: &str| json!({"path": "/w/other", "data_dir": data});
    for place in ["data", "shop/.crush"] {
        for end in ["", ".gz"] {
            for harm in ["cut", "mode", "no path", "odd path", "no folder", "none", "elsewhere"] {
                let home = Home::new();
                crush(&home, place);
                let data = home.path(place).display().to_string();
                home.config(&format!("[sources.crush]\ndefault_roots = false\nroots = [\"{data}\"]\n"));
                let other = match harm {
                    "no path" => json!({"data_dir": data}),
                    "odd path" => json!({"path": 7, "data_dir": data}),
                    "no folder" => json!({"path": "/w/other"}),
                    // It has nothing to do with this folder.
                    "elsewhere" => json!({"path": 7, "data_dir": "/elsewhere"}),
                    _ => good("/elsewhere"),
                };
                let list = pack(end, &json!({"projects": [good(&data), other]}).to_string());
                let at = format!(".local/share/crush/projects.json{end}");
                let file = home.write(&at, if harm == "cut" { &list[..list.len() / 2] } else { &list });
                if harm == "mode" {
                    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o000)).unwrap();
                }
                let rules = home.write("list.toml", RULES).display().to_string();
                let found = answer(&home, &["--exclude-file", &rules]).0;
                let is_shown = matches!(harm, "none" | "elsewhere");
                assert_eq!(found.len(), usize::from(is_shown), "{place} {end:?} {harm}: {found:?}");
                assert!(answer(&home, &[]).0.contains("crush:s1"), "{place} {end:?} {harm}");
            }
        }
    }
}

/// One project, written with and without a slash at the end, is one project.
#[test]
fn a_slash_at_the_end_makes_no_second_project_of_crush() {
    let home = Home::new();
    crush(&home, "data");
    let data = home.path("data").display().to_string();
    let list = |path: &str, data: &str| json!({"projects": [{"path": path, "data_dir": data}]}).to_string();
    home.write(".local/share/crush/projects.json", list("/w/shop/", &data));
    home.write(".local/share/crush/projects.json.gz", gzip(list("/w/shop", &format!("{data}/")).as_bytes()));
    let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
    let (v, _) = home.serve(&[], ask.as_bytes());
    assert_eq!(v["search"]["conversations"][0]["folder"], "/w/shop", "{v:#}");
    for (rules, count) in [("folders = [\"/w/shop\"]\n", 0), ("folders = [\"/w/other\"]\n", 1)] {
        let file = home.write("list.toml", rules).display().to_string();
        assert_eq!(answer(&home, &["--exclude-file", &file]).0.len(), count, "{rules}");
    }
}

/// A word is allowed in some folders. That holds only when every project of the data folder
/// is one of them.
#[test]
fn a_word_is_allowed_only_when_every_project_of_crush_is() {
    for (place, is_own) in [("data", false), ("shop/.crush", true)] {
        let home = Home::new();
        let db = home.path(place).join("crush.db");
        crush(&home, place);
        rusqlite::Connection::open(db).unwrap().execute("update sessions set title = 'Juniper Bay'", []).unwrap();
        let data = home.path(place).display().to_string();
        let shop = home.path("shop").display().to_string();
        // The folder above `.crush` is a project as well, and the list gives it to another one.
        let (first, all) = if is_own { (shop.as_str(), vec!["/w/b"]) } else { ("/w/a", vec!["/w/a", "/w/b"]) };
        let all: Vec<Value> = all.iter().map(|p| json!({"path": p, "data_dir": data})).collect();
        home.write(".local/share/crush/projects.json", json!({ "projects": all }).to_string());
        for (except, is_shown) in
            [(vec![], false), (vec![first], false), (vec!["/w/b"], false), (vec![first, "/w/b"], true)]
        {
            let rules = format!("[[terms]]\nwords = [\"Juniper Bay\"]\nexcept_folders = {except:?}\n");
            let file = home.write("list.toml", rules).display().to_string();
            let found = answer(&home, &["--exclude-file", &file]).0;
            assert_eq!(found.contains("crush:s1"), is_shown, "{place} {except:?}");
        }
    }
}

/// A root in the config can have two slashes, start with a pattern, or be one of two
/// links to one folder, each with a pattern of its own.
#[test]
fn unusual_roots_are_searched() {
    let home = Home::new();
    let talk = |id: &str| {
        lines(&[
            json!({"type": "session", "version": 3, "id": id, "cwd": "/w/shop"}),
            json!({"type": "message", "id": "a", "timestamp": "2030-01-02T10:00:00Z", "message": {"role": "user", "content": "a lantern"}}),
        ])
    };
    home.write("chat-one/foo.jsonl", talk("foo"));
    home.write("chat-one/bar.jsonl", talk("bar"));
    symlink(home.path("chat-one"), home.path("a")).unwrap();
    symlink(home.path("chat-one"), home.path("b")).unwrap();
    let mut wrong = vec![];
    for (roots, files) in [
        ("\"~//chat-one\"", ""),
        ("\"~///chat-*\"", ""),
        ("\"chat-*\"", ""),
        ("\"./chat-*\"", ""),
        ("\"~/a\", \"~/b\"", ""),
        ("\"~\"", "files = [\"a/foo.jsonl\", \"b/bar.jsonl\"]"),
    ] {
        home.config(&format!("[sources.pi]\ndefault_roots = false\nroots = [{roots}]\n{files}\n"));
        let run = home.run(&["--json", "lantern"]);
        let v: Value = serde_json::from_str(&run.out).unwrap_or_else(|_| panic!("{run:?}"));
        let mut found: Vec<&str> =
            v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect();
        found.sort();
        if found != ["pi:bar", "pi:foo"] {
            wrong.push(format!("{roots} {files}: {found:?} {}", run.err));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The name of a Pi file can have another id than the session in it.
#[test]
fn pi_shows_a_session_by_the_id_in_its_file() {
    let home = Home::new();
    let talk = lines(&[
        json!({"type": "session", "version": 3, "id": "inside", "cwd": "/w/shop"}),
        json!({"type": "message", "id": "a", "timestamp": "2030-01-02T10:00:00Z", "message": {"role": "user", "content": "a lantern"}}),
    ]);
    home.write(".pi/agent/sessions/--w-shop--/2030-01-02T10-00-00-000Z_outside.jsonl", talk);
    assert!(home.run(&["lantern"]).out.contains("pi:inside"));
    let run = home.run(&["show", "pi:inside"]);
    assert!(run.code == 0 && run.out.contains("a lantern"), "{run:?}");
    assert_ne!(home.run(&["show", "pi:outside"]).code, 0);
}

/// `show` looks into the files of Pi whose names have another id. That is a short look, and
/// it ends with the time limit.
#[test]
fn a_look_into_the_files_of_pi_has_an_end() {
    const FOLDER: &str = ".pi/agent/sessions/--w-shop--";
    let home = Home::new();
    let show = |id: &str| home.run(&["--set", "search.timeout_seconds=1", "show", id]);
    // Nobody can know from the start of this file which session it has.
    let talk = lines(&[
        json!({"type": "session", "version": 3, "id": "inside", "cwd": "/w/shop"}),
        json!({"type": "message", "id": "a", "timestamp": "2030-01-02T10:00:00Z", "message": {"role": "user", "content": "a lantern"}}),
    ]);
    home.write(&format!("{FOLDER}/2030-01-02T10-00-00-000Z_blank.jsonl"), "\n".repeat(3 << 20) + &talk);
    let run = home.run(&["show", "pi:inside"]);
    assert!(run.code == 0 && run.out.contains("a lantern"), "{run:?}");
    // One line without an end. The files take no room on the disk.
    for n in 0..3 {
        let path = home.write(&format!("{FOLDER}/2030-01-02T10-00-0{n}-000Z_long{n}.jsonl"), "");
        std::fs::File::options().write(true).open(path).unwrap().set_len(1 << 36).unwrap();
    }
    let start = std::time::Instant::now();
    let run = show("pi:nobody");
    assert!(run.err.contains("the time limit passed"), "{run:?}");
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

/// Aider writes no JSON, so what looks like half an emoji there is what somebody typed.
#[test]
fn an_escape_in_the_history_of_aider_stays() {
    let home = Home::new();
    home.write(
        "w/.aider.chat.history.md",
        "\n# aider chat started at 2030-01-02 10:00:00\n\n#### a lantern \\ud83d here  \n",
    );
    home.config("[sources.aider]\nroots = [\"~/w\"]\n");
    let run = home.run(&["lantern"]);
    assert!(run.out.contains("lantern \\ud83d here"), "{run:?}");
}

/// Nobody writes into a pipe with the name of a list, so to open it would take forever.
#[test]
fn a_pipe_with_the_name_of_a_list_does_not_block() {
    let home = Home::new();
    let talk = lines(&[
        json!({"type": "session_meta", "payload": {"id": ID, "cwd": "/w/shop"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "a lantern"}]}}),
    ]);
    home.write(&format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{ID}.jsonl"), talk);
    home.claude("s1", "/w/shop", &["a lantern"]);
    let pipe = home.path(".codex/session_index.jsonl");
    assert!(std::process::Command::new("mkfifo").arg(pipe).status().unwrap().success());
    let start = std::time::Instant::now();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_threadgrep"))
        .arg("lantern")
        .env_clear()
        .env("HOME", home.path(""))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed().as_secs() > 20 {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(status.and_then(|s| s.code()), Some(0));
}

/// Goose has the time of a message in milliseconds, and its ids can be in another order.
#[test]
fn messages_of_goose_in_one_second_keep_their_order() {
    let home = Home::new();
    let sql = "create table sessions(id text primary key, name text, description text, working_dir text);
        create table messages(id integer primary key, session_id text, role text, content_json text, created_timestamp integer);
        insert into sessions values('s1', 'Cart', '', '/w/shop');
        insert into messages values(1, 's1', 'user', '[{\"type\":\"text\",\"text\":\"second lantern\"}]', 1893578400900);
        insert into messages values(2, 's1', 'user', '[{\"type\":\"text\",\"text\":\"first lantern\"}]', 1893578400100);";
    rusqlite::Connection::open(home.write(".local/share/goose/sessions/sessions.db", ""))
        .unwrap()
        .execute_batch(sql)
        .unwrap();
    let run = home.run(&["show", "goose:s1"]);
    let at = |text: &str| run.out.find(text).unwrap_or_else(|| panic!("{run:?}"));
    assert!(at("first lantern") < at("second lantern"), "{run:?}");
}

/// A pipe in place of `.git/config` or `.git` must not hang `serve`; it hides
/// that conversation while keeping normal files and links to normal files working.
#[test]
fn a_pipe_in_place_of_git_config_hides_without_blocking() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let home = Home::new();
    let piped_cfg = home.path("repos/piped-cfg");
    let piped_git = home.path("repos/piped-git");
    let plain = home.path("repos/plain");
    let linked = home.path("repos/linked");
    let linked_hidden = home.path("repos/linked-hidden");
    let target_clean = home.write("targets/clean.cfg", "[remote \"origin\"]\n\turl = git@example.com:open/app.git\n");
    let target_hidden =
        home.write("targets/hidden.cfg", "[remote \"origin\"]\n\turl = git@example.com:secret/juniper-bay.git\n");

    std::fs::create_dir_all(piped_cfg.join(".git")).unwrap();
    assert!(Command::new("mkfifo").arg(piped_cfg.join(".git/config")).status().unwrap().success());
    std::fs::create_dir_all(&piped_git).unwrap();
    assert!(Command::new("mkfifo").arg(piped_git.join(".git")).status().unwrap().success());
    home.write("repos/plain/.git/config", "[remote \"origin\"]\n\turl = git@example.com:open/app.git\n");
    std::fs::create_dir_all(linked.join(".git")).unwrap();
    std::os::unix::fs::symlink(&target_clean, linked.join(".git/config")).unwrap();
    std::fs::create_dir_all(linked_hidden.join(".git")).unwrap();
    std::os::unix::fs::symlink(&target_hidden, linked_hidden.join(".git/config")).unwrap();

    home.claude("s-piped-cfg", &piped_cfg.display().to_string(), &["a lantern"]);
    home.claude("s-piped-git", &piped_git.display().to_string(), &["a lantern"]);
    home.claude("s-plain", &plain.display().to_string(), &["a lantern"]);
    home.claude("s-linked", &linked.display().to_string(), &["a lantern"]);
    home.claude("s-linked-hidden", &linked_hidden.display().to_string(), &["a lantern"]);

    let req = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 20}}).to_string();

    let run_with_rules = |name: &str, rules_text: &str| -> Vec<String> {
        let rules = home.write(name, rules_text);
        let start = std::time::Instant::now();
        let mut child = home
            .serve_command(&["--exclude-file", &rules.display().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(req.as_bytes()).unwrap();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if start.elapsed().as_secs() >= 8 {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(status.and_then(|s| s.code()), Some(0), "{name}: serve hung or failed");
        let mut out = String::new();
        std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut out).unwrap();
        let val: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        let mut refs: Vec<String> = val["search"]["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["ref"].as_str().unwrap().to_owned())
            .collect();
        refs.sort();
        refs
    };

    let by_folder = run_with_rules("folder-rules.toml", "folders = [\"secret/juniper-bay\"]\n");
    assert_eq!(by_folder, ["claude:s-linked", "claude:s-plain"], "folder rule: {by_folder:?}");

    let by_word = run_with_rules("word-rules.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    assert_eq!(by_word, ["claude:s-linked", "claude:s-plain"], "word rule: {by_word:?}");
}

/// A worktree is a part of its repository, so a rule about the repository hides what lies in
/// the worktree (`roots`) or was started there (`folders`). When its `.git` file does not
/// tell the repository, both must hide it too.
#[test]
fn a_worktree_with_a_broken_git_file_is_in_an_unknown_place() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let close = |home: &Home, mode: u32| {
        std::fs::set_permissions(home.path("hidden"), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let make = |kind: &str| {
        let home = Home::new();
        let repo = home.path("hidden/repo").display().to_string();
        home.write("hidden/repo/.git/config", "[core]\n");
        home.write("hidden/repo/.git/worktrees/tree/commondir", "../..\n");
        let good = format!("gitdir: {repo}/.git/worktrees/tree\n");
        let git = home.write("tree/.git", &good);
        let instead = |text: &[u8]| std::fs::write(&git, text).unwrap();
        let link = |to: &std::path::Path| {
            std::fs::remove_file(&git).unwrap();
            symlink(to, &git).unwrap();
        };
        match kind {
            "good" => {}
            "good, relative" => instead(b"gitdir: ../hidden/repo/.git/worktrees/tree\n"),
            "good, by a link" => link(&home.write("real", &good)),
            "good, large" => instead((good + &"\n".repeat(9000)).as_bytes()),
            "good, repository gone" => std::fs::remove_dir_all(home.path("hidden/repo")).unwrap(),
            "good, folder of the repository gone" => std::fs::remove_dir_all(home.path("hidden")).unwrap(),
            "good, repository moved" => std::fs::rename(home.path("hidden/repo"), home.path("moved")).unwrap(),
            "repository behind a closed folder" => close(&home, 0o000),
            "repository behind a broken link" => {
                std::fs::remove_dir_all(home.path("hidden")).unwrap();
                symlink(home.path("nowhere"), home.path("hidden")).unwrap();
            }
            "empty" => instead(b""),
            "empty, by a link" => link(&home.write("real", "")),
            "too large" => instead((good + &"\n".repeat(1 << 20)).as_bytes()),
            "no gitdir line" => instead(b"something\n"),
            "no text" => instead(&[b"\xff\xfe", good.as_bytes()].concat()),
            "no text in the path" => {
                let at = good.find("repo").unwrap();
                instead(&[&good.as_bytes()[..at], b"\xff", &good.as_bytes()[at + 1..]].concat());
            }
            "no right" => std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o000)).unwrap(),
            "pipe" => {
                std::fs::remove_file(&git).unwrap();
                assert!(std::process::Command::new("mkfifo").arg(&git).status().unwrap().success());
            }
            "socket" => {
                // The name of a socket must be short, and `/tmp` can be another disk.
                std::fs::remove_file(&git).unwrap();
                let short = tempfile::tempdir_in("/tmp").unwrap();
                symlink(home.path("tree"), short.path().join("t")).unwrap();
                std::os::unix::net::UnixListener::bind(short.path().join("t/.git")).unwrap();
            }
            "device" => link("/dev/null".as_ref()),
            "endless device" => link("/dev/zero".as_ref()),
            "link to itself" => link(&git),
            "link to nothing" => link(&home.path("nowhere")),
            "missing" => std::fs::remove_file(&git).unwrap(),
            "submodule" => {
                home.write("hidden/repo/.git/modules/tree/config", "[core]\n");
                instead(format!("gitdir: {repo}/.git/modules/tree\n").as_bytes());
            }
            "own repository" => {
                std::fs::remove_file(&git).unwrap();
                home.write("tree/.git/config", "[core]\n");
            }
            other => panic!("{other}"),
        }
        // `in` lies in the worktree, `from` was started there, and `beside` has nothing to do with it.
        let elsewhere = home.path("plain").display().to_string();
        home.claude("beside", &elsewhere, &["a lantern"]);
        home.claude("from", &home.path("tree/x").display().to_string(), &["a lantern"]);
        let from = home.claude("in", &elsewhere, &["a lantern"]);
        let to = home.path("tree/claude/projects/p/in.jsonl");
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::rename(from, to).unwrap();
        let roots = [".claude", "tree/claude"].map(|p| home.path(p).display().to_string());
        home.config(&format!("[sources.t3code]\nenabled = false\n[sources.claude]\nroots = {roots:?}\n"));
        home
    };
    let shown = |kind: &str, rule: &str, folder: &str| {
        let home = make(kind);
        let hidden = home.path(folder).display().to_string();
        let list = home.write("list.toml", format!("{rule} = [{hidden:?}]\n")).display().to_string();
        let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
        let (v, _) = home.serve(&["--exclude-file", &list], ask.as_bytes());
        if kind == "repository behind a closed folder" {
            close(&home, 0o700);
        }
        let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{kind}, {rule}: {v:#}"));
        let mut all: Vec<_> = all.iter().map(|c| c["ref"].as_str().unwrap()["claude:".len()..].to_owned()).collect();
        all.sort();
        all.join(" ")
    };
    let mut wrong = Vec::new();
    let known = [
        "good",
        "good, relative",
        "good, by a link",
        "good, large",
        "good, repository gone",
        "good, folder of the repository gone",
        "good, repository moved",
    ];
    let broken = [
        "empty",
        "empty, by a link",
        "too large",
        "no gitdir line",
        "no text",
        "no text in the path",
        "no right",
        "pipe",
        "socket",
        "device",
        "endless device",
        "link to itself",
        "repository behind a closed folder",
        "repository behind a broken link",
    ];
    let none = ["link to nothing", "missing", "submodule", "own repository"];
    let all = "beside from in";
    for (kinds, folder, by_root, by_folder) in [
        (&known[..], "hidden", "beside from", "beside in"),
        (&broken[..], "hidden", "beside from", "beside in"),
        (&none[..], "hidden", all, all),
        // A rule about another folder hides nothing here, also when the repository is gone.
        (&known[..], "another", all, all),
        (&none[..], "another", all, all),
    ] {
        for kind in kinds {
            for (rule, wanted) in [("roots", by_root), ("folders", by_folder)] {
                let got = shown(kind, rule, folder);
                if got != wanted {
                    wrong.push(format!("{kind}, {rule} about {folder}: {got}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
