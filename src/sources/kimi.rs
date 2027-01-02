//! Kimi CLI: one folder per session. `wire.jsonl` is the log of what was said,
//! with times. `context.jsonl` is what the model sees; it has no times, and it
//! is started afresh when the context is cleared, compacted or taken back,
//! while the old one stays beside it as `context_1.jsonl` and so on.
//!
//! Source: <https://github.com/MoonshotAI/kimi-cli>, in `src/kimi_cli`:
//! `share.py` (root), `metadata.py` (`kimi.json` and the folder names),
//! `session.py` (layout, and the one before version 0.59: `<id>.jsonl`),
//! `session_state.py` (`state.json` and the older `metadata.json`),
//! `soul/context.py`, `wire/file.py` and `wire/types.py` (records),
//! `subagents/store.py`, `tools/task/__init__.py` of version 0.66 (older
//! subagents), `vis/api/sessions.py` (imported sessions), `soul/message.py`,
//! `notifications/llm.py`, `subagents/git_context.py`, `utils/export.py` and
//! `web/runner/process.py` (what is put into a user's message).

use super::{Adapter, Ask, Named, Unit, copies, is_member, names_in, records, side_file, stem};
use crate::context::{Ctx, Env};
use crate::exclude::Spot;
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub struct Kimi;

const ID: &str = "kimi";

/// A line of `context.jsonl`.
#[derive(Deserialize)]
struct Record<'a> {
    #[serde(borrow)]
    role: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    tool_calls: Raw<'a>,
}

/// A line of `wire.jsonl`.
#[derive(Deserialize)]
struct Event<'a> {
    #[serde(borrow)]
    timestamp: Raw<'a>,
    #[serde(borrow)]
    message: Raw<'a>,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    payload: Raw<'a>,
}

/// The fields of all events that hold text.
#[derive(Deserialize)]
struct Payload<'a> {
    #[serde(borrow)]
    user_input: Raw<'a>,
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    think: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    question: Raw<'a>,
    #[serde(borrow)]
    response: Raw<'a>,
    #[serde(borrow)]
    feedback: Raw<'a>,
    #[serde(borrow)]
    body: Raw<'a>,
    #[serde(borrow)]
    function: Raw<'a>,
    #[serde(borrow)]
    return_value: Raw<'a>,
}

#[derive(Deserialize)]
struct Part<'a> {
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    think: Raw<'a>,
}

#[derive(Deserialize)]
struct Call<'a> {
    #[serde(borrow)]
    function: Raw<'a>,
}

#[derive(Deserialize)]
struct Function<'a> {
    #[serde(borrow)]
    arguments: Raw<'a>,
}

#[derive(Deserialize)]
struct Returned<'a> {
    #[serde(borrow)]
    output: Raw<'a>,
    #[serde(borrow)]
    message: Raw<'a>,
}

/// What the path of a file tells.
struct Place {
    id: String,
    /// The session that started this subagent.
    parent: Option<String>,
    /// The folder of the session. Sessions from before version 0.59 have none.
    session: Option<PathBuf>,
    /// The folder of the project's sessions, named after a hash of its path.
    project: Option<PathBuf>,
}

fn name_of(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().into_owned())
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn place(path: &Path) -> Option<Place> {
    let (file, folder) = (stem(path), path.parent()?);
    let up = |p: &Path| p.parent().map(Path::to_owned);
    let (id, parent, session) = if file == "context" || file == "wire" {
        let above = folder.parent()?;
        if name_of(above).as_deref() == Some("subagents") {
            let session = above.parent()?;
            (name_of(folder)?, name_of(session), Some(session.to_owned()))
        } else {
            (name_of(folder)?, None, Some(folder.to_owned()))
        }
    } else if let Some(number) = file.strip_prefix("context_sub_") {
        // With a second number it is an older context of that subagent.
        let id = digits(number).then(|| name_of(folder))??;
        (format!("{id}_sub_{number}"), Some(id), Some(folder.to_owned()))
    } else {
        (file, None, None)
    };
    // Kimi takes the subagents of its first versions for sessions, and moves
    // their files like those of any session.
    let before = id.rsplit_once("_sub_").filter(|(_, n)| digits(n)).map(|(session, _)| session.to_owned());
    let project = session.as_deref().map_or_else(|| Some(folder.to_owned()), up);
    Some(Place { id, parent: parent.or(before), session, project })
}

/// A file of this name, compressed or not.
fn beside(folder: &Path, name: &str) -> Option<PathBuf> {
    ["jsonl", "jsonl.zst", "jsonl.gz"].iter().map(|end| folder.join(format!("{name}.{end}"))).find(|p| p.is_file())
}

/// The older contexts of a context file, the oldest one first.
fn older(path: &Path, ctx: &Ctx) -> Vec<PathBuf> {
    let start = format!("{}_", stem(path));
    let folder = path.parent().unwrap_or(Path::new(""));
    let mut out: Vec<(u64, PathBuf)> = names_in(ID, folder, ctx)
        .into_iter()
        .filter(|name| name.contains(".jsonl"))
        .map(|name| folder.join(name))
        .filter_map(|path| Some((stem(&path).strip_prefix(&start)?.parse().ok()?, path)))
        .collect();
    out.sort();
    out.into_iter().map(|(_, path)| path).collect()
}

