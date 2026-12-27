use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::AppKind;

pub fn extended_tools_for_app(app: AppKind) -> Option<Value> {
    let list = match app {
        AppKind::Cad => json!([
            {
                "name": "read_drawing",
                "description": "Read raw drawing records, layers, and entity counts from a CAD drawing file.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path to CAD drawing file" } },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "list_layers",
                "description": "List all declared layers in a CAD drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path to CAD drawing file" } },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "list_blocks",
                "description": "List block definitions and instance counts in a CAD drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path to CAD drawing file" } },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "get_title_block",
                "description": "Extract title block metadata attributes from a CAD drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path to CAD drawing file" } },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "measure_entities",
                "description": "Measure total lengths and dimensions of line entities in a CAD drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path to CAD drawing file" } },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "find_text",
                "description": "Search text annotations in a CAD drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path to CAD drawing file" },
                        "query": { "type": "string", "description": "Case-insensitive substring to search" }
                    },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "list_xrefs",
                "description": "List external references attached to a CAD drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path to CAD drawing file" } },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "check_drawing_standards",
                "description": "Validate CAD drawing standards (title block, units, scale, layers, placeholders).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path to CAD drawing file" },
                        "standard": {
                            "type": "string",
                            "enum": ["ISO", "TCVN", "ANSI"],
                            "description": "Drafting standard profile to validate against"
                        }
                    },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "extract_quantities",
                "description": "Extract quantity take-off rows (blocks and wall lengths) from a CAD drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path to CAD drawing file" } },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "write_markup",
                "description": "Check CAD drawing standards and write a Markdown review markup report.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Input CAD drawing path" },
                        "output": { "type": "string", "description": "Output Markdown markup report path" }
                    },
                    "required": ["path", "output"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false }
            },
            {
                "name": "export_sheet_summary",
                "description": "Export drawing sheet summary to a file inside workspace.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false }
            },
            {
                "name": "purge_unused",
                "description": "Purge unused layers and blocks from a CAD drawing into output.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false }
            },
            {
                "name": "draw_polyline",
                "description": "Draw a polyline entity onto a specified CAD layer and save the updated drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Input CAD drawing path" },
                        "output": { "type": "string", "description": "Output CAD drawing path" },
                        "layer": { "type": "string", "description": "Target layer name (e.g. A-WALL)" },
                        "points": {
                            "type": "array",
                            "description": "Ordered 2D vertices of the polyline",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "x": { "type": "number" },
                                    "y": { "type": "number" }
                                },
                                "required": ["x", "y"]
                            }
                        },
                        "closed": { "type": "boolean", "description": "Whether the polyline forms a closed loop" },
                        "line_type": {
                            "type": "string",
                            "enum": ["continuous", "dashed", "center", "hidden"],
                            "description": "Line style applied to the polyline"
                        }
                    },
                    "required": ["path", "output", "layer", "points"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false }
            },
            {
                "name": "delete_layer",
                "description": "Delete a declared layer and handle its entities in a CAD drawing.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Input CAD drawing path" },
                        "output": { "type": "string", "description": "Output CAD drawing path" },
                        "layer": { "type": "string", "description": "Name of the layer to delete" },
                        "mode": {
                            "type": "string",
                            "enum": ["remove_entities", "reassign_to_0"],
                            "description": "How to handle entities currently on the deleted layer"
                        }
                    },
                    "required": ["path", "output", "layer"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": true }
            }
        ]),
        AppKind::Solid => json!([
            {
                "name": "read_model",
                "description": "Read 3D solid assembly model records.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "list_parts",
                "description": "List parts in a 3D assembly model.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "get_material",
                "description": "Get material specification for a part or model.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "mass_properties",
                "description": "Compute total mass properties of a 3D assembly model.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "check_interference",
                "description": "Check part interference in a 3D assembly.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "list_features",
                "description": "List parametric features of a 3D solid model.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "export_bom",
                "description": "Export Bill of Materials CSV (part,material,qty,mass_kg) from a solid model.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "section_view",
                "description": "Generate a section view summary for a 3D solid model.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            }
        ]),
        AppKind::Photo => json!([
            {
                "name": "get_image_info",
                "description": "Read image dimensions (width, height, viewBox) from an SVG/image asset.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "list_layers",
                "description": "List graphic layers in an image asset.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "inspect_colors",
                "description": "Inspect dominant hex colors in an image asset.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "resize_image",
                "description": "Resize an SVG image while preserving its original viewBox and aspect ratio.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" },
                        "width": { "type": "integer" },
                        "height": { "type": "integer" }
                    },
                    "required": ["path", "output", "width", "height"]
                }
            },
            {
                "name": "crop_image",
                "description": "Crop an image asset to output.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" },
                        "width": { "type": "integer" },
                        "height": { "type": "integer" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "adjust_color",
                "description": "Adjust color balance of an image asset.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "remove_background",
                "description": "Remove background from an image asset.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "apply_watermark",
                "description": "Apply brand watermark onto an image asset.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "export_asset",
                "description": "Export processed image asset to output.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "batch_export",
                "description": "Batch export an image asset variant to output.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "check_brand_colors",
                "description": "Check whether an image asset conforms to brand colors.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "compare_versions",
                "description": "Compare two image asset versions.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }
        ]),
        AppKind::Vector => json!([
            {
                "name": "read_svg",
                "description": "Read an SVG vector graphic file.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "list_artboards",
                "description": "List artboards in a vector graphic file.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "check_brand_palette",
                "description": "Check vector palette against brand guidelines.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "create_banner",
                "description": "Create an auto-fitted SVG campaign banner.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "output": { "type": "string" },
                        "width": { "type": "integer" },
                        "height": { "type": "integer" },
                        "background": { "type": "string" },
                        "accent": { "type": "string" },
                        "headline": { "type": "string" },
                        "subline": { "type": "string" }
                    },
                    "required": ["output", "width", "height", "background", "accent", "headline", "subline"]
                }
            },
            {
                "name": "recolor",
                "description": "Recolor an SVG vector file.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "outline_text",
                "description": "Convert SVG text layers to outlines.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "export_png_spec",
                "description": "Export PNG specification metadata for an SVG.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "create_icon_set",
                "description": "Generate a vector icon set SVG.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "output": { "type": "string" }
                    },
                    "required": ["output"]
                }
            }
        ]),
        AppKind::Film => json!([
            {
                "name": "probe_media",
                "description": "Probe media file duration, resolution and codec metadata.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "list_clips",
                "description": "List timeline clips in a project or media folder.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "generate_storyboard",
                "description": "Generate a Markdown storyboard table with shot durations.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "output": { "type": "string" },
                        "title": { "type": "string" },
                        "shots": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "shot": { "type": "string" },
                                    "duration_s": { "type": "number" },
                                    "description": { "type": "string" }
                                },
                                "required": ["shot", "duration_s", "description"]
                            }
                        }
                    },
                    "required": ["output", "title", "shots"]
                }
            },
            {
                "name": "add_subtitles",
                "description": "Write an SRT subtitle file from timed cues.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "output": { "type": "string" },
                        "cues": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "start_s": { "type": "number" },
                                    "end_s": { "type": "number" },
                                    "text": { "type": "string" }
                                },
                                "required": ["start_s", "end_s", "text"]
                            }
                        }
                    },
                    "required": ["output", "cues"]
                }
            },
            {
                "name": "cut_clip",
                "description": "Trim a video clip into output.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "render_preview",
                "description": "Render a low-res preview summary for a video project.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "export_video",
                "description": "Export final rendered video descriptor.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "check_subtitles",
                "description": "Validate SRT subtitle cues for timing and line length.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }
        ]),
        AppKind::Fig => json!([
            {
                "name": "list_frames",
                "description": "List UI frames in a FigCraft design file.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "get_frame",
                "description": "Fetch metadata for a specific UI frame.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "frame": { "type": "string" }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": "list_components",
                "description": "List design system components.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "inspect_styles",
                "description": "Inspect typography and color tokens in a FigCraft file.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "export_frame",
                "description": "Export a FigCraft frame to output.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "output": { "type": "string" }
                    },
                    "required": ["path", "output"]
                }
            },
            {
                "name": "create_frame",
                "description": "Create a new FigCraft frame specification.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "output": { "type": "string" },
                        "name": { "type": "string" }
                    },
                    "required": ["output"]
                }
            }
        ]),
        AppKind::Deck => json!([
            {
                "name": "create_deck",
                "description": "Create a Markdown presentation deck from structured slide definitions.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "output": { "type": "string", "description": "Output presentation file path" },
                        "title": { "type": "string", "description": "Deck main title" },
                        "theme": {
                            "type": "string",
                            "enum": ["corporate", "minimal", "dark"],
                            "description": "Visual theme preset"
                        },
                        "slides": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "title": { "type": "string" },
                                    "bullets": {
                                        "type": "array",
                                        "items": { "type": "string" }
                                    }
                                },
                                "required": ["title", "bullets"]
                            }
                        }
                    },
                    "required": ["output", "title", "slides"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false }
            },
            {
                "name": "read_deck",
                "description": "Read a presentation deck file from the workspace.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path to presentation deck" } },
                    "required": ["path"]
                },
                "annotations": { "readOnlyHint": true, "destructiveHint": false }
            },
            {
                "name": "add_slide",
                "description": "Append a new slide with optional layout and bullet points to a presentation deck.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Input presentation deck path" },
                        "output": { "type": "string", "description": "Output presentation deck path" },
                        "title": { "type": "string", "description": "New slide title" },
                        "layout": {
                            "type": "string",
                            "enum": ["title", "title_and_content", "two_column", "blank"],
                            "description": "Slide layout template"
                        },
                        "bullets": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Bullet points for the slide body"
                        }
                    },
                    "required": ["path", "output"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false }
            },
            {
                "name": "export_outline",
                "description": "Export a structured slide outline from a presentation deck.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Input presentation deck path" },
                        "output": { "type": "string", "description": "Output outline file path" },
                        "format": {
                            "type": "string",
                            "enum": ["markdown", "txt", "json"],
                            "description": "Output outline format"
                        }
                    },
                    "required": ["path", "output"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false }
            }
        ]),
        AppKind::Note => json!([
            {
                "name": "write_note",
                "description": "Write a Markdown note inside the workspace.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "output": { "type": "string" },
                        "title": { "type": "string" },
                        "body": { "type": "string" }
                    },
                    "required": ["output", "title", "body"]
                }
            },
            {
                "name": "read_note",
                "description": "Read a note file.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            },
            {
                "name": "list_notes",
                "description": "List notes in a workspace directory.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }
        ]),
        AppKind::Effect => json!([
            schema_tool_ann("doc_inspect", "Inspect the project overview and active composition (null when no composition is active).", json!({}), &[], true, false),
            schema_tool_ann("get_project", "Project overview: file path, dirty flag, bit depth, items, active comp id, current time (s), selected layers and undo stack.", json!({}), &[], true, false),
            schema_tool_ann("get_comp", "A composition: id, name, size, frame rate, duration, work area, background and its layers.", json!({ "comp": { "type": ["integer", "string"] } }), &[], true, false),
            schema_tool_ann("get_layer", "A layer's property tree (transform, masks, effects, text, shape contents).", json!({ "comp": { "type": ["integer", "string"] }, "depth": { "type": "integer" }, "flat": { "type": "boolean" }, "layer": { "type": ["integer", "string"] }, "time": { "type": "number" } }), &["layer"], true, false),
            schema_tool_ann("get_property", "Read one property value, keyframes and expression.", json!({ "comp": { "type": ["integer", "string"] }, "layer": { "type": ["integer", "string"] }, "path": { "type": "string" }, "time": { "type": "number" } }), &["layer", "path"], true, false),
            schema_tool_ann("set_property", "Set a property value, keyframe at time, or expression.", json!({ "comp": { "type": ["integer", "string"] }, "expression": { "type": "string" }, "layer": { "type": ["integer", "string"] }, "path": { "type": "string" }, "time": { "type": "number" }, "timeBase": { "type": "string", "enum": ["layer", "comp"] }, "value": {} }), &["layer", "path"], false, true),
            schema_tool_ann("add_keyframe", "Add keyframes to a property with optional interpolation.", json!({ "comp": { "type": ["integer", "string"] }, "interpolation": { "type": "string", "enum": ["linear", "bezier", "hold", "easyEase", "easyEaseIn", "easyEaseOut"] }, "keys": { "type": "array", "items": { "type": "object", "properties": { "time": { "type": "number" }, "value": {} }, "required": ["time"] } }, "layer": { "type": ["integer", "string"] }, "path": { "type": "string" }, "time": { "type": "number" }, "timeBase": { "type": "string", "enum": ["layer", "comp"] }, "value": {} }), &["layer", "path"], false, true),
            schema_tool_ann("add_effect", "Apply an effect to a layer and optionally set its parameters.", json!({ "comp": { "type": ["integer", "string"] }, "effect": { "type": "string" }, "layer": { "type": ["integer", "string"] }, "values": { "type": "object", "additionalProperties": true } }), &["layer", "effect"], false, true),
            schema_tool_ann("list_effects", "List registered effects with id, name, category, GPU and 32-bpc support.", json!({ "compact": { "type": "boolean" }, "filter": { "type": "string" } }), &[], true, false),
            schema_tool_ann("list_fonts", "List available font families for text layers.", json!({ "query": { "type": "string" }, "rescan": { "type": "boolean" }, "variable": { "type": "boolean" } }), &[], true, false),
            schema_tool_ann("get_state", "Current editor state plus engine capabilities summary.", json!({}), &[], true, false),
            schema_tool_ann("command_list", "List engine commands: id, label, menu path, shortcut, params doc and enabled status.", json!({ "compact": { "type": "boolean" }, "enabled_only": { "type": "boolean" }, "filter": { "type": "string" }, "schemas": { "type": "boolean" } }), &[], true, false),
            schema_tool_ann("command_run", "Run any engine command by id with JSON params.", json!({ "id": { "type": "string" }, "params": { "type": "object", "additionalProperties": true } }), &["id"], false, true),
            schema_tool_ann("command_batch", "Run commands in order, returning each result or error.", json!({ "steps": { "type": "array", "items": { "type": "object", "properties": { "id": { "type": "string" }, "params": { "type": "object" } }, "required": ["id"] } }, "stop_on_error": { "type": "boolean" } }), &["steps"], false, true),
            schema_tool_ann("render_frame", "Render a composition frame (or contact sheet for `times`) as PNG.", json!({ "columns": { "type": "integer", "minimum": 1 }, "comp": { "type": ["integer", "string"] }, "inline": { "type": "boolean" }, "labels": { "type": "boolean" }, "max_side": { "type": "integer" }, "path": { "type": "string" }, "time": { "type": "number" }, "times": { "type": "array", "items": { "type": "number" } }, "transparent": { "type": "boolean" } }), &[], true, false),
            schema_tool_ann("render_preview", "Render a composition frame preview (or contact sheet for `times`) as PNG.", json!({ "columns": { "type": "integer", "minimum": 1 }, "comp": { "type": ["integer", "string"] }, "labels": { "type": "boolean" }, "max_side": { "type": "integer" }, "time": { "type": "number" }, "times": { "type": "array", "items": { "type": "number" } }, "transparent": { "type": "boolean" } }), &[], true, false),
            schema_tool_ann("open_project", "Open a project (.ecproj path, demo: true, or new: true).", json!({ "demo": { "type": "boolean" }, "new": { "type": "boolean" }, "path": { "type": "string" } }), &[], false, true),
            schema_tool_ann("save_project", "Save the project to its current file or to `path` (.ecproj).", json!({ "path": { "type": "string" } }), &[], false, false),
            schema_tool_ann("agent_folders", "Return read_folder and write_folder configured for agent file access.", json!({}), &[], true, false),
        ]),
        _ => return None,
    };
    Some(list)
}

