plugins {
    id("com.android.application")
}

android {
    namespace = "fyi.jocke.bredvid"
    compileSdk = 36

    defaultConfig {
        applicationId = "fyi.jocke.bredvid"
        minSdk = 30
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }
}

dependencies {
    // JVM unit tests only (app/src/test); the app itself has no dependencies.
    testImplementation("junit:junit:4.13.2")
    // The real org.json for JVM tests; android.jar's copy is a stub that throws.
    testImplementation("org.json:json:20260814")
}
