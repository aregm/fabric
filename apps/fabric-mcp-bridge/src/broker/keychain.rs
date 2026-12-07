//! The Keychain store of the agent's key (W06 14.1 B7, B8, 14.4).
//!
//! One generic password in the default keychain per agent id: the service is chosen by the
//! build alone ([`service`]), the account is the agent's id, the value the 32 bytes of the
//! seed. The rules (only "no item" makes a key; an add that finds an item reads once more; an
//! item of another length is a fault and is never replaced) sit above two small operations,
//! [`KeychainOps`], so that they are tested without the Keychain (k05). The real operations
//! are those of `crates/fabric-storage/src/keychain.rs` and exist only on macOS; only a status
//! number leaves them.

use fabric_desktop_contracts::scalar::Id;
use zeroize::Zeroizing;

use super::key::{AgentKey, KeyError};

/// The service of a release build's items.
pub const RELEASE_SERVICE: &str = "ai.paracels.fabric.calendar.bridge";
/// The service of a debug build's items, so that a debug bridge never touches the installed
/// one's keys (W06 5.4).
pub const DEBUG_SERVICE: &str = "ai.paracels.fabric.calendar.bridge.debug";
/// The service of the owner's test k06 (W06 14.1 B14).
pub const TEST_SERVICE: &str = "ai.paracels.fabric.calendar.bridge.test";

/// The service of this build's items: chosen by the build alone (W06 14.1 B7).
#[must_use]
pub const fn service(debug_build: bool) -> &'static str {
    if debug_build {
        DEBUG_SERVICE
    } else {
        RELEASE_SERVICE
    }
}

/// `errSecItemNotFound`: there is no item.
pub const NOT_FOUND: i32 = -25300;
/// `errSecDuplicateItem`: the item exists; nothing was replaced.
pub const DUPLICATE: i32 = -25299;
/// `errSecUserCanceled`: the owner pressed Deny.
pub const USER_CANCELED: i32 = -128;
/// `errSecAuthFailed`: the owner gave a wrong password or refused.
pub const AUTH_FAILED: i32 = -25293;
/// `errSecInteractionNotAllowed`: the Keychain is locked or may not ask now.
pub const INTERACTION_NOT_ALLOWED: i32 = -25308;

/// What a Keychain status means to the bridge (W06 14.1 B8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// There is no item: the one status that leads to a new key.
    NoItem,
    /// An add found an item: the bridge reads once more.
    Exists,
    /// The owner denied the request.
    Refused,
    /// The Keychain cannot ask the owner now.
    CannotAsk,
    /// Any other status.
    Failed,
}

/// The meaning of a status.
#[must_use]
pub const fn classify(status: i32) -> Status {
    match status {
        NOT_FOUND => Status::NoItem,
        DUPLICATE => Status::Exists,
        USER_CANCELED | AUTH_FAILED => Status::Refused,
        INTERACTION_NOT_ALLOWED => Status::CannotAsk,
        _ => Status::Failed,
    }
}

/// The error for a status that is not "no item" and not "exists" where those do not apply.
#[must_use]
pub const fn status_error(status: i32) -> KeyError {
    match classify(status) {
        Status::Refused => KeyError::Refused { status },
        Status::CannotAsk => KeyError::Locked { status },
        Status::NoItem | Status::Exists | Status::Failed => KeyError::Failed { status },
    }
}

/// The two operations on one generic password. An error is the Keychain's status number.
pub trait KeychainOps {
    /// The item's bytes, copied into memory that is wiped.
    fn find(&self, service: &str, account: &str) -> Result<Zeroizing<Vec<u8>>, i32>;
    /// Adds an item; an item that exists is the status [`DUPLICATE`] and nothing is replaced.
    fn add(&self, service: &str, account: &str, value: &[u8]) -> Result<(), i32>;
}

/// The seed of an item's bytes, or [`KeyError::ItemLength`].
fn seed_of(bytes: &[u8]) -> Result<Zeroizing<[u8; 32]>, KeyError> {
    let mut seed = Zeroizing::new([0u8; 32]);
    if bytes.len() != seed.len() {
        return Err(KeyError::ItemLength);
    }
    seed.copy_from_slice(bytes);
    Ok(seed)
}

