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
- A deck with a JPEG picture opened in PowerPoint only through a repair
  prompt: the picture part had no content type. Every picture and background
  image now has one for its own extension.
- `add_paragraph`, `add_autoshape`, `add_connector`, `add_freeform`,
  `set_footer` and the 31 other editing tools refused a deck that was created
  rather than opened ("requires an opened slide"); every tool now works on a
  new deck without a save and reopen.
- On an opened deck, `read_slide`, `extract_outline`, `to_markdown` and
  `inspect_slide` merged a slide's text into one shape and lost its title, so a
  `shape_idx` could not be found. They now list each shape with the
  `shape_idx` every editing tool uses; `read_slide` adds each shape's kind,
  name, paragraphs, runs, position, table size and alt text.
- `render_slide` and `save_pdf` drew every chart as a grey box, and on an
  opened deck dropped pictures and collapsed the text. Both now draw the deck
  as it stands, charts from their own values, and list under `not_drawn`
  anything they leave out.
- `set_footer` could not succeed: it now adds a footer placeholder to a slide
  that has none.
- `get_doc_properties` on a new deck returned the defaults after
  `set_doc_properties`.
- `set_chart_data`'s `shape_idx` counted charts only; it is now the chart's
  `shape_idx`, as its description says.
- `set_image_rotation` on a table wrote XML outside the schema; it now refuses
  a shape that is not a picture.
- `apply_theme`, `set_slide_size` and the first speaker notes on an opened
  deck rebuilt it from its text, losing pictures, tables and charts; they now
  change only what they name.
- `add_image`, `set_background` and `add_table` on an opened slide replaced
  or lost the slide's other content.
- A deck with notes had no notes master in `presentation.xml`, which hung
  macOS Quick Look.
- A slide id with no relationship opened as an extra empty slide.
- A new autoshape or connector had no shape style, so PowerPoint drew it
  without a fill or line.
- Index errors suggest the tool that lists the indices (`describe_presentation`
  for slides, `read_slide` for shapes, paragraphs and runs) instead of
  "Check the tool parameters."
- Colours, gradient stops, dash and pattern names, underline styles, bullet
  kinds, language tags, alignment, size and baseline are checked before they
  reach the file, so a bad value is refused instead of saved.
- `create_presentation`'s description lists the four `business:*` templates
  instead of saying templates arrive later.

### Changed

- **Breaking:** files outside the allowed directories, existing output files
  the handle did not open or write without `overwrite: true`, and
  non-`http(s)`/`mailto` links are refused. A handle replaces its own source
  file or a file it wrote without `overwrite`, and save, render and PDF results
  report `replaced_existing`.
- **Breaking:** `render_slide`'s `output_path` is optional; `set_click_action`
  with `"jump"` takes a zero-based slide index, like every other `slide`
  parameter.
- **Breaking (Rust API):** depends on `zavora-slide` 0.2; `SlidesServer`
  implements `ServerHandler` directly instead of through `adk-mcp-sdk`'s macro,
  which is no longer a dependency.
- Tasks run for `render_slide`, `save_pdf` and `diff_slide_render`, the tools
  whose cost grows with the deck, instead of the run-editing tools.
- `tools/list` is cacheable for an hour.
- Tools that add a shape (`add_text_box`, `add_shape`, `add_image`,
  `add_table`, `add_autoshape`, `add_connector`, `add_freeform`, `add_chart`)
  return its `shape_idx`; `inspect_slide` elements carry `shape_idx`.
- `add_text_box` makes each line of its text a paragraph.
- `set_slide_layout` reports `changed: false`: it checks a layout name and
  leaves the slide as it is.
- An `access_denied` message, and not only its suggestion, names
  `SLIDES_MCP_ALLOWED_DIRS` and `--allow-dir`; the suggestion says the variable
  takes directories separated like `PATH`.
- `add_table` accepts 1–1,000 rows and 1–100 columns.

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
