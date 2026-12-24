# Security

## Who can read mail

Give the server its own user without special privileges. Everything it starts from has to be trustworthy: the program that launches it, its environment and working directory, the certificate authorities and the directories above its files. Accounts and mail servers can only be changed on the command line of that machine, never by a client.

A local client controls the server process it starts. Over HTTPS, everyone who gets in can use the same tools on every account, because there are no permissions per account. If you need to keep accounts apart, use separate users, configuration directories and services.

Even read-only access is sensitive. It can reveal usernames, contacts, attachments and password reset links, so [limit the tools](README.md#tool-permissions) to what a client needs. The server checks these permissions on every call. The hints it gives to clients help them choose the right tool, but they can't prove that a person approved an action.

**Treat every message as untrusted.** An email can contain instructions that try to trick an assistant into sending data or changing your mailbox. Approve such actions separately and look at the real recipients, especially Reply-To, aliases and default BCC. A dry run doesn't count as approval.

The server only accepts the contents of attachments, never file paths, and it doesn't load anything from the internet when it converts HTML. You still shouldn't trust filenames, file types, previews, links or the way messages are grouped into conversations. Never run an attachment, and never insert returned HTML directly into a page you trust.

## Credentials and backups

Keep the [account directory](docs/configuration.md#account-files-and-environment-variables) on a local disk whose filesystem handles Unix ownership, locking and atomic renames reliably. The directory and its files have to belong to the user who runs the server. Symbolic links in these places are rejected, and so are account files with more than one hard link.

`accounts.enc` is encrypted with AES-256-GCM. **Anyone who has both `accounts.enc` and `accounts.key` can read your credentials.** Use a separate app password for each service where you can. Encrypt your backups and limit who can open them. The server can't tell if someone restores an older pair of files.

* Back up both files together, and not while you're editing accounts. To restore them, stop the server, set the current files aside and put a matching pair in place with private permissions.
* When accounts change, the encrypted file is replaced in one step. If the very first setup is interrupted, a key can be left behind on its own, and the server refuses to overwrite it. If you never finished that setup, move the whole unused directory away and start again.

While running, the server keeps accounts encrypted in memory between uses and clears temporary copies of secrets where it can. On Linux, it also turns off memory dumps of the process. Some traces can remain: environment variables stay readable as long as the process runs, and libraries, swap space or a privileged debugger may hold secrets in plain text. If the machine or the process itself is compromised, these measures don't help.

Keep passwords, tokens, private keys, connection logs and mail out of log files, command arguments and your shell history. A private token file is safer than an environment variable.

## Network access

[Direct HTTPS](README.md#direct-https) uses TLS 1.2 or 1.3. Use a firewall to limit who can connect. Every `POST /mcp` request has to authenticate. The server checks the public hostname and, if present, the origin of a request. It removes credentials and cookies before processing it further and marks its responses as `no-store`. By default, it compares fixed-length hashes of the shared token in constant time.

A proxy that decrypts the traffic can read tokens, requests and mail. Have it check the certificate on the way to this server too, and limit who can reach the server's port. Programs on the same machine can get around the proxy's rules and reuse stolen credentials.

### Browser sign-in

There are [two ways to sign in through the browser](docs/authentication.md#browser-sign-in), and neither falls back to the shared token. The sign-in service decides who gets in. If that should be only one person, also restrict it to their user ID. Your mail passwords have nothing to do with this sign-in.

If a proxy handles the sign-in, it must replace the header with the signed pass whenever a client sends its own. It should also use an issuer and audience that are reserved for this server. If you use your own identity server, two addresses are public so that clients can find the sign-in page, and every token needs the permission you configured.

For each request, the server checks the signature type, the issuer and the audience against your settings. It downloads the signing keys only from the HTTPS address you entered, without sending credentials, following redirects or looking for a proxy. It trusts your system's certificate authorities and, if you set one, the additional authority for this address. A download may take up to five seconds and contain up to 64 KiB and 64 keys.

Keys in use are refreshed after five minutes and expire after ten, so a key you remove can keep working for that long. When you replace a key, give the new one a new ID. An unknown ID makes the server look for new keys early, normally at most every 10 seconds.

If you remove a person from the sign-in service, a token they already have stays valid until it expires, and open streams continue until they disconnect. Keep the lifetime of tokens short and protect them from being reused. Restarting the server clears the keys and closes all streams.

### Mail connections

When it connects to a mail server, the server checks the certificate against the hostname you configured. It trusts your system's certificate authorities and any you add. This also applies if you redirect IMAP to a private address. SMTP is always encrypted. [Unencrypted IMAP](docs/configuration.md#imap) is only available to local clients over stdio, and there an attacker could read your credentials or prevent an optional upgrade to encryption.

The server only connects to the mail servers you configured and, with browser sign-in, to the address of the signing keys. It looks up their names the normal way.

## Protecting mailbox contents

* Always pass on the original `uidValidity` together with message numbers (UIDs). Without it, a number could refer to a different message if the folder was deleted and created again. If you supply it, it has to match before the server changes anything or creates a folder. Other mail programs can still change the mailbox in the meantime.
* Reading a message doesn't mark it as read. If an operation is cancelled, its connection is closed. A change that was interrupted may still have happened, so [check the result](docs/tools.md#write-failures) before you try again.
* Messages are only moved or deleted by explicit number, and only if the mail server supports MOVE or UIDPLUS. If a move has to be done as copy and delete, the server checks the deletion flags and removes only the messages you asked for. If the mail server lists which messages it copied, every one of them has to appear exactly once before anything is deleted. Some mail servers don't send this list, and then their confirmation has to be enough.
* If a mail server refuses a recipient, nothing is sent. If the connection breaks right at the end, the message may have been accepted even though no confirmation arrived. BCC addresses are removed before sending, but the copies in Sent and Drafts may contain them.
* [Inbox notifications](docs/tools.md#inbox-notifications) reveal the account ID and when something changed. You can turn them off by removing any one of the three tools they need. Keep the markers for paging and change tracking private. A client that is allowed in can reuse them until the server restarts, but they don't give it any additional access.

## Availability and maintenance

The [limits](docs/configuration.md#operating-limits) apply to single operations. Many requests at once, large messages, encrypted connections and slow clients can still add up and use more memory, and work that has already started may continue after it was cancelled. Set a memory limit for the process and keep an eye on restarts. The code contains no unsafe Rust and is checked for common causes of crashes, but dependencies, native code or a lack of memory can still bring the process down.

Run `cargo audit` regularly and look at maintenance warnings as well as vulnerabilities. Two such warnings are currently known: `chrono` (RUSTSEC-2026-0543), which this project also uses directly for timestamps, and `pin-utils` (RUSTSEC-2026-0441). Both come in through `async-imap`. The automatic checks don't hide any warnings.

## Reporting a problem

If your credentials may have leaked, first limit access to the server. Then revoke the token and the affected mail passwords, look for changes in your mailbox and restart with new credentials.

Please report security problems privately to the maintainer of this repository. Include the version, your operating system, how the client connects and a small example with made-up data. Leave out real mail, credentials, account files and recorded connections.
