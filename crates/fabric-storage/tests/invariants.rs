//! The open invariants of the store by version (phase 2 design A.4.7). Each test writes the
//! broken state an invariant names directly into a scratch store and sees the next open refuse
//! it. I2, I3 and I4 have no such test: a CHECK, a unique index and a foreign key of migration 1
//! refuse those rows before the invariant runs.

mod common;

use common::{T0, TempDir, options, raw};
use fabric_storage::{MIGRATIONS, Migration, OpenError, Store, TestKey, Unavailable};

/// Run 1, agents `agent-1` and `agent-2`, account `account-1`, a create request of each agent
/// (`request-1`, `request-2`) and an until-revoked grant of each (`grant-1`, `grant-2`), written
/// directly. Only tables of migration 1. The open reads no record.
const WORLD: &str = "INSERT INTO runs (run_id, started_at_ms) VALUES (1, 1795190400000); \
     INSERT INTO agents (agent_id, revision, paused, record, enrolled_at_ms) VALUES \
     ('agent-1', 1, 0, '{}', 1795190400000), ('agent-2', 1, 0, '{}', 1795190400000); \
     INSERT INTO accounts (account_id, revision, state, record) \
     VALUES ('account-1', 1, 'connected', '{}'); \
     INSERT INTO requests (request_id, agent_id, call_id, account_id, state, terminal, revision, \
     received_at_ms, record, action) VALUES \
     ('request-1', 'agent-1', 'call-1', 'account-1', 'received', 0, 1, 1795190400000, '{}', \
     '{\"tool\":\"fabric_calendar_propose_create\"}'), \
     ('request-2', 'agent-2', 'call-2', 'account-1', 'received', 0, 1, 1795190400000, '{}', \
     '{\"tool\":\"fabric_calendar_propose_create\"}'); \
     INSERT INTO grants (grant_id, agent_id, revision, term_kind, origin_request_id, record) \
     VALUES ('grant-1', 'agent-1', 1, 'until_revoked', 'request-1', '{}'), \
     ('grant-2', 'agent-2', 1, 'until_revoked', 'request-2', '{}');";

/// Opens a new store with `migrations`, writes `rows` and then `sql` directly, and opens it
/// again: the check that fails, or `None` when it opens.
fn open_after(migrations: &'static [Migration], rows: &str, sql: &str) -> Option<&'static str> {
    let dir = TempDir::new("invariants");
    let data = dir.data_dir();
    let open = || Store::open_with_migrations(options(&data, TestKey, T0), migrations);
    open().unwrap().close().unwrap();
    let raw = raw(&data);
    raw.execute_batch(rows).unwrap();
    raw.execute_batch(sql).unwrap();
    drop(raw);
    match open() {
        Err(OpenError::Unavailable(Unavailable::Integrity { check })) => Some(check),
        Err(other) => panic!("expected a failed check, got {other:?}"),
        Ok(store) => {
            store.close().unwrap();
            None
        }
    }
}

/// The same on the world at the current version.
fn world_after(sql: &str) -> Option<&'static str> {
    open_after(MIGRATIONS, WORLD, sql)
}

/// An approved enrollment of `agent-1` and its enrollment grant `grant_id`, with
/// `grant_record` as the grant's stored record.
fn enrolled(grant_id: &str, grant_record: &str) -> String {
    format!(
        "INSERT INTO enrollments (enrollment_id, revision, state, public_key, record, \
         added_at_ms) VALUES ('agent-1', 3, 'approved', 'ed25519:{key}', \
         json_object('state', 'approved', 'public_key', 'ed25519:{key}', 'revision', 3, \
         'approved_at_ms', 1795190400000), 1795190400000); \
         INSERT INTO enrollment_grants (grant_id, agent_id, revision, record) \
         VALUES ('{grant_id}', 'agent-1', 1, '{grant_record}');",
        key = "a".repeat(64)
    )
}

/// The stored record of an enrollment grant of `agent-1`, as I13 wants it.
const LIST_GRANT: &str = r#"{"origin":{"enrollment_id":"agent-1"},"tools":["fabric_calendar_list"],"scope":{"calendars":[],"window":null,"fields":null,"recipients":null,"send_updates":null},"term":{"kind":"until_revoked","expires_at":null},"purpose":""}"#;

