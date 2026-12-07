//! Every editing tool works on a deck that was created and never saved, the same as on an
//! opened one — the 36 tools that used to answer "requires an opened slide" included — and the
//! saved result is a package PowerPoint opens without repair, reading back what was written.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

struct Server {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next_id: i64,
}

impl Server {
    fn start(allowed: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_slides-mcp-server"))
            .env("SLIDES_MCP_ALLOWED_DIRS", allowed)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn server");
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut s = Server {
            child,
            stdin,
            out,
            next_id: 1,
        };
        s.request(
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},
                   "clientInfo":{"name":"t","version":"1"}}),
        );
        writeln!(
            s.stdin,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        s
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            self.out.read_line(&mut line).unwrap();
            let m: Value = serde_json::from_str(line.trim()).unwrap();
            if m.get("id") == Some(&json!(id)) {
                return m;
            }
        }
    }

    /// Call a tool and return its envelope (`status`, `data`, ...).
    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let m = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        m["result"]["structuredContent"].clone()
    }

    /// Call a tool that must succeed; return its `data`.
    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments.clone());
        assert_eq!(
            result["status"], "success",
            "{name} {arguments} failed: {result}"
        );
        result["data"].clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("slides-newdeck-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(std::fs::canonicalize(dir).unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn resolve(base: &str, target: &str) -> String {
    let dir = base.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let mut segs: Vec<&str> = Vec::new();
    for s in dir.split('/').chain(target.split('/')) {
        match s {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            other => segs.push(other),
        }
    }
    format!("/{}", segs.join("/"))
}

/// The checks behind PowerPoint's repair prompt: content types, relationship targets, and the
/// relationship ids each part names.
fn assert_package_valid(bytes: &[u8]) {
    let pkg = zavora_slide_opc::OpcPackage::from_reader(Cursor::new(bytes)).unwrap();
    for name in pkg.part_names() {
        assert!(
            pkg.content_types.content_type_for(name).is_some(),
            "part {name} has no content type"
        );
    }
    for (part, rels) in &pkg.part_rels {
        let ids: HashSet<&str> = rels.items.iter().map(|r| r.id.as_str()).collect();
        for rel in &rels.items {
            if rel.target_mode.as_deref() != Some("External") {
                assert!(
                    pkg.get_part(&resolve(part, &rel.target)).is_some(),
                    "{part}: {} -> {} missing",
                    rel.id,
                    rel.target
                );
            }
        }
        let xml = String::from_utf8_lossy(pkg.get_part(part).unwrap_or_default()).into_owned();
        for attr in ["r:id=\"", "r:embed=\""] {
            for piece in xml.split(attr).skip(1) {
                let id = &piece[..piece.find('"').unwrap()];
                assert!(ids.contains(id), "{part} names {id}, not in its .rels");
            }
        }
    }
}

