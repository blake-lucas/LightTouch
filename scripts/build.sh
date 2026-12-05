#!/bin/bash
# One development build entry point: the engines, firmwarekit, the Android APK, and (on a Mac, over ssh) the
# guest package and LT Bench. Outputs go to build/<target>/ in this repository, object
# trees to build/obj/ (incremental; --clean removes a target's). See docs/BUILDING.md.
#
#   scripts/build.sh [--clean] TARGET...
#
#   linux-engine   build/linux/libqemu-arm.so                  x86_64 engine (qemu-ios, portable board)
#   android-engine build/android/engine/arm64-v8a/              arm64 engine, libc++_shared.so, notices
#   android        build/android/LightTouch-debug.apk (+ engine, android-usb) arm64 debug APK (LT_ANDROID_ENGINE /
#                                                             LT_ANDROID_USB: prebuilt ones; LT_APP_ID_SUFFIX/LT_APP_LABEL:
#                                                             a side-by-side install)
#   android-usb    build/android/usb/arm64-v8a/                the APK's USB bridge (usbmuxd-qemu)
#   appservice-android build/appservice/android/               the APK's app service helper (lighttouch-services, Rust)
#   linux-usb      build/linux/usb/                            usbmuxd-qemu and its libraries for the desktop app
#                                                             (LIGHTTOUCH_USBMUXD), built in the release's Debian 11 image
#   windows-usb    build/windows/usb/{bin,licenses}            the Windows bridge (lighttouch-usbmuxd.exe and its DLLs),
#                                                             cross-built with MinGW (Windows/usbmux/build.py)
#   android-test   Android app unit tests (Gradle testDebugUnitTest; inputs as for android)
#   portable-tests build/obj/portable-tests (ctest)            Portable/ unit tests
#   firmwarekit    build/firmwarekit/linux/                     firmwarekit (Rust), x86_64
#   firmwarekit-android build/firmwarekit/android/              the same for arm64 Android (Rust + the NDK)
#   guest-package  build/guest-package/{armv6,armv7}.itpack   on the Mac ($LT_MAC), Xcode + old SDKs
#   firmware-tools build/firmware-tools/                       on the Mac: the helpers firmwarekit create bakes in
#                                                             (--guest-tools; contrib/export-guest-artifacts.sh)
#   ltbench        build/ltbench/LTBench.ipa                   on the Mac ($LT_MAC)
#   all            linux-engine android portable-tests (+ guest-package ltbench when LT_MAC is set)
#
# The desktop app is `cargo build` (docs/DESKTOP.md); scripts/build-release.sh packages it for Linux, Windows and
# macOS.
#
# Machine-local inputs come from the environment, or from scripts/build.env if present (sourced; not
# tracked). The defaults are this project's development machine; docs/BUILDING.md says what each is.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$REPO/scripts/build.env" ] && . "$REPO/scripts/build.env"

: "${QEMU_IOS:=$HOME/git-projects/qemu-ios}"                                      # engine source
: "${LT_INPUTS:=$HOME/Documents/LightTouch-Development/port-workspace/builds}"   # prebuilt deps
: "${ANDROID_HOME:=$HOME/Android/Sdk}"
: "${ANDROID_NDK_VERSION:=28.2.13676358}"
: "${JAVA_HOME:=/usr/lib/jvm/java-17-openjdk-amd64}"
: "${LT_MAC:=}"                                                                   # user@host of the Mac
: "${LT_DEBUGGABLE:=true}"                       # false: a non-debuggable APK (release; GrapheneOS AOT)
: "${LT_PROFILEABLE:=false}"                     # true: simpleperf may attach from adb shell (perf builds)
: "${LT_ENGINE_PGO:=$LT_INPUTS/backend/pgo/engine-arm64.profdata}"   # Android engine PGO profile; off: none
# LT_ENGINE_CFLAGS / LT_ENGINE_LDFLAGS: added to the engine's configure (e.g. -fprofile-generate for a PGO
# profile run, which then skips LT_ENGINE_PGO); with LT_ENGINE_VARIANT=NAME the Android engine builds in its own
# android-engine-arm64-NAME.
: "${LT_MAC_DEVELOPER_DIR:=/Applications/Xcode.app/Contents/Developer}"
: "${LT_MAC_IPAD_SDK:=\$HOME/Developer/ipod2g-re/OldSDK/iPhoneOS3.2.sdk}"         # expanded on the Mac
: "${LT_MAC_ARMV6_SDK:=\$HOME/Developer/ipod2g-re/OldSDK/iPhoneOS3.1.3.sdk}"       # expanded on the Mac
: "${JOBS:=$(nproc 2>/dev/null || echo 4)}"
PCLIBDIR=
export ANDROID_HOME JAVA_HOME

