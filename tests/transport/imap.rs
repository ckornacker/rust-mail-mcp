use super::*;

#[tokio::test]
async fn cli_test_uses_one_traditional_login_on_a_custom_tls_port_despite_sasl() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "LIST ", LIST).await;
        step(&mut s, "LOGOUT", "* BYE done\r\n").await;
    });
    let output = home
        .command()
        .args(["test", "Work"])
        .output()
        .await
        .unwrap();
    task.await.unwrap();
    assert!(output.status.success());
}

async fn running_mailbox(
    tools: Option<&str>,
) -> (Home, Child, Client, tokio::task::JoinHandle<mailbox::Log>) {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move { mailbox(accept(&listener, &tls).await).await });
    let (child, client) = home.client(tools).await;
    (home, child, client, task)
}

#[tokio::test]
async fn folder_status_and_concurrent_reads_keep_the_selected_mailbox() {
    let (_home, child, c, task) = running_mailbox(None).await;
    let f = call(&c, "list_folders", json!({})).await;
    assert_eq!(f["folders"][1]["specialUse"], "\\Sent");
    let status = call(&c, "folder_status", json!({"folder":"INBOX"})).await;
    assert_eq!(status["messages"]["unseen"], 2);
    assert_eq!(status["uidValidity"], 34);
    assert_eq!(status["customKeywords"], json!(["$project"]));
    assert_eq!(
        call(&c, "get_unread_count", json!({"folders":["INBOX"]})).await["totalUnread"],
        2
    );
    let (first, second) = tokio::join!(
        call(
            &c,
            "get_email",
            json!({"uid":42,"includeHeaders":true,"uidValidity":34})
        ),
        call(&c, "get_email", json!({"uid":43,"folder":"Archive"}))
    );
    assert_eq!(first["email"]["uid"], 42);
    assert_eq!(first["email"]["uidValidity"], 34);
    assert_eq!(first["email"]["headers"]["subject"], "Update");
    assert_eq!(first["email"]["attachments"][0]["textContent"], "abc");
    assert_eq!(second["email"]["uid"], 43);
    assert_eq!(
        call(
            &c,
            "download_attachment",
            json!({"uid":42,"filename":"notes.txt"})
        )
        .await["content"],
        "YWJj"
    );
    close(child, c).await;
    task.await.unwrap();
}

#[tokio::test]
async fn broken_search_falls_back_to_headers_and_body_matching() {
    let (_home, child, c, task) = running_mailbox(None).await;
    let result = call(
        &c,
        "search_emails",
        json!({"from":"alice","body":"hello","keywords":["$project"],"includeBody":true}),
    )
    .await;
    assert_eq!(result["messages"][0]["markdownContent"], "Hello **there**");
    let missing = call(&c, "search_emails", json!({"body":"absent"})).await;
    assert_eq!(missing["totalFound"], 0);
    let all = call(&c, "search_emails", json!({"searchAllFolders":true})).await;
    assert_eq!(all["foldersSearched"], json!(["INBOX", "Gesendet"]));
    let account_id = call(&c, "list_accounts", json!({})).await["accounts"][0]["id"].clone();

    let location = call(
        &c,
        "find_email_by_message_id",
        json!({"accountId":account_id,"messageId":"m@example.org","folders":["Archive"]}),
    )
    .await;
    assert_eq!(location["folder"], "Archive");
    assert_eq!(location["uid"], 43);
    let thread = call(
        &c,
        "find_thread_messages",
        json!({"sourceFolder":"Archive","searchReferences":false}),
    )
    .await;
    assert_eq!(thread["uids"], json!([42]));
    assert_eq!(thread["uidValidity"], 34);
    close(child, c).await;
    let log = task.await.unwrap();
    // A nonempty folder with no hits should still match message number 1.
    assert_eq!(
        log.searches,
        [
            r#"UID SEARCH FROM "alice" BODY "hello" KEYWORD $project"#,
            "UID SEARCH 1",
            r#"UID SEARCH BODY "absent""#,
            "UID SEARCH 1",
            r#"UID SEARCH HEADER Message-ID "<m@example.org>""#,
            "UID SEARCH 1",
        ]
    );
}

