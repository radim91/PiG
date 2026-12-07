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

`cargo-sources.json` is checked in, so an offline build works straight away.
Regenerate it in the same commit that changes `Cargo.lock`:

```bash
curl -LO https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/master/cargo/flatpak-cargo-generator.py
python3 -m venv /tmp/fcg
/tmp/fcg/bin/pip install 'aiohttp>=3.9.5' 'PyYAML>=6.0.2' 'tomlkit>=0.13.3'
/tmp/fcg/bin/python flatpak-cargo-generator.py ../../Cargo.lock -o cargo-sources.json
```

The generator needs **`tomlkit`**, not `toml`; its inline script metadata is
authoritative if these pins drift.

Then build:

```bash
flatpak-builder --user --install --force-clean build dev.radim91.PiG.yml
```

A full build was last verified against `org.gnome.Platform//51` with
`org.freedesktop.Sdk.Extension.rust-stable`, including launching the installed
app: it stages the permission extension into
`~/.var/app/dev.radim91.PiG/.local/state/pig/`, spawns `flatpak-spawn --host --
pi --mode rpc -e <that path>`, and reaches a chat view with the host's models.

Note that flatpak sets the XDG variables itself, so configuration lives under
`~/.var/app/dev.radim91.PiG/{config,data}/pig/` rather than in `~/.config` —
passing `--env=XDG_CONFIG_HOME` to `flatpak run` does not change that.

## Validating without flatpak-builder

A full `flatpak-builder` run needs `org.gnome.Sdk` and the Rust SDK extension
(several GB). The parts most likely to break can be checked without them:

- **Offline vendoring.** Materialize `cargo-sources.json` into a scratch tree
  the way flatpak-builder would (each `archive` at its `dest`, each `inline`
  written out), set `CARGO_HOME` to that tree's `cargo/`, and run
  `cargo --offline build --release --package pig`. This is what proves the
  generated sources are complete; it was verified for this manifest.
- **The sandbox code path.** `PIG_FORCE_FLATPAK=1` makes PiG take the Flatpak
  branch outside a sandbox, since `/.flatpak-info` cannot be created on a
  normal system. Use it to confirm the extension is staged into the
  host-visible state directory and that the spawn command gains the
  `flatpak-spawn --host --` prefix.
- **Install layout.** Run the manifest's `install` commands into a scratch
  prefix and launch the resulting binary; it should resolve its bundled
  extension from `<prefix>/share/pig/`.

## Runtime version

`runtime-version` tracks the current stable `org.gnome.Platform`. PiG's crate
feature gates (`gtk4/v4_12`, `libadwaita/v1_7`) must stay at or below what that
runtime provides.
