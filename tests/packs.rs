//! Conversations that were packed into a `.tar.gz` with the files beside them.
//! All names and texts are invented.

mod common;
use common::{Home, claude, gzip, pack};
use serde_json::{Value, json};
use std::process::Command;

const CONFIG: &str = "[sources.t3code]\nenabled = false\n
[[archives]]\npath = \"~/packs\"\nsource = \"claude\"\nfiles = [\"**/{name}.*.tar.gz\", \"**/*.jsonl.gz\"]\n";

fn home() -> Home {
    let home = Home::new();
    home.config(CONFIG);
    home.write("packs/ok.1.tar.gz", pack(&[("ok.jsonl", &claude("/usr", &["a lantern for all"]), 100)]));
    home
}

/// The conversations with their number of hits, and how many were searched.
fn found(home: &Home, words: &str) -> (Vec<String>, u64, Vec<Value>) {
    let v = home.json(&["search", words, "--limit", "50"]);
    let all = v["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let mut names: Vec<String> = all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect();
    names.sort();
    let hosts = v["hosts"].as_array().unwrap();
    let searched = &hosts[0]["coverage"];
    (names, searched["conversations"].as_u64().unwrap(), searched["warnings"].as_array().cloned().unwrap_or_default())
}

#[test]
fn a_pack_is_searched_and_shown() {
    let home = home();
    let said = claude("/w", &["where is the lantern", "in the shed"]);
    // The transcript need not come first, and can lie in a folder.
    let files = [("manifest.json", "{}", 1), ("old/s1/tool-results/a.txt", "lantern", 1), ("./old/s1.jsonl", &said, 5)];
    home.write("packs/deep/s1.2030.tar.gz", pack(&files));
    let (names, searched, warnings) = found(&home, "lantern");
    assert_eq!((names.len(), searched, warnings.len()), (2, 2, 0), "{names:?} {warnings:?}");
    assert_eq!(names[1], "claude:s1");
    let v = home.json(&["show", "claude:s1"]);
    assert_eq!(v["messages"].as_array().unwrap().len(), 2, "{v:#}");
    assert!(v["archived"].as_bool().unwrap() && v["resume"].is_null(), "{v:#}");
}

#[test]
fn a_pack_of_the_real_tar_is_read() {
    let home = home();
    // Longer than the field for a name, and not only ASCII.
    let long = format!("s1/{}/{}/é.txt", "a".repeat(90), "b".repeat(90));
    let folder = home.dir.path().join("plain");
    home.write("plain/s1.jsonl", claude("/w", &["the lantern of the real one"]));
    home.write(&format!("plain/{long}"), "for Juniper Bay");
    std::fs::create_dir_all(home.path("packs")).unwrap();
    for format in ["ustar", "pax", "gnutar"] {
        let to = home.path("packs/s1.x.tar.gz");
        let mut tar = Command::new("tar");
        // The two programs name the format of GNU differently.
        let is_gnu = Command::new("tar").arg("--version").output().unwrap().stdout.starts_with(b"tar (GNU");
        let format = if is_gnu && format == "gnutar" { "gnu" } else { format };
        tar.arg("--format").arg(format).arg("-czf").arg(&to).arg("-C").arg(&folder).args(["s1", "s1.jsonl"]);
        assert!(tar.status().unwrap().success());
        assert_eq!(found(&home, "lantern").0, ["claude:ok", "claude:s1"], "{format}");
        let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
        assert_eq!(served(&home, &["--exclude-file", &list]), ["claude:ok"], "{format}");
    }
}

#[test]
fn the_newest_state_counts_once() {
    let home = home();
    let state = |words: &str, time| pack(&[("s1.jsonl", &claude("/w", &["the lantern", words]), time)]);
    // The order of the names and of the files says nothing.
    home.write("packs/s1.1.tar.gz", state("the newest zeppelin", 300));
    home.write("packs/s1.2.tar.gz", state("a middle submarine", 200));
    home.write("packs/s1.3.tar.gz", state("the oldest balloon and many more words", 100));
    // A state without its transcript is not one.
    home.write("packs/s1.4.tar.gz", pack(&[("manifest.json", "{}", 900)]));
    let (names, searched, warnings) = found(&home, "lantern");
    assert_eq!((names, searched, warnings.len()), (vec!["claude:ok".into(), "claude:s1".into()], 2, 1));
    assert_eq!(found(&home, "zeppelin").0, ["claude:s1"]);
    assert!(found(&home, "submarine").0.is_empty() && found(&home, "balloon").0.is_empty());
    assert_eq!(home.json(&["show", "claude:s1"])["messages"][1]["text"], "the newest zeppelin");

    // An unpacked copy in the archive is one more state.
    let copy = home.write("packs/s1.jsonl.gz", gzip(claude("/w", &["the lantern", "a copy with a kite"]).as_bytes()));
    let set = |time| {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(time);
        std::fs::File::options().write(true).open(&copy).unwrap().set_modified(time).unwrap();
    };
    for (time, words) in [(250, "zeppelin"), (300, "kite"), (350, "kite")] {
        set(time);
        assert_eq!(found(&home, words).0, ["claude:s1"], "{time}");
        assert_eq!(found(&home, "lantern").1, 2, "{time}");
    }

    // The copy that the tool still has comes before all others.
    home.claude("s1", "/w", &["the lantern", "the live rocket"]);
    let (_, searched, _) = found(&home, "lantern");
    assert_eq!((found(&home, "rocket").0, searched), (vec!["claude:s1".into()], 2));
    assert!(found(&home, "zeppelin").0.is_empty() && found(&home, "kite").0.is_empty());
    let v = home.json(&["show", "claude:s1"]);
    assert!(!v["archived"].as_bool().unwrap() && !v["resume"].is_null(), "{v:#}");
}

#[test]
fn a_damaged_pack_is_reported_and_left_out() {
    let home = home();
    let said = claude("/usr", &["the lantern", &"many words ".repeat(20_000), "the end"]);
    let whole = pack(&[("s1.jsonl", &said, 100), ("s1/a.txt", &"text ".repeat(20_000), 100)]);
    home.write("packs/s1.1.tar.gz", &whole);
    assert_eq!(found(&home, "lantern").0, ["claude:ok", "claude:s1"], "the control");
    let mut wrong = whole.clone();
    wrong[300] ^= 0xff;
    let not_tar = gzip(said.as_bytes());
    for (what, bytes) in [("cut", &whole[..whole.len() / 3]), ("changed", &wrong), ("empty", b""), ("text", &not_tar)] {
        home.write("packs/s1.1.tar.gz", bytes);
        let (names, _, warnings) = found(&home, "lantern");
        assert!(names == ["claude:ok"] && !warnings.is_empty(), "{what}: {names:?} {warnings:?}");
        assert!(warnings[0]["example"].as_str().unwrap().contains("s1.1.tar.gz"), "{what}: {warnings:?}");
    }
    // Behind the transcript, only who reads everything finds it.
    home.write("packs/s1.1.tar.gz", &whole[..whole.len() - 20]);
    assert_eq!(found(&home, "lantern").0, ["claude:ok", "claude:s1"]);
    let run = home.run(&["sources"]);
    assert!((run.out + &run.err).contains("cannot be read to its end"));
    assert_eq!(served(&home, &[]), ["claude:ok", "claude:s1"]);
    let list =
        home.write("list.toml", "titles = [\"nothing\"]\n[[terms]]\nwords = [\"Juniper Bay\"]").display().to_string();
    assert_eq!(served(&home, &["--exclude-file", &list]), ["claude:ok"]);
    assert_eq!(served(&home, &["--strict"]), ["claude:ok"]);
    home.write("packs/s1.1.tar.gz", &whole);
    assert_eq!(served(&home, &["--strict"]), ["claude:ok", "claude:s1"], "the control");
    // Damage in an older state counts as well.
    home.write("packs/s1.0.tar.gz", &whole[..whole.len() / 3]);
    assert_eq!(served(&home, &["--strict"]), ["claude:ok"]);
}

fn served(home: &Home, args: &[&str]) -> Vec<String> {
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 50, "subagents": true, "hidden": true}});
    let v = home.serve(args, ask.to_string().as_bytes()).0;
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let mut names: Vec<String> = all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect();
    for name in &names {
        let show = json!({"version": 1, "show": {"ref": name, "before": 9, "after": 9}});
        assert_eq!(home.serve(args, show.to_string().as_bytes()).1, 0, "{name}");
    }
    names.sort();
    names
}