/// Every copy of a small JSON file of one session, the plain one first. That it does not
/// exist is normal.
fn own_files(path: &Path, ctx: &Ctx) -> Vec<Value> {
    let read = |path: &PathBuf| {
        ctx.hear(&crate::json::text_of(side_file(ID, path, ctx)?), Spot::About);
        ctx.done(path);
        object(path, ctx)
    };
    copies(path).iter().filter_map(read).collect()
}

fn object(path: &Path, ctx: &Ctx) -> Option<Value> {
    let text = crate::json::text_of(side_file(ID, path, ctx)?);
    let value = serde_json::from_str(&text).ok().filter(Value::is_object);
    if value.is_none() {
        let what = "files with titles or folders are not valid JSON, so these may be missing";
        ctx.warn(ID, what, Some(path));
    }
    value
}

/// The working folder, found by its hash in the list that Kimi keeps and in its copies.
fn folders_of(project: &Path, ctx: &Ctx) -> Option<Vec<String>> {
    let sessions = project.parent().filter(|p| name_of(p).as_deref() == Some("sessions"))?;
    let name = name_of(project)?;
    // A folder on another computer has the name of the connection in front.
    let hash = name.rsplit('_').next()?;
    let known: Vec<_> =
        copies(&sessions.parent()?.join("kimi.json")).iter().filter_map(|path| object(path, ctx)).collect();
    let paths: Vec<Option<&str>> = known.iter().flat_map(paths_in).collect();
    let found: Vec<_> = paths.iter().flatten().filter(|p| md5(p.as_bytes()) == hash).map(|p| (*p).to_owned()).collect();
    // Without a rule, a list of another version is no reason for a warning.
    if ctx.doubts_all() && found.is_empty() && paths.contains(&None) {
        ctx.warn(ID, "the list of working folders has an unknown shape, so a folder is missing", Some(project));
    }
    Some(found)
}

/// The working folders in the list, and `None` for each part of another shape.
fn paths_in(list: &Value) -> Vec<Option<&str>> {
    match list.get("work_dirs") {
        Some(Value::Array(all)) => all.iter().map(|d| d.get("path")?.as_str()).collect(),
        None if list.as_object().is_some_and(|l| l.is_empty()) => vec![],
        _ => vec![None],
    }
}

impl Adapter for Kimi {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Kimi CLI"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = vec![env.home.join(".kimi")];
        roots.extend(env.var("KIMI_SHARE_DIR").map(PathBuf::from));
        roots
    }

    fn files(&self) -> Vec<String> {
        let mut out = vec!["sessions/*/*.jsonl".to_owned()];
        for session in ["sessions/*/*", "imported_sessions/*"] {
            for file in ["context", "context_sub_*", "wire", "subagents/*/context", "subagents/*/wire"] {
                out.push(format!("{session}/{file}.jsonl"));
            }
        }
        out
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        let files = ["**/context", "**/context_sub_*", "**/wire", "**/sessions/*/*"];
        Some(files.iter().flat_map(|f| ["jsonl", "jsonl.zst", "jsonl.gz"].map(|end| format!("{f}.{end}"))).collect())
    }

    fn resume(&self) -> Option<&str> {
        Some("kimi --session {id}")
    }

    fn root_variable(&self) -> Option<&str> {
        Some("KIMI_SHARE_DIR")
    }

    fn owners(&self, unit: &Unit) -> Option<Vec<String>> {
        let place = place(&unit.path)?;
        Some([Some(place.id), place.parent].into_iter().flatten().map(|id| format!("{ID}:{id}")).collect())
    }

    /// The folder of the session or the subagent.
    fn beside(&self, unit: &Unit, _id: &str, ctx: &Ctx) -> Vec<PathBuf> {
        let is_whole = matches!(stem(&unit.path).as_str(), "context" | "wire");
        let own = unit.path.parent().filter(|_| is_whole).map(Path::to_owned);
        let mut out: Vec<_> = own.into_iter().chain([unit.path.with_file_name(stem(&unit.path))]).collect();
        // Without its session, nobody else checks what lies beside a subagent.
        let is_old = stem(&unit.path).starts_with("context_sub_");
        let session = unit.path.ancestors().find(|a| a.ends_with("subagents")).and_then(Path::parent);
        let session = session.or_else(|| unit.path.parent().filter(|_| is_old));
        out.extend(
            session.filter(|s| !["context", "wire"].iter().any(|n| is_member(&s.join(n), ctx))).map(Path::to_owned),
        );
        out
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        place(&unit.path).is_some_and(|p| p.id == id)
    }

    fn named(&self, unit: &Unit) -> Option<Named> {
        place(&unit.path).map(|p| Named::Whole(p.id))
    }

    fn in_folder(&self, folder: &str) -> Vec<Named> {
        vec![Named::Whole(folder.to_owned()), Named::start(folder, "_sub_")]
    }

    fn unreadable(&self, env: &Env) -> Vec<(PathBuf, String)> {
        let newer = env.home.join(".kimi-code");
        let why = "belongs to Kimi Code, the successor of Kimi CLI, which this version cannot read";
        if newer.is_dir() { vec![(newer, why.into())] } else { vec![] }
    }

    /// The times are in `wire.jsonl`, beside the file that is listed.
    fn dated_by_file(&self) -> bool {
        false
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let Some(place) = place(&unit.path) else { return };
        let file = stem(&unit.path);
        let folder = unit.path.parent().unwrap_or(Path::new(""));
        // Both files are one conversation. It is read once, with the context.
        if file == "wire" && beside(folder, "context").is_some() {
            ctx.leave_out("it is checked with the context file beside it");
            return;
        }
        if place.parent.is_some() && !ask.subagents {
            return;
        }
        let mut c = Conversation::new(ID, place.id);
        c.subagent = place.parent.is_some();
        c.parent = place.parent.map(|p| format!("{ID}:{p}"));
        let folders = place.project.and_then(|p| folders_of(&p, ctx)).unwrap_or_default();
        folders.iter().for_each(|path| c.add_folder(path));
        // The further folders of a session can hide it. They do not tell where it ran.
        c.lost_folder = folders.is_empty();
        if let Some(session) = &place.session {
            describe(&mut c, session, folder, ctx);
        }
        let at = |path: PathBuf| Unit { path, ..unit.clone() };
        let mut before = Vec::new();
        if file != "wire" {
            // In the oldest layout every file counts as a session of its own.
            let files = if place.session.is_some() { older(&unit.path, ctx) } else { vec![] };
            for path in files.into_iter().chain([unit.path.clone()]) {
                add_context(&mut before, context(&at(path), ask, ctx));
            }
        }
        let wire = if matches!(file.as_str(), "context" | "wire") { beside(folder, "wire") } else { None };
        let said = wire.map(|path| wire_log(&at(path), ask, ctx)).unwrap_or_default();
        c.messages = join(before, said);
        sink(c);
    }
}

