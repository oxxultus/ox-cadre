use super::{App, ServiceReply, auth};
use serde_json::{Value, json};

// Keep slow calls on the socket's pending stream so interrupts can drop them.
#[derive(Clone, Copy)]
pub(super) enum Service {
    Extensions,
    Output,
    Update,
    Answer,
    GuestShare,
    StopWorkflow,
    Handoff,
    Peers,
    RelayStatus,
    Widgets,
    Workflows,
    Scheduled,
    Search,
    NpmRelease,
    Devices,
    Account,
    Install,
    Registry,
    McpApp,
    Assets,
    History,
    Clone,
    Diagnostics,
    Settings,
    Issues,
    Editor,
    Git,
    Files,
    Provider,
}

fn background_git(tag: &str, payload: &Value) -> bool {
    (tag == "orchestration.launchThread" && payload["workspaceStrategy"]["type"] == "worktree")
        || crate::git::handles(tag)
            && (tag.starts_with("pullRequests.")
                || tag.starts_with("orchestration.")
                || tag == "server.discoverSourceControl"
                || tag == "workspace.addTaskFolderRepository"
                || tag == "git.preparePullRequestThread")
}

impl Service {
    pub(super) fn resolve(tag: &str, payload: &Value) -> Option<Self> {
        Some(match tag {
            "orchestration.getWorkflowScript"
            | "workflows.subscribe"
            | "workflows.counts"
            | "workflows.get"
            | "workflows.about"
            | "workflows.webApps"
            | "workflows.changeWebApp"
            | "workflows.getDefinition"
            | "workflows.saveDefinition"
            | "workflows.deleteDefinition"
            | "workflows.answer"
            | "workflows.resume"
            | "workflows.cancel"
            | "workflows.start"
            | "workflows.hook" => Self::Workflows,
            "extensions.manage" => Self::Extensions,
            "orchestration.subscribeCommandOutput" => Self::Output,
            "server.updateServer" | "server.commitDesktopUpdate" => Self::Update,
            _ if crate::requests::handles(tag) => Self::Answer,
            "guestShare.create" => Self::GuestShare,
            "orchestration.stopWorkflow" => Self::StopWorkflow,
            _ if tag.starts_with("threadHandoff.") => Self::Handoff,
            _ if tag.starts_with("peerLinks.") => Self::Peers,
            "cloud.getRelayClientStatus" => Self::RelayStatus,
            _ if crate::widgets::handles(tag) => Self::Widgets,
            _ if crate::scheduled::handles(tag) => Self::Scheduled,
            _ if crate::search::handles(tag) => Self::Search,
            "server.getNpmRelease" => Self::NpmRelease,
            _ if crate::devices::handles(tag) => Self::Devices,
            "provider.consumeResetCredit" | "provider.uploadFeedback" => Self::Account,
            _ if tag.starts_with("provider.install.") => Self::Install,
            _ if crate::provider::registry::handles(tag) => Self::Registry,
            "mcpApps.readResource"
            | "mcpApps.toolInfo"
            | "mcpApps.callTool"
            | "mcpApps.updateModelContext" => Self::McpApp,
            _ if crate::assets::handles(tag) => Self::Assets,
            _ if crate::provider::history::handles(tag) => Self::History,
            _ if crate::git::clone::handles(tag) => Self::Clone,
            _ if crate::diagnostics::handles(tag) => Self::Diagnostics,
            _ if crate::settings::handles(tag) => Self::Settings,
            _ if crate::git::issues::handles(tag) => Self::Issues,
            "shell.openInEditor" => Self::Editor,
            _ if background_git(tag, payload) => Self::Git,
            _ if crate::files::handles(tag) => Self::Files,
            "provider.mcpSignIn.start"
            | "provider.mcpSignIn.complete"
            | "mcpGateway.signIn.complete"
            | "server.refreshProviders"
            | "server.getProviderRuntimeModeLimits"
            | "server.logoutAcpRegistry"
            | "provider.auth.start"
            | "provider.auth.logout"
            | "provider.auth.subscribe" => Self::Provider,

            _ if tag.starts_with("provider.chatgpt.") => Self::Provider,
            _ => return None,
        })
    }

    pub(super) async fn run(
        self,
        app: App,
        access: auth::Permissions,
        current: uuid::Uuid,
        tag: String,
        payload: Value,
    ) -> (bool, Result<ServiceReply, Value>) {
        let finite = matches!(self, Self::Output) || tag == "orchestration.searchThreadStream";
        let result = match self {
            Self::Extensions => crate::extensions::call(&app, access, current, payload)
                .await
                .map(|v| (v, None)),
            Self::Output => crate::turn::output::subscribe(app, payload).await,
            Self::Update => crate::updates::call(&app, access, current, &tag, &payload, None)
                .await
                .map(|v| (v, None)),
            Self::Answer => crate::requests::answer(&app, access, &tag, &payload)
                .await
                .map(|v| (v, None)),
            Self::GuestShare => crate::guest::create(app, access, payload)
                .await
                .map(|v| (v, None)),
            Self::StopWorkflow => crate::provider::claude::stop(&app, access, &payload).await,
            Self::Handoff => crate::peers::handoff::call(&app, access, &tag, &payload)
                .await
                .map(|v| (v, None)),
            Self::Peers => crate::peers::call(&app, access, &tag, &payload)
                .await
                .map(|v| (v, None)),
            Self::RelayStatus => crate::relay::Client::status(&app, access)
                .await
                .map(|v| (v, None)),
            Self::Widgets => crate::widgets::call(app, access, tag, payload).await,
            Self::Workflows => crate::workflows::call(app, access, current, tag, payload).await,
            Self::Scheduled => crate::scheduled::call(app, access, tag, payload).await,
            Self::Search => crate::search::call(&app, tag, payload)
                .await
                .map(|v| (v, None)),
            Self::NpmRelease => crate::net::release(&payload)
                .await
                .map(|value| (value, None))
                .map_err(|_| {
                    json!({
                       "_tag":"ServerNpmReleaseError",
                       "reason":"Unable to resolve this Cadre release."
                    })
                }),
            Self::Devices => app.devices.call(&app, access, &tag, &payload).await,
            Self::Account => crate::provider::account::call(&app, access, &tag, &payload)
                .await
                .map(|v| (v, None)),
            Self::Install => app.installer.call(&app, access, &tag, &payload).await,
            Self::Registry => crate::provider::registry::call(&app, access, &tag, &payload)
                .await
                .map(|v| (v, None)),
            Self::McpApp => crate::provider::apps::call(&app, access, &tag, payload)
                .await
                .map(|v| (v, None)),
            Self::Assets => crate::assets::call(&app, access, current, tag, payload)
                .await
                .map(|v| (v, None)),
            Self::History => crate::provider::history::call(app, access, tag, payload).await,
            Self::Clone => crate::git::clone::call(&app, access, current, &tag, payload).await,
            Self::Diagnostics => crate::diagnostics::call(app, access, tag, payload).await,
            Self::Settings => crate::settings::call(&app, access, tag, payload)
                .await
                .map(|v| (v, None)),
            Self::Issues => crate::git::issues::call(&app, access, &tag, &payload).await,
            Self::Editor => crate::editor::call(&app, access, &payload)
                .await
                .map(|v| (v, None)),
            Self::Git => crate::git::call(&app, access, &tag, payload).await,
            Self::Files => crate::files::call(&app, access, &tag, payload)
                .await
                .map(|value| (value, None)),
            Self::Provider => crate::provider::call(&app, access, current, &tag, payload).await,
        };
        (finite, result)
    }
}
