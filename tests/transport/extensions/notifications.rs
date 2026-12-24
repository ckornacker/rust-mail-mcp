use super::*;
use rmcp::{
    model::{
        ErrorCode, GetMeta, ReadResourceRequestParams, ResourceContents, ServerNotification,
        SubscriptionFilter,
    },
    service::ServiceError,
};

// After an expunge, returning to the original message count is an arrival.
const AFTER_EXPUNGE: &str = "+ idling\r\n* 3 EXISTS\r\n* 1 EXPUNGE\r\n* 3 EXISTS\r\n";

#[tokio::test]
async fn stdio_reports_arrivals_before_the_idle_continuation() {
    let (home, listener, tls) = fixture().await;
    let (child, client) = Home::stdio_client(home.command(), discover()).await;
    check_stream(listener, tls, "* 4 EXISTS\r\n+ idling\r\n", child, client).await;
}

#[tokio::test]
async fn authenticated_https_reports_arrivals_after_an_expunge() {
    let (home, listener, tls) = fixture().await;
    let server = home.https(|_| {}).await;
    let client = ().serve_with_lifecycle(server.transport(), discover()).await.unwrap();
    check_stream(listener, tls, AFTER_EXPUNGE, server.child, client).await;
}

#[cfg(feature = "jwt")]
#[tokio::test]
async fn jwt_proxy_stream_delivers_inbox_updates() {
    let (home, listener, tls) = fixture().await;
    let (child, client, _issuer) = crate::jwt::notification_client(&home).await;
    check_stream(listener, tls, AFTER_EXPUNGE, child, client).await;
}

async fn check_stream(
    listener: TcpListener,
    tls: TlsAcceptor,
    idle_reply: &'static str,
    child: Child,
    c: Client,
) {
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "CAPABILITY", CAPS).await;
        step(&mut s, "SELECT \"INBOX\"", SELECTED).await;
        assert!(read(&mut s).await.ends_with(" IDLE"));
        write(&mut s, idle_reply).await;
        let mut regular = accept(&listener, &tls).await;
        login(&mut regular).await;
        step(
            &mut regular,
            "STATUS ",
            "* STATUS \"INBOX\" (MESSAGES 3 UNSEEN 1 UIDVALIDITY 34 UIDNEXT 91)\r\n",
        )
        .await;
        step(&mut regular, "SELECT ", SELECTED).await;
        assert!(read(&mut s).await.is_empty());
    });
    let caps = &c.peer_info().unwrap().capabilities;
    assert_eq!(caps.resources.as_ref().unwrap().subscribe, Some(true));
    let resources = c.list_all_resources().await.unwrap();
    let [inbox] = resources.as_slice() else {
        panic!("expected one inbox")
    };
    let uri = inbox.uri.clone();
    assert!(uri.starts_with("mailbox://inbox/"));
    let filter = SubscriptionFilter::builder()
        .resource_subscription(uri.clone())
        .resource_subscription("mailbox://inbox/unknown")
        .build();
    let mut sub = c.listen(filter).await.unwrap();
    assert_eq!(
        sub.acknowledged().resource_subscriptions,
        Some(vec![uri.clone()])
    );
    let event = timeout(Duration::from_secs(5), sub.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    // Only the SDK's subscription ID belongs alongside the inbox URI.
    assert_eq!(event.get_meta().len(), 1);
    let ServerNotification::ResourceUpdatedNotification(note) = event else {
        panic!("wrong notification")
    };
    assert!(note.params.uri == uri);
    let status = c
        .read_resource(ReadResourceRequestParams::new(&uri))
        .await
        .unwrap();
    let [
        ResourceContents::TextResourceContents {
            text,
            uri: returned,
            mime_type,
            ..
        },
    ] = status.contents.as_slice()
    else {
        panic!("expected one JSON inbox status")
    };
    assert!(returned == &uri);
    assert_eq!(mime_type.as_deref(), Some("application/json"));
    let data: Value = serde_json::from_str(text).unwrap();
    assert_eq!(data["folder"], "INBOX");
    assert_eq!(data["uidValidity"], 34);
    assert_eq!(data["uidNext"], 91);
    assert_eq!(data["messages"]["unseen"], 1);
    sub.cancel().await.unwrap();
    task.await.unwrap();
    close(child, c).await;
}

#[tokio::test]
async fn resource_policy_cannot_bypass_a_restricted_tool_list() {
    let (home, listener, _) = fixture().await;
    // Learn the actual URI, then try it directly under each restricted policy.
    let (legacy, c) = home.client(None).await;
    let caps = &c.peer_info().unwrap().capabilities;
    assert_eq!(caps.resources.as_ref().unwrap().subscribe, None);
    let resources = c.list_all_resources().await.unwrap();
    let uri = &resources[0].uri;
    close(legacy, c).await;
    for tools in [
        "folder_status,get_changes",
        "list_accounts,get_changes",
        "list_accounts,folder_status",
    ] {
        let mut cmd = home.command();
        cmd.env("IMAP_MCP_ENABLED_TOOLS", tools);
        let (child, c) = Home::stdio_client(cmd, discover()).await;
        assert!(c.peer_info().unwrap().capabilities.resources.is_none());
        assert!(c.list_all_resources().await.unwrap().is_empty());
        let read = c.read_resource(ReadResourceRequestParams::new(uri)).await;
        // Modern MCP maps resource-not-found to INVALID_PARAMS.
        assert!(
            matches!(read, Err(ServiceError::McpError(e)) if e.code == ErrorCode::INVALID_PARAMS && e.message == "Unknown inbox"),
            "{tools}"
        );
        let filter = SubscriptionFilter::builder()
            .resource_subscription(uri)
            .build();
        assert!(
            matches!(c.listen(filter).await, Err(ServiceError::McpError(e)) if e.code == ErrorCode::METHOD_NOT_FOUND),
            "{tools}"
        );
        close(child, c).await;
    }
    assert!(
        timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn missing_idle_support_ends_the_subscription_before_select() {
    let (home, listener, tls) = fixture().await;
    let (child, c) = Home::stdio_client(home.command(), discover()).await;
    let unknown = c
        .read_resource(ReadResourceRequestParams::new("mailbox://inbox/unknown"))
        .await;
    assert!(
        matches!(unknown, Err(ServiceError::McpError(e)) if e.code == ErrorCode::INVALID_PARAMS && e.message == "Unknown inbox")
    );
    let list = c.list_all_resources().await.unwrap();
    let task = tokio::spawn(async move {
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "CAPABILITY", "* CAPABILITY IMAP4rev1\r\n").await;
        assert!(read(&mut s).await.is_empty());
    });
    let filter = SubscriptionFilter::builder()
        .resource_subscription(list[0].uri.clone())
        .build();
    let mut sub = c.listen(filter).await.unwrap();
    let error = timeout(Duration::from_secs(3), sub.next())
        .await
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("IDLE unavailable"));
    task.await.unwrap();
    close(child, c).await;
}
