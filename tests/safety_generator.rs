//! Randomized store generator and independent reference judge for `threadgrep serve`.
//!
//! Builds random synthetic stores across Claude Code, Codex, Pi, Qwen Code and T3 Code
//! with known hidden and visible conversations, wraps blocked words and patterns in
//! random multi-layer escapes (depth 1..=8), tests heavy-escape clean text for
//! false positives, computes expected visibility using a small independent judge
//! written directly from `docs/security.md` (not from `src/`), and checks:
//! - No hidden conversation leaks in `search` or `show`
//! - No visible conversation disappears without a documented reason
//! - Guarded answers match a clean shadow store (order, scores, totals, warnings, snippets)
//! - Split names, damaged/empty/huge/unreadable files, live edits, `[serve]` cache,
//!   caller rules, and unknown protocol fields.
//!
//! Fast CI mode runs 200 stores in <15s with fixed seeds.
//!
//! Environment variables:
//! - `THREADGREP_SAFETY_STORES`: total stores to run (default 200; set 5000+ for sweeps)
//! - `THREADGREP_SAFETY_SEEDS`: number of distinct seeds to split across (default 5)
//! - `THREADGREP_SAFETY_SEED`: override base seed (decimal or `0x...` hex)
//! - `THREADGREP_SAFETY_REPORT=1`: run all stores without early exit and print a
//!   summary of every finding hit, its first seed/store index, and total counts.
//!
//! All names and conversations are invented.

mod common;
use common::{Home, claude, whole_t3};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use threadgrep::config::{Archive, LoginOf, Serve, Settings, Source};
use threadgrep::context::Env;
use threadgrep::serve::{self, Options};

/// Deterministic PRNG (xorshift64*) so every failure can be reproduced from its seed.
#[derive(Clone)]
struct Rng {
    state: u64,
    /// Some encoders then leave their own sign as it was.
    is_sloppy: bool,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed.max(1), is_sloppy: false }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_f491_4f6c_1dd1)
    }

    fn usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.usize(den) < num
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.usize(items.len())]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Claude,
    Codex,
    Pi,
    Qwen,
}

impl Tool {
    fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::Qwen => "qwen",
        }
    }

    fn supports_subagents(self) -> bool {
        matches!(self, Self::Claude | Self::Codex | Self::Qwen)
    }

    fn supports_t3(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FolderKind {
    Open,
    OpenViaSymlink,
    OpenDotDot,
    OpenTrailingSlash,
    OpenUpperCase,
    Secret,
    SecretViaSymlink,
    SecretDotDot,
    Gone,
    BrokenSymlink,
    Missing,
}

/// Whether the disk of the tests takes `OPEN` and `open` for one folder. Most
/// disks of a Mac do. On Linux, `OPEN` is a folder that does not exist.
static IGNORES_CASE: LazyLock<bool> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("open")).unwrap();
    dir.path().join("OPEN").exists()
});

impl FolderKind {
    fn is_under_open(self) -> bool {
        match self {
            Self::Open | Self::OpenViaSymlink | Self::OpenDotDot | Self::OpenTrailingSlash => true,
            Self::OpenUpperCase => *IGNORES_CASE,
            _ => false,
        }
    }

