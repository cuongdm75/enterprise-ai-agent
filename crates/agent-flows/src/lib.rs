pub mod compiler;
pub mod store;
pub mod templates;

pub use compiler::{
    FlowError, Result, TriggerSpec, compile_graph, extract_triggers, validate_graph,
};
pub use store::{FlowFormat, FlowStore};
pub use templates::{
    builtin_flow_graphs, default_business_jira_triage_graph, default_cad_qto_graph,
    default_doc_to_deck_graph, default_mail_triage_graph, default_media_brief_graph,
    default_meeting_notes_actions_graph, default_pdf_grid_word_graph,
    default_video_vfx_pipeline_graph, default_zalo_task_triage_graph, flow_graph_from_job,
};

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{FlowEdge, FlowGraph, FlowNode, FlowNodeKind, Job, JobStatus, Step};
    use chrono::Utc;
    use serde_json::json;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    #[test]
    fn rejects_cyclic_graph() {
        let g = FlowGraph {
            id: "cyclic".into(),
            name: "Cyclic".into(),
            description: "invalid".into(),
            tainted_input: false,
            nodes: vec![
                FlowNode {
                    id: "a".into(),
                    kind: FlowNodeKind::Trigger,
                    label: "A".into(),
                    x: 0.0,
                    y: 0.0,
                    config: json!({}),
                },
                FlowNode {
                    id: "b".into(),
                    kind: FlowNodeKind::LogicAi,
                    label: "B".into(),
                    x: 100.0,
                    y: 0.0,
                    config: json!({}),
                },
            ],
            edges: vec![
                FlowEdge {
                    id: "e1".into(),
                    source: "a".into(),
                    target: "b".into(),
                    condition: None,
                },
                FlowEdge {
                    id: "e2".into(),
                    source: "b".into(),
                    target: "a".into(),
                    condition: None,
                },
            ],
            tool_tiers: BTreeMap::new(),
            updated_at: None,
        };
        let err = compile_graph(&g).unwrap_err();
        assert!(matches!(err, FlowError::CycleDetected));
    }

    #[test]
    fn compiles_builtin_flows_with_expected_servers_and_steps() {
        let f1 = compile_graph(&default_pdf_grid_word_graph()).unwrap();
        assert_eq!(f1.id, "pdf-grid-word");
        assert!(!f1.tainted_input);
        assert!(f1.servers.contains(&"pdf".to_string()));
        assert!(f1.servers.contains(&"grid".to_string()));
        assert!(f1.servers.contains(&"word".to_string()));
        assert_eq!(f1.steps.len(), 4);

        let f2 = compile_graph(&default_mail_triage_graph()).unwrap();
        assert_eq!(f2.id, "mail-triage");
        assert!(f2.tainted_input);
        assert!(f2.servers.contains(&"mail".to_string()));
        assert!(f2.servers.contains(&"board".to_string()));

        let fz = compile_graph(&default_zalo_task_triage_graph()).unwrap();
        assert_eq!(fz.id, "zalo-task-triage");
        assert!(fz.tainted_input);
        assert_eq!(fz.servers, vec!["board".to_string(), "zalo".to_string()]);
        assert_eq!(fz.steps.len(), 5);
        assert_eq!(
            fz.tool_tiers.get("request_user_checkpoint"),
            Some(&agent_types::PermissionTier::DraftWrite)
        );
        assert_eq!(
            fz.tool_tiers.get("zalo__zalo_send_message"),
            Some(&agent_types::PermissionTier::ExternalSideEffect)
        );
        assert_eq!(
            fz.tool_tiers.get("zalo__zalo_list_unread"),
            Some(&agent_types::PermissionTier::ReadOnly)
        );

        let f3 = compile_graph(&default_cad_qto_graph()).unwrap();
        assert_eq!(f3.id, "cad-qto");
        assert!(!f3.tainted_input);
        assert!(f3.servers.contains(&"cad".to_string()));
        assert!(f3.servers.contains(&"grid".to_string()));

        let f4 = compile_graph(&default_media_brief_graph()).unwrap();
        assert_eq!(f4.id, "media-brief-review");
        assert!(f4.tainted_input);
        for s in ["vector", "photo", "film", "deck", "mail"] {
            assert!(f4.servers.contains(&s.to_string()), "missing {s}");
        }
    }

    #[test]
    fn store_overrides_builtins_and_roundtrips_json_yaml() {
        let tmp = TempDir::new().unwrap();
        let store = FlowStore::new(tmp.path().to_path_buf());

        let mut g1 = store.get_graph("pdf-grid-word").unwrap().unwrap();
        g1.description = "Custom edited Luồng 1".to_string();
        store.save_graph(&g1).unwrap();

        let reloaded = store.get_graph("pdf-grid-word").unwrap().unwrap();
        assert_eq!(reloaded.description, "Custom edited Luồng 1");

        let yaml = store.export_flow(&reloaded, FlowFormat::Yaml).unwrap();
        let from_yaml = store.import_flow(&yaml, Some(FlowFormat::Yaml)).unwrap();
        assert_eq!(from_yaml.id, "pdf-grid-word");
        assert_eq!(from_yaml.description, "Custom edited Luồng 1");

        let json_str = store.export_flow(&reloaded, FlowFormat::Json).unwrap();
        let from_json = store.import_flow(&json_str, None).unwrap();
        assert_eq!(from_json.name, reloaded.name);

        // Reset restores built-in
        store.delete_flow("pdf-grid-word").unwrap();
        let reset = store.get_graph("pdf-grid-word").unwrap().unwrap();
        assert_ne!(reset.description, "Custom edited Luồng 1");
    }

    #[test]
    fn converts_chat_job_into_valid_dag() {
        let now = Utc::now();
        let job = Job {
            id: "j-1".into(),
            title: "Tổng hợp báo giá".into(),
            source: "chat".into(),
            flow_id: None,
            workspace: "/tmp/ws".into(),
            input_path: None,
            status: JobStatus::Completed,
            tainted: false,
            messages_json: "[]".into(),
            active_servers_json: "[]".into(),
            step_count: 1,
            verify_attempts: 0,
            token_in: 10,
            token_out: 10,
            cost_usd: 0.0,
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        let steps = vec![Step {
            id: "s-1".into(),
            job_id: "j-1".into(),
            step_no: 1,
            phase: "executing".into(),
            tool_name: Some("grid__write_sheet".into()),
            args_json: None,
            result_ref: None,
            status: "ok".into(),
            latency_ms: 10,
            created_at: now,
        }];

        let graph = flow_graph_from_job(&job, &steps, Some("Báo giá tự động"));
        assert_eq!(graph.name, "Báo giá tự động");
        let compiled = compile_graph(&graph).unwrap();
        assert!(compiled.servers.contains(&"grid".to_string()));
    }

    #[test]
    fn compiles_meeting_notes_doc_to_deck_and_business_read_verbs() {
        let m = compile_graph(&default_meeting_notes_actions_graph()).unwrap();
        assert_eq!(m.id, "meeting-notes-actions");
        assert!(m.servers.contains(&"note".to_string()));
        assert!(m.servers.contains(&"board".to_string()));
        assert!(m.servers.contains(&"word".to_string()));

        let d = compile_graph(&default_doc_to_deck_graph()).unwrap();
        assert_eq!(d.id, "doc-to-deck");
        assert!(d.servers.contains(&"pdf".to_string()));
        assert!(d.servers.contains(&"deck".to_string()));

        let v = compile_graph(&default_video_vfx_pipeline_graph()).unwrap();
        assert_eq!(v.id, "video-vfx-pipeline");
        assert!(v.servers.contains(&"effect".to_string()));
        assert!(v.servers.contains(&"film".to_string()));
        assert_eq!(v.steps.len(), 3);

        let g = FlowGraph {
            id: "biz-ro".into(),
            name: "Business Read Check".into(),
            description: "Check read verbs".into(),
            tainted_input: false,
            nodes: vec![FlowNode {
                id: "n1".into(),
                kind: FlowNodeKind::BusinessMcpAction,
                label: "Fetch customer".into(),
                x: 0.0,
                y: 0.0,
                config: json!({
                    "server": "erp",
                    "tool": "erp__fetch_customer_status"
                }),
            }],
            edges: vec![],
            tool_tiers: BTreeMap::new(),
            updated_at: None,
        };
        let compiled = compile_graph(&g).unwrap();
        assert!(
            !compiled.tool_tiers.contains_key("erp__fetch_customer_status"),
            "fetch/status read verb must not auto-escalate to ExternalSideEffect"
        );
    }
}
