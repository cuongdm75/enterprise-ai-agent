use std::collections::{HashMap, VecDeque};

use serde_json::Value;

const CYCLE_HISTORY_LIMIT: usize = 16;
const MAX_ERROR_MAP_ENTRIES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopAction {
    Continue,
    Warn(String),
    Fail(String),
}

#[derive(Debug, Clone)]
pub struct LoopDetector {
    threshold: usize,
    error_counts: HashMap<String, usize>,
    tool_error_counts: HashMap<String, usize>,
    consecutive_any_tool_errors: usize,
    semantic_noop_counts: HashMap<String, usize>,
    last_signature: Option<String>,
    consecutive_repeats: usize,
    recent_signatures: VecDeque<String>,
    cycle_repeats: usize,
}

impl LoopDetector {
    pub fn new(threshold: usize) -> Self {
        Self {
            threshold: threshold.max(1),
            error_counts: HashMap::new(),
            tool_error_counts: HashMap::new(),
            consecutive_any_tool_errors: 0,
            semantic_noop_counts: HashMap::new(),
            last_signature: None,
            consecutive_repeats: 0,
            recent_signatures: VecDeque::with_capacity(CYCLE_HISTORY_LIMIT),
            cycle_repeats: 0,
        }
    }

    /// Returns the current count of consecutive errors across any tool names.
    pub fn consecutive_any_tool_errors(&self) -> usize {
        self.consecutive_any_tool_errors
    }

    /// Records a semantically empty or unproductive tool call (e.g. repeated `pdf__render_preview`
    /// on a scanned PDF or repeated zero-hit `*_tool_search` queries across varying arguments)
    /// and escalates from `Warn` to `Fail` with an actionable re-route `hint`.
    pub fn record_semantic_noop(&mut self, tool_name: &str, hint: &str) -> LoopAction {
        let count = self
            .semantic_noop_counts
            .entry(tool_name.to_string())
            .or_insert(0);
        *count += 1;

        let (warn_at, fail_at) = if matches!(tool_name, "pdf__render_preview" | "pdf__page_render")
        {
            (5usize, 8usize)
        } else if tool_name.ends_with("__tool_search") {
            (4usize, 7usize)
        } else {
            (self.threshold.max(3), self.threshold.saturating_mul(2).max(6))
        };

        let hint_suffix = if hint.trim().is_empty() {
            String::new()
        } else {
            format!(" Hint: {}", hint.trim())
        };

        if *count >= fail_at {
            return LoopAction::Fail(format!(
                "LoopDetector: `{tool_name}` produced {} consecutive unproductive/empty results.{hint_suffix}",
                *count
            ));
        }
        if *count >= warn_at {
            return LoopAction::Warn(format!(
                "LoopDetector warning: `{tool_name}` called {} times without productive progress.{hint_suffix}",
                *count
            ));
        }
        LoopAction::Continue
    }

    /// Clears the semantic no-op counter for `tool_name` once productive progress is observed.
    pub fn reset_semantic_noop(&mut self, tool_name: &str) {
        self.semantic_noop_counts.remove(tool_name);
    }

    /// Backwards-compatible check returning `Some(reason)` only when the loop should fail the job.
    pub fn record(&mut self, tool_name: &str, args: &Value, is_error: bool) -> Option<String> {
        match self.record_with_tier(tool_name, args, is_error, false) {
            LoopAction::Fail(reason) => Some(reason),
            LoopAction::Continue | LoopAction::Warn(_) => None,
        }
    }

