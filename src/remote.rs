//! Asks other computers over ssh.

use crate::config::{Host, Scoring, Settings};
use crate::context::{Env, Warning};
use crate::model::Resume;
use crate::protocol::{ArchiveRoot, Code, Failure, Request, Response, VERSION};
use crate::text;
use serde_json::Value;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The ssh command for one name of a host.
fn command(settings: &Settings, host: &Host, jump: Option<&str>, alias: &str, own_archives: bool) -> Command {
    let mut c = Command::new(&settings.ssh.program);
    let connect = host.connect_seconds.unwrap_or(settings.ssh.connect_seconds);
    c.args(["-T", "-o", "BatchMode=yes", "-o", &format!("ConnectTimeout={connect}")]);
    c.args(&settings.ssh.options).args(&host.options);
    if let Some(jump) = jump {
        c.args(["-J", jump]);
    }
    c.arg("--").arg(alias);
    let roots = if own_archives { " --allow-caller-roots" } else { "" };
    let rules = if host.rules.is_some() { " --allow-caller-rules" } else { "" };
    c.arg(format!("{} serve{roots}{rules}", host.command));
    c
}

/// Sends one request to a host and returns its answer, or why there is none.
pub fn ask(settings: &Settings, env: &Env, host: &Host, request: &Request) -> Result<Response, Failure> {
    let seconds = host.timeout_seconds.unwrap_or(settings.ssh.timeout_seconds);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let max = settings.limits.answer_mb << 20;
    let archives: Vec<ArchiveRoot> = settings
        .archives
        .iter()
        .filter(|a| a.host.as_deref() == Some(&host.name))
        .map(|a| ArchiveRoot { path: a.path.clone(), source: a.source.clone(), files: a.files.clone() })
        .collect();
    let mut request = request.clone();
    let own = !archives.is_empty();
    // The far side stops a little earlier, so that a partial answer arrives.
    let far = Some(seconds.saturating_sub(5).max(1));
    if let Some(s) = &mut request.search {
        (s.archives, s.seconds) = (archives, far);
    } else if let Some(s) = &mut request.show {
        (s.archives, s.seconds) = (archives, far);
    }
    // Without the rules that it needs, this host is not asked at all.
    if let Some(path) = &host.rules {
        let rules = crate::logins::read_list(&env.expand(path));
        request.rules =
            Some(rules.map_err(|e| Failure::new(Code::Broken, format!("rules of this host: {path}: {e}")))?);
    }
    // Older hosts reject unknown fields. Let each host use its default
    // unless the caller asked for a different weight.
    let mut body = serde_json::to_value(&request).map_err(|e| Failure::new(Code::Broken, e.to_string()))?;
    if let Some(search) = &request.search
        && search.scoring.context_weight == Scoring::default().context_weight
        && let Some(scoring) = body["search"]["scoring"].as_object_mut()
    {
        scoring.remove("context_weight");
    }
    let body = serde_json::to_vec(&body).map_err(|e| Failure::new(Code::Broken, e.to_string()))?;
    let mut why = String::from("no ssh name to try");
    // The name of another entry stands for the ssh names of that entry.
    let jumps: Vec<Option<&str>> = match host.via.as_deref() {
        None => vec![None],
        Some(via) => match settings.hosts.iter().find(|h| h.name == via) {
            Some(entry) => entry.aliases().into_iter().map(Some).collect(),
            None => vec![Some(via)],
        },
    };
    let ways = jumps.iter().flat_map(|jump| host.aliases().into_iter().map(|alias| (*jump, alias)));
    for (jump, alias) in ways {
        match exchange(command(settings, host, jump, alias, own), &body, deadline, max) {
            Ok(response) => {
                return match response.error {
                    Some(mut e) => {
                        e.message = text::shorten(&e.message, 300);
                        limit(&mut e.warnings);
                        Err(e)
                    }
                    None => Ok(only_known_links(cut(response, &request), settings)),
                };
            }
            Err(e) => why = e,
        }
        if Instant::now() >= deadline {
            why = format!("no answer in {seconds} s");
            break;
        }
    }
    Err(Failure::new(Code::Broken, text::shorten(&why, 300)))
}

