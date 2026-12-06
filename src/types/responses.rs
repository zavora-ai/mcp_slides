//! Structured tool results shared by all tools.
//!
//! Success: `{ "status": "success", "message": ..., "data": { ... } }`
//! Error:   `{ "status": "error", "category": ..., "message": ..., "suggestion": ... }`
//!
//! Each result carries the envelope twice: as `structuredContent`, which every
//! tool's `outputSchema` describes, and serialized in a text block for clients
//! that read only `content`. An error result also sets `isError`.

use std::sync::{Arc, OnceLock};

use rmcp::model::{CallToolResult, JsonObject};
use rmcp::schemars;
use serde::Serialize;
use serde_json::{json, Value};

/// Whether a tool call succeeded.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Success,
    Error,
}

/// The shape of every tool's structured result.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Envelope {
    /// `success` or `error`.
    pub status: Status,
    /// What happened, in a sentence.
    pub message: String,
    /// The tool's result on success: handles, indices, extracted content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<JsonObject>,
    /// On error, its class: not_found, io_error, invalid_input, access_denied,
    /// already_exists, capacity_exceeded or engine_unsupported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// On error, what to do about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// The output schema every tool declares.
pub fn envelope_schema() -> Arc<JsonObject> {
    static SCHEMA: OnceLock<Arc<JsonObject>> = OnceLock::new();
    SCHEMA
        .get_or_init(rmcp::handler::server::tool::schema_for_output::<Envelope>)
        .clone()
}

/// Build a success result.
pub fn success(message: impl Into<String>, data: Value) -> CallToolResult {
    CallToolResult::structured(json!({
        "status": "success",
        "message": message.into(),
        "data": data,
    }))
}

/// Build an error result (`isError: true`).
pub fn error(
    category: &str,
    message: impl Into<String>,
    suggestion: impl Into<String>,
) -> CallToolResult {
    CallToolResult::structured_error(json!({
        "status": "error",
        "category": category,
        "message": message.into(),
        "suggestion": suggestion.into(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(result: &CallToolResult) -> &Value {
        result.structured_content.as_ref().unwrap()
    }

    #[test]
    fn shapes() {
        let ok = success("ok", json!({"n": 1}));
        assert_eq!(ok.is_error, Some(false));
        let s = envelope(&ok);
        assert_eq!(s["status"], "success");
        assert_eq!(s["data"]["n"], 1);
        let text = ok.content[0].as_text().unwrap().text.clone();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), *s);

        let failed = error("not_found", "missing", "create first");
        assert_eq!(failed.is_error, Some(true));
        let e = envelope(&failed);
        assert_eq!(e["status"], "error");
        assert_eq!(e["category"], "not_found");
        assert_eq!(e["suggestion"], "create first");
    }

    #[test]
    fn the_schema_requires_status_and_message() {
        let schema = envelope_schema();
        let required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(required, ["status", "message"]);
        assert_eq!(schema["type"], "object");
    }
}
