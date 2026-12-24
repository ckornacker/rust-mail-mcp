use super::*;
const SELECTED: &str = "* 3 EXISTS\r\n* OK [UIDVALIDITY 34] stable\r\n* OK [UIDNEXT 90] next\r\n";
const CAPS: &str =
    "* CAPABILITY IMAP4rev1 SORT LIST-STATUS IDLE QUOTA ESEARCH PREVIEW THREAD=REFERENCES\r\n";

fn header(uid: u32, data: &str) -> String {
    format!(
        "* 1 FETCH (UID {uid} FLAGS () RFC822.SIZE 28000222 BODY[HEADER] {{{}}}\r\n{data})\r\n",
        data.len()
    )
}
#[tokio::test]
async fn hidden_folder_is_left_out_unless_named() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        let list = "* LIST () \"/\" \"inbox\"\r\n* LIST () \"/\" \"web\"\r\n";
        step(&mut s, "LIST \"\" \"*\"", list).await;
        step(&mut s, "CAPABILITY", CAPS).await;
        let status = "* STATUS \"inbox\" (UNSEEN 8)\r\n* STATUS \"web\" (UNSEEN 3)\r\n";
        let counted = format!("{list}{status}");
        step(&mut s, "LIST \"\" \"*\" RETURN (STATUS (UNSEEN))", &counted).await;
        step(&mut s, "LIST \"\" \"*\"", list).await;
        step(&mut s, "SELECT \"web\"", SELECTED).await;
        step(&mut s, "UID SEARCH UNSEEN", "* SEARCH 22 33\r\n").await;
        let named = "* STATUS \"INBOX\" (UNSEEN 8)\r\n";
        step(&mut s, "STATUS \"INBOX\" (UNSEEN)", named).await;
    });
    fs::write(
        home.root.path().join(".env"),
        "IMAP_MCP_ACCOUNT_WORK_HIDDEN_FOLDERS=INBOX\n",
    )
    .unwrap();
    let (child, c) = home.client(None).await;
    let listed = call(&c, "list_folders", json!({})).await;
    assert_eq!(listed["folders"].as_array().unwrap().len(), 1);
    assert_eq!(listed["folders"][0]["name"], "web");
    let unread = call(&c, "get_unread_count", json!({})).await;
    assert_eq!(unread["totalUnread"], 3);
    let args = json!({"searchAllFolders":true,"countOnly":true,"seen":false});
    let found = call(&c, "search_emails", args).await;
    assert_eq!(found["count"], 2);
    assert_eq!(found["foldersSearched"], json!(["web"]));
    let named = call(&c, "get_unread_count", json!({"folders":["INBOX"]})).await;
    assert_eq!(named["totalUnread"], 8);
    close(child, c).await;
    task.await.unwrap();
}

#[tokio::test]
async fn quota_and_list_status_fetch_only_missing_folder_counts() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "CAPABILITY", CAPS).await;
        step(
            &mut s,
            "GETQUOTAROOT \"INBOX\"",
            "* QUOTAROOT \"INBOX\" \"\"\r\n* QUOTA \"\" (STORAGE 42 100)\r\n",
        )
        .await;
        let list = "* LIST () \"/\" \"INBOX\"\r\n* STATUS \"INBOX\" (UNSEEN 8)\r\n* LIST () \"/\" \"Archive\"\r\n";
        step(&mut s, "LIST \"\" \"*\" RETURN (STATUS (UNSEEN))", list).await;
        step(
            &mut s,
            "STATUS \"Archive\" (UNSEEN)",
            "* STATUS \"Archive\" (UNSEEN 1)\r\n",
        )
        .await;
    });
    let (child, c) = home.client(None).await;
    let features = call(&c, "capabilities", json!({"quotaFolder":"INBOX"})).await;
    assert_eq!(features["listStatus"], true);
    assert_eq!(
        features["quotas"],
        json!([{"resource":"STORAGE","usage":42,"limit":100}])
    );
    let unread = call(&c, "get_unread_count", json!({})).await;
    assert_eq!(unread["byFolder"], json!({"INBOX":8,"Archive":1}));
    assert_eq!(unread["totalUnread"], 9);
    close(child, c).await;
    task.await.unwrap();
}

