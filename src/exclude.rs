//! The exclusion list of `threadgrep serve`: conversations and messages that no
//! caller may see.
//!
//! When something cannot be decided, it is left out. Matching ignores case,
//! accents, spacing and punctuation.

use crate::context::Env;
use crate::model::{Conversation, Message, Role};
use crate::policy::resolve;
use crate::squeeze::{entity_end, is_accent, may_have, squeeze};
use crate::{glob, json, text};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use unicode_normalization::UnicodeNormalization;

const MAX_GIT_CONFIG: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Hide {
    #[default]
    Conversation,
    Messages,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct File {
    folders: Vec<String>,
    titles: Vec<String>,
    roots: Vec<String>,
    terms: Vec<TermsSection>,
    hidden_text: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TermsSection {
    #[serde(default)]
    words: Vec<String>,
    #[serde(default)]
    patterns: Vec<String>,
    #[serde(default)]
    hide: Hide,
    #[serde(default)]
    whole_words: bool,
    folders: Option<Vec<String>>,
    #[serde(default)]
    except_folders: Vec<String>,
}

/// What a stored record belongs to. A rule with `hide = "messages"` must know
/// which message to hide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot<'a> {
    /// The line of a text file. It holds a message, or something that was
    /// recorded between two messages.
    Line(u64),
    /// The message with this key.
    Message(&'a str),
    /// The conversation as a whole, or nobody knows which message.
    Whole,
    /// Something that is never shown, or whose text is all in the messages.
    Aside,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Line(u64),
    Message(String),
    Whole,
}

/// The rules that have a word in some record of a conversation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heard {
    /// Rules that hide the conversation.
    whole: BTreeSet<usize>,
    /// Rules that hide messages, each with the place and the text.
    parts: BTreeSet<(usize, Place, String)>,
    /// Lines that only give the conversation a title.
    titles: BTreeSet<u64>,
}

impl Heard {
    pub fn add(&mut self, other: Heard) {
        self.whole.extend(other.whole);
        self.parts.extend(other.parts);
        self.titles.extend(other.titles);
    }

    pub fn title_at(&mut self, line: u64) {
        self.titles.insert(line);
    }

    pub fn is_empty(&self) -> bool {
        self.whole.is_empty() && self.parts.is_empty()
    }
}

/// The character that an HTML entity stands for, without `&` and `;`. A letter
/// with an accent gives the letter, and other names give a space.
fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let hex = number.strip_prefix(['x', 'X']);
        return char::from_u32(hex.map_or_else(|| number.parse().ok(), |h| u32::from_str_radix(h, 16).ok())?);
    }
    const ACCENTS: [&str; 13] =
        ["acute", "grave", "circ", "uml", "tilde", "cedil", "ring", "caron", "slash", "breve", "macr", "ogon", "strok"];
    let mut letters = name.chars();
    let first = letters.next().filter(char::is_ascii_alphabetic)?;
    match name {
        "amp" | "AMP" => Some('&'),
        "szlig" => Some('ß'),
        "aelig" | "AElig" => Some('æ'),
        "oelig" | "OElig" => Some('œ'),
        _ if ACCENTS.contains(&letters.as_str()) => Some(first),
        _ => name.bytes().all(|b| b.is_ascii_alphanumeric()).then_some(' '),
    }
}

/// The text with its escapes resolved: HTML entities, `%20` and the escapes of
/// JSON inside a text. `None` when there are none.
fn unescaped(text: &str) -> Option<String> {
    let hex = |digits: Option<&str>| u32::from_str_radix(digits?, 16).ok();
    let mut out = String::new();
    let (mut from, mut at) = (0, 0);
    while let Some(next) = memchr::memchr3(b'&', b'%', b'\\', &text.as_bytes()[at..]) {
        at += next;
        let rest = &text[at + 1..];
        let found: Option<(usize, char)> = match text.as_bytes()[at] {
            b'&' => entity_end(rest.as_bytes()).and_then(|end| Some((end + 2, entity(&rest[..end])?))),
            b'%' => hex(rest.get(..2)).and_then(|code| {
                // Letters outside ASCII take several of these.
                let (mut bytes, mut len) = (vec![code as u8], 3);
                while std::str::from_utf8(&bytes).is_err() && bytes.len() < 4 {
                    bytes.push(hex(text[at + len..].strip_prefix('%')?.get(..2))? as u8);
                    len += 3;
                }
                Some((len, std::str::from_utf8(&bytes).ok()?.chars().next()?))
            }),
            _ => match rest.as_bytes().first() {
                Some(b'n' | b't' | b'r' | b'b' | b'f') => Some((2, ' ')),
                Some(b'u') => hex(rest.get(1..5)).and_then(|code| match char::from_u32(code) {
                    Some(c) => Some((6, c)),
                    // The first half of a character. The other half is the next
                    // escape, which can have more backslashes.
                    None => {
                        let next = rest.get(5..)?;
                        let other = next.trim_start_matches('\\');
                        let low = hex(other.strip_prefix('u')?.get(..4)).filter(|_| other.len() < next.len())?;
                        let c = char::decode_utf16([code as u16, low as u16]).next()?.ok()?;
                        Some((6 + next.len() - other.len() + 5, c))
                    }
                }),
                Some(b'x') => hex(rest.get(1..3)).and_then(char::from_u32).map(|c| (4, c)),
                _ => None,
            },
        };
        match found {
            Some((len, c)) => {
                out.push_str(&text[from..at]);
                out.push(c);
                at += len;
                from = at;
            }
            None => at += 1,
        }
    }
    (from > 0).then(|| out + &text[from..])
}

