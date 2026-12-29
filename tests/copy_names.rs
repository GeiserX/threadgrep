//! The name or the place of a file does not always lead directly to its conversation: the name has
//! another form, the id is only inside, or the file is compressed or packed. When such a copy does
//! not pass, or nobody can read it, the other copy must be hidden all the same.
//! All names and texts are invented.

mod common;

use common::{Home, gzip, pack};
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

const TIME: &str = "2030-01-02T10:00:00.000Z";
const UUID: &str = "abcdef01-aaaa-4bbb-8ccc-00000000000a";
const OTHER: &str = "11111111-aaaa-4bbb-8ccc-00000000000b";
const ACCENT: &str = "caf\u{e9}-One";
const SAID: &str = "a lantern of zanzibar";

/// Below a folder of the tool: where a conversation with this name lies, and its text with this id
/// and working folder. Files beside it that tell the folder follow.
type Files = fn(name: &str, id: &str, folder: &str) -> Vec<(String, String)>;

struct Reader {
    tool: &'static str,
    home: &'static str,
    id: &'static str,
    files: Files,
}

/// Every reader that has one conversation in a file, and those of them that have subagents.
const READERS: [Reader; 13] = [
    Reader { tool: "claude", home: ".claude", id: ACCENT, files: claude },
    Reader { tool: "claude", home: ".claude", id: "agent-caf\u{e9}B", files: claude_agent },
    Reader { tool: "codex", home: ".codex", id: UUID, files: codex },
    Reader { tool: "gemini", home: ".gemini", id: "checkpoint-caf\u{e9}-One", files: checkpoint },
    Reader { tool: "qwen", home: ".qwen", id: ACCENT, files: qwen },
    Reader { tool: "qwen", home: ".qwen", id: "checkpoint-caf\u{e9}-One", files: checkpoint },
    Reader { tool: "pi", home: ".pi/agent", id: ACCENT, files: pi },
    Reader { tool: "goose", home: ".local/share/goose", id: ACCENT, files: goose },
    Reader { tool: "continue", home: ".continue", id: ACCENT, files: continue_dev },
    Reader { tool: "cline", home: ".cline/data", id: ACCENT, files: cline_task },
    Reader { tool: "cline", home: ".cline/data", id: ACCENT, files: cline_session },
    Reader { tool: "cline", home: ".cline/data", id: "caf\u{e9}-One__Helper", files: cline_agent },
    Reader { tool: "kimi", home: ".kimi", id: ACCENT, files: kimi },
];

const CLAUDE: &Reader = &READERS[0];
const CLAUDE_AGENT: &Reader = &READERS[1];
const CODEX: &Reader = &READERS[2];
const QWEN: &Reader = &READERS[4];
const PI: &Reader = &READERS[6];
const CLINE_TASK: &Reader = &READERS[9];
const CLINE_SESSION: &Reader = &READERS[10];
const CLINE_AGENT: &Reader = &READERS[11];
const KIMI: &Reader = &READERS[12];

fn lines(all: &[Value]) -> String {
    all.iter().map(|line| format!("{line}\n")).collect()
}

fn claude(name: &str, id: &str, folder: &str) -> Vec<(String, String)> {
    let line = json!({"type": "user", "cwd": folder, "sessionId": id, "timestamp": TIME,
        "message": {"role": "user", "content": SAID}});
    vec![(format!("projects/p/{name}.jsonl"), lines(&[line]))]
}

fn claude_agent(name: &str, _: &str, folder: &str) -> Vec<(String, String)> {
    let line = json!({"type": "user", "cwd": folder, "sessionId": "parent", "timestamp": TIME,
        "isSidechain": true, "agentId": name.replace("agent-", ""), "message": {"role": "user", "content": SAID}});
    vec![(format!("projects/p/parent/subagents/{name}.jsonl"), lines(&[line]))]
}

fn codex(name: &str, id: &str, folder: &str) -> Vec<(String, String)> {
    let first = json!({"type": "session_meta", "timestamp": TIME,
        "payload": {"id": id, "cwd": folder, "source": "cli"}});
    let content = json!([{"type": "input_text", "text": SAID}]);
    let said = json!({"type": "response_item", "timestamp": TIME,
        "payload": {"type": "message", "role": "user", "content": content}});
    vec![(format!("sessions/2030/01/02/rollout-2030-01-02T10-00-00-{name}.jsonl"), lines(&[first, said]))]
}

