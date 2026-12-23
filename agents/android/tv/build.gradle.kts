plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Default relay address baked into BuildConfig.RD_RELAY_URL（公网默认中继，装机即用，用户无需填写）。
// 本地开发可覆盖：gradle :tv:assembleDebug -PrdRelayUrl=http://192.168.1.20:27183
// App 内仍可改成自建/局域网地址（SharedPreferences），或用 intent extra `relay_url` 传入。
val rdRelayUrl: String = (project.findProperty("rdRelayUrl") as String?) ?: "https://relay.683868.xyz"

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
