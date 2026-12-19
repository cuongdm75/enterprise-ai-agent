use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use chrono::Utc;
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Serialize)]
pub struct TraceEvent<'a> {
    pub ts: String,
    pub job_id: &'a str,
    pub event: &'a str,
    pub data: Value,
}

pub fn append_trace(
    traces_dir: &Path,
    job_id: &str,
    event: &str,
    data: Value,
) -> std::io::Result<()> {
    let path = traces_dir.join(format!("{job_id}.jsonl"));
    let mut file = match OpenOptions::new().create(true).append(true).open(&path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(traces_dir)?;
            OpenOptions::new().create(true).append(true).open(&path)?
        }
        Err(err) => return Err(err),
    };
    let entry = TraceEvent {
        ts: Utc::now().to_rfc3339(),
        job_id,
        event,
        data,
    };
    let line = serde_json::to_string(&entry).unwrap_or_else(|_| "{}".to_string());
    writeln!(file, "{line}")?;
    Ok(())
}