pub fn handle_extended_tool_call(
    app: AppKind,
    name: &str,
    args: &Value,
) -> Option<Result<Value, String>> {
    let res = match (app, name) {
        (AppKind::Cad, "read_drawing") => cad_read_drawing(args),
        (AppKind::Cad, "list_layers") => cad_list_layers(args),
        (AppKind::Cad, "list_blocks") => cad_list_blocks(args),
        (AppKind::Cad, "get_title_block") => cad_get_title_block(args),
        (AppKind::Cad, "measure_entities") => cad_measure_entities(args),
        (AppKind::Cad, "find_text") => cad_find_text(args),
        (AppKind::Cad, "list_xrefs") => require_str(args, "path").map(|_| json!({ "xrefs": [] })),
        (AppKind::Cad, "check_drawing_standards") => cad_check_standards(args),
        (AppKind::Cad, "extract_quantities") => cad_extract_quantities(args),
        (AppKind::Cad, "write_markup") => cad_write_markup(args),
        (AppKind::Cad, "draw_polyline") => cad_draw_polyline(args),
        (AppKind::Cad, "delete_layer") => cad_delete_layer(args),
        (AppKind::Cad, "export_sheet_summary")
        | (AppKind::Cad, "purge_unused") => passthrough_copy(args),

        (AppKind::Solid, "read_model")
        | (AppKind::Solid, "list_parts")
        | (AppKind::Solid, "get_material")
        | (AppKind::Solid, "mass_properties")
        | (AppKind::Solid, "check_interference")
        | (AppKind::Solid, "list_features") => {
            require_str(args, "path").and_then(solid_inspect_parts)
        }
        (AppKind::Solid, "export_bom") => solid_export_bom(args),
        (AppKind::Solid, "section_view") => passthrough_copy(args),

        (AppKind::Photo, "get_image_info") => photo_get_image_info(args),
        (AppKind::Photo, "resize_image") => photo_resize_image(args),
        (AppKind::Photo, "list_layers")
        | (AppKind::Photo, "inspect_colors")
        | (AppKind::Photo, "check_brand_colors")
        | (AppKind::Photo, "compare_versions") => {
            require_str(args, "path").map(|p| json!({ "path": p, "ok": true, "note": "mock" }))
        }
        (AppKind::Photo, "crop_image")
        | (AppKind::Photo, "adjust_color")
        | (AppKind::Photo, "remove_background")
        | (AppKind::Photo, "apply_watermark")
        | (AppKind::Photo, "export_asset")
        | (AppKind::Photo, "batch_export") => passthrough_copy(args),

        (AppKind::Vector, "create_banner") => vector_create_banner(args),
        (AppKind::Vector, "read_svg")
        | (AppKind::Vector, "list_artboards")
        | (AppKind::Vector, "check_brand_palette") => {
            require_str(args, "path").map(|p| json!({ "path": p, "ok": true, "note": "mock" }))
        }
        (AppKind::Vector, "recolor")
        | (AppKind::Vector, "outline_text")
        | (AppKind::Vector, "export_png_spec") => passthrough_copy(args),
        (AppKind::Vector, "create_icon_set") => {
            require_str(args, "output").and_then(|out| write_simple_file(out, "<svg width=\"64\" height=\"64\" viewBox=\"0 0 64 64\" xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"64\" height=\"64\" fill=\"#C8102E\"/></svg>\n"))
        }

        (AppKind::Film, "add_subtitles") => film_add_subtitles(args),
        (AppKind::Film, "generate_storyboard") => film_generate_storyboard(args),
        (AppKind::Film, "probe_media")
        | (AppKind::Film, "list_clips")
        | (AppKind::Film, "check_subtitles") => {
            require_str(args, "path").map(|p| json!({ "path": p, "ok": true, "note": "mock" }))
        }
        (AppKind::Film, "cut_clip")
        | (AppKind::Film, "render_preview")
        | (AppKind::Film, "export_video") => passthrough_copy(args),

        (AppKind::Fig, "list_frames")
        | (AppKind::Fig, "get_frame")
        | (AppKind::Fig, "list_components")
        | (AppKind::Fig, "inspect_styles") => {
            require_str(args, "path").map(|p| json!({ "path": p, "ok": true, "note": "mock" }))
        }
        (AppKind::Fig, "export_frame") => passthrough_copy(args),
        (AppKind::Fig, "create_frame") => require_str(args, "output")
            .and_then(|out| write_simple_file(out, "# FigCraft Frame\n\nMock frame spec.\n")),

        (AppKind::Deck, "create_deck") => deck_create_deck(args),
        (AppKind::Deck, "read_deck") => {
            require_str(args, "path").and_then(|p| fs::read_to_string(p).map(|c| json!({ "path": p, "content": c })).map_err(|e| format!("failed to read `{p}`: {e}")))
        }
        (AppKind::Deck, "add_slide") => deck_add_slide(args),
        (AppKind::Deck, "export_outline") => passthrough_copy(args),

        (AppKind::Note, "write_note") => note_write_note(args),
        (AppKind::Note, "read_note") => {
            require_str(args, "path").and_then(|p| fs::read_to_string(p).map(|c| json!({ "path": p, "content": c })).map_err(|e| format!("failed to read `{p}`: {e}")))
        }
        (AppKind::Note, "list_notes") => {
            require_str(args, "path").map(|p| json!({ "path": p, "notes": [] }))
        }

        _ => return None,
    };
    Some(res)
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing `{key}` argument"))
}

