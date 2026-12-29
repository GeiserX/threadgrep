//! A source that exists only in the config: JSON lines with field paths, or a
//! SQLite database with one read-only query.

use super::{Adapter, Ask, Named, Unit, copies, is_compressed, plain, records_of_many, stem};
use crate::config::{Custom, Kind};
use crate::context::{Ctx, Env};
use crate::db;
use crate::exclude::Spot;
use crate::injected;
use crate::json;
use crate::model::{Conversation, Message, Role};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub struct CustomSource {
    id: String,
    config: Custom,
}

/// Mistakes in a definition, each with the key it belongs to.
pub fn check(c: &Custom) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut bad = |key: &str, why: &str| out.push((key.to_owned(), why.to_owned()));
    match c.kind {
        Kind::Sqlite => {
            match &c.query {
                None => bad("query", "is missing. A sqlite source needs one select statement"),
                Some(q) => {
                    if let Err(why) = db::check_query(q) {
                        bad("query", &why);
                    }
                }
            }
            if c.fields != crate::config::Fields::default() || !c.only.is_empty() {
                bad("fields", "belongs to a jsonl source. Name the columns in the query instead");
            }
        }
        Kind::Jsonl => {
            if c.query.is_some() {
                bad("query", "belongs to a sqlite source");
            }
            if c.fields.text.is_none() {
                bad("fields.text", "is missing");
            }
            if c.fields.role.is_none() {
                bad("fields.role", "is missing");
            }
            let f = &c.fields;
            for (name, path) in [
                ("id", &f.id),
                ("title", &f.title),
                ("folder", &f.folder),
                ("time", &f.time),
                ("role", &f.role),
                ("text", &f.text),
            ] {
                if path.as_ref().is_some_and(|p| p.split('.').any(|s| s.trim_end_matches("[]").is_empty())) {
                    bad(&format!("fields.{name}"), "is not a path. Write it as outer.inner or list[].inner");
                }
            }
        }
    }
    out
}

/// Every value at a path such as `message.content[].text`.
fn at<'a>(value: &'a Value, path: &str) -> Vec<&'a Value> {
    let mut found = vec![value];
    for step in path.split('.') {
        let (name, each) = step.strip_suffix("[]").map_or((step, false), |n| (n, true));
        found = found.into_iter().filter_map(|v| v.get(name)).collect();
        if each {
            // Some tools write a plain string where others write a list.
            found =
                found.into_iter().flat_map(|v| v.as_array().map_or_else(|| vec![v], |a| a.iter().collect())).collect();
        }
    }
    found
}

