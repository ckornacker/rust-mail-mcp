use super::{Reply, reject};
#[cfg(feature = "jwt")]
use super::{
    jwt::{self, Verifier},
    keys::Failure,
    oauth::OAuth,
};
use crate::error::{Error, Result, check};
use aws_lc_rs::digest::{self, Digest};
use hyper::{
    HeaderMap, StatusCode,
    header::{AUTHORIZATION, HeaderValue, WWW_AUTHENTICATE},
};
use std::{
    env, fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub(super) enum Authentication {
    Bearer(Digest),
    #[cfg(feature = "jwt")]
    Proxy {
        header: hyper::header::HeaderName,
        verifier: Box<Verifier>,
    },
    #[cfg(feature = "jwt")]
    OAuth(Box<OAuth>),
}

fn token() -> Result<Digest> {
    let value = match (
        env::var_os("IMAP_MCP_BEARER_TOKEN_FILE"),
        env::var_os("IMAP_MCP_BEARER_TOKEN"),
    ) {
        (Some(path), None) => {
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
                .open(path)?;
            let meta = file.metadata()?;
            check(
                meta.is_file() && meta.mode() & 0o077 == 0,
                "Bearer token file must be private. Use permissions 0600",
            )?;
            let mut secret = Zeroizing::new(String::new());
            file.take(1025).read_to_string(&mut secret)?;
            check(secret.len() <= 1024, "Invalid bearer token file size")?;
            secret
        }
        (None, Some(secret)) => Zeroizing::new(
            secret
                .into_string()
                .map_err(|_| Error::Invalid("Invalid token encoding"))?,
        ),
        _ => {
            return Err(Error::Invalid(
                "Set exactly one of IMAP_MCP_BEARER_TOKEN_FILE and IMAP_MCP_BEARER_TOKEN",
            ));
        }
    };
    let token = value.trim_end_matches(['\r', '\n']);
    let core = token.trim_end_matches('=');
    check(
        (32..=512).contains(&core.len())
            && token.len().saturating_sub(core.len()) <= 2
            && core
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._~+/-".contains(&b)),
        "Expected a random 32–512 character bearer token",
    )?;
    Ok(digest::digest(&digest::SHA256, token.as_bytes()))
}

pub(super) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (scheme, value) = values.next()?.to_str().ok()?.split_once(' ')?;
    (values.next().is_none() && scheme.eq_ignore_ascii_case("bearer"))
        .then(|| value.trim_start_matches(' '))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Bearer,
    Proxy,
    OAuth,
}

impl Mode {
    fn load() -> Result<Self> {
        match env::var("IMAP_MCP_HTTPS_AUTH").as_deref() {
            Err(env::VarError::NotPresent) | Ok("bearer") => Ok(Self::Bearer),
            Ok("proxy-jwt") => Ok(Self::Proxy),
            Ok("oauth") => Ok(Self::OAuth),
            _ => Err(Error::Invalid(
                "Set IMAP_MCP_HTTPS_AUTH to bearer, proxy-jwt or oauth",
            )),
        }
    }
}

impl Authentication {
    #[cfg_attr(not(feature = "jwt"), expect(unused_variables))]
    pub(super) fn load(origin: &str) -> Result<Self> {
        let mode = Mode::load()?;
        // A typo in the subject restriction must not grant every user access.
        for (key, _) in env::vars_os() {
            let key = key.as_encoded_bytes();
            if key.starts_with(b"IMAP_MCP_JWT_") || key.starts_with(b"IMAP_MCP_OAUTH_") {
                let allowed = match key {
                    b"IMAP_MCP_JWT_HEADER" => mode == Mode::Proxy,
                    b"IMAP_MCP_OAUTH_SCOPE" => mode == Mode::OAuth,
                    b"IMAP_MCP_JWT_ISSUER"
                    | b"IMAP_MCP_JWT_AUDIENCE"
                    | b"IMAP_MCP_JWT_ALGORITHM"
                    | b"IMAP_MCP_JWT_JWKS_URL"
                    | b"IMAP_MCP_JWT_CA_CERT"
                    | b"IMAP_MCP_JWT_SUBJECT" => mode != Mode::Bearer,
                    _ => false,
                };
                check(
                    allowed,
                    "Unknown or incompatible JWT or OAuth setting for IMAP_MCP_HTTPS_AUTH",
                )?;
            }
        }
        check(
            mode == Mode::Bearer
                || env::var_os("IMAP_MCP_BEARER_TOKEN_FILE").is_none()
                    && env::var_os("IMAP_MCP_BEARER_TOKEN").is_none(),
            "Remove static bearer settings when using JWT authentication",
        )?;
        match mode {
            Mode::Bearer => token().map(Self::Bearer),
            #[cfg(feature = "jwt")]
            Mode::Proxy => {
                let header = jwt::assertion_header()?;
                let verifier = Box::new(Verifier::proxy(&header)?);
                Ok(Self::Proxy { header, verifier })
            }
            #[cfg(feature = "jwt")]
            Mode::OAuth => Ok(Self::OAuth(Box::new(OAuth::new(origin)?))),
            #[cfg(not(feature = "jwt"))]
            Mode::Proxy | Mode::OAuth => Err(Error::Invalid(
                "JWT authentication requires a build with --features jwt",
            )),
        }
    }

    pub(super) async fn authorize(&self, headers: &HeaderMap) -> std::result::Result<(), Reply> {
        match self {
            Self::Bearer(expected) => {
                if bearer(headers).is_some_and(|value| {
                    let actual = digest::digest(&digest::SHA256, value.as_bytes());
                    bool::from(actual.as_ref().ct_eq(expected.as_ref()))
                }) {
                    return Ok(());
                }
                let mut reply = reject(StatusCode::UNAUTHORIZED);
                reply.headers_mut().insert(
                    WWW_AUTHENTICATE,
                    HeaderValue::from_static("Bearer realm=\"imap-mcp\""),
                );
                Err(reply)
            }
            #[cfg(feature = "jwt")]
            Self::Proxy { header, verifier } => {
                // The proxy owns the public OAuth challenge. A forwarded
                // Authorization header is irrelevant to origin authentication.
                let mut values = headers.get_all(header).iter();
                let assertion = values.next().and_then(|v| v.to_str().ok());
                if let (Some(jwt), None) = (assertion, values.next()) {
                    match verifier.verify(jwt).await {
                        Ok(_) => return Ok(()),
                        Err(Failure::Unavailable) => {
                            return Err(reject(StatusCode::SERVICE_UNAVAILABLE));
                        }
                        Err(Failure::Invalid) => {}
                    }
                }
                Err(reject(StatusCode::FORBIDDEN))
            }
            #[cfg(feature = "jwt")]
            Self::OAuth(oauth) => oauth.authorize(headers).await,
        }
    }
}
