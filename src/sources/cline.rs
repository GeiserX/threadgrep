//! Cline and its descendant Roo Code. Two layouts share this adapter:
//!
//! - One folder per task, `tasks/<id>/`, in the extension's global storage or in
//!   `~/.cline/data`: `ui_messages.json` (once `claude_messages.json`) is what
//!   the person saw, `api_conversation_history.json` is what the model got.
//!   Folders are in `state/taskHistory.json` (Cline) or in the task's own
//!   `history_item.json` (Roo Code).
//! - Since the rewrite on the Cline SDK, one folder per session,
//!   `sessions/<id>/`, in `~/.cline/data`: `<id>.messages.json`, the manifest
//!   `<id>.json`, and one `<agent>.messages.json` per subagent.
//!
//! `db/sessions.db` only indexes the second layout, so it is not read.
//!
//! Format, <https://github.com/cline/cline>:
//! `sdk/packages/shared/src/storage/paths.ts`,
//! `sdk/packages/core/src/services/session-artifacts.ts`, `session-data.ts`,
//! `sdk/packages/core/src/session/user-run-messages.ts`,
//! `sdk/packages/shared/src/prompt/format.ts`,
//! `apps/vscode/src/sdk/legacy-state-reader.ts`, `legacy-task-handling.ts`,
//! `apps/vscode/src/shared/ExtensionMessage.ts`; for older versions
//! `src/core/storage/disk.ts` and `src/core/task/index.ts` at tag v3.80.0 and
//! `src/core/Cline.ts` at tag v2.0.0.
//! Format, <https://github.com/RooCodeInc/Roo-Code>:
//! `src/core/task-persistence/`, `src/utils/storage.ts`,
//! `packages/types/src/history.ts`, `packages/types/src/message.ts`,
//! `packages/vscode-shim/src/utils/paths.ts`.

use super::{Adapter, Ask, Listing, Named, Place, Unit, copies, existing, plain};
use crate::context::{Ctx, Env};
use crate::exclude::Spot;
use crate::facts::{Stamp, stamp};
use crate::injected;
use crate::json::{self, Raw};
use crate::model::{Conversation, Message, Role};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct Cline;

const ID: &str = "cline";

const UI: &str = "ui_messages.json";
const API: &str = "api_conversation_history.json";
/// The name of the first file until the middle of 2024.
const OLD: &str = "claude_messages.json";
const SESSION: &str = ".messages.json";

/// Data folders of VS Code and the editors made from it.
const EDITORS: [&str; 11] = [
    "Code",
    "Code - Insiders",
    "Code - OSS",
    "VSCodium",
    "Cursor",
    "Windsurf",
    "Windsurf - Next",
    "Trae",
    "Kiro",
    "Positron",
    "Antigravity",
];

/// Where the same editors keep their data on a computer they reach over ssh.
const SERVERS: [&str; 5] =
    [".vscode-server", ".vscode-server-insiders", ".vscodium-server", ".cursor-server", ".windsurf-server"];

const EXTENSIONS: [&str; 3] =
    ["saoudrizwan.claude-dev", "rooveterinaryinc.roo-cline", "rooveterinaryinc.roo-code-nightly"];

/// `LEGACY_RESUME_MODEL_WARNING`: divides an old task from its continuation.
const RESUMED: &str = "Warning: this is a legacy conversation, which means tool names may have changed.";

/// What Cline sends in the user's name. Newer versions mark most of these in
/// the metadata, older ones do not.
const SYNTHETIC: [&str; 8] = [
    "[TASK RESUMPTION]",
    "[SYSTEM] This run is not complete until you call",
    "<hook_context",
    "Context summary:\n\n",
    "The user approved switching to act mode. Continue with the approved plan now.",
    "Previous turn ended unexpectedly. Continue from where you left off.",
    "Your previous response was cut off because it reached the model's output-token limit",
    RESUMED,
];

/// Tools whose input is something the agent says, and the field that holds it.
const SPEECH: [(&str, &str); 6] = [
    ("ask_question", "question"),
    ("ask_followup_question", "question"),
    ("plan_mode_respond", "response"),
    ("act_mode_respond", "response"),
    ("attempt_completion", "result"),
    ("submit_and_exit", "summary"),
];

/// Tools that old versions called with tags inside the answer.
const TAG_TOOLS: [&str; 18] = [
    "execute_command",
    "read_file",
    "write_to_file",
    "replace_in_file",
    "apply_diff",
    "insert_content",
    "search_and_replace",
    "search_files",
    "list_files",
    "list_code_definition_names",
    "browser_action",
    "use_mcp_tool",
    "access_mcp_resource",
    "load_mcp_documentation",
    "codebase_search",
    "update_todo_list",
    "switch_mode",
    "new_task",
];

/// One message of any of the files. The tool's own view of a chat has `say` or
/// `ask`, everything that was sent to a model has `role`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(borrow)]
    ts: Raw<'a>,
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    say: Raw<'a>,
    #[serde(borrow)]
    ask: Raw<'a>,
    #[serde(borrow)]
    context_condense: Raw<'a>,
    #[serde(borrow)]
    id: Raw<'a>,
    #[serde(borrow)]
    role: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    metadata: Raw<'a>,
    #[serde(borrow)]
    is_summary: Raw<'a>,
    #[serde(borrow)]
    is_truncation_marker: Raw<'a>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(borrow, rename = "type")]
    kind: Raw<'a>,
    #[serde(borrow)]
    text: Raw<'a>,
    #[serde(borrow)]
    thinking: Raw<'a>,
    #[serde(borrow)]
    name: Raw<'a>,
    #[serde(borrow)]
    input: Raw<'a>,
    #[serde(borrow)]
    content: Raw<'a>,
    #[serde(borrow)]
    is_error: Raw<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Mark<'a> {
    #[serde(borrow)]
    kind: Raw<'a>,
    #[serde(borrow)]
    display_role: Raw<'a>,
    #[serde(borrow)]
    user_run_span: Raw<'a>,
}

/// `<id>.messages.json`
#[derive(Deserialize)]
struct SessionFile<'a> {
    #[serde(borrow)]
    version: Raw<'a>,
    #[serde(borrow)]
    agent: Raw<'a>,
    #[serde(borrow, rename = "sessionId")]
    session_id: Raw<'a>,
    #[serde(borrow)]
    origin: Raw<'a>,
    #[serde(borrow)]
    messages: Raw<'a>,
}

#[derive(Deserialize)]
struct Origin<'a> {
    #[serde(borrow, rename = "parentThreadId")]
    parent: Raw<'a>,
}

/// `createForkSessionMetadata` in the SDK.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fork<'a> {
    #[serde(borrow)]
    forked_from_session_id: Raw<'a>,
}

#[derive(Deserialize)]
struct Manifest<'a> {
    #[serde(borrow)]
    cwd: Raw<'a>,
    #[serde(borrow)]
    workspace_root: Raw<'a>,
    #[serde(borrow)]
    metadata: Raw<'a>,
}

#[derive(Deserialize)]
struct Metadata<'a> {
    #[serde(borrow)]
    title: Raw<'a>,
    #[serde(borrow)]
    fork: Raw<'a>,
}

/// An entry of `taskHistory.json`, and the whole of `history_item.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item<'a> {
    #[serde(borrow)]
    id: Raw<'a>,
    #[serde(borrow)]
    task: Raw<'a>,
    #[serde(borrow)]
    cwd_on_task_initialization: Raw<'a>,
    #[serde(borrow)]
    workspace: Raw<'a>,
    #[serde(borrow)]
    parent_task_id: Raw<'a>,
    #[serde(borrow)]
    root_task_id: Raw<'a>,
}

#[derive(Clone, Default)]
struct About {
    title: Option<String>,
    folder: Option<String>,
    /// It has a folder that cannot be read.
    lost_folder: bool,
    parent: Option<String>,
    root: Option<String>,
}

