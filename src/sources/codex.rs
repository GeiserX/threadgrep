//! Codex: one JSONL "rollout" file per session, compressed when it is old.
//! Format: `codex-rs/protocol/src/protocol.rs` and `codex-rs/rollout` in
//! <https://github.com/openai/codex>.

use super::{Adapter, Ask, Unit, copies, records_while, side_file, stem};
use crate::context::{Ctx, Env};
use crate::exclude::Spot;
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

pub struct Codex;

const ID: &str = "codex";

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    timestamp: Raw<'a>,
    #[serde(borrow, default, deserialize_with = "de_payload")]
    payload: PayloadSlot<'a>,
}

#[derive(Default)]
enum PayloadSlot<'a> {
    #[default]
    Missing,
    Other,
    Object(Box<Payload<'a>>),
}

fn de_payload<'de, D: serde::Deserializer<'de>>(d: D) -> Result<PayloadSlot<'de>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = PayloadSlot<'de>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a codex payload")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut p = Payload::default();
            while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                match &*key {
                    "type" => p.kind = map.next_value()?,
                    "role" => p.role = map.next_value()?,
                    "content" => p.content = map.next_value()?,
                    "message" => p.message = map.next_value()?,
                    "item" => p.item = map.next_value()?,
                    "cwd" => p.cwd = map.next_value()?,
                    "id" => p.id = map.next_value()?,
                    "session_id" => p.session_id = map.next_value()?,
                    "forked_from_id" => p.forked_from_id = map.next_value()?,
                    "parent_thread_id" => p.parent_thread_id = map.next_value()?,
                    "source" => p.source = map.next_value()?,
                    "originator" => p.originator = map.next_value()?,
                    "thread_source" => p.thread_source = map.next_value()?,
                    "thread_name" => p.thread_name = map.next_value()?,
                    "output" => p.output = map.next_value()?,
                    "arguments" => p.arguments = map.next_value()?,
                    "input" => p.input = map.next_value()?,
                    "summary" => p.summary = map.next_value()?,
                    _ => {
                        let _: serde::de::IgnoredAny = map.next_value()?;
                    }
                }
            }
            Ok(PayloadSlot::Object(Box::new(p)))
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(PayloadSlot::Missing)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(PayloadSlot::Other)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(PayloadSlot::Other)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(PayloadSlot::Other)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(PayloadSlot::Other)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(PayloadSlot::Other)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(PayloadSlot::Other)
        }
    }
    d.deserialize_any(Visitor)
}

#[derive(Default, Deserialize)]
struct Payload<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    role: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    message: Raw<'a>,
    #[serde(borrow)]
    item: Raw<'a>,
    #[serde(borrow)]
    cwd: Raw<'a>,
    #[serde(borrow)]
    id: Raw<'a>,
    #[serde(borrow)]
    session_id: Raw<'a>,
    #[serde(borrow)]
    forked_from_id: Raw<'a>,
    #[serde(borrow)]
    parent_thread_id: Raw<'a>,
    #[serde(borrow)]
    source: Raw<'a>,
    #[serde(borrow)]
    originator: Raw<'a>,
    #[serde(borrow)]
    thread_source: Raw<'a>,
    #[serde(borrow)]
    thread_name: Raw<'a>,
    #[serde(borrow)]
    output: Raw<'a>,
    #[serde(borrow)]
    arguments: Raw<'a>,
    #[serde(borrow)]
    input: Raw<'a>,
    #[serde(borrow)]
    summary: Raw<'a>,
}

/// `rollout-2030-01-02T10-00-00-<id>`. After a revert, `_` and the id of the
/// rollout follow the id of the thread.
fn id_of(unit: &Unit) -> String {
    let stem = stem(&unit.path);
    let name = stem.rsplit_once('_').map_or(stem.as_str(), |(name, _)| name);
    let uuid = name.len().checked_sub(36).and_then(|at| name.get(at..));
    uuid.filter(|u| u.bytes().filter(|b| *b == b'-').count() == 4).map(str::to_owned).unwrap_or_else(|| stem.clone())
}

