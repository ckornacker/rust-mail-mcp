//! A disposable HTTPS key server and synthetic issuers. All keys are generated
//! for this test process and never leave the loopback fixtures.
use super::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::Jwk};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::watch;

const ISSUER: &str = "https://team.cloudflareaccess.com";
const AUD: &str = "mail-application";
const ASSERTION: &str = "cf-access-jwt-assertion";

struct Signer {
    key: EncodingKey,
    header: Header,
}
impl Signer {
    fn new(algorithm: Algorithm, id: &str) -> Self {
        let key = match algorithm {
            Algorithm::RS256 => {
                let output = std::process::Command::new("openssl")
                    .args(["genrsa", "-traditional", "2048"])
                    .output()
                    .unwrap();
                assert!(output.status.success());
                let der = PrivateKeyDer::from_pem_slice(&output.stdout).unwrap();
                EncodingKey::from_rsa_der(der.secret_der())
            }
            Algorithm::ES256 => {
                use aws_lc_rs::{
                    rand::SystemRandom,
                    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
                };
                let key = EcdsaKeyPair::generate_pkcs8(
                    &ECDSA_P256_SHA256_FIXED_SIGNING,
                    &SystemRandom::new(),
                )
                .unwrap();
                EncodingKey::from_ec_der(key.as_ref())
            }
            _ => panic!("unsupported fixture"),
        };
        let mut header = Header::new(algorithm);
        header.kid = Some(id.into());
        Self { key, header }
    }
    fn jwks(&self) -> String {
        let mut jwk = Jwk::from_encoding_key(&self.key, self.header.alg).unwrap();
        jwk.common.key_id.clone_from(&self.header.kid);
        jwk.common.public_key_use = Some(jsonwebtoken::jwk::PublicKeyUse::Signature);
        json!({"keys":[jwk]}).to_string()
    }
    fn sign(&self, claims: &Value) -> String {
        encode(&self.header, claims, &self.key).unwrap()
    }
}

fn claims() -> Value {
    let now = jsonwebtoken::get_current_timestamp();
    json!({"iss":ISSUER,"aud":[AUD],"type":"app","sub":"owner","iat":now-5,"nbf":now-5,"exp":now+300})
}