fn ensure_parent(output: &str) -> Result<(), String> {
    if let Some(parent) = Path::new(output).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create parent dir: {e}"))?;
    }
    Ok(())
}

fn write_simple_file(output: &str, content: &str) -> Result<Value, String> {
    ensure_parent(output)?;
    fs::write(output, content).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({ "output": output, "bytes": content.len() }))
}

fn passthrough_copy(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let output = require_str(args, "output")?;
    let content = fs::read(path).map_err(|e| format!("failed to read `{path}`: {e}"))?;
    ensure_parent(output)?;
    fs::write(output, &content).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({ "output": output, "bytes": content.len(), "note": "mock" }))
}

// --- CAD Drawing Parser & Handlers ---

#[derive(Debug, Default)]
struct ParsedDrawing {
    title: Option<Vec<(String, String)>>,
    layers: Vec<String>,
    blocks: Vec<(String, Vec<(String, String)>)>,
    lines: Vec<Vec<(String, String)>>,
    texts: Vec<Vec<(String, String)>>,
    dims: Vec<Vec<(String, String)>>,
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

fn parse_semicolon_kvs(rest: &str) -> Vec<(String, String)> {
    rest.split(';')
        .filter_map(|part| {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (k, v) = trimmed.split_once('=')?;
            Some((k.trim().to_string(), unquote(v)))
        })
        .collect()
}

fn parse_space_kvs(rest: &str) -> Vec<(String, String)> {
    let mut kvs = Vec::new();
    let mut chars = rest.chars().peekable();
    while chars.peek().is_some() {
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                chars.next();
            } else {
                break;
            }
        }
        if chars.peek().is_none() {
            break;
        }
        let mut token = String::new();
        let mut in_quotes = false;
        for c in chars.by_ref() {
            if c == '"' {
                in_quotes = !in_quotes;
                token.push(c);
            } else if c.is_whitespace() && !in_quotes {
                break;
            } else {
                token.push(c);
            }
        }
        if let Some((k, v)) = token.split_once('=') {
            kvs.push((k.trim().to_string(), unquote(v)));
        }
    }
    kvs
}

fn kv_get<'a>(kvs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    kvs.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

fn parse_cad_drawing(path: &str) -> Result<ParsedDrawing, String> {
    let content = fs::read_to_string(path).map_err(|e| format!("failed to read `{path}`: {e}"))?;
    let mut parsed = ParsedDrawing::default();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (kind, rest) = match line.split_once(char::is_whitespace) {
            Some((k, r)) => (k.trim(), r.trim()),
            None => (line, ""),
        };
        match kind.to_ascii_uppercase().as_str() {
            "TITLE" => {
                parsed.title = Some(parse_semicolon_kvs(rest));
            }
            "LAYER" => {
                if !rest.is_empty() {
                    let layer_name = rest.split_whitespace().next().unwrap_or(rest).to_string();
                    parsed.layers.push(layer_name);
                }
            }
            "BLOCK" => {
                let (name, kv_part) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                parsed
                    .blocks
                    .push((name.trim().to_string(), parse_space_kvs(kv_part)));
            }
            "LINE" => {
                parsed.lines.push(parse_space_kvs(rest));
            }
            "TEXT" => {
                parsed.texts.push(parse_space_kvs(rest));
            }
            "DIM" => {
                parsed.dims.push(parse_space_kvs(rest));
            }
            _ => {}
        }
    }
    Ok(parsed)
}

fn evaluate_cad_standards(parsed: &ParsedDrawing) -> (String, Vec<Value>) {
    let mut violations = Vec::new();
    let mut drawing_no = "UNKNOWN".to_string();

    match &parsed.title {
        None => {
            violations.push(json!({
                "code": "TITLE_MISSING",
                "location": "TITLE",
                "message": "Thieu dong khai bao khung ten TITLE."
            }));
        }
        Some(title_kvs) => {
            if let Some(dno) = kv_get(title_kvs, "drawing_no")
                && !dno.trim().is_empty()
            {
                drawing_no = dno.trim().to_string();
            }
            for req in [
                "drawing_no",
                "project",
                "scale",
                "units",
                "author",
                "revision",
            ] {
                let empty = kv_get(title_kvs, req)
                    .map(|v| v.trim().is_empty())
                    .unwrap_or(true);
                if empty {
                    violations.push(json!({
                        "code": "TITLE_EMPTY_FIELD",
                        "location": format!("TITLE.{req}"),
                        "message": format!("Truong `{req}` trong khung ten dang de trong.")
                    }));
                }
            }
            if let Some(units) = kv_get(title_kvs, "units")
                && !units.trim().is_empty()
                && !units.trim().eq_ignore_ascii_case("mm")
            {
                violations.push(json!({
                    "code": "INVALID_UNITS",
                    "location": "TITLE.units",
                    "message": format!("Don vi `{units}` khong dung chuan mm.")
                }));
            }
            if let Some(scale) = kv_get(title_kvs, "scale")
                && !scale.trim().is_empty()
                && !matches!(scale.trim(), "1:50" | "1:100" | "1:200" | "1:500")
            {
                violations.push(json!({
                    "code": "INVALID_SCALE",
                    "location": "TITLE.scale",
                    "message": format!("Ty le `{scale}` khong nam trong tap chuan 1:50, 1:100, 1:200, 1:500.")
                }));
            }
        }
    }

    let declared: BTreeSet<String> = parsed.layers.iter().cloned().collect();
    for layer in &parsed.layers {
        let valid_prefix = ["A-", "S-", "M-", "E-"]
            .iter()
            .any(|p| layer.starts_with(p));
        if !valid_prefix {
            violations.push(json!({
                "code": "INVALID_LAYER_PREFIX",
                "location": format!("LAYER {layer}"),
                "message": format!("Ten layer `{layer}` phai bat dau bang A-, S-, M- hoac E-.")
            }));
        }
    }

    let check_entity_layer = |kind: &str, kvs: &[(String, String)]| -> Option<Value> {
        if let Some(layer) = kv_get(kvs, "layer")
            && !declared.contains(layer)
        {
            Some(json!({
                "code": "UNDECLARED_LAYER",
                "location": format!("{kind} layer={layer}"),
                "message": format!("Doi tuong {kind} su dung layer `{layer}` chua duoc khai bao.")
            }))
        } else {
            None
        }
    };

    for (name, kvs) in &parsed.blocks {
        if let Some(v) = check_entity_layer(&format!("BLOCK {name}"), kvs) {
            violations.push(v);
        }
    }
    for kvs in &parsed.lines {
        if let Some(v) = check_entity_layer("LINE", kvs) {
            violations.push(v);
        }
    }
    for kvs in &parsed.dims {
        if let Some(v) = check_entity_layer("DIM", kvs) {
            violations.push(v);
        }
    }
    for kvs in &parsed.texts {
        if let Some(v) = check_entity_layer("TEXT", kvs) {
            violations.push(v);
        }
        if let Some(val) = kv_get(kvs, "value")
            && val.contains("[TODO]")
        {
            violations.push(json!({
                "code": "UNRESOLVED_PLACEHOLDER",
                "location": "TEXT",
                "message": "Ghi chu con placeholder TODO chua xu ly."
            }));
        }
    }

    (drawing_no, violations)
}

