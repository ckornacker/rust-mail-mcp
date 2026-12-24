use super::*;
use crate::{domain::Keyword, imap::quoted};
use std::{hint::black_box, time::Instant};

#[test]
fn search_escapes_text_brackets_message_ids_and_combines_keywords() {
    let q = Search {
        from: Some("Alice \"A\"".into()),
        message_id: Some("id@example.org".into()),
        keywords: vec![
            Keyword::try_from("x".to_owned()).unwrap(),
            Keyword::try_from("y".to_owned()).unwrap(),
        ],
        un_keywords: vec![
            Keyword::try_from("z".to_owned()).unwrap(),
            Keyword::try_from("w".to_owned()).unwrap(),
        ],
        ..Default::default()
    };
    let wire = q.query().unwrap();
    assert!(wire.contains("HEADER Message-ID \"<id@example.org>\""));
    assert!(wire.contains("OR KEYWORD x KEYWORD y UNKEYWORD z UNKEYWORD w"));
    assert!(wire.contains(r#"FROM "Alice \"A\"""#));
    assert!(quoted("bad\r\n").is_err());
}

#[test]
fn fallback_includes_since_excludes_before_and_matches_keywords_case_insensitively() {
    let q = Search {
        keywords: vec![Keyword::try_from("work".to_owned()).unwrap()],
        since: Some("2026-01-03".parse().unwrap()),
        before: Some("2026-01-04".parse().unwrap()),
        ..Default::default()
    };
    let msg = mail::parser()
        .parse_headers(b"Subject: one\r\n\r\n")
        .unwrap();
    for (date, keyword, matches) in [
        ("2026-01-02T23:59:59Z", "Work", false),
        ("2026-01-03T00:00:00Z", "Work", true),
        ("2026-01-03T12:00:00Z", "Other", false),
        ("2026-01-04T00:00:00Z", "Work", false),
    ] {
        let m = Summary::new(&msg, 1, vec![keyword.into()], Some(date.parse().unwrap()));
        assert_eq!(q.matches(&m), matches, "{date} {keyword}");
    }
}
#[test]
fn newest_is_by_internal_date_before_limit() {
    let mut found = Matches::default();
    let parsed = mail::parser()
        .parse_headers(b"Subject: one\r\n\r\n")
        .unwrap();
    for n in (1..=1001).rev() {
        let date = DateTime::from_timestamp(i64::from(1001 - n), 0);
        found
            .add(Summary::new(&parsed, n, vec![], date), 10)
            .unwrap();
        assert!(found.messages.len() <= 20);
    }
    found.sort(10);
    assert!(found.messages.iter().map(|m| m.uid).eq(1..=10));
    assert_eq!(found.total, 1001);
}
#[test]
fn workload_header_filter_and_top_50() {
    let count = if cfg!(debug_assertions) {
        2000
    } else {
        100_000
    };
    let raw=b"From: Name <n@example.org>\r\nTo: Me <m@example.org>\r\nSubject: Example header\r\nMessage-ID: <fixture@example.org>\r\n\r\n";
    let parser = mail::parser();
    let q = Search {
        subject: Some("example".into()),
        ..Default::default()
    };
    let mut found = Matches::default();
    let then = Instant::now();
    for uid in 1..=count {
        let msg = parser.parse_headers(black_box(raw)).unwrap();
        let m = Summary::new(
            &msg,
            uid,
            vec![],
            DateTime::from_timestamp(i64::from(uid), 0),
        );
        if q.matches(&m) {
            found.add(m, 50).unwrap();
        }
    }
    found.sort(50);
    eprintln!(
        "Parsed and filtered {count} headers, retaining newest 50 in {:?}",
        then.elapsed()
    );
    assert_eq!(found.messages.len(), 50);
    assert_eq!(found.messages[0].uid, count);
    assert_eq!(found.total, count as usize);
}
