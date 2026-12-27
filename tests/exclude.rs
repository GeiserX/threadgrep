//! The exclusion list of `threadgrep serve`, against a caller who looks for
//! what it hides. All names are invented.

mod common;
use common::{Home, TOTALS, claude, whole_t3};
use serde_json::{Value, json};

const LIST: &str = r#"
folders = ["quarry"]
titles = ["pay roll*"]
roots = ["~/.claude-work"]

[[terms]]
words = ["Juniper Bay"]
except_folders = ["/w/shop"]

[[terms]]
words = ["Juniper Bay"]
hide = "messages"
folders = ["/w/shop"]
"#;

fn site() -> Home {
    let home = Home::new();
    home.config(
        "[sources.claude]\nroots = [\"~/.claude-work\"]\n[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n",
    );
    home.claude("open", "/w/shop", &["the lantern is open", "an answer"]);
    home.claude("partly", "/w/shop", &["the lantern again", "said JUNIPER-BAY lantern", "a last lantern"]);
    home.claude("term", "/w/other", &["a lantern one", "for juniperbay"]);
    home.claude("folder", "/w/Quarry/api", &["a lantern two"]);
    home.claude("nofolder", "", &["a lantern three"]);
    home.claude("title", "/w/shop", &["Payroll lantern four"]);
    home.write(".claude-work/projects/p/work.jsonl", claude("/w/shop", &["a lantern five"]));
    home.write("attic/old.jsonl", claude("/w/other", &["a lantern six", "Juniper  Bay"]));
    // Only the tool output names it.
    let tool = json!({"type": "user", "cwd": "/w/other", "timestamp": "2030-01-02T11:00:00.000Z",
        "message": {"role": "user", "content": [{"type": "tool_result", "content": "juniper_bay"}]}});
    home.write(".claude/projects/p/tool.jsonl", claude("/w/other", &["a lantern seven"]) + &format!("{tool}\n"));
    // A subagent does not say what its parent is about, and the other way round.
    let agent = claude("/w/other", &["a lantern eight"]).replacen(
        '{',
        "{\"isSidechain\":true,\"sessionId\":\"term\",\"agentId\":\"x\",",
        1,
    );
    home.write(".claude/projects/p/term/subagents/agent-x.jsonl", agent);
    home.write(".codex/sessions/rollout-1.jsonl", format!(
        "{}\n{}\n",
        json!({"type": "session_meta", "payload": {"id": "cx", "cwd": "/w/quarry"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "a lantern nine"}]}})
    ));
    home.write("exclude.toml", LIST);
    home
}

fn list(home: &Home) -> String {
    home.path("exclude.toml").display().to_string()
}

fn search(more: Value) -> Vec<u8> {
    let mut search = json!({"queries": ["lantern", "Juniper Bay"], "limit": 100, "subagents": true, "hits": 50});
    search.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    json!({"version": 1, "search": search}).to_string().into_bytes()
}

fn refs(v: &Value) -> Vec<String> {
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let mut out: Vec<String> = all.iter().map(|c| c["ref"].as_str().unwrap().into()).collect();
    out.sort();
    out
}

/// The control: without the list, everything is found. Every other test here
/// fails when the list has no effect.
#[test]
fn without_the_list_everything_is_found() {
    let (v, code) = site().serve(&[], &search(json!({})));
    assert_eq!((code, refs(&v).len()), (0, 11), "{v:#}");
    assert!(v.to_string().to_lowercase().contains("juniper"));
}

