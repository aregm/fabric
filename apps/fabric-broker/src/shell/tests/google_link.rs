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
use crate::google::{build_over, build_with_browser};
use fabric_broker_core::ports::{
    AccountSignal, AccountSignalKind, ConnectProblem, ConnectResult, ProverIdentity, RevokeOutcome,
};
use fabric_desktop_contracts::owner::ProofOutcome;
use fabric_desktop_contracts::scalar::Email;
use fabric_google_calendar::oauth::RecordingBrowser;
use fabric_google_calendar::{MemoryTokenStore, Secret, TokenStore};
use fabric_google_fake::{
    Account, CalendarEntry, Client, Decision, FakeGoogle, Fault, FaultAction,
};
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

/// The rule checker the core of a [`Run`] is told of.
#[derive(Clone, Copy)]
enum Checker {
    /// An Isabelle rule checker, ready ([`google_attachments`]).
    Ready,
    /// The prover of the run's plan, as [`Plan::attachments_with`] gives it.
    OfPlan,
}

/// A run with Google on the fake: the shell with its real workers over the adapter, the core
/// with Google attached and the rule checker of its [`Checker`], and the shell's prover slot
/// read by the test.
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
    /// The configuration, for a restart on the same store.
    config: Config,
    /// The jobs of the start, as [`seen`] tells them.
    started: Vec<Seen>,
    /// The rule checker the core was told of.
    prover: Option<ProverIdentity>,
}

/// A fake with the test's client and one account with a primary calendar.
fn google_fake() -> FakeGoogle {
    let fake = FakeGoogle::start();
    fake.add_client(Client::new(CLIENT_ID, CLIENT_SECRET));
    fake.add_account(Account::new(SUBJECT, EMAIL));
    fake.add_calendar(SUBJECT, CalendarEntry::new(EMAIL, "owner").primary());
    fake
}

/// The test key's configuration with Google on `fake`, the client file of the test's client in
/// `dir`, and the synthetic agent when `synthetic` holds; no Isabelle.
fn fake_config(dir: &TempDir, fake: &FakeGoogle, synthetic: bool) -> Config {
    let client_file = dir.0.join("client.json");
    std::fs::write(
        &client_file,
        serde_json::to_vec(&json!({
            "installed": {"client_id": CLIENT_ID, "client_secret": CLIENT_SECRET}
        }))
        .expect("a JSON value serializes"),
    )
    .expect("the client file is written");
    Config {
        data_dir: dir.data(),
        key_source: KeySource::Test,
        synthetic_agent: synthetic,
        isabelle: None,
        installation: Installation::NotAsked,
        google: Some(GoogleSettings {
            client_file,
            loopback_port: Some(fake.port()),
        }),
    }
}

impl Run {
    /// A run on [`google_fake`] whose browser is `browser`, or the product's browser of the test
    /// key with `None`, and whose core is told of an Isabelle rule checker, ready.
    fn new(label: &str, browser: Option<RecordingBrowser>) -> Run {
        Run::on(
            TempDir::new(label),
            google_fake(),
            browser,
            None,
            Checker::Ready,
            false,
        )
    }

