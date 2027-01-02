-- Store only the input during review and only the mapping after apply.
CREATE TABLE work_plan_reviews(
    owner_id TEXT NOT NULL, hat_id TEXT NOT NULL, project_id TEXT NOT NULL,
    principal TEXT NOT NULL, id TEXT NOT NULL, digest TEXT NOT NULL,
    expires INTEGER NOT NULL, manifest TEXT, receipt TEXT, revision INTEGER,
    PRIMARY KEY(owner_id,id),
    FOREIGN KEY(owner_id,project_id) REFERENCES work_project_ids(owner_id,id) ON DELETE CASCADE,
    CHECK((manifest IS NULL) <> (receipt IS NULL))
);
CREATE INDEX work_plan_revisions ON work_plan_reviews(owner_id,project_id,revision);
CREATE INDEX work_plan_pending ON work_plan_reviews(owner_id,expires) WHERE receipt IS NULL;
CREATE TRIGGER work_plan_purge AFTER INSERT ON purged_hats BEGIN
 DELETE FROM work_plan_reviews WHERE owner_id=NEW.owner_id AND hat_id=NEW.hat_id;
END;
