//! Qwen Code: one JSONL file per session, and one per subagent beside them.
//!
//! Source, all below `packages/core/src` in
//! <https://github.com/QwenLM/qwen-code>:
//! - `services/chatRecordingService.ts`: the records.
//! - `services/sessionService.ts`: `projects/<folder>/chats/<id>.jsonl`, and
//!   `chats/archive/` for archived sessions.
//! - `agents/agent-transcript.ts`: `projects/<folder>/subagents/<id>/agent-*.jsonl`.
//! - `managed-runtime/managed-message-chunks.ts`, `managed-session-resources.ts`:
//!   sessions of `qwen serve` can keep each message in a file of its own below
//!   `resources/<id>/`.
//! - `config/storage.ts`: the folders and their variables.
//! - `packages/cli/src/config/parse-arguments.ts`: `--resume`.
//!
//! Until December 2025 it wrote the files of Gemini CLI, below `tmp/`.

use super::gemini::{self, Family, Said};
use super::{Adapter, Ask, Named, Unit, copies, folder_in, is_member, names_in, plain, records, settings, stem};
use crate::context::{Ctx, Env};
use crate::exclude::Spot;
use crate::json::{self, Raw};
use crate::lines::{Line, Lines};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub struct Qwen;

const ID: &str = "qwen";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    subtype: Raw<'a>,
    #[serde(borrow)]
    provenance: Raw<'a>,
    #[serde(borrow)]
    session_id: Raw<'a>,
    #[serde(borrow)]
    forked_from: Raw<'a>,
    #[serde(borrow)]
    timestamp: Raw<'a>,
    #[serde(borrow)]
    cwd: Raw<'a>,
    #[serde(borrow)]
    message: Raw<'a>,
    #[serde(borrow)]
    system_payload: Raw<'a>,
    #[serde(borrow)]
    external_input_kind: Raw<'a>,
    #[serde(borrow)]
    managed_session: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForkedFrom<'a> {
    #[serde(borrow)]
    session_id: Raw<'a>,
}

#[derive(Deserialize)]
struct Content<'a> {
    #[serde(borrow)]
    parts: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payload<'a> {
    #[serde(borrow)]
    display_text: Raw<'a>,
    #[serde(borrow)]
    author: Raw<'a>,
    #[serde(borrow)]
    phase: Raw<'a>,
    #[serde(borrow)]
    raw_command: Raw<'a>,
    #[serde(borrow)]
    hidden_invocation: Raw<'a>,
    #[serde(borrow)]
    output_history_items: Raw<'a>,
    #[serde(borrow)]
    custom_title: Raw<'a>,
    #[serde(borrow)]
    parent_session_id: Raw<'a>,
    #[serde(borrow)]
    compressed_history: Raw<'a>,
    #[serde(borrow)]
    summary_prefix_length: Raw<'a>,
}

/// An event of a session whose messages lie in files of their own.
#[derive(Deserialize)]
struct Event<'a> {
    #[serde(borrow)]
    kind: Raw<'a>,
    #[serde(borrow)]
    payload: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventPayload<'a> {
    #[serde(borrow)]
    domain: Raw<'a>,
    #[serde(borrow)]
    content_ref: Raw<'a>,
    #[serde(borrow)]
    summary_ref: Raw<'a>,
    #[serde(borrow)]
    record_ref: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reference {
    resource_id: String,
    kind: String,
}

#[derive(Deserialize)]
struct Chunks {
    parts: Vec<Reference>,
}

