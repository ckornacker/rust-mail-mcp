use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

// Only local diagnostics can cross the CLI/MCP boundary. Protocol and parser
// errors routinely contain credentials, raw commands or entire message bodies.
#[derive(Debug, Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Set {0} before launching the server")]
    Missing(String),
    #[error("Cannot read or update private files. Check paths, permissions and disk space")]
    File,
    #[error(
        "Could not authenticate or decode the store. Check the key and restore a matching backup"
    )]
    Store,
    #[error("Connection failed. Check host, port and network access")]
    Connect,
    #[error("TLS failed. Check security mode, host name and trusted CA certificates")]
    Tls,
    #[error("{0}")]
    Unsupported(&'static str),
    #[error("IMAP command refused. Check folder, UID and permissions")]
    Refused,
    #[error("IMAP session failed. Check the mailbox before repeating a write")]
    Imap,
    #[error("Invalid COPYUID confirmation. Check source and destination before retrying")]
    CopyConfirmation,
    #[error("Mailbox UIDVALIDITY changed or unavailable. Refresh the message selection")]
    StaleMailbox,
    #[error("SMTP rejected the sender. Check the From address and sender permissions")]
    SenderRejected,
    #[error("SMTP rejected a recipient. No message submitted. Check all recipients")]
    RecipientRejected,
    #[error("SMTP rejected the message. Check the size and provider policies")]
    MessageRejected,
    #[error("SMTP session failed before submission. Check connectivity and submission settings")]
    SmtpSession,
    #[error("SMTP delivery is uncertain. Check delivery before resending")]
    DeliveryUncertain,
    #[error("Cancelled. Check completion before repeating a write")]
    Cancelled,
    #[error("Request timed out. Check completion before repeating a write")]
    Timeout,
    #[error("Request exceeds a resource limit. Narrow the selection or reduce the message size")]
    Limit,
    #[error("Service is busy. Try again later")]
    Busy,
    #[error("Cannot obtain secure randomness from the operating system")]
    Random,
    #[error("Mail processing failed. Check message size and encoding")]
    Mime,
}
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::File
    }
}
impl From<async_imap::error::Error> for Error {
    fn from(e: async_imap::error::Error) -> Self {
        match e {
            async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_) => Self::Refused,
            _ => Self::Imap,
        }
    }
}
pub fn check(condition: bool, message: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::Invalid(message))
    }
}
pub fn line(value: &str) -> Result<&str> {
    check(
        !value.trim().is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control),
        "Expected a nonempty single line of at most 4096 bytes",
    )?;
    Ok(value)
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid_request",
            Self::Missing(_) => "missing_credential",
            Self::File | Self::Store => "configuration_error",
            Self::Connect => "connection_failed",
            Self::Tls => "tls_failed",
            Self::Unsupported(_) => "unsupported",
            Self::Refused => "imap_refused",
            Self::Imap => "imap_session_failed",
            Self::CopyConfirmation => "invalid_copy_confirmation",
            Self::StaleMailbox => "stale_mailbox",
            Self::SenderRejected => "sender_rejected",
            Self::RecipientRejected => "recipient_rejected",
            Self::MessageRejected => "message_rejected",
            Self::SmtpSession => "smtp_session_failed",
            Self::DeliveryUncertain => "delivery_uncertain",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Busy => "busy",
            Self::Limit => "limit_exceeded",
            Self::Random => "randomness_unavailable",
            Self::Mime => "invalid_message",
        }
    }
}

// Infallible conversions and validated requests share the same catalog.
impl From<std::convert::Infallible> for Error {
    fn from(never: std::convert::Infallible) -> Self {
        match never {}
    }
}
