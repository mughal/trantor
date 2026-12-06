//! Where the API key lives.
//!
//! On Windows the key is stored in Windows Credential Manager (generic
//! credential `trantor:llm-api-key`), protected by the user's Windows
//! login. It is never written to the index, a settings file or a log.
//! Other platforms are not release targets yet: there the key is kept in
//! memory for the session only, and the UI says so.

/// Storage for one secret.
pub trait KeyStore: Send + Sync + std::fmt::Debug {
    fn get(&self) -> Result<Option<String>, String>;
    fn set(&self, key: &str) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
    /// Survives a restart.
    fn persistent(&self) -> bool;
    /// Where it is kept, for the settings screen.
    fn describe(&self) -> &'static str;
}

/// In-memory store (tests, non-Windows).
#[derive(Debug, Default)]
pub struct MemoryKeyStore(std::sync::Mutex<Option<String>>);

impl KeyStore for MemoryKeyStore {
    fn get(&self) -> Result<Option<String>, String> {
        Ok(self.0.lock().map_err(|e| e.to_string())?.clone())
    }
    fn set(&self, key: &str) -> Result<(), String> {
        *self.0.lock().map_err(|e| e.to_string())? = Some(key.to_owned());
        Ok(())
    }
    fn delete(&self) -> Result<(), String> {
        *self.0.lock().map_err(|e| e.to_string())? = None;
        Ok(())
    }
    fn persistent(&self) -> bool {
        false
    }
    fn describe(&self) -> &'static str {
        "kept in memory until Trantor closes"
    }
}

#[cfg(windows)]
mod windows {
    use super::KeyStore;

    const SERVICE: &str = "trantor";
    const USER: &str = "llm-api-key";

    /// Windows Credential Manager.
    #[derive(Debug, Default)]
    pub struct CredentialManager;

    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, USER).map_err(|e| e.to_string())
    }

    impl KeyStore for CredentialManager {
        fn get(&self) -> Result<Option<String>, String> {
            match entry()?.get_password() {
                Ok(k) => Ok(Some(k)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
        fn set(&self, key: &str) -> Result<(), String> {
            entry()?.set_password(key).map_err(|e| e.to_string())
        }
        fn delete(&self) -> Result<(), String> {
            match entry()?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        }
        fn persistent(&self) -> bool {
            true
        }
        fn describe(&self) -> &'static str {
            "stored in Windows Credential Manager"
        }
    }
}

#[cfg(windows)]
pub use windows::CredentialManager;

/// The platform's key store.
#[must_use]
pub fn system_store() -> Box<dyn KeyStore> {
    #[cfg(windows)]
    {
        Box::new(CredentialManager)
    }
    #[cfg(not(windows))]
    {
        Box::new(MemoryKeyStore::default())
    }
}