OUT="${LT_BUILD_ROOT:-$REPO/build}"
OBJ="$OUT/obj"
NDK_BIN="$ANDROID_HOME/ndk/$ANDROID_NDK_VERSION/toolchains/llvm/prebuilt/linux-x86_64/bin"
log() { printf '== %s\n' "$*"; }
need() { [ -e "$1" ] || { echo "missing $2: $1 (see docs/BUILDING.md)" >&2; exit 1; }; }

# ccache, when installed, lets worktrees and clean rebuilds share engine objects: QEMU sources are mostly the
# same across branches, so a second tree's first build is mostly cache hits. LT_CCACHE=off builds without it.
# Older engines' make-shared.py takes the compiler as one word, so they build without it.
CCACHE=""
if [ "${LT_CCACHE:-on}" != off ] && grep -q ccache "$QEMU_IOS/contrib/portable/make-shared.py" 2>/dev/null; then
    CCACHE=$(command -v ccache || true)
fi

# qemu-ios configured for the portable board, as every port's engine; $1 build dir, $2 deps prefix,
# $3 pkg-config path, then extra configure arguments. PKG_CONFIG_LIBDIR (cross builds) keeps the host's
# own .pc files out.
configure_engine() {
    local dir=$1 deps=$2 pcpath=$3; shift 3
    mkdir -p "$dir"
    [ -f "$dir/build.ninja" ] && return 0
    printf '#!/bin/sh\nexec pkg-config --static "$@"\n' > "$dir/target-pkg-config"
    chmod +x "$dir/target-pkg-config"
    (cd "$dir" && env PKG_CONFIG="$dir/target-pkg-config" PKG_CONFIG_PATH="$pcpath" \
        ${PCLIBDIR:+"PKG_CONFIG_LIBDIR=$PCLIBDIR"} "$QEMU_IOS/configure" --target-list=arm-softmmu --without-default-features --without-default-devices \
        --with-devices-arm=portable --enable-tcg --enable-pixman --enable-gcrypt --enable-slirp --python=/usr/bin/python3 \
        --disable-docs --disable-tools --disable-werror --disable-pie --audio-drv-list= \
        "--extra-cflags=-fPIC -DQEMU_IOS_PORTABLE_CRYPTO${LT_ENGINE_CFLAGS:+ $LT_ENGINE_CFLAGS}" \
        "--extra-ldflags=-L$deps/lib${LT_ENGINE_LDFLAGS:+ $LT_ENGINE_LDFLAGS}" "$@" \
        > "$dir/configure.out" 2>&1) || { tail -20 "$dir/configure.out" >&2; exit 1; }
}
# An engine whose FFmpeg prefix predates libx264 builds, but its media conversion only answers that it can't.
check_media_deps() {
    [ -f "$1/lib/libx264.a" ] || echo "warning: $1 has no libx264: this engine can't convert media (rebuild the prefix with contrib/portable/build-deps.py)" >&2
}
# Link qemu-system-arm keeping its response file, then turn it into libqemu-arm.so.
link_engine() {
    local dir=$1
    rm -f "$dir/qemu-system-arm"
    (cd "$dir" && ninja -j"$JOBS" -d keeprsp > "$dir/ninja.out" 2>&1) || { grep -m20 "error" "$dir/ninja.out" >&2; exit 1; }
    python3 "$QEMU_IOS/contrib/portable/make-shared.py" "$dir" > "$dir/make-shared.out" 2>&1 ||
        { tail -20 "$dir/make-shared.out" >&2; exit 1; }
}

