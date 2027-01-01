//! A file that should be small is read only up to a limit. What is behind a link there can have no end.

mod common;
use common::{Home, gzip};

const MORE: usize = (4 << 20) + 1;

#[test]
fn a_config_has_a_limit() {
    let home = Home::new();
    home.claude("s1", "/w/shop", &["a lantern", "ok"]);
    for (size, is_read) in [(1 << 20, true), (MORE, false)] {
        home.config(&format!("#{}\n", " ".repeat(size)));
        let run = home.run(&["lantern"]);
        assert_eq!(run.code == 0, is_read, "{size}: {run:?}");
        assert_eq!(run.err.contains("larger than 4 MB"), !is_read, "{size}: {run:?}");
        let serve = home.serve_raw(&[], br#"{"version": 1, "search": {"queries": ["lantern"]}}"#);
        assert_eq!(serve.out.contains("claude:s1"), is_read, "{size}: {serve:?}");
    }
}

/// A list of a few kilobytes can unpack to one that fills the memory.
#[test]
fn a_list_of_projects_has_a_limit() {
    for (size, is_read) in [(1 << 20, true), (MORE, false)] {
        let home = Home::new();
        home.claude("s1", "/w/shop", &["a lantern", "ok"]);
        let list = format!("{{\"projects\":[{}]}}", " ".repeat(size));
        home.write(".local/share/crush/projects.json.gz", gzip(list.as_bytes()));
        let run = home.run(&["lantern"]);
        assert!(run.out.contains("lantern"), "{run:?}");
        assert_eq!(run.err.contains("the list of projects cannot be read"), !is_read, "{size}: {run:?}");
    }
}
