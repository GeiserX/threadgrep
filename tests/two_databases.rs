//! Two databases of one tool, where only the second one has a blocked word about a
//! conversation of the first one. All names are invented.

mod common;
use common::Home;
use serde_json::json;

const RULES: &str = "[[terms]]\nwords = [\"Juniper Bay\"]";

struct Tool {
    id: &'static str,
    /// Where the first and the second database are.
    paths: [&'static str; 2],
    config: &'static str,
    schema: &'static str,
    /// The conversation, without anything that was said.
    session: &'static str,
    /// A message that holds `WORDS`.
    message: &'static str,
}

const TOOLS: [Tool; 5] = [
    Tool {
        id: "opencode:s1",
        paths: [".local/share/opencode/opencode.db", ".local/share/opencode/opencode-dev.db"],
        config: "",
        schema: "create table session(id text primary key, project_id text, parent_id text, slug text, directory text,
              title text, version text, time_created integer, time_updated integer, time_archived integer);
            create table message(id text primary key, session_id text, time_created integer, time_updated integer, data text);
            create table part(id text primary key, message_id text, session_id text, time_created integer,
              time_updated integer, data text);",
        session: "insert into session values('s1','global',null,'x','/w/shop','Cart','1',1893456000000,1893456000000,null)",
        message: r#"insert into message values('ID','s1',1893456000000,1893456000000,'{"role":"user","time":{"created":1893456000000}}');
            insert into part values('p-ID','ID','s1',1,1,'{"type":"text","text":"WORDS"}')"#,
    },
    Tool {
        id: "goose:s1",
        paths: [".local/share/goose/sessions/sessions.db", "second/sessions/sessions.db"],
        config: "[sources.goose]\nroots = [\"~/second\"]\n",
        schema: "create table sessions(id text primary key, description text not null default '', working_dir text not null,
              created_at timestamp default current_timestamp, updated_at timestamp default current_timestamp,
              schedule_id text, recipe_json text);
            create table messages(id integer primary key autoincrement, session_id text, role text not null,
              content_json text not null, created_timestamp integer not null, timestamp timestamp, tokens integer);",
        session: "insert into sessions(id, description, working_dir) values('s1', 'Cart', '/w/shop')",
        message: r#"insert into messages(session_id, role, content_json, created_timestamp)
            values('s1', 'user', '[{"type":"text","text":"WORDS"}]', 1893456000)"#,
    },
    Tool {
        id: "zed:s1",
        paths: [".local/share/zed/threads/threads.db", "second/threads/threads.db"],
        config: "[sources.zed]\nroots = [\"~/second\"]\n",
        schema: "create table threads(id text primary key, summary text not null, updated_at text not null,
            data_type text not null, data blob not null);",
        session: "",
        message: r#"insert into threads values('s1', 'Cart', '2030-01-02T10:00:00+00:00', 'json', cast('{"version":"0.3.0",
            "title":"Cart","messages":[{"User":{"id":"m1","content":[{"Text":"WORDS"}]}}],"updated_at":"2030-01-02T10:00:00Z"}' as blob))"#,
    },
    Tool {
        id: "crush:s1",
        paths: ["first/crush.db", "second/crush.db"],
        config: "[sources.crush]\nroots = [\"~/first\", \"~/second\"]\n",
        schema: "create table sessions(id text primary key, parent_session_id text, title text not null,
              message_count integer not null default 0, updated_at integer not null, created_at integer not null);
            create table messages(id text primary key, session_id text not null, role text not null,
              parts text not null default '[]', model text, created_at integer not null, updated_at integer not null,
              finished_at integer);",
        session: "insert into sessions values('s1', null, 'Cart', 1, 1893456000, 1893456000)",
        message: r#"insert into messages values('ID', 's1', 'user', '[{"type":"text","data":{"text":"WORDS"}}]', null, 1893456000, 1893456000, null)"#,
    },
    Tool {
        id: "notes:s1",
        paths: ["notes/a.db", "notes/b.db"],
        config: "[custom.notes]\nkind = \"sqlite\"\nroots = [\"~/notes\"]\nroles = { user = [\"me\"], assistant = [] }
query = \"select chat as id, who as role, said as text from notes\"\n",
        schema: "create table notes(chat text, who text, said text);",
        session: "",
        message: "insert into notes values('s1', 'me', 'WORDS')",
    },
];

