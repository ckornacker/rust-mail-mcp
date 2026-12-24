# Configuration

You manage your accounts in a terminal, with `rust-mail-mcp add` for a new one and `rust-mail-mcp edit "Work Mail"` for an existing one. Each question shows the current or suggested value in brackets. Press Enter to accept it or to keep an existing password. If you switch to a different host, you'll be asked to confirm the credentials for it. Restart any running servers when you're done.

## IMAP

Enter the address you send from and check the server details that the setup suggests. You're free to use any host, port and username. Some providers want you to create an app password or to turn on IMAP in their settings first. Accounts that only allow OAuth need a compatible bridge.

| Setting | When to use it |
| --- | --- |
| `TLS` | The connection is encrypted from the start, usually on port 993. |
| `STARTTLS` | The connection has to switch to TLS before the login, usually on port 143. |
| `AUTO` | Picks one login method, preferring SASL PLAIN, then SASL LOGIN, then the IMAP LOGIN command. It doesn't try the others if that one fails. |
| `LOGIN` | Always uses the IMAP LOGIN command over TLS, even if the server offers SASL. |
| `AUTH=LOGIN` or `AUTH=PLAIN` | Always uses this SASL method. |

Some servers insist on the traditional LOGIN command and use a port of their own. In that case, choose `TLS`, enter the port, select `LOGIN` and type the username exactly as the server expects it. Connecting and logging in may take 20,000 ms by default. You can set any value from 100 to 120,000 ms.

Unencrypted IMAP is only possible when a local client starts the server over stdio. Because `PLAIN` and `OPPORTUNISTIC` can expose your password and your mail, you have to type `ALLOW PLAINTEXT` to choose them. Over HTTPS and in the command-line tests, `PLAIN` is refused, and `OPPORTUNISTIC` only works if the connection really gets encrypted. If a TLS handshake fails, the connection always ends there. To test the account later, type `save` at the last question.

### Private mail servers

If your mail server uses a certificate from a private certificate authority, set `IMAP_MCP_CA_CERT` to the authority's PEM file. Do this both in your terminal and for the service. It's then trusted for IMAP and SMTP, in addition to the authorities your system already knows.

If the mail server runs on the same machine, keep the hostname from its certificate in the account and only redirect the connection. This example connects `Work Mail` to the local IMAP server.

```sh
export IMAP_MCP_ACCOUNT_WORK_MAIL_IMAP_CONNECT_ADDR=127.0.0.1:993
```

Only the address of the IMAP connection changes. The certificate is still checked against the hostname in the account. Enter a numeric address with a port, such as `[::1]:993`, and use `TLS` or `STARTTLS`. If this address can't be reached, the server doesn't fall back to the public one. Set the same variable when you test the account in the terminal.

### Hide folders

You can keep folders out of the folder list, unread totals, searches across all folders and lookups by message ID. Enter their exact names, separated by commas.

```sh
export IMAP_MCP_ACCOUNT_WORK_MAIL_HIDDEN_FOLDERS="Newsletters,Old Projects"
```

Clients can still open a hidden folder if they know its name.

## SMTP and sender settings

To send, reply or forward, you need an SMTP host and port. You can enter a separate username and password for it, or explicitly allow the server to use your IMAP credentials there too. Drafts are saved through IMAP, so they don't need SMTP.

* Port 465 is encrypted from the start, while ports 587 and 25 require STARTTLS. On any other port, you can choose. The login uses PLAIN or LOGIN inside the encrypted connection. When it connects, the server also tells the mail server its local IP address (EHLO).
* You can send from your primary address, from your IMAP username if it's an email address, and from any alias you've set up.
* Enter aliases and default BCC recipients as plain addresses, separated by commas. To clear a list, type `-`. Default BCC recipients are added to drafts as well.
* If your provider already saves the messages you send, turn off the Sent copy. Otherwise, name a folder, or type `-` to have it detected. The server first looks for a folder that is marked as Sent, then for common names such as `Sent` and `Gesendet`.

## Account files and environment variables

