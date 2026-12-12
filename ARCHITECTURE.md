# Mirage — Architecture

Mirage is a pure-Rust web browser. **Zero Chromium.** No Blink, no CEF, no
Electron, no Tauri/WebView2, no Android System WebView. The rendering engine is
[Servo](https://servo.org) 0.9.0 on every platform, embedded behind one trait.

```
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

## Crate ownership

| Crate | Owner agent | Responsibility |
|---|---|---|
| `crates/mirage-core` | Lead (frozen) | Traits, ids, events, errors. **Do not edit without Lead approval.** |
| `crates/mirage-engine` | agent-engine-ui | Servo 0.9 embedder, WebRender compositor, DevTools overlays (#15–#17 backend) |
| `crates/mirage-ui` | agent-engine-ui | winit + wgpu + egui Liquid Glass shell, command palette, zen mode, split view |
| `crates/mirage-net` | agent-net | arti 0.49 Tor, boringtun WireGuard, OpenVPN runner, DoH/DoQ, rotation + stream guard, chaining, DPI bypass, kill switch |
| `crates/mirage-profiles` | agent-privacy-profiles | Containers, workspaces, burn tabs, alias generator, session store |
| `crates/mirage-privacy` | agent-privacy-profiles | adblock 0.13, request matrix, WebRTC blocker, fingerprint defence, URL hygiene |
| `crates/mirage-dl` | agent-dl-media | Segmented downloader (8–32 streams, chunk stealing), librqbit 9.1 torrents |
| `crates/mirage-media` | agent-dl-media | Stream sniffer, yt-dlp, FFmpeg, media enhancer, asset ripper |
| `crates/mirage-extras` | agent-power | Hibernation, Argon2id vault, userscripts, AI sidebar, reader, vim mode |
| `mobile/android` | agent-android-packaging | Standalone APK, JNI bridge, touch glass UI |
| `packaging/*`, `.github/workflows` | agent-android-packaging | install.sh, NSIS wizard, release matrix |

## Data flow

1. **UI intent** → `mirage-ui` calls a `BrowserEngine` method.
2. **Engine** asks `mirage-privacy::RequestFilter` for a `FilterDecision` on
   every request; `Block` short-circuits, `Rewrite` mutates the URL.
3. **Engine** resolves the tab's `ContainerId` → `ProxyRoute` from
   `mirage-profiles`, then asks `mirage-net` for the SOCKS endpoint / VPN state.
4. **Engine** emits `EngineEvent`s on a `tokio::sync::broadcast` channel.
5. **UI** is a pure function of `Vec<TabState>` + events + local interaction state.

## Isolation model

A `Container` is the isolation unit. It owns:

- cookie jar, localStorage, IndexedDB, HTTP cache partition (keyed by `storage_key`)
- fingerprint seed (deterministic noise, stable per container)
- Tor `IsolationToken` / proxy chain
- WebRTC policy (blocked by default)

Two tabs in different containers must never share any of the above. Burn tabs
(`ephemeral: true`) use a RAM-only container whose storage is zeroed on close.

## Threading

- Servo runs its own constellation/script/layout threads.
- `mirage-net` owns a Tokio runtime for arti, DNS and rotation timers.
- `mirage-dl` owns a Tokio runtime for range streams and librqbit.
- The UI thread never blocks: all engine calls are message-passing.

## Platform matrix

| | Linux | Windows | Android |
|---|---|---|---|
| Engine | servo 0.9 | servo 0.9 | servo 0.9 (aarch64/x86_64) |
| Shell | winit+wgpu+egui | winit+wgpu+egui | Compose + JNI |
| Packaging | `install.sh` | `Mirage-Setup-x64.exe` (NSIS) | `Mirage-arm64-v8a.apk` |
| CI | ubuntu-latest | windows-latest | ubuntu + cargo-ndk + Gradle |

## Non-negotiables

1. No Chromium-derived code or binaries anywhere in the dependency tree.
2. No `todo!()`, `unimplemented!()`, mock IPs, or dead buttons on any path a
   user can reach.
3. Every crate compiles standalone: `cargo check -p <crate>`.
4. Every public behaviour has a test: `cargo test -p <crate>`.