#[tokio::test]
async fn flag_changes_report_missing_uids_and_redact_store_refusals() {
    let (_home, child, c, task) = running_mailbox(Some("set_read,set_flag,set_keywords")).await;
    let read = call(&c, "set_read", json!({"uids":"[42,99]","read":true})).await;
    assert_eq!(read["marked"], json!([42]));
    assert_eq!(read["failed"], json!([99]));
    let flag = call(&c, "set_flag", json!({"uid":42,"flagged":true})).await;
    assert_eq!(flag["flagged"], true);
    let set = |keyword| {
        call(
            &c,
            "set_keywords",
            json!({"uid":42,"keyword":keyword,"enabled":true}),
        )
    };
    assert_eq!(set("custom").await["keyword"], "custom");
    let refused = set("refuse").await;
    assert_eq!(refused["code"], "imap_refused");
    assert!(!refused.to_string().contains("secret-response"));
    close(child, c).await;
    let log = task.await.unwrap();
    assert_eq!(
        log.stores,
        [
            "UID STORE 42,99 +FLAGS.SILENT (\\Seen)",
            "UID STORE 42 +FLAGS.SILENT (\\Flagged)",
            "UID STORE 42 +FLAGS.SILENT (custom)",
            "UID STORE 42 +FLAGS.SILENT (refuse)",
        ]
    );
}

#[tokio::test]
async fn moves_map_uids_and_only_expunge_messages_already_in_trash() {
    let tools = "create_folder,move_email,delete_email,bulk_delete";
    let (_home, child, c, task) = running_mailbox(Some(tools)).await;
    let create = || call(&c, "create_folder", json!({"folder":"Work"}));
    assert_eq!(create().await["created"], true);
    assert_eq!(create().await["alreadyExisted"], true);
    let args = json!({"uids":42,"uidValidity":34,"targetFolder":"Work"});
    let moved = call(&c, "move_email", args).await;
    assert_eq!(moved["uidMap"]["42"], 100);
    let trash = call(&c, "delete_email", json!({"uid":42})).await;
    assert_eq!(trash["success"], true);
    let purge = call(&c, "bulk_delete", json!({"uids":[42],"folder":"Bin"})).await;
    assert_eq!(purge["deleted"], 1);
    close(child, c).await;
    let log = task.await.unwrap();
    assert_eq!(log.moves, ["UID MOVE 42 \"Work\"", "UID MOVE 42 \"Bin\""]);
    assert_eq!(log.stores, ["UID STORE 42 +FLAGS.SILENT (\\Deleted)"]);
    assert_eq!(log.deletes, ["UID EXPUNGE 42"]);
}

#[tokio::test]
async fn draft_preserves_explicit_and_default_bcc_without_smtp() {
    let (_home, child, c, task) = running_mailbox(Some("save_draft")).await;
    let args = json!({"subject":"hello","text":"line\nline","bcc":"a@example.org"});
    let result = call(&c, "save_draft", args).await;
    assert_eq!(result["folder"], "Drafts");
    close(child, c).await;
    let log = task.await.unwrap();
    let [draft] = log.append.as_slice() else {
        panic!("expected exactly one draft")
    };
    let msg = mail_parser::MessageParser::new().parse(draft).unwrap();
    let bcc = msg.bcc().unwrap();
    assert!(bcc.contains("a@example.org"));
    assert!(bcc.contains("audit@example.org"));
}

async fn auto_fixture() -> (Home, TcpListener, TlsAcceptor) {
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut account = Fixture::new(listener.local_addr().unwrap().port());
    account.login = "AUTO";
    account.save(&home).await;
    let tls = home.tls();
    (home, listener, tls)
}

pub(super) async fn authenticate_plain<S: AsyncRead + AsyncWrite + Unpin>(s: &mut BufReader<S>) {
    let command = read(s).await;
    assert!(command.ends_with(" AUTHENTICATE PLAIN"));
    write(s, "+ \r\n").await;
    use base64::Engine;
    assert!(
        base64::engine::general_purpose::STANDARD
            .decode(read(s).await)
            .unwrap()
            == b"\0custom_login\0fixture"
    );
    write(
        s,
        &format!("{} OK logged in\r\n", command.split_once(' ').unwrap().0),
    )
    .await;
}