Your accounts are stored in `$XDG_CONFIG_HOME/rust-mail-mcp/`. If that variable is unset, empty or a relative path, the directory is `$HOME/.config/rust-mail-mcp/`. Its permissions should be `0700`, and those of `accounts.enc` and `accounts.key` should be `0600`. [Always back up both files together](../SECURITY.md#credentials-and-backups).

Several servers can read the accounts at the same time, but only the command line can change them. It locks the directory until its command is finished. If you're told that the directory is locked, wait for the other command and try again.

If you don't want to store a username or password, type `:env` when you're asked for it. The value then comes from an environment variable, and the setup tells you its name. For an account called `Work Mail`, these are the variables.

```text
IMAP_MCP_ACCOUNT_WORK_MAIL_IMAP_USERNAME
IMAP_MCP_ACCOUNT_WORK_MAIL_IMAP_PASSWORD
IMAP_MCP_ACCOUNT_WORK_MAIL_SMTP_USERNAME
IMAP_MCP_ACCOUNT_WORK_MAIL_SMTP_PASSWORD
```

Set them before you test the account or start the server, because the login fails if a value is missing. You can also use them to override a saved value while the server runs. They can't create an account or turn on SMTP, though. A `.env` file is only read when the server runs over stdio.

The variable names use the account name in capital letters, with an underscore for every character other than `A–Z` and `0–9`. Two accounts can't share the same variable names. Use the same account name for the service and for tests in the terminal.

## HTTPS settings

The README has a [working example](../README.md#direct-https) and explains the [tool permissions](../README.md#tool-permissions). These are all the settings.

| Variable | Value |
| --- | --- |
| `IMAP_MCP_HTTPS_BIND` | Local IP address to listen on. Defaults to `127.0.0.1`. |
| `IMAP_MCP_HTTPS_ORIGIN` | Public HTTPS address without a path. Defaults to `https://127.0.0.1:8443`. |
| `IMAP_MCP_HTTPS_PORT` | Local port, 1–65535. Defaults to the port in the public address, or 443 if there is none. |
| `IMAP_MCP_TLS_CERT` | PEM file with the server certificate, followed by its chain. |
| `IMAP_MCP_TLS_KEY` | PEM file with the matching private key, unencrypted. |
| `IMAP_MCP_HTTPS_AUTH` | [Authentication method](authentication.md): `bearer` (default), `proxy-jwt` or `oauth`. |
| `IMAP_MCP_BEARER_TOKEN_FILE` | Recommended for `bearer`. Path to a regular file that only you can read, mode `0600`. |
| `IMAP_MCP_BEARER_TOKEN` | The token itself, as an alternative to the file. With `bearer`, set exactly one of the two. |

A shared token should have at least 32 random bytes, for example 64 hex digits. The server accepts 32–512 token characters plus optional padding. It also compares the `Host` header of each request with your public hostname and port. If a request has an `Origin` header, it has to match the public address.

### Optional reverse proxy

If a proxy runs on the same machine, let the server listen on `127.0.0.1`, port `8443`. The public address, certificate, key and authentication settings stay the same. The proxy forwards `/mcp` to the local port over HTTPS and should check the server's certificate against its hostname.

The proxy has to pass on the public `Host`, any `Origin`, `Authorization`, `Accept`, `Content-Type` and the MCP headers. It must allow streaming responses and must not repeat POST requests on its own. Keep secrets and message contents out of its logs. A proxy that decrypts the traffic can read your mail and credentials, so choose one you trust.

If you use a Cloudflare Tunnel with Access, you can [sign in through the browser](authentication.md#cloudflare-access). If you'd rather keep the shared token, allow only a dedicated service token for the hostname, and have `cloudflared` check both the Access token and the server's certificate. Clients then send `CF-Access-Client-Id` and `CF-Access-Client-Secret` in addition to the shared token. Test that each of the two layers turns away requests without credentials.

## Operating limits

| Resource | Limit |
| --- | --- |
| Tool calls | 8 at a time, 3 per account, 120 seconds each |
| HTTPS | 32 connections, 4 MiB per request |
| Reading | 32 MiB per message or batch |
| Search results | 1,000 messages |
| Changes | 5,000 messages per call |

If you run into a limit, split the request into smaller ones or narrow the search. If a tool answers `busy`, wait a moment and try again.

HTTPS connections close after about three minutes, so clients that listen for inbox notifications have to reconnect. If a change was interrupted, [check what happened](tools.md#write-failures) before you repeat it.