fn short(text: &mut String, max: usize) {
    if let Some((at, _)) = text.char_indices().nth(max) {
        text.truncate(at);
    }
}

fn limit(warnings: &mut Vec<Warning>) {
    warnings.truncate(50);
    warnings.iter_mut().for_each(|w| short(&mut w.message, 500));
}

/// Another computer is not trusted to keep to what was asked.
fn cut(mut response: Response, request: &Request) -> Response {
    // Only the variables that say where a tool keeps its data. Others, such as
    // `PATH` or `LD_PRELOAD`, could start another program.
    let tools = crate::sources::builtin();
    let name = |r: &mut Option<Resume>| {
        if let Some(r) = r {
            r.env.retain(|k, _| tools.iter().any(|t| t.root_variable() == Some(k)));
        }
    };
    if let (Some(answer), Some(asked)) = (&mut response.search, &request.search) {
        answer.conversations.truncate(asked.limit);
        answer.weak.truncate(asked.limit);
        for c in answer.conversations.iter_mut().chain(&mut answer.weak) {
            // A real score is far below this.
            c.score = if c.score.is_finite() { c.score.clamp(0.0, 100.0) } else { 0.0 };
            short(&mut c.title, asked.title_chars + 1);
            c.also.truncate(50);
            c.hits.truncate(asked.hits);
            c.hits.iter_mut().for_each(|h| short(&mut h.text, asked.snippet_chars + 2));
            name(&mut c.resume);
        }
        answer.searched.sources.truncate(100);
        limit(&mut answer.searched.warnings);
        limit(&mut answer.searched.hints);
        limit(&mut answer.searched.weak.warnings);
    }
    if let (Some(answer), Some(asked)) = (&mut response.show, &request.show) {
        answer.messages.truncate(asked.before.saturating_add(asked.after).saturating_add(100));
        name(&mut answer.resume);
        limit(&mut answer.warnings);
    }
    response
}

fn is_printable_value(value: &Value) -> bool {
    match value {
        Value::String(s) => crate::output::is_printable(s),
        Value::Array(all) => all.iter().all(is_printable_value),
        Value::Object(all) => all.values().all(is_printable_value),
        _ => true,
    }
}

/// Another computer is not trusted to have cleaned its texts. In a name, what is taken out leaves
/// a sign, because without it the name could be that of something else. A resume command with an
/// unprintable character is dropped rather than rewritten.
fn clean(value: &mut Value, change: fn(&str) -> String) {
    match value {
        Value::String(s) => *s = change(s),
        Value::Array(all) => all.iter_mut().for_each(|v| clean(v, change)),
        Value::Object(all) => {
            let bad_unpack = all.get("unpack").is_some_and(|v| !is_printable_value(v));
            for (key, v) in all {
                if key == "resume" && (bad_unpack || !is_printable_value(v)) {
                    *v = Value::Null;
                    continue;
                }
                let is_name = matches!(key.as_str(), "ref" | "also");
                clean(v, if is_name { crate::output::reference } else { change });
            }
        }
        _ => {}
    }
}

