#!/bin/sh
# Legatus installer — https://legatus.piyushbodaa.com
# Usage: curl -fsSL https://legatus.piyushbodaa.com/install | sh
set -eu

REPO="piyushbodaa/legatus"
BIN="legatus"

# ---- Styling ---------------------------------------------------------------

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  IS_TTY=1
  RED='\033[1;31m'
  GREEN='\033[32m'
  YELLOW='\033[33m'
  BOLD='\033[1m'
  DIM='\033[2m'
  RESET='\033[0m'
  HIDE_CURSOR='\033[?25l'
  SHOW_CURSOR='\033[?25h'
else
  IS_TTY=0
  RED=''
  GREEN=''
  YELLOW=''
  BOLD=''
  DIM=''
  RESET=''
  HIDE_CURSOR=''
  SHOW_CURSOR=''
fi

TMPDIR_WORK=""
BG_PID=""
INTERRUPTED=0
STAGE_BIN=""
INSTALLED_VIA=""

cleanup() {
  if [ -n "$BG_PID" ]; then
    kill "$BG_PID" 2>/dev/null || true
    wait "$BG_PID" 2>/dev/null || true
    BG_PID=""
  fi
  if [ "$IS_TTY" -eq 1 ]; then
    if [ "$INTERRUPTED" -eq 1 ]; then
      printf '\r\033[2K'
    fi
    printf '%b' "$SHOW_CURSOR"
  fi
  if [ -n "$TMPDIR_WORK" ] && [ -d "$TMPDIR_WORK" ]; then
    rm -rf "$TMPDIR_WORK"
    TMPDIR_WORK=""
  fi
}

on_int() {
  INTERRUPTED=1
  cleanup
  exit 130
}

on_term() {
  INTERRUPTED=1
  cleanup
  exit 143
}

trap cleanup EXIT
trap on_int INT
trap on_term TERM

say()  { printf '  %b\n' "$*"; }
ok()   { printf '  %b✓%b %b\n' "$GREEN" "$RESET" "$*"; }
warn() { printf '  %b!%b %b\n' "$YELLOW" "$RESET" "$*"; }
die()  { printf '  %b✗%b %b\n' "$RED" "$RESET" "$*" >&2; exit 1; }

