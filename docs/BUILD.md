# Mirage Build Guide
Detailed instructions for building Mirage from source on supported platforms.

## Prerequisites
- Rust ≥ 1.92
- `cargo-ndk` (for Android)
- `nsis` (for Windows installer)
- System dependencies: fontconfig, freetype, libGL, xkbcommon, clang/llvm.

## Building Desktop
```sh
cargo build --release -p mirage
```

## Building Android
Ensure Android SDK is configured.
```sh
cd mobile/android
./gradlew assembleRelease
```
The APK will be available in `mobile/android/app/build/outputs/apk/release/`.

## Building Linux Package
```sh
# Ensure you have the binary built first
cargo build --release -p mirage
# Run the packaging script
./packaging/linux/install.sh --build
```

## Building Windows Installer
Requires `makensis` on Linux or Windows.
```sh
# On Linux
apt-get install nsis
makensis packaging/windows/mirage.nsi
```