pub(super) struct Issuer {
    url: String,
    // An empty response holds the download until the test supplies another.
    responses: watch::Sender<String>,
    requests: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Issuer {
    async fn new(home: &Home, keys: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/keys", listener.local_addr().unwrap());
        let tls = home.tls();
        let (responses, mut rx) = watch::channel(Self::ok(keys));
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let socket = listener.accept().await.unwrap().0;
                let Ok(stream) = tls.accept(socket).await else {
                    continue;
                };
                let mut stream = BufReader::new(stream);
                assert!(read(&mut stream).await == "GET /keys HTTP/1.1");
                loop {
                    let line = read(&mut stream).await.to_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    assert!(
                        !line.starts_with("authorization:")
                            && !line.starts_with("cookie:")
                            && !line.starts_with(ASSERTION)
                    );
                }
                count.fetch_add(1, Ordering::SeqCst);
                let response = rx.wait_for(|r| !r.is_empty()).await.unwrap().clone();
                write(&mut stream, &response).await;
            }
        });
        Self {
            url,
            responses,
            requests,
            task,
        }
    }
    fn ok(keys: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{keys}",
            keys.len()
        )
    }
    fn count(&self) -> usize {
        assert!(!self.task.is_finished());
        self.requests.load(Ordering::SeqCst)
    }
    fn configure(&self, cmd: &mut Command, home: &Home) {
        cmd.env_remove("IMAP_MCP_BEARER_TOKEN")
            .env("IMAP_MCP_HTTPS_AUTH", "proxy-jwt")
            .env("IMAP_MCP_JWT_HEADER", ASSERTION)
            .env("IMAP_MCP_JWT_ALGORITHM", "RS256")
            .env("IMAP_MCP_JWT_ISSUER", ISSUER)
            .env("IMAP_MCP_JWT_AUDIENCE", AUD)
            .env("IMAP_MCP_JWT_JWKS_URL", &self.url)
            .env("IMAP_MCP_JWT_CA_CERT", &home.cert);
    }
}
impl Drop for Issuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn post(server: &Https) -> reqwest::RequestBuilder {
    server.http.post(&server.endpoint)
        .header("Accept","application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}))
}

fn proxy_transport(server: &Https, token: &str) -> StreamableHttpClientTransport<reqwest::Client> {
    let config = StreamableHttpClientTransportConfig::with_uri(server.endpoint.as_str())
        .custom_headers([(ASSERTION.parse().unwrap(), token.parse().unwrap())].into());
    StreamableHttpClientTransport::with_client(server.http.clone(), config)
}

/// Disconnect while the server waits for the issuer. Return once the server
/// has closed the connection and therefore dropped the request.
async fn abandon(home: &Home, server: &Https, issuer: &Issuer, token: &str) {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_file(&home.cert).unwrap())
        .unwrap();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let socket = TcpStream::connect(server.address).await.unwrap();
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(server.address.ip().into(), socket)
        .await
        .unwrap();
    let mut stream = BufReader::new(stream);
    let before = issuer.count();
    let address = server.address;
    write(
        &mut stream,
        &format!("GET /mcp HTTP/1.1\r\nHost: {address}\r\n{ASSERTION}: {token}\r\n\r\n"),
    )
    .await;
    timeout(Duration::from_secs(4), async {
        while issuer.count() == before {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    stream.get_mut().shutdown().await.unwrap();
    let mut reply = Vec::new();
    // The server may close without a TLS close_notify.
    let closed = timeout(Duration::from_secs(4), stream.read_to_end(&mut reply))
        .await
        .unwrap();
    if let Err(e) = closed {
        assert!(matches!(
            e.kind(),
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
        ));
    }
    assert!(reply.is_empty());
}

pub(super) async fn notification_client(home: &Home) -> (Child, Client, Issuer) {
    let signer = Signer::new(Algorithm::RS256, "active");
    let issuer = Issuer::new(home, &signer.jwks()).await;
    let server = home.https(|cmd| issuer.configure(cmd, home)).await;
    let transport = proxy_transport(&server, &signer.sign(&claims()));
    let client = ().serve_with_lifecycle(transport, discover()).await.unwrap();
    (server.child, client, issuer)
}

#[tokio::test]
async fn cloudflare_assertion_required_before_mcp() {
    let home = Home::new();
    let mut signer = Signer::new(Algorithm::RS256, "active");
    let issuer = Issuer::new(&home, &signer.jwks()).await;
    let server = home
        .https(|cmd| {
            issuer.configure(cmd, &home);
            cmd.env("IMAP_MCP_JWT_SUBJECT", "owner")
                .env("IMAP_MCP_ENABLED_TOOLS", "list_accounts");
        })
        .await;
    let valid = signer.sign(&claims());
    let request = || post(&server).header(ASSERTION, &valid);
    for req in [
        post(&server),
        post(&server).bearer_auth(TOKEN),
        post(&server).bearer_auth(&valid),
        post(&server).header("Cf-Access-Authenticated-User-Email", "owner@example.org"),
        request().header(ASSERTION, &valid),
        request().header("Origin", "https://invalid.test"),
        request().header("Host", "invalid.test"),
        post(&server).header(ASSERTION, "not-a-jwt"),
        post(&server).header(ASSERTION, "a".repeat(17 * 1024)),
    ] {
        let response = req.send().await.unwrap();
        assert_eq!(response.status(), 403);
        assert!(response.headers().get("www-authenticate").is_none());
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    signer.header.jku = Some(issuer.url.clone());
    let forged = signer.sign(&claims());
    assert_eq!(
        post(&server)
            .header(ASSERTION, forged)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    signer.header.jku = None;
    assert_eq!(issuer.count(), 0);

    // Cloudflare may also forward an opaque bearer. Only its assertion matters.
    assert_eq!(
        request()
            .bearer_auth("oauth:opaque")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let client = ().serve(proxy_transport(&server, &valid)).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "imap_list_accounts");
    assert_eq!(
        call(&client, "list_accounts", json!({})).await["accounts"],
        json!([])
    );
    let blocked = call(
        &client,
        "send_email",
        json!({
            "to":"to@example.org", "subject":"test", "dryRun":true
        }),
    )
    .await;
    assert_eq!(blocked["error"], "Tool not enabled");

    let mut tampered = valid.clone().into_bytes();
    let start = valid.rfind('.').unwrap() + 1;
    tampered[start] = if tampered[start] == b'a' { b'b' } else { b'a' };
    assert_eq!(
        post(&server)
            .header(ASSERTION, tampered)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for (field, bad) in [
        ("type", json!("org")),
        ("type", Value::Null),
        ("sub", json!("")),
        ("sub", json!("other")),
        ("iss", json!("https://other.example")),
        ("iss", json!([ISSUER])),
        ("aud", json!(["other"])),
        ("aud", Value::Null),
        ("exp", json!(0)),
        ("exp", Value::Null),
        // Unlike the library's default, expiry has no leeway.
        ("exp", json!(jsonwebtoken::get_current_timestamp())),
        ("iat", json!(u64::MAX)),
        ("nbf", json!(u64::MAX)),
        ("nbf", Value::Null),
        ("nbf", json!("0")),
        ("typ", json!("Bearer")),
    ] {
        let mut body = claims();
        body[field] = bad;
        let response = post(&server)
            .header(ASSERTION, signer.sign(&body))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "unexpected acceptance of {field}");
        assert!(response.bytes().await.unwrap().is_empty());
    }
    // Tolerate an issuer whose clock runs slightly ahead of the server.
    for (offset, status) in [(30, 200), (600, 403)] {
        for field in ["iat", "nbf"] {
            let mut body = claims();
            body[field] = json!(jsonwebtoken::get_current_timestamp() + offset);
            let response = post(&server)
                .header(ASSERTION, signer.sign(&body))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{field} {offset} seconds ahead");
        }
    }
    assert_eq!(issuer.count(), 1);
    close(server.child, client).await;
}

#[tokio::test]
async fn concurrent_proxy_requests_share_keys_and_see_rotation() {
    let home = Home::new();
    let first = Signer::new(Algorithm::ES256, "first");
    let second = Signer::new(Algorithm::ES256, "second");
    let issuer = Issuer::new(&home, &first.jwks()).await;
    let mut server = home
        .https(|cmd| {
            issuer.configure(cmd, &home);
            cmd.env("IMAP_MCP_JWT_ALGORITHM", "ES256")
                .env("IMAP_MCP_JWT_HEADER", "X-Pomerium-Jwt-Assertion");
        })
        .await;
    let mut body = claims();
    body.as_object_mut().unwrap().remove("type");
    body["aud"] = json!(AUD);
    let old = first.sign(&body);
    let new = second.sign(&body);
    let request = |token: &str| {
        post(&server)
            .header("x-pomerium-jwt-assertion", token)
            .send()
    };
    for (token, n) in [(&old, 1), (&new, 2)] {
        if n == 2 {
            issuer.responses.send(Issuer::ok(&second.jwks())).unwrap();
        }
        let mut pending = tokio::task::JoinSet::new();
        for _ in 0..8 {
            pending.spawn(request(token));
        }
        while let Some(response) = pending.join_next().await {
            assert_eq!(response.unwrap().unwrap().status(), 200);
        }
        assert_eq!(issuer.count(), n);
    }
    assert_eq!(request(&old).await.unwrap().status(), 403);
    assert_eq!(issuer.count(), 2);
    terminate(&mut server.child).await;
}

#[tokio::test]
async fn oauth_discovery_challenges_scopes_and_sdk() {
    let home = Home::new();
    let mut signer = Signer::new(Algorithm::ES256, "oauth");
    let issuer = Issuer::new(&home, &signer.jwks()).await;
    let server = home
        .https(|cmd| {
            issuer.configure(cmd, &home);
            cmd.env("IMAP_MCP_HTTPS_AUTH", "oauth")
                .env_remove("IMAP_MCP_JWT_HEADER")
                .env_remove("IMAP_MCP_JWT_AUDIENCE")
                .env("IMAP_MCP_JWT_ALGORITHM", "ES256");
        })
        .await;
    let metadata = format!(
        "https://{}/.well-known/oauth-protected-resource",
        server.address
    );
    let response = post(&server).send().await.unwrap();
    assert_eq!(response.status(), 401);
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    assert!(challenge.contains(&format!("resource_metadata=\"{metadata}/mcp\"")));
    assert!(!challenge.contains("error="));
    for url in [&metadata, &format!("{metadata}/mcp")] {
        let response = server.http.get(url).send().await.unwrap();
        assert_eq!(response.status(), 200);
        // Anonymous clients must not hold a connection slot between requests.
        assert_eq!(response.headers()["connection"], "close");
        let document = response.json::<Value>().await.unwrap();
        assert_eq!(document["resource"], server.endpoint);
        assert_eq!(document["authorization_servers"], json!([ISSUER]));
        assert_eq!(document["scopes_supported"], json!(["mail:mcp"]));
    }
    assert_eq!(
        server
            .http
            .get(&metadata)
            .header("Origin", "https://wrong.test")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        server.http.post(&metadata).send().await.unwrap().status(),
        405
    );
    assert_eq!(issuer.count(), 0);
    let mut body = claims();
    body.as_object_mut().unwrap().remove("type");
    body["aud"] = json!(server.endpoint);
    body["scope"] = json!("openid mail:mcp");
    let id_token = signer.sign(&body);
    signer.header.typ = Some("at+jwt".into());
    let token = signer.sign(&body);
    // No Authorization was presented, so challenge without an invalid_token error.
    let misplaced = post(&server)
        .header(ASSERTION, &token)
        .send()
        .await
        .unwrap();
    assert_eq!(misplaced.status(), 401);
    assert_eq!(misplaced.headers()["www-authenticate"], challenge);
    let mut bound = body.clone();
    bound["cnf"] = json!({"jkt":"proof-required"});
    let mut wrong_aud = body.clone();
    wrong_aud["aud"] = json!("https://other.invalid/mcp");
    for req in [
        post(&server).bearer_auth(id_token),
        post(&server).bearer_auth(TOKEN),
        post(&server).bearer_auth(&token).bearer_auth(&token),
        post(&server).bearer_auth(signer.sign(&wrong_aud)),
        post(&server).bearer_auth(signer.sign(&bound)),
    ] {
        let res = req.send().await.unwrap();
        assert_eq!(res.status(), 401);
        assert!(
            res.headers()["www-authenticate"]
                .to_str()
                .unwrap()
                .contains("invalid_token")
        );
    }
    signer.header.typ = Some("JWT".into());
    body["typ"] = json!("Bearer");
    assert_eq!(
        post(&server)
            .bearer_auth(signer.sign(&body))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for scope in [json!("mail:mcp:more"), Value::Null] {
        body["scope"] = scope;
        let res = post(&server)
            .bearer_auth(signer.sign(&body))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403);
        let challenge = res.headers()["www-authenticate"].to_str().unwrap();
        assert!(
            challenge.contains("insufficient_scope") && challenge.contains("scope=\"mail:mcp\"")
        );
    }
    let config =
        StreamableHttpClientTransportConfig::with_uri(server.endpoint.as_str()).auth_header(token);
    let transport = StreamableHttpClientTransport::with_client(server.http.clone(), config);
    let client = ().serve(transport).await.unwrap();
    assert_eq!(
        call(&client, "list_accounts", json!({})).await["accounts"],
        json!([])
    );
    assert_eq!(issuer.count(), 1);
    close(server.child, client).await;
}

#[tokio::test]
async fn jwt_configuration_errors_prevent_listening() {
    let home = Home::new();
    let issuer = Issuer::new(&home, "{}").await;
    for (name, value, diagnostic) in [
        ("IMAP_MCP_JWT_HEADER", "Authorization", "assertion header"),
        ("IMAP_MCP_JWT_HEADER", "Mcp-Method", "assertion header"),
        ("IMAP_MCP_JWT_ALGORITHM", "HS256", "RS256 or ES256"),
        (
            "IMAP_MCP_JWT_JWKS_URL",
            "http://127.0.0.1/keys",
            "HTTPS URL",
        ),
        ("IMAP_MCP_JWT_SUBJET", "owner", "incompatible"),
        ("IMAP_MCP_JWT_SUBJECT", " ", "nonempty"),
        ("IMAP_MCP_OAUTH_SCOPE", "mail", "incompatible"),
        ("IMAP_MCP_HTTPS_AUTH", "oauth", "incompatible"),
    ] {
        let mut cmd = home.https_command(unused_address().await);
        issuer.configure(&mut cmd, &home);
        mcp::rejects_settings(cmd.env(name, value), diagnostic).await;
    }
    for (name, value, diagnostic) in [
        ("IMAP_MCP_JWT_AUDIENCE", AUD, "OAuth audience"),
        ("IMAP_MCP_JWT_ISSUER", "issuer", "HTTPS URL"),
        ("IMAP_MCP_OAUTH_SCOPE", "one two", "one OAuth scope"),
        ("IMAP_MCP_OAUTH_SCOPE", "mail\"x", "one OAuth scope"),
    ] {
        let mut cmd = home.https_command(unused_address().await);
        issuer.configure(&mut cmd, &home);
        cmd.env("IMAP_MCP_HTTPS_AUTH", "oauth")
            .env_remove("IMAP_MCP_JWT_HEADER")
            .env_remove("IMAP_MCP_JWT_AUDIENCE");
        mcp::rejects_settings(cmd.env(name, value), diagnostic).await;
    }
    for missing in ["HEADER", "ISSUER", "AUDIENCE", "ALGORITHM", "JWKS_URL"] {
        let mut cmd = home.https_command(unused_address().await);
        issuer.configure(&mut cmd, &home);
        let name = format!("IMAP_MCP_JWT_{missing}");
        mcp::rejects_settings(cmd.env_remove(&name), &name).await;
    }
    assert_eq!(issuer.count(), 0);
}

#[tokio::test]
async fn jwks_errors_fail_closed_and_limit_refreshes() {
    let home = Home::new();
    let signer = Signer::new(Algorithm::ES256, "active");
    let issuer = Issuer::new(&home, &signer.jwks()).await;
    let token = signer.sign(&claims());
    let configure = |cmd: &mut Command| {
        issuer.configure(cmd, &home);
        cmd.env("IMAP_MCP_JWT_ALGORITHM", "ES256");
    };
    let mut server = home
        .https(|cmd| {
            configure(cmd);
            // The extra CA trusted by IMAP must not apply to the issuer.
            cmd.env_remove("IMAP_MCP_JWT_CA_CERT");
        })
        .await;
    assert_eq!(
        post(&server)
            .header(ASSERTION, &token)
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(issuer.count(), 0);
    terminate(&mut server.child).await;

    for response in [
        Issuer::ok("not json"),
        Issuer::ok(&format!("{}{}", signer.jwks(), " ".repeat(65536))),
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n",
            issuer.url
        ),
        "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n".into(),
    ] {
        let before = issuer.count();
        issuer.responses.send(response).unwrap();
        let mut server = home.https(configure).await;
        for _ in 0..2 {
            let response = post(&server)
                .header(ASSERTION, &token)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 503);
            assert!(response.headers().get("www-authenticate").is_none());
        }
        assert_eq!(issuer.count(), before + 1);
        terminate(&mut server.child).await;
    }
    issuer.responses.send(Issuer::ok(&signer.jwks())).unwrap();
    let mut server = home.https(configure).await;
    let send = |value: &str| post(&server).header(ASSERTION, value).send();
    assert_eq!(send(&token).await.unwrap().status(), 200);
    let before = issuer.count();
    issuer.responses.send(Issuer::ok("{}")).unwrap();
    let other = Signer::new(Algorithm::ES256, "other").sign(&claims());
    // A failed refresh says nothing about a key the server has not seen.
    for _ in 0..2 {
        assert_eq!(send(&other).await.unwrap().status(), 503);
    }
    assert_eq!(send(&token).await.unwrap().status(), 200);
    assert_eq!(issuer.count(), before + 1);
    terminate(&mut server.child).await;
}

#[tokio::test]
async fn disconnected_client_does_not_cancel_key_download() {
    let home = Home::new();
    let signer = Signer::new(Algorithm::ES256, "active");
    let issuer = Issuer::new(&home, "").await;
    issuer.responses.send(String::new()).unwrap();
    let mut server = home
        .https(|cmd| {
            issuer.configure(cmd, &home);
            cmd.env("IMAP_MCP_JWT_ALGORITHM", "ES256");
        })
        .await;
    // An unknown key ID needs no valid signature to start a download.
    let junk = Signer::new(Algorithm::ES256, "junk").sign(&claims());
    abandon(&home, &server, &issuer, &junk).await;
    issuer.responses.send(Issuer::ok(&signer.jwks())).unwrap();
    let token = signer.sign(&claims());
    let response = post(&server).header(ASSERTION, &token).send().await;
    assert_eq!(response.unwrap().status(), 200);
    assert_eq!(issuer.count(), 1);
    terminate(&mut server.child).await;
}