    /// A run on `dir`'s store and `fake`, told of `checker`, with the synthetic agent when
    /// `synthetic` holds. With `browser` the adapter is built over `store`, or a new memory
    /// store, which the run holds; without it, as the product builds it with the test key.
    fn on(
        dir: TempDir,
        fake: FakeGoogle,
        browser: Option<RecordingBrowser>,
        store: Option<MemoryTokenStore>,
        checker: Checker,
        synthetic: bool,
    ) -> Run {
        let config = fake_config(&dir, &fake, synthetic);
        let (google, store) = match browser {
            Some(browser) => {
                let store = store.unwrap_or_default();
                (
                    build_over(&config, Box::new(browser), store.clone()),
                    Some(store),
                )
            }
            None => {
                assert!(store.is_none(), "a store goes with a test browser");
                (
                    crate::google::build(&config)
                        .expect("the adapter is built")
                        .expect("a run with Google"),
                    None,
                )
            }
        };
        // As main does: the workers run before the store opens (R8-84).
        let plan = plan_of(&config, 0);
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let workers = GoogleWorkers::start(google, &sender).expect("the workers start");
        let of_plan = plan.attachments_with(Some(&workers));
        assert_eq!(of_plan.provider, Some(ProviderKind::Google));
        assert_eq!(plan.attachments_with(None).provider, None);
        let attachments = match checker {
            Checker::Ready => google_attachments(),
            Checker::OfPlan => of_plan,
        };
        let prover = attachments.prover.clone();
        let (broker, started) = Broker::start(
            opener(&config),
            fabric_broker_core::Settings::cd_w04(build_label(&config)),
            attachments,
            Box::new(|_, _| None),
            now_ms(),
        )
        .unwrap_or_else(|e| panic!("the broker starts: {e}"));
        let start = seen(&started.jobs);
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
            config,
            started: start,
            prover,
        }
    }

    /// A later start on the same store and fake, as [`Run::on`] makes it: this run's shell
    /// stops, its broker is dropped and its events are let go, so its workers end once they
    /// have nothing left to do. In this process they may still run on, as a killed broker's
    /// would not. A memory store passed again stands for a store that outlives the process,
    /// which with the product is the Keychain; with the test key the product's own store is
    /// empty at every start.
    fn restart(
        self,
        browser: Option<RecordingBrowser>,
        store: Option<MemoryTokenStore>,
        checker: Checker,
    ) -> Run {
        let Run {
            _dir,
            fake,
            broker,
            shell,
            events,
            config,
            ..
        } = self;
        assert!(shell.stop(&events));
        drop(broker);
        drop(events);
        Run::on(_dir, fake, browser, store, checker, config.synthetic_agent)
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

    /// Hands `input` to the core as `turn` hands it over (`broker.handle`, then `settle`), without
    /// the rest of a turn: no pending health or results, no listener state, no agent replies and
    /// no agent tick. The jobs that step handed out, as [`seen`] tells them.
    fn step(&mut self, input: Input) -> Vec<Seen> {
        let output = self.broker.handle(input, now_ms());
        let jobs = seen(&output.jobs);
        self.shell
            .settle(&mut self.broker, output, now_ms())
            .unwrap();
        jobs
    }

    /// [`Run::step`] with the input of `event`.
    fn step_event(&mut self, event: Event) -> Vec<Seen> {
        let input = self.shell.input(&self.broker, event).expect("an input");
        self.step(input)
    }

    /// One owner frame through [`Run::step`]; its result and the jobs of its step.
    fn owner_step(&mut self, method: &str, params: Value) -> (Value, Vec<Seen>) {
        self.sent += 1;
        let id = format!("owner-{}", self.sent);
        let line = fabric_desktop_contracts::canonical(&json!({
            "protocol": "fabric-desktop/1", "id": id, "method": method, "params": params
        }));
        let jobs = self.step(Input::OwnerLine(line.into_bytes()));
        let response = self
            .shell
            .stdout_mut()
            .split(|b| *b == b'\n')
            .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
            .find(|v| v["id"] == json!(id))
            .unwrap_or_else(|| panic!("no response to {method}"));
        assert!(response.get("error").is_none(), "{response}");
        (response["result"].clone(), jobs)
    }

    /// `disconnect_google` of `account_id` at its revision; the jobs of its step.
    fn disconnect(&mut self, account_id: &Id, revoke: bool) -> Vec<Seen> {
        let revision = self.entry("accounts", account_id)["revision"].clone();
        self.owner_step(
            "disconnect_google",
            json!({"account_id": account_id.as_str(), "expected_revision": revision,
                   "revoke_provider_token": revoke}),
        )
        .1
    }

    /// `connect_google` of the known account `account_id`; the jobs of its step.
    fn reconnect(&mut self, account_id: &Id) -> Vec<Seen> {
        let (answer, jobs) = self.owner_step(
            "connect_google",
            json!({ "account_id": account_id.as_str() }),
        );
        assert_eq!(answer["account"]["account_id"], json!(account_id.as_str()));
        jobs
    }

    /// The next proof job is the list proof of `account_id`; the scripted system proof permits
    /// it. The job.
    fn permit_list(&mut self, account_id: &Id) -> SystemProofJob {
        let ProverJob::System(job) = self
            .proofs
            .recv_timeout(ANSWER_BOUND)
            .expect("the list's proof")
        else {
            panic!("not a system proof");
        };
        assert!(
            matches!(
                &job.action,
                fabric_storage::SystemAction::ListCalendars { account_id: listed } if listed == account_id
            ),
            "{:?}",
            job.action
        );
        self.shell
            .turn(
                &mut self.broker,
                Input::SystemProofDone(system_permit(&job)),
                now_ms(),
            )
            .unwrap();
        *job
    }

    /// Feeds the workers' events until none comes for 300 ms.
    fn drain(&mut self) {
        while let Ok(event) = self.events.recv_timeout(Duration::from_millis(300)) {
            self.feed(event);
        }
    }

    /// The token the memory store holds for `account_id`, as text.
    fn token(&self, account_id: &Id) -> Option<String> {
        self.store
            .as_ref()
            .expect("the test's store")
            .read(account_id)
            .expect("a read")
            .map(|token| token.expose().to_owned())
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

/// README section 7 of the contract (R8-85): the broker reports `google_calendar` exactly when
/// it runs with Google Calendar as its provider. A run built as `main` builds it (the adapter
/// as the product builds it with the test key, its workers started before the store opens, and
/// the core told of the attachments `Plan::attachments_with` gives with those workers) answers
/// `hello` with that one name. The core's own test
/// (`hello_lists_the_google_calendar_exactly_with_the_google_provider`) compares the name with
/// the contract's fixture; the built binary without Google lists nothing
/// (`hello_reports_the_limits_of_the_contract` in `tests/process.rs`).
#[test]
fn a_run_with_google_built_as_main_builds_it_lists_google_calendar_in_hello() {
    let mut run = Run::on(
        TempDir::new("google-hello"),
        google_fake(),
        None,
        None,
        Checker::OfPlan,
        false,
    );
    let answer = run.owner(
        "hello",
        json!({
            "client": { "name": "test", "build": "1" },
            "schema_version": fabric_desktop_contracts::SCHEMA_VERSION
        }),
    );
    assert_eq!(answer["capabilities"], json!(["google_calendar"]));
    run.stop();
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
/// flow, with `ended` true. Once the first outcome is read, the second sign-in starts. Its
/// `Connect`s and `Supersede`s are built in the test and routed by hand, not handed out by the
/// core, which knows none of these flows: a state the core never makes.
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
/// the test takes both, then asserts each. Its `Connect` and `Unlink` are built in the test and
/// routed by hand, not handed out by the core: a state the core never makes.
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
/// ended: the token the sign-in wrote is gone, which a `Forget` taken first would have left. Its
/// `Connect` and `Forget` are built in the test and routed by hand, not handed out by the core: a
/// state the core never makes.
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
/// outcome is read, the `Forget` runs. Its `Connect`s and `Forget` are built in the test and routed
/// by hand, not handed out by the core: a state the core never makes.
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
/// at its answer (the stop's inner form says `Answered`, not a wait that ran to its cap or
/// deadline); the sign-in ends `Cancelled(Superseded)`. The quit's `Supersede` is never
/// answered on the main channel, while one that is not the quit's, routed before the quit, is.
/// The main channel is kept drained: the test read every event before the quit, and the
/// sign-in's outcome is the one event that follows. The value depends on the unlink worker
/// answering within the cap: on a machine so loaded that the worker wakes later than that, the
/// wait ends with no answer and the test fails with no fault in the code. Asserting the value
/// does not remove that dependence; it no longer counts the stop's other work. The time bound,
/// `QUIT_WRITE_BOUND_MS` plus 1 s (the stop's own deadline plus a margin for a loaded machine),
/// only shows that the stop does not hang. The `Supersede` routed before the quit is built in
/// the test for a flow the core does not know, not handed out by the core: a state the core
/// never makes.
#[test]
fn a_quit_during_a_sign_in_has_its_supersede_answered_off_the_main_channel() {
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
    assert_eq!(shell.stop_waited(&events), (true, SupersedeWait::Answered));
    let took = began.elapsed();
    assert!(
        took <= Duration::from_millis(QUIT_WRITE_BOUND_MS) + Duration::from_secs(1),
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

/// D.8.6: a blocked unlink worker ends the quit's wait with no answer (R8-75 as R8-82 changed
/// it). Before the quit, `QUEUED_EVENTS + 1` supersedes that are not the quit's go to the unlink
/// worker and nobody reads the main channel: their answers fill it and the worker blocks on the
/// last send, so it cannot take the quit's job. The stop's inner form says `Ended`: the wait ran
/// to the earlier of its cap and the stop's deadline, and the stop went on. Bounds a loaded
/// machine meets: at least `QUIT_SUPERSEDE_WAIT_MS`, since either the cap ran, which begins
/// when the wait begins, after the stop began, or the stop's deadline did, which begins when the
/// stop begins and is longer than the cap; and at most `QUIT_WRITE_BOUND_MS` plus 1 s, which
/// only shows that the stop does not hang. That the wait ends at its cap, from below at 250 ms
/// and from above only at 1 s, is shown where the cap can be told from a deadline, in
/// `the_wait_says_how_it_ended_at_its_answer_drop_cap_or_deadline`; the constant itself is
/// pinned there at 250 ms. Once the test reads, the
/// worker answers those supersedes on the main channel, then takes the quit's job, which ends
/// the sign-in; the quit's own answer never reaches the main channel. The supersedes routed
/// before the quit are built in the test for a flow the core does not know, not handed out by
/// the core: a state the core never makes.
#[test]
fn a_blocked_unlink_worker_ends_the_quits_wait_with_no_answer() {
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
    assert_eq!(shell.stop_waited(&events), (true, SupersedeWait::Ended));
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
/// sets the mark again. The queued `Connect` is built in the test and routed by hand, for an
/// account the core does not know: a state the core never makes.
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
/// sets the mark; no `Supersede` was routed, so nothing waits: the stop's inner form says
/// `NoneRouted`. The time bound, the stop's own deadline plus 1 s, only shows that the stop does
/// not hang. The sign-in under way goes on;
/// once the person allows it, it ends, and the `Connect` queued behind it is answered
/// `Cancelled(Superseded)` by the mark and opens no browser. Both `Connect`s are built in the
/// test and routed by hand, for accounts the core does not know: a state the core never makes.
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
    assert_eq!(
        shell.stop_waited(&events),
        (true, SupersedeWait::NoneRouted)
    );
    let took = began.elapsed();
    assert!(
        took <= Duration::from_millis(QUIT_WRITE_BOUND_MS) + Duration::from_secs(1),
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
/// with its line before it would give it an answer channel, so the shell holds none and nothing
/// waits: the stop's inner form says `NoneRouted`, not `Dropped`. The time bound, the stop's own
/// deadline plus 1 s, only shows that the stop does not hang.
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
    assert_eq!(
        shell.stop_waited(&events),
        (true, SupersedeWait::NoneRouted)
    );
    let took = began.elapsed();
    assert!(
        took <= Duration::from_millis(QUIT_WRITE_BOUND_MS) + Duration::from_secs(1),
        "the stop took {took:?}"
    );
}

/// The wait ends at the earlier of its cap and the stop's deadline (R8-82, point 2 (a)), and
/// says how it ended. With no answer routed it does not wait (`NoneRouted`). With the answer
/// sent it ends at once (`Answered`). With a deadline 20 ms away and no answer it ends at that
/// deadline, before the cap (`Ended`). With the worker gone it ends at once (`Dropped`). Each
/// of those is bounded by less than `QUIT_SUPERSEDE_WAIT_MS`. With the worker alive and no
/// answer, a deadline 10 s away and no deadline (off unix) each end at the cap (`Ended`;
/// bounds: at least `QUIT_SUPERSEDE_WAIT_MS`, which `recv_timeout` cannot undershoot, and less
/// than 1 s, which a loaded machine meets and which is long before the deadline 10 s away).
/// So the cap is bounded from below at 250 ms and from above only at 1 s: a cap computed
/// anywhere from 250 ms to 1 s would still pass. The constant itself is pinned at 250 ms.
#[test]
fn the_wait_says_how_it_ended_at_its_answer_drop_cap_or_deadline() {
    assert_eq!(QUIT_SUPERSEDE_WAIT_MS, 250);
    let cap = Duration::from_millis(QUIT_SUPERSEDE_WAIT_MS);
    let began = Instant::now();
    assert_eq!(
        await_quit_supersede(None, Some(after_ms(began, QUIT_WRITE_BOUND_MS))),
        SupersedeWait::NoneRouted
    );
    assert!(began.elapsed() < cap, "{:?}", began.elapsed());

    let (answer, answered) = mpsc::channel::<()>();
    answer.send(()).expect("the answer is sent");
    let began = Instant::now();
    assert_eq!(
        await_quit_supersede(Some(&answered), Some(after_ms(began, 10_000))),
        SupersedeWait::Answered
    );
    assert!(began.elapsed() < cap, "{:?}", began.elapsed());

    let deadline = after_ms(Instant::now(), 20);
    let began = Instant::now();
    assert_eq!(
        await_quit_supersede(Some(&answered), Some(deadline)),
        SupersedeWait::Ended
    );
    assert!(
        Instant::now() >= deadline,
        "the wait ended before the deadline"
    );
    assert!(began.elapsed() < cap, "{:?}", began.elapsed());

    for deadline in [Some(after_ms(Instant::now(), 10_000)), None] {
        let began = Instant::now();
        assert_eq!(
            await_quit_supersede(Some(&answered), deadline),
            SupersedeWait::Ended,
            "{deadline:?}"
        );
        let took = began.elapsed();
        assert!(took >= cap, "{deadline:?}: the wait took {took:?}");
        assert!(
            took < Duration::from_secs(1),
            "{deadline:?}: the wait took {took:?}"
        );
    }

    drop(answer);
    let began = Instant::now();
    assert_eq!(
        await_quit_supersede(Some(&answered), None),
        SupersedeWait::Dropped
    );
    assert!(began.elapsed() < cap, "{:?}", began.elapsed());
}

/// R8-85: a link worker whose thread ended during the run. The shell never builds such
/// `LinkWorkers` by itself: the test puts queues whose receivers are gone in place of the
/// workers, as after a worker's thread panicked; no worker runs. Each of `Connect`,
/// `Supersede`, `Forget` and `Unlink`, built in the test and routed by hand (a state the core
/// never makes), is dropped with its worker's fixed line, and nothing else changes: no event
/// on the main channel, no pending result, nothing handed to a prover, and nothing on stdout.
/// The test does not read stderr: the line is seen where the shell records it. The run goes
/// on. After the quit, a `Connect` and a `Supersede` routed to those workers each write their
/// line too. The `Supersede` routed after the quit is taken as the quit's: it carries the
/// stop's answer channel, and its answer's sender is dropped with the failed send. The stop's
/// inner form says `Dropped`: the job was dropped without an answer, so the wait did not run
/// to its cap or the deadline.
#[test]
fn a_job_for_a_link_worker_that_ended_is_dropped_with_its_line() {
    let dir = TempDir::new("google-worker-ended");
    let config = config(&dir.data(), false, None);
    let (mut broker, _) = start_google(&config);
    let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
    let mut shell = Shell::new(Vec::new(), plan_of(&config, 0), sender);
    let (sign_in, _) = mpsc::channel::<SignInJob>();
    let (unlink, _) = mpsc::channel::<UnlinkJob>();
    shell.link = Some(LinkWorkers {
        sign_in,
        unlink,
        quit: fabric_google_calendar::QuitMark::default(),
    });
    let account_id = Id::new("account-ended").expect("an id");
    let sign_in_line =
        "fabric-broker: the sign-in worker has stopped; a job sent to it is not carried out";
    let unlink_line =
        "fabric-broker: the unlink worker has stopped; a job sent to it is not carried out";
    shell.route(
        &broker,
        vec![
            connect_order(&account_id),
            Job::Supersede(flow(&account_id, 1)),
            Job::Forget(account_id.clone()),
            Job::Unlink(UnlinkOrder {
                unlink_id: 51,
                account_id: account_id.clone(),
                revoke: true,
                supersede: Some(1),
            }),
        ],
    );
    assert_eq!(
        shell.dropped,
        [sign_in_line, unlink_line, sign_in_line, unlink_line]
    );
    assert!(events.try_recv().is_err(), "a dropped job was answered");
    assert!(shell.pending_results.is_empty());
    assert!(shell.pending_system_results.is_empty());
    assert!(shell.handed.is_empty());
    assert!(shell.stdout_mut().is_empty(), "a frame was written");

    shell.quit(&mut broker, now_ms()).unwrap();
    shell.route(
        &broker,
        vec![
            connect_order(&account_id),
            Job::Supersede(flow(&account_id, 1)),
        ],
    );
    assert_eq!(
        shell.dropped,
        [
            sign_in_line,
            unlink_line,
            sign_in_line,
            unlink_line,
            sign_in_line,
            unlink_line
        ]
    );
    assert!(
        shell.quit_supersede.is_some(),
        "no Supersede was the quit's"
    );
    assert_eq!(shell.stop_waited(&events), (true, SupersedeWait::Dropped));
}

/// One job of a step's output, as the tests compare them.
#[derive(Debug, PartialEq)]
enum Seen {
    /// A `Connect`: its account and generation.
    Connect(Id, u64),
    /// A `Supersede`.
    Supersede(FlowName),
    /// A `Forget`: its account.
    Forget(Id),
    /// An `Unlink`.
    Unlink(UnlinkOrder),
    /// A list order: its account.
    List(Id),
    /// A proof job, an agent's or a system's.
    Proof,
    /// Any other provider order.
    Order,
}

/// The jobs `jobs` as [`Seen`] tells them, in their order.
fn seen(jobs: &[Job]) -> Vec<Seen> {
    jobs.iter()
        .map(|job| match job {
            Job::Connect(order) => Seen::Connect(order.account_id.clone(), order.generation),
            Job::Supersede(flow) => Seen::Supersede(flow.clone()),
            Job::Forget(account_id) => Seen::Forget(account_id.clone()),
            Job::Unlink(order) => Seen::Unlink(order.clone()),
            Job::List(order) => Seen::List(order.account_id.clone()),
            Job::Prove(_) | Job::ProveSystem(_) => Seen::Proof,
            Job::Dispatch(_) | Job::Observe(_) | Job::Read(_) | Job::Reconcile(_) => Seen::Order,
        })
        .collect()
}

/// Whether `jobs` holds a job of the account link: a `Connect`, a `Supersede`, a `Forget` or an
/// `Unlink`.
fn any_link_job(jobs: &[Seen]) -> bool {
    jobs.iter().any(|job| {
        matches!(
            job,
            Seen::Connect(..) | Seen::Supersede(_) | Seen::Forget(_) | Seen::Unlink(_)
        )
    })
}

/// The `Unlink`s among `jobs`.
fn unlinks(jobs: &[Seen]) -> Vec<&UnlinkOrder> {
    jobs.iter()
        .filter_map(|job| match job {
            Seen::Unlink(order) => Some(order),
            _ => None,
        })
        .collect()
}

/// A fault that delays the answer of the next revocation by `ms` milliseconds. The fake
/// revokes when the request comes; only its answer waits.
fn late_revocation(ms: u64) -> Fault {
    Fault::on(
        "POST",
        "/revoke",
        FaultAction::Delay(Duration::from_millis(ms)),
    )
}

/// R8-80 as R8-82 overruled it, the row of E.1.2 for Google with no rule checker: the core is
/// told of the plan's prover, which for the test key with Google, no Isabelle and no synthetic
/// agent is none, as `main` tells it. `connect_google` and the sign-in end `connected`; no
/// system proof is asked for and no list starts; `refresh_calendars` is answered with success
/// and starts nothing; the account's entry is `connected` with no calendar, and health says the
/// prover is `unavailable` with the problem `not_configured`. A later start on the same store
/// and the same memory token store, told of an Isabelle rule checker that is ready, asks for
/// the account's list; the scripted system proof permits it, and the calendars are recorded.
/// The memory store held across the restart stands for a store that outlives the process,
/// which with the product is the Keychain; with the test key the product's own store is empty
/// at every start. The row of E.1.2 for a Keychain key source with Google and no rule checker
/// is the same state of the core: the key source changes only the token store and the browser,
/// and the core never sees the key source. This test may not use that key source, since it
/// would build the Keychain store and the system browser, which no test builds.
#[test]
fn a_run_with_google_and_no_rule_checker_signs_in_and_lists_only_at_a_start_with_one() {
    let browser = RecordingBrowser::new();
    let store = MemoryTokenStore::new();
    let mut run = Run::on(
        TempDir::new("google-no-checker"),
        google_fake(),
        Some(browser.clone()),
        Some(store.clone()),
        Checker::OfPlan,
        false,
    );
    assert!(run.prover.is_none(), "the plan attached a prover");
    assert!(run.started.is_empty(), "{:?}", run.started);
    let account_id = run.signed_in(&browser);
    let account = run.entry("accounts", &account_id);
    assert_eq!(account["state"], json!("connected"), "{account}");
    assert_eq!(account["calendars"], json!([]), "{account}");
    assert!(run.proofs.try_recv().is_err(), "a proof was asked for");
    let (_, jobs) = run.owner_step(
        "refresh_calendars",
        json!({ "account_id": account_id.as_str() }),
    );
    assert!(jobs.is_empty(), "{jobs:?}");
    assert!(
        run.events.recv_timeout(Duration::from_millis(300)).is_err(),
        "a worker answered"
    );
    assert!(run.proofs.try_recv().is_err(), "a proof was asked for");
    assert!(
        run.fake.log().calendar().is_empty(),
        "a list reached the fake"
    );
    let snapshot = run.owner("get_snapshot", json!({}));
    let health = &snapshot["health"];
    assert_eq!(
        (&health["prover"], &health["prover_problem"]),
        (&json!("unavailable"), &json!("not_configured")),
        "{health}"
    );
    assert_eq!(run.entry("accounts", &account_id)["calendars"], json!([]));
    assert_eq!(store.len(), 1);

    let mut run = run.restart(Some(browser), Some(store.clone()), Checker::Ready);
    assert!(unlinks(&run.started).is_empty(), "{:?}", run.started);
    let _ = run.permit_list(&account_id);
    run.feed_until(|e| matches!(e, Event::Listed(_)));
    let account = run.entry("accounts", &account_id);
    assert_eq!(account["state"], json!("connected"), "{account}");
    assert_eq!(
        account["calendars"].as_array().expect("calendars").len(),
        1,
        "{account}"
    );
    assert_eq!(run.fake.log().calendar().len(), 1);
    run.stop();
}

/// Row 8 of E.1.2 with the built-in agent (R8-82, from the critic): the test key, no rule
/// checker, Google on the fake, and the synthetic agent, whose seed makes an account of its
/// own, so the core is told of the synthetic classifier, as the plan of that configuration
/// says. Once the owner subscribed and a tick ran, the seeded account is `connected` beside an
/// attached Google, has no provider account, and is not listed: no list proof names it and no
/// list reaches the fake. At a later start with Google, where the seeded account exists from
/// the start, no list proof names it either. That start hands out no `Unlink` for it; since the
/// seeded account is `connected`, a start has none for it by R8-58 anyway, so the test claims
/// no more than that. The budget of the owner's records counts the provider accounts
/// (`owner_state_bytes` in the core, which the shell cannot read): the store holds no provider
/// account of the seeded account, so it is not counted. The built-in agent itself is counted,
/// as every agent is. With the plan's own prover, the synthetic classifier, the core asks no
/// list proof for any account, so those two phases cannot see a list proof that names the
/// seeded account. A third start on the same store, told of a rule checker that is ready,
/// signs one Google account in through the shell: list proofs are asked for, and all of them
/// name the Google account. The seeded account has no provider account, so the core does not
/// want its list (the recovery at start and the connect want only accounts with a provider
/// account), and would not keep it if it did (`lists_due` drops an account without one). So
/// no single wrong change of the core makes this phase fail: it fails only if the core both
/// wanted the list of an account with no provider account and dropped that check.
#[test]
fn the_built_in_agents_account_beside_google_is_not_listed_or_counted() {
    let mut run = Run::on(
        TempDir::new("google-built-in-agent"),
        google_fake(),
        None,
        None,
        Checker::OfPlan,
        true,
    );
    let seeded = Id::new(crate::synthetic::ACCOUNT_ID).expect("an id");
    let snapshot = run.owner("get_snapshot", json!({}));
    let cursor = snapshot["cursor"].clone();
    let _ = run.owner("subscribe", json!({ "cursor": cursor }));
    run.shell
        .turn(&mut run.broker, Input::Tick, now_ms())
        .unwrap();
    let account = run.entry("accounts", &seeded);
    assert_eq!(account["state"], json!("connected"), "{account}");
    let snapshot = run.owner("get_snapshot", json!({}));
    assert_eq!(snapshot["provider_accounts"], json!([]), "{snapshot}");
    no_list_proof(&run.proofs);
    assert!(run.fake.log().is_empty(), "the fake was asked");

    let run = run.restart(None, None, Checker::OfPlan);
    assert!(unlinks(&run.started).is_empty(), "{:?}", run.started);
    no_list_proof(&run.proofs);
    assert!(run.fake.log().is_empty(), "the fake was asked");
    let Run {
        broker,
        shell,
        events,
        config,
        _dir,
        fake,
        ..
    } = run;
    assert!(shell.stop(&events));
    drop(broker);
    let now = i64::try_from(now_ms()).expect("the time fits i64");
    let store = (opener(&config))(now).expect("the store opens");
    let (provider_accounts, account) = store
        .read(|r| Ok((r.provider_accounts()?, r.account(&seeded)?)))
        .expect("the store reads");
    assert!(account.is_some(), "the seeded account is not stored");
    assert!(provider_accounts.is_empty(), "a provider account is stored");
    drop(store);

    let browser = RecordingBrowser::new();
    let mut run = Run::on(
        _dir,
        fake,
        Some(browser.clone()),
        None,
        Checker::Ready,
        true,
    );
    let account_id = run.signed_in(&browser);
    let mut listed = Vec::new();
    while let Ok(job) = run.proofs.try_recv() {
        if let ProverJob::System(job) = job
            && let fabric_storage::SystemAction::ListCalendars { account_id } = &job.action
        {
            listed.push(account_id.clone());
        }
    }
    assert!(!listed.is_empty(), "no list proof was asked for");
    assert!(
        !listed.contains(&seeded),
        "a list proof names the seeded account"
    );
    assert!(
        listed.iter().all(|listed| *listed == account_id),
        "{listed:?}"
    );
    run.stop();
}

/// No proof job waiting on `proofs` is a list proof.
fn no_list_proof(proofs: &Receiver<ProverJob>) {
    while let Ok(job) = proofs.try_recv() {
        if let ProverJob::System(job) = job {
            assert!(
                !matches!(
                    &job.action,
                    fabric_storage::SystemAction::ListCalendars { .. }
                ),
                "{:?}",
                job.action
            );
        }
    }
}

/// R8-64, R8-66 (W05 3.8): a refresh answered `invalid_grant` leaves no token. In one run the
/// account signs in, and its list is answered 401 for the access token the sign-in cached, so
/// the adapter drops that cached token (a 401 is answered as transient, with no retry). The
/// owner's `refresh_calendars` asks for the list again; the adapter refreshes, and the fake
/// answers the refresh `invalid_grant`. Before the list's answer is fed to the core, the
/// memory store holds no token: the adapter deleted it before it signalled. The answer carries
/// `AuthLost`; the account becomes `reauthentication_required`; that step and the tick after it
/// hand out no job of the account link: no job follows an applied `AuthLost`.
#[test]
fn a_refresh_answered_invalid_grant_leaves_no_token_and_no_job_follows() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-invalid-grant", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    let store = run.store.clone().expect("the test's store");
    assert!(run.token(&account_id).is_some());
    let expired = run.fake.arm(Fault::on(
        "GET",
        "/calendar/v3/users/me/calendarList",
        FaultAction::ExpiredAccessToken,
    ));
    let _ = run.permit_list(&account_id);
    run.feed_until(|e| matches!(e, Event::Listed(_)));
    assert_eq!(expired.fired(), 1);
    assert!(run.token(&account_id).is_some());
    let refused = run
        .fake
        .arm(Fault::token(FaultAction::invalid_grant()).grant_type("refresh_token"));
    let _ = run.owner(
        "refresh_calendars",
        json!({ "account_id": account_id.as_str() }),
    );
    let _ = run.permit_list(&account_id);
    let event = run.next_event();
    let Event::Listed(done) = &event else {
        panic!("not the list's answer");
    };
    assert!(
        matches!(
            done.account_signal,
            Some(AccountSignal {
                kind: AccountSignalKind::AuthLost(_),
                ..
            })
        ),
        "{:?}",
        done.account_signal
    );
    assert!(
        store.read(&account_id).expect("a read").is_none(),
        "the token was still stored when the signal came"
    );
    let jobs = run.step_event(event);
    assert!(!any_link_job(&jobs), "{jobs:?}");
    let jobs = run.step(Input::Tick);
    assert!(!any_link_job(&jobs), "{jobs:?}");
    assert_eq!((expired.fired(), refused.fired()), (1, 1));
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("reauthentication_required")
    );
    assert!(store.is_empty());
    run.stop();
}

/// R8-64, R8-66 (W05 6.10): a Calendar call answered 403 `insufficientPermissions` leaves the
/// token until the next start. The account's list is
/// answered so; the account becomes `reauthentication_required`, its step hands out no job of
/// the account link, and the memory store still holds its token. A later start on the same
/// store and memory token store, with Google attached, hands out an `Unlink` without a
/// revocation for it, since it is not connected; its answer comes, the fake saw no revocation,
/// and the store is empty. The memory store held across the restart stands for a store that
/// outlives the process, which with the product is the Keychain; with the test key the
/// product's own store is empty at every start.
#[test]
fn a_call_answered_403_insufficient_permissions_keeps_the_token_until_the_next_start() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-insufficient", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    let store = run.store.clone().expect("the test's store");
    let refused = run.fake.arm(Fault::on(
        "GET",
        "/calendar/v3/users/me/calendarList",
        FaultAction::error(403, "insufficientPermissions"),
    ));
    run.permit_list(&account_id);
    let event = run.next_event();
    assert!(matches!(event, Event::Listed(_)), "not the list's answer");
    let jobs = run.step_event(event);
    assert!(!any_link_job(&jobs), "{jobs:?}");
    assert_eq!(refused.fired(), 1);
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("reauthentication_required")
    );
    assert!(store.read(&account_id).expect("a read").is_some());

    let mut run = run.restart(Some(browser), Some(store.clone()), Checker::Ready);
    let started = unlinks(&run.started);
    assert_eq!(started.len(), 1, "{:?}", run.started);
    assert_eq!(started[0].account_id, account_id);
    assert!(!started[0].revoke);
    run.feed_until(|e| matches!(e, Event::Unlinked(..)));
    assert!(run.fake.log().revocations().is_empty());
    assert!(store.is_empty());
    run.stop();
}

/// R8-78, R8-65 (c): the unlink worker answers with the memory token store when the
/// revocation's connection is closed unanswered. The test routes an `Unlink` with a revocation
/// itself; the fake holds the revocation for 500 ms and then closes the connection without an
/// answer. The `Unlink` is answered `not_confirmed` with its id and account, at least 500 ms and
/// at most 10 s after it was routed, and the token is forgotten. The adapter's own bound is not
/// reached here: a closed connection ends the request before it. The `Unlink` is built in the test
/// and routed by hand, of an account the core still holds connected: a state the core never makes.
#[test]
fn an_unlink_whose_revocation_is_closed_unanswered_answers_not_confirmed_and_forgets() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-unlink-closed", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    run.drain();
    let _ = run.fake.arm(
        Fault::on(
            "POST",
            "/revoke",
            FaultAction::Delay(Duration::from_millis(500)),
        )
        .and(FaultAction::CloseWithoutApplying),
    );
    let began = Instant::now();
    run.shell.route(
        &run.broker,
        vec![Job::Unlink(UnlinkOrder {
            unlink_id: 31,
            account_id: account_id.clone(),
            revoke: true,
            supersede: None,
        })],
    );
    let Event::Unlinked(unlink_id, account, outcome) = run.next_event() else {
        panic!("not the unlink's answer");
    };
    let took = began.elapsed();
    assert_eq!(
        (unlink_id, *account, outcome),
        (31, account_id.clone(), Some(RevokeOutcome::NotConfirmed))
    );
    assert!(took >= Duration::from_millis(500), "it took {took:?}");
    assert!(took <= Duration::from_secs(10), "it took {took:?}");
    assert!(run.token(&account_id).is_none());
    let revocations = run.fake.log().revocations();
    assert_eq!(revocations.len(), 1);
    assert_eq!(revocations.entries()[0].answered, None);
    run.stop();
}

/// The adapter's bound on one revocation (`REVOKE_MS` in `GoogleLink::unlink`, 30 s).
const REVOKE_BOUND: Duration = Duration::from_secs(30);

/// R8-78, R8-65 (c): the unlink worker always answers within the adapter's own bound with the
/// memory token store. The fake accepts the revocation and neither answers nor closes the
/// connection for 120 s. The `Unlink` with a revocation, routed by the test, is answered
/// `not_confirmed` with its id and account when the adapter's bound passes: at least 29 s after
/// it was routed and at most 50 s, which a loaded machine meets; the token is forgotten. This test
/// waits about 30 s of wall-clock time: the bound is the adapter's constant, which the test
/// wiring cannot shorten, and a bound shorter than the hang is what must be shown. Dropping the
/// fake at the end wakes its held answer. The `Unlink` is built in the test and routed by hand, of
/// an account the core still holds connected: a state the core never makes.
#[test]
fn an_unlink_whose_revocation_never_answers_answers_not_confirmed_at_the_adapters_bound() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-unlink-bound", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    run.drain();
    let _ = run.fake.arm(late_revocation(120_000));
    let began = Instant::now();
    run.shell.route(
        &run.broker,
        vec![Job::Unlink(UnlinkOrder {
            unlink_id: 32,
            account_id: account_id.clone(),
            revoke: true,
            supersede: None,
        })],
    );
    let answer = run
        .events
        .recv_timeout(REVOKE_BOUND * 2)
        .unwrap_or_else(|e| panic!("the unlink was not answered: {e}"));
    let took = began.elapsed();
    let Event::Unlinked(unlink_id, account, outcome) = answer else {
        panic!("not the unlink's answer");
    };
    assert_eq!(
        (unlink_id, *account, outcome),
        (32, account_id.clone(), Some(RevokeOutcome::NotConfirmed))
    );
    assert!(
        took >= REVOKE_BOUND - Duration::from_secs(1),
        "it took {took:?}"
    );
    assert!(
        took <= REVOKE_BOUND + Duration::from_secs(20),
        "it took {took:?}"
    );
    assert!(run.token(&account_id).is_none());
    let revocations = run.fake.log().revocations();
    assert_eq!(revocations.len(), 1);
    assert_eq!(revocations.entries()[0].answered, Some(200));
    run.stop();
}

