use super::{App, Driver, Session, auth, find, required, root};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const LIST: &str = "server.listAcpRegistryProviders";
const SET: &str = "server.setAcpRegistryProvider";
const DISABLE: &str = "server.disableAcpRegistryProvider";

pub(super) fn handles(tag: &str) -> bool {
    matches!(tag, LIST | SET | DISABLE)
}

fn opaque(v: &Value, max: usize) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.is_empty() && s.trim() == *s && s.len() <= max && !s.chars().any(char::is_control)
    })
}

fn base_url(v: &Value) -> Option<&str> {
    opaque(v, 2048).filter(|s| super::super::setup::valid_url(s) && !s.contains(['?', '#']))
}

fn list(result: &Value) -> Result<Vec<Value>> {
    let entries = result["providers"]
        .as_array()
        .context("Missing providers")?;
    Ok(entries.iter().take(64).filter_map(|row|{
        let id=opaque(&row["providerId"],256)?;
        let required=row["required"].as_bool()?;
        let supported=row["supported"].as_array()?.iter().filter_map(|v|opaque(v,64)).take(16).collect::<Vec<_>>();
        // ACP can return authentication headers. They never belong in a client snapshot.
        let current=&row["current"];
        let current=opaque(&current["apiType"],64).zip(base_url(&current["baseUrl"]))
            .map(|(kind,url)|json!({"apiType":kind,"baseUrl":url}));
        Some(json!({"providerId":id,"supported":supported,"required":required,"current":current}))
    }).collect())
}

fn settings(input: &Value, entries: &[Value], disable: bool) -> Result<Value> {
    let id = required(input, "providerId")?;
    let mut matches = entries.iter().filter(|v| v["providerId"] == id);
    let entry = matches.next().context("Unknown provider")?;
    ensure!(matches.next().is_none(), "Ambiguous provider");
    if disable {
        ensure!(entry["required"] == false, "Provider is required");
        return Ok(json!({"providerId":id}));
    }
    let kind = required(input, "apiType")?;
    ensure!(
        entry["supported"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == kind)),
        "Unknown API type"
    );
    let url = base_url(&input["baseUrl"]).context("Invalid API address")?;
    let mut value = json!({"providerId":id,"apiType":kind,"baseUrl":url});
    if let Some(headers) = input.get("headers") {
        let fields = headers.as_object().context("Invalid headers")?;
        ensure!(fields.len() <= 32, "Too many headers");
        for (name, header) in fields {
            ensure!(
                !name.is_empty()
                    && name.len() <= 128
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    && header
                        .as_str()
                        .is_some_and(|s| s.len() <= 8192 && !s.chars().any(char::is_control)),
                "Invalid header"
            );
        }
        value["headers"] = headers.clone();
    }
    Ok(value)
}

async fn request(app: &App, tag: &str, input: &Value) -> Result<Option<Value>> {
    let instance = required(input, "instanceId")?;
    let agent = find(app, instance).context("Missing provider")?;
    if agent.driver != Driver::AcpRegistry || !agent.manage_sessions {
        return Ok(None);
    }
    let cwd = root(&*app.store.connection()?, required(input, "projectId")?)?;
    let (path, _) = crate::git::registered(app, &cwd).await?;
    ensure!(path == Path::new(&cwd), "Project path changed");
    let exclusive = agent.sessions.clone().try_write_owned()?;
    let Session::Acp(mut client) = agent.connect(&path, false).await? else {
        return Ok(None);
    };
    if !client.configurable_providers() {
        return Ok(None);
    }
    let entries = list(&client.list_providers().await?)?;
    if tag == LIST {
        return Ok(Some(json!({"providers":entries})));
    }
    let disable = tag == DISABLE;
    let data = settings(input, &entries, disable)?;
    agent.changing_provider()?;
    client.configure_provider(data, disable).await?;
    drop(client);
    drop(exclusive);
    Ok(Some(if disable {
        json!({"disabled":true})
    } else {
        json!({"configured":true})
    }))
}

pub(super) async fn call(
    app: &App,
    access: auth::Permissions,
    tag: &str,
    input: &Value,
) -> Result<Value, Value> {
    if tag != LIST && !access.providers_manage {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::PROVIDERS_MANAGE,"message":"Missing provider permission."}),
        );
    }
    let reason = match tokio::time::timeout(Duration::from_secs(30), request(app, tag, input)).await
    {
        Ok(Ok(Some(value))) => {
            if tag != LIST
                && let Some(agent) = input["instanceId"].as_str().and_then(|id| find(app, id))
            {
                let _ = agent.refresh(true).await;
            }
            return Ok(value);
        }
        Ok(Ok(None)) => "providers_unsupported",
        _ if tag == LIST => "providers_list_failed",
        _ => "provider_configuration_failed",
    };
    Err(
        json!({"_tag":"AcpRegistryOperationError","reason":reason,"message":"Check the ACP agent capabilities, active sessions and API settings."}),
    )
}
