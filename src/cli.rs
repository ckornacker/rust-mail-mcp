use crate::{
    account::{self, Account, Login, Secret, Security, Smtp, SmtpCredential, variable},
    error::{Error, Result, check, line},
    imap::Imap,
    mail::compose::validate_email,
    net::{Network, timed},
    smtp,
    store::Store,
};
use std::{
    env,
    io::{self, Write},
};
use tokio::runtime::Runtime;

const USAGE: &str = "rust-mail-mcp [stdio | https | list | add | edit NAME | test NAME | test-smtp NAME | remove NAME]";
pub fn help() -> Result<()> {
    writeln!(io::stdout(), "{USAGE}")?;
    Ok(())
}

struct Provider {
    domains: &'static str,
    imap: &'static str,
    imap_port: u16,
    smtp: &'static str,
    smtp_port: u16,
}
const fn preset(
    domains: &'static str,
    imap: &'static str,
    smtp: &'static str,
    smtp_port: u16,
) -> Provider {
    Provider {
        domains,
        imap,
        imap_port: 993,
        smtp,
        smtp_port,
    }
}
#[rustfmt::skip]
const PROVIDERS: &[Provider] = &[
    preset("gmail.com googlemail.com", "imap.gmail.com", "smtp.gmail.com", 465),
    preset("outlook.com hotmail.com live.com msn.com", "outlook.office365.com", "smtp-mail.outlook.com", 587),
    preset("yahoo.com yahoo.de yahoo.co.uk ymail.com", "imap.mail.yahoo.com", "smtp.mail.yahoo.com", 465),
    preset("icloud.com me.com mac.com", "imap.mail.me.com", "smtp.mail.me.com", 587),
    preset("gmx.net gmx.de gmx.at gmx.ch gmx.com", "imap.gmx.net", "mail.gmx.net", 587),
    preset("web.de", "imap.web.de", "smtp.web.de", 587),
    preset("ionos.de 1und1.de 1and1.com", "imap.ionos.de", "smtp.ionos.de", 587),
    preset("mailbox.org", "imap.mailbox.org", "smtp.mailbox.org", 587),
    preset("posteo.de posteo.net", "posteo.de", "posteo.de", 587),
    preset("aol.com aol.de", "imap.aol.com", "smtp.aol.com", 465),
    preset("zoho.com zohomail.com", "imap.zoho.com", "smtp.zoho.com", 465),
    preset("fastmail.com fastmail.fm", "imap.fastmail.com", "smtp.fastmail.com", 465),
    // The local Proton bridge upgrades both of its ports with STARTTLS.
    Provider { imap_port: 1143, ..preset("protonmail.com proton.me pm.me", "127.0.0.1", "127.0.0.1", 1025) },
];
fn provider(address: &str) -> Option<&'static Provider> {
    let domain = address.rsplit_once('@')?.1.to_ascii_lowercase();
    PROVIDERS.iter().find(|p| {
        p.domains
            .split(' ')
            .any(|d| domain == d || domain.strip_suffix(d).is_some_and(|s| s.ends_with('.')))
    })
}

