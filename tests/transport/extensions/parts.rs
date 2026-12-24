use super::*;
const STRUCTURE: &str = r#"((("TEXT" "PLAIN" ("CHARSET" "ISO-8859-1") NIL NIL "QUOTED-PRINTABLE" 11 1)("TEXT" "HTML" NIL NIL NIL "7BIT" 9 1) "ALTERNATIVE")("APPLICATION" "PDF" NIL "<file>" NIL "BASE64" 28000000 NIL ("ATTACHMENT" ("FILENAME" "contract.pdf")))("IMAGE" "PNG" NIL "<logo>" NIL "BASE64" 4 NIL ("INLINE" ("FILENAME" "icon.png"))) "MIXED")"#;

fn fetch(uid: u32, section: &str, body: &str) -> String {
    format!(
        "* 1 FETCH (UID {uid} BODY[{section}]<0> {{{}}}\r\n{body})\r\n",
        body.len()
    )
}

#[tokio::test]
async fn metadata_preview_and_selective_reads_skip_large_attachments() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        let h = format!("{HEAD}\r\n");
        for preview in [false, true] {
            step(&mut s, "SELECT ", SELECTED).await;
            step(
                &mut s,
                "FETCH 3:* (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER.FIELDS",
                &header(42, &h),
            )
            .await;
            step(
                &mut s,
                "UID FETCH 42 (UID BODYSTRUCTURE)",
                &format!("* 1 FETCH (UID 42 BODYSTRUCTURE {STRUCTURE})\r\n"),
            )
            .await;
            if preview {
                step(
                    &mut s,
                    "UID FETCH 42 (UID BODY.PEEK[1.1]<0.8192>)",
                    &fetch(42, "1.1", "caf=E9 now!"),
                )
                .await;
            }
        }
        step(&mut s, "SELECT ", SELECTED).await;
        let with_headers = format!(
            "* 1 FETCH (UID 42 FLAGS () INTERNALDATE \"02-Jan-2026 09:00:00 +1100\" BODYSTRUCTURE {STRUCTURE} BODY[HEADER] {{{}}}\r\n{h})\r\n",
            h.len()
        );
        step(
            &mut s,
            "UID FETCH 42 (UID BODYSTRUCTURE FLAGS INTERNALDATE BODY.PEEK[HEADER])",
            &with_headers,
        )
        .await;
        step(
            &mut s,
            "UID FETCH 42 (UID BODY.PEEK[1.1]<0.11>)",
            &fetch(42, "1.1", "caf=E9 now!"),
        )
        .await;
        step(&mut s, "SELECT ", SELECTED).await;
        step(
            &mut s,
            "UID FETCH 42 (UID BODYSTRUCTURE)",
            &format!("* 1 FETCH (UID 42 BODYSTRUCTURE {STRUCTURE})\r\n"),
        )
        .await;
        step(
            &mut s,
            "UID FETCH 42 (UID BODY.PEEK[3]<0.4>)",
            &fetch(42, "3", "YWJj"),
        )
        .await;
    });
    let (child, c) = home.client(None).await;
    for preview in [false, true] {
        let args = json!({
            "latest":true,"limit":1,"includeSize":true,
            "includePreview":preview,"includeAttachments":"metadata"
        });
        let v = call(&c, "search_emails", args).await;
        let m = &v["messages"][0];
        assert_eq!(m["uid"], 42);
        assert_eq!(m["uidValidity"], 34);
        assert_eq!(m["size"], 28000222);
        assert_eq!(m["attachments"][0]["filename"], "contract.pdf");
        assert_eq!(m["attachments"][0]["encodedSize"], 28000000);
        assert_eq!(m["attachments"][1]["contentId"], "<logo>");
        assert_eq!(m["hasAttachments"], true);
        if preview {
            assert_eq!(m["preview"], "café now!");
        } else {
            assert!(m.get("preview").is_none());
        }
    }
    let email = call(
        &c,
        "get_email",
        json!({"uid":42,"bodyFormat":"text","includeAttachmentText":false}),
    )
    .await;
    assert_eq!(email["email"]["textContent"], "café now!");
    // As in search results, date is the arrival time in UTC.
    assert_eq!(email["email"]["date"], "2026-01-01T22:00:00Z");
    assert_eq!(email["email"]["sentDate"], "2026-01-01T10:00:00Z");
    assert_eq!(email["email"]["attachments"][0]["encodedSize"], 28000000);
    let params = CallToolRequestParams::new("imap_download_attachment").with_arguments(
        json!({"uid":42,"filename":"logo"})
            .as_object()
            .unwrap()
            .clone(),
    );
    let file = c.call_tool(params).await.unwrap();
    assert_eq!(file.content[1].as_image().unwrap().data, "YWJj");
    close(child, c).await;
    task.await.unwrap();
}

#[tokio::test]
async fn invalid_fetch_data_is_rejected_without_full_message_fallback() {
    let (home, listener, tls) = fixture().await;
    let responses = [
        fetch(42, "2", "YWJj"),
        fetch(42, "3", "YW"),
        fetch(41, "3", "YWJj"),
        fetch(42, "3", "YWJj").replace("<0>", "<1>"),
    ];
    let count = responses.len();
    let task = tokio::spawn(async move {
        for response in responses {
            let mut s = accept(&listener, &tls).await;
            login(&mut s).await;
            step(&mut s, "SELECT ", SELECTED).await;
            step(
                &mut s,
                "UID FETCH 42 (UID BODYSTRUCTURE)",
                &format!("* 1 FETCH (UID 42 BODYSTRUCTURE {STRUCTURE})\r\n"),
            )
            .await;
            step(&mut s, "UID FETCH 42 (UID BODY.PEEK[3]<0.4>)", &response).await;
            assert!(read(&mut s).await.is_empty());
        }
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "SELECT ", SELECTED).await;
        step(
            &mut s,
            "UID FETCH 42 (UID FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS",
            &header(42, HEAD).replace("BODY[HEADER]", "BODY[]"),
        )
        .await;
    });
    let (child, c) = home.client(None).await;
    for _ in 0..count {
        let result = call(
            &c,
            "download_attachment",
            json!({"uid":42,"filename":"logo"}),
        )
        .await;
        assert_eq!(result["code"], "imap_session_failed");
    }
    let result = call(&c, "get_emails", json!({"uids":[42]})).await;
    assert_eq!(result["code"], "imap_session_failed");
    task.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn batch_reads_share_section_fetches_without_crossing_uids() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "SELECT ", SELECTED).await;
        step(
            &mut s,
            "UID FETCH 33,22 ",
            &[header(22, HEAD), header(33, HEAD)].concat(),
        )
        .await;
        let inventory = "* 1 FETCH (UID 22 BODYSTRUCTURE (\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 2 1))\r\n* 2 FETCH (UID 33 BODYSTRUCTURE (\"TEXT\" \"PLAIN\" NIL NIL NIL \"BASE64\" 4 1))\r\n";
        step(&mut s, "UID FETCH 33,22 (UID BODYSTRUCTURE)", inventory).await;
        let data = [fetch(33, "1", "YWJj"), fetch(22, "1", "hi")].concat();
        step(&mut s, "UID FETCH 22,33 (UID BODY.PEEK[1]<0.4>)", &data).await;
    });
    let (child, c) = home.client(None).await;
    let out = call(&c, "get_emails", json!({"uids":[33,22],"includeBody":true})).await;
    assert_eq!(out["messages"][0]["textContent"], "abc");
    assert_eq!(out["messages"][1]["textContent"], "hi");
    task.await.unwrap();
    close(child, c).await;
}
