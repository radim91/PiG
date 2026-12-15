# PiG — Pi GTK client

Native GNOME/GTK front end for the [Pi](https://github.com/earendil-works/pi) coding agent.
PiG never reimplements the agent: it drives real `pi` processes and renders real Pi sessions.

- App ID: `dev.radim91.PiG`
- Repository root: `/home/radim/dev/PiG`

## Tech stack

- Rust (2021 edition or later), async via `tokio` bridged into the GLib main loop
  (`glib::spawn_future_local` / channels). No blocking I/O on the UI thread.
- GTK4 + libadwaita (GNOME HIG, adaptive layout).
- Packaging: Flatpak (primary) and native Arch `PKGBUILD`.

## Async/GTK bridging

GTK4's main loop is single-threaded; widgets may only be touched from the GLib main
context. Pi child-process I/O is handled by a `tokio` runtime that runs **off** that
thread, with results handed across a channel.

- `pig` (the binary crate) owns one `tokio::runtime::Runtime`, started on a dedicated
  background OS thread at app startup and shut down on quit.
- All child-process spawning, JSONL framing, command/response correlation, and event
  decoding happens inside that runtime — i.e. inside `pi-client`, driven by the tasks
  `pig` spawns onto it.
- Results cross to the GTK thread via an `async_channel` whose sender is `Send` (used
  from tokio tasks) and whose receiver is drained by a `glib::spawn_future_local` task
  on the main context. Only plain owned Rust values (decoded events,
  `Result<Response, _>`) cross the channel — never raw bytes, sockets, or tokio handles.
  (`glib::MainContext::channel()` was the original choice here, but it was removed in
  glib 0.18; `async_channel` + `spawn_future_local` is its documented replacement and
  preserves the same property — a `Send` sender, a main-thread-only receiver.)
- `glib::spawn_future_local` is for main-thread-local futures only (e.g. sequencing UI
  updates, timers via `glib::timeout_future`); it does not run tokio I/O and must not be
  used to drive `pi-client` internals.
- Rationale: keeps `pi-client` free of any `glib`/GTK dependency, so it stays testable
  headlessly (`#[tokio::test]`, no display server); keeps multiple concurrent projects'
  event streams multiplexed by tokio's scheduler instead of competing for the GLib main
  loop; makes "no blocking I/O on the UI thread" structurally true rather than a
  discipline that can be silently violated.
- Rejected alternatives: driving everything through `glib`'s own async I/O primitives
  (ties `pi-client` to GTK); running a current-thread tokio runtime cooperatively driven
  from inside the GLib main loop (avoids the extra thread/channel, but integrating two
  competing event-loop drivers on one thread is fragile and not a well-trodden pattern
  in gtk-rs).

## Crate layout

Workspace, split along the GTK boundary (Option D):

```
pig/                       (workspace root)
  Cargo.toml
  crates/
    pi-client/             // GTK-free: RPC framing, commands/events, session
                           // discovery & JSONL parsing, project registry,
                           // per-project pi child lifecycle/orchestration
      src/
        rpc/                // framing, command/response correlation, event types
        session/            // session file discovery, jsonl parsing, chat metadata
        project/            // registry, projects.toml, child lifecycle
        config.rs           // XDG paths, config.toml, state.toml
    pig/                   // binary: GTK4/libadwaita UI only, depends on pi-client
      src/
        main.rs
        ui/
          app.rs
          sidebar.rs
          chat_view.rs
          tool_render/      // per-tool-type renderers
          dialogs/
```

- `pi-client` has no GTK dependency: protocol and session logic must be testable
  headlessly (fixture JSONL in, parsed events/state out), without a display server.
- `pig` depends on `pi-client`; dependencies never go the other way.
- This boundary is also the seam for the post-v1 plugin host: `pi-client` is the
  embeddable, UI-agnostic library; `pig` is one consumer of it.
- If `pi-client` grows unwieldy, splitting it into `pi-rpc` / `pi-session` crates
  is a mechanical workspace refactor, not a redesign — module boundaries inside
  `pi-client` already mirror that split.

## Pi integration (authoritative)

PiG talks to Pi over **RPC mode**, not the TypeScript SDK (the SDK is in-process Node/Bun only).

- One long-lived child per project: `pi --mode rpc` spawned with the project directory as cwd.
- Chats inside a project are switched with the `switch_session` command on that same child,
  not by spawning more processes. `new_session`, `fork`, `clone` create chats.
- Child process lifecycle:
  - Spawn lazily: a project's child starts on first access (its sidebar entry is opened),
    not eagerly for every registered project at app launch. Show a connecting state in
    the UI while the spawn + RPC handshake completes.
  - Once spawned, keep alive for the rest of the app session regardless of UI focus; kill
    all children only on app quit. Switching between already-opened projects must be
    instant in both directions, and an in-flight run keeps going while another project is
    focused (runs are not tied to being watched).
  - **A chat that is still working keeps its own child when the user leaves it.**
    Measured against pi 1.6.1, both `switch_session` and `new_session` end work in
    progress: with `bash: sleep 40` running, each killed it after 4s. Since chats in a
    project share one child, opening another chat therefore aborted the run. Two
    children in the same project directory, by contrast, take separate session files
    and do not interfere — one started a new session while the other's 40s command ran
    untouched. So on leaving a busy chat its child is detached under its own host key
    (`background_runs.rs`), the project starts a replacement, and the run continues.
    The detached child is stopped as soon as the run settles, and the chat is marked
    with a spinner in the sidebar meanwhile; a run that is invisible as well as
    unwatched is indistinguishable from one that was silently dropped.

    Consequence, accepted: several concurrent runs mean several `pi` processes.

    **Leaving a chat never costs the run, whatever the backend.** The detached
    child carries on with the request it already holds, and the replacement is idle
    until something is sent — so reading another chat creates no contention at all.
    An earlier rule aborted the run when the model was a single-slot local server,
    which punished exactly the action that cannot clash: *"I only wanted to read the
    other chat."*

    **The contention is real, but it happens at submission** (`concurrency.rs`).
    Measured against llama.cpp with `total_slots: 1`: a second concurrent request
    evicts the first — its log says `selected slot by LRU` then `cancel task` — and
    the newer one answers with `finish_reason: length` and an **empty** message.
    Verified directly with two concurrent completions. From PiG's side the evicted
    run produces nothing and settles, which is indistinguishable from an abort.

    So a submission against a **local** model while another chat holds a local run is
    **held, not sent** (`submit_or_queue`): waiting costs the user the time the first
    run still needs, sending costs them both runs. The held message is echoed into
    the transcript immediately — a message that vanishes until some other chat
    finishes is indistinguishable from one that was dropped — and the composer says
    why it is waiting rather than showing the ordinary "Working…", which would
    explain nothing.

    Released one at a time when a run settles, watched or detached: letting the whole
    queue go at once would recreate the contention it exists to avoid. Stop drops a
    held message rather than aborting a run that never started, and says so on the
    turn. Classification is by host, not by provider name: `llamacpp-qwen4` is a
    convention, `127.0.0.1` is a fact.
  - On unexpected child exit, do not auto-restart. Mark the project's connection as dead
    with a reason, surface it as a user-visible, actionable error (per Conventions below),
    and offer an explicit reconnect action that respawns on demand.
  - No idle-timeout eviction in v1; revisit only if resource usage across realistic
    numbers of open projects proves to be a problem.
  - This is `pi-client`'s `project` module's responsibility (see Crate layout); `pig`
    only reacts to connection-state changes it emits.

  Rejected: eager spawn-all-at-startup (wastes resources on unopened projects); kill on
  every defocus (thrashes spawn/kill, kills in-flight runs when the user looks away);
  transparent auto-restart on crash (masks failures, violates "never a silent swallow").
  Kept open for later: idle-timeout eviction, pre-warming on sidebar hover/focus.
- Protocol: strict JSONL on stdin/stdout.
  - Split records on `\n` only. Never on `U+2028` / `U+2029` (they are legal inside JSON strings).
  - Stdout is protocol-only; stderr is diagnostics and goes to the PiG log.
  - Read stdout continuously — stalling the reader stalls Pi (backpressure).
  - Every path that stops the stdout reader must still clear the pending-request map.
    Responses are delivered by that reader, so a reader that stops without failing its
    waiters leaves callers awaiting a oneshot that is never resolved — an indefinite
    hang rather than a `Disconnected` error.
  - Correlate command `id` → `response`; never rely on response ordering.
- Run lifecycle:
  - A successful `prompt` response means *accepted*, not finished; inspect `data.disposition`
    (`handled` means no run started — do not wait for completion).
  - Subscribe to events before sending a prompt.
  - `message_update` carries **deltas**; on `message_end` replace the accumulated text with the
    authoritative message.
  - `agent_end` is not the end: retries, compaction, steering and queued work may follow.
    Idle state is `agent_settled`.
- Relevant docs: vendored under `docs/pi-rpc/` (`rpc.md`, `rpc-commands.md`,
  `rpc-extension-ui.md`, `json.md`, `message-types.md`, `session-format.md`) — a
  point-in-time copy from the installed `pi` package version, not a live reference.
  See `docs/pi-rpc/README.md` for provenance and re-vendoring instructions.

### Permissions

Pi has no built-in tool-approval system (`docs/pi-rpc` does not cover this — see
upstream `security.md`: "it does not ask for approval before every tool call"). Approval
only happens if an extension's `tool_call` hook explicitly requests it, as Codex-style
confirm extensions do (see upstream `extensions.md`'s `tool_call` + `annotations`
example). There is no structured "permission request" RPC message — only generic
`select`/`confirm` `extension_ui_request`s with free-text `title`/`message`.

Consequence: **PiG ships and bundles its own Pi extension** (TypeScript, loaded into
every spawned child via `pi --mode rpc -e <path-to-pig-extension>`, not relying on the
user's `~/.pi/agent/extensions/` or project `.pi/extensions/` auto-discovery). This
extension is the actual enforcement point; PiG's GTK side only renders dialogs and never
enforces anything itself.

- The extension hooks `tool_call`. For each call it evaluates PiG's stored policy for
  that project (see Storage → `projects.toml` `permission_policy`) against
  `event.toolName` + `event.input`, then falls back to a read-only classification.

  **Measured correction (pi 1.6.1):** this design originally relied on tool
  `annotations` (`readOnlyHint` / `destructiveHint` / `openWorldHint` via
  `pi.getAllTools()`). In practice **no built-in tool declares any annotations** —
  `getAllTools()` reports `annotations: null` for every one of `read`, `bash`, `edit`,
  `write`, `grep`, `find`, `ls`, `codemode`, … Since a missing hint means "not
  read-only, may be destructive" per the MCP defaults, the annotation-only heuristic
  classifies *every* built-in as needing approval — including `read` and `ls` — which
  would make PiG unusable.

  So built-ins are classified by name (`READ_ONLY_TOOLS` in `policy.rs`, sent to the
  extension in the policy document so both sides agree), and annotations are consulted
  only for tools that actually declare them, as MCP servers do. A tool that is neither
  known-read-only nor annotated needs approval: unknown means ask, never assume safe.
  Re-check this if a future `pi` starts annotating its built-ins.
- If policy already resolves the call (a matching rule, or the project default is
  `allow_project`/`deny`), the extension returns a decision immediately (`undefined` to
  allow, `{ block: true, reason }` to deny) — no dialog, no round trip to PiG's UI.
- Decisions with `session` lifetime are held in the extension's own memory, keyed by
  tool name plus the exact subject the user saw, so "allow for session" never widens to
  other calls of the same tool.
- If policy does not resolve the call (default `ask`, no matching rule), the extension
  calls `ctx.ui.select(title, ["Allow", "Allow for project", "Deny"])` (or `confirm` for a
  simpler yes/no), encoding `toolName` + a serialized summary of `input` into the dialog
  text since the protocol carries no structured fields here. PiG parses that back out on
  the GTK side to render a native permission dialog with real tool/argument context
  instead of showing the raw string.
- PiG writes the resolved policy to a JSON document at
  `$XDG_STATE_HOME/pig/policies/<project-id>.json`, whose path is passed to the child
  in the `PIG_POLICY_FILE` environment variable at spawn time. The extension re-reads it
  on every call, so a policy edit takes effect without restarting the child, and it can
  decide without depending on PiG's GTK process being responsive — the extension is the
  source of truth for enforcement, PiG's UI is a policy editor and a dialog renderer.
  Inheritance from `config.toml` is resolved by PiG before writing, so the extension
  never has to know about it. JSON rather than TOML because the extension is TypeScript
  and parses JSON with no dependency. Shape: `PolicyDocument` in `policy.rs`.
- The dialog itself is a `select` whose `title` is `pig-permission:<json>`
  (`permission_request.rs`). The marker lets PiG tell its own dialogs apart from any
  other extension's `select`, which is still answered — cancelled — rather than left to
  hang the agent. Both ends of that encoding live in `permission_request.rs` so they
  cannot drift.
- A user's "Allow" / "Allow for project" response to a live dialog is translated by PiG
  into a `permission_policy` update (see decision lifetime below) written back to
  `projects.toml` (for `project` lifetime) or kept in-memory only (for `once`/`session`),
  then re-synced to the extension.

The composer carries the approval mode as a control of its own (Ask / Auto / Deny),
because reaching it only through the dialogs meant a long run was a stream of popups.
Changing it writes `projects.toml` and re-syncs the policy file; the extension re-reads
that file on every call, so the new mode applies to the run already in progress rather
than at the next spawn.

All three composer menus open upwards (`ArrowType::Up`). They sit at the bottom of the
window, where GTK's automatic placement flips them above or below depending on the space
left, and a menu that moves between clicks is hard to aim at.

#### Policy shape

Granularity: per tool name plus an optional match pattern against the tool's `input`
(e.g. a command-prefix/glob for `bash`, a path glob for `edit`/`write`). A rule with no
`pattern` matches any input for that tool; a rule with no `tool` and no `pattern` matches
any call at all ("allow everything"). Rules are checked in list order, first match wins;
no match falls through to the project's `default`.

Decision lifetime, per a live dialog response: `once` (this single call only, never
persisted), `session` (held in-memory for the lifetime of the project's child process,
never written to `projects.toml`), `project` (persisted as a rule in `projects.toml`).

Default verdict when nothing matches: `ask | allow_project | deny`, set per-project in
`projects.toml`, falling back to `config.toml`'s `[defaults] permission_policy`.

```toml
# inside a [[projects]] entry in projects.toml
[projects.permission_policy]
default = "ask"                # ask | allow_project | deny; absent = inherit config.toml

[[projects.permission_policy.rules]]
tool = "bash"
pattern = "git *"               # glob matched against event.input.command
verdict = "allow"

[[projects.permission_policy.rules]]
tool = "edit"
pattern = "src/**"              # glob matched against event.input.path
verdict = "allow"

[[projects.permission_policy.rules]]
tool = "bash"
pattern = "rm -rf *"
verdict = "deny"

[[projects.permission_policy.rules]]
# no tool, no pattern: matches any call — "allow everything" for this project
verdict = "allow"
```

### Project trust

Pi requires a trust decision before loading a project's own `.pi` resources (settings,
`mcp.json`, extensions, skills, prompts, themes, system-prompt files). A bare `.pi`
directory does not count.

**Measured constraint (pi 1.6.1):** the `project_trust` extension hook *does* fire in RPC
mode, but `ctx.hasUI` is `false` at that point and `ctx.ui.confirm` returns `false`
without emitting any `extension_ui_request` — the UI subprotocol is not up that early (by
`session_start` the same context reports `hasUI: true`). Upstream states the consequence
directly: *"Print, JSON, and RPC modes cannot show the built-in trust prompt."*

So the decision cannot be made from inside the child. PiG resolves it **before spawning**,
where it can ask in its own UI, and passes the answer as `--approve` / `--no-approve` —
verified: a project's `.pi/mcp.json` server appears only with `--approve`.

- A decision already saved in Pi's `~/.pi/agent/trust.json` is honoured without asking,
  including one made in the Pi TUI. Pi applies the *closest* saved decision, so an
  ancestor's entry covers its descendants.
- "Remember" writes back to that same file in Pi's own format (a flat canonical-path to
  bool map), so the decision works in both directions.
