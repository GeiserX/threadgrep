//! Writes conversations as the store files of Claude Code, Codex and T3 Code.

use crate::filler::{Filler, noise};
use crate::prng::Prng;
use crate::topics::{Thread, Topic};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 2026-01-05T08:00:00Z. No file depends on the real time.
const START: i64 = 1_767_600_000_000;
const SPREAD: i64 = 300 * threadgrep::time::DAY_MS;

pub struct Corpus {
    /// The home folder that holds the stores.
    pub home: PathBuf,
    pub conversations: usize,
    /// The topics in this corpus by their place in the suite, each with the
    /// reference that a search must return.
    pub targets: Vec<(usize, String)>,
}

#[derive(Clone, Copy)]
enum Store {
    Claude,
    Codex,
    T3Code,
}

const STORES: [Store; 3] = [Store::Claude, Store::Codex, Store::T3Code];

/// The topics that fit. Topics and siblings take at most two thirds of the
/// corpus. They are taken in pairs of neighbours, one from each split.
fn chosen(topics: usize, size: usize) -> Vec<usize> {
    let pairs = topics / 2;
    let take = pairs.min(size / 6);
    (0..pairs).filter(|p| p * take / pairs != (p + 1) * take / pairs).flat_map(|p| [2 * p, 2 * p + 1]).collect()
}

/// Writes `size` conversations below `home`. The same seed writes the same bytes.
pub fn write(home: &Path, topics: &[Topic], size: usize, seed: u64) -> Result<Corpus, String> {
    if size < 6 {
        return Err("--size: the smallest corpus has 6 conversations".into());
    }
    let filler = Filler::load()?;
    let mut rng = Prng::new(seed);
    // Each conversation with its topic, when a query looks for it.
    let mut threads: Vec<(Thread, Store, Option<usize>)> = Vec::with_capacity(size);
    for i in chosen(topics.len(), size) {
        let topic = &topics[i];
        let main = Thread { title: topic.title.clone(), messages: topic.messages.clone() };
        threads.push((main, STORES[i % 3], Some(i)));
        threads.push((topic.sibling.clone(), STORES[(i + 1) % 3], None));
    }
    while threads.len() < size {
        threads.push((filler.thread(&mut rng), STORES[threads.len() % 3], None));
    }
    rng.shuffle(&mut threads);
    let fault = |e: rusqlite::Error| format!("the T3 Code database: {e}");
    let db = t3_open(home)?;
    db.execute_batch("begin").map_err(fault)?;
    let mut targets = Vec::new();
    for (at, (thread, store, topic)) in threads.iter().enumerate() {
        let id = rng.uuid();
        let start = START + SPREAD / size as i64 * at as i64;
        let folder = format!("/work/project-{}", rng.below(40));
        let written = match store {
            Store::Claude => claude(home, thread, &id, start, &folder, &mut rng),
            Store::Codex => codex(home, thread, &id, start, &folder, &mut rng),
            Store::T3Code => t3code(&db, thread, &id, start, &folder, &mut rng).map_err(fault),
        };
        written?;
        if let Some(topic) = topic {
            let source = match store {
                Store::Claude => "claude",
                Store::Codex => "codex",
                Store::T3Code => "t3code",
            };
            targets.push((*topic, format!("{source}:{id}")));
        }
    }
    db.execute_batch("commit").map_err(fault)?;
    targets.sort();
    Ok(Corpus { home: home.to_owned(), conversations: size, targets })
}

fn save(path: &Path, lines: &[Value]) -> Result<(), String> {
    let run = || {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        for line in lines {
            writeln!(file, "{line}")?;
        }
        file.flush()
    };
    run().map_err(|e: std::io::Error| format!("{}: {e}", path.display()))
}

fn iso(ms: i64) -> String {
    threadgrep::time::iso(ms)
}

