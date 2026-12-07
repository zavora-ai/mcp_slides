//! MCP server with tool routing for presentation authoring.

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams,
    ContentBlock, CreateTaskResult, GetTaskParams, GetTaskResult, Implementation,
    ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ServerCapabilities, ServerConfig, Tool,
    UpdateTaskParams,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::task_manager::{TaskExit, TaskManager, TaskOptions};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router, ErrorData, ServerHandler};
use serde_json::{json, Value};
use zavora_slide::{
    AutoFit, Bullet, BulletKind, Emu, Fill, ImageSrc, Layout, Presentation, RenderFormat,
    ShapePreset, SlideSize, SpacingValue, ThemeSpec,
};
use zavora_slide_oxml::SchemeColor;

use crate::config::ServerConfig as SlidesConfig;
use crate::error::{category, engine_error, path_error, unknown_handle};
use crate::paths::{read_bounded, write_atomic, PathError, PathPolicy};
use crate::store::{new_store, Shared};
use crate::types::inputs::{
    AddAutoshapeInput, AddBulletsInput, AddChartInput, AddConnectorInput, AddFreeformInput,
    AddImageInput, AddLineBreakInput, AddParagraphInput, AddRunInput, AddShapeInput, AddSlideInput,
    AddTableInput, ApplyLayoutPatternInput, ApplyThemeInput, CreateInput, DeleteParagraphInput,
    DeleteRunInput, DeleteShapeInput, DiffSlideRenderInput, EditRunInput, FormatTextInput,
    HandleInput, MergeCellsInput, MoveParagraphInput, MoveSlideInput, OpenInput, RenderSlideInput,
    ReorderShapeInput, SaveInput, SavePdfInput, SetAutofitInput, SetBackgroundInput,
    SetCellStyleInput, SetCellTextInput, SetChartDataInput, SetClickActionInput,
    SetDocPropertiesInput, SetFooterInput, SetHyperlinkInput, SetImageCropInput,
    SetImageRotationInput, SetLayoutInput, SetNotesInput, SetParagraphFormatInput,
    SetRunFormatInput, SetShapeFillInput, SetShapeGeometryInput, SetShapeLineInput,
    SetSlideSizeInput, SetTableCellInput, SetTableSizingInput, SetTitleInput, SlideIndexInput,
    SplitCellInput, TableAddColumnInput, TableAddRowInput, TableRemoveColumnInput,
    TableRemoveRowInput, TextBoxInput,
};
use crate::types::responses::{envelope_schema, error, success};

/// Tools that run as protocol tasks when the client supports the tasks
/// extension: the ones whose cost grows with the deck.
const TASK_TOOLS: &[&str] = &["render_slide", "save_pdf", "diff_slide_render"];
const TASK_TTL_MS: u64 = 15 * 60 * 1_000;
/// How long a client may reuse `tools/list`: the tool set is fixed per release.
const TOOLS_TTL_MS: u64 = 60 * 60 * 1_000;

const INSTRUCTIONS: &str = "\
Create or open a deck to get a handle, edit it with the other tools, then save it. \
Handles live in server memory: they last until close_presentation, 30 minutes without use, \
or 25 newer decks being open, so save before stopping.\n\
Content is addressed by zero-based index: slide, then shape_idx, then para_idx and run_idx. \
read_slide and extract_outline show what is there; inspect_slide, check_contrast and \
lint_design review a slide; render_slide without output_path returns a preview image.\n\
Files are read and written only inside the directories the user allowed; a relative path is \
taken from the first of them. Saving never replaces an existing file unless overwrite is true.\n\
Resources: slides://deck/{handle}/outline.md, slides://deck/{handle}/outline.json and \
slides://deck/{handle}/slides/{index}.png expose an open deck; slides://catalog/* list the \
templates, palettes and font pairings.";

/// The Slides MCP server. Holds open presentations in an in-memory handle store
/// and confines file access to the directories its [`SlidesConfig`] allows.
#[derive(Clone)]
pub struct SlidesServer {
    store: Shared,
    config: Arc<SlidesConfig>,
    tool_router: ToolRouter<Self>,
    tasks: TaskManager,
}

impl SlidesServer {
    /// A server scoped by [`SlidesConfig::from_env`]: the directories in
    /// `SLIDES_MCP_ALLOWED_DIRS`, or else the working directory.
    pub fn new() -> Self {
        Self::with_config(SlidesConfig::from_env())
    }

    /// A server with an explicit configuration.
    ///
    /// ```
    /// use slides_mcp_server::{config::ServerConfig, SlidesServer};
    ///
    /// let dir = std::env::temp_dir();
    /// let server = SlidesServer::with_config(ServerConfig::with_allowed_dirs([dir.as_path()]));
    /// # let _ = server;
    /// ```
    pub fn with_config(config: SlidesConfig) -> Self {
        Self {
            store: new_store(),
            config: Arc::new(config),
            tool_router: Self::tool_router(),
            tasks: TaskManager::new(),
        }
    }

    /// Read an image inside an allowed directory, within the image size limit.
    fn read_image(&self, raw: &str) -> Result<ImageSrc, PathError> {
        let path = PathPolicy::new(&self.config).resolve_read(raw)?;
        let data = read_bounded(&path, self.config.max_image_bytes)?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        Ok(ImageSrc::Bytes { data, ext })
    }
}

impl Default for SlidesServer {
    fn default() -> Self {
        Self::new()
    }
}

