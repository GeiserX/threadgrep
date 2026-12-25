//! The adapters. Each one turns the files or the database of one tool into
//! [`Conversation`]s. `docs/adding-a-source.md` explains how to write one.

use crate::config::Settings;
use crate::context::{Ctx, Env};
use crate::glob;
use crate::lines::{Line, Lines};
use crate::model::Conversation;
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

mod aider;
mod claude;
mod cline;
mod codex;
mod continue_dev;
mod crush;
pub mod custom;
mod gemini;
mod goose;
mod kimi;
mod opencode;
mod pi;
mod qwen;
mod t3code;
pub mod template;
mod zed;

/// What the caller wants, so that an adapter can skip work. Skipping is
/// optional: the engine applies every filter again.
#[derive(Clone, Debug, Default)]
pub struct Ask {
    /// Also return thinking, tool text and injected instructions.
    pub hidden: bool,
    pub subagents: bool,
    /// Only messages from this time on, in UTC milliseconds.
    pub since: Option<i64>,
    /// Only the conversation with this id.
    pub id: Option<String>,
}

/// One file or database to read.
#[derive(Clone, Debug)]
pub struct Unit {
    pub path: PathBuf,
    /// The root it was found under, as written.
    pub root: PathBuf,
    pub place: Place,
    pub size: u64,
    /// When the system last saw the file change, in UTC milliseconds.
    pub changed: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Where the tool keeps its data by default.
    Default,
    /// A further root from the config.
    Extra,
    /// An archive folder from the config.
    Archive,
}

/// One tool drives another. The other tool's own record is then the same
/// conversation.
#[derive(Clone, Debug)]
pub struct Link {
    /// The other tool's conversation, as `source:id`.
    pub inner: String,
    /// The conversation of this tool, as `source:id`.
    /// Empty when the policy hides that conversation.
    pub outer: String,
    pub title: Option<String>,
    pub folder: Option<String>,
    pub archived: bool,
    pub subagent: bool,
    /// Marks of the user turns that no person typed. The inner tool cannot
    /// know this: to it, they came from the user.
    pub not_typed: std::sync::Arc<HashSet<u64>>,
}

/// A mark for comparing one message in two records, which can differ in
/// spacing and in what follows a long text.
pub fn mark(text: &str) -> u64 {
    fnv(text.chars().filter(|c| c.is_alphanumeric()).take(200))
}

/// FNV-1a. Two computers compare these, so it must be the same in every build.
fn fnv(text: impl Iterator<Item = char>) -> u64 {
    text.fold(0xcbf2_9ce4_8422_2325, |hash, c| (hash ^ u64::from(u32::from(c))).wrapping_mul(0x0100_0000_01b3))
}

pub trait Adapter: Send + Sync {
    /// The name in commands, config and references. Never change it later.
    fn id(&self) -> &str;

    /// The tool's own name.
    fn label(&self) -> &str;

    /// Folders where the tool keeps its data. They need not exist.
    fn default_roots(&self, env: &Env) -> Vec<PathBuf>;

    /// Patterns for the files to read, relative to a root.
    fn files(&self) -> Vec<String>;

    /// Reads one unit and passes on each conversation. Problems go to
    /// `ctx.report`. An adapter never panics and never stops at a bad record.
    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation));

    /// Patterns for an archive folder. `None` means that this tool's data
    /// cannot be archived as plain files.
    fn archive_files(&self) -> Option<Vec<String>> {
        Some(["**/*.jsonl", "**/*.jsonl.zst", "**/*.jsonl.gz"].map(String::from).to_vec())
    }

    /// Conversations of other tools that this tool started.
    fn links(&self, _unit: &Unit, _ctx: &Ctx) -> Vec<Link> {
        vec![]
    }

    /// The id of the only conversation in a unit, when the file name tells it.
    /// A file that a filter would drop is then never opened.
    fn id_in_name(&self, _unit: &Unit) -> Option<String> {
        None
    }

    /// False when a message can be newer than the last change of its file,
    /// because it is in another file. A date filter then always reads it.
    fn dated_by_file(&self) -> bool {
        self.archive_files().is_some()
    }

    /// False when the unit certainly does not hold this conversation.
    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        self.id_in_name(unit).is_none_or(|own| own == id)
    }

    /// Template of a link that opens the conversation.
    fn link(&self) -> Option<&str> {
        None
    }

    /// Template of a command that continues the conversation.
    fn resume(&self) -> Option<&str> {
        None
    }

    /// The variable that tells the tool to use another root.
    fn root_variable(&self) -> Option<&str> {
        None
    }

    /// Something found on this computer that cannot be read, for `sources`.
    fn unreadable(&self, _env: &Env) -> Vec<(PathBuf, String)> {
        vec![]
    }
}

