# Authentication

Clients on other machines have to prove that they're allowed in. They can either share a secret token or sign in through the browser (OAuth). You choose the method with `IMAP_MCP_HTTPS_AUTH` and then set only the values that belong to it.

| Method | Value | Good for |
| --- | --- | --- |
| [Shared token](#shared-token) | `bearer` (default) | Scripts and clients that can store a secret |
| [Cloudflare Access](#cloudflare-access) | `proxy-jwt` | Browser sign-in behind a Cloudflare Tunnel |
| [Your own identity server](#your-own-identity-server) | `oauth` | Browser sign-in with a service such as Keycloak |

**Whichever method you choose, everyone who gets in can use the same mail accounts and tools.**

## Shared token

Create the token once. If the file already exists, this command leaves it alone.

```sh
(umask 077; set -C; openssl rand -hex 32 > "$HOME/.config/rust-mail-mcp/bearer")
export IMAP_MCP_BEARER_TOKEN_FILE="$HOME/.config/rust-mail-mcp/bearer"
```

Then restart the server and have your client send `Authorization: Bearer <token>` with every request. The README walks you through the [complete HTTPS setup](../README.md#direct-https).

## Browser sign-in

With this method, the client opens a sign-in page in your browser. Once you've logged in, it receives a temporary pass, which the server checks on every request. Who gets in is decided by the sign-in service, not by rust-mail-mcp.

Browser sign-in needs a build with `--features jwt`.

### Cloudflare Access

This setup assumes that a Cloudflare Tunnel already forwards `/mcp` to your server. Let the server listen on `127.0.0.1` only, so that nobody can get around the tunnel from outside.

1. In the Cloudflare dashboard, go to **Zero Trust** > **Access controls** and create an **Allow** policy with the email addresses you want to let in.
2. Create a **Self-hosted and private** application for your public hostname and add the policy to it. Leave the path empty.
3. Under **Additional settings**, turn on [Managed OAuth](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/managed-oauth/). Allow localhost and loopback clients if you use programs on your own computer. For each web client, add the callback address it returns to after signing in, such as `https://claude.ai/api/mcp/auth_callback`.
4. Copy the application's **AUD tag**. Set these values with your own team name and tag, then restart the server.

   ```sh
   export IMAP_MCP_HTTPS_AUTH=proxy-jwt
   export IMAP_MCP_JWT_HEADER=Cf-Access-Jwt-Assertion
   export IMAP_MCP_JWT_ALGORITHM=RS256
   export IMAP_MCP_JWT_ISSUER=https://your-team.cloudflareaccess.com
   export IMAP_MCP_JWT_AUDIENCE=your-aud-tag
   export IMAP_MCP_JWT_JWKS_URL=https://your-team.cloudflareaccess.com/cdn-cgi/access/certs
   ```

5. Connect your client to `https://mail-mcp.example.org/mcp` and sign in.

Other proxies work as well, as long as they add a signed pass to each request. Set `IMAP_MCP_JWT_HEADER` to the header they use, which has to start with `X-` or `Cf-`. Make sure the proxy replaces this header if a client sends its own.

### Your own identity server

Set up your identity server so that it issues access tokens for the public address of this server, including `/mcp`, and with the permission (scope) `mail:mcp`. Then set these values and restart rust-mail-mcp.

```sh
export IMAP_MCP_HTTPS_AUTH=oauth
export IMAP_MCP_JWT_ALGORITHM=RS256
export IMAP_MCP_JWT_ISSUER=https://id.example.org
export IMAP_MCP_JWT_JWKS_URL=https://id.example.org/keys
export IMAP_MCP_OAUTH_SCOPE=mail:mcp
```

If there's a proxy in front of the server, it has to pass on the `Authorization` header. It also has to let everyone read `/.well-known/oauth-protected-resource` and `/.well-known/oauth-protected-resource/mcp`, because that's where clients find out how to sign in.

### Optional settings

| Variable | Purpose |
| --- | --- |
| `IMAP_MCP_JWT_SUBJECT` | Lets in only one person, identified by the `sub` value in their token. |
| `IMAP_MCP_JWT_CA_CERT` | PEM file of a private certificate authority, if the address of the signing keys uses one. |

### Token requirements

You only need these details if you run your own identity server or another proxy.

* Tokens must be signed with `RS256` or `ES256` and contain `kid`, `iss`, `aud`, `sub`, `iat` (in whole seconds) and `exp`. Because they expire, the server's clock has to be accurate.
* With `oauth`, the header `typ` has to be `at+jwt`, or the payload has to contain `typ=Bearer`. ID tokens and opaque tokens are rejected.
* With `proxy-jwt`, the header `typ` has to be `JWT` or missing, and the payload must not contain a `typ`. Cloudflare service tokens are rejected.

## Troubleshooting

| Response | Check |
| --- | --- |
| 401 | Check the shared token, or sign in again. |
| 403 | Check the public hostname, the AUD tag and the header, or the scope. |
| 503 | The server couldn't download the signing keys. Check `IMAP_MCP_JWT_JWKS_URL`. |
