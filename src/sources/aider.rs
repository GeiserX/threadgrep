//! Aider: one Markdown file per project, `.aider.chat.history.md`, to which
//! every start of Aider adds a session. Aider has no list of its projects, so
//! only the file in the home folder is found without a root from the config.
//!
//! Source: <https://github.com/Aider-AI/aider>: `aider/args.py` (file name and
//! place), `aider/io.py` (what is written: the heading of a session, `#### `
//! before what the user typed, `> ` before notices), `aider/utils.py`
//! (`split_chat_history_markdown`, how Aider reads it back) and
//! `aider/reasoning_tags.py`. The format is the same since version 0.5.

use super::{Adapter, Ask, Place, Unit, records_of_many};
use crate::context::{Ctx, Env};
use crate::exclude::Spot;
use crate::model::{Conversation, Message, Role};
use std::collections::HashMap;
use std::path::PathBuf;

pub struct Aider;

const ID: &str = "aider";
const FILE: &str = ".aider.chat.history.md";
const HEADING: &str = "# aider chat started at ";

/// The name of the folder that holds the file and a mark of its path. They are
/// part of each id, because a session has no id of its own, and two projects can
/// have the same name or start in one second.
fn project(unit: &Unit) -> String {
    let folder = unit.path.parent().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy();
    let name: String = folder.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
    let path = unit.path.parent().unwrap_or(&unit.path).to_string_lossy();
    format!("{name}-{:06x}", super::fnv(path.chars()) & 0xff_ffff)
}

/// `2030-01-02 10:00:00`, if the line is the heading of a session.
fn started(line: &str) -> Option<&str> {
    let time = line.strip_prefix(HEADING)?.trim_end();
    (time.len() == 19 && crate::time::parse(time).is_some()).then_some(time)
}

/// Aider writes the time of the clock on the wall. SQLite knows the time zone
/// of this computer and its past changes, and the standard library does not.
struct Clock(Option<rusqlite::Connection>);

impl Clock {
    fn utc(&self, local: &str) -> Option<i64> {
        let sql = "SELECT CAST(strftime('%s', ?1, 'utc') AS INTEGER)";
        let known = self.0.as_ref().and_then(|db| db.query_row(sql, [local], |row| row.get::<_, i64>(0)).ok());
        known.map(|seconds| seconds.saturating_mul(1000)).or_else(|| crate::time::parse(local))
    }
}

impl Adapter for Aider {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Aider"
    }

    fn default_roots(&self, env: &Env) -> Vec<PathBuf> {
        let mut roots = vec![env.home.join(FILE)];
        // A relative path means another file in each project.
        roots.extend(env.var("AIDER_CHAT_HISTORY_FILE").map(|p| env.expand(p)).filter(|p| p.is_absolute()));
        roots
    }

    fn files(&self) -> Vec<String> {
        vec![format!("**/{FILE}")]
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        Some(["", ".zst", ".gz"].iter().map(|end| format!("**/{FILE}{end}")).collect())
    }

    fn may_hold(&self, unit: &Unit, id: &str) -> bool {
        id.strip_prefix(&project(unit)).is_some_and(|rest| rest.starts_with('-'))
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let project = project(unit);
        // With another name, or in an archive, the file can be anywhere.
        let at_home = unit.place != Place::Archive && super::plain(&unit.path).file_name().is_some_and(|n| n == FILE);
        let folder = unit.path.parent().filter(|_| at_home).map(|p| p.to_string_lossy().into_owned());
        let clock = Clock(rusqlite::Connection::open_in_memory().ok());
        let mut times: HashMap<String, u32> = HashMap::new();
        let mut finish = |time: Option<&str>, lines: &mut Vec<(u64, String)>| {
            let mut id = match time {
                Some(time) => format!("{project}-{}", time.replace(' ', "T").replace(':', "-")),
                None => format!("{project}-start"),
            };
            let same = times.entry(id.clone()).or_default();
            *same += 1;
            if *same > 1 {
                id = format!("{id}-{same}");
            }
            if ctx.hears_all() {
                let text: Vec<&str> = lines.iter().map(|(_, line)| line.as_str()).collect();
                ctx.hear_about(&id, &text.join("\n"), Spot::Aside);
            }
            let mut c = Conversation::new(ID, id);
            c.messages = messages(lines, time.and_then(|t| clock.utc(t)), ask);
            lines.clear();
            // Aider writes a heading even if it is closed at once.
            if !c.messages.is_empty() {
                c.add_folder(folder.as_deref().unwrap_or_default());
                sink(c);
            }
        };
        let (mut time, mut lines): (Option<String>, Vec<(u64, String)>) = (None, Vec::new());
        records_of_many(ID, unit, ctx, |number, line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(next) = started(line) {
                finish(time.as_deref(), &mut lines);
                time = Some(next.to_owned());
            } else {
                lines.push((number, line.to_owned()));
            }
            Some(())
        });
        finish(time.as_deref(), &mut lines);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    User,
    Notice,
    Agent,
}

