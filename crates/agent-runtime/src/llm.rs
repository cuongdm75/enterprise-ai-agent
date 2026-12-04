use std::sync::Arc;

use agent_llm::{
    ChatRequest, LlmProvider, OllamaProvider, ProviderPingResult, ScriptedProvider,
    scripted_business_mcp_responses, scripted_chat_echo, scripted_mail_triage_responses,
    scripted_pdf_grid_word_responses, scripted_resume_finish,
};
use agent_storage::secrets;
use agent_types::{AppConfig, Message};
use anyhow::Result;
use serde_json::Value;

pub enum ProviderPurpose {
    Flow1 {
        input_file: String,
        workspace: String,
    },
    MailTriage {
        message_json: Value,
        workspace: String,
    },
    BusinessFlow {
        prompt: String,
    },
    Chat {
        prompt: String,
    },
    ResumeFinish,
}

pub fn resolve_ollama_api_key() -> Option<String> {
    if let Some(val) = secrets::get_secret("ollama_api_key") {
        return Some(val);
    }
    std::env::var("OLLAMA_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn build_provider(
    cfg: &AppConfig,
    purpose: ProviderPurpose,
    provider_override: Option<&str>,
) -> Result<Arc<dyn LlmProvider>> {
    let mode = provider_override.unwrap_or(cfg.llm.provider.as_str());
    if mode.eq_ignore_ascii_case("scripted") {
        let responses = match purpose {
            ProviderPurpose::Flow1 {
                input_file,
                workspace,
            } => scripted_pdf_grid_word_responses(&input_file, &workspace),
            ProviderPurpose::MailTriage {
                message_json,
                workspace,
            } => scripted_mail_triage_responses(&message_json, &workspace),
            ProviderPurpose::BusinessFlow { prompt } => scripted_business_mcp_responses(&prompt),
            ProviderPurpose::Chat { prompt } => scripted_chat_echo(&prompt),
            ProviderPurpose::ResumeFinish => scripted_resume_finish(),
        };
        return Ok(Arc::new(ScriptedProvider::new(responses)));
    }

    let api_key = resolve_ollama_api_key();
    let provider = OllamaProvider::from_config(&cfg.llm, api_key)?;
    Ok(Arc::new(provider))
}

pub async fn ping_llm(cfg: &AppConfig) -> Result<ProviderPingResult> {
    if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
        return Ok(ProviderPingResult {
            model: "scripted-m1".to_string(),
            reply: "pong (offline scripted)".to_string(),
        });
    }
    let provider = OllamaProvider::from_config(&cfg.llm, resolve_ollama_api_key())?;
    let resp = provider
        .chat(ChatRequest {
            messages: vec![Message::user("Reply with: pong")],
            tools: Vec::new(),
        })
        .await?;
    Ok(ProviderPingResult {
        model: provider.model_name().to_string(),
        reply: resp.content.trim().to_string(),
    })
}
