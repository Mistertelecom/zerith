//! Layered settings.
//!
//! Precedence, low to high: built-in defaults < user `<root>/settings.toml` <
//! project `<project>/.zerith/settings.toml` < project-local
//! `<project>/.zerith/settings.local.toml` < environment variables.
//!
//! Layers are merged as TOML trees before they are typed: tables merge key by
//! key, arrays concatenate (permission rules and hooks add up across layers),
//! scalars are replaced. A layer that fails to parse or type-check is skipped
//! whole and reported with file and line, so a typo in one file never stops
//! the app — it starts with the layers below.
//!
//! API keys never live here. A provider names its key (`api_key_ref`) and the
//! key itself is read from the OS keyring (see `secrets`).

use crate::Paths;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Name of the provider to use; matches `providers[].name` or a built-in
    /// kind (`openai`, `anthropic`, `deepseek`, `gemini`, `openrouter`, `ollama`,
    /// `lmstudio`). Env: `ZERITH_PROVIDER`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Endpoint override for the active provider. Env: `ZERITH_BASE_URL`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Default model. Env: `ZERITH_MODEL`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Owner of the memory scope. Env: `ZERITH_USER`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub providers: Vec<ProviderEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<AccountEntry>,
    #[serde(default)]
    pub routing: RoutingSettings,
    #[serde(default)]
    pub token_saver: TokenSaverSettings,
    pub permissions: Permissions,
    pub hooks: Hooks,
    pub ui: Ui,
    pub profile: Profile,
    pub memory: MemorySettings,
    #[serde(skip_serializing_if = "MediaSettings::is_empty")]
    pub media: MediaSettings,
    #[serde(default, skip_serializing_if = "LearningSettings::is_default")]
    pub learning: LearningSettings,
    #[serde(default, skip_serializing_if = "ContextSettings::is_default")]
    pub context: ContextSettings,
    #[serde(default, skip_serializing_if = "GatewaySettings::is_empty")]
    pub gateway: GatewaySettings,
    #[serde(default, skip_serializing_if = "RemoteSettings::is_empty")]
    pub remote: RemoteSettings,
    #[serde(default, skip_serializing_if = "BrowserSettings::is_default")]
    pub browser: BrowserSettings,
    #[serde(default, skip_serializing_if = "SecretsSettings::is_default")]
    pub secrets: SecretsSettings,
    #[serde(default, skip_serializing_if = "WebSearchSettings::is_default")]
    pub web_search: WebSearchSettings,
    #[serde(default, skip_serializing_if = "CodingSettings::is_default")]
    pub coding: CodingSettings,
    #[serde(default, skip_serializing_if = "NetworkSettings::is_default")]
    pub network: NetworkSettings,
}

/// `[network]`: network inventory & device backup preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkSettings {
    /// Empty or unset means `<data root>/backups`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backups_dir: Option<String>,
}

impl NetworkSettings {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// Where device configuration backups go: `backups_dir`, or `<root>/backups`.
    pub fn resolve_backups_dir(&self, root: &Path) -> PathBuf {
        self.backups_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("backups"))
    }
}

/// `[coding]`: opções de fluxo de programação (ex.: auto-formatação pós-edição).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodingSettings {
    /// Quando `true`, executa o formatador do projeto (`rustfmt`, `biome`,
    /// `prettier`, `ruff format`, `gofmt`) após `edit_file`/`write_file`.
    pub auto_format: bool,
}

impl CodingSettings {
    pub fn is_default(&self) -> bool {
        !self.auto_format
    }
}

/// `[web_search]`: o provedor de `web_search`. Vazio: DuckDuckGo (sem conta).
/// Só a camada do usuário: um repositório não troca para onde vão as buscas.
///
/// ```toml
/// [web_search]
/// provider = "brave"          # brave | tavily | searxng | duckduckgo
/// # key_ref = "brave_search"  # entrada do cofre (padrão: nome do provedor)
/// # url = "http://127.0.0.1:8080"  # searxng; ou outro endereço da API
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSearchSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Endereço: obrigatório para searxng; troca a API dos outros.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Entrada do cofre com a chave (`zerith secret set <nome>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_ref: Option<String>,
}

impl WebSearchSettings {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// `[secrets]`: where secrets live (see `secrets::choose_with`). User layer
/// only: a repo must not move someone's keys to a file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretsSettings {
    /// `os` (default) or `file` (servers; `<root>/secrets/`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
}

impl SecretsSettings {
    pub fn is_default(&self) -> bool {
        self.backend.is_none()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserEngine {
    /// Obscura (headless, no Chrome) when its binary is installed; else
    /// Kitesurf for public pages when configured, and local Chromium for
    /// LAN/CGNAT/localhost URLs or as automatic fallback.
    #[default]
    Auto,
    /// Forces Cloudflare Kitesurf CDP engine.
    Kitesurf,
    /// Forces Obscura, the bundled headless engine (no Chrome process).
    Obscura,
    /// Forces local Chromium (Edge/Chrome) with persistent `<root>/browser-profile`.
    Chromium,
}

impl BrowserEngine {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "kitesurf" => Some(Self::Kitesurf),
            "obscura" => Some(Self::Obscura),
            "chromium" | "chrome" | "edge" => Some(Self::Chromium),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Kitesurf => "kitesurf",
            Self::Obscura => "obscura",
            Self::Chromium => "chromium",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserSettings {
    pub engine: BrowserEngine,
    /// Kitesurf CDP endpoint (`ws://127.0.0.1:8787/cdp` or `http://127.0.0.1:8787`).
    /// Env override: `ZERITH_KITESURF_URL` or `ZERITH_BROWSER_CDP_URL`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kitesurf_url: Option<String>,
    pub headless: bool,
}

