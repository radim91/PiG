#!/usr/bin/env bash
#
# Run the UI self-test against a throwaway HOME and a fake `pi`.
#
# The self-test drives the real widgets, and every chat bug reported so far
# was in that path — but it needed a real agent, so CI could only run it
# `continue-on-error`, which is a courtesy rather than a gate. With
# `scripts/fake-pi.py` standing in, it is a gate.
#
# Against a throwaway HOME for the same reason the screenshots are: this
# opens projects, writes state and would otherwise archive, rename and
# prompt against the author's real chats.
#
# Usage: scripts/selftest-sandbox.sh [extra PIG_SELFTEST_* vars...]
set -uo pipefail

cd "$(dirname "$0")/.."
repo=$(pwd)

sandbox=$(mktemp -d /tmp/pig-selftest-home.XXXXXX)
demo="$sandbox/Projects/sandbox"
[ -n "${PIG_KEEP_SANDBOX:-}" ] || trap 'rm -rf "$sandbox"' EXIT

mkdir -p "$demo/src" "$sandbox/.config/pig" "$sandbox/.local/share/pig" \
         "$sandbox/.local/state/pig" "$sandbox/.pi/agent"
printf 'fn main() {}\n' >"$demo/src/main.rs"
(cd "$demo" && git init -q && git add -A &&
    git -c user.email=t@example.com -c user.name=T commit -qm initial)

cat >"$sandbox/.config/pig/config.toml" <<TOML
schema_version = 1

[defaults]
permission_policy = "allow_project"
notify_on_finish = false
archive_after_days = 0
# The stand-in agent. Config-file-only by design, which is exactly what makes
# this possible without a flag.
pi_binary = "$repo/scripts/fake-pi.py"

[logging]
level = "info"
TOML

cat >"$sandbox/.local/share/pig/projects.toml" <<TOML
schema_version = 1

[[projects]]
id = "01SELFTEST000000000000001"
path = "$demo"
display_name = "sandbox"
created_at = "2026-01-15T10:00:00Z"
TOML

# Pi owns session storage, so the sandbox needs one chat to open. Written
# here rather than by the fake agent: the chat list is read from these files
# before any child is spawned.
sessions="$sandbox/.pi/agent/sessions/$(python3 - "$demo" <<'PY'
import sys
p = sys.argv[1].lstrip("/")
for ch in "/\\:":
    p = p.replace(ch, "-")
print(f"--{p}--")
PY
)"
mkdir -p "$sessions"
python3 - "$sessions" <<'PY'
import json, pathlib, sys

out = pathlib.Path(sys.argv[1])
for name, title, text in [
    ("2026-02-03T09-12-00-000Z_01selftest00000000000000a.jsonl", "First chat", "hello from the sandbox"),
    ("2026-02-02T09-12-00-000Z_01selftest00000000000000b.jsonl", "Second chat", "pango offsets are bytes"),
]:
    lines = [
        {"type": "session", "version": 3, "id": name.split("_")[1][:-6],
         "timestamp": "2026-02-03T09:12:00.000Z", "cwd": str(out), "name": title},
        {"type": "message", "id": "m0", "parentId": None, "timestamp": "t",
         "message": {"role": "user", "content": text, "timestamp": 1}},
        {"type": "message", "id": "m1", "parentId": "m0", "timestamp": "t",
         "message": {"role": "assistant",
                     "content": [{"type": "text", "text": "A reply about " + text}],
                     "provider": "fake", "model": "fake-small", "stopReason": "stop",
                     "usage": {"input": 10, "output": 4, "cacheRead": 0, "cacheWrite": 0,
                               "totalTokens": 14,
                               "cost": {"input": 0, "output": 0, "cacheRead": 0,
                                        "cacheWrite": 0, "total": 0}},
                     "timestamp": 2}},
    ]
    (out / name).write_text("\n".join(json.dumps(x) for x in lines) + "\n")
PY

cargo build --release -p pig || exit 1

runner=()
if [ -z "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
    if command -v xvfb-run >/dev/null; then
        runner=(xvfb-run -a)
    else
        printf '\033[33mskipped\033[0m: no display and no xvfb-run\n'
        exit 0
    fi
fi

log=$(mktemp)
env HOME="$sandbox" \
    XDG_CONFIG_HOME="$sandbox/.config" \
    XDG_DATA_HOME="$sandbox/.local/share" \
    XDG_STATE_HOME="$sandbox/.local/state" \
    PIG_SELFTEST=1 \
    "$@" \
    "${runner[@]}" ./target/release/pig >"$log" 2>&1
status=$?

grep -E '^SELFTEST:' "$log"

# A panic inside a GLib future does not unwind, so the exit status alone
# proves nothing.
if grep -q 'panicked at' "$log"; then
    printf '\033[31mpanic in the self-test:\033[0m\n'
    grep -A3 'panicked at' "$log" | head -20
    rm -f "$log"
    exit 1
fi

# The run has to have got as far as a connected project; a self-test that
# quits at "no projects registered" passes while testing nothing.
if ! grep -q 'SELFTEST: connection view = Chat' "$log"; then
    printf '\033[31mthe sandbox never connected:\033[0m\n'
    tail -30 "$log"
    rm -f "$log"
    exit 1
fi

rm -f "$log"
exit $status