/// The first record has the id. A file without one is not read to its end for it.
const START: u64 = 100;

fn is_whole_id(named: &str) -> bool {
    named.len() == 36 && named.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())
}

/// Whether the name of the file has the id of another session than its first record.
fn is_other(named: &str, inside: &str) -> bool {
    is_whole_id(named) && !inside.is_empty() && !inside.eq_ignore_ascii_case(named)
}

impl Adapter for Codex {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Codex"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = vec![env.home.join(".codex")];
        roots.extend(env.var("CODEX_HOME").map(|p| env.expand(p)));
        roots
    }

    fn files(&self) -> Vec<String> {
        ["sessions", "archived_sessions"].map(|d| format!("{d}/**/rollout-*.jsonl")).to_vec()
    }

    /// Codex compresses old files itself.
    fn opens_compressed(&self, path: &Path) -> bool {
        path.extension().is_some_and(|end| end == "zst")
    }

    fn packs(&self) -> bool {
        true
    }

    fn resume(&self) -> Option<&str> {
        Some("codex resume {id}")
    }

    fn root_variable(&self) -> Option<&str> {
        Some("CODEX_HOME")
    }

    fn unreadable(&self, env: &Env) -> Vec<(PathBuf, String)> {
        let old = |p: &PathBuf| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("rollout-") && name.ends_with(".json")
        };
        self.default_roots(env)
            .into_iter()
            .filter_map(|r| std::fs::read_dir(r.join("sessions")).ok()?.flatten().map(|e| e.path()).find(old))
            .map(|p| (p, "is from the first Codex CLI of 2025, whose format is not covered".into()))
            .collect()
    }

    fn is_archive(&self, below: &str) -> bool {
        below.split('/').next() == Some("archived_sessions")
    }

    fn is_one_file(&self) -> bool {
        true
    }

    fn id_in_name(&self, unit: &Unit) -> Option<String> {
        Some(id_of(unit))
    }

    fn can_have_two_ids(&self, unit: Option<&Unit>) -> bool {
        unit.is_none_or(|unit| is_whole_id(&id_of(unit)))
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let mut c = Conversation::new(ID, id_of(unit));
        c.archived = unit.is_archived || unit.path.components().any(|p| p.as_os_str() == "archived_sessions");
        let mut names = names_of(unit, &c.id, ctx);
        c.title = names.pop();
        c.titles = names;
        // The same words are recorded as model input and as an event for the
        // screen. The first kind is preferred; an event counts only when its
        // text is nowhere else.
        let mut events: Vec<(usize, Message)> = Vec::new();
        let mut known: HashSet<String> = HashSet::new();
        let mut has_meta = false;
        let mut is_wanted = true;
        records_while(ID, unit, ctx, |number, line| {
            if ask.only_id && number > START {
                return Some(false);
            }
            let r: Record = serde_json::from_str(line).ok()?;
            let when = json::time(r.timestamp);
            let known_of = |c: &Conversation| (c.messages.len(), c.folders.len(), c.family.len(), c.titles.len());
            let before = (known_of(&c), c.title.is_some(), events.len(), has_meta);
            let p = match r.payload {
                PayloadSlot::Missing => {
                    // Versions of early 2025 wrote the items without a wrapper.
                    let p: Payload = serde_json::from_str(line).ok()?;
                    item(&p, number, when, ask, &mut c.messages, &mut known);
                    if known_of(&c) != before.0 {
                        ctx.keep();
                    }
                    return Some(true);
                }
                PayloadSlot::Other => return Some(true),
                PayloadSlot::Object(p) => p,
            };
            let kind = json::cow(r.kind)?;
            match &*kind {
                "session_meta" => {
                    // A fork repeats the records of its origin. Only the first
                    // one is about this session, but all of them are its family.
                    for id in [p.id, p.forked_from_id, p.parent_thread_id, p.session_id] {
                        json::cow(id).into_iter().for_each(|id| c.relate(&id));
                    }
                    let own = !has_meta || json::cow(p.id).is_some_and(|id| id == c.id);
                    if !has_meta {
                        has_meta = true;
                        // Others can name either id, so nobody knows what belongs to this file.
                        if let Some(id) = json::cow(p.id).filter(|id| is_other(&c.id, id)) {
                            c.is_unsure = true;
                            ctx.lose(c.key());
                            ctx.lose(format!("{ID}:{id}"));
                        }
                        c.subagent = json::cow(p.thread_source)
                            .is_some_and(|s| matches!(&*s, "subagent" | "guardian_review" | "memory_consolidation"))
                            // A headless run (`codex exec`) has no person in it.
                            || p.source.is_some_and(|s| s.get().contains("subagent") || s.get().contains("\"internal\"") || s.get() == "\"exec\"");
                        // The programs of Codex itself have it in their names.
                        c.driven = json::cow(p.originator).is_some_and(|o| !o.to_lowercase().starts_with("codex"));
                        c.parent = parent(p.source);
                        // A run without a person can have written gigabytes.
                        is_wanted = !ask.only_id && (!c.subagent || ask.subagents || ctx.hears_all());
                    }
                    if own && let Some(cwd) = json::cow(p.cwd) {
                        c.add_folder(&cwd);
                    }
                }
                "turn_context" => {
                    if let Some(cwd) = json::cow(p.cwd) {
                        c.add_folder(&cwd);
                    }
                }
                "response_item" => item(&p, number, when, ask, &mut c.messages, &mut known),
                "realtime_item" => {
                    if let Ok(v) = serde_json::from_str::<Value>(line) {
                        c.messages.extend(spoken_value(&v["payload"], number, when));
                    }
                }
                "event_msg" => {
                    if let Some(name) = json::string(p.thread_name) {
                        ctx.title_at(number);
                        c.retitle(Some(name));
                    }
                    if let Some((role, text)) = event(&p) {
                        events.push((c.messages.len(), Message::new(number, when, role, text)));
                    }
                }
                _ => {}
            }
            if (known_of(&c), c.title.is_some(), events.len(), has_meta) != before {
                ctx.keep();
            }
            Some(is_wanted)
        });
        if !is_wanted {
            return;
        }
        if !has_meta && ctx.lost().unit {
            // The first record says which session started this one.
            ctx.lose_source(ID);
        }
        let items = std::mem::take(&mut c.messages);
        c.messages.reserve(items.len() + events.len());
        let mut events = events.into_iter().peekable();
        for (i, item) in items.into_iter().map(Some).chain([None]).enumerate() {
            while let Some((_, m)) = events.next_if(|(at, _)| *at <= i) {
                c.messages.extend(only_event(m, &known));
            }
            c.messages.extend(item);
        }
        sink(c);
    }
}