#[test]
fn every_editing_tool_works_on_a_new_deck() {
    let dir = Scratch::new("all");
    std::fs::write(dir.0.join("photo.jpg"), include_bytes!("fixtures/tiny.jpg")).unwrap();
    std::fs::write(dir.0.join("logo.png"), include_bytes!("fixtures/tiny.png")).unwrap();
    let mut s = Server::start(&dir.0);

    let h = s.ok("create_presentation", json!({}))["handle"]
        .as_str()
        .unwrap()
        .to_string();
    s.ok("add_slide", json!({"handle": h, "layout": "title_content"}));
    s.ok("add_slide", json!({"handle": h, "layout": "blank"}));
    s.ok(
        "set_title",
        json!({"handle": h, "slide": 0, "text": "Plan"}),
    );
    s.ok(
        "add_bullets",
        json!({"handle": h, "slide": 0, "items": [{"text": "one"}, {"text": "two", "level": 1}]}),
    );
    let text = s.ok(
        "add_text_box",
        json!({"handle": h, "slide": 0, "text": "box", "x_in": 1, "y_in": 5, "w_in": 4, "h_in": 1}),
    )["shape_idx"]
        .as_u64()
        .unwrap();
    let table = s.ok(
        "add_table",
        json!({"handle": h, "slide": 0, "rows": 2, "cols": 2, "x_in": 6, "y_in": 1, "w_in": 4, "h_in": 2}),
    );
    let table_idx = table["shape_idx"].as_u64().unwrap();
    s.ok(
        "set_table_cell",
        json!({"handle": h, "slide": 0, "table": table["table"], "row": 0, "col": 0, "text": "H"}),
    );
    let picture = s.ok(
        "add_image",
        json!({"handle": h, "slide": 0, "image_path": "photo.jpg", "x_in": 10, "y_in": 4, "w_in": 2, "h_in": 2}),
    )["shape_idx"]
        .as_u64()
        .unwrap();
    let chart = s.ok(
        "add_chart",
        json!({"handle": h, "slide": 1, "chart_type": "column", "categories": ["Q1", "Q2"],
               "series": [{"name": "Rev", "values": [1, 2]}], "x_in": 1, "y_in": 1, "w_in": 6, "h_in": 4}),
    )["shape_idx"]
        .as_u64()
        .unwrap();
    assert_eq!((text, table_idx, picture), (2, 3, 4));

    // The 36 tools, in the order the practical test listed them refusing a new deck.
    let calls: Vec<(&str, Value)> = vec![
        ("format_text", json!({"placeholder": "title", "bold": true})),
        ("add_paragraph", json!({"shape_idx": 1, "text": "three"})),
        ("delete_paragraph", json!({"shape_idx": 1, "para_idx": 2})),
        (
            "move_paragraph",
            json!({"shape_idx": 1, "from": 0, "to": 1}),
        ),
        (
            "set_paragraph_format",
            json!({"shape_idx": 1, "para_idx": 0, "alignment": "l", "level": 0, "space_before_pt": 6, "space_after_pt": 6, "line_spacing_pct": 110, "bullet": "–"}),
        ),
        (
            "set_autofit",
            json!({"shape_idx": text, "autofit": "shrink", "font_scale_pct": 90}),
        ),
        (
            "set_shape_geometry",
            json!({"shape_idx": text, "left_in": 1, "top_in": 5.5, "width_in": 4, "height_in": 1}),
        ),
        (
            "add_autoshape",
            json!({"preset": "star5", "x_in": 9, "y_in": 1, "w_in": 1.5, "h_in": 1.5}),
        ),
        (
            "add_connector",
            json!({"connector_type": "elbow", "x_in": 1, "y_in": 4, "w_in": 2, "h_in": 1}),
        ),
        (
            "add_freeform",
            json!({"points": [{"x": 0, "y": 0}, {"x": 100, "y": 0}, {"x": 50, "y": 100}], "x_in": 11, "y_in": 1, "w_in": 1, "h_in": 1}),
        ),
        (
            "set_shape_fill",
            json!({"shape_idx": 5, "fill_type": "solid", "color": "#FFC000"}),
        ),
        (
            "set_shape_line",
            json!({"shape_idx": 5, "line_type": "styled", "color": "accent2", "width_pt": 2, "dash": "dash"}),
        ),
        ("reorder_shape", json!({"from": 7, "to": 0})),
        ("delete_shape", json!({"shape_idx": 0})),
        (
            "table_add_row",
            json!({"shape_idx": table_idx, "height_in": 0.5}),
        ),
        (
            "table_add_column",
            json!({"shape_idx": table_idx, "width_in": 1}),
        ),
        (
            "merge_cells",
            json!({"shape_idx": table_idx, "row1": 1, "col1": 0, "row2": 1, "col2": 1}),
        ),
        (
            "split_cell",
            json!({"shape_idx": table_idx, "row": 1, "col": 0}),
        ),
        (
            "set_table_sizing",
            json!({"shape_idx": table_idx, "dimension": "column", "index": 0, "size_in": 2}),
        ),
        (
            "set_cell_text",
            json!({"shape_idx": table_idx, "row": 1, "col": 1, "text": "v"}),
        ),
        (
            "set_cell_style",
            json!({"shape_idx": table_idx, "row": 0, "col": 0, "fill": "#DDEBF7"}),
        ),
        (
            "table_remove_row",
            json!({"shape_idx": table_idx, "row_idx": 2}),
        ),
        (
            "table_remove_column",
            json!({"shape_idx": table_idx, "col_idx": 2}),
        ),
        (
            "set_image_crop",
            json!({"shape_idx": picture, "left_pct": 10, "top_pct": 0, "right_pct": 10, "bottom_pct": 0}),
        ),
        (
            "set_image_rotation",
            json!({"shape_idx": picture, "rotation_deg": 10}),
        ),
        (
            "add_run",
            json!({"shape_idx": text, "para_idx": 0, "text": " more", "bold": true}),
        ),
        (
            "edit_run",
            json!({"shape_idx": text, "para_idx": 0, "run_idx": 1, "text": " extra"}),
        ),
        ("add_line_break", json!({"shape_idx": text, "para_idx": 0})),
        (
            "add_run",
            json!({"shape_idx": text, "para_idx": 0, "text": "tail"}),
        ),
        (
            "delete_run",
            json!({"shape_idx": text, "para_idx": 0, "run_idx": 3}),
        ),
        (
            "set_run_format",
            json!({"shape_idx": text, "para_idx": 0, "run_idx": 0, "italic": true, "color": "#C00000", "underline_style": "sng", "strikethrough": "none", "baseline": 0, "lang": "en-GB"}),
        ),
        (
            "set_hyperlink",
            json!({"shape_idx": text, "para_idx": 0, "run_idx": 0, "url": "https://example.com"}),
        ),
        (
            "set_click_action",
            json!({"shape_idx": 6, "action_type": "jump", "target": "1"}),
        ),
        (
            "set_footer",
            json!({"text": "Confidential", "visible": true}),
        ),
        ("inspect_slide", json!({})),
        ("check_contrast", json!({})),
    ];
    assert_eq!(calls.len(), 36);
    for (name, mut args) in calls {
        args["handle"] = json!(h);
        args["slide"] = json!(0);
        s.ok(name, args);
    }
    s.ok(
        "set_chart_data",
        json!({"handle": h, "slide": 1, "shape_idx": chart, "categories": ["A", "B", "C"],
               "series": [{"name": "Rev", "values": [3, 1, 2]}]}),
    );

    // Read back before saving: what was written, at the indices the tools took.
    let read = s.ok("read_slide", json!({"handle": h, "slide": 0}));
    let shapes = read["shapes"].as_array().unwrap();
    let kinds: Vec<&str> = shapes.iter().map(|s| s["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "title",
            "body",
            "textbox",
            "table",
            "picture",
            "shape",
            "connector",
            "ftr"
        ],
        "{read}"
    );
    for (i, shape) in shapes.iter().enumerate() {
        assert_eq!(shape["shape_idx"], json!(i));
    }
    assert_eq!(shapes[0]["text"], "Plan");
    assert_eq!(shapes[1]["text"], "two\none");
    assert_eq!(shapes[2]["text"], "box extra\n");
    assert_eq!(
        shapes[2]["paragraphs"][0]["runs"],
        json!(["box", " extra", "\n"])
    );
    assert_eq!(shapes[7]["text"], "Confidential");

    let saved = s.ok(
        "save_presentation",
        json!({"handle": h, "output_path": "new-deck.pptx"}),
    );
    let bytes = std::fs::read(saved["output_path"].as_str().unwrap()).unwrap();
    assert_package_valid(&bytes);

    // Reopened, the deck reads back the same.
    let reopened = s.ok("open_presentation", json!({"file_path": "new-deck.pptx"}))["handle"]
        .as_str()
        .unwrap()
        .to_string();
    let again = s.ok("read_slide", json!({"handle": reopened, "slide": 0}));
    assert_eq!(again["shapes"], read["shapes"]);
    let outline = s.ok("extract_outline", json!({"handle": reopened}));
    let chart = outline["slides"][1]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "Chart")
        .cloned()
        .unwrap();
    assert_eq!(chart["categories"], json!(["A", "B", "C"]));
    assert_eq!(chart["series"][0]["values"], json!([3.0, 1.0, 2.0]));
}

