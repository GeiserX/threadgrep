//! What one request of `serve` reads, remembers and brings with it. All names are
//! invented.

mod common;
use common::{Home, claude, whole_t3};
use serde_json::{Value, json};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

const RULE: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\n";

fn request(more: Value) -> Vec<u8> {
    let mut all = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100}});
    all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    all.to_string().into_bytes()
}

fn show(id: &str, more: Value) -> Vec<u8> {
    let mut all = json!({"version": 1, "show": {"ref": id, "before": 9, "after": 9}});
    all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    all.to_string().into_bytes()
}

fn refs(v: &Value) -> Vec<&str> {
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let mut out: Vec<&str> = all.iter().map(|c| c["ref"].as_str().unwrap()).collect();
    out.sort();
    out
}

/// Each tool on the way can escape in its own way.
#[test]
fn a_name_is_found_below_escapes_of_several_kinds() {
    let home = Home::new();
    let list = home.write("list.toml", RULE).display().to_string();
    let args = ["--exclude-file", &list, "--strict", "--hide-parents", "--no-subagents"];
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let ask = |text: &str| {
        let lines = |text: &str| claude(open.to_str().unwrap(), &["a lantern", text]);
        home.write(".claude/projects/p/s.jsonl", lines(text));
        let found = refs(&home.serve(&args, &request(json!({}))).0).len();
        let shown = home.serve(&args, &show("claude:s", json!({}))).1 == 0;
        assert_eq!(found == 1, shown, "{text}");
        shown
    };
    std::fs::create_dir_all(home.path(".local/share")).unwrap();
    whole_t3(&home, "human");
    for text in [
        r"J\\u002526\\u002523117\\u00253Bniper\\u002520Bay",
        r"\\u0025\\u0032\\u0036\\u0025\\u0032\\u0033\\u0025\\u0033\\u0037\\u0025\\u0033\\u0034\\u0025\\u0033\\u0042uniper Bay",
        r"%4auniper\bay",
        "J&percnt;75niper Bay",
        "J&amp;&num;117&semi;niper Bay",
        "&#74uniper&nbspBay",
    ] {
        assert!(!ask(text), "{text}");
    }
    for text in [r#"C:\\new\bay \"June\" %4a\\n"#, "?a=1&copy=2&amp;b=%26"] {
        assert!(ask(text), "{text}");
    }
}

/// A link that went through several tools is escaped once by each.
#[test]
fn a_name_is_found_however_often_it_is_escaped() {
    let home = Home::new();
    let list = home.write("list.toml", RULE).display().to_string();
    let deep = |text: &str, levels: usize| (0..levels).fold(text.to_owned(), |t, _| t.replace('%', "%25"));
    for levels in [0, 1, 3, 4, 7, 30] {
        let name = deep("https://example.com/%4auniper%20%42ay", levels);
        let mixed = deep("https://example.com/&#x4a;uniper%5cu0020Bay", levels);
        for text in [name, mixed] {
            home.claude("s", "/work", &["a lantern", &text]);
            home.write(".claude/projects/p/s2.jsonl", tool(&text));
            home.write(".claude/projects/p/s3.jsonl", titled(&text));
            let v = home.serve(&["--exclude-file", &list], &request(json!({}))).0;
            assert!(refs(&v).is_empty(), "{levels} {text}");
        }
        home.claude("s", "/work", &["a lantern", &deep("https://example.com/%4aune%20id", levels)]);
        let v = home.serve(&["--exclude-file", &list], &request(json!({}))).0;
        assert_eq!(refs(&v), ["claude:s"], "{levels}");
    }
    home.claude("s", "/work", &["a lantern", &deep("%20", 100)]);
    let v = home.serve(&["--exclude-file", &list], &request(json!({}))).0;
    assert!(refs(&v).is_empty(), "nobody knows what it says");
}

