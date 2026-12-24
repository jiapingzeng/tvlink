#!/bin/sh
# Writes the Homebrew formula and the winget manifests for a stable release.
# Usage: manifests.sh VERSION FOLDER, where FOLDER holds the packages.
set -eu
version=$1
dist=$(cd "$2" && pwd)
cd "$(dirname "$0")/.."
repo=https://github.com/jiapingzeng/tvlink
files=$repo/releases/download/v$version
hash() {
    [ -f "$dist/$1" ] || { echo "$1 is missing from $dist" >&2; exit 1; }
    sha256sum "$dist/$1" | cut -d' ' -f1
}
setup=tvlink-$version-x64-setup.exe
mac_arm=tvlink-$version-macos-aarch64.tar.gz
mac_intel=tvlink-$version-macos-x86_64.tar.gz
linux=tvlink-$version-linux-x86_64.tar.gz
# Taken here, so that a missing package stops the script before it writes anything.
setup_hash=$(hash "$setup")
mac_arm_hash=$(hash "$mac_arm")
mac_intel_hash=$(hash "$mac_intel")
linux_hash=$(hash "$linux")

mkdir -p Formula release/winget
cat > Formula/tvlink.rb <<RUBY
# Written by release/manifests.sh for each stable release.
class Tvlink < Formula
  desc "Use an LG TV as a computer monitor without reaching for the remote"
  homepage "$repo"
  version "$version"
  license "MIT"

  on_macos do
    on_arm do
      url "$files/$mac_arm"
      sha256 "$mac_arm_hash"
    end
    on_intel do
      url "$files/$mac_intel"
      sha256 "$mac_intel_hash"
    end
  end

  on_linux do
    depends_on arch: :x86_64
    url "$files/$linux"
    sha256 "$linux_hash"
  end

  def install
    bin.install "tvlink", "tvlinkd"
    if OS.mac?
      prefix.install "tvlink.app"
      bin.write_exec_script prefix/"tvlink.app/Contents/MacOS/tvlink-app"
    else
      bin.install "tvlink-app"
    end
  end

  service do
    run [opt_bin/"tvlinkd", "run"]
    keep_alive true
    require_root true
    error_log_path var/"log/tvlinkd.log"
  end

  def caveats
    <<~EOS
      Start the background service, now and whenever the computer starts:
        sudo brew services start tvlink
      Then open tvlink with:
        tvlink-app
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/tvlinkd --version")
  end
end
RUBY

id=jiapingzeng.tvlink
schema=1.6.0
head() {
    printf '# yaml-language-server: $schema=https://aka.ms/winget-manifest.%s.%s.schema.json\n\n' "$1" "$schema"
    printf 'PackageIdentifier: %s\nPackageVersion: %s\n' "$id" "$version"
}
{
    head version
    printf 'DefaultLocale: en-US\nManifestType: version\nManifestVersion: %s\n' "$schema"
} > release/winget/$id.yaml
{
    head defaultLocale
    cat <<YAML
PackageLocale: en-US
Publisher: tvlink
PublisherUrl: https://github.com/jiapingzeng
PublisherSupportUrl: $repo/issues
PackageName: tvlink
PackageUrl: $repo
License: MIT
LicenseUrl: $repo/blob/v$version/LICENSE
ShortDescription: Use an LG TV as a computer monitor without reaching for the remote.
Description: Turns an LG webOS TV on and off with the PC, and changes its picture and game settings from the desktop.
Moniker: tvlink
Tags:
- lg
- monitor
- oled
- tv
- webos
ReleaseNotesUrl: $repo/releases/tag/v$version
ManifestType: defaultLocale
ManifestVersion: $schema
YAML
} > release/winget/$id.locale.en-US.yaml
{
    head installer
    cat <<YAML
MinimumOSVersion: 10.0.0.0
InstallerType: inno
Scope: machine
UpgradeBehavior: install
ElevationRequirement: elevatesSelf
ProductCode: '{6E0C1B0E-6B0F-4E0B-9C57-5B1C7C0E9D42}_is1'
Installers:
- Architecture: x64
  InstallerUrl: $files/$setup
  InstallerSha256: $(echo "$setup_hash" | tr a-f A-F)
ManifestType: installer
ManifestVersion: $schema
YAML
} > release/winget/$id.installer.yaml
echo "Wrote Formula/tvlink.rb and release/winget for $version"
