//! Shared process fixtures for isolated end-to-end tests.
use rmcp::{
    ClientLifecycleMode, ClientServiceExt, RoleClient, ServiceExt,
    model::{CallToolRequestParams, ProtocolVersion},
    service::RunningService,
    transport::streamable_http_client::{
        StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    },
};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use serde_json::{Value, json};
use std::{fs, net::SocketAddr, path::PathBuf, process::Stdio, sync::Arc};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::{
    net::TcpListener,
    process::{Child, Command},
    time::{Duration, sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
type Tls = tokio_rustls::server::TlsStream<TcpStream>;

#[path = "transport/accounts.rs"]
mod accounts;
#[path = "transport/concurrency.rs"]
mod concurrency;
#[path = "transport/extensions.rs"]
mod extensions;
#[path = "transport/imap.rs"]
mod imap;
#[cfg(feature = "jwt")]
#[path = "transport/jwt.rs"]
mod jwt;
#[path = "transport/mailbox.rs"]
mod mailbox;
#[path = "transport/mcp.rs"]
mod mcp;
#[path = "transport/smtp.rs"]
mod smtp;
#[path = "transport/workload.rs"]
mod workload;
use mailbox::{HEAD, LIST, mailbox};
type Client = RunningService<RoleClient, ()>;

fn discover() -> ClientLifecycleMode {
    ClientLifecycleMode::Discover {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
    }
}

struct Home {
    root: TempDir,
    cert: PathBuf,
    key: PathBuf,
}
impl Home {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let cert = root.path().join("cert.pem");
        let key = root.path().join("tls.key");
        let output = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=IP:127.0.0.1,DNS:localhost,DNS:mail.test",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-keyout",
            ])
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .output()
            .unwrap();
        assert!(output.status.success());
        Self { root, cert, key }
    }
    fn tls(&self) -> TlsAcceptor {
        let cert = CertificateDer::from_pem_file(&self.cert).unwrap();
        let key = PrivateKeyDer::from_pem_file(&self.key).unwrap();
        TlsAcceptor::from(Arc::new(
            ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
        ))
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rust-mail-mcp"));
        cmd.kill_on_drop(true)
            .env_clear()
            .current_dir(self.root.path())
            .env("HOME", self.root.path())
            .env("IMAP_MCP_CA_CERT", &self.cert);
        cmd
    }
    async fn add(&self, port: u16) {
        Fixture::new(port).save(self).await;
    }
    async fn client(&self, tools: Option<&str>) -> (Child, Client) {
        let mut cmd = self.command();
        if let Some(names) = tools {
            cmd.env("IMAP_MCP_ENABLED_TOOLS", names);
        }
        Self::stdio_client(cmd, ClientLifecycleMode::Initialize).await
    }
    async fn stdio_client(mut cmd: Command, mode: ClientLifecycleMode) -> (Child, Client) {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let client = timeout(
            Duration::from_secs(8),
            ().serve_with_lifecycle(transport, mode),
        )
        .await
        .unwrap()
        .unwrap();
        (child, client)
    }
}
// Use the real Rust account setup command for every protocol fixture.
struct Fixture {
    host: &'static str,
    port: u16,
    name: &'static str,
    security: &'static str,
    login: &'static str,
    timeout_ms: u64,
    user: &'static str,
    smtp: Option<(u16, bool, bool)>,
}
impl Fixture {
    fn new(port: u16) -> Self {
        Self {
            port,
            name: "Work",
            host: "127.0.0.1",
            security: "TLS",
            login: "LOGIN",
            timeout_ms: 20000,
            user: "custom_login",
            smtp: None,
        }
    }

