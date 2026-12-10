//! The shell with the Google adapter, in process (R8-77, W5-9). The rule checker is never run:
//! the core starts with attachments that say an Isabelle rule checker is ready, the shell's
//! private prover slot is swapped to a channel the test reads, as the shell's other tests do,
//! and each proof is a scripted result fed as an input. No double of the gate permits (the
//! prover wiring's design). Every test has the test key, a temporary directory and the memory
//! token store; a test with a sign-in has the fake Google server on a loopback port in this
//! process and a recording browser. None names an address but loopback, builds the Keychain
//! store or the system browser, or opens a browser.

use super::*;
use crate::config::{GoogleSettings, Installation};
use crate::google::build_with_browser;
use fabric_broker_core::ports::{ConnectProblem, ConnectResult, ProverIdentity};
use fabric_desktop_contracts::owner::ProofOutcome;
use fabric_desktop_contracts::scalar::Email;
use fabric_google_calendar::oauth::RecordingBrowser;
use fabric_google_calendar::{MemoryTokenStore, Secret, TokenStore};
use fabric_google_fake::{Account, CalendarEntry, Client, Decision, FakeGoogle};
use serde_json::{Value, json};

/// Google's names of the five scopes, in the port's order.
const FIVE: [&str; 5] = [
    "openid",
    "email",
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "https://www.googleapis.com/auth/calendar.freebusy",
    "https://www.googleapis.com/auth/calendar.events",
];

/// The line of a list order that reaches a shell with no provider.
const LIST_DROPPED: &str =
    "fabric-broker: a list order came with no provider attached; it is not carried out";

/// The line of a sign-in that reaches a shell with no link workers.
const CONNECT_DROPPED: &str =
    "fabric-broker: a sign-in came with no account link attached; it is not carried out";

/// The line of a supersede that reaches a shell with no link workers.
const SUPERSEDE_DROPPED: &str =
    "fabric-broker: a supersede came with no account link attached; it is not carried out";

/// Attachments of a run with Google whose rule checker is Isabelle, ready.
fn google_attachments() -> Attachments {
    Attachments {
        prover: Some(ProverIdentity {
            kind: ProverKind::Isabelle,
            health: ProverStatus::Ready,
        }),
        provider: Some(ProviderKind::Google),
    }
}

/// A broker on `config`'s store with [`google_attachments`], started now, and its start's
/// output.
fn start_google(config: &Config) -> (Broker, Output) {
    Broker::start(
        opener(config),
        fabric_broker_core::Settings::cd_w04(build_label(config)),
        google_attachments(),
        Box::new(|_, _| None),
        now_ms(),
    )
    .unwrap_or_else(|e| panic!("the broker starts: {e}"))
}

/// A scripted system proof that permits `job`, bound to its digest, as the Isabelle prover
/// gives one.
fn system_permit(job: &SystemProofJob) -> SystemProofDone {
    SystemProofDone {
        job_id: job.job_id,
        proof_id: Some(Id::new(format!("sysproof-{}", job.job_id)).expect("an id")),
        outcome: ProofOutcome::Permit,
        action_digest: Some(job.action_digest.clone()),
        failing_rule: None,
        undecided_reason: None,
        check_theory_text: None,
        cause: None,
    }
}

/// D.0 (R8-82, point 7): the core accepts a scripted system proof in a shell unit
/// test. The core starts with Google attached and an Isabelle rule checker ready; the shell's
/// prover slot is the test's channel, and the shell has no Google workers. A `connect_google`
/// and a passing outcome fed by hand make the account connected; its list proof reaches the
/// test's channel through `route`; the scripted permit fed through `turn` makes the core hand
/// out the list order, which this shell, with no provider, drops with its line.
#[test]
fn the_core_accepts_a_scripted_system_proof() {
    let dir = TempDir::new("google-system-proof");
    let config = config(&dir.data(), false, None);
    let (mut broker, started) = start_google(&config);
    let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
    let mut shell = Shell::new(Vec::new(), plan_of(&config, 0), sender);
    let (jobs, proofs) = mpsc::channel();
    shell.prover = ProverSlot::Classifier(jobs);
    shell.emit(&broker, started).unwrap();

    let answer = owner(
        &mut shell,
        &mut broker,
        "connect-1",
        "connect_google",
        json!({ "account_id": null }),
    );
    let account_id = Id::new(
        answer["account"]["account_id"]
            .as_str()
            .expect("an account id"),
    )
    .expect("an id");
    assert_eq!(shell.dropped, [CONNECT_DROPPED]);
    shell
        .turn(
            &mut broker,
            Input::Connected(ConnectOutcome {
                account_id: account_id.clone(),
                generation: 1,
                result: ConnectResult::Connected {
                    subject: "subject-1".to_owned(),
                    email: Email::new("subject-1@example.com").expect("an address"),
                    scopes: FIVE.iter().map(|s| (*s).to_owned()).collect(),
                    refresh_token_ends_at_ms: Some(1_800_000_000_000),
                    token_ref: format!("refresh-token-v1.{}", account_id.as_str()),
                },
            }),
            now_ms(),
        )
        .unwrap();
    // The list waits for its proof: no list order was handed out yet.
    assert_eq!(shell.dropped, [CONNECT_DROPPED]);
    let Ok(ProverJob::System(job)) = proofs.try_recv() else {
        panic!("the list proof did not reach the prover slot");
    };
    assert!(
        matches!(
            &job.action,
            fabric_storage::SystemAction::ListCalendars { account_id: listed } if *listed == account_id
        ),
        "{:?}",
        job.action
    );
    shell
        .turn(
            &mut broker,
            Input::SystemProofDone(system_permit(&job)),
            now_ms(),
        )
        .unwrap();
    assert_eq!(shell.dropped, [CONNECT_DROPPED, LIST_DROPPED]);
    assert!(proofs.try_recv().is_err(), "a second proof was asked for");
    assert!(shell.stop(&events));
}

