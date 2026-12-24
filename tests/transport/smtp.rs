use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

async fn smtp_fixture(
    listener: &TcpListener,
    tls: &TlsAcceptor,
    upgrade: bool,
    credentials: &[u8],
    recipients: &[&str],
) -> Vec<u8> {
    let mut s = if upgrade {
        let mut plain = BufReader::new(listener.accept().await.unwrap().0);
        write(&mut plain, "220 mail.example.org ESMTP ready\r\n").await;
        let peer = plain.get_ref().peer_addr().unwrap().ip();
        assert!(read(&mut plain).await == format!("EHLO [{peer}]"));
        write(
            &mut plain,
            "250-mail.example.org\r\n250-AUTH PLAIN\r\n250 STARTTLS\r\n",
        )
        .await;
        assert!(read(&mut plain).await == "STARTTLS");
        write(&mut plain, "220 start TLS\r\n").await;
        BufReader::new(tls.accept(plain.into_inner()).await.unwrap())
    } else {
        let mut s = accept(listener, tls).await;
        write(&mut s, "220 mail.example.org ESMTP ready\r\n").await;
        s
    };
    let peer = s.get_ref().get_ref().0.peer_addr().unwrap().ip();
    assert!(read(&mut s).await == format!("EHLO [{peer}]"));
    write(&mut s, "250-mail.example.org\r\n250 AUTH PLAIN LOGIN\r\n").await;
    let auth = read(&mut s).await;
    let plain = auth
        .strip_prefix("AUTH PLAIN ")
        .expect("expected SMTP PLAIN");
    assert!(
        STANDARD.decode(plain).unwrap() == credentials,
        "wrong SMTP credentials"
    );
    write(&mut s, "235 2.7.0 success\r\n").await;
    let mut data = vec![];
    // An empty envelope is the CLI authentication check. Only QUIT is allowed.
    if !recipients.is_empty() {
        assert!(read(&mut s).await.starts_with("MAIL FROM:<me@example.org>"));
        write(&mut s, "250 ok\r\n").await;
        let mut envelope = Vec::new();
        loop {
            let command = read(&mut s).await;
            if command == "DATA" {
                break;
            }
            let address = command
                .strip_prefix("RCPT TO:<")
                .and_then(|s| s.strip_suffix('>'))
                .expect("expected recipient");
            envelope.push(address.to_owned());
            write(&mut s, "250 ok\r\n").await;
        }
        envelope.sort_unstable();
        assert_eq!(envelope, recipients);
        write(&mut s, "354 go ahead\r\n").await;
        loop {
            let line = read(&mut s).await;
            if line == "." {
                break;
            }
            data.extend_from_slice(line.strip_prefix('.').unwrap_or(&line).as_bytes());
            data.extend_from_slice(b"\r\n");
            assert!(data.len() < 1024 * 1024);
        }
        write(&mut s, "250 accepted\r\n").await;
    }
    assert!(read(&mut s).await == "QUIT");
    write(&mut s, "221 bye\r\n").await;
    data
}

#[tokio::test]
async fn smtp_starttls_submission_replies_forwards_and_sent_copy() {
    let home = Home::new();
    let imap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let smtp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut a = Fixture::new(imap.local_addr().unwrap().port());
    a.smtp = Some((smtp.local_addr().unwrap().port(), false, true));
    a.save(&home).await;
    let tls = home.tls();
    let imap_task = tokio::spawn(async move { mailbox(accept(&imap, &tls).await).await });
    let tls = home.tls();
    let smtp_task = tokio::spawn(async move {
        let reused = b"\0custom_login\0fixture";
        smtp_fixture(&smtp, &tls, true, reused, &[]).await;
        let mut received = vec![];
        for recipients in [
            &["audit@example.org", "to@example.org"][..],
            &[
                "audit@example.org",
                "bob@example.org",
                "other@example.org",
                "reply@example.org",
            ],
            &["audit@example.org", "new@example.org"],
        ] {
            received.push(smtp_fixture(&smtp, &tls, true, reused, recipients).await);
        }
        received
    });
    let result = home
        .command()
        .args(["test-smtp", "Work"])
        .output()
        .await
        .unwrap();
    assert!(result.status.success());
    let (child, c) = home
        .client(Some("send_email,reply_to_email,forward_email"))
        .await;
    let args = json!({
        "subject":"hello","to":"to@example.org","text":"line\n.\nlast",
        "html":"<img src=\"cid:pic\">",
        "attachments":[{"filename":"dot.png","content":"YWJj","cid":"pic","contentDisposition":"inline"}]
    });
    let send = call(&c, "send_email", args).await;
    assert_eq!(send["sentFolder"], "Gesendet");
    let reply = call(
        &c,
        "reply_to_email",
        json!({"uid":42,"replyAll":true,"text":"Answer"}),
    )
    .await;
    let forward = call(
        &c,
        "forward_email",
        json!({"uid":42,"to":"new@example.org","text":"<comment>"}),
    )
    .await;
    close(child, c).await;
    let log = imap_task.await.unwrap();
    let received = smtp_task.await.unwrap();
    assert_eq!(log.append.len(), 3);
    let parser = mail_parser::MessageParser::new();
    for (n, result) in [send, reply, forward].iter().enumerate() {
        assert_eq!(result["savedToSent"], true);
        let sent = parser.parse(&log.append[n]).unwrap();
        let data = parser.parse(&received[n]).unwrap();
        assert!(sent.bcc().unwrap().contains("audit@example.org"));
        assert!(data.bcc().is_none());
        assert_eq!(sent.message_id(), data.message_id());
        assert_eq!(
            result["messageId"],
            format!("<{}>", data.message_id().unwrap())
        );
        assert_eq!(data.date().unwrap(), sent.date().unwrap());
    }
    let email = parser.parse(&received[0]).unwrap();
    assert!(
        email
            .body_text(0)
            .unwrap()
            .lines()
            .eq(["line", ".", "last"])
    );
    assert!(email.parts().any(|a| a.content_id() == Some("pic")
        && a.decoded().as_ref() == b"abc"
        && a.is_inline()
        && a.attachment_name() == Some("dot.png")));
    let reply = parser.parse(&received[1]).unwrap();
    assert!(reply.to().unwrap().contains("reply@example.org"));
    assert!(reply.to().unwrap().contains("bob@example.org"));
    assert!(reply.cc().unwrap().contains("other@example.org"));
    assert!(!reply.to().unwrap().contains("me@example.org"));
    assert_eq!(reply.in_reply_to().unwrap().first(), Some("m@example.org"));
    assert!(
        reply
            .references()
            .unwrap()
            .iter()
            .eq(["p@example.org", "m@example.org"])
    );
    let fwd = parser.parse(&received[2]).unwrap();
    assert!(
        fwd.attachments()
            .any(|p| p.attachment_name() == Some("notes.txt"))
    );
    assert!(fwd.body_html(0).unwrap().contains("&lt;comment&gt;"));
}

