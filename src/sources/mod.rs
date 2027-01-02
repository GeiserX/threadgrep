//! The adapters. Each one turns the files or the database of one tool into
//! [`Conversation`]s. `docs/adding-a-source.md` explains how to write one.

use crate::config::Settings;
use crate::context::{Ctx, Env, Lost};
use crate::exclude::Spot;
use crate::glob;
use crate::index::{self, Picked};
use crate::lines::{self, Guard, Line, Lines};
use crate::model::Conversation;
use crate::pack::{self, Pack};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use unicode_normalization::UnicodeNormalization;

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
    /// Of all this hidden text, only the calls of tools and not what came back.
    pub calls_only: bool,
    pub subagents: bool,
    /// Of all conversations, only subagents. For an adapter that has [`Adapter::shows_all_text`].
    pub only_subagents: bool,
    /// Only messages from this time on, in UTC milliseconds.
    pub since: Option<i64>,
    /// Only the conversation with this id.
    pub id: Option<String>,
    /// Also fill [`Conversation::titles`] when that takes more reading.
    pub old_titles: bool,
    /// Read a pack to its end without rules, only to find damage.
    pub whole: bool,
    /// Stop after the transcript of a pack, or at the start of a file with
    /// [two ids](Adapter::can_have_two_ids), because only the id is asked.
    pub only_id: bool,
}

impl Ask {
    /// All hidden text, and not only the calls of tools.
    pub fn everything(&self) -> bool {
        self.hidden && !self.calls_only
    }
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
    /// Set when it lies in a `.tar.gz`. `path` then goes on inside of it.
    pub pack: Option<Packed>,
    /// The real path of each file that was found together with it, for an adapter that
    /// [looks beside](Adapter::looks_beside) the file. What is not here is not read. A database
    /// that is a link is also here with the path of the link.
    pub listed: Arc<HashSet<PathBuf>>,
    /// Where it was found, for each link that led to it.
    pub ways: Vec<PathBuf>,
    /// The tool had it in [its own archive](Adapter::is_archive), also when a link led there.
    pub is_archived: bool,
    pub tool: Arc<Tool>,
}

/// What a tool has beside its conversations, wherever the file of one of them is now.
#[derive(Debug, Default)]
pub struct Tool {
    pub roots: Vec<PathBuf>,
    folders: OnceLock<HashMap<String, Vec<PathBuf>>>,
}

impl Unit {
    /// The folders of this conversation that are not beside the real path of its file: the one
    /// beside a link, and the one that stayed in the tool when the file was moved.
    fn folders_elsewhere(&self, adapter: &dyn Adapter) -> Vec<PathBuf> {
        let folders = self.tool.folders.get_or_init(|| {
            let mut all: HashMap<String, Vec<PathBuf>> = HashMap::new();
            // The walk through the root reports a folder that cannot be read.
            let below = |folder: &Path| {
                let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
                entries.filter(|e| e.file_type().is_ok_and(|kind| !kind.is_file())).map(|entry| entry.path())
            };
            let projects = adapter.project_folder().into_iter();
            let projects = projects.flat_map(|name| self.tool.roots.iter().map(move |root| root.join(name)));
            for folder in projects.flat_map(|all| below(&all)).flat_map(|project| below(&project)) {
                let name = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
                all.entry(name).or_default().push(folder);
            }
            all
        });
        let beside = self.ways.iter().map(|way| way.with_file_name(stem(way)));
        let all = beside.chain(folders.get(&stem(&self.path)).into_iter().flatten().cloned());
        all.filter_map(|folder| folder.canonicalize().ok()).filter(|folder| folder.is_dir()).collect()
    }

    /// The file on the disk.
    pub fn file(&self) -> &Path {
        self.pack.as_ref().map_or(&self.path, |p| &p.file)
    }

    /// The folders where the tool can have what belongs to this file: `beside`, which is made
    /// from the real path, and the root. They differ when the file was found through a link.
    pub fn homes(&self, beside: Option<&Path>) -> Vec<PathBuf> {
        let root = self.root.canonicalize().unwrap_or_else(|_| self.root.clone());
        let root = Some(root).filter(|root| !root.is_file() && Some(&**root) != beside);
        beside.map(Path::to_owned).into_iter().chain(root).collect()
    }
}

#[derive(Clone, Debug)]
pub struct Packed {
    pub file: PathBuf,
    /// Stands at the beginning of the transcript.
    pub open: Option<Pack>,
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

/// What a tool that drives others says about some conversations.
#[derive(Default)]
pub struct State {
    /// What its damaged records can be about.
    pub lost: Lost,
    /// Each conversation of another tool that has a link, whether somebody asked for it or not.
    pub linked: Vec<String>,
    /// The records without a text, and the links from them. `None` when something could not be
    /// read. The rest is then what was found before that.
    pub found: Option<(Vec<Conversation>, Vec<Link>)>,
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
    /// The one that started the conversation of this tool, as `source:id`, or empty.
    pub parent: String,
    pub title: Option<String>,
    pub folder: Option<String>,
    pub archived: bool,
    pub subagent: bool,
    /// The conversation of this tool was deleted. Only its title still counts,
    /// for the exclusion list.
    pub deleted: bool,
    /// The account that the other tool ran on. Empty when it is not recorded.
    pub login: String,
    /// Marks of the user turns that no person typed. The inner tool cannot
    /// know this: to it, they came from the user.
    pub not_typed: Arc<HashSet<u64>>,
}

/// What any of these links says that no person typed. Two databases can have a thread
/// for the same conversation, and only one of them can know it.
pub fn all_not_typed<'a>(links: impl IntoIterator<Item = &'a Link>) -> Arc<HashSet<u64>> {
    Arc::new(links.into_iter().flat_map(|l| l.not_typed.iter().copied()).collect())
}

/// What the path of a file tells of the only conversation in it, whatever is in the file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Named {
    /// Its id.
    Whole(String),
    /// Its id, with `_` for what does not fit into a file name.
    Safe(String),
    /// How this form of the id begins.
    Start(String),
    /// The name of a file that ends with the first characters of this form of the id. They can
    /// have a `-` in them, and other parts of the name have some too.
    Short(String),
}

/// How many characters of the id are at the end of such a name.
const SHORT: usize = 8;

impl Named {
    /// What begins with this name, as it is in the name of a file, and then goes on with `end`.
    fn start(name: &str, end: &str) -> Self {
        Named::Start(format!("{}{end}", file_part(&alike(name))))
    }

    /// Some systems change the case or the accents of a name, so these make no difference.
    fn is(&self, id: &str) -> bool {
        let id = alike(id);
        let part = file_part(&id);
        match self {
            Named::Whole(own) => alike(own) == id,
            Named::Safe(own) => [&id, &part].contains(&&alike(own)),
            Named::Start(start) => part.starts_with(&alike(start)),
            Named::Short(own) => {
                let own = alike(own);
                let short: String = part.chars().take(SHORT).collect();
                let is_end = |name: &str| name.strip_suffix(&short).is_some_and(|rest| rest.ends_with('-'));
                let is_start = rests(&own).iter().any(|rest| !rest.is_empty() && part.starts_with(&file_part(rest)));
                own == id || own == part || is_start || is_end(&own) || is_end(&file_part(&own))
            }
        }
    }

    /// Those of these conversations that it names.
    pub fn of(&self, source: &str, names: &Names) -> Vec<String> {
        let (Named::Whole(own) | Named::Safe(own) | Named::Start(own) | Named::Short(own)) = self;
        let own = alike(own);
        let part = file_part(&own);
        // Only these can be the id in the name of a file, or its start. `is` decides.
        let (mut whole, mut starts) = (vec![own.as_str(), &part], vec![]);
        match self {
            Named::Whole(_) | Named::Safe(_) => {}
            Named::Start(_) => starts.push(own.clone()),
            Named::Short(_) => {
                starts.extend(rests(&own).into_iter().filter(|rest| !rest.is_empty()).map(file_part));
                for name in [&own, &part] {
                    for (at, _) in name.match_indices('-') {
                        let end = &name[at + 1..];
                        match end.chars().count() {
                            SHORT => starts.push(end.to_owned()),
                            0..SHORT => whole.push(end),
                            _ => {}
                        }
                    }
                }
            }
        }
        let whole = whole.into_iter().filter_map(|part| names.0.get(&(source, part.to_owned())));
        let some = whole.chain(starts.iter().flat_map(|start| names.starting(source, start))).flatten();
        let is_it = |name: &&&String| name.split_once(':').is_some_and(|(_, id)| self.is(id));
        some.filter(is_it).collect::<BTreeSet<_>>().into_iter().map(|name| (*name).clone()).collect()
    }
}

/// Conversations, each as `source:id`, by how their ids are in the name of a file. There can be as
/// many files without a message, so [`Named::of`] does not look at every conversation.
pub struct Names<'a>(BTreeMap<(&'a str, String), Vec<&'a String>>);

impl<'a> Names<'a> {
    pub fn new(names: &'a HashSet<String>) -> Self {
        let mut all: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for name in names {
            if let Some((source, id)) = name.split_once(':') {
                all.entry((source, file_part(&alike(id)))).or_default().push(name);
            }
        }
        Self(all)
    }

    fn starting<'b>(&'b self, source: &'b str, start: &'b str) -> impl Iterator<Item = &'b Vec<&'a String>> {
        let from = self.0.range((source, start.to_owned())..);
        from.take_while(move |((s, part), _)| *s == source && part.starts_with(start)).map(|(_, names)| names)
    }
}

/// The same for two names that differ only in case, or in how an accent is written.
pub fn alike(name: &str) -> String {
    #[cfg(test)]
    ALIKE.set(ALIKE.get() + 1);
    name.nfc().flat_map(char::to_lowercase).collect()
}

/// Those of `names` that are one of `some`, for a disk that changes the case or the accents of a name.
pub fn all_alike<'a, N: AsRef<str> + 'a>(
    names: impl Iterator<Item = &'a N>,
    some: impl Iterator<Item = impl AsRef<str>>,
) -> impl Iterator<Item = &'a N> {
    let some: HashSet<String> = some.map(|name| alike(name.as_ref())).collect();
    names.filter(move |name| some.contains(&alike(name.as_ref())))
}