/// The client of these tests, in the client file and at the fake.
const CLIENT_ID: &str = "fabric-broker-test-client.apps.googleusercontent.com";
/// Its secret.
const CLIENT_SECRET: &str = "GOCSPX-fabric-broker-test-secret";
/// The fake's one Google account: its subject and its address.
const SUBJECT: &str = "100000000000000000042";
/// The account's address, which is also its primary calendar's id.
const EMAIL: &str = "ann@example.com";
/// How long a test waits for a worker's answer that is due soon; only a hang reaches it.
const ANSWER_BOUND: Duration = Duration::from_secs(30);

/// A run with Google on the fake: the shell with its real workers over the adapter, the core
/// with [`google_attachments`], and the shell's prover slot read by the test.
struct Run {
    _dir: TempDir,
    fake: FakeGoogle,
    broker: Broker,
    shell: Shell<Vec<u8>>,
    events: Receiver<Event>,
    proofs: Receiver<ProverJob>,
    /// The memory token store of the adapter, when the test gave the browser.
    store: Option<MemoryTokenStore>,
    /// The owner frames sent so far, for their ids.
    sent: u64,
}

impl Run {
    /// A run whose fake has the test's client and one account with a primary calendar, and
    /// whose browser is `browser`, or the product's browser of the test key with `None`.
    fn new(label: &str, browser: Option<RecordingBrowser>) -> Run {
        let dir = TempDir::new(label);
        let fake = FakeGoogle::start();
        fake.add_client(Client::new(CLIENT_ID, CLIENT_SECRET));
        fake.add_account(Account::new(SUBJECT, EMAIL));
        fake.add_calendar(SUBJECT, CalendarEntry::new(EMAIL, "owner").primary());
        let client_file = dir.0.join("client.json");
        std::fs::write(
            &client_file,
            serde_json::to_vec(&json!({
                "installed": {"client_id": CLIENT_ID, "client_secret": CLIENT_SECRET}
            }))
            .expect("a JSON value serializes"),
        )
        .expect("the client file is written");
        let config = Config {
            data_dir: dir.data(),
            key_source: KeySource::Test,
            synthetic_agent: false,
            isabelle: None,
            installation: Installation::NotAsked,
            google: Some(GoogleSettings {
                client_file,
                loopback_port: Some(fake.port()),
            }),
        };
        let (google, store) = match browser {
            Some(browser) => {
                let (google, store) = build_with_browser(&config, Box::new(browser));
                (google, Some(store))
            }
            None => (
                crate::google::build(&config)
                    .expect("the adapter is built")
                    .expect("a run with Google"),
                None,
            ),
        };
        // As main does: the workers run before the store opens (R8-84).
        let plan = plan_of(&config, 0);
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let workers = GoogleWorkers::start(google, &sender).expect("the workers start");
        assert_eq!(
            plan.attachments_with(Some(&workers)).provider,
            Some(ProviderKind::Google)
        );
        assert_eq!(plan.attachments_with(None).provider, None);
        let (broker, started) = start_google(&config);
        let mut shell = Shell::with_google(Vec::new(), plan, Some(workers), sender);
        let (jobs, proofs) = mpsc::channel();
        shell.prover = ProverSlot::Classifier(jobs);
        shell.emit(&broker, started).unwrap();
        Run {
            _dir: dir,
            fake,
            broker,
            shell,
            events,
            proofs,
            store,
            sent: 0,
        }
    }

    /// One owner frame; its result.
    fn owner(&mut self, method: &str, params: Value) -> Value {
        self.sent += 1;
        let id = format!("owner-{}", self.sent);
        owner(&mut self.shell, &mut self.broker, &id, method, params)
    }

    /// The entry of `account_id` in the snapshot's member `member`.
    fn entry(&mut self, member: &str, account_id: &Id) -> Value {
        let snapshot = self.owner("get_snapshot", json!({}));
        snapshot[member]
            .as_array()
            .expect("a list")
            .iter()
            .find(|e| e["account_id"] == json!(account_id.as_str()))
            .cloned()
            .unwrap_or_else(|| panic!("no entry of the account in {member}"))
    }

    /// The next event of the workers, within [`ANSWER_BOUND`].
    fn next_event(&self) -> Event {
        self.events
            .recv_timeout(ANSWER_BOUND)
            .unwrap_or_else(|e| panic!("no answer of a worker: {e}"))
    }

    /// Feeds `event` to the core through the shell, as the main loop does.
    fn feed(&mut self, event: Event) {
        let input = self.shell.input(&self.broker, event).expect("an input");
        self.shell.turn(&mut self.broker, input, now_ms()).unwrap();
    }

