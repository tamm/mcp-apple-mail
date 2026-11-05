# Changelog

## 2026-11-05

- `draft_reply` / `compose reply|forward`: any failure after the window opens now closes it with `saving no` (new `discardDraft`), so Mail no longer autosaves an empty draft. Before, a refused keystroke left the window open (#62166, #62167 on 5 Nov; same 2-4 Nov).
- `runAppleScript` errors carry osascript's own stderr in full. They were `error.message.slice(0, 200)`, which is the echoed script, so the real cause was cut off.
- A second reply/forward on the same thread closes the earlier unsent window this server opened (`openDrafts`, keyed by account, mode, subject minus Re:/Fwd:). The new draft must verify first; if it fails the earlier one stays. A draft Mail already autosaved is discarded via its "Don't Save" sheet (needs Accessibility), never `delete`.
- Not done: `set content` for the reply body. AGENTS.md ("Reply Drafts") records that it wipes the signature and the quote. A refused keystroke now fails cleanly; the cure is Accessibility for the host process.
- Exported `threadKey`, `discardDraft`, `runAppleScript` for tests.

## 2026-10-23

- Added `amail mailboxes [--counts]`; `list_mailboxes` runs it when the binary exists (same Full Disk Access cause). Live after `ditto cli/target/Amail.app ~/Applications/Amail.app`; the installed app rejects `mailboxes` until then.
- `get_email` runs `amail read` when the binary exists (same Full Disk Access cause; PA report). `amail read` now prints `Read: x | Flagged: y`.
- Added `amail ids [--count]`, `meta ID...`, `bodies ID...`, `locate ID`. With them nothing in the server reads the Envelope Index or Mail's folder directly when the binary exists: `index_now` and the startup backfill (`ids`, `bodies`), `search_body` dates and status (`meta`, `ids --count`), and the message lookup behind move, archive and reply (`locate`, was a slow JXA scan).
- Live after the MCP server reconnects (`/mcp`) and the new app is installed (`ditto cli/target/Amail.app ~/Applications/Amail.app`; done 2026-10-24).
- Exported `handleGetEmail`, `handleSearchBody`, `findMessageLocation`.

## 2026-10-21

- `search_emails` now runs `cli/target/amail search` when that binary exists. Terminals no longer hold Full Disk Access to Mail's folder, so the direct `sqlite3` read failed on every query ("authorization denied"). Output is amail's line format (`... | #ID`). The sqlite path remains the fallback when no binary is built. `get_email`, `search_body` and the other tools are unchanged.
- Exported `handleSearchEmails` for tests.
- Added `amail attach ID [--name FILE] [--to DIR]`. `download_attachment` read the Envelope Index and `Attachments/` directly, so it failed the same way. The app copies the files into its 0700 run dir (names `ID_file`, no overwrite, no symlinks); the shell role then copies them to `--to` (default `<tmp>/mail-attachments`). `download_attachment` runs it when the binary exists.
- Live only after Tamm installs the new app (same signer keeps Full Disk Access): `ditto cli/target/Amail.app ~/Applications/Amail.app`. The old app rejects `attach`.

## Unreleased (2026-10-17)

- Added `cli/`: `amail`, a Rust CLI with `list`, `search` and `read`. Read-only. No send, delete or move.
- One binary, two roles. From a shell it starts `Amail.app` through LaunchServices and relays the answer. Inside the app it reads the Envelope Index and `.emlx` files in-process. macOS then credits the app, not the terminal, so the terminal needs no Full Disk Access. Checked in the system log: the denial names `au.tamm.amail`.
- The app runs only `search`, `list`, `read`, with fixed paths, a 0700 run dir it validates, and answer files made with `O_EXCL|O_NOFOLLOW`. It runs no other program.
- `cli/build.sh` builds and signs `cli/target/Amail.app`. Same signer every build, ad-hoc refused. It installs nothing; install is `ditto cli/target/Amail.app ~/Applications/Amail.app`.
- Not done: Full Disk Access for `Amail.app` (only Tamm can grant it), `attach`, `index`, `search --body`. The Node server is unchanged.
