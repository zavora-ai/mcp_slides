# Changelog

## [0.2.0] - Unreleased

### Security

- File access is confined to allowed directories: `--allow-dir` and
  `SLIDES_MCP_ALLOWED_DIRS`, or else the working directory unless it is the
  file-system root. Paths are resolved through symbolic links and `..` before
  the check, and writes never go through a symbolic link.
- `save_presentation`, `save_pdf` and `render_slide` refuse to replace an
  existing file unless `overwrite: true`, write through a temporary file and a
  rename, and require the extension they produce.
- Decks are size-checked (256 MiB) and opened within package limits (1 GiB
  decompressed), images are capped at 32 MiB and must be PNG or JPEG by content,
  and `diff_slide_render` inputs are capped at 32 MiB decoded.
- `set_hyperlink` and `set_click_action` accept only `http`, `https` and
  `mailto` URLs.
- Upgraded to `zavora-slide` 0.2.0 (`zip` 9, ZIP-bomb limits, hostile-deck
  fixes).

### Added

- MCP revision 2026-07-28 through `rmcp` 3.12.1: `server/discover`, stateless
  requests, `resultType`, cache hints, server identity in result `_meta`.
- Every tool declares a title, `readOnlyHint`, `destructiveHint`,
  `idempotentHint`, `openWorldHint` and an output schema; every result carries
  `structuredContent`.
- Resources: `slides://catalog/{templates,palettes,font-pairings}` and the
  templates `slides://deck/{handle}/outline.md`, `outline.json` and
  `slides/{index}.png`.
- `render_slide` returns the image inline as `image` content when
  `output_path` is omitted.
- Server metadata (title, description, website) and instructions describing
  handles, addressing and file scope.
- `--allow-dir`, `--help` and `--version`; diagnostics on stderr through
  `RUST_LOG`.
- `SlidesServer::with_config` and `config::ServerConfig` for embedders.

### Fixed

- Failed tool calls now set `isError: true`; they were reported as successful
  results whose text said `"status": "error"`.
- `serverInfo` named `rmcp` and its version instead of this server.
- `set_hyperlink` wrote a link to a relationship that did not exist, so
  PowerPoint offered to repair the saved deck; `set_click_action` ignored the
  URL for `"url"` and pointed `"jump"` at a missing relationship.
- `add_chart` named every chart after the slide count, so a second chart, or a
  chart added to a deck that already had one at that number, replaced another
  chart's data.
- `add_run` dropped formatting errors silently.
- A stateless client closing stdin no longer makes the process exit with an
  error.

### Changed

- **Breaking:** files outside the allowed directories, existing output files
  without `overwrite: true`, and non-`http(s)`/`mailto` links are refused.
- **Breaking:** `render_slide`'s `output_path` is optional; `set_click_action`
  with `"jump"` takes a zero-based slide index, like every other `slide`
  parameter.
- **Breaking (Rust API):** depends on `zavora-slide` 0.2; `SlidesServer`
  implements `ServerHandler` directly instead of through `adk-mcp-sdk`'s macro,
  which is no longer a dependency.
- Tasks run for `render_slide`, `save_pdf` and `diff_slide_render`, the tools
  whose cost grows with the deck, instead of the run-editing tools.
- `tools/list` is cacheable for an hour.

## [0.1.1] - 2026-08-25

### Security

- Upgraded the bundled `zavora-slide` engine family to 0.1.1, closing the
  known `quick-xml` denial-of-service advisories while preserving DrawingML
  entity references.

## [0.1.0] - 2026-08-14

### Added
- Initial public release with 71 tools covering deck lifecycle, surgical text
  and shape editing, tables, images, charts, design QA, rendering, PDF export,
  Markdown extraction, Tasks, and stateless MCP 2026 request handling.

### Changed
- Consolidated on the complete `zavora-slide` 0.1.0 engine family while
  preserving lower-level rendering and PresentationML APIs for Rust consumers.
- Requires Rust 1.94.1, rmcp 3.1.2, and adk-mcp-sdk 0.2.
