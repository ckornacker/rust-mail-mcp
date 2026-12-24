mod auth;
#[cfg(feature = "jwt")]
mod jwt;
#[cfg(feature = "jwt")]
mod keys;
#[cfg(feature = "jwt")]
mod oauth;

use crate::{
    error::{Error, Result, check},
    mcp::Server,
    shutdown,
};
use auth::Authentication;
use http_body_util::{BodyExt, Full, Limited, combinators::BoxBody};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{ALLOW, CACHE_CONTROL, CONNECTION, HOST, HeaderValue, ORIGIN},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use std::{
    convert::Infallible,
    env,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::Semaphore, task::JoinSet, time::timeout};
use tokio_rustls::TlsAcceptor;
use tower_service::Service;

const MAX_REQUEST: usize = 4 * 1024 * 1024;
type Reply = Response<BoxBody<Bytes, Infallible>>;
type Http = StreamableHttpService<Server, LocalSessionManager>;
struct Gate {
    host: String,
    origin: String,
    auth: Authentication,
}

fn reject(status: StatusCode) -> Reply {
    let mut res = Response::new(Full::new(Bytes::new()).boxed());
    *res.status_mut() = status;
    // Connections are scarce. An unauthenticated peer must not keep one alive.
    res.headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    if status == StatusCode::METHOD_NOT_ALLOWED {
        res.headers_mut()
            .insert(ALLOW, HeaderValue::from_static("POST"));
    }
    res
}
// rmcp exposes the request parts to handlers. Keep only the headers it
// checks on POST, including repeated values for its duplicate checks.
// No tool schema opts into mirroring parameters in HTTP headers.
fn retain_mcp_headers(headers: &mut HeaderMap) {
    headers.retain(|name, _| {
        matches!(
            name.as_str(),
            "host"
                | "origin"
                | "accept"
                | "content-type"
                | "mcp-protocol-version"
                | "mcp-method"
                | "mcp-name"
                | "mcp-session-id"
        )
    });
}