    /// Feeds the workers' events in their order until one that `last` matches is fed.
    fn feed_until(&mut self, last: impl Fn(&Event) -> bool) {
        loop {
            let event = self.next_event();
            let done = last(&event);
            self.feed(event);
            if done {
                return;
            }
        }
    }

    /// A new account through `connect_google`; its id.
    fn connect_google(&mut self) -> Id {
        let answer = self.owner("connect_google", json!({ "account_id": null }));
        Id::new(
            answer["account"]["account_id"]
                .as_str()
                .expect("an account id"),
        )
        .expect("an id")
    }

    /// The person allows the sign-in at `address` ([`allow_at`]).
    fn allow(&self, address: &Secret) {
        allow_at(&self.fake, address);
    }

    /// A new account signed in through the shell's sign-in worker and `browser`, its outcome
    /// fed to the core; its id.
    fn signed_in(&mut self, browser: &RecordingBrowser) -> Id {
        let account_id = self.connect_google();
        let address = browser
            .wait_for_address(ANSWER_BOUND)
            .expect("the sign-in opened the browser");
        self.allow(&address);
        self.feed_until(|e| matches!(e, Event::Connected(_)));
        account_id
    }

    /// Stops the shell, as main does.
    fn stop(self) {
        let Run { shell, events, .. } = self;
        assert!(shell.stop(&events));
    }
}

/// The fake's clock set to the system's, so the identity token's times pass the adapter's check
/// on its system clock; then the person allows the sign-in at `address` at `fake`.
fn allow_at(fake: &FakeGoogle, address: &Secret) {
    let now = i64::try_from(now_ms()).expect("the time fits i64");
    fake.with_state(|s| s.set_now_ms(now));
    let visit = fake
        .browser()
        .visit(address.expose(), Decision::allow())
        .expect("the visit");
    assert_eq!(visit.authorization.status, 302, "the fake did not redirect");
}

/// D.1 (R8-77): `connect_google` through the shell; the sign-in worker runs the adapter against
/// the fake, the recording browser hands the address to the fake's browser, which allows; the
/// account ends `connected` with its address, and the memory store holds its token.
#[test]
fn a_sign_in_through_the_shell_connects_the_account_and_stores_its_token() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-sign-in", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    let account = run.entry("accounts", &account_id);
    assert_eq!(account["state"], json!("connected"), "{account}");
    assert_eq!(account["email"], json!(EMAIL), "{account}");
    let store = run.store.clone().expect("the test's store");
    assert_eq!(store.len(), 1);
    assert!(store.read(&account_id).expect("a read").is_some());
    assert_eq!(run.fake.log().authorizations().len(), 1);
    run.stop();
}

/// D.2 (R8-77): after a sign-in, the scripted system proof permits the account's list; the
/// provider worker lists against the fake, and the account's record holds its calendar.
#[test]
fn a_list_permitted_by_a_scripted_system_proof_records_the_calendars() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-list", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    let ProverJob::System(job) = run
        .proofs
        .recv_timeout(ANSWER_BOUND)
        .expect("the list's proof")
    else {
        panic!("not a system proof");
    };
    run.shell
        .turn(
            &mut run.broker,
            Input::SystemProofDone(system_permit(&job)),
            now_ms(),
        )
        .unwrap();
    run.feed_until(|e| matches!(e, Event::Listed(_)));
    let account = run.entry("accounts", &account_id);
    let calendars = account["calendars"].as_array().expect("calendars");
    assert_eq!(calendars.len(), 1, "{account}");
    assert_eq!(
        run.fake
            .log()
            .path_prefix("/calendar/v3/users/me/calendarList")
            .len(),
        1
    );
    run.stop();
}

/// D.3 (R8-73, D.8.3): `disconnect_google` with a revocation; the unlink worker revokes at the
/// fake, which answers that it revoked, and the core records `revoked`; the memory store holds
/// no token.
#[test]
fn a_disconnect_with_a_revocation_revokes_and_leaves_no_token() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-unlink", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    let revision = run.entry("accounts", &account_id)["revision"].clone();
    let _ = run.owner(
        "disconnect_google",
        json!({"account_id": account_id.as_str(), "expected_revision": revision,
               "revoke_provider_token": true}),
    );
    run.feed_until(|e| matches!(e, Event::Unlinked(..)));
    let provider = run.entry("provider_accounts", &account_id);
    assert_eq!(provider["revocation"], json!("revoked"), "{provider}");
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("disconnected")
    );
    assert!(run.store.as_ref().expect("the test's store").is_empty());
    assert_eq!(run.fake.log().revocations().len(), 1);
    run.stop();
}

/// D.4 (R8-82, point 5): with the test key and no test browser, the product's
/// browser of the test key opens nothing and answers that it did not open; the sign-in ends
/// `browser_not_opened` at once, well inside the listener's 300 s, and the fake is never asked.
#[test]
fn the_test_keys_browser_ends_a_sign_in_browser_not_opened_at_once() {
    let mut run = Run::new("google-no-browser", None);
    let began = Instant::now();
    let account_id = run.connect_google();
    run.feed_until(|e| matches!(e, Event::Connected(_)));
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "the sign-in took {:?}",
        began.elapsed()
    );
    let provider = run.entry("provider_accounts", &account_id);
    assert_eq!(
        provider["last_connect_problem"],
        json!("browser_not_opened"),
        "{provider}"
    );
    assert!(run.fake.log().is_empty(), "the fake was asked");
    run.stop();
}

