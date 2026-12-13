# Build Guide

## Desktop

Install CMake 3.21+, a C++20 compiler, and Qt 6.5+ with the Quick, Quick Controls, WebView, and WebEngine modules.

```sh
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build --parallel
ctest --test-dir build --output-on-failure
```

The Qt WebEngine runtime must be available to the application when launching the desktop build.

## Android

Install a Qt Android kit together with the matching Android SDK and NDK. Configure with the Qt-provided Android toolchain file and an Android ABI, then build the `mirage` target:

```sh
cmake -S . -B build-android \
  -DCMAKE_TOOLCHAIN_FILE="$QT_ROOT_DIR/lib/cmake/Qt6/qt.toolchain.cmake" \
  -DQT_HOST_PATH="$QT_HOST_PATH" \
  -DANDROID_ABI=arm64-v8a \
  -DANDROID_PLATFORM=android-26
cmake --build build-android --target mirage
```

Use the Qt Android deployment tools to package and sign the application. Android uses the platform WebView implementation through Qt WebView; desktop builds use Qt WebEngine.