/// Title, further folders and archive mark of a session. The title in the first copy of
/// each file is shown. The folders, titles and archive marks of all copies count.
fn describe(c: &mut Conversation, session: &Path, own: &Path, ctx: &Ctx) {
    let state = own_files(&session.join("state.json"), ctx);
    // Before version 1.29 the web interface kept its marks here.
    let old = own_files(&session.join("metadata.json"), ctx);
    let texts = |all: &[Value], key: &str| -> Vec<String> {
        let texts = all.iter().filter_map(|v| v[key].as_str());
        texts.filter(|t| !t.trim().is_empty()).map(str::to_owned).collect()
    };
    c.archived = state.iter().chain(&old).any(|v| v["archived"] == true);
    let folders = state.iter().filter_map(|v| v["additional_dirs"].as_array()).flatten();
    folders.filter_map(Value::as_str).for_each(|folder| c.add_folder(folder));
    let (new, before) = (texts(&state, "custom_title"), texts(&old, "title"));
    c.title = if c.subagent {
        let said = texts(&own_files(&own.join("meta.json"), ctx), "description");
        c.titles.extend(said.iter().cloned());
        said.into_iter().next()
    } else {
        new.first().cloned().or_else(|| before.first().filter(|t| *t != "Untitled").cloned())
    };
    c.titles.extend(new.into_iter().chain(before));
}

/// Adds a newer context. It repeats the start or the last messages of the one
/// before it, so what is known is left out until something new comes. A visible message is
/// never known by a hidden one: it would be there only when nobody asks for hidden text. In
/// the same way, a call is not known by an output that has the same text.
fn add_context(all: &mut Vec<Message>, newer: Vec<Message>) {
    let known: HashSet<_> = all.iter().map(|m| (m.hidden, m.output, m.role, m.text.clone())).collect();
    let mut repeats = true;
    for m in newer {
        let key = (m.hidden, m.output, m.role, m.text);
        if repeats && known.contains(&key) {
            continue;
        }
        let m = Message { text: key.3, ..m };
        repeats &= m.hidden;
        all.push(m);
    }
}

