mod assets;
mod auth;
mod cli;
mod command;
mod connect;
mod detail;
mod devices;
mod diagnostics;
mod direct;
mod editor;
mod extensions;
mod files;
mod git;
mod guest;
mod native;
mod net;
mod peers;
mod preview;
mod project;
mod provider;
mod relay;
mod requests;
mod rpc;
mod scheduled;
mod search;
mod settings;
mod shell;
mod speech;
mod store;
mod terminal;
mod turn;
mod updates;
mod web;
mod widgets;
mod workflows;

mod configuration;
mod router;
mod startup;

use anyhow::{Context, Result, ensure};
#[cfg(test)]
use configuration::environment_id;
use configuration::{advertise_editing, config};
use router::routes;
use serde::Deserialize;
use serde_json::{Value, json};
use startup::parse_public_origin;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{net::TcpListener, sync::Semaphore};
use uuid::Uuid;

const PROTOCOL: u8 = 2;

type App = Arc<Server>;
struct Server {
    extensions: Arc<extensions::Manager>,
    cli_key: String,
    dev_origin: Option<String>,
    direct: direct::Direct,
    port: u16,
    cloud: Option<auth::connect::Host>,
    native_profiles: native::Profiles,
    requests: Option<requests::Requests>,
    guest_host: Option<String>,
    guest_media: guest::Media,
    guest_changes: std::sync::Mutex<()>,
    peers: peers::Peers,
    updates: Option<updates::Desktop>,
    assets: assets::Assets,
    pr_refreshes: git::Refreshes,
    clones: git::clone::Registry,
    setup: git::setup::Registry,
    preview: preview::Registry,
    trackers: Option<git::issues::trackers::Trackers>,
    relay: Option<relay::Client>,
    tunnel: preview::tunnel::Tunnel,
    commands: turn::output::Hub,
    diagnostics: diagnostics::Diagnostics,
    widgets: tokio::sync::broadcast::Sender<Arc<Value>>,
    workflows: workflows::Engine,
    scheduled: scheduled::Scheduler,
    settings: Arc<settings::Settings>,
    speech: speech::Speech,
    web_root: Option<Arc<web::Root>>,
    started: String,
    auth: auth::Auth,
    readiness_secret: Option<String>,
    config: Value,
    providers: Arc<provider::Instances>,
    installer: provider::install::Installer,
    registry: provider::registry::Registry,
    devices: devices::Devices,
    onepassword_cli: Option<PathBuf>,
    editors: editor::Editors,
    agent_slots: Arc<Semaphore>,
    git: Option<git::Git>,
    terminals: Option<terminal::Manager>,
    store: store::Store,
    event_log_id: String,
    sockets: Arc<Semaphore>,
    readers: Arc<Semaphore>,
    files: bool,
    file_write: bool,
    saves: std::sync::Mutex<()>,
}

impl Server {
    fn environment(&self) -> Value {
        let mut env = self.config["environment"].clone();
        env["capabilities"]["agentActivityPublishing"] =
            json!(self.cloud.as_ref().is_some_and(|h| h.publishing()));
        env
    }
    fn configuration(&self) -> Value {
        let mut config = self.settings.config(&self.config);
        config["environment"] = self.environment();
        config["directEndpoints"] = self.direct.endpoints(self.port);
        config["providers"] = self.providers.snapshot();
        config
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    startup::run().await
}