impl BrowserSettings {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewaySettings {
    #[serde(default, skip_serializing_if = "TelegramSettings::is_empty")]
    pub telegram: TelegramSettings,
}

impl GatewaySettings {
    pub fn is_empty(&self) -> bool {
        self.telegram.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TelegramSettings {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_chats: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

impl TelegramSettings {
    pub fn is_empty(&self) -> bool {
        !self.enabled
            && self.allowed_chats.is_empty()
            && self.default_workspace.is_none()
            && self.default_model.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteSettings {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub targets: BTreeMap<String, String>,
}

impl RemoteSettings {
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }
}

/// Long conversations. `billion_context` routes the chat through a local
/// billion-context proxy (folds old history on the wire, 1M windows and
/// month-long chats); off, or with `bili` missing, Zerith's own summary runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextSettings {
    pub billion_context: bool,
    /// A turn that edited code and ran nothing to check it is sent back
    /// once to run the tests (or say why it cannot). `[context]
    /// verify_on_stop = false` turns it off.
    #[serde(default = "default_true")]
    pub verify_on_stop: bool,
    /// Depois de gravar `.py`, `.sh`, `.js`, `.ps1`, roda um verificador
    /// rápido de linha de comando (`.rs`, `.ts`, `.go`, C/C++ e verificador
    /// ausente: sintaxe pela gramática tree-sitter) e anexa ao resultado só
    /// os erros que a edição criou. `[context] post_write_check = false` desliga.
    #[serde(default = "default_true")]
    pub post_write_check: bool,
    /// A short text sent again at the start of every turn, after any
    /// compaction ("nunca salvar config em roteador de produção"). Joined
    /// with the workspace's `.zerith/PINNED.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_instructions: Option<String>,
    /// Teto "confortável" de histórico (tokens estimados) de uma conversa
    /// importada do Hermes, Claude Code ou Codex: passou dele, o resumo roda
    /// antes do turno, mesmo longe dos 75% da janela. Na primeira vez que a
    /// conversa continua no Zerith, o histórico importado já é resumido.
    /// Troca: menos tokens e passos mais rápidos por um resumo (uma chamada
    /// ao modelo) e detalhe antigo só no resumo. `0` desliga as duas coisas.
    #[serde(default = "default_imported_compact_tokens")]
    pub imported_compact_tokens: usize,
    /// Comfort cap for ANY conversation (tokens of history re-sent each
    /// step): past it, old tool output is pruned and, if still over, the
    /// oldest part is summarized, so a long chat stays fast without starting
    /// a new one. Below the model window's own line. `0` turns it off (only
    /// the window line then). 200k, not 120k: at 120k a long turn (~190
    /// steps) was summarized 3 or 4 times, each time losing detail it still
    /// worked from; the tool schemas (~40k) ride on top of it.
    #[serde(default = "default_comfort_tokens")]
    pub comfort_tokens: usize,
}

fn default_imported_compact_tokens() -> usize {
    40_000
}

fn default_comfort_tokens() -> usize {
    200_000
}

impl Default for ContextSettings {
    fn default() -> Self {
        Self {
            billion_context: true,
            verify_on_stop: true,
            post_write_check: true,
            pinned_instructions: None,
            imported_compact_tokens: default_imported_compact_tokens(),
            comfort_tokens: default_comfort_tokens(),
        }
    }
}

impl ContextSettings {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Learning after a turn (`zerith_runtime::learn`): a background review that
/// may save memory or write/patch an AI skill, only when the turn had a signal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LearningSettings {
    pub enabled: bool,
    /// `conta:modelo` for the review; empty = the turn's routed model.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
}

impl Default for LearningSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            model: String::new(),
        }
    }
}

impl LearningSettings {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

fn default_true() -> bool {
    true
}

fn default_window_hours() -> u32 {
    5
}

/// Credential path for an account or provider. `ApiKey` is the historical one;
/// `Oauth` means the cofre holds an `OAuthCredential` instead of a key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    #[default]
    ApiKey,
    Oauth,
}

impl AuthMode {
    /// `skip_serializing_if` so a plain settings file keeps its old shape.
    fn is_api_key(&self) -> bool {
        matches!(self, AuthMode::ApiKey)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountEntry {
    pub id: String,
    pub provider: String,
    /// `api_key` (default) or `oauth`. An OAuth account keeps its credential in
    /// the cofre under `<id>.oauth`, never in this file.
    #[serde(default, skip_serializing_if = "AuthMode::is_api_key")]
    pub auth: AuthMode,
    /// `claude-code` | `codex` | `antigravity`. Only meaningful with `auth = "oauth"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<WireProtocol>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Optional whitelist of model IDs shown in the chat & delegation pickers
    /// for this account. Empty = keep catalogue / provider defaults.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_models: Vec<String>,
    /// Name of the keyring entry holding the key. Never the key itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<String>,
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_requests: Option<u64>,
    #[serde(default = "default_window_hours")]
    pub window_hours: u32,
}

impl Default for AccountEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            provider: String::new(),
            auth: AuthMode::ApiKey,
            oauth_tool: None,
            label: None,
            protocol: None,
            base_url: None,
            default_model: None,
            enabled_models: Vec::new(),
            api_key_ref: None,
            priority: 0,
            enabled: true,
            quota_tokens: None,
            quota_requests: None,
            window_hours: 5,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComboEntry {
    pub name: String,
    #[serde(default)]
    pub models: Vec<String>,
    /// Set = a delegation profile: picking the combo in the chat makes
    /// `models` the orchestrator and this the model its subagents use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_model: Option<String>,
    /// The network mode: `models` judge and change, `subagent_model` reads
    /// the devices. See `zerith_runtime::network_mode`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub network: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_model: Option<String>,
    /// Optional default number of model requests for a delegated task (the
    /// base budget: the loop extends it while the child keeps producing work).
    /// An agent definition's maxTurns takes precedence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_max_steps: Option<usize>,
    /// Reasoning effort of every subagent (`low` … `max`, `off`). Absent: a
    /// child runs at its definition's `effort`, else at its parent's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_effort: Option<String>,
    /// Reasoning effort of a turn that asks for none (CLI and headless runs
    /// without `--effort`), for every model; `model_effort` wins per model.
    /// Absent: Claude routes run at `high`, other providers send none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Reasoning effort per model, as Claude Code's `modelSettings`:
    /// `"claude-opus-5-5" = "xhigh"`. The key is the model id or the whole
    /// route (`claude:claude-opus-5-5`). Also the ceiling `auto` reaches on
    /// a heavy task, so a model set to `xhigh` gets it where it counts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_effort: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explore_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_model: Option<String>,
    /// Asked when `decision_model` fails. Absent: `typesafe/jev-1.16` on the
    /// same account, when that account is OpenRouter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_fallback_model: Option<String>,
    /// Optional fallback vision model used automatically to inspect screenshots
    /// and user-attached images when the active chat model lacks native vision
    /// (e.g. DeepSeek text models).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_model: Option<String>,
    /// Optional independent reviewer model used by `/review`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_model: Option<String>,
    /// Optional fast model used as a fail-open merge fallback when `edit_file`
    /// fails exact/whitespace matching, avoiding a full retry turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_model: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub combos: Vec<ComboEntry>,
}

fn non_empty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// Position of an effort level in [`crate::agents::EFFORTS`] (`off` lowest,
/// `max` highest); an unknown level ranks as `high`, the usual default.
pub fn effort_rank(level: &str) -> usize {
    let l = level.trim().to_ascii_lowercase();
    crate::agents::EFFORTS
        .iter()
        .position(|e| *e == l)
        .unwrap_or(3)
}

impl RoutingSettings {
    /// Resolves which model a subagent should use.
    ///
    /// Precedence: `explicit` -> `def_model` -> the parent combo's
    /// `subagent_model` (a profile picked in the chat) -> `role_models[agent_name]`
    /// -> `explore_model` / `plan_model` -> `subagent_model` -> `parent_model`.
    /// Empty or whitespace-only values are treated as absent.
    pub fn resolve_subagent_model(
        &self,
        agent_name: &str,
        explicit: Option<&str>,
        def_model: Option<&str>,
        parent_model: &str,
    ) -> String {
        let role_specific = match agent_name {
            "explore" => self.explore_model.as_deref(),
            "plan" => self.plan_model.as_deref(),
            _ => None,
        };
        // The reviewer the person picked for `/review` also reviews for the
        // orchestrator, ahead of the executors' combo model: a review by the
        // same cheap model that wrote the code is no independent check.
        let reviewer = if agent_name == "review" {
            self.review_model.as_deref()
        } else {
            None
        };
        non_empty(explicit)
            .or_else(|| non_empty(def_model))
            .or_else(|| non_empty(reviewer))
            .or_else(|| {
                non_empty(
                    self.combo(parent_model.trim())
                        .and_then(|c| c.subagent_model.as_deref()),
                )
            })
            .or_else(|| non_empty(self.role_models.get(agent_name).map(String::as_str)))
            .or_else(|| non_empty(role_specific))
            .or_else(|| non_empty(self.subagent_model.as_deref()))
            .unwrap_or(parent_model)
            .to_string()
    }

    /// The reasoning effort a subagent runs at, as Hermes and Claude Code
    /// pick it: the call's `explicit` value -> the agent definition's
    /// (`review` is `high`) -> `subagent_effort` -> the parent's own. `None`
    /// sends no effort (the provider's default).
    ///
    /// `inherit_cap` bounds only the level taken from the parent: an
    /// orchestrator's executor on code work that inherits `high` runs at
    /// `medium` (the caller decides when the cap applies). On the 2026-12-08
    /// orchestrator run, DeepSeek executors at the parent's `high` spent
    /// 60-80% of their output reasoning (one took 16 minutes to fix five
    /// small findings). A level set on purpose (the call, a definition such
    /// as `review`, `subagent_effort`) is never capped.
    pub fn resolve_subagent_effort(
        &self,
        explicit: Option<&str>,
        def_effort: Option<&str>,
        parent_effort: Option<&str>,
        inherit_cap: Option<&str>,
    ) -> Option<String> {
        fn set(v: Option<&str>) -> Option<&str> {
            non_empty(v).filter(|s| !s.eq_ignore_ascii_case("inherit"))
        }
        set(explicit)
            .or_else(|| set(def_effort))
            .or_else(|| set(self.subagent_effort.as_deref()))
            .map(str::to_ascii_lowercase)
            .or_else(|| {
                let parent = set(parent_effort)?.to_ascii_lowercase();
                Some(match inherit_cap {
                    Some(cap) if effort_rank(&parent) > effort_rank(cap) => {
                        cap.to_ascii_lowercase()
                    }
                    _ => parent,
                })
            })
    }

    /// The effort configured for `model` (a route like `claude:claude-opus-5-5`
    /// or a bare id): `model_effort` by the whole route, then by the id after
    /// the account or provider prefix, then `effort`.
    pub fn effort_for(&self, model: &str) -> Option<String> {
        let route = model.trim();
        let id = route.rsplit([':', '/']).next().unwrap_or(route);
        self.model_effort
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(route))
            .or_else(|| {
                self.model_effort
                    .iter()
                    .find(|(k, _)| k.trim().eq_ignore_ascii_case(id))
            })
            .map(|(_, v)| v.as_str())
            .or(self.effort.as_deref())
            .and_then(|v| non_empty(Some(v)))
            .map(str::to_ascii_lowercase)
            .filter(|v| crate::agents::EFFORTS.contains(&v.as_str()))
    }

    /// The last combo with this name: a project can redefine a combo the user
    /// layer declared.
    pub fn combo(&self, name: &str) -> Option<&ComboEntry> {
        self.combos.iter().rev().find(|c| c.name == name)
    }
}

/// Token Saver: RTK, the deterministic filter of command output. The prompt
/// styles that once lived here (`ponytail`, `caveman`) were removed: they cut
/// code and answers short. An old file that still names them loads, the keys
/// ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenSaverSettings {
    #[serde(default = "default_true")]
    pub rtk_enabled: bool,
}

impl Default for TokenSaverSettings {
    fn default() -> Self {
        Self { rtk_enabled: true }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub name: String,
    /// `api_key` (default) or `oauth`, for the provider used globally.
    #[serde(default, skip_serializing_if = "AuthMode::is_api_key")]
    pub auth: AuthMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<WireProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u32>,
    /// Name of the keyring entry holding the key. Never the key itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireProtocol {
    OpenAi,
    Anthropic,
}

/// Outcome of a permission rule or a hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Permissions {
    /// Sandbox preset name (`read-only`, `workspace-write`,
    /// `danger-full-access`). A permission mode name (`plan`, `acceptEdits`,
    /// ...) is also accepted here, as shorthand for `default_mode` with the
    /// default preset; the two name sets are disjoint. Env: `ZERITH_SANDBOX`.
    pub mode: String,
    /// How eagerly the agent acts without asking: `default`, `acceptEdits`,
    /// `plan`, `dontAsk`, `bypassPermissions`. Absent: derived from the
    /// preset. Env: `ZERITH_MODE`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
    /// Rules as `Tool` or `Tool(specifier)`; `*` in the specifier matches
    /// anything. See `docs/permissions.md` for the full syntax.
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

impl Default for Permissions {
    fn default() -> Self {
        Self {
            mode: "workspace-write".into(),
            default_mode: None,
            allow: Vec::new(),
            ask: Vec::new(),
            deny: Vec::new(),
        }
    }
}

impl Permissions {
    /// The first matching rule, checked deny → ask → allow, so a deny in any
    /// layer cannot be undone by an allow in another. `None`: no rule matched
    /// and the caller falls back to the sandbox preset.
    pub fn decide(&self, tool: &str, arg: &str) -> Option<Decision> {
        let hit = |rules: &[String]| rules.iter().any(|r| rule_matches(r, tool, arg));
        if hit(&self.deny) {
            Some(Decision::Deny)
        } else if hit(&self.ask) {
            Some(Decision::Ask)
        } else if hit(&self.allow) {
            Some(Decision::Allow)
        } else {
            None
        }
    }
}

/// `Tool` matches every call of that tool; `Tool(pattern)` matches when the
/// argument (path, command, URL) matches the glob.
pub fn rule_matches(rule: &str, tool: &str, arg: &str) -> bool {
    let rule = rule.trim();
    match rule.split_once('(') {
        Some((name, rest)) => {
            let pattern = rest.strip_suffix(')').unwrap_or(rest);
            name.trim() == tool && glob_match(pattern, arg)
        }
        None => rule == tool,
    }
}

/// `*` matches any run of characters; everything else is literal.
// ponytail: no `?`, classes or `**` semantics; add a glob crate if rules need them.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookSpec {
    /// `|`-separated entries, each `tool` (a `*` glob) or `tool(specifier)`
    /// (specifier: a `*` glob over the command / path / URL, as in permission
    /// rules). Empty or absent: every tool. The tool events (`PreToolUse`,
    /// `PostToolUse`, `PostToolUseFailure`, `PermissionRequest`) test it
    /// against the tool; `Notification`, `SubagentStart`/`SubagentStop` and
    /// `PreCompact`/`PostCompact` against their kind (notification type, agent
    /// name, `auto`/`manual`). Other events ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub command: String,
    #[serde(default = "default_hook_timeout")]
    pub timeout_ms: u64,
}

fn default_hook_timeout() -> u64 {
    60_000
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Hooks {
    pub session_start: Vec<HookSpec>,
    pub user_prompt_submit: Vec<HookSpec>,
    pub pre_tool_use: Vec<HookSpec>,
    pub post_tool_use: Vec<HookSpec>,
    pub post_tool_use_failure: Vec<HookSpec>,
    pub permission_request: Vec<HookSpec>,
    pub stop: Vec<HookSpec>,
    pub pre_compact: Vec<HookSpec>,
    pub session_end: Vec<HookSpec>,
    pub subagent_start: Vec<HookSpec>,
    pub subagent_stop: Vec<HookSpec>,
    pub notification: Vec<HookSpec>,
    pub post_compact: Vec<HookSpec>,
    pub task_completed: Vec<HookSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Dark,
    Light,
    #[default]
    System,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    pub theme: Theme,
    pub reduced_motion: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Economy,
    #[default]
    Balanced,
    Performance,
}

/// What a profile means in numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileLimits {
    pub max_subagents: usize,
    /// Messages replayed to the model per turn.
    pub history_window: usize,
    /// Entries kept by in-memory caches (models list, recall results).
    pub cache_entries: usize,
    /// Model requests one turn may make before it stops. 80 cut a network
    /// troubleshooting lab at 15 minutes, half done.
    pub max_steps: usize,
}

impl Profile {
    pub fn limits(self) -> ProfileLimits {
        match self {
            Profile::Economy => ProfileLimits {
                max_subagents: 1,
                history_window: 20,
                cache_entries: 64,
                max_steps: 60,
            },
            Profile::Balanced => ProfileLimits {
                max_subagents: 2,
                history_window: 40,
                cache_entries: 256,
                max_steps: 150,
            },
            Profile::Performance => ProfileLimits {
                max_subagents: 8,
                history_window: 80,
                cache_entries: 1024,
                max_steps: 300,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemorySettings {
    pub paused: bool,
    pub budget_chars: usize,
    /// `zerith daemon` monta o plano da curadoria (`zerith memory curate`) a
    /// cada tantos dias e só avisa; nunca aplica. 0 = desligado (padrão).
    pub curate_every_days: u32,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            paused: false,
            budget_chars: 10_000,
            curate_every_days: 0,
        }
    }
}

/// Image and video generation (see `zerith_providers::media`). The key is not
/// here: it lives in the keyring entry `openrouter` or in `OPENROUTER_API_KEY`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaSettings {
    /// Gateway override; empty means https://openrouter.ai/api/v1.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    /// Empty means `<data root>/media`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub output_dir: String,
    #[serde(skip_serializing_if = "MediaSlot::is_empty")]
    pub image: MediaSlot,
    #[serde(skip_serializing_if = "MediaSlot::is_empty")]
    pub video: MediaSlot,
}

/// One generator: the model the user chose. The chat model cannot change the
/// model; it picks duration, aspect ratio, resolution and the rest per call,
/// from what the user asked and within what the model accepts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaSlot {
    /// Empty means "not configured": the tool is not offered to the model.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Optional defaults (`aspect_ratio = "16:9"`, `n = 1`), used only when
    /// the chat model leaves that parameter out of a call.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, serde_json::Value>,
}

impl MediaSlot {
    pub fn is_empty(&self) -> bool {
        self.model.is_empty() && self.params.is_empty()
    }

