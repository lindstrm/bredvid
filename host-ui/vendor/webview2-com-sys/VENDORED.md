# Vendored webview2-com-sys 0.39.1 (patched)

Upstream: https://github.com/wravery/webview2-rs (crate `webview2-com-sys` 0.39.1 from crates.io),
MIT licensed (`LICENSE`, copied from the upstream repository).
`x64/WebView2LoaderStatic.lib` and `x64/WebView2Loader.dll.lib` are Microsoft's WebView2 SDK loader
libraries as shipped inside the upstream crate (from the `Microsoft.Web.WebView2` NuGet package; see
that package's LICENSE.txt for their terms).

Why: on `*-windows-gnu*` targets upstream links `WebView2Loader.dll`, which is not a system DLL, so the
exe would need it next to it. This copy links Microsoft's static loader on `x86_64-pc-windows-gnullvm`
instead, so `bredvid.exe` needs only system DLLs. Wired in through `[patch.crates-io]` in
`host-ui/Cargo.toml`.

Changes from upstream (all marked `BREDVID PATCH`):
- `src/lib.rs`: the `link_webview2!` macro links `WebView2LoaderStatic` (kind = static) also for
  `all(target_env = "gnu", target_abi = "llvm")`.
- `build.rs`: on gnullvm, copies `WebView2LoaderStatic.lib` to `libWebView2LoaderStatic.a` (rustc on
  `*-gnu` only searches `lib*.a` for static libs), compiles `shim/msvc_shim.c` with `cc`, and links
  ole32 + uuid. Missing arch files are skipped.
- `shim/msvc_shim.c`: the MSVC runtime pieces the static loader's objects need and mingw lacks
  (MSVC-mangled new/delete + std::nothrow, thread-safe statics `_Init_thread_*`, `__security_cookie`
  and `__security_check_cookie`).
- Trimmed: the `arm64/` and `x86/` folders and `x64/WebView2Loader.dll` (not needed for x64 builds).

Recipe and background: the `tauri-windows-cross-build` skill / `plan/host-ui.md`.