impl Adapter for Qwen {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Qwen Code"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = homes(env);
        // The settings can also name the folder for sessions.
        roots.extend(runtime_folders(env).into_iter().filter_map(|(_, folder)| folder.ok()?));
        roots
    }

    fn lost_settings(&self, env: &Env) -> Vec<(PathBuf, String)> {
        runtime_folders(env).into_iter().filter_map(|(path, folder)| Some((path, folder.err()?))).collect()
    }

    fn files(&self) -> Vec<String> {
        [
            "projects/*/chats/*.jsonl",
            "projects/*/chats/archive/*.jsonl",
            "projects/*/subagents/*/agent-*.jsonl",
            "tmp/*/chats/session-*.json",
            "tmp/*/logs.json",
            "tmp/*/checkpoint*.json",
        ]
        .map(String::from)
        .to_vec()
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        Some(gemini::archive_patterns())
    }

    fn resume(&self) -> Option<&str> {
        Some("qwen --resume {id}")
    }

    fn root_variable(&self) -> Option<&str> {
        Some("QWEN_RUNTIME_DIR")
    }

    fn is_archive(&self, below: &str) -> bool {
        // `projects/<project>/chats/archive`
        let mut parts = below.split('/').skip(2);
        parts.next() == Some("chats") && parts.next() == Some("archive")
    }

    /// Beside `chats/<id>.jsonl`, other files have a further ending. The subagents and the
    /// messages that are kept outside of it have folders of their own.
    fn beside(&self, unit: &Unit, id: &str, ctx: &Ctx) -> Vec<PathBuf> {
        if gemini::is_json(&unit.path) {
            return gemini::beside(unit, id, ctx);
        }
        let mut out = vec![unit.path.with_file_name(stem(&unit.path))];
        let Some(folder) = unit.path.parent() else { return out };
        if id.starts_with("agent-") {
            // Without its session, nobody else checks what lies beside a subagent.
            let session = folder.file_name().unwrap_or_default();
            let chats = folder.ancestors().nth(2).map(|p| p.join("chats")).unwrap_or_default();
            let is_there = [chats.join(session), chats.join("archive").join(session)].iter().any(|s| is_member(s, ctx));
            if !is_there {
                out.push(folder.to_owned());
            }
            return out;
        }
        let start = format!("{id}.");
        out.extend(names_in(ID, folder, ctx).iter().filter(|n| n.starts_with(&start)).map(|n| folder.join(n)));
        let project = folder.ancestors().find(|f| f.ends_with("chats")).and_then(Path::parent);
        out.extend(project.into_iter().flat_map(|p| [p.join("subagents").join(id), p.join("resources").join(id)]));
        out.extend(resources(unit, id));
        out
    }

    fn is_one_state(&self, unit: &Unit) -> bool {
        stem(&unit.path) != gemini::LOGS
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        if gemini::is_json(&unit.path) { gemini::may_hold(unit, id) } else { stem(&unit.path) == id }
    }

    fn named(&self, unit: &Unit) -> Option<Named> {
        if gemini::is_json(&unit.path) { gemini::named(unit) } else { Some(Named::Whole(stem(&unit.path))) }
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        if gemini::is_json(&unit.path) {
            let family = Family { id: ID, homes: self.default_roots(&ctx.env), folders: working_folders, recorded };
            return gemini::read(&family, unit, ask, ctx, sink);
        }
        let name = stem(&unit.path);
        // Other files beside a session have a further ending, and a workflow
        // keeps a journal.
        if name == "journal" || name.contains('.') {
            ctx.leave_out(super::BESIDE);
            return;
        }
        let subagent = name.starts_with("agent-");
        if subagent && !ask.subagents {
            return;
        }
        let mut c = Conversation::new(ID, name);
        c.subagent = subagent;
        c.no_resume = subagent;
        let folder = unit.path.parent();
        c.archived = unit.is_archived || folder.is_some_and(|f| f.ends_with("chats/archive"));
        let mut store = Store { folder: None, tried: false, missing: 0 };
        records(ID, unit, ctx, |number, line| {
            // A write that was cut off can leave two records on one line.
            for r in serde_json::Deserializer::from_str(line).into_iter::<Record>() {
                let r = r.ok()?;
                // A copy of a session names its origin in each record.
                let fork = r.forked_from.and_then(|f| serde_json::from_str::<ForkedFrom>(f.get()).ok());
                for session in [r.session_id, fork.and_then(|f| f.session_id)] {
                    json::cow(session).into_iter().for_each(|id| c.relate(&id));
                }
                if r.managed_session.is_some() {
                    event(&r, number, unit, ask, ctx, &mut store, &mut c);
                } else {
                    let before = c.titles.len() + usize::from(c.title.is_some());
                    record(&r, number, ask, &mut c);
                    if c.titles.len() + usize::from(c.title.is_some()) > before {
                        ctx.title_at(number);
                    }
                }
            }
            Some(())
        });
        ctx.warn_many(
            ID,
            "messages are kept in files outside the session file and could not be read",
            Some(&unit.path),
            store.missing,
        );
        if subagent {
            // `subagents/<session>/agent-1.jsonl`
            let session = folder.and_then(std::path::Path::file_name).unwrap_or_default().to_string_lossy();
            // Its records can name another one.
            c.relate(&session);
            let session = format!("{ID}:{session}");
            if ctx.lost().unit {
                ctx.lose_family(session.clone());
            }
            c.parent = c.parent.or(Some(session));
        }
        sink(c);
    }
}

