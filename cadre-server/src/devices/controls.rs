use super::{Devices, operation};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};

const SIZES: [(&str, &str, &str); 4] = [
    ("small", "small", "0.85"),
    ("default", "large", "1.0"),
    ("large", "extra-extra-large", "1.15"),
    ("extra-large", "accessibility-large", "1.3"),
];

struct Target<'a> {
    id: &'a str,
    ios: bool,
    tool: &'a Path,
}
impl Target<'_> {
    async fn run(&self, args: &[&str]) -> Result<String> {
        let mut cmd = Command::new(self.tool);
        if self.ios {
            cmd.args(["simctl", args[0], self.id]).args(&args[1..]);
        } else {
            cmd.args(["-s", self.id]).args(args);
        }
        let result = timeout(
            Duration::from_secs(8),
            cmd.stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        ensure!(result.status.success(), "Device tool failed");
        Ok(String::from_utf8_lossy(&result.stdout).trim().to_owned())
    }

    async fn setting(&self, ios: &str, android: &[&str]) -> Option<String> {
        let text = if self.ios {
            self.run(&["ui", ios]).await
        } else {
            self.run(android).await
        };
        text.ok().map(|s| s.to_ascii_lowercase())
    }

    async fn detail(&self) -> Value {
        let (mode, size) = tokio::join!(
            self.setting("appearance", &["shell", "cmd", "uimode", "night"]),
            self.setting(
                "content_size",
                &["shell", "settings", "get", "system", "font_scale"]
            )
        );
        let mut settings = json!({});
        match mode.as_deref().and_then(|s| s.split_whitespace().last()) {
            Some("yes" | "dark") => settings["appearance"] = json!("dark"),
            Some("no" | "light") => settings["appearance"] = json!("light"),
            _ => (),
        }
        for (label, ios, android) in SIZES {
            if size.as_deref() == Some(if self.ios { ios } else { android }) {
                settings["textSize"] = json!(label)
            }
        }
        settings
    }

    async fn action(&self, input: &Value) -> Result<bool> {
        let op = input["type"].as_str().context("Missing operation")?;
        let value = input["value"].as_str().unwrap_or_default();
        match op {
            "setAppearance" => {
                ensure!(matches!(value, "dark" | "light"), "Invalid mode");
                if self.ios {
                    self.run(&["ui", "appearance", value]).await?
                } else {
                    self.run(&[
                        "shell",
                        "cmd",
                        "uimode",
                        "night",
                        if value == "dark" { "yes" } else { "no" },
                    ])
                    .await?
                }
            }
            "setTextSize" => {
                let (_, ios, android) = SIZES
                    .into_iter()
                    .find(|v| v.0 == value)
                    .context("Invalid size")?;
                if self.ios {
                    self.run(&["ui", "content_size", ios]).await?
                } else {
                    self.run(&["shell", "settings", "put", "system", "font_scale", android])
                        .await?
                }
            }
            "setToggle" if self.ios && input["setting"] == "increaseContrast" => {
                let on = input["value"].as_bool().context("Invalid toggle")?;
                self.run(&["ui", "increase_contrast", if on { "on" } else { "off" }])
                    .await?
            }
            "setLocation" => {
                let lat = input["latitude"]
                    .as_f64()
                    .filter(|l| l.abs() <= 90.)
                    .context("Invalid latitude")?;
                let lon = input["longitude"]
                    .as_f64()
                    .filter(|l| l.abs() <= 180.)
                    .context("Invalid longitude")?;
                if self.ios {
                    self.run(&["location", "set", &format!("{lat},{lon}")])
                        .await?
                } else {
                    self.run(&["emu", "geo", "fix", &lon.to_string(), &lat.to_string()])
                        .await?
                }
            }
            "clearLocation" if self.ios => self.run(&["location", "clear"]).await?,
            "openUrl" => {
                let url = url::Url::parse(input["url"].as_str().context("Missing URL")?)?;
                ensure!(
                    matches!(url.scheme(), "https" | "http")
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.as_str().len() <= 4096,
                    "Invalid URL"
                );
                if self.ios {
                    self.run(&["openurl", url.as_str()]).await?
                } else {
                    // adb joins arguments into a command for the remote Android shell.
                    let arg = format!("'{}'", url.as_str().replace('\'', "'\"'\"'"));
                    self.run(&[
                        "shell",
                        "am",
                        "start",
                        "-a",
                        "android.intent.action.VIEW",
                        "-d",
                        &arg,
                    ])
                    .await?
                }
            }
            "launchApp" | "terminateApp" => {
                let app = input["appId"].as_str().context("Missing application ID")?;
                ensure!(
                    app.len() <= 256
                        && app.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && app
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
                    "Invalid application ID"
                );
                if self.ios {
                    self.run(&[
                        if op == "launchApp" {
                            "launch"
                        } else {
                            "terminate"
                        },
                        app,
                    ])
                    .await?
                } else if op == "launchApp" {
                    self.run(&[
                        "shell",
                        "monkey",
                        "-p",
                        app,
                        "-c",
                        "android.intent.category.LAUNCHER",
                        "1",
                    ])
                    .await?
                } else {
                    self.run(&["shell", "am", "force-stop", app]).await?
                }
            }
            _ => return Ok(false),
        };
        Ok(true)
    }
}

impl Devices {
    pub(super) async fn controls(
        &self,
        tag: &str,
        input: &Value,
        device: &Value,
    ) -> Result<Value, Value> {
        let ios = device["platform"] == "ios";
        let id = device["id"].as_str().unwrap();
        let unavailable = |reason: &str| json!({"_tag":"DeviceActionUnavailableError","operation":input["type"].as_str().unwrap_or("detail"),"platform":device["platform"],"reason":reason});
        if device["booted"] != true
            || device["physical"] == true
            || id.starts_with('-')
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return Err(unavailable("unsupported"));
        }
        let tool = if ios {
            self.xcrun.as_deref()
        } else {
            self.adb.as_deref()
        };
        if tag == "device.screenshot" && tool.is_none() {
            return Err(unavailable("unsupported"));
        }
        let mut settings = json!({});
        if let Some(tool) = tool {
            if tag == "device.screenshot" {
                use base64::Engine;
                let mut command = Command::new(tool);
                if ios {
                    command.args(["simctl", "io", id, "screenshot", "--type=png", "-"]);
                } else {
                    command.args(["-s", id, "exec-out", "screencap", "-p"]);
                }
                let result = timeout(
                    Duration::from_secs(10),
                    command
                        .kill_on_drop(true)
                        .stdin(Stdio::null())
                        .stderr(Stdio::null())
                        .output(),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .filter(|v| {
                    v.status.success()
                        && v.stdout.len() <= 10 * 1024 * 1024
                        && v.stdout.starts_with(b"\x89PNG\r\n\x1a\n")
                })
                .ok_or_else(|| unavailable("screenshot_failed"))?;
                return Ok(
                    json!({"deviceId":id,"_cadrePng":base64::engine::general_purpose::STANDARD.encode(result.stdout)}),
                );
            }
            let target = Target { id, ios, tool };
            if tag == "device.action"
                && !target
                    .action(input)
                    .await
                    .map_err(|_| operation("action", "command_failed"))?
            {
                return Err(unavailable("unsupported"));
            }
            settings = target.detail().await;
        } else if tag == "device.action" {
            return Err(unavailable("helper_missing"));
        }
        Ok(
            json!({"hostId":"local","deviceId":id,"settings":settings,"foregroundApp":null,"readAt":Utc::now()}),
        )
    }
}
