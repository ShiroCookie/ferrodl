import java.util.Properties

plugins {
    id("com.android.application")
}

// Version kommt aus Cargo.toml (eine Quelle fuer Rust und APK)
val cargoVersion: String = Regex("""(?m)^version\s*=\s*"([^"]+)"""")
    .find(rootProject.file("Cargo.toml").readText())!!.groupValues[1]
val (vMajor, vMinor, vPatch) = cargoVersion.split(".").map { it.toInt() }

// Signatur: Umgebungsvariablen (CI) oder keystore.properties (lokal, nicht im Git)
val keyProps = Properties().apply {
    val f = rootProject.file("keystore.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}
fun keyValue(env: String, prop: String): String? =
    System.getenv(env)?.takeIf { it.isNotEmpty() } ?: keyProps.getProperty(prop)

val keystoreFile = keyValue("FERRODL_KEYSTORE", "storeFile")

val abi = (findProperty("abi") ?: "arm64-v8a").toString()

android {
    namespace = "dev.ferrodl.app"
    compileSdk = 37
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "dev.ferrodl.app"
        minSdk = 26
        targetSdk = 34
        // gleiche Formel wie cargo-apk (0.2.0 = 8192), damit Updates darueber installierbar sind
        versionCode = (vMajor shl 22) or (vMinor shl 12) or vPatch
        versionName = cargoVersion
        // -Pabi=x86_64 nur fuer Tests im Emulator
        ndk { abiFilters += abi }
    }

    signingConfigs {
        if (keystoreFile != null) {
            create("release") {
                storeFile = rootProject.file(keystoreFile)
                storePassword = keyValue("FERRODL_KEYSTORE_PASSWORD", "storePassword")
                keyAlias = keyValue("FERRODL_KEY_ALIAS", "keyAlias") ?: "ferrodl"
                keyPassword = keyValue("FERRODL_KEY_PASSWORD", "keyPassword")
                    ?: keyValue("FERRODL_KEYSTORE_PASSWORD", "storePassword")
            }
        }
    }

    buildTypes {
        release {
            // R8 aus: NewPipe/Rhino arbeiten mit Reflexion, die APK ist auch so klein genug
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
        // NewPipeExtractor nutzt java.time/java.nio, die es erst in neueren Androids gibt
        isCoreLibraryDesugaringEnabled = true
    }

    // aria2c und ffmpeg muessen als echte Dateien im nativeLibraryDir liegen (ausfuehrbar)
    packaging {
        jniLibs { useLegacyPackaging = true }
    }

    sourceSets["main"].jniLibs.directories += listOf(
        rootProject.file("android-libs").path,                        // libaria2c.so, libffmpeg.so (scripts/)
        layout.buildDirectory.dir("rustJniLibs").get().asFile.path,   // libferrodl.so (cargo ndk)
    )
}

dependencies {
    implementation("com.github.TeamNewPipe:NewPipeExtractor:${property("newpipeExtractorVersion")}")
    // QR-Code zum Koppeln lesen (reines Java, Apache-2.0)
    implementation("com.google.zxing:core:3.6.0")
    // eingebauter Player (GPLv3)
    implementation("dev.jdtech.mpv:libmpv:1.1.0")
    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs_nio:2.1.5")
}

// Rust-Teil (libferrodl.so) mit cargo-ndk bauen; -PskipCargo ueberspringt das
val cargoBuild = tasks.register<Exec>("cargoBuild") {
    onlyIf { !project.hasProperty("skipCargo") }
    workingDir = rootDir
    val sdk = androidComponents.sdkComponents.sdkDirectory.get().asFile.absolutePath
    val ndk = androidComponents.sdkComponents.ndkDirectory.get().asFile.absolutePath
    environment("ANDROID_HOME", sdk)
    // cargo-ndk setzt ANDROID_PLATFORM=26, slint sucht damit die android.jar falsch: explizit angeben
    environment("ANDROID_JAR", "$sdk/platforms/android-37.0/android.jar")
    environment("ANDROID_NDK_HOME", ndk)
    environment("ANDROID_NDK_ROOT", ndk)
    commandLine(
        "cargo", "ndk", "-t", abi, "--platform", "26",
        "-o", layout.buildDirectory.dir("rustJniLibs").get().asFile.absolutePath,
        "build", "--release", "--lib",
    )
}
tasks.named("preBuild") { dependsOn(cargoBuild) }