/// Joins the context with the log. The log has everything since version 0.59.
/// The context adds what was said before that, and hidden instructions.
fn join(context: Vec<Message>, said: Vec<Message>) -> Vec<Message> {
    let known: HashSet<String> = said.iter().filter(|m| !m.hidden).map(|m| m.text.trim().to_owned()).collect();
    if known.is_empty() {
        return if context.iter().any(|m| !m.hidden) || said.is_empty() { context } else { said };
    }
    let is_known = |m: &Message| known.contains(m.text.trim());
    // The log begins where two messages in a row are in it. One alone can be
    // a word like "continue" that was also said earlier.
    let shown: Vec<usize> = (0..context.len()).filter(|i| !context[*i].hidden).collect();
    let begin = shown
        .iter()
        .enumerate()
        .find(|(n, i)| is_known(&context[**i]) && shown.get(n + 1).is_none_or(|next| is_known(&context[*next])))
        .map_or(context.len(), |(_, i)| *i);
    // Without an answer in front, it is only the text of a skill, which the
    // log has as the command that the user typed.
    let earlier = context[..begin].iter().any(|m| !m.hidden && m.role == Role::Assistant && !is_known(m));
    let mut out: Vec<Message> = context
        .into_iter()
        .enumerate()
        .filter(|(i, m)| (m.hidden && m.role == Role::System) || (earlier && *i < begin && (m.hidden || !is_known(m))))
        .map(|(_, m)| m)
        .collect();
    out.extend(said);
    out
}

fn context(unit: &Unit, ask: &Ask, ctx: &Ctx) -> Vec<Message> {
    let (file, mut out) = (stem(&unit.path), Vec::new());
    records(ID, unit, ctx, |number, line| {
        let r: Record = serde_json::from_str(line).ok()?;
        let role = json::cow(r.role)?;
        let first = out.len();
        match &*role {
            "user" => user(texts(r.content), None, ask, &mut out),
            "assistant" => {
                for part in parts(r.content) {
                    said_by_agent(&part, None, ask, &mut out);
                }
                if let Some(text) = json::string(r.content) {
                    push(&mut out, None, Role::Assistant, false, text);
                }
                for call in json::list(r.tool_calls).into_iter().filter(|_| ask.hidden) {
                    let call = serde_json::from_str::<Call>(call.get()).ok();
                    push(&mut out, None, Role::Tool, true, arguments(call.and_then(|c| c.function)));
                }
            }
            "tool" if ask.hidden => push_output(&mut out, None, texts(r.content).join("\n")),
            "system" | "_system_prompt" if ask.hidden => {
                push(&mut out, None, Role::System, true, texts(r.content).join("\n"));
            }
            // `_checkpoint` and `_usage` hold only numbers.
            _ => {}
        }
        // The file can be replaced by a newer one, so its name is not enough
        // to find a line again, but the line alone would be ambiguous.
        out[first..].iter_mut().for_each(|m| m.key = format!("{file}:{number}"));
        Some(())
    });
    out
}

fn wire_log(unit: &Unit, ask: &Ask, ctx: &Ctx) -> Vec<Message> {
    let mut out = Vec::new();
    records(ID, unit, ctx, |number, line| {
        let r: Event = serde_json::from_str(line).ok()?;
        // The first line has only the version of the protocol.
        let Some(message) = r.message else { return Some(()) };
        let e: Envelope = serde_json::from_str(message.get()).ok()?;
        let kind = json::cow(e.kind)?;
        let p: Payload = serde_json::from_str(e.payload?.get()).ok()?;
        let when = json::time(r.timestamp);
        let first = out.len();
        let mut add = |role, hidden, text: Option<String>| push(&mut out, when, role, hidden, text.unwrap_or_default());
        match &*kind {
            "TurnBegin" | "SteerInput" => user(texts(p.user_input), when, ask, &mut out),
            "ContentPart" => said_by_agent(&Part { text: p.text, think: p.think }, when, ask, &mut out),
            "PlanDisplay" => add(Role::Assistant, false, json::string(p.content)),
            // A question beside the running turn.
            "BtwBegin" => add(Role::User, false, json::string(p.question)),
            "BtwEnd" => add(Role::Assistant, false, json::string(p.response)),
            // What the user wrote when refusing an action.
            "ApprovalResponse" => add(Role::User, false, json::string(p.feedback)),
            // A subagent's events are also in its own file.
            _ if !ask.hidden => {}
            "Notification" => add(Role::System, true, json::string(p.body)),
            "ToolCall" => add(Role::Tool, true, Some(arguments(p.function))),
            "ToolResult" => {
                let r = p.return_value.and_then(|v| serde_json::from_str::<Returned>(v.get()).ok());
                if let Some(r) = r {
                    let mut all = texts(r.output);
                    all.extend(json::string(r.message));
                    push_output(&mut out, when, all.join("\n"));
                }
            }
            _ => {}
        }
        out[first..].iter_mut().for_each(|m| m.key = number.to_string());
        Some(())
    });
    out
}

fn push(out: &mut Vec<Message>, when: Option<i64>, role: Role, hidden: bool, text: String) {
    if !text.trim().is_empty() {
        let m = Message::new("", when, role, text);
        out.push(if hidden { m.hidden() } else { m });
    }
}

fn push_output(out: &mut Vec<Message>, when: Option<i64>, text: String) {
    if !text.trim().is_empty() {
        out.push(Message::new("", when, Role::Tool, text).output());
    }
}

fn said_by_agent(part: &Part, when: Option<i64>, ask: &Ask, out: &mut Vec<Message>) {
    if let Some(text) = json::string(part.text) {
        push(out, when, Role::Assistant, false, text);
    } else if let Some(text) = json::string(part.think).filter(|_| ask.hidden) {
        push(out, when, Role::Assistant, true, text);
    }
}

