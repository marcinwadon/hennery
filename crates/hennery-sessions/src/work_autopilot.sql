-- A run is a single, expiring operator decision about one applied revision.
-- The member fence outlives the grant so ordinary queue recovery cannot
-- acquire a former plan ticket. Only an explicit manual start can do so.
CREATE TABLE work_pilot_runs(
 owner_id TEXT NOT NULL, hat_id TEXT NOT NULL, project_id TEXT NOT NULL, project TEXT NOT NULL,
 id TEXT NOT NULL, revision INTEGER NOT NULL, policy TEXT NOT NULL, principal TEXT NOT NULL,
 request_key TEXT NOT NULL, digest TEXT NOT NULL, starts INTEGER NOT NULL, expires INTEGER NOT NULL,
 budget INTEGER NOT NULL CHECK(budget BETWEEN 1 AND 64), stopped TEXT, ended INTEGER, stopped_by TEXT,
 PRIMARY KEY(owner_id,id), UNIQUE(owner_id,request_key), UNIQUE(owner_id,project_id,revision),
 FOREIGN KEY(owner_id,project_id) REFERENCES work_project_ids(owner_id,id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX work_pilot_single ON work_pilot_runs(owner_id,project_id) WHERE stopped IS NULL;
CREATE TABLE work_pilot_members(
 owner_id TEXT NOT NULL, run_id TEXT NOT NULL, ticket_id TEXT NOT NULL, external_key TEXT NOT NULL,
 version INTEGER NOT NULL, simulator INTEGER NOT NULL, PRIMARY KEY(owner_id,ticket_id),
 FOREIGN KEY(owner_id,run_id) REFERENCES work_pilot_runs(owner_id,id) ON DELETE CASCADE
);
CREATE INDEX work_pilot_scope ON work_pilot_members(owner_id,run_id);
-- Immutable reservations. Only a confirmed attempt phase change releases
-- capacity. Session deletion can redact host/cwd on the attempt itself.
CREATE TABLE work_pilot_slots(
 owner_id TEXT NOT NULL, run_id TEXT NOT NULL, ticket_id TEXT NOT NULL, generation INTEGER NOT NULL,
 host_id TEXT NOT NULL, cwd TEXT NOT NULL, simulator INTEGER NOT NULL, at INTEGER NOT NULL DEFAULT(unixepoch()),
 PRIMARY KEY(owner_id,ticket_id,generation),
 FOREIGN KEY(owner_id,run_id) REFERENCES work_pilot_runs(owner_id,id) ON DELETE CASCADE
);
CREATE INDEX work_pilot_cost ON work_pilot_slots(owner_id,run_id);

CREATE VIEW work_pilot_policy AS
 SELECT p.owner_id,p.id AS project_id,p.project,p.hat_id,r.host_id,r.cwd,r.agent,r.enabled,
  json_array(p.binding,r.revision,h.revoked_at,
   (SELECT d.revision FROM hat_session_defaults d WHERE d.owner_id=p.owner_id AND d.hat_id=p.hat_id AND d.agent=r.agent),
   (SELECT d.revision FROM owner_session_defaults d WHERE d.owner_id=p.owner_id AND d.agent=r.agent),
   (SELECT json_group_array(json_array(n.id,n.version) ORDER BY n.id) FROM native_work_rules n
    WHERE n.owner_id=p.owner_id AND n.hat_id=p.hat_id AND json_extract(n.config,'$.project')=p.project)
  ) AS policy
 FROM work_project_ids p JOIN work_runners r ON r.owner_id=p.owner_id AND r.hat_id=p.hat_id AND r.project=p.project
 JOIN hosts h ON h.owner_id=p.owner_id AND h.id=r.host_id
 WHERE h.revoked_at IS NULL AND NOT EXISTS(SELECT 1 FROM purged_hats x WHERE x.owner_id=p.owner_id AND x.hat_id=p.hat_id);

CREATE VIEW work_pilot_valid AS
 SELECT r.* FROM work_pilot_runs r JOIN work_pilot_policy p
 ON p.owner_id=r.owner_id AND p.project_id=r.project_id AND p.policy=r.policy AND p.enabled=1
 WHERE r.stopped IS NULL AND r.expires>unixepoch()
 AND r.revision=(SELECT max(v.revision) FROM work_plan_reviews v WHERE v.owner_id=r.owner_id AND v.project_id=r.project_id);

CREATE TRIGGER work_pilot_ticket_change AFTER UPDATE OF body ON work_tickets
WHEN EXISTS(SELECT 1 FROM work_pilot_members m WHERE m.owner_id=NEW.owner_id AND m.ticket_id=NEW.id)
 AND ((NEW.status IN ('paused','cancelled') AND NEW.status<>OLD.status)
  OR (OLD.status='done' AND NEW.status<>'done')
  OR json_extract(NEW.body,'$.title','$.description','$.archived','$.original_request','$.authority','$.require_operator_access','$.parent_id','$.dependencies','$.manual_gate','$.source','$.plan_resources','$.milestone')
    IS NOT json_extract(OLD.body,'$.title','$.description','$.archived','$.original_request','$.authority','$.require_operator_access','$.parent_id','$.dependencies','$.manual_gate','$.source','$.plan_resources','$.milestone')
  OR (SELECT json_group_array(json_extract(value,'$.text')) FROM json_each(NEW.body,'$.criteria'))
    IS NOT (SELECT json_group_array(json_extract(value,'$.text')) FROM json_each(OLD.body,'$.criteria')))
BEGIN
 UPDATE work_pilot_runs SET stopped='ticket_changed',ended=unixepoch() WHERE owner_id=NEW.owner_id AND stopped IS NULL
 AND id=(SELECT run_id FROM work_pilot_members WHERE owner_id=NEW.owner_id AND ticket_id=NEW.id);
END;
CREATE TRIGGER work_pilot_source AFTER INSERT ON native_work_links
BEGIN
 UPDATE work_pilot_runs SET stopped='ticket_changed',ended=unixepoch() WHERE owner_id=NEW.owner_id AND stopped IS NULL
 AND id=(SELECT run_id FROM work_pilot_members WHERE owner_id=NEW.owner_id AND ticket_id=NEW.ticket_id);
END;
CREATE TRIGGER work_pilot_ticket_delete BEFORE DELETE ON work_tickets BEGIN
 UPDATE work_pilot_runs SET stopped='ticket_deleted',ended=unixepoch() WHERE owner_id=OLD.owner_id AND stopped IS NULL
 AND id=(SELECT run_id FROM work_pilot_members WHERE owner_id=OLD.owner_id AND ticket_id=OLD.id);
END;

-- Even a collector predating plan admission cannot silently claim a
-- controlled ticket through its ordinary enabled-runner queue.
CREATE TRIGGER work_pilot_reservation BEFORE INSERT ON work_attempts
WHEN EXISTS(SELECT 1 FROM work_pilot_members m WHERE m.owner_id=NEW.owner_id AND m.ticket_id=NEW.ticket_id)
 AND NOT EXISTS(SELECT 1 FROM work_pilot_slots s JOIN work_pilot_valid v ON v.owner_id=s.owner_id AND v.id=s.run_id
   WHERE s.owner_id=NEW.owner_id AND s.ticket_id=NEW.ticket_id AND s.generation=NEW.generation AND s.host_id=NEW.host_id
   AND s.cwd=NEW.cwd AND v.starts<=unixepoch())
 AND NOT EXISTS(SELECT 1 FROM work_manual_runs m WHERE m.owner_id=NEW.owner_id AND m.ticket_id=NEW.ticket_id
   AND m.generation IS NULL AND m.cancelled=0 AND (m.actor='operator:manual-run' OR m.actor GLOB 'session:*:manual-run'))
BEGIN SELECT RAISE(ABORT,'work_pilot_reserved'); END;

-- Preserve the existing manual and queue access contract. The additional
-- condition reaches attach, prompt, auth, answer and worker report together.
DROP VIEW work_attempt_runner_access;
CREATE VIEW work_attempt_runner_access AS
SELECT a.owner_id,a.ticket_id,a.generation,a.session_id,a.phase,t.hat_id,t.project
FROM work_attempts a JOIN work_tickets t ON t.id=a.ticket_id AND t.owner_id=a.owner_id
JOIN work_runners r ON r.owner_id=t.owner_id AND r.hat_id=t.hat_id AND r.project=t.project
JOIN hosts h ON h.owner_id=r.owner_id AND h.id=r.host_id AND h.revoked_at IS NULL
LEFT JOIN work_pilot_slots s ON s.owner_id=a.owner_id AND s.ticket_id=a.ticket_id AND s.generation=a.generation
WHERE r.host_id=a.host_id AND r.agent=a.agent AND r.cwd=a.cwd
AND (r.enabled=1 OR EXISTS(
    SELECT 1 FROM work_manual_runs m WHERE m.owner_id=a.owner_id AND m.ticket_id=a.ticket_id AND m.generation=a.generation
    AND m.hat_id=t.hat_id AND m.project=t.project AND m.cancelled=0
))
AND (s.run_id IS NULL OR EXISTS(SELECT 1 FROM work_pilot_valid v WHERE v.owner_id=s.owner_id AND v.id=s.run_id AND v.starts<=unixepoch()))
AND NOT EXISTS(SELECT 1 FROM purged_hats p WHERE p.owner_id=t.owner_id AND p.hat_id=t.hat_id);
