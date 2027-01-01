//! Claude Code: one JSONL file per session, and one per subagent below it.
//! There is no published format. This follows the files that versions 2.x write.

use super::{Adapter, Ask, BESIDE, Unit, is_member, records, stem};
use crate::context::{Ctx, Env};
use crate::exclude::Spot;
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use std::borrow::Cow;
use std::path::{Path, PathBuf};

pub struct Claude;

const ID: &str = "claude";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow, default, deserialize_with = "de_body")]
    message: Option<Body<'a>>,
    #[serde(borrow)]
    timestamp: Raw<'a>,
    #[serde(borrow)]
    cwd: Raw<'a>,
    #[serde(borrow)]
    session_id: Raw<'a>,
    #[serde(borrow)]
    forked_from: Raw<'a>,
    #[serde(borrow)]
    entrypoint: Raw<'a>,
    #[serde(borrow)]
    tool_use_result: Raw<'a>,
    #[serde(borrow)]
    is_meta: Raw<'a>,
    #[serde(borrow)]
    is_compact_summary: Raw<'a>,
    #[serde(borrow)]
    is_sidechain: Raw<'a>,
    #[serde(borrow)]
    origin: Raw<'a>,
    #[serde(borrow)]
    attachment: Raw<'a>,
    #[serde(borrow)]
    custom_title: Raw<'a>,
    #[serde(borrow)]
    ai_title: Raw<'a>,
    #[serde(borrow)]
    summary: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
}

struct Body<'a> {
    content: Content<'a>,
}

#[derive(Default)]
enum Content<'a> {
    #[default]
    None,
    Text(Cow<'a, str>),
    Blocks(Vec<Block<'a>>),
}

fn de_body<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Body<'de>>, D::Error> {
    struct BodyVisitor;
    impl<'de> serde::de::Visitor<'de> for BodyVisitor {
        type Value = Option<Body<'de>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a message body")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut content = Content::None;
            while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                if key == "content" {
                    content = map.next_value_seed(ContentSeed)?;
                } else {
                    let _: serde::de::IgnoredAny = map.next_value()?;
                }
            }
            Ok(Some(Body { content }))
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(None)
        }
    }
    d.deserialize_any(BodyVisitor)
}

struct ContentSeed;
impl<'de> serde::de::DeserializeSeed<'de> for ContentSeed {
    type Value = Content<'de>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct ContentVisitor;
        impl<'de> serde::de::Visitor<'de> for ContentVisitor {
            type Value = Content<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("message content")
            }
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Content::Text(Cow::Borrowed(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Content::Text(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(Content::Text(Cow::Owned(v)))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(block) = seq.next_element_seed(BlockSeed)? {
                    if let Some(block) = block {
                        out.push(block);
                    }
                }
                Ok(Content::Blocks(out))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
                Ok(Content::None)
            }
        }
        d.deserialize_any(ContentVisitor)
    }
}

struct BlockSeed;
impl<'de> serde::de::DeserializeSeed<'de> for BlockSeed {
    type Value = Option<Block<'de>>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct BlockVisitor;
        impl<'de> serde::de::Visitor<'de> for BlockVisitor {
            type Value = Option<Block<'de>>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a content block")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut block = Block { kind: None, text: None, thinking: None, input: None, content: None };
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    match &*key {
                        "type" => block.kind = map.next_value()?,
                        "text" => block.text = map.next_value()?,
                        "thinking" => block.thinking = map.next_value()?,
                        "input" => block.input = map.next_value()?,
                        "content" => block.content = map.next_value()?,
                        _ => {
                            let _: serde::de::IgnoredAny = map.next_value()?;
                        }
                    }
                }
                Ok(Some(block))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(None)
            }
        }
        d.deserialize_any(BlockVisitor)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Block<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    thinking: Raw<'a>,
    #[serde(borrow)]
    input: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attachment<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    prompt: Raw<'a>,
    #[serde(borrow)]
    command_mode: Raw<'a>,
    #[serde(borrow)]
    origin: Raw<'a>,
    #[serde(borrow)]
    is_meta: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForkedFrom<'a> {
    #[serde(borrow)]
    session_id: Raw<'a>,
}

#[derive(Deserialize)]
struct Origin<'a> {
    #[serde(borrow)]
    kind: Raw<'a>,
}

