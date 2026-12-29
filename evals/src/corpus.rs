//! Writes conversations as the store files of Claude Code, Codex and T3 Code.

use crate::filler::{Filler, noise};
use crate::prng::Prng;
use crate::topics::{SCENARIO_CLASSES, Scenario, Thread, ToolCall, Topic};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// 2026-01-05T08:00:00Z. No file depends on the real time.
pub const START: i64 = 1_767_600_000_000;
const SPREAD: i64 = 300 * threadgrep::time::DAY_MS;

/// Named project folders shared by `context` scenarios and a portion of distractors.
pub const PROJECT_POOL: [&str; 5] = ["billing-api", "mobile-app", "infra-ops", "search-core", "payments-web"];

pub fn day_ms(day: i64) -> i64 {
    START + day * threadgrep::time::DAY_MS
}

pub struct Corpus {
    /// The home folder that holds the stores.
    pub home: PathBuf,
    pub conversations: usize,
    /// The topics in this corpus by their place in the suite, each with the
    /// reference that a search must return.
    pub targets: Vec<(usize, String)>,
    /// The standalone scenarios in this corpus by their place in `suite.scenarios`.
    pub scenario_targets: Vec<(usize, String)>,
}

#[derive(Clone, Copy)]
enum Store {
    Claude,
    Codex,
    T3Code,
}

const STORES: [Store; 3] = [Store::Claude, Store::Codex, Store::T3Code];

struct Entry {
    thread: Thread,
    store: Store,
    topic: Option<usize>,
    scenario: Option<usize>,
    folder: Option<String>,
    day: Option<i64>,
    tool_calls: Vec<ToolCall>,
    subagent: Option<Thread>,
    forked_from_scenario: Option<usize>,
}

/// The topics that fit. Topics and siblings take at most two thirds of the
/// corpus. They are taken in pairs of neighbours, one from each split.
fn chosen(topics: usize, size: usize) -> Vec<usize> {
    let pairs = topics / 2;
    let take = pairs.min(size / 6);
    (0..pairs).filter(|p| p * take / pairs != (p + 1) * take / pairs).flat_map(|p| [2 * p, 2 * p + 1]).collect()
}

/// The scenarios that fit in the remaining budget, balanced by tune/held-out pairs.
fn chosen_scenarios(scenarios: &[Scenario], budget: usize) -> Vec<usize> {
    let mut by_class: Vec<Vec<usize>> = SCENARIO_CLASSES
        .iter()
        .map(|c| scenarios.iter().enumerate().filter(|(_, s)| s.class == *c).map(|(i, _)| i).collect())
        .collect();
    by_class.retain(|v| v.len() >= 2);
    if by_class.is_empty() {
        return vec![];
    }
    let total_cost: usize = scenarios.iter().map(|s| 1 + s.decoys.len()).sum();
    if total_cost <= budget {
        return (0..scenarios.len()).collect();
    }
    let mut out = Vec::new();
    let mut used = 0;
    let max_pairs = by_class.iter().map(|v| v.len() / 2).max().unwrap_or(0);
    for pair in 0..max_pairs {
        for group in &by_class {
            let a = 2 * pair;
            let b = a + 1;
            if b >= group.len() {
                continue;
            }
            let cost = 2 + scenarios[group[a]].decoys.len() + scenarios[group[b]].decoys.len();
            if used + cost <= budget {
                out.push(group[a]);
                out.push(group[b]);
                used += cost;
            }
        }
    }
    out.sort_unstable();
    out
}

/// Tune and held-out scenarios take turns, so a pair of them shares a tool. Each split
/// then has both tools.
fn scenario_store(s: &Scenario, index: usize) -> Store {
    let is_claude = (index / 2).is_multiple_of(2);
    if !s.tool_calls.is_empty() {
        if is_claude { Store::Claude } else { Store::Codex }
    } else if s.subagent.is_some() {
        if is_claude { Store::Claude } else { Store::T3Code }
    } else {
        STORES[index % 3]
    }
}