pub fn builtin() -> Vec<Box<dyn Adapter>> {
    vec![
        Box::new(t3code::T3Code),
        Box::new(claude::Claude),
        Box::new(codex::Codex),
        Box::new(gemini::Gemini),
        Box::new(opencode::OpenCode),
        Box::new(qwen::Qwen),
        Box::new(crush::Crush),
        Box::new(goose::Goose),
        Box::new(zed::Zed),
        Box::new(cline::Cline),
        Box::new(continue_dev::Continue),
        Box::new(pi::Pi),
        Box::new(kimi::Kimi),
        Box::new(aider::Aider),
    ]
}

/// Tools that store conversations in a way nobody has published. `sources`
/// names them when they are on this computer, so that nobody takes them for
/// searched.
const NO_ADAPTER: &[(&str, &[&str])] = &[
    ("Antigravity", &[".gemini/antigravity", ".gemini/antigravity-cli"]),
    ("Cursor", &["Library/Application Support/Cursor", ".config/Cursor"]),
    ("Windsurf", &[".codeium/windsurf"]),
    ("GitHub Copilot CLI", &[".copilot"]),
    ("Amp", &[".local/share/amp"]),
    ("Factory", &[".factory"]),
];

pub fn without_adapter(env: &Env) -> Vec<(&'static str, PathBuf)> {
    NO_ADAPTER
        .iter()
        .filter_map(|(name, paths)| Some((*name, paths.iter().map(|p| env.home.join(p)).find(|p| p.exists())?)))
        .collect()
}

pub fn ids() -> Vec<&'static str> {
    static IDS: std::sync::LazyLock<Vec<String>> =
        std::sync::LazyLock::new(|| builtin().iter().map(|a| a.id().to_owned()).collect());
    IDS.iter().map(String::as_str).collect()
}

/// True when an archive folder can hold this source.
pub fn reads_files(id: &str, settings: &Settings) -> bool {
    match settings.custom.get(id) {
        Some(c) => c.kind == crate::config::Kind::Jsonl,
        None => builtin().iter().any(|a| a.id() == id && a.archive_files().is_some()),
    }
}

/// An adapter with the user's settings for it.
pub struct Configured {
    pub adapter: Box<dyn Adapter>,
    pub enabled: bool,
    roots: Vec<(PathBuf, Place)>,
    files: Vec<String>,
    exclude: Vec<String>,
    pub link: Option<String>,
    pub resume: Option<String>,
}

pub fn configured(settings: &Settings, env: &Env) -> Vec<Configured> {
    let mut out = Vec::new();
    for adapter in builtin() {
        let own = settings.sources.get(adapter.id()).cloned().unwrap_or_default();
        let mut roots = Vec::new();
        if own.default_roots {
            roots.extend(adapter.default_roots(env).into_iter().map(|r| (r, Place::Default)));
        }
        roots.extend(own.roots.iter().map(|r| (env.expand(r), Place::Extra)));
        out.push(Configured {
            enabled: own.enabled,
            roots,
            files: if own.files.is_empty() { adapter.files() } else { own.files },
            exclude: own.exclude_files,
            link: own.link.or_else(|| adapter.link().map(str::to_owned)).filter(|t| !t.is_empty()),
            resume: own.resume.or_else(|| adapter.resume().map(str::to_owned)).filter(|t| !t.is_empty()),
            adapter,
        });
    }
    for (id, custom) in &settings.custom {
        let adapter = Box::new(custom::CustomSource::new(id, custom));
        out.push(Configured {
            enabled: custom.enabled,
            roots: custom.roots.iter().map(|r| (env.expand(r), Place::Extra)).collect(),
            files: adapter.files(),
            exclude: custom.exclude_files.clone(),
            link: custom.link.clone().filter(|t| !t.is_empty()),
            resume: custom.resume.clone().filter(|t| !t.is_empty()),
            adapter,
        });
    }
    out
}

impl Configured {
    pub fn roots(&self) -> impl Iterator<Item = (&Path, Place)> {
        self.roots.iter().map(|(p, place)| (p.as_path(), *place))
    }