/// R8-72: one access cache for the provider and the unlink. The account signs in, and its list
/// uses the access token the sign-in cached: the fake saw no refresh, which a provider over a
/// cache of its own would have needed. A disconnect without a revocation unlinks the account,
/// so that access token stays good at the fake. A list order the test then routes for the
/// account, with the first list's proof, reaches no Calendar endpoint and is answered with
/// `AuthLost`: the unlink dropped the provider's cached access token, and the store has none.
/// The account signs in again, and its next list carries the new sign-in's access token, not
/// the first: a provider over a cache of its own would have kept the token it refreshed. The
/// fake saw two code exchanges and no refresh. The list order after the unlink is built in the test
/// with a proof the core never gave, and routed by hand: a state the core never makes.
#[test]
fn an_unlink_drops_the_providers_access_token_so_a_new_sign_in_never_uses_it() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-one-cache", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    let proved = run.permit_list(&account_id);
    run.feed_until(|e| matches!(e, Event::Listed(_)));
    let _ = run.disconnect(&account_id, false);
    run.feed_until(|e| matches!(e, Event::Unlinked(..)));
    assert!(run.token(&account_id).is_none());
    run.shell.route(
        &run.broker,
        vec![Job::List(fabric_broker_core::ports::ListOrder {
            order_id: 9_001,
            account_id: account_id.clone(),
            proof: fabric_broker_core::ports::OrderProof::System {
                proof_id: Id::new("sysproof-of-the-test").expect("an id"),
                action_digest: proved.action_digest.clone(),
            },
            deadline_ms: now_ms() + 30_000,
        })],
    );
    let Event::Listed(after) = run.next_event() else {
        panic!("not the routed list's answer");
    };
    assert_eq!(after.order_id, 9_001);
    assert!(
        matches!(
            after.account_signal,
            Some(AccountSignal {
                kind: AccountSignalKind::AuthLost(_),
                ..
            })
        ),
        "{:?}",
        after.account_signal
    );
    assert_eq!(
        run.fake
            .log()
            .path_prefix("/calendar/v3/users/me/calendarList")
            .len(),
        1,
        "the routed list reached the fake"
    );
    let _ = run.reconnect(&account_id);
    let address = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the sign-in opened the browser");
    run.allow(&address);
    run.feed_until(|e| matches!(e, Event::Connected(_)));
    let _ = run.permit_list(&account_id);
    run.feed_until(|e| matches!(e, Event::Listed(_)));
    let log = run.fake.log();
    let lists = log.path_prefix("/calendar/v3/users/me/calendarList");
    assert_eq!(lists.len(), 2);
    let bearer = |i: usize| {
        lists.entries()[i]
            .header("authorization")
            .expect("a bearer token")
            .to_owned()
    };
    assert_ne!(bearer(0), bearer(1), "the old access token was used");
    let tokens = log.token_requests();
    assert_eq!(tokens.len(), 2);
    assert!(
        tokens
            .iter()
            .all(|t| t.form_value("grant_type") == Some("authorization_code")),
        "a refresh was asked for"
    );
    run.stop();
}