/// Splits the lines of one session into messages. Only the start of a session
/// has a time, so all its messages get that one.
fn messages(lines: &[(u64, String)], when: Option<i64>, ask: &Ask) -> Vec<Message> {
    // Aider ends its own lines with two spaces. An answer can have headings
    // and quotes too, but hardly ever with these spaces. An editor may have
    // removed them all, and then the start of the line has to be enough.
    let marked = |line: &str, mark: &str| line.starts_with(mark) && line.ends_with("  ");
    let strict_user = lines.iter().any(|(_, l)| marked(l, "#### "));
    let strict_notice = lines.iter().any(|(_, l)| marked(l, "> "));
    let kind = |line: &str| match line {
        l if l.starts_with("#### ") && (!strict_user || l.ends_with("  ")) => Kind::User,
        l if l.starts_with("> ") && (!strict_notice || l.ends_with("  ")) => Kind::Notice,
        _ => Kind::Agent,
    };
    let mut out = Vec::new();
    let mut current: Option<(Kind, u64, u64, String)> = None;
    for (number, line) in lines {
        let kind = kind(line);
        let text = match kind {
            Kind::User => line[5..].trim_end(),
            Kind::Notice => line[2..].trim_end(),
            Kind::Agent => line,
        };
        match &mut current {
            // An empty line ends what the user typed. Inside a message, Aider
            // marks empty lines as well.
            Some((k, _, last, all)) if *k == kind && (kind != Kind::User || *last + 1 == *number) => {
                // Empty lines are not passed on, but their numbers are missing.
                all.push_str(if *last + 1 == *number { "\n" } else { "\n\n" });
                all.push_str(text);
                *last = *number;
            }
            _ => {
                let next = (kind, *number, *number, text.to_owned());
                if let Some((kind, number, _, text)) = current.replace(next) {
                    push(kind, number, text, when, ask, &mut out);
                }
            }
        }
    }
    if let Some((kind, number, _, text)) = current {
        push(kind, number, text, when, ask, &mut out);
    }
    out
}

fn push(kind: Kind, number: u64, text: String, when: Option<i64>, ask: &Ask, out: &mut Vec<Message>) {
    let mut add = |role, hidden: bool, text: &str| {
        if !text.trim().is_empty() && (ask.hidden || !hidden) {
            let m = Message::new(number, when, role, text.trim());
            // The notices hold what commands gave back, and nothing tells which ones do.
            let is_output = role == Role::Tool;
            out.push(if is_output {
                m.output()
            } else if hidden {
                m.hidden()
            } else {
                m
            });
        }
    };
    match kind {
        Kind::Notice => add(Role::Tool, true, &text),
        // `<blank>` stands for no input. The answer to a question that was
        // given for a whole group is repeated as if it had been typed.
        Kind::User if text == "<blank>" || text.contains(" (Y)es/(N)o") => add(Role::System, true, &text),
        Kind::User => add(Role::User, false, &text),
        Kind::Agent => {
            let (thought, said) = thinking(&text);
            add(Role::Assistant, true, thought);
            add(Role::Assistant, false, said);
        }
    }
}

