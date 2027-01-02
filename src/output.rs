//! Prints results for people and as JSON. Everything that came from a
//! conversation or from another computer is cleaned before it is printed.

use crate::config::{Archived, Color, Format, Group, RoleFilter, Settings};
use crate::context::Warning;
use crate::engine::Inventory;
use crate::model::{Resume, Role};
use crate::protocol::{Code, Coverage, Found, ShowAnswer};
use crate::text::{clean, clean_line, is_steering, shell_quote};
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

/// Present in `--json` search output only when ordered by `date` or `oldest`.
#[derive(Clone, Debug, Serialize)]
pub struct SortedPool {
    pub by: crate::config::Sort,
    pub pool: usize,
    pub full: bool,
}

#[derive(Serialize)]
pub struct Results {
    pub version: u32,
    pub queries: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sorted: Option<SortedPool>,
    pub conversations: Vec<Placed>,
    pub hosts: Vec<HostReport>,
}

/// JSON that a program reads and a terminal can show. What could drive a terminal is only inside
/// of texts there, where an escape means the same.
pub fn json(value: &impl Serialize) -> String {
    let mut out = String::new();
    for c in serde_json::to_string_pretty(value).unwrap_or_default().chars() {
        if c != '\n' && is_steering(c) {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out + "\n"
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

    fn hit(&self, text: &str) -> String {
        self.with("1;33", text)
    }
}

/// Collects normalized query terms for highlighting excerpts.
fn highlight_terms(queries: &[String], settings: &Settings) -> Vec<String> {
    let mut terms = Vec::new();
    for q in queries {
        for t in crate::text::terms(q, &settings.language, settings.scoring.fold_accents) {
            if !t.is_empty() && !terms.contains(&t) {
                terms.push(t);
            }
        }
    }
    // Longest first so longer terms take precedence when spans overlap.
    terms.sort_by_key(|t| std::cmp::Reverse(t.len()));
    terms
}

/// Highlights occurrences of `terms` inside `text` when colour is enabled.
fn highlight(text: &str, terms: &[String], whole_below: usize, fold: bool, paint: &Paint) -> String {
    if !paint.0 || terms.is_empty() || text.is_empty() {
        return text.to_owned();
    }
    // Map each char in `text` to its normalized form and original byte range.
    let mut norm = String::with_capacity(text.len());
    let mut byte_map: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    for (byte_idx, ch) in text.char_indices() {
        let end = byte_idx + ch.len_utf8();
        let piece = crate::text::normalize(&ch.to_string(), fold);
        if piece.is_empty() {
            for entry in byte_map.iter_mut().rev() {
                if entry.1 == byte_idx {
                    entry.1 = end;
                } else {
                    break;
                }
            }
        }
        for _ in 0..piece.len() {
            byte_map.push((byte_idx, end));
        }
        norm.push_str(&piece);
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        if term.is_empty() {
            continue;
        }
        let whole = term.chars().count() < whole_below;
        let mut from = 0;
        while let Some(pos) = norm[from..].find(term.as_str()) {
            let start = from + pos;
            let end = start + term.len();
            if whole {
                let left_ok = !norm[..start].chars().next_back().is_some_and(is_word);
                let right_ok = !norm[end..].chars().next().is_some_and(is_word);
                if !left_ok || !right_ok {
                    from = start + norm[start..].chars().next().map_or(1, char::len_utf8);
                    continue;
                }
            }
            from = end;
            if let (Some(&(orig_start, _)), Some(&(_, orig_end))) = (byte_map.get(start), byte_map.get(end - 1)) {
                spans.push((orig_start, orig_end));
            }
        }
    }
    if spans.is_empty() {
        return text.to_owned();
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    let mut out = String::with_capacity(text.len() + merged.len() * 12);
    let mut cur = 0;
    for (s, e) in merged {
        out.push_str(&text[cur..s]);
        out.push_str(&paint.hit(&text[s..e]));
        cur = e;
    }
    out.push_str(&text[cur..]);
    out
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
fn continued(resume: &Resume, unpack: Option<&str>, on: &str) -> Option<String> {
    let cmd = command(resume)?;
    let Some(file) = unpack else { return Some(format!("continue{on}: {cmd}")) };
    if matches!(file, ".gz" | ".zst") {
        return Some(format!("continue{on}, unpack its {file} file first: {cmd}"));
    }
    let tool = if file.ends_with(".gz") { "gzip -dk --" } else { "zstd -d --long=27 --" };
    Some(format!("continue{on}, unpack it first: {tool} {} && {cmd}", argument(file)?))
}

fn can_print(c: char) -> bool {
    !matches!(c, '\n' | '\t') && !clean(c.encode_utf8(&mut [0; 4])).is_empty()
}

/// True when every character can be printed in one line without replacement.
pub fn is_printable(text: &str) -> bool {
    text.chars().all(can_print)
}

/// One word of a command. `None` when a character cannot be shown without changing the word.
fn argument(word: &str) -> Option<String> {
    is_printable(word).then(|| shell_quote(word))
}

/// The name of a conversation, to copy into `show`. Its spaces stay. A character that cannot be
/// printed or that ends the line becomes one that says so, because without it the name could be
/// that of another conversation.
pub fn reference(name: &str) -> String {
    name.chars().map(|c| if can_print(c) { c } else { char::REPLACEMENT_CHARACTER }).collect()
}

/// The command as one line for a POSIX shell. `None` when a word would need replacement.
pub fn command(resume: &Resume) -> Option<String> {
    let mut out = String::new();
    if let Some(folder) = &resume.folder {
        // `cd -` is the folder before, also after `--`. In zsh, `cd +1` is an older one.
        let here = if folder.starts_with(['-', '+']) { "./" } else { "" };
        let _ = write!(out, "cd {} && ", argument(&format!("{here}{folder}"))?);
    }
    for (name, value) in &resume.env {
        // A name from another computer is not trusted to be only a name.
        let may_start = |c: char| c.is_ascii_alphabetic() || c == '_';
        if name.starts_with(may_start) && name.chars().all(|c| may_start(c) || c.is_ascii_digit()) {
            let _ = write!(out, "{name}={} ", argument(value)?);
        }
    }
    let argv: Vec<String> = resume.argv.iter().map(|a| argument(a)).collect::<Option<_>>()?;
    Some(out + &argv.join(" "))
}

fn group_key(p: &Placed, group: Group) -> String {
    match group {
        Group::None => String::new(),
        Group::Host => p.host.clone(),
        Group::Source => p.found.source.clone(),
        Group::Folder => p.found.folder.as_deref().map(clean_line).unwrap_or_else(|| "(no folder)".into()),
    }
}

fn grouped<'a>(items: &'a [Placed], group: Group) -> Vec<(Option<String>, Vec<&'a Placed>)> {
    if group == Group::None {
        return vec![(None, items.iter().collect())];
    }
    let mut order: Vec<String> = Vec::new();
    let mut buckets: std::collections::HashMap<String, Vec<&'a Placed>> = std::collections::HashMap::new();
    for item in items {
        let key = group_key(item, group);
        if !buckets.contains_key(&key) {
            order.push(key.clone());
        }
        buckets.entry(key).or_default().push(item);
    }
    order.into_iter().map(|k| (Some(k.clone()), buckets.remove(&k).unwrap_or_default())).collect()
}

fn clean_template_literal(text: &str) -> String {
    crate::text::clean(text).replace(['\r', '\n'], " ")
}

/// The mark of what only the second, looser search found.
const WEAK: &str = "  (weak match)";

fn render_template(template: &str, p: &Placed, sort: crate::config::Sort) -> String {
    let f = &p.found;
    let first_hit = f.hits.first();
    let date = crate::engine::hit_date(f, sort).map_or_else(|| "no date".into(), |t| when(Some(t)));
    let snippet = first_hit.map(|h| clean_line(&h.text)).unwrap_or_default();
    let resume = f.resume.as_ref().and_then(command).unwrap_or_default();
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&clean_template_literal(&rest[..open]));
        rest = &rest[open + 1..];
        let Some(close) = rest.find('}') else {
            out.push('{');
            out.push_str(&clean_template_literal(rest));
            return out;
        };
        let key = &rest[..close];
        rest = &rest[close + 1..];
        match key {
            "score" => {
                let _ = write!(out, "{:.2}", f.score);
            }
            "host" => out.push_str(&clean_line(&p.host)),
            "ref" => out.push_str(&reference(&f.reference)),
            "source" => out.push_str(&clean_line(&f.source)),
            "title" => out.push_str(&clean_line(&f.title)),
            "folder" => out.push_str(&f.folder.as_deref().map(clean_line).unwrap_or_default()),
            "date" => out.push_str(&date),
            "hits" => {
                let _ = write!(out, "{}", f.hits.len() as u64 + f.more);
            }
            "link" => out.push_str(&f.link.as_deref().map(clean_line).unwrap_or_default()),
            "resume" => out.push_str(&resume),
            "snippet" => out.push_str(&snippet),
            "weak" => out.push_str(if f.weak { WEAK.trim_start() } else { "" }),
            _ => {}
        }
    }
    out.push_str(&clean_template_literal(rest));
    out
}

fn no_match_message(hosts: &[HostReport], s: &crate::config::Search) -> String {
    // Never add diagnostics when any host withholds totals under serve rules.
    let guarded = hosts.iter().any(|h| h.coverage.as_ref().is_some_and(|c| c.totals_withheld));
    if guarded {
        return "No match on the computers searched. Try fewer filters or different words.\n".into();
    }
    let mut active = Vec::new();
    let mut hints = Vec::new();

    if !s.folders.is_empty() {
        active.push(format!("folder {}", clean_line(&s.folders.join(", "))));
        hints.push("check or drop `--folder` to search other folders");
    }
    if !s.exclude_folders.is_empty() {
        active.push(format!("excluding folder {}", clean_line(&s.exclude_folders.join(", "))));
        hints.push("drop `--exclude-folder` to include excluded folders");
    }
    if !s.exclude_conversations.is_empty() {
        let n = s.exclude_conversations.len();
        let noun = if n == 1 { "conversation" } else { "conversations" };
        active.push(format!("excluding {n} {noun}"));
    }
    if !s.only_sources.is_empty() {
        active.push(format!("source {}", clean_line(&s.only_sources.join(", "))));
        hints.push("drop `--source` to search all tools");
    }
    if s.days > 0 {
        active.push(format!("last {} days", s.days));
        hints.push("try a larger `--days` or drop it");
    }
    if !s.since.is_empty() {
        active.push(format!("since {}", clean_line(&s.since)));
        hints.push("widen or drop `--since`");
    }
    if !s.until.is_empty() {
        active.push(format!("until {}", clean_line(&s.until)));
        hints.push("widen or drop `--until`");
    }
    if s.role != RoleFilter::Any {
        let side = if s.role == RoleFilter::User { "user" } else { "assistant" };
        active.push(format!("role {side}"));
        hints.push("drop `--role` to search both sides");
    }
    match s.archived {
        Archived::Only => {
            active.push("archived only".into());
            hints.push("drop `--archived only` to include active conversations");
        }
        Archived::Exclude => {
            active.push("excluding archived".into());
            hints.push("drop `--archived exclude` to include archived conversations");
        }
        Archived::Include => {}
    }
    if !s.hidden {
        hints.push("add `--include-hidden` to search tool output and thinking");
    }
    if !s.subagents {
        hints.push("add `--subagents` to include subagent runs");
    }

    let mut out = if active.is_empty() {
        String::from("No match on the computers searched. Try fewer filters or different words.\n")
    } else {
        format!("No match with active filters: {}.\n", active.join("; "))
    };
    if !hints.is_empty() {
        let _ = writeln!(out, "Try: {}.", hints.join("; "));
    }
    out
}

/// True when `results` prints the coverage footer on stdout.
pub fn has_coverage_footer(settings: &Settings) -> bool {
    settings.output.format != Format::Json
        && settings.output.template.is_empty()
        && (settings.output.columns.is_empty() || settings.output.columns.iter().any(|c| c == "coverage"))
}

/// Note explaining that date sorting ran over a full per-host score pool.
/// Says only that at least one computer returned `pool` matches, never that more exist.
pub fn pool_note(r: &Results) -> Option<String> {
    let s = r.sorted.as_ref()?;
    if !s.full || r.conversations.is_empty() {
        return None;
    }
    let which = if s.by == crate::config::Sort::Oldest { "oldest" } else { "newest" };
    Some(format!("NOTE: {which} of the {} best matches (at least one computer returned {} matches).\n", s.pool, s.pool))
}

pub fn results(r: &Results, settings: &Settings, config: Option<&str>) -> String {
    if settings.output.format == Format::Json {
        return json(r);
    }
    let paint = Paint::new(settings);
    let terms = highlight_terms(&r.queries, settings);
    let mut out = String::new();
    let cols = &settings.output.columns;
    let show = |name: &str| cols.is_empty() || cols.iter().any(|c| c == name);
    // Consecutive spaces can be part of a file name or reference.
    let mut read = String::from("read: threadgrep show");
    if let Some(path) = config {
        let _ = write!(read, " --config {}", shell_quote(path));
    }
    if settings.search.hidden {
        read.push_str(" --include-hidden");
    }
    let groups = grouped(&r.conversations, settings.output.group);
    let mut first_group = true;
    for (heading, items) in groups {
        if let Some(label) = heading {
            if !first_group {
                out.push('\n');
            }
            let _ = writeln!(out, "{}", paint.bold(&format!("=== {label} ===")));
        }
        first_group = false;
        for placed in items {
            let Placed { host, remote, found } = placed;
            if !settings.output.template.is_empty() {
                let _ = writeln!(out, "{}", render_template(&settings.output.template, placed, settings.output.sort));
                continue;
            }
            if settings.output.format == Format::Compact {
                let date = crate::engine::hit_date(found, settings.output.sort);
                let _ = writeln!(
                    out,
                    "{:.2}  {host}  {}  {}  {}{}",
                    found.score,
                    paint.dim(&reference(&found.reference)),
                    when(date),
                    title(&found.title, None, &paint),
                    if found.weak { WEAK } else { "" },
                );
                continue;
            }
            let mut marks = String::new();
            if found.archived {
                marks.push_str("  (archived)");
            }
            if found.subagent {
                marks.push_str("  (subagent)");
            }
            if found.weak {
                marks.push_str(WEAK);
            }
            let mut head_parts = Vec::new();
            if show("score") {
                head_parts.push(format!("{:.2}", found.score));
            }
            if show("host") {
                head_parts.push(host.clone());
            }
            if show("title") {
                head_parts.push(format!("{}{marks}", title(&found.title, found.link.as_deref(), &paint)));
            } else if found.weak && !show("ref") {
                head_parts.push(WEAK.trim().into());
            }
            if !head_parts.is_empty() {
                let _ = writeln!(out, "{}", head_parts.join("  "));
            }
            let mut meta_parts = Vec::new();
            if show("ref") {
                // Nobody may take a guess for a normal result, also without its title.
                let mark = if found.weak && !show("title") { WEAK } else { "" };
                meta_parts.push(format!("{}{mark}", reference(&found.reference)));
            }
            if show("folder")
                && let Some(f) = found.folder.as_deref()
            {
                meta_parts.push(clean_line(f));
            }
            if !meta_parts.is_empty() {
                let _ = writeln!(out, "      {}", paint.dim(&meta_parts.join("  ")));
            }
            if show("hits") {
                for h in found.hits.iter().filter(|h| !h.text.is_empty()) {
                    let excerpt = highlight(
                        &clean_line(&h.text),
                        &terms,
                        settings.scoring.whole_word_below,
                        settings.scoring.fold_accents,
                        &paint,
                    );
                    let by = if h.subagent { " (subagent)" } else { "" };
                    let _ = writeln!(out, "      {}  {}{by}: {excerpt}", when(h.time.as_deref()), who(h.role));
                }
                if found.more > 0 {
                    let _ = writeln!(out, "      +{} more matching messages", found.more);
                }
            }
            if show("resume")
                && let Some(resume) = &found.resume
            {
                let on = if *remote { format!(" on {host}") } else { String::new() };
                if let Some(line) = continued(resume, found.unpack.as_deref(), &on) {
                    let _ = writeln!(out, "      {}", paint.dim(&line));
                }
            }
            // A remote reference already has U+FFFD in place of any unprintable character.
            // A command using the changed name could open a different conversation.
            if show("read")
                && config.is_none_or(is_printable)
                && let Some(h) = found.hits.first()
                && is_printable(&h.reference)
                && !(*remote && h.reference.contains(char::REPLACEMENT_CHARACTER))
            {
                let on = if *remote { format!("--host {} ", shell_quote(host)) } else { String::new() };
                // The looser search also finds the calls of tools, which are hidden without the flag.
                let hidden = if h.role == Role::Tool && !settings.search.hidden { " --include-hidden" } else { "" };
                let line = format!("{read}{hidden} {on}{}", shell_quote(&h.reference));
                let _ = writeln!(out, "      {}", paint.dim(&line));
            }
        }
    }
    if has_coverage_footer(settings) {
        if r.conversations.is_empty() && r.hosts.iter().any(|h| h.ok) {
            out.push_str(&no_match_message(&r.hosts, &settings.search));
        }
        out.push('\n');
        if let Some(note) = pool_note(r) {
            out.push_str(&note);
        }
        out.push_str(&coverage(&r.hosts, &paint));
        for h in &r.hosts {
            if h.code == Some(Code::NothingToSearch) {
                let place = if settings.is_here(&h.host) { "here".to_owned() } else { format!("on {}", h.host) };
                let _ = writeln!(out, "Run `threadgrep sources` {place} to check the data folders.");
            }
        }
    }
    out
}

/// Returns plain-text failure and incomplete-search lines for hosts, to write
/// to stderr when stdout omits the coverage footer (e.g. template or columns).
pub fn host_problems(hosts: &[HostReport]) -> String {
    let mut out = String::new();
    for h in hosts {
        if let Some(reason) = &h.reason {
            let _ = writeln!(out, "NOT SEARCHED: {}: {}", clean_line(&h.host), clean_line(reason));
        }
        for w in &h.warnings {
            let _ = writeln!(out, "{}", warning(&h.host, w));
        }
        if let Some(c) = &h.coverage {
            if c.incomplete {
                let _ = writeln!(out, "INCOMPLETE: {}: {}", clean_line(&h.host), why_incomplete(c));
            }
            for w in &c.warnings {
                let _ = writeln!(out, "{}", warning(&h.host, w));
            }
            for line in weak_problems(&h.host, c) {
                let _ = writeln!(out, "{line}");
            }
        }
    }
    out
}

/// With an exclusion list, a search that has no time left ends with an error.
fn why_incomplete(c: &Coverage) -> &'static str {
    if c.warnings.iter().any(|w| w.message == crate::engine::UNCHECKED) {
        "a database could not be read"
    } else {
        "the time limit ended the search early"
    }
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
            loud(format!("INCOMPLETE: {}: {}", h.host, why_incomplete(c)));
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
        weak_problems(&h.host, c).into_iter().for_each(&mut loud);
    }
    for h in hosts {
        for hint in h.coverage.iter().flat_map(|c| &c.hints) {
            let _ = writeln!(out, "{}", paint.dim(&format!("NOTE: {}: {}", h.host, clean_line(&hint.message))));
        }
    }
    out
}