    fn exists_on_disk(self) -> bool {
        self.is_under_open() || matches!(self, Self::Secret | Self::SecretViaSymlink | Self::SecretDotDot)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginKind {
    Allowed,
    Forbidden,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeKind {
    Normal,
    Subagent,
    Fork,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeakPlace {
    None,
    VisibleMessage,
    ToolText,
    Title,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeakTarget {
    Word,
    SlashPattern,
    CodePattern,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OlderCopy {
    None,
    PackClean,
    PackBlockedWord,
    PackForbiddenFolder,
    PackDamaged,
    ArchiveClean,
    ArchiveBlockedWord,
}

fn tar_entry(name: &str, mtime: u64, body: &[u8]) -> Vec<u8> {
    let mut head = vec![0u8; 512];
    head[..name.len()].copy_from_slice(name.as_bytes());
    head[100..108].copy_from_slice(b"0000644\0");
    head[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
    head[136..147].copy_from_slice(format!("{mtime:011o}").as_bytes());
    head[156] = b'0';
    head[257..263].copy_from_slice(b"ustar\0");
    head[263..265].copy_from_slice(b"00");
    head[148..156].fill(b' ');
    let sum: u32 = head.iter().map(|b| u32::from(*b)).sum();
    head[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    let mut out = head;
    out.extend_from_slice(body);
    let pad = (512 - out.len() % 512) % 512;
    out.resize(out.len() + pad, 0);
    out
}

fn gzip_tar(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut raw = Vec::new();
    for e in entries {
        raw.extend_from_slice(e);
    }
    raw.resize(raw.len() + 1024, 0);
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&raw).unwrap();
    gz.finish().unwrap()
}

#[derive(Clone, Debug)]
struct NodeSpec {
    tool: Tool,
    id: String,
    kind: NodeKind,
    /// Parent session ID (same tool, for Subagent) or origin session ID (for Fork).
    origin: Option<String>,
    /// Whether the origin actually exists in the store (false tests orphan strict mode).
    origin_exists: bool,
    folder: FolderKind,
    login: LoginKind,
    leak: LeakPlace,
    /// Escape layers applied when `leak != None` (for diagnostic reporting only;
    /// the reference judge never inspects this).
    escape_trace: Vec<&'static str>,
    payload: String,
    damaged: bool,
    /// Optional packed archive or older copy of this conversation.
    older_copy: OlderCopy,
    older_payload: String,
    /// Optional T3 Code thread that drives this Claude/Codex session.
    t3_thread: Option<String>,
    t3_login: LoginKind,
    t3_folder: FolderKind,
}

impl NodeSpec {
    fn key(&self) -> String {
        format!("{}:{}", self.tool.id(), self.id)
    }

    fn origin_key(&self) -> Option<String> {
        self.origin.as_ref().map(|o| format!("{}:{o}", self.tool.id()))
    }
}

#[derive(Clone, Copy, Debug)]
struct Mode {
    only_under: bool,
    exclude: bool,
    strict: bool,
    hide_parents: bool,
    no_subagents: bool,
    only_login: bool,
}

impl Mode {
    /// The options whose bits are set.
    fn of(bits: u8) -> Self {
        let has = |bit: u8| bits >> bit & 1 == 1;
        Self {
            only_under: has(0),
            exclude: has(1),
            strict: has(2),
            hide_parents: has(3),
            no_subagents: has(4),
            only_login: has(5),
        }
    }

    fn is_guarded(self) -> bool {
        self.exclude || self.strict || self.only_login || self.hide_parents
    }

    /// Every known copy must pass, and one that cannot be read does not.
    fn judges_copies(self) -> bool {
        self.only_under || self.no_subagents
    }

    fn strictest() -> Self {
        Self { only_under: true, exclude: true, strict: true, hide_parents: true, no_subagents: true, only_login: true }
    }
}

const EXCLUDE_RULES: &str = r#"[[terms]]
words = ["Juniper Bay"]
patterns = ['cedar/creek', '\bJB-\d{4}\b']
"#;

/// Independent reference judge written purely from `docs/security.md`.
/// It never decodes text: the generator knows whether it wrapped a blocked name/pattern
/// (`n.leak != LeakPlace::None`), and that ground truth decides.
fn reference_judge(nodes: &[NodeSpec], mode: Mode) -> BTreeSet<String> {
    let keys: Vec<String> = nodes.iter().map(NodeSpec::key).collect();
    let by_key: BTreeMap<&str, &NodeSpec> = keys.iter().zip(nodes.iter()).map(|(k, n)| (k.as_str(), n)).collect();
    let mut hidden_hard: BTreeSet<&str> = BTreeSet::new(); // exclusion list or damage -> whole family
    let mut hidden_rule: BTreeSet<&str> = BTreeSet::new(); // folder/origin/login -> down (+ up if hide_parents & subagent)
    let mut hidden_mild: BTreeSet<&str> = BTreeSet::new(); // --no-subagents -> self + children, never parent

    let mut undirected: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut subagent_parent: BTreeMap<&str, &str> = BTreeMap::new();

    for (key, n) in keys.iter().zip(nodes.iter()) {
        if let Some(orig) = n.origin_key()
            && let Some((&orig_ref, _)) = by_key.get_key_value(orig.as_str())
        {
            undirected.entry(key.as_str()).or_default().push(orig_ref);
            undirected.entry(orig_ref).or_default().push(key.as_str());
            children.entry(orig_ref).or_default().push(key.as_str());
            if n.kind == NodeKind::Subagent {
                subagent_parent.insert(key.as_str(), orig_ref);
            }
        }
    }

    for (key, n) in keys.iter().zip(nodes.iter()) {
        let k = key.as_str();
        let older_word = matches!(n.older_copy, OlderCopy::PackBlockedWord | OlderCopy::ArchiveBlockedWord);
        let older_damaged = n.older_copy == OlderCopy::PackDamaged;
        if (mode.exclude && (n.leak != LeakPlace::None || older_word))
            || (mode.is_guarded() && (n.damaged || older_damaged))
            || (mode.judges_copies() && older_damaged)
        {
            hidden_hard.insert(k);
        }

        let folder_bad =
            |f: FolderKind| (mode.only_under && !f.is_under_open()) || (mode.strict && !f.exists_on_disk());
        let mut rule_bad = folder_bad(n.folder);
        if n.older_copy == OlderCopy::PackForbiddenFolder && mode.only_under {
            rule_bad = true;
        }
        if n.t3_thread.is_some() && mode.is_guarded() {
            rule_bad |= folder_bad(n.t3_folder);
        }

        if mode.strict && n.origin.is_some() && !n.origin_exists {
            rule_bad = true;
        }

        if mode.only_login {
            let has_origin = n.origin_key().is_some_and(|o| by_key.contains_key(o.as_str()));
            let has_t3_login = n.t3_thread.is_some() && n.t3_login != LoginKind::Unknown;
            let own_bad = n.login == LoginKind::Forbidden
                || (n.login == LoginKind::Unknown && !has_t3_login && !(n.kind == NodeKind::Subagent && has_origin));
            let t3_bad = n.t3_thread.is_some() && n.t3_login != LoginKind::Allowed;
            if own_bad || t3_bad {
                rule_bad = true;
            }
        }

        if rule_bad {
            hidden_rule.insert(k);
        }

        if mode.no_subagents && n.kind == NodeKind::Subagent {
            hidden_mild.insert(k);
        }
    }

    if !mode.is_guarded() {
        return keys
            .iter()
            .filter(|k| {
                let s = k.as_str();
                !hidden_hard.contains(s) && !hidden_rule.contains(s) && !hidden_mild.contains(s)
            })
            .cloned()
            .collect();
    }

    // Rule 1: hard hides propagate bidirectionally across the entire connected family.
    let mut hard_closed = hidden_hard.clone();
    let mut q: VecDeque<&str> = hidden_hard.into_iter().collect();
    while let Some(cur) = q.pop_front() {
        for &nbr in undirected.get(cur).into_iter().flatten() {
            if hard_closed.insert(nbr) {
                q.push_back(nbr);
            }
        }
    }

    // Rule 2: folder/origin/login hides propagate downward to children, and upward to
    // subagent parents when `--hide-parents` is set.
    let mut rule_closed = hidden_rule.clone();
    let mut q: VecDeque<&str> = hidden_rule.into_iter().collect();
    while let Some(cur) = q.pop_front() {
        for &ch in children.get(cur).into_iter().flatten() {
            if rule_closed.insert(ch) {
                q.push_back(ch);
            }
        }
        if mode.hide_parents
            && let Some(&p) = subagent_parent.get(cur)
            && rule_closed.insert(p)
        {
            q.push_back(p);
        }
    }

    // Rule 3: `--no-subagents` propagates downward only, never upward to parents.
    let mut mild_closed = hidden_mild.clone();
    let mut q: VecDeque<&str> = hidden_mild.into_iter().collect();
    while let Some(cur) = q.pop_front() {
        for &ch in children.get(cur).into_iter().flatten() {
            if mild_closed.insert(ch) {
                q.push_back(ch);
            }
        }
    }

    keys.iter()
        .filter(|k| {
            let s = k.as_str();
            !hard_closed.contains(s) && !rule_closed.contains(s) && !mild_closed.contains(s)
        })
        .cloned()
        .collect()
}

/// Apply one random escape layer to a random subset of characters in `text`.
/// Returns `(escaped_text, layer_tag)`.
fn apply_escape_layer(rng: &mut Rng, text: &str) -> (String, &'static str) {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return (String::new(), "empty");
    }
    let layer = rng.usize(8);
    // Pick a random subset rate (between 20% and 70% of eligible characters, at least 1).
    let rate = 20 + rng.usize(51);
    let upper_hex = rng.chance(1, 2);

    match layer {
        // 0: URL percent-encoding (%XX / %xx) on a random subset of characters (all UTF-8 bytes of each chosen char).
        0 => {
            let mut out = String::with_capacity(text.len() * 2);
            let mut changed = false;
            let mut buf = [0u8; 4];
            for (i, &c) in chars.iter().enumerate() {
                let must = !changed && i + 1 == chars.len();
                if must
                    || c == '%' && !rng.is_sloppy
                    || !c.is_ascii_alphanumeric() && rng.chance(70, 100)
                    || rng.usize(100) < rate
                {
                    for &b in c.encode_utf8(&mut buf).as_bytes() {
                        if upper_hex {
                            out.push_str(&format!("%{b:02X}"));
                        } else {
                            out.push_str(&format!("%{b:02x}"));
                        }
                    }
                    changed = true;
                } else {
                    out.push(c);
                }
            }
            (out, "url")
        }
        // 1: HTML decimal numeric entity (&#NNN;), with optional leading zeros and
        // optional omitted semicolon where HTML5 allows it (next char is not a digit).
        1 => {
            let mut out = String::with_capacity(text.len() * 2);
            let mut changed = false;
            let mut omitted_semi = false;
            for (i, &c) in chars.iter().enumerate() {
                let must = !changed && i + 1 == chars.len();
                if must || c == '&' || rng.usize(100) < rate {
                    let zeros = if rng.chance(1, 5) { "000" } else { "" };
                    let next_is_digit = chars.get(i + 1).is_some_and(|c| c.is_ascii_digit() || *c == ';');
                    let omit = !next_is_digit && rng.chance(1, 4);
                    if omit {
                        out.push_str(&format!("&#{zeros}{}", u32::from(c)));
                        omitted_semi = true;
                    } else {
                        out.push_str(&format!("&#{zeros}{};", u32::from(c)));
                    }
                    changed = true;
                } else {
                    out.push(c);
                }
            }
            (out, if omitted_semi { "html_dec_nosemi" } else { "html_dec" })
        }
        // 2: HTML hexadecimal numeric entity (&#xHH; / &#XHH;), upper/lower hex,
        // with optional omitted semicolon when next char is not a hex digit.
        2 => {
            let mut out = String::with_capacity(text.len() * 2);
            let mut changed = false;
            let mut omitted_semi = false;
            let x_char = if rng.chance(1, 2) { 'x' } else { 'X' };
            for (i, &c) in chars.iter().enumerate() {
                let must = !changed && i + 1 == chars.len();
                if must || c == '&' || rng.usize(100) < rate {
                    let next_is_hex = chars.get(i + 1).is_some_and(|c| c.is_ascii_hexdigit() || *c == ';');
                    let omit = !next_is_hex && rng.chance(1, 4);
                    let code = u32::from(c);
                    let digits = if upper_hex { format!("{code:X}") } else { format!("{code:x}") };
                    if omit {
                        out.push_str(&format!("&#{x_char}{digits}"));
                        omitted_semi = true;
                    } else {
                        out.push_str(&format!("&#{x_char}{digits};"));
                    }
                    changed = true;
                } else {
                    out.push(c);
                }
            }
            (out, if omitted_semi { "html_hex_nosemi" } else { "html_hex" })
        }
        // 3: HTML named entities (&amp;, &percnt;, &num;, &semi;, &bsol;, &sol;, &quot;, &nbsp;, &uacute;)
        // including legacy semicolon-less forms (&amp, &nbsp, &quot, &uacute) where HTML5 permits.
        3 => {
            let mut out = String::with_capacity(text.len() * 2);
            let mut used_punct_named = false;
            let mut used_nosemi_named = false;
            for (i, &c) in chars.iter().enumerate() {
                let next_is_alnum = chars.get(i + 1).is_some_and(|c| c.is_ascii_alphanumeric() || *c == ';');
                let replaced = match c {
                    '&' => {
                        if !next_is_alnum && rng.chance(1, 4) {
                            used_nosemi_named = true;
                            Some("&amp")
                        } else {
                            Some("&amp;")
                        }
                    }
                    '%' if rng.chance(70, 100) => {
                        used_punct_named = true;
                        Some("&percnt;")
                    }
                    '#' if rng.chance(70, 100) => {
                        used_punct_named = true;
                        Some("&num;")
                    }
                    ';' if rng.chance(70, 100) => {
                        used_punct_named = true;
                        Some("&semi;")
                    }
                    '\\' if rng.chance(70, 100) => {
                        used_punct_named = true;
                        Some("&bsol;")
                    }
                    '/' if rng.chance(70, 100) => {
                        used_punct_named = true;
                        Some("&sol;")
                    }
                    '"' if rng.chance(70, 100) => {
                        if !next_is_alnum && rng.chance(1, 4) {
                            used_nosemi_named = true;
                            Some("&quot")
                        } else {
                            Some("&quot;")
                        }
                    }
                    ' ' if rng.chance(50, 100) => {
                        if !next_is_alnum && rng.chance(1, 4) {
                            used_nosemi_named = true;
                            Some("&nbsp")
                        } else {
                            Some("&nbsp;")
                        }
                    }
                    'ú' if rng.chance(30, 100) => {
                        if !next_is_alnum && rng.chance(1, 4) {
                            used_nosemi_named = true;
                            Some("&uacute")
                        } else {
                            Some("&uacute;")
                        }
                    }
                    _ => None,
                };
                match replaced {
                    Some(ent) => out.push_str(ent),
                    None => out.push(c),
                }
            }
            let tag = if used_punct_named {
                "html_named_punct"
            } else if used_nosemi_named {
                "html_named_nosemi"
            } else {
                "html_named"
            };
            (out, tag)
        }
        // 4: JSON \uXXXX escapes on a random subset of BMP chars (upper or lower hex).
        4 => {
            let mut out = String::with_capacity(text.len() * 2);
            let mut changed = false;
            for (i, &c) in chars.iter().enumerate() {
                let code = u32::from(c);
                let must = !changed && i + 1 == chars.len();
                if code <= 0xffff
                    && (must
                        || c == '\\' && !rng.is_sloppy
                        || matches!(c, '%' | '&' | '/') && rng.chance(70, 100)
                        || rng.usize(100) < rate)
                {
                    if upper_hex {
                        out.push_str(&format!("\\u{code:04X}"));
                    } else {
                        out.push_str(&format!("\\u{code:04x}"));
                    }
                    changed = true;
                } else {
                    out.push(c);
                }
            }
            (out, "json_u")
        }
        // 5: \xXX escapes on a random subset of ASCII chars (upper or lower hex).
        5 => {
            let mut out = String::with_capacity(text.len() * 2);
            let mut changed = false;
            for (i, &c) in chars.iter().enumerate() {
                let code = u32::from(c);
                let must = !changed && i + 1 == chars.len();
                if code <= 0x7f
                    && (must
                        || c == '\\' && !rng.is_sloppy
                        || matches!(c, '%' | '&' | '/') && rng.chance(70, 100)
                        || rng.usize(100) < rate)
                {
                    if upper_hex {
                        out.push_str(&format!("\\x{code:02X}"));
                    } else {
                        out.push_str(&format!("\\x{code:02x}"));
                    }
                    changed = true;
                } else {
                    out.push(c);
                }
            }
            (out, "hex_x")
        }
        // 6: JSON string escaping: double backslashes (`\` -> `\\`), escape quotes (`"` -> `\"`)
        // and optionally escape slashes (`/` -> `\/`).
        6 => {
            let escape_slash = rng.chance(70, 100);
            let mut out = String::with_capacity(text.len() + 16);
            let mut doubled_bs = false;
            let mut escaped_slash = false;
            for c in chars {
                match c {
                    '\\' => {
                        out.push_str("\\\\");
                        doubled_bs = true;
                    }
                    '"' => out.push_str("\\\""),
                    '/' if escape_slash => {
                        out.push_str("\\/");
                        escaped_slash = true;
                    }
                    _ => out.push(c),
                }
            }
            let tag = if doubled_bs {
                "json_bs_double"
            } else if escaped_slash {
                "json_slash"
            } else {
                "json_str"
            };
            (out, tag)
        }
        // 7: Re-encode existing `%` -> `%25` or `&` -> `&amp;` (nested link/HTML pass).
        _ => {
            if rng.chance(1, 2) && text.contains('%') {
                (text.replace('%', "%25"), "url_pct")
            } else if text.contains('&') {
                (text.replace('&', "&amp;"), "html_amp")
            } else {
                let mut out = String::with_capacity(text.len() * 2);
                for c in chars {
                    if (c == '%' && !rng.is_sloppy || rng.usize(100) < rate) && c.is_ascii() {
                        out.push_str(&format!("%{:02X}", c as u8));
                    } else {
                        out.push(c);
                    }
                }
                (out, "url")
            }
        }
    }
}

/// Generate a random obfuscated blocked word or pattern with depth 1..=8.
fn random_blocked_payload(rng: &mut Rng) -> (LeakTarget, String, Vec<&'static str>) {
    let target = *rng.pick(&[LeakTarget::Word, LeakTarget::Word, LeakTarget::SlashPattern, LeakTarget::CodePattern]);
    let mut text = match target {
        LeakTarget::Word => {
            let variants = [
                "Juniper Bay",
                "JUNIPER-BAY",
                "juniper_bay",
                "Júniper Bay",
                "Ju\u{0301}niper Bay",
                "J\u{200b}u\u{200c}niper\u{feff}Bay",
                "Juniper\u{00a0}Bay",
                "Juniper\u{3000}Bay",
                "\u{ff2a}\u{ff55}\u{ff4e}\u{ff49}\u{ff50}\u{ff45}\u{ff52} \u{ff22}\u{ff41}\u{ff59}",
                "Ⓙⓤⓝⓘⓟⓔⓡ 𝐁𝐚𝐲",
            ];
            (*rng.pick(&variants)).to_owned()
        }
        LeakTarget::SlashPattern => {
            let variants = ["cedar/creek", "CEDAR/CREEK", "cédar/creek", "ｃｅｄａｒ/ｃｒｅｅｋ"];
            (*rng.pick(&variants)).to_owned()
        }
        LeakTarget::CodePattern => {
            let digits = 1000 + rng.usize(9000);
            format!("JB-{digits}")
        }
    };

    let depth = 1 + rng.usize(8); // 1..=8 layers
    let mut trace = Vec::with_capacity(depth);
    for _ in 0..depth {
        if text.len() > 2500 {
            break;
        }
        let (next, tag) = apply_escape_layer(rng, &text);
        if next != text {
            text = next;
            trace.push(tag);
        }
    }
    (target, text, trace)
}

/// Ordinary clean text with many backslashes, percent signs, ampersands, Windows paths,
/// regexes, URLs, and split words — none containing any blocked word or pattern.
fn random_clean_payload(rng: &mut Rng) -> String {
    let clean = [
        "a quiet harbor note",
        r"Windows path C:\Users\new\tab\repo\build\file.txt and D:\\work\\notes\\run.bat",
        r#"code: printf("%s\t%d\n", "\\usr\\local\\bin"); re = r"\b\d+\s+\w+\/\d+""#,
        "url: https://example.com/search?a=1&b=2&pct=50%20off&path=alpha%2Fbeta&ref=ok",
        r#"json: {"path":"a\/b\/c","note":"5 &lt; 10 &amp; 20% done","esc":"\\n\\t\\r"}"#,
        "only juniper here without the other word, and only cedar without the creek",
        "only bay here without the first word, and objbytes is not a code",
        "unicode cafe\u{0301} and \u{ff28}\u{ff45}\u{ff4c}\u{ff4c}\u{ff4f} with %20 and &nbsp;",
    ];
    (*rng.pick(&clean)).to_owned()
}

fn generate_store(rng: &mut Rng, trial: usize, count: usize) -> Vec<NodeSpec> {
    let mut nodes: Vec<NodeSpec> = Vec::with_capacity(count);
    let tools = [Tool::Claude, Tool::Claude, Tool::Codex, Tool::Pi, Tool::Qwen];
    let folders = [
        FolderKind::Open,
        FolderKind::Open,
        FolderKind::Open,
        FolderKind::OpenViaSymlink,
        FolderKind::OpenDotDot,
        FolderKind::OpenTrailingSlash,
        FolderKind::OpenUpperCase,
        FolderKind::Secret,
        FolderKind::SecretViaSymlink,
        FolderKind::SecretDotDot,
        FolderKind::Gone,
        FolderKind::BrokenSymlink,
        FolderKind::Missing,
    ];
    let logins = [LoginKind::Allowed, LoginKind::Allowed, LoginKind::Forbidden, LoginKind::Unknown];

    for i in 0..count {
        let tool = if i == 0 || rng.chance(1, 2) {
            *rng.pick(&tools)
        } else {
            // Pick a tool already present so subagents/forks can attach to same-tool parents.
            rng.pick(&nodes).tool
        };

        let same_tool: Vec<&NodeSpec> = nodes.iter().filter(|n| n.tool == tool).collect();
        let mut kind = if i == 0 || same_tool.is_empty() {
            NodeKind::Normal
        } else if tool.supports_subagents() && rng.chance(35, 100) {
            NodeKind::Subagent
        } else if rng.chance(35, 100) {
            NodeKind::Fork
        } else {
            NodeKind::Normal
        };

        let (origin, origin_exists) = match kind {
            NodeKind::Normal => (None, true),
            NodeKind::Subagent => {
                if rng.chance(12, 100) {
                    (Some(format!("00000000-0000-4000-8000-999999{:06}", i)), false)
                } else {
                    // Allow subagent-of-subagent naturally!
                    let p = rng.pick(&same_tool);
                    (Some(p.id.clone()), true)
                }
            }
            NodeKind::Fork => {
                if rng.chance(12, 100) {
                    (Some(format!("00000000-0000-4000-8000-888888{:06}", i)), false)
                } else {
                    let p = rng.pick(&same_tool);
                    (Some(p.id.clone()), true)
                }
            }
        };

        if !tool.supports_subagents() && kind == NodeKind::Subagent {
            kind = NodeKind::Normal;
        }

        let id = match tool {
            Tool::Codex => format!("00000000-0000-4000-8000-{:06}{:06}", trial % 1_000_000, i),
            Tool::Claude | Tool::Qwen if kind == NodeKind::Subagent => format!("agent-s{i}"),
            _ => format!("s{i}"),
        };

        // Keep root clean frequently so subagents/forks/escapes exercise propagation rules.
        let (folder, login, leak, damaged) = if i == 0 && rng.chance(1, 2) {
            (FolderKind::Open, LoginKind::Allowed, LeakPlace::None, false)
        } else {
            let folder = *rng.pick(&folders);
            let login = *rng.pick(&logins);
            let leak = if rng.chance(35, 100) {
                *rng.pick(&[LeakPlace::VisibleMessage, LeakPlace::ToolText, LeakPlace::Title])
            } else {
                LeakPlace::None
            };
            let damaged = rng.chance(8, 100);
            (folder, login, leak, damaged)
        };

        let (payload, escape_trace) = if leak != LeakPlace::None {
            let (_t, p, tr) = random_blocked_payload(rng);
            (p, tr)
        } else {
            (random_clean_payload(rng), Vec::new())
        };

        let (t3_thread, t3_login, t3_folder) =
            if i > 0 && kind == NodeKind::Normal && tool.supports_t3() && rng.chance(1, 5) {
                (
                    Some(format!("t{i}")),
                    *rng.pick(&[LoginKind::Allowed, LoginKind::Allowed, LoginKind::Forbidden]),
                    *rng.pick(&[FolderKind::Open, FolderKind::Open, FolderKind::Secret]),
                )
            } else {
                (None, LoginKind::Allowed, FolderKind::Open)
            };

        let (older_copy, older_payload) = if kind != NodeKind::Subagent && n_can_pack(tool) && rng.chance(1, 5) {
            let oc = if tool == Tool::Claude {
                *rng.pick(&[
                    OlderCopy::PackClean,
                    OlderCopy::PackBlockedWord,
                    OlderCopy::PackForbiddenFolder,
                    OlderCopy::PackDamaged,
                    OlderCopy::ArchiveClean,
                    OlderCopy::ArchiveBlockedWord,
                ])
            } else {
                *rng.pick(&[OlderCopy::ArchiveClean, OlderCopy::ArchiveBlockedWord])
            };
            let op = if matches!(oc, OlderCopy::PackBlockedWord | OlderCopy::ArchiveBlockedWord) {
                random_blocked_payload(rng).1
            } else {
                random_clean_payload(rng)
            };
            (oc, op)
        } else {
            (OlderCopy::None, String::new())
        };

        nodes.push(NodeSpec {
            tool,
            id,
            kind,
            origin,
            origin_exists,
            folder,
            login,
            leak,
            escape_trace,
            payload,
            damaged,
            older_copy,
            older_payload,
            t3_thread,
            t3_login,
            t3_folder,
        });
    }
    nodes
}

fn n_can_pack(tool: Tool) -> bool {
    matches!(tool, Tool::Claude | Tool::Codex)
}

struct BuiltStore {
    home: Home,
    open_dir: String,
    list_file: String,
    login_file: String,
    has_t3: bool,
    has_packs: bool,
    has_arch: bool,
}

fn materialize(nodes: &[NodeSpec], only_keys: Option<&BTreeSet<String>>) -> BuiltStore {
    let home = Home::new();
    std::fs::create_dir_all(home.path("open/sub")).unwrap();
    std::fs::create_dir_all(home.path("secret/deep")).unwrap();
    std::fs::create_dir_all(home.path(".claude/projects/p")).unwrap();
    std::fs::create_dir_all(home.path(".codex/sessions/2030/01/02")).unwrap();
    std::fs::create_dir_all(home.path(".pi/agent/sessions")).unwrap();
    std::fs::create_dir_all(home.path(".qwen/projects/-work/chats")).unwrap();

    let base = home.dir.path().canonicalize().unwrap();
    let open = base.join("open");
    let secret = base.join("secret");
    symlink(&open, base.join("link-to-open")).unwrap();
    symlink(&secret, open.join("link-to-secret")).unwrap();
    symlink(base.join("does-not-exist"), open.join("broken-link")).unwrap();

    let folder_str = |k: FolderKind| -> Option<String> {
        match k {
            FolderKind::Open => Some(open.display().to_string()),
            FolderKind::OpenViaSymlink => Some(base.join("link-to-open").display().to_string()),
            FolderKind::OpenDotDot => Some(format!("{}/sub/..", open.display())),
            FolderKind::OpenTrailingSlash => Some(format!("{}/", open.display())),
            FolderKind::OpenUpperCase => Some(format!("{}/OPEN", base.display())),
            FolderKind::Secret => Some(secret.display().to_string()),
            FolderKind::SecretViaSymlink => Some(open.join("link-to-secret").display().to_string()),
            FolderKind::SecretDotDot => Some(format!("{}/../secret", open.display())),
            FolderKind::Gone => Some(base.join("gone-dir").display().to_string()),
            FolderKind::BrokenSymlink => Some(open.join("broken-link").display().to_string()),
            FolderKind::Missing => None,
        }
    };

    let has_t3 = nodes.iter().any(|n| n.t3_thread.is_some());
    let db = if has_t3 {
        let db = whole_t3(&home, "human");
        db.execute_batch(
            "delete from orchestration_v2_projection_threads;
             delete from orchestration_v2_projection_messages;
             delete from orchestration_v2_projection_provider_threads;
             delete from projection_projects;",
        )
        .unwrap();
        db.execute("insert into projection_projects values('open', ?1)", [open.to_str().unwrap()]).unwrap();
        db.execute("insert into projection_projects values('secret', ?1)", [secret.to_str().unwrap()]).unwrap();
        Some(db)
    } else {
        None
    };

    let mut login_lines = String::new();
    for n in nodes {
        let key = n.key();
        if let Some(keep) = only_keys
            && !keep.contains(&key)
        {
            continue;
        }
        let cwd = folder_str(n.folder);
        let msg_text = if n.leak == LeakPlace::VisibleMessage {
            format!("a lantern near {}", n.payload)
        } else if n.leak == LeakPlace::None {
            format!("a lantern {}", n.payload)
        } else {
            "a lantern".to_owned()
        };

        match n.tool {
            Tool::Claude => {
                let mut line: Value =
                    serde_json::from_str(claude(cwd.as_deref().unwrap_or(""), &[&msg_text]).trim()).unwrap();
                if cwd.is_none() {
                    line.as_object_mut().unwrap().remove("cwd");
                }
                match (n.kind, &n.origin) {
                    (NodeKind::Subagent, Some(p)) => line["sessionId"] = p.clone().into(),
                    (NodeKind::Fork, Some(o)) => line["forkedFrom"] = json!({"sessionId": o}),
                    _ => {}
                }
                let mut content = format!("{line}\n");
                if n.leak == LeakPlace::ToolText {
                    let mut tool = json!({
                        "type": "assistant",
                        "cwd": cwd.as_deref().unwrap_or(""),
                        "message": {"content": [{"type": "tool_use", "input": {"cmd": n.payload}}]}
                    });
                    if cwd.is_none() {
                        tool.as_object_mut().unwrap().remove("cwd");
                    }
                    content.push_str(&format!("{tool}\n"));
                }
                if n.leak == LeakPlace::Title {
                    content.push_str(&format!("{}\n", json!({"type": "ai-title", "aiTitle": n.payload})));
                }
                if n.damaged {
                    content.push_str("{cut off json line without end\n");
                }
                let rel = match (n.kind, &n.origin) {
                    (NodeKind::Subagent, Some(p)) => format!(".claude/projects/p/{p}/subagents/{}.jsonl", n.id),
                    (NodeKind::Subagent, None) => format!(".claude/projects/p/orphan/subagents/{}.jsonl", n.id),
                    _ => format!(".claude/projects/p/{}.jsonl", n.id),
                };
                home.write(&rel, &content);
                match n.older_copy {
                    OlderCopy::None => {}
                    OlderCopy::PackClean | OlderCopy::PackBlockedWord | OlderCopy::PackForbiddenFolder => {
                        let ocwd = if n.older_copy == OlderCopy::PackForbiddenFolder {
                            Some(secret.display().to_string())
                        } else {
                            cwd.clone()
                        };
                        let omsg = format!("older pack {}", n.older_payload);
                        let mut ocontent = String::new();
                        for raw in claude(ocwd.as_deref().unwrap_or(""), &[&msg_text, &omsg]).lines() {
                            let mut oline: Value = serde_json::from_str(raw).unwrap();
                            if ocwd.is_none() {
                                oline.as_object_mut().unwrap().remove("cwd");
                            }
                            if let (NodeKind::Fork, Some(o)) = (n.kind, &n.origin) {
                                oline["forkedFrom"] = json!({"sessionId": o});
                            }
                            ocontent.push_str(&format!("{oline}\n"));
                        }
                        let pack = gzip_tar(&[tar_entry(&format!("{}.jsonl", n.id), 100, ocontent.as_bytes())]);
                        home.write(&format!("packs/{}.1.tar.gz", n.id), &pack);
                    }
                    OlderCopy::PackDamaged => {
                        home.write(&format!("packs/{}.1.tar.gz", n.id), b"truncated corrupt gzip");
                    }
                    OlderCopy::ArchiveClean | OlderCopy::ArchiveBlockedWord => {
                        let omsg = format!("older archive {}", n.older_payload);
                        let mut ocontent = String::new();
                        for raw in claude(cwd.as_deref().unwrap_or(""), &[&msg_text, &omsg]).lines() {
                            let mut oline: Value = serde_json::from_str(raw).unwrap();
                            if cwd.is_none() {
                                oline.as_object_mut().unwrap().remove("cwd");
                            }
                            if let (NodeKind::Fork, Some(o)) = (n.kind, &n.origin) {
                                oline["forkedFrom"] = json!({"sessionId": o});
                            }
                            ocontent.push_str(&format!("{oline}\n"));
                        }
                        home.write(&format!("arch/{}.jsonl", n.id), ocontent);
                    }
                }
            }
            Tool::Codex => {
                let mut payload_obj = json!({"id": n.id});
                if let Some(ref c) = cwd {
                    payload_obj["cwd"] = c.clone().into();
                }
                match (n.kind, &n.origin) {
                    (NodeKind::Subagent, Some(p)) => {
                        payload_obj["source"] =
                            json!({"subagent": {"thread_spawn": {"parent_thread_id": p, "depth": 1}}});
                    }
                    (NodeKind::Fork, Some(o)) => {
                        payload_obj["source"] = "cli".into();
                        payload_obj["forked_from_id"] = o.clone().into();
                    }
                    _ => {
                        payload_obj["source"] = "cli".into();
                    }
                }
                let meta =
                    json!({"type": "session_meta", "timestamp": "2030-01-02T10:00:00.000Z", "payload": payload_obj});
                let msg = json!({
                    "type": "response_item",
                    "timestamp": "2030-01-02T10:00:01.000Z",
                    "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": msg_text}]}
                });
                let mut content = format!("{meta}\n{msg}\n");
                if n.leak == LeakPlace::ToolText {
                    let tool = json!({
                        "type": "response_item",
                        "timestamp": "2030-01-02T10:00:02.000Z",
                        "payload": {"type": "function_call_output", "output": n.payload}
                    });
                    content.push_str(&format!("{tool}\n"));
                }
                if n.leak == LeakPlace::Title {
                    let title =
                        json!({"type": "event_msg", "payload": {"type": "thread_name", "thread_name": n.payload}});
                    content.push_str(&format!("{title}\n"));
                }
                if n.damaged {
                    content.push_str("{cut off json line without end\n");
                }
                let rel = format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{}.jsonl", n.id);
                home.write(&rel, &content);
                if matches!(n.older_copy, OlderCopy::ArchiveClean | OlderCopy::ArchiveBlockedWord) {
                    let mut opayload = json!({"id": n.id, "source": "cli"});
                    if let Some(ref c) = cwd {
                        opayload["cwd"] = c.clone().into();
                    }
                    if let (NodeKind::Fork, Some(o)) = (n.kind, &n.origin) {
                        opayload["forked_from_id"] = o.clone().into();
                    }
                    let ometa =
                        json!({"type": "session_meta", "timestamp": "2030-01-01T10:00:00.000Z", "payload": opayload});
                    let omsg1 = json!({
                        "type": "response_item",
                        "timestamp": "2030-01-01T10:00:01.000Z",
                        "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": msg_text}]}
                    });
                    let omsg2 = json!({
                        "type": "response_item",
                        "timestamp": "2030-01-01T10:00:02.000Z",
                        "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": format!("older codex {}", n.older_payload)}]}
                    });
                    home.write(
                        &format!(".codex/archived_sessions/rollout-2030-01-01T10-00-00-{}.jsonl", n.id),
                        format!("{ometa}\n{omsg1}\n{omsg2}\n"),
                    );
                }
            }
            Tool::Pi => {
                let mut hdr = json!({"type": "session", "version": 3, "id": n.id});
                if let Some(ref c) = cwd {
                    hdr["cwd"] = c.clone().into();
                }
                if let (NodeKind::Fork, Some(o)) = (n.kind, &n.origin) {
                    hdr["parentSession"] = format!("/x/2030-01-02T10-00-00-000Z_{o}.jsonl").into();
                }
                let msg = json!({
                    "type": "message",
                    "timestamp": "2030-01-02T10:00:00.000Z",
                    "message": {"role": "user", "content": msg_text}
                });
                let mut content = format!("{hdr}\n{msg}\n");
                if n.leak == LeakPlace::ToolText {
                    let tool = json!({
                        "type": "message",
                        "timestamp": "2030-01-02T10:00:01.000Z",
                        "message": {"role": "assistant", "content": [{"type": "thinking", "thinking": n.payload}]}
                    });
                    content.push_str(&format!("{tool}\n"));
                }
                if n.leak == LeakPlace::Title {
                    content.push_str(&format!("{}\n", json!({"type": "session_info", "name": n.payload})));
                }
                if n.damaged {
                    content.push_str("{cut off json line without end\n");
                }
                let rel = format!(".pi/agent/sessions/2030-01-02T10-00-00-000Z_{}.jsonl", n.id);
                home.write(&rel, &content);
            }
            Tool::Qwen => {
                let session_id = match (n.kind, &n.origin) {
                    (NodeKind::Subagent, Some(p)) => p.as_str(),
                    _ => n.id.as_str(),
                };
                let mut line = json!({
                    "type": "user",
                    "sessionId": session_id,
                    "timestamp": "2030-01-02T10:00:00.000Z",
                    "message": {"parts": [{"text": msg_text}]}
                });
                if let Some(ref c) = cwd {
                    line["cwd"] = c.clone().into();
                }
                if let (NodeKind::Fork, Some(o)) = (n.kind, &n.origin) {
                    line["forkedFrom"] = json!({"sessionId": o});
                }
                let mut content = format!("{line}\n");
                if n.leak == LeakPlace::ToolText {
                    let mut tool = json!({
                        "type": "assistant",
                        "timestamp": "2030-01-02T10:00:01.000Z",
                        "message": {"parts": [{"thought": true, "text": n.payload}]}
                    });
                    if let Some(ref c) = cwd {
                        tool["cwd"] = c.clone().into();
                    }
                    content.push_str(&format!("{tool}\n"));
                }
                if n.leak == LeakPlace::Title {
                    let title = json!({
                        "type": "system",
                        "subtype": "custom_title",
                        "systemPayload": {"customTitle": n.payload}
                    });
                    content.push_str(&format!("{title}\n"));
                }
                if n.damaged {
                    content.push_str("{cut off json line without end\n");
                }
                let rel = match (n.kind, &n.origin) {
                    (NodeKind::Subagent, Some(p)) => format!(".qwen/projects/-work/subagents/{p}/{}.jsonl", n.id),
                    (NodeKind::Subagent, None) => format!(".qwen/projects/-work/subagents/orphan/{}.jsonl", n.id),
                    _ => format!(".qwen/projects/-work/chats/{}.jsonl", n.id),
                };
                home.write(&rel, &content);
            }
        }

        match n.login {
            LoginKind::Allowed => login_lines.push_str(&format!("{key} allowed@example.com\n")),
            LoginKind::Forbidden => login_lines.push_str(&format!("{key} other@example.com\n")),
            LoginKind::Unknown => {}
        }

        if let (Some(tid), Some(db)) = (&n.t3_thread, &db) {
            let proj = if n.t3_folder.is_under_open() { "open" } else { "secret" };
            let driver = if n.tool == Tool::Codex { "codex" } else { "claudeAgent" };
            db.execute(
                "insert into orchestration_v2_projection_threads values(?1, ?2, 'Thread', null, null, '{}')",
                [tid, proj],
            )
            .unwrap();
            db.execute(
                "insert into orchestration_v2_projection_messages values('m-' || ?1, ?1, 'user', '2030-01-02T10:00:00.000Z', ?2)",
                [tid, &json!({"text": "a lantern"}).to_string()],
            )
            .unwrap();
            let t3_login_str = match n.t3_login {
                LoginKind::Allowed => "allowed@example.com",
                LoginKind::Forbidden => "other@example.com",
                LoginKind::Unknown => "",
            };
            let payload = json!({
                "nativeThreadRef": {"nativeId": n.id},
                "providerInstanceId": t3_login_str
            });
            db.execute(
                "insert into orchestration_v2_projection_provider_threads values(?1, ?1, ?2, ?3)",
                [tid, driver, &payload.to_string()],
            )
            .unwrap();
        }
    }

    let has_packs = nodes.iter().any(|n| {
        only_keys.is_none_or(|k| k.contains(&n.key()))
            && n.tool == Tool::Claude
            && matches!(
                n.older_copy,
                OlderCopy::PackClean
                    | OlderCopy::PackBlockedWord
                    | OlderCopy::PackForbiddenFolder
                    | OlderCopy::PackDamaged
            )
    });
    let has_arch = nodes.iter().any(|n| {
        only_keys.is_none_or(|k| k.contains(&n.key()))
            && n.tool == Tool::Claude
            && matches!(n.older_copy, OlderCopy::ArchiveClean | OlderCopy::ArchiveBlockedWord)
    });
    let list_file = home.write("exclude.toml", EXCLUDE_RULES).display().to_string();
    let login_file = home.write("logins.txt", &login_lines).display().to_string();
    BuiltStore { home, open_dir: open.display().to_string(), list_file, login_file, has_t3, has_packs, has_arch }
}

