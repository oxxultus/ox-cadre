use serde_json::{Value, json};
pub fn schema() -> Value {
    json!({"type":"object","properties":{"title":{"type":"string"},"needsRefinement":{"type":"boolean"}},"required":["title","needsRefinement"],"additionalProperties":false})
}
pub fn build(
    name: &str,
    previous: Option<&str>,
    message: &str,
    attachments: &str,
    instructions: &str,
) -> String {
    let skip = if name.trim().is_empty() {
        String::from("- Avoid project names already visible in the UI,")
    } else {
        format!(
            "- Never include the project name ({}); the UI already shows it next to the title. Avoid",
            json!(name.trim())
        )
    };
    let initial = previous.is_none();
    let style = if instructions.is_empty() {
        include_str!("style.txt").trim_end()
    } else {
        "- Follow the user's title instructions at the end of this prompt. Where they conflict with these rules, including on length and format, they win."
    };
    let mut prompt = if initial {
        format!(include_str!("initial.txt"), style = style, skip = skip)
    } else {
        format!(
            include_str!("regenerate.txt"),
            style = style,
            skip = skip,
            previous = json!(previous)
        )
    };
    prompt.push_str(if initial {
        "\nUser message:\n"
    } else {
        "\nThread contents:\n"
    });
    prompt.push_str(message);
    if !instructions.is_empty() {
        prompt.push_str("\n\nTitle instructions from the user:\n");
        prompt.extend(instructions.chars().take(20000))
    }
    if !attachments.is_empty() {
        prompt.push_str("\n\nAttachment metadata:\n");
        prompt.push_str(attachments)
    }
    prompt
}