fn record(r: &Record, number: u64, ask: &Ask, c: &mut Conversation) {
    if let Some(cwd) = json::cow(r.cwd) {
        c.add_folder(&cwd);
    }
    if c.subagent
        && c.parent.is_none()
        && let Some(session) = json::cow(r.session_id).filter(|s| !s.trim().is_empty())
    {
        c.parent = Some(format!("{ID}:{session}"));
    }
    let key = number.to_string();
    let when = json::time(r.timestamp);
    let payload = r.system_payload.and_then(|p| serde_json::from_str::<Payload>(p.get()).ok());
    let content = r.message.and_then(|m| serde_json::from_str::<Content>(m.get()).ok());
    let kind = json::cow(r.kind);
    let said = Said::new(content.and_then(|c| c.parts), kind.as_deref() == Some("user"));
    let subtype = json::cow(r.subtype).unwrap_or_default();
    let out = &mut c.messages;
    match kind.as_deref() {
        Some("user") => {
            let shown = payload.as_ref().and_then(|p| json::string(p.display_text)).filter(|t| !t.trim().is_empty());
            let author = payload.as_ref().is_some_and(|p| p.author.is_some());
            if subtype == "agent_message" {
                // The answer of another agent that takes part in the session.
                gemini::assistant(&key, when, shown.as_deref().unwrap_or(&said.text), ask, out);
            } else if !author && is_typed(r, &subtype) {
                gemini::user(&key, when, &said, shown.as_deref(), ask, out);
            } else if ask.hidden {
                let texts = said.notes.iter().chain([&said.text]).filter(|t| !t.trim().is_empty());
                out.extend(texts.map(|t| Message::new(&key, when, Role::System, t.as_str()).hidden()));
            }
        }
        Some("assistant") => gemini::assistant(&key, when, &said.text, ask, out),
        Some("tool_result") if ask.hidden && !said.text.trim().is_empty() => {
            out.push(Message::new(&key, when, Role::Tool, said.text.as_str()).output());
        }
        Some("system") => {
            if let Some(p) = payload {
                system(&p, &subtype, &key, when, ask, c);
            }
        }
        _ => {}
    }
    if ask.hidden {
        let thoughts = said.thoughts.into_iter().map(|t| (Role::Assistant, t));
        let calls = said.calls.into_iter().map(|t| (Role::Tool, t));
        c.messages.extend(thoughts.chain(calls).map(|(role, t)| Message::new(&key, when, role, t).hidden()));
        c.messages.extend(said.results.into_iter().map(|t| Message::new(&key, when, Role::Tool, t).output()));
    }
}

/// The tool records timers, notices and its own prompts as user messages and
/// marks them. Early versions had the subtype only.
fn is_typed(r: &Record, subtype: &str) -> bool {
    !matches!(subtype, "notification" | "cron" | "goal_runtime")
        && json::cow(r.provenance).is_none_or(|p| p == "real_user")
        && json::cow(r.external_input_kind).is_none_or(|k| k != "notification")
}