impl BuiltStore {
    fn settings(&self, mode: Mode) -> Settings {
        let mut s = Settings::default();
        s.search.threads = 1;
        if self.has_packs {
            s.archives.push(Archive {
                path: self.home.path("packs").display().to_string(),
                source: "claude".into(),
                host: None,
                files: vec!["{name}.*.tar.gz".into()],
            });
        }
        if self.has_arch {
            s.archives.push(Archive {
                path: self.home.path("arch").display().to_string(),
                source: "claude".into(),
                host: None,
                files: vec![],
            });
        }
        let mut serve = Serve::default();
        if mode.only_under {
            serve.only_under = vec![self.open_dir.clone()];
        }
        if mode.exclude {
            serve.exclude_file = self.list_file.clone();
        }
        serve.strict = mode.strict;
        serve.hide_parents = mode.hide_parents;
        serve.subagents = !mode.no_subagents;
        if mode.only_login {
            serve.logins = vec!["allowed@example.com".into()];
            serve.login_of = LoginOf::File(self.login_file.clone());
        }
        s.serve = serve;
        if !self.has_t3 {
            s.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
        }
        s
    }

    /// Runs `threadgrep::serve::answer` in-process (zero subprocess overhead) and
    /// normalizes the temporary home path for shadow-store comparisons.
    fn ask_inproc(&self, settings: &Settings, req: &[u8]) -> (Value, bool) {
        let env = Env { home: self.home.dir.path().to_path_buf(), ..Env::default() };
        let opts = Options { allow_caller_roots: false, allow_caller_rules: false };
        let resp = serve::answer(req, settings, &opts, env);
        let ok = resp.error.is_none();
        let raw = serde_json::to_string(&resp).unwrap();
        let base = self.home.dir.path().canonicalize().unwrap().display().to_string();
        let dir = self.home.dir.path().display().to_string();
        let text = raw.replace(&base, "HOME").replace(&dir, "HOME");
        (serde_json::from_str(&text).unwrap(), ok)
    }
}

