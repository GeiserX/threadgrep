//! Codex: one JSONL "rollout" file per session, compressed when it is old.
//! Format: `codex-rs/protocol/src/protocol.rs` and `codex-rs/rollout` in
//! <https://github.com/openai/codex>.

use super::{Adapter, Ask, Unit, records, stem};
use crate::context::{Ctx, Env};
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;

pub struct Codex;

const ID: &str = "codex";

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    timestamp: Raw<'a>,
    #[serde(borrow)]
    payload: Raw<'a>,
}

#[derive(Deserialize)]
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
    source: Raw<'a>,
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

/// `rollout-2030-01-02T10-00-00-<id>`: the id is the last 36 characters.
fn id_of(unit: &Unit) -> String {
    let stem = stem(&unit.path);
    let uuid = stem.len().checked_sub(36).and_then(|at| stem.get(at..));
    uuid.filter(|u| u.bytes().filter(|b| *b == b'-').count() == 4).map(str::to_owned).unwrap_or(stem)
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
        ["sessions", "archived_sessions"]
            .iter()
            .flat_map(|d| [format!("{d}/**/rollout-*.jsonl"), format!("{d}/**/rollout-*.jsonl.zst")])
            .collect()
    }

    fn resume(&self) -> Option<&str> {
        Some("codex resume {id}")
    }

    fn root_variable(&self) -> Option<&str> {
        Some("CODEX_HOME")
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        id_of(unit) == id
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let mut c = Conversation::new(ID, id_of(unit));
        c.archived = unit.path.components().any(|p| p.as_os_str() == "archived_sessions");
        c.title = name_of(unit, &c.id);
        // The same words are recorded as model input and as an event for the
        // screen. The first kind is preferred; an event counts only when its
        // text is nowhere else.
        let mut events: Vec<(usize, Message)> = Vec::new();
        let mut has_meta = false;
        records(ID, unit, ctx, |number, line| {
            let r: Record = serde_json::from_str(line).ok()?;
            let when = json::time(r.timestamp);
            let Some(payload) = r.payload else {
                // Versions of early 2025 wrote the items without a wrapper.
                let p: Payload = serde_json::from_str(line).ok()?;
                item(&p, number, when, ask, &mut c.messages);
                return Some(());
            };
            let kind = json::cow(r.kind)?;
            // An unknown record of a newer version is not a damaged line.
            let Ok(p) = serde_json::from_str::<Payload>(payload.get()) else { return Some(()) };
            match &*kind {
                "session_meta" => {
                    // A fork repeats the records of its origin. Only the first
                    // one is about this session.
                    if !has_meta {
                        has_meta = true;
                        c.subagent = json::cow(p.thread_source).is_some_and(|s| s == "subagent")
                            // A headless run (`codex exec`) has no person in it.
                            || p.source.is_some_and(|s| s.get().contains("subagent") || s.get() == "\"exec\"");
                        c.parent = parent(p.source);
                    }
                    if json::cow(p.id).is_none_or(|id| id == c.id)
                        && let Some(cwd) = json::cow(p.cwd)
                    {
                        c.add_folder(&cwd);
                    }
                }
                "turn_context" => {
                    if let Some(cwd) = json::cow(p.cwd) {
                        c.add_folder(&cwd);
                    }
                }
                "response_item" => item(&p, number, when, ask, &mut c.messages),
                "event_msg" => {
                    if let Some(name) = json::string(p.thread_name) {
                        c.title = Some(name);
                    }
                    if let Some((role, text)) = event(&p) {
                        events.push((c.messages.len(), Message::new(number, when, role, text)));
                    }
                }
                _ => {}
            }
            Some(())
        });
        let known: HashSet<String> = c.messages.iter().map(|m| m.text.trim().to_owned()).collect();
        for (at, mut m) in events.into_iter().rev() {
            if m.role == Role::User {
                match injected::typed(&m.text).map(|t| t.into_owned()) {
                    Some(t) => m.text = t,
                    None => continue,
                }
            }
            if !known.contains(m.text.trim()) && !m.text.trim().is_empty() {
                c.messages.insert(at, m);
            }
        }
        sink(c);
    }
}

/// The user's name for a session is in an index file at the root. The last
/// entry for an id counts.
fn name_of(unit: &Unit, id: &str) -> Option<String> {
    let index = unit.root.join("session_index.jsonl");
    if index.metadata().ok()?.len() > 32 << 20 {
        return None;
    }
    let text = std::fs::read_to_string(index).ok()?;
    let line = text.lines().rev().find(|l| l.contains(id))?;
    let entry: Value = serde_json::from_str(line).ok()?;
    (entry["id"] == id).then(|| entry["thread_name"].as_str().map(str::to_owned)).flatten()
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

fn item(p: &Payload, number: u64, when: Option<i64>, ask: &Ask, out: &mut Vec<Message>) {
    let mut hide = |role, text: String| {
        if ask.hidden && !text.trim().is_empty() {
            out.push(Message::new(number, when, role, text).hidden());
        }
    };
    match json::cow(p.kind).as_deref() {
        Some("message") => match json::cow(p.role).as_deref() {
            Some("assistant") => {
                let text = text_of(p.content).join("\n");
                if !text.trim().is_empty() {
                    out.push(Message::new(number, when, Role::Assistant, text));
                }
            }
            Some("user") => {
                for text in text_of(p.content) {
                    match injected::typed(&text) {
                        Some(typed) => out.push(Message::new(number, when, Role::User, typed)),
                        None if ask.hidden && !text.trim().is_empty() => {
                            out.push(Message::new(number, when, Role::System, text).hidden());
                        }
                        None => {}
                    }
                }
            }
            _ => hide(Role::System, text_of(p.content).join("\n")),
        },
        Some("reasoning") => hide(Role::Assistant, text_of(p.summary).join("\n")),
        Some(_) if ask.hidden => {
            for raw in [p.arguments, p.input] {
                if let Some(raw) = raw {
                    hide(Role::Tool, json::string(Some(raw)).unwrap_or_else(|| raw.get().to_owned()));
                }
            }
            hide(Role::Tool, text_of(p.output).join("\n"));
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
    use super::super::testing::*;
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
    fn subagents_are_recognized() {
        let meta = r#"{"type":"session_meta","payload":{"id":"x","cwd":"/w","source":{"subagent":{"thread_spawn":{"parent_thread_id":"p1","depth":1}}}}}"#;
        let (all, _) = read_files(&Codex, &[(NAME, meta.as_bytes())], &Ask::default());
        assert_eq!((all[0].subagent, all[0].parent.as_deref()), (true, Some("codex:p1")));
    }

    #[test]
    fn damage_is_survived() {
        survives_damage(&Codex, NAME, SESSION.as_bytes());
    }
}
