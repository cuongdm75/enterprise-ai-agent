//! JSON Schema and [`ToolSpec`] minification for prompt token reduction
//! without compromising `jsonschema` validation semantics.

use agent_types::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const STRIPPED_SCHEMA_KEYS: &[&str] = &[
    "$schema",
    "$id",
    "title",
    "examples",
    "$comment",
    "readOnly",
    "writeOnly",
    "deprecated",
    "contentMediaType",
    "contentEncoding",
];

/// Maximum character length preserved for schema descriptions in standard minification.
pub const MAX_MINIFIED_DESCRIPTION_CHARS: usize = 160;

/// Maximum character length preserved for top-level tool descriptions in aggressive compression.
pub const MAX_AGGRESSIVE_TOOL_DESC_CHARS: usize = 96;

/// Byte and estimated-token compression metrics comparing original vs compressed schemas/specs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaCompressionStats {
    /// Serialized JSON byte length before compression.
    pub original_bytes: usize,
    /// Serialized JSON byte length after compression.
    pub compressed_bytes: usize,
    /// Net bytes saved (`original_bytes.saturating_sub(compressed_bytes)`).
    pub saved_bytes: usize,
    /// Estimated token count before compression (`ceil(original_bytes / 4)`).
    pub original_tokens_est: usize,
    /// Estimated token count after compression (`ceil(compressed_bytes / 4)`).
    pub compressed_tokens_est: usize,
    /// Net estimated tokens saved (`original_tokens_est.saturating_sub(compressed_tokens_est)`).
    pub saved_tokens_est: usize,
}

impl SchemaCompressionStats {
    /// Computes compression statistics from raw byte lengths.
    pub fn from_byte_counts(original_bytes: usize, compressed_bytes: usize) -> Self {
        let saved_bytes = original_bytes.saturating_sub(compressed_bytes);
        let original_tokens_est = estimate_tokens(original_bytes);
        let compressed_tokens_est = estimate_tokens(compressed_bytes);
        let saved_tokens_est = original_tokens_est.saturating_sub(compressed_tokens_est);
        Self {
            original_bytes,
            compressed_bytes,
            saved_bytes,
            original_tokens_est,
            compressed_tokens_est,
            saved_tokens_est,
        }
    }

    /// Computes compression statistics comparing two JSON Schema [`Value`]s.
    pub fn from_values(original: &Value, compressed: &Value) -> Self {
        let orig_bytes = serde_json::to_vec(original).map(|v| v.len()).unwrap_or(0);
        let comp_bytes = serde_json::to_vec(compressed).map(|v| v.len()).unwrap_or(0);
        Self::from_byte_counts(orig_bytes, comp_bytes)
    }

    /// Computes compression statistics comparing two [`ToolSpec`]s.
    pub fn from_tool_spec(original: &ToolSpec, compressed: &ToolSpec) -> Self {
        let orig_bytes = serde_json::to_vec(original).map(|v| v.len()).unwrap_or(0);
        let comp_bytes = serde_json::to_vec(compressed).map(|v| v.len()).unwrap_or(0);
        Self::from_byte_counts(orig_bytes, comp_bytes)
    }

    /// Computes compression statistics comparing two slices of [`ToolSpec`]s.
    pub fn from_tool_specs(original: &[ToolSpec], compressed: &[ToolSpec]) -> Self {
        let orig_bytes = serde_json::to_vec(original).map(|v| v.len()).unwrap_or(0);
        let comp_bytes = serde_json::to_vec(compressed).map(|v| v.len()).unwrap_or(0);
        Self::from_byte_counts(orig_bytes, comp_bytes)
    }

    /// Compressed-to-original byte ratio in `[0.0, +inf)` (`1.0` when `original_bytes == 0`).
    pub fn compression_ratio(&self) -> f64 {
        if self.original_bytes == 0 {
            1.0
        } else {
            self.compressed_bytes as f64 / self.original_bytes as f64
        }
    }

    /// Percentage of bytes saved in `[0.0, 100.0]`.
    pub fn savings_percent(&self) -> f64 {
        if self.original_bytes == 0 {
            0.0
        } else {
            (self.saved_bytes as f64 / self.original_bytes as f64) * 100.0
        }
    }
}

