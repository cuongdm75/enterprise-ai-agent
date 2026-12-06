use std::sync::Arc;

use agent_harness::{ModelFactory, ModelPool, ModelPoolEntry};
use agent_llm::{
    ChatRequest, LlmProvider, OllamaProvider, OpenAiCompatibleProvider, ProviderPingResult,
    ScriptedProvider, infer_vision_support, probe_ollama_model_capabilities,
    scripted_business_mcp_responses, scripted_cad_qto_responses, scripted_chat_echo,
    scripted_mail_triage_responses, scripted_media_brief_responses,
    scripted_pdf_grid_word_responses, scripted_resume_finish,
};
use agent_storage::secrets;
use agent_types::{AppConfig, FlowDefinition, LlmModelProfile, Message};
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

pub fn build_provider_for_profile(
    cfg: &AppConfig,
    profile: &LlmModelProfile,
) -> Result<Arc<dyn LlmProvider>> {
    let model = profile.model.trim();
    if model.is_empty() {
        anyhow::bail!("model profile `{}` has an empty model name", profile.id);
    }

    let mode = profile
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.llm.provider.as_str());
    if mode.eq_ignore_ascii_case("scripted") {
        return Ok(Arc::new(ScriptedProvider::new(scripted_chat_echo(model))));
    }

    let base_url = profile
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.llm.base_url.as_str());

    let mut profile_cfg = cfg.llm.clone();
    profile_cfg.provider = mode.to_string();
    profile_cfg.base_url = base_url.to_string();
    profile_cfg.model = model.to_string();

    let api_key = resolve_provider_api_key(mode);
    if is_openai_compatible_mode(mode) {
        Ok(Arc::new(OpenAiCompatibleProvider::from_config(
            &profile_cfg,
            api_key,
        )?))
    } else {
        Ok(Arc::new(OllamaProvider::from_config(
            &profile_cfg,
            api_key,
        )?))
    }
}

pub fn build_provider_for_model_name(
    cfg: &AppConfig,
    model_name: &str,
) -> Option<Arc<dyn LlmProvider>> {
    if cfg.llm.provider.trim().eq_ignore_ascii_case("scripted") {
        return None;
    }
    let trimmed = model_name.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut model_cfg = cfg.llm.clone();
    model_cfg.model = trimmed.to_string();
    let api_key = resolve_provider_api_key(&model_cfg.provider);
    if is_openai_compatible_mode(&model_cfg.provider) {
        OpenAiCompatibleProvider::from_config(&model_cfg, api_key)
            .ok()
            .map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
    } else {
        OllamaProvider::from_config(&model_cfg, api_key)
            .ok()
            .map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
    }
}

pub fn build_model_pool(
    cfg: &AppConfig,
    default_provider: Arc<dyn LlmProvider>,
) -> Arc<ModelPool> {
    if default_provider.model_name().starts_with("scripted") {
        return Arc::new(ModelPool::single(default_provider));
    }

    let profiles = cfg
        .llm
        .effective_profiles(cfg.harness.vision_model.as_deref());
    let mut entries = Vec::with_capacity(profiles.len());
    for mut profile in profiles {
        profile.supports_vision = profile.supports_vision
            || profile.role.eq_ignore_ascii_case("vision")
            || infer_vision_support(&profile.model);
        match build_provider_for_profile(cfg, &profile) {
            Ok(provider) => entries.push(ModelPoolEntry { profile, provider }),
            Err(err) => {
                tracing::warn!(
                    profile_id = %profile.id,
                    model = %profile.model,
                    error = %err,
                    "failed to build provider for model profile; skipping entry"
                );
            }
        }
    }

    let cfg_clone = cfg.clone();
    let factory: ModelFactory =
        Arc::new(move |name: &str| build_provider_for_model_name(&cfg_clone, name));

    Arc::new(ModelPool::new(default_provider, entries, Some(factory)))
}