/// D.8.6, R8-73 (the order inside an `Unlink`): `disconnect_google` during the account's own
/// reconnect is one `Unlink` job, with the revocation and the reconnect's generation to
/// supersede. The fake holds the revocation's answer for 2 s. The test waits until the fake's
/// log holds the revocation's request, which the fake logs when it arrives, before it holds the
/// answer: the unlink worker is then inside the revocation. Only then does the person allow the
/// reconnect. The reconnect ends `Cancelled(Superseded)` and never `Connected`, with no code
/// exchange at the fake, so the supersede came before the revocation; a supersede after the
/// revocation would have let the consent finish during those 2 s. The revocation is `revoked`
/// with one request, which a forget before it would have left without a token to send. No step
/// of those answers handed out a `Forget`, and the store is empty after, so the unlink's forget
/// came. The drop of the cached access token is not shown here.
#[test]
fn a_disconnect_is_one_unlink_job_supersede_then_drop_then_revoke_then_forget() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-unlink-order", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    run.drain();
    let jobs = run.reconnect(&account_id);
    assert!(
        jobs.contains(&Seen::Connect(account_id.clone(), 2)),
        "{jobs:?}"
    );
    let address = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the reconnect opened the browser");
    let _ = run.fake.arm(late_revocation(2_000));
    let jobs = run.disconnect(&account_id, true);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    let Seen::Unlink(order) = &jobs[0] else {
        panic!("not an Unlink: {jobs:?}");
    };
    assert_eq!(
        (&order.account_id, order.revoke, order.supersede),
        (&account_id, true, Some(2))
    );
    let began = Instant::now();
    while run.fake.log().revocations().is_empty() {
        assert!(
            began.elapsed() < ANSWER_BOUND,
            "the unlink worker sent no revocation within {ANSWER_BOUND:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
    run.allow(&address);
    let mut reconnect = None;
    let mut unlinked = None;
    let mut forgets = Vec::new();
    while reconnect.is_none() || unlinked.is_none() {
        let event = run.next_event();
        match &event {
            Event::Connected(done) if done.generation == 2 => {
                reconnect = Some(done.result.clone());
            }
            Event::Unlinked(_, _, outcome) => unlinked = Some(outcome.clone()),
            _ => {}
        }
        let jobs = run.step_event(event);
        forgets.extend(jobs.into_iter().filter(|j| matches!(j, Seen::Forget(_))));
    }
    assert!(forgets.is_empty(), "the core handed out {forgets:?}");
    assert_eq!(
        reconnect,
        Some(ConnectResult::Cancelled(ConnectProblem::Superseded))
    );
    assert_eq!(unlinked, Some(Some(RevokeOutcome::Revoked)));
    let log = run.fake.log();
    assert_eq!(log.revocations().len(), 1);
    assert_eq!(
        log.token_requests().len(),
        1,
        "the reconnect exchanged a code"
    );
    assert!(run.token(&account_id).is_none());
    run.drain();
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("disconnected")
    );
    run.stop();
}