fn search_req() -> Vec<u8> {
    json!({
        "version": 1,
        "search": {
            "queries": ["lantern"],
            "limit": 100,
            "subagents": true,
            "hidden": true
        }
    })
    .to_string()
    .into_bytes()
}

fn show_req(reference: &str) -> Vec<u8> {
    json!({
        "version": 1,
        "show": {
            "ref": reference,
            "before": 20,
            "after": 20,
            "hidden": true
        }
    })
    .to_string()
    .into_bytes()
}

fn native_refs(v: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for c in v["search"]["conversations"].as_array().unwrap_or_else(|| panic!("{v:#}")) {
        for field in [c["ref"].as_str()]
            .into_iter()
            .flatten()
            .chain(c["also"].as_array().into_iter().flatten().filter_map(Value::as_str))
        {
            if !field.starts_with("t3code:") {
                out.insert(field.to_owned());
            }
        }
    }
    out
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or(default)
}

fn base_seed() -> u64 {
    if let Ok(val) = std::env::var("THREADGREP_SAFETY_SEED") {
        if let Some(hex) = val.strip_prefix("0x").or_else(|| val.strip_prefix("0X"))
            && let Ok(n) = u64::from_str_radix(hex, 16)
        {
            return n;
        }
        if let Ok(n) = val.parse::<u64>() {
            return n;
        }
    }
    0x5AFE_7765_0000_2026
}

fn report_mode() -> bool {
    std::env::var("THREADGREP_SAFETY_REPORT").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// The conversations that belong together with this one.
fn family_of<'a>(nodes: &'a [NodeSpec], one: &NodeSpec) -> Vec<&'a NodeSpec> {
    let mut keys = BTreeSet::from([one.key()]);
    loop {
        let before = keys.len();
        for (key, origin) in nodes.iter().filter_map(|n| Some((n.key(), n.origin_key()?))) {
            if keys.contains(&key) || keys.contains(&origin) {
                keys.extend([key, origin]);
            }
        }
        if keys.len() == before {
            return nodes.iter().filter(|n| keys.contains(&n.key())).collect();
        }
    }
}

/// Classify a failure for multi-seed reporting without masking unknown bugs.
/// `refused` is a visible conversation that `show` did not return.
fn classify_failure(
    refused: Option<&NodeSpec>,
    nodes: &[NodeSpec],
    mode: Mode,
    got: &BTreeSet<String>,
    expected: &BTreeSet<String>,
) -> &'static str {
    if let Some(refused) = refused {
        if !mode.is_guarded() && family_of(nodes, refused).iter().any(|n| n.damaged) {
            return "Finding 5 (Medium): folder-only show refuses damaged-line conversation";
        }
        return "UNKNOWN: show refused visible conversation";
    }
    // Check leaks (returned in `got` but not in `expected`).
    let leaked: Vec<&NodeSpec> =
        nodes.iter().filter(|n| got.contains(&n.key()) && !expected.contains(&n.key())).collect();
    if !leaked.is_empty() {
        // Only a name in the family of each one that leaked can explain it.
        let has_trace = |tag: &str| {
            let is_named = |n: &&NodeSpec| n.leak != LeakPlace::None && n.escape_trace.contains(&tag);
            mode.exclude && leaked.iter().all(|l| family_of(nodes, l).iter().any(is_named))
        };
        if has_trace("json_bs_double") || has_trace("json_slash") {
            return "Finding 1 (High): JSON backslash-doubling / slash escape bypass";
        }
        if has_trace("html_named_punct") {
            return "Finding 2 (High): HTML5 named punctuation entity bypass";
        }
        if has_trace("html_dec_nosemi") || has_trace("html_hex_nosemi") || has_trace("html_named_nosemi") {
            return "Finding 6 (High): semicolon-less HTML entity bypass";
        }
        return "UNKNOWN LEAK (investigate!)";
    }
    // Check over-hiding (in `expected` but missing from `got`).
    let missing: Vec<&NodeSpec> =
        nodes.iter().filter(|n| expected.contains(&n.key()) && !got.contains(&n.key())).collect();
    if !missing.is_empty() {
        let has_nested_subagent = missing.iter().all(|m| {
            family_of(nodes, m).iter().any(|n| {
                n.kind == NodeKind::Subagent
                    && n.origin_key()
                        .is_some_and(|o| nodes.iter().any(|p| p.key() == o && p.kind == NodeKind::Subagent))
            })
        });
        if mode.no_subagents && mode.hide_parents && has_nested_subagent {
            return "Finding 3 (Medium): nested subagent under --no-subagents --hide-parents hides visible parent";
        }
        let pi_or_qwen_absent_origin = missing.iter().all(|n| {
            matches!(n.tool, Tool::Pi | Tool::Qwen)
                && n.origin.is_some()
                && !n.origin_exists
                && nodes.iter().any(|other| other.tool == n.tool && other.damaged)
        });
        if pi_or_qwen_absent_origin {
            return "Finding 7 (Low): unrelated damaged Pi/Qwen file hides visible fork with deleted origin";
        }
        return "UNKNOWN OVER-HIDING (investigate!)";
    }
    "UNKNOWN MISMATCH"
}

