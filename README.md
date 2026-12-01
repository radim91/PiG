# PiG — Pi GTK client

Native GNOME/GTK front end for the [Pi](https://github.com/earendil-works/pi)
coding agent.

PiG never reimplements the agent: it drives real `pi --mode rpc` child processes
and renders real Pi sessions. Sessions created in the Pi TUI appear in PiG and
are resumable, and vice versa.

- App ID: `dev.radim91.PiG`
- Status: **early development**. Working today: projects, chat list, opening a
  chat, streaming responses, tool calls with output, abort, queueing while a run
  is active, adding and removing projects, renaming, forking, duplicating and
  archiving chats, compacting context, exporting a chat to HTML,
  reconnecting after a child dies,
  tool-permission approval, per-project model / reasoning-effort
  switching, token-usage statistics, attachments (file picker, drag-and-drop,
  clipboard paste), and MCP server surfacing. See `docs/mcp-feasibility.md` for
  why MCP is read-mostly: enabling, disabling and exposure are reachable only
  from Pi's own terminal UI.

## Requirements

- Rust 1.82+
- GTK 4.12+, libadwaita 1.7+
- `pi` on `PATH` (runtime dependency, not bundled)

## Build and run

```bash
cargo build
cargo run -p pig
```

Tests:

```bash
cargo test                       # unit + fixture replay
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

## Contributing

`AGENTS.md` is the authoritative design document: architecture, Pi integration
rules, storage layout, error handling and testing strategy. Read it before
making changes.