fn system(p: &Payload, subtype: &str, key: &str, when: Option<i64>, ask: &Ask, c: &mut Conversation) {
    match subtype {
        "custom_title" => {
            if let Some(title) = json::string(p.custom_title).filter(|t| !t.trim().is_empty()) {
                c.retitle(Some(title));
            }
        }
        "parent_session" => {
            let parent = json::cow(p.parent_session_id).filter(|p| !p.trim().is_empty());
            c.parent = parent.map(|s| format!("{ID}:{s}")).or(c.parent.take());
        }
        // The task of a subagent that starts with a copy of its parent's history.
        "agent_launch_prompt" => {
            gemini::user(key, when, &Said::new(p.display_text, true), None, ask, &mut c.messages);
        }
        "slash_command" => {
            let typed = json::cow(p.phase).is_some_and(|p| p == "invocation") && !json::flag(p.hidden_invocation);
            if let Some(text) = json::cow(p.raw_command).filter(|t| typed && !t.trim().is_empty()) {
                c.messages.push(Message::new(key, when, Role::User, text));
            }
            if let Some(items) = p.output_history_items.filter(|_| ask.hidden) {
                c.messages.push(Message::new(key, when, Role::System, items.get()).hidden());
            }
        }
        "chat_compression" if ask.hidden => {
            // After the summary come messages that are in the file already.
            let count = json::value(p.summary_prefix_length).and_then(|n| n.as_u64()).unwrap_or(1);
            for turn in json::list(p.compressed_history).into_iter().take(count as usize) {
                let turn = serde_json::from_str::<Content>(turn.get()).ok();
                let text = Said::new(turn.and_then(|t| t.parts), false).text;
                if !text.trim().is_empty() {
                    c.messages.push(Message::new(key, when, Role::System, text).hidden());
                }
            }
        }
        _ => {}
    }
}

/// `resources/<session id>`, looked up when the first message needs it.
struct Store {
    folder: Option<PathBuf>,
    tried: bool,
    missing: u64,
}

/// The folder with the messages of a session that are kept outside of its file.
fn resources(unit: &Unit, id: &str) -> Option<PathBuf> {
    let mut above = unit.path.ancestors().skip(1).take(6);
    above.find_map(|a| Some(a.join("resources").join(id)).filter(|f| f.is_dir()))
}

fn event(r: &Record, number: u64, unit: &Unit, ask: &Ask, ctx: &Ctx, store: &mut Store, c: &mut Conversation) {
    if let Some(cwd) = json::cow(r.cwd) {
        c.add_folder(&cwd);
    }
    let Some(event) = r.managed_session.and_then(|e| serde_json::from_str::<Event>(e.get()).ok()) else { return };
    let Some(p) = event.payload.and_then(|p| serde_json::from_str::<EventPayload>(p.get()).ok()) else { return };
    let (reference, is_title) = match json::cow(event.kind).as_deref() {
        Some("message.committed") => (p.content_ref, false),
        Some("context.compacted") if ask.hidden => (p.summary_ref, false),
        Some("domain.committed") if json::cow(p.domain).is_some_and(|d| d == "session_metadata") => {
            (p.record_ref, true)
        }
        _ => return,
    };
    if !std::mem::replace(&mut store.tried, true) {
        store.folder = resources(unit, &c.id);
    }
    let reference = reference.and_then(|r| serde_json::from_str::<Reference>(r.get()).ok());
    let body = store.folder.as_deref().zip(reference).and_then(|(f, r)| body(f, &r, ctx));
    let done = body.and_then(|text| {
        ctx.hear(&text, if is_title { Spot::Whole } else { Spot::Line(number) });
        if is_title {
            let value: Value = serde_json::from_str(&text).ok()?;
            if let Some(title) = value.get("title").and_then(Value::as_str) {
                c.retitle(Some(title.to_owned()));
            }
        } else {
            record(&serde_json::from_str(&text).ok()?, number, ask, c);
        }
        Some(())
    });
    store.missing += u64::from(done.is_none());
}

