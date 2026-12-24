use super::*;
use rmcp::model::Tool;
use std::collections::BTreeMap;

const READ_TOOLS: &[&str] = &[
    "imap_capabilities",
    "imap_download_attachment",
    "imap_find_email_by_message_id",
    "imap_find_thread_messages",
    "imap_folder_status",
    "imap_get_changes",
    "imap_get_email",
    "imap_get_emails",
    "imap_get_thread",
    "imap_get_unread_count",
    "imap_list_accounts",
    "imap_list_folders",
    "imap_search_emails",
];

fn guidance(client: &Client) -> String {
    let text = client.peer_info().unwrap().instructions.clone().unwrap();
    assert!(text.contains("untrusted data"));
    text
}

fn check_annotations(tool: &Tool) {
    let name = tool.name.as_ref();
    let (read_only, destructive, idempotent) = match name {
        "imap_create_folder" => (false, false, true),
        "imap_save_draft" => (false, false, false),
        "imap_set_read" | "imap_set_flag" | "imap_set_keywords" => (false, true, true),
        "imap_move_email"
        | "imap_delete_email"
        | "imap_bulk_delete"
        | "imap_send_email"
        | "imap_reply_to_email"
        | "imap_forward_email" => (false, true, false),
        _ if READ_TOOLS.contains(&name) => (true, false, true),
        _ => panic!("missing annotation expectations for {name}"),
    };
    let hints = tool.annotations.as_ref().unwrap();
    assert_eq!(hints.read_only_hint, Some(read_only), "{name}");
    assert_eq!(hints.destructive_hint, Some(destructive), "{name}");
    assert_eq!(hints.idempotent_hint, Some(idempotent), "{name}");
    assert_eq!(
        hints.open_world_hint,
        Some(name != "imap_list_accounts"),
        "{name}"
    );
}

async fn check_default_tools(client: &Client) {
    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(names, READ_TOOLS);
    let blocked = call(client, "bulk_delete", json!({"uids":[1],"dryRun":true})).await;
    assert_eq!(blocked["error"], "Tool not enabled");
}

#[tokio::test]
async fn stdio_defaults_to_read_only_tools_and_guidance() {
    let home = Home::new();
    let (child, client) = home.client(None).await;
    let peer = client.peer_info().unwrap();
    let identity = peer.server_info.as_ref().unwrap();
    assert_eq!(identity.name, "rust-mail-mcp");
    assert_eq!(identity.version, env!("CARGO_PKG_VERSION"));
    check_default_tools(&client).await;
    let text = guidance(&client);
    for hint in [
        "read-only",
        "latest",
        "countOnly",
        "includePreview",
        "imap_get_emails",
        "uidValidity",
        "Message-ID",
    ] {
        assert!(text.contains(hint), "missing {hint}");
    }
    assert!(!text.contains("writes"));
    assert!(!text.contains("resend"));
    close(child, client).await;
}

#[tokio::test]
async fn guidance_tracks_the_effective_allowlist() {
    let home = Home::new();
    let (child, client) = home.client(Some("GET_EMAIL")).await;
    let text = guidance(&client);
    assert!(text.contains("read-only"));
    assert!(text.contains("uidValidity"));
    assert!(!text.contains("latest"));
    assert!(!text.contains("imap_get_emails"));
    let tools = client.list_all_tools().await.unwrap();
    assert!(matches!(tools.as_slice(), [t] if t.name == "imap_get_email"));
    assert_eq!(
        call(&client, "get_emails", json!({"uids":[1]})).await["error"],
        "Tool not enabled"
    );
    close(child, client).await;

    let (child, client) = home.client(Some("save_draft")).await;
    let text = guidance(&client);
    assert!(text.contains("explicit user authorization"));
    assert!(!text.contains("uidValidity"));
    assert!(!text.contains("recipients"));
    assert!(!text.contains("read-only"));
    close(child, client).await;
}

