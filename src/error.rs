//! Maps engine, path and server errors to the response error taxonomy.

use rmcp::model::CallToolResult;
use zavora_slide::{OpcError, SlideError};

use crate::paths::PathError;
use crate::types::responses::error;

/// Error categories surfaced to the agent.
pub mod category {
    pub const NOT_FOUND: &str = "not_found";
    pub const IO_ERROR: &str = "io_error";
    pub const INVALID_INPUT: &str = "invalid_input";
    pub const ENGINE_UNSUPPORTED: &str = "engine_unsupported";
    pub const CAPACITY_EXCEEDED: &str = "capacity_exceeded";
    pub const ACCESS_DENIED: &str = "access_denied";
    pub const ALREADY_EXISTS: &str = "already_exists";
}

/// Classify a `SlideError` into a `(category, suggestion)` pair.
fn classify(e: &SlideError) -> (&'static str, &'static str) {
    match e {
        SlideError::NotFound(_) => (category::NOT_FOUND, "Check the handle or slide index."),
        SlideError::Opc(OpcError::LimitExceeded(_)) => (
            category::CAPACITY_EXCEEDED,
            "The file expands beyond the server's limits; it may be malformed or hostile.",
        ),
        SlideError::Io(_) | SlideError::Opc(_) => (
            category::IO_ERROR,
            "Verify the file is a valid .pptx and readable.",
        ),
        SlideError::InvalidInput(_) => (category::INVALID_INPUT, "Check the tool parameters."),
        SlideError::Unsupported(_) => (
            category::ENGINE_UNSUPPORTED,
            "This capability is not yet available.",
        ),
        SlideError::Oxml(_) => (
            category::IO_ERROR,
            "The presentation XML could not be processed.",
        ),
    }
}

/// Render a `SlideError` as a structured error result.
pub fn engine_error(e: SlideError) -> CallToolResult {
    let (cat, suggestion) = classify(&e);
    error(cat, e.to_string(), suggestion)
}

/// Render a refused or failed path as a structured error result.
pub fn path_error(e: PathError) -> CallToolResult {
    let (cat, suggestion) = match &e {
        PathError::NoAllowedDirectory | PathError::OutsideAllowed { .. } => (
            category::ACCESS_DENIED,
            "Use a path inside an allowed directory, or ask the user to allow the directory \
             (SLIDES_MCP_ALLOWED_DIRS or --allow-dir).",
        ),
        PathError::Symlink(_) | PathError::NotAFile(_) => {
            (category::ACCESS_DENIED, "Name a regular file directly.")
        }
        PathError::NotFound(_) => (category::NOT_FOUND, "Check the path."),
        PathError::AlreadyExists(_) => (
            category::ALREADY_EXISTS,
            "Pass overwrite: true to replace the file, or choose another path.",
        ),
        PathError::WrongExtension { .. } => (
            category::INVALID_INPUT,
            "Use the extension the tool writes.",
        ),
        PathError::TooLarge { .. } => (
            category::CAPACITY_EXCEEDED,
            "The file is larger than the server accepts.",
        ),
        PathError::Io { .. } => (category::IO_ERROR, "Check the path and its permissions."),
    };
    error(cat, e.to_string(), suggestion)
}

/// Convenience: a `not_found` error for an unknown presentation handle.
pub fn unknown_handle(handle: &str) -> CallToolResult {
    error(
        category::NOT_FOUND,
        format!("No presentation for handle '{handle}'"),
        "Handles expire after 30 minutes idle or when 25 newer decks are open; \
         call create_presentation or open_presentation again.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn category_of(result: &CallToolResult) -> Value {
        assert_eq!(result.is_error, Some(true));
        result.structured_content.as_ref().unwrap()["category"].clone()
    }

    #[test]
    fn maps_variants() {
        assert_eq!(
            category_of(&engine_error(SlideError::NotFound("slide 3".into()))),
            category::NOT_FOUND
        );
        assert_eq!(
            category_of(&engine_error(SlideError::Unsupported("render".into()))),
            category::ENGINE_UNSUPPORTED
        );
        assert_eq!(category_of(&unknown_handle("abc")), category::NOT_FOUND);
        assert_eq!(
            category_of(&path_error(PathError::AlreadyExists("deck.pptx".into()))),
            category::ALREADY_EXISTS
        );
        assert_eq!(
            category_of(&path_error(PathError::NoAllowedDirectory)),
            category::ACCESS_DENIED
        );
    }

    #[test]
    fn package_limits_are_capacity_errors() {
        let bytes = {
            let mut deck = zavora_slide::Presentation::new();
            deck.add_slide(zavora_slide::Layout::Blank);
            deck.save_to_buffer().unwrap()
        };
        let tight = zavora_slide::PackageLimits {
            max_total_size: 64,
            ..zavora_slide::PackageLimits::default()
        };
        let err = zavora_slide::Presentation::open_from_bytes_with_limits(&bytes, &tight)
            .err()
            .unwrap();
        assert_eq!(category_of(&engine_error(err)), category::CAPACITY_EXCEEDED);
    }
}