fn is_shown(home: &Home, tool: &Tool) -> bool {
    let list = home.write("exclude.toml", RULES).display().to_string();
    let search = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100, "subagents": true}});
    let (v, _) = home.serve(&["--exclude-file", &list], search.to_string().as_bytes());
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    // Two different records with one id get a mark behind it.
    let found = all.iter().find_map(|c| c["ref"].as_str().filter(|id| id.starts_with(tool.id)));
    let show =
        json!({"version": 1, "show": {"ref": found.unwrap_or(tool.id), "before": 100, "after": 100, "hidden": true}});
    let shown = home.serve(&["--exclude-file", &list], show.to_string().as_bytes()).1 == 0;
    assert_eq!(found.is_some(), shown, "{}: search and show agree: {v:#}", tool.id);
    shown
}

#[test]
fn a_word_in_the_second_database_hides_the_conversation_of_the_first() {
    let mut wrong = vec![];
    for tool in &TOOLS {
        for (what, words, with_session, is_open) in [
            ("nothing", None, false, true),
            ("another word", Some("a note for Maple Bay"), true, true),
            ("the word", Some("a note for Juniper Bay"), true, false),
            ("the word without a record of the conversation", Some("a note for Juniper Bay"), false, false),
        ] {
            let home = Home::new();
            home.config(tool.config);
            for (i, path) in tool.paths.iter().enumerate() {
                std::fs::create_dir_all(home.path(path).parent().unwrap()).unwrap();
                let db = rusqlite::Connection::open(home.path(path)).unwrap();
                db.execute_batch(tool.schema).unwrap();
                let words = if i == 0 { Some("a lantern") } else { words };
                if i == 0 || with_session {
                    db.execute_batch(tool.session).unwrap();
                }
                if let Some(words) = words {
                    db.execute_batch(&tool.message.replace("WORDS", words).replace("ID", &format!("m{i}"))).unwrap();
                }
            }
            if is_shown(&home, tool) != is_open {
                wrong.push(format!("{}: {what}", tool.id));
            }
        }
    }
    assert_eq!(wrong, [""; 0]);
}

const T3: &str = "create table projection_projects(project_id text primary key, workspace_root text);
    create table orchestration_v2_projection_threads(thread_id text primary key, project_id text,
        title text, archived_at text, deleted_at text, payload_json text);
    create table orchestration_v2_projection_messages(message_id text primary key, thread_id text,
        role text, created_at text, payload_json text);
    create table orchestration_v2_projection_provider_threads(thread_id text, driver text, payload_json text);";

/// Records that are equal in score, time and id come from several databases, which are read at
/// the same time. The same search gives the same answer each time, in the same order.
#[test]
fn equal_records_are_always_in_the_same_order() {
    let home = Home::new();
    let roots = ["a", "b", "c", "d"];
    home.config(&format!("[sources.t3code]\nroots = {:?}\n", roots.map(|root| format!("~/{root}"))));
    for root in roots {
        let path = home.path(root).join("userdata/statev2.sqlite");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(T3).unwrap();
        db.execute("insert into projection_projects values('p', ?1)", [format!("/w/{root}")]).unwrap();
        for id in 0..8 {
            let id = format!("t{id}");
            let sql = "insert into orchestration_v2_projection_threads values(?1, 'p', 'cart', null, null, '{}')";
            db.execute(sql, [&id]).unwrap();
            // In two of them it starts with the same message, so these are one conversation.
            let text = json!({"text": format!("a lantern {}", if root < "c" { "in" } else { root })}).to_string();
            let sql = "insert into orchestration_v2_projection_messages
                 values(?1, ?1, 'user', '2030-01-02T10:00:00Z', ?2)";
            db.execute(sql, [&id, &text]).unwrap();
        }
    }
    let list = home.write("exclude.toml", RULES).display().to_string();
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 9}}).to_string();
    let checked: &[&str] = &["--exclude-file", &list];
    for args in [&[][..], checked] {
        let first = home.serve_raw(args, ask.as_bytes()).out;
        assert_eq!(first.matches("a lantern").count(), 9, "{first}");
        for _ in 0..40 {
            assert_eq!(home.serve_raw(args, ask.as_bytes()).out, first, "{args:?}");
        }
    }
}

