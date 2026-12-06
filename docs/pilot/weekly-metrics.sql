-- Switchyard pilot: weekly counts. Prints numbers only, never task text, code,
-- commands or agent output. Opens nothing for writing when run as below.
--
--   sqlite3 -readonly "$HOME/Library/Application Support/Switchyard/switchyard.db" < weekly-metrics.sql
--
-- The window is the last 7 days. Change 7 below for another window.

.mode list
.separator ": "
WITH since AS (SELECT (CAST(strftime('%s', 'now') AS INTEGER) - 7 * 86400) * 1000 AS ms),
     ev AS (SELECT * FROM events, since WHERE occurred_at >= since.ms)
SELECT 'missions started (fixed workflow)',
       (SELECT count(*) FROM ev WHERE event_type = 'workflow.started'
          AND json_extract(payload, '$.definition') = 'engineering')
UNION ALL SELECT 'missions started (agent team)',
       (SELECT count(*) FROM ev WHERE event_type = 'workflow.started'
          AND json_extract(payload, '$.definition') = 'organization')
UNION ALL SELECT 'missions delivered (merged after your approval)',
       (SELECT count(*) FROM ev WHERE event_type = 'workflow.delivered')
UNION ALL SELECT 'missions failed',
       (SELECT count(*) FROM ev WHERE event_type = 'workflow.failed')
UNION ALL SELECT 'missions cancelled or stopped',
       (SELECT count(*) FROM ev WHERE event_type = 'workflow.cancelled')
UNION ALL SELECT 'tasks created (all kinds)',
       (SELECT count(*) FROM ev WHERE event_type = 'task.created')
UNION ALL SELECT 'permission requests answered by you',
       (SELECT count(*) FROM ev WHERE event_type = 'agent.permission_resolved'
          AND json_extract(payload, '$.source') = 'operator')
UNION ALL SELECT 'permission requests expired (denied by timeout)',
       (SELECT count(*) FROM ev WHERE event_type = 'agent.permission_resolved'
          AND json_extract(payload, '$.status') = 'expired')
UNION ALL SELECT 'interventions requested by you',
       (SELECT count(DISTINCT json_extract(payload, '$.id') || '/' || ifnull(task_id, ''))
          FROM ev WHERE event_type = 'organization.intervention'
          AND json_extract(payload, '$.requested_by') = 'user')
UNION ALL SELECT 'interventions proposed by Switchyard or a supervisor',
       (SELECT count(DISTINCT json_extract(payload, '$.id') || '/' || ifnull(task_id, ''))
          FROM ev WHERE event_type = 'organization.intervention'
          AND json_extract(payload, '$.requested_by') <> 'user')
UNION ALL SELECT 'retries carried out',
       (SELECT count(*) FROM ev WHERE event_type = 'organization.intervention'
          AND json_extract(payload, '$.kind') = 'retry'
          AND json_extract(payload, '$.status') = 'executed')
UNION ALL SELECT 'workflows resumed (after a wait or restart)',
       (SELECT count(*) FROM ev WHERE event_type = 'workflow.resumed')
UNION ALL SELECT 'agent turns that failed (limits, errors)',
       (SELECT count(*) FROM ev WHERE event_type = 'agent.turn_completed'
          AND json_extract(payload, '$.failure') IS NOT NULL)
UNION ALL SELECT 'tasks the watchdog flagged as stuck',
       (SELECT count(DISTINCT task_id) FROM ev WHERE event_type = 'task.stuck_changed')
UNION ALL SELECT 'teams stopped for you (escalations)',
       (SELECT count(*) FROM ev WHERE event_type = 'organization.escalated')
UNION ALL SELECT 'days with any activity',
       (SELECT count(DISTINCT date(occurred_at / 1000, 'unixepoch', 'localtime')) FROM ev);