/// D.8.6: a disconnect during the account's own reconnect, the consent completed right after
/// the disconnect. Whichever of the two answers comes first, once both and what follows them
/// are fed the memory store holds no token and the account is `disconnected`.
#[test]
fn a_disconnect_during_its_own_sign_in_ends_with_no_token_and_the_account_disconnected() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-own-sign-in", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    run.drain();
    let _ = run.reconnect(&account_id);
    let address = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the reconnect opened the browser");
    let _ = run.disconnect(&account_id, true);
    run.allow(&address);
    let mut answered = (false, false);
    while answered != (true, true) {
        let event = run.next_event();
        match &event {
            Event::Connected(done) if done.generation == 2 => answered.0 = true,
            Event::Unlinked(..) => answered.1 = true,
            _ => {}
        }
        run.feed(event);
    }
    run.drain();
    assert!(run.token(&account_id).is_none());
    assert!(run.store.as_ref().expect("the test's store").is_empty());
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("disconnected")
    );
    run.stop();
}

/// D.8.6: a disconnect after its flow wrote. The reconnect's consent completes and its token is
/// stored; its outcome waits unread, so the core still has the account `awaiting_consent`.
/// The disconnect is one `Unlink` that names the reconnect's generation. Once the late outcome
/// and the unlink's answer are fed, the store holds no token and the account is
/// `disconnected`. The test shows that outcome only: it passes when either the unlink's forget
/// or a `Forget` the core hands out after the late outcome deletes the token.
#[test]
fn a_disconnect_after_its_flow_wrote_leaves_no_token() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-after-write", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    run.drain();
    let first = run.token(&account_id).expect("the first token");
    let _ = run.reconnect(&account_id);
    let address = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the reconnect opened the browser");
    run.allow(&address);
    let late = loop {
        match run.next_event() {
            Event::Connected(done) => break done,
            event => run.feed(event),
        }
    };
    assert_eq!(late.generation, 2);
    assert!(
        matches!(late.result, ConnectResult::Connected { .. }),
        "{:?}",
        late.result
    );
    let written = run.token(&account_id).expect("the reconnect's token");
    assert_ne!(written, first);
    let jobs = run.disconnect(&account_id, false);
    assert_eq!(unlinks(&jobs).len(), 1, "{jobs:?}");
    assert_eq!(unlinks(&jobs)[0].supersede, Some(2));
    run.feed(Event::Connected(late));
    run.feed_until(|e| matches!(e, Event::Unlinked(..)));
    run.drain();
    assert!(run.token(&account_id).is_none());
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("disconnected")
    );
    run.stop();
}

