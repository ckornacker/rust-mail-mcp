use crate::{
    account::{self, Account, Smtp, variable},
    error::{Error, Result},
    mail::{
        self, Compose, Format, Render,
        compose::{Purpose, compose},
    },
    mcp::parse as input,
    service::{Action, Operation, Request},
    store::{Lock, Store, Vault},
};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

fn action(request: Request) -> Action {
    let Request::Account(_, a) = request else {
        panic!()
    };
    a
}
fn operation(request: Request) -> Operation {
    let Action::Mailbox(op) = action(request) else {
        panic!()
    };
    *op
}
fn account() -> Account {
    Account {
        name: "Work Mail".into(),
        id: "a".into(),
        host: "localhost".into(),
        port: 993,
        email: "me@example.org".into(),
        user: "login".into(),
        password: account::Secret::new("private-value".to_owned()),
        allowed_from: vec!["alias@example.org".into()],
        ..Account::default()
    }
}

#[test]
fn bulk_delete_requires_a_bounded_list_of_explicit_uids() {
    for ids in [
        json!([]),
        json!(1),
        json!(["1:*"]),
        json!([1, 1]),
        json!([1, 2, "1"]),
        json!([true]),
        json!([0]),
        json!([1.2]),
        json!([4294967296u64]),
        json!(["\r\n"]),
    ] {
        assert!(input("bulk_delete", json!({"uids":ids})).is_err(), "{ids}");
    }
    for args in [
        json!({"from":"test"}),
        json!({"uids":[1],"from":"test"}),
        json!({"uids":[1],"chunkSize":0}),
        json!({"uids":[1],"dryRun":"false"}),
        json!({"uids":[1],"folder":"INBOX\r\nEXPUNGE"}),
        json!({"uids":[1],"searchAllFolders":true}),
    ] {
        assert!(input("bulk_delete", args).is_err());
    }
}

#[test]
fn writes_require_an_explicit_action_and_target() {
    for (tool, args) in [
        ("set_flag", json!({"uid":1})),
        ("set_keywords", json!({"uid":1,"keyword":"work"})),
        ("set_keywords", json!({"uid":1,"enabled":true})),
        ("set_read", json!({"uids":1})),
        ("set_read", json!({"uids":[],"read":true})),
        ("move_email", json!({"uids":1})),
        ("delete_email", json!({"uid":[3]})),
    ] {
        assert!(input(tool, args).is_err(), "{tool}");
    }
}

#[test]
fn restores_serialized_arrays_and_numeric_strings() {
    for uids in [r#"[1, "42"]"#, "[1, '42']"] {
        let args = json!({"uids":uids,"targetFolder":"Archive"});
        let Operation::Transfer(_, selection, _) = operation(input("move_email", args).unwrap())
        else {
            panic!("expected a move")
        };
        assert_eq!(
            selection.ids().iter().map(|u| u.get()).collect::<Vec<_>>(),
            [1, 42]
        );
        assert!(selection.is_batch());
    }
    let args = json!({
        "to":r#"["First, Last <f@a.org>","b@a.org"]"#,
        "subject":"",
        "cc":"['c@a.org', d@a.org]"
    });
    let Action::Outbound(_, send) = action(input("send_email", args).unwrap()) else {
        panic!("expected submission")
    };
    assert_eq!(send.to, ["First, Last <f@a.org>", "b@a.org"]);
    assert_eq!(send.cc, ["c@a.org", "d@a.org"]);
    let Operation::Read(reference, options) = operation(
        input(
            "get_email",
            json!({"uid":"4294967295","maxContentLength":"10"}),
        )
        .unwrap(),
    ) else {
        panic!()
    };
    assert_eq!(reference.uid.get(), u32::MAX);
    assert_eq!(options.body_limit, Some(10));
}

