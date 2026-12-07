//! The packaged binary over stdio, spoken to as a client does: the legacy
//! `initialize` handshake and the stateless MCP 2026-07-28 flow, the tool list's
//! annotations and schemas, reads and writes inside the allowed directory,
//! refusals outside it, error results and resources.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

const PROTOCOL_2026: &str = "2026-07-28";

struct Server {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next_id: i64,
    /// `_meta` sent with every request; empty for a legacy session.
    meta: Option<Value>,
}

impl Server {
    fn spawn(allowed: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_slides-mcp-server"))
            .env("SLIDES_MCP_ALLOWED_DIRS", allowed)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn server");
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Server {
            child,
            stdin,
            out,
            next_id: 1,
            meta: None,
        }
    }

    /// A session opened with the legacy handshake; returns the initialize result.
    fn legacy(allowed: &Path) -> (Self, Value) {
        let mut server = Self::spawn(allowed);
        let init = server.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "stdio-test", "version": "1" }
            }),
        );
        server.notify("notifications/initialized");
        (server, init["result"].clone())
    }

    /// A stateless 2026-07-28 client: no handshake, identity on every request.
    fn stateless(allowed: &Path) -> Self {
        let mut server = Self::spawn(allowed);
        server.meta = Some(json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_2026,
            "io.modelcontextprotocol/clientInfo": { "name": "stdio-test", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {}
        }));
        server
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str) {
        self.send(json!({ "jsonrpc": "2.0", "method": method }));
    }

    /// Send a request and return the whole response message.
    fn request(&mut self, method: &str, mut params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        if let Some(meta) = &self.meta {
            params["_meta"] = meta.clone();
        }
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                self.out.read_line(&mut line).unwrap() > 0,
                "server closed stdout"
            );
            let message: Value = serde_json::from_str(line.trim()).unwrap();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    /// Call a tool and return its result (not the JSON-RPC envelope).
    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(
            response.get("error").is_none(),
            "{name} failed at the protocol level: {response}"
        );
        response["result"].clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A directory of its own, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "slides-stdio-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(std::fs::canonicalize(dir).unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn structured(result: &Value) -> &Value {
    &result["structuredContent"]
}

fn assert_ok(result: &Value) -> &Value {
    assert_eq!(result["isError"], json!(false), "{result}");
    assert_eq!(structured(result)["status"], "success", "{result}");
    // The text block carries the same envelope for clients that read only content.
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&text, structured(result));
    &structured(result)["data"]
}

fn assert_tool_error<'a>(result: &'a Value, category: &str) -> &'a Value {
    assert_eq!(result["isError"], json!(true), "{result}");
    assert_eq!(structured(result)["status"], "error", "{result}");
    assert_eq!(structured(result)["category"], category, "{result}");
    structured(result)
}

#[test]
fn legacy_initialize_identifies_the_server_and_lists_annotated_tools() {
    let dir = Scratch::new("init");
    let (mut server, init) = Server::legacy(&dir.0);

    assert_eq!(init["serverInfo"]["name"], "slides-mcp-server");
    assert_eq!(init["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(init["serverInfo"]["title"], "Slides");
    assert!(init["capabilities"]["tools"].is_object(), "{init}");
    assert!(init["capabilities"]["resources"].is_object(), "{init}");
    assert!(init["instructions"].as_str().unwrap().contains("allowed"));

    let listed = server.request("tools/list", json!({}))["result"].clone();
    let tools = listed["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 71);
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "tools/list is in a deterministic order");

    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(tool["title"].is_string(), "{name} has a title");
        assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
        assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
        assert_eq!(
            tool["outputSchema"]["required"],
            json!(["status", "message"]),
            "{name}"
        );
        let hints = &tool["annotations"];
        assert!(hints["readOnlyHint"].is_boolean(), "{name}: {hints}");
        assert_eq!(hints["openWorldHint"], json!(false), "{name}");
    }

    let hints = |name: &str| -> Value {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("no {name}"))["annotations"]
            .clone()
    };
    assert_eq!(hints("read_slide")["readOnlyHint"], json!(true));
    assert_eq!(hints("save_presentation")["readOnlyHint"], json!(false));
    assert_eq!(hints("save_presentation")["destructiveHint"], json!(true));
    assert_eq!(hints("delete_slide")["destructiveHint"], json!(true));
    assert_eq!(hints("delete_slide")["idempotentHint"], json!(false));
    assert_eq!(hints("add_slide")["destructiveHint"], json!(false));
    assert_eq!(hints("set_title")["idempotentHint"], json!(true));

    let save_schema = &tools
        .iter()
        .find(|t| t["name"] == "save_presentation")
        .unwrap()["inputSchema"];
    assert!(
        save_schema["properties"]["overwrite"].is_object(),
        "{save_schema}"
    );
}