/// An event whose text is not in the items, without what the tool added.
fn only_event(mut m: Message, known: &HashSet<String>) -> Option<Message> {
    if m.role == Role::User {
        m.text = injected::typed(&m.text)?.into_owned();
    }
    (!m.text.trim().is_empty() && !known.contains(&plain(&m.text))).then_some(m)
}

/// A text without spacing, for comparing an item with its event.
fn plain(text: &str) -> String {
    text.split_whitespace().collect()
}

fn without(text: &str, open: &str, close: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(open)
        && let Some(end) = rest[at..].find(close)
    {
        out.push_str(&rest[..at]);
        rest = &rest[at + end + close.len()..];
    }
    out + rest
}

/// What was said in a voice conversation (`codex-rs/protocol/src/realtime.rs`).
fn spoken_value(v: &Value, number: u64, when: Option<i64>) -> Option<Message> {
    let said = match v["type"].as_str()? {
        "transcript_segment" => v,
        "frame" => &v["channels"]["voice_transcript"],
        _ => return None,
    };
    let role = if said["role"] == "user" { Role::User } else { Role::Assistant };
    let text = said["text"].as_str().filter(|t| !t.trim().is_empty())?;
    Some(Message::new(number, when, role, text))
}

type IndexStamp = (u64, u64, u64, i128, i128);