#[test]
fn protected_store_is_authenticated_atomic_and_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let mut store = Store::new(path.clone(), Lock::Exclusive).unwrap();
    let mut a = account();
    store.save(&[a.clone()]).unwrap();
    let file = path.join("accounts.enc");
    let original = fs::File::open(&file).unwrap();
    assert!(!String::from_utf8_lossy(&fs::read(&file).unwrap()).contains("private-value"));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for f in [&file, &path.join("accounts.key")] {
        assert_eq!(fs::metadata(f).unwrap().permissions().mode() & 0o777, 0o600);
    }
    a.sent_folder = Some("Envoyés".into());
    store.save(&[a]).unwrap();
    let mut changed = fs::read(&file).unwrap();
    // The old handle must still refer to the original file after a replacement.
    assert_ne!(
        original.metadata().unwrap().ino(),
        fs::metadata(&file).unwrap().ino()
    );
    assert_eq!(
        store.load().unwrap()[0].sent_folder.as_deref(),
        Some("Envoyés")
    );
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&file, &changed).unwrap();
    assert!(matches!(store.load(), Err(Error::Store)));
    assert!(fs::read(&file).unwrap() == changed);
}

#[test]
fn shared_readers_exclude_writers_and_cannot_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let mut reader = Store::new(path.clone(), Lock::Shared).unwrap();
    assert!(reader.save(&[account()]).is_err());
    assert!(fs::read_dir(&path).unwrap().next().is_none());
    drop(reader);

    let mut writer = Store::new(path.clone(), Lock::Exclusive).unwrap();
    assert!(Store::new(path.clone(), Lock::Shared).is_err());
    writer.save(&[account()]).unwrap();
    drop(writer);
    let key = path.join("accounts.key");
    let data = path.join("accounts.enc");
    let before_key = fs::read(&key).unwrap();
    let before_data = fs::read(&data).unwrap();
    let mut reader = Store::new(path.clone(), Lock::Shared).unwrap();
    let _second = Store::new(path.clone(), Lock::Shared).unwrap();
    assert!(Store::new(path, Lock::Exclusive).is_err());
    assert_eq!(reader.load().unwrap().len(), 1);
    assert!(reader.save(&[]).is_err());
    assert!(fs::read(key).unwrap() == before_key);
    assert!(fs::read(data).unwrap() == before_data);
}

#[test]
fn truncated_vault_records_and_wrong_keys_fail_closed() {
    let vault = Vault::ephemeral().unwrap();
    let encrypted = vault.seal(&account()).unwrap();
    assert!(vault.open::<Account>(&encrypted).unwrap().password.expose() == "private-value");
    for n in 0..encrypted.len() {
        assert!(vault.open::<Account>(&encrypted[..n]).is_err());
    }
    assert!(
        Vault::ephemeral()
            .unwrap()
            .open::<Account>(&encrypted)
            .is_err()
    );
}

