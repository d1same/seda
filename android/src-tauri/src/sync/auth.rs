//! Android Keystore-wrapped credential storage (`sync_auth.bin`) and OAuth2 PKCE deep-link flow
//! (`seda://auth/onedrive`). Pending PKCE state is persisted in SQLite `kv` with a 10-minute TTL
//! so Android Activity eviction while signing in inside the browser never breaks login.
use super::crypto::{b64url_decode, b64url_encode, ct_eq, pkce_pair, random_bytes};
use super::transport::{build_authorize_url, exchange_code, fetch_profile};
use crate::store::{Store, now_utc_ms};
use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use zeroize::Zeroizing;

pub const ANDROID_REDIRECT_URI: &str = "seda://auth/onedrive";
const AUTH_AAD: &[u8] = b"seda-android-sync-auth-v1";
const PKCE_KV_KEY: &str = "sync_pkce_pending";
const PKCE_TTL_MS: i64 = 10 * 60 * 1000;

/// 32-byte local device wrapping key unwrapped once in Kotlin via `AndroidKeyStore` AES-256-GCM
/// and passed into `init_android` (held only in memory, zeroized on drop/replace).
static DEVICE_WRAP_KEY: RwLock<Option<Zeroizing<[u8; 32]>>> = RwLock::new(None);

pub fn set_device_wrap_key(key_b64: &str) {
    let trimmed = key_b64.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(bytes) = b64url_decode(trimmed) {
        if bytes.len() == 32 {
            let mut k = Zeroizing::new([0u8; 32]);
            k.copy_from_slice(&bytes);
            *DEVICE_WRAP_KEY.write() = Some(k);
        }
    }
}