/// A read request of `agent-1`.
const READ_REQUEST: &str = "INSERT INTO requests (request_id, agent_id, call_id, state, \
     terminal, revision, received_at_ms, record, action) VALUES ('request-r', 'agent-1', \
     'call-r', 'received', 0, 1, 1795190400000, '{}', '{\"tool\":\"fabric_calendar_read\"}');";

/// An issued authorization of `request` in run 1.
fn authorization_of(request: &str) -> String {
    format!(
        "INSERT INTO authorizations (authorization_id, request_id, attempt, run_id, record, \
         fence, grant_ids, issued_at_ms, expires_at_ms, state) VALUES ('authorization-1', \
         '{request}', 1, 1, '{{}}', '{{}}', '[]', 1795190400000, 1795190460000, 'issued');"
    )
}

/// The effect of the create `request-1`, with `columns` set to `values` as well.
fn create_effect(columns: &str, values: &str) -> String {
    format!(
        "INSERT INTO effects (effect_id, request_id, tool, account_id, calendar_id, \
         action_digest, provider_event_id, created_at_ms{columns}) VALUES ('effect-1', \
         'request-1', 'fabric_calendar_propose_create', 'account-1', 'calendar-1', 'sha256:c', \
         'fabriccreated0001', 1795190400000{values});"
    )
}

/// `request-1` completed, and its release `release-1` of `subject` with `kind` and `grant_ids`.
fn released(subject: &str, kind: &str, grant_ids: &str) -> String {
    format!(
        "UPDATE requests SET state = 'completed', terminal = 1 WHERE request_id = 'request-1'; \
         INSERT INTO releases (release_id, request_id, subject_request_id, agent_id, kind, \
         proof_id, grant_ids, released_at_ms) VALUES ('release-1', 'request-1', '{subject}', \
         'agent-1', '{kind}', 'proof-1', '{grant_ids}', 1795190400000);"
    )
}

/// An observation of `request-1` with `purpose`, `outcome` and `evidence`.
fn observation(purpose: &str, outcome: &str, evidence: &str) -> String {
    format!(
        "INSERT INTO observations (observation_id, request_id, purpose, proof_id, account_id, \
         calendar_id, event_id, outcome, revision, evidence_id, observed_at_ms) VALUES \
         ('observation-1', 'request-1', '{purpose}', 'proof-1', 'account-1', 'calendar-1', \
         'event-7', '{outcome}', 'rev-1', {evidence}, 1795190400000);"
    )
}

/// A held result of `request` with `kind`, purged with `cause` when it is not NULL.
fn held(request: &str, kind: &str, cause: &str) -> String {
    format!(
        "INSERT INTO held_results (held_result_id, request_id, agent_id, account_id, kind, \
         bytes, stored_at_ms, purge_due_at_ms, purged_at_ms, purge_cause) VALUES ('held-1', \
         '{request}', 'agent-1', 'account-1', '{kind}', 10, 1795190400000, 1795190400001, \
         CASE WHEN {cause} IS NULL THEN NULL ELSE 1795190400001 END, {cause});"
    )
}

#[test]
fn the_test_world_passes_every_invariant() {
    assert_eq!(world_after(""), None);
}

#[test]
fn i1_a_request_in_an_unknown_state_fails_the_open() {
    let sql = "UPDATE requests SET state = 'lost' WHERE request_id = 'request-1'";
    assert_eq!(world_after(sql), Some("request state"));
    let sql = "UPDATE requests SET terminal = 1 WHERE request_id = 'request-1'";
    assert_eq!(world_after(sql), Some("request state"));
}

#[test]
fn i5_an_issued_authorization_of_an_earlier_run_fails_the_open() {
    let sql = authorization_of("request-1");
    assert_eq!(world_after(&sql), None);
    let sql = format!("{sql} INSERT INTO runs (run_id, started_at_ms) VALUES (2, 1795190400000);");
    assert_eq!(
        world_after(&sql),
        Some("issued authorization of an earlier run")
    );
}

