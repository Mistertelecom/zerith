// The whole window's contact with Rust. One wrapper per command, so a rename
// in the shell is a type error here instead of a runtime surprise.
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { Folder } from "./folders";

export type Theme = "dark" | "light" | "system";
export type Profile = "economy" | "balanced" | "performance";

export interface Session {
  id: string;
  title: string;
  source: string;
  source_id: string | null;
  source_profile: string | null;
  model: string | null;
  provider: string | null;
  created_at: number;
  updated_at: number;
  archived: boolean;
  /** The folder this conversation works in; null for old/CLI sessions. */
  workspace?: string | null;
}

export interface ProviderView {
  name: string;
  kind: string;
  protocol: string;
  base_url: string;
  default_model: string | null;
  known_models: string[];
  context_limit: number | null;
  timeout_ms: number;
  account_id: string | null;
  has_key: boolean;
  auth: string;
}

export interface AgentFileChange {
  path: string;
  kind: "created" | "modified" | "deleted";
  diff?: string | null;
}

export interface ChatMessage {
  id?: number;
  role: string;
  content: string;
  reasoning: string | null;
  tool_name: string | null;
  /** The stored `tool_calls` JSON, when the core sends it. */
  tool_calls?: unknown;
  subagent_activity?: {
    id: string;
    name?: string;
    model?: string;
    state?: string;
    summary?: string;
    changes: AgentFileChange[];
  }[];
  /** A compaction summary (stored as a user row): drawn as a folded note. */
  summary?: boolean;
}

export interface Boot {
  root: string;
  db: string;
  theme: Theme;
  profile: Profile;
  reduce_motion: boolean;
  sessions: Session[];
  providers: ProviderView[];
  memory_paused: boolean;
}

/** How a step ended: `task_plan` keeps failed and skipped ones as completed,
 * with the outcome at the start of the description. */
export function taskState(t: Pick<Todo, "status" | "description">): Todo["status"] | "failed" | "skipped" {
  if (t.status !== "completed") return t.status;
  if (t.description.startsWith("[failed]")) return "failed";
  return t.description.startsWith("[skipped]") ? "skipped" : "completed";
}

export interface Todo {
  id: number;
  session_id: string;
  subject: string;
  description: string;
  status: "pending" | "in_progress" | "completed";
  blocks: number[];
  blocked_by: number[];
  created_at: number;
  updated_at: number;
}

export interface QuestionOption {
  label: string;
  description: string;
}

export interface Question {
  question: string;
  header: string;
  options: QuestionOption[];
  multi_select: boolean;
}

/** One event of a running turn. Mirrors the Rust enum of the same name. */
export type TurnEvent =
  | { type: "delta"; text: string }
  | { type: "reasoning"; text: string }
  | { type: "step"; n: number }
  | { type: "toolCall"; id: string; name: string; args: string }
  | {
      type: "toolResult";
      id: string;
      name: string;
      ok: boolean;
      preview: string;
    }
  | { type: "toolProgress"; toolCallId?: string | null; tool: string; chunk: string }
  | { type: "steered"; text: string }
  | { type: "skillsLoaded"; names: string[] }
  | { type: "approval"; id: number; tool: string; summary: string; always?: string | null }
  | { type: "notice"; text: string }
  | {
      type: "usage";
      input: number;
      output: number;
      cacheRead?: number;
      cacheWrite?: number;
      ttftMs?: number;
      /** The turn's context window (account limit, else the model catalog). */
      window?: number;
    }
  | { type: "compacted"; before: number; after: number }
  | { type: "autoCompacted"; before: number; after: number }
  | { type: "tasks"; items: Todo[] }
  | {
      type: "subagent";
      id: string;
      name: string;
      state: string;
      summary: string;
      /** The model the child runs on (empty when unknown). */
      model: string;
    }
  | { type: "subagentChange"; id: string; change: AgentFileChange }
  | { type: "question"; id: number; questions: Question[] }
  | {
      type: "route";
      accountId: string;
      provider: string;
      model: string;
      attempts: number;
    }
  | { type: "saved"; tool: string; before: number; after: number }
  | {
      type: "done";
      stored: number | null;
      userMessageId?: number | null;
      text: string;
      promptTokens: number;
      completionTokens: number;
      cacheReadTokens?: number;
      cacheWriteTokens?: number;
      savedTokens: number;
      modelUsed: string | null;
    }
  | { type: "failed"; message: string }
  | { type: "modeChanged"; mode: string }
  /** `/goal`: `state` = start, continue, done, blocked, cancelled ou failed. */
  | { type: "goal"; state: string; text: string };

/** A provider preset: only the defaults that save typing. */
export interface Preset {
  kind: string;
  label: string;
  base_url: string;
  protocol: string;
  model_hint: string;
  needs_key: boolean;
}

export interface ProviderForm {
  name: string;
  base_url: string;
  protocol: string;
  model: string | null;
  timeout_ms: number;
  key: string | null;
}

export interface ProbeView {
  ok: boolean;
  status: number;
  latency_ms: number;
  models: string[];
  model_names?: Record<string, string>;
  detail: string;
}

export interface Account {
  id: string;
  provider: string;
  auth: string;
  oauth_tool: string | null;
  label: string | null;
  protocol: string | null;
  base_url: string | null;
  default_model: string | null;
  /** Curated whitelist of model IDs shown in Chat & Delegation (empty = provider defaults). */
  enabled_models?: string[];
  api_key_ref: string | null;
  priority: number;
  enabled: boolean;
  quota_tokens: number | null;
  quota_requests: number | null;
  window_hours: number;
}

export interface AccountForm {
  id: string;
  provider: string;
  priority: number;
  quota_tokens: number | null;
  window_hours: number;
  default_model: string | null;
  enabled: boolean;
  key: string | null;
  /** Catalogue connect only; omitted = keep what the account has. */
  label?: string | null;
  base_url?: string | null;
  protocol?: "openai" | "anthropic" | null;
  /** Optional whitelist of visible models; omitted = keep saved, [] = reset to defaults. */
  enabled_models?: string[];
}

export interface Routing {
  main_model?: string | null;
  subagent_model?: string | null;
  explore_model?: string | null;
  plan_model?: string | null;
  compact_model?: string | null;
  decision_model?: string | null;
  /** Asked when `decision_model` fails; empty = Jev 1.16 on OpenRouter. */
  decision_fallback_model?: string | null;
  vision_model?: string | null;
  review_model?: string | null;
  /** Effort of a turn that asks none; `model_effort` wins per model. */
  effort?: string | null;
  /** Effort per model id (or whole route), like Claude Code's modelSettings. */
  model_effort?: Record<string, string>;
  role_models?: Record<string, string>;
  /** With `subagent_model` set, a combo is a delegation profile the chat can pick. */
  combos?: {
    name: string;
    models: string[];
    subagent_model?: string | null;
    /** Network mode: `models[0]` judges and changes, `subagent_model` reads. */
    network?: boolean;
  }[];
}

export interface AccountStats {
  account_id: string;
  provider: string;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  saved_tokens: number;
  requests: number;
  rate_limits: number;
  cooldown_until: number;
  last_error: string | null;
  last_model: string | null;
  last_used_at: number | null;
}

export interface SessionUsageTotals {
  promptTokens: number;
  completionTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  savedTokens: number;
  savedRtkTokens: number;
  requests: number;
}

/** Custo em US$ pelos preços públicos do OpenRouter. `subscription` é o
 * equivalente na API do uso por assinatura (não cobrado). `priced` falso =
 * nenhum preço conhecido. */
export interface CostLine {
  key: string;
  billed: number;
  subscription: number;
  priced: boolean;
}

export interface CostView {
  billed: number;
  subscription: number;
  priced: boolean;
  unpriced: string[];
  by_model: CostLine[];
  by_day: CostLine[];
}

export interface UsageSummary {
  accounts: AccountStats[];
  models: {
    model: string;
    provider: string;
    role_kind: string;
    total_tokens: number;
    requests: number;
  }[];
  total_prompt_tokens: number;
  total_completion_tokens: number;
  total_cache_read_tokens?: number;
  total_cache_write_tokens?: number;
  total_saved_tokens: number;
  total_saved_rtk_tokens: number;
  total_requests: number;
  active_account: string | null;
  active_model: string | null;
}