struct SessionIndex {
    /// For each session id: `(thread_names, raw_lines)` so `ctx.hear` sees every line.
    entries: HashMap<String, (Vec<String>, Vec<String>)>,
    bad_lines: Vec<String>,
    /// The length of the text, which a compressed file does not tell.
    size: usize,
}

fn index_stamp(path: &Path) -> Option<IndexStamp> {
    let m = path.metadata().ok()?;
    let time = |s: i64, ns: i64| i128::from(s) * 1_000_000_000 + i128::from(ns);
    Some((m.dev(), m.ino(), m.len(), time(m.mtime(), m.mtime_nsec()), time(m.ctime(), m.ctime_nsec())))
}

type IndexCache = HashMap<PathBuf, (IndexStamp, Arc<SessionIndex>)>;

static INDEX_CACHE: LazyLock<Mutex<IndexCache>> = LazyLock::new(Mutex::default);

/// The user's names for a session, from the index file at each root and its
/// compressed copies. A file that was moved keeps its name in the root that it came from.
/// The last name counts, so the plain file of its own root comes last.
fn names_of(unit: &Unit, id: &str, ctx: &Ctx) -> Vec<String> {
    let others = unit.tool.roots.iter().filter(|root| **root != unit.root);
    let files = others.chain([&unit.root]).flat_map(|root| copies(&root.join("session_index.jsonl")).into_iter().rev());
    files.flat_map(|index| names_in_index(&index, id, ctx)).collect()
}

/// Cached in memory per `(path, stamp)` so reading
/// thousands of sessions in one root parses `session_index.jsonl` once.
fn names_in_index(index: &Path, id: &str, ctx: &Ctx) -> Vec<String> {
    if let Some(stamp) = index_stamp(index) {
        let cached = INDEX_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(index)
            // With a smaller limit, the file is refused as if it was never read.
            .filter(|(s, idx)| *s == stamp && idx.size <= ctx.max_line)
            .map(|(_, idx)| idx.clone());
        let parsed = match cached {
            Some(idx) => idx,
            None => {
                let Some(text) = side_file(ID, index, ctx).map(json::text_of) else { return vec![] };
                let mut entries: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
                let mut bad_lines = Vec::new();
                for line in text.lines() {
                    match serde_json::from_str::<Value>(line) {
                        Ok(entry) => {
                            if let Some(eid) = entry["id"].as_str() {
                                let slot = entries.entry(eid.to_owned()).or_default();
                                slot.1.push(line.to_owned());
                                if let Some(name) = entry["thread_name"].as_str() {
                                    slot.0.push(name.to_owned());
                                }
                            }
                        }
                        Err(_) => bad_lines.push(line.to_owned()),
                    }
                }
                let idx = Arc::new(SessionIndex { entries, bad_lines, size: text.len() });
                if index_stamp(index) == Some(stamp) {
                    INDEX_CACHE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(index.to_owned(), (stamp, idx.clone()));
                }
                idx
            }
        };
        for _ in parsed.bad_lines.iter().filter(|l| l.contains(id)) {
            ctx.warn(ID, "names of sessions are not valid records and were skipped", Some(index));
        }
        if let Some((names, lines)) = parsed.entries.get(id) {
            for line in lines {
                ctx.hear(line, Spot::Whole);
            }
            return names.clone();
        }
        return vec![];
    }
    let Some(text) = side_file(ID, index, ctx).map(json::text_of) else { return vec![] };
    let mut names = Vec::new();
    for line in text.lines().filter(|l| l.contains(id)) {
        match serde_json::from_str::<Value>(line) {
            Ok(entry) if entry["id"] == id => {
                ctx.hear(line, Spot::Whole);
                names.extend(entry["thread_name"].as_str().map(str::to_owned));
            }
            Ok(_) => {}
            Err(_) => ctx.warn(ID, "names of sessions are not valid records and were skipped", Some(index)),
        }
    }
    names
}

fn parent(source: Raw) -> Option<String> {
    let source = json::value(source)?;
    let id = source.pointer("/subagent/thread_spawn/parent_thread_id")?.as_str()?;
    Some(format!("{ID}:{id}"))
}