impl Adapter for Claude {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Claude Code"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = vec![env.home.join(".claude")];
        // The variable may hold several folders, split by commas.
        roots.extend(env.var("CLAUDE_CONFIG_DIR").into_iter().flat_map(|v| v.split(',')).map(|p| env.expand(p.trim())));
        roots.push(env.xdg("XDG_CONFIG_HOME", ".config", "claude"));
        roots
    }

    fn files(&self) -> Vec<String> {
        vec!["projects/**/*.jsonl".into()]
    }

    fn packs(&self) -> bool {
        true
    }

    fn resume(&self) -> Option<&str> {
        Some("claude --resume {id}")
    }

    fn root_variable(&self) -> Option<&str> {
        Some("CLAUDE_CONFIG_DIR")
    }

    fn is_one_file(&self) -> bool {
        true
    }

    fn id_in_name(&self, unit: &Unit) -> Option<String> {
        Some(stem(&unit.path))
    }

    fn owners(&self, unit: &Unit) -> Option<Vec<String>> {
        let name = stem(&unit.path);
        let own = format!("{ID}:{name}");
        if !name.starts_with("agent-") {
            return Some(vec![own]);
        }
        // `<session>/subagents/agent-1.jsonl`
        let folder = unit.path.ancestors().find(|a| a.ends_with("subagents"))?.parent()?;
        Some(vec![own, format!("{ID}:{}", folder.file_name()?.to_string_lossy())])
    }

    fn beside(&self, unit: &Unit, _id: &str, ctx: &Ctx) -> Vec<PathBuf> {
        let mut out = vec![unit.path.with_file_name(stem(&unit.path))];
        // Without its session, nobody else checks what lies beside a subagent.
        let sessions = unit.path.ancestors().filter(|a| a.ends_with("subagents")).filter_map(Path::parent);
        out.extend(sessions.filter(|s| !is_member(s, ctx)).map(Path::to_owned));
        out
    }

    fn project_folder(&self) -> Option<&str> {
        Some("projects")
    }

    /// `projects/<project>/<session>/...`
    fn owners_in(&self, folder: &str) -> Option<Vec<String>> {
        let mut parts = folder.split('/').skip_while(|part| *part != "projects").skip(2);
        Some(parts.next().map(|session| format!("{ID}:{}", stem(Path::new(session)))).into_iter().collect())
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let name = stem(&unit.path);
        // A workflow keeps its bookkeeping beside the agents' files.
        if name == "journal" {
            ctx.leave_out(BESIDE);
            return;
        }
        let subagent = name.starts_with("agent-");
        if subagent && !ask.subagents {
            return;
        }
        let mut c = Conversation::new(ID, name);
        c.subagent = subagent;
        c.no_resume = subagent;
        let (mut scripted, mut by_hand) = (false, false);
        let (mut custom, mut generated, mut summary) = (None, None, None);
        let mut side_folders: Vec<String> = Vec::new();
        let mut titles: Vec<String> = Vec::new();
        records(ID, unit, ctx, |number, line| {
            let r: Record = serde_json::from_str(line).ok()?;
            let kind = json::cow(r.kind)?;
            let known =
                |c: &Conversation| (c.messages.len(), c.folders.len(), c.family.len(), c.driven, c.parent.is_some());
            let before = (known(&c), titles.len(), side_folders.len(), scripted, by_hand);
            let side = !subagent && json::flag(r.is_sidechain);
            // A session that began as a copy keeps the id of its origin in the
            // records that it took over, or names it in a field.
            let fork = r.forked_from.and_then(|f| serde_json::from_str::<ForkedFrom>(f.get()).ok());
            for session in [r.session_id, fork.and_then(|f| f.session_id)] {
                json::cow(session).into_iter().for_each(|id| c.relate(&id));
            }
            if matches!(&*kind, "custom-title" | "ai-title" | "summary") {
                ctx.title_at(number);
            }
            match &*kind {
                "custom-title" => {
                    custom = json::string(r.custom_title).or(custom.take()).inspect(|t| titles.push(t.clone()))
                }
                "ai-title" => {
                    generated = json::string(r.ai_title).or(generated.take()).inspect(|t| titles.push(t.clone()))
                }
                "summary" => summary = json::string(r.summary).or(summary.take()).inspect(|t| titles.push(t.clone())),
                "user" | "assistant" | "attachment" | "system" => {
                    match json::cow(r.cwd) {
                        Some(cwd) if !side => c.add_folder(&cwd),
                        Some(cwd) if !side_folders.iter().any(|f| *f == cwd) => side_folders.push(cwd.into_owned()),
                        _ => {}
                    }
                    // `claude -p` in a script. Nobody typed in it.
                    // A session can also be continued once from a script.
                    if let Some(entry) = json::cow(r.entrypoint) {
                        *(if entry == "sdk-cli" { &mut scripted } else { &mut by_hand }) = true;
                        c.driven |= entry.starts_with("sdk-");
                    }
                    if subagent
                        && c.parent.is_none()
                        && let Some(session) = json::cow(r.session_id).filter(|s| !s.trim().is_empty())
                    {
                        c.parent = Some(format!("{ID}:{session}"));
                    }
                    let first = c.messages.len();
                    messages(&kind, &r, number, ask, &mut c.messages);
                    c.messages[first..].iter_mut().for_each(|m| m.sidechain = side);
                }
                // It says what the whole session is about, not one message.
                "pr-link" => ctx.hear(line, Spot::About),
                _ => {}
            }
            if (known(&c), titles.len(), side_folders.len(), scripted, by_hand) != before {
                ctx.keep();
            }
            Some(())
        });
        c.subagent |= scripted && !by_hand;
        // The first folder is the one of the session itself, and the rules judge all of them.
        side_folders.iter().for_each(|folder| c.add_folder(folder));
        // The records of a subagent can name another session than the one whose folder it is in.
        let home = unit.path.ancestors().filter(|a| subagent && a.ends_with("subagents")).last();
        if let Some(session) = home.and_then(Path::parent).and_then(Path::file_name) {
            c.relate(&session.to_string_lossy());
        }
        if subagent && c.parent.is_none() {
            // Then only the name of its folder tells which session it belongs to.
            c.parent = self.owners(unit).and_then(|names| names.into_iter().nth(1));
        }
        c.title = custom.or(generated).or(summary);
        c.titles = titles;
        sink(c);
    }
}