export type FactKind =
  "preference" | "fact" | "decision" | "project" | "instruction" | "entity";

export interface AccessEndpoint {
  host: string;
  port?: number | null;
  transport?: string | null;
  user?: string | null;
  jump_host?: string | null;
  vpn?: string | null;
  legacy_ssh?: boolean | null;
  label?: string | null;
}

/** Ajustes > Inventário: um equipamento, sem segredo (só o nome da entrada do cofre). */
export interface DeviceRow {
  name: string;
  site: string | null;
  host: string;
  port: number;
  user: string;
  vendor: string;
  role: string;
  transport: string;
  jump_host: string | null;
  legacy_ssh: boolean;
  vpn: string | null;
  fallback_access?: AccessEndpoint[];
  tags: string[];
  description: string | null;
  secret_ref: string | null;
  /** null: nenhuma entrada do cofre nomeada. */
  secret_set: boolean | null;
  secret_inherited?: boolean;
  observed_hostname?: string | null;
  detected_os?: string | null;
  last_reachable?: boolean | null;
  last_seen_at?: number | null;
  last_rtt_ms?: number | null;
  last_detail?: string | null;
}

export interface ClientVpnStatus {
  vpn_name: string | null;
  state: "up" | "down" | "routed" | "unrouted" | "direct" | string;
  tunnel: string | null;
  routes: string[];
  routed_devices: number;
  total_ip_devices: number;
  profile_saved: boolean;
  summary: string;
}

/** O formulário de equipamento; a senha vai à parte, para o cofre. */
export interface DeviceForm {
  name: string;
  client: string | null;
  site: string | null;
  host: string;
  port: number | null;
  user: string;
  vendor: string;
  role: string;
  transport: string;
  jump_host: string | null;
  legacy_ssh: boolean;
  fallback_access?: AccessEndpoint[];
  tags: string[];
  description: string | null;
  /** [cliente, nome] antigos quando o formulário renomeia. */
  previous: [string | null, string] | null;
}

export interface GitFileRow {
  path: string;
  status: string;
}

export interface GitStatusView {
  branch: string;
  ahead: number;
  behind: number;
  staged: GitFileRow[];
  unstaged: GitFileRow[];
  untracked: GitFileRow[];
}

export interface CheckpointItem {
  turn: number;
  createdAt: number;
  files: number;
  messagesAfter: number;
  codeRestored: boolean;
  preview: string;
}

export interface ClientGroup {
  client: string | null;
  default_user?: string | null;
  default_jump_host?: string | null;
  default_vpn?: string | null;
  default_secret_ref?: string | null;
  default_secret_set?: boolean;
  vpn_status?: ClientVpnStatus | null;
  devices: DeviceRow[];
}

export interface ClientVpnEntry {
  client: string | null;
  vpn_status: ClientVpnStatus;
}

export interface ZabbixPreset {
  workflow_name: string;
  url: string;
  token_secret: string | null;
  auth_mode: string;
  insecure_tls: boolean;
}

export interface DeviceProbeResult {
  client: string | null;
  name: string;
  host: string;
  port: number;
  reachable: boolean | null;
  rtt_ms: number | null;
  banner: string | null;
  detail: string;
}

export interface LiveSnmpStatus {
  active: boolean;
  community_source: string;
  needs_setup: boolean;
  note: string;
}

export interface LiveSystemInfo {
  hostname: string | null;
  os: string | null;
  uptime: string | null;
  cpu_pct: number | null;
  mem_pct: number | null;
}

export interface LiveInternetCheck {
  reachable: boolean | null;
  target: string;
  avg_rtt_ms: number | null;
  min_rtt_ms: number | null;
  max_rtt_ms: number | null;
  loss_pct: number | null;
  source: string;
  note: string | null;
}

export interface LiveUplink {
  name: string;
  description: string | null;
  oper_up: boolean;
  admin_up: boolean;
  is_default_route: boolean;
  gateway: string | null;
  ip: string | null;
  speed_mbps: number | null;
  rx_mbps: number | null;
  tx_mbps: number | null;
  errors: number;
  reason: string;
}

export interface LiveInterface {
  name: string;
  description: string | null;
  admin_up: boolean;
  oper_up: boolean;
  ip: string | null;
  speed_mbps: number | null;
  rx_mbps: number | null;
  tx_mbps: number | null;
  errors: number;
  is_uplink: boolean;
}

export interface LiveBgpPeer {
  ip: string;
  remote_as: number | null;
  state: string;
  established: boolean;
  prefixes_received: number | null;
  uptime: string | null;
  description: string | null;
}

export interface LiveBgpSummary {
  local_as: number | null;
  total_peers: number;
  established_peers: number;
  total_prefixes_received: number;
  peers: LiveBgpPeer[];
}

export interface LiveAlert {
  severity: "danger" | "warn" | "ok" | string;
  title: string;
  detail: string;
}

export interface LiveOptic {
  interface: string;
  rx_dbm: number | null;
  tx_dbm: number | null;
  temp_c: number | null;
  status: "ok" | "warn" | "danger" | "unknown" | string;
  note: string | null;
}

export interface LiveNeighbor {
  local_interface: string;
  remote_name: string;
  remote_interface: string | null;
  ip: string | null;
  platform: string | null;
  inferred_vendor: string | null;
  protocol: string;
}

export interface DeviceLogsResult {
  device_name: string;
  host: string;
  vendor: string;
  collected_ms: number;
  lines: string[];
  raw_excerpt: string;
  severity: "ok" | "warn" | "danger" | string;
  highlights: string[];
  ai_summary: string | null;
  ai_model: string | null;
  ai_error: string | null;
}

export interface DevicePppoeResult {
  device_name: string;
  host: string;
  vendor: string;
  collected_ms: number;
  active_sessions: number | null;
  details: string[];
  raw_excerpt: string;
}

export interface TracerouteHop {
  hop: number;
  ip: string | null;
  rtt_ms: number | null;
  raw: string;
}

export interface DeviceTracerouteResult {
  device_name: string;
  host: string;
  vendor: string;
  target: string;
  collected_ms: number;
  hops: TracerouteHop[];
  raw_output: string;
}

export interface DeviceBackupResult {
  device_name: string;
  host: string;
  saved_path: string;
  history_path: string;
  bytes: number;
  line_count: number;
  had_previous: boolean;
  changed: boolean;
  diff_text: string;
  collected_ms: number;
}

export interface DeviceBackupDiffResult {
  device_name: string;
  host: string;
  previous_path: string;
  previous_modified_unix: number | null;
  changed: boolean;
  added_lines: number;
  removed_lines: number;
  diff_text: string;
  collected_ms: number;
}

export interface BackupSnapshotInfo {
  filename: string;
  full_path: string;
  modified_unix: number;
  bytes: number;
  line_count: number;
  is_latest: boolean;
}

export interface DeviceBackupOverview {
  client: string | null;
  name: string;
  host: string;
  port: number;
  vendor: string;
  role: string;
  backup_dir: string;
  latest_path: string | null;
  has_backup: boolean;
  outdated: boolean;
  latest_modified_unix: number | null;
  latest_bytes: number;
  latest_lines: number;
  snapshot_count: number;
  total_bytes: number;
  snapshots: BackupSnapshotInfo[];
}

export interface ClientBackupsGroup {
  client: string | null;
  display_name: string;
  client_dir: string;
  total_devices: number;
  backed_up_devices: number;
  outdated_devices: number;
  total_snapshots: number;
  total_bytes: number;
  latest_modified_unix: number | null;
  devices: DeviceBackupOverview[];
}

export interface OrphanBackupEntry {
  client_folder: string;
  device_folder: string;
  backup_dir: string;
  latest_path: string | null;
  latest_modified_unix: number | null;
  snapshot_count: number;
  total_bytes: number;
  snapshots: BackupSnapshotInfo[];
}

export interface BackupsOverview {
  configured_root: string;
  resolved_root: string;
  is_custom_dir: boolean;
  is_linked: boolean;
  total_devices: number;
  backed_up_devices: number;
  outdated_devices: number;
  total_snapshots: number;
  total_bytes: number;
  latest_backup_unix: number | null;
  clients: ClientBackupsGroup[];
  unmatched: OrphanBackupEntry[];
}

