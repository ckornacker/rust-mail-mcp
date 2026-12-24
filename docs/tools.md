# Mail tools

Use `tools/list` to see the tools and arguments available on this server. Both transports use the same [permissions](../README.md#tool-permissions). The examples below show only the arguments to pass to each tool.

## Read-only tools

These tools are enabled by default.

| Tool | Use it to |
| --- | --- |
| `imap_list_accounts` | Find account IDs, names, IMAP usernames and servers. |
| `imap_list_folders` | Find exact folder names, hierarchy separators and roles such as Sent and Trash. |
| `imap_folder_status` | Check a folder's counts, UID validity, flags and custom keywords. |
| `imap_get_unread_count` | Count unread mail across all or selected folders. |
| `imap_capabilities` | Check server features. Supply `quotaFolder` for quota usage where available. Storage is in KiB. |
| `imap_search_emails` | List recent arrivals, search one or more folders or count matches. |
| `imap_get_emails` | Read up to 100 messages from the same folder in one call. |
| `imap_get_email` | Read one message with optional raw headers and text attachment previews. |
| `imap_download_attachment` | Fetch one file by unique filename or Content-ID. Images return inline, other files as base64. |
| `imap_get_thread` | Follow a conversation within one folder. |
| `imap_find_thread_messages` | Find replies in another folder by matching In-Reply-To and, by default, References. |
| `imap_find_email_by_message_id` | Locate a moved message by exact Message-ID. Requires `accountId`. |
| `imap_get_changes` | Track arrivals and, where supported, flag changes and removals. |

Pass `accountName` or `accountId`. Most tools can infer a single configured account. If you supply both, they must match. Use exact folder names. Optional folder arguments default to `INBOX` unless the tool specifies otherwise. Omit unused arguments instead of passing `null`.

### List recent mail

Use `imap_search_emails` to get the ten latest arrivals in INBOX without downloading bodies or attachments or marking mail as read.

```json
{"accountName":"Work","latest":true,"limit":10,"includeSize":true}
```

`latest` works in one folder without filters or sorting. It defaults to 10 results. An ordinary search defaults to 50 and may read every matching header to sort by arrival time.

### Filter, count and page through results

To count unread matches without fetching messages, call `imap_search_emails` with `countOnly`. Omit `latest`, ordering and message details.

```json
{
  "countOnly": true,
  "seen": false,
  "sentSince": "2026-01-01",
  "header": {"name": "List-Id", "value": "project"},
  "anyOf": [{"from": "alice"}, {"to": "reviews", "flagged": true}],
  "exclude": {"subject": "digest"}
}
```

* All top-level filters must match. `anyOf` accepts 1–16 alternatives. Each alternative and the single `exclude` group can combine `from`, `to`, `subject`, `seen` and `flagged`. Groups cannot nest.
* `since` and `before` use arrival dates in the mail server's time zone. For an exact day elsewhere, search one day wider and compare `date`. `sentSince` and `sentBefore` use the sender's Date header. Start dates are inclusive and end dates exclusive.
* `largerThan` and `smallerThan` compare bytes. `answered`, `draft`, `deleted`, `seen` and `flagged` take booleans. `keywords` matches any listed keyword and `unKeywords` excludes any listed keyword.
* `text` searches headers and body. `body` searches only the body. `cc`, `bcc` and `header` search stored headers. Bcc is often absent. `uidRange` takes inclusive `start` and `end` values in one folder.
* `searchAllFolders` returns summaries or counts. Add `includeTrash`, `includeSpam` or `includeDrafts` to search those folders. Check `foldersErrored` for gaps.

For filtered pages in one folder, use `imap_search_emails` with `orderBy`.

```json
{"folder":"INBOX","seen":false,"orderBy":"uid","direction":"desc","limit":25}
```

While `hasMore` is true, pass `nextCursor` as `cursor` with the same query. UID ordering works without server support for SORT. The other keys (`arrival`, `date`, `size`, `from`, `to`, `cc` and `subject`) require SORT. `date` uses the sender's date. Pages reflect live mail. Restart the search if a cursor expires.

On servers with broken search, the service can check basic filters locally. A body search may then download text parts. Counts, paging and advanced filters fail if they cannot be evaluated reliably.

### Read selected messages

A UID is a message number within one account and folder. A recreated folder can reuse UIDs. Keep the original `uidValidity` with each selection and pass it to subsequent calls. When you supply `uidValidity`, a changed or missing value on the server returns `stale_mailbox`. Search again before acting.

For example, call `imap_get_emails` with 1–100 unique UIDs. Results follow input order. Check `missingUids` for messages that disappeared.

```json
{"folder":"INBOX","uids":[42,17],"uidValidity":34,"includeBody":true,"bodyFormat":"text","bodyMaxLength":2000}
```

Single-folder searches, batch reads and `imap_get_thread` return summaries by default. Choose details as needed.

| Option | Result |
| --- | --- |
| `includeSize: true` | Complete message size in bytes. |
| `includeAttachments: "metadata"` | Attachment names, types, Content-IDs and encoded sizes without file contents. |
| `includePreview: true` | An excerpt without link targets, from up to 8 KiB of plain text or 32 KiB of HTML (encoded size). `previewMaxLength` defaults to 200 characters and accepts 1–1,000. |
| `includeBody: true` | Text bodies instead of previews. Check `bodyError` and `contentTruncated.transfer` on each result. |

`bodyFormat` defaults to `markdown`. Both `markdown` and `auto` prefer substantial plain text and otherwise convert HTML. Choose `text` for plain text or `html` for raw HTML. Treat HTML and attachments as untrusted.

For one message, `imap_get_email` takes `includeHeaders` and `maxContentLength`. Set `includeAttachmentText` to false to skip text attachments. Bodies default to 10,000 characters, attachment previews to 100,000. Each limit can be raised to one million. Text attachments over 256 KiB encoded are skipped.

### Follow a conversation

Pass `folder`, `uid` and `uidValidity` to `imap_get_thread`. It scans Message-ID, In-Reply-To and References headers and returns chronological results with `parentUid` where available. Missing or reused identifiers can split or merge conversations. The scan allows up to 1,000 members and 32 MiB of estimated memory.

For replies in another folder, use `imap_find_thread_messages` with `sourceFolder` and `searchFolder`. Set `searchReferences` to false to match only In-Reply-To.

## Write tools

Enable each write explicitly. Confirm the account, folder, UIDs and recipients with the user before acting. **Deleting from Trash is permanent.**

| Tool | Effect |
| --- | --- |
| `imap_create_folder` | Create a folder or report that it already exists. |
| `imap_set_read` | Set the read state of one or more messages. |
| `imap_set_flag` | Set or clear the flagged state of one message. |
| `imap_set_keywords` | Add or remove one custom keyword. |
| `imap_move_email` | Move one or more UIDs. Creating the destination requires `createDestinationIfMissing: true`. |
| `imap_delete_email` | Move one UID to Trash or permanently remove it from Trash. |
| `imap_bulk_delete` | Delete an explicit list of UIDs from one folder. |
| `imap_send_email` | Send via SMTP. Use `dryRun: true` to check composition locally. |
| `imap_reply_to_email` | Reply via SMTP, preferring Reply-To. `replyAll` includes other original recipients. |
| `imap_forward_email` | Forward via SMTP, including attachments by default. |
| `imap_save_draft` | Append a new IMAP draft on every call. No SMTP connection is needed. |

Moves and deletions require explicit positive UIDs. Search criteria and ranges are rejected. Preview a selection with `imap_bulk_delete` before deleting.

```json
{"accountName":"Work","folder":"INBOX","uids":[42,17],"uidValidity":34,"dryRun":true}
```

The preview checks inputs locally. It cannot verify current UIDs or folder validity. **Omitting `dryRun` executes the deletion.** Check each result for partial failures. After a move, use the returned `uidMap` or look up the Message-ID again.

For outgoing mail, use strings or arrays for `to`, `cc` and `bcc` where supported. Attachments require `filename` and base64 `content`. Optional fields are `contentType`, `contentDisposition` and `cid`. Inline parts require a `cid`. Paths and URLs are rejected.

### Write failures

Most results are JSON text. Check `success`, `error` and `code` for failures. For batches, also check which UIDs failed.

* After an interrupted move or `invalid_copy_confirmation`, inspect both folders. The copy may already exist.
* `sender_rejected`, `recipient_rejected` and `message_rejected` indicate an SMTP refusal. For `delivery_uncertain` or a lost connection, check delivery before sending again.
* After SMTP acceptance, `savedToSent: false` means copying was disabled or failed. A failure includes `sentSaveError` and, when known, `sentFolder`. **Never resend just because the Sent copy failed.**

## Track mailbox changes

1. Call `imap_get_changes` with `{"folder":"INBOX"}`. Save `nextState`. This starts tracking from now. Search separately for existing mail.
2. Repeat with `{"folder":"INBOX","sinceState":"<previous nextState>"}`. Read `newMessages` by UID and save the new `nextState` after processing.
3. Check `changedMessages` for flag changes with CONDSTORE and `removedUids` for removals with QRESYNC. Missing arrays indicate unsupported tracking. Basic tracking requires UIDNEXT and reports new messages still present.

State tokens and search cursors work only in the same process, account and folder generation. After a restart, stale token or [limit](configuration.md#operating-limits) error, start again and compare with a fresh search. Polls may miss messages removed between checks.

### Inbox notifications

Both transports support resource subscriptions with MCP revision `2026-07-28`. Enable `imap_list_accounts`, `imap_folder_status` and `imap_get_changes` together. Clients without subscription support can poll.

1. Check `idle` with `imap_capabilities`. Find the `mailbox://inbox/<account-id>` URI with `resources/list`. `resources/read` returns inbox status.
2. Open `subscriptions/listen` with that URI in `notifications.resourceSubscriptions`. Check the acknowledged filter. Only the first recognized URI is accepted per stream.
3. On `notifications/resources/updated`, call `imap_get_changes`. The notification contains only the URI. Cancel the request to stop listening.

Each stream uses one IMAP IDLE connection, limited to one per account and eight per process. HTTPS streams use the authenticated POST response. Moves can trigger notifications and updates can be missed. Poll periodically and reconnect after gaps. The server has no event queue or webhook.
