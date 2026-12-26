//! Which account a conversation belongs to. A transcript often does not say it,
//! so the serving side can tell it in a file or with a command.

use crate::config::{LoginOf, Serve};
use crate::context::Env;
use crate::glob;
use crate::model::Conversation;
use crate::policy::resolve;
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const COMMAND_TIME: Duration = Duration::from_secs(10);
const MAX_LIST: u64 = 64 << 20;

#[derive(Debug, Default)]
pub struct Logins {
    /// Patterns in small letters.
    allowed: Vec<String>,
    /// By `source:id` or by the id alone.
    by_id: HashMap<String, Vec<String>>,
    /// For every transcript below a folder.
    below: Vec<(PathBuf, String)>,
}

impl Logins {
    /// `None` when every login is allowed.
    pub fn load(serve: &Serve, env: &Env) -> Result<Option<Self>, String> {
        if serve.logins.is_empty() {
            return Ok(None);
        }
        let text = match &serve.login_of {
            LoginOf::File(path) if path.is_empty() => String::new(),
            LoginOf::File(path) => read_list(&env.expand(path)).map_err(|e| format!("{path}: {e}"))?,
            LoginOf::Command(words) => output(words, env)?,
        };
        let mut out = Self { allowed: serve.logins.iter().map(|l| l.to_lowercase()).collect(), ..Self::default() };
        for (i, line) in text.lines().map(str::trim).enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (what, login) = line.rsplit_once(char::is_whitespace).ok_or_else(|| {
                format!("serve.login_of, line {}: write an id or a folder, a space and a login", i + 1)
            })?;
            let (what, login) = (what.trim_end(), login.to_owned());
            if what.starts_with(['/', '~']) {
                let folder = env.expand(what);
                out.below.extend(resolve(&folder).filter(|real| *real != folder).map(|real| (real, login.clone())));
                out.below.push((folder, login));
            } else {
                out.by_id.entry(what.to_owned()).or_default().push(login);
            }
        }
        Ok(Some(out))
    }

    /// Whether the caller may see it: `None` when its login is not known.
    /// `files` is every path that leads to the file, and `told` is what the tool
    /// that drives it says. Each login that is known must be allowed.
    pub fn allows(&self, c: &Conversation, files: &[PathBuf], told: &[&str]) -> Option<bool> {
        let named = [c.key(), c.id.clone()].into_iter().filter_map(|name| self.by_id.get(&name)).flatten();
        let mut all: Vec<&str> = named.map(String::as_str).collect();
        if all.is_empty() {
            let is_below = |folder: &PathBuf| files.iter().any(|f| f.starts_with(folder));
            all.extend(self.below.iter().filter(|(folder, _)| is_below(folder)).map(|(_, login)| login.as_str()));
        }
        all.extend(c.logins.iter().map(String::as_str).chain(told.iter().copied()));
        let is_allowed = |login: &&str| {
            let login = login.to_lowercase();
            // An empty one means that the tool does not know it.
            if login.is_empty() {
                return false;
            }
            // Not a path: here, a star also stands for a slash.
            self.allowed.iter().any(|pattern| glob::matches(&pattern.replace('/', "\0"), &login.replace('/', "\0")))
        };
        (!all.is_empty()).then(|| all.iter().all(is_allowed))
    }
}