    /// The files of all roots, each once, however many roots lead to it.
    pub fn units(&self, ctx: &Ctx, seen: &mut HashSet<PathBuf>) -> Vec<Unit> {
        let mut out = Vec::new();
        for (root, place) in &self.roots {
            self.walk(root, *place, &self.files, ctx, seen, &mut out);
        }
        out
    }

    /// The files of one archive folder.
    pub fn archive(&self, root: &Path, files: &[String], ctx: &Ctx, seen: &mut HashSet<PathBuf>) -> Vec<Unit> {
        let own = self.adapter.archive_files().unwrap_or_default();
        let mut out = Vec::new();
        self.walk(root, Place::Archive, if files.is_empty() { &own } else { files }, ctx, seen, &mut out);
        out
    }

    fn walk(
        &self,
        root: &Path,
        place: Place,
        files: &[String],
        ctx: &Ctx,
        seen: &mut HashSet<PathBuf>,
        out: &mut Vec<Unit>,
    ) {
        let id = self.adapter.id();
        let top = match root.canonicalize() {
            Ok(top) => top,
            // Most people do not have most tools. A root from the config is
            // different: somebody expects it to be there.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && place == Place::Default => return,
            Err(e) => return ctx.report.warn(id, format!("a root cannot be read: {}", e.kind()), Some(root)),
        };
        if top.is_file() {
            // A root may name one file.
            let unit = unit_of(&top, root, place);
            return out.extend(unit.filter(|_| seen.insert(top)));
        }
        let mut folders = HashSet::from([top.clone()]);
        let mut todo = vec![(top, String::new())];
        while let Some((folder, below)) = todo.pop() {
            if ctx.expired() {
                return;
            }
            let entries = match std::fs::read_dir(&folder) {
                Ok(entries) => entries,
                Err(e) => {
                    ctx.report.warn(id, format!("a folder cannot be read: {}", e.kind()), Some(&folder));
                    continue;
                }
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let rel = if below.is_empty() { name.into_owned() } else { format!("{below}/{name}") };
                if self.exclude.iter().any(|p| glob::matches(p, &rel)) {
                    continue;
                }
                let Ok(kind) = entry.file_type() else { continue };
                let mut path = entry.path();
                let mut is_dir = kind.is_dir();
                if kind.is_symlink() {
                    let Ok(real) = path.canonicalize() else { continue };
                    is_dir = real.is_dir();
                    path = real;
                }
                if is_dir {
                    if files.iter().any(|p| glob::may_contain(p, &rel)) && folders.insert(path.clone()) {
                        todo.push((path, rel));
                    }
                } else if files.iter().any(|p| glob::matches(p, &rel)) && seen.insert(path.clone()) {
                    out.extend(unit_of(&path, root, place));
                }
            }
        }
    }
}

fn unit_of(path: &Path, root: &Path, place: Place) -> Option<Unit> {
    let meta = path.metadata().ok().filter(std::fs::Metadata::is_file)?;
    // Not the time of modification: a copy or a restored file can have an old
    // one, and any program can set it. Nobody can set this one.
    let changed = meta.ctime().saturating_mul(1000);
    Some(Unit { path: path.to_owned(), root: root.to_owned(), place, size: meta.len(), changed })
}

/// The file name without its folder and its known endings.
pub fn stem(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = name.strip_suffix(".zst").or_else(|| name.strip_suffix(".gz")).unwrap_or(&name);
    let name = name.strip_suffix(".jsonl").or_else(|| name.strip_suffix(".json")).unwrap_or(name);
    name.to_owned()
}

/// Calls `each` with every line of a text file and its number. `each` returns
/// `None` for a line it cannot read. Such lines are counted and reported.
pub fn records(source: &str, unit: &Unit, ctx: &Ctx, mut each: impl FnMut(u64, &str) -> Option<()>) {
    let path = Some(unit.path.as_path());
    let mut lines = match Lines::open(&unit.path, ctx.max_line) {
        Ok(lines) => lines,
        Err(e) => {
            return ctx.report.warn(source, format!("a file cannot be read: {}", e.kind()), path);
        }
    };
    let (mut bad, mut long, mut half) = (0, 0, 0);
    loop {
        if ctx.expired() {
            break;
        }
        match lines.next_line() {
            Ok(None) => break,
            Ok(Some(Line::TooLong { .. })) => long += 1,
            Ok(Some(Line::Text { number, bytes, ended })) => {
                if crate::json::with_record(bytes, |text| each(number, text)).is_none() {
                    if ended { bad += 1 } else { half += 1 }
                }
            }
            Err(e) => {
                ctx.report.warn(source, format!("a file is cut off or damaged, read up to there: {}", e.kind()), path);
                break;
            }
        }
    }
    ctx.report.warn_many(source, "lines are not valid records and were skipped", path, bad);
    ctx.report.warn_many(source, "lines are longer than limits.line_mb and were skipped", path, long);
    ctx.report.warn_many(source, "last lines are unfinished, probably still being written", path, half);
}

