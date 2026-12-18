/**
 * Dados FICTÍCIOS do modo demonstração para as extensões v1.2:
 * Inventário, Memória, Uso e Dispositivos pareados.
 *
 * PRIVACIDADE: nada aqui vem do inventário/memória reais do usuário.
 * Clientes são `cliente-alfa|beta|gama|delta`; hosts usam apenas faixas
 * reservadas para documentação (RFC 5737: 203.0.113.0/24, 198.51.100.0/24,
 * 192.0.2.0/24) e a faixa interna fictícia 192.168.50.0/24; domínios e jump
 * hosts terminam em `.example`; usuários são `netops`, `monitor`, `admin-ro`.
 * Dados reais só chegam pelo GatewayClient (backend).
 *
 * Também seguem docs/mobile-extensions.md — nenhum campo secreto
 * (secretRef, defaultSecretRef, enableSecretRef, snmpCommunityRef, identityFile,
 * fallbackAccess etc.). O app só renderiza a allowlist tipada em types.ts.
 */
import type {
  InventoryClientGroup,
  InventoryDevice,
  InventoryResponse,
  MemoryFact,
  MemoryPage,
  MemoryResponse,
  PairedDevice,
  QuotasResponse,
  UsageAccount,
  UsageModel,
  UsageResponse,
  UsageTotals,
} from './types';

const MIN = 60_000;
const HOUR = 3_600_000;
const DAY = 86_400_000;

// ── Inventário (100% fictício) ──────────────────────────────────────────────
interface SeedDevice extends Omit<InventoryDevice, 'lastSeenAt' | 'lastReachable'> {
  reach: 'online' | 'offline' | 'unknown';
  seenAgoMs?: number;
}

