//! Preflight JSON Schema compilation, validation caching, and Actionable Error
//! Feedback formatting for MCP tool arguments and execution errors.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use jsonschema::Validator;
use jsonschema::error::ValidationErrorKind;
use serde_json::Value;

use crate::error::{Result, RouterError};

/// Outcome of validating tool call arguments against a tool's `inputSchema`.
#[derive(Debug, Clone)]
pub enum ValidationOutcome {
    /// Arguments satisfy the JSON Schema.
    Valid,
    /// Arguments failed preflight validation; contains structured actionable feedback.
    Invalid(ValidationFeedback),
}

/// Structured, LLM-actionable breakdown of schema validation failures.
#[derive(Debug, Clone)]
pub struct ValidationFeedback {
    /// Full namespaced tool name (`<server>__<tool>`).
    pub tool_name: String,
    /// Required property names that were missing.
    pub missing_required: Vec<String>,
    /// Type mismatch diagnostics (path, expected, got).
    pub type_mismatches: Vec<String>,
    /// Enum constraint violations with allowed values.
    pub enum_violations: Vec<String>,
    /// Additional JSON Schema constraint failures (min/max, pattern, additionalProperties, etc.).
    pub other_errors: Vec<String>,
    /// Concrete retry guidance for the LLM.
    pub retry_hint: String,
}

impl ValidationFeedback {
    /// Formats a clear, self-contained error message suitable as a tool error response
    /// so the LLM can fix its arguments on the next turn without guessing.
    pub fn to_error_message(&self) -> String {
        let mut lines = vec![format!(
            "Preflight argument validation failed for `{}`:",
            self.tool_name
        )];
        if !self.missing_required.is_empty() {
            lines.push(format!(
                "- Missing required field(s): {}",
                self.missing_required.join(", ")
            ));
        }
        for msg in &self.type_mismatches {
            lines.push(format!("- Type mismatch: {msg}"));
        }
        for msg in &self.enum_violations {
            lines.push(format!("- Invalid enum value: {msg}"));
        }
        for msg in &self.other_errors {
            lines.push(format!("- Constraint error: {msg}"));
        }
        lines.push(format!("Retry hint: {}", self.retry_hint));
        lines.join("\n")
    }
}

/// Compiles and caches [`jsonschema::Validator`] instances per tool `full_name`.
#[derive(Default)]
pub struct PreflightValidator {
    cache: RwLock<HashMap<String, Arc<Validator>>>,
}

impl PreflightValidator {
    /// Creates an empty [`PreflightValidator`] with an in-memory validator cache.
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// Returns a cached [`Validator`] for `full_name`, or compiles and caches `schema`.
    pub fn compile_and_cache(&self, full_name: &str, schema: &Value) -> Result<Arc<Validator>> {
        if let Ok(guard) = self.cache.read()
            && let Some(existing) = guard.get(full_name)
        {
            return Ok(Arc::clone(existing));
        }

        let compiled = jsonschema::validator_for(schema).map_err(|e| RouterError::SchemaCompile {
            tool: full_name.to_string(),
            detail: e.to_string(),
        })?;
        let arc = Arc::new(compiled);

        if let Ok(mut guard) = self.cache.write() {
            let entry = guard
                .entry(full_name.to_string())
                .or_insert_with(|| Arc::clone(&arc));
            return Ok(Arc::clone(entry));
        }

        Ok(arc)
    }

    /// Invalidates a cached validator for `full_name` (e.g. after `sync_tools`).
    pub fn invalidate(&self, full_name: &str) {
        if let Ok(mut guard) = self.cache.write() {
            guard.remove(full_name);
        }
    }

    /// Clears all cached validators.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.cache.write() {
            guard.clear();
        }
    }

    /// Validates `arguments` against `schema` for `full_name`, returning
    /// [`ValidationOutcome::Valid`] or [`ValidationOutcome::Invalid`] with actionable feedback.
    pub fn validate(
        &self,
        full_name: &str,
        schema: &Value,
        arguments: &Value,
    ) -> Result<ValidationOutcome> {
        let validator = self.compile_and_cache(full_name, schema)?;

        let mut missing_required = Vec::new();
        let mut type_mismatches = Vec::new();
        let mut enum_violations = Vec::new();
        let mut other_errors = Vec::new();

        for err in validator.iter_errors(arguments) {
            let path = {
                let p = err.instance_path.to_string();
                if p.is_empty() {
                    "<root>".to_string()
                } else {
                    p
                }
            };

            match &err.kind {
                ValidationErrorKind::Required { property } => {
                    let prop_str = property
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| property.to_string());
                    let label = if path == "<root>" {
                        prop_str
                    } else {
                        format!("{path}.{prop_str}")
                    };
                    if !missing_required.contains(&label) {
                        missing_required.push(label);
                    }
                }
                ValidationErrorKind::Type { kind } => {
                    type_mismatches.push(format!(
                        "`{path}` expected {kind:?}, got {}",
                        json_type_label(err.instance.as_ref())
                    ));
                }
                ValidationErrorKind::Enum { options } => {
                    let allowed = format_enum_options(options);
                    enum_violations.push(format!(
                        "`{path}` got {}, allowed values: {allowed}",
                        err.instance
                    ));
                }
                _ => {
                    other_errors.push(format!("`{path}`: {err}"));
                }
            }
        }

        if missing_required.is_empty()
            && type_mismatches.is_empty()
            && enum_violations.is_empty()
            && other_errors.is_empty()
        {
            return Ok(ValidationOutcome::Valid);
        }

        let retry_hint = build_retry_hint(
            full_name,
            schema,
            &missing_required,
            &type_mismatches,
            &enum_violations,
        );

        Ok(ValidationOutcome::Invalid(ValidationFeedback {
            tool_name: full_name.to_string(),
            missing_required,
            type_mismatches,
            enum_violations,
            other_errors,
            retry_hint,
        }))
    }
}

