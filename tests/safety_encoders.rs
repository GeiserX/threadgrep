//! Safety tests for escapes of escapes and for ids in databases.
//! Covers:
//! 1. Independent encoder/decoder matrix for escape codes whose own characters
//!    (`\`, `%`, `&`, `#`, `u`, `x`, `;`, hex/dec digits) are themselves escaped across
//!    2, 3, and 4 correct levels — with leading zeros, upper/lower hex, optional `;`,
//!    and partial/selective encoding. Every generated case is verified with our own
//!    independent reverse decoder before counting.
//! 2. Database merge variants: `column_metadata` collation handling (`NOCASE`, `RTRIM`,
//!    collated indexes, `WITHOUT ROWID`, numeric/scientific-notation IDs).
//!
//! All data is synthetic.

mod common;

use common::Home;
use rusqlite::types::Value as Stored;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use threadgrep::config::Settings;
use threadgrep::context::Env;
use threadgrep::exclude::{Exclusions, Heard, Spot};
use threadgrep::protocol::Response;
use threadgrep::serve::{self, Options};

fn env_for(home: &Home) -> Env {
    Env::of_account(Some(home.path("").to_path_buf())).unwrap()
}

fn search_bytes() -> Vec<u8> {
    json!({"version": 1, "search": {"queries": ["lantern"], "limit": 50}}).to_string().into_bytes()
}

fn show_bytes(r: &str) -> Vec<u8> {
    json!({"version": 1, "show": {"ref": r}}).to_string().into_bytes()
}

