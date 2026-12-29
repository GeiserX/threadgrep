//! What the caller of `threadgrep serve` may see.
//!
//! The rules are fixed when the program starts, from its own flags and config.
//! From a request, only more rules of the exclusion list can come here.

use crate::config::Serve;
use crate::context::{Env, Lost};
use crate::exclude::Exclusions;
use crate::logins::Logins;
use crate::model::Conversation;
use crate::sources::Link;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Default)]
pub struct Policy {
    /// Resolved folders. Empty means any folder.
    under: Vec<PathBuf>,
    /// Empty means any source.
    sources: Vec<String>,
    no_archive: bool,
    no_hidden: bool,
    exclusions: Option<Arc<Exclusions>>,
    /// Hide each conversation about which something is not known.
    pub strict: bool,
    pub no_subagents: bool,
    /// Hide a conversation for the folder, the origin or the login of a subagent.
    pub hide_parents: bool,
    /// Tell how much was searched and left out.
    pub totals: bool,
    pub logins: Option<Logins>,
    is_restricted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Archived,
    /// The conversation does not say in which folder it ran.
    UnknownFolder,
    Outside,
    /// What decides about it could not be read.
    Unsure,
}

impl Policy {
    pub fn new(serve: &Serve, env: &Env) -> Result<Self, String> {
        Self::with(serve, None, env)
    }

    /// `more` has the rules that came with a request. They can only hide more.
    pub fn with(serve: &Serve, more: Option<&str>, env: &Env) -> Result<Self, String> {
        let under = serve
            .only_under
            .iter()
            .map(|p| {
                // A rule about a folder that is not there would be a guess.
                let full = env.expand(p);
                let real = full.canonicalize().map_err(|e| format!("only-under {p}: {e}"))?;
                if real.is_dir() { Ok(real) } else { Err(format!("only-under {p}: not a folder")) }
            })
            .collect::<Result<_, _>>()?;
        let list = Some(serve.exclude_file.as_str()).filter(|f| !f.is_empty());
        let exclusions = (list.is_some() || more.is_some()).then(|| Exclusions::load(list, more, env));
        Ok(Self {
            under,
            sources: serve.sources.clone(),
            no_archive: !serve.archive,
            no_hidden: !serve.hidden,
            exclusions: exclusions.transpose()?.map(Arc::new),
            strict: serve.strict,
            no_subagents: !serve.subagents,
            hide_parents: serve.hide_parents,
            totals: serve.totals,
            logins: Logins::load(serve, env)?,
            is_restricted: serve.is_restricted() || more.is_some(),
        })
    }

    pub fn is_restricted(&self) -> bool {
        self.is_restricted
    }

    /// What the caller learns about a compressed file. With restrictions it is only the
    /// ending, because the folder can be one that a rule hides.
    pub fn unpack(&self, file: String) -> String {
        if !self.is_restricted {
            return file;
        }
        if file.ends_with(".gz") { ".gz" } else { ".zst" }.to_owned()
    }

    /// True when a conversation can be hidden for what another one says.
    pub fn is_guarded(&self) -> bool {
        self.exclusions.is_some() || self.strict || self.logins.is_some() || self.hide_parents
    }

    /// Whether a subagent is hidden together with the conversation that started it. If not, its
    /// answer must not tell which one that was.
    pub fn may_tell_parent(&self) -> bool {
        !self.is_restricted || self.is_guarded()
    }

    /// True when the record of another tool decides what the caller may see, although nothing
    /// is checked once more at the end.
    pub fn needs_late_look(&self) -> bool {
        !self.is_guarded() && (self.no_archive || self.no_hidden || self.no_subagents || !self.under.is_empty())
    }

    /// False for a subagent or a run without a person, when these are forbidden.
    /// Without a link, nobody knows whether a person used the other program.
    pub fn admits(&self, c: &Conversation, link: Option<&Link>) -> bool {
        !(self.no_subagents && (c.subagent || link.map_or(c.driven, |l| l.subagent)))
    }

    /// True when a damaged record of another tool can hide a conversation, although no list
    /// looks for it. A folder rule needs no such record.
    pub fn needs_links(&self) -> bool {
        !self.is_guarded() && (self.no_archive || self.no_hidden || self.no_subagents)
    }

    /// False when what decides about this conversation in the record of another tool is damaged.
    pub fn knows(&self, key: &str, lost: &Lost) -> bool {
        let source = key.split_once(':').map_or(key, |(source, _)| source);
        !(self.needs_links() && (lost.names.contains(key) || lost.sources.contains(source)))
    }

    pub fn exclusions(&self) -> Option<&Arc<Exclusions>> {
        self.exclusions.as_ref()
    }

    pub fn source(&self, id: &str) -> bool {
        self.sources.is_empty() || self.sources.iter().any(|s| s == id)
    }

    pub fn archive(&self) -> bool {
        !self.no_archive
    }

    pub fn hidden(&self, asked: bool) -> bool {
        asked && !self.no_hidden
    }

    /// True when the copies of a conversation can differ in what a rule asks for.
    pub fn judges_copies(&self) -> bool {
        !self.under.is_empty() || self.no_subagents
    }

