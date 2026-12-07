# Maintainer: Radim (radim91) <https://github.com/radim91>
pkgname=pig
pkgver=1.0.0
pkgrel=1
pkgdesc="Native GNOME/GTK front end for the Pi coding agent"
arch=('x86_64' 'aarch64')
url="https://github.com/radim91/PiG"
license=('GPL-3.0-or-later')
# pi is resolved from PATH at runtime; PiG does not bundle Node or Pi.
# Every package here owns a library the binary links directly (checked with
# `readelf -d`); glib2 and pango arrive transitively through gtk4 but are
# declared because they are direct NEEDED entries.
depends=('gtk4' 'libadwaita' 'glib2' 'pango' 'glibc' 'gcc-libs')
makedepends=('cargo')
optdepends=('pi: the coding agent PiG drives (required to do anything useful)')
options=('!lto')
source=()

prepare() {
    cd "$startdir"
    export RUSTUP_TOOLCHAIN=stable
    cargo fetch --locked --target "$(rustc -vV | sed -n 's/host: //p')"
}

build() {
    cd "$startdir"
    export RUSTUP_TOOLCHAIN=stable
    export CARGO_TARGET_DIR=target
    cargo build --frozen --release --package pig
}

check() {
    cd "$startdir"
    export RUSTUP_TOOLCHAIN=stable
    # The live_pi suite needs a real `pi` binary and is skipped without one.
    cargo test --frozen --release --workspace
}

package() {
    cd "$startdir"
    install -Dm0755 "target/release/pig" "$pkgdir/usr/bin/pig"
    # The permission gate is loaded into every pi child; without it tool calls
    # would run unapproved.
    install -Dm0644 "extension/pig-permissions.ts" \
        "$pkgdir/usr/share/pig/pig-permissions.ts"
    install -Dm0644 "data/dev.radim91.PiG.desktop" \
        "$pkgdir/usr/share/applications/dev.radim91.PiG.desktop"
    install -Dm0644 "data/dev.radim91.PiG.metainfo.xml" \
        "$pkgdir/usr/share/metainfo/dev.radim91.PiG.metainfo.xml"
    # Rasters only, no SVG. librsvg 2.63 stopped shipping a gdk-pixbuf loader,
    # so a shell that rasterises icons through gdk-pixbuf cannot draw an SVG at
    # all — and `scalable` outranks every pixel size, so merely *having* one in
    # hicolor makes the icon come out blank even when the PNGs beside it are
    # fine. Measured: removing the SVG is what made the icon appear.
    #
    # The SVG stays in data/icons as the source the PNGs are generated from.
    for size in 16 24 32 48 64 128 256; do
        install -Dm0644 "data/icons/${size}x${size}/dev.radim91.PiG.png" \
            "$pkgdir/usr/share/icons/hicolor/${size}x${size}/apps/dev.radim91.PiG.png"
    done
    install -Dm0644 "README.md" "$pkgdir/usr/share/doc/$pkgname/README.md"
    install -Dm0644 "CHANGELOG.md" "$pkgdir/usr/share/doc/$pkgname/CHANGELOG.md"
    # Required by the declared licence, and by Arch packaging policy for any
    # licence that is not one of the common ones already in /usr/share/licenses.
    install -Dm0644 "LICENSE" "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
}