/// What the person answered to a question of the agent, or wrote when refusing
/// a tool. Claude Code records both as the result of the tool.
fn said_to_tool(r: &Record, content: &Content) -> Vec<String> {
    const REFUSED: &str = "the user said:";
    const ANSWERED: &str = "questions have been answered";
    let has_raw =
        |raw: Raw, what: &str| raw.is_some_and(|c| memchr::memmem::find(c.get().as_bytes(), what.as_bytes()).is_some());
    let mut out = Vec::new();
    let mut answered = false;
    match content {
        Content::Blocks(blocks) => {
            for block in blocks {
                if has_raw(block.content, ANSWERED) || has_raw(block.text, ANSWERED) {
                    answered = true;
                }
                if json::cow(block.kind).as_deref() == Some("tool_result") && has_raw(block.content, REFUSED) {
                    let text = texts(block.content).join("\n");
                    if text.starts_with("The user doesn't want to")
                        && let Some((_, said)) = text.split_once(REFUSED)
                    {
                        out.push(said.trim().to_owned());
                    }
                }
            }
        }
        Content::Text(t) => {
            answered = memchr::memmem::find(t.as_bytes(), ANSWERED.as_bytes()).is_some();
        }
        Content::None => {}
    }
    if answered
        && let Some(result) = json::value(r.tool_use_result)
        && let Some(answers) = result["answers"].as_object()
    {
        out.push(answers.values().filter_map(|a| a.as_str()).collect::<Vec<_>>().join("\n"));
    }
    out.retain(|t| !t.trim().is_empty());
    out
}

fn content_texts(content: &Content) -> Vec<String> {
    match content {
        Content::Text(t) => vec![t.as_ref().to_owned()],
        Content::Blocks(blocks) => blocks
            .iter()
            .filter(|b| json::cow(b.kind).as_deref() == Some("text"))
            .filter_map(|b| json::string(b.text))
            .collect(),
        Content::None => vec![],
    }
}