short_path() {
  case "$1" in
    "$HOME")   printf '~' ;;
    "$HOME"/*) printf '~/%s' "${1#"$HOME"/}" ;;
    *)         printf '%s' "$1" ;;
  esac
}

path_for_export() {
  case "$1" in
    "$HOME")   printf '$HOME' ;;
    "$HOME"/*) printf '$HOME/%s' "${1#"$HOME"/}" ;;
    *)         printf '%s' "$1" ;;
  esac
}

human_size() {
  bytes=$(wc -c < "$1" | tr -d ' ')
  awk -v b="$bytes" 'BEGIN {
    if (b >= 1048576) printf "%.1f MB", b / 1048576;
    else if (b >= 1024) printf "%.0f KB", b / 1024;
    else printf "%d B", b;
  }'
}

# Run a command quietly with a single-line spinner when attached to a TTY.
# Usage: run_step "Label" log_file cmd [args...]
run_step() {
  label="$1"
  logfile="$2"
  shift 2

  "$@" >"$logfile" 2>&1 &
  BG_PID=$!

  if [ "$IS_TTY" -eq 1 ]; then
    printf '%b' "$HIDE_CURSOR"
    start_ts=$(date +%s)
    frames='⠋ ⠙ ⠹ ⠸ ⠼ ⠴ ⠦ ⠧ ⠇ ⠏'
    i=0
    while kill -0 "$BG_PID" 2>/dev/null; do
      now_ts=$(date +%s)
      elapsed=$((now_ts - start_ts))
      idx=$((i % 10 + 1))
      frame=$(printf '%s' "$frames" | awk -v n="$idx" '{ print $n }')
      if [ "$elapsed" -ge 2 ]; then
        printf '\r\033[2K  %b%s%b %s %b%ds%b' "$RED" "$frame" "$RESET" "$label" "$DIM" "$elapsed" "$RESET"
      else
        printf '\r\033[2K  %b%s%b %s' "$RED" "$frame" "$RESET" "$label"
      fi
      i=$((i + 1))
      sleep 0.12 2>/dev/null || sleep 1
    done
    printf '\r\033[2K%b' "$SHOW_CURSOR"
  fi

  if wait "$BG_PID"; then
    rc=0
  else
    rc=$?
  fi
  BG_PID=""
  if [ "$INTERRUPTED" -eq 1 ] || [ "$rc" -eq 130 ] || [ "$rc" -eq 143 ]; then
    exit "$rc"
  fi
  return "$rc"
}

# ---- Platform detection ----------------------------------------------------

detect_platform() {
  os=$(uname -s)
  arch=$(uname -m)

  # Prefer native arm64 on Apple Silicon even inside a Rosetta shell.
  if [ "$os" = "Darwin" ] && [ "$arch" = "x86_64" ]; then
    if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || printf 0)" = "1" ]; then
      arch="arm64"
    fi
  fi

  case "$os" in
    Linux)  os_label="linux" ;;
    Darwin) os_label="macos" ;;
    *)      os_label="$os" ;;
  esac

  case "$arch" in
    x86_64 | amd64)  arch_label="x86_64" ;;
    arm64 | aarch64) arch_label="arm64" ;;
    *)               arch_label="$arch" ;;
  esac

  PLATFORM="${os_label}-${arch_label}"

  case "${os_label}:${arch_label}" in
    linux:x86_64) TARGET="x86_64-unknown-linux-musl" ;;
    linux:arm64)  TARGET="aarch64-unknown-linux-musl" ;;
    macos:arm64)  TARGET="aarch64-apple-darwin" ;;
    macos:x86_64) TARGET="x86_64-apple-darwin" ;;
    *)            TARGET="" ;;
  esac
}

choose_install_dir() {
  if [ -n "${LEGATUS_INSTALL_DIR:-}" ]; then
    INSTALL_DIR="$LEGATUS_INSTALL_DIR"
    return
  fi

  # Update in-place when legatus is already installed under $HOME (e.g. ~/.cargo/bin).
  existing=$(command -v "$BIN" 2>/dev/null || true)
  if [ -n "$existing" ]; then
    existing_dir=$(dirname "$existing")
    case "$existing_dir" in
      "$HOME"/*)
        if [ -w "$existing_dir" ]; then
          INSTALL_DIR="$existing_dir"
          return
        fi
        ;;
    esac
  fi

  INSTALL_DIR="$HOME/.local/bin"
}

check_install_dir() {
  if [ -e "$INSTALL_DIR" ]; then
    [ -d "$INSTALL_DIR" ] || die "$(short_path "$INSTALL_DIR") exists and is not a directory."
    [ -w "$INSTALL_DIR" ] || die "Cannot write to $(short_path "$INSTALL_DIR"). Check permissions or set LEGATUS_INSTALL_DIR."
    return 0
  fi

  parent="$INSTALL_DIR"
  while [ ! -e "$parent" ]; do
    next=$(dirname "$parent")
    [ "$next" = "$parent" ] && break
    parent="$next"
  done
  if [ ! -d "$parent" ] || [ ! -w "$parent" ]; then
    die "Cannot create $(short_path "$INSTALL_DIR"). Check permissions or set LEGATUS_INSTALL_DIR."
  fi
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print $1 }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{ print $1 }'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$1" | awk '{ print $NF }'
  else
    return 1
  fi
}

resolve_latest_tag() {
  if [ -n "${LEGATUS_VERSION:-}" ]; then
    case "$LEGATUS_VERSION" in
      v*) printf '%s' "$LEGATUS_VERSION" ;;
      *)  printf 'v%s' "$LEGATUS_VERSION" ;;
    esac
    return 0
  fi

  final_url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest" 2>/dev/null || true)
  case "$final_url" in
    *"/releases/tag/"*)
      tag="${final_url##*/releases/tag/}"
      printf '%s' "$tag" | grep -Eq '^v[0-9A-Za-z._-]+$' || return 1
      printf '%s' "$tag"
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

install_binary() {
  src="$1"
  [ -f "$src" ] || die "Built binary was not found at ${src}."
  mkdir -p "$INSTALL_DIR" 2>/dev/null || die "Cannot create $(short_path "$INSTALL_DIR"). Check permissions or set LEGATUS_INSTALL_DIR."

  dest="$INSTALL_DIR/$BIN"
  tmp_dest="$INSTALL_DIR/.${BIN}.tmp.$$"

  cp "$src" "$tmp_dest" 2>/dev/null || {
    rm -f "$tmp_dest" 2>/dev/null || true
    die "Cannot write to $(short_path "$INSTALL_DIR"). Check permissions or set LEGATUS_INSTALL_DIR."
  }
  chmod 755 "$tmp_dest" 2>/dev/null || {
    rm -f "$tmp_dest" 2>/dev/null || true
    die "Cannot make $(short_path "$dest") executable."
  }
  mv -f "$tmp_dest" "$dest" 2>/dev/null || {
    rm -f "$tmp_dest" 2>/dev/null || true
    die "Cannot install to $(short_path "$dest"). Check permissions or set LEGATUS_INSTALL_DIR."
  }
  [ -x "$dest" ] || die "Install failed: $(short_path "$dest") is not executable."
}

