//! A proxy signs an assertion for its route. An OAuth server signs an access
//! token for the public MCP resource. Neither token substitutes for the other.
use super::keys::{Failure, KeySet};
use crate::{
    cpu::Cpu,
    error::{Error, Result, check, line},
};
use hyper::header::HeaderName;
use jsonwebtoken::{Algorithm, Validation, decode, decode_header};
use reqwest::Url;
use serde::Deserialize;
use std::{cell::Cell, env, sync::Arc, time::SystemTime};
use zeroize::Zeroizing;

const MAX_TOKEN: usize = 16 * 1024;
// The issuer's clock may run ahead by this many seconds. Expiry stays strict.
const CLOCK_SKEW: u64 = 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Profile {
    Proxy,
    Cloudflare,
    AccessToken,
}

pub(super) struct Verifier {
    validation: Arc<Validation>,
    keys: KeySet,
    profile: Profile,
    cpu: Cpu,
}

#[derive(Deserialize)]
struct Claims {
    // The library checks issuer membership. Also require a single string.
    #[serde(rename = "iss")]
    _issuer: String,
    sub: String,
    iat: u64,
    #[serde(rename = "type")]
    kind: Option<String>,
    typ: Option<String>,
    scope: Option<String>,
    cnf: Option<serde::de::IgnoredAny>,
}

pub(super) fn setting(name: &'static str) -> Result<String> {
    let value = env::var(name).map_err(|_| Error::Missing(name.into()))?;
    check(
        line(&value)?.trim() == value,
        "Invalid whitespace in JWT setting",
    )?;
    Ok(value)
}

/// Only an absent setting is optional. Check any value like a required one.
pub(super) fn optional(name: &'static str) -> Result<Option<String>> {
    env::var_os(name).map(|_| setting(name)).transpose()
}

fn https_url(s: &str) -> Result<Url> {
    // The parser repairs malformed input and reports each repair, as well as
    // any embedded credentials. Accept only input which needs none.
    let clean = Cell::new(true);
    Url::options()
        .syntax_violation_callback(Some(&|_| clean.set(false)))
        .parse(s)
        .ok()
        .filter(|url| {
            clean.get()
                && url.scheme() == "https"
                && url.port() != Some(0)
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or(Error::Invalid(
            "Expected an absolute HTTPS URL without credentials, query or fragment",
        ))
}

pub(super) fn assertion_header() -> Result<HeaderName> {
    let invalid =
        || Error::Invalid("Set IMAP_MCP_JWT_HEADER to a dedicated proxy assertion header");
    let name: HeaderName = setting("IMAP_MCP_JWT_HEADER")?
        .parse()
        .map_err(|_| invalid())?;
    // Require a private header. Never let a JWT overlap framing, MCP or
    // authentication headers, or survive the allowlist passed to rmcp.
    let s = name.as_str();
    if !(s.starts_with("x-") || s.starts_with("cf-"))
        || s.ends_with('-')
        || s.len() > 128
        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(invalid());
    }
    Ok(name)
}

impl Verifier {
    pub(super) fn proxy(header: &HeaderName) -> Result<Self> {
        let profile = if header == "cf-access-jwt-assertion" {
            Profile::Cloudflare
        } else {
            Profile::Proxy
        };
        Self::new(
            profile,
            &setting("IMAP_MCP_JWT_ISSUER")?,
            &setting("IMAP_MCP_JWT_AUDIENCE")?,
        )
    }

    pub(super) fn oauth(issuer: &str, resource: &str) -> Result<Self> {
        https_url(issuer)?;
        check(
            optional("IMAP_MCP_JWT_AUDIENCE")?.is_none_or(|audience| audience == resource),
            "OAuth audience must be the public HTTPS origin followed by /mcp",
        )?;
        Self::new(Profile::AccessToken, issuer, resource)
    }

    fn new(profile: Profile, issuer: &str, audience: &str) -> Result<Self> {
        check(
            jsonwebtoken::crypto::CryptoProvider::try_get_default().is_some(),
            "No JWT crypto provider",
        )?;
        let algorithm = match setting("IMAP_MCP_JWT_ALGORITHM")?.as_str() {
            "RS256" => Algorithm::RS256,
            "ES256" => Algorithm::ES256,
            _ => {
                return Err(Error::Invalid(
                    "Set IMAP_MCP_JWT_ALGORITHM to RS256 or ES256",
                ));
            }
        };
        let mut validation = Validation::new(algorithm);
        validation.set_required_spec_claims(&["iss", "aud", "exp", "sub"]);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[audience]);
        validation.sub = optional("IMAP_MCP_JWT_SUBJECT")?;
        validation.validate_nbf = true;
        validation.leeway = CLOCK_SKEW;
        // Cancel the leeway for expiry. A token is invalid from `exp` onwards,
        // but the library still accepts it during that second.
        validation.reject_tokens_expiring_in_less_than = CLOCK_SKEW + 1;
        let url = https_url(&setting("IMAP_MCP_JWT_JWKS_URL")?)?;
        let ca = optional("IMAP_MCP_JWT_CA_CERT")?;
        Ok(Self {
            validation: Arc::new(validation),
            keys: KeySet::new(url, algorithm, ca.as_deref())?,
            profile,
            cpu: Cpu::new(2),
        })
    }

    pub(super) async fn verify(&self, token: &str) -> std::result::Result<Option<String>, Failure> {
        if token.len() > MAX_TOKEN {
            return Err(Failure::Invalid);
        }
        // Unverified data can only select a cached key by ID. Never follow
        // a token-supplied key URL or select a different signing algorithm.
        let header = decode_header(token).map_err(|_| Failure::Invalid)?;
        if !self.validation.algorithms.contains(&header.alg)
            || header.jku.is_some()
            || header.jwk.is_some()
            || header.x5u.is_some()
            || header.x5c.is_some()
            || header.crit.is_some()
            || header.enc.is_some()
            || header.zip.is_some()
        {
            return Err(Failure::Invalid);
        }
        let id = header.kid.ok_or(Failure::Invalid)?;
        let key = self.keys.key(&id).await?;
        // The library panics if the clock is before 1970 or within the leeway
        // after it. A host without a battery-backed clock can boot like that.
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|t| t.as_secs())
            .ok()
            .filter(|now| *now >= CLOCK_SKEW)
            .ok_or(Failure::Invalid)?;
        let validation = self.validation.clone();
        let token = Zeroizing::new(token.to_owned());
        let verified = self
            .cpu
            .run(move || {
                decode::<Claims>(token.as_bytes(), &key, &validation)
                    .map_err(|_| Error::Invalid("Invalid JWT"))
            })
            .await
            .map_err(|_| Failure::Invalid)?;
        let claims = verified.claims;
        if !claims.accepts(self.profile, verified.header.typ.as_deref(), now) {
            return Err(Failure::Invalid);
        }
        Ok(claims.scope)
    }
}