export interface BackupFileContent {
  filename: string;
  path: string;
  bytes: number;
  line_count: number;
  modified_unix: number | null;
  truncated: boolean;
  content: string;
}

export interface BackupFilesDiff {
  older_name: string;
  newer_name: string;
  changed: boolean;
  added_lines: number;
  removed_lines: number;
  diff_text: string;
}

export interface DeviceNeighborsResult {
  device_name: string;
  host: string;
  vendor: string;
  collected_ms: number;
  neighbors: LiveNeighbor[];
  raw_excerpt: string;
}

export interface PathProbeResult {
  index: number;
  is_primary: boolean;
  label: string;
  host: string;
  port: number;
  transport: string;
  jump_host: string | null;
  reachable: boolean | null;
  rtt_ms: number | null;
  detail: string;
}

export interface FleetDeviceSnapshot {
  name: string;
  host: string;
  port: number;
  vendor: string;
  role: string;
  reachable: boolean;
  rtt_ms: number | null;
  active_path: string | null;
  detected_os: string | null;
  uptime: string | null;
  cpu_pct: number | null;
  mem_pct: number | null;
  up_interfaces: number;
  total_interfaces: number;
  alerts: string[];
}

export interface ClientFleetCheck {
  client: string | null;
  total: number;
  online: number;
  elapsed_ms: number;
  snapshots: FleetDeviceSnapshot[];
}

export interface NetEventRow {
  ts_ms: number;
  kind: string;
  source: string;
  severity: string;
  summary: string;
  raw: string;
  alert: boolean;
}

export interface SemanticStatusRow {
  enabled: boolean;
  embedder_cached: boolean;
  reranker_cached: boolean;
  cache_dir: string;
  total_active_facts: number;
  indexed_facts: number;
  model: string | null;
  vec_version: string | null;
}

export interface SemanticInitResult {
  indexed_now: number;
  status: SemanticStatusRow;
}

export interface DeviceLiveSummary {
  device_name: string;
  client: string | null;
  host: string;
  vendor: string;
  role: string;
  collected_ms: number;
  source: string;
  snmp: LiveSnmpStatus;
  system: LiveSystemInfo;
  internet: LiveInternetCheck;
  uplinks: LiveUplink[];
  interfaces: LiveInterface[];
  total_interfaces: number;
  up_interfaces: number;
  optics: LiveOptic[];
  bgp: LiveBgpSummary | null;
  alerts: LiveAlert[];
  warnings: string[];
}

export interface ImportSummary {
  added: number;
  updated: number;
  skipped: number;
  errors: string[];
}

export interface Fact {
  id: number;
  scope: string;
  kind: FactKind;
  text: string;
  source: string | null;
  session_id: string | null;
  confidence: "confirmed" | "inferred";
  created_at: number;
  updated_at: number;
  superseded_by: number | null;
}

export interface Finding {
  severity: "note" | "warn" | "high";
  message: string;
}

export interface InstalledSkill {
  name: string;
  description: string;
  license: string;
  source: string;
  status: "enabled" | "disabled";
  dir: string;
  installed_at: number;
  previous_dir: string | null;
  /** Requests it helped, and ones its own text got wrong. */
  worked?: number;
  failed?: number;
  /** Why Zerith turned it off by itself. */
  retired?: string | null;
  /** Skills this one was written from, and the one that took its place. */
  merged_from?: string[];
  merged_into?: string | null;
}

/** A saved script, as `zerith_runtime::routines` describes it. */
export interface RoutineView {
  name: string;
  description: string;
  params: { name: string; optional: boolean }[];
  code: string;
  path: string;
  /** Unix ms; 0 when the file system would not say. */
  updatedAt: number;
}

export interface SkillView {
  installed: InstalledSkill;
  findings: Finding[];
  scripts: string[];
  inventory: [string, number][];
  body: string;
}

export interface CatalogueEntry {
  repo: string;
  description: string;
  stars: number;
  forks: number;
  updated_at: string;
  license: string;
  url: string;
  note: string;
}

export interface Catalogue {
  fetched_at: number;
  entries: CatalogueEntry[];
}

export interface RemoteSkill {
  /** Folder inside the repository; "" when SKILL.md sits at the root. */
  path: string;
  name: string;
  description: string;
}

export interface RemoteRepo {
  repo: string;
  branch: string;
  fetched_at: number;
  skills: RemoteSkill[];
}

/** A skill folder in the Hermes home (`skills/<categoria>/<nome>`). */
export interface HermesSkill {
  name: string;
  category: string;
  description: string;
  installed: boolean;
  error: string | null;
}

/** What an import from Hermes did, by name. */
export interface SetupImport {
  imported: string[];
  existed: string[];
  failed: string[];
}

/** A configured MCP server. Env/headers come back as keys only (values may be secrets). */
export interface McpServer {
  name: string;
  transport: "stdio" | "http";
  target: string;
  enabled: boolean;
  approved: boolean;
  project: boolean;
  envKeys: string[];
  headerKeys: string[];
  /** `auth = "oauth"`: needs "Entrar" before it works. */
  oauth: boolean;
  /** OAuth tokens are in the vault. */
  connected: boolean;
}

export interface HermesMcp {
  name: string;
  transport: "stdio" | "http";
  target: string;
  status: "importavel" | "nao-encontrado" | "oauth" | "existe" | "invalido";
  enabled: boolean;
  envKeys: string[];
}

export interface PluginView {
  name: string;
  version: string;
  description: string;
  capabilities: string[];
  trusted: boolean;
  enabled: boolean;
  skills: number;
  agents: number;
  /** MCP servers, hooks or a process: off until reviewed. */
  runsCode: boolean;
}

/** One plugin a marketplace offers. */
export interface PluginOffer {
  market: string;
  name: string;
  description: string;
  version: string;
  category: string;
  homepage: string;
}

export interface PluginsView {
  installed: PluginView[];
  offers: PluginOffer[];
  markets: { name: string; source: string }[];
}

export type PluginAction =
  | "install"
  | "update"
  | "enable"
  | "disable"
  | "trust"
  | "untrust"
  | "remove"
  | "market-add"
  | "market-remove";

export interface SaverView {
  rtkEnabled: boolean;
}

export interface SaverPatch {
  rtkEnabled?: boolean;
}

/** billion-context: whether it is on and what the local proxy is doing. */
export interface LongContextView {
  enabled: boolean;
  state: "off" | "missing" | "starting" | "running" | "failed";
  detail: string;
  log: string;
}

export interface StorageView {
  root: string;
  dbPath: string;
  dbBytes: number;
  sessions: number;
  messages: number;
  backupDir: string;
}

export interface ProfileView {
  name: string;
  maxSubagents: number;
  historyWindow: number;
}

export interface Prefs {
  theme: string;
  profile: string;
  reduce_motion: boolean;
}

export interface ParamView {
  name: string;
  kind: string;
  options: string[];
  min: number | null;
  max: number | null;
}

export interface MediaModel {
  id: string;
  name: string;
  description: string;
  priceHint: string;
  /** Unix seconds; the list comes newest first. */
  created: number;
  /** Published in the last 30 days. */
  isNew: boolean;
  params: ParamView[];
  maxReferences: number;
  frameImages: string[];
}

export interface MediaPage {
  total: number;
  models: MediaModel[];
}

export interface MediaKey {
  source: string | null;
  label: string;
  usageUsd: number | null;
  limitUsd: number | null;
}

export interface MediaSlot {
  image: string;
  imageParams: Record<string, unknown>;
  video: string;
  videoParams: Record<string, unknown>;
  outputDir: string;
}

export interface MediaFile {
  path: string;
  mediaType: string;
  bytes: number;
  costUsd: number | null;
}

export interface AgentView {
  name: string;
  description: string;
  model: string | null;
  instructions: string;
  path: string;
  layer: string;
  tools: string[] | null;
  disallowedTools: string[];
  permissionMode: string | null;
  maxTurns: number | null;
  skills: string[];
  isolation: string;
  background: boolean;
  createdByAi: boolean;
  disabled: boolean;
  icon?: string | null;
  quickPrompts?: string[];
}

export interface AgentForm {
  name: string;
  description: string;
  instructions: string;
  tools: string;
  model: string;
  icon?: string;
  quickPrompts?: string[];
}

export interface SessionRow {
  id: string;
  title: string;
  source: string;
  model: string | null;
  provider: string | null;
  createdAt: number;
  updatedAt: number;
  archived: boolean;
}

