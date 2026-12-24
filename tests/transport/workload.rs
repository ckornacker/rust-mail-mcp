use super::*;
use std::time::Instant;

const ROUNDS: usize = if cfg!(debug_assertions) { 3 } else { 50 };
const COUNT: usize = 50;

async fn latest_fixture(listener: TcpListener, tls: TlsAcceptor, first_uid: usize) {
    let mut s = accept(&listener, &tls).await;
    s.get_mut().get_mut().0.set_nodelay(true).unwrap();
    login(&mut s).await;
    let headers = format!("{HEAD}\r\n");
    let response:String=(0..COUNT).map(|i|format!("* {} FETCH (UID {} FLAGS () INTERNALDATE \"02-Jan-2026 10:00:00 +0000\" BODY[HEADER] {{{}}}\r\n{headers})\r\n",299951+i,first_uid+i,headers.len())).collect();
    for _ in 0..ROUNDS {
        step(
            &mut s,
            "SELECT \"INBOX\"",
            "* 300000 EXISTS\r\n* OK [UIDVALIDITY 12] current\r\n",
        )
        .await;
        step(
            &mut s,
            "FETCH 299951:* (UID FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS",
            &response,
        )
        .await;
    }
}

#[tokio::test]
async fn workload_two_accounts_recent_messages() {
    let home = Home::new();
    let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
    home.add(a.local_addr().unwrap().port()).await;
    let mut other = Fixture::new(b.local_addr().unwrap().port());
    other.name = "Other";
    other.save(&home).await;
    let one = tokio::spawn(latest_fixture(a, home.tls(), 400_000));
    let two = tokio::spawn(latest_fixture(b, home.tls(), 700_000));
    let (child, c) = home.client(None).await;
    let recent = |name: &'static str| {
        call(
            &c,
            "search_emails",
            json!({"accountName":name,"latest":true,"limit":COUNT}),
        )
    };
    let start = Instant::now();
    for _ in 0..ROUNDS {
        let (work, other) = tokio::join!(recent("Work"), recent("Other"));
        for (res, base) in [(work, 400_000), (other, 700_000)] {
            assert_eq!(res["returned"], COUNT);
            let uids = res["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["uid"].as_u64().unwrap());
            assert!(
                uids.eq((base..base + COUNT).rev().map(|uid| uid as u64)),
                "wrong account or UID order"
            );
        }
    }
    let elapsed = start.elapsed();
    let status =
        fs::read_to_string(format!("/proc/{}/status", child.id().unwrap())).unwrap_or_default();
    let rss = status
        .lines()
        .find(|l| l.starts_with("VmHWM:"))
        .unwrap_or("RSS unavailable");
    eprintln!(
        "{} latest calls x {COUNT} headers, 2 TLS logins, {} mailbox commands in {elapsed:?}, {rss}",
        2 * ROUNDS,
        4 * ROUNDS
    );
    one.await.unwrap();
    two.await.unwrap();
    close(child, c).await;
}