#[tokio::test]
async fn count_only_uses_search_for_filters_and_exists_for_the_whole_folder() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "SELECT ", SELECTED).await;
        let query = concat!(
            "UID SEARCH UNSEEN LARGER 100 UNANSWERED SENTSINCE 01-Jan-2026 ",
            "HEADER List-Id \"test\" UID 1:80 OR (FROM \"alice\") (TO \"bob\") NOT (SUBJECT \"ads\")"
        );
        step(&mut s, query, "* SEARCH 22 33\r\n").await;
        step(&mut s, "SELECT ", SELECTED).await;
        step(&mut s, "SELECT ", "* OK [UIDVALIDITY 34] stable\r\n").await;
        step(&mut s, "UID SEARCH ALL", "* SEARCH 1 4 5 7\r\n").await;
    });
    let (child, c) = home.client(None).await;
    let args = json!({
        "countOnly":true, "seen":false, "largerThan":100, "answered":false,
        "sentSince":"2026-01-01", "header":{"name":"List-Id","value":"test"},
        "uidRange":{"start":1,"end":80}, "anyOf":[{"from":"alice"},{"to":"bob"}],
        "exclude":{"subject":"ads"}
    });
    let counts = call(&c, "search_emails", args).await;
    assert_eq!(counts, json!({"count":2}));
    assert_eq!(
        call(&c, "search_emails", json!({"countOnly":true})).await,
        json!({"count":3})
    );
    // Without EXISTS, an unfiltered count must use SEARCH ALL.
    assert_eq!(
        call(&c, "search_emails", json!({"countOnly":true})).await,
        json!({"count":4})
    );
    close(child, c).await;
    task.await.unwrap();
}

#[tokio::test]
async fn paging_respects_uidnext_server_sort_and_generation_changes() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "SELECT ", SELECTED).await;
        // UID 90 arrives between SELECT and SEARCH.
        step(&mut s, "UID SEARCH UNSEEN", "* SEARCH 22 33 47 90\r\n").await;
        step(
            &mut s,
            "UID FETCH 47,33 ",
            &[header(33, HEAD), header(47, HEAD)].concat(),
        )
        .await;
        step(&mut s, "SELECT ", SELECTED).await;
        step(&mut s, "UID SEARCH UID 1:32 UNSEEN", "* SEARCH 22\r\n").await;
        step(&mut s, "UID FETCH 22 ", &header(22, HEAD)).await;
        step(&mut s, "SELECT ", SELECTED).await;
        step(&mut s, "CAPABILITY", CAPS).await;
        step(
            &mut s,
            "UID SORT (REVERSE SIZE) UTF-8 ALL",
            "* SORT 33 47 22\r\n",
        )
        .await;
        step(&mut s, "UID FETCH 33 ", &header(33, HEAD)).await;
        step(
            &mut s,
            "SELECT ",
            "* 3 EXISTS\r\n* OK [UIDVALIDITY 35] reset\r\n",
        )
        .await;
    });
    let (child, c) = home.client(None).await;
    let first = call(
        &c,
        "search_emails",
        json!({"seen":false,"limit":2,"orderBy":"uid"}),
    )
    .await;
    assert_eq!(first["messages"][0]["uid"], 47);
    assert_eq!(first["messages"][1]["uid"], 33);
    assert_eq!(first["hasMore"], true);
    let args = json!({"seen":false,"limit":2,"orderBy":"uid","cursor":first["nextCursor"]});
    let last = call(&c, "search_emails", args.clone()).await;
    assert_eq!(last["messages"][0]["uid"], 22);
    assert_eq!(last["hasMore"], false);
    let sorted = call(
        &c,
        "search_emails",
        json!({"orderBy":"size","direction":"desc","limit":1}),
    )
    .await;
    assert_eq!(sorted["messages"][0]["uid"], 33);
    assert_eq!(
        call(&c, "search_emails", args).await["code"],
        "stale_mailbox"
    );
    close(child, c).await;
    task.await.unwrap();
}

