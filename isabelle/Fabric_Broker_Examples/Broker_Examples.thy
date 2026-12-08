theory Broker_Examples
  imports "Fabric_Broker.Fabric_Broker"
begin

section \<open>Worked cases of the broker's rules\<close>

text \<open>
  Each lemma is one concrete situation with the outcome the frozen matrix requires
  (plan section 7, ADR-108 D2), proven when the session builds. A case that is not permitted
  also names the first rule that fails, since that is the rule the interface shows. The cases
  are written by hand, apart from the Rust code that renders real contexts, so they also say
  what that code must produce.

  Accounts, calendars, grants and digests are synthetic. Character-code lists stand for
  addresses and for the provider's ids; their content does not matter, only whether two of
  them are equal.
\<close>

subsection \<open>A base situation\<close>

text \<open>
  One connected account with four selected calendars: Agent Drafts, the owner's own calendar, a
  shared calendar the owner may write, and one the owner may only read. The agent has a live
  session and no grant. The time is 1000 ms after the session was last active.
\<close>

definition cals :: "calendar list" where
  "cals =
     [\<lparr>cal_account = ''acct-1'', cal_id = ''drafts'', cal_writable = True, cal_drafts = True\<rparr>,
      \<lparr>cal_account = ''acct-1'', cal_id = ''primary'', cal_writable = True, cal_drafts = False\<rparr>,
      \<lparr>cal_account = ''acct-1'', cal_id = ''team'', cal_writable = True, cal_drafts = False\<rparr>,
      \<lparr>cal_account = ''acct-1'', cal_id = ''readonly'', cal_writable = False, cal_drafts = False\<rparr>]"

definition base :: broker_context where
  "base =
     \<lparr>ctx_actor = Agent ''agent-1'', ctx_paused = False, ctx_now = 1000,
      ctx_session = Some (''session-1'', 0), ctx_profile = careful, ctx_connected = [''acct-1''],
      ctx_calendars = cals, ctx_warning_calendars = [], ctx_grants = [], ctx_recipient_sets = [],
      ctx_event = None, ctx_digest = ''d-this'', ctx_relied = [], ctx_result_held = False,
      ctx_pending_effects = [], ctx_pause_epoch = 0, ctx_revocation_epoch = 0\<rparr>"

text \<open>The owner's approval of exactly the action being checked, not yet used.\<close>

definition approval :: "grant" where
  "approval =
     \<lparr>g_id = ''g-approval'', g_tools = [], g_duration = One_request ''d-this'' False,
      g_ended = False, g_calendars = [], g_window = None, g_fields = [], g_recipients = None,
      g_send_updates = None\<rparr>"

text \<open>A standing grant with an empty scope; the cases fill in what they need.\<close>

definition standing_grant :: "grant" where
  "standing_grant =
     \<lparr>g_id = ''g-standing'', g_tools = [], g_duration = Until_revoked, g_ended = False,
      g_calendars = [], g_window = None, g_fields = [], g_recipients = None,
      g_send_updates = None\<rparr>"

text \<open>People: Bob and Carol are in the recipient set "team"; Dan is in no set.\<close>

definition bob :: recipient where "bob = \<lparr>rc_address = [1], rc_domain = [10]\<rparr>"
definition carol :: recipient where "carol = \<lparr>rc_address = [2], rc_domain = [10]\<rparr>"
definition dan :: recipient where "dan = \<lparr>rc_address = [3], rc_domain = [11]\<rparr>"

definition team :: recipient_set where
  "team = \<lparr>rs_id = ''set-team'', rs_members = [[1], [2]], rs_domains = []\<rparr>"

text \<open>An ordinary event Fabric created, with no attendees, at revision [7].\<close>

definition own_event :: event where
  "own_event =
     \<lparr>ev_id = [100], ev_revision = [7], ev_fabric_created = True, ev_recurring = False,
      ev_default_type = True, ev_timed = True, ev_invitation = False, ev_attendees = [],
      ev_occurrence = None\<rparr>"

text \<open>A profile no built-in one allows: every row a custom profile may set is set to Allows.\<close>

definition widest :: profile where
  "widest = \<lparr>p_list = Allows, p_read = Allows, p_drafts = Allows, p_existing = Allows,
     p_edit_fabric = Allows, p_edit_other = Allows, p_invite = Allows, p_respond = Allows,
     p_delete = Allows, p_sharing = Allows\<rparr>"

lemmas example_defs =
  cals_def base_def approval_def standing_grant_def bob_def carol_def dan_def team_def
  own_event_def widest_def

text \<open>
  How each case is proven: the outcome by simplification over the definitions, and the failing
  rule by showing that it fails while the rules before it hold.
\<close>

definition first_failing :: "broker_context \<Rightarrow> action \<Rightarrow> rule option" where
  "first_failing c a = (case filter (\<lambda>r. \<not> holds r c a) (block_rules @ approval_rules) of [] \<Rightarrow> None | r # _ \<Rightarrow> Some r)"

subsection \<open>Reading (CD-M01, CD-M02)\<close>

lemma availability_without_a_grant_asks:
  "outcome base (Read_availability ''acct-1'' [''primary''] 0 100) = Need_approval"
  "first_failing base (Read_availability ''acct-1'' [''primary''] 0 100) = Some Authority"
  by (simp_all add: broker_simps example_defs first_failing_def)

definition availability_grant :: "grant" where
  "availability_grant = standing_grant\<lparr>g_id := ''g-availability'',
     g_tools := [Tool_list, Tool_availability],
     g_calendars := [(''acct-1'', ''primary'')], g_window := Some (0, 1000)\<rparr>"

lemma availability_inside_a_grant_is_permitted:
  "outcome (base\<lparr>ctx_grants := [availability_grant]\<rparr>)
     (Read_availability ''acct-1'' [''primary''] 0 100) = Permit"
  "outcome (base\<lparr>ctx_grants := [availability_grant]\<rparr>) List_calendars = Permit"
  by (simp_all add: broker_simps example_defs availability_grant_def)

lemma availability_outside_the_grants_window_or_calendars_asks:
  "outcome (base\<lparr>ctx_grants := [availability_grant]\<rparr>)
     (Read_availability ''acct-1'' [''primary''] 0 1001) = Need_approval"
  "outcome (base\<lparr>ctx_grants := [availability_grant]\<rparr>)
     (Read_availability ''acct-1'' [''primary'', ''team''] 0 100) = Need_approval"
  by (simp_all add: broker_simps example_defs availability_grant_def)

text \<open>An availability grant does not let the agent read event details.\<close>

lemma an_availability_grant_does_not_cover_event_details:
  "outcome (base\<lparr>ctx_grants := [availability_grant]\<rparr>)
     (Read_events ''acct-1'' [''primary''] 0 100 [Field_time]) = Need_approval"
  by (simp add: broker_simps example_defs availability_grant_def)

definition read_grant :: "grant" where
  "read_grant = standing_grant\<lparr>g_id := ''g-read'', g_tools := [Tool_read],
     g_duration := Session ''session-1'',
     g_calendars := [(''acct-1'', ''primary'')], g_window := Some (0, 1000),
     g_fields := [Field_time, Field_title]\<rparr>"

text \<open>
  CD-M02 under Careful: once the owner approved a grant for fields and a window, reads inside
  it run for the grant's duration; a field or a time outside it asks again.
\<close>

lemma careful_reads_run_inside_the_approved_grant:
  "outcome (base\<lparr>ctx_grants := [read_grant]\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Permit"
  by (simp add: broker_simps example_defs read_grant_def)

lemma a_field_or_a_time_outside_the_grant_asks:
  "outcome (base\<lparr>ctx_grants := [read_grant]\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title, Field_attendees]) = Need_approval"
  "outcome (base\<lparr>ctx_grants := [read_grant]\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 2000 [Field_title]) = Need_approval"
  by (simp_all add: broker_simps example_defs read_grant_def)

text \<open>The session's idle timeout: 30 minutes after the last activity the grant is not live.\<close>

lemma a_session_grant_stops_at_the_idle_timeout:
  "outcome (base\<lparr>ctx_grants := [read_grant], ctx_now := 1799999\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Permit"
  "outcome (base\<lparr>ctx_grants := [read_grant], ctx_now := 1800000\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Need_approval"
  "outcome (base\<lparr>ctx_grants := [read_grant], ctx_session := Some (''session-2'', 0)\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Need_approval"
  "outcome (base\<lparr>ctx_grants := [read_grant], ctx_session := None\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Need_approval"
  by (simp_all add: broker_simps example_defs read_grant_def)

text \<open>
  Revocation and expiry between the first proof and the fresh one: a request that rests on a
  grant is blocked once that grant is not live, and the rule says why.
\<close>

lemma a_request_is_blocked_when_its_grant_is_revoked_or_expires:
  "outcome (base\<lparr>ctx_grants := [read_grant\<lparr>g_ended := True\<rparr>], ctx_relied := [''g-read'']\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Block"
  "first_failing (base\<lparr>ctx_grants := [read_grant\<lparr>g_ended := True\<rparr>], ctx_relied := [''g-read'']\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Some Relied_grant_live"
  "outcome (base\<lparr>ctx_grants := [read_grant], ctx_relied := [''g-read''], ctx_now := 1800000\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Block"
  by (simp_all add: broker_simps example_defs read_grant_def first_failing_def)

text \<open>A custom profile that blocks reads blocks them even inside a grant.\<close>

lemma a_blocked_row_is_blocked_inside_a_grant:
  "outcome (base\<lparr>ctx_grants := [read_grant], ctx_profile := careful\<lparr>p_read := Blocks\<rparr>\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Block"
  "first_failing (base\<lparr>ctx_grants := [read_grant], ctx_profile := careful\<lparr>p_read := Blocks\<rparr>\<rparr>)
     (Read_events ''acct-1'' [''primary''] 10 20 [Field_title]) = Some Mode_not_blocked"
  by (simp_all add: broker_simps example_defs read_grant_def first_failing_def)

subsection \<open>Creating (CD-M03, CD-M04)\<close>

definition create_grant :: "grant" where
  "create_grant = standing_grant\<lparr>g_id := ''g-create'', g_tools := [Tool_create],
     g_calendars := [(''acct-1'', ''drafts''), (''acct-1'', ''team'')]\<rparr>"

lemma creating_in_agent_drafts_is_allowed_in_a_grant:
  "outcome (base\<lparr>ctx_grants := [create_grant]\<rparr>) (Create_event ''acct-1'' ''drafts'') = Permit"
  "outcome base (Create_event ''acct-1'' ''drafts'') = Need_approval"
  by (simp_all add: broker_simps example_defs create_grant_def)

text \<open>
  CD-M04: under Careful a standing grant does not cover a create in an existing calendar; the
  owner approves each one. Under Flexible a grant naming the calendar covers it.
\<close>

lemma careful_asks_for_each_create_in_an_existing_calendar:
  "outcome (base\<lparr>ctx_grants := [create_grant]\<rparr>) (Create_event ''acct-1'' ''team'') = Need_approval"
  "outcome (base\<lparr>ctx_grants := [approval]\<rparr>) (Create_event ''acct-1'' ''team'') = Permit"
  by (simp_all add: broker_simps example_defs create_grant_def)

lemma flexible_allows_creates_in_the_calendars_a_grant_names:
  "outcome (base\<lparr>ctx_grants := [create_grant], ctx_profile := flexible\<rparr>)
     (Create_event ''acct-1'' ''team'') = Permit"
  "outcome (base\<lparr>ctx_grants := [create_grant], ctx_profile := flexible\<rparr>)
     (Create_event ''acct-1'' ''primary'') = Need_approval"
  by (simp_all add: broker_simps example_defs create_grant_def)

