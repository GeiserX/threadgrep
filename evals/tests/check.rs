//! A check that cannot fail proves nothing, so this runs it both ways. The
//! corpus is small to keep it fast; it still holds every topic.

use std::process::{Command, Output};

fn check(more: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_threadgrep-evals"))
        .args(["--check", concat!(env!("CARGO_MANIFEST_DIR"), "/floor.toml"), "--size", "500"])
        .args(more)
        .output()
        .unwrap()
}

#[test]
fn the_default_settings_pass() {
    let run = check(&[]);
    assert_eq!(run.status.code(), Some(0), "{}", String::from_utf8_lossy(&run.stderr));
}

#[test]
fn worse_settings_fail_and_the_class_is_named() {
    // Without the second search, which would make up for most of it.
    let run = check(&["--set", "scoring.min_share=0.95", "--set", "scoring.typos=false", "--set", "loose.below=0"]);
    let said = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(1), "{said}");
    assert!(said.contains("typo top1") && said.contains("order top1"), "{said}");
}

#[test]
fn too_many_false_hits_fail() {
    let run = check(&["--set", "scoring.min_share=0.05"]);
    let said = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(1), "{said}");
    assert!(said.contains("none: false hits"), "{said}");
}

#[test]
fn a_wrong_setting_is_an_error_and_not_a_result() {
    assert_eq!(check(&["--set", "scoring.no_such=1"]).status.code(), Some(2));
}
