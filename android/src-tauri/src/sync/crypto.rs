//! Optional end-to-end encryption (AES-256-GCM + PBKDF2-HMAC-SHA256) and PKCE/hashing helpers
//! for cross-device sync envelopes. Pure Rust, identical across Windows and Android.
use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub const VAULT_SCHEMA_VERSION: u32 = 1;
pub const ENVELOPE_VERSION: u32 = 1;
pub const KDF_NAME: &str = "pbkdf2-sha256";
pub const PBKDF2_ITERATIONS: u32 = 310_000;
const MIN_PBKDF2_ITERATIONS: u32 = 100_000;
const MAX_PBKDF2_ITERATIONS: u32 = 2_000_000;
const VERIFIER_MAGIC: &[u8] = b"seda-vault-v1";
const VERIFIER_AAD: &str = "vault.json";

type HmacSha256 = Hmac<Sha256>;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VaultManifest {
    pub schema_version: u32,
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iter: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_ct: Option<String>,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Debug)]
struct Envelope {
    v: u32,
    enc: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    salt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ct: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    payload: Option<serde_json::Value>,
}

#[derive(Debug)]
pub enum EnvelopeError {
    PassphraseRequired,
    DecryptFailed,
    /// A plaintext (`enc: false`) envelope was found while the vault is end-to-end encrypted.
    /// Nothing legitimate writes these, so the file is treated as untrusted and ignored.
    Unauthenticated,
    InvalidFormat(String),
}

impl std::fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PassphraseRequired => write!(f, "This synced vault is encrypted and requires your passphrase."),
            Self::DecryptFailed => write!(f, "Could not decrypt synced data — passphrase may not match."),
            Self::Unauthenticated => write!(f, "A synced file was not encrypted although your vault is encrypted; it was ignored."),
            Self::InvalidFormat(s) => write!(f, "Invalid synced file format: {s}"),
        }
    }
}

impl std::error::Error for EnvelopeError {}

pub fn b64url_encode(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

pub fn b64url_decode(s: &str) -> anyhow::Result<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s).map_err(|e| anyhow::anyhow!("base64 decode: {e}"))
}

pub fn random_bytes<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| anyhow::anyhow!("CSPRNG failed: {e}"))?;
    Ok(out)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Generate OAuth2 CSRF `state`, PKCE `code_verifier`, and `S256` `code_challenge`.
pub fn pkce_pair() -> anyhow::Result<(String, String, String)> {
    let state = b64url_encode(&random_bytes::<16>()?);
    let verifier = b64url_encode(&random_bytes::<32>()?);
    let challenge = b64url_encode(&Sha256::digest(verifier.as_bytes()));
    Ok((state, verifier, challenge))
}

/// Constant-time byte slice equality for CSRF state / token checks.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// RFC 2898 PBKDF2-HMAC-SHA256 deriving a 32-byte AES-256 key.
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> Zeroizing<[u8; 32]> {
    let mut u = [0u8; 32];
    let mut t = Zeroizing::new([0u8; 32]);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(password).expect("HMAC accepts any key length");
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    u.copy_from_slice(&mac.finalize().into_bytes());
    t.copy_from_slice(&u);
    for _ in 1..iterations {
        let mut step = <HmacSha256 as Mac>::new_from_slice(password).expect("HMAC accepts any key length");
        step.update(&u);
        u.copy_from_slice(&step.finalize().into_bytes());
        for (dst, &src) in t.iter_mut().zip(u.iter()) {
            *dst ^= src;
        }
    }
    t
}

pub fn plain_vault(updated_at: i64) -> VaultManifest {
    VaultManifest {
        schema_version: VAULT_SCHEMA_VERSION,
        encrypted: false,
        kdf: None,
        iter: None,
        salt: None,
        verifier_nonce: None,
        verifier_ct: None,
        updated_at,
    }
}

/// Derive a fresh vault key + manifest verifier from a user passphrase.
pub fn create_encrypted_vault(passphrase: &str, updated_at: i64) -> anyhow::Result<(VaultManifest, Zeroizing<[u8; 32]>)> {
    if passphrase.chars().count() < 6 {
        anyhow::bail!("Passphrase must be at least 6 characters.");
    }
    let salt = random_bytes::<16>()?;
    let key = pbkdf2_hmac_sha256(passphrase.as_bytes(), &salt, PBKDF2_ITERATIONS);
    let nonce_bytes = random_bytes::<12>()?;
    let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|_| anyhow::anyhow!("cipher init failed"))?;
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), Payload { msg: VERIFIER_MAGIC, aad: VERIFIER_AAD.as_bytes() })
        .map_err(|_| anyhow::anyhow!("verifier encrypt failed"))?;
    let manifest = VaultManifest {
        schema_version: VAULT_SCHEMA_VERSION,
        encrypted: true,
        kdf: Some(KDF_NAME.into()),
        iter: Some(PBKDF2_ITERATIONS),
        salt: Some(b64url_encode(&salt)),
        verifier_nonce: Some(b64url_encode(&nonce_bytes)),
        verifier_ct: Some(b64url_encode(&ct)),
        updated_at,
    };
    Ok((manifest, key))
}

