use super::{Driver, Pool, Provider, required};
use crate::{
    command::{self, Event},
    detail,
    project::managed,
};
use anyhow::{Result, ensure};
use cadre_provider_core::RuntimeMode;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

impl Provider {
    pub(crate) fn supports_mode(&self, mode: &str) -> bool {
        self.runtime_modes.contains(&mode)
    }

    pub(super) fn supports_interaction(&self, mode: &str) -> bool {
        mode == "default"
            || (mode == "plan" && matches!(self.driver, Driver::Codex | Driver::ClaudeAgent))
    }

    pub(super) fn change_selection(
        &self,
        pool: &Pool,
        db: &Connection,
        id: &str,
        now: &str,
        input: &Value,
    ) -> Result<Vec<Event>> {
        let mut thread = detail::thread(db, id)?;
        let mut events = Vec::new();
        let mode = input["type"] == "thread.runtime-mode.set";
        let inline = input["type"] == "message.dispatch";
        if inline && input["modelSelection"] == thread["modelSelection"] {
            return Ok(events);
        }
        ensure!(
            thread["archivedAt"].is_null()
                && (thread["forkedFrom"].is_null() || thread["forkedFrom"]["type"] == "run"),
            "Thread unavailable"
        );
        command::ensure_idle_or_held(db, id, mode)?;
        let event = if input["type"] == "thread.interaction-mode.set" {
            command::allow_only(input, &["interactionMode"])?;
            ensure!(
                thread["providerInstanceId"] == self.instance
                    && self.supports_interaction(required(input, "interactionMode")?),
                "Unsupported interaction mode"
            );
            thread["interactionMode"] = input["interactionMode"].clone();
            "thread.interaction-mode-updated"
        } else if mode {
            command::allow_only(input, &["runtimeMode", "expectedProviderInstanceId"])?;
            ensure!(
                thread["providerInstanceId"] == self.instance
                    && self.supports_mode(required(input, "runtimeMode")?),
                "Unsupported runtime mode"
            );
            crate::turn::queue::limit_permissions(db, &thread, &input["runtimeMode"], &mut events)?;
            thread["runtimeMode"] = input["runtimeMode"].clone();
            "thread.runtime-mode-updated"
        } else {
            if !inline {
                command::allow_only(input, &["modelSelection"])?;
            }
            let selection = &input["modelSelection"];
            let model = required(selection, "model")?;
            let switching = thread["providerInstanceId"] != self.instance;
            if inline && let Some(modes) = input.get("turnModes") {
                thread["runtimeMode"] = modes["runtimeMode"].clone();
                thread["interactionMode"] = modes["interactionMode"].clone();
            }
            let mode = RuntimeMode::parse(required(&thread, "runtimeMode")?)?;
            if !self.supports_mode(mode.id()) {
                // Keep the permission downgrade and provider switch in the same transaction.
                let supervised = RuntimeMode::Supervised.id();
                ensure!(
                    switching && self.supports_mode(supervised),
                    "Unsupported runtime mode"
                );
                thread["runtimeMode"] = json!(supervised);
            }
            if switching && !self.supports_interaction(required(&thread, "interactionMode")?) {
                thread["interactionMode"] = json!("default");
            }
            ensure!(
                selection["instanceId"] == self.instance
                    && pool.setup.allows(&self.models, model)
                    && self.supports_interaction(required(&thread, "interactionMode")?),
                "Invalid selection"
            );
            let options = command::model_options(selection)?;
            ensure!(
                self.driver == Driver::Codex || options.service_tier.is_none(),
                "Unsupported service tier"
            );
            if switching {
                ensure!(
                    crate::peers::handoff::writable(&thread)
                        && thread["guestShare"].is_null()
                        && thread["delegatedFrom"].is_null()
                        && thread["lineage"]["relationshipToParent"] != "subagent",
                    "Provider switch requires a writable, independent chat"
                );
                if let Some(active) = thread["activeProviderThreadId"].as_str() {
                    let session:Option<String>=db.query_row("SELECT json_extract(payload_json,'$.providerSessionId')
                        FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 AND provider_thread_id=?2",
                        [id,active],|r|r.get(0))?;
                    if let Some(key) = session {
                        crate::turn::provider_session::unbind(
                            db,
                            id,
                            &key,
                            now,
                            None,
                            &mut events,
                        )?;
                    }
                    let raw:String = db.query_row("UPDATE orchestration_v2_projection_provider_threads
                        SET status='closed',updated_at=?3,payload_json=json_set(payload_json,'$.status','closed','$.updatedAt',?3,'$.providerSessionId',NULL)
                        WHERE thread_id=?1 AND provider_thread_id=?2 RETURNING payload_json",
                        params![id,active,now],|r|r.get(0))?;
                    events.push(Event::new(
                        "provider-thread.updated",
                        serde_json::from_str(&raw)?,
                        None,
                    ));
                    thread["activeProviderThreadId"] = Value::Null;
                }
                // Keep the transcript, but never offer one provider another provider's native session.
                db.execute("DELETE FROM cadre_acp_sessions WHERE thread_id=?1", [id])?;
                db.execute(
                    "INSERT OR IGNORE INTO cadre_portable_threads(thread_id) VALUES(?1)",
                    [id],
                )?;
            } else if thread["modelSelection"] != *selection {
                let old = required(&thread["modelSelection"], "model")?;
                if let Some(idle) = pool.idle.get(id) {
                    ensure!(
                        idle.supports_load
                            || (old == model
                                && (options.reasoning.is_some() || self.driver == Driver::Codex)),
                        "Agent cannot reload the session"
                    );
                }
                if old != model {
                    self.rebind_model(db, &thread, old, model, &pool.setup.epoch)?;
                }
            }
            thread["providerInstanceId"] = json!(self.instance);
            thread["modelSelection"] = selection.clone();
            if switching {
                "thread.provider-switched"
            } else {
                "thread.model-selection-updated"
            }
        };
        thread["updatedAt"] = json!(now);
        ensure!(
            db.execute(
                "UPDATE orchestration_v2_projection_threads SET provider_instance_id=?1,
             default_provider=?1,runtime_mode=?2,updated_at=?3,payload_json=?4,interaction_mode=?6,active_provider_thread_id=?7
             WHERE thread_id=?5 AND deleted_at IS NULL",
                params![
                    self.instance,
                    required(&thread, "runtimeMode")?,
                    now,
                    thread.to_string(),
                    id,
                    required(&thread, "interactionMode")?,
                    thread["activeProviderThreadId"].as_str()
                ]
            )? == 1,
            "Thread unavailable"
        );
        events.push(Event::new(event, thread, None));
        Ok(events)
    }

    // A model change may only replace the model component of a verified session binding.
    fn rebind_model(
        &self,
        db: &Connection,
        thread: &Value,
        old: &str,
        model: &str,
        epoch: &str,
    ) -> Result<()> {
        let id = required(thread, "id")?;
        let Some(binding) = db
            .query_row(
                "SELECT binding FROM cadre_acp_sessions WHERE thread_id=?1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(());
        };
        let project = required(thread, "projectId")?;
        let root = db.query_row(
            "SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",
            [project],|r|r.get(0))?;
        let cwd = managed::cwd(db, thread, root, false)?;
        ensure!(
            self.workspace_binding(project, old, &cwd, epoch)? == binding,
            "Provider binding changed"
        );
        let next = self.workspace_binding(project, model, &cwd, epoch)?;
        db.execute(
            "UPDATE cadre_acp_sessions SET binding=?1 WHERE thread_id=?2",
            params![next, id],
        )?;
        Ok(())
    }
}
