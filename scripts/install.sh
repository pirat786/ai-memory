#!/usr/bin/env bash
set -euo pipefail

REPO="pirat786/ai-memory"
BIN_DIR="${AIMEM_BIN_DIR:-$HOME/.local/bin}"
FROM_SOURCE=0

for arg in "$@"; do
  case "$arg" in
    --from-source) FROM_SOURCE=1 ;;
    *) echo "Unknown option: $arg" >&2; exit 1 ;;
  esac
done

mkdir -p "$BIN_DIR"
TARGET="$BIN_DIR/aimem"

if [[ "$FROM_SOURCE" -eq 1 ]]; then
  echo "Building aimem-cli from source (no GUI/Tauri dependencies)..."
  cargo build --release -p aimem-cli
  cp target/release/aimem "$TARGET"
else
  OS="$(uname -s)"
  case "$OS" in
    Linux)  ASSET="aimem-linux-x64" ;;
    Darwin) echo "Prebuilt macOS binary is not published; run with --from-source" >&2; exit 1 ;;
    *) echo "Unsupported OS: $OS (use --from-source)" >&2; exit 1 ;;
  esac
  URL="https://github.com/$REPO/releases/latest/download/$ASSET"
  echo "Downloading $URL -> $TARGET ..."
  curl -fsSL "$URL" -o "$TARGET"
fi

chmod +x "$TARGET"
"$TARGET" setup
