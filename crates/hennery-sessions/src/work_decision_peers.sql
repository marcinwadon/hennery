CREATE TABLE work_decision_peer_consents (
    sequence INTEGER PRIMARY KEY,
    owner_id TEXT NOT NULL,
    id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    project_binding TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    host_id TEXT NOT NULL,
    agent TEXT NOT NULL,
    cwd TEXT NOT NULL,
    action TEXT NOT NULL CHECK(action IN ('grant','revoke')),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    UNIQUE(owner_id,id),
    FOREIGN KEY(owner_id,project_id) REFERENCES work_project_ids(owner_id,id) ON DELETE CASCADE
);
CREATE INDEX work_decision_peer_head ON work_decision_peer_consents(owner_id,project_id,session_id,sequence DESC);
CREATE INDEX work_decision_peer_session ON work_decision_peer_consents(owner_id,session_id,project_id,sequence DESC);
