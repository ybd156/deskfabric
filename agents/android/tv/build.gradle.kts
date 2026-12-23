plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Default relay address baked into BuildConfig.RD_RELAY_URL. Override on the command line:
//   gradle :tv:assembleDebug -PrdRelayUrl=http://192.168.1.20:27183
// It can also be edited in-app (saved to SharedPreferences) or passed as an intent extra
// (`adb shell am start -n com.remotedesktop.tv/.TvMainActivity --es relay_url http://<IP>:27183`).
val rdRelayUrl: String = (project.findProperty("rdRelayUrl") as String?) ?: "http://10.0.2.2:27183"

android {
    namespace = "com.remotedesktop.tv"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.remotedesktop.tv"
        minSdk = 28
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"
        buildConfigField("String", "RD_RELAY_URL", "\"$rdRelayUrl\"")
    }

    buildFeatures {
        buildConfig = true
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

    sourceSets {
        getByName("main").java.srcDirs("src/main/kotlin")
        getByName("test").java.srcDirs("src/test/kotlin")
    }

    testOptions {
        unitTests.isReturnDefaultValues = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

dependencies {
    implementation(project(":core"))
    // Needed because RelayRestClient/OkHttpTransport expose OkHttpClient in default parameters.
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    testImplementation("junit:junit:4.13.2")
}
