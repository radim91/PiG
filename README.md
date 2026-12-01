# PiG — Pi GTK client

Native GNOME/GTK front end for the [Pi](https://github.com/earendil-works/pi)
coding agent.

PiG never reimplements the agent: it drives real `pi --mode rpc` child processes
and renders real Pi sessions. Sessions created in the Pi TUI appear in PiG and
are resumable, and vice versa.

- App ID: `dev.radim91.PiG`
- Status: **early development** — the `pi-client` protocol/session layer is
  implemented and tested; the GTK chat UI is still being built out.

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

## Layout

```
crates/
  pi-client/   # GTK-free: RPC framing, commands/events, session parsing,
               # project registry, permission policy, child lifecycle
  pig/         # GTK4/libadwaita binary; depends on pi-client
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

## Contributing

`AGENTS.md` is the authoritative design document: architecture, Pi integration
rules, storage layout, error handling and testing strategy. Read it before
making changes.
