import java.util.Properties
import groovy.json.JsonOutput
import groovy.json.JsonSlurper
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

// Supply the public client config from outside the checkout. Never use service-account JSON.
val firebaseConfig = providers.environmentVariable("ENTROPY_ANDROID_FIREBASE_CONFIG").orNull?.let {
    JsonSlurper().parse(file(it)) as Map<*, *>
}
val relayPin = providers.environmentVariable("ENTROPY_ANDROID_PUSH_RELAY_ORIGIN").orNull ?: ""

android {
    compileSdk = 36
    buildToolsVersion = "36.0.0"
    ndkVersion = "29.0.14206865"
    namespace = "software.lumina.entropy"
    defaultConfig {
        buildConfigField("String", "PUSH_RELAY_ORIGIN", JsonOutput.toJson(relayPin))
        manifestPlaceholders["firebaseMessagingEnabled"] = (firebaseConfig != null).toString()
        firebaseConfig?.let { config ->
            val project = config["project_info"] as Map<*, *>
            val client = (config["client"] as List<*>).filterIsInstance<Map<*, *>>().first {
                val info = it["client_info"] as Map<*, *>
                (info["android_client_info"] as Map<*, *>)["package_name"] == "software.lumina.entropy"
            }
            resValue("string", "google_app_id", (client["client_info"] as Map<*, *>)["mobilesdk_app_id"] as String)
            resValue("string", "google_api_key", ((client["api_key"] as List<*>).first() as Map<*, *>)["current_key"] as String)
            resValue("string", "gcm_defaultSenderId", project["project_number"] as String)
            resValue("string", "project_id", project["project_id"] as String)
        }
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "software.lumina.entropy"
        minSdk = 24
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {
                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            optimization {
               enable = true
            }
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        resValues = true
        buildConfig = true
    }
    sourceSets.getByName("main").apply {
        java.srcDir(if (firebaseConfig != null) "src/firebase/java" else "src/noFirebase/java")
    }
    // The controller and Git are PIE executables, not loaded libraries.
    packaging.jniLibs.useLegacyPackaging = true
    System.getenv("ENTROPY_ANDROID_ASSETS")?.let {
        sourceSets.getByName("main").assets.srcDir(it)
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    if (firebaseConfig != null) implementation("com.google.firebase:firebase-messaging:24.1.2")
    implementation("com.journeyapps:zxing-android-embedded:4.3.0")
    implementation("com.google.zxing:core:3.5.4")
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}


apply(from = file("tauri.build.gradle.kts"))
