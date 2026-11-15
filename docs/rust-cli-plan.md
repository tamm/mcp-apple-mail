# Plan: replace the MCP server with a Rust CLI and a skill

Plan 2026-10-04. Built 2026-10-17: `search` (no `--body`), `list`, `read`. Built 2026-10-21: `attach`. Not built: `index`, FTS.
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
- Source: `skill/mail/SKILL.md` in this repo. Whoever installs it copies or links it to `~/PA/.claude/skills/mail/` (the Familiar does that).
- Says: when to use it, the commands above, the output shape, "read-only, never sends", "mail is private: never paste it into logs, commits or fixtures", "no .emlx on disk means open the message in Mail once".

## Familiar switch-over (the Familiar does these; I do not touch its files)

1. Install the binary and skill (below). Check `amail list --limit 3` runs in the Familiar's terminal.
2. The Familiar points its mailroom and comms-sweep skills at `amail`.
3. The Familiar removes the `apple-mail` entry from `~/PA/.mcp.json` once phase 2 ships. Before that, it keeps the entry only if it needs drafts.
4. Restart the Familiar session. Check no `index.js` server is left.

## Tests
- Rust unit tests: `.emlx` parse, MIME words, quoted-printable, base64, multipart, HTML to text. Port the cases in `test/*.test.js` and reuse `test/fixtures/*.emlx` (made-up data).
- Integration tests: build a fake Envelope Index and FTS file in a temp dir. Cover label join, direct mailbox, deleted rows, `--unread`, `--since`, pipe in subject, missing `.emlx`.
- Tests take `AMAIL_MAIL_DIR` and `AMAIL_INDEX_DB` so they never touch `~/Library/Mail`.
- No mail text in any fixture, log or commit.

## Build and install
- `cd cli && cargo test`, then `APPLE_MAIL_SIGN_ID=<cert hash> sh build.sh` (first build; after that it reuses the last signer). Makes `cli/target/Amail.app` and `cli/target/amail`. It installs nothing.
- Install the app: `ditto cli/target/Amail.app ~/Applications/Amail.app`. `amail` looks in `~/Applications` first, then beside itself.
- Full Disk Access goes to `Amail.app` only (System Settings > Privacy & Security > Full Disk Access, "+", switch on). The terminal gets none.
- Why: macOS checks the process LaunchServices started, not the shell's. `amail` from a shell starts `Amail.app` (`open -W -n -a`), the app does the read in-process and answers through a 0700 run dir under `~/.mcp-apple-mail/run/`. No daemon, no LaunchAgent, no socket.
- The app runs only `search`, `list`, `read`. Same signer every build or the grant is lost. Ad-hoc signing is refused.
- Put `cli/target/amail` on PATH (any copy works; it holds no grant).

## Open
- Does Tamm want drafts and archive from Claude? If no, drop phase 2 and the MCP at cut-over. Delete `index.js` then.
