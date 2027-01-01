//! A file that should be small is read only up to a limit. What is behind a link there can have no end.

mod common;
use common::{Home, gzip};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MORE: usize = (4 << 20) + 1;

#[test]
fn a_config_has_a_limit() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["a lantern", "ok"]);
    for (size, is_read) in [(1 << 20, true), (MORE, false)] {
        home.config(&format!("#{}\n", " ".repeat(size)));
        let run = home.run(&["lantern"]);
        assert_eq!(run.code == 0, is_read, "{size}: {run:?}");
        assert_eq!(run.err.contains("larger than 4 MB"), !is_read, "{size}: {run:?}");
        let serve = home.serve_raw(&[], br#"{"version": 1, "search": {"queries": ["lantern"]}}"#);
        assert_eq!(serve.out.contains("claude:s1"), is_read, "{size}: {serve:?}");
    }
}

/// A list of a few kilobytes can unpack to one that fills the memory.
#[test]
fn a_list_of_projects_has_a_limit() {
    for (size, is_read) in [(1 << 20, true), (MORE, false)] {
        let home = Home::new();
        home.claude("s1", "/w/shop", &["a lantern", "ok"]);
        let list = format!("{{\"projects\":[{}]}}", " ".repeat(size));
        home.write(".local/share/crush/projects.json.gz", gzip(list.as_bytes()));
        let run = home.run(&["lantern"]);
        assert!(run.out.contains("lantern"), "{run:?}");
        assert_eq!(run.err.contains("the list of projects cannot be read"), !is_read, "{size}: {run:?}");
    }
}

/// To open a pipe waits for a writer, and no time limit ends that.
#[test]
fn a_pipe_in_the_place_of_a_small_file_holds_up_nothing() {
    for (pipe, args) in [
        (".claude/settings.json", &["sources"][..]),
        (".t3/userdata/environment-id", &["lantern"]),
        (".t3/userdata/state.sqlite-journal", &["lantern"]),
    ] {
        let home = Home::new();
        home.claude("s1", "/w/shop", &["a lantern", "ok"]);
        common::whole_t3(&home, "human").execute_batch("pragma journal_mode = delete").unwrap();
        let path = home.path(pipe);
        _ = std::fs::remove_file(&path);
        assert!(Command::new("mkfifo").arg(&path).status().unwrap().success());
        let mut child = home.command(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let start = Instant::now();
        let mut was_held_up = false;
        while child.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(30) {
                was_held_up = true;
                child.kill().unwrap();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!was_held_up, "{pipe}");
    }
}
