# mcp-apple-mail

Apple Mail MCP server. Reads from Mail.app's Envelope Index SQLite database for fast searches, falls back to JXA for write operations (compose, move).

## MCP Server Restart

After editing `index.js`, the MCP server must be restarted to pick up changes. **Ask the user to restart you** before attempting to test. The server caches code at startup — calling the MCP tools will hit stale code until restart.

## Testing

Use the actual MCP tools (`mcp__apple-mail__*`) to test, not ad-hoc shell scripts or piped JSON-RPC.

## Architecture

- `search_emails` — SQLite direct read of `~/Library/Mail/V10/MailData/Envelope Index` (~50ms)
- `get_email` — .emlx file read (~1ms), JXA fallback
- `download_attachment` — copies from Mail.app's on-disk attachment files (pure filesystem, no JXA)
- `compose`, `move_email` — AppleScript (write operations)

SQLite ROWID matches JXA's `message.id()`, so IDs are interchangeable between fast and slow paths.

## Draft-Only — By Design

This server must NEVER send email. No `send_email` tool, no `send newMsg` AppleScript, no `send` JXA calls, no helper that triggers Mail.app's send action. `compose` opens a draft window for human review; that's the only write path to outbound mail.

Tamm decided 2026-05-12 that automated email sending is unwanted regardless of recipient. The previous restricted-allowlist `send_email` was removed entirely — config, tool registration, handler, AppleScript, tests, spec — so the capability cannot be restored by toggling a flag or restoring a config file. If you find yourself implementing anything that triggers send, stop and ask Tamm.

## Envelope Index Schema

Gmail stores all messages in the All Mail mailbox (`messages.mailbox`). Virtual folders like INBOX are mapped via the `labels` table (`labels.message_id` -> `labels.mailbox_id`). Non-Gmail accounts store messages directly in their mailboxes.

Key tables: `messages`, `subjects`, `addresses`, `mailboxes`, `labels`, `attachments`.

## No Delete — By Design

This server must NEVER delete emails. No delete tool, no `mail.delete()` JXA calls, no AppleScript `delete` commands, no fallback-to-delete logic. If an operation can't find the right mailbox, it must fail with an error — never silently delete.

This is a hard rule because a previous bug used `mail.delete(msg)` as a "fallback" in archive, which sent months of Gmail messages to Trash instead of All Mail. Emails are not ours to destroy.

Archive = move to archive mailbox. If the archive mailbox can't be found, throw an error.

## Gmail Nested Mailboxes

Gmail stores mailboxes under `[Gmail]/` in Apple Mail's JXA hierarchy (e.g. `[Gmail]/All Mail`, `[Gmail]/Trash`). Top-level `acct.mailboxes.whose({name: "All Mail"})` will NOT find them — you must traverse: `acct.mailboxes.whose({name: "[Gmail]"})[0].mailboxes.whose({name: "All Mail"})`. The `jxaMailboxExpr()` and `asMailboxExpr()` helpers handle this using `mailboxPath` arrays from `findMessageLocation()`.

## Attachment Storage

Attachments are stored on disk at `{mboxDir}/{shard}/Attachments/{messageROWID}/{attachment_id}/{filename}`. The `attachment_id` in the SQLite `attachments` table maps directly to the subdirectory name. `get_email` lists attachments from SQLite; `download_attachment` copies files from disk to a destination directory.

## Reply Drafts — How They Work (verified 2026-08-28 with screenshots + saved .emlx)

`draft_reply` / `compose mode=reply|forward`: AppleScript `reply msg with opening window` gives recipients, subject, account, signature, native cite-bar quote and In-Reply-To/References. The body is then **pasted**, not set:

- Any scripted mutation of a reply window's `content` (`set content`, paragraph insert, `make new attachment`) wipes the signature and Mail's quote, and attachments land at the top. Don't. Rebuilding the quote from the .emlx HTML was tried and rejected — RTF loses the cite bar and the signature.
- Flow: open window → `delay 1.5` (paste before the body loads is silently dropped) → RTF body on clipboard, ⌘V → file URLs on clipboard (JXA `NSPasteboard.writeObjects`), ⌘V → ⌘A ⌘C, `pbpaste` = verification → ⌘↑ → previous app re-activated, text clipboard restored.
- Needs Accessibility permission for the host process. Window is frontmost ≈1s.
- `content`/`attachments` readback on a reply window never reflect the GUI. AX tree walks work but take ~17s on a window with images; the clipboard readback takes 0.5s.
- Mail autosaves open compose windows to Drafts; "stranded drafts" are Mail's autosave, not a server bug. So `handleCompose` closes the window with `saving no` (`discardDraft`) on any failure, and when a second reply/forward on the same thread succeeds it discards the earlier window it opened (`openDrafts`, in-memory, this server's own windows only). This is the one exception to "No Delete": an unsent draft we opened ourselves, discarded through Mail's close/"Don't Save", never `delete`.
- Screenshots: `screencapture -x -o -l $(osascript -e 'tell application "Mail" to get id of first window whose name starts with "Re: "') out.png` — needs Screen Recording permission for the host process (grant, then restart the terminal).

Shard dirs: `Data/`, `Data/X/`, `Data/X/Y/` with Y up to at least 7, and `.partial.emlx` when attachments aren't fully downloaded. `shardDirs()` enumerates; never hard-code ranges (that was the "get_email not found on Sent Mail" bug).

## FTS index (`index_now`, `search_body`)

Separate SQLite file `~/.mcp-apple-mail/body-index.db`. The Envelope Index and the FTS db can't be joined in one query — diff the id sets in JS. Inserts go through a SQL file in batches of 200 (bodies are too big for argv; NUL bytes in subjects must be stripped or sqlite3 truncates the file). `-cmd ".timeout 5000"` because the live server's backfill holds the db.

## Windows and test targets

Reply/forward windows come to the front for the paste — that's fine — but `handleCompose` parks them over the caller's frontmost window so they never cover the rest of the desk. Test only against a no-reply newsletter (e.g. rowid 72735), never a live thread.

**Every probe closes its own window with Don't Save** — never leave one for Tamm to dismiss: `osascript test/close-test-drafts.applescript` (closes windows whose name starts with "Re: The August", clicking "Don't Save" on any sheet). `close … saving no` alone is enough before Mail's ~30s autosave; after that a "Don't Save" sheet appears and must be clicked. Never `save outgoing message` for verification unless you bin the draft afterwards — that's what stranded drafts in Gmail Drafts on 2026-08-28.