impl From<&Item<'_>> for About {
    fn from(item: &Item) -> Self {
        let full = |raw| json::string(raw).filter(|s| !s.trim().is_empty());
        Self {
            title: full(item.task),
            folder: full(item.cwd_on_task_initialization).or_else(|| full(item.workspace)),
            lost_folder: json::is_odd(item.cwd_on_task_initialization) || json::is_odd(item.workspace),
            parent: full(item.parent_task_id),
            root: full(item.root_task_id),
        }
    }
}

type Tasks = HashMap<String, Listing<Vec<About>>>;

impl About {
    /// Every copy counts for the rules, so the conversation gets the folders and titles of
    /// all. What the first of them says is returned.
    fn join(all: Vec<Self>, task: &Path, c: &mut Conversation, ctx: &Ctx) -> Self {
        let has_folder = all.iter().any(|a| a.folder.is_some());
        let mut found = Self::default();
        for about in all {
            about.folder.iter().for_each(|folder| c.add_folder(folder));
            c.lost_folder |= about.lost_folder;
            about.root.iter().for_each(|root| c.relate(root));
            c.titles.extend(about.title.clone());
            found.title = found.title.or(about.title);
            match found.parent {
                Some(_) => about.parent.iter().for_each(|other| c.relate(other)),
                None => found.parent = about.parent,
            }
        }
        if !has_folder {
            let copies = copies(&task.join(API));
            copies.iter().filter_map(|path| first_folder(path, ctx)).for_each(|folder| c.add_folder(&folder));
        }
        found
    }
}

/// What the tool's list says about each task, and whether all of it was valid.
static LISTS: Memo<(Tasks, bool)> = Memo::new();

impl Adapter for Cline {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Cline and Roo Code"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = vec![env.home.join(".cline/data")];
        roots.extend(Some(data_folder(env)).filter(|f| *f != roots[0]));
        roots.extend(set(env, "CLINE_SESSION_DATA_DIR"));
        // The command line version of Roo Code.
        roots.push(env.home.join(".vscode-mock/global-storage"));
        let mut storage = Vec::new();
        for editor in EDITORS {
            storage.push(env.home.join("Library/Application Support").join(editor));
            storage.push(env.xdg("XDG_CONFIG_HOME", ".config", editor));
        }
        storage.extend(SERVERS.iter().map(|s| env.home.join(s).join("data")));
        storage.push(env.xdg("XDG_DATA_HOME", ".local/share", "code-server"));
        for folder in storage {
            roots.extend(EXTENSIONS.iter().map(|e| folder.join("User/globalStorage").join(e)));
        }
        roots
    }

    fn files(&self) -> Vec<String> {
        // The last one is for a root that is the sessions folder itself.
        [
            "tasks/*/ui_messages.json",
            "tasks/*/claude_messages.json",
            "tasks/*/api_conversation_history.json",
            "sessions/*/*.messages.json",
            "*/*.messages.json",
        ]
        .map(String::from)
        .to_vec()
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        Some(
            [
                "**/ui_messages.json",
                "**/claude_messages.json",
                "**/api_conversation_history.json",
                "**/*.messages.json",
            ]
            .map(String::from)
            .to_vec(),
        )
    }

    fn resume(&self) -> Option<&str> {
        // Only sessions of the current layout have the value `session`. The
        // command line does not find old tasks, nor those of Roo Code.
        Some("cline --id {session}")
    }

    fn root_variable(&self) -> Option<&str> {
        Some("CLINE_DATA_DIR")
    }

    /// When the first file of a task is empty, its messages are in the file beside it.
    fn dated_by_file(&self) -> bool {
        false
    }

    /// Everything in the folder of a task counts, also a second copy of a file.
    fn is_one_state(&self, _unit: &Unit) -> bool {
        false
    }

    /// The folder of the task or the session, and the one of the task that it continues.
    fn beside(&self, unit: &Unit, id: &str, ctx: &Ctx) -> Vec<PathBuf> {
        unit.path.parent().map(Path::to_owned).into_iter().chain(before(unit, id, ctx)).collect()
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        match session_stem(&unit.path) {
            Some(stem) => id.strip_suffix(stem).is_some_and(|rest| rest.is_empty() || rest.ends_with("__")),
            None => folder_name(&unit.path).is_some_and(|name| name == id),
        }
    }

    fn named(&self, unit: &Unit) -> Option<Named> {
        let folder = folder_name(&unit.path)?;
        Some(Named::Whole(session_stem(&unit.path).map_or_else(|| folder.to_owned(), |stem| session_id(folder, stem))))
    }

    fn in_folder(&self, folder: &str) -> Vec<Named> {
        vec![Named::Whole(folder.to_owned()), Named::start(folder, "__")]
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let stem = session_stem(&unit.path);
        let is_second = existing(plain(&unit.path)) != unit.path;
        if is_second && !ctx.gives_copies {
            ctx.leave_out("it is in the folder of a conversation, which is checked with its plain file");
            return;
        }
        // What is wrong with a second copy says nothing about other conversations.
        let part = (is_second && !ctx.checks()).then(|| ctx.quiet(None));
        let own = part.as_ref().unwrap_or(ctx);
        let mut c = match stem {
            Some(stem) => session(unit, stem, ask, own),
            None => task(unit, ask, own, is_second),
        };
        part.iter().for_each(|part| ctx.absorb_fd_flags(part));
        c.iter_mut().for_each(|c| c.gone |= is_second);
        c.into_iter().for_each(sink);
    }
}