export interface ImportSession {
  id: string;
  title: string;
  model: string | null;
  createdAt: number;
  updatedAt: number;
  messageCount: number;
  archived: boolean;
}

export interface SourceView {
  path: string;
  profile: string;
  sessions: ImportSession[];
  totalMessages: number;
  minDate: number | null;
  maxDate: number | null;
}

export interface ReportView {
  sessionsSeen: number;
  sessionsImported: number;
  sessionsSkipped: number;
  sessionsResumed: number;
  messagesImported: number;
  messagesSkipped: number;
  failed: string[];
}

/** Uma linha do plano de migração (`zerith_importers::plan::ImportItem`). */
export interface MigrationItem {
  kind: string;
  source: string;
  dest: string;
  status: "imported" | "skipped" | "conflict" | "archived" | "error";
  reason: string;
}

/** Plano (dry-run) ou relatório da migração do Hermes. Nunca traz valores de segredo. */
export interface MigrationPlan {
  origin: string;
  source_root: string;
  dry_run: boolean;
  items: MigrationItem[];
  stripped_secrets: string[];
  backup_dir: string | null;
  report_dir: string | null;
}

export interface MigrationOpts {
  kinds?: string[] | null;
  migrateSecrets?: boolean;
  overwrite?: boolean;
  onlyPinnedVisible?: boolean;
  customizedSkills?: boolean;
}

/** Plano da curadoria da memória: fundir quase duplicatas, arquivar sem uso. */
export interface MemoryPage {
  id: number;
  scope: string;
  slug: string;
  title: string;
  source_query: string;
  content: string;
  updated_at: number;
  last_fact_id: number;
  dirty: boolean;
}

export interface CuratePlan {
  merges: { keep: number; text: string; drop: [number, string][] }[];
  archives: { id: number; text: string; idle_days: number }[];
}

/** Resposta de `/btw` (comando `btw_ask`). */
export interface BtwAnswer {
  text: string;
  model: string;
  prompt_tokens: number;
  completion_tokens: number;
  cache_read_tokens: number;
}