#[test]
fn what_the_list_names_is_not_found_in_any_source() {
    let home = site();
    let (v, code) =
        home.serve(&[&TOTALS[..], &["--exclude-file", &list(&home)]].concat(), &search(json!({"hidden": true})));
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(refs(&v), ["claude:open", "claude:partly"], "{v:#}");
    let text = v.to_string().to_lowercase();
    for word in ["juniper", "quarry", "payroll", "claude-work", "attic", "nine"] {
        assert!(!text.contains(word), "{word}: {text}");
    }
    // The numbers come from titles, folders and messages. That the tool output
    // of one more names the word is known only for what would be returned.
    let c = &v["search"]["searched"];
    assert_eq!((c["conversations"].as_u64(), c["messages"].as_u64()), (Some(3), Some(5)), "{c:#}");
    assert_eq!(c["excluded"], 9, "eight hidden and one in part: {c:#}");
    assert_eq!((c["outside_folder"].as_u64(), c["unknown_folder"].as_u64()), (Some(0), Some(0)));
}

#[test]
fn each_rule_works_alone() {
    for (rule, gone) in [
        ("folders = [\"/w/quarry\"]", vec!["claude:folder", "claude:nofolder", "codex:rollout-1"]),
        ("titles = [\"payroll\"]", vec!["claude:title"]),
        ("roots = [\"~/.claude-work\"]", vec!["claude:work"]),
        ("[[terms]]\nwords = [\"juniper bay\"]\nhidden_text = 1", vec![]),
    ] {
        let home = site();
        let (all, _) = home.serve(&[], &search(json!({})));
        home.write("exclude.toml", rule);
        let (v, code) = home.serve(&[&TOTALS[..], &["--exclude-file", &list(&home)]].concat(), &search(json!({})));
        if gone.is_empty() {
            assert_eq!((code, v["error"]["code"].as_str()), (2, Some("broken")), "{rule}");
            continue;
        }
        let want: Vec<String> = refs(&all).into_iter().filter(|r| !gone.contains(&r.as_str())).collect();
        assert_eq!(refs(&v), want, "{rule}");
        assert_eq!(v["search"]["searched"]["excluded"], gone.len(), "{rule}");
    }
}

#[test]
fn the_number_does_not_tell_what_is_hidden() {
    let home = site();
    let list = list(&home);
    let args = [&TOTALS[..], &["--exclude-file", &list]].concat();
    for more in [
        json!({"queries": ["Juniper Bay"]}),
        json!({"queries": ["nothing like it"]}),
        json!({"sources": ["codex"]}),
        json!({"folders": ["quarry"]}),
        json!({"since": 4_000_000_000_000_i64}),
        json!({"archived": "only"}),
        json!({"subagents": false}),
        json!({"role": "assistant"}),
    ] {
        let (v, _) = home.serve(&args, &search(more.clone()));
        assert_eq!(v["search"]["searched"]["excluded"], 9, "{more} {v:#}");
        assert!(refs(&v).iter().all(|r| r == "claude:open" || r == "claude:partly"), "{more}");
        // Without the switch, there is no number at all.
        let (v, _) = home.serve(&args[2..], &search(more));
        let c = &v["search"]["searched"];
        let numbers = ["conversations", "messages", "excluded"].map(|key| c[key].as_u64());
        assert_eq!((numbers, &c["sources"], &c["totals_withheld"]), ([Some(0); 3], &json!([]), &json!(true)));
    }
}

#[test]
fn show_follows_the_list() {
    let home = site();
    let file = list(&home);
    let args = ["--exclude-file", file.as_str()];
    let show = |id: &str, args: &[&str]| {
        let r = json!({"version": 1, "show": {"ref": id, "before": 100, "after": 100, "hidden": true}});
        home.serve(args, r.to_string().as_bytes())
    };
    let (never, _) = show("claude:never", &args);
    assert_eq!(never["error"]["code"], "not_found");
    let ids = ["claude:term", "claude:folder", "claude:nofolder", "claude:title", "claude:work", "claude:old"];
    for id in ids.iter().chain(&["claude:tool", "claude:agent-x", "codex:rollout-1"]) {
        assert_eq!(show(id, &[]).1, 0, "the control: {id}");
        let (v, code) = show(id, &args);
        assert_eq!((code, &v), (2, &never), "{id}");
    }
    let (v, code) = show("claude:partly", &args);
    assert_eq!((code, v["show"]["messages"].as_array().unwrap().len()), (0, 2), "{v:#}");
    assert!(!v.to_string().to_lowercase().contains("juniper"));
    assert_eq!(show("claude:partly", &[]).0["show"]["messages"].as_array().unwrap().len(), 3, "the control");
}