#[test]
fn i7_an_active_profile_that_does_not_exist_fails_the_open() {
    let sql = "UPDATE profile_state SET active_profile_id = 'missing'";
    assert_eq!(world_after(sql), Some("active profile"));
}

/// I6 runs on a version 1 store, which has no table of migration 2. Rows written directly fail
/// the replay of the backup a migration takes, so the same rows are not migrated here; I6b has
/// its own test.
#[test]
fn i6_a_relied_grant_of_another_agent_fails_the_open_at_version_1() {
    let v1 = &MIGRATIONS[..1];
    assert_eq!(open_after(v1, WORLD, ""), None);
    let sql = "UPDATE requests SET relied_grant_ids = '[\"grant-2\"]' \
               WHERE request_id = 'request-1'";
    assert_eq!(
        open_after(v1, WORLD, sql),
        Some("relied grant of another agent")
    );
}

#[test]
fn i6b_a_relied_grant_of_another_agent_fails_the_open() {
    let sql = "UPDATE requests SET relied_grant_ids = '[\"grant-2\"]' \
               WHERE request_id = 'request-1'";
    assert_eq!(world_after(sql), Some("relied grant of another agent"));
    // An enrollment grant of the same agent is a relied grant too.
    let sql = format!(
        "{} UPDATE requests SET relied_grant_ids = '[\"grant-1\", \"grant-e1\"]' \
         WHERE request_id = 'request-1'",
        enrolled("grant-e1", LIST_GRANT)
    );
    assert_eq!(world_after(&sql), None);
    let sql = format!(
        "{} UPDATE requests SET relied_grant_ids = '[\"grant-e1\"]' \
         WHERE request_id = 'request-2'",
        enrolled("grant-e1", LIST_GRANT)
    );
    assert_eq!(world_after(&sql), Some("relied grant of another agent"));
}

/// An enrollment `id` in `state`, approved or not, with no grant.
fn enrollment(id: &str, state: &str, approved: bool) -> String {
    let approved_at = if approved { "1795190400000" } else { "NULL" };
    format!(
        "INSERT INTO enrollments (enrollment_id, revision, state, public_key, record, \
         added_at_ms) VALUES ('{id}', 2, '{state}', NULL, json_object('state', '{state}', \
         'public_key', NULL, 'revision', 2, 'approved_at_ms', {approved_at}), 1795190400000);"
    )
}

#[test]
fn i8_an_agent_row_of_a_never_approved_enrollment_fails_the_open() {
    let sql = enrollment("agent-1", "pending", false);
    assert_eq!(
        world_after(&sql),
        Some("agent row of a never approved enrollment")
    );
}

#[test]
fn i9_an_approved_enrollment_without_its_agent_fails_the_open() {
    let sql = enrollment("agent-9", "approved", true);
    assert_eq!(
        world_after(&sql),
        Some("approved enrollment without its agent")
    );
    assert_eq!(world_after(&enrollment("agent-9", "pending", false)), None);
}

#[test]
fn i10_a_live_grant_of_an_agent_not_approved_fails_the_open() {
    let sql = enrollment("agent-1", "removed", true);
    assert_eq!(
        world_after(&sql),
        Some("live grant of an agent not approved")
    );
    let sql = format!(
        "{} UPDATE enrollments SET state = 'removed', record = json_set(record, '$.state', \
         'removed'); UPDATE grants SET ended_at_ms = 1795190400000, \
         end_reason = 'agent_removed' WHERE grant_id = 'grant-1';",
        enrolled("grant-e1", LIST_GRANT)
    );
    assert_eq!(
        world_after(&sql),
        Some("live grant of an agent not approved")
    );
}

#[test]
fn i11_a_live_session_of_an_agent_not_approved_fails_the_open() {
    let sql = format!(
        "{} UPDATE grants SET ended_at_ms = 1795190400000, end_reason = 'agent_removed' \
         WHERE grant_id = 'grant-1'; INSERT INTO sessions (session_id, agent_id, run_id, \
         started_at_ms) VALUES ('session-1', 'agent-1', 1, 1795190400000);",
        enrollment("agent-1", "removed", true)
    );
    assert_eq!(
        world_after(&sql),
        Some("live session of an agent not approved")
    );
    let sql = format!(
        "{} INSERT INTO sessions (session_id, agent_id, run_id, started_at_ms) \
         VALUES ('session-1', 'agent-1', 1, 1795190400000);",
        enrolled("grant-e1", LIST_GRANT)
    );
    assert_eq!(world_after(&sql), None);
}

