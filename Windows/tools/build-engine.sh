#!/usr/bin/env bash
# Linux -> Windows x86_64/MSVCRT, current engine + hardware-only WGL.
# Caller owns resource containment; never run simultaneous engine builds.
set -euo pipefail
qemu=$(realpath "${1:?usage: build-engine.sh QEMU_SOURCE DEPENDENCIES OUTPUT FFMPEG_ARCHIVE X264_ARCHIVE}")
deps=$(realpath "${2:?dependencies root}")
out=$(realpath -m "${3:?fresh output root}")
archive=$(realpath "${4:?verified ffmpeg9.0.1 archive}")
x264_archive=$(realpath "${5:?verified x264 archive (ci/release-inputs.json)}")
if [[ -e "$out" ]]; then echo "Refusing existing output: $out" >&2; exit 2; fi
if [[ -n $(git -C "$qemu" status --porcelain) ]]; then echo 'Commit engine source first' >&2; exit 2; fi
mkdir -p "$out"
# x264's x86_64 assembly needs nasm; without it a film converts several times slower.
command -v nasm > /dev/null || { echo 'nasm is required for the x264 assembly (apt install nasm)' >&2; exit 2; }
python3 - "$archive" "$x264_archive" <<'PY'
import hashlib,sys
expected='cf38e0e28c7e5605942c4a77755349b0145804a397af37eb1fb4c77cb237f635'
assert hashlib.sha256(open(sys.argv[1],'rb').read()).hexdigest()==expected,'FFmpeg checksum mismatch'
expected='6eeb82934e69fd51e043bd8c5b0d152839638d1ce7aa4eea65a3fedcf83ff224'
assert hashlib.sha256(open(sys.argv[2],'rb').read()).hexdigest()==expected,'x264 checksum mismatch'
PY
sysroot="$deps/sysroot"
export PKG_CONFIG_SYSROOT_DIR="$sysroot"
export PKG_CONFIG_LIBDIR="$sysroot/codec/lib/pkgconfig:$sysroot/mingw64/lib/pkgconfig"
export PKG_CONFIG_PATH=''
cat > "$out/target-pkg-config" <<'EOF'
#!/bin/sh
exec /usr/bin/pkg-config "$@"
EOF
chmod +x "$out/target-pkg-config"
export PKG_CONFIG="$out/target-pkg-config"
tar --no-same-owner -xf "$archive" -C "$out"
tar --no-same-owner -xf "$x264_archive" -C "$out"
# libx264 (the media import's H.264 encoder), static inside avcodec's DLL; the same options as the engine's
# contrib/portable/build-deps.py.
cd "$out"/x264-*/
CC=x86_64-w64-mingw32-gcc-posix ./configure --prefix=/codec --host=x86_64-w64-mingw32 --cross-prefix=x86_64-w64-mingw32- \
  --enable-static --disable-cli --bit-depth=8 --chroma-format=420 --disable-interlaced --disable-opencl --disable-avs \
  --disable-swscale --disable-lavf --disable-ffms --disable-gpac --disable-lsmash
make -j"${LT_JOBS:-$(nproc)}"
make DESTDIR="$sysroot" install
cd "$out/ffmpeg-9.0.1"
patch -p1 < "$qemu/contrib/ffmpeg/h264-chunk-er.patch"
patch -p1 < "$qemu/contrib/ffmpeg/h264-cavlc-pcm-offset.patch"
# The component list is contrib/portable/build-deps.py's FFMPEG_COMPONENTS (guest decoders + media import).
./configure --prefix=/codec --target-os=mingw32 --arch=x86_64 --enable-cross-compile \
  --cross-prefix=x86_64-w64-mingw32- --cc=x86_64-w64-mingw32-gcc-posix --cxx=x86_64-w64-mingw32-g++-posix \
  --pkg-config="$PKG_CONFIG" --pkg-config-flags=--static \
  --disable-everything --disable-autodetect --disable-programs --disable-doc --disable-x86asm \
  --disable-avdevice --disable-avfilter --disable-network --enable-gpl --enable-libx264 \
  --enable-decoder=aac,mp3,alac,h264,hevc,vp8,vp9,mpeg4,mpeg1video,mpeg2video,flac,vorbis,opus,mp2,ac3,eac3,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_f32le,pcm_f64le,pcm_u8,pcm_alaw,pcm_mulaw \
  --enable-encoder=aac,libx264 --enable-demuxer=mov,matroska,mp3,flac,ogg,wav,aiff,aac,avi,mpegts,mpegps,flv,caf \
  --enable-muxer=mp4,ipod --enable-parser=aac,h264,hevc,mpegaudio,vp8,vp9,flac,opus,vorbis,mpeg4video,mpegvideo,ac3 \
  --enable-bsf=aac_adtstoasc,extract_extradata --enable-protocol=file --enable-shared --disable-static
make -j"${LT_JOBS:-$(nproc)}"
make DESTDIR="$sysroot" install
mkdir "$out/engine"
cd "$out/engine"
# LT_ENGINE_PGO=gen builds the engine instrumented (.gcda files under /pgo, placed by GCOV_PREFIX when it runs);
# LT_ENGINE_PGO=DIR builds it with that profile. Names are taken relative to this build folder, so a profile recorded
# from one output root applies to a build in any other (local release workspaces and CI alike).
pgo_cflags='' pgo_ldflags=''
case "${LT_ENGINE_PGO:-}" in
  '') ;;
  gen) pgo_cflags="-fprofile-generate=/pgo -fprofile-update=atomic -fprofile-prefix-path=$out/engine"
       pgo_ldflags='-fprofile-generate=/pgo' ;;
  *) [[ -d "$LT_ENGINE_PGO" ]] || { echo "LT_ENGINE_PGO: no folder $LT_ENGINE_PGO" >&2; exit 2; }
     pgo_cflags="-fprofile-use=$(realpath "$LT_ENGINE_PGO") -fprofile-prefix-path=$out/engine -fprofile-correction"
     # No tracer (tail duplication, which a profile turns on): it copies the asm of MinGW's __except1, whose fixed
     # .l_endw label then appears twice (util/oslib-win32.c: "symbol `.l_endw' is already defined").
     pgo_cflags+=" -fprofile-partial-training -fno-tracer -Wno-missing-profile -Wno-coverage-mismatch" ;;
esac
"$qemu/configure" --target-list=arm-softmmu --without-default-features --without-default-devices \
  --with-devices-arm=portable --cross-prefix=x86_64-w64-mingw32- \
  --cc=x86_64-w64-mingw32-gcc-posix --cxx=x86_64-w64-mingw32-g++-posix \
  --host-cc=/usr/bin/cc --python=/usr/bin/python3 --enable-tcg --enable-pixman --enable-gcrypt \
  --enable-sdl --enable-slirp --disable-docs --disable-tools --disable-guest-agent --disable-plugins \
  --disable-werror --disable-pie --disable-containers --audio-drv-list=sdl \
  --extra-cflags="-I$sysroot/mingw64/include $pgo_cflags" --extra-ldflags="-L$sysroot/mingw64/lib $pgo_ldflags" \
  -Dcpp_std=gnu++17
ninja -j"${LT_JOBS:-$(nproc)}" -d keeprsp qemu-system-arm.exe
x86_64-w64-mingw32-objdump -p qemu-system-arm.exe > "$out/PE-IMPORTS.txt"
sha256sum qemu-system-arm.exe > "$out/ENGINE-SHA256.txt"