#[test]
fn a_caller_cannot_loosen_it() {
    let home = site();
    let file = list(&home);
    for more in [json!({"exclude_file": ""}), json!({"excluded": 0}), json!({"exclusions": []})] {
        let (v, code) = home.serve(&["--exclude-file", &file], &search(more));
        assert_eq!((code, v["error"]["code"].as_str()), (2, Some("bad_request")));
    }
    let (v, _) =
        home.serve(&["--exclude-file", &file], &search(json!({"archives": [{"path": "~/attic", "source": "claude"}]})));
    assert_eq!(v["error"]["code"], "refused");
    let run = home.run(&[
        "serve",
        "--home",
        home.dir.path().to_str().unwrap(),
        "--exclude-file",
        &file,
        "--allow-caller-roots",
    ]);
    assert_eq!(run.code, 2, "{run:?}");
}

#[test]
fn a_list_that_cannot_be_used_stops_every_request() {
    let home = site();
    home.write("bad.toml", "folders = [\"Juniper Bay\"");
    home.write("typo.toml", "folder = [\"Juniper Bay\"]");
    home.write("empty.toml", "");
    home.write("locked.toml", LIST);
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(home.path("locked.toml"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let show = br#"{"version":1,"show":{"ref":"claude:open"}}"#.to_vec();
    for name in ["bad.toml", "typo.toml", "empty.toml", "missing.toml", "locked.toml", ""] {
        // Root reads a locked file, for example in a container.
        if name == "locked.toml" && std::fs::read(home.path(name)).is_ok() {
            continue;
        }
        let file = if name.is_empty() { String::new() } else { home.path(name).display().to_string() };
        for request in [search(json!({})), show.clone()] {
            let (v, code) = home.serve(&["--exclude-file", &file], &request);
            assert_eq!((code, v["error"]["code"].as_str()), (2, Some("broken")), "{name}: {v:#}");
            assert!(v["search"].is_null() && v["show"].is_null());
        }
        if name.is_empty() {
            continue; // In the config, an empty name is the default: no list.
        }
        // The same from the config file. ssh hands stderr to the caller.
        home.config(&format!("[serve]\nexclude_file = \"{file}\"\n"));
        use std::io::Write;
        let mut child = home
            .serve_command(&[])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(&search(json!({})));
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{name}");
        assert!(out.stderr.is_empty() && !String::from_utf8_lossy(&out.stdout).contains("Juniper"), "{out:?}");
        // The owner can see the reason.
        let check = home.run(&["config", "check"]);
        assert_eq!(check.code, 2, "{name} {check:?}");
        home.config("");
    }
}

/// The title is known to one tool only, and the text is in both.
#[test]
fn a_hidden_title_also_hides_the_copy_in_another_tool() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["Why is the cart empty after login?"]);
    whole_t3(&home, "human");
    home.write("exclude.toml", "titles = [\"Cart BUG\"]");
    let request = search(json!({"queries": ["cart empty"]}));
    let (v, _) = home.serve(&[], &request);
    assert_eq!(v["search"]["conversations"][0]["also"].as_array().map(Vec::len), Some(1), "the control: {v:#}");
    let file = list(&home);
    // What is hidden in a source that the caller may not ask for is not counted.
    for (more, count) in [(&[][..], 2), (&["--only-source", "claude"], 1)] {
        let (v, code) = home.serve(&[&TOTALS[..], &["--exclude-file", &file], more].concat(), &request);
        assert_eq!((code, refs(&v)), (0, vec![]), "{more:?} {v:#}");
        assert_eq!(v["search"]["searched"]["excluded"], count);
    }
    // Without that database nobody can say what its titles hide.
    home.write(".t3/userdata/statev2.sqlite", "this is not a database, whatever its name says");
    let (v, _) = home.serve(&["--exclude-file", &file], &request);
    assert_eq!(v["error"]["code"], "broken", "{v:#}");
}

