#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

profile="${NOVA_RELEASE_PROFILE:-release}"
binary="target/$profile/nova"
if [[ ! -x "$binary" ]]; then
  echo "Missing release binary: $binary (run cargo build --profile $profile --bin nova first)" >&2
  exit 1
fi

cargo_version="$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json, sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "nova"))')"
event_name="${GITHUB_EVENT_NAME:-local}"
if [[ "$event_name" == "pull_request" ]]; then
  artifact_tag="pr-${GITHUB_EVENT_NUMBER:-0}"
  debian_version="${cargo_version}~pr${GITHUB_EVENT_NUMBER:-0}"
else
  raw_tag="${GITHUB_REF_NAME:-local}"
  artifact_version="${raw_tag#v}"
  artifact_tag="$(printf '%s' "$artifact_version" | sed -E 's/[^A-Za-z0-9._+-]+/-/g')"
  upstream_version="${raw_tag#v}"
  upstream_version="$(printf '%s' "$upstream_version" | sed -E 's/-/~/g; s/[^A-Za-z0-9.+~]/./g')"
  if [[ "$upstream_version" =~ ^[0-9] ]]; then
    debian_version="$upstream_version"
  else
    debian_version="${cargo_version}+${upstream_version}"
  fi
fi
if [[ -z "$artifact_tag" ]]; then
  artifact_tag="local"
fi
dpkg --validate-version "$debian_version"

work="target/linux-package"
tools_dir="$work/tools"
appdir="$work/nova.AppDir"
deb_work="$work/deb-work"
deb_root="$work/deb-root"
dist="$repo_root/dist"
rm -rf "$work"
mkdir -p "$tools_dir" "$appdir" "$deb_work/debian" "$deb_root/DEBIAN" "$dist"

download_verified() {
  local url="$1"
  local output="$2"
  local expected_sha256="$3"

  curl --fail --location --retry 3 --silent --show-error "$url" --output "$output"
  printf '%s  %s\n' "$expected_sha256" "$output" | sha256sum --check
  chmod 755 "$output"
}

# The build host's architecture. File names use the kernel/Rust name
# (x86_64, aarch64): the in-app updater looks for `Nova-Linux-<arch>-` with
# Rust's `std::env::consts::ARCH`. The .deb uses Debian's (amd64, arm64).
arch="$(uname -m)"
# Dated releases isolate packaging from continuous updates; verified SHA-256
# pins still fail closed if upstream replaces a dated asset. See docs/packaging.md.
case "$arch" in
  x86_64)
    deb_arch=amd64
    linuxdeploy_sha256=c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d
    plugin_sha256=992d502a248e14ab185448ddf6f6e7d25558cb84d4623c354c3af350c25fccb3
    ;;
  aarch64)
    deb_arch=arm64
    linuxdeploy_sha256=620095110d693282b8ebeb244a95b5e911cf8f65f76c88b4b47d16ae6346fcff
    plugin_sha256=83c292149274965a865dcd44c135cfca8ba28c6b7de3eb628d4b8b5f248af17c
    ;;
  *)
    echo "Unsupported Linux packaging architecture: $arch" >&2
    exit 1
    ;;
esac
download_verified \
  "https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-${arch}.AppImage" \
  "$tools_dir/linuxdeploy-${arch}.AppImage" \
  "$linuxdeploy_sha256"
download_verified \
  "https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/1-alpha-20250213-1/linuxdeploy-plugin-appimage-${arch}.AppImage" \
  "$tools_dir/linuxdeploy-plugin-appimage-${arch}.AppImage" \
  "$plugin_sha256"

appimage="$dist/Nova-Linux-${arch}-${artifact_tag}.AppImage"
deb_file="$dist/Nova-Linux-${arch}-${artifact_tag}.deb"
app_icon="$appdir/usr/share/icons/hicolor/512x512/apps/nova.png"
icon_512="$work/nova-512.png"

install -D -m 755 "$binary" "$appdir/usr/bin/nova"
install -D -m 755 "$binary" "$deb_root/usr/bin/nova"
convert assets/logo.png -resize 512x512 -background none -gravity center -extent 512x512 "$icon_512"
icon_dimensions="$(identify -format '%wx%h' "$icon_512")"
if [[ "$icon_dimensions" != "512x512" ]]; then
  echo "Expected a 512x512 AppImage icon, got $icon_dimensions" >&2
  exit 1
fi
install -D -m 644 "$icon_512" "$app_icon"
install -D -m 644 LICENSE "$appdir/usr/share/doc/nova/LICENSE"
install -D -m 644 THIRD_PARTY_NOTICES.md "$appdir/usr/share/doc/nova/THIRD_PARTY_NOTICES.md"
install -D -m 644 .github/scripts/nova.desktop "$deb_root/usr/share/applications/nova.desktop"
install -D -m 644 "$icon_512" "$deb_root/usr/share/icons/hicolor/512x512/apps/nova.png"
install -D -m 644 LICENSE "$deb_root/usr/share/doc/nova/LICENSE"
install -D -m 644 THIRD_PARTY_NOTICES.md "$deb_root/usr/share/doc/nova/THIRD_PARTY_NOTICES.md"
install -D -m 644 .github/scripts/nova.desktop "$appdir/usr/share/applications/nova.desktop"
desktop-file-validate .github/scripts/nova.desktop
desktop-file-validate "$appdir/usr/share/applications/nova.desktop"

