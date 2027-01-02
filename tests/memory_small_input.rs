//! A small input must not need a hundred times its size in memory. The only test in this file,
//! because the system tells only the largest peak of all programs that a test program has started.
//! All names are invented.

mod common;
use common::{Home, claude};
use nix::sys::resource::{UsageWho, getrusage};
use std::os::unix::fs::PermissionsExt;

/// The most MiB that a program needed which this one has started and waited for.
fn peak() -> usize {
    let most = getrusage(UsageWho::RUSAGE_CHILDREN).unwrap().max_rss() as usize;
    // macOS counts in bytes, Linux in KiB.
    most >> if cfg!(target_os = "macos") { 20 } else { 10 }
}

#[test]
fn a_small_input_does_not_fill_the_memory() {
    const MOST: usize = 200;
    let home = Home::new();
    // Each level of these escapes gives another text of the same length.
    let head = format!("%252525252525252541 &amp;amp;amp;amp;amp;lt; {}u0041 ", "\\".repeat(33));
    let long = head + &"wool ".repeat(700_000);
    home.write(".claude/projects/p/s1.jsonl", claude("/w", &["a lantern", "ok", &long]));
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let ask = br#"{"version": 1, "search": {"queries": ["lantern"]}}"#;
    let (answer, code) = home.serve(&["--exclude-file", &list, "--max-seconds", "300"], ask);
    assert_eq!(code, 0, "{answer}");
    assert!(peak() < MOST, "{} MiB for a long text with escapes", peak());

    // An answer of 4 MB with a field that nobody knows.
    let objects = vec![r#"{"a":{"a":{"a":0}}}"#; 200_000].join(",");
    let answer = home.write("answer", format!("{{\"version\":1,\"tool\":\"x\",\"z\":[{objects}]}}\n"));
    let ssh = home.write("ssh", format!("#!/bin/sh\nexec cat '{}'\n", answer.display()));
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    home.config(&format!(
        "[ssh]\nprogram = \"{}\"\ntimeout_seconds = 300\n[[hosts]]\nname = \"desktop\"\n",
        ssh.display()
    ));
    let run = home.run(&["lantern"]);
    assert!(run.out.contains("desktop: the answer is empty"), "{run:?}");
    assert!(peak() < MOST, "{} MiB for an answer of 4 MB", peak());
}