#[test]
fn refuses_missing_or_linked_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let mut store = Store::new(path.clone(), Lock::Exclusive).unwrap();
    store.save(&[account()]).unwrap();
    drop(store);
    let key = path.join("accounts.key");
    let backup = path.join("backup");
    fs::rename(&key, &backup).unwrap();
    assert!(
        Store::new(path.clone(), Lock::Exclusive)
            .unwrap()
            .load()
            .is_err()
    );
    std::os::unix::fs::symlink(&backup, &key).unwrap();
    assert!(matches!(
        Store::new(path.clone(), Lock::Exclusive),
        Err(Error::File)
    ));
    fs::remove_file(&key).unwrap();
    fs::hard_link(backup, key).unwrap();
    assert!(matches!(
        Store::new(path, Lock::Exclusive),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn passwords_are_runtime_overrides_and_smtp_reuse_requires_opt_in() {
    let mut a = account();
    assert_eq!(
        variable("Work Mail", "IMAP_PASSWORD"),
        "IMAP_MCP_ACCOUNT_WORK_MAIL_IMAP_PASSWORD"
    );
    let runtime = a
        .clone()
        .resolved(|key| key.ends_with("PASSWORD").then_some("overridden".into()))
        .unwrap();
    assert!(runtime.imap_credentials().unwrap().1 == "overridden");
    assert!(a.imap_credentials().unwrap().1 == "private-value");
    assert!(runtime.smtp.is_none());
    a.smtp = Some(Smtp {
        host: "mail.example.org".into(),
        port: 587,
        implicit_tls: true,
        user: account::SmtpCredential::Own(String::new()),
        password: account::SmtpCredential::Own(Default::default()),
    });
    assert!(matches!(a.submission(), Err(Error::Missing(key)) if key.ends_with("SMTP_USERNAME")));
    a.smtp.as_mut().unwrap().user = account::SmtpCredential::ReuseImap;
    assert!(matches!(a.submission(), Err(Error::Missing(key)) if key.ends_with("SMTP_PASSWORD")));
    a.smtp.as_mut().unwrap().password = account::SmtpCredential::ReuseImap;
    assert!(a.submission().unwrap().2 == "private-value");
    a.password = Default::default();
    assert!(matches!(a.submission(), Err(Error::Missing(key)) if key.ends_with("IMAP_PASSWORD")));
    let populated = a
        .clone()
        .resolved(|key| key.ends_with("IMAP_PASSWORD").then_some("another".into()))
        .unwrap();
    assert!(populated.submission().unwrap().2 == "another");
    assert!(a.password.expose().is_empty());
}

#[test]
fn hosts_must_be_bare_domain_names_or_ip_addresses() {
    for host in [
        "imap://foo",
        "foo:993",
        "a b",
        "a/b",
        "a@b",
        "-x",
        "x..com",
        "foo\nbar",
    ] {
        assert!(account::host(host).is_err());
    }
    assert_eq!(account::host("::1").unwrap(), "::1");
    assert_eq!(
        account::host("MÜNCHEN.example").unwrap(),
        "xn--mnchen-3ya.example"
    );
}

#[test]
fn different_accounts_cannot_share_a_credential_variable() {
    let mut a = account();
    a.name = "WORK-MAIL".into();
    a.id = "b".into();
    assert!(account::validate_stored(&[a, account()]).is_err());
}
fn send(args: Value) -> Result<mail::compose::Outgoing> {
    let Action::Outbound(_, c) = action(input("send_email", args)?) else {
        panic!("expected outbound mail")
    };
    compose(&account(), Purpose::New, *c)
}

#[test]
fn one_allowlisted_sender_only() {
    for from in [
        "bad@example.org",
        "login",
        "a@b.org, me@example.org",
        "evil@x.org <me@example.org>",
        "alias@example.org\r\nBcc: other@example.org",
        "X <a@x.org> <me@example.org>",
    ] {
        assert!(send(json!({"from":from,"to":"ok@example.org","subject":"x"})).is_err());
    }
    let m =
        send(json!({"from":"Name <ALIAS@example.org>","to":["a@example.org"],"subject":"test"}))
            .unwrap();
    assert_eq!(m.sender, "ALIAS@example.org");
}

#[test]
fn attachment_inputs_require_valid_inline_data_and_safe_headers() {
    for part in [
        json!({"path":"/etc/passwd","content":"YQ=="}),
        json!({"url":"https://example.org","content":"YQ=="}),
        json!({"content":"YQ==","contentType":null}),
        json!({"content":"bad"}),
        json!({"content":""}),
        json!({"content":"YQ==","contentDisposition":"inline","cid":"a\r\nb"}),
        json!({"content":"YQ==","contentDisposition":"inline"}),
        json!({"content":"YQ==","contentType":"text/plain\r\nx: y"}),
    ] {
        let mut part = part;
        part["filename"] = json!("a.txt");
        assert!(send(json!({"to":"x@example.org","subject":"x","attachments":[part]})).is_err());
    }
    assert!(
        input(
            "download_attachment",
            json!({"uid":42,"filename":"x","savePath":"destination"})
        )
        .is_err()
    );
}
// Adapt synthetic RFC 5322 input to the same section representation that
// the IMAP fixtures populate from real BODYSTRUCTURE and partial FETCH.
fn sections(raw: &[u8]) -> Result<mail::parts::Sections> {
    let msg = mail::parser().parse(raw).ok_or(Error::Mime)?;
    let mut sections = mail::parts::Sections {
        headers: msg
            .root()
            .parts()
            .next()
            .ok_or(Error::Mime)?
            .raw_headers()
            .to_vec(),
        ..Default::default()
    };
    let body = msg.root().parts().filter(|p| {
        matches!(
            p.kind(),
            mail_parser::PartKind::Text | mail_parser::PartKind::Html
        ) && !p.is_attachment()
    });
    for (index, (p, attachment)) in body
        .map(|p| (p, false))
        .chain(mail::attachments(&msg).map(|p| (p, true)))
        .enumerate()
    {
        let part = index.to_string();
        sections.data.insert(part.clone(), p.raw_body().to_vec());
        sections.parts.push(mail::parts::Part {
            part,
            attachment,
            inline: p.is_inline(),
            content_type: mail::content_type(&p),
            content_id: p.content_id().map(str::to_owned),
            filename: p.attachment_name().map(str::to_owned),
            encoding: Some(p.encoding()),
            charset: p
                .content_type()
                .and_then(|v| v.attribute("charset"))
                .unwrap_or("utf-8")
                .into(),
            encoded_size: u32::try_from(p.raw_body().len()).unwrap(),
        });
    }
    Ok(sections)
}
fn download_fixture(raw: &[u8], name: &str) -> Result<mail::Download> {
    let mut item = sections(raw)?;
    let part = item
        .parts
        .into_iter()
        .find(|p| p.matches(name))
        .ok_or(Error::Mime)?;
    let data = item.data.remove(&part.part).ok_or(Error::Mime)?;
    part.download(data)
}

#[test]
fn inline_images_roundtrip_even_when_the_parser_classifies_them_as_body_media() {
    let m = send(json!({
        "to":"x@example.org","subject":"x","html":"<img src=\"cid:foo\">",
        "attachments":[{"filename":"../img.png","contentDisposition":"inline","content":" YWJj\r\n","cid":"foo"}]
    })).unwrap();
    let image = download_fixture(&m.raw, "<foo>").unwrap();
    assert_eq!(image.name, "img.png");
    assert_eq!(image.content, "YWJj");
    let f = compose(
        &account(),
        Purpose::Forward(m.raw),
        Compose {
            to: vec!["other@example.org".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(download_fixture(&f.raw, "foo").unwrap().content, "YWJj");
}

#[test]
fn unicode_filenames_and_text_preview() {
    let raw = send(json!({
        "subject":"Files","to":"x@example.org",
        "attachments":[{"filename":"rätsel.txt","content":"YWJj"}]
    }))
    .unwrap()
    .raw;
    assert_eq!(
        download_fixture(&raw, "ra\u{308}tsel.txt").unwrap().content,
        "YWJj"
    );
    let opts = Render {
        attachment_text: Some(2),
        ..Render::default()
    };
    let out = sections(&raw).unwrap().email(7, None, &opts).unwrap();
    let out = serde_json::to_value(out).unwrap();
    assert_eq!(out["attachments"][0]["textContent"], "ab");
    assert_eq!(out["attachments"][0]["textContentTruncated"], true);
}

#[test]
fn bcc_is_deduplicated_and_crlf_is_canonical() {
    let mut a = account();
    a.default_bcc = vec!["Audit@example.org".into()];
    let m = compose(
        &a,
        Purpose::Draft,
        Compose {
            bcc: vec!["audit@example.org".into()],
            text: Some("A\nB\r\nC".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(m.recipients, ["audit@example.org"]);
    assert!(!m.raw.windows(2).any(|s| s[1] == b'\n' && s[0] != b'\r'));
    assert!(!m.raw.windows(3).any(|s| s == b"\r\r\n"));
    assert!(
        mail::parser()
            .parse(&m.raw)
            .unwrap()
            .bcc()
            .unwrap()
            .contains("audit@example.org")
    );
}

#[test]
fn excerpts_skip_blank_parts_and_tracking_links() {
    let html = format!(
        "<head><style>{}</style></head><p>shown",
        "a{b:c}".repeat(200)
    );
    let multipart = |plain: &str, html: &str| {
        let raw = format!(
            "Content-Type: multipart/alternative; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\n{plain}\r\n--x\r\nContent-Type: text/html\r\n\r\n{html}\r\n--x--\r\n"
        );
        let item = sections(raw.as_bytes()).unwrap();
        let part = item.preview_part().unwrap();
        part.preview(&item.data[&part.part], 200).unwrap()
    };
    let tracking = "https://click.example.org/?utm_source=x&id=1";
    assert_eq!(multipart(" \r\n ", &html), "shown");
    assert_eq!(
        multipart("short but real", "<p>other version"),
        "short but real"
    );
    let long = format!(
        "{tracking}\r\nYour booking <{tracking}> is confirmed. {}",
        "x".repeat(99)
    );
    assert!(multipart(&long, &html).starts_with("Your booking is confirmed."));
    assert_eq!(multipart(tracking, "<p>x"), tracking);
}

#[test]
fn unreadable_html_is_reported_instead_of_returning_nothing() {
    let render = |body: &str, format, truncated| {
        let mut item =
            sections(format!("Content-Type: text/html\r\n\r\n{body}").as_bytes()).unwrap();
        item.truncated = truncated;
        let opts = Render {
            body_format: format,
            ..Render::default()
        };
        serde_json::to_value(item.email(1, None, &opts).unwrap()).unwrap()
    };
    let blank = "<img src='https://example.org/x.png'>";
    for format in [Format::Markdown, Format::Auto, Format::Text] {
        let warning = render(blank, format, false)["bodyWarning"].clone();
        assert!(warning.as_str().unwrap().contains("bodyFormat=html"));
        let warning = render(blank, format, true)["bodyWarning"].clone();
        assert!(warning.as_str().unwrap().contains("Raise the length limit"));
        assert!(
            render("<p>shown", format, true)
                .get("bodyWarning")
                .is_none()
        );
    }
    assert!(
        render(blank, Format::Html, false)
            .get("bodyWarning")
            .is_none()
    );
}

#[test]
fn html_defaults_to_visible_markdown_and_unfolds_repeated_headers() {
    let data=b"Content-Type: text/html; charset=utf-8\r\nX-Trace: a\r\n continue\r\nX-Trace: b\r\n\r\n<p style='display:none'>hidden</p><p>Hello &amp; <strong>hi</strong></p><img alt='alt'><script>bad</script>";
    let mut opts = Render {
        include_headers: true,
        ..Render::default()
    };
    let item = sections(data).unwrap();
    let msg = item.email(1, None, &opts).unwrap();
    let msg = serde_json::to_value(msg).unwrap();
    let text = msg["markdownContent"].as_str().unwrap();
    assert!(text.contains("Hello & **hi**") && text.contains("alt"));
    assert!(!text.contains("hidden") && !text.contains("bad") && msg.get("htmlContent").is_none());
    assert_eq!(msg["headers"]["x-trace"], json!(["a continue", "b"]));
    opts.body_format = Format::Html;
    let html = item.render(&opts, true).unwrap().html_content.unwrap();
    assert!(html.contains("<strong>hi</strong>"));
}

#[test]
fn malformed_utf8_is_replaced_before_counting_characters() {
    let raw = b"Content-Type: text/plain; charset=utf-8\r\n\r\n\xc3\xa4\xffmore";
    let opts = Render {
        body_format: Format::Text,
        body_limit: Some(2),
        ..Render::default()
    };
    let body = sections(raw).unwrap().render(&opts, true).unwrap();
    assert_eq!(body.text_content.as_deref(), Some("ä\u{fffd}"));
    assert_eq!(
        serde_json::to_value(body).unwrap()["contentTruncated"]["text"],
        true
    );
}

#[test]
fn workload_html_render() {
    let raw=format!("Content-Type: text/html; charset=utf-8\r\nSubject: Workload\r\n\r\n{}",r#"<table><tr><td><span style="display:none">ad</span><strong>Product</strong> <img alt="item"><a href="https://example.org">Details</a></td></tr></table>"#.repeat(800));
    let n = if cfg!(debug_assertions) { 2 } else { 100 };
    let now = std::time::Instant::now();
    for _ in 0..n {
        let item = sections(std::hint::black_box(raw.as_bytes())).unwrap();
        let v = item.email(1, None, &Render::default()).unwrap();
        let rendered = v.body.markdown_content.unwrap();
        assert!(rendered.contains("**Product**"));
        assert_eq!(rendered.len(), Render::default().body_limit());
    }
    eprintln!(
        "Rendered {n} HTML emails of {} bytes each in {:?}",
        raw.len(),
        now.elapsed()
    );
}

#[test]
fn rejects_header_controls_and_ambiguous_envelopes() {
    for to in [
        "a@example.org\r\nBcc: other@example.org",
        "a@example.org,",
        "Bob <a@example.org",
        "A <a@example.org> other@example.org",
        "a@example.org\n",
    ] {
        assert!(send(json!({"to":to,"subject":"Confirm"})).is_err());
    }
    for subject in ["Test\nCc: evil@example.org", "line\rbreak", "line\0break"] {
        assert!(send(json!({"to":"r@example.org","subject":subject})).is_err());
    }
    let valid =
        send(json!({"to":"\"Doe, Jane\" <jane@example.org>, other@example.org","subject":"Hello"}))
            .unwrap();
    assert_eq!(valid.recipients, ["jane@example.org", "other@example.org"]);
}

#[test]
fn request_limits_accept_the_maximum_and_reject_one_more() {
    let check = |tool: &str, max: usize, args: fn(usize) -> Value| {
        assert!(input(tool, args(max)).is_ok(), "{tool} rejected its limit");
        assert!(
            input(tool, args(max + 1)).is_err(),
            "{tool} accepted an oversized request"
        );
    };
    check(
        "find_email_by_message_id",
        25,
        |n| json!({"accountId":"a","messageId":"m","folders":vec!["INBOX";n]}),
    );
    check("search_emails", 64, |n| json!({"keywords":vec!["label";n]}));
    check("search_emails", 1000, |n| json!({"limit":n}));
    check(
        "get_email",
        1_000_000,
        |n| json!({"uid":1,"maxContentLength":n}),
    );
    let batch = |n| json!({"uids":(1..=n).collect::<Vec<_>>()});
    check("get_emails", 100, batch);
    check("bulk_delete", 5000, batch);
}

#[test]
fn delete_rejects_null_selectors_invalid_generations_and_unknown_fields() {
    for args in [
        json!({"uid":1,"accountId":null}),
        json!({"uid":1,"uidValidity":null}),
        json!({"uid":1,"uidValidity":0}),
        json!({"uid":1,"uidValidity":4294967296u64}),
        json!({"uid":1,"folder":null}),
        json!({"uid":1,"unknown":true}),
        json!({"uid":1,"uids":[1,2]}),
        json!({"uid":1,"criteria":"ALL"}),
        json!({"uid":"1:*"}),
    ] {
        assert!(
            input("delete_email", args.clone()).is_err(),
            "accepted {args}"
        );
    }
}

#[test]
fn display_names_cannot_change_sender_or_recipient_count() {
    let m=send(json!({"from":"\"Me @ Home\" <alias@example.org>", "to":"\"R&D @ Work, Team\" <mail@example.org>", "subject":"x"})).unwrap();
    assert_eq!(m.sender, "alias@example.org");
    assert_eq!(m.recipients, ["mail@example.org"]);
    for bad in [
        "\"bad @x <x@example.org>",
        "Name\" <mail@example.org>",
        "a@b.org <me@example.org>",
        "\"display\" <mail@example.org>>",
    ] {
        assert!(send(json!({"to":bad,"subject":"x"})).is_err());
    }
    assert!(send(json!({"from":"\"me@example.org\" <not-allowed@example.org>","to":"ok@example.org","subject":"x"})).is_err());
}

#[test]
fn stringified_lists_reject_mixed_types_ranges_and_duplicate_uids() {
    for bad in [
        "[1, '2]",
        "[1,2.0]",
        "[1,true]",
        "[1,2:*]",
        "[1, '01']",
        "[1,,3]",
    ] {
        assert!(input("set_read", json!({"uids":bad,"read":true})).is_err());
    }
    assert!(input("send_email", json!({"to":"[1,2]","subject":""})).is_err());
}

#[test]
fn custom_keywords_exclude_system_flags_and_imap_syntax_on_reads_and_writes() {
    for bad in [
        "\\Seen",
        "\\Deleted",
        "*",
        "%",
        "a b",
        "foo\r\nEXPUNGE",
        "a]",
        "a)",
        "a\"",
    ] {
        assert!(
            input(
                "set_keywords",
                json!({"uid":1,"keyword":bad,"enabled":true})
            )
            .is_err()
        );
        assert!(input("search_emails", json!({"keywords":[bad]})).is_err());
    }
}

#[test]
fn rejects_ambiguous_search_and_fetch_options() {
    for (index, args) in [
        json!({"from":"test\r\n"}),
        json!({"orderBy":"from","latest":true}),
        json!({"cursor":"abc"}),
        json!({"orderBy":"uid","cursor":""}),
        json!({"orderBy":"uid","cursor":"a".repeat(32769)}),
        json!({"orderBy":"uid","searchAllFolders":true}),
        json!({"direction":"asc"}),
        json!({"includePreview":true,"includeBody":true}),
        json!({"includePreview":true,"previewMaxLength":0}),
        json!({"includePreview":true,"previewMaxLength":1001}),
        json!({"previewMaxLength":20}),
        json!({"includeAttachments":"full"}),
        json!({"countOnly":true,"includeSize":true}),
        json!({"countOnly":true,"latest":true}),
        json!({"header":{"name":"X) ALL","value":"hello"}}),
        json!({"header":{"name":"Subject","value":"x\r\nEXPUNGE"}}),
        json!({"uidRange":{"start":4,"end":2}}),
        json!({"uidRange":{"start":0,"end":2}}),
        json!({"uidRange":{"start":1,"end":2},"searchAllFolders":true}),
        json!({"anyOf":[]}),
        json!({"anyOf":[{}]}),
        json!({"anyOf":[{"seen":null,"flagged":true}]}),
        json!({"anyOf":[{"anyOf":[{"from":"a"}]}]}),
        json!({"anyOf":vec![json!({"subject":"x"});17]}),
        json!({"exclude":{"to":"x\nLOGIN"}}),
        json!({"exclude":{}}),
        json!({"cc":"x\u{0}foo"}),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(input("search_emails", args).is_err(), "case {index}");
    }
    assert!(input("get_changes", json!({"sinceState":""})).is_err());
    assert!(input("capabilities", json!({"quotaFolder":"INBOX\r\nLOGOUT"})).is_err());
}

#[test]
fn state_tokens_reject_tampering_wrong_types_and_other_vaults() {
    let a = Vault::ephemeral().unwrap();
    let b = Vault::ephemeral().unwrap();
    let token = a.token(&"Private folder").unwrap();
    assert_eq!(a.decode::<String>(&token).unwrap(), "Private folder");
    assert!(token != a.token(&"Private folder").unwrap());
    assert!(b.decode::<String>(&token).is_err());
    assert!(a.decode::<u32>(&token).is_err());
    let mut broken = token;
    let middle = broken.len() / 2;
    let replacement = if broken.as_bytes()[middle] == b'A' {
        "B"
    } else {
        "A"
    };
    broken.replace_range(middle..=middle, replacement);
    for invalid in [broken, String::new(), "a".repeat(32769), "#".into()] {
        assert!(a.decode::<String>(&invalid).is_err());
    }
}

#[test]
fn hidden_folders_are_a_validated_runtime_override() {
    let a = account();
    let hide = |value: &str| {
        a.clone().resolved(|key| {
            (key == "IMAP_MCP_ACCOUNT_WORK_MAIL_HIDDEN_FOLDERS").then(|| value.to_owned())
        })
    };
    let runtime = hide("INBOX, All Mail").unwrap();
    assert_eq!(runtime.hidden_folders, ["INBOX", "All Mail"]);
    for invalid in ["", "INBOX,", "a\nb"] {
        assert!(hide(invalid).is_err());
    }
    assert!(account::validate_stored(&[runtime]).is_err());
}

#[test]
fn connect_address_changes_only_the_tcp_destination() {
    let a = account();
    let route = |value: &str| {
        a.clone().resolved(|key| {
            (key == "IMAP_MCP_ACCOUNT_WORK_MAIL_IMAP_CONNECT_ADDR").then(|| value.to_owned())
        })
    };
    let runtime = route("[::1]:1993").unwrap();
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::new(temp.path().join("config"), Lock::Exclusive).unwrap();
    store.save(std::slice::from_ref(&a)).unwrap();
    assert!(store.save(std::slice::from_ref(&runtime)).is_err());
    assert!(store.load().unwrap()[0].imap_connect_addr.is_none());
    assert_eq!(runtime.host, a.host);
    assert_eq!(runtime.port, a.port);
    assert_eq!(
        runtime.imap_connect_addr,
        Some("[::1]:1993".parse().unwrap())
    );
    for addr in [
        "localhost:993",
        "127.0.0.1:0",
        "[::]:993",
        "127.0.0.1",
        "224.1.1.1:9",
        "",
    ] {
        assert!(route(addr).is_err());
    }
    for security in [account::Security::Plain, account::Security::Opportunistic] {
        let local = Account {
            security,
            ..a.clone()
        };
        assert!(
            local
                .resolved(|key| key
                    .ends_with("CONNECT_ADDR")
                    .then(|| "127.0.0.1:993".into()))
                .is_err()
        );
    }
}

#[test]
fn malformed_originals_can_still_be_answered_and_forwarded() {
    let raw = "From: =?utf-8?Q?A=0AB?= <a@example.org>\r\n\
        Subject: =?utf-8?Q?one=0Atwo?=\r\n\
        Message-ID: <a b@example.org>\r\n\
        References: <\"@example.org> <ok@example.org>\r\n\
        Content-Type: multipart/mixed; boundary=X\r\n\r\n\
        --X\r\nContent-Disposition: attachment; filename=\"a \\\"b\\\".pdf\"\r\n\r\nabc\r\n--X--\r\n";
    let answer = |purpose, to: &[&str]| {
        let c = Compose {
            to: to.iter().map(ToString::to_string).collect(),
            ..Default::default()
        };
        compose(&account(), purpose, c).unwrap()
    };
    let reply = answer(Purpose::Reply(raw.into()), &[]);
    assert_eq!(reply.recipients, ["a@example.org"]);
    let reply = mail::parser().parse(&reply.raw).unwrap();
    assert_eq!(reply.subject(), Some("Re: one two"));
    assert_eq!(mail::ids(reply.references()), ["<ok@example.org>"]);
    let forward = answer(Purpose::Forward(raw.into()), &["b@example.org"]);
    let file = download_fixture(&forward.raw, "a _b_.pdf").unwrap();
    assert_eq!(file.size, 3);
}
