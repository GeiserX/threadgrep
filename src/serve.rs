//! `threadgrep serve`: one JSON request on stdin, one JSON answer on stdout.
//!
//! It is made to be the forced command of an ssh key. The caller controls the
//! bytes on stdin and nothing else: not the flags, not the config and not the
//! environment.

use crate::config::{Loaded, Settings};
use crate::context::{Ctx, Env};
use crate::engine::Engine;
use crate::exclude::Exclusions;
use crate::index::Index;
use crate::logins::COMMAND_TIME;
use crate::policy::Policy;
use crate::protocol::{ArchiveRoot, Code, Request, Response, VERSION};
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

/// How long the caller has to send its request.
const REQUEST_TIME: Duration = Duration::from_secs(10);

/// Default fixed limit for reading and validating the serving-side config before
/// `serve.max_seconds` is known. Replaced as soon as config loading finishes.
pub const CONFIG_READ_SECONDS: u64 = 30;

pub struct Options {
    pub allow_caller_roots: bool,
    /// These hide more. Yet a caller learns from what disappears that a word is in
    /// a text that is not shown, so the owner has to agree.
    pub allow_caller_rules: bool,
}

struct WatchState {
    deadline: Instant,
    phase1: bool,
    done: bool,
}

/// Single process-wide deadline watchdog for `threadgrep serve`.
/// Phase 1 (reading config): fixed `CONFIG_READ_SECONDS` (30 s, unaffected by `--max-seconds`).
/// If Phase 1 expires, writes a fixed structured error with a short hard-kill fallback so an
/// unread stdout pipe cannot hang the process.
/// Phase 2 (after config load): `serve.max_seconds` plus time for the request and for the
/// command of `serve.login_of`, measured from the end of phase 1. Stays armed until the answer is
/// written and flushed, so an unread stdout pipe still terminates the process on time.
pub struct Watchdog {
    shared: Arc<(Mutex<WatchState>, Condvar)>,
}

impl Watchdog {
    pub fn start(started: Instant, initial_limit: Duration) -> Self {
        Self::start_with(started, initial_limit, |phase1| {
            if phase1 {
                // Hard end so a blocked stdout pipe cannot hang the process.
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(2));
                    std::process::exit(3);
                });
                let response = Response::failure(Code::Broken, "the config could not be read in time");
                let code = write_response_to(&response, &mut std::io::stdout().lock());
                std::process::exit(i32::from(code));
            }
            std::process::exit(3);
        })
    }

    fn start_with(started: Instant, initial_limit: Duration, on_expire: impl FnOnce(bool) + Send + 'static) -> Self {
        let shared = Arc::new((
            Mutex::new(WatchState { deadline: started + initial_limit, phase1: true, done: false }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&shared);
        std::thread::spawn(move || {
            let (lock, cvar) = &*bg;
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.done {
                    return;
                }
                let now = Instant::now();
                if now >= state.deadline {
                    let phase1 = state.phase1;
                    state.done = true;
                    drop(state);
                    on_expire(phase1);
                    return;
                }
                let wait = state.deadline.saturating_duration_since(now);
                let (guard, _) = cvar.wait_timeout(state, wait).unwrap_or_else(|e| e.into_inner());
                state = guard;
            }
        });
        Self { shared }
    }

    /// False when the time was over before. The other thread then writes the answer.
    #[must_use]
    fn replace(&self, deadline: Instant) -> bool {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !state.done {
            state.deadline = deadline;
            state.phase1 = false;
            cvar.notify_all();
        }
        !state.done
    }

    /// Phase 2: the config was read, however long that took. From now on, there is time for the
    /// request, for the command of `serve.login_of` and for the answer. False as for
    /// [`Self::replace`].
    #[must_use]
    fn config_was_read(&self, max_seconds: u64) -> bool {
        let time = REQUEST_TIME + COMMAND_TIME + Duration::from_secs(max_seconds.saturating_add(5));
        self.replace(Instant::now() + time)
    }

    /// False when the time was over before, as for [`Self::replace`].
    pub fn disarm(&self) -> bool {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        let in_time = !state.done;
        state.done = true;
        cvar.notify_all();
        in_time
    }

    fn finish(&self, response: &Response) -> u8 {
        self.finish_to(response, &mut std::io::stdout().lock())
    }

    fn finish_to(&self, response: &Response, out: &mut dyn Write) -> u8 {
        // Keep the watchdog armed until the answer is written AND flushed,
        // so a caller that stops reading stdout cannot hang the process.
        let code = write_response_to(response, out);
        self.disarm();
        code
    }
}

/// There is only one answer. When the watchdog writes it, it also ends the process.
pub fn wait_for_the_end() -> ! {
    loop {
        std::thread::park();
    }
}

fn write_response_to(response: &Response, writer: &mut dyn Write) -> u8 {
    let failed = response.error.is_some();
    let mut out = serde_json::to_vec(response).unwrap_or_default();
    out.push(b'\n');
    if writer.write_all(&out).and_then(|()| writer.flush()).is_err() {
        return 3;
    }
    u8::from(failed) * 2
}

