//! SQLite numbers the rows of a table, and a large table is read in pieces by these
//! numbers. A table can have columns of its own with their names, and then they
//! say nothing about the rows. All names and texts are made up.

mod common;
use common::Home;
use rusqlite::Connection;
use serde_json::json;

const WORD: &str = "Juniper Bay";

/// One thread to hide, `root`, and as many others as the case needs.
fn store(others: usize, messages: &str) -> (Home, Connection) {
    let home = Home::new();
    std::fs::create_dir_all(home.path("open")).unwrap();
    std::fs::create_dir_all(home.path(".t3/userdata")).unwrap();
    home.write("list.toml", format!("[[terms]]\nwords = [\"{WORD}\"]\n"));
    let db = Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(
        "create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text,
            archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_provider_threads(thread_id text, driver text, payload_json text);",
    )
    .unwrap();
    db.execute_batch(messages).unwrap();
    db.execute("insert into projection_projects values('p', ?1)", [home.path("open").to_str().unwrap()]).unwrap();
    for id in std::iter::once("root".to_owned()).chain((0..others).map(|i| format!("other{i}"))) {
        db.execute("insert into orchestration_v2_projection_threads values(?1,'p','Work',null,null,'{}')", [&id])
            .unwrap();
        say(&db, &id, 1, "a lantern");
    }
    (home, db)
}

const MESSAGES: &str = "create table orchestration_v2_projection_messages(message_id text primary key, thread_id text,
    role text, created_at text, payload_json text);";

fn say(db: &Connection, thread: &str, n: usize, text: &str) {
    db.execute(
        "insert into orchestration_v2_projection_messages(message_id, thread_id, role, created_at, payload_json)
         values(?1, ?2, 'user', '2030-01-02T10:00:00Z', ?3)",
        [&format!("{thread}-{n}"), thread, &json!({"text": text}).to_string()],
    )
    .unwrap();
}

/// What a search and a `show` of `root` return, with `--exclude-file`.
fn answers(home: &Home) -> (Vec<String>, bool) {
    let list = home.path("list.toml").display().to_string();
    let ask = |request: serde_json::Value| home.serve(&["--exclude-file", &list], request.to_string().as_bytes()).0;
    let found = ask(json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100}}));
    let mut refs: Vec<String> = found["search"]["conversations"]
        .as_array()
        .unwrap_or_else(|| panic!("{found:#}"))
        .iter()
        .map(|c| c["ref"].as_str().unwrap().to_owned())
        .collect();
    refs.sort();
    let shown = ask(json!({"version": 1, "show": {"ref": "t3code:root", "before": 10, "after": 10}}));
    (refs, !shown["show"].is_null())
}

const NAMES: [&str; 5] = ["_rowid_", "rowid", "oid", "_RowID_", "OID"];
/// The values of the other row and of the row with the word.
const VALUES: [(&str, &str); 5] = [("1", "null"), ("1", "1"), ("'a'", "'b'"), ("1", "'z'"), ("null", "null")];

#[test]
fn a_column_with_the_name_of_the_row_number_hides_no_row() {
    let mut wrong = Vec::new();
    let mut check = |case: String, table: &str, rows: &str| {
        // One thread, and more than fit into one lookup.
        for others in [0, 40] {
            let (home, db) = store(others, MESSAGES);
            db.execute_batch(table).unwrap();
            db.execute_batch(rows).unwrap();
            let (refs, shown) = answers(&home);
            if refs.len() != others || refs.iter().any(|r| r == "t3code:root") || shown {
                wrong.push(format!("{case}, {others} others: {} found, shown {shown}", refs.len()));
            }
            db.execute("update notes set note = 'clean'", []).unwrap();
            let (refs, shown) = answers(&home);
            if refs.len() != others + 1 || !shown {
                wrong.push(format!("{case}, {others} others, without the word: {} found", refs.len()));
            }
        }
    };
    for index in ["", "create index i on notes(thread_id);", "create index i on notes(note, thread_id);"] {
        for name in NAMES {
            for (a, b) in VALUES {
                let rows = format!("insert into notes values({a},'x','ok'),({b},'root','{WORD}');");
                let table = format!("create table notes(\"{name}\", thread_id text, note text);{index}");
                check(format!("{name} {a} {b} {index}"), &table, &rows);
            }
            check(
                format!("{name} generated {index}"),
                &format!(
                    "create table notes(\"{name}\" as (nullif(note, '{WORD}')), thread_id text, note text);{index}"
                ),
                &format!("insert into notes values('x','ok'),('root','{WORD}');"),
            );
        }
        check(
            format!("all three {index}"),
            &format!("create table notes(rowid, oid, _rowid_, thread_id text, note text);{index}"),
            &format!("insert into notes values(1,1,1,'x','ok'),(null,null,null,'root','{WORD}');"),
        );
        check(
            format!("without rowid {index}"),
            &format!("create table notes(k primary key, _rowid_, thread_id text, note text) without rowid;{index}"),
            &format!("insert into notes values(1,1,'x','ok'),(2,null,'root','{WORD}');"),
        );
        check(
            format!("generated id {index}"),
            &format!("create table notes(note text, raw text, thread_id text as (raw || 'ot'));{index}"),
            &format!("insert into notes values('ok','x'),('{WORD}','ro');"),
        );
        check(
            format!("id in other letter case {index}"),
            &format!("create table notes(note text, Thread_ID text);{index}"),
            &format!("insert into notes values('ok','x'),('{WORD}','root');"),
        );
    }
    assert!(wrong.is_empty(), "{} cases:\n{}", wrong.len(), wrong.join("\n"));
}