#[cfg(test)]
pub mod testing {
    //! Helpers for adapter tests.
    use super::*;

    /// Writes files into a new folder and reads them all with one adapter.
    pub fn read_files(adapter: &dyn Adapter, files: &[(&str, &[u8])], ask: &Ask) -> (Vec<Conversation>, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        read_root(adapter, dir.path(), ask)
    }

    /// Reads one root with one adapter. The conversations are sorted by id.
    /// Each warning is returned as `count message`.
    pub fn read_root(adapter: &dyn Adapter, root: &Path, ask: &Ask) -> (Vec<Conversation>, Vec<String>) {
        let ctx = Ctx::new(Env { home: "/home/me".into(), ..Env::default() }, None);
        let source = configured(&Settings::default(), &ctx.env).into_iter().find(|c| c.adapter.id() == adapter.id());
        let mut source = source.expect("the adapter is in builtin()");
        source.roots = vec![(root.to_owned(), Place::Default)];
        let mut out = Vec::new();
        for unit in source.units(&ctx, &mut HashSet::new()) {
            adapter.read(&unit, ask, &ctx, &mut |c| out.push(c));
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        (out, ctx.report.take().into_iter().map(|w| format!("{} {}", w.count, w.message)).collect())
    }

    /// The visible messages as `role: text`.
    pub fn visible(c: &Conversation) -> Vec<String> {
        c.messages.iter().filter(|m| !m.hidden).map(|m| format!("{:?}: {}", m.role, m.text)).collect()
    }

    /// Feeds damaged versions of a good file to an adapter. It must not panic.
    pub fn survives_damage(adapter: &dyn Adapter, name: &str, good: &[u8]) {
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n.max(1)
        };
        // One folder for all rounds: creating hundreds is slow on some computers.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for round in 0..150 {
            let mut bytes = good.to_vec();
            match round % 5 {
                0 => bytes.truncate(next(good.len())),
                1 => {
                    let at = next(good.len());
                    bytes[at] = next(256) as u8;
                }
                2 => {
                    let (a, b) = (next(good.len()), next(good.len()));
                    bytes.drain(a.min(b)..a.max(b));
                }
                3 => {
                    // Swap one JSON value for one of another type.
                    let text = String::from_utf8_lossy(good).into_owned();
                    let swaps = [
                        ("\":\"", "\":7,\"x\":\""),
                        ("\":{", "\":[],\"x\":{"),
                        ("\":[", "\":null,\"x\":["),
                        ("\":\"", "\":{\"y\":\""),
                    ];
                    let (from, to) = swaps[next(swaps.len())];
                    let places: Vec<usize> = text.match_indices(from).map(|m| m.0).collect();
                    if !places.is_empty() {
                        let at = places[next(places.len())];
                        bytes = format!("{}{to}{}", &text[..at], &text[at + from.len()..]).into_bytes();
                    }
                }
                _ => {
                    let at = next(good.len());
                    bytes.splice(at..at, [0u8, 0xff, b'"', b'\n', b'{'].into_iter().take(1 + next(5)));
                }
            }
            std::fs::write(&path, bytes).unwrap();
            read_root(adapter, dir.path(), &Ask { hidden: true, subagents: true, ..Ask::default() });
        }
    }

    /// docs/archives.md says for every tool whether an archive folder works.
    #[test]
    fn the_table_of_archives_is_true() {
        let table = include_str!("../../docs/archives.md");
        for adapter in builtin() {
            let name = format!("`{}`", adapter.id());
            let row = table.lines().find(|l| l.starts_with('|') && l.contains(&name)).expect(&name);
            let cells: Vec<&str> = row.split('|').map(str::trim).collect();
            let files = adapter.archive_files();
            assert_eq!(cells[2], if files.is_some() { "Yes" } else { "No" }, "{name}");
            let packed = files.is_some_and(|f| f.iter().any(|p| p.ends_with(".gz")));
            assert_eq!(cells[3] == "Yes", packed, "{name}");
        }
    }
}
