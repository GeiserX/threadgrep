//! T3 Code says what belongs together, what is archived and what a person did not type. When one
//! of its rows is damaged, nobody can know that for the conversations that the row is about.

mod common;

use common::Home;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

const SESSION: &str = "00000001-aaaa-4bbb-8ccc-000000000001";
const CHILD: &str = "00000002-aaaa-4bbb-8ccc-000000000002";
const FREE: &str = "00000003-aaaa-4bbb-8ccc-000000000003";
const LINKS: &str = "orchestration_v2_projection_provider_threads";
const THREADS: &str = "orchestration_v2_projection_threads";

/// Each kind of damage, for the thread `@`. The last ones leave no text to the name of a thread.
const DAMAGE: [(&str, &str); 19] = [
    ("the JSON of the link", "update LINKS set payload_json = '{bad' where thread_id = '@'"),
    (
        "the JSON of the link and its tool",
        "update LINKS set payload_json = '{bad', driver = null where thread_id = '@'",
    ),
    ("the tool", "update LINKS set driver = x'ff' where thread_id = '@'"),
    (
        "a session that is a number",
        "update LINKS set payload_json = json_set(payload_json, '$.nativeThreadRef.nativeId', 7) where thread_id = '@'",
    ),
    ("the JSON of the thread", "update THREADS set payload_json = '{bad' where thread_id = '@'"),
    ("no JSON in the thread", "update THREADS set payload_json = null where thread_id = '@'"),
    (
        "an origin that is a number",
        "update THREADS set payload_json = json_set(payload_json, '$.lineage.parentThreadId', 7) where thread_id = '@'",
    ),
    // JSON that is whole and has another shape than T3 Code writes.
    ("a list as the link", "update LINKS set payload_json = '[]' where thread_id = '@'"),
    ("only null as the link", "update LINKS set payload_json = 'null' where thread_id = '@'"),
    (
        "a text as the place of the session",
        "update LINKS set payload_json = json_set(payload_json, '$.nativeThreadRef', 'x') where thread_id = '@'",
    ),
    ("a session without its tool", "update LINKS set driver = null where thread_id = '@'"),
    ("a list as the thread", "update THREADS set payload_json = '[]' where thread_id = '@'"),
    ("only null as the thread", "update THREADS set payload_json = 'null' where thread_id = '@'"),
    (
        "a list as the lineage",
        "update THREADS set payload_json = json_set(payload_json, '$.lineage', json('[]')) where thread_id = '@'",
    ),
    (
        "a relationship that is a number",
        "update THREADS set payload_json = json_set(payload_json, '$.lineage.relationshipToParent', 7) where thread_id = '@'",
    ),
    (
        "a text as the origin of a fork",
        "update THREADS set payload_json = json_set(payload_json, '$.forkedFrom', 'x') where thread_id = '@'",
    ),
    (
        "a list as the origin of a delegated thread",
        "update THREADS set payload_json = json_set(payload_json, '$.delegatedFrom', json('[]')) where thread_id = '@'",
    ),
    ("the thread of the link", "update LINKS set thread_id = x'ff' where thread_id = '@'"),
    ("the name of the thread", "update THREADS set thread_id = x'ff' where thread_id = '@'"),
];

fn damaged(db: &Connection, sql: &str, thread: &str) {
    let sql = sql.replace("LINKS", LINKS).replace("THREADS", THREADS).replace('@', thread);
    assert_eq!(db.execute(&sql, []).unwrap(), 1, "{sql}");
}

fn session(home: &Home, id: &str, text: &str) {
    let said = json!({"type": "user", "cwd": home.path("open"), "sessionId": id, "timestamp": "2030-01-02T10:00:00Z",
        "message": {"role": "user", "content": text}});
    home.write(&format!(".claude/projects/p/{id}.jsonl"), format!("{said}\n"));
}

/// What T3 Code knows about one thread and the session that it runs.
#[derive(Clone, Copy, Default)]
struct Thread<'a> {
    id: &'a str,
    session: &'a str,
    title: &'a str,
    folder: &'a str,
    parent: &'a str,
    login: &'a str,
    text: &'a str,
    is_archived: bool,
    is_injected: bool,
}