/// Formats an MCP runtime execution error (`isError: true` or transport/protocol error)
/// with actionable retry guidance based on the tool's schema when available.
pub fn format_mcp_execution_error(
    tool_name: &str,
    error_text: &str,
    schema: Option<&Value>,
) -> String {
    let trimmed = error_text.trim();
    let base = if trimmed.is_empty() {
        format!("MCP tool `{tool_name}` failed with an empty error response.")
    } else {
        format!("MCP tool `{tool_name}` execution failed: {trimmed}")
    };

    let mut hints = Vec::new();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("not found") || lower.contains("no such file") || lower.contains("missing") {
        hints.push("Verify the target file path or identifier exists before retrying.");
    }
    if lower.contains("timeout") || lower.contains("timed out") {
        hints.push("Try narrowing the requested range, page count, or batch size.");
    }
    if let Some(s) = schema
        && let Some(req) = s.get("required").and_then(Value::as_array)
    {
        let fields: Vec<&str> = req.iter().filter_map(Value::as_str).collect();
        if !fields.is_empty() {
            return format!(
                "{base}\nExpected required arguments: [{}].{}",
                fields.join(", "),
                if hints.is_empty() {
                    String::new()
                } else {
                    format!(" {}", hints.join(" "))
                }
            );
        }
    }

    if hints.is_empty() {
        format!("{base}\nHint: Check argument values and target state before retrying `{tool_name}`.")
    } else {
        format!("{base}\nHint: {}", hints.join(" "))
    }
}

fn json_type_label(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn format_enum_options(options: &Value) -> String {
    if let Some(arr) = options.as_array() {
        let items: Vec<String> = arr.iter().map(Value::to_string).collect();
        format!("[{}]", items.join(", "))
    } else {
        options.to_string()
    }
}

fn build_retry_hint(
    full_name: &str,
    schema: &Value,
    missing_required: &[String],
    type_mismatches: &[String],
    enum_violations: &[String],
) -> String {
    let mut parts = Vec::new();
    if !missing_required.is_empty() {
        parts.push(format!(
            "provide required field(s) ({})",
            missing_required.join(", ")
        ));
    }
    if !type_mismatches.is_empty() {
        parts.push("fix argument JSON types to match the schema".to_string());
    }
    if !enum_violations.is_empty() {
        parts.push("choose one of the allowed enum values shown above".to_string());
    }

    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        let keys: Vec<&str> = props.keys().map(String::as_str).take(6).collect();
        if !keys.is_empty() {
            parts.push(format!("accepted parameters include: {}", keys.join(", ")));
        }
    }

    if parts.is_empty() {
        format!("Adjust arguments to match `{full_name}` input schema and retry.")
    } else {
        format!("Re-call `{full_name}`: {}.", parts.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preflight_validator_catches_missing_type_and_enum() {
        let validator = PreflightValidator::new();
        let schema = json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "page": { "type": "integer", "minimum": 1 },
                "format": { "type": "string", "enum": ["pdf", "docx", "html"] }
            },
            "required": ["path", "format"]
        });

        let ok = validator
            .validate(
                "word__export_doc",
                &schema,
                &json!({ "path": "a.docx", "page": 1, "format": "pdf" }),
            )
            .unwrap();
        assert!(matches!(ok, ValidationOutcome::Valid));

        let bad = validator
            .validate(
                "word__export_doc",
                &schema,
                &json!({ "page": "not-an-int", "format": "rtf" }),
            )
            .unwrap();
        match bad {
            ValidationOutcome::Valid => panic!("expected invalid outcome"),
            ValidationOutcome::Invalid(fb) => {
                assert!(fb.missing_required.iter().any(|f| f == "path"));
                assert!(!fb.type_mismatches.is_empty());
                assert!(!fb.enum_violations.is_empty());
                let msg = fb.to_error_message();
                assert!(msg.contains("Missing required"));
                assert!(msg.contains("pdf"));
                assert!(msg.contains("Retry hint"));
            }
        }
    }

    #[test]
    fn format_mcp_execution_error_includes_required_fields() {
        let schema = json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        });
        let msg = format_mcp_execution_error(
            "cad__read_drawing",
            "file not found: plan.dwg",
            Some(&schema),
        );
        assert!(msg.contains("cad__read_drawing"));
        assert!(msg.contains("Expected required arguments: [path]"));
        assert!(msg.contains("Verify the target file path"));
    }
}