#[tokio::test]
async fn split_capabilities_select_auth_and_preserve_all_features() {
    let (home, listener, tls) = auto_fixture().await;
    let server = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        write(&mut s, "* OK ready\r\n").await;
        step(
            &mut s,
            "CAPABILITY",
            "* CAPABILITY IMAP4rev1 AUTH=plain LOGINDISABLED\r\n* CAPABILITY IMAP4rev1 IDLE\r\n",
        )
        .await;
        authenticate_plain(&mut s).await;
        step(
            &mut s,
            "CAPABILITY",
            "* CAPABILITY IMAP4rev1 sort IDLE\r\n* CAPABILITY IMAP4rev1 QUOTA\r\n",
        )
        .await;
    });
    let (child, client) = home.client(None).await;
    let result = call(&client, "capabilities", json!({})).await;
    server.await.unwrap();
    for feature in ["sort", "idle", "quota"] {
        assert_eq!(result[feature], true, "{feature}");
    }
    close(child, client).await;
}

#[tokio::test]
async fn capability_limits_apply_across_lines_before_and_after_login() {
    let (home, listener, tls) = auto_fixture().await;
    let cases = [
        format!(
            "* CAPABILITY IMAP4rev1{}\r\n* CAPABILITY IMAP4rev1 IDLE\r\n",
            " X".repeat(1022)
        ),
        format!("* CAPABILITY IMAP4rev1 {}\r\n", "X".repeat(257)),
        format!("* CAPABILITY IMAP4rev1 AUTH={}\r\n", "X".repeat(252)),
    ];
    let count = cases.len();
    let server = tokio::spawn(async move {
        for after_login in [false, true] {
            for response in &cases {
                let mut s = accept(&listener, &tls).await;
                write(&mut s, "* OK ready\r\n").await;
                if after_login {
                    step(&mut s, "CAPABILITY", "* CAPABILITY IMAP4rev1\r\n").await;
                    step(&mut s, "LOGIN ", "").await;
                }
                step(&mut s, "CAPABILITY", response).await;
                assert!(read(&mut s).await.is_empty(), "expected session to close");
            }
        }
    });
    let (child, client) = home.client(None).await;
    for _ in 0..2 * count {
        let result = call(&client, "capabilities", json!({})).await;
        assert_eq!(result["code"], "limit_exceeded");
    }
    server.await.unwrap();
    close(child, client).await;
}

#[tokio::test]
async fn mandatory_starttls_refuses_downgrades_and_refreshes_auth_mechanisms() {
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut a = Fixture::new(listener.local_addr().unwrap().port());
    a.security = "STARTTLS";
    a.login = "AUTO";
    a.save(&home).await;
    let tls = home.tls();
    let task = tokio::spawn(async move {
        for enabled in [false, true] {
            let mut plain = BufReader::new(listener.accept().await.unwrap().0);
            write(&mut plain, "* OK ready\r\n").await;
            assert!(read(&mut plain).await == "PRE CAPABILITY");
            if !enabled {
                write(
                    &mut plain,
                    "* CAPABILITY IMAP4rev1 AUTH=PLAIN\r\nPRE OK done\r\n",
                )
                .await;
                assert!(read(&mut plain).await.is_empty());
                continue;
            }
            write(
                &mut plain,
                "* CAPABILITY IMAP4rev1 STARTTLS AUTH=LOGIN\r\nPRE OK done\r\n",
            )
            .await;
            step(&mut plain, "STARTTLS", "").await;
            let mut s = BufReader::new(tls.accept(plain.into_inner()).await.unwrap());
            assert!(read(&mut s).await == "PRE CAPABILITY");
            write(
                &mut s,
                "* CAPABILITY IMAP4rev1 AUTH=PLAIN\r\nPRE OK done\r\n",
            )
            .await;
            authenticate_plain(&mut s).await;
            step(&mut s, "LIST ", LIST).await;
        }
    });
    let (child, c) = home.client(None).await;
    let denied = call(&c, "list_folders", json!({})).await;
    assert!(
        denied["error"]
            .as_str()
            .unwrap()
            .contains("STARTTLS required")
    );
    assert_eq!(
        call(&c, "list_folders", json!({})).await["folders"][0]["name"],
        "INBOX"
    );
    task.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn refuses_untrusted_certificates_and_plain_cli_authentication() {
    let home = Home::new();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut plain = Fixture::new(l.local_addr().unwrap().port());
    plain.security = "PLAIN";
    plain.login = "AUTO";
    plain.name = "Plain";
    plain.save(&home).await;
    home.add(l.local_addr().unwrap().port()).await;
    let plain = home
        .command()
        .args(["test", "Plain"])
        .output()
        .await
        .unwrap();
    assert!(!plain.status.success());
    assert!(String::from_utf8_lossy(&plain.stderr).contains("Plain IMAP disabled"));
    assert!(
        timeout(Duration::from_millis(100), l.accept())
            .await
            .is_err()
    );
    let tls = home.tls();
    let task = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        assert!(tls.accept(s).await.is_err());
    });
    let r = home
        .command()
        .env_remove("IMAP_MCP_CA_CERT")
        .env("NODE_EXTRA_CA_CERTS", &home.cert)
        .args(["test", "Work"])
        .output()
        .await
        .unwrap();
    assert!(!r.status.success());
    assert!(String::from_utf8_lossy(&r.stderr).contains("TLS"));
    task.await.unwrap();
}