try_prebuilt() {
  [ -n "$TARGET" ] || return 1
  command -v tar >/dev/null 2>&1 || return 1

  tag=$(resolve_latest_tag) || return 1
  asset="${BIN}-${TARGET}.tar.gz"
  base_url="https://github.com/${REPO}/releases/download/${tag}"
  archive="$TMPDIR_WORK/$asset"
  sums="$TMPDIR_WORK/checksums.txt"

  run_step "Downloading legatus ${tag} (${PLATFORM})…" "$TMPDIR_WORK/dl.log" \
    curl -fsSL "${base_url}/${asset}" -o "$archive" || return 1
  run_step "Verifying checksum…" "$TMPDIR_WORK/sum.log" \
    curl -fsSL "${base_url}/checksums.txt" -o "$sums" || return 1

  expected=$(awk -v f="$asset" '$2 == f || $2 == "*" f { print $1; exit }' "$sums")
  if [ -z "$expected" ]; then
    die "Release checksum for ${asset} was not found."
  fi

  actual=$(sha256_file "$archive") || die "No SHA-256 tool found (need sha256sum, shasum, or openssl) to verify ${asset}."
  if [ "$actual" != "$expected" ]; then
    die "Checksum mismatch for ${asset} (expected ${expected}, got ${actual})."
  fi

  tar -xzf "$archive" -C "$TMPDIR_WORK" || return 1
  [ -f "$TMPDIR_WORK/$BIN" ] || return 1
  chmod 755 "$TMPDIR_WORK/$BIN" || return 1

  # Ensure the downloaded binary actually executes on this system.
  "$TMPDIR_WORK/$BIN" --version >/dev/null 2>&1 || return 1

  STAGE_BIN="$TMPDIR_WORK/$BIN"
  INSTALLED_VIA="$PLATFORM"
  return 0
}

build_from_source() {
  if ! command -v cargo >/dev/null 2>&1; then
    die "No prebuilt binary for ${PLATFORM}, and Rust/Cargo is not installed.\n    Install Rust from https://rustup.rs and re-run."
  fi

  stage="$TMPDIR_WORK/cargo-root"
  mkdir -p "$stage"
  build_log="$TMPDIR_WORK/cargo.log"

  if [ -n "${LEGATUS_VERSION:-}" ]; then
    tag=$(resolve_latest_tag)
    run_step "Building legatus ${tag} from source…" "$build_log" \
      cargo install --quiet --locked --force --root "$stage" --git "https://github.com/${REPO}" --tag "$tag" || {
        printf '\n' >&2
        tail -n 25 "$build_log" >&2 || true
        die "Build failed."
      }
  else
    run_step "Building legatus from source…" "$build_log" \
      cargo install --quiet --locked --force --root "$stage" --git "https://github.com/${REPO}" || {
        printf '\n' >&2
        tail -n 25 "$build_log" >&2 || true
        die "Build failed."
      }
  fi

  STAGE_BIN="$stage/bin/$BIN"
  INSTALLED_VIA="${PLATFORM}, built from source"
}

# ---- Main ------------------------------------------------------------------

main() {
  command -v curl >/dev/null 2>&1 || die "curl is required to install legatus."

  if [ -n "${LEGATUS_VERSION:-}" ]; then
    case "$LEGATUS_VERSION" in
      v*) check_tag="$LEGATUS_VERSION" ;;
      *)  check_tag="v$LEGATUS_VERSION" ;;
    esac
    printf '%s' "$check_tag" | grep -Eq '^v[0-9A-Za-z._-]+$' || die "Invalid LEGATUS_VERSION: ${LEGATUS_VERSION}"
  fi

  detect_platform
  choose_install_dir
  check_install_dir
  TMPDIR_WORK=$(mktemp -d 2>/dev/null || mktemp -d -t legatus)

  printf '\n  %b▛▜%b %bLegatus%b\n\n' "$RED" "$RESET" "$BOLD" "$RESET"

  if ! try_prebuilt; then
    build_from_source
  fi

  install_binary "$STAGE_BIN"

  dest="$INSTALL_DIR/$BIN"
  ver=$("$dest" --version 2>/dev/null | awk '{ print $2 }' || true)
  size=$(human_size "$dest")
  shown=$(short_path "$dest")

  if [ -n "$ver" ]; then
    ok "Installed ${BOLD}legatus ${ver}${RESET} to ${BOLD}${shown}${RESET}"
  else
    ok "Installed to ${BOLD}${shown}${RESET}"
  fi
  say "${DIM}${INSTALLED_VIA} · ${size}${RESET}"

  case ":${PATH:-}:" in
    *":${INSTALL_DIR}:"*)
      resolved=$(command -v "$BIN" 2>/dev/null || true)
      if [ -n "$resolved" ] && [ "$resolved" != "$dest" ]; then
        printf '\n'
        warn "Another ${BIN} at $(short_path "$resolved") comes earlier in PATH."
      fi
      ;;
    *)
      printf '\n'
      warn "Add $(short_path "$INSTALL_DIR") to your PATH:"
      shell_name=$(basename "${SHELL:-sh}")
      export_dir=$(path_for_export "$INSTALL_DIR")
      case "$shell_name" in
        fish) say "${DIM}fish_add_path ${export_dir}${RESET}" ;;
        zsh)  say "${DIM}echo 'export PATH=\"${export_dir}:\$PATH\"' >> ~/.zshrc${RESET}" ;;
        *)    say "${DIM}echo 'export PATH=\"${export_dir}:\$PATH\"' >> ~/.bashrc${RESET}" ;;
      esac
      ;;
  esac

  printf '\n'
  say "Run ${BOLD}legatus${RESET} to begin, or ${BOLD}legatus drill${RESET} to try it first."
  printf '\n'
}

main "$@"
