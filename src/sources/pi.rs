//! Pi: one JSONL file per session. Its lines form a tree, because going back
//! to an earlier message starts a branch in the same file. All branches are
//! read, in the order in which they were written.
//!
//! Source: <https://github.com/earendil-works/pi>, in `packages/coding-agent`:
//! `docs/session-format.md`, `src/core/session-manager.ts` (records, versions 1
//! to 3, file names), `src/core/messages.ts` (roles), `src/config.ts` and
//! `src/main.ts` (folders), `src/migrations.ts` (files that version 0.30.0 put
//! into the wrong folder), `src/core/agent-session.ts` and
//! `src/cli/file-processor.ts` (what is put into a user's message).

use super::{Adapter, Ask, Named, Unit, folder_in, records, settings, stem};
use crate::context::{Ctx, Env};
use crate::injected;
use crate::json::{self, Raw};
use crate::lines::{self, Guard, Line, Lines};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};

pub struct Pi;

const ID: &str = "pi";
/// The newest version of the file format that this adapter knows.
const VERSION: f64 = 3.0;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    version: Raw<'a>,
    #[serde(borrow)]
    id: Raw<'a>,
    #[serde(borrow)]
    timestamp: Raw<'a>,
    #[serde(borrow)]
    cwd: Raw<'a>,
    #[serde(borrow)]
    parent_session: Raw<'a>,
    /// The name of `parentSession` before the files had a version.
    #[serde(borrow)]
    branched_from: Raw<'a>,
    #[serde(borrow)]
    message: Raw<'a>,
    #[serde(borrow)]
    name: Raw<'a>,
    #[serde(borrow)]
    summary: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
}

#[derive(Deserialize)]
struct Body<'a> {
    #[serde(borrow)]
    role: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    timestamp: Raw<'a>,
    #[serde(borrow)]
    sections: Raw<'a>,
    #[serde(borrow)]
    command: Raw<'a>,
    #[serde(borrow)]
    output: Raw<'a>,
    #[serde(borrow)]
    summary: Raw<'a>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    thinking: Raw<'a>,
    #[serde(borrow)]
    arguments: Raw<'a>,
}

/// `2030-01-02T10-00-00-000Z_<id>`: what follows the time. `None` for a file
/// that got its name from the user (`--session <path>`).
fn id_in(name: &str) -> Option<&str> {
    let (time, id) = name.split_once('_')?;
    let dated = time.ends_with('Z') && time.get(..10).is_some_and(|day| crate::time::parse(day).is_some());
    (dated && !id.is_empty()).then_some(id)
}

/// The folders that can have a settings file.
fn agents(env: &Env) -> Vec<PathBuf> {
    [Some(env.home.join(".pi/agent")), env.var("PI_CODING_AGENT_DIR").map(|p| env.expand(p))]
        .into_iter()
        .flatten()
        .collect()
}

/// Other places for sessions, from each copy of the settings of the tool.
fn configured_folders(env: &Env) -> Vec<(PathBuf, Result<Option<PathBuf>, String>)> {
    let all = agents(env).into_iter().flat_map(|agent| settings(&agent.join("settings.json")));
    all.map(|(path, value)| {
        let folder = value.and_then(|v| folder_in(&v, &["sessionDir"]));
        // A relative path means another folder in each project.
        (path, folder.map(|f| f.map(|f| env.expand(&f)).filter(|p| p.is_absolute())))
    })
    .collect()
}

