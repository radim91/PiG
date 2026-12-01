# Slash commands over RPC: what pi actually does

Probe against **pi 1.6.1**, run before wiring composer input to Pi's command
registry. Everything below was measured against a real `pi --mode rpc` child,
not inferred from the docs.

## Summary

Pi accepts three structurally different things on the same `prompt` channel and
tells them apart only by consulting its own registry. The protocol gives the
client no signal distinguishing them after the fact.

| Input | `disposition` | What happens |
|---|---|---|
| `/mcp`, `/remote-pi status` (extension) | `handled` | Executes immediately, **no LLM run**, output arrives as a fire-and-forget `notify` |
| `/skill:name`, `/template` (skill/prompt) | `started` | Expanded server-side, then a normal run |
| `/compact`, `/help`, `/nonexistent-xyz` | `started` | **Sent to the model verbatim as prose** |

`get_commands` returned 26 commands on the probe machine (25 `source=extension`,
1 `source=skill`).

## Measurements

### An unknown command is not an error

This is the finding that forces client-side classification. `/help` is a
TUI-only command; over RPC it produced a full billed LLM turn in which the model
*improvised* a help text. `/nonexistent-xyz` behaved identically, as did
`/compact` — which PiG has a real `ProjectCommand::Compact` for.

Upstream only says built-in TUI commands "would not execute if sent via
`prompt`" (`rpc-commands.md` § get_commands). Measured: they also do not fail.
They silently become chat.

```
prompt /nonexistent-xyz  -> ok disposition=started   (agent_start … agent_settled)
prompt /compact          -> ok disposition=started   (agent_start … agent_settled)
prompt "plain text"      -> ok disposition=started   (identical event sequence)
```

There is no response field, event, or error that separates row 3 from an
ordinary message. PiG therefore classifies input *before* sending
(`rpc/commands.rs`), and refuses rather than forwarding text that would be
misread.

Several of these are things PiG itself implements, so refusing them is not the
whole answer: `/compact` is mapped onto PiG's own compaction action
(`app_state.rs`'s `LOCAL_COMMANDS`), along with `/new`, `/clear`, `/export`,
`/quit` and `/exit`. A TUI-only command with no PiG equivalent (`/hotkeys`,
`/theme`) is refused with the input preserved for correction.

Those names are activated through the application's `GAction`s, the same path
the menus use, so a command and its menu item cannot diverge. `activate_action`
on an unregistered name does nothing at all, which would turn a command into a
silent no-op, so the self-test asserts every mapped name against the live
action set (`SELFTEST: local commands mapped=6 missing=[]`).

### Extension commands cannot be queued

Both queueing commands reject them outright:

```
steer     /mcp -> Err: Extension command "/mcp" cannot be queued. Use prompt() or execute the command when not streaming.
follow_up /mcp -> Err: (identical)
```

Routing by run state alone — "idle ⇒ prompt, running ⇒ steer" — therefore
breaks every extension command submitted mid-run.

### `prompt` + `streamingBehavior: steer` works from either state

The documented mid-run escape hatch is also accepted while idle, answering
`handled`:

```
prompt+steer /mcp while idle -> Ok {"disposition": "handled"}
```

So one code path serves both run states, which is what
`ProjectCommand::ExtensionCommand` does.

### Command names can contain spaces

`/remote-pi`, `/remote-pi status` and `/remote-pi daemon start` are all
separately registered. A prefix match must therefore take the **longest**
matching name, or arguments get parsed as a shorter command's arguments.

### A command's output is a notify, correlated positionally

An extension command writes nothing to the transcript. Its entire output is a
fire-and-forget `notify` whose `id` is a fresh UUID unrelated to the `prompt`
request id, so there is nothing to correlate on. Measured ordering:

```
523.44ms  EXT_UI notify  {"message":"gimp: disabled (codemode)\n…"}
523.52ms  response for /mcp -> handled
```

The notify arrives **before** the response, so waiting for the response and
then listening would miss it. PiG instead records "a command was submitted for
this project" at send time and attributes the next notify to it
(`command_output.rs`).

That marker is deliberately **not** time-bounded. A 30s expiry was tried first
and measured wrong: under a saturated UI thread the notify arrived ~3 minutes
after submission, where an idle child answered in 523ms. Any timeout short
enough to be useful is short enough to discard a real answer under load.
Bounding comes from narrowness instead — armed only by a user-typed command,
one per project, consumed by the first notification, cleared when the child
dies.

### Updating the MCP panel must not consume the notification

`/mcp`'s notify is also the only source of live MCP server state, so PiG parses
it into the MCP panel. The original code `return`ed after doing so, which meant
a user who typed `/mcp` saw **nothing at all**: the answer vanished into a panel
they may not have had open. Parsing now updates the panel and falls through to
rendering, so the two uses do not compete.

### Executing an arbitrary extension command has side effects

`/mcp` reports state and returns immediately. A bare `/remote-pi` joins a mesh
and does not return promptly — it hung a 120 s integration test. Tests that
execute a command pick `/mcp` specifically rather than the first extension
command in the registry.

## Consequence found in PiG itself

Writing the integration test surfaced a latent bug in `pi-client`'s transport,
unrelated to slash commands but exposed by them: `read_stdout` stopped on a
dropped event consumer with a bare `return`, skipping the cleanup that clears
the pending-request map. In-flight callers then awaited a oneshot that was
neither resolved nor dropped and hung forever, instead of receiving
`Disconnected`. Fixed, with a regression test
(`dropping_the_event_receiver_disconnects_waiters_instead_of_hanging`) that
hangs to its timeout without the fix.

## Re-probing

The two protocol facts PiG's routing depends on are pinned by live tests in
`crates/pi-client/tests/live_pi.rs`:

- `extension_commands_cannot_be_queued_but_prompt_accepts_them`
- `an_unknown_slash_command_is_sent_to_the_model_as_prose`

They skip when `pi` is absent. If a future `pi` changes either behaviour these
fail loudly, rather than PiG's routing becoming silently wrong.
