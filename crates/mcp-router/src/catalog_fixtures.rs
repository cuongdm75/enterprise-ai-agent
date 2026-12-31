//! Deterministic 120+ tool catalog fixtures spanning all 12 Craft & Business
//! application domains for testing, benchmarking, and offline evaluation.

use agent_mcp::{McpToolAnnotations, McpToolInfo};
use serde_json::{Value, json};

fn ro_ann() -> Option<McpToolAnnotations> {
    Some(McpToolAnnotations {
        read_only_hint: Some(true),
        destructive_hint: Some(false),
        idempotent_hint: Some(true),
        open_world_hint: Some(false),
    })
}

fn write_ann() -> Option<McpToolAnnotations> {
    Some(McpToolAnnotations {
        read_only_hint: Some(false),
        destructive_hint: Some(false),
        idempotent_hint: Some(false),
        open_world_hint: Some(false),
    })
}

fn destructive_ann() -> Option<McpToolAnnotations> {
    Some(McpToolAnnotations {
        read_only_hint: Some(false),
        destructive_hint: Some(true),
        idempotent_hint: Some(false),
        open_world_hint: Some(false),
    })
}

fn tool(
    server: &str,
    name: &str,
    description: &str,
    schema: Value,
    annotations: Option<McpToolAnnotations>,
) -> (String, McpToolInfo) {
    (
        server.to_string(),
        McpToolInfo {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: schema,
            annotations,
        },
    )
}

fn path_schema(ext_hint: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": { "type": "string", "description": format!("Path to the {ext_hint} file") }
        },
        "required": ["path"]
    })
}