/// Each case is found without the list and not with it.
#[test]
fn everything_in_a_pack_counts_for_the_exclusion_list() {
    let (said, name) = (claude("/w", &["the lantern"]), "for Juniper Bay");
    let (agent, elsewhere) = (claude("/w", &[name]), claude("/quarry", &["hello"]));
    let named = claude("/w", &["the lantern", name]);
    let half = claude("/w", &["hello"]) + "{\"type\":\n";
    let said = said.as_str();
    type Files<'a> = Vec<(&'a str, &'a str, i64)>;
    let cases: Vec<(&str, Vec<Files>)> = vec![
        ("the transcript", vec![vec![("s1.jsonl", &named, 9)]]),
        ("a long tool result", vec![vec![("s1.jsonl", said, 9), ("s1/tool-results/a.txt", name, 9)]]),
        ("a file before it", vec![vec![("manifest.json", name, 9), ("s1.jsonl", said, 9)]]),
        ("a subagent", vec![vec![("s1.jsonl", said, 9), ("s1/subagents/agent-1.jsonl", &agent, 9)]]),
        ("the folder of a subagent", vec![vec![("s1.jsonl", said, 9), ("s1/subagents/agent-1.jsonl", &elsewhere, 9)]]),
        ("a damaged subagent", vec![vec![("s1.jsonl", said, 9), ("s1/subagents/agent-1.jsonl", &half, 9)]]),
        ("a link", vec![vec![("s1.jsonl", said, 9), ("s1/a.link", "/etc/hosts", 9)]]),
        ("the transcript twice", vec![vec![("s1.jsonl", said, 9), ("s1.jsonl", &named, 9)]]),
        ("an older state", vec![vec![("s1.jsonl", said, 9)], vec![("s1.jsonl", &named, 8)]]),
        ("an older state without a transcript", vec![vec![("s1.jsonl", said, 9)], vec![("manifest.json", "{}", 8)]]),
    ];
    let mut wrong = Vec::new();
    for (what, states) in cases {
        let home = home();
        for (i, files) in states.iter().enumerate() {
            home.write(&format!("packs/s1.{i}.tar.gz"), pack(files));
        }
        let list = "folders = [\"/quarry\"]\n[[terms]]\nwords = [\"Juniper Bay\"]\n";
        let list = home.write("list.toml", list).display().to_string();
        assert_eq!(served(&home, &[]), ["claude:ok", "claude:s1"], "the control: {what}");
        let after = served(&home, &["--exclude-file", &list]);
        if after != ["claude:ok"] {
            wrong.push((what, after));
        }
        // The same beside a copy that the tool still has.
        home.claude("s1", "/w", &["the lantern"]);
        assert_eq!(served(&home, &["--exclude-file", &list]), ["claude:ok"], "beside a live copy: {what}");
        assert_eq!(served(&home, &["--no-archive"]), ["claude:s1"], "{what}");
    }
    assert_eq!(wrong, []);
}