    async fn save(&self, home: &Home) {
        let port = self.port.to_string();
        let timeout = self.timeout_ms.to_string();
        let mut answers = vec![self.name, "me@example.org", self.host, self.security];
        if matches!(self.security, "PLAIN" | "OPPORTUNISTIC") {
            answers.push("ALLOW PLAINTEXT");
        }
        answers.extend([
            port.as_str(),
            timeout.as_str(),
            self.login,
            self.user,
            "fixture",
        ]);
        let submission_port;
        if let Some((port, implicit, reuse)) = self.smtp {
            submission_port = port.to_string();
            answers.extend([
                "Y",
                "127.0.0.1",
                submission_port.as_str(),
                if implicit { "Y" } else { "N" },
            ]);
            if reuse {
                answers.push("Y");
            } else {
                answers.extend(["N", "outgoing", "smtp-only"]);
            }
        } else {
            answers.push("N");
        }
        answers.extend(["a@example.org", "audit@example.org", "Y", "", "save"]);
        terminal(home, "add", &answers).await;
    }
}

async fn call(c: &rmcp::Peer<RoleClient>, name: &str, args: Value) -> Value {
    let params = CallToolRequestParams::new(format!("imap_{name}"))
        .with_arguments(args.as_object().unwrap().clone());
    let result = timeout(Duration::from_secs(10), c.call_tool(params))
        .await
        .expect("call timeout")
        .expect("RPC error");
    let value: Value = serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
    // A partial batch can report success=false without being an MCP tool error.
    // Failures with a public error code must also set the MCP error flag.
    assert_eq!(
        result.is_error == Some(true),
        value["code"].is_string(),
        "{name}"
    );
    if result.is_error == Some(true) {
        assert_eq!(value["success"], false);
        assert!(value["error"].as_str().is_some_and(|s| !s.is_empty()));
    }
    value
}
async fn read<S: AsyncRead + Unpin>(s: &mut BufReader<S>) -> String {
    let mut l = String::new();
    match timeout(Duration::from_secs(8), s.read_line(&mut l))
        .await
        .unwrap()
    {
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && l.is_empty() => return l,
        result => {
            result.unwrap();
        }
    }
    l.trim_end_matches(['\r', '\n']).to_string()
}
async fn write<S: AsyncRead + AsyncWrite + Unpin>(s: &mut BufReader<S>, msg: &str) {
    s.get_mut().write_all(msg.as_bytes()).await.unwrap();
    s.get_mut().flush().await.unwrap();
}
async fn accept(listener: &TcpListener, tls: &TlsAcceptor) -> BufReader<Tls> {
    let socket = timeout(Duration::from_secs(10), listener.accept())
        .await
        .unwrap()
        .unwrap()
        .0;
    BufReader::new(tls.accept(socket).await.unwrap())
}
async fn login(s: &mut BufReader<Tls>) {
    write(
        s,
        "* OK [CAPABILITY IMAP4rev1 AUTH=PLAIN AUTH=LOGIN] fixture ready\r\n",
    )
    .await;
    let cmd = read(s).await;
    let (tag, command) = cmd.split_once(' ').unwrap();
    assert!(
        command == "LOGIN \"custom_login\" \"fixture\"",
        "expected traditional LOGIN as the first and only auth command"
    );
    write(s, &format!("{tag} OK logged in\r\n")).await;
}
async fn close(mut proc: Child, c: Client) {
    drop(c);
    let _ = proc.kill().await;
}
// Keep the CLI's actual controlling-terminal password path under test.
async fn terminal(home: &Home, command: &str, answers: &[&str]) {
    let mut child = Command::new("script")
        .env_clear()
        .env("HOME", home.root.path())
        .env("BINARY", env!("CARGO_BIN_EXE_rust-mail-mcp"))
        .env("IMAP_MCP_ACCOUNT_WORK_IMAP_USERNAME", "override-only")
        .env("IMAP_MCP_ACCOUNT_WORK_IMAP_PASSWORD", "override-only")
        .current_dir(home.root.path())
        .args(["-qec", &format!("exec \"$BINARY\" {command}"), "/dev/null"])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut input = child.stdin.take().unwrap();
    timeout(Duration::from_secs(10), async {
        for (index, answer) in answers.iter().enumerate() {
            let mut prompt = Vec::new();
            output.read_until(b'>', &mut prompt).await.unwrap();
            assert!(prompt.ends_with(b">"), "missing prompt {index}");
            assert!(!String::from_utf8_lossy(&prompt).contains("override-only"));
            input
                .write_all(format!("{answer}\n").as_bytes())
                .await
                .unwrap();
        }
        let mut tail = Vec::new();
        output.read_to_end(&mut tail).await.unwrap();
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .unwrap();
}
async fn answer<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut BufReader<S>,
    prefix: &str,
    response: &str,
    status: &str,
) {
    let command = read(s).await;
    let (tag, cmd) = command.split_once(' ').unwrap();
    assert!(cmd.starts_with(prefix), "expected {prefix}");
    write(s, &format!("{response}{tag} {status} completed\r\n")).await;
}
async fn step<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut BufReader<S>,
    prefix: &str,
    response: &str,
) {
    answer(s, prefix, response, "OK").await;
}
async fn refuse(s: &mut BufReader<Tls>, prefix: &str) {
    answer(s, prefix, "", "NO").await;
}
/// One account named Work whose IMAP server is the returned listener.
async fn fixture() -> (Home, TcpListener, TlsAcceptor) {
    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    home.add(listener.local_addr().unwrap().port()).await;
    let tls = home.tls();
    (home, listener, tls)
}
async fn terminate(child: &mut Child) {
    use rustix::process::{Pid, Signal, kill_process};
    let pid = Pid::from_raw(i32::try_from(child.id().unwrap()).unwrap()).unwrap();
    kill_process(pid, Signal::TERM).unwrap();
    let status = timeout(Duration::from_secs(5), child.wait()).await.unwrap();
    assert!(status.unwrap().success());
}