fn checkpoint(name: &str, _: &str, folder: &str) -> Vec<(String, String)> {
    let turns = json!([{"role": "user", "parts": [{"text": SAID}]}, {"role": "model", "parts": [{"text": "yes"}]}]);
    vec![
        (format!("tmp/g/{name}.json"), json!({"history": turns}).to_string()),
        ("tmp/g/.project_root".into(), folder.into()),
    ]
}

fn qwen(name: &str, id: &str, folder: &str) -> Vec<(String, String)> {
    let line = json!({"uuid": "a", "sessionId": id, "timestamp": TIME, "type": "user", "cwd": folder,
        "message": {"role": "user", "parts": [{"text": SAID}]}});
    vec![(format!("projects/p/chats/{name}.jsonl"), lines(&[line]))]
}

fn pi(name: &str, id: &str, folder: &str) -> Vec<(String, String)> {
    let first = json!({"type": "session", "version": 3, "id": id, "timestamp": TIME, "cwd": folder});
    let said = json!({"type": "message", "id": "a1", "parentId": null, "timestamp": TIME,
        "message": {"role": "user", "content": [{"type": "text", "text": SAID}]}});
    vec![(format!("sessions/--p--/2030-01-02T10-00-00-000Z_{name}.jsonl"), lines(&[first, said]))]
}

fn goose(name: &str, _: &str, folder: &str) -> Vec<(String, String)> {
    let first = json!({"working_dir": folder, "description": "Cart", "message_count": 1});
    let said = json!({"role": "user", "created": 1_893_578_400, "content": [{"type": "text", "text": SAID}]});
    vec![(format!("sessions/{name}.jsonl"), lines(&[first, said]))]
}

fn continue_dev(name: &str, id: &str, folder: &str) -> Vec<(String, String)> {
    let said = json!({"message": {"role": "user", "content": SAID}, "contextItems": []});
    let all = json!({"sessionId": id, "title": "Cart", "workspaceDirectory": folder, "history": [said]});
    vec![(format!("sessions/{name}.json"), all.to_string())]
}

fn cline_task(name: &str, id: &str, folder: &str) -> Vec<(String, String)> {
    let said = json!([{"ts": 1_893_578_400_000_u64, "type": "say", "say": "text", "text": SAID}]);
    let about = json!({"id": id, "ts": 1_893_578_400_000_u64, "task": "Cart", "cwdOnTaskInitialization": folder});
    vec![
        (format!("tasks/{name}/ui_messages.json"), said.to_string()),
        (format!("tasks/{name}/history_item.json"), about.to_string()),
    ]
}

fn cline_messages(more: Value) -> String {
    let content = json!([{"type": "text", "text": SAID}]);
    let said = json!([{"id": "m", "role": "user", "ts": 1_893_578_400_000_u64, "content": content}]);
    let mut all = json!({"version": 1, "messages": said});
    all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    all.to_string()
}

fn cline_session(name: &str, id: &str, folder: &str) -> Vec<(String, String)> {
    vec![
        (format!("sessions/{name}/{name}.messages.json"), cline_messages(json!({"sessionId": id}))),
        (format!("sessions/{name}/{name}.json"), json!({"session_id": name, "cwd": folder}).to_string()),
    ]
}

fn cline_agent(name: &str, _: &str, folder: &str) -> Vec<(String, String)> {
    let (session, agent) = name.split_once("__").unwrap();
    vec![
        (format!("sessions/{session}/{agent}.messages.json"), cline_messages(json!({"agent": "helper"}))),
        (format!("sessions/{session}/{session}.json"), json!({"session_id": session, "cwd": folder}).to_string()),
    ]
}

/// Its folder is only in a hash, so this conversation is asked for without a rule about folders.
fn kimi(name: &str, _: &str, _: &str) -> Vec<(String, String)> {
    vec![(format!("sessions/a1b2/{name}/context.jsonl"), lines(&[json!({"role": "user", "content": SAID})]))]
}

/// What is wrong with a copy that nobody can read.
#[derive(Clone, Copy, Debug)]
enum Unread {
    Empty,
    DeadLink,
}

struct Store {
    home: Home,
}