fn tool(text: &str) -> String {
    let call = json!({"type": "assistant", "cwd": "/work", "message": {"content": [{"type": "tool_use", "input": {"url": text}}]}});
    format!("{}{call}\n", claude("/work", &["a lantern"]))
}

fn titled(text: &str) -> String {
    format!("{}{}\n", claude("/work", &["a lantern"]), json!({"type": "ai-title", "aiTitle": text}))
}

/// Lets a file look as if nobody had written to it for a while.
fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(2100));
}

const AGENT: &str = "00000000-0000-4000-8000-0000000000a1";

fn codex(home: &Home, id: &str, source: &str, folder: &str, rest: &str) -> PathBuf {
    let meta = json!({"type": "session_meta", "payload": {"id": id, "cwd": folder, "source": source}});
    let path = format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{id}.jsonl");
    home.write(&path, format!("{meta}\n{rest}\n"))
}

#[test]
fn a_run_that_nobody_asked_for_is_not_read_to_its_end() {
    let home = Home::new();
    home.claude("ok", "/work", &["a lantern"]);
    codex(&home, AGENT, "exec", "/work", "not a record");
    let warnings = |args: &[&str]| home.json(args)["hosts"][0]["coverage"]["warnings"].as_array().unwrap().len();
    assert_eq!(warnings(&["--set", "loose.subagents=false", "lantern"]), 0);
    assert_eq!(warnings(&["--set", "loose.below=0", "lantern"]), 0);
    assert_eq!(warnings(&["--subagents", "lantern"]), 1, "the control");
}

#[test]
fn rules_that_come_with_a_request_only_hide_more() {
    let home = Home::new();
    home.claude("ok", "/work", &["a lantern"]);
    home.claude("bay", "/work", &["a lantern in Juniper Bay"]);
    home.claude("fern", "/work", &["a lantern in Fern Hollow"]);
    let own = home.write("own.toml", "[[terms]]\nwords = [\"Fern Hollow\"]\n").display().to_string();
    let with = json!({"rules": RULE});
    let ask =
        |args: &[&str], more: &Value| home.serve(&[&["--allow-caller-rules"], args].concat(), &request(more.clone())).0;
    assert_eq!(refs(&ask(&[], &json!({}))), ["claude:bay", "claude:fern", "claude:ok"]);
    assert_eq!(refs(&ask(&[], &with)), ["claude:fern", "claude:ok"]);
    assert_eq!(refs(&ask(&["--exclude-file", &own], &json!({}))), ["claude:bay", "claude:ok"]);
    for rules in [RULE, "hidden_text = false\n[[terms]]\nwords = [\"Juniper Bay\"]\n"] {
        assert_eq!(refs(&ask(&["--exclude-file", &own], &json!({"rules": rules}))), ["claude:ok"]);
    }
    assert_eq!(ask(&[], &with)["search"]["searched"]["totals_withheld"], true);
    assert_eq!(home.serve(&[], &show("claude:bay", json!({}))).1, 0);
    assert_eq!(
        home.serve(&["--allow-caller-rules"], &show("claude:bay", with.clone())).0["error"]["code"],
        "not_found"
    );
    // From what disappears, a caller learns something. So the owner must agree.
    for body in [request(with.clone()), show("claude:ok", with)] {
        let (v, code) = home.serve(&[], &body);
        assert_eq!((code, &v["error"]["code"]), (2, &json!("refused")), "{v}");
        assert!(v.get("search").is_none() && v.get("show").is_none(), "{v}");
    }
}