fn cad_read_drawing(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let parsed = parse_cad_drawing(path)?;
    Ok(json!({
        "path": path,
        "layers": parsed.layers,
        "block_count": parsed.blocks.len(),
        "line_count": parsed.lines.len(),
        "text_count": parsed.texts.len(),
        "dim_count": parsed.dims.len(),
    }))
}

fn cad_list_layers(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let parsed = parse_cad_drawing(path)?;
    Ok(json!({ "layers": parsed.layers }))
}

fn cad_list_blocks(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let parsed = parse_cad_drawing(path)?;
    let blocks: Vec<Value> = parsed
        .blocks
        .iter()
        .map(|(name, kvs)| {
            json!({
                "name": name,
                "layer": kv_get(kvs, "layer").unwrap_or(""),
                "count": kv_get(kvs, "count").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            })
        })
        .collect();
    Ok(json!({ "blocks": blocks }))
}

fn cad_get_title_block(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let parsed = parse_cad_drawing(path)?;
    let map: serde_json::Map<String, Value> = parsed
        .title
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, json!(v)))
        .collect();
    Ok(Value::Object(map))
}

fn cad_measure_entities(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let parsed = parse_cad_drawing(path)?;
    let total_mm: f64 = parsed
        .lines
        .iter()
        .filter_map(|kvs| kv_get(kvs, "length_mm").and_then(|v| v.parse::<f64>().ok()))
        .sum();
    Ok(json!({ "line_count": parsed.lines.len(), "total_length_mm": total_mm }))
}

fn cad_find_text(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
    let parsed = parse_cad_drawing(path)?;
    let matches: Vec<Value> = parsed
        .texts
        .iter()
        .filter_map(|kvs| {
            let v = kv_get(kvs, "value")?;
            if query.is_empty() || v.to_lowercase().contains(&query.to_lowercase()) {
                Some(json!({ "layer": kv_get(kvs, "layer").unwrap_or(""), "value": v }))
            } else {
                None
            }
        })
        .collect();
    Ok(json!({ "matches": matches }))
}

fn cad_check_standards(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let parsed = parse_cad_drawing(path)?;
    let (drawing_no, violations) = evaluate_cad_standards(&parsed);
    Ok(json!({
        "drawing_no": drawing_no,
        "violation_count": violations.len(),
        "violations": violations,
    }))
}

fn cad_extract_quantities(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let parsed = parse_cad_drawing(path)?;
    let mut rows = Vec::new();
    for (name, kvs) in &parsed.blocks {
        let count = kv_get(kvs, "count")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        rows.push(json!({
            "item": name,
            "qty": count,
            "unit": "cai",
        }));
    }
    let wall_mm: f64 = parsed
        .lines
        .iter()
        .filter(|kvs| kv_get(kvs, "layer") == Some("A-WALL"))
        .filter_map(|kvs| kv_get(kvs, "length_mm").and_then(|s| s.parse::<f64>().ok()))
        .sum();
    if wall_mm > 0.0 {
        rows.push(json!({
            "item": "WALL_A-WALL_m",
            "qty": wall_mm / 1000.0,
            "unit": "m",
        }));
    }
    Ok(json!({ "rows": rows }))
}

fn cad_write_markup(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let output = require_str(args, "output")?;
    let parsed = parse_cad_drawing(path)?;
    let (drawing_no, violations) = evaluate_cad_standards(&parsed);
    ensure_parent(output)?;

    let mut md = format!("# Bien ban kiem tra ban ve {drawing_no}\n\n");
    md.push_str("| # | Ma loi | Vi tri | Mo ta |\n|---:|---|---|---|\n");
    if violations.is_empty() {
        md.push_str("| 1 | NONE | - | Khong phat hien loi tieu chuan |\n");
    } else {
        for (idx, v) in violations.iter().enumerate() {
            let code = v.get("code").and_then(|x| x.as_str()).unwrap_or("-");
            let loc = v.get("location").and_then(|x| x.as_str()).unwrap_or("-");
            let msg = v.get("message").and_then(|x| x.as_str()).unwrap_or("-");
            md.push_str(&format!("| {} | {} | {} | {} |\n", idx + 1, code, loc, msg));
        }
    }
    md.push_str(&format!(
        "\nKet luan: Phat hien {} loi tieu chuan ban ve.\n",
        violations.len()
    ));

    fs::write(output, &md).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({
        "output": output,
        "drawing_no": drawing_no,
        "violation_count": violations.len(),
    }))
}

fn cad_draw_polyline(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let output = require_str(args, "output")?;
    let layer = require_str(args, "layer")?;
    let points = args
        .get("points")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing `points` array".to_string())?;
    if points.len() < 2 {
        return Err("`points` must contain at least 2 vertices".to_string());
    }
    let closed = args.get("closed").and_then(|v| v.as_bool()).unwrap_or(false);

    let mut content =
        fs::read_to_string(path).map_err(|e| format!("failed to read `{path}`: {e}"))?;
    if !content.ends_with('\n') {
        content.push('\n');
    }

    let mut total_len = 0.0_f64;
    let mut coords: Vec<(f64, f64)> = Vec::with_capacity(points.len());
    for pt in points {
        let x = pt
            .get("x")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| "polyline point missing numeric `x`".to_string())?;
        let y = pt
            .get("y")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| "polyline point missing numeric `y`".to_string())?;
        coords.push((x, y));
    }
    for seg in coords.windows(2) {
        let dx = seg[1].0 - seg[0].0;
        let dy = seg[1].1 - seg[0].1;
        total_len += (dx * dx + dy * dy).sqrt();
    }
    if closed && let (Some(first), Some(last)) = (coords.first(), coords.last()) {
        let dx = first.0 - last.0;
        let dy = first.1 - last.1;
        total_len += (dx * dx + dy * dy).sqrt();
    }

    content.push_str(&format!(
        "LINE layer={layer} length_mm={total_len:.2} vertices={}\n",
        coords.len()
    ));
    ensure_parent(output)?;
    fs::write(output, &content).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({
        "output": output,
        "layer": layer,
        "vertex_count": coords.len(),
        "total_length_mm": total_len,
    }))
}

fn cad_delete_layer(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let output = require_str(args, "output")?;
    let layer = require_str(args, "layer")?;
    let mode = args
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("remove_entities");

    let content =
        fs::read_to_string(path).map_err(|e| format!("failed to read `{path}`: {e}"))?;
    let mut out_lines = Vec::new();
    let layer_attr = format!("layer={layer}");

    for raw in content.lines() {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("LAYER")
            && rest.split_whitespace().next() == Some(layer)
        {
            continue;
        }
        if trimmed.contains(&layer_attr) {
            if mode == "reassign_to_0" {
                out_lines.push(raw.replace(&layer_attr, "layer=0"));
            }
            continue;
        }
        out_lines.push(raw.to_string());
    }

    let mut updated = out_lines.join("\n");
    updated.push('\n');
    ensure_parent(output)?;
    fs::write(output, &updated).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({
        "output": output,
        "deleted_layer": layer,
        "mode": mode,
    }))
}

// --- Solid Handlers ---

fn parse_solid_parts(path: &str) -> Result<Vec<(String, String, u64, f64)>, String> {
    let content = fs::read_to_string(path).map_err(|e| format!("failed to read `{path}`: {e}"))?;
    let mut parts = Vec::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("PART") {
            let kvs = parse_semicolon_kvs(rest.trim());
            let name = kv_get(&kvs, "name").unwrap_or("Part").to_string();
            let material = kv_get(&kvs, "material").unwrap_or("Steel").to_string();
            let qty = kv_get(&kvs, "qty")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(1);
            let mass_kg = kv_get(&kvs, "mass_kg")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0);
            parts.push((name, material, qty, mass_kg));
        }
    }
    Ok(parts)
}

fn solid_inspect_parts(path: &str) -> Result<Value, String> {
    let parts = parse_solid_parts(path)?;
    let total_mass: f64 = parts.iter().map(|(_, _, q, m)| (*q as f64) * *m).sum();
    let list: Vec<Value> = parts
        .iter()
        .map(|(n, mat, q, m)| json!({ "name": n, "material": mat, "qty": q, "mass_kg": m }))
        .collect();
    Ok(json!({ "path": path, "parts": list, "total_mass_kg": total_mass }))
}

