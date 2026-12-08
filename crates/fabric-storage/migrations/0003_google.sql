-- Store schema version 3: the Google side of an account (phase 2 design, section A.5). Only adds (A.2 R1).
-- No CHECK lists values or fixes a text format (R4); apply and the open invariants check them.

-- The Google side of an account (W05 ST1). An account with no row here is not a Google account. Holds no token.
CREATE TABLE provider_accounts (
  account_id TEXT PRIMARY KEY REFERENCES accounts,
  revision INTEGER NOT NULL CHECK (revision >= 1),
  subject TEXT,                              -- Google's subject; null until the first Connected outcome
  record TEXT NOT NULL) STRICT;              -- ProviderAccountRow
CREATE UNIQUE INDEX provider_accounts_subject ON provider_accounts(subject) WHERE subject IS NOT NULL;

-- A calendar of a Google account (W05 ST2). Rows are never deleted; a lost calendar is listed false.
CREATE TABLE provider_calendars (
  account_id TEXT NOT NULL REFERENCES provider_accounts,
  calendar_id TEXT NOT NULL,                 -- 'cal-' + 32 hex, made by the core
  provider_calendar_id TEXT NOT NULL,        -- Google's id; never reaches an agent or the page
  revision INTEGER NOT NULL CHECK (revision >= 1),
  record TEXT NOT NULL,                      -- ProviderCalendarRow
  PRIMARY KEY (account_id, calendar_id)) STRICT;
CREATE UNIQUE INDEX provider_calendars_google ON provider_calendars(account_id, provider_calendar_id);
