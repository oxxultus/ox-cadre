use anyhow::{Result, ensure};
use reqwest::{Client, RequestBuilder};
use serde_json::Value;
use std::time::Duration;

pub(crate) fn client() -> Result<Client> {
    https(None)
}

pub(crate) fn https(ca: Option<&std::path::Path>) -> Result<Client> {
    let mut builder = Client::builder();
    if let Some(file) = ca {
        let root = reqwest::Certificate::from_pem(&std::fs::read(file)?)?;
        builder = builder
            .tls_built_in_root_certs(false)
            .add_root_certificate(root);
    }
    Ok(builder
        .user_agent(concat!("Cadre/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?)
}

pub(crate) async fn json(request: RequestBuilder, cap: usize) -> Result<Value> {
    read(
        request.header("accept", "application/json").send().await?,
        cap,
    )
    .await
}
pub(crate) async fn read(mut response: reqwest::Response, cap: usize) -> Result<Value> {
    ensure!(response.status().is_success(), "Unexpected HTTP status");
    let mut data = Vec::new();
    while let Some(bytes) = response.chunk().await? {
        ensure!(data.len() + bytes.len() <= cap, "Response too large");
        data.extend_from_slice(&bytes);
    }
    Ok(serde_json::from_slice(&data)?)
}

pub(crate) fn version(spec: &str) -> bool {
    use std::sync::LazyLock;
    static VERSION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$").unwrap()
    });
    spec.len() <= 64 && VERSION.is_match(spec)
}
pub(crate) async fn release(input: &Value) -> Result<Value> {
    use anyhow::Context;
    use std::time::Instant;
    static CACHE: tokio::sync::Mutex<Vec<(String, Instant, Value)>> =
        tokio::sync::Mutex::const_new(Vec::new());
    let spec = input["spec"]
        .as_str()
        .filter(|s| s.len() <= 64)
        .context("Invalid release")?;
    let track = matches!(spec, "latest" | "nightly");
    ensure!(track || version(spec), "Invalid release version or track.");
    let mut cache = CACHE.lock().await;
    cache.retain(|(_, t, _)| t.elapsed() < Duration::from_secs(60));
    if let Some((_, _, value)) = cache.iter().find(|(s, _, _)| s == spec) {
        return Ok(value.clone());
    }
    let response = client()?
        .get(format!(
            "https://registry.npmjs.org/@oxxultus%2Fcadre/{spec}"
        ))
        .send()
        .await?;
    let mut value = Value::Null;
    if response.status() != reqwest::StatusCode::NOT_FOUND {
        let manifest = read(response, 1024 * 1024).await?;
        let version = manifest["version"]
            .as_str()
            .filter(|v| version(v) && (track || *v == spec))
            .context("Invalid npm manifest")?;
        value = serde_json::json!({"version":version});
        if let Some(migration) = manifest["t3code"]["databaseMigration"]
            .as_u64()
            .filter(|v| *v <= 9_007_199_254_740_991)
        {
            value["databaseMigration"] = migration.into();
        }
    }
    if cache.len() >= 32 {
        cache.remove(0);
    }
    cache.push((spec.to_owned(), Instant::now(), value.clone()));
    Ok(value)
}

pub(crate) fn origin(raw: &str) -> Result<String> {
    let url = url::Url::parse(raw)?;
    anyhow::ensure!(
        raw.len() <= 2048
            && url.has_host()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && (url.scheme() == "https"
                || url.scheme() == "http"
                    && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))),
        "Use an HTTPS or loopback origin"
    );
    Ok(url.origin().ascii_serialization())
}