/// A rule about the place of a file means the pack, also behind a link.
#[test]
fn rules_about_places_see_the_pack() {
    let home = home();
    for folder in ["other", "store"] {
        std::fs::create_dir_all(home.path(folder)).unwrap();
    }
    home.write("store/s1.1.tar.gz", pack(&[("s1.jsonl", &claude("/usr", &["the lantern"]), 9)]));
    std::os::unix::fs::symlink(home.path("store"), home.path("packs/more")).unwrap();
    let both = vec!["claude:ok", "claude:s1"];
    for (root, want) in
        [("~/other", both), ("~/store", vec!["claude:ok"]), ("~/packs/more", vec!["claude:ok"]), ("~/packs", vec![])]
    {
        let list = home.write("list.toml", format!("roots = [\"{root}\"]\n")).display().to_string();
        assert_eq!(served(&home, &["--exclude-file", &list]), want, "{root}");
    }
    let logins = home.write("logins", "~/store work\n").display().to_string();
    assert_eq!(served(&home, &["--only-login", "work", "--login-of", &logins]), ["claude:s1"]);
    assert_eq!(served(&home, &["--only-login", "other", "--login-of", &logins]), Vec::<String>::new());
}

/// A rule for messages takes one message of the transcript, and a name beside it
/// takes the whole conversation, because nothing says to which message it belongs.
#[test]
fn a_rule_for_messages_works_in_a_pack() {
    let home = home();
    let list = "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"\n";
    let list = home.write("list.toml", list).display().to_string();
    let said = claude("/w", &["the lantern", "for Juniper Bay"]);
    home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9)]));
    assert_eq!(served(&home, &["--exclude-file", &list]), ["claude:ok", "claude:s1"]);
    home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9), ("s1/a.txt", "a call with Juniper Bay", 9)]));
    assert_eq!(served(&home, &["--exclude-file", &list]), ["claude:ok"]);
    // The same for names like that of a subagent, wherever they are.
    let other = claude("/w", &["a letter to Juniper Bay"]);
    for (name, text) in [
        ("s1/tool-results/agent-output.jsonl", other.as_str()),
        ("s1/tool-results/agent-output.jsonl", "{\"for\":\"all at Juniper Bay\"}\n"),
        ("s1/agent-report.jsonl.txt", "all at Juniper Bay"),
        ("agent-output.jsonl", other.as_str()),
        // Where a link leads to is not in the pack.
        ("s1/subagents/agent-output.jsonl.link", "../../else"),
        ("s1/subagents/agent-1.jsonl.gz", "all at Juniper Bay"),
        ("s1/subagents/journal.jsonl", "{\"for\":\"all at Juniper Bay\"}\n"),
    ] {
        home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9), (name, text, 9)]));
        assert_eq!(served(&home, &["--exclude-file", &list]), ["claude:ok"], "{name}");
    }
    home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9), ("s1/subagents/agent-1.jsonl", &other, 9)]));
    assert_eq!(served(&home, &["--exclude-file", &list]), ["claude:ok"], "a real subagent");
}

