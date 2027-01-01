#!/bin/sh
# Installs the latest Software Factory release:
#   curl -fsSL https://raw.githubusercontent.com/ertanusta/software-factory/main/install.sh | sh
#
# SF_INSTALL_DIR  where the files go (default: ~/.local/share/software-factory)
# SF_BIN_DIR      where the `software-factory` command goes (default: ~/.local/bin)
set -eu

main() {
  base=${SF_DOWNLOAD_URL:-https://github.com/ertanusta/software-factory/releases/latest/download}
  dir=${SF_INSTALL_DIR:-$HOME/.local/share/software-factory}
  bin=${SF_BIN_DIR:-$HOME/.local/bin}

  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=aarch64-apple-darwin ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
    *) fail "there is no package for $(uname -s) $(uname -m); build from source instead" ;;
  esac
  file=software-factory-$target.tar.gz

  mkdir -p "$dir" "$bin"
  tmp=$(mktemp -d "$dir/.install.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT

  echo "Downloading $file"
  curl -fL --progress-bar -o "$tmp/$file" "$base/$file" || fail "download failed"
  curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS" || fail "download failed"
  want=$(awk -v f="$file" '$2 == f { print $1 }' "$tmp/SHA256SUMS")
  if command -v sha256sum >/dev/null 2>&1; then got=$(sha256sum "$tmp/$file"); else got=$(shasum -a 256 "$tmp/$file"); fi
  [ -n "$want" ] && [ "$want" = "${got%% *}" ] || fail "checksum mismatch"

  tar -xzf "$tmp/$file" -C "$tmp"
  new=$tmp/software-factory
  version=$("$new/sf-server" --version) || fail "the server does not run on this computer"

  rm -rf "$dir/web"
  mv "$new/web" "$dir/web"
  mv -f "$new/LICENSE" "$new/sf" "$new/sf-server" "$dir/"

  # A script, not a link: the server finds its other files next to itself
  printf '#!/bin/sh\nexec "%s/sf-server" "$@"\n' "$dir" > "$bin/software-factory"
  chmod +x "$bin/software-factory"

  echo "Installed $version in $dir"
  case ":$PATH:" in
    *":$bin:"*) echo "Start it with: software-factory" ;;
    *) echo "Start it with: $bin/software-factory" ;;
  esac
  echo "Then open http://localhost:7171"
}

fail() {
  echo "install: $1" >&2
  exit 1
}

main "$@"