build_linux_engine() {
    log "linux-engine"
    local deps="$LT_INPUTS/backend/deps-linux/prefix" dir="$OBJ/linux-engine${LT_ENGINE_VARIANT:+-$LT_ENGINE_VARIANT}"
    need "$deps" "Linux engine dependency prefix"
    check_media_deps "$deps"
    configure_engine "$dir" "$deps" \
        "$LT_INPUTS/backend/crypto/linux/prefix/lib/pkgconfig:$deps/lib/pkgconfig" \
        ${CCACHE:+"--cc=$CCACHE ${CC:-cc}" "--cxx=$CCACHE ${CXX:-c++}"}
    link_engine "$dir"
    if [ -n "${LT_ENGINE_VARIANT:-}" ]; then   # a variant stays in its build directory (LT_ENGINE= for runs)
        echo "$dir/libqemu-arm.so"
        return
    fi
    mkdir -p "$OUT/linux"
    cp "$dir/libqemu-arm.so" "$OUT/linux/"
    echo "$OUT/linux/libqemu-arm.so"
}

build_android_engine() {
    log "android-engine (arm64-v8a)"
    local deps="$LT_INPUTS/backend/deps/arm64-v8a/prefix" dir="$OBJ/android-engine-arm64${LT_ENGINE_VARIANT:+-$LT_ENGINE_VARIANT}"
    need "$deps" "Android engine dependency prefix"
    check_media_deps "$deps"
    need "$NDK_BIN" "Android NDK $ANDROID_NDK_VERSION"
    PCLIBDIR="$LT_INPUTS/backend/crypto/arm64-v8a/prefix/lib/pkgconfig:$deps/lib/pkgconfig"
    # Profile-guided optimization from a gameplay profile (docs/BUILDING.md, "Engine profile"): clang lays the
    # engine's hot paths out together. A different profile (or none) reconfigures the engine.
    local pgo="" stamp="none"
    if [ "$LT_ENGINE_PGO" != off ] && [ -f "$LT_ENGINE_PGO" ] && [[ "${LT_ENGINE_CFLAGS:-}" != *-fprofile-generate* ]]; then
        pgo="-fprofile-use=$LT_ENGINE_PGO -Wno-profile-instr-unprofiled -Wno-profile-instr-out-of-date -Wno-backend-plugin"
        stamp=$(sha256sum "$LT_ENGINE_PGO" | cut -c1-16)
    fi
    if [ -f "$dir/build.ninja" ] && [ "$(cat "$dir/pgo-profile" 2>/dev/null || echo none)" != "$stamp" ]; then
        log "engine profile changed ($stamp): reconfiguring"
        rm -rf "$dir"
    fi
    mkdir -p "$dir"; echo "$stamp" > "$dir/pgo-profile"
    LT_ENGINE_CFLAGS="${LT_ENGINE_CFLAGS:+$LT_ENGINE_CFLAGS }$pgo" \
    LT_ENGINE_LDFLAGS="${LT_ENGINE_LDFLAGS:+$LT_ENGINE_LDFLAGS }${pgo:+${pgo%% *} -Wl,-z,keep-text-section-prefix}" \
    configure_engine "$dir" "$deps" "$PCLIBDIR" \
        --cross-prefix= --host-cc=/usr/bin/cc --cpu=aarch64 \
        --cc="${CCACHE:+$CCACHE }$NDK_BIN/aarch64-linux-android29-clang" \
        --cxx="${CCACHE:+$CCACHE }$NDK_BIN/aarch64-linux-android29-clang++" \
        --disable-containers
    PCLIBDIR=
    # Record the very runtime AGP packages from the selected NDK in the engine
    # manifest, before generating notices (not a previous engine kit's copy).
    cp "$NDK_BIN/../sysroot/usr/lib/aarch64-linux-android/libc++_shared.so" "$dir/"
    link_engine "$dir"
    local e="$OUT/android/engine/arm64-v8a"
    rm -rf "$e"; mkdir -p "$e"
    cp "$dir/libqemu-arm.so" "$e/"
    cp "$dir/libc++_shared.so" "$e/"
    cp "$dir/portable-manifest.json" "$e/"
    # Notices must describe the selected sources and dependencies of this build,
    # including bundled slirp, rather than a previous engine's notice bundle.
    python3 "$QEMU_IOS/contrib/portable/audit-selected-sources.py" "$dir"
    local revision
    revision=$(git -C "$QEMU_IOS" rev-parse HEAD)
    python3 "$QEMU_IOS/contrib/portable/package-notices.py" "$dir" "$e/notices" \
        --deps "$LT_INPUTS/backend/deps/arm64-v8a" --crypto-deps "$LT_INPUTS/backend/crypto/arm64-v8a" \
        --ndk "$ANDROID_HOME/ndk/$ANDROID_NDK_VERSION" \
        --source-reference "https://github.com/blake-lucas/qemu-ios/tree/$revision"
    echo "$e"
}