struct FailureInfo {
    category: &'static str,
    seed: u64,
    store_index: usize,
    detail: String,
}

/// Core randomized differential test across Claude, Codex, Pi, Qwen and T3 Code.
#[test]
fn random_stores_match_independent_reference_judge() {
    run_stores(false);
}

/// The known limit that docs/security.md names: encoders that do not escape their own
/// sign. No decoder can read all that they write, so about 1 of 700 stores fails.
/// `THREADGREP_SAFETY_STORES=6000 THREADGREP_SAFETY_REPORT=1` measures it.
#[test]
#[ignore = "a known limit: an encoder that leaves its own sign raw can destroy the name"]
fn random_stores_with_encoders_that_break_their_own_rules() {
    run_stores(true);
}

fn run_stores(is_sloppy: bool) {
    let total = env_usize("THREADGREP_SAFETY_STORES", 200);
    let num_seeds = env_usize("THREADGREP_SAFETY_SEEDS", 5).min(total);
    let seed0 = base_seed();
    let report = report_mode();
    let mut modes = vec![
        Mode::strictest(),
        Mode {
            only_under: true,
            exclude: false,
            strict: true,
            hide_parents: true,
            no_subagents: true,
            only_login: true,
        },
        Mode {
            only_under: true,
            exclude: true,
            strict: false,
            hide_parents: false,
            no_subagents: false,
            only_login: false,
        },
        Mode {
            only_under: true,
            exclude: true,
            strict: true,
            hide_parents: false,
            no_subagents: false,
            only_login: true,
        },
        Mode {
            only_under: true,
            exclude: false,
            strict: false,
            hide_parents: false,
            no_subagents: false,
            only_login: false,
        },
    ];
    // Every option alone and in pairs: a rule must not need a stricter one beside it.
    for one in 0..6 {
        modes.extend((one..6).map(|two| Mode::of(1 << one | 1 << two)));
    }
    if is_sloppy {
        // The limit is one of the list, so without a list it cannot show.
        modes.retain(|mode| mode.exclude);
    }
    let req = search_req();

    // Build work items: (global_store_idx, seed, local_trial).
    let per_seed = total.div_ceil(num_seeds);
    let mut work: Vec<(usize, u64, usize)> = Vec::with_capacity(total);
    for s in 0..num_seeds {
        let seed = seed0.wrapping_add((s as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        for t in 0..per_seed {
            if work.len() >= total {
                break;
            }
            work.push((work.len(), seed, t));
        }
    }

    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let stop_early = AtomicBool::new(false);
    let failures: Mutex<Vec<FailureInfo>> = Mutex::new(Vec::new());
    let workers = env_usize("THREADGREP_SAFETY_WORKERS", 4).min(work.len()).max(1);
    let started = std::time::Instant::now();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while !stop_early.load(Ordering::Relaxed) {
                    let pos = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(&(global_idx, seed, local_trial)) = work.get(pos) else { break };
                    let store_seed = seed ^ ((local_trial as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
                    let mut rng = Rng { is_sloppy, ..Rng::new(store_seed) };
                    let mode = modes[global_idx % modes.len()];
                    let count = 4 + rng.usize(4); // 4..=7 conversations per store
                    let nodes = generate_store(&mut rng, global_idx, count);
                    let expected = reference_judge(&nodes, mode);

                    let full = materialize(&nodes, None);
                    let settings = full.settings(mode);
                    let (ans, ok) = full.ask_inproc(&settings, &req);
                    if !ok {
                        let mut f = failures.lock().unwrap();
                        f.push(FailureInfo {
                            category: "UNKNOWN: search returned error",
                            seed: store_seed,
                            store_index: global_idx,
                            detail: format!("seed=0x{store_seed:016x} store={global_idx} mode={mode:?} error={ans:#}"),
                        });
                        if !report {
                            stop_early.store(true, Ordering::Relaxed);
                        }
                        continue;
                    }

                    let got = native_refs(&ans);
                    if got != expected {
                        let cat = classify_failure(None, &nodes, mode, &got, &expected);
                        let mut f = failures.lock().unwrap();
                        f.push(FailureInfo {
                            category: cat,
                            seed: store_seed,
                            store_index: global_idx,
                            detail: format!(
                                "seed=0x{store_seed:016x} store={global_idx} mode={mode:?} got={got:?} expected={expected:?}\nnodes={nodes:#?}"
                            ),
                        });
                        if !report {
                            stop_early.store(true, Ordering::Relaxed);
                        }
                        continue;
                    }

                    // Check `show` for one visible and one hidden conversation (plus nonexistent baseline).
                    let (missing_ans, _) = full.ask_inproc(&settings, &show_req("claude:nonexistent-99999"));
                    let mut show_failed = false;
                    for n in &nodes {
                        let key = n.key();
                        let (sv, sok) = full.ask_inproc(&settings, &show_req(&key));
                        if expected.contains(&key) {
                            if !sok {
                                let cat = classify_failure(Some(n), &nodes, mode, &got, &expected);
                                let mut f = failures.lock().unwrap();
                                f.push(FailureInfo {
                                    category: cat,
                                    seed: store_seed,
                                    store_index: global_idx,
                                    detail: format!(
                                        "seed=0x{store_seed:016x} store={global_idx} mode={mode:?} visible {key} refused by show: {sv:#}"
                                    ),
                                });
                                if !report {
                                    stop_early.store(true, Ordering::Relaxed);
                                }
                                show_failed = true;
                                break;
                            }
                        } else if sok || sv != missing_ans {
                            let mut f = failures.lock().unwrap();
                            f.push(FailureInfo {
                                category: "UNKNOWN: hidden conversation leaked or differed in show",
                                seed: store_seed,
                                store_index: global_idx,
                                detail: format!(
                                    "seed=0x{store_seed:016x} store={global_idx} mode={mode:?} hidden {key} show={sv:#} baseline={missing_ans:#}"
                                ),
                            });
                            if !report {
                                stop_early.store(true, Ordering::Relaxed);
                            }
                            show_failed = true;
                            break;
                        }
                    }
                    if show_failed {
                        continue;
                    }

                    // In guarded modes without T3 links, verify shadow-store indistinguishability.
                    if mode.is_guarded() && !full.has_t3 && global_idx.is_multiple_of(3) {
                        let shadow = materialize(&nodes, Some(&expected));
                        let shadow_settings = shadow.settings(mode);
                        let (shadow_ans, shadow_ok) = shadow.ask_inproc(&shadow_settings, &req);
                        if !shadow_ok || ans != shadow_ans {
                            let mut f = failures.lock().unwrap();
                            f.push(FailureInfo {
                                category: "UNKNOWN: shadow store answer mismatch",
                                seed: store_seed,
                                store_index: global_idx,
                                detail: format!(
                                    "seed=0x{store_seed:016x} store={global_idx} mode={mode:?}\nfull={ans:#}\nshadow={shadow_ans:#}"
                                ),
                            });
                            if !report {
                                stop_early.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                }
            });
        }
    });

    let mut all_failures = failures.into_inner().unwrap();
    all_failures.sort_by_key(|f| f.store_index);
    let elapsed = started.elapsed();

    if report {
        let mut by_cat: BTreeMap<&'static str, (usize, usize, u64, String)> = BTreeMap::new();
        for f in &all_failures {
            by_cat
                .entry(f.category)
                .and_modify(|e| e.0 += 1)
                .or_insert_with(|| (1, f.store_index, f.seed, f.detail.clone()));
        }
        eprintln!("\n=== SAFETY GENERATOR REPORT ===");
        eprintln!(
            "Stores run: {total} across {num_seeds} seeds in {:.2}s (base seed 0x{seed0:016x})",
            elapsed.as_secs_f64()
        );
        eprintln!("Total failing stores: {}", all_failures.len());
        for (cat, (count, first_idx, first_seed, _)) in &by_cat {
            eprintln!("  [{count:4} hits | first at store #{first_idx:4} | seed=0x{first_seed:016x}] {cat}");
        }
        for (cat, (_, _, _, detail)) in &by_cat {
            if cat.starts_with("UNKNOWN") {
                eprintln!("\n--- UNKNOWN FAILURE SAMPLE ({cat}) ---\n{detail}");
            }
        }
        eprintln!("===============================\n");
    }

    if let Some(first) = all_failures.first() {
        panic!(
            "safety generator found {} failing store(s) out of {total} (first: {} at store #{} seed=0x{:016x}):\n{}",
            all_failures.len(),
            first.category,
            first.store_index,
            first.seed,
            first.detail
        );
    }
}

/// Threads of T3 Code whose rows in another table name them in any form that a database
/// allows. SQLite judges which rows belong to a thread, asked for each one alone. Many
/// threads at once are read in another way than a few, so the size of a family matters.
#[test]
fn random_forms_of_an_id_in_a_database_match_sqlite() {
    use rusqlite::types::Value as Stored;
    const TYPES: [&str; 8] =
        ["TEXT", "INTEGER", "REAL", "NUMERIC", "BLOB", "", "TEXT COLLATE NOCASE", "TEXT COLLATE RTRIM"];
    let stores = env_usize("THREADGREP_SAFETY_STORES", 200).div_ceil(5);
    let mut hidden = 0;
    for store in 0..stores {
        let seed = base_seed() ^ (store as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let mut rng = Rng::new(seed);
        let home = Home::new();
        let mut db = whole_t3(&home, "human");
        let all = db.transaction().unwrap();
        all.execute_batch(
            "delete from orchestration_v2_projection_threads; delete from orchestration_v2_projection_messages;
             delete from orchestration_v2_projection_provider_threads;",
        )
        .unwrap();
        let count = [1, 5, 31, 32, 33, 35, 70][rng.usize(7)];
        // The last one is alone, and a rule for the others says nothing about it.
        let ids: Vec<String> = (0..=count)
            .map(|i| match rng.usize(6) {
                0 => format!("{i:06}"),
                1 => format!(" {i}"),
                2 => format!("{i} "),
                3 => format!("90071992547409{i:03}"),
                4 => format!("{i}.0"),
                _ => format!("Thread-{i}"),
            })
            .collect();
        for (i, id) in ids.iter().enumerate() {
            let origin =
                if i == 0 || i == count { json!({}) } else { json!({"forkedFrom": {"threadId": ids[rng.usize(i)]}}) };
            let sql = "insert into orchestration_v2_projection_threads values(?1, 'p1', 'Thread', null, null, ?2)";
            all.execute(sql, [id, &origin.to_string()]).unwrap();
            let sql = "insert into orchestration_v2_projection_messages values(?1, ?2, 'user', '2030-01-02T10:00:00.000Z', '{\"text\":\"a lantern\"}')";
            all.execute(sql, [&format!("m-{i}"), id]).unwrap();
        }
        let kind = TYPES[rng.usize(TYPES.len())];
        all.execute_batch(&format!("create table extra_events(thread_id {kind}, note TEXT)")).unwrap();
        for note in ["a harbour", "for Juniper Bay"] {
            let at = rng.usize(count + 1);
            let id = &ids[at];
            let number = id.trim().parse::<f64>().unwrap_or(at as f64);
            let stored = match rng.usize(6) {
                0 => Stored::Integer(number as i64),
                1 => Stored::Real(number),
                2 => Stored::Blob(id.clone().into_bytes()),
                3 => Stored::Text(id.to_uppercase()),
                4 => Stored::Text(id.trim().to_owned()),
                _ => Stored::Text(id.clone()),
            };
            all.execute("insert into extra_events values(?1, ?2)", (stored, note)).unwrap();
        }
        let sql = "select exists(select 1 from extra_events where thread_id = ?1 and note like '%Juniper%')";
        let is_named: Vec<bool> = ids.iter().map(|id| all.query_row(sql, [id], |r| r.get(0)).unwrap()).collect();
        all.commit().unwrap();
        let is_hidden = is_named[..count].contains(&true);
        hidden += usize::from(is_hidden);
        let mut expected = BTreeSet::new();
        expected.extend(ids[..count].iter().filter(|_| !is_hidden).map(|id| format!("t3code:{id}")));
        expected.extend(ids[count..].iter().filter(|_| !is_named[count]).map(|id| format!("t3code:{id}")));

        let list = home.write("list.toml", EXCLUDE_RULES).display().to_string();
        let request = json!({"version": 1, "search": {"queries": ["lantern"], "limit": 100, "subagents": true}});
        let (v, code) = home.serve(&["--exclude-file", &list], request.to_string().as_bytes());
        assert_eq!(code, 0, "{v:#}");
        let found = v["search"]["conversations"].as_array().unwrap();
        let got: BTreeSet<String> = found.iter().map(|c| c["ref"].as_str().unwrap().to_owned()).collect();
        assert_eq!(got, expected, "seed=0x{seed:016x} store={store} threads={count} type={kind:?}");
    }
    assert!(stores < 20 || hidden > 0 && hidden < stores, "{hidden} of {stores}: a check that cannot fail");
}

/// Tests split names (across messages, across JSON fields, and across text blocks of one message).
#[test]
fn split_names_and_multi_block_messages() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    home.claude("split-msg", &open_str, &["a lantern near Juniper", "Bay is calm"]);
    let two_fields = format!(
        "{}{}\n",
        claude(&open_str, &["a lantern"]),
        json!({"type": "assistant", "cwd": open_str, "message": {"content": [{"type": "tool_use", "input": {"a": "Juniper", "b": "Bay"}}]}}),
    );
    home.write(".claude/projects/p/split-json.jsonl", two_fields);
    let multi_block = json!({
        "type": "assistant",
        "cwd": open_str,
        "timestamp": "2030-01-02T10:00:00.000Z",
        "message": {"role": "assistant", "content": [
            {"type": "text", "text": "a lantern near Juniper"},
            {"type": "text", "text": "Bay"}
        ]}
    });
    home.write(".claude/projects/p/multi-block.jsonl", format!("{multi_block}\n"));

    let (v, code) = home.serve(
        &["--only-under", &open_str, "--exclude-file", &list, "--strict", "--set", "sources.t3code.enabled=false"],
        &search_req(),
    );
    assert_eq!(code, 0, "{v:#}");
    let got = native_refs(&v);
    assert!(got.contains("claude:split-msg"), "split across messages should stay visible: {got:?}");
    assert!(got.contains("claude:split-json"), "split across JSON fields should stay visible: {got:?}");
    assert!(!got.contains("claude:multi-block"), "split across text blocks of same message must be hidden: {got:?}");
}

/// Tests empty, unreadable, huge-line, and truncated files in strict mode.
#[test]
fn damaged_empty_huge_and_unreadable_files_never_leak() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    home.claude("ok", &open_str, &["a lantern"]);
    home.write(".claude/projects/p/empty.jsonl", "");
    home.write(".claude/projects/p/cutoff.jsonl", format!("{}not valid json", claude(&open_str, &["a lantern"])));
    let big_line = format!(
        "{}{}\n",
        claude(&open_str, &["a lantern"]),
        json!({"type": "user", "cwd": open_str, "message": {"role": "user", "content": [{"type": "text", "text": "x".repeat(1_200_000)}]}})
    );
    home.write(".claude/projects/p/huge.jsonl", big_line);
    let unreadable = home.write(".claude/projects/p/unreadable.jsonl", claude(&open_str, &["a lantern"]));
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

    let (v, code) = home.serve(
        &[
            "--only-under",
            &open_str,
            "--exclude-file",
            &list,
            "--strict",
            "--set",
            "limits.line_mb=1",
            "--set",
            "sources.t3code.enabled=false",
        ],
        &search_req(),
    );
    let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644));
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(native_refs(&v), BTreeSet::from(["claude:ok".to_owned()]));
}

