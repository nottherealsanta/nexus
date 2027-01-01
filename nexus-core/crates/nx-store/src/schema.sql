
create table if not exists project (
  id text primary key,
  path text not null unique,
  name text not null,
  created real not null,
  updated real not null,
  revision integer not null default 1,
  hidden integer not null default 0,
  position integer not null default 0,
  status text not null default 'current'
);
create table if not exists session (
  id text primary key,
  project_id text not null references project(id) on delete cascade,
  directory text not null,
  title text not null,
  model text not null,
  permission text not null default 'allow',
  created real not null,
  updated real not null,
  effort text,
  agent text not null default 'build',
  parent_id text references session(id) on delete cascade,
  parent_call_id text,
  launched_by text not null default 'user',
  disabled_tools text not null default '[]',
  archived integer not null default 0,
  revision integer not null default 1,
  continued_from text,
  kind text not null default 'user',
  topic text,
  topic_seq integer not null default 0,
  fork text,
  report_to text,
  report_pending integer not null default 0,
  carried_to text,
  resume_marker text
);
create table if not exists event (
  id integer primary key autoincrement,
  session_id text references session(id) on delete cascade,
  seq integer not null,
  time real not null,
  type text not null,
  data text not null,
  payload_bytes integer not null default -1,
  stored_bytes integer not null default 0,
  payload_state text not null default 'full',
  body_sha text,
  turn_id text,
  expires real,
  turn_link_checked integer not null default 1
);
create index if not exists event_session on event(session_id, id);
create index if not exists event_wire_expiry on event(expires, id)
  where payload_state = 'full' and payload_bytes >= 0
    and type in ('wire_request', 'wire_response', 'wire_event');
create index if not exists event_turn on event(turn_id) where turn_id is not null;
create index if not exists event_wire_order on event(id)
  where payload_state = 'full' and payload_bytes >= 0
    and type in ('wire_request', 'wire_response', 'wire_event');
create index if not exists event_lifecycle on event(session_id, type, id)
  where type in ('bash.started', 'bash.finished', 'permission.asked', 'permission.replied',
                 'question.asked', 'question.replied');
create table if not exists wait_record (
  session_id text not null references session(id) on delete cascade,
  kind text not null,
  ident text not null,
  asked text,
  replied text,
  asked_at real,
  replied_at real,
  primary key (session_id, kind, ident)
);
create table if not exists bash_job (
  session_id text not null references session(id) on delete cascade,
  ident text not null,
  started text,
  finished text,
  primary key (session_id, ident)
);
create table if not exists session_diagnostics (
  session_id text primary key references session(id) on delete cascade,
  code_used integer not null default 0,
  keep integer not null default 0,
  migrated integer not null default 0
);
create table if not exists session_compaction (
  session_id text primary key references session(id) on delete cascade,
  first_id integer not null,
  last_id integer not null,
  removed integer not null,
  time real not null
);
create table if not exists event_body (
  sha text primary key,
  encoding text not null,
  body blob not null,
  raw_bytes integer not null,
  stored_bytes integer not null,
  refs integer not null default 0,
  created real not null
);
create table if not exists event_body_child (
  parent text not null references event_body(sha) on delete cascade,
  child text not null references event_body(sha),
  primary key (parent, child)
);
create index if not exists event_body_child_child on event_body_child(child);
create trigger if not exists body_child_insert after insert on event_body_child begin
  update event_body set refs = refs + 1 where sha = new.child;
end;
create trigger if not exists body_child_delete after delete on event_body_child begin
  update event_body set refs = refs - 1 where sha = old.child;
  delete from event_body where sha = old.child and refs <= 0;
end;
create table if not exists storage_metrics (
  id integer primary key check (id = 1),
  event_count integer not null default 0,
  payload_bytes integer not null default 0,
  expired_bytes integer not null default 0,
  wire_bytes integer not null default 0,
  body_count integer not null default 0,
  body_bytes integer not null default 0,
  event_stored_bytes integer not null default 0,
  pending_events integer not null default 0,
  payload_cursor integer not null default 0,
  turn_link_cursor integer not null default 0,
  indexes_ready integer not null default 0
);
create trigger if not exists event_metrics_insert after insert on event begin
  update storage_metrics set
    event_count = event_count + 1,
    payload_bytes = payload_bytes + case when new.payload_state = 'full' then max(new.payload_bytes, 0) else 0 end,
    expired_bytes = expired_bytes + case when new.payload_state = 'expired' then max(new.payload_bytes, 0) else 0 end,
    wire_bytes = wire_bytes + case when new.payload_state = 'full'
      and new.type in ('wire_request', 'wire_response', 'wire_event') then max(new.payload_bytes, 0) else 0 end,
    event_stored_bytes = event_stored_bytes + max(new.stored_bytes, 0),
    pending_events = pending_events + case when new.payload_bytes < 0 then 1 else 0 end
  where id = 1;