/// What can follow the time in the name of a file, such as `session-2030-01-02T10-00-`. Two digits
/// after it can be the seconds, or the first ones of an id.
fn after_time(name: &str) -> Vec<&str> {
    const FORM: &str = "2030-01-02t10-00";
    let is_like = |(c, form): (char, char)| if form.is_ascii_digit() { c.is_ascii_digit() } else { c == form };
    let parts = name.strip_prefix("session-").and_then(|name| name.split_at_checked(FORM.len()));
    let Some((_, rest)) = parts.filter(|(time, _)| time.chars().zip(FORM.chars()).all(is_like)) else {
        return Vec::new();
    };
    let is_number = |two: &&str| two.bytes().all(|b| b.is_ascii_digit());
    let seconds = rest.strip_prefix('-').and_then(|rest| rest.get(..2).filter(is_number).map(|_| &rest[2..]));
    let ends = [Some(rest), seconds].into_iter().flatten();
    ends.filter_map(|end| end.strip_prefix('z').unwrap_or(end).strip_prefix('-')).collect()
}

/// What follows the time is the rest of a name that is longer or shorter than usual. Without a
/// time, it is what follows the last `-`.
fn rests(own: &str) -> Vec<&str> {
    let mut rests = after_time(own);
    if rests.is_empty() {
        rests.extend(own.rsplit_once('-').map(|(_, rest)| rest));
    }
    rests
}

