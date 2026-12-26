//! What is read about a conversation does not depend on which rule is active. Each rule
//! is tried alone and with each other one. All names are invented.

mod common;
use common::{Home, claude, pack};
use serde_json::{Value, json};

struct Site {
    home: Home,
    open: String,
    secret: String,
}

fn site() -> Site {
    let home = Home::new();
    home.write("open/readme", "");
    home.write("secret/readme", "");
    home.write("packs/readme", "");
    let at = |name: &str| home.path(name).canonicalize().unwrap().display().to_string();
    let (open, secret) = (at("open"), at("secret"));
    home.config("[[archives]]\npath = \"~/packs\"\nsource = \"claude\"\nfiles = [\"{name}.*.tar.gz\"]\n");
    Site { home, open, secret }
}

fn agent(folder: &str) -> String {
    let mut line: Value = serde_json::from_str(&claude(folder, &["an agent"])).unwrap();
    line["sessionId"] = json!("s1");
    line["isSidechain"] = json!(true);
    format!("{line}\n")
}

fn rules(s: &Site) -> Vec<(&'static str, Vec<String>)> {
    let list = s.home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let logins = s.home.write("logins", "claude:agent-bad other\n~/.claude me\n~/packs me\n").display().to_string();
    let words = |all: &[&str]| all.iter().map(|w| w.to_string()).collect();
    vec![
        ("list", words(&["--exclude-file", &list])),
        ("strict", words(&["--strict"])),
        ("logins", words(&["--only-login", "me", "--login-of", &logins])),
        ("parents", words(&["--hide-parents"])),
        ("folder", words(&["--only-under", &s.open])),
        ("no agents", words(&["--no-subagents"])),
        ("no hidden", words(&["--no-hidden"])),
    ]
}

fn is_shown(s: &Site, args: &[&str]) -> bool {
    let args = [&["--set", "sources.t3code.enabled=false"], args].concat();
    let ask = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100, "subagents": true}});
    let v = s.home.serve(&args, ask.to_string().as_bytes()).0;
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{args:?}: {v:#}"));
    let show = json!({"version": 1, "show": {"ref": "claude:s1", "before": 100, "after": 100}});
    let (shown, code) = s.home.serve(&args, show.to_string().as_bytes());
    let is_found = all.iter().any(|c| c["ref"] == "claude:s1");
    assert_eq!(is_found, code == 0, "search and show agree: {args:?} {shown:#}");
    is_found
}

#[test]
fn each_rule_alone_and_with_another_reads_all_of_a_conversation() {
    /// A file that belongs to the session, and whether these two rules hide the session.
    struct Case {
        what: &'static str,
        file: &'static str,
        text: fn(&Site) -> String,
        hides: fn(&[&str]) -> bool,
    }
    const GUARDS: [&str; 4] = ["list", "strict", "logins", "parents"];
    let cases = [
        Case { what: "nothing", file: "s1/subagents/agent-ok.jsonl", text: |s| agent(&s.open), hides: |_| false },
        Case {
            what: "a subagent in another folder",
            file: "s1/subagents/agent-a.jsonl",
            text: |s| agent(&s.secret),
            hides: |on| on.contains(&"parents") && on.contains(&"folder"),
        },
        Case {
            what: "a subagent in a folder that is gone",
            file: "s1/subagents/agent-a.jsonl",
            text: |s| agent(&format!("{}/gone", s.open)),
            hides: |on| on.contains(&"parents") && on.contains(&"strict"),
        },
        Case {
            what: "a subagent with another login",
            file: "s1/subagents/agent-bad.jsonl",
            text: |s| agent(&s.open),
            hides: |on| on.contains(&"parents") && on.contains(&"logins"),
        },
        Case {
            what: "a damaged subagent",
            file: "s1/subagents/agent-a.jsonl",
            text: |s| agent(&s.open) + "{\"type\n",
            hides: |on| on.iter().any(|rule| GUARDS.contains(rule)),
        },
        Case {
            what: "a word in a subagent",
            file: "s1/subagents/agent-a.jsonl",
            text: |s| agent(&s.open).replace("an agent", "for Juniper Bay"),
            hides: |on| on.contains(&"list"),
        },
        Case {
            what: "a word in a long tool result",
            file: "s1/tool-results/r.txt",
            text: |_| "for Juniper Bay".into(),
            hides: |on| on.contains(&"list"),
        },
    ];
    let mut wrong = vec![];
    for case in &cases {
        for is_packed in [false, true] {
            let s = site();
            let (own, more) = (claude(&s.open, &["a lantern"]), (case.text)(&s));
            if is_packed {
                s.home.write("packs/s1.1.tar.gz", pack(&[("s1.jsonl", &own, 9), (case.file, &more, 9)]));
            } else {
                s.home.write(".claude/projects/p/s1.jsonl", own);
                s.home.write(&format!(".claude/projects/p/{}", case.file), more);
            }
            let rules = rules(&s);
            for (i, a) in rules.iter().enumerate() {
                for b in &rules[i..] {
                    let (on, mut args) = ([a.0, b.0], a.1.clone());
                    args.extend(b.1.iter().filter(|_| a.0 != b.0).cloned());
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    let is_hidden = !is_shown(&s, &args);
                    if is_hidden != (case.hides)(&on) {
                        let packed = if is_packed { "packed" } else { "live" };
                        let how = if is_hidden { "hidden" } else { "shown" };
                        wrong.push(format!("{} ({packed}) with {on:?} is {how}", case.what));
                    }
                }
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
}
