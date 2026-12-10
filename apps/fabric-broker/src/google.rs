//! The Google adapter of a run with Google, built once before the store opens (R8-68): the
//! provider and the account link's two handles over one set of link parts (R8-72), the token
//! store and the browser of the key source (R8-71, point 5 of R8-82). The shell gives
//! each to its worker (`crate::shell::GoogleWorkers`).
//!
//! The key source decides both. With the test key (a debug build) the tokens are held in memory
//! and the browser is [`NoBrowser`], which opens nothing, so a sign-in ends `browser_not_opened`
//! at once and no run with the test key ever starts `/usr/bin/open`; such a run talks only to
//! the fake Google server on the loopback port (CO10, R8-70). With a Keychain key source, which
//! only macOS has, the tokens are in the Keychain under the service of ED14 and the browser is
//! the system's.

use fabric_desktop_contracts::scalar::Id;
#[cfg(target_os = "macos")]
use fabric_google_calendar::KeychainTokenStore;
#[cfg(debug_assertions)]
use fabric_google_calendar::MemoryTokenStore;
#[cfg(target_os = "macos")]
use fabric_google_calendar::SystemBrowser;
#[cfg(debug_assertions)]
use fabric_google_calendar::oauth::{BrowserNotOpened, BrowserOpener};
use fabric_google_calendar::{
    GoogleLink, GoogleProvider, QuitMark, Secret, TokenStore, TokenStoreError,
};

#[cfg(not(debug_assertions))]
use crate::config::GOOGLE_CLIENT_FILE;
#[cfg(any(debug_assertions, target_os = "macos"))]
use crate::config::KeySource;
use crate::config::{Config, ConfigError, GoogleSettings};

/// The token store of the run, by its key source (R8-71). Clones share the tokens.
#[derive(Clone)]
pub enum Tokens {
    /// The tokens in memory, of a run with the test key; they end with the process.
    #[cfg(debug_assertions)]
    Memory(MemoryTokenStore),
    /// The tokens in the Keychain, under the service of the key source (ED14).
    #[cfg(target_os = "macos")]
    Keychain(KeychainTokenStore),
}

/// Each call goes to the store of the variant. A release build off macOS has no key source, so
/// it has no variant either, hence the matches on `*self`.
impl TokenStore for Tokens {
    fn read(&self, account: &Id) -> Result<Option<Secret>, TokenStoreError> {
        match *self {
            #[cfg(debug_assertions)]
            Tokens::Memory(ref store) => store.read(account),
            #[cfg(target_os = "macos")]
            Tokens::Keychain(ref store) => store.read(account),
        }
    }

    fn write(&mut self, account: &Id, refresh_token: &Secret) -> Result<(), TokenStoreError> {
        match *self {
            #[cfg(debug_assertions)]
            Tokens::Memory(ref mut store) => store.write(account, refresh_token),
            #[cfg(target_os = "macos")]
            Tokens::Keychain(ref mut store) => store.write(account, refresh_token),
        }
    }

    fn delete(&mut self, account: &Id) -> Result<(), TokenStoreError> {
        match *self {
            #[cfg(debug_assertions)]
            Tokens::Memory(ref mut store) => store.delete(account),
            #[cfg(target_os = "macos")]
            Tokens::Keychain(ref mut store) => store.delete(account),
        }
    }
}

/// The browser of a run with the test key: it opens nothing and answers that it did not open,
/// so a sign-in ends `browser_not_opened` at once (point 5 of R8-82).
#[cfg(debug_assertions)]
pub struct NoBrowser;

#[cfg(debug_assertions)]
impl BrowserOpener for NoBrowser {
    fn open(&mut self, _address: &Secret) -> Result<(), BrowserNotOpened> {
        Err(BrowserNotOpened)
    }
}

/// The built adapter: the provider and the account link's two handles over one set of link
/// parts, and the link's quit mark, taken before either handle moves to its thread (R8-72).
pub struct Google {
    /// The provider, over the same token store and access cache as the link.
    pub(crate) provider: GoogleProvider,
    /// The sign-in handle, with the browser.
    pub(crate) sign_in: GoogleLink<Tokens>,
    /// The unlink handle.
    pub(crate) unlink: GoogleLink<Tokens>,
    /// The mark the quit sets: every sign-in after it answers `Cancelled(Superseded)` without
    /// starting (D.8.1).
    pub(crate) quit: QuitMark,
}