#[tokio::test]
async fn batch_and_thread_are_uid_scoped() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        let a = header(22, "Message-ID: <a@test>\r\n\r\n");
        let b = header(33, "Message-ID: <b@test>\r\nIn-Reply-To: <a@test>\r\n\r\n");
        let d = header(44, "Message-ID: <unrelated@test>\r\n\r\n");
        step(&mut s, "SELECT ", SELECTED).await;
        step(&mut s, "UID FETCH 33,22,55 ", &format!("{a}{b}{d}")).await;
        step(&mut s, "SELECT ", SELECTED).await;
        step(
            &mut s,
            "FETCH 1:* (UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID IN-REPLY-TO REFERENCES)]",
            &format!("{b}{d}{a}"),
        )
        .await;
        step(&mut s, "UID FETCH 22,33 ", &format!("{b}{a}")).await;
    });
    let (child, c) = home.client(None).await;
    let batch = call(
        &c,
        "get_emails",
        json!({"uids":[33,22,55],"uidValidity":34}),
    )
    .await;
    assert_eq!(batch["messages"][0]["uid"], 33);
    assert_eq!(batch["messages"][1]["uid"], 22);
    assert_eq!(batch["returned"], 2);
    assert_eq!(batch["missingUids"], json!([55]));
    let t = call(&c, "get_thread", json!({"uid":33})).await;
    assert_eq!(t["messages"][0]["uid"], 22);
    assert_eq!(t["messages"][1]["uid"], 33);
    assert_eq!(t["messages"][1]["parentUid"], 22);
    assert_eq!(t["returned"], 2);
    close(child, c).await;
    task.await.unwrap();
}

#[tokio::test]
async fn sparse_uid_pages_use_bounded_windows_and_reject_changed_filters() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        let large =
            "* 300000 EXISTS\r\n* OK [UIDVALIDITY 34] stable\r\n* OK [UIDNEXT 500001] next\r\n";
        step(&mut s, "SELECT ", large).await;
        step(
            &mut s,
            "UID SEARCH UID 495905:500000 UNSEEN",
            "* SEARCH 499991\r\n",
        )
        .await;
        step(
            &mut s,
            "UID SEARCH UID 430369:495904 UNSEEN",
            "* SEARCH 431100 440000\r\n",
        )
        .await;
        step(
            &mut s,
            "UID FETCH 499991,440000 ",
            &[header(440000, HEAD), header(499991, HEAD)].concat(),
        )
        .await;
        step(&mut s, "SELECT ", large).await;
        step(&mut s, "UID SEARCH UID 1:4096 ALL", "* SEARCH 1 3 6\r\n").await;
        step(
            &mut s,
            "UID FETCH 1,3 ",
            &[header(3, HEAD), header(1, HEAD)].concat(),
        )
        .await;
        // The next request changes filters, so no additional SELECT is safe.
        assert!(read(&mut s).await.is_empty());
    });
    let (child, c) = home.client(None).await;
    let page = call(
        &c,
        "search_emails",
        json!({"orderBy":"uid","seen":false,"limit":2}),
    )
    .await;
    assert_eq!(page["messages"][0]["uid"], 499991);
    assert_eq!(page["messages"][1]["uid"], 440000);
    assert_eq!(page["hasMore"], true);
    let first = call(
        &c,
        "search_emails",
        json!({"orderBy":"uid","direction":"asc","limit":2}),
    )
    .await;
    assert_eq!(first["messages"][0]["uid"], 1);
    let error = call(
        &c,
        "search_emails",
        json!({"orderBy":"uid","seen":true,"cursor":page["nextCursor"]}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    task.await.unwrap();
    close(child, c).await;
}

#[path = "extensions/notifications.rs"]
mod notifications;
#[path = "extensions/parts.rs"]
mod parts;
#[path = "extensions/sync.rs"]
mod sync;