#[tokio::test]
async fn stdio_only_adds_explicit_mail_ca_to_system_trust() {
    let (home, listener, tls) = fixture().await;
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        assert!(tls.accept(socket).await.is_err());
        mailbox(accept(&listener, &tls).await).await
    });
    for (variable, trusted) in [("NODE_EXTRA_CA_CERTS", false), ("IMAP_MCP_CA_CERT", true)] {
        fs::write(
            home.root.path().join(".env"),
            format!("{variable}=cert.pem\n"),
        )
        .unwrap();
        let mut cmd = home.command();
        cmd.env_remove("IMAP_MCP_CA_CERT");
        let (child, client) = Home::stdio_client(cmd, ClientLifecycleMode::Initialize).await;
        let result = call(&client, "list_folders", json!({})).await;
        if trusted {
            assert_eq!(result["folders"][0]["name"], "INBOX");
        } else {
            assert_eq!(result["code"], "tls_failed");
        }
        close(child, client).await;
    }
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn sasl_login_refusal_is_redacted_and_never_retried() {
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut a = Fixture::new(listener.local_addr().unwrap().port());
    a.login = "AUTH=LOGIN";
    a.save(&home).await;
    let tls = home.tls();
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        write(&mut s, "* OK ready\r\n").await;
        let command = read(&mut s).await;
        assert!(command.ends_with(" AUTHENTICATE LOGIN"));
        write(&mut s, "+ VXNlcm5hbWU6\r\n").await;
        assert!(read(&mut s).await == "Y3VzdG9tX2xvZ2lu");
        write(&mut s, "+ UGFzc3dvcmQ6\r\n").await;
        assert!(read(&mut s).await == "Zml4dHVyZQ==");
        let tag = command.split_once(' ').unwrap().0;
        write(
            &mut s,
            &format!("{tag} NO [AUTHENTICATIONFAILED] secret-not-for-client\r\n"),
        )
        .await;
        assert!(read(&mut s).await.is_empty());
        assert!(
            timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err()
        );
    });
    let (child, c) = home.client(None).await;
    let result = call(&c, "list_folders", json!({})).await;
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("IMAP authentication failed")
    );
    assert!(!result.to_string().contains("secret-not-for-client"));
    task.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn cross_folder_search_ignores_unsolicited_uids_and_reports_refused_folders() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "LIST", LIST).await;
        step(&mut s, "SELECT \"INBOX\"", "* 12 EXISTS\r\n").await;
        step(
            &mut s,
            "UID SEARCH SUBJECT \"Update\"",
            "* SEARCH 42 73\r\n",
        )
        .await;
        let mut response = String::new();
        for (uid, day) in [(42, 2), (98, 3), (73, 1)] {
            response.push_str(&format!("* 1 FETCH (UID {uid} FLAGS () INTERNALDATE \"0{day}-Jan-2026 10:00:00 +0000\" BODY[HEADER] {{{}}}\r\n{HEAD}\r\n)\r\n", HEAD.len()+2));
        }
        step(&mut s, "UID FETCH 42,73 ", &response).await;
        refuse(&mut s, "SELECT \"Gesendet\"").await;
    });
    let (child, c) = home.client(None).await;
    let result = call(
        &c,
        "search_emails",
        json!({"subject":"Update","searchAllFolders":true,"limit":1}),
    )
    .await;
    assert_eq!(result["totalFound"], 2);
    assert_eq!(result["messages"][0]["uid"], 42);
    assert_eq!(result["foldersErrored"][0]["folder"], "Gesendet");
    task.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn deletion_without_uidplus_refuses_to_expunge() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "LIST", LIST).await;
        step(&mut s, "SELECT \"Bin\"", "* 1 EXISTS\r\n").await;
        step(&mut s, "UID FETCH 42 ", "* 1 FETCH (UID 42 FLAGS ())\r\n").await;
        step(&mut s, "CAPABILITY", "* CAPABILITY IMAP4rev1\r\n").await;
        assert!(read(&mut s).await.is_empty());
    });
    let (child, c) = home.client(Some("delete_email")).await;
    let result = call(&c, "delete_email", json!({"folder":"Bin","uid":42})).await;
    assert!(result["error"].as_str().unwrap().contains("UIDPLUS"));
    task.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn uidplus_fallback_copies_marks_verifies_and_expunge_is_scoped() {
    let (home, listener, tls) = fixture().await;
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "SELECT \"INBOX\"", "* 3 EXISTS\r\n").await;
        step(
            &mut s,
            "UID FETCH 42,44 ",
            "* 1 FETCH (UID 42 FLAGS ())\r\n* 3 FETCH (UID 44 FLAGS ())\r\n",
        )
        .await;
        step(&mut s, "CAPABILITY", "* CAPABILITY IMAP4rev1 UIDPLUS\r\n").await;
        step(&mut s, "UID COPY 42,44 \"Work\"", "").await;
        step(&mut s, "UID STORE 42,44 +FLAGS.SILENT (\\Deleted)", "").await;
        step(&mut s, "UID FETCH 42,44 ", "* 1 FETCH (UID 42 FLAGS (\\Deleted))\r\n* 2 FETCH (UID 43 FLAGS (\\Deleted))\r\n* 3 FETCH (UID 44 FLAGS (\\Deleted))\r\n").await;
        let command = read(&mut s).await;
        let (tag, cmd) = command.split_once(' ').unwrap();
        assert_eq!(cmd, "UID EXPUNGE 42,44");
        write(
            &mut s,
            &format!("* 3 EXPUNGE\r\n* 1 EXPUNGE\r\n{tag} OK completed\r\n"),
        )
        .await;
    });
    let (child, c) = home.client(Some("move_email")).await;
    let result = call(
        &c,
        "move_email",
        json!({"uids":[42,44],"targetFolder":"Work"}),
    )
    .await;
    assert_eq!(result["movedCount"], 2);
    task.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn ambiguous_deletion_flags_never_authorize_expunge() {
    let (home, listener, tls) = fixture().await;
    let cases = [
        (
            "* 1 FETCH (UID 42 FLAGS (\\Deleted) FLAGS ())\r\n",
            "imap_session_failed",
        ),
        (
            "* 1 FETCH (UID 42 FLAGS () FLAGS (\\Deleted))\r\n",
            "imap_session_failed",
        ),
        (
            "* 1 FETCH (UID 42 FLAGS (\\Deleted) FLAGS (\\Deleted))\r\n",
            "imap_session_failed",
        ),
        ("* 1 FETCH (UID 42)\r\n", "invalid_request"),
        (
            "* 1 FETCH (UID 42 FLAGS (\\Deleted))\r\n* 1 FETCH (UID 42 FLAGS ())\r\n",
            "invalid_request",
        ),
    ];
    let server = tokio::spawn(async move {
        for (response, _) in cases {
            let mut s = accept(&listener, &tls).await;
            login(&mut s).await;
            step(&mut s, "SELECT \"INBOX\"", "* 1 EXISTS\r\n").await;
            step(&mut s, "UID FETCH 42 ", "* 1 FETCH (UID 42 FLAGS ())\r\n").await;
            step(&mut s, "CAPABILITY", "* CAPABILITY IMAP4rev1 UIDPLUS\r\n").await;
            step(&mut s, "UID COPY 42 \"Work\"", "").await;
            step(&mut s, "UID STORE 42 +FLAGS.SILENT (\\Deleted)", "").await;
            step(&mut s, "UID FETCH 42 ", response).await;
            assert!(
                read(&mut s).await.is_empty(),
                "must close before UID EXPUNGE"
            );
        }
    });
    let (child, client) = home.client(Some("move_email")).await;
    for (_, code) in cases {
        let result = call(
            &client,
            "move_email",
            json!({"uids":42,"targetFolder":"Work"}),
        )
        .await;
        assert_eq!(result["code"], code);
    }
    server.await.unwrap();
    close(child, client).await;
}

