use keyring::Entry;
use thiserror::Error;

const SERVICE_NAME: &str = "EnterpriseAIAgent";

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("keychain error: {0}")]
    Keyring(#[from] keyring::Error),
}

pub fn set_secret(key: &str, value: &str) -> Result<(), SecretError> {
    let entry = Entry::new(SERVICE_NAME, key)?;
    entry.set_password(value)?;
    Ok(())
}

pub fn get_secret(key: &str) -> Option<String> {
    let entry = match Entry::new(SERVICE_NAME, key) {
        Ok(e) => e,
        Err(err) => {
            tracing::warn!(key = %key, error = %err, "failed to create keyring entry");
            return None;
        }
    };
    match entry.get_password() {
        Ok(val) if !val.trim().is_empty() => Some(val),
        Ok(_) | Err(keyring::Error::NoEntry) => None,
        Err(err) => {
            tracing::warn!(key = %key, error = %err, "keyring lookup failed");
            None
        }
    }
}

pub fn delete_secret(key: &str) -> Result<(), SecretError> {
    let entry = Entry::new(SERVICE_NAME, key)?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(SecretError::Keyring(e)),
    }
}