/// D.8.6, the token half (the core's half is CORE `tests/google_unlink.rs`): a reconnect
/// queued behind an unlink of the same account keeps its new token. The disconnect's
/// revocation is answered 1 s late, so its `Unlink` is in flight when the reconnect comes; the
/// core holds the reconnect's `Connect`; the unlink's answer releases it; the person allows
/// it; the account is `connected` and the store holds the new token, which the unlink's forget
/// did not delete.
#[test]
fn a_reconnect_queued_behind_an_unlink_of_the_same_account_keeps_its_new_token() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-reconnect-behind", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    run.drain();
    let first = run.token(&account_id).expect("the first token");
    let _ = run.fake.arm(late_revocation(1_000));
    let _ = run.disconnect(&account_id, true);
    let jobs = run.reconnect(&account_id);
    assert!(
        !jobs.iter().any(|j| matches!(j, Seen::Connect(..))),
        "the Connect left before the unlink's answer: {jobs:?}"
    );
    let released = loop {
        let event = run.next_event();
        let unlinked = matches!(event, Event::Unlinked(..));
        let jobs = run.step_event(event);
        if unlinked {
            break jobs;
        }
    };
    assert!(
        released
            .iter()
            .any(|j| matches!(j, Seen::Connect(a, _) if *a == account_id)),
        "{released:?}"
    );
    let address = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the reconnect opened the browser");
    run.allow(&address);
    run.feed_until(|e| matches!(e, Event::Connected(_)));
    run.drain();
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("connected")
    );
    let kept = run.token(&account_id).expect("the new token is kept");
    assert_ne!(kept, first);
    run.stop();
}

/// D.8.6, D.8.4 (DD18): a quit during an unlink. The stop does not wait for the `Unlink` in
/// flight, and its answer is never recorded. At the next start the account's revocation is
/// still pending, so the start hands out an `Unlink` with a revocation. With a store that
/// outlives the process, the token is still there: the revocation is sent and recorded
/// `revoked`. That store is the test's memory store held across the restart in this process,
/// standing for the Keychain, with none of its locks, blocked writes or dialogs; the Keychain
/// is never built. With the memory store of a new
/// process, which starts empty, nothing is sent and the revocation is recorded `not_confirmed`.
/// The first run's revocation, whose answer the fake holds for 120 s, still runs in this process,
/// as it would not in a stopped one; the restarts read the store long before it could end, and
/// dropping the fake ends it. The stop takes less than 2 s, where waiting for the unlink would
/// take the 120 s; a stop that routed a `Supersede` is caught by `quit_supersede`.
#[test]
fn a_quit_during_an_unlink_ends_revoked_at_restart_with_the_keychain_double_and_not_confirmed_with_the_memory_store()
 {
    for (label, kept, recorded, sent) in [
        ("google-quit-unlink-kept", true, "revoked", 2),
        ("google-quit-unlink-new", false, "not_confirmed", 1),
    ] {
        let store = MemoryTokenStore::new();
        let (dir, fake, browser, account_id) = {
            let browser = RecordingBrowser::new();
            let mut run = Run::on(
                TempDir::new(label),
                google_fake(),
                Some(browser.clone()),
                Some(store.clone()),
                Checker::Ready,
                false,
            );
            let account_id = run.signed_in(&browser);
            run.drain();
            let _ = run.fake.arm(late_revocation(120_000));
            let _ = run.disconnect(&account_id, true);
            let began = Instant::now();
            while run.fake.log().revocations().is_empty() {
                assert!(
                    began.elapsed() < ANSWER_BOUND,
                    "the revocation was not sent"
                );
                thread::sleep(Duration::from_millis(5));
            }
            run.shell.quit(&mut run.broker, now_ms()).unwrap();
            assert!(run.shell.quit_supersede.is_none());
            let Run {
                _dir,
                fake,
                broker,
                shell,
                events,
                ..
            } = run;
            let stopped = Instant::now();
            assert!(shell.stop(&events));
            assert!(
                stopped.elapsed() < Duration::from_secs(2),
                "the stop waited for the unlink"
            );
            drop(broker);
            drop(events);
            (_dir, fake, browser, account_id)
        };
        assert!(
            store.read(&account_id).expect("a read").is_some(),
            "{label}: the first run's forget ran before the restart"
        );
        let restarted = if kept {
            store.clone()
        } else {
            MemoryTokenStore::new()
        };
        let mut run = Run::on(
            dir,
            fake,
            Some(browser),
            Some(restarted.clone()),
            Checker::Ready,
            false,
        );
        let started = unlinks(&run.started);
        assert_eq!(started.len(), 1, "{label}: {:?}", run.started);
        assert_eq!(
            (&started[0].account_id, started[0].revoke),
            (&account_id, true)
        );
        run.feed_until(|e| matches!(e, Event::Unlinked(..)));
        let provider = run.entry("provider_accounts", &account_id);
        assert_eq!(
            provider["revocation"],
            json!(recorded),
            "{label}: {provider}"
        );
        assert_eq!(run.fake.log().revocations().len(), sent, "{label}");
        assert!(restarted.read(&account_id).expect("a read").is_none());
        run.stop();
    }
}

