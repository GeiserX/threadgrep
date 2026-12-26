//! Conversations that nobody searches for, built from `distractors.toml`.

use crate::prng::Prng;
use crate::topics::Thread;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Phrases {
    language: String,
    open: Vec<String>,
    answer: Vec<String>,
    reply: Vec<String>,
    long: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Theme {
    name: String,
    #[serde(default = "english")]
    language: String,
    thing: Vec<String>,
    part: Vec<String>,
    problem: Vec<String>,
    cause: Vec<String>,
    fix: Vec<String>,
    file: Vec<String>,
}

fn english() -> String {
    "en".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filler {
    phrases: Vec<Phrases>,
    theme: Vec<Theme>,
}

const DAYS: &[(&str, [&str; 5])] = &[
    ("en", ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday"]),
    ("es", ["lunes", "martes", "miércoles", "jueves", "viernes"]),
    ("fr", ["lundi", "mardi", "mercredi", "jeudi", "vendredi"]),
    ("de", ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag"]),
];
const MONTHS: &[(&str, [&str; 5])] = &[
    ("en", ["March", "May", "June", "October", "November"]),
    ("es", ["marzo", "mayo", "junio", "octubre", "noviembre"]),
    ("fr", ["mars", "mai", "juin", "octobre", "novembre"]),
    ("de", ["März", "Mai", "Juni", "Oktober", "November"]),
];

fn calendar(table: &[(&str, [&'static str; 5])], language: &str, rng: &mut Prng) -> String {
    let row = table.iter().find(|(l, _)| *l == language).map_or([""; 5], |(_, words)| *words);
    row[rng.below(row.len())].into()
}

impl Filler {
    pub fn load() -> Result<Self, String> {
        let filler: Self = toml::from_str(include_str!("../distractors.toml")).map_err(|e| e.to_string())?;
        match filler.theme.iter().find(|t| filler.phrases.iter().all(|p| p.language != t.language)) {
            Some(theme) => Err(format!("distractors.toml: no phrases for the language of {}", theme.name)),
            None => Ok(filler),
        }
    }

    pub fn thread(&self, rng: &mut Prng) -> Thread {
        let theme = &self.theme[rng.below(self.theme.len())];
        let phrases = self.phrases.iter().find(|p| p.language == theme.language).unwrap_or(&self.phrases[0]);
        // Most conversations are short. A few go on for a long time.
        let turns = if rng.once_in(8) { 8 + rng.below(20) } else { 1 + rng.below(5) };
        let mut messages = Vec::with_capacity(turns * 2);
        for turn in 0..turns {
            let asked = if turn == 0 { &phrases.open } else { &phrases.reply };
            messages.push(fill(rng.pick(asked), theme, rng));
            let mut answer = fill(rng.pick(&phrases.answer), theme, rng);
            if rng.once_in(4) {
                answer = format!("{answer}\n\n{}", fill(rng.pick(&phrases.long), theme, rng));
            }
            messages.push(answer);
        }
        let title = capital(rng.pick(&theme.problem));
        Thread { title, messages }
    }

    /// Generates `turns` pairs of unrelated filler messages (user + assistant) and a title.
    pub fn turns(&self, rng: &mut Prng, turns: usize) -> Thread {
        let theme = &self.theme[rng.below(self.theme.len())];
        let phrases = self.phrases.iter().find(|p| p.language == theme.language).unwrap_or(&self.phrases[0]);
        let mut messages = Vec::with_capacity(turns * 2);
        for turn in 0..turns {
            let asked = if turn == 0 { &phrases.open } else { &phrases.reply };
            messages.push(fill(rng.pick(asked), theme, rng));
            let mut answer = fill(rng.pick(&phrases.answer), theme, rng);
            if rng.once_in(4) {
                answer = format!("{answer}\n\n{}", fill(rng.pick(&phrases.long), theme, rng));
            }
            messages.push(answer);
        }
        let title = capital(rng.pick(&theme.problem));
        Thread { title, messages }
    }
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map(|c| c.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// The way a sentence continues after a comma. A name stays as it is.
fn small(text: &str) -> String {
    let (first, rest) = text.split_once(' ').unwrap_or((text, ""));
    let first = if first == "Redis" { first.to_owned() } else { first.to_lowercase() };
    format!("{first} {rest}")
}

fn fill(template: &str, theme: &Theme, rng: &mut Prng) -> String {
    let mut out = String::with_capacity(template.len() * 2);
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        let Some((slot, after)) = after.split_once('}') else { break };
        out.push_str(before);
        out.push_str(&match slot {
            "thing" => rng.pick(&theme.thing).to_owned(),
            "part" => rng.pick(&theme.part).to_owned(),
            "problem" => rng.pick(&theme.problem).to_owned(),
            "cause" if out.ends_with("because ") || out.ends_with(", ") => small(rng.pick(&theme.cause)),
            "cause" => rng.pick(&theme.cause).to_owned(),
            "fix" => rng.pick(&theme.fix).to_owned(),
            "file" => rng.pick(&theme.file).to_owned(),
            "n" => (2 + rng.below(60)).to_string(),
            "big" => (1000 + rng.below(90_000)).to_string(),
            "day" => calendar(DAYS, &theme.language, rng),
            "month" => calendar(MONTHS, &theme.language, rng),
            other => format!("{{{other}}}"),
        });
        rest = after;
    }
    out.push_str(rest);
    capital(&out)
}

/// Tool output, thinking and instructions: long, and never something to find.
pub fn noise(rng: &mut Prng, about: &str) -> String {
    let mut out = format!("$ rg -n \"{}\" src\n", about.split_whitespace().take(3).collect::<Vec<_>>().join(" "));
    for _ in 0..3 + rng.below(25) {
        let (a, b, n) = (rng.number(), rng.below(400), rng.below(5000));
        out.push_str(&match rng.below(4) {
            0 => format!("src/module_{b}.rs:{n}: let value_{:x} = load(&config)?;\n", a >> 48),
            1 => format!("[{:08x}] info request handled status=200 bytes={n}\n", a >> 32),
            2 => format!("    \"checksum\": \"{a:016x}\",\n"),
            _ => format!("test case_{b} ... ok ({n} ms)\n"),
        });
    }
    out
}