impl Adapter for Pi {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Pi"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = agents(env);
        roots.extend(configured_folders(env).into_iter().filter_map(|(_, folder)| folder.ok()?));
        roots.extend(env.var("PI_CODING_AGENT_SESSION_DIR").map(|p| env.expand(p)));
        roots
    }

    fn lost_settings(&self, env: &Env) -> Vec<(PathBuf, String)> {
        configured_folders(env).into_iter().filter_map(|(path, folder)| Some((path, folder.err()?))).collect()
    }

    fn files(&self) -> Vec<String> {
        // The files lie directly in a session folder that the user chose, and
        // version 0.30.0 left them directly in the agent folder.
        ["sessions/**/*.jsonl", "--*--/*.jsonl", "*.jsonl"].map(String::from).to_vec()
    }

    fn packs(&self) -> bool {
        true
    }

    fn resume(&self) -> Option<&str> {
        Some("pi --session {id}")
    }

    fn root_variable(&self) -> Option<&str> {
        Some("PI_CODING_AGENT_DIR")
    }

    /// A copy can have another id inside, and then a file that cannot be read has no known id.
    fn named(&self, unit: &Unit) -> Option<Named> {
        let name = stem(&unit.path);
        Some(Named::Whole(id_in(&name).unwrap_or(&name).to_owned()))
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        // A copy can keep the old name with a new id inside. A pack goes by its name. The
        // first line has the id. When a short look does not find it, nobody knows.
        const HEAD: u64 = 1 << 20;
        let may_be_inside = || {
            let Ok(file) = lines::open(&unit.path, Guard { deadline: None, max_unpacked: HEAD }) else { return false };
            let mut lines = Lines::new(Box::new(file.take(HEAD)), HEAD as usize);
            let Ok(Some(Line::Text { bytes, .. })) = lines.next_line() else { return true };
            json::with_record(bytes, |text| json::string(serde_json::from_str::<Record>(text).ok()?.id))
                .is_none_or(|inside| inside == id)
        };
        id_in(&stem(&unit.path)).is_none_or(|own| own == id || unit.pack.is_none() && may_be_inside())
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let name = stem(&unit.path);
        let mut c = Conversation::new(ID, id_in(&name).unwrap_or(&name));
        let mut origin = None;
        let (mut header, mut newer) = (false, false);
        records(ID, unit, ctx, |number, line| {
            let r: Record = serde_json::from_str(line).ok()?;
            let kind = json::cow(r.kind)?;
            let when = json::time(r.timestamp);
            let mut hidden = |texts: Vec<String>| {
                if ask.hidden {
                    push_hidden(&mut c.messages, number, when, Role::System, texts);
                }
            };
            match &*kind {
                "session" => {
                    if !header {
                        header = true;
                        if let Some(id) = json::string(r.id).filter(|id| !id.is_empty()) {
                            c.id = id;
                        }
                        origin = json::string(r.parent_session).or_else(|| json::string(r.branched_from));
                        c.parent = origin.as_deref().and_then(parent);
                        newer = r.version.and_then(|v| v.get().parse::<f64>().ok()).is_some_and(|v| v > VERSION);
                    }
                    if let Some(cwd) = json::cow(r.cwd) {
                        c.add_folder(&cwd);
                    }
                }
                "message" => {
                    let body = r.message.and_then(|m| serde_json::from_str::<Body>(m.get()).ok())?;
                    message(&body, number, when.or_else(|| json::time(body.timestamp)), ask, &mut c.messages);
                }
                // An empty name takes the name away again.
                "session_info" => {
                    ctx.title_at(number);
                    c.retitle(json::string(r.name).filter(|n| !n.trim().is_empty()));
                }
                "compaction" | "branch_summary" => hidden(json::string(r.summary).into_iter().collect()),
                // Written by an extension.
                "custom_message" => hidden(texts(r.content)),
                _ => {}
            }
            Some(())
        });
        if newer {
            let what = "sessions have a newer format than this version knows, so text may be missing";
            ctx.warn(ID, what, Some(&unit.path));
        }
        if !header && ctx.lost().unit {
            // The first line also tells which session started this one.
            ctx.lose_source(ID);
        }
        // The id in a name can differ from the one in the file, and a name that
        // the user chose has none. The whole path then stands for it.
        c.relate(id_in(&name).unwrap_or(&unit.path.to_string_lossy()));
        if let Some(path) = origin.filter(|_| c.parent.is_none()) {
            let real = crate::policy::resolve(Path::new(&path));
            c.relate(real.as_deref().and_then(Path::to_str).unwrap_or(&path));
        }
        // Other programs may keep JSONL files in a folder that the user named.
        if header || !c.messages.is_empty() {
            sink(c);
        } else {
            ctx.leave_empty("it has no session and no message, so it is from another program");
        }
    }
}

/// The other session is recorded as the path of its file.
fn parent(path: &str) -> Option<String> {
    let name = stem(Path::new(path.rsplit(['/', '\\']).next()?));
    id_in(&name).map(|id| format!("{ID}:{id}"))
}

fn push_hidden(out: &mut Vec<Message>, number: u64, when: Option<i64>, role: Role, texts: Vec<String>) {
    let texts = texts.into_iter().filter(|t| !t.trim().is_empty());
    out.extend(texts.map(|t| Message::new(number, when, role, t).hidden()));
}

fn push_output(out: &mut Vec<Message>, number: u64, when: Option<i64>, texts: Vec<String>) {
    let texts = texts.into_iter().filter(|t| !t.trim().is_empty());
    out.extend(texts.map(|t| Message::new(number, when, Role::Tool, t).output()));
}

