//! The command line.

use crate::config::{self, Archived, Color, Format, Group, Host, Loaded, Override, RoleFilter, Settings, Sort};
use crate::context::{Ctx, Env};
use crate::engine::{Engine, join_hosts_for};
use crate::exclude::Exclusions;
use crate::index::Index;
use crate::logins::Logins;
use crate::output::{self, HostReport, JSON_VERSION, Placed, Results, SortedPool, Survey};
use crate::policy::Policy;
use crate::protocol::{Code, Failure, Request, SearchRequest, ShowRequest, VERSION, WeakCoverage};
use crate::{gate, remote, serve, sources, time};
use clap::{Args, Parser, Subcommand};
use std::collections::BTreeMap;
use std::fs::{OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};
use toml::Value;

const HITS: u8 = 0;
const NO_HITS: u8 = 1;
const USAGE: u8 = 2;
const NOTHING: u8 = 3;

const AFTER_HELP: &str = "\
`threadgrep \"some words\"` is short for `threadgrep search \"some words\"`. \
A wording that is a command name needs the long form: `threadgrep search config`.

Exit codes: 0 something was found, 1 nothing was found, 2 the command or the config is wrong, \
3 nothing could be searched.";

#[derive(Parser)]
#[command(name = "threadgrep", version, about = "Find old AI coding-agent conversations by what was said in them", after_help = AFTER_HELP)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Global {
    /// Read this config file instead of ~/.config/threadgrep/config.toml
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<String>,
    /// Use a named profile (built-in: fast, balanced, thorough)
    #[arg(long, global = true, value_name = "NAME")]
    profile: Option<String>,
    /// Change any setting for this run, for example --set scoring.typos=false
    #[arg(long = "set", global = true, value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// Print JSON for search, recent, show or sources
    #[arg(long, global = true, conflicts_with = "format")]
    json: bool,
    /// Output format (text, json, or compact)
    #[arg(long, global = true, value_name = "FORMAT")]
    format: Option<Format>,
    /// Colour the text
    #[arg(long, global = true, value_name = "WHEN")]
    color: Option<Color>,
}

#[derive(Subcommand)]
enum Command {
    /// Find conversations. Give several wordings of one topic for better results
    Search(SearchArgs),
    /// Browse recent conversations without a search word
    Recent(RecentArgs),
    /// Print the messages around a hit
    Show(ShowArgs),
    /// Run or print the command that resumes a conversation
    Resume(ResumeArgs),
    /// Say what can be searched on this computer and what cannot be read
    #[command(alias = "doctor")]
    Sources,
    /// Check, print or explain the settings
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Build, look at or delete the index that makes searches faster. It is off by default
    Index {
        #[command(subcommand)]
        action: IndexAction,
    },
    /// Answer one JSON request on stdin. For ssh; see docs/security.md
    Serve(ServeArgs),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum Shell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Clone, Copy, Subcommand)]
enum IndexAction {
    /// Say where it is, how large it is and when it was written
    State,
    /// Read every transcript now, and not during the next search
    Build,
    /// Delete it. The next search makes a new one unless the setting is empty
    Delete,
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Check the config file, the environment and the flags
    Check,
    /// Print every setting with its value and where it comes from
    Show {
        /// Apply a saved search from [searches.<NAME>] before showing values
        #[arg(long, value_name = "NAME")]
        saved: Option<String>,
    },
    /// Print a commented example config
    Example,
    /// Write a commented config file to the default or --config path
    Init {
        /// Overwrite an existing config file, also its limits for `threadgrep serve`
        #[arg(long)]
        force: bool,
    },
    /// List every setting with its default, environment variable and meaning
    #[command(alias = "keys")]
    List {
        /// Only show settings matching this text
        #[arg(value_name = "FILTER")]
        filter: Option<String>,
    },
    /// Print shell completion script for bash, zsh or fish
    Completions {
        /// Target shell
        shell: Shell,
    },
}

#[derive(Args)]
struct SearchArgs {
    /// Wordings of the topic, each in quotes
    #[arg(required_unless_present = "saved", value_name = "WORDING")]
    queries: Vec<String>,
    /// Run a saved search from [searches.<NAME>] in the config
    #[arg(long, value_name = "NAME")]
    saved: Option<String>,
    /// Search this computer only
    #[arg(long, conflicts_with = "host")]
    local: bool,
    /// Search all computers from the config, although it has `local = true`
    #[arg(long, conflicts_with_all = ["host", "local"])]
    all_hosts: bool,
    /// Search a computer by name from [[hosts]]. Can be repeated
    #[arg(long, value_name = "NAME")]
    host: Vec<String>,
    /// Only messages of the last N days
    #[arg(long, value_name = "N", conflicts_with = "since")]
    days: Option<u32>,
    /// Only messages from this UTC date or time on: 2030-01-31, yesterday, 7d or "3 days ago"
    #[arg(long, value_name = "DATE", value_parser = valid_date)]
    since: Option<String>,
    /// Include this UTC date, also yesterday or 7d. With a time, stop just before it
    #[arg(long, value_name = "DATE", value_parser = valid_date)]
    until: Option<String>,
    /// Order results by relevance score, date (newest first), or oldest
    #[arg(long, value_name = "ORDER")]
    sort: Option<Sort>,
    /// Group text results by host, source, or folder
    #[arg(long, value_name = "BY")]
    group: Option<Group>,
    /// Use a name from `threadgrep sources`, such as claude. Can be repeated
    #[arg(long, value_name = "SOURCE")]
    source: Vec<String>,
    /// Only conversations in this folder: a path, or a folder name on the way
    #[arg(long, value_name = "FOLDER")]
    folder: Vec<String>,
    /// Leave out this folder. Replaces search.exclude_folders for this run
    #[arg(long, value_name = "FOLDER")]
    exclude_folder: Vec<String>,
    /// Only what this side said
    #[arg(long)]
    role: Option<RoleFilter>,
    /// Archived conversations
    #[arg(long, value_name = "WHAT")]
    archived: Option<Archived>,
    /// Also search subagents and headless runs, such as `codex exec`
    #[arg(long, alias = "agents")]
    subagents: bool,
    /// Also search injected instructions, thinking and tool text
    #[arg(long)]
    include_hidden: bool,
    /// Also search the conversation that this command runs in
    #[arg(long)]
    include_current: bool,
    /// Number of conversations to print
    #[arg(long, value_name = "N")]
    limit: Option<usize>,
}

#[derive(Args)]
struct RecentArgs {
    /// Only conversations with messages in the last N days
    #[arg(long, value_name = "N", conflicts_with = "since")]
    days: Option<u32>,
    /// Only messages from this UTC date or time on: 2030-01-31, yesterday, 7d or "3 days ago"
    #[arg(long, value_name = "DATE", value_parser = valid_date)]
    since: Option<String>,
    /// Include this UTC date, also yesterday or 7d. With a time, stop just before it
    #[arg(long, value_name = "DATE", value_parser = valid_date)]
    until: Option<String>,
    /// Use a name from `threadgrep sources`, such as claude. Can be repeated
    #[arg(long, value_name = "SOURCE")]
    source: Vec<String>,
    /// Only conversations in this folder: a path, or a folder name on the way
    #[arg(long, value_name = "FOLDER")]
    folder: Vec<String>,
    /// Leave out this folder. Replaces search.exclude_folders for this run
    #[arg(long, value_name = "FOLDER")]
    exclude_folder: Vec<String>,
    /// Archived conversations
    #[arg(long, value_name = "WHAT")]
    archived: Option<Archived>,
    /// Also include subagents and headless runs
    #[arg(long, alias = "agents")]
    subagents: bool,
    /// Also include the conversation that this command runs in
    #[arg(long)]
    include_current: bool,
    /// Number of conversations to print
    #[arg(long, value_name = "N")]
    limit: Option<usize>,
    /// Group text results by host, source, or folder
    #[arg(long, value_name = "BY")]
    group: Option<Group>,
}

#[derive(Args)]
struct ShowArgs {
    /// source:id or source:id@message, as printed by a search
    #[arg(value_name = "REF")]
    reference: String,
    /// The computer that has it
    #[arg(long, value_name = "NAME")]
    host: Option<String>,
    /// Number of messages to print before and after the hit
    #[arg(long, short = 'C', value_name = "N")]
    context: Option<usize>,
    /// Also print injected instructions, thinking and tool text
    #[arg(long)]
    include_hidden: bool,
}