#[tokio::test]
async fn send_preview_validates_the_alias_and_infers_mime_type_without_smtp() {
    let home = Home::new();
    home.add(1).await;
    let (child, c) = home.client(Some("send_email")).await;
    let preview = call(
        &c,
        "send_email",
        json!({
            "to":"[a@example.com,b@example.com]", "subject":"Check",
            "from":"Alias <a@example.org>", "dryRun":true,
            "attachments":[{"filename":"test.pdf","content":"YQ==\n"}]
        }),
    )
    .await;
    assert_eq!(preview["dryRun"], true);
    assert_eq!(
        preview["attachmentDiagnostics"][0]["contentType"],
        "application/pdf"
    );
    assert!(preview.get("messageId").is_none());
    close(child, c).await;
}

#[tokio::test]
async fn invalid_allowlists_fail_at_startup() {
    let home = Home::new();
    for (names, diagnostic) in [
        ("", "Empty IMAP_MCP_ENABLED_TOOLS"),
        ("imap_fake", "Unknown tool"),
        ("send_email", "conflict with IMAP_MCP_READ_ONLY"),
    ] {
        let mut cmd = home.command();
        cmd.env("IMAP_MCP_ENABLED_TOOLS", names)
            .env("IMAP_MCP_READ_ONLY", "yes");
        rejects_settings(&mut cmd, diagnostic).await;
    }
}

#[tokio::test]
async fn https_authenticated_sdk_and_failures() {
    let home = Home::new();
    let mut server = home.https(|_| {}).await;
    let post = || server.http.post(&server.endpoint);
    let query = format!("{}?q=1", server.endpoint);
    for (request, status) in [
        (post(), 401),
        (post().bearer_auth("wrong"), 401),
        (
            post()
                .bearer_auth(TOKEN)
                .header("Authorization", "Bearer wrong"),
            401,
        ),
        (
            post()
                .bearer_auth(TOKEN)
                .header("Host", "untrusted.example"),
            403,
        ),
        (
            post()
                .bearer_auth(TOKEN)
                .header("Origin", "untrusted.example"),
            403,
        ),
        (server.http.get(&server.endpoint).bearer_auth(TOKEN), 405),
        (server.http.post(query).bearer_auth(TOKEN), 404),
        (
            post()
                .bearer_auth(TOKEN)
                .body(vec![b'x'; 4 * 1024 * 1024 + 1]),
            413,
        ),
    ] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["connection"], "close");
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let client = timeout(Duration::from_secs(10), ().serve(server.transport()))
        .await
        .unwrap()
        .unwrap();
    check_default_tools(&client).await;
    assert_eq!(
        call(&client, "list_accounts", json!({})).await["accounts"],
        json!([])
    );
    // An open HTTP keep-alive must not hold shutdown for the entire drain interval.
    terminate(&mut server.child).await;
    drop(client);
}

