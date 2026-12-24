# Working on tvlink

## Build from source

Needs a current stable Rust. On Windows, add the MSVC Build Tools with a Windows SDK; on Ubuntu, run
`release/linux-deps.sh`; on macOS, install Xcode's command line tools.

```sh
cargo build --release
cargo test --workspace
```

| Folder | What it is |
| --- | --- |
| `crates/core` | `Transport` trait, webOS client, Wake-on-LAN, discovery, config, IPC, engine, updates |
| `crates/power` | Start, sleep, wake, shutdown and restart events per operating system |
| `crates/daemon` | `tvlinkd`, the background service that owns the TV connection |
| `crates/app` | `tvlink-app`, the tray icon and window (GPUI) |
| `crates/cli` | `tvlink`, the command line client |
| `crates/release`, `release` | Signing and license tool, setup and packages |

A USB-CEC adapter would be a second `Transport`, added in `engine::controller`. Commands a transport
lacks, or cannot deliver, go to the next one.

To try the window without a TV, run each of these in its own PowerShell terminal, then pair with
`127.0.0.1:3999`:

```powershell
cargo run -p tvlink-core --example fake_tv
$env:TVLINK_DIR="$env:TEMP\tvlink"; $env:TVLINK_SOCKET="tvlink-dev"; cargo run -p tvlink-daemon -- run
$env:TVLINK_SOCKET="tvlink-dev"; cargo run -p tvlink-app
```

On Windows, debug builds of the app read and write a file instead of the real displays when
`TVLINK_FAKE_DISPLAY` names one, so that profiles can be tried safely. It holds a list named `monitors`, with
the fields of `Monitor` in `crates/core/src/profiles.rs`.

The `update-test` feature makes builds that update without administrator rights and take their address,
key and folder from `TVLINK_UPDATE_URL`, `TVLINK_UPDATE_KEY` and `TVLINK_PROGRAMS`. Never publish one.

## Send a change

Work on a branch and open a pull request. Only the release workflow writes to `main` directly.

## Make a release

Once, to turn updates on:

1. `cargo run -p tvlink-release -- keygen` makes the signing key in `.tvlink/release.key` in your home
   folder. Back it up, and never commit it: without it, installed copies can never be updated again.
2. Put the public key it prints in `release/channel.toml`.
3. Add the private key, in base64, as the repository secret `TVLINK_RELEASE_KEY`. Releases are signed on
   GitHub, so apart from the backup no computer needs to keep the key.
4. In the repository settings, under Environments, make one named `release` with the owner as required
   reviewer. Stable releases refuse to start without it.

The repository must be public for updates to reach anyone.

- **Stable:** raise `version` in `Cargo.toml` through a pull request, then run the **Release** workflow from
  the Actions tab with the channel `stable`. It builds the packages, waits
  for the owner to approve, then signs, tags and publishes. The first release needs no new version.
- **Nightly:** made every night from `main` when it changed, or by hand from the Actions tab. Numbered
  after the last stable version, such as `0.3.1-nightly.202612231630` after 0.3.0, so raise `version`
  only for a stable release.

`release\build.ps1` (Windows, needs Inno Setup 6) and `release/package.sh` build the packages locally.

### Homebrew and winget

A stable release publishes to both. `release/manifests.sh` writes their files, which land on `main`:

- **Homebrew:** `Formula/tvlink.rb`. This repository is its own tap, so it works at once:

  ```sh
  brew tap jiapingzeng/tvlink https://github.com/jiapingzeng/tvlink
  brew install jiapingzeng/tvlink/tvlink
  sudo brew services start tvlink
  ```

- **winget:** `release/winget`. The release sends them to
  [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs) as a pull request, if the repository
  secret `WINGET_TOKEN` holds a classic GitHub token with the `public_repo` scope. `winget install
  jiapingzeng.tvlink` works once Microsoft has merged it. On the first one, a bot asks you to accept their
  contributor agreement.

## Command line

```sh
tvlink status
tvlink input HDMI_1
tvlink set backlight=40 pictureMode=game
tvlink set --category other --keep gameOptimization=on
```

`tvlink --help` lists the rest. Setting names and values differ by model. tvlink reads each one back
and reports an error if it did not change. `tvlink keep` and `tvlink undo` answer the 15 second
countdown, and `--keep` skips it. Settings tvlink does not know count as risky.
