# Mirage

A pure-Rust, strictly zero-Chromium web browser for **Linux, Windows and Android**
with an original **Liquid Glass** interface.

- Engine: [Servo](https://servo.org) 0.9.0 on every platform — no Blink, no CEF,
  no Electron, no WebView.
- Privacy: embedded Tor (arti), WireGuard/OpenVPN, encrypted DNS, adblock,
  anti-fingerprinting, per-container isolation.
- Media: segmented downloader, built-in torrent engine, yt-dlp + FFmpeg studio.
- Power: encrypted vault, tab hibernation, userscripts, reader mode, vim keys.

> Status: under active construction by a six-agent swarm. See `ARCHITECTURE.md`
> for the crate map and `docs/` for per-feature notes.

## Install

```sh
# Linux (one line)
curl -fsSL https://raw.githubusercontent.com/mqverk/mirage/main/packaging/linux/install.sh | sh
```

Windows: download `Mirage-Setup-x64.exe` from
[Releases](https://github.com/mqverk/mirage/releases).
Android: download `Mirage-arm64-v8a.apk` from
[Releases](https://github.com/mqverk/mirage/releases).

## Build from source

```sh
git clone https://github.com/mqverk/mirage
cd mirage
cargo build --release -p mirage
./target/release/mirage
```

Requires Rust ≥ 1.92 and the Servo system dependencies (fontconfig, freetype,
libGL, xkbcommon, clang/llvm).

## Licence

MPL-2.0
