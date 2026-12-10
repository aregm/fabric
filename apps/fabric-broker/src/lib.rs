//! The Fabric Calendar broker (work package CD-W04): the process that holds the owner's
//! authority.
//!
//! It speaks the owner channel of `fabric-desktop/1` (`contracts/desktop/v1/README.md`) on stdin
//! and stdout. Its state lives in the encrypted store (`fabric-storage`) in its data directory;
//! its decisions are the authority core's (`fabric-broker-core`). The executable composes them:
//! it checks its configuration before anything starts, opens the store with the key its
//! configuration names, runs the core on its main thread and the prover, the provider and the
//! account link's sign-in and unlink workers on worker threads, and writes frames. When its main
//! loop ends it ends the agent channel, stops the Isabelle worker, then closes the store.
//!
//! The rule prover is Isabelle, started once the store is open when the three Isabelle variables
//! name it, and pinned to the rule theory the broker was built with. Without a ready rule checker a
//! call that would make a request is refused `prover_unavailable` and records nothing, and a
//! request left open by an earlier run ends undecided. A run whose configuration names Google's
//! client file attaches Google: the adapter is built and its three workers are started before the
//! store opens, and the owner can connect and disconnect Google accounts; calendars are listed and
//! changes carried out only while the rule checker runs. With the test key such a run talks only to
//! the fake Google server on the loopback port, keeps its tokens in memory and opens no browser.
//! The core holds the agent handshake and answers the owner's agent commands. On unix, in a debug
//! and in a release build, the broker listens for agents on the socket `run/agent.sock` in its data
//! directory once its store is open: a connection is accepted only from a process of the same user,
//! within the caps on connections and on handshakes, and is closed when it does not prove an
//! approved agent's key within the handshake's time. Other systems have no listener, so no agent
//! program can connect there.
//! A debug build started with the test key and a scratch data directory can run a synthetic
//! agent (`FABRIC_BROKER_SYNTHETIC_AGENT=1`) so a person can see requests. With Isabelle too, with
//! or without the synthetic agent, it is a practice run: it seeds the practice account and runs
//! the practice calendar, so a request the prover proves allowed, from the synthetic agent or from
//! an agent program the owner approved, is carried out on practice data held in memory. A
//! practice run says so in its build label, in one stderr line, in `hello`'s capabilities, in
//! the calendar's name on a new scratch directory (a scratch directory reused from a run with the
//! synthetic agent and no Isabelle keeps the name "Synthetic calendar (test build)") and in the
//! agent's proof answer. Nothing else an agent asks is carried out.
//!
//! - [`config`]: the variables the broker reads (ten in a debug build, nine in a release build,
//!   which has no loopback port of the fake Google server), and its exit codes.
//! - [`google`]: the Google adapter of a run with Google, its token store and its browser.
//! - `listener` (unix): the agent channel's socket, its checks, and the threads that accept,
//!   read and write its connections. The shell binds it.
//! - [`reader`]: the bounded line reader for stdin and for the agent channel's connections.
//! - [`prover`]: the Isabelle prover adapter, pinned to the rule theory the broker was built
//!   with.
//! - `practice` (debug builds): the in-memory practice calendar.
//! - [`shell`]: the routing that the executable and the live tests share.
//! - `synthetic` (debug builds): the synthetic agent and its classifier.
//!
//! The executable (`src/main.rs`) is the process shell around them.
//!
//! Numbers in this crate's comments, such as (3.4), (5.7) or (D17), and the test ids c01 to
//! c31, p01 to p08 and s01 to s17 cite the sections, decisions and tests of the as-built
//! design, `docs/plans/calendar-desktop-w04-design.md`. Numbers with the prefix "PW", such as
//! PW 4.3, PW c40 or PW L1, cite the design of the prover wiring,
//! `docs/plans/calendar-desktop-prover-wiring-design.md`: its sections, decisions and the tests the
//! wiring added. Its live tests (PW L1 and on, in `tests/live.rs`) are not the W04 design's
//! package decisions L1 to L7.

pub mod config;
pub mod google;
#[cfg(unix)]
pub mod listener;
#[cfg(debug_assertions)]
pub mod practice;
pub mod prover;
pub mod reader;
pub mod shell;
#[cfg(debug_assertions)]
pub mod synthetic;

pub use config::{Config, ConfigError, KeySource, config_from};
pub use reader::{Line, LineReader};