/// A text as it is, and with its escapes resolved. An entity can be escaped
/// once more, so this is repeated a few times.
fn readings(text: &str) -> Vec<Cow<'_, str>> {
    let mut out = vec![Cow::Borrowed(text)];
    while out.len() < 4
        && let Some(next) = unescaped(&out[out.len() - 1])
    {
        out.push(Cow::Owned(next));
    }
    out
}

/// A text without ids and encoded data, in which a short word can appear by
/// chance. `None` when nothing is left.
fn without_code(text: &str) -> Option<Cow<'_, str>> {
    let data = text.strip_prefix("data:").and_then(|t| t.split_once(',')).map_or(text, |(_, data)| data);
    let is_encoded = |b: u8| b.is_ascii_alphanumeric() || b"+/=_-".contains(&b);
    if data.len() >= 200 && data.bytes().all(is_encoded) {
        if !is_random(data) {
            return Some(Cow::Borrowed(data));
        }
        // A long path has only these characters too, and can hold a random name.
        let has_word =
            |part: &str| part.split(|c: char| !c.is_ascii_alphanumeric()).any(|run| run.len() >= 4 && !is_random(run));
        let words: Vec<&str> = data.split('/').filter(|part| has_word(part)).collect();
        return (!words.is_empty()).then(|| Cow::Owned(words.join("/")));
    }
    let uuid = text.len() == 36 && text.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    let id = ["toolu_", "srvtoolu_", "msg_", "req_", "call_", "resp_", "rs_", "fc_"].iter().any(|p| {
        text.strip_prefix(p).is_some_and(|t| {
            t.len() >= 16 && t.bytes().all(|b| b.is_ascii_alphanumeric()) && t.bytes().any(|b| b.is_ascii_digit())
        })
    });
    (!uuid && !id).then_some(Cow::Borrowed(text))
}

/// Capitals, small letters and digits take turns, unlike in words. In encoded
/// data, about 62 of 100 neighbours are of different kinds.
fn is_random(text: &str) -> bool {
    let kind = |b: &u8| (b.is_ascii_uppercase(), b.is_ascii_lowercase(), b.is_ascii_digit());
    let pairs = text.as_bytes().windows(2).filter(|w| w.iter().all(u8::is_ascii_alphanumeric));
    let (mut all, mut turns) = (0usize, 0usize);
    for pair in pairs {
        all += 1;
        turns += usize::from(kind(&pair[0]) != kind(&pair[1]));
    }
    turns * 5 >= all * 2 && all > 0
}

/// Every reading of a text, each with its squeezed form.
fn squeezed(text: &str) -> Vec<(Cow<'_, str>, String)> {
    readings(text)
        .into_iter()
        .map(|t| {
            let low = squeeze(&t);
            (t, low)
        })
        .collect()
}

struct Term {
    find: memchr::memmem::Finder<'static>,
    whole: bool,
}

impl Term {
    fn new(word: &str, whole: bool) -> Result<Self, String> {
        let low = squeeze(word);
        let least = if whole { 2 } else { 3 };
        if low.chars().count() < least {
            return Err(format!(
                "\"{word}\" is too short: it needs {least} letters or digits{}",
                if whole { "" } else { ", or 2 with whole_words = true" }
            ));
        }
        Ok(Self { find: memchr::memmem::Finder::new(low.as_bytes()).into_owned(), whole })
    }

    /// `low` is the squeezed text.
    fn is_in(&self, text: &str, low: &str) -> bool {
        self.find.find(low.as_bytes()).is_some() && (!self.whole || self.stands_alone(text))
    }

    /// The match starts and ends where a word of the original text does.
    fn stands_alone(&self, text: &str) -> bool {
        let mut low = String::with_capacity(text.len());
        // Places in `low` where the original has something between the letters.
        let mut gaps = vec![0];
        for c in text.chars() {
            let before = low.len();
            low.push_str(&squeeze(c.encode_utf8(&mut [0; 4])));
            let joins = low.len() > before || is_accent(c);
            if !joins && gaps.last() != Some(&before) {
                gaps.push(before);
            }
        }
        gaps.push(low.len());
        let gap = |at: usize| gaps.binary_search(&at).is_ok();
        let len = self.find.needle().len();
        (0..low.len())
            .filter(|&at| gap(at))
            .any(|at| low.as_bytes()[at..].starts_with(self.find.needle()) && gap(at + len))
    }
}

/// What the recorded folders of a conversation are compared as. `None` when a
/// folder is not recorded or its real place cannot be known.
type Places = Option<Vec<Vec<String>>>;

/// Folder patterns: a path covers everything below it, and a bare name matches
/// a folder with that name anywhere. `*` stays inside a name, `**` crosses.
struct Folders(Vec<String>);