/// Return the AndroidKeyStore-unwrapped 32-byte key. Fails closed in production if AndroidKeyStore
/// was unavailable (never falls back to a deterministic path-derived key).
fn active_wrap_key() -> anyhow::Result<Zeroizing<[u8; 32]>> {
    if let Some(k) = DEVICE_WRAP_KEY.read().as_ref() {
        return Ok(Zeroizing::new(**k));
    }
    #[cfg(test)]
    {
        static TEST_KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
        let k = *TEST_KEY.get_or_init(|| random_bytes::<32>().unwrap_or([0x42; 32]));
        return Ok(Zeroizing::new(k));
    }
    #[cfg(not(test))]
    anyhow::bail!("Android Keystore encryption key is unavailable; refusing to store OneDrive credentials without hardware-backed protection.")
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct StoredAuth {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: i64,
    pub account_name: String,
    pub account_email: String,
    #[serde(default)]
    pub vault_key_b64: String,
    #[serde(default)]
    pub vault_salt: String,
}

impl StoredAuth {
    pub fn vault_key(&self) -> Option<Zeroizing<[u8; 32]>> {
        if self.vault_key_b64.is_empty() {
            return None;
        }
        let bytes = b64url_decode(&self.vault_key_b64).ok()?;
        if bytes.len() != 32 {
            return None;
        }
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&bytes);
        Some(out)
    }

    pub fn set_vault_key(&mut self, key: Option<&[u8; 32]>, salt: Option<&str>) {
        if let Some(k) = key {
            self.vault_key_b64 = b64url_encode(k);
            self.vault_salt = salt.unwrap_or_default().to_string();
        } else {
            self.vault_key_b64.clear();
            self.vault_salt.clear();
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SealedBlob {
    v: u32,
    nonce: String,
    ct: String,
}

#[derive(Serialize, Deserialize)]
struct PendingPkce {
    state: String,
    verifier: String,
    client_id: String,
    redirect_uri: String,
    expires_at_ms: i64,
}

fn auth_path() -> PathBuf {
    crate::settings::data_dir().join("sync_auth.bin")
}

pub fn load_auth() -> Option<StoredAuth> {
    let raw = std::fs::read(auth_path()).ok()?;
    let blob: SealedBlob = serde_json::from_slice(&raw).ok()?;
    if blob.v != 1 {
        return None;
    }
    let nonce = b64url_decode(&blob.nonce).ok()?;
    let ct = b64url_decode(&blob.ct).ok()?;
    if nonce.len() != 12 {
        return None;
    }
    let key = active_wrap_key().ok()?;
    let cipher = Aes256Gcm::new_from_slice(&*key).ok()?;
    let plain = Zeroizing::new(cipher.decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: AUTH_AAD }).ok()?);
    serde_json::from_slice(&plain).ok()
}

pub fn save_auth(auth: &StoredAuth) -> anyhow::Result<()> {
    let plain = Zeroizing::new(serde_json::to_vec(auth)?);
    let nonce = random_bytes::<12>()?;
    let key = active_wrap_key()?;
    let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|_| anyhow::anyhow!("cipher init failed"))?;
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: &plain, aad: AUTH_AAD })
        .map_err(|_| anyhow::anyhow!("auth seal failed"))?;
    let blob = SealedBlob { v: 1, nonce: b64url_encode(&nonce), ct: b64url_encode(&ct) };
    let bytes = serde_json::to_vec(&blob)?;
    let target = auth_path();
    let tmp = target.with_extension("bin.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        f.write_all(&bytes)?;
        let _ = f.sync_all();
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub fn clear_auth() {
    let _ = std::fs::remove_file(auth_path());
}

/// Begin OAuth2 + PKCE flow for Android: stores pending verifier in SQLite `kv` and returns the
/// Microsoft authorize URL for Kotlin to launch in the system browser.
pub fn start_android_oauth(store: &Store, client_id: &str) -> anyhow::Result<String> {
    let (state, verifier, challenge) = pkce_pair()?;
    let pending = PendingPkce {
        state: state.clone(),
        verifier,
        client_id: client_id.to_string(),
        redirect_uri: ANDROID_REDIRECT_URI.to_string(),
        expires_at_ms: now_utc_ms() + PKCE_TTL_MS,
    };
    store.kv_set(PKCE_KV_KEY, &serde_json::to_string(&pending)?);
    Ok(build_authorize_url(client_id, ANDROID_REDIRECT_URI, &state, &challenge))
}

/// Complete OAuth2 + PKCE flow from `seda://auth/onedrive?code=...&state=...`.
/// Validates expiration and CSRF `state` BEFORE consuming `PKCE_KV_KEY` so a spoofed deep-link
/// intent from another app cannot destroy an in-flight sign-in flow.
pub fn complete_android_oauth(store: &Store, code: &str, state: &str) -> anyhow::Result<StoredAuth> {
    let raw = store
        .kv_get(PKCE_KV_KEY)
        .ok_or_else(|| anyhow::anyhow!("No pending Microsoft sign-in found. Please tap Connect OneDrive again."))?;
    let pending: PendingPkce = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(_) => {
            store.kv_delete(PKCE_KV_KEY);
            anyhow::bail!("Corrupt pending sign-in state.");
        }
    };
    if now_utc_ms() > pending.expires_at_ms {
        store.kv_delete(PKCE_KV_KEY);
        anyhow::bail!("Microsoft sign-in expired. Please try again.");
    }
    if !ct_eq(pending.state.as_bytes(), state.as_bytes()) {
        // Do NOT delete PKCE_KV_KEY on state mismatch: keep the real browser login intact.
        anyhow::bail!("OAuth state mismatch — aborted for safety.");
    }
    store.kv_delete(PKCE_KV_KEY);
    let tokens = exchange_code(&pending.client_id, &pending.redirect_uri, code, &pending.verifier)?;
    let (name, email) = fetch_profile(&tokens.access_token).unwrap_or_else(|_| ("OneDrive user".into(), String::new()));
    let auth = StoredAuth {
        client_id: pending.client_id,
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token.unwrap_or_default(),
        expires_at_ms: now_utc_ms() + tokens.expires_in.max(60) * 1000,
        account_name: name,
        account_email: email,
        vault_key_b64: String::new(),
        vault_salt: String::new(),
    };
    save_auth(&auth)?;
    Ok(auth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn spoofed_oauth_state_mismatch_does_not_delete_pending_pkce() {
        let store = Store::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let _url = start_android_oauth(&store, "test-client-id").unwrap();
        assert!(store.kv_get(PKCE_KV_KEY).is_some());
        let err = complete_android_oauth(&store, "fake-code", "wrong-state").err().unwrap();
        assert!(err.to_string().contains("state mismatch"));
        // Pending PKCE state must remain intact so the legitimate callback still works.
        assert!(store.kv_get(PKCE_KV_KEY).is_some());
    }
}
