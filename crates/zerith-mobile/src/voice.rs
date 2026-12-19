//! Voice Mode OpenRouter bridge (TTS/STT) and model catalog.
//!
//! Security boundary: the OpenRouter API key never leaves the PC. The iOS app
//! calls `/v1/voice/models`, `/v1/voice/tts` and `/v1/voice/stt` over its
//! normal authenticated `/v1/*` channel (loopback or VPS relay), and the PC
//! calls OpenRouter with the key already configured in Zerith's providers.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Value};
use zerith_core::{Paths, Settings};

use crate::hub::MobileHub;
use crate::types::ApiError;

const OPENROUTER_TTS_URL: &str = "https://openrouter.ai/api/v1/audio/speech";
const OPENROUTER_STT_URL: &str = "https://openrouter.ai/api/v1/audio/transcriptions";
const GROQ_STT_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
const GROQ_CHAT_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
const OPENCODE_GO_CHAT_URL: &str = "https://opencode.ai/inference/go/openai/v1/chat/completions";
const OPENROUTER_CHAT_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const GEMINI_AUTH_TOKENS_URL: &str =
    "https://generativelanguage.googleapis.com/v1alpha/auth_tokens";
const GEMINI_LIVE_WS_BASE: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1alpha.GenerativeService.BidiGenerateContentConstrained";
pub const GEMINI_LIVE_MODEL: &str = "models/gemini-4-live";
pub const DEFAULT_GEMINI_LIVE_VOICE: &str = "Aoede";
pub const ALLOWED_GEMINI_LIVE_VOICES: &[&str] = &["Aoede", "Puck", "Charon", "Kore", "Fenrir"];
const CONCIERGE_TIMEOUT: Duration = Duration::from_secs(6);
const NETWORK_STT_PROMPT: &str = "Zerith, ONT, OLT, GPON, PPPoE, VLAN, Parks, Huawei, ZTE, Fiberhome, MikroTik, BGP, OSPF, CGNAT, ASN, SNMP, Zabbix, Proxmox, Amauri";
const MAX_TTS_CHARS: usize = 1500;
const MAX_AUDIO_BYTES: usize = 4 * 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);

pub const DEFAULT_TTS_MODEL: &str = "local:ios-speech";
pub const DEFAULT_EDGE_TTS_MODEL: &str = "edge:pt-BR-FranciscaNeural";
pub const DEFAULT_STT_MODEL: &str = "local:ios-speech";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceModelInfo {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub kind: &'static str,
    pub is_free: bool,
    pub is_local: bool,
    pub pt_br: bool,
    pub price_label: String,
    pub note: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_voice: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<String>,
}

pub fn tts_catalog() -> Vec<VoiceModelInfo> {
    vec![
        VoiceModelInfo {
            id: "edge:pt-BR-FranciscaNeural".into(),
            label: "Francisca Neural (pt-BR)".into(),
            provider: "Edge Neural (PC)".into(),
            kind: "tts",
            is_free: true,
            is_local: true,
            pt_br: true,
            price_label: "Grátis · Sem limite (PC)".into(),
            note:
                "Voz neural brasileira natural via PC (requer edge-tts), sem limite de requisições."
                    .into(),
            default_voice: Some("pt-BR-FranciscaNeural".into()),
            voices: vec!["pt-BR-FranciscaNeural".into()],
        },
        VoiceModelInfo {
            id: "edge:pt-BR-AntonioNeural".into(),
            label: "Antonio Neural (pt-BR)".into(),
            provider: "Edge Neural (PC)".into(),
            kind: "tts",
            is_free: true,
            is_local: true,
            pt_br: true,
            price_label: "Grátis · Sem limite (PC)".into(),
            note: "Voz neural masculina pt-BR natural via PC (requer edge-tts), sem limite.".into(),
            default_voice: Some("pt-BR-AntonioNeural".into()),
            voices: vec!["pt-BR-AntonioNeural".into()],
        },
        VoiceModelInfo {
            id: "local:ios-speech".into(),
            label: "Voz nativa do iPhone".into(),
            provider: "iOS".into(),
            kind: "tts",
            is_free: true,
            is_local: true,
            pt_br: true,
            price_label: "Grátis (offline)".into(),
            note: "AVSpeechSynthesizer no aparelho — latência zero e sem limite.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "fish-audio/s3-pro:free".into(),
            label: "Fish Audio S3 Pro".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: true,
            is_local: false,
            pt_br: true,
            price_label: "Grátis ($0 · fair-use)".into(),
            note: "Flagship de baixa latência para agentes de voz.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "heygen/heygen-voice-1-turbo:free".into(),
            label: "HeyGen Voice 1 Turbo".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: true,
            is_local: false,
            pt_br: true,
            price_label: "Grátis ($0 · fair-use)".into(),
            note: "Alternativa gratuita rápida (vozes bram/sabrina).".into(),
            default_voice: Some("sabrina".into()),
            voices: vec!["sabrina".into(), "bram".into()],
        },
        VoiceModelInfo {
            id: "fish-audio/s2.1-pro-free:free".into(),
            label: "Fish Audio S2.1 Pro Free".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: true,
            is_local: false,
            pt_br: true,
            price_label: "Grátis ($0 · fair-use)".into(),
            note: "Variante gratuita estável da família Fish Audio.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "qwen/qwen-audio-3.1-tts-flash".into(),
            label: "Qwen Audio 3.1 TTS Flash".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "$0,23 in / $1,87 out (1M tok)".into(),
            note: "Melhor custo-benefício moderno com voz pt-BR nativa.".into(),
            default_voice: Some("qwen-audio-3.1-tts-flash-aurora_pt_br".into()),
            voices: vec![
                "qwen-audio-3.1-tts-flash-aurora_pt_br".into(),
                "qwen-audio-3.1-tts-flash-farol_pt".into(),
            ],
        },
        VoiceModelInfo {
            id: "hexgrad/kokoro-82m".into(),
            label: "Kokoro 82M".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "$0,99 / 1M chars (~5.000 resp./$1)".into(),
            note: "Modelo pago mais barato; vozes em português.".into(),
            default_voice: Some("pf_dora".into()),
            voices: vec!["pf_dora".into(), "pm_alex".into(), "pm_santa".into()],
        },
        VoiceModelInfo {
            id: "google/gemini-3.8-flash-lite-tts".into(),
            label: "Gemini 3.8 Flash Lite TTS".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "$0,50 in / $6,00 out (1M tok)".into(),
            note: "Rápido e consistente em alto volume.".into(),
            default_voice: Some("Umbriel".into()),
            voices: vec!["Umbriel".into()],
        },
        VoiceModelInfo {
            id: "microsoft/mai-voice-2.1-flash".into(),
            label: "Microsoft MAI-Voice 2.1 Flash".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "$15 / 1M chars".into(),
            note: "6 vozes brasileiras naturais para tempo real.".into(),
            default_voice: Some("pt-BR-Luana:MAI-Voice-2.1-Flash".into()),
            voices: vec![
                "pt-BR-Luana:MAI-Voice-2.1-Flash".into(),
                "pt-BR-Caio:MAI-Voice-2.1-Flash".into(),
                "pt-BR-Pedro:MAI-Voice-2.1-Flash".into(),
                "pt-BR-Rafael:MAI-Voice-2.1-Flash".into(),
            ],
        },
        VoiceModelInfo {
            id: "fish-audio/s3-pro".into(),
            label: "Fish Audio S3 Pro (pago)".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "$15 / 1M bytes".into(),
            note: "Mesmo motor do gratuito, sem limite de fair-use.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "elevenlabs/eleven-v3".into(),
            label: "ElevenLabs Eleven v3".into(),
            provider: "OpenRouter".into(),
            kind: "tts",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "$80 / 1M chars".into(),
            note: "Máxima expressividade (custo premium).".into(),
            default_voice: None,
            voices: Vec::new(),
        },
    ]
}