text \<open>A safer profile narrows at once: the same grant no longer covers the same action.\<close>

lemma switching_to_careful_stops_a_standing_grant:
  "outcome (base\<lparr>ctx_grants := [create_grant], ctx_profile := flexible\<rparr>)
     (Create_event ''acct-1'' ''team'') = Permit"
  "outcome (base\<lparr>ctx_grants := [create_grant], ctx_profile := careful\<rparr>)
     (Create_event ''acct-1'' ''team'') = Need_approval"
  by (simp_all add: broker_simps example_defs create_grant_def)

text \<open>What no approval can make possible.\<close>

lemma creates_that_are_blocked:
  "outcome (base\<lparr>ctx_grants := [approval]\<rparr>) (Create_event ''acct-1'' ''readonly'') = Block"
  "first_failing (base\<lparr>ctx_grants := [approval]\<rparr>) (Create_event ''acct-1'' ''readonly'') = Some Calendar_writable"
  "first_failing (base\<lparr>ctx_grants := [approval]\<rparr>) (Create_event ''acct-1'' ''unselected'') = Some Calendar_selected"
  "first_failing (base\<lparr>ctx_grants := [approval]\<rparr>) (Create_event ''acct-2'' ''primary'') = Some Account_connected"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_paused := True\<rparr>) (Create_event ''acct-1'' ''team'') = Some Agent_not_paused"
  by (simp_all add: broker_simps example_defs first_failing_def)

subsection \<open>Editing, and editing an event that has attendees (CD-M05, CD-M06, CD-M07)\<close>

definition edit_grant :: "grant" where
  "edit_grant = standing_grant\<lparr>g_id := ''g-edit'', g_tools := [Tool_update],
     g_calendars := [(''acct-1'', ''drafts''), (''acct-1'', ''team'')]\<rparr>"

definition invite_grant :: "grant" where
  "invite_grant = standing_grant\<lparr>g_id := ''g-invite'', g_tools := [Tool_invite],
     g_calendars := [(''acct-1'', ''team'')], g_recipients := Some (Sets [''set-team'']),
     g_send_updates := Some Notify_all\<rparr>"

definition edit_own :: action where
  "edit_own = Update_event ''acct-1'' ''team'' [100] [7] Notify_all"

text \<open>CD-M05 under Flexible, an event with no attendees: the grant to edit is enough.\<close>

lemma flexible_edits_a_fabric_created_event_inside_a_grant:
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [edit_grant], ctx_event := Some own_event\<rparr>)
     edit_own = Permit"
  by (simp add: broker_simps example_defs edit_grant_def edit_own_def)

text \<open>
  The combination CD-G0 asked this theory to state. The same edit of the same event, when the
  event has attendees, reaches them: it falls under the invitation row too. A grant to edit is
  not enough; with a grant for invitations whose recipient set names every attendee it is
  permitted; with one attendee outside every approved set it asks, under any profile.
\<close>

lemma an_edit_that_reaches_attendees_asks_without_invitation_authority:
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [edit_grant],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>) edit_own = Need_approval"
  "first_failing (base\<lparr>ctx_profile := flexible, ctx_grants := [edit_grant],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>) edit_own = Some No_strangers"
  by (simp_all add: broker_simps example_defs edit_grant_def edit_own_def first_failing_def)

lemma an_edit_that_reaches_approved_attendees_is_permitted:
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [edit_grant, invite_grant],
       ctx_recipient_sets := [team],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob, carol]\<rparr>)\<rparr>) edit_own = Permit"
  by (simp add: broker_simps example_defs edit_grant_def invite_grant_def edit_own_def)

lemma an_edit_that_reaches_a_stranger_asks:
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [edit_grant, invite_grant],
       ctx_recipient_sets := [team],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob, dan]\<rparr>)\<rparr>) edit_own = Need_approval"
  "first_failing (base\<lparr>ctx_profile := flexible, ctx_grants := [edit_grant, invite_grant],
       ctx_recipient_sets := [team],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob, dan]\<rparr>)\<rparr>) edit_own = Some No_strangers"
  "outcome (base\<lparr>ctx_profile := widest, ctx_grants := [edit_grant, invite_grant],
       ctx_recipient_sets := [team],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob, dan]\<rparr>)\<rparr>) edit_own = Need_approval"
  by (simp_all add: broker_simps example_defs edit_grant_def invite_grant_def edit_own_def
      first_failing_def)

text \<open>
  A grant for invitations that notifies differently does not cover the edit, and Careful asks
  for the invitation row whatever grants exist.
\<close>

lemma an_edit_that_reaches_attendees_needs_matching_notification_and_profile:
  "outcome (base\<lparr>ctx_profile := flexible,
       ctx_grants := [edit_grant, invite_grant\<lparr>g_send_updates := Some Notify_none\<rparr>],
       ctx_recipient_sets := [team],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>) edit_own = Need_approval"
  "first_failing (base\<lparr>ctx_profile := flexible,
       ctx_grants := [edit_grant, invite_grant\<lparr>g_send_updates := Some Notify_none\<rparr>],
       ctx_recipient_sets := [team],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>) edit_own = Some Invitation_authority"
  "outcome (base\<lparr>ctx_profile := careful, ctx_grants := [edit_grant, invite_grant],
       ctx_recipient_sets := [team],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>) edit_own = Need_approval"
  by (simp_all add: broker_simps example_defs edit_grant_def invite_grant_def edit_own_def
      first_failing_def)

text \<open>The owner's approval of exactly this edit covers both rows: the card showed who is reached.\<close>

lemma the_owners_approval_of_the_edit_covers_both_rows:
  "outcome (base\<lparr>ctx_profile := careful, ctx_grants := [approval\<lparr>g_recipients := Some (Exact [[1]])\<rparr>],
       ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>) edit_own = Permit"
  by (simp add: broker_simps example_defs edit_own_def)

text \<open>CD-M05 under Careful: "Ask outside Drafts".\<close>

lemma careful_edits_fabric_created_events_in_drafts_only:
  "outcome (base\<lparr>ctx_grants := [edit_grant], ctx_event := Some own_event\<rparr>)
     (Update_event ''acct-1'' ''drafts'' [100] [7] Notify_none) = Permit"
  "outcome (base\<lparr>ctx_grants := [edit_grant], ctx_event := Some own_event\<rparr>) edit_own = Need_approval"
  by (simp_all add: broker_simps example_defs edit_grant_def edit_own_def)

text \<open>
  CD-M06: an event Fabric did not create asks in both built-in profiles, whatever grants
  exist; a custom profile may set the row to Allows (G0-CUSTOM).
\<close>

lemma a_pre_existing_event_asks_unless_a_custom_profile_allows:
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [edit_grant],
       ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>) edit_own = Need_approval"
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [approval],
       ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>) edit_own = Permit"
  "outcome (base\<lparr>ctx_profile := widest, ctx_grants := [edit_grant],
       ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>) edit_own = Permit"
  by (simp_all add: broker_simps example_defs edit_grant_def edit_own_def)

text \<open>A change against an old revision, or to an event that cannot be changed in version 1.\<close>

lemma edits_that_are_blocked:
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some (own_event\<lparr>ev_revision := [8]\<rparr>)\<rparr>)
     edit_own = Some Revision_current"
  "first_failing (base\<lparr>ctx_grants := [approval]\<rparr>) edit_own = Some Event_known"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some (own_event\<lparr>ev_recurring := True\<rparr>)\<rparr>)
     edit_own = Some Event_supported"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some (own_event\<lparr>ev_timed := False\<rparr>)\<rparr>)
     edit_own = Some Event_supported"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some (own_event\<lparr>ev_default_type := False\<rparr>)\<rparr>)
     edit_own = Some Event_supported"
  "outcome (base\<lparr>ctx_grants := [approval], ctx_event := Some (own_event\<lparr>ev_revision := [8]\<rparr>)\<rparr>)
     edit_own = Block"
  by (simp_all add: broker_simps example_defs edit_own_def first_failing_def)

subsection \<open>Invitations (CD-M07, G0-STRANGERS)\<close>

definition invite :: "recipient list \<Rightarrow> action" where
  "invite rs = Change_invitation ''acct-1'' ''team'' [100] [7] rs Notify_all"

lemma flexible_allows_invitations_to_an_approved_recipient_set:
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [invite_grant], ctx_recipient_sets := [team],
       ctx_event := Some own_event\<rparr>) (invite [bob, carol]) = Permit"
  by (simp add: broker_simps example_defs invite_grant_def invite_def)

lemma careful_asks_for_every_invitation:
  "outcome (base\<lparr>ctx_profile := careful, ctx_grants := [invite_grant], ctx_recipient_sets := [team],
       ctx_event := Some own_event\<rparr>) (invite [bob, carol]) = Need_approval"
  "first_failing (base\<lparr>ctx_profile := careful, ctx_grants := [invite_grant], ctx_recipient_sets := [team],
       ctx_event := Some own_event\<rparr>) (invite [bob, carol]) = Some Invitation_authority"
  by (simp_all add: broker_simps example_defs invite_grant_def invite_def first_failing_def)

text \<open>Strangers always ask: under Flexible, and under a custom profile with every row Allows.\<close>

lemma a_stranger_asks_in_every_profile:
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [invite_grant], ctx_recipient_sets := [team],
       ctx_event := Some own_event\<rparr>) (invite [bob, dan]) = Need_approval"
  "first_failing (base\<lparr>ctx_profile := flexible, ctx_grants := [invite_grant], ctx_recipient_sets := [team],
       ctx_event := Some own_event\<rparr>) (invite [bob, dan]) = Some No_strangers"
  "outcome (base\<lparr>ctx_profile := widest, ctx_grants := [invite_grant], ctx_recipient_sets := [team],
       ctx_event := Some own_event\<rparr>) (invite [bob, dan]) = Need_approval"
  by (simp_all add: broker_simps example_defs invite_grant_def invite_def first_failing_def)

text \<open>
  A domain in a recipient set covers every address of that domain; removing an attendee who
  is a stranger still reaches that stranger.
\<close>

lemma domains_and_removed_attendees:
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [invite_grant],
       ctx_recipient_sets := [team\<lparr>rs_domains := [[11]]\<rparr>], ctx_event := Some own_event\<rparr>)
     (invite [bob, dan]) = Permit"
  "outcome (base\<lparr>ctx_profile := flexible, ctx_grants := [invite_grant], ctx_recipient_sets := [team],
       ctx_event := Some (own_event\<lparr>ev_attendees := [dan]\<rparr>)\<rparr>) (invite [bob]) = Need_approval"
  by (simp_all add: broker_simps example_defs invite_grant_def invite_def)

text \<open>The owner's approval of exactly this invitation names its recipients, so it is permitted.\<close>

lemma the_owners_approval_of_an_invitation_to_a_stranger:
  "outcome (base\<lparr>ctx_grants := [approval\<lparr>g_recipients := Some (Exact [[1], [3]])\<rparr>],
       ctx_event := Some own_event\<rparr>) (invite [bob, dan]) = Permit"
  "outcome (base\<lparr>ctx_grants := [approval\<lparr>g_recipients := Some (Exact [[1]])\<rparr>],
       ctx_event := Some own_event\<rparr>) (invite [bob, dan]) = Need_approval"
  by (simp_all add: broker_simps example_defs invite_def)