/// D.5 (R8-44): two `Connect`s of one account, the second superseding the first in the core,
/// give their outcomes on the shell's channel in the order of their orders: the first ends
/// `Cancelled(Superseded)` once the unlink worker superseded it, then the second signs in.
#[test]
fn two_sign_ins_answer_in_the_order_of_their_orders() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-two-sign-ins", Some(browser.clone()));
    let account_id = run.connect_google();
    let _first = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the first sign-in opened the browser");
    // The same account, still without a subject: the core supersedes the first flow and sends
    // the second `Connect`.
    let again = run.owner("connect_google", json!({ "account_id": null }));
    assert_eq!(again["account"]["account_id"], json!(account_id.as_str()));
    let second = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the second sign-in opened the browser");
    run.allow(&second);
    let mut outcomes = Vec::new();
    while outcomes.len() < 2 {
        let event = run.next_event();
        if let Event::Connected(outcome) = &event {
            outcomes.push((outcome.generation, outcome.result.clone()));
        }
        run.feed(event);
    }
    assert_eq!(outcomes[0].0, 1);
    assert_eq!(
        outcomes[0].1,
        ConnectResult::Cancelled(ConnectProblem::Superseded)
    );
    assert_eq!(outcomes[1].0, 2);
    assert!(
        matches!(outcomes[1].1, ConnectResult::Connected { .. }),
        "{:?}",
        outcomes[1].1
    );
    // Whatever else the workers answer is fed too; then the second sign-in's token is still
    // stored: nothing owed by the first outcome deleted it (R8-63).
    while let Ok(event) = run.events.recv_timeout(Duration::from_millis(300)) {
        run.feed(event);
    }
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("connected")
    );
    let store = run.store.clone().expect("the test's store");
    assert!(store.read(&account_id).expect("a read").is_some());
    run.stop();
}

/// The `Connect` of a new account at generation 1, which no core sent.
fn connect_order(account_id: &Id) -> Job {
    Job::Connect(ConnectOrder {
        account_id: account_id.clone(),
        generation: 1,
        subject: None,
        known_subjects: Vec::new(),
    })
}

/// The test key's configuration on the fake `fake` with the client file in `dir`.
fn google_config(dir: &TempDir, fake: &FakeGoogle) -> Config {
    let client_file = dir.0.join("client.json");
    std::fs::write(
        &client_file,
        br#"{"installed":{"client_id":"id","client_secret":"secret"}}"#,
    )
    .expect("the client file is written");
    Config {
        data_dir: dir.data(),
        key_source: KeySource::Test,
        synthetic_agent: false,
        isabelle: None,
        installation: Installation::NotAsked,
        google: Some(GoogleSettings {
            client_file,
            loopback_port: Some(fake.port()),
        }),
    }
}

/// D.5 (R8-44, R8-73): each `Connect` runs to its end before the next is taken, also for a
/// `Connect` behind a `Connect`. On a channel that holds no event, while the first sign-in
/// waits at the browser, and again once a plain `Supersede` ended it and its outcome is unread,
/// the second sign-in has opened no browser. The `Supersede` is answered `Superseded` for that
/// flow, with `ended` true. Once the first outcome is read, the second sign-in starts.
#[test]
fn a_sign_in_behind_a_sign_in_starts_only_after_its_outcome_is_handed_over() {
    let dir = TempDir::new("google-connect-behind");
    let fake = FakeGoogle::start();
    let config = google_config(&dir, &fake);
    let browser = RecordingBrowser::new();
    let (google, _) = build_with_browser(&config, Box::new(browser.clone()));
    let (sender, events) = mpsc::sync_channel(0);
    let workers = GoogleWorkers::start(google, &sender).expect("the workers start");
    let (broker, _) = start_google(&config);
    let mut shell = Shell::with_google(Vec::new(), plan_of(&config, 0), Some(workers), sender);
    let first = Id::new("account-first").expect("an id");
    let second = Id::new("account-second").expect("an id");
    shell.route(&broker, vec![connect_order(&first), connect_order(&second)]);
    let _ = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the first sign-in opened the browser");
    assert!(
        browser
            .wait_for_address(Duration::from_millis(300))
            .is_none(),
        "the second sign-in started while the first waits"
    );
    let flow = FlowName {
        account_id: first.clone(),
        generation: 1,
    };
    shell.route(&broker, vec![Job::Supersede(flow.clone())]);
    let mut superseded = None;
    let mut outcome = None;
    while outcome.is_none() {
        match events.recv_timeout(ANSWER_BOUND) {
            Ok(Event::Superseded(named, ended)) => {
                superseded = Some((*named, ended));
                assert!(
                    browser
                        .wait_for_address(Duration::from_millis(300))
                        .is_none(),
                    "the second sign-in started before the first outcome was read"
                );
            }
            Ok(Event::Connected(done)) => outcome = Some(done),
            Ok(_) => panic!("an event that is neither the supersede's nor the sign-in's"),
            Err(e) => panic!("no answer of a worker: {e}"),
        }
    }
    let outcome = outcome.expect("the first outcome");
    assert_eq!(outcome.account_id, first);
    assert_eq!(
        outcome.result,
        ConnectResult::Cancelled(ConnectProblem::Superseded)
    );
    let _ = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the second sign-in opened the browser once the first outcome was read");
    if superseded.is_none() {
        let Ok(Event::Superseded(named, ended)) = events.recv_timeout(ANSWER_BOUND) else {
            panic!("the supersede was not answered");
        };
        superseded = Some((*named, ended));
    }
    assert_eq!(superseded, Some((flow, true)));
    // The second sign-in waits at the browser; a supersede ends it, so the worker is free.
    shell.route(
        &broker,
        vec![Job::Supersede(FlowName {
            account_id: second.clone(),
            generation: 1,
        })],
    );
    let mut answered = (false, false);
    while answered != (true, true) {
        match events.recv_timeout(ANSWER_BOUND) {
            Ok(Event::Superseded(..)) => answered.0 = true,
            Ok(Event::Connected(done)) => {
                assert_eq!(done.account_id, second);
                answered.1 = true;
            }
            Ok(_) => panic!("an event that is neither the supersede's nor the sign-in's"),
            Err(e) => panic!("no answer of a worker: {e}"),
        }
    }
    assert!(fake.log().is_empty(), "the fake was asked");
    assert!(shell.stop(&events));
}

