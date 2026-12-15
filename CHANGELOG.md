# Changelog

Notable changes, newest first. Dates are release dates; the reasoning behind
each decision lives in `AGENTS.md` and in the commit that made it.

## Unreleased

### Prompt chains

- A chain is a prepared sequence of prompts that run one after another in
  one chat, each step optionally on its own model — research on a cheap
  local model, design on a strong one. Written from the primary menu's
  **Prompt Chains…**, saved in `chains.toml`, run into the open chat.
- Steps share the conversation, so a step can refer to what the step
  before it produced. Linear only: no branching, no parallel steps.
- A step may leave the model alone, so a chain still runs on a machine
  with different providers. Models are checked before the first step, and
  a missing one names the step rather than only the model.
- A failed or aborted step stops the chain and offers Retry, Skip or
  Abandon. Review mode pauses after every step instead of running on.
- Anything typed while a chain is running is held and sent once it
  finishes, rather than landing between two steps.
- The chain editor offers a model list even with no project connected.
  It used to come only from a running child, so composing a chain before
  opening a project left one unusable "Keep the current model" entry.
- A step whose model cannot hold the conversation is **held before it is
  sent**, naming both numbers, and offers Compact first / Send anyway /
  Stop. Measured against pi 1.9.1: such a step is otherwise accepted in
  full and answers with an empty message while reporting success, so the
  next step would build on an answer that does not exist.

### Menus

- The primary menu is grouped into four sections instead of fifteen flat
  items: start something, look across everything, configure, about.
- Chat actions moved to a `⋮` menu on the chat's own row — Rename, Fork,
  Duplicate, Export and Archive, where the chat is rather than acting on
  whichever one happened to be open.
- Compacting the context moved next to the context figure in the details
  panel, which is where you find out that it is full.
- **Keyboard Shortcuts** is now in the menu. The window already existed on
  `Ctrl+?`, but nothing revealed it.

### Chat

- A download running inside a tool call now shows a progress bar on its
  collapsed row, with the percentage and whatever the downloader reports
  beside it — a transfer rate, an ETA, or the git phase. `wget`,
  `curl --progress-bar`, `curl`'s default meter and `git --progress` are
  read; anything else shows no bar rather than a guessed one.

  `tqdm` is read too, which covers Hugging Face downloads through
  `huggingface_hub` and `pip`. Its percent-then-bar signature identifies
  itself, so it is trusted whatever command produced it — a bare percentage
  from an unrecognised command is still refused.

  `curl -s`, `git clone` without `--progress`, and the `hf download` command
  print nothing to parse, so they stay invisible; none can be told apart
  from a fast command.

## 1.0.0

First stable release. PiG drives real `pi --mode rpc` children and renders real
Pi sessions; nothing about the agent is reimplemented.

### Projects and chats

- Project registry, one child per project, chats switched on that child.
- Sessions created in the Pi terminal UI appear here and stay resumable in both
  directions; PiG never writes to the session store.
- A chat left while it is working keeps running on a child of its own, and
  returning to it restores both its output and its run state. Not done when the
  provider is a single-slot local server, where a second concurrent request
  evicts the first.
- Chats untouched for ten days are archived automatically — hidden from the
  sidebar, file untouched, still listed in the archive dialog and in the Pi TUI.
  `archive_after_days = 0` turns it off.
- Fork, clone, rename, archive, export, and a recent-chats list across projects.

### Chat

- Streaming text, reasoning blocks, collapsible tool calls with their output,
  queueing while a run is active (and taking the queue back), abort, and
  `abort_bash` as a separate control.
- Syntax-highlighted code blocks, 75 bundled languages plus GDScript and TOML.
- Pasted walls of text are folded behind a summary; only the user's own text,
  never a reply.
- A file-changing tool call shows `+added −removed` on its collapsed row,
  computed from the call's arguments rather than from disk.
- When a run settles, a row names the files it touched, by comparing working
  tree snapshots taken at the start and the end of the run.

### Models and providers

- Per-chat model and thinking-level switching, including turning reasoning off.
  Levels are validated against the current model before being sent, because pi
  accepts any level and silently falls back to `off`.
- A model that no longer resolves falls back to the default rather than letting
  the child exit at startup with nothing on screen to explain it.
- OpenAI-compatible providers can be added, edited and removed from the UI, with
  a connection test that distinguishes a wrong URL from a wrong key. Removal is
  refused while any project, PiG's own default or pi's settings still reference
  the provider.

### Permissions and trust

- A bundled Pi extension is the enforcement point: pi itself does not ask before
  running a tool. Ask / Auto / Deny from the composer, per-tool and per-pattern
  rules, decisions scoped to one call, the session, or the project.
- Project trust is resolved before spawning and written back to pi's own
  `trust.json`, so a decision made in either application is honoured by both.

### Finding things

- Transcript search over the whole conversation, not just the rendered window,
  with every match highlighted and the current one drawn differently.
- Sidebar filtering, `@` file references, and slash commands classified against
  the project's own registry — pi forwards an unknown `/command` to the model as
  literal text, which is the one failure that is silently wrong.

### Reporting

- Token usage per chat and per project, and an aggregate across every session on
  disk, with cache reads counted apart from fresh input.
- Desktop notification when a run finishes while it is not being watched.
- A read-only phone bridge, reached by QR code, binding loopback until a second
  explicit consent exposes it to the network.

### Infrastructure

- `pi --version` is checked at startup and reported in the About dialog, which
  also carries the version, author, licence and a copyable debug block.
  Measured against pi 1.8.0.
- `scripts/check.sh` runs formatting, clippy with no lint excused, the test
  suites, the live-`pi` integration tests and the UI self-test as one gate.
- Flatpak and Arch packaging, with AppStream metadata and screenshots rendered
  from the real widget tree.

## 0.1.0 — 2026-12-01

Initial development release.