fn prompt(label: &str, default: &str) -> Result<String> {
    let mut out = io::stderr();
    write!(out, "{label}")?;
    if !default.is_empty() {
        write!(out, " [{}]", line(default)?)?;
    }
    write!(out, "> ")?;
    out.flush()?;
    let mut s = String::new();
    check(
        io::stdin().read_line(&mut s)? > 0,
        "Input closed. No changes saved",
    )?;
    let s = s.trim();
    if s.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(line(s)?.to_string())
    }
}
fn yes(label: &str, default: bool) -> Result<bool> {
    match prompt(label, if default { "Y" } else { "N" })?
        .to_ascii_uppercase()
        .as_str()
    {
        "Y" | "YES" => Ok(true),
        "N" | "NO" => Ok(false),
        _ => Err(Error::Invalid("Choose Y or N")),
    }
}
fn port(label: &str, default: u16) -> Result<u16> {
    prompt(label, &default.to_string())?
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or(Error::Invalid("Expected a port between 1 and 65535"))
}
fn credential(name: &str, key: &str, previous: Option<&str>) -> Result<String> {
    let value = if key.ends_with("PASSWORD") {
        rpassword::prompt_password(format!(
            "{key} (:env for environment{})> ",
            if previous.is_some() {
                ", Enter to keep"
            } else {
                ""
            }
        ))?
    } else {
        prompt(
            &format!("{key} (:env for environment)"),
            previous.unwrap_or(""),
        )?
    };
    let value = if value.is_empty() {
        previous
            .ok_or(Error::Invalid("Enter a credential or :env"))?
            .to_owned()
    } else {
        value
    };
    if value.is_empty() || value == ":env" {
        writeln!(
            io::stderr(),
            "Set {} before starting the service",
            variable(name, key)
        )?;
        Ok(String::new())
    } else {
        line(&value)?;
        Ok(value)
    }
}
fn addresses(label: &str, old: &[String]) -> Result<Vec<String>> {
    let s = prompt(label, &old.join(", "))?;
    if s.is_empty() || s == "-" {
        return Ok(vec![]);
    }
    s.split(',')
        .map(|s| {
            validate_email(s.trim())?;
            Ok(s.trim().to_owned())
        })
        .collect()
}
fn submission(
    a: &Account,
    preset: Option<&Provider>,
    email: &str,
    same_imap: bool,
) -> Result<Option<Smtp>> {
    if !yes("Enable SMTP (Y/N)", a.smtp.is_some())? {
        return Ok(None);
    }
    let old = a.smtp.as_ref();
    let host = account::host(&prompt(
        "SMTP host",
        old.map(|s| s.host.as_str())
            .or_else(|| preset.map(|p| p.smtp))
            .unwrap_or(""),
    )?)?;
    let old = old.filter(|s| s.host == host);
    let port = port(
        "SMTP port",
        old.map(|s| s.port)
            .or_else(|| preset.map(|p| p.smtp_port))
            .unwrap_or(587),
    )?;
    let secure = match port {
        465 => true,
        25 | 587 => false,
        _ => yes(
            "Implicit TLS (Y), required STARTTLS (N)",
            old.is_some_and(|s| s.implicit_tls),
        )?,
    };
    let reuse = yes(
        &format!("Reuse IMAP credentials for {host} (Y/N)"),
        same_imap && old.is_some_and(|s| matches!(s.user, SmtpCredential::ReuseImap)),
    )?;
    let (user, password) = if reuse {
        (SmtpCredential::ReuseImap, SmtpCredential::ReuseImap)
    } else {
        let previous_user = old.and_then(|s| match &s.user {
            SmtpCredential::Own(user) => Some(user.as_str()),
            SmtpCredential::ReuseImap => None,
        });
        let previous_pass = old.and_then(|s| match &s.password {
            SmtpCredential::Own(pass) => Some(pass.expose()),
            SmtpCredential::ReuseImap => None,
        });
        let user = credential(&a.name, "SMTP_USERNAME", previous_user.or(Some(email)))?;
        let password = credential(&a.name, "SMTP_PASSWORD", previous_pass)?;
        (
            SmtpCredential::Own(user),
            SmtpCredential::Own(Secret::new(password)),
        )
    };
    Ok(Some(Smtp {
        host,
        port,
        implicit_tls: secure,
        user,
        password,
    }))
}

