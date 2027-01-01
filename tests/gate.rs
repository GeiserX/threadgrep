//! `threadgrep serve` with an exclusion list: what cannot be read, what a tool
//! recorded without showing it, and what the caller brings along. All names are
//! invented.

mod common;
use common::{Home, TOTALS, claude, whole_t3};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Stdio;
use std::time::Instant;

const TERM: &str = "[[terms]]\nwords = [\"Juniper Bay\"]";

fn search(queries: &[&str]) -> Vec<u8> {
    json!({"version": 1, "search": {"queries": queries, "limit": 100, "subagents": true}}).to_string().into_bytes()
}

fn show(id: &str) -> Vec<u8> {
    json!({"version": 1, "show": {"ref": id, "before": 100, "after": 100, "hidden": true}}).to_string().into_bytes()
}

fn refs(v: &Value) -> Vec<String> {
    let all = v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}"));
    let mut out: Vec<String> = all.iter().map(|c| c["ref"].as_str().unwrap().into()).collect();
    out.sort();
    out
}

/// What a caller finds with the word that is in every conversation here.
fn found(home: &Home, rules: &str) -> Vec<String> {
    let list = home.write("exclude.toml", rules).display().to_string();
    refs(&home.serve(&["--exclude-file", &list], &search(&["lantern"])).0)
}

