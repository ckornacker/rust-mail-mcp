//! Pump io-smtp's protocol state machines over the same verified TLS
//! transport as IMAP. One connection per submission, no retry after DATA.
use crate::{
    account::Account,
    error::{Error, Result, check},
    mail::compose::Outgoing,
    net::{Network, Stream, connect_tcp, timed},
};
use io_smtp::{
    coroutine::{SmtpCoroutine, SmtpCoroutineState::*, SmtpYield, SmtpYield::*},
    message::{SmtpMessageSend, SmtpMessageSendError, SmtpMessageSendOptions},
    rfc3207::starttls::SmtpStartTls,
    rfc5321::{
        SmtpEhloDomain, SmtpForwardPath, SmtpMailbox, data::SmtpDataError, ehlo::SmtpEhlo,
        greeting::SmtpGreetingGet, mail::SmtpMailError, quit::SmtpQuit, rcpt::SmtpRcptError,
    },
    sasl::{auth_login::SmtpAuthLogin, auth_plain::SmtpAuthPlain},
};
use std::net::IpAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

async fn drive<T, E>(
    stream: &mut Stream,
    op: impl SmtpCoroutine<Yield = SmtpYield, Return = std::result::Result<T, E>>,
) -> Result<T> {
    pump(stream, op, |_| Error::SmtpSession, || Error::SmtpSession).await
}

fn submission_error(error: SmtpMessageSendError) -> Error {
    use SmtpMessageSendError::*;
    match error {
        MailFrom(SmtpMailError::Rejected { .. }) => Error::SenderRejected,
        RcptTo {
            error: SmtpRcptError::Rejected { .. },
            ..
        }
        | NoRecipient(_) => Error::RecipientRejected,
        MailFrom(_) | RcptTo { .. } => Error::SmtpSession,
        Data(
            SmtpDataError::CommandRejected { .. }
            | SmtpDataError::BodyRejected {
                code: 400..=599, ..
            },
        ) => Error::MessageRejected,
        Data(_) => Error::DeliveryUncertain,
    }
}

async fn pump<T, E>(
    stream: &mut Stream,
    mut op: impl SmtpCoroutine<Yield = SmtpYield, Return = std::result::Result<T, E>>,
    classify: impl Fn(E) -> Error,
    io_error: impl Fn() -> Error,
) -> Result<T> {
    let mut buf = [0u8; 8192];
    let mut arg = None;
    let mut received = 0usize;
    loop {
        match op.resume(arg.take()) {
            Complete(v) => return v.map_err(&classify),
            Yielded(WantsRead) => {
                let n = stream.read(&mut buf).await.map_err(|_| io_error())?;
                received = received.saturating_add(n);
                if n == 0 || received > 1024 * 1024 {
                    return Err(io_error());
                }
                arg = Some(buf.get(..n).ok_or_else(&io_error)?);
            }
            Yielded(WantsWrite(data)) => {
                stream
                    .write_all(&Zeroizing::new(data))
                    .await
                    .map_err(|_| io_error())?;
                stream.flush().await.map_err(|_| io_error())?;
            }
        }
    }
}

// There is no configured client FQDN. Use the address selected by the OS
// for this connection, including when repeating EHLO after STARTTLS.
fn ehlo_domain(ip: IpAddr) -> SmtpEhloDomain<'static> {
    match ip.to_canonical() {
        IpAddr::V4(addr) => addr.into(),
        IpAddr::V6(addr) => addr.into(),
    }
}

async fn open(net: &Network, a: &Account) -> Result<Stream> {
    let (smtp, user, pass) = a.submission()?;
    let implicit = match smtp.port {
        465 => true,
        25 | 587 => false,
        _ => smtp.implicit_tls,
    };
    let socket = connect_tcp(&smtp.host, smtp.port, None).await?;
    let domain = ehlo_domain(socket.local_addr().map_err(|_| Error::Connect)?.ip());
    let mut stream = net.open_stream(&smtp.host, socket, implicit).await?;
    drive(&mut stream, SmtpGreetingGet::new())
        .await
        .map_err(|_| Error::Invalid("SMTP greeting failed. Check host and security mode"))?;
    let mut caps = drive(&mut stream, SmtpEhlo::new(domain.clone())).await?;
    if !implicit {
        check(
            caps.iter().any(|c| c.eq_ignore_ascii_case("STARTTLS")),
            "SMTP server did not advertise required STARTTLS",
        )?;
        let leftover = drive(&mut stream, SmtpStartTls::new())
            .await
            .map_err(|_| Error::Tls)?;
        check(leftover.is_empty(), "Unexpected data at SMTP TLS upgrade")?;
        stream = net.upgrade(&smtp.host, stream).await?;
        caps = drive(&mut stream, SmtpEhlo::new(domain.clone())).await?;
    }
    let supports = |name: &str| {
        caps.iter().any(|s| {
            let mut words = s.split([' ', '=']);
            words.next().is_some_and(|s| s.eq_ignore_ascii_case("AUTH"))
                && words.any(|w| w.eq_ignore_ascii_case(name))
        })
    };
    let pass = pass.into();
    let error = |_| Error::Invalid("SMTP authentication failed. Check submission credentials");
    if supports("PLAIN") {
        drive(
            &mut stream,
            SmtpAuthPlain::new(None::<&str>, user, &pass, domain, Default::default()),
        )
        .await
        .map_err(error)?;
    } else if supports("LOGIN") {
        drive(
            &mut stream,
            SmtpAuthLogin::new(user, &pass, domain, Default::default()),
        )
        .await
        .map_err(error)?;
    } else {
        return Err(Error::Invalid(
            "SMTP server must support PLAIN or LOGIN over TLS",
        ));
    }
    Ok(stream)
}
pub async fn submit(net: &Network, a: &Account, message: Option<&mut Outgoing>) -> Result<()> {
    let mut stream = timed(a.timeout_ms, open(net, a)).await?;
    if let Some(msg) = message {
        let parse = |s| {
            SmtpMailbox::try_from(s).map_err(|_| Error::Invalid("Invalid SMTP envelope address"))
        };
        let recipients = msg
            .recipients
            .iter()
            .map(|s| parse(s.as_str()).map(SmtpForwardPath::from))
            .collect::<Result<Vec<_>>>()?;
        // io-smtp strips Bcc including folded lines from the DATA copy. The
        // original raw bytes retain Bcc for the caller's private Sent folder.
        let send = SmtpMessageSend::new(
            parse(msg.sender.as_str())?.into(),
            recipients,
            if a.save_to_sent {
                msg.raw.clone()
            } else {
                std::mem::take(&mut msg.raw)
            },
            // Rejecting any RCPT must abort the envelope before DATA.
            SmtpMessageSendOptions {
                keep_bcc: false,
                skip_refused_recipients: false,
                ..Default::default()
            },
        );
        pump(&mut stream, send, submission_error, || {
            Error::DeliveryUncertain
        })
        .await?;
    }
    // A missed QUIT response does not reverse a successful DATA response.
    let _ = timed(Some(1000), drive(&mut stream, SmtpQuit::new())).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ehlo_uses_smtp_address_literals_for_both_ip_families() {
        for (ip, expected) in [
            ("192.0.2.17", "[192.0.2.17]"),
            ("::ffff:192.0.2.17", "[192.0.2.17]"),
            ("2001:db8::17", "[IPv6:2001:db8::17]"),
        ] {
            assert_eq!(ehlo_domain(ip.parse().unwrap()).to_string(), expected);
        }
    }
}