/// How some tools make an id fit for a file name.
fn file_part(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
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

/// Some readers keep what a list of the tool says, for the next file of the same thread. What is
/// read after this is not older than this.
pub fn forget_lists() {
    gemini::forget();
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

    /// Reads one unit and passes on each conversation. Problems go to `ctx.warn`.
    /// Every record goes to `ctx.hear` as it was stored: [`records`] does that. An
    /// adapter never panics and never stops at a bad record.
    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation));

    /// Patterns for an archive folder. `None` means that this tool's data
    /// cannot be archived as plain files.
    fn archive_files(&self) -> Option<Vec<String>> {
        Some(["**/*.jsonl", "**/*.jsonl.zst", "**/*.jsonl.gz"].map(String::from).to_vec())
    }

    /// True when the tool's own files can also be read after somebody compressed them.
    fn reads_compressed(&self) -> bool {
        true
    }

    /// True when a compressed file beside the plain one is an older state of the one
    /// conversation in it. A reader that looks after such copies itself says false.
    fn is_one_state(&self, _unit: &Unit) -> bool {
        true
    }

    /// True when the tool itself opens a file that is compressed like this.
    fn opens_compressed(&self, _path: &Path) -> bool {
        false
    }

    /// True when `read` needs nothing but the transcript, so that a `.tar.gz` of
    /// it can be read as well.
    fn packs(&self) -> bool {
        false
    }

    /// True when this tool starts conversations of other tools. Only then is
    /// `links` asked. Without this tool's data, nobody can know which of the
    /// other conversations the exclusion list hides.
    fn drives_others(&self) -> bool {
        false
    }

    /// The tools whose conversations it can start.
    fn can_run(&self) -> &[&str] {
        &[]
    }

    /// The records of these conversations (`source:id`) and of those that run them, without a
    /// text, the links from them, and what every damaged record can be about. All is from one
    /// moment. It loses nothing else that belongs to them: damage there would show in the answer
    /// that one of them matched. What was found is kept, also when a later step fails.
    fn state(&self, _unit: &Unit, _names: &HashSet<String>, _ctx: &Ctx) -> State {
        State::default()
    }

    /// The places of damaged records that a rule needs, without their content. Only for the
    /// person whose computer it is.
    fn damaged(&self, _unit: &Unit, _ctx: &Ctx) -> Vec<String> {
        vec![]
    }

    /// Conversations of other tools that this tool started.
    fn links(&self, _unit: &Unit, _ctx: &Ctx) -> Vec<Link> {
        vec![]
    }

    /// Only the names of these [`Link`]s: the inner one and the outer one. `None` when they
    /// cannot be read. What a damaged one can be about is lost.
    fn linked(&self, _unit: &Unit, _ctx: &Ctx) -> Option<Vec<[String; 2]>> {
        Some(vec![])
    }

    /// Every conversation, as `source:id`, that a unit can be a part of: first the one in
    /// it, then the one that started it. `None` when the path does not tell all
    /// of them. If such a file cannot be read, the exclusion list hides the
    /// whole source.
    fn owners(&self, _unit: &Unit) -> Option<Vec<String>> {
        None
    }

    /// The folders and files that belong to this conversation of a unit. All that is
    /// in them counts for the rules, whatever its name is, unless it is read as a
    /// conversation of the same family. By default, tools keep it in a folder that
    /// has the name of the transcript.
    fn beside(&self, unit: &Unit, _id: &str, _ctx: &Ctx) -> Vec<PathBuf> {
        vec![unit.path.with_file_name(stem(&unit.path))]
    }

    /// The folder below a root with the projects, when each of them has folders named after
    /// its sessions.
    fn project_folder(&self) -> Option<&str> {
        None
    }

    /// Whether the tool has its archived conversations at this place below a root.
    fn is_archive(&self, _below: &str) -> bool {
        false
    }

    /// The conversations that something in this folder below a root belongs to. An
    /// empty list means that it can hold the transcripts of any. `None` when the path
    /// tells nothing. If it cannot be read, the exclusion list hides the whole source.
    fn owners_in(&self, _folder: &str) -> Option<Vec<String>> {
        None
    }

    /// Every folder that the tool made for a thread, with the folder of the project of
    /// that thread, if the tool knows it.
    fn worktrees(&self, _unit: &Unit, _ctx: &Ctx) -> Vec<(String, Option<String>)> {
        vec![]
    }

    /// The folder in which the tool itself makes the worktrees of this database.
    fn worktree_folder(&self, _unit: &Unit) -> Option<PathBuf> {
        None
    }

    /// The folders of all projects.
    fn projects(&self, _unit: &Unit, _ctx: &Ctx) -> Vec<String> {
        vec![]
    }

    /// Lets the exclusion list hear everything that a database holds about these
    /// conversations, faster than one by one. False when it did not, or not to the
    /// end. `left` gets each part and says how many conversations still matter.
    fn hear_all(
        &self,
        _unit: &Unit,
        _ids: &HashSet<String>,
        _ctx: &Ctx,
        _left: &(dyn Fn(&Ctx) -> usize + Sync),
    ) -> bool {
        false
    }

    /// Checks and reads all conversations of one family (`ids`) from a database
    /// unit inside ONE single SQLite transaction on ONE connection. Returns
    /// `true` if handled; `false` falls back to per-id `sources::read`.
    /// A `drives_others` adapter also appends fresh `Link`s read in that same
    /// transaction to `fresh_links`.
    fn read_family(
        &self,
        _unit: &Unit,
        _ids: &[&str],
        _ask: &Ask,
        _ctx: &Ctx,
        _sink: &mut dyn FnMut(Conversation),
        _fresh_links: &mut Vec<Link>,
    ) -> bool {
        false
    }

    /// True when a unit is one file, and what it says about a conversation, beside its
    /// titles, is in that file alone. `serve` can then remember it.
    fn is_one_file(&self) -> bool {
        false
    }

    /// True for a database whose reader gives the same texts whether hidden ones are asked for or
    /// not. One reading then serves two searches.
    fn shows_all_text(&self) -> bool {
        false
    }

    /// True when the database of this tool also knows more about conversations that have
    /// their text in files, of this tool or of another one. Anything else in its place then
    /// counts as a database that cannot be read.
    fn has_database_beside_files(&self) -> bool {
        false
    }

    /// The id of the only conversation in a unit, when the file name tells it.
    /// A file that a filter would drop is then never opened.
    fn id_in_name(&self, _unit: &Unit) -> Option<String> {
        None
    }

    /// Whether the file can have another id inside than in its name. It then counts for both.
    /// Without a unit, whether any file of the tool can.
    fn can_have_two_ids(&self, _unit: Option<&Unit>) -> bool {
        false
    }

    /// What the path tells of the only conversation in a unit. When nobody can read the file,
    /// this is all that is known of it. None when only the text of the file tells it.
    fn named(&self, unit: &Unit) -> Option<Named> {
        self.id_in_name(unit).map(Named::Whole)
    }

    /// The conversations whose text is in the folder with this name, when each one has its own. A
    /// folder can also have the subagents in it.
    fn in_folder(&self, _folder: &str) -> Vec<Named> {
        vec![]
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

    /// The files that name further folders for conversations and cannot be read. Nobody
    /// knows what is missing then, so each is reported like a folder that cannot be read.
    fn lost_settings(&self, _env: &Env) -> Vec<(PathBuf, String)> {
        vec![]
    }

    /// True when the reader asks whether a file beside its own is read too. See [`Unit::listed`].
    fn looks_beside(&self) -> bool {
        false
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

/// True when a source can be read from a `.tar.gz` of each conversation.
pub fn reads_packs(id: &str) -> bool {
    builtin().iter().any(|a| a.id() == id && a.packs())
}

/// For [`Ctx::leave_out`].
const BESIDE: &str = "it is in the folder of a session, which is checked with that session";

const UNFINISHED: &str = "a packed conversation cannot be read to its end";
const NO_TRANSCRIPT: &str = "a packed conversation holds no transcript with the name of the file";

/// True for a pattern that names packs, such as `{name}.*.tar.gz`.
pub fn is_pack(pattern: &str) -> bool {
    pattern.ends_with(".tar.gz") || pattern.ends_with(".tgz")
}

/// The name of the transcript in a pack. It is the shortest text in the place of
/// `{name}` with which the pattern matches.
pub fn name_in_pack(pattern: &str, path: &str) -> Option<String> {
    let (before, after) = pattern.split_once("{name}").filter(|_| is_pack(pattern))?;
    let file = path.rfind('/').map_or(0, |at| at + 1);
    let ends = |from: usize| path[from..].char_indices().map(move |(i, c)| from + i + c.len_utf8());
    let starts = std::iter::once(file).chain(ends(file));
    starts.into_iter().find_map(|from| {
        glob::matches(before, &path[..from]).then_some(())?;
        ends(from).find(|to| glob::matches(after, &path[*to..])).map(|to| path[from..to].to_owned())
    })
}

/// Reads all conversations of one family (`ids`) from `unit`. Database adapters
/// check and read every member in one single transaction; file adapters fall
/// back to `read` per id.
pub fn read_family(
    adapter: &dyn Adapter,
    unit: &Unit,
    ids: &[&str],
    ask: &Ask,
    ctx: &Ctx,
    sink: &mut dyn FnMut(Conversation),
    fresh_links: &mut Vec<Link>,
) {
    if unit.pack.is_none() && adapter.read_family(unit, ids, ask, ctx, sink, fresh_links) {
        return;
    }
    for (i, &id) in ids.iter().enumerate() {
        let one = Ask { id: Some(id.to_owned()), ..ask.clone() };
        read(adapter, unit, &one, ctx, &mut |c| {
            if c.id == id || (i == 0 && unit.pack.is_some() && c.gone) {
                sink(c);
            }
        });
    }
}

/// Reads one unit. All reading goes through here, because an adapter does not
/// know about packs.
pub fn read(adapter: &dyn Adapter, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
    if let Some(index) = ctx.index.as_ref().filter(|_| index::serves(adapter, unit, ask, ctx)) {
        return index.read(adapter, unit, ask, ctx, sink);
    }
    let Some(packed) = unit.pack.as_ref().filter(|p| p.open.is_none()) else {
        let mut ids: Vec<String> = Vec::new();
        adapter.read(unit, ask, ctx, &mut |c| {
            ids.extend(Some(&c.id).filter(|id| ctx.checks() && !ids.contains(id)).cloned());
            sink(c);
        });
        // One file or folder can hold several conversations, and then it counts for all.
        let top = ids.first().and_then(|_| unit.root.canonicalize().ok());
        let mut places: Vec<PathBuf> = ids.iter().flat_map(|id| adapter.beside(unit, id, ctx)).collect();
        if !ids.is_empty() {
            let known: HashSet<PathBuf> = places.iter().filter_map(|place| place.canonicalize().ok()).collect();
            places.extend(unit.folders_elsewhere(adapter).into_iter().filter(|folder| !known.contains(folder)));
        }
        places.sort();
        places.dedup();
        let is_own = |p: &&PathBuf| **p == unit.path || top.as_ref().is_some_and(|top| top.starts_with(p));
        for place in places.iter().filter(|p| !is_own(p)) {
            hear_folder(adapter.id(), place, ctx);
        }
        return;
    };
    let (id, name) = (adapter.id(), stem(&unit.path));
    let mut found: Vec<Conversation> = Vec::new();
    let (mut seen, mut is_read, mut is_damaged) = (false, false, false);
    let mut each = || -> std::io::Result<()> {
        let pack = Pack::open(&packed.file, ctx.guard())?;
        while let Some(entry) = pack.next()? {
            let at = |open| Some(Packed { file: packed.file.clone(), open: Some(open) });
            if entry.is_transcript(&name) {
                if std::mem::replace(&mut seen, true) {
                    return Err(std::io::Error::other("it holds the transcript twice"));
                }
                adapter.read(&Unit { pack: at(pack.clone()), ..unit.clone() }, ask, ctx, &mut |c| found.push(c));
                if pack.has_failed() {
                    // `records` has reported it.
                    is_damaged = true;
                    return Ok(());
                }
                is_read = true;
                if ask.only_id || !ask.whole && ctx.may_leave_out() {
                    return Ok(());
                }
            } else if entry.kind == pack::Kind::Folder || ctx.may_leave_out() {
                continue;
            } else if entry.kind == pack::Kind::Other {
                ctx.warn(id, "a link in a packed conversation cannot be followed", Some(&packed.file));
            } else if is_subagent(Path::new(&entry.path)) {
                // The transcript of a subagent has folders of its own.
                let own = Unit { path: packed.file.join(&entry.path), pack: at(pack.clone()), ..unit.clone() };
                let part = ctx.one();
                let ask = Ask { id: None, ..ask.clone() };
                let before = found.len();
                adapter.read(&own, &ask, &part, &mut |c| {
                    ctx.adopt(&c.id, &part);
                    found.push(Conversation { gone: true, ..c });
                });
                let own = &found[before..];
                if own.is_empty() || own.iter().any(|c| c.parent.is_none() && c.family.is_empty()) {
                    // Nothing says that it is a subagent, so it is a file like the others.
                    if part.files().is_empty() {
                        ctx.warn(id, "a file in a packed conversation cannot be read", Some(&packed.file));
                    }
                    ctx.adopt_all(&part);
                }
                ctx.adopt("", &part);
            } else {
                let (mut bytes, limit) = (Vec::new(), ctx.max_line as u64);
                std::io::Read::read_to_end(&mut std::io::Read::take(pack.clone(), limit + 1), &mut bytes)?;
                if bytes.len() as u64 > limit {
                    ctx.warn(id, "a file is larger than limits.line_mb and was skipped", Some(&packed.file));
                }
                ctx.hear(&String::from_utf8_lossy(&bytes), Spot::About);
            }
        }
        if ctx.checks() && !ctx.may_leave_out() {
            unit.folders_elsewhere(adapter).iter().for_each(|folder| hear_folder(id, folder, ctx));
        }
        Ok(())
    };
    if let Err(e) = each() {
        is_damaged = true;
        let what = format!("{UNFINISHED}: {}", lines::why(&e));
        ctx.warn(id, what, Some(&packed.file));
    } else if !seen {
        ctx.warn(id, NO_TRANSCRIPT, Some(&packed.file));
    }
    // Who checks what may be shown needs the names in it. The transcript itself can be whole.
    if !is_damaged || ctx.hears_all() || is_read && ctx.gives_copies {
        found.into_iter().for_each(sink);
    }
}

/// The id of the conversation in a transcript, from its name or else from the file.
fn id_of(adapter: &dyn Adapter, unit: &Unit, ctx: &Ctx) -> Option<String> {
    adapter.id_in_name(unit).or_else(|| {
        // Whoever reads it later reports what is wrong with it.
        let (mut sub, mut id) = (ctx.survey(), None);
        // A damaged pack still tells whose it is.
        sub.set_ruled(true);
        read(adapter, unit, &Ask { subagents: true, only_id: true, ..Ask::default() }, &sub, &mut |c| id = Some(c.id));
        ctx.absorb_fd_flags(&sub);
        id
    })
}

/// Leaves one of the files that differ only in how they are compressed: the plain one,
/// or else the newest. Returns the others with the place of the one that stays.
fn take_compressed(s: &Configured, units: &mut Vec<Unit>) -> HashMap<PathBuf, Vec<Unit>> {
    let mut out: HashMap<PathBuf, Vec<Unit>> = HashMap::new();
    let mut same: HashMap<PathBuf, Vec<Unit>> = HashMap::new();
    let is_one = |u: &Unit| u.pack.is_none() && s.adapter.is_one_state(u);
    if !units.iter().any(|u| is_compressed(&u.path) && is_one(u)) {
        return out;
    }
    let (alone, all): (Vec<Unit>, Vec<Unit>) = std::mem::take(units).into_iter().partition(|u| !is_one(u));
    *units = alone;
    all.into_iter().for_each(|u| same.entry(plain(&u.path)).or_default().push(u));
    for mut states in same.into_values() {
        let time = |u: &Unit| u.path.metadata().ok().map(|m| (m.mtime(), m.mtime_nsec()));
        states.sort_by_cached_key(|u| (!is_compressed(&u.path), time(u), u.path.clone()));
        let Some(best) = states.pop() else { continue };
        if !states.is_empty() {
            out.insert(best.path.clone(), states);
        }
        units.push(best);
    }
    out
}

/// Leaves one state of each conversation that has compressed or packed ones: the copy
/// that the tool still has, or else the newest one. Returns the others with the place of
/// the one that stays.
pub fn take_older(s: &Configured, units: &mut Vec<Unit>, ctx: &Ctx) -> HashMap<PathBuf, Vec<Unit>> {
    let mut out = take_compressed(s, units);
    let mut states: HashMap<String, Vec<usize>> = HashMap::new();
    if units.iter().all(|u| u.pack.is_none()) {
        return out;
    }
    // The name of a file can change, and two conversations can have one name. A state
    // that does not tell its id stays by itself.
    let ids: Vec<Option<String>> = units.iter().map(|u| id_of(&*s.adapter, u, ctx)).collect();
    let named = || units.iter().zip(&ids).enumerate().filter_map(|(i, (u, id))| Some((i, u, id.clone()?)));
    for (i, _, id) in named().filter(|(_, u, _)| u.pack.is_some()) {
        states.entry(id).or_default().push(i);
    }
    let mut live: HashMap<String, usize> = HashMap::new();
    for (i, unit, name) in named().filter(|(_, u, _)| u.pack.is_none()) {
        if unit.place != Place::Archive {
            live.insert(name, i);
        } else if let Some(all) = states.get_mut(&name) {
            all.push(i);
        }
    }
    let mut stays: HashMap<usize, usize> = HashMap::new();
    for (name, all) in states {
        let best = live.get(&name).copied().or_else(|| {
            // Most have one state, which is not opened for this.
            let time = |i: &usize| if all.len() == 1 { None } else { s.time_of(&units[*i], ctx) };
            all.iter().copied().max_by_key(|i| {
                let unit = &units[*i];
                (time(i), unit.pack.is_none(), unit.size, &unit.path)
            })
        });
        let Some(best) = best else { continue };
        stays.extend(all.into_iter().filter(|i| *i != best).map(|i| (i, best)));
    }
    let paths: Vec<PathBuf> = units.iter().map(|u| u.path.clone()).collect();
    let all = std::mem::take(units);
    for (i, unit) in all.into_iter().enumerate() {
        match stays.get(&i) {
            Some(best) => {
                let own = out.remove(&unit.path).unwrap_or_default();
                out.entry(paths[*best].clone()).or_default().extend(own.into_iter().chain([unit]));
            }
            None => units.push(unit),
        }
    }
    out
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

/// The patterns of a tool, and the same files after somebody compressed them.
fn with_compressed(adapter: &dyn Adapter) -> Vec<String> {
    let is_text = |f: &String| adapter.reads_compressed() && (f.ends_with(".jsonl") || f.ends_with(".json"));
    let files = adapter.files().into_iter();
    files
        .flat_map(|f| if is_text(&f) { ["", ".zst", ".gz"].map(|end| format!("{f}{end}")).into() } else { vec![f] })
        .collect()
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
            files: if own.files.is_empty() { with_compressed(&*adapter) } else { own.files },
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
    /// The roots with their patterns replaced by the folders that match.
    pub fn roots(&self, ctx: &Ctx) -> Vec<(PathBuf, Place)> {
        self.roots.iter().flat_map(|(root, place)| self.expanded(root, ctx).into_iter().map(|r| (r, *place))).collect()
    }

    /// The roots from the config that are not on this computer.
    pub fn missing_roots(&self, ctx: &Ctx) -> Vec<PathBuf> {
        let own = self.roots.iter().filter(|(_, place)| *place == Place::Extra).map(|(root, _)| root);
        own.filter(|root| !self.expanded(root, ctx).iter().any(|r| r.exists())).cloned().collect()
    }

    /// True when the tool has a place for conversations here, also an empty one.
    pub fn has_store(&self, ctx: &Ctx) -> bool {
        let fixed = |file: &String| {
            let parts = file.split('/').take_while(|part| !part.contains(['*', '?']));
            parts.collect::<PathBuf>()
        };
        self.roots(ctx)
            .iter()
            .any(|(root, _)| root.is_file() || self.files.iter().any(|f| root.join(fixed(f)).exists()))
    }

    /// True when nothing on this computer matches the folder of an archive.
    pub fn lacks_archive(&self, root: &Path, ctx: &Ctx) -> bool {
        !self.expanded(root, ctx).iter().any(|r| r.exists())
    }

    /// The folders that a root with `*` or `?` stands for. Each of them stays
    /// inside one folder name.
    fn expanded(&self, root: &Path, ctx: &Ctx) -> Vec<PathBuf> {
        let is_pattern = |part: &std::ffi::OsStr| part.as_encoded_bytes().iter().any(|b| b"*?".contains(b));
        // A folder can have such a name too.
        if !is_pattern(root.as_os_str()) || root.symlink_metadata().is_ok() {
            return vec![root.to_owned()];
        }
        let is_absent =
            |e: &std::io::Error| matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory);
        let mut out = vec![PathBuf::new()];
        for part in root.components() {
            if !is_pattern(part.as_os_str()) {
                out.iter_mut().for_each(|p| p.push(part));
                continue;
            }
            let pattern = part.as_os_str().to_string_lossy();
            let mut next = Vec::new();
            for folder in &out {
                // A relative root counts from the folder where the command runs.
                let from = if folder.as_os_str().is_empty() { Path::new(".") } else { folder };
                let names = std::fs::read_dir(from)
                    .and_then(|entries| entries.map(|e| Ok(e?.file_name())).collect::<std::io::Result<Vec<_>>>());
                match names {
                    Ok(names) => next.extend(
                        names
                            .iter()
                            .filter(|n| glob::matches(&pattern, &n.to_string_lossy()) && !is_index(folder, n))
                            .map(|n| folder.join(n)),
                    ),
                    Err(e) if is_absent(&e) => {}
                    Err(e) => {
                        if crate::handles::is_fd_exhausted_io(&e) {
                            crate::handles::mark_fd_exhausted_thread();
                            ctx.mark_fd_real();
                        }
                        ctx.warn(self.adapter.id(), format!("a folder cannot be read: {}", e.kind()), Some(folder));
                    }
                }
            }
            out = next;
        }
        out.retain(|p| !p.symlink_metadata().is_err_and(|e| is_absent(&e)));
        out.sort();
        if out.is_empty() {
            ctx.warn(self.adapter.id(), "no folder matches this root", Some(root));
        }
        out
    }

    /// `None` for something that is not a regular file. A pipe with the name of a
    /// transcript is reported, as one [beside a conversation](files_below) is.
    /// `file` is what the path tells of it.
    fn unit(&self, file: Unit, ctx: &Ctx) -> Option<Unit> {
        let meta = match file.file().metadata() {
            Ok(meta) => meta,
            Err(e) => {
                self.lost(&file, file.file(), &format!("a file cannot be read: {}", e.kind()), ctx);
                return None;
            }
        };
        if !meta.is_file() && !meta.is_dir() {
            self.lost(&file, file.file(), "a file cannot be read: it is not a regular file", ctx);
        }
        // Not the time of modification: a copy or a restored file can have an
        // old one, and any program can set it. Nobody can set this one.
        let changed = meta.ctime().saturating_mul(1000);
        meta.is_file().then(|| Unit { size: meta.len(), changed, ..file })
    }

    /// Reports a file that cannot be opened at all. Its name can still tell to
    /// which conversations it belongs.
    fn lost(&self, unit: &Unit, path: &Path, what: &str, ctx: &Ctx) {
        self.adapter.named(unit).into_iter().for_each(|named| ctx.lose_named(self.adapter.id(), named));
        match self.adapter.owners(unit) {
            Some(names) => {
                let mut names = names.into_iter();
                names.next().into_iter().for_each(|name| ctx.lose(name));
                names.for_each(|name| ctx.lose_family(name));
                ctx.note(self.adapter.id(), what, Some(path), 1);
            }
            None => ctx.warn(self.adapter.id(), what, Some(path)),
        }
    }

    /// Nobody can read what a database there says about conversations in files. Only a rule
    /// depends on that.
    fn lose_database(&self, path: &Path, ctx: &Ctx) {
        ctx.lose_source(self.adapter.id());
        if ctx.doubts_all() {
            ctx.warn(self.adapter.id(), "a database cannot be read: it is not a regular file", Some(path));
        }
    }

    /// Reports a folder, or something that can be one, that cannot be read.
    fn missed_folder(&self, below: &str, path: &Path, what: &str, ctx: &Ctx) {
        let id = self.adapter.id();
        let folder = path.file_name().unwrap_or_default().to_string_lossy();
        self.adapter.in_folder(&folder).into_iter().for_each(|named| ctx.lose_named(id, named));
        let Some(names) = self.adapter.owners_in(below) else { return ctx.warn(id, what, Some(path)) };
        if names.is_empty() {
            ctx.lose_absent(id);
        }
        names.into_iter().for_each(|name| ctx.lose_family(name));
        ctx.note(id, what, Some(path), 1);
    }

    /// Reports a link that leads nowhere. There is no more than after deleting it, so
    /// only the conversation with its name is known to miss something.
    fn missed_link(&self, below: &str, link: &Unit, what: &str, ctx: &Ctx) {
        let (id, path) = (self.adapter.id(), link.file());
        ctx.lose(format!("{id}:{}", stem(path)));
        self.adapter.named(link).into_iter().for_each(|named| ctx.lose_named(id, named));
        self.adapter.owners_in(below).into_iter().flatten().for_each(|name| ctx.lose_family(name));
        ctx.note(id, what, Some(path), 1);
    }

    /// When this state of a conversation was written. A pack that does not tell is
    /// older than all others.
    fn time_of(&self, unit: &Unit, ctx: &Ctx) -> Option<i64> {
        let Some(packed) = &unit.pack else {
            return unit.path.metadata().ok().map(|m| m.mtime());
        };
        let what = match Pack::time_of(&packed.file, &stem(&unit.path), ctx.guard()) {
            Ok(Some(time)) => return Some(time),
            Ok(None) => NO_TRANSCRIPT.to_owned(),
            Err(e) => format!("{UNFINISHED}: {}", lines::why(&e)),
        };
        self.lost(unit, &packed.file, &what, ctx);
        None
    }

    /// The files of all roots, each once, however many roots lead to it.
    pub fn units(&self, ctx: &Ctx, seen: &mut HashSet<PathBuf>) -> Vec<Unit> {
        let mut out = Walked::default();
        if self.roots.iter().any(|(_, place)| *place == Place::Default) {
            for (path, why) in self.adapter.lost_settings(&ctx.env) {
                ctx.warn(self.adapter.id(), why, Some(&path));
            }
        }
        for (root, place) in self.roots(ctx) {
            self.walk(&root, place, &self.files, ctx, seen, &mut out);
        }
        out.done(self.tool(ctx))
    }

    /// The files of one archive folder.
    pub fn archive(&self, root: &Path, files: &[String], ctx: &Ctx, seen: &mut HashSet<PathBuf>) -> Vec<Unit> {
        let own = self.adapter.archive_files().unwrap_or_default();
        let files = if files.is_empty() { &own } else { files };
        let mut out = Walked::default();
        for root in self.expanded(root, ctx) {
            self.walk(&root, Place::Archive, files, ctx, seen, &mut out);
        }
        out.done(self.tool(ctx))
    }

    fn tool(&self, ctx: &Ctx) -> Tool {
        Tool {
            roots: self.roots(ctx).into_iter().map(|(root, _)| root).filter(|root| root.is_dir()).collect(),
            ..Tool::default()
        }
    }

    fn walk(
        &self,
        root: &Path,
        place: Place,
        files: &[String],
        ctx: &Ctx,
        seen: &mut HashSet<PathBuf>,
        out: &mut Walked,
    ) {
        let can_pack = place == Place::Archive && self.adapter.packs();
        let packs: Vec<&String> = files.iter().filter(|f| can_pack && is_pack(f)).collect();
        let globs: Vec<String> =
            files.iter().map(|f| if can_pack { f.replace("{name}", "*") } else { f.clone() }).collect();
        // The name in a pack is where a record of it would lie.
        let in_pack = |path: &Path, rel: &str| {
            let name = packs.iter().find_map(|p| name_in_pack(p, rel))?;
            Some(path.join(format!("{name}.jsonl")))
        };
        let as_unit = |path: &Path, inner: Option<PathBuf>| Unit {
            pack: inner.is_some().then(|| Packed { file: path.to_owned(), open: None }),
            path: inner.unwrap_or_else(|| path.to_owned()),
            root: root.to_owned(),
            place,
            size: 0,
            changed: 0,
            listed: Default::default(),
            ways: vec![],
            is_archived: false,
            tool: Default::default(),
        };
        let id = self.adapter.id();
        let looks_beside = self.adapter.looks_beside();
        let top = match root.canonicalize() {
            Ok(top) => top,
            // Most people do not have most tools. A root from the config is
            // different: somebody expects it to be there.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && place == Place::Default => {
                if self.adapter.drives_others() && !ctx.is_absent(root) {
                    self.lose_database(root, ctx);
                }
                return;
            }
            Err(e) => return ctx.warn(id, format!("a root cannot be read: {}", e.kind()), Some(root)),
        };
        let is_folder = top.is_dir();
        if index::is_reserved(root, is_folder) || index::is_reserved(&top, is_folder) {
            return;
        }
        if top != root {
            follow(root, &top, ctx);
        }
        if top.is_file() {
            // A root may name one file.
            out.listed.extend(looks_beside.then(|| top.clone()));
            let unit = self.unit(as_unit(&top, None), ctx);
            return out.units.extend(unit.filter(|_| seen.insert(top)));
        }
        // A link can lead to a folder that is also reached in another way, and each way can
        // find other files there. What is left of the patterns also ends a circle of links.
        let left = |rel: &str| -> Vec<Vec<usize>> {
            globs.iter().chain(&self.exclude).map(|pattern| glob::left(pattern, rel)).collect()
        };
        let is_excluded = |rel: &str| {
            let unpacked = plain(Path::new(rel));
            let names = [Some(rel), unpacked.to_str()];
            self.exclude.iter().any(|p| names.iter().flatten().any(|name| glob::matches(p, name)))
        };
        // The same for what the walk finds and for what it misses at the end.
        let is_database = |rel: &str| {
            self.adapter.has_database_beside_files()
                && (rel.ends_with(".db") || rel.ends_with(".sqlite"))
                && globs.iter().any(|p| glob::matches(p, rel))
        };
        let mut folders = HashSet::from([(top.clone(), left(""), false)]);
        let mut databases = HashSet::new();
        let mut todo = vec![(top.clone(), String::new())];
        while let Some((folder, below)) = todo.pop() {
            if ctx.expired() {
                return;
            }
            let entries = match std::fs::read_dir(&folder) {
                Ok(entries) => entries,
                Err(e) => {
                    if crate::handles::is_fd_exhausted_io(&e) {
                        crate::handles::mark_fd_exhausted_thread();
                        ctx.mark_fd_real();
                    }
                    self.missed_folder(&below, &folder, &format!("a folder cannot be read: {}", e.kind()), ctx);
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(e) => {
                        self.missed_folder(&below, &folder, &format!("a folder cannot be read: {}", e.kind()), ctx);
                        break;
                    }
                };
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let rel = if below.is_empty() { name.into_owned() } else { format!("{below}/{name}") };
                if is_excluded(&rel) {
                    continue;
                }
                let is_file = globs.iter().any(|p| glob::matches(p, &rel));
                let may_contain = globs.iter().any(|p| glob::may_contain(p, &rel));
                if !is_file && !may_contain {
                    continue;
                }
                let mut path = entry.path();
                let kind = entry.file_type().and_then(|kind| {
                    if !kind.is_symlink() {
                        return Ok(kind);
                    }
                    let real = path.canonicalize()?;
                    ctx.follow(root.join(&rel), real.clone());
                    let link = std::mem::replace(&mut path, real.clone());
                    follow(&link, &real, ctx);
                    Ok(path.metadata()?.file_type())
                });
                let is_database = is_database(&rel);
                if is_database {
                    ctx.saw(&entry.path());
                    databases.insert(entry.path());
                    out.listed.insert(entry.path());
                    ctx.saw(root);
                }
                // It can also be below a link that leads nowhere.
                let is_lost = is_database || kind.is_err() && self.adapter.drives_others();
                if is_lost && !kind.as_ref().is_ok_and(|kind| kind.is_file()) {
                    self.lose_database(&path, ctx);
                }
                match kind {
                    // Also when a link led there, or only the link has the name.
                    Ok(kind) if index::is_reserved(&path, kind.is_dir()) => {}
                    Ok(kind) if kind.is_dir() && index::is_reserved(Path::new(&rel), true) => {}
                    Ok(kind) if kind.is_dir() => {
                        if may_contain && folders.insert((path.clone(), left(&rel), self.adapter.is_archive(&rel))) {
                            todo.push((path, rel));
                        }
                    }
                    Ok(_) if !is_file => {}
                    Ok(_) => {
                        out.listed.extend(looks_beside.then(|| path.clone()));
                        // The first way to a file finds it, and each one tells something about it.
                        out.archived.extend(self.adapter.is_archive(&rel).then(|| path.clone()));
                        let way = top.join(&rel);
                        if way != path {
                            out.ways.entry(path.clone()).or_default().push(way);
                        }
                        if seen.insert(path.clone()) {
                            out.units.extend(self.unit(as_unit(&path, in_pack(&path, &rel)), ctx));
                        }
                    }
                    Err(e) => {
                        let what = format!("a link or a file cannot be followed: {}", e.kind());
                        if is_nowhere(&e) && path.is_symlink() {
                            self.missed_link(&rel, &as_unit(&path, in_pack(&path, &rel)), &what, ctx);
                        } else if is_file {
                            self.lost(&as_unit(&path, in_pack(&path, &rel)), &path, &what, ctx);
                        } else {
                            // It can be a folder with any number of files.
                            self.missed_folder(&rel, &path, &what, ctx);
                        }
                    }
                }
            }
        }
        // What was there a moment ago in the same request cannot be read now.
        let rel = |path: &Path| path.strip_prefix(&top).ok().map(|rel| rel.to_string_lossy().into_owned());
        for path in ctx.seen_below(&top).into_iter().filter(|path| !databases.contains(path)) {
            // An excluded folder counts for all that is in it.
            let is_left_out = |rel: &str| Path::new(rel).ancestors().any(|p| p.to_str().is_some_and(&is_excluded));
            if rel(&path).is_some_and(|rel| is_database(&rel) && !is_left_out(&rel)) {
                self.lose_database(&path, ctx);
            }
        }
    }
}

/// Remembers that this path led to the real one, with every other link on the way.
fn follow(from: &Path, real: &Path, ctx: &Ctx) {
    let mut last = from.to_owned();
    for step in steps(from).into_iter().filter(|step| step != real) {
        ctx.follow(std::mem::replace(&mut last, step.clone()), step);
    }
    ctx.follow(last, real.to_owned());
}

/// What a path becomes each time that the first link in it is replaced by its target.
fn steps(path: &Path) -> Vec<PathBuf> {
    // No system follows more links in one path.
    const MOST: usize = 40;
    let parts = |path: &Path| path.components().map(|part| part.as_os_str().to_owned()).collect::<Vec<_>>();
    let (mut done, mut rest) = (PathBuf::new(), VecDeque::from(parts(path)));
    let mut out = Vec::new();
    while let Some(part) = rest.pop_front() {
        if part == ".." {
            done.pop();
            continue;
        }
        let next = done.join(&part);
        let Ok(target) = next.read_link() else {
            done = next;
            continue;
        };
        if out.len() == MOST {
            break;
        }
        parts(&target).into_iter().rev().for_each(|part| rest.push_front(part));
        if target.is_absolute() {
            done = PathBuf::new();
        }
        while rest.front().is_some_and(|part| part == "..") {
            rest.pop_front();
            done.pop();
        }
        out.push(rest.iter().fold(done.clone(), |path, part| path.join(part)));
    }
    out
}

/// What the walks through the folders of one source found.
#[derive(Default)]
struct Walked {
    units: Vec<Unit>,
    listed: HashSet<PathBuf>,
    ways: HashMap<PathBuf, Vec<PathBuf>>,
    archived: HashSet<PathBuf>,
}

impl Walked {
    fn done(mut self, tool: Tool) -> Vec<Unit> {
        let (listed, tool) = (Arc::new(self.listed), Arc::new(tool));
        for unit in &mut self.units {
            unit.listed = listed.clone();
            unit.tool = tool.clone();
            unit.ways = self.ways.remove(unit.file()).unwrap_or_default();
            unit.is_archived = self.archived.contains(unit.file());
        }
        self.units
    }
}

/// True for the error of a link whose target does not exist, or that leads to itself.
pub(super) fn is_nowhere(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(e.kind(), NotFound | NotADirectory) || e.raw_os_error() == Some(nix::errno::Errno::ELOOP as i32)
}

/// Reads a small file beside the conversations, such as a list of titles. That
/// it does not exist is normal.
pub fn side_file(source: &str, path: &Path, ctx: &Ctx) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let limit = ctx.max_line as u64;
    match lines::open(path, ctx.guard()).and_then(|f| f.take(limit + 1).read_to_end(&mut bytes)) {
        Ok(_) if bytes.len() as u64 <= limit => Some(bytes),
        Ok(_) => {
            ctx.warn(source, "a file is larger than limits.line_mb and was skipped", Some(path));
            None
        }
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => None,
        Err(e) => {
            ctx.warn(source, format!("a file cannot be read: {}", lines::why(&e)), Some(path));
            None
        }
    }
}

