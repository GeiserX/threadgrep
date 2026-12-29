//! One conversation can be there several times: in two folders of its tool, or in an archive too.
//! With a rule about folders, origins or logins, it is shown only when every copy passes.

mod common;

use common::Home;
use serde_json::{Value, json};

const ID: &str = "00000001-aaaa-4bbb-8ccc-000000000001";
const FREE: &str = "00000002-aaaa-4bbb-8ccc-000000000002";
const LISTS: [Option<&str>; 3] = [None, Some("zzzz"), Some("Juniper Bay")];

/// What is wrong with a copy.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Bad {
    Folder,
    Origin,
    Login,
    NoLogin,
}
const BAD: [Bad; 4] = [Bad::Folder, Bad::Origin, Bad::Login, Bad::NoLogin];

impl Bad {
    fn rules(self) -> &'static str {
        match self {
            Bad::Folder => "--only-under @open",
            Bad::Origin => "--no-subagents",
            Bad::Login | Bad::NoLogin => "--only-login me --login-of @logins",
        }
    }
}

/// Where two copies of one conversation can lie.
const PLACES: [(&str, [&str; 2]); 6] = [
    ("claude", [".claude/projects/p/ID.jsonl", ".claude/projects/q/ID.jsonl"]),
    ("claude", [".claude/projects/p/ID.jsonl", "archive/projects/p/ID.jsonl"]),
    ("claude", ["archive/projects/p/ID.jsonl", "archive/projects/q/ID.jsonl"]),
    ("codex", [".codex/sessions/2030/01/02/rollout-ID.jsonl", ".codex/archived_sessions/rollout-ID.jsonl"]),
    ("codex", [".codex/sessions/2030/01/02/rollout-ID.jsonl", "other/sessions/2030/01/02/rollout-ID.jsonl"]),
    ("qwen", [".qwen/projects/p/chats/ID.jsonl", ".qwen/projects/q/chats/ID.jsonl"]),
];

struct Store {
    home: Home,
    logins: std::cell::RefCell<String>,
}

fn store() -> Store {
    let home = Home::new();
    for folder in ["open", "shut", "archive", "other/sessions"] {
        std::fs::create_dir_all(home.path(folder)).unwrap();
    }
    home.config(
        "[[archives]]\npath = \"~/archive\"\nsource = \"claude\"\n[sources.codex]\nroots = [\"~/.codex\", \"~/other\"]\n",
    );
    home.write("logins", "");
    Store { home, logins: Default::default() }
}

impl Store {
    fn text(&self, tool: &str, id: &str, said: &str, bad: Option<Bad>) -> String {
        let folder = self.home.path(if bad == Some(Bad::Folder) { "shut" } else { "open" });
        let is_agent = bad == Some(Bad::Origin);
        let time = "2030-01-02T10:00:00.000Z";
        let mut lines = vec![];
        match tool {
            "codex" => {
                let source = json!({"subagent": {"thread_spawn": {"parent_thread_id": FREE, "depth": 1}}});
                let source = if is_agent { source } else { json!("cli") };
                lines.push(json!({"type": "session_meta", "timestamp": time,
                    "payload": {"id": id, "cwd": folder, "source": source}}));
                let content = json!([{"type": "input_text", "text": said}]);
                lines.push(json!({"type": "response_item", "timestamp": time,
                    "payload": {"type": "message", "role": "user", "content": content}}));
            }
            "qwen" => lines.push(json!({"type": "user", "cwd": folder, "sessionId": id, "timestamp": time,
                "uuid": "u", "message": {"role": "user", "parts": [{"text": said}]}})),
            _ => {
                let mut line = json!({"type": "user", "cwd": folder, "sessionId": id, "timestamp": time,
                    "message": {"role": "user", "content": said}});
                if is_agent {
                    line["entrypoint"] = json!("sdk-cli");
                }
                lines.push(line);
            }
        }
        lines.into_iter().map(|l| format!("{l}\n")).collect()
    }

    fn put(&self, tool: &str, place: &str, id: &str, said: &str, bad: Option<Bad>) {
        let place = place.replace("ID", id);
        // A matching list hides the copy for its word and not for the rule.
        let said = if bad.is_some() { format!("{said} in Juniper Bay") } else { said.into() };
        self.home.write(&place, self.text(tool, id, &said, bad));
        if bad != Some(Bad::NoLogin) {
            let login = if bad == Some(Bad::Login) { "other" } else { "me" };
            self.logins.borrow_mut().push_str(&format!("~/{place} {login}\n"));
        }
        self.home.write("logins", self.logins.borrow().as_str());
    }

    fn ask(&self, rules: &str, list: Option<&str>, mut request: Value) -> Value {
        let mut rules: Vec<String> = rules
            .split_whitespace()
            .map(|r| r.strip_prefix('@').map_or(r.to_owned(), |path| self.home.path(path).display().to_string()))
            .collect();
        if let Some(word) = list {
            let file = self.home.write("list.toml", format!("[[terms]]\nwords = [\"{word}\"]\n"));
            rules.extend(["--exclude-file".into(), file.display().to_string()]);
        }
        let rules: Vec<&str> = rules.iter().map(String::as_str).collect();
        request["version"] = json!(1);
        let answer = self.home.serve(&rules, request.to_string().as_bytes()).0.to_string();
        // Two homes have different paths.
        serde_json::from_str(&answer.replace(self.home.path("").to_str().unwrap(), "~/")).unwrap()
    }

    /// Whether a search and `show` give this conversation.
    fn shown(&self, rules: &str, list: Option<&str>, name: &str, more: Value) -> (bool, bool) {
        let mut request = json!({"queries": ["lantern"], "subagents": true});
        request.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let found = self.ask(rules, list, json!({"search": request}));
        let show = self.ask(rules, list, json!({"show": {"ref": name}}));
        assert!(show["show"].is_object() || show["error"]["code"] == "not_found", "{show}");
        let is_found = match found["search"]["conversations"].as_array() {
            Some(all) => all.iter().any(|c| c["ref"] == name),
            None => {
                assert_eq!(found["error"]["code"], "nothing_to_search", "{found}");
                false
            }
        };
        (is_found, show["show"].is_object())
    }
}

/// A database of T3 Code in this folder, with one thread that has a message or none.
fn threads(s: &Store, at: &str, folder: &str, has_message: bool) -> std::path::PathBuf {
    let file = s.home.write(&format!("{at}/userdata/statev2.sqlite"), "");
    let p = "orchestration_v2_projection_";
    let message = format!("insert into {p}messages values('m1', 't1', 'user', '2030', '{{\"text\": \"a lantern\"}}');");
    let sql = format!(
        "create table projection_projects(project_id text primary key, workspace_root text);
         create table {p}threads(thread_id text primary key, project_id text, title text, archived_at text,
           deleted_at text, payload_json text);
         create table {p}messages(message_id text primary key, thread_id text, role text, created_at text,
           payload_json text);
         create table {p}provider_threads(thread_id text, driver text, payload_json text);
         insert into projection_projects values('p', '{}');
         insert into {p}threads values('t1', 'p', 'cart', null, null, '{{}}'); {}",
        s.home.path(folder).display(),
        if has_message { &message } else { "" }
    );
    rusqlite::Connection::open(&file).unwrap().execute_batch(&sql).unwrap();
    file
}