fn set(env: &Env, name: &str) -> Option<PathBuf> {
    env.var(name).map(str::trim).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// `resolveClineDataDir` in the SDK.
fn data_folder(env: &Env) -> PathBuf {
    set(env, "CLINE_DATA_DIR")
        .or_else(|| set(env, "CLINE_DIR").map(|d| d.join("data")))
        .unwrap_or_else(|| env.home.join(".cline/data"))
}

fn session_stem(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    name.strip_suffix(".zst").or_else(|| name.strip_suffix(".gz")).unwrap_or(name).strip_suffix(SESSION)
}

/// The id by the names of the folder and the file. A subagent is in the folder of its session.
fn session_id(folder: &str, stem: &str) -> String {
    if stem == folder { stem.to_owned() } else { format!("{folder}__{stem}") }
}

fn folder_name(path: &Path) -> Option<&str> {
    path.parent()?.file_name()?.to_str()
}

/// The data folder that holds `tasks` or `sessions`.
fn home(unit: &Unit) -> Option<&Path> {
    unit.path.ancestors().nth(3)
}

/// The session that continues an old task. It has the same id, and its reader
/// puts both parts together.
fn continued(unit: &Unit, id: &str, ctx: &Ctx) -> bool {
    let mut folders: Vec<PathBuf> = home(unit).map(|h| h.join("sessions")).into_iter().collect();
    if unit.place != Place::Archive {
        let own = set(&ctx.env, "CLINE_SESSION_DATA_DIR");
        folders.push(own.unwrap_or_else(|| data_folder(&ctx.env).join("sessions")));
    }
    folders.iter().any(|f| existing(f.join(id).join(format!("{id}{SESSION}"))).is_file())
}

/// The folder of the old task that a session continues.
fn before(unit: &Unit, id: &str, ctx: &Ctx) -> Option<PathBuf> {
    let mut homes: Vec<PathBuf> = home(unit).map(Path::to_owned).into_iter().collect();
    if unit.place != Place::Archive {
        homes.extend(Cline.default_roots(&ctx.env));
    }
    homes.into_iter().map(|h| h.join("tasks").join(id)).find(|f| f.is_dir())
}

fn task(unit: &Unit, ask: &Ask, ctx: &Ctx, is_second: bool) -> Option<Conversation> {
    let folder = unit.path.parent()?;
    let id = folder.file_name()?.to_str()?;
    // A task has several files. The first of them stands for all.
    let first = [UI, OLD, API].into_iter().map(|n| existing(folder.join(n))).find(|p| p.is_file())?;
    if !is_second && unit.path.file_name() != first.file_name() {
        ctx.leave_out("it is in the folder of a task, which is checked with its first file");
        return None;
    }
    let is_older = continued(unit, id, ctx);
    if is_older && ctx.may_leave_out() {
        return None;
    }
    let mut c = Conversation::new(ID, id);
    c.gone = is_older;
    let about = About::join(abouts(folder, id, unit, ctx), folder, &mut c, ctx);
    c.subagent = about.parent.is_some();
    c.parent = about.parent.map(|p| format!("{ID}:{p}"));
    if c.subagent && !ask.subagents {
        return None;
    }
    c.messages = if is_second {
        // Only what this file says itself tells whether it can be read.
        let mut talk = Talk { ask, messages: Vec::new() };
        let text = load_own(ID, &unit.path, ctx).unwrap_or_default();
        talk.read(&array(&text, &unit.path, ctx).unwrap_or_default(), 0, true, &unit.path, ctx);
        talk.messages
    } else {
        task_messages(folder, ask, ctx)
    };
    c.title = given(about.title, &c.messages);
    Some(c)
}

/// What each copy of the task's own file says about it, and then each entry in the tool's
/// lists, also in those of the other roots, for a task that was moved. The plain file comes
/// first, and in a list the last entry.
fn abouts(folder: &Path, id: &str, unit: &Unit, ctx: &Ctx) -> Vec<About> {
    let own: Vec<_> = copies(&folder.join("history_item.json")).into_iter().filter(|p| p.is_file()).collect();
    let read = |own: &PathBuf| {
        let own = own.as_path();
        let text = load_own(ID, own, ctx);
        let item = text.as_deref().and_then(object::<Item>);
        if item.is_none() {
            // It also tells which task started this one.
            ctx.lose_source(ID);
        }
        if text.is_some() && item.is_none() {
            ctx.warn(ID, "a task's history_item.json is damaged, so its folder may be missing", Some(own));
        }
        item.as_ref().map(About::from)
    };
    let mut found: Vec<About> = own.iter().filter_map(read).collect();
    let own = folder.ancestors().nth(2);
    let real = own.and_then(|own| own.canonicalize().ok());
    let others = unit.tool.roots.iter().filter(|root| root.canonicalize().ok() != real);
    for list in own
        .into_iter()
        .chain(others.map(PathBuf::as_path))
        .flat_map(|home| copies(&home.join("state/taskHistory.json")))
    {
        let known = LISTS.get(ID, &list, ctx, || {
            let mut known = Tasks::new();
            let text = load(ID, &list, ctx);
            let items = text.as_deref().and_then(|t| serde_json::from_str::<Vec<&RawValue>>(t).ok());
            let mut whole = items.is_some();
            for raw in items.unwrap_or_default() {
                let item = object::<Item>(raw.get());
                match item.and_then(|i| Some((json::string(i.id)?, About::from(&i)))) {
                    Some((id, about)) => {
                        let all = known.entry(id).or_default();
                        all.about.push(about);
                        all.raw.push(raw.get().to_owned());
                    }
                    None => whole = false,
                }
            }
            // The last entry of an id counts first.
            known.values_mut().for_each(|all| all.about.reverse());
            (known, whole)
        });
        let Some((known, whole)) = known.as_deref() else { continue };
        // With a rule, what cannot be read can be about any conversation.
        if !whole && (ctx.doubts_all() || !known.contains_key(id)) {
            ctx.warn(ID, "taskHistory.json is damaged, so the folders of tasks may be missing", Some(&list));
        }
        found.extend(known.get(id).map(|all| all.hear(ctx)).unwrap_or_default());
    }
    found
}

/// The folder as the first request told it to the model. Versions that kept the
/// list of tasks inside the editor's own database leave no other trace of it.
fn first_folder(path: &Path, ctx: &Ctx) -> Option<String> {
    let mut bytes = Vec::new();
    let read = crate::lines::open(path, ctx.guard()).and_then(|f| f.take(4 << 20).read_to_end(&mut bytes));
    if let Err(e) = read {
        if e.kind() != std::io::ErrorKind::NotFound {
            ctx.warn(ID, format!("a file cannot be read: {}", crate::lines::why(&e)), Some(path));
        }
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let places = ["# Current Working Directory (", "# Current Workspace Directory ("];
    let start = places.iter().filter_map(|p| Some(text.find(p)? + p.len())).min()?;
    let rest = &text[start..];
    let folder = &rest[..rest.find(") Files")?];
    // A window with several folders has only their names here.
    let folder: String = serde_json::from_str(&format!("\"{folder}\"")).ok()?;
    (!folder.starts_with("Primary: ") && !folder.contains('\n')).then_some(folder)
}

fn task_messages(folder: &Path, ask: &Ask, ctx: &Ctx) -> Vec<Message> {
    let mut talk = Talk { ask, messages: Vec::new() };
    let mut from = "";
    for name in [UI, OLD, API] {
        let path = existing(folder.join(name));
        if !path.is_file() {
            continue;
        }
        from = name;
        if let Some(text) = load_own(ID, &path, ctx)
            && let Some(records) = array(&text, &path, ctx)
        {
            talk.read(&records, 0, true, &path, ctx);
        }
        // An empty or damaged file: the other one tells the same story.
        if talk.messages.iter().any(|m| !m.hidden) {
            break;
        }
    }
    let api = existing(folder.join(API));
    if ask.hidden && from != API && api.is_file() {
        // The first file leaves out most of what the tools returned.
        if let Some(text) = load_own(ID, &api, ctx)
            && let Some(records) = array(&text, &api, ctx)
        {
            let mut more = Talk { ask, messages: Vec::new() };
            more.read(&records, 0, true, &api, ctx);
            let results = more.messages.into_iter().filter(|m| m.hidden && m.role != Role::Assistant);
            talk.messages.extend(results.map(|m| Message { key: format!("api-{}", m.key), ..m }));
        }
    }
    talk.messages
}

fn session(unit: &Unit, stem: &str, ask: &Ask, ctx: &Ctx) -> Option<Conversation> {
    let folder = unit.path.parent()?;
    let root = folder.file_name()?.to_str()?;
    let text = load_own(ID, &unit.path, ctx);
    let mut c = Conversation::new(ID, session_id(root, stem));
    c.subagent = stem != root;
    let mut records = None;
    if let Some(text) = &text {
        // Cline itself also accepts the bare list.
        if text.trim_start().starts_with('[') {
            records = array(text, &unit.path, ctx);
        } else if let Some(file) = object::<SessionFile>(text) {
            if let Some(id) = json::string(file.session_id).filter(|s| !s.is_empty()) {
                c.id = id;
            }
            if let Some(agent) = json::cow(file.agent) {
                c.subagent = agent != "lead";
            }
            let origin = file.origin.and_then(|o| object::<Origin>(o.get()));
            c.parent = origin.and_then(|o| json::string(o.parent)).filter(|p| !p.is_empty());
            records = file.messages.and_then(|m| serde_json::from_str(m.get()).ok());
            if records.is_none() || file.version.is_some_and(|v| v.get() != "1") {
                ctx.warn(ID, "a session has an unknown layout, probably from another version", Some(&unit.path));
            }
        } else {
            ctx.warn(ID, "a file is damaged and was skipped", Some(&unit.path));
        }
    }
    if records.is_none() {
        // The file also tells which session started this one.
        ctx.lose_source(ID);
    }
    // A session with the id of an old task goes on with it.
    let task = before(unit, &c.id, ctx).filter(|_| !c.subagent);
    let mut old_title = None;
    if let Some(task) = &task {
        let about = About::join(abouts(task, &c.id, unit, ctx), task, &mut c, ctx);
        old_title = about.title;
        if let Some(other) = c.parent.take() {
            c.relate(&other);
        }
        c.subagent = about.parent.is_some();
        c.parent = about.parent;
    }
    if c.subagent {
        if !ask.subagents {
            return None;
        }
        c.parent = c.parent.or_else(|| (stem != root).then(|| root.to_owned())).map(|p| format!("{ID}:{p}"));
    } else if let Some(origin) = c.parent.take() {
        c.relate(&origin);
    }
    let records: Vec<&RawValue> = records.unwrap_or_default();
    let mut talk = Talk { ask, messages: Vec::new() };
    let resumed = records.iter().position(|r| {
        let record = object::<Record>(r.get());
        record.is_some_and(|r| texts(r.content).iter().any(|t| t.starts_with(RESUMED)))
    });
    if let Some(at) = resumed {
        // The session starts with a shortened copy of the old task.
        talk.messages = task.as_ref().map(|old| task_messages(old, ask, ctx)).unwrap_or_default();
        if talk.messages.iter().all(|m| m.hidden) {
            // The copy numbers its messages from the start too.
            talk.messages.iter_mut().for_each(|m| m.key.insert_str(0, "old-"));
            talk.read(&records[..at], 0, true, &unit.path, ctx);
        }
    }
    let start = resumed.unwrap_or(0);
    talk.read(&records[start..], start, false, &unit.path, ctx);
    c.messages = talk.messages;
    c.title = given(old_title, &c.messages);

    // A subagent has no manifest and works in the folder of its session.
    let mut title = None;
    for manifest in copies(&folder.join(format!("{root}.json"))).iter().filter(|p| p.is_file()) {
        let text = load_own(ID, manifest, ctx);
        if let Some(m) = text.as_deref().and_then(object::<Manifest>) {
            for folder in [m.cwd, m.workspace_root].into_iter().filter_map(json::cow) {
                c.add_folder(&folder);
            }
            if !c.subagent {
                let more = m.metadata.and_then(|m| object::<Metadata>(m.get()));
                let fork = more.as_ref().and_then(|m| object::<Fork>(m.fork?.get()));
                if let Some(origin) = fork.and_then(|f| json::string(f.forked_from_session_id)) {
                    c.relate(&origin);
                }
                let named = more.and_then(|m| json::string(m.title));
                c.titles.extend(named.clone());
                title = title.or(named);
            }
        } else if text.is_some() {
            ctx.warn(ID, "a session's manifest is damaged, so its title and folder are missing", Some(manifest));
        }
    }
    c.title = given(title, &c.messages).or(c.title);
    if !c.subagent && folder.parent().and_then(Path::file_name).is_some_and(|n| n == "sessions") {
        c.vars.insert("session", c.id.clone());
    }
    Some(c)
}

/// Cline titles a task with the start of its first message. That is no title:
/// the message is shown anyway.
fn given(title: Option<String>, messages: &[Message]) -> Option<String> {
    let title = title?;
    let title = clean(&title).trim().to_owned();
    let first = messages.iter().find(|m| m.role == Role::User && !m.hidden);
    (!title.is_empty() && !first.is_some_and(|m| m.text.trim_start().starts_with(&title))).then_some(title)
}

fn object<'a, T: Deserialize<'a>>(text: &'a str) -> Option<T> {
    // A list would be read as the fields in their order.
    text.trim_start().starts_with('{').then(|| serde_json::from_str(text).ok())?
}

fn array<'a>(text: &'a str, path: &Path, ctx: &Ctx) -> Option<Vec<&'a RawValue>> {
    let records = serde_json::from_str(text).ok();
    if records.is_none() {
        ctx.warn(ID, "a file is damaged and was skipped", Some(path));
    }
    records
}