end;
create trigger if not exists event_metrics_delete after delete on event begin
  update storage_metrics set
    event_count = event_count - 1,
    payload_bytes = payload_bytes - case when old.payload_state = 'full' then max(old.payload_bytes, 0) else 0 end,
    expired_bytes = expired_bytes - case when old.payload_state = 'expired' then max(old.payload_bytes, 0) else 0 end,
    wire_bytes = wire_bytes - case when old.payload_state = 'full'
      and old.type in ('wire_request', 'wire_response', 'wire_event') then max(old.payload_bytes, 0) else 0 end,
    event_stored_bytes = event_stored_bytes - max(old.stored_bytes, 0),
    pending_events = pending_events - case when old.payload_bytes < 0 then 1 else 0 end
  where id = 1;
end;
create trigger if not exists event_metrics_update after update of payload_state, payload_bytes, stored_bytes on event begin
  update storage_metrics set
    payload_bytes = payload_bytes
      - case when old.payload_state = 'full' then max(old.payload_bytes, 0) else 0 end
      + case when new.payload_state = 'full' then max(new.payload_bytes, 0) else 0 end,
    expired_bytes = expired_bytes
      - case when old.payload_state = 'expired' then max(old.payload_bytes, 0) else 0 end
      + case when new.payload_state = 'expired' then max(new.payload_bytes, 0) else 0 end,
    wire_bytes = wire_bytes
      - case when old.payload_state = 'full'
          and old.type in ('wire_request', 'wire_response', 'wire_event') then max(old.payload_bytes, 0) else 0 end
      + case when new.payload_state = 'full'
          and new.type in ('wire_request', 'wire_response', 'wire_event') then max(new.payload_bytes, 0) else 0 end,
    event_stored_bytes = event_stored_bytes - max(old.stored_bytes, 0) + max(new.stored_bytes, 0),
    pending_events = pending_events
      - case when old.payload_bytes < 0 then 1 else 0 end
      + case when new.payload_bytes < 0 then 1 else 0 end
  where id = 1;
end;
create trigger if not exists event_body_ref_insert after insert on event when new.body_sha is not null begin
  update event_body set refs = refs + 1 where sha = new.body_sha;
end;
create trigger if not exists event_body_ref_link after update of body_sha on event
  when new.body_sha is not null and old.body_sha is not new.body_sha begin
  update event_body set refs = refs + 1 where sha = new.body_sha;
end;
create trigger if not exists event_body_ref_delete after delete on event when old.body_sha is not null begin
  update event_body set refs = refs - 1 where sha = old.body_sha;
  delete from event_body where sha = old.body_sha and refs <= 0;
end;
create trigger if not exists event_body_ref_unlink after update of body_sha on event
  when old.body_sha is not null and old.body_sha is not new.body_sha begin
  update event_body set refs = refs - 1 where sha = old.body_sha;
  delete from event_body where sha = old.body_sha and refs <= 0;
end;
create trigger if not exists event_body_metrics_insert after insert on event_body begin
  update storage_metrics set body_count = body_count + 1, body_bytes = body_bytes + new.stored_bytes where id = 1;
end;
create trigger if not exists event_body_metrics_delete after delete on event_body begin
  update storage_metrics set body_count = body_count - 1, body_bytes = body_bytes - old.stored_bytes where id = 1;
