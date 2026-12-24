#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::unreachable
    )
)]
mod account;
mod cli;
mod cpu;
mod domain;
mod error;
mod https;
mod imap;
mod mail;
mod mcp;
mod net;
mod random;
mod service;
mod smtp;
mod store;
#[cfg(test)]
mod tests;
use error::{Error, Result};
use net::Network;
use rmcp::ServiceExt;
use std::env;
use store::{Lock, Store};

fn main() -> std::process::ExitCode {
    // Third-party panic payloads can include raw protocol input. Leave
    // unwinding intact while keeping sensitive diagnostics out of stderr.
    std::panic::set_hook(Box::new(|_| {
        let _ = std::io::Write::write_all(&mut std::io::stderr(), b"Internal task failure\n");
    }));
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{e}\n"));
            std::process::ExitCode::FAILURE
        }
    }
}
async fn shutdown() {
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    } else {
        let _ = tokio::signal::ctrl_c().await;
    }
}
fn run() -> Result<()> {
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
        .map_err(|_| Error::Invalid("Cannot disable process dumps"))?;
    let args = env::args_os()
        .skip(1)
        .map(|s| {
            s.into_string()
                .map_err(|_| Error::Invalid("Invalid CLI argument"))
        })
        .collect::<Result<Vec<_>>>()?;
    let command = args.first().map_or("stdio", String::as_str);
    if matches!(command, "help" | "--help" | "-h") {
        return cli::help();
    }
    let mut local = std::collections::BTreeMap::new();
    if command == "stdio" && std::path::Path::new(".env").try_exists()? {
        for pair in dotenvy::from_path_iter(".env").map_err(|_| Error::File)? {
            let (k, v) = pair.map_err(|_| Error::Invalid("Invalid local .env file"))?;
            local.insert(k, zeroize::Zeroizing::new(v));
        }
    }
    for (key, value) in env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"IMAP_MCP_") && value.to_str().is_none() {
            return Err(Error::Invalid("IMAP_MCP settings must be valid UTF-8"));
        }
    }
    let get = |key: &str| {
        env::var(key)
            .ok()
            .or_else(|| local.get(key).map(|v| v.to_string()))
    };
    let serving = matches!(command, "stdio" | "https");
    let store = Store::for_user(if serving {
        Lock::Shared
    } else {
        Lock::Exclusive
    })?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .max_blocking_threads(12)
        .build()?;
    if !serving {
        return cli::run(&args, store, &rt);
    }
    error::check(args.len() <= 1, "Unexpected command arguments")?;
    let accounts = store
        .load()?
        .into_iter()
        .map(|a| a.resolved(get))
        .collect::<Result<Vec<_>>>()?;
    drop(store);
    let net = Network::new(command == "https", get("IMAP_MCP_CA_CERT").as_deref())?;
    let readonly = match get("IMAP_MCP_READ_ONLY")
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("1" | "true" | "yes" | "on") => true,
        Some("0" | "false" | "no" | "off") | None => false,
        _ => return Err(Error::Invalid("Invalid IMAP_MCP_READ_ONLY switch")),
    };
    let server = mcp::Server::new(
        accounts,
        net,
        get("IMAP_MCP_ENABLED_TOOLS").as_deref(),
        readonly,
    )?;
    drop(local);
    let result = rt.block_on(async {
        if command == "https" {
            return https::serve(server).await;
        }
        let stop = shutdown();
        tokio::pin!(stop);
        let running = tokio::select! {
            _ = &mut stop => return Ok(()),
            result = server.serve(rmcp::transport::stdio_pipes()) => {
                result.map_err(|_| Error::Invalid("MCP initialization failed"))?
            }
        };
        let cancellation = running.cancellation_token();
        tokio::select! {
            _ = &mut stop => cancellation.cancel(),
            _ = running.waiting() => {}
        }
        Ok(())
    });
    // Tokio stdin can be blocked indefinitely even after SIGTERM.
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}