fn configure(mut a: Account) -> Result<Account> {
    let email = prompt("From email", &a.email)?;
    validate_email(&email)?;
    let preset = provider(&email);
    let host = account::host(&prompt(
        "IMAP host",
        if a.host.is_empty() {
            preset.map_or("", |p| p.imap)
        } else {
            &a.host
        },
    )?)?;
    let same = host == a.host;
    let preset = preset.filter(|p| p.imap == host);
    let default = match preset {
        _ if same => a.security,
        Some(p) if p.imap_port != 993 => Security::StartTls,
        _ => Security::Tls,
    };
    let mode = prompt(
        "IMAP security TLS / STARTTLS (stdio only also supports OPPORTUNISTIC / PLAIN)",
        default.label(),
    )?;
    let security = match mode.to_ascii_uppercase().as_str() {
        "TLS" => Security::Tls,
        "STARTTLS" => Security::StartTls,
        "PLAIN" => Security::Plain,
        "OPPORTUNISTIC" => Security::Opportunistic,
        _ => return Err(Error::Invalid("Invalid IMAP security mode")),
    };
    if matches!(security, Security::Plain | Security::Opportunistic) {
        check(
            prompt(
                "Credentials may travel unencrypted. Type ALLOW PLAINTEXT to accept for trusted local stdio",
                "",
            )? == "ALLOW PLAINTEXT",
            "Insecure mode cancelled",
        )?;
    }
    let tls = security == Security::Tls;
    let default_port = if same && security == a.security {
        a.port
    } else if tls {
        993
    } else {
        preset
            .map(|p| p.imap_port)
            .filter(|port| *port != 993)
            .unwrap_or(143)
    };
    a.security = security;
    a.port = port("IMAP port", default_port)?;
    let timeout = prompt(
        "Connection and authentication timeout in milliseconds",
        &a.timeout_ms.unwrap_or(20000).to_string(),
    )?;
    a.timeout_ms = Some(
        timeout
            .parse::<u64>()
            .ok()
            .filter(|v| (100..=120000).contains(v))
            .ok_or(Error::Invalid("Use a timeout from 100 to 120000 ms"))?,
    );
    a.login_method = match prompt(
        "IMAP method AUTO / LOGIN (implicit TLS) / AUTH=LOGIN / AUTH=PLAIN",
        a.login_method.label(),
    )?
    .to_uppercase()
    .as_str()
    {
        "AUTO" => Login::Auto,
        "LOGIN" if tls => Login::Command,
        "AUTH=LOGIN" => Login::Sasl,
        "AUTH=PLAIN" => Login::Plain,
        _ => {
            return Err(Error::Invalid(
                "Choose a supported login method. Traditional LOGIN requires implicit TLS in setup",
            ));
        }
    };
    a.user = credential(
        &a.name,
        "IMAP_USERNAME",
        Some(if same { &a.user } else { &email }),
    )?;
    a.password = Secret::new(credential(
        &a.name,
        "IMAP_PASSWORD",
        same.then_some(a.password.expose()),
    )?);
    a.smtp = submission(&a, preset, &email, same)?;
    a.host = host;
    a.email = email;
    a.allowed_from = addresses(
        "Allowed From aliases (comma-separated, - clears)",
        &a.allowed_from,
    )?;
    a.default_bcc = addresses("Default BCC (comma-separated, - clears)", &a.default_bcc)?;
    a.save_to_sent = yes("Save a Sent copy (Y/N)", a.save_to_sent)?;
    let folder = prompt(
        "Sent folder (- resets to automatic)",
        a.sent_folder.as_deref().unwrap_or(""),
    )?;
    a.sent_folder = (!folder.is_empty() && folder != "-").then_some(folder);
    Ok(a)
}
fn test(a: &Account, submission: bool, rt: &Runtime) -> Result<()> {
    let net = Network::new(true, env::var("IMAP_MCP_CA_CERT").ok().as_deref())?;
    let a = a.clone().resolved(|k| env::var(k).ok())?;
    rt.block_on(timed(Some(60000), async {
        if submission {
            smtp::submit(&net, &a, None).await
        } else {
            Imap::test(&net, &a).await
        }
    }))?;
    writeln!(
        io::stdout(),
        "{}",
        if submission {
            "SMTP authenticated without sending mail"
        } else {
            "IMAP login and folder listing succeeded"
        }
    )?;
    Ok(())
}
pub fn run(args: &[String], mut store: Store, rt: &Runtime) -> Result<()> {
    let cmd = args.first().ok_or(Error::Invalid(USAGE))?.as_str();
    let mut accounts = store.load()?;
    let mut a = match (cmd, args.len()) {
        ("list", 1) => {
            for a in accounts {
                writeln!(
                    io::stdout(),
                    "{}  {}  {}  {}  {}  SMTP {}",
                    a.name,
                    a.host,
                    a.port,
                    a.security.label(),
                    a.login_method.label(),
                    if a.smtp.is_some() {
                        "configured"
                    } else {
                        "off"
                    }
                )?;
            }
            return Ok(());
        }
        ("add", 1) => {
            let name = prompt("Account name", "")?;
            line(&name)?;
            check(
                !accounts
                    .iter()
                    .any(|a| variable(&a.name, "") == variable(&name, "")),
                "Account name or environment prefix already exists",
            )?;
            Account {
                name,
                id: crate::random::id()?.to_string(),
                save_to_sent: true,
                ..Default::default()
            }
        }
        ("edit" | "remove" | "test" | "test-smtp", 2) => {
            let name = args.get(1).ok_or(Error::Invalid(USAGE))?;
            let a = accounts
                .iter()
                .find(|a| a.name == *name)
                .ok_or(Error::Invalid("Account not found. Run list"))?;
            match cmd {
                "test" | "test-smtp" => return test(a, cmd == "test-smtp", rt),
                "remove" => {
                    check(
                        prompt("Retype account name to remove local configuration", "")? == *name,
                        "Removal cancelled",
                    )?;
                    accounts.retain(|a| a.name != *name);
                    return store.save(&accounts);
                }
                _ => a.clone(),
            }
        }
        _ => return Err(Error::Invalid(USAGE)),
    };
    a = configure(a)?;
    match prompt("Test IMAP before saving, or type save to defer", "test")?.as_str() {
        "test" => test(&a, false, rt)?,
        "save" => {}
        _ => return Err(Error::Invalid("Cancelled. No changes saved")),
    }
    if let Some(old) = accounts.iter_mut().find(|entry| entry.id == a.id) {
        *old = a;
    } else {
        accounts.push(a);
    }
    store.save(&accounts)?;
    writeln!(
        io::stdout(),
        "Account saved. Restart the service to apply changes"
    )?;
    Ok(())
}