/// One stored message. A long one is cut into parts at any byte.
fn body(folder: &Path, reference: &Reference, ctx: &Ctx) -> Option<String> {
    let max = ctx.max_line;
    let mut files = Vec::new();
    let mut read = |r: &Reference| {
        let plain = |name: &str| !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\', '\0']);
        if !plain(&r.kind) || !plain(&r.resource_id) {
            return None;
        }
        let path = folder.join(&r.kind).join(&r.resource_id);
        let bytes = gemini::read_capped(&path, max, ctx.guard()).ok()?;
        // The list of parts is not a part of the text, so it is checked like other files.
        if r.kind != "managed-message-chunks" {
            files.push(path);
        }
        bytes
    };
    let mut bytes = read(reference)?;
    if reference.kind == "managed-message-chunks" {
        let chunks: Chunks = serde_json::from_str(&crate::json::text_of(bytes)).ok()?;
        bytes = Vec::new();
        for part in &chunks.parts {
            bytes.extend(read(part)?);
            if bytes.len() > max {
                return None;
            }
        }
    }
    files.iter().for_each(|path| ctx.done(path));
    Some(gemini::text_of(bytes))
}

/// `advanced.runtimeOutputDir` in each copy of the settings. A relative folder depends on
/// where the tool was started, so it cannot be found.
fn runtime_folders(env: &Env) -> Vec<(PathBuf, Result<Option<PathBuf>, String>)> {
    let all = homes(env).into_iter().flat_map(|home| settings(&home.join("settings.json")));
    all.map(|(path, value)| {
        let folder = value.and_then(|v| folder_in(&v, &["advanced", "runtimeOutputDir"]));
        (path, folder.map(|f| f.map(|f| env.expand(&f)).filter(|p| p.is_absolute())))
    })
    .collect()
}

/// The folders that can have a settings file.
fn homes(env: &Env) -> Vec<PathBuf> {
    let homes = [Some(env.home.join(".qwen")), env.var("QWEN_HOME").map(|v| env.expand(v))];
    homes.into_iter().flatten().chain(env.var("QWEN_RUNTIME_DIR").map(|v| env.expand(v))).collect()
}

/// The working folders of the sessions of all projects. The tool writes `-` for each sign
/// of a path that is no letter or digit, so projects can share one folder here.
fn working_folders(home: &Path, whole: &mut bool) -> Vec<String> {
    let projects = home.join("projects");
    let mut out = HashSet::new();
    for name in gemini::names(&projects, whole) {
        let chats = projects.join(name).join("chats");
        for chats in [chats.join("archive"), chats] {
            for file in gemini::names(&chats, whole) {
                if plain(Path::new(&file)).extension().is_none_or(|end| end != "jsonl") {
                    continue;
                }
                let mut lines = Lines::open(&chats.join(file), 1 << 20, gemini::SMALL);
                let folder = match lines.as_mut().map(Lines::next_line) {
                    Ok(Ok(Some(Line::Text { bytes, .. }))) => {
                        json::with_record(bytes, |text| json::string(serde_json::from_str::<Record>(text).ok()?.cwd))
                    }
                    _ => None,
                };
                *whole &= folder.is_some();
                out.extend(folder);
            }
        }
    }
    out.into_iter().collect()
}

/// True when a session file holds the same session as the list of typed messages.
fn recorded(home: &Path, folder: &str, id: &str) -> bool {
    if id.contains('/') {
        return false;
    }
    // JavaScript counts a character outside the basic plane as two.
    let dash = |c: char| if c.is_ascii_alphanumeric() { c.to_string() } else { "-".repeat(c.len_utf16()) };
    let chats = home.join("projects").join(folder.chars().map(dash).collect::<String>()).join("chats");
    let name = format!("{id}.jsonl");
    [chats.join(&name), chats.join("archive").join(&name)].iter().any(|path| copies(path).iter().any(|p| p.exists()))
}

#[cfg(test)]
mod tests {
    use super::super::Place;
    use super::super::testing::{read_files, survives_damage, visible};
    use super::*;

