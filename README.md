# rust-mail-mcp

rust-mail-mcp gives AI assistants access to your email. It connects any MCP client to your IMAP mailboxes, so the assistant can search and read your messages. If you allow it, it can also organize mail, save drafts and send messages via SMTP. You can run it [on your own computer](#local-client) or offer it to other machines [over HTTPS](#direct-https).

To begin with, only the [read-only tools](docs/tools.md#read-only-tools) are enabled. **Keep in mind that a client can read every account you add**, including attachments. If your clients need different access, run a separate server for each of them.

## Install

You need Linux, stable Rust 1.100 or later, a C/C++ toolchain, CMake and the system's CA certificates. Then build the program from the root of this repository and install it for your user.

```sh
rustup update stable
cargo build --release --locked
install -Dm755 target/release/rust-mail-mcp "$HOME/.local/bin/rust-mail-mcp"
export PATH="$HOME/.local/bin:$PATH"
```

## Add a mailbox

Log in as the user who will run the server and add your first account. You'll be asked for a name, for example `Work`.

```sh
rust-mail-mcp add
rust-mail-mcp list
```

The setup suggests a host and a username, which you should check. Most IMAP servers use `TLS` on port `993`, and `AUTO` is a good first choice for authentication. Your password isn't shown while you type. You can leave SMTP off unless you want to send mail.

Before anything is saved, the setup tests the IMAP connection. You can repeat this test later with `rust-mail-mcp test Work`. If you turned on SMTP, `rust-mail-mcp test-smtp Work` checks that login too, without sending a message.

To change an account, run `rust-mail-mcp edit Work`. To remove it from this computer, run `rust-mail-mcp remove Work`. Restart the server afterwards. The [account settings](docs/configuration.md) explain custom ports, login methods, aliases and credentials.

## Local client

If your MCP client runs on the same computer, it can start the server for you. Choose stdio as the connection type and enter the full path that `command -v rust-mail-mcp` prints as the command. The arguments can be `["stdio"]` or empty.

When started this way, the server also reads a `.env` file from its working directory, so only start it in a directory you trust. Variables that are already set take precedence over the file.

## Direct HTTPS

To reach the server from other machines, run it over HTTPS. It takes care of encryption itself, so you don't need a proxy or a tunnel. What you do need is a hostname, a certificate and a secret token that your clients share.

The steps below use this shared token. If you'd rather sign in through the browser (OAuth), for example with Cloudflare Access, read about both methods under [authentication](docs/authentication.md).

### Set up the hostname and certificate

1. Point a DNS record such as `mail-mcp.example.org` at your public IP address.
2. Get a certificate for this name, for example from Let's Encrypt. The server needs the full certificate chain and the matching private key as PEM files, and the key must not be encrypted. Make sure the user who runs the server can read both files, and keep the key private.
3. Choose a local address and port. In this example, the router forwards the public TCP port `443` to `192.168.1.50:8443`. In your firewall, only allow connections from networks that need access.

### Create a token

Once you've added an account, create the token as the user who runs the server. You only have to do this once. The commands need OpenSSL and won't overwrite an existing token.

```sh
case "${XDG_CONFIG_HOME:-}" in
  /*) config="$XDG_CONFIG_HOME/rust-mail-mcp" ;;
  *)  config="$HOME/.config/rust-mail-mcp" ;;
esac
(
  umask 077
  set -C
  openssl rand -hex 32 > "$config/bearer"
)
```

### Start the server

Now replace the address, the hostname and the certificate paths in this example with your own. If you use Certbot, `certbot certificates` shows you the paths. Run the commands in the same shell in which you created the token.

```sh
export IMAP_MCP_HTTPS_BIND=192.168.1.50
export IMAP_MCP_HTTPS_PORT=8443
export IMAP_MCP_HTTPS_ORIGIN=https://mail-mcp.example.org
export IMAP_MCP_TLS_CERT=/etc/letsencrypt/live/mail-mcp.example.org/fullchain.pem
export IMAP_MCP_TLS_KEY=/etc/letsencrypt/live/mail-mcp.example.org/privkey.pem
export IMAP_MCP_BEARER_TOKEN_FILE="$config/bearer"
rust-mail-mcp https
```

The server now listens on `192.168.1.50:8443`. `IMAP_MCP_HTTPS_ORIGIN` is the address your clients use, without `/mcp` at the end. If they connect to port `8443` directly, set it to `https://mail-mcp.example.org:8443` and include `:8443` in the client's URL as well.

If you run the server as a service, use the same unprivileged user and write absolute paths into the service's environment. **Restart it whenever you renew the certificate or replace the token.** If only root can read the private key, give the service its own protected copy. A Certbot deploy hook can update that copy and restart the service for you.

### Connect a remote client

In the client, choose Streamable HTTP and enter `https://mail-mcp.example.org/mcp` as the URL. Save the contents of the `bearer` file in the client's secret store and have the client send it with every request as `Authorization: Bearer <token>`. Don't put the token into URLs or command arguments.

To find out whether the server can be reached, send a request without the token from the client's machine. If everything is set up correctly, the answer is `401`.

```sh
curl -sS -o /dev/null -w '%{http_code}\n' -X POST https://mail-mcp.example.org/mcp
```

Then connect the client itself. By default, `tools/list` shows only read-only tools. The server answers nothing but `POST /mcp`, so opening the address in a browser won't work.

## Tool permissions

You decide which tools a client may use by setting `IMAP_MCP_ENABLED_TOOLS`, either where the client starts the server or in the environment of the HTTPS service. Your list **replaces the default one completely**. In this example, the client can list accounts, search, read single messages and save drafts, but nothing else.

```sh
export IMAP_MCP_ENABLED_TOOLS=list_accounts,search_emails,get_email,save_draft
```

You can leave out the `imap_` prefix, and upper or lower case doesn't matter. The server won't start if the list is empty or contains an unknown name. To go back to the defaults, unset the variable.

If you want to be sure that nothing can be changed, set `IMAP_MCP_READ_ONLY=1`. The server then refuses to start when a write tool is on the list. Setting it to `0` doesn't enable any write tools by itself.

After changing permissions, restart the server and reconnect the client. The [tool reference](docs/tools.md) describes all tools, with examples and inbox notifications.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| The client sees no accounts | Run `rust-mail-mcp list` as the user who runs the server, with the same `HOME` and `XDG_CONFIG_HOME`. |
| IMAP login fails | Check the username, the app password and the [login method](docs/configuration.md#imap). |
| TLS fails | Check the hostname, the certificate chain, the permissions of the key and the port. |
| HTTPS returns `401` | Check the token. If you replaced it, restart the server. |
| HTTPS returns `403` | Check that the public hostname and port match the `Host` header and, if there is one, the `Origin` header. |

You can also read about [configuration and limits](docs/configuration.md), [security](SECURITY.md) and [development and tests](AGENTS.md).

Inspired by [imap-mcp-server](https://github.com/nikolausm/imap-mcp-server) by Michael Nikolaus. Released under the [MIT license](LICENSE).
