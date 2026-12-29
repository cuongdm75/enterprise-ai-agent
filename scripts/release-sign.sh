#!/usr/bin/env bash
set -euo pipefail

# Ed25519 release signing helper compatible with:
# apps/enterprise-desktop/src-tauri/src/self_updater.rs
#
# - Public key env var:  EAA_UPDATE_ED25519_PUBKEY (base64 of raw 32-byte key, or 64-char hex)
# - Private key env var: EAA_UPDATE_ED25519_PRIVATE_KEY (PKCS#8 PEM, or base64/hex raw 32-byte seed)
# - Signature files:     <asset>.sig (base64 of raw 64-byte Ed25519 signature)

_CLEANUP_DIR=""
cleanup_tmp() {
  if [[ -n "${_CLEANUP_DIR}" && -d "${_CLEANUP_DIR}" ]]; then
    rm -rf "${_CLEANUP_DIR}"
  fi
}
trap cleanup_tmp EXIT

usage() {
  cat >&2 <<'EOF'
Usage:
  scripts/release-sign.sh keygen [output-dir]
  scripts/release-sign.sh sign <assets-dir>
  scripts/release-sign.sh verify <asset-file> <sig-file> <pubkey-b64-hex-or-pem>
EOF
  exit 2
}

require_openssl() {
  if ! command -v openssl >/dev/null 2>&1; then
    echo "error: openssl is required" >&2
    exit 1
  fi
}

b64_encode_oneline() {
  base64 | tr -d '\r\n'
}

b64_decode() {
  if base64 -d </dev/null >/dev/null 2>&1; then
    base64 -d
  else
    base64 -D
  fi
}

hex_to_bin() {
  python3 -c '
import sys
sys.stdout.buffer.write(bytes.fromhex(sys.argv[1]))
' "$1"
}

# Writes a PKCS#8 PEM private key derived from EAA_UPDATE_ED25519_PRIVATE_KEY (PEM, b64 seed, or hex seed)
# to the destination path passed as $1.
write_private_key_pem() {
  local dest="$1"
  local raw="${EAA_UPDATE_ED25519_PRIVATE_KEY:-}"
  if [[ -z "${raw}" ]]; then
    echo "error: EAA_UPDATE_ED25519_PRIVATE_KEY is not set" >&2
    exit 1
  fi

  if [[ "${raw}" == *"BEGIN PRIVATE KEY"* ]]; then
    printf '%s\n' "${raw}" > "${dest}"
    chmod 600 "${dest}"
    return 0
  fi

  local compact
  compact="$(printf '%s' "${raw}" | tr -d '[:space:]')"

  local der_prefix_hex="302e020100300506032b657004220420"
  local seed_hex=""

  if [[ "${compact}" =~ ^[0-9a-fA-F]{64}$ ]]; then
    seed_hex="${compact}"
  else
    local seed_bin
    seed_bin="$(mktemp)"
    if ! printf '%s' "${compact}" | b64_decode > "${seed_bin}" 2>/dev/null; then
      rm -f "${seed_bin}"
      echo "error: EAA_UPDATE_ED25519_PRIVATE_KEY must be PKCS#8 PEM, 64-char hex seed, or base64 32-byte seed" >&2
      exit 1
    fi
    local size
    size="$(wc -c < "${seed_bin}" | tr -d '[:space:]')"
    if [[ "${size}" != "32" ]]; then
      rm -f "${seed_bin}"
      echo "error: decoded Ed25519 private key seed must be exactly 32 bytes (got ${size})" >&2
      exit 1
    fi
    seed_hex="$(od -An -tx1 -v "${seed_bin}" | tr -d '[:space:]')"
    rm -f "${seed_bin}"
  fi

  local der_file
  der_file="$(mktemp)"
  hex_to_bin "${der_prefix_hex}${seed_hex}" > "${der_file}"
  openssl pkey -inform DER -in "${der_file}" -out "${dest}"
  rm -f "${der_file}"
  chmod 600 "${dest}"
}

# Writes a SubjectPublicKeyInfo PEM file from a raw 32-byte key (base64 or hex) or PEM file path.
write_public_key_pem() {
  local input="$1"
  local dest="$2"

  if [[ -f "${input}" ]]; then
    cp "${input}" "${dest}"
    return 0
  fi

  local compact
  compact="$(printf '%s' "${input}" | tr -d '[:space:]')"
  local spki_prefix_hex="302a300506032b6570032100"
  local key_hex=""

  if [[ "${compact}" =~ ^[0-9a-fA-F]{64}$ ]]; then
    key_hex="${compact}"
  else
    local key_bin
    key_bin="$(mktemp)"
    if ! printf '%s' "${compact}" | b64_decode > "${key_bin}" 2>/dev/null; then
      rm -f "${key_bin}"
      echo "error: public key must be an existing PEM file, 64-char hex, or base64 32-byte key" >&2
      exit 1
    fi
    local size
    size="$(wc -c < "${key_bin}" | tr -d '[:space:]')"
    if [[ "${size}" != "32" ]]; then
      rm -f "${key_bin}"
      echo "error: decoded Ed25519 public key must be exactly 32 bytes (got ${size})" >&2
      exit 1
    fi
    key_hex="$(od -An -tx1 -v "${key_bin}" | tr -d '[:space:]')"
    rm -f "${key_bin}"
  fi

  local der_file
  der_file="$(mktemp)"
  hex_to_bin "${spki_prefix_hex}${key_hex}" > "${der_file}"
  openssl pkey -pubin -inform DER -in "${der_file}" -out "${dest}"
  rm -f "${der_file}"
}