end;
create table if not exists log (
  id integer primary key check (id = 1),
  generation text not null,
  created real not null,
  floor integer not null default 0,
  head_high integer not null default 0
);
create table if not exists preference (
  name text primary key,
  value text
);
create table if not exists mutation (
  key text primary key,
  fingerprint text not null,
  operation text not null,
  target text not null,
  accepted real not null,
  state text not null,
  status integer,
  body text,
  turn_id text,
  resource text,
  resolved real,
  expires real
);
create index if not exists mutation_turn on mutation(turn_id);
create index if not exists mutation_expiry on mutation(expires);
create table if not exists turn_attempt (
  id text primary key,
  turn_id text not null references turn(id) on delete cascade,
  request_id text references turn_request(id) on delete cascade,
  session_id text not null references session(id) on delete cascade,
  attempt integer not null,
  status text not null,
  delay real,
  started real,
  finished real,
  error text,
  input_tokens integer,
  cached_input_tokens integer,
  output_tokens integer,
  reasoning_tokens integer
);
create index if not exists turn_attempt_request on turn_attempt(request_id, attempt);
create index if not exists turn_attempt_session on turn_attempt(session_id);
create index if not exists turn_attempt_turn on turn_attempt(turn_id);
create table if not exists session_snapshot (
  session_id text primary key references session(id) on delete cascade,
  data text not null,
  created real not null,
  version integer not null default 0
);
create table if not exists handoff (
  id text primary key,
  session_id text not null references session(id) on delete cascade,
  reason text not null,
  status text not null,
  started_at real not null,
  stopped_at real,
  finished_at real,
  to_session_id text,
  error text
);
create index if not exists handoff_session on handoff(session_id, started_at);
create index if not exists handoff_session_status on handoff(session_id, status, started_at);
create table if not exists message (
  id text primary key,
  session_id text not null references session(id) on delete cascade,
  seq integer not null,
  role text not null,
  parts text not null,
  created real not null,
  event_id integer,
  delivery text,
  origin text,
  notices text,
  unique (session_id, seq)
);
create table if not exists prompt_history (
  id integer primary key autoincrement,
  session_id text not null references session(id) on delete cascade,
  text text not null,
  image_count integer not null default 0,
  created real not null
);
create index if not exists prompt_history_session on prompt_history(session_id, id);
create table if not exists artifact (
  id text primary key,
  session_id text not null references session(id) on delete cascade,
  sha text not null,
  mime text not null,
  name text not null,
  bytes integer not null,
  source text not null,
  created real not null
);
create index if not exists artifact_session on artifact(session_id);
create index if not exists artifact_sha on artifact(sha);
create virtual table if not exists search_index using fts5(
  text, session_id unindexed, message_id unindexed, kind unindexed, tokenize = 'unicode61 remove_diacritics 2'
);
create table if not exists search_index_row (
  rowid integer primary key,
  session_id text not null,
  kind text not null,
  message_id text
);
create index if not exists search_index_row_session on search_index_row(session_id, kind);
create table if not exists search_final_answer (
  message_id text primary key,
  session_id text not null references session(id) on delete cascade
);
create index if not exists search_final_answer_session on search_final_answer(session_id);
drop table if exists file_observation;
create table if not exists turn (
  id text primary key,
  session_id text not null references session(id) on delete cascade,
  status text not null,
  started real not null,
  finished real,
  steps integer not null default 0,
  start_seq integer not null default 0,
  error text,
  recovery text not null default 'none',
  notice_id text,
  data text not null default '{}',
  ended text,
  final_answer_message_id text
);
create index if not exists turn_session on turn(session_id, started);
create index if not exists turn_session_seq on turn(session_id, start_seq);
create index if not exists turn_open on turn(status, recovery);
create table if not exists turn_request (
  id text primary key,
  turn_id text not null references turn(id) on delete cascade,
  session_id text not null references session(id) on delete cascade,
  step integer not null,
  status text not null,
  started real not null,
  finished real,
  event_after integer not null default 0,
  message_id text,
  stop text,
  response_id text,
  error text,
  parts text not null default '[]',
  data text not null default '{}',
  model text,
  effort text,
  input_tokens integer,
  cached_input_tokens integer,
  output_tokens integer,
  reasoning_tokens integer,
  reasoning_seconds real,
  first_output_at real,
  output_tps real
);
create index if not exists turn_request_turn on turn_request(turn_id, step);
create index if not exists turn_request_session_time on turn_request(session_id, event_after);
create table if not exists session_usage (
  session_id text not null references session(id) on delete cascade,
  model text not null,
  requests integer not null default 0,
  input_tokens integer not null default 0,
  cached_input_tokens integer not null default 0,
  output_tokens integer not null default 0,
  reasoning_tokens integer not null default 0,
  since real not null,
  primary key (session_id, model)
);
create table if not exists turn_tool (
  turn_id text not null references turn(id) on delete cascade,
  session_id text not null references session(id) on delete cascade,
  call_id text not null,
  name text not null,
  message_id text,
  arguments text not null default '',
  state text not null,
  started real,
  finished real,
  output text,
  is_error integer not null default 0,
  observations text not null default '[]',
  media text,
  diff text,
  shell text,
  primary key (turn_id, call_id)
);
create index if not exists turn_tool_call on turn_tool(session_id, call_id);
create index if not exists session_continued on session(continued_from);
create index if not exists session_parent on session(parent_id);
create index if not exists session_stale on session(updated) where archived = 0 and parent_id is null;
create index if not exists message_event on message(event_id);
create index if not exists message_user_created on message(session_id, created)
  where role = 'user' and notices is null;
create table if not exists manager_handle (
  session_id text primary key references session(id) on delete cascade,
  handle text not null unique
);
create table if not exists manager_audit (
  id integer primary key autoincrement,
  time real not null,
  episode_id text,
  turn_id text,
  agent text,
  chain text,
  tool text not null,
  target text,
  heard text,
  ok integer not null,
  result text
);