/// The term is only in the native record. T3 Code's record looks harmless.
#[test]
fn a_hidden_native_record_also_hides_the_thread_that_drives_it() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["Why is the cart empty after login?", "it is for Juniper Bay"]);
    whole_t3(&home, "human");
    home.write("exclude.toml", "[[terms]]\nwords = [\"juniper bay\"]");
    let request = search(json!({"queries": ["cart empty"]}));
    assert_eq!(refs(&home.serve(&["--only-source", "t3code"], &request).0), ["t3code:t1"], "the control");
    let file = list(&home);
    for more in [&["--exclude-file", &file][..], &["--exclude-file", &file, "--only-source", "t3code"]] {
        let (v, _) = home.serve(more, &request);
        assert_eq!(refs(&v), Vec::<String>::new(), "{more:?} {v:#}");
    }
}

#[test]
fn half_a_check_is_a_refusal() {
    use threadgrep::context::{Ctx, Env};
    use threadgrep::protocol::{Code, SearchRequest, ShowRequest};
    use threadgrep::{config::Settings, engine::Engine, policy::Policy};
    let home = site();
    let env = Env { home: home.dir.path().into(), ..Env::default() };
    let mut settings = Settings::default();
    settings.serve.exclude_file = list(&home);
    let policy = Policy::new(&settings.serve, &env).unwrap();
    let ctx = Ctx::new(env, Some(std::time::Instant::now()));
    let engine = Engine { settings: &settings, policy: &policy, ctx: &ctx };
    let request = SearchRequest { queries: vec!["lantern".into()], ..SearchRequest::default() };
    assert!(engine.search(&request).is_err());
    let request = ShowRequest { reference: "claude:open".into(), ..ShowRequest::default() };
    assert_eq!(engine.show(&request).unwrap_err().code, Code::Broken);
}

