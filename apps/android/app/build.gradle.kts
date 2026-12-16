import java.io.File

plugins {
    id("com.android.application")
    // AGP 9.x provides built-in Kotlin support; applying
    // org.jetbrains.kotlin.android is an error there (AGP 9.1.0+ required
    // by material3 1.5.0 AAR metadata). The Compose compiler plugin stays.
    id("org.jetbrains.kotlin.plugin.compose")
}

// ---- Product version (repo-root VERSION is the only source) ----
// app -> android -> apps -> repo root.
val repoRoot: File = rootProject.projectDir.resolve("../..").canonicalFile
val baseVersion: String = File(repoRoot, "VERSION").takeIf { it.isFile }
    ?.readText()?.trim()?.takeIf { it.isNotEmpty() } ?: "0.0.0"

fun gitSha7(): String = try {
    providers.exec {
        workingDir = repoRoot
        commandLine("git", "rev-parse", "--short=7", "HEAD")
    }.standardOutput.asText.get().trim().ifEmpty { "unknown" }
} catch (_: Exception) {
    // git missing or not a checkout: still produce a usable version.
    "unknown"
}

val composedVersion: String =
    if (System.getenv("MARKDOWNIFY_RELEASE") == "1") baseVersion
    else "$baseVersion-dev.${gitSha7()}"

// Monotonic version code derived from the base semver (major/minor/patch
// each get their own slot). A new VERSION always sorts above the old one.
fun versionCodeFor(version: String): Int {
    val parts = version.split('.', '-', '+').mapNotNull { it.toIntOrNull() }
    val major = parts.getOrElse(0) { 0 }
    val minor = parts.getOrElse(1) { 0 }
    val patch = parts.getOrElse(2) { 0 }
    return major * 1_000_000 + minor * 1_000 + patch
}

android {
    namespace = "com.riskymh.markdownify"
    // Latest-only policy: compileSdk 37.2 (required by the Compose BOM's
    // AAR metadata: libraries require compileSdk 37.1+), targetSdk 36
    // (Android 16 runtime behaviour unchanged), minSdk 35.
    compileSdk = 37
    compileSdkMinor = 2

    defaultConfig {
        applicationId = "com.riskymh.markdownify"
        minSdk = 35
        targetSdk = 36
        versionCode = versionCodeFor(baseVersion)
        versionName = composedVersion
        ndk {
            // 64-bit only: the core .so is built for arm64-v8a and x86_64
            // (scripts/build-android.sh). Without this filter, dependency
            // AARs (JNA, MLKit) drag in 32-bit and mips libs that can never
            // work because no 32-bit core library exists.
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    buildTypes {
        release {
            // Sideloading build: sign the release APK with the debug
            // keystore so it installs without a release key. AGP creates
            // ~/.android/debug.keystore automatically when it is missing.
            // Never use this for Play Store distribution.
            signingConfig = signingConfigs.getByName("debug")
            isMinifyEnabled = true
            // JNA + the typed FFI structures/callbacks resolve by name at
            // runtime; see proguard-rules.pro.
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures {
        compose = true
    }
    packaging {
        jniLibs {
            // libmarkdownify_core.so(s) built by scripts/build-android.sh
            // land in src/main/jniLibs/<abi>/.
            useLegacyPackaging = true
        }
    }
}

// AGP 9.x built-in Kotlin: compiler options live on the kotlin extension,
// not in the android.kotlinOptions block.
kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

dependencies {
    // Compose BOM 2026.03.01 pins Material 3 to 1.4.0. The explicit
    // material3:1.5.0 below (after the platform) overrides that constraint:
    // expressive components (ButtonGroup, LoadingIndicator, public
    // MaterialExpressiveTheme/MotionScheme.expressive()) need 1.5.0+, as
    // those APIs are internal/absent in 1.4.0. All other deps stay BOM-pinned.
    val composeBom = platform("androidx.compose:compose-bom:2026.12.00")
    implementation(composeBom)
    implementation("androidx.activity:activity-compose:1.13.1")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.material3:material3:1.5.0")
    implementation("androidx.compose.material:material-icons-core")
    // Extended filled icon set (Folder, PictureAsPdf, AutoAwesome, Pause…);
    // version comes from the Compose BOM above.
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.11.1")
    // NavHost routing: string routes with arg-free destinations (detail
    // and settings read JobStore/prefs, not nav args); typed destinations
    // would need the kotlinx-serialization plugin, which this build does
    // not apply. viewmodel-compose arrives transitively and is used by
    // MarkdownifyApp (viewModel<JobStoreViewModel>()): JobStore stays the
    // single source of truth, passed into destinations.
    implementation("androidx.navigation:navigation-compose:2.10.2")
    implementation("androidx.documentfile:documentfile:1.1.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")

    // Rust core via JNA (C ABI in core/src/ffi.rs).
    implementation("net.java.dev.jna:jna:5.19.1@aar")

    // Native engines the OS provides (registered into the core at
    // startup; see NativeEngines.kt). No bundled ML binaries:
    // - OCR: ML Kit Text Recognition (on-device; Play services manages
    //   the model, first run may download it system-side)
    // - Speech: ML Kit GenAI Speech Recognition, Basic mode (file
    //   transcription, API 31+ devices; beta API — see README)
    implementation("com.google.mlkit:text-recognition:16.0.1")
    implementation("com.google.mlkit:barcode-scanning:17.3.0")
    implementation("com.google.mlkit:genai-speech-recognition:1.0.0-beta1")
}