#[tool_router]
impl SlidesServer {
    #[tool(
        title = "Create presentation",
        description = "Create a new presentation. format: omit or 'blank' for a blank 16:9 deck, or 'business:<pitch|quarterly_review|training|roadmap>' with an optional `data` object to fill a template (see list_templates). Returns a handle for the other tools. A handle lasts until close_presentation, 30 minutes without use, or 25 newer decks being open.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn create_presentation(
        &self,
        Parameters(input): Parameters<CreateInput>,
    ) -> CallToolResult {
        let pres = match input.format.as_deref() {
            None | Some("blank") => Presentation::new(),
            Some(fmt) => {
                let Some(name) = fmt.strip_prefix("business:") else {
                    return error(
                        category::INVALID_INPUT,
                        format!("Unknown format '{fmt}'"),
                        "Use 'blank' or 'business:<template>' (see list_templates).",
                    );
                };
                let data = input.data.clone().unwrap_or_else(|| json!({}));
                match crate::templates::build(name, &data) {
                    Some(p) => p,
                    None => {
                        return error(
                            category::INVALID_INPUT,
                            format!("Unknown template '{name}'"),
                            "Call list_templates for valid template ids.",
                        );
                    }
                }
            }
        };
        let count = pres.slide_count();
        let handle = self.store.write().await.insert(pres);
        success(
            "Created presentation",
            json!({ "handle": handle, "slide_count": count }),
        )
    }

    #[tool(
        title = "Open presentation",
        description = "Open an existing .pptx inside an allowed directory. Returns a handle (see create_presentation for its lifetime). Saving an unedited deck reproduces it byte for byte; edits change only the slides they touch, though adding an image or background to an opened slide rebuilds that slide from its text.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn open_presentation(&self, Parameters(input): Parameters<OpenInput>) -> CallToolResult {
        let bytes = match PathPolicy::new(&self.config)
            .resolve_read(&input.file_path)
            .and_then(|path| read_bounded(&path, self.config.max_deck_bytes))
        {
            Ok(bytes) => bytes,
            Err(e) => return path_error(e),
        };
        match Presentation::open_from_bytes_with_limits(&bytes, &self.config.package_limits) {
            Ok(pres) => {
                let count = pres.slide_count();
                let handle = self.store.write().await.insert(pres);
                success(
                    "Opened presentation",
                    json!({ "handle": handle, "slide_count": count }),
                )
            }
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Save presentation",
        description = "Save a presentation as .pptx inside an allowed directory. Refuses to replace an existing file unless overwrite is true. The file is written whole or not at all.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn save_presentation(&self, Parameters(input): Parameters<SaveInput>) -> CallToolResult {
        let target = match PathPolicy::new(&self.config).resolve_write(
            &input.output_path,
            &["pptx"],
            input.overwrite.unwrap_or(false),
        ) {
            Ok(target) => target,
            Err(e) => return path_error(e),
        };
        let bytes = {
            let mut store = self.store.write().await;
            let Some(pres) = store.get_mut(&input.handle) else {
                return unknown_handle(&input.handle);
            };
            match pres.save_to_buffer() {
                Ok(bytes) => bytes,
                Err(e) => return engine_error(e),
            }
        };
        match write_atomic(&target, &bytes) {
            Ok(()) => success(
                format!("Saved to {}", target.display()),
                json!({ "output_path": target.display().to_string(), "bytes": bytes.len() }),
            ),
            Err(e) => path_error(e),
        }
    }

    #[tool(
        title = "Close presentation",
        description = "Close a presentation and free its memory.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn close_presentation(
        &self,
        Parameters(input): Parameters<HandleInput>,
    ) -> CallToolResult {
        if self.store.write().await.remove(&input.handle) {
            success("Closed presentation", json!({ "handle": input.handle }))
        } else {
            unknown_handle(&input.handle)
        }
    }

    #[tool(
        title = "Describe presentation",
        description = "Describe a presentation: its slide count.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn describe_presentation(
        &self,
        Parameters(input): Parameters<HandleInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        success(
            "Presentation described",
            json!({ "slide_count": pres.slide_count() }),
        )
    }

    #[tool(
        title = "List deck templates",
        description = "List available deck templates for create_presentation.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_templates(&self) -> CallToolResult {
        success(
            "Deck templates",
            json!({ "templates": crate::templates::catalog() }),
        )
    }

    #[tool(
        title = "Add slide",
        description = "Add a slide. layout: title, title_content (default), section_header, two_content, blank. Returns the new slide index.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_slide(&self, Parameters(input): Parameters<AddSlideInput>) -> CallToolResult {
        let layout = match input.layout.as_deref() {
            None => Layout::TitleContent,
            Some(s) => match Layout::parse(s) {
                Some(l) => l,
                None => {
                    return error(
                        category::INVALID_INPUT,
                        format!("Unknown layout '{s}'"),
                        "Use title, title_content, section_header, two_content, or blank.",
                    );
                }
            },
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let idx = pres.add_slide(layout);
        success(
            "Added slide",
            json!({ "slide_index": idx, "slide_count": pres.slide_count() }),
        )
    }

    #[tool(
        title = "Duplicate slide",
        description = "Duplicate the slide at `slide`; the copy is inserted right after it.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn duplicate_slide(
        &self,
        Parameters(input): Parameters<SlideIndexInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        match pres.duplicate_slide(input.slide) {
            Ok(idx) => success(
                "Duplicated slide",
                json!({ "slide_index": idx, "slide_count": pres.slide_count() }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Delete slide",
        description = "Delete the slide at `slide`.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn delete_slide(&self, Parameters(input): Parameters<SlideIndexInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        match pres.delete_slide(input.slide) {
            Ok(()) => success(
                "Deleted slide",
                json!({ "slide_count": pres.slide_count() }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Move slide",
        description = "Move the slide at `from` to position `to`.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn move_slide(&self, Parameters(input): Parameters<MoveSlideInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        match pres.move_slide(input.from, input.to) {
            Ok(()) => success("Moved slide", json!({ "from": input.from, "to": input.to })),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Validate slide layout",
        description = "Validate a slide's intended layout name. Accepted: title, title_content, section_header, two_content, blank. Generated decks currently use one structural layout; use the content and design-pattern tools to arrange slide geometry.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn set_slide_layout(
        &self,
        Parameters(input): Parameters<SetLayoutInput>,
    ) -> CallToolResult {
        if Layout::parse(&input.layout).is_none() {
            return error(
                category::INVALID_INPUT,
                format!("Unknown layout '{}'", input.layout),
                "Use title, title_content, section_header, two_content, or blank.",
            );
        }
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        // Validate the slide exists.
        if pres.slide_mut(input.slide).is_err() {
            return engine_error(zavora_slide::SlideError::NotFound(format!(
                "slide index {}",
                input.slide
            )));
        }
        success(
            "Set slide layout",
            json!({ "slide": input.slide, "layout": input.layout }),
        )
    }

    #[tool(
        title = "Set slide title",
        description = "Set the title text of a slide.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_title(&self, Parameters(input): Parameters<SetTitleInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        match pres
            .slide_mut(input.slide)
            .and_then(|mut s| s.set_title(&input.text))
        {
            Ok(()) => success("Set title", json!({ "slide": input.slide })),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Set body bullets",
        description = "Set the body bullets of a slide. Each item: text, optional level (0=top), optional bold.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn add_bullets(&self, Parameters(input): Parameters<AddBulletsInput>) -> CallToolResult {
        let bullets: Vec<Bullet> = input
            .items
            .iter()
            .map(|b| Bullet {
                text: b.text.clone(),
                level: b.level.unwrap_or(0),
                bold: b.bold.unwrap_or(false),
            })
            .collect();
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        match pres
            .slide_mut(input.slide)
            .and_then(|mut s| s.add_bullets(&bullets))
        {
            Ok(()) => success(
                "Added bullets",
                json!({ "slide": input.slide, "count": bullets.len() }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Add text box",
        description = "Add a positioned text box (position/size in inches) with optional formatting.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_text_box(&self, Parameters(input): Parameters<TextBoxInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let shape = slide.add_text_box(
            &input.text,
            Emu::inches(input.x_in),
            Emu::inches(input.y_in),
            Emu::inches(input.w_in),
            Emu::inches(input.h_in),
        );
        if let Some(b) = input.bold {
            shape.bold(b);
        }
        if let Some(i) = input.italic {
            shape.italic(i);
        }
        if let Some(sz) = input.size_pt {
            shape.size(sz);
        }
        if let Some(c) = &input.color {
            shape.color(c);
        }
        success("Added text box", json!({ "slide": input.slide }))
    }

    #[tool(
        title = "Set speaker notes",
        description = "Set the speaker notes of a slide.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_notes(&self, Parameters(input): Parameters<SetNotesInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        match pres.slide_mut(input.slide) {
            Ok(mut s) => {
                s.set_notes(&input.text);
                success("Set notes", json!({ "slide": input.slide }))
            }
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Format placeholder text",
        description = "Apply character formatting (bold/italic/underline/size_pt) to a placeholder's text (\"title\" or \"body\") on an opened slide, editing it in place.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn format_text(&self, Parameters(input): Parameters<FormatTextInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.format_placeholder(
            &input.placeholder,
            zavora_slide::RunFormat {
                bold: input.bold,
                italic: input.italic,
                underline: input.underline,
                size_pt: input.size_pt,
                color: input.color.map(|c| c.trim_start_matches('#').to_string()),
                font: input.font,
                strikethrough: None,
                baseline: None,
                lang: None,
                underline_style: None,
                theme_color: None,
            },
        ) {
            Ok(()) => success(
                "Formatted text",
                json!({ "slide": input.slide, "placeholder": input.placeholder }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Apply theme",
        description = "Apply a theme to the deck: accent color (overrides accent1) and heading/body fonts.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn apply_theme(&self, Parameters(input): Parameters<ApplyThemeInput>) -> CallToolResult {
        let theme = ThemeSpec {
            accent: input.accent,
            heading_font: input.heading_font,
            body_font: input.body_font,
            ..Default::default()
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        pres.apply_theme(&theme);
        success("Applied theme", json!({}))
    }

    #[tool(
        title = "Set slide background",
        description = "Set a slide's background to a solid color (hex, e.g. \"#F5F5F5\") via `color`, or to a stretched PNG/JPEG from inside an allowed directory via `image_path`.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_background(
        &self,
        Parameters(input): Parameters<SetBackgroundInput>,
    ) -> CallToolResult {
        let image = match input
            .image_path
            .as_deref()
            .map(|path| self.read_image(path))
        {
            None => None,
            Some(Ok(image)) => Some(image),
            Some(Err(e)) => return path_error(e),
        };
        if image.is_none() && input.color.is_none() {
            return error(
                category::INVALID_INPUT,
                "set_background requires either 'color' or 'image_path'",
                "Provide a hex color or a path to a PNG/JPEG.",
            );
        }
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut s = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match (image, &input.color) {
            (Some(image), _) => match s.set_background_image(image) {
                Ok(()) => success(
                    "Set background",
                    json!({ "slide": input.slide, "image_path": input.image_path }),
                ),
                Err(e) => engine_error(e),
            },
            (None, Some(color)) => {
                s.set_background(Fill::Solid(color.clone()));
                success(
                    "Set background",
                    json!({ "slide": input.slide, "color": color }),
                )
            }
            (None, None) => unreachable!("checked above"),
        }
    }

    #[tool(
        title = "Set slide size",
        description = "Set the deck slide size: \"16:9\" (default), \"4:3\", or \"16:10\".",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_slide_size(
        &self,
        Parameters(input): Parameters<SetSlideSizeInput>,
    ) -> CallToolResult {
        let size = match input.preset.as_str() {
            "16:9" | "16x9" | "widescreen" => SlideSize::Widescreen,
            "4:3" | "4x3" | "standard" => SlideSize::Standard,
            "16:10" | "16x10" => SlideSize::Wide16x10,
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown slide size '{other}'"),
                    "Use \"16:9\", \"4:3\", or \"16:10\".",
                );
            }
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        pres.set_slide_size(size);
        success("Set slide size", json!({ "preset": input.preset }))
    }

    #[tool(
        title = "Read slide",
        description = "Read a slide: its shapes (kind + text) and speaker notes.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn read_slide(&self, Parameters(input): Parameters<SlideIndexInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        match pres.slide(input.slide) {
            Ok(s) => {
                let shapes: Vec<_> = s
                    .shapes()
                    .into_iter()
                    .map(|si| json!({ "kind": si.kind, "text": si.text }))
                    .collect();
                success(
                    "Read slide",
                    json!({ "slide": input.slide, "shapes": shapes, "notes": s.notes() }),
                )
            }
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Deck as Markdown",
        description = "Get a markdown outline of the whole deck (titles, bullets, notes).",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn to_markdown(&self, Parameters(input): Parameters<HandleInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        success("Deck outline", json!({ "markdown": pres.to_markdown() }))
    }

    #[tool(
        title = "Add image",
        description = "Add a PNG or JPEG image from inside an allowed directory to a slide at the given position and size in inches.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_image(&self, Parameters(input): Parameters<AddImageInput>) -> CallToolResult {
        let image = match self.read_image(&input.image_path) {
            Ok(image) => image,
            Err(e) => return path_error(e),
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let res = pres.slide_mut(input.slide).and_then(|mut s| {
            s.add_image(
                image,
                Emu::inches(input.x_in),
                Emu::inches(input.y_in),
                Emu::inches(input.w_in),
                Emu::inches(input.h_in),
            )
        });
        match res {
            Ok(()) => success("Added image", json!({ "slide": input.slide })),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Add shape",
        description = "Add an auto-shape: rect, round_rect, ellipse, triangle, arrow, line, callout. Position/size in inches; optional fill/outline hex.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_shape(&self, Parameters(input): Parameters<AddShapeInput>) -> CallToolResult {
        let Some(preset) = ShapePreset::parse(&input.preset) else {
            return error(
                category::INVALID_INPUT,
                format!("Unknown shape preset '{}'", input.preset),
                "Use rect, round_rect, ellipse, triangle, arrow, line, or callout.",
            );
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let shape = slide.add_shape(
            preset,
            Emu::inches(input.x_in),
            Emu::inches(input.y_in),
            Emu::inches(input.w_in),
            Emu::inches(input.h_in),
        );
        if let Some(f) = &input.fill {
            shape.set_fill(f);
        }
        if let Some(o) = &input.outline {
            shape.set_outline(o, input.outline_pt.unwrap_or(1.0));
        }
        success("Added shape", json!({ "slide": input.slide }))
    }

    #[tool(
        title = "Add table",
        description = "Add a table to a slide. Returns the table index for set_table_cell.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_table(&self, Parameters(input): Parameters<AddTableInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let id = slide.add_table(
            input.rows,
            input.cols,
            Emu::inches(input.x_in),
            Emu::inches(input.y_in),
            Emu::inches(input.w_in),
            Emu::inches(input.h_in),
        );
        success(
            "Added table",
            json!({ "slide": input.slide, "table": id.0 }),
        )
    }

    #[tool(
        title = "Set table cell",
        description = "Set the text of a table cell (table index from add_table).",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_table_cell(
        &self,
        Parameters(input): Parameters<SetTableCellInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let res = pres.slide_mut(input.slide).and_then(|mut s| {
            s.set_table_cell(
                zavora_slide::TableId(input.table),
                input.row,
                input.col,
                &input.text,
            )
        });
        match res {
            Ok(()) => success(
                "Set table cell",
                json!({ "slide": input.slide, "table": input.table }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Render slide",
        description = "Render a slide as 'png' (default) or 'svg'. With output_path, writes the image inside an allowed directory (overwrite: true to replace a file); without it, returns the image inline.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn render_slide(
        &self,
        Parameters(input): Parameters<RenderSlideInput>,
    ) -> CallToolResult {
        let (fmt, ext, mime) = match input.format.as_deref() {
            None | Some("png") => (RenderFormat::Png, "png", "image/png"),
            Some("svg") => (RenderFormat::Svg, "svg", "image/svg+xml"),
            Some(o) => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown format '{o}'"),
                    "Use 'png' or 'svg'.",
                );
            }
        };
        let target = match input.output_path.as_deref().map(|path| {
            PathPolicy::new(&self.config).resolve_write(
                path,
                &[ext],
                input.overwrite.unwrap_or(false),
            )
        }) {
            None => None,
            Some(Ok(target)) => Some(target),
            Some(Err(e)) => return path_error(e),
        };
        let bytes = {
            let mut store = self.store.write().await;
            let Some(pres) = store.get_mut(&input.handle) else {
                return unknown_handle(&input.handle);
            };
            match pres.render_slide(input.slide, fmt) {
                Ok(bytes) => bytes,
                Err(e) => return engine_error(e),
            }
        };
        match target {
            Some(target) => match write_atomic(&target, &bytes) {
                Ok(()) => success(
                    "Rendered slide",
                    json!({
                        "slide": input.slide,
                        "format": ext,
                        "output_path": target.display().to_string(),
                    }),
                ),
                Err(e) => path_error(e),
            },
            None => {
                use base64::Engine;
                let mut result = success(
                    "Rendered slide",
                    json!({
                        "slide": input.slide,
                        "format": ext,
                        "mime_type": mime,
                        "bytes": bytes.len(),
                    }),
                );
                result.content.push(ContentBlock::image(
                    base64::engine::general_purpose::STANDARD.encode(&bytes),
                    mime,
                ));
                result
            }
        }
    }

    #[tool(
        title = "Export PDF",
        description = "Export the whole deck as a PDF (one page per slide) inside an allowed directory. Refuses to replace an existing file unless overwrite is true.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn save_pdf(&self, Parameters(input): Parameters<SavePdfInput>) -> CallToolResult {
        let target = match PathPolicy::new(&self.config).resolve_write(
            &input.output_path,
            &["pdf"],
            input.overwrite.unwrap_or(false),
        ) {
            Ok(target) => target,
            Err(e) => return path_error(e),
        };
        let bytes = {
            let mut store = self.store.write().await;
            let Some(pres) = store.get_mut(&input.handle) else {
                return unknown_handle(&input.handle);
            };
            match pres.to_pdf_bytes() {
                Ok(bytes) => bytes,
                Err(e) => return engine_error(e),
            }
        };
        match write_atomic(&target, &bytes) {
            Ok(()) => success(
                "Saved PDF",
                json!({ "output_path": target.display().to_string(), "bytes": bytes.len() }),
            ),
            Err(e) => path_error(e),
        }
    }

    // ─── Paragraph tools ────────────────────────────────────────────────────

    #[tool(
        title = "Add paragraph",
        description = "Add a paragraph to a shape's text frame. If `position` is omitted, appends to the end; otherwise inserts at the given 0-based index. Requires an opened deck (not a newly-created one).",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_paragraph(
        &self,
        Parameters(input): Parameters<AddParagraphInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let result = if let Some(pos) = input.position {
            slide.insert_paragraph(input.shape_idx, pos, &input.text)
        } else {
            slide.add_paragraph(input.shape_idx, &input.text)
        };
        match result {
            Ok(()) => success(
                "Added paragraph",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Delete paragraph",
        description = "Delete a paragraph by index from a shape's text frame. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn delete_paragraph(
        &self,
        Parameters(input): Parameters<DeleteParagraphInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.delete_paragraph(input.shape_idx, input.para_idx) {
            Ok(()) => success(
                "Deleted paragraph",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "para_idx": input.para_idx }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Move paragraph",
        description = "Move (reorder) a paragraph within a shape's text frame. Moves the paragraph at index `from` to index `to`. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn move_paragraph(
        &self,
        Parameters(input): Parameters<MoveParagraphInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.move_paragraph(input.shape_idx, input.from, input.to) {
            Ok(()) => success(
                "Moved paragraph",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "from": input.from, "to": input.to }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Format paragraph",
        description = "Set paragraph formatting properties: alignment, level, spacing, line-spacing, bullet. All properties are optional; only specified ones are changed. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_paragraph_format(
        &self,
        Parameters(input): Parameters<SetParagraphFormatInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };

        if let Some(algn) = &input.alignment {
            if let Err(e) = slide.set_paragraph_alignment(input.shape_idx, input.para_idx, algn) {
                return engine_error(e);
            }
        }
        if let Some(level) = input.level {
            if let Err(e) = slide.set_paragraph_level(input.shape_idx, input.para_idx, level) {
                return engine_error(e);
            }
        }
        if let Some(pts) = input.space_before_pt {
            // Convert points to hundredths of a point for the engine.
            let val = SpacingValue::Points((pts * 100.0) as u32);
            if let Err(e) = slide.set_paragraph_space_before(input.shape_idx, input.para_idx, val) {
                return engine_error(e);
            }
        }
        if let Some(pts) = input.space_after_pt {
            let val = SpacingValue::Points((pts * 100.0) as u32);
            if let Err(e) = slide.set_paragraph_space_after(input.shape_idx, input.para_idx, val) {
                return engine_error(e);
            }
        }
        if let Some(pct) = input.line_spacing_pct {
            // Convert percentage to thousandths of a percent (e.g. 150.0 → 150000).
            let val = SpacingValue::Percent((pct * 1000.0) as u32);
            if let Err(e) = slide.set_paragraph_line_spacing(input.shape_idx, input.para_idx, val) {
                return engine_error(e);
            }
        }
        if let Some(bullet_str) = &input.bullet {
            let bullet = parse_bullet_kind(bullet_str);
            if let Err(e) = slide.set_paragraph_bullet(input.shape_idx, input.para_idx, &bullet) {
                return engine_error(e);
            }
        }

        success(
            "Set paragraph format",
            json!({ "slide": input.slide, "shape_idx": input.shape_idx, "para_idx": input.para_idx }),
        )
    }

    // ─── Autofit ─────────────────────────────────────────────────────────────

    #[tool(
        title = "Set text autofit",
        description = "Set the text-frame autofit behavior on a shape. Modes: \"none\" (text can overflow), \"shrink\" (shrink text on overflow), \"resize\" (resize shape to fit text). Optional font_scale_pct for shrink mode. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_autofit(&self, Parameters(input): Parameters<SetAutofitInput>) -> CallToolResult {
        let autofit = match input.autofit.as_str() {
            "none" => AutoFit::None,
            "shrink" => {
                let font_scale = input.font_scale_pct.map(|pct| (pct * 1000.0) as u32);
                AutoFit::ShrinkToFit { font_scale }
            }
            "resize" => AutoFit::ResizeShape,
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown autofit mode '{other}'"),
                    "Use \"none\", \"shrink\", or \"resize\".",
                );
            }
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.set_autofit(input.shape_idx, &autofit) {
            Ok(()) => success(
                "Set autofit",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "autofit": input.autofit }),
            ),
            Err(e) => engine_error(e),
        }
    }

    // ─── Shape geometry / lifecycle ────────────────────────────────────────

    #[tool(
        title = "Set shape geometry",
        description = "Set the position (left/top), size (width/height) in inches, and optional rotation (degrees, clockwise) of a shape. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_shape_geometry(
        &self,
        Parameters(input): Parameters<SetShapeGeometryInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        // Convert inches to EMU; rotation degrees to 60,000ths of a degree.
        let x = Emu::inches(input.left_in).0;
        let y = Emu::inches(input.top_in).0;
        let cx = Emu::inches(input.width_in).0;
        let cy = Emu::inches(input.height_in).0;
        let rot = input.rotation_deg.map(|deg| (deg * 60_000.0) as i64);
        match slide.set_shape_geometry(input.shape_idx, x, y, cx, cy, rot) {
            Ok(()) => success(
                "Set shape geometry",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Delete shape",
        description = "Delete a shape by index from a slide. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn delete_shape(
        &self,
        Parameters(input): Parameters<DeleteShapeInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.delete_shape(input.shape_idx) {
            Ok(()) => success(
                "Deleted shape",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Reorder shape",
        description = "Move a shape to a different z-order position within the slide. Moves the shape at index `from` to index `to`. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn reorder_shape(
        &self,
        Parameters(input): Parameters<ReorderShapeInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.reorder_shape(input.from, input.to) {
            Ok(()) => success(
                "Reordered shape",
                json!({ "slide": input.slide, "from": input.from, "to": input.to }),
            ),
            Err(e) => engine_error(e),
        }
    }

    // ─── Shape fill / line ──────────────────────────────────────────────────

    #[tool(
        title = "Set shape fill",
        description = "Set the fill of a shape. fill_type: \"solid\" (requires color), \"gradient\" (requires gradient_stops + optional gradient_angle_deg), \"pattern\" (requires pattern_preset + pattern_fg + pattern_bg), or \"none\". Color accepts RGB hex (\"#FF0000\") or theme name (\"accent1\"). Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_shape_fill(
        &self,
        Parameters(input): Parameters<SetShapeFillInput>,
    ) -> CallToolResult {
        let fill = match input.fill_type.as_str() {
            "solid" => {
                let Some(c) = &input.color else {
                    return error(
                        category::INVALID_INPUT,
                        "solid fill requires 'color'",
                        "Provide a color hex or theme name.",
                    );
                };
                let cs = parse_color_spec(c);
                zavora_slide_oxml::FillSpec::Solid { color: cs }
            }
            "gradient" => {
                let Some(stops) = &input.gradient_stops else {
                    return error(
                        category::INVALID_INPUT,
                        "gradient fill requires 'gradient_stops'",
                        "Provide an array of {position, color} stops.",
                    );
                };
                if stops.len() < 2 {
                    return error(
                        category::INVALID_INPUT,
                        "gradient needs at least 2 stops",
                        "Provide 2+ gradient stops.",
                    );
                }
                let parsed: Vec<(f64, zavora_slide_oxml::ColorSpec)> = stops
                    .iter()
                    .map(|s| (s.position, parse_color_spec(&s.color)))
                    .collect();
                zavora_slide_oxml::FillSpec::Gradient {
                    stops: parsed,
                    angle_deg: input.gradient_angle_deg.unwrap_or(0.0),
                }
            }
            "pattern" => {
                let Some(preset) = &input.pattern_preset else {
                    return error(
                        category::INVALID_INPUT,
                        "pattern fill requires 'pattern_preset'",
                        "Provide e.g. \"ltDnDiag\".",
                    );
                };
                let Some(fg) = &input.pattern_fg else {
                    return error(
                        category::INVALID_INPUT,
                        "pattern fill requires 'pattern_fg'",
                        "Provide foreground color.",
                    );
                };
                let Some(bg) = &input.pattern_bg else {
                    return error(
                        category::INVALID_INPUT,
                        "pattern fill requires 'pattern_bg'",
                        "Provide background color.",
                    );
                };
                zavora_slide_oxml::FillSpec::Pattern {
                    preset: preset.clone(),
                    fg: parse_color_spec(fg),
                    bg: parse_color_spec(bg),
                }
            }
            "none" => zavora_slide_oxml::FillSpec::None,
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown fill_type '{other}'"),
                    "Use \"solid\", \"gradient\", \"pattern\", or \"none\".",
                );
            }
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.set_shape_fill(input.shape_idx, &fill) {
            Ok(()) => success(
                "Set shape fill",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "fill_type": input.fill_type }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Set shape outline",
        description = "Set the outline (line) of a shape. line_type: \"styled\" (requires color + width_pt, optional dash) or \"none\". Color accepts RGB hex or theme name. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_shape_line(
        &self,
        Parameters(input): Parameters<SetShapeLineInput>,
    ) -> CallToolResult {
        let line = match input.line_type.as_str() {
            "styled" => {
                let Some(c) = &input.color else {
                    return error(
                        category::INVALID_INPUT,
                        "styled line requires 'color'",
                        "Provide a color hex or theme name.",
                    );
                };
                let Some(w) = input.width_pt else {
                    return error(
                        category::INVALID_INPUT,
                        "styled line requires 'width_pt'",
                        "Provide line width in points.",
                    );
                };
                let width_emu = (w * 12700.0) as i64; // 1 pt = 12700 EMU
                zavora_slide_oxml::LineSpec::Styled {
                    color: parse_color_spec(c),
                    width_emu,
                    dash: input.dash.clone(),
                }
            }
            "none" => zavora_slide_oxml::LineSpec::None,
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown line_type '{other}'"),
                    "Use \"styled\" or \"none\".",
                );
            }
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.set_shape_line(input.shape_idx, &line) {
            Ok(()) => success(
                "Set shape line",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "line_type": input.line_type }),
            ),
            Err(e) => engine_error(e),
        }
    }

    // ─── Visual QA tools (read_only) ────────────────────────────────────────

    #[tool(
        title = "Inspect slide layout",
        description = "Inspect a slide's layout: returns element bounding boxes, kinds, z-order, and findings (off-canvas, overlaps, margin violations, frame overflow, zero-area). Deterministic. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn inspect_slide(
        &self,
        Parameters(input): Parameters<SlideIndexInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let slide = match pres.slide(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let scene = slide.scene();
        let report = zavora_slide::qa::analyze_layout(&scene);
        let elements: Vec<Value> = report.elements.iter().map(|el| {
            json!({
                "index": el.index,
                "kind": format!("{:?}", el.kind),
                "bbox_emu": { "x": el.bbox_emu.x, "y": el.bbox_emu.y, "w": el.bbox_emu.w, "h": el.bbox_emu.h },
                "bbox_fraction": { "x": el.bbox_fraction.0, "y": el.bbox_fraction.1, "w": el.bbox_fraction.2, "h": el.bbox_fraction.3 },
                "z_order": el.z_order,
            })
        }).collect();
        let findings: Vec<Value> = report
            .findings
            .iter()
            .map(|f| {
                json!({
                    "severity": format!("{:?}", f.severity),
                    "kind": format!("{:?}", f.kind),
                    "refs": f.refs,
                    "message": f.message,
                })
            })
            .collect();
        success(
            "Layout report",
            json!({
                "slide": input.slide,
                "elements": elements,
                "findings": findings,
            }),
        )
    }

    #[tool(
        title = "Check contrast",
        description = "Check WCAG contrast and minimum font size on a slide. Returns per-run contrast findings and undersized-text flags. Deterministic. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn check_contrast(
        &self,
        Parameters(input): Parameters<SlideIndexInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let slide = match pres.slide(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let scene = slide.scene();
        let config = zavora_slide::qa::ContrastConfig::default();
        let findings = zavora_slide::qa::check_contrast(&scene, &config);
        let items: Vec<Value> = findings
            .iter()
            .map(|f| {
                json!({
                    "severity": format!("{:?}", f.severity),
                    "kind": format!("{:?}", f.kind),
                    "refs": f.refs,
                    "message": f.message,
                })
            })
            .collect();
        success(
            "Contrast report",
            json!({
                "slide": input.slide,
                "findings": items,
            }),
        )
    }

    #[tool(
        title = "Diff slide renders",
        description = "Compare two render states of a slide and return a changed-region summary. Pass render_a and render_b as base64-encoded PNG data (from render_slide). Deterministic.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn diff_slide_render(
        &self,
        Parameters(input): Parameters<DiffSlideRenderInput>,
    ) -> CallToolResult {
        let limit = self.config.max_render_input_bytes;
        for (name, data) in [("render_a", &input.render_a), ("render_b", &input.render_b)] {
            if data.len() / 4 * 3 > limit {
                return error(
                    category::CAPACITY_EXCEEDED,
                    format!("{name} decodes to more than {limit} bytes"),
                    "Compare renders produced by render_slide.",
                );
            }
        }
        let a_bytes = match base64_decode(&input.render_a) {
            Ok(b) => b,
            Err(e) => {
                return error(
                    category::INVALID_INPUT,
                    format!("render_a: {e}"),
                    "Provide valid base64 PNG data.",
                )
            }
        };
        let b_bytes = match base64_decode(&input.render_b) {
            Ok(b) => b,
            Err(e) => {
                return error(
                    category::INVALID_INPUT,
                    format!("render_b: {e}"),
                    "Provide valid base64 PNG data.",
                )
            }
        };
        match zavora_slide::qa::compute_render_diff(&a_bytes, &b_bytes, 64) {
            Ok(diff) => success(
                "Render diff",
                json!({
                    "total_change_fraction": diff.total_change_fraction,
                    "changed_regions": diff.changed_regions.iter().map(|r| json!({
                        "x": r.x, "y": r.y, "w": r.w, "h": r.h,
                        "change_fraction": r.change_fraction,
                    })).collect::<Vec<_>>(),
                }),
            ),
            Err(e) => error(
                category::INVALID_INPUT,
                e.to_string(),
                "Ensure both renders are valid PNG images of the same dimensions.",
            ),
        }
    }

    // ─── Table tools ────────────────────────────────────────────────────────

    #[tool(
        title = "Add table row",
        description = "Add a row to a table. Appends at the bottom. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn table_add_row(
        &self,
        Parameters(input): Parameters<TableAddRowInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let h = Emu::inches(input.height_in).0;
        match slide.table_add_row(input.shape_idx, h) {
            Ok(()) => success(
                "Added row",
                json!({"slide": input.slide, "shape_idx": input.shape_idx}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Remove table row",
        description = "Remove a row from a table by index. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn table_remove_row(
        &self,
        Parameters(input): Parameters<TableRemoveRowInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.table_remove_row(input.shape_idx, input.row_idx) {
            Ok(()) => success(
                "Removed row",
                json!({"slide": input.slide, "shape_idx": input.shape_idx, "row_idx": input.row_idx}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Add table column",
        description = "Add a column to a table. Appends at the right. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn table_add_column(
        &self,
        Parameters(input): Parameters<TableAddColumnInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let w = Emu::inches(input.width_in).0;
        match slide.table_add_column(input.shape_idx, w) {
            Ok(()) => success(
                "Added column",
                json!({"slide": input.slide, "shape_idx": input.shape_idx}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Remove table column",
        description = "Remove a column from a table by index. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn table_remove_column(
        &self,
        Parameters(input): Parameters<TableRemoveColumnInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.table_remove_column(input.shape_idx, input.col_idx) {
            Ok(()) => success(
                "Removed column",
                json!({"slide": input.slide, "shape_idx": input.shape_idx, "col_idx": input.col_idx}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Merge table cells",
        description = "Merge a rectangular region of table cells. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn merge_cells(&self, Parameters(input): Parameters<MergeCellsInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.table_merge_cells(
            input.shape_idx,
            input.row1,
            input.col1,
            input.row2,
            input.col2,
        ) {
            Ok(()) => success(
                "Merged cells",
                json!({"slide": input.slide, "shape_idx": input.shape_idx}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Split table cell",
        description = "Split a previously merged table cell back to individual cells. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn split_cell(&self, Parameters(input): Parameters<SplitCellInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.table_split_cell(input.shape_idx, input.row, input.col) {
            Ok(()) => success(
                "Split cell",
                json!({"slide": input.slide, "shape_idx": input.shape_idx, "row": input.row, "col": input.col}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Size table row or column",
        description = "Set column width or row height in a table. dimension: \"column\" or \"row\". Size in inches.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_table_sizing(
        &self,
        Parameters(input): Parameters<SetTableSizingInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let emu = Emu::inches(input.size_in).0;
        let result = match input.dimension.as_str() {
            "column" => slide.table_set_column_width(input.shape_idx, input.index, emu),
            "row" => slide.table_set_row_height(input.shape_idx, input.index, emu),
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown dimension '{other}'"),
                    "Use \"column\" or \"row\".",
                )
            }
        };
        match result {
            Ok(()) => success(
                "Set table sizing",
                json!({"slide": input.slide, "shape_idx": input.shape_idx, "dimension": input.dimension, "index": input.index}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Set cell text",
        description = "Set the text content of a table cell. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_cell_text(
        &self,
        Parameters(input): Parameters<SetCellTextInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.table_set_cell_text(input.shape_idx, input.row, input.col, &input.text) {
            Ok(()) => success(
                "Set cell text",
                json!({"slide": input.slide, "shape_idx": input.shape_idx, "row": input.row, "col": input.col}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Set cell style",
        description = "Set the style (fill color) of a table cell. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_cell_style(
        &self,
        Parameters(input): Parameters<SetCellStyleInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        if let Some(fill) = &input.fill {
            let hex = fill.trim_start_matches('#');
            match slide.table_set_cell_fill(input.shape_idx, input.row, input.col, hex) {
                Ok(()) => {}
                Err(e) => return engine_error(e),
            }
        }
        success(
            "Set cell style",
            json!({"slide": input.slide, "shape_idx": input.shape_idx, "row": input.row, "col": input.col}),
        )
    }

    // ─── Image tools ──────────────────────────────────────────────────────

    #[tool(
        title = "Crop image",
        description = "Set crop on a picture shape. Values are percentage of image to crop from each side (0–100). Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_image_crop(
        &self,
        Parameters(input): Parameters<SetImageCropInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        // Convert percentage to thousandths (OOXML format: 1000 = 1%).
        let l = (input.left_pct * 1000.0) as u32;
        let t = (input.top_pct * 1000.0) as u32;
        let r = (input.right_pct * 1000.0) as u32;
        let b = (input.bottom_pct * 1000.0) as u32;
        match slide.set_image_crop(input.shape_idx, l, t, r, b) {
            Ok(()) => success(
                "Set image crop",
                json!({"slide": input.slide, "shape_idx": input.shape_idx}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Rotate image",
        description = "Set rotation on a picture shape, in degrees clockwise. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_image_rotation(
        &self,
        Parameters(input): Parameters<SetImageRotationInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.set_image_rotation(input.shape_idx, input.rotation_deg) {
            Ok(()) => success(
                "Set image rotation",
                json!({"slide": input.slide, "shape_idx": input.shape_idx, "rotation_deg": input.rotation_deg}),
            ),
            Err(e) => engine_error(e),
        }
    }

    // ─── Design tools ───────────────────────────────────────────────────────

    #[tool(
        title = "List palettes",
        description = "List available color palettes with their swatches and intended tone. Read-only.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_palettes(&self) -> CallToolResult {
        let palettes: Vec<Value> = zavora_slide::palettes()
            .iter()
            .map(|p| {
                json!({
                    "id": p.id, "name": p.name, "tone": p.tone,
                    "primary": p.primary, "secondary": p.secondary,
                    "accent1": p.accent1, "accent2": p.accent2, "accent3": p.accent3,
                    "accent4": p.accent4, "accent5": p.accent5, "accent6": p.accent6,
                })
            })
            .collect();
        success("Palettes", json!({"palettes": palettes}))
    }

    #[tool(
        title = "List font pairings",
        description = "List available font pairings (heading + body font combinations). Read-only.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_font_pairings(&self) -> CallToolResult {
        let pairings: Vec<Value> = zavora_slide::font_pairings()
            .iter()
            .map(|fp| {
                json!({
                    "id": fp.id, "name": fp.name, "heading": fp.heading, "body": fp.body,
                })
            })
            .collect();
        success("Font pairings", json!({"font_pairings": pairings}))
    }

    #[tool(
        title = "Apply layout pattern",
        description = "Apply a layout pattern to a slide (two_column, icon_rows, stat, quote, divider, image_caption). Populates shapes from parameters. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn apply_layout_pattern(
        &self,
        Parameters(input): Parameters<ApplyLayoutPatternInput>,
    ) -> CallToolResult {
        let pattern = match input.pattern.as_str() {
            "two_column" => zavora_slide::LayoutPattern::TwoColumn,
            "icon_rows" => zavora_slide::LayoutPattern::IconRows,
            "stat" => zavora_slide::LayoutPattern::StatCallout,
            "quote" => zavora_slide::LayoutPattern::Quote,
            "divider" => zavora_slide::LayoutPattern::SectionDivider,
            "image_caption" => zavora_slide::LayoutPattern::ImageCaption,
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown pattern '{other}'"),
                    "Use two_column, icon_rows, stat, quote, divider, or image_caption.",
                )
            }
        };
        let params = zavora_slide::PatternParams {
            title: input.title,
            items: input.items.unwrap_or_default(),
            palette_id: input.palette_id,
            font_pairing_id: input.font_pairing_id,
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match zavora_slide::apply_layout_pattern(&mut slide, pattern, &params) {
            Ok(()) => success(
                "Applied layout pattern",
                json!({"slide": input.slide, "pattern": input.pattern}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Lint slide design",
        description = "Lint a slide for design anti-patterns (text-only, centered body, too many fonts, undersized title). Read-only.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn lint_design(&self, Parameters(input): Parameters<SlideIndexInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let slide = match pres.slide(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let scene = slide.scene();
        let findings = zavora_slide::design_lint(&scene);
        let items: Vec<Value> = findings
            .iter()
            .map(|f| {
                json!({
                    "severity": format!("{:?}", f.severity),
                    "kind": format!("{:?}", f.kind),
                    "refs": f.refs,
                    "message": f.message,
                })
            })
            .collect();
        success(
            "Design lint",
            json!({"slide": input.slide, "findings": items}),
        )
    }

    // ─── Extraction tools ───────────────────────────────────────────────────

    #[tool(
        title = "Extract deck outline",
        description = "Extract a structured JSON outline of the entire deck (titles, body paragraphs with level, tables as grids, shape text, alt-text, notes). Read-only.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn extract_outline(&self, Parameters(input): Parameters<HandleInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let outline = zavora_slide::to_outline(pres);
        match serde_json::to_value(&outline) {
            Ok(v) => success("Deck outline", v),
            Err(e) => error(
                category::INVALID_INPUT,
                e.to_string(),
                "Internal serialization error.",
            ),
        }
    }

    // ─── Hyperlink / metadata / notes / footer ──────────────────────────────

    #[tool(
        title = "Set run hyperlink",
        description = "Link a text run to an http, https or mailto URL. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_hyperlink(
        &self,
        Parameters(input): Parameters<SetHyperlinkInput>,
    ) -> CallToolResult {
        if let Err(refused) = check_link_url(&input.url) {
            return refused;
        }
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.set_run_hyperlink(input.shape_idx, input.para_idx, input.run_idx, &input.url) {
            Ok(()) => success(
                "Set hyperlink",
                json!({"slide": input.slide, "url": input.url}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Set shape click action",
        description = "Set a click action on a shape: action_type \"url\" opens target (an http, https or mailto URL); \"jump\" goes to the slide whose zero-based index is target. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_click_action(
        &self,
        Parameters(input): Parameters<SetClickActionInput>,
    ) -> CallToolResult {
        enum Action {
            Url,
            Jump(usize),
        }
        let action = match input.action_type.as_str() {
            "url" => match check_link_url(&input.target) {
                Ok(()) => Action::Url,
                Err(refused) => return refused,
            },
            "jump" => match input.target.trim().parse::<usize>() {
                Ok(index) => Action::Jump(index),
                Err(_) => {
                    return error(
                        category::INVALID_INPUT,
                        "target must be a zero-based slide index for 'jump'",
                        "Provide e.g. \"2\" for the third slide.",
                    )
                }
            },
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown action_type '{other}'"),
                    "Use \"url\" or \"jump\".",
                )
            }
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let result = match action {
            Action::Url => pres
                .slide_mut(input.slide)
                .and_then(|mut slide| slide.set_shape_hyperlink(input.shape_idx, &input.target)),
            Action::Jump(target) => pres.set_shape_jump(input.slide, input.shape_idx, target),
        };
        match result {
            Ok(()) => success(
                "Set click action",
                json!({"slide": input.slide, "shape_idx": input.shape_idx}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Get document properties",
        description = "Get document core properties (title, author, subject, etc.). Read-only.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_doc_properties(
        &self,
        Parameters(input): Parameters<HandleInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let props = pres.core_properties();
        success(
            "Document properties",
            json!({
                "title": props.title, "author": props.author, "subject": props.subject,
                "keywords": props.keywords, "comments": props.comments, "category": props.category,
                "created": props.created, "modified": props.modified, "last_modified_by": props.last_modified_by,
            }),
        )
    }

    #[tool(
        title = "Set document properties",
        description = "Set document core properties (title, author, subject, keywords, comments, category). Only specified fields are updated.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_doc_properties(
        &self,
        Parameters(input): Parameters<SetDocPropertiesInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let props = zavora_slide::CoreProperties {
            title: input.title,
            author: input.author,
            subject: input.subject,
            keywords: input.keywords,
            comments: input.comments,
            category: input.category,
            ..Default::default()
        };
        pres.set_core_properties(&props);
        success("Set document properties", json!({}))
    }

    #[tool(
        title = "Set slide footer",
        description = "Set or hide footer on a slide. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_footer(&self, Parameters(input): Parameters<SetFooterInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        if let Some(text) = &input.text {
            if let Err(e) = slide.set_footer_text(text) {
                return engine_error(e);
            }
        }
        if let Some(vis) = input.visible {
            if let Err(e) = slide.set_footer_visible(vis) {
                return engine_error(e);
            }
        }
        success("Set footer", json!({"slide": input.slide}))
    }

    // ─── Shape vocabulary ───────────────────────────────────────────────────

    #[tool(
        title = "Add preset autoshape",
        description = "Add an autoshape by OOXML preset name (e.g. star5, heart, cloud, hexagon). Position/size in inches. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_autoshape(
        &self,
        Parameters(input): Parameters<AddAutoshapeInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let x = Emu::inches(input.x_in).0;
        let y = Emu::inches(input.y_in).0;
        let cx = Emu::inches(input.w_in).0;
        let cy = Emu::inches(input.h_in).0;
        match slide.add_autoshape_preset(&input.preset, x, y, cx, cy) {
            Ok(()) => success(
                "Added autoshape",
                json!({"slide": input.slide, "preset": input.preset}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Add connector",
        description = "Add a connector shape (straight, elbow, curved). Position/size in inches. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_connector(
        &self,
        Parameters(input): Parameters<AddConnectorInput>,
    ) -> CallToolResult {
        let conn_type = match input.connector_type.as_str() {
            "straight" => zavora_slide_oxml::ConnectorType::Straight,
            "elbow" => zavora_slide_oxml::ConnectorType::Elbow,
            "curved" => zavora_slide_oxml::ConnectorType::Curved,
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown connector_type '{other}'"),
                    "Use straight, elbow, or curved.",
                )
            }
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let x = Emu::inches(input.x_in).0;
        let y = Emu::inches(input.y_in).0;
        let cx = Emu::inches(input.w_in).0;
        let cy = Emu::inches(input.h_in).0;
        match slide.add_connector(conn_type, x, y, cx, cy) {
            Ok(()) => success(
                "Added connector",
                json!({"slide": input.slide, "type": input.connector_type}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Add freeform shape",
        description = "Add a freeform shape from a series of points. Position/size in inches. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_freeform(
        &self,
        Parameters(input): Parameters<AddFreeformInput>,
    ) -> CallToolResult {
        if input.points.len() < 2 {
            return error(
                category::INVALID_INPUT,
                "freeform needs at least 2 points",
                "Provide an array of {x, y} points.",
            );
        }
        let mut path = zavora_slide_oxml::FreeformPath::new(input.points[0].x, input.points[0].y);
        for pt in &input.points[1..] {
            path.line_to(pt.x, pt.y);
        }
        path.close();
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        let x = Emu::inches(input.x_in).0;
        let y = Emu::inches(input.y_in).0;
        let cx = Emu::inches(input.w_in).0;
        let cy = Emu::inches(input.h_in).0;
        match slide.add_freeform(&path, x, y, cx, cy) {
            Ok(()) => success("Added freeform", json!({"slide": input.slide})),
            Err(e) => engine_error(e),
        }
    }

    // ─── Chart tools ────────────────────────────────────────────────────────

    #[tool(
        title = "Add chart",
        description = "Add a chart to a slide. Types: bar, column, line, pie, area, scatter. Position/size in inches.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_chart(&self, Parameters(input): Parameters<AddChartInput>) -> CallToolResult {
        let kind = match input.chart_type.as_str() {
            "bar" => zavora_slide::ChartKind::ClusteredBar,
            "column" => zavora_slide::ChartKind::ClusteredColumn,
            "line" => zavora_slide::ChartKind::Line,
            "pie" => zavora_slide::ChartKind::Pie,
            "area" => zavora_slide::ChartKind::Area,
            "scatter" => zavora_slide::ChartKind::Scatter,
            other => {
                return error(
                    category::INVALID_INPUT,
                    format!("Unknown chart_type '{other}'"),
                    "Use bar, column, line, pie, area, or scatter.",
                )
            }
        };
        let series: Vec<(String, Vec<f64>)> = input
            .series
            .iter()
            .map(|s| (s.name.clone(), s.values.clone()))
            .collect();
        let spec = zavora_slide::ChartSpec {
            kind,
            categories: input.categories,
            series,
            title: input.title,
            legend_position: Some("b".to_string()),
            data_labels: false,
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        // A chart index names the chart's parts; reusing one would replace another chart.
        let chart_idx = pres.next_chart_index();
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.add_chart(
            &spec,
            Emu::inches(input.x_in),
            Emu::inches(input.y_in),
            Emu::inches(input.w_in),
            Emu::inches(input.h_in),
            chart_idx,
        ) {
            Ok(()) => success(
                "Added chart",
                json!({"slide": input.slide, "chart_type": input.chart_type}),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Set chart data",
        description = "Update the data (categories + series) of an existing chart. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_chart_data(
        &self,
        Parameters(input): Parameters<SetChartDataInput>,
    ) -> CallToolResult {
        let series: Vec<(String, Vec<f64>)> = input
            .series
            .iter()
            .map(|s| (s.name.clone(), s.values.clone()))
            .collect();
        let update = zavora_slide::ChartDataUpdate {
            categories: input.categories,
            series,
        };
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        match pres.update_chart_data(input.slide, input.shape_idx, &update) {
            Ok(()) => success(
                "Updated chart data",
                json!({"slide": input.slide, "shape_idx": input.shape_idx}),
            ),
            Err(e) => engine_error(e),
        }
    }

    // ─── Run tools ──────────────────────────────────────────────────────────

    #[tool(
        title = "Add text run",
        description = "Add a run (text span) to a paragraph in a shape's text frame. Appends to the end of the paragraph. Optional formatting: bold, italic, size_pt, font, color. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_run(&self, Parameters(input): Parameters<AddRunInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        if let Err(e) = slide.add_run(input.shape_idx, input.para_idx, &input.text) {
            return engine_error(e);
        }
        // Apply optional formatting to the newly-added run.
        let has_fmt = input.bold.is_some()
            || input.italic.is_some()
            || input.size_pt.is_some()
            || input.font.is_some()
            || input.color.is_some();
        if has_fmt {
            let run_count = slide
                .run_count(input.shape_idx, input.para_idx)
                .unwrap_or(0);
            if run_count > 0 {
                let fmt = zavora_slide::RunFormat {
                    bold: input.bold,
                    italic: input.italic,
                    size_pt: input.size_pt,
                    font: input.font.clone(),
                    color: input
                        .color
                        .as_ref()
                        .map(|c| c.trim_start_matches('#').to_string()),
                    underline: None,
                    strikethrough: None,
                    baseline: None,
                    lang: None,
                    underline_style: None,
                    theme_color: None,
                };
                if let Err(e) =
                    slide.format_run(input.shape_idx, input.para_idx, run_count - 1, &fmt)
                {
                    return error(
                        category::INVALID_INPUT,
                        format!("Added the run but could not format it: {e}"),
                        "Correct the formatting fields and call set_run_format on the new run.",
                    );
                }
            }
        }
        success(
            "Added run",
            json!({ "slide": input.slide, "shape_idx": input.shape_idx, "para_idx": input.para_idx }),
        )
    }

    #[tool(
        title = "Edit text run",
        description = "Edit (replace) the text content of an existing run in a paragraph. The run's formatting is preserved. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn edit_run(&self, Parameters(input): Parameters<EditRunInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.edit_run_text(input.shape_idx, input.para_idx, input.run_idx, &input.text) {
            Ok(()) => success(
                "Edited run",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "para_idx": input.para_idx, "run_idx": input.run_idx }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Delete text run",
        description = "Delete a run (or line break) by index from a paragraph. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn delete_run(&self, Parameters(input): Parameters<DeleteRunInput>) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.delete_run(input.shape_idx, input.para_idx, input.run_idx) {
            Ok(()) => success(
                "Deleted run",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "para_idx": input.para_idx, "run_idx": input.run_idx }),
            ),
            Err(e) => engine_error(e),
        }
    }

    #[tool(
        title = "Add line break",
        description = "Insert a line break (<a:br/>) into a paragraph. If `position` is omitted, appends to the end; otherwise inserts at the given run index. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn add_line_break(
        &self,
        Parameters(input): Parameters<AddLineBreakInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        match slide.add_line_break(input.shape_idx, input.para_idx, input.position) {
            Ok(()) => success(
                "Added line break",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "para_idx": input.para_idx }),
            ),
            Err(e) => engine_error(e),
        }
    }

    // ─── Run formatting ─────────────────────────────────────────────────────

    #[tool(
        title = "Format text run",
        description = "Set run formatting (character properties) on an existing run. Supports bold, italic, underline_style, size_pt, font, color (RGB hex), theme_color, strikethrough, baseline (superscript/subscript), and lang. All fields are optional; only specified ones are changed. Requires an opened deck.",
        output_schema = envelope_schema(),
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn set_run_format(
        &self,
        Parameters(input): Parameters<SetRunFormatInput>,
    ) -> CallToolResult {
        let mut store = self.store.write().await;
        let Some(pres) = store.get_mut(&input.handle) else {
            return unknown_handle(&input.handle);
        };
        let mut slide = match pres.slide_mut(input.slide) {
            Ok(s) => s,
            Err(e) => return engine_error(e),
        };
        // Parse theme_color string to SchemeColor enum.
        let theme_color = match &input.theme_color {
            Some(tc) => match SchemeColor::from_val(tc) {
                Some(sc) => Some(sc),
                None => {
                    return error(
                        category::INVALID_INPUT,
                        format!("Unknown theme_color '{tc}'"),
                        "Use dk1, dk2, lt1, lt2, accent1–accent6, hlink, or folHlink.",
                    );
                }
            },
            None => None,
        };
        // Convert baseline from percentage to thousandths of a percent (e.g. 30 → 30000).
        let baseline = input.baseline.map(|pct| pct * 1000);
        let fmt = zavora_slide::RunFormat {
            bold: input.bold,
            italic: input.italic,
            underline: None,
            underline_style: input.underline_style,
            size_pt: input.size_pt,
            font: input.font,
            color: input.color.map(|c| c.trim_start_matches('#').to_string()),
            theme_color,
            strikethrough: input.strikethrough,
            baseline,
            lang: input.lang,
        };
        match slide.format_run(input.shape_idx, input.para_idx, input.run_idx, &fmt) {
            Ok(()) => success(
                "Set run format",
                json!({ "slide": input.slide, "shape_idx": input.shape_idx, "para_idx": input.para_idx, "run_idx": input.run_idx }),
            ),
            Err(e) => engine_error(e),
        }
    }
}

/// Parse a bullet string into a `BulletKind`:
/// - "none" → `BulletKind::None`
/// - "autonum:<type>" → `BulletKind::AutoNum(type)`
/// - anything else → `BulletKind::Char(string)` (e.g. "•", "–")
fn parse_bullet_kind(s: &str) -> BulletKind {
    match s {
        "none" => BulletKind::None,
        _ if s.starts_with("autonum:") => BulletKind::AutoNum(
            s.strip_prefix("autonum:")
                .unwrap_or("arabicPeriod")
                .to_string(),
        ),
        _ => BulletKind::Char(s.to_string()),
    }
}

/// Parse a color string into a `ColorSpec`:
/// - Starts with '#' or is 6 hex digits → `ColorSpec::Rgb` (stripped of '#')
/// - Otherwise treated as a theme color name → `ColorSpec::Theme`
fn parse_color_spec(s: &str) -> zavora_slide_oxml::ColorSpec {
    let trimmed = s.trim_start_matches('#');
    // If it looks like a hex color (6 hex chars), treat as RGB.
    if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        zavora_slide_oxml::ColorSpec::Rgb(trimmed.to_string())
    } else {
        // Treat as a theme color reference.
        match SchemeColor::from_val(s) {
            Some(sc) => zavora_slide_oxml::ColorSpec::Theme(sc),
            None => {
                // Fallback: treat as RGB anyway (engine will handle the error).
                zavora_slide_oxml::ColorSpec::Rgb(trimmed.to_string())
            }
        }
    }
}

/// Decode a base64 string (standard or URL-safe) into bytes.
fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(s))
        .map_err(|e| format!("invalid base64: {e}"))
}

/// Accept a link target only when it is an http, https or mailto URL: a `file:`
/// or `javascript:` link in a shared deck runs on the machine of whoever clicks it.
fn check_link_url(url: &str) -> Result<(), CallToolResult> {
    let lower = url.trim().to_ascii_lowercase();
    let allowed = ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme) && lower.len() > scheme.len());
    if allowed && !url.chars().any(char::is_control) {
        Ok(())
    } else {
        Err(error(
            category::INVALID_INPUT,
            format!("'{url}' is not an http, https or mailto URL"),
            "Link to an http, https or mailto URL.",
        ))
    }
}

// ─── Resources ──────────────────────────────────────────────────────────────

const CATALOG_TTL_MS: u64 = 60 * 60 * 1_000;

/// The static catalogs: (uri, name, title, description).
const CATALOG: &[(&str, &str, &str, &str)] = &[
    (
        "slides://catalog/templates",
        "templates",
        "Deck templates",
        "Templates create_presentation accepts as format 'business:<id>'.",
    ),
    (
        "slides://catalog/palettes",
        "palettes",
        "Color palettes",
        "Palettes apply_layout_pattern accepts as palette_id.",
    ),
    (
        "slides://catalog/font-pairings",
        "font-pairings",
        "Font pairings",
        "Heading and body font pairs apply_layout_pattern accepts as font_pairing_id.",
    ),
];

fn catalog_json(name: &str) -> Option<Value> {
    Some(match name {
        "templates" => json!({ "templates": crate::templates::catalog() }),
        "palettes" => json!({
            "palettes": zavora_slide::palettes().iter().map(|p| json!({
                "id": p.id, "name": p.name, "tone": p.tone,
                "primary": p.primary, "secondary": p.secondary,
                "accent1": p.accent1, "accent2": p.accent2, "accent3": p.accent3,
                "accent4": p.accent4, "accent5": p.accent5, "accent6": p.accent6,
            })).collect::<Vec<_>>()
        }),
        "font-pairings" => json!({
            "font_pairings": zavora_slide::font_pairings().iter().map(|fp| json!({
                "id": fp.id, "name": fp.name, "heading": fp.heading, "body": fp.body,
            })).collect::<Vec<_>>()
        }),
        _ => return None,
    })
}

/// What a `slides://deck/...` URI names.
#[derive(Debug, PartialEq, Eq)]
enum DeckResource<'a> {
    OutlineMarkdown(&'a str),
    OutlineJson(&'a str),
    SlidePng(&'a str, usize),
}

fn parse_deck_uri(uri: &str) -> Option<DeckResource<'_>> {
    let rest = uri.strip_prefix("slides://deck/")?;
    let (handle, what) = rest.split_once('/')?;
    if handle.is_empty() {
        return None;
    }
    match what {
        "outline.md" => Some(DeckResource::OutlineMarkdown(handle)),
        "outline.json" => Some(DeckResource::OutlineJson(handle)),
        _ => {
            let index = what.strip_prefix("slides/")?.strip_suffix(".png")?;
            // Digits only: "+1" and " 1" parse as numbers but are not the URI the template names.
            if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(DeckResource::SlidePng(handle, index.parse().ok()?))
        }
    }
}

impl SlidesServer {
    async fn read_deck_resource(
        &self,
        uri: &str,
        resource: DeckResource<'_>,
    ) -> Result<rmcp::model::ResourceContents, ErrorData> {
        use base64::Engine;
        use rmcp::model::ResourceContents;

        let handle = match resource {
            DeckResource::OutlineMarkdown(h)
            | DeckResource::OutlineJson(h)
            | DeckResource::SlidePng(h, _) => h,
        };
        let mut store = self.store.write().await;
        let pres = store.get_mut(handle).ok_or_else(|| {
            ErrorData::resource_not_found(
                format!("no open presentation has handle '{handle}'"),
                None,
            )
        })?;
        Ok(match resource {
            DeckResource::OutlineMarkdown(_) => {
                ResourceContents::text(pres.to_markdown(), uri).with_mime_type("text/markdown")
            }
            DeckResource::OutlineJson(_) => {
                let outline = serde_json::to_string(&zavora_slide::to_outline(pres))
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                ResourceContents::text(outline, uri).with_mime_type("application/json")
            }
            DeckResource::SlidePng(_, index) => {
                let png = pres
                    .render_slide(index, RenderFormat::Png)
                    .map_err(|e| ErrorData::resource_not_found(e.to_string(), None))?;
                ResourceContents::blob(base64::engine::general_purpose::STANDARD.encode(png), uri)
                    .with_mime_type("image/png")
            }
        })
    }
}

// ─── Protocol handler ───────────────────────────────────────────────────────

impl ServerHandler for SlidesServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_tasks()
                .build(),
        )
        .with_server_info(
            Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
                .with_title("Slides")
                .with_description("Create, edit, review and export PowerPoint (.pptx) decks.")
                .with_website_url(env!("CARGO_PKG_REPOSITORY")),
        )
        .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tool_router.list_all())
            .with_ttl_ms(TOOLS_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tool_router.get(name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let client_supports_tasks = context
            .client_capabilities()
            .is_some_and(|capabilities| capabilities.supports_tasks());
        if !(client_supports_tasks && TASK_TOOLS.contains(&request.name.as_ref())) {
            return self
                .tool_router
                .call(ToolCallContext::new(self, request, context))
                .await;
        }
        let server = self.clone();
        let options = TaskOptions::new()
            .with_ttl_ms(TASK_TTL_MS)
            .with_poll_interval_ms(250)
            .with_status_message(format!("Running {}", request.name));
        let task = self.tasks.spawn(options, move |task_context| {
            Box::pin(async move {
                let call = server
                    .tool_router
                    .call(ToolCallContext::new(&server, request, context));
                tokio::select! {
                    _ = task_context.cancelled() => Err(TaskExit::Cancelled),
                    result = call => match result {
                        Ok(CallToolResponse::Complete(result)) => Ok(result),
                        Ok(_) => Err(TaskExit::Error(ErrorData::internal_error(
                            "a task tool returned a nested task or an input request",
                            None,
                        ))),
                        Err(error) => Err(TaskExit::Error(error)),
                    }
                }
            })
        });
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        Ok(GetTaskResult::new(self.tasks.get_task(&request.task_id)?))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.tasks
            .update_task(&request.task_id, request.input_responses)
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.tasks.cancel_task(&request.task_id)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let resources = CATALOG
            .iter()
            .map(|(uri, name, title, description)| {
                rmcp::model::Resource::new(*uri, *name)
                    .with_title(*title)
                    .with_description(*description)
                    .with_mime_type("application/json")
            })
            .collect();
        Ok(ListResourcesResult::with_all_items(resources)
            .with_ttl_ms(CATALOG_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        use rmcp::model::ResourceTemplate;
        let templates = vec![
            ResourceTemplate::new("slides://deck/{handle}/outline.md", "deck-outline-markdown")
                .with_title("Deck outline (Markdown)")
                .with_description("Titles, bullets and notes of an open deck, as Markdown.")
                .with_mime_type("text/markdown"),
            ResourceTemplate::new("slides://deck/{handle}/outline.json", "deck-outline-json")
                .with_title("Deck outline (JSON)")
                .with_description(
                    "The structured outline of an open deck: titles, paragraphs with levels, \
                     tables as grids, alt text and notes.",
                )
                .with_mime_type("application/json"),
            ResourceTemplate::new("slides://deck/{handle}/slides/{index}.png", "slide-preview")
                .with_title("Slide preview")
                .with_description("A PNG render of the slide at a zero-based index.")
                .with_mime_type("image/png"),
        ];
        Ok(ListResourceTemplatesResult::with_all_items(templates)
            .with_ttl_ms(CATALOG_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        use rmcp::model::{ReadResourceResult, ResourceContents};

        let uri = request.uri.as_str();
        if let Some((_, name, _, _)) = CATALOG.iter().find(|(known, ..)| *known == uri) {
            let body = catalog_json(name)
                .ok_or_else(|| ErrorData::internal_error("catalog entry without data", None))?;
            return Ok(ReadResourceResult::new(vec![ResourceContents::text(
                body.to_string(),
                uri,
            )
            .with_mime_type("application/json")])
            .with_ttl_ms(CATALOG_TTL_MS)
            .with_cache_scope(CacheScope::Public)
            .into());
        }
        let resource = parse_deck_uri(uri).ok_or_else(|| {
            ErrorData::resource_not_found(format!("unknown resource '{uri}'"), None)
        })?;
        let contents = self.read_deck_resource(uri, resource).await?;
        // A deck changes with every edit and belongs to whoever holds the handle.
        Ok(ReadResourceResult::new(vec![contents])
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Private)
            .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deck_uris_parse_only_in_their_template_shape() {
        assert_eq!(
            parse_deck_uri("slides://deck/abc/outline.md"),
            Some(DeckResource::OutlineMarkdown("abc"))
        );
        assert_eq!(
            parse_deck_uri("slides://deck/abc/slides/12.png"),
            Some(DeckResource::SlidePng("abc", 12))
        );
        for bad in [
            "slides://deck//outline.md",
            "slides://deck/abc/slides/+1.png",
            "slides://deck/abc/slides/.png",
            "slides://deck/abc/other",
            "file:///etc/passwd",
        ] {
            assert_eq!(parse_deck_uri(bad), None, "{bad}");
        }
    }

    #[test]
    fn links_must_be_web_or_mail() {
        for good in [
            "https://example.com",
            "http://example.com/x",
            "mailto:a@b.c",
        ] {
            assert!(check_link_url(good).is_ok(), "{good}");
        }
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
            "ftp://example.com",
            "https://example.com/\nx",
        ] {
            assert!(check_link_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_tool_declares_annotations_a_title_and_the_envelope_schema() {
        let tools = SlidesServer::tool_router().list_all();
        assert_eq!(tools.len(), 71);
        for tool in &tools {
            let annotations = tool.annotations.as_ref().unwrap_or_else(|| {
                panic!("{} has no annotations", tool.name);
            });
            assert!(annotations.read_only_hint.is_some(), "{}", tool.name);
            assert_eq!(annotations.open_world_hint, Some(false), "{}", tool.name);
            assert!(tool.title.is_some(), "{}", tool.name);
            assert_eq!(
                tool.output_schema.as_deref(),
                Some(&*envelope_schema()),
                "{}",
                tool.name
            );
        }
    }
}