const INVENTORY_SEED: SeedDevice[] = [
  {
    id: 'cliente-alfa/edge-alfa-01', name: 'edge-alfa-01', client: 'cliente-alfa', site: 'Site Alfa — Matriz',
    host: '203.0.113.10', port: 2222, user: 'netops', vendor: 'mikrotik_router_os', role: 'border', transport: 'ssh',
    jumpHost: 'bastion-alfa.example', vpn: null, tags: ['cliente-alfa', 'producao', 'bgp'],
    description: 'Roteador de borda fictício do Site Alfa. Publica as rotas padrão dos dois provedores de exemplo e concentra os peers eBGP de demonstração. Acesso somente por SSH com chave; o usuário de leitura é usado pelos runbooks.',
    observedHostname: 'edge-alfa-01.example', detectedOs: 'RouterOS 7.16.2', reach: 'online', seenAgoMs: 2 * MIN, lastRttMs: 12,
    lastDetail: 'net_connect (conectado)', credentialConfigured: true,
  },
  {
    id: 'cliente-alfa/core-alfa-01', name: 'core-alfa-01', client: 'cliente-alfa', site: 'Site Alfa — Matriz',
    host: '192.168.50.11', port: 22, user: 'netops', vendor: 'mikrotik_router_os', role: 'core', transport: 'ssh',
    jumpHost: 'bastion-alfa.example', vpn: null, tags: ['cliente-alfa', 'core', 'mpls'],
    description: 'Switch de core fictício do Site Alfa. Agrega as VLANs de acesso e os enlaces MPLS de demonstração para o Site Beta.',
    observedHostname: 'core-alfa-01.example', detectedOs: 'RouterOS 7.14.3', reach: 'online', seenAgoMs: MIN, lastRttMs: 5,
    lastDetail: 'net_connect (conectado)', credentialConfigured: true,
  },
  {
    id: 'cliente-alfa/olt-alfa-01', name: 'olt-alfa-01', client: 'cliente-alfa', site: 'Site Alfa — Bairro Norte',
    host: '192.168.50.12', port: 22, user: 'monitor', vendor: 'huawei_olt', role: 'olt', transport: 'ssh',
    jumpHost: null, vpn: null, tags: ['cliente-alfa', 'olt', 'gpon'],
    description: 'OLT GPON fictícia do bairro de exemplo. 412 ONUs simuladas; gerência pela VLAN 400. A coleta de estado usa a credencial herdada do cliente de demonstração.',
    observedHostname: null, detectedOs: null, reach: 'offline', seenAgoMs: 3 * HOUR, lastRttMs: null,
    lastDetail: 'timeout ao abrir sessão SSH (10 s)', credentialConfigured: true,
  },
  {
    id: 'cliente-alfa/sw-alfa-02', name: 'sw-alfa-02', client: 'cliente-alfa', site: 'Site Alfa — Anexo',
    host: '192.168.50.13', port: 22, user: null, vendor: 'ubiquiti_unifi', role: 'access', transport: 'ssh',
    jumpHost: 'bastion-alfa.example', vpn: null, tags: ['cliente-alfa', 'acesso'],
    description: 'Switch de acesso fictício do anexo. Sem leitura de estado desde a última manutenção de exemplo; a credencial ainda não foi cadastrada no cofre.',
    observedHostname: null, detectedOs: null, reach: 'unknown', lastRttMs: null,
    lastDetail: null, credentialConfigured: false,
  },
  {
    id: 'cliente-beta/edge-beta-01', name: 'edge-beta-01', client: 'cliente-beta', site: 'Site Beta — Filial Sul',
    host: '198.51.100.30', port: 22, user: 'netops', vendor: 'mikrotik_router_os', role: 'border', transport: 'ssh',
    jumpHost: null, vpn: null, tags: ['cliente-beta', 'bgp', 'producao'],
    description: 'Borda de saída fictícia do Site Beta, com dois provedores de exemplo e failover por rota flutuante. Os anúncios BGP são apenas ilustrativos.',
    observedHostname: 'edge-beta-01.example', detectedOs: 'RouterOS 7.15.1', reach: 'online', seenAgoMs: 9 * MIN, lastRttMs: 19,
    lastDetail: 'net_connect (conectado)', credentialConfigured: true,
  },
  {
    id: 'cliente-beta/olt-beta-01', name: 'olt-beta-01', client: 'cliente-beta', site: 'Site Beta — Filial Sul',
    host: '198.51.100.31', port: 22, user: 'admin-ro', vendor: 'huawei_olt', role: 'olt', transport: 'ssh',
    jumpHost: null, vpn: null, tags: ['cliente-beta', 'olt'],
    description: 'OLT de acesso fictícia do Site Beta. Coleta passiva de ONUs e níveis ópticos simulados a cada 15 minutos.',
    observedHostname: 'olt-beta-01.example', detectedOs: 'MA5800 V100R021', reach: 'online', seenAgoMs: 6 * MIN, lastRttMs: 24,
    lastDetail: 'net_connect (conectado)', credentialConfigured: true,
  },
  {
    id: 'cliente-beta/sw-beta-core', name: 'sw-beta-core', client: 'cliente-beta', site: 'Site Beta — Filial Sul',
    host: '192.168.50.21', port: 22, user: null, vendor: 'cisco_ios', role: 'core', transport: 'ssh',
    jumpHost: null, vpn: null, tags: ['cliente-beta', 'core'],
    description: 'Switch core fictício do Site Beta. O estado ainda não foi observado porque a credencial de exemplo não está no cofre.',
    observedHostname: null, detectedOs: null, reach: 'unknown', lastRttMs: null,
    lastDetail: null, credentialConfigured: false,
  },
  {
    id: 'cliente-gama/srv-gama-01', name: 'srv-gama-01', client: 'cliente-gama', site: 'Site Gama — Unidade Leste',
    host: '192.168.50.31', port: 22, user: 'monitor', vendor: 'linux', role: 'server', transport: 'ssh',
    jumpHost: null, vpn: 'WireGuard · wg-example', tags: ['cliente-gama', 'monitoracao', 'linux'],
    description: 'Servidor de monitoração fictício do Site Gama. Recebe traps SNMP de exemplo e guarda os painéis de demonstração usados nas triagens.',
    observedHostname: 'srv-gama-01.example', detectedOs: 'Ubuntu 24.04 LTS', reach: 'online', seenAgoMs: 40_000, lastRttMs: 3,
    lastDetail: 'net_connect (conectado)', credentialConfigured: true,
  },
  {
    id: 'cliente-gama/olt-gama-01', name: 'olt-gama-01', client: 'cliente-gama', site: 'Site Gama — Unidade Leste',
    host: '203.0.113.40', port: 22, user: 'admin-ro', vendor: 'huawei_olt', role: 'olt', transport: 'ssh',
    jumpHost: 'bastion-gama.example', vpn: 'WireGuard · wg-example', tags: ['cliente-gama', 'olt'],
    description: 'OLT GPON fictícia da unidade de exemplo. A coleta depende do bastion de demonstração; verificar a regra de saída antes da janela.',
    observedHostname: null, detectedOs: null, reach: 'offline', seenAgoMs: 26 * HOUR, lastRttMs: null,
    lastDetail: 'conexão recusada pelo bastion (porta 22)', credentialConfigured: true,
  },
  {
    id: 'cliente-gama/sw-gama-02', name: 'sw-gama-02', client: 'cliente-gama', site: 'Site Gama — Unidade Leste',
    host: '192.168.50.32', port: 22, user: null, vendor: 'cisco_ios', role: 'access', transport: 'ssh',
    jumpHost: null, vpn: null, tags: ['cliente-gama', 'acesso'],
    description: 'Switch de acesso fictício do bloco de exemplo. Ainda sem credencial no cofre; nenhum estado foi coletado.',
    observedHostname: null, detectedOs: null, reach: 'unknown', lastRttMs: null,
    lastDetail: null, credentialConfigured: false,
  },
  {
    id: 'cliente-delta/lab-delta-01', name: 'lab-delta-01', client: 'cliente-delta', site: 'Laboratório Delta',
    host: '192.0.2.10', port: 22, user: 'netops', vendor: 'cisco_ios', role: 'access', transport: 'ssh',
    jumpHost: null, vpn: null, tags: ['cliente-delta', 'lab', 'testes'],
    description: 'Switch de laboratório fictício usado para validar playbooks de VLAN e perfil ONU antes de aplicar nos clientes de demonstração.',
    observedHostname: 'lab-delta-01.example', detectedOs: 'Cisco IOS 15.2', reach: 'online', seenAgoMs: 4 * MIN, lastRttMs: 2,
    lastDetail: 'net_connect (conectado)', credentialConfigured: true,
  },
  {
    id: 'cliente-delta/nas-delta-01', name: 'nas-delta-01', client: 'cliente-delta', site: 'Laboratório Delta',
    host: '192.168.50.41', port: 22, user: 'monitor', vendor: 'linux', role: 'storage', transport: 'ssh',
    jumpHost: null, vpn: null, tags: ['cliente-delta', 'backup'],
    description: 'NAS de backup fictício dos runbooks de exemplo. A credencial de leitura ainda não foi cadastrada no cofre; nenhum estado foi coletado.',
    observedHostname: null, detectedOs: null, reach: 'unknown', lastRttMs: null,
    lastDetail: null, credentialConfigured: false,
  },
];

