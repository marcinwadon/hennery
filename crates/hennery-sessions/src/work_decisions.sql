ALTER TABLE external_work_reads ADD COLUMN answer_id TEXT;

CREATE TABLE work_ordinary_questions (
    owner_id TEXT NOT NULL,
    id TEXT NOT NULL,
    ticket_id TEXT NOT NULL REFERENCES work_tickets(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    ticket_version INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY(owner_id,id),
    UNIQUE(owner_id,ticket_id,ticket_version),
    FOREIGN KEY(ticket_id,generation) REFERENCES work_attempts(ticket_id,generation) ON DELETE CASCADE
);

CREATE TABLE work_decision_receipts (
    owner_id TEXT NOT NULL,
    principal TEXT NOT NULL,
    consent_id TEXT NOT NULL,
    request_key TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    response TEXT NOT NULL CHECK(json_valid(response)),
    PRIMARY KEY(owner_id,principal,consent_id,request_key),
    FOREIGN KEY(owner_id,decision_id) REFERENCES work_ordinary_questions(owner_id,id) ON DELETE CASCADE
);

-- Earlier versions recorded an ask on its exact attempt and in the ticket's
-- version history. Recover only the current, recent question with both facts.
INSERT INTO work_ordinary_questions(owner_id,id,ticket_id,generation,ticket_version,expires_at)
SELECT t.owner_id, lower(hex(randomblob(16))), t.id, a.generation, t.version, h.at+604800
FROM work_tickets t
JOIN work_attempts a ON a.owner_id=t.owner_id AND a.ticket_id=t.id
JOIN work_ticket_history h ON h.owner_id=t.owner_id AND h.hat_id=t.hat_id AND h.ticket_id=t.id AND h.version=t.version
WHERE t.status='blocked' AND coalesce(json_extract(t.body,'$.manual_gate'),0)=0
  AND a.generation=(SELECT max(x.generation) FROM work_attempts x WHERE x.owner_id=t.owner_id AND x.ticket_id=t.id)
  AND a.question IS NOT NULL AND a.effect_pending=0 AND a.runtime_pending IS NULL
  AND h.actor='session:' || a.session_id AND json_extract(h.changes,'$.status')='blocked'
  AND a.question=json_extract(h.changes,'$.next_action') AND h.at+604800>unixepoch();
