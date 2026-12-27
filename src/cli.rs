//! The command line.

use crate::config::{self, Archived, Color, Format, Host, Loaded, Override, RoleFilter, Settings};
use crate::context::{Ctx, Env};
use crate::engine::{Engine, join_hosts};
use crate::exclude::Exclusions;
use crate::logins::Logins;
use crate::output::{self, HostReport, JSON_VERSION, Placed, Results, Survey};
use crate::policy::Policy;
use crate::protocol::{Code, Failure, Request, SearchRequest, ShowRequest, VERSION};
use crate::{gate, remote, serve, sources, time};
use clap::{Args, Parser, Subcommand};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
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
    /// Change any setting for this run, for example --set scoring.typos=false
    #[arg(long = "set", global = true, value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// Print JSON for search, show or sources
    #[arg(long, global = true)]
    json: bool,
    /// Colour the text
    #[arg(long, global = true, value_name = "WHEN")]
    color: Option<Color>,
}

#[derive(Subcommand)]
enum Command {
    /// Find conversations. Give several wordings of one topic for better results
    Search(SearchArgs),
    /// Print the messages around a hit
    Show(ShowArgs),
    /// Say what can be searched on this computer and what cannot be read
    #[command(alias = "doctor")]
    Sources,
    /// Check, print or explain the settings
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Answer one JSON request on stdin. For ssh; see docs/security.md
    Serve(ServeArgs),
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Check the config file, the environment and the flags
    Check,
    /// Print every setting with its value and where it comes from
    Show,
    /// Print a commented example config
    Example,
}

#[derive(Args)]
struct SearchArgs {
    /// Wordings of the topic, each in quotes
    #[arg(required = true, value_name = "WORDING")]
    queries: Vec<String>,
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
    /// Only messages from this UTC date or time on, for example 2030-01-31
    #[arg(long, value_name = "DATE", value_parser = date)]
    since: Option<i64>,
    /// Include this UTC date. With a time, stop just before it
    #[arg(long, value_name = "DATE", value_parser = last_day)]
    until: Option<i64>,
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

fn date(text: &str) -> Result<i64, String> {
    time::parse(text).ok_or_else(|| "write it as 2030-01-31 or 2030-01-31T15:00".into())
}

fn last_day(text: &str) -> Result<i64, String> {
    Ok(date(text)? + if text.trim().len() == 10 { time::DAY_MS } else { 0 })
}

/// Puts `search` in front of a command line that starts with a wording.
fn with_default_command(args: Vec<String>) -> Vec<String> {
    let commands = ["search", "show", "sources", "doctor", "config", "serve", "help"];
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "--config" | "--set" | "--color" => i += 2,
            "--json" => i += 1,
            "-h" | "--help" | "-V" | "--version" => return args,
            a if a.starts_with("--config=") || a.starts_with("--set=") || a.starts_with("--color=") => i += 1,
            a if commands.contains(&a) => return args,
            _ => break,
        }
    }
    let mut args = args;
    if args.len() > 1 {
        args.insert(i.min(args.len()), "search".into());
    }
    args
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

