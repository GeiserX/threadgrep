//! Continue: one JSON file per session, `sessions/<id>.json`, and a list of all
//! sessions beside them, `sessions.json`. The editor extensions and the command
//! line `cn` share both.
//!
//! Format, <https://github.com/continuedev/continue>: `core/util/history.ts`,
//! `core/util/paths.ts`, `core/index.d.ts` (`Session`, `ChatHistoryItem`),
//! `extensions/cli/src/session.ts`, `extensions/cli/src/compaction.ts`; for
//! older versions the first three at tags v0.8.20-vscode and v0.9.200-vscode.

use super::cline::{Memo, load, load_own};
use super::{Adapter, Ask, Listing, Named, Unit, copies, stem};
use crate::context::{Ctx, Env};
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct Continue;

const ID: &str = "continue";

/// Titles that stand for none.
const NO_TITLE: [&str; 3] = ["New Session", "Untitled Session", "Failed to load session"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session<'a> {
    #[serde(borrow)]
    title: Raw<'a>,
    #[serde(borrow)]
    workspace_directory: Raw<'a>,
    #[serde(borrow)]
    history: Raw<'a>,
}

/// An entry of `sessions.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed<'a> {
    #[serde(borrow)]
    session_id: Raw<'a>,
    #[serde(borrow)]
    date_created: Raw<'a>,
    #[serde(borrow)]
    title: Raw<'a>,
    #[serde(borrow)]
    workspace_directory: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item<'a> {
    #[serde(borrow)]
    message: Raw<'a>,
    #[serde(borrow)]
    context_items: Raw<'a>,
    #[serde(borrow)]
    tool_call_states: Raw<'a>,
    #[serde(borrow)]
    reasoning: Raw<'a>,
    #[serde(borrow)]
    conversation_summary: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Body<'a> {
    #[serde(borrow)]
    role: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    tool_calls: Raw<'a>,
}

/// A part of a message, a context item, or the output of a tool.
#[derive(Deserialize)]
struct Part<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolState<'a> {
    #[serde(borrow)]
    tool_call: Raw<'a>,
    #[serde(borrow)]
    output: Raw<'a>,
}

#[derive(Deserialize)]
struct ToolCall<'a> {
    #[serde(borrow)]
    function: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reasoning<'a> {
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    start_at: Raw<'a>,
    #[serde(borrow)]
    end_at: Raw<'a>,
}

/// What the list says about a session.
#[derive(Clone)]
struct Entry {
    created: Option<i64>,
    title: Option<String>,
    folder: Option<String>,
    /// It has a folder that cannot be read.
    lost_folder: bool,
}

type Sessions = HashMap<String, Listing<Vec<Entry>>>;

/// The list of all sessions, and whether all of it was valid.
static LISTS: Memo<(Sessions, bool)> = Memo::new();