#[test]
fn other_tools_can_be_packed_and_mistakes_are_named() {
    let id = "0199aaaa-0000-4000-8000-000000000001";
    let codex = format!("rollout-2030-01-02T10-00-00-{id}");
    let codex_said = [
        json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "a lantern"}]}}),
    ];
    let pi = format!("2030-01-02_{id}");
    let pi_said = [
        json!({"type": "session", "id": id, "cwd": "/w"}),
        json!({"type": "message", "message": {"role": "user", "content": "a lantern"}}),
    ];
    for (source, name, said) in [("codex", &codex, &codex_said), ("pi", &pi, &pi_said)] {
        let home = Home::new();
        home.config(&format!(
            "[[archives]]\npath = \"~/packs\"\nsource = \"{source}\"\nfiles = [\"{{name}}.tar.gz\"]\n"
        ));
        let said = format!("{}\n{}\n", said[0], said[1]);
        home.write(&format!("packs/{name}.tar.gz"), pack(&[(&format!("{name}.jsonl"), &said, 9)]));
        assert_eq!(found(&home, "lantern").0, [format!("{source}:{id}")]);
    }
    for (source, file, what) in [
        ("claude", "*.tar.gz", "write {name} once"),
        ("claude", "{name}/a.tar.gz", "write {name} once"),
        ("claude", "{name}{name}.tgz", "write {name} once"),
        ("claude", "{name}.jsonl", "only for a .tar.gz"),
        ("kimi", "{name}.tar.gz", "cannot be read"),
    ] {
        let home = Home::new();
        home.config(&format!("[[archives]]\npath = \"~\"\nsource = \"{source}\"\nfiles = [\"{file}\"]\n"));
        let run = home.run(&["config", "check"]);
        assert!(run.code != 0 && (run.out.clone() + &run.err).contains(what), "{file}: {run:?}");
    }
}

/// Serves with this exclusion list, and with more flags.
fn listed(home: &Home, list: &str, more: &[&str]) -> Vec<String> {
    let list = home.write("list.toml", list).display().to_string();
    served(home, &[&["--exclude-file", list.as_str()], more].concat())
}