pub fn main() -> ExitCode {
    let args = with_default_command(std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect());
    let (set, configs) = (every("--set", &args), every("--config", &args));
    let cli = match Cli::try_parse_from(args) {
        // One of them would be ignored, with every rule in it.
        Ok(_) if configs.len() > 1 => {
            eprintln!("threadgrep: --config can be given only once, before or after the command");
            return ExitCode::from(USAGE);
        }
        Ok(cli) => Cli { global: Global { set, ..cli.global }, ..cli },
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(if e.use_stderr() { USAGE } else { 0 });
        }
    };
    let (code, text) = run(cli, Env::real()).unwrap_or_else(|why| {
        eprintln!("threadgrep: {why}");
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
    flags.word(global.json.then_some(Format::Json), "output.format", "--json");
    flags.word(global.color, "output.color", "--color");
    Ok(flags)
}

fn run(cli: Cli, env: Env) -> Result<(u8, String), String> {
    let mut flags = flags(&cli.global)?;
    let path = cli.global.config.as_deref();
    let load = |flags: Flags| {
        let mut loaded = config::load(&env, path, &flags.0, true)?;
        if loaded.settings.name.is_empty() {
            loaded.settings.name = "this computer".into();
        }
        Ok::<Loaded, String>(loaded)
    };
    match cli.command {
        Command::Search(a) => {
            flags.on(a.local, "search.local", true, "--local");
            flags.on(a.all_hosts, "search.local", false, "--all-hosts");
            flags.word(a.days.map(i64::from), "search.days", "--days");
            flags.list(&a.source, "search.only_sources", "--source");
            flags.list(&whole_paths(&a.folder)?, "search.folders", "--folder");
            flags.list(&whole_paths(&a.exclude_folder)?, "search.exclude_folders", "--exclude-folder");
            flags.word(a.role, "search.role", "--role");
            flags.word(a.archived, "search.archived", "--archived");
            flags.on(a.subagents, "search.subagents", true, "--subagents");
            flags.on(a.include_hidden, "search.hidden", true, "--include-hidden");
            flags.on(a.include_current, "search.current", true, "--include-current");
            flags.word(a.limit.map(|n| n as i64), "search.limit", "--limit");
            search(&a, &load(flags)?.settings, &env, path)
        }
        Command::Show(a) => {
            flags.word(a.context.map(|n| n as i64), "output.context", "--context");
            flags.on(a.include_hidden, "search.hidden", true, "--include-hidden");
            show(&a, &load(flags)?.settings, &env)
        }
        Command::Sources => Ok(survey(&load(flags)?.settings, &env)),
        Command::Config { action } => match action {
            ConfigAction::Example => Ok((0, config::EXAMPLE.to_owned())),
            ConfigAction::Show => Ok((0, config::load(&env, path, &flags.0, true)?.show())),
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
        },
        Command::Serve(a) => {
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
            // From here on, nothing that the caller can set decides where to look.
            let account = Env::of_account(a.home);
            let loaded = account.clone().ok_or_else(|| "the home folder of this account is not known".to_owned());
            let loaded = loaded.and_then(|own| config::load(&own, path, &flags.0, false));
            let mut own = account.unwrap_or_default();
            if let Ok(l) = &loaded {
                own.keep(&l.settings.serve.variables, &env);
            }
            if let Ok(l) = &loaded
                && a.allow_caller_roots
                && l.settings.serve.is_restricted()
            {
                return Err("--allow-caller-roots cannot be used together with a restriction".into());
            }
            let options =
                serve::Options { allow_caller_roots: a.allow_caller_roots, allow_caller_rules: a.allow_caller_rules };
            Ok((serve::run(loaded, &options, own), String::new()))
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

/// The conversation that this command runs in, as each tool names it.
fn current(env: &Env) -> Vec<String> {
    [("T3CODE_THREAD_ID", "t3code"), ("CLAUDE_CODE_SESSION_ID", "claude"), ("CODEX_THREAD_ID", "codex")]
        .iter()
        .filter_map(|(var, source)| Some(format!("{source}:{}", env.var(var)?)))
        .collect()
}

/// The computers to ask: whether this one is among them, and the others.
fn places<'a>(settings: &'a Settings, asked: &[String], local: bool) -> Result<(bool, Vec<&'a Host>), String> {
    if !asked.is_empty() {
        let mut hosts = Vec::new();
        let mut here = false;
        for name in asked {
            if *name == settings.name {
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
    let others = settings.hosts.iter().filter(|h| h.enabled && h.name != settings.name);
    Ok((true, if local { vec![] } else { others.collect() }))
}

fn search(a: &SearchArgs, settings: &Settings, env: &Env, config: Option<&str>) -> Result<(u8, String), String> {
    let s = &settings.search;
    let mut skip = s.exclude_conversations.clone();
    if !s.current {
        skip.extend(current(env));
    }
    let days = (s.days > 0).then(|| time::now() - i64::from(s.days) * time::DAY_MS);
    let request = SearchRequest {
        queries: a.queries.clone(),
        since: a.since.or(days),
        until: a.until,
        sources: s.only_sources.clone(),
        folders: s.folders.clone(),
        exclude_folders: s.exclude_folders.clone(),
        exclude_conversations: skip,
        role: s.role,
        archived: s.archived,
        subagents: s.subagents,
        hidden: s.hidden,
        limit: s.limit,
        hits: s.hits,
        snippet_chars: settings.output.snippet_chars,
        title_chars: settings.output.title_chars,
        seconds: None,
        scoring: settings.scoring.clone(),
        language: settings.language.clone(),
        archives: vec![],
    };
    let (here, hosts) = places(settings, &a.host, s.local)?;
    crate::engine::check(&request)?;
    let wire = Request { version: VERSION, rules: None, search: Some(request.clone()), show: None };
    // Another computer can have a source of its own, and judges the name itself.
    let (known, unknown): (Vec<_>, Vec<_>) = s.only_sources.iter().cloned().partition(|id| settings.is_source(id));
    let unknown = unknown.first().map(|id| settings.suggest_source(id));
    if let (true, Some(why)) = (hosts.is_empty(), &unknown) {
        return Err(format!("--source: {why}"));
    }
    let (own, others) = std::thread::scope(|scope| {
        let others = scope.spawn(|| remote::ask_all(settings, env, &hosts, &wire));
        let own = here.then(|| {
            let ctx = context(settings, env);
            // An empty list would mean every source.
            match unknown {
                Some(why) if known.is_empty() => Err(Failure::new(Code::Refused, why)),
                _ => Engine { settings, policy: &Policy::default(), ctx: &ctx }
                    .search(&SearchRequest { sources: known, ..request.clone() }),
            }
        });
        let failed =
            |_| hosts.iter().map(|_| Err(Failure::new(Code::Broken, "threadgrep failed while asking it"))).collect();
        (own, others.join().unwrap_or_else(failed))
    });
    let mut reports = Vec::new();
    let mut all: Vec<Placed> = Vec::new();
    let answers = own.into_iter().map(|r| (settings.name.as_str(), false, r)).chain(
        hosts.iter().zip(others).map(|(h, r)| (h.name.as_str(), true, r.and_then(|r| r.search.ok_or_else(empty)))),
    );
    for (host, remote, answer) in answers {
        match answer {
            Ok(answer) => {
                all.extend(answer.conversations.into_iter().map(|found| Placed { host: host.into(), remote, found }));
                reports.push(HostReport {
                    host: host.into(),
                    ok: true,
                    reason: None,
                    code: None,
                    warnings: vec![],
                    coverage: Some(answer.searched),
                });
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
    let mut found = join_hosts(all, |p: &Placed| (&p.found, p.remote));
    found.truncate(s.limit);
    let code = if !reports.iter().any(|r| r.ok) {
        NOTHING
    } else if found.is_empty() {
        NO_HITS
    } else {
        HITS
    };
    let results = Results { version: JSON_VERSION, queries: a.queries.clone(), conversations: found, hosts: reports };
    Ok((code, output::results(&results, settings, config)))
}

fn empty() -> Failure {
    Failure::new(Code::Broken, "the answer has no result in it")
}

fn show(a: &ShowArgs, settings: &Settings, env: &Env) -> Result<(u8, String), String> {
    let around = settings.output.context;
    let request = ShowRequest {
        reference: a.reference.clone(),
        before: around,
        after: around,
        hidden: settings.search.hidden,
        seconds: None,
        archives: vec![],
    };
    let (_, hosts) = places(settings, a.host.as_slice(), true)?;
    let (name, answer) = match hosts.first() {
        Some(host) => {
            let wire = Request { version: VERSION, rules: None, search: None, show: Some(request) };
            let answer = remote::ask(settings, env, host, &wire).and_then(|r| r.show.ok_or_else(empty));
            (host.name.as_str(), answer)
        }
        None => {
            let ctx = context(settings, env);
            let engine = Engine { settings, policy: &Policy::default(), ctx: &ctx };
            (settings.name.as_str(), engine.show(&request))
        }
    };
    match answer {
        Ok(shown) => Ok((HITS, output::shown(name, !hosts.is_empty(), &shown, settings))),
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

fn survey(settings: &Settings, env: &Env) -> (u8, String) {
    let ctx = context(settings, env);
    let found = Engine { settings, policy: &Policy::default(), ctx: &ctx }.inventory();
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
        hosts: settings.hosts.iter().filter(|h| h.name != settings.name).map(|h| h.name.clone()).collect(),
    };
    (code, output::survey(&survey, settings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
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
}