impl Store {
    fn new() -> Self {
        let home = Home::new();
        std::fs::create_dir_all(home.path("open")).unwrap();
        std::fs::create_dir_all(home.path("shut")).unwrap();
        let archives = ["claude", "codex", "gemini", "qwen", "pi", "continue", "cline", "kimi"];
        let archives = archives.map(|t| format!("[[archives]]\npath = \"~/archive/{t}\"\nsource = \"{t}\"\n"));
        let packs = "[[archives]]\npath = \"~/packs\"\nsource = \"claude\"\nfiles = [\"{name}.*.tar.gz\"]\n";
        // No archive can have files of Goose.
        let goose = "[sources.goose]\nroots = [\"~/archive/goose\"]\n";
        home.config(&format!("{goose}{}{packs}", archives.concat()));
        Self { home }
    }

    /// Writes a conversation and gives the path of its text.
    fn put(&self, r: &Reader, root: &str, (name, id): (&str, &str), folder: &str) -> PathBuf {
        let folder = self.home.path(folder).canonicalize().unwrap();
        let all = (r.files)(name, id, folder.to_str().unwrap());
        let paths: Vec<_> = all.iter().map(|(at, text)| self.home.write(&format!("{root}/{at}"), text)).collect();
        paths[0].clone()
    }

    fn spoil(&self, file: &PathBuf, how: Unread) {
        std::fs::remove_file(file).unwrap();
        match how {
            Unread::Empty => std::fs::write(file, "").unwrap(),
            Unread::DeadLink => symlink("/nowhere/at/all", file).unwrap(),
        }
    }

    fn ask(&self, rules: &[&str], request: Value) -> String {
        let mut request = request;
        request["version"] = json!(1);
        let answer = self.home.serve(rules, request.to_string().as_bytes()).0;
        let code = &answer["error"]["code"];
        assert!(code.is_null() || code == "not_found" || code == "nothing_to_search", "{answer}");
        if code.is_null() { answer.to_string() } else { String::new() }
    }

    /// The requests that give this conversation.
    fn shown(&self, r: &Reader, rule: &[&str]) -> Vec<&'static str> {
        let open = self.home.path("open").display().to_string();
        let rule: Vec<&str> = rule.iter().map(|r| if *r == "@open" { &open } else { *r }).collect();
        let search = json!({"queries": ["zanzibar"], "subagents": true});
        let without = json!({"queries": ["zanzibar"], "subagents": true, "archived": "exclude"});
        let mut all = vec![
            ("search", false, json!({"search": search})),
            ("search without the archive", false, json!({"search": without})),
            ("search with --no-archive", true, json!({"search": search})),
        ];
        // The id of a checkpoint has a hash of the folder in it.
        if !r.id.starts_with("checkpoint-") {
            let show = json!({"show": {"ref": format!("{}:{}", r.tool, r.id)}});
            all.extend([("show", false, show.clone()), ("show with --no-archive", true, show)]);
        }
        let is_shown = |no_archive: bool, request: Value| {
            let more: &[&str] = if no_archive { &["--no-archive"] } else { &[] };
            self.ask(&[&rule, more].concat(), request).contains("zanzibar")
        };
        all.into_iter().filter_map(|(what, no, request)| is_shown(no, request).then_some(what)).collect()
    }
}

/// A rule that the good copy passes.
fn rule(r: &Reader) -> &'static [&'static str] {
    if r.tool == "kimi" { &["--no-subagents"] } else { &["--only-under", "@open"] }
}

/// Collects all mistakes, so that one run names every reader that has one.
#[derive(Default)]
struct Wrong(Vec<String>);

impl Wrong {
    fn hidden(&mut self, s: &Store, r: &Reader, what: &str) {
        let shown = s.shown(r, rule(r));
        if !shown.is_empty() {
            self.0.push(format!("{what}: {}:{} is given by {shown:?}", r.tool, r.id));
        }
    }

    fn visible(&mut self, s: &Store, r: &Reader, what: &str) {
        let (shown, count) = (s.shown(r, rule(r)), if r.id.starts_with("checkpoint-") { 3 } else { 5 });
        if shown.len() != count {
            self.0.push(format!("{what}: {}:{} is only given by {shown:?}", r.tool, r.id));
        }
    }
}

impl Drop for Wrong {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(self.0.is_empty(), "{} mistakes:\n{}", self.0.len(), self.0.join("\n"));
        }
    }
}

fn decomposed(name: &str) -> String {
    name.replace('\u{e9}', "e\u{301}")
}