impl Claims {
    fn accepts(&self, profile: Profile, typ: Option<&str>, now: u64) -> bool {
        // The library has checked `exp` and `nbf`, but does not know `iat`.
        // A confirmation claim requires a separate proof of possession.
        // Neither the proxy nor direct bearer mode verifies that proof.
        if self.cnf.is_some()
            || self.sub.trim().is_empty()
            || self.iat > now.saturating_add(CLOCK_SKEW)
        {
            return false;
        }
        let jwt = typ.is_none_or(|t| t.eq_ignore_ascii_case("jwt"));
        match profile {
            Profile::Proxy => jwt && self.typ.is_none(),
            Profile::Cloudflare => jwt && self.kind.as_deref() == Some("app") && self.typ.is_none(),
            Profile::AccessToken => {
                // RFC 9068, or the explicit signed access-token discriminator
                // used by Keycloak. Never accept a generic ID token.
                if self.kind.is_some() || self.typ.as_deref().is_some_and(|t| t != "Bearer") {
                    return false;
                }
                typ.is_some_and(|t| {
                    t.eq_ignore_ascii_case("at+jwt") || t.eq_ignore_ascii_case("application/at+jwt")
                }) || (jwt && self.typ.as_deref() == Some("Bearer"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jwt_issue_time_and_purpose() {
        let data = json!({"iss":"proxy","sub":"user","iat":100});
        let mut claims: Claims = serde_json::from_value(data).unwrap();
        assert!(!claims.accepts(Profile::Proxy, None, 100 - CLOCK_SKEW - 1));
        assert!(claims.accepts(Profile::Proxy, None, 100 - CLOCK_SKEW));
        assert!(!claims.accepts(Profile::Cloudflare, Some("JWT"), 150));
        assert!(!claims.accepts(Profile::AccessToken, Some("JWT"), 150));
        assert!(!claims.accepts(Profile::Proxy, Some("at+jwt"), 150));
        assert!(claims.accepts(Profile::AccessToken, Some("application/at+jwt"), 150));
        claims.typ = Some("Bearer".into());
        assert!(claims.accepts(Profile::AccessToken, Some("JWT"), 150));
        assert!(!claims.accepts(Profile::Proxy, Some("JWT"), 150));
    }

    #[test]
    fn only_explicit_https_endpoints() {
        assert!(https_url("https://id.test:8443/keys").is_ok());
        for url in [
            "http://id.test",
            "https:///id.test",
            "https:id.test",
            "https://",
            " https://id.test",
            "https://id.test/\tkeys",
            "https://id.test/%zz",
            "https://id.test:0",
            "https://id.test?x",
            "https://user:pass@id.test",
            "https://@id.test",
            "https://id.test/#x",
            "https://id.test\\other",
            "https://id.test/white space",
            "//id.test",
        ] {
            assert!(https_url(url).is_err());
        }
    }
}