/// D.5 (R8-73, D.8.3): an `Unlink` that names the generation of a sign-in waiting at the
/// browser, without a revocation: the sign-in ends `Cancelled(Superseded)`, and the unlink is
/// answered once, with the order's id and account and no revocation outcome; no `Superseded`
/// is sent for the supersede inside it, no revocation reaches the fake, and the store holds no
/// token. The two answers come from two threads, so their order on the channel is not fixed:
/// the test takes both, then asserts each.
#[test]
fn an_unlink_supersedes_a_waiting_sign_in_and_answers_once_without_a_revocation() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-unlink-supersedes", Some(browser.clone()));
    let account_id = Id::new("account-unlink-supersedes").expect("an id");
    let store = run.store.clone().expect("the test's store");
    let mut writer = store.clone();
    writer
        .write(&account_id, &Secret::from("1//a-token-of-the-test"))
        .expect("a write");
    run.shell
        .route(&run.broker, vec![connect_order(&account_id)]);
    let _ = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the sign-in opened the browser");
    run.shell.route(
        &run.broker,
        vec![Job::Unlink(UnlinkOrder {
            unlink_id: 7,
            account_id: account_id.clone(),
            revoke: false,
            supersede: Some(1),
        })],
    );
    let mut connected = Vec::new();
    let mut unlinked = Vec::new();
    while connected.is_empty() || unlinked.is_empty() {
        match run.next_event() {
            Event::Connected(done) => connected.push(*done),
            Event::Unlinked(unlink_id, account, outcome) => {
                unlinked.push((unlink_id, *account, outcome));
            }
            Event::Superseded(..) => panic!("a Superseded for the supersede inside an Unlink"),
            _ => panic!("an event that is neither the sign-in's nor the unlink's"),
        }
    }
    assert!(
        run.events.recv_timeout(Duration::from_millis(300)).is_err(),
        "a further answer came"
    );
    assert_eq!(connected.len(), 1);
    assert_eq!(connected[0].account_id, account_id);
    assert_eq!(
        connected[0].result,
        ConnectResult::Cancelled(ConnectProblem::Superseded)
    );
    assert_eq!(unlinked, [(7, account_id.clone(), None)]);
    assert!(run.fake.log().revocations().is_empty());
    assert!(store.is_empty());
    run.stop();
}

/// D.5 (R8-44): a `Forget` routed behind a `Connect` of the same account runs after that sign-in
/// ended: the token the sign-in wrote is gone, which a `Forget` taken first would have left.
#[test]
fn a_forget_behind_a_sign_in_runs_after_it() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-forget-after", Some(browser.clone()));
    let account_id = Id::new("account-forget-after").expect("an id");
    run.shell.route(
        &run.broker,
        vec![
            Job::Connect(ConnectOrder {
                account_id: account_id.clone(),
                generation: 1,
                subject: None,
                known_subjects: Vec::new(),
            }),
            Job::Forget(account_id.clone()),
        ],
    );
    let address = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the sign-in opened the browser");
    run.allow(&address);
    let Event::Connected(outcome) = run.next_event() else {
        panic!("not the sign-in's outcome");
    };
    assert!(
        matches!(outcome.result, ConnectResult::Connected { .. }),
        "{:?}",
        outcome.result
    );
    let store = run.store.clone().expect("the test's store");
    let began = Instant::now();
    while store.read(&account_id).expect("a read").is_some() {
        assert!(
            began.elapsed() < ANSWER_BOUND,
            "the forget did not run after the sign-in"
        );
        thread::sleep(Duration::from_millis(5));
    }
    run.stop();
}