export function makeDemoInventory(now: number = Date.now()): InventoryResponse {
  const devices: InventoryDevice[] = INVENTORY_SEED.map(({ reach, seenAgoMs, ...d }) => ({
    ...d,
    lastReachable: reach === 'online' ? true : reach === 'offline' ? false : null,
    lastSeenAt: seenAgoMs !== undefined ? now - seenAgoMs : null,
    lastRttMs: d.lastRttMs ?? null,
    lastDetail: d.lastDetail ?? null,
  }));
  const rank = (d: InventoryDevice) => (d.lastReachable === true ? 0 : d.lastReachable === false ? 1 : 2);
  const byClient = new Map<string | null, InventoryDevice[]>();
  for (const d of devices) {
    const list = byClient.get(d.client) || [];
    list.push(d);
    byClient.set(d.client, list);
  }
  const clients: InventoryClientGroup[] = [...byClient.entries()]
    .sort(([a], [b]) => (a === null ? 1 : b === null ? -1 : a.localeCompare(b, 'pt-BR')))
    .map(([client, list]) => {
      list.sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name, 'pt-BR'));
      return {
        client,
        total: list.length,
        online: list.filter((d) => d.lastReachable === true).length,
        offline: list.filter((d) => d.lastReachable === false).length,
        unknown: list.filter((d) => d.lastReachable === null).length,
        devices: list,
      };
    });
  const summary = {
    total: devices.length,
    online: devices.filter((d) => d.lastReachable === true).length,
    offline: devices.filter((d) => d.lastReachable === false).length,
    unknown: devices.filter((d) => d.lastReachable === null).length,
    clients: clients.length,
  };
  return { generatedAt: now, summary, clients };
}

// ── Memória (100% fictícia; sem nomes, clientes ou fatos reais) ─────────────
interface SeedFact {
  id: number;
  kind: MemoryFact['kind'];
  text: string;
  confidence: MemoryFact['confidence'];
  proofCount: number;
  source: string;
  ago: number;
  superseded?: boolean;
}