#[derive(Args)]
struct ResumeArgs {
    /// source:id, bare id, or a clear beginning of an id
    #[arg(value_name = "REF")]
    reference: String,
    /// The computer that has it (prints the command instead of running it)
    #[arg(long, value_name = "NAME")]
    host: Option<String>,
    /// Print the shell-quoted resume command without running it
    #[arg(long)]
    print: bool,
}

#[derive(Args)]
struct ServeArgs {
    /// The home folder to read. The default is that of the account, whatever
    /// the variable HOME says
    #[arg(long, value_name = "FOLDER")]
    home: Option<PathBuf>,
    /// Let this variable of a tool count, such as CODEX_HOME. Can be repeated.
    /// Without it, `serve` ignores all variables
    #[arg(long, value_name = "NAME")]
    variable: Vec<String>,
    /// Answer only about conversations in this folder. Can be repeated
    #[arg(long, value_name = "FOLDER")]
    only_under: Vec<String>,
    /// Answer only from this source. Can be repeated
    #[arg(long, value_name = "SOURCE")]
    only_source: Vec<String>,
    /// Leave out archived conversations and archive folders
    #[arg(long)]
    no_archive: bool,
    /// Never return injected instructions, thinking or tool text
    #[arg(long)]
    no_hidden: bool,
    /// Leave out what this exclusion list names. See docs/security.md
    #[arg(long, value_name = "FILE")]
    exclude_file: Option<String>,
    /// Leave out every conversation about which something is not known, such as
    /// its folder or the one that started it. See docs/security.md
    #[arg(long)]
    strict: bool,
    /// Never answer about subagents and runs without a person
    #[arg(long)]
    no_subagents: bool,
    /// Also leave out a conversation when one of its subagents is left out for its
    /// folder, its origin or its login
    #[arg(long)]
    hide_parents: bool,
    /// Answer only about conversations of this login. * stands for any text. Can
    /// be repeated
    #[arg(long, value_name = "LOGIN")]
    only_login: Vec<String>,
    /// A file that says which login a conversation belongs to
    #[arg(long, value_name = "FILE")]
    login_of: Option<String>,
    /// End every request after this time
    #[arg(long, value_name = "N")]
    max_seconds: Option<u64>,
    /// Accept archive folders that the caller names. Only without restrictions
    #[arg(long)]
    allow_caller_roots: bool,
    /// Let a request bring rules of its own, which hide more in its answer
    #[arg(long)]
    allow_caller_rules: bool,
}

fn valid_date(text: &str) -> Result<String, String> {
    date(text)?;
    Ok(text.to_owned())
}

fn date(text: &str) -> Result<i64, String> {
    config::parse_date(text, false).ok_or_else(|| "write it as 2030-01-31, 2030-01-31T15:00, yesterday, or 7d".into())
}

const COMMANDS: [&str; 9] = ["search", "recent", "show", "resume", "sources", "doctor", "config", "serve", "help"];

/// If the first positional word of an implicit search looks like a mistyped or
/// rival subcommand, returns a short hint to print on stderr while still searching.
fn command_hint(word: &str) -> Option<String> {
    if word.is_empty() || !word.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        return None;
    }
    let known_rivals: &[(&str, &str)] = &[
        ("list", "For recent conversations run `threadgrep recent`, or `threadgrep sources` to list stores."),
        ("ls", "For recent conversations run `threadgrep recent`, or `threadgrep sources` to list stores."),
        ("open", "Use `threadgrep show REF` to read or `threadgrep resume REF` to continue a conversation."),
        ("find", "Use `threadgrep \"words\"` or `threadgrep search \"words\"`."),
        ("grep", "Use `threadgrep \"words\"` or `threadgrep search \"words\"`."),
        ("status", "Run `threadgrep sources` to check stores or `threadgrep config check` for settings."),
        ("init", "Run `threadgrep config init` to create a config file."),
        ("check", "Run `threadgrep config check` to validate your config."),
        ("version", "Run `threadgrep --version` to print the version."),
    ];
    if let Some((_, msg)) = known_rivals.iter().find(|(k, _)| *k == word) {
        return Some(format!("hint: searching for \"{word}\". {msg}"));
    }
    if word.len() >= 4 {
        let max = if word.len() <= 5 { 1 } else { 2 };
        let best = COMMANDS
            .iter()
            .filter_map(|c| crate::text::distance(word, c, max).map(|d| (d, *c)))
            .min_by_key(|(d, _)| *d);
        if let Some((_, cmd)) = best {
            return Some(format!("hint: searching for \"{word}\". Did you mean `threadgrep {cmd}`?"));
        }
    }
    None
}

/// Puts `search` in front of a command line that starts with a wording.
fn with_default_command(args: Vec<String>) -> Vec<String> {
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        match (arg.as_str(), global(arg)) {
            (_, n @ 1..) => i += n,
            ("-h" | "--help" | "-V" | "--version", _) => return args,
            (a, _) if COMMANDS.contains(&a) => return args,
            ("index", _) if is_index_command(&args[i + 1..]) => return args,
            _ => break,
        }
    }
    let mut args = args;
    if args.len() > 1 {
        args.insert(i.min(args.len()), "search".into());
    }
    args
}

/// How many arguments a flag has that every command takes, with the flag. 0 for all others.
fn global(arg: &str) -> usize {
    match arg {
        "--config" | "--profile" | "--set" | "--format" | "--color" => 2,
        "--json" => 1,
        a if ["--config=", "--profile=", "--set=", "--format=", "--color="].iter().any(|flag| a.starts_with(flag)) => 1,
        _ => 0,
    }
}

/// Every value of this flag, in the order of the command line. When some are before a command
/// and some after it, clap gives only the last ones. It has accepted the command line already,
/// so each of these words in front of a `--` is the flag.
fn every(flag: &str, args: &[String]) -> Vec<String> {
    let mut args = args.iter().take_while(|arg| *arg != "--");
    let mut all = Vec::new();
    while let Some(arg) = args.next() {
        match arg.strip_prefix(flag) {
            Some("") => all.extend(args.next().cloned()),
            Some(rest) => all.extend(rest.strip_prefix('=').map(str::to_owned)),
            None => {}
        }
    }
    all
}

/// A flag with one value that stands before the command and after it. One value would be
/// ignored, with every rule in that file or profile. On one side, clap refuses it by itself.
fn given_twice(args: &[String]) -> Option<String> {
    use clap::CommandFactory;
    let root = Cli::command();
    let single = root.get_arguments().filter(|arg| matches!(arg.get_action(), clap::ArgAction::Set));
    let mut flags = single.filter_map(|arg| Some(format!("--{}", arg.get_long()?)));
    flags.find(|flag| every(flag, args).len() > 1)
}

/// `index` is a word that people search for, and was no command before. So it is one only
/// with one of its actions or a question for help, and nothing else.
fn is_index_command(rest: &[String]) -> bool {
    let (mut words, mut i) = (Vec::new(), 0);
    while let Some(arg) = rest.get(i) {
        match global(arg) {
            0 => {
                words.push(arg.as_str());
                i += 1;
            }
            n => i += n,
        }
    }
    let is_action = |word: &str| ["build", "state", "delete"].contains(&word);
    match words[..] {
        [one] => is_action(one) || ["help", "-h", "--help"].contains(&one),
        [action, "-h" | "--help"] | ["help", action] => is_action(action),
        _ => false,
    }
}

pub fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    let args = with_default_command(raw.clone());
    let implicit_search = args.len() > raw.len();
    let (set, twice) = (every("--set", &args), given_twice(&args));
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => {
            let why = match twice {
                Some(flag) => Some(format!("{flag} can be given only once, before or after the command")),
                None if cli.global.json && cli.global.format.is_some() => {
                    Some("--json cannot be used with --format".into())
                }
                None => None,
            };
            if let Some(why) = why {
                eprintln!("threadgrep: {why}");
                return ExitCode::from(USAGE);
            }
            Cli { global: Global { set, ..cli.global }, ..cli }
        }
        Err(e) => {
            // The message names arguments. With such a one, it goes without its own colours.
            if e.use_stderr() && raw.iter().any(|a| crate::text::clean(a) != *a) {
                eprintln!("{}", crate::text::clean(&e.render().to_string()).trim_end());
            } else {
                let _ = e.print();
            }
            return ExitCode::from(if e.use_stderr() { USAGE } else { 0 });
        }
    };
    if implicit_search
        && let Command::Search(ref a) = cli.command
        && let Some(first) = a.queries.first()
        && let Some(hint) = command_hint(first)
    {
        eprintln!("threadgrep: {hint}");
    }
    let (code, text) = run(cli, Env::real()).unwrap_or_else(|why| {
        eprintln!("threadgrep: {}", crate::text::clean(&why));
        (USAGE, String::new())
    });
    // A closed pipe, as with `| head`, is not a failure.
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush());
    ExitCode::from(code)
}

