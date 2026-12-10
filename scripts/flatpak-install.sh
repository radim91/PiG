#!/usr/bin/env bash
#
# Rebuild and install the Flatpak into the user installation.
#
# Running the Flatpak as the daily driver rather than the `cargo` binary is
# what keeps packaging honest: the sandbox is a different environment — XDG
# directories under ~/.var/app, a `flatpak-spawn` hop on every pi child, no
# access to /tmp — and that difference is exactly where packaging bugs live.
# The `--filesystem=xdg-state/pig` bug sat in the manifest through an entire
# release preparation because nothing ever built it.
#
# Must run from packaging/flatpak: flatpak-builder refuses a build directory on
# a different filesystem from its state dir.
#
# Usage: scripts/flatpak-install.sh [--clean]
set -euo pipefail

cd "$(dirname "$0")/../packaging/flatpak"

args=(--user --install --force-clean)
# `--ccache`-less incremental builds reuse the cargo target dir inside the
# build tree; `--clean` throws that away when a dependency change confuses it.
if [ "${1:-}" = "--clean" ]; then
    rm -rf .flatpak-builder build-dir
fi

flatpak-builder "${args[@]}" build-dir dev.radim91.PiG.yml

# Flatpak sets the XDG variables itself, so the sandboxed app looks in
# ~/.var/app/<id>/ and starts with an empty project registry — the same
# machine, the same user, no projects. Seed it from the native build's
# configuration the first time, and never overwrite afterwards: the two copies
# diverge as soon as both are used, and silently replacing the one in use would
# lose whatever was done there.
#
# Sessions are not copied and do not need to be: those live in ~/.pi, which the
# sandbox has access to, so chats are shared between the two builds and with
# the Pi terminal UI.
app=~/.var/app/dev.radim91.PiG
seed() {
    local from="$1" to="$2"
    [ -f "$from" ] || return 0
    [ -f "$to" ] && return 0
    mkdir -p "$(dirname "$to")"
    cp "$from" "$to"
    echo "seeded $(basename "$to") from the native build"
}
seed "${XDG_CONFIG_HOME:-$HOME/.config}/pig/config.toml" "$app/config/pig/config.toml"
seed "${XDG_DATA_HOME:-$HOME/.local/share}/pig/projects.toml" "$app/data/pig/projects.toml"
seed "${XDG_STATE_HOME:-$HOME/.local/state}/pig/state.toml" "$app/.local/state/pig/state.toml"

# The sandbox is a different environment, and the two Flatpak-only faults
# found so far — a `--filesystem=` flatpak rejects outright, and the
# environment not crossing `flatpak-spawn` — were invisible to every test
# that runs outside it. `--selftest` runs the UI self-test *inside* the
# installed app, against the fake agent, so that class of bug is caught by
# a command rather than by a user.
if [ "${1:-}" = "--selftest" ] || [ "${2:-}" = "--selftest" ]; then
    echo
    echo "running the self-test inside the sandbox"
    exec "$(dirname "$0")/selftest-flatpak.sh"
fi

echo
echo "installed: $(flatpak --user info dev.radim91.PiG 2>/dev/null | sed -n '2p;3p' | tr '\n' ' ')"
echo "run with:  pig        (wrapper in ~/.local/bin)"
echo "       or:  flatpak run dev.radim91.PiG"
