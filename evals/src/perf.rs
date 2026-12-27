//! Time and memory of the real program for one search with three wordings.

use crate::corpus;
use crate::topics::Suite;
use serde::Serialize;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

const SIZES: [usize; 3] = [100, 1000, 10_000];
const RUNS: usize = 3;
const WORDINGS: [&str; 3] =
    ["checkout charged twice", "payment button second tap", "idempotency key for the payment request"];

#[derive(Serialize)]
pub struct Cost {
    pub conversations: usize,
    pub corpus_mb: f64,
    pub milliseconds: f64,
    pub memory_mb: f64,
}

pub fn run(suite: &Suite, binary: &Path, seed: u64) -> Result<Vec<Cost>, String> {
    if !binary.is_file() {
        let name = binary.display();
        return Err(format!("{name} does not exist. Run `cargo build --release` first, or name it with --binary"));
    }
    // It runs in the folder of the corpus.
    let binary = binary.canonicalize().map_err(|e| format!("{}: {e}", binary.display()))?;
    SIZES.iter().map(|size| one(suite, &binary, *size, seed)).collect()
}

fn one(suite: &Suite, binary: &Path, size: usize, seed: u64) -> Result<Cost, String> {
    let home = tempfile::tempdir().map_err(|e| e.to_string())?;
    corpus::write(home.path(), &suite.topics, &suite.scenarios, size, seed)?;
    let (mut times, mut memory) = (Vec::new(), Vec::new());
    for _ in 0..RUNS {
        let start = Instant::now();
        let done = Command::new("/usr/bin/time")
            .arg(if cfg!(target_os = "macos") { "-l" } else { "-v" })
            .arg(binary)
            .args(["--set", "search.local=true"])
            .args(WORDINGS)
            .env_clear()
            .env("HOME", home.path())
            .current_dir(home.path())
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("/usr/bin/time: {e}"))?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        let report = String::from_utf8_lossy(&done.stderr);
        if !done.status.success() || done.stdout.is_empty() {
            return Err(format!("the search failed at {size} conversations: {report}"));
        }
        memory.push(peak_mb(&report).ok_or("/usr/bin/time reported no memory")?);
    }
    Ok(Cost {
        conversations: size,
        corpus_mb: bytes_below(home.path()) as f64 / 1e6,
        milliseconds: median(times),
        memory_mb: median(memory),
    })
}

fn median(mut all: Vec<f64>) -> f64 {
    all.sort_by(f64::total_cmp);
    all.get(all.len() / 2).copied().unwrap_or(0.0)
}

/// macOS prints bytes in front of the words, GNU time prints kilobytes after them.
fn peak_mb(report: &str) -> Option<f64> {
    report.lines().find_map(|line| {
        let line = line.trim();
        if let Some(bytes) = line.strip_suffix("maximum resident set size") {
            return Some(bytes.trim().parse::<f64>().ok()? / 1e6);
        }
        let kilobytes = line.strip_prefix("Maximum resident set size (kbytes):")?;
        Some(kilobytes.trim().parse::<f64>().ok()? / 1e3)
    })
}

fn bytes_below(folder: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(folder) else { return 0 };
    entries
        .flatten()
        .map(|e| if e.path().is_dir() { bytes_below(&e.path()) } else { e.metadata().map_or(0, |m| m.len()) })
        .sum()
}

pub fn table(costs: &[Cost]) -> String {
    let mut out = format!(
        "One search with three wordings, median of {RUNS} runs\n\n{:>14}{:>12}{:>10}{:>12}\n",
        "conversations", "files (MB)", "ms", "memory (MB)"
    );
    for c in costs {
        out.push_str(&format!(
            "{:>14}{:>12.1}{:>10.0}{:>12.1}\n",
            c.conversations, c.corpus_mb, c.milliseconds, c.memory_mb
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_kinds_of_time() {
        assert_eq!(peak_mb("  0.05 real\n     5000000  maximum resident set size\n"), Some(5.0));
        assert_eq!(peak_mb("\tMaximum resident set size (kbytes): 5000\n"), Some(5.0));
        assert_eq!(peak_mb("nothing"), None);
    }
}
