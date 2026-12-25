-- Standalone Cadre preview. Columns follow the T3 v2 projections at migration 179.
-- This database is private to the Rust server. Never run this against a supplied snapshot.

CREATE TABLE orchestration_command_receipts (
    command_id TEXT PRIMARY KEY,
    aggregate_kind TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    accepted_at TEXT NOT NULL,
    result_sequence INTEGER NOT NULL,
    status TEXT NOT NULL,
    error TEXT,
    command_type TEXT NOT NULL DEFAULT 'legacy'
);

CREATE TABLE orchestration_events (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    aggregate_kind TEXT NOT NULL,
    stream_id TEXT NOT NULL,
    stream_version INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    occurred_at TEXT NOT NULL,
    command_id TEXT,
    causation_event_id TEXT,
    correlation_id TEXT,
    actor_kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    application_event_version INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE orchestration_v2_command_receipts (
    command_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    command_type TEXT NOT NULL,
    accepted_at TEXT NOT NULL,
    result_sequence INTEGER NOT NULL,
    status TEXT NOT NULL,
    error TEXT
);

CREATE TABLE orchestration_v2_projection_checkpoint_scopes (
    scope_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    run_id TEXT,
    node_id TEXT NOT NULL,
    parent_scope_id TEXT,
    provider_thread_id TEXT,
    kind TEXT NOT NULL,
    ordinal_within_parent INTEGER NOT NULL,
    advances_app_run_count INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    payload_json TEXT NOT NULL
);

CREATE TABLE orchestration_v2_projection_checkpoints (
    checkpoint_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    run_id TEXT,
    node_id TEXT NOT NULL,
    parent_checkpoint_id TEXT,
    ordinal_within_scope INTEGER NOT NULL,
    app_run_ordinal INTEGER,
    status TEXT NOT NULL,
    captured_at TEXT NOT NULL,
    payload_json TEXT NOT NULL
);

CREATE TABLE orchestration_v2_projection_context_handoffs (
    context_handoff_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    target_run_id TEXT NOT NULL,
    to_provider_thread_id TEXT NOT NULL,
    strategy TEXT NOT NULL,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL
);

CREATE TABLE orchestration_v2_projection_context_transfers (
    context_transfer_id TEXT PRIMARY KEY,
    source_thread_id TEXT NOT NULL,
    target_thread_id TEXT NOT NULL,
    target_run_id TEXT,
    type TEXT NOT NULL,
    status TEXT NOT NULL,
    source_provider TEXT,
    target_provider TEXT,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    source_provider_instance_id TEXT,
    target_provider_instance_id TEXT
);

CREATE TABLE orchestration_v2_projection_messages (
    message_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    run_id TEXT,
    node_id TEXT,
    role TEXT NOT NULL,
    streaming INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    search_text TEXT,
    cjk_bigrams TEXT
);

CREATE TABLE orchestration_v2_projection_metadata (
    projection_name TEXT PRIMARY KEY,
    schema_version INTEGER NOT NULL,
    last_sequence INTEGER NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE orchestration_v2_projection_nodes (
    node_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    run_id TEXT,
    parent_node_id TEXT,
    root_node_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    provider_thread_id TEXT,
    provider_turn_id TEXT,
    runtime_request_id TEXT,
    checkpoint_scope_id TEXT,
    started_at TEXT,
    completed_at TEXT,
    payload_json TEXT NOT NULL
);

CREATE TABLE orchestration_v2_projection_plans (
    plan_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    run_id TEXT,
    node_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    payload_json TEXT NOT NULL
);

CREATE TABLE orchestration_v2_projection_provider_session_bindings (
    provider_session_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
      PRIMARY KEY (provider_session_id, thread_id)
);

CREATE TABLE orchestration_v2_projection_provider_sessions (
    provider_session_id TEXT PRIMARY KEY,
    thread_id TEXT,
    provider TEXT NOT NULL,
    status TEXT NOT NULL,
    model TEXT,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    driver TEXT,
    provider_instance_id TEXT
);

CREATE TABLE orchestration_v2_projection_provider_threads (
    provider_thread_id TEXT PRIMARY KEY,
    thread_id TEXT,
    owner_node_id TEXT,
    provider TEXT NOT NULL,
    provider_session_id TEXT,
    status TEXT NOT NULL,
    first_run_ordinal INTEGER,
    last_run_ordinal INTEGER,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    driver TEXT,
    provider_instance_id TEXT
);

CREATE TABLE orchestration_v2_projection_provider_turns (
    provider_turn_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    provider_thread_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    run_attempt_id TEXT,
    ordinal INTEGER NOT NULL,
    status TEXT NOT NULL,
    started_at TEXT,
    completed_at TEXT,
    payload_json TEXT NOT NULL
);

CREATE TABLE orchestration_v2_projection_run_attempts (
    attempt_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    attempt_ordinal INTEGER NOT NULL,
    root_node_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    provider_thread_id TEXT NOT NULL,
    provider_turn_id TEXT,
    status TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    provider_instance_id TEXT
);

CREATE TABLE orchestration_v2_projection_runs (
    run_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    provider TEXT NOT NULL,
    provider_thread_id TEXT,
    status TEXT NOT NULL,
    requested_at TEXT NOT NULL,
    completed_at TEXT,
    payload_json TEXT NOT NULL,
    provider_instance_id TEXT,
    model_anchor INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE orchestration_v2_projection_runtime_requests (
    runtime_request_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    provider_turn_id TEXT,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    resolved_at TEXT,
    payload_json TEXT NOT NULL
);

CREATE TABLE orchestration_v2_projection_subagents (
    subagent_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    run_id TEXT,
    parent_node_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    provider_thread_id TEXT,
    child_thread_id TEXT,
    origin TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at TEXT,
    completed_at TEXT,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    driver TEXT,
    provider_instance_id TEXT,
    completion_delivery_state TEXT
);

CREATE TABLE orchestration_v2_projection_thread_item_counts (
    thread_id TEXT PRIMARY KEY,
    item_count INTEGER NOT NULL
) WITHOUT ROWID
  ;

CREATE TABLE orchestration_v2_projection_threads (
    thread_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    title TEXT NOT NULL,
    default_provider TEXT NOT NULL,
    runtime_mode TEXT NOT NULL,
    interaction_mode TEXT NOT NULL,
    active_provider_thread_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    archived_at TEXT,
    deleted_at TEXT,
    payload_json TEXT NOT NULL,
    provider_instance_id TEXT,
    fork_run_ids_json TEXT
);

CREATE TABLE orchestration_v2_projection_turn_item_counts (
    thread_id TEXT NOT NULL,
    run_key TEXT NOT NULL,
    item_count INTEGER NOT NULL,
      PRIMARY KEY (thread_id, run_key)
) WITHOUT ROWID
  ;

CREATE TABLE orchestration_v2_projection_turn_items (
    turn_item_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    run_id TEXT,
    node_id TEXT,
    provider_thread_id TEXT,
    provider_turn_id TEXT,
    parent_item_id TEXT,
    ordinal INTEGER NOT NULL,
    type TEXT NOT NULL,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    inline_work_output INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE projection_projects (
    project_id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    workspace_root TEXT NOT NULL,
    scripts_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    deleted_at TEXT,
    default_model_selection_json TEXT,
    default_thread_env_mode TEXT,
    favicon_path TEXT,
    auto_pull INTEGER NOT NULL DEFAULT 0,
    project_icon_json TEXT,
    pinned_at TEXT,
    archived_at TEXT,
    has_custom_title INTEGER NOT NULL DEFAULT 0,
    tracked_folders_json TEXT NOT NULL DEFAULT '[]'
);

CREATE UNIQUE INDEX event_versions ON orchestration_events(aggregate_kind,stream_id,stream_version);
CREATE INDEX thread_listing ON orchestration_v2_projection_threads(archived_at,created_at);
CREATE INDEX thread_runs ON orchestration_v2_projection_runs(thread_id,ordinal);
CREATE INDEX thread_items ON orchestration_v2_projection_turn_items(thread_id,ordinal);
CREATE INDEX thread_messages ON orchestration_v2_projection_messages(thread_id,created_at);
CREATE INDEX thread_requests ON orchestration_v2_projection_runtime_requests(thread_id,status);
INSERT INTO orchestration_v2_projection_metadata(projection_name,schema_version,last_sequence,updated_at)
VALUES('thread-projections',1,0,strftime('%Y-%m-%dT%H:%M:%fZ','now'));