/// Collects the messages of one conversation.
struct Talk<'a> {
    ask: &'a Ask,
    messages: Vec<Message>,
}

impl Talk<'_> {
    /// `classic` says that the records are from an old task: there, tools
    /// answer in the user's name and only tags show what the person wrote.
    fn read(&mut self, records: &[&RawValue], offset: usize, classic: bool, path: &Path, ctx: &Ctx) {
        let mut bad = 0;
        for (i, raw) in records.iter().enumerate() {
            if ctx.expired() {
                break;
            }
            let number = offset + i + 1;
            let known = object::<Record>(raw.get())
                .and_then(|r| if r.role.is_some() { self.sent(&r, number, classic) } else { self.shown(&r, number) });
            bad += u64::from(known.is_none());
        }
        ctx.warn_many(ID, "messages are not valid records and were skipped", Some(path), bad);
    }

    fn say(&mut self, key: &str, when: Option<i64>, role: Role, text: impl Into<String>) {
        let text = text.into();
        if !text.trim().is_empty() {
            self.messages.push(Message::new(key, when, role, text));
        }
    }

    fn output(&mut self, key: &str, when: Option<i64>, text: &str) {
        if self.ask.hidden && !text.trim().is_empty() {
            self.messages.push(Message::new(key, when, Role::Tool, text).output());
        }
    }

    fn hide(&mut self, key: &str, when: Option<i64>, role: Role, text: &str) {
        if self.ask.hidden && !text.trim().is_empty() {
            self.messages.push(Message::new(key, when, role, text).hidden());
        }
    }

    /// A message as the person saw it.
    fn shown(&mut self, r: &Record, number: usize) -> Option<()> {
        let kind = json::cow(r.say).or_else(|| json::cow(r.ask))?;
        let key = &number.to_string();
        let when = json::time(r.ts);
        let text = json::cow(r.text).unwrap_or_default();
        match &*kind {
            "task" | "user_feedback" => self.user(key, when, &text),
            // The task itself, before it had a kind of its own.
            "text" if number == 1 => self.user(key, when, &text),
            "text" => self.say(key, when, Role::Assistant, text),
            "completion_result" | "plan_completion_result" => {
                // A flag for the button that shows the changes.
                let text = text.strip_suffix("HAS_CHANGES").unwrap_or(&text);
                // The question that follows can repeat the result.
                if self.messages.iter().rev().find(|m| !m.hidden).is_none_or(|m| m.text != text) {
                    self.say(key, when, Role::Assistant, text);
                }
            }
            "followup" | "plan_mode_respond" | "act_mode_respond" => {
                let asked = serde_json::from_str::<serde_json::Value>(&text).ok().filter(|v| v.is_object());
                let field = |name: &str| asked.as_ref()?.get(name)?.as_str().map(str::to_owned);
                let question = field("question").or_else(|| field("response"));
                // The first versions stored the bare question.
                self.say(key, when, Role::Assistant, question.unwrap_or_else(|| text.to_string()));
                // A click on an offered answer is recorded only here.
                self.say(key, when, Role::User, field("selected").unwrap_or_default());
            }
            "reasoning" => self.hide(key, when, Role::Assistant, &text),
            "condense"
            | "new_task"
            | "summarize_task"
            | "error"
            | "info"
            | "api_req_failed"
            | "mistake_limit_reached" => self.hide(key, when, Role::System, &text),
            "condense_context" => {
                self.hide(key, when, Role::System, r.context_condense.map_or(&*text, RawValue::get));
            }
            // Counts tokens and repeats the request.
            "api_req_started" | "api_req_finished" => {}
            "tool" | "command" | "use_mcp_server" | "browser_action" | "browser_action_launch" => {
                self.hide(key, when, Role::Tool, &text);
            }
            // What came back, or a kind that is not known here and can be that.
            _ => self.output(key, when, &text),
        }
        Some(())
    }

    /// A message as it was sent to the model.
    fn sent(&mut self, r: &Record, number: usize, classic: bool) -> Option<()> {
        let role = json::cow(r.role)?;
        let key = &json::string(r.id)
            .filter(|i| !classic && !i.is_empty())
            .unwrap_or_else(|| if classic { number.to_string() } else { format!("m-{number}") });
        let when = json::time(r.ts);
        let by_tool = json::flag(r.is_summary) || json::flag(r.is_truncation_marker) || marked(r.metadata);
        let whole = json::string(r.content);
        let blocks = blocks(r.content);
        if whole.is_none() && !r.content.is_some_and(|c| c.get().starts_with('[')) {
            // Roo Code keeps encrypted reasoning as a message without content.
            return (role == "assistant").then_some(());
        }
        if by_tool || !matches!(&*role, "user" | "assistant") {
            texts(r.content).iter().for_each(|t| self.hide(key, when, Role::System, t));
            return Some(());
        }
        if role == "assistant" {
            let mut said = Vec::new();
            for text in texts(r.content) {
                if classic {
                    let (visible, thought) = untag(&text);
                    said.push(visible);
                    thought.iter().for_each(|t| self.hide(key, when, Role::Assistant, t));
                } else {
                    said.push(text);
                }
            }
            for b in &blocks {
                match json::cow(b.kind).as_deref() {
                    Some("thinking") => {
                        self.hide(key, when, Role::Assistant, &json::cow(b.thinking).unwrap_or_default());
                    }
                    Some("reasoning") => self.hide(key, when, Role::Assistant, &json::cow(b.text).unwrap_or_default()),
                    Some("tool_use") => {
                        if let Some(speech) = speech(b) {
                            said.push(speech);
                        } else if let Some(input) = b.input {
                            self.hide(key, when, Role::Tool, input.get());
                        }
                    }
                    _ => {}
                }
            }
            said.retain(|t| !t.trim().is_empty());
            self.say(key, when, Role::Assistant, said.join("\n"));
            return Some(());
        }
        if let Some(text) = whole {
            if classic && !tagged(&text).is_empty() {
                self.classic(key, when, &text);
            } else {
                self.user(key, when, &text);
            }
        }
        for b in &blocks {
            match json::cow(b.kind).as_deref() {
                Some("text") => {
                    let text = json::cow(b.text).unwrap_or_default();
                    if classic { self.classic(key, when, &text) } else { self.user(key, when, &text) }
                }
                Some("tool_result") => {
                    let answered = json::cow(b.name).is_some_and(|n| n == "ask_question") && !json::flag(b.is_error);
                    let mut found = texts(b.content);
                    if found.is_empty() {
                        found.extend(b.content.map(|c| c.get().to_owned()).filter(|c| c != "\"\""));
                    }
                    for text in found {
                        if answered {
                            self.user(key, when, &text);
                        } else {
                            self.classic(key, when, &text);
                        }
                    }
                }
                Some("file") => self.output(key, when, &json::cow(b.content).unwrap_or_default()),
                _ => {}
            }
        }
        Some(())
    }

    fn user(&mut self, key: &str, when: Option<i64>, text: &str) {
        let own = clean(text);
        let own = own.trim();
        if !SYNTHETIC.iter().any(|s| own.starts_with(s))
            && let Some(typed) = injected::typed(own)
        {
            self.say(key, when, Role::User, typed);
            self.hide(key, when, Role::System, &injected::added(own));
        } else {
            self.hide(key, when, Role::System, text);
        }
    }

    /// Text that a tool returned or that wraps what the person wrote.
    fn classic(&mut self, key: &str, when: Option<i64>, text: &str) {
        let typed = tagged(text);
        if typed.is_empty() {
            if text.trim_start().starts_with("<environment_details>") {
                self.hide(key, when, Role::System, text);
            } else {
                self.output(key, when, text);
            }
        }
        typed.into_iter().for_each(|t| self.user(key, when, t));
    }
}