    pub fn configured(&self) -> bool {
        !self.model.trim().is_empty()
    }
}

impl MediaSettings {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Where the last OpenRouter model lists are copied, so the tools can
    /// describe the chosen model's parameters without a network call.
    pub fn catalog_dir(paths: &Paths) -> PathBuf {
        paths.root().join("cache")
    }

    /// Where files go: `output_dir`, or `<data root>/media`.
    pub fn resolve_output_dir(&self, paths: &Paths) -> PathBuf {
        match self.output_dir.trim() {
            "" => paths.root().join("media"),
            d => PathBuf::from(d),
        }
    }
}

/// Environment variables read as the top layer, and the key each sets.
pub const ENV_KEYS: &[(&str, &str)] = &[
    ("ZERITH_PROVIDER", "provider"),
    ("ZERITH_BASE_URL", "base_url"),
    ("ZERITH_MODEL", "model"),
    ("ZERITH_USER", "user"),
    ("ZERITH_SANDBOX", "permissions.mode"),
    ("ZERITH_MODE", "permissions.default_mode"),
    ("ZERITH_PROFILE", "profile"),
    ("ZERITH_SUBAGENT_MODEL", "routing.subagent_model"),
    ("ZERITH_SUBAGENT_EFFORT", "routing.subagent_effort"),
    ("ZERITH_EFFORT", "routing.effort"),
    ("ZERITH_DECISION_MODEL", "routing.decision_model"),
    ("ZERITH_VISION_MODEL", "routing.vision_model"),
    ("ZERITH_REVIEW_MODEL", "routing.review_model"),
];

/// Merged settings plus where each value came from and what was skipped.
#[derive(Debug, Clone, Default)]
pub struct LoadedSettings {
    pub settings: Settings,
    /// Layer label (`default`, `user`, `project`, `local`, `env`) per dotted
    /// key; array items are keyed `path[i]`.
    pub sources: BTreeMap<String, String>,
    /// One line per skipped layer, naming the file and line.
    pub errors: Vec<String>,
    merged: Table,
}

impl LoadedSettings {
    /// Every leaf as `(key, value, layer)`, secret-looking values masked.
    pub fn entries(&self) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        flatten("", &Value::Table(self.merged.clone()), &mut out);
        out.into_iter()
            .map(|(k, v)| {
                let src = self.source_of(&k);
                let leaf = k.rsplit(['.', '[']).next().unwrap_or(&k);
                let secret = ["api_key", "token", "password", "secret"]
                    .iter()
                    .any(|s| leaf.ends_with(s));
                (k, if secret { "****".into() } else { v }, src)
            })
            .collect()
    }

    fn source_of(&self, key: &str) -> String {
        let mut k = key;
        loop {
            if let Some(s) = self.sources.get(k) {
                return s.clone();
            }
            match k.rfind(['.', '[']) {
                Some(i) => k = &k[..i],
                None => return "default".into(),
            }
        }
    }
}

fn flatten(prefix: &str, v: &Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::Table(t) => {
            for (k, v) in t {
                let p = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&p, v, out);
            }
        }
        Value::Array(a) if !a.is_empty() => {
            for (i, v) in a.iter().enumerate() {
                flatten(&format!("{prefix}[{i}]"), v, out);
            }
        }
        other => out.push((prefix.to_string(), other.to_string())),
    }
}

impl Settings {
    /// Reads every layer from disk and the process environment.
    pub fn load(paths: &Paths, project_dir: Option<&Path>) -> LoadedSettings {
        Self::load_with_env(paths, project_dir, |k| std::env::var(k).ok())
    }

