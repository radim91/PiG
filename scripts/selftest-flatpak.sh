#!/usr/bin/env bash
#
# Run the UI self-test inside the installed Flatpak.
#
# Both Flatpak-only faults found so far were invisible to every test that
# runs outside the sandbox:
#
#   - `--filesystem=xdg-state/pig`, which flatpak rejects outright, so the
#     manifest had never produced an app at all;
#   - the environment not crossing `flatpak-spawn`, which silently dropped
#     `PIG_POLICY_FILE` and made the approval mode do nothing.
#
# Both would have been caught here in seconds. Uses the same fake agent as
# `selftest-sandbox.sh`, reached on the *host* through `flatpak-spawn`,
# which is the hop being tested.
set -uo pipefail

cd "$(dirname "$0")/.."
repo=$(pwd)

if ! flatpak --user info dev.radim91.PiG >/dev/null 2>&1; then
    echo "dev.radim91.PiG is not installed; run scripts/flatpak-install.sh first" >&2
    exit 1
fi

# Flatpak redirects the XDG variables itself and ignores `--env` for them,
# so the app's own configuration directory is the only place to put this.
app=~/.var/app/dev.radim91.PiG
config="$app/config/pig/config.toml"
data="$app/data/pig/projects.toml"
state="$app/.local/state/pig/state.toml"

backup=$(mktemp -d /tmp/pig-flatpak-selftest.XXXXXX)
for f in "$config" "$data" "$state"; do
    [ -f "$f" ] && cp "$f" "$backup/$(basename "$f")"
done
restore() {
    # The real configuration is put back whatever happens: this runs against
    # the installed app, which is the one the user also uses.
    for f in "$config" "$data" "$state"; do
        name=$(basename "$f")
        if [ -f "$backup/$name" ]; then
            cp "$backup/$name" "$f"
        else
            rm -f "$f"
        fi
    done
    rm -rf "$backup" "$sandbox"
}
sandbox=$(mktemp -d /tmp/pig-flatpak-home.XXXXXX)
trap restore EXIT

demo="$sandbox/project"
mkdir -p "$demo" "$(dirname "$config")" "$(dirname "$data")" "$(dirname "$state")"
printf 'fn main() {}\n' >"$demo/main.rs"

cat >"$config" <<TOML
schema_version = 1

[defaults]
permission_policy = "allow_project"
notify_on_finish = false
archive_after_days = 0
pi_binary = "$repo/scripts/fake-pi.py"

[logging]
level = "info"
TOML

cat >"$data" <<TOML
schema_version = 1

[[projects]]
id = "01FLATPAKSELFTEST0000001"
path = "$demo"
display_name = "flatpak-sandbox"
created_at = "2026-01-15T10:00:00Z"
TOML

sessions="$HOME/.pi/agent/sessions/$(python3 - "$demo" <<'PY'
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
lines = [
    {"type": "session", "version": 3, "id": "01flatpak00000000000000a",
     "timestamp": "2026-02-03T09:12:00.000Z", "cwd": str(out), "name": "Sandbox chat"},
    {"type": "message", "id": "m0", "parentId": None, "timestamp": "t",
     "message": {"role": "user", "content": "hello from the flatpak sandbox", "timestamp": 1}},
]
(out / "2026-02-03T09-12-00-000Z_01flatpak00000000000000a.jsonl").write_text(
    "\n".join(json.dumps(x) for x in lines) + "\n"
)
PY

log=$(mktemp)
flatpak run --filesystem=/tmp \
    --env=PIG_SELFTEST=1 --env=PIG_SELFTEST_FAST=1 \
    dev.radim91.PiG >"$log" 2>&1
status=$?

grep -E '^SELFTEST:' "$log"

fail() {
    printf '\033[31m%s\033[0m\n' "$1"
    tail -40 "$log"
    rm -f "$log"
    exit 1
}

grep -q 'panicked at' "$log" && fail "panic in the sandboxed self-test"
grep -q 'SELFTEST: connection view = Chat' "$log" ||
    fail "the sandboxed app never reached a connected project"
# The hop being tested: `pi` has to be started on the host, with PiG's
# environment carried across as `--env=` arguments.
grep -q 'flatpak-spawn --host' "$log" ||
    fail "the child was not spawned through flatpak-spawn"
grep -q 'env=PIG_POLICY_FILE=' "$log" ||
    fail "PIG_POLICY_FILE did not cross flatpak-spawn"

printf '\033[32mok\033[0m: self-test passed inside the Flatpak sandbox\n'
rm -f "$log"
exit $status