/// Always writes an answer, sharing one [`Watchdog`] started before config loading
/// so the configured `serve.max_seconds` replaces the initial config-read limit.
/// The exit code is 0 when the request was handled.
pub fn run_with_watchdog(loaded: Result<Loaded, String>, options: &Options, env: Env, watchdog: &Watchdog) -> u8 {
    let seconds = loaded.as_ref().map_or(0, |l| l.settings.serve.max_seconds);
    if !watchdog.config_was_read(seconds) {
        wait_for_the_end();
    }
    let response = match loaded {
        Ok(loaded) => match read_request(loaded.settings.serve.request_kb * 1024) {
            Ok(bytes) => answer(&bytes, &loaded.settings, options, env),
            Err(why) => Response::failure(Code::BadRequest, why),
        },
        // The caller also gets what is written to stderr, and the reason can
        // quote the config. `threadgrep config check` shows it over there.
        Err(_) => Response::failure(Code::Broken, "the config of the serving side is not valid"),
    };
    watchdog.finish(&response)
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
    let started = Instant::now();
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
        Some(started + Duration::from_secs(seconds))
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
            let mut ctx = context(r.seconds);
            if ctx.expired() {
                return Response::failure(Code::Broken, "the time limit ended the search early");
            }
            ctx.index = Index::start(&settings.serve.index, settings, &ctx);
            let engine = Engine { settings, policy: &policy, ctx: &ctx };
            let found = engine.search(&r);
            engine.keep_index();
            match found {
                Ok(found) => Response { search: Some(found), ..Response::new() },
                Err(e) => Response { error: Some(e), ..Response::new() },
            }
        }
        (None, Some(r)) => {
            if !r.archives.is_empty() && !options.allow_caller_roots {
                return roots_refused();
            }
            let ctx = context(r.seconds);
            if ctx.expired() {
                return Response::failure(Code::Broken, "the time limit ended the search early");
            }
            match (Engine { settings, policy: &policy, ctx: &ctx }).show(&r) {
                Ok(shown) => Response { show: Some(shown), ..Response::new() },
                Err(e) => Response { error: Some(e), ..Response::new() },
            }
        }
        _ => Response::failure(Code::BadRequest, "ask for either \"search\" or \"show\""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_phase1_is_30s_and_replace_extends_deadline() {
        assert_eq!(CONFIG_READ_SECONDS, 30);

        // Phase 1 fires with phase1=true when not replaced in time.
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let _w = Watchdog::start_with(started, Duration::from_millis(60), move |phase1| {
            let _ = tx.send(phase1);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)).ok(), Some(true), "phase 1 watchdog did not fire");

        // Phase 2 `replace` extends the deadline past Phase 1 and sets phase1=false.
        // On a busy computer, the first deadline can pass before that.
        let in_time = (0..20).find_map(|_| {
            let (tx2, rx2) = mpsc::channel();
            let w2 = Watchdog::start_with(Instant::now(), Duration::from_millis(500), move |phase1| {
                let _ = tx2.send(phase1);
            });
            w2.replace(Instant::now() + Duration::from_secs(600)).then_some((w2, rx2))
        });
        let (w2, rx2) = in_time.expect("the first deadline was always over before");
        std::thread::sleep(Duration::from_millis(600));
        assert!(rx2.try_recv().is_err(), "replace did not extend phase 1 deadline");
        assert!(w2.replace(Instant::now()));
        assert_eq!(
            rx2.recv_timeout(Duration::from_secs(20)).ok(),
            Some(false),
            "phase 2 should fire with phase1=false"
        );
        w2.disarm();
    }

    /// A config on a slow disk takes no time away from the request, nor from the error that
    /// says that it is not valid.
    #[test]
    fn the_time_for_the_request_starts_when_the_config_was_read() {
        for max_seconds in [0, 50] {
            let started = Instant::now() - Duration::from_secs(29);
            let slow = Watchdog::start_with(started, Duration::from_secs(CONFIG_READ_SECONDS + 30), |_| {});
            let before = Instant::now();
            assert!(slow.config_was_read(max_seconds));
            let left = slow.shared.0.lock().unwrap().deadline.saturating_duration_since(before);
            assert!(left >= REQUEST_TIME + COMMAND_TIME + Duration::from_secs(max_seconds + 5), "{left:?}");
            slow.disarm();
        }
    }

    /// Both would write an answer when reading the config fails at the end of its time.
    #[test]
    fn nothing_is_answered_after_the_watchdog_has_answered() {
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let late = Watchdog::start_with(started, Duration::ZERO, move |phase1| {
            let _ = tx.send(phase1);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)).ok(), Some(true));
        assert!(!late.disarm());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let options = Options { allow_caller_roots: false, allow_caller_rules: false };
            let _ = tx.send(run_with_watchdog(Err("bad".into()), &options, Env::default(), &late));
        });
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "a second answer was written");
    }

    /// The writer lets the time end itself and waits for that, so a busy computer changes nothing.
    #[test]
    fn watchdog_stays_armed_while_writing_and_flushing_response() {
        struct Blocked<'a> {
            watchdog: &'a Watchdog,
            fired: mpsc::Receiver<bool>,
            in_flush: bool,
            is_ended: bool,
        }
        impl Blocked<'_> {
            fn wait(&mut self) {
                let is_armed = self.watchdog.replace(Instant::now());
                self.is_ended = is_armed && self.fired.recv_timeout(Duration::from_secs(20)).is_ok();
            }
        }
        impl Write for Blocked<'_> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if !self.in_flush {
                    self.wait();
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                if self.in_flush {
                    self.wait();
                }
                Ok(())
            }
        }

        for in_flush in [false, true] {
            let (tx, fired) = mpsc::channel();
            let watchdog = Watchdog::start_with(Instant::now(), Duration::from_secs(600), move |phase1| {
                let _ = tx.send(phase1);
            });
            let mut blocked = Blocked { watchdog: &watchdog, fired, in_flush, is_ended: false };
            let response = Response::failure(Code::Broken, "the config could not be read in time");
            assert_eq!(watchdog.finish_to(&response, &mut blocked), 2);
            assert!(blocked.is_ended, "disarmed before the end of writing and flushing, in flush: {in_flush}");
        }
    }
}
