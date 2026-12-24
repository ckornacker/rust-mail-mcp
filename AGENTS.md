# Contributor guide

Keep one Rust 2024 executable, the stable toolchain and the committed lockfile. Account administration stays in the terminal. Do not add a Node runtime, external mail analysis, browser administration, filesystem attachment tools or telemetry. See [SECURITY.md](SECURITY.md) for deployment assumptions.

## Where to make changes

| Area | Source |
| --- | --- |
| Startup, configuration and shutdown | `src/main.rs` loads accounts and starts one transport. `cli.rs` handles setup and connection tests. `account.rs` defines credentials and security modes. `store.rs` handles XDG paths, locking, encryption and atomic writes. |
| MCP | `src/mcp/catalog.rs` controls discovery and invocation. Keep Serde inputs, field documentation and conversions together in `read.rs`, `folders.rs`, `changes.rs` or `outbound.rs`. Schemars generates inline draft-07 schemas. Keep string argument handling in `compat.rs` and result formats in `responses.rs`. |
| Service | `src/domain.rs` validates folders, keywords and UIDs. `src/service/` resolves accounts, limits concurrency and coordinates delivery and filing. Pass typed operations and outcomes to protocol code. Keep JSON and tool names in the MCP layer. |
| Network | `src/https.rs` checks the origin and limits requests before rmcp. `src/https/auth.rs` selects static bearer, signed proxy or direct OAuth. `jwt.rs`, `keys.rs` and `oauth.rs` require the `jwt` feature. `net.rs` verifies outbound TLS and sets deadlines. `error.rs` defines safe public errors. |
| IMAP | `src/imap/` owns sessions, folders, modified UTF-7, search and writes. `search/pages.rs` handles UID windows, SORT and cursors. `search/conversation.rs` follows message links. |
| Mail | `src/imap/parts.rs` plans selective reads. `src/mail/parts.rs` decodes sections with mail-parser. `src/mail/` handles MIME and Markdown. `src/smtp.rs` drives io-smtp. |
| Tests | `src/tests.rs` and module tests cover domain logic, malformed inputs and CPU workloads. `tests/transport.rs` shares fixtures across the client and mail server tests in `tests/transport/`. |

## Rules for changes

