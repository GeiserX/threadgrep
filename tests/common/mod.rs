//! Runs the real binary in a home folder of its own.
#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

pub struct Home {
    pub dir: tempfile::TempDir,
}

impl Home {
    pub fn new() -> Self {
        Self { dir: tempfile::tempdir().unwrap() }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    pub fn write(&self, rel: &str, text: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    pub fn config(&self, text: &str) {
        self.write(".config/threadgrep/config.toml", text);
    }

    /// A Claude Code session with alternating user and assistant messages.
    pub fn claude(&self, id: &str, folder: &str, said: &[&str]) -> PathBuf {
        self.write(&format!(".claude/projects/p/{id}.jsonl"), claude(folder, said))
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_threadgrep"));
        c.env_clear().env("HOME", self.dir.path()).env("PATH", std::env::var_os("PATH").unwrap());
        c.args(args).current_dir(self.dir.path());
        c
    }

    pub fn run(&self, args: &[&str]) -> Run {
        self.command(args).output().unwrap().into()
    }

    pub fn json(&self, args: &[&str]) -> serde_json::Value {
        let run = self.run(&[&["--json"], args].concat());
        serde_json::from_str(&run.out).unwrap_or_else(|e| panic!("{e}: {run:?}"))
    }

    pub fn serve(&self, args: &[&str], stdin: &[u8]) -> (serde_json::Value, i32) {
        let mut child = self
            .command(&[&["serve"], args].concat())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The program may refuse before it has read everything.
        let _ = child.stdin.take().unwrap().write_all(stdin);
        let run: Run = child.wait_with_output().unwrap().into();
        assert_eq!(run.out.lines().count(), 1, "{run:?}");
        (serde_json::from_str(&run.out).unwrap(), run.code)
    }
}

pub fn claude(folder: &str, said: &[&str]) -> String {
    let mut out = String::new();
    for (i, text) in said.iter().enumerate() {
        let kind = if i % 2 == 0 { "user" } else { "assistant" };
        let line = serde_json::json!({
            "type": kind, "cwd": folder, "timestamp": format!("2030-01-02T10:{i:02}:00.000Z"),
            "message": {"role": kind, "content": [{"type": "text", "text": text}]},
        });
        out.push_str(&format!("{line}\n"));
    }
    out
}

#[derive(Debug)]
pub struct Run {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl From<Output> for Run {
    fn from(o: Output) -> Self {
        Self {
            code: o.status.code().unwrap_or(-1),
            out: String::from_utf8(o.stdout).unwrap(),
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }
}

/// All files below a folder with their content, to prove that nothing changed.
pub fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = vec![];
    let mut todo = vec![root.to_owned()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path)
            } else {
                out.push((path.clone(), std::fs::read(&path).unwrap_or_default()))
            }
        }
    }
    out.sort();
    out
}
