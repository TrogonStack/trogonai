# shellcheck shell=bash
# Pinned Rex release used by the ignored rex-nats recovery test.
#
# Rex is Superlogical's terminal server. The public Linux release archive is
# published at https://www.superlogical.com/rex/docs/linux/installation and its
# checksums are listed in the official release metadata:
#   https://blob.superlogical.com/api/releases/rex/stable
#
# Rex 1.0.1 (commit fd6318a2a8b1aeb29f554dc25d55aaaa8febbdb0) is the stable
# release whose server API is revision 31, the revision rex-nats negotiates.
# Both the archive and the extracted binary are pinned by sha256. The binary is
# installed into the user cache, never into a host-wide location, and its
# `rex version --json` output is checked before it is handed to a test.

REX_RELEASE_VERSION=1.0.1
REX_RELEASE_COMMIT=fd6318a2a8b1aeb29f554dc25d55aaaa8febbdb0
REX_RELEASE_API_REVISION=31

rex_release_arch() {
  case "$(uname -m)" in
    x86_64 | amd64) printf 'amd64\n' ;;
    aarch64 | arm64) printf 'arm64\n' ;;
    *) echo "unsupported architecture for Rex Linux release: $(uname -m)" >&2; return 1 ;;
  esac
}

rex_release_artifact() {
  local arch=$1
  case "$arch" in
    amd64)
      REX_RELEASE_ARCHIVE_SHA256=5edbd023e837b88cc376b547ac0c8408091930ba61cb941e5b429da1e22a19ac
      REX_RELEASE_BINARY_SHA256=302dffb09e4e0eb955bbc43119cf75357cc2955008f6137c1d690d15ebd8a32f
      ;;
    arm64)
      REX_RELEASE_ARCHIVE_SHA256=8668f9a895c444e18c6df83094e290cdb920c5ae7cbc92eb4d3e12fc10d05cea
      REX_RELEASE_BINARY_SHA256=cfaf772e5aeb287a3ed871efe7cdea42ef73829888110de8047df97567486535
      ;;
    *) echo "no pinned Rex release artifact for architecture: $arch" >&2; return 1 ;;
  esac
}

rex_sha256_matches() {
  local file=$1 expected=$2 actual
  [[ -f "$file" ]] || return 1
  actual=$(sha256sum "$file")
  [[ ${actual%% *} == "$expected" ]]
}

rex_verify_binary() {
  local binary=$1 arch=$2 expected_platform="linux_$2" json
  json=$("$binary" version --json)
  python3 - "$REX_RELEASE_VERSION" "$REX_RELEASE_COMMIT" "$REX_RELEASE_API_REVISION" "$expected_platform" "$json" <<'PY'
import json
import sys

version, commit, revision, platform = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
info = json.loads(sys.argv[5])
expected = {
    "rex_version": version,
    "commit": commit,
    "api_revision": revision,
    "platform": platform,
    "dirty": False,
}
for key, value in expected.items():
    if info.get(key) != value:
        raise SystemExit(
            f"Rex binary does not match pinned release: {key}={info.get(key)!r}, expected {value!r}"
        )
PY
}

# Provision the pinned binary if needed, verify it, and print its absolute path.
rex_binary_path() {
  [[ "$(uname -s)" == Linux ]] || {
    echo "Rex Linux server binaries require Linux; this host is $(uname -s)" >&2
    return 1
  }
  local arch cache_root binary tmp archive url
  arch=$(rex_release_arch) || return 1
  rex_release_artifact "$arch" || return 1

  cache_root="${XDG_CACHE_HOME:-$HOME/.cache}/trogonai/rex/$REX_RELEASE_VERSION-$REX_RELEASE_COMMIT/$arch"
  binary="$cache_root/rex"
  if rex_sha256_matches "$binary" "$REX_RELEASE_BINARY_SHA256"; then
    if rex_verify_binary "$binary" "$arch"; then
      printf '%s\n' "$binary"
      return 0
    fi
    echo "Cached Rex binary failed verification; downloading it again" >&2
  fi

  mkdir -p "$cache_root"
  tmp=$(mktemp -d "$cache_root.tmp.XXXXXX")
  archive="$tmp/rex.tar.gz"
  url="https://blob.superlogical.com/download/rex/stable/$REX_RELEASE_COMMIT/rex-linux-$arch.tar.gz"
  echo "Downloading pinned Rex $REX_RELEASE_VERSION ($arch) from $url" >&2
  if ! curl -fsSL --retry 3 -o "$archive" "$url"; then
    rm -rf "$tmp"
    return 1
  fi
  if ! rex_sha256_matches "$archive" "$REX_RELEASE_ARCHIVE_SHA256"; then
    rm -rf "$tmp"
    echo "Rex release archive checksum mismatch" >&2
    return 1
  fi
  if ! tar -xzf "$archive" -C "$tmp" rex; then
    rm -rf "$tmp"
    return 1
  fi
  if ! rex_sha256_matches "$tmp/rex" "$REX_RELEASE_BINARY_SHA256"; then
    rm -rf "$tmp"
    echo "Rex release binary checksum mismatch" >&2
    return 1
  fi
  chmod 755 "$tmp/rex"
  if ! rex_verify_binary "$tmp/rex" "$arch"; then
    rm -rf "$tmp"
    return 1
  fi
  mv "$tmp/rex" "$binary"
  rm -rf "$tmp"
  printf '%s\n' "$binary"
}