fn text_of(content: Raw) -> Vec<String> {
    #[derive(Deserialize)]
    struct Part<'a> {
        #[serde(borrow)]
        text: Raw<'a>,
    }
    if let Some(text) = json::string(content) {
        return vec![text];
    }
    json::list(content)
        .into_iter()
        .filter_map(|p| json::string(serde_json::from_str::<Part>(p.get()).ok()?.text))
        .collect()
}

fn item(p: &Payload, number: u64, when: Option<i64>, ask: &Ask, out: &mut Vec<Message>, known: &mut HashSet<String>) {
    let hide = |out: &mut Vec<Message>, role, text: String| {
        if (ask.everything() || role == Role::Tool && ask.hidden) && !text.trim().is_empty() {
            out.push(Message::new(number, when, role, text).hidden());
        }
    };
    match json::cow(p.kind).as_deref() {
        Some("message") => match json::cow(p.role).as_deref() {
            Some("assistant") => {
                // The event leaves out the marks of sources and a proposed plan.
                let text = without(&text_of(p.content).join("\n"), "<oai-mem-citation>", "</oai-mem-citation>");
                known.insert(plain(&text));
                known.insert(plain(&without(&text, "<proposed_plan>", "</proposed_plan>")));
                if !text.trim().is_empty() {
                    out.push(Message::new(number, when, Role::Assistant, text));
                }
            }
            Some("user") => {
                let parts = text_of(p.content);
                known.extend(injected::typed(&parts.concat()).map(|t| plain(&t)));
                for text in parts {
                    match injected::typed(&text) {
                        Some(typed) => {
                            known.insert(plain(&typed));
                            out.push(Message::new(number, when, Role::User, typed));
                            hide(out, Role::System, injected::added(&text));
                        }
                        None => hide(out, Role::System, text),
                    }
                }
            }
            _ => hide(out, Role::System, text_of(p.content).join("\n")),
        },
        Some("reasoning") => hide(out, Role::Assistant, text_of(p.summary).join("\n")),
        Some(_) if ask.hidden => {
            for raw in [p.arguments, p.input].into_iter().flatten() {
                hide(out, Role::Tool, json::string(Some(raw)).unwrap_or_else(|| raw.get().to_owned()));
            }
            let output = if ask.calls_only { vec![] } else { text_of(p.output) };
            let output = Some(output.join("\n")).filter(|t| !t.trim().is_empty());
            out.extend(output.map(|t| Message::new(number, when, Role::Tool, t).output()));
        }
        _ => {}
    }
}