subsection \<open>Responding (CD-M08, CD-Q05b)\<close>

definition invitation :: event where
  "invitation = own_event\<lparr>ev_id := [200], ev_fabric_created := False, ev_invitation := True\<rparr>"

definition occurrence :: event where
  "occurrence = invitation\<lparr>ev_id := [201], ev_recurring := True, ev_occurrence := Some 5000\<rparr>"

lemma a_response_asks_in_both_built_in_profiles:
  "outcome (base\<lparr>ctx_event := Some invitation\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Accepted Notify_all) = Need_approval"
  "outcome (base\<lparr>ctx_profile := flexible, ctx_event := Some invitation\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Accepted Notify_all) = Need_approval"
  "outcome (base\<lparr>ctx_grants := [approval], ctx_event := Some invitation\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Accepted Notify_all) = Permit"
  by (simp_all add: broker_simps example_defs invitation_def)

text \<open>
  One occurrence of a recurring invitation: the instance id, the original start time and the
  revision must all be the occurrence's own. The series as a whole cannot be answered.
\<close>

lemma a_response_to_one_occurrence:
  "outcome (base\<lparr>ctx_grants := [approval], ctx_event := Some occurrence\<rparr>)
     (Respond ''acct-1'' ''primary'' (Occurrence [201] 5000 [7]) Declined Notify_all) = Permit"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some occurrence\<rparr>)
     (Respond ''acct-1'' ''primary'' (Occurrence [201] 5001 [7]) Declined Notify_all) = Some Invitation_target"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some occurrence\<rparr>)
     (Respond ''acct-1'' ''primary'' (Occurrence [201] 5000 [8]) Declined Notify_all) = Some Revision_current"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some occurrence\<rparr>)
     (Respond ''acct-1'' ''primary'' (Occurrence [202] 5000 [7]) Declined Notify_all) = Some Event_known"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some (invitation\<lparr>ev_recurring := True\<rparr>)\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Declined Notify_all) = Some Event_supported"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some own_event\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [100] [7]) Accepted Notify_all) = Some Invitation_target"
  by (simp_all add: broker_simps example_defs invitation_def occurrence_def first_failing_def)

subsection \<open>Deleting (CD-Q05a) and what is always blocked (CD-M10, G0-WARNDISC)\<close>

definition delete_own :: action where
  "delete_own = Delete_event ''acct-1'' ''team'' [100] [7] Notify_all"

lemma deleting_needs_the_owners_approval_each_time:
  "outcome (base\<lparr>ctx_grants := [approval], ctx_event := Some own_event\<rparr>) delete_own = Permit"
  "outcome (base\<lparr>ctx_profile := widest,
       ctx_grants := [standing_grant\<lparr>g_tools := [Tool_delete], g_calendars := [(''acct-1'', ''team'')],
                       g_send_updates := Some Notify_all\<rparr>],
       ctx_event := Some own_event\<rparr>) delete_own = Need_approval"
  "outcome (base\<lparr>ctx_grants := [approval\<lparr>g_duration := One_request ''d-this'' True\<rparr>],
       ctx_event := Some own_event\<rparr>) delete_own = Need_approval"
  "outcome (base\<lparr>ctx_grants := [approval\<lparr>g_duration := One_request ''d-other'' False\<rparr>],
       ctx_event := Some own_event\<rparr>) delete_own = Need_approval"
  by (simp_all add: broker_simps example_defs delete_own_def)

lemma only_events_fabric_created_are_deleted:
  "outcome (base\<lparr>ctx_grants := [approval], ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>)
     delete_own = Block"
  "first_failing (base\<lparr>ctx_grants := [approval], ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>)
     delete_own = Some Fabric_created"
  by (simp_all add: broker_simps example_defs delete_own_def first_failing_def)

lemma calendars_and_sharing_are_never_touched:
  "outcome (base\<lparr>ctx_profile := widest, ctx_grants := [approval]\<rparr>) (Delete_calendar ''acct-1'' ''team'') = Block"
  "first_failing (base\<lparr>ctx_profile := widest, ctx_grants := [approval]\<rparr>) (Change_sharing ''acct-1'' ''team'') = Some Mode_not_blocked"
  "outcome (base\<lparr>ctx_profile := widest, ctx_grants := [approval]\<rparr>) Disclose_warning = Block"
  by (simp_all add: broker_simps example_defs first_failing_def)

subsection \<open>Releasing results (plan section 9.2)\<close>

definition one_read :: "grant" where
  "one_read = approval\<lparr>g_id := ''g-read-once''\<rparr>"

definition the_read :: action where
  "the_read = Read_events ''acct-1'' [''primary''] 10 20 [Field_title]"

text \<open>
  A one-request read grant permits one release of the result. After it is used, a second
  release asks; so does a release after the session grant behind the read has ended.
\<close>

lemma a_read_result_is_released_once:
  "outcome (base\<lparr>ctx_grants := [one_read], ctx_result_held := True\<rparr>) (Disclose the_read) = Permit"
  "outcome (base\<lparr>ctx_grants := [one_read\<lparr>g_duration := One_request ''d-this'' True\<rparr>],
       ctx_result_held := True\<rparr>) (Disclose the_read) = Need_approval"
  "outcome (base\<lparr>ctx_grants := [read_grant\<lparr>g_ended := True\<rparr>], ctx_result_held := True\<rparr>)
     (Disclose the_read) = Need_approval"
  "outcome (base\<lparr>ctx_grants := [read_grant], ctx_result_held := True\<rparr>) (Disclose the_read) = Permit"
  by (simp_all add: broker_simps example_defs one_read_def the_read_def read_grant_def)

lemma releases_that_are_blocked:
  "first_failing (base\<lparr>ctx_grants := [one_read]\<rparr>) (Disclose the_read) = Some Result_held"
  "first_failing (base\<lparr>ctx_grants := [one_read], ctx_result_held := True, ctx_paused := True\<rparr>)
     (Disclose the_read) = Some Agent_not_paused"
  "first_failing (base\<lparr>ctx_grants := [one_read], ctx_result_held := True\<rparr>)
     (Disclose (Disclose the_read)) = Some Result_held"
  "first_failing (base\<lparr>ctx_grants := [one_read], ctx_result_held := True, ctx_connected := []\<rparr>)
     (Disclose the_read) = Some Account_connected"
  by (simp_all add: broker_simps example_defs one_read_def the_read_def first_failing_def)

text \<open>The outcome of a change the agent made is released without a grant, unless it is paused.\<close>

lemma the_outcome_of_a_change_is_released_to_its_agent:
  "outcome (base\<lparr>ctx_result_held := True\<rparr>) (Disclose (Create_event ''acct-1'' ''team'')) = Permit"
  "outcome (base\<lparr>ctx_result_held := True, ctx_paused := True\<rparr>)
     (Disclose (Create_event ''acct-1'' ''team'')) = Block"
  by (simp_all add: broker_simps example_defs)

text \<open>
  For a read, while its result is held, the release of the result has the outcome of the read
  itself. So a permit of the read is a permit of its release.
\<close>

lemma a_read_permit_is_its_release:
  assumes "is_read a" and "ctx_result_held c"
  shows "outcome c (Disclose a) = outcome c a"
  using assms by (cases a) (simp_all add: outcome_def block_rules_def approval_rules_def holds_def)

subsection \<open>The broker's own reads (plan sections 8 and 11)\<close>

definition system :: broker_context where
  "system = base\<lparr>ctx_actor := System, ctx_paused := True, ctx_session := None\<rparr>"

text \<open>
  A refresh needs a calendar the owner selected, or one chosen for warnings. A reconciliation
  read needs a change the broker handed to Google and has not seen applied; pausing the agent
  does not stop it. An agent can ask for neither.
\<close>

lemma the_brokers_own_reads:
  "outcome system (System_refresh ''acct-1'' ''primary'') = Permit"
  "outcome (system\<lparr>ctx_warning_calendars := [(''acct-1'', ''private'')]\<rparr>)
     (System_refresh ''acct-1'' ''private'') = Permit"
  "first_failing system (System_refresh ''acct-1'' ''private'') = Some System_authority"
  "outcome (system\<lparr>ctx_pending_effects := [(''acct-1'', ''team'', [100])]\<rparr>)
     (System_reconcile ''acct-1'' ''team'' [100]) = Permit"
  "first_failing system (System_reconcile ''acct-1'' ''team'' [100]) = Some System_authority"
  "first_failing base (System_refresh ''acct-1'' ''primary'') = Some Actor"
  "first_failing system (Create_event ''acct-1'' ''team'') = Some Actor"
  by (simp_all add: broker_simps example_defs system_def first_failing_def)

text \<open>
  A list of an account's calendars names no calendar, so it needs only a connected account;
  pausing the agent does not stop it either. An agent cannot ask for it.
\<close>

lemma the_brokers_list_of_an_accounts_calendars:
  "outcome system (System_list ''acct-1'') = Permit"
  "first_failing system (System_list ''acct-2'') = Some System_authority"
  "first_failing base (System_list ''acct-1'') = Some Actor"
  by (simp_all add: broker_simps example_defs system_def first_failing_def)

text \<open>
  The same for every context. The broker's list is permitted exactly when the account is
  connected, as long as no grant is relied on; an agent's is always blocked.
\<close>

lemma the_brokers_list_needs_a_connected_account:
  assumes "ctx_actor c = System" and "ctx_relied c = []"
  shows "outcome c (System_list acct) =
           (if acct \<in> set (ctx_connected c) then Permit else Block)"
  using assms by (simp add: outcome_def block_rules_def approval_rules_def holds_def)

lemma an_agent_cannot_list_an_accounts_calendars:
  assumes "ctx_actor c \<noteq> System"
  shows "outcome c (System_list acct) = Block"
  using assms by (simp add: agents_cannot_run_system_actions)

subsection \<open>What a lasting approval is worth (contract README, section 10)\<close>

text \<open>
  When the owner approves a request for a session or until revoked, the broker makes a grant
  shaped like the request: its one tool, its calendar, its window and fields for a read, who is
  notified for a change, and the recipients for an invitation. Each case below is the broker's
  fresh proof right after such an approval: that grant is the only grant of the context, and
  the request rests on it. Where the outcome is Permit, a lasting approval serves a request of
  that kind. Where the request asks again, only an approval of this one request serves it.
  Every case is stated for a grant until revoked and for a grant of the live session.

  Two profiles stand for the two modes a row can have besides Blocks. In widest, every row a
  profile may set is Allows; in asking, every one is Asks.
\<close>

definition asking :: profile where
  "asking = \<lparr>p_list = Asks, p_read = Asks, p_drafts = Asks, p_existing = Asks,
     p_edit_fabric = Asks, p_edit_other = Asks, p_invite = Asks, p_respond = Asks,
     p_delete = Asks, p_sharing = Blocks\<rparr>"

definition lasting :: "tool \<Rightarrow> string \<Rightarrow> grant" where
  "lasting t cal = standing_grant\<lparr>g_id := ''g-lasting'', g_tools := [t],
     g_calendars := [(''acct-1'', cal)]\<rparr>"

definition for_session :: "grant \<Rightarrow> grant" where
  "for_session g = g\<lparr>g_duration := Session ''session-1''\<rparr>"

definition after_approval :: "profile \<Rightarrow> grant \<Rightarrow> broker_context" where
  "after_approval p g = base\<lparr>ctx_profile := p, ctx_grants := [g], ctx_relied := [''g-lasting'']\<rparr>"

definition lasting_availability :: grant where
  "lasting_availability = (lasting Tool_availability ''primary'')\<lparr>g_window := Some (0, 100)\<rparr>"

