//! Several computers. A small script takes the place of ssh: it notes its
//! arguments and runs `threadgrep serve` in the home folder of the "host".

mod common;
use common::Home;
use serde_json::Value;

/// `me` with the hosts `desktop` and `workshop`, each with a home of its own.
fn fleet(extra: &str) -> (Home, Home) {
    let (me, desktop) = (Home::new(), Home::new());
    me.claude("m1", "/work/shop", &["cart on the laptop"]);
    desktop.claude("d1", "/work/shop", &["cart on the desktop", "cart again"]);
    ssh(&me, &format!("exec '{}' serve --home '{}'", env!("CARGO_BIN_EXE_threadgrep"), desktop.dir.path().display()));
    let ssh = me.path("ssh").display().to_string();
    me.config(&format!("name = \"laptop\"\n[ssh]\nprogram = \"{ssh}\"\ntimeout_seconds = 5\n{extra}"));
    (me, desktop)
}

fn ssh(home: &Home, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = home.write("ssh", format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", home.path("log").display()));
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

const DESKTOP: &str = "[[hosts]]\nname = \"desktop\"\n";

fn host<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["hosts"].as_array().unwrap().iter().find(|h| h["host"] == name).unwrap()
}

#[test]
fn all_computers_are_searched_and_named() {
    let (me, _desktop) = fleet(DESKTOP);
    let run = me.run(&["cart"]);
    assert_eq!(run.code, 0, "{run:?}");
    for want in [
        "laptop",
        "claude:m1",
        "claude:d1",
        "continue on desktop: cd /work/shop && claude --resume d1",
        "show --host desktop claude:d1@",
        "SEARCHED: laptop (1 conversations, 1 messages), desktop (1 conversations, 2 messages)",
    ] {
        assert!(run.out.contains(want), "no {want:?} in {}", run.out);
    }
    let run = me.run(&["show", "--host", "desktop", "claude:d1@2"]);
    assert!(run.out.contains("cart again"), "{run:?}");
    assert_eq!(me.run(&["show", "--host", "desktop", "claude:zz"]).code, 1);
    assert!(!me.run(&["--local", "cart"]).out.contains("desktop"));
    assert!(!me.run(&["--set", "search.local=true", "cart"]).out.contains("desktop"));
    assert!(me.run(&["--set", "search.local=true", "--all-hosts", "cart"]).out.contains("claude:d1"));
    assert_eq!(me.run(&["--local", "--all-hosts", "cart"]).code, 2);
    assert!(!me.run(&["--host", "desktop", "cart"]).out.contains("claude:m1"));
}

#[test]
fn ssh_gets_the_options_from_the_config() {
    let (me, _desktop) = fleet(
        "options = [\"-4\"]\n[[hosts]]\nname = \"desktop\"\nssh = [\"desktop-vpn\"]\ncommand = \"~/bin/threadgrep\"\nvia = \"gate\"\noptions = [\"-p\", \"2222\"]\nconnect_seconds = 3\n",
    );
    me.run(&["cart; $(touch owned)"]);
    let log = std::fs::read_to_string(me.path("log")).unwrap();
    assert_eq!(
        log,
        "-T -o BatchMode=yes -o ConnectTimeout=3 -4 -p 2222 -J gate -- desktop-vpn ~/bin/threadgrep serve\n"
    );
}

#[test]
fn a_second_name_is_tried_when_the_first_fails() {
    let (me, desktop) = fleet("[[hosts]]\nname = \"desktop\"\nssh = [\"lan\", \"vpn\"]\n");
    let serve = format!("exec '{}' serve --home '{}'", env!("CARGO_BIN_EXE_threadgrep"), desktop.dir.path().display());
    ssh(&me, &format!("case \"$*\" in *' lan '*) echo 'no route' >&2; exit 255;; esac\n{serve}"));
    assert_eq!(host(&me.json(&["cart"]), "desktop")["ok"], true);
}

#[test]
fn every_host_that_was_not_searched_has_a_reason() {
    for (body, want) in [
        ("echo 'ssh: connect to host desktop port 22: Connection refused' >&2; exit 255", "Connection refused"),
        ("echo 'sh: threadgrep: not found' >&2; exit 127", "not installed there"),
        ("exit 0", "no answer"),
        ("echo '{\"version\":1'", "unreadable answer"),
        ("echo '{\"version\":9,\"tool\":\"x\"}'", "version 9"),
        ("echo '{\"version\":1,\"tool\":\"x\"}'", "empty"),
        (
            "echo '{\"version\":1,\"tool\":\"x\",\"error\":{\"code\":\"refused\",\"message\":\"not \\u001b[31mtoday\"}}'",
            "not today",
        ),
        ("sleep 30", "no answer in 1 s"),
        ("while :; do printf '%01000d' 1 2>/dev/null || exit; done", "larger than 1 MB"),
    ] {
        // Only the silent host has to reach its limit. A busy computer can need a
        // second to start the others.
        let limit = if body == "sleep 30" { 1 } else { 5 };
        let (me, _desktop) =
            fleet(&format!("[limits]\nanswer_mb = 1\n[[hosts]]\nname = \"desktop\"\ntimeout_seconds = {limit}\n"));
        ssh(&me, body);
        let start = std::time::Instant::now();
        let run = me.run(&["cart"]);
        assert!(start.elapsed().as_secs() < 8, "{body}");
        assert_eq!(run.code, 0, "the laptop was searched: {run:?}");
        let line = run
            .out
            .lines()
            .find(|l| l.starts_with("NOT SEARCHED: desktop: "))
            .unwrap_or_else(|| panic!("{body} {run:?}"));
        assert!(line.contains(want), "{body}: {line}");
        let v = me.json(&["--host", "desktop", "cart"]);
        assert_eq!(
            (host(&v, "desktop")["ok"].as_bool(), me.run(&["--host", "desktop", "cart"]).code),
            (Some(false), 3)
        );
    }
}

#[test]
fn a_host_with_nothing_to_search_is_not_a_host_without_hits() {
    let (me, desktop) = fleet(DESKTOP);
    std::fs::remove_dir_all(desktop.path(".claude")).unwrap();
    let run = me.run(&["cart"]);
    assert!(run.out.contains("NOT SEARCHED: desktop: no conversation store found"), "{}", run.out);
}

#[test]
fn a_copy_on_two_computers_is_shown_once() {
    let (me, desktop) = fleet(DESKTOP);
    desktop.claude("m1", "/work/shop", &["cart on the laptop"]);
    let v = me.json(&["cart on the laptop"]);
    let hits: Vec<_> = v["conversations"].as_array().unwrap().iter().filter(|c| c["ref"] == "claude:m1").collect();
    assert_eq!((hits.len(), &hits[0]["host"]), (1, &Value::from("laptop")));
}

#[test]
fn a_shared_config_skips_this_computer() {
    let (me, _desktop) = fleet("[[hosts]]\nname = \"laptop\"\n[[hosts]]\nname = \"desktop\"\nenabled = false\n");
    let run = me.run(&["cart"]);
    assert!(run.out.contains("SEARCHED: laptop (1 conversations, 1 messages)\n"), "{}", run.out);
    assert!(!me.path("log").exists());
}

#[test]
fn an_archive_on_another_computer_needs_its_permission() {
    let archive =
        "[[hosts]]\nname = \"desktop\"\n[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\nhost = \"desktop\"\n";
    let (me, desktop) = fleet(archive);
    desktop.write("attic/old.jsonl", common::claude("/w", &["cart of old"]));
    // This "host" has a forced command without --allow-caller-roots.
    assert!(
        host(&me.json(&["cart"]), "desktop")["reason"].as_str().unwrap().contains("does not accept archive folders")
    );
    ssh(
        &me,
        &format!(
            "for last; do :; done\nset -- $last\nshift\nexec '{}' \"$@\" --home '{}'",
            env!("CARGO_BIN_EXE_threadgrep"),
            desktop.dir.path().display()
        ),
    );
    let v = me.json(&["cart of old"]);
    assert!(v["conversations"].as_array().unwrap().iter().any(|c| c["ref"] == "claude:old"), "{v:#}");
}

#[test]
fn what_a_host_sends_cannot_drive_the_terminal() {
    let (me, _desktop) = fleet(DESKTOP);
    let found = r#"{"version":1,"tool":"x","search":{"conversations":[{"ref":"claude:a\u001b[2J","source":"claude","title":"cart \u001b]0;owned\u0007 \u009b31m","folder":"/w\u001b[31m","archived":false,"subagent":false,"score":9.0,"link":"x://\u001b[1m)","resume":{"folder":"/w; reboot","argv":["claude","$(reboot)\u001b[2J"]},"also":[],"hits":[{"ref":"claude:a@1'; reboot","time":null,"role":"user","text":"hi\u001b[2J\u202e"}],"more":0}],"searched":{"conversations":1,"messages":1,"sources":[],"incomplete":false,"outside_folder":0,"unknown_folder":0,"warnings":[{"source":"x","message":"\u001b[2Jm","count":1}]}}}"#;
    ssh(&me, &format!("cat <<'EOF'\n{found}\nEOF"));
    for args in [&["--host", "desktop", "cart"][..], &["--json", "--host", "desktop", "cart"]] {
        let run = me.run(args);
        assert_eq!(run.code, 0, "{run:?}");
        assert!(
            run.out.chars().all(|c| !c.is_control() || c == '\n') && !run.out.contains('\u{202e}'),
            "{:?}",
            run.out
        );
    }
    let out = me.run(&["--host", "desktop", "cart"]).out;
    assert!(!out.contains("continue on desktop:"), "{out}");
    assert!(out.contains(r"show --host desktop 'claude:a@1'\''; reboot'"), "{out}");
}

/// A character that is taken out must leave a sign, or the command opens another conversation.
#[test]
fn a_printed_command_never_names_another_conversation_or_folder() {
    let (me, desktop) = fleet(DESKTOP);
    for home in [&me, &desktop] {
        home.claude("ab", "/work/ship", &["lantern one"]);
        home.claude("a\u{202e}b", "/work/sh\u{7f}i\np", &["lantern two"]);
        home.claude("a\u{fffd}b", "/work/sh\u{fffd}i\u{fffd}p", &["lantern three"]);
    }
    let lines = |out: &str, start: &str| -> Vec<String> {
        out.lines().filter_map(|l| l.split_once(start)).map(|(_, rest)| rest.to_owned()).collect()
    };
    let literal = "cd '/work/sh\u{fffd}i\u{fffd}p' && claude --resume 'a\u{fffd}b'";
    for (place, on) in [("laptop", ""), ("desktop", " on desktop")] {
        // Needs replacement: no runnable command is printed, so it cannot enter the literal U+FFFD folder.
        let run = me.run(&["--host", place, "--set", "loose.below=0", "lantern two"]);
        assert!(lines(&run.out, &format!("continue{on}: ")).is_empty(), "{run:?}");
        assert!(lines(&run.out, "read: threadgrep ").is_empty(), "{run:?}");
        assert!(run.out.contains("claude:a\u{fffd}b"), "{run:?}");
        let run = me.run(&["--host", place, "--set", "loose.below=0", "lantern one"]);
        let read = lines(&run.out, "read: threadgrep ")[0].replace('\'', "");
        let shown = me.run(&read.split(' ').collect::<Vec<_>>());
        assert!(shown.code == 0 && shown.out.contains("lantern one"), "{shown:?}");
        // Literal U+FFFD folder and id are printable as-is and keep their own command.
        let run = me.run(&["--host", place, "--set", "loose.below=0", "lantern three"]);
        assert_eq!(lines(&run.out, &format!("continue{on}: "))[0], literal, "{run:?}");
        assert_eq!(lines(&run.out, "read: threadgrep ").is_empty(), place == "desktop", "{run:?}");
        let v = me.json(&["--host", place, "lantern"]);
        assert_eq!(v["conversations"].as_array().unwrap().len(), 3, "{v:#}");
    }
    let config = me.write("test\u{202e}.toml", "");
    let run = me.run(&["--config", config.to_str().unwrap(), "--set", "loose.below=0", "lantern one"]);
    assert!(run.code == 0 && lines(&run.out, "read: threadgrep ").is_empty(), "{run:?}");
    let run = me.run(&["resume", "--print", "claude:a\u{202e}b"]);
    assert!(run.code != 0 && run.out.is_empty(), "{run:?}");
    let run = me.run(&["resume", "--print", "claude:a\u{fffd}b"]);
    assert_eq!(run.out, format!("{literal}\n"), "{run:?}");
    let run = me.run(&["--host", "desktop", "lantern one"]);
    assert!(run.out.contains("cd /work/ship && claude --resume ab"), "{run:?}");
}

#[test]
fn a_host_gets_no_more_room_than_was_asked_for() {
    let (me, _desktop) = fleet(DESKTOP);
    let hit = serde_json::json!({"ref": "claude:a@1", "time": null, "role": "user", "text": "y".repeat(9000)});
    let found: Vec<Value> = (0..40)
        .map(|i| {
            serde_json::json!({
                "ref": format!("claude:x{i}"), "source": "claude", "title": "t".repeat(9000), "folder": null,
                "archived": false, "subagent": false, "score": 1e300, "link": null, "also": [], "more": 0,
                "hits": vec![hit.clone(); 30],
                "resume": {"folder": null, "argv": ["claude"], "env": {
                    "A\nB": "1", "": "2", "PATH": "/x", "LD_PRELOAD": "/x", "CLAUDE_CONFIG_DIR": "/w/claude",
                }},
            })
        })
        .collect();
    let answer = serde_json::json!({"version": 1, "tool": "x", "search": {"conversations": found, "searched": {
        "conversations": 40, "messages": 40, "sources": [], "incomplete": true, "outside_folder": 2,
        "unknown_folder": 1, "excluded": 4,
        "warnings": vec![serde_json::json!({"source": "x", "message": "m".repeat(9000), "count": 1}); 90],
        "hints": vec![serde_json::json!({"source": "x", "message": "h".repeat(9000), "count": 1}); 90],
    }}});
    ssh(&me, &format!("cat '{}'", me.path("answer").display()));
    // The same for weak results, where the list is shorter than the limit of the answer.
    let mut weak = answer.clone();
    weak["search"]["weak"] = weak["search"]["conversations"].take();
    weak["search"]["conversations"] = serde_json::json!([]);
    me.write("answer", format!("{weak}\n"));
    let v = me.json(&["--limit", "7", "--set", "loose.limit=50", "cart"]);
    let all = v["conversations"].as_array().unwrap();
    assert!(all.len() == 7 && all[1..].iter().all(|c| c["weak"] == true && c["host"] == "desktop"), "{all:?}");
    let far = &all[6];
    assert!(far["score"].as_f64().unwrap() <= 100.0);
    assert!(far["hits"].as_array().unwrap().len() == 3 && v.to_string().len() < 80_000);
    assert_eq!(far["resume"]["env"], serde_json::json!({"CLAUDE_CONFIG_DIR": "/w/claude"}));
    me.write("answer", format!("{answer}\n"));
    let v = me.json(&["cart"]);
    let all = v["conversations"].as_array().unwrap();
    assert_eq!(all.len(), 10);
    let far = all.iter().find(|c| c["host"] == "desktop").unwrap();
    assert!(far["score"].as_f64().unwrap() <= 100.0);
    assert_eq!(far["hits"].as_array().unwrap().len(), 3);
    assert_eq!(far["resume"]["env"], serde_json::json!({"CLAUDE_CONFIG_DIR": "/w/claude"}));
    let from = v["hosts"].as_array().unwrap().iter().find(|h| h["host"] == "desktop").unwrap();
    let hints = from["coverage"]["hints"].as_array().unwrap();
    assert_eq!((hints.len(), hints[0]["message"].as_str().unwrap().len()), (50, 500));
    assert!(v.to_string().len() < 130_000, "{}", v.to_string().len());
    let out = me.run(&["cart"]).out;
    for want in ["INCOMPLETE: desktop", "LEFT OUT: desktop: its folder rule excludes 2", "its rules exclude 4"] {
        assert!(out.contains(want), "no {want:?} in {out}");
    }
}

#[test]
fn every_way_through_another_computer_is_tried() {
    let (me, desktop) = fleet(
        "[[hosts]]\nname = \"gate\"\nenabled = false\nssh = [\"gate-lan\", \"gate-vpn\"]\n[[hosts]]\nname = \"desktop\"\nvia = \"gate\"\n",
    );
    let serve = format!("exec '{}' serve --home '{}'", env!("CARGO_BIN_EXE_threadgrep"), desktop.dir.path().display());
    ssh(&me, &format!("case \"$*\" in *gate-lan*) echo 'no route' >&2; exit 255;; esac\n{serve}"));
    assert_eq!(host(&me.json(&["cart"]), "desktop")["ok"], true);
    assert!(std::fs::read_to_string(me.path("log")).unwrap().contains("-J gate-vpn -- desktop"));
}

/// A person clicks on the title, or an agent prints the link as Markdown.
#[test]
fn a_host_cannot_choose_what_a_link_opens() {
    let (me, _desktop) = fleet(DESKTOP);
    let link_in = |list: &str, link: &str| {
        let found = r#"{"version":1,"tool":"x","search":{"conversations":[{"ref":"claude:a","source":"claude","title":"cart","folder":"/w","archived":false,"subagent":false,"score":1.0,"link":"LINK","resume":null,"also":[],"hits":[],"more":0}],"searched":{"conversations":1,"messages":1,"sources":[],"incomplete":false,"outside_folder":0,"unknown_folder":0,"warnings":[]}}}"#;
        ssh(&me, &format!("cat <<'EOF'\n{}\nEOF", found.replace("LINK", link).replace(r#""conversations":[{"#, list)));
        me.json(&["--host", "desktop", "cart"])["conversations"][0]["link"].clone()
    };
    let link_of = |link: &str| {
        let links = [r#""conversations":[{"#, r#""conversations":[],"weak":[{"#].map(|list| link_in(list, link));
        assert_eq!(links[0], links[1], "a weak result is not trusted more: {link}");
        links[0].clone()
    };
    for good in ["t3-thread://v2/env-1/t1", "https://example.com/a", "HTTP://example.com"] {
        assert_eq!(link_of(good), good);
    }
    for bad in [
        "javascript:alert(1)",
        " javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,x",
        "no link",
        "t3-thread://v1/env-1/t1",
        "t3-thread://v2/env-1/t1/x",
        "t3-thread://v2/env-1/t1?run=x",
    ] {
        assert!(link_of(bad).is_null(), "{bad}");
    }
}

#[test]
fn rules_for_a_host_are_sent_on_stdin_or_it_is_not_asked() {
    let (me, desktop) = fleet("[[hosts]]\nname = \"desktop\"\nrules = \"~/private.toml\"\n");
    desktop.claude("d2", "/work/shop", &["cart of Juniper Bay"]);
    let serve = format!("'{}' serve --home '{}'", env!("CARGO_BIN_EXE_threadgrep"), desktop.dir.path().display());
    ssh(&me, &format!("case \"$*\" in *--allow-caller-rules*) exec {serve} --allow-caller-rules;; esac; exec {serve}"));
    let run = me.run(&["cart"]);
    assert!(run.out.contains("NOT SEARCHED: desktop: rules of this host"), "{run:?}");
    assert!(!me.path("log").exists(), "nothing was sent");
    me.write("private.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    let run = me.run(&["cart"]);
    assert!(run.out.contains("claude:d1") && !run.out.contains("claude:d2"), "{run:?}");
    assert_eq!(me.run(&["show", "--host", "desktop", "claude:d2"]).code, 1);
    let log = std::fs::read_to_string(me.path("log")).unwrap();
    assert!(log.contains("serve --allow-caller-rules\n") && !log.contains("uniper"), "{log}");
    me.write("private.toml", "[[terms]]\npatterns = [\"(Juniper\"]\n");
    let run = me.run(&["cart"]);
    assert!(run.out.contains("NOT SEARCHED: desktop: rules: terms section 1, patterns, number 1"), "{run:?}");
    assert!(!run.out.contains("uniper"), "{run:?}");
}

#[test]
fn a_search_sends_the_new_weight_only_when_overridden() {
    let (home, _desktop) = fleet(DESKTOP);
    let request = home.path("request");
    ssh(&home, &format!("cat > '{}'", request.display()));
    let sent = |args: &[&str]| {
        std::fs::remove_file(&request).ok();
        home.run(args);
        let v: Value = serde_json::from_slice(&std::fs::read(&request).unwrap()).unwrap();
        assert!(v["search"]["scoring"]["min_share"].is_number());
        v["search"]["scoring"].get("context_weight").cloned()
    };
    assert_eq!(sent(&["tomato"]), None);
    assert_eq!(sent(&["--set", "scoring.context_weight=0", "tomato"]), Some(Value::from(0.0)));
}

/// A source of its own is described in the config of the computer that has it.
#[test]
fn another_computer_judges_the_names_of_its_own_sources() {
    let (me, desktop) = fleet(DESKTOP);
    let notes =
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nfields = { role = \"who\", text = \"text\" }\n";
    desktop.config(notes);
    desktop.write("notes/n1.jsonl", "{\"who\":\"user\",\"text\":\"a cart in the notes\"}\n");
    let refs = |v: &Value| -> Vec<String> {
        let all = v["conversations"].as_array().unwrap();
        all.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect()
    };
    let v = me.json(&["--source", "notes", "cart"]);
    assert_eq!(refs(&v), ["notes:n1"]);
    assert!(host(&v, "laptop")["reason"].as_str().unwrap().contains("notes"), "{v:#}");
    let v = me.json(&["--source", "notes", "--source", "claude", "cart"]);
    assert_eq!(refs(&v).len(), 3, "{v:#}");
    let run = me.run(&["--source", "notse", "cart"]);
    assert!(run.code == 3 && run.out.contains("notse"), "nobody knows it: {run:?}");
    let run = me.run(&["--source", "cluade", "cart"]);
    assert!(run.out.contains("Did you mean \"claude\"?"), "{run:?}");
    let run = me.run(&["--local", "--source", "cluade", "cart"]);
    assert!(run.code == 2 && run.err.contains("Did you mean \"claude\"?"), "{run:?}");
}

/// A computer with version 0.1.0 refuses a field that it does not know. Run it with
/// `THREADGREP_OLD` as the path of that version.
#[test]
#[ignore = "needs the program of version 0.1.0"]
fn an_older_computer_still_answers() {
    let (me, desktop) = fleet(DESKTOP);
    let old = std::env::var("THREADGREP_OLD").unwrap();
    ssh(&me, &format!("exec '{old}' serve --home '{}'", desktop.dir.path().display()));
    let v = me.json(&["cart"]);
    assert_eq!(host(&v, "desktop")["ok"], true, "{v:#}");
    assert_eq!(v["conversations"].as_array().unwrap().len(), 2);
    assert_eq!(me.run(&["show", "--host", "desktop", "claude:d1@2"]).code, 0);
    let v = me.json(&["--set", "scoring.context_weight=0.25", "cart"]);
    assert_eq!(host(&v, "desktop")["ok"], false, "a setting that it does not have is not dropped in silence");
}

/// A wording without a word is a mistake in the command, wherever it is asked.
#[test]
fn a_wording_without_a_word_is_a_usage_error_for_another_computer() {
    let (me, _desktop) = fleet(DESKTOP);
    let (here, there) = (me.run(&["!!!"]), me.run(&["--host", "desktop", "!!!"]));
    assert_eq!((here.code, there.code), (2, 2), "{there:?}");
    assert_eq!(here.err, there.err);
}

/// The other end closes its output and stays. The time limit of the host still holds.
#[test]
fn a_host_that_stays_after_its_answer_is_not_waited_for_longer_than_allowed() {
    let (me, _desktop) = fleet("[[hosts]]\nname = \"desktop\"\ntimeout_seconds = 1\n");
    // Another program over there still has its error output open.
    ssh(&me, "sleep 5 >&- &\nexec >&-\nexec sleep 20");
    // Whoever waits too long does it each time, and a busy computer does not.
    let mut runs = Vec::new();
    let is_in_time = (0..3).any(|_| {
        let start = std::time::Instant::now();
        let run = me.run(&["--host", "desktop", "cart"]);
        runs.push((start.elapsed(), run));
        runs.last().unwrap().0.as_secs_f32() < 2.8
    });
    assert!(is_in_time, "{runs:?}");
}
