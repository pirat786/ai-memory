#!/usr/bin/env bash
set -euo pipefail

REPO="${AIMEM_REPO:-pirat786/ai-memory}"
BRANCH="${AIMEM_BRANCH:-main}"
BIN_DIR="${AIMEM_BIN_DIR:-$HOME/.local/bin}"
FROM_SOURCE=0

case "${AIMEM_FROM_SOURCE:-}" in
  1|true|yes|TRUE|YES) FROM_SOURCE=1 ;;
esac

for arg in "$@"; do
  case "$arg" in
    --from-source) FROM_SOURCE=1 ;;
    *) echo "Unknown option: $arg" >&2; exit 1 ;;
  esac
done

mkdir -p "$BIN_DIR"
TARGET="$BIN_DIR/aimem"

TEMP_DIR=""
cleanup() {
  if [[ -n "$TEMP_DIR" && -d "$TEMP_DIR" ]]; then
    rm -rf "$TEMP_DIR"
  fi
}
trap cleanup EXIT

find_local_repo() {
  local script_dir=""
  if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
    script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." 2>/dev/null && pwd || true)"
  fi
  for dir in "$script_dir" "$PWD"; do
    if [[ -n "$dir" && -f "$dir/Cargo.toml" && -f "$dir/crates/aimem-cli/Cargo.toml" ]]; then
      echo "$dir"
      return 0
    fi
  done
  return 1
}

build_from_source() {
  if ! command -v cargo >/dev/null 2>&1; then
    echo "Rust/Cargo is required for --from-source. Install it from https://rustup.rs/ and re-run." >&2
    exit 1
  fi
  local repo_root=""
  if ! repo_root="$(find_local_repo)"; then
    if ! command -v git >/dev/null 2>&1; then
      echo "Git is required to clone $REPO automatically." >&2
      exit 1
    fi
    TEMP_DIR="$(mktemp -d)"
    repo_root="$TEMP_DIR/repo"
    echo "Cloning https://github.com/$REPO.git ($BRANCH) ..."
    git clone --depth 1 --branch "$BRANCH" "https://github.com/$REPO.git" "$repo_root"
  fi
  echo "Building aimem-cli from source in $repo_root (no GUI/Tauri dependencies)..."
  (cd "$repo_root" && cargo build --release -p aimem-cli)
  cp "$repo_root/target/release/aimem" "$TARGET.tmp"
  mv -f "$TARGET.tmp" "$TARGET"
}

if [[ "$FROM_SOURCE" -eq 1 ]]; then
  build_from_source
else
  OS="$(uname -s)"
  case "$OS" in
    Linux)
      ASSET="aimem-linux-x64"
      URL="https://github.com/$REPO/releases/latest/download/$ASSET"
      TEMP_DIR="$(mktemp -d)"
      echo "Downloading $URL ..."
      curl -fsSL "$URL" -o "$TEMP_DIR/aimem"
      mv -f "$TEMP_DIR/aimem" "$TARGET"
      ;;
    Darwin)
      echo "Prebuilt macOS binary is not published; falling back to building from source..."
      build_from_source
      ;;
    *)
      echo "Unsupported OS: $OS (use --from-source)" >&2
      exit 1
      ;;
  esac
fi

chmod +x "$TARGET"
echo "Installed binary -> $TARGET"
"$TARGET" setup