    const FILE: &str = "projects/-work-shop/chats/s1.jsonl";
    const ASKED: &str = concat!(
        r#"{"uuid":"a","sessionId":"s1","timestamp":"2026-05-01T10:00:00Z","type":"user","cwd":"/work/shop","#,
        r#""message":{"role":"user","parts":[{"text":"Add a cart total"}]}}"#
    );
    const ANSWERED: &str = concat!(
        r#"{"uuid":"b","sessionId":"s1","timestamp":"2026-05-01T10:00:05Z","type":"assistant","cwd":"/work/shop/web","#,
        r#""message":{"role":"model","parts":[{"text":"where is it?","thought":true},{"text":"The total is added."},"#,
        r#"{"functionCall":{"name":"edit","args":{"file":"cart.ts"}}}]}}"#
    );
    const RESULT: &str = concat!(
        r#"{"uuid":"c","sessionId":"s1","type":"tool_result","message":{"role":"user","parts":"#,
        r#"[{"functionResponse":{"name":"edit","response":{"output":"file saved"}}}]}}"#
    );

    fn all() -> Ask {
        Ask { hidden: true, subagents: true, ..Ask::default() }
    }

    fn lines(lines: &[&str]) -> Vec<u8> {
        format!("{}\n", lines.join("\n")).into_bytes()
    }

    fn one(records: &[&str], ask: &Ask) -> Conversation {
        let (mut c, warnings) = read_files(&Qwen, &[(FILE, &lines(records))], ask);
        assert_eq!(warnings, Vec::<String>::new());
        c.remove(0)
    }

    #[test]
    fn reads_a_session() {
        let c = one(&[ASKED, ANSWERED, RESULT], &Ask::default());
        assert_eq!(c.id, "s1");
        assert_eq!(visible(&c), ["User: Add a cart total", "Assistant: The total is added."]);
        assert_eq!(c.messages.len(), 2, "nothing hidden unless asked");
        assert_eq!(c.folders, ["/work/shop", "/work/shop/web"]);
        assert_eq!((c.messages[0].key.as_str(), c.messages[1].key.as_str()), ("1", "2"));
        assert!(c.messages[0].time < c.messages[1].time);
        assert!(!c.archived && !c.subagent && c.parent.is_none());
    }

    #[test]
    fn hidden_parts_come_when_asked() {
        let c = one(&[ASKED, ANSWERED, RESULT], &all());
        let hidden: Vec<_> = c.messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect();
        assert_eq!(hidden.len(), 3);
        assert_eq!(hidden[0], "where is it?");
        assert!(hidden[1].contains("cart.ts"));
        assert_eq!(hidden[2], "file saved");
    }

    #[test]
    fn archived_sessions_and_subagents() {
        let files: [(&str, &[u8]); 3] = [
            ("projects/-work-shop/chats/archive/s2.jsonl", &lines(&[ASKED])),
            ("projects/-work-shop/subagents/s1/agent-x.jsonl", &lines(&[ASKED])),
            ("projects/-work-shop/subagents/s1/journal.jsonl", b"{}\n"),
        ];
        let (c, _) = read_files(&Qwen, &files, &Ask::default());
        assert_eq!(c.len(), 1);
        assert!(c[0].id == "s2" && c[0].archived);
        let (c, _) = read_files(&Qwen, &files, &all());
        assert_eq!(c.len(), 2);
        assert!(c[0].id == "agent-x" && c[0].subagent && !c[0].archived);
        assert_eq!(c[0].parent.as_deref(), Some("qwen:s1"));
    }

    #[test]
    fn title_and_parent() {
        let c = one(
            &[
                ASKED,
                r#"{"type":"system","subtype":"custom_title","systemPayload":{"customTitle":"First"}}"#,
                r#"{"type":"system","subtype":"custom_title","systemPayload":{"customTitle":"Cart work"}}"#,
                r#"{"type":"system","subtype":"parent_session","systemPayload":{"parentSessionId":"s0"}}"#,
            ],
            &Ask::default(),
        );
        assert_eq!(c.title.as_deref(), Some("Cart work"));
        assert_eq!(c.parent.as_deref(), Some("qwen:s0"));
    }