/// The stored key of `id`, or a new one when there is no item (W06 5.4, 14.1 B8).
///
/// - An item is read; one that is not 32 bytes is a fault, and nothing is added.
/// - No item: a new seed is added. When the add finds an item (another process won the
///   race), the bridge reads once more and uses the stored key.
/// - Every other status is refused, cannot ask, or failed.
pub fn load_or_create<O: KeychainOps + ?Sized>(
    ops: &O,
    service: &str,
    id: &Id,
    new_seed: impl FnOnce() -> Result<Zeroizing<[u8; 32]>, KeyError>,
) -> Result<Box<AgentKey>, KeyError> {
    let account = id.as_str();
    match ops.find(service, account) {
        Ok(bytes) => return Ok(AgentKey::from_seed(&*seed_of(&bytes)?)),
        Err(status) if classify(status) == Status::NoItem => {}
        Err(status) => return Err(status_error(status)),
    }
    let seed = new_seed()?;
    match ops.add(service, account, seed.as_slice()) {
        Ok(()) => Ok(AgentKey::from_seed(&seed)),
        Err(status) if classify(status) == Status::Exists => match ops.find(service, account) {
            Ok(bytes) => Ok(AgentKey::from_seed(&*seed_of(&bytes)?)),
            Err(status) => Err(status_error(status)),
        },
        Err(status) => Err(status_error(status)),
    }
}

/// The real operations, through `security-framework` (copied from
/// `crates/fabric-storage/src/keychain.rs`). The store can be made only from a
/// [`Listening`](super::socket::Listening), which a successful connect gives, and one read
/// uses the store up: every read needs a connect of its own (W06 14.1 B9, B14).
#[cfg(target_os = "macos")]
pub mod system {
    use fabric_desktop_contracts::scalar::Id;
    use security_framework::os::macos::keychain::SecKeychain;
    use security_framework::os::macos::passwords::find_generic_password;
    use zeroize::Zeroizing;

    use super::KeychainOps;
    use crate::broker::key::{AgentKey, KeyError, new_seed};
    use crate::broker::socket::Listening;

    /// The default keychain's generic passwords.
    struct SystemKeychain;

    impl KeychainOps for SystemKeychain {
        fn find(&self, service: &str, account: &str) -> Result<Zeroizing<Vec<u8>>, i32> {
            let keychain = SecKeychain::default().map_err(|e| e.code())?;
            let keychains = std::slice::from_ref(&keychain);
            match find_generic_password(Some(keychains), service, account) {
                // Copied straight into memory that is wiped. The framework's own buffer is
                // freed by SecKeychainItemFreeContent and cannot be wiped without `unsafe`.
                Ok((password, _)) => Ok(Zeroizing::new(password.to_vec())),
                Err(error) => Err(error.code()),
            }
        }

        fn add(&self, service: &str, account: &str, value: &[u8]) -> Result<(), i32> {
            let keychain = SecKeychain::default().map_err(|e| e.code())?;
            keychain
                .add_generic_password(service, account, value)
                .map_err(|e| e.code())
        }
    }

    /// The Keychain store of one service, good for one read.
    pub struct KeychainStore {
        service: &'static str,
    }

    impl KeychainStore {
        /// The store of `service`, made only after something listened at the socket.
        #[must_use]
        pub fn new(listening: Listening, service: &'static str) -> KeychainStore {
            let _used = listening;
            KeychainStore { service }
        }

        /// The key of `id`: the stored one, or a new one when there is no item. The read uses
        /// the store up.
        pub fn load_or_create(self, id: &Id) -> Result<Box<AgentKey>, KeyError> {
            super::load_or_create(&SystemKeychain, self.service, id, new_seed)
        }

