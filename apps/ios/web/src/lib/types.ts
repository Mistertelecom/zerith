/**
 * Tipos do contrato móvel — fonte única: docs/mobile-protocol.md.
 * Campos em camelCase, timestamps em ms. Payloads de ferramenta chegam como o
 * runtime os produziu; por isso os dados de evento são tipados com cuidado mas
 * tolerantes a campos extras.
 */

export type ClientMode = 'live' | 'demo';
export type Role = 'user' | 'assistant' | 'tool' | 'system';

export interface DeviceInfo {
  id: string;
  name: string;
  platform: string;
  createdAt: number | string;
}

export interface AgentInfo {
  id: string;
  name: string;
  platform: string;
  version: string;
  online: boolean;
  lastSeenAt?: number | string | null;
  workspace?: string | null;
}

export interface GatewayInfo {
  url: string;
  version?: string;
  time?: string | number;
}

export interface MeResponse {
  device: DeviceInfo;
  agent: AgentInfo;
  gateway: GatewayInfo;
}

export interface PairResponse {
  deviceToken: string;
  device: DeviceInfo;
  agent: AgentInfo;
  gateway: { url: string };
}

export interface WorkspaceInfo {
  path: string;
  name: string;
}

export interface ModelInfo {
  id: string;
  label: string;
  provider: string;
  accountId?: string | null;
  isDefault?: boolean;
}

export interface Capabilities {
  tools: boolean;
  approvals: boolean;
  questions: boolean;
  steer: boolean;
  attachments: boolean;
}

export interface Bootstrap {
  server: {
    name: string;
    version: string;
    hostname: string;
    os: string;
    arch: string;
  };
  agent: { name: string; workspace?: string | null };
  defaultWorkspace: string;
  workspaces: WorkspaceInfo[];
  models: ModelInfo[];
  defaultModel: string;
  capabilities: Capabilities;
}

export interface SessionSummary {
  id: string;
  title: string;
  source: string;
  sourceProfile?: string | null;
  createdAt: number;
  updatedAt: number;
  archived: boolean;
  model: string | null;
  provider: string | null;
  workspace: string | null;
  preview: string;
  messageCount: number;
  running: boolean;
}

export interface MessageView {
  id: number | string;
  role: Role;
  content: string;
  createdAt: number;
  reasoning?: string | null;
  toolName?: string | null;
  toolCalls?: unknown;
  tokenCount?: number | null;
}

export interface SessionDetail {
  session: SessionSummary;
  messages: MessageView[];
  /** Muda quando a conversa muda; `unchanged` responde a um `rev` igual. */
  rev?: string;
  unchanged?: boolean;
}

export interface RoutineInfo {
  name: string;
  description: string;
  params: Array<{ name: string; optional: boolean }>;
  code: string;
  updatedAt: number;
}

export interface SkillInfo {
  name: string;
  description: string;
  enabled: boolean;
  source: string;
}

export interface SkillDetailInfo extends SkillInfo {
  body: string;
}

export interface SessionInsights {
  session: SessionSummary;
  usage: {
    promptTokens: number;
    completionTokens: number;
    cacheReadTokens: number;
    cacheWriteTokens: number;
    savedTokens: number;
    requests: number;
  };
  context: { used: number; window: number | null };
  /** US$; `null` quando o modelo não tem preço conhecido. */
  cost: { billed: number; subscription: number } | null;
}

export interface CreateSessionInput {
  title?: string;
  workspace?: string;
  model?: string;
  profile?: string;
}

export interface UpdateSessionInput {
  title?: string;
  model?: string;
}

export type TurnMode = 'default' | 'acceptEdits' | 'plan' | 'autoSafe';
export type ReasoningEffort = 'low' | 'medium' | 'high';

export interface TurnAttachmentInput {
  name?: string;
  data: string;
}

export interface StartTurnInput {
  text: string;
  model?: string;
  mode?: TurnMode;
  reasoningEffort?: ReasoningEffort;
  attachments?: TurnAttachmentInput[];
  /** The same id in the same session never starts a second turn. */
  clientRequestId?: string;
}

export interface StartTurnResponse {
  /** Echoed by a PC that recognises a repeated request. */
  clientRequestId?: string;
  turnId: string;
  sessionId: string;
  userMessageId: number | null;
}

export interface TurnState {
  turnId: string;
  sessionId: string;
  state: 'running' | 'done' | 'cancelled' | 'failed';
  startedAt: number;
  endedAt: number | null;
  report: DoneEventData | null;
  error: string | null;
}

export type ApprovalDecision = 'allow' | 'allow_session' | 'allow_project' | 'deny';

export type EventType =
  | 'delta'
  | 'reasoning'
  | 'step'
  | 'tool_call'
  | 'tool_result'
  | 'tool_progress'
  | 'approval'
  | 'question'
  | 'notice'
  | 'usage'
  | 'compacted'
  | 'tasks'
  | 'subagent'
  | 'subagent_change'
  | 'route'
  | 'token_saved'
  | 'steered'
  | 'skills_loaded'
  | 'done'
  | 'failed'
  | 'cancelled'
  | (string & {});

