# Flatpak packaging

## Why `pi` runs on the host

PiG bundles neither Node nor Pi. The agent is launched with
`flatpak-spawn --host -- pi --mode rpc …`, which requires
`--talk-name=org.freedesktop.Flatpak`.

This is a deliberate trade-off (AGENTS.md § Packaging): the agent and its tools
execute **unsandboxed**, with the user's own `~/.pi` configuration, credentials
and MCP servers — exactly as if `pi` were started from a terminal. The sandbox
protects nothing about agent execution; it only scopes the GTK client.

`flatpak-spawn` is used rather than the raw `org.freedesktop.Flatpak` D-Bus
portal or the separate `host-spawn` project because it ships in every Flatpak
runtime image, needs no extra dependency, and forwards stdio transparently
across the extra process hop.

Sandbox detection is a single cached check for `/.flatpak-info` at startup; the
same `pi-client` code runs unmodified on the Arch build, which simply gets an
empty argv prefix.

## Building

Vendored Cargo sources must be generated before an offline build:

```bash
# once: fetch the generator
curl -LO https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
pip install --user aiohttp toml

python3 flatpak-cargo-generator.py ../../Cargo.lock -o cargo-sources.json
flatpak-builder --user --install --force-clean build dev.radim91.PiG.yml
```

Regenerate `cargo-sources.json` in the same commit that changes `Cargo.lock`.

## Runtime version

`runtime-version` tracks the current stable `org.gnome.Platform`. PiG's crate
feature gates (`gtk4/v4_12`, `libadwaita/v1_7`) must stay at or below what that
runtime provides.
