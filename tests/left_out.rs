//! What somebody leaves out of a search stays out, whatever tool or file it also comes from.
//! All names are invented.

mod common;
use common::{Home, claude, whole_t3};
use serde_json::{Value, json};

const A: &str = "0190a000-0000-7000-8000-000000000001";
const B: &str = "0190a000-0000-7000-8000-000000000002";
const C: &str = "0190a000-0000-7000-8000-000000000003";
const D: &str = "0190a000-0000-7000-8000-000000000004";

fn refs(v: &Value) -> Vec<&str> {
    v["conversations"].as_array().unwrap().iter().map(|c| c["ref"].as_str().unwrap()).collect()
}

/// What a search, a list of the newest ones and a search on a computer with rules find.
fn found(home: &Home, leave_out: &str, query: &str) -> Vec<String> {
    let of = |args: &[&str]| {
        let v = home.json(&[&["--set", leave_out], args].concat());
        refs(&v).iter().map(|r| format!("{}: {r}", args.join(" "))).collect::<Vec<_>>()
    };
    let (name, list) = leave_out.strip_prefix("search.").unwrap().split_once('=').unwrap();
    let list: Value = serde_json::from_str(list).unwrap();
    home.write("rules.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    let rules = home.path("rules.toml").display().to_string();
    let mut asked = json!({"version": 1, "search": {"queries": [query], "subagents": true}});
    asked["search"][name] = list;
    let (answer, _) = home.serve(&["--exclude-file", &rules], asked.to_string().as_bytes());
    let served = refs(&answer["search"]).iter().map(|r| format!("serve: {r}")).collect();
    [
        of(&[query]),
        of(&[query, "--subagents"]),
        of(&["recent", "--subagents"]),
        of(&[query, "--source", "claude", "--source", "codex"]),
        served,
    ]
    .concat()
}

const NOTHING: &str = "search.exclude_conversations=[]";

fn codex(home: &Home, id: &str, parent: Option<&str>, said: &str) {
    let mut meta = json!({"id": id, "cwd": "/w/shop"});
    if let Some(parent) = parent {
        meta["source"] = json!({"subagent": {"thread_spawn": {"parent_thread_id": parent, "depth": 1}}});
    }
    let said = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": said}]});
    let time = "2030-01-02T10:00:00.000Z";
    let lines = [("session_meta", meta), ("response_item", said)]
        .map(|(kind, payload)| json!({"timestamp": time, "type": kind, "payload": payload}).to_string() + "\n");
    home.write(&format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{id}.jsonl"), lines.concat());
}

/// T3 Code ran the session, and a search shows both as one.
#[test]
fn each_name_of_a_conversation_leaves_out_all_of_it() {
    let home = Home::new();
    whole_t3(&home, "human");
    home.claude("s1", "/work/shop", &["Why is the cart empty after login?"]);
    assert!(!found(&home, NOTHING, "cart").is_empty(), "the control");
    for name in ["t3code:t1", "claude:s1"] {
        let leave_out = format!("search.exclude_conversations=[\"{name}\"]");
        assert_eq!(found(&home, &leave_out, "cart"), [""; 0], "{name}");
    }
}

#[test]
fn what_a_subagent_started_is_left_out_with_the_conversation() {
    let home = Home::new();
    codex(&home, A, None, "plan the trip");
    codex(&home, B, Some(A), "ask somebody");
    codex(&home, C, Some(B), "ask once more");
    codex(&home, D, Some(C), "find the lantern");
    assert!(!found(&home, NOTHING, "lantern").is_empty(), "the control");
    let leave_out = format!("search.exclude_conversations=[\"codex:{A}\"]");
    assert_eq!(found(&home, &leave_out, "lantern"), [""; 0]);
}

/// The session of a subagent in T3 Code does not know who started it. Its thread does.
#[test]
fn the_session_of_a_subagent_is_left_out_with_the_conversation() {
    let home = Home::new();
    let db = whole_t3(&home, "human");
    db.execute_batch(
        r#"insert into orchestration_v2_projection_threads values('t3','p1','Sub',null,null,
            '{"lineage":{"relationshipToParent":"subagent","parentThreadId":"t1"}}');
        insert into orchestration_v2_projection_provider_threads values('y','t3','claudeAgent',
            '{"nativeThreadRef":{"nativeId":"s2"}}');"#,
    )
    .unwrap();
    home.claude("s2", "/work/shop", &["find the lantern"]);
    assert!(!found(&home, NOTHING, "lantern").is_empty(), "the control");
    assert_eq!(found(&home, "search.exclude_conversations=[\"t3code:t1\"]", "lantern"), [""; 0]);
}

/// T3 Code runs a thread in a git worktree, outside the folder of its project.
#[test]
fn a_worktree_is_left_out_with_its_project() {
    let home = Home::new();
    let db = whole_t3(&home, "human");
    db.execute_batch(
        "update orchestration_v2_projection_threads set payload_json = json_set(payload_json, '$.worktreePath', '/trees/x')",
    )
    .unwrap();
    home.claude("s1", "/trees/x", &["Why is the cart empty after login?"]);
    for (folder, is_found) in [("/work/other", true), ("/work/shop", false), ("shop", false), ("/trees/x", false)] {
        let leave_out = format!("search.exclude_folders=[\"{folder}\"]");
        assert_eq!(!found(&home, &leave_out, "cart").is_empty(), is_found, "{folder}");
    }
}

/// The tool writes the folder as its shell names it, and the user can write it in another way.
#[test]
fn a_folder_is_left_out_through_a_link_too() {
    let home = Home::new();
    std::fs::create_dir_all(home.path("real/shop")).unwrap();
    std::fs::create_dir_all(home.path("real/other")).unwrap();
    std::os::unix::fs::symlink(home.path("real"), home.path("ln")).unwrap();
    let at = |folder: &str| home.path(folder).display().to_string();
    for (ran_in, excluded, is_found) in [
        ("ln/shop", "~/ln/shop", false),
        ("ln/shop", "~/real/shop", false),
        ("real/shop", "~/ln/shop", false),
        ("real/shop/gone", "~/ln/shop", false),
        ("ln/other", "~/real/shop", true),
        ("gone/shop", "~/real/shop", true),
    ] {
        home.claude("s1", &at(ran_in), &["a lantern", "an answer"]);
        let leave_out = format!("search.exclude_folders=[\"{excluded}\"]");
        let mut all = found(&home, &leave_out, "lantern");
        // A caller is not told where a link goes.
        all.retain(|f| !f.starts_with("serve"));
        assert_eq!(!all.is_empty(), is_found, "{ran_in}, without {excluded}");
    }
}

#[test]
fn another_record_of_a_conversation_in_a_folder_is_left_out_too() {
    let home = Home::new();
    home.config("[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n");
    let said = ["a lantern", "an answer"];
    home.write(&format!("attic/{A}.jsonl"), claude("/w/shop", &said));
    let now = claude("/w/shop", &said) + &claude("/w/secret", &["it moved"]);
    home.write(&format!(".claude/projects/p/{A}.jsonl"), now);
    assert!(!found(&home, NOTHING, "lantern").is_empty(), "the control");
    assert_eq!(found(&home, "search.exclude_folders=[\"/w/secret\"]", "lantern"), [""; 0]);
}

/// The search would run without it, and the conversation would be found.
#[test]
fn an_entry_that_can_match_nothing_is_an_error() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["a lantern", "ok"]);
    let run = |key: &str, entry: &str| home.run(&["--set", &format!("search.{key}=[{}]", json!(entry)), "lantern"]);
    for (key, entry, is_valid) in [
        ("exclude_conversations", "claude:s1", true),
        ("exclude_conversations", "s1", true),
        ("exclude_conversations", "", false),
        ("exclude_conversations", "claude:s1 ", false),
        ("exclude_conversations", "claude:s1@3", false),
        ("exclude_folders", "/w/shop/", true),
        ("exclude_folders", "shop", true),
        ("exclude_folders", "~/shop", true),
        ("exclude_folders", "", false),
        ("exclude_folders", " shop", false),
        ("exclude_folders", "./shop", false),
        ("exclude_folders", "/w/other/../shop", false),
        ("exclude_folders", "~somebody/shop", false),
    ] {
        let run = run(key, entry);
        assert_eq!(run.code != 2, is_valid, "{key} {entry:?}: {run:?}");
        assert_eq!(run.err.contains(key), !is_valid, "{key} {entry:?}: {run:?}");
    }
    for (key, entry, hint) in [
        ("exclude_conversations", "", "source:id"),
        ("exclude_conversations", "claude:s1 ", "Remove"),
        ("exclude_conversations", "claude:s1@3", "Omit"),
        ("exclude_conversations", "notes:part@3", "part of the id"),
        ("exclude_folders", " shop", "Remove"),
        ("exclude_folders", "./shop", "whole path"),
        ("exclude_folders", "~somebody/shop", "whole path"),
        ("exclude_folders", "", "[]"),
    ] {
        let run = run(key, entry);
        assert!(run.code == 2 && run.err.contains(hint), "{run:?}");
    }
    // A variable that is not set.
    home.config("[search]\nexclude_folders = [\"/w/shop\"]\n");
    assert_eq!(home.run(&["lantern", "--exclude-folder", ""]).code, 2);
}