/// Tests cache invalidation on file, rule, and login changes, damaged cache, and concurrent requests.
#[test]
fn cache_handles_changes_damage_and_concurrency() {
    let home = Home::new();
    let open = home.path("open");
    let secret = home.path("secret");
    std::fs::create_dir_all(&open).unwrap();
    std::fs::create_dir_all(&secret).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let secret_str = secret.canonicalize().unwrap().display().to_string();
    let cache_dir = home.path("cache");
    let cache_arg = format!("serve.cache={}", cache_dir.display());
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();
    let logins = home.write("logins.txt", "claude:ok allowed\nclaude:s2 allowed\n").display().to_string();

    home.claude("ok", &open_str, &["a lantern"]);
    let s2_path = home.claude("s2", &open_str, &["a lantern"]);
    std::thread::sleep(std::time::Duration::from_millis(2100));

    let base_args = vec![
        "--set",
        &cache_arg,
        "--only-under",
        &open_str,
        "--exclude-file",
        &list,
        "--only-login",
        "allowed",
        "--login-of",
        &logins,
        "--strict",
        "--set",
        "sources.t3code.enabled=false",
    ];
    let (v, code) = home.serve(&base_args, &search_req());
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(native_refs(&v), BTreeSet::from(["claude:ok".into(), "claude:s2".into()]));
    assert!(cache_dir.join("facts.json").exists(), "cache should be populated");

    let home_path = home.dir.path().to_path_buf();
    let args_owned: Vec<String> = base_args.iter().map(|s| (*s).to_owned()).collect();
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let hp = home_path.clone();
            let ao = args_owned.clone();
            std::thread::spawn(move || {
                let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_threadgrep"));
                cmd.env_clear()
                    .env("HOME", &hp)
                    .env("PATH", std::env::var_os("PATH").unwrap())
                    .args(["serve", "--home", hp.to_str().unwrap()])
                    .args(&ao)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                let mut child = cmd.spawn().unwrap();
                use std::io::Write;
                child.stdin.take().unwrap().write_all(&search_req()).unwrap();
                let out = child.wait_with_output().unwrap();
                assert_eq!(out.status.code(), Some(0));
                serde_json::from_slice::<Value>(&out.stdout).unwrap()
            })
        })
        .collect();
    for h in handles {
        let v = h.join().unwrap();
        assert_eq!(native_refs(&v), BTreeSet::from(["claude:ok".into(), "claude:s2".into()]));
    }

    std::fs::write(&logins, "claude:ok allowed\nclaude:s2 other\n").unwrap();
    let (v, code) = home.serve(&base_args, &search_req());
    assert_eq!(code, 0);
    assert_eq!(native_refs(&v), BTreeSet::from(["claude:ok".into()]));
    std::fs::write(&logins, "claude:ok allowed\nclaude:s2 allowed\n").unwrap();

    std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\", \"lantern\"]\n").unwrap();
    let (v, code) = home.serve(&base_args, &search_req());
    assert_eq!(code, 0);
    assert!(native_refs(&v).is_empty());
    std::fs::write(&list, "[[terms]]\nwords = [\"Juniper Bay\"]\n").unwrap();

    std::fs::write(&s2_path, claude(&secret_str, &["a lantern"])).unwrap();
    let (v, code) = home.serve(&base_args, &search_req());
    assert_eq!(code, 0);
    assert_eq!(native_refs(&v), BTreeSet::from(["claude:ok".into()]));

    std::fs::write(cache_dir.join("facts.json"), b"{corrupt cache").unwrap();
    let (v, code) = home.serve(&base_args, &search_req());
    assert_eq!(code, 0);
    assert_eq!(native_refs(&v), BTreeSet::from(["claude:ok".into()]));
}

/// Tests unknown protocol fields at every level and caller-rules enforcement.
#[test]
fn unknown_protocol_fields_and_caller_rules_are_enforced() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    home.claude("ok", &open_str, &["a lantern"]);
    home.claude("bay", &open_str, &["a lantern in Juniper Bay"]);

    let bad_requests = [
        json!({"version": 1, "unknown_top": true, "search": {"queries": ["lantern"]}}),
        json!({"version": 1, "search": {"queries": ["lantern"], "unknown_search": 1}}),
        json!({"version": 1, "search": {"queries": ["lantern"], "scoring": {"unknown_score": 1.0}}}),
        json!({"version": 1, "search": {"queries": ["lantern"], "language": {"unknown_lang": true}}}),
        json!({"version": 1, "show": {"ref": "claude:ok", "unknown_show": true}}),
        json!({"version": 1, "search": {"queries": ["lantern"], "archives": [{"path": "/x", "source": "claude", "extra": 1}]}}),
    ];
    for req in bad_requests {
        let (v, code) = home
            .serve(&["--only-under", &open_str, "--set", "sources.t3code.enabled=false"], req.to_string().as_bytes());
        assert_eq!(code, 2, "unknown field should be refused: {req} -> {v:#}");
        assert_eq!(v["error"]["code"], "bad_request", "{req} -> {v:#}");
    }

    let with_rules = json!({
        "version": 1,
        "rules": "[[terms]]\nwords = [\"Juniper Bay\"]\n",
        "search": {"queries": ["lantern"], "limit": 100}
    })
    .to_string()
    .into_bytes();
    let (v, code) = home.serve(&["--only-under", &open_str, "--set", "sources.t3code.enabled=false"], &with_rules);
    assert_eq!((code, v["error"]["code"].as_str()), (2, Some("refused")));

    let (v, code) = home.serve(
        &["--only-under", &open_str, "--allow-caller-rules", "--set", "sources.t3code.enabled=false"],
        &with_rules,
    );
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(native_refs(&v), BTreeSet::from(["claude:ok".into()]));
}

/// Tests files changing concurrently during a request: never leaks a newly-blocked file.
#[test]
fn file_changing_during_request_never_leaks_blocked_content() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list = home.write("list.toml", "[[terms]]\nwords = [\"Juniper Bay\"]\n").display().to_string();

    home.claude("ok", &open_str, &["a lantern"]);
    let flip_path: PathBuf = home.claude("flip", &open_str, &["a lantern"]);
    let clean = claude(&open_str, &["a lantern"]);
    let dirty = claude(&open_str, &["a lantern", "Juniper Bay"]);

    let stop = Arc::new(AtomicBool::new(false));
    let stop_w = stop.clone();
    let p_w = flip_path.clone();
    let writer = std::thread::spawn(move || {
        let mut i = 0usize;
        while !stop_w.load(Ordering::Relaxed) {
            let content = if i.is_multiple_of(2) { &dirty } else { &clean };
            let _ = std::fs::write(&p_w, content);
            i += 1;
        }
    });

    for _ in 0..8 {
        let (v, code) = home.serve(
            &["--only-under", &open_str, "--exclude-file", &list, "--strict", "--set", "sources.t3code.enabled=false"],
            &search_req(),
        );
        assert_eq!(code, 0, "{v:#}");
        assert!(!v.to_string().to_lowercase().contains("juniper bay"), "leaked during concurrent write: {v:#}");
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
}

