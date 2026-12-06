fn main() {
    // The app is Windows-only for now; elsewhere only the plain modules (and
    // their tests) build, so skip Tauri's resource and context generation.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        tauri_build::build();
    }
}
