# pi-client test fixtures

Recorded, sanitized artefacts from real `pi` runs. Per AGENTS.md § Testing these
are checked in and **re-captured in the same commit that bumps the vendored
snapshot under `docs/pi-rpc/`**.

- Captured from `pi --version`: **1.6.1**

## `transcripts/` — RPC stdout streams

Full `pi --mode rpc` sessions captured from an actual run, replayed through
`JsonlDecoder` + `decode_inbound` by `tests/replay.rs`.

| File | Covers |
|---|---|
| `stream-tool-run.jsonl` | `set_model` → `prompt` → `text_start`/`text_delta`/`text_end`, `toolcall_start`/`toolcall_delta`/`toolcall_end`, `tool_execution_*`, `message_end`, `agent_end`, `agent_settled` |
| `retry-run.jsonl` | A run that hit provider retries: `auto_retry_start`/`auto_retry_end`, repeated `agent_start`/`agent_end` before a single `agent_settled`, `entry_appended` |
| `download-progress.jsonl` | A model running `wget` against a throttled server: `tool_execution_update` carrying **cumulative** partial output, which is what `download_progress.rs` parses. Captured from pi **1.9.1** |

`download-progress.jsonl` keeps every twelfth `tool_execution_update` of the 63 the
real run emitted, and drops `message_update` entirely; nothing else about the kept
records is edited. It was captured under a Czech locale **on purpose** — wget reports
its rate as `18,9K`, with a comma, and the parser must not depend on an English
locale. `the_real_download_was_recorded_in_a_localized_shell` fails if that is ever
normalized away.

## `sessions/` — on-disk session files (JSONL v3)

| File | Covers |
|---|---|
| `linear.jsonl` | A plain session: header, `model_change`, `thinking_level_change`, system/user/assistant messages |
| `forked-child.jsonl` | The file `fork` creates: header carries `parentSession`, and the forked entry keeps its original id |
| `branched.jsonl` | **In-file branching** — two children share one `parentId`, the structurally tricky case |

`branched.jsonl` is derived from `linear.jsonl` by re-parenting real entries, because
Pi's `fork` command writes a *new file* rather than branching in place; the entry
shapes are still byte-for-byte pi-generated.

## Sanitization

Captured records are passed through a scrubber that:

- replaces the capturing user's home path with `/home/user`,
- rewrites the capture directory to `/fixtures/sessions`,
- elides system-prompt `sections` / `toolsAdded` bodies (kept as stubs) so the
  fixtures stay small and do not pin unrelated prompt text.

Nothing else is edited: framing, ids, parent links, usage numbers and event
ordering are exactly as `pi` emitted them.
