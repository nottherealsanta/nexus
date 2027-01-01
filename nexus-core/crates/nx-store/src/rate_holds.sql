create table if not exists rate_hold (
  session_id text primary key references session(id) on delete cascade,
  due real,
  reason text not null,
  model text not null,
  attempts integer not null,
  created real not null
);