fn lock(home: &Home, rel: &str, mode: u32) {
    std::fs::set_permissions(home.path(rel), std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Root can read everything, for example in a container.
fn is_root() -> bool {
    nix::unistd::getuid().is_root()
}

/// Two tools, T3 Code driving a session of the first, and one of each that has
/// nothing to do with it.
fn site() -> Home {
    let home = Home::new();
    let db = whole_t3(&home, "human");
    db.execute(
        "insert into orchestration_v2_projection_messages values('m5','t1','user','2030-01-02T10:03:00.000Z','{\"text\":\"a lantern in the cart\"}')",
        [],
    )
    .unwrap();
    home.claude("s1", "/w/shop", &["a lantern in the cart", "it is for Juniper Bay"]);
    home.claude("other", "/w/shop", &["another lantern"]);
    home.write(".claude/projects/q/far.jsonl", claude("/w/shop", &["a far lantern"]));
    home.write(".codex/sessions/rollout-1.jsonl", codex("cx", "a lantern in codex"));
    home
}

fn codex(id: &str, text: &str) -> String {
    format!(
        "{}\n{}\n",
        json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w/shop"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}})
    )
}

#[test]
fn a_file_that_cannot_be_read_hides_all_that_it_can_belong_to() {
    let home = site();
    let control = refs(&home.serve(&[], &search(&["lantern"])).0);
    assert_eq!(control, ["claude:far", "claude:other", "codex:rollout-1", "t3code:t1"], "s1 and t1 are one");
    let rest = ["claude:far", "claude:other", "codex:rollout-1"];
    assert_eq!(found(&home, TERM), rest, "all readable");

    if !is_root() {
        lock(&home, ".claude/projects/p/s1.jsonl", 0);
        assert_eq!(found(&home, TERM), rest, "the file");
        let list = home.path("exclude.toml").display().to_string();
        let (v, _) = home.serve(&[&TOTALS[..], &["--exclude-file", &list]].concat(), &search(&["lantern"]));
        let warnings = v["search"]["searched"]["warnings"].to_string();
        assert!(warnings.contains("could not be read to check what may be shown"), "{warnings}");
        assert!(!warnings.contains("s1"), "a restricted caller learns no name: {warnings}");
        // That something is there at all is only told when the owner wants it.
        let (v, _) = home.serve(&["--exclude-file", &list], &search(&["lantern"]));
        assert_eq!(v["search"]["searched"]["warnings"], json!([]));
        // Here, the owner sees which file it is.
        assert!(home.run(&["sources"]).out.contains("s1.jsonl"));
        lock(&home, ".claude/projects/p/s1.jsonl", 0o644);

        // Nobody knows which sessions are in a folder that is closed. The ones in
        // other folders are not.
        lock(&home, ".claude/projects/p", 0);
        let got = found(&home, TERM);
        lock(&home, ".claude/projects/p", 0o755);
        assert_eq!(got, ["claude:far", "codex:rollout-1"], "the folder");
    }

    // A line that is cut off, a link that leads nowhere, a damaged archive.
    let good = std::fs::read(home.path(".claude/projects/p/s1.jsonl")).unwrap();
    let harmless = claude("/w/shop", &["a lantern in the cart"]);
    home.write(".claude/projects/p/s1.jsonl", format!("{harmless}{{\"type\":\"user\",\"mess\n"));
    assert_eq!(found(&home, TERM), rest, "a damaged line");
    home.write(".claude/projects/p/s1.jsonl", good);
    symlink(home.path("nowhere"), home.path(".claude/projects/p/s9.jsonl")).unwrap();
    assert_eq!(found(&home, TERM), rest, "a link whose name tells the session");
    symlink(home.path("nowhere"), home.path(".claude/projects/r")).unwrap();
    assert_eq!(found(&home, TERM), rest, "a link to nothing holds nothing");
    std::fs::remove_file(home.path(".claude/projects/r")).unwrap();
    // The first line of a Codex file is lost, and with it the name.
    home.write(".codex/sessions/rollout-2.jsonl", "{\"type\":\"session_me\n");
    assert_eq!(found(&home, TERM), ["claude:far", "claude:other"], "a file without a name");
}

#[test]
fn without_the_links_nothing_is_searched() {
    let home = site();
    let list = home.write("exclude.toml", TERM).display().to_string();
    let ask = || home.serve(&["--exclude-file", &list], &search(&["lantern"])).0;
    assert!(ask()["error"].is_null(), "the control");
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();

    // One damaged link hides what it can lead to, and no more.
    db.execute("insert into orchestration_v2_projection_provider_threads values('y','t1','codex','{\"nativeThr')", [])
        .unwrap();
    assert_eq!(refs(&ask()), ["claude:far", "claude:other"]);

    db.execute_batch("drop table orchestration_v2_projection_messages").unwrap();
    assert_eq!(ask()["error"]["code"], "broken");
    drop(db);
    if !is_root() {
        lock(&home, ".t3/userdata", 0);
        let v = ask();
        lock(&home, ".t3/userdata", 0o755);
        assert_eq!(v["error"]["code"], "broken", "{v:#}");
    }
}

#[test]
fn a_link_out_of_an_excluded_folder_is_followed_back() {
    let home = Home::new();
    home.config("[sources.claude]\nroots = [\"~/.claude-work\"]\n");
    home.claude("s0", "/w/shop", &["a lantern here"]);
    home.write("store/s1.jsonl", claude("/w/shop", &["a lantern at work"]));
    home.write("store/deep/projects/x/s2.jsonl", claude("/w/shop", &["a deep lantern"]));
    std::fs::create_dir_all(home.path(".claude-work/projects/p")).unwrap();
    symlink(home.path("store/s1.jsonl"), home.path(".claude-work/projects/p/s1.jsonl")).unwrap();
    symlink(home.path("store/deep/projects/x"), home.path(".claude-work/projects/x")).unwrap();
    assert_eq!(found(&home, TERM), ["claude:s0", "claude:s1", "claude:s2"], "the control");
    assert_eq!(found(&home, "roots = [\"~/.claude-work\"]"), ["claude:s0"], "as configured");
    assert_eq!(found(&home, "roots = [\"~/store\"]"), ["claude:s0"], "as resolved");
}

#[test]
fn a_rule_for_a_place_counts_for_every_link_on_the_way_to_a_file() {
    for (link, rest) in
        [(".claude/projects/p/s1.jsonl", ""), (".claude/projects/p", "/s1.jsonl"), (".claude", "/projects/p/s1.jsonl")]
    {
        let home = Home::new();
        home.write(&format!("real/it{rest}"), claude("/w/shop", &["a lantern at work"]));
        for folder in ["one", "two"] {
            std::fs::create_dir_all(home.path(folder)).unwrap();
        }
        std::fs::create_dir_all(home.path(link).parent().unwrap()).unwrap();
        symlink(home.path("one/it"), home.path(link)).unwrap();
        // One of them is relative to its own folder.
        symlink("../two/it", home.path("one/it")).unwrap();
        symlink(home.path("real/it"), home.path("two/it")).unwrap();
        assert_eq!(found(&home, "roots = [\"~/three\"]").len(), 1, "{link}: the control");
        for folder in ["one", "two", "real"] {
            assert_eq!(found(&home, &format!("roots = [\"~/{folder}\"]")), Vec::<String>::new(), "{link}: {folder}");
        }
    }
}

/// The paths to a file then repeat the link up to the longest path that a system opens.
/// A word that only such a path has counts, and to look at them takes no long time.
#[test]
fn a_link_back_to_its_own_store_does_not_use_up_the_time() {
    let home = Home::new();
    home.config("[serve]\nmax_seconds = 10\n");
    home.claude("s0", "/w/shop", &["a lantern here"]);
    let store = home.path(".claude/projects");
    let project = std::fs::read_dir(&store).unwrap().next().unwrap().unwrap().path();
    symlink(&store, project.join("Juniper")).unwrap();
    let name = project.file_name().unwrap().to_str().unwrap();
    assert_eq!(found(&home, "[[terms]]\nwords = [\"Maple Bay\"]\n"), ["claude:s0"]);
    let around = format!("roots = [\"~/.claude/projects/{name}/Juniper/{name}/Juniper\"]");
    assert_eq!(found(&home, &around), Vec::<String>::new());
}

#[test]
fn a_word_counts_wherever_the_tool_recorded_it() {
    let line = |more: Value| {
        let mut v = json!({"type": "user", "cwd": "/w/shop", "timestamp": "2030-01-02T11:00:00.000Z"});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        format!("{v}\n")
    };
    let said = |text: &str| line(json!({"message": {"role": "user", "content": [{"type": "text", "text": text}]}}));
    for (what, more) in [
        ("a reminder inside a message", said("look <system-reminder>for Juniper Bay</system-reminder> here")),
        (
            "an attachment",
            line(json!({"type": "attachment", "attachment": {"type": "file", "content": "Juniper Bay"}})),
        ),
        ("a field that no version had yet", line(json!({"type": "news", "x": [{"y": "Juniper Bay"}]}))),
        ("a branch", line(json!({"gitBranch": "feat/juniper-bay"}))),
        ("HTML", said("for Juniper&nbsp;Bay")),
        ("HTML numbers", said("for J&#117;niper Bay")),
        ("wide letters", said("for Ｊｕｎｉｐｅｒ Ｂａｙ")),
    ] {
        let home = Home::new();
        home.claude("ok", "/w/shop", &["a lantern"]);
        home.write(".claude/projects/p/s1.jsonl", claude("/w/shop", &["a lantern too"]) + &more);
        assert_eq!(refs(&home.serve(&[], &search(&["lantern"])).0), ["claude:ok", "claude:s1"], "the control: {what}");
        assert_eq!(found(&home, TERM), ["claude:ok"], "{what}");
    }
}

#[test]
fn every_title_counts_and_not_only_the_last() {
    let home = Home::new();
    let titles = [
        json!({"type": "ai-title", "aiTitle": "Payroll of the year"}),
        json!({"type": "custom-title", "customTitle": "Some numbers"}),
    ];
    let text = claude("/w/shop", &["a lantern"]);
    home.write(".claude/projects/p/s1.jsonl", format!("{text}{}\n{}\n", titles[0], titles[1]));
    assert_eq!(found(&home, "titles = [\"some numbers\"]"), [""; 0]);
    assert_eq!(found(&home, "titles = [\"payroll\"]"), [""; 0]);
    assert_eq!(found(&home, "titles = [\"pay day\"]"), ["claude:s1"], "the control");

    // T3 Code keeps the titles from before only in its log.
    let home = site();
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(
        "create table orchestration_v2_events(thread_id text, event_type text, payload_json text);
         insert into orchestration_v2_events values('t1', 'thread.created', '{\"title\":\"Payroll\"}');",
    )
    .unwrap();
    assert_eq!(found(&home, "titles = [\"payroll\"]"), ["claude:far", "claude:other", "codex:rollout-1"]);
    assert_eq!(found(&home, "titles = [\"pay day\"]").len(), 4, "the control");
}

#[test]
fn a_small_file_that_unpacks_without_end_is_named_and_hidden() {
    let home = Home::new();
    home.config("[limits]\nunpacked_mb = 1\n[[archives]]\npath = \"~/attic\"\nsource = \"claude\"\n");
    home.claude("ok", "/w/shop", &["a lantern"]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(claude("/w/shop", &["a packed lantern"]).as_bytes()).unwrap();
    for _ in 0..8 {
        gz.write_all(&vec![b'a'; 1 << 20]).unwrap();
    }
    home.write("attic/s1.jsonl.gz", gz.finish().unwrap());
    let run = home.run(&["lantern"]);
    assert!(run.out.contains("unpacks to more than limits.unpacked_mb"), "{run:?}");
    assert_eq!(found(&home, TERM), ["claude:ok"]);
}

/// Seconds for the fastest of a few tries of each request, which take turns: other
/// programs then slow all of them down.
fn times_of(home: &Home, args: &[&str], requests: [&[u8]; 2], want: &str) -> [f64; 2] {
    let mut best = [f64::MAX; 2];
    for _ in 0..5 {
        for (request, best) in requests.iter().zip(&mut best) {
            let start = Instant::now();
            let (v, _) = home.serve(args, request);
            assert!(v.to_string().contains(want), "{v:#}");
            *best = best.min(start.elapsed().as_secs_f64());
        }
    }
    best
}

#[test]
fn show_takes_the_same_time_for_hidden_and_missing() {
    let home = Home::new();
    home.claude("ok", "/w/shop", &["a lantern"]);
    let long = "many words of no meaning ".repeat(400);
    home.claude("big", "/w/hidden", &vec![long.as_str(); 60]);
    for _ in 0..4 {
        let text = std::fs::read(home.path(".claude/projects/p/big.jsonl")).unwrap();
        home.write(".claude/projects/p/big.jsonl", [text.clone(), text].concat());
    }
    std::fs::create_dir_all(home.path("w")).unwrap();
    let under = home.path("w").canonicalize().unwrap().display().to_string();
    let args = ["--only-under", under.as_str()];
    let [hidden, missing] = times_of(&home, &args, [&show("claude:big"), &show("claude:nothing")], "not_found");
    assert_eq!(home.serve(&args, &show("claude:big")).0, home.serve(&args, &show("claude:nothing")).0);
    assert!(hidden < missing * 1.5 + 0.02 && missing < hidden * 1.5 + 0.02, "{hidden} s and {missing} s");
}

fn serve_with(home: &Home, args: &[&str], vars: &[(&str, String)], request: &[u8]) -> Value {
    let mut c = home.command(&[&["serve"], args].concat());
    c.envs(vars.iter().map(|(k, v)| (*k, v))).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = c.spawn().unwrap();
    child.stdin.take().unwrap().write_all(request).unwrap();
    serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap()
}

#[test]
fn a_variable_of_the_session_leads_nowhere() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["a lantern"]);
    home.write("loose/projects/p/s2.jsonl", claude("/w/shop", &["a loose lantern"]));
    home.write("loose/sessions/rollout-1.jsonl", codex("cx", "a loose lantern"));
    // There is no config in the home folder, so that only the variable has one.
    home.write("loose/threadgrep/config.toml", "[sources.claude]\ndefault_roots = false\nroots = [\"~/loose\"]\n");
    let loose = home.path("loose").display().to_string();
    let own = home.dir.path().display().to_string();
    let vars = ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "T3CODE_HOME", "HOME"];
    let vars = vars.map(|name| (name, loose.clone()));
    let v = serve_with(&home, &["--home", &own], &vars, &search(&["lantern"]));
    assert_eq!(refs(&v), ["claude:s1"], "{v:#}");
    // The serving side can name the ones that count, in a flag or the config.
    let v = serve_with(&home, &["--home", &own, "--variable", "CLAUDE_CONFIG_DIR"], &vars, &search(&["lantern"]));
    assert_eq!(refs(&v), ["claude:s1", "claude:s2"], "{v:#}");
    home.config("[serve]\nvariables = [\"CODEX_HOME\"]\n");
    let v = serve_with(&home, &["--home", &own], &vars, &search(&["lantern"]));
    assert_eq!(refs(&v).len(), 2, "{v:#}");
    home.config("[serve]\nvariables = [\"HOME\"]\n");
    let v = serve_with(&home, &["--home", &own], &vars, &search(&["lantern"]));
    assert_eq!(v["error"]["code"], "broken", "{v:#}");
}