/// D.5 (R8-44): the sign-in worker hands the outcome of a `Connect` to the main loop's channel
/// before it takes its next job. On a channel that holds nothing, the worker waits with the
/// outcome while nobody reads, and the `Forget` behind it has not run: the token stays. Once the
/// outcome is read, the `Forget` runs.
#[test]
fn the_sign_in_worker_hands_over_each_outcome_before_its_next_job() {
    let dir = TempDir::new("google-hand-over");
    let fake = FakeGoogle::start();
    let client_file = dir.0.join("client.json");
    std::fs::write(
        &client_file,
        br#"{"installed":{"client_id":"id","client_secret":"secret"}}"#,
    )
    .expect("the client file is written");
    let config = Config {
        data_dir: dir.data(),
        key_source: KeySource::Test,
        synthetic_agent: false,
        isabelle: None,
        installation: Installation::NotAsked,
        google: Some(GoogleSettings {
            client_file,
            loopback_port: Some(fake.port()),
        }),
    };
    let (google, store) = build_with_browser(&config, Box::new(RecordingBrowser::refusing()));
    // A channel that holds no event: a send waits until the test reads.
    let (sender, events) = mpsc::sync_channel(0);
    let workers = GoogleWorkers::start(google, &sender).expect("the workers start");
    let (broker, _) = start_google(&config);
    let mut shell = Shell::with_google(Vec::new(), plan_of(&config, 0), Some(workers), sender);
    let account_id = Id::new("account-hand-over").expect("an id");
    let mut writer = store.clone();
    writer
        .write(&account_id, &Secret::from("1//a-token-of-the-test"))
        .expect("a write");
    shell.route(
        &broker,
        vec![
            Job::Connect(ConnectOrder {
                account_id: account_id.clone(),
                generation: 1,
                subject: None,
                known_subjects: Vec::new(),
            }),
            Job::Forget(account_id.clone()),
        ],
    );
    thread::sleep(Duration::from_millis(300));
    assert!(
        store.read(&account_id).expect("a read").is_some(),
        "the forget ran before the outcome was handed over"
    );
    let Ok(Event::Connected(outcome)) = events.recv_timeout(ANSWER_BOUND) else {
        panic!("no outcome of the sign-in");
    };
    assert_eq!(
        outcome.result,
        ConnectResult::Cancelled(ConnectProblem::BrowserNotOpened)
    );
    let began = Instant::now();
    while store.read(&account_id).expect("a read").is_some() {
        assert!(began.elapsed() < ANSWER_BOUND, "the forget did not run");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(fake.log().is_empty(), "the fake was asked");
    assert!(shell.stop(&events));
}

/// The quit's wait (D.8.1; R8-75 as R8-82 changed it): a sign-in of a new account under way,
/// waiting at the browser, and every event the workers sent until then fed to the core, so the
/// main channel is empty when the quit comes.
fn sign_in_under_way(label: &str) -> (Run, RecordingBrowser, Id) {
    let browser = RecordingBrowser::new();
    let mut run = Run::new(label, Some(browser.clone()));
    let account_id = run.connect_google();
    let _ = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the sign-in opened the browser");
    while let Ok(event) = run.events.recv_timeout(Duration::from_millis(300)) {
        run.feed(event);
    }
    (run, browser, account_id)
}

/// The flow of an account that no core knows, for a `Supersede` that is not the quit's.
fn other_flow() -> FlowName {
    FlowName {
        account_id: Id::new("account-other").expect("an id"),
        generation: 1,
    }
}

/// The quit while a sign-in is under way and the unlink worker is free (R8-75 as R8-82 changed
/// it): the quit routes the core's `Supersede` with a channel of its own; the stop's wait ends
/// at its answer, well before its cap; the sign-in ends `Cancelled(Superseded)`. The quit's
/// `Supersede` is never answered on the main channel, while one that is not the quit's, routed
/// before the quit, is. The main channel is kept drained: the test read every event before the
/// quit, and the sign-in's outcome is the one event that follows. Bound: the stop takes less
/// than `QUIT_SUPERSEDE_WAIT_MS`; only a wait to the cap reaches it.
#[test]
fn a_quit_during_a_sign_in_is_answered_off_the_main_channel_well_before_the_cap() {
    let (mut run, _browser, account_id) = sign_in_under_way("google-quit-free");
    run.shell
        .route(&run.broker, vec![Job::Supersede(other_flow())]);
    let Event::Superseded(named, ended) = run.next_event() else {
        panic!("not the answer of the supersede that is not the quit's");
    };
    assert_eq!((*named, ended), (other_flow(), false));
    assert!(run.events.try_recv().is_err(), "an event is left unread");
    assert!(run.shell.quit_supersede.is_none());

    run.shell.quit(&mut run.broker, now_ms()).unwrap();
    assert!(
        run.shell.quit_supersede.is_some(),
        "the quit routed no Supersede"
    );
    let Run {
        _dir,
        fake,
        broker,
        shell,
        events,
        ..
    } = run;
    let began = Instant::now();
    assert!(shell.stop(&events));
    let took = began.elapsed();
    assert!(
        took < Duration::from_millis(QUIT_SUPERSEDE_WAIT_MS),
        "the stop took {took:?}"
    );
    let Ok(Event::Connected(outcome)) = events.recv_timeout(ANSWER_BOUND) else {
        panic!("the sign-in's outcome is not the next event");
    };
    assert_eq!(outcome.account_id, account_id);
    assert_eq!(
        outcome.result,
        ConnectResult::Cancelled(ConnectProblem::Superseded)
    );
    assert!(
        events.recv_timeout(Duration::from_millis(300)).is_err(),
        "a further event came: the quit's Supersede was answered on the main channel"
    );
    assert!(fake.log().is_empty(), "the fake was asked");
    drop(broker);
}

/// D.8.6: a blocked unlink worker costs the wait its cap and no more (R8-75 as R8-82 changed
/// it). Before the quit, `QUEUED_EVENTS + 1` supersedes that are not the quit's go to the unlink
/// worker and nobody reads the main channel: their answers fill it and the worker blocks on the
/// last send, so it cannot take the quit's job. The stop then waits `QUIT_SUPERSEDE_WAIT_MS`
/// and goes on. Bounds a loaded machine meets: at least `QUIT_SUPERSEDE_WAIT_MS` (the wait ends
/// by its cap, which begins after the stop began), and at most `QUIT_WRITE_BOUND_MS` plus 1 s,
/// the margin of the stop's other tests. Once the test reads, the worker answers those
/// supersedes on the main channel, then takes the quit's job, which ends the sign-in; the
/// quit's own answer never reaches the main channel.
#[test]
fn quit_waits_at_most_quit_supersede_wait_ms_for_the_supersede_acknowledgement() {
    let (mut run, _browser, account_id) = sign_in_under_way("google-quit-blocked");
    run.shell.route(
        &run.broker,
        (0..=QUEUED_EVENTS)
            .map(|_| Job::Supersede(other_flow()))
            .collect(),
    );
    run.shell.quit(&mut run.broker, now_ms()).unwrap();
    assert!(
        run.shell.quit_supersede.is_some(),
        "the quit routed no Supersede"
    );
    let Run {
        _dir,
        fake,
        broker,
        shell,
        events,
        ..
    } = run;
    let began = Instant::now();
    assert!(shell.stop(&events));
    let took = began.elapsed();
    assert!(
        took >= Duration::from_millis(QUIT_SUPERSEDE_WAIT_MS),
        "the stop took {took:?}"
    );
    assert!(
        took <= Duration::from_millis(QUIT_WRITE_BOUND_MS) + Duration::from_secs(1),
        "the stop took {took:?}"
    );
    let mut superseded = 0;
    let outcome = loop {
        match events.recv_timeout(ANSWER_BOUND) {
            Ok(Event::Superseded(named, _)) => {
                assert_eq!(*named, other_flow());
                superseded += 1;
            }
            Ok(Event::Connected(done)) => break done,
            Ok(_) => panic!("an event that is neither a supersede's nor the sign-in's"),
            Err(e) => panic!("no answer of a worker: {e}"),
        }
    };
    assert_eq!(superseded, QUEUED_EVENTS + 1);
    assert_eq!(outcome.account_id, account_id);
    assert_eq!(
        outcome.result,
        ConnectResult::Cancelled(ConnectProblem::Superseded)
    );
    assert!(
        events.recv_timeout(Duration::from_millis(300)).is_err(),
        "a further event came: the quit's Supersede was answered on the main channel"
    );
    assert!(fake.log().is_empty(), "the fake was asked");
    drop(broker);
}

/// The mark at the quit (D.8.1; R8-82, point 2 (d)): a `Connect` still queued behind a sign-in
/// under way when the quit comes opens no browser. The quit's `Supersede` ends the sign-in under
/// way; the queued `Connect`, of another account, which that supersede does not name, is
/// answered `Cancelled(Superseded)` by the mark set in `Shell::quit`, without a flow. Both
/// outcomes are read, and the browser is checked, after the quit and before the stop, which
/// sets the mark again.
#[test]
fn a_connect_queued_at_the_quit_opens_no_browser() {
    let (mut run, browser, account_id) = sign_in_under_way("google-quit-mark");
    let queued = Id::new("account-queued").expect("an id");
    run.shell.route(&run.broker, vec![connect_order(&queued)]);
    run.shell.quit(&mut run.broker, now_ms()).unwrap();
    let mut outcomes = Vec::new();
    while outcomes.len() < 2 {
        match run.events.recv_timeout(ANSWER_BOUND) {
            Ok(Event::Connected(done)) => outcomes.push((done.account_id, done.result)),
            Ok(_) => panic!("an event that is not a sign-in's"),
            Err(e) => panic!("no answer of the sign-in worker: {e}"),
        }
    }
    let cancelled = ConnectResult::Cancelled(ConnectProblem::Superseded);
    assert_eq!(
        outcomes,
        [(account_id, cancelled.clone()), (queued, cancelled)]
    );
    assert!(
        browser
            .wait_for_address(Duration::from_millis(300))
            .is_none(),
        "the queued sign-in opened the browser"
    );
    assert!(run.fake.log().is_empty(), "the fake was asked");
    run.stop();
}

/// The mark at a stop with no quit, a fault's path (R8-82, point 2 (d)): the stop
/// sets the mark; no `Supersede` was routed, so nothing waits: the stop takes less than
/// `QUIT_SUPERSEDE_WAIT_MS`. The sign-in under way goes on; once the person allows it, it
/// ends, and the `Connect` queued behind it is answered `Cancelled(Superseded)` by the mark and
/// opens no browser.
#[test]
fn a_stop_without_a_quit_sets_the_mark_and_waits_for_nothing() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-stop-mark", Some(browser.clone()));
    let first = Id::new("account-first").expect("an id");
    let queued = Id::new("account-queued").expect("an id");
    run.shell.route(
        &run.broker,
        vec![connect_order(&first), connect_order(&queued)],
    );
    let address = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the first sign-in opened the browser");
    let mark = run
        .shell
        .link
        .as_ref()
        .expect("the link workers")
        .quit
        .clone();
    assert_eq!(format!("{mark:?}"), "QuitMark(false)");
    assert!(run.shell.quit_supersede.is_none());
    let Run {
        _dir,
        fake,
        broker,
        shell,
        events,
        ..
    } = run;
    let began = Instant::now();
    assert!(shell.stop(&events));
    let took = began.elapsed();
    assert!(
        took < Duration::from_millis(QUIT_SUPERSEDE_WAIT_MS),
        "the stop took {took:?}"
    );
    assert_eq!(format!("{mark:?}"), "QuitMark(true)");
    allow_at(&fake, &address);
    let mut outcomes = Vec::new();
    while outcomes.len() < 2 {
        match events.recv_timeout(ANSWER_BOUND) {
            Ok(Event::Connected(done)) => outcomes.push((done.account_id, done.result)),
            Ok(_) => panic!("an event that is not a sign-in's"),
            Err(e) => panic!("no answer of the sign-in worker: {e}"),
        }
    }
    assert_eq!(outcomes[0].0, first);
    assert!(
        matches!(outcomes[0].1, ConnectResult::Connected { .. }),
        "{:?}",
        outcomes[0].1
    );
    assert_eq!(
        outcomes[1],
        (queued, ConnectResult::Cancelled(ConnectProblem::Superseded))
    );
    assert!(
        browser
            .wait_for_address(Duration::from_millis(300))
            .is_none(),
        "the queued sign-in opened the browser"
    );
    drop(broker);
}