fn solid_export_bom(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let output = require_str(args, "output")?;
    let parts = parse_solid_parts(path)?;
    ensure_parent(output)?;
    let mut csv = String::from("part,material,qty,mass_kg\n");
    for (name, material, qty, mass_kg) in &parts {
        csv.push_str(&format!("{name},{material},{qty},{mass_kg:.3}\n"));
    }
    fs::write(output, &csv).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({ "output": output, "row_count": parts.len() }))
}

// --- Vector & Photo SVG Handlers ---

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn vector_create_banner(args: &Value) -> Result<Value, String> {
    let output = require_str(args, "output")?;
    let w = args
        .get("width")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "missing `width` integer".to_string())?
        .max(1);
    let h = args
        .get("height")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "missing `height` integer".to_string())?
        .max(1);
    let background = require_str(args, "background")?;
    let accent = require_str(args, "accent")?;
    let headline = require_str(args, "headline")?;
    let subline = require_str(args, "subline")?;

    let head_chars = headline.chars().count().max(1) as f64;
    let head_fs = (0.9 * (w as f64) / (0.6 * head_chars))
        .floor()
        .clamp(12.0, 96.0) as u64;
    let sub_chars = subline.chars().count().max(1) as f64;
    let sub_fs = (0.9 * (w as f64) / (0.6 * sub_chars))
        .floor()
        .clamp(10.0, 48.0) as u64;

    let bar_h = (h / 12).max(8);
    let cx = w / 2;
    let head_y = (h as f64 * 0.45) as u64;
    let sub_y = (h as f64 * 0.62) as u64;

    let svg = format!(
        "<svg width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" xmlns=\"http://www.w3.org/2000/svg\">\n  <rect width=\"{w}\" height=\"{h}\" fill=\"{}\" />\n  <rect x=\"0\" y=\"{}\" width=\"{w}\" height=\"{bar_h}\" fill=\"{}\" />\n  <text x=\"{cx}\" y=\"{head_y}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"{head_fs}\" font-weight=\"700\" fill=\"#FFFFFF\">{}</text>\n  <text x=\"{cx}\" y=\"{sub_y}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"{sub_fs}\" fill=\"{}\">{}</text>\n</svg>\n",
        xml_escape(background),
        h.saturating_sub(bar_h),
        xml_escape(accent),
        xml_escape(headline),
        xml_escape(accent),
        xml_escape(subline),
    );
    ensure_parent(output)?;
    fs::write(output, &svg).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({
        "output": output,
        "width": w,
        "height": h,
        "headline_font_size": head_fs,
        "subline_font_size": sub_fs,
    }))
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn replace_or_insert_attr(tag: &str, name: &str, value: &str) -> String {
    let needle = format!("{name}=\"");
    if let Some(start) = tag.find(&needle) {
        let val_start = start + needle.len();
        if let Some(rel_end) = tag[val_start..].find('"') {
            let mut out = String::with_capacity(tag.len() + value.len());
            out.push_str(&tag[..val_start]);
            out.push_str(value);
            out.push_str(&tag[val_start + rel_end..]);
            return out;
        }
    }
    if let Some(close) = tag.rfind('>') {
        let mut out = String::with_capacity(tag.len() + name.len() + value.len() + 4);
        out.push_str(&tag[..close]);
        out.push_str(&format!(" {name}=\"{value}\""));
        out.push_str(&tag[close..]);
        return out;
    }
    tag.to_string()
}

fn photo_get_image_info(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let content = fs::read_to_string(path).map_err(|e| format!("failed to read `{path}`: {e}"))?;
    let svg_start = content
        .find("<svg")
        .ok_or_else(|| "missing <svg> root element".to_string())?;
    let svg_end = content[svg_start..]
        .find('>')
        .map(|i| svg_start + i + 1)
        .ok_or_else(|| "malformed <svg> tag".to_string())?;
    let root_tag = &content[svg_start..svg_end];
    let width = extract_attr(root_tag, "width")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let height = extract_attr(root_tag, "height")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let view_box = extract_attr(root_tag, "viewBox").unwrap_or_default();
    Ok(json!({
        "path": path,
        "width": width,
        "height": height,
        "viewBox": view_box,
    }))
}

fn photo_resize_image(args: &Value) -> Result<Value, String> {
    let path = require_str(args, "path")?;
    let output = require_str(args, "output")?;
    let width = args
        .get("width")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "missing `width` integer".to_string())?
        .max(1);
    let height = args
        .get("height")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "missing `height` integer".to_string())?
        .max(1);

    let content = fs::read_to_string(path).map_err(|e| format!("failed to read `{path}`: {e}"))?;
    let svg_start = content
        .find("<svg")
        .ok_or_else(|| "missing <svg> root element".to_string())?;
    let svg_end = content[svg_start..]
        .find('>')
        .map(|i| svg_start + i + 1)
        .ok_or_else(|| "malformed <svg> tag".to_string())?;
    let mut root_tag = content[svg_start..svg_end].to_string();
    root_tag = replace_or_insert_attr(&root_tag, "width", &width.to_string());
    root_tag = replace_or_insert_attr(&root_tag, "height", &height.to_string());
    root_tag = replace_or_insert_attr(&root_tag, "preserveAspectRatio", "xMidYMid meet");

    let mut updated = String::with_capacity(content.len() + 48);
    updated.push_str(&content[..svg_start]);
    updated.push_str(&root_tag);
    updated.push_str(&content[svg_end..]);

    ensure_parent(output)?;
    fs::write(output, &updated).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({
        "output": output,
        "width": width,
        "height": height,
    }))
}

// --- Film, Deck, Note Handlers ---

fn format_srt_time(secs: f64) -> String {
    let clamped = secs.max(0.0);
    let total_ms = (clamped * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    let s = total_s % 60;
    let m = (total_s / 60) % 60;
    let h = total_s / 3600;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

fn film_add_subtitles(args: &Value) -> Result<Value, String> {
    let output = require_str(args, "output")?;
    let cues = args
        .get("cues")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing `cues` array".to_string())?;
    ensure_parent(output)?;
    let mut srt = String::new();
    for (idx, cue) in cues.iter().enumerate() {
        let start_s = cue.get("start_s").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let end_s = cue
            .get("end_s")
            .and_then(|v| v.as_f64())
            .unwrap_or(start_s + 1.0);
        let text = cue.get("text").and_then(|v| v.as_str()).unwrap_or("");
        srt.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            idx + 1,
            format_srt_time(start_s),
            format_srt_time(end_s),
            text.trim()
        ));
    }
    fs::write(output, &srt).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({ "output": output, "cue_count": cues.len() }))
}

fn film_generate_storyboard(args: &Value) -> Result<Value, String> {
    let output = require_str(args, "output")?;
    let title = require_str(args, "title")?;
    let shots = args
        .get("shots")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing `shots` array".to_string())?;
    ensure_parent(output)?;
    let mut md = format!("# Storyboard: {title}\n\n");
    md.push_str("| Shot | Thoi luong (s) | Mo ta |\n|---|---:|---|\n");
    let mut total_s = 0.0_f64;
    for s in shots {
        let shot = s.get("shot").and_then(|v| v.as_str()).unwrap_or("-");
        let dur = s.get("duration_s").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let desc = s.get("description").and_then(|v| v.as_str()).unwrap_or("-");
        total_s += dur;
        md.push_str(&format!("| {shot} | {dur:.1} | {desc} |\n"));
    }
    md.push_str(&format!("\nTong thoi luong: {total_s:.1} giay.\n"));
    fs::write(output, &md).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({ "output": output, "total_duration_s": total_s }))
}

fn deck_create_deck(args: &Value) -> Result<Value, String> {
    let output = require_str(args, "output")?;
    let title = require_str(args, "title")?;
    let slides = args
        .get("slides")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing `slides` array".to_string())?;
    ensure_parent(output)?;
    let mut md = format!("# {title}\n\n");
    for (idx, slide) in slides.iter().enumerate() {
        let stitle = slide
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Slide");
        md.push_str(&format!("## Slide {}: {stitle}\n\n", idx + 1));
        if let Some(bullets) = slide.get("bullets").and_then(|v| v.as_array()) {
            for b in bullets {
                if let Some(line) = b.as_str() {
                    md.push_str(&format!("- {line}\n"));
                }
            }
        }
        md.push('\n');
    }
    fs::write(output, &md).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({ "output": output, "slide_count": slides.len() }))
}

fn deck_add_slide(args: &Value) -> Result<Value, String> {
    let has_slide_fields = args.get("title").is_some() || args.get("bullets").is_some();
    if !has_slide_fields {
        return passthrough_copy(args);
    }
    let path = require_str(args, "path")?;
    let output = require_str(args, "output")?;
    let mut content =
        fs::read_to_string(path).map_err(|e| format!("failed to read `{path}`: {e}"))?;
    if !content.ends_with('\n') {
        content.push('\n');
    }
    let title = args
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("New Slide");
    let layout = args
        .get("layout")
        .and_then(|v| v.as_str())
        .unwrap_or("title_and_content");
    content.push_str(&format!("\n## {title} ({layout})\n\n"));
    if let Some(bullets) = args.get("bullets").and_then(|v| v.as_array()) {
        for b in bullets {
            if let Some(line) = b.as_str() {
                content.push_str(&format!("- {line}\n"));
            }
        }
    }
    ensure_parent(output)?;
    fs::write(output, &content).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({ "output": output, "added_title": title, "layout": layout }))
}

