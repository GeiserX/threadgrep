//! Small Claude Code stores shared by paired searches and long work sessions.
use serde_json::json;
use std::fs;
use std::path::Path;
use threadgrep::config::Settings;
use threadgrep::context::{Ctx, Env};
use threadgrep::engine::Engine;
use threadgrep::policy::Policy;
use threadgrep::protocol::{SearchAnswer, SearchRequest};
use threadgrep::text;

pub(crate) struct Sample {
    pub id: String,
    pub text: String,
    lines: String,
}

// Use the same adapter for each thread so that a change of source, family
// links or date filters cannot account for a difference between the searches.
pub(crate) fn sample(id: String, title: &str, messages: &[String], fold: bool) -> Sample {
    let mut lines = String::new();
    for (i, message) in messages.iter().enumerate() {
        let role = if i.is_multiple_of(2) { "user" } else { "assistant" };
        let line = json!({"type":role,"cwd":"/work","sessionId":id,"timestamp":"2030-01-01T00:00:00Z",
            "message":{"role":role,"content":message}});
        lines.push_str(&format!("{line}\n"));
    }
    lines.push_str(&format!("{}\n", json!({"type":"ai-title","aiTitle":title,"sessionId":id})));
    let text = text::normalize(&format!("{title}\n{}", messages.join("\n")), fold);
    Sample { id, text, lines }
}

pub(crate) fn search(env: &Env, settings: &Settings, policy: &Policy, query: &str) -> Result<SearchAnswer, String> {
    let ctx = Ctx::new(env.clone(), None);
    let request = SearchRequest {
        queries: vec![query.to_owned()],
        limit: 10,
        role: settings.search.role,
        archived: settings.search.archived,
        subagents: settings.search.subagents,
        hidden: settings.search.hidden,
        scoring: settings.scoring.clone(),
        language: settings.language.clone(),
        is_own: true,
        ..SearchRequest::default()
    };
    let answer = Engine { settings, policy, ctx: &ctx }.search(&request).map_err(|e| e.message)?;
    if answer.searched.incomplete || !answer.searched.warnings.is_empty() {
        return Err(format!("incomplete search for {query}"));
    }
    Ok(answer)
}

pub(crate) fn write(dir: &Path, s: &Sample) -> Result<(), String> {
    fs::write(dir.join(format!("{}.jsonl", s.id)), &s.lines).map_err(|e| e.to_string())
}
