//! File patterns for the config: `*` and `?` stay inside one folder name, `**`
//! crosses folders. Nothing else is special.

pub fn matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    let path: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    walk(&pattern, &path, &|p, t| part(p, t))
}

/// False when nothing below this folder can match, so that it need not be read.
pub fn may_contain(pattern: &str, folder: &str) -> bool {
    let mut pattern = pattern.split('/').filter(|p| !p.is_empty() && *p != ".");
    for name in folder.split('/').filter(|p| !p.is_empty()) {
        match pattern.next() {
            Some("**") => return true,
            Some(p) if part(p, name) => {}
            _ => return false,
        }
    }
    pattern.next().is_some()
}

fn part(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return walk(pattern.as_bytes(), text.as_bytes(), &|a, b| *a == b'?' || a == b);
    }
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    walk(&p, &t, &|a, b| *a == '?' || a == b)
}

/// Matches with backtracking to the last wildcard only, so the time stays
/// proportional to both lengths multiplied, whatever the pattern.
fn walk<T: Wild>(pattern: &[T], text: &[T], same: &dyn Fn(&T, &T) -> bool) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p].wild() {
            back = Some((p, t));
            p += 1;
        } else if p < pattern.len() && same(&pattern[p], &text[t]) {
            p += 1;
            t += 1;
        } else if let Some((bp, bt)) = back {
            back = Some((bp, bt + 1));
            p = bp + 1;
            t = bt + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(Wild::wild)
}

trait Wild {
    fn wild(&self) -> bool;
}

impl Wild for u8 {
    fn wild(&self) -> bool {
        *self == b'*'
    }
}

impl Wild for char {
    fn wild(&self) -> bool {
        *self == '*'
    }
}

impl Wild for &str {
    fn wild(&self) -> bool {
        *self == "**"
    }
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn stars_and_folders() {
        for (pattern, path, want) in [
            ("**/*.jsonl", "a.jsonl", true),
            ("**/*.jsonl", "x/y/a.jsonl", true),
            ("*.jsonl", "x/a.jsonl", false),
            ("*/chats/session-*.json*", "p/chats/session-1.jsonl", true),
            ("a/**/z", "a/z", true),
            ("a/**/z", "a/b/c/z", true),
            ("a/**/z", "a/b/c/y", false),
            ("?.db", "é.db", true),
            ("**", "anything/at/all", true),
            ("", "a", false),
        ] {
            assert_eq!(matches(pattern, path), want, "{pattern} {path}");
        }
    }

    #[test]
    fn folders_that_cannot_match_are_skipped() {
        for (pattern, folder, want) in [
            ("projects/**/*.jsonl", "", true),
            ("projects/**/*.jsonl", "projects/a/b", true),
            ("projects/**/*.jsonl", "cache", false),
            ("*/chats/*.json", "p/chats", true),
            ("*/chats/*.json", "p/chats/deep", false),
        ] {
            assert_eq!(super::may_contain(pattern, folder), want, "{pattern} {folder}");
        }
    }

    #[test]
    fn a_hostile_pattern_stays_fast() {
        assert!(!matches(&"*a".repeat(200), &"a".repeat(5000).replace('a', "ab")));
    }
}