#[tokio::test]
async fn incomplete_copy_confirmation_never_marks_or_expunges() {
    let (home, listener, tls) = fixture().await;
    let confirmations = [
        "12 42 100",
        "12 42,42 100:101",
        "12 42,44 100,100",
        "12 42,45 100:101",
        "12 42,44 *",
        "0 42,44 100:101",
        "12 42,44,55:53 100:101",
        "12 42,44 100:101",
    ];
    let server = tokio::spawn(async move {
        for mapping in confirmations {
            let mut s = accept(&listener, &tls).await;
            login(&mut s).await;
            step(&mut s, "SELECT ", "* 2 EXISTS\r\n").await;
            step(
                &mut s,
                "UID FETCH 42,44 ",
                "* 1 FETCH (UID 42 FLAGS ())\r\n* 2 FETCH (UID 44 FLAGS ())\r\n",
            )
            .await;
            step(&mut s, "CAPABILITY", "* CAPABILITY IMAP4rev1 UIDPLUS\r\n").await;
            let cmd = read(&mut s).await;
            let (tag, cmd) = cmd.split_once(' ').unwrap();
            assert_eq!(cmd, "UID COPY 42,44 \"Work\"");
            if mapping == "12 42,44 100:101" {
                write(&mut s, "* OK [COPYUID 12 42,44 200:201] earlier\r\n").await;
            }
            write(&mut s, &format!("{tag} OK [COPYUID {mapping}] done\r\n")).await;
            assert!(
                read(&mut s).await.is_empty(),
                "must drop session before any deletion"
            );
        }
    });
    let (child, c) = home.client(Some("move_email")).await;
    for _ in confirmations {
        let v = call(
            &c,
            "move_email",
            json!({"uids":[42,44],"targetFolder":"Work"}),
        )
        .await;
        assert_eq!(v["code"], "invalid_copy_confirmation");
    }
    server.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn stale_source_stops_before_destination_creation_or_write() {
    let (home, listener, tls) = fixture().await;
    let cases = [
        "",
        "* OK [UIDVALIDITY 3] new\r\n",
        "* OK [UIDVALIDITY 2] original\r\n* OK [UIDVALIDITY 5] conflicting\r\n",
    ];
    let server = tokio::spawn(async move {
        for code in cases {
            let mut socket = accept(&listener, &tls).await;
            login(&mut socket).await;
            step(
                &mut socket,
                "SELECT \"INBOX\"",
                &format!("* 1 EXISTS\r\n{code}"),
            )
            .await;
            assert!(
                read(&mut socket).await.is_empty(),
                "stale selection issued another command"
            );
        }
    });
    let (child, client) = home.client(Some("move_email")).await;
    for _ in cases {
        let v = call(
            &client,
            "move_email",
            json!({"uids":9,"uidValidity":2,"targetFolder":"New","createDestinationIfMissing":true}),
        )
        .await;
        assert_eq!(v["code"], "stale_mailbox");
    }
    server.await.unwrap();
    close(child, client).await;
}

#[tokio::test]
async fn fallback_uses_internal_calendar_day_and_accepts_literal_text_in_mail() {
    let (home, listener, tls) = fixture().await;
    let server = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "SELECT ", "* 1 EXISTS\r\n").await;
        refuse(&mut s, "UID SEARCH SINCE 02-Jan-2026 BEFORE 03-Jan-2026").await;
        let h = format!("{HEAD}\r\n");
        step(&mut s, "FETCH 1:* ", &format!("* 1 FETCH (UID 42 INTERNALDATE \"02-Jan-2026 00:01:00 +1300\" BODY[HEADER] {{{}}}\r\n{h})\r\n", h.len())).await;
        let body = "marker {400000000}\r\n";
        step(&mut s, "UID FETCH 42 (UID BODYSTRUCTURE)", &format!("* 1 FETCH (UID 42 BODYSTRUCTURE (\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" {} 1))\r\n",body.len())).await;
        step(
            &mut s,
            "UID FETCH 42 (UID BODY.PEEK[1]<0.",
            &format!(
                "* 1 FETCH (UID 42 BODY[1]<0> {{{}}}\r\n{body})\r\n",
                body.len()
            ),
        )
        .await;
    });
    let (child, client) = home.client(None).await;
    let v = call(
        &client,
        "search_emails",
        json!({"since":"2026-01-02","before":"2026-01-03","includeBody":true,"bodyFormat":"text"}),
    )
    .await;
    server.await.unwrap();
    assert_eq!(v["messages"][0]["uid"], 42);
    assert!(
        v["messages"][0]["textContent"]
            .as_str()
            .unwrap()
            .contains("{400000000}")
    );
    close(child, client).await;
}

