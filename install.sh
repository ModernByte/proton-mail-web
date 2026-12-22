#!/usr/bin/env bash
# Установка Proton Mail Web одной строкой:
#   curl -fsSL https://raw.githubusercontent.com/code-warlord-dev/proton-mail-web/main/install.sh | bash
set -euo pipefail

REPO="code-warlord-dev/proton-mail-web"
PREFIX="${PREFIX:-$HOME/.local}"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
BUILD_DIR="${CARGO_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/proton-mail-web-build}"
VERSION="${VERSION:-}"

log() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31m[!]\033[0m %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

escalate() {
    if [[ "$(id -u)" -eq 0 ]]; then
        "$@"
    elif have pkexec && [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
        pkexec "$@"
    elif have sudo; then
        sudo "$@"
    else
        die "нужны права root для установки зависимостей: $*"
    fi
}

install_deps_arch() {
    escalate pacman -S --needed --noconfirm rust pkgconf webkit2gtk-4.1 gtk3
}

install_deps_debian() {
    escalate apt-get update
    escalate apt-get install -y curl ca-certificates cargo build-essential pkg-config \
        libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev
}

ensure_deps() {
    if ! have cargo; then
        log "cargo не найден, устанавливаю зависимости"
        if have pacman; then
            install_deps_arch
        elif have apt-get; then
            install_deps_debian
        else
            die "cargo не найден; установите rust и webkit2gtk-4.1/gtk3"
        fi
    fi
    if ! have pkg-config || ! pkg-config --exists webkit2gtk-4.1 || ! pkg-config --exists gtk+-3.0; then
        log "Устанавливаю системные зависимости WebKitGTK/GTK3"
        if have pacman; then
            install_deps_arch
        elif have apt-get; then
            install_deps_debian
        else
            die "нужны webkit2gtk-4.1 и gtk3 (pkg-config)"
        fi
    fi
}

resolve_version() {
    if [[ -n "$VERSION" ]]; then
        return
    fi
    if have curl; then
        VERSION="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null \
            | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
            | head -n1 || true)"
    fi
    if [[ -z "$VERSION" ]]; then
        VERSION="main"
    fi
}

have curl || die "нужен curl"
have tar || die "нужен tar"
ensure_deps
resolve_version

if [[ "$VERSION" == "main" ]]; then
    REF="main"
    ARCHIVE_URL="https://github.com/$REPO/archive/refs/heads/main.tar.gz"
else
    REF="$VERSION"
    [[ "$REF" == v* ]] || REF="v$REF"
    ARCHIVE_URL="https://github.com/$REPO/archive/refs/tags/$REF.tar.gz"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

log "Загрузка $REPO ($REF)"
curl -fsSL "$ARCHIVE_URL" | tar -xz -C "$TMP_DIR"
SRC_DIR="$(find "$TMP_DIR" -mindepth 1 -maxdepth 1 -type d | head -n1)"
[[ -n "$SRC_DIR" && -f "$SRC_DIR/Cargo.toml" ]] || die "не удалось распаковать архив"

log "Сборка release (кэш: $BUILD_DIR)"
CARGO_TARGET_DIR="$BUILD_DIR" cargo build --release --locked --manifest-path "$SRC_DIR/Cargo.toml"
BIN="$BUILD_DIR/release/proton-mail-web"
[[ -x "$BIN" ]] || die "бинарник не собран: $BIN"

log "Установка в $PREFIX"
install -Dm755 "$BIN" "$PREFIX/bin/proton-mail-web"
install -Dm644 "$SRC_DIR/proton-mail-web.desktop" "$DATA_HOME/applications/proton-mail-web.desktop"
install -Dm644 "$SRC_DIR/icons/proton-mail.svg" "$DATA_HOME/icons/hicolor/scalable/apps/proton-mail-web.svg"
mkdir -p "$DATA_HOME/icons/hicolor/32x32/apps" "$DATA_HOME/icons/hicolor/128x128/apps" \
    "$DATA_HOME/icons/hicolor/256x256/apps" "$DATA_HOME/icons/hicolor/512x512/apps"
install -Dm644 "$SRC_DIR/icons/32x32.png" "$DATA_HOME/icons/hicolor/32x32/apps/proton-mail-web.png"
install -Dm644 "$SRC_DIR/icons/128x128.png" "$DATA_HOME/icons/hicolor/128x128/apps/proton-mail-web.png"
install -Dm644 "$SRC_DIR/icons/256x256.png" "$DATA_HOME/icons/hicolor/256x256/apps/proton-mail-web.png"
install -Dm644 "$SRC_DIR/icons/512x512.png" "$DATA_HOME/icons/hicolor/512x512/apps/proton-mail-web.png"

if have update-desktop-database; then
    update-desktop-database "$DATA_HOME/applications" >/dev/null 2>&1 || true
fi
if have gtk-update-icon-cache; then
    gtk-update-icon-cache -f -t "$DATA_HOME/icons/hicolor" >/dev/null 2>&1 || true
fi

"$PREFIX/bin/proton-mail-web" --version
log "Готово: $PREFIX/bin/proton-mail-web"
if [[ ":$PATH:" != *":$PREFIX/bin:"* ]]; then
    log "Добавьте $PREFIX/bin в PATH"
fi