struct Flags(Vec<Override>);

impl Flags {
    fn put(&mut self, key: &str, value: impl Into<Value>, flag: &str) {
        self.0.push((key.into(), value.into(), flag.into()));
    }

    fn on(&mut self, given: bool, key: &str, value: bool, flag: &str) {
        if given {
            self.put(key, value, flag);
        }
    }

    fn list(&mut self, given: &[String], key: &str, flag: &str) {
        if !given.is_empty() {
            self.put(key, given.to_vec(), flag);
        }
    }

    fn word<T: serde::Serialize>(&mut self, given: Option<T>, key: &str, flag: &str) {
        if let Some(value) = given.and_then(|v| Value::try_from(v).ok()) {
            self.put(key, value, flag);
        }
    }
}

fn flags(global: &Global) -> Result<Flags, String> {
    let mut flags = Flags(global.set.iter().map(|s| config::parse_set(s)).collect::<Result<_, _>>()?);
    flags.word(global.profile.as_deref(), "profile", "--profile");
    flags.word(global.json.then_some(Format::Json).or(global.format), "output.format", "--format");
    flags.word(global.color, "output.color", "--color");
    Ok(flags)
}

fn run(cli: Cli, env: Env) -> Result<(u8, String), String> {
    let mut flags = flags(&cli.global)?;
    let path = cli.global.config.as_deref();
    let load = |flags: Flags| config::load(&env, path, &flags.0, true);
    match cli.command {
        Command::Search(mut a) => {
            flags.on(a.local, "search.local", true, "--local");
            flags.on(a.all_hosts, "search.local", false, "--all-hosts");
            if let Some(days) = a.days {
                flags.put("search.days", i64::from(days), "--days");
            }
            flags.word(a.since.as_deref(), "search.since", "--since");
            flags.word(a.until.as_deref(), "search.until", "--until");
            flags.word(a.sort, "output.sort", "--sort");
            flags.word(a.group, "output.group", "--group");
            flags.list(&a.source, "search.only_sources", "--source");
            flags.list(&whole_paths(&a.folder)?, "search.folders", "--folder");
            flags.list(&whole_paths(&a.exclude_folder)?, "search.exclude_folders", "--exclude-folder");
            flags.word(a.role, "search.role", "--role");
            flags.word(a.archived, "search.archived", "--archived");
            flags.on(a.subagents, "search.subagents", true, "--subagents");
            flags.on(a.include_hidden, "search.hidden", true, "--include-hidden");
            flags.on(a.include_current, "search.current", true, "--include-current");
            flags.word(a.limit.map(|n| n as i64), "search.limit", "--limit");
            let loaded = config::load_with_saved(&env, path, a.saved.as_deref(), &a.host, &flags.0, true)?;
            if let Some(saved_name) = a.saved.as_deref()
                && let Some(saved) = loaded.settings.searches.get(saved_name)
                && a.queries.is_empty()
            {
                a.queries = saved.queries.clone();
            }
            if a.queries.is_empty() {
                return Err("give at least one wording, or set `queries` in the saved search".into());
            }
            search(&a, &loaded, &env, path)
        }
        Command::Recent(a) => {
            if let Some(days) = a.days {
                flags.put("search.days", i64::from(days), "--days");
            }
            flags.word(a.since.as_deref(), "search.since", "--since");
            flags.word(a.until.as_deref(), "search.until", "--until");
            flags.list(&a.source, "search.only_sources", "--source");
            flags.list(&whole_paths(&a.folder)?, "search.folders", "--folder");
            flags.list(&whole_paths(&a.exclude_folder)?, "search.exclude_folders", "--exclude-folder");
            flags.word(a.archived, "search.archived", "--archived");
            flags.on(a.subagents, "search.subagents", true, "--subagents");
            flags.on(a.include_current, "search.current", true, "--include-current");
            flags.word(a.limit.map(|n| n as i64), "search.limit", "--limit");
            flags.word(a.group, "output.group", "--group");
            let loaded = load(flags)?;
            recent(&loaded, &env, path)
        }
        Command::Show(a) => {
            flags.word(a.context.map(|n| n as i64), "output.context", "--context");
            flags.on(a.include_hidden, "search.hidden", true, "--include-hidden");
            show(&a, &load(flags)?.settings, &env)
        }
        Command::Resume(a) => resume_cmd(&a, &load(flags)?.settings, &env),
        Command::Sources => Ok(survey(&load(flags)?.settings, &env)),
        Command::Index { action } => {
            let (code, out) = index(action, &load(flags)?.settings, &env);
            Ok((code, crate::text::clean(&out)))
        }
        Command::Config { action } => match action {
            ConfigAction::Example => Ok((0, config::EXAMPLE.to_owned())),
            ConfigAction::Show { saved } => {
                Ok((0, config::load_with_saved(&env, path, saved.as_deref(), &[], &flags.0, true)?.show()))
            }
            ConfigAction::Init { force } => init_config(&env, path, force, cli.global.profile.as_deref()),
            ConfigAction::List { filter } => {
                let as_json = load(flags).map_or(cli.global.json || cli.global.format == Some(Format::Json), |l| {
                    l.settings.output.format == Format::Json
                });
                Ok((0, config::list_settings(filter.as_deref(), as_json)))
            }
            ConfigAction::Completions { shell } => Ok((0, completions(shell))),
            ConfigAction::Check => {
                let loaded = config::load(&env, path, &flags.0, true)?;
                let mut out = String::new();
                if !loaded.settings.serve.exclude_file.is_empty() {
                    Exclusions::load(Some(&loaded.settings.serve.exclude_file), None, &env)?;
                }
                for path in loaded.settings.hosts.iter().filter_map(|h| h.rules.as_ref()) {
                    Exclusions::load(Some(path), None, &env)?;
                }
                Logins::load(&loaded.settings.serve, &env)?;
                let missing = gate::missing(&loaded.settings, &context(&loaded.settings, &env));
                if !missing.is_empty() {
                    return Err(format!("serve.strict: `serve` refuses every request:\n{}", missing.join("\n")));
                }
                for doubt in loaded.doubts(&env) {
                    out.push_str(&format!("NOTE: {doubt}\n"));
                }
                if loaded.exists {
                    out.push_str(&format!("{} is valid.\n", loaded.path.display()));
                } else {
                    out.push_str(&format!("{} does not exist. The defaults apply.\n", loaded.path.display()));
                }
                Ok((0, out))
            }
        }
        .map(|(code, out)| (code, crate::text::clean(&out))),
        Command::Serve(a) => {
            let started = Instant::now();
            if cli.global.profile.is_some() || flags.0.iter().any(|(k, _, _)| k == "profile") {
                return Err("--profile cannot be used with serve".into());
            }
            flags.list(&a.only_under, "serve.only_under", "--only-under");
            flags.list(&a.only_source, "serve.sources", "--only-source");
            flags.on(a.no_archive, "serve.archive", false, "--no-archive");
            flags.on(a.no_hidden, "serve.hidden", false, "--no-hidden");
            flags.word(a.exclude_file.as_ref(), "serve.exclude_file", "--exclude-file");
            flags.on(a.strict, "serve.strict", true, "--strict");
            flags.on(a.no_subagents, "serve.subagents", false, "--no-subagents");
            flags.on(a.hide_parents, "serve.hide_parents", true, "--hide-parents");
            flags.list(&a.only_login, "serve.logins", "--only-login");
            flags.word(a.login_of.as_ref(), "serve.login_of", "--login-of");
            flags.word(a.max_seconds.map(|n| n as i64), "serve.max_seconds", "--max-seconds");
            flags.list(&a.variable, "serve.variables", "--variable");
            // Reading the config has a fixed 30 s from the start of the process, which --max-seconds
            // does not change. After that, `serve.max_seconds` counts.
            let watchdog = serve::Watchdog::start(started, Duration::from_secs(serve::CONFIG_READ_SECONDS));
            // From here on, nothing that the caller can set decides where to look.
            let account = Env::of_account(a.home);
            let loaded = account.clone().ok_or_else(|| "the home folder of this account is not known".to_owned());
            let loaded = loaded.and_then(|own| config::load_for_serve(&own, path, &flags.0));
            let mut own = account.unwrap_or_default();
            if let Ok(l) = &loaded {
                own.keep(&l.settings.serve.variables, &env);
            }
            if let Ok(l) = &loaded
                && a.allow_caller_roots
                && l.settings.serve.is_restricted()
            {
                if !watchdog.disarm() {
                    serve::wait_for_the_end();
                }
                return Err("--allow-caller-roots cannot be used together with a restriction".into());
            }
            let options =
                serve::Options { allow_caller_roots: a.allow_caller_roots, allow_caller_rules: a.allow_caller_rules };
            Ok((serve::run_with_watchdog(loaded, &options, own, &watchdog), String::new()))
        }
    }
}

