//! Two databases of T3 Code can have the same thread, each with another title, folder and
//! mark. What is shown of it does not depend on which one is larger, or on how somebody asks.
#![cfg(unix)]

mod common;

use common::Home;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The same thread in both databases. It runs a session of Claude Code.
fn thread(home: &Home, at: &str, name: &str, relation: &str, padding: usize) {
    let folder = home.path(&format!("w/{name}")).canonicalize().unwrap();
    let folder = folder.display();
    let db = Connection::open(home.write(&format!("{at}/userdata/statev2.sqlite"), "")).unwrap();
    db.execute_batch(&format!(
        r#"create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
        create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text, created_at text, payload_json text);
        create table orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text, driver text, payload_json text);
        create table projection_projects(project_id text, workspace_root text);
        create table other(text);
        insert into projection_projects values('p', '{folder}');
        insert into orchestration_v2_projection_threads values('t', 'p', 'Cart {name}', null, null, '{{"lineage":{{"relationshipToParent":"{relation}"}}}}');
        insert into orchestration_v2_projection_messages values('m', 't', 'user', '2030-01-02T10:00:00.000Z', '{{"text":"a lantern","createdBy":"user"}}');
        insert into orchestration_v2_projection_provider_threads values('x', 't', 'claudeAgent', '{{"nativeThreadRef":{{"nativeId":"s"}}}}');"#
    ))
    .unwrap();
    db.execute("insert into other values(?1)", ["x".repeat(padding)]).unwrap();
}

/// What each way to ask says about both conversations.
fn labels(home: &Home) -> BTreeMap<String, Vec<String>> {
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let under = home.path("w").display().to_string();
    let base = home.path("").canonicalize().unwrap().display().to_string();
    let index = format!("serve.index={}", home.path("index").display());
    let about = |c: &Value| {
        ["ref", "title", "folder", "subagent", "archived", "link"]
            .map(|k| format!("{k}: {}", c[k]))
            .join(", ")
            .replace(&base, "")
    };
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let rules =
        [&[][..], &["--exclude-file", &list], &["--hide-parents"], &["--only-under", &under], &["--no-archive"]];
    for rules in rules {
        for more in [&[][..], &["--set", &index], &["--set", &index], &["--set", "search.threads=1"]] {
            let ask = |ask: Value| home.serve(&[rules, more].concat(), ask.to_string().as_bytes()).0;
            let way = format!("{rules:?} {more:?}").replace(&home.path("").display().to_string(), "");
            for (what, word) in [("search thread", "lantern"), ("search session", "shovel")] {
                let search = json!({"queries": [word], "subagents": true});
                let found = ask(json!({"version": 1, "search": search}));
                let all = found["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{way}: {found}"));
                let all: Vec<String> = all.iter().map(about).collect();
                out.entry(format!("{what}: {all:#?}")).or_default().push(way.clone());
            }
            for (what, id) in [("show thread", "t3code:t"), ("show session", "claude:s")] {
                let shown = ask(json!({"version": 1, "show": {"ref": id}}));
                let all = if shown["show"].is_null() { shown.to_string() } else { about(&shown["show"]) };
                out.entry(format!("{what}: {all}")).or_default().push(way.clone());
            }
        }
    }
    out
}

#[test]
fn a_thread_in_two_databases_has_one_label() {
    let roots = [["a", "b"], ["b", "a"]];
    let paddings = [[0, 0], [100_000, 0], [0, 100_000]];
    let homes = roots.map(|roots| {
        paddings.map(|padding| {
            let home = Home::new();
            ["one", "two", "session"].iter().for_each(|f| std::fs::create_dir_all(home.path("w").join(f)).unwrap());
            thread(&home, "a", "one", "subagent", padding[0]);
            thread(&home, "b", "two", "root", padding[1]);
            home.claude("s", home.path("w/session").canonicalize().unwrap().to_str().unwrap(), &["a shovel"]);
            let paths = roots.map(|r| home.path(r).display().to_string());
            home.config(&format!("[sources.t3code]\nroots = {paths:?}\n"));
            (padding, home)
        })
    });
    // The index learns only from files that did not change for a while.
    std::thread::sleep(std::time::Duration::from_millis(2300));
    let mut wrong = Vec::new();
    for (roots, homes) in roots.iter().zip(&homes) {
        let mut all: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let found = std::thread::scope(|s| {
            homes
                .each_ref()
                .map(|(padding, home)| (padding, s.spawn(|| labels(home))))
                .map(|(p, t)| (p, t.join().unwrap()))
        });
        for (padding, labels) in found {
            for (label, ways) in labels {
                all.entry(label).or_default().extend(ways.into_iter().map(|way| format!("{padding:?} {way}")));
            }
        }
        // One for each question.
        if all.len() != 4 {
            wrong.push((roots, all));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A copy in the archive is the first one by its path, and it is not taken for that.
#[test]
fn an_archived_file_does_not_take_the_place_of_the_present_one() {
    let home = Home::new();
    let id = "00000000-0000-4000-8000-000000000001";
    let said = |text: &str| {
        let meta = json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w", "originator": "codex_cli", "source": "cli"}});
        let content = json!([{"type": "input_text", "text": text}]);
        let line = json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": content}});
        format!("{meta}\n{line}\n")
    };
    let name = format!("rollout-2030-01-02T10-00-00-{id}.jsonl");
    home.write(&format!(".codex/sessions/2030/01/02/{name}"), said("a lantern in the harbor"));
    home.write(&format!(".codex/archived_sessions/{name}"), said("a cart"));
    let shown = home.serve(&[], json!({"version": 1, "show": {"ref": format!("codex:{id}")}}).to_string().as_bytes()).0;
    assert_eq!(shown["show"]["title"], "a lantern in the harbor", "{shown}");
    assert_eq!(shown["show"]["archived"], false, "{shown}");
}