impl Gate {
    async fn dispatch(&self, req: Request<Incoming>, mut service: Http) -> Reply {
        let h = req.headers();
        if h.get_all(HOST).iter().count() != 1
            || !h
                .get(HOST)
                .is_some_and(|s| s.as_bytes().eq_ignore_ascii_case(self.host.as_bytes()))
            || h.get_all(ORIGIN).iter().count() > 1
            || h.get(ORIGIN)
                .is_some_and(|s| s.as_bytes() != self.origin.as_bytes())
            || req.uri().authority().is_some()
        {
            return reject(StatusCode::FORBIDDEN);
        }
        #[cfg(feature = "jwt")]
        if let Authentication::OAuth(oauth) = &self.auth
            && let Some(reply) = oauth.metadata(req.method(), req.uri())
        {
            return reply;
        }
        if let Err(reply) = self.auth.authorize(h).await {
            return reply;
        }
        if req.uri().path() != "/mcp" || req.uri().query().is_some() {
            return reject(StatusCode::NOT_FOUND);
        }
        if req.method() != Method::POST {
            return reject(StatusCode::METHOD_NOT_ALLOWED);
        }
        let (mut parts, body) = req.into_parts();
        retain_mcp_headers(&mut parts.headers);
        let body = match timeout(
            Duration::from_secs(30),
            Limited::new(body, MAX_REQUEST).collect(),
        )
        .await
        {
            Ok(Ok(body)) => body.to_bytes(),
            Ok(Err(_)) => return reject(StatusCode::PAYLOAD_TOO_LARGE),
            Err(_) => return reject(StatusCode::REQUEST_TIMEOUT),
        };
        let Ok(response) = service
            .call(Request::from_parts(parts, Full::new(body)))
            .await;
        response
    }
}
pub async fn serve(server: Server) -> Result<()> {
    let invalid = || Error::Invalid("Expected a bind IP and HTTPS origin without path or userinfo");
    let bind: IpAddr = env::var("IMAP_MCP_HTTPS_BIND")
        .unwrap_or_else(|_| "127.0.0.1".into())
        .parse()
        .map_err(|_| invalid())?;
    let origin =
        env::var("IMAP_MCP_HTTPS_ORIGIN").unwrap_or_else(|_| "https://127.0.0.1:8443".into());
    let host = origin.strip_prefix("https://").ok_or_else(invalid)?;
    let host = host.strip_suffix('/').unwrap_or(host);
    check(
        !host.contains(['@', '/', '?', '#', '\\']),
        "Invalid HTTPS origin",
    )?;
    let authority: hyper::http::uri::Authority = host.parse().map_err(|_| invalid())?;
    let port = match authority.port_u16() {
        Some(0) => return Err(invalid()),
        Some(n) => n,
        None if authority.host() == host => 443,
        None => return Err(invalid()),
    };
    let host = if port == 443 { authority.host() } else { host }.to_ascii_lowercase();
    // A reverse proxy can terminate the public connection on another port.
    // The local port must never broaden the accepted Host or Origin.
    let listen_port = match env::var("IMAP_MCP_HTTPS_PORT") {
        Ok(value) => value
            .parse::<std::num::NonZeroU16>()
            .map_err(|_| Error::Invalid("Expected IMAP_MCP_HTTPS_PORT between 1 and 65535"))?
            .get(),
        Err(env::VarError::NotPresent) => port,
        Err(_) => return Err(invalid()),
    };
    let origin = format!("https://{host}");
    let gate = Arc::new(Gate {
        host: host.clone(),
        origin: origin.clone(),
        auth: Authentication::load(&origin)?,
    });
    let cert = env::var_os("IMAP_MCP_TLS_CERT").ok_or(Error::Invalid("Set IMAP_MCP_TLS_CERT"))?;
    let key = env::var_os("IMAP_MCP_TLS_KEY").ok_or(Error::Invalid("Set IMAP_MCP_TLS_KEY"))?;
    let certs = CertificateDer::pem_file_iter(cert)
        .map_err(|_| Error::Tls)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| Error::Tls)?;
    let key = PrivateKeyDer::from_pem_file(key).map_err(|_| Error::Tls)?;
    let tls = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| Error::Tls)?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|_| Error::Tls)?;
    let tls = TlsAcceptor::from(Arc::new(tls));
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts([host])
        .with_allowed_origins([origin])
        .with_max_request_body_bytes(MAX_REQUEST);
    let svc = Http::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let listener = TcpListener::bind(SocketAddr::new(bind, listen_port))
        .await
        .map_err(|_| Error::Invalid("Cannot bind HTTPS address"))?;
    let slots = Arc::new(Semaphore::new(32));
    let mut tasks = JoinSet::new();
    let (drain, _) = tokio::sync::watch::channel(());
    let stop = shutdown();
    tokio::pin!(stop);
    loop {
        let accepted = tokio::select! {
            _ = &mut stop => break,
            _ = tasks.join_next(), if !tasks.is_empty() => continue,
            pair = listener.accept() => pair,
        };
        let Ok((socket, _)) = accepted else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let (gate, tls, svc) = (gate.clone(), tls.clone(), svc.clone());
        let mut draining = drain.subscribe();
        tasks.spawn(async move {
            let _slot = permit;
            let Ok(Ok(stream)) = timeout(Duration::from_secs(10), tls.accept(socket)).await else {
                return;
            };
            let handler = service_fn(move |req| {
                let (gate, svc) = (gate.clone(), svc.clone());
                async move {
                    let mut res = gate.dispatch(req, svc).await;
                    res.headers_mut()
                        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    Ok::<_, Infallible>(res)
                }
            });
            let mut http = http1::Builder::new();
            http.timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .max_buf_size(32768);
            let conn = http.serve_connection(TokioIo::new(stream), handler);
            tokio::pin!(conn);
            // Retire keep-alives without cutting off a submission which
            // started shortly before the connection's age limit.
            tokio::select! {
                _ = &mut conn => return,
                _ = tokio::time::sleep(Duration::from_secs(180)) => {}
                _ = draining.changed() => {}
            }
            conn.as_mut().graceful_shutdown();
            let _ = timeout(Duration::from_secs(160), conn).await;
        });
    }
    // Refuse new clients instead of leaving them queued during the drain.
    drop(listener);
    drop(drain);
    let _ = timeout(Duration::from_secs(15), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_validated_transport_and_protocol_headers_reach_rmcp() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("host", "mail.test"),
            ("origin", "https://mail.test"),
            ("accept", "application/json"),
            ("accept", "text/event-stream"),
            ("content-type", "application/json"),
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "tools/call"),
            ("mcp-name", "imap_list_accounts"),
            ("mcp-session-id", "one"),
            ("mcp-session-id", "two"),
        ] {
            headers.append(name, HeaderValue::from_static(value));
        }
        let expected = headers.clone();
        for name in [
            "authorization",
            "cookie",
            "proxy-authorization",
            "forwarded",
            "x-forwarded-host",
            "x-api-key",
            "x-auth-request-user",
            "cf-access-client-id",
            "cf-access-client-secret",
            "cf-access-jwt-assertion",
            "mcp-unknown",
            "mcp-param-secret",
        ] {
            headers.append(name, HeaderValue::from_static("discard"));
        }
        retain_mcp_headers(&mut headers);
        assert_eq!(headers, expected);
    }
}