#[tokio::test]
async fn lost_move_ack_drops_the_session_without_replaying_the_write() {
    let (home, listener, tls) = fixture().await;
    let server = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "SELECT ", "* 1 EXISTS\r\n").await;
        step(&mut s, "UID FETCH 9 ", "* 1 FETCH (UID 9 FLAGS ())\r\n").await;
        step(&mut s, "CAPABILITY", "* CAPABILITY IMAP4rev1 MOVE\r\n").await;
        assert!(read(&mut s).await.ends_with(" UID MOVE 9 \"Work\""));
        s.get_mut().shutdown().await.unwrap();
        drop(s);
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "LIST", LIST).await;
    });
    let (child, c) = home.client(Some("move_email,list_folders")).await;
    let v = call(&c, "move_email", json!({"uids":9,"targetFolder":"Work"})).await;
    assert_eq!(v["code"], "imap_session_failed");
    assert_eq!(
        call(&c, "list_folders", json!({})).await["folders"][0]["name"],
        "INBOX"
    );
    server.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn local_route_preserves_certificate_identity_and_stored_account() {
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let tls = home.tls();
    let fixture = tokio::spawn(async move {
        let s = accept(&listener, &tls).await;
        assert_eq!(s.get_ref().get_ref().1.server_name(), Some("mail.test"));
        mailbox(s).await
    });
    let mut account = Fixture::new(10732);
    account.host = "mail.test";
    account.save(&home).await;
    fs::write(
        home.root.path().join(".env"),
        format!("IMAP_MCP_ACCOUNT_WORK_IMAP_CONNECT_ADDR={addr}\n"),
    )
    .unwrap();
    let (child, client) = home.client(None).await;
    let summary = call(&client, "list_accounts", json!({})).await;
    assert_eq!(summary["accounts"][0]["port"], 10732);
    let response = call(&client, "list_folders", json!({})).await;
    assert_eq!(response["folders"][0]["name"], "INBOX");
    close(child, client).await;
    fixture.await.unwrap();
}

#[tokio::test]
async fn local_route_rejects_certificate_valid_only_for_dial_address() {
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let tls = home.tls();
    let mut account = Fixture::new(10732);
    account.host = "other.test";
    account.save(&home).await;
    fs::write(
        home.root.path().join(".env"),
        format!("IMAP_MCP_ACCOUNT_WORK_IMAP_CONNECT_ADDR={addr}\n"),
    )
    .unwrap();
    let (child, client) = home.client(None).await;
    let fixture = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        assert!(tls.accept(socket).await.is_err());
    });
    let response = call(&client, "list_folders", json!({})).await;
    assert_eq!(response["code"], "tls_failed");
    timeout(Duration::from_secs(5), fixture)
        .await
        .unwrap()
        .unwrap();
    close(child, client).await;
}