#[test]
fn a_tool_that_cannot_apply_says_why() {
    let dir = Scratch::new("why");
    std::fs::write(dir.0.join("logo.png"), include_bytes!("fixtures/tiny.png")).unwrap();
    let mut s = Server::start(&dir.0);
    let h = s.ok("create_presentation", json!({}))["handle"]
        .as_str()
        .unwrap()
        .to_string();
    s.ok("add_slide", json!({"handle": h, "layout": "blank"}));
    s.ok(
        "add_image",
        json!({"handle": h, "slide": 0, "image_path": "logo.png", "x_in": 1, "y_in": 1, "w_in": 1, "h_in": 1}),
    );
    let refused = s.call(
        "add_paragraph",
        json!({"handle": h, "slide": 0, "shape_idx": 0, "text": "x"}),
    );
    assert_eq!(refused["category"], "invalid_input", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("is a picture and has no text frame"),
        "{refused}"
    );
    assert!(
        refused["suggestion"]
            .as_str()
            .unwrap()
            .contains("read_slide"),
        "{refused}"
    );
    let missing = s.call(
        "set_shape_fill",
        json!({"handle": h, "slide": 0, "shape_idx": 9, "fill_type": "none"}),
    );
    assert!(
        missing["suggestion"]
            .as_str()
            .unwrap()
            .contains("read_slide"),
        "{missing}"
    );
    let bad_colour = s.call(
        "set_shape_fill",
        json!({"handle": h, "slide": 0, "shape_idx": 0, "fill_type": "solid", "color": "\"><x"}),
    );
    assert_eq!(bad_colour["category"], "invalid_input", "{bad_colour}");
    let no_slide = s.call("set_title", json!({"handle": h, "slide": 4, "text": "x"}));
    assert!(
        no_slide["message"]
            .as_str()
            .unwrap()
            .contains("the deck has 1 slide"),
        "{no_slide}"
    );
}