fn exchange(mut command: Command, body: &[u8], deadline: Instant, max: usize) -> Result<Response, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", command.get_program().to_string_lossy()))?;
    let (Some(mut stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("no connection to ssh".into());
    };
    let body = [body, b"\n"].concat();
    std::thread::spawn(move || {
        let _ = stdin.write_all(&body);
    });
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take(max as u64 + 1).read_to_end(&mut bytes);
        let _ = tx.send(result.map(|_| bytes));
    });
    let (etx, erx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.take(64 << 10).read_to_end(&mut bytes);
        let _ = etx.send(bytes);
    });
    let got = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    // The answer is complete or will not be used. ssh has no more work.
    let bytes = match got {
        Ok(Ok(bytes)) if bytes.len() <= max => bytes,
        other => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(match other {
                Ok(Ok(_)) => format!("the answer is larger than {} MB", max >> 20),
                Ok(Err(e)) => e.to_string(),
                Err(_) => "no answer in time".into(),
            });
        }
    };
    // stdout is closed. Give ssh a moment to say how it ended.
    let left = |most: u64| deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(most));
    let end = Instant::now() + left(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let Some(line) = bytes.split(|b| *b == b'\n').rev().find(|l| l.first() == Some(&b'{')) else {
        let errors = erx.recv_timeout(left(1)).unwrap_or_default();
        let errors = String::from_utf8_lossy(&errors);
        let last = errors.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned);
        return Err(match (last, status.and_then(|s| s.code())) {
            (_, Some(127)) => {
                "threadgrep is not installed there, or not on the PATH of ssh commands. Set `command` for this host"
                    .into()
            }
            (Some(line), _) => line,
            (None, Some(code)) => format!("ssh ended with code {code} and no answer"),
            (None, None) => "ssh ended with no answer".into(),
        });
    };
    // Read into the known fields first. A tree of everything would take a hundred times the
    // memory of the answer, also for what nobody uses.
    let known: Response = serde_json::from_slice(line).map_err(|e| format!("unreadable answer: {e}"))?;
    let mut value = serde_json::to_value(known).map_err(|e| format!("unreadable answer: {e}"))?;
    clean(&mut value, text::clean);
    let response: Response = serde_json::from_value(value).map_err(|e| format!("unreadable answer: {e}"))?;
    if response.version != VERSION {
        return Err(format!(
            "it speaks version {} of the answer, not {VERSION}. Install the same threadgrep there",
            response.version
        ));
    }
    if response.error.is_none() && response.search.is_none() && response.show.is_none() {
        return Err("the answer is empty".into());
    }
    Ok(response)
}

/// Takes out a link that would open something else than a web page or a conversation in
/// a program for which this side has a link itself. Whoever controls the other computer
/// chooses the link, and a person clicks on it here.
fn only_known_links(mut response: Response, settings: &Settings) -> Response {
    let own = settings.sources.values().map(|s| &s.link).chain(settings.custom.values().map(|c| &c.link));
    let builtin = crate::sources::builtin();
    let templates: Vec<&str> =
        own.flatten().map(String::as_str).chain(builtin.iter().filter_map(|a| a.link())).collect();
    let is_web = |link: &str| {
        let scheme = link.split_once(':').map(|(scheme, _)| scheme.to_ascii_lowercase());
        scheme.is_some_and(|s| s == "http" || s == "https")
    };
    // A thread of T3 Code gives its link to the conversation that it drives, so the
    // template can be the one of another tool.
    let known = |link: &String| is_web(link) || templates.iter().any(|t| crate::sources::template::fits(t, link));
    let found = response.search.iter_mut().flat_map(|s| s.conversations.iter_mut().chain(&mut s.weak));
    let found = found.map(|c| &mut c.link);
    for link in found.chain(response.show.iter_mut().map(|s| &mut s.link)) {
        *link = link.take().filter(known);
    }
    response
}

/// Asks each `(host, request)` pair at most `ssh.parallel` at a time. Keeps the order.
pub fn ask_each(settings: &Settings, env: &Env, pairs: &[(&Host, &Request)]) -> Vec<Result<Response, Failure>> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..settings.ssh.parallel.min(pairs.len()) {
            scope.spawn(|| {
                while let Some((i, (host, request))) = {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    pairs.get(i).map(|p| (i, p))
                } {
                    let got =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask(settings, env, host, request)))
                            .unwrap_or_else(|_| Err(Failure::new(Code::Broken, "threadgrep failed while asking it")));
                    done.lock().unwrap_or_else(|e| e.into_inner()).push((i, got));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(|e| e.into_inner());
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, got)| got).collect()
}