#[test]
fn an_excluded_parent_removes_its_child_from_the_counts_in_either_order() {
    let home = Home::new();
    home.config("[search]\nthreads = 1\nexclude_folders = ['shop']\n[loose]\nbelow = 0\n");
    home.claude("a", "/w/garden", &["lantern in the garden"]);
    home.claude("b", "/w/garden", &["bench in the garden"]);
    let search = || home.json(&["--subagents", "lantern bench"]);
    let control = search();
    assert_eq!(control["hosts"][0]["coverage"]["messages"], 2);
    assert!(!refs(&control).is_empty());
    let child = format!(".claude/projects/p/{A}/subagents/agent-one.jsonl");
    // A single worker reads the largest file first.
    for said in ["lantern", "a different subject"] {
        home.write(&child, claude("/w/garden", &[said, &"x".repeat(500)]));
        home.claude(A, "/w/garden", &["parent"]);
        assert_eq!(search()["hosts"][0]["coverage"]["messages"], 5);
        for size in [1000, 1] {
            home.claude(A, "/w/shop", &[&"p".repeat(size)]);
            let answer = search();
            assert_eq!(answer["hosts"], control["hosts"], "{said}, parent size {size}");
            assert_eq!(answer["conversations"], control["conversations"], "{said}, parent size {size}");
        }
    }
}

