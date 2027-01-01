-- Project names are local to a hat. Retiring the last row retires its identity.
CREATE TABLE work_project_ids (
 owner_id TEXT NOT NULL, hat_id TEXT NOT NULL, project TEXT NOT NULL,
 id TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
 binding TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
 PRIMARY KEY(owner_id,hat_id,project), UNIQUE(owner_id,id),
 FOREIGN KEY(hat_id,owner_id) REFERENCES hats(id,owner_id) ON DELETE CASCADE
);
INSERT INTO work_project_ids(owner_id,hat_id,project)
 SELECT owner_id,hat_id,project FROM work_runners UNION SELECT owner_id,hat_id,project FROM work_tickets;

CREATE TABLE external_work_reads (
 owner_id TEXT NOT NULL, client_id TEXT NOT NULL, project_id TEXT NOT NULL,
 client_revision INTEGER NOT NULL, consent_id TEXT NOT NULL, granted_at INTEGER NOT NULL,
 cursor_key BLOB NOT NULL DEFAULT (randomblob(32)),
 PRIMARY KEY(owner_id,client_id,project_id),
 FOREIGN KEY(owner_id,client_id) REFERENCES external_clients(owner_id,id) ON DELETE CASCADE,
 FOREIGN KEY(owner_id,project_id) REFERENCES work_project_ids(owner_id,id) ON DELETE CASCADE
);
CREATE TRIGGER work_project_ticket_add AFTER INSERT ON work_tickets
BEGIN
 INSERT OR IGNORE INTO work_project_ids(owner_id,hat_id,project) VALUES(NEW.owner_id,NEW.hat_id,NEW.project);
END;
CREATE TRIGGER work_project_runner_add AFTER INSERT ON work_runners
BEGIN
 INSERT OR IGNORE INTO work_project_ids(owner_id,hat_id,project) VALUES(NEW.owner_id,NEW.hat_id,NEW.project);
END;
CREATE TRIGGER work_project_first_binding AFTER INSERT ON work_runners BEGIN
 UPDATE work_project_ids SET binding=lower(hex(randomblob(16))) WHERE owner_id=NEW.owner_id AND hat_id=NEW.hat_id AND project=NEW.project;
 DELETE FROM external_work_reads WHERE owner_id=NEW.owner_id AND project_id IN
 (SELECT id FROM work_project_ids WHERE owner_id=NEW.owner_id AND hat_id=NEW.hat_id AND project=NEW.project);
END;
CREATE TRIGGER work_project_rebind AFTER UPDATE OF host_id,agent,cwd ON work_runners
WHEN OLD.host_id<>NEW.host_id OR OLD.agent<>NEW.agent OR OLD.cwd<>NEW.cwd BEGIN
 UPDATE work_project_ids SET binding=lower(hex(randomblob(16))) WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project;
 DELETE FROM external_work_reads WHERE owner_id=OLD.owner_id AND project_id IN
 (SELECT id FROM work_project_ids WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project);
END;
CREATE TRIGGER work_project_remove_runner AFTER DELETE ON work_runners BEGIN
 UPDATE work_project_ids SET binding=lower(hex(randomblob(16))) WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project;
 DELETE FROM external_work_reads WHERE owner_id=OLD.owner_id AND project_id IN
 (SELECT id FROM work_project_ids WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project);
 DELETE FROM work_project_ids WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project
 AND NOT EXISTS(SELECT 1 FROM work_tickets WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project);
END;
CREATE TRIGGER work_project_remove_ticket AFTER DELETE ON work_tickets BEGIN
 DELETE FROM work_project_ids WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project
 AND NOT EXISTS(SELECT 1 FROM work_tickets WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project)
 AND NOT EXISTS(SELECT 1 FROM work_runners WHERE owner_id=OLD.owner_id AND hat_id=OLD.hat_id AND project=OLD.project);
END;
CREATE TRIGGER work_project_purge AFTER INSERT ON purged_hats BEGIN
 DELETE FROM work_project_ids WHERE owner_id=NEW.owner_id AND hat_id=NEW.hat_id;
END;
CREATE INDEX work_project_proposals ON work_config_proposals(owner_id,hat_id,project,id);
