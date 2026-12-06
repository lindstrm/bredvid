#!/usr/bin/env bash
# Builds the Windows installer: installer/out/bredvid-setup-<version>.exe.
#
# It does not build Rust or the driver. It packs what is already built:
#   installer/build-installer.sh [--ui bredvid.exe] [--host bredvid-host.exe]
#                                [--driver DIR] [--version X.Y.Z]
# Defaults: host-ui/target/x86_64-pc-windows-gnullvm/release/bredvid.exe,
#           host/target/x86_64-pc-windows-gnullvm/release/bredvid-host.exe,
#           the display driver package deps.lock pins,
#           the version in host-ui/Cargo.toml.
# --driver DIR     use an unzipped bredvid-display artifact (or the same five files:
#                  bredvid_display.inf/.dll/.cat, install-local.ps1, nefconc.exe)
#                  instead of the pinned package; their sha256s are printed, not checked.
# Environment: BREDVID_UI_EXE, BREDVID_HOST_EXE, BREDVID_DRIVER_DIR, BREDVID_VERSION,
#   BREDVID_INSTALLER_CACHE      downloads (default /mnt/tank/toolchains/bredvid-installer-cache)
#   BREDVID_INSTALLER_TOOLCHAIN  Wine + Inno Setup (default /mnt/tank/toolchains/bredvid-installer)
#
# The driver only builds on Windows (MSVC + WDK), which GitHub Actions does
# (.github/workflows/driver.yml). An Actions artifact needs a signed-in gh and is
# deleted after 90 days, so one run's package is zipped once and published as an
# asset of a GitHub pre-release (driver-<sha>); deps.lock pins its URL and sha256
# like every other download. deps.lock says how to publish a newer one.
#
# Steps: download what deps.lock pins (checks sha256, fails on a mismatch),
# set up portable Wine with Inno Setup 6 on the first run, fill installer/build/
# (exes, adb, the driver package, install-local.ps1, nefconc), then compile
# bredvid.iss with ISCC under Wine.
# Needs: bash, curl, sha256sum, unzip, tar (xz), od; on the first run also
# xvfb-run (Inno Setup's own installer wants a display). No root, no sign-in.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(dirname "$here")
cache=${BREDVID_INSTALLER_CACHE:-/mnt/tank/toolchains/bredvid-installer-cache}
toolchain=${BREDVID_INSTALLER_TOOLCHAIN:-/mnt/tank/toolchains/bredvid-installer}
ui_exe=${BREDVID_UI_EXE:-$repo/host-ui/target/x86_64-pc-windows-gnullvm/release/bredvid.exe}
host_exe=${BREDVID_HOST_EXE:-$repo/host/target/x86_64-pc-windows-gnullvm/release/bredvid-host.exe}
driver_dir=${BREDVID_DRIVER_DIR:-}
version=${BREDVID_VERSION:-}
# What the installer needs from the driver package.
driver_files=(bredvid_display.inf bredvid_display.dll bredvid_display.cat install-local.ps1 nefconc.exe)

die() { echo "build-installer: $*" >&2; exit 1; }
step() { echo "== $*"; }

while [ $# -gt 0 ]; do
    case $1 in
        --ui) ui_exe=${2:?--ui needs a path}; shift 2 ;;
        --host) host_exe=${2:?--host needs a path}; shift 2 ;;
        --driver) driver_dir=${2:?--driver needs a folder}; shift 2 ;;
        --version) version=${2:?--version needs X.Y.Z}; shift 2 ;;
        -h | --help) awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; exit 0 ;;
        *) die "unknown argument: $1 (see --help)" ;;
    esac
done

for tool in curl sha256sum unzip tar xz od; do
    command -v "$tool" >/dev/null || die "$tool is missing"
done

if [ -z "$version" ]; then
    version=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$repo/host-ui/Cargo.toml" | head -n1)
fi
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "version '$version' isn't X.Y.Z"

for exe in "$ui_exe" "$host_exe"; do
    [ -f "$exe" ] || die "$exe not found (build it first, or pass --ui/--host)"
    [ "$(head -c2 "$exe")" = "MZ" ] || die "$exe isn't a Windows executable"