fn message(body: &Body, number: u64, when: Option<i64>, ask: &Ask, out: &mut Vec<Message>) {
    let Some(role) = json::cow(body.role) else { return };
    match &*role {
        "user" => {
            for text in texts(body.content) {
                let (typed, added) = split(&text);
                if let Some(typed) = typed {
                    out.push(Message::new(number, when, Role::User, typed));
                }
                if ask.hidden {
                    push_hidden(out, number, when, Role::System, added);
                }
            }
        }
        "assistant" => {
            let text = texts(body.content).join("\n");
            if !text.trim().is_empty() {
                out.push(Message::new(number, when, Role::Assistant, text));
            }
            if ask.hidden {
                for block in blocks(body.content) {
                    if let Some(text) = json::string(block.thinking) {
                        push_hidden(out, number, when, Role::Assistant, vec![text]);
                    } else if let Some(input) = block.arguments {
                        push_hidden(out, number, when, Role::Tool, vec![input.get().to_owned()]);
                    }
                }
            }
        }
        // A shell command that the user typed after `!`.
        "bashExecution" => {
            if let Some(command) = json::string(body.command).filter(|t| !t.trim().is_empty()) {
                out.push(Message::new(number, when, Role::User, command));
            }
            if ask.hidden {
                push_output(out, number, when, json::string(body.output).into_iter().collect());
            }
        }
        _ if !ask.hidden => {}
        "toolResult" => push_output(out, number, when, texts(body.content)),
        // `system`, `custom`, `hookMessage` (its name before version 3) and the
        // two kinds of summaries.
        _ => {
            let mut all = texts(body.content);
            all.extend(json::string(body.summary));
            if let Some(serde_json::Value::Object(sections)) = json::value(body.sections) {
                all.extend(sections.into_iter().filter_map(|(_, text)| Some(text.as_str()?.to_owned())));
            }
            push_hidden(out, number, when, Role::System, all);
        }
    }
}

/// Splits a user's message into what was typed and what Pi put around it: the
/// files named on the command line, and the text of a skill that was called.
fn split(text: &str) -> (Option<String>, Vec<String>) {
    const FILE_END: &str = "</file>\n";
    const SKILL_END: &str = "\n</skill>";
    let (mut rest, mut added) = (text, Vec::new());
    while rest.starts_with("<file name=\"") {
        let Some(end) = rest.find(FILE_END).map(|at| at + FILE_END.len()) else { break };
        added.push(rest[..end].to_owned());
        rest = &rest[end..];
    }
    if let Some(after) = rest.strip_prefix("<skill name=\"")
        && let Some((name, _)) = after.split_once('"')
        && let Some(end) = skill_end(rest, SKILL_END)
    {
        added.push(rest[..end].to_owned());
        return (Some(format!("/skill:{name} {}", rest[end..].trim()).trim().to_owned()), added);
    }
    match injected::typed(rest) {
        Some(typed) => {
            added.extend(Some(injected::added(rest)).filter(|t| !t.is_empty()));
            (Some(typed.into_owned()), added)
        }
        None => {
            added.push(rest.to_owned());
            (None, added)
        }
    }
}