const FOR_MESSAGES: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"\n";

#[test]
fn an_older_state_and_a_subagent_count_whole_with_a_rule_for_messages() {
    let (said, name) = (claude("/w", &["the lantern", "hello"]), claude("/w", &["the lantern", "for Juniper Bay"]));
    let home = home();
    home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9)]));
    home.write("packs/s1.0.tar.gz", pack(&[("s1.jsonl", &said, 8)]));
    assert_eq!(listed(&home, FOR_MESSAGES, &[]), ["claude:ok", "claude:s1"], "the control");
    home.write("packs/s1.0.tar.gz", pack(&[("s1.jsonl", &name, 8)]));
    assert_eq!(listed(&home, FOR_MESSAGES, &[]), ["claude:ok"], "an older state");
    std::fs::remove_file(home.path("packs/s1.0.tar.gz")).unwrap();
    home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9), ("s1/subagents/agent-1.jsonl", &name, 9)]));
    assert_eq!(listed(&home, FOR_MESSAGES, &[]), ["claude:ok"], "a subagent");
}

#[test]
fn a_side_file_with_the_text_of_a_message_hides_the_rest_too() {
    let said = claude("/w", &["the lantern", "for Juniper Bay"]);
    let home = home();
    home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9), ("s1/a.txt", "for Juniper Bay", 9)]));
    assert_eq!(listed(&home, FOR_MESSAGES, &[]), ["claude:ok"], "in a pack");
    std::fs::remove_file(home.path("packs/s1.1.tar.gz")).unwrap();
    home.claude("s1", "/w", &["the lantern", "for Juniper Bay"]);
    assert_eq!(listed(&home, FOR_MESSAGES, &[]), ["claude:ok", "claude:s1"], "the control");
    let folder = home.path(".claude/projects");
    let at = std::fs::read_dir(folder).unwrap().next().unwrap().unwrap().file_name().into_string().unwrap();
    home.write(&format!(".claude/projects/{at}/s1/tool-results/a.txt"), "for Juniper Bay");
    assert_eq!(listed(&home, FOR_MESSAGES, &[]), ["claude:ok"], "beside a transcript");
}

#[test]
fn a_subagent_file_without_a_conversation_is_checked() {
    let home = home();
    let said = claude("/w", &["the lantern"]);
    let rule = "[[terms]]\nwords = [\"Juniper Bay\"]\n";
    for (text, want) in [("hello", vec!["claude:ok", "claude:s1"]), ("Juniper Bay", vec!["claude:ok"])] {
        let note = format!("{{\"type\":\"file-history-snapshot\",\"note\":\"{text}\"}}\n");
        home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9), ("s1/subagents/agent-1.jsonl", &note, 9)]));
        assert_eq!(listed(&home, rule, &[]), want, "{text}");
    }
}

/// What only an older state says about the origin, the folder and the title.
#[test]
fn an_older_state_tells_its_origin_its_folder_and_its_title() {
    let forked = |text: &str| {
        let line = |key: &str| {
            json!({"type": "user", "uuid": key, "sessionId": "s1", "cwd": "/w",
            "timestamp": "2030-01-01T00:00:00Z", "message": {"role": "user", "content": text},
            "forkedFrom": {"sessionId": "s0", "messageUuid": "u0"}})
        };
        format!("{}\n", line("u1"))
    };
    let home = home();
    home.claude("s0", "/quarry", &["hello"]);
    home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &claude("/w", &["the lantern"]), 9)]));
    let rule = "folders = [\"/quarry\"]\n";
    assert_eq!(listed(&home, rule, &[]), ["claude:ok", "claude:s1"], "the control");
    home.write("packs/s1.0.tar.gz", pack(&[("s1.jsonl", &forked("the lantern"), 8)]));
    assert_eq!(listed(&home, rule, &[]), ["claude:ok"], "the origin is hidden");
    // The same origin, which nothing hides.
    assert_eq!(listed(&home, "folders = [\"/elsewhere\"]\n", &[]), ["claude:ok", "claude:s1"]);

    let titled =
        claude("/w", &["the lantern"]) + "{\"type\":\"ai-title\",\"aiTitle\":\"pay roll\",\"sessionId\":\"s1\"}\n";
    home.write("packs/s1.0.tar.gz", pack(&[("s1.jsonl", &titled, 8)]));
    let list = home.write("list.toml", "titles = [\"pay roll\"]\n").display().to_string();
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 50}}).to_string();
    let v = home.serve(&["--exclude-file", &list, "--set", "serve.totals=true"], ask.as_bytes()).0;
    let searched = &v["search"]["searched"];
    // `ok` and `s0` are left.
    assert_eq!((&searched["conversations"], &searched["excluded"]), (&json!(2), &json!(1)), "{v:#}");
}

