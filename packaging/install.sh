#!/bin/sh
# Installs Manta on Linux or macOS from the latest GitHub release:
#
#   curl -fsSL https://github.com/manta-db/manta/releases/latest/download/install.sh | sh
#
# Linux: the app into ~/.local/share/manta, `manta-app` and the `manta` CLI in
# ~/.local/bin, a launcher entry and icons. macOS: Manta.app into ~/Applications,
# `manta-app` and `manta` in ~/.local/bin. No root needed. Running it again
# updates Manta. MANTA_VERSION=0.1.0 installs that version instead of the latest.
set -eu

releases=${MANTA_RELEASES_URL:-https://github.com/manta-db/manta/releases}
bin="$HOME/.local/bin"

say() { printf '%s\n' "$*"; }
fail() { say "manta: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || fail "needs $1"; }
need curl

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  MINGW* | MSYS* | CYGWIN*) fail "this installer is for Linux and macOS; on Windows, run this in PowerShell: irm $releases/latest/download/install.ps1 | iex" ;;
  *) fail "no build for $(uname -s)" ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=arm64 ;;
  *) fail "no build for $(uname -m)" ;;
esac
# Rosetta reports x86_64 on Apple Silicon; take the native build.
if [ "$os" = macos ] && [ "$arch" = x86_64 ] &&
   [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
  arch=arm64
fi
if [ "$os" = linux ] && [ "$arch" != x86_64 ]; then
  fail "no Linux build for $arch yet (x86_64 only); build from source: https://github.com/manta-db/manta#build"
fi

# The latest release is where /releases/latest redirects: .../releases/tag/v<version>.
version=${MANTA_VERSION:-}
if [ -z "$version" ]; then
  latest=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$releases/latest") || fail "cannot reach $releases"
  case $latest in
    */tag/v*) version=${latest##*/tag/v} ;;
    *) fail "no release yet at $releases" ;;
  esac
fi
version=${version#v}

if [ "$os" = linux ]; then
  need tar
  asset="manta-$version-linux-x86_64.tar.gz"
else
  asset="Manta-$version-macos-$arch.dmg"
fi

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

say "Installing Manta $version for $os-$arch..."
curl -fsSL "$releases/download/v$version/SHA256SUMS.txt" -o "$tmp/SHA256SUMS.txt" || fail "no release v$version at $releases"
want=$(awk -v f="$asset" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS.txt")
[ -n "$want" ] || fail "release v$version has no $asset"
curl -fSL --progress-bar "$releases/download/v$version/$asset" -o "$tmp/$asset" || fail "download failed"
[ "$(sha256 "$tmp/$asset")" = "$want" ] || fail "download is damaged (checksum mismatch); try again"
mkdir -p "$bin"

if [ "$os" = linux ]; then
  data=${XDG_DATA_HOME:-$HOME/.local/share}
  home="$data/manta"
  tar -xzf "$tmp/$asset" -C "$tmp"
  src="$tmp/manta-$version-linux-x86_64"
  [ -x "$src/manta-app" ] && [ -x "$src/manta" ] || fail "the download holds no complete app"
  mkdir -p "$data"
  rm -rf "$home.new"
  mv "$src" "$home.new"
  rm -rf "$home"
  mv "$home.new" "$home"
  ln -sfn "$home/manta-app" "$bin/manta-app"
  ln -sfn "$home/manta" "$bin/manta"

  for png in "$home"/icons/manta-*.png; do
    size=${png##*/manta-}
    size=${size%.png}
    mkdir -p "$data/icons/hicolor/${size}x${size}/apps"
    cp "$png" "$data/icons/hicolor/${size}x${size}/apps/manta.png"
  done
  # An absolute Exec, so the launcher works even when ~/.local/bin is not on PATH.
  mkdir -p "$data/applications"
  sed "s|^Exec=.*|Exec=$home/manta-app|" "$home/manta.desktop" > "$data/applications/manta.desktop"
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$data/applications" 2>/dev/null || true
  [ -f "$data/icons/hicolor/icon-theme.cache" ] && gtk-update-icon-cache -f -t "$data/icons/hicolor" >/dev/null 2>&1 || true
  # Plasma keeps showing a missing icon until it hears the theme changed.
  command -v dbus-send >/dev/null 2>&1 &&
    dbus-send --session --type=signal /KIconLoader org.kde.KIconLoader.iconChanged int32:0 2>/dev/null || true
else
  apps="$HOME/Applications"
  app="$apps/Manta.app"
  mnt="$tmp/mnt"
  mkdir -p "$mnt" "$apps"
  hdiutil attach -nobrowse -readonly -quiet -mountpoint "$mnt" "$tmp/$asset" || fail "cannot open $asset"
  # Copy out first, so a failed copy never leaves Applications without Manta.
  ditto "$mnt/Manta.app" "$tmp/Manta.app" || { hdiutil detach -quiet "$mnt"; fail "cannot copy Manta.app"; }
  hdiutil detach -quiet "$mnt" || true
  rm -rf "$app"
  mv "$tmp/Manta.app" "$app"
  ln -sfn "$app/Contents/MacOS/manta-app" "$bin/manta-app"
  ln -sfn "$app/Contents/MacOS/manta" "$bin/manta"
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$app" 2>/dev/null || true
fi

say "Manta $version is installed. Open it from your apps, or run: manta-app"
case ":$PATH:" in
  *":$bin:"*) ;;
  *) say "Add $bin to your PATH to use manta-app and manta from a terminal." ;;
esac
