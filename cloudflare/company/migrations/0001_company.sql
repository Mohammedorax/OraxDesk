-- Separate database. No session payloads, customer addresses or device numbers.
CREATE TABLE staff (
  subject TEXT PRIMARY KEY,
  alias TEXT NOT NULL UNIQUE COLLATE NOCASE,
  role TEXT NOT NULL CHECK (role IN ('admin','supervisor','technician')),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)),
  valid_after INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE sessions (
  id TEXT PRIMARY KEY,
  owner TEXT NOT NULL REFERENCES staff(subject),
  started INTEGER NOT NULL, touched INTEGER NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('starting','active','ended','failed','cancelled','expired')),
  route TEXT CHECK (route IN ('direct','relay')),
  first_ms INTEGER CHECK (first_ms BETWEEN 0 AND 600000),
  recoveries INTEGER NOT NULL DEFAULT 0,
  seq INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX active_sessions ON sessions(state,touched);
CREATE INDEX staff_history ON sessions(owner,started DESC);
CREATE INDEX retention ON sessions(started);
CREATE TABLE actions (
  id INTEGER PRIMARY KEY, actor TEXT NOT NULL, target TEXT NOT NULL,
  operation TEXT NOT NULL, at INTEGER NOT NULL
);
CREATE INDEX actions_time ON actions(at);