export const api = {
  boot: () => invoke<Boot>("boot"),
  listSessions: (limit = 200) => invoke<Session[]>("list_sessions", { limit }),
  createSession: (title: string, workspace?: string | null) =>
    invoke<Session>("create_session", { title, workspace: workspace ?? null }),
  setSessionWorkspace: (id: string, workspace: string) =>
    invoke<void>("set_session_workspace", { id, workspace }),
  /** Folders used before, newest first; the first is a new chat's default. */
  recentWorkspaces: () => invoke<string[]>("recent_workspaces"),
  /** The OS folder picker; null when cancelled. */
  pickFolder: (start?: string | null) =>
    invoke<string | null>("pick_folder", { start: start ?? null }),
  revealWorkspace: (path: string) => invoke<void>("reveal_workspace", { path }),
  sessionMessages: (id: string, limit = 400) =>
    invoke<ChatMessage[]>("session_messages", { id, limit }),
  /** The conversation's checklist, for when it is opened again. */
  sessionTodos: (id: string) => invoke<Todo[]>("session_todos", { id }),
  /** Resume em segundo plano uma conversa importada ao abri-la. */
  sessionWarm: (sessionId: string, model: string) =>
    void invoke<void>("session_warm", { sessionId, model }).catch(() => undefined),
  sessionUsage: (sessionId: string) =>
    invoke<SessionUsageTotals>("session_usage", { sessionId }),
  /** A copy up to `uptoMessageId` (all when null), same folder. */
  forkSession: (sessionId: string, uptoMessageId: number | null, title: string) =>
    invoke<Session>("session_fork", { sessionId, uptoMessageId, title }),
  setArchived: (id: string, archived: boolean) =>
    invoke<void>("set_archived", { id, archived }),
  renameSession: (id: string, title: string) =>
    invoke<void>("rename_session", { id, title }),
  deleteSession: (id: string) => invoke<void>("delete_session", { id }),
  pinnedSessions: () => invoke<string[]>("pinned_sessions"),
  setSessionPinned: (id: string, pinned: boolean) =>
    invoke<string[]>("set_session_pinned", { id, pinned }),
  sessionFolders: () => invoke<Folder[]>("session_folders"),
  saveSessionFolders: (folders: Folder[]) =>
    invoke<Folder[]>("save_session_folders", { folders }),
  exportSession: (id: string) => invoke<string>("export_session", { id }),
  savePrefs: (patch: {
    theme?: Theme;
    profile?: Profile;
    reduce_motion?: boolean;
  }) => invoke<Theme>("save_prefs", { patch }),
  providers: () => invoke<ProviderView[]>("providers"),
  memoryPaused: () => invoke<boolean>("memory_paused"),
  setMemoryPaused: (paused: boolean) =>
    invoke<void>("set_memory_paused", { paused }),
  searchSessions: (query: string) =>
    invoke<string[]>("search_sessions", { query }),
  revealRoot: () => invoke<void>("reveal_root"),
  presets: () => invoke<Preset[]>("presets"),
  providerSave: (form: ProviderForm) =>
    invoke<ProviderView>("provider_save", { form }),
  providerTest: (form: ProviderForm) =>
    invoke<ProbeView>("provider_test", { form }),
  accounts: () => invoke<Account[]>("accounts"),
  accountSave: (form: AccountForm) =>
    invoke<Account[]>("account_save", { form }),
  accountTest: (form: AccountForm) =>
    invoke<ProbeView>("account_test", { form }),
  accountDelete: (id: string) => invoke<Account[]>("account_delete", { id }),
  oauthLogin: (tool: string, account: string) =>
    invoke<string>("oauth_login", { tool, account }),
  oauthCode: (code: string) => invoke<boolean>("oauth_code", { code }),
  accountQuota: (account: string) =>
    invoke<Quota>("account_quota", { account }),
  accountModels: (account: string) =>
    invoke<{ id: string; name: string }[]>("account_models", { account }),
  oauthImport9router: (tool: string, account: string) =>
    invoke<string>("oauth_import_9router", { tool, account }),
  oauthImportPasted: (tool: string, account: string, raw: string) =>
    invoke<string>("oauth_import_pasted", { tool, account, raw }),
  oauthImport: (tool: string, account: string) =>
    invoke<string>("oauth_import", { tool, account }),
  oauthStatus: (account: string) =>
    invoke<{ tool: string; minutes: number } | null>("oauth_status", {
      account,
    }),
  routing: () => invoke<Routing>("routing"),
  routingSave: (routing: Routing) =>
    invoke<Routing>("routing_save", { routing }),
  usage: (hours = 5) => invoke<UsageSummary>("usage", { hours }),
  /** Sem `sessionId`: o período de `hours` horas (0 = tudo). */
  usageCost: (sessionId: string | null, hours = 0) =>
    invoke<CostView>("usage_cost", { sessionId, hours }),
  clearCooldown: (accountId: string) =>
    invoke<void>("clear_cooldown", { accountId }),
  inventoryList: () => invoke<ClientGroup[]>("inventory_list"),
  inventoryVpnStatus: (force = false) =>
    invoke<ClientVpnEntry[]>("inventory_vpn_status", { force }),
  /** Grava a senha na entrada do cofre que o próprio equipamento indica; "" apaga. */
  inventorySetPassword: (client: string | null, name: string, password: string) =>
    invoke<void>("inventory_set_password", { client, name, password }),
  inventorySetClientDefaults: (
    client: string,
    user: string | null,
    jumpHost: string | null,
    vpn: string | null,
    password: string | null,
  ) =>
    invoke<void>("inventory_set_client_defaults", {
      client,
      user,
      jumpHost,
      vpn,
      password,
    }),
  inventorySave: (device: DeviceForm) => invoke<void>("inventory_save", { device }),
  inventoryRemove: (client: string | null, name: string) =>
    invoke<boolean>("inventory_remove", { client, name }),
  inventoryTest: (client: string | null, name: string | null) =>
    invoke<DeviceProbeResult[]>("inventory_test", { client, name }),
  inventoryImportSshConfig: () =>
    invoke<DeviceForm[]>("inventory_import_ssh_config"),
  inventoryZabbixPresets: () =>
    invoke<ZabbixPreset[]>("inventory_zabbix_presets"),
  inventoryImportZabbix: (params: {
    url: string;
    token: string | null;
    tokenSecret: string | null;
    saveSecretName: string | null;
    authMode: string | null;
    insecureTls: boolean;
    groupFilter: string | null;
  }) => invoke<DeviceForm[]>("inventory_import_zabbix", params),
  inventoryImportBatch: (devices: DeviceForm[], overwrite: boolean) =>
    invoke<ImportSummary>("inventory_import_batch", { devices, overwrite }),
  inventoryOpenTerminal: (client: string | null, name: string) =>
    invoke<string>("inventory_open_terminal", { client, name }),
  inventoryLiveSummary: (client: string | null, name: string) =>
    invoke<DeviceLiveSummary>("inventory_live_summary", { client, name }),
  inventoryDeviceLogs: (client: string | null, name: string, withAi = true) =>
    invoke<DeviceLogsResult>("inventory_device_logs", { client, name, withAi }),
  inventoryDevicePppoe: (client: string | null, name: string) =>
    invoke<DevicePppoeResult>("inventory_device_pppoe", { client, name }),
  inventoryDeviceTraceroute: (client: string | null, name: string, target: string) =>
    invoke<DeviceTracerouteResult>("inventory_device_traceroute", { client, name, target }),
  inventoryDeviceNeighbors: (client: string | null, name: string) =>
    invoke<DeviceNeighborsResult>("inventory_device_neighbors", { client, name }),
  inventoryDeviceBackup: (client: string | null, name: string) =>
    invoke<DeviceBackupResult>("inventory_device_backup", { client, name }),
  inventoryDeviceDiff: (client: string | null, name: string) =>
    invoke<DeviceBackupDiffResult>("inventory_device_diff", { client, name }),
  inventoryBackupsOverview: () => invoke<BackupsOverview>("inventory_backups_overview"),
  inventoryBackupSetDir: (dir: string | null) =>
    invoke<BackupsOverview>("inventory_backup_set_dir", { dir }),
  inventoryBackupReveal: (path?: string | null) =>
    invoke<void>("inventory_backup_reveal", { path: path ?? null }),
  inventoryBackupRead: (path: string) =>
    invoke<BackupFileContent>("inventory_backup_read", { path }),
  inventoryBackupCompare: (olderPath: string, newerPath: string, vendor?: string | null) =>
    invoke<BackupFilesDiff>("inventory_backup_compare", {
      olderPath,
      newerPath,
      vendor: vendor ?? null,
    }),
  inventoryProbePaths: (client: string | null, name: string) =>
    invoke<PathProbeResult[]>("inventory_probe_paths", { client, name }),
  inventoryPromoteFallback: (client: string | null, name: string, fallbackIndex: number) =>
    invoke<void>("inventory_promote_fallback", { client, name, fallbackIndex }),
  inventoryClientFleetCheck: (client: string | null) =>
    invoke<ClientFleetCheck>("inventory_client_fleet_check", { client }),
  inventoryNetEvents: (limit?: number, alertsOnly?: boolean) =>
    invoke<NetEventRow[]>("inventory_net_events", {
      limit: limit ?? null,
      alertsOnly: alertsOnly ?? null,
    }),
  memorySemanticStatus: () => invoke<SemanticStatusRow>("memory_semantic_status"),
  memorySemanticInit: () => invoke<SemanticInitResult>("memory_semantic_init"),
  memoryFacts: () => invoke<Fact[]>("memory_facts"),
  memorySearch: (query: string) => invoke<number[]>("memory_search", { query }),
  memoryUpdate: (id: number, text: string) =>
    invoke<void>("memory_update", { id, text }),
  memoryForget: (id: number) => invoke<void>("memory_forget", { id }),
  memoryAdd: (kind: FactKind, text: string) =>
    invoke<Fact>("memory_add", { kind, text }),
  memoryImportHermes: () => invoke<number>("memory_import_hermes"),
  /** Curadoria: o plano (nada muda) e a aplicação do plano confirmado. */
  memoryCuratePlan: () => invoke<CuratePlan>("memory_curate_plan"),
  memoryCurateApply: (plan: CuratePlan) =>
    invoke<{ merged: number; archived: number }>("memory_curate_apply", { plan }),
  memoryPages: () => invoke<MemoryPage[]>("memory_pages"),
  memoryPageSave: (
    scope: string,
    slug: string,
    title: string,
    sourceQuery: string,
    content: string,
  ) =>
    invoke<MemoryPage>("memory_page_save", {
      scope,
      slug,
      title,
      sourceQuery,
      content,
    }),
  memoryPageRefresh: (
    scope: string,
    slug: string,
    title: string,
    sourceQuery: string,
  ) =>
    invoke<MemoryPage>("memory_page_refresh", {
      scope,
      slug,
      title,
      sourceQuery,
    }),
  memoryPageDelete: (id: number) => invoke<void>("memory_page_delete", { id }),
  skillsList: () => invoke<SkillView[]>("skills_list"),
  routinesList: () => invoke<RoutineView[]>("routines_list"),
  routineRemove: (name: string) => invoke<RoutineView[]>("routine_remove", { name }),
  slashSkills: () => invoke<[string, string][]>("slash_skills"),
  skillsCatalog: (force = false) =>
    invoke<Catalogue>("skills_catalog", { force }),
  skillsPlugins: () => invoke<PluginsView>("skills_plugins"),
  pluginAction: (action: PluginAction, target: string) =>
    invoke<PluginsView>("plugin_action", { action, target }),
  skillInstall: (from: string) =>
    invoke<SkillView[]>("skill_install", { from }),
  skillToggle: (name: string, enabled: boolean) =>
    invoke<SkillView[]>("skill_toggle", { name, enabled }),
  skillRemove: (name: string) => invoke<SkillView[]>("skill_remove", { name }),
  skillsRemote: (repo: string, force = false) =>
    invoke<RemoteRepo>("skills_remote", { repo, force }),
  skillInstallRemote: (repo: string, branch: string, path: string) =>
    invoke<SkillView[]>("skill_install_remote", { repo, branch, path }),
  hermesSkills: () => invoke<HermesSkill[]>("hermes_skills"),
  hermesSkillsImport: (names: string[]) =>
    invoke<SetupImport & { skills: SkillView[] }>("hermes_skills_import", { names }),
  mcpList: () => invoke<McpServer[]>("mcp_list"),
  mcpAdd: (form: { name: string; command: string; url: string; env: string; headers: string }) =>
    invoke<McpServer[]>("mcp_add", form),
  mcpRemove: (name: string) => invoke<McpServer[]>("mcp_remove", { name }),
  mcpToggle: (name: string, enabled: boolean) => invoke<McpServer[]>("mcp_toggle", { name, enabled }),
  mcpApprove: (name: string) => invoke<McpServer[]>("mcp_approve", { name }),
  mcpTest: (name: string) => invoke<{ name: string; description: string }[]>("mcp_test", { name }),
  mcpHermesPreview: () => invoke<HermesMcp[]>("mcp_hermes_preview"),
  mcpHermesImport: (names: string[]) => invoke<SetupImport>("mcp_hermes_import", { names }),
  mcpOauthLogin: (name: string) => invoke<McpServer[]>("mcp_oauth_login", { name }),
  mcpOauthStatus: (name: string) =>
    invoke<{ connected: boolean; expiresAt: number | null }>("mcp_oauth_status", { name }),
  mcpOauthLogout: (name: string) => invoke<McpServer[]>("mcp_oauth_logout", { name }),
  workspaceFiles: (root?: string, query?: string) =>
    invoke<string[]>("workspace_files", { root: root ?? null, query: query ?? null }),
  /** A local image from the transcript (`![](C:/x.png)`) as a data URL. */
  readImage: (path: string) => invoke<string>("read_image", { path }),
  attachDroppedPath: (path: string) =>
    invoke<{ path: string; data_url: string | null }>("attach_dropped_path", {
      path,
    }),
  openImage: (path: string) => invoke<void>("open_image", { path }),
  /** An http(s)/mailto link, in the system browser (the webview opens none). */
  openUrl: (url: string) => invoke<void>("open_url", { url }),
  gitBranch: (path: string) => invoke<string | null>("git_branch", { path }),
  gitStatus: (path: string) => invoke<GitStatusView>("git_status", { path }),
  gitFileDiff: (path: string, file: string, staged: boolean) =>
    invoke<string>("git_file_diff", { path, file, staged }),
  gitStage: (path: string, files: string[], unstage: boolean) =>
    invoke<void>("git_stage", { path, files, unstage }),
  gitDiscard: (path: string, file: string, untracked: boolean) =>
    invoke<void>("git_discard", { path, file, untracked }),
  gitCommit: (path: string, message: string) =>
    invoke<string>("git_commit", { path, message }),
  openInEditor: (path: string, sessionId?: string | null, line?: number) =>
    invoke<void>("open_in_editor", { path, sessionId: sessionId ?? null, line: line ?? null }),
  /** An attached image (data URL) saved under `<root>/attachments`; returns its path. */
  saveAttachment: (data: string) => invoke<string>("save_attachment", { data }),
  /** Any attached file (video, config, log, PDF, archive) saved under `<root>/attachments`; returns its path. */
  saveFileAttachment: (name: string, data: string) =>
    invoke<string>("save_file_attachment", { name, data }),
  checkpoints: (sessionId: string) =>
    invoke<number[]>("checkpoints", { sessionId }),
  checkpointsDetail: (sessionId: string) =>
    invoke<CheckpointItem[]>("checkpoints_detail", { sessionId }),
  rewind: (sessionId: string) =>
    invoke<{ turn: number; text: string }>("rewind", { sessionId }),
  rewindTo: (sessionId: string, turn: number, mode: "code" | "both" | "conversation") =>
    invoke<{ turn: number; text: string }>("rewind_to", { sessionId, turn, mode }),
  compact: (sessionId: string, model: string) =>
    invoke<number>("compact", { sessionId, model }),
  tokenSaver: () => invoke<SaverView>("token_saver"),
  setTokenSaver: (patch: SaverPatch) =>
    invoke<SaverView>("set_token_saver", { patch }),
  longContext: () => invoke<LongContextView>("long_context"),
  setLongContext: (enabled: boolean) =>
    invoke<LongContextView>("set_long_context", { enabled }),
  installBillionContext: () =>
    invoke<LongContextView>("install_billion_context"),
  storage: () => invoke<StorageView>("storage"),
  backup: () => invoke<string>("backup"),
  profileLimits: () => invoke<ProfileView[]>("profile_limits"),
  mediaModels: (kind: string, query = "", offset = 0, limit = 200) =>
    invoke<MediaPage>("media_models", { kind, query, offset, limit }),
  mediaKey: (check = false) => invoke<MediaKey>("media_key", { check }),
  mediaSaveKey: (key: string) => invoke<void>("media_save_key", { key }),
  mediaSettings: () => invoke<MediaSlot>("media_settings"),
  mediaSaveSlot: (edit: {
    kind: string;
    model: string;
    params: Record<string, unknown>;
  }) => invoke<void>("media_save_slot", { edit }),
  mediaGenerate: (req: {
    kind: string;
    model: string;
    prompt: string;
    params?: Record<string, unknown>;
    references?: string[];
    firstFrame?: string | null;
    lastFrame?: string | null;
  }) => invoke<MediaFile[]>("media_generate", { req }),
  mediaOpen: (path: string) => invoke<void>("media_open", { path }),
  mediaOpenDir: () => invoke<void>("media_open_dir"),
  agentsList: () => invoke<AgentView[]>("agents_list"),
  agentCreate: (form: AgentForm) =>
    invoke<AgentView[]>("agent_create", { form }),
  agentSave: (form: AgentForm) =>
    invoke<AgentView[]>("agent_save", { form }),
  agentDelete: (name: string) =>
    invoke<AgentView[]>("agent_delete", { name }),
  agentToggle: (name: string, disabled: boolean) =>
    invoke<AgentView[]>("agent_toggle", { name, disabled }),
  agentReveal: () => invoke<void>("agent_reveal"),
  sessionsHistory: (includeArchived = false) =>
    invoke<SessionRow[]>("sessions_history", { includeArchived }),
  hermesDetect: () => invoke<SourceView[]>("hermes_detect"),
  hermesPreview: (path: string) =>
    invoke<SourceView>("hermes_preview", { path }),
  hermesImport: (
    path: string,
    includeArchived = true,
    onlyIds: string[] | null = null,
  ) => invoke<ReportView>("hermes_import", { path, includeArchived, onlyIds }),
  migrationOffer: () => invoke<boolean>("migration_offer"),
  migrationPlan: (opts: MigrationOpts) => invoke<MigrationPlan>("migration_plan", { opts }),
  migrationApply: (opts: MigrationOpts) => invoke<MigrationPlan>("migration_apply", { opts }),
  sendTurn: (args: {
    sessionId: string;
    model: string;
    prompt: string;
    mode: string;
    agent?: string | null;
    reasoningEffort?: string | null;
    orchestrator?: boolean;
    executorModel?: string | null;
    history?: number;
    /** `/goal`: `prompt` é o objetivo; o backend roda rodadas até o juiz decidir. */
    goal?: boolean;
  }) =>
    invoke<void>("send_turn", {
      args: {
        session_id: args.sessionId,
        model: args.model,
        prompt: args.prompt,
        mode: args.mode,
        agent: args.agent ?? null,
        reasoning_effort: args.reasoningEffort ?? null,
        orchestrator: !!args.orchestrator,
        executor_model: args.executorModel ?? null,
        goal: !!args.goal,
        // 0 = the profile's history window (the core decides).
        history: args.history ?? 0,
      },
    }),
  /** `/btw`: pergunta paralela sem ferramentas; nada entra na conversa. */
  btwAsk: (sessionId: string, model: string, question: string, agent?: string | null) =>
    invoke<BtwAnswer>("btw_ask", { sessionId, model, question, agent: agent ?? null }),
  /** `/review`: revisão independente do git diff e histórico recente em modelo dedicado. */
  reviewRun: (sessionId: string, model: string, focus?: string | null) =>
    invoke<BtwAnswer>("review_run", { sessionId, model, focus: focus ?? null }),
  steerTurn: (sessionId: string, prompt: string) =>
    invoke<boolean>("steer_turn", { sessionId, prompt }),
  cancelTurn: (sessionId: string) => invoke<void>("cancel_turn", { sessionId }),
  answerApproval: (
    sessionId: string,
    id: number,
    decision: "once" | "session" | "project" | "deny",
  ) => invoke<boolean>("answer_approval", { sessionId, id, decision }),
  answerQuestion: (sessionId: string, id: number, answers: string[]) =>
    invoke<boolean>("answer_question", { sessionId, id, answers }),
  /** Which conversation the window shows (`null`: none). */
  chatViewing: (sessionId: string | null) => invoke<void>("chat_viewing", { sessionId }),
};