fn messages(kind: &str, r: &Record, number: u64, ask: &Ask, out: &mut Vec<Message>) {
    let when = json::time(r.timestamp);
    let mut user = |text: &str, injected: bool| {
        if injected {
            if ask.everything() {
                out.push(Message::new(number, when, Role::System, text).hidden());
            }
        } else if let Some(typed) = injected::typed(text) {
            out.push(Message::new(number, when, Role::User, typed));
            let added = if ask.everything() { injected::added(text) } else { String::new() };
            out.extend(
                Some(added).filter(|t| !t.is_empty()).map(|t| Message::new(number, when, Role::System, t).hidden()),
            );
        } else if ask.everything() && !text.trim().is_empty() {
            out.push(Message::new(number, when, Role::System, text).hidden());
        }
    };
    match kind {
        "attachment" => {
            // What the user types while the agent works is stored this way.
            let Some(a) = r.attachment.and_then(|a| serde_json::from_str::<Attachment>(a.get()).ok()) else { return };
            if json::cow(a.kind).as_deref() == Some("queued_command") {
                let by_tool = json::cow(a.command_mode).is_some_and(|m| m != "prompt" && m != "bash")
                    || not_human(a.origin)
                    || json::flag(a.is_meta);
                for text in texts(a.prompt) {
                    user(&text, by_tool);
                }
            }
        }
        "system" => {
            if let Some(text) = json::cow(r.content) {
                user(&text, true);
            }
        }
        "user" => {
            let Some(body) = &r.message else { return };
            let by_tool = json::flag(r.is_meta) || json::flag(r.is_compact_summary) || not_human(r.origin);
            for text in content_texts(&body.content) {
                user(&text, by_tool);
            }
            for text in said_to_tool(r, &body.content) {
                out.push(Message::new(number, when, Role::User, text));
            }
            if ask.everything()
                && let Content::Blocks(blocks) = &body.content
            {
                for block in blocks.iter().filter(|b| json::cow(b.kind).as_deref() == Some("tool_result")) {
                    let text = texts(block.content).join("\n");
                    out.push(Message::new(number, when, Role::Tool, text).output());
                }
            }
        }
        _ => {
            let Some(body) = &r.message else { return };
            let text = content_texts(&body.content).join("\n");
            if !text.trim().is_empty() {
                out.push(Message::new(number, when, Role::Assistant, text));
            }
            if ask.hidden
                && let Content::Blocks(blocks) = &body.content
            {
                for block in blocks {
                    if let Some(text) =
                        json::string(block.thinking).filter(|t| ask.everything() && !t.trim().is_empty())
                    {
                        out.push(Message::new(number, when, Role::Assistant, text).hidden());
                    } else if let Some(input) = block.input {
                        out.push(Message::new(number, when, Role::Tool, input.get()).hidden());
                    }
                }
            }
        }
    }
}

/// The origin names a sender that is not a person, such as a finished task.
fn not_human(origin: Raw) -> bool {
    let kind = origin.and_then(|o| {
        if o.get().starts_with('{') {
            json::string(serde_json::from_str::<Origin>(o.get()).ok()?.kind)
        } else {
            json::string(Some(o))
        }
    });
    kind.is_some_and(|k| !matches!(k.as_str(), "human" | "user"))
}