/// Reads a file that the owner wrote. A pipe or a device could keep `serve` waiting.
pub fn read_list(path: &Path) -> std::io::Result<String> {
    if !path.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    std::fs::File::open(path)?.take(MAX_LIST + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_LIST { Err(std::io::Error::other("larger than 64 MB")) } else { Ok(text) }
}

/// What the command prints. It gets nothing from the environment of the caller.
fn output(words: &[String], env: &Env) -> Result<String, String> {
    let name = words.first().map(String::as_str).unwrap_or_default();
    let fail = |why: &str| format!("serve.login_of: {name}: {why}");
    let mut child = Command::new(env.expand(name))
        .args(&words[1..])
        .env_clear()
        .env("HOME", &env.home)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(&env.home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Whatever it starts ends with it.
        .process_group(0)
        .spawn()
        .map_err(|e| fail(&e.to_string()))?;
    let stdout = child.stdout.take().ok_or_else(|| fail("has no output"))?;
    let group = nix::unistd::Pid::from_raw(child.id() as i32);
    let (tx, rx) = std::sync::mpsc::channel();
    // Reading and waiting share one time limit: a command can close its output and
    // go on.
    std::thread::spawn(move || {
        let mut text = String::new();
        let read = stdout.take(MAX_LIST + 1).read_to_string(&mut text).map(|_| text);
        let is_large = read.as_ref().is_ok_and(|t| t.len() as u64 > MAX_LIST);
        let _ = tx.send((read, is_large));
    });
    let deadline = Instant::now() + COMMAND_TIME;
    let got = rx.recv_timeout(COMMAND_TIME);
    let status = loop {
        match child.try_wait() {
            Ok(None) if matches!(got, Ok((_, false))) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(status) => break status,
            Err(_) => break None,
        }
    };
    if status.is_none() || !matches!(got, Ok((_, false))) {
        // Something that it started can hold the output open.
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        let _ = child.wait();
    }
    match (got, status) {
        (Ok((_, true)), _) => Err(fail("printed too much")),
        (Err(_), _) | (_, None) => Err(fail("took more than 10 seconds")),
        (Ok((text, _)), Some(status)) if status.success() => text.map_err(|e| fail(&e.to_string())),
        _ => Err(fail("failed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(allowed: &[&str], login_of: LoginOf, home: &std::path::Path) -> Result<Option<Logins>, String> {
        let serve = Serve { logins: allowed.iter().map(|s| s.to_string()).collect(), login_of, ..Serve::default() };
        Logins::load(&serve, &Env { home: home.into(), ..Env::default() })
    }

    #[test]
    fn every_known_login_must_be_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let text = "# who\nclaude:a  me@example.com\nb other\nb me@example.com\n~/my profile\twork-1\nc other\n";
        std::fs::write(dir.path().join("who"), text).unwrap();
        let of = |allowed: &[&str]| load(allowed, LoginOf::File("~/who".into()), dir.path()).unwrap().unwrap();
        let file = [dir.path().join("my profile/projects/x.jsonl")];
        let ask = |l: &Logins, id: &str, files: &[PathBuf], told: &[&str]| {
            l.allows(&Conversation::new("claude", id), files, told)
        };
        let l = of(&["ME@example.com", "work-*"]);
        assert_eq!(ask(&l, "a", &[], &[]), Some(true));
        assert_eq!(ask(&l, "b", &[], &[]), Some(false), "two logins, one of them allowed");
        assert_eq!(ask(&l, "x", &file, &[]), Some(true));
        assert_eq!(ask(&l, "c", &file, &[]), Some(false), "the line about the session counts more");
        assert_eq!(ask(&l, "x", &[dir.path().join("my profile 2/x.jsonl")], &[]), None);
        assert_eq!(ask(&l, "a", &[], &["other"]), Some(false));
        assert_eq!(ask(&l, "x", &[], &["work-2"]), Some(true));
        assert_eq!(ask(&l, "x", &[], &[""]), Some(false), "the tool names none");
        assert_eq!(ask(&of(&["example"]), "a", &[], &[]), Some(false), "a part of a login is not the login");
    }

    #[test]
    fn a_list_that_cannot_be_read_refuses() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("who"), "alone\n").unwrap();
        let run = |script: &str| LoginOf::Command(["/bin/sh", "-c", script].map(String::from).to_vec());
        let load = |login_of| load(&["me"], login_of, dir.path());
        assert!(load(LoginOf::File("~/none".into())).is_err());
        assert!(load(LoginOf::File("~/who".into())).is_err());
        assert!(load(run("echo a me; exit 1")).is_err());
        assert!(load(LoginOf::Command(vec!["/no/such/program".into()])).is_err());
        let start = std::time::Instant::now();
        assert!(load(run("echo claude:a me; exec >&-; sleep 30")).is_err(), "it closed its output and hangs");
        assert!(start.elapsed() < COMMAND_TIME + Duration::from_secs(1), "{:?}", start.elapsed());
        let pipe = dir.path().join("pipe");
        assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        assert!(load(LoginOf::File(pipe.display().to_string())).is_err());
        let large = std::fs::File::create(dir.path().join("large")).unwrap();
        large.set_len(MAX_LIST + 1).unwrap();
        assert!(load(LoginOf::File("~/large".into())).is_err());
        let l = load(run("echo claude:a me")).unwrap().unwrap();
        assert_eq!(l.allows(&Conversation::new("claude", "a"), &[], &[]), Some(true));
    }
}