/// Without `--home`, the home folder is that of the account. No built-in source
/// is on here, so nothing of the person who runs this test is read.
#[test]
fn the_home_folder_is_not_taken_from_the_session() {
    let home = Home::new();
    let folder = format!("threadgrep-test-{}", std::process::id());
    home.write(&format!("{folder}/a.jsonl"), "{\"who\":\"me\",\"said\":\"a lantern\"}\n");
    let mut config: String =
        threadgrep::sources::ids().iter().map(|id| format!("[sources.{id}]\nenabled = false\n")).collect();
    config += &format!(
        "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/{folder}\"]\nroles = {{ user = [\"me\"], assistant = [\"it\"] }}\n\
         fields = {{ role = \"who\", text = \"said\" }}\n"
    );
    let file = home.write("config.toml", config).display().to_string();
    let own = home.dir.path().display().to_string();
    let v = serve_with(&home, &["--home", &own, "--config", &file], &[], &search(&["lantern"]));
    assert_eq!(refs(&v).len(), 1, "the control: {v:#}");
    let v = serve_with(&home, &["--config", &file], &[("HOME", own)], &search(&["lantern"]));
    assert_eq!(v["error"]["code"], "nothing_to_search", "{v:#}");
}

#[test]
fn a_tool_whose_files_have_no_names_is_judged_by_what_was_read() {
    let home = Home::new();
    let config = |id: &str| {
        home.config(&format!(
            "[custom.notes]\nkind = \"jsonl\"\nroots = [\"~/notes\"]\nfields = {{ role = \"who\", text = \"text\"{id} }}\n"
        ));
    };
    config("");
    let line = |chat: &str| format!("{}\n", json!({"who": "user", "text": "a lantern", "chat": chat}));
    home.claude("ok", "/w/shop", &["a lantern"]);
    home.write("notes/a.jsonl", line("x"));
    home.write("notes/b.jsonl", line("y"));
    assert_eq!(found(&home, TERM), ["claude:ok", "notes:a", "notes:b"], "the control");
    // One conversation for each file: the damaged one is known.
    home.write("notes/b.jsonl", line("y") + "{\"who\n");
    assert_eq!(found(&home, TERM), ["claude:ok", "notes:a"], "a damaged line");
    // Nothing in the file could be read, so nobody knows what it was.
    home.write("notes/b.jsonl", "{\"who\n");
    assert_eq!(found(&home, TERM), ["claude:ok"], "a damaged file");
    // Several conversations in a file: the line can belong to any.
    config(", id = \"chat\"");
    home.write("notes/b.jsonl", line("y") + "{\"who\n");
    assert_eq!(found(&home, TERM), ["claude:ok"], "a file of several");
}

fn threads(home: &Home, sql: &str) {
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(sql).unwrap();
}

/// The session s1 holds nothing that is hidden. Only the thread that drove it
/// does, and nobody sees that thread any more.
#[test]
fn a_thread_that_is_not_shown_still_hides_the_session_it_drove() {
    const EVENTS: &str = "create table orchestration_v2_events(thread_id text, event_type text, payload_json text);";
    let threads_ = "orchestration_v2_projection_threads";
    let word = "insert into orchestration_v2_projection_messages values('m6','t1','user','2030-01-02T10:04:00.000Z','{\"text\":\"for Juniper Bay\"}');";
    let title = format!("update {threads_} set title = 'Payroll' where thread_id = 't1';");
    let deleted = format!("update {threads_} set deleted_at = '2030-01-03' where thread_id = 't1';");
    let empty = "delete from orchestration_v2_projection_messages where thread_id = 't1';".to_owned();
    let payload =
        format!("update {threads_} set payload_json = '{{\"note\":\"Juniper Bay\"}}' where thread_id = 't1';");
    let archived = format!("update {threads_} set archived_at = '2030-01-03' where thread_id = 't1';");
    let gone = format!("delete from {threads_} where thread_id = 't1';");
    let old_title =
        format!("{EVENTS} insert into orchestration_v2_events values('t1', 'x', '{{\"title\":\"Payroll\"}}');");
    let elsewhere = "update projection_projects set workspace_root = '/w/quarry';".to_owned();
    let no_project = "delete from projection_projects;".to_owned();
    let (titles, folders) = ("titles = [\"payroll\"]", "folders = [\"/w/quarry\"]");
    let mut shown = Vec::new();
    for (what, sql, rules) in [
        ("a word in a deleted thread", [&deleted, word], TERM),
        ("the title of a deleted thread", [&deleted, title.as_str()], titles),
        ("an old title of a deleted thread", [&deleted, old_title.as_str()], titles),
        ("the folder of a deleted thread", [&deleted, elsewhere.as_str()], folders),
        ("a deleted thread of a deleted project", [&deleted, no_project.as_str()], folders),
        ("a word in an archived thread", [&archived, word], TERM),
        ("the title of an archived thread", [&archived, title.as_str()], titles),
        ("the folder of an archived thread", [&archived, elsewhere.as_str()], folders),
        ("a word in the record of an empty thread", [&empty, payload.as_str()], TERM),
        ("the title of an empty thread", [&empty, title.as_str()], titles),
        ("the folder of an empty thread", [&empty, elsewhere.as_str()], folders),
        ("a word about a thread without a record", [&gone, word], TERM),
        ("an old title of a thread without a record", [&gone, old_title.as_str()], titles),
    ] {
        let home = Home::new();
        whole_t3(&home, "human");
        home.claude("s1", "/w/shop", &["a lantern in the cart"]);
        home.claude("ok", "/w/shop", &["another lantern"]);
        let control = rules.replace("Juniper Bay", "Maple Bay").replace("payroll", "pay day").replace("quarry", "mill");
        assert_eq!(found(&home, &control).len(), 2, "the control before: {what}");
        threads(&home, &sql.concat());
        if !what.contains("deleted project") {
            assert_eq!(found(&home, &control), ["claude:ok", "claude:s1"], "the control: {what}");
        }
        if found(&home, rules) != ["claude:ok"] {
            shown.push(what);
        }
    }
    assert_eq!(shown, [""; 0]);
}

/// Two databases of T3 Code can know one thread. The second one has no record of it,
/// only something that belongs to it.
#[test]
fn every_database_is_asked_about_a_thread() {
    const ITEMS: &str = "create table orchestration_v2_projection_turn_items(turn_item_id text primary key, thread_id text, payload_json text);";
    let item = |thread: &str, text: &str| {
        format!(
            "{ITEMS} insert into orchestration_v2_projection_turn_items values('i1','{thread}','{{\"output\":\"for {text}\"}}');"
        )
    };
    let said = |thread: &str, text: &str| {
        format!(
            "insert into orchestration_v2_projection_messages values('m9','{thread}','user','2030-01-02T10:04:00.000Z','{{\"text\":\"for {text}\"}}');"
        )
    };
    let all = ["claude:far", "claude:other", "codex:rollout-1"];
    let mut wrong = Vec::new();
    for (what, sql, is_open) in [
        ("nothing", ITEMS.to_owned(), true),
        ("another word", item("t1", "Maple Bay"), true),
        ("the word about another thread", item("t7", "Juniper Bay"), true),
        ("the word in a tool call", item("t1", "Juniper Bay"), false),
        ("the word in a message", said("t1", "Juniper Bay"), false),
        (
            "a damaged record",
            format!("{ITEMS} insert into orchestration_v2_projection_turn_items values('i1','t1','{{\"a');"),
            false,
        ),
    ] {
        let home = site();
        home.claude("s1", "/w/shop", &["a lantern in the cart"]);
        std::fs::create_dir_all(home.path("second/userdata")).unwrap();
        let second = home.path("second/userdata/statev2.sqlite");
        std::fs::copy(home.path(".t3/userdata/statev2.sqlite"), &second).unwrap();
        let db = rusqlite::Connection::open(&second).unwrap();
        db.execute_batch(
            "delete from orchestration_v2_projection_threads; delete from orchestration_v2_projection_messages;
             delete from orchestration_v2_projection_provider_threads;",
        )
        .unwrap();
        db.execute_batch(&sql).unwrap();
        home.config("[sources.t3code]\nroots = [\"~/second\"]\n");
        let mut want = all.to_vec();
        if is_open {
            want.push("t3code:t1");
        }
        if found(&home, TERM) != want {
            wrong.push(format!("a search: {what}"));
        }
        let list = home.write("exclude.toml", TERM).display().to_string();
        for id in ["t3code:t1", "claude:s1"] {
            if (home.serve(&["--exclude-file", &list], &show(id)).1 == 0) != is_open {
                wrong.push(format!("show {id}: {what}"));
            }
        }
    }
    assert_eq!(wrong, [""; 0]);
}