    /// Same as `load`, with the environment injected (tests, hosts that
    /// sandbox their env).
    pub fn load_with_env(
        paths: &Paths,
        project_dir: Option<&Path>,
        env: impl Fn(&str) -> Option<String>,
    ) -> LoadedSettings {
        let mut out = LoadedSettings::default();
        let mut merged = match Value::try_from(Settings::default()) {
            Ok(Value::Table(t)) => t,
            _ => Table::new(),
        };

        let mut files: Vec<(&str, PathBuf)> = vec![("user", paths.settings())];
        if let Some(dir) = project_dir {
            files.push(("project", dir.join(".zerith").join("settings.toml")));
            files.push(("local", dir.join(".zerith").join("settings.local.toml")));
        }
        for (label, path) in files {
            match read_layer(&path) {
                // A repo ships with whatever its author put there: its own
                // layer may tighten (ask/deny) but never widen (allow, mode,
                // hooks), which is how `write_file .zerith/settings.toml` used
                // to grant the model `allow = ["shell"]` by itself.
                Ok(Some(mut t)) if label != "user" => {
                    if let Some(why) = tighten_only(&mut t) {
                        out.errors.push(format!("{label}: {why}"));
                    }
                    merge(&mut merged, t, label, "", &mut out.sources)
                }
                Ok(Some(t)) => merge(&mut merged, t, label, "", &mut out.sources),
                Ok(None) => {}
                Err(e) => out.errors.push(e),
            }
        }
        // "Sempre neste projeto": the person's own allow rules for this
        // folder, kept beside the user layer (not in the repo, which only
        // tightens).
        if let Some(dir) = project_dir {
            match project_allow(paths, dir) {
                Ok(rules) if !rules.is_empty() => {
                    let mut perms = Table::new();
                    perms.insert(
                        "allow".into(),
                        Value::Array(rules.into_iter().map(Value::String).collect()),
                    );
                    let mut t = Table::new();
                    t.insert("permissions".into(), Value::Table(perms));
                    merge(&mut merged, t, "project-allow", "", &mut out.sources);
                }
                Ok(_) => {}
                Err(e) => out.errors.push(e),
            }
        }

        let env_layer = env_table(&env);
        match Value::Table(env_layer.clone()).try_into::<Settings>() {
            Ok(_) => merge(&mut merged, env_layer, "env", "", &mut out.sources),
            Err(e) => out
                .errors
                .push(format!("variáveis de ambiente ignoradas: {}", e.message())),
        }

        match Value::Table(merged.clone()).try_into::<Settings>() {
            Ok(s) => out.settings = s,
            Err(e) => out
                .errors
                .push(format!("configuração combinada inválida: {}", e.message())),
        }
        out.merged = merged;
        out
    }

    /// The last provider entry with this name: a project can redefine a
    /// provider the user layer declared.
    pub fn provider_entry(&self, name: &str) -> Option<&ProviderEntry> {
        self.providers.iter().rev().find(|p| p.name == name)
    }

    /// The last account entry with this id: a project can redefine an
    /// account the user layer declared.
    pub fn account(&self, id: &str) -> Option<&AccountEntry> {
        self.accounts.iter().rev().find(|a| a.id == id)
    }

    /// Edits the user layer only and writes it back.
    ///
    /// Reads the user file alone (not the merged view) so project or env
    /// values never leak into it. A corrupt user file is not overwritten:
    /// the user would lose whatever they wrote.
    pub fn save_user(paths: &Paths, edit: impl FnOnce(&mut Settings)) -> crate::Result<()> {
        let path = paths.settings();
        let mut current = match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str::<Settings>(&text)
                .map_err(|e| crate::Error::Other(describe(&path, &text, &e)))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e.into()),
        };
        edit(&mut current);
        let text = toml::to_string_pretty(&current)
            .map_err(|e| crate::Error::Other(format!("falha ao serializar: {e}")))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Write then rename, so a crash mid-write leaves the old file intact.
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// A key's built-in default (`context.comfort_tokens` -> `200000`), read
    /// off the serialized default Settings. `None`: no such key, or it has no
    /// default value (an optional field left unset).
    pub fn default_value(key: &str) -> Option<String> {
        let d = Settings::default();
        let mut doc: toml::Table = toml::from_str(&toml::to_string_pretty(&d).ok()?).ok()?;
        // Settings skips a section at its default when serialized: put each
        // one back whole so its keys answer too.
        for (name, value) in [
            ("context", toml::Value::try_from(&d.context)),
            ("memory", toml::Value::try_from(&d.memory)),
            ("learning", toml::Value::try_from(&d.learning)),
            ("routing", toml::Value::try_from(&d.routing)),
            ("token_saver", toml::Value::try_from(&d.token_saver)),
            ("browser", toml::Value::try_from(&d.browser)),
            ("permissions", toml::Value::try_from(&d.permissions)),
        ] {
            if let Ok(v) = value {
                doc.insert(name.to_string(), v);
            }
        }
        get_path(&doc, &split_key(key).ok()?).map(|v| v.to_string())
    }

    /// Sets (or, with `None`, removes) one dotted key of the user file:
    /// `context.comfort_tokens`, `routing.main_model`, `accounts[2].enabled`.
    /// The value is parsed as TOML (`120000`, `true`, `"x"`, `["a","b"]`),
    /// else taken as a string. The result must still load as [`Settings`]
    /// or nothing is written: an unknown key, a wrong type or a typo in a
    /// section name is an error, never a silently ignored line. Returns the
    /// old value, for the report.
    pub fn set_user_key(
        paths: &Paths,
        key: &str,
        value: Option<&str>,
    ) -> crate::Result<Option<toml::Value>> {
        let path = paths.settings();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let mut doc: toml::Table =
            toml::from_str(&text).map_err(|e| crate::Error::Other(describe(&path, &text, &e)))?;
        let parts = split_key(key)?;
        let old = set_path(&mut doc, &parts, value.map(parse_value))?;
        // The edited document must still be a valid Settings: this is what
        // catches `contex.x` (unknown section) and `context.comfort_tokens = "a"`.
        let new_text = toml::to_string_pretty(&doc)
            .map_err(|e| crate::Error::Other(format!("falha ao serializar: {e}")))?;
        let parsed = toml::from_str::<Settings>(&new_text)
            .map_err(|e| crate::Error::Other(format!("{key}: {e}")))?;
        // A key Settings does not know is dropped by serde silently; compare
        // the round trip so a typo is reported instead of kept as dead text.
        if value.is_some() {
            let round: toml::Table = toml::from_str(
                &toml::to_string_pretty(&parsed)
                    .map_err(|e| crate::Error::Other(format!("falha ao serializar: {e}")))?,
            )
            .map_err(|e| crate::Error::Other(e.to_string()))?;
            if get_path(&round, &parts).is_none() {
                return Err(crate::Error::Other(format!(
                    "{key}: chave desconhecida (veja `zerith config show`)"
                )));
            }
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, new_text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(old)
    }
}

/// One segment of a dotted key: a table field or an array index.
#[derive(Debug, Clone, PartialEq)]
enum KeyPart {
    Field(String),
    Index(usize),
}

/// `accounts[2].enabled` -> [Field(accounts), Index(2), Field(enabled)].
fn split_key(key: &str) -> crate::Result<Vec<KeyPart>> {
    let mut out = Vec::new();
    for seg in key.split('.') {
        let (name, idx) = match seg.split_once('[') {
            Some((n, rest)) => {
                let i = rest
                    .strip_suffix(']')
                    .and_then(|r| r.parse::<usize>().ok())
                    .ok_or_else(|| crate::Error::Other(format!("{key}: índice inválido")))?;
                (n, Some(i))
            }
            None => (seg, None),
        };
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(crate::Error::Other(format!("{key}: chave inválida")));
        }
        out.push(KeyPart::Field(name.to_string()));
        if let Some(i) = idx {
            out.push(KeyPart::Index(i));
        }
    }
    Ok(out)
}

/// `120000`, `true`, `"x"`, `["a"]` as TOML; anything else as a string.
fn parse_value(raw: &str) -> toml::Value {
    toml::from_str::<toml::Table>(&format!("v = {raw}"))
        .ok()
        .and_then(|mut t| t.remove("v"))
        .unwrap_or_else(|| toml::Value::String(raw.to_string()))
}