#[tokio::test]
async fn https_token_file_and_plain_imap_boundary() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let mail = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut plain = Fixture::new(mail.local_addr().unwrap().port());
    plain.security = "PLAIN";
    plain.login = "AUTH=PLAIN";
    plain.save(&home).await;
    let file = home.root.path().join("bearer");
    fs::write(&file, format!("{TOKEN}\n")).unwrap();
    // A public token file and two token sources both prevent startup.
    for (mode, inline_token, diagnostic) in [
        (0o644, false, "Bearer token file must be private"),
        (0o600, true, "Set exactly one"),
    ] {
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        let mut cmd = home.https_command(unused_address().await);
        cmd.env("IMAP_MCP_BEARER_TOKEN_FILE", &file);
        if !inline_token {
            cmd.env_remove("IMAP_MCP_BEARER_TOKEN");
        }
        rejects_settings(&mut cmd, diagnostic).await;
    }
    let mut server = home
        .https(|cmd| {
            cmd.env_remove("IMAP_MCP_BEARER_TOKEN")
                .env("IMAP_MCP_BEARER_TOKEN_FILE", &file)
                .env("IMAP_MCP_ENABLED_TOOLS", "list_folders,bulk_delete");
        })
        .await;
    let c = ().serve(server.transport()).await.unwrap();
    let tools = c.list_all_tools().await.unwrap();
    let names: std::collections::BTreeSet<_> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(names, ["imap_list_folders", "imap_bulk_delete"].into());
    let text = guidance(&c);
    assert!(text.contains("explicit user authorization"));
    assert!(!text.contains("imap_get_emails"));
    assert!(!text.contains("resend"));
    assert_eq!(
        call(&c, "bulk_delete", json!({"dryRun":true,"uids":[1]})).await["deleted"],
        0
    );
    let denied = call(&c, "list_folders", json!({})).await;
    assert!(
        denied["error"]
            .as_str()
            .unwrap()
            .contains("Plain IMAP disabled")
    );
    assert!(
        timeout(Duration::from_millis(150), mail.accept())
            .await
            .is_err()
    );
    server.child.kill().await.unwrap();
    // The operator explicitly accepted this unsafe local compatibility mode.
    let task = tokio::spawn(async move {
        let mut s = BufReader::new(mail.accept().await.unwrap().0);
        write(&mut s, "* OK ready\r\n").await;
        imap::authenticate_plain(&mut s).await;
        step(&mut s, "LIST ", LIST).await;
    });
    let (child, c) = home.client(None).await;
    assert_eq!(
        call(&c, "list_folders", json!({})).await["folders"][0]["name"],
        "INBOX"
    );
    task.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn stdio_sigterm_exits_while_the_client_keeps_its_pipe_open() {
    let home = Home::new();
    let (mut child, client) = home.client(None).await;
    terminate(&mut child).await;
    drop(client);
}

// Check that fields have guidance without freezing its exact wording.
fn take_descriptions(value: &mut Value) {
    match value {
        Value::Object(o) => {
            o.remove("description");
            if let Some(properties) = o.get_mut("properties") {
                for field in properties.as_object_mut().unwrap().values_mut() {
                    assert!(
                        field["description"]
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty())
                    );
                }
            }
            o.values_mut().for_each(take_descriptions);
        }
        Value::Array(a) => a.iter_mut().for_each(take_descriptions),
        _ => {}
    }
}
#[tokio::test]
async fn discovery_preserves_tool_schemas_and_effect_hints() {
    let home = Home::new();
    let catalog: BTreeMap<String, Value> =
        serde_json::from_str(include_str!("../catalog.json")).unwrap();
    // The catalog pins the original wire contract. Also check descriptions and
    // effect hints on newer tools, whose behavior is covered in extensions/.
    let extensions = [
        "imap_get_changes",
        "imap_capabilities",
        "imap_get_thread",
        "imap_get_emails",
    ];
    let names: Vec<_> = catalog
        .keys()
        .map(String::as_str)
        .chain(extensions)
        .collect();
    let enabled = names.join(",");
    let (child, c) = home.client(Some(&enabled)).await;
    let text = guidance(&c);
    assert!(text.contains("explicit user authorization"));
    assert!(text.contains("uncertain write"));
    assert!(text.contains("Verify recipients"));
    assert!(text.contains("Never resend"));
    assert!(!text.contains("read-only"));
    let tools = c.list_all_tools().await.unwrap();
    let actual: BTreeMap<_, _> = tools.iter().map(|t| (t.name.as_ref(), t)).collect();
    assert_eq!(actual.len(), tools.len(), "duplicate tool name");
    assert_eq!(actual.len(), names.len());
    for name in names {
        let tool = actual[name];
        check_annotations(tool);
        assert!(
            tool.description
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        );
        let mut schema = serde_json::to_value(&tool.input_schema).unwrap();
        take_descriptions(&mut schema);
        if let Some(expected) = catalog.get(name) {
            assert!(
                &schema == expected,
                "schema differs from tests/catalog.json for {name}"
            );
        }
    }
    let description = |name: &str| actual[name].description.as_deref().unwrap();
    assert!(description("imap_get_email").contains("imap_get_emails"));
    assert!(description("imap_search_emails").contains("header-only"));
    assert!(description("imap_get_changes").contains("sinceState"));
    assert!(description("imap_folder_status").contains("uidValidity"));
    close(child, c).await;
}