definition lasting_read :: grant where
  "lasting_read = (lasting Tool_read ''primary'')
     \<lparr>g_window := Some (0, 100), g_fields := [Field_time, Field_title]\<rparr>"

definition lasting_edit :: "string \<Rightarrow> send_updates \<Rightarrow> grant" where
  "lasting_edit cal su = (lasting Tool_update cal)\<lparr>g_send_updates := Some su\<rparr>"

definition lasting_invitation :: grant where
  "lasting_invitation = (lasting Tool_invite ''team'')
     \<lparr>g_recipients := Some (Exact [[1], [3]]), g_send_updates := Some Notify_all\<rparr>"

definition lasting_response :: grant where
  "lasting_response = (lasting Tool_respond ''primary'')\<lparr>g_send_updates := Some Notify_all\<rparr>"

definition lasting_delete :: grant where
  "lasting_delete = (lasting Tool_delete ''team'')\<lparr>g_send_updates := Some Notify_all\<rparr>"

lemmas lasting_defs =
  asking_def lasting_def for_session_def after_approval_def lasting_availability_def
  lasting_read_def lasting_edit_def lasting_invitation_def lasting_response_def
  lasting_delete_def edit_own_def delete_own_def invite_def invitation_def

text \<open>Availability (CD-M01).\<close>

lemma a_lasting_approval_of_availability_serves_under_allow:
  "outcome (after_approval widest lasting_availability)
     (Read_availability ''acct-1'' [''primary''] 0 100) = Permit"
  "outcome (after_approval widest (for_session lasting_availability))
     (Read_availability ''acct-1'' [''primary''] 0 100) = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_availability_does_not_serve_under_ask:
  "outcome (after_approval asking lasting_availability)
     (Read_availability ''acct-1'' [''primary''] 0 100) = Need_approval"
  "first_failing (after_approval asking lasting_availability)
     (Read_availability ''acct-1'' [''primary''] 0 100) = Some Authority"
  "outcome (after_approval asking (for_session lasting_availability))
     (Read_availability ''acct-1'' [''primary''] 0 100) = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

text \<open>Event details (CD-M02): under Asks too, reads run inside the approved grant.\<close>

lemma a_lasting_approval_of_a_read_serves_under_allow:
  "outcome (after_approval widest lasting_read)
     (Read_events ''acct-1'' [''primary''] 0 100 [Field_time, Field_title]) = Permit"
  "outcome (after_approval widest (for_session lasting_read))
     (Read_events ''acct-1'' [''primary''] 0 100 [Field_time, Field_title]) = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_a_read_serves_under_ask:
  "outcome (after_approval asking lasting_read)
     (Read_events ''acct-1'' [''primary''] 0 100 [Field_time, Field_title]) = Permit"
  "outcome (after_approval asking (for_session lasting_read))
     (Read_events ''acct-1'' [''primary''] 0 100 [Field_time, Field_title]) = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

text \<open>Creating (CD-M03, CD-M04).\<close>

lemma a_lasting_approval_of_a_create_in_agent_drafts_serves_under_allow:
  "outcome (after_approval widest (lasting Tool_create ''drafts''))
     (Create_event ''acct-1'' ''drafts'') = Permit"
  "outcome (after_approval widest (for_session (lasting Tool_create ''drafts'')))
     (Create_event ''acct-1'' ''drafts'') = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_a_create_in_agent_drafts_does_not_serve_under_ask:
  "outcome (after_approval asking (lasting Tool_create ''drafts''))
     (Create_event ''acct-1'' ''drafts'') = Need_approval"
  "first_failing (after_approval asking (lasting Tool_create ''drafts''))
     (Create_event ''acct-1'' ''drafts'') = Some Authority"
  "outcome (after_approval asking (for_session (lasting Tool_create ''drafts'')))
     (Create_event ''acct-1'' ''drafts'') = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

lemma a_lasting_approval_of_a_create_in_another_calendar_serves_under_allow:
  "outcome (after_approval widest (lasting Tool_create ''team''))
     (Create_event ''acct-1'' ''team'') = Permit"
  "outcome (after_approval widest (for_session (lasting Tool_create ''team'')))
     (Create_event ''acct-1'' ''team'') = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_a_create_in_another_calendar_does_not_serve_under_ask:
  "outcome (after_approval asking (lasting Tool_create ''team''))
     (Create_event ''acct-1'' ''team'') = Need_approval"
  "first_failing (after_approval asking (lasting Tool_create ''team''))
     (Create_event ''acct-1'' ''team'') = Some Authority"
  "outcome (after_approval asking (for_session (lasting Tool_create ''team'')))
     (Create_event ''acct-1'' ''team'') = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

text \<open>Editing an event Fabric created that has no attendees (CD-M05): under Asks a lasting
  approval serves in Agent Drafts and nowhere else.\<close>

lemma a_lasting_approval_of_an_edit_in_agent_drafts_serves_under_allow:
  "outcome ((after_approval widest (lasting_edit ''drafts'' Notify_none))\<lparr>ctx_event := Some own_event\<rparr>)
     (Update_event ''acct-1'' ''drafts'' [100] [7] Notify_none) = Permit"
  "outcome ((after_approval widest (for_session (lasting_edit ''drafts'' Notify_none)))\<lparr>ctx_event := Some own_event\<rparr>)
     (Update_event ''acct-1'' ''drafts'' [100] [7] Notify_none) = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_an_edit_in_agent_drafts_serves_under_ask:
  "outcome ((after_approval asking (lasting_edit ''drafts'' Notify_none))\<lparr>ctx_event := Some own_event\<rparr>)
     (Update_event ''acct-1'' ''drafts'' [100] [7] Notify_none) = Permit"
  "outcome ((after_approval asking (for_session (lasting_edit ''drafts'' Notify_none)))\<lparr>ctx_event := Some own_event\<rparr>)
     (Update_event ''acct-1'' ''drafts'' [100] [7] Notify_none) = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_an_edit_outside_agent_drafts_serves_under_allow:
  "outcome ((after_approval widest (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some own_event\<rparr>)
     edit_own = Permit"
  "outcome ((after_approval widest (for_session (lasting_edit ''team'' Notify_all)))\<lparr>ctx_event := Some own_event\<rparr>)
     edit_own = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_an_edit_outside_agent_drafts_does_not_serve_under_ask:
  "outcome ((after_approval asking (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some own_event\<rparr>)
     edit_own = Need_approval"
  "first_failing ((after_approval asking (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some own_event\<rparr>)
     edit_own = Some Authority"
  "outcome ((after_approval asking (for_session (lasting_edit ''team'' Notify_all)))\<lparr>ctx_event := Some own_event\<rparr>)
     edit_own = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

text \<open>Editing an event Fabric did not create (CD-M06).\<close>

lemma a_lasting_approval_of_an_edit_of_a_pre_existing_event_serves_under_allow:
  "outcome ((after_approval widest (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>)
     edit_own = Permit"
  "outcome ((after_approval widest (for_session (lasting_edit ''team'' Notify_all)))\<lparr>ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>)
     edit_own = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_an_edit_of_a_pre_existing_event_does_not_serve_under_ask:
  "outcome ((after_approval asking (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>)
     edit_own = Need_approval"
  "first_failing ((after_approval asking (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>)
     edit_own = Some Authority"
  "outcome ((after_approval asking (for_session (lasting_edit ''team'' Notify_all)))\<lparr>ctx_event := Some (own_event\<lparr>ev_fabric_created := False\<rparr>)\<rparr>)
     edit_own = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

text \<open>
  An edit of an event that has attendees reaches them, so it falls under the row for
  invitations too (CD-M07). The grant of an approved edit names neither the invitation tool nor
  any recipient, so it never serves the next such edit, whatever the two rows say.
\<close>

lemma a_lasting_approval_of_an_edit_that_reaches_attendees_never_serves:
  "outcome ((after_approval widest (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>)
     edit_own = Need_approval"
  "first_failing ((after_approval widest (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>)
     edit_own = Some No_strangers"
  "outcome ((after_approval widest (for_session (lasting_edit ''team'' Notify_all)))\<lparr>ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>)
     edit_own = Need_approval"
  "outcome ((after_approval (widest\<lparr>p_invite := Asks\<rparr>) (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>)
     edit_own = Need_approval"
  "outcome ((after_approval (asking\<lparr>p_invite := Allows\<rparr>) (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>)
     edit_own = Need_approval"
  "outcome ((after_approval asking (lasting_edit ''team'' Notify_all))\<lparr>ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>)
     edit_own = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

text \<open>Invitations (CD-M07). The grant carries the approved attendees as exact addresses. Under
  Allows it serves a later invitation of the same people on that calendar; under Asks every
  invitation asks.\<close>

lemma a_lasting_approval_of_an_invitation_serves_under_allow:
  "outcome ((after_approval widest lasting_invitation)\<lparr>ctx_event := Some own_event\<rparr>)
     (invite [bob, dan]) = Permit"
  "outcome ((after_approval widest (for_session lasting_invitation))\<lparr>ctx_event := Some own_event\<rparr>)
     (invite [bob, dan]) = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_an_invitation_does_not_serve_under_ask:
  "outcome ((after_approval asking lasting_invitation)\<lparr>ctx_event := Some own_event\<rparr>)
     (invite [bob, dan]) = Need_approval"
  "first_failing ((after_approval asking lasting_invitation)\<lparr>ctx_event := Some own_event\<rparr>)
     (invite [bob, dan]) = Some Invitation_authority"
  "outcome ((after_approval asking (for_session lasting_invitation))\<lparr>ctx_event := Some own_event\<rparr>)
     (invite [bob, dan]) = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

text \<open>Responding (CD-M08).\<close>

lemma a_lasting_approval_of_a_response_serves_under_allow:
  "outcome ((after_approval widest lasting_response)\<lparr>ctx_event := Some invitation\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Accepted Notify_all) = Permit"
  "outcome ((after_approval widest (for_session lasting_response))\<lparr>ctx_event := Some invitation\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Accepted Notify_all) = Permit"
  by (simp_all add: broker_simps example_defs lasting_defs)

lemma a_lasting_approval_of_a_response_does_not_serve_under_ask:
  "outcome ((after_approval asking lasting_response)\<lparr>ctx_event := Some invitation\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Accepted Notify_all) = Need_approval"
  "first_failing ((after_approval asking lasting_response)\<lparr>ctx_event := Some invitation\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Accepted Notify_all) = Some Authority"
  "outcome ((after_approval asking (for_session lasting_response))\<lparr>ctx_event := Some invitation\<rparr>)
     (Respond ''acct-1'' ''primary'' (Whole_event [200] [7]) Accepted Notify_all) = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

text \<open>Deleting always asks (CD-Q05a): no lasting approval serves it, in any profile.\<close>

lemma a_lasting_approval_of_a_delete_never_serves:
  "outcome ((after_approval asking lasting_delete)\<lparr>ctx_event := Some own_event\<rparr>)
     delete_own = Need_approval"
  "first_failing ((after_approval asking lasting_delete)\<lparr>ctx_event := Some own_event\<rparr>)
     delete_own = Some Authority"
  "outcome ((after_approval asking (for_session lasting_delete))\<lparr>ctx_event := Some own_event\<rparr>)
     delete_own = Need_approval"
  "outcome ((after_approval widest lasting_delete)\<lparr>ctx_event := Some own_event\<rparr>)
     delete_own = Need_approval"
  by (simp_all add: broker_simps example_defs lasting_defs first_failing_def)

