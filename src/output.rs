//! Prints results for people and as JSON. Everything that came from a
//! conversation or from another computer is cleaned before it is printed.

use crate::config::{Color, Format, Settings};
use crate::context::Warning;
use crate::engine::Inventory;
use crate::model::{Resume, Role};
use crate::protocol::{Code, Coverage, Found, ShowAnswer};
use crate::text::{clean, clean_line, shell_quote};
use crate::time;
use serde::Serialize;
use std::fmt::Write;
use std::io::IsTerminal;

pub const JSON_VERSION: u32 = 1;

/// A conversation and the computer it is on.
#[derive(Clone, Debug, Serialize)]
pub struct Placed {
    pub host: String,
    #[serde(skip)]
    pub remote: bool,
    #[serde(flatten)]
    pub found: Found,
}

#[derive(Clone, Debug, Serialize)]
pub struct HostReport {
    pub host: String,
    /// True when the host answered. Read `coverage` for how complete it is.
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
    /// Only when the computer was not searched. Else they are in `coverage`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Warning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Coverage>,
}

#[derive(Serialize)]
pub struct Results {
    pub version: u32,
    pub queries: Vec<String>,
    pub conversations: Vec<Placed>,
    pub hosts: Vec<HostReport>,
}

struct Paint(bool);

impl Paint {
    fn new(settings: &Settings) -> Self {
        Self(match settings.output.color {
            Color::Always => true,
            Color::Never => false,
            Color::Auto => {
                std::io::stdout().is_terminal()
                    && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
                    && std::env::var_os("TERM").is_none_or(|t| t != "dumb")
            }
        })
    }

    fn with(&self, code: &str, text: &str) -> String {
        if self.0 { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_owned() }
    }

    fn bold(&self, text: &str) -> String {
        self.with("1", text)
    }

    fn dim(&self, text: &str) -> String {
        self.with("2", text)
    }

    fn warn(&self, text: &str) -> String {
        self.with("33", text)
    }
}

fn who(role: Role) -> &'static str {
    match role {
        Role::User => "you",
        Role::Assistant => "agent",
        Role::System => "system",
        Role::Tool => "tool",
    }
}

fn when(iso: Option<&str>) -> String {
    match iso.and_then(time::parse) {
        Some(ms) => format!("{} UTC", time::minute(ms)),
        None => "no date".into(),
    }
}

/// `[title](link)`, or the title alone when there is no link.
fn title(title: &str, link: Option<&str>, paint: &Paint) -> String {
    let title = clean_line(title);
    match link {
        Some(link) => {
            let mut safe = String::new();
            for c in title.chars() {
                if matches!(c, '[' | ']' | '\\') {
                    safe.push('\\');
                }
                safe.push(c);
            }
            let link: String = clean(link).chars().filter(|c| !c.is_whitespace() && !matches!(c, '(' | ')')).collect();
            format!("[{}]({link})", paint.bold(&safe))
        }
        None => paint.bold(&title),
    }
}

/// How to continue a conversation on `host`. A tool does not find a compressed file.
fn continued(resume: &Resume, unpack: Option<&str>, on: &str) -> String {
    let Some(file) = unpack else { return format!("continue{on}: {}", command(resume)) };
    if matches!(file, ".gz" | ".zst") {
        return format!("continue{on}, unpack its {file} file first: {}", command(resume));
    }
    let tool = if file.ends_with(".gz") { "gzip -dk --" } else { "zstd -d --long=27 --" };
    format!("continue{on}, unpack it first: {tool} {} && {}", argument(file), command(resume))
}

/// One word of a command. Its spaces stay, because a path can have two in a row.
fn argument(word: &str) -> String {
    shell_quote(&clean(word).replace(['\n', '\t'], " "))
}

/// The command as one line for a POSIX shell.
pub fn command(resume: &Resume) -> String {
    let mut out = String::new();
    if let Some(folder) = &resume.folder {
        let _ = write!(out, "cd {} && ", argument(folder));
    }
    for (name, value) in &resume.env {
        // A name from another computer is not trusted to be only a name.
        let may_start = |c: char| c.is_ascii_alphabetic() || c == '_';
        if name.starts_with(may_start) && name.chars().all(|c| may_start(c) || c.is_ascii_digit()) {
            let _ = write!(out, "{name}={} ", argument(value));
        }
    }
    out + &resume.argv.iter().map(|a| argument(a)).collect::<Vec<_>>().join(" ")
}

