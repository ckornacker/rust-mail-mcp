pub mod changes;
mod criteria;
pub mod folders;
mod idle;
mod parts;
pub mod search;
pub mod sync;
mod transport;
mod utf7;

use crate::{
    account::{Account, Login, Security},
    domain::MailboxTarget,
    error::{Error, Result, check, line},
    net::{Network, connect_tcp, timed},
};
use async_imap::{Authenticator, Client, Session};
use chrono::{DateTime, FixedOffset};
use imap_proto::{AttributeValue, Capability, MailboxDatum, Response, ResponseCode, Status};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, MutexGuard};
use transport::{RESPONSE_BYTES, Transport};
use zeroize::Zeroizing;

const LOGIN_FAILED: &str =
    "IMAP authentication failed. Check username, password, login method and provider IMAP access";

#[derive(Default)]
struct Selected {
    count: Option<u32>,
    next: Option<u32>,
    highest: Option<u64>,
    validity: Option<u32>,
    flags: Vec<String>,
    permanent_flags: Vec<String>,
}

pub struct Imap {
    session: Session<Transport>,
    capabilities: Vec<String>,
    qresync: bool,
    hidden_folders: Vec<String>,
    last_used: Instant,
    cpu: crate::cpu::Cpu,
}

#[derive(Default)]
pub struct Pool(Mutex<Option<Imap>>);

// Taking the session out of the slot is deliberate. Timeout, cancellation,
// partial response or an unwound task must drop the stream, never recycle it.
pub struct Lease<'a> {
    slot: MutexGuard<'a, Option<Imap>>,
    pub client: Imap,
}
impl Lease<'_> {
    pub fn recycle(mut self) {
        self.client.last_used = Instant::now();
        *self.slot = Some(self.client);
    }
}
impl Pool {
    pub async fn acquire(&self, connect: impl AsyncFnOnce() -> Result<Imap>) -> Result<Lease<'_>> {
        let mut slot = self.0.lock().await;
        let client = if let Some(mut c) = slot.take()
            && c.reusable().await
        {
            c
        } else {
            connect().await?
        };
        Ok(Lease { slot, client })
    }
}

/// Answers each server challenge in order, then with empty responses.
struct Sasl(std::vec::IntoIter<Zeroizing<Vec<u8>>>);
impl Sasl {
    fn new<const N: usize>(replies: [Vec<u8>; N]) -> Self {
        Self(Vec::from(replies.map(Zeroizing::new)).into_iter())
    }
}
impl Authenticator for Sasl {
    type Response = Zeroizing<Vec<u8>>;
    fn process(&mut self, _: &[u8]) -> Self::Response {
        self.0.next().unwrap_or_default()
    }
}

