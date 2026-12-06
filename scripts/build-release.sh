#!/bin/bash
# Build, package and publish a LightTouch release for every platform. Each step works in a release
# workspace ($LT_RELEASE_ROOT/release-X.Y.Z) from worktrees of the release tags, so the checkouts you
# work in are never built from. See docs/BUILDING.md, "Release builds".
#
#   scripts/build-release.sh VERSION [STEP...]        e.g. scripts/build-release.sh 0.0.9
#
#   prepare   worktrees app/ and engine/ at tags vX.Y.Z (here) and lighttouch-vX.Y.Z (qemu-ios)
#   android   non-debuggable arm64 APK carrying the guest tools ($LT_GUEST_TOOLS)
#   windows   the engine + FFmpeg cross-built with MinGW
#   linux     the engine in the Debian 11 image (Docker), with the USB bridge and the libraries both load
#   desktop   the desktop app (docs/DESKTOP.md) as a Linux AppImage and a Windows .exe, from the linux and windows
#             steps' engines
#   macos     the engine and the desktop app on the Mac ($LT_MAC) over ssh, from the pushed commits (LT_MAC=local: on
#             this Mac, as CI does)
#   finish    source archives, guest tools, SHA256SUMS, RELEASE-MANIFEST.json (status from
#             LT_PRERELEASE), NOTES.md checksums
#   publish   push both tags and create the GitHub release from out/NOTES.md (a pre-release unless
#             LT_PRERELEASE=false)
#
# With no STEP it runs prepare through finish, skipping the steps already done (a .done-STEP file in
# the workspace); naming a step runs it again. publish only runs when named. Write out/NOTES.md
# (title on its first line, CHECKSUMS where the checksum block goes) before finish.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$REPO/scripts/build.env" ] && . "$REPO/scripts/build.env"

D=$HOME/Documents/LightTouch-Development
: "${QEMU_IOS:=$HOME/git-projects/qemu-ios}"                         # engine repository (tags, subprojects)
: "${LT_INPUTS:=$D/port-workspace/builds}"                           # prebuilt inputs, as for scripts/build.sh
: "${LT_RELEASE_ROOT:=$D}"                                           # workspaces go in release-X.Y.Z here
: "${LT_GUEST_TOOLS:=}"                                              # guest tools shipped and bundled; empty: built on $LT_MAC
: "${LT_LINUX_INPUTS:=$LT_INPUTS/linux-desktop/bullseye-build01}"    # deps-full/ crypto/ mobile-private-runtime-ui15/
: "${LT_LINUX_IMAGE:=lighttouch-bullseye-collector08}"               # Debian 11 build image
: "${LT_APPIMAGE_TOOLS:=$LT_INPUTS/linux-desktop/dependencies/appimagetool-pinned01}"
: "${LT_LINUX_PGO:=$LT_INPUTS/backend/pgo/engine-linux-gcc10}"   # the Linux engine's GCC profile (.gcda folder); off: none
: "${LT_WIN_PGO:=$LT_INPUTS/backend/pgo/engine-windows-gcc13}"  # the Windows engine's GCC profile (.gcda folder); off: none
: "${LT_LINUX_CPUS:=$(nproc 2>/dev/null || sysctl -n hw.ncpu)}"     # the Linux build container's CPUs and jobs
: "${LT_WIN_DEPS:=$D/win-inputs/win-deps}"   # MinGW sysroot (fetch-inputs.py $D/win-inputs msys2; copied, FFmpeg installs into it)
: "${LT_WIN_INPUTS:=$LT_INPUTS/windows-native}"                      # services-mobile01/ (an older prebuilt USB bridge, for LT_WIN_USB)
: "${LT_FFMPEG_ARCHIVE:=$LT_INPUTS/backend/deps-linux/ffmpeg-9.0.1.tar.xz}"   # checked by its SHA-256
# libx264 for the Windows and macOS engines' FFmpeg (fetch-inputs.py ROOT x264 saves it here under ROOT=LT_INPUTS/..)
: "${LT_X264_ARCHIVE:=$LT_INPUTS/backend/deps-linux/x264-b35605ace3ddf7c1a5d67a2eb553f034aef41d55.tar.bz2}"
: "${LT_MAC:=}"                                                      # user@host of the Mac; local: this machine is one
: "${LT_MAC_ROOT:=Documents}"                                        # on the Mac, relative to home
: "${LT_MAC_PYTHON:=/opt/homebrew/bin/python3.13}"
: "${LT_MAC_OPENSSL:=/opt/homebrew/opt/openssl@3}"
: "${LT_MAC_VENDOR:=/Applications/Light Touch.app/Contents}"         # LightTouchMac app: its USB bridge (MacOS/usbmuxd)
: "${LT_PRERELEASE:=true}"
: "${LT_DESKTOP_NOTICES:=$D/desktop/notices}"                        # linux/ and windows/, each engine/ and usb/
: "${ANDROID_HOME:=$HOME/Android/Sdk}"
export QEMU_IOS LT_INPUTS ANDROID_HOME LT_PRERELEASE

