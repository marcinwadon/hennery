-- A receipt also carries the outstanding, one-attempt authorization. A later
-- ticket update invalidates an unclaimed authorization, including Pause/Cancel.
CREATE TABLE work_manual_runs (
    sequence INTEGER PRIMARY KEY,
    owner_id TEXT NOT NULL,
    hat_id TEXT NOT NULL,
    project TEXT NOT NULL,
    ticket_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    request_key TEXT NOT NULL,
    expected_version INTEGER NOT NULL,
    runner_revision INTEGER NOT NULL,
    queued_version INTEGER NOT NULL,
    response TEXT NOT NULL CHECK(json_valid(response)),
    generation INTEGER,
    cancelled INTEGER NOT NULL DEFAULT 0 CHECK(cancelled IN (0,1)),
    UNIQUE(owner_id,hat_id,actor,request_key),
    FOREIGN KEY(ticket_id,owner_id,hat_id,project) REFERENCES work_tickets(id,owner_id,hat_id,project) ON DELETE CASCADE
);
CREATE UNIQUE INDEX work_manual_run_pending ON work_manual_runs(owner_id,ticket_id) WHERE generation IS NULL AND cancelled=0;
CREATE UNIQUE INDEX work_manual_run_attempt ON work_manual_runs(owner_id,ticket_id,generation) WHERE generation IS NOT NULL;
CREATE TRIGGER work_manual_run_revised_ticket AFTER UPDATE OF version ON work_tickets
WHEN NEW.version<>OLD.version
BEGIN
    UPDATE work_manual_runs SET cancelled=1
    WHERE owner_id=NEW.owner_id AND ticket_id=NEW.id AND generation IS NULL AND cancelled=0;
END;

-- The runner's launch binding applies to both attempt types. Only automatic
-- attempts depend on the autostart switch after dispatch.
CREATE VIEW work_attempt_runner_access AS
SELECT a.owner_id,a.ticket_id,a.generation,a.session_id,a.phase,t.hat_id,t.project
FROM work_attempts a JOIN work_tickets t ON t.id=a.ticket_id AND t.owner_id=a.owner_id
JOIN work_runners r ON r.owner_id=t.owner_id AND r.hat_id=t.hat_id AND r.project=t.project
JOIN hosts h ON h.owner_id=r.owner_id AND h.id=r.host_id AND h.revoked_at IS NULL
WHERE r.host_id=a.host_id AND r.agent=a.agent AND r.cwd=a.cwd
AND (r.enabled=1 OR EXISTS(
    SELECT 1 FROM work_manual_runs m WHERE m.owner_id=a.owner_id AND m.ticket_id=a.ticket_id AND m.generation=a.generation
    AND m.hat_id=t.hat_id AND m.project=t.project AND m.cancelled=0
))
AND NOT EXISTS(SELECT 1 FROM purged_hats p WHERE p.owner_id=t.owner_id AND p.hat_id=t.hat_id);

CREATE VIEW work_current_assignments AS
SELECT a.owner_id,a.session_id,a.ticket_id,a.generation,t.hat_id,t.project
FROM work_attempt_runner_access a JOIN work_tickets t ON t.id=a.ticket_id AND t.owner_id=a.owner_id
JOIN work_unpaused_tickets u ON u.id=t.id AND u.owner_id=t.owner_id
WHERE t.status='working' AND a.phase IN ('starting','running');
