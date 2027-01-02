//! A word or a title that a database has in a table without the messages. All names are invented.

mod common;
use common::Home;
use serde_json::{Value, json};

const WORDS: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const TITLES: &str = "titles = [\"Juniper Bay\"]\n";

fn open(home: &Home, path: &str) -> rusqlite::Connection {
    let path = home.path(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    rusqlite::Connection::open(path).unwrap()
}

fn found(home: &Home, rules: &str) -> Vec<String> {
    let rules = home.write("rules.toml", rules).display().to_string();
    let ask = br#"{"version": 1, "search": {"queries": ["lantern"]}}"#;
    let (answer, _) = home.serve(&["--exclude-file", &rules], ask);
    let all = answer["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{answer}"));
    all.iter().map(|c: &Value| c["ref"].as_str().unwrap().to_owned()).collect()
}

/// OpenCode names the session in `aggregate_id` there.
#[test]
fn the_log_of_all_changes_in_opencode_counts() {
    for (data, rules, is_found) in [
        (json!({"info": {"title": "A plan"}}), WORDS, true),
        (json!({"info": {"title": "A plan"}}), TITLES, true),
        (json!({"info": {"title": "The Juniper Bay plan"}}), WORDS, false),
        (json!({"info": {"title": "The Juniper Bay plan"}}), TITLES, false),
        (json!({"part": {"type": "text", "text": "for Juniper Bay"}}), WORDS, false),
    ] {
        let home = Home::new();
        let db = open(&home, ".local/share/opencode/opencode.db");
        db.execute_batch(
            r#"create table session(id text primary key, project_id text, parent_id text, directory text, title text,
                time_updated integer, time_archived integer);
            create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
            create table part(id text primary key, message_id text, session_id text, time_created integer,
                time_updated integer, data text);
            create table event(id text primary key, aggregate_id text not null, seq integer not null, type text not null,
                data text not null);
            create unique index event_aggregate_seq_idx on event(aggregate_id, seq);
            insert into session values ('a', 'p', null, '/w', 'Cart', 1, null), ('b', 'p', null, '/w', 'Cart', 1, null);
            insert into message values ('ma', 'a', 1893456000000, 1, '{"role":"user"}'),
                ('mb', 'b', 1893456000000, 1, '{"role":"user"}');
            insert into part values ('pa', 'ma', 'a', 1, 1, '{"type":"text","text":"a lantern"}'),
                ('pb', 'mb', 'b', 1, 1, '{"type":"text","text":"another lantern"}');"#,
        )
        .unwrap();
        db.execute("insert into event values ('e', 'a', 0, 'session.updated.1', ?1)", [data.to_string()]).unwrap();
        let mut all = found(&home, rules);
        all.sort();
        let want: &[&str] = if is_found { &["opencode:a", "opencode:b"] } else { &["opencode:b"] };
        assert_eq!(all, want, "{data} {rules}");
    }
}

/// Goose had threads in two months. A session belongs to one, and the thread has messages too.
#[test]
fn the_thread_of_a_session_in_goose_counts() {
    let said = json!([{"type": "text", "text": "for Juniper Bay"}]).to_string();
    let tool = json!([{"type": "toolResponse", "id": "1",
        "toolResult": {"status": "success", "value": {"content": [{"type": "text", "text": "for Juniper Bay"}]}}}]);
    for (what, change, word) in [
        ("nothing", "select ?1", ""),
        ("a message", "insert into thread_messages values (1, 't1', null, 'user', ?1, 1)", &*said),
        ("the thread", "update threads set metadata_json = ?1 where id = 't1'", "{\"note\":\"Juniper Bay\"}"),
        ("another session", "insert into messages values (4, 's2', 'user', ?1, 1893456001)", &tool.to_string()),
    ] {
        let home = Home::new();
        let db = open(&home, ".local/share/goose/sessions/sessions.db");
        db.execute_batch(
            r#"create table sessions(id text primary key, name text, description text, working_dir text, thread_id text);
            create table messages(id integer primary key, session_id text, role text, content_json text, created_timestamp integer);
            create table threads(id text primary key, name text, working_dir text, archived_at text, metadata_json text);
            create table thread_messages(id integer primary key, thread_id text not null, session_id text, role text,
                content_json text, created_timestamp integer);
            insert into threads values ('t1', 'Cart', '/w', null, '{}'), ('t3', 'Cart', '/w', null, '{}');
            insert into sessions values ('s1', 'Cart', '', '/w', 't1'), ('s2', 'Cart', '', '/w', 't1'),
                ('s3', 'Cart', '', '/w', 't3'), ('s4', 'Cart', '', '/w', null);
            insert into messages values (1, 's1', 'user', '[{"type":"text","text":"a lantern"}]', 1893456000),
                (2, 's3', 'user', '[{"type":"text","text":"a third lantern"}]', 1893456000),
                (3, 's4', 'user', '[{"type":"text","text":"a fourth lantern"}]', 1893456000);"#,
        )
        .unwrap();
        _ = db.query_row(change, [word], |_| Ok(())).or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(()),
            e => Err(e),
        });
        let mut all = found(&home, WORDS);
        all.sort();
        let want: &[&str] =
            if word.is_empty() { &["goose:s1", "goose:s3", "goose:s4"] } else { &["goose:s3", "goose:s4"] };
        assert_eq!(all, want, "{what}");
    }
}