/// Recursively strips redundant JSON Schema metadata (`$schema`, `$id`, `title`,
/// `examples`, `$comment`, `readOnly`, `writeOnly`, `deprecated`, empty `description`,
/// empty `required: []`, redundant `additionalProperties: true`), truncates overly long
/// descriptions, and collapses nullable unions while preserving validation keywords
/// (`type`, `properties`, `required`, `enum`, `items`, `minimum`, `maximum`,
/// `additionalProperties: false`, `oneOf`, `anyOf`, `allOf`, `format`, `default`, etc.).
pub fn minify_json_schema(schema: &Value) -> Value {
    minify_json_schema_with_mode(schema, false)
}

/// Aggressively compresses a JSON Schema for tight LLM token budgets by stripping
/// descriptions, examples, titles, and defaults while strictly preserving property
/// names, types, enums, `const`, `required`, and numeric/structural constraints.
pub fn compress_json_schema_aggressive(schema: &Value) -> Value {
    minify_json_schema_with_mode(schema, true)
}

fn minify_json_schema_with_mode(schema: &Value, aggressive: bool) -> Value {
    match schema {
        Value::Object(map) => minify_schema_object(map, aggressive),
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| minify_json_schema_with_mode(v, aggressive))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Returns a minified copy of `spec` with whitespace-collapsed (and bounded) `description`
/// and recursively minified `input_schema`.
pub fn minify_tool_spec(spec: &ToolSpec) -> ToolSpec {
    ToolSpec {
        name: spec.name.clone(),
        description: truncate_description(
            &collapse_whitespace(&spec.description),
            MAX_MINIFIED_DESCRIPTION_CHARS,
        ),
        input_schema: minify_json_schema(&spec.input_schema),
    }
}

/// Returns an aggressively compressed copy of `spec` (shortened top-level description and
/// aggressively compressed `input_schema` with field names, types, enums, and `required` intact).
pub fn compress_tool_spec_aggressive(spec: &ToolSpec) -> ToolSpec {
    ToolSpec {
        name: spec.name.clone(),
        description: truncate_description(
            &collapse_whitespace(&spec.description),
            MAX_AGGRESSIVE_TOOL_DESC_CHARS,
        ),
        input_schema: compress_json_schema_aggressive(&spec.input_schema),
    }
}

/// Minifies every [`ToolSpec`] in `specs`, preserving order.
pub fn minify_tool_specs(specs: &[ToolSpec]) -> Vec<ToolSpec> {
    specs.iter().map(minify_tool_spec).collect()
}

/// Aggressively compresses every [`ToolSpec`] in `specs`, preserving order.
pub fn compress_tool_specs_aggressive(specs: &[ToolSpec]) -> Vec<ToolSpec> {
    specs.iter().map(compress_tool_spec_aggressive).collect()
}

fn minify_schema_object(map: &Map<String, Value>, aggressive: bool) -> Value {
    let mut out = Map::with_capacity(map.len());
    let mut collapsed_nullable = false;

    for (key, value) in map {
        if STRIPPED_SCHEMA_KEYS.contains(&key.as_str()) {
            continue;
        }

        if key == "default" && aggressive {
            continue;
        }

        if key == "required"
            && let Value::Array(arr) = value
            && arr.is_empty()
        {
            continue;
        }

        if key == "additionalProperties" && value == &Value::Bool(true) {
            continue;
        }

        if key == "description" {
            if aggressive {
                continue;
            }
            match value {
                Value::String(text) => {
                    let collapsed = collapse_whitespace(text);
                    let bounded = truncate_description(&collapsed, MAX_MINIFIED_DESCRIPTION_CHARS);
                    if !bounded.is_empty() {
                        out.insert(key.clone(), Value::String(bounded));
                    }
                }
                Value::Null => {}
                other => {
                    out.insert(key.clone(), other.clone());
                }
            }
            continue;
        }

        if key == "type"
            && let Some(single_type) = collapse_nullable_type_array(value)
        {
            out.insert(key.clone(), Value::String(single_type));
            collapsed_nullable = true;
            continue;
        }

        if matches!(key.as_str(), "anyOf" | "oneOf")
            && let Some(non_null_obj) = extract_nullable_union_branch(value)
        {
            let minified_branch = minify_schema_object(non_null_obj, aggressive);
            if let Value::Object(branch_map) = minified_branch
                && can_merge_branch_into(&out, &branch_map)
            {
                for (bk, bv) in branch_map {
                    if bk == "description" {
                        if !out.contains_key("description") {
                            out.insert(bk, bv);
                        }
                    } else {
                        out.entry(bk).or_insert(bv);
                    }
                }
                collapsed_nullable = true;
                continue;
            }
        }

        let minified_value = match key.as_str() {
            // Preserve user-defined property/definition keys verbatim; minify their sub-schemas.
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                match value {
                    Value::Object(submap) => {
                        let mut sub_out = Map::with_capacity(submap.len());
                        for (sub_k, sub_v) in submap {
                            sub_out.insert(
                                sub_k.clone(),
                                minify_json_schema_with_mode(sub_v, aggressive),
                            );
                        }
                        Value::Object(sub_out)
                    }
                    other => other.clone(),
                }
            }
            // Draft-07 `dependencies` values can be either sub-schemas or string arrays.
            "dependencies" => match value {
                Value::Object(dep_map) => {
                    let mut dep_out = Map::with_capacity(dep_map.len());
                    for (dep_k, dep_v) in dep_map {
                        let v = if dep_v.is_object() {
                            minify_json_schema_with_mode(dep_v, aggressive)
                        } else {
                            dep_v.clone()
                        };
                        dep_out.insert(dep_k.clone(), v);
                    }
                    Value::Object(dep_out)
                }
                other => other.clone(),
            },
            // Literal data keywords must never have metadata keys stripped from inside values.
            "enum" | "const" | "default" | "required" => value.clone(),
            // Sub-schema containers (single schema or tuple array of schemas).
            "items"
            | "additionalProperties"
            | "additionalItems"
            | "contains"
            | "not"
            | "if"
            | "then"
            | "else"
            | "propertyNames"
            | "unevaluatedItems"
            | "unevaluatedProperties"
            | "oneOf"
            | "anyOf"
            | "allOf"
            | "prefixItems" => minify_json_schema_with_mode(value, aggressive),
            _ => value.clone(),
        };

        out.insert(key.clone(), minified_value);
    }

    if collapsed_nullable {
        if out.get("default").is_some_and(Value::is_null) {
            out.remove("default");
        }
        if !aggressive
            && let Some(Value::String(desc)) = out.get_mut("description")
            && !desc_mentions_nullable(desc)
        {
            desc.push_str(" (nullable)");
        }
    }

    Value::Object(out)
}

