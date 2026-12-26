//! The names that HTML has for characters, as in `&eacute;`.

use std::collections::HashMap;
use std::sync::LazyLock;

/// The table of the HTML standard. A name without `;` can also be written without it.
static NAMES: LazyLock<HashMap<&str, (String, bool)>> = LazyLock::new(|| {
    let lines = include_str!("entities.txt").lines().filter_map(|line| line.split_once(' '));
    let all = lines.map(|(name, codes)| {
        let codes = codes.split(' ').filter_map(|c| char::from_u32(u32::from_str_radix(c, 16).ok()?));
        (name.trim_end_matches(';'), (codes.collect(), !name.ends_with(';')))
    });
    all.collect()
});

/// The longest name that can be written without `;`.
const LONGEST: usize = 6;

/// What a name stands for.
pub fn named(name: &str) -> Option<&'static str> {
    NAMES.get(name).map(|(text, _)| text.as_str())
}

/// The name at the start of a text that needs no `;`, and what it stands for.
pub fn open(rest: &str) -> Option<(usize, &'static str)> {
    let len = rest.bytes().take(LONGEST).take_while(u8::is_ascii_alphanumeric).count();
    (2..=len)
        .rev()
        .find_map(|n| NAMES.get(&rest[..n]).filter(|(_, is_open)| *is_open).map(|(text, _)| (n, text.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_whole() {
        assert_eq!((NAMES.len(), NAMES.values().filter(|(_, is_open)| *is_open).count()), (2125, 106));
        assert_eq!(NAMES.iter().filter(|(_, (_, is_open))| *is_open).map(|(name, _)| name.len()).max(), Some(LONGEST));
        assert!(NAMES.values().all(|(text, _)| (1..=2).contains(&text.chars().count())));
        for (name, text) in
            [("percnt", "%"), ("num", "#"), ("semi", ";"), ("bsol", "\\"), ("Eacute", "É"), ("nbsp", "\u{a0}")]
        {
            assert_eq!(named(name), Some(text));
        }
        assert_eq!((open("amp#74;"), open("percnt4a"), open("notit;")), (Some((3, "&")), None, Some((3, "¬"))));
    }
}
