//! The exclusion list of `threadgrep serve`: conversations and messages that no
//! caller may see.
//!
//! When something cannot be decided, it is left out. Matching ignores case,
//! accents, spacing and punctuation.

use crate::context::Env;
use crate::model::{Conversation, Role};
use crate::policy::resolve;
use crate::{glob, text};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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
    words: Vec<String>,
    #[serde(default)]
    hide: Hide,
    #[serde(default)]
    whole_words: bool,
    folders: Option<Vec<String>>,
    #[serde(default)]
    except_folders: Vec<String>,
}

/// Only letters and digits, in lower case and without accents.
pub fn squeeze(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text::compose(text).chars() {
        if c.is_ascii() {
            if c.is_ascii_alphanumeric() {
                out.push(c.to_ascii_lowercase());
            }
        } else {
            text::normal_char(c, true, &mut |n| {
                if n.is_alphanumeric() {
                    out.push(n);
                }
            });
        }
    }
    out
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
        for c in text::compose(text).chars() {
            let before = low.len();
            low.push_str(&squeeze(c.encode_utf8(&mut [0; 4])));
            let joins = low.len() > before || ('\u{300}'..='\u{36f}').contains(&c);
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

    fn is_in(&self, text: &str, low: &str) -> bool {
        self.terms.iter().any(|t| t.is_in(text, low))
    }
}

pub struct Exclusions {
    folders: Folders,
    titles: Vec<String>,
    roots: Folders,
    rules: Vec<TermRule>,
    hidden_text: bool,
    /// Folders are looked up on disk, and many conversations share one.
    known: Mutex<HashMap<String, Option<Vec<String>>>>,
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
        let text = std::fs::read_to_string(&full).map_err(|e| format!("{path}: {e}"))?;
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
            if section.words.is_empty() {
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
        })
    }

    /// True when tool text, thinking and injected text must be read to decide.
    pub fn needs_hidden_text(&self) -> bool {
        self.hidden_text && self.rules.iter().any(|r| r.hide == Hide::Conversation)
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

    /// Removes what the rules hide. `title` is a title from another record, and
    /// `file` is where the conversation is stored.
    pub fn apply(&self, c: &mut Conversation, title: Option<&str>, file: &Path) -> Left {
        let places: Places =
            if c.folders.is_empty() { None } else { c.folders.iter().map(|f| self.place(f)).collect() };
        if !self.folders.0.is_empty() && places.as_ref().is_none_or(|p| p.iter().any(|p| self.folders.has(p))) {
            return Left::Nothing;
        }
        if !self.roots.0.is_empty() && self.place(&file.to_string_lossy()).is_none_or(|p| self.roots.has(&p)) {
            return Left::Nothing;
        }
        // Without a title, the first message is shown as one.
        let first = |typed: bool| c.messages.iter().find(|m| !m.hidden && (!typed || m.role == Role::User));
        let first = first(true).or_else(|| first(false)).map(|m| text::shorten(&m.text, 1000));
        let titles: Vec<String> =
            c.title.iter().cloned().chain(title.map(str::to_owned)).chain(first).map(|t| squeeze(&t)).collect();
        if titles.iter().any(|t| self.titles.iter().any(|p| glob::matches(p, t))) {
            return Left::Nothing;
        }

        let rules: Vec<&TermRule> = self.rules.iter().filter(|r| r.applies(&places)).collect();
        if rules.is_empty() {
            return Left::All;
        }
        let hit = |hide: Hide, text: &str| {
            let low = squeeze(text);
            rules.iter().any(|r| r.hide == hide && r.is_in(text, &low))
        };
        let names: Vec<&str> = c.title.as_deref().into_iter().chain(title).collect();
        let file = file.to_string_lossy();
        let folders = || c.folders.iter().map(String::as_str).chain([file.as_ref()]);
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
            let low = squeeze(&m.text);
            let mut keep = true;
            for rule in rules.iter().filter(|r| r.is_in(&m.text, &low)) {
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
    use crate::model::Message;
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
        list(rules).apply(&mut c.clone(), None, Path::new("/store/1.jsonl"))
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
        ] {
            assert_eq!(left(rules, &talk("/w", &["fine", text])), Left::Nothing, "{text}");
        }
        assert_eq!(left(rules, &talk("/w", &["juniper", "bay"])), Left::All);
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
        assert_eq!(list(rules).apply(&mut c, None, Path::new("/s/1")), SOME);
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
        assert_eq!(list(messages).apply(&mut cut, None, Path::new("/s/1")), Left::Some { title: false, folder: false });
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
            list("titles = [\"payroll\"]").apply(&mut talk("/w", &["x"]), Some("Payroll"), Path::new("/s")),
            Left::Nothing
        );
        let at =
            |file: &str| list("roots = [\"~/.claude-work\"]").apply(&mut talk("/w", &["x"]), None, Path::new(file));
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