/** Turn events of every conversation, so a turn running in a chat that is not
 * open keeps its state (and its approval card) for when it is opened again. */
export async function onTurnEvent(
  handler: (sessionId: string, ev: TurnEvent) => void,
): Promise<UnlistenFn> {
  return listen<[string, TurnEvent]>("turn:event", (e) => handler(e.payload[0], e.payload[1]));
}

export function onTurnDone(
  handler: (sessionId: string) => void,
): Promise<UnlistenFn> {
  return listen<string>("turn:done", (e) => handler(e.payload));
}

/** Messages typed while a turn ran that it never read (stop pressed first):
 * they go back to the composer instead of being lost. Arrives before
 * `turn:done`. */
export function onTurnUnread(
  handler: (sessionId: string, texts: string[]) => void,
): Promise<UnlistenFn> {
  return listen<[string, string[]]>("turn:unread", (e) => handler(e.payload[0], e.payload[1]));
}

/** The app started a turn on its own: a monitor kept running after the last
 * answer and printed something. `text` is the notice handed to the model. */
export function onTurnWake(
  handler: (sessionId: string, text: string) => void,
): Promise<UnlistenFn> {
  return listen<[string, string]>("turn:wake", (e) => handler(e.payload[0], e.payload[1]));
}

/** Something ended in a conversation the person had stopped: told, but no turn
 * starts because of it. */
export function onTurnNotice(
  handler: (sessionId: string, text: string) => void,
): Promise<UnlistenFn> {
  return listen<[string, string]>("turn:notice", (e) => handler(e.payload[0], e.payload[1]));
}

