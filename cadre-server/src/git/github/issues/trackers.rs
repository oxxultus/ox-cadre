use super::{auth, project_paths};
use crate::{App, net};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use tokio::sync::Mutex;

mod read;
pub(super) use read::valid_key;

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Account {
    tracker: String,
    account_id: Option<String>,
    token: String,
    fields: Value,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Vault {
    accounts: Vec<Account>,
    bindings: BTreeMap<String, Value>,
}

pub(crate) struct Trackers {
    file: PathBuf,
    vault: Mutex<Vault>,
    http: reqwest::Client,
}

fn error(tracker: &str, reason: &str, detail: &str) -> Value {
    let tracker = match tracker {
        "jira" => "jira",
        "linear" => "linear",
        _ => "unknown",
    };
    json!({"_tag":"IssueTrackerConnectionError","tracker":tracker,"reason":reason,"detail":detail})
}
fn failure(tracker: &str) -> Value {
    error(
        tracker,
        "failed",
        "Check the tracker, account, project and team settings.",
    )
}
fn descriptor(tracker: &str, id: Option<&str>) -> Value {
    let mut item = if tracker == "jira" {
        json!({"tracker":"jira","displayName":"Jira","host":"atlassian.net","scopeNoun":"project",
        "credential":{"label":"API token","helpUrl":"https://id.atlassian.com/manage-profile/security/api-tokens",
            "fields":[{"key":"site","label":"Site","placeholder":"yourteam.atlassian.net"},{"key":"email","label":"Account email","placeholder":"you@example.com"}]}})
    } else {
        json!({"tracker":"linear","displayName":"Linear","host":"linear.app","scopeNoun":"team",
        "credential":{"label":"Personal API key","helpUrl":"https://linear.app/settings/account/security"}})
    };
    if let Some(id) = id {
        item["accountId"] = json!(id);
    }
    item["connected"] = json!(false);
    item["account"] = Value::Null;
    item["detail"] = Value::Null;
    item["scopes"] = json!([]);
    item
}

pub(super) fn valid_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= 128
        && scope
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn jira_fields(fields: &Value) -> Result<Value> {
    let site = crate::command::required(fields, "site")?
        .trim()
        .to_ascii_lowercase();
    let host = if valid_scope(&site) {
        format!("{site}.atlassian.net")
    } else {
        let url = reqwest::Url::parse(&format!(
            "https://{}",
            site.strip_prefix("https://").unwrap_or(&site)
        ))?;
        ensure!(
            url.username().is_empty() && url.password().is_none() && url.port().is_none(),
            "Unexpected Jira URL"
        );
        url.host_str().context("Missing site")?.to_owned()
    };
    let label = host
        .strip_suffix(".atlassian.net")
        .context("Expected Jira Cloud site")?;
    ensure!(
        valid_scope(label)
            && label.len() <= 63
            && !label.contains('_')
            && !label.starts_with('-')
            && !label.ends_with('-'),
        "Invalid Jira Cloud site"
    );
    let email = crate::command::required(fields, "email")?.trim();
    ensure!(
        email.contains('@') && email.len() <= 512 && !email.contains([':', '\r', '\n', ' ']),
        "Invalid Jira email"
    );
    Ok(json!({"site":host,"email":email}))
}
fn string<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Missing tracker field")
}
fn selected(binding: &Value) -> impl Iterator<Item = &str> {
    binding["scope"].as_str().into_iter().chain(
        binding["additionalScopes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
}

impl Account {
    fn matches(&self, tracker: &str, id: Option<&str>) -> bool {
        self.tracker == tracker && self.account_id.as_deref() == id
    }
    fn bound(&self, binding: &Value) -> bool {
        binding["tracker"] == self.tracker
            && binding["accountId"].as_str() == self.account_id.as_deref()
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.token.is_empty()
                && self.token.len() <= 4096
                && self.token.bytes().all(|b| b.is_ascii_graphic()),
            "Invalid tracker key"
        );
        ensure!(
            self.tracker == "linear" && self.fields.is_null()
                || self.tracker == "jira" && jira_fields(&self.fields)? == self.fields,
            "Invalid tracker settings"
        );
        Ok(())
    }
    async fn query(&self, http: &reqwest::Client, query: &str, variables: Value) -> Result<Value> {
        let result = net::json(
            http.post("https://api.linear.app/graphql")
                .header("authorization", &self.token)
                .json(&json!({"query":query,"variables":variables})),
            4 * 1024 * 1024,
        )
        .await?;
        ensure!(
            result["data"].is_object() && result["errors"].as_array().is_none_or(Vec::is_empty),
            "Linear request failed"
        );
        Ok(result["data"].clone())
    }
    fn jira(
        &self,
        http: &reqwest::Client,
        method: reqwest::Method,
        resource: &str,
    ) -> reqwest::RequestBuilder {
        http.request(
            method,
            format!(
                "https://{}/rest/api/3/{resource}",
                self.fields["site"].as_str().unwrap_or_default()
            ),
        )
        .basic_auth(
            self.fields["email"].as_str().unwrap_or_default(),
            Some(&self.token),
        )
    }
    async fn probe(&self, http: &reqwest::Client) -> Result<Value> {
        self.validate()?;
        let mut entry = descriptor(&self.tracker, self.account_id.as_deref());
        entry["connected"] = json!(true);
        let mut groups = vec![];
        if self.tracker == "linear" {
            let data=self.query(http,"query CadreViewer { viewer { displayName name email } organization { urlKey } teams(first:250) { nodes { key name } } }",json!({})).await?;
            let user = &data["viewer"];
            entry["account"] = json!(
                string(user, "displayName")
                    .or_else(|_| string(user, "name"))
                    .or_else(|_| string(user, "email"))?
            );
            entry["workspace"] = json!(string(&data["organization"], "urlKey")?);
            groups = data["teams"]["nodes"]
                .as_array()
                .context("No teams")?
                .clone();
        } else {
            let me = net::json(self.jira(http, reqwest::Method::GET, "myself"), 512 * 1024).await?;
            entry["account"] = json!(
                string(&me, "displayName")
                    .or_else(|_| string(&me, "emailAddress"))
                    .or_else(|_| string(&me, "accountId"))?
            );
            entry["workspace"] = self.fields["site"].clone();
            entry["fields"] = self.fields.clone();
            for _ in 0..25 {
                let page = net::json(
                    self.jira(http, reqwest::Method::GET, "project/search")
                        .query(&[
                            ("startAt", groups.len().to_string()),
                            ("maxResults", "100".into()),
                            ("orderBy", "name".into()),
                        ]),
                    4 * 1024 * 1024,
                )
                .await?;
                let data = page["values"].as_array().context("No projects")?;
                groups.extend(data.iter().take(100).cloned());
                if data.is_empty()
                    || page["isLast"] == true
                    || page["total"]
                        .as_u64()
                        .is_some_and(|n| groups.len() as u64 >= n)
                    || data.len() < 100 && page.get("isLast").is_none()
                {
                    break;
                }
            }
        }
        entry["scopes"] = Value::Array(
            groups
                .iter()
                .filter_map(|v| {
                    let key = string(v, "key").ok()?;
                    let name = string(v, "name").ok()?;
                    (valid_scope(key) && name.len() <= 512).then(|| json!({"key":key,"name":name}))
                })
                .collect(),
        );
        Ok(entry)
    }
}

impl Trackers {
    pub(crate) fn load(dir: &Path) -> Result<Self> {
        ensure!(
            cfg!(any(unix, windows)),
            "Issue tracker credential storage requires private files"
        );
        let file = dir.join("issue-trackers.json");
        let saved: Vault = match file.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vault::default(),
            Err(e) => return Err(e.into()),
            Ok(meta) => {
                ensure!(
                    meta.is_file() && meta.len() <= 4 * 1024 * 1024,
                    "Invalid issue tracker store"
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        meta.mode() & 0o077 == 0 && meta.uid() == dir.metadata()?.uid(),
                        "Unsafe issue tracker permissions"
                    );
                }
                serde_json::from_slice(&fs::read(&file)?)?
            }
        };
        for account in &saved.accounts {
            account.validate()?;
        }
        Ok(Self {
            file,
            vault: Mutex::new(saved),
            http: net::client()?,
        })
    }

    async fn list(&self) -> Value {
        let vault = self.vault.lock().await.clone();
        let mut response = json!({"trackers":[descriptor("linear",None),descriptor("jira",None)],"accounts":[],"bindings":{},"accountBindings":{}});
        for (project, binding) in vault.bindings {
            let group = if binding["accountId"].is_string() {
                "accountBindings"
            } else {
                "bindings"
            };
            response[group][project] = binding;
        }
        use futures_util::StreamExt;
        let mut probes =
            futures_util::stream::iter(vault.accounts.into_iter().map(|a| async move {
                let status = a.probe(&self.http).await.unwrap_or_else(|_| {
                    let mut result = descriptor(&a.tracker, a.account_id.as_deref());
                    result["connected"] = json!(true);
                    result["detail"] = json!(
                        "Could not verify this account. Check network access and credentials."
                    );
                    if a.fields.is_object() {
                        result["fields"] = a.fields.clone();
                    }
                    result
                });
                (a, status)
            }))
            .buffered(4);
        while let Some((account, item)) = probes.next().await {
            if account.account_id.is_some() {
                response["accounts"].as_array_mut().unwrap().push(item)
            } else {
                response["trackers"][usize::from(account.tracker == "jira")] = item;
            }
        }
        response
    }

    async fn save(&self, old: &mut Vault, next: Vault) -> Result<()> {
        let file = self.file.clone();
        let bytes = serde_json::to_vec(&next)?;
        ensure!(bytes.len() <= 4 * 1024 * 1024, "Tracker store full");
        use std::io::Write;
        let staged = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut temp = crate::settings::private_file(file.parent().unwrap(), "")?;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            Ok(temp)
        })
        .await??;
        staged.persist(&self.file)?;
        *old = next;
        Ok(())
    }

    async fn connect(&self, input: &Value) -> Result<Value, Value> {
        let tracker = input["tracker"].as_str().unwrap_or_default();
        if !matches!(tracker, "linear" | "jira") {
            return Err(error(tracker, "unknown-tracker", "Unknown issue tracker."));
        }
        let fail = || failure(tracker);
        let id = input["accountId"].as_str();
        let add = input["addAccount"] == true;
        if input.get("accountId").is_some() && id.is_none()
            || add && (id.is_some() || !input["token"].is_string())
        {
            return Err(fail());
        }
        let mut old = self.vault.lock().await;
        let mut next = old.clone();
        let index = next.accounts.iter().position(|a| a.matches(tracker, id));
        if id.is_some() && index.is_none() {
            return Err(fail());
        }
        if input.get("token") == Some(&Value::Null) {
            next.accounts.retain(|a| !a.matches(tracker, id));
            next.bindings.retain(|_, binding| {
                binding["tracker"] != tracker || binding["accountId"].as_str() != id
            });
            self.save(&mut old, next).await.map_err(|_| fail())?;
            return Ok(descriptor(tracker, id));
        }
        let fields = if tracker == "jira" {
            jira_fields(&input["fields"]).map_err(|_| fail())?
        } else {
            Value::Null
        };
        let account = Account {
            tracker: tracker.to_owned(),
            account_id: if add {
                Some(uuid::Uuid::new_v4().to_string())
            } else {
                id.map(str::to_owned)
            },
            token: input["token"].as_str().ok_or_else(fail)?.to_owned(),
            fields,
        };
        account.validate().map_err(|_| fail())?;
        if next.accounts.iter().any(|a| {
            a.tracker == tracker && a.token == account.token && a.account_id != account.account_id
        }) {
            return Err(error(
                tracker,
                "failed",
                "This credential is already connected as another account.",
            ));
        }
        let entry = account.probe(&self.http).await.map_err(|_| {
            error(
                tracker,
                "rejected",
                "Could not verify this credential with the tracker.",
            )
        })?;
        if let Some(index) = index.filter(|_| !add) {
            next.accounts[index] = account;
        } else {
            if next.accounts.len() >= 32 {
                return Err(fail());
            }
            next.accounts.push(account);
        }
        self.save(&mut old, next).await.map_err(|_| fail())?;
        Ok(entry)
    }

    async fn bind(&self, app: &App, input: &Value) -> Result<Value> {
        let project = string(input, "projectId")?;
        let binding = input.get("binding").context("Missing binding")?;
        let mut old = self.vault.lock().await;
        let mut next = old.clone();
        if binding.is_null() {
            if next
                .bindings
                .get(project)
                .is_some_and(|b| b["accountId"] == input["accountId"])
            {
                next.bindings.remove(project);
            }
        } else {
            let owner = app.clone();
            let projects =
                tokio::task::spawn_blocking(move || project_paths(&owner.store)).await??;
            ensure!(projects.iter().any(|p| p.0 == project), "Missing project");
            let account = next
                .accounts
                .iter()
                .find(|a| a.bound(binding))
                .context("Unknown account")?;
            let scope = string(binding, "scope")?;
            ensure!(
                valid_scope(scope) && binding.get("accountId").is_none_or(Value::is_string),
                "Invalid binding"
            );
            let mut clean = json!({"tracker":account.tracker,"scope":scope});
            if let Some(id) = &account.account_id {
                clean["accountId"] = json!(id);
            }
            if let Some(other) = binding.get("additionalScopes") {
                ensure!(
                    other
                        .as_array()
                        .is_some_and(|v| v.len() <= 250
                            && v.iter().all(|s| s.as_str().is_some_and(valid_scope))),
                    "Invalid scopes"
                );
                clean["additionalScopes"] = other.clone();
            }
            let verified = account.probe(&self.http).await?;
            ensure!(
                selected(&clean).all(|scope| verified["scopes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["key"] == scope)),
                "Unknown tracker scope"
            );
            next.bindings.insert(project.to_owned(), clean);
        }
        self.save(&mut old, next).await?;
        Ok(Value::Null)
    }
}

pub(super) async fn call(
    app: &App,
    access: auth::Permissions,
    tag: &str,
    input: &Value,
) -> Result<crate::rpc::ServiceReply, Value> {
    if tag == "issueTrackers.list" {
        let list = match &app.trackers {
            Some(trackers) => trackers.list().await,
            None => json!({"trackers":[],"accounts":[],"bindings":{},"accountBindings":{}}),
        };
        return Ok((list, None));
    }
    let Some(trackers) = app.trackers.as_ref().filter(|_| access.settings_write) else {
        return Err(
            json!({"_tag":"EnvironmentAuthorizationError","requiredScope":auth::SETTINGS_WRITE,"message":"Issue tracker settings are disabled."}),
        );
    };
    let result = if tag == "issueTrackers.connect" {
        trackers.connect(input).await?
    } else {
        trackers
            .bind(app, input)
            .await
            .map_err(|_| failure(input["binding"]["tracker"].as_str().unwrap_or("linear")))?
    };
    Ok((result, None))
}
