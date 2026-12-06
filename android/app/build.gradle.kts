import java.util.Properties

plugins {
    id("com.android.application")
}

// Release signing lives outside the repo: a keystore.properties with storeFile
// (relative to the properties file, or absolute), keyAlias and storePassword
// (keyPassword defaults to it), at $BREDVID_SIGNING or
// ~/.config/bredvid-signing/keystore.properties. Without it (or with an empty
// password) release builds come out unsigned; debug builds don't use it.
val signingFile = file(
    System.getenv("BREDVID_SIGNING")
        ?: "${System.getProperty("user.home")}/.config/bredvid-signing/keystore.properties"
)
val signing = Properties().apply {
    if (signingFile.isFile) signingFile.inputStream().use { load(it) }
}
val storePass: String = signing.getProperty("storePassword").orEmpty()

android {
    namespace = "com.ninjakatt.bredvid"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.ninjakatt.bredvid"
        minSdk = 30
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    signingConfigs {
        if (storePass.isNotEmpty()) {
            create("release") {
                storeFile = signingFile.parentFile.resolve(signing.getProperty("storeFile"))
                storePassword = storePass
                keyAlias = signing.getProperty("keyAlias")
                keyPassword = signing.getProperty("keyPassword") ?: storePass
            }
        }
    }

    buildTypes {
        release {
            signingConfig = signingConfigs.findByName("release")
        }
    }
}

dependencies {
    // JVM unit tests only (app/src/test); the app itself has no dependencies.
    testImplementation("junit:junit:4.13.2")
    // The real org.json for JVM tests; android.jar's copy is a stub that throws.
    testImplementation("org.json:json:20260814")
}