fn init_config(env: &Env, path: Option<&str>, force: bool, profile: Option<&str>) -> Result<(u8, String), String> {
    let chosen = path.or_else(|| env.var("THREADGREP_CONFIG"));
    let file = chosen.map_or_else(|| config::default_path(env), |p| env.expand(p));
    let exists = || format!("{} already exists. Pass --force to overwrite it", file.display());
    if file.exists() && !force {
        return Err(exists());
    }
    let mut content = config::EXAMPLE.to_owned();
    if let Some(p) = profile {
        if !config::is_builtin_profile(p) {
            let names: Vec<&str> = config::BUILTIN_PROFILES.iter().map(|(n, _)| *n).collect();
            return Err(format!("--profile: there is no built-in profile \"{p}\". Known: {}", names.join(", ")));
        }
        content = content.replacen("#: profile = \"balanced\"", &format!("profile = \"{p}\""), 1);
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    put_in_place(&file, &content, force).map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists if !force => exists(),
        _ => format!("{}: {e}", file.display()),
    })?;
    Ok((
        0,
        format!(
            "Wrote {}\nRun `threadgrep config check` to validate it, or `threadgrep config show` to inspect effective values.\n",
            file.display()
        ),
    ))
}

/// Writes a whole file in one step, so that nobody ever reads half of it. A link stays,
/// and the file that it leads to is written. Without `replace`, a file that is there in the
/// moment of that step is an error.
fn put_in_place(file: &Path, content: &str, replace: bool) -> std::io::Result<()> {
    let mut target = file.to_owned();
    let mut links = 0;
    while let Ok(next) = target.read_link() {
        links += 1;
        if links > 40 {
            return Err(std::io::Error::other("too many links lead from one to the next"));
        }
        target = target.parent().unwrap_or(Path::new("")).join(next);
    }
    let mode = match target.metadata() {
        Ok(old) if !old.is_file() => return Err(std::io::Error::other("this is not a regular file")),
        Ok(old) => {
            // A file that nobody may write stays as it is.
            OpenOptions::new().write(true).open(&target)?;
            old.permissions().mode() & 0o7777
        }
        Err(e) if e.kind() == ErrorKind::NotFound => 0o600,
        Err(e) => return Err(e),
    };
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let part = target.with_file_name(format!(".{name}.{}", std::process::id()));
    let _ = std::fs::remove_file(&part);
    let mut out = OpenOptions::new().write(true).create_new(true).mode(mode).open(&part)?;
    let done = out
        .set_permissions(Permissions::from_mode(mode))
        .and_then(|()| out.write_all(content.as_bytes()))
        .and_then(|()| out.sync_all())
        // Only a new link fails when the name is taken. `rename` replaces what is there.
        .and_then(|()| if replace { std::fs::rename(&part, &target) } else { std::fs::hard_link(&part, &target) });
    if done.is_err() || !replace {
        let _ = std::fs::remove_file(&part);
    }
    done
}

fn completions(shell: Shell) -> String {
    use clap::CommandFactory;
    let root = Cli::command();
    let long_flags = |c: &clap::Command| -> Vec<String> {
        c.get_arguments().filter_map(|a| a.get_long().map(|l| format!("--{l}"))).collect()
    };
    let sub_names =
        |c: &clap::Command| -> Vec<String> { c.get_subcommands().map(|s| s.get_name().to_owned()).collect() };
    let global_flags = long_flags(&root);
    let top_subs = sub_names(&root);
    let search_flags: Vec<String> = root.find_subcommand("search").map(long_flags).unwrap_or_default();
    let profiles = config::BUILTIN_PROFILES.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(" ");
    // `config:show` and all others with a second word. After it, no other one can follow.
    let both_words: Vec<String> = root
        .get_subcommands()
        .flat_map(|c| sub_names(c).into_iter().map(move |second| format!("{}:{second}", c.get_name())))
        .collect();
    let both_words = both_words.join("|");

    match shell {
        Shell::Bash => {
            let mut out = String::from(
                "# bash completion for threadgrep\n\
                 _threadgrep() {\n\
                 \tlocal cur prev words cword\n\
                 \tcur=\"${COMP_WORDS[COMP_CWORD]}\"\n\
                 \tprev=\"${COMP_WORDS[COMP_CWORD-1]}\"\n\
                 \tcase \"$prev\" in\n",
            );
            out.push_str(&format!(
                "\t\t--profile) COMPREPLY=( $(compgen -W \"{profiles}\" -- \"$cur\") ); return ;;\n"
            ));
            let mut seen_vals = std::collections::BTreeSet::new();
            fn collect_values(c: &clap::Command, seen: &mut std::collections::BTreeSet<String>, out: &mut String) {
                for a in c.get_arguments() {
                    if let Some(long) = a.get_long() {
                        let vals: Vec<String> =
                            a.get_possible_values().iter().map(|v| v.get_name().to_owned()).collect();
                        if !vals.is_empty() && seen.insert(long.to_owned()) {
                            out.push_str(&format!(
                                "\t\t--{long}) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ); return ;;\n",
                                vals.join(" ")
                            ));
                        }
                    }
                }
                for sub in c.get_subcommands() {
                    collect_values(sub, seen, out);
                }
            }
            collect_values(&root, &mut seen_vals, &mut out);
            out.push_str("\t\tcompletions) COMPREPLY=( $(compgen -W \"bash zsh fish\" -- \"$cur\") ); return ;;\n");
            out.push_str("\tesac\n\tlocal cmd=\"\" sub=\"\"\n\tfor w in \"${COMP_WORDS[@]:1:COMP_CWORD-1}\"; do\n");
            out.push_str("\t\tif [ -z \"$cmd\" ]; then\n\t\t\tcase \"$w\" in\n");
            out.push_str(&format!("\t\t\t\t{}) cmd=\"$w\" ;;\n", top_subs.join("|")));
            out.push_str("\t\t\tesac\n\t\telif [ -z \"$sub\" ]; then\n\t\t\tcase \"$cmd:$w\" in\n");
            out.push_str(&format!("\t\t\t\t{both_words}) sub=\"$w\" ;;\n"));
            out.push_str("\t\t\tesac\n\t\tfi\n\tdone\n\tcase \"$cmd:$sub\" in\n");
            for sub in root.get_subcommands() {
                let sname = sub.get_name();
                for nested in sub.get_subcommands() {
                    let nname = nested.get_name();
                    let all = long_flags(nested)
                        .into_iter()
                        .chain(global_flags.iter().cloned())
                        .collect::<Vec<_>>()
                        .join(" ");
                    out.push_str(&format!(
                        "\t\t{sname}:{nname}) COMPREPLY=( $(compgen -W \"{all}\" -- \"$cur\") ) ;;\n"
                    ));
                }
                let all = sub_names(sub)
                    .into_iter()
                    .chain(long_flags(sub))
                    .chain(global_flags.iter().cloned())
                    .collect::<Vec<_>>()
                    .join(" ");
                out.push_str(&format!("\t\t{sname}:*) COMPREPLY=( $(compgen -W \"{all}\" -- \"$cur\") ) ;;\n"));
            }
            let top = top_subs.iter().chain(&search_flags).chain(&global_flags).cloned().collect::<Vec<_>>().join(" ");
            out.push_str(&format!(
                "\t\t*) COMPREPLY=( $(compgen -W \"{top}\" -- \"$cur\") ) ;;\n\tesac\n}}\ncomplete -F _threadgrep threadgrep\n"
            ));
            out
        }
        Shell::Zsh => {
            let mut out = String::from("#compdef threadgrep\n\n_threadgrep() {\n  local -a commands\n  commands=(\n");
            for sub in root.get_subcommands() {
                let about = sub.get_about().map(|s| s.to_string()).unwrap_or_default().replace('\'', "'\\''");
                out.push_str(&format!("    '{}:{}'\n", sub.get_name(), about));
            }
            out.push_str("  )\n  _arguments -C \\\n");
            for arg in root.get_arguments() {
                if let Some(long) = arg.get_long() {
                    let help = arg.get_help().map(|s| s.to_string()).unwrap_or_default().replace('\'', "'\\''");
                    if long == "profile" {
                        out.push_str(&format!("    '--{long}[{help}]:profile:({profiles})' \\\n"));
                    } else {
                        let vals: Vec<String> =
                            arg.get_possible_values().iter().map(|v| v.get_name().to_owned()).collect();
                        if !vals.is_empty() {
                            out.push_str(&format!("    '--{long}[{help}]:value:({})' \\\n", vals.join(" ")));
                        } else {
                            out.push_str(&format!("    '--{long}[{help}]' \\\n"));
                        }
                    }
                }
            }
            out.push_str("    '1:command:->cmd' \\\n    '*::arg:->args'\n");
            out.push_str("  case $state in\n    cmd) _describe 'command' commands ;;\n    args)\n");
            // Here `words` begins with the command.
            out.push_str("      local w sub=\"\"\n      for w in \"${(@)words[2,CURRENT-1]}\"; do\n");
            out.push_str("        [[ -z $sub ]] && case \"$line[1]:$w\" in\n");
            out.push_str(&format!("          {both_words}) sub=$w ;;\n"));
            out.push_str("        esac\n      done\n      case \"$line[1]:$sub\" in\n");
            let mut offer = |name: &str, second: &str, words: Vec<String>| {
                // `_values` without any is an error.
                if !words.is_empty() {
                    out.push_str(&format!("        {name}:{second}) _values 'options' {} ;;\n", words.join(" ")));
                } else {
                    out.push_str(&format!("        {name}:{second}) ;;\n"));
                }
            };
            for sub in root.get_subcommands() {
                for nested in sub.get_subcommands() {
                    offer(sub.get_name(), nested.get_name(), long_flags(nested));
                }
                offer(sub.get_name(), "*", sub_names(sub).into_iter().chain(long_flags(sub)).collect());
            }
            out.push_str("      esac\n      ;;\n  esac\n}\n\n_threadgrep \"$@\"\n");
            out
        }
        Shell::Fish => {
            let mut out = String::from("# fish completion for threadgrep\n");
            for sub in root.get_subcommands() {
                let about = sub.get_about().map(|s| s.to_string()).unwrap_or_default().replace('\'', "\\'");
                out.push_str(&format!(
                    "complete -c threadgrep -n '__fish_use_subcommand' -a '{}' -d '{}'\n",
                    sub.get_name(),
                    about
                ));
                let seconds = sub_names(sub).join(" ");
                for nested in sub.get_subcommands() {
                    let nabout = nested.get_about().map(|s| s.to_string()).unwrap_or_default().replace('\'', "\\'");
                    out.push_str(&format!(
                        "complete -c threadgrep -n '__fish_seen_subcommand_from {}; and not \
                         __fish_seen_subcommand_from {seconds}' -a '{}' -d '{nabout}'\n",
                        sub.get_name(),
                        nested.get_name(),
                    ));
                    for arg in nested.get_arguments() {
                        if let Some(long) = arg.get_long() {
                            let help = arg.get_help().map(|s| s.to_string()).unwrap_or_default().replace('\'', "\\'");
                            out.push_str(&format!(
                                "complete -c threadgrep -n '__fish_seen_subcommand_from {}' -l {long} -d '{help}'\n",
                                nested.get_name()
                            ));
                        }
                    }
                }
                for arg in sub.get_arguments() {
                    if let Some(long) = arg.get_long() {
                        let help = arg.get_help().map(|s| s.to_string()).unwrap_or_default().replace('\'', "\\'");
                        let vals: Vec<String> =
                            arg.get_possible_values().iter().map(|v| v.get_name().to_owned()).collect();
                        let vals_flag =
                            if vals.is_empty() { String::new() } else { format!(" -xa '{}'", vals.join(" ")) };
                        let cond = if sub.get_name() == "search" {
                            String::new()
                        } else {
                            format!(" -n '__fish_seen_subcommand_from {}'", sub.get_name())
                        };
                        out.push_str(&format!("complete -c threadgrep{cond} -l {long}{vals_flag} -d '{help}'\n"));
                    }
                }
            }
            for arg in root.get_arguments() {
                if let Some(long) = arg.get_long() {
                    let help = arg.get_help().map(|s| s.to_string()).unwrap_or_default().replace('\'', "\\'");
                    let vals: Vec<String> = if long == "profile" {
                        config::BUILTIN_PROFILES.iter().map(|(n, _)| (*n).to_owned()).collect()
                    } else {
                        arg.get_possible_values().iter().map(|v| v.get_name().to_owned()).collect()
                    };
                    let vals_flag = if vals.is_empty() { String::new() } else { format!(" -xa '{}'", vals.join(" ")) };
                    out.push_str(&format!("complete -c threadgrep -l {long}{vals_flag} -d '{help}'\n"));
                }
            }
            out.push_str("complete -c threadgrep -n '__fish_seen_subcommand_from completions' -xa 'bash zsh fish'\n");
            out
        }
    }
}

