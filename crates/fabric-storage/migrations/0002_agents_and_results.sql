-- Store schema version 2: the agent channel and results (phase 2 design, section A). Only adds (A.2 R1).
-- No CHECK lists values or fixes a text format (R4); apply and the open invariants check them.

-- A pending, approved or removed agent (P1, P3). The id is the agent's id. Rows are never deleted.
CREATE TABLE enrollments (
  enrollment_id TEXT PRIMARY KEY,
  revision INTEGER NOT NULL CHECK (revision >= 1),
  state TEXT NOT NULL,                       -- pending | approved | removed
  public_key TEXT,                           -- 'ed25519:' + 64 lowercase hex; null until a key is proved
  record TEXT NOT NULL,                      -- EnrollmentRow
  added_at_ms INTEGER NOT NULL) STRICT;
CREATE UNIQUE INDEX enrollments_public_key ON enrollments(public_key) WHERE public_key IS NOT NULL;
CREATE INDEX enrollments_pending ON enrollments(added_at_ms) WHERE state = 'pending';

-- The list permission given at approval (P5). One row per agent, ever.
CREATE TABLE enrollment_grants (
  grant_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL REFERENCES agents,
  revision INTEGER NOT NULL CHECK (revision >= 1),
  record TEXT NOT NULL,                      -- contract Grant, origin Enrollment { enrollment_id }
  ended_at_ms INTEGER,
  end_reason TEXT,                           -- revoked_by_owner | agent_removed
  CHECK ((ended_at_ms IS NULL) = (end_reason IS NULL))) STRICT;
CREATE UNIQUE INDEX enrollment_grants_agent ON enrollment_grants(agent_id);

-- A read result held for its release (CD-W05 ST4 and CD-W06 LR-C4 are one thing).
CREATE TABLE held_results (
  held_result_id TEXT PRIMARY KEY,
  request_id TEXT NOT NULL UNIQUE REFERENCES requests,
  agent_id TEXT NOT NULL REFERENCES agents,
  account_id TEXT NOT NULL,
  kind TEXT NOT NULL,                        -- availability | events
  bytes INTEGER NOT NULL,
  stored_at_ms INTEGER NOT NULL,
  purge_due_at_ms INTEGER NOT NULL,
  purged_at_ms INTEGER,
  purge_cause TEXT,                          -- released | expired | account_disconnected | agent_removed
  CHECK ((purged_at_ms IS NULL) = (purge_cause IS NULL))) STRICT;
CREATE INDEX held_results_due ON held_results(purge_due_at_ms) WHERE purged_at_ms IS NULL;

-- Not projection (NOT_PROJECTION). The content of a held result; deleted by the apply of HeldResultPurged.
CREATE TABLE held_result_payloads (
  held_result_id TEXT PRIMARY KEY REFERENCES held_results,
  digest TEXT NOT NULL,                      -- sha256 of content; checked on read
  content BLOB NOT NULL) STRICT;

-- One row per release (P6).
CREATE TABLE releases (
  release_id TEXT PRIMARY KEY,
  request_id TEXT NOT NULL UNIQUE REFERENCES requests,   -- the releasing request
  subject_request_id TEXT NOT NULL REFERENCES requests,  -- whose result
  agent_id TEXT NOT NULL REFERENCES agents,
  kind TEXT NOT NULL,                        -- calendars | availability | events | effect
  proof_id TEXT NOT NULL,
  grant_ids TEXT NOT NULL,                   -- JSON list; [] only for effect
  held_result_id TEXT REFERENCES held_results,
  result_digest TEXT,                        -- calendars and effect only
  released_at_ms INTEGER NOT NULL) STRICT;
CREATE INDEX releases_subject ON releases(subject_request_id);

-- The record of a read attempt. A read uses no effects row.
CREATE TABLE read_attempts (
  request_id TEXT NOT NULL REFERENCES requests,
  number INTEGER NOT NULL CHECK (number >= 1),
  authorization_id TEXT NOT NULL UNIQUE REFERENCES authorizations,
  started_at_ms INTEGER NOT NULL,
  finished_at_ms INTEGER,
  outcome TEXT,                              -- held | stopped | stale | transient | rejected | no_answer_in_time
  PRIMARY KEY (request_id, number),
  CHECK ((finished_at_ms IS NULL) = (outcome IS NULL))) STRICT;

-- Proofs of the broker's own actions (V8). Append-only, as proof_reports.
CREATE TABLE system_proofs (
  system_proof_row INTEGER PRIMARY KEY,
  proof_id TEXT NOT NULL,                    -- not unique, as proof_reports.proof_id
  action_kind TEXT NOT NULL,                 -- refresh | reconcile | list_calendars
  account_id TEXT NOT NULL,
  serves_request_id TEXT REFERENCES requests,
  action_digest TEXT NOT NULL,
  prover_kind TEXT NOT NULL,
  record TEXT NOT NULL,                      -- SystemProofRecord
  recorded_at_ms INTEGER NOT NULL) STRICT;
CREATE INDEX system_proofs_id ON system_proofs(proof_id);
CREATE INDEX system_proofs_request ON system_proofs(serves_request_id) WHERE serves_request_id IS NOT NULL;
CREATE TRIGGER system_proofs_no_update BEFORE UPDATE ON system_proofs BEGIN SELECT RAISE(ABORT, 'append-only'); END;
CREATE TRIGGER system_proofs_no_delete BEFORE DELETE ON system_proofs BEGIN SELECT RAISE(ABORT, 'append-only'); END;

-- What the broker saw at the provider (observe and reconcile reads).
CREATE TABLE observations (
  observation_id TEXT PRIMARY KEY,
  request_id TEXT NOT NULL REFERENCES requests,
  purpose TEXT NOT NULL,                     -- observe | reconcile
  proof_id TEXT NOT NULL,
  account_id TEXT NOT NULL,
  calendar_id TEXT NOT NULL,
  event_id TEXT NOT NULL,
  outcome TEXT NOT NULL,                     -- found | cancelled | absent
  revision TEXT,
  facts TEXT,                                -- ObservedEvent, observe and found only
  matches_approved INTEGER,                  -- reconcile and found only
  evidence_id TEXT,                          -- names observation_evidence; no foreign key (R4)
  observed_at_ms INTEGER NOT NULL) STRICT;
CREATE INDEX observations_request ON observations(request_id, observed_at_ms);
CREATE INDEX observations_event ON observations(account_id, calendar_id, event_id, observed_at_ms);

-- Not projection (NOT_PROJECTION). The event as the provider returned it and its before-image.
CREATE TABLE observation_evidence (
  evidence_id TEXT PRIMARY KEY,
  digest TEXT NOT NULL,
  content BLOB NOT NULL) STRICT;

-- The event of an applied change (P4), and whether invitations were sent.
ALTER TABLE effects ADD COLUMN event_id_after TEXT;
ALTER TABLE effects ADD COLUMN revision_after TEXT;
ALTER TABLE effects ADD COLUMN notification TEXT;  -- sent | not_requested | unknown
ALTER TABLE effects ADD COLUMN evidence_id_after TEXT;  -- V23's returned event (B.14); no foreign key (R4)
ALTER TABLE effects ADD COLUMN resolution_cause TEXT;   -- ResolutionCause (D.7.6), set once at the owner's move
