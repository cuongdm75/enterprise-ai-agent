use std::collections::HashMap;

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct LoopDetector {
    threshold: usize,
    error_counts: HashMap<String, usize>,
    last_signature: Option<String>,
    consecutive_repeats: usize,
}

impl LoopDetector {
    pub fn new(threshold: usize) -> Self {
        Self {
            threshold: threshold.max(1),
            error_counts: HashMap::new(),
            last_signature: None,
            consecutive_repeats: 0,
        }
    }

    pub fn record(&mut self, tool_name: &str, args: &Value, is_error: bool) -> Option<String> {
        let canon = canonicalize_json(args);
        let sig = format!("{tool_name}::{canon}");

        if is_error {
            let count = self.error_counts.entry(sig.clone()).or_insert(0);
            *count += 1;
            if *count >= self.threshold {
                return Some(format!(
                    "LoopDetector: tool `{tool_name}` failed {} times with identical arguments",
                    *count
                ));
            }
        } else {
            self.error_counts.remove(&sig);
        }

        if self.last_signature.as_deref() == Some(sig.as_str()) {
            self.consecutive_repeats += 1;
            if self.consecutive_repeats >= self.threshold {
                return Some(format!(
                    "LoopDetector: tool `{tool_name}` repeated {} times consecutively",
                    self.consecutive_repeats
                ));
            }
        } else {
            self.last_signature = Some(sig);
            self.consecutive_repeats = 1;
        }

        None
    }
}

fn canonicalize_json(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonicalize_json(&map[k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonicalize_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}
