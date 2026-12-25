use super::*;

fn fields(input: &Value, create: bool) -> Result<Value> {
    let mut fields = json!({});
    if create || input.get("title").is_some() {
        let title = required(input, "title")?;
        ensure!(title.encode_utf16().count() <= 1024, "Title too long");
        fields["title"] = json!(title);
    }
    if create || input.get("body").is_some() {
        let body = input["body"].as_str().context("Missing body")?;
        ensure!(body.encode_utf16().count() <= 65536, "Body too long");
        fields["body"] = json!(body);
    }
    for (field, limit) in [("labels", 50), ("assignees", 25)] {
        if let Some(items) = input.get(field) {
            ensure!(
                items.as_array().is_some_and(|rows| rows.len() <= limit
                    && rows.iter().all(|v| v
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256))),
                "Invalid list"
            );
            fields[field] = items.clone();
        }
    }
    ensure!(fields != json!({}), "Empty update");
    Ok(fields)
}

pub(super) async fn submit(
    repo: &Repo<'_>,
    name: &str,
    path: &str,
    tag: &str,
    input: &Value,
) -> Result<Value> {
    let (method, endpoint, body) = match tag {
        "issues.create" => ("POST", path.to_owned(), fields(input, true)?),
        "issues.update" => ("PATCH", path.to_owned(), fields(input, false)?),
        "issues.comment" => {
            ensure!(
                input.get("audience").is_none_or(|v| v == "public"),
                "GitHub comments are public to the repository"
            );
            let body = input["body"].as_str().context("Missing comment")?;
            ensure!(
                !body.trim().is_empty() && body.encode_utf16().count() <= 65536,
                "Invalid comment"
            );
            ("POST", format!("{path}/comments"), json!({"body":body}))
        }
        "issues.setState" => (
            "PATCH",
            path.to_owned(),
            match required(input, "state")? {
                "Open" => json!({"state":"open","state_reason":"reopened"}),
                "Completed" => json!({"state":"closed","state_reason":"completed"}),
                "Not planned" => json!({"state":"closed","state_reason":"not_planned"}),
                _ => bail!("Unknown issue state"),
            },
        ),
        _ => bail!("Unknown issue operation"),
    };
    let bytes = post(repo, &endpoint, method, &body).await?;
    if tag == "issues.create" {
        let row = summary(&serde_json::from_slice(&bytes)?, name)?;
        Ok(json!({"key":row["key"],"displayKey":row["displayKey"],"url":row["url"]}))
    } else {
        Ok(Value::Null)
    }
}
