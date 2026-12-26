//! A database can store the id of a conversation as a number, or compare it without
//! regard to capitals. SQLite decides which rows belong together, however many
//! conversations are asked about. All names are invented.

mod common;
use common::{Home, whole_t3};
use rusqlite::types::Value as Stored;
use serde_json::{Value, json};

const TERM: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const TITLES: &str = "titles = [\"payroll\"]\n";

fn is_shown(home: &Home, rules: &str, id: &str) -> bool {
    let list = home.write("exclude.toml", rules).display().to_string();
    let ask = |v: Value| home.serve(&["--exclude-file", &list], v.to_string().as_bytes());
    let search = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100, "subagents": true}});
    let v = ask(search).0;
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let is_found = all.iter().any(|c| c["ref"] == id);
    let code = ask(json!({"version": 1, "show": {"ref": id}})).1;
    assert_eq!(is_found, code == 0, "{id}: search and show agree: {v:#}");
    is_found
}

/// One family: every thread is a fork of the first one, which has this id.
fn family(home: &Home, id: &str, count: usize) -> rusqlite::Connection {
    let mut db = whole_t3(home, "human");
    let all = db.transaction().unwrap();
    all.execute_batch(
        "delete from orchestration_v2_projection_threads; delete from orchestration_v2_projection_messages;
         delete from orchestration_v2_projection_provider_threads;",
    )
    .unwrap();
    for i in 0..count {
        let own = if i == 0 { id.to_owned() } else { format!("fork-{i}") };
        let payload = if i == 0 { json!({}) } else { json!({"forkedFrom": {"threadId": id}}) };
        all.execute(
            "insert into orchestration_v2_projection_threads values(?1, 'p1', 'Thread', null, null, ?2)",
            [&own, &payload.to_string()],
        )
        .unwrap();
        all.execute(
            "insert into orchestration_v2_projection_messages values('m-' || ?1, ?1, 'user', '2030-01-02T10:00:00.000Z', '{\"text\":\"a lantern\"}')",
            [&own],
        )
        .unwrap();
    }
    all.commit().unwrap();
    db
}

#[test]
fn many_and_few_conversations_find_the_rows_that_sqlite_finds() {
    const TYPES: [&str; 8] =
        ["TEXT", "INTEGER", "REAL", "NUMERIC", "BLOB", "", "TEXT COLLATE NOCASE", "TEXT COLLATE RTRIM"];
    let text = |t: &str| Stored::Text(t.into());
    let cases = [
        ("012345", text("012345")),
        ("012345", Stored::Integer(12345)),
        ("012345", Stored::Real(12345.0)),
        ("012345", Stored::Blob(b"012345".to_vec())),
        (" 12345", text("12345")),
        ("12345 ", text("12345")),
        ("9007199254740993", text("9007199254740992")),
        ("9007199254740993", Stored::Real(9007199254740992.0)),
        ("Abc", text("aBC")),
    ];
    let (mut wrong, mut equal) = (vec![], 0);
    for kind in TYPES {
        for (id, stored) in &cases {
            for count in [1, 31, 32, 35] {
                let home = Home::new();
                let db = family(&home, id, count);
                db.execute_batch(&format!("create table extra_events(thread_id {kind}, note TEXT)")).unwrap();
                db.execute("insert into extra_events values(?1, 'for Juniper Bay')", [stored]).unwrap();
                let is_equal: bool = db
                    .query_row("select exists(select 1 from extra_events where thread_id = ?1)", [id], |r| r.get(0))
                    .unwrap();
                equal += usize::from(is_equal);
                if is_shown(&home, TERM, &format!("t3code:{id}")) == is_equal {
                    wrong.push(format!("{kind}: {id:?} and {stored:?} with {count}: equal: {is_equal}"));
                }
            }
        }
    }
    assert!(equal > 60, "{equal}: the cases must have rows that are equal");
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn an_old_title_counts_when_its_id_is_a_number() {
    let home = Home::new();
    let db = family(&home, "012345", 2);
    db.execute_batch(
        "create table orchestration_v2_events(thread_id INTEGER, event_type text, payload_json text);
         insert into orchestration_v2_events values('012345', 'x', '{\"title\":\"Payroll\"}');",
    )
    .unwrap();
    assert!(is_shown(&home, "titles = [\"no such title\"]\n", "t3code:012345"), "the control");
    assert!(!is_shown(&home, TITLES, "t3code:012345"));
}

/// The session of the other tool belongs to the thread that SQLite joins with it.
#[test]
fn a_link_joins_the_thread_that_sqlite_finds() {
    let home = Home::new();
    let db = family(&home, "Abc", 1);
    home.claude("s1", "/w/shop", &["a lantern"]);
    db.execute_batch(
        "drop table orchestration_v2_projection_provider_threads;
         create table orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text collate nocase, driver text, payload_json text);
         insert into orchestration_v2_projection_provider_threads values('x','aBC','claudeAgent','{\"nativeThreadRef\":{\"nativeId\":\"s1\"}}');
         insert into orchestration_v2_projection_messages values('m2', 'Abc', 'user', '2030-01-02T10:01:00.000Z', '{\"text\":\"for Juniper Bay\"}');",
    )
    .unwrap();
    // The join has the collation of its left side.
    db.execute_batch(
        "create table t(thread_id text collate nocase primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
         insert into t select * from orchestration_v2_projection_threads; drop table orchestration_v2_projection_threads;
         alter table t rename to orchestration_v2_projection_threads;",
    )
    .unwrap();
    // A search shows both as one, so this asks for the session itself.
    let is_open = |rules: &str| {
        let list = home.write("exclude.toml", rules).display().to_string();
        let show = json!({"version": 1, "show": {"ref": "claude:s1"}}).to_string();
        home.serve(&["--exclude-file", &list], show.as_bytes()).1 == 0
    };
    assert!(is_open("[[terms]]\nwords = [\"Maple Bay\"]\n"), "the control");
    assert!(!is_open(TERM));
}

