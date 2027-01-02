-- Each authorisation covers exactly one data-only predicate. Keep the receipt
-- and revocation even after a later authorisation supersedes it.
CREATE TABLE work_profile_checks (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id TEXT NOT NULL, hat_id TEXT NOT NULL, project TEXT NOT NULL,
    ticket_id TEXT NOT NULL REFERENCES work_origins(ticket_id) ON DELETE CASCADE,
    version INTEGER NOT NULL, epoch INTEGER NOT NULL, observer TEXT NOT NULL,
    request_key TEXT NOT NULL, digest TEXT NOT NULL,
    binding TEXT NOT NULL UNIQUE,
    contract TEXT NOT NULL CHECK(json_valid(contract)),
    actor TEXT NOT NULL CHECK(actor='operator'),
    issued INTEGER NOT NULL, expires INTEGER NOT NULL, revoked INTEGER,
    reason TEXT NOT NULL, finished INTEGER, evidence TEXT CHECK(json_valid(evidence)),
    UNIQUE(owner_id,hat_id,request_key),
    FOREIGN KEY(hat_id,owner_id) REFERENCES hats(id,owner_id) ON DELETE CASCADE
);
CREATE INDEX work_profile_latest ON work_profile_checks(owner_id,hat_id,ticket_id,sequence DESC);