#[test]
fn rules_that_cannot_be_used_give_nothing_and_are_not_repeated() {
    let home = Home::new();
    home.claude("ok", "/work", &["a lantern"]);
    let mut bad = vec![Value::Null, json!(7), json!(["Zebulon"]), json!({"Zebulon": 1}), json!(""), json!(" \n")];
    for text in [
        "Zebulon",
        "[[terms]]\n",
        "[[terms]]\nwords = [\"Zebulon\"",
        "[[terms]]\nwords = []\n",
        "[[terms]]\nwords = [\"Zebulon\"]\nZebulon = 1\n",
        "[[terms]]\npatterns = [\"(?<=Zebulon)x\"]\n",
        "[[terms]]\npatterns = [\"(Zebulon\"]\n",
        "[[terms]]\nwords = [\"Zebulon\"]\nhide = \"Zebulon\"\n",
        "titles = [\"-\"]\nfolders = [\"Zebulon\"]\n",
        "Zebulon = true\n",
    ] {
        bad.push(json!(text));
    }
    for rules in bad {
        for body in [request(json!({"rules": rules})), show("claude:ok", json!({"rules": rules}))] {
            let (v, code) = home.serve(&["--allow-caller-rules"], &body);
            assert_eq!((code, &v["error"]["code"]), (2, &json!("bad_request")), "{rules} {v}");
            assert!(v.get("search").is_none() && v.get("show").is_none(), "{v}");
            assert!(!v.to_string().contains("Zebulon"), "{v}");
        }
    }
    let broken = r#"{"version":1,"rules":"Zebulon","search":{"limit":"Zebulon"}}"#;
    assert!(!home.serve(&[], broken.as_bytes()).0.to_string().contains("Zebulon"));
    let archives = json!([{"path": "/x", "source": "claude"}]);
    let both = json!({"version": 1, "rules": RULE, "search": {"queries": ["lantern"], "archives": archives}});
    let (v, _) = home.serve(&["--allow-caller-roots", "--allow-caller-rules"], both.to_string().as_bytes());
    assert_eq!(v["error"]["code"], "refused", "{v}");
}

/// The rules of a request must not be anywhere on the serving side afterwards.
#[test]
fn rules_of_a_request_are_not_stored() {
    let home = Home::new();
    home.claude("bay", "/work", &["a lantern in Juniper Bay"]);
    settle();
    let cache = format!("serve.cache={}", home.path("cache").display());
    let v = home
        .serve(
            &["--set", &cache, "--allow-caller-rules"],
            &request(json!({"rules": "[[terms]]\nwords = [\"JUNIPER-bay\"]\n"})),
        )
        .0;
    assert!(refs(&v).is_empty());
    let all = common::snapshot(home.dir.path());
    assert!(all.iter().any(|(path, _)| path.ends_with("facts.json")), "the control");
    let has = |bytes: &[u8]| String::from_utf8_lossy(bytes).to_lowercase().contains("juniper-bay");
    assert!(!all.iter().any(|(_, bytes)| has(bytes)));
}

struct Remembered {
    home: Home,
    agent: PathBuf,
    args: Vec<String>,
}

/// A session, its subagent and a fork of that subagent. The fork is hidden when the
/// subagent is in a forbidden folder, and only the survey finds that out.
fn remembered() -> Remembered {
    let home = Home::new();
    std::fs::create_dir_all(home.path("open")).unwrap();
    std::fs::create_dir_all(home.path("shut")).unwrap();
    let open = home.path("open").canonicalize().unwrap().display().to_string();
    home.claude("main", &open, &["a lantern"]);
    let agent = home.write(".claude/projects/p/main/subagents/agent-1.jsonl", agent(&open, "a lantern"));
    let mut fork: Value = serde_json::from_str(claude(&open, &["a lantern"]).trim()).unwrap();
    fork["forkedFrom"] = json!({"sessionId": "agent-1"});
    home.write(".claude/projects/p/fork.jsonl", format!("{fork}\n"));
    let list = home.write("other.toml", RULE).display().to_string();
    let cache = format!("serve.cache={}", home.path("cache").display());
    let args = ["--set", &cache, "--only-under", &open, "--exclude-file", &list].map(str::to_owned).to_vec();
    settle();
    Remembered { home, agent, args }
}

fn agent(folder: &str, text: &str) -> String {
    let mut line: Value = serde_json::from_str(claude(folder, &[text]).trim()).unwrap();
    line["sessionId"] = "main".into();
    format!("{line}\n")
}