fn claude(home: &Path, thread: &Thread, id: &str, start: i64, folder: &str, rng: &mut Prng) -> Result<(), String> {
    let project = home.join(".claude/projects").join(folder.replace('/', "-"));
    let mut lines = Vec::new();
    let mut now = start;
    let mut add = |kind: &str, content: Value, meta: bool| {
        now += 20_000;
        lines.push(json!({
            "type": kind, "cwd": folder, "sessionId": id, "timestamp": iso(now), "isSidechain": false, "isMeta": meta,
            "entrypoint": "cli", "version": "2.1.0", "message": {"role": kind, "content": content},
        }));
    };
    add("user", json!("Base folder for this skill. Follow the project rules and answer in short sentences."), true);
    for (i, text) in thread.messages.iter().enumerate() {
        if i % 2 == 0 {
            let reminder =
                "<system-reminder>The user opened a file in the editor. This may not be related.</system-reminder>";
            add("user", json!([{"type": "text", "text": reminder}, {"type": "text", "text": text}]), false);
            continue;
        }
        let call = format!("toolu_{:016x}", rng.number());
        add(
            "assistant",
            json!([{"type": "thinking", "thinking": noise(rng, text), "signature": "c2lnbmF0dXJl"}]),
            false,
        );
        let input = json!({"command": "rg -n config src", "description": "Search the code"});
        add("assistant", json!([{"type": "tool_use", "id": call, "name": "Bash", "input": input}]), false);
        add("user", json!([{"type": "tool_result", "tool_use_id": call, "content": noise(rng, text)}]), false);
        add("assistant", json!([{"type": "text", "text": text}]), false);
    }
    lines.push(json!({"type": "file-history-snapshot", "snapshot": {}}));
    lines.push(json!({"type": "ai-title", "aiTitle": thread.title, "sessionId": id}));
    if rng.once_in(8) {
        // The subagent repeats the question, as real ones do.
        let task = format!("Search the code for this and report back: {}", thread.messages[0]);
        let agent = [
            json!({"type": "user", "cwd": folder, "sessionId": id, "timestamp": iso(start + 30_000), "isSidechain": true,
                "message": {"role": "user", "content": task}}),
            json!({"type": "assistant", "cwd": folder, "sessionId": id, "timestamp": iso(start + 60_000), "isSidechain": true,
                "message": {"role": "assistant", "content": [{"type": "text", "text": noise(rng, &task)}]}}),
        ];
        save(&project.join(id).join(format!("subagents/agent-{:08x}.jsonl", rng.number() >> 32)), &agent)?;
    }
    save(&project.join(format!("{id}.jsonl")), &lines)
}

fn codex(home: &Path, thread: &Thread, id: &str, start: i64, folder: &str, rng: &mut Prng) -> Result<(), String> {
    let mut lines = Vec::new();
    let mut now = start;
    let mut add = |kind: &str, payload: Value| {
        now += 15_000;
        lines.push(json!({"timestamp": iso(now), "type": kind, "payload": payload}));
    };
    add(
        "session_meta",
        json!({"id": id, "cwd": folder, "source": "cli", "thread_source": "user", "cli_version": "0.170.0",
            "base_instructions": {"text": "You are a coding agent. Be careful with files."}}),
    );
    let part = |kind: &str, text: &str| json!([{"type": kind, "text": text}]);
    let rules = format!(
        "# AGENTS.md instructions for {folder}\n\n<INSTRUCTIONS>\nRun the tests before you finish.\n</INSTRUCTIONS>"
    );
    add(
        "response_item",
        json!({"type": "message", "role": "developer", "content": part("input_text", "<permissions instructions>ask first")}),
    );
    add("response_item", json!({"type": "message", "role": "user", "content": part("input_text", &rules)}));
    add("turn_context", json!({"cwd": folder, "model": "example"}));
    for (i, text) in thread.messages.iter().enumerate() {
        if i % 2 == 0 {
            add("response_item", json!({"type": "message", "role": "user", "content": part("input_text", text)}));
            add("event_msg", json!({"type": "user_message", "message": text}));
            continue;
        }
        let call = format!("call_{:016x}", rng.number());
        add(
            "response_item",
            json!({"type": "reasoning", "summary": part("summary_text", "Looking at the code"), "encrypted_content": "Zm9v"}),
        );
        add(
            "response_item",
            json!({"type": "function_call", "name": "shell", "call_id": call, "arguments": "{\"command\":[\"rg\",\"config\"]}"}),
        );
        add("response_item", json!({"type": "function_call_output", "call_id": call, "output": noise(rng, text)}));
        add("response_item", json!({"type": "message", "role": "assistant", "content": part("output_text", text)}));
        add("event_msg", json!({"type": "agent_message", "message": text}));
    }
    // Codex sessions often have no name, so only some get one.
    if rng.once_in(2) {
        add("event_msg", json!({"type": "thread_name_updated", "thread_name": thread.title}));
    }
    let day = iso(start);
    let stamp = day.get(..19).unwrap_or(&day).replace(':', "-");
    let date = day.get(..10).unwrap_or(&day).replace('-', "/");
    save(&home.join(format!(".codex/sessions/{date}/rollout-{stamp}-{id}.jsonl")), &lines)
}

