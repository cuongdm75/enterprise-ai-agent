# Document Skills (`docx`, `pdf`, `pptx`, `xlsx`) — Enterprise AI Agent Edition

This directory contains the Enterprise AI Agent (EAA) conversion of the four document skills from [`ComposioHQ/awesome-claude-skills/document-skills`](https://github.com/ComposioHQ/awesome-claude-skills/tree/master/document-skills) (`docx`, `pdf`, `pptx`, `xlsx`).

All external Python/Node/CLI/LibreOffice/Poppler dependencies have been replaced with **zero-dependency native EAA tools** (`doc__*`, `file__*`) and **Craft MCP servers** (`word__*`, `pdf__*`, `deck__*`, `grid__*`), while preserving the original domain engineering, typography, redlining, coordinate, financial modeling, and QA rules. Every `SKILL.md` body is kept strictly under `3,800` characters (below `MAX_SINGLE_SKILL_BODY_CHARS = 4,000` in `crates/agent-harness/src/skills.rs`) so zero prompt truncation occurs.

## 1. Skill Summary & Tool Permissions

| Skill | Version | `allowed-tools` | Primary Builder + Craft MCP | Native Verification / Inspection Tools |
|---|---|---|---|---|
| [`docx`](docx/SKILL.md) | `2.3.0` | `doc__markdown_to_docx`, `word__*`, `doc__extract_text`, `doc__ooxml_validate`, `doc__ooxml_read_part`, `file__inspect`, `file__list_dir`, `file__read_chunk` | `doc__markdown_to_docx` + WordCraft (`word__*`) | `doc__extract_text`, `doc__ooxml_validate`, `doc__ooxml_read_part`, `file__inspect`, `file__list_dir`, `file__read_chunk` |
| [`pdf`](pdf/SKILL.md) | `2.3.0` | `pdf__*`, `doc__pdf_check_bboxes`, `file__inspect`, `file__list_dir`, `file__read_chunk` | PdfCraft (`pdf__*`, `--compact`) | `doc__pdf_check_bboxes`, `file__inspect`, `file__list_dir`, `file__read_chunk` |
| [`pptx`](pptx/SKILL.md) | `2.3.0` | `doc__outline_to_pptx`, `deck__*`, `doc__extract_text`, `doc__pptx_inventory`, `doc__ooxml_validate`, `doc__ooxml_read_part`, `file__inspect`, `file__list_dir`, `file__read_chunk` | `doc__outline_to_pptx` + DeckCraft (`deck__*`) | `doc__extract_text`, `doc__pptx_inventory`, `doc__ooxml_validate`, `doc__ooxml_read_part`, `file__inspect`, `file__list_dir`, `file__read_chunk` |
| [`xlsx`](xlsx/SKILL.md) | `2.3.0` | `doc__spec_to_xlsx`, `grid__*`, `doc__extract_text`, `doc__xlsx_audit`, `doc__ooxml_validate`, `doc__ooxml_read_part`, `file__inspect`, `file__list_dir`, `file__read_chunk` | `doc__spec_to_xlsx` + GridCraft (`grid__*`) | `doc__extract_text`, `doc__xlsx_audit`, `doc__ooxml_validate`, `doc__ooxml_read_part`, `file__inspect`, `file__list_dir`, `file__read_chunk` |

## 2. Complete Conversion Matrix: 18 Original Scripts → EAA Native & Craft MCP Tools

| # | Skill | Original Composio Script | Original Purpose | EAA Replacement (Craft MCP + Native `doc__*` / `file__*`) |
|---|---|---|---|---|
| 1 | `docx` | `docx/ooxml/scripts/unpack.py` | Extract `.docx` ZIP archive & pretty-print XML parts for inspection | `doc__ooxml_read_part {path, part?, offset?, max_bytes?}` (lists ZIP entries and reads UTF-8 XML parts directly without unpacking to disk) + `file__inspect` |
| 2 | `docx` | `docx/ooxml/scripts/pack.py` | Repackage edited XML directory into clean `.docx` ZIP without directory entries | `doc__markdown_to_docx` (primary 1-step deterministic builder with optional `template_path`) + `word__save_document {path}` (WordCraft open/polish/save) |
| 3 | `docx` | `docx/ooxml/scripts/validate.py` *(also mirrored in `pptx/ooxml/scripts/validate.py`)* | Validate ZIP structure, UTF-8/XML well-formedness, `[Content_Types].xml`, `.rels` targets, and `.docx` redlining | `doc__ooxml_validate {path, check_redlining?}` (native Rust ZIP + XML + `.rels` + tracked-changes `<w:ins>`/`<w:del>`/`<w:delText>` + comment-range validator) |
| 4 | `docx` | `docx/scripts/document.py` | Programmatic OOXML manipulation, tracked changes (`<w:ins>`/`<w:del>`), RSIDs & comment injection | `word__open_document` + `word__list_commands` + `word__execute` / `word__batch` (plus `doc__ooxml_read_part` & `doc__ooxml_validate {check_redlining: true}`) |
| 5 | `docx` | `docx/scripts/utilities.py` | Run coalescing, XML helpers & node/ID utilities for `word/document.xml` | `word__execute` / `word__batch` (WordCraft native DOM editing) + `doc__ooxml_read_part` |
| 6 | `pdf` | `pdf/scripts/check_fillable_fields.py` | Detect whether a PDF contains AcroForm fillable fields | `pdf__doc_open` → `pdf__tool_call {name: "form_fields", arguments: {doc}}` |
| 7 | `pdf` | `pdf/scripts/extract_form_field_info.py` | Extract AcroForm `field_id`, `page`, `rect`, `type`, `checked_value`, `radio_options`, `choice_options` | `pdf__tool_call {name: "form_fields", arguments: {doc}}` |
| 8 | `pdf` | `pdf/scripts/fill_fillable_fields.py` | Populate AcroForm fields and save output PDF | `pdf__tool_call {name: "form_fill", arguments: {doc, ...}}` → `pdf__doc_save {doc, path}` → `pdf__doc_close` |
| 9 | `pdf` | `pdf/scripts/convert_pdf_to_images.py` | Render PDF pages to PNG images for visual inspection | `pdf__page_render` / `pdf__render_preview` (1-based page indexing) |
| 10 | `pdf` | `pdf/scripts/create_validation_image.py` | Overlay red entry boxes and blue label boxes onto page PNGs | `doc__pdf_check_bboxes` (geometric validation) + `pdf__render_preview` (post-annotation visual verification) |
| 11 | `pdf` | `pdf/scripts/check_bounding_boxes.py` *(paired with `check_bounding_boxes_test.py`)* | Check inverted boxes, out-of-bounds, label/entry/pairwise intersections, and `height < font_size` clipping | `doc__pdf_check_bboxes {fields, page_width?, page_height?}` (native Tier-1 ReadOnly Rust validator) |
| 12 | `pdf` | `pdf/scripts/fill_pdf_form_with_annotations.py` | Draw text & checkbox `"X"` annotations onto non-fillable/scanned PDFs | `pdf__tool_search {query: "annotation"}` + `pdf__tool_call` → `pdf__doc_save` → `pdf__render_preview` → `pdf__doc_close` |
| 13 | `pptx` | `pptx/scripts/html2pptx.js` | Render HTML slides via headless browser + `pptxgenjs` into `.pptx` | `doc__outline_to_pptx` (primary 1-step deterministic 16:9 `.pptx` builder from JSON/Markdown outline) + `deck__open_presentation` / `deck__render_slide` / `deck__save_presentation` |
| 14 | `pptx` | `pptx/scripts/inventory.py` | Extract ordered slides, theme, shapes, placeholders, `pt` bounding boxes, formatting & speaker notes | `doc__pptx_inventory {path, include_notes?}` (native Rust OOXML inventory in `960x540 pt`, `EMU / 12700`) |
| 15 | `pptx` | `pptx/scripts/rearrange.py` | Duplicate, delete, and reorder slides in `<p:sldIdLst>` | `deck__open_presentation` + `deck__list_commands` + `deck__run_command` / `deck__batch` (structural slide edits before content edits) |
| 16 | `pptx` | `pptx/scripts/replace.py` | Apply JSON text/formatting replacements across template slide shapes | `deck__set_text` / `deck__run_command` / `deck__batch` + `doc__pptx_inventory` verification |
| 17 | `pptx` | `pptx/scripts/thumbnail.py` | Generate visual slide grid thumbnails to inspect template layouts | `deck__render_slide` + `doc__pptx_inventory {path, include_notes: true}` |
| 18 | `xlsx` | `xlsx/recalc.py` | Recalculate formulas via LibreOffice and report `#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, uncached & unportable formulas | `grid__evaluate_formula` (live evaluation via GridCraft) + `doc__xlsx_audit {path}` (native Rust audit for errors, uncached formulas, spill functions `XLOOKUP`/`XMATCH`/`SORT`/`FILTER`/`UNIQUE`/`SEQUENCE`, and external links) |

> **Note on mirrored & v2 helper scripts**: `pptx/ooxml/scripts/{pack,unpack,validate}.py` mirror items #1–#3 above and map identically to `doc__ooxml_read_part`, `deck__save_presentation`, and `doc__ooxml_validate`. Newer Claude-v2 helper scripts (`merge_runs.py`, `accept_changes.py`, `comment.py`, `slide_text.py`, `add_slide.py`, `clean.py`, `apply_theme.js`, `office/soffice.py`) are likewise superseded by WordCraft/DeckCraft/GridCraft MCP commands and `doc__*` native tools.

## 3. Native `doc__*` Builders & QA Architecture (`crates/agent-harness/src/doc_tools.rs`)

Document creation routes **first** to deterministic **Tier 2 `DraftWrite`** Rust OOXML builders (auto-creating missing parent subdirectories inside `<workspace>` and snapshotting outputs), while Craft MCP servers (`word__*`, `grid__*`, `deck__*`) handle open/polish, live chart insertion, and visual slide/page previews:
- `word` creation → `doc__markdown_to_docx` (`markdown` / `markdown_path`, `output_path`, optional `template_path`, `template_mode`, `placeholders`, `toc`)
- `grid` creation → `doc__spec_to_xlsx` (`spec` / `spec_path` / `sheets`, `output_path`, typed numbers/dates/formulas, styles, freeze panes, autofilter)
- `deck` creation → `doc__outline_to_pptx` (`outline` / `outline_path` / `markdown` / `slides`, `output_path`, 16:9 theme palettes, rich layouts, native bullets, speaker notes, overflow auto-splitting)

All six inspection/auditing `doc__*` tools are classified as **Tier 1 `ReadOnly`** in `crates/agent-harness/src/policy.rs`, strictly enforce workspace/read-sandbox path validation, and back the mandatory **Deliverable QA Gate** (`crates/agent-harness/src/{verifier.rs,deliverable_gate.rs,evaluator.rs}`), blocking any promised `.docx`/`.xlsx`/`.pptx` job or swarm step from completing until the artifact exists on disk and passes format QA:
- `always-on` → `doc__extract_text` (mandatory post-save body & table content verification for `.docx`/`.xlsx`/`.pptx`; rejects binary `.pdf` in favor of `pdf__*`)
- `word` → `doc__markdown_to_docx` (`DraftWrite`), `doc__ooxml_validate`, `doc__ooxml_read_part`, `doc__extract_text` (two-stage OOXML structure + non-placeholder body QA gate)
- `grid` → `doc__spec_to_xlsx` (`DraftWrite`), `doc__xlsx_audit`, `doc__ooxml_validate`, `doc__ooxml_read_part`, `doc__extract_text`
- `deck` → `doc__outline_to_pptx` (`DraftWrite`), `doc__pptx_inventory`, `doc__ooxml_validate`, `doc__ooxml_read_part`, `doc__extract_text`
- `pdf` → `doc__pdf_check_bboxes`
