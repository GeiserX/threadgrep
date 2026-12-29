//! The paired check must keep a rare hit when the visible evidence supports it.
use threadgrep::config::{RoleFilter, Settings};
use threadgrep_evals::rules;
use threadgrep_evals::topics::{Split, Suite, Thread, TopicQuery, load};

#[test]
fn pairs_keep_the_target_and_report_each_visibility_level() {
    let mut suite = load().unwrap();
    let mut t = suite.topics.remove(0);
    t.split = Split::Tune;
    t.title.clear();
    t.messages = vec!["lavender".into()];
    t.sibling = Thread { title: String::new(), messages: vec!["garden tomato".into(); 4] };
    let q = TopicQuery { topic: t.id.clone(), class: "reword".into(), query: "lavender garden tomato".into() };
    let mut distractor = t.clone();
    distractor.id = "vegetables".into();
    distractor.messages = vec!["garden tomato".into(); 4];
    distractor.sibling.messages = vec!["unrelated".into()];
    let small = Suite {
        topics: vec![t, distractor],
        topic_queries: vec![q],
        scenarios: vec![],
        none: vec![],
        none_mixed: vec![],
        none_everyday: vec![],
    };
    // The second search finds the target in the other two stores as well.
    let mut settings = Settings::default();
    settings.loose.below = 0;
    let rows = rules::run(&small, &settings, Split::Tune, 1).unwrap();
    assert_eq!(rows.len(), 3);
    for (row, percent) in rows.iter().zip([50, 90, 99]) {
        assert_eq!(row.hidden_percent, percent);
        assert_eq!(row.queries, 1);
        assert_eq!(row.lost_top5, 0);
        assert_eq!(row.local.top5, usize::from(percent == 50));
        // Only the first store also contains a match for the common words.
        assert_eq!(row.guarded.top5, usize::from(percent == 50));
        assert_eq!(row.gained_top5, 0);
    }
    assert!(rules::run(&small, &Settings::default(), Split::HeldOut, 1).unwrap().is_empty());
    // With totals, hidden conversations change the counts and nothing else.
    let mut settings = Settings::default();
    settings.serve.totals = true;
    assert_eq!(rules::run(&small, &settings, Split::Tune, 1).unwrap()[0].local.top5, 1);
    // The word is only in what the user wrote.
    settings.search.role = RoleFilter::Assistant;
    assert_eq!(rules::run(&small, &settings, Split::Tune, 1).unwrap()[0].local.top5, 0);
}