fn blocks(content: Raw<'_>) -> Vec<Block<'_>> {
    json::list(content).into_iter().filter_map(|b| serde_json::from_str(b.get()).ok()).collect()
}

/// Content is one string, or a list of blocks of which some hold text.
fn texts(content: Raw) -> Vec<String> {
    if let Some(text) = json::string(content) {
        return vec![text];
    }
    blocks(content)
        .iter()
        .filter(|b| json::cow(b.kind).as_deref() == Some("text"))
        .filter_map(|b| json::string(b.text))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    const SESSION: &str = r#"{"type":"user","cwd":"/work/shop","sessionId":"s1","timestamp":"2030-01-02T10:00:00.000Z","isSidechain":false,"message":{"role":"user","content":"Why is the cart empty?"}}
{"type":"assistant","cwd":"/work/shop","timestamp":"2030-01-02T10:00:05.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"secret plan"},{"type":"text","text":"The cookie expired."},{"type":"tool_use","name":"Bash","input":{"command":"ls carts"}}]}}
{"type":"user","cwd":"/work/shop","message":{"role":"user","content":[{"type":"tool_result","content":[{"type":"text","text":"cart.json"}]}]}}
{"type":"user","cwd":"/work/shop/web","isMeta":true,"message":{"role":"user","content":"Skill instructions"}}
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>be brief</system-reminder>"},{"type":"text","text":"Then renew it"}]}}
{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"also check the badge"}}
{"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"task done"}}
{"type":"user","origin":{"kind":"task-notification"},"message":{"role":"user","content":"task done"}}
{"type":"user","isCompactSummary":true,"message":{"role":"user","content":"summary of before"}}
{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"from a helper"}]}}
{"type":"ai-title","aiTitle":"Empty cart"}
{"type":"file-history-snapshot","snapshot":{}}
"#;

    #[test]
    fn keeps_what_people_and_the_agent_said() {
        let (all, warnings) = read_files(&Claude, &[("projects/-work/s1.jsonl", SESSION.as_bytes())], &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        let c = &all[0];
        assert_eq!((c.id.as_str(), c.title.as_deref(), c.subagent), ("s1", Some("Empty cart"), false));
        assert_eq!(c.folders, ["/work/shop", "/work/shop/web"]);
        assert_eq!(
            visible(c),
            [
                "User: Why is the cart empty?",
                "Assistant: The cookie expired.",
                "User: Then renew it",
                "User: also check the badge",
                "Assistant: from a helper"
            ]
        );
        assert_eq!(c.messages.iter().map(|m| m.sidechain).collect::<Vec<_>>(), [false, false, false, false, true]);
        assert_eq!(c.messages[0].key, "1");
        assert_eq!(c.messages[0].time, crate::time::parse("2030-01-02T10:00:00Z"));
    }

    #[test]
    fn hidden_text_comes_only_when_asked() {
        let ask = Ask { hidden: true, ..Ask::default() };
        let (all, _) = read_files(&Claude, &[("projects/-work/s1.jsonl", SESSION.as_bytes())], &ask);
        let hidden: Vec<_> = all[0].messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect();
        assert_eq!(
            hidden,
            [
                "secret plan",
                "{\"command\":\"ls carts\"}",
                "cart.json",
                "Skill instructions",
                "<system-reminder>be brief</system-reminder>",
                "task done",
                "task done",
                "summary of before"
            ]
        );
    }

    #[test]
    fn subagent_files_know_their_parent() {
        let files: [(&str, &[u8]); 2] = [
            (
                "projects/p/s1/subagents/agent-a1.jsonl",
                br#"{"type":"user","sessionId":"s1","isSidechain":true,"message":{"content":"look at it"}}"#,
            ),
            ("projects/p/s1/subagents/workflows/w/journal.jsonl", br#"{"type":"started"}"#),
        ];
        assert!(read_files(&Claude, &files, &Ask::default()).0.is_empty());
        let (all, _) = read_files(&Claude, &files, &Ask { subagents: true, ..Ask::default() });
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].subagent, all[0].parent.as_deref()), (true, Some("claude:s1")));
        assert!(!all[0].messages[0].sidechain);
    }

    #[test]
    fn a_headless_run_counts_as_a_subagent() {
        for (entry, want) in [("cli", false), ("sdk-ts", false), ("sdk-cli", true)] {
            let line = format!(r#"{{"type":"user","entrypoint":"{entry}","message":{{"content":"x"}}}}"#);
            let (all, _) = read_files(&Claude, &[("projects/p/s.jsonl", line.as_bytes())], &Ask::default());
            assert_eq!(all[0].subagent, want, "{entry}");
        }
    }

    #[test]
    fn a_session_continued_once_by_a_script_is_still_yours() {
        let text =
            ["cli", "sdk-cli"].map(|e| format!(r#"{{"type":"user","entrypoint":"{e}","message":{{"content":"x"}}}}"#));
        let (all, _) = read_files(&Claude, &[("projects/p/s.jsonl", text.join("\n").as_bytes())], &Ask::default());
        assert!(!all[0].subagent);
    }

    #[test]
    fn what_you_tell_a_tool_is_yours() {
        let text = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"The user doesn't want to proceed with this tool use. To tell you how to proceed, the user said:\nuse the blue one"}]}}
{"type":"user","toolUseResult":{"questions":[],"answers":{"Which bed?":"The sunny one"}},"message":{"content":[{"type":"tool_result","content":"Your questions have been answered: ..."}]}}
{"type":"user","message":{"content":[{"type":"tool_result","content":"a file says: the user said:\nno"}]}}"#;
        let (all, _) = read_files(&Claude, &[("projects/p/s.jsonl", text.as_bytes())], &Ask::default());
        assert_eq!(visible(&all[0]), ["User: use the blue one", "User: The sunny one"]);
    }

    #[test]
    fn bad_lines_are_counted_and_the_rest_is_read() {
        let text =
            "not json\n{\"type\":7}\n{\"type\":\"user\",\"message\":{\"content\":\"good\"}}\n{\"type\":\"user\",\"mess";
        let (all, warnings) = read_files(&Claude, &[("projects/p/s.jsonl", text.as_bytes())], &Ask::default());
        assert_eq!(visible(&all[0]), ["User: good"]);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings.iter().any(|w| w.starts_with("1 last lines")) && warnings.iter().any(|w| w.starts_with("2 lines"))
        );
    }

    #[test]
    fn damage_is_survived() {
        survives_damage(&Claude, "projects/p/s1.jsonl", SESSION.as_bytes());
    }
}