#[tokio::test]
async fn implicit_smtp_commit_is_reported_even_if_sent_fails() {
    let home = Home::new();
    let smtp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut a = Fixture::new(1);
    a.user = ":env";
    a.smtp = Some((smtp.local_addr().unwrap().port(), true, false));
    a.save(&home).await;
    let tls = home.tls();
    let task = tokio::spawn(async move {
        let data = smtp_fixture(
            &smtp,
            &tls,
            false,
            b"\0outgoing\0smtp-only",
            &["audit@example.org", "r@example.org"],
        )
        .await;
        let parsed = mail_parser::MessageParser::new().parse(&data).unwrap();
        let id = format!("<{}>", parsed.message_id().unwrap());
        assert!(
            timeout(Duration::from_millis(250), smtp.accept())
                .await
                .is_err()
        );
        id
    });
    let (child, c) = home.client(Some("send_email")).await;
    let v = call(
        &c,
        "send_email",
        json!({"to":"r@example.org","subject":"Hello"}),
    )
    .await;
    assert_eq!(v["success"], true);
    assert_eq!(v["savedToSent"], false);
    assert!(
        v["sentSaveError"]
            .as_str()
            .unwrap()
            .contains("IMAP_MCP_ACCOUNT_WORK_IMAP_USERNAME")
    );
    assert_eq!(v["messageId"], task.await.unwrap());
    close(child, c).await;
}

#[tokio::test]
async fn smtp_refusal_aborts_before_data_and_disconnect_is_never_retried() {
    let home = Home::new();
    let smtp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut a = Fixture::new(1);
    a.smtp = Some((smtp.local_addr().unwrap().port(), true, true));
    a.save(&home).await;
    let tls = home.tls();
    let task = tokio::spawn(async move {
        for rejection in ["sender", "recipient", "message", "disconnect"] {
            let mut s = accept(&smtp, &tls).await;
            write(&mut s, "220 fixture ESMTP ready\r\n").await;
            assert!(read(&mut s).await.starts_with("EHLO "));
            write(&mut s, "250-fixture\r\n250 AUTH PLAIN\r\n").await;
            assert!(read(&mut s).await.starts_with("AUTH PLAIN "));
            write(&mut s, "235 authenticated\r\n").await;
            assert!(read(&mut s).await.starts_with("MAIL FROM:"));
            if rejection == "sender" {
                write(&mut s, "550 confidential-server-detail\r\n").await;
                assert!(read(&mut s).await.is_empty());
                continue;
            }
            write(&mut s, "250 ok\r\n").await;
            assert!(read(&mut s).await.starts_with("RCPT TO:"));
            write(&mut s, "250 ok\r\n").await;
            assert!(read(&mut s).await.starts_with("RCPT TO:"));
            if rejection == "recipient" {
                write(&mut s, "550 confidential-server-detail\r\n").await;
                assert!(read(&mut s).await == "RSET");
                write(&mut s, "250 reset ok\r\n").await;
                assert!(read(&mut s).await.is_empty());
                continue;
            }
            write(&mut s, "250 ok\r\n").await;
            assert!(read(&mut s).await == "DATA");
            write(&mut s, "354 begin\r\n").await;
            let mut finished = false;
            for _ in 0..100 {
                if read(&mut s).await == "." {
                    finished = true;
                    break;
                }
            }
            assert!(finished);
            if rejection == "message" {
                write(&mut s, "554 confidential-server-detail\r\n").await;
                assert!(read(&mut s).await.is_empty());
                continue;
            }
            // Lose the final acceptance reply after reading the entire message.
            s.get_mut().shutdown().await.unwrap();
        }
        assert!(
            timeout(Duration::from_millis(300), smtp.accept())
                .await
                .is_err()
        );
    });
    let (child, c) = home.client(Some("send_email")).await;
    for code in [
        "sender_rejected",
        "recipient_rejected",
        "message_rejected",
        "delivery_uncertain",
    ] {
        let v = call(
            &c,
            "send_email",
            json!({"subject":"Example","to":"to@example.org"}),
        )
        .await;
        assert_eq!(v["code"], code);
        assert!(!v.to_string().contains("confidential-server-detail"));
    }
    task.await.unwrap();
    close(child, c).await;
}
