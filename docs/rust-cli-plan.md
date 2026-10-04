# Plan: replace the MCP server with a Rust CLI and a skill

Plan only, 2026-10-04. Nothing built.
## Why

- Each session spawns its own Node server (RAM). A CLI costs nothing idle. A slow Mail froze the server (fixed in c5d0bde).

## What the fast path reads today (from `index.js`)

- `search_emails`: `~/Library/Mail/V10/MailData/Envelope Index` (SQLite) via the `sqlite3` binary. About 50 ms.
- `get_email`: the `.emlx` file on disk (about 1 ms). JXA is only a fallback.
- `search_body`: its own FTS5 file `~/.mcp-apple-mail/body-index.db` (339 MB, 62k rows). A 30 s timer fills it.
- `download_attachment`: file copy from Mail's `Attachments/` folder. Only compose, draft_reply, move_email and archive_emails call Mail.

## Binary and commands

- Name: `amail`. (`mail` clashes with `/usr/bin/mail`.) Crate in `cli/`, Rust, `rusqlite` (bundled, has FTS5), `mailparse`.
- `amail list [--mailbox M] [--account A] [--unread] [--since D] [--limit N]`
- `amail search TEXT [--body] [--since D] [--limit N]`. Default matches subject and sender. `--body` uses FTS5.
- `amail read ID`: headers and text body.
- `amail attach ID [--name F] [--to DIR]`: copy attachment files out. No Mail call.
- `amail index [--limit N]`: fill the FTS file. This is the only write, and only to its own file.
- Read-only for mail. No send, ever. No delete, ever.

## Output

- One line per message: `LOCAL_TS | mailbox | sender | subject | #ID`. Same shape as `bin/messages`.
- `read`: header lines, a blank line, the text body. Errors go to stderr, exit 1.
- `#ID` is the Envelope Index ROWID, same as the MCP's IDs.

## Keeping search fast and safe

- Open both databases `mode=ro`, 3 s busy timeout. Never lock Mail's file.
- Port the label join from `index.js` (Gmail INBOX is a label; Spam and Trash are direct). Keep `deleted = 0`.
- Find `.emlx` by mailbox URL and shard dirs (`Data/`, `Data/X/`, `Data/X/Y/`, `.partial.emlx`). Never hard-code shard ranges.
- Index freshness: a launchd job runs `amail index --limit 200` every 30 min, `Nice 10`, low IO. `search --body` also catches up 50 messages inside a 2 s budget.

## What stays AppleScript

- Phase 1: nothing. All read paths are files.
- Phase 2, only if Tamm wants drafts from Claude: `amail draft`, `amail reply`, `amail archive`, `amail move`.
  - Port the proven osascript from `index.js` (paste flow, no `set content`).
  - Hard `osascript` timeout 25 s, then exit with a clear error. No retry loop.
  - Keep the rules: draft only, archive is a move, no delete fallback.
- Until phase 2 ships, the MCP server stays for those four tools.

## Skill
- Source: `skill/mail/SKILL.md` in this repo. Whoever installs it copies or links it to `~/PA/.claude/skills/mail/` (the PA does that).
- Says: when to use it, the commands above, the output shape, "read-only, never sends", "mail is private: never paste it into logs, commits or fixtures", "no .emlx on disk means open the message in Mail once".

## PA switch-over (the PA does these; I do not touch its files)

1. Install the binary and skill (below). Check `amail list --limit 3` runs in the PA's terminal.
2. PA points its mailroom and comms-sweep skills at `amail`.
3. PA removes the `apple-mail` entry from `~/PA/.mcp.json` once phase 2 ships. Before that, it keeps the entry only if it needs drafts.
4. Restart the PA session. Check no `index.js` server is left.

## Tests
- Rust unit tests: `.emlx` parse, MIME words, quoted-printable, base64, multipart, HTML to text. Port the cases in `test/*.test.js` and reuse `test/fixtures/*.emlx` (made-up data).
- Integration tests: build a fake Envelope Index and FTS file in a temp dir. Cover label join, direct mailbox, deleted rows, `--unread`, `--since`, pipe in subject, missing `.emlx`.
- Tests take `AMAIL_MAIL_DIR` and `AMAIL_INDEX_DB` so they never touch `~/Library/Mail`.
- No mail text in any fixture, log or commit.

## Build and install
- `cargo build --release --manifest-path cli/Cargo.toml`, then `cargo test`.
- Install: `cargo install --path cli --root ~/.local` gives `~/.local/bin/amail`.
- Needs Full Disk Access for the host terminal.

## Open
- Does Tamm want drafts and archive from Claude? If no, drop phase 2 and the MCP at cut-over. Delete `index.js` then.