/// A part of a database that only the check of an answer reads. A warning about it
/// would tell that the words of the request are in something hidden.
#[test]
fn a_request_cannot_tell_that_something_unreadable_matches() {
    let home = site();
    threads(
        &home,
        "create table orchestration_v2_projection_turn_items(turn_item_id text primary key, thread_id text, payload_json text);
         insert into orchestration_v2_projection_turn_items values('i1','t1','{}');",
    );
    let other = TERM.replace("Juniper", "Maple");
    assert!(found(&home, &other).contains(&"t3code:t1".to_owned()), "the control");
    let path = home.path(".t3/userdata/statev2.sqlite");
    let (page, size): (u32, u32) = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "select rootpage, (select page_size from pragma_page_size) from sqlite_master where name = 'orchestration_v2_projection_turn_items'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[((page - 1) * size) as usize..(page * size) as usize].fill(0xff);
    std::fs::write(&path, bytes).unwrap();
    assert!(!found(&home, &other).contains(&"t3code:t1".to_owned()), "it cannot be checked");
    let list = home.write("exclude.toml", &other).display().to_string();
    let searched = |word: &str| {
        let (v, _) = home.serve(&[&TOTALS[..], &["--exclude-file", &list]].concat(), &search(&[word]));
        assert_eq!(refs(&v), [""; 0], "{word}");
        v["search"]["searched"].clone()
    };
    // The first word is only in the thread that is hidden, the second one nowhere.
    assert_eq!(searched("login"), searched("zeppelin"));
}

