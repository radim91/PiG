# Milestone 1.1

Status: **everything is done**, 5 included — it turned out to be reachable
without a local server after all, because the fix was to stop treating
*leaving a chat* as contention at all. The queue behaviour against a real
single-slot server is still worth confirming when one is available.

Previously: **everything except 5 is done** — composer drafts, send-again, find
in all chats, per-project rules, attachment thumbnails, the self-test as a
real CI gate, and a Flatpak variant of it. 5 waits on a single-slot local
server being available to verify against: its whole point is behaviour that
can only be shown with one.

**Theme: nothing you typed or started gets lost, and you can find it again.**

That theme is not chosen in the abstract — it is what the first month of real
use produced. Three detach/resume bugs, two Flatpak-only faults, a lagging
panel toggle and a paste that buried the composer were all the same kind of
failure: work or input that existed and then was not where the user left it.

Each item below was checked against the code rather than assumed missing; the
check is recorded with it, so a reader can tell "not built" from "not found".

## Worth doing, in the order a user meets them

### 1. Composer drafts, per chat — done

`rg draft crates/pig/src` → nothing. Type half a message, click another chat,
it is gone. Chat switching is constant now that background runs work, so this
is met often.

Store beside `last_chat_id` and `sidebar_scroll` in `state.toml`, which churn
at the same rate and are already the home for exactly this kind of volatile,
UI-owned state.

This is the last place PiG silently drops user input, which is why it is first
despite being small.

### 2. Resend a failed message — done

`fail_run` writes the reason onto the turn in five call sites, which is right.
But the text then exists only in the transcript, and the user retypes it.

The turn already holds its own text; "Try again" beside the reason is a button
and a call to the ordinary submit path, so it is steered or queued by the same
rules as anything typed. The dead-child case is the common one, and it is
exactly when retyping is most annoying.

### 3. Search across chats, not only within one — done

`search.rs` works over one `Conversation`. "Which chat was it where I fixed
the Pango offsets?" is unanswerable today except by opening chats one at a
time.

The `SummaryCache` work already built the fast path over every session file; a
grep across them with hits grouped by chat is the natural next use of it. Read
off the UI thread, like the usage statistics, since this touches every file in
the store.

**The one I would put first if frequency alone decided.**

### 4. Per-project agent rules — done

`agent_rules` exists only in `config.toml`'s `[defaults]` — global. Rules that
suit a Rust repository are wrong for a notes directory.

`projects.toml` already carries per-project model, thinking level and
permission policy; this is the same shape, inherited the same way, and reaches
pi through the same `--append-system-prompt` at spawn.

### 5. Queue instead of abort against a single-slot local server — done

`concurrency.rs` currently ends the second run and says why. That was the
honest minimum once llama.cpp was measured evicting the older request
(`selected slot by LRU`, then an empty answer with `finish_reason: length`).

The better answer is to hold the second run until the slot frees: there is one
user of that server, so the work is not in conflict, only serialized. Relevant
precisely to the eGPU/qwen setup where the measurement was taken.

Open question before building: where the waiting run lives, and what the UI
says while it waits — "queued behind another project" has to be visibly
different from "running", or it looks like the stall this was meant to avoid.

### 6. Attachment chips that show what they are — done

The paste chip says `Pasted text · N chars, N lines`; an image chip still says
`pasted-image.png`. A thumbnail makes "did I attach the right screenshot?"
answerable without removing it and doing it again.

## Worth doing, not user-facing

### 7. Make the self-test a real CI gate — done

It is `continue-on-error` in CI because there is no `pi` there. A small fake
`pi --mode rpc` — handshake plus a canned transcript — would turn the whole
click-path into a gate rather than a courtesy.

Every chat bug reported in the first month was in that path, and every one was
found by a person running the self-test by hand.

### 8. A Flatpak variant of the self-test — done

Both Flatpak-only bugs were invisible to every test we have:

- `--filesystem=xdg-state/pig`, which flatpak rejects outright, so the manifest
  had never produced an app;
- the environment not crossing `flatpak-spawn`, which silently dropped
  `PIG_POLICY_FILE` and made the approval mode do nothing.

Running the existing self-test inside the sandbox from `flatpak-install.sh`
would have caught both in seconds.

## Deliberately not in 1.1

- **Flathub submission.** A month of daily use first; the list above will
  change what gets submitted.
- **Write access from the phone.** A bridge that can send prompts can run
  `bash` as the user. If it ever happens it is its own milestone with its own
  consent design, not a line item in this one.
- **Anything git.** The reasoning in AGENTS.md § Agent file changes has not
  changed.
- **A command palette.** Tempting and fashionable, but the sidebar filter plus
  Recent already answers "get me to that chat" once (3) exists.

## Two shapes for the milestone

- **Small and tight:** 1, 2, 4 — an afternoon each, all of them "do not lose
  what the user did".
- **Felt:** 3 on its own is what you would notice every day.