/** The authorize link of the login in progress (shown so it can be copied). */
/** Subscription windows, as the plan reports them (Claude Code). */
export type QuotaWindow = {
  utilization: number;
  resets_at: string | null;
  resets_at_epoch: number | null;
};
/** One named limit, one bar on the Cotas screen. `group` = "Janelas" | "Modelos". */
export type QuotaBucket = { group: string; label: string; window: QuotaWindow };
export type Quota = {
  email: string | null;
  plan: string | null;
  five_hour: QuotaWindow | null;
  seven_day: QuotaWindow | null;
  buckets: QuotaBucket[];
  rate_limited?: boolean;
  rate_limit_notice?: string | null;
};

export function onOAuthUrl(
  handler: (url: string) => void,
): Promise<UnlistenFn> {
  return listen<string>("oauth:url", (e) => handler(e.payload));
}

/** One thing the background review learned after a turn (`turn:learned`). */
export interface LearnedItem {
  kind: "memória" | "skill";
  op: "add" | "update" | "create" | "patch" | "fix" | "merge" | "retire";
  text: string;
  id: number | null;
  name: string | null;
  /** What undo restores; null = undo deletes. */
  previous: string | null;
}
export interface LearningView {
  enabled: boolean;
  model: string;
}

export const learnApi = {
  get: () => invoke<LearningView>("learning"),
  set: (patch: { enabled?: boolean; model?: string }) =>
    invoke<LearningView>("set_learning", { patch }),
  undo: (item: LearnedItem) => invoke<void>("learn_undo", { item }),
};

export function onTurnLearned(
  handler: (sessionId: string, items: LearnedItem[]) => void,
): Promise<UnlistenFn> {
  return listen<[string, LearnedItem[]]>("turn:learned", (e) =>
    handler(e.payload[0], e.payload[1]),
  );
}

/** One file an answer changed (`turn_changes`). `diff` = unified hunks. */
export interface FileChange {
  path: string;
  rel: string;
  status: "criado" | "alterado" | "apagado";
  added: number;
  removed: number;
  diff: string | null;
  note: string | null;
  truncated: boolean;
  /** The file differs from what the answer left; null = unknown. */
  changedSince: boolean | null;
}
export interface UndoView {
  /** False = refused because `conflicts` changed after the answer. */
  done: boolean;
  conflicts: string[];
  filesRestored: number;
  filesRemoved: number;
  errors: string[];
}

export const changesApi = {
  list: (sessionId: string, messageId: number) =>
    invoke<FileChange[]>("turn_changes", { sessionId, messageId }),
  undo: (sessionId: string, messageId: number, force = false, path?: string) =>
    invoke<UndoView>("turn_undo", { sessionId, messageId, force, path: path ?? null }),
};

/** What `update_check` found on GitHub's latest release. */
export interface UpdateInfo {
  current: string;
  latest: string | null;
  /** True only when there is a newer installer to run. */
  newer: boolean;
  notes: string;
  /** One pt-BR line for the window. */
  message: string;
  size: number | null;
}

/** A background shell job (`shell run_in_background`) still running. */
export interface BackgroundJob {
  id: string;
  command: string;
  /** The conversation whose turn started it (a subagent's own session for a child). */
  session: string | null;
  /** Seconds since it started. */
  secs: number;
}

export const jobsApi = {
  list: () => invoke<BackgroundJob[]>("background_jobs"),
  stop: (id: string) => invoke<string>("background_job_stop", { id }),
  tail: (id: string) => invoke<string>("background_job_tail", { id }),
  /** Stops a running subagent; false when it already ended. */
  stopSubagent: (id: string) => invoke<boolean>("subagent_stop", { id }),
};

export interface TerminalSnapshot {
  id: string;
  command: string;
  alive: boolean;
  busy: boolean;
  vendor: string | null;
  device: string | null;
  host: string | null;
  role: string | null;
  client: string | null;
  vpn: string | null;
  transport: string | null;
  idleSecs: number;
}

export const terminalsApi = {
  list: () => invoke<TerminalSnapshot[]>("terminals_list"),
  tail: (id: string, maxBytes = 4096) =>
    invoke<string>("terminal_tail", { id, maxBytes }),
  send: (id: string, input: string) =>
    invoke<void>("terminal_send", { id, input }),
  interrupt: (id: string) => invoke<void>("terminal_interrupt", { id }),
  close: (id: string) => invoke<void>("terminal_close", { id }),
};

export function onTerminalsChanged(handler: () => void): Promise<UnlistenFn> {
  return listen<void>("terminals:changed", () => handler()).catch(
    () => () => undefined,
  );
}

export const updateApi = {
  check: () => invoke<UpdateInfo>("update_check"),
  /** Downloads, verifies SHA-256 + Ed25519 signature, starts the installer and quits. */
  install: () => invoke<void>("update_install"),
};

export type NodeKind =
  | "trigger_cron"
  | "trigger_manual"
  | "trigger_webhook"
  | "shell"
  | "ssh_command"
  | "http_request"
  | "zabbix"
  | "ai_agent"
  | "condition"
  | "transform"
  | "delay"
  | "loop"
  | "notify_channel"
  | "save_file";

export type ChannelKind =
  | "evolution_api"
  | "waha"
  | "whatsapp_cloud"
  | "telegram"
  | "discord_webhook"
  | "slack_webhook"
  | "generic_webhook"
  | "desktop_notify";

export interface WorkflowNode {
  id: string;
  kind: NodeKind;
  label: string;
  x: number;
  y: number;
  config: Record<string, unknown>;
}

export interface WorkflowEdge {
  id: string;
  from: string;
  to: string;
  branch?: string | null;
}

export interface Workflow {
  id: string;
  name: string;
  description: string;
  icon: string;
  enabled: boolean;
  nodes: WorkflowNode[];
  edges: WorkflowEdge[];
  created_at_ms: number;
  updated_at_ms: number;
  last_run_at_ms?: number | null;
  last_status?: string | null;
  bot_name?: string | null;
  /** Aviso de falha: N falhas seguidas (padrão 1). */
  alert_after_failures?: number | null;
  /** Ids de canal que recebem o aviso; vazio = canal padrão do servidor. */
  alert_channels?: string[];
  /** Destino por id de canal; sem entrada usa o destino padrão do canal. */
  alert_target?: Record<string, string>;
  /** Onde roda: ausente/null = este PC; senão o id de um servidor cadastrado. */
  run_on?: string | null;
}

export interface ChannelConfig {
  id: string;
  name: string;
  kind: ChannelKind;
  enabled: boolean;
  config: Record<string, unknown>;
  updated_at_ms: number;
}

export interface ChannelGroup {
  id: string;
  name: string;
  size?: number | null;
}

export interface NodeRunLog {
  node_id: string;
  label: string;
  kind: NodeKind;
  status: string;
  output: string;
  duration_ms: number;
}

export interface WorkflowRun {
  id: string;
  workflow_id: string;
  trigger_source: string;
  status: string;
  started_at_ms: number;
  finished_at_ms?: number | null;
  summary: string;
  node_logs: NodeRunLog[];
}

export interface NodeEvent {
  workflow_id: string;
  run_id: string;
  node_id: string;
  status: string;
  output: string;
}

export const workflowsApi = {
  list: () => invoke<Workflow[]>("workflow_list"),
  save: (workflow: Workflow) => invoke<Workflow>("workflow_save", { workflow }),
  delete: (id: string) => invoke<void>("workflow_delete", { id }),
  toggle: (id: string, enabled: boolean) =>
    invoke<void>("workflow_toggle", { id, enabled }),
  runNow: (id: string, tzOffsetMinutes?: number) =>
    invoke<WorkflowRun>("workflow_run_now", {
      id,
      tzOffsetMinutes: tzOffsetMinutes ?? -new Date().getTimezoneOffset(),
    }),
  runs: (id: string, limit = 25) =>
    invoke<WorkflowRun[]>("workflow_runs", { id, limit }),
  generateFromPrompt: (prompt: string, tzOffsetMinutes?: number) =>
    invoke<Workflow>("workflow_generate_from_prompt", {
      prompt,
      tzOffsetMinutes: tzOffsetMinutes ?? -new Date().getTimezoneOffset(),
    }),
  templates: () => invoke<Workflow[]>("workflow_templates"),
  testNode: (
    node: WorkflowNode,
    sampleInput?: string,
    tzOffsetMinutes?: number,
  ) =>
    invoke<string>("workflow_test_node", {
      node,
      sampleInput: sampleInput ?? "",
      tzOffsetMinutes: tzOffsetMinutes ?? -new Date().getTimezoneOffset(),
    }),
  webhookBaseUrl: () => invoke<string>("workflow_webhook_base_url"),
};