#[test]
fn i12_an_enrollment_state_or_column_that_differs_fails_the_open() {
    let sql = enrollment("agent-9", "paused", false);
    assert_eq!(world_after(&sql), Some("enrollment state"));
    let sql = format!(
        "{} UPDATE enrollments SET revision = 3",
        enrollment("agent-9", "pending", false)
    );
    assert_eq!(world_after(&sql), Some("enrollment state"));
    let sql = format!(
        "{} UPDATE enrollments SET public_key = 'ed25519:{}'",
        enrollment("agent-9", "pending", false),
        "b".repeat(64)
    );
    assert_eq!(world_after(&sql), Some("enrollment state"));
    let sql = format!(
        "{} UPDATE enrollments SET record = json_set(record, '$.state', 'approved')",
        enrollment("agent-9", "pending", false)
    );
    assert_eq!(world_after(&sql), Some("enrollment state"));
}

#[test]
fn i13_an_enrollment_grant_of_another_shape_fails_the_open() {
    assert_eq!(world_after(&enrolled("grant-e1", LIST_GRANT)), None);
    for (from, to) in [
        (
            r#""enrollment_id":"agent-1""#,
            r#""enrollment_id":"agent-2""#,
        ),
        (r#""fabric_calendar_list""#, r#""fabric_calendar_read""#),
        (r#""calendars":[]"#, r#""calendars":[{}]"#),
        (r#""window":null"#, r#""window":{}"#),
        (r#""fields":null"#, r#""fields":[]"#),
        (r#""recipients":null"#, r#""recipients":[]"#),
        (r#""send_updates":null"#, r#""send_updates":"all""#),
        (r#""kind":"until_revoked""#, r#""kind":"session""#),
        (r#""purpose":"""#, r#""purpose":"list""#),
    ] {
        let record = LIST_GRANT.replace(from, to);
        assert_ne!(record, LIST_GRANT);
        assert_eq!(
            world_after(&enrolled("grant-e1", &record)),
            Some("enrollment grant shape"),
            "{to}"
        );
    }
}

#[test]
fn i14_an_enrollment_grant_ended_for_another_reason_fails_the_open() {
    let end = |reason: &str| {
        format!(
            "{} UPDATE enrollment_grants SET ended_at_ms = 1795190400000, \
             end_reason = '{reason}'",
            enrolled("grant-e1", LIST_GRANT)
        )
    };
    assert_eq!(world_after(&end("revoked_by_owner")), None);
    assert_eq!(world_after(&end("agent_removed")), None);
    assert_eq!(world_after(&end("expired")), Some("enrollment grant end"));
}

#[test]
fn i15_a_completed_request_without_one_release_fails_the_open() {
    let sql = "UPDATE requests SET state = 'completed', terminal = 1 \
               WHERE request_id = 'request-1'";
    assert_eq!(world_after(sql), Some("completed without one release"));
    assert_eq!(world_after(&released("request-1", "effect", "[]")), None);
    let sql = format!(
        "{} UPDATE requests SET state = 'received', terminal = 0 \
         WHERE request_id = 'request-1'",
        released("request-1", "effect", "[]")
    );
    assert_eq!(world_after(&sql), Some("completed without one release"));
}

#[test]
fn i16_a_release_of_another_agent_fails_the_open() {
    let sql = released("request-2", "effect", "[]");
    assert_eq!(world_after(&sql), Some("release of another agent"));
    let sql = format!(
        "{} UPDATE releases SET agent_id = 'agent-2'",
        released("request-1", "effect", "[]")
    );
    assert_eq!(world_after(&sql), Some("release of another agent"));
    // The release's own request is of agent-2; its subject and its agent are agent-1's.
    let sql = format!(
        "{} UPDATE releases SET request_id = 'request-2'; \
         UPDATE requests SET state = 'completed', terminal = 1 WHERE request_id = 'request-2'; \
         UPDATE requests SET state = 'received', terminal = 0 WHERE request_id = 'request-1';",
        released("request-1", "effect", "[]")
    );
    assert_eq!(world_after(&sql), Some("release of another agent"));
}

#[test]
fn i17_a_held_result_of_a_non_read_fails_the_open() {
    assert_eq!(
        world_after(&held("request-1", "events", "NULL")),
        Some("held result of a non-read")
    );
    let sql = format!("{READ_REQUEST} {}", held("request-r", "events", "NULL"));
    assert_eq!(world_after(&sql), None);
    let sql = format!(
        "{READ_REQUEST} {} UPDATE held_results SET agent_id = 'agent-2'",
        held("request-r", "events", "NULL")
    );
    assert_eq!(world_after(&sql), Some("held result of a non-read"));
}

#[test]
fn i18_a_payload_of_a_purged_result_fails_the_open() {
    let payload = "INSERT INTO held_result_payloads (held_result_id, digest, content) \
                   VALUES ('held-1', 'sha256:a', x'00');";
    let sql = format!(
        "{READ_REQUEST} {} {payload}",
        held("request-r", "events", "NULL")
    );
    assert_eq!(world_after(&sql), None);
    let sql = format!(
        "{READ_REQUEST} {} {payload}",
        held("request-r", "events", "'expired'")
    );
    assert_eq!(world_after(&sql), Some("payload of a purged result"));
}

#[test]
fn i19_a_read_with_an_effect_fails_the_open() {
    for tool in [
        "fabric_calendar_list",
        "fabric_calendar_availability",
        "fabric_calendar_read",
        "fabric_request_result",
    ] {
        let sql = format!(
            "{READ_REQUEST} INSERT INTO effects (effect_id, request_id, tool, account_id, \
             calendar_id, action_digest, created_at_ms) VALUES ('effect-r', 'request-r', \
             '{tool}', 'account-1', 'calendar-1', 'sha256:c', 1795190400000);"
        );
        assert_eq!(world_after(&sql), Some("read with an effect"), "{tool}");
    }
    assert_eq!(world_after(&create_effect("", "")), None);
}

#[test]
fn i20_missing_observation_evidence_fails_the_open() {
    let evidence = "INSERT INTO observation_evidence (evidence_id, digest, content) \
                    VALUES ('evidence-1', 'sha256:a', x'00');";
    assert_eq!(
        world_after(&observation("observe", "found", "'evidence-1'")),
        Some("observation evidence missing")
    );
    let sql = format!(
        "{} {evidence}",
        observation("observe", "found", "'evidence-1'")
    );
    assert_eq!(world_after(&sql), None);
    let sql = create_effect(", evidence_id_after", ", 'evidence-1'");
    assert_eq!(world_after(&sql), Some("observation evidence missing"));
    assert_eq!(world_after(&format!("{sql} {evidence}")), None);
}

#[test]
fn i21_an_effect_event_of_a_create_that_differs_fails_the_open() {
    let sql = create_effect(", event_id_after", ", 'fabriccreated0001'");
    assert_eq!(world_after(&sql), None);
    let sql = create_effect(", event_id_after", ", 'event-7'");
    assert_eq!(world_after(&sql), Some("effect event of a create"));
}

#[test]
fn i24_a_grant_id_in_both_tables_fails_the_open() {
    let sql = enrolled("grant-1", LIST_GRANT);
    assert_eq!(world_after(&sql), Some("grant id in both tables"));
}

#[test]
fn i25_an_authorization_of_two_attempts_fails_the_open() {
    let read_attempt = "INSERT INTO read_attempts (request_id, number, authorization_id, \
                        started_at_ms) VALUES ('request-1', 1, 'authorization-1', 1795190400000);";
    let sql = format!(
        "{} {} INSERT INTO attempts (effect_id, number, authorization_id, record) \
         VALUES ('effect-1', 1, 'authorization-1', '{{}}'); {read_attempt}",
        authorization_of("request-1"),
        create_effect("", "")
    );
    assert_eq!(world_after(&sql), Some("authorization of two attempts"));
}

#[test]
fn i26_a_release_of_the_wrong_kind_or_grants_fails_the_open() {
    assert_eq!(
        world_after(&released("request-1", "events", "[\"grant-1\"]")),
        Some("release kind and grants")
    );
    assert_eq!(
        world_after(&released("request-1", "effect", "[\"grant-1\"]")),
        Some("release kind and grants")
    );
    let read = |kind: &str, grant_ids: &str| {
        format!("{READ_REQUEST} {}", released("request-r", kind, grant_ids))
    };
    assert_eq!(world_after(&read("events", "[\"grant-1\"]")), None);
    assert_eq!(
        world_after(&read("effect", "[]")),
        Some("release kind and grants")
    );
    assert_eq!(
        world_after(&read("events", "[]")),
        Some("release kind and grants")
    );
}

#[test]
fn i27_an_unknown_stored_enum_text_fails_the_open() {
    let read_attempt = |outcome: &str| {
        format!(
            "{READ_REQUEST} {} INSERT INTO read_attempts (request_id, number, \
             authorization_id, started_at_ms, finished_at_ms, outcome) VALUES ('request-r', \
             1, 'authorization-1', 1795190400000, 1795190400000, '{outcome}');",
            authorization_of("request-r")
        )
    };
    let system_proof = |action_kind: &str, prover_kind: &str| {
        format!(
            "INSERT INTO system_proofs (proof_id, action_kind, account_id, action_digest, \
             prover_kind, record, recorded_at_ms) VALUES ('proof-s', '{action_kind}', \
             'account-1', 'sha256:c', '{prover_kind}', '{{}}', 1795190400000);"
        )
    };
    let cases = [
        (
            format!(
                "{READ_REQUEST} {}",
                held("request-r", "events", "'expired'")
            ),
            None,
        ),
        (
            format!("{READ_REQUEST} {}", held("request-r", "calendars", "NULL")),
            Some(()),
        ),
        (
            format!("{READ_REQUEST} {}", held("request-r", "events", "'lost'")),
            Some(()),
        ),
        (
            format!(
                "{READ_REQUEST} {}",
                released("request-r", "events", "[\"grant-1\"]")
            ),
            None,
        ),
        (
            format!(
                "{READ_REQUEST} {}",
                released("request-r", "lost", "[\"grant-1\"]")
            ),
            Some(()),
        ),
        (read_attempt("no_answer_in_time"), None),
        (read_attempt("lost"), Some(())),
        (system_proof("list_calendars", "synthetic"), None),
        (system_proof("lost", "isabelle"), Some(())),
        (system_proof("refresh", "lost"), Some(())),
        (observation("reconcile", "absent", "NULL"), None),
        (observation("lost", "found", "NULL"), Some(())),
        (observation("observe", "lost", "NULL"), Some(())),
        (
            create_effect(
                ", notification, resolution_cause",
                ", 'not_requested', 'reads_failed'",
            ),
            None,
        ),
        (create_effect(", notification", ", 'lost'"), Some(())),
        (create_effect(", resolution_cause", ", 'lost'"), Some(())),
    ];
    for (sql, refused) in cases {
        assert_eq!(
            world_after(&sql),
            refused.map(|()| "stored enum text"),
            "{sql}"
        );
    }
}

#[test]
fn i28_an_owner_s_resolution_without_its_cause_fails_the_open() {
    let moved = |state: &str, terminal: u8| {
        format!(
            "UPDATE requests SET state = '{state}', terminal = {terminal} \
             WHERE request_id = 'request-1';"
        )
    };
    let check = Some("owner's resolution without its cause");
    assert_eq!(world_after(&moved("needs_owner_resolution", 0)), check);
    assert_eq!(world_after(&moved("resolved_as_applied", 1)), check);
    assert_eq!(world_after(&moved("resolved_as_absent", 1)), check);
    let sql = format!(
        "{} {}",
        moved("needs_owner_resolution", 0),
        create_effect("", "")
    );
    assert_eq!(world_after(&sql), check);
    let sql = format!(
        "{} {}",
        moved("needs_owner_resolution", 0),
        create_effect(", resolution_cause", ", 'found_gone'")
    );
    assert_eq!(world_after(&sql), None);
}