subsection \<open>Which grants a permitted action rests on\<close>

text \<open>
  A check also proves, for every grant of the agent, whether it authorizes the action. The
  broker takes the grants a request rests on from that proof, and names them again in the
  fresh proof before the change is sent.
\<close>

definition both_edit_grants :: broker_context where
  "both_edit_grants = base\<lparr>ctx_profile := flexible, ctx_grants := [edit_grant, invite_grant],
     ctx_recipient_sets := [team], ctx_event := Some (own_event\<lparr>ev_attendees := [bob]\<rparr>)\<rparr>"

lemma an_edit_that_reaches_attendees_rests_on_two_grants:
  "authorizes both_edit_grants edit_own edit_grant"
  "authorizes both_edit_grants edit_own invite_grant"
  "outcome both_edit_grants edit_own = Permit"
  by (simp_all add: broker_simps example_defs edit_grant_def invite_grant_def edit_own_def
      both_edit_grants_def)

lemma only_the_grants_that_cover_the_action_authorize_it:
  "\<not> authorizes (base\<lparr>ctx_grants := [availability_grant, read_grant]\<rparr>) the_read availability_grant"
  "authorizes (base\<lparr>ctx_grants := [availability_grant, read_grant]\<rparr>) the_read read_grant"
  "\<not> authorizes (base\<lparr>ctx_grants := [create_grant]\<rparr>) (Create_event ''acct-1'' ''team'') create_grant"
  "authorizes (base\<lparr>ctx_grants := [create_grant], ctx_profile := flexible\<rparr>)
     (Create_event ''acct-1'' ''team'') create_grant"
  by (simp_all add: broker_simps example_defs availability_grant_def read_grant_def the_read_def
      create_grant_def)

lemma the_owners_approval_authorizes_until_it_is_used:
  "authorizes (base\<lparr>ctx_grants := [approval], ctx_event := Some own_event\<rparr>) delete_own approval"
  "\<not> authorizes (base\<lparr>ctx_event := Some own_event\<rparr>) delete_own
     (approval\<lparr>g_duration := One_request ''d-this'' True\<rparr>)"
  "\<not> authorizes (base\<lparr>ctx_event := Some own_event\<rparr>) delete_own
     (approval\<lparr>g_duration := One_request ''d-other'' False\<rparr>)"
  by (simp_all add: broker_simps example_defs delete_own_def)

text \<open>The outcome of a change is released without a grant, so no grant authorizes that release.\<close>

lemma releasing_the_outcome_of_a_change_rests_on_no_grant:
  "\<not> authorizes (base\<lparr>ctx_grants := [approval], ctx_result_held := True\<rparr>)
     (Disclose (Create_event ''acct-1'' ''team'')) approval"
  by (simp add: broker_simps example_defs)

text \<open>
  A request that rests on two grants is blocked as soon as one of them ends, and the rule says
  why.
\<close>

lemma a_request_resting_on_two_grants_is_blocked_when_one_ends:
  "outcome (both_edit_grants\<lparr>ctx_relied := [''g-edit'', ''g-invite'']\<rparr>) edit_own = Permit"
  "outcome (both_edit_grants\<lparr>ctx_grants := [edit_grant, invite_grant\<lparr>g_ended := True\<rparr>],
       ctx_relied := [''g-edit'', ''g-invite'']\<rparr>) edit_own = Block"
  "first_failing (both_edit_grants\<lparr>ctx_grants := [edit_grant, invite_grant\<lparr>g_ended := True\<rparr>],
       ctx_relied := [''g-edit'', ''g-invite'']\<rparr>) edit_own = Some Relied_grant_live"
  by (simp_all add: broker_simps example_defs edit_grant_def invite_grant_def edit_own_def
      both_edit_grants_def first_failing_def)

subsection \<open>The list of calendars and a grant for the list alone (phase 2 design, C.4)\<close>

text \<open>
  When the owner approves an agent, the broker gives it one grant: the list tool alone, until
  revoked, with a scope that names no calendar and with no recipient rule. It is the approval
  of no request.
\<close>

definition list_grant :: grant where
  "list_grant = standing_grant\<lparr>g_id := ''g-list'', g_tools := [Tool_list]\<rparr>"

text \<open>
  Without a live grant that names the list tool, a list of the agent's calendars asks, under
  Allows and under Asks.
\<close>

lemma a_list_without_a_list_grant_asks:
  "outcome base List_calendars = Need_approval"
  "first_failing base List_calendars = Some Authority"
  "outcome (base\<lparr>ctx_profile := asking\<rparr>) List_calendars = Need_approval"
  "outcome (base\<lparr>ctx_grants := [create_grant]\<rparr>) List_calendars = Need_approval"
  "outcome (base\<lparr>ctx_grants := [list_grant\<lparr>g_ended := True\<rparr>]\<rparr>)
     List_calendars = Need_approval"
  by (simp_all add: broker_simps example_defs asking_def create_grant_def list_grant_def
      first_failing_def)

text \<open>
  Under the list grant the list is permitted. The list grant authorizes it, and a grant for
  another tool does not.
\<close>

lemma a_list_under_the_list_grant_is_permitted:
  "outcome (base\<lparr>ctx_grants := [list_grant]\<rparr>) List_calendars = Permit"
  "authorizes (base\<lparr>ctx_grants := [list_grant]\<rparr>) List_calendars list_grant"
  "outcome (base\<lparr>ctx_grants := [create_grant, list_grant]\<rparr>) List_calendars = Permit"
  "\<not> authorizes (base\<lparr>ctx_grants := [create_grant, list_grant]\<rparr>) List_calendars
     create_grant"
  "authorizes (base\<lparr>ctx_grants := [create_grant, list_grant]\<rparr>) List_calendars
     list_grant"
  by (simp_all add: broker_simps example_defs create_grant_def list_grant_def)

text \<open>
  A permitted list rests on the list grant. Once that grant has ended, a list that rests on it
  is blocked.
\<close>

lemma a_permitted_list_rests_on_the_list_grant:
  "outcome (base\<lparr>ctx_grants := [list_grant], ctx_relied := [''g-list'']\<rparr>)
     List_calendars = Permit"
  "outcome
     (base\<lparr>ctx_grants := [list_grant\<lparr>g_ended := True\<rparr>],
        ctx_relied := [''g-list'']\<rparr>)
     List_calendars = Block"
  "first_failing
     (base\<lparr>ctx_grants := [list_grant\<lparr>g_ended := True\<rparr>],
        ctx_relied := [''g-list'']\<rparr>)
     List_calendars = Some Relied_grant_live"
  by (simp_all add: broker_simps example_defs list_grant_def first_failing_def)

text \<open>
  Under Asks no standing grant serves the list, so the list grant does not either. Where the
  profile blocks the row, the list is blocked.
\<close>

lemma the_list_grant_does_not_serve_under_ask:
  "outcome (base\<lparr>ctx_profile := asking, ctx_grants := [list_grant]\<rparr>) List_calendars
     = Need_approval"
  "first_failing (base\<lparr>ctx_profile := asking, ctx_grants := [list_grant]\<rparr>)
     List_calendars = Some Authority"
  "\<not> authorizes (base\<lparr>ctx_profile := asking, ctx_grants := [list_grant]\<rparr>)
     List_calendars list_grant"
  "outcome
     (base\<lparr>ctx_profile := careful\<lparr>p_list := Blocks\<rparr>,
        ctx_grants := [list_grant]\<rparr>)
     List_calendars = Block"
  "first_failing
     (base\<lparr>ctx_profile := careful\<lparr>p_list := Blocks\<rparr>,
        ctx_grants := [list_grant]\<rparr>)
     List_calendars = Some Mode_not_blocked"
  by (simp_all add: broker_simps example_defs asking_def list_grant_def first_failing_def)

text \<open>
  The list grant serves the list alone. It covers no create and no read of availability, and
  next to another grant it does not authorize what that grant covers.
\<close>

lemma the_list_grant_serves_no_other_action:
  "outcome (base\<lparr>ctx_grants := [list_grant]\<rparr>) (Create_event ''acct-1'' ''drafts'')
     = Need_approval"
  "outcome (base\<lparr>ctx_grants := [create_grant, list_grant]\<rparr>)
     (Create_event ''acct-1'' ''drafts'') = Permit"
  "authorizes (base\<lparr>ctx_grants := [create_grant, list_grant]\<rparr>)
     (Create_event ''acct-1'' ''drafts'') create_grant"
  "\<not> authorizes (base\<lparr>ctx_grants := [create_grant, list_grant]\<rparr>)
     (Create_event ''acct-1'' ''drafts'') list_grant"
  "outcome (base\<lparr>ctx_grants := [list_grant]\<rparr>)
     (Read_availability ''acct-1'' [''primary''] 0 100) = Need_approval"
  by (simp_all add: broker_simps example_defs create_grant_def list_grant_def)

text \<open>
  The same for every context. Without a live grant that names the list tool or approves
  exactly this list, a list is not permitted; when no other rule blocks it, it asks. Under
  Allows a live standing grant that names the list tool permits it and authorizes it.
\<close>

lemma a_list_without_a_list_grant_is_not_permitted:
  assumes "\<forall>g \<in> set (ctx_grants c).
             live c g \<longrightarrow> \<not> exact c g \<and> Tool_list \<notin> set (g_tools g)"
  shows "outcome c List_calendars \<noteq> Permit"
proof -
  have "\<not> holds Authority c List_calendars"
    using assms by (auto simp add: holds_def row_authorized_def)
  then show ?thesis
    by (auto simp add: permit_iff approval_rules_def)
qed

lemma a_list_without_a_list_grant_needs_approval:
  assumes "ctx_actor c \<noteq> System" and "\<not> ctx_paused c" and "ctx_relied c = []"
    and "mode_of (ctx_profile c) Row_list \<noteq> Blocks"
    and "\<forall>g \<in> set (ctx_grants c).
           live c g \<longrightarrow> \<not> exact c g \<and> Tool_list \<notin> set (g_tools g)"
  shows "outcome c List_calendars = Need_approval"
proof -
  have "\<not> holds Authority c List_calendars"
    using assms(5) by (auto simp add: holds_def row_authorized_def)
  moreover have "\<forall>r \<in> set block_rules. holds r c List_calendars"
    using assms(1-4) by (simp add: block_rules_def holds_def)
  ultimately show ?thesis
    by (auto simp add: need_approval_iff approval_rules_def)
qed

lemma a_live_list_grant_permits_the_list_under_allow:
  assumes "ctx_actor c \<noteq> System" and "\<not> ctx_paused c"
    and "mode_of (ctx_profile c) Row_list = Allows"
    and "g \<in> set (ctx_grants c)" and "live c g" and "standing g"
    and "Tool_list \<in> set (g_tools g)"
    and "\<forall>i \<in> set (ctx_relied c).
           \<exists>h \<in> set (ctx_grants c). g_id h = i \<and> live c h"
  shows "outcome c List_calendars = Permit" and "authorizes c List_calendars g"
proof -
  have "row_authorized c List_calendars Row_list"
    using assms(3-7) by (auto simp add: row_authorized_def standing_serves_def)
  then show "outcome c List_calendars = Permit"
    using assms(1-3,8)
    by (simp add: permit_iff block_rules_def approval_rules_def holds_def)
  show "authorizes c List_calendars g"
    using assms(3,5-7) by (simp add: authorizes_def standing_serves_def)
qed