/// Every place, order, rule and kind of list.
#[test]
fn every_copy_must_pass_each_rule() {
    let mut wrong = vec![];
    for (tool, places) in PLACES {
        for bad in BAD {
            if tool == "qwen" && bad == Bad::Origin {
                continue; // It does not record this.
            }
            for which in [None, Some(0), Some(1)] {
                let s = store();
                for (i, place) in places.iter().enumerate() {
                    s.put(tool, place, ID, "a lantern", (which == Some(i)).then_some(bad));
                }
                for list in LISTS {
                    let name = format!("{tool}:{ID}");
                    let got = s.shown(bad.rules(), list, &name, json!({"subagents": bad != Bad::Origin}));
                    if got != (which.is_none(), which.is_none()) {
                        wrong.push(format!("{places:?}, {bad:?}, bad copy {which:?}, list {list:?}: {got:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Neither the request nor a flag takes away a copy that does not pass. Being archived alone
/// hides nothing.
#[test]
fn a_copy_that_is_left_out_still_counts() {
    let mut wrong = vec![];
    let live = PLACES[1].1[0];
    let kept = PLACES[1].1[1];
    for bad in BAD {
        for (flags, more) in [
            ("", json!({})),
            ("", json!({"archived": "exclude"})),
            ("", json!({"sources": ["claude"], "archived": "exclude"})),
            ("--no-archive", json!({})),
            ("--no-archive --only-source claude", json!({})),
        ] {
            for is_bad in [false, true] {
                let s = store();
                s.put("claude", live, ID, "a lantern", None);
                s.put("claude", kept, ID, "a lantern", is_bad.then_some(bad));
                for list in [None, Some("zzzz")] {
                    let rules = format!("{} {flags}", bad.rules());
                    let got = s.shown(&rules, list, &format!("claude:{ID}"), more.clone());
                    if got != (!is_bad, !is_bad) {
                        wrong.push(format!("{rules}, {more}, {list:?}, a bad copy: {is_bad}: {got:?}"));
                    }
                }
            }
        }
        // The other way round, only the archive is searched.
        let s = store();
        s.put("claude", live, ID, "a lantern", Some(bad));
        s.put("claude", kept, ID, "a lantern", None);
        if s.shown(bad.rules(), None, &format!("claude:{ID}"), json!({"archived": "only"})) != (false, false) {
            wrong.push(format!("{bad:?}, only the archive"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A request without subagents leaves out a copy that says it is one. It still counts, for
/// its folder too.
#[test]
fn a_copy_that_is_a_subagent_still_counts() {
    let s = store();
    let places = PLACES[4].1;
    s.put("codex", places[0], ID, "a lantern", None);
    let text = s.text("codex", ID, "a lantern", Some(Bad::Origin)).replace("/open\"", "/shut\"");
    s.home.write(&places[1].replace("ID", ID), text);
    let name = format!("codex:{ID}");
    for rules in ["--only-under @open", "--no-subagents"] {
        assert_eq!(s.shown(rules, None, &name, json!({"subagents": false})), (false, false), "{rules}");
    }
}

/// Only the text of a database tells which conversations it has. So a copy in a second one
/// counts too, and so does one that a request without subagents leaves out.
#[test]
fn a_copy_in_another_database_counts() {
    for (parent, folder, rules) in [
        (None, "shut", "--only-under @open"),
        (Some("p"), "shut", "--only-under @open"),
        (Some("p"), "open", "--no-subagents"),
    ] {
        for is_bad in [false, true] {
            let s = store();
            s.home.config("[sources.opencode]\nroots = [\"~/one\", \"~/two\"]\n");
            for (at, parent, folder) in [("one", None, "open"), ("two", parent, folder)] {
                let (parent, folder) = if is_bad { (parent, folder) } else { (None, "open") };
                let db = rusqlite::Connection::open(s.home.write(&format!("{at}/opencode.db"), "")).unwrap();
                db.execute_batch(
                    "create table session(id text primary key, project_id text, parent_id text, directory text, title text,
                       time_created integer, time_updated integer, time_archived integer);
                     create table message(id text primary key, session_id text, time_created integer,
                       time_updated integer, data text);
                     create table part(id text primary key, message_id text, session_id text, time_created integer,
                       time_updated integer, data text);
                     insert into message values('m1', 's1', 1893456000000, 1893456000000, '{\"role\": \"user\"}');
                     insert into part values('p1', 'm1', 's1', 1893456000000, 1893456000000,
                       '{\"type\": \"text\", \"text\": \"a lantern\"}');",
                )
                .unwrap();
                let sql =
                    "insert into session values('s1', 'global', ?1, ?2, 'cart', 1893456000000, 1893456000000, null)";
                db.execute(sql, (parent, s.home.path(folder).to_str())).unwrap();
            }
            let got = s.shown(rules, None, "opencode:s1", json!({"subagents": false}));
            assert_eq!(got, (!is_bad, !is_bad), "{parent:?}, {folder}, {rules}");
        }
    }
}

/// A subagent that the caller did not ask for is read only for its copies. Its damage would
/// tell that it is there. Damage in a conversation that the caller asked for is told.
#[test]
fn a_damaged_subagent_that_nobody_asked_for_is_not_told() {
    let other = FREE.replace("002", "003");
    for tool in ["qwen", "opencode"] {
        for (rules, subagents) in [("--only-under @open", false), ("--no-subagents", false), ("--no-subagents", true)] {
            let ask = |agent: Option<bool>, is_whole: bool| {
                let s = store();
                if tool == "qwen" {
                    let end = |is_whole| if is_whole { "" } else { "{\"cut\n" };
                    let text = s.text(tool, FREE, "a lantern", None);
                    s.home.write(&format!(".qwen/projects/p/chats/{FREE}.jsonl"), format!("{text}{}", end(is_whole)));
                    if let Some(is_whole) = agent {
                        let text = s.text(tool, &other, "a kettle", None) + end(is_whole);
                        s.home.write(&format!(".qwen/projects/p/subagents/{other}/agent-1.jsonl"), text);
                    }
                } else {
                    let folder = s.home.path("open").display().to_string();
                    let db = rusqlite::Connection::open(s.home.write(".local/share/opencode/opencode.db", "")).unwrap();
                    db.execute_batch(
                        "create table session(id text primary key, parent_id text, directory text, title text,
                           time_updated integer, time_archived integer);
                         create table message(id text primary key, session_id text, time_created integer, data text);
                         create table part(id text primary key, message_id text, session_id text, data text);",
                    )
                    .unwrap();
                    let all = [("one", None, Some(is_whole)), ("two", Some("none"), agent)];
                    for (id, parent, is_whole) in all {
                        let Some(is_whole) = is_whole else { continue };
                        db.execute("insert into session values(?1, ?2, ?3, 'cart', 1, null)", (id, parent, &folder))
                            .unwrap();
                        let role = "{\"role\": \"user\"}";
                        let said = "{\"type\": \"text\", \"text\": \"a lantern\"}";
                        db.execute("insert into message values(?1 || '-m', ?1, 1, ?2)", (id, role)).unwrap();
                        db.execute("insert into part values(?1 || '-p', ?1 || '-m', ?1, ?2)", (id, said)).unwrap();
                        if !is_whole {
                            db.execute("insert into message values(?1 || '-n', ?1, 2, '{bad')", [id]).unwrap();
                        }
                    }
                }
                s.ask(rules, None, json!({"search": {"queries": ["lantern"], "subagents": subagents}}))
            };
            let what = format!("{tool}, {rules}, {subagents}");
            let none = ask(None, true);
            assert_eq!(none["search"]["conversations"].as_array().unwrap().len(), 1, "{what}: {none}");
            for is_whole in [true, false] {
                assert_eq!(ask(Some(is_whole), true), none, "{what}, whole: {is_whole}");
            }
            let told = ask(None, false);
            let all = told["search"]["searched"]["warnings"].as_array().unwrap();
            assert!(all.iter().any(|w| w["source"] == tool), "{what}: {told}");
            assert_eq!(ask(Some(false), false), told, "{what}");
        }
    }
}

/// A copy in the database of a source of the user that has a row for it and no text.
#[test]
fn a_copy_without_any_text_in_a_database_hides() {
    for has_text in [true, false] {
        let s = store();
        s.home.config(
            "[custom.mine]\nroots = [\"~/one\", \"~/two\"]\nkind = \"sqlite\"\nfiles = [\"*.db\"]\n\
             query = \"select id, role, text, folder from talk\"\n",
        );
        for at in ["one", "two"] {
            let db = rusqlite::Connection::open(s.home.write(&format!("{at}/talk.db"), "")).unwrap();
            db.execute_batch("create table talk(id text, role text, text text, folder text)").unwrap();
            let said = (has_text || at == "one").then_some("a lantern");
            let folder = s.home.path("open");
            db.execute("insert into talk values('m1', 'user', ?1, ?2)", (said, folder.to_str())).unwrap();
        }
        for rules in ["--only-under @open", "--no-subagents"] {
            let got = s.shown(rules, None, "mine:m1", json!({}));
            assert_eq!(got, (has_text, has_text), "{rules}");
        }
    }
}

/// An older state in another pack is a copy too.
#[test]
fn an_older_packed_copy_counts() {
    for older in ["good", "bad", "damaged"] {
        let s = store();
        s.home.config("[[archives]]\npath = \"~/archive\"\nsource = \"claude\"\nfiles = [\"**/{name}.*.tar.gz\"]\n");
        let name = format!("{ID}.jsonl");
        for (at, is_bad) in [(1, older == "bad"), (2, false)] {
            let text = s.text("claude", ID, "a lantern", is_bad.then_some(Bad::Folder));
            let text = if at == 1 && older == "damaged" { "{\"type\n".into() } else { text };
            s.home.write(&format!("archive/{ID}.{at}.tar.gz"), common::pack(&[(&name, &text, 10 * at)]));
        }
        for (rules, list, is_shown) in [
            ("--only-under @open", None, older == "good"),
            ("--only-under @open", Some("zzzz"), older == "good"),
            // A list alone does not ask for the folder. The damage can have a word of it.
            ("", Some("zzzz"), older != "damaged"),
        ] {
            let got = s.shown(rules, list, &format!("claude:{ID}"), json!({}));
            assert_eq!(got, (is_shown, is_shown), "{older}, {rules}, {list:?}");
        }
    }
}

/// What the config leaves out is not known.
#[test]
fn a_folder_that_the_config_does_not_name_does_not_count() {
    let s = store();
    s.put("claude", PLACES[1].1[0], ID, "a lantern", None);
    s.put("claude", PLACES[1].1[1], ID, "a lantern", Some(Bad::Folder));
    let name = format!("claude:{ID}");
    assert_eq!(s.shown("--only-under @open", None, &name, json!({})), (false, false));
    s.home.config("");
    assert_eq!(s.shown("--only-under @open", None, &name, json!({})), (true, true));
}

/// A copy that nobody can read hides, and the answer never tells what it would have
/// said. The caller hears nothing of damage that only the look at left out copies meets.
#[test]
#[cfg(unix)]
fn a_copy_that_cannot_be_read_hides_without_a_word() {
    use std::os::unix::fs::PermissionsExt;
    type Break = (&'static str, fn(&std::path::Path));
    let breaks: [Break; 4] = [
        ("damaged", |p| std::fs::write(p, "{\"type\n").unwrap()),
        ("no permission", |p| std::fs::set_permissions(p, PermissionsExt::from_mode(0o000)).unwrap()),
        ("a dead link", |p| {
            std::fs::remove_file(p).unwrap();
            std::os::unix::fs::symlink("/nowhere/at/all", p).unwrap();
        }),
        ("a pipe", |p| {
            std::fs::remove_file(p).unwrap();
            assert!(std::process::Command::new("mkfifo").arg(p).status().unwrap().success());
        }),
    ];
    for (what, broken) in breaks {
        for (places, flags) in [(PLACES[0].1, ""), (PLACES[1].1, ""), (PLACES[1].1, "--no-archive")] {
            for bad in [Bad::Folder, Bad::Origin] {
                let rules = format!("{} {flags}", bad.rules());
                let make = |other: Option<Option<Bad>>| {
                    let s = store();
                    s.put("claude", places[0], FREE, "a lantern for all", None);
                    if let Some(bad) = other {
                        s.put("claude", places[0], ID, "a lantern apart", None);
                        s.put("claude", places[1], ID, "a lantern apart", bad);
                        broken(&s.home.path(&places[1].replace("ID", ID)));
                    }
                    s
                };
                let (good, wrong, none) = (make(Some(None)), make(Some(Some(bad))), make(None));
                let mut asks: Vec<Value> = ["lantern", "apart", "nothing"]
                    .map(|word| json!({"search": {"queries": [word], "subagents": true}}))
                    .into();
                asks.push(json!({"show": {"ref": format!("claude:{ID}")}}));
                let mut told = vec![];
                for ask in asks {
                    let got = good.ask(&rules, None, ask.clone());
                    let why = format!("{what}, {places:?}, {rules}, {ask}");
                    assert_eq!(got, wrong.ask(&rules, None, ask.clone()), "{why}");
                    assert!(!got.to_string().contains(ID), "{why}: {got}");
                    if ask["search"].is_object() {
                        told.push(got["search"]["searched"]["warnings"].to_string());
                    }
                    if flags == "--no-archive" {
                        assert_eq!(got, none.ask(&rules, None, ask), "{why}");
                    }
                }
                told.dedup();
                assert_eq!(told.len(), 1, "{what}, {rules}: {told:?}");
                let said = good.home.json(&["sources"])["warnings"].to_string();
                assert!(said.contains(ID), "{what}, {rules}: the owner is not told: {said}");
            }
        }
    }
}

/// A subagent is no copy of the conversation that started it. When nobody can read it, a list
/// hides both, and a rule about copies hides only the subagent.
#[test]
#[cfg(unix)]
fn a_subagent_that_cannot_be_read_hides_nothing_else() {
    use std::os::unix::fs::PermissionsExt;
    let time = "2030-01-02T10:00:00.000Z";
    let kimi = json!({"role": "user", "content": "a lantern"}).to_string() + "\n";
    // The conversation, its subagent and the folder that only has the subagent.
    let places = [
        ("claude", ".claude/projects/p/ID.jsonl", ".claude/projects/p/ID/subagents/agent-1.jsonl"),
        ("qwen", ".qwen/projects/p/chats/ID.jsonl", ".qwen/projects/p/subagents/ID/agent-1.jsonl"),
        ("kimi", ".kimi/sessions/h/ID/context.jsonl", ".kimi/sessions/h/ID/subagents/a1/context.jsonl"),
    ];
    let mut wrong = vec![];
    for (tool, own, agent) in places {
        for what in ["a damaged line", "only damage", "no permission", "a folder without permission", "a dead link"] {
            let s = store();
            let at = |place: &str| place.replace("ID", ID);
            let text = if tool == "kimi" { kimi.clone() } else { s.text(tool, ID, "a lantern", None) };
            s.home.write(&at(own), &text);
            let agent = s.home.write(&at(agent), format!("{text}{{\"time\": \"{time}\n"));
            let mode = |path: &std::path::Path, mode| {
                std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
            };
            match what {
                "only damage" => std::fs::write(&agent, "{\"type\n").unwrap(),
                "no permission" => mode(&agent, 0o000),
                "a folder without permission" => mode(agent.parent().unwrap(), 0o000),
                "a dead link" => {
                    std::fs::remove_file(&agent).unwrap();
                    std::os::unix::fs::symlink("/nowhere/at/all", &agent).unwrap();
                }
                _ => {}
            }
            let name = format!("{tool}:{ID}");
            // Kimi has only a hash of the folder.
            for rules in ["--no-subagents", "--only-under @open"].into_iter().take(if tool == "kimi" { 1 } else { 2 }) {
                for more in [json!({}), json!({"subagents": false})] {
                    let got = s.shown(rules, None, &name, more.clone());
                    if got != (true, true) {
                        wrong.push(format!("{tool}, {what}, {rules}, {more}: {got:?}"));
                    }
                }
                if what.ends_with("line") || what == "only damage" {
                    let got = s.shown(rules, Some("zzzz"), &name, json!({}));
                    assert_eq!(got, (false, false), "{tool}, {what}, {rules}, with a list");
                }
            }
            mode(agent.parent().unwrap(), 0o755);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A copy is judged as if it was the only one. A damaged line hides only when the copy alone
/// would be hidden for it.
#[test]
fn a_copy_with_a_damaged_line_is_judged_as_the_only_one() {
    let whole = |s: &Store| s.text("claude", ID, "a lantern", None);
    // The line that has the folder, and one that can have a word of the list.
    let no_folder = |s: &Store| {
        let mut line: Value = serde_json::from_str(&whole(s)).unwrap();
        line.as_object_mut().unwrap().remove("cwd");
        format!("{{\"cwd\": \"/w\n{line}\n")
    };
    let a_word = |s: &Store| format!("{}{{\"type\": \"user\", \"message\": \"Juni\n", whole(s));
    type Text<'a> = &'a dyn Fn(&Store) -> String;
    let cases: [(&str, Text, &str, Option<&str>, bool); 8] = [
        ("no folder", &no_folder, "--only-under @open", None, false),
        ("no folder", &no_folder, "--only-under @open", Some("zzzz"), false),
        ("no folder", &no_folder, "--no-subagents", None, true),
        ("a word", &a_word, "--only-under @open", None, true),
        ("a word", &a_word, "--no-subagents", None, true),
        ("a word", &a_word, "--only-under @open", Some("Juniper Bay"), false),
        ("a word", &a_word, "", Some("Juniper Bay"), false),
        ("a word", &a_word, "--only-login me --login-of @logins", None, false),
    ];
    for (what, text, rules, list, is_shown) in cases {
        for has_other in [false, true] {
            for places in [PLACES[0].1, PLACES[1].1] {
                let s = store();
                s.put("claude", places[1], ID, "a lantern", None);
                s.home.write(&places[1].replace("ID", ID), text(&s));
                if has_other {
                    s.put("claude", places[0], ID, "a lantern", None);
                }
                let got = s.shown(rules, list, &format!("claude:{ID}"), json!({}));
                assert_eq!(
                    got,
                    (is_shown, is_shown),
                    "{what}, {rules}, {list:?}, {places:?}, another copy: {has_other}"
                );
            }
        }
    }
}

/// The same for a copy whose folder, title or place in the archive another database knows,
/// when nobody can read that one.
#[test]
fn a_copy_that_nobody_can_be_sure_of_hides() {
    for rules in ["--only-under @open", "--no-subagents"] {
        for is_broken in [false, true] {
            let s = store();
            s.home.config("[sources.zed]\nroots = [\"~/one\", \"~/two\"]\n");
            for at in ["one", "two"] {
                let db = rusqlite::Connection::open(s.home.write(&format!("{at}/threads/threads.db"), "")).unwrap();
                db.execute_batch(
                    "create table threads(id text primary key, summary text not null, updated_at text not null,
                       data_type text not null, data blob not null, parent_id text, folder_paths text,
                       folder_paths_order text)",
                )
                .unwrap();
                let said = json!([{"User": {"id": "u1", "content": [{"Text": "a lantern"}]}}]);
                let thread = json!({"title": "cart", "messages": said, "updated_at": "2030-01-02T10:00:00Z",
                    "version": "0.3.0"});
                let sql =
                    "insert into threads values('z1', 'cart', '2030-01-02T10:00:00+00:00', 'json', ?1, null, ?2, '0')";
                db.execute(sql, (thread.to_string(), s.home.path("open").to_str())).unwrap();
            }
            if is_broken {
                std::fs::create_dir_all(s.home.path("two/db/0-stable/db.sqlite")).unwrap();
            }
            let got = s.shown(rules, None, "zed:z1", json!({}));
            assert_eq!(got, (!is_broken, !is_broken), "{rules}");
        }
    }
}

/// A Codex file can have another id inside than in its name. Then it can be a copy of either one, and
/// nobody knows which, so both are hidden.
#[test]
fn a_codex_file_with_two_ids_is_a_copy_of_both() {
    let other = FREE.replace("002", "003");
    let name = |id: &str| format!("codex:{id}");
    for rules in ["--only-under @open", "--no-subagents", "--no-archive", ""] {
        for list in [None, Some("zzzz")] {
            for has_two in [false, true] {
                let s = store();
                for id in [ID, &other, FREE] {
                    s.put("codex", PLACES[4].1[0], id, "a lantern", None);
                }
                // Its name is that of one conversation, and its first record that of another.
                let inside = if has_two { ID } else { &other };
                let place = PLACES[4].1[1].replace("ID", &other);
                s.home.write(&place, s.text("codex", inside, "a lantern", None));
                let judges_copies = ["--only-under @open", "--no-subagents"].contains(&rules) || list.is_some();
                let is_shown = !(has_two && judges_copies);
                let got = [ID, &other, FREE].map(|id| s.shown(rules, list, &name(id), json!({})));
                let want = [is_shown, is_shown, true].map(|shown| (shown, shown));
                assert_eq!(got, want, "{rules}, {list:?}, two ids: {has_two}");
            }
        }
    }
}

/// The same when the search leaves such a file out, for its place or because a link says that the
/// name of the file is a subagent. A file that nobody can read tells no second id, and hides nothing.
#[test]
fn a_codex_file_with_two_ids_counts_when_it_is_left_out() {
    let other = FREE.replace("002", "003");
    let mut wrong = vec![];
    let rules = ["--only-under @open", "--no-subagents", "--only-under @open --no-archive"];
    for (rules, more) in rules.into_iter().flat_map(|r| [(r, json!({})), (r, json!({"archived": "exclude"}))]) {
        for what in ["two ids", "one id", "damaged", "a link"] {
            let s = store();
            s.home.config("[[archives]]\npath = \"~/archive\"\nsource = \"codex\"\n");
            let place = |id: &str| PLACES[4].1[0].replace("ID", id);
            for id in [ID, FREE] {
                s.put("codex", PLACES[4].1[0], id, "a lantern", None);
            }
            s.put("claude", PLACES[0].1[0], ID, "a lantern", None);
            let text = match what {
                "one id" => s.text("codex", &other, "a lantern", None),
                "damaged" => "{\"type\n".into(),
                _ => s.text("codex", ID, "a lantern", None),
            };
            let mut more = more.clone();
            if what == "a link" {
                s.home.write(&place(&other), text);
                let link = format!("{{\"nativeThreadRef\": {{\"nativeId\": \"{other}\"}}}}");
                let sql = "update orchestration_v2_projection_provider_threads set driver = 'codex', payload_json = ?1";
                common::whole_t3(&s.home, "subagent").execute(sql, [link]).unwrap();
                more["subagents"] = json!(false);
            } else {
                s.home.write(&format!("archive/rollout-{other}.jsonl"), text);
            }
            let is_shown = !["two ids", "a link"].contains(&what);
            for (name, is_shown) in
                [(format!("codex:{ID}"), is_shown), (format!("codex:{FREE}"), true), (format!("claude:{ID}"), true)]
            {
                let got = s.shown(rules, None, &name, more.clone());
                if got != (is_shown, is_shown) {
                    wrong.push(format!("{rules}, {more}, {what}, {name}: {got:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// An answer is the same with the hidden conversation and without it, unless the owner
/// switched on `totals`.
#[test]
fn no_count_tells_of_a_conversation_that_a_copy_hides() {
    let flags = [(PLACES[0].1, ""), (PLACES[1].1, ""), (PLACES[1].1, "--no-archive"), (PLACES[2].1, "")];
    for (places, flags) in flags {
        for bad in BAD {
            let make = |has_hidden: bool| {
                let s = store();
                for (i, said) in ["a lantern", "a lantern and a kettle", "a kettle", "bread"].iter().enumerate() {
                    s.put("claude", PLACES[0].1[0], &FREE.replace("002", &format!("10{i}")), said, None);
                }
                if has_hidden {
                    s.put("claude", places[0], ID, "a lantern apart", None);
                    s.put("claude", places[1], ID, "a lantern apart", Some(bad));
                }
                s
            };
            let (with, without) = (make(true), make(false));
            for list in [None, Some("zzzz")] {
                for ask in [
                    json!({"queries": ["lantern"]}),
                    json!({"queries": ["lantern"], "limit": 1}),
                    json!({"queries": ["lantern", "kettle"], "limit": 100, "subagents": true}),
                    json!({"queries": ["apart"]}),
                    json!({"queries": ["lantern"], "archived": "exclude"}),
                    json!({"queries": ["lantern"], "totals": true}),
                ] {
                    let rules = format!("{} {flags}", bad.rules());
                    let ask = json!({"search": ask});
                    let got = with.ask(&rules, list, ask.clone());
                    assert_eq!(got, without.ask(&rules, list, ask.clone()), "{places:?}, {rules}, {list:?}, {ask}");
                }
            }
        }
    }
    // The owner alone switches the numbers on. They do not follow the question.
    let s = store();
    s.home.config("[serve]\ntotals = true\n");
    s.put("claude", PLACES[0].1[0], FREE, "a lantern", None);
    let numbers = |word: &str| {
        let found = s.ask("--only-under @open", None, json!({"search": {"queries": [word]}}));
        let all = &found["search"]["searched"];
        (all["outside_folder"].clone(), all["conversations"].clone())
    };
    assert_eq!(numbers("lantern"), (json!(0), json!(1)));
    s.put("claude", PLACES[0].1[0], ID, "a lantern apart", None);
    s.put("claude", PLACES[0].1[1], ID, "a lantern apart", Some(Bad::Folder));
    for word in ["lantern", "apart", "nothing"] {
        assert_eq!(numbers(word), (json!(1), json!(1)), "{word}");
    }
}

/// A tool whose conversations are all hidden is like one that is not there. The owner can
/// switch on the numbers.
#[test]
fn a_tool_with_only_hidden_conversations_is_not_named() {
    for (rules, bad) in [("--only-under @open", Bad::Folder), ("--no-subagents", Bad::Origin)] {
        for has_other in [true, false] {
            let make = |has_hidden: bool| {
                let s = store();
                s.home.config("");
                if has_other {
                    s.put("codex", PLACES[3].1[0], FREE, "a lantern", None);
                }
                if has_hidden {
                    s.put("claude", PLACES[0].1[0], ID, "a lantern", None);
                    s.put("claude", PLACES[0].1[1], ID, "a lantern", Some(bad));
                }
                s
            };
            let (with, without) = (make(true), make(false));
            for sources in [json!([]), json!(["claude"]), json!(["claude", "codex"])] {
                let ask = json!({"search": {"queries": ["lantern"], "subagents": true, "sources": sources}});
                let got = with.ask(rules, None, ask.clone());
                assert_eq!(got, without.ask(rules, None, ask), "{rules}, {sources}, another tool: {has_other}");
                let named = json!(if has_other && sources != json!(["claude"]) { &["codex"][..] } else { &[] });
                let all = got["search"]["searched"]["sources"].as_array().unwrap();
                assert_eq!(json!(all.iter().map(|s| &s["source"]).collect::<Vec<_>>()), named, "{got}");
            }
            with.home.config("[serve]\ntotals = true\n");
            let got = with.ask(rules, None, json!({"search": {"queries": ["lantern"], "subagents": true}}));
            let all = got["search"]["searched"]["sources"].as_array().unwrap();
            assert!(all.iter().any(|s| s["source"] == "claude" && s["conversations"] == 0), "{got}");
        }
    }
}

/// A wrong path must not leave a person without a clue, and the clue must not tell which case it is.
#[test]
#[cfg(unix)]
fn an_empty_answer_says_the_same_for_no_store_and_all_hidden() {
    use std::os::unix::fs::PermissionsExt;
    const CLUE: &str = "no conversation to show: there is none here, or the options leave all of them out";
    // The rules, and how the conversation is stored that they hide.
    let cases = [
        ("--only-under @open", Some(Bad::Folder), PLACES[0].1[0]),
        ("--no-subagents", Some(Bad::Origin), PLACES[0].1[0]),
        ("--no-archive", None, "attic/ID.jsonl"),
    ];
    for (rules, bad, place) in cases {
        let make = |has_hidden: bool, has_free: bool| {
            let s = store();
            s.home.config("[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n");
            if has_hidden {
                s.put("claude", place, ID, "a lantern", bad);
            }
            if has_free {
                s.put("codex", PLACES[3].1[0], FREE, "a lantern", None);
            }
            s
        };
        let (hidden, none) = (make(true, false), make(false, false));
        let all = hidden.ask("", None, json!({"search": {"queries": ["lantern"], "subagents": true}}));
        assert_eq!(all["search"]["conversations"].as_array().unwrap().len(), 1, "{rules}: {all}");
        for sources in [json!([]), json!(["claude"])] {
            let ask = json!({"search": {"queries": ["lantern"], "subagents": true, "sources": sources}});
            let got = hidden.ask(rules, None, ask.clone());
            assert_eq!(got.to_string(), none.ask(rules, None, ask.clone()).to_string(), "{rules}");
            let clue = json!({"source": "serve", "message": CLUE, "count": 1});
            let warnings = got["search"]["searched"]["warnings"].as_array().unwrap();
            assert_eq!(warnings.iter().filter(|w| **w == clue).count(), 1, "{rules}: {got}");
            // With a list, `serve` does not say whether anything is left.
            for s in [&hidden, &none] {
                let got = s.ask(rules, Some("juniper"), ask.clone());
                assert!(!got.to_string().contains(CLUE), "{rules}: {got}");
            }
        }
        // A search without a match is another thing.
        let ask = json!({"search": {"queries": ["zeppelin"], "subagents": true}});
        assert!(!make(true, true).ask(rules, None, ask).to_string().contains(CLUE), "{rules}");

        // What the person sees who asks this computer from another one.
        let seen = |s: &Store, more: &[&str]| {
            let me = Home::new();
            let rules = rules.replace('@', &format!("{}/", s.home.path("").display()));
            let (program, home) = (env!("CARGO_BIN_EXE_threadgrep"), s.home.path("").display().to_string());
            let ssh = me.write("ssh", format!("#!/bin/sh\nexec '{program}' serve --home '{home}' {rules}\n"));
            std::fs::set_permissions(&ssh, PermissionsExt::from_mode(0o755)).unwrap();
            me.config(&format!("[ssh]\nprogram = {:?}\n[[hosts]]\nname = \"desktop\"\n", ssh.to_str().unwrap()));
            let run = me.run(&[&["lantern", "--host", "desktop", "--subagents"], more].concat());
            (run.code, run.out, run.err)
        };
        for more in [&[][..], &["--json"]] {
            let got = seen(&hidden, more);
            assert_eq!(got, seen(&none, more), "{rules}");
            assert_eq!(got.1.matches(CLUE).count(), 1, "{rules}: {got:?}");
        }
    }
}

/// When nobody can read a database of T3 Code, what it can be about is hidden and not counted.
#[test]
#[cfg(unix)]
fn a_database_that_cannot_be_read_changes_no_count() {
    use std::os::unix::fs::PermissionsExt;
    for rules in ["--only-under @open", "--no-subagents"] {
        for hidden in ["claude", "t3code"] {
            let make = |has_hidden: bool| {
                let s = store();
                s.home.config("[sources.t3code]\nroots = [\"~/one\", \"~/two\"]\n");
                for at in ["one", "two"] {
                    let file = threads(&s, at, "open", has_hidden && hidden == "t3code");
                    if at == "two" {
                        std::fs::set_permissions(file, PermissionsExt::from_mode(0o000)).unwrap();
                    }
                }
                s.put("claude", PLACES[0].1[0], FREE, "a lantern", None);
                if has_hidden && hidden == "claude" {
                    s.put("claude", PLACES[0].1[0], ID, "a lantern", None);
                }
                s
            };
            let ask = json!({"search": {"queries": ["lantern"], "subagents": true}});
            let got = make(true).ask(rules, None, ask.clone());
            assert_eq!(got["search"]["conversations"], json!([]), "{got}");
            assert_eq!(got, make(false).ask(rules, None, ask), "{rules}, {hidden}");
        }
    }
}

/// A copy with nothing but the output of a tool can be read, so its folder is judged.
#[test]
fn a_copy_with_only_hidden_text_is_judged() {
    for (folder, list) in [("open", None), ("shut", None), ("open", Some("zzzz")), ("shut", Some("zzzz"))] {
        let s = store();
        s.put("claude", PLACES[0].1[0], ID, "a lantern", None);
        let content = json!([{"type": "tool_result", "tool_use_id": "t1", "content": "a kettle"}]);
        let line = json!({"type": "user", "cwd": s.home.path(folder), "sessionId": ID, "message": {"role": "user", "content": content}});
        s.home.write(&PLACES[0].1[1].replace("ID", ID), format!("{line}\n"));
        let got = s.shown("--only-under @open", list, &format!("claude:{ID}"), json!({}));
        assert_eq!(got, (folder == "open", folder == "open"), "{folder}, {list:?}");
    }
}

/// The memory of the check does not make a copy without a message a good one.
#[test]
fn a_copy_without_a_message_hides_with_a_memory_too() {
    let s = store();
    s.home.config("[serve]\ncache = \"~/memory\"\n");
    s.put("claude", PLACES[0].1[0], ID, "a lantern", None);
    s.put("claude", PLACES[0].1[0], FREE, "a lantern", None);
    s.home.write(&PLACES[0].1[1].replace("ID", ID), "{\"type\":\"mode\"}\n");
    // What changed a moment ago is not remembered.
    std::thread::sleep(std::time::Duration::from_millis(2100));
    for _ in 0..3 {
        // With a date, the memory alone tells that the request leaves out the copy.
        for (word, since) in [("lantern", json!(null)), ("nothing", json!(null)), ("lantern", json!(1))] {
            let ask = json!({"search": {"queries": [word], "since": since}});
            let got = s.ask("--no-subagents", Some("zzzz"), ask);
            let all = got["search"]["conversations"].as_array().unwrap();
            assert_eq!(all.len(), usize::from(word == "lantern"), "{got}");
            assert!(!got.to_string().contains(ID), "{got}");
        }
    }
    assert!(s.home.path("memory").read_dir().unwrap().next().is_some(), "the control: there is a memory");
}

/// The limits that the docs name. A thread without messages has a row that passes the rules, and
/// nobody knows what is in a folder of a project.
#[test]
#[cfg(unix)]
fn what_nobody_can_know_hides_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &std::path::Path, mode| std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
    for list in [None, Some("zzzz")] {
        let s = store();
        s.put("claude", PLACES[0].1[0], ID, "a lantern", None);
        s.put("claude", PLACES[0].1[1], ID, "a lantern", Some(Bad::Folder));
        let folder = s.home.path(".claude/projects/q");
        for (bits, is_shown) in [(0o755, false), (0o000, true)] {
            mode(&folder, bits);
            let got = s.shown("--only-under @open", list, &format!("claude:{ID}"), json!({}));
            assert_eq!(got, (is_shown, is_shown), "{bits:o}, {list:?}");
        }
        mode(&folder, 0o755);
        for (at, is_shown) in [("open", true), ("shut", false)] {
            let s = store();
            s.home.config("[sources.t3code]\nroots = [\"~/one\", \"~/two\"]\n");
            threads(&s, "one", "open", true);
            threads(&s, "two", at, false);
            let got = s.shown("--only-under @open", list, "t3code:t1", json!({}));
            assert_eq!(got, (is_shown, is_shown), "{at}, {list:?}");
        }
    }
}

/// Without a rule about a copy, both are searched as before.
#[test]
fn a_copy_changes_nothing_without_a_rule_about_it() {
    for rules in ["", "--no-archive", "--no-hidden"] {
        let s = store();
        s.put("claude", PLACES[1].1[0], ID, "a lantern", None);
        s.put("claude", PLACES[1].1[1], ID, "a lantern", Some(Bad::Folder));
        assert_eq!(s.shown(rules, None, &format!("claude:{ID}"), json!({})), (true, true), "{rules}");
    }
}

/// The second copy of a conversation, in the tests below.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Second {
    None,
    Good,
    Bad,
}

/// A second copy hides the conversation only when it is bad, with and without a list.
fn only_a_bad_copy_hides(what: &str, name: &str, rules: &str, put: &dyn Fn(&Store, Second)) {
    for second in [Second::None, Second::Good, Second::Bad] {
        let s = store();
        put(&s, second);
        for list in [None, Some("zzzz")] {
            let got = s.shown(rules, list, name, json!({"subagents": rules != "--no-subagents"}));
            let is_shown = second != Second::Bad;
            assert_eq!(got, (is_shown, is_shown), "{what}, {rules}, {second:?}, {list:?}");
        }
    }
}

/// The folder and the parent of a second copy, for the rule that a bad one breaks.
const ROWS: [(&str, &str, Option<&str>); 2] =
    [("--only-under @open", "shut", None), ("--no-subagents", "open", Some("other"))];

fn row(second: Second, folder: &'static str, parent: Option<&'static str>) -> (&'static str, Option<&'static str>) {
    if second == Second::Bad { (folder, parent) } else { ("open", None) }
}

fn database(s: &Store, at: &str, sql: &str) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(s.home.write(at, "")).unwrap();
    db.execute_batch(sql).unwrap();
    db
}

/// One database of OpenCode can have the tables of both versions.
#[test]
fn a_row_of_version_1_beside_version_2_counts() {
    for (rules, folder, parent) in ROWS {
        for has_message in [true, false] {
            only_a_bad_copy_hides("opencode", "opencode:s1", rules, &|s, second| {
                let columns = "(id text primary key, parent_id text, directory text, title text, time_created integer,
                   time_updated integer, time_archived integer);";
                let db = database(
                    s,
                    ".local/share/opencode/opencode.db",
                    &format!(
                        "create table session_v2{columns} create table session{columns}
                         create table session_message(id text primary key, session_id text, time_created integer,
                           type text, data text);
                         create table message(id text primary key, session_id text, time_created integer, data text);
                         create table part(id text primary key, message_id text, data text);
                         insert into session_message values('m1', 's1', 2, 'user', '{{\"text\": \"a lantern\"}}');"
                    ),
                );
                let open = s.home.path("open");
                db.execute("insert into session_v2 values('s1', null, ?1, 'cart', 2, 2, null)", [open.to_str()])
                    .unwrap();
                if second != Second::None {
                    let (folder, parent) = row(second, folder, parent);
                    let folder = s.home.path(folder);
                    db.execute(
                        "insert into session values('s1', ?1, ?2, 'cart', 1, 1, null)",
                        (parent, folder.to_str()),
                    )
                    .unwrap();
                    if has_message {
                        db.execute_batch(
                            "insert into message values('m0', 's1', 1, '{\"role\": \"user\"}');
                             insert into part values('p0', 'm0', '{\"type\": \"text\", \"text\": \"a kettle\"}');",
                        )
                        .unwrap();
                    }
                }
            });
        }
    }
}

/// Goose leaves its old file beside the database.
#[test]
fn a_row_of_goose_without_a_message_counts() {
    for (rules, folder, parent) in ROWS {
        // The row alone tells the folder and the origin, so a good one without a message hides nothing.
        for has_message in [true, false] {
            only_a_bad_copy_hides("goose", "goose:g1", rules, &|s, second| {
                let head = json!({"working_dir": s.home.path("open"), "description": "cart"});
                let said =
                    json!({"role": "user", "created": 1893578400, "content": [{"type": "text", "text": "a lantern"}]});
                s.home.write(".local/share/goose/sessions/g1.jsonl", format!("{head}\n{said}\n"));
                let db = database(
                    s,
                    ".local/share/goose/sessions/sessions.db",
                    "create table sessions(id text primary key, name text, description text, working_dir text,
                   session_type text, schedule_id text, archived_at text, parent_session_id text);
                 create table messages(id integer primary key, session_id text, role text, content_json text,
                   created_timestamp integer, metadata_json text);",
                );
                if second != Second::None {
                    let (folder, parent) = row(second, folder, parent);
                    let kind = if parent.is_some() { "sub_agent" } else { "user" };
                    let sql = "insert into sessions values('g1', 'cart', 'cart', ?1, ?2, null, null, null)";
                    db.execute(sql, (s.home.path(folder).to_str(), kind)).unwrap();
                }
                if second == Second::Good && has_message {
                    let said = json!([{"type": "text", "text": "a lantern"}]).to_string();
                    db.execute("insert into messages values(1, 'g1', 'user', ?1, 1893578400, null)", [said]).unwrap();
                }
            });
        }
    }
}

/// Crush has a database in each project.
#[test]
fn a_row_of_crush_without_a_message_counts() {
    for (rules, folder, parent) in ROWS {
        // The row alone tells the folder and the origin, so a good one without a message hides nothing.
        for has_message in [true, false] {
            only_a_bad_copy_hides("crush", "crush:c1", rules, &|s, second| {
                let (folder, parent) = row(second, folder, parent);
                let two = if folder == "open" { "open/two" } else { folder };
                // With a list, a folder in the config that is not there hides everything.
                let two_too = if second == Second::None { String::new() } else { format!(", \"~/{two}/.crush\"") };
                s.home.config(&format!("[sources.crush]\nroots = [\"~/open/.crush\"{two_too}]\n"));
                let put = |folder: &str, parent: Option<&str>, has_message: bool| {
                    let db = database(
                        s,
                        &format!("{folder}/.crush/crush.db"),
                        "create table sessions(id text primary key, parent_session_id text, title text);
                     create table messages(id text primary key, session_id text, role text, parts text,
                       created_at integer);",
                    );
                    db.execute("insert into sessions values('c1', ?1, 'cart')", [parent]).unwrap();
                    if has_message {
                        let said = json!([{"type": "text", "data": {"text": "a lantern"}}]).to_string();
                        db.execute("insert into messages values('m1', 'c1', 'user', ?1, 1893578400)", [said]).unwrap();
                    }
                };
                put("open", None, true);
                if second != Second::None {
                    put(two, parent, second == Second::Good && has_message);
                }
            });
        }
    }
}

/// The tool only marks a thread as deleted. Its row stays, and it can be in another database.
#[test]
fn a_deleted_thread_in_another_database_counts() {
    for (rules, folder, parent) in ROWS {
        for has_message in [true, false] {
            only_a_bad_copy_hides("t3code", "t3code:t1", rules, &|s, second| {
                s.home.config("[sources.t3code]\nroots = [\"~/one\"]\n");
                threads(s, "one", "open", true);
                if second != Second::None {
                    s.home.config("[sources.t3code]\nroots = [\"~/one\", \"~/two\"]\n");
                    let (folder, parent) = row(second, folder, parent);
                    let db = rusqlite::Connection::open(threads(s, "two", folder, has_message)).unwrap();
                    let lineage = json!({"relationshipToParent": "subagent", "parentThreadId": parent});
                    let more = if parent.is_some() { json!({"lineage": lineage}) } else { json!({}) };
                    let sql = "update orchestration_v2_projection_threads set deleted_at = '2030', payload_json = ?1";
                    db.execute(sql, [more.to_string()]).unwrap();
                    // With a list, a parent that is not there is an error.
                    let sql = "insert into orchestration_v2_projection_threads values('other', 'p', 'cart', null, null, '{}')";
                    db.execute_batch(sql).unwrap();
                }
            });
        }
    }
}

/// Gemini CLI and the old Qwen Code have only the start of the id in the name of a file. The id
/// can have a hyphen there, and a disk can change the case or the form of an accent.
#[test]
fn an_unreadable_file_with_the_start_of_the_id_hides() {
    for (id, in_name) in [
        ("abcdef12-3456", "2030-01-02T10-00-abcdef12"),
        ("abc-defg-1234", "2030-01-02T10-00-abc-defg"),
        ("abcdef1-99999", "2030-01-02T10-00-abcdef1-"),
        ("abcdef12-3456", "2030-01-02T10-00-ABCDEF12"),
        ("ABC-defg-1234", "2030-01-02t10-00-abc-DEFG"),
    ] {
        for tool in ["gemini", "qwen"] {
            for (rules, is_pipe) in [("--only-under @open", false), ("--no-subagents", false), ("--no-subagents", true)]
            {
                let (what, name) = (format!("{tool}, {in_name}, pipe: {is_pipe}"), format!("{tool}:{id}"));
                only_a_bad_copy_hides(&what, &name, rules, &|s, second| {
                    s.home.config("[[archives]]\npath = \"~/archive\"\nsource = \"gemini\"\n");
                    let open = s.home.path("open");
                    s.home
                        .write(".gemini/projects.json", json!({"projects": {open.to_str().unwrap(): "p"}}).to_string());
                    let time = "2030-01-02T10:00:00.000Z";
                    let said = json!({"id": "1", "type": "user", "timestamp": time, "content": "a lantern"});
                    let whole = json!({"sessionId": id, "projectHash": "p", "messages": [said]}).to_string();
                    let text = match second {
                        Second::Bad => "",
                        _ => whole.as_str(),
                    };
                    let put = |at: String| {
                        let at = s.home.write(&at, text);
                        // It has no text at all, or nobody can open it.
                        if is_pipe {
                            std::fs::remove_file(&at).unwrap();
                            assert!(std::process::Command::new("mkfifo").arg(&at).status().unwrap().success());
                        }
                    };
                    if tool == "gemini" {
                        s.home
                            .write(&format!(".gemini/tmp/p/chats/session-2030-01-02T10-00-{}.json", &id[..8]), &whole);
                        if second == Second::Bad {
                            put(format!("archive/chats/session-{in_name}.json"));
                        }
                    } else {
                        s.home.write(
                            &format!(".qwen/projects/p/chats/{id}.jsonl"),
                            s.text("qwen", id, "a lantern", None),
                        );
                        if second == Second::Bad {
                            put(format!(".qwen/tmp/p/chats/session-{in_name}.json"));
                        }
                    }
                });
            }
        }
    }
}

/// The folder of one conversation also has its subagents, and these have the name of the folder in
/// their own.
#[test]
#[cfg(unix)]
fn a_closed_folder_of_a_conversation_hides_its_subagents() {
    use std::os::unix::fs::PermissionsExt;
    let set = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for closes in [false, true] {
        for (tool, name) in [
            ("cline", "cline:s1__sub1"),
            ("cline", "cline:S1__sub1"),
            ("cline", "cline:caf\u{e9}__sub1"),
            ("cline", "cline:s10__sub1"),
            ("kimi", "kimi:s1_sub_1"),
        ] {
            let s = store();
            s.home.config(&format!("[[archives]]\npath = \"~/archive\"\nsource = \"{tool}\"\n"));
            let own = name.split(':').nth(1).unwrap().split('_').next().unwrap();
            // A disk can write the same name in another way.
            let closed = if own.starts_with("caf") { "cafe\u{301}" } else { "s1" };
            let folder = if tool == "cline" {
                let said = json!([{"role": "user", "content": [{"type": "text", "text": "a lantern"}]}]).to_string();
                let open = json!({"cwd": s.home.path("open")}).to_string();
                for at in [format!("archive/sessions/{own}"), format!(".cline/data/sessions/{closed}")] {
                    s.home.write(&format!("{at}/{}.json", at.rsplit('/').next().unwrap()), &open);
                    s.home.write(&format!("{at}/sub1.messages.json"), &said);
                }
                s.home.path(&format!(".cline/data/sessions/{closed}/sub1.messages.json"))
            } else {
                let line = json!({"role": "user", "content": "a lantern"}).to_string() + "\n";
                s.home.write(".kimi/kimi.json", r#"{"work_dirs": [{"path": "/usr"}, {"path": "/usr/bin"}]}"#);
                // The MD5 of both paths.
                let [one, two] = ["7d8fdfd7c15a233be456f2a7a7f5337a", "7512824c50c61ea8d89d0f193a4f72d1"];
                s.home.write(&format!(".kimi/sessions/{one}/{own}/context_sub_1.jsonl"), &line);
                s.home.write(&format!(".kimi/sessions/{two}/{own}/context_sub_1.jsonl"), &line)
            };
            let folder = folder.parent().unwrap();
            let is_shown = !closes || own == "s10";
            if closes {
                set(folder, 0);
                if std::fs::read_dir(folder).is_ok() {
                    set(folder, 0o700);
                    return; // The superuser can read everything.
                }
            }
            let rules = if tool == "kimi" { "--only-under /usr" } else { "--only-under @open" };
            let got = s.shown(rules, None, name, json!({}));
            set(folder, 0o700);
            assert_eq!(got, (is_shown, is_shown), "{name}, {closes}");
        }
    }
}

/// A pack also has the subagents of its session. Each is judged for itself, whether the search reads
/// the pack for the session or only as a copy.
#[test]
fn a_subagent_in_a_pack_is_a_copy() {
    let good = |s: &Store| s.text("claude", ID, "a lantern", None);
    let mut wrong = vec![];
    for (what, agent_is_shown) in [("good", true), ("folder", false), ("empty", false), ("cut", false), ("none", true)]
    {
        for (is_packed, is_there) in [(true, true), (true, false), (false, true)] {
            let s = store();
            s.home.config("[[archives]]\npath = \"~/archive\"\nsource = \"claude\"\nfiles = [\"{name}.*.tar.gz\"]\n");
            let agent = match what {
                "folder" => s.text("claude", ID, "a lantern", Some(Bad::Folder)),
                "empty" => String::new(),
                "cut" => good(&s)[..40].into(),
                _ => good(&s),
            };
            let (session, inside) = (format!("{ID}.jsonl"), format!("{ID}/subagents/agent-x.jsonl"));
            let text = good(&s);
            let mut files = vec![];
            files.extend(is_packed.then_some((session.as_str(), text.as_str(), 10)));
            files.extend((what != "none").then_some((inside.as_str(), agent.as_str(), 10)));
            s.home.write(&format!("archive/{ID}.1.tar.gz"), common::pack(&files));
            if is_there {
                s.home.write(&format!(".claude/projects/p/{ID}.jsonl"), &text);
            }
            s.home.write(&format!(".claude/projects/p/{ID}/subagents/agent-x.jsonl"), &text);
            for (rules, is_kept) in [("--only-under @open", true), ("--only-under @open --no-archive", is_there)] {
                for (name, is_shown) in [("agent-x", agent_is_shown), (ID, is_packed && is_kept)] {
                    let got = s.shown(rules, None, &format!("claude:{name}"), json!({}));
                    if got != (is_shown, is_shown) {
                        wrong.push(format!("{rules}, {what}, packed: {is_packed}, there: {is_there}, {name}: {got:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A pack that breaks after its transcript still has a whole copy of the session.
#[test]
fn a_pack_that_breaks_after_the_transcript_is_a_copy() {
    for bad in [None, Some(Bad::Folder)] {
        let s = store();
        s.home.config("[[archives]]\npath = \"~/archive\"\nsource = \"claude\"\nfiles = [\"{name}.*.tar.gz\"]\n");
        let (name, text) = (format!("{ID}.jsonl"), s.text("claude", ID, "a lantern", bad));
        // The transcript twice is an error at the second one.
        let pack = common::pack(&[(&name, &text, 10), (&name, &text, 10)]);
        s.home.write(&format!("archive/{ID}.1.tar.gz"), pack);
        s.home.write(&format!(".claude/projects/p/{ID}.jsonl"), s.text("claude", ID, "a lantern", None));
        let got = s.shown("--only-under @open", None, &format!("claude:{ID}"), json!({}));
        assert_eq!(got, (bad.is_none(), bad.is_none()), "{bad:?}");
    }
}

/// A compressed file of Cline beside the plain one is a copy too, of a session, a subagent or an old
/// task. When nobody can read it, it hides only its own conversation.
#[test]
fn a_compressed_file_of_cline_is_a_copy() {
    let said = json!([{"id": "m1", "role": "user", "content": [{"type": "text", "text": "a lantern"}]}]);
    let session =
        |id: &str, agent: &str| json!({"version": 1, "sessionId": id, "agent": agent, "messages": said}).to_string();
    let task = json!([{"ts": 1893578400000i64, "type": "say", "say": "text", "text": "a lantern"}]).to_string();
    let subagent = json!({"version": 1, "agent": "worker", "messages": said}).to_string();
    let put = |s: &Store, at: &str, text: &str| {
        s.put("claude", PLACES[0].1[0], ID, "a lantern", None);
        let open = s.home.path("open");
        for id in ["s1", "s2"] {
            s.home.write(&format!(".cline/data/sessions/{id}/{id}.json"), json!({"cwd": open}).to_string());
            s.home.write(&format!(".cline/data/sessions/{id}/{id}.messages.json"), session(id, "lead"));
        }
        s.home.write(".cline/data/sessions/s1/sub.messages.json", &subagent);
        s.home.write(".cline/data/tasks/t1/ui_messages.json", &task);
        s.home.write(
            ".cline/data/tasks/t1/history_item.json",
            json!({"id": "t1", "cwdOnTaskInitialization": open}).to_string(),
        );
        if !at.is_empty() {
            s.home.write(&format!(".cline/data/{at}.gz"), common::gzip(text.as_bytes()));
        }
    };
    let all = ["cline:s1", "cline:s2", "cline:s1__sub", "cline:t1"];
    let (worker, lead) = (session("s1", "worker"), session("s1", "lead"));
    let mut wrong = vec![];
    for (at, text, hidden) in [
        ("", "", ""),
        ("sessions/s1/s1.messages.json", lead.as_str(), ""),
        ("sessions/s1/s1.messages.json", worker.as_str(), "--no-subagents cline:s1"),
        ("sessions/s1/s1.messages.json", "{", "cline:s1"),
        ("sessions/s1/sub.messages.json", subagent.as_str(), ""),
        ("sessions/s1/sub.messages.json", "", "cline:s1__sub"),
        ("tasks/t1/ui_messages.json", task.as_str(), ""),
        ("tasks/t1/ui_messages.json", "[", "cline:t1"),
        ("tasks/t1/ui_messages.json", "", "cline:t1"),
    ] {
        for rules in ["--only-under @open", "--no-subagents"] {
            let s = store();
            put(&s, at, text);
            for list in [None, Some("zzzz")] {
                for name in all.map(str::to_owned).into_iter().chain([format!("claude:{ID}")]) {
                    let is_agent = name == "cline:s1__sub" && rules == "--no-subagents";
                    // With a list, a session and its subagents are hidden together.
                    let is_kin = list.is_some() && [&*name, hidden].iter().all(|n| n.starts_with("cline:s1"));
                    let is_shown = !is_agent && !is_kin && name != hidden && format!("{rules} {name}") != hidden;
                    let got = s.shown(rules, list, &name, json!({}));
                    if got != (is_shown, is_shown) {
                        wrong.push(format!("{at}, {text:.9}, {rules}, {list:?}, {name}: {got:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A disk can change the case of a name. A file that nobody can read has nothing but its name, also
/// when the search leaves it out, and it hides no other conversation.
#[test]
#[cfg(unix)]
fn a_name_in_another_case_that_nobody_can_read_hides() {
    let id = ID.replace("00000001", "abcdef01");
    let mut wrong = vec![];
    for tool in ["claude", "codex"] {
        for (what, is_shown) in [("a pipe", false), ("empty", false), ("none", true)] {
            let s = store();
            s.home.config(&format!("[[archives]]\npath = \"~/archive\"\nsource = \"{tool}\"\n"));
            for (tool, place) in [("claude", PLACES[0].1[0]), ("codex", PLACES[4].1[0])] {
                s.put(tool, place, &id, "a lantern", None);
                s.put(tool, place, FREE, "a lantern", None);
            }
            let name = PLACES[if tool == "claude" { 0 } else { 4 }].1[0].rsplit('/').next().unwrap();
            let at = s.home.path(&format!("archive/{}", name.replace("ID", &id.to_uppercase())));
            match what {
                "a pipe" => assert!(std::process::Command::new("mkfifo").arg(at).status().unwrap().success()),
                "empty" => std::fs::write(at, "").unwrap(),
                _ => {}
            }
            for rules in ["--only-under @open", "--no-subagents", "--only-under @open --no-archive"] {
                for list in [None, Some("zzzz")] {
                    // With a list, a Codex file that nobody can open can belong to any session of Codex.
                    let is_open = list.is_none() || (tool, what) != ("codex", "a pipe");
                    for (other, id, is_shown) in [
                        (tool, id.as_str(), is_shown),
                        (tool, FREE, is_open),
                        (if tool == "claude" { "codex" } else { "claude" }, id.as_str(), true),
                    ] {
                        let got = s.shown(rules, list, &format!("{other}:{id}"), json!({}));
                        if got != (is_shown, is_shown) {
                            wrong.push(format!("{tool}, {what}, {rules}, {list:?}, {other}:{id}: {got:?}"));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Both rules, also together with a list. Two conversations that differ only in the case of their
/// names count as copies too, whatever is in them.
#[test]
fn a_copy_with_another_case_in_its_name_must_pass_the_rules() {
    let mut wrong = vec![];
    for (tool, places) in [PLACES[1], PLACES[5]] {
        for bad in [None, Some(Bad::Folder), Some(Bad::Origin)] {
            if tool == "qwen" && bad == Some(Bad::Origin) {
                continue; // It does not record this.
            }
            for text in ["a lantern", "another talk"] {
                let s = store();
                s.put(tool, places[0], ID, "a lantern", None);
                s.put(tool, places[1], &ID.to_uppercase(), text, bad);
                for list in LISTS {
                    let rules = bad.unwrap_or(Bad::Folder).rules();
                    let got = s.shown(rules, list, &format!("{tool}:{ID}"), json!({}));
                    if got != (bad.is_none(), bad.is_none()) {
                        wrong.push(format!("{tool}, {bad:?}, {text}, list {list:?}: {got:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The rules that look at what belongs together find a copy by such a name too.
#[test]
fn a_copy_with_another_case_in_its_name_counts_for_what_belongs_together() {
    let mut wrong = vec![];
    for (bad, rules, list) in [
        (Bad::Folder, "", LISTS[2]),
        (Bad::Folder, "--only-under @open", LISTS[2]),
        (Bad::Folder, "--only-under @open --hide-parents", None),
        (Bad::Folder, "--only-under @open --strict", None),
        (Bad::Folder, "--strict", None),
        (Bad::Folder, "--hide-parents", LISTS[2]),
        (Bad::Login, Bad::Login.rules(), None),
        (Bad::Login, Bad::Login.rules(), LISTS[1]),
    ] {
        for (tool, places) in [PLACES[1], PLACES[5]] {
            for bad in [None, Some(bad)] {
                let s = store();
                s.home.config(
                    "[[archives]]\npath = \"~/archive\"\nsource = \"claude\"\n[sources.t3code]\nenabled = false\n",
                );
                // In strict mode, a folder that is not there hides.
                std::fs::remove_dir(s.home.path("shut")).unwrap();
                s.put(tool, places[0], ID, "a lantern", None);
                s.put(tool, places[1], &ID.to_uppercase(), "a lantern", bad);
                let got = s.shown(rules, list, &format!("{tool}:{ID}"), json!({}));
                if got != (bad.is_none(), bad.is_none()) {
                    wrong.push(format!("{tool}, {bad:?}, {rules}, list {list:?}: {got:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The id of such a file is its path below the root. In two folders of one root it is never the same.
#[test]
fn files_of_a_custom_source_are_copies_when_their_paths_below_the_root_are_alike() {
    for (first, second, are_copies) in [("one/Notes", "two/notes", true), ("one/a/Notes", "one/b/notes", false)] {
        let s = store();
        s.home.config(
            "[custom.mine]\nkind = \"jsonl\"\nroots = [\"~/one\", \"~/two\"]\nroles = { user = [\"me\"] }\n\
             fields = { role = \"who\", text = \"text\", folder = \"at\" }\n",
        );
        for (path, folder) in [(first, "open"), (second, "shut")] {
            let line = json!({"who": "me", "text": "a lantern", "at": s.home.path(folder)});
            s.home.write(&format!("{path}.jsonl"), format!("{line}\n"));
        }
        let shown = |rules, path: &str| {
            let name = format!("mine:{}", path.split_once('/').unwrap().1);
            s.shown(rules, None, &name, json!({}))
        };
        for path in [first, second] {
            assert_eq!(shown("", path), (true, true), "{path} of {first} and {second}");
        }
        assert_eq!(shown("--only-under @open", first), (!are_copies, !are_copies), "{first} and {second}");
        assert_eq!(shown("--only-under @open", second), (false, false), "{second} and {first}");
    }
}

/// Two databases can have a thread with the same id. When one of the threads does not pass, a
/// session that only the other one runs is still shown.
#[test]
fn a_thread_with_the_same_id_does_not_hide_a_session_that_it_does_not_run() {
    for second in ["open", "shut"] {
        let s = store();
        s.home.config("[sources.t3code]\nroots = [\"~/.t3\", \"~/two\"]\n");
        s.put("claude", PLACES[0].1[0], ID, "a lantern", None);
        let first = threads(&s, ".t3", "open", true);
        let session = json!({"nativeThreadRef": {"nativeId": ID}}).to_string();
        let sql = "insert into orchestration_v2_projection_provider_threads values('t1', 'claudeAgent', ?1)";
        rusqlite::Connection::open(first).unwrap().execute(sql, [session]).unwrap();
        threads(&s, "two", second, true);
        for rules in ["--only-under @open", "--only-under @open --no-archive"] {
            let got = s.shown(rules, None, &format!("claude:{ID}"), json!({}));
            assert_eq!(got, (true, true), "{second}, {rules}");
        }
        let got = s.shown("--only-under @open", None, "t3code:t1", json!({}));
        assert_eq!(got.1, second == "open", "the thread itself, {second}");
    }
}