const TOKEN: &str = "fixture-token-fixture-token-fixture-token";
struct Https {
    child: Child,
    address: SocketAddr,
    endpoint: String,
    http: reqwest::Client,
}
impl Https {
    async fn wait_ready(&mut self, limit: Duration) -> bool {
        let probe = async {
            while self.child.try_wait().unwrap().is_none() {
                // Only this server has the certificate the client trusts.
                if self.http.post(&self.endpoint).send().await.is_ok() {
                    return true;
                }
                sleep(Duration::from_millis(30)).await;
            }
            false
        };
        match timeout(limit, probe).await {
            Ok(ready) => ready,
            Err(_) => {
                // Tokio's kill waits for the child to be reaped.
                self.child.kill().await.unwrap();
                false
            }
        }
    }

    fn transport(&self) -> StreamableHttpClientTransport<reqwest::Client> {
        let config = StreamableHttpClientTransportConfig::with_uri(self.endpoint.as_str())
            .auth_header(TOKEN);
        StreamableHttpClientTransport::with_client(self.http.clone(), config)
    }
}
async fn unused_address() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}
impl Home {
    fn https_command(&self, address: SocketAddr) -> Command {
        let mut cmd = self.command();
        cmd.arg("https")
            .env("IMAP_MCP_TLS_CERT", &self.cert)
            .env("IMAP_MCP_TLS_KEY", &self.key)
            .env("IMAP_MCP_HTTPS_ORIGIN", format!("https://{address}"))
            .env("IMAP_MCP_HTTPS_PORT", address.port().to_string())
            .env("IMAP_MCP_BEARER_TOKEN", TOKEN);
        cmd
    }
    fn https_client(&self) -> reqwest::Client {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let root = reqwest::Certificate::from_pem(&fs::read(&self.cert).unwrap()).unwrap();
        reqwest::Client::builder()
            .tls_certs_only([root])
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap()
    }
    async fn https(&self, configure: impl Fn(&mut Command)) -> Https {
        let http = self.https_client();
        // Another process can take the free port before the server binds it.
        for _ in 0..5 {
            let address = unused_address().await;
            let endpoint = format!("https://{address}/mcp");
            let mut cmd = self.https_command(address);
            configure(&mut cmd);
            let mut server = Https {
                child: cmd.spawn().unwrap(),
                address,
                endpoint,
                http: http.clone(),
            };
            if server.wait_ready(Duration::from_secs(8)).await {
                return server;
            }
        }
        panic!("HTTPS server did not start");
    }
}
