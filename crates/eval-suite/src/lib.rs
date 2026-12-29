//! End-to-end evaluation, benchmark, dry-run pool, and isolation test suite
//! for the Enterprise AI Agent harness and MCP dynamic router.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use mcp_router::{ToolRegistry, build_mock_catalog, default_embedder};

pub mod grader;
pub mod live_sota;
pub mod llm_judge;
pub mod local_benchmark;
pub use grader::{
    CodeBasedGrader, CodeGraderConfig, CriterionScore, GraderVerdict, GradingInput, GradingTier,
    HumanExportBundle, HumanReviewRecord, MODEL_GRADER_ENV_FLAG, ModelBasedGrader,
    ModelGraderConfig, RubricCriterion, SystemTranscript, ThreeTierBatchReport, ThreeTierGrader,
    ThreeTierGradingResult, TierGradeResult, TraceNode, TraceRecord, default_rubric,
    model_grader_env_enabled,
};
pub use local_benchmark::{
    BenchmarkMode, BenchmarkTaskResult, BenchmarkTaskSpec, LocalBenchmarkConfig,
    LocalBenchmarkMetrics, LocalBenchmarkReport, available_suites, detect_placeholder_leaks,
    format_benchmark_table, run_local_benchmark, run_offline_default_benchmark,
};

/// Builds the 126-tool default mock catalog [`ToolRegistry`] using [`default_embedder`].
pub fn build_default_catalog_registry() -> ToolRegistry {
    let embedder = default_embedder();
    ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref())
        .expect("default 126-tool mock catalog registry should build")
}

/// Resolves the compiled `mock-craft-mcp` binary path in `target/debug`, building
/// it on demand via `cargo build -p mock-craft-mcp` if it is not yet present.
pub fn resolve_mock_craft_mcp_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let exe_name = if cfg!(windows) {
            "mock-craft-mcp.exe"
        } else {
            "mock-craft-mcp"
        };

        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("eval-suite must live under <workspace>/crates/eval-suite")
            .to_path_buf();

        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_root.join("target"));
        let candidate = target_dir.join("debug").join(exe_name);

        if !candidate.exists() {
            let status = Command::new("cargo")
                .args(["build", "-p", "mock-craft-mcp"])
                .current_dir(&workspace_root)
                .status()
                .expect("failed to invoke cargo build -p mock-craft-mcp");
            assert!(
                status.success(),
                "cargo build -p mock-craft-mcp failed with status {status}"
            );
        }

        assert!(
            candidate.exists(),
            "mock-craft-mcp binary missing at {}",
            candidate.display()
        );
        candidate
    })
    .clone()
}

/// Recursively collects all file paths under `dir`.
pub fn collect_files_recursive(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if !dir.exists() {
        return Ok(out);
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            out.extend(collect_files_recursive(&path)?);
        } else {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}
