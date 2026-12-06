#!/usr/bin/env bash
# Cross-builds bredvid.exe (the Windows tray app) on Linux with llvm-mingw.
#
#   ./build-windows.sh [release|debug] [extra cargo args]   (default: release)
#   ./build-windows.sh clippy                                (clippy -D warnings, same env)
#   ./build-windows.sh env                                   (print the env exports to eval)
#
# Recipe: skill tauri-windows-cross-build / plan/host-ui.md. Needs rustup target
# x86_64-pc-windows-gnullvm and llvm-mingw (LLVM_MINGW, default below). Prints the
# exe size and its DLL imports, and fails if it imports a non-system DLL
# (WebView2Loader.dll, libc++, libunwind, ...).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
TARGET=x86_64-pc-windows-gnullvm
LLVM_MINGW="${LLVM_MINGW:-/mnt/tank/toolchains/llvm-mingw-20261202-ucrt-ubuntu-22.04-x86_64}"
BIN="$LLVM_MINGW/bin"
[ -x "$BIN/x86_64-w64-mingw32-clang" ] || { echo "llvm-mingw not found at $LLVM_MINGW (set LLVM_MINGW)" >&2; exit 1; }
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"

export PATH="$BIN:$PATH"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER="$BIN/x86_64-w64-mingw32-clang"
# Static CRT: no libc++/libunwind DLLs next to the exe.
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS='-C target-feature=+crt-static'
export CC_x86_64_pc_windows_gnullvm="$BIN/x86_64-w64-mingw32-clang"
export CXX_x86_64_pc_windows_gnullvm="$BIN/x86_64-w64-mingw32-clang++"
export AR_x86_64_pc_windows_gnullvm="$BIN/llvm-ar"
# embed-resource (tauri-build's icon, manifest and version info) reads RC_<target>.
export RC_x86_64_pc_windows_gnullvm="$BIN/x86_64-w64-mingw32-windres"
export WINDRES_x86_64_pc_windows_gnullvm="$BIN/x86_64-w64-mingw32-windres"

MODE="${1:-release}"
[ $# -gt 0 ] && shift
cd "$HERE"
case "$MODE" in
  env)
    env | grep -E '^(PATH|CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_|CC_x86|CXX_x86|AR_x86|RC_x86|WINDRES_x86)' | sed 's/^/export /'
    exit 0 ;;
  clippy)
    exec cargo clippy --target "$TARGET" --all-targets "$@" -- -D warnings ;;
  release) FLAGS=(--release) ;;
  debug) FLAGS=() ;;
  *) echo "unknown mode $MODE (release, debug, clippy, env)" >&2; exit 2 ;;
esac

cargo build --target "$TARGET" "${FLAGS[@]}" "$@"
EXE="target/$TARGET/$MODE/bredvid.exe"
echo "--- $EXE"
ls -l "$EXE" | awk '{print $5 " bytes"}'
echo "--- DLL imports"
DLLS="$("$BIN/llvm-readobj" --coff-imports "$EXE" | sed -n 's/^ *Name: *\(.*\.[dD][lL][lL]\)$/\1/p' | sort -fu)"
echo "$DLLS"
# System DLLs and API sets only.
SYSTEM='^(api-ms-win-.*|advapi32|bcrypt|bcryptprimitives|cfgmgr32|combase|comctl32|comdlg32|crypt32|dwmapi|gdi32|gdiplus|imm32|iphlpapi|kernel32|mfplat|mf|mfreadwrite|msimg32|ntdll|ole32|oleaut32|propsys|secur32|setupapi|shcore|shell32|shlwapi|user32|userenv|uxtheme|version|winmm|ws2_32|d3d11|dxgi|dxva2|evr|uiautomationcore|wininet|winhttp)\.dll$'
BAD="$(echo "$DLLS" | tr 'A-Z' 'a-z' | grep -Ev "$SYSTEM" || true)"
if [ -n "$BAD" ]; then
  echo "--- NOT system DLLs:"; echo "$BAD"; exit 1
fi
echo "--- system DLLs only"
