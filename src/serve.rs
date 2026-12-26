//! `threadgrep serve`: one JSON request on stdin, one JSON answer on stdout.
//!
//! It is made to be the forced command of an ssh key. The caller controls the
//! bytes on stdin and nothing else: not the flags, not the config and not the
//! environment.

use crate::config::{Loaded, Settings};
use crate::context::{Ctx, Env};
use crate::engine::Engine;
use crate::exclude::Exclusions;
use crate::logins::COMMAND_TIME;
use crate::policy::Policy;
use crate::protocol::{ArchiveRoot, Code, Request, Response, VERSION};
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long the caller has to send its request.
const REQUEST_TIME: Duration = Duration::from_secs(10);

pub struct Options {
    pub allow_caller_roots: bool,
    /// These hide more. Yet a caller learns from what disappears that a word is in
    /// a text that is not shown, so the owner has to agree.
    pub allow_caller_rules: bool,
}

/// Always writes an answer. The exit code is 0 when the request was handled.
pub fn run(loaded: Result<Loaded, String>, options: &Options, env: Env) -> u8 {
    let seconds = loaded.as_ref().map_or(0, |l| l.settings.serve.max_seconds);
    // The last resort, also when the caller does not read the answer.
    let end = REQUEST_TIME + COMMAND_TIME + Duration::from_secs(seconds.saturating_add(5));
    std::thread::spawn(move || {
        std::thread::sleep(end);
        std::process::exit(3);
    });
    let response = match loaded {
        Ok(loaded) => match read_request(loaded.settings.serve.request_kb * 1024) {
            Ok(bytes) => answer(&bytes, &loaded.settings, options, env),
            Err(why) => Response::failure(Code::BadRequest, why),
        },
        // The caller also gets what is written to stderr, and the reason can
        // quote the config. `threadgrep config check` shows it over there.
        Err(_) => Response::failure(Code::Broken, "the config of the serving side is not valid"),
    };
    let failed = response.error.is_some();
    let mut out = serde_json::to_vec(&response).unwrap_or_default();
    out.push(b'\n');
    let mut stdout = std::io::stdout().lock();
    if stdout.write_all(&out).and_then(|()| stdout.flush()).is_err() {
        return 3;
    }
    u8::from(failed) * 2
}

/// Reads one line, or everything up to the end of the input.
fn read_request(max: usize) -> Result<Vec<u8>, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut stdin = std::io::stdin().lock();
        let result = loop {
            match stdin.read(&mut chunk) {
                Ok(0) => break Ok(bytes),
                Ok(n) => {
                    let end = memchr::memchr(b'\n', &chunk[..n]);
                    bytes.extend_from_slice(&chunk[..end.unwrap_or(n)]);
                    if bytes.len() > max {
                        break Err(format!("the request is larger than {} KB", max / 1024));
                    }
                    if end.is_some() {
                        break Ok(bytes);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => break Err(e.to_string()),
            }
        };
        let _ = tx.send(result);
    });
    rx.recv_timeout(REQUEST_TIME).unwrap_or_else(|_| Err("no complete request arrived in time".into()))
}

pub fn answer(bytes: &[u8], settings: &Settings, options: &Options, env: Env) -> Response {
    #[derive(serde::Deserialize)]
    struct Version {
        version: u32,
    }
    // The reason can quote the request, and its rules are private.
    let has_rules = memchr::memmem::find(bytes, b"rules").is_some();
    let unread = |e: serde_json::Error| {
        let why =
            if has_rules { "the reason is not given, because it can quote the rules".into() } else { e.to_string() };
        Response::failure(Code::BadRequest, format!("not a request: {why}"))
    };
    match serde_json::from_slice::<Version>(bytes) {
        Ok(v) if v.version != VERSION => {
            let why = format!("this side speaks version {VERSION} of the request, not {}", v.version);
            return Response::failure(Code::BadRequest, why);
        }
        Ok(_) => {}
        Err(e) => return unread(e),
    }
    let request: Request = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(e) => return unread(e),
    };
    if request.rules.is_some() && !options.allow_caller_rules {
        return Response::failure(Code::Refused, "this side does not accept rules from the caller");
    }
    // Alone first, so that only a mistake of the caller is told. These errors name the
    // place in the list and quote nothing.
    if let Some(Err(why)) = request.rules.as_deref().map(|rules| Exclusions::load(None, Some(rules), &env)) {
        return Response::failure(Code::BadRequest, format!("rules: {why}"));
    }
    let policy = match Policy::with(&settings.serve, request.rules.as_deref(), &env) {
        Ok(policy) => policy,
        Err(_) => {
            return Response::failure(Code::Broken, "a rule of the serving side is not valid");
        }
    };
    let has_roots = |archives: &[ArchiveRoot]| !archives.is_empty();
    // The check of an exclusion list knows only the archives in the config.
    if request.rules.is_some()
        && (request.search.as_ref().is_some_and(|r| has_roots(&r.archives))
            || request.show.as_ref().is_some_and(|r| has_roots(&r.archives)))
    {
        return Response::failure(Code::Refused, "rules and archive folders cannot come in one request");
    }
    let deadline = |asked: Option<u64>| {
        // How far a check gets in a short time would tell about what is hidden.
        let asked = asked.filter(|_| !policy.is_guarded());
        let seconds = asked.unwrap_or(u64::MAX).clamp(1, settings.serve.max_seconds);
        Some(Instant::now() + Duration::from_secs(seconds))
    };
    let context = |asked| {
        let mut ctx = Ctx::new(env.clone(), deadline(asked));
        ctx.max_line = settings.limits.line_mb << 20;
        ctx.max_unpacked = settings.limits.unpacked_mb << 20;
        ctx.threads = settings.search.workers();
        ctx
    };
    let roots_refused =
        || Response::failure(Code::Refused, "this side does not accept archive folders from the caller");
    match (request.search, request.show) {
        (Some(mut r), None) => {
            if !r.archives.is_empty() && !options.allow_caller_roots {
                return roots_refused();
            }
            let sane = r.scoring.is_sane();
            if !sane {
                return Response::failure(Code::BadRequest, "a scoring value is out of range");
            }
            r.subagents &= settings.serve.subagents;
            r.limit = r.limit.clamp(1, settings.serve.max_results);
            r.hits = r.hits.clamp(1, 50);
            r.snippet_chars = r.snippet_chars.clamp(20, 2000);
            r.title_chars = r.title_chars.clamp(10, 1000);
            let ctx = context(r.seconds);
            match (Engine { settings, policy: &policy, ctx: &ctx }).search(&r) {
                Ok(found) => Response { search: Some(found), ..Response::new() },
                Err(e) => Response { error: Some(e), ..Response::new() },
            }
        }
        (None, Some(r)) => {
            if !r.archives.is_empty() && !options.allow_caller_roots {
                return roots_refused();
            }
            let ctx = context(r.seconds);
            match (Engine { settings, policy: &policy, ctx: &ctx }).show(&r) {
                Ok(shown) => Response { show: Some(shown), ..Response::new() },
                Err(e) => Response { error: Some(e), ..Response::new() },
            }
        }
        _ => Response::failure(Code::BadRequest, "ask for either \"search\" or \"show\""),
    }
}
