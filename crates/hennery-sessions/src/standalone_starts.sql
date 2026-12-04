-- Creation provenance is not a family relationship or a lifecycle owner.
CREATE TABLE standalone_starts (
  owner_id TEXT NOT NULL, source_id TEXT NOT NULL, operation_key TEXT NOT NULL,
  target_id TEXT NOT NULL, operation_id TEXT NOT NULL, hat_id TEXT NOT NULL,
  revision INTEGER NOT NULL, digest TEXT NOT NULL, epoch INTEGER NOT NULL,
  PRIMARY KEY(owner_id,source_id,operation_key), UNIQUE(owner_id,operation_id),
  FOREIGN KEY(source_id,owner_id) REFERENCES sessions(id,owner_id) ON DELETE CASCADE,
  FOREIGN KEY(target_id,owner_id) REFERENCES sessions(id,owner_id) ON DELETE CASCADE
);