/// Makes `.` and paths such as `../shop` absolute. `shop` stays a bare name.
fn whole_paths(folders: &[String]) -> Result<Vec<String>, String> {
    let whole = |f: &String| {
        if !matches!(f.split('/').next(), Some("." | "..")) {
            return Ok(f.clone());
        }
        let here = std::env::current_dir().map_err(|e| format!("{f}: {e}"))?;
        let full = crate::policy::resolve(&here.join(f)).ok_or_else(|| format!("{f}: there is no such folder"))?;
        Ok(full.to_string_lossy().into_owned())
    };
    folders.iter().map(whole).collect()
}

fn context(settings: &Settings, env: &Env) -> Ctx {
    let limit = settings.search.timeout_seconds;
    let deadline = (limit > 0).then(|| Instant::now() + Duration::from_secs(limit));
    let mut ctx = Ctx::new(env.clone(), deadline);
    ctx.max_line = settings.limits.line_mb << 20;
    ctx.max_unpacked = settings.limits.unpacked_mb << 20;
    ctx.threads = settings.search.workers();
    ctx
}

/// The computers to ask: whether this one is among them, and the others.
fn places<'a>(settings: &'a Settings, asked: &[String], local: bool) -> Result<(bool, Vec<&'a Host>), String> {
    if !asked.is_empty() {
        let mut hosts = Vec::new();
        let mut here = false;
        for name in asked {
            if settings.is_here(name) {
                here = true;
            } else {
                let host = settings.hosts.iter().find(|h| h.name == *name);
                hosts.push(host.ok_or_else(|| {
                    let known: Vec<_> = settings.hosts.iter().map(|h| h.name.as_str()).collect();
                    if known.is_empty() {
                        format!("--host {name}: add a [[hosts]] entry to the config. See `threadgrep config example`")
                    } else {
                        format!("--host {name}: not in the config. Known: {}", known.join(", "))
                    }
                })?);
            }
        }
        return Ok((here, hosts));
    }
    // One config file can serve all computers: each skips its own entry.
    let others = settings.hosts.iter().filter(|h| h.enabled && !settings.is_here(&h.name));
    Ok((true, if local { vec![] } else { others.collect() }))
}

