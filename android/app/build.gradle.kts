// No libraries beyond the Android platform: the app is small, and every
// dependency is code that reads what you dictate.
plugins {
    id("com.android.application")
}

android {
    namespace = "dev.cyhm"
    compileSdk = 36

    defaultConfig {
        applicationId = "dev.cyhm"
        // The phone runs Android 13; nothing older needs supporting.
        minSdk = 33
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