/// Without link workers the stop is as before (R8-75 as R8-82 changed it): the core, with
/// Google attached, hands out the quit's `Supersede` for its sign-in, and the shell drops it
/// with its line, so nothing waits: the stop takes less than `QUIT_SUPERSEDE_WAIT_MS`.
#[test]
fn without_link_workers_a_quit_routes_no_supersede_and_the_stop_does_not_wait() {
    let dir = TempDir::new("google-quit-no-workers");
    let config = config(&dir.data(), false, None);
    let (mut broker, started) = start_google(&config);
    let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
    let mut shell = Shell::new(Vec::new(), plan_of(&config, 0), sender);
    shell.emit(&broker, started).unwrap();
    let _ = owner(
        &mut shell,
        &mut broker,
        "connect-1",
        "connect_google",
        json!({ "account_id": null }),
    );
    assert_eq!(shell.dropped, [CONNECT_DROPPED]);
    shell.quit(&mut broker, now_ms()).unwrap();
    assert_eq!(shell.dropped, [CONNECT_DROPPED, SUPERSEDE_DROPPED]);
    assert!(shell.quit_supersede.is_none());
    let began = Instant::now();
    assert!(shell.stop(&events));
    let took = began.elapsed();
    assert!(
        took < Duration::from_millis(QUIT_SUPERSEDE_WAIT_MS),
        "the stop took {took:?}"
    );
}

