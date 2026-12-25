
        create table if not exists pending_input (
          id text primary key, session_id text not null references session(id) on delete cascade,
          mode text not null, parts text not null, created real not null,
          position integer not null, state text not null, message_id text, turn_id text, event_id integer
        );
        create index if not exists pending_input_session on pending_input(session_id, state, position);
        create table if not exists input_hold (
          session_id text primary key references session(id) on delete cascade
        );
        