const FACTS_SEED: SeedFact[] = [
  { id: 41, kind: 'preference', confidence: 'confirmed', proofCount: 5, source: 'manual', ago: 14 * MIN,
    text: 'O operador de plantão prefere respostas curtas em português do Brasil, com o diagnóstico primeiro e os detalhes técnicos depois. Em incidentes, quer o resumo executivo antes de qualquer comando.' },
  { id: 40, kind: 'instruction', confidence: 'confirmed', proofCount: 3, source: 'manual', ago: 38 * MIN,
    text: 'Nunca aplicar mudança em equipamento de cliente fora da janela de manutenção confirmada. Se a janela não estiver confirmada, apenas preparar o comando e pedir aprovação.' },
  { id: 39, kind: 'decision', confidence: 'confirmed', proofCount: 4, source: 'conversation', ago: 2 * HOUR,
    text: 'Decisão da triagem de exemplo: aplicar o hold-time de 90 s apenas no peer 203.0.113.10 (AS 64512) do cliente-alfa, mantendo o monitor de flap por 24 h. Os peers dos clientes beta e gama não devem ser tocados.' },
  { id: 38, kind: 'project', confidence: 'confirmed', proofCount: 2, source: 'conversation', ago: 3 * HOUR,
    text: 'Projeto "Runbooks de exemplo": transformar os procedimentos manuais de BGP e OLT em runbooks versionados em runbooks/, com critérios de sucesso e reversão em um único comando.' },
  { id: 37, kind: 'entity', confidence: 'confirmed', proofCount: 6, source: 'import', ago: 5 * HOUR,
    text: 'cliente-alfa é um cliente fictício com 4 dispositivos no inventário de exemplo (edge-alfa-01, core-alfa-01, olt-alfa-01 e sw-alfa-02). O Site Alfa concentra os enlaces de borda e o core MPLS de demonstração.' },
  { id: 36, kind: 'fact', confidence: 'confirmed', proofCount: 3, source: 'conversation', ago: 7 * HOUR,
    text: 'No cenário de exemplo, a sessão BGP com a AS 64512 caiu às 14:06:52 e voltou às 14:07:19, com o hold-time configurado em 180 s. O peer ficou em Idle e voltou a Established depois do ajuste para 90 s.' },
  { id: 35, kind: 'preference', confidence: 'inferred', proofCount: 2, source: 'conversation', ago: 9 * HOUR,
    text: 'O operador costuma pedir que alterações em produção sejam reversíveis em um comando e que o rollback seja mostrado antes da execução. Inferido a partir de pedidos semelhantes nas últimas semanas.' },
  { id: 34, kind: 'decision', confidence: 'confirmed', proofCount: 2, source: 'conversation', ago: 22 * HOUR,
    text: 'Decidimos adiar a ativação do monitor de flap no cliente-beta até a conclusão da janela de manutenção de exemplo, prevista para a próxima terça-feira às 02h.' },
  { id: 33, kind: 'fact', confidence: 'confirmed', proofCount: 1, source: 'import', ago: 26 * HOUR,
    text: 'A OLT olt-alfa-01 atende 412 ONUs simuladas no Site Alfa e responde pela VLAN de gerência 400. O acesso é feito por SSH com o usuário de leitura monitor.' },
  { id: 32, kind: 'project', confidence: 'confirmed', proofCount: 3, source: 'manual', ago: 2 * DAY,
    text: 'Projeto "Inventário vivo de exemplo": manter o inventory.toml como fonte de verdade, com estados passivos em inventory_state.json e credenciais apenas no cofre. O app móvel é somente leitura.' },
  { id: 31, kind: 'fact', confidence: 'inferred', proofCount: 1, source: 'conversation', ago: 3 * DAY,
    text: 'O switch sw-alfa-02 provavelmente está sem coleta porque a credencial ainda não foi cadastrada no cofre; o último contato conhecido foi antes da manutenção de exemplo do Site Alfa.' },
  { id: 30, kind: 'fact', confidence: 'confirmed', proofCount: 2, source: 'conversation', ago: 4 * DAY, superseded: true,
    text: 'O hold-time configurado no peer 203.0.113.10 era de 180 s. Registro mantido apenas como histórico: foi substituído pelo ajuste para 90 s no cenário de exemplo.' },
  { id: 29, kind: 'preference', confidence: 'confirmed', proofCount: 2, source: 'manual', ago: 6 * DAY,
    text: 'Ao resumir um incidente, incluir sempre a linha do tempo, o impacto para os clientes e o que foi alterado no PC. Evitar jargão desnecessário nos resumos para o plantão.' },
];