/// The adapter of `config`, `None` when it names no Google (R8-68). Every refusal of the
/// configuration came before. Each key source builds the adapter to its end through
/// [`assemble::built`], with its own token store and browser (R8-71, point 5 of R8-82): the
/// Keychain store under the service `token_service` names and the system browser with a
/// Keychain key source; the memory store and [`NoBrowser`] with the test key. It sends nothing.
///
/// # Errors
///
/// A [`ConfigError`] naming the variable: the client file cannot be read or is malformed, the
/// loopback port does not fit the key source, or the transport cannot be built. It prints no
/// value and nothing of the file.
pub fn build(config: &Config) -> Result<Option<Google>, ConfigError> {
    let Some(settings) = &config.google else {
        return Ok(None);
    };
    #[cfg(target_os = "macos")]
    if let Some(service) = token_service(config.key_source) {
        return assemble::built(
            settings,
            config.key_source,
            || Tokens::Keychain(KeychainTokenStore::with_service(service)),
            |endpoints| Box::new(SystemBrowser::new(endpoints)),
        );
    }
    unnamed(settings)
}

/// The Keychain service of the Google tokens for each Keychain value of the key source (ED14):
/// the product's service for `keychain`, the debug service for `keychain-debug`; `None` for the
/// test key. Nothing is opened or read here.
#[cfg(target_os = "macos")]
#[must_use]
pub fn token_service(key_source: KeySource) -> Option<&'static str> {
    match key_source {
        KeySource::Keychain => Some(KeychainTokenStore::SERVICE),
        #[cfg(debug_assertions)]
        KeySource::KeychainDebug => Some(KeychainTokenStore::DEBUG_SERVICE),
        #[cfg(debug_assertions)]
        KeySource::Test => None,
    }
}

/// The adapter of a key source without a token service, the test key, which only a debug build
/// has: the memory store and [`NoBrowser`].
#[cfg(debug_assertions)]
fn unnamed(settings: &GoogleSettings) -> Result<Option<Google>, ConfigError> {
    assemble::built(
        settings,
        KeySource::Test,
        || Tokens::Memory(MemoryTokenStore::new()),
        |_| Box::new(NoBrowser),
    )
}

/// A release build has no key source without a token service, so this is never reached; if it
/// were, it would refuse the run as a configuration error and build nothing.
#[cfg(not(debug_assertions))]
fn unnamed(_settings: &GoogleSettings) -> Result<Option<Google>, ConfigError> {
    Err(ConfigError(format!(
        "fabric-broker: {GOOGLE_CLIENT_FILE} is set with a key source that has no token store"
    )))
}

/// The building of the adapter, in every build that has a key source.
#[cfg(any(debug_assertions, target_os = "macos"))]
mod assemble {
    use std::sync::Arc;

    use fabric_google_calendar::http::Transport;
    use fabric_google_calendar::oauth::BrowserOpener;
    use fabric_google_calendar::{
        AccessCache, ClientConfig, Endpoints, GoogleLink, GoogleProvider, LinkParts, SharedClock,
        SystemClock,
    };

    use super::{Google, Tokens};
    #[cfg(all(debug_assertions, target_os = "macos"))]
    use crate::config::GOOGLE_LOOPBACK_PORT;
    use crate::config::{ConfigError, GOOGLE_CLIENT_FILE, GoogleSettings, KeySource};

    /// The adapter of `settings` for `key_source`, in this order: the client file (its refusal
    /// comes before the transport's thread); the clock; the endpoints, which refuse a loopback
    /// port that does not fit the key source; the transport, whose HTTP client may start a
    /// thread; only then the token store from `store` and the browser from `browser`, so a
    /// refusal builds neither; one access cache; the provider over the link parts first, then
    /// the link's two handles over the same parts, then the quit mark from the sign-in handle
    /// (R8-72).
    pub(super) fn built(
        settings: &GoogleSettings,
        key_source: KeySource,
        store: impl FnOnce() -> Tokens,
        browser: impl FnOnce(&Endpoints) -> Box<dyn BrowserOpener + Send>,
    ) -> Result<Option<Google>, ConfigError> {
        let client = ClientConfig::from_file(&settings.client_file).map_err(|error| {
            ConfigError(format!(
                "fabric-broker: {GOOGLE_CLIENT_FILE} names a file that {}",
                error.problem.label()
            ))
        })?;
        let clock: SharedClock = Arc::new(SystemClock);
        let transport = Transport::new(endpoints(settings, key_source)?, Arc::clone(&clock))
            .map_err(|error| {
                ConfigError(format!(
                    "fabric-broker: {GOOGLE_CLIENT_FILE} asks for a run with Google, which this broker cannot start: {}",
                    error.label()
                ))
            })?;
        let store = store();
        let browser = browser(transport.endpoints());
        let parts = LinkParts {
            transport: Arc::new(transport),
            client: Arc::new(client),
            clock,
            store,
            cache: AccessCache::new(),
        };
        let provider = GoogleProvider::over(&parts);
        let (sign_in, unlink) = GoogleLink::handles(parts, browser);
        let quit = sign_in.quit_mark();
        Ok(Some(Google {
            provider,
            sign_in,
            unlink,
            quit,
        }))
    }

