//! Only the resource server lives here. The configured issuer owns login,
//! client registration, consent and refresh. One scope grants access to the
//! existing server-wide tool policy and never expands that policy.
use super::{
    Reply,
    auth::bearer,
    jwt::{Verifier, optional, setting},
    keys::Failure,
    reject,
};
use crate::error::{Error, Result, check};
use http_body_util::{BodyExt, Full};
use hyper::{
    HeaderMap, Method, Response, StatusCode, Uri,
    body::Bytes,
    header::{ALLOW, AUTHORIZATION, CONNECTION, CONTENT_TYPE, HeaderValue, WWW_AUTHENTICATE},
};

const METADATA: &str = "/.well-known/oauth-protected-resource/mcp";
pub(super) struct OAuth {
    verifier: Verifier,
    scope: String,
    metadata: Bytes,
    login: HeaderValue,
    invalid: HeaderValue,
    insufficient: HeaderValue,
}

impl OAuth {
    pub(super) fn new(origin: &str) -> Result<Self> {
        let issuer = setting("IMAP_MCP_JWT_ISSUER")?;
        let resource = format!("{origin}/mcp");
        let verifier = Verifier::oauth(&issuer, &resource)?;
        let scope = optional("IMAP_MCP_OAUTH_SCOPE")?.unwrap_or_else(|| "mail:mcp".into());
        check(
            (1..=128).contains(&scope.len())
                && scope
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\')),
            "IMAP_MCP_OAUTH_SCOPE must be one OAuth scope",
        )?;
        let metadata = serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer],
            "scopes_supported": [scope],
            "bearer_methods_supported": ["header"],
        })
        .to_string()
        .into();
        let challenge = |error: &str| {
            format!("Bearer resource_metadata=\"{origin}{METADATA}\", scope=\"{scope}\"{error}")
                .parse()
                .map_err(|_| Error::Invalid("Invalid OAuth challenge"))
        };
        Ok(Self {
            verifier,
            metadata,
            login: challenge("")?,
            invalid: challenge(", error=\"invalid_token\"")?,
            insufficient: challenge(", error=\"insufficient_scope\"")?,
            scope,
        })
    }

    pub(super) fn metadata(&self, method: &Method, uri: &Uri) -> Option<Reply> {
        if uri.query().is_some()
            || !matches!(
                uri.path(),
                METADATA | "/.well-known/oauth-protected-resource"
            )
        {
            return None;
        }
        if method != Method::GET {
            let mut response = reject(StatusCode::METHOD_NOT_ALLOWED);
            response
                .headers_mut()
                .insert(ALLOW, HeaderValue::from_static("GET"));
            return Some(response);
        }
        let mut response = Response::new(Full::new(self.metadata.clone()).boxed());
        let headers = response.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        // Discovery is public. As in reject(), do not keep the connection.
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        Some(response)
    }

    pub(super) async fn authorize(&self, headers: &HeaderMap) -> std::result::Result<(), Reply> {
        let (status, challenge) = match bearer(headers) {
            None if !headers.contains_key(AUTHORIZATION) => (StatusCode::UNAUTHORIZED, &self.login),
            None => (StatusCode::UNAUTHORIZED, &self.invalid),
            Some(token) => match self.verifier.verify(token).await {
                Err(Failure::Unavailable) => return Err(reject(StatusCode::SERVICE_UNAVAILABLE)),
                Err(Failure::Invalid) => (StatusCode::UNAUTHORIZED, &self.invalid),
                Ok(Some(scope)) if scope.split(' ').any(|s| s == self.scope) => return Ok(()),
                Ok(_) => (StatusCode::FORBIDDEN, &self.insufficient),
            },
        };
        let mut response = reject(status);
        response
            .headers_mut()
            .insert(WWW_AUTHENTICATE, challenge.clone());
        Err(response)
    }
}