pub fn build_vision_provider(cfg: &AppConfig) -> Option<Arc<dyn LlmProvider>> {
    let vm = cfg
        .harness
        .vision_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    build_provider_for_model_name(cfg, vm)
}

pub async fn check_vision_status(cfg: &AppConfig) -> VisionStatusDto {
    let recommended = recommended_cloud_vision_models();
    let profiles = cfg
        .llm
        .effective_profiles(cfg.harness.vision_model.as_deref());
    let legacy_vision_model = cfg
        .harness
        .vision_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if cfg.llm.provider.eq_ignore_ascii_case("scripted") {
        let vision_model = legacy_vision_model.or_else(|| {
            profiles
                .iter()
                .find(|p| p.supports_vision || p.role.eq_ignore_ascii_case("vision"))
                .map(|p| p.model.clone())
        });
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

    let mut probed_profiles: Vec<(LlmModelProfile, bool)> = Vec::with_capacity(profiles.len());
    for profile in &profiles {
        let p_provider = profile
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(cfg.llm.provider.as_str());
        let p_base_url = profile
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(cfg.llm.base_url.as_str());
        let p_api_key = resolve_provider_api_key(p_provider);
        let supports = if p_provider.eq_ignore_ascii_case("scripted") {
            true
        } else if is_openai_compatible_mode(p_provider) {
            infer_vision_support(&profile.model)
        } else {
            probe_ollama_model_capabilities(p_base_url, &profile.model, p_api_key.as_deref())
                .await
                .supports_vision
        };
        probed_profiles.push((profile.clone(), supports));
    }

    let primary_supports_vision = if let Some((_, supports)) = probed_profiles
        .iter()
        .find(|(p, _)| p.model.eq_ignore_ascii_case(cfg.llm.model.trim()))
    {
        *supports
    } else {
        let is_openai = is_openai_compatible_mode(&cfg.llm.provider);
        let api_key = resolve_provider_api_key(&cfg.llm.provider);
        if is_openai {
            infer_vision_support(&cfg.llm.model)
        } else {
            probe_ollama_model_capabilities(&cfg.llm.base_url, &cfg.llm.model, api_key.as_deref())
                .await
                .supports_vision
        }
    };

    let legacy_vision_supports = match legacy_vision_model.as_deref() {
        Some(vm) => {
            if let Some((_, supports)) = probed_profiles
                .iter()
                .find(|(p, _)| p.model.eq_ignore_ascii_case(vm))
            {
                *supports
            } else if is_openai_compatible_mode(&cfg.llm.provider) {
                infer_vision_support(vm)
            } else {
                let api_key = resolve_provider_api_key(&cfg.llm.provider);
                probe_ollama_model_capabilities(&cfg.llm.base_url, vm, api_key.as_deref())
                    .await
                    .supports_vision
            }
        }
        None => false,
    };

    let vision_profile_match = probed_profiles
        .iter()
        .find(|(p, ok)| *ok && p.role.eq_ignore_ascii_case("vision"))
        .or_else(|| {
            probed_profiles
                .iter()
                .find(|(p, ok)| *ok && !p.model.eq_ignore_ascii_case(cfg.llm.model.trim()))
        })
        .or_else(|| probed_profiles.iter().find(|(_, ok)| *ok));

    let (vision_model, vision_model_supports_vision) = if let Some(vm) =
        legacy_vision_model.as_ref().filter(|_| legacy_vision_supports)
    {
        (Some(vm.clone()), true)
    } else if let Some((profile, _)) = vision_profile_match {
        (Some(profile.model.clone()), true)
    } else {
        let fallback_vm = legacy_vision_model.or_else(|| {
            probed_profiles
                .iter()
                .find(|(p, _)| p.role.eq_ignore_ascii_case("vision"))
                .map(|(p, _)| p.model.clone())
        });
        (fallback_vm, false)
    };

    let any_profile_vision = probed_profiles.iter().any(|(_, ok)| *ok);
    let effective_vision_ready =
        primary_supports_vision || vision_model_supports_vision || any_profile_vision;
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