impl Adapter for Continue {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Continue"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = env.var("CONTINUE_GLOBAL_DIR").map(PathBuf::from).into_iter().collect();
        roots.push(env.home.join(".continue"));
        roots
    }

    fn files(&self) -> Vec<String> {
        vec!["sessions/*.json".into()]
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        // Outside the folder `sessions`, only a name like that of a session.
        let names = ["**/sessions/*.json", "**/*-*-*-*-*.json"];
        Some(names.iter().flat_map(|n| ["", ".zst", ".gz"].map(|end| format!("{n}{end}"))).collect())
    }

    // `cn --resume` continues the last session only, and `cn --fork` starts a
    // new one, so there is no command for a certain session.

    fn root_variable(&self) -> Option<&str> {
        Some("CONTINUE_GLOBAL_DIR")
    }

    fn owners(&self, unit: &Unit) -> Option<Vec<String>> {
        Some(vec![format!("{ID}:{}", stem(&unit.path))])
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        stem(&unit.path) == id
    }

    fn named(&self, unit: &Unit) -> Option<Named> {
        Some(Named::Whole(stem(&unit.path)))
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        // Continue goes by the name of the file as well, not by the id in it.
        let id = stem(&unit.path);
        if id == "sessions" {
            ctx.leave_out("it is the list of the sessions, and each session is checked with it");
            return;
        }
        let Some(text) = load_own(ID, &unit.path, ctx) else { return };
        let path = Some(unit.path.as_path());
        if serde_json::from_str::<&RawValue>(&text).is_err() {
            return ctx.warn(ID, "a file is damaged and was skipped", path);
        }
        let session = object::<Session>(&text);
        let history = session.as_ref().and_then(|s| serde_json::from_str::<Vec<&RawValue>>(s.history?.get()).ok());
        let (Some(session), Some(history)) = (session, history) else {
            return ctx.warn(ID, "a session has an unknown layout, probably from another version", path);
        };
        let mut c = Conversation::new(ID, id);
        if let Some(folder) = json::cow(session.workspace_directory) {
            c.add_folder(&local(&folder));
        }
        // Messages have no time of their own. The best known time is that of
        // the last reasoning before them, or else the start of the session.
        let listed = in_lists(unit, &c.id, ctx);
        let mut when = listed.iter().find_map(|entry| entry.created);
        // The tool writes the list after the session and without a lock, so the list can
        // still have the folder that the session had before. It does not make a folder known.
        if !c.folders.is_empty() {
            listed.iter().filter_map(|entry| entry.folder.as_deref()).for_each(|f| c.add_folder(&local(f)));
        }
        c.lost_folder = json::is_odd(session.workspace_directory) || listed.iter().any(|entry| entry.lost_folder);
        c.titles.extend(listed.into_iter().filter_map(|entry| entry.title));
        c.titles.extend(json::string(session.title));
        let mut bad = 0;
        for (i, raw) in history.iter().enumerate() {
            if ctx.expired() {
                break;
            }
            bad += u64::from(item(raw.get(), i + 1, &mut when, ask, &mut c.messages).is_none());
        }
        ctx.warn_many(ID, "messages are not valid records and were skipped", path, bad);
        c.title = json::string(session.title).filter(|t| {
            // Without a model for titles, the first message is the title.
            let start = t.trim().trim_end_matches("...").trim_end();
            let first = c.messages.iter().find(|m| m.role == Role::User && !m.hidden);
            !start.is_empty() && !NO_TITLE.contains(&start) && !first.is_some_and(|m| m.text.trim().starts_with(start))
        });
        sink(c);
    }
}

/// The entries of the list beside a session, and then those of the lists at the roots, for a
/// session that was moved.
fn in_lists(unit: &Unit, id: &str, ctx: &Ctx) -> Vec<Entry> {
    let own = unit.path.parent().unwrap_or(Path::new("")).to_owned();
    let real = |folder: &Path| folder.canonicalize().ok();
    let others = unit.tool.roots.iter().map(|root| root.join("sessions"));
    let others: Vec<_> = others.filter(|folder| real(folder) != real(&own)).collect();
    [own].iter().chain(&others).flat_map(|folder| in_list(folder, id, ctx)).collect()
}

/// The entries of all copies of the list in a folder. Those of the plain one come first, and in a
/// list the last one.
fn in_list(folder: &Path, id: &str, ctx: &Ctx) -> Vec<Entry> {
    let mut found = Vec::new();
    for list in copies(&folder.join("sessions.json")) {
        let known = LISTS.get(ID, &list, ctx, || {
            let mut known = Sessions::new();
            let text = load(ID, &list, ctx);
            if text.as_ref().is_some_and(|t| t.trim().is_empty()) {
                return (known, true);
            }
            let entries = text.as_deref().and_then(|t| serde_json::from_str::<Vec<&RawValue>>(t).ok());
            let mut whole = entries.is_some();
            for raw in entries.unwrap_or_default() {
                let entry = object::<Listed>(raw.get());
                match entry.and_then(|e| Some((json::string(e.session_id)?, e))) {
                    Some((id, e)) => {
                        let all = known.entry(id).or_default();
                        all.about.push(Entry {
                            created: date(e.date_created),
                            title: json::string(e.title),
                            folder: json::string(e.workspace_directory),
                            lost_folder: json::is_odd(e.workspace_directory),
                        });
                        all.raw.push(raw.get().to_owned());
                    }
                    None => whole = false,
                }
            }
            // The last entry of an id counts first.
            known.values_mut().for_each(|all| all.about.reverse());
            (known, whole)
        });
        let Some((known, whole)) = known.as_deref() else { continue };
        // With a rule, what cannot be read can be about any conversation.
        if !whole && (ctx.doubts_all() || !known.contains_key(id)) {
            ctx.warn(ID, "sessions.json is damaged, so messages may have no time", Some(&list));
        }
        found.extend(known.get(id).map(|all| all.hear(ctx)).unwrap_or_default());
    }
    found
}

