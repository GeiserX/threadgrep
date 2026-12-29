//! Runs the real binary in a home folder of its own.
#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Switches on the numbers that a caller does not get otherwise.
pub const TOTALS: [&str; 2] = ["--set", "serve.totals=true"];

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

    /// `serve` with the home folder of the test. The real one is that of the
    /// account, and no test may read it.
    pub fn serve_command(&self, args: &[&str]) -> Command {
        self.command(&[&["serve", "--home", self.dir.path().to_str().unwrap()], args].concat())
    }

    /// The weak results stand behind the others in `conversations`, so that a test which looks
    /// for something hidden there sees all that a caller gets.
    pub fn serve(&self, args: &[&str], stdin: &[u8]) -> (serde_json::Value, i32) {
        let run = self.serve_raw(args, stdin);
        let mut answer: serde_json::Value = serde_json::from_str(&run.out).unwrap();
        if let Some(search) = answer.get_mut("search").and_then(|s| s.as_object_mut())
            && let Some(serde_json::Value::Array(weak)) = search.remove("weak")
        {
            search["conversations"].as_array_mut().unwrap().extend(weak);
        }
        (answer, run.code)
    }

    pub fn serve_raw(&self, args: &[&str], stdin: &[u8]) -> Run {
        let mut child = self
            .serve_command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The program may refuse before it has read everything.
        let _ = child.stdin.take().unwrap().write_all(stdin);
        let run: Run = child.wait_with_output().unwrap().into();
        assert_eq!(run.out.lines().count(), 1, "{run:?}");
        run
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

/// The same as [`t3`], without the damaged message in it.
pub fn whole_t3(home: &Home, relation: &str) -> rusqlite::Connection {
    t3(home, relation);
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute("delete from orchestration_v2_projection_messages where message_id = 'm4'", []).unwrap();
    db
}

/// A T3 Code database with one thread that drives the Claude session s1.
pub fn t3(home: &Home, relation: &str) {
    std::fs::create_dir_all(home.path(".t3/userdata")).unwrap();
    home.write(".t3/userdata/environment-id", "env-1\n");
    let db = rusqlite::Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(&format!(
        r#"create table orchestration_v2_projection_threads(thread_id text primary key, project_id text, title text, archived_at text, deleted_at text, payload_json text);
        create table orchestration_v2_projection_messages(message_id text primary key, thread_id text, role text, created_at text, payload_json text);
        create table orchestration_v2_projection_provider_threads(provider_thread_id text, thread_id text, driver text, payload_json text);
        create table projection_projects(project_id text, workspace_root text);
        insert into projection_projects values('p1', '/work/shop');
        insert into orchestration_v2_projection_threads values('t1','p1','Cart bug',null,null,'{{"lineage":{{"relationshipToParent":"{relation}"}}}}');
        insert into orchestration_v2_projection_threads values('t2','p1','Gone',null,'2030-01-01','{{}}');
        insert into orchestration_v2_projection_messages values('m1','t1','user','2030-01-02T10:00:00.000Z','{{"text":"Why is the cart empty after login?","createdBy":"user"}}');
        insert into orchestration_v2_projection_messages values('m2','t1','user','2030-01-02T10:01:00.000Z','{{"text":"Submarine from another agent","createdBy":"agent"}}');
        insert into orchestration_v2_projection_messages values('m3','t2','user','2030-01-02T10:01:00.000Z','{{"text":"deleted zeppelin"}}');
        insert into orchestration_v2_projection_messages values('m4','t1','user','2030-01-02T10:01:00.000Z','not json');
        insert into orchestration_v2_projection_provider_threads values('x','t1','claudeAgent','{{"nativeThreadRef":{{"nativeId":"s1"}}}}');"#
    ))
    .unwrap();
}

/// A `.tar.gz`. A file has a name, a content and the time of its last change.
pub fn pack(files: &[(&str, &str, i64)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, text, time) in files {
        let mut head = [0u8; 512];
        head[..name.len()].copy_from_slice(name.as_bytes());
        head[100..108].copy_from_slice(b"0000644\0");
        head[124..136].copy_from_slice(format!("{:011o}\0", text.len()).as_bytes());
        head[136..148].copy_from_slice(format!("{time:011o}\0").as_bytes());
        head[148..156].fill(b' ');
        // The text of a link is where it leads to.
        let is_link = name.ends_with(".link");
        head[156] = if is_link { b'2' } else { b'0' };
        head[257..265].copy_from_slice(b"ustar\x0000");
        if is_link {
            head[124..136].copy_from_slice(b"00000000000\0");
            head[157..157 + text.len()].copy_from_slice(text.as_bytes());
        }
        let sum: u32 = head.iter().map(|b| u32::from(*b)).sum();
        head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend(head);
        if !is_link {
            out.extend(text.as_bytes());
            out.resize(out.len().next_multiple_of(512), 0);
        }
    }
    out.resize(out.len() + 1024, 0);
    gzip(&out)
}

pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}
