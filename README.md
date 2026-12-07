# Slides MCP Server

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![ADK-Rust Enterprise](https://img.shields.io/badge/ADK--Rust-Enterprise-purple.svg)](https://enterprise.adk-rust.com)
[![Registry Ready](https://img.shields.io/badge/ADK_Registry-Ready-green.svg)](https://www.zavora.ai)

A [Model Context Protocol](https://modelcontextprotocol.io/) (MCP) server that gives AI
assistants full control over PowerPoint decks. Built in Rust with
[zavora-slide](https://github.com/zavora-ai/zavora-slide) for native pptx read/write and
[rmcp](https://github.com/modelcontextprotocol/rust-sdk) for the MCP protocol layer.

**71 tools** covering the deck end to end — slides, text runs, shapes and connectors, tables,
images, charts, themes and layout patterns, speaker notes, hyperlinks and click actions, SVG
and PNG rendering, PDF export, markdown extraction, and design review including contrast
checking.

## Install

```bash
cargo install slides-mcp-server
```

The installed binary is `slides-mcp-server`.

> Requires [Rust](https://rustup.rs/) 1.94.1 or newer.

## Configuration

The server reads and writes files only inside the directories it is allowed to use.

| Setting | Effect |
|---|---|
| `--allow-dir <DIR>` | Allow `DIR`; repeat for more than one. |
| `SLIDES_MCP_ALLOWED_DIRS` | Directories to allow, separated like `PATH` (`:` on Unix, `;` on Windows). Combined with `--allow-dir`. |
| Neither set | The working directory is allowed — unless it is the file-system root, as it is for clients that launch servers from `/`. Then no directory is allowed and every file tool explains how to allow one. |
| `RUST_LOG` | Log level for the diagnostics written to stderr (default `warn`). |

A relative path in a tool call is taken from the first allowed directory. A path outside them
is refused with an error naming both `SLIDES_MCP_ALLOWED_DIRS` and `--allow-dir`; a program
that launches the server for you, and so has no command line to change, sets the variable in
the server's environment.

| Limit | Default |
|---|---|
| `.pptx` file read by `open_presentation` | 256 MiB |
| Decompressed size of an opened deck | 1 GiB in total, 256 MiB per part, 20,000 entries |
| Image read by `add_image` / `set_background` | 32 MiB |
| Each PNG passed to `diff_slide_render` | 32 MiB decoded |
| Open decks | 25 (least recently used closed first), each closed after 30 minutes idle |

Rust code embedding the server sets these through
`slides_mcp_server::config::ServerConfig` and `SlidesServer::with_config`.

## Client Configuration

### Claude Desktop

Add to `claude_desktop_config.json` (Claude Desktop starts servers from `/`, so name the
directory explicitly):

```json
{
  "mcpServers": {
    "slides": {
      "command": "/path/to/slides-mcp-server",
      "args": ["--allow-dir", "/Users/you/Documents/Decks"]
    }
  }
}
```

### Claude Code

```bash
claude mcp add slides -- slides-mcp-server --allow-dir "$PWD"
```

### Kiro / Cursor

Same shape, in `.kiro/settings/mcp.json` or `.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "slides": {
      "command": "/path/to/slides-mcp-server",
      "env": { "SLIDES_MCP_ALLOWED_DIRS": "/path/to/project" }
    }
  }
}
```

## Features

- **Create, open, edit and save** pptx files through natural language
- **Byte-identical round trip** — opening and saving a deck you did not change leaves the package as it was
- **Slide lifecycle** — add, duplicate, delete, reorder, re-layout, resize
- **Text at every level** — text boxes, paragraphs, runs, line breaks, bullets, autofit
- **Shapes** — presets, autoshapes, freeform geometry, connectors, fills, outlines, z-order
- **Tables** — cells, styling, row and column insertion and removal, merge and split, sizing
- **Images** — placement, cropping, rotation
- **Charts** — insertion and data updates
- **Themes and layout patterns** — apply a look, or an arrangement, across a deck
- **Palettes and type pairings** — list what is available before choosing
- **Design review** — `lint_design` for layout problems, `check_contrast` for legibility on a projector
- **Rendering** — SVG or PNG per slide, returned inline or written to a file, and `diff_slide_render` to compare two versions
- **Export** — PDF for the whole deck, markdown for the text
- **Speaker notes, footers, hyperlinks and click actions**
- **Document properties** — read and write core metadata
- **Registry manifest** — `mcp-server.toml` declares all 71 tools with their risk classes

## Tools Reference (71 tools)

Every tool declares a title, an input schema, the output schema below and annotations:
`readOnlyHint`, `destructiveHint` and `idempotentHint` as the Effect column states, and
`openWorldHint: false` — no tool reaches the network.

| Effect | Annotations |
|---|---|
| read-only | `readOnlyHint: true` |
| adds | `destructiveHint: false`, `idempotentHint: false` |
| changes, idempotent | `destructiveHint: false`, `idempotentHint: true` |
| replaces / writes a file / discards unsaved edits | `destructiveHint: true`, `idempotentHint: true` |
| removes / adds or replaces | `destructiveHint: true`, `idempotentHint: false` |

### Presentation lifecycle (9)

| Tool | Title | Effect |
|---|---|---|
| `create_presentation` | Create presentation | adds |
| `open_presentation` | Open presentation | adds |
| `save_presentation` | Save presentation | writes a file |
| `close_presentation` | Close presentation | discards unsaved edits |
| `save_pdf` | Export PDF | writes a file |
| `describe_presentation` | Describe presentation | read-only |
| `get_doc_properties` | Get document properties | read-only |
| `set_doc_properties` | Set document properties | replaces |
| `list_templates` | List deck templates | read-only |

### Slides (12)

| Tool | Title | Effect |
|---|---|---|
| `add_slide` | Add slide | adds |
| `duplicate_slide` | Duplicate slide | adds |
| `delete_slide` | Delete slide | removes |
| `move_slide` | Move slide | adds |
| `set_slide_layout` | Validate slide layout | read-only |
| `set_slide_size` | Set slide size | replaces |
| `set_background` | Set slide background | replaces |
| `set_title` | Set slide title | replaces |
| `set_notes` | Set speaker notes | replaces |
| `set_footer` | Set slide footer | replaces |
| `read_slide` | Read slide | read-only |
| `inspect_slide` | Inspect slide layout | read-only |

### Text (13)

| Tool | Title | Effect |
|---|---|---|
| `add_text_box` | Add text box | adds |
| `add_paragraph` | Add paragraph | adds |
| `delete_paragraph` | Delete paragraph | removes |
| `move_paragraph` | Move paragraph | adds |
| `add_run` | Add text run | adds |
| `edit_run` | Edit text run | replaces |
| `delete_run` | Delete text run | removes |
| `add_line_break` | Add line break | adds |
| `add_bullets` | Set body bullets | replaces |
| `format_text` | Format placeholder text | replaces |
| `set_run_format` | Format text run | replaces |
| `set_paragraph_format` | Format paragraph | replaces |
| `set_autofit` | Set text autofit | replaces |

### Shapes (11)

| Tool | Title | Effect |
|---|---|---|
| `add_shape` | Add shape | adds |
| `add_autoshape` | Add preset autoshape | adds |
| `add_freeform` | Add freeform shape | adds |
| `add_connector` | Add connector | adds |
| `delete_shape` | Delete shape | removes |
| `reorder_shape` | Reorder shape | adds |
| `set_shape_fill` | Set shape fill | replaces |
| `set_shape_line` | Set shape outline | replaces |
| `set_shape_geometry` | Set shape geometry | replaces |
| `set_hyperlink` | Set run hyperlink | replaces |
| `set_click_action` | Set shape click action | replaces |

### Tables (11)

| Tool | Title | Effect |
|---|---|---|
| `add_table` | Add table | adds |
| `set_table_cell` | Set table cell | replaces |
| `set_cell_text` | Set cell text | replaces |
| `set_cell_style` | Set cell style | replaces |
| `set_table_sizing` | Size table row or column | replaces |
| `table_add_row` | Add table row | adds |
| `table_remove_row` | Remove table row | removes |
| `table_add_column` | Add table column | adds |
| `table_remove_column` | Remove table column | removes |
| `merge_cells` | Merge table cells | replaces |
| `split_cell` | Split table cell | changes, idempotent |

### Images and charts (5)

| Tool | Title | Effect |
|---|---|---|
| `add_image` | Add image | adds |
| `set_image_crop` | Crop image | replaces |
| `set_image_rotation` | Rotate image | replaces |
| `add_chart` | Add chart | adds |
| `set_chart_data` | Set chart data | replaces |

### Rendering and export (4)

| Tool | Title | Effect |
|---|---|---|
| `render_slide` | Render slide | writes a file |
| `diff_slide_render` | Diff slide renders | read-only |
| `to_markdown` | Deck as Markdown | read-only |
| `extract_outline` | Extract deck outline | read-only |

### Design and review (6)

| Tool | Title | Effect |
|---|---|---|
| `apply_theme` | Apply theme | replaces |
| `apply_layout_pattern` | Apply layout pattern | adds or replaces |
| `list_palettes` | List palettes | read-only |
| `list_font_pairings` | List font pairings | read-only |
| `check_contrast` | Check contrast | read-only |
| `lint_design` | Lint slide design | read-only |

### Results

Every result carries the same envelope as `structuredContent`, described by each tool's
`outputSchema`, and serialized as JSON in the first text block:

```json
{ "status": "success", "message": "Opened presentation", "data": { "handle": "…", "slide_count": 3 } }
{ "status": "error", "category": "already_exists", "message": "…", "suggestion": "…" }
```

A failed call sets `isError: true`. Error categories: `not_found`, `invalid_input`,
`access_denied`, `already_exists`, `capacity_exceeded`, `io_error`, `engine_unsupported`.
`render_slide` without `output_path` adds the image as an `image` content block.

### Addressing

| Index | Meaning |
|---|---|
| `slide` | Zero-based position in the deck. |
| `shape_idx` | Zero-based position among the slide's shapes, pictures, tables, charts, connectors and groups, in drawing order. `read_slide` lists every shape with its `shape_idx`, kind, text, paragraphs, runs and position; every tool that adds a shape returns its `shape_idx`. Deleting or reordering a shape shifts the indices after it. |
| `para_idx`, `run_idx` | Zero-based paragraph of a shape and run of a paragraph, as `read_slide` lists them. |
| `table` (`set_table_cell` only) | The id `add_table` returns. Every other table tool takes the table's `shape_idx`. |

A new deck and an opened deck take the same edits; nothing needs a save and reopen first.
`set_chart_data` takes the chart's `shape_idx`. `set_footer` adds a footer placeholder to a
slide that has none. `add_text_box` makes each line of its text a paragraph; other text
tools write the text as given. `set_slide_layout` checks a layout name and does not change
the slide (`changed: false` in its result). A tool that cannot apply to the shape it names
says why, for example `set_image_rotation` on a table.

### Previews

`render_slide`, `save_pdf` and the `slides/{index}.png` resource draw the slide from the deck
itself, new or opened:

| Drawn | Not drawn |
|---|---|
| Text with its size, weight, colour, alignment, bullets, levels and line breaks | Per-run formatting inside a paragraph: a paragraph is drawn in its first run's formatting |
| Preset shapes, freeforms and connectors with solid and gradient fills and outlines; a pattern fill as its foreground colour | Groups, SmartArt and embedded objects |
| Pictures, with crop and rotation; solid and picture backgrounds | Linked pictures |
| Tables, with cell fills, merges, and a header row and banding in the default table style's colours whatever style the table names | Shadows, glow, 3-D and other effects |
| Bar, column, line, area, pie, doughnut and scatter charts from their cached values | Radar and bubble charts (drawn as a labelled box) |
| | Theme fonts (drawn in a sans-serif face); italic in the default face, which has no italic |
| | Clickable links in the PDF |

A rendering result lists the shapes it could not draw under `not_drawn`, as
`"shape 3: a group (its shapes are not drawn)"`. PowerPoint is the reference for the saved
file; the preview is for checking layout and content.

### Saving and overwriting

`save_presentation`, `save_pdf` and `render_slide` replace an existing file without
`overwrite` only when the same handle opened that file or wrote it earlier. Any other
existing file needs `overwrite: true`. Each result reports `replaced_existing`.

## Resources

| URI | Content |
|---|---|
| `slides://catalog/templates` | Deck templates for `create_presentation` (JSON) |
| `slides://catalog/palettes` | Color palettes (JSON) |
| `slides://catalog/font-pairings` | Heading and body font pairs (JSON) |
| `slides://deck/{handle}/outline.md` | An open deck's titles, bullets and notes (Markdown) |
| `slides://deck/{handle}/outline.json` | An open deck's structured outline (JSON) |
| `slides://deck/{handle}/slides/{index}.png` | A PNG preview of one slide |

The catalogs are listed by `resources/list`; the deck resources are templates in
`resources/templates/list`.

## Examples

### Build a deck

**Prompt:** "Make me a three-slide deck on Q3 revenue with a chart on the second slide"

The assistant calls `create_presentation`, then `add_slide` and `set_title` for each, then
`add_chart` and `set_chart_data`, then `save_presentation`.

### Edit an existing deck

**Prompt:** "Open board-deck.pptx and shorten the text on slide 4"

`open_presentation` returns a handle and a slide count. `read_slide` shows what is there, then
`edit_run` changes the text of one run, then `save_presentation` writes it back to the file it
was opened from.

Editing is addressed by index — `slide`, then `shape_idx`, then `para_idx` and `run_idx` — so a
change names the thing it applies to rather than matching on text.

### Check it will read on a projector

**Prompt:** "Will slide 5 be legible from the back of the room?"

`check_contrast` reports the ratio of each text run against what is behind it. `lint_design`
covers the rest: text overflowing its shape, elements off the slide, inconsistent type sizes.
`render_slide` without an `output_path` shows the slide itself.

## Security

| Concern | Behaviour |
|---|---|
| Paths | Resolved with symbolic links and `..` before the check; anything outside the allowed directories is refused with `access_denied`. |
| Symbolic links | Followed for reads only when the target is inside an allowed directory; never written through. |
| Overwrites | `save_presentation`, `save_pdf` and `render_slide` refuse an existing file unless `overwrite: true` or the handle opened or wrote that file, and write through a temporary file and a rename, so a failed save leaves the old file intact. |
| Extensions | Writes must end in `.pptx`, `.pdf`, `.png` or `.svg` as the tool produces. |
| Hostile decks | Size-checked before reading and opened within package limits, so ZIP bombs and oversized parts are refused; a slide listed twice is refused; external picture links are never read or fetched. |
| Images | Embedded only when the bytes are a PNG or JPEG image, whatever the extension. |
| Links | `set_hyperlink` and `set_click_action` accept only `http`, `https` and `mailto` URLs. |
| Network | None: the server opens no connections. |

Handles are random UUIDs held in process memory; the server is meant for one user over stdio.

## MCP compatibility

Built on [`rmcp` 3.12.1](https://github.com/modelcontextprotocol/rust-sdk/releases/tag/rmcp-v3.12.1).
The server implements MCP revision
[`2026-07-28`](https://modelcontextprotocol.io/specification/2026-07-28/changelog) — stateless
requests with per-request `_meta`, `server/discover`, `resultType`, cache hints — and keeps the
`initialize` handshake for clients on `2025-11-25` and earlier.

| Capability | Support |
|---|---|
| Tools | 71, with titles, annotations and output schemas; `tools/list` is sorted by name and cacheable for an hour |
| Structured results | `structuredContent` on every result, `isError` on failures |
| Resources | Three catalogs and three deck templates |
| Tasks extension | `render_slide`, `save_pdf` and `diff_slide_render` run as tasks when the client declares `io.modelcontextprotocol/tasks`; tasks can be polled and cancelled |
| Server identity | Name, version, title, description and website in `serverInfo`, and instructions |
| Transport | stdio |
| Logging | stderr, through `RUST_LOG`; the deprecated MCP logging feature is not used |

## Build from source

```bash
git clone https://github.com/zavora-ai/mcp_slides
cd mcp_slides
cargo build --release
cargo test
```

## License

Apache-2.0 — see [LICENSE](LICENSE) for details.

---

Part of the [ADK-Rust Enterprise](https://enterprise.adk-rust.com) MCP server ecosystem.

Built with ❤️ by [Zavora AI](https://zavora.ai)
