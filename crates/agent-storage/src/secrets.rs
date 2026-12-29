use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

use keyring::Entry;
use thiserror::Error;
use zeroize::Zeroizing;

const SERVICE_NAME: &str = "EnterpriseAIAgent";

static SECRET_CACHE: OnceLock<RwLock<HashMap<String, Zeroizing<String>>>> = OnceLock::new();
static SECRET_GENERATION: AtomicU64 = AtomicU64::new(0);

fn secret_cache() -> &'static RwLock<HashMap<String, Zeroizing<String>>> {
    SECRET_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Monotonic counter bumped whenever `set_secret` or `delete_secret` mutates stored secrets.
pub fn secret_generation() -> u64 {
    SECRET_GENERATION.load(Ordering::Acquire)
}

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("keychain error: {0}")]
    Keyring(#[from] keyring::Error),
}

pub fn set_secret(key: &str, value: &str) -> Result<(), SecretError> {
    let entry = Entry::new(SERVICE_NAME, key)?;
    entry.set_password(value)?;
    if let Ok(mut guard) = secret_cache().write() {
        if value.trim().is_empty() {
            guard.remove(key);
        } else {
            guard.insert(key.to_string(), Zeroizing::new(value.to_string()));
        }
    }
    SECRET_GENERATION.fetch_add(1, Ordering::Release);
    Ok(())
}

pub fn get_secret(key: &str) -> Option<String> {
    if let Ok(guard) = secret_cache().read()
        && let Some(cached) = guard.get(key)
    {
        return Some(cached.as_str().to_string());
    }

    let entry = match Entry::new(SERVICE_NAME, key) {
        Ok(e) => e,
        Err(err) => {
            tracing::warn!(key = %key, error = %err, "failed to create keyring entry");
            return None;
        }
    };
    match entry.get_password() {
        Ok(val) if !val.trim().is_empty() => {
            if let Ok(mut guard) = secret_cache().write() {
                guard.insert(key.to_string(), Zeroizing::new(val.clone()));
            }
            Some(val)
        }
        Ok(_) | Err(keyring::Error::NoEntry) => {
            // Do not negative-cache missing entries so secrets added externally are seen immediately.
            None
        }
        Err(err) => {
            tracing::warn!(key = %key, error = %err, "keyring lookup failed");
            None
        }
    }
}

pub fn delete_secret(key: &str) -> Result<(), SecretError> {
    let entry = Entry::new(SERVICE_NAME, key)?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => {
            if let Ok(mut guard) = secret_cache().write() {
                guard.remove(key);
            }
            SECRET_GENERATION.fetch_add(1, Ordering::Release);
            Ok(())
        }
        Err(e) => Err(SecretError::Keyring(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_cache_serves_cached_hits_and_skips_negative_entries() {
        let test_key = "__eaa_test_cached_secret_key__";
        {
            let mut guard = secret_cache().write().unwrap();
            guard.insert(
                test_key.to_string(),
                Zeroizing::new("sk-cached-123".to_string()),
            );
        }
        assert_eq!(get_secret(test_key).as_deref(), Some("sk-cached-123"));

        {
            let mut guard = secret_cache().write().unwrap();
            guard.remove(test_key);
        }
        // Calling get_secret for a missing entry must not insert a negative cache entry.
        assert_eq!(get_secret("__eaa_test_nonexistent_secret_key__"), None);
        let guard = secret_cache().read().unwrap();
        assert!(!guard.contains_key("__eaa_test_nonexistent_secret_key__"));
        assert!(!guard.contains_key(test_key));
    }
}