/// Marks on one letter can be stored in any order, and all orders are the same text.
#[test]
fn the_order_of_the_marks_on_a_letter_does_not_matter() {
    let orders = [
        ("Hebrew", "\u{5e9}\u{5b8}\u{5bc}\u{5dc}\u{5d5}\u{5dd}", "\u{5e9}\u{5bc}\u{5b8}\u{5dc}\u{5d5}\u{5dd}"),
        ("Arabic", "\u{628}\u{64e}\u{651}\u{62a}\u{631}", "\u{628}\u{651}\u{64e}\u{62a}\u{631}"),
        ("Thai", "\u{e1b}\u{e38}\u{e48}\u{e19}\u{e01}", "\u{e1b}\u{e48}\u{e38}\u{e19}\u{e01}"),
        ("Latin", "a\u{323}\u{307}bc", "a\u{307}\u{323}bc"),
    ];
    let mut wrong = Vec::new();
    for (script, one, two) in orders {
        for (rule, text) in [(one, two), (one, one), (two, one)] {
            let home = Home::new();
            home.claude("named", "/w/shop", &["a lantern", &format!("for {text} today")]);
            home.claude("other", "/w/shop", &["a lantern", "for nobody"]);
            let kinds = [("words", ""), ("words", "\nwhole_words = true"), ("patterns", "")];
            for (kind, more) in &kinds {
                let list = home.write("list.toml", format!("[[terms]]\n{kind} = [\"{rule}\"]{more}\n"));
                let args = ["--exclude-file", &list.display().to_string()];
                let v = home.serve(&args, &search(json!({}))).0;
                assert!(v["search"].is_object(), "{script} {kind}{more}: {v:#}");
                let got = refs(&v);
                if got != ["claude:other"] {
                    wrong.push(format!("{script} {kind}{more}, same order {}: {got:?}", rule == text));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Some marks end a word, as they always did. The points of Hebrew do not.
#[test]
fn a_mark_that_ends_a_word_still_ends_it() {
    let hindi = "\u{928}\u{92e}\u{938}\u{94d}\u{924}\u{947}";
    let hebrew = "\u{5e9}\u{5dc}\u{5b8}\u{5dd}";
    for (word, text, is_hidden) in
        [("\u{928}\u{92e}\u{938}", hindi, true), ("\u{5e9}\u{5dc}", hebrew, false), (hebrew, hebrew, true)]
    {
        let home = Home::new();
        home.claude("named", "/w/shop", &["a lantern", &format!("for {text} today")]);
        let list = home.write("list.toml", format!("[[terms]]\nwords = [\"{word}\"]\nwhole_words = true\n"));
        let got = refs(&home.serve(&["--exclude-file", &list.display().to_string()], &search(json!({}))).0);
        assert_eq!(got.is_empty(), is_hidden, "{word} in {text}");
    }
}

/// The part that repeats has a number of its own.
#[test]
fn a_pattern_can_repeat_a_part_that_repeats() {
    for (pattern, text, is_hidden) in [
        (r"\bjuniper(?:\d{4})?\b", "juniper bay", true),
        (r"\bjuniper(?:\d{4})?\b", "juniper2030 bay", true),
        (r"\bjuniper(?:\d{4})?\b", "juniper203 bay", false),
        (r"\bjuniper(?:\d+)?\b", "juniper bay", true),
        (r"\bjuniper(?:\s+)?bay\b", "juniperbay", true),
        (r"\bjuniper(?:\s+)?bay\b", "juniperbays", false),
    ] {
        let home = Home::new();
        home.claude("s1", "/w/shop", &[&format!("a lantern for {text}")]);
        let list = home.write("list.toml", format!("[[terms]]\npatterns = ['{pattern}']\n"));
        let got = refs(&home.serve(&["--exclude-file", &list.display().to_string()], &search(json!({}))).0);
        assert_eq!(got.is_empty(), is_hidden, "{pattern} in {text}");
    }
}

/// An accent can be a part of its letter or a character of its own.
#[test]
fn it_does_not_matter_how_an_accent_is_stored() {
    let (whole, apart) = ("Caf\u{e9} Bay", "Cafe\u{301} Bay");
    let mut wrong = Vec::new();
    for text in [whole, apart] {
        let home = Home::new();
        let folder = home.path(text).display().to_string();
        home.claude("word", "/w/shop", &["a lantern", &format!("for {text}")]);
        home.claude("title", "/w/shop", &[&format!("{text} lantern")]);
        home.claude("folder", &folder, &["a lantern"]);
        home.claude("other", "/w/shop", &["a lantern for a cafe"]);
        // A title counts for the first message, and a word for all.
        let (bay, both) = (vec!["claude:other"], vec!["claude:other", "claude:word"]);
        let mut lists = vec![(r"[[terms]]\npatterns = ['Cafe\x{301}\sBay']".replace(r"\n", "\n"), &bay)];
        for rule in [whole, apart] {
            lists.push((format!("[[terms]]\nwords = [\"{rule}\"]"), &bay));
            lists.push((format!("[[terms]]\nwhole_words = true\nwords = [\"{rule}\"]"), &bay));
            lists.push((format!("[[terms]]\npatterns = ['{rule}']"), &bay));
            lists.push((format!("titles = [\"{rule}*\"]"), &both));
        }
        for class in ["[\u{e9}]", "[e\u{301}]", "[\u{e8}-\u{ea}]", "[\u{c9}x]"] {
            lists.push((format!("[[terms]]\npatterns = ['caf{class} bay']"), &bay));
        }
        for (list, want) in lists {
            let file = home.write("list.toml", format!("{list}\n")).display().to_string();
            let v = home.serve(&["--exclude-file", &file], &search(json!({}))).0;
            let got = refs(&v);
            // The folder of one of them also has the name.
            let got: Vec<&str> = got.iter().map(String::as_str).filter(|r| *r != "claude:folder").collect();
            if got != *want {
                wrong.push(format!("{text:?} {list:?}: {got:?}"));
            }
        }
        for rule in [whole, apart] {
            let file = home.write("list.toml", format!("folders = [\"{rule}\"]\n")).display().to_string();
            let got = refs(&home.serve(&["--exclude-file", &file], &search(json!({}))).0);
            if got.contains(&"claude:folder".to_owned()) || got.len() != 3 {
                wrong.push(format!("{text:?} folder {rule:?}: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A subagent can store the id of its session in another form than the session.
#[test]
fn an_id_with_an_accent_is_one_id_however_it_is_stored() {
    for (own, told) in [("caf\u{e9}", "cafe\u{301}"), ("cafe\u{301}", "caf\u{e9}"), ("caf\u{e9}", "caf\u{e9}")] {
        for (folder, text) in [("open", "for Juniper Bay"), ("closed", "for nobody"), ("open", "for nobody")] {
            let home = Home::new();
            ["open", "closed"].iter().for_each(|f| std::fs::create_dir_all(home.path(f)).unwrap());
            let place = |f: &str| home.path(f).canonicalize().unwrap().display().to_string();
            home.claude(own, &place(folder), &["a lantern", text]);
            let agent = claude(&place("open"), &["a lantern"]).replacen(
                '{',
                &format!("{{\"isSidechain\":true,\"sessionId\":\"{told}\",\"agentId\":\"x\","),
                1,
            );
            home.write(".claude/projects/p/agent-x.jsonl", agent);
            let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
            let args = ["--only-under", &place("open"), "--exclude-file", &list];
            let got = refs(&home.serve(&args, &search(json!({}))).0);
            let count = if (folder, text) == ("open", "for nobody") { 2 } else { 0 };
            assert_eq!(got.len(), count, "{own:?} {told:?} {folder} {text}: {got:?}");
        }
    }
}

/// The same for a title and for a folder.
#[test]
fn the_order_of_marks_does_not_matter_in_a_title_and_a_folder() {
    let (one, two) = ("\u{5e9}\u{5b8}\u{5bc}\u{5dc}\u{5d5}\u{5dd}", "\u{5e9}\u{5bc}\u{5b8}\u{5dc}\u{5d5}\u{5dd}");
    for (rule, text) in [(one, two), (two, one), (one, one)] {
        let home = Home::new();
        home.claude("title", "/w/shop", &[&format!("{text} lantern")]);
        home.claude("folder", &format!("/w/{text}"), &["a lantern"]);
        for (key, left) in [("titles", "claude:folder"), ("folders", "claude:title")] {
            let list = home.write("list.toml", format!("{key} = [\"{rule}\"]\n")).display().to_string();
            let got = refs(&home.serve(&["--exclude-file", &list], &search(json!({}))).0);
            assert_eq!(got, [left], "{key}: {rule:?} {text:?}");
        }
    }
}

/// An exception covers the folder that it names, and not one that only has other marks.
#[test]
fn an_exception_does_not_cover_a_folder_with_other_marks() {
    let (one, two, bare) = ("\u{5e9}\u{5b8}\u{5dc}", "\u{5e9}\u{5b4}\u{5dc}", "\u{5e9}\u{5dc}");
    let home = Home::new();
    for (id, folder) in [("one", one), ("two", two), ("bare", bare), ("cafe", "Cafe\u{301}")] {
        home.claude(id, &format!("/w/{folder}"), &["a lantern", "for Juniper Bay"]);
    }
    for (except, want) in
        [(one, "claude:one"), (two, "claude:two"), (bare, "claude:bare"), ("caf\u{e9}", "claude:cafe")]
    {
        let rule = format!("[[terms]]\nwords = [\"Juniper Bay\"]\nexcept_folders = [\"{except}\"]\n");
        let list = home.write("list.toml", rule).display().to_string();
        assert_eq!(refs(&home.serve(&["--exclude-file", &list], &search(json!({}))).0), [want], "{except:?}");
    }
}

/// The same for the marks of other scripts, however the folder and the rule store them.
#[test]
fn an_exception_covers_only_its_own_folder_in_every_script() {
    use unicode_normalization::UnicodeNormalization;
    for (script, folders) in [
        ("thai", ["\u{e01}\u{e48}\u{e32}", "\u{e01}\u{e49}\u{e32}", "\u{e01}\u{e32}"]),
        ("hindi", ["\u{915}\u{94d}\u{937}", "\u{915}\u{93c}\u{937}", "\u{915}\u{937}"]),
        ("hebrew", ["\u{5e9}\u{5bc}\u{5b8}\u{5dc}", "\u{5e9}\u{5bc}\u{5b4}\u{5dc}", "\u{5e9}\u{5dc}"]),
        ("arabic", ["\u{643}\u{651}\u{64e}\u{628}", "\u{643}\u{652}\u{628}", "\u{643}\u{628}"]),
        ("arabic letter", ["\u{622}\u{628}", "\u{623}\u{628}", "\u{627}\u{628}"]),
        ("japanese", ["\u{304c}\u{304d}", "\u{304b}\u{304e}", "\u{304b}\u{304d}"]),
    ] {
        for is_apart in [false, true] {
            let stored = |name: &str| if is_apart { name.nfd().collect::<String>() } else { name.nfc().collect() };
            let home = Home::new();
            for (i, name) in folders.iter().enumerate() {
                home.claude(&format!("n{i}"), &format!("/w/{}", stored(name)), &["a lantern", "for Juniper Bay"]);
            }
            for (i, name) in folders.iter().enumerate() {
                for except in [name.nfc().collect::<String>(), name.nfd().collect()] {
                    let rule = format!(
                        "[[terms]]\nwords = [\"Juniper Bay\"]\nexcept_folders = [\"{except}\", \"/w/{except}\"]\n"
                    );
                    let list = home.write("list.toml", rule).display().to_string();
                    let got = refs(&home.serve(&["--exclude-file", &list], &search(json!({}))).0);
                    assert_eq!(got, [format!("claude:n{i}")], "{script}, apart: {is_apart}, {except:?}");
                }
            }
        }
    }
}

/// A list beside the conversations can name one with its id in another form.
#[test]
fn a_list_of_prompts_names_an_id_however_its_accent_is_stored() {
    for (own, told) in [("caf\u{e9}", "cafe\u{301}"), ("cafe\u{301}", "caf\u{e9}"), ("caf\u{e9}", "caf\u{e9}")] {
        // Only a typed message makes a conversation of its own.
        for kind in ["user", "info"] {
            for (said, count) in [("for Juniper Bay", 0), ("for nobody", 1)] {
                let home = Home::new();
                let entry = |id: &str, kind: &str, key: &str, said: &str| {
                    let mut entry = json!({"type": kind, "timestamp": "2030-01-02T10:00:00Z"});
                    entry[if key == "content" { "id" } else { "sessionId" }] = json!(id);
                    entry[key] = json!(said);
                    entry
                };
                let chat = json!({"sessionId": own, "projectHash": "p", "messages": [entry("m1", "user", "content", "a lantern")]});
                home.write(".gemini/tmp/p/chats/session-2030-01-02T10-00-x.json", chat.to_string());
                let logs = json!([entry(told, kind, "message", said)]);
                home.write(".gemini/tmp/p/logs.json", logs.to_string());
                let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
                let got = refs(&home.serve(&["--exclude-file", &list], &search(json!({}))).0);
                assert_eq!(got.len(), count, "{own:?} {told:?} {kind} {said}: {got:?}");
            }
        }
    }
}