    /// The endpoint set (CO10, R8-70, R8-84): the fake Google server on the loopback port only
    /// with the test key, which a debug build alone has; Google's with a Keychain key source.
    /// The test key without a port, and a Keychain key source with one, are refused here,
    /// though the configuration refuses both before: a Keychain key source with a loopback
    /// address would pair the Keychain store and the system browser with it.
    pub(super) fn endpoints(
        settings: &GoogleSettings,
        key_source: KeySource,
    ) -> Result<Endpoints, ConfigError> {
        #[cfg(debug_assertions)]
        {
            match (key_source, settings.loopback_port) {
                (KeySource::Test, Some(port)) => Ok(Endpoints::loopback(port)),
                (KeySource::Test, None) => Err(ConfigError(format!(
                    "fabric-broker: {GOOGLE_CLIENT_FILE} is set with the test key and without the fake Google server's port"
                ))),
                #[cfg(target_os = "macos")]
                (KeySource::Keychain | KeySource::KeychainDebug, Some(_)) => {
                    Err(ConfigError(format!(
                        "fabric-broker: {GOOGLE_LOOPBACK_PORT} is set without the test key; only a run with the test key talks to the fake Google server"
                    )))
                }
                #[cfg(target_os = "macos")]
                (KeySource::Keychain | KeySource::KeychainDebug, None) => Ok(Endpoints::google()),
            }
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = settings;
            match key_source {
                KeySource::Keychain => Ok(Endpoints::google()),
            }
        }
    }
}

/// The adapter of `config` as [`build`] makes it with the test key, with `browser` in place of
/// [`NoBrowser`], and the memory store it holds. No test builds the Keychain store.
#[cfg(all(test, debug_assertions))]
pub(crate) fn build_with_browser(
    config: &Config,
    browser: Box<dyn BrowserOpener + Send>,
) -> (Google, MemoryTokenStore) {
    assert!(
        matches!(config.key_source, KeySource::Test),
        "a test of the adapter has the test key"
    );
    let store = MemoryTokenStore::new();
    (build_over(config, browser, store.clone()), store)
}

/// The adapter of `config` as [`build_with_browser`] makes it, over the memory store `store`,
/// which a test may hold across a restart in its process, so a second adapter finds the tokens
/// the first one stored. No test builds the Keychain store.
#[cfg(all(test, debug_assertions))]
pub(crate) fn build_over(
    config: &Config,
    browser: Box<dyn BrowserOpener + Send>,
    store: MemoryTokenStore,
) -> Google {
    assert!(
        matches!(config.key_source, KeySource::Test),
        "a test of the adapter has the test key"
    );
    let settings = config.google.as_ref().expect("a configuration with Google");
    assemble::built(
        settings,
        KeySource::Test,
        move || Tokens::Memory(store),
        move |_| browser,
    )
    .expect("the adapter is built")
    .expect("a run with Google")
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[cfg(debug_assertions)]
    use super::assemble::endpoints;
    use super::token_service;
    use crate::config::KeySource;
    #[cfg(debug_assertions)]
    use crate::config::{GOOGLE_LOOPBACK_PORT, GoogleSettings};

    /// ED14: the Keychain service of the Google tokens for each value of the key source. The
    /// adapter takes its token store's service from this function alone, so this pins which
    /// service each key source gets: the product's, the debug one, or none for the test key,
    /// whose tokens are in memory. A pure function on values: it builds no token store and
    /// opens nothing.
    #[test]
    fn token_service_gives_the_service_of_each_keychain_value() {
        assert_eq!(
            token_service(KeySource::Keychain),
            Some("ai.paracels.fabric.calendar.google")
        );
        #[cfg(debug_assertions)]
        {
            assert_eq!(
                token_service(KeySource::KeychainDebug),
                Some("ai.paracels.fabric.calendar.google.debug")
            );
            assert_eq!(token_service(KeySource::Test), None);
        }
    }

    /// R8-84: a loopback port with a Keychain key source is refused by `endpoints`, which
    /// `built` calls before it makes a token store or a browser. The test calls `endpoints`
    /// alone: it builds no store, no browser and no transport, and reads no file.
    #[cfg(debug_assertions)]
    #[test]
    fn a_loopback_port_without_the_test_key_is_refused() {
        let settings = GoogleSettings {
            client_file: std::path::PathBuf::from("/nowhere/client.json"),
            loopback_port: Some(4711),
        };
        for key_source in [KeySource::Keychain, KeySource::KeychainDebug] {
            let refused = endpoints(&settings, key_source).expect_err("refused");
            assert_eq!(
                refused.0,
                format!(
                    "fabric-broker: {GOOGLE_LOOPBACK_PORT} is set without the test key; only a run with the test key talks to the fake Google server"
                )
            );
            assert!(!refused.0.contains("4711"), "{}", refused.0);
        }
        let google = GoogleSettings {
            loopback_port: None,
            ..settings.clone()
        };
        assert!(endpoints(&google, KeySource::Keychain).is_ok());
        assert!(endpoints(&settings, KeySource::Test).is_ok());
    }
}
