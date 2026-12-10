# PiG — Pi GTK client

Native GNOME/GTK front end for the [Pi](https://github.com/earendil-works/pi)
coding agent.

PiG never reimplements the agent: it drives real `pi --mode rpc` child processes
and renders real Pi sessions. Sessions created in the Pi TUI appear in PiG and
are resumable, and vice versa.

- App ID: `dev.radim91.PiG`
- Status: **1.0**

![A chat in PiG](data/screenshots/01-chat.png)

## What it does

- **Projects and chats.** A project is a registered directory; its chats are Pi
  sessions. One `pi --mode rpc` child per project, chats switched on it. Chats
  started in the Pi terminal UI appear here and stay resumable in both
  directions. Chats untouched for ten days are archived, never deleted.
- **Chat.** Streaming output, reasoning blocks, collapsible tool calls with
  their output, queueing while a run is active, abort, and a separate interrupt
  for a running shell command. Fenced code is syntax-highlighted; a pasted wall
  of text is folded. A chat left while it is working keeps running on a child of
  its own and comes back with its output when you return to it.
- **Models.** Per-chat model and thinking-level switching, including turning
  reasoning off, and adding OpenAI-compatible providers from the UI with a
  connection test before anything is written.
- **Permissions.** Pi has no tool-approval system of its own, so PiG ships a Pi
  extension that enforces one. Ask / Auto / Deny from the composer, per-tool and
  per-pattern rules, decisions scoped to one call, the session or the project.
- **Finding things.** Transcript search with highlighting, sidebar filtering,
  `@` file references, slash commands, and a recent-chats list across projects.
- **Knowing what it cost.** Token usage per chat and per project, and an
  aggregate across every session on disk, with cache reads counted apart from
  fresh input.
- **Elsewhere.** Desktop notification when a run finishes unwatched, a read-only
  phone bridge reached by QR code, and a list of the files each run touched.

MCP servers are surfaced and can be enabled, disabled, reconnected and signed
in to; exposure changes remain terminal-only (see `docs/mcp-feasibility.md`).

## Requirements

- Rust 1.82+
- GTK 4.12+, libadwaita 1.7+
- `pi` on `PATH` (runtime dependency, not bundled)

PiG is measured against a specific `pi` release — **1.8.0**, see
`version::TESTED` in `crates/pi-client/src/project/version.rs`. A different one
is not refused, but it is reported in **About PiG**: nearly every behaviour PiG
relies on is observed rather than specified.

## Build and run

```bash
cargo build
cargo run -p pig
```

Everything that must pass before a commit:

```bash
scripts/check.sh            # fmt, clippy, tests, live pi, self-test
scripts/check.sh --full     # the same, with a real model round trip
```

Without a real `pi`, a display of your own, or any of your configuration:

```bash
scripts/selftest-sandbox.sh PIG_SELFTEST_FAST=1   # throwaway HOME, fake agent
scripts/flatpak-install.sh --selftest             # the same, inside the sandbox
```

Individually:

```bash
cargo test                               # unit + fixture replay
cargo test -p pi-client --test live_pi   # integration against a real `pi`
```

The `live_pi` suite spawns an actual `pi --mode rpc` child in a disposable temp
directory and skips itself when `pi` is not installed. It never touches
`~/.pi/agent/sessions/`.

### UI self-test

There are no automated widget tests in v1 (see `AGENTS.md` § Testing), so the
click-path is exercised by a driver that runs the real app and operates it as a
user would — open the first project, open its newest chat, submit a prompt, wait
for the run to settle, and print the resulting transcript:

```bash
PIG_SELFTEST=1 cargo run -p pig
PIG_SELFTEST=1 PIG_SELFTEST_PROMPT="Run the bash tool once with: echo hi" cargo run -p pig
```

It drives the real widgets rather than bypassing them: permission dialogs are
answered by emitting the response an `AdwAlertDialog` button press emits, and
the rendered transcript is read back out of the widget tree and checked against
the conversation model.

It needs a display and a reachable model. Point it at throwaway state to avoid
touching your real configuration:

```bash
XDG_CONFIG_HOME=/tmp/pig/config XDG_DATA_HOME=/tmp/pig/data \
  XDG_STATE_HOME=/tmp/pig/state PIG_SELFTEST=1 cargo run -p pig
```

### Running the Flatpak build

```bash
scripts/flatpak-install.sh            # rebuild and install into --user
scripts/flatpak-install.sh --clean    # throw the build cache away first
pig                                   # wrapper in ~/.local/bin
```

Worth doing after every change rather than only before a release: the sandbox
is a different environment — XDG directories under `~/.var/app`, a
`flatpak-spawn` hop on every `pi` child, no access to `/tmp` — and that
difference is where packaging bugs live. The first install seeds the sandbox's
configuration from the native build's; afterwards the two are separate. Chats
are shared either way, since sessions belong to Pi under `~/.pi`.

### Screenshots

`scripts/screenshots.sh` renders the AppStream screenshots from the real widget
tree, against a throwaway HOME containing one fabricated demo project — so no
real conversation ends up in a published image.

## Layout

```
crates/
  pi-client/   # GTK-free: RPC framing, commands/events, session parsing,
               # project registry, permission policy, child lifecycle
  pig/         # GTK4/libadwaita binary; depends on pi-client
extension/     # bundled Pi extension (TypeScript) enforcing tool permissions
docs/pi-rpc/   # vendored snapshot of Pi's RPC docs (see its README)
```

`pi-client` has no `glib`/GTK dependency, so protocol and session logic are
testable headlessly without a display server. Dependencies never go the other
way.

## Storage

All PiG state is user-global under XDG and never written into your repositories:

| Path | Contents |
|---|---|
| `$XDG_CONFIG_HOME/pig/config.toml` | settings and global defaults |
| `$XDG_DATA_HOME/pig/projects.toml` | project registry |
| `$XDG_STATE_HOME/pig/state.toml` | volatile UI state (geometry, last chat) |
| `$XDG_STATE_HOME/pig/pig.log` | log file |

Sessions themselves are owned by Pi under `~/.pi/agent/sessions/`; PiG only
reads them.

## Permissions

Pi does not ask before running a tool. PiG therefore ships its own Pi extension
(`extension/pig-permissions.ts`) and loads it into every child with `-e`; that
extension is the enforcement point, not the GTK app. It reads an effective policy
from `$XDG_STATE_HOME/pig/policies/<project-id>.json` (path passed as
`PIG_POLICY_FILE`) and raises a dialog only for calls the policy does not already
resolve. Read-only tools (`read`, `grep`, `find`, `ls`) are not asked about.

If the extension cannot be found, PiG logs an error and runs **without** a
permission gate — every tool call executes unapproved. Packaging installs it to
`/usr/share/pig/`; `PIG_EXTENSION_PATH` overrides the location.

## Releasing

See `docs/releasing.md`.

## Contributing

`AGENTS.md` is the authoritative design document: architecture, Pi integration
rules, storage layout, error handling and testing strategy. Read it before
making changes.
