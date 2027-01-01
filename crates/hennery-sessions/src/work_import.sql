CREATE TABLE work_import_keys (
    owner_id TEXT NOT NULL,
    hat_id TEXT NOT NULL,
    project TEXT NOT NULL,
    external_key TEXT NOT NULL,
    ticket_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    PRIMARY KEY(owner_id,hat_id,project,external_key),
    UNIQUE(owner_id,hat_id,project,ticket_id),
    FOREIGN KEY(hat_id,owner_id) REFERENCES hats(id,owner_id) ON DELETE CASCADE
);

-- Retain keys after ticket deletion so a replay cannot recreate deleted work.
CREATE TABLE work_import_receipts (
    owner_id TEXT NOT NULL,
    hat_id TEXT NOT NULL,
    project TEXT NOT NULL,
    request_key TEXT NOT NULL,
    digest TEXT NOT NULL,
    PRIMARY KEY(owner_id,hat_id,project,request_key),
    FOREIGN KEY(hat_id,owner_id) REFERENCES hats(id,owner_id) ON DELETE CASCADE
);
CREATE INDEX work_project_ticket_page ON work_tickets(owner_id,hat_id,project,id);
CREATE TRIGGER work_import_hat_purge AFTER INSERT ON purged_hats BEGIN
 DELETE FROM work_import_keys WHERE owner_id=NEW.owner_id AND hat_id=NEW.hat_id;
 DELETE FROM work_import_receipts WHERE owner_id=NEW.owner_id AND hat_id=NEW.hat_id;
END;