/// Milliseconds since 1970, written as a string.
fn date(raw: Raw) -> Option<i64> {
    let text = json::cow(raw);
    let number = text.as_deref().and_then(|t| t.parse().ok()).and_then(crate::time::from_epoch);
    number.or_else(|| json::time(raw))
}

/// The editors store the folder as a URI, the command line as a path.
fn local(folder: &str) -> String {
    let Some((_, rest)) = folder.split_once("://") else { return folder.to_owned() };
    // What comes before the path names another computer.
    let path = rest.find('/').map_or("", |at| &rest[at..]).as_bytes();
    let mut out = Vec::with_capacity(path.len());
    let mut i = 0;
    while i < path.len() {
        let digit = |at: usize| path.get(at).and_then(|b| (*b as char).to_digit(16));
        if path[i] == b'%'
            && let (Some(high), Some(low)) = (digit(i + 1), digit(i + 2))
        {
            out.push((high * 16 + low) as u8);
            i += 3;
        } else {
            out.push(path[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn item(raw: &str, number: usize, when: &mut Option<i64>, ask: &Ask, out: &mut Vec<Message>) -> Option<()> {
    let item = object::<Item>(raw)?;
    let body = object::<Body>(item.message?.get())?;
    let role = json::cow(body.role)?;
    let mut add = |role: Role, text: &str, when: Option<i64>, output: bool| {
        if ask.hidden && !text.trim().is_empty() {
            let m = Message::new(number, when, role, text);
            out.push(if output { m.output() } else { m.hidden() });
        }
    };
    let reasoning = item.reasoning.and_then(|r| object::<Reasoning>(r.get()));
    if let Some(r) = &reasoning {
        *when = json::time(r.start_at).or(*when);
        add(Role::Assistant, &json::cow(r.text).unwrap_or_default(), *when, false);
        *when = json::time(r.end_at).or(*when);
    }
    let text = text(body.content);
    let summary = json::string(item.conversation_summary).unwrap_or_default();
    let mut said = None;
    match &*role {
        "user" => match injected::typed(&text) {
            Some(typed) => {
                said = Some(Message::new(number, *when, Role::User, typed));
                add(Role::System, &injected::added(&text), *when, false);
            }
            None => add(Role::System, &text, *when, false),
        },
        // `cn` replaces a compacted conversation by its summary.
        "assistant" if text != summary => said = Some(Message::new(number, *when, Role::Assistant, text)),
        "assistant" => {}
        "thinking" => add(Role::Assistant, &text, *when, false),
        "tool" => add(Role::Tool, &text, *when, true),
        _ => add(Role::System, &text, *when, false),
    }
    for context in parts(item.context_items) {
        add(Role::Tool, &json::cow(context.content).unwrap_or_default(), *when, true);
    }
    let states = json::list(item.tool_call_states);
    for call in if states.is_empty() { json::list(body.tool_calls) } else { vec![] } {
        add(Role::Tool, &arguments(Some(call)), *when, false);
    }
    for state in states.into_iter().filter_map(|s| object::<ToolState>(s.get())) {
        add(Role::Tool, &arguments(state.tool_call), *when, false);
        for output in parts(state.output) {
            add(Role::Tool, &json::cow(output.content).unwrap_or_default(), *when, true);
        }
    }
    add(Role::System, &summary, *when, false);
    out.extend(said.filter(|m| !m.text.trim().is_empty()));
    Some(())
}

/// The input of a tool call.
fn arguments(call: Raw) -> String {
    let function = call.and_then(|c| object::<ToolCall>(c.get())).and_then(|c| json::value(c.function));
    match function.as_ref().and_then(|f| f.get("arguments")) {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn object<'a, T: Deserialize<'a>>(text: &'a str) -> Option<T> {
    // A list would be read as the fields in their order.
    text.trim_start().starts_with('{').then(|| serde_json::from_str(text).ok())?
}

fn parts(raw: Raw<'_>) -> Vec<Part<'_>> {
    json::list(raw).into_iter().filter_map(|p| object(p.get())).collect()
}

/// Content is one string, or a list of parts of which some hold text.
fn text(content: Raw) -> String {
    json::string(content).unwrap_or_else(|| {
        let parts = parts(content);
        let text = parts.iter().filter(|p| json::cow(p.kind).as_deref() == Some("text"));
        text.filter_map(|p| json::string(p.text)).collect::<Vec<_>>().join("\n")
    })
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    const SESSION: &str = r#"{"sessionId":"s1","title":"Empty cart","workspaceDirectory":"file:///work/my%20shop","history":[
{"message":{"role":"user","content":[{"type":"text","text":"Why is the cart empty?"},{"type":"imageUrl","imageUrl":{"url":"data:x"}}]},
 "contextItems":[{"id":{"providerTitle":"file","itemId":"x"},"name":"cart.ts","description":"","content":"file body"}],"editorState":{"type":"doc"}},
{"message":{"role":"thinking","content":"first thought"},"contextItems":[]},
{"message":{"role":"assistant","content":"The cookie expired.","toolCalls":[{"id":"t","type":"function","function":{"name":"read_file","arguments":"{\"filepath\":\"cart.ts\"}"}}]},
 "contextItems":[],"reasoning":{"active":false,"text":"secret plan","startAt":1893578405000,"endAt":1893578406000},
 "toolCallStates":[{"toolCallId":"t","status":"done","toolCall":{"id":"t","function":{"name":"read_file","arguments":"{\"filepath\":\"cart.ts\"}"}},"output":[{"name":"x","description":"","content":"tool output"}]}],
 "conversationSummary":"summary of before"},
{"message":{"role":"tool","content":"another output","toolCallId":"t"},"contextItems":[]},
{"message":{"role":"system","content":"be a good agent"},"contextItems":[]},
{"message":{"role":"user","content":"Then renew it"},"contextItems":[]}
],"mode":"agent","chatModelTitle":null}"#;

    const LIST: &str = r#"[{"session_id":"old","title":"x","date_created":"1"},
{"sessionId":"s1","title":"Empty cart","dateCreated":"1893578400000","workspaceDirectory":"file:///work/my%20shop","messageCount":1}]"#;

    fn read(text: &str, ask: &Ask) -> (Vec<Conversation>, Vec<String>) {
        read_files(&Continue, &[("sessions/s1.json", text.as_bytes())], ask)
    }

    #[test]
    fn reads_a_session() {
        let files = [("sessions/s1.json", SESSION.as_bytes()), ("sessions/sessions.json", LIST.as_bytes())];
        let (all, warnings) = read_files(&Continue, &files, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 1);
        let c = &all[0];
        assert_eq!((c.id.as_str(), c.title.as_deref()), ("s1", Some("Empty cart")));
        assert_eq!((c.subagent, c.archived), (false, false));
        assert_eq!(c.folders, ["/work/my shop"]);
        assert_eq!(
            visible(c),
            ["User: Why is the cart empty?", "Assistant: The cookie expired.", "User: Then renew it"]
        );
        let times: Vec<_> = c.messages.iter().map(|m| (m.key.as_str(), m.time)).collect();
        let at = |ms: i64| Some(1_893_578_400_000 + ms);
        assert_eq!(times, [("1", at(0)), ("3", at(6000)), ("6", at(6000))]);
    }

    #[test]
    fn hidden_text_comes_only_when_asked() {
        let (all, _) = read(SESSION, &Ask { hidden: true, ..Ask::default() });
        let hidden: Vec<_> = all[0].messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect();
        assert_eq!(
            hidden,
            [
                "file body",
                "first thought",
                "secret plan",
                "{\"filepath\":\"cart.ts\"}",
                "tool output",
                "summary of before",
                "another output",
                "be a good agent"
            ]
        );
    }

    #[test]
    fn a_session_of_the_command_line() {
        // The text is a string, the folder a path, and the summary replaces
        // what was compacted.
        let text = r#"{"sessionId":"s1","title":"Untitled Session","workspaceDirectory":"/work/100%","history":[
{"message":{"role":"assistant","content":"all of before"},"contextItems":[],"conversationSummary":"all of before"},
{"message":{"role":"user","content":"Plan the garden"},"contextItems":[],"editorState":"Plan the garden"}],"usage":{"totalCost":0}}"#;
        let (all, warnings) = read(text, &Ask::default());
        assert_eq!((visible(&all[0]), warnings.len()), (vec!["User: Plan the garden".to_owned()], 0));
        assert_eq!((all[0].title.as_deref(), all[0].messages[0].time), (None, None));
        assert_eq!(all[0].folders, ["/work/100%"]);
        let hidden = read(text, &Ask { hidden: true, ..Ask::default() }).0;
        assert_eq!(hidden[0].messages.iter().filter(|m| m.text == "all of before").count(), 1);
    }

    #[test]
    fn a_session_of_version_0_8() {
        let text = r#"{"history":[{"message":{"role":"user","content":"Plan the garden with me"},"contextItems":[],"promptLogs":[["a","b"]]},
{"message":{"role":"assistant","content":"Gladly."},"contextItems":[]}],"title":"Plan the garden...","workspaceDirectory":"","sessionId":"s1"}"#;
        let (all, warnings) = read(text, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(visible(&all[0]), ["User: Plan the garden with me", "Assistant: Gladly."]);
        assert_eq!((all[0].title.as_deref(), all[0].folders.len()), (None, 0));
    }

    #[test]
    fn unknown_and_damaged_files_are_reported() {
        let unknown = ["1 a session has an unknown layout, probably from another version"];
        for text in [r#"{"session_info":{},"history":{"timeline":[]}}"#, r#"{"title":"x"}"#, "[]"] {
            let (all, warnings) = read(text, &Ask::default());
            assert_eq!((all.len(), warnings), (0, unknown.map(String::from).to_vec()), "{text}");
        }
        assert_eq!(read("{\"history\":[", &Ask::default()).1, ["1 a file is damaged and was skipped"]);
        let files: [(&str, &[u8]); 2] = [("sessions/s1.json", SESSION.as_bytes()), ("sessions/sessions.json", b"[{")];
        let (all, warnings) = read_files(&Continue, &files, &Ask::default());
        assert_eq!((visible(&all[0]).len(), warnings.len()), (3, 1), "{warnings:?}");
    }

    #[test]
    fn bad_messages_are_counted_and_the_rest_is_read() {
        let text = r#"{"history":[7,{"message":{"role":"user","content":"good"}},{"message":null},{"message":{"content":"x"}}]}"#;
        let (all, warnings) = read(text, &Ask::default());
        assert_eq!(visible(&all[0]), ["User: good"]);
        assert_eq!(warnings, ["3 messages are not valid records and were skipped"]);
    }

    #[test]
    fn folders_lose_their_scheme() {
        for (uri, path) in [
            ("file:///a%20b/%C3%A9", "/a b/é"),
            ("vscode-remote://ssh-remote%2Bbox/work", "/work"),
            ("/plain%20path", "/plain%20path"),
            ("file:///a%2", "/a%2"),
            ("file://", ""),
        ] {
            assert_eq!(local(uri), path);
        }
    }

    #[test]
    fn roots_follow_the_environment() {
        let vars = [("CONTINUE_GLOBAL_DIR".to_owned(), "/c".to_owned())].into();
        let env = Env { home: "/home/me".into(), vars };
        assert_eq!(Continue.default_roots(&env), [PathBuf::from("/c"), "/home/me/.continue".into()]);
    }

    #[test]
    fn damage_is_survived() {
        survives_damage(&Continue, "sessions/s1.json", SESSION.as_bytes());
    }
}