/// The adapter reads the messages of many threads in pieces too.
#[test]
fn no_message_is_lost_when_the_table_has_such_a_column() {
    let mut wrong = Vec::new();
    let columns = "message_id text primary key, thread_id text, role text, created_at text, payload_json text";
    let mut tables: Vec<String> = NAMES
        .iter()
        .map(|n| format!("create table orchestration_v2_projection_messages({columns}, \"{n}\");"))
        .collect();
    tables.push(format!("create table orchestration_v2_projection_messages({columns}, rowid, oid, _rowid_);"));
    tables.push(format!("create table orchestration_v2_projection_messages({columns}) without rowid;"));
    tables.push(format!(
        "create table kept({columns}); create view orchestration_v2_projection_messages as select * from kept;
         create trigger t instead of insert on orchestration_v2_projection_messages begin insert into kept
         values(new.message_id, new.thread_id, new.role, new.created_at, new.payload_json); end;"
    ));
    for table in &tables {
        for others in [2, 40] {
            let (home, db) = store(others, table);
            say(&db, "root", 2, "the harbor");
            let found = home.json(&["lantern", "--limit", "100"]);
            let many = found["conversations"].as_array().map_or(0, Vec::len);
            let all = home.run(&["show", "t3code:root"]).out;
            if many != others + 1 || !all.contains("lantern") || !all.contains("harbor") {
                wrong.push(format!("{table} {others} others: {many} found"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} cases:\n{}", wrong.len(), wrong.join("\n"));
}

/// `root` with 34 forks, so that all of them are judged together, while the
/// program that owns the database still has it open.
fn family(tables: &str, rows: &str) -> (Home, Connection) {
    let (home, db) = store(34, MESSAGES);
    db.pragma_update(None, "journal_mode", "wal").unwrap();
    db.execute_batch(&format!(
        "update orchestration_v2_projection_threads set payload_json = '{{\"forkedFrom\":{{\"threadId\":\"root\"}}}}'
         where thread_id <> 'root'; {tables} {rows}"
    ))
    .unwrap();
    (home, db)
}

#[test]
fn unindexed_table_with_user_underscore_rowid_null_is_checked() {
    let (home, _db) = family(
        "create table extra_events(_rowid_ integer, thread_id text, note text);",
        &format!("insert into extra_events values(1, 'other', 'ok'), (null, 'root', '{WORD}');"),
    );
    assert_eq!(answers(&home), (vec![], false));
}

#[test]
fn indexed_large_table_with_user_underscore_rowid_null_stays_visible() {
    let (home, _db) = family(
        "create table extra_events(_rowid_ integer, thread_id text, note text);
         create index by_thread on extra_events(thread_id);",
        "insert into extra_events with recursive n(x) as (select 1 union all select x + 1 from n where x < 16500)
            select x, 'other', 'ok' from n;
         insert into extra_events values(null, 'root', 'a clean note');",
    );
    let (found, is_shown) = answers(&home);
    assert!(found.contains(&"t3code:root".to_owned()) && is_shown, "{found:?}, shown {is_shown}");
}