#[test]
fn a_folder_excluded_non_uuid_parent_omits_its_subagent_in_another_folder() {
    let home = Home::new();
    let parent = "ses_parent";
    home.claude(parent, "/w/shop", &["plan the trip"]);
    let child = format!(".claude/projects/p/{parent}/subagents/agent-one.jsonl");
    home.write(&child, claude("/w/garden", &["find the lantern", &"x".repeat(500)]));
    let control = found(&home, NOTHING, "lantern");
    assert!(control.iter().any(|r| r == "lantern --subagents: claude:agent-one"), "{control:?}");
    assert!(control.iter().any(|r| r == "serve: claude:agent-one"), "{control:?}");
    assert_eq!(found(&home, "search.exclude_folders=[\"shop\"]", "lantern"), [""; 0]);
    // An unrelated conversation with the same non-UUID id in another folder stays visible.
    home.write(&format!(".claude/projects/other/{parent}.jsonl"), claude("/w/garden", &["bench in the garden"]));
    let kept = home.json(&["--set", "search.exclude_folders=[\"shop\"]", "--subagents", "bench"]);
    assert_eq!(refs(&kept).len(), 1, "{kept:#}");
    let hidden = home.json(&["--set", "search.exclude_folders=[\"shop\"]", "--subagents", "lantern"]);
    assert!(refs(&hidden).is_empty(), "{hidden:#}");
}