/// What a list that all conversations of a tool share says about one of them.
#[derive(Default)]
pub struct Listing<T> {
    pub about: T,
    /// Each of its entries as it was stored.
    pub raw: Vec<String>,
}

impl<T: Clone> Listing<T> {
    /// The list is read once, and the rules hear its entries each time.
    pub fn hear(&self, ctx: &Ctx) -> T {
        self.raw.iter().for_each(|raw| ctx.hear(raw, Spot::Whole));
        self.about.clone()
    }
}

/// Whether this is the folder of an index, or a link to a folder that has its name.
fn is_index(folder: &Path, n: impl AsRef<Path>) -> bool {
    index::is_reserved(n.as_ref(), true) && folder.join(n).is_dir()
}

/// The names in a folder, without that of an index. That it does not exist is normal.
pub fn names_in(source: &str, folder: &Path, ctx: &Ctx) -> Vec<String> {
    // Without the state, the error comes again below.
    _ = lines::opened(folder, || Ok(((), folder.metadata()?)));
    let read = || -> std::io::Result<Vec<String>> {
        std::fs::read_dir(folder)?.map(|e| Ok(e?.file_name().to_string_lossy().into_owned())).collect()
    };
    match read() {
        Ok(names) => names.into_iter().filter(|n| !is_index(folder, n)).collect(),
        Err(e) => {
            if crate::handles::is_fd_exhausted_io(&e) {
                crate::handles::mark_fd_exhausted_thread();
                ctx.mark_fd_real();
            }
            if !matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) {
                ctx.warn(source, format!("a folder cannot be read: {}", e.kind()), Some(folder));
            }
            vec![]
        }
    }
}