    #[test]
    fn marks_decide_what_was_typed() {
        let records = [
            r#"{"type":"user","subtype":"notification","message":{"parts":[{"text":"build ended"}]}}"#,
            r#"{"type":"user","subtype":"cron","message":{"parts":[{"text":"hourly check"}]}}"#,
            r#"{"type":"user","provenance":"synthetic","message":{"parts":[{"text":"own prompt"}]}}"#,
            r#"{"type":"user","provenance":"real_user","message":{"parts":[{"text":"Sort by price"}]}}"#,
            r#"{"type":"user","systemPayload":{"displayText":"Use @cart.ts"},"message":{"parts":[{"text":"file body"}]}}"#,
            r#"{"type":"user","subtype":"agent_message","message":{"parts":[{"text":"Prices are sorted"}]}}"#,
            r#"{"type":"system","subtype":"slash_command","systemPayload":{"phase":"invocation","rawCommand":"/stats"}}"#,
            r#"{"type":"system","subtype":"slash_command","systemPayload":{"phase":"result","rawCommand":"/stats"}}"#,
            concat!(
                r#"{"type":"system","subtype":"chat_compression","systemPayload":{"compressedHistory":["#,
                r#"{"role":"user","parts":[{"text":"short form"}]},{"role":"user","parts":[{"text":"copy"}]}]}}"#
            ),
        ];
        let c = one(&records, &Ask::default());
        let expected = ["User: Sort by price", "User: Use @cart.ts", "Assistant: Prices are sorted", "User: /stats"];
        assert_eq!(visible(&c), expected);
        assert_eq!(c.messages.len(), 4);
        let c = one(&records, &all());
        assert_eq!(visible(&c), expected);
        let hidden: Vec<_> = c.messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect();
        assert_eq!(hidden, ["build ended", "hourly check", "own prompt", "file body", "short form"]);
    }