pub fn stt_catalog() -> Vec<VoiceModelInfo> {
    vec![
        VoiceModelInfo {
            id: "local:ios-speech".into(),
            label: "Fala nativa do iPhone".into(),
            provider: "iOS".into(),
            kind: "stt",
            is_free: true,
            is_local: true,
            pt_br: true,
            price_label: "Grátis (offline)".into(),
            note: "SFSpeechRecognizer pt-BR com dicionário de rede e inventário.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "groq:whisper-large-v3-turbo".into(),
            label: "Groq Whisper V3 Turbo".into(),
            provider: "Groq".into(),
            kind: "stt",
            is_free: true,
            is_local: false,
            pt_br: true,
            price_label: "Grátis (até 4h/dia · ~200ms)".into(),
            note: "Precisão máxima em pt-BR e termos de rede (ONT/OLT/GPON/PPPoE). Requer GROQ_API_KEY no PC.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "openai/whisper-large-v3-turbo".into(),
            label: "Whisper Large V3 Turbo".into(),
            provider: "OpenRouter".into(),
            kind: "stt",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "~$0,000003/s (~$0,01/hora)".into(),
            note: "Ultra barato e ótimo em português e termos técnicos.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "cohere/transcribe-2-nano".into(),
            label: "Cohere Transcribe 2 Nano".into(),
            provider: "OpenRouter".into(),
            kind: "stt",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "~$0,000008/s (~$0,03/hora)".into(),
            note: "Compacto e rápido com timestamps.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "mistralai/voxtral-mini-transcribe-3-0".into(),
            label: "Mistral Voxtral Mini Transcribe 3".into(),
            provider: "OpenRouter".into(),
            kind: "stt",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "Pago por segundo (OpenRouter)".into(),
            note: "Suporta keyterms (ONT, OLT, Parks, GPON, PPPoE).".into(),
            default_voice: None,
            voices: Vec::new(),
        },
        VoiceModelInfo {
            id: "deepgram/nova-3".into(),
            label: "Deepgram Nova-3".into(),
            provider: "OpenRouter".into(),
            kind: "stt",
            is_free: false,
            is_local: false,
            pt_br: true,
            price_label: "Pago por segundo (OpenRouter)".into(),
            note: "Baixíssima latência + keyterms.".into(),
            default_voice: None,
            voices: Vec::new(),
        },
    ]
}

