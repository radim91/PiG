#!/usr/bin/env bash
#
# Everything that must pass before a commit is called good.
#
# The self-test is the only thing that drives the real widgets against a real
# `pi`, and every chat bug reported so far was found by a human running it by
# hand rather than by CI. It is therefore part of this script, not an optional
# extra — but it needs a display, so it is skipped with a loud message rather
# than failing on a machine that has none.
#
# Usage: scripts/check.sh [--fast|--full]
#   --fast (default)  self-test without the model round trip (~10s)
#   --full            self-test including a real prompt (~5min)
set -uo pipefail

cd "$(dirname "$0")/.."

mode="${1:---fast}"
failed=()

step() {
    local name="$1"
    shift
    printf '\n\033[1m==> %s\033[0m\n' "$name"
    if "$@"; then
        printf '\033[32mok\033[0m: %s\n' "$name"
    else
        printf '\033[31mFAILED\033[0m: %s\n' "$name"
        failed+=("$name")
    fi
}

step "cargo fmt --check" cargo fmt --all -- --check
# No lint is excused, `dead_code` included: a helper only its own test calls
# is either production code that lost its caller or a test fixture, and both
# want saying out loud. Test-only helpers carry `#[cfg(test)]`.
step "cargo clippy" cargo clippy --all-targets -- -D warnings
step "cargo test" cargo test --workspace

# Integration tests against a real `pi`. They skip themselves when it is not
# installed, so this is not conditional here.
step "live pi" cargo test -p pi-client --test live_pi -- --test-threads=1

selftest() {
    local env_extra=()
    [ "$mode" = "--fast" ] && env_extra=(PIG_SELFTEST_FAST=1)

    local runner=()
    if [ -z "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
        if command -v xvfb-run >/dev/null; then
            runner=(xvfb-run -a)
        else
            printf '\033[33mskipped\033[0m: no display and no xvfb-run\n'
            return 0
        fi
    fi

    local log
    log=$(mktemp)
    # The self-test reports by printing; a crash shows as a panic line, and an
    # abort inside a GLib future does not unwind, so the exit status alone is
    # not enough to judge it by.
    env PIG_SELFTEST=1 "${env_extra[@]}" "${runner[@]}" \
        cargo run --release -p pig >"$log" 2>&1
    local status=$?

    grep -E '^SELFTEST:' "$log" || true

    if grep -q 'panicked at' "$log"; then
        printf '\033[31mpanic in the self-test:\033[0m\n'
        grep -A3 'panicked at' "$log" | head -20
        rm -f "$log"
        return 1
    fi
    rm -f "$log"
    return $status
}

# The same self-test against a throwaway HOME and a fake agent. This is the
# one that can run anywhere — no real `pi`, no real chats — which is what
# makes it a gate rather than a courtesy.
sandboxed() {
    local args=()
    [ "$mode" = "--fast" ] && args=(PIG_SELFTEST_FAST=1)
    scripts/selftest-sandbox.sh "${args[@]}" >/dev/null
}

step "self-test, sandboxed" sandboxed

step "self-test ($mode)" selftest

printf '\n'
if [ ${#failed[@]} -eq 0 ]; then
    printf '\033[32mall checks passed\033[0m\n'
    exit 0
fi
printf '\033[31mfailed:\033[0m %s\n' "${failed[*]}"
exit 1