fn search(a: &SearchArgs, loaded: &Loaded, env: &Env, config: Option<&str>) -> Result<(u8, String), String> {
    let settings = &loaded.settings;
    let plan = loaded.plan_search(&a.queries, env)?;
    crate::engine::check(&plan.request)?;
    let wire = Request { version: VERSION, rules: None, search: Some(plan.request.clone()), show: None };
    // Another computer can have a source of its own, and judges the name itself.
    let (known, unknown): (Vec<_>, Vec<_>) =
        plan.request.sources.iter().cloned().partition(|id| settings.is_source(id));
    let unknown = unknown.first().map(|id| settings.suggest_source(id));
    if let (true, Some(why)) = (plan.remotes.is_empty(), &unknown) {
        return Err(format!("--source: {why}"));
    }
    let pairs: Vec<(&Host, &Request)> = plan.remotes.iter().map(|h| (h, &wire)).collect();
    let (own, others) = std::thread::scope(|scope| {
        let others = scope.spawn(|| remote::ask_each(settings, env, &pairs));
        let own = plan.local_name.as_ref().map(|_| {
            let mut ctx = context(settings, env);
            ctx.index = Index::start(&settings.index.folder, settings, &ctx);
            // An empty list would mean every source.
            match unknown {
                Some(why) if known.is_empty() => Err(Failure::new(Code::Refused, why)),
                _ => {
                    let engine = Engine { settings, policy: &Policy::default(), ctx: &ctx };
                    let found = engine.search(&SearchRequest { sources: known, ..plan.request.clone() });
                    engine.keep_index();
                    found
                }
            }
        });
        let failed = |_| {
            plan.remotes.iter().map(|_| Err(Failure::new(Code::Broken, "threadgrep failed while asking it"))).collect()
        };
        (own, others.join().unwrap_or_else(failed))
    });
    let mut reports = Vec::new();
    let mut all: Vec<Placed> = Vec::new();
    let mut hit_pool = false;
    let local_name = plan.local_name.as_deref().unwrap_or(settings.shown_name());
    let answers = own.into_iter().map(|r| (local_name, false, r)).chain(
        plan.remotes
            .iter()
            .zip(others)
            .map(|(h, r)| (h.name.as_str(), true, r.and_then(|r| r.search.ok_or_else(empty)))),
    );
    for (host, remote, answer) in answers {
        match answer {
            Ok(mut answer) => {
                // Another computer has its own settings. Here nobody wants weak results.
                if settings.loose.below == 0 {
                    answer.weak.clear();
                    answer.searched.weak = WeakCoverage::default();
                }
                if plan.global_sort != Sort::Score && answer.conversations.len() >= plan.request.limit {
                    hit_pool = true;
                }
                reports.push(HostReport {
                    host: host.into(),
                    ok: true,
                    reason: None,
                    code: None,
                    warnings: vec![],
                    coverage: Some(answer.searched.clone()),
                });
                all.extend(answer.marked().map(|found| Placed { host: host.into(), remote, found }));
            }
            // A bad request is wrong everywhere. Say so once, as a usage error.
            Err(e) if e.code == Code::BadRequest && !remote => return Err(e.message),
            Err(e) => reports.push(HostReport {
                host: host.into(),
                ok: false,
                reason: Some(e.message),
                code: Some(e.code),
                warnings: e.warnings,
                coverage: None,
            }),
        }
    }
    let mut found = join_hosts_for(all, plan.global_sort, |p: &Placed| (&p.found, p.remote));
    // Each computer keeps to the limit by itself. Together they must too.
    let mut weak = 0;
    found.retain(|p| {
        weak += usize::from(p.found.weak);
        !p.found.weak || weak <= settings.loose.limit
    });
    found.truncate(plan.global_limit);
    let code = if !reports.iter().any(|r| r.ok) {
        NOTHING
    } else if found.is_empty() {
        NO_HITS
    } else {
        HITS
    };
    let sorted = (plan.global_sort != Sort::Score).then_some(SortedPool {
        by: plan.global_sort,
        pool: plan.request.limit,
        full: hit_pool,
    });
    let results =
        Results { version: JSON_VERSION, queries: a.queries.clone(), sorted, conversations: found, hosts: reports };
    let problems = output::host_problems(&results.hosts);
    if !problems.is_empty() {
        eprint!("{problems}");
    }
    if settings.output.format != Format::Json
        && !output::has_coverage_footer(settings)
        && let Some(note) = output::pool_note(&results)
    {
        eprint!("{note}");
    }
    Ok((code, output::results(&results, settings, config)))
}

fn recent(loaded: &Loaded, env: &Env, config: Option<&str>) -> Result<(u8, String), String> {
    let settings = &loaded.settings;
    let s = &settings.search;
    if let Some(bad) = s.only_sources.iter().find(|id| !settings.is_source(id)) {
        return Err(format!("--source: {}", settings.suggest_source(bad)));
    }
    let plan = loaded.plan_search(&[], env)?;
    let local_name = settings.shown_name();
    let ctx = context(settings, env);
    let answer = Engine { settings, policy: &Policy::default(), ctx: &ctx }.recent(&plan.request, plan.global_sort);
    let mut found = Vec::new();
    let report = match answer {
        Ok(ans) => {
            found.extend(ans.conversations.into_iter().map(|f| Placed {
                host: local_name.to_owned(),
                remote: false,
                found: f,
            }));
            HostReport {
                host: local_name.to_owned(),
                ok: true,
                reason: None,
                code: None,
                warnings: vec![],
                coverage: Some(ans.searched),
            }
        }
        Err(e) if e.code == Code::BadRequest => return Err(e.message),
        Err(e) => HostReport {
            host: local_name.to_owned(),
            ok: false,
            reason: Some(e.message),
            code: Some(e.code),
            warnings: e.warnings,
            coverage: None,
        },
    };
    let code = if !report.ok {
        NOTHING
    } else if found.is_empty() {
        NO_HITS
    } else {
        HITS
    };
    let results =
        Results { version: JSON_VERSION, queries: vec![], sorted: None, conversations: found, hosts: vec![report] };
    let problems = output::host_problems(&results.hosts);
    if !problems.is_empty() {
        eprint!("{problems}");
    }
    Ok((code, output::results(&results, settings, config)))
}

fn empty() -> Failure {
    Failure::new(Code::Broken, "the answer has no result in it")
}

/// Finds the full reference for an id or the start of one (`abc1` or `claude:abc1`, with or
/// without `@message`) among the conversations here that the settings do not leave out.
/// The outer error lists the choices, one on each line.
fn resolve_reference(reference: &str, settings: &Settings, ctx: &Ctx) -> Result<Result<String, Failure>, String> {
    // An id can contain an @, so both readings are tried, as `Engine::show` does.
    let split = reference.rsplit_once('@').map(|(name, message)| (name, Some(message)));
    let readings: Vec<_> = [(reference, None)]
        .into_iter()
        .chain(split)
        .map(|(name, message)| {
            let (source, id) = name.split_once(':').map_or((None, name), |(source, id)| (Some(source), id));
            (source, id, message)
        })
        .filter(|(_, id, _)| !id.is_empty())
        .collect();
    if readings.is_empty() {
        let why = "write the conversation as source:id or source:id@message";
        return Ok(Err(Failure::new(Code::BadRequest, why)));
    }
    let s = &settings.search;
    let ask = sources::Ask { hidden: s.hidden, subagents: s.subagents, ..sources::Ask::default() };
    let engine = Engine { settings, policy: &Policy::default(), ctx };
    let all = engine.sources();
    let (mut exact, mut prefix) = (BTreeMap::new(), BTreeMap::new());
    // Without a source in one of the readings, all of them count.
    let only: Option<Vec<String>> = readings.iter().map(|(source, ..)| source.map(str::to_owned)).collect();
    for (i, unit) in &engine.jobs(&all, &only.unwrap_or_default(), s.archived, &[]) {
        let adapter = &*all[*i].adapter;
        if ctx.expired() {
            break;
        }
        sources::read(adapter, unit, &ask, ctx, &mut |conv| {
            let archived = conv.archived || unit.place == sources::Place::Archive;
            let is_left_out = match s.archived {
                Archived::Include => false,
                Archived::Exclude => archived,
                Archived::Only => !archived,
            };
            if conv.gone || is_left_out || !s.subagents && (conv.subagent || conv.driven) {
                return;
            }
            for (source, id, message) in &readings {
                if source.is_some_and(|s| s != adapter.id()) || !conv.id.starts_with(id) {
                    continue;
                }
                let title = conv
                    .title
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| conv.messages.iter().find(|m| !m.hidden).map(|m| m.text.as_str()))
                    .unwrap_or("");
                let label = crate::text::shorten(&crate::text::clean_line(title), 60);
                let full = conv.key() + &message.map(|m| format!("@{m}")).unwrap_or_default();
                let list = if conv.id == *id { &mut exact } else { &mut prefix };
                list.entry(full).or_insert(label);
                // The start of this id has the @, so what follows it is no message.
                break;
            }
        });
    }
    // What was not read can hold another one, or a better one.
    if ctx.was_stopped() {
        let why = "the time limit passed before every conversation was compared with this id. \
                   Write the whole source:id, or raise search.timeout_seconds";
        return Ok(Err(Failure::new(Code::Broken, why)));
    }
    let mut found = if exact.is_empty() { prefix } else { exact };
    if found.len() > 1 {
        let what = crate::text::clean_line(reference);
        let mut lines = vec![format!("\"{what}\" matches {} conversations. Choose one:", found.len())];
        lines.extend(found.iter().take(20).map(|(full, title)| {
            let line = format!("  {}  {title}", output::reference(full));
            line.trim_end().to_owned()
        }));
        return Err(lines.join("\n"));
    }
    Ok(found.pop_first().map(|(full, _)| full).ok_or_else(|| {
        let why = "no visible conversation has this id. Write source:id to read one that your settings leave out";
        Failure::new(Code::BadRequest, why)
    }))
}

