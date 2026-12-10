//! The Fabric Calendar broker executable (work package CD-W04): see the library documentation
//! of `fabric_broker`.
//!
//! The process shell (design 10.6): it refuses arguments (exit 64) and a refused configuration
//! (exit 78) before it reads stdin or starts a thread. A run whose configuration names Google
//! then builds the Google adapter (`fabric_broker::google`), which reads the client file and
//! refuses one that cannot be read or is malformed (exit 78); building its HTTP client may start a
//! thread. The installation's line, when there is one, is printed before the adapter is built, so a
//! refused client file's line can come after it on stderr. Such a run then starts the Google
//! provider's worker and the account link's sign-in and unlink workers before the store opens; a
//! worker that cannot be started ends the start with exit 75, as a store that cannot be written
//! does. Then it opens the store through the authority core, reads stdin as bounded lines on a
//! thread, runs the prover and the provider on worker threads through `fabric_broker::shell`, runs
//! due work, and writes frames to stdout one at a time. On unix, once the store is open, the shell
//! binds the agent channel's socket in the data directory, and its connections' frames reach the
//! core through the same loop (C.9). stdout carries frames only; diagnostics go to stderr. End of
//! input on stdin is the order to stop (exit 0). A failed read of stdin or write of stdout is exit
//! 74; a failed write to the store ends the run with exit 75. Every exit after the shell exists
//! first stops the shell (`Shell::stop`) within its bounds, then closes the store.
//!
//! A practice run (a debug build with the test key and Isabelle and no Google,
//! `Config::practice`) writes one fixed line on stderr before the store opens: approved changes
//! go to a practice calendar in memory. A practice run has no Google provider.

use std::io;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread;

use fabric_broker::config::{self, EXIT_CONFIG, EXIT_HALT, EXIT_IO};
use fabric_broker::google;
use fabric_broker::shell::{self, Event, GoogleWorkers, Plan, QUEUED_EVENTS, Shell, now_ms};
use fabric_broker::{Line, LineReader};
use fabric_broker_core::{Broker, Input, Settings, StartError};
use fabric_desktop_contracts::MAX_FRAME_BYTES;

/// The exit code for a usage error (`EX_USAGE`).
const EXIT_USAGE: u8 = 64;

/// Reads stdin as bounded lines on a thread of its own. Before it queues the end of input it
/// raises `ending`, which the main loop looks at before each turn (R6-61).
fn spawn_reader(events: SyncSender<Event>, ending: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut reader = LineReader::new(io::stdin().lock(), MAX_FRAME_BYTES);
        loop {
            let event = match reader.next_line() {
                Ok(Line::Frame(bytes)) => Event::Line(bytes),
                Ok(Line::Oversized) => Event::Oversized,
                Ok(Line::Unterminated(length)) => {
                    eprintln!(
                        "fabric-broker: stdin ended inside a line of {length} bytes with no line feed; it is not a frame and is not answered"
                    );
                    Event::End
                }
                Ok(Line::End) => Event::End,
                Err(e) => Event::Failed(e),
            };
            let last = matches!(event, Event::End | Event::Failed(_));
            if matches!(event, Event::End) {
                ending.store(true, Ordering::SeqCst);
            }
            if events.send(event).is_err() || last {
                return;
            }
        }
    });
}

