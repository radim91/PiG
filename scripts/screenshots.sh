#!/usr/bin/env bash
#
# Render the AppStream screenshots from a throwaway environment.
#
# Flathub requires screenshots, and a screenshot taken by hand is out of date
# the moment the layout changes. These are rendered from the real widget tree
# by the self-test (`PIG_SELFTEST_SCREENSHOTS`), against a HOME that contains
# nothing but a fabricated demo project — so no real conversation, path or
# model name of the author's ends up in a published image.
#
# Usage: scripts/screenshots.sh [output-dir]   (default: data/screenshots)
set -euo pipefail

cd "$(dirname "$0")/.."
out=$(cd "${1:-data/screenshots}" 2>/dev/null && pwd || { mkdir -p "${1:-data/screenshots}"; cd "${1:-data/screenshots}"; pwd; })

sandbox=$(mktemp -d /tmp/pig-demo-home.XXXXXX)
demo="$sandbox/Projects/aurora"
[ -n "${PIG_KEEP_DEMO:-}" ] || trap 'rm -rf "$sandbox"' EXIT

mkdir -p "$demo/src"
cat >"$demo/src/main.rs" <<'RS'
fn main() {
    println!("aurora");
}
RS
(cd "$demo" && git init -q && git add -A && git -c user.email=demo@example.com -c user.name=Demo commit -qm "initial")

# PiG's own configuration: one project, nothing else.
mkdir -p "$sandbox/.config/pig" "$sandbox/.local/share/pig" "$sandbox/.local/state/pig"
cat >"$sandbox/.config/pig/config.toml" <<'TOML'
schema_version = 1

[defaults]
permission_policy = "ask"
notify_on_finish = false
archive_after_days = 0

[logging]
level = "warn"
TOML

cat >"$sandbox/.local/share/pig/projects.toml" <<TOML
schema_version = 1

[[projects]]
id = "01DEMO0000000000000000001"
path = "$demo"
display_name = "aurora"
created_at = "2026-01-15T10:00:00Z"
accent = "teal"
archived_chats = []
TOML

cat >"$sandbox/.local/state/pig/state.toml" <<'TOML'
schema_version = 1

[window]
width = 1400
height = 900
maximized = false
TOML

# Pi's side: a trusted project (so no trust dialog) and a fabricated session.
sessions="$sandbox/.pi/agent/sessions/--${demo#/}--"
sessions="${sessions//\//-}"
sessions="$sandbox/.pi/agent/sessions/$(python3 - "$demo" <<'PY'
import sys
p = sys.argv[1].lstrip("/")
for ch in "/\\:":
    p = p.replace(ch, "-")
print(f"--{p}--")
PY
)"
mkdir -p "$sessions" "$sandbox/.pi/agent"
python3 - "$demo" "$sandbox/.pi/agent/trust.json" <<'PY'
import json, sys
json.dump({sys.argv[1]: True}, open(sys.argv[2], "w"))
PY

python3 - "$sessions" <<'PY'
import json, pathlib, sys, time

out = pathlib.Path(sys.argv[1])
model, provider = "claude-sonnet-4-5", "anthropic"


def usage(i, o):
    return {
        "input": i, "output": o, "cacheRead": 0, "cacheWrite": 0,
        "totalTokens": i + o,
        "cost": {"input": 0.0, "output": 0.0, "cacheRead": 0.0,
                 "cacheWrite": 0.0, "total": 0.0},
    }


def write(name, title, turns, when):
    path = out / name
    lines = [{"type": "session", "version": 3, "id": name.split("_")[1][:-6],
              "timestamp": when, "cwd": sys.argv[1], "name": title}]
    parent = None
    for n, (role, content) in enumerate(turns):
        entry = {"type": "message", "id": f"m{n}", "parentId": parent,
                 "timestamp": when, "message": {"role": role, "timestamp": n}}
        if role == "user":
            entry["message"]["content"] = content
        else:
            entry["message"].update({
                "content": content, "provider": provider, "model": model,
                "stopReason": "stop", "usage": usage(1200, 340)})
        lines.append(entry)
        parent = f"m{n}"
    path.write_text("\n".join(json.dumps(x) for x in lines) + "\n")


write(
    "2026-02-03T09-12-00-000Z_01demo000000000000000000a.jsonl",
    "Render loop frame pacing",
    [
        ("user", "The render loop in PiG stutters every few seconds. Where should I look first?"),
        ("assistant", [{"type": "text", "text": "Three candidates, cheapest to check first:\n\n1. **A blocking call on the UI thread.** Anything that waits on I/O inside a signal handler shows up exactly as a periodic stutter.\n2. **Per-frame allocation** in the draw path.\n3. **Compositor back-pressure** \u2014 rarer, and it would affect every window, not just this one.\n\nStart with the first: grep for `block_on` outside tests.\n\n```rust\n// Blocking the main context aborts rather than merely stalling:\nruntime.handle().spawn(server.stop());\n```"}]),
        ("user", "Found one in the bridge start path. It awaits the listener's release."),
        ("assistant", [{"type": "text", "text": "That is the one. Move both the stop and the bind onto the runtime as a single task \u2014 the ordering still matters, because the replacement binds the same port \u2014 and hand the outcome back over a channel."},
                       {"type": "toolCall", "id": "t1", "name": "edit",
                        "arguments": {"path": "src/bridge.rs", "edits": [{"oldText": "block_on", "newText": "spawn"}]}}]),
    ],
    "2026-02-03T09:12:00.000Z",
)

write(
    "2026-02-02T14-40-00-000Z_01demo000000000000000000b.jsonl",
    "Session file format notes",
    [
        ("user", "Summarise how session files are laid out."),
        ("assistant", [{"type": "text", "text": "A session is JSONL: a header record, then one record per entry, linked by `id` and `parentId`. Branching is in-file, so a fork is a second child of the same parent rather than a new document."}]),
    ],
    "2026-02-02T14:40:00.000Z",
)

write(
    "2026-01-28T08-05-00-000Z_01demo000000000000000000c.jsonl",
    "Packaging checklist",
    [
        ("user", "What is left before tagging?"),
        ("assistant", [{"type": "text", "text": "Licence text, screenshots, the version bump, and one real build of each package."}]),
    ],
    "2026-01-28T08:05:00.000Z",
)
PY

echo "demo HOME: $sandbox"
cargo build --release -p pig

# Xwayland or Wayland both work: the capture goes through GTK's own renderer.
env HOME="$sandbox" \
    XDG_CONFIG_HOME="$sandbox/.config" \
    XDG_DATA_HOME="$sandbox/.local/share" \
    XDG_STATE_HOME="$sandbox/.local/state" \
    PIG_SELFTEST=1 PIG_SELFTEST_FAST=1 \
    PIG_SELFTEST_SCREENSHOTS="$out" \
    ./target/release/pig 2>&1 | grep -E "SELFTEST: (screenshot|opening|chat\(s\))" || true

ls -l "$out"