const PAGES_SEED: Array<{ id: number; slug: string; title: string; content: string; ago: number }> = [
  {
    id: 3, slug: 'perfil', title: 'Rotina do plantão (exemplo)', ago: 12 * MIN,
    content: [
      '## Como o plantão trabalha',
      'Esta página é **fictícia**, só para demonstrar a leitura de Markdown no app. O operador de plantão cuida dos clientes de exemplo `cliente-alfa`, `cliente-beta` e `cliente-gama` em turnos de 12 h.',
      '',
      '## Preferências',
      '- Respostas curtas, em português do Brasil, com o diagnóstico primeiro.',
      '- Em produção, nada é alterado sem janela confirmada e aprovação explícita.',
      '- Toda mudança precisa de reversão em um comando.',
      '',
      '## Contexto atual',
      'Os runbooks de exemplo ficam em `runbooks/`. O inventário de demonstração usa apenas endereços reservados para documentação (RFC 5737) e domínios `.example`.',
    ].join('\n'),
  },
  {
    id: 2, slug: 'infra-cliente-alfa', title: 'Infraestrutura — cliente-alfa (exemplo)', ago: 2 * HOUR,
    content: [
      '## Site Alfa — Matriz',
      'O `cliente-alfa` tem quatro equipamentos fictícios no inventário de demonstração. O Site Alfa concentra os enlaces de borda e o core MPLS.',
      '',
      '| Dispositivo | Papel | Acesso | Estado |',
      '| --- | --- | --- | --- |',
      '| `edge-alfa-01` | border | SSH `203.0.113.10:2222` | online |',
      '| `core-alfa-01` | core | SSH `192.168.50.11:22` | online |',
      '| `olt-alfa-01` | olt | SSH `192.168.50.12:22` | offline |',
      '| `sw-alfa-02` | access | SSH via `bastion-alfa.example` | sem status |',
      '',
      '## Pontos de atenção (ilustrativos)',
      '- A OLT de exemplo está sem resposta desde a manutenção simulada.',
      '- O switch de acesso ainda não tem credencial cadastrada no cofre.',
      '- O hold-time do peer de exemplo `203.0.113.10` foi reduzido para **90 s**.',
      '',
      '> Todos os nomes, endereços e estados desta página são inventados para a demonstração.',
    ].join('\n'),
  },
  {
    id: 1, slug: 'runbook-bgp-exemplo', title: 'Runbook — flaps de BGP no Site Alfa (exemplo)', ago: 5 * HOUR,
    content: [
      '## Quando usar',
      'Quando a sessão com o provedor de exemplo cai e volta em poucos minutos (flap), deixando o peer em `Idle` e os prefixos sem rota.',
      '',
      '## Passos',
      '1. Conferir o estado dos peers com `show bgp summary vrf INTERNET`.',
      '2. Validar o hold-time configurado; o padrão de 180 s é lento para detectar a queda.',
      '3. Com aprovação do operador, rodar o `bgp_guard.py` apontando para o peer de exemplo.',
      '4. Confirmar que o peer voltou a `Established` e acompanhar o monitor de flap por 24 h.',
      '',
      '```bash',
      'python3 runbooks/bgp_guard.py \\',
      '  --peer 203.0.113.10 \\',
      '  --hold-time 90 \\',
      '  --flap-monitor 24h',
      '```',
      '',
      '## Reversão',
      'Restaurar o hold-time de 180 s e encerrar o monitor de flap com `--flap-monitor off`. Nenhum peer vizinho deve ser alterado.',
      '',
      '> Endereço `203.0.113.10` reservado para documentação (RFC 5737); cenário fictício.',
    ].join('\n'),
  },
];