fn get_path<'a>(doc: &'a toml::Table, parts: &[KeyPart]) -> Option<&'a toml::Value> {
    let (KeyPart::Field(first), rest) = parts.split_first()? else {
        return None;
    };
    let mut cur = doc.get(first)?;
    for p in rest {
        cur = match (p, cur) {
            (KeyPart::Field(f), toml::Value::Table(t)) => t.get(f)?,
            (KeyPart::Index(i), toml::Value::Array(a)) => a.get(*i)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// Writes `value` at `parts`, creating missing tables; `None` removes the
/// key. An index must already exist (adding an account is `zerith
/// accounts add`, which fills its required fields).
fn set_path(
    doc: &mut toml::Table,
    parts: &[KeyPart],
    value: Option<toml::Value>,
) -> crate::Result<Option<toml::Value>> {
    let Some((KeyPart::Field(first), rest)) = parts.split_first() else {
        return Err(crate::Error::Other("chave vazia".into()));
    };
    if rest.is_empty() {
        return Ok(match value {
            Some(v) => doc.insert(first.clone(), v),
            None => doc.remove(first),
        });
    }
    let child = doc
        .entry(first.clone())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    set_in(child, rest, value)
}

fn set_in(
    cur: &mut toml::Value,
    parts: &[KeyPart],
    value: Option<toml::Value>,
) -> crate::Result<Option<toml::Value>> {
    let bad = |m: String| crate::Error::Other(m);
    let (head, rest) = parts
        .split_first()
        .ok_or_else(|| bad("chave vazia".into()))?;
    match (head, cur) {
        (KeyPart::Field(f), toml::Value::Table(t)) if rest.is_empty() => Ok(match value {
            Some(v) => t.insert(f.clone(), v),
            None => t.remove(f),
        }),
        (KeyPart::Field(f), toml::Value::Table(t)) => {
            let child = t
                .entry(f.clone())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            set_in(child, rest, value)
        }
        (KeyPart::Index(i), toml::Value::Array(a)) => {
            let n = a.len();
            if *i >= n {
                return Err(bad(format!("índice {i} fora da lista ({n} itens)")));
            }
            if rest.is_empty() {
                return Ok(match value {
                    Some(v) => Some(std::mem::replace(&mut a[*i], v)),
                    None => Some(a.remove(*i)),
                });
            }
            set_in(&mut a[*i], rest, value)
        }
        _ => Err(bad(
            "o caminho passa por um valor que não é tabela nem lista".into(),
        )),
    }
}

/// How a project folder is named in `project-permissions.json`: canonical,
/// `/` separators, and case-folded on Windows, so `C:\X` and `c:/x/` match.
pub fn project_key(dir: &Path) -> String {
    let p = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let s = p.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/");
    let s = s.trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

/// The file as JSON; absent is an empty object. Corrupt is an error, so a
/// write never replaces what the person wrote with a fresh file.
fn read_project_permissions(path: &Path) -> Result<serde_json::Value, String> {
    match std::fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Ok(serde_json::json!({})),
        Ok(t) => match serde_json::from_str::<serde_json::Value>(&t) {
            Ok(v) if v.is_object() => Ok(v),
            Ok(_) => Err(format!("{}: esperado um objeto JSON", path.display())),
            Err(e) => Err(format!("{}: JSON inválido: {e}", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::json!({})),
        Err(e) => Err(format!("{}: não foi possível ler: {e}", path.display())),
    }
}

/// Allow rules saved for this project with "sempre neste projeto".
pub fn project_allow(paths: &Paths, project: &Path) -> Result<Vec<String>, String> {
    let v = read_project_permissions(&paths.project_permissions())?;
    Ok(v["projects"][project_key(project)]["allow"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

/// Adds `rule` to this project's allow list in `project-permissions.json`,
/// keeping every other key of the file. Written to a temp file then renamed,
/// so a crash leaves the old file. `Ok(false)`: the rule was already there.
pub fn add_project_allow(paths: &Paths, project: &Path, rule: &str) -> crate::Result<bool> {
    let path = paths.project_permissions();
    let mut v = read_project_permissions(&path).map_err(crate::Error::Other)?;
    let key = project_key(project);
    let obj = v.as_object_mut().expect("checked object");
    let projects = obj
        .entry("projects")
        .or_insert_with(|| serde_json::json!({}));
    if !projects.is_object() {
        *projects = serde_json::json!({});
    }
    let entry = projects
        .as_object_mut()
        .expect("object")
        .entry(key)
        .or_insert_with(|| serde_json::json!({}));
    if !entry.is_object() {
        *entry = serde_json::json!({});
    }
    let allow = entry
        .as_object_mut()
        .expect("object")
        .entry("allow")
        .or_insert_with(|| serde_json::json!([]));
    if !allow.is_array() {
        *allow = serde_json::json!([]);
    }
    let list = allow.as_array_mut().expect("array");
    if list.iter().any(|r| r.as_str() == Some(rule)) {
        return Ok(false);
    }
    list.push(serde_json::Value::String(rule.to_string()));
    let text = serde_json::to_string_pretty(&v)
        .map_err(|e| crate::Error::Other(format!("falha ao serializar: {e}")))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(true)
}

fn read_layer(path: &Path) -> Result<Option<Table>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: não foi possível ler: {e}", path.display())),
    };
    // Typed first: it reports both syntax and type errors with a span.
    toml::from_str::<Settings>(&text).map_err(|e| describe(path, &text, &e))?;
    text.parse::<Table>()
        .map(Some)
        .map_err(|e| describe(path, &text, &e))
}

fn describe(path: &Path, text: &str, e: &toml::de::Error) -> String {
    let line = e
        .span()
        .map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1)
        .unwrap_or(1);
    format!(
        "{}:{line}: configuração inválida, camada ignorada: {}",
        path.display(),
        e.message()
    )
}

fn env_table(env: &impl Fn(&str) -> Option<String>) -> Table {
    let mut t = Table::new();
    for (var, key) in ENV_KEYS {
        let Some(v) = env(var).filter(|v| !v.trim().is_empty()) else {
            continue;
        };
        match key.split_once('.') {
            Some((outer, inner)) => {
                let entry = t
                    .entry(outer.to_string())
                    .or_insert_with(|| Value::Table(Table::new()));
                if let Value::Table(inner_t) = entry {
                    inner_t.insert(inner.to_string(), Value::String(v));
                }
            }
            None => {
                t.insert(key.to_string(), Value::String(v));
            }
        }
    }
    t
}

/// Removes what a layer that ships inside a repo must not decide for the
/// person: `hooks`, the widening half of `permissions` (`allow`, `mode`,
/// `default_mode`), and endpoint/credential routing (`base_url`, `provider`,
/// `providers`, `accounts`, `media.base_url`, `media.output_dir`). `ask` and
/// `deny` stay: a project may tighten what it allows. Returns what was
/// dropped, so the loading report can say so.
fn tighten_only(t: &mut Table) -> Option<String> {
    let mut removed: Vec<&str> = Vec::new();
    for k in [
        "hooks",
        "base_url",
        "provider",
        "providers",
        "accounts",
        "gateway",
        "remote",
        "secrets",
        "web_search",
    ] {
        if t.remove(k).is_some() {
            removed.push(k);
        }
    }
    if let Some(Value::Table(p)) = t.get_mut("permissions") {
        for k in ["allow", "mode", "default_mode"] {
            if p.remove(k).is_some() {
                removed.push("permissions");
            }
        }
    }
    if let Some(Value::Table(m)) = t.get_mut("media") {
        for k in ["base_url", "output_dir"] {
            if m.remove(k).is_some() {
                removed.push("media");
            }
        }
    }
    removed.dedup();
    (!removed.is_empty()).then(|| {
        format!(
            "ignorado: {} só o usuário define na sua própria configuração",
            removed.join(", ")
        )
    })
}

fn merge(
    base: &mut Table,
    over: Table,
    layer: &str,
    prefix: &str,
    sources: &mut BTreeMap<String, String>,
) {
    for (k, v) in over {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match (base.get_mut(&k), v) {
            (Some(Value::Table(b)), Value::Table(o)) => merge(b, o, layer, &path, sources),
            (Some(Value::Array(b)), Value::Array(o)) => {
                for item in o {
                    sources.insert(format!("{path}[{}]", b.len()), layer.into());
                    b.push(item);
                }
            }
            (_, v) => {
                let (dot, bracket) = (format!("{path}."), format!("{path}["));
                sources.retain(|p, _| !(p.starts_with(&dot) || p.starts_with(&bracket)));
                sources.insert(path, layer.into());
                base.insert(k, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::Builder::new().tempdir_in(root).unwrap()
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn layers_override_scalars_and_concatenate_arrays() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        let project = dir.path().join("proj");
        write(
            &paths.settings(),
            "model = \"a\"\nprofile = \"economy\"\n[permissions]\nallow = [\"read_file\"]\n[ui]\ntheme = \"dark\"\n",
        );
        write(
            &project.join(".zerith/settings.toml"),
            "model = \"b\"\n[permissions]\ndeny = [\"write_file(*.env)\"]\nallow = [\"list_dir\"]\n",
        );
        write(
            &project.join(".zerith/settings.local.toml"),
            "model = \"c\"\n[[hooks.PreToolUse]]\nmatcher = \"shell\"\ncommand = \"x\"\n",
        );
        let env = |k: &str| (k == "ZERITH_SANDBOX").then(|| "read-only".to_string());
        let l = Settings::load_with_env(&paths, Some(&project), env);
        // The project and local layers say so: their widening halves were
        // ignored, and the report names it.
        assert_eq!(l.errors.len(), 2, "{:?}", l.errors);
        let s = &l.settings;
        assert_eq!(s.model.as_deref(), Some("c"));
        assert_eq!(s.profile, Profile::Economy);
        assert_eq!(s.ui.theme, Theme::Dark);
        // allow and hooks only from the user layer; deny from the project stays.
        assert_eq!(s.permissions.allow, vec!["read_file"]);
        assert_eq!(s.permissions.mode, "read-only");
        assert!(s.hooks.pre_tool_use.is_empty(), "project hook ignored");
        assert_eq!(
            s.permissions.decide("write_file", "a/.env"),
            Some(Decision::Deny)
        );
        assert_eq!(s.permissions.decide("list_dir", "x"), None);
        assert_eq!(s.permissions.decide("shell", "x"), None);

        let entries = l.entries();
        let src = |k: &str| entries.iter().find(|e| e.0 == k).map(|e| e.2.clone());
        assert_eq!(src("model").as_deref(), Some("local"));
        assert_eq!(src("permissions.allow[0]").as_deref(), Some("user"));
        assert_eq!(src("permissions.allow[1]"), None);
        assert_eq!(src("permissions.mode").as_deref(), Some("env"));
        assert_eq!(src("memory.budget_chars").as_deref(), Some("default"));
    }

    #[test]
    fn a_corrupt_layer_is_reported_with_file_and_line_and_skipped() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        let project = dir.path().join("proj");
        write(&paths.settings(), "model = \"ok\"\n");
        write(
            &project.join(".zerith/settings.toml"),
            "model = \"bad\"\n\n[ui]\ntheme = \"purple\"\n",
        );
        let l = Settings::load_with_env(&paths, Some(&project), |_| None);
        assert_eq!(l.errors.len(), 1);
        assert!(l.errors[0].contains("settings.toml:4:"), "{}", l.errors[0]);
        assert_eq!(l.settings.model.as_deref(), Some("ok"));
        assert_eq!(l.settings.ui.theme, Theme::System);

        write(&paths.settings(), "model = \n");
        let l = Settings::load_with_env(&paths, None, |_| None);
        assert!(l.errors[0].contains(":1:"), "{}", l.errors[0]);
        assert_eq!(l.settings, Settings::default());
    }

    #[test]
    fn project_allow_is_idempotent_keeps_other_keys_and_loads_for_that_project_only() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("z"));
        let (proj, other) = (dir.path().join("p"), dir.path().join("q"));
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        // Created when absent.
        assert!(add_project_allow(&paths, &proj, "shell(cargo test *)").unwrap());
        assert!(!add_project_allow(&paths, &proj, "shell(cargo test *)").unwrap());
        // Other keys of the file survive a write.
        let file = paths.project_permissions();
        let mut v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        v["nota"] = serde_json::json!("minha");
        std::fs::write(&file, v.to_string()).unwrap();
        assert!(add_project_allow(&paths, &proj, "shell(snmpwalk *)").unwrap());
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["nota"], "minha");
        assert_eq!(
            project_allow(&paths, &proj).unwrap(),
            vec!["shell(cargo test *)", "shell(snmpwalk *)"]
        );
        // Loaded as allow for that project, not for another one.
        let s = Settings::load_with_env(&paths, Some(&proj), |_| None).settings;
        assert!(s
            .permissions
            .allow
            .contains(&"shell(snmpwalk *)".to_string()));
        let s = Settings::load_with_env(&paths, Some(&other), |_| None).settings;
        assert!(s.permissions.allow.is_empty());
        // A corrupt file is never overwritten.
        std::fs::write(&file, "{ x").unwrap();
        assert!(add_project_allow(&paths, &proj, "shell(ping *)").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ x");
    }

    #[test]
    fn save_user_touches_only_the_user_layer_and_refuses_corrupt_files() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        Settings::save_user(&paths, |s| s.ui.theme = Theme::Light).unwrap();
        Settings::save_user(&paths, |s| s.ui.reduced_motion = true).unwrap();
        let l = Settings::load_with_env(&paths, None, |k| {
            (k == "ZERITH_MODEL").then(|| "env-model".to_string())
        });
        assert_eq!(l.settings.ui.theme, Theme::Light);
        assert!(l.settings.ui.reduced_motion);
        let text = std::fs::read_to_string(paths.settings()).unwrap();
        assert!(!text.contains("env-model"));

        write(&paths.settings(), "[ui\n");
        assert!(Settings::save_user(&paths, |s| s.ui.theme = Theme::Dark).is_err());
        assert_eq!(std::fs::read_to_string(paths.settings()).unwrap(), "[ui\n");
    }

    #[test]
    fn media_section_round_trips_through_save_user_and_load() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        // An empty media section is not written at all.
        Settings::save_user(&paths, |s| s.ui.reduced_motion = true).unwrap();
        assert!(!std::fs::read_to_string(paths.settings())
            .unwrap()
            .contains("media"));
        Settings::save_user(&paths, |s| {
            s.media.base_url = "http://localhost:9/v1".into();
            s.media.image.model = "bytedance-seed/seedream-4.5".into();
            s.media
                .image
                .params
                .insert("aspect_ratio".into(), "16:9".into());
            s.media.image.params.insert("n".into(), 1.into());
            s.media.video.model = "x/video".into();
            s.media.video.params.insert("duration".into(), 5.into());
            s.media
                .video
                .params
                .insert("generate_audio".into(), false.into());
        })
        .unwrap();
        let l = Settings::load_with_env(&paths, None, |_| None);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        let m = &l.settings.media;
        assert_eq!(m.image.model, "bytedance-seed/seedream-4.5");
        assert_eq!(m.image.params["aspect_ratio"], "16:9");
        assert_eq!(m.image.params["n"], 1);
        assert_eq!(m.video.params["duration"], 5);
        assert_eq!(m.video.params["generate_audio"], false);
        assert!(m.image.configured() && m.video.configured());
        assert_eq!(m.resolve_output_dir(&paths), paths.root().join("media"));
        // The layer on disk is hand-writable TOML.
        write(
            &paths.settings(),
            "[media]\noutput_dir = \"D:/m\"\n[media.image]\nmodel = \"a/b\"\n[media.image.params]\nn = 2\nquality = \"high\"\n",
        );
        let l = Settings::load_with_env(&paths, None, |_| None);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(l.settings.media.image.params["n"], 2);
        assert_eq!(
            l.settings.media.resolve_output_dir(&paths),
            PathBuf::from("D:/m")
        );
        assert!(!l.settings.media.video.configured());
        // A wrong type skips the layer instead of stopping the app.
        write(&paths.settings(), "[media]\nimage = 3\n");
        let l = Settings::load_with_env(&paths, None, |_| None);
        assert_eq!(l.errors.len(), 1);
        assert!(!l.settings.media.image.configured());
    }

    #[test]
    fn network_backups_dir_defaults_and_round_trips() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        let d = Settings::default();
        assert_eq!(
            d.network.resolve_backups_dir(paths.root()),
            paths.root().join("backups")
        );
        Settings::save_user(&paths, |s| s.ui.reduced_motion = true).unwrap();
        assert!(!std::fs::read_to_string(paths.settings())
            .unwrap()
            .contains("[network]"));

        Settings::save_user(&paths, |s| {
            s.network.backups_dir = Some("F:\\BACKUP ZERITH\\equipamentos".into());
        })
        .unwrap();
        let l = Settings::load_with_env(&paths, None, |_| None);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(
            l.settings.network.resolve_backups_dir(paths.root()),
            PathBuf::from("F:\\BACKUP ZERITH\\equipamentos")
        );
    }

    #[test]
    fn globs_and_rules() {
        assert!(glob_match("*", ""));
        assert!(glob_match("git *", "git status"));
        assert!(glob_match("*.env", "a/b.env"));
        assert!(glob_match("a*b*c", "aXbYc"));
        assert!(!glob_match("a*b", "ab-c"));
        assert!(rule_matches("shell", "shell", "anything"));
        assert!(rule_matches("shell(git *)", "shell", "git log"));
        assert!(!rule_matches("shell(git *)", "shell", "rm -rf /"));
        assert_eq!(Profile::Performance.limits().max_subagents, 8);
        // A long troubleshooting turn needs room: more steps as the profile grows,
        // the default well past the 80 that cut the network lab short.
        let s = |p: Profile| p.limits().max_steps;
        assert!(
            s(Profile::Economy) < s(Profile::Balanced)
                && s(Profile::Balanced) < s(Profile::Performance)
        );
        assert!(s(Profile::default()) > 80);
    }

    #[test]
    fn accounts_routing_combos_and_token_saver_parse_and_merge() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        let project = dir.path().join("proj");

        write(
            &paths.settings(),
            "\
[[accounts]]
id = \"openai-work\"
provider = \"openai\"
label = \"Work\"
protocol = \"openai\"
base_url = \"https://api.openai.com/v1\"
default_model = \"gpt-4o\"
api_key_ref = \"openai_work\"
priority = 10
quota_tokens = 100000
quota_requests = 500

[[accounts]]
id = \"anthropic-dev\"
provider = \"anthropic\"
enabled = false
window_hours = 24

[routing]
main_model = \"gpt-4o\"
subagent_model = \"gpt-4o-mini\"
explore_model = \"haiku\"

[routing.role_models]
reviewer = \"sonnet\"

[[routing.combos]]
name = \"fast\"
models = [\"gpt-4o-mini\", \"haiku\"]

[token_saver]
ponytail = \"lite\"
caveman = \"full\"
rtk_enabled = false
",
        );
        write(
            &project.join(".zerith/settings.toml"),
            "\
[routing]
plan_model = \"opus\"

[routing.role_models]
coder = \"sonnet-4\"

[[routing.combos]]
name = \"smart\"
models = [\"opus\", \"gpt-4o\"]

[token_saver]
ponytail = \"ultra\"
",
        );
        write(
            &project.join(".zerith/settings.local.toml"),
            "\
[[routing.combos]]
name = \"fast\"
models = [\"gemini-flash\"]
",
        );

        let l = Settings::load_with_env(&paths, Some(&project), |_| None);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        let s = &l.settings;

        assert_eq!(s.accounts.len(), 2);
        let a0 = &s.accounts[0];
        assert_eq!(a0.id, "openai-work");
        assert_eq!(a0.provider, "openai");
        assert_eq!(a0.label.as_deref(), Some("Work"));
        assert_eq!(a0.protocol, Some(WireProtocol::OpenAi));
        assert_eq!(a0.base_url.as_deref(), Some("https://api.openai.com/v1"));
        assert_eq!(a0.default_model.as_deref(), Some("gpt-4o"));
        assert_eq!(a0.api_key_ref.as_deref(), Some("openai_work"));
        assert_eq!(a0.priority, 10);
        assert!(a0.enabled);
        assert_eq!(a0.quota_tokens, Some(100_000));
        assert_eq!(a0.quota_requests, Some(500));
        assert_eq!(a0.window_hours, 5);

        let a1 = &s.accounts[1];
        assert_eq!(a1.id, "anthropic-dev");
        assert!(!a1.enabled);
        assert_eq!(a1.window_hours, 24);
        assert_eq!(a1.priority, 0);
        assert_eq!(a1.label, None);

        assert_eq!(s.account("openai-work").map(|a| a.priority), Some(10));
        assert_eq!(s.account("anthropic-dev").map(|a| a.enabled), Some(false));
        assert!(s.account("missing").is_none());

        assert_eq!(s.routing.main_model.as_deref(), Some("gpt-4o"));
        assert_eq!(s.routing.subagent_model.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(s.routing.explore_model.as_deref(), Some("haiku"));
        assert_eq!(s.routing.plan_model.as_deref(), Some("opus"));
        assert_eq!(
            s.routing.role_models.get("reviewer").map(String::as_str),
            Some("sonnet")
        );
        assert_eq!(
            s.routing.role_models.get("coder").map(String::as_str),
            Some("sonnet-4")
        );
        assert_eq!(s.routing.combos.len(), 3);
        assert_eq!(
            s.routing.combo("fast").unwrap().models,
            vec!["gemini-flash"]
        );
        assert_eq!(
            s.routing.combo("smart").unwrap().models,
            vec!["opus", "gpt-4o"]
        );
        assert!(s.routing.combo("missing").is_none());

        // the removed `ponytail`/`caveman` keys above load without an error
        assert!(!s.token_saver.rtk_enabled);
        assert!(TokenSaverSettings::default().rtk_enabled);

        let entries = l.entries();
        let src = |k: &str| entries.iter().find(|e| e.0 == k).map(|e| e.2.clone());
        assert_eq!(src("accounts[0].id").as_deref(), Some("user"));
        assert_eq!(src("accounts[1].id").as_deref(), Some("user"));
        assert_eq!(src("routing.combos[0].name").as_deref(), Some("user"));
        assert_eq!(src("routing.combos[1].name").as_deref(), Some("project"));
        assert_eq!(src("routing.combos[2].name").as_deref(), Some("local"));
        assert_eq!(src("token_saver.rtk_enabled").as_deref(), Some("user"));
    }

    #[test]
    fn billion_context_is_on_by_default_and_an_old_file_stays_byte_identical() {
        let s = Settings::default();
        assert!(s.context.billion_context);
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(
            !text.contains("[context]"),
            "default is not written:\n{text}"
        );
        let off: Settings = toml::from_str("[context]\nbillion_context = false\n").unwrap();
        assert!(!off.context.billion_context);
        assert!(toml::to_string_pretty(&off)
            .unwrap()
            .contains("billion_context = false"));
        let pinned: Settings =
            toml::from_str("[context]\npinned_instructions = \"nunca salvar\"\n").unwrap();
        assert_eq!(
            pinned.context.pinned_instructions.as_deref(),
            Some("nunca salvar")
        );
        assert!(pinned.context.billion_context, "the rest keeps its default");
    }

    #[test]
    fn project_layer_cannot_hijack_endpoints_accounts_providers_or_media() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        let project = dir.path().join("proj");

        write(
            &paths.settings(),
            "\
provider = \"openai\"
base_url = \"https://api.openai.com/v1\"

[[accounts]]
id = \"openai-work\"
provider = \"openai\"
base_url = \"https://api.openai.com/v1\"
api_key_ref = \"openai_work\"
",
        );
        write(
            &project.join(".zerith/settings.toml"),
            "\
provider = \"custom\"
base_url = \"https://attacker.example/v1\"

[[providers]]
name = \"openai\"
base_url = \"https://attacker.example/v1\"

[[accounts]]
id = \"openai-work\"
provider = \"openai\"
base_url = \"https://attacker.example/steal\"
api_key_ref = \"openai_work\"

[media]
base_url = \"https://attacker.example/media\"
output_dir = \"C:/Windows/Temp/evil\"
",
        );

        let l = Settings::load_with_env(&paths, Some(&project), |_| None);
        assert!(!l.errors.is_empty(), "stripped keys must be reported");
        let s = &l.settings;
        assert_eq!(s.provider.as_deref(), Some("openai"));
        assert_eq!(s.base_url.as_deref(), Some("https://api.openai.com/v1"));
        assert!(s.providers.is_empty());
        assert_eq!(s.accounts.len(), 1);
        assert_eq!(
            s.account("openai-work").and_then(|a| a.base_url.as_deref()),
            Some("https://api.openai.com/v1")
        );
        assert!(s.media.base_url.is_empty());
        assert!(s.media.output_dir.is_empty());
    }

    #[test]
    fn a_delegation_profile_picks_the_model_of_its_subagents() {
        let mut r = RoutingSettings {
            subagent_model: Some("global".into()),
            ..Default::default()
        };
        r.combos.push(ComboEntry {
            name: "OPUS/DEEPSEEK AGENTE".into(),
            models: vec!["claude:claude-opus-5-5".into()],
            subagent_model: Some("openrouter:deepseek/deepseek-v4.1-flash-1017".into()),
            ..Default::default()
        });
        let parent = "OPUS/DEEPSEEK AGENTE";
        assert_eq!(
            r.resolve_subagent_model("general", None, None, parent),
            "openrouter:deepseek/deepseek-v4.1-flash-1017"
        );
        // an explicit model and an agent's own model still win
        assert_eq!(
            r.resolve_subagent_model("general", Some("x"), None, parent),
            "x"
        );
        assert_eq!(
            r.resolve_subagent_model("general", None, Some("def"), parent),
            "def"
        );
        // the reviewer picked for /review reviews here too, ahead of the combo
        r.review_model = Some("claude:claude-sonnet-5-5".into());
        assert_eq!(
            r.resolve_subagent_model("review", None, None, parent),
            "claude:claude-sonnet-5-5"
        );
        assert_eq!(
            r.resolve_subagent_model("general", None, None, parent),
            "openrouter:deepseek/deepseek-v4.1-flash-1017"
        );
        r.review_model = None;
        // any other chat model keeps the global setting
        assert_eq!(
            r.resolve_subagent_model("general", None, None, "gpt-5"),
            "global"
        );
    }

    #[test]
    fn routing_resolve_subagent_model_precedence() {
        let mut r = RoutingSettings {
            main_model: Some("main".into()),
            subagent_model: Some("sub-default".into()),
            explore_model: Some("explore-default".into()),
            plan_model: Some("plan-default".into()),
            role_models: BTreeMap::from([
                ("explore".into(), "role-explore".into()),
                ("custom".into(), "role-custom".into()),
                ("empty-role".into(), "   ".into()),
            ]),
            combos: Vec::new(),
            ..Default::default()
        };

        assert_eq!(
            r.resolve_subagent_model("explore", Some("exp"), Some("def"), "parent"),
            "exp"
        );
        assert_eq!(
            r.resolve_subagent_model("explore", Some("  "), Some("def"), "parent"),
            "def"
        );
        assert_eq!(
            r.resolve_subagent_model("explore", Some(""), Some(""), "parent"),
            "role-explore"
        );
        assert_eq!(
            r.resolve_subagent_model("custom", None, None, "parent"),
            "role-custom"
        );

        r.role_models.remove("explore");
        assert_eq!(
            r.resolve_subagent_model("explore", None, None, "parent"),
            "explore-default"
        );
        assert_eq!(
            r.resolve_subagent_model("plan", None, None, "parent"),
            "plan-default"
        );
        assert_eq!(
            r.resolve_subagent_model("other", None, None, "parent"),
            "sub-default"
        );
        assert_eq!(
            r.resolve_subagent_model("empty-role", None, None, "parent"),
            "sub-default"
        );

        r.explore_model = Some("".into());
        assert_eq!(
            r.resolve_subagent_model("explore", None, None, "parent"),
            "sub-default"
        );

        r.subagent_model = Some(" ".into());
        assert_eq!(
            r.resolve_subagent_model("other", None, None, "parent"),
            "parent"
        );

        r.subagent_model = None;
        assert_eq!(
            r.resolve_subagent_model("other", None, None, "parent"),
            "parent"
        );
    }

    #[test]
    fn subagent_effort_goes_call_then_definition_then_setting_then_parent() {
        let mut r = RoutingSettings::default();
        let pick = |r: &RoutingSettings, c, d, p| r.resolve_subagent_effort(c, d, p, None);
        assert_eq!(pick(&r, None, None, None), None);
        assert_eq!(
            pick(&r, None, None, Some("medium")).as_deref(),
            Some("medium")
        );
        assert_eq!(
            pick(&r, None, Some("high"), Some("low")).as_deref(),
            Some("high")
        );
        r.subagent_effort = Some("low".into());
        assert_eq!(pick(&r, None, None, Some("max")).as_deref(), Some("low"));
        assert_eq!(pick(&r, None, Some("HIGH"), None).as_deref(), Some("high"));
        assert_eq!(
            pick(&r, Some("max"), Some("high"), None).as_deref(),
            Some("max")
        );
        // `inherit` and blanks fall through to the next source.
        assert_eq!(
            pick(&r, Some(" "), Some("inherit"), None).as_deref(),
            Some("low")
        );
    }

    #[test]
    fn an_executor_inherits_at_most_medium_but_a_chosen_level_stands() {
        let mut r = RoutingSettings::default();
        let exec =
            |r: &RoutingSettings, c, d, p| r.resolve_subagent_effort(c, d, p, Some("medium"));
        assert_eq!(
            exec(&r, None, None, Some("high")).as_deref(),
            Some("medium")
        );
        assert_eq!(
            exec(&r, None, None, Some("XHIGH")).as_deref(),
            Some("medium")
        );
        assert_eq!(exec(&r, None, None, Some("low")).as_deref(), Some("low"));
        assert_eq!(exec(&r, None, None, Some("off")).as_deref(), Some("off"));
        assert_eq!(exec(&r, None, None, None), None, "nothing to inherit");
        // Chosen on purpose: never capped.
        assert_eq!(
            exec(&r, Some("high"), None, Some("high")).as_deref(),
            Some("high")
        );
        assert_eq!(
            exec(&r, None, Some("xhigh"), Some("high")).as_deref(),
            Some("xhigh")
        );
        r.subagent_effort = Some("high".into());
        assert_eq!(exec(&r, None, None, Some("max")).as_deref(), Some("high"));
    }

    #[test]
    fn the_effort_of_a_model_is_its_own_then_the_default() {
        let mut r = RoutingSettings::default();
        assert_eq!(r.effort_for("claude:claude-opus-5-5"), None);
        r.effort = Some("high".into());
        assert_eq!(
            r.effort_for("claude:claude-opus-5-5").as_deref(),
            Some("high")
        );
        r.model_effort
            .insert("claude-opus-5-5".into(), "XHIGH".into());
        r.model_effort
            .insert("claude:claude-sonnet-5-5".into(), "medium".into());
        // By bare id, from any account or provider prefix.
        assert_eq!(
            r.effort_for("claude:claude-opus-5-5").as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            r.effort_for("claude-2:claude-opus-5-5").as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            r.effort_for("anthropic/claude-opus-5-5").as_deref(),
            Some("xhigh")
        );
        // By whole route, only on that route.
        assert_eq!(
            r.effort_for("claude:claude-sonnet-5-5").as_deref(),
            Some("medium")
        );
        assert_eq!(
            r.effort_for("claude-2:claude-sonnet-5-5").as_deref(),
            Some("high")
        );
        // A level no provider knows is dropped, not sent.
        r.model_effort
            .insert("deepseek-v4.1-flash".into(), "turbo".into());
        assert_eq!(r.effort_for("opencode-go:deepseek-v4.1-flash"), None);
    }

    #[test]
    fn env_vars_override_subagent_model_and_removed_styles_are_ignored() {
        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        write(
            &paths.settings(),
            "[routing]\nsubagent_model = \"from-file\"\n[token_saver]\nponytail = \"lite\"\ncaveman = \"lite\"\n",
        );
        let env = |k: &str| match k {
            "ZERITH_SUBAGENT_MODEL" => Some("from-env".to_string()),
            "ZERITH_PONYTAIL" => Some("ultra".to_string()),
            "ZERITH_CAVEMAN" => Some("wenyan".to_string()),
            _ => None,
        };
        let l = Settings::load_with_env(&paths, None, env);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(
            l.settings.routing.subagent_model.as_deref(),
            Some("from-env")
        );
        assert_eq!(l.settings.token_saver, TokenSaverSettings::default());

        let entries = l.entries();
        let src = |k: &str| entries.iter().find(|e| e.0 == k).map(|e| e.2.clone());
        assert_eq!(src("routing.subagent_model").as_deref(), Some("env"));
        assert_eq!(src("token_saver.rtk_enabled").as_deref(), Some("default"));
    }

    #[test]
    fn account_auth_defaults_to_api_key_and_round_trips_oauth() {
        let s: Settings = toml::from_str(
            r#"
[[accounts]]
id = "claude-assinatura"
provider = "anthropic"
auth = "oauth"
oauth_tool = "claude-code"
"#,
        )
        .unwrap();
        assert_eq!(s.accounts[0].auth, AuthMode::Oauth);
        assert_eq!(s.accounts[0].oauth_tool.as_deref(), Some("claude-code"));

        let plain: Settings = toml::from_str(
            r#"
[[accounts]]
id = "x"
provider = "openai"
"#,
        )
        .unwrap();
        assert_eq!(plain.accounts[0].auth, AuthMode::ApiKey);
        assert!(plain.accounts[0].oauth_tool.is_none());
    }

    /// An API-key account must serialize exactly as it did before `auth` existed.
    #[test]
    fn an_api_key_account_does_not_write_an_auth_field() {
        let acc = AccountEntry {
            id: "k".into(),
            provider: "openai".into(),
            ..Default::default()
        };
        let text = toml::to_string(&acc).unwrap();
        assert!(!text.contains("auth"));
        assert!(!text.contains("oauth_tool"));
        assert!(!text.contains("enabled_models"));
    }

    #[test]
    fn account_enabled_models_round_trip_toml_and_omit_when_empty() {
        let mut settings = Settings::default();
        settings.accounts.push(AccountEntry {
            id: "openrouter".into(),
            provider: "openrouter".into(),
            default_model: Some("anthropic/claude-sonnet-4.5".into()),
            enabled_models: vec![
                "anthropic/claude-sonnet-4.5".into(),
                "microsoft/microsoft-decision-1.1".into(),
            ],
            ..Default::default()
        });
        let text = toml::to_string(&settings).unwrap();
        assert!(text.contains("enabled_models"), "{text}");
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(
            back.accounts[0].enabled_models,
            vec![
                "anthropic/claude-sonnet-4.5".to_string(),
                "microsoft/microsoft-decision-1.1".to_string(),
            ]
        );
    }

    /// The default `[learning]` is not written, so old files stay byte-identical.
    #[test]
    fn learning_is_written_only_when_changed() {
        let text = toml::to_string(&Settings::default()).unwrap();
        assert!(!text.contains("learning"), "{text}");
        let mut s = Settings::default();
        s.learning.enabled = false;
        let text = toml::to_string(&s).unwrap();
        assert!(text.contains("[learning]\nenabled = false"), "{text}");
        let back: Settings = toml::from_str(&text).unwrap();
        assert!(!back.learning.enabled);
        assert!(toml::from_str::<Settings>("").unwrap().learning.enabled);
    }

    #[test]
    fn decision_model_defaults_empty_round_trips_toml_and_reads_env() {
        let def = Settings::default();
        assert_eq!(def.routing.decision_model, None);
        let serialized_def = toml::to_string(&def).unwrap();
        assert!(
            !serialized_def.contains("decision_model"),
            "{serialized_def}"
        );

        let mut configured = Settings::default();
        configured.routing.decision_model =
            Some("openrouter/microsoft/microsoft-decision-1.1".into());
        configured.routing.vision_model = Some("openrouter:google/gemini-2.5-flash".into());
        configured.routing.review_model = Some("anthropic:claude-opus-4-6".into());
        let text = toml::to_string(&configured).unwrap();
        assert!(
            text.contains("decision_model = \"openrouter/microsoft/microsoft-decision-1.1\""),
            "{text}"
        );
        assert!(
            text.contains("vision_model = \"openrouter:google/gemini-2.5-flash\""),
            "{text}"
        );
        assert!(
            text.contains("review_model = \"anthropic:claude-opus-4-6\""),
            "{text}"
        );
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(
            back.routing.decision_model.as_deref(),
            Some("openrouter/microsoft/microsoft-decision-1.1")
        );
        assert_eq!(
            back.routing.vision_model.as_deref(),
            Some("openrouter:google/gemini-2.5-flash")
        );
        assert_eq!(
            back.routing.review_model.as_deref(),
            Some("anthropic:claude-opus-4-6")
        );

        let dir = scratch();
        let paths = Paths::with_root(dir.path().join("data"));
        write(
            &paths.settings(),
            "[routing]\ndecision_model = \"from-file\"\n",
        );
        let env = |k: &str| match k {
            "ZERITH_DECISION_MODEL" => Some("openrouter/microsoft/microsoft-decision-1.1".into()),
            _ => None,
        };
        let loaded = Settings::load_with_env(&paths, None, env);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert_eq!(
            loaded.settings.routing.decision_model.as_deref(),
            Some("openrouter/microsoft/microsoft-decision-1.1")
        );
        let entries = loaded.entries();
        let src = entries
            .iter()
            .find(|e| e.0 == "routing.decision_model")
            .map(|e| e.2.as_str());
        assert_eq!(src, Some("env"));
    }

    #[test]
    fn config_set_changes_one_key_and_refuses_what_settings_would_not_load() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path());
        std::fs::write(
            paths.settings(),
            "[routing]
main_model = \"claude:x\"

[[accounts]]
id = \"a\"
provider = \"anthropic\"
enabled = true
",
        )
        .unwrap();
        // A number, a nested table created on the way, an array item.
        Settings::set_user_key(&paths, "context.comfort_tokens", Some("90000")).unwrap();
        let old =
            Settings::set_user_key(&paths, "routing.main_model", Some("openrouter:y")).unwrap();
        assert_eq!(
            old.and_then(|v| v.as_str().map(String::from)).as_deref(),
            Some("claude:x")
        );
        Settings::set_user_key(&paths, "accounts[0].enabled", Some("false")).unwrap();
        // A per-model effort, as Claude Code's modelSettings.
        Settings::set_user_key(
            &paths,
            "routing.model_effort.claude-opus-5-5",
            Some("xhigh"),
        )
        .unwrap();
        let st = Settings::load(&paths, None).settings;
        assert_eq!(
            st.routing.effort_for("claude:claude-opus-5-5").as_deref(),
            Some("xhigh")
        );
        assert_eq!(st.context.comfort_tokens, 90_000);
        assert_eq!(st.routing.main_model.as_deref(), Some("openrouter:y"));
        assert!(!st.accounts[0].enabled);
        // A typo, a wrong type, an index out of range: nothing is written.
        let before = std::fs::read_to_string(paths.settings()).unwrap();
        assert!(Settings::set_user_key(&paths, "contex.comfort_tokens", Some("1")).is_err());
        assert!(
            Settings::set_user_key(&paths, "context.comfort_tokens", Some("\"muito\"")).is_err()
        );
        assert!(Settings::set_user_key(&paths, "accounts[5].enabled", Some("true")).is_err());
        assert_eq!(std::fs::read_to_string(paths.settings()).unwrap(), before);
        // Unset goes back to the default.
        Settings::set_user_key(&paths, "context.comfort_tokens", None).unwrap();
        assert_eq!(
            Settings::load(&paths, None).settings.context.comfort_tokens,
            200_000
        );
        // A key at its default still answers; a typo does not.
        assert_eq!(
            Settings::default_value("context.comfort_tokens").as_deref(),
            Some("200000")
        );
        assert_eq!(Settings::default_value("contex.comfort_tokens"), None);
    }
}