/// Verify `passphrase` against a remote encrypted `VaultManifest` and return the derived key.
pub fn unlock_vault(manifest: &VaultManifest, passphrase: &str) -> anyhow::Result<Zeroizing<[u8; 32]>> {
    if !manifest.encrypted {
        anyhow::bail!("Vault is not encrypted.");
    }
    if manifest.kdf.as_deref() != Some(KDF_NAME) {
        anyhow::bail!("Unsupported vault encryption algorithm.");
    }
    let iter = manifest.iter.unwrap_or(0);
    if !(MIN_PBKDF2_ITERATIONS..=MAX_PBKDF2_ITERATIONS).contains(&iter) {
        anyhow::bail!("Unsupported PBKDF2 iteration count.");
    }
    let salt_str = manifest.salt.as_deref().ok_or_else(|| anyhow::anyhow!("Missing vault salt"))?;
    let salt = b64url_decode(salt_str)?;
    let key = pbkdf2_hmac_sha256(passphrase.as_bytes(), &salt, iter);
    if !verify_cached_key(manifest, &key) {
        anyhow::bail!("Incorrect sync passphrase.");
    }
    Ok(key)
}

/// Check whether a locally cached 32-byte key unlocks `manifest`'s verifier token.
pub fn verify_cached_key(manifest: &VaultManifest, key: &[u8; 32]) -> bool {
    if !manifest.encrypted {
        return true;
    }
    let (Some(n_b64), Some(ct_b64)) = (manifest.verifier_nonce.as_deref(), manifest.verifier_ct.as_deref()) else {
        return false;
    };
    let (Ok(nonce), Ok(ct)) = (b64url_decode(n_b64), b64url_decode(ct_b64)) else {
        return false;
    };
    if nonce.len() != 12 {
        return false;
    }
    let Ok(cipher) = Aes256Gcm::new_from_slice(key) else {
        return false;
    };
    cipher
        .decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: VERIFIER_AAD.as_bytes() })
        .is_ok_and(|pt| ct_eq(&pt, VERIFIER_MAGIC))
}

/// Wrap `payload` into a versioned JSON envelope, encrypting with AES-256-GCM (AAD = `logical_path`)
/// when `key` is `Some`.
pub fn seal_envelope<T: Serialize>(
    logical_path: &str,
    payload: &T,
    key: Option<&[u8; 32]>,
    salt: Option<&str>,
) -> anyhow::Result<Vec<u8>> {
    let env = if let Some(k) = key {
        let plain = Zeroizing::new(serde_json::to_vec(payload)?);
        let nonce_bytes = random_bytes::<12>()?;
        let cipher = Aes256Gcm::new_from_slice(k).map_err(|_| anyhow::anyhow!("cipher init failed"))?;
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), Payload { msg: &plain, aad: logical_path.as_bytes() })
            .map_err(|_| anyhow::anyhow!("envelope encrypt failed"))?;
        Envelope {
            v: ENVELOPE_VERSION,
            enc: true,
            salt: salt.map(str::to_string),
            nonce: Some(b64url_encode(&nonce_bytes)),
            ct: Some(b64url_encode(&ct)),
            payload: None,
        }
    } else {
        Envelope {
            v: ENVELOPE_VERSION,
            enc: false,
            salt: None,
            nonce: None,
            ct: None,
            payload: Some(serde_json::to_value(payload)?),
        }
    };
    Ok(serde_json::to_vec(&env)?)
}

