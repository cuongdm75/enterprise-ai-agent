use std::sync::Arc;

use agent_llm::{
    ChatRequest, LlmProvider, OllamaProvider, OpenAiCompatibleProvider, ProviderPingResult,
    ScriptedProvider, scripted_business_mcp_responses, scripted_cad_qto_responses,
    scripted_chat_echo, scripted_mail_triage_responses, scripted_media_brief_responses,
    scripted_pdf_grid_word_responses, scripted_resume_finish,
};
use agent_storage::secrets;
use agent_types::{AppConfig, FlowDefinition, Message};
use anyhow::Result;
use serde_json::Value;

pub enum ProviderPurpose {
    Flow1 {
        input_file: String,
        workspace: String,
    },
    CadQto {
        input_file: String,
        workspace: String,
    },
    MediaBrief {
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

pub fn purpose_for_flow(
    flow: &FlowDefinition,
    input: Option<&str>,
    workspace: &str,
    prompt: &str,
) -> ProviderPurpose {
    if flow.id == "cad-qto" || (input.is_some() && flow.servers.iter().any(|s| s == "cad")) {
        return ProviderPurpose::CadQto {
            input_file: input.unwrap_or_default().to_string(),
            workspace: workspace.to_string(),
        };
    }
    if flow.id == "media-brief-review"
        || (input.is_some()
            && flow
                .servers
                .iter()
                .any(|s| matches!(s.as_str(), "vector" | "photo" | "film")))
    {
        return ProviderPurpose::MediaBrief {
            input_file: input.unwrap_or_default().to_string(),
            workspace: workspace.to_string(),
        };
    }
    if flow.servers.iter().any(|s| s == "jira" || s == "erp") {
        ProviderPurpose::BusinessFlow {
            prompt: prompt.to_string(),
        }
    } else if let Some(inp) = input {
        ProviderPurpose::Flow1 {
            input_file: inp.to_string(),
            workspace: workspace.to_string(),
        }
    } else {
        ProviderPurpose::Chat {
            prompt: prompt.to_string(),
        }
    }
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

pub fn resolve_provider_api_key(provider: &str) -> Option<String> {
    let lower = provider.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "openai" | "openai_compatible" | "openai-compatible" | "openrouter"
    ) {
        if let Some(val) = secrets::get_secret("openai_api_key") {
            return Some(val);
        }
        if let Ok(val) = std::env::var("OPENAI_API_KEY") {
            let t = val.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    resolve_ollama_api_key()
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
            ProviderPurpose::CadQto {
                input_file,
                workspace,
            } => scripted_cad_qto_responses(&input_file, &workspace),
            ProviderPurpose::MediaBrief {
                input_file,
                workspace,
            } => scripted_media_brief_responses(&input_file, &workspace),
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

    let api_key = resolve_provider_api_key(mode);
    if matches!(
        mode.trim().to_ascii_lowercase().as_str(),
        "openai" | "openai_compatible" | "openai-compatible" | "openrouter"
    ) {
        let provider = OpenAiCompatibleProvider::from_config(&cfg.llm, api_key)?;
        return Ok(Arc::new(provider));
    }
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
    let provider = build_provider(
        cfg,
        ProviderPurpose::Chat {
            prompt: "ping".to_string(),
        },
        None,
    )?;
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