/// Builds a deterministic catalog of 126 realistic MCP tools across:
/// `word`, `grid` (Excel), `deck` (PowerPoint), `cad` (AutoCAD), `pdf`, `fig`,
/// `photo`, `vector`, `film`, `solid`, `mail`, and `note`.
pub fn build_mock_catalog() -> Vec<(String, McpToolInfo)> {
    let mut out = Vec::with_capacity(130);

    // 1. Word (11 tools)
    out.extend([
        tool("word", "read_document", "Read paragraphs, headings, and metadata from a Word .docx file.", path_schema(".docx"), ro_ann()),
        tool("word", "create_document", "Create a new Word .docx document with title and initial body.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Output .docx path" },
                "title": { "type": "string" },
                "template": { "type": "string", "enum": ["blank", "contract", "memo", "report"] }
            },
            "required": ["path", "title"]
        }), write_ann()),
        tool("word", "insert_paragraph", "Insert or append a formatted paragraph into a Word document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "text": { "type": "string" },
                "style": { "type": "string", "enum": ["Normal", "Heading1", "Heading2", "Quote"] }
            },
            "required": ["path", "text"]
        }), write_ann()),
        tool("word", "insert_table", "Insert a structured table with headers and rows into a .docx document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output": { "type": "string" },
                "headers": { "type": "array", "items": { "type": "string" } },
                "rows": { "type": "array", "items": { "type": "array", "items": { "type": "string" } } },
                "alignment": { "type": "string", "enum": ["left", "center", "right"] }
            },
            "required": ["path", "headers", "rows"]
        }), write_ann()),
        tool("word", "replace_text", "Find and replace text placeholders in a Word document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "find": { "type": "string" },
                "replace": { "type": "string" },
                "match_case": { "type": "boolean" }
            },
            "required": ["path", "find", "replace"]
        }), write_ann()),
        tool("word", "list_headings", "List outline headings and section numbers in a Word document.", path_schema(".docx"), ro_ann()),
        tool("word", "add_comment", "Attach a review comment to a target paragraph in a .docx document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "paragraph_index": { "type": "integer", "minimum": 0 },
                "comment": { "type": "string" }
            },
            "required": ["path", "paragraph_index", "comment"]
        }), write_ann()),
        tool("word", "set_header_footer", "Set running header or footer text for a Word document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "section": { "type": "string", "enum": ["header", "footer"] },
                "text": { "type": "string" }
            },
            "required": ["path", "section", "text"]
        }), write_ann()),
        tool("word", "export_pdf", "Export a Word .docx document to PDF format.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "output_path"]
        }), write_ann()),
        tool("word", "compare_documents", "Compare two Word documents and list inserted/deleted diffs.", json!({
            "type": "object",
            "properties": {
                "base_path": { "type": "string" },
                "revised_path": { "type": "string" }
            },
            "required": ["base_path", "revised_path"]
        }), ro_ann()),
        tool("word", "delete_section", "Delete a named heading section from a Word document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "heading": { "type": "string" }
            },
            "required": ["path", "heading"]
        }), destructive_ann()),
    ]);

    // 2. Grid / Excel (12 tools)
    out.extend([
        tool("grid", "list_sheets", "List worksheet names and dimensions in an Excel .xlsx workbook.", path_schema(".xlsx"), ro_ann()),
        tool("grid", "read_range", "Read cell values and formulas from an A1 range in an Excel worksheet.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to .xlsx or .csv file" },
                "sheet": { "type": "string" },
                "range": { "type": "string", "description": "A1 notation range e.g. A1:D20" }
            },
            "required": ["path", "range"]
        }), ro_ann()),
        tool("grid", "write_range", "Write 2D cell values or formulas into an Excel worksheet range.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "range": { "type": "string", "description": "A1 notation range e.g. 'Sheet1'!A1:D20" },
                "values": { "type": "array", "items": { "type": "array" } }
            },
            "required": ["path", "range", "values"]
        }), write_ann()),
        tool("grid", "create_workbook", "Create a new .xlsx spreadsheet workbook with initial sheet names.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheets": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["path"]
        }), write_ann()),
        tool("grid", "add_sheet", "Add a new worksheet tab to an Excel workbook.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheet_name": { "type": "string" }
            },
            "required": ["path", "sheet_name"]
        }), write_ann()),
        tool("grid", "delete_sheet", "Delete a worksheet tab permanently from an Excel workbook.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheet_name": { "type": "string" }
            },
            "required": ["path", "sheet_name"]
        }), destructive_ann()),
        tool("grid", "evaluate_formula", "Evaluate an Excel formula expression against worksheet cells.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheet": { "type": "string" },
                "formula": { "type": "string" }
            },
            "required": ["path", "formula"]
        }), ro_ann()),
        tool("grid", "sort_range", "Sort rows in an Excel range by column index and order.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheet": { "type": "string" },
                "range": { "type": "string" },
                "column": { "type": "integer", "minimum": 0 },
                "order": { "type": "string", "enum": ["asc", "desc"] }
            },
            "required": ["path", "sheet", "range", "column", "order"]
        }), write_ann()),
        tool("grid", "format_cells", "Apply number format, alignment, or bold styling to an Excel range.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheet": { "type": "string" },
                "range": { "type": "string" },
                "align": { "type": "string", "enum": ["left", "center", "right"] },
                "number_format": { "type": "string" }
            },
            "required": ["path", "sheet", "range"]
        }), write_ann()),
        tool("grid", "create_chart", "Insert a bar, line, or pie chart from an Excel data range.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheet": { "type": "string" },
                "data_range": { "type": "string" },
                "chart_type": { "type": "string", "enum": ["bar", "line", "pie", "scatter"] }
            },
            "required": ["path", "sheet", "data_range", "chart_type"]
        }), write_ann()),
        tool("grid", "filter_rows", "Filter rows matching a column predicate in a spreadsheet.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheet": { "type": "string" },
                "column": { "type": "string" },
                "equals": { "type": "string" }
            },
            "required": ["path", "column", "equals"]
        }), ro_ann()),
        tool("grid", "export_csv", "Export an Excel worksheet to CSV text file.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sheet": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "output_path"]
        }), write_ann()),
    ]);

    // 3. Deck / PowerPoint (10 tools)
    out.extend([
        tool("deck", "read_deck", "Read slides, titles, and speaker notes from a PowerPoint .pptx file.", path_schema(".pptx"), ro_ann()),
        tool("deck", "create_deck", "Create a new PowerPoint .pptx presentation deck.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "title": { "type": "string" },
                "theme": { "type": "string", "enum": ["corporate", "minimal", "dark"] }
            },
            "required": ["path", "title"]
        }), write_ann()),
        tool("deck", "add_slide", "Append a new slide with layout, title, and bullet points to a presentation.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output": { "type": "string" },
                "title": { "type": "string" },
                "layout": { "type": "string", "enum": ["title", "title_and_content", "two_column", "blank"] },
                "bullets": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["path", "title"]
        }), write_ann()),
        tool("deck", "update_slide_notes", "Update speaker notes for a specific slide index.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "slide_index": { "type": "integer", "minimum": 1 },
                "notes": { "type": "string" }
            },
            "required": ["path", "slide_index", "notes"]
        }), write_ann()),
        tool("deck", "insert_slide_image", "Place an image onto a PowerPoint slide.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "slide_index": { "type": "integer", "minimum": 1 },
                "image_path": { "type": "string" }
            },
            "required": ["path", "slide_index", "image_path"]
        }), write_ann()),
        tool("deck", "reorder_slides", "Reorder slides inside a .pptx presentation.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "order": { "type": "array", "items": { "type": "integer", "minimum": 1 } }
            },
            "required": ["path", "order"]
        }), write_ann()),
        tool("deck", "export_outline", "Export slide headings and speaker notes outline as Markdown.", path_schema(".pptx"), ro_ann()),
        tool("deck", "render_slide", "Render a specific PowerPoint slide as a preview PNG image.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "slide_index": { "type": "integer", "minimum": 1 }
            },
            "required": ["path", "slide_index"]
        }), ro_ann()),
        tool("deck", "export_pdf", "Export a PowerPoint presentation deck to PDF.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "output_path"]
        }), write_ann()),
        tool("deck", "delete_slide", "Delete a slide by index from a PowerPoint presentation.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "slide_index": { "type": "integer", "minimum": 1 }
            },
            "required": ["path", "slide_index"]
        }), destructive_ann()),
    ]);

    // 4. AutoCAD / CAD (12 tools)
    out.extend([
        tool("cad", "read_drawing", "Read drawing entities, units, and metadata from a .dwg or .dxf CAD file.", path_schema(".dwg/.dxf"), ro_ann()),
        tool("cad", "list_layers", "List all layers, colors, and visibility flags in a CAD drawing.", path_schema(".dwg/.dxf"), ro_ann()),
        tool("cad", "list_blocks", "List block definitions and insert counts in a CAD drawing.", path_schema(".dwg/.dxf"), ro_ann()),
        tool("cad", "get_title_block", "Extract title block attributes (project, drawing_no, scale, revision) from CAD.", path_schema(".dwg/.dxf"), ro_ann()),
        tool("cad", "draw_polyline", "Draw a 2D polyline across coordinate vertices on a specified CAD layer.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output": { "type": "string" },
                "layer": { "type": "string" },
                "points": { "type": "array", "items": { "type": "array", "items": { "type": "number" } } },
                "closed": { "type": "boolean" }
            },
            "required": ["path", "layer", "points"]
        }), write_ann()),
        tool("cad", "add_dimension", "Add a linear or aligned dimension annotation between two points in CAD.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "layer": { "type": "string" },
                "units": { "type": "string", "enum": ["mm", "cm", "m", "inch"] }
            },
            "required": ["path", "layer"]
        }), write_ann()),
        tool("cad", "measure_entities", "Measure total length, area, and bounding box of entities on a CAD layer.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "layer": { "type": "string" }
            },
            "required": ["path"]
        }), ro_ann()),
        tool("cad", "check_drawing_standards", "Audit CAD drawing standards (layers, title block, units, scale, xrefs).", path_schema(".dwg/.dxf"), ro_ann()),
        tool("cad", "extract_quantities", "Extract quantity take-off rows (blocks, wall lengths, areas) from CAD.", path_schema(".dwg/.dxf"), ro_ann()),
        tool("cad", "find_text", "Search TEXT and MTEXT annotations inside a CAD drawing.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "query": { "type": "string" }
            },
            "required": ["path", "query"]
        }), ro_ann()),
        tool("cad", "export_pdf", "Plot a CAD drawing layout to PDF with paper size and scale.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output_path": { "type": "string" },
                "paper": { "type": "string", "enum": ["A4", "A3", "A2", "A1", "A0"] }
            },
            "required": ["path", "output_path"]
        }), write_ann()),
        tool("cad", "delete_layer", "Delete a CAD layer and its entities from the drawing.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output": { "type": "string" },
                "layer": { "type": "string" }
            },
            "required": ["path", "layer"]
        }), destructive_ann()),
    ]);

    // 5. PDF (10 tools)
    out.extend([
        tool("pdf", "doc_info", "Inspect page count, metadata, and encryption status of a .pdf file.", path_schema(".pdf"), ro_ann()),
        tool("pdf", "text_extract", "Extract plain text across a page range of a PDF file.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "start_page": { "type": "integer", "minimum": 1 },
                "end_page": { "type": "integer", "minimum": 1 }
            },
            "required": ["path"]
        }), ro_ann()),
        tool("pdf", "extract_tables", "Extract structured tables from pages of a PDF document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "pages": { "type": "array", "items": { "type": "integer", "minimum": 1 } }
            },
            "required": ["path"]
        }), ro_ann()),
        tool("pdf", "render_page", "Render a PDF page to PNG for visual inspection.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "page": { "type": "integer", "minimum": 1 },
                "dpi": { "type": "integer", "minimum": 72, "maximum": 300 }
            },
            "required": ["path", "page"]
        }), ro_ann()),
        tool("pdf", "merge_pdfs", "Merge multiple PDF files into a single output PDF.", json!({
            "type": "object",
            "properties": {
                "inputs": { "type": "array", "items": { "type": "string" } },
                "output_path": { "type": "string" }
            },
            "required": ["inputs", "output_path"]
        }), write_ann()),
        tool("pdf", "split_pdf", "Split a PDF page range into a separate PDF file.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "start_page": { "type": "integer", "minimum": 1 },
                "end_page": { "type": "integer", "minimum": 1 },
                "output_path": { "type": "string" }
            },
            "required": ["path", "start_page", "end_page", "output_path"]
        }), write_ann()),
        tool("pdf", "add_watermark", "Apply a diagonal text watermark to all pages of a PDF.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "text": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "text", "output_path"]
        }), write_ann()),
        tool("pdf", "fill_form", "Populate interactive AcroForm fields in a PDF document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "fields": { "type": "object" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "fields", "output_path"]
        }), write_ann()),
        tool("pdf", "ocr_page", "Run OCR text recognition on scanned PDF pages.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "page": { "type": "integer", "minimum": 1 },
                "lang": { "type": "string", "enum": ["vie", "eng", "vie+eng"] }
            },
            "required": ["path", "page"]
        }), ro_ann()),
        tool("pdf", "redact_region", "Permanently redact sensitive text or bounding box regions in a PDF.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output": { "type": "string" },
                "page": { "type": "integer", "minimum": 1 },
                "pattern": { "type": "string" },
                "output_path": { "type": "string" },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "width": { "type": "number" },
                "height": { "type": "number" },
                "reason": { "type": "string", "enum": ["pii", "financial", "confidential", "legal"] }
            },
            "required": ["path", "page", "output_path"]
        }), destructive_ann()),
    ]);

    // 6. Fig / Figma UI Design (10 tools)
    out.extend([
        tool("fig", "list_frames", "List top-level frames and artboards in a .fig design file.", path_schema(".fig"), ro_ann()),
        tool("fig", "get_design_tokens", "Extract color, typography, and spacing design tokens from a .fig file.", path_schema(".fig"), ro_ann()),
        tool("fig", "create_frame", "Create a responsive UI frame with width, height, and auto-layout.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "name": { "type": "string" },
                "width": { "type": "integer", "minimum": 1 },
                "height": { "type": "integer", "minimum": 1 }
            },
            "required": ["path", "name", "width", "height"]
        }), write_ann()),
        tool("fig", "add_component", "Instantiate a UI component inside a target frame.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "frame": { "type": "string" },
                "component": { "type": "string" }
            },
            "required": ["path", "frame", "component"]
        }), write_ann()),
        tool("fig", "set_auto_layout", "Configure auto-layout direction, gap, and padding on a frame.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "frame": { "type": "string" },
                "direction": { "type": "string", "enum": ["horizontal", "vertical"] },
                "gap": { "type": "integer", "minimum": 0 }
            },
            "required": ["path", "frame", "direction"]
        }), write_ann()),
        tool("fig", "update_text_node", "Update text content inside a named Figma text node.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "node_id": { "type": "string" },
                "text": { "type": "string" }
            },
            "required": ["path", "node_id", "text"]
        }), write_ann()),
        tool("fig", "export_assets", "Export Figma nodes as SVG, PNG, or PDF assets.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "node_ids": { "type": "array", "items": { "type": "string" } },
                "format": { "type": "string", "enum": ["svg", "png", "pdf"] }
            },
            "required": ["path", "format"]
        }), write_ann()),
        tool("fig", "inspect_styles", "Inspect CSS/Tailwind properties of a selected design node.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "node_id": { "type": "string" }
            },
            "required": ["path", "node_id"]
        }), ro_ann()),
        tool("fig", "list_components", "List reusable component definitions in a .fig file.", path_schema(".fig"), ro_ann()),
        tool("fig", "delete_frame", "Delete a named UI frame from a .fig design file.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "frame": { "type": "string" }
            },
            "required": ["path", "frame"]
        }), destructive_ann()),
    ]);

    // 7. Photo / Raster Image (10 tools)
    out.extend([
        tool("photo", "image_info", "Read width, height, color profile, and EXIF metadata from an image.", path_schema(".png/.jpg/.psd"), ro_ann()),
        tool("photo", "resize_image", "Resize a raster image with aspect ratio preservation.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "width": { "type": "integer", "minimum": 1 },
                "height": { "type": "integer", "minimum": 1 },
                "output_path": { "type": "string" }
            },
            "required": ["path", "width", "height", "output_path"]
        }), write_ann()),
        tool("photo", "crop_image", "Crop a rectangular region from a photo.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "x": { "type": "integer", "minimum": 0 },
                "y": { "type": "integer", "minimum": 0 },
                "width": { "type": "integer", "minimum": 1 },
                "height": { "type": "integer", "minimum": 1 },
                "output_path": { "type": "string" }
            },
            "required": ["path", "x", "y", "width", "height", "output_path"]
        }), write_ann()),
        tool("photo", "adjust_exposure", "Adjust brightness, contrast, and saturation of a photo.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "brightness": { "type": "number" },
                "contrast": { "type": "number" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "output_path"]
        }), write_ann()),
        tool("photo", "apply_filter", "Apply blur, sharpen, or grayscale filter to a photo.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "filter": { "type": "string", "enum": ["blur", "sharpen", "grayscale", "sepia"] },
                "output_path": { "type": "string" }
            },
            "required": ["path", "filter", "output_path"]
        }), write_ann()),
        tool("photo", "list_layers", "List layers and blend modes in a layered .psd image.", path_schema(".psd"), ro_ann()),
        tool("photo", "add_text_overlay", "Composite text caption overlay onto an image.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "text": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "text", "output_path"]
        }), write_ann()),
        tool("photo", "remove_background", "Segment foreground subject and make photo background transparent.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "output_path"]
        }), write_ann()),
        tool("photo", "convert_format", "Convert an image between PNG, JPEG, WebP, and TIFF.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "format": { "type": "string", "enum": ["png", "jpg", "webp", "tiff"] },
                "output_path": { "type": "string" }
            },
            "required": ["path", "format", "output_path"]
        }), write_ann()),
        tool("photo", "delete_layer", "Delete a named raster layer from a .psd document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "layer": { "type": "string" }
            },
            "required": ["path", "layer"]
        }), destructive_ann()),
    ]);

    // 8. Vector (10 tools)
    out.extend([
        tool("vector", "read_svg", "Read artboard bounds, paths, and groups from an .svg file.", path_schema(".svg"), ro_ann()),
        tool("vector", "create_canvas", "Create a new SVG vector artboard canvas.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "width": { "type": "number" },
                "height": { "type": "number" }
            },
            "required": ["path", "width", "height"]
        }), write_ann()),
        tool("vector", "add_path", "Add a vector path with SVG d-path data, stroke, and fill.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "d": { "type": "string" },
                "stroke": { "type": "string" },
                "fill": { "type": "string" }
            },
            "required": ["path", "d"]
        }), write_ann()),
        tool("vector", "add_shape", "Add a geometric rect, circle, or polygon to a vector document.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "shape": { "type": "string", "enum": ["rect", "circle", "ellipse", "polygon"] }
            },
            "required": ["path", "shape"]
        }), write_ann()),
        tool("vector", "boolean_op", "Perform union, subtract, or intersect boolean path operations.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "op": { "type": "string", "enum": ["union", "subtract", "intersect", "xor"] },
                "target_ids": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["path", "op", "target_ids"]
        }), write_ann()),
        tool("vector", "set_stroke_style", "Set stroke width, dash array, and linecap on a vector element.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "element_id": { "type": "string" },
                "width": { "type": "number" }
            },
            "required": ["path", "element_id", "width"]
        }), write_ann()),
        tool("vector", "trace_bitmap", "Vectorize a raster image into SVG paths.", json!({
            "type": "object",
            "properties": {
                "image_path": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["image_path", "output_path"]
        }), write_ann()),
        tool("vector", "optimize_svg", "Minify redundant decimals and unused defs in an SVG file.", path_schema(".svg"), write_ann()),
        tool("vector", "export_eps", "Export a vector illustration to EPS or PDF print format.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "format": { "type": "string", "enum": ["eps", "pdf", "png"] },
                "output_path": { "type": "string" }
            },
            "required": ["path", "format", "output_path"]
        }), write_ann()),
        tool("vector", "delete_element", "Remove a vector element by ID from an SVG canvas.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "element_id": { "type": "string" }
            },
            "required": ["path", "element_id"]
        }), destructive_ann()),
    ]);

    // 9. Film / Video (10 tools)
    out.extend([
        tool("film", "probe_media", "Inspect video resolution, FPS, duration, and audio codec of an .mp4/.mov clip.", path_schema(".mp4"), ro_ann()),
        tool("film", "trim_clip", "Trim a video clip between start and end timestamps.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "start_secs": { "type": "number", "minimum": 0 },
                "end_secs": { "type": "number", "minimum": 0 },
                "output_path": { "type": "string" }
            },
            "required": ["path", "start_secs", "end_secs", "output_path"]
        }), write_ann()),
        tool("film", "concat_clips", "Concatenate multiple video clips sequentially into one timeline export.", json!({
            "type": "object",
            "properties": {
                "inputs": { "type": "array", "items": { "type": "string" } },
                "output_path": { "type": "string" }
            },
            "required": ["inputs", "output_path"]
        }), write_ann()),
        tool("film", "add_subtitles", "Burn or mux an SRT subtitle track into a video file.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "srt_path": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "srt_path", "output_path"]
        }), write_ann()),
        tool("film", "mix_audio", "Mix background music or voiceover audio track onto a video.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "audio_path": { "type": "string" },
                "volume": { "type": "number" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "audio_path", "output_path"]
        }), write_ann()),
        tool("film", "extract_frames", "Extract still PNG frames from a video at specified timestamps.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "timestamp_secs": { "type": "number", "minimum": 0 },
                "output_path": { "type": "string" }
            },
            "required": ["path", "timestamp_secs", "output_path"]
        }), ro_ann()),
        tool("film", "add_transition", "Apply crossfade or wipe transition between two timeline clips.", json!({
            "type": "object",
            "properties": {
                "first_path": { "type": "string" },
                "second_path": { "type": "string" },
                "kind": { "type": "string", "enum": ["crossfade", "wipe", "dip_to_black"] },
                "output_path": { "type": "string" }
            },
            "required": ["first_path", "second_path", "kind", "output_path"]
        }), write_ann()),
        tool("film", "resize_video", "Transcode video to target resolution (720p, 1080p, 4k).", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "preset": { "type": "string", "enum": ["720p", "1080p", "4k"] },
                "output_path": { "type": "string" }
            },
            "required": ["path", "preset", "output_path"]
        }), write_ann()),
        tool("film", "extract_audio", "Demux audio stream from a video file to WAV or MP3.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "format": { "type": "string", "enum": ["wav", "mp3", "aac"] },
                "output_path": { "type": "string" }
            },
            "required": ["path", "format", "output_path"]
        }), write_ann()),
        tool("film", "delete_audio_track", "Strip audio tracks completely from a video file.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "output_path"]
        }), destructive_ann()),
    ]);

    // 10. Solid / 3D CAD (10 tools)
    out.extend([
        tool("solid", "inspect_model", "Read bodies, faces, and bounding box from a .step or .stl 3D model.", path_schema(".step/.stl"), ro_ann()),
        tool("solid", "mass_properties", "Compute volume, surface area, and center of mass for a 3D solid.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "density_kg_m3": { "type": "number" }
            },
            "required": ["path"]
        }), ro_ann()),
        tool("solid", "check_interference", "Check pairwise collision and interference between parts in a 3D assembly.", path_schema(".step"), ro_ann()),
        tool("solid", "extrude_profile", "Extrude a closed 2D sketch profile into a 3D solid body.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "sketch_id": { "type": "string" },
                "depth_mm": { "type": "number" }
            },
            "required": ["path", "sketch_id", "depth_mm"]
        }), write_ann()),
        tool("solid", "fillet_edges", "Apply a rounded fillet radius along selected 3D solid edges.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "edge_ids": { "type": "array", "items": { "type": "string" } },
                "radius_mm": { "type": "number" }
            },
            "required": ["path", "edge_ids", "radius_mm"]
        }), write_ann()),
        tool("solid", "add_assembly_mate", "Add concentric or coincident mate constraint between two 3D parts.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "mate_type": { "type": "string", "enum": ["coincident", "concentric", "parallel", "distance"] },
                "part_a": { "type": "string" },
                "part_b": { "type": "string" }
            },
            "required": ["path", "mate_type", "part_a", "part_b"]
        }), write_ann()),
        tool("solid", "export_bom", "Export Bill of Materials (part numbers, quantities, materials) from an assembly.", path_schema(".step"), ro_ann()),
        tool("solid", "slice_section", "Compute a cross-section slice plane through a 3D solid model.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "axis": { "type": "string", "enum": ["x", "y", "z"] },
                "offset_mm": { "type": "number" }
            },
            "required": ["path", "axis", "offset_mm"]
        }), ro_ann()),
        tool("solid", "export_mesh", "Tessellate a parametric STEP solid into STL or OBJ mesh.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "format": { "type": "string", "enum": ["stl", "obj", "step"] },
                "output_path": { "type": "string" }
            },
            "required": ["path", "format", "output_path"]
        }), write_ann()),
        tool("solid", "delete_body", "Delete a solid body from a multi-body 3D part file.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "body_id": { "type": "string" }
            },
            "required": ["path", "body_id"]
        }), destructive_ann()),
    ]);

    // 11. Mail (10 tools)
    out.extend([
        tool("mail", "list_inbox", "List recent emails in the inbox with sender, subject, and unread status.", json!({
            "type": "object",
            "properties": {
                "folder": { "type": "string", "enum": ["inbox", "sent", "drafts", "archive"] },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
            }
        }), ro_ann()),
        tool("mail", "search_emails", "Search emails by sender, subject, or body keywords.", json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "unread_only": { "type": "boolean" }
            },
            "required": ["query"]
        }), ro_ann()),
        tool("mail", "read_email", "Read full headers, body text, and attachment list of an email message.", json!({
            "type": "object",
            "properties": {
                "message_id": { "type": "string" }
            },
            "required": ["message_id"]
        }), ro_ann()),
        tool("mail", "create_draft", "Create an email draft without sending it externally.", json!({
            "type": "object",
            "properties": {
                "to": { "type": "array", "items": { "type": "string" } },
                "subject": { "type": "string" },
                "body": { "type": "string" }
            },
            "required": ["to", "subject", "body"]
        }), write_ann()),
        tool("mail", "send_email", "Send an email message with optional attachments to external recipients.", json!({
            "type": "object",
            "properties": {
                "to": { "type": "array", "items": { "type": "string" } },
                "subject": { "type": "string" },
                "body": { "type": "string" },
                "attachments": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["to", "subject", "body"]
        }), destructive_ann()),
        tool("mail", "reply_email", "Draft or send a reply in an existing email thread.", json!({
            "type": "object",
            "properties": {
                "message_id": { "type": "string" },
                "body": { "type": "string" },
                "reply_all": { "type": "boolean" }
            },
            "required": ["message_id", "body"]
        }), write_ann()),
        tool("mail", "download_attachment", "Save an email attachment to a local workspace path.", json!({
            "type": "object",
            "properties": {
                "message_id": { "type": "string" },
                "attachment_name": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["message_id", "attachment_name", "output_path"]
        }), write_ann()),
        tool("mail", "mark_read", "Mark an email message as read or unread.", json!({
            "type": "object",
            "properties": {
                "message_id": { "type": "string" },
                "read": { "type": "boolean" }
            },
            "required": ["message_id", "read"]
        }), write_ann()),
        tool("mail", "move_to_folder", "Move an email message into a mailbox folder.", json!({
            "type": "object",
            "properties": {
                "message_id": { "type": "string" },
                "folder": { "type": "string", "enum": ["inbox", "archive", "trash"] }
            },
            "required": ["message_id", "folder"]
        }), write_ann()),
        tool("mail", "delete_email", "Permanently delete an email message.", json!({
            "type": "object",
            "properties": {
                "message_id": { "type": "string" }
            },
            "required": ["message_id"]
        }), destructive_ann()),
    ]);

    // 12. Note (11 tools) -> 126 tools so far.
    out.extend([
        tool("note", "list_notes", "List Markdown notes and tags in the workspace notebook.", json!({
            "type": "object",
            "properties": {
                "folder": { "type": "string" },
                "tag": { "type": "string" }
            }
        }), ro_ann()),
        tool("note", "read_note", "Read the Markdown contents and frontmatter of a note.", path_schema(".md"), ro_ann()),
        tool("note", "create_note", "Create a new Markdown note with title, tags, and body.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "title": { "type": "string" },
                "body": { "type": "string" },
                "tags": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["path", "title", "body"]
        }), write_ann()),
        tool("note", "append_note", "Append a timestamped entry or section to an existing note.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" }
            },
            "required": ["path", "content"]
        }), write_ann()),
        tool("note", "search_notes", "Search Markdown notes by keyword or frontmatter tag.", json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" }
            },
            "required": ["query"]
        }), ro_ann()),
        tool("note", "toggle_checklist_item", "Toggle a Markdown task checklist item `- [ ]` / `- [x]`.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "item_text": { "type": "string" },
                "checked": { "type": "boolean" }
            },
            "required": ["path", "item_text", "checked"]
        }), write_ann()),
        tool("note", "add_tag", "Add a metadata tag to a Markdown note.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "tag": { "type": "string" }
            },
            "required": ["path", "tag"]
        }), write_ann()),
        tool("note", "extract_links", "Extract wiki-links and URLs referenced inside a note.", path_schema(".md"), ro_ann()),
        tool("note", "summarize_checklist", "Count completed vs pending checklist items across a note.", path_schema(".md"), ro_ann()),
        tool("note", "export_html", "Export a Markdown note to standalone HTML.", json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "output_path": { "type": "string" }
            },
            "required": ["path", "output_path"]
        }), write_ann()),
        tool("note", "delete_note", "Delete a Markdown note file from the notebook.", path_schema(".md"), destructive_ann()),
    ]);

    // 13. Effect / VFX & Motion Graphics (10 tools) -> Total = 136 tools!
    out.extend([
        tool("effect", "inspect_project", "Inspect compositions, footage items, and active comp in an .ecproj project.", path_schema(".ecproj"), ro_ann()),
        tool("effect", "create_comp", "Create a new composition with width, height, frame rate, and duration.", json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "width": { "type": "integer", "minimum": 1 },
                "height": { "type": "integer", "minimum": 1 },
                "frame_rate": { "type": "number" },
                "duration_secs": { "type": "number" }
            },
            "required": ["name", "width", "height", "duration_secs"]
        }), write_ann()),
        tool("effect", "add_text_layer", "Add an animated text layer to a composition.", json!({
            "type": "object",
            "properties": {
                "comp": { "type": "string" },
                "text": { "type": "string" },
                "size": { "type": "number" }
            },
            "required": ["comp", "text"]
        }), write_ann()),
        tool("effect", "add_keyframe", "Add position, scale, rotation, or opacity keyframes with easing.", json!({
            "type": "object",
            "properties": {
                "layer": { "type": "string" },
                "path": { "type": "string" },
                "time": { "type": "number" },
                "time_base": { "type": "string", "enum": ["layer", "comp"] }
            },
            "required": ["layer", "path", "time"]
        }), write_ann()),
        tool("effect", "apply_vfx", "Apply a VFX filter such as glow, Gaussian blur, or chroma key to a layer.", json!({
            "type": "object",
            "properties": {
                "layer": { "type": "string" },
                "effect": { "type": "string" }
            },
            "required": ["layer", "effect"]
        }), write_ann()),
        tool("effect", "set_track_matte", "Assign an alpha or luma track matte layer for compositing.", json!({
            "type": "object",
            "properties": {
                "layer": { "type": "string" },
                "matte_layer": { "type": "string" },
                "kind": { "type": "string", "enum": ["alpha", "alphaInverted", "luma", "lumaInverted"] }
            },
            "required": ["layer", "matte_layer"]
        }), write_ann()),
        tool("effect", "precompose_layers", "Precompose selected layers into a nested composition.", json!({
            "type": "object",
            "properties": {
                "layers": { "type": "array", "items": { "type": "string" } },
                "name": { "type": "string" }
            },
            "required": ["layers", "name"]
        }), write_ann()),
        tool("effect", "render_frame", "Render a single composition frame (optionally RGBA transparent) to PNG.", json!({
            "type": "object",
            "properties": {
                "comp": { "type": "string" },
                "time": { "type": "number" },
                "transparent": { "type": "boolean" },
                "output_path": { "type": "string" }
            },
            "required": ["comp", "time", "output_path"]
        }), ro_ann()),
        tool("effect", "export_alpha_overlay", "Export a composition with alpha channel as ProRes 4444 MOV, WebM VP9, or PNG sequence.", json!({
            "type": "object",
            "properties": {
                "comp": { "type": "string" },
                "format": { "type": "string", "enum": ["prores", "webm", "png_sequence"] },
                "output_path": { "type": "string" }
            },
            "required": ["comp", "format", "output_path"]
        }), write_ann()),
        tool("effect", "delete_layer", "Remove a layer permanently from an EffectCraft composition.", json!({
            "type": "object",
            "properties": {
                "comp": { "type": "string" },
                "layer": { "type": "string" }
            },
            "required": ["comp", "layer"]
        }), destructive_ann()),
    ]);

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::AppDomain;
    use std::collections::HashSet;

    #[test]
    fn mock_catalog_has_120_plus_unique_tools_across_all_12_domains() {
        let catalog = build_mock_catalog();
        assert!(catalog.len() >= 120, "got only {} tools", catalog.len());

        let mut seen = HashSet::new();
        let mut domains = HashSet::new();
        for (server, info) in &catalog {
            assert!(seen.insert(format!("{server}__{}", info.name)));
            if let Some(d) = AppDomain::from_server_id(server) {
                domains.insert(d);
            }
        }
        let craft_domain_count = AppDomain::all()
            .iter()
            .filter(|d| !matches!(**d, AppDomain::WebResearch | AppDomain::Zalo))
            .count();
        assert_eq!(domains.len(), craft_domain_count);
    }

    #[test]
    fn catalog_fixtures_include_mock_mcp_properties_for_synced_tools() {
        let catalog = build_mock_catalog();
        let find_tool = |srv: &str, name: &str| {
            catalog
                .iter()
                .find(|(s, t)| s == srv && t.name == name)
                .map(|(_, t)| t)
                .unwrap_or_else(|| panic!("missing fixture tool {srv}__{name}"))
        };

        let redact = find_tool("pdf", "redact_region");
        let redact_props = redact.input_schema["properties"].as_object().unwrap();
        for key in ["path", "output", "page", "pattern", "output_path", "x", "y", "width", "height", "reason"] {
            assert!(redact_props.contains_key(key), "pdf__redact_region missing property `{key}`");
        }
        assert_eq!(
            redact.input_schema["required"],
            json!(["path", "page", "output_path"])
        );

        let table = find_tool("word", "insert_table");
        let table_props = table.input_schema["properties"].as_object().unwrap();
        for key in ["path", "output", "headers", "rows", "alignment"] {
            assert!(table_props.contains_key(key), "word__insert_table missing property `{key}`");
        }
        assert_eq!(
            table.input_schema["required"],
            json!(["path", "headers", "rows"])
        );

        let slide = find_tool("deck", "add_slide");
        let slide_props = slide.input_schema["properties"].as_object().unwrap();
        for key in ["path", "output", "title", "layout", "bullets"] {
            assert!(slide_props.contains_key(key), "deck__add_slide missing property `{key}`");
        }
        assert_eq!(slide.input_schema["required"], json!(["path", "title"]));
    }
}