impl Folders {
    fn new(patterns: &[String], env: &Env) -> Result<Self, String> {
        let mut out = Vec::new();
        for pattern in patterns {
            let full = env.expand(pattern);
            if pattern.starts_with('~') && !full.is_absolute() {
                return Err(format!("\"{pattern}\": write the full path"));
            }
            let written = full.to_str().ok_or_else(|| format!("\"{pattern}\" is not a path"))?;
            let real = resolve(&full).and_then(|r| r.to_str().map(str::to_owned));
            for form in [Some(written.to_owned()), real].into_iter().flatten() {
                let mut parts = Vec::new();
                for part in form.split('/').filter(|p| !p.is_empty() && *p != ".") {
                    let low: Vec<String> = part.split('*').map(squeeze).collect();
                    if part == ".." || (low.len() == 1 && low[0].is_empty()) {
                        return Err(format!("\"{pattern}\": \"{part}\" cannot be compared"));
                    }
                    parts.push(low.join("*"));
                }
                if parts.is_empty() {
                    return Err(format!("\"{pattern}\" names no folder"));
                }
                let start = if full.is_absolute() { "" } else { "**/" };
                let glob = format!("{start}{}/**", parts.join("/"));
                if !out.contains(&glob) {
                    out.push(glob);
                }
            }
        }
        Ok(Self(out))
    }

    fn has(&self, place: &[String]) -> bool {
        place.iter().any(|form| self.0.iter().any(|g| glob::matches(g, form)))
    }
}

/// A folder in the form in which patterns are compared.
fn comparable(path: &Path) -> String {
    let mut out = String::new();
    for part in path.to_string_lossy().split('/').filter(|p| !p.is_empty() && *p != ".") {
        let low = squeeze(part);
        out.push('/');
        // A name of punctuation alone still takes its place in the path.
        out.push_str(if low.is_empty() { "_" } else { &low });
    }
    out
}

/// The repository that a git worktree belongs to.
fn main_of_worktree(folder: &Path) -> Option<PathBuf> {
    let git = folder.ancestors().map(|a| a.join(".git")).find(|g| g.exists())?;
    if git.is_dir() || std::fs::metadata(&git).ok()?.len() > 8192 {
        return None;
    }
    let text = std::fs::read_to_string(&git).ok()?;
    let target = git.parent()?.join(text.strip_prefix("gitdir:")?.trim());
    let common = target.ancestors().find(|a| a.file_name().is_some_and(|n| n == "worktrees"))?.parent()?;
    let main = if common.file_name().is_some_and(|n| n == ".git") { common.parent()? } else { common };
    resolve(main)
}

struct TermRule {
    terms: Vec<Term>,
    patterns: Vec<Regex>,
    hide: Hide,
    /// Only in these folders.
    only: Option<Folders>,
    except: Folders,
}

impl TermRule {
    /// Where a folder is unknown, the rule applies.
    fn applies(&self, places: &Places) -> bool {
        let Some(places) = places else { return true };
        self.only.as_ref().is_none_or(|f| places.iter().any(|p| f.has(p))) && !places.iter().all(|p| self.except.has(p))
    }

    fn is_in(&self, readings: &[(Cow<str>, String)]) -> bool {
        readings.iter().any(|(text, low)| {
            self.terms.iter().any(|t| t.is_in(text, low)) || !self.patterns.is_empty() && self.has_pattern(text)
        })
    }

    /// In the text as it is, and with plain letters.
    fn has_pattern(&self, text: &str) -> bool {
        let plain = (!text.is_ascii()).then(|| text::normalize(&text.nfkc().collect::<String>(), true));
        self.patterns.iter().any(|p| p.is_match(text) || plain.as_ref().is_some_and(|t| p.is_match(t)))
    }
}

/// The engine takes a time that is proportional to the text, whatever the
/// pattern. The limit is for the memory of a large one.
fn pattern(text: &str) -> Result<Regex, String> {
    let made = RegexBuilder::new(text).case_insensitive(true).size_limit(1 << 20).build();
    let made = made.map_err(|e| format!("\"{text}\" is not a valid pattern: {e}"))?;
    if made.is_match("") {
        return Err(format!("\"{text}\" matches an empty text, so it would hide everything"));
    }
    Ok(made)
}

/// The addresses in the configuration of the repository around a folder, with
/// the names of the remotes. Empty without a repository. `None` when there is one
/// that cannot be read.
fn remotes_of(folder: &Path) -> Option<Vec<String>> {
    let is_absent = |e: &std::io::Error| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory);
    let mut found = None;
    for git in folder.ancestors().map(|a| a.join(".git")) {
        match std::fs::metadata(&git) {
            Ok(meta) => {
                found = Some((git, meta));
                break;
            }
            Err(e) if is_absent(&e) => {}
            Err(_) => return None,
        }
    }
    let Some((git, meta)) = found else { return Some(vec![]) };
    let read = |path: &Path| {
        let mut text = Vec::new();
        std::fs::File::open(path)?.take(MAX_GIT_CONFIG + 1).read_to_end(&mut text)?;
        if text.len() as u64 > MAX_GIT_CONFIG {
            return Err(ErrorKind::FileTooLarge.into());
        }
        Ok(String::from_utf8_lossy(&text).into_owned())
    };
    let common = if meta.is_dir() {
        git
    } else {
        // A worktree or a submodule. Only a worktree shares the configuration.
        let own = git.parent()?.join(read(&git).ok()?.strip_prefix("gitdir:")?.trim());
        match read(&own.join("commondir")) {
            Ok(common) => own.join(common.trim()),
            Err(e) if is_absent(&e) => own,
            Err(_) => return None,
        }
    };
    let config = match read(&common.join("config")) {
        Ok(config) => config,
        Err(e) if is_absent(&e) => return Some(vec![]),
        Err(_) => return None,
    };
    let mut inside = false;
    let mut out = Vec::new();
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            let head = line.to_ascii_lowercase();
            // `[url "x"]` replaces the start of an address.
            inside = head.starts_with("[remote") || head.starts_with("[url");
        }
        if inside {
            out.push(line.to_owned());
        }
    }
    Some(out)
}

