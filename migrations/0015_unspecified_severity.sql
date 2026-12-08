-- Switchyard schema v15: a finding's severity may be 'unspecified'.
--
-- A report's finding without a severity is kept, with severity 'unspecified',
-- instead of discarding the whole report (2026-12-08 benchmark). SQLite cannot
-- change a CHECK constraint, so `findings` is rebuilt (copy, drop, rename) with
-- every row and its index unchanged. No table references `findings`, so
-- foreign keys stay on.

CREATE TABLE findings_v15 (
    id            TEXT    PRIMARY KEY NOT NULL,
    project_id    TEXT    NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    task_id       TEXT    NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    message_id    TEXT    NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    assignment_id TEXT    REFERENCES task_assignments (id) ON DELETE SET NULL,
    severity      TEXT    NOT NULL CHECK (severity IN ('info', 'low', 'medium', 'high', 'critical', 'unspecified')),
    title         TEXT    NOT NULL,
    explanation   TEXT,
    suggestion    TEXT,
    path          TEXT,
    line          INTEGER,
    status        TEXT    NOT NULL CHECK (status IN ('open', 'resolved', 'dismissed')),
    created_at    INTEGER NOT NULL,
    resolved_at   INTEGER
) STRICT;
INSERT INTO findings_v15 (id, project_id, task_id, message_id, assignment_id, severity, title, explanation,
                          suggestion, path, line, status, created_at, resolved_at)
SELECT id, project_id, task_id, message_id, assignment_id, severity, title, explanation,
       suggestion, path, line, status, created_at, resolved_at FROM findings;
DROP TABLE findings;
ALTER TABLE findings_v15 RENAME TO findings;
CREATE INDEX findings_task ON findings (task_id, status);