# The USB bridge, built from its pinned sources with this repository's patches (build-support/patches,
# */packaging/patches): incrementally, or from scratch (keeping the downloads) once the recipe has changed.
build_android_usb() {
    local o="$OBJ/android-usb" ndk="$ANDROID_HOME/ndk/$ANDROID_NDK_VERSION"
    local s="$REPO/Android/packaging/build-mobile-android.py"
    log "android-usb (usbmuxd-qemu, arm64-v8a)"
    if [ -e "$o/build-recipe.json" ] && ! python3 "$s" "$o" --ndk "$ndk" --matches; then
        echo "the bridge's recipe changed: rebuilding $o"
        find "$o" -mindepth 1 -maxdepth 1 ! -name sources -exec rm -rf {} +
    fi
    mkdir -p "$OBJ"
    python3 "$s" "$o" --ndk "$ndk" --jobs "$JOBS" --source-cache "$LT_INPUTS" > "$OBJ/android-usb.out" 2>&1 ||
        { tail -30 "$OBJ/android-usb.out" >&2; exit 1; }
    rm -rf "$OUT/android/usb"; mkdir -p "$OUT/android/usb"
    cp -a "$o/arm64-v8a" "$OUT/android/usb/"
}

# The desktop's USB bridge, as the Linux release builds it (scripts/build-release.sh's linux step mounts
# build/obj/linux-usb when the prebuilt one is older than the recipe), plus build/linux/usb: usbmuxd-qemu with the
# libraries it loads beyond the base system in lib/, which it finds there by itself.
build_linux_usb() {
    local o="$OBJ/linux-usb" s="$REPO/Linux/packaging/build-mobile-deps.py" image="${LT_LINUX_IMAGE:-lighttouch-linux-build}"
    local clone="$LT_INPUTS/linux-desktop/dependencies/usbmuxd-source" cache=()
    log "linux-usb (usbmuxd-qemu and its libraries, in $image)"
    docker image inspect "$image" > /dev/null 2>&1 ||
        docker build -q -t "$image" -f "$REPO/scripts/release/linux-build.Dockerfile" "$REPO/scripts/release"
    if [ -e "$o/build-recipe.json" ] && ! python3 "$s" "$o" --matches; then
        echo "the bridge's recipe changed: rebuilding $o"
        find "$o" -mindepth 1 -maxdepth 1 ! -name sources -exec rm -rf {} +
        find "$o/sources" -mindepth 1 -maxdepth 1 -type d -exec rm -rf {} +
    fi
    mkdir -p "$o"
    [ -d "$clone/.git" ] && cache=(--daemon-cache "$clone")
    # Downloads and unpacking happen here: the image's Python 3.9 tarfile has no extraction filter.
    python3 "$s" "$o" --prepare-only "${cache[@]}" > "$OBJ/linux-usb.out" 2>&1 || { tail -30 "$OBJ/linux-usb.out" >&2; exit 1; }
    docker run --rm --network none --user "$(id -u):$(id -g)" -e HOME=/tmp -e "JOBS=$JOBS" \
        --mount "type=bind,src=$REPO,dst=/src/app,readonly" --mount "type=bind,src=$o,dst=/build/mobile-private-runtime-ui15" \
        "$image" bash -euc '
            # The recipe asks make for -j2.
            mkdir -p /tmp/shims
            printf "#!/bin/bash\nargs=(); for a in \"\$@\"; do case \"\$a\" in -j2) args+=(-j$JOBS) ;; *) args+=(\"\$a\") ;; esac; done\nexec %s \"\${args[@]}\"\n" \
                "$(command -v make)" > /tmp/shims/make
            chmod +x /tmp/shims/make
            export PATH=/tmp/shims:$PATH LC_ALL=C.UTF-8
            m=/build/mobile-private-runtime-ui15
            python3 /src/app/Linux/packaging/build-mobile-deps.py $m
            rm -rf $m/runtime; mkdir -p $m/runtime/lib
            cp $m/prefix/bin/usbmuxd-qemu $m/runtime/
            for l in libimobiledevice-1.0.so.6 libimobiledevice-glue-1.0.so.0 libplist-2.0.so. libusbmuxd-2.0.so.7 \
                     libssl.so.1.1 libcrypto.so.1.1; do
                p=$(LD_LIBRARY_PATH=$m/prefix/lib ldd $m/runtime/usbmuxd-qemu |
                    awk -v l="$l" '"'"'($1 == l || (l ~ /\.$/ && index($1, l) == 1)) && $3 ~ /^\// { print $3; exit }'"'"')
                [ -n "$p" ] || { echo "usbmuxd-qemu does not load $l" >&2; exit 1; }
                cp -L "$p" $m/runtime/lib/
            done
            patchelf --set-rpath "\$ORIGIN/lib" $m/runtime/usbmuxd-qemu
            for f in $m/runtime/lib/*; do patchelf --set-rpath "\$ORIGIN" "$f"; done' >> "$OBJ/linux-usb.out" 2>&1 ||
        { tail -30 "$OBJ/linux-usb.out" >&2; exit 1; }
    rm -rf "$OUT/linux/usb"; mkdir -p "$OUT/linux"
    cp -a "$o/runtime" "$OUT/linux/usb"
    echo "$OUT/linux/usb/usbmuxd-qemu"
}

build_windows_usb() {
    local o="$OBJ/windows-usb" caches=(--source-cache "$OBJ/linux-usb/sources" --source-cache "$OBJ/android-usb/sources")
    local clone="$OBJ/linux-usb/usbmuxd-source" daemon=()
    log "windows-usb (lighttouch-usbmuxd.exe and its DLLs, MinGW)"
    [ -d "$clone/.git" ] && daemon=(--daemon-clone "$clone")
    mkdir -p "$o"
    python3 "$REPO/Windows/usbmux/build.py" "$o" "${caches[@]}" "${daemon[@]}" --jobs "$JOBS" > "$OBJ/windows-usb.out" 2>&1 ||
        { tail -30 "$OBJ/windows-usb.out" >&2; exit 1; }
    rm -rf "$OUT/windows/usb"; mkdir -p "$OUT/windows/usb"
    cp -a "$o/bridge/bin" "$o/bridge/licenses" "$OUT/windows/usb/"
    echo "$OUT/windows/usb/bin/lighttouch-usbmuxd.exe"
}

build_android_test() { ANDROID_TASK=:app:testDebugUnitTest build_android; }

build_android() {
    # LT_ANDROID_ENGINE=DIR (holding arm64-v8a/: libqemu-arm.so, libc++_shared.so, notices/, an android-engine
    # output) packages that engine instead of building one.
    local engine="${LT_ANDROID_ENGINE:-$OUT/android/engine}"
    if [ -n "${LT_ANDROID_ENGINE:-}" ]; then need "$engine/arm64-v8a/libqemu-arm.so" "LT_ANDROID_ENGINE engine"
    else build_android_engine; fi
    # LT_ANDROID_USB=DIR (libusbmuxd_qemu.so, an android-usb output) packages that bridge.
    local usb="${LT_ANDROID_USB:-$OUT/android/usb/arm64-v8a}"
    if [ -n "${LT_ANDROID_USB:-}" ]; then need "$usb/libusbmuxd_qemu.so" "LT_ANDROID_USB bridge"
    else build_android_usb; fi
    mkdir -p "$OBJ" "$OUT/android"
    log "android APK (arm64-v8a, debug)"
    local w="$LT_INPUTS" angle="$LT_INPUTS/graphics/angle-android-arm64-gl-build-01/candidate-01"
    need "$angle/lib" "ANGLE arm64 libraries"
    # firmwarekit prepares devices from IPSWs on the phone (build/firmwarekit/android): rebuilt every time (cargo is
    # incremental), or the APK carries whatever firmwarekit was last built.
    build_firmwarekit_android
    build_appservice_android
    # Guest tools the APK carries (new devices get the packages; firmwarekit bakes the helpers into the systems it
    # prepares); without them the APK still builds, but new devices get no guest tools and preparation cannot run.
    local tools="${LT_GUEST_TOOLS:-$OUT/firmware-tools}" guest=()
    if [ -f "$tools/armv6.itpack" ] && [ -f "$tools/armv7.itpack" ] && [ -f "$tools/it_seal" ]; then guest=(-PguestToolsDir="$tools")
    else echo "warning: no guest packages and helpers in $tools (scripts/build.sh firmware-tools, or set LT_GUEST_TOOLS); the APK will carry no guest tools" >&2; fi
    # A non-debuggable build runs lint-vital, which needs an artifact the offline Gradle cache lacks.
    local lint=() offline=(--offline)
    [ "${LT_GRADLE_OFFLINE:-true}" = false ] && offline=()   # CI: Gradle downloads what it needs
    [ "$LT_DEBUGGABLE" = false ] && lint=(-x lintVitalAnalyzeDebug -x lintVitalReportDebug -x lintVitalDebug)
    (cd "$REPO/Android" && CMAKE_BUILD_PARALLEL_LEVEL="$JOBS" ./gradlew "${offline[@]}" --no-daemon --max-workers=8 \
        '-Dorg.gradle.jvmargs=-Xmx2g -XX:MaxMetaspaceSize=512m' -PnativeJobs="$JOBS" -PtargetAbis=arm64-v8a \
        -PportableDir="$REPO/Portable" -PqemuSource="$QEMU_IOS" \
        -PnetworkDeps="$LT_INPUTS/backend/deps/arm64-v8a/prefix" \
        -PengineRoot="$engine" -PfirmwareKitDir="$OUT/firmwarekit/android" -PappServiceDir="$OUT/appservice/android" \
        -PengineNoticeArm64="$engine/arm64-v8a/notices" \
        -PappIdSuffix="${LT_APP_ID_SUFFIX:-}" -PappLabel="${LT_APP_LABEL:-LightTouch}" \
        -PsourceRevision="$(git -C "$REPO" rev-parse HEAD)" \
        -PsourceReference="${LT_SOURCE_REFERENCE:-https://github.com/blake-lucas/LightTouch/tree/$(git -C "$REPO" branch --show-current)}" \
        -PbuildRoot="$OBJ/android-gradle" -PmobileServicesArm64="$usb" \
        -PfrontendNotices="$w/product/frontend-inputs-15" \
        -PfrontendNoticesSha256=88918185b1a3ba3ea1b4c910c8b7dde56391597574f53824a160fef45d2b76a7 \
        -PangleArm64Libraries="$angle/lib" -PangleArm64Manifest="$angle/elf-closure.json" \
        -PangleArm64Notices="$angle/notices" \
        -PangleArm64ManifestSha256=3abde58ea5d9863453b12e3d7f67eff7c96ee989fbcfa4c00a16859cfd694945 \
        -PangleArm64NoticesSha256=63d2221b0fab9bff7788dc0c4e9a94c74079b3ab5ed3c09bd3ef72c909d1f924 \
        -Pdebuggable="$LT_DEBUGGABLE" -Pprofileable="$LT_PROFILEABLE" "${guest[@]}" "${lint[@]}" "${ANDROID_TASK:-:app:assembleDebug}" > "$OBJ/android-gradle.out" 2>&1) ||
        { grep -A12 "What went wrong" "$OBJ/android-gradle.out" >&2 || tail -30 "$OBJ/android-gradle.out" >&2; exit 1; }
    [ -n "${ANDROID_TASK:-}" ] && { grep -E "tests completed|BUILD" "$OBJ/android-gradle.out" || true; return; }
    cp "$OBJ/android-gradle/app/outputs/apk/debug/app-debug.apk" "$OUT/android/LightTouch-debug.apk"
    echo "$OUT/android/LightTouch-debug.apk"
}

build_portable_tests() {
    log "portable-tests"
    cmake -S "$REPO/Portable" -B "$OBJ/portable-tests" -DLIGHTTOUCH_QEMU_SOURCE="$QEMU_IOS" \
        -DLIGHTTOUCH_BUILD_TESTS=ON > "$OBJ/portable-tests.cmake.out"
    cmake --build "$OBJ/portable-tests" -j"$JOBS" > "$OBJ/portable-tests.build.out" 2>&1 ||
        { tail -30 "$OBJ/portable-tests.build.out" >&2; exit 1; }
    (cd "$OBJ/portable-tests" && ctest --output-on-failure | tail -3)
}

# firmwarekit (crates/lighttouch-firmware, Rust) builds a device from an IPSW on every platform. Its preparation boots
# run the engine library itself (`firmwarekit oneshot`: $LTM_QEMU_DYLIB, else libqemu-arm beside it), Android's too.
build_firmwarekit() {
    log "firmwarekit (linux)"
    # Debuggable builds (LT_DEBUGGABLE, default true) honor LT_ONESHOT_CRASH, the crash-report test (crashlog.rs).
    (cd "$REPO" && cargo build --release -p lighttouch-firmware --bin firmwarekit \
        $([ "$LT_DEBUGGABLE" = false ] || echo --features crash-test) 2>&1 | tail -3)
    mkdir -p "$OUT/firmwarekit/linux"
    cp "$REPO/target/release/firmwarekit" "$OUT/firmwarekit/linux/"
    ls -la "$OUT/firmwarekit/linux"
}

# The Rust target aarch64-linux-android (rustup target add) with the NDK's clang for the crate's C (activation.c,
# the vendored iBoot32Patcher, SQLite) and as the linker.
build_firmwarekit_android() {
    log "firmwarekit (android arm64)"
    (cd "$REPO" && CC_aarch64_linux_android="$NDK_BIN/aarch64-linux-android29-clang" AR_aarch64_linux_android="$NDK_BIN/llvm-ar" \
        CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_BIN/aarch64-linux-android29-clang" \
        cargo build --release --target aarch64-linux-android -p lighttouch-firmware --bin firmwarekit \
            $([ "$LT_DEBUGGABLE" = false ] || echo --features crash-test) 2>&1 | tail -3)
    mkdir -p "$OUT/firmwarekit/android"
    cp "$REPO/target/aarch64-linux-android/release/firmwarekit" "$OUT/firmwarekit/android/"
    "$NDK_BIN/llvm-strip" "$OUT/firmwarekit/android/firmwarekit"
    python3 "$REPO/crates/lighttouch-firmware/stage-notices.py" "$OUT/firmwarekit/android/licenses" --target aarch64-linux-android \
        --source-reference "${LT_SOURCE_REFERENCE:-https://github.com/blake-lucas/LightTouch/tree/$(git -C "$REPO" branch --show-current)}"
    ls -la "$OUT/firmwarekit/android"
}

# The app service helper (liblt_appservice.so in the APK: installs, app lists, crash reports, the guest's log) is the
# desktop's lighttouch-services crate as a program, with OpenSSL built from source for the NDK (openssl-src).
build_appservice_android() {
    log "app service helper (android arm64)"
    (cd "$REPO" && ANDROID_NDK_ROOT="$ANDROID_HOME/ndk/$ANDROID_NDK_VERSION" PATH="$NDK_BIN:$PATH" \
        CC_aarch64_linux_android="$NDK_BIN/aarch64-linux-android29-clang" AR_aarch64_linux_android="$NDK_BIN/llvm-ar" \
        RANLIB_aarch64_linux_android="$NDK_BIN/llvm-ranlib" \
        CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_BIN/aarch64-linux-android29-clang" \
        cargo build --release --locked --target aarch64-linux-android -p lighttouch-services --no-default-features \
            --features vendored-openssl --bin lt_appservice 2>&1 | tail -3)
    rm -rf "$OUT/appservice/android"; mkdir -p "$OUT/appservice/android"
    "$NDK_BIN/llvm-strip" -o "$OUT/appservice/android/lt_appservice" "$REPO/target/aarch64-linux-android/release/lt_appservice"
    python3 "$REPO/crates/lighttouch-firmware/stage-notices.py" "$OUT/appservice/android/licenses" --target aarch64-linux-android \
        --package lighttouch-services --no-default-features --features vendored-openssl \
        --source-reference "${LT_SOURCE_REFERENCE:-https://github.com/blake-lucas/LightTouch/tree/$(git -C "$REPO" branch --show-current)}"
    ls -la "$OUT/appservice/android"
}

mac() { [ -n "$LT_MAC" ] || { echo "$1 builds on a Mac: set LT_MAC=user@host (docs/BUILDING.md)" >&2; exit 1; }; }

build_guest_package() {
    mac guest-package
    log "guest-package on $LT_MAC"
    local remote=ltpkg-build
    # The build reads contrib/, include/hw/arm (the GL name table) and tests/guest-package.
    ssh "$LT_MAC" "rm -rf $remote && mkdir -p $remote/src/include/hw/arm $remote/src/tests"
    rsync -az --exclude=.git "$QEMU_IOS/contrib" "$LT_MAC:$remote/src/"
    rsync -az "$QEMU_IOS/include/hw/arm/" "$LT_MAC:$remote/src/include/hw/arm/"
    rsync -az "$QEMU_IOS/tests/guest-package" "$LT_MAC:$remote/src/tests/"
    ssh "$LT_MAC" "cd $remote/src && DEVELOPER_DIR=$LT_MAC_DEVELOPER_DIR IPAD_SDK=$LT_MAC_IPAD_SDK \
        PATH=/opt/homebrew/bin:\$PATH /usr/bin/caffeinate -i -s bash contrib/guest-package/build.sh ~/$remote/out > ~/$remote/build.log 2>&1" ||
        { ssh "$LT_MAC" "tail -30 ~/$remote/build.log" >&2; exit 1; }
    mkdir -p "$OUT/guest-package"
    scp -q "$LT_MAC:$remote/out/armv6.itpack" "$LT_MAC:$remote/out/armv7.itpack" "$LT_MAC:$remote/build.log" "$OUT/guest-package/"
    cp "$QEMU_IOS/contrib/guest-package/VERSION" "$OUT/guest-package/"
    (cd "$OUT/guest-package" && sha256sum armv6.itpack armv7.itpack > SHA256SUMS)
    ls -la "$OUT/guest-package"
}

build_firmware_tools() {
    mac firmware-tools
    log "firmware-tools on $LT_MAC"
    local remote=ltfw-build
    # export-guest-artifacts.sh reads what guest-package/build.sh does, plus the app headers and its own script.
    ssh "$LT_MAC" "rm -rf $remote && mkdir -p $remote/src/include/hw/arm $remote/src/tests"
    rsync -az --exclude=.git "$QEMU_IOS/contrib" "$LT_MAC:$remote/src/"
    rsync -az "$QEMU_IOS/include/hw/arm/" "$LT_MAC:$remote/src/include/hw/arm/"
    rsync -az "$QEMU_IOS/tests/guest-package" "$LT_MAC:$remote/src/tests/"
    ssh "$LT_MAC" "/usr/bin/caffeinate -i -s zsh -lc 'cd $remote/src && DEVELOPER_DIR=$LT_MAC_DEVELOPER_DIR IPAD_SDK=$LT_MAC_IPAD_SDK \
        ARMV6_SDK=$LT_MAC_ARMV6_SDK PATH=/opt/homebrew/bin:\$PATH \
        bash contrib/export-guest-artifacts.sh ~/$remote/out > ~/$remote/build.log 2>&1'" ||
        { ssh "$LT_MAC" "tail -30 ~/$remote/build.log" >&2; exit 1; }
    rm -rf "$OUT/firmware-tools"; mkdir -p "$OUT"
    scp -qr "$LT_MAC:$remote/out/ipad-guest-tools" "$OUT/firmware-tools"
    scp -q "$LT_MAC:$remote/out/manifest.json" "$OUT/firmware-tools.manifest.json"
    ls -la "$OUT/firmware-tools"
}

build_ltbench() {
    mac ltbench
    log "ltbench on $LT_MAC"
    LT_MAC="$LT_MAC" QEMU_IOS="$QEMU_IOS" "$REPO/tools/guestbench/build.sh" "$OUT/ltbench"
}

clean=0; targets=()
for a in "$@"; do
    case "$a" in
    --clean) clean=1 ;;
    -h|--help) sed -n 2,32p "$0"; exit 0 ;;
    all) targets+=(linux-engine android portable-tests); [ -n "$LT_MAC" ] && targets+=(guest-package ltbench) ;;
    linux-engine|android-engine|android|android-test|android-usb|linux-usb|windows-usb|portable-tests|firmwarekit|firmwarekit-android|appservice-android|guest-package|firmware-tools|ltbench) targets+=("$a") ;;
    *) echo "unknown target: $a (scripts/build.sh --help)" >&2; exit 2 ;;
    esac
done
[ ${#targets[@]} -gt 0 ] || { sed -n 2,32p "$0"; exit 2; }
for t in "${targets[@]}"; do
    if [ $clean = 1 ]; then
        case "$t" in
        linux-engine) rm -rf "$OBJ/linux-engine" ;;
        android-engine) rm -rf "$OBJ/android-engine-arm64" ;;
        android|android-test) rm -rf "$OBJ/android-engine-arm64" "$OBJ/android-gradle" ;;
        portable-tests) rm -rf "$OBJ/portable-tests" ;;
        esac
    fi
    "build_${t//-/_}"
done
