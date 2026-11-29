#!/usr/bin/env bash
set -euo pipefail

MODE="${1:-release}"
case "$MODE" in
  release|debug) ;;
  *)
    echo "Usage: $0 [release|debug]" >&2
    exit 2
    ;;
esac

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ANDROID_DIR="$ROOT/apps/photocraft-android"
APP="photocraft"

APP_VERSION="$(python3 - <<PY
import tomllib
from pathlib import Path
data = tomllib.loads(Path("$ROOT/Cargo.toml").read_text())
print(data["workspace"]["package"]["version"])
PY
)"

CRAFT_FONTS_REF="cc9269cd8d8258785dac603fba3122e5d2556795"
CRAFT_I18N_REF="$(tr -d '[:space:]' < "$ROOT/craft-i18n.rev")"

echo "==> PhotoCraft Android build ($MODE, version $APP_VERSION)"

# 1. Optional craft-fonts & craft-i18n checkouts (embedded at compile time).
if [[ "${SKIP_CRAFT_FONTS:-0}" != "1" ]]; then
  if [[ ! -f "$ROOT/craft-fonts/fonts/manifest.txt" ]]; then
    echo "  -> checking out craft-fonts ($CRAFT_FONTS_REF)"
    rm -rf "$ROOT/craft-fonts"
    git init -q "$ROOT/craft-fonts"
    git -C "$ROOT/craft-fonts" fetch --depth=1 https://github.com/storytold/craft-fonts.git "$CRAFT_FONTS_REF"
    git -C "$ROOT/craft-fonts" checkout -q FETCH_HEAD
  fi
  export CRAFT_FONTS_DIR="$ROOT/craft-fonts"
fi

if [[ "${SKIP_CRAFT_I18N:-0}" != "1" && -n "$CRAFT_I18N_REF" ]]; then
  if [[ ! -d "$ROOT/craft-i18n/locales" ]]; then
    echo "  -> checking out craft-i18n ($CRAFT_I18N_REF)"
    rm -rf "$ROOT/craft-i18n"
    git init -q "$ROOT/craft-i18n"
    git -C "$ROOT/craft-i18n" fetch --depth=1 https://github.com/storytold/craft-i18n.git "$CRAFT_I18N_REF"
    git -C "$ROOT/craft-i18n" checkout -q FETCH_HEAD
  fi
  export CRAFT_I18N_DIR="$ROOT/craft-i18n"
fi

# 2. Generate adaptive + legacy launcher icons & Android Gradle/manifest scaffold.
echo "  -> generating Android launcher icons"
python3 "$ROOT/android/app_icons.py" --src "$ROOT" --app "$APP" --dest "$ANDROID_DIR/res"

echo "  -> generating Android Gradle project"
python3 "$ROOT/android/android_project.py" "$ROOT" "$ANDROID_DIR" "$APP" "$APP_VERSION"

MIN_SDK="28"
if [[ -f "$ANDROID_DIR/.artcraft-gradle.properties" ]]; then
  # shellcheck disable=SC1091
  source "$ANDROID_DIR/.artcraft-gradle.properties"
fi

# 3. Signing keystore (CI secret/env override or local dev keystore).
KEY_ALIAS="${ARTCRAFT_KEY_ALIAS:-artcraftbuilder}"
KEY_PASSWORD="${ARTCRAFT_KEY_PASSWORD:-artcraft-local-build}"
if [[ -n "${ARTCRAFT_KEYSTORE:-}" && -f "${ARTCRAFT_KEYSTORE}" ]]; then
  KEYSTORE_PATH="$ARTCRAFT_KEYSTORE"
  KEYSTORE_PASSWORD="${ARTCRAFT_KEYSTORE_PASSWORD:-$KEY_PASSWORD}"
else
  mkdir -p "$ROOT/keys"
  KEYSTORE_PATH="$ROOT/keys/photocraft-android.jks"
  KEYSTORE_PASSWORD="$KEY_PASSWORD"
  if [[ ! -f "$KEYSTORE_PATH" ]]; then
    echo "  -> generating local signing keystore at keys/photocraft-android.jks"
    keytool -genkeypair -v \
      -keystore "$KEYSTORE_PATH" \
      -storepass "$KEYSTORE_PASSWORD" \
      -keypass "$KEY_PASSWORD" \
      -alias "$KEY_ALIAS" \
      -keyalg RSA -keysize 2048 -validity 10000 \
      -dname "CN=PhotoCraft Android Builder, OU=Mobile, O=PhotoCraft, L=Local, ST=None, C=US" \
      >/dev/null
  fi
