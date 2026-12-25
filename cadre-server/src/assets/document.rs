use super::*;
use regex::Regex;
use std::sync::LazyLock;

pub(crate) fn app_policy(input: &Value) -> (String, Value) {
    static DOMAIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i-u)^(?:https?|wss?)://(?:\*\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)*(?::[0-9]{1,5})?$",
        )
        .unwrap()
    });
    let mut csp = json!({});
    let mut remaining = 4096;
    let mut domains = |key: &str, default: &str| {
        let mut list = Vec::new();
        for value in input[key].as_array().into_iter().flatten().take(32) {
            if let Some(host) = value
                .as_str()
                .filter(|v| v.len() <= 256 && DOMAIN.is_match(v))
            {
                let cost = (host.len() + 1) * if key == "resourceDomains" { 5 } else { 1 };
                if cost <= remaining {
                    remaining -= cost;
                    list.push(host);
                }
            }
        }
        if !list.is_empty() {
            csp[key] = json!(list);
            list.join(" ")
        } else {
            default.to_owned()
        }
    };
    let resources = domains("resourceDomains", "");
    let connect = domains("connectDomains", "'none'");
    let frames = domains("frameDomains", "");
    let base = domains("baseUriDomains", "'none'");
    let policy = format!(
        "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' {resources}; style-src 'unsafe-inline' {resources}; img-src data: blob: {resources}; font-src data: {resources}; media-src data: blob: {resources}; connect-src {connect}; frame-src blob: {frames}; object-src 'none'; base-uri {base}; form-action 'none'"
    );
    (policy, csp)
}

pub(super) fn grant(app: &App, owner: Uuid, resource: &Value, id: &str) -> Result<Value> {
    ensure!(
        resource["disposition"] == "inline"
            && resource["mcpAppDocumentId"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .is_some(),
        "Expected an MCP frame"
    );
    let db = app.store.connection()?;
    db.query_row("SELECT 1 FROM cadre_mcp_apps a JOIN orchestration_v2_projection_threads t USING(thread_id)
        JOIN orchestration_v2_projection_turn_items i ON i.turn_item_id=a.item_id AND i.thread_id=a.thread_id
        WHERE t.deleted_at IS NULL AND a.attachment_id=?1 AND json_extract(i.payload_json,'$.output.t3McpApp.attachmentId')=?1",[id],|_|Ok(()))?;
    app.assets.issue(
        owner,
        Grant::Document {
            id: id.to_owned(),
            proof: auth::random_token(),
        },
    )
}

pub(super) fn read(app: &App, id: &str, proof: &str) -> Result<Response> {
    let (policy,bytes):(String,Vec<u8>)=app.store.connection()?.query_row(
        "SELECT policy,document FROM cadre_mcp_apps a JOIN orchestration_v2_projection_threads t USING(thread_id)
         JOIN orchestration_v2_projection_turn_items i ON i.turn_item_id=a.item_id AND i.thread_id=a.thread_id
         WHERE t.deleted_at IS NULL AND a.attachment_id=?1 AND length(document)<=5242880",[id],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let bootstrap = include_str!("document.js").replace("__PROOF__", proof);
    let mut html = format!("<!doctype html><script>{bootstrap}</script>").into_bytes();
    html.extend(bytes);
    Ok((
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, policy.as_str()),
        ],
        html,
    )
        .into_response())
}