/// Unwrap and (when encrypted) authenticate & decrypt an envelope bound to `logical_path`.
pub fn open_envelope<T: DeserializeOwned>(
    logical_path: &str,
    bytes: &[u8],
    key: Option<&[u8; 32]>,
) -> Result<T, EnvelopeError> {
    let env: Envelope = serde_json::from_slice(bytes).map_err(|e| EnvelopeError::InvalidFormat(e.to_string()))?;
    if env.v != ENVELOPE_VERSION {
        return Err(EnvelopeError::InvalidFormat(format!("unsupported envelope v{}", env.v)));
    }
    if env.enc {
        let k = key.ok_or(EnvelopeError::PassphraseRequired)?;
        let n_b64 = env.nonce.as_deref().ok_or_else(|| EnvelopeError::InvalidFormat("missing nonce".into()))?;
        let ct_b64 = env.ct.as_deref().ok_or_else(|| EnvelopeError::InvalidFormat("missing ciphertext".into()))?;
        let nonce = b64url_decode(n_b64).map_err(|e| EnvelopeError::InvalidFormat(e.to_string()))?;
        let ct = b64url_decode(ct_b64).map_err(|e| EnvelopeError::InvalidFormat(e.to_string()))?;
        if nonce.len() != 12 {
            return Err(EnvelopeError::InvalidFormat("bad nonce length".into()));
        }
        let cipher = Aes256Gcm::new_from_slice(k).map_err(|_| EnvelopeError::DecryptFailed)?;
        let pt = Zeroizing::new(
            cipher
                .decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: logical_path.as_bytes() })
                .map_err(|_| EnvelopeError::DecryptFailed)?,
        );
        serde_json::from_slice(&pt).map_err(|e| EnvelopeError::InvalidFormat(e.to_string()))
    } else {
        // With an active vault key only authenticated ciphertext is trusted: a plaintext envelope
        // could have been written by anyone with access to the OneDrive folder.
        if key.is_some() {
            return Err(EnvelopeError::Unauthenticated);
        }
        let val = env.payload.ok_or_else(|| EnvelopeError::InvalidFormat("missing payload".into()))?;
        serde_json::from_value(val).map_err(|e| EnvelopeError::InvalidFormat(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_hmac_sha256_matches_rfc_test_vectors() {
        // Known PBKDF2-HMAC-SHA256 vector: password="password", salt="salt", c=1, dkLen=32
        let dk1 = pbkdf2_hmac_sha256(b"password", b"salt", 1);
        let hex1: String = dk1.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex1, "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b");

        // c=2 vector
        let dk2 = pbkdf2_hmac_sha256(b"password", b"salt", 2);
        let hex2: String = dk2.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex2, "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43");

        // c=4096 vector
        let dk4096 = pbkdf2_hmac_sha256(b"password", b"salt", 4096);
        let hex4096: String = dk4096.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex4096, "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a");
    }

    #[test]
    fn vault_unlock_and_aad_bound_envelope_roundtrip() {
        let (manifest, key) = create_encrypted_vault("correct-horse-battery", 1_700_000_000_000).unwrap();
        assert!(manifest.encrypted);
        assert!(verify_cached_key(&manifest, &key));

        let unlocked = unlock_vault(&manifest, "correct-horse-battery").unwrap();
        assert_eq!(*unlocked, *key);
        assert!(unlock_vault(&manifest, "wrong-passphrase").is_err());

        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Sample { title: String, count: i32 }
        let sample = Sample { title: "Q4 Review".into(), count: 42 };

        // Encrypted envelope round-trip
        let sealed = seal_envelope("meetings/abc.json", &sample, Some(&key), manifest.salt.as_deref()).unwrap();
        let text = String::from_utf8(sealed.clone()).unwrap();
        assert!(!text.contains("Q4 Review"), "plaintext leaked into encrypted envelope: {text}");
        let opened: Sample = open_envelope("meetings/abc.json", &sealed, Some(&key)).unwrap();
        assert_eq!(opened, sample);

        // File-swap attack (wrong logical path / AAD) must fail authentication
        assert!(matches!(open_envelope::<Sample>("meetings/other.json", &sealed, Some(&key)), Err(EnvelopeError::DecryptFailed)));
        // Missing key reports PassphraseRequired
        assert!(matches!(open_envelope::<Sample>("meetings/abc.json", &sealed, None), Err(EnvelopeError::PassphraseRequired)));

        // Plaintext envelope round-trip
        let plain = seal_envelope("meetings/abc.json", &sample, None, None).unwrap();
        let opened_plain: Sample = open_envelope("meetings/abc.json", &plain, None).unwrap();
        assert_eq!(opened_plain, sample);

        // A plaintext envelope planted in an encrypted vault must be refused, not trusted.
        assert!(matches!(
            open_envelope::<Sample>("meetings/abc.json", &plain, Some(&key)),
            Err(EnvelopeError::Unauthenticated)
        ));
    }

    #[test]
    fn pkce_s256_challenge_matches_verifier() {
        let (state, verifier, challenge) = pkce_pair().unwrap();
        assert!(state.len() >= 20 && verifier.len() >= 40);
        let expected = b64url_encode(&Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
    }
}
