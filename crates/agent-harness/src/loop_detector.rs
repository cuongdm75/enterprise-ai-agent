use std::collections::{HashMap, VecDeque};

use serde_json::Value;

const CYCLE_HISTORY_LIMIT: usize = 16;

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
            last_signature: None,
            consecutive_repeats: 0,
            recent_signatures: VecDeque::with_capacity(CYCLE_HISTORY_LIMIT),
            cycle_repeats: 0,
        }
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
        let canon = canonicalize_json(args);
        let sig = format!("{tool_name}::{canon}");

        if self.recent_signatures.len() >= CYCLE_HISTORY_LIMIT {
            self.recent_signatures.pop_front();
        }
        self.recent_signatures.push_back(sig.clone());

        if is_error {
            let count = self.error_counts.entry(sig.clone()).or_insert(0);
            *count += 1;
            if *count >= self.threshold {
                return LoopAction::Fail(format!(
                    "LoopDetector: tool `{tool_name}` failed {} times with identical arguments",
                    *count
                ));
            }
            let tool_errs = self.tool_error_counts.entry(tool_name.to_string()).or_insert(0);
            *tool_errs += 1;
            let varying_cap = self.threshold.saturating_mul(2).max(self.threshold + 2);
            if *tool_errs >= varying_cap {
                return LoopAction::Fail(format!(
                    "LoopDetector: tool `{tool_name}` failed {} times across varying arguments",
                    *tool_errs
                ));
            }
        } else {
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
}