- Dismissing the dialog denies. Declining to answer must never grant a folder permission
  to load executable content.

### Sessions

Pi owns session storage. PiG is a reader and a commander, never a writer of session files.

- Location: `~/.pi/agent/sessions/--<path>--/<timestamp>_<session-id>.jsonl`
  (`<path>` = project cwd with the leading separator stripped and `/ \ :` replaced by `-`).
- Format: JSONL entry tree (v3) linked by `id` / `parentId`, supporting in-place branching.
- Chat list for a project = the session files in that project's directory, read for metadata
  (name, timestamps, model, token usage); full transcripts are loaded through `get_entries` /
  `get_messages` on the running child, or parsed from JSONL when no child is running.
- Sessions created in the Pi TUI must appear in PiG and be resumable, and vice versa.
- **Fork and clone create new session *files*, not in-file branches** (measured against
  pi 1.6.1). Both write a new session whose header carries `parentSession`, and both
  switch the child onto it, so the UI must follow. `fork` rewinds to just *before* the
  chosen user message and returns its text, which PiG restores into the composer to edit
  and resend; `clone` carries the current branch forward unchanged. Both are lazy — the
  new file is not written until its first message — so the chat list cannot be refreshed
  on success, only once a run settles. Either can be vetoed by a `session_before_fork`
  handler answering `success: true` with `cancelled: true`.
- **Deleting chats is deliberately not implemented.** The RPC protocol has no delete
  command (checked against pi 1.6.1), and upstream's only documented mechanism is
  removing the `.jsonl` file — which the convention below forbids. Rather than weaken
  that rule, PiG *archives*: a chat the user is done with is hidden from the sidebar via
  `archived_chats` in `projects.toml`, while the session file stays exactly where Pi put
  it and remains visible in the Pi TUI. Revisit if Pi gains a delete command.
- Archived chats still count toward a project's token totals — those tokens were spent.
- **Chats untouched for `archive_after_days` (default 10) are archived automatically**
  (`auto_archive.rs`), because a project accumulates chats faster than anyone prunes
  them and the list is how chats are navigated. Still archiving, never deleting: the
  session file is untouched, the chat stays in the archive dialog and in the Pi TUI,
  and its tokens still count.

  Age is the file's **mtime**, not the timestamp in its filename — that records
  creation, so a chat started weeks ago and worked on this morning would be archived
  out from under the user. The same reason the Recent section sorts by mtime.

  Done when a project is **opened**, not on a timer: a chat vanishing from a list
  being read is worse than one that was already gone on arrival. The open chat and any
  chat carrying a background run are excluded whatever their mtime says, and a file
  dated in the future is left alone — a clock change is not evidence of age. The count
  is toasted, since a chat disappearing with no explanation reads as data loss.
  `archive_after_days = 0` turns it off.

## Storage

All PiG state is user-global under XDG, **never** inside the user's repositories. The
one exception is `mcp.json` (`~/.pi/agent/mcp.json`, or a trusted project's
`.pi/mcp.json`), whose `enabled` flag the MCP toggle writes because pi exposes no
command for it — see Pi integration → MCP servers. That file belongs to pi and is shared
with the Pi terminal, so it is edited surgically and never rewritten wholesale.


- `$XDG_CONFIG_HOME/pig/config.toml` — app settings and global defaults (model, thinking
  level, permission policy) that project entries inherit unless overridden.
- `$XDG_DATA_HOME/pig/projects.toml` — project registry (path, display name, icon,
  per-project overrides of model / thinking level / permission policy).
- `$XDG_DATA_HOME/pig/chains.toml` — saved prompt chains (see Features → Prompt
  chains). User-global like the registry: a chain is a recipe, not a property of
  one repository.