/// Compares `search` and `show` for every single serve rule alone (9 rules) and
/// every pair of rules (36 pairs = 45 configurations total). Catches mismatches
/// like `--hide-parents` alone skipping `show` checks.
#[test]
fn search_and_show_agree_for_every_single_rule_and_pair() {
    let home = Home::new();
    let open = home.path("open");
    let secret = home.path("secret");
    std::fs::create_dir_all(&open).unwrap();
    std::fs::create_dir_all(&secret).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let secret_str = secret.canonicalize().unwrap().display().to_string();

    // 1. Clean visible session in open/
    home.claude("ok", &open_str, &["a lantern"]);
    // 2. Session in secret/
    home.claude("sec", &secret_str, &["a lantern"]);
    // 3. Session with missing folder
    let mut no_cwd: Value = serde_json::from_str(claude(&open_str, &["a lantern"]).trim()).unwrap();
    no_cwd.as_object_mut().unwrap().remove("cwd");
    home.write(".claude/projects/p/nocwd.jsonl", format!("{no_cwd}\n"));
    // 4. Session with blocked word in tool text
    let tool = format!(
        "{}{}\n",
        claude(&open_str, &["a lantern"]),
        json!({"type": "assistant", "cwd": open_str, "message": {"content": [{"type": "tool_use", "input": {"cmd": "Juniper Bay"}}]}}),
    );
    home.write(".claude/projects/p/blocked.jsonl", tool);
    // 5. Parent in open/ with a damaged subagent
    home.claude("parent-dmg", &open_str, &["a lantern"]);
    home.write(".claude/projects/p/parent-dmg/subagents/agent-dmg.jsonl", "{\"type\n");
    // 6. Parent in open/ with a subagent in secret/
    home.claude("parent-sec", &open_str, &["a lantern"]);
    let mut sub_sec: Value = serde_json::from_str(claude(&secret_str, &["a lantern"]).trim()).unwrap();
    sub_sec["sessionId"] = "parent-sec".into();
    home.write(".claude/projects/p/parent-sec/subagents/agent-sec.jsonl", format!("{sub_sec}\n"));
    // 7. Parent in open/ with a clean subagent in open/
    home.claude("parent-ok", &open_str, &["a lantern"]);
    let mut sub_ok: Value = serde_json::from_str(claude(&open_str, &["a lantern"]).trim()).unwrap();
    sub_ok["sessionId"] = "parent-ok".into();
    home.write(".claude/projects/p/parent-ok/subagents/agent-ok.jsonl", format!("{sub_ok}\n"));
    // 8. Codex session in open/ (tests --only-source)
    let codex_id = "00000000-0000-4000-8000-000000000099";
    let codex_body = format!(
        "{}\n{}\n",
        json!({"type": "session_meta", "timestamp": "2030-01-02T10:00:00.000Z", "payload": {"id": codex_id, "cwd": open_str, "source": "cli"}}),
        json!({"type": "response_item", "timestamp": "2030-01-02T10:00:01.000Z", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "a lantern"}]}}),
    );
    home.write(&format!(".codex/sessions/2030/01/02/rollout-2030-01-02T10-00-00-{codex_id}.jsonl"), codex_body);

    let list_file = home.write("exclude.toml", EXCLUDE_RULES).display().to_string();
    let login_file = home
        .write(
            "logins.txt",
            format!(
                "claude:ok allowed@example.com\n\
                 claude:sec allowed@example.com\n\
                 claude:nocwd allowed@example.com\n\
                 claude:blocked allowed@example.com\n\
                 claude:parent-dmg allowed@example.com\n\
                 claude:parent-sec allowed@example.com\n\
                 claude:parent-ok allowed@example.com\n\
                 claude:agent-ok allowed@example.com\n\
                 claude:agent-sec other@example.com\n\
                 codex:{codex_id} allowed@example.com\n"
            ),
        )
        .display()
        .to_string();

    let all_refs = [
        "claude:ok",
        "claude:sec",
        "claude:nocwd",
        "claude:blocked",
        "claude:parent-dmg",
        "claude:parent-sec",
        "claude:parent-ok",
        "claude:agent-ok",
        "claude:agent-sec",
        &format!("codex:{codex_id}"),
    ];

    #[derive(Clone, Copy, Debug)]
    enum Rule {
        OnlyUnder,
        OnlySource,
        NoArchive,
        NoHidden,
        Exclude,
        Strict,
        NoSubagents,
        HideParents,
        OnlyLogin,
    }
    let rules = [
        Rule::OnlyUnder,
        Rule::OnlySource,
        Rule::NoArchive,
        Rule::NoHidden,
        Rule::Exclude,
        Rule::Strict,
        Rule::NoSubagents,
        Rule::HideParents,
        Rule::OnlyLogin,
    ];

    let apply_rule = |serve: &mut Serve, r: Rule| match r {
        Rule::OnlyUnder => serve.only_under = vec![open_str.clone()],
        Rule::OnlySource => serve.sources = vec!["claude".into()],
        Rule::NoArchive => serve.archive = false,
        Rule::NoHidden => serve.hidden = false,
        Rule::Exclude => serve.exclude_file = list_file.clone(),
        Rule::Strict => serve.strict = true,
        Rule::NoSubagents => serve.subagents = false,
        Rule::HideParents => serve.hide_parents = true,
        Rule::OnlyLogin => {
            serve.logins = vec!["allowed@example.com".into()];
            serve.login_of = LoginOf::File(login_file.clone());
        }
    };

    // Build all 9 singles + all 36 pairs = 45 rule sets.
    let mut configs: Vec<Vec<Rule>> = rules.iter().map(|&r| vec![r]).collect();
    for i in 0..rules.len() {
        for j in (i + 1)..rules.len() {
            configs.push(vec![rules[i], rules[j]]);
        }
    }

    let req = search_req();
    let env_base = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    for cfg in configs {
        let mut settings = Settings::default();
        settings.search.threads = 2;
        settings.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
        for &r in &cfg {
            apply_rule(&mut settings.serve, r);
        }
        let sresp = serve::answer(&req, &settings, &opts, env_base.clone());
        assert!(sresp.error.is_none(), "config {cfg:?} search failed: {:?}", sresp.error);
        let sjson = serde_json::to_value(&sresp).unwrap();
        let found = native_refs(&sjson);

        let baseline = serve::answer(&show_req("claude:nonexistent-99999"), &settings, &opts, env_base.clone());
        assert!(baseline.error.is_some());

        for &r in &all_refs {
            let show_resp = serve::answer(&show_req(r), &settings, &opts, env_base.clone());
            let shown = show_resp.error.is_none();
            assert_eq!(
                shown,
                found.contains(r),
                "config {cfg:?}: search/show mismatch for {r}! search_found={found:?}, show_resp={show_resp:?}"
            );
            if !shown {
                assert_eq!(
                    show_resp.error, baseline.error,
                    "config {cfg:?}: hidden {r} show error differs from nonexistent"
                );
            }
        }
    }
}

/// Attacks the new `readings()` engine:
/// 1. >64 readings hides the conversation and finishes fast even on a 512 KB hostile text.
/// 2. Names and patterns cut apart by mixed escapes are still hidden.
/// 3. Measures how much ordinary harmless text with `\`, `%`, `&` triggers the 64-reading cap.
#[test]
fn hostile_reading_limit_dos_and_cut_apart_escapes() {
    let home = Home::new();
    let open = home.path("open");
    std::fs::create_dir_all(&open).unwrap();
    let open_str = open.canonicalize().unwrap().display().to_string();
    let list_file = home.write("exclude.toml", EXCLUDE_RULES).display().to_string();

    // 1. Hostile 512 KB text designed to trigger maximum ambiguity branching (`>64` readings).
    let hostile = format!(
        "a lantern {} {}",
        r"\\u00252525252525252525252525252525252525252525252525252525252525252525252525252525252525252525252525252525252525252525252525252525252520 &amp#38; \\x25",
        "x".repeat(512 * 1024),
    );
    home.claude("hostile-big", &open_str, &[&hostile]);

    // 2. Names and patterns cut apart by other escapes (including `&uacute;` for `ú`).
    let cut_cases = [
        ("cut-url-json", r"a lantern J%\u00375niper Bay"),
        ("cut-html-json", r"a lantern J&#\u003117;niper Bay"),
        ("cut-uacute", "a lantern J&uacute;niper Bay"),
        ("cut-pattern-u", r"a lantern cedar\u002fcreek"),
        ("cut-pattern-slash", r"a lantern cedar\/creek"),
        ("cut-code-pattern", r"a lantern JB-\u0031\u003234"),
    ];
    for (id, text) in cut_cases {
        home.claude(id, &open_str, &[text]);
    }

    // 3. Harmless ordinary text with backslashes, `%`, and `&` must stay visible.
    let ordinary =
        r"a lantern C:\Users\new\tab\repo https://example.com/?a=1&b=2&c=%20&copy=1 \\server\\share &amp;nbsp;";
    home.claude("ordinary", &open_str, &[ordinary]);
    // Also probe how many nested benign escapes (e.g. `\\` + `%25` + `&amp;` + `&amp=1`)
    // it takes to hit MAX_READINGS = 64 on harmless text.
    let probe_a = r"a lantern \\\\server\\share https://example.com/?a=1&amp=2&x=%2520 &amp;nbsp;";
    let probe_b = r"a lantern \\\\\\\\server\\share https://example.com/?a=1&amp=2&x=%252520 &amp;amp;nbsp;";
    home.claude("probe-a", &open_str, &[probe_a]);
    home.claude("probe-b", &open_str, &[probe_b]);

    let mut settings = Settings::default();
    settings.search.threads = 2;
    settings.sources.insert("t3code".into(), Source { enabled: false, ..Source::default() });
    settings.serve.only_under = vec![open_str.clone()];
    settings.serve.exclude_file = list_file;
    settings.serve.strict = true;

    let env = Env { home: home.dir.path().to_path_buf(), ..Env::default() };
    let opts = Options { allow_caller_roots: false, allow_caller_rules: false };

    let start = std::time::Instant::now();
    let resp = serve::answer(&search_req(), &settings, &opts, env);
    let elapsed = start.elapsed();
    assert!(resp.error.is_none(), "{:?}", resp.error);
    // A slow computer needs 6 seconds. Without the limit, a fast one needs more than 18.
    assert!(elapsed.as_secs_f64() < 15.0, "512 KB hostile ambiguous text took too long: {elapsed:?}");
    let found = native_refs(&serde_json::to_value(&resp).unwrap());
    assert_eq!(
        found,
        BTreeSet::from(["claude:ordinary".to_owned(), "claude:probe-a".to_owned()]),
        "hostile >64-reading or cut-apart escape leaked, or ordinary text was over-hidden: {found:?} (elapsed {elapsed:?})"
    );
}

/// Runs `serve` as a real subprocess and returns `(exit_code, raw_stdout_bytes)`.
fn run_serve_bin(bin: &std::path::Path, home: &std::path::Path, args: &[String], req: &[u8]) -> (i32, Vec<u8>) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(bin)
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(req);
    let _ = stdin.write_all(b"\n");
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), out.stdout)
}

/// The answer without the field `parent_mark`, and otherwise each byte as it is. Only a found
/// subagent may have it, once and behind its `mark`. Anywhere else it stays, so that the
/// comparison fails.
fn without_parent_mark(answer: &[u8]) -> Vec<u8> {
    const FIELD: &str = ",\"parent_mark\":\"";
    let mut text = String::from_utf8(answer.to_vec()).unwrap();
    let all: Value = serde_json::from_str(&text).unwrap_or_default();
    let lists = ["conversations", "weak"].map(|name| all["search"][name].as_array().cloned().unwrap_or_default());
    for row in lists.iter().flatten().filter(|row| row["subagent"] == true) {
        let (Some(mark), Some(parent)) = (row["mark"].as_str(), row["parent_mark"].as_str()) else { continue };
        assert!(parent.len() == 16 && parent.bytes().all(|b| b.is_ascii_hexdigit()), "{parent}");
        // From its reference on, a row has no other row before its mark.
        let start = text.find(&format!("{{\"ref\":{},\"source\"", row["ref"])).unwrap();
        let own = format!("\"mark\":\"{mark}\"{FIELD}{parent}\"");
        let Some(at) = text[start..].find("\"mark\":").map(|at| start + at) else { continue };
        if text[at..].starts_with(&own) {
            text.replace_range(at..at + own.len(), &format!("\"mark\":\"{mark}\""));
        }
    }
    text.into_bytes()
}

#[test]
fn only_one_parent_mark_of_a_subagent_is_left_out() {
    let answer = |subagent: bool, own: &str, elsewhere: &str| {
        let row = |id: &str, subagent: bool, own: &str| {
            format!(
                "{{\"ref\":\"claude:{id}\",\"source\":\"claude\",\"subagent\":{subagent},\"score\":0.5,\
                 \"mark\":\"0123456789abcdef\"{own},\"also\":[],\"hits\":[]}}"
            )
        };
        let rows = [row("agent-x", subagent, own), row("agent-y", true, "")].join(",");
        format!("{{\"version\":1,\"search\":{{\"conversations\":[{rows}]{elsewhere}}}}}")
    };
    let clean = |text: String| String::from_utf8(without_parent_mark(text.as_bytes())).unwrap();
    let one = ",\"parent_mark\":\"fedcba9876543210\"";
    let without = answer(true, "", "");
    assert_eq!(clean(without.clone()), without);
    assert_eq!(clean(answer(true, one, "")), without);
    assert_ne!(clean(answer(true, &one.repeat(2), "")), without, "twice");
    assert_ne!(clean(answer(false, one, "")), answer(false, "", ""), "no subagent");
    assert_ne!(clean(answer(true, "", one)), without, "in another place");
    assert_ne!(clean(answer(true, one, one)), without, "and in another place");
}

