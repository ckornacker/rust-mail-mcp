use super::*;
#[tokio::test]
async fn change_tracking_only_reports_deltas_supported_by_the_server() {
    for mode in ["QRESYNC", "CONDSTORE", ""] {
        let (home, listener, tls) = fixture().await;
        let task = tokio::spawn(async move {
            let mut s = accept(&listener, &tls).await;
            login(&mut s).await;
            step(
                &mut s,
                "CAPABILITY",
                &format!(
                    "* CAPABILITY IMAP4rev1 UIDPLUS{0}{mode}\r\n",
                    if mode.is_empty() { "" } else { " " }
                ),
            )
            .await;
            if mode == "QRESYNC" {
                step(&mut s, "ENABLE QRESYNC", "* ENABLED QRESYNC\r\n").await;
            }
            for (next, seq) in [(90, 10), (91, 12)] {
                let extra = if mode.is_empty() {
                    String::new()
                } else {
                    format!("* OK [HIGHESTMODSEQ {seq}] high\r\n")
                };
                let cmd = if mode == "CONDSTORE" {
                    "SELECT \"INBOX\" (CONDSTORE)"
                } else {
                    "SELECT \"INBOX\""
                };
                let response = format!(
                    "* 3 EXISTS\r\n* OK [UIDVALIDITY 34] stable\r\n* OK [UIDNEXT {next}] next\r\n{extra}"
                );
                step(&mut s, cmd, &response).await;
            }
            if mode.is_empty() {
                step(
                    &mut s,
                    "UID FETCH 90:90 (UID FLAGS)",
                    "* 3 FETCH (UID 90 FLAGS ())\r\n",
                )
                .await;
            } else {
                let (vanish, removed) = if mode == "QRESYNC" {
                    (" VANISHED", "* VANISHED (EARLIER) 2:3\r\n")
                } else {
                    ("", "")
                };
                let cmd =
                    format!("UID FETCH 1:4294967295 (UID FLAGS MODSEQ) (CHANGEDSINCE 10{vanish})");
                let changes = format!(
                    "{removed}* 1 FETCH (UID 7 FLAGS (\\Seen) MODSEQ (11))\r\n* 3 FETCH (UID 90 FLAGS () MODSEQ (12))\r\n"
                );
                step(&mut s, &cmd, &changes).await;
            }
        });
        let (child, c) = home.client(None).await;
        let baseline = call(&c, "get_changes", json!({})).await;
        assert_eq!(baseline["baseline"], true);
        assert_eq!(baseline["newMessages"], json!([]));
        let d = call(
            &c,
            "get_changes",
            json!({"sinceState":baseline["nextState"]}),
        )
        .await;
        assert_eq!(d["baseline"], false);
        assert_eq!(d["newMessages"][0]["uid"], 90);
        if !mode.is_empty() {
            assert_eq!(
                d["changedMessages"],
                json!([{"uid":7,"flags":["\\Seen"],"modSeq":"11"}])
            );
        } else {
            assert!(d.get("changedMessages").is_none());
        }
        if mode == "QRESYNC" {
            assert_eq!(d["removedUids"], json!([2, 3]));
        } else {
            assert!(d.get("removedUids").is_none());
        }
        close(child, c).await;
        task.await.unwrap();
    }
}

#[tokio::test]
async fn empty_folder_expunges_high_uids_and_rejects_unbounded_ranges() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(
            &mut s,
            "CAPABILITY",
            "* CAPABILITY IMAP4rev1 ENABLE QRESYNC\r\n",
        )
        .await;
        step(&mut s, "ENABLE QRESYNC", "* ENABLED QRESYNC\r\n").await;
        for (count, seq) in [(3, 10), (0, 11), (0, 12)] {
            let selected = format!(
                "* {count} EXISTS\r\n* OK [UIDVALIDITY 34] stable\r\n* OK [UIDNEXT 90] next\r\n* OK [HIGHESTMODSEQ {seq}] high\r\n"
            );
            step(&mut s, "SELECT ", &selected).await;
            if seq > 10 {
                let range = if seq == 11 { "89:87" } else { "1:4294967295" };
                step(
                    &mut s,
                    &format!(
                        "UID FETCH 1:4294967295 (UID FLAGS MODSEQ) (CHANGEDSINCE {} VANISHED)",
                        seq - 1
                    ),
                    &format!("* VANISHED (EARLIER) {range}\r\n"),
                )
                .await;
            }
        }
    });
    let (child, c) = home.client(None).await;
    let start = call(&c, "get_changes", json!({})).await;
    let empty = call(&c, "get_changes", json!({"sinceState":start["nextState"]})).await;
    assert_eq!(empty["removedUids"], json!([87, 88, 89]));
    let error = call(&c, "get_changes", json!({"sinceState":empty["nextState"]})).await;
    assert_eq!(error["code"], "limit_exceeded");
    assert!(error.get("nextState").is_none());
    task.await.unwrap();
    close(child, c).await;
}