text \<open>
  A grant that names only the list tool and carries no recipient rule matters to a list alone.
  So a check of any other action may be given the agent's grants without it. A grant for a
  session or until revoked is never the approval of exactly one action.
\<close>

lemma a_standing_grant_is_not_exact: "standing g \<Longrightarrow> \<not> exact c g"
  by (simp add: standing_def exact_def split: duration.splits)

lemma a_list_only_grant_covers_no_other_action:
  assumes "g_tools g = [Tool_list]" and "a \<noteq> List_calendars"
  shows "\<not> scope_covers c g r a"
  using assms by (cases a) auto

lemma a_list_only_grant_authorizes_no_other_action:
  assumes "g_tools g = [Tool_list]" and "\<not> exact c g" and "subject a \<noteq> List_calendars"
  shows "\<not> authorizes c a g"
  using assms a_list_only_grant_covers_no_other_action[of g "subject a"]
  by (auto simp add: authorizes_def)

text \<open>
  No condition reads the agent's grants, apart from the three that look for a grant.
\<close>

lemma live_ignores_grants: "live (c\<lparr>ctx_grants := gs\<rparr>) g = live c g"
  by (simp add: live_def session_live_def split: duration.split option.split prod.split)

lemma exact_ignores_grants: "exact (c\<lparr>ctx_grants := gs\<rparr>) g = exact c g"
  by (simp add: exact_def split: duration.split)

lemma calendar_conditions_ignore_grants:
  "selected (c\<lparr>ctx_grants := gs\<rparr>) k = selected c k"
  "writable (c\<lparr>ctx_grants := gs\<rparr>) k = writable c k"
  "drafts (c\<lparr>ctx_grants := gs\<rparr>) k = drafts c k"
  "in_drafts (c\<lparr>ctx_grants := gs\<rparr>) a = in_drafts c a"
  by (simp_all add: selected_def writable_def drafts_def in_drafts_def)

lemma event_conditions_ignore_grants:
  "fabric_created (c\<lparr>ctx_grants := gs\<rparr>) = fabric_created c"
  "attendees (c\<lparr>ctx_grants := gs\<rparr>) = attendees c"
  by (simp_all add: fabric_created_def attendees_def)

lemma recipient_conditions_ignore_grants:
  "in_rule (c\<lparr>ctx_grants := gs\<rparr>) x r = in_rule c x r"
  "covers_recipients (c\<lparr>ctx_grants := gs\<rparr>) g rs = covers_recipients c g rs"
  by (simp_all add: in_rule_def covers_recipients_def split: recipient_rule.split option.split)

lemma standing_serves_ignores_grants:
  "standing_serves (c\<lparr>ctx_grants := gs\<rparr>) a r = standing_serves c a r"
  by (simp add: standing_serves_def calendar_conditions_ignore_grants split: mode.split)

lemma rows_ignore_grants: "rows (c\<lparr>ctx_grants := gs\<rparr>) a = rows c a"
  by (induction a)
    (simp_all add: calendar_conditions_ignore_grants event_conditions_ignore_grants)

lemma reached_ignores_grants: "reached (c\<lparr>ctx_grants := gs\<rparr>) a = reached c a"
  by (cases a) (simp_all add: event_conditions_ignore_grants)

lemma system_authorized_ignores_grants:
  "system_authorized (c\<lparr>ctx_grants := gs\<rparr>) a = system_authorized c a"
  by (cases a) (simp_all add: calendar_conditions_ignore_grants)

lemma scope_covers_ignores_grants:
  "scope_covers (c\<lparr>ctx_grants := gs\<rparr>) g r a = scope_covers c g r a"
  by (cases a) (simp_all add: event_conditions_ignore_grants recipient_conditions_ignore_grants)

lemmas ignores_grants =
  live_ignores_grants exact_ignores_grants calendar_conditions_ignore_grants
  event_conditions_ignore_grants recipient_conditions_ignore_grants
  standing_serves_ignores_grants rows_ignore_grants reached_ignores_grants
  system_authorized_ignores_grants scope_covers_ignores_grants

text \<open>
  The rules read the grants only to ask whether some live grant serves a row, is relied on,
  or names a recipient. So leaving grants out can only make a rule fail.
\<close>

lemma row_authorized_with_fewer_grants:
  assumes "set gs \<subseteq> set (ctx_grants c)"
    and "row_authorized (c\<lparr>ctx_grants := gs\<rparr>) b r"
  shows "row_authorized c b r"
  using assms by (auto simp add: row_authorized_def ignores_grants)

lemma approved_recipient_with_fewer_grants:
  assumes "set gs \<subseteq> set (ctx_grants c)"
    and "approved_recipient (c\<lparr>ctx_grants := gs\<rparr>) x"
  shows "approved_recipient c x"
  using assms by (auto simp add: approved_recipient_def ignores_grants split: option.splits)

lemma leaving_grants_out_permits_nothing_more:
  assumes "set gs \<subseteq> set (ctx_grants c)"
  shows "holds r (c\<lparr>ctx_grants := gs\<rparr>) a \<Longrightarrow> holds r c a"
    and "outcome (c\<lparr>ctx_grants := gs\<rparr>) a = Permit
           \<Longrightarrow> outcome c a = Permit"
proof -
  have fewer: "holds q c a" if "holds q (c\<lparr>ctx_grants := gs\<rparr>) a" for q
    using that
  proof (cases q)
    case Relied_grant_live
    then show ?thesis
      using that assms by (fastforce simp add: holds_def ignores_grants)
  next
    case No_strangers
    then show ?thesis
      using that assms approved_recipient_with_fewer_grants
      by (auto simp add: holds_def ignores_grants)
  next
    case Invitation_authority
    then show ?thesis
      using that assms row_authorized_with_fewer_grants
      by (auto simp add: holds_def ignores_grants)
  next
    case Authority
    then show ?thesis
      using that assms row_authorized_with_fewer_grants
      by (fastforce simp add: holds_def ignores_grants)
  qed (simp_all add: holds_def ignores_grants cong: if_cong)
  then show "holds r (c\<lparr>ctx_grants := gs\<rparr>) a \<Longrightarrow> holds r c a" .
  show "outcome (c\<lparr>ctx_grants := gs\<rparr>) a = Permit
          \<Longrightarrow> outcome c a = Permit"
    using fewer by (simp add: permit_iff)
qed

text \<open>
  Take grants that name only the list tool, that are not the owner's approval of exactly the
  action being checked, that name no recipient and that are not relied on. Leaving them out
  changes no rule for any action but a list.
\<close>

lemma row_authorized_without_list_only_grants:
  assumes "set gs \<subseteq> set (ctx_grants c)" and "b \<noteq> List_calendars"
    and "\<forall>g \<in> set (ctx_grants c) - set gs.
           g_tools g = [Tool_list] \<and> \<not> exact c g"
  shows "row_authorized (c\<lparr>ctx_grants := gs\<rparr>) b r = row_authorized c b r"
proof
  assume "row_authorized (c\<lparr>ctx_grants := gs\<rparr>) b r"
  then show "row_authorized c b r"
    by (rule row_authorized_with_fewer_grants[OF assms(1)])
next
  assume "row_authorized c b r"
  then obtain g where g: "g \<in> set (ctx_grants c)" "live c g"
    and serves:
      "exact c g \<or> (standing g \<and> standing_serves c b r \<and> scope_covers c g r b)"
    by (auto simp add: row_authorized_def)
  have "g \<in> set gs"
  proof (rule ccontr)
    assume "g \<notin> set gs"
    then have "g_tools g = [Tool_list]" and "\<not> exact c g"
      using assms(3) g(1) by auto
    then show False
      using serves a_list_only_grant_covers_no_other_action[OF _ assms(2)] by blast
  qed
  then show "row_authorized (c\<lparr>ctx_grants := gs\<rparr>) b r"
    using g serves by (auto simp add: row_authorized_def ignores_grants)
qed

lemma approved_recipient_without_grants_that_name_no_recipient:
  assumes "set gs \<subseteq> set (ctx_grants c)"
    and "\<forall>g \<in> set (ctx_grants c) - set gs. g_recipients g = None"
  shows "approved_recipient (c\<lparr>ctx_grants := gs\<rparr>) x = approved_recipient c x"
proof
  assume "approved_recipient (c\<lparr>ctx_grants := gs\<rparr>) x"
  then show "approved_recipient c x"
    by (rule approved_recipient_with_fewer_grants[OF assms(1)])
next
  assume "approved_recipient c x"
  then obtain g allowed where g: "g \<in> set (ctx_grants c)" "live c g"
    and named: "g_recipients g = Some allowed" "in_rule c allowed x"
    by (auto simp add: approved_recipient_def split: option.splits)
  have "g \<in> set gs"
  proof (rule ccontr)
    assume "g \<notin> set gs"
    then have "g_recipients g = None"
      using assms(2) g(1) by auto
    then show False
      using named(1) by simp
  qed
  then show "approved_recipient (c\<lparr>ctx_grants := gs\<rparr>) x"
    using g named by (auto simp add: approved_recipient_def ignores_grants)
qed

lemma relied_grants_without_grants_not_relied_on:
  assumes "set gs \<subseteq> set (ctx_grants c)"
    and "\<forall>g \<in> set (ctx_grants c) - set gs. g_id g \<notin> set (ctx_relied c)"
  shows "satisfied Relied_grant_live (c\<lparr>ctx_grants := gs\<rparr>) a =
           satisfied Relied_grant_live c a"
  using assms by (fastforce simp add: ignores_grants)

text \<open>
  So the broker may check any action whose subject is not a list against the agent's grants
  without the grants for the list alone: every rule, the outcome and the grants that
  authorize stay the same. The subject of a release is the action whose result is released,
  so the release of a list is a list here.
\<close>

lemma grants_for_the_list_alone_change_no_other_check:
  assumes "subject a \<noteq> List_calendars"
    and "set gs \<subseteq> set (ctx_grants c)"
    and "\<forall>g \<in> set (ctx_grants c) - set gs.
           g_tools g = [Tool_list] \<and> g_recipients g = None \<and> \<not> exact c g \<and>
           g_id g \<notin> set (ctx_relied c)"
  shows "holds r (c\<lparr>ctx_grants := gs\<rparr>) a = holds r c a"
    and "outcome (c\<lparr>ctx_grants := gs\<rparr>) a = outcome c a"
    and "authorizes (c\<lparr>ctx_grants := gs\<rparr>) a h = authorizes c a h"
proof -
  have authority: "row_authorized (c\<lparr>ctx_grants := gs\<rparr>) (subject a) q =
      row_authorized c (subject a) q" for q
    using assms by (simp add: row_authorized_without_list_only_grants)
  have recipients:
    "approved_recipient (c\<lparr>ctx_grants := gs\<rparr>) x = approved_recipient c x" for x
    using assms(2,3) by (simp add: approved_recipient_without_grants_that_name_no_recipient)
  have relied:
    "satisfied Relied_grant_live (c\<lparr>ctx_grants := gs\<rparr>) a =
       satisfied Relied_grant_live c a"
    using assms(3) by (intro relied_grants_without_grants_not_relied_on[OF assms(2)]) blast
  have same: "holds q (c\<lparr>ctx_grants := gs\<rparr>) a = holds q c a" for q
  proof (cases q)
    case Relied_grant_live
    then show ?thesis
      using relied by (simp add: holds_def)
  qed (simp_all add: holds_def ignores_grants authority recipients cong: if_cong)
  then show "holds r (c\<lparr>ctx_grants := gs\<rparr>) a = holds r c a" .
  show "outcome (c\<lparr>ctx_grants := gs\<rparr>) a = outcome c a"
    using same by (simp add: outcome_def)
  show "authorizes (c\<lparr>ctx_grants := gs\<rparr>) a h = authorizes c a h"
    by (simp add: authorizes_def ignores_grants)
