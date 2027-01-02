-- Work admission only. A collector restart never opens a closed gate.
CREATE TABLE work_maintenance(
  owner_id TEXT NOT NULL REFERENCES owners(id) ON DELETE CASCADE,
  revision INTEGER NOT NULL,
  draining INTEGER NOT NULL CHECK(draining IN (0,1)),
  principal TEXT NOT NULL,
  request_key TEXT NOT NULL,
  changed_at INTEGER NOT NULL DEFAULT (unixepoch()),
  PRIMARY KEY(owner_id,revision),
  UNIQUE(owner_id,request_key)
);