* Keep existing tool names and enable only read-only tools by default. Don't state the number of tools in the docs. Register each tool once with its request type and strongest effect. Derive hints from that classification and enforce permissions independently. Use static instructions that mention only enabled tools. Check the [tool selection scenarios](tests/tool-selection.md) when changing guidance.
* Declare optional inputs as plain `Option` fields. `catalog.rs` publishes them without null and rejects null at any depth. Use `Bounded` and `Size` for limits, so the schema and the check cannot differ.
* Update descriptions, docs and tests with any schema change. Verify discovery and invocation, especially for flattened Serde fields. Keep `tests/catalog.json` independent of the schema generator. It covers only some of the tools.
* Never print credentials, keys, message bodies, authentication exchanges or raw server errors. Keep secrets out of `Debug`. Avoid process environment mutation. Never overwrite an unreadable store or silently reset a key. Update tests and docs with storage changes.
* Preserve standalone HTTPS with a static bearer token. Keep proxy assertions separate from OAuth access tokens. Only direct OAuth exposes discovery metadata. Never use a token or request to choose a key URL, issuer, audience or signing algorithm. Test with local signing keys and an isolated TLS fixture.
* Review HTTP headers when updating rmcp or adding `x-mcp-header` fields. Forward only Host, Origin, Accept, Content-Type, MCP-Protocol-Version, Mcp-Method, Mcp-Name and Mcp-Session-Id. Preserve duplicates for SDK validation.
* Keep traditional LOGIN distinct from AUTHENTICATE LOGIN. Explicit LOGIN on a custom TLS port issues exactly one LOGIN. Require TLS for remote operation and explicit consent for SMTP credential reuse.
* Hold the account's IMAP connection throughout operations that depend on SELECT. Check the final tagged response. Reuse sessions only on clean completion. Discard cancelled or desynchronized sessions.
* Keep writes opt-in. Require explicit, unique positive UIDs. Preserve bulk previews. Check supplied UIDVALIDITY before creating destinations and reject missing or changed generations. Validate every supplied COPYUID before fallback deletion. Never issue unrestricted EXPUNGE or replay an uncertain write.
* Use the same Message-ID and Date for SMTP and Sent. Strip BCC from SMTP DATA. Report SMTP acceptance even when filing fails. Never accept attachment paths.
* Keep summaries header-only by default and counts free of message data. Derive section numbers from BODYSTRUCTURE. Verify the response UID, section, offset and size. Never fetch the whole message to recover from a failed preview or attachment read.
* Keep cursors and state tokens private to one account and process. Never log tokens or notifications. Reserve separate connections for QRESYNC (`src/imap/sync.rs`) and IDLE (`src/imap/idle.rs`). In `src/mcp/inbox.rs` require the [same three permissions](docs/tools.md#inbox-notifications) for discovery, reads and subscriptions. Send only the URI. Test streaming and discovery on both transports. Legacy initialization must omit subscriptions.
* Check remote sizes before allocation. When updating async-imap or imap-proto, check that the IMAP transport still bounds literal sizes before the parser reserves memory. Test nested lists, multiple literals and long SEARCH and SORT responses. Avoid panics, unchecked arithmetic, unchecked indexing, unsafe code and panic catching.
* Keep expensive MIME work off async workers. In `src/cpu.rs` retain each permit until the blocking job finishes, even after cancellation. Reserve per-account capacity before waiting for a connection and hold global capacity until the response is ready.

## Verification

Use temporary homes, cleared child environments, loopback servers and synthetic accounts. Never touch real mailboxes or account files. Never log a complete failing payload.

On Linux, install stable Rust with rustfmt and Clippy, CMake, a C/C++ toolchain, OpenSSL, util-linux, jq and cargo-audit. Run from the repository root.

```sh
cargo fmt --all -- --check
cargo audit
```

Check both builds in Bash. Test builds enable additional SDK features, so rebuild the shipping executable and run the transport tests against it too.

```bash
set -euo pipefail
for mode in default jwt; do
  features=()
  if [[ "$mode" = jwt ]]; then features=(--features jwt); fi
  cargo clippy --workspace --all-targets --locked "${features[@]}" -- -D warnings
  cargo test --workspace --locked "${features[@]}"
  cargo test --release --workspace --locked "${features[@]}"
  harness=$(cargo test --release --locked "${features[@]}" --test transport --no-run --message-format=json |
    jq -er 'select(.reason == "compiler-artifact" and .target.name == "transport" and .executable != null) | .executable')
  cargo build --release --locked "${features[@]}"
  "$harness"
done
```

Review dependency feature changes with `cargo tree -e features`.

## Performance tests

Run on an idle host. Use the `features` and `harness` variables from the same iteration of the preceding check.

```bash
cargo test --release --locked "${features[@]}" workload_ -- --nocapture --test-threads=1
cargo build --release --locked "${features[@]}"
"$harness" workload_ --nocapture --test-threads=1
```

Record the CPU, Rust version, sample sizes and timing spread. The sample below used five runs per workload on an Intel Core i7-10750H with Rust 1.100.1 on x86-64 Linux.

| Synthetic workload | Median | Range |
| --- | ---: | ---: |
| Parse and filter 100,000 headers and retain the newest 50 | 126.5 ms | 125.0–129.0 ms |
| Render 100 HTML messages of 120,861 bytes each | 296.8 ms | 278.2–306.0 ms |
| 100 latest searches × 50 headers over two accounts, production binary | 86.5 ms | 84.7–88.6 ms |
| Server process peak RSS during this two-account workload | 15,548 KiB | 15,332–15,592 KiB |

The CPU tests reuse synthetic inputs and exclude I/O. The two-account test sends 50 pairs of concurrent stdio requests to two local TLS fixtures. Each reports 300,000 messages and generates the newest 50 headers. The test checks the returned UIDs and 200 commands across two logins. Timing covers IMAP setup through the final response, excluding process startup. Peak memory includes startup. These figures exclude real provider latency and large downloads.