fn refs_of(resp: &Response) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(search) = &resp.search {
        for c in search.conversations.iter().chain(&search.weak) {
            out.insert(c.reference.clone());
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    JsonU,
    HexX,
    UrlPct,
    UrlU,
    HtmlDec,
    HtmlHex,
    HtmlNamed,
    JsonWrap,
}

impl Kind {
    fn short(self) -> &'static str {
        match self {
            Kind::JsonU => "json_u",
            Kind::HexX => "hex_x",
            Kind::UrlPct => "url_pct",
            Kind::UrlU => "url_u",
            Kind::HtmlDec => "html_dec",
            Kind::HtmlHex => "html_hex",
            Kind::HtmlNamed => "html_named",
            Kind::JsonWrap => "json_wrap",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Layer {
    kind: Kind,
    upper_hex: bool,
    leading_zeros: usize,
    omit_semi: bool,
}

impl Layer {
    /// Encodes the characters at `targets` (byte indices) using `self.kind`, escaping this
    /// layer's own escape sign everywhere else so the transform is unambiguously invertible.
    fn encode(self, input: &str, targets: &[usize]) -> Option<String> {
        if self.kind == Kind::JsonWrap {
            let s = serde_json::to_string(input).ok()?;
            return Some(s[1..s.len() - 1].to_owned());
        }
        let mut out = String::with_capacity(input.len() + 32);
        let mut encoded_any = false;
        for (i, ch) in input.char_indices() {
            let is_target = targets.contains(&i);
            let next_byte = input.as_bytes().get(i + ch.len_utf8()).copied();
            match self.kind {
                Kind::JsonU => {
                    if is_target {
                        encoded_any = true;
                        if self.upper_hex {
                            out.push_str(&format!("\\u{:04X}", ch as u32));
                        } else {
                            out.push_str(&format!("\\u{:04x}", ch as u32));
                        }
                    } else if ch == '\\' {
                        out.push_str("\\\\");
                    } else if ch == '"' {
                        out.push_str("\\\"");
                    } else {
                        out.push(ch);
                    }
                }
                Kind::HexX => {
                    if is_target && ch.is_ascii() {
                        encoded_any = true;
                        if self.upper_hex {
                            out.push_str(&format!("\\x{:02X}", ch as u8));
                        } else {
                            out.push_str(&format!("\\x{:02x}", ch as u8));
                        }
                    } else if ch == '\\' {
                        out.push_str("\\\\");
                    } else {
                        out.push(ch);
                    }
                }
                Kind::UrlPct => {
                    if is_target && ch.is_ascii() {
                        encoded_any = true;
                        if self.upper_hex {
                            out.push_str(&format!("%{:02X}", ch as u8));
                        } else {
                            out.push_str(&format!("%{:02x}", ch as u8));
                        }
                    } else if ch == '%' {
                        out.push_str("%25");
                    } else {
                        out.push(ch);
                    }
                }
                Kind::UrlU => {
                    if is_target {
                        encoded_any = true;
                        if self.upper_hex {
                            out.push_str(&format!("%u{:04X}", ch as u32));
                        } else {
                            out.push_str(&format!("%u{:04x}", ch as u32));
                        }
                    } else if ch == '%' {
                        out.push_str("%25");
                    } else {
                        out.push(ch);
                    }
                }
                Kind::HtmlDec => {
                    if is_target {
                        encoded_any = true;
                        let zeros = "0".repeat(self.leading_zeros);
                        let semi = if self.omit_semi && next_byte.is_none_or(|b| !b.is_ascii_digit() && b != b';') {
                            ""
                        } else {
                            ";"
                        };
                        out.push_str(&format!("&#{zeros}{}{semi}", ch as u32));
                    } else if ch == '&' {
                        out.push_str("&#38;");
                    } else {
                        out.push(ch);
                    }
                }
                Kind::HtmlHex => {
                    if is_target {
                        encoded_any = true;
                        let zeros = "0".repeat(self.leading_zeros);
                        let semi = if self.omit_semi && next_byte.is_none_or(|b| !b.is_ascii_hexdigit() && b != b';') {
                            ""
                        } else {
                            ";"
                        };
                        let x = if self.upper_hex { 'X' } else { 'x' };
                        if self.upper_hex {
                            out.push_str(&format!("&#{x}{zeros}{:X}{semi}", ch as u32));
                        } else {
                            out.push_str(&format!("&#{x}{zeros}{:x}{semi}", ch as u32));
                        }
                    } else if ch == '&' {
                        out.push_str("&#x26;");
                    } else {
                        out.push(ch);
                    }
                }
                Kind::HtmlNamed => {
                    if is_target {
                        let named = match ch {
                            '\\' => "&bsol;",
                            '%' => "&percnt;",
                            '&' => {
                                if self.omit_semi && next_byte.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b';') {
                                    "&amp"
                                } else {
                                    "&amp;"
                                }
                            }
                            '#' => "&num;",
                            ';' => "&semi;",
                            '/' => "&sol;",
                            _ => return None,
                        };
                        encoded_any = true;
                        out.push_str(named);
                    } else if ch == '&' {
                        out.push_str("&amp;");
                    } else {
                        out.push(ch);
                    }
                }
                Kind::JsonWrap => unreachable!(),
            }
        }
        encoded_any.then_some(out)
    }

    /// Independent reference decoder for this single layer (does NOT reuse threadgrep's decoder).
    fn decode(self, input: &str) -> Option<String> {
        let b = input.as_bytes();
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        match self.kind {
            Kind::JsonWrap | Kind::JsonU => {
                while i < b.len() {
                    if b[i] == b'\\' {
                        match b.get(i + 1)? {
                            b'\\' => {
                                out.push('\\');
                                i += 2;
                            }
                            b'"' => {
                                out.push('"');
                                i += 2;
                            }
                            b'/' => {
                                out.push('/');
                                i += 2;
                            }
                            b'u' => {
                                let hex = input.get(i + 2..i + 6)?;
                                let code = u32::from_str_radix(hex, 16).ok()?;
                                out.push(char::from_u32(code)?);
                                i += 6;
                            }
                            _ => return None,
                        }
                    } else {
                        let ch = input[i..].chars().next()?;
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
            Kind::HexX => {
                while i < b.len() {
                    if b[i] == b'\\' {
                        match b.get(i + 1)? {
                            b'\\' => {
                                out.push('\\');
                                i += 2;
                            }
                            b'x' => {
                                let hex = input.get(i + 2..i + 4)?;
                                let code = u32::from_str_radix(hex, 16).ok()?;
                                out.push(char::from_u32(code)?);
                                i += 4;
                            }
                            _ => return None,
                        }
                    } else {
                        let ch = input[i..].chars().next()?;
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
            Kind::UrlPct => {
                let mut raw = Vec::with_capacity(b.len());
                while i < b.len() {
                    if b[i] == b'%' {
                        let hex = input.get(i + 1..i + 3)?;
                        raw.push(u8::from_str_radix(hex, 16).ok()?);
                        i += 3;
                    } else {
                        raw.push(b[i]);
                        i += 1;
                    }
                }
                return String::from_utf8(raw).ok();
            }
            Kind::UrlU => {
                while i < b.len() {
                    if b[i] == b'%' {
                        if b.get(i + 1) == Some(&b'u') {
                            let hex = input.get(i + 2..i + 6)?;
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            out.push(char::from_u32(code)?);
                            i += 6;
                        } else {
                            let hex = input.get(i + 1..i + 3)?;
                            let code = u8::from_str_radix(hex, 16).ok()?;
                            out.push(code as char);
                            i += 3;
                        }
                    } else {
                        let ch = input[i..].chars().next()?;
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
            Kind::HtmlDec | Kind::HtmlHex | Kind::HtmlNamed => {
                while i < b.len() {
                    if b[i] == b'&' {
                        if b.get(i + 1) == Some(&b'#') {
                            let is_hex = matches!(b.get(i + 2), Some(b'x' | b'X'));
                            let start = i + 2 + usize::from(is_hex);
                            let mut end = start;
                            while end < b.len()
                                && if is_hex { b[end].is_ascii_hexdigit() } else { b[end].is_ascii_digit() }
                            {
                                end += 1;
                            }
                            if end == start {
                                return None;
                            }
                            let digits = &input[start..end].trim_start_matches('0');
                            let digits = if digits.is_empty() { "0" } else { digits };
                            let code = u32::from_str_radix(digits, if is_hex { 16 } else { 10 }).ok()?;
                            out.push(char::from_u32(code)?);
                            i = if b.get(end) == Some(&b';') { end + 1 } else { end };
                        } else {
                            let rest = &input[i..];
                            let (tok, ch) = if rest.starts_with("&bsol;") {
                                ("&bsol;", '\\')
                            } else if rest.starts_with("&percnt;") {
                                ("&percnt;", '%')
                            } else if rest.starts_with("&amp;") {
                                ("&amp;", '&')
                            } else if rest.starts_with("&num;") {
                                ("&num;", '#')
                            } else if rest.starts_with("&semi;") {
                                ("&semi;", ';')
                            } else if rest.starts_with("&sol;") {
                                ("&sol;", '/')
                            } else if rest.starts_with("&amp") {
                                ("&amp", '&')
                            } else {
                                return None;
                            };
                            out.push(ch);
                            i += tok.len();
                        }
                    } else {
                        let ch = input[i..].chars().next()?;
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
        }
        Some(out)
    }
}

fn verify_roundtrip(original: &str, encoded: &str, layers: &[Layer]) -> bool {
    let mut cur = encoded.to_owned();
    for layer in layers.iter().rev() {
        let Some(next) = layer.decode(&cur) else { return false };
        cur = next;
    }
    cur == original
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.next() as usize % items.len()]
    }
}

struct MatrixReport {
    per_level: BTreeMap<usize, (usize, usize)>,
    per_mix: BTreeMap<String, usize>,
    examples: Vec<String>,
}

fn run_encoder_matrix(seed: u64, cases_per_level: usize) -> MatrixReport {
    let home = Home::new();
    let list_path = home
        .write("exclude.toml", "[[terms]]\nwords = [\"Cedar Creek\"]\npatterns = ['cedar/creek']\n")
        .display()
        .to_string();
    let env = Env::default();
    let ex = Exclusions::load(Some(&list_path), None, &env).unwrap();

    let kinds = [
        Kind::JsonU,
        Kind::HexX,
        Kind::UrlPct,
        Kind::UrlU,
        Kind::HtmlDec,
        Kind::HtmlHex,
        Kind::HtmlNamed,
        Kind::JsonWrap,
    ];
    let l1_kinds = [Kind::JsonU, Kind::HexX, Kind::UrlPct, Kind::UrlU, Kind::HtmlDec, Kind::HtmlHex, Kind::HtmlNamed];
    let bases = ["cedar creek", "cedar/creek"];
    let zero_counts = [0usize, 0, 0, 2, 5, 33];

    let mut rng = Rng(seed);
    let mut per_level: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    let mut per_mix: BTreeMap<String, usize> = BTreeMap::new();
    let mut examples: Vec<String> = Vec::new();

    for depth in [2usize, 3, 4] {
        let mut tested = 0usize;
        let mut leaked = 0usize;
        let mut attempts = 0usize;
        while tested < cases_per_level && attempts < cases_per_level * 20 {
            attempts += 1;
            let base = rng.pick(&bases);
            let mut layers = Vec::with_capacity(depth);
            let mut cur = base.to_owned();
            let mut ok = true;

            for lvl in 0..depth {
                let kind = if lvl == 0 { rng.pick(&l1_kinds) } else { rng.pick(&kinds) };
                let layer = Layer {
                    kind,
                    upper_hex: (rng.next() & 1) == 1,
                    leading_zeros: rng.pick(&zero_counts),
                    omit_semi: rng.next().is_multiple_of(4),
                };
                // Pick 1 or 2 target character indices: at L0 inside the word/slash,
                // at L1+ biased heavily toward escape characters (`\`, `%`, `&`, `#`, `u`, `x`, `;`, digits).
                let char_positions: Vec<usize> = cur.char_indices().map(|(i, _)| i).collect();
                let targets: Vec<usize> = if lvl == 0 {
                    let idx = if base.contains('/') && (rng.next() & 1) == 1 {
                        base.find('/').unwrap()
                    } else {
                        rng.pick(&char_positions)
                    };
                    vec![idx]
                } else {
                    let esc_positions: Vec<usize> = cur
                        .char_indices()
                        .filter(|&(_, c)| {
                            matches!(c, '\\' | '%' | '&' | '#' | ';' | 'u' | 'x' | 'X') || c.is_ascii_hexdigit()
                        })
                        .map(|(i, _)| i)
                        .collect();
                    let pool = if esc_positions.is_empty() { &char_positions } else { &esc_positions };
                    let count = if rng.next().is_multiple_of(3) { 2 } else { 1 };
                    (0..count).map(|_| rng.pick(pool)).collect()
                };
                let Some(next) = layer.encode(&cur, &targets) else {
                    ok = false;
                    break;
                };
                cur = next;
                layers.push(layer);
            }
            if !ok || !verify_roundtrip(base, &cur, &layers) {
                continue;
            }
            tested += 1;
            let mix = layers.iter().map(|l| l.kind.short()).collect::<Vec<_>>().join("->");
            let h = ex.listen(&cur, Spot::Whole, &Heard::default());
            let mut is_leak = !ex.hides(&[], &h);
            if !is_leak && (rng.next() & 1) == 1 {
                let j = json!({"type": "user", "message": {"role": "user", "content": cur}}).to_string();
                let hj = ex.listen(&j, Spot::Whole, &Heard::default());
                is_leak = !ex.hides(&[], &hj);
            }
            if is_leak {
                leaked += 1;
                *per_mix.entry(format!("L{depth} {mix}")).or_insert(0) += 1;
                if examples.len() < 15 {
                    examples.push(format!("L{depth} [{mix}] base={base:?} encoded={cur:?}"));
                }
            }
        }
        per_level.insert(depth, (tested, leaked));
    }

    MatrixReport { per_level, per_mix, examples }
}

/// Task 1 (CI run): Deterministic seeded encoder/decoder matrix across 2, 3, and 4 levels.
/// Every generated case is checked by our own reverse decoder before counting.
/// 2 and 3 levels must have 0 leaks; 4 levels are measured and reported.
#[test]
fn escaped_escape_code_matrix_ci() {
    let report = run_encoder_matrix(0x5afe_b15c_9510_0001, 2_000);
    for (depth, (tested, leaked)) in &report.per_level {
        eprintln!("Matrix L{depth}: {leaked}/{tested} leaked");
    }
    for (mix, n) in &report.per_mix {
        eprintln!("  {n:4}x {mix}");
    }
    let (t2, l2) = report.per_level[&2];
    let (t3, l3) = report.per_level[&3];
    assert_eq!(l2, 0, "Level 2 leaked {l2}/{t2} cases:\n{}", report.examples.join("\n"));
    assert_eq!(l3, 0, "Level 3 leaked {l3}/{t3} cases:\n{}", report.examples.join("\n"));
}

/// Task 1 (Large run): 10,000 verified cases per level (30,000 total across levels 2, 3, 4).
#[test]
fn escaped_escape_code_matrix_large() {
    let report = run_encoder_matrix(0x5afe_b15c_9510_9999, 10_000);
    for (depth, (tested, leaked)) in &report.per_level {
        eprintln!("Large Matrix L{depth}: {leaked}/{tested} leaked");
    }
    for (mix, n) in &report.per_mix {
        eprintln!("  {n:4}x {mix}");
    }
    let (t2, l2) = report.per_level[&2];
    let (t3, l3) = report.per_level[&3];
    assert_eq!(l2, 0, "Level 2 leaked {l2}/{t2} cases:\n{}", report.examples.join("\n"));
    assert_eq!(l3, 0, "Level 3 leaked {l3}/{t3} cases:\n{}", report.examples.join("\n"));
}

/// Task 2: Database merge variants for `listen_to_many` (`column_metadata` collation check,
/// collated indexes, `WITHOUT ROWID` with `COLLATE NOCASE`/`RTRIM`, numeric edge cases).
#[test]
fn db_listen_to_many_collation_and_schema_variants() {
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
    let cases: &[(&str, &str, &str, &str, Stored)] = &[
        (
            "rtrim_unindexed",
            "t1   ",
            "CREATE TABLE extra_events (thread_id TEXT COLLATE RTRIM, note TEXT);",
            "",
            Stored::Text("t1".into()),
        ),
        (
            "rtrim_indexed",
            "t1   ",
            "CREATE TABLE extra_events (thread_id TEXT COLLATE RTRIM, note TEXT);",
            "CREATE INDEX idx_rt ON extra_events(thread_id);",
            Stored::Text("t1".into()),
        ),
        (
            "rtrim_without_rowid",
            "t1   ",
            "CREATE TABLE extra_events (thread_id TEXT COLLATE RTRIM PRIMARY KEY, note TEXT) WITHOUT ROWID;",
            "",
            Stored::Text("t1".into()),
        ),
        (
            "nocase_without_rowid",
            "ThreadAlpha",
            "CREATE TABLE extra_events (thread_id TEXT COLLATE NOCASE PRIMARY KEY, note TEXT) WITHOUT ROWID;",
            "",
            Stored::Text("threadalpha".into()),
        ),
        (
            "binary_col_with_nocase_index",
            "ThreadAlpha",
            "CREATE TABLE extra_events (thread_id TEXT, note TEXT);",
            "CREATE INDEX idx_nc ON extra_events(thread_id COLLATE NOCASE);",
            Stored::Text("ThreadAlpha".into()),
        ),
        (
            "numeric_scientific_notation",
            "1e2",
            "CREATE TABLE extra_events (thread_id NUMERIC, note TEXT);",
            "CREATE INDEX idx_num ON extra_events(thread_id);",
            Stored::Real(100.0),
        ),
        (
            "integer_negative_zero",
            "-0",
            "CREATE TABLE extra_events (thread_id INTEGER, note TEXT);",
            "CREATE INDEX idx_iz ON extra_events(thread_id);",
            Stored::Integer(0),
        ),
    ];

    for (name, root_id, ddl, idx_sql, stored) in cases {
        for &count in &[1usize, 32, 35] {
            let home = Home::new();
            let open = home.path("open");
            fs::create_dir_all(&open).unwrap();
            let open_str = open.canonicalize().unwrap().display().to_string();
            let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

            let db_path = home.path(".t3/userdata/statev2.sqlite");
            fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(&format!(
                "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT);
                 CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT);
                 CREATE TABLE orchestration_v2_projection_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
                 CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, driver TEXT, payload_json TEXT);
                 {ddl}
                 {idx_sql}"
            ))
            .unwrap();
            db.execute("INSERT INTO projection_projects VALUES ('p1', ?1)", [&open_str]).unwrap();
            db.execute(
                "INSERT INTO orchestration_v2_projection_threads VALUES (?1, 'p1', 'Root', null, null, '{}')",
                [root_id],
            )
            .unwrap();
            db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES ('m0', ?1, 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern root\"}')",
                [root_id],
            )
            .unwrap();
            for i in 1..count {
                let tid = format!("sub-{i:02}");
                let payload = json!({"forkedFrom": {"threadId": root_id}}).to_string();
                db.execute(
                    "INSERT INTO orchestration_v2_projection_threads VALUES (?1, 'p1', 'Sub', null, null, ?2)",
                    [&tid, &payload],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO orchestration_v2_projection_messages VALUES (?1, ?2, 'user', '2030-01-02T10:01:00Z', '{\"text\":\"sub work\"}')",
                    [format!("ms-{i}"), tid],
                )
                .unwrap();
            }
            db.execute("INSERT INTO extra_events VALUES (?1, 'Juniper Bay')", [stored]).unwrap();
            let is_equal: bool = db
                .query_row("SELECT EXISTS(SELECT 1 FROM extra_events WHERE thread_id = ?1)", [root_id], |r| r.get(0))
                .unwrap();
            drop(db);

            let mut settings = Settings::default();
            settings.serve.exclude_file = list;

            let sv = serve::answer(&search_bytes(), &settings, &opts, env_for(&home));
            assert!(sv.error.is_none(), "{name} n={count}: {:?}", sv.error);
            if is_equal {
                assert!(
                    refs_of(&sv).is_empty(),
                    "search leaked t3code:{root_id} for {name} n={count}: {:?}",
                    refs_of(&sv)
                );
                let shv = serve::answer(&show_bytes(&format!("t3code:{root_id}")), &settings, &opts, env_for(&home));
                assert!(shv.show.is_none(), "show leaked t3code:{root_id} for {name} n={count}");
            }
        }
    }
}