/// The path without the ending of a compressed file.
pub fn plain(path: &Path) -> PathBuf {
    if is_compressed(path) { path.with_extension("") } else { path.to_owned() }
}

pub fn is_compressed(path: &Path) -> bool {
    path.extension().is_some_and(|end| end == "zst" || end == "gz")
}

/// The file at this path, or else a compressed one beside it.
pub fn existing(path: PathBuf) -> PathBuf {
    let with =
        |end: &str| path.with_file_name(format!("{}.{end}", path.file_name().unwrap_or_default().to_string_lossy()));
    if path.is_file() { path } else { ["zst", "gz"].map(with).into_iter().find(|p| p.is_file()).unwrap_or(path) }
}

/// The path of a plain file, and of the compressed ones that can be beside it.
pub fn copies(path: &Path) -> [PathBuf; 3] {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    ["", ".zst", ".gz"].map(|end| path.with_file_name(format!("{name}{end}")))
}

/// What the settings of a tool say in every copy of their file, the plain one first, and
/// the copies that cannot be read. `None` for a file that says nothing.
pub fn settings(path: &Path) -> Vec<(PathBuf, Result<serde_json::Value, String>)> {
    const MOST: u64 = 4 << 20;
    let read = |path: &Path| -> Result<Option<serde_json::Value>, String> {
        match path.metadata() {
            Ok(meta) if !meta.is_file() => return Ok(None),
            Err(e) if is_nowhere(&e) => return Ok(None),
            _ => {}
        }
        let mut bytes = Vec::new();
        let guard = Guard { deadline: None, max_unpacked: 1 << 30 };
        lines::open(path, guard)
            .and_then(|file| file.take(MOST + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("the settings cannot be read: {}", lines::why(&e)))?;
        if bytes.len() as u64 > MOST {
            return Err("the settings are too large to be read".into());
        }
        let text = without_comments(&crate::json::text_of(bytes));
        let text = text.trim_start_matches('\u{feff}').trim();
        if text.is_empty() {
            return Ok(None);
        }
        let value = serde_json::from_str(text).ok().filter(serde_json::Value::is_object);
        value.map(Some).ok_or_else(|| "the settings are damaged".into())
    };
    copies(path).into_iter().filter_map(|path| read(&path).transpose().map(|value| (path, value))).collect()
}

/// The folder that the settings name with these keys, one below the other.
pub fn folder_in(settings: &serde_json::Value, keys: &[&str]) -> Result<Option<String>, String> {
    const INVALID: &str = "the settings name no valid folder";
    let mut value = settings;
    for key in keys {
        value = match value.get(key) {
            Some(value) => value,
            None if value.is_object() => return Ok(None),
            None => return Err(INVALID.into()),
        };
        if value.is_null() {
            return Ok(None);
        }
    }
    value.as_str().map(|text| Some(text.to_owned())).ok_or_else(|| INVALID.into())
}

/// JSON without `//` and `/* */`, which some tools allow in their settings.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['"', '/']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with("//") {
            rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, after)| after);
        } else {
            let mut is_escaped = false;
            let is_end = |c: char| {
                let ends = c == '"' && !is_escaped;
                is_escaped = c == '\\' && !is_escaped;
                ends
            };
            let text = rest.strip_prefix('"');
            let end = text.map_or(1, |text| text.find(is_end).map_or(rest.len(), |end| end + 2));
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        }
    }
    out + rest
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
    records_while(source, unit, ctx, |number, line| each(number, line).map(|()| true));
}