pub fn results(r: &Results, settings: &Settings, config: Option<&str>) -> String {
    if settings.output.format == Format::Json {
        return serde_json::to_string_pretty(r).unwrap_or_default() + "\n";
    }
    let paint = Paint::new(settings);
    let mut out = String::new();
    // Consecutive spaces can be part of a file name or reference.
    let mut read = String::from("read: threadgrep show");
    if let Some(path) = config {
        let _ = write!(read, " --config {}", argument(path));
    }
    if settings.search.hidden {
        read.push_str(" --include-hidden");
    }
    for Placed { host, remote, found } in &r.conversations {
        let mut marks = String::new();
        if found.archived {
            marks.push_str("  (archived)");
        }
        if found.subagent {
            marks.push_str("  (subagent)");
        }
        let _ =
            writeln!(out, "{:.2}  {host}  {}{marks}", found.score, title(&found.title, found.link.as_deref(), &paint));
        let folder = found.folder.as_deref().map(|f| format!("  {}", clean_line(f))).unwrap_or_default();
        let _ = writeln!(out, "      {}", paint.dim(&format!("{}{folder}", clean_line(&found.reference))));
        for h in &found.hits {
            let _ = writeln!(out, "      {}  {}: {}", when(h.time.as_deref()), who(h.role), clean_line(&h.text));
        }
        if found.more > 0 {
            let _ = writeln!(out, "      +{} more matching messages", found.more);
        }
        if let Some(resume) = &found.resume {
            let on = if *remote { format!(" on {host}") } else { String::new() };
            let _ = writeln!(out, "      {}", paint.dim(&continued(resume, found.unpack.as_deref(), &on)));
        }
        if let Some(h) = found.hits.first() {
            let on = if *remote { format!("--host {} ", shell_quote(host)) } else { String::new() };
            let line = format!("{read} {on}{}", argument(&h.reference));
            let _ = writeln!(out, "      {}", paint.dim(&line));
        }
    }
    if r.conversations.is_empty() && r.hosts.iter().any(|h| h.ok) {
        out.push_str("No match on the computers searched. Try fewer filters or different words.\n");
    }
    out.push('\n');
    out.push_str(&coverage(&r.hosts, &paint));
    for h in &r.hosts {
        if h.code == Some(Code::NothingToSearch) {
            let place = if h.host == settings.name { "here".to_owned() } else { format!("on {}", h.host) };
            let _ = writeln!(out, "Run `threadgrep sources` {place} to check the data folders.");
        }
    }
    out
}

fn coverage(hosts: &[HostReport], paint: &Paint) -> String {
    let mut out = String::new();
    let searched: Vec<String> = hosts
        .iter()
        .filter_map(|h| {
            let c = h.coverage.as_ref()?;
            Some(if c.totals_withheld {
                format!("{} (it does not tell how much)", h.host)
            } else {
                format!("{} ({} conversations, {} messages)", h.host, c.conversations, c.messages)
            })
        })
        .collect();
    let list = if searched.is_empty() { "nothing".into() } else { searched.join(", ") };
    let _ = writeln!(out, "SEARCHED: {list}");
    let mut loud = |line: String| {
        let _ = writeln!(out, "{}", paint.warn(&line));
    };
    for h in hosts {
        if let Some(reason) = &h.reason {
            loud(format!("NOT SEARCHED: {}: {}", h.host, clean_line(reason)));
        }
        for w in &h.warnings {
            loud(warning(&h.host, w));
        }
        let Some(c) = &h.coverage else { continue };
        if c.incomplete {
            loud(format!("INCOMPLETE: {}: the time limit ended the search early", h.host));
        }
        if c.unknown_folder + c.outside_folder > 0 {
            loud(format!(
                "LEFT OUT: {}: its folder rule excludes {} conversations in other folders and {} without a known folder",
                h.host, c.outside_folder, c.unknown_folder
            ));
        }
        if c.excluded > 0 {
            loud(format!("LEFT OUT: {}: its rules exclude {} conversations, wholly or in part", h.host, c.excluded));
        }
        for w in &c.warnings {
            loud(warning(&h.host, w));
        }
    }
    out
}

fn warning(host: &str, w: &crate::context::Warning) -> String {
    let example = w.example.as_deref().map(|e| format!(" ({})", clean_line(e))).unwrap_or_default();
    let count = if w.count > 1 { format!("{} times: ", w.count) } else { String::new() };
    format!("WARNING: {host}: {}: {count}{}{example}", clean_line(&w.source), clean_line(&w.message))
}