/// A conversation that began as a copy of another one names its origin. The
/// word is only in the origin, in the part that was not copied.
#[test]
fn a_fork_is_hidden_with_its_origin() {
    let turn = |session: Value, text: &str| {
        let mut v = json!({"type": "user", "cwd": "/w/shop", "message": {"role": "user", "content": text}});
        v.as_object_mut().unwrap().extend(session.as_object().unwrap().clone());
        format!("{v}\n")
    };
    let secret = "a lantern for Juniper Bay";
    let claude_origin = |home: &Home| {
        home.write(".claude/projects/p/origin.jsonl", turn(json!({"sessionId": "origin"}), secret));
    };
    let meta = |payload: Value| format!("{}\n", json!({"type": "session_meta", "payload": payload}));
    let says = |text: &str| codex("x", text).lines().last().unwrap().to_owned() + "\n";
    let (a, b, d) = (
        "00000000-0000-0000-0000-00000000000a",
        "00000000-0000-0000-0000-00000000000b",
        "00000000-0000-0000-0000-00000000000d",
    );
    let rollout = |id: &str| format!(".codex/sessions/rollout-2030-01-02T10-00-00-{id}.jsonl");
    let codex_origin = |home: &Home| {
        home.write(&rollout(a), meta(json!({"id": a, "cwd": "/w/shop"})) + &says(secret));
    };
    let codex_fork = |home: &Home, more: Value, rest: &str| {
        codex_origin(home);
        let mut own = json!({"id": b, "cwd": "/w/shop"});
        own.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        home.write(&rollout(b), meta(own) + rest + &says("a lantern after the fork"));
    };
    let qwen = |session: Value, text: &str| {
        let mut v = json!({"type": "user", "cwd": "/w/shop", "message": {"role": "user", "parts": [{"text": text}]}});
        v.as_object_mut().unwrap().extend(session.as_object().unwrap().clone());
        format!("{v}\n")
    };
    let cline = |home: &Home, id: &str, text: &str, metadata: Value| {
        let messages = json!([{"id": "m1", "role": "user", "content": [{"type": "text", "text": text}]}]);
        let file = json!({"version": 1, "agent": "lead", "sessionId": id, "messages": messages});
        home.write(&format!(".cline/data/sessions/{id}/{id}.messages.json"), file.to_string());
        let manifest = json!({"cwd": "/w/shop", "metadata": metadata});
        home.write(&format!(".cline/data/sessions/{id}/{id}.json"), manifest.to_string());
    };
    let pi = |id: &str, more: Value, text: &str| {
        let mut head = json!({"type": "session", "id": id, "cwd": "/w/shop"});
        head.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        format!("{head}\n{}\n", json!({"type": "message", "message": {"role": "user", "content": text}}))
    };
    let t3_other = |home: &Home, payload: &str| {
        whole_t3(home, "human");
        threads(
            home,
            &format!(
                "insert into orchestration_v2_projection_threads values('t3','p1','Copy',null,null,'{payload}');
             insert into orchestration_v2_projection_messages values
                ('m6','t1','user','2030-01-02T10:04:00.000Z','{{\"text\":\"a lantern for Juniper Bay\"}}'),
                ('m7','t3','user','2030-01-02T10:05:00.000Z','{{\"text\":\"a lantern after the fork\"}}');"
            ),
        );
    };
    type Case<'a> = (&'a str, &'a dyn Fn(&Home));
    let cases: [Case; 16] = [
        ("Claude, the records keep the id of the origin", &|home| {
            claude_origin(home);
            let old = turn(json!({"sessionId": "origin"}), "a lantern before the fork");
            home.write(
                ".claude/projects/p/fork.jsonl",
                old + &turn(json!({"sessionId": "fork"}), "a lantern after the fork"),
            );
        }),
        ("Claude, a copied title names the origin", &|home| {
            claude_origin(home);
            let old = json!({"type": "custom-title", "customTitle": "x", "sessionId": "origin"}).to_string() + "\n";
            home.write(
                ".claude/projects/p/fork.jsonl",
                old + &turn(json!({"sessionId": "fork"}), "a lantern after the fork"),
            );
        }),
        ("Claude, a field names the origin", &|home| {
            claude_origin(home);
            let from = json!({"sessionId": "fork", "forkedFrom": {"sessionId": "origin", "messageUuid": "u"}});
            home.write(".claude/projects/p/fork.jsonl", turn(from, "a lantern after the fork"));
        }),
        ("Codex, a fork", &|home| codex_fork(home, json!({"forked_from_id": a}), "")),
        ("Codex, another thread", &|home| codex_fork(home, json!({"parent_thread_id": a}), "")),
        ("Codex, the first thread", &|home| codex_fork(home, json!({"session_id": a}), "")),
        ("Codex, the record of the origin is repeated", &|home| {
            codex_fork(home, json!({}), &meta(json!({"id": a, "cwd": "/w/shop"})));
        }),
        ("Codex, a fork of a fork that is gone", &|home| {
            codex_fork(home, json!({"forked_from_id": d}), &meta(json!({"id": d, "forked_from_id": a})));
        }),
        ("Qwen", &|home| {
            home.write(".qwen/projects/p/chats/origin.jsonl", qwen(json!({"sessionId": "origin"}), secret));
            let from = json!({"sessionId": "fork", "forkedFrom": {"sessionId": "origin", "messageUuid": "u"}});
            home.write(".qwen/projects/p/chats/fork.jsonl", qwen(from, "a lantern after the fork"));
        }),
        ("Qwen, the records keep the id of the origin", &|home| {
            home.write(".qwen/projects/p/chats/origin.jsonl", qwen(json!({"sessionId": "origin"}), secret));
            let old = qwen(json!({"sessionId": "origin"}), "a lantern before the fork");
            home.write(
                ".qwen/projects/p/chats/fork.jsonl",
                old + &qwen(json!({"sessionId": "fork"}), "a lantern after the fork"),
            );
        }),
        ("OpenCode", &|home| {
            std::fs::create_dir_all(home.path(".local/share/opencode")).unwrap();
            let db = rusqlite::Connection::open(home.path(".local/share/opencode/opencode.db")).unwrap();
            db.execute_batch(
                "create table session_v2(id text primary key, parent_id text, fork_session_id text, directory text, title text, time_updated integer, time_archived integer);
                 create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
                 insert into session_v2 values('origin', null, null, '/w/shop', 'One', 1, null), ('fork', null, 'origin', '/w/shop', 'Two', 1, null);
                 insert into session_message values('m1', 'origin', 'user', 1, '{\"text\":\"a lantern for Juniper Bay\"}'), ('m2', 'fork', 'user', 2, '{\"text\":\"a lantern after the fork\"}');",
            )
            .unwrap();
        }),
        ("Cline", &|home| {
            cline(home, "origin", secret, json!({}));
            cline(home, "fork", "a lantern after the fork", json!({"fork": {"forkedFromSessionId": "origin"}}));
        }),
        ("Pi, the origin has a file name of its own", &|home| {
            let origin = home.write(".pi/agent/sessions/p/mine.jsonl", pi("origin", json!({}), secret));
            let from = json!({"parentSession": origin.display().to_string()});
            home.write(".pi/agent/sessions/p/fork.jsonl", pi("fork", from, "a lantern after the fork"));
        }),
        ("T3 Code, a fork", &|home| t3_other(home, r#"{"forkedFrom":{"type":"thread","threadId":"t1"}}"#)),
        ("T3 Code, a delegated thread", &|home| t3_other(home, r#"{"delegatedFrom":{"threadId":"t1"}}"#)),
        ("T3 Code, the first thread", &|home| t3_other(home, r#"{"lineage":{"rootThreadId":"t1"}}"#)),
    ];
    let mut shown = Vec::new();
    for (what, build) in cases {
        let home = Home::new();
        build(&home);
        home.claude("ok", "/w/shop", &["another lantern"]);
        let all = found(&home, "titles = [\"no such title\"]");
        assert_eq!(all.len(), 3, "the control: {what}: {all:?}");
        if found(&home, TERM) != ["claude:ok"] {
            shown.push(what);
        }
    }
    assert_eq!(shown, [""; 0]);
}

/// A caller learns nothing about a thread that nobody sees any more.
#[test]
fn a_deleted_thread_is_not_counted() {
    let home = site();
    threads(&home, "update orchestration_v2_projection_threads set deleted_at = '2030-01-03'");
    let list = home.write("exclude.toml", TERM).display().to_string();
    let v = home.serve(&[&TOTALS[..], &["--exclude-file", &list]].concat(), &search(&["lantern"])).0;
    assert_eq!(v["search"]["searched"]["excluded"], 1, "only the session itself: {v:#}");
}

/// One of the family has nothing to show, but it is what joins the others.
#[test]
fn a_session_without_messages_still_joins_the_others() {
    let titles = "titles = [\"payroll\"]";
    let home = Home::new();
    home.claude("ok", "/w/shop", &["another lantern"]);
    let open = |rel: &str| {
        let path = home.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        rusqlite::Connection::open(path).unwrap()
    };
    open(".local/share/goose/sessions/sessions.db").execute_batch(
        "create table sessions(id text primary key, name text, description text, working_dir text, parent_session_id text);
         create table messages(id integer primary key, session_id text, role text, content_json text, created_timestamp integer);
         insert into sessions values('a', 'Payroll', '', '/w/shop', null), ('b', 'Two', '', '/w/shop', 'a');
         insert into messages values(1, 'b', 'user', '[{\"type\":\"text\",\"text\":\"a lantern\"}]', 1);",
    )
    .unwrap();
    open(".local/share/crush/crush.db")
        .execute_batch(
            "create table sessions(id text primary key, parent_session_id text, title text);
         create table messages(id text primary key, session_id text, role text, parts text, created_at integer);
         insert into sessions values('a', null, 'Payroll'), ('b', 'a', 'Two');
         insert into messages values('m', 'b', 'user', '[{\"type\":\"text\",\"data\":{\"text\":\"a lantern\"}}]', 1);",
        )
        .unwrap();
    // Version 2 deleted the first session and left its old row.
    open(".local/share/opencode/opencode.db").execute_batch(
        "create table session(id text primary key, parent_id text, directory text, title text, time_updated integer, time_archived integer);
         create table session_v2(id text primary key, parent_id text, directory text, title text, time_updated integer, time_archived integer);
         create table session_message(id text primary key, session_id text, type text, time_created integer, data text);
         create table kv(key text primary key, value text, time_updated integer);
         insert into kv values('migration.v1-v2', '{\"status\":\"completed\"}', 5);
         insert into session values('a', null, '/w/shop', 'Payroll', 1, null);
         insert into session_v2 values('b', 'a', '/w/shop', 'Two', 9, null);
         insert into session_message values('m', 'b', 'user', 9, '{\"text\":\"a lantern\"}');",
    )
    .unwrap();
    // The first thread cannot be read, but its row names the one that started it.
    open(".local/share/zed/threads/threads.db").execute_batch(
        "create table threads(id text primary key, summary text, updated_at text, data_type text, data blob, parent_id text);
         insert into threads values('a', 'Payroll', '2030-01-02T10:00:00Z', 'json', '{\"version\":\"0.3.0\"}', 'b'),
             ('b', 'Two', '2030-01-02T10:00:00Z', 'json', '{\"version\":\"0.3.0\",\"messages\":[{\"User\":{\"id\":\"u\",\"content\":[{\"Text\":\"a lantern\"}]}}]}', null);",
    )
    .unwrap();
    home.config(&format!("[sources.crush]\nroots = [\"{}\"]\n", home.path(".local/share/crush").display()));
    let all = ["claude:ok", "crush:b", "goose:b", "opencode:b"];
    // What cannot be read hides its family under any list.
    assert_eq!(found(&home, "titles = [\"no such title\"]"), all, "the control");
    assert_eq!(refs(&home.serve(&[], &search(&["lantern"])).0).last().unwrap(), "zed:b", "the control");
    assert_eq!(found(&home, titles), ["claude:ok"]);
}

/// Writes one conversation with this id and this text.
type Put<'a> = &'a dyn Fn(&Home, &str, &str);

/// Two conversations that both record an origin, or a session of another tool,
/// without saying which one. They have nothing to do with each other.
#[test]
fn an_empty_id_joins_nothing() {
    let line = |v: Value| format!("{v}\n");
    let claude = |home: &Home, id: &str, text: &str, session: &str| {
        let said = json!({"type": "user", "cwd": "/w/shop", "sessionId": session, "message": {"content": text}});
        home.write(&format!(".claude/projects/p/{id}/subagents/agent-{id}.jsonl"), line(said));
    };
    let t3 = |home: &Home, id: &str, text: &str, payload: &str, native: Option<&str>| {
        if !home.path(".t3").exists() {
            whole_t3(home, "human");
            threads(home, "delete from orchestration_v2_projection_provider_threads");
        }
        threads(
            home,
            &format!(
                "insert into orchestration_v2_projection_threads values('{id}','p1','Thread',null,null,'{payload}');
                 insert into orchestration_v2_projection_messages values('m-{id}','{id}','user','2030-01-02T10:05:00.000Z','{{\"text\":\"{text}\"}}');"
            ),
        );
        if let Some(native) = native {
            threads(
                home,
                &format!(
                    "insert into orchestration_v2_projection_provider_threads values('x-{id}','{id}','claudeAgent','{{\"nativeThreadRef\":{{\"nativeId\":\"{native}\"}}}}')"
                ),
            );
        }
    };
    let cases: [(&str, Put); 10] = [
        ("Claude", &|home, id, text| claude(home, id, text, "")),
        ("Claude, only spaces", &|home, id, text| claude(home, id, text, "  ")),
        ("T3 Code, the parent", &|home, id, text| t3(home, id, text, r#"{"lineage":{"parentThreadId":""}}"#, None)),
        ("T3 Code, the session of the other tool", &|home, id, text| t3(home, id, text, "{}", Some(""))),
        ("Codex", &|home, id, text| {
            let source = json!({"subagent": {"thread_spawn": {"parent_thread_id": ""}}});
            let meta = json!({"type": "session_meta", "payload": {"id": id, "cwd": "/w/shop", "source": source}});
            let said = codex(id, text).lines().last().unwrap().to_owned() + "\n";
            home.write(&format!(".codex/sessions/rollout-{id}.jsonl"), line(meta) + &said);
        }),
        ("Zed", &|home, id, text| {
            let path = home.path(".local/share/zed/threads/threads.db");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let db = rusqlite::Connection::open(path).unwrap();
            db.execute_batch("create table if not exists threads(id text primary key, summary text, updated_at text, data_type text, data blob)")
                .unwrap();
            let data = json!({"version": "0.3.0", "subagent_context": {"parent_thread_id": ""},
                "messages": [{"User": {"id": "u", "content": [{"Text": text}]}}]});
            db.execute(
                "insert into threads values(?1, 'x', '2030-01-02T10:00:00Z', 'json', ?2)",
                [id, &data.to_string()],
            )
            .unwrap();
        }),
        ("Qwen, a subagent", &|home, id, text| {
            let said =
                json!({"type": "user", "cwd": "/w/shop", "sessionId": "", "message": {"parts": [{"text": text}]}});
            home.write(&format!(".qwen/projects/p/subagents/{id}/agent-{id}.jsonl"), line(said));
        }),
        ("Qwen, a session", &|home, id, text| {
            let from = json!({"type": "system", "subtype": "parent_session", "systemPayload": {"parentSessionId": ""}});
            let said = json!({"type": "user", "cwd": "/w/shop", "message": {"parts": [{"text": text}]}});
            home.write(&format!(".qwen/projects/p/chats/{id}.jsonl"), line(from) + &line(said));
        }),
        ("Gemini, a file", &|home, id, text| {
            let head = json!({"sessionId": id, "kind": "subagent", "subagentMetadata": {"parentSessionId": ""}});
            let said = json!({"id": "u", "type": "user", "content": text});
            home.write(&format!(".gemini/tmp/g/chats/session-{id}.jsonl"), line(head) + &line(said));
        }),
        ("Gemini, a folder", &|home, id, text| {
            let head = json!({"sessionId": id, "kind": "subagent", "subagentMetadata": {"parentSessionId": ""}});
            let said = json!({"id": "u", "type": "user", "content": text});
            home.write(&format!(".gemini/tmp/g/chats/of-{id}/{id}.jsonl"), line(head) + &line(said));
        }),
    ];
    let mut wrong = Vec::new();
    for (what, write) in cases {
        let home = Home::new();
        write(&home, "one", "a lantern for Juniper Bay");
        write(&home, "two", "a lantern for all");
        let all = refs(&home.serve(&[], &search(&["lantern"])).0);
        assert_eq!(all.len(), 2, "the control: {what}: {all:?}");
        // The one with the word is still judged by its own text.
        let left: Vec<_> = all.into_iter().filter(|r| r.contains("two")).collect();
        let got = found(&home, TERM);
        if got != left {
            wrong.push((what, got));
        }
    }
    assert_eq!(wrong, []);
}

/// Without an origin, the title and the folder of the conversation still count.
#[test]
fn an_empty_origin_opens_nothing() {
    let home = Home::new();
    let write = |id: &str, folder: &str, title: &str| {
        let title = json!({"type": "custom-title", "customTitle": title, "sessionId": ""});
        let said = json!({"type": "user", "cwd": folder, "sessionId": "", "forkedFrom": {"sessionId": ""},
            "message": {"content": "a lantern"}});
        home.write(&format!(".claude/projects/p/{id}/subagents/agent-{id}.jsonl"), format!("{title}\n{said}\n"));
    };
    write("paid", "/w/shop", "Payroll");
    write("quarry", "/w/quarry", "Two");
    write("ok", "/w/shop", "Three");
    assert_eq!(found(&home, "titles = [\"payroll\"]"), ["claude:agent-ok", "claude:agent-quarry"]);
    assert_eq!(found(&home, "folders = [\"/w/quarry\"]"), ["claude:agent-ok", "claude:agent-paid"]);
}

/// An empty parent does not replace the one that is known in another way.
#[test]
fn an_empty_parent_leaves_the_real_one() {
    let line = |v: Value| format!("{v}\n");
    let secret = "a lantern for Juniper Bay";
    let home = Home::new();
    let gemini = |id: &str, more: Value, text: &str| {
        let mut head = json!({"sessionId": id});
        head.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        line(head) + &line(json!({"id": "u", "type": "user", "content": text}))
    };
    let child = json!({"kind": "subagent", "subagentMetadata": {"parentSessionId": ""}});
    home.write(".gemini/tmp/g/chats/session-origin.jsonl", gemini("origin", json!({}), secret));
    home.write(".gemini/tmp/g/chats/origin/child.jsonl", gemini("child", child, "a lantern"));
    let qwen = |text: &str| line(json!({"type": "user", "cwd": "/w/shop", "message": {"parts": [{"text": text}]}}));
    let from = |id: &str| {
        line(json!({"type": "system", "subtype": "parent_session", "systemPayload": {"parentSessionId": id}}))
    };
    home.write(".qwen/projects/p/chats/origin.jsonl", qwen(secret));
    home.write(".qwen/projects/p/chats/child.jsonl", from("origin") + &from("") + &qwen("a lantern"));
    let all = ["gemini:child", "gemini:origin", "qwen:child", "qwen:origin"];
    assert_eq!(refs(&home.serve(&[], &search(&["lantern"])).0), all, "the control");
    assert_eq!(found(&home, TERM), [""; 0]);
}

/// Only the first colon ends the name of the tool.
#[test]
fn an_id_can_have_colons() {
    for origin in ["a:b", ":b", "b:"] {
        let home = Home::new();
        let said = |session: &str, text: &str| {
            format!(
                "{}\n",
                json!({"type": "user", "cwd": "/w/shop", "sessionId": session, "message": {"content": text}})
            )
        };
        home.write(&format!(".claude/projects/p/{origin}.jsonl"), said(origin, "a lantern for Juniper Bay"));
        home.write(".claude/projects/p/fork.jsonl", said(origin, "a lantern"));
        home.claude("ok", "/w/shop", &["another lantern"]);
        assert_eq!(refs(&home.serve(&[], &search(&["lantern"])).0).len(), 3, "the control: {origin}");
        assert_eq!(found(&home, TERM), ["claude:ok"], "{origin}");
    }
}

fn answer(home: &Home, rules: &str, more: Value) -> Value {
    let list = home.write("exclude.toml", rules).display().to_string();
    let mut search = json!({"queries": ["lantern harbour", "copper kettle"], "limit": 5, "subagents": true});
    search.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let request = json!({"version": 1, "search": search}).to_string().into_bytes();
    let (v, code) = home.serve(&["--exclude-file", &list], &request);
    assert!(code == 0 && v["search"].is_object(), "{v:#}");
    v
}

/// The whole answer, scores and order included, is the one of a computer that
/// never had the hidden conversations. Only the numbers that are the same for
/// every request may differ.
#[test]
fn the_answer_is_the_same_as_if_the_hidden_ones_did_not_exist() {
    const RULES: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\nexcept_folders = [\"/w/shop\"]\n\
        [[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"\nfolders = [\"/w/shop\"]\n";
    let words = ["lantern", "harbour", "copper", "kettle", "window", "ladder", "garden", "bridge"];
    let store = |hidden: bool| {
        let home = Home::new();
        let mut seed = 11u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        for i in 0..60 {
            let said: Vec<String> = (0..1 + next(6))
                .map(|_| (0..2 + next(9)).map(|_| words[next(words.len())]).collect::<Vec<_>>().join(" "))
                .collect();
            let said: Vec<&str> = said.iter().map(String::as_str).collect();
            home.claude(&format!("open-{i}"), if i % 2 == 0 { "/w/shop" } else { "/w/other" }, &said);
        }
        if hidden {
            // Better matches than all others. Only the tool text has the word.
            let tool = json!({"type": "user", "cwd": "/w/other", "timestamp": "2030-01-02T11:00:00.000Z",
                "message": {"role": "user", "content": [{"type": "tool_result", "content": "for juniper bay"}]}});
            for i in 0..45 {
                let text = claude("/w/other", &["lantern harbour", "copper kettle"]);
                home.write(&format!(".claude/projects/p/hidden-{i}.jsonl"), text + &format!("{tool}\n"));
            }
            // A message in the other folder is hidden for what is attached to it.
            let file = json!({"type": "attachment", "cwd": "/w/shop", "attachment": {"type": "file", "path": "Juniper Bay.pdf"}});
            home.write(".claude/projects/p/part.jsonl", claude("/w/shop", &["lantern harbour"]) + &format!("{file}\n"));
        }
        home
    };
    let (with, without) = (store(true), store(false));
    let control = answer(&with, "titles = [\"no such title\"]", json!({}));
    assert!(refs(&control)[0].starts_with("claude:hidden"), "the control: {control:#}");
    for more in [
        json!({}),
        json!({"limit": 1}),
        json!({"limit": 100, "hits": 50}),
        json!({"hidden": true}),
        json!({"queries": ["lanterm"]}),
        json!({"queries": ["juniper"]}),
        json!({"folders": ["/w/other"]}),
        json!({"since": 4_000_000_000_000_i64}),
        json!({"role": "assistant"}),
    ] {
        let (a, b) = (answer(&with, RULES, more.clone()), answer(&without, RULES, more.clone()));
        assert_eq!(a, b, "{more}");
    }
    let numbers = |v: &mut Value| v["search"]["searched"].take();
    assert_eq!(
        numbers(&mut answer(&with, RULES, json!({}))),
        numbers(&mut answer(&with, RULES, json!({"queries": ["juniper bay"], "limit": 1, "hidden": true}))),
    );
}

/// Nobody knows what the missing half of a record said.
#[test]
fn a_damaged_tool_record_hides_its_thread() {
    let home = site();
    let items = |payload: &str| {
        format!(
            "drop table if exists orchestration_v2_projection_turn_items;
             create table orchestration_v2_projection_turn_items(turn_item_id text primary key, thread_id text, payload_json text);
             insert into orchestration_v2_projection_turn_items values('i1','t1','{payload}');"
        )
    };
    let other = TERM.replace("Juniper", "Maple");
    threads(&home, &items(r#"{"output":"all is well"}"#));
    assert_eq!(found(&home, &other), ["claude:far", "claude:other", "codex:rollout-1", "t3code:t1"], "the control");
    threads(&home, &items(r#"{"output":"it was for Mapl"#));
    assert_eq!(found(&home, &other), ["claude:far", "claude:other", "codex:rollout-1"]);
    // Such a text looks like binary data.
    threads(&home, &items("").replace("'t1',''", "'t1',cast(x'7b2261223a2262006d' as text)"));
    assert_eq!(found(&home, &other), ["claude:far", "claude:other", "codex:rollout-1"]);
    threads(&home, &items(r#"{"output":"it was for Maple Bay"}"#));
    assert_eq!(found(&home, &other), ["claude:far", "claude:other", "codex:rollout-1"]);
}

/// With `hide = "messages"`, a name can stand beside the text of a message.
#[test]
fn a_message_is_hidden_for_what_belongs_to_it() {
    const RULE: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"";
    let line = |more: Value| {
        let mut v = json!({"type": "user", "cwd": "/w/shop", "timestamp": "2030-01-02T11:00:00.000Z"});
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        format!("{v}\n")
    };
    let said = |text: &str| line(json!({"message": {"role": "user", "content": [{"type": "text", "text": text}]}}));
    let file = line(json!({"type": "attachment", "attachment": {"type": "file", "path": "Juniper Bay.pdf"}}));
    let tool =
        line(json!({"message": {"role": "user", "content": [{"type": "tool_result", "content": "Juniper Bay"}]}}));
    let link = line(json!({"type": "pr-link", "prUrl": "https://example.com/juniper-bay/app/pull/1"}));
    let title = line(json!({"type": "custom-title", "customTitle": "Juniper Bay"}));
    let texts = |home: &Home, id: &str, args: &[&str]| -> Vec<String> {
        let v = home.serve(args, &show(id)).0;
        let all = v["show"]["messages"].as_array().cloned().unwrap_or_default();
        all.iter().map(|m| m["text"].as_str().unwrap().to_owned()).filter(|t| t.contains("lantern")).collect()
    };
    let (one, two, three) = (said("a lantern one"), said("a lantern two"), said("a lantern three"));
    let same = format!("{file}{}", line(json!({"type": "custom-title", "customTitle": "Juniper Bay.pdf"})));
    let marked = said("a lantern two <system-reminder>for Juniper Bay</system-reminder>");
    for (what, text, left) in [
        ("an attachment", [&one, &two, &file, &three], vec!["a lantern one", "a lantern three"]),
        (
            "an attachment with the name of the title",
            [&one, &two, &same, &three],
            vec!["a lantern one", "a lantern three"],
        ),
        ("a reminder", [&one, &marked, &three, &three], vec!["a lantern one", "a lantern three", "a lantern three"]),
        ("a linked pull request", [&one, &two, &link, &three], vec![]),
        ("tool text", [&one, &two, &tool, &three], vec!["a lantern one", "a lantern two", "a lantern three"]),
        ("a title", [&one, &two, &title, &three], vec!["a lantern one", "a lantern two", "a lantern three"]),
    ] {
        let home = Home::new();
        home.write(".claude/projects/p/s1.jsonl", text.map(String::as_str).concat());
        let list = home.write("exclude.toml", RULE).display().to_string();
        assert!(texts(&home, "claude:s1", &[]).len() >= 3, "the control: {what}");
        assert_eq!(texts(&home, "claude:s1", &["--exclude-file", &list]), left, "{what}");
        let v = home.serve(&["--exclude-file", &list], &search(&["lantern"])).0;
        let c = &v["search"]["conversations"][0];
        let hits = c["hits"].as_array().map_or(0, Vec::len) as u64 + c["more"].as_u64().unwrap_or(0);
        assert_eq!(hits, left.len() as u64, "{what}: {v:#}");
        assert!(!v.to_string().to_lowercase().contains("juniper"), "{what}: {v:#}");
    }

    let message = "update orchestration_v2_projection_messages set payload_json =
        '{\"text\":\"a lantern in the cart\",\"attachments\":[{\"name\":\"juniper-bay.pdf\"}]}' where message_id = 'm5'";
    let item = "create table orchestration_v2_projection_turn_items(turn_item_id text primary key, thread_id text, payload_json text);
        insert into orchestration_v2_projection_turn_items values
            ('i1','t1','{\"messageId\":\"m5\",\"text\":\"a lantern in the cart. Reminder: Juniper Bay\"}')";
    let tool = item.replace("messageId", "itemId");
    let lost = item.replace("m5", "gone");
    let link = "update orchestration_v2_projection_threads set payload_json =
        '{\"pullRequests\":[{\"repository\":\"juniper-bay/app\"}]}' where thread_id = 't1'";
    for (what, sql, left) in [
        ("an attachment in T3 Code", message, 0),
        ("a reminder in T3 Code", item, 0),
        ("a reminder of a message that is not there", &lost, 0),
        ("tool text in T3 Code", &tool, 1),
        ("a linked pull request in T3 Code", link, 0),
    ] {
        let home = Home::new();
        drop(whole_t3(&home, "human"));
        threads(
            &home,
            "insert into orchestration_v2_projection_messages values('m5','t1','user','2030-01-02T10:03:00.000Z','{\"text\":\"a lantern in the cart\"}')",
        );
        assert_eq!(found(&home, RULE), ["t3code:t1"], "the control: {what}");
        threads(&home, sql);
        assert_eq!(found(&home, RULE).len(), left, "{what}");
    }
}

/// Tools name their messages in their own way. Only the one with the word goes.
#[test]
fn a_rule_for_messages_leaves_the_others() {
    const RULE: &str = "[[terms]]\nwords = [\"Juniper Bay\"]\nhide = \"messages\"";
    let home = Home::new();
    let line = |v: Value| format!("{v}\n");
    home.write(
        ".gemini/tmp/g/chats/session-one.jsonl",
        line(json!({"sessionId": "one"}))
            + &line(json!({"id": "u1", "type": "user", "content": "a lantern one"}))
            + &line(json!({"id": "g1", "type": "gemini", "content": "a lantern for Juniper Bay"})),
    );
    let db = rusqlite::Connection::open(home.path("notes.db")).unwrap();
    db.execute_batch(
        "create table notes(id, k, who, body, name);
         insert into notes values ('n', 'a', 'user', 'a lantern one', 'About Juniper Bay'),
             ('n', 'b', 'user', 'a lantern for Juniper Bay', 'About Juniper Bay');",
    )
    .unwrap();
    home.config(
        "[custom.notes]\nkind = \"sqlite\"\nroots = [\"~/notes.db\"]\n\
         query = \"select id, k as key, who as role, body as text, name as title from notes\"\n",
    );
    // The rule also takes a folder with the word away, and `--only-under` allowed it.
    std::fs::create_dir_all(home.path("w/juniper-bay")).unwrap();
    let under = home.path("w").canonicalize().unwrap().display().to_string();
    home.claude("s1", &format!("{under}/juniper-bay"), &["a lantern one", "a lantern for Juniper Bay"]);
    let list = home.write("exclude.toml", RULE).display().to_string();
    for (id, more) in [("gemini:one", vec![]), ("notes:n", vec![]), ("claude:s1", vec!["--only-under", &under])] {
        let args = [&["--exclude-file", list.as_str()], &more[..]].concat();
        let v = home.serve(&args, &show(id)).0;
        let texts: Vec<&str> =
            v["show"]["messages"].as_array().into_iter().flatten().filter_map(|m| m["text"].as_str()).collect();
        assert_eq!(texts, ["a lantern one"], "{id}: {v:#}");
        assert!(found_with(&home, &args).contains(&id.to_owned()), "{id}");
        assert!(!v.to_string().to_lowercase().contains("juniper"), "{id}: {v:#}");
    }
}

fn found_with(home: &Home, args: &[&str]) -> Vec<String> {
    refs(&home.serve(args, &search(&["lantern"])).0)
}

/// Many conversations with a part of the wording rank first until the weights
/// are known. They must not push out the one that has all of it.
#[test]
fn a_whole_match_is_found_behind_many_partial_ones() {
    let home = Home::new();
    for i in 0..70 {
        home.claude(&format!("part-{i}"), "/w/shop", &["lantern harbour"]);
    }
    home.claude("whole", "/w/shop", &["hello", "lantern harbour kettle"]);
    let scoring = json!({"min_share": 1.0, "user_boost": 2.0, "phrase_boost": 1.0, "length_penalty": 0.0});
    let more = json!({"queries": ["lantern harbour kettle"], "limit": 1, "scoring": scoring});
    assert_eq!(refs(&answer(&home, TERM, more)), ["claude:whole"]);
}

/// Nobody can read a pipe that has the name of a transcript, so it is like a damaged one.
#[test]
fn a_pipe_with_the_name_of_a_transcript_hides_its_conversation() {
    let home = Home::new();
    common::whole_t3(&home, "human");
    home.claude("s2", "/work/shop", &["a lantern"]);
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let ask = |id: &str| {
        let ask = serde_json::json!({"version": 1, "show": {"ref": id}}).to_string();
        home.serve(&["--exclude-file", &list], ask.as_bytes()).1 == 0
    };
    assert!(ask("t3code:t1") && ask("claude:s2"), "without the pipe");
    let pipe = home.path(".claude/projects/p/s1.jsonl");
    std::fs::create_dir_all(pipe.parent().unwrap()).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    assert!(!ask("t3code:t1"), "the thread that ran the session");
    assert!(ask("claude:s2"), "another session");
    let run = home.run(&["lantern"]);
    assert!(run.err.contains("not a regular file") || run.out.contains("not a regular file"), "{run:?}");
}

/// Codex gives the name of a file and its first record the same id. When they
/// differ, another file can name either, so nobody knows what belongs to it.
#[test]
fn codex_file_with_another_id_inside_is_hidden_with_all_that_names_it() {
    let id = |n: u32| format!("{n:08}-aaaa-4bbb-8ccc-{n:012}");
    let (named, fork) = (id(10), id(20));
    let file = |home: &Home, id: &str, meta: Value, text: &str| {
        let meta = json!({"type": "session_meta", "payload": meta}).to_string();
        let said = codex(id, text).lines().last().unwrap().to_owned();
        home.write(&format!(".codex/sessions/rollout-2030-01-02T10-00-00-{id}.jsonl"), format!("{meta}\n{said}\n"));
    };
    // What a caller finds with these rules when the first record has this id.
    let left = |inside: &str, folder: &str, rules: &[&str]| {
        let home = Home::new();
        std::fs::create_dir_all(home.path("open")).unwrap();
        let open = home.path("open").display().to_string();
        file(&home, &named, json!({"id": inside, "cwd": home.path(folder)}), "a lantern");
        file(&home, &fork, json!({"id": fork, "cwd": open, "forked_from_id": inside}), "a lantern too");
        file(&home, &id(1), json!({"id": id(1), "cwd": open}), "another lantern");
        if rules == ["--no-archive"] {
            whole_t3(&home, "human")
                .execute_batch(&format!(
                    r#"delete from orchestration_v2_projection_provider_threads;
                    update orchestration_v2_projection_threads set archived_at = '2030-01-02' where thread_id = 't1';
                    insert into orchestration_v2_projection_provider_threads values('x','t1','codex','{{"nativeThreadRef":{{"nativeId":"{inside}"}}}}');"#
                ))
                .unwrap();
        }
        home.write(".codex/session_index.jsonl", json!({"id": inside, "thread_name": "Juniper Bay plan"}).to_string());
        home.write("list", "titles = [\"Juniper Bay*\"]");
        home.write("logins", format!("~/.codex me\ncodex:{inside} you\n"));
        home.write("own", format!("~/.codex me\ncodex:{named} you\n"));
        let at = |rule: &&str| rule.strip_prefix('@').map_or(rule.to_string(), |f| home.path(f).display().to_string());
        let args: Vec<String> = rules.iter().map(at).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut out = refs(&home.serve(&args, &search(&["lantern"])).0);
        out.retain(|r| r.starts_with("codex:"));
        out
    };
    let other = id(11);
    let [first, second, third] = [id(1), named.clone(), fork.clone()].map(|i| format!("codex:{i}"));
    let mut shown = Vec::new();
    for (what, folder, rules, hidden) in [
        ("the folder", "shut", &["--only-under", "@open", "--hide-parents"][..], vec![&second, &third]),
        ("an archived thread", "open", &["--no-archive"], vec![&second]),
        ("the login", "open", &["--only-login", "me", "--login-of", "@logins"], vec![&second, &third]),
        ("its own login", "open", &["--only-login", "me", "--login-of", "@own"], vec![&second, &third]),
        ("the name", "open", &["--exclude-file", "@list"], vec![&second, &third]),
    ] {
        for inside in [&named, &other] {
            let got = left(inside, folder, rules);
            assert!(got.contains(&first), "{what}: {got:?}");
            if hidden.iter().any(|r| got.contains(r)) {
                shown.push((what, inside == &other));
            }
        }
    }
    assert!(shown.is_empty(), "{shown:?}");
    // Without a rule nothing is hidden, and neither is a file with one id in both places.
    let all = [first, second, third];
    assert_eq!(left(&other, "open", &[]), all);
    assert_eq!(left(&named, "open", &["--only-under", "@open"]), all);
    assert_eq!(left(&named.to_uppercase(), "open", &["--only-under", "@open"]), all);
}

/// A rule that looks at each conversation alone warns about such a file. One that also hides what
/// belongs to it does not, because the caller would learn of it. Only `totals` allows that.
#[test]
fn codex_file_with_another_id_inside_is_told_only_where_the_caller_may_know() {
    let id = |n: u32| format!("{n:08}-aaaa-4bbb-8ccc-{n:012}");
    let (first, named) = (id(1), id(10));
    let warned = |inside: &str, rules: &str, totals: bool| {
        let home = Home::new();
        std::fs::create_dir_all(home.path("open")).unwrap();
        // Strict mode needs the database of T3 Code.
        drop(whole_t3(&home, "human"));
        for (name, inside) in [(first.as_str(), first.as_str()), (&named, inside)] {
            let meta = json!({"id": inside, "cwd": home.path("open"), "source": "cli"});
            let meta = json!({"type": "session_meta", "payload": meta}).to_string();
            let said = codex(name, "a lantern").lines().last().unwrap().to_owned();
            home.write(
                &format!(".codex/sessions/rollout-2030-01-02T10-00-00-{name}.jsonl"),
                format!("{meta}\n{said}\n"),
            );
        }
        home.write("list", "titles = [\"Juniper Bay*\"]");
        home.write("logins", "~/.codex me\n");
        let rules = rules.split(' ').map(|rule| match rule.strip_prefix('@') {
            Some(file) => home.path(file).display().to_string(),
            None => rule.to_owned(),
        });
        let args: Vec<String> = rules.chain(["--set".into(), format!("serve.totals={totals}")]).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let answer = home.serve(&args, &search(&["lantern"])).0;
        let shown = refs(&answer);
        assert!(shown.contains(&format!("codex:{first}")), "the control: {args:?}: {answer:#}");
        assert_eq!(shown.contains(&format!("codex:{named}")), inside == named, "{args:?}: {answer:#}");
        let warnings = answer["search"]["searched"]["warnings"].to_string();
        assert!(!warnings.contains(&named) && !warnings.contains(&id(11)), "{args:?}: {warnings}");
        warnings.contains("some data could not be read to check what may be shown")
    };
    let mut wrong = Vec::new();
    for (rules, is_told) in [
        ("--only-under @open", true),
        ("--no-archive", true),
        ("--no-subagents", true),
        ("--exclude-file @list", false),
        ("--strict", false),
        ("--only-login me --login-of @logins", false),
        ("--hide-parents", false),
    ] {
        for totals in [false, true] {
            // A file with one id in both places never brings the warning.
            for (inside, want) in [(named.clone(), false), (id(11), is_told || totals)] {
                let got = warned(&inside, rules, totals);
                if got != want {
                    wrong.push(format!("{rules}, totals {totals}, one id {}: warns {got}", inside == named));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
