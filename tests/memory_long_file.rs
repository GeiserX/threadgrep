//! How much memory the check of one long file needs. The only test in this file, because
//! the system tells only the largest peak of all programs that a test program has started.
//!
//! All names and conversations are invented.

mod common;

use common::Home;
use nix::sys::resource::{UsageWho, getrusage};
use serde_json::json;
use std::fs::File;
use std::io::Write;

/// The most memory that a program needed which this one has started and waited for.
fn peak() -> usize {
    let most = getrusage(UsageWho::RUSAGE_CHILDREN).unwrap().max_rss() as usize;
    // macOS counts in bytes, Linux in KiB.
    if cfg!(target_os = "macos") { most } else { most * 1024 }
}

/// The size of a transcript with this many long records, and the peak of `serve` for it.
fn peak_with(records: usize) -> (usize, usize) {
    let home = Home::new();
    let path = home.claude("s1", "/w/open", &["a lantern", "it is lit"]);
    // This belongs to no message, so the reader forgets it. A rule counts there too.
    let line = json!({"type": "progress", "data": "wool Juniper ".repeat(30_000)}).to_string() + "\n";
    // One by one: on Linux, the peak of a program also counts what the one that starts it has
    // ever had in memory, so the whole text must never be here.
    let mut file = File::options().append(true).open(&path).unwrap();
    (0..records).for_each(|_| file.write_all(line.as_bytes()).unwrap());
    let size = file.metadata().unwrap().len() as usize;
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n");
    let args = ["--set", "search.threads=3", "--exclude-file", list.to_str().unwrap()];
    let ask = json!({"version": 1, "search": {"queries": ["lantern"]}}).to_string();
    let (answer, code) = home.serve(&args, ask.as_bytes());
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["search"]["conversations"].as_array().unwrap().len(), 1);
    (size, peak())
}

/// Several threads listen to one long file. The one that reads is faster, and must help
/// them instead of keeping what they did not hear yet.
#[test]
fn a_long_file_is_not_kept_while_it_is_checked() {
    // The smaller one first, because the peak never goes down. It is long enough for several
    // threads too.
    let (small, few) = peak_with(12);
    let (size, many) = peak_with(160);
    eprintln!("peak: {} MiB for {} MiB, then {} MiB for {} MiB", few >> 20, small >> 20, many >> 20, size >> 20);
    assert!(small > 4 << 20 && many - few < (size - small) / 3, "{} MiB more", (many - few) >> 20);
}
