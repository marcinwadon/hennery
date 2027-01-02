-- One operator-delegated origin. No credentials, scheduled reads or launch rights.
CREATE TABLE work_origins (
    owner_id TEXT NOT NULL, hat_id TEXT NOT NULL, project TEXT NOT NULL,
    ticket_id TEXT PRIMARY KEY REFERENCES work_tickets(id) ON DELETE CASCADE,
    identity TEXT NOT NULL, url TEXT NOT NULL, observer TEXT,
    epoch INTEGER NOT NULL DEFAULT 1,
    summary TEXT NOT NULL CHECK(json_valid(summary)),
    contract TEXT NOT NULL CHECK(json_valid(contract)),
    baseline TEXT NOT NULL CHECK(json_valid(baseline)),
    latest TEXT NOT NULL CHECK(json_valid(latest)),
    attempted INTEGER, checked INTEGER, problem TEXT,
    UNIQUE(owner_id,hat_id,identity),
    UNIQUE(owner_id,hat_id,url),
    FOREIGN KEY(hat_id,owner_id) REFERENCES hats(id,owner_id) ON DELETE CASCADE
);
-- A deleted target cannot be recreated through a lost-response retry.
CREATE TABLE work_origin_receipts (
    owner_id TEXT NOT NULL, hat_id TEXT NOT NULL, request_key TEXT NOT NULL,
    digest TEXT NOT NULL, ticket_id TEXT NOT NULL, epoch INTEGER NOT NULL, at INTEGER NOT NULL,
    PRIMARY KEY(owner_id,hat_id,request_key),
    FOREIGN KEY(hat_id,owner_id) REFERENCES hats(id,owner_id) ON DELETE CASCADE
);