fn text_at(value: &Value, path: Option<&String>) -> Option<String> {
    let parts: Vec<String> = at(value, path?)
        .into_iter()
        .filter_map(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// The path below the root, without the ending. The name alone is often the same
/// in every folder, such as `messages.jsonl`.
fn own_name(unit: &Unit) -> String {
    let root = unit.root.canonicalize().unwrap_or_else(|_| unit.root.clone());
    let below = unit.path.strip_prefix(root).ok().and_then(|p| p.parent()).unwrap_or(std::path::Path::new(""));
    below.join(stem(&unit.path)).to_string_lossy().into_owned()
}

impl CustomSource {
    pub fn new(id: &str, config: &Custom) -> Self {
        Self { id: id.to_owned(), config: config.clone() }
    }

    /// The message, and after it what a tool put into the person's text.
    fn messages(&self, key: String, when: Option<i64>, role: &str, text: String) -> Vec<Message> {
        let has = |names: &[String]| names.iter().any(|n| n == role);
        let hidden = |text: String| Message::new(&key, when, Role::System, text).hidden();
        if has(&self.config.roles.user) {
            match injected::typed(&text) {
                Some(typed) => {
                    let added = Some(injected::added(&text)).filter(|t| !t.is_empty());
                    [Message::new(&key, when, Role::User, typed)].into_iter().chain(added.map(hidden)).collect()
                }
                None => vec![hidden(text)],
            }
        } else if has(&self.config.roles.assistant) {
            vec![Message::new(key, when, Role::Assistant, text)]
        } else {
            vec![hidden(text)]
        }
    }

    fn read_jsonl(&self, unit: &Unit, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let f = &self.config.fields;
        let mut all = Gathered::new(&self.id);
        let mut without_role = 0;
        records_of_many(&self.id, unit, ctx, |number, line| {
            let v: Value = serde_json::from_str(line).ok()?;
            let id = text_at(&v, f.id.as_ref()).unwrap_or_else(|| own_name(unit));
            let folder = f.folder.as_deref().and_then(|p| p.rsplit('.').next()).map(|n| n.trim_end_matches("[]"));
            ctx.hear_about(&id, line, folder.map_or(Spot::Line(number), |name| Spot::LineIn(number, name)));
            for (path, wanted) in &self.config.only {
                if !text_at(&v, Some(path)).is_some_and(|got| wanted.contains(&got)) {
                    return Some(());
                }
            }
            let c = all.get(id);
            if let Some(title) = text_at(&v, f.title.as_ref()) {
                ctx.title_at(number);
                c.retitle(Some(title));
            }
            if let Some(folder) = text_at(&v, f.folder.as_ref()) {
                c.add_folder(&folder);
            }
            if let Some(text) = text_at(&v, f.text.as_ref()).filter(|t| !t.trim().is_empty()) {
                let Some(role) = text_at(&v, f.role.as_ref()) else {
                    without_role += 1;
                    return Some(());
                };
                let when = f.time.as_ref().and_then(|p| json::value_time(at(&v, p).first().copied()));
                c.messages.extend(self.messages(number.to_string(), when, &role, text));
            }
            Some(())
        });
        ctx.warn_many(&self.id, "records have a text and no role, and were skipped", Some(&unit.path), without_role);
        if f.id.is_some() && ctx.lost().unit {
            // A line that cannot be read does not say to which one it belongs.
            ctx.lose_source(&self.id);
        }
        let newer = self.in_newer_copies(unit, ctx);
        for mut c in all.list {
            c.gone = newer.contains(&c.id);
            if !c.gone || !ctx.may_leave_out() {
                sink(c);
            }
        }
    }

    /// The conversations that a newer copy of a compressed file has: the plain file, or one
    /// that was compressed later. It counts only when the source reads it too. A file with one
    /// conversation has no need of this.
    fn in_newer_copies(&self, unit: &Unit, ctx: &Ctx) -> HashSet<String> {
        let mut out = HashSet::new();
        if !self.looks_beside() || !is_compressed(&unit.path) {
            return out;
        }
        // A link beside the file can lead back to it.
        let is_read =
            |path: &Path| path.canonicalize().is_ok_and(|p| p != unit.path && p.is_file() && unit.listed.contains(&p));
        let rank = |path: &Path| (!is_compressed(path), path.metadata().and_then(|m| m.modified()).ok());
        for path in copies(&plain(&unit.path)) {
            if path != unit.path && is_read(&path) && (rank(&path), &path) > (rank(&unit.path), &unit.path) {
                let copy_ctx = ctx.survey();
                self.read_jsonl(&Unit { path, ..unit.clone() }, &copy_ctx, &mut |c| _ = out.insert(c.id));
                ctx.absorb_fd_flags(&copy_ctx);
            }
        }
        out
    }

    fn read_sqlite(&self, unit: &Unit, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        use rusqlite::types::ValueRef;
        let Some(query) = &self.config.query else { return };
        let result = db::read_guarded(&unit.path, query, ctx.deadline, |mut rows| {
            let mut all = Gathered::new(&self.id);
            let (mut nameless, mut skipped, mut number) = (0u64, 0u64, 0u64);
            let mut missing: Option<&str> = None;
            let part = ctx.one();
            while let Some(row) = rows.next()? {
                let stmt = row.as_ref();
                let column = |name: &str| stmt.column_index(name).ok();
                let string = |name: &str| -> Option<String> {
                    match row.get_ref(column(name)?).ok()? {
                        ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
                        ValueRef::Integer(i) => Some(i.to_string()),
                        ValueRef::Real(r) => Some(r.to_string()),
                        ValueRef::Null => None,
                    }
                };
                if let Some(name) = ["id", "role", "text"].into_iter().find(|n| column(n).is_none()) {
                    missing = Some(name);
                    break;
                }
                number += 1;
                let Some(id) = string("id") else {
                    nameless += 1;
                    continue;
                };
                let key = string("key").unwrap_or_else(|| number.to_string());
                let (title, folder) = (column("title"), column("folder"));
                for i in (0..stmt.column_count()).filter(|_| part.checks()) {
                    if let ValueRef::Text(t) | ValueRef::Blob(t) = row.get_ref(i)? {
                        let spot = match Some(i) {
                            at if at == title => Spot::About,
                            at if at == folder => Spot::Folder,
                            _ => Spot::Message(&key),
                        };
                        part.hear_about(&id, &String::from_utf8_lossy(t), spot);
                    }
                }
                let (Some(role), Some(text)) = (string("role"), string("text")) else {
                    part.lose(format!("{}:{id}", self.id));
                    skipped += 1;
                    continue;
                };
                let c = all.get(id);
                if let Some(title) = string("title").filter(|t| c.title.as_ref() != Some(t)) {
                    c.retitle(Some(title));
                }
                if let Some(folder) = string("folder") {
                    c.add_folder(&folder);
                }
                let when = string("time").and_then(|t| match t.parse::<f64>() {
                    Ok(n) => crate::time::from_epoch(n),
                    Err(_) => crate::time::parse(&t),
                });
                if !text.trim().is_empty() {
                    c.messages.extend(self.messages(key, when, &role, text));
                }
                if ctx.expired() {
                    break;
                }
            }
            Ok((all, nameless, skipped, missing, part))
        });
        let path = Some(unit.path.as_path());
        match result {
            Ok((all, nameless, skipped, missing, part)) => {
                ctx.absorb(&part, None);
                if let Some(name) = missing {
                    ctx.warn(&self.id, format!("the query has no column named {name}"), path);
                }
                ctx.warn_many(&self.id, "rows have no id and were skipped", path, nameless);
                ctx.note(&self.id, "rows have no role or text and were skipped", path, skipped);
                all.list.into_iter().for_each(sink);
            }
            Err(why) => ctx.warn(&self.id, format!("the database {why}"), path),
        }
    }
}

/// Conversations by id, in the order in which they appear.
struct Gathered {
    source: String,
    list: Vec<Conversation>,
    by_id: HashMap<String, usize>,
}

impl Gathered {
    fn new(source: &str) -> Self {
        Self { source: source.to_owned(), list: vec![], by_id: HashMap::new() }
    }

    fn get(&mut self, id: String) -> &mut Conversation {
        let next = self.list.len();
        let at = *self.by_id.entry(id.clone()).or_insert(next);
        if at == next {
            self.list.push(Conversation::new(self.source.clone(), id));
        }
        &mut self.list[at]
    }
}

impl Adapter for CustomSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn label(&self) -> &str {
        self.config.name.as_deref().unwrap_or(&self.id)
    }

    fn default_roots(&self, _env: &Env) -> Vec<PathBuf> {
        vec![]
    }

    fn files(&self) -> Vec<String> {
        if !self.config.files.is_empty() {
            return self.config.files.clone();
        }
        match self.config.kind {
            Kind::Jsonl => ["**/*.jsonl", "**/*.jsonl.zst", "**/*.jsonl.gz"].map(String::from).to_vec(),
            Kind::Sqlite => ["**/*.sqlite", "**/*.sqlite3", "**/*.db"].map(String::from).to_vec(),
        }
    }

    /// A newer copy of a file with several conversations.
    fn looks_beside(&self) -> bool {
        self.config.kind == Kind::Jsonl && self.config.fields.id.is_some()
    }

    /// With an id in each record, one file can hold several conversations.
    fn is_one_state(&self, _unit: &Unit) -> bool {
        self.config.fields.id.is_none()
    }

    /// Without an id in the records, the path is the id.
    fn named(&self, unit: &Unit) -> Option<Named> {
        self.is_one_state(unit).then(|| Named::Whole(own_name(unit))).filter(|_| self.config.kind == Kind::Jsonl)
    }

    fn archive_files(&self) -> Option<Vec<String>> {
        (self.config.kind == Kind::Jsonl).then(|| self.files())
    }

    /// The files can have any ending. A database has no folder of its own.
    fn beside(&self, unit: &Unit, _id: &str, _ctx: &Ctx) -> Vec<PathBuf> {
        if self.config.kind == Kind::Sqlite {
            return vec![];
        }
        let mut out = vec![unit.path.with_file_name(stem(&unit.path)), unit.path.with_extension("")];
        out.dedup();
        out
    }

    fn read(&self, unit: &Unit, ask: &Ask, ctx: &Ctx, sink: &mut dyn FnMut(Conversation)) {
        let sink = &mut |mut c: Conversation| {
            c.messages.retain(|m| ask.hidden || !m.hidden);
            sink(c);
        };
        match self.config.kind {
            Kind::Jsonl => self.read_jsonl(unit, ctx, sink),
            Kind::Sqlite => self.read_sqlite(unit, ctx, sink),
        }
    }

    fn read_family(
        &self,
        unit: &Unit,
        _ids: &[&str],
        ask: &Ask,
        ctx: &Ctx,
        sink: &mut dyn FnMut(Conversation),
        _fresh_links: &mut Vec<super::Link>,
    ) -> bool {
        if self.config.kind != Kind::Sqlite {
            return false;
        }
        let sink = &mut |mut c: Conversation| {
            c.messages.retain(|m| ask.hidden || !m.hidden);
            sink(c);
        };
        self.read_sqlite(unit, ctx, sink);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::unit_at;
    use super::super::testing::visible;
    use super::*;

    fn run(config: &str, name: &str, make: impl FnOnce(&std::path::Path)) -> (Vec<Conversation>, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        make(&path);
        let config: Custom = toml::from_str(config).unwrap();
        assert_eq!(check(&config), []);
        let ctx = Ctx::new(Env::default(), None);
        let mut out = vec![];
        CustomSource::new("notes", &config)
            .read(&unit_at(&path, dir.path()), &Ask::default(), &ctx, &mut |c| out.push(c));
        (out, ctx.warnings().into_iter().map(|w| format!("{} {}", w.count, w.message)).collect())
    }

    #[test]
    fn json_lines_by_field_path() {
        let config = r#"
            kind = "jsonl"
            roots = ["/x"]
            only = { "kind" = ["say"] }
            roles = { user = ["me"], assistant = ["bot"] }
            fields = { id = "chat.id", title = "chat.name", folder = "chat.dir", time = "at", role = "who", text = "body[].text" }
        "#;
        let lines = r#"{"kind":"say","chat":{"id":1,"name":"Cart","dir":"/w"},"at":1893456000,"who":"me","body":[{"text":"Why"},{"text":"empty?"}]}
{"kind":"log","chat":{"id":1},"who":"me","body":[{"text":"noise"}]}
{"kind":"say","chat":{"id":2},"who":"bot","body":[{"text":"Other"}]}
{"kind":"say","chat":{"id":1},"who":"machine","body":[{"text":"hidden"}]}
{"kind":"say","chat":{"id":1},"body":[{"text":"nobody"}]}
broken
"#;
        let (all, warnings) = run(config, "a.jsonl", |p| std::fs::write(p, lines).unwrap());
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].id.as_str(), all[0].title.as_deref()), ("1", Some("Cart")));
        assert_eq!(visible(&all[0]), ["User: Why\nempty?"]);
        assert_eq!(all[0].messages[0].time, crate::time::parse("2030-01-01"));
        assert_eq!(visible(&all[1]), ["Assistant: Other"]);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }

    #[test]
    fn a_database_by_query() {
        let make = |p: &std::path::Path| {
            rusqlite::Connection::open(p)
                .unwrap()
                .execute_batch("create table m(c, who, body, at); insert into m values('a','human','Why',1893456000000),('a','ai','Because','2030-01-01T00:00:01Z'),('a',null,'x',0)")
                .unwrap();
        };
        let config = "kind = \"sqlite\"\nroots = [\"/x\"]\nquery = \"select c as id, who as role, body as text, at as time from m\"";
        let (all, warnings) = run(config, "a.db", make);
        assert_eq!(visible(&all[0]), ["User: Why", "Assistant: Because"]);
        assert_eq!(all[0].messages[1].time.unwrap() - all[0].messages[0].time.unwrap(), 1000);
        assert_eq!(warnings, ["1 rows have no role or text and were skipped"]);
        let config = "kind = \"sqlite\"\nroots = [\"/x\"]\nquery = \"select *, who as role, body as text from m\"";
        assert_eq!(run(config, "a.db", make).1, ["1 the query has no column named id"]);
    }

    #[test]
    fn definitions_with_mistakes_are_refused() {
        for (config, key) in [
            ("kind = \"sqlite\"\nroots = [\"/x\"]", "query"),
            ("kind = \"sqlite\"\nroots = [\"/x\"]\nquery = \"delete from m\"", "query"),
            ("kind = \"sqlite\"\nroots = [\"/x\"]\nquery = \"attach 'x' as y\"", "query"),
            ("kind = \"jsonl\"\nroots = [\"/x\"]\nfields = { role = \"r\" }", "fields.text"),
            ("kind = \"jsonl\"\nroots = [\"/x\"]\nfields = { role = \"r\", text = \"a..b\" }", "fields.text"),
        ] {
            let found = check(&toml::from_str(config).unwrap());
            assert_eq!(found.first().map(|f| f.0.as_str()), Some(key), "{config}");
        }
    }
}
