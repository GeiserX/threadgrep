//! What a tool stores about a conversation can be in a list or a database that it
//! shares with others, in a field that no reader uses, or in a text that is not quite
//! valid. All of it counts for the rules, and `search` and `show` agree. All names are
//! invented.

mod common;
use common::{Home, claude, whole_t3};
use serde_json::{Value, json};

const ID: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const WORDS: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
const TITLES: &str = "titles = [\"Juniper Bay\"]\n";
const NAMED: &str = "for Juniper Bay";

fn lines(all: &[Value]) -> String {
    all.iter().map(|v| format!("{v}\n")).collect()
}

fn site() -> (Home, String) {
    let home = Home::new();
    home.write("shop/readme", "");
    home.write("secret/readme", "");
    let folder = home.path("shop").canonicalize().unwrap().display().to_string();
    (home, folder)
}

fn database(home: &Home, path: &str, sql: &str) {
    let path = home.write(path, "");
    rusqlite::Connection::open(path).unwrap().execute_batch(sql).unwrap();
}

/// Whether a search finds it. `show` must give the same answer.
fn is_shown(home: &Home, id: &str, args: &[&str], more: Value) -> bool {
    let args = [&["--set", "sources.t3code.enabled=false"], args].concat();
    let mut search = json!({"queries": ["lantern"], "limit": 100, "subagents": true});
    search.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let v = home.serve(&args, json!({"version": 1, "search": search}).to_string().as_bytes()).0;
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{id}: {v:#}"));
    let is_found = all.iter().any(|c| c["ref"] == id);
    let show = json!({"version": 1, "show": {"ref": id, "before": 100, "after": 100}});
    let (shown, code) = home.serve(&args, show.to_string().as_bytes());
    assert_eq!(is_found, code == 0, "{id} {args:?}: search and show agree: {shown:#}");
    is_found
}

fn cline_task(home: &Home, folder: &str, item: Value) {
    let at = ".cline/data/tasks/1893578400000";
    let said = json!([{"ts": 1893578400000i64, "type": "say", "say": "text", "text": "a lantern"}]);
    home.write(&format!("{at}/ui_messages.json"), said.to_string());
    let mut entry =
        json!({"id": "1893578400000", "ts": 1893578400000i64, "task": "Cart", "cwdOnTaskInitialization": folder});
    entry.as_object_mut().unwrap().extend(item.as_object().unwrap().clone());
    home.write(".cline/data/state/taskHistory.json", json!([entry]).to_string());
}

/// A session that goes on with a task from before the rewrite of Cline.
fn cline_session(home: &Home, folder: &str) {
    let told = "Warning: this is a legacy conversation, which means tool names may have changed. A lantern";
    let said =
        json!([{"id": "m1", "role": "user", "ts": 1893578400000i64, "content": [{"type": "text", "text": told}]}]);
    let at = ".cline/data/sessions/1893578400000/1893578400000";
    let session = json!({"version": 1, "sessionId": "1893578400000", "messages": said});
    home.write(&format!("{at}.messages.json"), session.to_string());
    home.write(&format!("{at}.json"), json!({"cwd": folder}).to_string());
}

fn codex(home: &Home, folder: &str) {
    let content = json!([{"type": "input_text", "text": "a lantern"}]);
    let all = [
        json!({"type": "session_meta", "payload": {"id": ID, "cwd": folder}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": content}}),
    ];
    home.write(&format!(".codex/sessions/rollout-2030-01-02T10-00-00-{ID}.jsonl"), lines(&all));
}

fn continued(home: &Home, folder: &str, entry: Value) {
    let said = json!({"message": {"role": "user", "content": "a lantern"}, "contextItems": []});
    let session = json!({"sessionId": "s1", "title": "Cart", "workspaceDirectory": folder, "history": [said]});
    home.write(".continue/sessions/s1.json", session.to_string());
    let mut all = json!({"sessionId": "s1", "title": "Cart", "dateCreated": "1893578400000"});
    all.as_object_mut().unwrap().extend(entry.as_object().unwrap().clone());
    home.write(".continue/sessions/sessions.json", json!([{"sessionId": "s0", "title": "x"}, all]).to_string());
}

fn zed(home: &Home, folder: &str, set: &str) {
    let thread = json!({"title": "Cart", "messages": [{"User": {"id": "u1", "content": [{"Text": "a lantern"}]}}],
        "updated_at": "2030-01-02T10:00:00Z", "version": "0.3.0"});
    let at = ".local/share/zed";
    database(
        home,
        &format!("{at}/threads/threads.db"),
        &format!(
            "create table threads(id text primary key, summary text not null, updated_at text not null,
               data_type text not null, data blob not null, parent_id text, folder_paths text, folder_paths_order text);
             insert into threads values('z1', 'Cart', '2030-01-02T10:00:00+00:00', 'json', '{thread}', null, '{folder}', '0');"
        ),
    );
    database(
        home,
        &format!("{at}/db/0-stable/db.sqlite"),
        &format!(
            "create table sidebar_threads(thread_id blob primary key, session_id text, title text not null, archived integer,
               folder_paths text, folder_paths_order text, title_override text, remote_connection text);
             insert into sidebar_threads values(x'01', 'z1', 'Cart', 0, '{folder}', '0', null, null),
               (x'02', 'z2', 'Other', 0, '{folder}', '0', null, null);
             update sidebar_threads set {set} where session_id = 'z1';"
        ),
    );
}

fn custom(home: &Home, folder: &str, extra: &str) {
    home.config(
        "[custom.notes]\nkind = \"sqlite\"\nroots = [\"~/notes.db\"]\nroles = { user = [\"me\"], assistant = [] }\n\
         query = \"select id, folder, role, text, extra from notes\"\n",
    );
    database(home, "notes.db", "create table notes(id text, folder text, role text, text text, extra text)");
    let db = rusqlite::Connection::open(home.path("notes.db")).unwrap();
    db.execute("insert into notes values('n1', ?1, 'me', 'a lantern', ?2)", [folder, extra]).unwrap();
}

#[test]
fn every_text_about_a_conversation_counts_wherever_it_is() {
    type Put = fn(&Home, &str, &str);
    let cases: [(&str, &str, &str, Put); 13] = [
        ("cline, a field of the list", "cline:1893578400000", WORDS, |h, f, t| cline_task(h, f, json!({"odd": t}))),
        ("cline, a title in the list", "cline:1893578400000", TITLES, |h, f, t| cline_task(h, f, json!({"task": t}))),
        ("cline, the old task of a session", "cline:1893578400000", WORDS, |h, f, t| {
            cline_task(h, f, json!({}));
            cline_session(h, f);
            h.write(
                ".cline/data/tasks/1893578400000/history_item.json",
                json!({"id": "1893578400000", "cwdOnTaskInitialization": f, "odd": t}).to_string(),
            );
        }),
        ("cline, the title of the old task", "cline:1893578400000", TITLES, |h, f, t| {
            cline_task(h, f, json!({"task": t}));
            cline_session(h, f);
        }),
        ("codex, a field of the index", &format!("codex:{ID}").leak()[..], WORDS, |h, f, t| {
            codex(h, f);
            h.write(".codex/session_index.jsonl", lines(&[json!({"id": ID, "thread_name": "Cart", "odd": t})]));
        }),
        ("continue, a field of the list", "continue:s1", WORDS, |h, f, t| continued(h, f, json!({"odd": t}))),
        ("continue, a title in the list", "continue:s1", TITLES, |h, f, t| continued(h, f, json!({"title": t}))),
        ("zed, a column of the sidebar", "zed:z1", WORDS, |h, f, t| zed(h, f, &format!("remote_connection = '{t}'"))),
        ("zed, a title in the sidebar", "zed:z1", TITLES, |h, f, t| zed(h, f, &format!("title = '{t}'"))),
        ("zed, a word in a title of the sidebar", "zed:z1", WORDS, |h, f, t| zed(h, f, &format!("title = '{t}'"))),
        ("goose, a title that only the old file has", "goose:g1", TITLES, |h, f, t| {
            database(
                h,
                ".local/share/goose/sessions/sessions.db",
                &format!(
                    "create table sessions(id text primary key, description text not null default '', working_dir text not null);
                     create table messages(id integer primary key, session_id text, role text, content_json text, created_timestamp integer);
                     insert into sessions values('g1', 'Cart', '{f}');
                     insert into messages values(1, 'g1', 'user', '[{{\"type\":\"text\",\"text\":\"a lantern\"}}]', 1893456000);"
                ),
            );
            let head = json!({"working_dir": f, "description": t, "message_count": 1});
            h.write(".local/share/goose/sessions/g1.jsonl", lines(&[head]));
        }),
        ("a text that is almost JSON", "notes:n1", WORDS, |h, f, t| {
            custom(h, f, &format!(r#"{{"x":"{}\q"}}"#, t.replace("niper", r"\niper")))
        }),
        ("a text with a raw line break", "notes:n1", WORDS, |h, f, t| {
            custom(h, f, &format!("{{\"x\":\"{}\n\"}}", t.replace("niper", r"\niper")))
        }),
    ];
    let mut wrong = vec![];
    for (what, id, rule, put) in cases {
        for (text, is_named) in [("for nobody", false), (NAMED, true)] {
            let (home, folder) = site();
            put(&home, &folder, text);
            let list = home.write("exclude.toml", rule).display().to_string();
            assert!(is_shown(&home, id, &[], json!({})), "the control: {what}");
            if is_shown(&home, id, &["--exclude-file", &list], json!({})) == is_named {
                wrong.push(format!("{what}: {}", if is_named { "shown" } else { "hidden without the word" }));
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn a_session_of_cline_also_ran_in_the_folder_of_its_old_task() {
    let (home, folder) = site();
    cline_task(&home, &folder, json!({}));
    cline_session(&home, &folder);
    let rules = ["--only-under", &folder];
    assert!(is_shown(&home, "cline:1893578400000", &rules, json!({})), "the control");
    cline_task(&home, &folder.replace("shop", "secret"), json!({}));
    assert!(!is_shown(&home, "cline:1893578400000", &rules, json!({})));
}

#[test]
fn a_bare_list_of_a_subagent_belongs_to_its_session() {
    let (home, folder) = site();
    let at = ".cline/data/sessions/1893578400000";
    let said = json!([{"id": "m1", "role": "user", "ts": 1893578400000i64, "content": [{"type": "text", "text": "a lantern"}]}]);
    home.write(&format!("{at}/worker.messages.json"), said.to_string());
    home.write(&format!("{at}/1893578400000.messages.json"), said.to_string().replace("a lantern", NAMED));
    home.write(&format!("{at}/1893578400000.json"), json!({"cwd": folder}).to_string());
    let id = "cline:1893578400000__worker";
    assert!(is_shown(&home, id, &[], json!({})), "the control");
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "subagents": false}}).to_string();
    let v = home.serve(&["--set", "sources.t3code.enabled=false"], ask.as_bytes()).0;
    assert!(!v.to_string().contains("worker"), "{v:#}");
    let list = home.write("exclude.toml", WORDS).display().to_string();
    assert!(!is_shown(&home, id, &["--exclude-file", &list], json!({})));
}

/// The number of refused conversations would tell when each of them changed.
#[test]
fn a_date_does_not_change_the_number_of_refused_conversations() {
    let (home, folder) = site();
    zed(&home, &folder.replace("shop", "secret"), "archived = 0");
    home.claude("ok", &folder, &["a lantern"]);
    let count = |since: i64| {
        let ask = json!({"version": 1, "search": {"queries": ["lantern"], "since": since}}).to_string();
        let args = ["--set", "sources.t3code.enabled=false", "--set", "serve.totals=true", "--only-under", &folder];
        home.serve(&args, ask.as_bytes()).0["search"]["searched"].clone()
    };
    let early = count(1861920000000);
    assert!(early.to_string().contains("outside"), "{early:#}");
    assert_eq!(early["outside_folder"], 1, "{early:#}");
    assert_eq!(count(1906502400000)["outside_folder"], 1);
}

/// One conversation with a message of each kind that an option hides. What `show`
/// prints is what a search finds, with every option.
#[test]
fn search_and_show_hide_the_same_messages() {
    let (home, folder) = site();
    whole_t3(&home, "human").execute("update projection_projects set workspace_root = ?1", [&folder]).unwrap();
    let line = |kind: &str, text: &str, more: Value| {
        let mut v: Value = serde_json::from_str(&claude(&folder, &[text])).unwrap();
        v["type"] = json!(kind);
        v["message"]["role"] = json!(kind);
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    };
    let result = json!({"message": {"role": "user", "content": [{"type": "tool_result", "content": "a harbour"}]}});
    let all = [
        line("user", "a lantern", json!({})),
        // The thread in T3 Code says that an agent wrote this one.
        line("user", "Submarine from another agent", json!({})),
        line("user", "x", result),
        line("user", "<system-reminder>a compass</system-reminder>", json!({})),
        line("assistant", "a windmill", json!({"isSidechain": true})),
        line("user", "an orchard for Juniper Bay", json!({})),
        line("assistant", "a violin", json!({})),
    ];
    home.write(".claude/projects/p/s1.jsonl", lines(&all));
    let hide = home.write("hide.toml", format!("{WORDS}hide = \"messages\"\n")).display().to_string();
    let other = home.write("other.toml", WORDS.replace("Juniper", "Maple")).display().to_string();
    let options: [&[&str]; 11] = [
        &[],
        &["--no-hidden"],
        &["--no-subagents"],
        &["--no-archive", "--no-hidden"],
        &["--only-source", "claude", "--no-hidden"],
        &["--only-source", "claude", "--exclude-file", &hide],
        &["--no-hidden", "--no-subagents"],
        &["--strict", "--no-hidden"],
        &["--exclude-file", &other, "--no-hidden"],
        &["--exclude-file", &hide],
        &["--exclude-file", &hide, "--no-hidden", "--no-subagents", "--only-under", &folder],
    ];
    let mut wrong = vec![];
    for args in options {
        for hidden in [false, true] {
            let show =
                json!({"version": 1, "show": {"ref": "claude:s1", "before": 100, "after": 100, "hidden": hidden}});
            let shown = home.serve(args, show.to_string().as_bytes()).0;
            let shown: Vec<String> = shown["show"]["messages"]
                .as_array()
                .unwrap_or_else(|| panic!("{args:?}: {shown:#}"))
                .iter()
                .map(|m| m["text"].as_str().unwrap().to_lowercase())
                .collect();
            for word in ["lantern", "submarine", "harbour", "compass", "windmill", "orchard", "violin"] {
                // `show` always has the messages of subagents, unless the option forbids them.
                let search = json!({"queries": [word], "hidden": hidden, "subagents": true, "role": "any"});
                let v = home.serve(args, json!({"version": 1, "search": search}).to_string().as_bytes()).0;
                let found = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{args:?}: {v:#}"));
                // The thread and its session are one, and either can stand for both.
                let own =
                    found.iter().filter(|c| c["ref"] == "claude:s1" || c["also"].to_string().contains("claude:s1"));
                let is_found = own
                    .flat_map(|c| c["hits"].as_array().unwrap())
                    .any(|h| h["text"].to_string().to_lowercase().contains(word));
                if is_found != shown.iter().any(|t| t.contains(word)) {
                    wrong.push(format!("{word} {args:?} hidden: {hidden}: found: {is_found}"));
                }
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
}