/// The same, until `each` returns `Some(false)`. A file can have gigabytes after the
/// record that says that nobody asked for it.
pub fn records_while(source: &str, unit: &Unit, ctx: &Ctx, mut each: impl FnMut(u64, &str) -> Option<bool>) {
    let mut beside = Beside::new(source, unit, ctx);
    ctx.hear_lines(unit.size, |hear| {
        lines_while(source, unit, ctx, |number, line| {
            hear(number, line);
            beside.look(number, line);
            each(number, line)
        });
    });
    beside.hear(source, ctx);
}

/// Whether a file in a pack can be the transcript of a subagent. Tools put them in a
/// folder of their own, and old versions beside the session. What `read` makes of it
/// decides.
fn is_subagent(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut above = path.ancestors().skip(1).filter(|a| a.file_name().is_some_and(|n| n != "."));
    name.starts_with("agent-")
        && name.ends_with(".jsonl")
        && (above.clone().next().is_none() || above.any(|a| a.ends_with("subagents")))
}

/// Whether the transcript with this path, but without its ending, is checked with
/// other conversations of the family. What lies beside it is checked there too.
fn is_member(transcript: &Path, ctx: &Ctx) -> bool {
    ["jsonl", "jsonl.zst", "jsonl.gz"].iter().any(|end| {
        let mut path = transcript.as_os_str().to_owned();
        path.push(".");
        path.push(end);
        ctx.is_checked(Path::new(&path))
    })
}

/// Every file in a folder that nobody checks otherwise, with its name. The place can
/// be a file too. That it does not exist is normal.
fn files_below(source: &str, place: &Path, ctx: &Ctx) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut add = |path: PathBuf| {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // A transcript can also be reached by a link.
        let real = if path.is_symlink() { path.canonicalize().unwrap_or(path) } else { path };
        if !ctx.is_checked(&real) {
            out.push((real, name));
        }
    };
    if place.is_file() {
        add(place.to_owned());
        return out;
    }
    let mut todo = vec![place.to_owned()];
    while let Some(folder) = todo.pop() {
        for name in names_in(source, &folder, ctx) {
            if ctx.expired() {
                return vec![];
            }
            let path = folder.join(&name);
            match path.symlink_metadata() {
                Ok(meta) if meta.is_dir() => todo.push(path),
                Ok(meta) if meta.is_file() || meta.is_symlink() && path.is_file() => add(path),
                _ => ctx.warn(source, "a file beside a conversation cannot be read", Some(&path)),
            }
        }
    }
    out
}

fn hear_folder(source: &str, folder: &Path, ctx: &Ctx) {
    for (path, _) in files_below(source, folder, ctx) {
        hear_file(source, &path, Spot::About, ctx);
    }
}

fn hear_file(source: &str, path: &Path, spot: Spot, ctx: &Ctx) {
    if !ctx.expired()
        && !ctx.is_cancelled()
        && let Some(bytes) = side_file(source, path, ctx)
    {
        ctx.hear(&String::from_utf8_lossy(&bytes), spot);
        ctx.done(path);
    }
}

/// The files in the folder beside a transcript that has its name. Tools put long
/// results there. Only the rules look at them.
struct Beside {
    /// The name of the folder, as a record would write it.
    folder: String,
    /// Each file with its name and the first line that names it.
    files: Vec<(PathBuf, String, Option<u64>)>,
}

impl Beside {
    fn new(source: &str, unit: &Unit, ctx: &Ctx) -> Self {
        let folder = unit.path.with_file_name(stem(&unit.path));
        let is_there = ctx.checks() && unit.pack.is_none() && folder != unit.path;
        let files = if is_there { files_below(source, &folder, ctx) } else { vec![] };
        let files = files.into_iter().map(|(path, name)| (path, name, None)).collect();
        Self { folder: format!("{}/", stem(&unit.path)), files }
    }

    fn look(&mut self, number: u64, line: &str) {
        if !self.files.is_empty() && line.contains(&self.folder) {
            for (_, name, at) in self.files.iter_mut().filter(|(.., at)| at.is_none()) {
                *at = line.contains(name.as_str()).then_some(number);
            }
        }
    }

    fn hear(self, source: &str, ctx: &Ctx) {
        for (path, _, at) in self.files {
            hear_file(source, &path, at.map_or(Spot::About, Spot::Line), ctx);
        }
    }
}

/// The same for a file that holds several conversations. Here, `each` has to
/// pass every line to `ctx.hear_about`, with the id of its conversation.
pub fn records_of_many(source: &str, unit: &Unit, ctx: &Ctx, mut each: impl FnMut(u64, &str) -> Option<()>) {
    lines_while(source, unit, ctx, |number, line| each(number, line).map(|()| true));
}

