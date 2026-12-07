//! The Keychain token store (section 4, PD12, OQ4, W5-20); macOS only.
//!
//! One generic password per account in the default keychain: the service the broker passes,
//! the account [`token_ref`] of the broker's account id, the value the refresh token's bytes.
//! No other attribute is set. The crate does not choose the service by the build: the broker
//! passes [`KeychainTokenStore::SERVICE`], or [`KeychainTokenStore::DEBUG_SERVICE`] for the key
//! source `keychain-debug` (the lead's decision ED14).
//!
//! The three calls are the SecItem functions of `security_framework::passwords`, which keep the
//! status of every call: a read is `generic_password`, a write or a replacement
//! `set_generic_password` (an add, and an update when the item exists), a delete
//! `delete_generic_password`. The status is taken with `.code()`, and only the number leaves
//! this module (section 4):
//!
//! | Status | Read | Write | Delete |
//! |---|---|---|---|
//! | `errSecItemNotFound` (-25300) | `Ok(None)` | `Failed` | `Ok(())` |
//! | `errSecUserCanceled` (-128), `errSecAuthFailed` (-25293) | `Refused` | `Refused` | `Refused` |
//! | `errSecInteractionNotAllowed` (-25308) | `Locked` | `Locked` | `Locked` |
//! | any other | `Failed { status }` | `Failed { status }` | `Failed { status }` |
//!
//! A stored value that is not UTF-8 is `Failed { status: -26275 }` (`errSecDecode`).

use std::fmt;

use fabric_desktop_contracts::scalar::Id;
use security_framework::passwords::{
    PasswordOptions, delete_generic_password, generic_password, set_generic_password,
};
use zeroize::Zeroize;

use crate::secret::Secret;
use crate::tokens::{TokenStore, TokenStoreError, token_ref};

/// `errSecItemNotFound`.
const ITEM_NOT_FOUND: i32 = -25_300;
/// `errSecUserCanceled`: the person cancelled the Keychain's prompt.
const USER_CANCELED: i32 = -128;
/// `errSecAuthFailed`: the person's password was refused.
const AUTH_FAILED: i32 = -25_293;
/// `errSecInteractionNotAllowed`: the keychain is locked and no prompt may be shown.
const INTERACTION_NOT_ALLOWED: i32 = -25_308;
/// `errSecDecode`: the stored value cannot be read as a token.
const DECODE: i32 = -26_275;

/// The refresh tokens in the macOS Keychain (section 4). Clones name the same items.
#[derive(Clone)]
pub struct KeychainTokenStore {
    service: String,
}

impl KeychainTokenStore {
    /// The service of an installed build.
    pub const SERVICE: &'static str = "ai.paracels.fabric.calendar.google";
    /// The service of the key source `keychain-debug` (ED14).
    pub const DEBUG_SERVICE: &'static str = "ai.paracels.fabric.calendar.google.debug";

    /// The store over the items of `service`.
    #[must_use]
    pub fn with_service(service: &str) -> KeychainTokenStore {
        KeychainTokenStore {
            service: service.to_owned(),
        }
    }
}

/// Prints the service, which names no account; never a token or an account id.
impl fmt::Debug for KeychainTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeychainTokenStore")
            .field("service", &self.service)
            .finish()
    }
}

impl TokenStore for KeychainTokenStore {
    fn read(&self, account: &Id) -> Result<Option<Secret>, TokenStoreError> {
        let options = PasswordOptions::new_generic_password(&self.service, &token_ref(account));
        match generic_password(options) {
            Ok(bytes) => token(bytes).map(Some),
            Err(error) => read_status(error.code()),
        }
    }

    fn write(&mut self, account: &Id, refresh_token: &Secret) -> Result<(), TokenStoreError> {
        set_generic_password(
            &self.service,
            &token_ref(account),
            refresh_token.expose().as_bytes(),
        )
        .map_err(|error| store_error(error.code()))
    }

    fn delete(&mut self, account: &Id) -> Result<(), TokenStoreError> {
        match delete_generic_password(&self.service, &token_ref(account)) {
            Ok(()) => Ok(()),
            Err(error) => delete_status(error.code()),
        }
    }
}

/// The store's error for a status that is not a success (section 4).
const fn store_error(status: i32) -> TokenStoreError {
    match status {
        USER_CANCELED | AUTH_FAILED => TokenStoreError::Refused,
        INTERACTION_NOT_ALLOWED => TokenStoreError::Locked,
        status => TokenStoreError::Failed { status },
    }
}