qed

lemma removing_a_list_only_grant_changes_no_other_check:
  assumes "g_tools g = [Tool_list]" and "g_recipients g = None" and "\<not> exact c g"
    and "g_id g \<notin> set (ctx_relied c)" and "subject a \<noteq> List_calendars"
  shows "holds r (c\<lparr>ctx_grants := removeAll g (ctx_grants c)\<rparr>) a = holds r c a"
    and "outcome (c\<lparr>ctx_grants := removeAll g (ctx_grants c)\<rparr>) a = outcome c a"
    and "\<not> authorizes c a g"
proof -
  have subset: "set (removeAll g (ctx_grants c)) \<subseteq> set (ctx_grants c)"
    by auto
  have left_out: "\<forall>h \<in> set (ctx_grants c) - set (removeAll g (ctx_grants c)).
      g_tools h = [Tool_list] \<and> g_recipients h = None \<and> \<not> exact c h \<and>
      g_id h \<notin> set (ctx_relied c)"
    using assms(1-4) by auto
  show "holds r (c\<lparr>ctx_grants := removeAll g (ctx_grants c)\<rparr>) a = holds r c a"
    using assms(5) subset left_out by (rule grants_for_the_list_alone_change_no_other_check)
  show "outcome (c\<lparr>ctx_grants := removeAll g (ctx_grants c)\<rparr>) a = outcome c a"
    using assms(5) subset left_out by (rule grants_for_the_list_alone_change_no_other_check)
  show "\<not> authorizes c a g"
    using assms(1,3,5) by (rule a_list_only_grant_authorizes_no_other_action)
qed

subsection \<open>The release of a result (phase 2 design, B.5)\<close>

text \<open>
  A result request (fabric_request_result) is checked as Disclose of the action whose result is
  released, bound to that action's digest. For a read the release falls under the read's row.
  For a change it falls under no row.
\<close>

definition held :: "grant list \<Rightarrow> broker_context" where
  "held gs = base\<lparr>ctx_grants := gs, ctx_result_held := True\<rparr>"

definition the_availability :: action where
  "the_availability = Read_availability ''acct-1'' [''primary''] 0 100"

definition the_create :: action where
  "the_create = Create_event ''acct-1'' ''team''"

text \<open>
  The four checks of a read that the owner approves once, and of the release of its result.
\<close>

lemma a_read_and_its_release_under_one_approval:
  "outcome base the_read = Need_approval"
  "first_failing base the_read = Some Authority"
  "outcome (base\<lparr>ctx_grants := [one_read], ctx_relied := [''g-read-once'']\<rparr>) the_read
     = Permit"
  "authorizes (base\<lparr>ctx_grants := [one_read], ctx_relied := [''g-read-once'']\<rparr>)
     the_read one_read"
  "authorizes (held [one_read]) (Disclose the_read) one_read"
  "outcome ((held [one_read])\<lparr>ctx_relied := [''g-read-once'']\<rparr>) (Disclose the_read)
     = Permit"
  "outcome (held []) (Disclose the_read) = Need_approval"
  "first_failing (held []) (Disclose the_read) = Some Authority"
  by (simp_all add: broker_simps example_defs held_def one_read_def the_read_def
      first_failing_def)

text \<open>
  A result that is not held is not released, whatever the grants. When the grant the release
  relies on has ended as well, the rule for relied grants fails first.
\<close>

lemma a_result_that_is_not_held_is_not_released:
  "outcome (base\<lparr>ctx_grants := [read_grant]\<rparr>) (Disclose the_read) = Block"
  "first_failing (base\<lparr>ctx_grants := [read_grant]\<rparr>) (Disclose the_read)
     = Some Result_held"
  "outcome
     (base\<lparr>ctx_grants := [one_read\<lparr>g_ended := True\<rparr>],
        ctx_relied := [''g-read-once'']\<rparr>)
     (Disclose the_read) = Block"
  "first_failing
     (base\<lparr>ctx_grants := [one_read\<lparr>g_ended := True\<rparr>],
        ctx_relied := [''g-read-once'']\<rparr>)
     (Disclose the_read) = Some Relied_grant_live"
  by (simp_all add: broker_simps example_defs read_grant_def one_read_def the_read_def
      first_failing_def)

text \<open>
  Which grant a released read rests on: a one-request grant only for this digest, unused and
  not ended. A standing grant only when it covers the read. A grant with no window covers no
  read.
\<close>

lemma the_grant_a_released_read_rests_on:
  "outcome (held [one_read\<lparr>g_duration := One_request ''d-other'' False\<rparr>])
     (Disclose the_read) = Need_approval"
  "\<not> authorizes (held [one_read\<lparr>g_duration := One_request ''d-other'' False\<rparr>])
     (Disclose the_read) (one_read\<lparr>g_duration := One_request ''d-other'' False\<rparr>)"
  "outcome (held [one_read\<lparr>g_ended := True\<rparr>]) (Disclose the_read) = Need_approval"
  "\<not> authorizes (held [one_read\<lparr>g_duration := One_request ''d-this'' True\<rparr>])
     (Disclose the_read) (one_read\<lparr>g_duration := One_request ''d-this'' True\<rparr>)"
  "authorizes (held [read_grant]) (Disclose the_read) read_grant"
  "outcome (held [read_grant])
     (Disclose (Read_events ''acct-1'' [''primary''] 10 20 [Field_title, Field_attendees]))
     = Need_approval"
  "outcome (held [read_grant\<lparr>g_window := None\<rparr>]) (Disclose the_read) = Need_approval"
  "outcome (base\<lparr>ctx_grants := [read_grant\<lparr>g_window := None\<rparr>]\<rparr>) the_read
     = Need_approval"
  "outcome (held [availability_grant, one_read]) (Disclose the_read) = Permit"
  "\<not> authorizes (held [availability_grant, one_read]) (Disclose the_read) availability_grant"
  "authorizes (held [availability_grant, one_read]) (Disclose the_read) one_read"
  by (simp_all add: broker_simps example_defs held_def one_read_def the_read_def
      read_grant_def availability_grant_def)

text \<open>
  The profile's row of the read governs its release. Under Asks a standing grant does not
  serve the row of availability, and the owner's approval of exactly this read does. A blocked
  row blocks the release. So does a calendar that is no longer selected.
\<close>

lemma the_release_of_a_read_follows_the_reads_row:
  "outcome (held [availability_grant]) (Disclose the_availability) = Permit"
  "outcome ((held [availability_grant])\<lparr>ctx_profile := asking\<rparr>)
     (Disclose the_availability) = Need_approval"
  "first_failing ((held [availability_grant])\<lparr>ctx_profile := asking\<rparr>)
     (Disclose the_availability) = Some Authority"
  "outcome ((held [approval])\<lparr>ctx_profile := asking\<rparr>) (Disclose the_availability)
     = Permit"
  "first_failing
     ((held [one_read])\<lparr>ctx_profile := careful\<lparr>p_read := Blocks\<rparr>\<rparr>)
     (Disclose the_read) = Some Mode_not_blocked"
  "first_failing ((held [one_read])\<lparr>ctx_calendars := []\<rparr>) (Disclose the_read)
     = Some Calendar_selected"
  by (simp_all add: broker_simps example_defs held_def the_availability_def
      availability_grant_def asking_def one_read_def the_read_def first_failing_def)

text \<open>
  The six rules that can block the release of the outcome of a change, each failing first.
\<close>

lemma what_blocks_the_release_of_a_change:
  "first_failing (system\<lparr>ctx_result_held := True\<rparr>) (Disclose the_create) = Some Actor"
  "first_failing ((held [])\<lparr>ctx_paused := True\<rparr>) (Disclose the_create)
     = Some Agent_not_paused"
  "first_failing ((held [])\<lparr>ctx_connected := []\<rparr>) (Disclose the_create)
     = Some Account_connected"
  "first_failing ((held [])\<lparr>ctx_calendars := []\<rparr>) (Disclose the_create)
     = Some Calendar_selected"
  "first_failing ((held [])\<lparr>ctx_relied := [''g-gone'']\<rparr>) (Disclose the_create)
     = Some Relied_grant_live"
  "first_failing base (Disclose the_create) = Some Result_held"
  by (simp_all add: broker_simps example_defs held_def system_def the_create_def
      first_failing_def)

text \<open>
  What does not block it: that every grant has ended, a profile that blocks the change's own
  row, a calendar that cannot be written, and that the broker has no observation of the event
  the change named.
\<close>

lemma what_does_not_block_the_release_of_a_change:
  "outcome (held [create_grant\<lparr>g_ended := True\<rparr>]) (Disclose the_create) = Permit"
  "\<not> authorizes (held [create_grant\<lparr>g_ended := True\<rparr>]) (Disclose the_create)
     (create_grant\<lparr>g_ended := True\<rparr>)"
  "outcome ((held [])\<lparr>ctx_profile := careful\<lparr>p_existing := Blocks\<rparr>\<rparr>)
     (Disclose the_create) = Permit"
  "outcome (held []) (Disclose (Create_event ''acct-1'' ''readonly'')) = Permit"
  "outcome (held []) (Disclose delete_own) = Permit"
  by (simp_all add: broker_simps example_defs held_def create_grant_def the_create_def
      delete_own_def)

text \<open>
  The same for every context. A release without a held result is blocked. So is a release of
  anything that is neither a read nor a change, for example of a release or of a warning.
\<close>

lemma a_release_without_a_held_result_is_blocked:
  assumes "\<not> ctx_result_held c"
  shows "outcome c (Disclose a) = Block" and "\<not> holds Result_held c (Disclose a)"
proof -
  show not_held: "\<not> holds Result_held c (Disclose a)"
    using assms by (simp add: holds_def)
  then show "outcome c (Disclose a) = Block"
    by (auto simp add: block_iff block_rules_def)
qed

lemma a_release_of_neither_a_read_nor_a_change_is_blocked:
  assumes "\<not> is_read a" and "\<not> is_change a"
  shows "outcome c (Disclose a) = Block"
proof -
  have "\<not> holds Result_held c (Disclose a)"
    using assms by (simp add: holds_def)
  then show ?thesis
    by (auto simp add: block_iff block_rules_def)
qed

text \<open>
  The release of a read is decided as the read is. Every rule but Result_held has the same
  value for the release as for the read, and a grant authorizes the one exactly when it
  authorizes the other. (This is the general form of a_read_permit_is_its_release above.)
\<close>

lemma the_release_of_a_read_is_decided_as_the_read:
  assumes "is_read a"
  shows "r \<noteq> Result_held \<Longrightarrow> holds r c (Disclose a) = holds r c a"
    and "outcome c (Disclose a) = (if ctx_result_held c then outcome c a else Block)"
    and "authorizes c (Disclose a) g = authorizes c a g"
proof -
  show "r \<noteq> Result_held \<Longrightarrow> holds r c (Disclose a) = holds r c a"
    using assms by (cases a; cases r) (simp_all add: holds_def)
  show "outcome c (Disclose a) = (if ctx_result_held c then outcome c a else Block)"
    using assms a_read_permit_is_its_release a_release_without_a_held_result_is_blocked(1)
    by auto
  show "authorizes c (Disclose a) g = authorizes c a g"
    using assms by (cases a) (simp_all add: authorizes_def)
qed