/// The skill's own text may mention the closing tag, so the tag counts only
/// where Pi writes it: at the end or before an empty line.
fn skill_end(text: &str, close: &str) -> Option<usize> {
    let mut ends = text.match_indices(close).map(|(at, _)| at + close.len());
    ends.find(|end| text[*end..].is_empty() || text[*end..].starts_with("\n\n"))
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

    const NAME: &str = "sessions/--work-shop--/2030-01-02T10-00-00-000Z_s1.jsonl";
    const SESSION: &str = r#"{"type":"session","version":3,"id":"s1","timestamp":"2030-01-02T10:00:00.000Z","cwd":"/work/shop"}
{"type":"model_change","id":"a0","parentId":null,"timestamp":"2030-01-02T10:00:00.000Z","provider":"p","modelId":"m"}
{"type":"message","id":"a1","parentId":"a0","timestamp":"2030-01-02T10:00:01.000Z","message":{"role":"system","content":"","sections":{"preamble":"You are a helper","cwd":null},"timestamp":1893578401000}}
{"type":"message","id":"a2","parentId":"a1","timestamp":"2030-01-02T10:00:02.000Z","message":{"role":"user","content":[{"type":"text","text":"Why is the cart empty?"},{"type":"image","data":"AAAA","mimeType":"image/png"}],"timestamp":1893578402000}}
{"type":"message","id":"a3","parentId":"a2","timestamp":"2030-01-02T10:00:03.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"look at cookies"},{"type":"text","text":"The cookie expired."},{"type":"toolCall","id":"t1","name":"bash","arguments":{"command":"ls carts"}}],"stopReason":"toolUse"}}
{"type":"message","id":"a4","parentId":"a3","timestamp":"2030-01-02T10:00:04.000Z","message":{"role":"toolResult","toolCallId":"t1","toolName":"bash","content":[{"type":"text","text":"cart.json"}],"isError":false}}
{"type":"message","id":"a5","parentId":"a4","timestamp":"2030-01-02T10:00:05.000Z","message":{"role":"bashExecution","command":"git status","output":"clean","exitCode":0}}
{"type":"custom_message","id":"a6","parentId":"a5","timestamp":"2030-01-02T10:00:06.000Z","customType":"notes","content":"from an extension","display":true}
{"type":"compaction","id":"a7","parentId":"a6","timestamp":"2030-01-02T10:00:07.000Z","summary":"summary of before","firstKeptEntryId":"a2","tokensBefore":9}
{"type":"session_info","id":"a8","parentId":"a7","timestamp":"2030-01-02T10:00:08.000Z","name":"Empty cart"}
{"type":"message","id":"b1","parentId":"a3","timestamp":"2030-01-02T10:00:09.000Z","message":{"role":"user","content":"Renew it instead"}}
{"type":"branch_summary","id":"b2","parentId":"a3","timestamp":"2030-01-02T10:00:10.000Z","fromId":"b1","summary":"summary of a branch"}
{"type":"custom","id":"b3","parentId":"b2","timestamp":"2030-01-02T10:00:11.000Z","customType":"state","data":{"n":1}}
"#;

    fn hidden() -> Ask {
        Ask { hidden: true, ..Ask::default() }
    }

    fn hidden_texts(c: &Conversation) -> Vec<&str> {
        c.messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect()
    }

    #[test]
    fn keeps_what_was_said_in_all_branches() {
        let (all, warnings) = read_files(&Pi, &[(NAME, SESSION.as_bytes())], &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        let c = &all[0];
        assert_eq!((c.id.as_str(), c.title.as_deref(), &c.parent), ("s1", Some("Empty cart"), &None));
        assert_eq!(c.folders, ["/work/shop"]);
        assert_eq!(
            visible(c),
            [
                "User: Why is the cart empty?",
                "Assistant: The cookie expired.",
                "User: git status",
                "User: Renew it instead"
            ]
        );
        assert_eq!(c.messages.len(), 4);
        assert_eq!(c.messages[0].key, "4");
        assert_eq!(c.messages[0].time, crate::time::parse("2030-01-02T10:00:02Z"));
    }

    #[test]
    fn hidden_text_comes_only_when_asked() {
        let (all, _) = read_files(&Pi, &[(NAME, SESSION.as_bytes())], &hidden());
        assert_eq!(
            hidden_texts(&all[0]),
            [
                "You are a helper",
                "look at cookies",
                "{\"command\":\"ls carts\"}",
                "cart.json",
                "clean",
                "from an extension",
                "summary of before",
                "summary of a branch"
            ]
        );
    }

    #[test]
    fn reads_the_first_two_versions() {
        let one = br#"{"type":"session","id":"v1","timestamp":"2025-12-01T10:00:00.000Z","cwd":"/work/garden","provider":"p","modelId":"m","thinkingLevel":"off","branchedFrom":"/home/me/.pi/agent/sessions/--work-garden--/2025-11-30T10-00-00-000Z_v0.jsonl"}
{"type":"message","timestamp":"2025-12-01T10:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"Plan the beds"}],"timestamp":1764583201000}}
{"type":"compaction","timestamp":"2025-12-01T10:00:02.000Z","summary":"beds","firstKeptEntryIndex":1,"tokensBefore":5}
"#;
        let two = br#"{"type":"session","version":2,"id":"v2","timestamp":"2025-12-30T10:00:00.000Z","cwd":"/work/garden"}
{"type":"message","id":"a","parentId":null,"timestamp":"2025-12-30T10:00:01.000Z","message":{"role":"hookMessage","customType":"x","content":"from a hook","display":true}}
{"type":"message","id":"b","parentId":"a","message":{"role":"assistant","content":[{"type":"text","text":"Done"}],"timestamp":1767088801000}}
"#;
        let files: [(&str, &[u8]); 2] = [
            ("sessions/--work-garden--/2025-12-01T10-00-00-000Z_v1.jsonl", one),
            // Version 0.30.0 put its files here.
            ("2025-12-30T10-00-00-000Z_v2.jsonl", two),
        ];
        let (all, warnings) = read_files(&Pi, &files, &hidden());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!((all[0].id.as_str(), all[0].parent.as_deref()), ("v1", Some("pi:v0")));
        assert_eq!(visible(&all[0]), ["User: Plan the beds"]);
        assert_eq!(hidden_texts(&all[0]), ["beds"]);
        assert_eq!(visible(&all[1]), ["Assistant: Done"]);
        assert_eq!(hidden_texts(&all[1]), ["from a hook"]);
        assert_eq!(all[1].messages[1].time, Some(1_767_088_801_000));
    }

    #[test]
    fn what_pi_puts_into_a_message_is_not_typed() {
        let skill = "<skill name=\"plants\" location=\"/s/SKILL.md\">\nReferences are relative to /s.\n\nUse\n</skill> well\n</skill>";
        for (text, typed, added) in [
            (format!("{skill}\n\nfor the roses"), Some("/skill:plants for the roses"), 1),
            (skill.to_owned(), Some("/skill:plants"), 1),
            (
                "<file name=\"/w/a.md\">\nold beds\n</file>\n<file name=\"/w/b.png\"></file>\nPlan it".into(),
                Some("Plan it"),
                2,
            ),
            ("<file name=\"x\"> is what I see".into(), Some("<file name=\"x\"> is what I see"), 0),
            ("<skill name=\"x\"> never closed".into(), Some("<skill name=\"x\"> never closed"), 0),
        ] {
            let (got, parts) = split(&text);
            assert_eq!((got.as_deref(), parts.len()), (typed, added), "{text}");
        }
    }

    #[test]
    fn the_header_names_the_session_and_its_origin() {
        let fork = br#"{"type":"session","version":3,"id":"own-id","cwd":"/w","parentSession":"/x/2030-01-02T10-00-00-000Z_s1.jsonl"}
{"type":"message","message":{"role":"user","content":"hello there"}}
{"type":"session_info","name":"Old name"}
{"type":"session_info","name":""}
"#;
        let (all, _) = read_files(&Pi, &[("mine.jsonl", fork)], &Ask::default());
        assert_eq!((all[0].id.as_str(), all[0].parent.as_deref()), ("own-id", Some("pi:s1")));
        assert_eq!(all[0].title, None);
        assert!(!all[0].subagent);
        let unit = |name: &str| Unit {
            path: name.into(),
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
        assert!(Pi.may_hold(&unit("/r/mine.jsonl"), "own-id"));
        assert!(Pi.may_hold(&unit(NAME), "s1") && !Pi.may_hold(&unit(NAME), "s2"));
    }

    #[test]
    fn a_newer_format_warns_and_other_files_are_left_out() {
        let newer = SESSION.replace("\"version\":3", "\"version\":4");
        let (all, warnings) = read_files(&Pi, &[(NAME, newer.as_bytes())], &Ask::default());
        assert_eq!(all[0].messages.len(), 4);
        assert!(warnings.len() == 1 && warnings[0].contains("newer format"), "{warnings:?}");
        let (all, _) = read_files(&Pi, &[("other.jsonl", br#"{"type":"event","message":"x"}"#)], &Ask::default());
        assert!(all.is_empty());
    }

    #[test]
    fn bad_lines_are_counted_and_the_rest_is_read() {
        let text = format!("{SESSION}{{broken\n[1]\n{{\"type\":\"message\",\"message\":7}}\n{{\"type\":\"mess");
        let (all, warnings) = read_files(&Pi, &[(NAME, text.as_bytes())], &Ask::default());
        assert_eq!(all[0].messages.len(), 4);
        assert_eq!(
            warnings,
            [
                "1 last lines are unfinished, probably still being written",
                "3 lines are not valid records and were skipped"
            ]
        );
        survives_damage(&Pi, NAME, SESSION.as_bytes());
    }

    #[test]
    fn all_places_are_searched() {
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join(".pi/agent");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(agent.join("settings.json"), "\u{feff}{\"sessionDir\":\"~/talks\"}").unwrap();
        let mut env = Env { home: home.path().into(), ..Env::default() };
        assert_eq!(Pi.default_roots(&env), [agent.clone(), home.path().join("talks")]);
        std::fs::write(agent.join("settings.json"), "{\"sessionDir\":\"talks\"}").unwrap();
        env.vars.insert("PI_CODING_AGENT_DIR".into(), "~/other".into());
        env.vars.insert("PI_CODING_AGENT_SESSION_DIR".into(), "/data/pi".into());
        assert_eq!(Pi.default_roots(&env), [agent, home.path().join("other"), "/data/pi".into()]);
    }
}
