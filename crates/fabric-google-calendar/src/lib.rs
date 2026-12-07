//! The Google Calendar adapter of Fabric Calendar (work package CD-W05).
//!
//! The adapter signs in to Google for a desktop app, keeps the refresh token in a token store,
//! makes the Calendar calls the broker orders, and classifies every answer so that a change
//! whose outcome is unknown is reconciled and never sent twice. It talks only to Google's fixed
//! endpoints, or in a debug build to a loopback double; no function takes an address, a path
//! or a header from its caller (2.2).
//!
//! Numbers in this crate's comments, such as (6.7) or (PD14), and test ids such as g26, cite
//! the sections, decisions and tests of `docs/plans/calendar-desktop-w05-design.md`. Ids such as
//! W5-12 cite the requests of section H.2 of `docs/plans/calendar-desktop-phase2-design.md`, and
//! "phase 2 design D.2" cites that document's section.
//!
//! No error value, `Debug` or `Display` of this crate carries a secret (a token, the client
//! secret, a verifier, a state, a nonce, a code), an address, a calendar id or event content.
//! Errors are fixed labels and numbers (PD27, 3.10). Secrets are held as [`Secret`].
//!
//! The modules:
//!
//! - [`secret`] holds [`Secret`].
//! - [`clock`] holds [`Clock`], [`SystemClock`] and, in debug builds, the test double
//!   `ManualClock`.
//! - [`endpoints`] holds [`Endpoints`], Google's five addresses and the loopback set (5.1).
//! - [`http`] holds [`http::Transport`], the only place that talks HTTP (5.2), and [`http::ids`],
//!   the typed ids that alone may reach a path or a header (5.3).
//! - [`client`] holds [`ClientConfig`] and Google's client file (3.1).
//! - [`tokens`] holds [`TokenStore`], [`MemoryTokenStore`], [`AccessCache`], [`forget`],
//!   [`token_ref`] and [`AccessTokens`], where a Calendar call gets its token (section 4, 3.8).
//! - `keychain`, on macOS only, holds `KeychainTokenStore`, the token store in the Keychain
//!   (section 4, PD12, W5-20).
//! - [`oauth`] holds the sign-in ([`oauth::Flow`]), the refresh ([`oauth::GoogleAccess`]), the
//!   revocation (section 3) and, on macOS, the system browser `SystemBrowser` (3.2.1, PD7).
//! - [`calendar`] holds [`calendar::Google`] and the Calendar operations (section 6).
//! - [`translate`] turns Google's resources into the contract's values and back (6.4, 6.5,
//!   6.9, 6.12), and [`time`] turns RFC 3339 into instants and the contract's time types.
//! - [`outcome`] holds the classes of an answer and the retry rule (6.10, 6.11).
//! - [`reconcile`] holds the decision after an unknown outcome (section 7).
//! - [`provider`] holds [`GoogleProvider`], the provider of the broker core's port, and
//!   [`link`] holds [`GoogleLink`], its account link (phase 2 design D.2). These two modules
//!   alone name the broker core, and only its port (2.1; `tests/fitness.rs`).
//!
//! Every test runs against `fabric-google-fake`, a double written from Google's documentation
//! (14.3).

pub mod calendar;
pub mod client;
pub mod clock;
pub mod endpoints;
pub mod http;
#[cfg(target_os = "macos")]
pub mod keychain;
pub mod link;
pub mod oauth;
pub mod outcome;
pub mod provider;
pub mod reconcile;
pub mod secret;
pub mod time;
pub mod tokens;
pub mod translate;

pub use calendar::{
    CalendarListEntry, CalendarListing, CalendarTarget, ChangeOrder, EventsQuery, EventsRead,
    Google, Observed, ObservedEvent, Span,
};
pub use client::{ClientConfig, ClientFileError, ClientFileProblem};
#[cfg(debug_assertions)]
pub use clock::ManualClock;
pub use clock::{Clock, SharedClock, SystemClock};
pub use endpoints::{Endpoint, Endpoints, Scheme, Service};
pub use http::Deadline;
pub use http::ids::{CalendarId, EventId, IdError, ReservedEventId, Revision};
#[cfg(target_os = "macos")]
pub use keychain::KeychainTokenStore;
pub use link::{GoogleLink, LinkParts, QuitMark};
#[cfg(target_os = "macos")]
pub use oauth::SystemBrowser;
pub use outcome::{
    ChangeOutcome, ChangeReport, Differs, Notification, ReadFailure, RetryDecision, RetryPolicy,
    SideResult, next_attempt,
};
pub use provider::GoogleProvider;
pub use reconcile::{Effect, ReadBack, Verdict};
pub use secret::Secret;
pub use tokens::{
    AccessCache, AccessFailure, AccessTokens, AuthLostCause, MemoryTokenStore, TokenStore,
    TokenStoreError, forget, token_ref,
};