- `$XDG_STATE_HOME/pig/` — logs (`pig.log`) and `state.toml` (volatile UI state: window
  geometry, per-project last-opened chat, scroll position, and `known_models` — the
  model list the last connected child reported, cached so the chain editor can offer
  one before any project is connected — things that change far more often than
  settings and aren't "configuration").

All three files are TOML and carry a top-level `schema_version` integer for future
migrations. A project is simply a registered directory plus this metadata. PiG writes no
files into the project.

### `config.toml`

```toml
schema_version = 1

[defaults]
model = "anthropic/claude-sonnet-4-5"
thinking_level = "medium"
permission_policy = "ask"   # ask | allow_project | deny — fallback when a project
                             # has no override

[logging]
level = "info"               # tracing filter directive, e.g. "pig=debug,pi_client=trace"
```

### `projects.toml`

Project entries have a stable `id` (ULID) independent of `path`/`display_name`, so
renames/moves don't orphan references to them from `state.toml` or elsewhere. Fields left
unset inherit from `config.toml`'s `[defaults]`.

```toml
schema_version = 1

[[projects]]
id = "01JA3ZXG3VQ8K4N7R2E9P6H1YB"
path = "/home/radim/dev/PiG"
display_name = "PiG"
created_at = "2025-01-15T10:00:00Z"
# icon, model, thinking_level, permission_policy: absent = inherit from [defaults]
# permission_policy: see Pi integration → Permissions for the full shape (default +
# rules)
```

### `state.toml`

Volatile, UI-owned, not meant to be hand-edited; kept separate from `config.toml` /
`projects.toml` precisely because it churns on every window resize / chat switch.

```toml
schema_version = 1

[window]
width = 1200
height = 800
maximized = false

[projects."01JA3ZXG3VQ8K4N7R2E9P6H1YB"]
last_chat_id = "..."
sidebar_scroll = 0
```

### The header names where you are

`(title, subtitle)` is `(chat, project)` when a chat is open, `(project, "No
chat open")` when one is selected but not read, and `("PiG", "")` with no
project — one rule, in `header_title`, so every state has an answer.

It is dynamic rather than a static "PiG" because that is the GNOME pattern for
a two-pane browser: the header names the selected item, as Fractal names the
room and Geary the conversation. A static title would waste the one piece of
chrome that can say where you are.

The rule exists because the title was written only where a chat was *opened*.
Leaving one — selecting another project, starting a new chat, closing the last
— left the previous chat's name in the header, naming something that was not on
screen and was in another project.

### The primary menu is grouped by scope

It was fifteen flat items with no separators, mixing three scopes: actions on
the open chat, on the project, and on the application. In the GNOME pattern the
primary menu is app-level and actions on a document belong to the document, so
sorting the list alone would have left that wrong. Three moves, not one:

- **Chat actions moved to the chat row's own `⋮` menu** (`chat_row_menu`).
  Rename and Archive were suffix buttons there already; Fork, Duplicate and
  Export were in the primary menu and acted on whichever chat happened to be
  open. All five act on *a chat*, so they belong to the chat's row — and five
  icons per row would be unreadable, hence one menu. Archive is in a section of
  its own: it is the one that removes the row.

  **Fork, Duplicate and Export are offered only on the open chat's row.** All
  three act on the child's *active* session, so on another row they would
  silently operate on the wrong conversation. Opening that row's chat first and
  then acting is the obvious alternative and is rejected: switching a chat ends
  any run in progress, which is far too much to do behind a menu item.

- **Compaction moved beside the context figure** in the details panel's Usage
  section. The action follows the number: compaction is what one does *because*
  the context is full, and the panel is where that is learned. It used to be in
  the menu, several clicks from the percentage that prompts it.

- **What remains is four sections**: do something now (New Chat), look across
  everything (Find in All Chats, Prompt Chains, Usage Statistics), configure
  (Project Rules, Model Providers, MCP Servers, Settings), and about the
  application (Keyboard Shortcuts, About, Quit).

  **Keyboard Shortcuts was added.** The window existed and was bound to
  `Ctrl+?`, but nothing in the UI revealed it, and a help panel nobody can find
  is close to not having one.

**Submenus were rejected.** A "Configure ▸" item would hide exactly the four
entries a new user most needs to find, to save four lines, and a submenu in a
primary menu is harder to aim at.

The self-test walks the menu model and checks every action it names against the
live action set (`menu_action_names`), and checks the panel's buttons the same
way (`details_action_names`). Activating an unregistered action does nothing and
reports nothing, so a menu entry pointing at a typo is a dead item that looks
exactly like a working one — and regrouping a menu is precisely when that
happens.

### Details panel

Ordered Usage, MCP, View, bridge, Git. Usage is what gets read in passing while
working, so it is first; git is a block of controls wanted only when deliberately
looked for, and at the top it pushed the statistics off the first screenful. The
self-test asserts both ends of that, since the order is otherwise a side effect of
construction order in `set_details`.

**It overlays the transcript rather than taking width from it**
(`AdwOverlaySplitView`, `collapsed` pinned on so the sidebar is always an overlay
rather than a pane). As a sibling it took ~309px, so opening it re-wrapped every
built row — and the reveal is animated, so that layout pass ran once per frame of
the transition, on the UI thread, while a local model was streaming deltas into the
same thread. That is what "toggling the sidebar lags in a long session" was. An
overlay leaves the chat's width alone, so there is nothing to re-wrap; the self-test
asserts the transcript's width is identical with the panel open and that the panel
lands inside the window rather than off its edge.

The panel is explicitly opaque (`background`): it now sits *over* the conversation,
and a translucent one is unreadable against exactly the text it covers.

The earlier arrangement is kept here because its reasoning still applies to anything
that replaces this: a `GtkRevealer` whose child carries a `width_request` still
occupies that width while collapsed, so hiding it needs `visible`, not
`reveal-child` alone.

**Self-test note:** animations never finish in the self-test. The window is driven
by the test's own task rather than by a compositor presenting frames, so the frame
clock is throttled and an `AdwAnimation` stalls part-way — the panel reported
`show-sidebar = true` while still parked entirely off the right edge, and a
screenshot caught it hanging half out of the window. `gtk-enable-animations` is
turned off at the start of the run so every state the self-test looks at is the
settled one.

### Why pi died is shown, not just that it did

`DeadReason::Exited` carries the last few lines the child wrote to stderr, and
`connection::explain` picks the line worth showing: an `Error` line wins over whatever
came after it, and pi's extension-package warnings are skipped. Measured — pi answers a
missing model with `Error: Model "…" not found`, while PiG showed only "pi exited
before answering command" and put the reason at `debug` level, where nobody looking at
a dead project would find it.

### The message queue can be taken back

Clicking the queued count sends `clear_queue` and puts the returned steering and
follow-up texts into the composer. Without it the queue is state the user can see the
size of and cannot act on — the one place the application holds something about their
input that they cannot reach. The local count is cleared on the click rather than on the
response, since the reply may never arrive if the child is already gone and a count that
stays afterwards reads as the click having failed.

### Composer drafts

`state.toml` keeps an unfinished message per chat, saved when the chat is
left — by opening another chat, by switching project, or by closing the
window — and restored when it is opened again. Switching chats is constant
once background runs work, and the half-written message was the last thing
PiG dropped without saying so.

Per chat, not per project: the sentence belongs to the conversation it was
being written into, and chats in a project share one composer widget, so
leaving one would otherwise carry its text into the next. Restoring always
writes the entry, including the empty case, for the same reason — *not*
writing leaves the previous chat's text in a chat that has no draft. An empty
draft is removed rather than stored: an entry saying "nothing" is
indistinguishable from one never written, and would grow the file by a line
per chat ever opened.

### Sending a failed message again

`fail_run` writes the reason onto the turn; the turn now also offers **Send
again**, which goes through the ordinary submit path so it is steered, queued
or refused by exactly the same rules as text typed by hand. A second path
would be a second set of rules to keep in step.

Offered only on the *user's* turn and only when it carries text: an assistant
turn that failed has no text of the user's to resend, and "retry" there would
mean something else.

### Chat scroll position

`state.toml` keeps it per chat, restored when the chat is opened. Deferred like the
search scroll, because rows have no height until the layout pass and a value set
immediately is clamped to zero. Clamped on restore too: a chat that has shrunk since
would otherwise leave the view somewhere the stored value no longer reaches.

## Error handling & logging

- Logging: `tracing` + `tracing-subscriber`, with a file-writer layer (non-blocking,
  e.g. `tracing-appender`) writing to `$XDG_STATE_HOME/pig/pig.log`, plus a stdout layer
  for `cargo run` dev visibility. Use spans (e.g. `#[tracing::instrument]`) to carry
  project/chat/command-id context automatically instead of manually formatting it into
  every message — this matters because most of the codebase is concurrent tokio tasks,
  one set per open project.
- User-visible errors: centralized event bus, not ad hoc per-call-site handling.
  `pi-client` emits typed error events (project, scope, message, detail) over the same
  channel used for RPC events (see Async/GTK bridging); `pig`'s top-level app object
  subscribes once and is the only place that renders errors into widgets. `Result`
  returns from `pi-client` calls are still used where a caller needs to react
  programmatically (retries, etc.); the bus is for presentation, not a `Result`
  replacement. Convention: any error that a user-initiated action waits on and that does
  not resolve transparently (e.g. an automatic retry that succeeds) must reach the bus.
  This is what makes "never a silent swallow" structurally enforced rather than a
  discipline that can be forgotten at a new call site.
- Severity → presentation mapping:
  - Transient/recoverable (one command failed, rest of the project still usable) →
    `AdwToast`.
  - Connection-level (child died, project unusable until reconnect) → persistent banner
    on that project's view with a Reconnect action.
  - Fatal/unexpected (invariant violation, malformed record) → `AdwAlertDialog`.
  - All three are also logged at `error`/`warn` via `tracing`, so a bug report has the
    durable trail even if the user dismissed the toast.

## Testing

- `pi-client` (RPC framing, event decoding, session parsing): both hand-written JSON/JSONL
  fixtures (for edge cases that are hard to provoke from a real run — malformed records,
  `U+2028`/`U+2029` inside strings, out-of-order responses, delta-then-authoritative-replace)
  and recorded real transcripts (full `pi --mode rpc` sessions captured from an actual run,
  covering realistic sequences like subscribe → prompt → deltas → tool calls → message_end
  → agent_end → agent_settled). Check in recorded transcripts under
  `crates/pi-client/tests/fixtures/`; re-capture them in the same commit that bumps the
  vendored snapshot under `docs/pi-rpc/`.
- Session file parsing (on-disk JSONL v3 entry tree): same fixture approach — check in a
  handful of real, sanitized/minimized session files, covering branching (`parentId` forks)
  since that's the structurally tricky part of the format.
- The self-test (`PIG_SELFTEST=1`) sends a real prompt and waits on a model, which
  takes minutes. `PIG_SELFTEST_FAST=1` skips that round trip: the layout and widget
  checks need none of it, and the run drops from ~5 minutes to under 10 seconds. Use
  the full run only when the transcript itself is what is being verified.
- **The self-test runs twice**: once against the real `pi` and the real
  configuration (`scripts/check.sh`'s last step, which is what catches
  anything about *pi's* behaviour), and once sandboxed —
  `scripts/selftest-sandbox.sh`, a throwaway HOME plus `scripts/fake-pi.py`
  standing in for the agent. The sandboxed run needs no `pi`, no display
  beyond `xvfb`, and touches nothing of the user's, so it is a CI **gate**
  rather than the courtesy `continue-on-error` it used to be.

  The fake is deliberately **not** a model of pi. Every "measured against pi
  1.8.0" note in this document was taken against the real binary, and a fake
  that encoded those measurements would turn them into assumptions that agree
  with themselves forever. `live_pi` remains where pi's behaviour is checked;
  the fake exists so the *GTK* side cannot regress unnoticed. It is reached
  through `[defaults] pi_binary`, which is config-file-only by design and is
  exactly what makes this possible without a test-only flag.

  `scripts/selftest-flatpak.sh` runs the same thing **inside the installed
  Flatpak** (`scripts/flatpak-install.sh --selftest`). Both Flatpak-only
  faults found so far were invisible to every test outside the sandbox — a
  `--filesystem=` flatpak rejects outright, and the environment not crossing
  `flatpak-spawn` — so it asserts the two things that distinguish that
  environment: the child is spawned through `flatpak-spawn --host`, and
  `PIG_POLICY_FILE` reaches it as an `--env=` argument. It backs up and
  restores the installed app's own configuration, since it runs against the
  app the user also uses.

- `scripts/check.sh` is the gate: `cargo fmt --check`, `cargo clippy -D warnings -A
  dead_code` (dead code is allowed because much of the codebase exists for the
  self-test and unit tests, which clippy does not count as uses), `cargo test
  --workspace`, the `live_pi` suite, and the self-test itself. The self-test is in
  there rather than being an optional extra because every chat bug reported so far
  was found by a human running it by hand; it is skipped with a message, never
  silently, when there is no display and no `xvfb-run`. A panic inside a GLib future
  does not unwind, so the script greps the output for one rather than trusting the
  exit status. `.github/workflows/ci.yml` runs the same steps, with the self-test
  informational since CI has no `pi` to connect to.
- `pig` (GTK layer): no automated widget/rendering tests in v1 (GTK isn't built for that,
  and headless-display CI — `Xvfb`/`weston --headless` — is a real maintenance cost better
  deferred). Instead, keep `pig`'s own logic (e.g. "given this event-bus message, which
  project's banner state changes") in plain Rust structs/functions separable from `impl`
  blocks on GTK types, and unit test that. Widget rendering itself is covered by manual
  testing before releases.
- Integration tests against a real `pi` binary: a small, curated set that spawns an actual
  `pi --mode rpc` child against a disposable temp project directory (never a real project,
  never touching `~/.pi/agent/sessions/` for anything but that throwaway dir) and drives
  `pi-client`'s public API through a couple of realistic flows (spawn → subscribe → prompt
  → observe `agent_settled`; spawn → switch_session → get_entries). This is the layer that
  validates the process-lifecycle assumptions in "Pi integration" (backpressure, stdout
  framing under real buffering, exit handling) that fixture replay alone cannot prove.
  Requires `pi` installed in CI; keep this suite small — it is not the primary coverage
  mechanism.

## Features

### v1

- **Projects**: registry of directories; each project hosts multiple chats (Pi sessions).
  Sidebar: projects → chats. One `pi --mode rpc` child per project, chats via `switch_session`.
- **Chat**: streaming assistant text, reasoning blocks, tool calls with collapsible
  input/output, queueing (steer / follow-up), abort.

  Only the last `VISIBLE_TURNS` of a transcript are built into widgets. Each turn costs
  a widget tree and a markdown pass on the UI thread: an 887-turn chat measured 544ms
  unwindowed, 133ms at 120 turns and 69ms at 40, which is the stall on every chat
  switch. Anything above the window is off-screen on arrival, and the count of elided
  messages is stated rather than silently dropped. `rows` is the visible tail, so
  conversation indices must be offset by `first_row` before indexing it.

  **Following is explicit state, not a reading of the scrollbar.** It starts on, is
  given up only by scrolling *up* past `UNFOLLOW_THRESHOLD` (180px, deliberately well
  above the 64px that merely reveals the jump-to-bottom button), and is re-armed by
  arriving at the end, by pressing that button, and by opening a chat. Pressing
  jump-to-bottom is a request to keep watching the end, not to go there once.

  Deriving it from position is what made following unreliable: the adjustment moves on
  its own during a layout pass, so the same question got different answers between two
  deltas of one reply, and a block arriving in one piece — a collapsed reasoning row is
  72px measured — read as a gap the user never created. The deferred retry has the same
  rule now: it stops when `following` is false rather than guessing from distances.

  A settled reply no longer jumps to the start of the turn. That was meant to put the
  reader at the beginning of a long answer, but it fights following — the view moves on
  its own just as the user settles on the end.

  Two older rules still apply, and both are free functions so they can be tested
  without a display — a self-test driving the real widget proved unreliable here,
  because a live session keeps streaming and the scroll extent moves between samples.

  `is_at_bottom` is sampled **before** a change is applied. Adding a row grows the
  extent, so asking afterwards reports the new content as a gap and concludes the user
  scrolled away.

  `user_moved_away` governs the deferred retry, and compares against where the previous
  pass left the view rather than against the bottom. Comparing to the bottom made the
  retry cancel itself: a collapsed reasoning row appears in one piece (72px measured),
  which reads as a gap past the tolerance — so following stopped the moment the model
  started thinking, for the rest of the reply.

  When a reply settles and the user was following, the view jumps to the **start** of
  that turn (`scroll_to_last_turn_start`): following leaves it at the end of a long
  answer, which is the wrong place to begin reading. A turn that already fits on screen
  is left alone.

  Streaming output follows the view **only when it is already at the bottom**
  (`is_at_bottom`). Scrolling unconditionally made it impossible to read back over a
  reply while it was still being written — every delta yanked the view down. The
  deferred retry that lands the scroll accurately has to check this too, or it drags
  the user back between passes. A reset is the exception: a chat opens at its end.

  **Opening a project does not open a chat.** The last-used chat is highlighted in the
  sidebar, but loading it costs a parse plus a rebuild, and selecting a project is not
  a request to read any particular chat. The user picks one and pays that cost once,
  for the chat they wanted.

  Note when profiling this: a debug build inflates session parsing roughly 5x (99ms vs
  18ms for a 4MB file), so figures taken from `cargo run` overstate the problem.

  Measured at the extreme: the largest real session here is 8.9MB / 2473 turns,
  which opens in 70ms and reopens in 88ms — the windowing is what keeps that
  flat, since only `VISIBLE_TURNS` are ever built.

  **Session summaries are cached, keyed by mtime and size** (`SummaryCache` in
  `chat_list.rs`). The Recent section rescans *every* registered project, on the UI
  thread, on every run start and every settle — measured at 139ms across eight real
  projects in a release build, 93ms of it one project's 13 chats. Reusing the summary
  of a file that has not changed takes that to 1.3ms; the self-test prints both
  (`recent scan cold=… warm=…`). An appended file changes both mtime and size, so an
  active chat is the one thing that is always re-read, which is correct.

  Parsing the *open* chat's file stays on the UI thread deliberately: 18ms for 4MB
  against the 133ms the widget rebuild costs at 120 turns, which cannot move off it
  anyway. Moving the smaller half would buy a blank transcript between the click and
  the content arriving.

  The sidebar carries a **Recent** section of the most recently touched chats across
  all projects, above the projects → chats drill-down so it is visible on both pages;
  a run in a project the user is not looking at is otherwise invisible. Running chats
  are marked but deliberately not reordered to the top — entries moving as runs start
  and finish would make the list useless for navigation.

  Ordered by the session file's **mtime**, not by the timestamp in its filename: that
  records when a chat was *created*, so one started days ago and worked on today sorted
  as days old and could fall off the list entirely — including the chat being used
  right then.

  "Running" means both the detached background runs *and* the chat currently being
  watched. Counting only `background` left the live chat — the one most obviously in
  progress — unmarked. The list is rebuilt on `AgentStart` and `agent_settled`, since
  nothing else would notice a run beginning.

  An empty chat shows a "Start a chat" placeholder rather than a blank area, which
  gives no hint that the composer below is where to begin. It is put up when the view
  is **built**, not only from `rebuild`: selecting a project shows a session that has
  never been rendered, so no `Reset` has run and neither did anything else — that was
  the blank middle state between "no chat open" and "a chat open".

  It is cleared by `Change::Appended` as well as by a rebuild: the first message
  arrives as an append, which does not go through `rebuild`, so otherwise the
  placeholder would sit above the conversation.

  Turns carry no "You"/"Assistant" heading — the card styling already says whose turn
  it is, so the words were noise repeated down the transcript. "System" is kept, being
  the one that is not self-evident.

  Fenced code blocks are syntax-highlighted (`highlight.rs`, syntect → Pango markup).
  GtkSourceView was rejected: it would add a system dependency to every package for a
  read-only rendering job and brings an editor's machinery with it. An unknown language
  renders plain rather than guessing a grammar, and blocks over 100KB skip highlighting
  because it runs on the UI thread.

  syntect's bundled set covers 75 languages but omits several common ones. Two gaps are
  filled by grammars in `data/syntaxes/` (GDScript, TOML), compiled in with
  `include_str!` so they work identically from a Flatpak sandbox and from `cargo run`.
  The rest go through `ALIASES`, which maps a language onto a close relative —
  TypeScript as JavaScript gets strings, comments and keywords right and only misses
  type annotations. A language with no reasonable relative is left plain rather than
  mapped to something that would mis-colour it. `common_languages_are_covered` fails if
  any of the promised set stops resolving.

  A code block is **not vertically scrollable** — it is exactly as tall as its code, so
  the transcript scrolls as one document instead of trapping the wheel in a nested
  scroll region. Long lines still scroll sideways; wrapping code is worse.

  A file-changing tool call shows `+added −removed` on its collapsed row
  (`edit_summary.rs`), computed from the call's own arguments rather than from disk:
  the file has usually changed again by the time a transcript is read, and a historical
  session has no file to inspect. It is a line count, not a diff — `edit` reports the
  exact blocks it replaced, so counting them needs no diff algorithm. A `write` reports
  only additions, since the previous contents are not in the call and guessing zero
  would be a claim rather than an omission.

  **A download running inside a tool call shows a progress bar on its collapsed
  row** (`download_progress.rs`). A 40s download and a 40s `sleep` otherwise look
  identical: the row says only that something is running, and nothing says how much
  is left.

  Measured against pi 1.9.1: a running `bash` tool call emits
  `tool_execution_update` about once a second carrying the **cumulative** output so
  far, and **stderr is included** — which is where every downloader writes its
  progress. (The RPC `bash` command is a different path and streams
  `bash_execution_update` with a `delta` instead.)

  There is no structured progress signal anywhere in the protocol, so this is output
  parsing by nature. Four real formats were captured and are handled; anything else
  shows no bar rather than a guessed one:

  | source | sample |
  |---|---|
  | `wget` | `..  0%  139K 36s` |
  | `curl --progress-bar` | `####      1.6%` |
  | `curl` (default meter) | `  3  5.00M   3 160.0k …` — twelve columns, **no `%` sign**, and **not one row per line** |
  | `git --progress` | `Receiving objects:  45% (450/1000)` |
  | `tqdm` (Hugging Face, `pip`) | `model.safetensors:  34%\|███▍  \| 1.71G/5.00G […]` |

  Parsing is guarded by the *command*, not only by the output: any text can contain
  `50%` — a `grep` hit, a file being printed, the model's own prose — and a bar drawn
  from one of those is a claim PiG cannot support. Only a `bash` call whose command
  matches a known downloader is scanned, and only its tail, so the cost stays flat
  however much the command has printed.

  **`tqdm` is the exception, because it identifies its own format.** The `%|`
  sequence — a percentage immediately followed by its bar — is not something
  ordinary text produces, so it is trusted whatever the command was. That matters
  because the Python tools reporting through it are reached as `python3 -c …`, as a
  script, or through a wrapper, and no list of command names enumerates those. A
  *bare* percentage from an unrecognised command is still refused.

  Two measured details of Hugging Face downloads shaped that. Xet-backed transfers
  run **two** bars at once and only one carries a percentage — `downloading bytes`
  reports a size and a rate and never a percent, and it is the one that comes
  *last*. `tqdm` also redraws with a carriage return, so several readings arrive
  flattened onto one line. Taking the last line, or the last `%` on a line, finds
  nothing in real output; the percentage is located by its marker instead.

  **`hf download` itself prints nothing to parse** (measured, `huggingface_hub`
  1.33.0): silent by default, with `--format human`, with `TQDM_POSITION=-1`, with
  `HF_HUB_VERBOSITY=info`, and under a real pty via `script`. The CLI's logger sits
  at `NOTSET`, which `is_tqdm_disabled` short-circuits on before it ever consults
  `TQDM_POSITION`. The Python API (`hf_hub_download`) does report, with
  `TQDM_POSITION=-1`. So the bar appears for the library and not for the command,
  and that is upstream's behaviour rather than something PiG can detect.

  **A format's rows do not necessarily arrive one per line.** `curl` redraws its
  meter with a carriage return, and those are spaces by the time the output
  reaches PiG — measured on a real 133 MB transfer, every reading of the whole
  download was a *single* line of hundreds of fields, while `wget`'s log of the
  same download contained no carriage return at all and broke cleanly into lines.
  So the twelve columns are found by sliding a window back from the end of the
  line, newest first, rather than by matching the line whole. Taking the line
  whole is why curl showed no bar at all while wget worked.

  **wget's two trailing numbers are a rate and an ETA, and neither carries a
  unit.** Shown verbatim, `116M` reads as the amount downloaded — reported from a
  real run as strange MB figures beside a bar at three quarters of a 140 MB file.
  It is also wget's *instantaneous* rate, so under a rate limit it swings between
  bursts. Labelling it `116MB/s · 16s left` does not steady the number, but it
  stops it being read as something it is not. A trailer that is not a rate and an
  ETA — git's `(450/1000)`, say — is left exactly as printed rather than labelled
  as something it might not be.

  **The bar must not take input** (`can_target(false)`). A row suffix sits inside
  the area that activates the expander, so the bar swallowed the press and a tool
  call could not be opened *while it was downloading* — exactly when someone wants
  to see what is running. The bar reports state and is not a control.

  **A reading that rounds to the percent already shown reports no change.** The
  updates arrive at about 8 Hz — 346 of them in one measured 39s transfer — and every
  reported change rebuilds the turn's widgets on the UI thread. Repainting for a
  difference nobody can see is the same stall the transcript window exists to avoid.

  The bar is cleared when the call ends: a finished tool reports a duration, and a bar
  frozen at 97% beside it would claim the transfer never completed. Determinate only —
  every parsed format carries a real percentage, and a pulsing bar would need a timer
  per row to say nothing the existing "running" title does not.

  **Some downloads are invisible however good the parser is**, because they print
  nothing to parse: `curl -s` (the flag suppresses the meter, and models often add it),
  `git clone` without `--progress` (git is silent when stderr is not a terminal), and
  `hf download` (above). Measured in each case. PiG cannot tell any of them from a
  fast command, and does not try. `cargo` is the same case: it downloads silently.

  **A pipe is the same case, and it is the easy one to trip over.** `wget … | tail`
  holds the whole stream until the command exits, so pi emits no partial output and
  no bar can appear — for *any* format. This wasted a round of manual testing here:
  the demo commands were piped through `tail` to keep the transcript short, which
  silently disabled the very thing being demonstrated. When checking this by hand,
  run the downloader unpiped.

  **Switching a chat aborts the run, and the abort arrives late.** Measured against
  pi 1.6.1: both `switch_session` and `new_session` end work in progress, and the
  resulting `agent_settled { aborted: true }` lands ~7ms *after* the command — so it
  is folded into the chat just opened, which then shows "Aborted" for a run it never
  started. A chat session is therefore marked while a switch is in flight
  (`session_ui.rs`), and the tail of the interrupted run — `agent_end`,
  `agent_settled`, and any still-draining message or tool events — is dropped.
  `agent_start` is deliberately not dropped: it belongs to the new chat, and
  swallowing it would leave that chat unable to ever become live.

  **A run starts at submission, not at `agent_start`.** Measured against a local qwen:
  `agent_start` arrives 547ms after the prompt and the first visible output 14s after
  that. Until `push_local_user` set the run state, that whole window looked idle — no
  spinner, no Stop button — and `detach_running_chat` did nothing, so switching chats
  during a warm-up killed the run instead of detaching it. A spinner and a "Working…"
  status show for the whole run, and `is_awaiting_agent` distinguishes "sent, nothing
  back yet" from "streaming".

  A failed send or a dead child clears it through `fail_run`, which also writes the
  reason onto the turn: `agent_settled` never arrives in either case, so the chat would
  otherwise spin forever, and a toast is gone seconds later while "did my message go
  through?" is not.

  **A switch sent before the replacement child exists used to be dropped.** Leaving a
  busy chat detaches its child and starts a replacement, but spawning is asynchronous
  (trust is resolved through a callback first), so the `switch_session` that follows
  arrives while the project has no child. Measured in one session's log: dropped 0.3ms
  before the new child registered, 33 times — the view stayed on a chat the child was
  not on, and because the command never answered, the switch marker above was never
  cleared, silencing that chat for good. `send_sequence_queued` holds such commands
  until `register_child` flushes them, and `clear_stale_switch` releases a marker that
  goes unanswered for 10s, since a stuck marker is worse than the abort it prevents.

  Run state is also cleared by `Conversation::load`. Chats in a project share one
  `Conversation`, so a stale `running` marked a freshly opened chat as busy with
  nothing started in it.

- **Models & reasoning**: per-chat model switching and thinking level via `get_available_models`,
  `set_model`, `get_available_thinking_levels`, `set_thinking_level`. Includes turning reasoning off.

  Two measured behaviours of pi 1.6.1 constrain the implementation:
  - **Thinking levels belong to the active model**, and
    `get_available_thinking_levels` answers for whatever model is current when Pi
    *handles* it. Since command handling is asynchronous and responses are not
    ordered, sending it alongside `set_model` returns the **previous** model's levels.
    These commands must therefore be sequenced, not fired in parallel — hence
    `ProjectHost::send_sequence`, which also stops at the first failure so later
    commands never act on stale state.
  - **`set_thinking_level` accepts anything.** An unsupported level answers
    `success: true` and silently falls back to `off`. PiG validates a level against
    the current model's list before sending, so a success response cannot mask
    reasoning being switched off.

  A project's choice is persisted to `projects.toml` and re-applied at the next spawn
  as `--model provider/id:thinking`, which pi accepts as one argument.

  **A model that no longer resolves falls back to the default** (`model_check.rs`).
  Renaming a provider in `models.json` outside PiG left three projects pinned to the
  old id, and pi answers that by exiting at startup — `Model
  "llamacpp-qwen4/qwen4:low" not found` — which reaches PiG only as `pi exited before
  answering command`. The project is unusable and nothing says why.

  Validated against `models.json` **plus a list of pi's built-ins**, not the file
  alone: measured, `pi --list-models` reports `anthropic` alongside the four providers
  the file declares, and only those four are in it, so checking the file by itself
  would replace every built-in model at startup. `pi --list-models` would be
  authoritative but costs a process launch (650ms measured) on a path that runs every
  time a project starts.

  A `models.json` that cannot be read replaces nothing: it is not evidence that a
  provider is gone. Nor is a fallback used when it does not resolve either, since the
  spawn would then fail for the same reason twice and name a model that is also
  missing. The replacement is toasted — a run silently on a different model is worse
  than the failure it avoids.

  **The offered list is only as accurate as `models.json`.** Pi derives it from the
  model's `thinkingLevelMap`, mapping a level to `null` to withhold it — measured, a
  provider with `{"minimal": null, "medium": null}` was offered `off, low, high,
  xhigh, max`, exactly the rest. A model with `reasoning: true` and **no** map gets
  pi's generic five (`off, minimal, low, medium, high`) whether or not it supports
  them.

  That is not a PiG bug and PiG cannot detect it: pi answers `set_thinking_level`
  with `success: true` regardless (see above), so an unsupported level is indis-
  tinguishable from a supported one over RPC. Measured against a local llama.cpp
  server, `qwen4` answers HTTP 400 — `reasoning_effort "medium" is not supported by
  the chat template` — for `minimal` and `medium`, while `low` and `high` produce 23
  and 941 characters of reasoning respectively. The fix is a `thinkingLevelMap` in
  `models.json` nulling the unsupported levels.
- **Permissions**: Pi itself has no built-in tool-approval system — it does not ask
  before tool calls unless an extension's `tool_call` hook requests confirmation. PiG
  ships its own bundled extension (loaded per child via `pi -e <path>`) that hooks
  `tool_call`, consults PiG-authored policy, and raises `select`/`confirm` dialogs (which
  arrive over RPC as generic `extension_ui_request` records, answered with
  `extension_ui_response`) only for calls policy doesn't already resolve. See Permissions
  design below.
- **Finish notifications**: a run that settles raises a desktop notification
  (`notify.rs`), so work started before walking away is reported rather than waited on.

  Suppressed when the user is already watching: the window focused *and* the run on
  screen. Both conditions, because a run in another project finishing is worth saying
  even with the window focused, and a detached background run is by definition not
  being watched however focused the window is. A popup over a reply being read as it
  arrives is noise, and noise is what makes people switch notifications off.

  Keyed per project, so a second run finishing replaces the first rather than stacking
  a column of them. Clicking one activates `app.focus-project`, which presents the
  window and selects that project; a project removed since is logged, not an error.
  Aborts are reported too — a user who asked for a stop and walked away is still
  waiting for the answer. Off via `notify_on_finish` in `config.toml`'s `[defaults]`.

  The decision is a free function so it is testable without a display; only the send is
  GTK. Verified on the bus (`dbus-monitor`, GNOME 51): `AddNotification` arrives with
  the title and body, which `send_notification` returning cleanly does not prove.
- **Phone bridge**: a read-only HTTP+SSE server (`pi-client`'s `bridge/`) that mirrors
  the chat on screen to a phone, reached through a QR code in the details panel's
  "Connect to phone" section.

  **Read-only by construction, not by convention.** The served state is a `Mirror`,
  which has no command channel at all, and the router answers every non-GET with 405.
  A bridge that can send prompts is a bridge that can run `bash` as the user, so that
  is a separate decision and is not implemented. Verified against the running server
  with `curl`, not by reading the routing table.

  Two separate consents, because they are different risks. Turning the bridge on binds
  **loopback only** (`Exposure::Loopback`, the `Default`), which nothing off this
  machine can reach. Binding it to the network is a second, explicit confirmation whose
  dialog states that anyone on the network with the link can read the conversation and
  that traffic is unencrypted; dismissing it declines, and the warning stays on screen
  the whole time the bridge is exposed rather than only at the moment of consent.

  **The phone page uses `EventSource`, not `fetch` + `response.body`.** The Streams
  API is exposed only in a secure context, so over plain HTTP to a LAN address
  `response.body` is `undefined` and the page hangs on "Connecting…" — which is what a
  real phone did, while `/api/state` answered in 1ms from the same address. Since
  `EventSource` cannot set headers, the token travels as a `SameSite=Strict` cookie the
  page sets from the fragment: still not in the URL, so it stays out of history and
  `Referer`, which is the property the fragment was chosen for. The server accepts
  either channel.

  **The phone renders markdown itself** (`renderMarkdown` in `phone.html`).
  The transcript used to be `textContent` with `pre-wrap`, so every reply
  arrived as its own source: literal `###`, `**bold**` and ``` fences down a
  phone screen. The renderer is in the page rather than fetched from a CDN —
  the phone reaches this over the LAN with no internet guaranteed, and a
  fetched script would tell a third party when and from where someone reads
  their chats.

  Escaping happens **before** any markup is produced, and the only tags emitted
  are the ones the renderer writes; a code span's contents are parked before
  emphasis is applied, so `**` inside backticks stays two asterisks. Links are
  restricted to `http(s)` and `mailto` by scheme, since a `javascript:` URL is
  the one way model output could execute something.

  An unterminated fence renders as a code block rather than disappearing: that
  is the normal state of a streaming reply. Deltas re-render the whole
  accumulated text — a half-written fence is not a block until it closes — so
  the redraw is batched to one per animation frame. The user's own message
  stays verbatim, as on the desktop: a pasted file is input, not a document.

  Tested through `node` (`tests/phone_markdown.rs`), which is installed
  wherever `pi` is, since `pi` is a Node program; the suite skips loudly
  without it. It covers the escaping and the scheme check, not only the
  formatting.

  The stream opens with a `: open` SSE comment so the response headers are flushed
  before any event exists; a chat where nothing has happened yet otherwise produces no
  body chunk at all.

  The token is 192 bits from the OS RNG, compared in constant time, and never
  `Display` — only `Token(<redacted>)`, since `derive(Debug)` on anything holding one
  otherwise logs it. It travels in the URL **fragment**, which is never sent to the
  server, so it stays out of access logs and out of `Referer`; the phone reads it from
  `location.hash`, strips it from the address bar, and sends it as a bearer header. The
  panel prints the URL with the fragment removed, so a screenshot of it leaks nothing.
  Ten wrong guesses lock out for a minute; a missing token is not counted, since a
  browser's first request legitimately has none.

  **Who is connected is shown under the QR code** (`bridge/clients.rs`).
  "Anyone on this network with the link can read this chat" only means
  something if the user can also see whether anybody *is*: an exposed bridge
  with nobody on it and one with a phone in the next room otherwise look
  identical. The panel states the count — zero included — and one line per
  viewer: a short handle, the device class, the address, and how long it has
  been connected.

  A viewer is one live `/api/stream` connection, registered by a guard moved
  into the stream body, so it leaves the list exactly when hyper drops that
  body — a phone that sleeps or loses Wi-Fi needs no timeout, and a timeout
  would either forget a live viewer or keep a dead one.

  The handle is the address's last octet plus a per-bridge counter, not a
  fingerprint: it exists to name a row and to tell two phones (or the same
  phone reconnecting) apart, and it deliberately does not survive a
  reconnect. The device class comes from the User-Agent, which is
  self-reported and attacker-controlled, so it is matched against a short
  list and anything else is "Unknown device" rather than reaching the UI
  verbatim. Order matters in that matching: an iPad says "Macintosh" and
  every Android browser says "Linux".

  Polled every three seconds and repainted only when the list changes: the
  registry lives on the runtime and the panel on the GTK thread, a channel
  per connection is more machinery than a list that changes a few times an
  hour deserves, and rebuilding the details panel on a timer would fight the
  user scrolling it.

  `local_address()` finds the LAN address by asking the OS which source address would
  reach an off-link one (RFC 5737 TEST-NET-1, UDP, no packet sent). This avoids an
  interface-enumeration dependency and picks the interface that actually carries
  traffic — measured on this machine it returns the real LAN address rather than one of
  the `172.x` docker bridges. Link-local and IPv6 are not offered: the first means DHCP
  failed, the second is reachable beyond the LAN the user agreed to.

  `stop()` awaits the listener's release. Signalling alone leaves the port bound for a
  moment, and changing exposure re-binds the same port immediately — measured as
  `EADDRINUSE`, and covered by a test that fails when the await is removed.
- **Agent file changes**: when a run settles, a collapsed row in the transcript names
  the files it touched (`agent_changes.rs`, `pi-client`'s `git/`).

  **Not a git panel.** Managing a repository is a task of its own, with applications
  built for it; a chat client offering commit, push and `pull --rebase` beside a token
  counter is two applications in one window, and a destructive button in a place meant
  for reading. What belongs here is feedback about the run — the same kind of thing as
  the token counter — and that is an *event*, so it goes in the transcript rather than
  into standing state in a panel.

  Answered by comparing a working-tree snapshot taken at `agent_start` against one
  taken when the run settles. That is what makes it "what this run touched" rather than
  "what is uncommitted", which would fold the user's own work into a list headed
  *Agent changed*. Measured: a file the user had edited before the run appears in both
  snapshots and is correctly left out.

  Deliberately **under-reports**: a file already modified before the run and still
  modified after is not listed, since nothing about its status changed and claiming the
  agent touched it would be a guess. Over-reporting is the one way this could mislead.

  A list, not a diff — reading a diff is a task for a tool built for it. No row at all
  when nothing changed, rather than "0 files" after every answer to a question.

  Status comes from `git status --porcelain=v2`, run through the `git` binary rather
  than `git2`/`gix`: credentials, SSH agent, signing keys, hooks and `includeIf` are
  things real git already honours. `GIT_TERMINAL_PROMPT=0`, since a prompt from a GUI
  child hangs with nobody to answer it. 4ms on this repository.

- **Prompt chains**: a prepared sequence of prompts that run one after another in
  **one chat**, each step optionally on its own model (`pi-client`'s `chain/`,
  `chain_run.rs`, `ui/chain_dialog.rs`, the primary menu). Written while idle, run
  later — research on a cheap local model, design on a strong one, and so on.

  **Measured against pi 1.9.1 before any of it was built:** a `set_model` between
  two prompts of one session switches the model and the conversation carries
  across it. Step 2 on `anthropic/claude-haiku-4-5` recalled a code word given to
  step 1 on a local `llamacpp-qwen4-35b`, the switch took no retry and no
  compaction, and `get_available_thinking_levels` sequenced after it returned the
  *new* model's levels. That is the whole mechanism; the rest is bookkeeping.

  **One session, linear only.** Steps share the conversation, which is what lets
  step 2 say "based on step 1" with no plumbing and no `{{prev}}` substitution. No
  DAG, no branching, no parallel steps, no loops — each of those is a different
  feature wearing this one's clothes.

  A step's model is **optional**: "carry on with whatever this chat is using" is a
  real intention, and requiring one would break every chain the moment it ran on a
  machine with different providers. A model the chain already names is offered by
  the editor even when it is missing here, or opening the editor on the wrong
  machine would silently rewrite the step.

  **The editor's model list does not depend on a child being connected**
  (`model_check::offer_models`). Reported as "I cannot pick a model for the
  step": a chain is written from the primary menu, which is reachable with no
  project open, while `get_available_models` is answered by a *running child* —
  so until one connects the list is empty and the dropdown offers its single
  "Keep the current model" entry, which reads as broken rather than as an answer
  that has not arrived.

  Three sources, in order. A connected child's list is authoritative and nothing
  is merged into it. Failing that, the list the last connected child reported,
  kept in `state.toml` as `known_models` — the only source that can name pi's
  **built-in** models, since those never appear in `models.json`, so the file
  alone would offer the local providers and silently omit every Anthropic one.
  Failing that, `models.json` itself, which covers a fresh install where nothing
  has connected yet.

  `known_models` is written only when the answer has something in it: an empty
  list would otherwise erase a good one, and "the child has not said yet" is not
  evidence that the models are gone. It lives in `state.toml` rather than in
  configuration because it is a cache of something observed, not a setting. An
  unreadable `models.json` contributes nothing rather than an empty list
  presented as fact.

  **Models are checked before step 1**, not when the step is reached: pi answers a
  missing model by exiting at startup, so discovering it three steps in means the
  earlier steps have already been paid for. The message names the *step*, since
  one model can appear in several. An empty model list is not evidence that
  anything is missing — it means the list has not arrived yet — so it checks
  nothing rather than refusing to start.

  **A step is one `send_sequence`**, model first and prompt last. `send_sequence`
  waits for each response before sending the next, so this is what guarantees the
  prompt runs on the model the step asked for; sending the two separately would
  race and could run the step on the previous model.

  **Failure stops the chain and says where.** An abort is a failure, not a reason
  to move on: the answer was never finished, so the next step would build on
  nothing. The bar then offers Retry step, Skip step and Abandon — four separate
  outcomes rather than one control that changes meaning, since two of them lose
  work. Skipping is offered but never automatic: a chain whose step 2 was skipped
  produces a step 3 built on an answer that does not exist.

  **A chain owns the chat while it runs**, including while paused in review mode —
  the next step is going into this conversation. Anything typed meanwhile is
  **held and sent afterwards**, echoed into the transcript immediately so it does
  not appear to have been swallowed, and *not* echoed again on release. The
  self-test caught exactly that duplicate: `["STEP-ONE", "TYPED", "STEP-TWO",
  "TYPED"]`. Stopping the chain still releases what was held — stopping a chain is
  not a reason to drop the user's own sentence.

  **The chain's chat is checked before every step.** A chat can be switched
  mid-chain, and sending step 3 into whatever happens to be on screen would put
  the middle of one recipe into another conversation, so the chain stops and says
  so instead.

  The controls live in a bar above the composer, shown only while a chain is
  running: not in the transcript, where they would scroll out of reach just as the
  chain needs an answer, and not in the menu, where a paused chain would be
  waiting on something the user cannot see.

  **No new chat type**, deliberately. A chain is a *recipe*; the session is the
  result. Drafts, archiving, search and scroll position all key on chats, so a
  second kind would double that state space to gain nothing the library view does
  not already give.

  Stored in `$XDG_DATA_HOME/pig/chains.toml`, user-global like the project
  registry and never inside a project. Entries carry a ULID independent of the
  name, so renaming orphans nothing.

  **A step whose model cannot hold the conversation is held, not sent**
  (`chain_run::fits`). Context grows with every step, so this — not the switch —
  is the real failure case, and pi does nothing about it.

  **Measured against pi 1.9.1**, with a throwaway `HOME` and a `models.json`
  declaring the same local server twice, once with a deliberately small window.
  With 21,424 tokens of conversation against a 16,384 window:

  | step | result |
  |---|---|
  | `set_model` to the small model | `success: true` |
  | `get_session_stats` after it | `percent: 130.76` |
  | `prompt` | `success: true` |
  | `message_end` | `stopReason: length`, **empty text** |
  | `agent_settled` | `aborted: false` |

  No `compaction_start`, no error, nothing on stderr. So the run *looks* like a
  success and produces nothing, and the next step would build on an answer that
  does not exist — which is exactly the outcome a chain must not reach silently.
  Verified against a control on the same model with a small conversation, which
  answered normally, so the window is the cause rather than the model. (The
  control earned its place: the first attempt used `maxTokens` equal to the
  window, which produces the same empty-and-`length` result on a *fresh*
  session and would have been read as proof of something it did not show.)

  So the step is held before it is sent, and the bar offers **Compact first**,
  **Send anyway** and **Stop**. None of the three is taken on the user's behalf:
  sending produces nothing, and compaction summarises the very output the next
  step was written to build on. Only the user can weigh that.

  The check runs on **fresh** statistics. `get_session_stats` is asynchronous, so
  the step waits for the answer rather than deciding on the figure left over from
  the previous step — which is always smaller, and would wave through precisely
  the step that does not fit. It is passed the token count directly rather than
  reading `self.usage`, which holds only the *focused* project's figures.

  The threshold is 85% of the window, not 100%: the token count comes from the
  tokenizer of the model that just ran, and the next model counts the same text
  differently. The margin is for that error. An unknown count or an unknown
  window means *fits* — a missing figure is not evidence of overflow, and
  refusing on absent data would block every chain whose statistics have not
  arrived. A step that names no model is never checked, since it cannot change
  what the window is.

  Accepted limits that remain: cost is unbounded by design, since the user
  chooses the models; and a chain is only as good as its prompts, which PiG
  cannot judge and must not try to.

- **Token usage statistics**: per chat and per project, from `get_session_stats` and message usage.
- **Usage statistics**: aggregated across every session on disk, from the primary menu
  (`pi-client`'s `session/stats.rs`, `ui/stats_dialog.rs`, `stats_format.rs`). Per
  model: turns, fresh tokens in/out, cache reads, cost, mean turn duration, mean and
  peak context. Measured on a real directory: 66 files in 266ms, read off the UI
  thread.

  Read from the files rather than from a running child: most of the chats being
  summarised have no child and never will, and `get_session_stats` answers for one
  session at a time.

  **`cost` is an object, not a number** — a per-component breakdown with a `total`.
  Deserializing it as a float silently drops every price, which looks exactly like a
  free model. A local provider genuinely reports zero, so the two are otherwise
  indistinguishable.

  **Cache reads are counted apart from fresh input.** Measured over 3027 turns of one
  model: 6,340 fresh input tokens against 1.35 **billion** cache reads — 445k per turn,
  since each turn re-reads the whole conversation. Summing them makes "tokens in" a
  statement about context length rather than about what was sent, and the headline
  total went from a meaningless 1.9B to 5.5M once separated.

  Mean context averages only turns that *reported* one: a failed turn reports zero, and
  including those produces a figure no real turn ran with. The peak is shown beside it
  when meaningfully larger, since that is what decides whether a model's window is big
  enough. Unreadable records are counted and surfaced — a silent under-count reads as
  tokens that were never spent.

- **Compaction**: manual `compact` plus a `set_auto_compaction` toggle, paired with the
  context-usage indicator since compaction is the action that follows a full context.

  Measured against pi 1.6.1: Pi **refuses to compact a small session**, answering
  `success: false` with `"Nothing to compact (session too small)"` — still true after
  several turns and 21k tokens, because the threshold is a proportion of the context
  window, not an absolute count. That is an ordinary outcome and is reported as
  information, never as an error. A refusal still emits `compaction_start` and
  `compaction_end`, carrying the reason in `compaction_end.errorMessage`, so the events
  alone do not indicate success. Automatic (`threshold` / `overflow`) compactions happen
  without PiG asking, so the events are the only notice the user gets.

  The two scopes have different sources, deliberately: the open chat uses
  `get_session_stats` on its running child, which is the only source of
  `contextUsage`; per-project totals are summed from the session files on disk,
  because most of a project's chats have no child running and never will.

  `contextUsage.tokens` and `.percent` are `null` immediately after compaction until a
  fresh response supplies usage, and `contextUsage` is omitted entirely when no model or
  window is known. Both are rendered as *unknown* — never as `0%`, which would claim an
  empty context when the opposite just happened.
- **Slash commands**: composer input starting with `/` is classified against the project's
  `get_commands` registry before being sent (`pi-client`'s `rpc/commands.rs`).

  **Measured constraint (pi 1.6.1)** — see `docs/slash-commands.md` for the probe. Pi
  accepts three different things on the one `prompt` channel and gives the client no
  signal telling them apart afterwards:
  - **Extension commands** (`/mcp`) answer `disposition: "handled"`, start no run, and
    report through a fire-and-forget `notify`. They are the one class Pi **refuses to
    queue**: `steer` and `follow_up` both answer `Extension command "/x" cannot be
    queued`, so run-state routing alone breaks them mid-run. They go out as `prompt` with
    `streamingBehavior: steer`, which is accepted while idle too — one path, both states.
  - **Skills and prompt templates** are expanded server-side into a normal run, so they
    follow ordinary prompt/steer routing.
  - **Anything else is not rejected.** Pi forwards the literal text to the model, so
    `/compact` becomes a billed turn in which the model improvises instead of compaction
    happening. Forwarding one unchanged is the one behaviour that is silently wrong.
    PiG maps the TUI-only commands it implements itself (`/compact`, `/new`, `/clear`,
    `/export`, `/quit`) onto its own actions, and refuses the rest with the input kept
    for correction. Mapped commands activate the same `GAction` the menus do, so the two
    cannot diverge; since activating an unregistered name silently does nothing, the
    self-test checks every mapped name against the live action set.

  Command names may contain spaces (`/remote-pi daemon start`), so matching takes the
  longest registered name.

  An extension command's output is a `notify` whose id is unrelated to the `prompt`
  request id, and which arrives *before* the response, so correlation is positional:
  PiG marks a project as awaiting output at send time and attributes the next
  notification to it (`command_output.rs`), rendering it as a system turn in the
  transcript. The marker is deliberately not time-bounded — measured, a notify can
  arrive minutes later when the UI thread is saturated, so any useful timeout also
  discards real answers. Parsing `/mcp`'s text into the MCP panel must not consume the
  notification: a command the user typed is owed a visible answer.

  The converse also holds, and more strongly than it first appeared: **a
  notification nobody asked for is logged, not shown**. PiG sends `/mcp` on every
  connect; a freshly spawned child announces its servers unprompted; and any
  extension pi discovers talks over the same channel. Measured on a real machine:
  `remote-pi` is auto-discovered into **every** child PiG spawns — one per project,
  plus one per detached background run — and each announces joining a mesh,
  connecting to a public relay, and every pairing change afterwards. A window that
  silenced only a starting child left all of that as a stream of popups about
  something the user did not do, from projects they were not looking at.

  So routing is by *who asked*, not by *when it arrived*: a command the user typed
  claims the next notification, a command PiG issued for itself is consumed silently,
  and anything else is logged and left there. The one exception is `notifyType:
  "error"`, which still toasts — an extension reporting a failure is the case "never
  a silent swallow" exists for, while an extension narrating its progress is not. An
  extension that needs the user to *act* has `confirm`/`select`, which PiG renders as
  dialogs and which block the agent until answered.

  Note for anyone tempted to fix this by not loading discovered extensions: measured
  against pi 1.8.0, `--no-extensions` also disables the **built-in** ones. With it,
  `/mcp` is no longer handled at all — it starts a run and the literal text goes to
  the model — so the MCP panel and PiG's slash-command routing go with it. It is not
  a usable way to quieten one noisy package.

  Typing `/` offers completions from the registry (substring, case-insensitive, so
  multi-word names are reachable). A name matching nothing shows an explicit "no
  matching command" rather than hiding the popover, since a silent popover looks exactly
  like a valid command.
- **`@` file references**: typing `@` in the composer completes against the project's
  files and directories (`file_complete.rs`).

  **Measured constraint (pi 1.6.1):** `@file` is a CLI/TUI feature, not a protocol one.
  A prompt containing `@thing.txt` reaches the model **verbatim** over RPC — the file is
  neither read nor attached. So PiG resolves the reference itself.

  It inserts the **path**, not the contents: the agent has `read`, `grep` and `ls` and
  can take only the part it needs, whereas inlining spends context on the whole file
  before anyone knows which part matters. Directories are offered for the same reason.

  The scan skips `target`, `.git`, `node_modules` and similar. Measured in this
  repository: 21,269 files in total, 124 after filtering, scanned in 0.4ms — without
  the skip list the popover is unusable and the scan stalls the UI thread. The result
  is cached per project and invalidated when a chat is opened or a run settles, since
  that is when files have most likely just changed.

  `@` and `/` share one popover: only one kind of reference can be under the cursor,
  and two popovers over one entry would need a rule about which wins. Which list shows
  is decided by the cursor position, and the same rule decides what an accepted row
  inserts.
  **The composer is capped by a scroller, not by `height_request`.** A request is a
  *minimum*; a `GtkTextView`'s natural height is its whole content, so it grew past the
  cap regardless. Measured: a paste without newlines reached 1103px against a request
  of 76 — the composer swallowed the window up to the header bar — and text with many
  newlines reached 3638px against a request of 272.

  `buffer.line_count()` was the second half of the fault: it counts `\n`-separated
  lines, so a paste with none is one "line" however wide the window wraps it. The cap
  is now `max_content_height` on a scroller around the text view, with
  `propagate_natural_height` so a single line is still one line tall.

  **A long paste is staged as an attachment, not typed into the composer**
  (`Attachment::from_pasted_text`). Dropping a file's worth of text into the
  entry buries the message being written: the entry is capped at a few lines,
  so the only way to see what is in there is to scroll a one-line input, and
  the sentence the paste was meant to accompany scrolls out of sight. Staged
  as a chip it stays visible, stays removable, and reaches the model exactly
  as the inline text would have — `compose` puts it in the message body, and a
  test asserts that.

  The threshold is `long_text::is_long`, the same one the transcript folds at,
  so what is staged in the composer is precisely what would have been folded
  in the transcript. A short paste is still ordinary text at the cursor.

  The chip says `Pasted text · N chars, N lines` rather than a filename,
  because there is no file: two pastes in one message are ordinary, and
  `pasted-1` alone does not say which one is about to be removed. The tooltip
  carries the opening of the text for the same reason. Counted in characters,
  not bytes, like everything else the user reads here.

  It is described to the model as *pasted text*, never as an attached file:
  an agent told a file exists will try to read it, and the path does not
  exist. The fence is grown to outlast any backticks in the content, since
  pasted markdown usually contains some.

  **A pasted wall of text is folded in the transcript** (`long_text.rs`). A user
  message is echoed verbatim, so pasting a file buried the conversation under it. Over
  1200 characters *or* 20 lines, the turn shows an opening, a summary of what was left
  out (characters, lines, and size once it reaches a KB), and the whole text behind a
  collapsed expander. Only the **user's** text folds: an assistant reply is the thing
  being read, while a paste is input the model needs and the reader does not.

  The expander's body is built on first expansion. Laying the full text out up front
  measured 1.66s on the UI thread for a 108,000-character paste — the same stall,
  merely moved out of sight — against 210ms when deferred.

  Counted in characters, not bytes, so Czech and emoji are not folded early or cut
  mid-character, and the preview cuts on a line boundary when one is within reach:
  half a line of a stack trace reads as corruption.

- **Attachments**: any file type the user picks. Drag-and-drop onto the chat, clipboard paste,
  and a file picker.

  **Measured constraint (pi 1.6.1):** `prompt` / `steer` / `follow_up` carry `message`
  plus an `images` array of base64 `ImageContent`, and that is the *only* structured
  attachment channel — RPC explicitly rejects `@file` arguments, so the CLI's file syntax
  is unavailable. A non-image file therefore cannot be "attached" at all; PiG inlines it
  into the message as a fenced block (fence grown to outlast any backticks in the
  content), or references it by path when it is binary or over 128 KiB, so the agent can
  read only the part it needs with its own tools rather than having megabytes pasted into
  context.

  **A staged image shows a thumbnail, not a filename.** A pasted screenshot
  is always called `pasted-image.png`, so the name answers nothing about
  which one it is, and "did I attach the right picture?" was otherwise only
  answerable by removing it and doing it again. Drawn from the base64 payload
  already in the attachment rather than a second raw copy, which would double
  the memory of every screenshot for a 32px preview.

  A `GtkImage` with a `pixel-size`, **not** a `GtkPicture` with a size
  request: a request is a minimum and a picture's natural size is the image's
  own, so a 256px icon made the chip 256px tall and pushed the transcript off
  the window — the same mistake the composer's height cap was built from.

  The chip's label ellipsizes in the **middle** for a filename, where the
  extension is half the identity, and at the **end** for a paste, where the
  label is a sentence: measured, "Pasted text · 2…hars, 300 lines" hid
  exactly the number it exists to show.

  A **text-only model silently accepts images and ignores them** — no error anywhere in
  the stream (10 of 28 models on a test machine declare `input: ["text"]`). PiG therefore
  checks the model's declared `input` itself and, when images are unsupported, names them
  in the text and toasts instead of letting the attachment vanish.
- **Settings**: the `[defaults]` of `config.toml` — the model a new chat starts on, the
  approval mode it starts in, and finish notifications — edited from the primary menu
  (`settings_dialog.rs`). Global, not per-project: these are what a project inherits
  when it overrides nothing.

  **Project rules** (`project_rules_dialog.rs`, `agent_rules` in
  `projects.toml`) are the same thing for one project, and are **added to**
  the global rules rather than replacing them: measured against pi 1.8.0, two
  `--append-system-prompt` flags both reach the model — asked with one rule
  demanding "ALPHA" and another demanding "BETA", the reply contained both. So
  a project states what is true of that repository without restating what is
  true of all of them, and the dialog shows the global rules underneath so
  "on top of the global rules" is something the reader can see rather than be
  told.

  Saved on close rather than per keystroke — it is prose being composed, and a
  file write per letter is absurd — and re-read before writing, since anything
  else may have touched the registry while the dialog was open.

  **Agent rules** are free text appended to every project's system prompt, passed as
  `--append-system-prompt`. Measured against pi 1.6.1 in RPC mode — asked a question in
  English with "always reply in Czech" appended, the model answered in Czech — so the
  flag reaches the model rather than being CLI-only.

  Appended, never `--system-prompt`: replacing it discards pi's own coding-assistant
  prompt and with it the tool instructions the agent needs to work at all. Read at
  spawn, so it applies to the next child rather than a run in progress. Blank means no
  rules, not an empty instruction block.

  The model list comes from the open project's `get_available_models`, so it is what pi
  will actually accept; the currently configured value is always offered too, or a model
  from a provider that is unreachable right now would be silently dropped by opening the
  dialog and changing something else. "Pi's own default" is an explicit choice rather
  than a blank row, which would read as a failed load.

  Changes apply on selection, not behind a Save button — three independent preferences
  are not a form, and a dialog with no commit step cannot be dismissed with unsaved
  edits. Each write re-reads `config.toml` first, since applying one change must not
  undo another made a moment earlier.

  The approval default is re-synced to every project's policy file immediately: the
  bundled extension re-reads that on every call, so it takes effect in a run already in
  progress. The model is read by pi only at spawn, so that one waits for the next child
  — deliberately not forced with a restart, which would kill whatever is running.

  Note that saving rewrites `config.toml` through serde and so **drops comments**. Data
  is preserved (verified by round-tripping the real file); the comments are not. That is
  accepted because the file is PiG's own, unlike `mcp.json` and `models.json`, which are
  shared with pi and are therefore edited as raw JSON.

- **Model providers**: adding an OpenAI-compatible provider from the UI, reached from
  the primary menu — providers are global configuration, not a property of a project.

  **Measured constraints (pi 1.6.1):**
  - `models.json` is read **once, at child startup**. A provider added 4s after launch
    was still missing from `get_available_models` at 8s, so adding one restarts the
    project's child exactly as the MCP toggle does. (A probe that added it at 3s *did*
    see it — the child was still starting. Worth knowing before concluding the file is
    watched.)
  - A **malformed `models.json` does not stop pi**; it silently drops every custom
    provider. A broken file took the list from 27 models to the 18 built-in Anthropic
    ones with no error anywhere. Validation before writing is therefore load-bearing,
    and *reading* a malformed file is an error rather than an empty list — the latter
    would hide exactly that failure.
  - `apiKey` accepts `"$NAME"` (environment) and `"!command"` (command output), so the
    form offers the variable first: a literal key would sit in a plain-text file the Pi
    CLI also reads.

  Writes edit the raw JSON and are atomic, for the same reason as `mcp.json`: the typed
  view covers a fraction of the schema (`compat`, `samplingParams`, `cost.tiers`) and a
  typed round-trip would delete the rest. `models.json` is backed up before the first
  write.

  The form can test a provider before committing to it: a `GET {baseUrl}/models`,
  which tells "wrong URL" apart from "wrong key" without spending tokens or depending
  on a model id. This matters because the write is followed by a child restart, so
  without it a typo surfaces only at the next prompt, after the connection has already
  been torn down and rebuilt. Verified against real endpoints: a reachable one reports
  its model count, a missing key reports 401, and a dead port reports the OS error
  rather than reqwest's category ("client error (Connect)"), which required walking to
  the innermost cause.

  `$NAME` keys are resolved for the test; `!command` keys are not — running a command
  to fill in a form nobody has submitted is a side effect the user did not ask for, so
  the test then only proves the endpoint is reachable.

  Editing merges rather than replaces, at both levels. A provider entry carries
  `compat`, `headers` and `authHeader`; a *model* entry carries `maxTokens`,
  `samplingParams`, `cost` and `thinkingLevelMap`. Rebuilding either from the typed
  view deletes all of it — measured on a real provider, where an edit that changed
  nothing about a model still dropped `maxTokens: 16384`.

  A provider cannot be renamed through an edit. The id is half of every
  `provider/model` reference, and those live in three places: each project's entry in
  `projects.toml`, PiG's own `config.toml` default, and pi's `settings.json`.

  Removal checks all three and **refuses** while anything still points at the provider.
  Refusing rather than warning, because pi resolves a dangling `provider/model`
  silently: the user would discover it as a run on the wrong model rather than as an
  error.
- **MCP servers**: configured through Pi settings and surfaced in the PiG UI. MCP is a built-in
  Pi extension in CLI mode, so no client-side MCP implementation is written.

  **Measured scope correction (pi 1.6.1)** — see `docs/mcp-feasibility.md` for the probe.
  "Surfaced in the PiG UI" is only partly achievable over RPC:
  - There is no `get_mcp_servers` command. `/mcp` *is* reachable via `prompt`, but it
    answers with a fire-and-forget `notify` containing one human-readable line per
    server (`"everything: connected, 17 tools (codemode)"`). That is the only
    machine-readable server state RPC exposes.
  - `login`, `logout` and `reconnect` are reachable as `/mcp <verb> <server>`.
    There is no `enable`/`disable` **verb**: `/mcp enable|disable|toggle|on <server>`
    all answer with the same usage string listing only those three.
  - Enabling and disabling is nevertheless implemented, just not over RPC. The
    `enabled` flag in `mcp.json` is what pi reads, and writing it works both ways
    (measured: no flag → `connected, 17 tools`; `enabled: false` → `disabled`;
    `enabled: true` → `connected` again). This is the same mechanism other MCP
    managers use. Exposure changes remain TUI-only.

    The toggle lives in the details sidebar next to each server, not behind "Manage
    servers…": it is what that panel is opened for.

    **The row says the configured flag first, the live state second**
    (`ServerState::describe`). `label()` alone answers half the question: a server
    switched off in `mcp.json` is never started, so pi reports it as `disabled`, and
    a server that is on but broken can read much the same. All three then showed as
    "Disabled" beside a switch — reported as *"I cannot see the MCP servers"*, when
    in fact all three were listed and all three had been switched off from this very
    panel, which only the log could tell. So a disabled server reads `Off in
    mcp.json — not started`, one enabled but absent from the running child reads
    `On — not in this session yet` (the flag is read at startup), and a failure
    carries its reason rather than the word "Failed" and a trip to the log.

    **The section is shown even when the list is empty.** Hiding it made "no servers
    configured", "no project open" and "the panel has stopped working" identical on
    screen; the empty row now says which, and names the file to add them to.

    Two consequences. The flag is read at **startup**, so PiG restarts the project's
    child after writing it — automatically, with the switch and the connection
    indicator showing the outcome, so no toast repeats what is already on screen. And `mcp.json` is the one
    file outside PiG's XDG directories that it writes (see Storage), so the edit is
    surgical: the raw JSON is modified through `serde_json::Value`, never round-tripped
    through PiG's typed struct, which would silently drop `env`, `headers`, `timeout`
    and anything else pi or another tool put there. Written atomically (temp + rename).
  - MCP *tools*, unlike servers, are fully structured via `pi.getAllTools()`, including
    real `annotations` (built-ins declare none). Server identity is recoverable from the
    `mcp__<server>__<tool>` naming rule.
  - A project-level `.pi/mcp.json` is ignored until the project is trusted. PiG resolves
    trust before spawning (see Project trust below), so a trusted project's servers do
    appear.

  v1 therefore reads the documented `mcp.json` files for the server list, overlays live
  state parsed from the `/mcp` notify text (a parse failure means "state unknown", never
  an error), and offers Reconnect / Sign in / Sign out over RPC plus an enable/disable
  toggle that edits `mcp.json` and restarts the child. Exposure is out of scope until Pi
  exposes it over RPC. The notify text is never parsed for anything load-bearing.

### Search, shortcuts and filtering

- **Transcript search** (`search.rs`, `ui/chat_view.rs`). Ctrl+F over the whole
  `Conversation`, not the widgets: only `VISIBLE_TURNS` are built, so most of a long
  chat exists nowhere on screen to be found. A hit is a **turn index**, and the view
  anchors its window around it — `rebuild` takes an anchor rather than always showing
  the tail, and the elision note grows a trailing "N later messages not shown" for the
  side that is now hidden.

  That anchor exposed two faults in `rebuild`: it iterated `turns[first..]` rather than
  the window, which would have built the whole remainder once anchored mid-history,
  and the elision note was always placed at the top regardless of which side it
  described.

  The scroll to a match is **deferred and retried**, not done immediately. Straight
  after a rebuild the rows have no allocation, so `compute_bounds` yields nothing and
  the scroll silently does not happen — which is exactly what "it does not take me to
  the match" looks like. An idle callback is not enough either: it can run several
  times before the layout pass, so four attempts all saw an unallocated widget and the
  scroll happened in two runs out of three. A 16ms timeout with ten attempts is stable
  across repeated runs; the self-test asserts the matched row is inside the *viewport*,
  not merely inside the window, and fails deterministically with the retry removed.

  Matches are **highlighted** in the rendered window, not only counted. Applied
  through Pango attributes on the parsed markup rather than by searching the markup
  string: a query like `span` would otherwise match inside a tag name and corrupt the
  rendering, and attribute positions have to refer to the label's plain text. Reasoning
  and tool output get the same treatment through a separate plain-label path, since
  their `text()` is not markup and the offsets differ.

  The **current** match is drawn in a stronger colour than the rest. Stepping between
  two matches already inside the window needs no scroll — the view is already there —
  so without a distinct mark the control changes nothing on screen and looks broken
  even though it worked. The rule is a free function (`search::is_current`), and the
  self-test asserts exactly one span is drawn as current (`current_marks`), which
  reports 0 with the marking removed.

  Pango attribute indices are **bytes**, not characters — measured, the needle in
  "příliš žluťoučký" starts at character 7 and byte 10, so a character offset shifts the
  mark three characters along. The self-test asserts the highlighted range *slices to
  the needle* in the rendered label, which is the only way to catch that from a test; a
  count of labels carrying attributes reported success throughout, because the
  attributes were set and merely pointed at the wrong characters.

  Offsets are counted in **characters**, converted per-character rather than by
  searching a lowercased copy: `İ` lowercases to two characters, so a byte or
  lowered-string offset lands off by one in exactly the text this application is full
  of. Ctrl+G steps to the next match, wrapping at the end — a dead "next" reads as the
  search having failed.

- **Keyboard shortcuts.** `Ctrl+F`/`G`, `Ctrl+N`, `Ctrl+U`, `Ctrl+,`, `Ctrl+.` (abort),
  `Ctrl+Q`, and a shortcuts window on `Ctrl+?`. The self-test asserts every action the
  window advertises both exists and has a binding, since a help panel that drifts from
  the bindings is worse than none. Escape aborts the run, but as a key controller
  rather than an accelerator: an accelerator would fire while a dialog was open and
  kill a run the user was not looking at, and Escape also belongs to the search bar and
  the completion popover.

- **Find in all chats** (`pi-client`'s `session/find.rs`, `ui/find_dialog.rs`,
  `Ctrl+Shift+F`). Ctrl+F answers "where in this chat"; this answers the
  question before it — *which chat was it?* — which was otherwise unanswerable
  except by opening chats one at a time.

  Read from the session files, not from running children: most chats have no
  child and never will. Measured on the real store: 103 files in 175ms, which
  is why it runs on the runtime and not on the UI thread.

  **Only text blocks are searched.** Matching inside a tool call's arguments
  would return every chat where an agent happened to pass the word as a
  parameter — machinery, not conversation.

  Five hits are kept per chat but all of them are counted, so a row says "5 of
  112": the list is for choosing a chat, and the transcript's own search takes
  over once it is open. Opening a result re-runs *that* search rather than
  scrolling to an index, so "go to that word" has one implementation — the one
  that already anchors the window, highlights every match and copes with only
  `VISIBLE_TURNS` being built.

  A file that cannot be read or decodes to nothing is counted as unreadable
  and reported: "no results" and "I could not look" are different answers, and
  only one of them means the text is not there. The snippet is the matching
  *line*, centred on the match — cut from the start of a long line it usually
  does not contain the word that made it a result.

  A prompt rather than a live-as-you-type field: each keystroke would re-read
  every file in the store. It opens pre-filled with whatever is in the
  transcript's search bar, since having just failed to find something there is
  the usual reason for widening.

- **Sidebar filtering** (`sidebar_filter.rs`). A search entry over the projects and
  chats already listed. Rows are **hidden, not removed**: row indices are how callbacks
  map a click back to its project or chat, and a filtered list would shift every index
  past the first hidden row. Fields are matched separately rather than concatenated, so
  a query cannot match across a field boundary.

- **Renaming chats** already existed (`set_session_name`, sequenced after a
  `switch_session` because it applies to whatever session the child is on). It was
  listed as a gap on the strength of the code not mentioning it; the note is gone.

- **Copying the answer** and **continuing a truncated reply**: the copy affordance
  appears only on a turn that actually carries text (`Turn::has_answer`), so a turn of
  pure reasoning or tool calls offers none — those are machinery, and offering to copy
  them invites pasting scaffolding into a document. What it copies is the text blocks
  only, not the reasoning around them. A turn
  whose `stopReason` is `Length` offers "Continue", which submits through the ordinary
  submit path so it is steered or queued by the same rules as anything typed.

### Next milestone

`docs/milestone-1.1.md` holds the proposed 1.1 list, with the check that
established each gap is real ("`rg draft` → nothing") recorded beside it, so a
reader can tell "not built" from "not found". Proposed, not committed, and
nothing in it is started.

### Considered, not yet built

Gaps noticed while building the rest, ordered by how often a user meets them rather
than by how interesting they are. Recorded so the reasoning does not have to be
reconstructed.

Nothing outstanding beyond the deliberate rejections below.

**Deliberately not planned.** A visual thread/branch tree — `fork` and `clone` already
exist and a tree is complexity on top. Custom themes — GNOME has one, and respecting
it is a feature. Anything further with git — the panel was removed for reasons that
have not changed (see *Agent file changes*), and a diff viewer in the transcript walks
straight back toward it.

### Post-v1

- **Plugin ecosystem**: no public plugin API in v1. Keep the boundary clean — UI panes, tool
  renderers and session sources behind Rust traits — so a plugin host can be added later without
  restructuring.

## Releasing

`docs/releasing.md` is the checklist: the version lives in four places, the
Flatpak sources are generated from `Cargo.lock` and go stale silently, and the
AppStream screenshots are rendered from the widget tree by
`scripts/screenshots.sh` against a throwaway HOME, so no real conversation is
published. Tagging and publishing are deliberately not scripted.

**Which `pi` was measured** is `version::TESTED` in `pi-client`, currently
**1.8.0**. Checked once at startup through the same argv prefix a child gets (so
inside Flatpak it asks the host's `pi`) and reported when it differs — not
enforced, since a newer `pi` usually works and refusing to start would be worse
than the risk. Unreadable output is `Unknown`, never treated as fine: that would
make everything look verified when nothing was checked. Bump `TESTED` only
together with re-vendored `docs/pi-rpc/` and re-verified behaviour.

**It is reported in About, not as a toast** (`ui/about_dialog.rs`). A toast
fired on every launch whether or not anything was wrong with the run about to
happen, and was gone seconds before it became useful — which is when chats start
behaving oddly and "what am I actually running?" is finally asked. About is
where anyone looks for that, and it is also where the version, author, licence
and a copyable debug block belong. A version worth warning about is put at the
*top* of the Details page, since a warning under a paragraph of description is
unread for the second time.

Notes elsewhere in this document still say "measured against pi 1.6.1", which is
where each measurement was first taken; they are not rewritten, because a date
on evidence is part of the evidence. Re-verified against 1.8.0 when `TESTED` was
bumped: the whole `live_pi` suite, `set_thinking_level` still answering
`success: true` for a level it does not support (`"banana"`), and `new_session`
during a run still ending it (`agent_settled { aborted: true }`, 0.05s later).

## Packaging

### Flatpak

- `scripts/flatpak-install.sh` rebuilds and installs it; run it after a change,
  not only before a release. The sandbox is a different environment (XDG
  directories under `~/.var/app`, a `flatpak-spawn` hop per child, no `/tmp`),
  and the `--filesystem=xdg-state/pig` bug — which flatpak rejects outright —
  survived an entire release preparation because nothing ever built the
  manifest. The first install seeds the sandbox's `config.toml`,
  `projects.toml` and `state.toml` from the native build's and never overwrites
  them again: the two copies diverge as soon as both are used. Sessions are not
  copied, because they live in `~/.pi` and are shared.
- Runtime: `org.gnome.Platform` (current stable).
- `pi` runs on the **host**, spawned via `flatpak-spawn --host -- pi --mode rpc ...`
  (declared permission: `--talk-name=org.freedesktop.Flatpak`). PiG does not bundle Node
  or Pi. Consequence, accepted deliberately: the agent and its tools execute unsandboxed
  with the user's own `~/.pi` configuration, credentials and MCP servers — identical to
  running `pi` in a terminal. The sandbox protects nothing about agent execution; it only
  scopes the GTK client.
- Mechanism: `flatpak-spawn --host` as a literal subprocess (same `tokio::process::Command`
  code path as the non-Flatpak case; only the argv gains a `flatpak-spawn --host --`
  prefix). Not the raw `org.freedesktop.Flatpak` D-Bus portal directly, and not the
  separate `host-spawn` project — `flatpak-spawn` ships in every Flatpak runtime image,
  needs no extra dependency, and forwards stdio transparently across the extra process
  hop.
- **The sandbox has no network unless asked for.** `--share=network` is not
  implied by anything else: without it `/proc/net/route` inside the sandbox is
  empty, so `local_address()` — which asks the OS which source address would
  reach an off-link one — finds nothing and the phone bridge reports that there
  is no LAN address, while the loopback bridge binds a socket nothing off this
  machine could reach anyway. Measured both ways: empty route table before,
  eleven routes after, and a listener bound inside the sandbox answered a
  `curl` from the host over the LAN address. Note what it does *not* grant: the
  agent's own network access is the host's, since `pi` runs there.
- **The environment does not cross `flatpak-spawn`.** Measured: a variable
  exported in the sandbox and read back with
  `flatpak-spawn --host -- sh -c 'echo $VAR'` comes out empty, while
  `flatpak-spawn --host --env=VAR=… --` works. `Command::env` therefore set
  variables on `flatpak-spawn` itself and nowhere else, which silently dropped
  `PIG_POLICY_FILE`: the bundled extension found no policy document, fell back
  to asking, and the composer's approval mode appeared to do nothing in the
  Flatpak build while working in the native one. `SpawnConfig::argv` now emits
  the environment as `--env=` arguments ahead of the `--`.
- Sandbox detection: check for `/.flatpak-info` (the standard detection file Flatpak
  creates inside the sandbox) once at startup, cached; prefix spawn calls with
  `flatpak-spawn --host --` only when it's present, so the same `pi-client` code runs
  unmodified on the Arch build.
- Locating `pi` on the host: default is a bare `pi` on the host's `PATH` as resolved by
  `flatpak-spawn --host` (matches whatever the user's terminal already resolves, zero
  configuration). `config.toml`'s `[defaults]` may set an explicit `pi_binary` path to
  override this for non-standard installs; this override is config-file-only in v1, not
  exposed in the GTK preferences UI.
- Failure mode: `pi` not found on the host is a connection-level error (see Error
  handling & logging's severity mapping) — a persistent banner naming the exact command
  that was attempted, not a silent hang or generic crash.

### Arch

- In-repo `PKGBUILD` for a native build linking the system GTK4/libadwaita; `pi` is a runtime
  dependency resolved from `PATH`.

### Icons

- **Install the PNGs, never the SVG.** `data/icons/dev.radim91.PiG.svg` is the source;
  `data/icons/regenerate.sh` renders it to the sizes that actually ship. librsvg 2.63
  stopped shipping a gdk-pixbuf loader, so a shell that rasterises icons through
  gdk-pixbuf cannot draw an SVG — and hicolor's `scalable` outranks every pixel size, so
  merely *having* one installed makes the icon blank even with correct PNGs beside it.
  Measured on GNOME 51: deleting the SVG is what made the icon appear.
- The window also needs `glib::set_prgname(APP_ID)`. On Wayland GTK derives the surface's
  `app_id` from the program name, not from `application_id`, so without it the shell
  looks for `pig.desktop` and cannot match `dev.radim91.PiG.desktop`. Confirmed from the
  wire: `xdg_toplevel.set_app_id("dev.radim91.PiG")`.

## Conventions

- Never write to `~/.pi/agent/sessions/` directly — including deleting files there. See
  Sessions for why chat deletion is archiving instead.
- `export_html` must always be sent with an explicit `outputPath`. Without one Pi writes
  `pi-session-<timestamp>_<id>.html` into the child's cwd, which is the user's project
  directory — measured against pi 1.6.1, and contrary to "PiG writes no files into the
  project".
- Never parse Pi stdout with a generic line reader.
- Every long-running operation is cancellable from the UI. `abort` ends the whole run;
  `abort_bash` interrupts just the running shell command and is the only per-tool
  interrupt pi exposes, so the two are separate controls rather than one button that
  changes meaning.
- A child's event pump carries the generation it was spawned with, and the host drops
  messages from a retired generation. Restarting a project otherwise races: the old
  child's orderly `Exited` lands *after* its replacement is up and marks the live
  project dead (measured while adding the MCP toggle — the new child was running and
  the UI showed `Dead(Exited)`).
- A command must be able to reach the child while another is still in flight. The
  transport serializes only its own stdin write and correlates responses by id;
  wrapping it in an outer mutex reintroduces head-of-line blocking and makes
  `abort_bash` unreachable, since the lock holder is the `bash` it exists to interrupt
  (measured: the abort waited out the command's full 20s).
- A write that fails because the child's pipe is gone is reported as
  `Disconnected`, not as a raw `Io(BrokenPipe)`. Callers branch on
  `Disconnected`, and the two outcomes are the same event seen from either side
  of a race: a child that exits *before* the write gives `BrokenPipe`, one that
  exits *after* it gives `Disconnected`. Leaving both made
  `pending_request_errors_when_child_exits` fail intermittently rather than
  never — which is what a timing-dependent error type looks like from the
  outside.
- Errors from Pi (`success: false`, process exit, malformed record) surface as user-visible,
  actionable messages — never a silent swallow. See Error handling & logging for the
  mechanism (event bus, severity mapping).