fn collapse_nullable_type_array(value: &Value) -> Option<String> {
    let arr = value.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let a = arr[0].as_str()?;
    let b = arr[1].as_str()?;
    match (a, b) {
        ("null", other) | (other, "null") if other != "null" => Some(other.to_string()),
        _ => None,
    }
}

fn extract_nullable_union_branch(value: &Value) -> Option<&Map<String, Value>> {
    let arr = value.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    if is_null_schema_variant(&arr[0]) && !is_null_schema_variant(&arr[1]) {
        arr[1].as_object()
    } else if is_null_schema_variant(&arr[1]) && !is_null_schema_variant(&arr[0]) {
        arr[0].as_object()
    } else {
        None
    }
}

fn is_null_schema_variant(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    if map.get("type").and_then(Value::as_str) != Some("null") {
        return false;
    }
    map.keys()
        .all(|k| k == "type" || k == "description" || STRIPPED_SCHEMA_KEYS.contains(&k.as_str()))
}

fn can_merge_branch_into(out: &Map<String, Value>, branch: &Map<String, Value>) -> bool {
    for (k, v) in branch {
        if k == "description" {
            continue;
        }
        if let Some(existing) = out.get(k)
            && existing != v
        {
            return false;
        }
    }
    true
}

fn desc_mentions_nullable(desc: &str) -> bool {
    let lower = desc.to_ascii_lowercase();
    lower.contains("nullable") || lower.contains("or null")
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for word in input.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn estimate_tokens(byte_len: usize) -> usize {
    byte_len.div_ceil(4)
}

fn truncate_description(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let char_count = input.chars().count();
    if char_count <= max_chars {
        return input.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut prefix: String = input.chars().take(keep).collect();
    if let Some(last_space) = prefix.rfind(' ')
        && last_space >= keep / 2
    {
        prefix.truncate(last_space);
    }
    prefix = prefix.trim_end_matches([' ', ',', ';', ':']).to_string();
    prefix.push('…');
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta_tools::meta_tool_specs;
    use serde_json::json;

    #[test]
    fn minify_strips_metadata_and_collapses_whitespace_while_preserving_constraints() {
        let original = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/write_range.schema.json",
            "title": "WriteRangeArgs",
            "$comment": "Generated by schema tool",
            "description": "   Write   values\n\tto   spreadsheet   cells.  ",
            "examples": [{ "range": "A1:B2", "format": "xlsx" }],
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "title": {
                    "type": "string",
                    "title": "Worksheet Title",
                    "description": "   ",
                    "default": { "title": "keep-inside-default" }
                },
                "count": {
                    "type": "integer",
                    "title": "Row Count",
                    "minimum": 1,
                    "maximum": 1000,
                    "examples": [10, 20]
                },
                "format": {
                    "type": "string",
                    "enum": ["xlsx", "csv"],
                    "format": "file-ext"
                },
                "rows": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "title": "RowItem",
                        "$comment": "nested comment",
                        "description": "  Row\n  entry ",
                        "properties": {
                            "val": { "oneOf": [
                                { "type": "string", "title": "Text" },
                                { "type": "number", "title": "Num" }
                            ]}
                        }
                    }
                }
            },
            "required": ["title", "format"]
        });

        let minified = minify_json_schema(&original);
        let obj = minified.as_object().unwrap();

        assert!(!obj.contains_key("$schema"));
        assert!(!obj.contains_key("$id"));
        assert!(!obj.contains_key("title"));
        assert!(!obj.contains_key("examples"));
        assert!(!obj.contains_key("$comment"));
        assert_eq!(
            obj.get("description").and_then(Value::as_str),
            Some("Write values to spreadsheet cells.")
        );
        assert_eq!(obj.get("type").and_then(Value::as_str), Some("object"));
        assert_eq!(
            obj.get("additionalProperties").and_then(Value::as_bool),
            Some(false)
        );

        let props = obj.get("properties").and_then(Value::as_object).unwrap();
        // Property literally named "title" must be preserved, while its metadata `title`/`description` are removed.
        let title_prop = props.get("title").and_then(Value::as_object).unwrap();
        assert!(!title_prop.contains_key("title"));
        assert!(!title_prop.contains_key("description"));
        assert_eq!(
            title_prop.get("default"),
            Some(&json!({ "title": "keep-inside-default" }))
        );

        let count_prop = props.get("count").and_then(Value::as_object).unwrap();
        assert_eq!(count_prop.get("minimum"), Some(&json!(1)));
        assert_eq!(count_prop.get("maximum"), Some(&json!(1000)));
        assert!(!count_prop.contains_key("examples"));

        let format_prop = props.get("format").and_then(Value::as_object).unwrap();
        assert_eq!(format_prop.get("enum"), Some(&json!(["xlsx", "csv"])));
        assert_eq!(format_prop.get("format"), Some(&json!("file-ext")));

        let item_obj = props
            .get("rows")
            .and_then(|r| r.get("items"))
            .and_then(Value::as_object)
            .unwrap();
        assert!(!item_obj.contains_key("title"));
        assert!(!item_obj.contains_key("$comment"));
        assert_eq!(
            item_obj.get("description").and_then(Value::as_str),
            Some("Row entry")
        );

        // Compiled jsonschema validation remains intact.
        let compiled = jsonschema::validator_for(&minified).unwrap();
        assert!(compiled.is_valid(&json!({
            "title": "Sheet1",
            "count": 5,
            "format": "xlsx",
            "rows": [{ "val": "hello" }, { "val": 42 }]
        })));
        assert!(!compiled.is_valid(&json!({
            "title": "Sheet1",
            "count": 0,
            "format": "xlsx"
        })));
        assert!(!compiled.is_valid(&json!({
            "title": "Sheet1",
            "format": "pdf"
        })));
        assert!(!compiled.is_valid(&json!({
            "title": "Sheet1",
            "format": "xlsx",
            "unexpected": true
        })));
    }

    #[test]
    fn minify_tool_specs_shrinks_byte_size_and_keeps_meta_schemas_valid() {
        let original_specs = meta_tool_specs();
        let minified_specs = minify_tool_specs(&original_specs);
        assert_eq!(minified_specs.len(), original_specs.len());

        let orig_bytes = serde_json::to_vec(&original_specs).unwrap().len();
        let mini_bytes = serde_json::to_vec(&minified_specs).unwrap().len();
        assert!(
            mini_bytes < orig_bytes,
            "expected minified byte size ({mini_bytes}) < original ({orig_bytes})"
        );

        // Both meta-tool schemas (which use $defs + $ref) must still compile and validate.
        for spec in &minified_specs {
            let validator = jsonschema::validator_for(&spec.input_schema).unwrap();
            if spec.name == "search_available_tools" {
                assert!(validator.is_valid(&json!({ "query": "excel", "domain": "excel" })));
                assert!(!validator.is_valid(&json!({ "domain": "excel" })));
            } else if spec.name == "activate_app_domain" {
                assert!(validator.is_valid(&json!({ "domain": "autocad" })));
                assert!(!validator.is_valid(&json!({ "domain": "unknown_app" })));
            }
        }
    }

    #[test]
    fn minify_normalizes_nullable_unions_while_preserving_non_nullable_anyof() {
        let schema = json!({
            "type": "object",
            "properties": {
                "stop_on_error": {
                    "type": ["boolean", "null"],
                    "default": null,
                    "description": "Stop at the first failing step."
                },
                "filter": {
                    "type": ["null", "string"],
                    "description": "Filter string (nullable)."
                },
                "bin": {
                    "anyOf": [
                        { "type": "integer", "minimum": 0 },
                        { "type": "null" }
                    ],
                    "description": "Target bin ID"
                },
                "document": {
                    "anyOf": [
                        { "type": "integer" },
                        { "type": "string" }
                    ],
                    "description": "Document ID or path"
                }
            }
        });

        let minified = minify_json_schema(&schema);
        let props = minified
            .get("properties")
            .and_then(Value::as_object)
            .unwrap();

        let stop = props.get("stop_on_error").and_then(Value::as_object).unwrap();
        assert_eq!(stop.get("type"), Some(&json!("boolean")));
        assert!(!stop.contains_key("default"));
        assert_eq!(
            stop.get("description").and_then(Value::as_str),
            Some("Stop at the first failing step. (nullable)")
        );

        let filter = props.get("filter").and_then(Value::as_object).unwrap();
        assert_eq!(filter.get("type"), Some(&json!("string")));
        assert_eq!(
            filter.get("description").and_then(Value::as_str),
            Some("Filter string (nullable).")
        );

        let bin = props.get("bin").and_then(Value::as_object).unwrap();
        assert!(!bin.contains_key("anyOf"));
        assert_eq!(bin.get("type"), Some(&json!("integer")));
        assert_eq!(bin.get("minimum"), Some(&json!(0)));
        assert_eq!(
            bin.get("description").and_then(Value::as_str),
            Some("Target bin ID (nullable)")
        );

        // Non-nullable multi-type anyOf (e.g. fig document id|path) must remain intact.
        let doc = props.get("document").and_then(Value::as_object).unwrap();
        assert!(doc.contains_key("anyOf"));

        // Compiled jsonschema validator stays valid.
        let compiled = jsonschema::validator_for(&minified).unwrap();
        assert!(compiled.is_valid(&json!({
            "stop_on_error": true,
            "filter": "blur",
            "bin": 2,
            "document": "design.figcraft"
        })));
        assert!(compiled.is_valid(&json!({ "document": 1 })));
        assert!(!compiled.is_valid(&json!({ "bin": -1 })));
    }

    #[test]
    fn aggressive_compression_and_stats_preserve_constraints() {
        let long_desc = "This is an intentionally verbose documentation paragraph describing every single nuance of the range parameter including legacy behaviors, historical notes, and examples that bloat the LLM context window needlessly.";
        let original = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "BatchWriteArgs",
            "description": long_desc,
            "examples": [{"range": "A1:C5", "mode": "overwrite"}],
            "type": "object",
            "additionalProperties": true,
            "properties": {
                "range": {
                    "type": "string",
                    "title": "A1 Range",
                    "description": long_desc,
                    "default": "A1:B2",
                    "examples": ["A1:B2", "C1:D10"]
                },
                "mode": {
                    "type": "string",
                    "description": "Write mode",
                    "enum": ["overwrite", "append"],
                    "default": "overwrite"
                },
                "empty_nested": {
                    "type": "object",
                    "required": [],
                    "properties": {}
                }
            },
            "required": ["range", "mode"]
        });

        let standard = minify_json_schema(&original);
        let std_desc = standard
            .get("description")
            .and_then(Value::as_str)
            .unwrap();
        assert!(std_desc.chars().count() <= MAX_MINIFIED_DESCRIPTION_CHARS);
        assert!(std_desc.ends_with('…'));
        assert!(!standard.as_object().unwrap().contains_key("additionalProperties"));

        let aggressive = compress_json_schema_aggressive(&original);
        let agg_obj = aggressive.as_object().unwrap();
        assert!(!agg_obj.contains_key("description"));
        assert!(!agg_obj.contains_key("examples"));
        assert!(!agg_obj.contains_key("title"));
        assert_eq!(agg_obj.get("required"), Some(&json!(["range", "mode"])));

        let props = agg_obj.get("properties").and_then(Value::as_object).unwrap();
        let range_prop = props.get("range").and_then(Value::as_object).unwrap();
        assert_eq!(range_prop.get("type"), Some(&json!("string")));
        assert!(!range_prop.contains_key("description"));
        assert!(!range_prop.contains_key("default"));
        assert!(!range_prop.contains_key("examples"));

        let mode_prop = props.get("mode").and_then(Value::as_object).unwrap();
        assert_eq!(mode_prop.get("enum"), Some(&json!(["overwrite", "append"])));
        assert!(!mode_prop.contains_key("default"));

        let empty_nested = props.get("empty_nested").and_then(Value::as_object).unwrap();
        assert!(!empty_nested.contains_key("required"));

        // Compiled validator still enforces required fields and enum constraints.
        let validator = jsonschema::validator_for(&aggressive).unwrap();
        assert!(validator.is_valid(&json!({ "range": "A1:B2", "mode": "append" })));
        assert!(!validator.is_valid(&json!({ "range": "A1:B2" })));
        assert!(!validator.is_valid(&json!({ "range": "A1:B2", "mode": "invalid" })));

        let stats = SchemaCompressionStats::from_values(&original, &aggressive);
        assert!(stats.original_bytes > stats.compressed_bytes);
        assert_eq!(stats.saved_bytes, stats.original_bytes - stats.compressed_bytes);
        assert!(stats.original_tokens_est > stats.compressed_tokens_est);
        assert!(stats.savings_percent() > 40.0);
        assert!(stats.compression_ratio() < 0.6);

        let orig_spec = ToolSpec {
            name: "grid__batch_write".to_string(),
            description: long_desc.to_string(),
            input_schema: original,
        };
        let comp_spec = compress_tool_spec_aggressive(&orig_spec);
        assert!(comp_spec.description.chars().count() <= MAX_AGGRESSIVE_TOOL_DESC_CHARS);
        let spec_stats = SchemaCompressionStats::from_tool_spec(&orig_spec, &comp_spec);
        assert!(spec_stats.saved_bytes > 0);
        assert!(spec_stats.saved_tokens_est > 0);
    }
}