fn note_write_note(args: &Value) -> Result<Value, String> {
    let output = require_str(args, "output")?;
    let title = require_str(args, "title")?;
    let body = require_str(args, "body")?;
    write_simple_file(output, &format!("# {title}\n\n{body}\n"))
}

// --- Real ArtCraft CLI Schema & Lifecycle Aliases ---

fn schema_tool_ann(
    name: &str,
    desc: &str,
    props: Value,
    required: &[&str],
    read_only: bool,
    destructive: bool,
) -> Value {
    json!({
        "name": name,
        "description": desc,
        "inputSchema": {
            "type": "object",
            "properties": props,
            "required": required
        },
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": destructive
        }
    })
}

pub fn real_artcraft_schema_tools(app: AppKind) -> Option<Vec<Value>> {
    let tools = match app {
        AppKind::Word => vec![
            schema_tool_ann("new_document", "Create a new WordCraft document in memory.", json!({}), &[], false, false),
            schema_tool_ann("open_document", "Open an existing document.", json!({ "path": { "type": "string" } }), &["path"], true, false),
            schema_tool_ann("list_documents", "List open WordCraft documents.", json!({}), &[], true, false),
            schema_tool_ann("type_text", "Insert text into the active document.", json!({ "doc": { "type": "string" }, "text": { "type": "string" } }), &["text"], false, false),
            schema_tool_ann("get_text", "Get plain text of the active document.", json!({ "doc": { "type": "string" } }), &[], true, false),
            schema_tool_ann("list_commands", "List WordCraft meta-commands.", json!({ "query": { "type": "string" } }), &[], true, false),
            schema_tool_ann("execute", "Execute a WordCraft command.", json!({ "command": { "type": "string" }, "params": { "type": "object" }, "doc": { "type": "string" } }), &["command"], false, false),
            schema_tool_ann("save_document", "Save the active document to disk (.docx/.md).", json!({ "doc": { "type": "string" }, "path": { "type": "string" } }), &["path"], false, false),
        ],
        AppKind::Grid => vec![
            schema_tool_ann("new_workbook", "Create a new GridCraft workbook.", json!({}), &[], false, false),
            schema_tool_ann("open_workbook", "Open an existing workbook.", json!({ "path": { "type": "string" } }), &["path"], true, false),
            schema_tool_ann("write_range", "Write a 2D values array to an A1 range.", json!({ "doc": { "type": "string" }, "range": { "type": "string" }, "values": { "type": "array" }, "value_input_option": { "type": "string", "enum": ["raw", "user_entered"] } }), &["range", "values"], false, false),
            schema_tool_ann("read_range", "Read values from an A1 range.", json!({ "doc": { "type": "string" }, "range": { "type": "string" } }), &["range"], true, false),
            schema_tool_ann("list_commands", "List GridCraft meta-commands.", json!({ "query": { "type": "string" } }), &[], true, false),
            schema_tool_ann("execute_command", "Execute a GridCraft command.", json!({ "command": { "type": "string" }, "params": { "type": "object" }, "doc": { "type": "string" } }), &["command"], false, false),
            schema_tool_ann("save_workbook", "Save workbook to .xlsx or .csv.", json!({ "doc": { "type": "string" }, "path": { "type": "string" } }), &["path"], false, false),
        ],
        AppKind::Deck => vec![
            schema_tool_ann("new_presentation", "Create a new DeckCraft presentation.", json!({}), &[], false, false),
            schema_tool_ann("open_presentation", "Open an existing presentation.", json!({ "path": { "type": "string" } }), &["path"], true, false),
            schema_tool_ann("list_commands", "List DeckCraft commands.", json!({ "query": { "type": "string" } }), &[], true, false),
            schema_tool_ann("run_command", "Run a DeckCraft command.", json!({ "command": { "type": "string" }, "params": { "type": "object" } }), &["command"], false, false),
            schema_tool_ann("save_presentation", "Save presentation to .pptx or .deckcraft.", json!({ "path": { "type": "string" } }), &["path"], false, false),
        ],
        AppKind::Pdf => vec![
            schema_tool_ann("doc_open", "Open a PDF document (supports #page=N).", json!({ "path": { "type": "string" } }), &["path"], true, false),
            schema_tool_ann("doc_info", "Inspect open PDF document metadata.", json!({ "doc": { "type": "string" } }), &["doc"], true, false),
            schema_tool_ann("text_extract", "Extract text from an open PDF.", json!({ "doc": { "type": "string" }, "page": { "type": "integer" } }), &["doc"], true, false),
            schema_tool_ann("tool_search", "Search PdfCraft compact tools.", json!({ "query": { "type": "string" }, "category": { "type": "string" } }), &[], true, false),
            schema_tool_ann("tool_call", "Invoke any PdfCraft tool by name.", json!({ "name": { "type": "string" }, "arguments": { "type": "object" } }), &["name"], false, false),
            schema_tool_ann("command_list", "List PdfCraft commands.", json!({}), &[], true, false),
            schema_tool_ann("command_run", "Run a PdfCraft command.", json!({ "id": { "type": "string" }, "params": { "type": "object" } }), &["id"], false, false),
            schema_tool_ann("doc_save", "Save open PDF document to path.", json!({ "doc": { "type": "string" }, "path": { "type": "string" } }), &["doc", "path"], false, false),
            schema_tool_ann("doc_close", "Close open PDF document handle.", json!({ "doc": { "type": "string" } }), &["doc"], false, false),
        ],
        AppKind::Cad => vec![
            schema_tool_ann("new_drawing", "Create a new CADCraft drawing.", json!({ "metric": { "type": "boolean" } }), &[], false, false),
            schema_tool_ann("open", "Open a CAD drawing file.", json!({ "path": { "type": "string" } }), &["path"], true, false),
            schema_tool_ann("command_line", "Run AutoCAD-syntax command line text.", json!({ "text": { "type": "string" } }), &["text"], false, false),
            schema_tool_ann("list_commands", "List CADCraft commands.", json!({ "query": { "type": "string" } }), &[], true, false),
            schema_tool_ann("execute", "Execute a CADCraft command.", json!({ "command": { "type": "string" }, "params": { "type": "object" } }), &["command"], false, false),
            schema_tool_ann("save", "Save CAD drawing (.dxf/.dwg/.svg/.pdf).", json!({ "path": { "type": "string" } }), &["path"], false, false),
        ],
        AppKind::Fig => vec![
            schema_tool_ann("open_file", "Open a FigCraft design file.", json!({ "path": { "type": "string" } }), &["path"], true, false),
            schema_tool_ann("list_commands", "List FigCraft commands.", json!({ "query": { "type": "string" } }), &[], true, false),
            schema_tool_ann("run_command", "Run a FigCraft command.", json!({ "command": { "type": "string" }, "params": { "type": "object" } }), &["command"], false, false),
            schema_tool_ann("batch", "Run atomic FigCraft batch commands.", json!({ "commands": { "type": "array" } }), &["commands"], false, false),
            schema_tool_ann("save_file", "Save FigCraft file.", json!({ "path": { "type": "string" } }), &["path"], false, false),
        ],
        AppKind::Effect => vec![
            schema_tool_ann("list_commands", "List engine commands: id, label, menu path, shortcut, params doc and enabled status.", json!({ "compact": { "type": "boolean" }, "enabled_only": { "type": "boolean" }, "filter": { "type": "string" }, "schemas": { "type": "boolean" } }), &[], true, false),
            schema_tool_ann("describe_command", "Describe one engine command in full including JSON Schema.", json!({ "command": { "type": "string" }, "id": { "type": "string" } }), &[], true, false),
            schema_tool_ann("execute_command", "Run any engine command by id with JSON params.", json!({ "command": { "type": "string" }, "id": { "type": "string" }, "params": { "type": "object", "additionalProperties": true } }), &[], false, true),
            schema_tool_ann("batch", "Run several engine commands in one call as ONE undo step.", json!({ "atomic": { "type": "boolean" }, "label": { "type": "string" }, "steps": { "type": "array", "items": { "type": "object", "properties": { "command": { "type": "string" }, "params": { "type": "object", "additionalProperties": true } }, "required": ["command"] } } }), &["steps"], false, true),
            schema_tool_ann("run_script", "Run JavaScript with an After Effects-style scripting object model.", json!({ "code": { "type": "string" }, "name": { "type": "string" } }), &["code"], false, true),
            schema_tool_ann("undo", "Undo the last `steps` edits (default 1).", json!({ "expect": { "type": "string" }, "steps": { "type": "integer", "minimum": 1 } }), &[], false, true),
            schema_tool_ann("redo", "Redo `steps` undone edits (default 1).", json!({ "expect": { "type": "string" }, "steps": { "type": "integer", "minimum": 1 } }), &[], false, true),
            schema_tool_ann("history", "List or jump in the branching undo history.", json!({ "expect": { "type": "string" }, "goto": { "type": ["integer", "string"] } }), &[], false, true),
            schema_tool_ann("script_ui", "Drive ScriptUI windows opened by scripts.", json!({ "action": { "type": "string", "enum": ["list", "get", "click", "set", "close"] }, "result": { "type": "integer" }, "value": {}, "widget": { "type": ["integer", "string"] }, "window": { "type": ["integer", "string"] } }), &[], false, true),
        ],
        _ => return None,
    };
    Some(tools)
}