    /// Distinguishes identical failing loops (fail at `threshold`), varying-arg tool failures
    /// (fail at `threshold * 2`), multi-step cyclic oscillations (A->B->A->B), and repeated
    /// ReadOnly polling (warn at `threshold`, hard-fail only at `threshold * 3`).
    pub fn record_with_tier(
        &mut self,
        tool_name: &str,
        args: &Value,
        is_error: bool,
        is_read_only: bool,
    ) -> LoopAction {
        let sig = signature_key(tool_name, args);

        if self.recent_signatures.len() >= CYCLE_HISTORY_LIMIT {
            self.recent_signatures.pop_front();
        }
        self.recent_signatures.push_back(sig.clone());

        if is_error {
            self.consecutive_any_tool_errors = self.consecutive_any_tool_errors.saturating_add(1);
            let count = increment_bounded(&mut self.error_counts, sig.clone(), MAX_ERROR_MAP_ENTRIES);
            if count >= self.threshold {
                return LoopAction::Fail(format!(
                    "LoopDetector: tool `{tool_name}` failed {} times with identical arguments",
                    count
                ));
            }
            let tool_errs =
                increment_bounded(&mut self.tool_error_counts, tool_name.to_string(), MAX_ERROR_MAP_ENTRIES);
            let varying_cap = self.threshold.saturating_mul(2).max(self.threshold + 2);
            if tool_errs >= varying_cap {
                return LoopAction::Fail(format!(
                    "LoopDetector: tool `{tool_name}` failed {} times across varying arguments",
                    tool_errs
                ));
            }
            if self.consecutive_any_tool_errors >= varying_cap {
                return LoopAction::Fail(format!(
                    "LoopDetector: {} consecutive tool errors across varying tools (latest `{tool_name}`)",
                    self.consecutive_any_tool_errors
                ));
            }
            if self.consecutive_any_tool_errors >= self.threshold
                && tool_errs < self.consecutive_any_tool_errors
            {
                self.last_signature = Some(sig);
                self.consecutive_repeats = 1;
                return LoopAction::Warn(format!(
                    "LoopDetector warning: {} consecutive tool errors across multiple tools (latest `{tool_name}`); stop guessing tool names/arguments and check active tool schemas.",
                    self.consecutive_any_tool_errors
                ));
            }
        } else {
            self.consecutive_any_tool_errors = 0;
            self.error_counts.remove(&sig);
            self.tool_error_counts.remove(tool_name);
        }

        if self.last_signature.as_deref() == Some(sig.as_str()) {
            self.consecutive_repeats += 1;
            self.cycle_repeats = 0;
            if is_error {
                if self.consecutive_repeats >= self.threshold {
                    return LoopAction::Fail(format!(
                        "LoopDetector: tool `{tool_name}` repeated {} times consecutively with errors",
                        self.consecutive_repeats
                    ));
                }
            } else if is_read_only {
                let hard_cap = self.threshold.saturating_mul(3).max(self.threshold + 2);
                if self.consecutive_repeats >= hard_cap {
                    return LoopAction::Fail(format!(
                        "LoopDetector: ReadOnly tool `{tool_name}` polled {} times consecutively without progress",
                        self.consecutive_repeats
                    ));
                }
                if self.consecutive_repeats >= self.threshold {
                    return LoopAction::Warn(format!(
                        "LoopDetector warning: ReadOnly tool `{tool_name}` repeated {} times with identical arguments; move to the next step or change arguments.",
                        self.consecutive_repeats
                    ));
                }
            } else {
                let hard_cap = self.threshold.saturating_mul(2).max(self.threshold + 1);
                if self.consecutive_repeats >= hard_cap {
                    return LoopAction::Fail(format!(
                        "LoopDetector: tool `{tool_name}` repeated {} times consecutively",
                        self.consecutive_repeats
                    ));
                }
                if self.consecutive_repeats >= self.threshold {
                    return LoopAction::Warn(format!(
                        "LoopDetector warning: tool `{tool_name}` repeated {} times consecutively with identical arguments; verify if another action is needed.",
                        self.consecutive_repeats
                    ));
                }
            }
        } else {
            self.last_signature = Some(sig);
            self.consecutive_repeats = 1;

            if let Some(period) = detect_trailing_cycle(&self.recent_signatures) {
                self.cycle_repeats += 1;
                let cycle_hard_cap = if is_read_only {
                    self.threshold.saturating_mul(3).max(self.threshold + 2)
                } else {
                    self.threshold.saturating_mul(2).max(self.threshold + 1)
                };
                if self.cycle_repeats >= cycle_hard_cap {
                    return LoopAction::Fail(format!(
                        "LoopDetector: {period}-step cyclic oscillation on `{tool_name}` repeated {} times without progress",
                        self.cycle_repeats
                    ));
                }
                if self.cycle_repeats >= self.threshold {
                    return LoopAction::Warn(format!(
                        "LoopDetector warning: {period}-step cyclic tool pattern detected around `{tool_name}`; change strategy instead of alternating."
                    ));
                }
            } else {
                self.cycle_repeats = 0;
            }
        }

        LoopAction::Continue
    }
}