cat > "$deb_work/debian/control" <<EOF
Source: nova
Section: video
Priority: optional
Maintainer: Nova project <50531162+misobarisic@users.noreply.github.com>
Standards-Version: 4.6.0

Package: nova
Architecture: $deb_arch
Depends: \${shlibs:Depends}, \${misc:Depends}
Description: Cross-platform media catalog and player
 Nova is a media catalog and player for desktop and Android.
EOF

shlib_vars="$(cd "$deb_work" && dpkg-shlibdeps -O -e"$repo_root/$binary")"
shlib_dependencies="$(sed -n 's/^shlibs:Depends=//p' <<<"$shlib_vars")"
if [[ -z "$shlib_dependencies" ]]; then
  echo "dpkg-shlibdeps did not report runtime dependencies for $binary" >&2
  exit 1
fi
dependencies="$shlib_dependencies"

cat > "$deb_root/DEBIAN/control" <<EOF
Package: nova
Version: $debian_version
Section: video
Priority: optional
Architecture: $deb_arch
Maintainer: Nova project <50531162+misobarisic@users.noreply.github.com>
Depends: $dependencies
Description: Cross-platform media catalog and player
 Nova is a media catalog and player for desktop and Android.
EOF
chmod 644 "$deb_root/DEBIAN/control"
dpkg-deb --root-owner-group --build "$deb_root" "$deb_file"

# AppImage tools are AppImages themselves. This lets the build work on hosted
# runners without relying on FUSE being available.
export APPIMAGE_EXTRACT_AND_RUN=1
export ARCH="$arch"

linuxdeploy_args=(
  --appdir "$appdir"
  --executable "$appdir/usr/bin/nova"
  --desktop-file "$appdir/usr/share/applications/nova.desktop"
  --icon-file "$app_icon"
)

# Bundle the libraries first; the AppImage is made after the search paths
# are pinned below.
"$tools_dir/linuxdeploy-${arch}.AppImage" "${linuxdeploy_args[@]}"

# linuxdeploy writes DT_RUNPATH, which the loader consults only after
# LD_LIBRARY_PATH. Launchers that export their own libraries (Steam's client
# puts its trimmed FFmpeg on LD_LIBRARY_PATH) then mix a host libavformat with
# our libavdevice, and FFmpeg's private avpriv_* symbols only match within one
# build: "libavdevice.so.58: undefined symbol: avpriv_mpegts_parse_open".
# DT_RPATH is searched before LD_LIBRARY_PATH, so every bundled ELF object
# gets its search path as DT_RPATH, pointing at usr/lib.
bundled_lib="$appdir/usr/lib"
while IFS= read -r -d '' object; do
  head -c 4 "$object" | grep -q $'^\x7fELF' || continue
  relative="$(realpath --relative-to="$(dirname "$object")" "$bundled_lib")"
  if [[ "$relative" == "." ]]; then
    search='$ORIGIN'
  else
    search="\$ORIGIN/$relative"
  fi
  patchelf --force-rpath --set-rpath "$search" "$object"
done < <(find "$appdir/usr/bin" "$bundled_lib" -type f -print0)

# Fail closed: no bundled object may keep a RUNPATH, and a decoy copy of every
# bundled library on LD_LIBRARY_PATH must not win over the AppDir's own.
while IFS= read -r -d '' object; do
  head -c 4 "$object" | grep -q $'^\x7fELF' || continue
  if readelf -d "$object" | grep -q '(RUNPATH)'; then
    echo "Bundled object still has DT_RUNPATH: $object" >&2
    exit 1
  fi
done < <(find "$appdir/usr/bin" "$bundled_lib" -type f -print0)
decoy="$work/ld-library-path-decoy"
mkdir -p "$decoy"
cp -a "$bundled_lib"/. "$decoy"/
resolved="$(LD_LIBRARY_PATH="$decoy" ldd "$appdir/usr/bin/nova")"
if grep -F "$decoy" <<<"$resolved"; then
  echo "LD_LIBRARY_PATH overrides bundled libraries (lines above)" >&2
  exit 1
fi
rm -rf "$decoy"

LINUXDEPLOY_OUTPUT_VERSION="$debian_version" \
LDAI_OUTPUT="$appimage" \
  "$tools_dir/linuxdeploy-plugin-appimage-${arch}.AppImage" --appdir "$appdir"

test -s "$appimage"
chmod 755 "$appimage"
echo "Created $deb_file"
echo "Created $appimage"