impl Remembered {
    fn found(&self) -> usize {
        let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
        refs(&self.home.serve(&args, &request(json!({}))).0).len()
    }

    fn file(&self) -> PathBuf {
        self.home.path("cache/facts.json")
    }

    fn shut(&self, text: &str) -> String {
        agent(&self.home.path("shut").canonicalize().unwrap().display().to_string(), text)
    }
}

#[test]
fn what_is_remembered_is_never_older_than_the_file() {
    let r = remembered();
    assert_eq!(r.found(), 2);
    let first = std::fs::read(r.file()).unwrap();
    assert_eq!(r.found(), 2);
    assert_eq!(std::fs::read(r.file()).unwrap(), first, "the control: nothing changed, so nothing is written");

    let (open, shut) = (std::fs::read_to_string(&r.agent).unwrap(), r.shut("a lantern"));
    assert_eq!(open.len(), shut.len());
    let time = r.agent.metadata().unwrap().modified().unwrap();
    let as_before = |path: &PathBuf| {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    };
    // Each time with the same length and the same time of the last change.
    for (text, want) in [(&shut, 1), (&open, 2)] {
        std::fs::write(&r.agent, text).unwrap();
        as_before(&r.agent);
        assert_eq!(r.found(), want, "changed in place");
        settle();
        assert_eq!(r.found(), want);
    }
    for (text, want) in [(&shut, 1), (&open, 2)] {
        let next = r.home.write("next", text);
        as_before(&next);
        std::fs::rename(&next, &r.agent).unwrap();
        assert_eq!(r.found(), want, "replaced");
        settle();
        assert_eq!(r.found(), want);
    }
    std::fs::remove_file(&r.agent).unwrap();
    r.home.write(".claude/projects/p/other/subagents/agent-1.jsonl", &shut);
    assert_eq!(r.found(), 1, "new");
}

/// Two changes in the same moment can leave the same time behind.
#[test]
fn a_file_that_has_just_changed_is_not_remembered() {
    let r = remembered();
    std::fs::write(&r.agent, std::fs::read(&r.agent).unwrap()).unwrap();
    assert_eq!(r.found(), 2);
    let text = std::fs::read_to_string(r.file()).unwrap();
    assert!(text.contains("main.jsonl") && !text.contains("subagents/agent-1"), "{text}");
}

#[test]
fn a_changed_rule_finds_nothing_old() {
    let mut r = remembered();
    assert_eq!(r.found(), 2);
    r.args[3] = r.home.path("shut").display().to_string();
    assert_eq!(r.found(), 0);
    r.args.truncate(2);
    let list = r.home.write("list.toml", "folders = [\"open\"]\n").display().to_string();
    r.args.extend(["--exclude-file".into(), list.clone()]);
    assert_eq!(r.found(), 0);
    std::fs::write(&list, RULE).unwrap();
    assert_eq!(r.found(), 2);
    std::fs::write(&list, "[[terms]]\nwords = [\"lantern\"]\n").unwrap();
    assert_eq!(r.found(), 0);
}

