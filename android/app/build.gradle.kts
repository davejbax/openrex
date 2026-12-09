// OpenRex for Android: a NativeActivity with no Java or Kotlin of its own.
// The native library (libopenrex_android.so) is built by Cargo, not
// Gradle: run scripts/build-android.sh, which builds it into
// src/main/jniLibs and then runs this build.

plugins {
    id("com.android.application")
}

android {
    namespace = "dev.openrex"
    compileSdk = 35

    defaultConfig {
        applicationId = "dev.openrex"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Signed with the debug key unless you configure your own, so
            // the release APK installs as is. Set OPENREX_KEYSTORE (and
            // OPENREX_KEYSTORE_PASSWORD, OPENREX_KEY_ALIAS,
            // OPENREX_KEY_PASSWORD) to sign with yours.
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    System.getenv("OPENREX_KEYSTORE")?.let { path ->
        signingConfigs.create("openrex") {
            storeFile = file(path)
            storePassword = System.getenv("OPENREX_KEYSTORE_PASSWORD")
            keyAlias = System.getenv("OPENREX_KEY_ALIAS")
            keyPassword = System.getenv("OPENREX_KEY_PASSWORD")
        }
        buildTypes.getByName("release").signingConfig = signingConfigs.getByName("openrex")
    }

    packaging {
        jniLibs {
            // Store the library uncompressed and page-aligned, so it's
            // loaded straight from the APK.
            useLegacyPackaging = false
        }
    }
}
