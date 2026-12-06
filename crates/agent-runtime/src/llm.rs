use std::sync::Arc;

use agent_llm::{
    ChatRequest, LlmProvider, OllamaProvider, OpenAiCompatibleProvider, ProviderPingResult,
    ScriptedProvider, infer_vision_support, probe_ollama_model_capabilities,
    scripted_business_mcp_responses, scripted_cad_qto_responses, scripted_chat_echo,
    scripted_mail_triage_responses, scripted_media_brief_responses,
    scripted_pdf_grid_word_responses, scripted_resume_finish,
};
use agent_storage::secrets;
use agent_types::{AppConfig, FlowDefinition, Message};
use anyhow::Result;
use serde::{Deserialize, Serialize};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionStatusDto {
    pub provider: String,
    pub primary_model: String,
    pub primary_supports_vision: bool,
    pub vision_model: Option<String>,
    pub vision_model_supports_vision: bool,
    pub effective_vision_ready: bool,
    pub warning_vi: Option<String>,
    pub guidance_vi: Option<String>,
    pub recommended_cloud_models: Vec<String>,
}

pub fn recommended_cloud_vision_models() -> Vec<String> {
    vec![
        "gemma4:31b".to_string(),
        "kimi-k3".to_string(),
        "glm-5.4".to_string(),
        "mistral-large-4".to_string(),
        "deepseek-v4.1-flash".to_string(),
    ]
}

fn is_openai_compatible_mode(mode: &str) -> bool {
    matches!(
        mode.trim().to_ascii_lowercase().as_str(),
        "openai" | "openai_compatible" | "openai-compatible" | "openrouter"
    )
}

pub fn build_vision_provider(cfg: &AppConfig) -> Option<Arc<dyn LlmProvider>> {
    if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
        return None;
    }
    let vm = cfg
        .harness
        .vision_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    let mut vision_llm_cfg = cfg.llm.clone();
    vision_llm_cfg.model = vm.to_string();
    let api_key = resolve_provider_api_key(&cfg.llm.provider);
    if is_openai_compatible_mode(&cfg.llm.provider) {
        OpenAiCompatibleProvider::from_config(&vision_llm_cfg, api_key)
            .ok()
            .map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
    } else {
        OllamaProvider::from_config(&vision_llm_cfg, api_key)
            .ok()
            .map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
    }
}

pub async fn check_vision_status(cfg: &AppConfig) -> VisionStatusDto {
    let recommended = recommended_cloud_vision_models();
    let vision_model = cfg
        .harness
        .vision_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
        return VisionStatusDto {
            provider: cfg.llm.provider.clone(),
            primary_model: cfg.llm.model.clone(),
            primary_supports_vision: true,
            vision_model,
            vision_model_supports_vision: true,
            effective_vision_ready: true,
            warning_vi: None,
            guidance_vi: None,
            recommended_cloud_models: recommended,
        };
    }

    let is_openai = is_openai_compatible_mode(&cfg.llm.provider);
    let api_key = resolve_provider_api_key(&cfg.llm.provider);

    let primary_supports_vision = if is_openai {
        infer_vision_support(&cfg.llm.model)
    } else {
        probe_ollama_model_capabilities(&cfg.llm.base_url, &cfg.llm.model, api_key.as_deref())
            .await
            .supports_vision
    };

    let vision_model_supports_vision = match vision_model.as_deref() {
        Some(vm) => {
            if is_openai {
                infer_vision_support(vm)
            } else {
                probe_ollama_model_capabilities(&cfg.llm.base_url, vm, api_key.as_deref())
                    .await
                    .supports_vision
            }
        }
        None => false,
    };

    let effective_vision_ready = primary_supports_vision || vision_model_supports_vision;
    let (warning_vi, guidance_vi) = if effective_vision_ready {
        (None, None)
    } else {
        let warn = match vision_model.as_deref() {
            Some(vm) => format!(
                "Model chính `{}` và Vision Model `{vm}` đều chưa hỗ trợ đọc ảnh (Vision).",
                cfg.llm.model
            ),
            None => format!(
                "Model chính `{}` không hỗ trợ đọc ảnh/bản vẽ (Vision) và chưa cấu hình Vision Model bổ trợ.",
                cfg.llm.model
            ),
        };
        let guide = "Vào Cài đặt → Vision Model và chọn một model hỗ trợ Vision trên Ollama Cloud (khuyên dùng: `gemma4:31b`, hoặc `kimi-k3`, `glm-5.4`, `mistral-large-4`, `deepseek-v4.1-flash`) để agent đọc được trang PDF bản vẽ/ảnh và chạy Visual Verifier.".to_string();
        (Some(warn), Some(guide))
    };

    VisionStatusDto {
        provider: cfg.llm.provider.clone(),
        primary_model: cfg.llm.model.clone(),
        primary_supports_vision,
        vision_model,
        vision_model_supports_vision,
        effective_vision_ready,
        warning_vi,
        guidance_vi,
        recommended_cloud_models: recommended,
    }
}