/// Detects if the tail of `history` ends with a repeating cycle of length 2..=4
/// (e.g. `[..., A, B, A, B]` -> `Some(2)`).
fn detect_trailing_cycle(history: &VecDeque<String>) -> Option<usize> {
    let n = history.len();
    for period in 2..=4 {
        if n < period * 2 {
            continue;
        }
        let mut all_distinct = false;
        let base = n - period;
        for i in 1..period {
            if history[base + i] != history[base] {
                all_distinct = true;
                break;
            }
        }
        if !all_distinct {
            continue;
        }
        let matches = (0..period).all(|i| history[n - period + i] == history[n - 2 * period + i]);
        if matches {
            return Some(period);
        }
    }
    None
}

fn signature_key(tool_name: &str, args: &Value) -> String {
    let canon = canonicalize_json(args);
    let hash = blake3::hash(canon.as_bytes()).to_hex();
    format!("{tool_name}::{}", hash.as_str())
}

fn increment_bounded(map: &mut HashMap<String, usize>, key: String, max_entries: usize) -> usize {
    if !map.contains_key(&key)
        && map.len() >= max_entries
        && let Some(evict_key) = map
            .iter()
            .min_by_key(|(_, count)| **count)
            .map(|(k, _)| k.clone())
    {
        map.remove(&evict_key);
    }
    let count = map.entry(key).or_insert(0);
    *count += 1;
    *count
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn readonly_polling_warns_before_failing_while_errors_fail_at_threshold() {
        let mut ld = LoopDetector::new(3);
        let args = json!({ "after": 0 });

        assert_eq!(
            ld.record_with_tier("fig__wait_for_changes", &args, false, true),
            LoopAction::Continue
        );
        assert_eq!(
            ld.record_with_tier("fig__wait_for_changes", &args, false, true),
            LoopAction::Continue
        );
        // 3rd poll warns instead of immediately failing
        assert!(matches!(
            ld.record_with_tier("fig__wait_for_changes", &args, false, true),
            LoopAction::Warn(_)
        ));
        // Still warns until hard cap (threshold * 3 = 9)
        for _ in 4..9 {
            assert!(matches!(
                ld.record_with_tier("fig__wait_for_changes", &args, false, true),
                LoopAction::Warn(_)
            ));
        }
        assert!(matches!(
            ld.record_with_tier("fig__wait_for_changes", &args, false, true),
            LoopAction::Fail(_)
        ));

        // Identical error loop fails immediately at threshold (3)
        let mut ld_err = LoopDetector::new(3);
        assert_eq!(
            ld_err.record_with_tier("pdf__doc_open", &json!({"path":"x"}), true, false),
            LoopAction::Continue
        );
        assert_eq!(
            ld_err.record_with_tier("pdf__doc_open", &json!({"path":"x"}), true, false),
            LoopAction::Continue
        );
        assert!(matches!(
            ld_err.record_with_tier("pdf__doc_open", &json!({"path":"x"}), true, false),
            LoopAction::Fail(_)
        ));
    }

    #[test]
    fn detects_cyclic_oscillation_and_varying_arg_tool_errors() {
        let mut ld = LoopDetector::new(2);
        let a = json!({"step": 1});
        let b = json!({"step": 2});

        // A -> B -> A -> B (at step 5, trailing [B, A, B, A] completes second half of 2-cycle)
        assert_eq!(ld.record_with_tier("word__inspect_document", &a, false, true), LoopAction::Continue);
        assert_eq!(ld.record_with_tier("word__type_text", &b, false, false), LoopAction::Continue);
        assert_eq!(ld.record_with_tier("word__inspect_document", &a, false, true), LoopAction::Continue);
        assert_eq!(ld.record_with_tier("word__type_text", &b, false, false), LoopAction::Continue);
        assert!(matches!(
            ld.record_with_tier("word__inspect_document", &a, false, true),
            LoopAction::Warn(_)
        ));
        assert!(matches!(
            ld.record_with_tier("word__type_text", &b, false, false),
            LoopAction::Warn(_)
        ));

        // Keep alternating until hard cap fails
        let mut failed = false;
        for i in 0..10 {
            let act = if i % 2 == 0 {
                ld.record_with_tier("word__inspect_document", &a, false, true)
            } else {
                ld.record_with_tier("word__type_text", &b, false, false)
            };
            if matches!(act, LoopAction::Fail(_)) {
                failed = true;
                break;
            }
        }
        assert!(failed, "expected cyclic oscillation to eventually fail");

        // Varying-arg repeated errors on the same tool fail at threshold*2 (here threshold=2 -> 4)
        let mut ld_var = LoopDetector::new(2);
        for i in 0..3 {
            assert_eq!(
                ld_var.record_with_tier("grid__write_range", &json!({"cell": format!("A{i}")}), true, false),
                LoopAction::Continue
            );
        }
        assert!(matches!(
            ld_var.record_with_tier("grid__write_range", &json!({"cell": "A99"}), true, false),
            LoopAction::Fail(_)
        ));
    }

    #[test]
    fn detects_cross_tool_hallucination_errors_and_semantic_noops() {
        let mut ld = LoopDetector::new(2);
        assert_eq!(
            ld.record_with_tier("craft__craft_list_apps", &json!({}), true, false),
            LoopAction::Continue
        );
        // 2nd consecutive error on a different tool triggers cross-tool Warn
        assert!(matches!(
            ld.record_with_tier("photo__list_commands", &json!({}), true, false),
            LoopAction::Warn(_)
        ));
        assert!(matches!(
            ld.record_with_tier("photo__execute", &json!({}), true, false),
            LoopAction::Warn(_)
        ));
        // 4th consecutive error across tools hard-fails (threshold*2 = 4)
        assert!(matches!(
            ld.record_with_tier("photo__command_run", &json!({"cmd": "x"}), true, false),
            LoopAction::Fail(_)
        ));

        // Semantic noop: pdf__render_preview warns at 5th call (>4) and fails at 8th
        let mut ld_sem = LoopDetector::new(3);
        for _ in 0..4 {
            assert_eq!(
                ld_sem.record_semantic_noop("pdf__render_preview", "Use ocr_recognize once."),
                LoopAction::Continue
            );
        }
        assert!(matches!(
            ld_sem.record_semantic_noop("pdf__render_preview", "Use ocr_recognize once."),
            LoopAction::Warn(ref msg) if msg.contains("ocr_recognize")
        ));

        // Semantic noop: pdf__tool_search warns at 4th empty call (>3)
        for _ in 0..3 {
            assert_eq!(
                ld_sem.record_semantic_noop("pdf__tool_search", "Use doc_export_dxf -> cad__save."),
                LoopAction::Continue
            );
        }
        assert!(matches!(
            ld_sem.record_semantic_noop("pdf__tool_search", "Use doc_export_dxf -> cad__save."),
            LoopAction::Warn(ref msg) if msg.contains("doc_export_dxf")
        ));
    }

    #[test]
    fn hashes_large_args_and_caps_error_maps() {
        let mut ld = LoopDetector::new(3);
        let huge = json!({ "content": "X".repeat(50_000) });
        let _ = ld.record_with_tier("file__write_text", &huge, true, false);
        assert!(
            ld.recent_signatures
                .iter()
                .all(|s| s.len() < 128),
            "signature must hash canonical JSON instead of storing raw payload"
        );
        assert!(ld.error_counts.keys().all(|k| k.len() < 128));

        for i in 0..(MAX_ERROR_MAP_ENTRIES + 50) {
            let _ = ld.record_with_tier(
                &format!("srv__tool_{i}"),
                &json!({ "i": i }),
                true,
                false,
            );
            // Reset consecutive counter so loop doesn't stop early on global error cap
            ld.consecutive_any_tool_errors = 0;
        }
        assert!(ld.error_counts.len() <= MAX_ERROR_MAP_ENTRIES);
        assert!(ld.tool_error_counts.len() <= MAX_ERROR_MAP_ENTRIES);
    }
}
