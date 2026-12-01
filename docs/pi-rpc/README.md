# Vendored Pi RPC docs

Snapshot of upstream Pi documentation, copied verbatim from the globally installed
`@earendil-works/pi-coding-agent` npm package.

- Vendored from version: **1.6.1**
- Source path: `docs/` inside the installed package
  (e.g. `~/.local/lib/node_modules/@earendil-works/pi-coding-agent/docs/`)

## Files

| File                     | Covers                                                        |
|--------------------------|----------------------------------------------------------------|
| `rpc.md`                 | RPC mode: framing, lifecycle, subscribing to events            |
| `rpc-commands.md`        | Command/response catalogue (requests PiG can send)             |
| `rpc-extension-ui.md`    | `extension_ui_request` / `extension_ui_response` (permissions)  |
| `json.md`                | JSON conventions used across the protocol                      |
| `message-types.md`       | Message/entry shapes (deltas, authoritative messages, tool calls) |
| `session-format.md`      | On-disk JSONL session format (v3 entry tree)                    |

## Maintenance

These files are a point-in-time copy, **not** a live reference — they will drift from
whatever `pi` version is actually installed on a given machine or CI runner.

- When bumping the `pi` runtime dependency (Arch `PKGBUILD` version pin / Flatpak
  manifest), re-copy these files from the new package version and update the version
  marker above in the same commit.
- If behavior in the field contradicts what's documented here, trust the running
  `pi --version` and the actual wire traffic over this snapshot; file the discrepancy
  upstream and patch this snapshot once resolved.
- Do not hand-edit these files to "fix" them locally — re-vendor from upstream instead,
  so the snapshot stays a faithful copy.