/// A read that failed with `status`: no item is no token.
const fn read_status(status: i32) -> Result<Option<Secret>, TokenStoreError> {
    match status {
        ITEM_NOT_FOUND => Ok(None),
        status => Err(store_error(status)),
    }
}

/// A delete that failed with `status`: deleting what is not there is `Ok`.
const fn delete_status(status: i32) -> Result<(), TokenStoreError> {
    match status {
        ITEM_NOT_FOUND => Ok(()),
        status => Err(store_error(status)),
    }
}

/// The stored bytes as a token; bytes that are not UTF-8 are wiped and refused.
fn token(bytes: Vec<u8>) -> Result<Secret, TokenStoreError> {
    String::from_utf8(bytes).map(Secret::new).map_err(|error| {
        error.into_bytes().zeroize();
        TokenStoreError::Failed { status: DECODE }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_status_maps_as_section_4_says() {
        assert_eq!(store_error(-128), TokenStoreError::Refused);
        assert_eq!(store_error(-25_293), TokenStoreError::Refused);
        assert_eq!(store_error(-25_308), TokenStoreError::Locked);
        for status in [-25_300, -25_299, -34_018, -50, 1] {
            assert_eq!(store_error(status), TokenStoreError::Failed { status });
        }
        assert!(matches!(read_status(-25_300), Ok(None)));
        assert!(matches!(read_status(-128), Err(TokenStoreError::Refused)));
        assert!(matches!(read_status(-25_308), Err(TokenStoreError::Locked)));
        assert!(matches!(
            read_status(-25_299),
            Err(TokenStoreError::Failed { status: -25_299 })
        ));
        assert_eq!(delete_status(-25_300), Ok(()));
        assert_eq!(delete_status(-25_293), Err(TokenStoreError::Refused));
        assert_eq!(delete_status(-25_308), Err(TokenStoreError::Locked));
        assert_eq!(
            delete_status(-61),
            Err(TokenStoreError::Failed { status: -61 })
        );
    }

    #[test]
    fn a_stored_value_that_is_not_utf8_is_a_decode_failure() {
        assert_eq!(
            token(b"1//refresh".to_vec()).expect("a token").expose(),
            "1//refresh"
        );
        assert!(matches!(
            token(vec![0xff, 0xfe]),
            Err(TokenStoreError::Failed { status: -26_275 })
        ));
    }

    #[test]
    fn the_services_are_fixed_and_debug_prints_no_account() {
        assert_eq!(
            KeychainTokenStore::SERVICE,
            "ai.paracels.fabric.calendar.google"
        );
        assert_eq!(
            KeychainTokenStore::DEBUG_SERVICE,
            "ai.paracels.fabric.calendar.google.debug"
        );
        let store = KeychainTokenStore::with_service(KeychainTokenStore::DEBUG_SERVICE);
        assert_eq!(
            format!("{store:?}"),
            "KeychainTokenStore { service: \"ai.paracels.fabric.calendar.google.debug\" }"
        );
    }

    /// Deletes the test item when dropped, so that a failed assertion leaves nothing in the
    /// Keychain.
    struct DeleteOnDrop {
        store: KeychainTokenStore,
        account: Id,
    }

    impl Drop for DeleteOnDrop {
        fn drop(&mut self) {
            let _ = self.store.delete(&self.account);
        }
    }

    /// The one test that opens the Keychain: write, read, replace, delete, delete again, under
    /// a service of its own. The test item is deleted also when an assertion fails.
    #[test]
    #[ignore = "opens the macOS Keychain; the owner runs it"]
    fn a_token_round_trips_through_the_keychain() {
        let mut store = KeychainTokenStore::with_service("ai.paracels.fabric.calendar.google.test");
        let account = Id::new(format!("account-{:032x}", 1)).expect("an id");
        let _cleanup = DeleteOnDrop {
            store: store.clone(),
            account: account.clone(),
        };
        store.delete(&account).expect("a clean start");
        assert!(store.read(&account).expect("read").is_none());
        store
            .write(&account, &Secret::from("1//first"))
            .expect("write");
        assert_eq!(
            store
                .read(&account)
                .expect("read")
                .expect("stored")
                .expose(),
            "1//first"
        );
        store
            .write(&account, &Secret::from("1//second"))
            .expect("replace");
        assert_eq!(
            store
                .read(&account)
                .expect("read")
                .expect("stored")
                .expose(),
            "1//second"
        );
        store.delete(&account).expect("delete");
        assert!(store.read(&account).expect("read").is_none());
        store
            .delete(&account)
            .expect("deleting what is not there is Ok");
    }
}