export const channelsApi = {
  list: () => invoke<ChannelConfig[]>("channel_list"),
  save: (channel: ChannelConfig) =>
    invoke<ChannelConfig>("channel_save", { channel }),
  delete: (id: string) => invoke<void>("channel_delete", { id }),
  test: (id: string, target?: string, message?: string) =>
    invoke<string>("channel_test", {
      id,
      target: target ?? null,
      message: message ?? null,
    }),
  /** Confere a conexão (instância/sessão/token); `sendTest` manda a mensagem de teste. */
  check: (id: string, sendTest = false) =>
    invoke<string>("channel_check", { id, sendTest }),
  /** Grupos de WhatsApp da instância (só Evolution API). */
  groups: (channelId: string) =>
    invoke<ChannelGroup[]>("channel_groups", { channelId }),
};

export function onWorkflowEvent(
  handler: (ev: NodeEvent) => void,
): Promise<UnlistenFn> {
  return listen<NodeEvent>("workflow:event", (e) => handler(e.payload)).catch(
    () => () => undefined,
  );
}

export function onWorkflowDone(
  handler: (run: WorkflowRun) => void,
): Promise<UnlistenFn> {
  return listen<WorkflowRun>("workflow:done", (e) => handler(e.payload)).catch(
    () => () => undefined,
  );
}

export function onWorkflowsChanged(handler: () => void): Promise<UnlistenFn> {
  return listen<void>("workflows:changed", () => handler()).catch(
    () => () => undefined,
  );
}

export function onInventoryProbe(
  handler: (res: DeviceProbeResult) => void,
): Promise<UnlistenFn> {
  return listen<DeviceProbeResult>("inventory:probe", (e) => handler(e.payload)).catch(
    () => () => undefined,
  );
}

export interface BotWorkflowReport {
  botName: string;
  sessionId: string;
  workflowId: string;
  workflowName: string;
  status: string;
  summary: string;
}

export function onBotWorkflowReport(
  handler: (report: BotWorkflowReport) => void,
): Promise<UnlistenFn> {
  return listen<BotWorkflowReport>("bot:workflow_report", (e) =>
    handler(e.payload),
  ).catch(() => () => undefined);
}

// ------------------------------------------------------------ servidores

/** `zerith server` pareado (Ajustes > Servidores). O token fica no cofre. */
export interface ServerEntry {
  id: string;
  name: string;
  url: string;
  created_at_ms: number;
  last_contact_ms?: number | null;
}

export interface DaemonStatus {
  version: string;
  started_at_ms: number;
  last_cycle_ms: number;
  hostname: string;
  active_workflows: number;
  next_run?: { workflow_id: string; at_ms: number } | null;
  consecutive_failures: Record<string, number>;
}

export interface ServerHealth {
  name: string;
  version: string;
  hostname: string;
  uptime_secs: number;
  workflows_total: number;
  workflows_enabled: number;
  failing_workflows: number;
  runs_active: number;
}

/** green: daemon com ciclo < 2 min; yellow: API responde, daemon parado; red: sem resposta. */
export type ServerColor = "green" | "yellow" | "red";

export interface ServerStatus {
  id: string;
  color: ServerColor;
  version?: string | null;
  health?: ServerHealth | null;
  daemon?: DaemonStatus | null;
  error?: string | null;
  checked_at_ms: number;
  last_contact_ms?: number | null;
}

export const serversApi = {
  list: () => invoke<ServerEntry[]>("servers_list"),
  status: () => invoke<ServerStatus[]>("servers_status"),
  add: (pairCode: string) => invoke<ServerEntry>("server_add", { pairCode }),
  remove: (id: string) => invoke<void>("server_remove", { id }),
  test: (id: string) => invoke<ServerStatus>("server_test", { id }),
  health: (id: string) => invoke<ServerStatus>("server_health", { id }),
  /** Grava aqui e envia ao servidor de `workflow.run_on`; 409 vem como `conflict`. */
  pushWorkflow: (workflow: Workflow, baseUpdatedAtMs?: number) =>
    invoke<Pushed>("server_workflow_push", { workflow, baseUpdatedAtMs: baseUpdatedAtMs ?? null }),
  pullWorkflow: (serverId: string, id: string) =>
    invoke<Workflow>("server_workflow_pull", { serverId, id }),
  deleteWorkflow: (serverId: string, id: string) =>
    invoke<void>("server_workflow_delete", { serverId, id }),
  workflows: (serverId: string) => invoke<Workflow[]>("server_workflows", { serverId }),
  runs: (serverId: string, id: string, limit = 25) =>
    invoke<WorkflowRun[]>("server_workflow_runs", { serverId, id, limit }),
  run: (serverId: string, id: string) => invoke<string>("server_workflow_run", { serverId, id }),
  setEnabled: (serverId: string, id: string, enabled: boolean) =>
    invoke<Workflow>("server_workflow_enabled", { serverId, id, enabled }),
  /** Só nomes: o servidor nunca devolve valores. */
  secretNames: (serverId: string) => invoke<string[]>("server_secret_names", { serverId }),
  setSecret: (serverId: string, name: string, value: string) =>
    invoke<void>("server_secret_set", { serverId, name, value }),
};

/** Evento SSE de um servidor (`run_started`, `node`, `run_finished`). */
export interface ServerEvent {
  server_id: string;
  event: string;
  data: Record<string, unknown>;
}

export function onServerEvent(handler: (ev: ServerEvent) => void): Promise<UnlistenFn> {
  return listen<ServerEvent>("server:event", (e) => handler(e.payload)).catch(
    () => () => undefined,
  );
}

/** Status novo de um servidor (monitor do backend: SSE `daemon_status` ou health). */
export function onServerStatus(handler: (st: ServerStatus) => void): Promise<UnlistenFn> {
  return listen<ServerStatus>("server:status", (e) => handler(e.payload)).catch(
    () => () => undefined,
  );
}

export type Pushed =
  | { kind: "saved"; workflow: Workflow }
  | { kind: "conflict"; workflow: Workflow };

export interface MobileStatus {
  gateway: string;
  name: string;
  bind: string;
  hasToken: boolean;
  running: boolean;
  managedByDesktop: boolean;
  serverUrl: string;
  connectorState: "online" | "connecting" | "stopped" | "unconfigured" | "error" | string;
  lastError: string | null;
  configPath: string;
}

export interface MobileConfigInput {
  gateway?: string;
  token?: string;
  name?: string;
  bind?: string;
}

export interface MobilePairing {
  code: string;
  gatewayUrl: string;
  deepLink: string;
  qrSvg: string;
}

export interface PairedDeviceView {
  id: string;
  name: string;
  platform: string;
  createdAt: number;
  lastSeenAt: number;
}

export interface PairedDevicesResponse {
  devices: PairedDeviceView[];
  supported: boolean;
}

export const mobileApi = {
  status: () => invoke<MobileStatus>("mobile_status"),
  saveConfig: (input: MobileConfigInput) => invoke<MobileStatus>("mobile_save_config", { input }),
  start: () => invoke<MobileStatus>("mobile_start"),
  stop: () => invoke<MobileStatus>("mobile_stop"),
  reconnect: () => invoke<MobileStatus>("mobile_reconnect"),
  pair: () => invoke<MobilePairing>("mobile_pair"),
  pairedDevices: () => invoke<PairedDevicesResponse>("mobile_paired_devices"),
};

export interface TrayPrefs {
  closeToTray: boolean;
  startWithWindows: boolean;
  autoStartMobile: boolean;
}

export interface TrayPrefsPatch {
  closeToTray?: boolean;
  startWithWindows?: boolean;
  autoStartMobile?: boolean;
}

export const trayApi = {
  get: () => invoke<TrayPrefs>("tray_prefs"),
  set: (patch: TrayPrefsPatch) => invoke<TrayPrefs>("set_tray_prefs", { patch }),
};