/// What went wrong only in the second search.
fn weak_problems(host: &str, c: &Coverage) -> Vec<String> {
    let late = format!("INCOMPLETE: {host}: only the second search did not finish, so weak results can be missing");
    let warnings = c.weak.warnings.iter().map(|w| warning(&format!("{host}: in the second search"), w));
    c.weak.incomplete.then_some(late).into_iter().chain(warnings).collect()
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
        return json(&Out { version: JSON_VERSION, host, shown: s });
    }
    let paint = Paint::new(settings);
    let mut out = format!("{host}  {}\n", title(&s.title, s.link.as_deref(), &paint));
    let folder = s.folder.as_deref().map(|f| format!("  {}", clean_line(f))).unwrap_or_default();
    let _ = writeln!(out, "{}", paint.dim(&format!("{}{folder}", reference(&s.reference))));
    if let Some(resume) = &s.resume {
        let on = if remote { format!(" on {host}") } else { String::new() };
        if let Some(line) = continued(resume, s.unpack.as_deref(), &on) {
            let _ = writeln!(out, "{}", paint.dim(&line));
        }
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
    /// Informational notes printed in text output only (not part of JSON v1).
    #[serde(skip)]
    pub notes: Vec<String>,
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
        return json(s);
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
        let _ = writeln!(out, "{}", paint.warn(&warning(settings.shown_name(), w)));
    }
    for note in &s.notes {
        let _ = writeln!(out, "\nNOTE: {}", clean_line(note));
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
            folder: Some("/w/$(touch x); reboot".into()),
            env: [
                ("A".into(), "b c".into()),
                ("X;reboot;".into(), "1".into()),
                ("".into(), "2".into()),
                ("1BAD".into(), "3".into()),
            ]
            .into(),
            argv: vec!["claude".into(), "--resume".into(), "`x`".into()],
        };
        assert_eq!(command(&resume).as_deref(), Some("cd '/w/$(touch x); reboot' && A='b c' claude --resume '`x`'"));
        // Unprintable characters in any word omit the command instead of substituting U+FFFD.
        let unprintable_folder = Resume { folder: Some("/w/sh\u{7f}ip".into()), ..resume.clone() };
        assert_eq!(command(&unprintable_folder), None);
        let unprintable_arg = Resume { argv: vec!["claude".into(), "`x`\u{1b}[2J".into()], ..resume.clone() };
        assert_eq!(command(&unprintable_arg), None);
        let unprintable_env = Resume { env: [("A".into(), "x\ny".into())].into(), ..resume };
        assert_eq!(command(&unprintable_env), None);
        // A literal U+FFFD folder needs no replacement and stays printable.
        let literal = Resume { folder: Some("/w/sh\u{fffd}ip".into()), argv: vec!["x".into()], ..Resume::default() };
        assert_eq!(command(&literal).as_deref(), Some("cd '/w/sh\u{fffd}ip' && x"));
    }

    #[test]
    fn a_folder_is_never_an_option_of_cd() {
        let to = |folder: &str| {
            command(&Resume { folder: Some(folder.into()), argv: vec!["x".into()], ..Resume::default() }).unwrap()
        };
        assert_eq!(to("-"), "cd ./- && x");
        assert_eq!(to("-P"), "cd ./-P && x");
        assert_eq!(to("+1"), "cd ./+1 && x");
        assert_eq!(to("- a"), "cd './- a' && x");
        assert_eq!(to("/w/-P"), "cd /w/-P && x");
    }

    #[test]
    fn what_is_incomplete_has_its_own_reason() {
        let warning =
            |message: &str| Warning { source: "search".into(), message: message.into(), count: 1, example: None };
        let reason =
            |message: &str| why_incomplete(&Coverage { warnings: vec![warning(message)], ..Coverage::default() });
        assert_eq!(reason(crate::engine::UNCHECKED), "a database could not be read");
        assert_eq!(reason("another one"), "the time limit ended the search early");
    }

    #[test]
    fn a_title_cannot_break_out_of_its_link() {
        let paint = Paint(false);
        assert_eq!(title("a](http://x) \u{1b}[31mb", Some("t://1) [c](d"), &paint), "[a\\](http://x) b](t://1[c]d)");
    }

    #[test]
    fn guarded_host_gets_no_extra_no_match_diagnostics() {
        let mut settings = Settings::default();
        settings.search.folders = vec!["secret_proj".into()];
        let hosts = vec![HostReport {
            host: "remote".into(),
            ok: true,
            reason: None,
            code: None,
            warnings: vec![],
            coverage: Some(Coverage { totals_withheld: true, ..Coverage::default() }),
        }];
        let msg = no_match_message(&hosts, &settings.search);
        assert_eq!(msg, "No match on the computers searched. Try fewer filters or different words.\n");
    }

    #[test]
    fn highlight_respects_unicode_case_and_whole_word_threshold() {
        let on = Paint(true);
        let off = Paint(false);
        let terms = vec!["cancion".into(), "mit".into()];
        assert_eq!(
            highlight("Una Canción y commit mit", &terms, 4, true, &on),
            "Una \x1b[1;33mCanción\x1b[0m y commit \x1b[1;33mmit\x1b[0m"
        );
        assert_eq!(highlight("Una Canción", &terms, 4, true, &off), "Una Canción");
    }

    #[test]
    fn highlight_keeps_overlapping_matches_and_trailing_combining_marks() {
        let on = Paint(true);
        assert_eq!(highlight("xa-a-a", &["a-a".into()], 4, true, &on), "xa-\x1b[1;33ma-a\x1b[0m");
        assert_eq!(highlight("testx\u{0301}", &["testx".into()], 4, true, &on), "\x1b[1;33mtestx\u{0301}\x1b[0m");
    }

    proptest::proptest! {
        #[test]
        fn highlight_never_panics_on_unicode(text in "\\PC{0,64}", term in "\\PC{0,16}", fold in proptest::prelude::any::<bool>()) {
            let paint = Paint(true);
            let _ = highlight(&text, &[term], 4, fold, &paint);
        }
    }
}