fn t3_open(home: &Path) -> Result<Connection, String> {
    let folder = home.join(".t3/userdata");
    let fault = |e: &dyn std::fmt::Display| format!("{}: {e}", folder.display());
    std::fs::create_dir_all(&folder).map_err(|e| fault(&e))?;
    std::fs::write(folder.join("environment-id"), "00000000-0000-4000-8000-000000000000\n").map_err(|e| fault(&e))?;
    let db = Connection::open(folder.join("statev2.sqlite")).map_err(|e| fault(&e))?;
    db.execute_batch(
        "create table projection_projects(project_id text primary key, workspace_root text);
         create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text,
            archived_at text, deleted_at text, payload_json text);
         create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text,
            created_at text, payload_json text);
         create index messages_by_thread on orchestration_v2_projection_messages(thread_id, created_at);",
    )
    .map_err(|e| fault(&e))?;
    Ok(db)
}

fn t3code(
    db: &Connection,
    thread: &Thread,
    id: &str,
    start: i64,
    folder: &str,
    rng: &mut Prng,
) -> rusqlite::Result<()> {
    db.prepare_cached("insert or ignore into projection_projects values(?1, ?2)")?.execute([folder, folder])?;
    let mut threads =
        db.prepare_cached("insert into orchestration_v2_projection_threads values(?1, ?2, ?3, ?4, null, ?5)")?;
    let archived = rng.once_in(3).then(|| iso(start + threadgrep::time::DAY_MS));
    threads.execute(params![id, folder, thread.title, archived, json!({"lineage": {}}).to_string()])?;
    let mut messages =
        db.prepare_cached("insert into orchestration_v2_projection_messages values(?1, ?2, ?3, ?4, ?5)")?;
    let mut now = start;
    let mut add = |thread: &str, role: &str, by: &str, text: &str, rng: &mut Prng| {
        now += 25_000;
        let payload = json!({"createdBy": by, "text": text, "attachments": []}).to_string();
        messages.execute(params![rng.uuid(), thread, role, iso(now), payload])
    };
    for (i, text) in thread.messages.iter().enumerate() {
        if i % 2 == 0 {
            add(id, "user", "user", text, rng)?
        } else {
            add(id, "assistant", "agent", text, rng)?
        };
    }
    if rng.once_in(8) {
        let child = rng.uuid();
        let lineage = json!({"lineage": {"relationshipToParent": "subagent", "parentThreadId": id}}).to_string();
        threads.execute(params![child, folder, "Search the code", None::<String>, lineage])?;
        let task = format!("Search the code for this and report back: {}", thread.messages[0]);
        add(&child, "user", "agent", &task, rng)?;
        add(&child, "assistant", "agent", &noise(rng, &task), rng)?;
    }
    Ok(())
}
