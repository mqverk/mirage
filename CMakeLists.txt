cmake_minimum_required(VERSION 3.21)

project(Mirage VERSION 0.2.0 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

include(CTest)
find_package(Qt6 6.5 REQUIRED COMPONENTS Core Gui Network Quick QuickControls2 WebView)
qt_standard_project_setup(REQUIRES 6.5)

set_source_files_properties(src/qml/Main.qml PROPERTIES QT_RESOURCE_ALIAS Main.qml)

if(ANDROID)
    qt_add_executable(mirage MANUAL_FINALIZATION
        src/main.cpp
        src/address_resolver.cpp
        src/address_resolver.h
    )
else()
    qt_add_executable(mirage
        src/main.cpp
        src/address_resolver.cpp
        src/address_resolver.h
    )
endif()

qt_add_qml_module(mirage
    URI Mirage
    VERSION 1.0
    QML_FILES
        src/qml/Main.qml
)

target_link_libraries(mirage PRIVATE
    Qt6::Core
    Qt6::Gui
    Qt6::Network
    Qt6::Quick
    Qt6::QuickControls2
    Qt6::WebView
)

if(ANDROID)
    set_target_properties(mirage PROPERTIES
        QT_ANDROID_PACKAGE_NAME "org.mirage.browser"
        QT_ANDROID_APP_NAME "Mirage"
        QT_ANDROID_VERSION_CODE 1
        QT_ANDROID_VERSION_NAME "${PROJECT_VERSION}"
    )
    qt_finalize_executable(mirage)
endif()

if(BUILD_TESTING AND NOT ANDROID)
    find_package(Qt6 6.5 REQUIRED COMPONENTS Test)

    qt_add_executable(mirage_address_tests
        tests/address_resolver_test.cpp
        src/address_resolver.cpp
        src/address_resolver.h
    )
    target_link_libraries(mirage_address_tests PRIVATE
        Qt6::Core
        Qt6::Network
        Qt6::Test
    )
    add_test(NAME address_resolver COMMAND mirage_address_tests)
endif()