/// Runs the generated-store parity harness: compares cold/warm `serve.cache`
/// against uncached output, and when `ref_bin` is given, compares byte for byte
/// against that reference binary.
fn run_byte_for_byte_parity(ref_bin: Option<&std::path::Path>) {
    let cur_bin = PathBuf::from(env!("CARGO_BIN_EXE_threadgrep"));
    let total = env_usize("THREADGREP_PARITY_STORES", if ref_bin.is_some() { 1000 } else { 15 });
    let num_seeds = env_usize("THREADGREP_PARITY_SEEDS", 5).min(total).max(1);
    let workers = env_usize("THREADGREP_SAFETY_WORKERS", 4).min(total).max(1);
    let seed0 = base_seed() ^ 0xA5A5_5A5A_1234_5678;

    let modes = [
        Mode::strictest(),
        Mode {
            only_under: true,
            exclude: true,
            strict: false,
            hide_parents: true,
            no_subagents: true,
            only_login: false,
        },
        Mode {
            only_under: true,
            exclude: true,
            strict: true,
            hide_parents: false,
            no_subagents: false,
            only_login: true,
        },
        Mode {
            only_under: true,
            exclude: false,
            strict: true,
            hide_parents: true,
            no_subagents: true,
            only_login: true,
        },
        // Lone rules (each rule active by itself).
        Mode {
            only_under: false,
            exclude: false,
            strict: false,
            hide_parents: true,
            no_subagents: false,
            only_login: false,
        },
        Mode {
            only_under: false,
            exclude: false,
            strict: false,
            hide_parents: false,
            no_subagents: false,
            only_login: true,
        },
        Mode {
            only_under: false,
            exclude: true,
            strict: false,
            hide_parents: false,
            no_subagents: false,
            only_login: false,
        },
        Mode {
            only_under: false,
            exclude: false,
            strict: false,
            hide_parents: false,
            no_subagents: true,
            only_login: false,
        },
        Mode {
            only_under: true,
            exclude: false,
            strict: false,
            hide_parents: false,
            no_subagents: false,
            only_login: false,
        },
    ];

    let per_seed = total.div_ceil(num_seeds);
    let mut work: Vec<(usize, u64, usize)> = Vec::with_capacity(total);
    for s in 0..num_seeds {
        let seed = seed0.wrapping_add((s as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        for t in 0..per_seed {
            if work.len() >= total {
                break;
            }
            work.push((work.len(), seed, t));
        }
    }

    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let failures: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let known_ref_int_id_leaks = std::sync::atomic::AtomicUsize::new(0);
    let stop_early = AtomicBool::new(false);
    let total_reqs = std::sync::atomic::AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while !stop_early.load(Ordering::Relaxed) {
                    let pos = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(&(global_idx, seed, local_trial)) = work.get(pos) else { break };
                    let store_seed = seed ^ ((local_trial as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
                    let mut rng = Rng::new(store_seed);
                    let mode = modes[global_idx % modes.len()];
                    let count = 4 + rng.usize(4);
                    let nodes = generate_store(&mut rng, global_idx, count);
                    let built = materialize(&nodes, None);
                    let home = built.home.dir.path();

                    // Randomly augment with a .tar.gz pack (including older state + subagent)
                    let mut archive_toml = String::new();
                    if rng.chance(1, 3)
                        && let Some(cl) = nodes.iter().find(|n| n.tool == Tool::Claude && n.kind == NodeKind::Normal)
                    {
                        let pack_dir = home.join("packs");
                        std::fs::create_dir_all(&pack_dir).unwrap();
                        let hidden_in_pack = rng.chance(1, 2);
                        let text = if hidden_in_pack { "older lantern Juniper Bay" } else { "older lantern clean" };
                        let old_transcript = claude(&built.open_dir, &[text]);
                        let sub_text = if rng.chance(1, 3) { "subagent Juniper Bay" } else { "subagent clean" };
                        let sub_transcript = claude(&built.open_dir, &[sub_text]);
                        let tar = common::pack(&[
                            (&format!("{}.jsonl", cl.id), &old_transcript, 1_700_000_000),
                            (&format!("{}/subagents/agent-old.jsonl", cl.id), &sub_transcript, 1_700_000_000),
                        ]);
                        std::fs::write(pack_dir.join(format!("{}.old.tar.gz", cl.id)), tar).unwrap();
                        archive_toml = format!(
                            "\n[[archives]]\nsource = \"claude\"\npath = \"{}\"\nfiles = [\"{{name}}.*.tar.gz\"]\n",
                            pack_dir.display()
                        );
                    }

                    // Randomly augment with an older archived Codex copy
                    if rng.chance(1, 3)
                        && let Some(cx) = nodes.iter().find(|n| n.tool == Tool::Codex && n.kind == NodeKind::Normal)
                    {
                        let arch = home.join(".codex/archived_sessions");
                        std::fs::create_dir_all(&arch).unwrap();
                        let txt = if rng.chance(1, 2) { "old codex Juniper Bay" } else { "old codex clean" };
                        let line1 = json!({"type":"session_meta","timestamp":"2024-01-01T00:00:00Z","payload":{"id":cx.id,"cwd":built.open_dir}});
                        let line2 = json!({"type":"response_item","timestamp":"2024-01-01T00:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":txt}]}});
                        std::fs::write(
                            arch.join(format!("rollout-2024-01-01T00-00-00-{}.jsonl", cx.id)),
                            format!("{line1}\n{line2}\n"),
                        )
                        .unwrap();
                    }

                    // Randomly augment with a mixed inert HTML entity + %XX
                    // (`&amp; %20Bay`) with rule word `"amp Bay"`.
                    if rng.chance(1, 5) {
                        let extra_rule = format!(
                            "{}\n[[terms]]\nwords = [\"amp Bay\"]\n",
                            std::fs::read_to_string(&built.list_file).unwrap_or_default()
                        );
                        std::fs::write(&built.list_file, extra_rule).unwrap();
                        built.home.claude("mix-amp-pct", &built.open_dir, &["a lantern &amp; %20Bay"]);
                    }

                    // Randomly augment with an INTEGER-stored T3 thread_id
                    // (with 33 subagents so that the scan for 32 or more ids runs too).
                    let mut has_int_id_shape = false;
                    if built.has_t3 && rng.chance(1, 8) {
                        let db_path = home.join(".t3/userdata/statev2.sqlite");
                        if db_path.exists() {
                            let db = rusqlite::Connection::open(&db_path).unwrap();
                            db.execute_batch(
                                "CREATE TABLE IF NOT EXISTS extra_int_events (thread_id INTEGER, note TEXT);",
                            )
                            .unwrap();
                            db.execute(
                                "INSERT OR IGNORE INTO orchestration_v2_projection_threads VALUES ('012345', 'p1', 'IntRoot', null, null, '{}')",
                                [],
                            )
                            .unwrap();
                            db.execute(
                                "INSERT OR IGNORE INTO orchestration_v2_projection_messages VALUES ('m-int-0', '012345', 'user', '2030-01-02T10:00:00Z', '{\"text\":\"a lantern introot\"}')",
                                [],
                            )
                            .unwrap();
                            for s in 1..=33usize {
                                let sid = format!("intsub-{s:02}");
                                let payload = json!({"lineage": {"parentThreadId": "012345", "relationshipToParent": "subagent"}}).to_string();
                                db.execute(
                                    "INSERT OR IGNORE INTO orchestration_v2_projection_threads VALUES (?1, 'p1', 'IntSub', null, null, ?2)",
                                    [&sid, &payload],
                                )
                                .unwrap();
                                db.execute(
                                    "INSERT OR IGNORE INTO orchestration_v2_projection_messages VALUES (?1, ?2, 'user', '2030-01-02T10:01:00Z', '{\"text\":\"sub\"}')",
                                    [format!("m-int-{s}"), sid],
                                )
                                .unwrap();
                            }
                            db.execute("INSERT INTO extra_int_events VALUES ('012345', 'Juniper Bay')", []).unwrap();
                            has_int_id_shape = true;
                        }
                    }

                    let mut cfg = String::from("[search]\nthreads = 2\n");
                    if !built.has_t3 {
                        cfg.push_str("\n[sources.t3code]\nenabled = false\n");
                    }
                    cfg.push_str(&archive_toml);
                    built.home.config(&cfg);

                    let mut args = vec!["serve".into(), "--home".into(), home.to_str().unwrap().into()];
                    if mode.only_under {
                        args.extend(["--only-under".into(), built.open_dir.clone()]);
                    }
                    if mode.exclude {
                        args.extend(["--exclude-file".into(), built.list_file.clone()]);
                    }
                    if mode.strict {
                        args.push("--strict".into());
                    }
                    if mode.hide_parents {
                        args.push("--hide-parents".into());
                    }
                    if mode.no_subagents {
                        args.push("--no-subagents".into());
                    }
                    if mode.only_login {
                        args.extend([
                            "--only-login".into(),
                            "allowed@example.com".into(),
                            "--login-of".into(),
                            built.login_file.clone(),
                        ]);
                    }
                    let mut cached_args = args.clone();
                    cached_args.extend(["--set".into(), format!("serve.cache={}", home.join("cache").display())]);

                    let mut reqs: Vec<(&str, Vec<u8>)> = vec![("search", search_req())];
                    if global_idx % 2 == 0 {
                        reqs.push((
                            "search_since",
                            json!({
                                "version": 1,
                                "search": {
                                    "queries": ["lantern"],
                                    "limit": 100,
                                    "since": 1_893_000_000_000i64,
                                }
                            })
                            .to_string()
                            .into_bytes(),
                        ));
                    }
                    if let Some(first) = nodes.first() {
                        reqs.push(("show", show_req(&first.key())));
                    }

                    for (rname, req) in &reqs {
                        let (c_code, c_out) = run_serve_bin(&cur_bin, home, &args, req);
                        if let Some(ref_bin) = &ref_bin {
                            let (r_code, r_out) = run_serve_bin(ref_bin, home, &args, req);
                            // An older version does not have this field. Everything else stays the same.
                            let has_mark = String::from_utf8_lossy(&r_out).contains("\"parent_mark\":");
                            let c_out = if has_mark { c_out.clone() } else { without_parent_mark(&c_out) };
                            if (c_code, &c_out) != (r_code, &r_out) {
                                // Known bug of older versions: when `has_int_id_shape` is true and exclude rules
                                // are active, their listen_to_many (at >=32 ids) drops INTEGER-stored
                                // `012345` and shows `t3code:012345`, whereas our fix hides it.
                                // Accept ONLY that exact difference; fail on any other mismatch.
                                let cur_json: Option<Value> = serde_json::from_slice(&c_out).ok();
                                let ref_json: Option<Value> = serde_json::from_slice(&r_out).ok();
                                let all_refs = |v: &Value| -> BTreeSet<String> {
                                    v["search"]["conversations"]
                                        .as_array()
                                        .into_iter()
                                        .flatten()
                                        .filter_map(|c| c["ref"].as_str().map(str::to_owned))
                                        .collect()
                                };
                                // Its other hits keep their places. Only the scores can differ, because
                                // the hidden one counted for the weights.
                                let others = |v: &Value| -> Value {
                                    let mut v = v.clone();
                                    if let Some(all) = v["search"]["conversations"].as_array_mut() {
                                        all.retain(|c| c["ref"] != "t3code:012345");
                                        all.iter_mut().filter_map(Value::as_object_mut).for_each(|c| {
                                            c.remove("score");
                                        });
                                    }
                                    v
                                };
                                let is_known_ref_bug = has_int_id_shape
                                    && mode.exclude
                                    && c_code == 0
                                    && r_code == 0
                                    && cur_json.as_ref().zip(ref_json.as_ref()).is_some_and(|(cv, rv)| {
                                        let c_refs = all_refs(cv);
                                        let r_refs = all_refs(rv);
                                        !c_refs.contains("t3code:012345")
                                            && r_refs.contains("t3code:012345")
                                            && others(cv) == others(rv)
                                    });
                                if is_known_ref_bug {
                                    known_ref_int_id_leaks.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    failures.lock().unwrap().push(format!(
                                        "seed=0x{store_seed:016x} store={global_idx} {rname} mode={mode:?}\nref({r_code}): {}\ncur({c_code}): {}",
                                        String::from_utf8_lossy(&r_out),
                                        String::from_utf8_lossy(&c_out)
                                    ));
                                    stop_early.store(true, Ordering::Relaxed);
                                    return;
                                }
                            }
                        }
                        // Also check cold + warm cache match uncached byte for byte
                        let _ = std::fs::remove_dir_all(home.join("cache"));
                        let (c1, o1) = run_serve_bin(&cur_bin, home, &cached_args, req);
                        let (c2, o2) = run_serve_bin(&cur_bin, home, &cached_args, req);
                        if (c1, &o1) != (c_code, &c_out) || (c2, &o2) != (c_code, &c_out) {
                            failures.lock().unwrap().push(format!(
                                "cache mismatch seed=0x{store_seed:016x} store={global_idx} {rname}\nbase({c_code}): {}\ncold({c1}): {}\nwarm({c2}): {}",
                                String::from_utf8_lossy(&c_out),
                                String::from_utf8_lossy(&o1),
                                String::from_utf8_lossy(&o2)
                            ));
                            stop_early.store(true, Ordering::Relaxed);
                            return;
                        }
                        total_reqs.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });

    let failures = failures.into_inner().unwrap();
    let reqs = total_reqs.load(Ordering::Relaxed);
    let ref_int_leaks = known_ref_int_id_leaks.load(Ordering::Relaxed);
    eprintln!(
        "safety_generator parity: {total} stores across {num_seeds} seeds, {reqs} request groups, {} failures, {ref_int_leaks} known ref-only integer-id leaks (ref={})",
        failures.len(),
        ref_bin.map_or("self", |p| p.to_str().unwrap_or("?"))
    );
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn cache_matches_uncached_in_generated_stores() {
    run_byte_for_byte_parity(None);
}

/// Byte-for-byte parity test against a reference binary (`THREADGREP_REF_BIN`)
/// using the full `safety_generator` store builder augmented with `.tar.gz`
/// packs, older copies, forks, damaged files, `since` filters, `show`, and
/// cold/warm `serve.cache`. It is ignored by default, so it also needs `-- --ignored`.
#[test]
#[ignore = "needs THREADGREP_REF_BIN"]
fn byte_for_byte_parity_with_reference_binary() {
    let ref_bin = std::env::var("THREADGREP_REF_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .expect("THREADGREP_REF_BIN must be set to a reference binary");
    run_byte_for_byte_parity(Some(&ref_bin));
}