#[test]
fn stateless_requests_write_read_and_refuse_inside_the_allowed_directory() {
    let dir = Scratch::new("flow");
    let outside = Scratch::new("outside");
    let mut server = Server::stateless(&dir.0);

    let discovered = server.request("server/discover", json!({}))["result"].clone();
    assert!(
        discovered["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!(PROTOCOL_2026)),
        "{discovered}"
    );
    // 2026-07-28 identifies the server in each result's _meta.
    assert_eq!(
        discovered["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "slides-mcp-server"
    );
    assert!(
        discovered["capabilities"]["extensions"]["io.modelcontextprotocol/tasks"].is_object(),
        "{discovered}"
    );

    let listed = server.request("tools/list", json!({}))["result"].clone();
    assert_eq!(listed["resultType"], "complete");
    assert_eq!(listed["ttlMs"], 3_600_000);
    assert_eq!(listed["cacheScope"], "public");

    // Write: build a deck and save it inside the allowed directory.
    let created = server.call("create_presentation", json!({}));
    let handle = assert_ok(&created)["handle"].as_str().unwrap().to_string();
    assert_ok(&server.call("add_slide", json!({ "handle": handle, "layout": "title" })));
    assert_ok(&server.call(
        "set_title",
        json!({ "handle": handle, "slide": 0, "text": "Quarterly review" }),
    ));
    // A JPEG and a footer on a deck that was never saved: the picture's part needs a content
    // type (a .jpg with only a jpeg default made PowerPoint repair the file), and the footer
    // needs a placeholder the new deck did not have.
    std::fs::write(dir.0.join("photo.jpg"), include_bytes!("fixtures/tiny.jpg")).unwrap();
    let picture = server.call(
        "add_image",
        json!({ "handle": handle, "slide": 0, "image_path": "photo.jpg",
                "x_in": 1, "y_in": 1, "w_in": 2, "h_in": 2 }),
    );
    assert_eq!(assert_ok(&picture)["shape_idx"], json!(1));
    assert_ok(&server.call(
        "set_footer",
        json!({ "handle": handle, "slide": 0, "text": "Draft" }),
    ));
    let read = server.call("read_slide", json!({ "handle": handle, "slide": 0 }));
    let kinds: Vec<Value> = assert_ok(&read)["shapes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|shape| shape["kind"].clone())
        .collect();
    assert_eq!(kinds, [json!("title"), json!("picture"), json!("ftr")]);
    let saved = server.call(
        "save_presentation",
        json!({ "handle": handle, "output_path": "review.pptx" }),
    );
    let saved_path = PathBuf::from(assert_ok(&saved)["output_path"].as_str().unwrap());
    assert_eq!(
        saved_path,
        dir.0.join("review.pptx"),
        "relative to the allowed dir"
    );
    let first_bytes = std::fs::read(&saved_path).unwrap();
    let package =
        zavora_slide_opc::OpcPackage::from_reader(std::io::Cursor::new(first_bytes.clone()))
            .unwrap();
    for part in package.part_names() {
        assert!(
            package.content_types.content_type_for(part).is_some(),
            "{part} has no content type"
        );
    }
    let jpeg = package
        .part_names()
        .find(|part| part.starts_with("/ppt/media/"))
        .expect("the picture's media part");
    assert_eq!(
        package.content_types.content_type_for(jpeg),
        Some("image/jpeg")
    );

    // The deck's own last save is replaced without overwrite, and says so.
    let again = server.call(
        "save_presentation",
        json!({ "handle": handle, "output_path": "review.pptx" }),
    );
    assert_eq!(assert_ok(&again)["replaced_existing"], json!(true));
    let first_bytes = std::fs::read(&saved_path).unwrap();

    // Refusals: a file this handle neither opened nor wrote, the same file from another handle,
    // a path outside, a wrong extension.
    std::fs::write(dir.0.join("someone-else.pptx"), b"theirs").unwrap();
    let foreign_file = server.call(
        "save_presentation",
        json!({ "handle": handle, "output_path": "someone-else.pptx" }),
    );
    let refused = assert_tool_error(&foreign_file, "already_exists");
    assert!(
        refused["suggestion"]
            .as_str()
            .unwrap()
            .contains("overwrite: true"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read(dir.0.join("someone-else.pptx")).unwrap(),
        b"theirs"
    );
    let other = server.call("create_presentation", json!({}));
    let other = assert_ok(&other)["handle"].as_str().unwrap().to_string();
    let clobber = server.call(
        "save_presentation",
        json!({ "handle": other, "output_path": "review.pptx" }),
    );
    assert_tool_error(&clobber, "already_exists");
    assert_eq!(std::fs::read(&saved_path).unwrap(), first_bytes);
    let escaped = server.call(
        "save_presentation",
        json!({ "handle": handle, "output_path": outside.0.join("stolen.pptx") }),
    );
    assert_tool_error(&escaped, "access_denied");
    assert!(!outside.0.join("stolen.pptx").exists());
    let dotdot = server.call(
        "save_pdf",
        json!({ "handle": handle, "output_path": "../escape.pdf" }),
    );
    assert_tool_error(&dotdot, "access_denied");
    let wrong = server.call(
        "save_presentation",
        json!({ "handle": handle, "output_path": "review.txt" }),
    );
    assert_tool_error(&wrong, "invalid_input");
    assert_ok(&server.call(
        "save_presentation",
        json!({ "handle": handle, "output_path": "review.pptx", "overwrite": true }),
    ));

    // Read: open the saved deck and read it back.
    let opened = server.call("open_presentation", json!({ "file_path": "review.pptx" }));
    let reopened = assert_ok(&opened)["handle"].as_str().unwrap().to_string();
    let slide = server.call("read_slide", json!({ "handle": reopened, "slide": 0 }));
    assert!(
        assert_ok(&slide).to_string().contains("Quarterly review"),
        "{slide}"
    );
    std::fs::write(outside.0.join("secret.pptx"), &first_bytes).unwrap();
    let foreign = server.call(
        "open_presentation",
        json!({ "file_path": outside.0.join("secret.pptx") }),
    );
    assert_tool_error(&foreign, "access_denied");

    // A preview comes back inline as image content.
    let preview = server.call("render_slide", json!({ "handle": reopened, "slide": 0 }));
    assert_ok(&preview);
    let image = &preview["content"][1];
    assert_eq!(image["type"], "image", "{preview}");
    assert_eq!(image["mimeType"], "image/png");
    assert!(image["data"].as_str().unwrap().len() > 100);

    // Errors: a tool failure is a result with isError; an unknown tool is a protocol error.
    let missing = server.call(
        "read_slide",
        json!({ "handle": "no-such-handle", "slide": 0 }),
    );
    assert_tool_error(&missing, "not_found");
    let out_of_range = server.call("read_slide", json!({ "handle": reopened, "slide": 99 }));
    assert_tool_error(&out_of_range, "not_found");
    let bad_link = server.call(
        "set_hyperlink",
        json!({
            "handle": reopened, "slide": 0, "shape_idx": 0, "para_idx": 0, "run_idx": 0,
            "url": "file:///etc/passwd"
        }),
    );
    assert_tool_error(&bad_link, "invalid_input");
    let unknown = server.request(
        "tools/call",
        json!({ "name": "no_such_tool", "arguments": {} }),
    );
    assert!(unknown["error"].is_object(), "{unknown}");
}

#[test]
fn resources_expose_catalogs_and_open_decks() {
    let dir = Scratch::new("resources");
    let mut server = Server::stateless(&dir.0);

    let listed = server.request("resources/list", json!({}))["result"].clone();
    let uris: Vec<&str> = listed["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    assert_eq!(
        uris,
        [
            "slides://catalog/templates",
            "slides://catalog/palettes",
            "slides://catalog/font-pairings"
        ]
    );
    let templates = server.request("resources/templates/list", json!({}))["result"].clone();
    assert_eq!(templates["resourceTemplates"].as_array().unwrap().len(), 3);

    let palettes = server.request(
        "resources/read",
        json!({ "uri": "slides://catalog/palettes" }),
    )["result"]
        .clone();
    let body: Value =
        serde_json::from_str(palettes["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert!(!body["palettes"].as_array().unwrap().is_empty());

    let created = server.call("create_presentation", json!({}));
    let handle = assert_ok(&created)["handle"].as_str().unwrap().to_string();
    assert_ok(&server.call("add_slide", json!({ "handle": handle, "layout": "title" })));
    assert_ok(&server.call(
        "set_title",
        json!({ "handle": handle, "slide": 0, "text": "Launch plan" }),
    ));

    let outline = server.request(
        "resources/read",
        json!({ "uri": format!("slides://deck/{handle}/outline.md") }),
    )["result"]
        .clone();
    assert_eq!(outline["contents"][0]["mimeType"], "text/markdown");
    assert!(outline["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Launch plan"));
    assert_eq!(outline["cacheScope"], "private");

    let preview = server.request(
        "resources/read",
        json!({ "uri": format!("slides://deck/{handle}/slides/0.png") }),
    )["result"]
        .clone();
    assert_eq!(preview["contents"][0]["mimeType"], "image/png");
    assert!(preview["contents"][0]["blob"].as_str().unwrap().len() > 100);

    let unknown = server.request(
        "resources/read",
        json!({ "uri": "slides://deck/no-such-handle/outline.md" }),
    );
    assert!(unknown["error"].is_object(), "{unknown}");
}

/// The relationship `r_id` names in a part's `.rels`, read from a saved package.
fn relationship(package: &[u8], rels_part: &str, r_id: &str) -> Option<(String, String)> {
    let pkg = zavora_slide_opc::OpcPackage::from_reader(std::io::Cursor::new(package)).unwrap();
    let rel = pkg.get_part_rels(rels_part)?.get_by_id(r_id)?;
    Some((
        rel.target.clone(),
        rel.target_mode.clone().unwrap_or_default(),
    ))
}

#[test]
fn links_images_and_charts_are_written_whole() {
    let dir = Scratch::new("links");
    let outside = Scratch::new("links-outside");
    let mut server = Server::stateless(&dir.0);

    // A deck with two slides, saved and reopened so its slides have a DOM to link from.
    let created = server.call("create_presentation", json!({}));
    let handle = assert_ok(&created)["handle"].as_str().unwrap().to_string();
    for title in ["One", "Two"] {
        assert_ok(&server.call("add_slide", json!({ "handle": handle, "layout": "title" })));
        let last = assert_ok(&server.call("describe_presentation", json!({ "handle": handle })))
            ["slide_count"]
            .as_u64()
            .unwrap()
            - 1;
        assert_ok(&server.call(
            "set_title",
            json!({ "handle": handle, "slide": last, "text": title }),
        ));
    }
    assert_ok(&server.call(
        "save_presentation",
        json!({ "handle": handle, "output_path": "base.pptx" }),
    ));
    let opened = server.call("open_presentation", json!({ "file_path": "base.pptx" }));
    let deck = assert_ok(&opened)["handle"].as_str().unwrap().to_string();

    assert_ok(&server.call(
        "set_hyperlink",
        json!({
            "handle": deck, "slide": 0, "shape_idx": 0, "para_idx": 0, "run_idx": 0,
            "url": "https://example.com/deck"
        }),
    ));
    assert_ok(&server.call(
        "set_click_action",
        json!({ "handle": deck, "slide": 1, "shape_idx": 0, "action_type": "jump", "target": "0" }),
    ));
    assert_tool_error(
        &server.call(
            "set_click_action",
            json!({
                "handle": deck, "slide": 1, "shape_idx": 0, "action_type": "url",
                "target": "javascript:alert(1)"
            }),
        ),
        "invalid_input",
    );
    assert_ok(&server.call(
        "save_presentation",
        json!({ "handle": deck, "output_path": "linked.pptx" }),
    ));
    let linked = std::fs::read(dir.0.join("linked.pptx")).unwrap();
    let pkg = zavora_slide_opc::OpcPackage::from_reader(std::io::Cursor::new(&linked)).unwrap();
    let rid_in = |part: &str| -> String {
        let xml = String::from_utf8(pkg.get_part(part).unwrap().to_vec()).unwrap();
        let at = xml.find("<a:hlinkClick r:id=\"").expect("a link") + 20;
        xml[at..at + xml[at..].find('"').unwrap()].to_string()
    };
    let run_link = rid_in("/ppt/slides/slide1.xml");
    assert_eq!(
        relationship(&linked, "/ppt/slides/slide1.xml", &run_link),
        Some(("https://example.com/deck".into(), "External".into())),
        "the run's link resolves to its URL"
    );
    let jump = rid_in("/ppt/slides/slide2.xml");
    assert_eq!(
        relationship(&linked, "/ppt/slides/slide2.xml", &jump),
        Some(("slide1.xml".into(), String::new())),
        "the jump resolves to the first slide"
    );

    // Images: only real pictures, only from inside the allowed directory.
    std::fs::write(
        dir.0.join("key.png"),
        b"-----BEGIN OPENSSH PRIVATE KEY-----",
    )
    .unwrap();
    assert_tool_error(
        &server.call(
            "add_image",
            json!({
                "handle": handle, "slide": 0, "image_path": "key.png",
                "x_in": 0.0, "y_in": 0.0, "w_in": 1.0, "h_in": 1.0
            }),
        ),
        "invalid_input",
    );
    std::fs::write(outside.0.join("photo.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    assert_tool_error(
        &server.call(
            "set_background",
            json!({ "handle": handle, "slide": 0, "image_path": outside.0.join("photo.png") }),
        ),
        "access_denied",
    );

    // Two charts on one deck keep separate parts.
    for (n, series) in [(1, "First"), (2, "Second")] {
        assert_ok(&server.call(
            "add_chart",
            json!({
                "handle": handle, "slide": 0, "chart_type": "column",
                "categories": ["Q1"], "series": [{ "name": series, "values": [n as f64] }],
                "x_in": 0.5, "y_in": 0.5, "w_in": 4.0, "h_in": 3.0
            }),
        ));
    }
    assert_ok(&server.call(
        "save_presentation",
        json!({ "handle": handle, "output_path": "charts.pptx" }),
    ));
    let charts = std::fs::read(dir.0.join("charts.pptx")).unwrap();
    let pkg = zavora_slide_opc::OpcPackage::from_reader(std::io::Cursor::new(&charts)).unwrap();
    for (n, series) in [(1, "First"), (2, "Second")] {
        let xml = String::from_utf8(
            pkg.get_part(&format!("/ppt/charts/chart{n}.xml"))
                .unwrap_or_else(|| panic!("chart{n} is missing"))
                .to_vec(),
        )
        .unwrap();
        assert!(xml.contains(series), "chart{n} holds {series}");
    }
}