#[test]
fn what_is_remembered_is_private_and_holds_no_text() {
    let r = remembered();
    r.home.write(".claude/projects/p/main/subagents/agent-3.jsonl", agent("/work", "Copper Kettle"));
    settle();
    r.found();
    let text = std::fs::read_to_string(r.file()).unwrap();
    assert!(text.contains("agent-3") && !text.contains("Copper") && !text.contains("lantern"), "{text}");
    assert_eq!(r.file().metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(r.home.path("cache").metadata().unwrap().mode() & 0o777, 0o700);
    let left: Vec<_> = std::fs::read_dir(r.home.path("cache")).unwrap().collect();
    assert_eq!(left.len(), 1);
}

/// The file with the checksums that belong to what is in it.
fn sealed(text: &str) -> String {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Sealed {
        sum: u64,
        entry: Box<serde_json::value::RawValue>,
    }
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Stored {
        head: String,
        files: std::collections::BTreeMap<String, Sealed>,
    }
    let mut all: Stored = serde_json::from_str(text).unwrap();
    for (key, file) in &mut all.files {
        let step = |h: u64, b: &u8| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        let parts = [all.head.as_bytes(), key.as_bytes(), file.entry.get().as_bytes()];
        file.sum = parts.iter().fold(0xcbf2_9ce4_8422_2325, |h, part| step(part.iter().fold(h, step), &0xff));
    }
    serde_json::to_string(&all).unwrap()
}

#[test]
fn a_memory_that_cannot_be_trusted_is_not_used() {
    let r = remembered();
    assert_eq!(r.found(), 2);
    let good = std::fs::read_to_string(r.file()).unwrap();
    let folder = |name: &str| r.home.path(name).canonicalize().unwrap().display().to_string();
    let damaged = good.replace(&folder("open"), &folder("shut"));
    assert_ne!(good, damaged);
    let forged = sealed(&damaged);
    let write = |text: &str, mode| {
        std::fs::write(r.file(), text).unwrap();
        std::fs::set_permissions(r.file(), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    write(&damaged, 0o600);
    assert_eq!(r.found(), 2, "the checksums are those of something else");
    write(&forged, 0o600);
    assert_eq!(r.found(), 1, "the control: this file is believed");
    // Others could have written it.
    write(&forged, 0o622);
    assert_eq!(r.found(), 2);
    // Others can read which folders there are.
    write(&forged, 0o644);
    assert_eq!(r.found(), 2);
    // From another version of the program.
    write(&sealed(&forged.replacen("\"head\":\"", "\"head\":\"0", 1)), 0o600);
    assert_eq!(r.found(), 2);
    for bad in ["", "{", &good[..good.len() / 2], "[]"] {
        write(bad, 0o600);
        assert_eq!(r.found(), 2, "{bad}");
        assert_eq!(std::fs::read_to_string(r.file()).unwrap().len(), good.len(), "it is written again");
    }
    write(&forged, 0o600);
    for mode in [0o777, 0o755] {
        std::fs::set_permissions(r.home.path("cache"), std::fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(r.found(), 2, "{mode:o}");
    }
}

#[test]
fn a_family_of_many_threads_is_checked_to_the_last_row() {
    let home = Home::new();
    let db = whole_t3(&home, "human");
    db.execute_batch("create table orchestration_v2_projection_turn_items(id integer primary key, thread_id text, payload_json text);").unwrap();
    for i in 0..60 {
        let add = "insert into orchestration_v2_projection_threads values(?1, 'p1', 'Thread', null, null, ?2)";
        let parent = if i == 0 { json!({}) } else { json!({"forkedFrom": {"type": "thread", "threadId": "n0"}}) };
        db.execute(add, [format!("n{i}"), parent.to_string()]).unwrap();
        let add = "insert into orchestration_v2_projection_messages values('m-' || ?1, ?1, 'user', '2030-01-02T10:00:00.000Z', '{\"text\":\"a lantern\"}')";
        db.execute(add, [format!("n{i}")]).unwrap();
    }
    let list = home.write("list.toml", RULE).display().to_string();
    let found = || refs(&home.serve(&["--exclude-file", &list], &request(json!({}))).0).len();
    assert_eq!(found(), 60);
    let row = "insert into orchestration_v2_projection_turn_items(thread_id, payload_json) values('n59', ?1)";
    db.execute(row, [json!({"output": "at Juniper Bay"}).to_string()]).unwrap();
    assert_eq!(found(), 0);
    db.execute("update orchestration_v2_projection_turn_items set thread_id = 'elsewhere'", []).unwrap();
    assert_eq!(found(), 60);
    // Nobody knows what the rest of a damaged record said.
    db.execute(row, ["{\"output\": \"at Jun"]).unwrap();
    assert_eq!(found(), 0);
}

struct Trees {
    home: Home,
    db: rusqlite::Connection,
    root: String,
    tree: String,
}

/// A thread with a Claude session in a worktree that is not there any more.
fn trees() -> Trees {
    let home = Home::new();
    std::fs::create_dir_all(home.path("shop")).unwrap();
    std::fs::create_dir_all(home.path("bank")).unwrap();
    let base = home.dir.path().canonicalize().unwrap();
    let (root, tree) =
        (base.join("shop").display().to_string(), base.join(".t3/worktrees/shop/t-1").display().to_string());
    let db = whole_t3(&home, "human");
    db.execute("update projection_projects set workspace_root = ?1", [&root]).unwrap();
    db.execute("insert into projection_projects values('p2', ?1)", [base.join("bank").display().to_string()]).unwrap();
    db.execute(
        "update orchestration_v2_projection_threads set payload_json = ?1 where thread_id = 't1'",
        [json!({"worktreePath": tree}).to_string()],
    )
    .unwrap();
    db.execute("update orchestration_v2_projection_messages set payload_json = '{\"text\":\"a lantern\"}'", [])
        .unwrap();
    home.claude("s1", &format!("{tree}/web"), &["a lantern"]);
    Trees { home, db, root, tree }
}

impl Trees {
    fn found(&self, more: &[&str]) -> usize {
        refs(&self.home.serve(&[&["--strict"], more].concat(), &request(json!({}))).0).len()
    }

    fn thread(&self, id: &str, project: &str, payload: Value) {
        let add = "insert into orchestration_v2_projection_threads values(?1, ?2, 'x', null, '2030-01-01', ?3)";
        self.db.execute(add, [id, project, &payload.to_string()]).unwrap();
    }
}

#[test]
fn a_deleted_worktree_is_a_part_of_its_project() {
    let t = trees();
    let bank = t.home.path("bank").display().to_string();
    assert_eq!((t.found(&[]), t.found(&["--only-under", &t.root]), t.found(&["--only-under", &bank])), (1, 1, 0));
    let v = t.home.serve(&["--strict"], &request(json!({}))).0;
    let names = v["search"]["conversations"][0].to_string();
    assert!(names.contains("claude:s1") && names.contains("t3code:t1"), "{names}");
    let list = t.home.write("list.toml", format!("folders = [{:?}]\n", t.root)).display().to_string();
    assert_eq!(t.found(&["--exclude-file", &list]), 0, "a rule about the project");
    std::fs::write(&list, format!("folders = [{:?}]\n", t.tree)).unwrap();
    assert_eq!(t.found(&["--exclude-file", &list]), 0, "a rule about the worktree");
    std::fs::write(&list, format!("folders = [{bank:?}]\n")).unwrap();
    assert_eq!(t.found(&["--exclude-file", &list]), 1);
}

/// The last check must see the project of the worktree too, or the session loses the title.
#[test]
fn a_session_keeps_the_title_of_its_thread_in_a_deleted_worktree() {
    let t = trees();
    t.db.execute("update orchestration_v2_projection_threads set title = 'velvet'", []).unwrap();
    t.db.execute("update orchestration_v2_projection_messages set payload_json = '{\"text\":\"wool\"}'", []).unwrap();
    let list = t.home.write("list.toml", RULE).display().to_string();
    let search = json!({"version": 1, "search": {"queries": ["velvet"], "sources": ["claude"]}});
    let show = json!({"version": 1, "show": {"ref": "claude:s1"}});
    for more in [&["--exclude-file", &list][..], &["--strict"]] {
        let args = [&["--only-under", &t.root], more].concat();
        let ask = |ask: &Value| t.home.serve(&args, ask.to_string().as_bytes()).0;
        let found = ask(&search);
        assert_eq!(refs(&found), ["claude:s1"], "{more:?}: {found}");
        assert_eq!(found["search"]["conversations"][0]["title"], "velvet", "{more:?}");
        assert_eq!(ask(&show)["show"]["title"], "velvet", "{more:?}");
    }
}

/// A rule takes the title away from a thread. The thread has no messages, so nobody sees it,
/// but its session would show that title.
#[test]
fn a_session_does_not_show_the_withheld_title_of_an_empty_thread() {
    let t = trees();
    let rule =
        |folder: &str| format!("[[terms]]\nhide = \"messages\"\nwords = [\"Juniper Bay\"]\nfolders = [{folder:?}]\n");
    t.db.execute(
        "update orchestration_v2_projection_threads set title = 'Juniper Bay velvet', payload_json = '{}'",
        [],
    )
    .unwrap();
    t.home.claude("s1", &t.home.path("bank").display().to_string(), &["a lantern"]);
    for is_empty in [false, true] {
        if is_empty {
            t.db.execute("delete from orchestration_v2_projection_messages", []).unwrap();
        }
        for (folder, is_shown) in [(t.root.as_str(), false), ("/w/other", true)] {
            let list = t.home.write("list.toml", rule(folder)).display().to_string();
            for ask in [
                json!({"version": 1, "search": {"queries": ["lantern"], "sources": ["claude"]}}),
                json!({"version": 1, "show": {"ref": "claude:s1"}}),
            ] {
                let v = t.home.serve(&["--exclude-file", &list], ask.to_string().as_bytes()).0.to_string();
                assert!(v.contains("a lantern"), "{folder}, empty {is_empty}: {v}");
                assert_eq!(v.contains("velvet"), is_shown, "{folder}, empty {is_empty}: {v}");
            }
        }
    }
}

#[test]
fn a_worktree_without_proof_stays_hidden() {
    let change = |what: &dyn Fn(&Trees)| {
        let t = trees();
        what(&t);
        t.found(&[])
    };
    assert_eq!(change(&|_| {}), 1, "the control");
    assert_eq!(change(&|t| t.thread("t8", "p2", json!({"worktreePath": t.tree}))), 0, "it served two projects");
    assert_eq!(change(&|t| t.thread("t8", "p9", json!({"worktreePath": t.tree}))), 0, "a project that is not known");
    assert_eq!(change(&|t| t.thread("t8", "p1", json!({"worktreePath": t.tree}))), 1, "the same project again");
    // The same in a folder that the tool did not make, until the config names it.
    let elsewhere = |config: &str| {
        let t = trees();
        t.home.config(config);
        let tree = t.tree.replace(".t3/worktrees", "trees");
        t.db.execute(
            "update orchestration_v2_projection_threads set payload_json = replace(payload_json, ?1, ?2)",
            [&t.tree, &tree],
        )
        .unwrap();
        t.home.claude("s1", &format!("{tree}/web"), &["a lantern"]);
        t.found(&[])
    };
    assert_eq!(elsewhere(""), 0, "it is not known what was there");
    assert_eq!(elsewhere("[serve]\nworktrees = [\"~/trees\"]\n"), 1);
    assert_eq!(elsewhere("[serve]\nworktrees = [\"~/trees/shop/t-1\"]\n"), 0, "the folder itself is no worktree");
    let project = |t: &Trees, id: &str, path: &str| {
        t.db.execute("insert into projection_projects values(?1, ?2)", [id, path]).unwrap();
    };
    assert_eq!(change(&|t| project(t, "p1", "/elsewhere")), 0, "a project with two folders");
    assert_eq!(change(&|t| project(t, "p3", &format!("{}/web", t.tree))), 0, "another project was in it");
    assert_eq!(change(&|t| std::fs::remove_dir(&t.root).unwrap()), 0, "the project is gone too");
    assert_eq!(change(&|t| std::fs::create_dir_all(&t.tree).unwrap()), 0, "it is there, and the folder in it is not");
    let up = |t: &Trees| t.home.claude("s1", &format!("{}/../../../bank-gone", t.tree), &["a lantern"]);
    assert_eq!(change(&|t| drop(up(t))), 0, "a folder that leads out of it");
}