fn fetch_show(
    reference: &str,
    host: &[String],
    around: usize,
    settings: &Settings,
    env: &Env,
) -> Result<(String, bool, Result<crate::protocol::ShowAnswer, Failure>), String> {
    let (_, hosts) = places(settings, host, true)?;
    let mut resolved = reference.to_owned();
    if hosts.is_empty() && !reference.contains(':') {
        match resolve_reference(reference, settings, &context(settings, env))? {
            Ok(full) => resolved = full,
            Err(e) => return Ok((settings.shown_name().to_owned(), false, Err(e))),
        }
    }
    let make_req = |r: String| ShowRequest {
        reference: r,
        before: around,
        after: around,
        hidden: settings.search.hidden,
        seconds: None,
        archives: vec![],
    };
    match hosts.first() {
        Some(h) => {
            let wire = Request { version: VERSION, rules: None, search: None, show: Some(make_req(resolved)) };
            let answer = remote::ask(settings, env, h, &wire).and_then(|r| r.show.ok_or_else(empty));
            Ok((h.name.clone(), true, answer))
        }
        None => {
            let ctx = context(settings, env);
            let engine = Engine { settings, policy: &Policy::default(), ctx: &ctx };
            let mut answer = engine.show(&make_req(resolved.clone()));
            if let Err(ref e) = answer
                && e.code == Code::NotFound
                && resolved == reference
                && reference.contains(':')
            {
                match resolve_reference(reference, settings, &context(settings, env))? {
                    Ok(full) => answer = engine.show(&make_req(full)),
                    Err(e) if e.code == Code::Broken => answer = Err(e),
                    // The first answer says it better.
                    Err(_) => {}
                }
            }
            Ok((settings.shown_name().to_owned(), false, answer))
        }
    }
}

fn show(a: &ShowArgs, settings: &Settings, env: &Env) -> Result<(u8, String), String> {
    let (name, is_remote, answer) =
        fetch_show(&a.reference, a.host.as_slice(), settings.output.context, settings, env)?;
    match answer {
        Ok(shown) => Ok((HITS, output::shown(&name, is_remote, &shown, settings))),
        Err(e) => {
            eprintln!("threadgrep: {name}: {}", crate::text::clean_line(&e.message));
            let code = match e.code {
                Code::NotFound => NO_HITS,
                Code::BadRequest => USAGE,
                _ => NOTHING,
            };
            Ok((code, String::new()))
        }
    }
}

fn resume_cmd(a: &ResumeArgs, settings: &Settings, env: &Env) -> Result<(u8, String), String> {
    let (name, is_remote, answer) = fetch_show(&a.reference, a.host.as_slice(), 0, settings, env)?;
    let shown = match answer {
        Ok(shown) => shown,
        Err(e) => {
            eprintln!("threadgrep: {name}: {}", crate::text::clean_line(&e.message));
            let code = match e.code {
                Code::NotFound => NO_HITS,
                Code::BadRequest => USAGE,
                _ => NOTHING,
            };
            return Ok((code, String::new()));
        }
    };
    let Some(resume) = shown.resume else {
        return Err("this conversation has no resume command".into());
    };
    if a.print || is_remote {
        let Some(cmd) = output::command(&resume) else {
            return Err("this conversation has no printable resume command".into());
        };
        if let Some(file) = shown.unpack.as_deref() {
            eprintln!("threadgrep: unpack {} before running this command", crate::text::clean_line(file));
        }
        return Ok((HITS, format!("{cmd}\n")));
    }
    if shown.unpack.is_some() {
        return Err("cannot run resume directly on a compressed transcript; unpack it first (use --print)".into());
    }
    let Some((prog, args)) = resume.argv.split_first() else {
        return Err("the resume command is empty".into());
    };
    if prog.is_empty() || prog.contains('\0') || args.iter().any(|x| x.contains('\0')) {
        return Err("the resume command contains an invalid argument".into());
    }
    // Never pass transcript text to a shell: invoke argv directly.
    let mut cmd = std::process::Command::new(prog);
    cmd.args(args);
    if let Some(folder) = &resume.folder {
        let dir = std::path::Path::new(folder);
        if !dir.is_dir() {
            return Err(format!("resume folder does not exist: {}", crate::text::clean_line(folder)));
        }
        cmd.current_dir(dir);
    }
    for (k, v) in &resume.env {
        let may_start = |c: char| c.is_ascii_alphabetic() || c == '_';
        if k.starts_with(may_start) && k.chars().all(|c| may_start(c) || c.is_ascii_digit()) && !v.contains('\0') {
            cmd.env(k, v);
        }
    }
    let status = cmd.status().map_err(|e| format!("cannot start {}: {e}", crate::text::clean_line(prog)))?;
    let code = status.code().unwrap_or(1).clamp(0, 255) as u8;
    Ok((code, String::new()))
}

fn claude_cleanup_notes(found: &[crate::engine::Inventory]) -> Vec<String> {
    let mut notes = Vec::new();
    let Some(claude) = found.iter().find(|i| i.source == "claude" && i.enabled && i.files > 0) else {
        return notes;
    };
    let mut seen = std::collections::HashSet::new();
    for root in &claude.roots {
        let canon = std::fs::canonicalize(root).unwrap_or_else(|_| std::path::PathBuf::from(root));
        if !seen.insert(canon) {
            continue;
        }
        let settings_path = std::path::Path::new(root).join("settings.json");
        let parsed = match crate::lines::small_regular_file(&settings_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => Some(v.get("cleanupPeriodDays").cloned()),
                Err(_) => None,
            },
        };
        let Some(days_val) = parsed else {
            continue;
        };
        match days_val {
            None => notes.push(format!(
                "Claude Code deletes sessions older than 30 days by default ({}). To keep them longer, add \"cleanupPeriodDays\": 99999 to that file.",
                settings_path.display()
            )),
            Some(v) if v.as_u64().is_some_and(|n| (1..=90).contains(&n)) => {
                let n = v.as_u64().unwrap();
                notes.push(format!(
                    "Claude Code is set to delete sessions after {n} days ({}). To keep them longer, raise \"cleanupPeriodDays\" in that file.",
                    settings_path.display()
                ));
            }
            _ => {}
        }
    }
    notes
}

/// What was not deleted. A name can hold anything, so it is quoted.
fn stays(names: &[String]) -> String {
    const SHOWN: usize = 5;
    let some: Vec<String> = names.iter().take(SHOWN).map(|n| format!("{n:?}")).collect();
    match names.len() {
        0 => String::new(),
        n if n > SHOWN => {
            format!(". Not deleted, because threadgrep did not make it: {} and {} more", some.join(", "), n - SHOWN)
        }
        _ => format!(". Not deleted, because threadgrep did not make it: {}", some.join(", ")),
    }
}

/// The index of the user's own searches and the one of `serve`.
fn index(action: IndexAction, settings: &Settings, env: &Env) -> (u8, String) {
    let (mut code, mut out) = (0, String::new());
    for (name, folder) in [("index.folder", &settings.index.folder), ("serve.index", &settings.serve.index)] {
        if folder.is_empty() {
            out.push_str(&format!("{name}: off\n"));
            continue;
        }
        let mut ctx = context(settings, env);
        // This is not a search, so its time limit does not count.
        ctx.deadline = None;
        let done = match action {
            IndexAction::State => Ok(vec![]),
            IndexAction::Delete => Index::delete(folder, settings, &ctx),
            IndexAction::Build => Index::open(folder, settings, &ctx).map(Arc::new).and_then(|made| {
                ctx.index = Some(made.clone());
                let engine = Engine { settings, policy: &Policy::default(), ctx: &ctx };
                engine.build_index(&made, name == "index.folder").map(|()| vec![]).map_err(|e| e.to_string())
            }),
        };
        let left = done.as_ref().map_or(String::new(), |names| stays(names));
        let state = done.and_then(|_| Index::status(folder, settings, &ctx)).map(|s| match s.holds {
            Some((files, bytes, at)) => {
                let (file, kb) = (s.file.display(), bytes.div_ceil(1024));
                format!("{file}: {files} transcripts, {kb} KB, written {}", time::minute(at))
            }
            None if s.is_taken => {
                // After that command, it is known that it did not help.
                let advice = match action {
                    IndexAction::Delete => "",
                    _ => ". To delete it, run `threadgrep index delete`",
                };
                let file = s.file.display();
                format!("{file}: no index that this program can use, and something else is in its place{advice}")
            }
            None => format!("{}: no index that this program can use", s.file.display()),
        });
        code = if state.is_err() { NOTHING } else { code };
        out.push_str(&format!(
            "{name}: {}{left}\n",
            state.unwrap_or_else(|why| format!("{folder}/{}: {why}", crate::index::OWN))
        ));
    }
    (code, out)
}