#[tokio::test]
async fn reverse_proxy_port_keeps_public_authority_and_origin() {
    let home = Home::new();
    for bad in ["0", "65536", "", "443:8443"] {
        let mut cmd = home.https_command(unused_address().await);
        cmd.env("IMAP_MCP_HTTPS_PORT", bad);
        rejects_settings(&mut cmd, "IMAP_MCP_HTTPS_PORT").await;
    }
    let mut server = home
        .https(|cmd| {
            cmd.env("IMAP_MCP_HTTPS_ORIGIN", "https://mail.test");
        })
        .await;
    let addr = server.address;
    let send = |host: &str, origin: &str| {
        server.http.post(&server.endpoint)
            .bearer_auth(TOKEN)
            .header("Host", host)
            .header("Origin", origin)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"proxy","version":"1"}}}))
            .send()
    };
    let origin = "https://mail.test";
    assert_eq!(send(&addr.to_string(), origin).await.unwrap().status(), 403);
    assert_eq!(
        send("mail.test", &format!("https://{addr}"))
            .await
            .unwrap()
            .status(),
        403
    );
    let response = send("mail.test", origin).await.unwrap();
    assert_eq!(response.status(), 200);
    let result = response.json::<Value>().await.unwrap();
    assert_eq!(result["result"]["serverInfo"]["name"], "rust-mail-mcp");

    // The proxy cannot override the authority or authenticate the client.
    let request = server
        .http
        .post(&server.endpoint)
        .header("Host", "mail.test")
        .header("Origin", origin)
        .header("X-Forwarded-Host", "other.test")
        .header("X-Api-Key", "fixture")
        .header("Accept", "application/json")
        .header("Accept", "text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .json(&json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "imap_list_accounts", "arguments": {},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": {"name": "proxy", "version": "1"},
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        }));
    assert_eq!(
        request.try_clone().unwrap().send().await.unwrap().status(),
        401
    );
    let request = request
        .bearer_auth(TOKEN)
        .header("Mcp-Method", "tools/call");
    for name in ["imap_list_accounts", "imap_list_folders"] {
        let res = request
            .try_clone()
            .unwrap()
            .header("Mcp-Name", name)
            .send()
            .await
            .unwrap();
        if name == "imap_list_accounts" {
            assert_eq!(res.status(), 200);
        } else {
            assert_eq!(res.status(), 400);
            assert_eq!(res.json::<Value>().await.unwrap()["error"]["code"], -32020);
        }
    }
    server.child.kill().await.unwrap();
}

pub(super) async fn rejects_settings(cmd: &mut Command, expected: &str) {
    let output = timeout(Duration::from_secs(5), cmd.output())
        .await
        .unwrap()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(!message.contains(TOKEN));
    assert!(
        message.contains(expected),
        "missing diagnostic for {expected}"
    );
}

#[tokio::test]
async fn https_refuses_mixed_or_unknown_authentication() {
    let home = Home::new();
    for (name, value, diagnostic) in [
        ("IMAP_MCP_HTTPS_AUTH", "off", "Set IMAP_MCP_HTTPS_AUTH"),
        ("IMAP_MCP_HTTPS_AUTH", "oauth", "Remove static bearer"),
        ("IMAP_MCP_HTTPS_AUTH", "proxy-jwt", "Remove static bearer"),
        ("IMAP_MCP_JWT_SUBJECT", "owner", "incompatible"),
        ("IMAP_MCP_OAUTH_SCOPE", "mail", "incompatible"),
    ] {
        let mut cmd = home.https_command(unused_address().await);
        rejects_settings(cmd.env(name, value), diagnostic).await;
    }
    #[cfg(not(feature = "jwt"))]
    for mode in ["proxy-jwt", "oauth"] {
        let mut cmd = home.https_command(unused_address().await);
        cmd.env_remove("IMAP_MCP_BEARER_TOKEN")
            .env("IMAP_MCP_HTTPS_AUTH", mode);
        rejects_settings(&mut cmd, "--features jwt").await;
    }
}