fi

# 4. Pre-fetch crates and apply Adreno Vulkan swapchain & HardwareBuffer patches.
echo "  -> fetching Cargo dependencies"
cargo fetch --manifest-path "$ROOT/Cargo.toml"

echo "  -> patching wgpu-hal/wgpu-core for Adreno Vulkan swapchains"
python3 - <<'WGPUPY'
from pathlib import Path
import os, stat

cargo_home = Path(os.environ.get("CARGO_HOME", os.path.expanduser("~/.cargo")))
search_dirs = [cargo_home / "registry" / "src", Path.home() / ".cargo" / "registry" / "src"]

for base in search_dirs:
    if not base.exists():
        continue
    for p in base.glob("**/wgpu-hal-*/src/vulkan/swapchain/native.rs"):
        try:
            p.chmod(stat.S_IRUSR | stat.S_IWUSR | stat.S_IRGRP | stat.S_IROTH)
            txt = p.read_text()
            old = "maximum_frame_latency: (caps.min_image_count - 1)..=(max_image_count - 1)"
            if old in txt:
                new = (
                    "maximum_frame_latency: {\n"
                    "                let min_lat = caps.min_image_count.saturating_sub(1);\n"
                    "                let max_lat = if max_image_count == 0 { min_lat.max(2) } else { max_image_count.saturating_sub(1) };\n"
                    "                let (lo, hi) = if min_lat <= max_lat { (min_lat, max_lat) } else { (max_lat, min_lat) };\n"
                    "                lo..=hi\n"
                    "            }"
                )
                p.write_text(txt.replace(old, new))
                print(f"     patched wgpu-hal swapchain latency in {p}")
        except Exception as e:
            print(f"     warning patching {p}: {e}")

    for p in base.glob("**/wgpu-core-*/src/device/resource.rs"):
        try:
            p.chmod(stat.S_IRUSR | stat.S_IWUSR | stat.S_IRGRP | stat.S_IROTH)
            txt = p.read_text()
            old = (
                "                let maximum_frame_latency = config.desired_maximum_frame_latency.clamp(\n"
                "                    *caps.maximum_frame_latency.start(),\n"
                "                    *caps.maximum_frame_latency.end(),\n"
                "                );"
            )
            if old in txt:
                new = (
                    "                let max_lat_lo = *caps.maximum_frame_latency.start();\n"
                    "                let max_lat_hi = (*caps.maximum_frame_latency.end()).max(max_lat_lo);\n"
                    "                let maximum_frame_latency = config.desired_maximum_frame_latency.clamp(\n"
                    "                    max_lat_lo,\n"
                    "                    max_lat_hi,\n"
                    "                );"
                )
                p.write_text(txt.replace(old, new))
                print(f"     patched wgpu-core clamp guard in {p}")
        except Exception as e:
            print(f"     warning patching {p}: {e}")

    for p in base.glob("**/wgpu-hal-*/src/vulkan/adapter.rs"):
        try:
            p.chmod(stat.S_IRUSR | stat.S_IWUSR | stat.S_IRGRP | stat.S_IROTH)
            txt = p.read_text()
            old = "if self.supports_extension(ext::external_memory_dma_buf::NAME) {"
            if old in txt and "VK_ANDROID_external_memory_android_hardware_buffer" not in txt:
                new = (
                    'const ANDROID_HWB_EXT: &std::ffi::CStr = c"VK_ANDROID_external_memory_android_hardware_buffer";\n'
                    '        if self.supports_extension(ANDROID_HWB_EXT) {\n'
                    '            extensions.push(ANDROID_HWB_EXT);\n'
                    '        }\n'
                    '        if self.supports_extension(ext::external_memory_dma_buf::NAME) {'
                )
                p.write_text(txt.replace(old, new, 1))
                print(f"     patched wgpu-hal android_hardware_buffer extension in {p}")
        except Exception as e:
            print(f"     warning patching {p}: {e}")
WGPUPY

# 5. Locate Android NDK and build native arm64-v8a library.
NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [[ -z "$NDK_DIR" && -n "${ANDROID_HOME:-}" && -d "$ANDROID_HOME/ndk" ]]; then
  NDK_DIR="$(ls -1d "$ANDROID_HOME/ndk/"* 2>/dev/null | sort -V | tail -n1 || true)"
fi
if [[ -z "$NDK_DIR" || ! -d "$NDK_DIR" ]]; then
  echo "Android NDK not found. Set ANDROID_NDK_HOME or install NDK under ANDROID_HOME/ndk." >&2
  exit 1