export interface TurnEvent {
  seq?: number;
  type: EventType;
  data: any;
}

export interface DoneEventData {
  turnId?: string;
  sessionId?: string;
  messageId?: number | null;
  userMessageId?: number | null;
  text?: string;
  promptTokens?: number;
  completionTokens?: number;
  cacheReadTokens?: number;
  cacheWriteTokens?: number;
  savedTokens?: number;
  modelUsed?: string;
  accountId?: string;
  stopReason?: string;
}

export interface UsageInfo {
  input?: number;
  output?: number;
  cacheRead?: number;
  cacheWrite?: number;
  ttftMs?: number;
  window?: number;
}

export interface RouteInfo {
  accountId?: string;
  provider?: string;
  model?: string;
  attempts?: number;
}

export interface QuestionOption {
  label: string;
  description?: string;
}

export interface QuestionItem {
  question: string;
  header?: string;
  options?: QuestionOption[];
  multiSelect?: boolean;
}

export interface ApprovalEventData {
  id: number;
  tool: string;
  summary: string;
  always?: string | null;
}

export interface QuestionEventData {
  id: number;
  questions: QuestionItem[];
}

export interface TaskItem {
  id: string;
  sessionId?: string;
  subject: string;
  description?: string;
  status?: string;
  blocks?: string[];
  blockedBy?: string[];
  createdAt?: number;
  updatedAt?: number;
}

export interface SubagentEventData {
  id: string;
  name: string;
  state: string;
  summary?: string;
  model?: string;
}

export type StreamStatus = 'connecting' | 'open' | 'reconnecting' | 'fallback' | 'closed' | 'error';

export interface TurnSubscriptionHandlers {
  onEvent: (event: TurnEvent) => void;
  onStatus?: (status: StreamStatus, detail?: string) => void;
  onError?: (error: import('./errors').GatewayError) => void;
  /** Último seq já processado (0 = replay completo). */
  after?: number;
}

export interface ListSessionsOptions {
  limit?: number;
  offset?: number;
  query?: string;
}

export interface Credentials {
  baseUrl: string;
  deviceToken: string;
  deviceName?: string;
  deviceMeta?: DeviceInfo | null;
}

// ── Extensões v1.2 (docs/mobile-extensions.md) ──────────────────────────────
// Somente leitura no PC. O app NUNCA renderiza secretRef/defaultSecretRef/etc.;
// o detalhe do inventário usa apenas os campos abaixo (allowlist).

export interface InventoryDevice {
  id: string;
  name: string;
  client: string | null;
  site?: string | null;
  host: string;
  port: number;
  user?: string | null;
  vendor?: string | null;
  role?: string | null;
  transport?: string | null;
  jumpHost?: string | null;
  vpn?: string | null;
  tags?: string[];
  description?: string | null;
  observedHostname?: string | null;
  detectedOs?: string | null;
  lastReachable: boolean | null;
  lastSeenAt: number | null;
  lastRttMs?: number | null;
  lastDetail?: string | null;
  credentialConfigured?: boolean;
}

export interface InventoryClientGroup {
  client: string | null;
  total: number;
  online: number;
  offline: number;
  unknown: number;
  devices: InventoryDevice[];
}

export interface InventorySummary {
  total: number;
  online: number;
  offline: number;
  unknown: number;
  clients: number;
}

export interface InventoryResponse {
  generatedAt: number;
  summary: InventorySummary;
  clients: InventoryClientGroup[];
}

export type MemoryKind = 'preference' | 'fact' | 'decision' | 'project' | 'instruction' | 'entity';
export type MemoryConfidence = 'confirmed' | 'inferred';

export interface MemoryFact {
  id: number;
  kind: MemoryKind | string;
  text: string;
  confidence: MemoryConfidence | string;
  proofCount: number;
  source: string;
  occurredAt?: number | null;
  createdAt: number;
  updatedAt: number;
  superseded: boolean;
}

export interface MemoryPage {
  id: number;
  slug: string;
  title: string;
  content: string;
  updatedAt: number;
  dirty?: boolean;
}

export interface MemoryResponse {
  scope: string;
  paused: boolean;
  facts: MemoryFact[];
  pages: MemoryPage[];
  counts: { facts: number; pages: number };
}

export interface UsageTotals {
  promptTokens: number;
  completionTokens: number;
  totalTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  savedTokens: number;
  requests: number;
}

export interface UsageAccount extends UsageTotals {
  accountId: string;
  provider: string;
  lastModel?: string | null;
  lastUsedAt?: number | null;
  cooldownUntil?: number | null;
}

export interface UsageModel extends UsageTotals {
  model: string;
  provider: string;
  roleKind?: string | null;
}

export interface QuotaBucket {
  group: string;
  label: string;
  utilization: number;
  resetsAt?: string | null;
  resetsAtEpoch?: number | null;
}

export interface AccountQuota {
  id: string;
  label?: string | null;
  provider: string;
  auth: 'oauth' | 'apikey';
  tool?: string | null;
  email?: string | null;
  plan?: string | null;
  rateLimited?: boolean;
  rateLimitNotice?: string | null;
  cooldownUntil?: number | null;
  quotaTokens?: number | null;
  windowHours?: number | null;
  buckets: QuotaBucket[];
  error?: string | null;
}