cmd_keygen() {
  require_openssl
  local out_dir="${1:-.}"
  mkdir -p "${out_dir}"
  local priv="${out_dir}/ed25519_private.pem"
  local pub="${out_dir}/ed25519_public.pem"
  local pub_b64_file="${out_dir}/ed25519_public.b64"

  umask 077
  openssl genpkey -algorithm ED25519 -out "${priv}"
  openssl pkey -in "${priv}" -pubout -out "${pub}"
  # SubjectPublicKeyInfo DER for Ed25519 is 44 bytes: 12-byte ASN.1 header + 32-byte raw key.
  openssl pkey -pubin -in "${pub}" -outform DER | tail -c 32 | b64_encode_oneline > "${pub_b64_file}"
  printf '\n' >> "${pub_b64_file}"
  chmod 644 "${pub}" "${pub_b64_file}"

  echo "Generated Ed25519 release signing keypair:"
  echo "  Private key (store as GitHub secret EAA_UPDATE_ED25519_PRIVATE_KEY): ${priv}"
  echo "  Public key PEM: ${pub}"
  echo "  Public key b64 (store as GitHub variable/secret EAA_UPDATE_ED25519_PUBKEY): $(tr -d '[:space:]' < "${pub_b64_file}")"
}

cmd_sign() {
  require_openssl
  local dir="${1:-}"
  if [[ -z "${dir}" || ! -d "${dir}" ]]; then
    echo "error: assets directory does not exist: ${dir}" >&2
    exit 1
  fi

  _CLEANUP_DIR="$(mktemp -d)"
  local tmp_dir="${_CLEANUP_DIR}"

  local priv_pem="${tmp_dir}/priv.pem"
  write_private_key_pem "${priv_pem}"

  local pub_pem="${tmp_dir}/pub.pem"
  openssl pkey -in "${priv_pem}" -pubout -out "${pub_pem}"

  local verify_pub_pem="${pub_pem}"
  if [[ -n "${EAA_UPDATE_ED25519_PUBKEY:-}" ]]; then
    verify_pub_pem="${tmp_dir}/expected_pub.pem"
    write_public_key_pem "${EAA_UPDATE_ED25519_PUBKEY}" "${verify_pub_pem}"
    if ! cmp -s "${pub_pem}" "${verify_pub_pem}"; then
      echo "error: EAA_UPDATE_ED25519_PRIVATE_KEY does not match EAA_UPDATE_ED25519_PUBKEY" >&2
      exit 1
    fi
  fi

  shopt -s nullglob
  local signed_count=0
  local file base sig_raw sig_out
  for file in "${dir}"/*; do
    [[ -f "${file}" ]] || continue
    base="$(basename "${file}")"
    case "${base}" in
      *.sig|checksums-sha256.txt)
        continue
        ;;
    esac
    sig_raw="${tmp_dir}/${base}.sig.raw"
    sig_out="${file}.sig"
    openssl pkeyutl -sign -inkey "${priv_pem}" -rawin -in "${file}" -out "${sig_raw}"
    openssl pkeyutl -verify -pubin -inkey "${verify_pub_pem}" -rawin -in "${file}" -sigfile "${sig_raw}" >/dev/null
    b64_encode_oneline < "${sig_raw}" > "${sig_out}"
    printf '\n' >> "${sig_out}"
    echo "Signed ${base} -> ${base}.sig"
    signed_count=$((signed_count + 1))
  done

  if (( signed_count == 0 )); then
    echo "error: no signable release assets found in ${dir}" >&2
    exit 1
  fi
}

cmd_verify() {
  require_openssl
  local asset="${1:-}"
  local sig_file="${2:-}"
  local pubkey="${3:-}"
  if [[ ! -f "${asset}" || ! -f "${sig_file}" || -z "${pubkey}" ]]; then
    usage
  fi

  _CLEANUP_DIR="$(mktemp -d)"
  local tmp_dir="${_CLEANUP_DIR}"

  local pub_pem="${tmp_dir}/pub.pem"
  write_public_key_pem "${pubkey}" "${pub_pem}"

  local sig_raw="${tmp_dir}/sig.raw"
  local sig_size
  sig_size="$(wc -c < "${sig_file}" | tr -d '[:space:]')"
  if [[ "${sig_size}" == "64" ]]; then
    cp "${sig_file}" "${sig_raw}"
  else
    local compact
    compact="$(tr -d '[:space:]' < "${sig_file}")"
    if [[ "${compact}" =~ ^[0-9a-fA-F]{128}$ ]]; then
      hex_to_bin "${compact}" > "${sig_raw}"
    else
      printf '%s' "${compact}" | b64_decode > "${sig_raw}"
    fi
  fi

  local raw_len
  raw_len="$(wc -c < "${sig_raw}" | tr -d '[:space:]')"
  if [[ "${raw_len}" != "64" ]]; then
    echo "error: decoded signature must be 64 bytes (got ${raw_len})" >&2
    exit 1
  fi

  openssl pkeyutl -verify -pubin -inkey "${pub_pem}" -rawin -in "${asset}" -sigfile "${sig_raw}"
  echo "OK: ${asset} matches ${sig_file}"
}

case "${1:-}" in
  keygen) shift; cmd_keygen "$@" ;;
  sign)   shift; cmd_sign "$@" ;;
  verify) shift; cmd_verify "$@" ;;
  *)      usage ;;
esac
