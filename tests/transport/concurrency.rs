use super::*;

#[tokio::test]
async fn cancelled_list_releases_queued_requests_without_blocking_a_second_account() {
    use rmcp::{
        model::{ClientRequest, Request},
        service::PeerRequestOptions,
    };
    let home = Home::new();
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    home.add(first.local_addr().unwrap().port()).await;
    let mut other = Fixture::new(second.local_addr().unwrap().port());
    other.name = "Other";
    other.save(&home).await;
    let (ready, wait) = tokio::sync::oneshot::channel();
    let tls = home.tls();
    let fixture = tokio::spawn(async move {
        let mut stalled = accept(&first, &tls).await;
        login(&mut stalled).await;
        assert!(read(&mut stalled).await.contains(" LIST "));
        ready.send(()).unwrap();
        let tls2 = tls.clone();
        let other = tokio::spawn(async move { mailbox(accept(&second, &tls2).await).await });
        assert!(read(&mut stalled).await.is_empty());
        drop(stalled);
        // Cancellation must discard the half-read session. The two
        // admitted requests then finish on one replacement connection.
        let mut fresh = accept(&first, &tls).await;
        login(&mut fresh).await;
        step(&mut fresh, "LIST ", LIST).await;
        step(&mut fresh, "LIST ", LIST).await;
        other.await.unwrap()
    });
    let (child, c) = home.client(None).await;
    let args = json!({"accountName":"Work"}).as_object().unwrap().clone();
    let pending = c
        .send_cancellable_request(
            ClientRequest::CallToolRequest(Request::new(
                CallToolRequestParams::new("imap_list_folders").with_arguments(args),
            )),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(5), wait)
        .await
        .unwrap()
        .unwrap();
    // The SDK schedules requests concurrently. Check the first six
    // completions, without assuming dispatch follows the send order.
    let mut queued = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let peer = c.peer().clone();
        queued
            .spawn(async move { call(&peer, "list_folders", json!({"accountName":"Work"})).await });
    }
    timeout(Duration::from_secs(5), async {
        for _ in 0..6 {
            let busy = queued.join_next().await.unwrap().unwrap();
            assert_eq!(busy["code"], "busy");
        }
        let other = call(&c, "list_folders", json!({"accountName":"Other"})).await;
        assert_eq!(other["folders"].as_array().unwrap().len(), 5);
        pending.cancel(None).await.unwrap();
        for _ in 0..2 {
            let result = queued.join_next().await.unwrap().unwrap();
            assert_eq!(result["folders"].as_array().unwrap().len(), 5);
        }
    })
    .await
    .unwrap();
    close(child, c).await;
    fixture.await.unwrap();
}
#[tokio::test]
async fn dropped_connection_and_greeting_timeout_get_fresh_sessions() {
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut a = Fixture::new(listener.local_addr().unwrap().port());
    a.timeout_ms = 700;
    a.save(&home).await;
    let tls = home.tls();
    let task = tokio::spawn(async move {
        let mut stalled = accept(&listener, &tls).await;
        assert!(read(&mut stalled).await.is_empty());
        let mut s = accept(&listener, &tls).await;
        login(&mut s).await;
        step(&mut s, "LIST ", LIST).await;
        s.get_mut().shutdown().await.unwrap();
        drop(s);
        mailbox(accept(&listener, &tls).await).await
    });
    let (child, c) = home.client(None).await;
    assert_eq!(call(&c, "list_folders", json!({})).await["code"], "timeout");
    for _ in 0..2 {
        assert_eq!(
            call(&c, "list_folders", json!({})).await["folders"][0]["name"],
            "INBOX"
        );
    }
    close(child, c).await;
    task.await.unwrap();
}