/// The runtime marks what it adds itself: with a role to display, with the kind
/// of notice, or by not counting it as a turn of the user.
fn marked(metadata: Raw) -> bool {
    let Some(mark) = metadata.and_then(|m| object::<Mark>(m.get())) else { return false };
    json::cow(mark.display_role).is_some_and(|r| matches!(&*r, "system" | "status" | "error"))
        || mark.user_run_span.is_some_and(|s| s.get() == "0")
        || json::cow(mark.kind).is_some_and(|k| {
            matches!(
                &*k,
                "compaction"
                    | "compaction_summary"
                    | "auto_compaction"
                    | "manual_compaction"
                    | "compaction_budget_emergency"
                    | "completion_reminder"
                    | "loop_detection_notice"
                    | "mistake_stop_notice"
                    | "recovery_notice"
            )
        })
}

fn speech(block: &Block) -> Option<String> {
    let name = json::cow(block.name)?;
    let (_, field) = SPEECH.iter().find(|(tool, _)| *tool == name)?;
    json::value(block.input)?.get(field)?.as_str().map(str::to_owned)
}

/// What the person wrote, in a text that Cline put together for the model.
fn tagged(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    if text.trim_start().starts_with("<task>") {
        out.extend(inside(text, "<task>", "</task>").map(|(_, t, _)| t));
        return out;
    }
    for (open, close) in
        [("<feedback>", "</feedback>"), ("<answer>", "</answer>"), ("<user_message>", "</user_message>")]
    {
        let mut rest = text;
        while let Some((_, found, after)) = inside(rest, open, close) {
            out.push(found);
            rest = after;
        }
    }
    out
}

/// Splits an old answer into what the agent said and what it only thought. The
/// tags of tool calls are dropped, except for tools that speak to the person.
fn untag(text: &str) -> (String, Vec<String>) {
    let mut thought = Vec::new();
    let mut rest = text;
    while let Some((_, found, after)) = inside(rest, "<thinking>", "</thinking>") {
        thought.push(found.trim().to_owned());
        rest = after;
    }
    let mut text = cut(text, "<thinking>", "</thinking>");
    for tool in TAG_TOOLS {
        text = cut(&text, &format!("<{tool}>"), &format!("</{tool}>"));
    }
    for (tool, field) in SPEECH {
        let (open, close) = (format!("<{tool}>"), format!("</{tool}>"));
        if let Some((before, call, after)) = inside(&text, &open, &close) {
            let said = inside(call, &format!("<{field}>"), &format!("</{field}>")).map_or("", |(_, t, _)| t);
            text = format!("{before}{}{after}", said.trim());
        }
    }
    (text.trim().to_owned(), thought)
}

/// The text before, between and after the first pair of tags.
fn inside<'a>(text: &'a str, open: &str, close: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let start = text.find(open)?;
    let from = start + open.len();
    let to = from + text[from..].find(close)?;
    Some((&text[..start], &text[from..to], &text[to + close.len()..]))
}

/// Removes every part from `open` to `close`.
fn cut(text: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, _, after)) = inside(rest, open, close) {
        out.push_str(before);
        rest = after;
    }
    out + rest
}

/// Takes the wrappers off a message, as `formatDisplayUserInput` does, and the
/// files that were attached to it.
fn clean(text: &str) -> String {
    let mut text = cut(text, "<mode_notice>", "</mode_notice>");
    text = cut(&text, "<file_content path=", "</file_content>");
    text = cut(&text, "<skill-root>", "</skill-root>");
    if let Some((before, rest, after)) = inside(&text, "<user_input mode=", "</user_input>")
        && let Some((_, input)) = rest.split_once('>')
    {
        text = format!("{before}{input}{after}");
    }
    if let Some((before, rest, after)) = inside(&text, "<user_command slash=\"", "</user_command>")
        && let Some((name, input)) = rest.split_once("\">")
    {
        text = format!("{before}/{name} {}{after}", input.trim());
    }
    text
}

