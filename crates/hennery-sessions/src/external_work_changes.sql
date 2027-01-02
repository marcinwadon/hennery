-- A read grant starts with no additional permissions. Each enable issues a
-- different capability ID. The read row already cascades on rebind and purge.
ALTER TABLE external_work_reads ADD COLUMN intake_id TEXT;
ALTER TABLE external_work_reads ADD COLUMN edit_id TEXT;
ALTER TABLE external_work_reads ADD COLUMN events_id TEXT;
ALTER TABLE external_work_reads ADD COLUMN events_from INTEGER NOT NULL DEFAULT 0;

CREATE INDEX work_event_subscribers ON external_work_reads(owner_id,project_id) WHERE events_id IS NOT NULL;

CREATE TABLE external_work_commands (
 owner_id TEXT NOT NULL, client_id TEXT NOT NULL, project_id TEXT NOT NULL,
 capability_id TEXT NOT NULL, tool TEXT NOT NULL, request_hash TEXT NOT NULL,
 digest TEXT NOT NULL, operation_id TEXT NOT NULL, response TEXT NOT NULL CHECK(json_valid(response)),
 created_at INTEGER NOT NULL DEFAULT (unixepoch()),
 PRIMARY KEY(owner_id,client_id,project_id,request_hash),
 UNIQUE(owner_id,operation_id),
 FOREIGN KEY(owner_id,client_id) REFERENCES external_clients(owner_id,id) ON DELETE CASCADE,
 FOREIGN KEY(owner_id,project_id) REFERENCES work_project_ids(owner_id,id) ON DELETE CASCADE
);

-- Transactional, project-local invalidations. Keep no ticket content or
-- session identifiers. Subscribers start at the current high water mark.
CREATE TABLE work_changes (
 owner_id TEXT NOT NULL, hat_id TEXT NOT NULL, project TEXT NOT NULL, seq INTEGER NOT NULL,
 kind TEXT NOT NULL, reason TEXT NOT NULL, ticket_id TEXT, version INTEGER, generation INTEGER, proposal_id TEXT, operation_id TEXT,
 occurred_at INTEGER NOT NULL DEFAULT (unixepoch()),
 PRIMARY KEY(owner_id,hat_id,project,seq),
 FOREIGN KEY(owner_id,hat_id,project) REFERENCES work_project_ids(owner_id,hat_id,project) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE VIEW work_change_input AS
 SELECT owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id FROM work_changes;
CREATE TRIGGER work_change_append INSTEAD OF INSERT ON work_change_input
BEGIN
 INSERT INTO work_changes(owner_id,hat_id,project,seq,kind,reason,ticket_id,version,generation,proposal_id)
 SELECT NEW.owner_id,NEW.hat_id,NEW.project,
   coalesce((SELECT max(seq) FROM work_changes WHERE owner_id=NEW.owner_id AND hat_id=NEW.hat_id AND project=NEW.project),0)+1,
   NEW.kind,NEW.reason,NEW.ticket_id,NEW.version,NEW.generation,NEW.proposal_id
 WHERE EXISTS(SELECT 1 FROM work_project_ids p JOIN external_work_reads g ON g.owner_id=p.owner_id AND g.project_id=p.id
   JOIN external_clients c ON c.owner_id=g.owner_id AND c.id=g.client_id AND c.revision=g.client_revision
   WHERE p.owner_id=NEW.owner_id AND p.hat_id=NEW.hat_id AND p.project=NEW.project AND g.events_id IS NOT NULL
     AND c.revoked_at IS NULL AND c.expires_at>unixepoch());
END;
CREATE TRIGGER work_change_trim AFTER INSERT ON work_changes
BEGIN
 DELETE FROM work_changes WHERE owner_id=NEW.owner_id AND hat_id=NEW.hat_id AND project=NEW.project AND seq <= NEW.seq-4096;
END;
CREATE TRIGGER work_change_ticket_create AFTER INSERT ON work_tickets
BEGIN
 INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id)
 VALUES(NEW.owner_id,NEW.hat_id,NEW.project,CASE WHEN NEW.status='blocked' THEN 'blocked' WHEN NEW.status='done' THEN 'review_needed' ELSE 'ticket.changed' END,'ticket.'||NEW.status,NEW.id,NEW.version,NULL,NULL);
