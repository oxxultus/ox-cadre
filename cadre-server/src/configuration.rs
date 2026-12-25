use super::*;
use std::io::{self, Write};

pub(super) fn environment_id(dir: &Path, editable: bool) -> Result<String> {
    let path = dir.join(if editable {
        "workspace-id"
    } else {
        "environment-id"
    });
    if !path.try_exists()? {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(file, "{}", Uuid::new_v4())?;
        file.as_file().sync_all()?;
        if let Err(error) = file.persist_noclobber(&path)
            && error.error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
    }
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Invalid environment ID file"
    );
    let id = fs::read_to_string(path)?.trim().to_owned();
    ensure!(
        !id.is_empty(),
        "Empty environment ID. Restore the original file."
    );
    Ok(id)
}

pub(super) fn config(dir: &Path, editable: bool) -> Result<Value> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        "windows" => "windows",
        _ => "unknown",
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => "other",
    };
    Ok(json!({
        "environment": {
            "environmentId":environment_id(dir,editable)?, "label":if editable {"Cadre Rust Workspace"} else {"Cadre Rust Preview"},
            "serverVersion":env!("CARGO_PKG_VERSION"), "orchestrationProtocolVersion":PROTOCOL,
            "platform":{"os":os,"arch":arch},
            "capabilities":{"repositoryIdentity":false, "connectionProbe":true, "accessTokenRenewal":true}
        },
        "cwd":dir, "keybindingsConfigPath":dir.join("keybindings.json"),
        "keybindings":[], "issues":[], "providers":[], "availableEditors":[],
        "observability":{"logsDirectoryPath":dir.join("logs"),"localTracingEnabled":false,
            "otlpTracesEnabled":false,"otlpMetricsEnabled":false,"otlpLogsEnabled":false},
        "settings":{}, "threadLinkMetadata":true
    }))
}

pub(super) fn advertise_editing(
    caps: &mut Value,
    terminals: bool,
    managed: bool,
    has_secret_cli: bool,
) {
    for name in [
        "attachmentUploads",
        "sideChats",
        "threadSettlement",
        "threadSnooze",
        "threadPinning",
        "threadPinReorder",
        "threadActiveReorder",
        "threadVisitedTracking",
        "threadGroups",
        "threadWorkspaceMoves",
        "threadProjectFromScratch",
        "projectOrganization",
        "projectSettingsOverrides",
        "storageCleanup",
        "storageCleanupRun",
        "databaseStorage",
        "otlpEndpointCheck",
        "telemetryTiers",
        "commandOutputStreaming",
        "oneTimeSchedules",
        "freshContext",
        "scheduledTaskThreadModes",
        "scheduledTaskSendMode",
    ] {
        caps[name] = json!(true);
    }
    caps["scheduledTaskGateScripts"] = json!(terminals);
    caps["localServerStop"] = json!(cfg!(unix) && terminals);
    caps["textGeneratorUpdates"] = json!(managed);
    caps["secretSourceCheck"] = json!(managed || has_secret_cli);
}