/// The parts of an address of a remote, as if they were folders.
fn as_folder(line: &str) -> String {
    let address = line.split_once('=').map_or(line, |(_, address)| address).trim().trim_matches('"');
    comparable(Path::new(&address.trim_end_matches('/').trim_end_matches(".git").replace(':', "/")))
}

pub struct Exclusions {
    folders: Folders,
    titles: Vec<String>,
    roots: Folders,
    rules: Vec<TermRule>,
    hidden_text: bool,
    /// Folders are looked up on disk, and many conversations share one.
    known: Mutex<HashMap<String, Option<Vec<String>>>>,
    /// The same for the remotes of their repositories.
    remotes: Mutex<HashMap<String, Option<Arc<Vec<String>>>>>,
}

impl std::fmt::Debug for Exclusions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Exclusions")
    }
}

/// What is left of a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    All,
    /// Messages, the title or the folder were removed. The flags say whether
    /// the title and the folder may be shown.
    Some {
        title: bool,
        folder: bool,
    },
    Nothing,
}

impl Exclusions {
    pub fn load(path: &str, env: &Env) -> Result<Self, String> {
        let full = env.expand(path);
        if !full.is_absolute() {
            return Err(format!("{path}: write the full path of the exclusion list"));
        }
        let text = crate::logins::read_list(&full).map_err(|e| format!("{path}: {e}"))?;
        Self::parse(&text, env).map_err(|e| format!("{path}: {}", e.trim_end()))
    }