/// Two databases have a thread with the same id, for the same session. What a rule takes away
/// in one of them, the session does not show from the other one.
#[test]
fn a_title_that_one_database_withholds_is_not_shown_from_the_other() {
    const SESSION: &str = "00000000-aaaa-4bbb-8ccc-000000000001";
    let list = "[[terms]]\nhide = \"messages\"\nwords = [\"Juniper Bay\"]\nexcept_folders = [\"/w/open\"]\n";
    let in_shut = ("/w/shut", "Juniper Bay velvet");
    // The other database: the same title without the rule, and a folder with the word.
    for (other, is_control) in [
        (("/w/open", "Juniper Bay velvet"), false),
        (("/w/juniper-bay", "velvet"), false),
        (("/w/open", "velvet"), true),
    ] {
        for (first, bigger) in (0..4).map(|i| (i & 1, i >> 1)) {
            let home = Home::new();
            home.config("[sources.t3code]\nroots = [\"~/second\"]\n");
            home.claude(SESSION, "/w/open", &["a lantern"]);
            for (i, folder) in [".t3", "second"].into_iter().enumerate() {
                let path = home.path(folder).join("userdata/statev2.sqlite");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let db = rusqlite::Connection::open(path).unwrap();
                db.execute_batch(T3).unwrap();
                let (folder, title) = if i == first && !is_control { in_shut } else { other };
                db.execute("insert into projection_projects values('p', ?1)", [folder]).unwrap();
                let sql = "insert into orchestration_v2_projection_threads values('t', 'p', ?1, null, null, '{}')";
                db.execute(sql, [title]).unwrap();
                let native = json!({"nativeThreadRef": {"nativeId": SESSION}}).to_string();
                let sql = "insert into orchestration_v2_projection_provider_threads values('t', 'claudeAgent', ?1)";
                db.execute(sql, [native]).unwrap();
                if i == bigger {
                    db.execute_batch("create table filler as select zeroblob(100000)").unwrap();
                }
            }
            let list = home.write("exclude.toml", list).display().to_string();
            let ask = |ask: serde_json::Value| {
                home.serve(&["--exclude-file", &list], ask.to_string().as_bytes()).0.to_string()
            };
            for ask in [
                ask(json!({"version": 1, "search": {"queries": ["lantern"]}})),
                ask(json!({"version": 1, "show": {"ref": format!("claude:{SESSION}")}})),
            ] {
                assert!(ask.contains("a lantern"), "{other:?}, {first} withholds, {bigger} is bigger: {ask}");
                assert_eq!(
                    ask.contains("velvet"),
                    is_control,
                    "{other:?}, {first} withholds, {bigger} is bigger: {ask}"
                );
            }
        }
    }
}

/// Two databases of T3 Code run the same session, and only one of them knows that
/// another agent wrote a turn. Neither the order nor the size of the files counts.
#[test]
fn a_turn_that_one_database_knows_as_injected_is_hidden() {
    const SESSION: &str = "00000000-aaaa-4bbb-8ccc-000000000001";
    let mut wrong = vec![];
    for (knows, bigger, with_list) in (0..8).map(|i| (i & 1, i >> 1 & 1, i >> 2 == 1)) {
        let home = Home::new();
        home.config("[sources.t3code]\nroots = [\"~/second\"]\n");
        home.claude(SESSION, "/w/open", &["a lantern", "yes", "some wool"]);
        for (i, folder) in [".t3", "second"].into_iter().enumerate() {
            let path = home.path(folder).join("userdata/statev2.sqlite");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let db = rusqlite::Connection::open(path).unwrap();
            db.execute_batch(T3).unwrap();
            db.execute("insert into projection_projects values('p', '/w/open')", []).unwrap();
            let sql = "insert into orchestration_v2_projection_threads values(?1, 'p', 'cart', null, null, '{}')";
            db.execute(sql, [format!("t-{i}")]).unwrap();
            let native = json!({"nativeThreadRef": {"nativeId": SESSION}}).to_string();
            let sql = "insert into orchestration_v2_projection_provider_threads values(?1, 'claudeAgent', ?2)";
            db.execute(sql, [format!("t-{i}"), native]).unwrap();
            if i == knows {
                let sql = "insert into orchestration_v2_projection_messages
                     values('m', ?1, 'user', '2030-01-02T10:00:00Z', ?2)";
                let turn = json!({"text": "a lantern", "createdBy": "agent"}).to_string();
                db.execute(sql, [format!("t-{i}"), turn]).unwrap();
            }
            if i == bigger {
                db.execute_batch("create table filler as select zeroblob(100000)").unwrap();
            }
        }
        let list = home.write("exclude.toml", RULES).display().to_string();
        let args = if with_list { vec!["--no-hidden", "--exclude-file", &list] } else { vec!["--no-hidden"] };
        let ask = |ask: serde_json::Value| home.serve(&args, ask.to_string().as_bytes()).0.to_string();
        let search = |word: &str| ask(json!({"version": 1, "search": {"queries": [word]}}));
        assert!(search("wool").contains("some wool"));
        let show = ask(json!({"version": 1, "show": {"ref": format!("claude:{SESSION}"), "before": 9, "after": 9}}));
        assert!(show.contains("some wool"), "{show}");
        for (what, answer) in [("search", search("lantern")), ("show", show)] {
            if answer.contains("a lantern") {
                wrong.push(format!("{what}: database {knows} knows it, {bigger} is bigger, list: {with_list}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
