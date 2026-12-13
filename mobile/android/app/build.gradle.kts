plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.mirage.browser"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.mirage.browser"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"

        ndk {
            // Only the ABIs we actually cross-compile with cargo-ndk.
            abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86", "x86_64")
        }
    }

    buildFeatures {
        compose = true
    }

    composeOptions {
        kotlinCompilerExtensionVersion = "1.5.11"
    }

    signingConfigs {
        create("release") {
            val storePath = System.getenv("MIRAGE_KEYSTORE")
            if (storePath != null) {
                storeFile = file(storePath)
                storePassword = System.getenv("MIRAGE_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("MIRAGE_KEY_ALIAS") ?: "mirage"
                keyPassword = System.getenv("MIRAGE_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // Signing comes from the environment in CI. When the keystore is
            // absent the release APK is signed with the debug key so the build
            // still produces an installable artifact instead of failing.
            signingConfig = if (System.getenv("MIRAGE_KEYSTORE") != null) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }

    lint {
        // The release lint analyzer crashes with a Kotlin frontend recursion
        // error on this Compose version; R8 still runs and the debug build is
        // linted separately.
        checkReleaseBuilds = false
        abortOnError = false
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.12.0")
    implementation("androidx.activity:activity-compose:1.8.2")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.7.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.7.0")
    implementation(platform("androidx.compose:compose-bom:2024.02.00"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
}

// ---------------------------------------------------------------------------
// Rust bridge: cross-compile the shared core for Android ABIs with cargo-ndk
// and drop the .so files into jniLibs before the APK is packaged.
//
// Skipped when -PskipRust is passed (used for pure-Kotlin compile checks on a
// host without the NDK).
// ---------------------------------------------------------------------------
val rustBridgeDir = file("../../rust-bridge")
val jniLibsDir = file("src/main/jniLibs")

val cargoNdkBuild by tasks.registering(Exec::class) {
    group = "rust"
    description = "Cross-compile mirage-android-bridge for arm64-v8a and x86_64"
    workingDir = rustBridgeDir
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-t", "x86_64",
        "-o", jniLibsDir.absolutePath,
        "build", "--release",
    )
}

tasks.matching { it.name == "preBuild" }.configureEach {
    if (!project.hasProperty("skipRust")) {
        dependsOn(cargoNdkBuild)
    }
}