pub fn shown(host: &str, remote: bool, s: &ShowAnswer, settings: &Settings) -> String {
    if settings.output.format == Format::Json {
        #[derive(Serialize)]
        struct Out<'a> {
            version: u32,
            host: &'a str,
            #[serde(flatten)]
            shown: &'a ShowAnswer,
        }
        return serde_json::to_string_pretty(&Out { version: JSON_VERSION, host, shown: s }).unwrap_or_default() + "\n";
    }
    let paint = Paint::new(settings);
    let mut out = format!("{host}  {}\n", title(&s.title, s.link.as_deref(), &paint));
    let folder = s.folder.as_deref().map(|f| format!("  {}", clean_line(f))).unwrap_or_default();
    let _ = writeln!(out, "{}", paint.dim(&format!("{}{folder}", clean_line(&s.reference))));
    if let Some(resume) = &s.resume {
        let on = if remote { format!(" on {host}") } else { String::new() };
        let _ = writeln!(out, "{}", paint.dim(&continued(resume, s.unpack.as_deref(), &on)));
    }
    if s.earlier > 0 {
        let _ = writeln!(out, "\n… {} earlier messages", s.earlier);
    }
    for m in &s.messages {
        let mark = if m.target { "> " } else { "  " };
        let head = format!("{mark}{}  {}  @{}", when(m.time.as_deref()), who(m.role), clean_line(&m.message));
        let _ = writeln!(out, "\n{}", if m.target { paint.bold(&head) } else { paint.dim(&head) });
        let _ = writeln!(out, "{}", clean(&m.text).trim_end());
    }
    if s.later > 0 {
        let _ = writeln!(out, "\n… {} later messages", s.later);
    }
    for w in &s.warnings {
        let _ = writeln!(out, "{}", paint.warn(&warning(host, w)));
    }
    out
}

#[derive(Serialize)]
pub struct Survey {
    pub version: u32,
    pub sources: Vec<Inventory>,
    /// Data that is here and cannot be read, with the reason.
    pub unreadable: Vec<(String, String, String)>,
    pub warnings: Vec<crate::context::Warning>,
    pub hosts: Vec<String>,
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / f64::from(1 << 30)),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / f64::from(1 << 20)),
        b => format!("{} KB", b.div_ceil(1024)),
    }
}

pub fn survey(s: &Survey, settings: &Settings) -> String {
    if settings.output.format == Format::Json {
        return serde_json::to_string_pretty(s).unwrap_or_default() + "\n";
    }
    let paint = Paint::new(settings);
    let mut out = String::new();
    let (found, absent): (Vec<_>, Vec<_>) = s.sources.iter().partition(|i| i.files > 0 || !i.enabled);
    for i in &found {
        let state = if i.enabled {
            format!(
                "{} conversations, {} messages in {} files ({})",
                i.conversations,
                i.messages,
                i.files,
                size(i.bytes)
            )
        } else {
            "switched off in the config".into()
        };
        let _ = writeln!(out, "{}  {}: {state}", paint.bold(&i.source), clean_line(&i.name));
        for root in &i.roots {
            let _ = writeln!(out, "      {}", paint.dim(&clean_line(root)));
        }
    }
    if let Some(first) = absent.first() {
        let names: Vec<_> = absent.iter().map(|i| i.source.as_str()).collect();
        let _ = writeln!(out, "\nNo data found for: {}", names.join(", "));
        let example = first.source.as_str();
        let section = if settings.custom.contains_key(example) { "custom" } else { "sources" };
        let _ = writeln!(
            out,
            "Run `threadgrep config check` to find the config file. Set roots under the tool name, for example:\n    \
             [{section}.{example}]\n    roots = [\"~/path/to/folder\"]\n\
             A search over ssh does not see the variables of your shell, such as T3CODE_HOME."
        );
    }
    for (name, path, why) in &s.unreadable {
        let _ = writeln!(out, "{}", paint.warn(&format!("CANNOT READ: {name}: {} {why}", clean_line(path))));
    }
    for w in &s.warnings {
        let _ = writeln!(out, "{}", paint.warn(&warning(&settings.name, w)));
    }
    if !s.hosts.is_empty() {
        let _ = writeln!(out, "\nOther computers in the config: {}", s.hosts.join(", "));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_from_elsewhere_stays_one_command() {
        let resume = Resume {
            folder: Some("/w/$(touch x)\n; reboot".into()),
            env: [
                ("A".into(), "b c".into()),
                ("X;reboot;".into(), "1".into()),
                ("".into(), "2".into()),
                ("1BAD".into(), "3".into()),
            ]
            .into(),
            argv: vec!["claude".into(), "--resume".into(), "`x`\u{1b}[2J".into()],
        };
        assert_eq!(command(&resume), "cd '/w/$(touch x) ; reboot' && A='b c' claude --resume '`x`'");
    }

    #[test]
    fn a_title_cannot_break_out_of_its_link() {
        let paint = Paint(false);
        assert_eq!(title("a](http://x) \u{1b}[31mb", Some("t://1) [c](d"), &paint), "[a\\](http://x) b](t://1[c]d)");
    }
}
