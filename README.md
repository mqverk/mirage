# Mirage

Mirage is a cross-platform browser shell built with C++20, Qt 6, and CMake. Its initial implementation focuses on a working web view and a Liquid Glass interface with dark and light appearances.

## Current foundation

- Qt Quick application shell with tab selection and address navigation.
- Qt WebView rendering: Qt WebEngine on desktop platforms and the platform WebView integration on Android.
- Translucent glass surfaces, backdrop blur where the platform WebView can be sampled, and specular rim highlights.
- Address input that opens HTTP(S) sites or searches DuckDuckGo.

Advanced networking, privacy, download, media, and identity features from the original feature proposal are not implemented yet.

## Build

Requirements:

- CMake 3.21 or newer.
- A C++20 compiler.
- Qt 6.5 or newer with Qt Quick, Qt Quick Controls, Qt WebView, and Qt WebEngine for desktop.
- For Android: a Qt Android kit, Android SDK/NDK, and the Qt WebView Android integration.

Configure and build:

```sh
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build --parallel
```

Run focused tests:

```sh
ctest --test-dir build --output-on-failure
```

Android builds must use a Qt Android kit and its toolchain file. Desktop and Android WebView backends are selected by Qt for the target platform.

## Platforms

The CMake target is intended for Linux, Windows, and Android. Desktop packaging, Android signing, and platform-specific installer workflows will be added after the initial shell is established.