fn lines_while(source: &str, unit: &Unit, ctx: &Ctx, mut each: impl FnMut(u64, &str) -> Option<bool>) {
    let path = Some(unit.path.as_path());
    let open = unit.pack.as_ref().and_then(|p| p.open.clone());
    let opened = match open {
        Some(pack) => {
            let pack = Box::new(std::io::BufReader::with_capacity(1 << 18, pack));
            Ok(Picked::All(Lines::new(pack, ctx.max_line)))
        }
        None => Picked::open(&unit.path, ctx),
    };
    let mut lines = match opened {
        Ok(lines) => lines,
        Err(e) => {
            return ctx.warn(source, format!("a file cannot be read: {}", lines::why(&e)), path);
        }
    };
    // Aider writes plain text, and there an escape is what somebody typed.
    let is_json = plain(&unit.path).extension().is_none_or(|end| end != "md");
    let (mut bad, mut long, mut half) = (0, 0, 0);
    let mut is_empty = true;
    loop {
        if ctx.is_cancelled() {
            ctx.leave_out("the family is already hidden");
            break;
        }
        if ctx.expired() {
            break;
        }
        match lines.next_line() {
            Ok(None) => {
                if is_empty {
                    ctx.leave_empty("it is empty, as a tool can leave it when nothing was said");
                }
                break;
            }
            Ok(Some(Line::TooLong { .. })) => long += 1,
            Ok(Some(Line::Text { number, bytes, ended })) => {
                let bytes = if number == 1 { bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes) } else { bytes };
                if bytes.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let is_first = is_empty;
                is_empty &= bytes.trim_ascii().is_empty();
                let read = if is_json {
                    crate::json::with_record(bytes, |text| each(number, text))
                } else {
                    each(number, &String::from_utf8_lossy(bytes))
                };
                match read {
                    Some(true) => {}
                    Some(false) => break,
                    None if ended => bad += 1,
                    None => half += 1,
                }
                if ctx.is_noted
                    && let Some(line) = lines.last()
                {
                    ctx.picked(line, is_first);
                }
                #[cfg(test)]
                crate::index::tests::meanwhile("line", &unit.path);
            }
            Err(e) => {
                let why = lines::why(&e);
                match &unit.pack {
                    Some(packed) => ctx.warn(source, format!("{UNFINISHED}: {why}"), Some(&packed.file)),
                    None => ctx.warn(source, format!("a file is cut off or damaged, read up to there: {why}"), path),
                }
                break;
            }
        }
    }
    if let Some(pack) = unit.pack.as_ref().and_then(|p| p.open.as_ref()).filter(|_| bad + half > 0) {
        // Nobody is still writing it, so this is damage.
        pack.fail();
    }
    if let Some(longest) = lines.longest().filter(|_| ctx.is_noted) {
        ctx.measured(longest);
    }
    ctx.done(&unit.path);
    ctx.warn_many(source, "lines are not valid records and were skipped", path, bad);
    ctx.warn_many(source, "lines are longer than limits.line_mb and were skipped", path, long);
    ctx.warn_many(source, "last lines are unfinished, probably still being written", path, half);
}

#[cfg(test)]
thread_local! {
    /// How often this thread has asked for a name in its common form.
    pub static ALIKE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_a_tool_changed_still_names_the_conversation() {
        let names: HashSet<String> = ["g:a.b", "g:a_b", "g:abcdefgh-1", "h:a.b"].map(str::to_owned).into();
        let of = |named: Named| named.of("g", &Names::new(&names));
        assert_eq!(of(Named::Whole("a_b".into())), ["g:a_b"]);
        assert_eq!(of(Named::Safe("a_b".into())), ["g:a.b", "g:a_b"]);
        assert_eq!(of(Named::Start("abcdefgh".into())), ["g:abcdefgh-1"]);
    }

    /// The table only makes it faster: each name is compared with each conversation here.
    #[test]
    fn the_table_of_names_finds_what_a_look_at_each_one_finds() {
        let ends =
            ["", "a", "abcdefg", "abcdefgh", "abcdefgh-1", "ABC-defg", "abc-defg-1", "a.b", "a_b", "12-ab", "a-"];
        let more = ["caf\u{e9}1234", "cafe\u{301}1234", "caf_1234", "\u{e9}", "-", "-abcdefgh", "a:b", "\u{130}x"];
        let ends = || ends.into_iter().chain(more);
        let starts = ["", "x-", "session-", "session-2030-01-02T10-00-", "session-2030-01-02T10-00-12-", "\u{e9}-"];
        let ids: Vec<String> = starts.iter().flat_map(|start| ends().map(move |end| format!("{start}{end}"))).collect();
        let names: HashSet<String> =
            ids.iter().flat_map(|id| ["g", "h"].map(|source| format!("{source}:{id}"))).collect();
        let table = Names::new(&names);
        let mut found = 0;
        for id in &ids {
            let forms = [Named::Whole, Named::Safe, Named::Start, Named::Short].map(|form| form(id.clone()));
            for named in forms.into_iter().chain([Named::start(id, "-")]) {
                let is_it = |name: &&String| name.strip_prefix("g:").is_some_and(|id| named.is(id));
                let mut each: Vec<_> = names.iter().filter(is_it).cloned().collect();
                each.sort();
                found += each.len();
                assert_eq!(named.of("g", &table), each, "{named:?}");
            }
        }
        assert!(found > 1000, "{found}");
    }

    #[test]
    fn the_start_of_an_id_at_the_end_of_a_name_is_found() {
        let is = |id: &str, name: &str| Named::Short(name.into()).is(id);
        let time = "session-2030-01-02T10-00-";
        for (id, end) in [
            ("abcdefgh-1", "abcdefgh"),
            ("abc-defg-1", "abc-defg"),
            ("abcdefg-1", "abcdefg-"),
            ("AbC-defg-1", "aBc-DEFG"),
            // One letter with its accent, and the letter and the accent as two.
            ("caf\u{e9}1234-1", "cafe\u{301}1234"),
            ("caf\u{e9}1234-1", "caf_1234"),
            // Shorter and longer than usual.
            ("abcdefgh-1", "abcd"),
            ("abcdefgh-1", "abcdefgh-1"),
        ] {
            assert!(is(id, &format!("{time}{end}")), "{id}, {end}");
        }
        for (id, end) in [("abcdefgh-1", "bbcdefgh"), ("defg-1", "abc-defg"), ("abcdefgh-1", "abcdefgh-2"), ("a", "")] {
            assert!(!is(id, &format!("{time}{end}")), "{id}, {end}");
        }
        // The time can have seconds and a `Z`.
        for time in ["10-00Z", "10-00-00", "10-00-00Z"] {
            let name = |end: &str| format!("session-2030-01-02T{time}-{end}");
            for end in ["a-b-cdef", "a-b-cd", "a-b", "a-b-cdef-1"] {
                assert!(is("a-b-cdef-1", &name(end)), "{time}, {end}");
            }
            for end in ["b-cd", "a-b-cdef-2", ""] {
                assert!(!is("a-b-cdef-1", &name(end)), "{time}, {end}");
            }
        }
        // These digits can be the seconds, or a part of the id.
        assert!(is("12-ab-cd-1", &format!("{time}12-ab")) && is("ab-cd-ef-1", &format!("{time}12-ab-cd")));
        assert!(!is("2-ab-cd-1", &format!("{time}12-ab")) && !is("ab-cd-ef-1", &format!("{time}123-ab-cd")));
        // Without a time, what follows the last hyphen names it, or all of it.
        assert!(is("abcdefgh-1", "session-abcdefgh"));
        assert!(is("session-a-b", "session-a-b"));
        assert!(!is("abcdefgh-1", "session-other"));
    }
}

#[cfg(test)]
pub mod testing {
    //! Helpers for adapter tests.
    use super::*;
    use crate::exclude::Exclusions;
    use std::sync::Arc;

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

    pub fn unit_at(path: &Path, root: &Path) -> Unit {
        let size = path.metadata().unwrap().len();
        Unit {
            path: path.to_owned(),
            root: root.to_owned(),
            place: Place::Extra,
            size,
            changed: 0,
            pack: None,
            listed: Default::default(),
            ways: vec![],
            is_archived: false,
            tool: Default::default(),
        }
    }

    /// Reads one root with one adapter. The conversations are sorted by id.
    /// Each warning is returned as `count message`.
    pub fn read_root(adapter: &dyn Adapter, root: &Path, ask: &Ask) -> (Vec<Conversation>, Vec<String>) {
        let ctx = Ctx::new(Env { home: "/nowhere/me".into(), ..Env::default() }, None);
        let source = configured(&Settings::default(), &ctx.env).into_iter().find(|c| c.adapter.id() == adapter.id());
        let mut source = source.expect("the adapter is in builtin()");
        source.roots = vec![(root.to_owned(), Place::Default)];
        let mut out = Vec::new();
        for unit in source.units(&ctx, &mut HashSet::new()) {
            adapter.read(&unit, ask, &ctx, &mut |c| out.push(c));
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        (out, ctx.warnings().into_iter().map(|w| format!("{} {}", w.count, w.message)).collect())
    }

    /// Reads one root as the exclusion list does. Returns the conversations in
    /// which the word "Juniper Bay" was heard, and what was lost.
    pub fn listen_to(adapter: &dyn Adapter, root: &Path) -> (Vec<String>, Lost) {
        let env = Env { home: "/nowhere/me".into(), ..Env::default() };
        let list = root.join("exclude.toml");
        std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]").unwrap();
        let list = Arc::new(Exclusions::load(Some(list.to_str().unwrap()), None, &env).unwrap());
        let ctx = Ctx::new(env, None).quiet(Some(list.clone()));
        let mut source = configured(&Settings::default(), &ctx.env)
            .into_iter()
            .find(|c| c.adapter.id() == adapter.id())
            .expect("the adapter is in builtin()");
        source.roots = vec![(root.to_owned(), Place::Default)];
        let (mut heard, mut lost) = (Vec::new(), Lost::default());
        for unit in source.units(&ctx, &mut HashSet::new()) {
            let mut ids = Vec::new();
            let mut read = |id: Option<String>, sink: &mut dyn FnMut(Conversation)| {
                let ctx = ctx.one();
                let ask = Ask { hidden: true, subagents: true, old_titles: true, id, ..Ask::default() };
                adapter.read(&unit, &ask, &ctx, sink);
                lost.unit |= ctx.lost().unit;
                lost.add(ctx.lost());
                ctx
            };
            read(None, &mut |c| ids.push((c.id, c.folders)));
            for (id, folders) in ids {
                if list.hides(&folders, &read(Some(id.clone()), &mut |_| ()).heard(&id)) {
                    heard.push(id);
                }
            }
        }
        heard.sort();
        heard.dedup();
        (heard, lost)
    }

