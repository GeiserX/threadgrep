#![forbid(unsafe_code)]

use clap::Parser;
use std::path::PathBuf;
use std::process::ExitCode;
use threadgrep::config;
use threadgrep::context::Env;
use threadgrep_evals::floor::Floor;
use threadgrep_evals::topics::Split;
use threadgrep_evals::{corpus, hard, measure, perf, topics};

/// Measures how well threadgrep finds conversations
#[derive(Parser)]
struct Cli {
    /// Conversations in the corpus [default: 1000]
    #[arg(long, value_name = "N")]
    size: Option<usize>,
    /// Use only the queries of one split [default: tune]
    #[arg(long)]
    split: Option<Split>,
    /// The same seed writes the same corpus [default: 1]
    #[arg(long)]
    seed: Option<u64>,
    /// Print JSON, with every query that did not come first
    #[arg(long)]
    json: bool,
    /// Run the harder exam in `hard/` instead
    #[arg(long, conflicts_with_all = ["check", "perf", "rules"])]
    hard: bool,
    /// With --hard, print the means of the seeds 1 to N
    #[arg(long, value_name = "N", requires = "hard", conflicts_with = "seed")]
    seeds: Option<u64>,
    /// Change a setting of threadgrep, such as scoring.min_share=0.5
    #[arg(long, value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// Compare with the lowest accepted results. Size, split and seed come from
    /// this file unless a flag gives them. Ends with 1 when a result is too low
    #[arg(long, value_name = "FILE")]
    check: Option<PathBuf>,
    /// Compare the same visible matches with and without exclusion rules
    #[arg(long, conflicts_with_all = ["check", "perf", "size"])]
    rules: bool,
    /// Measure time and memory of the program instead
    #[arg(long, conflicts_with_all = ["check", "size", "split", "set"])]
    perf: bool,
    /// The program for --perf [default: threadgrep beside this one]
    #[arg(long, value_name = "FILE", requires = "perf")]
    binary: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(&Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(why) => {
            eprintln!("threadgrep-evals: {why}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: &Cli) -> Result<bool, String> {
    let suite = if cli.rules { topics::load_rules()? } else { topics::load()? };
    if cli.perf {
        let beside = || std::env::current_exe().map(|p| p.with_file_name("threadgrep")).unwrap_or_default();
        let costs = perf::run(&suite, &cli.binary.clone().unwrap_or_else(beside), cli.seed.unwrap_or(1))?;
        print!("{}", if cli.json { to_json(&costs)? } else { perf::table(&costs) });
        return Ok(true);
    }
    let floor = cli.check.as_deref().map(Floor::load).transpose()?;
    let size = cli.size.or(floor.as_ref().map(|f| f.size)).unwrap_or(1000);
    let split = cli.split.or(floor.as_ref().map(|f| f.split)).unwrap_or(Split::Tune);
    let seed = cli.seed.or(floor.as_ref().map(|f| f.seed)).unwrap_or(1);
    let flags = cli.set.iter().map(|s| config::parse_set(s)).collect::<Result<Vec<_>, _>>()?;
    let home = tempfile::tempdir().map_err(|e| e.to_string())?;
    // Only the flags count. The user's own config must not change the numbers.
    let env = Env { home: home.path().to_owned(), ..Env::default() };
    let settings = config::merge(&env, config::default_path(&env), None, &flags, false)?.settings;
    if cli.hard {
        let hard = topics::load_hard()?;
        let seeds: Vec<u64> = cli.seeds.map_or_else(|| vec![seed], |n| (1..=n.max(1)).collect());
        let mut all = Vec::new();
        // Two at a time: a search uses several threads by itself.
        for pair in seeds.chunks(2) {
            all.extend(std::thread::scope(|scope| {
                let run = |seed: u64| hard::run(&hard, &settings, split, size, seed);
                let jobs: Vec<_> = pair.iter().map(|seed| scope.spawn(move || run(*seed))).collect();
                jobs.into_iter()
                    .map(|j| j.join().map_err(|_| "a run failed".to_owned())?)
                    .collect::<Result<Vec<_>, _>>()
            })?);
        }
        let outcome = hard::mean(all).ok_or("--seeds: nothing to run")?;
        print!("{}", if cli.json { to_json(&outcome)? } else { outcome.table() });
        return Ok(true);
    }
    if cli.rules {
        let rows = threadgrep_evals::rules::run(&suite, &settings, split, seed)?;
        print!("{}", if cli.json { to_json(&rows)? } else { threadgrep_evals::rules::table(&rows) });
        return Ok(true);
    }
    let corpus = corpus::write(home.path(), &suite.topics, &suite.scenarios, size, seed)?;
    let outcome = measure::run(&suite, &corpus, &settings, split, seed)?;
    print!("{}", if cli.json { to_json(&outcome)? } else { outcome.table() });
    let unguarded: Vec<String> =
        floor.as_ref().map(|f| f.unguarded().into_iter().map(str::to_owned).collect()).unwrap_or_default();
    let failures = floor.map(|f| f.failures(&outcome)).unwrap_or_default();
    if !cli.json && !unguarded.is_empty() {
        eprintln!("note: unguarded classes (floor 0.00, cannot fail --check): {}", unguarded.join(", "));
    }
    failures.iter().for_each(|f| eprintln!("{f}"));
    Ok(failures.is_empty())
}

fn to_json(value: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string_pretty(value).map(|s| s + "\n").map_err(|e| e.to_string())
}
