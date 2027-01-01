//! Link and resume templates: plain text with `{name}` placeholders.

use crate::model::Resume;
use std::collections::BTreeMap;

pub const NAMES: [&str; 7] = ["id", "source", "folder", "title", "root", "environment", "session"];

pub type Vars<'a> = BTreeMap<&'a str, String>;

/// Fills in a template. `None` when a value that it needs is not known.
fn fill(template: &str, vars: &Vars, change: impl Fn(&str) -> String) -> Option<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let end = start + rest[start..].find('}')?;
        out.push_str(&rest[..start]);
        out.push_str(&change(vars.get(&rest[start + 1..end])?));
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

pub fn check(template: &str) -> Result<(), String> {
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}') else { return Err("a { has no }".into()) };
        let name = &rest[start + 1..start + end];
        if !NAMES.contains(&name) {
            return Err(format!("{{{name}}} is not a known value. Known: {{{}}}", NAMES.join("}, {")));
        }
        rest = &rest[start + end + 1..];
    }
    Ok(())
}

/// Splits a command into words. Quotes keep spaces. Values are filled in after
/// the split, so a value can never become a second word or a new command.
pub fn words(template: &str) -> Result<Vec<String>, String> {
    check(template)?;
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in template.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => out.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("a quote is not closed".into());
    }
    out.extend(word);
    if out.iter().all(|w| variable(w).is_some()) {
        return Err("there is no command".into());
    }
    Ok(out)
}

/// `NAME=value` in front of a command.
fn variable(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then_some((name, value))
}

/// Whether this template can give this link, with a value that stays inside its part
/// of the address.
pub fn fits(template: &str, link: &str) -> bool {
    let mut form = String::from("^");
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        let Some((_, after)) = after.split_once('}') else { return false };
        form += &regex::escape(before);
        form += "[A-Za-z0-9._~:@%-]*";
        rest = after;
    }
    form += &regex::escape(rest);
    form += "$";
    regex::Regex::new(&form).is_ok_and(|form| form.is_match(link))
}

pub fn link(template: &str, vars: &Vars) -> Option<String> {
    fill(template, vars, |value| {
        let mut out = String::new();
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~:@".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    })
}

pub fn resume(template: &str, vars: &Vars) -> Option<Resume> {
    let mut out = Resume { folder: vars.get("folder").cloned(), ..Resume::default() };
    for word in words(template).ok()? {
        let filled = |text: &str| fill(text, vars, str::to_owned);
        match variable(&word).filter(|_| out.argv.is_empty()) {
            Some((name, value)) => {
                out.env.insert(name.to_owned(), filled(value)?);
            }
            None => {
                let whole = filled(&word)?;
                // A conversation does not choose an option of its tool.
                if word.starts_with('{') && whole.starts_with('-') {
                    return None;
                }
                out.argv.push(whole);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_never_become_new_words_or_link_parts() {
        let vars: Vars = [("id", "a b; rm -rf /?x#y".to_owned()), ("folder", "/w".to_owned())].into();
        let got = resume("X={id} tool --go '{id} z'", &vars).unwrap();
        assert_eq!(got.argv, ["tool", "--go", "a b; rm -rf /?x#y z"]);
        assert_eq!(got.env["X"], "a b; rm -rf /?x#y");
        assert_eq!(got.folder.as_deref(), Some("/w"));
        assert_eq!(link("app://t/{id}", &vars).unwrap(), "app://t/a%20b%3B%20rm%20-rf%20%2F%3Fx%23y");
        assert_eq!(link("app://{environment}/{id}", &vars), None);
    }

    #[test]
    fn a_value_does_not_begin_an_option() {
        let vars: Vars = [("id", "--yes".to_owned()), ("folder", String::new())].into();
        for template in ["tool {id}", "tool '{id} z'", "tool {folder}{id}", "{id}"] {
            assert_eq!(resume(template, &vars), None, "{template}");
        }
        assert_eq!(
            resume("X={id} tool --go={id} -{id} n{id}", &vars).unwrap().argv[1..],
            ["--go=--yes", "---yes", "n--yes"]
        );
    }

    #[test]
    fn mistakes_are_named() {
        assert!(check("{idd}").unwrap_err().contains("{idd}"));
        assert!(check("{id").is_err());
        assert!(words("tool 'x").is_err());
        assert!(words("A=b").is_err());
        assert!(words("").is_err());
    }
}