fn arguments(function: Raw) -> String {
    let function = function.and_then(|f| serde_json::from_str::<Function>(f.get()).ok());
    function.and_then(|f| json::string(f.arguments)).unwrap_or_default()
}

/// Splits a user's turn into what was typed and what Kimi put into it.
fn user(parts: Vec<String>, when: Option<i64>, ask: &Ask, out: &mut Vec<Message>) {
    /// A part that starts like this was written by Kimi. The web interface
    /// sends an uploaded file as several parts: its tag, its text, its end.
    const ADDED: &[&str] = &[
        "<notification id=\"",
        "<imported_context source=\"",
        "[Imported context from ",
        "<uploaded_files>",
        "<image path=\"",
        "</image>",
        "<video path=\"",
        "</video>",
    ];
    const GIT_END: &str = "</git-context>";
    // Summaries, imports and reminders begin with a part of this kind, and all
    // parts after it belong to it.
    let by_kimi = parts.first().is_some_and(|p| p.trim_start().starts_with("<system>"));
    let mut file = false;
    for text in parts {
        let start = text.trim_start();
        let mut rest = text.as_str();
        let mut added = by_kimi || ADDED.iter().any(|a| start.starts_with(a));
        if start.starts_with("<document path=\"") {
            file = true;
        }
        if file {
            added = true;
            file = !start.starts_with("</document>");
        }
        if !added
            && start.starts_with("<git-context>")
            && let Some(end) = text.find(GIT_END).map(|at| at + GIT_END.len())
        {
            if ask.hidden {
                push(out, when, Role::System, true, text[..end].to_owned());
            }
            rest = text[end..].trim_start();
        }
        match injected::typed(rest).filter(|_| !added) {
            Some(typed) => {
                push(out, when, Role::User, false, typed.into_owned());
                if ask.hidden {
                    push(out, when, Role::System, true, injected::added(rest));
                }
            }
            None if ask.hidden => push(out, when, Role::System, true, rest.to_owned()),
            None => {}
        }
    }
}

