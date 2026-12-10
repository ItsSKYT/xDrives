<p align="center"><img src="docs/banner-en.png" alt="xDrives: remote storage as regular drives" width="100%"></p>

<p align="center"><b>English</b> · <a href="README.pl.md">Polski</a></p>

<p align="center">
  <a href="https://github.com/ItsSKYT/xDrives/releases/latest"><img src="https://img.shields.io/github/v/release/ItsSKYT/xDrives?style=flat-square&label=version&color=white&labelColor=262626" alt="version"></a>
  <a href="https://github.com/ItsSKYT/xDrives/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/ItsSKYT/xDrives/ci.yml?branch=main&style=flat-square&label=tests&labelColor=262626" alt="tests"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-white?style=flat-square&labelColor=262626" alt="license: MIT"></a>
</p>

xDrives mounts your servers and cloud storage as regular drives: letters in Windows, volumes in Finder, folders in Linux. It is a single native app with no drivers to install and no WebView.

**Works with** SFTP, WebDAV (including Nextcloud), FTP, FTPS, S3 (also MinIO and R2), SMB, Google Drive, OneDrive and Dropbox.

## Download

Get the [latest release](https://github.com/ItsSKYT/xDrives/releases/latest):

| System | File | Drives appear in | Requires |
|---|---|---|---|
| **Windows** | `windows-x64.exe` | `S:`, `T:`… | Windows 11 24H2 or newer |
| **macOS**, Apple Silicon | `macos-arm64.dmg` | `/Volumes/<name>` | macOS 12 or newer |
| **macOS**, Intel | `macos-x64.dmg` | `/Volumes/<name>` | macOS 12 or newer |
| **Linux**, x64 or ARM | `.deb` or `.tar.gz` | `~/xDrives/<name>` | `fuse3`; Ubuntu 22.04, Debian 12 or newer |

<details>
<summary><b>First launch: your system may ask for confirmation</b></summary>

<br>The builds are not signed.

- **Windows:** in SmartScreen choose **More info**, then **Run anyway**. There is nothing to install.
- **macOS:** drag xDrives to Applications and open it. Then allow it in **System Settings → Privacy & Security**.
  With [Homebrew](https://brew.sh): `brew install --cask itsskyt/tap/xdrives`

</details>

<p align="center"><img src="docs/screens-en.png" alt="Drive list, new drive form and settings" width="100%"></p>

## Features

- **Saving doesn't wait for the network.** Files are written to your disk first and uploaded in the background. After a crash or a lost connection, the upload resumes.
- **Fast reading.** Data is fetched ahead and kept in a cache whose size you set.
- **No silent overwrites.** If a file changed in two places at once, you keep both versions.
- **SSH in one click.** Open a terminal on an SFTP server from the app, or in Windows from the right-click menu in Explorer.
- **Safe passwords.** They stay in Windows Credential Manager, the macOS keychain or the Linux Secret Service (an encrypted file if there is none).
- **Light and dark, English and Polish.** xDrives follows your system.

## Good to know

- **Cloud drives** (Google Drive, OneDrive, Dropbox) need your own client ID. The form shows where to create one.
- **macOS:** Finder tags, labels and extended attributes are not stored on remote servers and disappear without a warning. File contents are safe.
- **Directory symlinks** on a server act like regular folders: deleting what is inside deletes the original files.
- **SMB shares** are mounted by the system itself, so they skip the xDrives cache. They are not available on Linux.
- **GNOME** needs the AppIndicator extension to show the tray icon. Without it, start xDrives again to bring the window back.

## How it works

On Windows and macOS, xDrives runs a small SMB 3.1.1 server that only your computer can reach, protected by a random password. The network client built into the system mounts it as a drive. On Linux, drives use FUSE.

## Building

You need Rust 1.100, which `rustup` downloads by itself.

| System | Also needed | Command | Result |
|---|---|---|---|
| Windows | Visual Studio Build Tools | `cargo build --release -p xdrives` | `target\release\xdrives.exe` |
| macOS | Xcode | `./macos.sh` | `target/xDrives.app` |
| Linux | packages below | `cargo build --release -p xdrives` | `target/release/xdrives` |

```sh
sudo apt install clang pkg-config fuse3 libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libfontconfig-dev
```

`crates/core` holds the protocols, cache and SMB server; `crates/app` is the window, built with GPUI. Set `XDRIVES_DATA` to keep the app's data elsewhere, for example while testing.

## Code signing policy

The builds are not signed yet. The plan for Windows: free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).

- Committer, reviewer and approver: [ItsSKYT](https://github.com/ItsSKYT).
- Every signed build comes from this repository's public GitHub Actions workflow.
- **Privacy:** this program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it, with one exception: once a day it asks GitHub whether a newer version exists. You can turn this off in Settings.

## License

[MIT](LICENSE)