fi
export ANDROID_NDK_HOME="$NDK_DIR"
export BINDGEN_EXTRA_CLANG_ARGS="${BINDGEN_EXTRA_CLANG_ARGS:-"--target=aarch64-linux-android${MIN_SDK}"}"
export RUST_FONTCONFIG_DLOPEN=1

if [[ "$MODE" == "release" ]]; then
  BUILD_SHA="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || true)"
  if [[ -n "$BUILD_SHA" ]]; then
    export BUILD_SHA
    export BUILD_DATE="$(date -u +%Y-%m-%d)"
  fi
fi

echo "  -> building arm64-v8a native library (NDK: $ANDROID_NDK_HOME, API $MIN_SDK, mode: $MODE)"
rm -rf "$ANDROID_DIR/jniLibs"
if [[ "$MODE" == "release" ]]; then
  cargo ndk -t arm64-v8a -P "$MIN_SDK" -o "$ANDROID_DIR/jniLibs" \
    --manifest-path "$ROOT/Cargo.toml" \
    build --profile android-release -p photocraft-android
  GRADLE_TASK="assembleRelease"
  GRADLE_VARIANT="release"
  FINAL_APK="$ROOT/output/photocraft-android-$APP_VERSION.apk"
else
  cargo ndk -t arm64-v8a -P "$MIN_SDK" -o "$ANDROID_DIR/jniLibs" \
    --manifest-path "$ROOT/Cargo.toml" \
    build -p photocraft-android
  GRADLE_TASK="assembleDebug"
  GRADLE_VARIANT="debug"
  FINAL_APK="$ROOT/output/photocraft-android-$APP_VERSION-debug.apk"
fi

# Bundle libc++_shared.so whenever any compiled shared object depends on it.
NEEDS_LIBCXX="$(find "$ANDROID_DIR/jniLibs" -name "*.so" -exec readelf -d {} + 2>/dev/null | grep 'Shared library: \[libc++_shared\.so\]' || true)"
if [[ -n "$NEEDS_LIBCXX" ]]; then
  for host_tag in linux-x86_64 darwin-x86_64 darwin-arm64; do
    LIBCXX="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$host_tag/sysroot/usr/lib/aarch64-linux-android/libc++_shared.so"
    if [[ -f "$LIBCXX" ]]; then
      echo "  -> bundling libc++_shared.so ($host_tag)"
      mkdir -p "$ANDROID_DIR/jniLibs/arm64-v8a"
      cp -f "$LIBCXX" "$ANDROID_DIR/jniLibs/arm64-v8a/libc++_shared.so"
      break
    fi
  done
fi

# 6. Package and sign the APK via Gradle.
echo "  -> packaging APK with Gradle ($GRADLE_TASK)"
(
  cd "$ANDROID_DIR/android"
  ARTCRAFT_KEYSTORE="$KEYSTORE_PATH" \
  ARTCRAFT_KEYSTORE_PASSWORD="$KEYSTORE_PASSWORD" \
  ARTCRAFT_KEY_ALIAS="$KEY_ALIAS" \
  ARTCRAFT_KEY_PASSWORD="$KEY_PASSWORD" \
  ./gradlew --no-daemon --console=plain "$GRADLE_TASK"
)

APK_DIR="$ANDROID_DIR/android/build/outputs/apk/$GRADLE_VARIANT"
BUILT_APK="$(find "$APK_DIR" -maxdepth 1 -type f -name '*.apk' ! -name '*-unsigned.apk' 2>/dev/null | head -n1)"
if [[ -z "$BUILT_APK" || ! -f "$BUILT_APK" ]]; then
  echo "Expected signed APK in $APK_DIR" >&2
  find "$ANDROID_DIR/android/build/outputs" -type f -name '*.apk' -print >&2 || true
  exit 1
fi

mkdir -p "$ROOT/output"
cp -f "$BUILT_APK" "${FINAL_APK}.tmp" && mv -f "${FINAL_APK}.tmp" "$FINAL_APK"

# 7. Verify native library & bridge classes exist inside the APK.
python3 - <<PY
import zipfile
from pathlib import Path

apk = Path("$FINAL_APK")
with zipfile.ZipFile(apk) as zf:
    names = set(zf.namelist())
assert "lib/arm64-v8a/libphotocraft_android.so" in names, "Missing libphotocraft_android.so in APK"
assert "classes.dex" in names, "Missing classes.dex in APK"
print(f"  -> APK verified: {apk.name} ({apk.stat().st_size / (1024*1024):.2f} MiB)")
PY

echo "==> Done: $FINAL_APK"