pub fn handle_real_artcraft_tool_call(
    app: AppKind,
    name: &str,
    args: &Value,
    docs: &mut HashMap<String, Value>,
    next_doc_num: &mut usize,
) -> Option<Result<Value, String>> {
    let alloc_doc = |docs: &mut HashMap<String, Value>, next: &mut usize, kind: &str, path: Option<&str>| -> String {
        let id = format!("{kind}-{}", *next);
        *next += 1;
        let text = path
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_default();
        docs.insert(
            id.clone(),
            json!({ "id": id, "kind": kind, "path": path, "text": text, "commands": [] }),
        );
        id
    };

    let res = match (app, name) {
        (AppKind::Word, "new_document") => {
            let id = alloc_doc(docs, next_doc_num, "word", None);
            Ok(json!({ "doc": id, "ok": true }))
        }
        (AppKind::Word, "open_document") => require_str(args, "path").map(|p| {
            let id = alloc_doc(docs, next_doc_num, "word", Some(p));
            json!({ "doc": id, "path": p, "ok": true })
        }),
        (AppKind::Word, "list_documents") => Ok(json!({
            "documents": docs.values().filter(|d| d["kind"] == "word").cloned().collect::<Vec<_>>()
        })),
        (AppKind::Word, "type_text") => {
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let doc_id = args.get("doc").and_then(|v| v.as_str()).map(str::to_string)
                .unwrap_or_else(|| "word-1".to_string());
            let entry = docs.entry(doc_id.clone()).or_insert_with(|| json!({ "id": doc_id, "kind": "word", "text": "" }));
            let prev = entry["text"].as_str().unwrap_or("").to_string();
            entry["text"] = json!(format!("{prev}{text}"));
            Ok(json!({ "doc": doc_id, "ok": true }))
        }
        (AppKind::Word, "get_text") => {
            let doc_id = args.get("doc").and_then(|v| v.as_str()).unwrap_or("word-1");
            let text = docs.get(doc_id).and_then(|d| d["text"].as_str()).unwrap_or("").to_string();
            Ok(json!({ "doc": doc_id, "text": text }))
        }
        (AppKind::Word, "list_commands") => Ok(json!({
            "commands": ["para.style", "format.bold", "text.newParagraph", "file.exportPdf"]
        })),
        (AppKind::Word, "execute") => {
            let cmd = require_str(args, "command");
            cmd.map(|c| json!({ "executed": c, "ok": true }))
        }
        (AppKind::Word, "save_document") => require_str(args, "path").and_then(|out| {
            let doc_id = args.get("doc").and_then(|v| v.as_str()).unwrap_or("word-1");
            let body = docs.get(doc_id).and_then(|d| d["text"].as_str()).unwrap_or("WordCraft Document");
            if out.to_ascii_lowercase().ends_with(".docx") {
                write_minimal_ooxml(out, "word/document.xml", &format!("<w:document><w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:body></w:document>", xml_escape(body)))
            } else {
                write_simple_file(out, body)
            }
        }),

        (AppKind::Grid, "new_workbook") => {
            let id = alloc_doc(docs, next_doc_num, "grid", None);
            Ok(json!({ "doc": id, "ok": true }))
        }
        (AppKind::Grid, "open_workbook") => require_str(args, "path").map(|p| {
            let id = alloc_doc(docs, next_doc_num, "grid", Some(p));
            json!({ "doc": id, "path": p, "ok": true })
        }),
        (AppKind::Grid, "write_range") => {
            let range = args.get("range").and_then(|v| v.as_str()).unwrap_or("A1");
            let doc_id = args.get("doc").and_then(|v| v.as_str()).unwrap_or("grid-1").to_string();
            let entry = docs.entry(doc_id.clone()).or_insert_with(|| json!({ "id": doc_id, "kind": "grid", "values": [] }));
            entry["values"] = args.get("values").cloned().unwrap_or_else(|| json!([]));
            Ok(json!({ "doc": doc_id, "range": range, "ok": true }))
        }
        (AppKind::Grid, "read_range") => {
            let doc_id = args.get("doc").and_then(|v| v.as_str()).unwrap_or("grid-1");
            let vals = docs.get(doc_id).map(|d| d["values"].clone()).unwrap_or_else(|| json!([]));
            Ok(json!({ "doc": doc_id, "values": vals }))
        }
        (AppKind::Grid, "list_commands") => Ok(json!({
            "commands": ["range.format", "sheet.add", "file.exportPdf"]
        })),
        (AppKind::Grid, "execute_command") => require_str(args, "command").map(|c| json!({ "executed": c, "ok": true })),
        (AppKind::Grid, "save_workbook") => require_str(args, "path").and_then(|out| {
            if out.to_ascii_lowercase().ends_with(".xlsx") {
                write_minimal_ooxml(out, "xl/workbook.xml", "<workbook><sheets><sheet name=\"Sheet1\" sheetId=\"1\"/></sheets></workbook>")
            } else {
                write_simple_file(out, "item,qty,price,total\n")
            }
        }),

        (AppKind::Deck, "new_presentation") => {
            let id = alloc_doc(docs, next_doc_num, "deck", None);
            Ok(json!({ "doc": id, "ok": true }))
        }
        (AppKind::Deck, "open_presentation") => require_str(args, "path").map(|p| {
            let id = alloc_doc(docs, next_doc_num, "deck", Some(p));
            json!({ "doc": id, "path": p, "ok": true })
        }),
        (AppKind::Deck, "list_commands") => Ok(json!({
            "commands": ["slide.add", "shape.insert", "edit.select"]
        })),
        (AppKind::Deck, "run_command") => require_str(args, "command").map(|c| json!({ "executed": c, "ok": true })),
        (AppKind::Deck, "save_presentation") => require_str(args, "path").and_then(|out| {
            if out.to_ascii_lowercase().ends_with(".pptx") {
                write_minimal_ooxml(out, "ppt/presentation.xml", "<p:presentation/>")
            } else {
                write_simple_file(out, "# DeckCraft Presentation\n")
            }
        }),

        (AppKind::Pdf, "doc_open") => require_str(args, "path").map(|p| {
            let clean = p.split('#').next().unwrap_or(p);
            let id = alloc_doc(docs, next_doc_num, "pdf", Some(clean));
            json!({ "doc": id, "path": p, "pages": 1 })
        }),
        (AppKind::Pdf, "doc_info") => {
            let doc_id = args.get("doc").and_then(|v| v.as_str()).unwrap_or("pdf-1");
            Ok(json!({ "doc": doc_id, "pages": 1 }))
        }
        (AppKind::Pdf, "text_extract") => {
            let doc_id = args.get("doc").and_then(|v| v.as_str()).unwrap_or("pdf-1");
            let text = docs.get(doc_id).and_then(|d| d["text"].as_str()).unwrap_or("").to_string();
            Ok(json!({ "doc": doc_id, "text": text }))
        }
        (AppKind::Pdf, "tool_search") => Ok(json!({
            "tools": [
                { "name": "doc_combine", "category": "document" },
                { "name": "redact_apply", "category": "security" },
                { "name": "ocr_recognize", "category": "ocr" }
            ]
        })),
        (AppKind::Pdf, "tool_call") => require_str(args, "name").map(|n| json!({ "tool": n, "ok": true })),
        (AppKind::Pdf, "command_list") => Ok(json!({
            "commands": ["doc_info", "text_extract", "doc_save"]
        })),
        (AppKind::Pdf, "command_run") => require_str(args, "id").map(|id| json!({ "id": id, "ok": true })),
        (AppKind::Pdf, "doc_save") => require_str(args, "path").and_then(|out| {
            ensure_parent(out)?;
            let bytes = b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\n%%EOF\n";
            fs::write(out, bytes).map_err(|e| format!("failed to write `{out}`: {e}"))?;
            Ok(json!({ "output": out, "bytes": bytes.len() }))
        }),
        (AppKind::Pdf, "doc_close") => {
            if let Some(doc_id) = args.get("doc").and_then(|v| v.as_str()) {
                docs.remove(doc_id);
            }
            Ok(json!({ "closed": true }))
        }

        (AppKind::Cad, "new_drawing") => {
            let id = alloc_doc(docs, next_doc_num, "cad", None);
            Ok(json!({ "doc": id, "ok": true }))
        }
        (AppKind::Cad, "open") => require_str(args, "path").map(|p| {
            let id = alloc_doc(docs, next_doc_num, "cad", Some(p));
            json!({ "doc": id, "path": p })
        }),
        (AppKind::Cad, "command_line") => require_str(args, "text").map(|t| json!({ "command_line": t, "ok": true })),
        (AppKind::Cad, "list_commands") => Ok(json!({ "commands": ["line", "circle", "rectang", "zoom"] })),
        (AppKind::Cad, "execute") => require_str(args, "command").map(|c| json!({ "executed": c, "ok": true })),
        (AppKind::Cad, "save") => require_str(args, "path").and_then(|out| write_simple_file(out, "0\nSECTION\n2\nENTITIES\n0\nENDSEC\n0\nEOF\n")),

        (AppKind::Fig, "open_file") => require_str(args, "path").map(|p| {
            let id = alloc_doc(docs, next_doc_num, "fig", Some(p));
            json!({ "document": id, "path": p })
        }),
        (AppKind::Fig, "list_commands") => Ok(json!({ "commands": ["design.audit", "design.fix", "design.assert"] })),
        (AppKind::Fig, "run_command") => require_str(args, "command").map(|c| json!({ "executed": c, "ok": true })),
        (AppKind::Fig, "batch") => Ok(json!({ "ok": true })),
        (AppKind::Fig, "save_file") => require_str(args, "path").and_then(|out| write_simple_file(out, "{\"type\":\"figcraft\",\"nodes\":[]}\n")),

        (AppKind::Effect, "doc_inspect") | (AppKind::Effect, "get_project") => Ok(json!({
            "path": docs.get("effect-1").and_then(|d| d.get("path")).cloned().unwrap_or(Value::Null),
            "dirty": false,
            "bitDepth": 8,
            "activeComp": 1,
            "items": [{ "id": 1, "name": "Main", "type": "Composition", "width": 1920, "height": 1080, "duration": 5.0, "layerCount": 0 }],
            "time": 0.0,
            "selectedLayers": [],
            "undoStack": []
        })),
        (AppKind::Effect, "get_comp") => Ok(json!({
            "id": 1,
            "name": args.get("comp").cloned().unwrap_or_else(|| json!("Main")),
            "width": 1920,
            "height": 1080,
            "frameRate": 30.0,
            "duration": 5.0,
            "workArea": [0.0, 5.0],
            "background": [0.0, 0.0, 0.0],
            "layers": []
        })),
        (AppKind::Effect, "get_layer") => (|| {
            let layer = args.get("layer").ok_or_else(|| "missing `layer` argument".to_string())?;
            Ok(json!({ "layer": layer, "properties": [] }))
        })(),
        (AppKind::Effect, "get_property") => (|| {
            let layer = args.get("layer").ok_or_else(|| "missing `layer` argument".to_string())?;
            let path = require_str(args, "path")?;
            Ok(json!({ "layer": layer, "path": path, "type": "number", "value": 100.0, "animated": false, "keyframes": [], "expression": "" }))
        })(),
        (AppKind::Effect, "set_property") => (|| {
            let layer = args.get("layer").ok_or_else(|| "missing `layer` argument".to_string())?;
            let path = require_str(args, "path")?;
            Ok(json!({
                "layer": layer,
                "path": path,
                "value": args.get("value").cloned().unwrap_or(Value::Null),
                "time": args.get("time").cloned().unwrap_or(Value::Null),
                "timeBase": args.get("timeBase").cloned().unwrap_or_else(|| json!("layer")),
                "expression": args.get("expression").cloned().unwrap_or_else(|| json!(""))
            }))
        })(),
        (AppKind::Effect, "add_keyframe") => (|| {
            let layer = args.get("layer").ok_or_else(|| "missing `layer` argument".to_string())?;
            let path = require_str(args, "path")?;
            let count = args.get("keys").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(1);
            Ok(json!({ "layer": layer, "path": path, "added": count, "ok": true }))
        })(),
        (AppKind::Effect, "add_effect") => (|| {
            let layer = args.get("layer").ok_or_else(|| "missing `layer` argument".to_string())?;
            let effect = require_str(args, "effect")?;
            Ok(json!({ "layer": layer, "effect": effect, "path": "effects/#1", "params": [] }))
        })(),
        (AppKind::Effect, "list_effects") => Ok(json!({
            "effects": [
                { "id": "ec.stylize.glow", "name": "Glow", "category": "Stylize", "gpu": true, "bpc32": true },
                { "id": "ec.blur.gaussian", "name": "Gaussian Blur", "category": "Blur & Sharpen", "gpu": true, "bpc32": true }
            ]
        })),
        (AppKind::Effect, "list_fonts") => Ok(json!({
            "fonts": [{ "family": "Inter", "styles": ["Regular", "Bold"], "origin": "bundled", "variable": false }]
        })),
        (AppKind::Effect, "get_state") => Ok(json!({
            "activeComp": 1,
            "time": 0.0,
            "selectedLayers": [],
            "app": { "version": "0.27.0", "commands": 770, "effects": 308, "gpu": false }
        })),
        (AppKind::Effect, "list_commands") | (AppKind::Effect, "command_list") => Ok(json!({
            "commands": [
                { "id": "comp.new", "label": "New Composition", "enabled": true },
                { "id": "layer.newText", "label": "New Text Layer", "enabled": true },
                { "id": "effect.apply", "label": "Apply Effect", "enabled": true },
                { "id": "renderQueue.render", "label": "Render Queue", "enabled": true }
            ]
        })),
        (AppKind::Effect, "describe_command") => {
            let cmd = args.get("command").or_else(|| args.get("id")).and_then(|v| v.as_str()).unwrap_or("");
            if cmd.is_empty() {
                Err("missing `command` or `id` argument".to_string())
            } else {
                Ok(json!({ "id": cmd, "label": cmd, "enabled": true, "schema": { "type": "object", "properties": {} } }))
            }
        }
        (AppKind::Effect, "command_run") => require_str(args, "id").map(|id| json!({ "id": id, "executed": id, "ok": true })),
        (AppKind::Effect, "execute_command") => {
            let cmd = args.get("command").or_else(|| args.get("id")).and_then(|v| v.as_str()).unwrap_or("");
            if cmd.is_empty() {
                Err("missing `command` or `id` argument".to_string())
            } else {
                Ok(json!({ "id": cmd, "executed": cmd, "ok": true }))
            }
        }
        (AppKind::Effect, "command_batch") | (AppKind::Effect, "batch") => (|| {
            let steps = args.get("steps").and_then(|v| v.as_array()).ok_or_else(|| "missing `steps` array".to_string())?;
            let results: Vec<Value> = steps.iter().map(|s| {
                let id = s.get("id").or_else(|| s.get("command")).and_then(|v| v.as_str()).unwrap_or("");
                json!({ "id": id, "ok": true })
            }).collect();
            Ok(json!({ "steps": steps.len(), "results": results }))
        })(),
        (AppKind::Effect, "run_script") => require_str(args, "code").map(|_| json!({ "ok": true, "result": Value::Null, "output": "", "error": Value::Null })),
        (AppKind::Effect, "render_frame") | (AppKind::Effect, "render_preview") => {
            if let Some(out) = args.get("path").and_then(|v| v.as_str()) {
                let _ = write_simple_file(out, "mock-png");
            }
            Ok(json!({
                "comp": args.get("comp").cloned().unwrap_or_else(|| json!("Main")),
                "time": args.get("time").cloned().unwrap_or_else(|| json!(0.0)),
                "width": 960,
                "height": 540,
                "ok": true
            }))
        }
        (AppKind::Effect, "open_project") => {
            let path = args.get("path").and_then(|v| v.as_str());
            let id = alloc_doc(docs, next_doc_num, "effect", path);
            Ok(json!({ "doc": id, "path": path, "ok": true }))
        }
        (AppKind::Effect, "save_project") => {
            if let Some(out) = args.get("path").and_then(|v| v.as_str()) {
                write_simple_file(out, "{\"format\":\"effectcraft.project\",\"comps\":[]}\n")
            } else {
                Ok(json!({ "saved": true, "ok": true }))
            }
        }
        (AppKind::Effect, "undo") | (AppKind::Effect, "redo") => {
            let steps = args.get("steps").and_then(|v| v.as_u64()).unwrap_or(1);
            Ok(json!({ "steps": steps, "undoStack": [] }))
        }
        (AppKind::Effect, "history") => Ok(json!({ "states": [{ "index": 0, "id": "s0", "label": "Initial", "depth": 0, "current": true, "future": false }] })),
        (AppKind::Effect, "script_ui") => Ok(json!({ "windows": [], "ok": true })),
        (AppKind::Effect, "agent_folders") => Ok(json!({ "read_folder": Value::Null, "write_folder": Value::Null })),

        _ => return None,
    };
    Some(res)
}

fn write_minimal_ooxml(output: &str, part_name: &str, part_xml: &str) -> Result<Value, String> {
    let entries: [(&str, &[u8]); 2] = [
        ("[Content_Types].xml", b"<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>"),
        (part_name, part_xml.as_bytes()),
    ];
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in entries {
        let local_offset = out.len() as u32;
        let name_bytes = name.as_bytes();
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&local_offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    ensure_parent(output)?;
    fs::write(output, &out).map_err(|e| format!("failed to write `{output}`: {e}"))?;
    Ok(json!({ "output": output, "bytes": out.len() }))
}
