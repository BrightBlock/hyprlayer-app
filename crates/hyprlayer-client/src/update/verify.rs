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

#[cfg(test)]
pub(super) mod fixture {
    //! A throwaway key made with `tauri signer generate`, and `ASSET` signed by it with
    //! `tauri signer sign`; `OTHER_PUBKEY` is a second key that signed nothing here.

    pub const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDgxNjg3MEEwRTE5MTRFMjYKUldRbVRwSGhvSEJvZ1FpWERNdlpmdlBoeUl3UU0rdW9tUVBkaCt6WE9NVUdCc0YvNU55dHlJRXEK";
    pub const OTHER_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDhBNkU1QzUwRDg5MkM0N0MKUldSOHhKTFlVRnh1aXY0NGlNR0JOWkIxcWJKWU1hMzl1aU1id1dYdDlISnl1UjFBVitRc1JlcW8K";
    pub const ASSET: &[u8] = b"hyprlayer-native update fixture\n";
    pub const SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbVRwSGhvSEJvZ1NsUmdnQXJveFduRTNTVTVJYnI4ZU1ONHlyelVSb1d5S21LZ3doK3ZOUHVybjVsUDJlV0ZGVWtGQ3I0RXArRnkyL0Z5bFpwVTNxWmF1amZPeS9JcGdBPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk2MzI3NDc3CWZpbGU6YXNzZXQuYmluClRQdFE4dHFHeVc2bGN6dmFTWS9aSU1aVjVJSDV5cWJkOXcyMzU2Ymt1WDVKb1dPNTREZkxKbjk5N2xOY1ZFemRhbVZsTHZpMUdQbDVxbmFXd2VXbkNnPT0K";
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    #[test]
    fn a_good_signature_verifies() {
        verify(ASSET, SIGNATURE, PUBKEY).unwrap();
    }

    #[test]
    fn a_flipped_byte_fails() {
        let mut tampered = ASSET.to_vec();
        tampered[3] ^= 1;
        assert!(matches!(
            verify(&tampered, SIGNATURE, PUBKEY),
            Err(UpdateError::Signature(_))
        ));
    }

    #[test]
    fn another_key_fails() {
        assert!(matches!(
            verify(ASSET, SIGNATURE, OTHER_PUBKEY),
            Err(UpdateError::Signature(_))
        ));
    }

    #[test]
    fn a_stripped_signature_fails() {
        let text = decode_text(SIGNATURE).unwrap();
        let first_two: Vec<&str> = text.lines().take(2).collect();
        let stripped = base64::engine::general_purpose::STANDARD.encode(first_two.join("\n"));
        assert!(matches!(
            verify(ASSET, &stripped, PUBKEY),
            Err(UpdateError::Signature(_))
        ));
        assert!(matches!(
            verify(ASSET, "", PUBKEY),
            Err(UpdateError::Signature(_))
        ));
    }

    #[test]
    fn the_shipped_key_is_the_tauri_updaters() {
        let conf: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src-tauri/tauri.conf.json"
        )))
        .unwrap();
        assert_eq!(
            conf["plugins"]["updater"]["pubkey"].as_str(),
            Some(crate::update::PUBKEY)
        );
        decode_text(crate::update::PUBKEY)
            .map(|text| PublicKey::decode(&text).unwrap())
            .unwrap();
    }
}