/// D.8.6, D.8.4: a stop after the unlink's forget and before its commit. A disconnect with a
/// revocation: the unlink worker revokes at the fake and forgets the token, and its answer
/// waits unread when the shell stops (a fault's path: no quit). At the next start on the same
/// store and memory store, the account's revocation is still pending: the start's `Unlink` with
/// a revocation finds no token, sends nothing, and the revocation is recorded `not_confirmed`,
/// although the fake did revoke. The memory store held across the restart stands for a store
/// that outlives the process, which with the product is the Keychain; with the test key the
/// product's own store is empty at every start, and the result is the same.
#[test]
fn a_stop_after_the_unlinks_forget_and_before_its_commit_records_not_confirmed_at_restart() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-stop-before-commit", Some(browser.clone()));
    let account_id = run.signed_in(&browser);
    run.drain();
    let store = run.store.clone().expect("the test's store");
    let _ = run.disconnect(&account_id, true);
    let Event::Unlinked(_, _, outcome) = run.next_event() else {
        panic!("not the unlink's answer");
    };
    assert_eq!(outcome, Some(RevokeOutcome::Revoked));
    assert!(store.is_empty());
    assert_eq!(run.fake.log().revocations().len(), 1);

    let mut run = run.restart(Some(browser), Some(store.clone()), Checker::Ready);
    let started = unlinks(&run.started);
    assert_eq!(started.len(), 1, "{:?}", run.started);
    assert_eq!(
        (&started[0].account_id, started[0].revoke),
        (&account_id, true)
    );
    run.feed_until(|e| matches!(e, Event::Unlinked(..)));
    let provider = run.entry("provider_accounts", &account_id);
    assert_eq!(provider["revocation"], json!("not_confirmed"), "{provider}");
    assert_eq!(run.fake.log().revocations().len(), 1);
    run.stop();
}

/// D.8.6, D.8.4 (R8-75 as R8-82 changed it): a quit during a sign-in of a new
/// account whose token is written. The person allows; the sign-in writes its token and its
/// outcome waits unread; the quit routes its `Supersede`, and the stop goes on. At the next
/// start on the same store, recovery cancels the account and the start's `Unlink` without a
/// revocation forgets the token: no token is left, and nothing is revoked. The memory store
/// held across the restart stands for a store that outlives the process, which with the
/// product is the Keychain; with the test key the product's own store is empty at every start.
/// What is not shown: the design's variant of this test, a token
/// store whose write blocks past `QUIT_SUPERSEDE_WAIT_MS` while the quit's supersede waits; the
/// run's token store is `crate::google::Tokens`, which has no such double.
#[test]
fn a_quit_during_a_sign_in_that_wrote_a_token_for_a_new_account_leaves_no_token_after_restart() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-quit-written", Some(browser.clone()));
    let store = run.store.clone().expect("the test's store");
    let account_id = run.connect_google();
    let address = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the sign-in opened the browser");
    run.allow(&address);
    let outcome = loop {
        match run.next_event() {
            Event::Connected(done) => break done,
            event => run.feed(event),
        }
    };
    assert!(
        matches!(outcome.result, ConnectResult::Connected { .. }),
        "{:?}",
        outcome.result
    );
    assert!(store.read(&account_id).expect("a read").is_some());
    run.shell.quit(&mut run.broker, now_ms()).unwrap();
    assert!(
        run.shell.quit_supersede.is_some(),
        "the quit routed no Supersede"
    );

    let mut run = run.restart(Some(browser), Some(store.clone()), Checker::Ready);
    let started = unlinks(&run.started);
    assert_eq!(started.len(), 1, "{:?}", run.started);
    assert_eq!(
        (&started[0].account_id, started[0].revoke),
        (&account_id, false)
    );
    run.feed_until(|e| matches!(e, Event::Unlinked(..)));
    assert!(store.is_empty());
    assert_eq!(
        run.entry("accounts", &account_id)["state"],
        json!("cancelled")
    );
    assert!(run.fake.log().revocations().is_empty());
    run.stop();
}

/// The shell alone with its workers on the fake, no core sending: the test routes the jobs.
struct Bare {
    _dir: TempDir,
    fake: FakeGoogle,
    browser: RecordingBrowser,
    broker: Broker,
    shell: Shell<Vec<u8>>,
    events: Receiver<Event>,
}

impl Bare {
    /// The shell with Google's workers over a recording browser, and a core that sends nothing.
    fn new(label: &str) -> Bare {
        let dir = TempDir::new(label);
        let fake = FakeGoogle::start();
        let config = google_config(&dir, &fake);
        let browser = RecordingBrowser::new();
        let (google, _) = build_with_browser(&config, Box::new(browser.clone()));
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let workers = GoogleWorkers::start(google, &sender).expect("the workers start");
        let (broker, _) = start_google(&config);
        let shell = Shell::with_google(Vec::new(), plan_of(&config, 0), Some(workers), sender);
        Bare {
            _dir: dir,
            fake,
            browser,
            broker,
            shell,
            events,
        }
    }

    /// The next event, within [`ANSWER_BOUND`].
    fn next_event(&self) -> Event {
        self.events
            .recv_timeout(ANSWER_BOUND)
            .unwrap_or_else(|e| panic!("no answer of a worker: {e}"))
    }

    /// The answer of a `Supersede` of `flow`, routed now.
    fn supersede(&mut self, flow: &FlowName) -> bool {
        self.shell
            .route(&self.broker, vec![Job::Supersede(flow.clone())]);
        let Event::Superseded(named, ended) = self.next_event() else {
            panic!("not the supersede's answer");
        };
        assert_eq!(*named, *flow);
        ended
    }
}

/// `account_id` at `generation`.
fn flow(account_id: &Id, generation: u64) -> FlowName {
    FlowName {
        account_id: account_id.clone(),
        generation,
    }
}

/// D.8.6: a superseded queued `Connect` answers cancelled without starting. A `Connect` of A
/// waits at the browser; a `Connect` of B is queued behind it; the `Supersede` of B's flow
/// lands before the worker takes B's `Connect`, and finds nothing running (false). Once A's
/// flow is superseded too, B's `Connect` is answered `Cancelled(Superseded)`, the browser
/// recorded no address for it, and the fake saw no request. Whether a listener was bound for
/// it is not observed here. Its `Connect`s and `Supersede`s are built in the test and routed by
/// hand to a shell whose core sends nothing: a state the core never makes.
#[test]
fn a_superseded_queued_connect_answers_cancelled_without_starting() {
    let mut bare = Bare::new("google-queued-superseded");
    let a = Id::new("account-a").expect("an id");
    let b = Id::new("account-b").expect("an id");
    bare.shell
        .route(&bare.broker, vec![connect_order(&a), connect_order(&b)]);
    let _ = bare
        .browser
        .wait_for_address(ANSWER_BOUND)
        .expect("A's sign-in opened the browser");
    assert!(!bare.supersede(&flow(&b, 1)));
    bare.shell
        .route(&bare.broker, vec![Job::Supersede(flow(&a, 1))]);
    let mut outcomes = Vec::new();
    let mut ended = None;
    while outcomes.len() < 2 || ended.is_none() {
        match bare.next_event() {
            Event::Connected(done) => outcomes.push((done.account_id, done.result)),
            Event::Superseded(named, true) if *named == flow(&a, 1) => ended = Some(true),
            _ => panic!("an event that is neither a supersede's nor a sign-in's"),
        }
    }
    let cancelled = ConnectResult::Cancelled(ConnectProblem::Superseded);
    assert_eq!(outcomes, [(a, cancelled.clone()), (b, cancelled)]);
    assert!(
        bare.browser
            .wait_for_address(Duration::from_millis(300))
            .is_none(),
        "B's sign-in opened the browser"
    );
    assert!(bare.fake.log().is_empty(), "the fake was asked");
    assert!(bare.shell.stop(&bare.events));
}