fn main() -> ExitCode {
    if std::env::args_os().len() > 1 {
        // A release build has no loopback port of the fake Google server.
        #[cfg(debug_assertions)]
        let last = format!(
            "{}, {} and {}",
            config::APP_SUPPORT_DIR,
            config::GOOGLE_CLIENT_FILE,
            config::GOOGLE_LOOPBACK_PORT
        );
        #[cfg(not(debug_assertions))]
        let last = format!(
            "{} and {}",
            config::APP_SUPPORT_DIR,
            config::GOOGLE_CLIENT_FILE
        );
        eprintln!(
            "usage: fabric-broker (no arguments; it speaks the owner channel of fabric-desktop/1 on stdin and stdout, and reads {}, {}, {}, {}, {}, {}, {}, {last})",
            config::DATA_DIR,
            config::KEY_SOURCE,
            config::SYNTHETIC_AGENT,
            config::ISABELLE_HOME,
            config::ISABELLE_USER_HOME,
            config::RULES_DIR,
            config::APP_RESOURCES_DIR,
        );
        return ExitCode::from(EXIT_USAGE);
    }
    let config = match config::config_from(std::env::vars_os()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    // An installed Isabelle that is missing or another version: a run without a rule prover,
    // said once here.
    if let Some(line) = config.installation.line() {
        eprintln!("{line}");
    }
    // Every refusal of the configuration came before; the adapter is built before the store
    // opens, and a client file it cannot use is refused here (R8-68).
    let google = match google::build(&config) {
        Ok(google) => google,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let plan = Plan::of(&config, now_ms());
    // A practice run says so once, with no id and no title.
    #[cfg(debug_assertions)]
    if plan.practice.is_some() {
        eprintln!(
            "fabric-broker: practice run: approved changes go to a practice calendar in memory; nothing real changes"
        );
    }
    // The channel, then the three workers of a run with Google, before the store opens: a
    // worker that cannot be started refuses the start, as a start that fails for a cause that
    // is not the configuration (R8-84). Each worker ends when its queue closes, so a later
    // refusal or a failed start leaves none behind.
    let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
    let google = match google.map(|google| GoogleWorkers::start(google, &sender)) {
        None => None,
        Some(Ok(workers)) => Some(workers),
        Some(Err(line)) => {
            eprintln!("{line}");
            return ExitCode::from(EXIT_HALT);
        }
    };
    let settings = Settings::cd_w04(shell::build_label(&config));
    let (mut broker, started) = match Broker::start(
        shell::opener(&config),
        settings,
        plan.attachments_with(google.as_ref()),
        shell::configuration_texts(&config),
        now_ms(),
    ) {
        Ok(started) => started,
        Err(error) => {
            eprintln!("fabric-broker: {error}");
            let code = match error {
                StartError::Config(_) => EXIT_CONFIG,
                StartError::Halt(_) => EXIT_HALT,
            };
            return ExitCode::from(code);
        }
    };
    let mut shell = match google {
        None => Shell::new(io::stdout().lock(), plan, sender.clone()),
        Some(workers) => {
            Shell::with_google(io::stdout().lock(), plan, Some(workers), sender.clone())
        }
    };
    let ending = Arc::new(AtomicBool::new(false));
    spawn_reader(sender, Arc::clone(&ending));
    let code = run(&mut shell, &mut broker, started, &events, &ending);
    // After the last frames: the link's quit mark is set, the agent channel ends, with the wait for
    // the quit's `Supersede`, when the quit routed one, between the writers' closes and the wait
    // for them, then the Isabelle worker stops and its work directory goes. Then the store closes,
    // so its lock covered that stop; a fault of the close is said on stderr and leaves the exit
    // code as it is.
    shell.stop(&events);
    if let Err(fault) = broker.close() {
        eprintln!("fabric-broker: the store did not close cleanly: {fault}");
    }
    code
}

/// The main loop: frames and results in, frames and jobs out, until the input ends or a write
/// fails. Before each turn it looks at `ending`: once the owner's input ended, the quit does
/// not wait behind the events that keep coming ([`finish`]).
fn run<W: io::Write>(
    shell: &mut Shell<W>,
    broker: &mut Broker,
    started: fabric_broker_core::Output,
    events: &mpsc::Receiver<Event>,
    ending: &AtomicBool,
) -> ExitCode {
    if let Err(code) = shell.settle(broker, started, now_ms()) {
        return code;
    }
    loop {
        if ending.load(Ordering::SeqCst) {
            return finish(shell, broker, events);
        }
        let input = match shell::next_event(events, shell.next_due_ms(broker)) {
            None => Input::Tick,
            Some(Event::End) => return quit(shell, broker),
            Some(Event::Failed(e)) => return failed(&e),
            Some(event) => match shell.input(broker, event) {
                Some(input) => input,
                None => continue,
            },
        };
        if let Err(code) = shell.turn(broker, input, now_ms()) {
            return code;
        }
    }
}

/// The owner's input ended. The stdin reader queued every owner line before it raised the
/// flag, so the owner lines still waiting are among the events the channel holds now, at most
/// [`QUEUED_EVENTS`]. Those go through as usual, and then the broker quits; events that come
/// after them, such as a flood of agent lines, do not keep the quit waiting.
fn finish<W: io::Write>(
    shell: &mut Shell<W>,
    broker: &mut Broker,
    events: &mpsc::Receiver<Event>,
) -> ExitCode {
    for _ in 0..QUEUED_EVENTS {
        let input = match events.try_recv() {
            Ok(Event::End) | Err(_) => break,
            Ok(Event::Failed(e)) => return failed(&e),
            Ok(event) => match shell.input(broker, event) {
                Some(input) => input,
                None => continue,
            },
        };
        if let Err(code) = shell.turn(broker, input, now_ms()) {
            return code;
        }
    }
    quit(shell, broker)
}

/// The quit at the end of the owner's input: exit 0, or the exit code of a failed write.
fn quit<W: io::Write>(shell: &mut Shell<W>, broker: &mut Broker) -> ExitCode {
    match shell.quit(broker, now_ms()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => code,
    }
}

/// A failed read of stdin: one line on stderr and exit 74.
fn failed(error: &io::Error) -> ExitCode {
    eprintln!("fabric-broker: reading stdin failed: {error}");
    ExitCode::from(EXIT_IO)
}
