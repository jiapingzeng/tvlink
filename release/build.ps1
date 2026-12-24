# Builds the setup, and signs it for updates once there is a key.
# Stable releases go to dist\, and with -Nightly, nightly ones to dist\nightly\.
param([switch]$Nightly, [string]$Version)
$ErrorActionPreference = 'Stop'
$given = $Version
$root = Split-Path $PSScriptRoot
Push-Location $root
try {
    $version = $numeric = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+)"').Groups[1].Value
    $dist = "$root\dist"
    if ($Nightly) {
        # Newer than the last stable version, older than the next.
        $v = [version]$version
        $numeric = "$($v.Major).$($v.Minor).$($v.Build + 1)"
        $version = "$numeric-nightly.$([DateTime]::UtcNow.ToString('yyyyMMddHHmm'))"
        $dist = "$dist\nightly"
    }
    # CI gives every system the same number.
    if ($given) { $version = $given }
    $env:TVLINK_VERSION = $version
    # A folder of its own: target\release may hold a tvlink that is running.
    cargo build --release --target-dir target\setup -p tvlink-daemon -p tvlink-cli -p tvlink-app -p tvlink-release
    if ($LASTEXITCODE) { throw 'The build failed.' }
    & target\setup\release\tvlink-release.exe notices x86_64-pc-windows-msvc target\setup\release\THIRD-PARTY.txt
    if ($LASTEXITCODE) { throw 'Collecting the licenses failed.' }

    $iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw 'Inno Setup 6 is missing. Install it with: winget install JRSoftware.InnoSetup' }
    & $iscc /Qp "/DVersion=$version" "/DNumeric=$numeric" "/DBin=$root\target\setup\release" "/O$dist" release\tvlink.iss
    if ($LASTEXITCODE) { throw 'Inno Setup failed.' }
    $setup = "$dist\tvlink-$version-x64-setup.exe"

    $key = if ($env:TVLINK_RELEASE_KEY) { $env:TVLINK_RELEASE_KEY } else { "$HOME\.tvlink\release.key" }
    if (Test-Path $key) {
        & target\setup\release\tvlink-release.exe sign $setup
        if ($LASTEXITCODE) { throw 'Signing failed.' }
    } else {
        Write-Host 'Not signed for updates: there is no signing key yet (see CONTRIBUTING.md).'
    }
    Write-Host "Built $setup"
} finally {
    Remove-Item Env:TVLINK_VERSION -ErrorAction SilentlyContinue
    Pop-Location
}