#[test]
fn a_folder_excluded_t3_parent_omits_its_subagent_session_in_another_folder() {
    let home = Home::new();
    let db = whole_t3(&home, "human");
    db.execute_batch(
        r#"insert into projection_projects values('p2','/work/garden');
        insert into orchestration_v2_projection_threads values('t3','p2','Sub',null,null,
            '{"lineage":{"relationshipToParent":"subagent","parentThreadId":"t1"}}');
        insert into orchestration_v2_projection_provider_threads values('y','t3','claudeAgent',
            '{"nativeThreadRef":{"nativeId":"s2"}}');"#,
    )
    .unwrap();
    home.claude("s2", "/work/garden", &["find the lantern", &"x".repeat(500)]);
    let control = found(&home, NOTHING, "lantern");
    assert!(control.iter().any(|r| r == "lantern --subagents: claude:s2"), "{control:?}");
    assert!(control.iter().any(|r| r == "serve: claude:s2"), "{control:?}");
    assert_eq!(found(&home, "search.exclude_folders=[\"shop\"]", "lantern"), [""; 0]);
}

#[test]
fn another_record_excluded_by_folder_is_removed_from_counts_in_either_order() {
    let home = Home::new();
    std::fs::create_dir_all(home.path("attic")).unwrap();
    home.config(
        "[search]\nthreads = 1\nexclude_folders = ['/w/secret']\n[loose]\nbelow = 0\n\
         [[archives]]\npath = '~/attic'\nsource = 'claude'\n",
    );
    home.claude("a", "/w/garden", &["lantern in the garden"]);
    home.claude("b", "/w/garden", &["bench in the garden"]);
    let search = || home.json(&["lantern bench"]);
    let control = search();
    assert_eq!(control["hosts"][0]["coverage"]["messages"], 2);
    home.write(&format!("attic/{A}.jsonl"), claude("/w/shop", &["lantern", &"x".repeat(500)]));
    for size in [1000, 1] {
        home.write(&format!(".claude/projects/p/{A}.jsonl"), claude("/w/secret", &[&"p".repeat(size)]));
        let answer = search();
        assert_eq!(answer["hosts"], control["hosts"], "live size {size}");
        assert_eq!(answer["conversations"], control["conversations"], "live size {size}");
    }
}

#[test]
fn an_old_excluded_parent_still_hides_a_recent_subagent() {
    let home = Home::new();
    let store = ".local/share/opencode/storage";
    for (id, folder, parent, created) in [
        ("ses_parent", "/w/shop", None, 946_684_800_000_i64),
        ("ses_child", "/w/garden", Some("ses_parent"), 1_893_456_000_000),
    ] {
        home.write(
            &format!("{store}/session/p/{id}.json"),
            json!({"directory": folder, "parentID": parent}).to_string(),
        );
        home.write(
            &format!("{store}/message/{id}/msg_{id}.json"),
            json!({"role": "user", "time": {"created": created}, "parts": [{"type":"text", "text":"red lantern"}]})
                .to_string(),
        );
    }
    home.claude("friend", "/w/garden", &["green lantern"]);
    let args = ["--since", "2020-01-01", "--subagents", "lantern"];
    let all = home.json(&args);
    assert_eq!(refs(&all).len(), 2, "{all:#}");
    for folder in ["shop", "other"] {
        let found = home.json(&[&["--exclude-folder", folder][..], &args].concat());
        if folder == "shop" {
            assert_eq!(refs(&found), ["claude:friend"], "{found:#}");
        } else {
            assert_eq!(refs(&found), refs(&all), "{found:#}");
        }
    }
}
