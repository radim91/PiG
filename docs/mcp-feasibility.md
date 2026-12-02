# MCP over RPC: what is actually reachable

Probe against **pi 1.6.1**, run before committing to the v1 "MCP servers"
feature. Everything below was measured against a real `pi --mode rpc` child with
a real MCP server connected, not inferred from the docs.

## Summary

AGENTS.md lists MCP as v1: *"configured through Pi settings and surfaced in the
PiG UI"*. The second half is only **partially** achievable over RPC, and not in
the form the sentence implies.

| Capability | Over RPC? | How |
|---|---|---|
| List servers + state | Yes, as **free text** | `prompt` `/mcp` → `notify` |
| Per-server tool counts | Only inside that text | — |
| Structured per-server data | **No** | — |
| Enumerate MCP *tools* | Yes, **structured** | `getAllTools()` in an extension |
| Reconnect / login / logout | Yes | `prompt` `/mcp reconnect\|login\|logout <server>` |
| Enable / disable a server | **Yes**, via config | `enabled` flag in `mcp.json` + restart |
| Change exposure | **No** | TUI-only |
| Read config directly | Yes | `~/.pi/agent/mcp.json`, `.pi/mcp.json` |

## Measurements

### `/mcp` works over RPC, but returns prose

`/mcp` appears in `get_commands`, and prompting it returns
`disposition: "handled"`. Its output arrives as a **fire-and-forget
`extension_ui_request` with `method: "notify"`**, carrying one human-readable
string:

```json
{"type":"extension_ui_request","id":"…","method":"notify",
 "message":"gimp: disabled (codemode)\nchrome-devtools: disabled (codemode)\neverything: connected, 17 tools (codemode)",
 "notifyType":"info"}
```

That is the entire machine-readable surface: server name, state, tool count and
exposure, flattened into one line each. There is no structured equivalent — no
`get_mcp_servers` command exists.

Parsing it would mean regexing prose that upstream is free to reword. Compare
the shell form, which is strictly richer (adds the command line, the tool names,
and `offers resources`) but is a *separate process*, not the session's state:

```
everything: connected, 17 tools (codemode, global)
  npx -y @modelcontextprotocol/server-everything
  tools: echo, get-annotated-message, …
  offers resources
```

### Subcommands are limited to the documented four

```
/mcp reconnect gimp  → "No enabled MCP server to reconnect."
/mcp enable gimp     → "Usage: /mcp, /mcp login [server], /mcp logout [server], /mcp reconnect [server]"
/mcp status          → same usage string
```

So `enable` / `disable` / exposure changes are not reachable as `/mcp` **verbs**.
Only `login`, `logout` and `reconnect` are.

### …but enable/disable works through the config file

Correcting an earlier conclusion in this document: "no verb" was measured
correctly, but "cannot be offered" did not follow. Pi reads an `enabled` flag
per server from `mcp.json`, which is the mechanism other MCP managers (and the
author's own PI-Desktop plugin) use. Re-probed against pi 1.6.1 with a
throwaway `HOME`, spawning a fresh child for each state:

```
no flag         -> "everything: connected, 17 tools (codemode)"
enabled=false   -> "everything: disabled (codemode)"
enabled=true    -> "everything: connected, 17 tools (codemode)"
```

The flag is read at **startup**, so a change only takes effect on a new child.
PiG therefore restarts the project after writing it, and says so in the dialog
rather than letting the switch look instantaneous.

Two implementation constraints follow:

- The edit must be surgical. PiG's `McpConfig` types only the fields it
  displays, so serializing it back would silently drop `env`, `headers`,
  `timeout` and anything else present. `set_enabled` edits the raw
  `serde_json::Value` and writes atomically (temp file + rename).
- The write targets the file the server was actually defined in — a project
  entry must not be disabled by editing the user's global config, nor the
  reverse.

### MCP *tools* are fully structured

This is the one rich path. With a server connected, an extension sees its tools
through `pi.getAllTools()`:

```
total=33 mcp=17
mcp__everything__echo  exposure=deferred
  annotations={"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}
  sourceInfo={"path":"builtin:mcp","source":"builtin","scope":"temporary","origin":"top-level"}
```

Server identity is recoverable from the `mcp__<server>__<tool>` naming rule.

**Notable:** unlike pi's built-ins, which declare no annotations at all (see
AGENTS.md § Permissions), **MCP tools do carry real annotations** — here
`readOnlyHint: true` on a genuinely read-only tool. This vindicates keeping the
annotation branch in `needs_approval`: it is dead code for built-ins but live
and meaningful for MCP tools, which is exactly the case where PiG cannot know
the tool by name.

### Project config needs trust

A project-level `.pi/mcp.json` is ignored until the project is trusted:

```
/tmp/mcpprobe/.pi/mcp.json is ignored because the project is not trusted.
Start pi in the project to trust it.
```

PiG spawns children non-interactively, so a project whose MCP servers live in
`.pi/mcp.json` will silently have none of them until trust is granted some other
way. Trust prompting is itself an extension hook (`project_trust`), which PiG
does not currently handle.

## Consequences for v1

The honest scope is narrower than AGENTS.md implies. Three options:

1. **Read-only surfacing (recommended).** Read `~/.pi/agent/mcp.json` and
   `.pi/mcp.json` directly — they are documented, stable, standard-format JSON —
   and show the configured servers. Overlay live state by parsing the `/mcp`
   notify text, treating a parse failure as "state unknown" rather than an
   error. Offer Reconnect / Sign in / Sign out, which *are* reachable. Do not
   offer enable/disable or exposure, which are not.

2. **Tools-only view.** Skip servers entirely and surface the MCP *tools* a
   session has, grouped by server name parsed from `mcp__<server>__<tool>`. Fully
   structured, no prose parsing — but needs the bundled extension to report
   them, since `getAllTools()` is extension-side only.

3. **Defer to post-v1** and raise the gap upstream: a structured
   `get_mcp_servers` RPC command, and RPC equivalents for enable/disable, would
   make the original wording achievable.

Options 1 and 2 compose: config file for the server list, extension for the
tools under each. That gives the whole picture without parsing prose for
anything load-bearing.

What should **not** happen is parsing the notify string as if it were an API and
building enable/disable on top of it. The first is fragile, the second is
impossible.

## Reproducing

```bash
# server list as prose
printf '%s\n' '{"id":"m","type":"prompt","message":"/mcp"}' | pi --mode rpc --no-session

# structured tools (needs a connected server in ~/.pi/agent/mcp.json)
pi mcp list
```
