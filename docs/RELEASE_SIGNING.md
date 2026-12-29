# Desktop Release Signing (Ed25519)

The desktop self-updater ([`self_updater.rs`](../apps/enterprise-desktop/src-tauri/src/self_updater.rs)) verifies every downloaded release installer against:

1. **SHA-256 checksum** in `checksums-sha256.txt`, and
2. **Ed25519 detached signature** (`<asset>.sig`) verified with the compile-time embedded public key `EAA_UPDATE_ED25519_PUBKEY` (`option_env!("EAA_UPDATE_ED25519_PUBKEY")`).

If the public key or `<asset>.sig` is missing, or if verification fails, the updater refuses to install the update.

## Formats Accepted by `self_updater.rs`

| Artifact | Env var / file | Accepted encodings |
| --- | --- | --- |
| Public key | `EAA_UPDATE_ED25519_PUBKEY` | Standard base64 of raw 32-byte key (recommended) or 64-char hex |
| Signature | `<asset>.sig` (or `<asset>.ed25519.sig`) | Standard base64 of raw 64-byte signature (produced by CI), 128-char hex, or 64 raw bytes |
| Private key | `EAA_UPDATE_ED25519_PRIVATE_KEY` (CI secret only) | PKCS#8 PEM (`openssl genpkey -algorithm ED25519`), base64 32-byte seed, or 64-char hex seed |

## 1. Generate a Keypair

Keep the private key out of git and store it only in a password manager / HSM and GitHub Actions Secrets:

```bash
chmod +x scripts/release-sign.sh
./scripts/release-sign.sh keygen .release-keys
```

This creates:
- `.release-keys/ed25519_private.pem` — private signing key (mode `0600`)
- `.release-keys/ed25519_public.pem` — PEM public key
- `.release-keys/ed25519_public.b64` — base64 raw 32-byte public key for `EAA_UPDATE_ED25519_PUBKEY`

Delete the local `.release-keys/` directory once backed up securely.

## 2. Configure GitHub Actions

In **Settings → Secrets and variables → Actions**:

- **Variable** (or Secret) `EAA_UPDATE_ED25519_PUBKEY`: contents of `ed25519_public.b64`
- **Secret** `EAA_UPDATE_ED25519_PRIVATE_KEY`: full contents of `ed25519_private.pem` (PKCS#8 PEM)

In [`.github/workflows/desktop-release.yml`](../.github/workflows/desktop-release.yml):
- `build-desktop` injects `EAA_UPDATE_ED25519_PUBKEY` (when non-empty) into the Tauri build environment so the public key is compiled into the desktop binary.
- `publish-release` runs `scripts/release-sign.sh sign release-assets` before generating `checksums-sha256.txt`, asserting that `EAA_UPDATE_ED25519_PRIVATE_KEY` matches `EAA_UPDATE_ED25519_PUBKEY` when both are set.
- Before `Publish GitHub Release`, `publish-release` runs `sha256sum -c checksums-sha256.txt` and explicitly verifies every asset's detached signature with `scripts/release-sign.sh verify <asset> <asset>.sig <pubkey>`, failing the release if any signature is missing or invalid.
- On forks or repositories without signing secrets configured, the workflow emits a clear `::warning::` annotation, skips `.sig` generation and Ed25519 verification, and marks the release notes accordingly instead of failing the build.

## 3. Local Signing & Verification Before Release

Sign a local directory of built assets:

```bash
export EAA_UPDATE_ED25519_PRIVATE_KEY="$(cat .release-keys/ed25519_private.pem)"
export EAA_UPDATE_ED25519_PUBKEY="$(cat .release-keys/ed25519_public.b64)"
./scripts/release-sign.sh sign ./release-assets
```

Verify any downloaded or locally built asset against its `.sig` file:

```bash
./scripts/release-sign.sh verify \
  ./release-assets/Enterprise-AI-Agent_0.5.0_x64-setup.exe \
  ./release-assets/Enterprise-AI-Agent_0.5.0_x64-setup.exe.sig \
  "$(cat .release-keys/ed25519_public.b64)"
```

## 4. Key Rotation

Because `EAA_UPDATE_ED25519_PUBKEY` is compiled into each binary via `option_env!`, rotating the signing key breaks auto-updates for older binaries unless staged carefully:

1. **Generate the new keypair** (`ed25519_private_v2.pem` / `ed25519_public_v2.b64`).
2. **Bridge release**: Ship a transition release built with the **old** key, signed by the **old** private key, and document the upcoming manual upgrade if you want zero breakage—or temporarily accept both keys in `self_updater.rs` if dual-key verification is added before retiring the old key.
3. **Cutover**: Update `EAA_UPDATE_ED25519_PUBKEY` and `EAA_UPDATE_ED25519_PRIVATE_KEY` together in GitHub Actions settings, trigger a new tagged release, and verify the published `<asset>.sig` locally with `scripts/release-sign.sh verify`.
4. **Revocation**: If a private key is compromised, immediately rotate both values in GitHub settings, yank affected releases, and instruct users to reinstall from a verified release matching the new public key.