/// The origin is stored in a form that cannot be compared with the ids of the others.
#[test]
fn an_origin_that_is_not_a_text_hides() {
    let open = |home: &Home, rel: &str| {
        let path = home.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        rusqlite::Connection::open(path).unwrap()
    };
    type Build<'a> = &'a dyn Fn(&Home, &str);
    let cases: [(&str, Build); 6] = [
        ("goose:b", &|home, origin| {
            open(home, ".local/share/goose/sessions/sessions.db").execute_batch(&format!(
                "create table sessions(id text primary key, name text, description text, working_dir text, parent_session_id);
                 create table messages(id integer primary key, session_id text, role text, content_json text, created_timestamp integer);
                 insert into sessions values('012', 'Payroll', '', '/w/shop', null), ('b', 'Two', '', '/w/shop', {origin});
                 insert into messages values(1, 'b', 'user', '[{{\"type\":\"text\",\"text\":\"a lantern\"}}]', 1);",
            )).unwrap();
        }),
        ("crush:b", &|home, origin| {
            open(home, ".local/share/crush/crush.db").execute_batch(&format!(
                "create table sessions(id text primary key, parent_session_id, title text);
                 create table messages(id text primary key, session_id text, role text, parts text, created_at integer);
                 insert into sessions values('012', null, 'Payroll'), ('b', {origin}, 'Two');
                 insert into messages values('m', 'b', 'user', '[{{\"type\":\"text\",\"data\":{{\"text\":\"a lantern\"}}}}]', 1);",
            )).unwrap();
            home.config(&format!("[sources.crush]\nroots = [\"{}\"]\n", home.path(".local/share/crush").display()));
        }),
        ("opencode:b", &|home, origin| {
            open(home, ".local/share/opencode/opencode.db").execute_batch(&format!(
                "create table session_v2(id text primary key, parent_id, fork_session_id, directory text, title text, time_updated integer, time_archived integer);
                 create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
                 insert into session_v2 values('012', null, null, '/w/shop', 'Payroll', 1, null), ('b', {origin}, null, '/w/shop', 'Two', 9, null);
                 insert into session_message values('m', 'b', 'user', 9, '{{\"text\":\"a lantern\"}}');",
            )).unwrap();
        }),
        ("opencode:b", &|home, origin| {
            open(home, ".local/share/opencode/opencode.db").execute_batch(&format!(
                "create table session_v2(id text primary key, parent_id, fork_session_id, directory text, title text, time_updated integer, time_archived integer);
                 create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
                 insert into session_v2 values('012', null, null, '/w/shop', 'Payroll', 1, null), ('b', null, {origin}, '/w/shop', 'Two', 9, null);
                 insert into session_message values('m', 'b', 'user', 9, '{{\"text\":\"a lantern\"}}');",
            )).unwrap();
        }),
        ("zed:b", &|home, origin| {
            let said = r#"{"version":"0.3.0","messages":[{"User":{"id":"u","content":[{"Text":"a lantern"}]}}]}"#;
            open(home, ".local/share/zed/threads/threads.db").execute_batch(&format!(
                "create table threads(id text primary key, summary text, updated_at text, data_type text, data blob, parent_id);
                 insert into threads values('012', 'Payroll', '2030-01-02T10:00:00Z', 'json', '{said}', null),
                    ('b', 'Two', '2030-01-02T10:00:00Z', 'json', '{said}', {origin});",
            )).unwrap();
        }),
        ("t3code:fork-1", &|home, origin| {
            let db = family(home, "012", 2);
            db.execute("update orchestration_v2_projection_threads set title = 'Payroll' where thread_id = '012'", [])
                .unwrap();
            let sql = "update orchestration_v2_projection_threads set payload_json = json_object('forkedFrom', json_object('threadId', X)) where thread_id = 'fork-1'";
            db.execute(&sql.replace('X', origin), []).unwrap();
        }),
    ];
    let mut wrong = vec![];
    for (at, (id, build)) in cases.into_iter().enumerate() {
        for (origin, is_open) in [("null", true), ("'other'", true), ("'012'", false), ("12", false)] {
            let home = Home::new();
            build(&home, origin);
            if is_shown(&home, TITLES, id) != is_open {
                wrong.push(format!("{at} {id}: {origin}"));
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
}

/// The login that a thread had before is in a row with another form of its id.
#[test]
fn an_earlier_login_counts_when_its_id_has_another_form() {
    for (login, is_open) in [("me", true), ("other", false)] {
        let home = Home::new();
        let db = family(&home, "Abc", 1);
        db.execute_batch(&format!(
            "update orchestration_v2_projection_threads set payload_json = '{{\"providerInstanceId\":\"me\"}}';
             drop table orchestration_v2_projection_provider_threads;
             create table orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text collate nocase, driver text, payload_json text);
             insert into orchestration_v2_projection_provider_threads values('x','aBC','someOther','{{\"providerInstanceId\":\"{login}\"}}');",
        ))
        .unwrap();
        let show = json!({"version": 1, "show": {"ref": "t3code:Abc"}}).to_string();
        assert_eq!(home.serve(&["--only-login", "me"], show.as_bytes()).1 == 0, is_open, "{login}");
        for (one, two) in [("caf\u{e9}", "cafe\u{301}"), ("cafe\u{301}", "caf\u{e9}")] {
            let home = Home::new();
            let db = family(&home, one, 1);
            db.execute(
                "update orchestration_v2_projection_threads set payload_json = '{\"providerInstanceId\":\"me\"}'",
                [],
            )
            .unwrap();
            let sql = "insert into orchestration_v2_projection_provider_threads values('x', ?1, 'someOther', json_object('providerInstanceId', ?2))";
            db.execute(sql, [two, login]).unwrap();
            let show = json!({"version": 1, "show": {"ref": format!("t3code:{one}")}}).to_string();
            assert_eq!(home.serve(&["--only-login", "me"], show.as_bytes()).1 == 0, is_open, "{login} {one:?}");
        }
    }
}

/// A row belongs to every conversation that one of its columns names, however the
/// table is indexed and however many conversations are asked about.
#[test]
fn table_with_two_owner_id_columns_checks_both_columns() {
    let tables = [
        "create table log(thread_id text, stream_id text, note text)",
        "create table log(stream_id text, thread_id text, note text)",
        "create table log(thread_id text, stream_id text, note text); create index a on log(thread_id)",
        "create table log(thread_id text, stream_id text, note text); create index a on log(stream_id)",
        "create table log(thread_id text, stream_id text, note text); create index a on log(thread_id); create index b on log(stream_id)",
        "create table log(thread_id text, stream_id text, note text); create index a on log(note, stream_id)",
        "create table log(thread_id text, stream_id text, note text); create index a on log(stream_id) where note > 'x'",
        "create table log(thread_id text, stream_id text collate nocase, note text)",
        "create table log(thread_id text collate nocase, stream_id text, note text)",
        "create table log(THREAD_ID text, Stream_Id text, note text)",
        "create table log(thread_id text, stream_id INTEGER, note text)",
        "create table log(thread_id INTEGER, stream_id, note text)",
        "create table log(note text, _rowid_, rowid, oid, thread_id text, stream_id text)",
        "create table log(note text primary key, thread_id text, stream_id text) without rowid",
        // As a main table, and one with a row that has an id that is not a text.
        "create table projection_threads(thread_id text, stream_id text, note text)",
        "create table log(thread_id text, stream_id text, note text); insert into log values(x'01', x'02', 'none')",
        "create table log(thread_id text, stream_id text, note text); insert into log values('b', x'02', 'none')",
    ];
    let mut wrong = Vec::new();
    let mut check = |id: &str, count: usize, table: &str, insert: &dyn Fn(&str, &str) -> String| {
        let (own, note) = (format!("'{id}'"), "for Juniper Bay");
        let rows =
            [("null", &*own), ("''", &own), ("'fork-x'", &own), (&own, "null"), (&own, "'fork-x'"), (&own, &own)];
        for (thread, stream) in rows {
            let home = Home::new();
            let db = family(&home, id, count);
            let name = if table.contains("projection_threads") { "projection_threads" } else { "log" };
            db.execute_batch(&format!("{table}; {}", insert(thread, stream).replace("NAME", name))).unwrap();
            db.execute_batch(&format!("update {name} set note = '{note}' where note = 'word'")).unwrap();
            let reference = format!("t3code:{id}");
            assert!(is_shown(&home, "[[terms]]\nwords = [\"Maple Bay\"]\n", &reference), "the control: {table}");
            if is_shown(&home, TERM, &reference) {
                wrong.push(format!("{count} {table}: {thread} {stream}"));
            }
        }
    };
    let insert = |thread: &str, stream: &str| {
        format!(
            "insert into NAME(thread_id, stream_id, note) values({thread}, {stream}, 'word'); \
             insert into NAME(thread_id, stream_id, note) values('fork-y', 'fork-z', 'nothing')"
        )
    };
    for count in [1, 40] {
        tables.iter().for_each(|table| check("012345", count, table, &insert));
        let made = "create table log(thread_id text, payload text, note text, \
                    stream_id text generated always as (json_extract(payload, '$.s')) virtual)";
        check("012345", count, made, &|thread, stream| {
            format!("insert into NAME(thread_id, payload, note) values({thread}, json_object('s', {stream}), 'word')")
        });
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The word belongs to another conversation, so a table with two ids hides nothing else.
#[test]
fn a_row_about_others_hides_nothing() {
    for count in [1, 40] {
        let home = Home::new();
        let db = family(&home, "root", count);
        db.execute_batch(
            "create table log(thread_id text, stream_id text, note text);
             insert into log values('x', 'y', 'for Juniper Bay'), (null, null, 'for Juniper Bay'), ('root', 'root', 'nothing');",
        )
        .unwrap();
        assert!(is_shown(&home, TERM, "t3code:root"), "{count}");
    }
}

#[test]
fn an_old_title_counts_in_every_column_with_an_id() {
    for (thread, stream) in [("'root'", "'x'"), ("'x'", "'root'"), ("null", "'root'")] {
        for table in ["orchestration_events", "orchestration_v2_events"] {
            let home = Home::new();
            let db = family(&home, "root", 2);
            db.execute_batch(&format!(
                "create table {table}(thread_id text, stream_id text, event_type text, payload_json text);
                 insert into {table} values({thread}, {stream}, 'x', '{{\"title\":\"Payroll\"}}');"
            ))
            .unwrap();
            assert!(is_shown(&home, "titles = [\"no such title\"]\n", "t3code:root"), "the control");
            assert!(!is_shown(&home, TITLES, "t3code:root"), "{table}: {thread} {stream}");
        }
    }
}

fn open(home: &Home, rel: &str) -> rusqlite::Connection {
    let path = home.path(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    rusqlite::Connection::open(path).unwrap()
}

/// Two sessions in the first and in the second layout of OpenCode.
fn opencode(home: &Home, layout: usize) -> rusqlite::Connection {
    let db = open(home, ".local/share/opencode/opencode.db");
    let schema = if layout == 0 {
        "create table session(id text primary key, project_id text, parent_id text, directory text, title text, time_created integer, time_updated integer, time_archived integer);
         create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
         create table part(id text primary key, message_id text, session_id text, time_created integer, time_updated integer, data text);
         create index one on message(session_id); create index two on part(message_id);
         insert into session values('a', 'p', null, '/w/shop', 'One', 1, 1, null), ('b', 'p', null, '/w/shop', 'Two', 1, 1, null);
         insert into message values('m-a', 'a', 1, 1, '{\"role\":\"user\"}'), ('m-b', 'b', 1, 1, '{\"role\":\"user\"}');
         insert into part values('p-a', 'm-a', 'a', 1, 1, '{\"type\":\"text\",\"text\":\"a lantern\"}'),
            ('p-b', 'm-b', 'b', 1, 1, '{\"type\":\"text\",\"text\":\"a lantern\"}');"
    } else {
        "create table session_v2(id text primary key, parent_id, fork_session_id, directory text, title text, time_updated integer, time_archived integer);
         create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
         create table session_part(message_id text, session_id text, ordinal integer, type text, time_created integer, data text, primary key(message_id, ordinal));
         insert into session_v2 values('a', null, null, '/w/shop', 'One', 1, null), ('b', null, null, '/w/shop', 'Two', 1, null);
         insert into session_message values('m-a', 'a', 'user', 1, '{\"text\":\"a lantern\"}'), ('m-b', 'b', 'user', 1, '{\"text\":\"a lantern\"}');"
    };
    db.execute_batch(schema).unwrap();
    db
}

/// A part belongs to the session of its message and to the one that it names itself.
#[test]
fn a_part_belongs_to_the_session_of_its_message_too() {
    let mut wrong = Vec::new();
    for layout in [0, 1] {
        for index in ["", "drop index if exists two"] {
            for (session, hidden) in [("null", "a"), ("''", "a"), ("'b'", "a b"), ("'a'", "a"), ("'gone'", "a")] {
                let home = Home::new();
                let db = opencode(&home, layout);
                db.execute_batch(index).unwrap();
                let data = r#"{"type":"file","filename":"Juniper Bay"}"#;
                let insert = if layout == 0 {
                    format!("insert into part values('p-x', 'm-a', {session}, 2, 2, '{data}')")
                } else {
                    format!("insert into session_part values('m-a', {session}, 7, 'file', 2, '{data}')")
                };
                db.execute_batch(&insert).unwrap();
                for id in ["a", "b"] {
                    let reference = format!("opencode:{id}");
                    assert!(is_shown(&home, "[[terms]]\nwords = [\"Maple Bay\"]\n", &reference), "the control");
                    if is_shown(&home, TERM, &reference) == hidden.contains(id) {
                        wrong.push(format!("{layout} {index:?} {session} {id}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The own table of sessions can also have a column with the id of another one.
#[test]
fn a_session_that_names_another_one_belongs_to_both() {
    let home = Home::new();
    open(&home, ".local/share/goose/sessions/sessions.db")
        .execute_batch(
            "create table sessions(id text primary key, name text, description text, working_dir text, session_id text);
             create table messages(id integer primary key, session_id text, role text, content_json text, created_timestamp integer);
             insert into sessions values('a', 'One', '', '/w/shop', null), ('x', 'Two', 'for Juniper Bay', '/w/shop', 'a');
             insert into messages values(1, 'a', 'user', '[{\"type\":\"text\",\"text\":\"a lantern\"}]', 1);",
        )
        .unwrap();
    open(&home, ".local/share/crush/crush.db")
        .execute_batch(
            "create table sessions(id text primary key, parent_session_id, title text, session_id text);
             create table messages(id text primary key, session_id text, role text, parts text, created_at integer);
             insert into sessions values('a', null, 'One', null), ('x', null, 'for Juniper Bay', 'a');
             insert into messages values('m', 'a', 'user', '[{\"type\":\"text\",\"data\":{\"text\":\"a lantern\"}}]', 1);",
        )
        .unwrap();
    home.config(&format!("[sources.crush]\nroots = [\"{}\"]\n", home.path(".local/share/crush").display()));
    for id in ["goose:a", "crush:a"] {
        assert!(is_shown(&home, "[[terms]]\nwords = [\"Maple Bay\"]\n", id), "the control: {id}");
        assert!(!is_shown(&home, TERM, id), "{id}");
    }
}

/// A row can store the id with an accent in another form than the conversation.
#[test]
fn a_row_counts_however_it_stores_the_accents_in_an_id() {
    let forms = [("caf\u{e9}", "cafe\u{301}"), ("\u{5e9}\u{5b8}\u{5bc}", "\u{5e9}\u{5bc}\u{5b8}")];
    let mut wrong = Vec::new();
    for (one, two) in forms.into_iter().flat_map(|(a, b)| [(a, b), (b, a), (a, a)]) {
        for index in ["", "; create index i on extra(thread_id)"] {
            for count in [1, 40] {
                let home = Home::new();
                let db = family(&home, one, count);
                db.execute_batch(&format!("create table extra(thread_id text, note text){index}")).unwrap();
                db.execute("insert into extra values(?1, 'for Juniper Bay')", [two]).unwrap();
                assert!(is_shown(&home, "[[terms]]\nwords = [\"Maple Bay\"]\n", &format!("t3code:{one}")));
                if is_shown(&home, TERM, &format!("t3code:{one}")) {
                    wrong.push(format!("t3code {one:?} {two:?} {index} {count}"));
                }
            }
        }
        let home = Home::new();
        family(&home, one, 2)
            .execute_batch(&format!(
                "create table orchestration_v2_events(thread_id text, payload_json text);
                 insert into orchestration_v2_events values('{two}', '{{\"title\":\"Payroll\"}}');"
            ))
            .unwrap();
        if is_shown(&home, TITLES, &format!("t3code:{one}")) {
            wrong.push(format!("title {one:?} {two:?}"));
        }
        for layout in [0, 1] {
            let home = Home::new();
            let db = opencode(&home, layout);
            let (session, message) =
                if layout == 0 { ("session", "message") } else { ("session_v2", "session_message") };
            db.execute(&format!("update {session} set id = ?1 where id = 'a'"), [one]).unwrap();
            db.execute(&format!("update {message} set session_id = ?1 where id = 'm-a'"), [one]).unwrap();
            let add = if layout == 0 {
                "insert into message select 'm-x', ?1, 2, 2, '{\"role\":\"user\"}';"
            } else {
                "insert into session_message select 'm-x', ?1, 'user', 2, '{}';"
            };
            db.execute(add, [two]).unwrap();
            let part = if layout == 0 {
                "insert into part values('p-x', 'm-x', '', 2, 2, '{\"a\":\"Juniper Bay\"}')"
            } else {
                "insert into session_part values('m-x', '', 7, 'file', 2, '{\"a\":\"Juniper Bay\"}')"
            };
            db.execute_batch(part).unwrap();
            if is_shown(&home, TERM, &format!("opencode:{one}")) {
                wrong.push(format!("opencode {layout} {one:?} {two:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