    fn parse(text: &str, env: &Env) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
        if file.folders.is_empty() && file.titles.is_empty() && file.roots.is_empty() && file.terms.is_empty() {
            return Err("the exclusion list has no rule. Remove the setting if nothing is to be left out".into());
        }
        let folders = |key: &str, list: &[String]| Folders::new(list, env).map_err(|e| format!("{key}: {e}"));
        let mut titles = Vec::new();
        for title in &file.titles {
            let low: Vec<String> = title.split('*').map(squeeze).collect();
            if low.concat().is_empty() {
                return Err(format!("titles: \"{title}\" has no letters or digits"));
            }
            titles.push(format!("*{}*", low.join("*")));
        }
        let mut rules = Vec::new();
        for (i, section) in file.terms.iter().enumerate() {
            let at = |what: &str| format!("terms section {}, {what}", i + 1);
            if section.words.is_empty() && section.patterns.is_empty() {
                return Err(format!("{}: is empty", at("words")));
            }
            if section.folders.as_ref().is_some_and(Vec::is_empty) {
                return Err(format!("{}: is empty, so the section would never apply", at("folders")));
            }
            rules.push(TermRule {
                terms: section
                    .words
                    .iter()
                    .map(|w| Term::new(w, section.whole_words))
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("{}: {e}", at("words")))?,
                patterns: section
                    .patterns
                    .iter()
                    .map(|p| pattern(p))
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("{}: {e}", at("patterns")))?,
                hide: section.hide,
                only: section.folders.as_ref().map(|f| folders(&at("folders"), f)).transpose()?,
                except: folders(&at("except_folders"), &section.except_folders)?,
            });
        }
        Ok(Self {
            folders: folders("folders", &file.folders)?,
            titles,
            roots: folders("roots", &file.roots)?,
            rules,
            hidden_text: file.hidden_text.unwrap_or(true),
            known: Mutex::default(),
            remotes: Mutex::default(),
        })
    }

    /// True when a title that a conversation had before can matter.
    pub fn needs_old_titles(&self) -> bool {
        !self.titles.is_empty() || !self.rules.is_empty()
    }

    /// True when tool text, thinking and injected text must be read to decide.
    pub fn needs_hidden_text(&self) -> bool {
        self.hidden_text && !self.rules.is_empty()
    }

    fn place(&self, folder: &str) -> Option<Vec<String>> {
        if let Some(known) = self.known.lock().unwrap_or_else(|e| e.into_inner()).get(folder) {
            return known.clone();
        }
        let place = resolve(Path::new(folder)).map(|real| {
            let mut forms = vec![comparable(Path::new(folder)), comparable(&real)];
            forms.extend(main_of_worktree(&real).map(|m| comparable(&m)));
            forms.dedup();
            forms
        });
        self.known.lock().unwrap_or_else(|e| e.into_inner()).insert(folder.to_owned(), place.clone());
        place
    }

    /// What the repositories of these folders say about where they came from.
    /// `None` when one of them cannot be read.
    fn remotes(&self, folders: &[String]) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for folder in folders {
            let known = self.remotes.lock().unwrap_or_else(|e| e.into_inner()).get(folder).cloned();
            let found = known.unwrap_or_else(|| {
                let real = resolve(Path::new(folder));
                let found = real.map_or(Some(vec![]), |real| remotes_of(&real)).map(Arc::new);
                self.remotes.lock().unwrap_or_else(|e| e.into_inner()).insert(folder.clone(), found.clone());
                found
            });
            out.extend(found?.iter().cloned());
        }
        Some(out)
    }

    /// True when a rule needs a comparison that the quick look cannot replace.
    fn is_slow(rules: &[&TermRule]) -> bool {
        rules.iter().any(|r| !r.patterns.is_empty())
    }

    /// Looks for the words in a record as a tool stored it. `known` is what was
    /// heard before, so that a rule that hides everything is not asked again.
    pub fn listen(&self, record: &str, spot: Spot, known: &Heard) -> Heard {
        let mut heard = Heard::default();
        let mut open: Vec<usize> = (0..self.rules.len())
            .filter(|i| match self.rules[*i].hide {
                Hide::Conversation => !known.whole.contains(i),
                Hide::Messages => spot != Spot::Aside,
            })
            .collect();
        let words: Vec<_> = open.iter().flat_map(|i| &self.rules[*i].terms).map(|t| &t.find).collect();
        let rules: Vec<&TermRule> = open.iter().map(|i| &self.rules[*i]).collect();
        // Most records end here. Everything after this is exact and slow.
        if !self.hidden_text
            || open.is_empty()
            || !Self::is_slow(&rules) && !may_have(record, json::is_json(record), &words)
        {
            return heard;
        }
        let place = match spot {
            Spot::Line(number) => Place::Line(number),
            Spot::Message(key) => Place::Message(key.to_owned()),
            Spot::Whole | Spot::Aside => Place::Whole,
        };
        let mut hear = |text: &str| {
            if text.len() < 2 || open.is_empty() {
                return;
            }
            let Some(plain) = without_code(text) else { return };
            let readings = squeezed(&plain);
            open.retain(|i| {
                let found = self.rules[*i].is_in(&readings);
                let whole = self.rules[*i].hide == Hide::Conversation;
                if found && whole {
                    heard.whole.insert(*i);
                } else if found {
                    heard.parts.insert((*i, place.clone(), text.to_owned()));
                }
                !(found && whole)
            });
        };
        if !json::texts(record, &mut hear) {
            hear(record);
        }
        heard
    }

    fn places(&self, folders: &[String]) -> Places {
        if folders.is_empty() { None } else { folders.iter().map(|f| self.place(f)).collect() }
    }

    /// True when what [`Exclusions::listen`] heard hides a conversation that ran
    /// in these folders.
    pub fn hides(&self, folders: &[String], heard: &Heard) -> bool {
        !heard.whole.is_empty() && {
            let places = self.places(folders);
            heard.whole.iter().any(|i| self.rules[*i].applies(&places))
        }
    }

    /// Removes the messages whose records have a word that is not in their text,
    /// such as an attachment, a reminder or a linked pull request. False when no
    /// message can be blamed: the whole conversation is then hidden. `titles`
    /// are titles from other records.
    pub fn mute(&self, c: &mut Conversation, titles: &[&str], heard: &Heard) -> bool {
        if heard.parts.is_empty() {
            return true;
        }
        let places = self.places(&c.folders);
        let known: Vec<&str> =
            c.title.iter().chain(&c.titles).map(String::as_str).chain(titles.iter().copied()).collect();
        // Some tools give their messages other names than the number of a line.
        let line = |m: &Message| m.key.parse::<u64>().ok();
        let has_lines = c.messages.iter().any(|m| line(m).is_some());
        let mut keys: BTreeSet<String> = BTreeSet::new();
        for (rule, place, text) in &heard.parts {
            // `apply` looks at the folders, the titles and the text of each message.
            let is_title = match place {
                Place::Line(number) => !has_lines || heard.titles.contains(number),
                Place::Message(_) => false,
                Place::Whole => true,
            };
            if !self.rules[*rule].applies(&places)
                || c.folders.contains(text)
                || is_title && known.contains(&text.as_str())
            {
                continue;
            }
            let key = match place {
                Place::Message(key) => c.messages.iter().find(|m| m.key == *key),
                Place::Line(number) if has_lines => {
                    let own = number.to_string();
                    // It belongs to the message that the reader saw before it.
                    let seen = || c.messages.iter().filter(|m| !m.hidden);
                    let before = || seen().rfind(|m| line(m).is_some_and(|l| l < *number));
                    c.messages.iter().find(|m| m.key == own).or_else(before).or_else(|| seen().next())
                }
                Place::Line(_) | Place::Whole => {
                    if c.messages.iter().any(|m| m.text.contains(text.as_str())) {
                        continue;
                    }
                    None
                }
            };
            match key {
                Some(m) => keys.insert(m.key.clone()),
                None => return false,
            };
        }
        c.messages.retain(|m| !keys.contains(&m.key));
        true
    }

    /// Removes what the rules hide. `titles` are titles from other records,
    /// and `files` is every path that leads to the file.
    pub fn apply(&self, c: &mut Conversation, titles: &[&str], files: &[PathBuf]) -> Left {
        let places = self.places(&c.folders);
        if !self.folders.0.is_empty() && places.as_ref().is_none_or(|p| p.iter().any(|p| self.folders.has(p))) {
            return Left::Nothing;
        }
        // Without its address, nobody knows whose repository it is.
        let Some(remotes) =
            (if self.folders.0.is_empty() && self.rules.is_empty() { Some(vec![]) } else { self.remotes(&c.folders) })
        else {
            return Left::Nothing;
        };
        if !self.folders.0.is_empty() && remotes.iter().any(|r| self.folders.has(&[as_folder(r)])) {
            return Left::Nothing;
        }
        let in_root = |file: &PathBuf| self.place(&file.to_string_lossy()).is_none_or(|p| self.roots.has(&p));
        if !self.roots.0.is_empty() && files.iter().any(in_root) {
            return Left::Nothing;
        }
        // Without a title, the first message is shown as one.
        let first = |typed: bool| c.messages.iter().find(|m| !m.hidden && (!typed || m.role == Role::User));
        let first = first(true).or_else(|| first(false)).map(|m| text::shorten(&m.text, 1000));
        let names: Vec<&str> =
            c.title.iter().chain(&c.titles).map(String::as_str).chain(titles.iter().copied()).collect();
        let hidden = |title: &str| {
            squeezed(title).iter().any(|(_, low)| self.titles.iter().any(|pattern| glob::matches(pattern, low)))
        };
        if !self.titles.is_empty() && names.iter().copied().chain(first.as_deref()).any(hidden) {
            return Left::Nothing;
        }

        let rules: Vec<&TermRule> = self.rules.iter().filter(|r| r.applies(&places)).collect();
        if rules.is_empty() {
            return Left::All;
        }
        let words: Vec<_> = rules.iter().flat_map(|r| &r.terms).map(|t| &t.find).collect();
        let is_slow = Self::is_slow(&rules);
        let hit = |hide: Hide, text: &str| {
            if !is_slow && !may_have(text, false, &words) {
                return false;
            }
            let readings = squeezed(text);
            rules.iter().any(|r| r.hide == hide && r.is_in(&readings))
        };
        let files: Vec<Cow<str>> = files.iter().map(|f| f.to_string_lossy()).collect();
        let folders = || c.folders.iter().map(String::as_str).chain(files.iter().map(AsRef::as_ref));
        let folders = || folders().chain(remotes.iter().map(String::as_str));
        if names.iter().copied().chain(folders()).any(|t| hit(Hide::Conversation, t))
            || hit(Hide::Conversation, &c.id)
            || hit(Hide::Messages, &c.id)
        {
            return Left::Nothing;
        }
        let title = !names.iter().any(|t| hit(Hide::Messages, t));
        let folder = !folders().any(|t| hit(Hide::Messages, t));
        let before = c.messages.len();
        let mut whole = false;
        c.messages.retain(|m| {
            if whole {
                return true;
            }
            if !is_slow && !may_have(&m.text, false, &words) {
                return true;
            }
            let readings = squeezed(&m.text);
            let mut keep = true;
            for rule in rules.iter().filter(|r| r.is_in(&readings)) {
                whole |= rule.hide == Hide::Conversation;
                keep = false;
            }
            keep
        });
        if whole {
            return Left::Nothing;
        }
        if title && folder && c.messages.len() == before {
            return Left::All;
        }
        if !title {
            c.title = None;
        }
        if !folder {
            c.folders.clear();
        }
        Left::Some { title, folder }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn list(text: &str) -> Exclusions {
        parse(text).unwrap()
    }

    fn parse(text: &str) -> Result<Exclusions, String> {
        Exclusions::parse(text, &Env { home: "/home/me".into(), ..Env::default() })
    }

    fn talk(folder: &str, said: &[&str]) -> Conversation {
        let mut c = Conversation::new("claude", "1");
        c.add_folder(folder);
        c.messages = said.iter().enumerate().map(|(i, t)| Message::new(i, None, Role::User, *t)).collect();
        c
    }

    fn left(rules: &str, c: &Conversation) -> Left {
        list(rules).apply(&mut c.clone(), &[], &["/store/1.jsonl".into()])
    }

    const SOME: Left = Left::Some { title: true, folder: true };

    #[test]
    fn terms_ignore_case_spacing_punctuation_and_accents() {
        let rules = "[[terms]]\nwords = [\"Juniper Bay\"]";
        for text in [
            "juniper bay",
            "JUNIPERBAY",
            "x juniper-bay_x",
            "Juniper\n  Bay",
            "j.u.n.i.p.e.r b a y",
            "Júniper\u{200b}Bay",
            "Juniper&nbsp;Bay",
            "J&#117;niper&#x20;Bay",
            "J&#00000000000117;niper Bay",
            "J&#x000000000000000075;niper&#0000000000000032;Bay",
            r"\ud835\udc09uniper Bay",
            r"Juniper \\uD835\\uDC01ay",
            "J&uacute;niper Bay",
            "Juniper&amp;nbsp;Bay",
            "Juniper%20Bay",
            "J%C3%BAniper+Bay",
            r#"{\"note\":\"Juniper\nBay\"}"#,
            r"\u004auniper\tBay",
            "\u{ff2a}\u{ff55}\u{ff4e}\u{ff49}\u{ff50}\u{ff45}\u{ff52} \u{ff22}\u{ff41}\u{ff59}",
            "Ⓙⓤⓝⓘⓟⓔⓡ 𝐁𝐚𝐲",
        ] {
            assert_eq!(left(rules, &talk("/w", &["fine", text])), Left::Nothing, "{text}");
        }
        assert_eq!(left(rules, &talk("/w", &["juniper", "bay"])), Left::All);
    }

    #[test]
    fn a_word_is_heard_anywhere_in_a_record() {
        let list = list("[[terms]]\nwords = [\"Juniper Bay\", \"face\"]");
        let heard = |record: &str| !list.listen(record, Spot::Whole, &Heard::default()).is_empty();
        for record in [
            r#"{"type":"new","deep":[{"x":{"y":"to juniper bay"}}]}"#,
            r#"{"a":"\u004auniper\nBay"}"#,
            r#"{"Juniper Bay":1}"#,
            r#""juniper-bay""#,
            "plain Juniper Bay",
            "[note] for Juniper Bay",
            "{Juniper Bay} and \"more\"",
            r#"{"cut off":"Juniper Bay"#,
            // An escape that is a part of the next one.
            r#"{"a":"Juniper\u0026nbsp;Bay"}"#,
            r#"{"a":"Juniper&nbsp\u003bBay"}"#,
            r#"{"a":"Juniper\u002520Bay"}"#,
            r#"{"a":"Juniper\u005cnBay"}"#,
            r#"{"a":"J\u0026\u0023117;niper Bay"}"#,
        ] {
            assert!(heard(record), "{record}");
        }
        let image = "aFaCe".repeat(60);
        for record in [
            r#"{"type":"juniper","next":"bay"}"#.to_owned(),
            // The names of fields, ids and encoded data are no text.
            r#"{"face":1,"id":"0face000-0000-4000-8000-000000000001","call":"toolu_01face0000000000000000"}"#.into(),
            format!(r#"{{"image":"data:image/png;base64,{image}","signature":"{image}"}}"#),
        ] {
            assert!(!heard(&record), "{record}");
        }
    }

    proptest::proptest! {
        /// The quick look may only skip what the exact comparison cannot find.
        #[test]
        fn the_quick_look_misses_nothing(
            parts in proptest::collection::vec(proptest::sample::select(vec![
                "ju", "n", "iper", "Bay", "juniper", "bay", " ", "-", "\n", "\\", "\\n", "\\\\n", "\\t", "\\u006e", "\\u000a",
                "\\u0026", "nbsp;", "&nbsp;", "&#110;", "&", "&&", "%20", "%6e", "%", "\\x6e", "&#00000000000110;", "\\ud835", "\\udc27", "\\x1b", "\"", "ú", "u\u{301}",
                "\u{ff4e}", "ⓝ", "𝐧", "\u{200b}", "é", "/", "u", "0", "006e", "[", "{", ":", "true ",
            ]), 1..14),
            depth in 0..3,
        ) {
            let list = list("[[terms]]\nwords = [\"Juniper Bay\", \"nbay\", \"utrue\"]");
            let words: Vec<_> = list.rules[0].terms.iter().map(|t| &t.find).collect();
            let mut record = parts.concat();
            for _ in 0..depth {
                record = serde_json::json!({"a": ["x", record], "b": 1}).to_string();
            }
            let mut exact = false;
            let mut hear = |text: &str| exact |= list.rules[0].is_in(&squeezed(text));
            if !json::texts(&record, &mut hear) {
                hear(&record);
            }
            proptest::prop_assert!(!exact || may_have(&record, json::is_json(&record), &words), "{record}");
            let mut plain = false;
            plain |= list.rules[0].is_in(&squeezed(&record));
            proptest::prop_assert!(!plain || may_have(&record, false, &words), "{record}");
        }
    }

    #[test]
    fn whole_words_leave_other_words_alone() {
        let rules = "[[terms]]\nwords = [\"JB\", \"Juniper Bay\"]\nwhole_words = true";
        for text in ["ask JB.", "jb", "(J.B.) said", "the juniper-bay plan", "juni per bay"] {
            assert_eq!(left(rules, &talk("/w", &[text])), Left::Nothing, "{text}");
        }
        for text in ["objbytes", "ajb", "juniper bayou", "a jbx"] {
            assert_eq!(left(rules, &talk("/w", &[text])), Left::All, "{text}");
        }
    }

    #[test]
    fn a_term_can_hide_messages_only_and_differently_by_folder() {
        let rules = "[[terms]]\nwords = [\"juniper\"]\nexcept_folders = [\"/w/shop\"]\n\
                     [[terms]]\nwords = [\"juniper\"]\nhide = \"messages\"\nfolders = [\"/w/shop\"]";
        let said = ["one", "about Juniper", "two"];
        let mut c = talk("/w/shop/api", &said);
        assert_eq!(list(rules).apply(&mut c, &[], &["/s/1".into()]), SOME);
        assert_eq!(c.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(left(rules, &talk("/w/other", &said)), Left::Nothing);
        // One folder outside the exception, or no known folder: the strict rule.
        let mut both = talk("/w/shop", &said);
        both.add_folder("/w/other");
        assert_eq!(left(rules, &both), Left::Nothing);
        assert_eq!(left(rules, &talk("", &said)), Left::Nothing);
        assert_eq!(left(rules, &talk("shop", &said)), Left::Nothing);
    }

    #[test]
    fn titles_folders_and_ids_do_not_carry_a_term_out() {
        let messages = "[[terms]]\nwords = [\"juniper\"]\nhide = \"messages\"";
        let mut c = talk("/w/juniper", &["fine"]);
        c.title = Some("Juniper".into());
        let mut cut = c.clone();
        assert_eq!(list(messages).apply(&mut cut, &[], &["/s/1".into()]), Left::Some { title: false, folder: false });
        assert!(cut.title.is_none() && cut.folders.is_empty());
        assert_eq!(left("[[terms]]\nwords = [\"juniper\"]", &c), Left::Nothing);
        c.id = "juniper-1".into();
        assert_eq!(left(messages, &c), Left::Nothing);
    }

    #[test]
    fn folder_patterns() {
        for (pattern, folder, hidden) in [
            ("/w/juniper-bay", "/w/Juniper Bay/api", true),
            ("/w/juniper", "/w/juniper-bay", false),
            ("/w/juniper*", "/w/juniper-bay/x", true),
            ("juniper*", "/a/b/juniper_bay/c", true),
            ("juniper/api", "/a/juniper/api/v1", true),
            ("juniper/api", "/a/juniper/web/api", false),
            ("/w/**/secret", "/w/a/b/secret", true),
            ("~/plans", "/home/me/plans/q1", true),
            ("juniper", "/a/b", false),
            ("juniper", "relative", true),
            ("juniper", "", true),
        ] {
            let want = if hidden { Left::Nothing } else { Left::All };
            assert_eq!(left(&format!("folders = [\"{pattern}\"]"), &talk(folder, &["x"])), want, "{pattern} {folder}");
        }
    }

    #[test]
    fn symlinks_and_worktrees_lead_to_the_real_folder() {
        let dir = tempfile::tempdir().unwrap();
        let at = |p: &str| dir.path().join(p);
        std::fs::create_dir_all(at("juniper/.git/worktrees/w1")).unwrap();
        std::fs::create_dir_all(at("copies/w1/src")).unwrap();
        std::fs::write(at("copies/w1/.git"), format!("gitdir: {}\n", at("juniper/.git/worktrees/w1").display()))
            .unwrap();
        std::os::unix::fs::symlink(at("juniper"), at("alias")).unwrap();
        for folder in ["alias", "copies/w1/src", "copies/../juniper"] {
            let c = talk(at(folder).to_str().unwrap(), &["x"]);
            assert_eq!(left("folders = [\"juniper\"]", &c), Left::Nothing, "{folder}");
            assert_eq!(left("folders = [\"/none\"]", &c), Left::All, "{folder}");
        }
        // The list may name the symlink as well.
        let rules = format!("folders = [\"{}\"]", at("alias").display());
        assert_eq!(left(&rules, &talk(at("juniper").to_str().unwrap(), &["x"])), Left::Nothing);
    }

    #[test]
    fn titles_and_roots() {
        let mut c = talk("/w", &["the first words are the title"]);
        assert_eq!(left("titles = [\"First* TITLE\"]", &c), Left::Nothing);
        c.title = Some("Pay-roll, 2030".into());
        assert_eq!(left("titles = [\"payroll\"]", &c), Left::Nothing);
        assert_eq!(left("titles = [\"pay*2031\"]", &c), Left::All);
        assert_eq!(
            list("titles = [\"payroll\"]").apply(&mut talk("/w", &["x"]), &["Payroll"], &["/s".into()]),
            Left::Nothing
        );
        let at = |file: &str| list("roots = [\"~/.claude-work\"]").apply(&mut talk("/w", &["x"]), &[], &[file.into()]);
        assert_eq!(at("/home/me/.claude-work/projects/p/1.jsonl"), Left::Nothing);
        assert_eq!(at("/home/me/.claude/projects/p/1.jsonl"), Left::All);
    }

    #[test]
    fn a_list_that_cannot_be_trusted_is_refused() {
        for text in [
            "",
            "folder = [\"x\"]",
            "folders = \"x\"",
            "folders = [\"--\"]",
            "folders = [\"/\"]",
            "folders = [\"a/../b\"]",
            "titles = [\"**\"]",
            "[[terms]]\nwords = []",
            "[[terms]]\nwords = [\"ab\"]",
            "[[terms]]\nwords = [\"a\"]\nwhole_words = true",
            "[[terms]]\nwords = [\"abc\"]\nhide = \"all\"",
            "[[terms]]\nwords = [\"abc\"]\nfolders = []",
            "[[terms]]\nhide = \"messages\"",
            "folders = [\"x\"",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    proptest! {
        #[test]
        fn a_term_is_found_however_it_is_spaced(
            before in "\\PC{0,20}", gaps in proptest::collection::vec("[ \\-_.,/\n]{0,3}", 7), after in "\\PC{0,20}",
        ) {
            let word: String = "juniper".chars().zip(&gaps).map(|(c, g)| format!("{c}{g}")).collect();
            let c = talk("/w", &[&format!("{before}{word}{after}")]);
            prop_assert_eq!(left("[[terms]]\nwords = [\"Juniper\"]", &c), Left::Nothing);
        }
    }
}