/// The wait ends at the earlier of its cap and the stop's deadline (R8-82, point 2 (a)): with no
/// answer routed it does not wait; with a deadline 20 ms away and no answer it ends at that
/// deadline, before the cap; with the worker gone it ends at once (bound: less than
/// `QUIT_SUPERSEDE_WAIT_MS` each). With the worker alive and no answer, a deadline 10 s away and
/// no deadline (off unix) each end at the cap (bounds: at least `QUIT_SUPERSEDE_WAIT_MS`, which
/// `recv_timeout` cannot undershoot, and less than 5 s, which a loaded machine meets).
#[test]
fn the_wait_ends_at_the_stops_deadline_when_that_comes_first() {
    let cap = Duration::from_millis(QUIT_SUPERSEDE_WAIT_MS);
    let began = Instant::now();
    await_quit_supersede(None, Some(after_ms(began, QUIT_WRITE_BOUND_MS)));
    assert!(began.elapsed() < cap, "{:?}", began.elapsed());

    let (answer, answered) = mpsc::channel::<()>();
    let deadline = after_ms(Instant::now(), 20);
    let began = Instant::now();
    await_quit_supersede(Some(&answered), Some(deadline));
    assert!(
        Instant::now() >= deadline,
        "the wait ended before the deadline"
    );
    assert!(began.elapsed() < cap, "{:?}", began.elapsed());

    for deadline in [Some(after_ms(Instant::now(), 10_000)), None] {
        let began = Instant::now();
        await_quit_supersede(Some(&answered), deadline);
        let took = began.elapsed();
        assert!(took >= cap, "{deadline:?}: the wait took {took:?}");
        assert!(
            took < Duration::from_secs(5),
            "{deadline:?}: the wait took {took:?}"
        );
    }

    drop(answer);
    let began = Instant::now();
    await_quit_supersede(Some(&answered), None);
    assert!(began.elapsed() < cap, "{:?}", began.elapsed());
}
