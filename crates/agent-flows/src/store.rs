use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use agent_types::{FlowDefinition, FlowGraph};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::compiler::{FlowError, Result, compile_graph, validate_graph};
use crate::templates::builtin_flow_graphs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlowFormat {
    Json,
    Yaml,
}

#[derive(Debug, Clone)]
pub struct FlowStore {
    flows_dir: PathBuf,
}

impl FlowStore {
    pub fn new(flows_dir: PathBuf) -> Self {
        Self { flows_dir }
    }

    pub fn flows_dir(&self) -> &Path {
        &self.flows_dir
    }

    pub fn list_flows(&self) -> Result<Vec<FlowGraph>> {
        let mut by_id: BTreeMap<String, FlowGraph> = BTreeMap::new();
        for g in builtin_flow_graphs() {
            by_id.insert(g.id.clone(), g);
        }

        if self.flows_dir.exists() {
            for entry in fs::read_dir(&self.flows_dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(&path)
                    && let Ok(graph) = serde_json::from_str::<FlowGraph>(&raw)
                {
                    by_id.insert(graph.id.clone(), graph);
                }
            }
        }

        Ok(by_id.into_values().collect())
    }

    pub fn get_graph(&self, id: &str) -> Result<Option<FlowGraph>> {
        let custom_path = self.flow_file_path(id);
        if custom_path.exists() {
            let raw = fs::read_to_string(custom_path)?;
            let graph: FlowGraph = serde_json::from_str(&raw)?;
            return Ok(Some(graph));
        }
        Ok(builtin_flow_graphs().into_iter().find(|g| g.id == id))
    }

    pub fn get_compiled(&self, id: &str) -> Result<Option<FlowDefinition>> {
        match self.get_graph(id)? {
            Some(g) => Ok(Some(compile_graph(&g)?)),
            None => Ok(None),
        }
    }

    pub fn save_graph(&self, graph: &FlowGraph) -> Result<FlowDefinition> {
        let mut copy = graph.clone();
        copy.updated_at = Some(Utc::now());
        let compiled = compile_graph(&copy)?;

        fs::create_dir_all(&self.flows_dir)?;
        let out_path = self.flow_file_path(&copy.id);
        let raw = serde_json::to_string_pretty(&copy)?;
        fs::write(out_path, raw)?;
        Ok(compiled)
    }

    pub fn delete_flow(&self, id: &str) -> Result<()> {
        let path = self.flow_file_path(id);
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn export_flow(&self, graph: &FlowGraph, format: FlowFormat) -> Result<String> {
        match format {
            FlowFormat::Json => Ok(serde_json::to_string_pretty(graph)?),
            FlowFormat::Yaml => Ok(serde_yaml::to_string(graph)?),
        }
    }

    pub fn import_flow(&self, raw: &str, format: Option<FlowFormat>) -> Result<FlowGraph> {
        let fmt = format.unwrap_or_else(|| {
            if raw.trim_start().starts_with('{') {
                FlowFormat::Json
            } else {
                FlowFormat::Yaml
            }
        });
        let graph: FlowGraph = match fmt {
            FlowFormat::Json => serde_json::from_str(raw)?,
            FlowFormat::Yaml => serde_yaml::from_str(raw).map_err(FlowError::Yaml)?,
        };
        validate_graph(&graph)?;
        Ok(graph)
    }

    fn flow_file_path(&self, id: &str) -> PathBuf {
        let safe: String = id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.flows_dir.join(format!("{safe}.json"))
    }
}