done

# ---------------------------------------------------------------- downloads
mkdir -p "$cache"

# fetch <name>: prints the cached file's path once its sha256 matches deps.lock.
fetch() {
    local name=$1 sha url file got
    read -r sha url < <(awk -v n="$name" '$1 == n { print $2, $3 }' "$here/deps.lock")
    [ -n "${url:-}" ] || die "deps.lock has no '$name'"
    file=$cache/${url##*/}
    if [ ! -f "$file" ]; then
        echo "   downloading $url" >&2
        curl -fL --retry 3 --silent --show-error -o "$file.part" "$url" || die "download failed: $url"
        mv "$file.part" "$file"
    fi
    got=$(sha256sum "$file" | cut -d' ' -f1)
    if [ "$got" != "$sha" ]; then
        mv -f "$file" "$file.mismatch"
        die "sha256 mismatch for $name ($url): got $got, deps.lock says $sha; moved it to $file.mismatch"
    fi
    echo "   ok  $name  $sha  ${file##*/}" >&2
    printf '%s\n' "$file"
}

step "dependencies (deps.lock, cache $cache)"
adb_zip=$(fetch platform-tools)
inno_exe=$(fetch innosetup)
wine_tar=$(fetch wine)
if [ -n "$driver_dir" ]; then
    [ -d "$driver_dir" ] || die "--driver $driver_dir isn't a folder"
    for f in "${driver_files[@]}"; do
        [ -f "$driver_dir/$f" ] || die "--driver $driver_dir has no $f"
        echo "   driver $f  $(sha256sum "$driver_dir/$f" | cut -d' ' -f1)  (from --driver, not checked)"
    done
else
    # The pinned package's zip (checked by fetch), unpacked next to it in the cache.
    driver_zip=$(fetch driver)
    driver_dir=${driver_zip%.zip}
    rm -rf "$driver_dir"
    mkdir -p "$driver_dir"
    unzip -q "$driver_zip" -d "$driver_dir"
    for f in "${driver_files[@]}"; do
        [ -f "$driver_dir/$f" ] || die "${driver_zip##*/} has no $f"
    done
fi
# WUDFHost refuses a driver signed on the PC if its DLL demands an embedded signature
# (/INTEGRITYCHECK, IMAGE_DLLCHARACTERISTICS_FORCE_INTEGRITY = 0x80): the PE header's
# DllCharacteristics, 70 bytes into the optional header.
dll=$driver_dir/bredvid_display.dll
[ "$(head -c2 "$dll")" = "MZ" ] || die "$dll isn't a Windows DLL"
pe=$(od -An -tu4 -j60 -N4 "$dll" | tr -d ' ')
characteristics=$(od -An -tu2 -j$((pe + 24 + 70)) -N2 "$dll" | tr -d ' ')
(( (characteristics & 0x80) == 0 )) || die "$dll is linked with /INTEGRITYCHECK; Windows won't load it signed on the PC"
printf '   driver DLL characteristics 0x%04X (no /INTEGRITYCHECK)\n' "$characteristics"

# ---------------------------------------------------------------- toolchain
wine_dir=$toolchain/$(basename "$wine_tar" .tar.xz)
prefix=$toolchain/prefix
wine=$wine_dir/bin/wine
wineserver=$wine_dir/bin/wineserver
inno_ver=$(basename "$inno_exe" .exe) # innosetup-6.7.4
iscc_unix=$prefix/drive_c/$inno_ver/ISCC.exe
iscc_win="C:\\$inno_ver\\ISCC.exe"

export WINEPREFIX=$prefix
export WINEDEBUG=-all
# No Mono/Gecko install prompts, no menu entries or file associations on the host.
export WINEDLLOVERRIDES="mscoree=;mshtml=;winemenubuilder.exe=d"
unset DISPLAY WAYLAND_DISPLAY

started_wine=0
cleanup() { if [ "$started_wine" = 1 ]; then "$wineserver" -k 2>/dev/null || true; fi; }
trap cleanup EXIT

step "toolchain ($toolchain)"
mkdir -p "$toolchain"
if [ ! -x "$wine" ]; then
    echo "   unpacking $(basename "$wine_tar")"
    tar -xJf "$wine_tar" -C "$toolchain"
    [ -x "$wine" ] || die "no $wine after unpacking $wine_tar"
fi
if [ ! -f "$iscc_unix" ]; then
    started_wine=1
    if [ ! -f "$prefix/system.reg" ]; then
        echo "   creating the Wine prefix"
        "$wine" wineboot -i >/dev/null 2>&1 || die "wineboot failed"
        "$wineserver" -w
    fi
    echo "   installing $inno_ver into the prefix"
    # Setup creates windows even when very silent, so it gets a throwaway X
    # server (xvfb-run starts and stops it). ISCC itself needs no display.
    command -v xvfb-run >/dev/null || die "xvfb-run (Xvfb) is needed once, to install Inno Setup"
    xvfb-run -a "$wine" "$inno_exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /CURRENTUSER \
        "/DIR=C:\\$inno_ver" /NOICONS "/LOG=C:\\$inno_ver-install.log" >/dev/null 2>&1 ||
        die "the Inno Setup installer failed; see $prefix/drive_c/$inno_ver-install.log"
    "$wineserver" -k 2>/dev/null || true
    [ -f "$iscc_unix" ] || die "ISCC.exe isn't in $prefix/drive_c/$inno_ver after installing"
fi
echo "   $iscc_unix"

# ---------------------------------------------------------------- build dir
build=$here/build
step "staging $build"
rm -rf "$build"
mkdir -p "$build/app" "$build/driver" "$build/licenses"

cp "$ui_exe" "$build/app/bredvid.exe"
cp "$host_exe" "$build/app/bredvid-host.exe"
unzip -q -j "$adb_zip" platform-tools/adb.exe platform-tools/AdbWinApi.dll platform-tools/AdbWinUsbApi.dll -d "$build/app"
unzip -q -p "$adb_zip" platform-tools/NOTICE.txt >"$build/licenses/android-platform-tools-NOTICE.txt"
for f in "${driver_files[@]}"; do
    cp "$driver_dir/$f" "$build/driver/$f"
done
cp "$repo/driver/LICENSE-APACHE" "$build/licenses/bredvid-display-LICENSE-APACHE.txt"
cp "$here/THIRD-PARTY-NOTICES.txt" "$build/THIRD-PARTY-NOTICES.txt"
cp "$repo/host-ui/icons/icon.ico" "$build/bredvid.ico"

# ---------------------------------------------------------------- compile
winpath() { local p=$1; printf 'Z:%s' "${p//\//\\}"; }
out=$here/out
mkdir -p "$out"
name=bredvid-setup-$version
rm -f "$out/$name.exe"

step "compiling bredvid.iss (Inno Setup $inno_ver under Wine)"
started_wine=1
set +e
"$wine" "$iscc_win" "/DAppVersion=$version" "/DBuildDir=$(winpath "$build")" \
    "/O$(winpath "$out")" "/F$name" "$(winpath "$here/bredvid.iss")" 2>&1 |
    tr -d '\r' >"$build/iscc.log"
status=${PIPESTATUS[0]}
set -e
"$wineserver" -w
grep -i -E '^(warning|error)|warning:|error|successful compile' "$build/iscc.log" | sed 's/^/   /' || true
[ "$status" -eq 0 ] || die "ISCC failed with exit code $status (log: $build/iscc.log)"
[ -f "$out/$name.exe" ] || die "ISCC succeeded but $out/$name.exe is missing"

warnings=$(grep -c -i 'warning' "$build/iscc.log" || true)
step "done"
echo "   $out/$name.exe"
echo "   size   $(stat -c %s "$out/$name.exe") bytes"
echo "   sha256 $(sha256sum "$out/$name.exe" | cut -d' ' -f1)"
echo "   ISCC warnings: $warnings (log: $build/iscc.log)"
