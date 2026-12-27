use agent_types::FlowDefinition;

const FLOW_PDF_GRID_WORD: &str = include_str!("../../../flows/pdf-grid-word.toml");
const FLOW_MAIL_TRIAGE: &str = include_str!("../../../flows/mail-triage.toml");
const FLOW_CAD_QTO: &str = include_str!("../../../flows/cad-qto.toml");
const FLOW_MEDIA_BRIEF: &str = include_str!("../../../flows/media-brief-review.toml");
const FLOW_MEETING_NOTES: &str = include_str!("../../../flows/meeting-notes-actions.toml");
const FLOW_DOC_TO_DECK: &str = include_str!("../../../flows/doc-to-deck.toml");
const FLOW_VIDEO_VFX_PIPELINE: &str = include_str!("../../../flows/video-vfx-pipeline.toml");

pub fn builtin_flows() -> Vec<FlowDefinition> {
    vec![
        toml::from_str(FLOW_PDF_GRID_WORD).expect("valid embedded pdf-grid-word.toml"),
        toml::from_str(FLOW_MAIL_TRIAGE).expect("valid embedded mail-triage.toml"),
        toml::from_str(FLOW_CAD_QTO).expect("valid embedded cad-qto.toml"),
        toml::from_str(FLOW_MEDIA_BRIEF).expect("valid embedded media-brief-review.toml"),
        toml::from_str(FLOW_MEETING_NOTES).expect("valid embedded meeting-notes-actions.toml"),
        toml::from_str(FLOW_DOC_TO_DECK).expect("valid embedded doc-to-deck.toml"),
        toml::from_str(FLOW_VIDEO_VFX_PIPELINE).expect("valid embedded video-vfx-pipeline.toml"),
    ]
}

pub fn get_flow(id: &str) -> Option<FlowDefinition> {
    builtin_flows().into_iter().find(|f| f.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_flows_parse_with_real_artcraft_tools() {
        let flows = builtin_flows();
        assert_eq!(flows.len(), 7);

        let f1 = get_flow("pdf-grid-word").unwrap();
        assert!(f1.tool_tiers.contains_key("pdf__doc_open"));
        assert!(f1.tool_tiers.contains_key("grid__write_range"));
        assert!(f1.tool_tiers.contains_key("word__save_document"));

        let f3 = get_flow("cad-qto").unwrap();
        assert!(f3.tool_tiers.contains_key("cad__inspect_drawing"));
        assert!(f3.tool_tiers.contains_key("grid__save_workbook"));

        let f4 = get_flow("media-brief-review").unwrap();
        assert!(f4.servers.contains(&"effect".to_string()));
        assert!(f4.tool_tiers.contains_key("deck__new_presentation"));
        assert!(f4.tool_tiers.contains_key("deck__save_presentation"));

        let f7 = get_flow("video-vfx-pipeline").unwrap();
        assert!(!f7.tainted_input);
        assert!(f7.servers.contains(&"effect".to_string()));
        assert!(f7.servers.contains(&"film".to_string()));
        assert!(f7.tool_tiers.contains_key("effect__batch"));
        assert!(f7.tool_tiers.contains_key("film__command_batch"));
        assert_eq!(f7.steps.len(), 3);
    }
}
