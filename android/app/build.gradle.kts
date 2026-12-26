import java.util.Properties
import javax.inject.Inject
import org.gradle.api.DefaultTask
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.FileSystemOperations
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

abstract class BuildNativeTask : DefaultTask() {
    @get:Input
    abstract val profile: Property<String>

    @get:Input
    abstract val abis: ListProperty<String>

    @get:InputFile
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val scriptFile: RegularFileProperty

    @get:InputFile
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val cargoLock: RegularFileProperty

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val crateSources: ConfigurableFileCollection

    @get:OutputDirectory
    abstract val jniLibsDir: DirectoryProperty

    @get:OutputDirectory
    abstract val kotlinDir: DirectoryProperty

    @get:Inject
    abstract val execOperations: ExecOperations

    @get:Inject
    abstract val fs: FileSystemOperations

    @TaskAction
    fun buildNative() {
        val jniOut = jniLibsDir.get().asFile
        val kotlinOut = kotlinDir.get().asFile
        fs.delete {
            delete(jniOut, kotlinOut)
        }
        jniOut.mkdirs()
        kotlinOut.mkdirs()
        execOperations.exec {
            commandLine(
                listOf(
                    scriptFile.get().asFile.absolutePath,
                    profile.get(),
                    jniOut.absolutePath,
                    kotlinOut.absolutePath,
                ) + abis.get()
            )
        }
    }
}

val requestedAbis = providers.gradleProperty("wisp.abis")
    .orElse("arm64-v8a,armeabi-v7a,x86_64")
    .map { raw -> raw.split(",").map(String::trim).filter(String::isNotEmpty) }

val keystorePropsFile = rootProject.file("keystore.properties")
val keystoreProps = Properties().apply {
    if (keystorePropsFile.isFile) {
        keystorePropsFile.inputStream().use(::load)
    }
}

fun signingProp(envName: String, propName: String): String? =
    System.getenv(envName)?.takeIf { it.isNotBlank() }
        ?: keystoreProps.getProperty(propName)?.takeIf { it.isNotBlank() }

val releaseStoreFile = signingProp("WISP_KEYSTORE_FILE", "storeFile")
val releaseStorePassword = signingProp("WISP_KEYSTORE_PASSWORD", "storePassword")
val releaseKeyAlias = signingProp("WISP_KEY_ALIAS", "keyAlias")
val releaseKeyPassword = signingProp("WISP_KEY_PASSWORD", "keyPassword")
val hasReleaseSigning = !releaseStoreFile.isNullOrBlank() &&
    !releaseStorePassword.isNullOrBlank() &&
    !releaseKeyAlias.isNullOrBlank() &&
    !releaseKeyPassword.isNullOrBlank()

val releaseVersionName = System.getenv("WISP_VERSION_NAME")?.takeIf { it.isNotBlank() } ?: "0.1.0"
val releaseVersionCode = System.getenv("WISP_VERSION_CODE")?.toIntOrNull() ?: 100

android {
    namespace = "io.github.fariszr.wisp"
    compileSdk {
        version = release(37) {
            minorApiLevel = 2
        }
    }

    defaultConfig {
        applicationId = "io.github.fariszr.wisp"
        minSdk = 30
        targetSdk = 36
        versionCode = releaseVersionCode
        versionName = releaseVersionName

        ndk {
            abiFilters.addAll(requestedAbis.get())
        }
    }

    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = rootProject.file(releaseStoreFile!!)
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        debug {
            isMinifyEnabled = false
        }
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            signingConfig = if (hasReleaseSigning) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
        resources {
            excludes += setOf(
                "/META-INF/{AL2.0,LGPL2.1}",
                "/META-INF/versions/**",
            )
        }
    }
}

androidComponents {
    onVariants { variant ->
        val cap = variant.name.replaceFirstChar { it.uppercase() }
        val profileName = if (variant.buildType == "release") "release" else "debug"
        val task = tasks.register<BuildNativeTask>("buildNative$cap") {
            profile.set(profileName)
            abis.set(requestedAbis)
            scriptFile.set(rootProject.file("native.sh"))
            cargoLock.set(rootProject.file("../Cargo.lock"))
            crateSources.from(
                rootProject.fileTree("../crates") {
                    exclude("**/target/**")
                }
            )
            jniLibsDir.set(layout.buildDirectory.dir("generated/native/${variant.name}/jniLibs"))
            kotlinDir.set(layout.buildDirectory.dir("generated/native/${variant.name}/kotlin"))
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(task, BuildNativeTask::jniLibsDir)
        variant.sources.kotlin?.addGeneratedSourceDirectory(task, BuildNativeTask::kotlinDir)
        tasks.matching { it.name == "pre${cap}Build" }.configureEach {
            dependsOn(task)
        }
    }
}

dependencies {
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.material3)
    implementation(libs.compose.ui)
    implementation(libs.compose.ui.graphics)
    implementation(libs.compose.foundation)

    implementation(libs.activity.compose)
    implementation(libs.core.ktx)
    implementation(libs.lifecycle.runtime.compose)
    implementation(libs.work.runtime.ktx)

    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.compose)

    implementation(libs.zxing.core)
    implementation("${libs.jna.get()}@aar")

    implementation(libs.unifiedpush.connector)
    implementation(libs.unifiedpush.fcm)

    implementation(libs.coroutines.android)
}
