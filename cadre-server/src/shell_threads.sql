-- Keep idle compactions out of both the latest prompt and the presented run.
-- Mirrors isIdleCompactionMessage and isSilentShellRun in ProjectionStore.ts.
WITH prompts AS NOT MATERIALIZED (
    SELECT thread_id, message_id, updated_at,
           json_extract(payload_json, '$.createdBy') = 'user'
             AND json_extract(payload_json, '$.scheduledTaskId') IS NULL AS authored,
           lower(trim(json_extract(payload_json, '$.text'),
             char(9,10,11,12,13,32,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,
                  8200,8201,8202,8232,8233,8239,8287,12288,65279))) IS '/compact'
             AND coalesce(json_array_length(payload_json, '$.attachments'), 0) = 0
             AND (json_extract(payload_json, '$.idleCompaction') IS NOT NULL OR (
                json_extract(payload_json, '$.createdBy') IS 'agent'
                AND json_extract(payload_json, '$.creationSource') IS 'server'
             )) AS idle
    FROM orchestration_v2_projection_messages
    WHERE role = 'user'
), visible_runs AS NOT MATERIALIZED (
    SELECT r.* FROM orchestration_v2_projection_runs r
    WHERE r.status = 'failed' OR NOT (
        EXISTS (SELECT 1 FROM prompts p
                WHERE p.message_id = json_extract(r.payload_json, '$.userMessageId') AND p.idle)
        AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items i
                        WHERE i.thread_id = r.thread_id AND i.run_id = r.run_id
                        AND i.type = 'compaction' AND i.status = 'failed')
    )
)
SELECT t.thread_id, t.project_id, t.payload_json,
       (SELECT count(*) FROM orchestration_v2_projection_subagents child WHERE child.thread_id=t.thread_id
       AND child.status IN ('running','waiting','pending')) AS active_children,
       EXISTS (SELECT 1 FROM orchestration_v2_projection_runs r
               WHERE r.thread_id = t.thread_id AND (r.status IS NULL OR r.status NOT IN
                 ('preparing', 'starting', 'running', 'waiting', 'completed', 'interrupted', 'failed',
                  'queued', 'cancelled', 'rolled_back')))
       AS unsupported,
       (SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
        WHERE i.thread_id=t.thread_id AND i.run_id=activity.run_id AND i.status='waiting'
          AND i.type IN ('secret_request','link_request','feedback_request')
        ORDER BY i.ordinal DESC LIMIT 1) AS waiting_card,
       latest.status, latest.run_id, latest.requested_at, latest.completed_at,
       (SELECT r.run_id FROM visible_runs r
        WHERE r.thread_id = t.thread_id AND r.status IN ('preparing', 'starting', 'running')
        ORDER BY r.ordinal DESC, r.run_id DESC LIMIT 1) AS active_id,
       activity.status AS activity_status,
       coalesce(json_extract(activity.payload_json, '$.workStartedAt'),
                json_extract(activity.payload_json, '$.startedAt'), activity.requested_at) AS activity_started,
       EXISTS (SELECT 1 FROM orchestration_v2_projection_runs r
               WHERE r.thread_id = t.thread_id AND r.status IN ('preparing','starting','running','waiting','queued')) AS handoff_blocked,
       pending.runtime_request_id, pending.kind, pending.created_at AS pending_at,
       json_extract(pending.payload_json, '$.responseCapability.type') IS NOT 'message' AS blocking,
       json_extract(latest.payload_json, '$.startedAt') AS started_at,
       EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items i
               WHERE i.thread_id = t.thread_id AND i.run_id = latest.run_id
               AND i.type = 'run_interrupt_request' AND i.status <> 'cancelled') AS stop_requested,
       (SELECT p.updated_at FROM prompts p WHERE p.thread_id = t.thread_id AND NOT p.idle
        ORDER BY p.updated_at DESC, p.message_id DESC LIMIT 1) AS latest_prompt,
       (SELECT p.updated_at FROM prompts p WHERE p.thread_id = t.thread_id AND p.authored AND NOT p.idle
        ORDER BY p.updated_at DESC, p.message_id DESC LIMIT 1) AS latest_authored,
       EXISTS (SELECT 1 FROM orchestration_v2_projection_plans p
               WHERE p.thread_id = t.thread_id AND p.kind = 'proposed_plan' AND p.status = 'active') AS has_plan,
       -- Hidden queued inputs and rolled-back items do not count toward the visible timeline.
       coalesce(totals.item_count, 0) - coalesce((
           SELECT sum(CASE WHEN r.status = 'rolled_back' THEN c.item_count
                           WHEN r.status = 'queued' OR json_extract(r.payload_json, '$.startedAt') IS NULL THEN (
                               SELECT count(*) FROM orchestration_v2_projection_turn_items i
                               WHERE i.run_id = r.run_id AND i.type = 'user_message'
                                 AND json_valid(i.payload_json)
                                 AND json_extract(i.payload_json, '$.inputIntent') = 'queued_turn'
                           ) ELSE 0 END)
           FROM orchestration_v2_projection_runs r
           JOIN orchestration_v2_projection_turn_item_counts c
             ON c.thread_id = r.thread_id AND c.run_key = r.run_id
           WHERE r.thread_id = t.thread_id AND r.status IN ('rolled_back','queued','cancelled')
       ), 0) AS item_count
FROM orchestration_v2_projection_threads t
LEFT JOIN orchestration_v2_projection_thread_item_counts totals ON totals.thread_id = t.thread_id
LEFT JOIN orchestration_v2_projection_runs latest ON latest.run_id = (
    SELECT r.run_id FROM visible_runs r
    WHERE r.thread_id = t.thread_id
      AND NOT (r.status = 'queued' AND json_extract(r.payload_json, '$.queueHeld') IS 1)
      AND NOT (
          r.status = 'cancelled' AND json_extract(r.payload_json, '$.startedAt') IS NULL
          AND r.completed_at IS NOT NULL AND (
              SELECT 1 FROM visible_runs earlier
              WHERE earlier.thread_id = r.thread_id AND earlier.ordinal < r.ordinal
                AND earlier.status <> 'queued'
                AND (earlier.completed_at IS NULL OR julianday(earlier.completed_at) >= julianday(r.completed_at))
              ORDER BY earlier.ordinal DESC LIMIT 1
          ) IS NOT NULL
      )
    ORDER BY r.ordinal DESC, r.run_id DESC LIMIT 1
)
LEFT JOIN orchestration_v2_projection_runs activity ON activity.run_id = (
    SELECT r.run_id FROM visible_runs r
    WHERE r.thread_id = t.thread_id AND r.status IN ('preparing','starting','running','waiting')
    ORDER BY r.ordinal DESC, r.run_id DESC LIMIT 1
)
LEFT JOIN orchestration_v2_projection_runtime_requests pending ON pending.runtime_request_id = (
    SELECT q.runtime_request_id FROM orchestration_v2_projection_runtime_requests q
    WHERE q.thread_id = t.thread_id AND q.status = 'pending'
    ORDER BY (json_extract(q.payload_json, '$.responseCapability.type') IS 'message'), (q.kind = 'user_input') ASC, q.created_at DESC, q.runtime_request_id DESC LIMIT 1
)
WHERE t.deleted_at IS NULL AND (t.archived_at IS NOT NULL) = ?1
