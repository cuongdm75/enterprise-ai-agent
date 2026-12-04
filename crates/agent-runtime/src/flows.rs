use agent_types::FlowDefinition;

const FLOW_PDF_GRID_WORD: &str = include_str!("../../../flows/pdf-grid-word.toml");
const FLOW_MAIL_TRIAGE: &str = include_str!("../../../flows/mail-triage.toml");
const FLOW_CAD_QTO: &str = include_str!("../../../flows/cad-qto.toml");
const FLOW_MEDIA_BRIEF: &str = include_str!("../../../flows/media-brief-review.toml");

pub fn builtin_flows() -> Vec<FlowDefinition> {
    vec![
        toml::from_str(FLOW_PDF_GRID_WORD).expect("valid embedded pdf-grid-word.toml"),
        toml::from_str(FLOW_MAIL_TRIAGE).expect("valid embedded mail-triage.toml"),
        toml::from_str(FLOW_CAD_QTO).expect("valid embedded cad-qto.toml"),
        toml::from_str(FLOW_MEDIA_BRIEF).expect("valid embedded media-brief-review.toml"),
    ]
}

pub fn get_flow(id: &str) -> Option<FlowDefinition> {
    builtin_flows().into_iter().find(|f| f.id == id)
}