/// Upper and lower case changed, but not in what the tool itself puts into the name.
fn other_case(r: &Reader) -> String {
    let swap = |text: &str| -> String {
        text.chars()
            .map(|c| if c.is_ascii_uppercase() { c.to_ascii_lowercase() } else { c.to_ascii_uppercase() })
            .collect()
    };
    for start in ["agent-", "checkpoint-"] {
        if let Some(rest) = r.id.strip_prefix(start) {
            return format!("{start}{}", swap(rest));
        }
    }
    match r.id.split_once("_sub_") {
        Some((session, number)) => format!("{}_sub_{number}", swap(session)),
        None => swap(r.id),
    }
}

/// A copy in the archive that nobody can read, under this name.
fn unread(r: &Reader, name: &str, how: Unread) -> Store {
    let s = Store::new();
    s.put(r, r.home, (r.id, r.id), "open");
    let copy = s.put(r, &format!("archive/{}", r.tool), (name, name), "open");
    s.spoil(&copy, how);
    s
}

#[test]
fn a_name_in_another_form_leads_to_the_same_conversation() {
    let mut wrong = Wrong::default();
    for r in &READERS {
        for how in [Unread::Empty, Unread::DeadLink] {
            // The first one is the control: this copy always counted.
            for (what, name) in [("same", r.id.to_owned()), ("case", other_case(r)), ("accent", decomposed(r.id))] {
                if what == "same" || name != r.id {
                    wrong.hidden(&unread(r, &name, how), r, &format!("{what}, {how:?}"));
                }
            }
        }
    }
}

/// A copy that can be read and does not pass hides the other one, whatever form its name has.
#[test]
fn a_copy_that_does_not_pass_counts_with_another_form_of_its_name() {
    let mut wrong = Wrong::default();
    // The place of a session of Kimi, and the id of a checkpoint, depend on the folder.
    for r in READERS.iter().filter(|r| r.tool != "kimi" && !r.id.starts_with("checkpoint-")) {
        for (what, name) in [("same", r.id.to_owned()), ("case", other_case(r)), ("accent", decomposed(r.id))] {
            for folder in ["open", "shut"].into_iter().filter(|_| what == "same" || name != r.id) {
                let s = Store::new();
                s.put(r, r.home, (r.id, r.id), "open");
                s.put(r, &format!("archive/{}", r.tool), (&name, &name), folder);
                let what = format!("{what}, {folder}");
                if folder == "open" { wrong.visible(&s, r, &what) } else { wrong.hidden(&s, r, &what) }
            }
        }
    }
}

/// The other side: what nobody can read hides only the conversation that it can be about.
#[test]
fn an_unreadable_file_hides_nothing_else() {
    let mut wrong = Wrong::default();
    for r in &READERS {
        let name = match r.id {
            UUID => OTHER.to_owned(),
            id if id.contains("__") => "other__else".into(),
            id => id.replace(if id.starts_with("agent-") { "caf\u{e9}B" } else { ACCENT }, "other"),
        };
        for how in [Unread::Empty, Unread::DeadLink] {
            wrong.visible(&unread(r, &name, how), r, &format!("other name, {how:?}"));
        }
        // The same name in the folder of another tool.
        let s = Store::new();
        s.put(r, r.home, (r.id, r.id), "open");
        let other = if r.tool == "claude" { QWEN } else { CLAUDE };
        let copy = s.put(other, &format!("archive/{}", other.tool), (r.id, r.id), "open");
        s.spoil(&copy, Unread::Empty);
        wrong.visible(&s, r, "other tool");
    }
}

#[test]
fn a_file_with_the_id_of_another_one_inside_is_judged() {
    let mut wrong = Wrong::default();
    for (r, name) in [(CODEX, OTHER), (PI, "other"), (CLINE_SESSION, "other")] {
        for folder in ["shut", "open"] {
            let s = Store::new();
            s.put(r, r.home, (r.id, r.id), "open");
            s.put(r, &format!("archive/{}", r.tool), (name, r.id), folder);
            // Others can name either id of a Codex file, so nobody can be sure of it.
            if folder == "shut" || r.tool == "codex" {
                wrong.hidden(&s, r, &format!("id inside, {folder}"));
            } else {
                wrong.visible(&s, r, &format!("id inside, {folder}"));
            }
        }
    }
}

