# Mirage
A pure-Rust, strictly zero-Chromium web browser for Linux, Windows, and Android featuring the Liquid Glass interface.

## Architecture
```text
┌──────────────────────────────────────────────────────────────────────────┐
│  apps/mirage (desktop)            mobile/android (JNI, cargo-ndk)        │
│         │                                  │                             │
│    mirage-ui  (Liquid Glass shell)    android-ui (Compose glass shell)   │
│         │                                  │                             │
│         └──────────────┬───────────────────┘                             │
│                        ▼                                                 │
│                 mirage-engine  ── servo 0.9.0 (WebRender)                │
│                        │                                                 │
│  ┌─────────────────────┼──────────────────────────────────────────────┐  │
│  │ mirage-core  (traits, ids, events, errors — no I/O, no GPU)        │  │
│  └───┬──────────┬──────┬──────────┬──────────┬──────────┬─────────────┘  │
│      ▼          ▼      ▼          ▼          ▼          ▼                │
│  mirage-net  mirage-  mirage-   mirage-dl  mirage-   mirage-extras       │
│  (Tor/VPN)   profiles privacy  (HTTP+torrent) media  (vault/power)       │
└──────────────────────────────────────────────────────────────────────────┘
```

## Features
- **Engine**: Servo 0.9.0 (No Chromium/Blink/CEF/Electron).
- **Privacy**: Tor, WireGuard/OpenVPN, encrypted DNS, adblock, anti-fingerprinting.
- **Media**: Segmented downloader, torrent engine, yt-dlp/FFmpeg integration.
- **Power**: Encrypted vault, tab hibernation, userscripts, reader mode, vim mode.
- **UI**: Original **Liquid Glass** shell, adaptive Compose UI on Android.

## Installation
- **Linux**: `curl -fsSL https://raw.githubusercontent.com/mqverk/mirage/main/packaging/linux/install.sh | sh`
- **Windows**: [Download `Mirage-Setup-x64.exe`](https://github.com/mqverk/mirage/releases/latest)
- **Android**: [Download `Mirage-arm64-v8a.apk`](https://github.com/mqverk/mirage/releases/latest)

## Documentation
- [Build Guide](docs/BUILD.md)
- [Feature Matrix](docs/FEATURES.md)