fn event(p: &Payload) -> Option<(Role, String)> {
    match &*json::cow(p.kind)? {
        "user_message" => Some((Role::User, json::string(p.message)?)),
        "agent_message" => Some((Role::Assistant, json::string(p.message)?)),
        "item_completed" => {
            let item: Payload = serde_json::from_str(p.item?.get()).ok()?;
            let role = match &*json::cow(item.kind)? {
                "UserMessage" => Role::User,
                "AgentMessage" => Role::Assistant,
                _ => return None,
            };
            Some((role, text_of(item.content).join("\n")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Place, testing::*};
    use super::*;

    const UUID: &str = "00000000-0000-4000-8000-000000000001";
    const NAME: &str = "sessions/2030/01/02/rollout-2030-01-02T10-00-00-00000000-0000-4000-8000-000000000001.jsonl";
    const SESSION: &str = r##"{"timestamp":"2030-01-02T10:00:00.000Z","type":"session_meta","payload":{"id":"00000000-0000-4000-8000-000000000001","cwd":"/work/shop","source":"cli","thread_source":"user","base_instructions":{"text":"You are"}}}
{"timestamp":"2030-01-02T10:00:01.000Z","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"be careful"}]}}
{"timestamp":"2030-01-02T10:00:01.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /work/shop\n<INSTRUCTIONS>x</INSTRUCTIONS>"},{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}
{"timestamp":"2030-01-02T10:00:02.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Why is the cart empty?"}]}}
{"timestamp":"2030-01-02T10:00:02.000Z","type":"event_msg","payload":{"type":"user_message","message":"Why is the cart empty?"}}
{"timestamp":"2030-01-02T10:00:03.000Z","type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"thinking hard"}],"encrypted_content":"zzz"}}
{"timestamp":"2030-01-02T10:00:03.000Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":\"ls carts\"}"}}
{"timestamp":"2030-01-02T10:00:03.000Z","type":"response_item","payload":{"type":"function_call_output","output":"cart.json"}}
{"timestamp":"2030-01-02T10:00:04.000Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","content":[{"type":"Text","text":"Only on the screen."}]}}}
{"timestamp":"2030-01-02T10:00:05.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"The cookie expired."}]}}
{"timestamp":"2030-01-02T10:00:05.000Z","type":"event_msg","payload":{"type":"agent_message","message":"The cookie expired."}}
{"timestamp":"2030-01-02T10:00:06.000Z","type":"turn_context","payload":{"cwd":"/work/shop/web"}}
{"timestamp":"2030-01-02T10:00:06.000Z","type":"brand_new_kind","payload":[1,2]}
"##;

    #[test]
    fn keeps_each_message_once() {
        let index = format!(
            "{{\"id\":\"{UUID}\",\"thread_name\":\"Old\"}}\n{{\"id\":\"{UUID}\",\"thread_name\":\"Empty cart\"}}\n"
        );
        let files = [(NAME, SESSION.as_bytes()), ("session_index.jsonl", index.as_bytes())];
        let (all, warnings) = read_files(&Codex, &files, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        let c = &all[0];
        assert_eq!(
            (c.id.as_str(), c.title.as_deref(), c.subagent, c.archived),
            (UUID, Some("Empty cart"), false, false)
        );
        assert_eq!(c.folders, ["/work/shop", "/work/shop/web"]);
        assert_eq!(
            visible(c),
            ["User: Why is the cart empty?", "Assistant: Only on the screen.", "Assistant: The cookie expired."]
        );
    }

    #[test]
    fn hidden_text_comes_only_when_asked() {
        let (all, _) = read_files(&Codex, &[(NAME, SESSION.as_bytes())], &Ask { hidden: true, ..Ask::default() });
        let hidden: Vec<_> = all[0].messages.iter().filter(|m| m.hidden).map(|m| (m.role, m.text.len())).collect();
        assert_eq!(hidden.len(), 6, "{hidden:?}");
    }

    #[test]
    fn reads_compressed_archived_and_unwrapped_files() {
        let packed = zstd::encode_all(SESSION.as_bytes(), 3).unwrap();
        let name = NAME.replace("sessions/2030/01/02", "archived_sessions") + ".zst";
        let (all, _) = read_files(&Codex, &[(&name, &packed)], &Ask::default());
        assert!(all[0].archived && all[0].id == UUID && all[0].messages.len() == 3);
        let old = r#"{"id":"x","timestamp":"2025-01-01T00:00:00Z","instructions":null}
{"record_type":"state"}
{"type":"message","role":"user","content":[{"type":"input_text","text":"hello there"}]}"#;
        let (all, warnings) = read_files(&Codex, &[(NAME, old.as_bytes())], &Ask::default());
        assert_eq!(visible(&all[0]), ["User: hello there"]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_reverted_session_keeps_the_id_of_its_thread() {
        let name = NAME.replace(".jsonl", "_00000000-0000-4000-8000-000000000002.jsonl");
        let (all, _) = read_files(&Codex, &[(&name, SESSION.as_bytes())], &Ask::default());
        assert_eq!(all[0].id, UUID);
    }

    #[test]
    fn an_event_that_repeats_an_item_is_not_a_second_message() {
        let said = |kind: &str, role: &str, text: &str| {
            format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"{role}\",\"content\":[{{\"type\":\"{kind}\",\"text\":\"{text}\"}}]}}}}\n"
            )
        };
        let event = |kind: &str, text: &str| {
            format!("{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"{kind}\",\"message\":\"{text}\"}}}}\n")
        };
        let text = [
            event("user_message", "Plan  it"),
            said("input_text", "user", "Plan it"),
            said("output_text", "assistant", "Done.<oai-mem-citation>note 4</oai-mem-citation>"),
            event("agent_message", "Done."),
            event("agent_message", "Only here."),
            event("agent_message", "Only here."),
        ]
        .concat();
        let (all, _) = read_files(&Codex, &[(NAME, text.as_bytes())], &Ask::default());
        assert_eq!(visible(&all[0])[..2], ["User: Plan it", "Assistant: Done."]);
        assert!(visible(&all[0])[2..].iter().all(|m| m == "Assistant: Only here."));
    }

    #[test]
    fn a_voice_conversation_is_read() {
        let text = r#"{"type":"realtime_item","payload":{"type":"transcript_segment","role":"user","text":"Water the beds"}}
{"type":"realtime_item","payload":{"type":"frame","channels":{"voice_transcript":{"role":"assistant","text":"Every day"}}}}
{"type":"realtime_item","payload":{"type":"frame","channels":{}}}"#;
        let (all, _) = read_files(&Codex, &[(NAME, text.as_bytes())], &Ask::default());
        assert_eq!(visible(&all[0]), ["User: Water the beds", "Assistant: Every day"]);
    }

    #[test]
    fn a_long_session_of_events_is_read_in_one_pass() {
        let line = |i: usize| {
            format!("{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"agent_message\",\"message\":\"n{i}\"}}}}\n")
        };
        let text: String = (0..60_000).map(line).collect();
        let start = std::time::Instant::now();
        let (all, _) = read_files(&Codex, &[(NAME, text.as_bytes())], &Ask::default());
        assert_eq!(all[0].messages.len(), 60_000);
        // Comparing each with each takes minutes.
        assert!(start.elapsed().as_secs() < 20);
    }

    #[test]
    fn runs_without_a_person_are_recognized() {
        let ask = Ask { subagents: true, ..Ask::default() };
        for source in [
            r#""source":{"internal":"memory_consolidation"}"#,
            r#""source":"exec""#,
            r#""thread_source":"guardian_review""#,
        ] {
            let meta = format!(r#"{{"type":"session_meta","payload":{{"id":"x","cwd":"/w",{source}}}}}"#);
            assert!(read_files(&Codex, &[(NAME, meta.as_bytes())], &ask).0[0].subagent, "{source}");
        }
    }

    #[test]
    fn subagents_are_recognized() {
        let meta = r#"{"type":"session_meta","payload":{"id":"x","cwd":"/w","source":{"subagent":{"thread_spawn":{"parent_thread_id":"p1","depth":1}}}}}"#;
        let (all, _) = read_files(&Codex, &[(NAME, meta.as_bytes())], &Ask { subagents: true, ..Ask::default() });
        assert_eq!((all[0].subagent, all[0].parent.as_deref()), (true, Some("codex:p1")));
    }

    #[test]
    fn damage_is_survived() {
        survives_damage(&Codex, NAME, SESSION.as_bytes());
    }

    /// The text counts and not the file, which can be much smaller.
    #[test]
    fn a_smaller_limit_counts_for_an_index_that_was_read_before() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let line = format!("{{\"id\":\"{UUID}\",\"thread_name\":\"Cart\"}}{}\n", " ".repeat(5000));
        for (end, bytes) in [("", line.clone().into_bytes()), (".zst", zstd::encode_all(line.as_bytes(), 3).unwrap())] {
            let index = root.join(format!("session_index.jsonl{end}"));
            std::fs::write(&index, bytes).unwrap();
            let unit = Unit {
                path: root.join(NAME),
                root: root.clone(),
                place: Place::Default,
                size: 0,
                changed: 0,
                pack: None,
                listed: Default::default(),
                ways: vec![],
                is_archived: false,
                tool: Default::default(),
            };
            let mut ctx = Ctx::new(Env::default(), None);
            assert_eq!(names_of(&unit, UUID, &ctx), ["Cart"]);
            ctx.max_line = line.len() - 1;
            assert!(names_of(&unit, UUID, &ctx).is_empty(), "{end:?}");
            assert_eq!(ctx.warnings().len(), 1);
            std::fs::remove_file(index).unwrap();
        }
    }
}