fn survey(settings: &Settings, env: &Env) -> (u8, String) {
    let ctx = context(settings, env);
    let found = Engine { settings, policy: &Policy::default(), ctx: &ctx }.inventory();
    let notes = claude_cleanup_notes(&found);
    let mut unreadable: Vec<(String, String, String)> = Vec::new();
    for adapter in sources::builtin() {
        for (path, why) in adapter.unreadable(env) {
            unreadable.push((adapter.label().to_owned(), path.display().to_string(), why));
        }
    }
    for (name, path) in sources::without_adapter(env) {
        unreadable.push((
            name.into(),
            path.display().to_string(),
            "has no published format, so there is no adapter".into(),
        ));
    }
    let code = if found.iter().any(|i| i.files > 0) { HITS } else { NOTHING };
    let survey = Survey {
        version: JSON_VERSION,
        sources: found,
        unreadable,
        warnings: ctx.warnings(),
        hosts: settings.hosts.iter().filter(|h| !settings.is_here(&h.name)).map(|h| h.name.clone()).collect(),
        notes,
    };
    (code, output::survey(&survey, settings))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The conversation that was read until then is not the only one that can be meant.
    #[test]
    fn an_id_is_not_resolved_when_the_time_ends_the_scan() {
        let home = tempfile::tempdir().unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        let folder = home.path().join(".claude/projects/p");
        std::fs::create_dir_all(&folder).unwrap();
        let line = |text: &str| {
            let message = serde_json::json!({"role": "user", "content": [{"type": "text", "text": text}]});
            format!("{}\n", serde_json::json!({"type": "user", "cwd": "/w", "message": message}))
        };
        std::fs::write(folder.join("abc1.jsonl"), line("lantern").repeat(100_000)).unwrap();
        std::fs::write(folder.join("abc2.jsonl"), line("roses")).unwrap();
        let settings = Settings::default();
        let resolve = |time: Option<Duration>| {
            let ctx = Ctx::new(env.clone(), time.map(|t| Instant::now() + t));
            resolve_reference("abc", &settings, &ctx)
        };
        assert!(resolve(None).unwrap_err().contains("claude:abc2"));
        for time in [0, 30] {
            let failure = resolve(Some(Duration::from_millis(time))).unwrap().unwrap_err();
            assert!(failure.code == Code::Broken && failure.message.contains("time limit"), "{failure:?}");
        }
    }

    #[test]
    fn the_command_line_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    /// Without it, the word after such a flag would be taken for the command.
    #[test]
    fn every_flag_of_all_commands_is_known_in_front_of_one() {
        use clap::{ArgAction, CommandFactory};
        for arg in Cli::command().get_arguments() {
            let flag = format!("--{}", arg.get_long().unwrap());
            let takes_one = matches!(arg.get_action(), ArgAction::Set | ArgAction::Append);
            assert_eq!(global(&flag), if takes_one { 2 } else { 1 }, "{flag}");
            assert_eq!(global(&format!("{flag}=x")), usize::from(takes_one), "{flag}=x");
        }
    }

    #[test]
    fn an_unknown_host_explains_how_to_add_the_first_one() {
        let settings = Settings::default();
        let error = places(&settings, &["desktop".into()], false).unwrap_err();
        assert!(error.contains("[[hosts]]") && error.contains("threadgrep config example"), "{error}");
        let settings: Settings = toml::from_str("[[hosts]]\nname = \"laptop\"").unwrap();
        let error = places(&settings, &["desktop".into()], false).unwrap_err();
        assert!(error.contains("Known: laptop"), "{error}");
    }

    #[test]
    fn an_empty_search_points_to_sources_without_changing_json() {
        let home = tempfile::tempdir().unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        let search = |json| {
            let mut cli = Cli::try_parse_from(["threadgrep", "search", "cart"]).unwrap();
            cli.global.json = json;
            run(cli, env.clone()).unwrap()
        };
        let (code, text) = search(false);
        assert_eq!(code, NOTHING);
        assert!(text.contains("threadgrep sources"), "{text}");
        let (code, text) = search(true);
        assert_eq!(code, NOTHING);
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["hosts"][0]["code"], "nothing_to_search");
        assert!(!text.contains("threadgrep sources"));
    }

    #[test]
    fn the_json_lines_example_finds_the_documented_hit() {
        let guide = include_str!("../docs/custom-sources.md");
        let example = |start| guide.split_once(start).unwrap().1.split_once("```").unwrap().0;
        let home = tempfile::tempdir().unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        let config = config::default_path(&env);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(config, example("```toml\n")).unwrap();
        let chats = env.home.join(".notes/chats");
        std::fs::create_dir_all(&chats).unwrap();
        std::fs::write(chats.join("first.jsonl"), example("```json\n")).unwrap();
        let args = ["threadgrep", "search", "--source", "notes", "cart empty"];
        let (code, text) = run(Cli::try_parse_from(args).unwrap(), env).unwrap();
        assert_eq!(code, HITS, "{text}");
        assert!(text.contains("threadgrep show notes:first@1"), "{text}");
    }

    #[test]
    fn the_read_command_keeps_the_config_and_hidden_messages() {
        let home = tempfile::tempdir().unwrap();
        let env = Env { home: home.path().to_owned(), ..Env::default() };
        std::fs::write(
            env.home.join("my  notes.toml"),
            r#"[custom.notes]
kind = "jsonl"
roots = ["~/chats"]
fields = { text = "text", role = "role" }"#,
        )
        .unwrap();
        std::fs::create_dir(env.home.join("chats")).unwrap();
        std::fs::write(
            env.home.join("chats/first  chat.jsonl"),
            r#"{"role":"user","text":"basket"}
{"role":"tool","text":"dandelions"}"#,
        )
        .unwrap();
        let args = ["threadgrep", "search", "--config", "~/my  notes.toml", "--include-hidden", "dandelions"];
        let (code, text) = run(Cli::try_parse_from(args).unwrap(), env.clone()).unwrap();
        assert_eq!(code, HITS, "{text}");
        let read = text.lines().find_map(|line| line.trim().strip_prefix("read: ")).unwrap();
        let cli = Cli::try_parse_from(sources::template::words(read).unwrap()).unwrap();
        let (code, text) = run(cli, env).unwrap();
        assert_eq!(code, HITS);
        assert!(text.contains("dandelions"));
    }

    #[test]
    fn a_wording_alone_means_search() {
        let run = |args: &[&str]| {
            with_default_command(std::iter::once("t").chain(args.iter().copied()).map(String::from).collect()).join(" ")
        };
        assert_eq!(run(&["two words"]), "t search two words");
        assert_eq!(run(&["--json", "--set", "a=b", "x"]), "t --json --set a=b search x");
        assert_eq!(run(&["--days", "3", "x"]), "t search --days 3 x");
        assert_eq!(run(&["show", "x"]), "t show x");
        assert_eq!(run(&["--help"]), "t --help");
        assert_eq!(run(&[]), "t");
    }

    /// People search for this word, and could do so before there was a command with this name.
    #[test]
    fn index_is_a_word_to_search_for() {
        let is_search = |args: &str| {
            let given = || std::iter::once("t").chain(args.split_whitespace()).map(String::from).collect::<Vec<_>>();
            let with = with_default_command(given());
            (with != given()).then(|| assert!(with.contains(&"search".to_owned()), "{with:?}")).is_some()
        };
        for args in [
            "index",
            "--json index",
            "index --json",
            "index --days 3",
            "--days 3 index build",
            "index of the shop",
            "index state of the shop",
            "index build --days 3",
            "index build state",
            "index rebuild",
            "index help me",
            "index --set build",
        ] {
            assert!(is_search(args), "{args}");
        }
        for args in [
            "index build",
            "index state",
            "index delete",
            "index help",
            "index help build",
            "index --help",
            "index -h",
            "index build --help",
            "--json index state",
            "--set a=b index --config c --color=never state --json",
        ] {
            assert!(!is_search(args), "{args}");
            assert!(!matches!(
                Cli::try_parse_from(std::iter::once("t").chain(args.split_whitespace())),
                Err(e) if e.use_stderr()
            ));
        }
    }
}