        /// Adds an item of `id` holding `seed`, for the owner's test k06 only.
        #[cfg(test)]
        pub(crate) fn add(self, id: &Id, seed: &[u8; 32]) -> Result<(), KeyError> {
            SystemKeychain
                .add(self.service, id.as_str(), seed)
                .map_err(super::status_error)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    /// A keychain in memory that records its calls; a status can be scripted for each call.
    #[derive(Default)]
    struct Fake {
        items: RefCell<BTreeMap<(String, String), Vec<u8>>>,
        calls: RefCell<Vec<String>>,
        /// Statuses the next finds answer with, in order, before the items are looked at.
        find_status: RefCell<Vec<i32>>,
        /// Statuses the next adds answer with, in order.
        add_status: RefCell<Vec<i32>>,
        /// An item that appears when an add is called, as if another process won the race.
        racer: RefCell<Option<Vec<u8>>>,
    }

    impl KeychainOps for Fake {
        fn find(&self, service: &str, account: &str) -> Result<Zeroizing<Vec<u8>>, i32> {
            self.calls
                .borrow_mut()
                .push(format!("find {service} {account}"));
            if !self.find_status.borrow().is_empty() {
                return Err(self.find_status.borrow_mut().remove(0));
            }
            self.items
                .borrow()
                .get(&(service.to_owned(), account.to_owned()))
                .map(|v| Zeroizing::new(v.clone()))
                .ok_or(NOT_FOUND)
        }

        fn add(&self, service: &str, account: &str, value: &[u8]) -> Result<(), i32> {
            self.calls
                .borrow_mut()
                .push(format!("add {service} {account}"));
            let key = (service.to_owned(), account.to_owned());
            if let Some(theirs) = self.racer.borrow_mut().take() {
                self.items.borrow_mut().insert(key.clone(), theirs);
            }
            if !self.add_status.borrow().is_empty() {
                return Err(self.add_status.borrow_mut().remove(0));
            }
            if self.items.borrow().contains_key(&key) {
                return Err(DUPLICATE);
            }
            self.items.borrow_mut().insert(key, value.to_vec());
            Ok(())
        }
    }

    fn seed(byte: u8) -> impl FnOnce() -> Result<Zeroizing<[u8; 32]>, KeyError> {
        move || Ok(Zeroizing::new([byte; 32]))
    }

    // k05: the mapping of a status to "no item", "exists", refused, cannot ask or failed; with
    // a store of two operations that a test supplies: no item makes a key; an item is read; an
    // add that finds an item reads once more and uses the stored key; an item of another
    // length is a fault and nothing is added. It opens nothing.
    #[test]
    fn k05_keychain_rules() {
        assert_eq!(classify(-25300), Status::NoItem);
        assert_eq!(classify(-25299), Status::Exists);
        assert_eq!(classify(-128), Status::Refused);
        assert_eq!(classify(-25293), Status::Refused);
        assert_eq!(classify(-25308), Status::CannotAsk);
        for other in [-4, -26275, -25291, 0, 1] {
            assert_eq!(classify(other), Status::Failed, "{other}");
        }
        assert_eq!(status_error(-128), KeyError::Refused { status: -128 });
        assert_eq!(status_error(-25293), KeyError::Refused { status: -25293 });
        assert_eq!(status_error(-25308), KeyError::Locked { status: -25308 });
        assert_eq!(status_error(-4), KeyError::Failed { status: -4 });

        let id = Id::new("agent-k05").unwrap();
        let svc = DEBUG_SERVICE;

        // No item makes a key: a find, then an add of the new seed.
        let fake = Fake::default();
        let made = load_or_create(&fake, svc, &id, seed(1)).unwrap();
        assert_eq!(
            made.public_key(),
            AgentKey::from_seed(&[1; 32]).public_key()
        );
        assert_eq!(
            *fake.calls.borrow(),
            vec![
                format!("find {svc} agent-k05"),
                format!("add {svc} agent-k05")
            ]
        );
        // An item is read; nothing is added and no seed is made.
        fake.calls.borrow_mut().clear();
        let read = load_or_create(&fake, svc, &id, || -> Result<_, KeyError> {
            panic!("no seed is made when an item exists")
        })
        .unwrap();
        assert_eq!(read.public_key(), made.public_key());
        assert_eq!(*fake.calls.borrow(), vec![format!("find {svc} agent-k05")]);

        // An add that finds an item reads once more and uses the stored key.
        let fake = Fake::default();
        *fake.racer.borrow_mut() = Some(vec![9; 32]);
        let raced = load_or_create(&fake, svc, &id, seed(2)).unwrap();
        assert_eq!(
            raced.public_key(),
            AgentKey::from_seed(&[9; 32]).public_key()
        );
        assert_eq!(fake.calls.borrow().len(), 3);
        assert_eq!(fake.items.borrow().values().next().unwrap(), &vec![9u8; 32]);
        // ... and the read after it can fail too.
        let fake = Fake::default();
        *fake.add_status.borrow_mut() = vec![DUPLICATE];
        *fake.find_status.borrow_mut() = vec![NOT_FOUND, -128];
        assert_eq!(
            load_or_create(&fake, svc, &id, seed(2)).unwrap_err(),
            KeyError::Refused { status: -128 }
        );

        // An item of another length is a fault, and nothing is added.
        for length in [0, 31, 33, 64] {
            let fake = Fake::default();
            fake.items
                .borrow_mut()
                .insert((svc.to_owned(), id.as_str().to_owned()), vec![5; length]);
            assert_eq!(
                load_or_create(&fake, svc, &id, seed(3)).unwrap_err(),
                KeyError::ItemLength
            );
            assert_eq!(fake.calls.borrow().len(), 1, "{length}");
            assert_eq!(fake.items.borrow().values().next().unwrap().len(), length);
        }
        // An add that finds an item of another length is a fault too.
        let fake = Fake::default();
        *fake.racer.borrow_mut() = Some(vec![9; 16]);
        assert_eq!(
            load_or_create(&fake, svc, &id, seed(2)).unwrap_err(),
            KeyError::ItemLength
        );

        // Refused, cannot ask and failed, at the read and at the add; none makes a key.
        for (status, error) in [
            (-128, KeyError::Refused { status: -128 }),
            (-25308, KeyError::Locked { status: -25308 }),
            (-4, KeyError::Failed { status: -4 }),
        ] {
            let fake = Fake::default();
            *fake.find_status.borrow_mut() = vec![status];
            assert_eq!(load_or_create(&fake, svc, &id, seed(4)).unwrap_err(), error);
            assert_eq!(fake.calls.borrow().len(), 1);
            let fake = Fake::default();
            *fake.add_status.borrow_mut() = vec![status];
            assert_eq!(load_or_create(&fake, svc, &id, seed(4)).unwrap_err(), error);
            assert!(fake.items.borrow().is_empty());
        }
        // A random source that fails adds nothing.
        let fake = Fake::default();
        assert_eq!(
            load_or_create(&fake, svc, &id, || Err(KeyError::Random)).unwrap_err(),
            KeyError::Random
        );
        assert_eq!(fake.calls.borrow().len(), 1);
    }

    // k07: the service's name for a release and for a debug build (the build is a
    // parameter).
    #[test]
    fn k07_service() {
        assert_eq!(service(false), "ai.paracels.fabric.calendar.bridge");
        assert_eq!(service(true), "ai.paracels.fabric.calendar.bridge.debug");
        assert_eq!(TEST_SERVICE, "ai.paracels.fabric.calendar.bridge.test");
        assert_ne!(service(true), TEST_SERVICE);
        assert_ne!(service(false), TEST_SERVICE);
    }

    // k06: makes or reads one item of the service ai.paracels.fabric.calendar.bridge.test
    // under a fixed id, reads it again and gets the same key, and is refused when it adds
    // again. Opens the macOS Keychain: the owner runs it. It leaves its item, as the store's
    // own test does.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "opens the macOS Keychain (W06 14.1 B14): the owner runs it by hand"]
    fn k06_keychain() {
        use crate::broker::socket::tests_support::listening_in_scratch;
        let id = Id::new("agent-k06-fixed").unwrap();
        // Each read uses up a store, and each store a connect of its own.
        let store = || system::KeychainStore::new(listening_in_scratch("k06"), TEST_SERVICE);
        let first = store().load_or_create(&id).unwrap();
        let again = store().load_or_create(&id).unwrap();
        assert_eq!(first.public_key(), again.public_key());
        assert_eq!(
            store().add(&id, &[0; 32]).unwrap_err(),
            KeyError::Failed { status: DUPLICATE }
        );
        let after = store().load_or_create(&id).unwrap();
        assert_eq!(after.public_key(), first.public_key());
    }
}