/// Writes `size` conversations below `home`. The same seed writes the same bytes.
pub fn write(home: &Path, topics: &[Topic], scenarios: &[Scenario], size: usize, seed: u64) -> Result<Corpus, String> {
    if size < 6 {
        return Err("--size: the smallest corpus has 6 conversations".into());
    }
    let filler = Filler::load()?;
    let mut rng = Prng::new(seed);
    let mut entries: Vec<Entry> = Vec::with_capacity(size);
    for i in chosen(topics.len(), size) {
        let topic = &topics[i];
        let main = Thread { title: topic.title.clone(), messages: topic.messages.clone() };
        entries.push(Entry {
            thread: main,
            store: STORES[i % 3],
            topic: Some(i),
            scenario: None,
            folder: None,
            day: None,
            tool_calls: vec![],
            subagent: None,
            forked_from_scenario: None,
        });
        entries.push(Entry {
            thread: topic.sibling.clone(),
            store: STORES[(i + 1) % 3],
            topic: None,
            scenario: None,
            folder: None,
            day: None,
            tool_calls: vec![],
            subagent: None,
            forked_from_scenario: None,
        });
    }
    // Leave at least a quarter of the corpus for random distractors.
    let scenario_budget = size.saturating_sub(entries.len()).saturating_sub(size / 4);
    for idx in chosen_scenarios(scenarios, scenario_budget) {
        let s = &scenarios[idx];
        let store = scenario_store(s, idx);
        let mut messages = Vec::new();
        if s.pad_before > 0 {
            messages.extend(filler.turns(&mut rng, s.pad_before).messages);
        }
        messages.extend(s.messages.iter().cloned());
        if s.pad_after > 0 {
            messages.extend(filler.turns(&mut rng, s.pad_after).messages);
        }
        entries.push(Entry {
            thread: Thread { title: s.title.clone(), messages },
            store,
            topic: None,
            scenario: Some(idx),
            folder: s.folder.clone(),
            day: s.day,
            tool_calls: s.tool_calls.clone(),
            subagent: s.subagent.clone(),
            forked_from_scenario: None,
        });
        for (d_idx, decoy) in s.decoys.iter().enumerate() {
            let decoy_store = if decoy.forked { store } else { STORES[(idx + d_idx + 1) % 3] };
            entries.push(Entry {
                thread: Thread { title: decoy.title.clone(), messages: decoy.messages.clone() },
                store: decoy_store,
                topic: None,
                scenario: None,
                folder: s.folder.clone(),
                day: decoy.day.or(s.day),
                tool_calls: vec![],
                subagent: None,
                forked_from_scenario: decoy.forked.then_some(idx),
            });
        }
    }
    while entries.len() < size {
        entries.push(Entry {
            thread: filler.thread(&mut rng),
            store: STORES[entries.len() % 3],
            topic: None,
            scenario: None,
            folder: None,
            day: None,
            tool_calls: vec![],
            subagent: None,
            forked_from_scenario: None,
        });
    }
    rng.shuffle(&mut entries);
    let ids: Vec<String> = (0..entries.len()).map(|_| rng.uuid()).collect();
    let scenario_ids: HashMap<usize, String> =
        entries.iter().zip(&ids).filter_map(|(e, id)| e.scenario.map(|s| (s, id.clone()))).collect();
    let fault = |e: rusqlite::Error| format!("the T3 Code database: {e}");
    let db = t3_open(home)?;
    db.execute_batch("begin").map_err(fault)?;
    let mut targets = Vec::new();
    let mut scenario_targets = Vec::new();
    for (at, (entry, id)) in entries.iter().zip(&ids).enumerate() {
        let start = entry.day.map_or_else(|| START + SPREAD / size as i64 * at as i64, day_ms);
        let folder = match &entry.folder {
            Some(name) => format!("/work/{name}"),
            None if rng.once_in(4) => format!("/work/{}", PROJECT_POOL[rng.below(PROJECT_POOL.len())]),
            None => format!("/work/project-{}", rng.below(40)),
        };
        let forked_from = entry.forked_from_scenario.and_then(|s| scenario_ids.get(&s)).map(String::as_str);
        let written = match entry.store {
            Store::Claude => claude(home, entry, id, start, &folder, forked_from, &mut rng),
            Store::Codex => codex(home, entry, id, start, &folder, forked_from, &mut rng),
            Store::T3Code => t3code(&db, entry, id, start, &folder, &mut rng).map_err(fault),
        };
        written?;
        let source = match entry.store {
            Store::Claude => "claude",
            Store::Codex => "codex",
            Store::T3Code => "t3code",
        };
        if let Some(topic) = entry.topic {
            targets.push((topic, format!("{source}:{id}")));
        }
        if let Some(scenario) = entry.scenario {
            scenario_targets.push((scenario, format!("{source}:{id}")));
        }
    }
    db.execute_batch("commit").map_err(fault)?;
    targets.sort();
    scenario_targets.sort();
    Ok(Corpus { home: home.to_owned(), conversations: entries.len(), targets, scenario_targets })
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

fn claude(
    home: &Path,
    entry: &Entry,
    id: &str,
    start: i64,
    folder: &str,
    forked_from: Option<&str>,
    rng: &mut Prng,
) -> Result<(), String> {
    let thread = &entry.thread;
    let project = home.join(".claude/projects").join(folder.replace('/', "-"));
    let mut lines = Vec::new();
    let mut now = start;
    let mut add = |kind: &str, content: Value, meta: bool| {
        now += 20_000;
        let mut rec = json!({
            "type": kind, "cwd": folder, "sessionId": id, "timestamp": iso(now), "isSidechain": false, "isMeta": meta,
            "entrypoint": "cli", "version": "2.1.0", "message": {"role": kind, "content": content},
        });
        if let Some(parent) = forked_from {
            rec["forkedFrom"] = json!({"sessionId": parent});
        }
        lines.push(rec);
    };
    add("user", json!("Base folder for this skill. Follow the project rules and answer in short sentences."), true);
    let mut tc_iter = entry.tool_calls.iter();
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
        if let Some(tc) = tc_iter.next() {
            let mut input = serde_json::Map::new();
            if let Some(cmd) = &tc.command {
                input.insert("command".into(), json!(cmd));
            }
            if let Some(file) = &tc.file {
                input.insert("file_path".into(), json!(file));
            }
            add("assistant", json!([{"type": "tool_use", "id": call, "name": tc.name, "input": input}]), false);
            let output = tc.output.clone().unwrap_or_else(|| noise(rng, text));
            add("user", json!([{"type": "tool_result", "tool_use_id": call, "content": output}]), false);
        } else {
            let input = json!({"command": "rg -n config src", "description": "Search the code"});
            add("assistant", json!([{"type": "tool_use", "id": call, "name": "Bash", "input": input}]), false);
            add("user", json!([{"type": "tool_result", "tool_use_id": call, "content": noise(rng, text)}]), false);
        }
        add("assistant", json!([{"type": "text", "text": text}]), false);
    }
    lines.push(json!({"type": "file-history-snapshot", "snapshot": {}}));
    lines.push(json!({"type": "ai-title", "aiTitle": thread.title, "sessionId": id}));
    if let Some(sub) = &entry.subagent {
        let mut agent = Vec::new();
        let mut t = start + 30_000;
        for (i, text) in sub.messages.iter().enumerate() {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            let content = if i % 2 == 0 { json!(text) } else { json!([{"type": "text", "text": text}]) };
            agent.push(json!({
                "type": role, "cwd": folder, "sessionId": id, "timestamp": iso(t), "isSidechain": true,
                "message": {"role": role, "content": content},
            }));
            t += 20_000;
        }
        save(&project.join(id).join(format!("subagents/agent-{:08x}.jsonl", rng.number() >> 32)), &agent)?;
    } else if rng.once_in(8) {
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

fn codex(
    home: &Path,
    entry: &Entry,
    id: &str,
    start: i64,
    folder: &str,
    forked_from: Option<&str>,
    rng: &mut Prng,
) -> Result<(), String> {
    let thread = &entry.thread;
    let mut lines = Vec::new();
    let mut now = start;
    let mut add = |kind: &str, payload: Value| {
        now += 15_000;
        lines.push(json!({"timestamp": iso(now), "type": kind, "payload": payload}));
    };
    let mut meta = json!({
        "id": id, "cwd": folder, "source": "cli", "thread_source": "user", "cli_version": "0.170.0",
        "base_instructions": {"text": "You are a coding agent. Be careful with files."}
    });
    if let Some(parent) = forked_from {
        meta["forked_from_id"] = json!(parent);
    }
    add("session_meta", meta);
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
    let mut tc_iter = entry.tool_calls.iter();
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
        if let Some(tc) = tc_iter.next() {
            let args = json!({
                "command": tc.command.as_deref().unwrap_or(""),
                "file_path": tc.file.as_deref().unwrap_or(""),
            })
            .to_string();
            add("response_item", json!({"type": "function_call", "name": tc.name, "call_id": call, "arguments": args}));
            let output = tc.output.clone().unwrap_or_else(|| noise(rng, text));
            add("response_item", json!({"type": "function_call_output", "call_id": call, "output": output}));
        } else {
            add(
                "response_item",
                json!({"type": "function_call", "name": "shell", "call_id": call, "arguments": "{\"command\":[\"rg\",\"config\"]}"}),
            );
            add("response_item", json!({"type": "function_call_output", "call_id": call, "output": noise(rng, text)}));
        }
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
         create table orchestration_v2_projection_provider_threads(thread_id text, driver text, payload_json text);
         create index messages_by_thread on orchestration_v2_projection_messages(thread_id, created_at);",
    )
    .map_err(|e| fault(&e))?;
    Ok(db)
}

fn t3code(db: &Connection, entry: &Entry, id: &str, start: i64, folder: &str, rng: &mut Prng) -> rusqlite::Result<()> {
    let thread = &entry.thread;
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
    if let Some(sub) = &entry.subagent {
        let child = rng.uuid();
        let lineage = json!({"lineage": {"relationshipToParent": "subagent", "parentThreadId": id}}).to_string();
        threads.execute(params![child, folder, sub.title, None::<String>, lineage])?;
        for (i, text) in sub.messages.iter().enumerate() {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            add(&child, role, "agent", text, rng)?;
        }
    } else if rng.once_in(8) {
        let child = rng.uuid();
        let lineage = json!({"lineage": {"relationshipToParent": "subagent", "parentThreadId": id}}).to_string();
        threads.execute(params![child, folder, "Search the code", None::<String>, lineage])?;
        let task = format!("Search the code for this and report back: {}", thread.messages[0]);
        add(&child, "user", "agent", &task, rng)?;
        add(&child, "assistant", "agent", &noise(rng, &task), rng)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::topics::Split;

    #[test]
    fn each_split_has_every_tool_of_a_class() {
        let suite = crate::topics::load().unwrap();
        for class in ["tool_text", "subagent"] {
            for split in [Split::Tune, Split::HeldOut] {
                let all = suite.scenarios.iter().enumerate().filter(|(_, s)| s.class == class && s.split == split);
                let (claude, other): (Vec<_>, Vec<_>) =
                    all.partition(|(i, s)| matches!(scenario_store(s, *i), Store::Claude));
                assert!(claude.len().abs_diff(other.len()) <= 1, "{class}: {} and {}", claude.len(), other.len());
            }
        }
    }
}