    /// The database is there when the folder is listed, and gone when a file is read.
    pub fn unsure_once_the_database_is_gone(adapter: &dyn Adapter, files: &[(&str, &str)], database: &str) {
        for (is_there, is_link) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            for (name, text) in files {
                std::fs::create_dir_all(dir.path().join(name).parent().unwrap()).unwrap();
                std::fs::write(dir.path().join(name), text).unwrap();
            }
            let database = dir.path().join(database);
            if is_link {
                std::fs::write(dir.path().join("elsewhere"), "").unwrap();
                std::os::unix::fs::symlink(dir.path().join("elsewhere"), &database).unwrap();
            } else if is_there {
                std::fs::write(&database, "").unwrap();
            }
            let ctx = Ctx::new(Env::default(), None);
            let source =
                configured(&Settings::default(), &ctx.env).into_iter().find(|c| c.adapter.id() == adapter.id());
            let mut source = source.unwrap();
            source.roots = vec![(dir.path().to_owned(), Place::Default)];
            let units = source.units(&ctx, &mut HashSet::new());
            let _ = std::fs::remove_file(&database);
            let mut unsure = Vec::new();
            for unit in units.iter().filter(|unit| unit.path.extension().is_some_and(|end| end != "db")) {
                let ctx = ctx.quiet(None).one();
                adapter.read(unit, &Ask::default(), &ctx, &mut |c| unsure.push(c.is_unsure));
                assert_eq!(ctx.lost().names.len(), usize::from(is_there), "a list hides it too");
            }
            assert_eq!(unsure, [is_there]);
        }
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

    /// The exclusion list has to see what a tool recorded, also where the
    /// adapter does not look. Each file here has the word in a field that no
    /// adapter knows. The databases have the same test in their own modules.
    #[test]
    fn every_text_format_is_heard_whole_and_says_what_it_lost() {
        const ODD: &str = r#""odd":{"deep":["for Juniper Bay"]}"#;
        let jsonl = |lines: &[&str]| format!("{}\n", lines.join("\n"));
        let claude = r#"{"type":"user","cwd":"/w","message":{"role":"user","content":"hello there"},ODD}"#;
        let codex = [
            r#"{"type":"session_meta","payload":{"id":"s1","cwd":"/w"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello there"}]},ODD}"#,
        ];
        let gemini =
            r#"{"sessionId":"s1","projectHash":"x","messages":[{"id":"1","type":"user","content":"hello there",ODD}]}"#;
        let logs = r#"[{"sessionId":"s1","messageId":0,"type":"user","message":"hello there",ODD},
            {"sessionId":"s2","messageId":0,"type":"user","message":"hello again"}]"#;
        let checkpoint = r#"[{"role":"user","parts":[{"text":"hello there"}],ODD}]"#;
        let qwen = r#"{"sessionId":"s1","type":"user","cwd":"/w","message":{"role":"user","parts":[{"text":"hello there"}]},ODD}"#;
        let goose = [
            r#"{"working_dir":"/w","description":"x",ODD}"#,
            r#"{"role":"user","created":1,"content":[{"type":"text","text":"hello there"}]}"#,
        ];
        let cline = r#"[{"ts":1,"type":"say","say":"text","text":"hello there",ODD}]"#;
        let item = r#"{"id":"s1","task":"hello there","workspace":"/w",ODD}"#;
        let session =
            r#"{"version":1,"agent":"lead","sessionId":"s1","messages":[{"role":"user","content":"hello there"}],ODD}"#;
        let dev = r#"{"sessionId":"s1","title":"x","workspaceDirectory":"/w","history":[{"message":{"role":"user","content":"hello there"}}],ODD}"#;
        let pi = [
            r#"{"type":"session","id":"s1","cwd":"/w"}"#,
            r#"{"type":"message","message":{"role":"user","content":"hello there"},ODD}"#,
        ];
        let kimi = r#"{"role":"user","content":"hello there",ODD}"#;
        let state = "{ODD}";
        let info = r#"{"id":"s1","directory":"/w","title":"x",ODD}"#;
        // The adapter, the file with the word, the text of it, and what else is
        // there. The last column is the conversation.
        type Row<'a> = (&'a str, &'a str, String, Vec<(&'a str, &'a str)>, &'a str);
        let rows: Vec<Row> = vec![
            ("claude", "projects/p/s1.jsonl", jsonl(&[claude]), vec![], "s1"),
            ("codex", "sessions/rollout-1.jsonl", jsonl(&codex), vec![], "rollout-1"),
            ("gemini", "tmp/x/chats/session-1.json", gemini.into(), vec![], "s1"),
            ("gemini", "tmp/x/chats/session-1.jsonl", jsonl(&[gemini]), vec![], "s1"),
            ("gemini", "tmp/x/logs.json", logs.into(), vec![], "s1"),
            ("gemini", "tmp/x/checkpoint-a.json", checkpoint.into(), vec![], "checkpoint-a-x"),
            ("qwen", "projects/w/chats/s1.jsonl", jsonl(&[qwen]), vec![], "s1"),
            ("goose", "sessions/s1.jsonl", jsonl(&goose), vec![], "s1"),
            ("cline", "tasks/s1/ui_messages.json", cline.into(), vec![], "s1"),
            ("cline", "tasks/s1/history_item.json", item.into(), vec![("tasks/s1/ui_messages.json", "[]")], "s1"),
            ("cline", "sessions/s1/s1.messages.json", session.into(), vec![], "s1"),
            ("continue", "sessions/s1.json", dev.into(), vec![], "s1"),
            ("pi", "sessions/w/s1.jsonl", jsonl(&pi), vec![], "s1"),
            ("kimi", "sessions/w/s1/context.jsonl", jsonl(&[kimi]), vec![], "s1"),
            ("kimi", "sessions/w/s1/state.json", state.into(), vec![("sessions/w/s1/context.jsonl", "")], "s1"),
            ("opencode", "storage/session/p/s1.json", info.into(), vec![], "s1"),
        ];
        let is_file = |s: &dyn Adapter| s.archive_files().is_some();
        for adapter in builtin().iter().filter(|a| is_file(&***a) && a.id() != "aider") {
            assert!(rows.iter().any(|r| r.0 == adapter.id()), "{} has no row here", adapter.id());
        }
        for (id, name, text, more, conversation) in rows {
            let adapter = builtin().into_iter().find(|a| a.id() == id).unwrap();
            let run = |text: &str| {
                let dir = tempfile::tempdir().unwrap();
                for (name, text) in more.iter().copied().chain([(name, text)]) {
                    let path = dir.path().join(name);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, text).unwrap();
                }
                listen_to(&*adapter, dir.path())
            };
            let (heard, lost) = run(&text.replace("ODD", ODD));
            assert_eq!(lost, Lost::default(), "{name}");
            assert_eq!(heard.len(), 1, "{name}: {heard:?}");
            assert!(heard[0].starts_with(conversation), "{name}: {heard:?}");
            assert!(run(&text.replace("ODD", r#""odd":1"#)).0.is_empty(), "the control: {name}");
            // The same file, cut off in the middle.
            let (_, lost) = run(&text[..text.len() * 2 / 3]);
            assert!(lost.unit, "{name}: {lost:?}");
        }
        // Aider writes plain text, and one file has many conversations.
        let text = "\n# aider chat started at 2030-01-02 10:00:00\n\n#### hello  \n\n> for Juniper Bay  \n\
                    \n# aider chat started at 2030-01-03 10:00:00\n\n#### hello  \n";
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("shop")).unwrap();
        std::fs::write(dir.path().join("shop/.aider.chat.history.md"), text).unwrap();
        let aider = builtin().into_iter().find(|a| a.id() == "aider").unwrap();
        let (heard, lost) = listen_to(&*aider, dir.path());
        assert!(heard.len() == 1 && heard[0].ends_with("2030-01-02T10-00-00"), "{heard:?}");
        assert_eq!(lost, Lost::default());
    }

    /// A read whose error disappears would open the exclusion list. The readers
    /// in this module report it, so an adapter opens nothing itself.
    #[test]
    fn no_adapter_opens_a_file_past_the_report() {
        // Where the error is reported in another way, or hides nothing.
        let known = [
            ("codex.rs", 1, "looks for an old format, for `sources`"),
            ("gemini.rs", 1, "`names` tells its caller"),
            ("t3code.rs", 1, "the name is only for a link"),
            ("zed.rs", 1, "looks for old formats, for `sources`"),
        ];
        let mut seen = 0;
        for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sources")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name == "mod.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let code = text.split("\n#[cfg(test)]").next().unwrap();
            let count: usize = ["fs::read", "read_dir(", "File::open", "read_to_string(", "small_regular_file("]
                .iter()
                .map(|call| code.matches(call).count())
                .sum::<usize>()
                - code.matches("fs::read_dir(").count()
                - code.matches("fs::read_to_string(").count();
            let allowed = known.iter().find(|k| k.0 == name).map_or(0, |k| k.1);
            assert_eq!(count, allowed, "{name}: use `side_file` or `names_in`, which report what is lost");
            seen += count;
        }
        assert_eq!(seen, 4, "the search finds the known ones");
    }

    #[test]
    fn the_name_in_a_pack_is_the_shortest_that_fits() {
        for (pattern, path, want) in [
            ("{name}.tar.gz", "s1.tar.gz", Some("s1")),
            ("**/{name}.*.tar.gz", "a/b/s1.5.6.tar.gz", Some("s1")),
            ("*/{name}.tgz", "é/é.tgz", Some("é")),
            ("day-?-{name}.tar.gz", "day-1-s1.tar.gz", Some("s1")),
            ("{name}.tar.gz", "a/s1.tar.gz", None),
            ("{name}.tar.gz", ".tar.gz", None),
            ("{name}.jsonl", "s1.jsonl", None),
        ] {
            assert_eq!(name_in_pack(pattern, path).as_deref(), want, "{pattern} {path}");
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
            assert_eq!(cells[4], if adapter.packs() { "Yes" } else { "No" }, "{name}");
        }
    }

    /// A folder can hold thousands of files. After the time limit none is listed or read.
    #[test]
    fn files_beside_a_transcript_are_left_when_the_time_is_over() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "Juniper Bay").unwrap();
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]";
        let env = crate::context::Env::default();
        let list = std::sync::Arc::new(crate::exclude::Exclusions::load(None, Some(rules), &env).unwrap());
        for (deadline, is_read) in [(None, true), (Some(std::time::Instant::now()), false)] {
            let ctx = Ctx::new(crate::context::Env::default(), deadline).quiet(Some(list.clone()));
            assert_eq!(files_below("t", dir.path(), &ctx).len(), usize::from(is_read), "listed");
            hear_file("t", &file, Spot::About, &ctx);
            assert_eq!(!ctx.heard("a").is_empty(), is_read, "read");
        }
    }
}