/// Resolves the OpenRouter API key strictly on the PC side. Never logged or sent out.
pub fn resolve_openrouter_key(hub: &MobileHub) -> Option<String> {
    let settings = Settings::load(&hub.paths, Some(&hub.default_workspace)).settings;
    // Check explicit provider config first (may carry a custom api_key_ref).
    let key_ref = settings
        .providers
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case("openrouter"))
        .and_then(|p| p.api_key_ref.clone())
        .or_else(|| {
            settings
                .accounts
                .iter()
                .find(|a| a.provider.eq_ignore_ascii_case("openrouter") && a.enabled)
                .map(|a| a.api_key_ref.clone().unwrap_or_else(|| a.id.clone()))
        });
    if let Ok(Some(k)) = zerith_core::secrets::resolve_api_key("openrouter", key_ref.as_deref()) {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(k) = std::env::var("OPENROUTER_API_KEY") {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let _ = Paths::resolve; // keep explicit dependency clear
    None
}

/// Resolves the Groq API key strictly on the PC side. Never logged or sent out.
pub fn resolve_groq_key(hub: &MobileHub) -> Option<String> {
    let settings = Settings::load(&hub.paths, Some(&hub.default_workspace)).settings;
    let key_ref = settings
        .providers
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case("groq"))
        .and_then(|p| p.api_key_ref.clone())
        .or_else(|| {
            settings
                .accounts
                .iter()
                .find(|a| a.provider.eq_ignore_ascii_case("groq") && a.enabled)
                .map(|a| a.api_key_ref.clone().unwrap_or_else(|| a.id.clone()))
        });
    if let Ok(Some(k)) = zerith_core::secrets::resolve_api_key("groq", key_ref.as_deref()) {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(k) = std::env::var("GROQ_API_KEY") {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Resolves the OpenCode Go API key strictly on the PC side. Never logged or sent out.
pub fn resolve_opencode_go_key(hub: &MobileHub) -> Option<String> {
    let settings = Settings::load(&hub.paths, Some(&hub.default_workspace)).settings;
    let key_ref = settings
        .providers
        .iter()
        .find(|p| {
            p.name.eq_ignore_ascii_case("opencode-go") || p.name.eq_ignore_ascii_case("opencode")
        })
        .and_then(|p| p.api_key_ref.clone())
        .or_else(|| {
            settings
                .accounts
                .iter()
                .find(|a| {
                    (a.provider.eq_ignore_ascii_case("opencode-go")
                        || a.provider.eq_ignore_ascii_case("opencode"))
                        && a.enabled
                })
                .map(|a| a.api_key_ref.clone().unwrap_or_else(|| a.id.clone()))
        });
    for name in ["opencode-go", "opencode"] {
        if let Ok(Some(k)) = zerith_core::secrets::resolve_api_key(name, key_ref.as_deref()) {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    if let Ok(k) = std::env::var("OPENCODE_API_KEY") {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Resolves the Gemini / Google AI Studio API key strictly on the PC side. Never logged or sent out.
pub fn resolve_gemini_key(hub: &MobileHub) -> Option<String> {
    let settings = Settings::load(&hub.paths, Some(&hub.default_workspace)).settings;
    let key_ref = settings
        .providers
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case("gemini") || p.name.eq_ignore_ascii_case("google"))
        .and_then(|p| p.api_key_ref.clone())
        .or_else(|| {
            settings
                .accounts
                .iter()
                .find(|a| {
                    (a.provider.eq_ignore_ascii_case("gemini")
                        || a.provider.eq_ignore_ascii_case("google"))
                        && a.enabled
                })
                .map(|a| a.api_key_ref.clone().unwrap_or_else(|| a.id.clone()))
        });
    for name in ["gemini", "google"] {
        if let Ok(Some(k)) = zerith_core::secrets::resolve_api_key(name, key_ref.as_deref()) {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    for var in ["GEMINI_API_KEY", "GOOGLE_API_KEY"] {
        if let Ok(k) = std::env::var(var) {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Formats a Unix timestamp (seconds since epoch) as RFC3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
fn rfc3339_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    let hour = tod / 3_600;
    let minute = (tod % 3_600) / 60;
    let second = tod % 60;

    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn validate_gemini_live_voice(voice_opt: Option<&str>) -> Result<&'static str, ApiError> {
    let Some(raw) = voice_opt.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(DEFAULT_GEMINI_LIVE_VOICE);
    };
    ALLOWED_GEMINI_LIVE_VOICES
        .iter()
        .copied()
        .find(|allowed| allowed.eq_ignore_ascii_case(raw))
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "Voz Gemini Live inválida: '{raw}'. Use uma de: {}.",
                ALLOWED_GEMINI_LIVE_VOICES.join(", ")
            ))
        })
}

/// Requests a short-lived ephemeral Gemini Live token on the PC so the master
/// `GEMINI_API_KEY` never leaves the host.
pub fn create_live_token(hub: &MobileHub, voice_opt: Option<&str>) -> Result<Value, ApiError> {
    let voice_name = validate_gemini_live_voice(voice_opt)?;
    let api_key = resolve_gemini_key(hub).ok_or_else(|| {
        ApiError::new(
            503,
            "gemini_not_configured",
            "Chave da Gemini / Google AI Studio não configurada no PC (defina GEMINI_API_KEY ou adicione o provedor gemini).",
        )
    })?;

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let expire_time = rfc3339_utc(now_secs.saturating_add(30 * 60));
    let new_session_expire_time = rfc3339_utc(now_secs.saturating_add(2 * 60));

    let body = json!({
        "uses": 1,
        "expireTime": expire_time,
        "newSessionExpireTime": new_session_expire_time,
    });

    let agent = ureq::AgentBuilder::new().timeout(HTTP_TIMEOUT).build();
    let resp = agent
        .post(GEMINI_AUTH_TOKENS_URL)
        .set("x-goog-api-key", &api_key)
        .set("Content-Type", "application/json")
        .send_json(body);

    match resp {
        Ok(r) => {
            let v: Value = r.into_json().map_err(|e| {
                ApiError::new(
                    502,
                    "gemini_token_parse_failed",
                    format!("Resposta inválida ao gerar token Gemini Live: {e}"),
                )
            })?;
            let token = v["name"].as_str().map(str::trim).unwrap_or("");
            if token.is_empty() {
                return Err(ApiError::new(
                    502,
                    "gemini_token_empty",
                    "Gemini não retornou o token efêmero esperado.",
                ));
            }
            let ws_url = format!("{GEMINI_LIVE_WS_BASE}?access_token={token}");
            Ok(json!({
                "ok": true,
                "token": token,
                "wsUrl": ws_url,
                "model": GEMINI_LIVE_MODEL,
                "voiceName": voice_name,
            }))
        }
        Err(ureq::Error::Status(status, r)) => {
            let msg = r.into_string().unwrap_or_default();
            let short: String = msg.chars().take(240).collect();
            Err(ApiError::new(
                502,
                "gemini_token_upstream_error",
                format!("Gemini auth_tokens HTTP {status}: {short}"),
            ))
        }
        Err(ureq::Error::Transport(_)) => Err(ApiError::new(
            502,
            "gemini_token_network_error",
            "Falha de conexão com a API Gemini ao gerar token efêmero.",
        )),
    }
}

struct ConciergeProvider {
    name: &'static str,
    url: &'static str,
    model: &'static str,
    api_key: String,
}

fn resolve_fast_concierge_provider(hub: &MobileHub) -> Option<ConciergeProvider> {
    if let Some(key) = resolve_groq_key(hub) {
        return Some(ConciergeProvider {
            name: "groq",
            url: GROQ_CHAT_URL,
            model: "llama-3.1-8b-instant",
            api_key: key,
        });
    }
    if let Some(key) = resolve_opencode_go_key(hub) {
        return Some(ConciergeProvider {
            name: "opencode-go",
            url: OPENCODE_GO_CHAT_URL,
            model: "deepseek-v4.1-flash",
            api_key: key,
        });
    }
    if let Some(key) = resolve_openrouter_key(hub) {
        return Some(ConciergeProvider {
            name: "openrouter",
            url: OPENROUTER_CHAT_URL,
            model: "google/gemini-2.5-flash-lite",
            api_key: key,
        });
    }
    None
}

fn parse_concierge_route_json(raw: &str, fallback_ack: &str) -> (&'static str, String) {
    let trimmed = raw.trim();
    // Aceita JSON puro ou cercado por ```json ... ```
    let stripped = if let Some(rest) = trimmed.strip_prefix("```") {
        let body = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        body.trim().trim_end_matches("```").trim()
    } else {
        trimmed
    };
    let slice = match (stripped.find('{'), stripped.rfind('}')) {
        (Some(start), Some(end)) if end > start => &stripped[start..=end],
        _ => stripped,
    };
    if let Ok(v) = serde_json::from_str::<Value>(slice) {
        let action = if v["action"].as_str() == Some("chat") {
            "chat"
        } else {
            "delegate"
        };
        let reply = v["reply"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_ack)
            .to_string();
        return (action, reply);
    }
    let clean = trimmed.chars().take(220).collect::<String>();
    if clean.is_empty() {
        ("delegate", fallback_ack.to_string())
    } else {
        ("delegate", clean)
    }
}

/// Fast voice intermediary (no tools, tiny context):
/// - `mode == "route"`: answers casual conversation immediately OR sends a short
///   natural acknowledgment while the full Zerith agent executes in parallel.
/// - `mode == "summarize"`: rewrites a technical agent reply into 1-3 natural
///   spoken Brazilian Portuguese sentences (no markdown, tables or raw commands).
pub fn voice_concierge(
    hub: &MobileHub,
    mode: &str,
    text: &str,
    agent_reply: Option<&str>,
    history: &[Value],
) -> Result<Value, ApiError> {
    let clean = text.trim();
    if clean.is_empty() {
        return Err(ApiError::bad_request("text não pode ser vazio."));
    }
    let provider = resolve_fast_concierge_provider(hub).ok_or_else(|| {
        ApiError::new(
            503,
            "concierge_not_configured",
            "Nenhum provedor rápido configurado (Groq, OpenCode Go ou OpenRouter).",
        )
    })?;

    let is_summarize = mode.eq_ignore_ascii_case("summarize");
    let mut messages: Vec<Value> = Vec::new();
    if is_summarize {
        let reply_raw = agent_reply.unwrap_or("").trim();
        if reply_raw.is_empty() {
            return Err(ApiError::bad_request("agentReply não pode ser vazio."));
        }
        let clipped_reply: String = reply_raw.chars().take(4000).collect();
        messages.push(json!({
            "role": "system",
            "content": "Você é a voz do Zerith conversando por telefone em português brasileiro. Transforme a resposta técnica abaixo em 1 a 3 frases curtas, naturais e diretas para serem lidas em voz alta. NÃO use markdown, listas, tabelas, asteriscos, emojis nem leia comandos/IPs inteiros se não for essencial. Preserve números importantes, nomes de clientes e o resultado final."
        }));
        messages.push(json!({
            "role": "user",
            "content": format!("Pergunta do usuário: {clean}\n\nResposta técnica do Zerith:\n{clipped_reply}")
        }));
    } else {
        messages.push(json!({
            "role": "system",
            "content": "Você é o intermediário de voz ultra-rápido do Zerith (assistente técnico de provedor de internet). Responda SEMPRE apenas em JSON válido com exatamente duas chaves: {\"action\":\"chat\"|\"delegate\",\"reply\":\"...\"}.\n\nRegras:\n- Use \"chat\" APENAS para saudações, conversa casual, agradecimentos, confirmações simples ou dúvidas gerais rápidas que NÃO precisem acessar OLT, ONT, SSH, clientes, inventário, memória, arquivos, código ou status do PC.\n- Use \"delegate\" para QUALQUER pedido que exija consultar, verificar, gravar, configurar, buscar na memória/inventário ou executar algo no Zerith.\n- Em \"reply\", escreva em português brasileiro falado, natural, cordial e MUITO curto (1 frase curta em \"delegate\" confirmando que já está indo fazer, ou 1-2 frases em \"chat\"). Sem markdown e sem emojis."
        }));
        for entry in history.iter().rev().take(6).rev() {
            let role = match entry["role"].as_str() {
                Some("assistant") => "assistant",
                _ => "user",
            };
            if let Some(t) = entry["text"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let clipped: String = t.chars().take(300).collect();
                messages.push(json!({ "role": role, "content": clipped }));
            }
        }
        messages.push(json!({ "role": "user", "content": clean }));
    }

    let body = json!({
        "model": provider.model,
        "messages": messages,
        "temperature": if is_summarize { 0.35 } else { 0.3 },
        "max_tokens": if is_summarize { 220 } else { 140 },
    });

    let agent = ureq::AgentBuilder::new().timeout(CONCIERGE_TIMEOUT).build();
    let mut req = agent
        .post(provider.url)
        .set("Authorization", &format!("Bearer {}", provider.api_key))
        .set("Content-Type", "application/json");
    if provider.name == "opencode-go" {
        req = req
            .set("x-opencode-session", "zerith-voice-concierge")
            .set("user-agent", concat!("zerith/", env!("CARGO_PKG_VERSION")));
    } else if provider.name == "openrouter" {
        req = req
            .set("HTTP-Referer", "https://github.com/Mistertelecom/zerith")
            .set("X-Title", "Zerith Voice Concierge");
    }

    let resp = req.send_json(body);
    match resp {
        Ok(r) => {
            let v: Value = r.into_json().map_err(|e| {
                ApiError::new(
                    502,
                    "concierge_parse_failed",
                    format!("Resposta inválida do concierge: {e}"),
                )
            })?;
            let content = v["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .trim();
            if is_summarize {
                let spoken = content.replace(['*', '`', '#'], "").trim().to_string();
                Ok(json!({
                    "ok": true,
                    "mode": "summarize",
                    "reply": spoken,
                    "provider": provider.name,
                    "model": provider.model,
                }))
            } else {
                let (action, reply) =
                    parse_concierge_route_json(content, "Beleza, já estou verificando isso agora.");
                Ok(json!({
                    "ok": true,
                    "mode": "route",
                    "action": action,
                    "reply": reply,
                    "provider": provider.name,
                    "model": provider.model,
                }))
            }
        }
        Err(ureq::Error::Status(status, r)) => {
            let msg = r.into_string().unwrap_or_default();
            let short: String = msg.chars().take(200).collect();
            Err(ApiError::new(
                502,
                "concierge_upstream_error",
                format!("Concierge ({}) HTTP {status}: {short}", provider.name),
            ))
        }
        Err(ureq::Error::Transport(t)) => Err(ApiError::new(
            502,
            "concierge_network_error",
            format!("Falha de conexão com concierge ({}): {t}", provider.name),
        )),
    }
}

pub fn models_view(hub: &MobileHub) -> Value {
    let configured = resolve_openrouter_key(hub).is_some();
    let edge_tts_available = edge_tts_command().is_some();
    let groq_stt_available = resolve_groq_key(hub).is_some();
    let gemini_live_available = resolve_gemini_key(hub).is_some();
    let concierge_provider = resolve_fast_concierge_provider(hub).map(|p| p.name);
    let default_tts = if edge_tts_available {
        DEFAULT_EDGE_TTS_MODEL
    } else {
        DEFAULT_TTS_MODEL
    };
    json!({
        "configured": configured,
        "edgeTtsAvailable": edge_tts_available,
        "groqSttAvailable": groq_stt_available,
        "geminiLiveAvailable": gemini_live_available,
        "conciergeProvider": concierge_provider,
        "defaults": {
            "tts": default_tts,
            "stt": DEFAULT_STT_MODEL,
        },
        "ttsModels": tts_catalog(),
        "sttModels": stt_catalog(),
        "sttNote": "Use 'Fala nativa do iPhone' (grátis) ou 'Groq Whisper V3 Turbo' (grátis até 4h/dia com GROQ_API_KEY no PC) para máxima precisão em termos de rede (ONT/OLT/GPON/PPPoE).",
    })
}

fn validate_edge_voice_name(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(ApiError::bad_request("Voz Edge TTS inválida."));
    }
    let valid_chars = trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-');
    let valid_start = trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic());
    if !valid_chars || !valid_start {
        return Err(ApiError::bad_request(
            "Voz Edge TTS contém caracteres inválidos.",
        ));
    }
    Ok(trimmed.to_string())
}

fn format_edge_rate(speed: f64) -> String {
    let pct = ((speed.clamp(0.5, 2.0) - 1.0) * 100.0).round() as i32;
    if pct >= 0 {
        format!("+{pct}%")
    } else {
        format!("{pct}%")
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn command_works(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Detects an installed `edge-tts` CLI or Python module without invoking a shell.
pub fn edge_tts_command() -> Option<(&'static str, &'static [&'static str])> {
    if command_works("edge-tts", &["--version"]) {
        return Some(("edge-tts", &[]));
    }
    if command_works("python", &["-c", "import edge_tts"]) {
        return Some(("python", &["-m", "edge_tts"]));
    }
    if command_works("py", &["-c", "import edge_tts"]) {
        return Some(("py", &["-m", "edge_tts"]));
    }
    if command_works("python3", &["-c", "import edge_tts"]) {
        return Some(("python3", &["-m", "edge_tts"]));
    }
    None
}

fn synthesize_edge_tts(
    text: &str,
    model: &str,
    voice_opt: Option<&str>,
    speed: f64,
) -> Result<Value, ApiError> {
    let raw_voice = voice_opt
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| model.strip_prefix("edge:"))
        .unwrap_or("pt-BR-FranciscaNeural");
    let voice = validate_edge_voice_name(raw_voice)?;
    let (program, base_args) = edge_tts_command().ok_or_else(|| {
        ApiError::new(
            503,
            "edge_tts_not_installed",
            "Instale 'pip install edge-tts' no PC para usar as vozes neurais gratuitas sem limite.",
        )
    })?;

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let out_path = std::env::temp_dir().join(format!(
        "zerith-edge-tts-{}-{nanos}.mp3",
        std::process::id()
    ));
    let _guard = TempFileGuard(out_path.clone());
    let rate = format_edge_rate(speed);

    let mut cmd = Command::new(program);
    cmd.args(base_args)
        .arg("--voice")
        .arg(&voice)
        .arg(format!("--rate={rate}"))
        .arg("--text")
        .arg(text)
        .arg("--write-media")
        .arg(&out_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let output = cmd.output().map_err(|e| {
        ApiError::new(
            502,
            "edge_tts_spawn_failed",
            format!("Falha ao executar edge-tts no PC: {e}"),
        )
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let short: String = stderr.trim().chars().take(240).collect();
        return Err(ApiError::new(
            502,
            "edge_tts_failed",
            if short.is_empty() {
                "edge-tts falhou ao sintetizar o áudio.".into()
            } else {
                format!("edge-tts falhou: {short}")
            },
        ));
    }

    let meta = std::fs::metadata(&out_path).map_err(|e| {
        ApiError::new(
            502,
            "edge_tts_read_failed",
            format!("Falha ao ler áudio: {e}"),
        )
    })?;
    if meta.len() as usize > MAX_AUDIO_BYTES {
        return Err(ApiError::new(
            502,
            "tts_too_large",
            "Áudio retornado excedeu o limite de 4 MB.",
        ));
    }
    let bytes = std::fs::read(&out_path).map_err(|e| {
        ApiError::new(
            502,
            "edge_tts_read_failed",
            format!("Falha ao ler áudio: {e}"),
        )
    })?;
    if bytes.is_empty() {
        return Err(ApiError::new(
            502,
            "tts_empty",
            "edge-tts retornou áudio vazio.",
        ));
    }

    Ok(json!({
        "ok": true,
        "mime": "audio/mpeg",
        "audioBase64": base64_encode(&bytes),
        "model": model,
        "voice": voice,
    }))
}

fn validate_model_id(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return Err(ApiError::bad_request("ID de modelo inválido."));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\r' || c == '\n')
    {
        return Err(ApiError::bad_request(
            "ID de modelo contém caracteres inválidos.",
        ));
    }
    Ok(trimmed.to_string())
}

pub fn synthesize_tts(
    hub: &MobileHub,
    text: &str,
    model_opt: Option<&str>,
    voice_opt: Option<&str>,
    speed_opt: Option<f64>,
) -> Result<Value, ApiError> {
    let clean = text.trim();
    if clean.is_empty() {
        return Err(ApiError::bad_request("text não pode ser vazio."));
    }
    let clipped: String = clean.chars().take(MAX_TTS_CHARS).collect();
    let model = validate_model_id(model_opt.unwrap_or(DEFAULT_TTS_MODEL))?;
    let speed = speed_opt.unwrap_or(1.0).clamp(0.5, 2.0);
    if model == "local:ios-speech" {
        return Err(ApiError::bad_request(
            "Modelo local:ios-speech deve ser tocado diretamente no iPhone.",
        ));
    }
    if model.starts_with("edge:") {
        return synthesize_edge_tts(&clipped, &model, voice_opt, speed);
    }
    let api_key = resolve_openrouter_key(hub).ok_or_else(|| {
        ApiError::new(
            503,
            "openrouter_not_configured",
            "Chave da OpenRouter não configurada nos Provedores do Zerith no PC.",
        )
    })?;

    let voice = voice_opt
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .or_else(|| {
            tts_catalog()
                .into_iter()
                .find(|m| m.id == model)
                .and_then(|m| m.default_voice)
        });

    let mut body = json!({
        "model": model,
        "input": clipped,
        "response_format": "mp3",
        "speed": speed,
    });
    if let Some(v) = &voice {
        body["voice"] = json!(v);
    }

    let agent = ureq::AgentBuilder::new().timeout(HTTP_TIMEOUT).build();
    let resp = agent
        .post(OPENROUTER_TTS_URL)
        .set("Authorization", &format!("Bearer {api_key}"))
        .set("Content-Type", "application/json")
        .set("HTTP-Referer", "https://github.com/Mistertelecom/zerith")
        .set("X-Title", "Zerith Voice")
        .send_json(body);

    match resp {
        Ok(r) => {
            let mut bytes = Vec::new();
            r.into_reader()
                .take((MAX_AUDIO_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .map_err(|e| {
                    ApiError::new(
                        502,
                        "tts_read_failed",
                        format!("Falha ao ler áudio da OpenRouter: {e}"),
                    )
                })?;
            if bytes.len() > MAX_AUDIO_BYTES {
                return Err(ApiError::new(
                    502,
                    "tts_too_large",
                    "Áudio retornado excedeu o limite de 4 MB.",
                ));
            }
            if bytes.is_empty() {
                return Err(ApiError::new(
                    502,
                    "tts_empty",
                    "OpenRouter retornou áudio vazio.",
                ));
            }
            Ok(json!({
                "ok": true,
                "mime": "audio/mpeg",
                "audioBase64": base64_encode(&bytes),
                "model": model,
                "voice": voice,
            }))
        }
        Err(ureq::Error::Status(status, r)) => {
            let msg = r.into_string().unwrap_or_default();
            let short: String = msg.chars().take(240).collect();
            Err(ApiError::new(
                502,
                "tts_upstream_error",
                format!("OpenRouter TTS HTTP {status}: {short}"),
            ))
        }
        Err(ureq::Error::Transport(t)) => Err(ApiError::new(
            502,
            "tts_network_error",
            format!("Falha de conexão com OpenRouter TTS: {t}"),
        )),
    }
}

pub fn transcribe_stt(
    hub: &MobileHub,
    audio_b64: &str,
    format_opt: Option<&str>,
    model_opt: Option<&str>,
    language_opt: Option<&str>,
) -> Result<Value, ApiError> {
    let audio = base64_decode(audio_b64)
        .map_err(|e| ApiError::bad_request(format!("audioBase64 inválido: {e}")))?;
    if audio.is_empty() {
        return Err(ApiError::bad_request("Áudio vazio."));
    }
    if audio.len() > MAX_AUDIO_BYTES {
        return Err(ApiError::bad_request("Áudio excede o limite de 4 MB."));
    }
    let model = validate_model_id(model_opt.unwrap_or("openai/whisper-large-v3-turbo"))?;
    let ext = match format_opt
        .unwrap_or("m4a")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "mp3" => "mp3",
        "wav" => "wav",
        "ogg" => "ogg",
        "flac" => "flac",
        "webm" => "webm",
        _ => "m4a",
    };
    let lang = language_opt
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 16)
        .unwrap_or("pt");
    let is_groq = model.starts_with("groq:");
    let upstream_model = model.strip_prefix("groq:").unwrap_or(&model);
    let (stt_url, provider_label, api_key) = if is_groq {
        let key = resolve_groq_key(hub).ok_or_else(|| {
            ApiError::new(
                503,
                "groq_not_configured",
                "Chave da Groq não configurada no PC (defina GROQ_API_KEY ou adicione o provedor Groq).",
            )
        })?;
        (GROQ_STT_URL, "Groq STT", key)
    } else {
        let key = resolve_openrouter_key(hub).ok_or_else(|| {
            ApiError::new(
                503,
                "openrouter_not_configured",
                "Chave da OpenRouter não configurada nos Provedores do Zerith no PC.",
            )
        })?;
        (OPENROUTER_STT_URL, "OpenRouter STT", key)
    };

    let boundary = format!("----ZerithBoundary{}", crate::util::random_hex(12));
    let mut mp = Vec::with_capacity(audio.len() + 768);
    push_field(&mut mp, &boundary, "model", upstream_model);
    push_field(&mut mp, &boundary, "language", lang);
    push_field(&mut mp, &boundary, "prompt", NETWORK_STT_PROMPT);
    let mime = match ext {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "webm" => "audio/webm",
        _ => "audio/mp4",
    };
    mp.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"voice.{ext}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    mp.extend_from_slice(&audio);
    mp.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let agent = ureq::AgentBuilder::new().timeout(HTTP_TIMEOUT).build();
    let mut req = agent
        .post(stt_url)
        .set("Authorization", &format!("Bearer {api_key}"))
        .set(
            "Content-Type",
            &format!("multipart/form-data; boundary={boundary}"),
        );
    if !is_groq {
        req = req
            .set("HTTP-Referer", "https://github.com/Mistertelecom/zerith")
            .set("X-Title", "Zerith Voice");
    }
    let resp = req.send_bytes(&mp);

    match resp {
        Ok(r) => {
            let v: Value = r.into_json().map_err(|e| {
                ApiError::new(
                    502,
                    "stt_parse_failed",
                    format!("Resposta inválida do STT: {e}"),
                )
            })?;
            let text = v["text"].as_str().unwrap_or("").trim().to_string();
            Ok(json!({
                "ok": true,
                "text": text,
                "model": model,
            }))
        }
        Err(ureq::Error::Status(status, r)) => {
            let msg = r.into_string().unwrap_or_default();
            let short: String = msg.chars().take(240).collect();
            Err(ApiError::new(
                502,
                "stt_upstream_error",
                format!("{provider_label} HTTP {status}: {short}"),
            ))
        }
        Err(ureq::Error::Transport(t)) => Err(ApiError::new(
            502,
            "stt_network_error",
            format!("Falha de conexão com {provider_label}: {t}"),
        )),
    }
}

fn push_field(out: &mut Vec<u8>, boundary: &str, name: &str, val: &str) {
    out.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n")
            .as_bytes(),
    );
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, &'static str> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if !clean.len().is_multiple_of(4) {
        return Err("tamanho não múltiplo de 4");
    }
    let val = |b: u8| -> Result<u8, &'static str> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("caractere inválido"),
        }
    };
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for c in clean.chunks(4) {
        let a = val(c[0])?;
        let b = val(c[1])?;
        out.push((a << 2) | (b >> 4));
        if c[2] != b'=' {
            let d = val(c[2])?;
            out.push((b << 4) | (d >> 2));
            if c[3] != b'=' {
                let e = val(c[3])?;
                out.push((d << 6) | e);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip_and_catalog_free_flags() {
        for sample in [&b""[..], b"a", b"ab", b"abc", b"zerith-voice-test-12345"] {
            let enc = base64_encode(sample);
            let dec = base64_decode(&enc).unwrap();
            assert_eq!(dec.as_slice(), sample);
        }
        assert!(base64_decode("!!!").is_err());

        let tts = tts_catalog();
        assert!(tts
            .iter()
            .any(|m| m.id == "edge:pt-BR-FranciscaNeural" && m.is_free && m.is_local));
        assert!(tts
            .iter()
            .any(|m| m.id == "edge:pt-BR-AntonioNeural" && m.is_free && m.is_local));
        assert!(tts
            .iter()
            .any(|m| m.id == "fish-audio/s3-pro:free" && m.is_free));
        assert!(tts
            .iter()
            .any(|m| m.id == "heygen/heygen-voice-1-turbo:free" && m.is_free));
        assert!(tts
            .iter()
            .any(|m| m.id == "qwen/qwen-audio-3.1-tts-flash" && !m.is_free));

        let stt = stt_catalog();
        assert!(stt
            .iter()
            .any(|m| m.id == "local:ios-speech" && m.is_free && m.is_local));
        assert!(stt
            .iter()
            .any(|m| m.id == "groq:whisper-large-v3-turbo" && m.is_free && !m.is_local));
        assert!(stt
            .iter()
            .any(|m| m.id == "openai/whisper-large-v3-turbo" && !m.is_free));
        for term in ["ONT", "OLT", "GPON", "PPPoE", "VLAN", "Parks", "MikroTik"] {
            assert!(NETWORK_STT_PROMPT.contains(term), "missing {term}");
        }
    }

    #[test]
    fn edge_tts_validation_and_rate_formatting() {
        assert_eq!(
            validate_edge_voice_name("pt-BR-FranciscaNeural").unwrap(),
            "pt-BR-FranciscaNeural"
        );
        assert!(validate_edge_voice_name("").is_err());
        assert!(validate_edge_voice_name("--bad").is_err());
        assert!(validate_edge_voice_name("pt-BR; rm -rf /").is_err());
        assert!(validate_edge_voice_name("pt_BR_bad").is_err());
        assert_eq!(format_edge_rate(1.0), "+0%");
        assert_eq!(format_edge_rate(1.15), "+15%");
        assert_eq!(format_edge_rate(0.85), "-15%");
        assert_eq!(format_edge_rate(5.0), "+100%");
        assert_eq!(format_edge_rate(0.1), "-50%");
    }

    #[test]
    fn concierge_route_json_parsing_handles_plain_fenced_and_fallback() {
        let (a1, r1) = parse_concierge_route_json(
            r#"{"action":"chat","reply":"Tudo ótimo! Em que posso ajudar?"}"#,
            "ok",
        );
        assert_eq!(a1, "chat");
        assert_eq!(r1, "Tudo ótimo! Em que posso ajudar?");

        let (a2, r2) = parse_concierge_route_json(
            "```json\n{\"action\":\"delegate\",\"reply\":\"Já estou checando as ONTs.\"}\n```",
            "ok",
        );
        assert_eq!(a2, "delegate");
        assert_eq!(r2, "Já estou checando as ONTs.");

        let (a3, r3) = parse_concierge_route_json("Verificando agora mesmo", "fallback");
        assert_eq!(a3, "delegate");
        assert_eq!(r3, "Verificando agora mesmo");
    }

    #[test]
    fn gemini_live_rfc3339_and_voice_allowlist() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_709_164_800), "2024-02-29T00:00:00Z"); // leap day
        assert_eq!(rfc3339_utc(1_735_689_599), "2024-12-31T23:59:59Z");
        assert_eq!(rfc3339_utc(1_767_225_600), "2026-01-01T00:00:00Z");

        assert_eq!(validate_gemini_live_voice(None).unwrap(), "Aoede");
        assert_eq!(validate_gemini_live_voice(Some("  ")).unwrap(), "Aoede");
        assert_eq!(validate_gemini_live_voice(Some("puck")).unwrap(), "Puck");
        for voice in ALLOWED_GEMINI_LIVE_VOICES {
            assert_eq!(validate_gemini_live_voice(Some(voice)).unwrap(), *voice);
        }
        assert!(validate_gemini_live_voice(Some("InvalidVoice")).is_err());
    }
}
