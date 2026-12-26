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
