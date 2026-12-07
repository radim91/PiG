# Releasing

The steps that are easy to forget, in the order they have to happen. Each one
exists because skipping it produces a release that looks fine and is wrong:
a stale `cargo-sources.json` makes the Flatpak build fail for a user and nobody
else, and a version left behind in one of the four places it lives makes the
package manager and the software centre disagree about what is installed.

## 1. Decide the version

`MAJOR.MINOR.PATCH`. A behavioural change to how PiG drives `pi` is a minor at
least: the whole design rests on measured behaviour of a specific `pi`, and a
user who upgrades expects to be told what moved.

## 2. Re-vendor Pi's docs if `pi` moved

```bash
pi --version                       # what is installed
grep -n 'TESTED' crates/pi-client/src/project/version.rs
```

If the installed `pi` is newer than `TESTED` and the release is meant to support
it: re-run the probes under `docs/`, re-vendor `docs/pi-rpc/` (see its README),
re-capture the transcript fixtures under `crates/pi-client/tests/fixtures/`, and
bump `TESTED` — in the same commit, so the claim and the evidence move together.
Leaving `TESTED` behind is not a bug; it is a statement that the newer release
has not been verified, which is what the startup warning says.

## 3. Bump the version in all four places

```bash
Cargo.toml                                 # workspace.package.version
PKGBUILD                                   # pkgver (and reset pkgrel=1)
data/dev.radim91.PiG.metainfo.xml          # a new <release> entry, newest first
CHANGELOG.md                               # a new section
cargo build                                # refresh Cargo.lock's own version
```

```bash
grep -rn "$OLD_VERSION" --include='*.toml' --include='*.xml' PKGBUILD . \
    --exclude-dir=target | grep -v Cargo.lock
```

## 4. Refresh the generated artefacts

```bash
scripts/screenshots.sh          # AppStream screenshots, from a throwaway HOME
```

If `Cargo.lock` changed, regenerate the Flatpak sources in the **same** commit
(see `packaging/flatpak/README.md` for the generator's pins):

```bash
cd packaging/flatpak
/tmp/fcg/bin/python flatpak-cargo-generator.py ../../Cargo.lock -o cargo-sources.json
```

The screenshot URLs in the metainfo point at the tag being released, so
`appstreamcli validate` reports `screenshot-image-not-found` until the tag is
pushed. That warning is expected before the tag and must be gone after it.

## 5. Check

```bash
scripts/check.sh --full         # includes a real model round trip
appstreamcli validate data/dev.radim91.PiG.metainfo.xml
desktop-file-validate data/dev.radim91.PiG.desktop
```

Then the two things CI cannot do, because they need a display, a `pi` and
several GB of SDK:

The Flatpak build must be run from inside `packaging/flatpak/`: flatpak-builder
refuses a target directory on a different filesystem from its state dir, so a
`/tmp` build directory fails before it starts.

```bash
cd packaging/flatpak
flatpak-builder --user --install --force-clean build-dir dev.radim91.PiG.yml

# Without it, at minimum prove the generated sources are complete:
#   materialize cargo-sources.json into a scratch tree, point CARGO_HOME at it,
#   and `cargo --offline build --release -p pig`
#   (packaging/flatpak/README.md § Validating without flatpak-builder)

# Arch:
makepkg -si
```

`finish-args` is validated only at the very end of the build, by
`flatpak build-finish` — an invalid `--filesystem=` is not caught by anything
earlier, and was not caught by the offline-vendoring check either. Do not skip
this step on the strength of the sources building.

Launch the installed build once, from the desktop file rather than the terminal:
that is the path that proves `glib::set_prgname` and the icon are right, and
neither shows up in a `cargo run`.

## 6. Tag and publish

```bash
git tag -a v1.0.0 -m "PiG 1.0.0"
git push --follow-tags
```

After the tag is pushed, re-run `appstreamcli validate` — the screenshot URLs
resolve only once the tag exists, and a software centre showing a blank card is
the failure this catches.

## What is deliberately not automated

Tagging, pushing and publishing. A release is the one action with no undo on the
far side of it — a yanked tag is already in somebody's checkout — and the check
that matters most is a person opening the installed build and using it.
