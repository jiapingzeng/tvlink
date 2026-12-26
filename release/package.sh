#!/bin/sh
# Builds the Linux or macOS package into dist/. TVLINK_VERSION sets the version,
# and TARGET a Rust target other than this computer's.
set -eu
cd "$(dirname "$0")/.."
version=${TVLINK_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
export TVLINK_VERSION="$version"
target=${TARGET:-$(rustc -vV | sed -n 's/^host: //p')}
cargo build --release --locked --target "$target" -p tvlink-daemon -p tvlink-cli -p tvlink-app
bin=target/$target/release
arch=${target%%-*}
case $target in
*-linux-*)
    name=tvlink-$version-linux-$arch
    out=dist/$name
    rm -rf "$out" && mkdir -p "$out"
    cp "$bin/tvlink" "$bin/tvlinkd" "$bin/tvlink-app" release/linux/* "$out/"
    ;;
*-apple-*)
    name=tvlink-$version-macos-$arch
    out=dist/$name
    app=$out/tvlink.app/Contents
    rm -rf "$out" && mkdir -p "$app/MacOS"
    cp "$bin/tvlink" "$bin/tvlinkd" release/macos/* "$out/"
    cp "$bin/tvlink-app" "$app/MacOS/"
    cat > "$app/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>com.tvlink.app</string>
    <key>CFBundleName</key><string>tvlink</string>
    <key>CFBundleExecutable</key><string>tvlink-app</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${version%%-*}</string>
    <key>CFBundleVersion</key><string>${version%%-*}</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
    # Not a developer signature: macOS on Apple silicon refuses to run code without any.
    for program in "$out/tvlink" "$out/tvlinkd" "$out/tvlink.app"; do
        codesign --force --sign - "$program"
        codesign --verify --strict "$program"
    done
    ;;
*) echo "no package for $target" >&2; exit 1 ;;
esac
cp LICENSE "$out/"
cargo run --release --locked -p tvlink-release -- notices "$target" "$out/THIRD-PARTY.txt"
chmod 755 "$out/install.sh"
tar -C dist -czf "dist/$name.tar.gz" "$name"
rm -rf "$out"
echo "Built dist/$name.tar.gz"
