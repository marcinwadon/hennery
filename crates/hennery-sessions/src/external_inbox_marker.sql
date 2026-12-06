-- Explicit, operator-set marker: this external client is a background
-- inbox watch/worker automation, never inferred from its label or any
-- client-supplied text. Default 0 keeps every existing client unmarked.
ALTER TABLE external_clients ADD COLUMN inbox_worker INTEGER NOT NULL DEFAULT 0 CHECK(inbox_worker IN (0,1));