export function makeDemoMemory(now: number = Date.now()): MemoryResponse {
  const facts: MemoryFact[] = FACTS_SEED.map((f) => ({
    id: f.id,
    kind: f.kind,
    text: f.text,
    confidence: f.confidence,
    proofCount: f.proofCount,
    source: f.source,
    occurredAt: null,
    createdAt: now - f.ago - 2 * DAY,
    updatedAt: now - f.ago,
    superseded: f.superseded === true,
  }));
  const pages: MemoryPage[] = PAGES_SEED.map((p) => ({
    id: p.id,
    slug: p.slug,
    title: p.title,
    content: p.content,
    updatedAt: now - p.ago,
    dirty: false,
  }));
  return {
    scope: 'all',
    paused: false,
    facts,
    pages,
    counts: { facts: facts.length, pages: pages.length },
  };
}

// ── Uso (agregados fictícios) ───────────────────────────────────────────────
interface UsageSeedModel {
  model: string;
  provider: string;
  roleKind: string;
  accountId: string;
  promptTokens: number;
  completionTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  savedTokens: number;
  requests: number;
}

const USAGE_SEED: UsageSeedModel[] = [
  { model: 'claude-opus-5-5', provider: 'anthropic', roleKind: 'main', accountId: 'anthropic-main', promptTokens: 540_000, completionTokens: 36_000, cacheReadTokens: 310_000, cacheWriteTokens: 22_000, savedTokens: 44_000, requests: 58 },
  { model: 'claude-sonnet-4-6', provider: 'anthropic', roleKind: 'subagent', accountId: 'anthropic-main', promptTokens: 202_000, completionTokens: 12_200, cacheReadTokens: 100_000, cacheWriteTokens: 8_000, savedTokens: 17_000, requests: 24 },
  { model: 'gpt-5.3-codex', provider: 'openai', roleKind: 'main', accountId: 'openai-codex', promptTokens: 362_500, completionTokens: 24_800, cacheReadTokens: 168_000, cacheWriteTokens: 12_400, savedTokens: 24_800, requests: 44 },
  { model: 'gemini-3.1-pro', provider: 'google', roleKind: 'main', accountId: 'google-ai', promptTokens: 180_000, completionTokens: 13_400, cacheReadTokens: 64_000, cacheWriteTokens: 5_800, savedTokens: 11_000, requests: 22 },
];

const ACCOUNT_META: Record<string, { provider: string; lastModel: string; lastAgo: number }> = {
  'anthropic-main': { provider: 'anthropic', lastModel: 'claude-opus-5-5', lastAgo: 4 * MIN },
  'openai-codex': { provider: 'openai', lastModel: 'gpt-5.3-codex', lastAgo: 22 * MIN },
  'google-ai': { provider: 'google', lastModel: 'gemini-3.1-pro', lastAgo: 2 * HOUR },
};

const sum = (items: Array<Pick<UsageModel, 'promptTokens' | 'completionTokens' | 'cacheReadTokens' | 'cacheWriteTokens' | 'savedTokens' | 'requests'>>) =>
  items.reduce(
    (a, m) => ({
      promptTokens: a.promptTokens + m.promptTokens,
      completionTokens: a.completionTokens + m.completionTokens,
      cacheReadTokens: a.cacheReadTokens + m.cacheReadTokens,
      cacheWriteTokens: a.cacheWriteTokens + m.cacheWriteTokens,
      savedTokens: a.savedTokens + m.savedTokens,
      requests: a.requests + m.requests,
    }),
    { promptTokens: 0, completionTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, savedTokens: 0, requests: 0 },
  );

export interface DemoUsageOptions {
  /** Simula janela sem uso (para estado vazio em testes). */
  zero?: boolean;
}

