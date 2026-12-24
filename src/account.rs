use crate::error::{Error, Result, check, line};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, net::SocketAddr};
use zeroize::Zeroizing;
/// Only expose a password explicitly at a credential or storage boundary.
/// Intentionally no Debug, Display, Deref or AsRef.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Secret(Zeroizing<String>);
impl Secret {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Login {
    #[default]
    #[serde(rename = "AUTO")]
    Auto,
    #[serde(rename = "LOGIN")]
    Command,
    #[serde(rename = "AUTH=LOGIN")]
    Sasl,
    #[serde(rename = "AUTH=PLAIN")]
    Plain,
}
impl Login {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::Command => "LOGIN",
            Self::Sasl => "AUTH=LOGIN",
            Self::Plain => "AUTH=PLAIN",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Security {
    #[default]
    Tls,
    StartTls,
    Opportunistic,
    Plain,
}
impl Security {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tls => "TLS",
            Self::StartTls => "STARTTLS",
            Self::Opportunistic => "OPPORTUNISTIC",
            Self::Plain => "PLAIN",
        }
    }
}

// IMAP reuse is an explicit choice. A missing environment-managed value
// must never silently select the IMAP credential.
#[derive(Clone, Deserialize, Serialize)]
pub enum SmtpCredential<T> {
    Own(T),
    ReuseImap,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Smtp {
    pub host: String,
    pub port: u16,
    pub implicit_tls: bool,
    pub user: SmtpCredential<String>,
    pub password: SmtpCredential<Secret>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub security: Security,
    // Set on the runtime copy only. The in-memory vault serializes this
    // address, but the CLI saves the original account without overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imap_connect_addr: Option<SocketAddr>,
    // A runtime override like the address. Hiding a folder only tidies results.
    // It stays accessible by name and is no access restriction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_folders: Vec<String>,
    pub login_method: Login,
    pub user: String,
    pub password: Secret,
    pub email: String,
    pub smtp: Option<Smtp>,
    pub save_to_sent: bool,
    pub sent_folder: Option<String>,
    pub default_bcc: Vec<String>,
    pub allowed_from: Vec<String>,
    pub timeout_ms: Option<u64>,
}

pub fn host(value: &str) -> Result<String> {
    if let Ok(ip) = value.parse::<std::net::IpAddr>() {
        return Ok(ip.to_string());
    }
    let ascii = idna::domain_to_ascii_strict(value)
        .map_err(|_| Error::Invalid("Invalid server hostname"))?;
    check(
        !ascii.is_empty()
            && ascii.split('.').all(|s| {
                !s.is_empty()
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }),
        "Expected a hostname or IP address without a port",
    )?;
    Ok(ascii)
}

pub fn variable(name: &str, field: &str) -> String {
    let key: String = name
        .to_uppercase()
        .encode_utf16()
        .map(|u| {
            u8::try_from(u)
                .ok()
                .filter(u8::is_ascii_alphanumeric)
                .map(char::from)
                .unwrap_or('_')
        })
        .collect();
    format!("IMAP_MCP_ACCOUNT_{key}_{field}")
}
/// Validate only the on-disk account format, before resolving overrides.
pub fn validate_stored(accounts: &[Account]) -> Result<()> {
    let (mut ids, mut names) = (HashSet::new(), HashSet::new());
    for a in accounts {
        check(
            a.imap_connect_addr.is_none() && a.hidden_folders.is_empty(),
            "IMAP_CONNECT_ADDR and HIDDEN_FOLDERS are runtime overrides and cannot be stored",
        )?;
        line(&a.name)?;
        line(&a.id)?;
        host(&a.host)?;
        check(a.port > 0, "Invalid IMAP port")?;
        check(
            ids.insert(&a.id) && names.insert(variable(&a.name, "")),
            "Duplicate account ID or normalized account name",
        )?;
        if let Some(s) = &a.smtp {
            host(&s.host)?;
            check(s.port > 0, "Invalid SMTP port")?;
        }
        if let Some(folder) = &a.sent_folder {
            line(folder)?;
        }
    }
    Ok(())
}

impl Account {
    // Always apply overrides to an ephemeral copy, never to the CLI's stored values.
    pub fn resolved(mut self, lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let get = |field| lookup(&variable(&self.name, field));
        if let Some(value) = get("IMAP_CONNECT_ADDR") {
            let addr = value.parse::<SocketAddr>().map_err(|_| {
                Error::Invalid("Expected an IP address and port in IMAP_CONNECT_ADDR")
            })?;
            check(
                addr.port() != 0 && !addr.ip().is_unspecified() && !addr.ip().is_multicast(),
                "Invalid IMAP connection address or port",
            )?;
            check(
                matches!(self.security, Security::Tls | Security::StartTls),
                "IMAP_CONNECT_ADDR requires implicit TLS or mandatory STARTTLS",
            )?;
            self.imap_connect_addr = Some(addr);
        }
        if let Some(value) = get("HIDDEN_FOLDERS") {
            self.hidden_folders = value
                .split(',')
                .map(|name| Ok(line(name.trim())?.to_owned()))
                .collect::<Result<_>>()?;
        }
        if let Some(v) = get("IMAP_USERNAME") {
            self.user = v;
        }
        if let Some(v) = get("IMAP_PASSWORD") {
            self.password = Secret::new(v);
        }
        if let Some(s) = &mut self.smtp {
            if let Some(v) = get("SMTP_USERNAME") {
                s.user = SmtpCredential::Own(v);
            }
            if let Some(v) = get("SMTP_PASSWORD") {
                s.password = SmtpCredential::Own(Secret::new(v));
            }
        }
        Ok(self)
    }
    fn credential<'a>(&self, s: &'a str, field: &str) -> Result<&'a str> {
        if s.is_empty() {
            return Err(Error::Missing(variable(&self.name, field)));
        }
        line(s)
    }
    pub fn imap_credentials(&self) -> Result<(&str, &str)> {
        Ok((
            self.credential(&self.user, "IMAP_USERNAME")?,
            self.credential(self.password.expose(), "IMAP_PASSWORD")?,
        ))
    }
    pub fn submission(&self) -> Result<(&Smtp, &str, &str)> {
        let disabled = || {
            Error::Invalid(
                "Configure an SMTP endpoint and credentials or explicit IMAP reuse with edit",
            )
        };
        let s = self.smtp.as_ref().ok_or_else(disabled)?;
        let user = match &s.user {
            SmtpCredential::Own(v) => self.credential(v, "SMTP_USERNAME")?,
            SmtpCredential::ReuseImap => self.credential(&self.user, "IMAP_USERNAME")?,
        };
        let pass = match &s.password {
            SmtpCredential::Own(v) => self.credential(v.expose(), "SMTP_PASSWORD")?,
            SmtpCredential::ReuseImap => {
                self.credential(self.password.expose(), "IMAP_PASSWORD")?
            }
        };
        Ok((s, user, pass))
    }
}