fn add(home: &Home, db: &Connection, t: Thread) {
    let mut payload = json!({"worktreePath": home.path(if t.folder.is_empty() { "open" } else { t.folder })});
    if !t.parent.is_empty() {
        payload["lineage"] = json!({"relationshipToParent": "subagent", "parentThreadId": t.parent});
    }
    let archived = t.is_archived.then_some("2030-01-02");
    let title = if t.title.is_empty() { "cart" } else { t.title };
    let sql = format!("insert into {THREADS} values(?1, 'p', ?2, ?3, null, ?4)");
    db.execute(&sql, (t.id, title, archived, payload.to_string())).unwrap();
    let mut link = json!({"nativeThreadRef": {"nativeId": t.session}});
    if !t.login.is_empty() {
        link["providerInstanceId"] = json!(t.login);
    }
    db.execute(&format!("insert into {LINKS} values(?1, 'claudeAgent', ?2)"), (t.id, link.to_string())).unwrap();
    let text = if t.text.is_empty() { "a lantern" } else { t.text };
    let by = if t.is_injected { "agent" } else { "user" };
    let said = json!({"text": text, "createdBy": by}).to_string();
    let sql = "insert into orchestration_v2_projection_messages values(?1, ?2, 'user', '2030-01-02T10:00:00Z', ?3)";
    db.execute(sql, (format!("m-{}", t.id), t.id, said)).unwrap();
}