/// An answer begins with the thinking of the model, in the tag that Aider
/// writes or in the one that some models write themselves.
fn thinking(text: &str) -> (&str, &str) {
    for tag in ["thinking-content-7bbeb8e1441453ad999a0bbba8a46d4b", "think"] {
        let inside = text.trim_start().strip_prefix('<').and_then(|t| t.strip_prefix(tag)?.strip_prefix('>'));
        if let Some(inside) = inside {
            // Without its end, the answer was stopped while thinking.
            return inside.split_once(&format!("</{tag}>")).unwrap_or((inside, ""));
        }
    }
    ("", text)
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    const NAME: &str = "shop/.aider.chat.history.md";

    /// Writes a file in the way of `aider/io.py`.
    #[derive(Default)]
    struct Written(String);

    impl Written {
        fn start(mut self, time: &str) -> Self {
            self.0 += &format!("\n# aider chat started at {time}\n\n");
            self
        }
        fn user(mut self, text: &str) -> Self {
            self.0 += &format!("\n#### {}  \n", text.replace('\n', "  \n#### "));
            self
        }
        fn agent(mut self, text: &str) -> Self {
            self.0 += &format!("\n{text}\n\n");
            self
        }
        fn notice(mut self, text: &str) -> Self {
            self.0 += &format!("> {text}  \n");
            self
        }
    }

    fn talk() -> String {
        let first = Written::default()
            .start("2030-01-02 10:00:00")
            .notice("Aider v0.86.0")
            .notice("Git repo: .git with 4 files")
            .user("Why is the cart empty?\n\nIt was full.")
            .agent("# Reason\n\nThe cookie expired.\n\n#### Fix\n> renew it\n\n```js\nrenew()\n```")
            .notice("Tokens: 2k sent")
            .notice("Applied edit to cart.js")
            .user("/add badge.js")
            .user("also the badge");
        let thinking = "<thinking-content-7bbeb8e1441453ad999a0bbba8a46d4b>\n\nlook at css\n\n</thinking-content-7bbeb8e1441453ad999a0bbba8a46d4b>\n\nIt is hidden.";
        first
            .start("2030-01-03 09:00:00")
            .start("2030-01-04 09:00:00")
            .user("<blank>")
            .user("Run shell command? (Y)es/(N)o/(S)kip all [Yes]: all")
            .user("Why no badge?")
            .agent(thinking)
            .0
    }

    /// An id without the six characters that tell two folders of one name apart.
    fn unmarked(id: &str) -> String {
        let mut parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.remove(1).len(), 6, "{id}");
        parts.join("-")
    }

    #[test]
    fn splits_sessions_and_speakers() {
        let (all, warnings) = read_files(&Aider, &[(NAME, talk().as_bytes())], &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        let ids: Vec<_> = all.iter().map(|c| unmarked(&c.id)).collect();
        assert_eq!(ids, ["shop-2030-01-02T10-00-00", "shop-2030-01-04T09-00-00"]);
        assert_eq!(
            visible(&all[0]),
            [
                "User: Why is the cart empty?\n\nIt was full.",
                "Assistant: # Reason\n\nThe cookie expired.\n\n#### Fix\n> renew it\n\n```js\nrenew()\n```",
                "User: /add badge.js",
                "User: also the badge"
            ]
        );
        assert_eq!(visible(&all[1]), ["User: Why no badge?", "Assistant: It is hidden."]);
        assert_eq!(all[0].messages.len(), 4);
        assert_eq!(all[0].messages[0].key, "7");
        assert_eq!(all[0].folders.len(), 1);
        assert!(all[0].folders[0].ends_with("/shop"));
        assert_eq!((all[0].title.as_deref(), all[0].subagent, all[0].archived), (None, false, false));
    }

    #[test]
    fn hidden_text_comes_only_when_asked() {
        let ask = Ask { hidden: true, ..Ask::default() };
        let (all, _) = read_files(&Aider, &[(NAME, talk().as_bytes())], &ask);
        let hidden: Vec<_> =
            all.iter().flat_map(|c| &c.messages).filter(|m| m.hidden).map(|m| m.text.as_str()).collect();
        assert_eq!(
            hidden,
            [
                "Aider v0.86.0\nGit repo: .git with 4 files",
                "Tokens: 2k sent\nApplied edit to cart.js",
                "<blank>",
                "Run shell command? (Y)es/(N)o/(S)kip all [Yes]: all",
                "look at css"
            ]
        );
    }

    #[test]
    fn the_time_is_local() {
        let (all, _) = read_files(&Aider, &[(NAME, talk().as_bytes())], &Ask::default());
        let time = all[0].messages[0].time.unwrap();
        assert!(all[0].messages.iter().all(|m| m.time == Some(time)));
        let db = rusqlite::Connection::open_in_memory().unwrap();
        let sql = "SELECT datetime(?1, 'unixepoch', 'localtime')";
        let back: String = db.query_row(sql, [time / 1000], |row| row.get(0)).unwrap();
        assert_eq!(back, "2030-01-02 10:00:00");
        assert_eq!(Clock(None).utc("1970-01-01 00:00:01"), Some(1000));
    }

    #[test]
    fn a_file_without_trailing_spaces_or_headings_is_read() {
        let text = "#### Plan the beds\n#### and paths\n\nTwo beds.\n\n> Tokens: 1k sent\n\n#### Thanks\n";
        let (all, _) = read_files(&Aider, &[(NAME, text.as_bytes())], &Ask::default());
        assert_eq!(unmarked(&all[0].id), "shop-start");
        assert_eq!(visible(&all[0]), ["User: Plan the beds\nand paths", "Assistant: Two beds.", "User: Thanks"]);
        assert_eq!(all[0].messages[0].time, None);
        let windows = talk().replace('\n', "\r\n");
        let (all, _) = read_files(&Aider, &[(NAME, windows.as_bytes())], &Ask::default());
        assert_eq!(visible(&all[0])[0], "User: Why is the cart empty?\n\nIt was full.");
    }

    #[test]
    fn sessions_of_one_second_and_strange_headings_stay_apart() {
        let text = Written::default()
            .start("2030-01-02 10:00:00")
            .user("one")
            .start("2030-01-02 10:00:00")
            .user("two")
            .agent("# aider chat started at noon")
            .0;
        let (all, _) = read_files(&Aider, &[("a b@c/.aider.chat.history.md", text.as_bytes())], &Ask::default());
        let ids: Vec<_> = all.iter().map(|c| unmarked(&c.id)).collect();
        assert_eq!(ids, ["a_b_c-2030-01-02T10-00-00", "a_b_c-2030-01-02T10-00-00-2"]);
        assert_eq!(visible(&all[1]), ["User: two", "Assistant: # aider chat started at noon"]);
        let unit = Unit {
            path: "/w/a b@c/.aider.chat.history.md".into(),
            root: "/w".into(),
            place: Place::Default,
            size: 0,
            changed: 0,
            pack: None,
            listed: Default::default(),
            ways: vec![],
            is_archived: false,
            tool: Default::default(),
        };
        assert!(Aider.may_hold(&unit, &format!("{}-start", project(&unit))));
        assert!(!Aider.may_hold(&unit, "shop-2030-01-02T10-00-00"));
    }

    #[test]
    fn only_a_file_in_its_project_tells_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("talks.md");
        std::fs::write(&path, talk()).unwrap();
        // The root names the file itself.
        let (all, _) = read_root(&Aider, &path, &Ask::default());
        assert_eq!((all.len(), all[0].folders.len()), (2, 0));
        let mut env = Env { home: "/home/me".into(), ..Env::default() };
        env.vars.insert("AIDER_CHAT_HISTORY_FILE".into(), "talks.md".into());
        assert_eq!(Aider.default_roots(&env), [PathBuf::from("/home/me/.aider.chat.history.md")]);
        env.vars.insert("AIDER_CHAT_HISTORY_FILE".into(), "~/talks.md".into());
        assert_eq!(Aider.default_roots(&env)[1], PathBuf::from("/home/me/talks.md"));
    }

    #[test]
    fn survives_damaged_files() {
        survives_damage(&Aider, NAME, talk().as_bytes());
        // Bytes that are not UTF-8 cost only themselves.
        let mut bytes = talk().into_bytes();
        let at = talk().find("cookie").unwrap();
        bytes[at] = 0xff;
        let (all, _) = read_files(&Aider, &[(NAME, &bytes)], &Ask::default());
        assert_eq!(all[0].messages.len(), 4);
        assert!(all[0].messages[1].text.contains("\u{fffd}ookie expired"));
    }

    #[test]
    fn leading_utf8_bom_keeps_first_session_timestamp() {
        let bom = format!("\u{feff}{}", talk());
        let (all, warnings) = read_files(&Aider, &[(NAME, bom.as_bytes())], &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 2);
        assert!(all[0].messages[0].time.is_some());
    }

    #[test]
    fn compressed_history_in_project_keeps_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop/.aider.chat.history.md.gz");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, talk().as_bytes()).unwrap();
        std::fs::write(&path, gz.finish().unwrap()).unwrap();
        let (all, warnings) = read_root(&Aider, &path, &Ask::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(all.len(), 2);
        assert!(all[0].folders.first().is_some_and(|f| f.ends_with("/shop")), "{:?}", all[0].folders);
    }
}