    /// True when this copy would be hidden if it was the only one. That it is archived does
    /// not count.
    pub fn bars(&self, copy: &Conversation, link: Option<&Link>) -> bool {
        self.check_folders(copy).is_err() || self.is_doubtful(copy, link)
    }

    /// The same without its folders.
    pub fn is_doubtful(&self, copy: &Conversation, link: Option<&Link>) -> bool {
        self.judges_copies() && copy.is_unsure || !self.admits(copy, link)
    }

    /// Every folder that the conversation recorded must be allowed.
    pub fn check(&self, conversation: &Conversation) -> Result<(), Refusal> {
        if self.no_archive && conversation.archived {
            return Err(Refusal::Archived);
        }
        self.check_folders(conversation)?;
        let is_asked = self.no_archive || self.no_subagents || !self.under.is_empty();
        if is_asked && conversation.is_unsure { Err(Refusal::Unsure) } else { Ok(()) }
    }

    pub fn check_folders(&self, conversation: &Conversation) -> Result<(), Refusal> {
        if self.under.is_empty() {
            return Ok(());
        }
        if conversation.sure_folders().is_empty() {
            return Err(Refusal::UnknownFolder);
        }
        for folder in &conversation.folders {
            let real = resolve(Path::new(folder)).ok_or(Refusal::UnknownFolder)?;
            if !self.under.iter().any(|u| real.starts_with(u)) {
                return Err(Refusal::Outside);
            }
        }
        Ok(())
    }
}

/// The real place of a recorded folder, with symlinks and `..` followed in the
/// order in which the system would. The folder may be gone by now: the part
/// that is missing is then taken as written. A relative path has no known place.
pub fn resolve(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut at = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                at.pop();
            }
            Component::Normal(name) => {
                at.push(name);
                match at.canonicalize() {
                    Ok(real) => at = real,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound && !at.is_symlink() => {}
                    // A broken link, a loop or a folder we may not enter: the
                    // place cannot be known.
                    Err(_) => return None,
                }
            }
            Component::Prefix(_) => return None,
        }
    }
    Some(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn talk(folders: &[&Path]) -> Conversation {
        let mut c = Conversation::new("claude", "1");
        folders.iter().for_each(|f| c.add_folder(f.to_str().unwrap()));
        c
    }

    #[test]
    fn what_is_not_sure_breaks_each_rule_that_asks_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let sure = talk(&[&base]);
        let unsure = Conversation { is_unsure: true, ..sure.clone() };
        let rules = [
            (Serve { archive: false, ..Serve::default() }, Err(Refusal::Unsure)),
            (Serve { subagents: false, ..Serve::default() }, Err(Refusal::Unsure)),
            (Serve { only_under: vec![base.display().to_string()], ..Serve::default() }, Err(Refusal::Unsure)),
            (Serve { hidden: false, ..Serve::default() }, Ok(())),
            (Serve::default(), Ok(())),
        ];
        for (serve, answer) in rules {
            let policy = Policy::new(&serve, &Env::default()).unwrap();
            assert_eq!((policy.check(&sure), policy.check(&unsure)), (Ok(()), answer), "{serve:?}");
        }
    }

    #[test]
    fn only_folders_that_are_really_below_pass() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (open, secret) = (base.join("open"), base.join("secret"));
        std::fs::create_dir_all(open.join("a")).unwrap();
        std::fs::create_dir_all(secret.join("deep")).unwrap();
        symlink(&secret, open.join("out")).unwrap();
        symlink(open.join("a"), base.join("in")).unwrap();
        symlink("nowhere", open.join("broken")).unwrap();
        symlink("loop", open.join("loop")).unwrap();
        let serve = Serve { only_under: vec![open.display().to_string()], ..Serve::default() };
        let policy = Policy::new(&serve, &Env::default()).unwrap();
        let check = |p: PathBuf| policy.check(&talk(&[&p]));
        for good in [
            open.clone(),
            open.join("a"),
            open.join("gone/long/ago"),
            base.join("in"),
            open.join("a/../a/./"),
            base.join("in/../a"),
        ] {
            assert_eq!(check(good.clone()), Ok(()), "{}", good.display());
        }
        for outside in [
            base.clone(),
            secret.clone(),
            base.join("open-too"),
            open.join("../secret"),
            open.join("out"),
            open.join("out/deep"),
            // `..` after a link leads to the parent of its target.
            open.join("out/../open-looking"),
            open.join("gone/../../secret"),
            PathBuf::from("/"),
        ] {
            assert_eq!(check(outside.clone()), Err(Refusal::Outside), "{}", outside.display());
        }
        for unknown in ["", "open", "~/open", "./open"] {
            assert_eq!(check(unknown.into()), Err(Refusal::UnknownFolder), "{unknown}");
        }
        assert_eq!(check(open.join("broken")), Err(Refusal::UnknownFolder));
        assert_eq!(check(open.join("loop/x")), Err(Refusal::UnknownFolder));
        assert_eq!(policy.check(&talk(&[&open, &secret])), Err(Refusal::Outside));
        assert_eq!(policy.check(&talk(&[])), Err(Refusal::UnknownFolder));
    }

    #[test]
    fn a_rule_about_a_missing_folder_is_refused() {
        let serve = Serve { only_under: vec!["/no/such/folder".into()], ..Serve::default() };
        assert!(Policy::new(&serve, &Env::default()).is_err());
    }
}
