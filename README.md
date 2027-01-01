# LagDot

**Live ping in your Mac’s menu bar.** Watch ICMP latency, timeouts, and packet loss for a domain or IP address.

[![Current stable version](https://img.shields.io/github/v/release/St1ggy/lagdot?label=stable)](https://github.com/St1ggy/lagdot/releases/latest)
[![CI status](https://github.com/St1ggy/lagdot/actions/workflows/ci.yml/badge.svg?branch=main&event=push)](https://github.com/St1ggy/lagdot/actions/workflows/ci.yml)
[![Release build status](https://github.com/St1ggy/lagdot/actions/workflows/release.yml/badge.svg)](https://github.com/St1ggy/lagdot/actions/workflows/release.yml)

## Download

**macOS 14 or later** · [Apple silicon](https://github.com/St1ggy/lagdot/releases/latest/download/LagDot-macos-arm64.zip) · [Intel](https://github.com/St1ggy/lagdot/releases/latest/download/LagDot-macos-x86_64.zip)

Unzip the download and move `LagDot.app` to Applications. The app is ad-hoc signed and isn’t notarized by Apple. You can also build from source.

[Latest release notes](https://github.com/St1ggy/lagdot/releases/latest) · [SHA-256 checksums](https://github.com/St1ggy/lagdot/releases/latest/download/SHA256SUMS.txt) · [All releases](https://github.com/St1ggy/lagdot/releases)

| Minimal | Pulse |
| :---: | :---: |
| <img src="docs/images/minimal.png" width="294" alt="Minimal view showing current latency and the maximum for this run"> | <img src="docs/images/pulse.png" width="334" alt="Pulse view showing a Wave chart and packet loss statistics"> |

Click the menu bar indicator, enter a domain, URL, or IP, and press **Start**. Bookmark targets you check often. Switch to **Pulse** for history and stats in Bars, ECG, or Wave view.

## Build and test

Requires Rust 1.85+ and the Xcode Command Line Tools. The offscreen UI checks also need Python 3.

```sh
sh scripts/bundle.sh
open target/LagDot.app
cargo test --locked
python3 scripts/snapshot.py
```

<details>
<summary>Release process</summary>

Set the same version in `Cargo.toml` and `macos/Info.plist`, update `Cargo.lock`, and push a matching `vX.Y.Z` tag. GitHub Actions tests and builds both architectures, then publishes the archives and checksums together. The stable badge and download links follow GitHub’s latest release.

</details>

[MIT license](LICENSE)