fn store(home: &Home) -> Connection {
    for folder in ["open", "shut"] {
        std::fs::create_dir_all(home.path(folder)).unwrap();
    }
    let db = Connection::open(home.write(".t3/userdata/statev2.sqlite", "")).unwrap();
    db.execute_batch(&format!(
        "create table projection_projects(project_id text primary key, workspace_root text);
         create table {THREADS}(thread_id text primary key, project_id text, title text, archived_at text,
           deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text,
           created_at text, payload_json text);
         create table {LINKS}(thread_id text, driver text, payload_json text);"
    ))
    .unwrap();
    db.execute("insert into projection_projects values('p', ?1)", [home.path("open").to_str().unwrap()]).unwrap();
    home.write("terms.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    home.write("none.toml", "[[terms]]\nwords = [\"zzzz\"]\n");
    home.write("folders.toml", format!("folders = [{:?}]\n", home.path("shut")));
    home.write("logins", "~/.claude/projects me\n");
    db
}

/// `@name` in a rule is a path in the home folder.
fn ask(home: &Home, rules: &str, request: Value) -> Value {
    let rules: Vec<String> = rules
        .split_whitespace()
        .map(|r| r.strip_prefix('@').map_or(r.to_owned(), |path| home.path(path).display().to_string()))
        .collect();
    let rules: Vec<&str> = rules.iter().map(String::as_str).collect();
    let mut request = request;
    request["version"] = json!(1);
    home.serve(&rules, request.to_string().as_bytes()).0
}

fn search(home: &Home, rules: &str, sources: &[&str]) -> (Vec<String>, String) {
    let found = ask(home, rules, json!({"search": {"queries": ["lantern"], "sources": sources, "subagents": true}}));
    let found = &found["search"];
    let all = found["conversations"].as_array().unwrap_or_else(|| panic!("{rules}: {found}"));
    let names = all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect();
    (names, found["searched"]["warnings"].to_string())
}

fn is_shown(home: &Home, rules: &str, name: &str) -> bool {
    let shown = ask(home, rules, json!({"show": {"ref": name}}));
    assert!(shown["show"].is_object() || shown["error"]["code"] == "not_found", "{rules}, {name}: {shown}");
    // With `--no-hidden`, the conversation can be there without the text.
    shown["show"]["messages"].to_string().contains("lantern")
}

/// Every rule that hides a session because of its thread also hides it when a row is damaged.
#[test]
fn a_damaged_row_never_shows_what_the_whole_row_hides() {
    let one = Thread { id: "root", session: SESSION, ..Thread::default() };
    let archived = Thread { is_archived: true, ..one };
    let agent = Thread { parent: "none", ..one };
    let injected = Thread { is_injected: true, ..one };
    let shut = Thread { folder: "shut", ..one };
    let child = Thread { id: "child", session: CHILD, folder: "shut", parent: "root", text: "a kettle", ..one };
    let login = Thread { login: "me", ..one };
    let rules: [(&str, &[Thread]); 21] = [
        ("--exclude-file @terms.toml", &[Thread { title: "Juniper Bay", ..one }]),
        ("--exclude-file @terms.toml", &[Thread { text: "a lantern in Juniper Bay", ..one }]),
        ("--exclude-file @folders.toml", &[shut]),
        ("--exclude-file @folders.toml", &[one, child]),
        ("--exclude-file @folders.toml --strict", &[one, child]),
        ("--strict --only-under @open", &[shut]),
        ("--only-login me --login-of @logins", &[Thread { login: "other", ..one }]),
        ("--hide-parents --only-under @open", &[one, child]),
        ("--hide-parents --only-login me --login-of @logins", &[login, Thread { login: "other", ..child }]),
        ("--no-archive", &[archived]),
        ("--no-archive --only-under @open", &[archived]),
        ("--no-archive --exclude-file @none.toml", &[archived]),
        ("--no-archive --only-login me --login-of @logins", &[archived]),
        ("--no-archive --strict", &[archived]),
        ("--no-archive --hide-parents", &[archived]),
        ("--no-subagents", &[agent]),
        ("--no-subagents --only-under @open", &[agent]),
        ("--no-subagents --exclude-file @none.toml", &[agent]),
        ("--no-subagents --strict", &[agent]),
        ("--no-hidden", &[injected]),
        ("--no-hidden --exclude-file @none.toml", &[injected]),
    ];
    let mut wrong = Vec::new();
    for (rule, threads) in rules {
        for (what, sql) in [("nothing", "")].into_iter().chain(DAMAGE) {
            let home = Home::new();
            let db = store(&home);
            for t in threads {
                add(&home, &db, *t);
                session(&home, t.session, if t.id == "child" { "a kettle" } else { "a lantern" });
            }
            if !sql.is_empty() {
                damaged(&db, sql, threads.last().unwrap().id);
            }
            let mut seen = search(&home, rule, &["claude"]).0;
            seen.extend(search(&home, rule, &[]).0);
            let names = [format!("claude:{SESSION}"), "t3code:root".into()];
            seen.extend(names.into_iter().filter(|name| is_shown(&home, rule, name)));
            if !seen.is_empty() {
                wrong.push(format!("{rule}, {what}: {seen:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The payload has the folder of a thread. Without it, the folder of the project says nothing.
#[test]
fn a_damaged_thread_does_not_get_the_folder_of_its_project() {
    for (what, sql) in DAMAGE {
        let home = Home::new();
        let db = store(&home);
        add(&home, &db, Thread { id: "root", session: SESSION, folder: "shut", ..Thread::default() });
        damaged(&db, sql, "root");
        for rule in ["--only-under @open", "--only-under @open --no-archive"] {
            assert_eq!(search(&home, rule, &[]).0, [""; 0], "{what}, {rule}");
            assert!(!is_shown(&home, rule, "t3code:root"), "{what}, {rule}");
        }
    }
}

/// The damage says nothing about the sessions that T3 Code cannot mean with it, and nothing at all
/// to a rule that does not need it.
#[test]
fn a_damaged_row_hides_no_more_than_it_can_be_about() {
    // The damage, the rule, what is left of the two sessions, and whether the answer warns.
    let link = DAMAGE[0].1;
    let number = DAMAGE[3].1;
    let thread = DAMAGE[4].1;
    let cases: [(&str, &str, &[&str], bool); 14] = [
        ("", "--no-archive", &[SESSION, FREE], false),
        ("", "--exclude-file @none.toml", &[SESSION, FREE], false),
        ("", "--hide-parents", &[SESSION, FREE], false),
        (link, "--no-archive", &[], true),
        (number, "--no-subagents", &[], true),
        (DAMAGE[6].1, "--no-archive", &[FREE], true),
        (link, "--exclude-file @none.toml", &[], true),
        (link, "--strict", &[], true),
        (link, "--only-under @open", &[SESSION, FREE], true),
        // The link still names the session.
        (thread, "--no-archive", &[FREE], true),
        (thread, "--only-under @open", &[SESSION, FREE], true),
        // Any thread of the database can be the one that the damaged one belongs to.
        (thread, "--exclude-file @none.toml", &[FREE], true),
        (thread, "--hide-parents", &[FREE], true),
        (thread, "--only-login me --login-of @logins", &[FREE], false),
    ];
    for (sql, rule, left, warns) in cases {
        let home = Home::new();
        let db = store(&home);
        add(&home, &db, Thread { id: "root", session: SESSION, login: "me", ..Thread::default() });
        session(&home, SESSION, "a lantern");
        session(&home, FREE, "a lantern");
        if !sql.is_empty() {
            damaged(&db, sql, "root");
        }
        let (mut names, said) = search(&home, rule, &["claude"]);
        names.sort();
        let left: Vec<String> = left.iter().map(|id| format!("claude:{id}")).collect();
        assert_eq!(names, left, "{sql}, {rule}");
        assert_eq!(said != "[]", warns, "{sql}, {rule}: {said}");
        for id in [SESSION, FREE] {
            let name = format!("claude:{id}");
            assert_eq!(is_shown(&home, rule, &name), left.contains(&name), "{sql}, {rule}, {name}");
        }
        if !rule.starts_with("--exclude") && !rule.starts_with("--hide") && !rule.contains("login") {
            // What is left out does not count either, because a count changes the scores.
            let found = ask(&home, rule, json!({"search": {"queries": ["zzzz"], "sources": ["claude"]}}));
            assert_eq!(found["search"]["searched"]["conversations"], left.len(), "{sql}, {rule}");
        }
        // A rule that needs the row says that something could not be checked.
        let is_unchecked = warns && rule != "--only-under @open";
        assert_eq!(
            said.contains("could not be read to check what may be shown"),
            is_unchecked,
            "{sql}, {rule}: {said}"
        );
        // The warning does not depend on the question.
        let nothing = json!({"search": {"queries": ["zzzz"], "sources": ["claude"], "subagents": true}});
        assert_eq!(ask(&home, rule, nothing)["search"]["searched"]["warnings"].to_string(), said, "{sql}, {rule}");
    }
}

/// The owner finds the row, and nobody who asks `serve` learns of it.
#[test]
fn the_overview_names_a_damaged_row_without_its_content() {
    for (what, sql) in DAMAGE {
        let home = Home::new();
        let db = store(&home);
        for id in ["first", "Juniper Bay"] {
            add(&home, &db, Thread { id, session: SESSION, title: "Juniper Bay", ..Thread::default() });
        }
        let said = home.json(&["sources"])["warnings"].to_string();
        assert_eq!(said, "[]", "{what}");
        damaged(&db, sql, "Juniper Bay");
        let table = if sql.contains("update LINKS") { LINKS } else { THREADS };
        let said = home.json(&["sources"])["warnings"].to_string();
        assert!(said.contains(&format!("the table {table}, row 2 ")), "{what}: {said}");
        assert!(said.contains("statev2.sqlite"), "{what}: {said}");
        assert!(!said.contains("Juniper") && !said.contains("{bad"), "{what}: {said}");
        for rule in ["", "--no-archive", "--exclude-file @none.toml", "--hide-parents"] {
            let said = search(&home, rule, &[]).1;
            assert!(!said.contains("row 2") && !said.contains(table), "{what}, {rule}: {said}");
        }
    }
}

/// The shapes that the schema of T3 Code allows: `OrchestrationV2AppThread` and
/// `OrchestrationV2ProviderThread` in `packages/contracts/src/orchestrationV2.ts`.
#[test]
fn a_row_as_t3_code_writes_it_is_not_damaged() {
    let lineage = json!({"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "root"});
    let threads = [
        json!({"lineage": lineage, "forkedFrom": null}),
        json!({"lineage": lineage, "forkedFrom": null, "delegatedFrom": null}),
        json!({"lineage": lineage, "forkedFrom": {"type": "run", "threadId": "other", "runId": "r"}}),
        json!({"lineage": lineage, "forkedFrom": {"type": "node", "nodeId": "n"}}),
        json!({"lineage": lineage, "forkedFrom": {"type": "provider_thread", "providerThreadId": "x"}}),
        json!({"lineage": {"parentThreadId": "other", "relationshipToParent": "fork", "rootThreadId": "other",
            "sideChat": true}, "forkedFrom": null}),
        // From a time before these fields.
        json!({}),
    ];
    let reference = json!({"driver": "claudeAgent", "nativeId": SESSION, "strength": "strong"});
    let no_id = json!({"driver": "claudeAgent", "nativeId": null, "strength": "none"});
    let links = [
        json!({"nativeThreadRef": reference, "forkedFrom": null}),
        json!({"nativeThreadRef": null, "forkedFrom": null}),
        json!({"nativeThreadRef": no_id, "forkedFrom": {"providerThreadId": "x"}}),
        json!({}),
    ];
    for thread in &threads {
        for link in &links {
            let home = Home::new();
            let db = store(&home);
            add(&home, &db, Thread { id: "root", session: SESSION, ..Thread::default() });
            session(&home, SESSION, "a lantern");
            for (table, payload) in [(THREADS, thread), (LINKS, link)] {
                db.execute(&format!("update {table} set payload_json = ?1"), [payload.to_string()]).unwrap();
            }
            if link["nativeThreadRef"].is_null() {
                // Without a session, the tool says nothing.
                db.execute(&format!("update {LINKS} set driver = null"), []).unwrap();
            }
            let what = format!("{thread}, {link}");
            assert_eq!(home.json(&["sources"])["warnings"].to_string(), "[]", "{what}");
            for rule in ["--no-archive", "--no-subagents", "--exclude-file @none.toml", "--hide-parents"] {
                let (names, said) = search(&home, rule, &["claude"]);
                assert_eq!((names, said.as_str()), (vec![format!("claude:{SESSION}")], "[]"), "{what}, {rule}");
                assert!(is_shown(&home, rule, "t3code:root"), "{what}, {rule}");
            }
        }
    }
}

/// Another version of T3 Code can keep its links somewhere else.
#[test]
fn the_overview_says_when_the_links_are_not_known() {
    for (sql, is_known) in
        [("", true), ("drop table LINKS", false), ("alter table LINKS rename driver to other", false)]
    {
        let home = Home::new();
        let db = store(&home);
        add(&home, &db, Thread { id: "first", session: SESSION, text: "a lantern", ..Thread::default() });
        db.execute_batch(&sql.replace("LINKS", LINKS)).unwrap();
        for ask in [&["sources"][..], &["lantern"]] {
            let said = home.json(ask).to_string();
            assert_eq!(!said.contains("so update threadgrep"), is_known, "{sql}: {said}");
        }
        // Without a rule, nothing is hidden.
        assert_eq!(search(&home, "", &["t3code"]).0, ["t3code:first"], "{sql}");
    }
}

/// A row that is only half written is not in the database yet, and a lock is no damage.
#[test]
fn a_database_that_is_being_written_or_locked_is_not_damaged() {
    let home = Home::new();
    let db = store(&home);
    db.execute_batch("pragma journal_mode = wal").unwrap();
    add(&home, &db, Thread { id: "root", session: SESSION, login: "me", ..Thread::default() });
    session(&home, SESSION, "a lantern");
    let is_done = AtomicBool::new(false);
    /// Also when a search fails. The writer would go on for ever, and the test would wait for it.
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let rules = [
        "--no-archive",
        "--no-subagents",
        "--no-hidden",
        "--only-under @open",
        "--exclude-file @none.toml",
        "--strict",
        "--only-login me --login-of @logins",
        "--hide-parents",
    ];
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut count = 0;
            let db = Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
            // The payload of a row is damaged until the end of each transaction.
            while !is_done.load(Ordering::Relaxed) {
                let id = format!("t{count}");
                db.execute_batch("begin immediate").unwrap();
                add(&home, &db, Thread { id: &id, session: &id, text: "a kettle", ..Thread::default() });
                for table in [THREADS, LINKS] {
                    let sql = format!("update {table} set payload_json = ?1 || payload_json");
                    db.execute(&sql, ["{bad"]).unwrap();
                    db.execute(&format!("update {table} set payload_json = substr(payload_json, 5)"), []).unwrap();
                }
                // T3 Code names the conversation only when the other tool has started it.
                let later =
                    format!("json_set(payload_json, '$.nativeThreadRef', json('null')) where thread_id = '{id}'");
                db.execute(&format!("update {LINKS} set payload_json = {later}"), []).unwrap();
                db.execute_batch("commit").unwrap();
                let named = json!({"nativeThreadRef": {"nativeId": id}}).to_string();
                db.execute(&format!("update {LINKS} set payload_json = ?1 where thread_id = ?2"), [&named, &id])
                    .unwrap();
                count += 1;
            }
            count
        });
        let done = Done(&is_done);
        let mut wrong = Vec::new();
        for _ in 0..3 {
            for rule in rules {
                let (names, said) = search(&home, rule, &["claude"]);
                if said != "[]" || names != [format!("claude:{SESSION}")] {
                    wrong.push(format!("{rule}: {names:?} {said}"));
                }
                if !is_shown(&home, rule, &format!("claude:{SESSION}")) {
                    wrong.push(format!("{rule}: not shown alone"));
                }
            }
            let said = home.json(&["sources"])["warnings"].to_string();
            if said.contains("cannot be read, so") {
                wrong.push(said);
            }
        }
        drop(done);
        assert!(writer.join().unwrap() > 0);
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
    // A lock says that nobody can read it now. No row is named for that.
    db.execute_batch("pragma journal_mode = delete; begin exclusive").unwrap();
    let said = home.json(&["sources"])["warnings"].to_string();
    assert!(said.contains("statev2.sqlite") && !said.contains(", row "), "{said}");
}
