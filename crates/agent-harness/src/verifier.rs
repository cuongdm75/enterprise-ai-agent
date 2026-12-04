use std::fs;
use std::path::Path;

use crate::domain_verifier::verify_domain_file;

const SPREADSHEET_ERRORS: &[&str] = &["#REF!", "#DIV/0!", "#VALUE!", "#NAME?"];
const DOC_PLACEHOLDERS: &[&str] = &["[TODO]", "{{"];

#[derive(Debug, Clone)]
pub struct VerificationIssue {
    pub file_path: String,
    pub message: String,
}

pub fn verify_files(paths: &[String]) -> Vec<VerificationIssue> {
    let mut issues = Vec::new();
    for raw in paths {
        let path = Path::new(raw);
        if !path.exists() || !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };

        if matches!(ext.as_str(), "csv" | "xlsx") {
            for marker in SPREADSHEET_ERRORS {
                if content.contains(marker) {
                    issues.push(VerificationIssue {
                        file_path: raw.clone(),
                        message: format!("Spreadsheet contains formula error `{marker}`"),
                    });
                }
            }
        } else if matches!(ext.as_str(), "md" | "docx" | "txt") {
            for marker in DOC_PLACEHOLDERS {
                if content.contains(marker) {
                    issues.push(VerificationIssue {
                        file_path: raw.clone(),
                        message: format!("Document contains unresolved placeholder `{marker}`"),
                    });
                }
            }
        }

        issues.extend(verify_domain_file(raw, &ext, &content));
    }
    issues
}