// A CAPABILITY command can produce several untagged responses. Bound the
// complete reply, including duplicate names and the SASL mechanism prefix.
fn append_capabilities(names: &mut Vec<String>, list: &[Capability<'_>]) -> Result<()> {
    if names.len().saturating_add(list.len()) > 1024 {
        return Err(Error::Limit);
    }
    for capability in list {
        let (prefix, name) = match capability {
            Capability::Imap4rev1 => ("", "IMAP4REV1"),
            Capability::Auth(name) => ("AUTH=", name.as_ref()),
            Capability::Atom(name) => ("", name.as_ref()),
        };
        if prefix.len().saturating_add(name.len()) > 256 {
            return Err(Error::Limit);
        }
        let mut value = [prefix, name].concat();
        value.make_ascii_uppercase();
        names.push(value);
    }
    Ok(())
}

async fn capabilities(client: &mut Client<Transport>) -> Result<Vec<String>> {
    // The pre-authentication Client exposes parsed reads but no public
    // unverified command API. A distinct tag avoids the SDK's generated IDs.
    use tokio::io::AsyncWriteExt;
    client
        .get_mut()
        .write_all(b"PRE CAPABILITY\r\n")
        .await
        .map_err(|_| Error::Imap)?;
    client.get_mut().flush().await.map_err(|_| Error::Imap)?;
    let mut names = vec![];
    loop {
        let response = client.read_response().await.map_err(|_| Error::Imap)?;
        let response = response.ok_or(Error::Imap)?;
        match response.parsed() {
            Response::Capabilities(list) => append_capabilities(&mut names, list)?,
            Response::Done {
                tag,
                status: Status::Ok,
                ..
            } if tag.0 == "PRE" => return Ok(names),
            Response::Done { .. }
            | Response::Data {
                status: Status::Bye,
                ..
            } => return Err(Error::Imap),
            _ => {}
        }
    }
}

/// Connect up to the point where credentials can be sent.
async fn connect(net: &Network, a: &Account) -> Result<(Client<Transport>, Vec<String>)> {
    let socket = connect_tcp(&a.host, a.port, a.imap_connect_addr).await?;
    let stream = net
        .open_stream(&a.host, socket, a.security == Security::Tls)
        .await?;
    let mut client = Client::new(Transport::new(stream));
    let greeting = client.read_response().await.map_err(|_| Error::Imap)?;
    check(
        matches!(
            greeting.ok_or(Error::Imap)?.parsed(),
            Response::Data {
                status: Status::Ok,
                ..
            }
        ),
        "IMAP greeting refused",
    )?;
    let mut caps = Vec::new();
    if matches!(a.security, Security::StartTls | Security::Opportunistic) {
        caps = capabilities(&mut client).await?;
        if caps.iter().any(|s| s == "STARTTLS") {
            client
                .run_command_and_check_ok("STARTTLS", None)
                .await
                .map_err(|_| Error::Tls)?;
            // Unwrapping drops anything a peer injected before the handshake.
            let stream = client.into_inner().into_inner();
            client = Client::new(Transport::new(net.upgrade(&a.host, stream).await?));
            caps.clear();
        } else if net.strict || a.security == Security::StartTls {
            return Err(Error::Invalid("IMAP STARTTLS required but unavailable"));
        }
    }
    if a.login_method == Login::Auto && caps.is_empty() {
        caps = capabilities(&mut client).await?;
    }
    Ok((client, caps))
}

impl Imap {
    pub async fn open(net: &Network, a: &Account) -> Result<Self> {
        let (user, pass) = a.imap_credentials()?;
        check(
            !net.strict || a.security != Security::Plain,
            "Plain IMAP disabled. Configure TLS or required STARTTLS",
        )?;
        let (client, caps) = timed(a.timeout_ms, connect(net, a)).await?;
        let offers = |name: &str| caps.iter().any(|s| s == name);
        let method = match a.login_method {
            Login::Auto if offers("AUTH=PLAIN") => Login::Plain,
            Login::Auto if offers("AUTH=LOGIN") => Login::Sasl,
            Login::Auto if offers("LOGINDISABLED") => {
                return Err(Error::Invalid("No supported IMAP login mechanism"));
            }
            Login::Auto => Login::Command,
            method => method,
        };
        let session = timed(a.timeout_ms, async {
            match method {
                Login::Plain => {
                    let reply = [b"\0", user.as_bytes(), b"\0", pass.as_bytes()].concat();
                    client.authenticate("PLAIN", Sasl::new([reply])).await
                }
                Login::Sasl => {
                    let replies = [user.into(), pass.into()];
                    client.authenticate("LOGIN", Sasl::new(replies)).await
                }
                // Traditional LOGIN must bypass SASL even if the server advertises it.
                Login::Command | Login::Auto => client.login(user, pass).await,
            }
            .map_err(|(error, _)| match error {
                async_imap::error::Error::No(s) if s.contains("UNAVAILABLE") => {
                    Error::Invalid("IMAP authentication service unavailable")
                }
                _ => Error::Invalid(LOGIN_FAILED),
            })
        })
        .await?;
        Ok(Self {
            session,
            capabilities: Vec::new(),
            qresync: false,
            hidden_folders: a.hidden_folders.clone(),
            last_used: Instant::now(),
            cpu: net.cpu.clone(),
        })
    }
    async fn reusable(&mut self) -> bool {
        let idle = self.last_used.elapsed();
        if idle >= Duration::from_secs(300) {
            return false;
        }
        if idle < Duration::from_secs(10) && self.session.get_mut().quiet().await {
            return true;
        }
        timed(Some(4000), self.probe()).await.is_ok()
    }
    async fn probe(&mut self) -> Result<()> {
        self.session.get_mut().set_limit(256 * 1024);
        self.session.noop().await?;
        Ok(())
    }
    async fn extensions(&mut self) -> Result<&[String]> {
        if self.capabilities.is_empty() {
            let mut caps = vec![];
            self.command("CAPABILITY", |r| {
                if let Response::Capabilities(list) = r {
                    append_capabilities(&mut caps, list)?;
                }
                Ok(())
            })
            .await?;
            self.capabilities = caps;
        }
        Ok(&self.capabilities)
    }

    // Some async-imap stream helpers end at *any* tagged completion. Use its
    // parsed responses directly so a tagged NO, BAD or EOF can never mean success.
    async fn command(
        &mut self,
        cmd: &str,
        mut visit: impl FnMut(&Response<'_>) -> Result<()>,
    ) -> Result<()> {
        check(
            cmd.len() <= 16384 && !cmd.contains(['\r', '\n', '\0']),
            "Invalid or oversized IMAP command",
        )?;
        let tag = self.session.run_command(cmd).await?;
        loop {
            self.session.get_mut().set_limit(RESPONSE_BYTES);
            let r = self
                .session
                .read_response()
                .await
                .map_err(|_| Error::Imap)?
                .ok_or(Error::Imap)?;
            match r.parsed() {
                Response::Done { tag: t, status, .. } if *t == tag => {
                    if *status != Status::Ok {
                        return Err(Error::Refused);
                    }
                    return visit(r.parsed());
                }
                Response::Done { .. }
                | Response::Continue(_)
                | Response::Data {
                    status: Status::Bye,
                    ..
                } => return Err(Error::Imap),
                other => visit(other)?,
            }
        }
    }
    async fn select(&mut self, folder: &str) -> Result<Selected> {
        self.select_mode(folder, false).await
    }
    async fn select_mode(&mut self, folder: &str, condstore: bool) -> Result<Selected> {
        let mut selected = Selected::default();
        let extra = if condstore { " (CONDSTORE)" } else { "" };
        self.command(&format!("SELECT {}{extra}", mailbox(folder)?), |r| {
            match r {
                Response::MailboxData(MailboxDatum::Exists(n)) => selected.count = Some(*n),
                Response::MailboxData(MailboxDatum::Flags(flags)) => {
                    selected.flags = flags.iter().map(ToString::to_string).collect();
                }
                Response::Data {
                    status: Status::Ok,
                    outcome,
                    ..
                }
                | Response::Done { outcome, .. } => match &outcome.code {
                    Some(ResponseCode::UidValidity(n)) => {
                        if *n == 0 || selected.validity.replace(*n).is_some_and(|prev| prev != *n) {
                            return Err(Error::StaleMailbox);
                        }
                    }
                    Some(ResponseCode::UidNext(n)) => {
                        if *n == 0 || selected.next.replace(*n).is_some_and(|prev| prev != *n) {
                            return Err(Error::StaleMailbox);
                        }
                    }
                    Some(ResponseCode::HighestModSeq(n)) => {
                        if selected.highest.replace(*n).is_some_and(|prev| prev != *n) {
                            return Err(Error::StaleMailbox);
                        }
                    }
                    Some(ResponseCode::PermanentFlags(flags)) => {
                        selected.permanent_flags = flags.iter().map(ToString::to_string).collect();
                    }
                    _ => {}
                },
                _ => {}
            }
            Ok(())
        })
        .await?;
        Ok(selected)
    }
    async fn select_target(&mut self, target: &MailboxTarget) -> Result<Selected> {
        let selected = self.select(target.folder.as_str()).await?;
        if let Some(expected) = target.validity
            && selected.validity != Some(expected.get())
        {
            return Err(Error::StaleMailbox);
        }
        Ok(selected)
    }
    pub async fn test(net: &Network, a: &Account) -> Result<()> {
        let mut c = Self::open(net, a).await?;
        let _ = c
            .folders()
            .await
            .map_err(|_| Error::Invalid("IMAP folder listing failed after login"))?;
        let _ = c.session.logout().await;
        Ok(())
    }
}
fn quoted(value: &str) -> Result<String> {
    Ok(format!(
        "\"{}\"",
        line(value)?.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}
fn mailbox(value: &str) -> Result<String> {
    quoted(&utf7::encode(line(value)?))
}
/// The UID of a FETCH response, if it has exactly one valid UID.
fn fetched_uid(attrs: &[AttributeValue<'_>]) -> Result<Option<u32>> {
    let mut uids = attrs.iter().filter_map(|a| match a {
        AttributeValue::Uid(n) => Some(*n),
        _ => None,
    });
    let uid = uids.next();
    if uid == Some(0) || uids.next().is_some() {
        return Err(Error::Imap);
    }
    Ok(uid)
}
fn internal_date(value: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_str(value.trim(), "%d-%b-%Y %H:%M:%S %z").ok()
}

fn flag_names(flags: &[impl AsRef<str>]) -> Result<Vec<String>> {
    if flags.len() > 1024 || flags.iter().any(|f| f.as_ref().len() > 1024) {
        return Err(Error::Limit);
    }
    Ok(flags.iter().map(|f| f.as_ref().to_owned()).collect())
}
fn uid_set(ids: &[u32]) -> Result<String> {
    check(
        !ids.is_empty() && !ids.contains(&0),
        "Explicit positive UIDs required",
    )?;
    use std::fmt::Write;
    let mut set = String::with_capacity(ids.len().saturating_mul(11));
    for uid in ids {
        if !set.is_empty() {
            set.push(',');
        }
        write!(set, "{uid}").map_err(|_| Error::Limit)?;
    }
    Ok(set)
}
