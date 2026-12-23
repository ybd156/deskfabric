plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Default relay address baked into BuildConfig.RD_RELAY_URL（公网默认中继，装机即用，用户无需填写）。
// 本地开发可覆盖：gradle :phone:assembleDebug -PrdRelayUrl=http://192.168.1.20:27183
// App 内「高级」仍可改成自建/局域网地址（保存到 SharedPreferences）。
val rdRelayUrl: String = (project.findProperty("rdRelayUrl") as String?) ?: "https://relay.683868.xyz"

android {
    namespace = "com.remotedesktop.phone"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.remotedesktop.phone"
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
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.activity:activity:1.8.0")
    implementation("androidx.fragment:fragment:1.5.4")
    implementation("androidx.recyclerview:recyclerview:1.3.2")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.5")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.7.3")
    implementation("com.google.android.material:material:1.12.0")
    implementation("com.google.zxing:core:3.5.3")
    testImplementation("junit:junit:4.13.2")
}
