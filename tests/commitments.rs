use std::fs;

use goggins::commitments::{self, Status};
use goggins::markdown::parse_date;
use tempfile::TempDir;

#[test]
fn parses_checkbox_and_milestone_lines_ignoring_fences() {
    let md = "\
# Commitments

- [ ] 2026-12-01 | due: 2026-12-20 | Ship draft
- [x] 2026-12-01 | due: 2026-12-10 | done: 2026-12-09 | Run 10k
- [~] 2026-12-01 | due: 2026-12-12 | missed: 2026-12-13 | Cold shower
* [-] Submit form | due: 2026-12-15
- [ ] Finish notes by 2026-12-29
- **By 2026-12-30**: Send applications
```md
- [ ] 2026-12-01 | due: 2026-12-02 | Inside fence
```
";
    let items = commitments::parse(md);
    assert_eq!(items.len(), 6, "{items:?}");

    assert_eq!(items[0].status, Status::Open);
    assert_eq!(items[0].created, parse_date("2026-12-01"));
    assert_eq!(items[0].due, parse_date("2026-12-20"));
    assert_eq!(items[0].text, "Ship draft");

    assert_eq!(items[1].status, Status::Kept);
    assert_eq!(items[1].closed, parse_date("2026-12-09"));
    assert_eq!(items[1].text, "Run 10k");

    assert_eq!(items[2].status, Status::Missed);
    assert_eq!(items[2].closed, parse_date("2026-12-13"));

    assert_eq!(items[3].status, Status::Missed);
    assert_eq!(items[3].due, parse_date("2026-12-15"));

    assert_eq!(items[4].status, Status::Open);
    assert_eq!(items[4].due, parse_date("2026-12-29"));

    assert_eq!(items[5].status, Status::Open);
    assert_eq!(items[5].due, parse_date("2026-12-30"));
    assert_eq!(items[5].text, "Send applications");
}

#[test]
fn computes_rates_overdue_due_soon_and_journal_streak() {
    let today = parse_date("2026-12-27").unwrap();
    let md = "\
- [ ] 2026-12-01 | due: 2026-12-20 | Overdue item
- [ ] 2026-12-01 | due: 2026-12-27 | Due today
- [ ] 2026-12-01 | due: 2027-01-03 | Due day 7
- [ ] 2026-12-01 | due: 2027-01-04 | Due day 8
- [x] 2026-11-01 | done: 2026-11-10 | Old kept
- [x] 2026-12-01 | done: 2026-12-25 | Recent kept
- [x] 2026-12-01 | done: 2026-12-24 | Recent kept 2
- [~] 2026-12-01 | missed: 2026-12-22 | Recent missed
";
    let items = commitments::parse(md);
    let journal_days = vec![
        parse_date("2026-12-26").unwrap(),
        parse_date("2026-12-25").unwrap(),
        parse_date("2026-12-24").unwrap(),
        parse_date("2026-12-20").unwrap(),
        parse_date("2026-11-20").unwrap(),
    ];
    let stats = commitments::compute(&items, &journal_days, today);

    assert_eq!(stats.total, 8);
    assert_eq!(stats.open, 4);
    assert_eq!(stats.kept, 3);
    assert_eq!(stats.missed, 1);
    assert_eq!(stats.overdue, 1);
    assert_eq!(stats.overdue_items[0].text, "Overdue item");
    assert_eq!(stats.due_within_7d.len(), 2);
    assert_eq!(stats.due_within_7d[0].text, "Due today");
    assert_eq!(stats.due_within_7d[1].text, "Due day 7");
    assert_eq!(stats.recent_kept[0].text, "Recent kept");
    assert_eq!(stats.recent_missed[0].text, "Recent missed");
    assert!((stats.completion_rate.unwrap() - 0.75).abs() < 1e-6);
    assert!((stats.rate_30d.unwrap() - (2.0 / 3.0)).abs() < 1e-6);
    assert_eq!(stats.journal_days_7d, 3);
    assert_eq!(stats.journal_days_30d, 4);
    assert_eq!(stats.journal_streak, 3);

    let text = commitments::format_stats(&stats, today);
    assert!(text.contains("3 kept | 1 missed"), "{text}");
    assert!(text.contains("Overdue item"), "{text}");
    assert!(text.contains("Recent missed"), "{text}");
}

#[test]
fn stats_for_memory_reads_files_and_handles_missing_commitments() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("journal")).unwrap();
    fs::write(dir.path().join("journal/2026-12-27.md"), "# Today\n").unwrap();
    fs::write(dir.path().join("journal/not-a-date.md"), "# Ignore\n").unwrap();
    let today = parse_date("2026-12-27").unwrap();
    let stats = commitments::stats_for_memory(dir.path(), today).unwrap();
    assert_eq!(stats.total, 0);
    assert_eq!(stats.journal_days_7d, 1);
    assert_eq!(stats.journal_streak, 1);
    assert!(stats.completion_rate.is_none());
}

#[test]
fn set_kept_closes_and_reopens_one_line_without_losing_text() {
    let md = "# C\r\n- [ ] 2026-12-01 | due: 2026-12-20 | Ship draft\r\n\
  * [ ] Finish notes by 2026-12-29\n\
- **2027-02-28 go/no-go**: Audit | decide\n\
- [~] Cold shower";
    let today = parse_date("2026-12-28").unwrap();
    let mut now = md.to_owned();
    for line in [2, 3, 4] {
        let before = commitments::parse(&now).into_iter().find(|c| c.line == line).unwrap();
        let kept = commitments::set_kept(&now, line, &before.text, true, today).unwrap();
        let item = commitments::parse(&kept).into_iter().find(|c| c.line == line).unwrap();
        assert_eq!((item.status, item.due, item.closed), (Status::Kept, before.due, Some(today)), "{kept}");
        assert_eq!(commitments::set_kept(&kept, line, &item.text, true, today).as_ref(), Some(&kept));
        let open = commitments::set_kept(&kept, line, &item.text, false, today).unwrap();
        let item = commitments::parse(&open).into_iter().find(|c| c.line == line).unwrap();
        assert_eq!((item.status, item.due, item.closed), (Status::Open, before.due, None), "{open}");
        now = open;
    }
    assert!(now.starts_with("# C\r\n- [ ] 2026-12-01 | due: 2026-12-20 | Ship draft\r\n"), "{now}");
    assert!(now.contains("**2027-02-28 go/no-go**: Audit | decide"), "{now}");
    assert!(now.ends_with("- [~] Cold shower"), "{now}");
    assert_eq!(commitments::set_kept(md, 2, "Another", true, today), None);
    assert_eq!(commitments::set_kept(md, 5, "Cold shower", true, today), None);
}