fn blocks(content: Raw<'_>) -> Vec<Block<'_>> {
    json::list(content).into_iter().filter_map(|b| object(b.get())).collect()
}

/// Content is one string, or a list of blocks of which some hold text.
fn texts(content: Raw) -> Vec<String> {
    if let Some(text) = json::string(content) {
        return vec![text];
    }
    let blocks = blocks(content);
    let text = blocks.iter().filter(|b| json::cow(b.kind).as_deref() == Some("text"));
    text.filter_map(|b| json::string(b.text)).collect()
}

/// Reads a file that is one JSON value. It has to be in memory as a whole, so
/// the limit for one line holds for the file.
pub(super) fn load(source: &str, path: &Path, ctx: &Ctx) -> Option<String> {
    let mut bytes = Vec::new();
    let limit = ctx.max_line as u64;
    let read =
        crate::lines::open(path, ctx.guard()).and_then(|f| f.take(limit.saturating_add(1)).read_to_end(&mut bytes));
    if let Err(e) = read {
        ctx.warn(source, format!("a file cannot be read: {}", crate::lines::why(&e)), Some(path));
        return None;
    }
    if bytes.len() as u64 > limit {
        ctx.warn(source, "a file is larger than limits.line_mb and was skipped", Some(path));
        return None;
    }
    Some(json::text_of(bytes))
}

/// The same for a file that belongs to one conversation.
pub(super) fn load_own(source: &str, path: &Path, ctx: &Ctx) -> Option<String> {
    load(source, path, ctx).inspect(|text| {
        ctx.hear(text, Spot::Whole);
        ctx.done(path);
    })
}

/// A file, its state, and what was made of it.
type Kept<T> = (PathBuf, Stamp, Arc<T>);

/// Remembers what was read from a few files. One list describes all
/// conversations of a folder and would otherwise be parsed again for each.
pub(super) struct Memo<T>(Mutex<Vec<Kept<T>>>);

impl<T> Memo<T> {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    /// `None` when there is no such file. What `read` could not read must be a
    /// part of `T`, because only the first caller runs it.
    pub(super) fn get(&self, source: &str, path: &Path, ctx: &Ctx, read: impl FnOnce() -> T) -> Option<Arc<T>> {
        use std::io::ErrorKind::{NotADirectory, NotFound};
        let meta = match path.metadata() {
            Ok(meta) => Some(meta).filter(std::fs::Metadata::is_file)?,
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => return None,
            Err(e) => {
                ctx.warn(source, format!("a file cannot be read: {}", e.kind()), Some(path));
                return None;
            }
        };
        let state = stamp(&meta);
        // Held while reading, so that the other threads wait for the result.
        let mut kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = kept.iter().find(|k| k.0 == path && k.1 == state) {
            return Some(k.2.clone());
        }
        let value = Arc::new(read());
        kept.retain(|k| k.0 != path);
        if kept.len() >= 8 {
            kept.remove(0);
        }
        kept.push((path.to_owned(), state, value.clone()));
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    const ALL: Ask = Ask {
        hidden: true,
        calls_only: false,
        subagents: true,
        only_subagents: false,
        since: None,
        id: None,
        old_titles: false,
        whole: false,
        only_id: false,
    };

    const SESSION_FILE: &str = r#"{"version":1,"updated_at":"2030-01-02T10:01:00.000Z","agent":"lead","sessionId":"1893578400000_abcde",
"origin":{"source":"cli","mode":"user","sessionId":"1893578400000_abcde"},"messages":[
{"id":"msg_1","role":"user","ts":1893578400000,"content":[{"type":"text","text":"<mode_notice>The user switched from plan mode to act mode before sending this message.</mode_notice>\n<user_input mode=\"act\">Why is the cart empty?</user_input>"},{"type":"file","path":"/work/shop/cart.ts","content":"file body"}]},
{"id":"msg_2","role":"assistant","ts":1893578405000,"content":[{"type":"thinking","thinking":"secret plan"},{"type":"text","text":"The cookie expired."},{"type":"tool_use","id":"t1","name":"read_files","input":{"path":"cart.ts"}}]},
{"id":"msg_3","role":"user","content":[{"type":"tool_result","tool_use_id":"t1","name":"read_files","content":"tool output"}]},
{"id":"msg_4","role":"user","metadata":{"userRunSpan":0},"content":[{"type":"text","text":"note from a hook"}]},
{"id":"msg_5","role":"user","metadata":{"kind":"compaction_summary","userRunSpan":1},"content":[{"type":"text","text":"summary of before"}]},
{"id":"msg_6","role":"user","content":"[SYSTEM] This run is not complete until you call one of these terminal completion tools: x."},
{"id":"msg_7","role":"assistant","content":[{"type":"tool_use","id":"t2","name":"ask_question","input":{"question":"Renew it now?","options":["yes","no"]}}]},
{"id":"msg_8","role":"user","content":[{"type":"tool_result","tool_use_id":"t2","name":"ask_question","content":"yes, and log it"}]},
{"role":"user","content":"<user_command slash=\"review\">the badge</user_command>"},
{"id":"msg_9","role":"assistant","metadata":{"displayOnly":true,"displayRole":"error"},"content":[{"type":"text","text":"rate limited"}]}
],"system_prompt":"be a good agent"}"#;

    const MANIFEST: &str = r#"{"version":1,"session_id":"1893578400000_abcde","source":"cli","cwd":"/work/shop/web","workspace_root":"/work/shop","prompt":"Why is the cart empty?","metadata":{"title":"Empty cart"}}"#;

    const UI_FILE: &str = r#"[
{"ts":1893578400000,"type":"say","say":"text","text":"Plan the garden"},
{"ts":1893578401000,"type":"say","say":"api_req_started","text":"{\"request\":\"Plan the garden, wrapped\"}"},
{"ts":1893578402000,"type":"say","say":"reasoning","text":"secret plan"},
{"ts":1893578403000,"type":"say","say":"text","text":"I will look at the beds."},
{"ts":1893578404000,"type":"ask","ask":"tool","text":"{\"tool\":\"readFile\",\"path\":\"beds.md\"}"},
{"ts":1893578405000,"type":"ask","ask":"followup","text":"{\"question\":\"Tomatoes or beans?\",\"options\":[\"Tomatoes\",\"Beans\"],\"selected\":\"Beans\"}"},
{"ts":1893578406000,"type":"say","say":"user_feedback","text":"and some basil"},
{"ts":1893578407000,"type":"say","say":"completion_result","text":"The plan is ready.HAS_CHANGES"},
{"ts":1893578408000,"type":"ask","ask":"completion_result","text":"The plan is ready."}
]"#;

    const API_FILE: &str = r##"[
{"role":"user","content":[{"type":"text","text":"<task>\nPlan the garden\n</task>"},{"type":"text","text":"<environment_details>\n# Current Working Directory (/work/my \"garden\") Files\nbeds.md\n</environment_details>"}]},
{"role":"assistant","content":[{"type":"text","text":"<thinking>secret plan</thinking>\nI will look at the beds.\n<read_file>\n<path>beds.md</path>\n</read_file>"}]},
{"role":"user","content":[{"type":"text","text":"[read_file for 'beds.md'] Result:"},{"type":"text","text":"two beds"}]},
{"role":"assistant","content":[{"type":"text","text":"<ask_followup_question>\n<question>Tomatoes or beans?</question>\n</ask_followup_question>"}]},
{"role":"user","content":[{"type":"tool_result","tool_use_id":"q","content":[{"type":"text","text":"<answer>\nBeans\n</answer>"}]}]},
{"role":"assistant","content":[{"type":"tool_use","id":"d","name":"attempt_completion","input":{"result":"The plan is ready."}}]}
]"##;

    const LIST: &str = r#"[{"id":"1893578400000","ts":1893578400000,"task":"Plan the garden","tokensIn":1,"tokensOut":1,"totalCost":0,"cwdOnTaskInitialization":"/work/garden"},7]"#;

    fn hidden(c: &Conversation) -> Vec<&str> {
        c.messages.iter().filter(|m| m.hidden).map(|m| m.text.as_str()).collect()
    }

    #[test]
    fn reads_a_session() {
        let files = [
            ("sessions/1893578400000_abcde/1893578400000_abcde.messages.json", SESSION_FILE.as_bytes()),
            ("sessions/1893578400000_abcde/1893578400000_abcde.json", MANIFEST.as_bytes()),
        ];
        let (all, warnings) = read_files(&Cline, &files, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 1);
        let c = &all[0];
        assert_eq!((c.id.as_str(), c.title.as_deref()), ("1893578400000_abcde", Some("Empty cart")));
        assert_eq!((c.subagent, c.parent.as_deref(), c.archived), (false, None, false));
        assert_eq!(c.folders, ["/work/shop/web", "/work/shop"]);
        assert_eq!(c.vars.get("session"), Some(&c.id));
        assert_eq!(
            visible(c),
            [
                "User: Why is the cart empty?",
                "Assistant: The cookie expired.",
                "Assistant: Renew it now?",
                "User: yes, and log it",
                "User: /review the badge",
            ]
        );
        assert_eq!((c.messages[0].key.as_str(), c.messages[0].time), ("msg_1", Some(1_893_578_400_000)));
        assert_eq!(c.messages[4].key, "m-9");
        let (all, _) = read_files(&Cline, &files, &ALL);
        assert_eq!(
            hidden(&all[0]),
            [
                "file body",
                "secret plan",
                "{\"path\":\"cart.ts\"}",
                "tool output",
                "note from a hook",
                "summary of before",
                "[SYSTEM] This run is not complete until you call one of these terminal completion tools: x.",
                "rate limited"
            ]
        );
    }

    #[test]
    fn a_title_made_from_the_first_message_is_none() {
        let manifest = MANIFEST.replace("Empty cart", "Why is the cart");
        let files =
            [("sessions/s/s.messages.json", SESSION_FILE.as_bytes()), ("sessions/s/s.json", manifest.as_bytes())];
        assert_eq!(read_files(&Cline, &files, &Ask::default()).0[0].title, None);
    }

    #[test]
    fn a_subagent_knows_its_session() {
        let new = br#"{"version":1,"agent":"subagent","sessionId":"s__agent_1","origin":{"parentThreadId":"s"},"messages":[{"role":"user","content":"look at it"}]}"#;
        // Before `origin` was written, and one of a team.
        let old = br#"{"version":1,"agent":"teammate","sessionId":"s__teamtask__ann__x1","messages":[]}"#;
        let files: [(&str, &[u8]); 3] = [
            ("sessions/s/agent_1.messages.json", new),
            ("sessions/s/ann__x1.messages.json", old),
            ("sessions/s/s.json", MANIFEST.as_bytes()),
        ];
        assert!(read_files(&Cline, &files, &Ask::default()).0.is_empty());
        let (all, _) = read_files(&Cline, &files, &ALL);
        let ids: Vec<_> = all.iter().map(|c| (c.id.as_str(), c.subagent, c.parent.as_deref())).collect();
        assert_eq!(ids, [("s__agent_1", true, Some("cline:s")), ("s__teamtask__ann__x1", true, Some("cline:s"))]);
        assert_eq!((all[0].folders.len(), all[0].title.as_deref(), all[0].vars.len()), (2, None, 0));
    }

    #[test]
    fn reads_a_task_of_the_old_extension() {
        let files = [
            ("tasks/1893578400000/ui_messages.json", UI_FILE.as_bytes()),
            ("tasks/1893578400000/api_conversation_history.json", API_FILE.as_bytes()),
            ("state/taskHistory.json", LIST.as_bytes()),
        ];
        let (all, warnings) = read_files(&Cline, &files, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 1);
        let c = &all[0];
        assert_eq!((c.id.as_str(), c.title.as_deref(), c.subagent), ("1893578400000", None, false));
        assert_eq!(c.folders, ["/work/garden"]);
        assert!(c.vars.is_empty());
        assert_eq!(
            visible(c),
            [
                "User: Plan the garden",
                "Assistant: I will look at the beds.",
                "Assistant: Tomatoes or beans?",
                "User: Beans",
                "User: and some basil",
                "Assistant: The plan is ready.",
            ]
        );
        assert_eq!((c.messages[1].key.as_str(), c.messages[1].time), ("4", Some(1_893_578_403_000)));
        let (all, _) = read_files(&Cline, &files, &ALL);
        let hidden = hidden(&all[0]);
        assert_eq!(hidden[..2], ["secret plan", "{\"tool\":\"readFile\",\"path\":\"beds.md\"}"]);
        assert!(hidden[2].starts_with("<environment_details>"));
        assert_eq!(hidden[3..], ["[read_file for 'beds.md'] Result:", "two beds"]);
        assert_eq!(all[0].messages.last().unwrap().key, "api-3");
    }

    #[test]
    fn the_first_name_of_the_file_and_a_lost_list() {
        let files = [
            ("tasks/1/claude_messages.json", UI_FILE.as_bytes()),
            ("tasks/1/api_conversation_history.json", API_FILE.as_bytes()),
        ];
        let (all, warnings) = read_files(&Cline, &files, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!((all.len(), visible(&all[0]).len()), (1, 6));
        assert_eq!(all[0].folders, ["/work/my \"garden\""]);
    }

    #[test]
    fn what_was_sent_to_the_model_stands_in_for_a_damaged_file() {
        let want = [
            "User: Plan the garden",
            "Assistant: I will look at the beds.",
            "Assistant: Tomatoes or beans?",
            "User: Beans",
            "Assistant: The plan is ready.",
        ];
        let api = ("tasks/1/api_conversation_history.json", API_FILE.as_bytes());
        let trim = |c: &Conversation| visible(c).iter().map(|t| t.replace('\n', "")).collect::<Vec<_>>();
        let (all, warnings) = read_files(&Cline, &[api], &Ask::default());
        assert_eq!((trim(&all[0]), warnings.len()), (want.map(String::from).to_vec(), 0));
        let (all, warnings) = read_files(&Cline, &[api, ("tasks/1/ui_messages.json", b"[{\"ts\":1,")], &Ask::default());
        assert_eq!(trim(&all[0]), want);
        assert_eq!(warnings, ["1 a file is damaged and was skipped"]);
        let (all, _) = read_files(&Cline, &[api], &ALL);
        assert!(hidden(&all[0]).contains(&"secret plan") && hidden(&all[0]).contains(&"two beds"));
    }

    #[test]
    fn a_task_of_roo_code_knows_its_folder_and_parent() {
        let item = |parent: &str| {
            format!(r#"{{"id":"b","number":2,"ts":1,"task":"Plan the garden","workspace":"/work/roo"{parent}}}"#)
        };
        let ui = ("tasks/b/ui_messages.json", UI_FILE.as_bytes());
        let (all, _) = read_files(&Cline, &[ui, ("tasks/b/history_item.json", item("").as_bytes())], &Ask::default());
        assert_eq!((all[0].folders[0].as_str(), all[0].subagent), ("/work/roo", false));
        let child = item(r#","parentTaskId":"a","rootTaskId":"a""#);
        let files = [ui, ("tasks/b/history_item.json", child.as_bytes())];
        assert!(read_files(&Cline, &files, &Ask::default()).0.is_empty());
        let (all, _) = read_files(&Cline, &files, &ALL);
        assert_eq!((all[0].subagent, all[0].parent.as_deref()), (true, Some("cline:a")));
    }

    #[test]
    fn marks_of_roo_code_hide_summaries() {
        let api = br#"[{"role":"user","content":"Plan it","ts":1893578400000},
{"role":"user","content":[{"type":"text","text":"<user_message>a summary</user_message>"}],"isSummary":true},
{"role":"assistant","type":"reasoning","encrypted_content":"xx","summary":[]},
{"role":"user","content":[{"type":"text","text":"<user_message>\nmore beans\n</user_message>"}]}]"#;
        let files: [(&str, &[u8]); 1] = [("tasks/b/api_conversation_history.json", api)];
        let (all, warnings) = read_files(&Cline, &files, &Ask::default());
        assert_eq!(visible(&all[0]), ["User: Plan it", "User: more beans"]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_continued_task_is_one_conversation() {
        let session = format!(
            r#"{{"version":1,"agent":"lead","sessionId":"7","messages":[
{{"id":"a","role":"user","content":[{{"type":"text","text":"<task>\nPlan the garden\n</task>"}},{{"type":"text","text":"untagged tool text"}}]}},
{{"id":"b","role":"user","content":"{RESUMED} More."}},
{{"id":"c","role":"user","content":"<user_input mode=\"act\">Add a pond</user_input>"}}]}}"#
        );
        let new = ("sessions/7/7.messages.json", session.as_bytes());
        let (all, _) = read_files(&Cline, &[new], &Ask::default());
        assert_eq!(visible(&all[0]), ["User: Plan the garden", "User: Add a pond"]);
        let (all, _) = read_files(&Cline, &[new, ("tasks/7/ui_messages.json", b"[]")], &Ask::default());
        assert_eq!(visible(&all[0]), ["User: Plan the garden", "User: Add a pond"], "nothing is left of the old task");
        let thought = br#"[{"ts":1893578402000,"type":"say","say":"reasoning","text":"secret plan"}]"#;
        let ask = Ask { hidden: true, ..Ask::default() };
        let (all, _) = read_files(&Cline, &[new, ("tasks/7/ui_messages.json", thought)], &ask);
        assert_eq!(visible(&all[0]), ["User: Plan the garden", "User: Add a pond"]);
        let old = all[0].messages.iter().find(|m| m.hidden && m.text == "secret plan").unwrap();
        assert_eq!(all[0].messages.iter().filter(|m| m.key == old.key).count(), 1, "it can be opened alone");
        let (all, _) = read_files(&Cline, &[new, ("tasks/7/ui_messages.json", UI_FILE.as_bytes())], &Ask::default());
        assert_eq!(all.len(), 1);
        let seen = visible(&all[0]);
        assert_eq!(
            (seen.len(), seen[5].as_str(), seen[6].as_str()),
            (7, "Assistant: The plan is ready.", "User: Add a pond")
        );
    }

    #[test]
    fn unknown_and_damaged_files_are_reported() {
        let warnings = |name: &str, text: &str| read_files(&Cline, &[(name, text.as_bytes())], &Ask::default()).1;
        let name = "sessions/s/s.messages.json";
        assert_eq!(warnings(name, "{\"version\":1,\"mess"), ["1 a file is damaged and was skipped"]);
        let unknown = ["1 a session has an unknown layout, probably from another version"];
        assert_eq!(warnings(name, r#"{"version":1,"turns":[]}"#), unknown);
        assert_eq!(warnings(name, r#"{"version":2,"messages":[]}"#), unknown);
        assert_eq!(warnings("tasks/1/ui_messages.json", "{}"), ["1 a file is damaged and was skipped"]);
        let files: [(&str, &[u8]); 2] =
            [("tasks/1/ui_messages.json", UI_FILE.as_bytes()), ("state/taskHistory.json", b"[{")];
        let (all, warnings) = read_files(&Cline, &files, &Ask::default());
        assert_eq!((visible(&all[0]).len(), warnings.len()), (6, 1), "{warnings:?}");
    }

    #[test]
    fn bad_messages_are_counted_and_the_rest_is_read() {
        let ui =
            br#"[{"type":"say","say":"text","text":"good"},7,{"x":1},["a"],{"type":"say","say":"text","text":"also"}]"#;
        let (all, warnings) = read_files(&Cline, &[("tasks/1/ui_messages.json", ui)], &Ask::default());
        assert_eq!(visible(&all[0]), ["User: good", "Assistant: also"]);
        assert_eq!(warnings, ["3 messages are not valid records and were skipped"]);
    }

    #[test]
    fn roots_follow_the_environment() {
        let env = |vars: &[(&str, &str)]| Env {
            home: "/home/me".into(),
            vars: vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        };
        let has = |vars: &[(&str, &str)], root: &str| Cline.default_roots(&env(vars)).contains(&PathBuf::from(root));
        assert!(has(&[], "/home/me/.cline/data"));
        assert_eq!(Cline.default_roots(&env(&[])).iter().filter(|r| r.ends_with(".cline/data")).count(), 1);
        assert!(has(&[], "/home/me/.config/Code/User/globalStorage/saoudrizwan.claude-dev"));
        let mac = "/home/me/Library/Application Support/Cursor/User/globalStorage/rooveterinaryinc.roo-cline";
        assert!(has(&[], mac));
        assert!(has(&[("CLINE_DIR", "/c")], "/c/data"));
        assert!(has(&[("CLINE_DIR", "/c"), ("CLINE_DATA_DIR", "/d")], "/d"));
        assert!(has(&[("XDG_CONFIG_HOME", "/x")], "/x/VSCodium/User/globalStorage/saoudrizwan.claude-dev"));
    }

    #[test]
    fn only_the_file_with_the_id_is_opened() {
        let unit = |path: &str| Unit {
            path: path.into(),
            root: "/r".into(),
            place: Place::Default,
            size: 0,
            changed: 0,
            pack: None,
            listed: Default::default(),
            ways: vec![],
            is_archived: false,
            tool: Default::default(),
        };
        let session = unit("/r/sessions/s/s.messages.json");
        assert!(Cline.may_hold(&session, "s") && !Cline.may_hold(&session, "t") && !Cline.may_hold(&session, "ts"));
        let agent = unit("/r/sessions/s/agent_1.messages.json");
        assert!(Cline.may_hold(&agent, "s__agent_1") && !Cline.may_hold(&agent, "s"));
        let task = unit("/r/tasks/1/ui_messages.json");
        assert!(Cline.may_hold(&task, "1") && !Cline.may_hold(&task, "2"));
    }

    /// Such as a copy that keeps the time of the original.
    #[test]
    fn a_list_with_the_size_and_the_time_of_the_one_before_it_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let [list, copy] = ["list", "copy"].map(|name| dir.path().join(name));
        std::fs::write(&list, "one").unwrap();
        std::fs::write(&copy, "two").unwrap();
        let time = list.metadata().unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&copy).unwrap().set_modified(time).unwrap();
        let (memo, ctx) = (Memo::<String>::new(), Ctx::new(Env::default(), None));
        let get = || memo.get(ID, &list, &ctx, || std::fs::read_to_string(&list).unwrap()).unwrap();
        let first = get();
        assert!(Arc::ptr_eq(&first, &get()), "the control: nobody reads it again without a change");
        std::fs::rename(&copy, &list).unwrap();
        assert_eq!((first.as_str(), get().as_str()), ("one", "two"));
    }

    #[test]
    fn damage_is_survived() {
        survives_damage(&Cline, "sessions/s/s.messages.json", SESSION_FILE.as_bytes());
        survives_damage(&Cline, "tasks/1/ui_messages.json", UI_FILE.as_bytes());
        survives_damage(&Cline, "tasks/1/api_conversation_history.json", API_FILE.as_bytes());
        survives_damage(&Cline, "state/taskHistory.json", LIST.as_bytes());
    }
}
