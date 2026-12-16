//! API key storage. On macOS the key lives in the login Keychain as a generic
//! password. Other platforms are not implemented yet; adding one means
//! implementing `CredentialStore` (e.g. Secret Service on Linux, Credential
//! Manager on Windows) and returning it from `system_store`.

use crate::error::Result;
use crate::secret::Secret;

/// Keychain service name (visible in Keychain Access.app).
pub const SERVICE: &str = "claude-litellm";
/// Keychain account name.
pub const ACCOUNT: &str = "litellm-api-key";

pub trait CredentialStore {
    /// `Ok(None)` when no key is stored.
    fn get(&self) -> Result<Option<Secret>>;
    /// Create or replace the stored key.
    fn set(&self, key: &Secret) -> Result<()>;
}

pub fn backend_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS Keychain"
    } else {
        "system credential store"
    }
}

pub fn system_store() -> Box<dyn CredentialStore> {
    #[cfg(target_os = "macos")]
    {
        Box::new(keychain::Keychain)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(Unsupported)
    }
}

/// Trims surrounding whitespace and rejects empty or multi-line keys.
pub fn validate_key(raw: &str) -> Result<Secret> {
    let key = raw.trim();
    if key.is_empty() {
        return Err(crate::error::Error::msg("the API key is empty"));
    }
    if key.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(crate::error::Error::msg(
            "the API key contains whitespace or control characters",
        ));
    }
    Ok(Secret::new(key))
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::{ACCOUNT, CredentialStore, SERVICE};
    use crate::error::{Error, Result};
    use crate::secret::Secret;
    use security_framework::passwords;

    /// `errSecItemNotFound`
    const ITEM_NOT_FOUND: i32 = -25300;

    pub struct Keychain;

    // OSStatus messages describe the failure (e.g. "User interaction is not
    // allowed") and never contain the item's data.
    fn describe(e: security_framework::base::Error) -> String {
        format!("{e} (OSStatus {})", e.code())
    }

    impl CredentialStore for Keychain {
        fn get(&self) -> Result<Option<Secret>> {
            match passwords::get_generic_password(SERVICE, ACCOUNT) {
                Ok(bytes) => {
                    let value = String::from_utf8(bytes)
                        .map_err(|_| Error::msg("the stored Keychain item is not valid UTF-8"))?;
                    Ok(Some(Secret::new(value)))
                }
                Err(e) if e.code() == ITEM_NOT_FOUND => Ok(None),
                Err(e) => Err(Error::msg(format!(
                    "cannot read the API key from the macOS Keychain: {}",
                    describe(e)
                ))),
            }
        }

        fn set(&self, key: &Secret) -> Result<()> {
            passwords::set_generic_password(SERVICE, ACCOUNT, key.expose().as_bytes()).map_err(
                |e| {
                    Error::msg(format!(
                        "cannot store the API key in the macOS Keychain: {}",
                        describe(e)
                    ))
                },
            )
        }
    }
}

#[cfg(not(target_os = "macos"))]
struct Unsupported;

#[cfg(not(target_os = "macos"))]
impl CredentialStore for Unsupported {
    fn get(&self) -> Result<Option<Secret>> {
        Err(crate::error::Error::msg(
            "credential storage is only implemented for macOS so far",
        ))
    }
    fn set(&self, _key: &Secret) -> Result<()> {
        self.get().map(|_| ())
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemoryStore(pub std::cell::RefCell<Option<Secret>>);

impl MemoryStore {
    pub fn with_key(key: &str) -> Self {
        MemoryStore(std::cell::RefCell::new(Some(Secret::new(key))))
    }
}

impl CredentialStore for MemoryStore {
    fn get(&self) -> Result<Option<Secret>> {
        Ok(self.0.borrow().clone())
    }
    fn set(&self, key: &Secret) -> Result<()> {
        *self.0.borrow_mut() = Some(key.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_keys() {
        assert_eq!(
            validate_key("  sk-mock-1234\n").unwrap().expose(),
            "sk-mock-1234"
        );
        assert!(validate_key("").is_err());
        assert!(validate_key("   \n").is_err());
        assert!(validate_key("sk-mock 1234").is_err());
        assert!(validate_key("sk-mock\u{7}").is_err());
    }

    #[test]
    fn validation_errors_do_not_echo_the_key() {
        let err = validate_key("sk-mock secret").unwrap_err().to_string();
        assert!(!err.contains("secret") && !err.contains("sk-mock"));
    }

    #[test]
    fn memory_store_round_trip() {
        let store = MemoryStore::default();
        assert!(store.get().unwrap().is_none());
        store.set(&Secret::new("sk-mock-a")).unwrap();
        store.set(&Secret::new("sk-mock-b")).unwrap();
        assert_eq!(store.get().unwrap().unwrap().expose(), "sk-mock-b");
    }
}
