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

/// What to do about an index the engine could not find, by what the message names.
fn index_suggestion(message: &str) -> &'static str {
    if message.contains("slide index") || message.contains("the deck has") {
        "Use a slide index from 0 to slide_count - 1; describe_presentation gives slide_count."
    } else if message.contains("run index") || message.contains("paragraph") {
        "Call read_slide: it lists each shape's paragraphs and runs in the order para_idx and \
         run_idx count them."
    } else if message.contains("shape")
        || message.contains("chart")
        || message.contains("table")
        || message.contains("picture")
    {
        "Call read_slide to list the slide's shapes with their shape_idx and kind."
    } else {
        "Check the handle and the indices against read_slide and describe_presentation."
    }
}

/// Classify a `SlideError` into a `(category, suggestion)` pair.
fn classify(e: &SlideError) -> (&'static str, &'static str) {
    match e {
        SlideError::NotFound(message) => (category::NOT_FOUND, index_suggestion(message)),
        SlideError::Opc(OpcError::LimitExceeded(_)) => (
            category::CAPACITY_EXCEEDED,
            "The file expands beyond the server's limits; it may be malformed or hostile.",
        ),
        SlideError::Io(_) | SlideError::Opc(_) => (
            category::IO_ERROR,
            "Verify the file is a valid .pptx and readable.",
        ),
        SlideError::InvalidInput(message)
            if message.contains("index") || message.contains("no text frame") =>
        {
            (category::INVALID_INPUT, index_suggestion(message))
        }
        SlideError::InvalidInput(_) => (
            category::INVALID_INPUT,
            "Correct the value the message names and call the tool again.",
        ),
        SlideError::Unsupported(_) => (
            category::ENGINE_UNSUPPORTED,
            "The engine cannot do this for this deck; the message says why.",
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
            "Use a path inside an allowed directory, or ask the user to allow the directory: \
             set the SLIDES_MCP_ALLOWED_DIRS environment variable (directories separated like \
             PATH) or pass --allow-dir when starting the server.",
        ),
        PathError::Symlink(_) | PathError::NotAFile(_) => {
            (category::ACCESS_DENIED, "Name a regular file directly.")
        }
        PathError::NotFound(_) => (
            category::NOT_FOUND,
            "Check the path; a relative path is taken from the first allowed directory.",
        ),
        PathError::AlreadyExists(_) => (
            category::ALREADY_EXISTS,
            "Pass overwrite: true to replace the file, or choose another path. A file the deck \
             was opened from, or one this handle wrote, is replaced without it.",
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