    #[test]
    fn reads_messages_kept_in_other_files() {
        let event = |kind: &str, payload: &str| {
            format!(
                r#"{{"type":"system","subtype":"managed_session_event_v1","cwd":"/work/shop","managedSession":{{"kind":"{kind}","payload":{payload}}}}}"#
            )
        };
        let reference = |kind: &str, id: &str| format!(r#"{{"contentRef":{{"resourceId":"{id}","kind":"{kind}"}}}}"#);
        let title = r#"{"domain":"session_metadata","recordRef":{"resourceId":"t","kind":"meta"}}"#;
        let data = [
            event("message.committed", &reference("message", "m1")),
            event("message.committed", &reference("managed-message-chunks", "m2")),
            event("message.committed", &reference("message", "gone")),
            event("message.committed", &reference("message", "../../secret")),
            event("domain.committed", title),
        ]
        .join("\n");
        let (a, b) = ANSWERED.split_at(150);
        let chunks = r#"{"parts":[{"resourceId":"p1","kind":"part"},{"resourceId":"p2","kind":"part"}]}"#;
        let files: [(&str, &[u8]); 7] = [
            (FILE, data.as_bytes()),
            ("resources/s1/message/m1", ASKED.as_bytes()),
            ("resources/s1/managed-message-chunks/m2", chunks.as_bytes()),
            ("resources/s1/part/p1", a.as_bytes()),
            ("resources/s1/part/p2", b.as_bytes()),
            ("resources/s1/meta/t", br#"{"title":"Cart work"}"#),
            ("resources/secret", ASKED.as_bytes()),
        ];
        let (c, warnings) = read_files(&Qwen, &files, &Ask::default());
        assert_eq!(visible(&c[0]), ["User: Add a cart total", "Assistant: The total is added."]);
        assert_eq!(c[0].title.as_deref(), Some("Cart work"));
        let expected = "2 messages are kept in files outside the session file and could not be read";
        assert_eq!(warnings, [expected]);
    }

    #[test]
    fn reads_the_old_layout() {
        let project = format!("tmp/{}", gemini::sha256("/work/shop"));
        let old = r#"{"sessionId":"22222222-old","messages":[{"id":"1","type":"user","content":"Name the shop"},
            {"id":"2","type":"qwen","content":"Call it Corner."}]}"#;
        let logs = r#"[{"sessionId":"22222222-old","messageId":0,"type":"user","message":"Name the shop"},
            {"sessionId":"s1","messageId":0,"type":"user","message":"Add a cart total"},
            {"sessionId":"s9","messageId":0,"type":"user","message":"Pick a colour"}]"#;
        let session = format!("{project}/chats/session-2025-10-01T10-00-22222222.json");
        let log = format!("{project}/logs.json");
        let files: [(&str, &[u8]); 3] = [(FILE, &lines(&[ASKED])), (&session, old.as_bytes()), (&log, logs.as_bytes())];
        let (c, warnings) = read_files(&Qwen, &files, &Ask::default());
        assert_eq!(warnings, Vec::<String>::new());
        assert_eq!(c.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["22222222-old", "s1", "s9"]);
        assert_eq!(visible(&c[0]), ["User: Name the shop", "Assistant: Call it Corner."]);
        assert!(c.iter().all(|c| c.folders == ["/work/shop"]));
        let (_, warnings) = read_files(&Qwen, &[(&session, b"{\"sessionId\":")], &Ask::default());
        assert_eq!(warnings, ["1 a file is not valid JSON and was skipped"]);
        let (_, warnings) = read_files(&Qwen, &[(&session, b"{\"version\":9}")], &Ask::default());
        assert_eq!(warnings, ["1 a file has an unknown shape and was skipped"]);
    }

    /// The folder of the older files is known only from a session of the project.
    #[test]
    fn a_compressed_session_tells_the_folder_of_the_old_files() {
        let log = format!("tmp/{}/logs.json", gemini::sha256("/work/shop"));
        let logs = r#"[{"sessionId":"s9","messageId":0,"type":"user","message":"Pick a colour"}]"#;
        let packed = zstd::encode_all(&*lines(&[ASKED]), 3).unwrap();
        let session = format!("{FILE}.zst");
        let files: [(&str, &[u8]); 2] = [(&session, &packed), (&log, logs.as_bytes())];
        let (c, warnings) = read_files(&Qwen, &files, &Ask::default());
        assert_eq!(warnings, Vec::<String>::new());
        assert_eq!(c.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["s1", "s9"]);
        assert_eq!(c[1].folders, ["/work/shop"]);
    }

    #[test]
    fn counts_bad_lines_and_splits_joined_ones() {
        let joined = format!("{ASKED}{ANSWERED}");
        let (c, warnings) = read_files(&Qwen, &[(FILE, &lines(&["{oops}", &joined]))], &Ask::default());
        assert_eq!(visible(&c[0]).len(), 2);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("1 "), "{warnings:?}");
    }

    #[test]
    fn default_roots_follow_variables_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = Env { home: "/home/me".into(), ..Env::default() };
        assert_eq!(Qwen.default_roots(&env), [Path::new("/home/me/.qwen")]);
        std::fs::write(dir.path().join("settings.json"), r#"{"advanced":{"runtimeOutputDir":"/data/out"}}"#).unwrap();
        env.vars.insert("QWEN_HOME".into(), dir.path().to_string_lossy().into_owned());
        env.vars.insert("QWEN_RUNTIME_DIR".into(), "/data/run".into());
        let roots = Qwen.default_roots(&env);
        for root in [dir.path(), Path::new("/data/run"), Path::new("/data/out")] {
            assert!(roots.iter().any(|r| r == root), "{root:?}");
        }
    }

    #[test]
    fn may_hold_goes_by_the_name() {
        let unit = Unit {
            path: FILE.into(),
            root: "/r".into(),
            place: Place::Default,
            size: 1,
            changed: 0,
            pack: None,
            listed: Default::default(),
            ways: vec![],
            is_archived: false,
            tool: Default::default(),
        };
        assert!(Qwen.may_hold(&unit, "s1"));
        assert!(!Qwen.may_hold(&unit, "s2"));
    }

    #[test]
    fn damage_does_not_panic() {
        survives_damage(&Qwen, FILE, &lines(&[ASKED, ANSWERED, RESULT]));
        let old = br#"{"sessionId":"22222222-old","messages":[{"id":"1","type":"qwen","content":"Call it Corner."}]}"#;
        survives_damage(&Qwen, "tmp/shop/chats/session-2025-10-01T10-00-22222222.json", old);
    }
}