export interface QuotasResponse {
  generatedAt: number;
  accounts: AccountQuota[];
}

export interface UsageResponse {
  hours: number;
  generatedAt: number;
  totals: UsageTotals;
  activeAccount?: string | null;
  activeModel?: string | null;
  accounts: UsageAccount[];
  models: UsageModel[];
}

export interface PairedDevice {
  id: string;
  name: string;
  platform: string;
  createdAt: number | string;
  lastSeenAt?: number | string | null;
  current: boolean;
}

export interface DevicesResponse {
  devices: PairedDevice[];
  currentDeviceId: string;
}

export interface RevokeDeviceResponse {
  ok: boolean;
  revokedCurrent: boolean;
}

export interface RevokeOthersResponse {
  ok: boolean;
  revoked: number;
}

export interface VoiceModelInfo {
  id: string;
  label: string;
  provider: string;
  kind: 'tts' | 'stt';
  isFree: boolean;
  isLocal: boolean;
  ptBr: boolean;
  priceLabel: string;
  note: string;
  defaultVoice?: string | null;
  voices?: string[];
}

export interface VoiceModelsResponse {
  configured: boolean;
  edgeTtsAvailable?: boolean;
  groqSttAvailable?: boolean;
  geminiLiveAvailable?: boolean;
  conciergeProvider?: string | null;
  defaults: { tts: string; stt: string };
  ttsModels: VoiceModelInfo[];
  sttModels: VoiceModelInfo[];
  sttNote?: string;
}

export interface VoiceLiveTokenResponse {
  ok: boolean;
  token: string;
  wsUrl: string;
  model: string;
  voiceName: string;
}

export interface VoiceConciergeRequest {
  mode: 'route' | 'summarize';
  text: string;
  agentReply?: string;
  history?: Array<{ role: 'user' | 'assistant'; text: string }>;
}

export interface VoiceConciergeResponse {
  ok: boolean;
  mode: 'route' | 'summarize';
  action?: 'chat' | 'delegate';
  reply: string;
  provider?: string;
  model?: string;
}

export interface VoiceTtsResponse {
  ok: boolean;
  mime: string;
  audioBase64: string;
  model: string;
  voice?: string | null;
}

export interface VoiceSttResponse {
  ok: boolean;
  text: string;
  model: string;
}

/** Contrato comum entre GatewayClient (real) e DemoClient. */
export interface ZerithClient {
  readonly mode: ClientMode;
  readonly baseUrl: string;
  pair(input: { code: string; deviceName: string; platform?: string }): Promise<PairResponse>;
  me(): Promise<MeResponse>;
  bootstrap(): Promise<Bootstrap>;
  listSessions(opts?: ListSessionsOptions): Promise<{ sessions: SessionSummary[]; total: number }>;
  getSession(id: string, limit?: number, rev?: string): Promise<SessionDetail>;
  getRoutines(): Promise<{ routines: RoutineInfo[] }>;
  getSkills(): Promise<{ skills: SkillInfo[] }>;
  getSkill(name: string): Promise<SkillDetailInfo>;
  getInsights(id: string): Promise<SessionInsights>;
  createSession(input: CreateSessionInput): Promise<{ session: SessionSummary }>;
  updateSession(id: string, patch: UpdateSessionInput): Promise<{ session: SessionSummary }>;
  deleteSession(id: string): Promise<{ ok: boolean }>;
  startTurn(sessionId: string, input: StartTurnInput): Promise<StartTurnResponse>;
  getTurn(turnId: string): Promise<TurnState>;
  cancelTurn(turnId: string): Promise<{ ok: boolean; state: string }>;
  answerApproval(turnId: string, approvalId: number, decision: ApprovalDecision): Promise<{ ok: boolean }>;
  answerQuestion(turnId: string, questionId: number, answers: string[]): Promise<{ ok: boolean }>;
  steer(turnId: string, text: string): Promise<{ ok: boolean }>;
  subscribeTurn(turnId: string, handlers: TurnSubscriptionHandlers): () => void;
  /** v1.2 — extensões somente leitura + dispositivos pareados. */
  getInventory(): Promise<InventoryResponse>;
  getMemory(limit?: number): Promise<MemoryResponse>;
  getUsage(hours: number): Promise<UsageResponse>;
  getQuotas(): Promise<QuotasResponse>;
  getVoiceModels(): Promise<VoiceModelsResponse>;
  voiceTts(input: { text: string; model?: string; voice?: string; speed?: number }): Promise<VoiceTtsResponse>;
  voiceStt(input: { audioBase64: string; format?: string; model?: string; language?: string }): Promise<VoiceSttResponse>;
  voiceConcierge(input: VoiceConciergeRequest): Promise<VoiceConciergeResponse>;
  createVoiceLiveToken(voice?: string): Promise<VoiceLiveTokenResponse>;
  listDevices(): Promise<DevicesResponse>;
  revokeDevice(id: string): Promise<RevokeDeviceResponse>;
  revokeOtherDevices(): Promise<RevokeOthersResponse>;
}