[ $# -ge 1 ] || { sed -n 2,23p "$0"; exit 2; }
case "$1" in -h|--help) sed -n 2,23p "$0"; exit 0 ;; esac
VER=${1#v}; V=v$VER; shift
R=$LT_RELEASE_ROOT/release-$VER
OUTD=$R/out
GH_APP=https://github.com/blake-lucas/LightTouch.git
GH_ENGINE=https://github.com/blake-lucas/qemu-ios.git
# Subprojects meson would download; copied in from $QEMU_IOS (git ignores them).
SUBPROJECTS="berkeley-softfloat-3 berkeley-testfloat-3 keycodemapdb dtc slirp"
log() { printf '== %s: %s\n' "$V" "$*"; }
need() { [ -e "$1" ] || { echo "missing $2: $1" >&2; exit 1; }; }
rev() { git -C "$1" rev-parse HEAD; }
# $2: the pinned engine notices $1 (LT_DESKTOP_NOTICES) plus what the engine's FFmpeg now carries: libx264 and
# FFmpeg's GPL (it is built with --enable-gpl for libx264).
engine_notices() {
    rm -rf "$2"; cp -a "$1" "$2"; mkdir -p "$2/x264" "$2/ffmpeg"
    tar -xjf "$LT_X264_ARCHIVE" -C "$2/x264" --strip-components=1 --wildcards --no-wildcards-match-slash '*/COPYING' '*/AUTHORS'
    tar -xJf "$LT_FFMPEG_ARCHIVE" -C "$2/ffmpeg" --strip-components=1 --wildcards --no-wildcards-match-slash \
        '*/COPYING.GPLv2' '*/LICENSE.md'
}

step_prepare() {
    local app_rev engine_rev
    app_rev=$(git -C "$REPO" rev-parse --verify -q "$V^{commit}") || { echo "tag $V first (git tag $V)" >&2; exit 1; }
    engine_rev=$(git -C "$QEMU_IOS" rev-parse --verify -q "lighttouch-$V^{commit}") ||
        { echo "tag lighttouch-$V in $QEMU_IOS first" >&2; exit 1; }
    # The Mac fetches the commits from GitHub.
    [ -n "$(git -C "$REPO" branch -r --contains "$app_rev")" ] || { echo "push $V's commit first" >&2; exit 1; }
    [ -n "$(git -C "$QEMU_IOS" branch -r --contains "$engine_rev")" ] || { echo "push lighttouch-$V's commit first" >&2; exit 1; }
    mkdir -p "$OUTD"
    [ -e "$R/app" ] || git -C "$REPO" worktree add -q --detach "$R/app" "$app_rev"
    [ -e "$R/engine" ] || git -C "$QEMU_IOS" worktree add -q --detach "$R/engine" "$engine_rev"
    [ "$(rev "$R/app")" = "$app_rev" ] && [ "$(rev "$R/engine")" = "$engine_rev" ] ||
        { echo "$R/app or $R/engine is not at the tags; remove the worktree and rerun" >&2; exit 1; }
    for p in $SUBPROJECTS; do
        need "$QEMU_IOS/subprojects/$p" "subproject $p (configure the engine once in $QEMU_IOS)"
        rm -rf "$R/engine/subprojects/$p"; cp -a "$QEMU_IOS/subprojects/$p" "$R/engine/subprojects/"
    done
    # meson applies a wrap's diff_files only when it fetches the subproject, so the copy must be patched already.
    grep -q udp_refuse_dns "$R/engine/subprojects/slirp/src/udp.c" ||
        { echo "$QEMU_IOS/subprojects/slirp lacks libslirp-restricted-dns.patch: configure the engine there afresh" >&2; exit 1; }
    grep -qF "(revents & SLIRP_POLL_HUP) && !(so->so_state & SS_FCANTRCVMORE)" "$R/engine/subprojects/slirp/src/slirp.c" ||
        { echo "$QEMU_IOS/subprojects/slirp lacks libslirp-unix-hup.patch: configure the engine there afresh" >&2; exit 1; }
    grep -q "even while restricted" "$R/engine/subprojects/slirp/src/bootp.c" ||
        { echo "$QEMU_IOS/subprojects/slirp lacks libslirp-restricted-dhcp.patch: configure the engine there afresh" >&2; exit 1; }
    for w in app engine; do
        [ -z "$(git -C "$R/$w" status --porcelain --untracked-files=all)" ] || { echo "$R/$w is not clean" >&2; exit 1; }
    done
    echo "app $app_rev, engine $engine_rev"
}

step_android() {
    # The itpacks new devices get, plus the helpers firmwarekit installs when the app prepares an IPSW (it_seal …),
    # built from this release's engine.
    if [ -z "$LT_GUEST_TOOLS" ]; then
        QEMU_IOS="$R/engine" bash "$R/app/scripts/build.sh" firmware-tools
        LT_GUEST_TOOLS=$R/app/build/firmware-tools
    fi
    for f in armv6.itpack armv7.itpack it_seal; do need "$LT_GUEST_TOOLS/$f" "guest tools"; done
    # A release engine converts media: its prefix must have libx264 (build-deps.py from 0.0.16 on).
    need "$LT_INPUTS/backend/deps/arm64-v8a/prefix/lib/libx264.a" "an Android dependency prefix with libx264"
    QEMU_IOS="$R/engine" LT_GUEST_TOOLS="$LT_GUEST_TOOLS" LT_DEBUGGABLE=false \
        LT_SOURCE_REFERENCE="${LT_SOURCE_REFERENCE:-https://github.com/blake-lucas/LightTouch/tree/$V}" \
        bash "$R/app/scripts/build.sh" --clean android
    local apk=$OUTD/LightTouch-$V-android-arm64.apk aapt
    cp "$R/app/build/android/LightTouch-debug.apk" "$apk"
    aapt=$(ls -d "$ANDROID_HOME"/build-tools/*/aapt | tail -1)
    if "$aapt" dump xmltree "$apk" AndroidManifest.xml | grep -q 'android:debuggable.*0xffffffff'; then
        echo "$apk is debuggable" >&2; exit 1
    fi
    # CI builds of a commit between releases carry a version label of their own (LT_CHECK_VERSION=false).
    if [ "${LT_CHECK_VERSION:-true}" != false ]; then
        "$aapt" dump badging "$apk" | grep -E "^package:" | grep -q "versionName='$VER'" ||
            { echo "$apk is not versionName $VER" >&2; exit 1; }
    fi
    echo "$apk"
}

step_windows() {
    need "$LT_WIN_DEPS/sysroot" "Windows dependency sysroot"; need "$LT_FFMPEG_ARCHIVE" "FFmpeg 9.0.1 archive"
    need "$LT_X264_ARCHIVE" "x264 archive"
    rm -rf "$R/win-cross" "$R/win-deps"
    cp -a "$LT_WIN_DEPS" "$R/win-deps"
    local pgo=
    [ "$LT_WIN_PGO" != off ] && [ -d "$LT_WIN_PGO" ] && pgo=$LT_WIN_PGO
    LT_ENGINE_PGO=$pgo bash "$R/app/Windows/tools/build-engine.sh" "$R/engine" "$R/win-deps" "$R/win-cross" \
        "$LT_FFMPEG_ARCHIVE" "$LT_X264_ARCHIVE" > "$R/windows-engine.log" 2>&1 || { tail -30 "$R/windows-engine.log" >&2; exit 1; }
    need "$R/win-cross/engine/qemu-system-arm.exe.rsp" "the engine's link (keeprsp)"
    echo "$R/win-cross/engine"
}

step_linux() {
    local b=$R/linux-build mounts=() d p usb=$LT_LINUX_INPUTS/mobile-private-runtime-ui15
    # The prebuilt prefixes go where they were built: their pkg-config files name /build/<dir>.
    need "$LT_LINUX_INPUTS/deps-full/prefix/lib/libx264.a" "a Linux deps-full with libx264 (scripts/release/build-linux-inputs.sh)"
    for p in deps-full crypto; do
        need "$LT_LINUX_INPUTS/$p" "Linux input $p"
        mounts+=(--mount "type=bind,src=$LT_LINUX_INPUTS/$p,dst=/build/$p,readonly")
    done
    # The USB bridge's prefix: the prebuilt one while its recipe (patches included) is this release's, else built
    # from source by scripts/build.sh linux-usb.
    if ! python3 "$R/app/Linux/packaging/build-mobile-deps.py" "$usb" --matches; then
        echo "linux: $usb is older than the USB bridge's recipe; building it" >&2
        LT_LINUX_IMAGE=$LT_LINUX_IMAGE bash "$R/app/scripts/build.sh" linux-usb > /dev/null
        usb=$R/app/build/obj/linux-usb
    fi
    mounts+=(--mount "type=bind,src=$usb,dst=/build/mobile-private-runtime-ui15,readonly")
    # The worktrees' .git files point into these repositories (and their object alternates).
    for d in "$(git -C "$R/app" rev-parse --path-format=absolute --git-common-dir)" \
             "$(git -C "$R/engine" rev-parse --path-format=absolute --git-common-dir)"; do
        mounts+=(--mount "type=bind,src=$d,dst=$d,readonly")
        if [ -f "$d/objects/info/alternates" ]; then
            while read -r a; do mounts+=(--mount "type=bind,src=$a,dst=$a,readonly"); done < "$d/objects/info/alternates"
        fi
    done
    # The engine profile (scripts/release/linux-inner.sh uses it when /pgo is there).
    [ "$LT_LINUX_PGO" != off ] && [ -d "$LT_LINUX_PGO" ] && mounts+=(--mount "type=bind,src=$LT_LINUX_PGO,dst=/pgo,readonly")
    # Earlier runs leave root-owned files.
    [ -d "$b" ] && docker run --rm -v "$b:/b" "$LT_LINUX_IMAGE" sh -c 'rm -rf /b/* /b/.[!.]*'
    mkdir -p "$b"
    docker rm -f "lt-$V-linux" > /dev/null 2>&1 || true
    timeout 5400 docker run --name "lt-$V-linux" --rm --network none --memory=8g --memory-swap=8g --cpus="$LT_LINUX_CPUS" --pids-limit=256 \
        --cap-drop ALL --cap-add CHOWN --cap-add DAC_OVERRIDE --cap-add FOWNER --security-opt no-new-privileges \
        --mount "type=bind,src=$R/app,dst=/src/app,readonly" \
        --mount "type=bind,src=$R/engine,dst=$R/engine,readonly" \
        --mount "type=bind,src=$b,dst=/build" "${mounts[@]}" \
        -e "LT_JOBS=$LT_LINUX_CPUS" -e "QEMU_SOURCE=$R/engine" -e "EXPECTED_QEMU_REV=$(rev "$R/engine")" -e "EXPECTED_APP_REV=$(rev "$R/app")" \
        "$LT_LINUX_IMAGE" /bin/sh /src/app/scripts/release/linux-inner.sh > "$R/linux.log" 2>&1 ||
        { tail -30 "$R/linux.log" >&2; exit 1; }
    ls -1 "$b/runtime" "$b/runtime/lib"
}

step_desktop() {
    local d=$R/desktop a=$R/linux-build/runtime sysroot=$R/win-deps/sysroot
    local tools=${LT_GUEST_TOOLS:-$R/app/build/firmware-tools} n=$LT_DESKTOP_NOTICES
    need "$a/libqemu-arm.so" "Linux engine (run the linux step)"
    need "$R/win-cross/engine/qemu-system-arm.exe.rsp" "Windows engine build (run the windows step)"
    need "$R/engine/contrib/portable/make-shared-windows.py" "the engine's Windows DLL relink (qemu-ios dev/desktop)"
    need "$tools" "guest tools"; need "$LT_FFMPEG_ARCHIVE" "FFmpeg 9.0.1 archive"; need "$LT_X264_ARCHIVE" "x264 archive"
    rm -rf "$d"; mkdir -p "$d"
    engine_notices "$n/linux/engine" "$d/notices-linux-engine"
    engine_notices "$n/windows/engine" "$d/notices-windows-engine"
    bash "$R/app/scripts/release/build-desktop-linux.sh" > "$R/desktop-linux.log" 2>&1 ||
        { tail -30 "$R/desktop-linux.log" >&2; exit 1; }
    # The engine and the USB bridge from the linux step, with the libraries they load beyond the base system.
    python3 "$R/app/scripts/release/package-desktop.py" "$d/LightTouch-$V-Linux-x86_64" --os linux \
        --app "$R/app/target/bullseye/release/lighttouch" --firmwarekit "$R/app/target/bullseye/release/firmwarekit" \
        --engine "$a/libqemu-arm.so" --usbmuxd "$a/usbmuxd-qemu" --guest-tools "$tools" \
        --lib "$a/lib" --lib "$R/app/target/bullseye/sdl" --notices "engine=$d/notices-linux-engine" --notices "usb=$n/linux/usb" \
        --notices "sdl=$R/app/target/bullseye/sdl-notices" --group-source "engine=$GH_ENGINE" \
        --appimage "$LT_APPIMAGE_TOOLS" > "$R/desktop-linux-package.log" 2>&1 ||
        { tail -30 "$R/desktop-linux-package.log" >&2; exit 1; }
    # Windows: the windows step's engine build relinked as a DLL, its DLL closure, and the app cross-built.
    python3 "$R/engine/contrib/portable/make-shared-windows.py" "$R/win-cross/engine" "$d/win-engine" \
        > "$R/desktop-windows.log" 2>&1 || { tail -30 "$R/desktop-windows.log" >&2; exit 1; }
    python3 "$R/app/Windows/tools/package-runtime.py" --engine "$d/win-engine/libqemu-arm.dll" \
        --dll-dir "$sysroot/mingw64/bin" --dll-dir "$sysroot/codec/bin" --destination "$d/win-runtime" \
        >> "$R/desktop-windows.log" 2>&1 || { tail -30 "$R/desktop-windows.log" >&2; exit 1; }
    (cd "$R/app" && CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc-posix CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++-posix \
        AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar cargo build --release --locked --target x86_64-pc-windows-gnu \
        -p lighttouch -p lighttouch-firmware --features lighttouch-services/vendored-openssl) >> "$R/desktop-windows.log" 2>&1 ||
        { tail -30 "$R/desktop-windows.log" >&2; exit 1; }
    # The engine's runtime goes last, so its libwinpthread (which the engine and libstdc++ import from) wins over the
    # older one beside the USB bridge; package-desktop checks the bridge still finds what it imports.
    # The USB bridge: LT_WIN_USB (a bin/ and licenses/ folder, such as $LT_WIN_INPUTS/services-mobile01), else built
    # from source with this repository's patches (scripts/build.sh windows-usb).
    local w=$R/app/target/x86_64-pc-windows-gnu/release usb=${LT_WIN_USB:-}
    if [ -z "$usb" ]; then
        bash "$R/app/scripts/build.sh" windows-usb > /dev/null
        usb=$R/app/build/windows/usb
    fi
    local services=$usb/bin
    python3 "$R/app/scripts/release/package-desktop.py" "$d/LightTouch-$V-Windows-x86_64" --os windows \
        --app "$w/lighttouch.exe" --firmwarekit "$w/firmwarekit.exe" --engine "$d/win-engine/libqemu-arm.dll" \
        --usbmuxd "$services/lighttouch-usbmuxd.exe" --guest-tools "$tools" --lib "$services" --lib "$d/win-runtime" \
        --notices "engine=$d/notices-windows-engine" --notices "usb=$usb/licenses" --group-source "engine=$GH_ENGINE" --onefile \
        > "$R/desktop-windows-package.log" 2>&1 || { tail -30 "$R/desktop-windows-package.log" >&2; exit 1; }
    cp "$d/LightTouch-$V-Linux-x86_64.AppImage" "$d/LightTouch-$V-Windows-x86_64.exe" "$OUTD/"
    ls -1 "$OUTD"/*.AppImage "$OUTD"/*Windows*.exe
}

# The Mac's shell over ssh, or this machine's when LT_MAC=local (a macOS CI runner); paths are relative to its home.
mac_sh() { if [ "$LT_MAC" = local ]; then (cd && bash -c "$1"); else ssh "$LT_MAC" "$1"; fi; }
mac_put() { if [ "$LT_MAC" = local ]; then rsync -a "$1" "$HOME/$2"; else rsync -a "$1" "$LT_MAC:$2"; fi; }
mac_get() { if [ "$LT_MAC" = local ]; then cp "$HOME/$1" "$2"; else scp -q "$LT_MAC:$1" "$2"; fi; }

step_macos() {
    [ -n "$LT_MAC" ] || { echo "the macOS build runs on a Mac: set LT_MAC=user@host (or local on one)" >&2; exit 1; }
    local m="$LT_MAC_ROOT/LightTouch-Release-$VER" out=LightTouch-$V-macOS-arm64 app_rev engine_rev
    local tools=${LT_GUEST_TOOLS:-$R/app/build/firmware-tools} n=$LT_DESKTOP_NOTICES ff x264
    need "$tools" "guest tools"; need "$LT_FFMPEG_ARCHIVE" "FFmpeg 9.0.1 archive"; need "$LT_X264_ARCHIVE" "x264 archive"
    need "$n/linux/engine/qemu-ios" "engine notices"; need "$n/linux/usb" "USB bridge notices"
    app_rev=$(rev "$R/app"); engine_rev=$(rev "$R/engine"); ff=$(basename "$LT_FFMPEG_ARCHIVE") x264=$(basename "$LT_X264_ARCHIVE")
    mac_sh "set -e; rm -rf $m; mkdir -p $m/notices/engine; cd $m
        git init -q app; git -C app fetch -q --depth 1 $GH_APP $app_rev; git -C app checkout -q --detach FETCH_HEAD
        git init -q qemu; git -C qemu fetch -q --depth 1 $GH_ENGINE $engine_rev; git -C qemu checkout -q --detach FETCH_HEAD"
    for p in $SUBPROJECTS; do mac_put "$R/engine/subprojects/$p" "$m/qemu/subprojects/"; done
    mac_put "$tools/" "$m/guest-tools/"
    mac_put "$n/linux/engine/qemu-ios" "$m/notices/engine/"
    mac_put "$n/linux/usb/" "$m/notices/usb/"
    mac_put "$LT_FFMPEG_ARCHIVE" "$m/"
    mac_put "$LT_X264_ARCHIVE" "$m/"
    # The engine links an FFmpeg with only the codecs it uses; the USB bridge is the LightTouchMac app's ($LT_MAC_VENDOR). The
    # packager bundles the Homebrew libraries both load, with their licence files, and signs the app ad hoc.
    mac_sh "export PATH=\$HOME/.cargo/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin; cd $m
        caffeinate -s $LT_MAC_PYTHON app/macOS/build-engine.py --qemu-source \$PWD/qemu --output \$PWD/engine --python $LT_MAC_PYTHON \
            --openssl-prefix $LT_MAC_OPENSSL --ffmpeg-archive \$PWD/$ff --x264-archive \$PWD/$x264 > engine.log 2>&1 || { tail -30 engine.log; exit 1; }
        brew list sdl2 > /dev/null 2>&1 || brew install sdl2 > /dev/null
        brew list sdl3 > /dev/null 2>&1 || brew install sdl3 > /dev/null
        (cd app && caffeinate -s cargo build --release --locked -p lighttouch -p lighttouch-firmware \
            --features lighttouch-services/vendored-openssl) > app.log 2>&1 || { tail -30 app.log; exit 1; }
        $LT_MAC_PYTHON -B app/scripts/release/package-desktop.py \$PWD/LightTouch.app --os macos --app app/target/release/lighttouch \
            --firmwarekit app/target/release/firmwarekit --engine engine/libqemu-arm.dylib --usbmuxd '$LT_MAC_VENDOR/MacOS/usbmuxd' \
            --guest-tools guest-tools --lib \$(brew --prefix sdl2)/lib/libSDL2-2.0.0.dylib --lib \$(brew --prefix sdl3)/lib/libSDL3.dylib \
            --notices engine=\$PWD/notices/engine --notices usb=\$PWD/notices/usb \
            --group-source engine=$GH_ENGINE > package.log 2>&1 || { tail -30 package.log; exit 1; }
        codesign --verify --deep --strict LightTouch.app
        # Homebrew's SDL2 is sdl2-compat, which loads SDL 3 as it loads, from beside it (@loader_path/libSDL3.dylib), and
        # aborts without it: the app quit as the Controls window opened. Load the bundled one as the app would.
        $LT_MAC_PYTHON -c 'import ctypes, sys; ctypes.CDLL(sys.argv[1])' LightTouch.app/Contents/Frameworks/libSDL2-2.0.0.dylib
        ditto -c -k --keepParent LightTouch.app $out.zip"
    mac_get "$m/$out.zip" "$OUTD/"
    echo "$OUTD/$out.zip"
}

step_finish() {
    python3 "$R/app/scripts/release/finish.py" "$R" "$V" "${LT_GUEST_TOOLS:-$R/app/build/firmware-tools}"
    (cd "$OUTD" && sha256sum -c --quiet SHA256SUMS)
    if [ ! -f "$OUTD/NOTES.md" ]; then echo "next: write $OUTD/NOTES.md (with CHECKSUMS), then rerun finish"
    elif grep -q CHECKSUMS "$OUTD/NOTES.md"; then echo "NOTES.md still has CHECKSUMS" >&2; exit 1; fi
}

step_publish() {
    local notes=$OUTD/NOTES.md title assets=()
    need "$notes" "release notes"
    grep -q CHECKSUMS "$notes" && { echo "run finish first: NOTES.md has no checksums" >&2; exit 1; }
    title=$(head -1 "$notes" | sed 's/^# *//')
    for f in LightTouch-$V-android-arm64.apk LightTouch-$V-Linux-x86_64.AppImage LightTouch-$V-Windows-x86_64.exe \
             LightTouch-$V-macOS-arm64.zip armv6.itpack armv7.itpack LightTouch-$V-source.tar.gz qemu-ios-$V-source.tar.gz \
             SHA256SUMS RELEASE-MANIFEST.json LICENSE.txt; do need "$OUTD/$f" "package"; assets+=("$OUTD/$f"); done
    (cd "$OUTD" && sha256sum -c --quiet SHA256SUMS)
    git -C "$REPO" push -q origin "$V"
    git -C "$QEMU_IOS" push -q origin "lighttouch-$V"
    local pre=(); [ "$LT_PRERELEASE" = true ] && pre=(--prerelease)
    (cd "$REPO" && gh release create "$V" --verify-tag "${pre[@]}" --title "$title" --notes-file "$notes" "${assets[@]}")
}

steps=("$@"); auto=0
if [ ${#steps[@]} = 0 ]; then steps=(prepare android windows linux desktop macos finish); auto=1; fi
for s in "${steps[@]}"; do
    case "$s" in prepare|android|windows|linux|desktop|macos|finish|publish) ;; *) echo "unknown step: $s" >&2; exit 2 ;; esac
done
mkdir -p "$R" "$OUTD"
for s in "${steps[@]}"; do
    if [ $auto = 1 ] && [ -f "$R/.done-$s" ]; then log "$s already done"; continue; fi
    log "$s"; rm -f "$R/.done-$s"
    "step_$s"
    date -u +%FT%TZ > "$R/.done-$s"
done
