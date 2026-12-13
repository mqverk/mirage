# Architecture

Mirage starts as a single C++20 application built with Qt 6 and CMake. Qt Quick owns the cross-platform interface, while Qt WebView provides a common web-content API.

```text
Qt Quick / QML Liquid Glass shell
              |
       C++ address resolver
              |
          Qt WebView
         /          \
 Qt WebEngine      Android WebView
 Linux / Windows    Android
```

## Initial responsibilities

- `src/main.cpp`: initializes Qt WebView before the GUI application and loads the QML shell.
- `src/address_resolver.*`: turns address-bar input into HTTP(S) URLs or DuckDuckGo searches.
- `src/qml/Main.qml`: browser tabs, navigation controls, glass surfaces, and theme switching.
- `tests/address_resolver_test.cpp`: focused address parsing behavior.

The current shell intentionally keeps the browser engine, profiles, networking, and persistent session model behind Qt's APIs. Tor, VPN routing, identity containers, filtering, media tooling, and other advanced features remain future work.
