//! Ed25519 signature verification for UNA release catalogs and manual-NAND manifests.

use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::{pkcs8::DecodePublicKey, Signature, VerifyingKey};
use serde::Deserialize;

/// Official UNA release catalog Ed25519 public key (`release-catalog-public-key.pem`).
pub const RELEASE_CATALOG_PUBLIC_KEY_PEM: &str = "\
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEA5IoSIC8EiYyAQwdS1D6dODtCsw7ANpiEge8DlXUcA4M=
-----END PUBLIC KEY-----
";

/// Parse the pinned UNA release catalog Ed25519 verifying key.
pub fn release_catalog_verifying_key() -> Result<VerifyingKey> {
    VerifyingKey::from_public_key_pem(RELEASE_CATALOG_PUBLIC_KEY_PEM)
        .context("Failed parsing pinned UNA release catalog Ed25519 public key")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedEnvelope {
    signed: String,
    signature: String,
}

fn parse_hex_signature(hex_sig: &str) -> Result<Signature> {
    let trimmed = hex_sig.trim();
    ensure!(
        trimmed.len() == 128 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid Ed25519 signature encoding: expected 128 hex characters"
    );
    let raw = hex::decode(trimmed).context("Failed decoding Ed25519 hex signature")?;
    Signature::from_slice(&raw).map_err(|e| anyhow::anyhow!("Invalid Ed25519 signature bytes: {e}"))
}

/// Strictly verify a signed JSON envelope (`{"signed": "...", "signature": "<128-hex>"}`).
///
/// Fails closed if the envelope is unsigned, malformed, oversized, or fails strict Ed25519
/// signature verification against `key`.
pub fn verify_signed_envelope(
    raw: &[u8],
    key: &VerifyingKey,
    max_payload_bytes: usize,
) -> Result<Vec<u8>> {
    let envelope: SignedEnvelope = serde_json::from_slice(raw).context(
        "Missing or invalid Ed25519 signed envelope (expected JSON object with 'signed' and 'signature' fields)",
    )?;
    ensure!(
        envelope.signed.len() <= max_payload_bytes,
        "Signed payload exceeds size limit ({} > {max_payload_bytes} bytes)",
        envelope.signed.len()
    );
    let signature = parse_hex_signature(&envelope.signature)?;
    key.verify_strict(envelope.signed.as_bytes(), &signature)
        .map_err(|_| anyhow::anyhow!("Ed25519 signature verification failed"))?;
    Ok(envelope.signed.into_bytes())
}

/// Verify a detached Ed25519 signature over `payload`.
///
/// Accepts either a raw 64-byte Ed25519 signature or a 128-character hex-encoded signature.
pub fn verify_detached_signature(
    payload: &[u8],
    sig_bytes: &[u8],
    key: &VerifyingKey,
) -> Result<()> {
    let signature = if sig_bytes.len() == 64 {
        Signature::from_slice(sig_bytes)
            .map_err(|e| anyhow::anyhow!("Invalid raw Ed25519 signature: {e}"))?
    } else if let Ok(text) = std::str::from_utf8(sig_bytes) {
        parse_hex_signature(text)?
    } else {
        bail!(
            "Invalid detached Ed25519 signature length ({} bytes; expected 64 raw bytes or 128 hex chars)",
            sig_bytes.len()
        );
    };
    key.verify_strict(payload, &signature)
        .map_err(|_| anyhow::anyhow!("Detached Ed25519 signature verification failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn verifies_real_production_unaflash_envelope() {
        // Historical production envelope vector (v0.6.2) verifying raw Ed25519 signature bytes.
        let key = release_catalog_verifying_key().unwrap();
        let prod_envelope = br#"{"signature":"4e7770d8edf17f0e8dd78386c5c883fd117c19e00ae1e42f807ae4a41138598015611ca47445cf63b60a166eb39195a1a6fe5e41a5d93660b74f6e508cfa0b0a","signed":"{\"android\":{\"sha256\":\"17e334fb58b7fc2e1aacc1352d53cb7d95f615920d0d6345e521568aef215304\",\"size\":23483188,\"url\":\"https://updates.unahash.com/unaflash/UNA-Flash-0.2.5-Android.apk\",\"version\":\"0.2.5\"},\"linux-x86_64\":{\"sha256\":\"49a22117b42361cd3fa707db70aa97ef39eab9b5f7b477f87c5a8ac0f6c84d33\",\"size\":6367484,\"url\":\"https://updates.unahash.com/unaflash/UNA-Flash-0.6.2-Linux-x86_64.tar.gz\",\"version\":\"0.6.2\"},\"macos-arm64\":{\"sha256\":\"7350a87043bd1856af9d10c1de83265d8d5eb377c89722496fe3157964794903\",\"size\":5377986,\"url\":\"https://updates.unahash.com/unaflash/UNA-Flash-0.6.2-macOS-arm64.zip\",\"version\":\"0.6.2\"},\"macos-x86_64\":{\"sha256\":\"0fda31de911ba15b91a1ab527a8e6426bb0b9df85a529f5b8c0bfa4c18e477f2\",\"size\":5725594,\"url\":\"https://updates.unahash.com/unaflash/UNA-Flash-0.6.2-macOS-x86_64.zip\",\"version\":\"0.6.2\"},\"windows-x64\":{\"sha256\":\"d0ce2664c7e52130d283e37ee6df7ef2ca9680d2ba08a8a588346f281648e413\",\"size\":9225247,\"url\":\"https://updates.unahash.com/unaflash/UNA-Flash-0.6.2-windows-x64.zip\",\"version\":\"0.6.2\"}}\n"}"#;
        let verified = verify_signed_envelope(prod_envelope, &key, 1024 * 1024).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&verified).unwrap();
        assert_eq!(parsed["linux-x86_64"]["version"], "0.6.2");

        // Unsigned plain JSON must fail closed.
        assert!(verify_signed_envelope(&verified, &key, 1024 * 1024).is_err());
    }

    #[test]
    fn detached_signature_accepts_raw_and_hex_and_rejects_tamper() {
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let payload = br#"{"files":{"bin/uramdisk.image.gz":"abc"}}"#;
        let sig = signing_key.sign(payload);
        verify_detached_signature(payload, &sig.to_bytes(), &verifying_key).unwrap();
        let hex_sig = format!("{}\n", hex::encode(sig.to_bytes()));
        verify_detached_signature(payload, hex_sig.as_bytes(), &verifying_key).unwrap();

        let mut tampered = payload.to_vec();
        tampered[0] ^= 0x01;
        assert!(verify_detached_signature(&tampered, &sig.to_bytes(), &verifying_key).is_err());
        assert!(verify_detached_signature(payload, b"short", &verifying_key).is_err());
    }
}