/// T3 Code knows only the id in the name of the file.
#[test]
fn a_link_to_the_name_leaves_no_copy_unread() {
    let (mut wrong, r) = (Wrong::default(), CODEX);
    let s = Store::new();
    s.put(r, r.home, (r.id, r.id), "open");
    s.put(r, ".codex/copies", (OTHER, r.id), "shut");
    common::whole_t3(&s.home, "subagent")
        .execute_batch(&format!(
            "update orchestration_v2_projection_provider_threads set driver = 'codex',
               payload_json = '{{\"nativeThreadRef\":{{\"nativeId\":\"{OTHER}\"}}}}'"
        ))
        .unwrap();
    s.home.config("[sources.codex]\nroots = [\"~/.codex/copies\"]\n");
    for rule in [&["--only-under", "@open"][..], &["--no-subagents"]] {
        let shown = s.shown(r, rule);
        if !shown.is_empty() {
            wrong.0.push(format!("{rule:?}: {shown:?}"));
        }
    }
    // The caller can also leave the subagents out.
    let open = s.home.path("open").display().to_string();
    if s.ask(&["--only-under", &open], json!({"search": {"queries": ["zanzibar"]}})).contains("zanzibar") {
        wrong.0.push("a search without subagents".into());
    }
}

#[test]
fn a_compressed_file_beside_the_plain_one_is_a_copy() {
    let mut wrong = Wrong::default();
    for r in &READERS {
        for root in [r.home.to_owned(), format!("archive/{}", r.tool)] {
            // Nothing compressed of Cline is read in an archive, see `docs/archives.md`.
            if r.tool == "cline" && root != r.home {
                continue;
            }
            for how in [None, Some(Unread::Empty), Some(Unread::DeadLink)] {
                let s = Store::new();
                s.put(r, r.home, (r.id, r.id), "open");
                let plain = s.put(r, &root, (r.id, r.id), "open");
                let packed = PathBuf::from(format!("{}.gz", plain.display()));
                std::fs::write(&packed, gzip(&std::fs::read(&plain).unwrap())).unwrap();
                let what = format!("compressed in {root}, {how:?}");
                match how {
                    None => wrong.visible(&s, r, &what),
                    Some(how) => {
                        s.spoil(&packed, how);
                        wrong.hidden(&s, r, &what);
                    }
                }
            }
        }
    }
}

/// A pack has the name of the session, and the subagents of the session are in it too.
#[test]
fn a_subagent_in_a_pack_is_a_copy() {
    let (mut wrong, r) = (Wrong::default(), CLAUDE_AGENT);
    for (folder, is_whole) in [("open", true), ("shut", true), ("open", false)] {
        let s = Store::new();
        s.put(r, r.home, (r.id, r.id), "open");
        let at = |folder: &str| s.home.path(folder).canonicalize().unwrap().display().to_string();
        let own = claude("parent", "parent", &at("open"))[0].1.replace("zanzibar", "wool");
        let agent = &claude_agent(r.id, "", &at(folder))[0].1;
        let agent = if is_whole { agent } else { &agent[..agent.len() / 2] };
        let files = [("parent.jsonl", &*own, 1), (&*format!("parent/subagents/{}.jsonl", r.id), agent, 1)];
        s.home.write("packs/parent.1.tar.gz", pack(&files));
        let what = format!("in a pack, {folder}, whole: {is_whole}");
        if folder == "open" && is_whole { wrong.visible(&s, r, &what) } else { wrong.hidden(&s, r, &what) }
    }
}

/// Nobody can look into the folder, so only its name tells what is there.
#[test]
fn a_closed_folder_with_another_form_of_the_name_hides() {
    if nix::unistd::getuid().is_root() {
        return;
    }
    let mut wrong = Wrong::default();
    for r in [CLINE_TASK, CLINE_SESSION, CLINE_AGENT, KIMI] {
        for name in [r.id.to_owned(), other_case(r), decomposed(r.id)] {
            let s = Store::new();
            s.put(r, r.home, (r.id, r.id), "open");
            let copy = s.put(r, &format!("archive/{}", r.tool), (&name, &name), "open");
            let folder = copy.parent().unwrap();
            let mode = |mode| std::fs::set_permissions(folder, PermissionsExt::from_mode(mode)).unwrap();
            mode(0o000);
            wrong.hidden(&s, r, &format!("closed folder {name}"));
            mode(0o755);
        }
    }
}