END;
-- notify_parents persists each affected ticket at its new version. Use
-- that exact fact once instead of publishing an early, stale second signal.
CREATE TRIGGER work_change_ticket_update AFTER INSERT ON work_ticket_history
WHEN NEW.version>1
BEGIN
 INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id)
 SELECT NEW.owner_id,t.hat_id,t.project,
   CASE WHEN dep.id IS NOT NULL THEN 'ready.changed' WHEN t.status='blocked' THEN 'blocked'
        WHEN t.status='done' THEN 'review_needed' ELSE 'ticket.changed' END,
   CASE WHEN dep.status='done' THEN 'dependency.completed' WHEN dep.id IS NOT NULL THEN 'dependency.changed'
        ELSE 'ticket.'||t.status END,t.id,t.version,NULL,NULL
 FROM work_tickets t LEFT JOIN work_tickets dep ON dep.id=json_extract(NEW.changes,'$.prerequisite')
   AND dep.owner_id=t.owner_id AND dep.hat_id=t.hat_id AND dep.project=t.project
 WHERE t.owner_id=NEW.owner_id AND t.hat_id=NEW.hat_id AND t.id=NEW.ticket_id;
END;
CREATE TRIGGER work_change_ticket_delete AFTER DELETE ON work_tickets
BEGIN
 INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id)
 VALUES(OLD.owner_id,OLD.hat_id,OLD.project,'ticket.deleted','ticket.deleted',OLD.id,OLD.version,NULL,NULL);
END;
CREATE TRIGGER work_change_attempt_create AFTER INSERT ON work_attempts
BEGIN
 INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id)
 SELECT NEW.owner_id,hat_id,project,'attempt.changed',
   CASE WHEN NEW.runtime_pending IS NOT NULL THEN 'operator.runtime' WHEN NEW.effect_pending=1 THEN 'effect.pending' ELSE 'attempt.'||NEW.phase END,id,version,NEW.generation,NULL
 FROM work_tickets WHERE owner_id=NEW.owner_id AND id=NEW.ticket_id;
END;
CREATE TRIGGER work_change_attempt_update AFTER UPDATE OF phase,runtime_pending,next_check,effect_pending ON work_attempts
WHEN OLD.phase<>NEW.phase OR OLD.runtime_pending IS NOT NEW.runtime_pending OR OLD.next_check IS NOT NEW.next_check OR OLD.effect_pending<>NEW.effect_pending
BEGIN
 INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id)
 SELECT NEW.owner_id,hat_id,project,'attempt.changed',
   CASE WHEN NEW.runtime_pending IS NOT NULL THEN 'operator.runtime' WHEN NEW.effect_pending=1 THEN 'effect.pending' ELSE 'attempt.'||NEW.phase END,id,version,NEW.generation,NULL
 FROM work_tickets WHERE owner_id=NEW.owner_id AND id=NEW.ticket_id;
END;
CREATE TRIGGER work_change_proposal_create AFTER INSERT ON work_config_proposals
BEGIN
 INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id)
 VALUES(NEW.owner_id,NEW.hat_id,NEW.project,'approval.changed','proposal.'||NEW.status,NULL,NULL,NULL,NEW.id);
END;
CREATE TRIGGER work_change_proposal_update AFTER UPDATE OF status ON work_config_proposals
BEGIN
 INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id)
 VALUES(NEW.owner_id,NEW.hat_id,NEW.project,'approval.changed','proposal.'||NEW.status,NULL,NULL,NULL,NEW.id);
END;
CREATE TRIGGER work_change_runner AFTER UPDATE OF revision ON work_runners
BEGIN
 INSERT INTO work_change_input(owner_id,hat_id,project,kind,reason,ticket_id,version,generation,proposal_id)
 VALUES(NEW.owner_id,NEW.hat_id,NEW.project,'ready.changed','runner.settings',NULL,NULL,NULL,NULL);
END;
