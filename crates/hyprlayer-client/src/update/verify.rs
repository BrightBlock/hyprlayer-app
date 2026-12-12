//! The minisign check Tauri's updater makes: the key and the signature are each base64 of the
//! text minisign writes, so `tauri signer sign` output verifies as published.

use base64::Engine as _;
use minisign_verify::{PublicKey, Signature};

use super::UpdateError;

pub fn verify(data: &[u8], signature: &str, pubkey: &str) -> Result<(), UpdateError> {
    let bad = |what: &str, e: String| UpdateError::Signature(format!("{what}: {e}"));
    let key = decode_text(pubkey)
        .and_then(|text| PublicKey::decode(&text).map_err(|e| e.to_string()))
        .map_err(|e| bad("the public key", e))?;
    let signature = decode_text(signature)
        .and_then(|text| Signature::decode(&text).map_err(|e| e.to_string()))
        .map_err(|e| bad("the signature", e))?;
    key.verify(data, &signature, true)
        .map_err(|e| bad("the download", e.to_string()))
}

fn decode_text(b64: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}