text \<open>
  Which grants authorize the release of a read: exactly the grants that have not ended and
  that are either a one-request grant for the digest being checked that is not used, or a grant
  for a live session or until revoked that may serve the read's row and covers the read.
\<close>

lemma what_authorizes_the_release_of_a_read:
  assumes "is_read a"
  shows "authorizes c (Disclose a) g \<longleftrightarrow>
           \<not> g_ended g \<and>
           (case g_duration g of
              One_request d used \<Rightarrow> \<not> used \<and> d = ctx_digest c
            | Session s \<Rightarrow> session_live c s \<and>
                (\<exists>r \<in> set (rows c a).
                   standing_serves c a r \<and> scope_covers c g r a)
            | Until_revoked \<Rightarrow>
                (\<exists>r \<in> set (rows c a).
                   standing_serves c a r \<and> scope_covers c g r a))"
proof -
  have "rows c (Disclose a) = rows c a" and "rows c a \<noteq> []" and "subject (Disclose a) = a"
    using assms by (cases a; simp)+
  then show ?thesis
    by (cases "g_duration g") (auto simp add: authorizes_def live_def exact_def standing_def)
qed

lemma a_permitted_release_of_a_read_rests_on_such_a_grant:
  assumes "outcome c (Disclose a) = Permit" and "is_read a"
  shows "ctx_result_held c"
    and "\<exists>g \<in> set (ctx_grants c). authorizes c (Disclose a) g"
    and "\<exists>g \<in> set (ctx_grants c). \<not> g_ended g \<and>
           (case g_duration g of
              One_request d used \<Rightarrow> \<not> used \<and> d = ctx_digest c
            | Session s \<Rightarrow> session_live c s \<and>
                (\<exists>r \<in> set (rows c a).
                   standing_serves c a r \<and> scope_covers c g r a)
            | Until_revoked \<Rightarrow>
                (\<exists>r \<in> set (rows c a).
                   standing_serves c a r \<and> scope_covers c g r a))"
proof -
  show "ctx_result_held c"
    using assms(1) by (rule a_result_is_released_only_when_held)
  have "rows c (Disclose a) \<noteq> []"
    using assms(2) by (cases a) simp_all
  then show some: "\<exists>g \<in> set (ctx_grants c). authorizes c (Disclose a) g"
    using assms(1) by (intro permit_rests_on_an_authorizing_grant) simp_all
  then show "\<exists>g \<in> set (ctx_grants c). \<not> g_ended g \<and>
           (case g_duration g of
              One_request d used \<Rightarrow> \<not> used \<and> d = ctx_digest c
            | Session s \<Rightarrow> session_live c s \<and>
                (\<exists>r \<in> set (rows c a).
                   standing_serves c a r \<and> scope_covers c g r a)
            | Until_revoked \<Rightarrow>
                (\<exists>r \<in> set (rows c a).
                   standing_serves c a r \<and> scope_covers c g r a))"
    using what_authorizes_the_release_of_a_read[OF assms(2)] by blast
qed

text \<open>
  Spelled out for the two reads that hold a result. A grant with no window covers neither.
\<close>

lemma a_released_read_stays_inside_its_grant:
  assumes "outcome c (Disclose (Read_events acct ids s e fs)) = Permit"
  shows "\<exists>g \<in> set (ctx_grants c). live c g \<and>
           (exact c g \<or>
            (Tool_read \<in> set (g_tools g) \<and> covers_calendars g (map (Pair acct) ids) \<and>
             covers_window g s e \<and> covers_fields g fs))"
proof -
  have "ctx_result_held c"
    using assms by (rule a_result_is_released_only_when_held)
  then have "outcome c (Read_events acct ids s e fs) = Permit"
    using assms the_release_of_a_read_is_decided_as_the_read(2)[of "Read_events acct ids s e fs"]
    by simp
  then show ?thesis
    by (rule a_read_stays_inside_its_grant)
qed

lemma released_availability_stays_inside_its_grant:
  assumes "outcome c (Disclose (Read_availability acct ids s e)) = Permit"
  shows "\<exists>g \<in> set (ctx_grants c). live c g \<and>
           (exact c g \<or>
            (Tool_availability \<in> set (g_tools g) \<and>
             covers_calendars g (map (Pair acct) ids) \<and> covers_window g s e))"
  using assms
  by (auto simp add: permit_iff approval_rules_def holds_def row_authorized_def)

lemma a_grant_without_a_window_covers_no_read:
  assumes "g_window g = None"
  shows "\<not> scope_covers c g r (Read_events acct ids s e fs)"
    and "\<not> scope_covers c g r (Read_availability acct ids s e)"
  using assms by (simp_all add: covers_window_def)

text \<open>
  The release of the outcome of a change. It falls under no row, so no grant authorizes it
  and no rule sends it to the owner. It is permitted exactly when the agent is not paused, the
  account is connected, the calendar is selected, every grant the request relies on is live,
  and the outcome is held.
\<close>

lemma a_change_is_not_a_read: "is_change a \<Longrightarrow> \<not> is_read a"
  by (cases a) simp_all

lemma the_release_of_a_change_falls_under_no_row:
  assumes "\<not> is_read a"
  shows "rows c (Disclose a) = []"
    and "\<not> authorizes c (Disclose a) g"
    and "outcome c (Disclose a) \<noteq> Need_approval"
proof -
  show none: "rows c (Disclose a) = []"
    using assms by simp
  then show "\<not> authorizes c (Disclose a) g"
    by (rule no_grant_authorizes_an_action_without_rows)
  show "outcome c (Disclose a) \<noteq> Need_approval"
    using none by (simp add: need_approval_iff approval_rules_def holds_def)
qed

lemma the_release_of_a_change_is_permitted_exactly_when:
  assumes "is_change a"
  shows "outcome c (Disclose a) = Permit \<longleftrightarrow>
           ctx_actor c \<noteq> System \<and> \<not> ctx_paused c \<and>
           (\<forall>k \<in> set (named_calendars a).
              fst k \<in> set (ctx_connected c) \<and> selected c k) \<and>
           (\<forall>i \<in> set (ctx_relied c).
              \<exists>g \<in> set (ctx_grants c). g_id g = i \<and> live c g) \<and>
           ctx_result_held c"
  using assms
  by (cases a) (auto simp add: permit_iff block_rules_def approval_rules_def holds_def)

lemma the_outcome_of_a_change_is_released_with_no_grant:
  assumes "is_change a" and "ctx_actor c \<noteq> System" and "\<not> ctx_paused c"
    and "\<forall>k \<in> set (named_calendars a).
           fst k \<in> set (ctx_connected c) \<and> selected c k"
    and "ctx_relied c = []" and "ctx_result_held c"
  shows "outcome c (Disclose a) = Permit"
    and "outcome (c\<lparr>ctx_grants := []\<rparr>) (Disclose a) = Permit"
  using assms
  by (simp_all add: the_release_of_a_change_is_permitted_exactly_when
      calendar_conditions_ignore_grants)

lemma only_six_rules_can_block_the_release_of_a_change:
  assumes "\<not> is_read a" and "\<not> holds r c (Disclose a)"
  shows "r \<in> {Actor, Agent_not_paused, Account_connected, Calendar_selected,
              Relied_grant_live, Result_held}"
  using assms by (cases r) (simp_all add: holds_def)

text \<open>
  Of the agent's grants, the release of a change reads only the ones the request relies on.
  A release of a change relies on none, since no grant authorizes it. So it is decided the same
  whatever grants the check is offered, also when it is offered none.
\<close>

lemma the_release_of_a_change_reads_only_the_grants_relied_on:
  assumes "\<not> is_read a" and "set gs \<subseteq> set (ctx_grants c)"
    and "\<forall>g \<in> set (ctx_grants c) - set gs. g_id g \<notin> set (ctx_relied c)"
  shows "holds r (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = holds r c (Disclose a)"
    and "outcome (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = outcome c (Disclose a)"
proof -
  have relied:
    "satisfied Relied_grant_live (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) =
       satisfied Relied_grant_live c (Disclose a)"
    using assms(2,3) by (rule relied_grants_without_grants_not_relied_on)
  have same:
    "holds q (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = holds q c (Disclose a)" for q
  proof (cases q)
    case Relied_grant_live
    then show ?thesis
      using relied by (simp add: holds_def)
  qed (simp_all add: holds_def ignores_grants assms(1) cong: if_cong)
  then show "holds r (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = holds r c (Disclose a)" .
  show "outcome (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = outcome c (Disclose a)"
    using same by (simp add: outcome_def)
qed

lemma the_release_of_a_change_is_decided_without_the_grants:
  assumes "\<not> is_read a" and "ctx_relied c = []"
  shows "holds r (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = holds r c (Disclose a)"
    and "outcome (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = outcome c (Disclose a)"
proof -
  have same:
    "holds q (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = holds q c (Disclose a)" for q
    by (cases q) (simp_all add: holds_def ignores_grants assms cong: if_cong)
  then show "holds r (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = holds r c (Disclose a)" .
  show "outcome (c\<lparr>ctx_grants := gs\<rparr>) (Disclose a) = outcome c (Disclose a)"
    using same by (simp add: outcome_def)
qed

text \<open>
  A release names no event. No rule reads the broker's observation of an event for it.
\<close>

lemma live_ignores_event: "live (c\<lparr>ctx_event := e\<rparr>) g = live c g"
  by (simp add: live_def session_live_def split: duration.split option.split prod.split)

lemma exact_ignores_event: "exact (c\<lparr>ctx_event := e\<rparr>) g = exact c g"
  by (simp add: exact_def split: duration.split)

lemma calendar_conditions_ignore_event:
  "selected (c\<lparr>ctx_event := e\<rparr>) k = selected c k"
  "standing_serves (c\<lparr>ctx_event := e\<rparr>) a r = standing_serves c a r"
  by (simp_all add: selected_def standing_serves_def in_drafts_def drafts_def split: mode.split)

lemma a_release_reads_no_event:
  shows "holds r (c\<lparr>ctx_event := e\<rparr>) (Disclose a) = holds r c (Disclose a)"
    and "outcome (c\<lparr>ctx_event := e\<rparr>) (Disclose a) = outcome c (Disclose a)"
    and "authorizes (c\<lparr>ctx_event := e\<rparr>) (Disclose a) g = authorizes c (Disclose a) g"
proof -
  have read:
    "rows (c\<lparr>ctx_event := e\<rparr>) a = rows c a" "Row_invite \<notin> set (rows c a)"
    "scope_covers (c\<lparr>ctx_event := e\<rparr>) h q a = scope_covers c h q a"
    if "is_read a" for h q
    using that by (cases a; simp)+
  have same: "holds q (c\<lparr>ctx_event := e\<rparr>) (Disclose a) = holds q c (Disclose a)" for q
    by (cases "is_read a"; cases q)
      (simp_all add: holds_def read row_authorized_def live_ignores_event exact_ignores_event
        calendar_conditions_ignore_event cong: if_cong)
  then show "holds r (c\<lparr>ctx_event := e\<rparr>) (Disclose a) = holds r c (Disclose a)" .
  show "outcome (c\<lparr>ctx_event := e\<rparr>) (Disclose a) = outcome c (Disclose a)"
    using same by (simp add: outcome_def)
  show "authorizes (c\<lparr>ctx_event := e\<rparr>) (Disclose a) g = authorizes c (Disclose a) g"
    by (cases "is_read a")
      (simp_all add: authorizes_def read live_ignores_event exact_ignores_event
        calendar_conditions_ignore_event)
qed

end