export function makeDemoUsage(hours: number, now: number = Date.now(), opts: DemoUsageOptions = {}): UsageResponse {
  const h = [24, 168, 720].includes(hours) ? hours : 24;
  const factor = h === 24 ? 1 : h === 168 ? 6.2 : 22.5;
  const sc = (n: number) => (opts.zero ? 0 : Math.round(n * factor));
  const models: UsageModel[] = USAGE_SEED.map((m) => ({
    model: m.model,
    provider: m.provider,
    roleKind: m.roleKind,
    promptTokens: sc(m.promptTokens),
    completionTokens: sc(m.completionTokens),
    totalTokens: sc(m.promptTokens) + sc(m.completionTokens),
    cacheReadTokens: sc(m.cacheReadTokens),
    cacheWriteTokens: sc(m.cacheWriteTokens),
    savedTokens: sc(m.savedTokens),
    requests: sc(m.requests),
  })).sort((a, b) => b.totalTokens - a.totalTokens);

  const byAccount = new Map<string, UsageModel[]>();
  for (const m of USAGE_SEED) {
    const src = USAGE_SEED.find((x) => x.model === m.model)!;
    const scaled: UsageModel = {
      model: src.model, provider: src.provider, roleKind: src.roleKind,
      promptTokens: sc(src.promptTokens), completionTokens: sc(src.completionTokens),
      totalTokens: sc(src.promptTokens) + sc(src.completionTokens),
      cacheReadTokens: sc(src.cacheReadTokens), cacheWriteTokens: sc(src.cacheWriteTokens), savedTokens: sc(src.savedTokens), requests: sc(src.requests),
    };
    const list = byAccount.get(src.accountId) || [];
    list.push(scaled);
    byAccount.set(src.accountId, list);
  }
  const accounts: UsageAccount[] = [...byAccount.entries()]
    .map(([accountId, list]) => {
      const s = sum(list);
      const meta = ACCOUNT_META[accountId] || { provider: list[0]?.provider || 'outro', lastModel: list[0]?.model || '', lastAgo: 6 * HOUR };
      return {
        accountId,
        provider: meta.provider,
        ...s,
        totalTokens: s.promptTokens + s.completionTokens,
        lastModel: meta.lastModel,
        lastUsedAt: opts.zero ? null : now - meta.lastAgo,
        cooldownUntil: 0,
      };
    })
    .sort((a, b) => b.totalTokens - a.totalTokens);

  const t = sum(accounts);
  const totals: UsageTotals = {
    ...t,
    totalTokens: t.promptTokens + t.completionTokens,
  };
  return {
    hours: h,
    generatedAt: now,
    totals,
    activeAccount: opts.zero ? null : 'anthropic-main',
    activeModel: opts.zero ? null : 'claude-opus-5-5',
    accounts,
    models,
  };
}

export function makeDemoQuotas(now: number = Date.now()): QuotasResponse {
  return {
    generatedAt: now,
    accounts: [
      {
        id: 'anthropic-main',
        label: 'Claude Code',
        provider: 'anthropic',
        auth: 'oauth',
        tool: 'claude-code',
        email: 'joao@rede-alfa.net',
        plan: 'pro',
        rateLimited: false,
        cooldownUntil: 0,
        buckets: [
          {
            group: 'Janelas',
            label: 'Sessão (5 h)',
            utilization: 38,
            resetsAt: new Date(now + 2 * 3600_000 + 24 * 60_000).toISOString(),
          },
          {
            group: 'Janelas',
            label: 'Semanal',
            utilization: 61,
            resetsAt: new Date(now + 4 * DAY).toISOString(),
          },
        ],
      },
      {
        id: 'codex-work',
        label: 'Codex',
        provider: 'codex',
        auth: 'oauth',
        tool: 'codex',
        email: 'joao@rede-alfa.net',
        plan: 'plus',
        rateLimited: false,
        cooldownUntil: 0,
        buckets: [
          {
            group: 'Janelas',
            label: 'Sessão (5 h)',
            utilization: 14,
            resetsAtEpoch: Math.floor((now + 4 * 3600_000) / 1000),
          },
          {
            group: 'Janelas',
            label: 'Semanal',
            utilization: 29,
            resetsAtEpoch: Math.floor((now + 5 * DAY) / 1000),
          },
        ],
      },
    ],
  };
}

// ── Dispositivos pareados (gateway; nomes fictícios) ────────────────────────
export function makeDemoDevices(now: number = Date.now()): PairedDevice[] {
  return [
    { id: 'dev-demo-01', name: 'iPhone 01 — Campo', platform: 'ios', createdAt: now - 3 * DAY, lastSeenAt: now - 5_000, current: true },
    { id: 'dev-demo-02', name: 'iPhone 02 — Plantão', platform: 'ios', createdAt: now - 8 * DAY, lastSeenAt: now - 2 * HOUR, current: false },
    { id: 'dev-demo-03', name: 'iPad 01 — Sala de controle', platform: 'ipados', createdAt: now - 14 * DAY, lastSeenAt: now - 26 * HOUR, current: false },
    { id: 'dev-demo-04', name: 'MacBook 01 — Laboratório', platform: 'macos', createdAt: now - 5 * DAY, lastSeenAt: now - 3 * DAY, current: false },
  ];
}

export const DEMO_CURRENT_DEVICE_ID = 'dev-demo-01';