/// The name of a file can change between two states, and two sessions of Pi can have
/// one file name.
#[test]
fn states_are_told_apart_by_the_id_of_the_conversation() {
    let id = "0199aaaa-0000-4000-8000-000000000001";
    let codex = |text: &str| {
        let content = json!([{"type": "input_text", "text": text}]);
        let message = json!({"type": "message", "role": "user", "content": content});
        let meta = json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w"}});
        format!("{meta}\n{}\n", json!({"type": "response_item", "payload": message}))
    };
    let config = |source: &str| {
        format!("[[archives]]\npath = \"~/packs\"\nsource = \"{source}\"\nfiles = [\"**/{{name}}.tar.gz\"]\n")
    };
    let home = Home::new();
    home.config(&config("codex"));
    let name = format!("rollout-2030-01-02T10-00-00-{id}");
    home.write(&format!("packs/{name}.tar.gz"), pack(&[(&format!("{name}.jsonl"), &codex("an old lantern"), 9)]));
    home.write(
        &format!(".codex/sessions/2030/01/02/{name}_0199aaaa-0000-4000-8000-000000000002.jsonl"),
        codex("a new lantern"),
    );
    let (names, searched, _) = found(&home, "lantern");
    assert_eq!((names, searched), (vec![format!("codex:{id}")], 1));

    let home = Home::new();
    home.config(&config("pi"));
    let pi = |id: &str, text: &str| {
        let message = json!({"type": "message", "message": {"role": "user", "content": text}});
        format!("{}\n{message}\n", json!({"type": "session", "id": id, "cwd": "/w"}))
    };
    home.write("packs/a/mine.tar.gz", pack(&[("mine.jsonl", &pi("p1", "a red lantern"), 9)]));
    home.write("packs/b/mine.tar.gz", pack(&[("mine.jsonl", &pi("p2", "a blue lantern"), 8)]));
    assert_eq!(found(&home, "lantern").0, ["pi:p1", "pi:p2"]);
    home.write("packs/c/other.tar.gz", pack(&[("other.jsonl", &pi("p2", "a newer green lantern"), 9)]));
    let (names, searched, _) = found(&home, "lantern");
    assert_eq!((names, searched), (vec!["pi:p1".into(), "pi:p2".into()], 2));

    // An id in the name that is not the one in the file.
    let home = Home::new();
    home.config(&config("pi"));
    for (day, id, text) in [("02", "p1", "a red lantern"), ("03", "p2", "a blue lantern")] {
        let name = format!("2030-01-{day}T10-00-00-000Z_s1");
        home.write(&format!("packs/{name}.tar.gz"), pack(&[(&format!("{name}.jsonl"), &pi(id, text), 9)]));
    }
    assert_eq!(found(&home, "lantern").0, ["pi:p1", "pi:p2"]);
}

#[test]
fn a_damaged_older_state_is_reported_by_sources() {
    let home = home();
    let said = claude("/usr", &["the lantern"]);
    home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &said, 9)]));
    let older = pack(&[("s1.jsonl", &said, 8), ("s1/a.txt", &"text ".repeat(20_000), 8)]);
    home.write("packs/s1.0.tar.gz", &older);
    let sources = || {
        let run = home.run(&["sources"]);
        run.out + &run.err
    };
    let before = sources();
    assert!(!before.contains("cannot be read to its end"), "{before}");
    home.write("packs/s1.0.tar.gz", &older[..older.len() - 20]);
    assert!(sources().contains("cannot be read to its end"));
}
