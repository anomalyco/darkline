plugins {
    alias(libs.plugins.reader.application)
}

// The product's name and id live in one place (AGENTS.md "Naming"): apps/desktop/src/brand.rs.
val brand = providers.fileContents(rootProject.layout.projectDirectory.file("../desktop/src/brand.rs")).asText

fun brandConst(name: String): String =
    Regex("""pub const $name: &str = "([^"]*)";""").find(brand.get())?.groupValues?.get(1) ?: error("brand.rs has no $name")

android {
    namespace = "reader.app"
    buildFeatures.resValues = true
    defaultConfig {
        applicationId = brandConst("BUNDLE_ID")
        versionCode = System.getenv("READER_ANDROID_VERSION_CODE")?.toIntOrNull() ?: 1
        versionName = System.getenv("READER_ANDROID_VERSION_NAME")?.takeIf { it.isNotBlank() } ?: "0.1.0"
        resValue("string", "app_name", brandConst("NAME"))
        // Home's empty state links the maker's wordmark (its name to TalkBack).
        resValue("string", "maker", brandConst("MAKER"))
        resValue("string", "maker_url", brandConst("MAKER_URL"))
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    // The ABIs the Rust core is built for (scripts/build-android-libs.sh); anything else would install and crash.
    // Debug: devices and the emulators (x86_64). Release: devices only, arm64-v8a, the APK without the
    // emulators' 20 MB engine.
    buildTypes {
        debug {
            ndk.abiFilters += setOf("arm64-v8a", "x86_64")
        }
        release {
            // Intel Chromebooks run it through their ARM translation (lint's ChromeOsAbiSupport).
            //noinspection ChromeOsAbiSupport
            ndk.abiFilters += "arm64-v8a"
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
            // CI builds unsigned artifacts in an unprivileged job (READER_UNSIGNED_RELEASE=1);
            // the release environment signs them with the upload and sideload keys.
            if (System.getenv("READER_UNSIGNED_RELEASE") != "1") {
                signingConfig = signingConfigs.getByName("debug")
            }
        }
    }
}

// The typed signatures' face is the desktop's (apps/desktop/assets/DancingScript.ttf, OFL, its
// licence beside it): packed into the app's assets from there, not kept twice.
abstract class SignatureFont : DefaultTask() {
    @get:InputFiles
    abstract val files: ConfigurableFileCollection

    @get:OutputDirectory
    abstract val out: DirectoryProperty

    @TaskAction
    fun copy() {
        val dir = out.get().asFile.apply { deleteRecursively(); mkdirs() }
        files.forEach { it.copyTo(File(dir, it.name), overwrite = true) }
    }
}

val signatureFont = tasks.register<SignatureFont>("signatureFont") {
    files.from(rootProject.file("../desktop/assets/DancingScript.ttf"), rootProject.file("../desktop/assets/DancingScript-OFL.txt"))
}
androidComponents.onVariants { it.sources.assets?.addGeneratedSourceDirectory(signatureFont, SignatureFont::out) }

// Home's Try a sample: both apps' sample document (apps/sample/Sample.pdf, scripts/mobile-sample.sh),
// packed the same way.
val sampleDocument = tasks.register<SignatureFont>("sampleDocument") {
    files.from(rootProject.file("../sample/Sample.pdf"))
}
androidComponents.onVariants { it.sources.assets?.addGeneratedSourceDirectory(sampleDocument, SignatureFont::out) }

dependencies {
    implementation(project(":pages"))
    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.test.runner)
    androidTestImplementation(libs.androidx.test.junit)
    androidTestImplementation(platform(libs.compose.bom))
    androidTestImplementation(libs.compose.ui.test.junit4)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.recyclerview)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.profileinstaller)
    implementation(libs.compose.ui)
    implementation(libs.compose.foundation)
    implementation(libs.compose.material3)
    implementation(libs.compose.material3.adaptive)
    implementation(libs.camerax.camera2)
    implementation(libs.camerax.lifecycle)
    implementation(libs.camerax.view)
    debugImplementation(libs.compose.ui.tooling)
}