fn parts(content: Raw<'_>) -> Vec<Part<'_>> {
    json::list(content).into_iter().filter_map(|p| serde_json::from_str(p.get()).ok()).collect()
}

/// Content is one string, or a list of parts of which some hold text.
fn texts(content: Raw) -> Vec<String> {
    match json::string(content) {
        Some(text) => vec![text],
        None => parts(content).iter().filter_map(|p| json::string(p.text)).collect(),
    }
}

/// MD5 as in RFC 1321. Kimi names the folder of a project by it, and one small
/// function is less to carry than a dependency.
fn md5(data: &[u8]) -> String {
    const SHIFTS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let mut state: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let mut padded = data.to_vec();
    padded.push(0x80);
    padded.resize(padded.len().next_multiple_of(64), 0);
    if data.len() % 64 >= 56 {
        padded.resize(padded.len() + 64, 0);
    }
    let end = padded.len() - 8;
    padded[end..].copy_from_slice(&(data.len() as u64).wrapping_mul(8).to_le_bytes());
    for block in padded.as_chunks::<64>().0 {
        let words: Vec<u32> = block.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (mix, word) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            // The constants are defined as this sine.
            let constant = (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32;
            let sum = a.wrapping_add(mix).wrapping_add(constant).wrapping_add(words[word]);
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(SHIFTS[i / 16][i % 4]));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    state.iter().flat_map(|s| s.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    const WIRE: &str = r#"{"type":"metadata","protocol_version":"1.9"}
{"timestamp":1893578400.5,"message":{"type":"TurnBegin","payload":{"user_input":"Why is the cart empty?"}}}
{"timestamp":1893578401.0,"message":{"type":"StepBegin","payload":{"n":1}}}
{"timestamp":1893578402.0,"message":{"type":"ContentPart","payload":{"type":"think","think":"look at cookies","encrypted":null}}}
{"timestamp":1893578403.0,"message":{"type":"ContentPart","payload":{"type":"text","text":"The cookie expired."}}}
{"timestamp":1893578404.0,"message":{"type":"ToolCall","payload":{"type":"function","id":"t1","function":{"name":"Shell","arguments":"{\"command\":\"ls carts\"}"},"extras":null}}}
{"timestamp":1893578405.0,"message":{"type":"ApprovalResponse","payload":{"request_id":"r1","response":"reject","feedback":"only look"}}}
{"timestamp":1893578406.0,"message":{"type":"ToolResult","payload":{"tool_call_id":"t1","return_value":{"is_error":false,"output":"cart.json","message":"ok","display":[]}}}}
{"timestamp":1893578407.0,"message":{"type":"SubagentEvent","payload":{"agent_id":"a1","event":{"type":"ContentPart","payload":{"type":"text","text":"from a helper"}}}}}
{"timestamp":1893578408.0,"message":{"type":"SteerInput","payload":{"user_input":[{"type":"text","text":"Then renew it"},{"type":"image_url","image_url":{"url":"data:x"}}]}}}
{"timestamp":1893578409.0,"message":{"type":"Notification","payload":{"id":"n1","title":"t","body":"task finished"}}}
{"timestamp":1893578410.0,"message":{"type":"TurnBegin","payload":{"user_input":"<system-reminder>Background tasks have completed.</system-reminder>"}}}
{"timestamp":1893578411.0,"message":{"type":"TurnEnd","payload":{}}}
"#;
    const CONTEXT: &str = r#"{"role": "_system_prompt", "content": "You are a helper"}
{"role": "_checkpoint", "id": 0}
{"role":"user","content":"<system>CHECKPOINT 0</system>"}
{"role":"user","content":"Why is the cart empty?"}
{"role":"assistant","content":[{"type":"think","think":"look at cookies"},{"type":"text","text":"The cookie expired."}],"tool_calls":[{"type":"function","id":"t1","function":{"name":"Shell","arguments":"{\"command\":\"ls carts\"}"}}]}
{"role": "_usage", "token_count": 12}
{"role":"tool","content":[{"type":"text","text":"<system>ok</system>"},{"type":"text","text":"cart.json"}],"tool_call_id":"t1"}
{"role":"user","content":"Then renew it"}
"#;
    /// `md5("/work/shop")`
    const SHOP: &str = "sessions/HASH/s1";

    fn shop(rest: &str) -> String {
        SHOP.replace("HASH", &md5(b"/work/shop")) + rest
    }

    fn read(files: &[(String, &str)], hidden: bool) -> (Vec<Conversation>, Vec<String>) {
        let files: Vec<(&str, &[u8])> = files.iter().map(|(n, t)| (n.as_str(), t.as_bytes())).collect();
        read_files(&Kimi, &files, &Ask { hidden, subagents: true, ..Ask::default() })
    }

    fn hidden_texts(c: &Conversation) -> Vec<&str> {
        c.messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect()
    }

    const KNOWN: &str = r#"{"work_dirs":[{"path":"/work/garden","kaos":"local"},{"path":"/work/shop","kaos":"local","last_session_id":"s1"}]}"#;

    #[test]
    fn md5_matches_the_standard() {
        assert_eq!(md5(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        let long = "1234567890".repeat(8);
        assert_eq!(md5(long.as_bytes()), "57edf4a22be3c955ac49da2e2107b67a");
        // The length does not fit into the last block.
        assert_eq!(md5(&long.as_bytes()[..62]), "a29fba1f76305e4754853afb94525918");
    }

    #[test]
    fn reads_the_log_once_with_title_and_folders() {
        let state = r#"{"version":1,"custom_title":"Empty cart","archived":true,"additional_dirs":["/work/lib"]}"#;
        let files = [
            (shop("/wire.jsonl"), WIRE),
            (shop("/context.jsonl"), CONTEXT),
            (shop("/state.json"), state),
            ("kimi.json".into(), KNOWN),
        ];
        let (all, warnings) = read(&files, false);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 1);
        let c = &all[0];
        assert_eq!(
            (c.id.as_str(), c.title.as_deref(), c.archived, c.subagent),
            ("s1", Some("Empty cart"), true, false)
        );
        assert_eq!(c.folders, ["/work/shop", "/work/lib"]);
        assert_eq!(
            visible(c),
            [
                "User: Why is the cart empty?",
                "Assistant: The cookie expired.",
                "User: only look",
                "User: Then renew it"
            ]
        );
        assert_eq!(c.messages.len(), 4);
        assert_eq!((c.messages[0].key.as_str(), c.messages[0].time), ("2", Some(1_893_578_400_500)));
    }

    #[test]
    fn a_compressed_list_of_folders_is_read() {
        let packed = zstd::encode_all(KNOWN.as_bytes(), 3).unwrap();
        let context = shop("/context.jsonl");
        let files: [(&str, &[u8]); 2] = [(&context, CONTEXT.as_bytes()), ("kimi.json.zst", &packed)];
        let (all, warnings) = read_files(&Kimi, &files, &Ask::default());
        assert_eq!((all[0].folders.as_slice(), warnings.len()), (&["/work/shop".to_owned()][..], 0), "{warnings:?}");
    }

    #[test]
    fn hidden_text_comes_only_when_asked() {
        let (all, _) = read(&[(shop("/wire.jsonl"), WIRE), (shop("/context.jsonl"), CONTEXT)], true);
        assert_eq!(
            hidden_texts(&all[0]),
            [
                "You are a helper",
                "<system>CHECKPOINT 0</system>",
                "look at cookies",
                "{\"command\":\"ls carts\"}",
                "cart.json\nok",
                "task finished",
                "<system-reminder>Background tasks have completed.</system-reminder>"
            ]
        );
        assert_eq!(visible(&all[0]).len(), 4);
    }

    #[test]
    fn a_context_without_a_log_is_read_with_its_older_versions() {
        let first = "{\"role\":\"user\",\"content\":\"Plan the beds\"}\n{\"role\":\"assistant\",\"content\":\"Two beds\"}\n{\"role\":\"user\",\"content\":\"go on\"}\n";
        let second = "{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"<system>Previous context has been compacted.</system>\"},{\"type\":\"text\",\"text\":\"summary of before\"}]}\n{\"role\":\"user\",\"content\":\"go on\"}\n{\"role\":\"assistant\",\"content\":\"Roses\"}\n{\"role\":\"user\",\"content\":\"go on\"}\n";
        let third = "{\"role\":\"user\",\"content\":\"Water?\"}\n";
        let files = [
            (shop("/context_2.jsonl"), second),
            (shop("/context_1.jsonl"), first),
            (shop("/context.jsonl"), third),
            (shop("/metadata.json"), r#"{"title":"Garden","archived":true}"#),
        ];
        let (all, warnings) = read(&files, false);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].title.as_deref(), all[0].archived), (Some("Garden"), true));
        assert_eq!(
            visible(&all[0]),
            [
                "User: Plan the beds",
                "Assistant: Two beds",
                "User: go on",
                "Assistant: Roses",
                "User: go on",
                "User: Water?"
            ]
        );
        assert_eq!(all[0].messages[0].key, "context_1:1");
        assert!(hidden_texts(&read(&files, true).0[0]).contains(&"summary of before"));
    }

    /// A newer context repeats messages. The same words of another speaker, or in a text that
    /// is hidden, are no repetition.
    #[test]
    fn the_same_words_said_by_someone_else_are_no_repetition() {
        let line = |role: &str, text: &str| format!("{{\"role\":\"{role}\",\"content\":\"{text}\"}}\n");
        let first = [line("user", "Plan the beds"), line("assistant", "Roses"), line("tool", "Tulips")].concat();
        for word in ["Roses", "Tulips", "Plan the beds"] {
            let second = line("user", word);
            let files = [(shop("/context_1.jsonl"), first.as_str()), (shop("/context.jsonl"), second.as_str())];
            let mut want = vec!["User: Plan the beds".to_owned(), "Assistant: Roses".to_owned()];
            want.extend((word != "Plan the beds").then(|| format!("User: {word}")));
            for hidden in [false, true] {
                assert_eq!(visible(&read(&files, hidden).0[0]), want, "{word}, {hidden}");
            }
        }
    }

    #[test]
    fn what_was_said_before_there_was_a_log_is_kept() {
        let old =
            "{\"role\":\"user\",\"content\":\"Plan the beds\"}\n{\"role\":\"assistant\",\"content\":\"Two beds\"}\n";
        let joined = format!("{old}{CONTEXT}");
        let (all, _) = read(&[(shop("/wire.jsonl"), WIRE), (shop("/context.jsonl"), &joined)], false);
        assert_eq!(
            visible(&all[0])[..3],
            ["User: Plan the beds", "Assistant: Two beds", "User: Why is the cart empty?"]
        );
        assert_eq!(all[0].messages.len(), 6);
        // The context has the text of a skill where the log has the command.
        let skill = CONTEXT.replace("Why is the cart empty?", "Long text of a skill");
        let wire = WIRE.replace("Why is the cart empty?", "/skill:cart");
        let (all, _) = read(&[(shop("/wire.jsonl"), &wire), (shop("/context.jsonl"), &skill)], false);
        assert_eq!(visible(&all[0])[..2], ["User: /skill:cart", "Assistant: The cookie expired."]);
        assert_eq!(all[0].messages.len(), 4);
    }

    #[test]
    fn reads_the_oldest_layout_and_imported_sessions() {
        let hash = md5(b"/work/garden");
        let files = [
            (format!("sessions/{hash}/old.jsonl"), "{\"role\":\"user\",\"content\":\"Plan the beds\"}\n"),
            (format!("sessions/{hash}/old_sub_1.jsonl"), "{\"role\":\"user\",\"content\":\"count seeds\"}\n"),
            ("imported_sessions/im/wire.jsonl".into(), WIRE),
            ("imported_sessions/im/context.jsonl".into(), ""),
            ("kimi.json".into(), KNOWN),
        ];
        let (all, warnings) = read(&files, false);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["im", "old", "old_sub_1"]);
        assert_eq!((visible(&all[0]).len(), all[0].folders.len()), (4, 0));
        assert_eq!((visible(&all[1]).len(), &all[1].folders[..]), (1, &["/work/garden".to_owned()][..]));
        assert_eq!((all[2].subagent, all[2].parent.as_deref()), (true, Some("kimi:old")));
    }

    #[test]
    fn subagents_know_their_parent() {
        let task = "{\"timestamp\":1893578400,\"message\":{\"type\":\"TurnBegin\",\"payload\":{\"user_input\":\"<git-context>\\nBranch: main\\n</git-context>\\n\\nLook at it\"}}}\n";
        let files = [
            (shop("/context.jsonl"), CONTEXT),
            (shop("/subagents/a1/context.jsonl"), ""),
            (shop("/subagents/a1/wire.jsonl"), task),
            (shop("/subagents/a1/meta.json"), r#"{"agent_id":"a1","description":"Look at carts"}"#),
            (shop("/context_sub_1.jsonl"), "{\"role\":\"user\",\"content\":\"count carts\"}\n"),
            (shop("/context_sub_1_1.jsonl"), "{\"role\":\"user\",\"content\":\"count first\"}\n"),
            ("kimi.json".into(), KNOWN),
        ];
        let (all, _) = read(&files, false);
        assert_eq!(all.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a1", "s1", "s1_sub_1"]);
        for c in [&all[0], &all[2]] {
            assert_eq!((c.subagent, c.parent.as_deref(), c.folders.len()), (true, Some("kimi:s1"), 1));
        }
        assert_eq!(
            (all[0].title.as_deref(), visible(&all[0])),
            (Some("Look at carts"), vec!["User: Look at it".into()])
        );
        assert_eq!(visible(&all[2]), ["User: count first", "User: count carts"]);
        let bytes: Vec<(&str, &[u8])> = files.iter().map(|(n, t)| (n.as_str(), t.as_bytes())).collect();
        assert_eq!(read_files(&Kimi, &bytes, &Ask::default()).0.len(), 1);
    }

    #[test]
    fn uploads_and_imports_are_not_typed() {
        let ask = Ask { hidden: true, ..Ask::default() };
        let turn = |parts: &[&str]| {
            let mut c = Conversation::new(ID, "x");
            user(parts.iter().map(|p| (*p).to_owned()).collect(), None, &ask, &mut c.messages);
            (visible(&c), c.messages.iter().filter(|m| m.hidden).count())
        };
        let upload = [
            "<uploaded_files>\n1. /u/a.md\n</uploaded_files>\n\n",
            "<image path=\"/u/b.png\" content_type=\"image/png\">",
            "</image>\n\n",
            "<document path=\"/u/a.md\" content_type=\"text/markdown\">",
            "old beds",
            "</document>\n\n",
            "Plan it",
        ];
        assert_eq!(turn(&upload), (vec!["User: Plan it".into()], 6));
        assert_eq!(turn(&["<system>The user has imported context</system>", "old talk"]), (vec![], 2));
        assert_eq!(turn(&["[Imported context from file 'a.md']"]), (vec![], 1));
        assert_eq!(turn(&["<notification id=\"n\" category=\"task\">x</notification>"]), (vec![], 1));
    }

    #[test]
    fn damage_is_reported_and_the_rest_is_read() {
        let wire = format!("{WIRE}{{broken\n{{\"timestamp\":1,\"message\":{{}}}}\n");
        let files = [
            (shop("/wire.jsonl"), wire.as_str()),
            (shop("/context.jsonl"), ""),
            (shop("/state.json"), "{\"custom_title\":"),
            ("kimi.json".into(), "[]"),
        ];
        let (all, warnings) = read(&files, false);
        assert_eq!((all[0].messages.len(), all[0].title.as_deref()), (4, None));
        assert_eq!(
            warnings,
            [
                "2 files with titles or folders are not valid JSON, so these may be missing",
                "2 lines are not valid records and were skipped"
            ]
        );
        survives_damage(&Kimi, &shop("/wire.jsonl"), WIRE.as_bytes());
        survives_damage(&Kimi, &shop("/context.jsonl"), CONTEXT.as_bytes());
    }

    #[test]
    fn roots_and_ids_come_from_paths() {
        let home = tempfile::tempdir().unwrap();
        let mut env = Env { home: home.path().into(), ..Env::default() };
        env.vars.insert("KIMI_SHARE_DIR".into(), "/data/kimi".into());
        assert_eq!(Kimi.default_roots(&env), [home.path().join(".kimi"), "/data/kimi".into()]);
        assert!(Kimi.unreadable(&env).is_empty());
        std::fs::create_dir(home.path().join(".kimi-code")).unwrap();
        assert_eq!(Kimi.unreadable(&env).len(), 1);
        let unit = |path: String| Unit {
            path: path.into(),
            root: "/r".into(),
            place: super::super::Place::Default,
            size: 0,
            changed: 0,
            pack: None,
            listed: Default::default(),
            ways: vec![],
            is_archived: false,
            tool: Default::default(),
        };
        assert!(Kimi.may_hold(&unit(shop("/context.jsonl")), "s1"));
        assert!(!Kimi.may_hold(&unit(shop("/context.jsonl")), "s2"));
        assert!(Kimi.may_hold(&unit(shop("/context_sub_2.jsonl")), "s1_sub_2"));
    }

    #[test]
    fn metadata_with_lone_surrogate_keeps_title() {
        let state = r#"{"version":1,"custom_title":"Cart bug \ud83d"}"#;
        let files = [(shop("/context.jsonl"), CONTEXT), (shop("/state.json"), state)];
        let (all, warnings) = read(&files, false);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all[0].title.as_deref(), Some("Cart bug \u{fffd}"));
    }
}