/// D.8.6: a supersede names its flow by account and core generation. A `Connect` of A at
/// generation 2 waits at the browser; supersedes of (A, 1) and (B, 2) leave it running and are
/// answered false; the supersede of (A, 2) ends it, answered true, and the sign-in ends
/// `Cancelled(Superseded)`. Its `Connect` and `Supersede`s are built in the test and routed by hand
/// to a shell whose core sends nothing: a state the core never makes.
#[test]
fn a_supersede_names_its_flow_by_account_and_core_generation() {
    let mut bare = Bare::new("google-supersede-names");
    let a = Id::new("account-a").expect("an id");
    let b = Id::new("account-b").expect("an id");
    bare.shell.route(
        &bare.broker,
        vec![Job::Connect(ConnectOrder {
            account_id: a.clone(),
            generation: 2,
            subject: None,
            known_subjects: Vec::new(),
        })],
    );
    let _ = bare
        .browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the sign-in opened the browser");
    assert!(!bare.supersede(&flow(&a, 1)));
    assert!(!bare.supersede(&flow(&b, 2)));
    assert!(
        bare.events
            .recv_timeout(Duration::from_millis(300))
            .is_err(),
        "the sign-in ended"
    );
    bare.shell
        .route(&bare.broker, vec![Job::Supersede(flow(&a, 2))]);
    let mut answered = (None, None);
    while answered.0.is_none() || answered.1.is_none() {
        match bare.next_event() {
            Event::Superseded(named, ended) => {
                assert_eq!(*named, flow(&a, 2));
                answered.0 = Some(ended);
            }
            Event::Connected(done) => answered.1 = Some((done.generation, done.result)),
            _ => panic!("an event that is neither a supersede's nor a sign-in's"),
        }
    }
    assert_eq!(answered.0, Some(true));
    assert_eq!(
        answered.1,
        Some((2, ConnectResult::Cancelled(ConnectProblem::Superseded)))
    );
    assert!(bare.shell.stop(&bare.events));
}

/// D.8.6: no supersede runs on the main loop. The unlink worker is held by a revocation whose
/// answer the fake delays 3 s, an `Unlink` the test routed for an account of its own. Meanwhile
/// `connect_google` of an account whose sign-in waits at the browser makes the core hand out a
/// `Supersede` of that flow and a new `Connect`; its turn and a `get_snapshot` after it are
/// answered within 1.5 s, while the supersede waits behind the revocation on the unlink worker.
/// The unlink's answer comes first, then the supersede ends the flow, and the new sign-in
/// opens the browser. The quit then supersedes that new sign-in, which ends
/// `Cancelled(Superseded)`, so no sign-in or loopback listener outlives the test. The design
/// names a link double whose `supersede` blocks; the run's link is the adapter's, so the block
/// here is a job ahead of the supersede on its one worker. The `Unlink` of the busy account is
/// built in the test and routed by hand, of an account the core does not know: a state the
/// core never makes.
#[test]
fn no_supersede_runs_on_the_main_loop() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-no-supersede-on-main", Some(browser.clone()));
    let account_id = run.connect_google();
    let _ = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the sign-in opened the browser");
    run.drain();
    let busy = Id::new("account-busy").expect("an id");
    let mut writer = run.store.clone().expect("the test's store");
    writer
        .write(&busy, &Secret::from("1//a-token-of-the-test"))
        .expect("a write");
    let _ = run.fake.arm(late_revocation(3_000));
    run.shell.route(
        &run.broker,
        vec![Job::Unlink(UnlinkOrder {
            unlink_id: 41,
            account_id: busy.clone(),
            revoke: true,
            supersede: None,
        })],
    );
    let began = Instant::now();
    while run.fake.log().revocations().is_empty() {
        assert!(
            began.elapsed() < ANSWER_BOUND,
            "the revocation was not sent"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let began = Instant::now();
    let (answer, jobs) = run.owner_step("connect_google", json!({ "account_id": null }));
    assert_eq!(answer["account"]["account_id"], json!(account_id.as_str()));
    assert!(
        jobs.contains(&Seen::Supersede(flow(&account_id, 1))),
        "{jobs:?}"
    );
    assert!(
        jobs.contains(&Seen::Connect(account_id.clone(), 2)),
        "{jobs:?}"
    );
    let _ = run.owner("get_snapshot", json!({}));
    let took = began.elapsed();
    assert!(
        took < Duration::from_millis(1_500),
        "the turns took {took:?}"
    );
    let Event::Unlinked(41, unlinked, _) = run.next_event() else {
        panic!("the first answer is not the unlink's");
    };
    assert_eq!(*unlinked, busy);
    let mut answered = (false, false);
    while answered != (true, true) {
        let event = run.next_event();
        match &event {
            Event::Superseded(named, true) if **named == flow(&account_id, 1) => {
                answered.0 = true;
            }
            Event::Connected(done) if done.generation == 1 => answered.1 = true,
            _ => panic!("an event that is neither the supersede's nor the sign-in's"),
        }
        run.feed(event);
    }
    let _ = browser
        .wait_for_address(ANSWER_BOUND)
        .expect("the new sign-in opened the browser");
    run.shell.quit(&mut run.broker, now_ms()).unwrap();
    let Event::Connected(done) = run.next_event() else {
        panic!("the new sign-in's outcome is not the next event");
    };
    assert_eq!(
        (done.generation, done.result),
        (2, ConnectResult::Cancelled(ConnectProblem::Superseded))
    );
    run.stop();
}

/// D.8.6: a source scan of the broker's crate, `src` and `tests`: no file names, as a word, the
/// adapter's method of `Flow` that supersedes the latest flow without naming it, so the shell
/// never calls it; a supersede always names its flow by account and generation. The name
/// searched for is put together here, so this file does not hold it as a word either.
#[test]
fn the_shell_never_calls_supersede_latest() {
    let word = concat!("supersede", "_latest");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut dirs = vec![root.join("src"), root.join("tests")];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("the directory reads") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    assert!(
        files.iter().any(|f| f.ends_with("shell.rs")),
        "the scan missed the shell"
    );
    for file in files {
        let text = std::fs::read_to_string(&file).expect("the file reads");
        for (at, _) in text.match_indices(word) {
            let before = text[..at].chars().next_back();
            assert!(
                before.is_some_and(|c| c == '_' || c.is_alphanumeric()),
                "{} names {word}",
                file.display()
            );
        }
    }
}

/// The text every refresh token of the fake starts with.
const REFRESH_MARKER: &str = "1//fake-refresh-";
/// The text every access token of the fake starts with.
const ACCESS_MARKER: &str = "ya29.fake-access-";

/// ST1 and A.7 on the owner channel: no token reaches the owner. The owner subscribes after its
/// first snapshot, so the run's changes are written as notices. After a sign-in, a list and a
/// disconnect, while the fake did issue refresh and access tokens with its markers, at least
/// one notice names the account, so the scan covers notices; no owner frame the shell wrote in
/// the run, notices included, and no member of the snapshot's provider account entries holds
/// either marker. Not searched: the stored ledger, the `provider_accounts` rows as stored, the
/// database file, its WAL and a backup, which need a reader the store does not export.
#[test]
fn no_owner_frame_of_a_google_run_holds_a_token() {
    let browser = RecordingBrowser::new();
    let mut run = Run::new("google-no-token-out", Some(browser.clone()));
    let snapshot = run.owner("get_snapshot", json!({}));
    let _ = run.owner("subscribe", json!({ "cursor": snapshot["cursor"].clone() }));
    let account_id = run.signed_in(&browser);
    let _ = run.permit_list(&account_id);
    run.feed_until(|e| matches!(e, Event::Listed(_)));
    let _ = run.disconnect(&account_id, true);
    run.feed_until(|e| matches!(e, Event::Unlinked(..)));
    let issued: Vec<String> = run
        .fake
        .log()
        .token_requests()
        .iter()
        .filter_map(|t| t.answer_body.as_ref())
        .map(|body| String::from_utf8_lossy(body).into_owned())
        .collect();
    assert!(
        issued.iter().any(|b| b.contains(REFRESH_MARKER))
            && issued.iter().any(|b| b.contains(ACCESS_MARKER)),
        "the fake issued no marked token"
    );
    let snapshot = run.owner("get_snapshot", json!({}));
    let entries = snapshot["provider_accounts"].to_string();
    assert!(entries.contains(account_id.as_str()), "{entries}");
    let frames = String::from_utf8_lossy(run.shell.stdout_mut()).into_owned();
    assert!(
        frames.contains("provider_accounts"),
        "no snapshot was written"
    );
    let notices = frames
        .split('\n')
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("sequence").is_some() && v.get("change").is_some())
        .filter(|v| v["change"].to_string().contains(account_id.as_str()))
        .count();
    assert!(notices > 0, "no notice names the account");
    for marker in [
        REFRESH_MARKER,
        ACCESS_MARKER,
        "fake-refresh-",
        "fake-access-",
    ] {
        assert!(!frames.contains(marker), "an owner frame holds {marker}");
        assert!(
            !entries.contains(marker),
            "a provider account entry holds {marker}"
        );
    }
    run.stop();
}
