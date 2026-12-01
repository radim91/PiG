# Maintainer: Radim <radim91>
pkgname=pig
pkgver=0.1.0
pkgrel=1
pkgdesc="Native GNOME/GTK front end for the Pi coding agent"
arch=('x86_64' 'aarch64')
url="https://github.com/radim91/PiG"
license=('GPL-3.0-or-later')
# pi is resolved from PATH at runtime; PiG does not bundle Node or Pi.
depends=('gtk4' 'libadwaita' 'glibc' 'gcc-libs')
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
    install -Dm0644 "README.md" "$pkgdir/usr/share/doc/$pkgname/README.md"
}
