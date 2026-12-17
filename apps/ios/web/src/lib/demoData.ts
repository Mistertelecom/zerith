/**
 * Dados realistas do modo demonstração (pt-BR): NOC/telecom, código e
 * automação. Tudo local, sem backend. Sessões com histórico rico em Markdown
 * (tabelas, blocos de código, listas) para o chat brilhar já na primeira tela.
 */

import type { Bootstrap, MeResponse, MessageView, ModelInfo, SessionSummary, WorkspaceInfo } from './types';

export const DEMO_MODELS: ModelInfo[] = [
  { id: 'claude:claude-opus-5-5', label: 'Claude Opus 5.5', provider: 'Anthropic', accountId: 'claude', isDefault: true },
  { id: 'claude:claude-sonnet-4-6', label: 'Claude Sonnet 4.6', provider: 'Anthropic', accountId: 'claude' },
  { id: 'openai:gpt-5.3-codex', label: 'GPT-5.3 Codex', provider: 'OpenAI', accountId: 'openai' },
  { id: 'google:gemini-3.1-pro', label: 'Gemini 3.1 Pro', provider: 'Google', accountId: 'google' },
];

export const MODEL_HINTS: Record<string, string> = {
  'claude:claude-opus-5-5': 'Máxima capacidade para diagnóstico e código.',
  'claude:claude-sonnet-4-6': 'Rápido e preciso para o dia a dia.',
  'openai:gpt-5.3-codex': 'Focado em código, revisão e refatoração.',
  'google:gemini-3.1-pro': 'Contexto longo e análise de dados.',
};

export const DEMO_WORKSPACES: WorkspaceInfo[] = [
  { path: 'D:\\NOC\\runbooks', name: 'runbooks' },
  { path: 'D:\\PROJETO CONSOLIDADO\\zerith', name: 'zerith' },
  { path: 'D:\\NOC\\automacao-olt', name: 'automacao-olt' },
  { path: 'D:\\NOC\\relatorios', name: 'relatorios' },
  { path: 'D:\\Projetos\\portal-clientes', name: 'portal-clientes' },
];

export const DEMO_BOOTSTRAP: Bootstrap = {
  server: {
    name: 'Zerith',
    version: '0.4.99',
    hostname: 'PC-JOAO',
    os: 'windows',
    arch: 'x86_64',
  },
  agent: { name: 'PC-João', workspace: 'D:\\PROJETO CONSOLIDADO\\zerith' },
  defaultWorkspace: 'D:\\NOC\\runbooks',
  workspaces: DEMO_WORKSPACES,
  models: DEMO_MODELS,
  defaultModel: 'claude:claude-opus-5-5',
  capabilities: { tools: true, approvals: true, questions: true, steer: true, attachments: false },
};

export const DEMO_AGENT_NAME = 'PC-João';
export const DEMO_DEVICE_NAME = 'iPhone de João';
export const DEMO_USER_FIRST_NAME = 'João';
export const DEMO_GATEWAY_URL = 'https://demo.zerith.app';

export const DEMO_SESSION_IDS = {
  bgp: 'noc-bgp-pnorte',
  pr: 'pr-482-cache-sessoes',
  olt: 'automacao-olt',
  triage: 'triagem-zabbix-sul',
  capacity: 'capacidade-backbone-q4',
  snmp: 'collector-snmp-go',
} as const;

export function createDemoMe(now: number): MeResponse {
  return {
    device: { id: 'dev-demo-iphone', name: DEMO_DEVICE_NAME, platform: 'ios', createdAt: now - 14 * 24 * 3600 * 1000 },
    agent: {
      id: 'pc-demo-joao',
      name: DEMO_AGENT_NAME,
      platform: 'windows',
      version: '0.4.99',
      online: true,
      lastSeenAt: now - 1200,
      workspace: 'D:\\PROJETO CONSOLIDADO\\zerith',
    },
    gateway: { url: DEMO_GATEWAY_URL, version: '1.0.0', time: new Date(now).toISOString() },
  };
}

interface DemoSeed {
  summary: Omit<SessionSummary, 'messageCount' | 'running'>;
  messages: Array<Omit<MessageView, 'id'> & { id?: number }>;
}

export interface DemoDataset {
  sessions: SessionSummary[];
  messages: Record<string, MessageView[]>;
}

const min = 60 * 1000;
const hour = 60 * min;
const day = 24 * hour;

export function createDemoDataset(now: number): DemoDataset {
  const seeds: DemoSeed[] = [
    // ── 1. BGP / NOC ────────────────────────────────────────────────────────
    {
      summary: {
        id: DEMO_SESSION_IDS.bgp,
        title: 'Diagnóstico de queda de BGP no PoP Norte',
        source: 'native',
        createdAt: now - 38 * min,
        updatedAt: now - 4 * min,
        archived: false,
        model: 'claude:claude-opus-5-5',
        provider: 'anthropic',
        workspace: 'D:\\NOC\\runbooks',
        preview: 'Sessão normalizada após o hold-time de 90 s; monitor de flap ativo por 24 h no peer AS 64512.',
      },
      messages: [
        {
          role: 'user',
          createdAt: now - 37 * min,
          content: 'A sessão BGP com a operadora caiu no PoP Norte depois das 14h. Consegue diagnosticar?',
        },
        {
          role: 'assistant',
          createdAt: now - 33 * min,
          reasoning:
            'O relato indica uma queda de sessão eBGP no PoP Norte. Vou comparar o estado dos três peers, o hold-time configurado e os logs do último flap antes de sugerir qualquer alteração.',
          content: [
            'A sessão com a **AS 64512** está em `Idle` desde as **14:07**, enquanto os outros dois peers do PoP Norte seguem `Established`. O padrão indica flap no enlace da operadora, não problema na borda.',
            '',
            '**Estado dos peers**',
            '',
            '| Peer | AS | Estado | Prefixos | Último flap |',
            '| --- | --- | --- | --- | --- |',
            '| `203.0.113.42` | 64512 | Idle | 0 | 14:07 |',
            '| `203.0.113.46` | 64513 | Established | 512 | há 3 dias |',
            '| `203.0.113.50` | 64514 | Established | 204 | há 11 dias |',
            '',
            '**O que os logs mostram**',
            '',
            '```text',
            '14:06:52 BGP-5-ADJCHANGE: neighbor 203.0.113.42 Down BGP Notification sent',
            '14:06:52 BGP-5-ADJCHANGE: neighbor 203.0.113.42 Down BGP Notification received',
            '14:07:04 BGP-5-ADJCHANGE: neighbor 203.0.113.42 Up',
            '14:07:19 BGP-5-ADJCHANGE: neighbor 203.0.113.42 Down Hold Timer Expired',
            '```',
            '',
            'Em 27 segundos o peer subiu e caiu de novo. O `hold-time` atual é de **180 s**, o que deixa a sessão lenta para perceber o problema e favorece a oscilação.',
            '',
            '**Próximo passo sugerido**',
            '',
            '- Reduzir o `hold-time` para **90 s** apenas no peer da AS 64512.',
            '- Ativar um monitor de flap por 24 h para correlacionar com o histórico da operadora.',
            '- Acompanhar os prefixos recebidos: devem voltar a **418** após a sessão normalizar.',
            '',
            'Posso aplicar essa alteração agora — ela é reversível em um comando.',
          ].join('\n'),
          tokenCount: 428,
        },
        {
          role: 'user',
          createdAt: now - 9 * min,
          content: 'Aplica o hold-time de 90s e o monitor de flap. Pode ser só no peer da AS 64512.',
        },
        {
          role: 'assistant',
          createdAt: now - 4 * min,
          reasoning:
            'O operador autorizou a mudança apenas no peer 203.0.113.42. Vou aplicar o hold-time de 90 s com o bgp_guard, conferir o retorno da sessão e deixar o monitor de flap ativo por 24 h.',
          content: [
            'Aplicado apenas no peer da **AS 64512**. A sessão voltou a `Established` às **14:21** e já recebe os 418 prefixos.',
            '',
            '```bash',
            'python3 runbooks/bgp_guard.py \\',
            '  --peer 203.0.113.42 \\',
            '  --hold-time 90 --flap-monitor 24h',
            '',
            '# saída',
            '✓ hold-time 180s → 90s',
            '✓ neighbor 203.0.113.42 Established',
            '✓ monitor flap-64512 ativo por 24h',
            '```',
            '',
            '**Resumo da mudança**',
            '',
            '| Item | Antes | Depois |',
            '| --- | --- | --- |',
            '| Hold-time | 180 s | 90 s |',
            '| Estado do peer | Idle | Established |',
            '| Prefixos recebidos | 0 | 418 |',
            '| Monitor de flap | — | ativo (24 h) |',
            '',
            'Os peers das AS 64513 e 64514 não foram tocados. Se houver novo flap antes das 15h, o monitor avisa aqui e eu já deixo o próximo diagnóstico pronto.',
          ].join('\n'),
          tokenCount: 312,
        },
      ],
    },

    // ── 2. Revisão de código ────────────────────────────────────────────────
    {
      summary: {
        id: DEMO_SESSION_IDS.pr,
        title: 'Revisão do PR #482 — cache de sessões',
        source: 'native',
        createdAt: now - 3 * hour,
        updatedAt: now - 38 * min,
        archived: false,
        model: 'openai:gpt-5.3-codex',
        provider: 'openai',
        workspace: 'D:\\PROJETO CONSOLIDADO\\zerith',
        preview: 'Encontrei uma condição de corrida no refresh do token; o patch sugerido já está pronto para revisão.',
      },
      messages: [
        {
          role: 'user',
          createdAt: now - 52 * min,
          content: 'Revisa o PR #482? É o cache de sessões do gateway. Quero saber se tem algo bloqueante antes do merge.',
        },
        {
          role: 'assistant',
          createdAt: now - 44 * min,
          reasoning:
            'Vou revisar o diff do PR #482 com foco em concorrência, expiração de entradas e vazamento de segredos. O ponto mais sensível é o refresh de token dentro do cache.',
          content: [
            'Revisão concluída: há **um achado bloqueante** e dois menores. O desenho geral do cache está bom — a chave por `deviceId` e o TTL deslizante estão corretos.',
            '',
            '**Achados**',
            '',
            '| Severidade | Local | Problema |',
            '| --- | --- | --- |',
            '| Alta | `refreshToken()` | Duas chamadas concorrentes renovam o token; a segunda sobrescreve a primeira |',
            '| Média | `getSession()` | Entrada expirada continua sendo servida por até 30 s |',
            '| Baixa | `trace.ts` | Header `Authorization` aparece no log de debug |',
            '',
            'O caso de corrida acontece quando duas requisições chegam com o token a menos de 100 ms de expirar:',
            '',
            '```ts',
            '// session-cache.ts (trecho atual)',
            'const entry = cache.get(key);',
            'if (entry && entry.expiresAt > Date.now()) return entry.token;',
            'const token = await refreshToken(entry.refreshToken); // ← duas vezes em paralelo',
            'cache.set(key, { ...entry, token, expiresAt: Date.now() + TTL });',
            'return token;',
            '```',
            '',
            '**Sugestão de correção**',
            '',
            '```diff',
            '-  const token = await refreshToken(entry.refreshToken);',
            '-  cache.set(key, { ...entry, token, expiresAt: Date.now() + TTL });',
            '+  return withLock(key, async () => {',
            '+    const fresh = cache.get(key);',
            '+    if (fresh && fresh.expiresAt > Date.now() + 5_000) return fresh.token;',
            '+    const token = await refreshToken(entry.refreshToken);',
            '+    cache.set(key, { ...entry, token, expiresAt: Date.now() + 55_000 });',
            '+    return token;',
            '+  });',
            '```',
            '',
            'Também vale mascarar o header no `trace.ts` e considerar um teste de concorrência com `Promise.all` para travar a regressão. Quer que eu aplique o patch?',
          ].join('\n'),
          tokenCount: 506,
        },
        {
          role: 'user',
          createdAt: now - 49 * min,
          content: 'Aplica o patch com o lock e roda os testes do session-cache.',
        },
        {
          role: 'assistant',
          createdAt: now - 38 * min,
          reasoning:
            'O patch foi aplicado em session-cache.ts e o teste de concorrência novo cobre duas chamadas simultâneas. Vou rodar a suíte do session-cache e reportar o resultado.',
          content: [
            'Patch aplicado em `session-cache.ts` e testes rodados. O PR #482 está **liberado para merge**.',
            '',
            '```diff',
            '+  return withLock(key, async () => {',
            '+    const fresh = cache.get(key);',
            '+    if (fresh && fresh.expiresAt > Date.now() + 5_000) return fresh.token;',
            '+    const token = await refreshToken(entry.refreshToken);',
            '+    cache.set(key, { ...entry, token, expiresAt: Date.now() + 55_000 });',
            '+    return token;',
            '+  });',
            '```',
            '',
            '```bash',
            '$ pnpm test session-cache',
            ' ✓ refresh concorrente renova uma única vez (12 ms)',
            ' ✓ entrada a menos de 5s é renovada antes de ser servida',
            ' ✓ token expirado não é servido após o TTL',
            ' Test Files  1 passed (1)',
            '      Tests  18 passed (18)',
            '```',
            '',
            '- **Corrigido:** condição de corrida no refresh (lock por chave + margem de 5 s).',
            '- **Pendente (não bloqueia):** mascarar `Authorization` no `trace.ts` — deixei um comentário no PR.',
            '- O teste novo `refresh concorrente renova uma única vez` cobre exatamente o cenário do achado.',
          ].join('\n'),
          tokenCount: 358,
        },
      ],
    },

    // ── 3. Automação de OLT ─────────────────────────────────────────────────
    {
      summary: {
        id: DEMO_SESSION_IDS.olt,
        title: 'Automação de provisionamento de OLT',
        source: 'native',
        createdAt: now - 5 * hour,
        updatedAt: now - 2 * hour,
        archived: false,
        model: 'claude:claude-sonnet-4-6',
        provider: 'anthropic',
        workspace: 'D:\\NOC\\automacao-olt',
        preview: 'O playbook já cobre VLAN e perfil ONU; falta tratar o rollback quando a OLT não responde ao commit.',
      },
      messages: [
        {
          role: 'user',
          createdAt: now - 2 * hour - 14 * min,
          content: 'Quero fechar o playbook de provisionamento de ONU para o laboratório. O que ainda falta?',
        },
        {
          role: 'assistant',
          createdAt: now - 2 * hour,
          reasoning:
            'Vou revisar o playbook e os papéis do Ansible para listar o que já está coberto e o que ainda falta antes de rodar no laboratório OLT-HML-02.',
          content: [
            'O playbook já cobre **VLAN, perfil ONU e provisionamento**. Falta o tratamento de rollback quando a OLT não responde ao commit.',
            '',
            '| Etapa | Coberta? | Observação |',
            '| --- | --- | --- |',
            '| Criar VLAN 204 | Sim | reaproveita a VLAN se já existir |',
            '| Aplicar perfil `plano-500m` | Sim | idempotente via `onu_profile` |',
            '| Provisionar ONU | Sim | 3 ONUs de teste no laboratório |',
            '| Rollback em timeout | **Não** | o `block` não tem `rescue` |',
            '| Dry-run no CI | **Não** | falta `--check` no workflow |',
            '',
            '```yaml',
            '- name: provisionar_onu',
            '  hosts: olt-hml-02',
            '  vars:',
            '    vlan_id: 204',
            '    onu_profile: plano-500m',
            '    rollback_on_timeout: true',
            '  roles:',
            '    - olt_vlan',
            '    - onu_profile',
            '    - onu_provision',
            '```',
            '',
            'Se quiser, eu implemento o `rescue` com snapshot da configuração antes do commit e um teste com a OLT simulada fora do ar.',
          ].join('\n'),
          tokenCount: 392,
        },
        {
          role: 'user',
          createdAt: now - 3 * hour + 20 * min,
          content: 'Implementa o rollback e roda o cenário de timeout no laboratório.',
        },
        {
          role: 'assistant',
          createdAt: now - 2 * hour,
          reasoning:
            'O rollback precisa restaurar o snapshot da OLT quando o commit falha. Vou aplicar o bloco rescue e simular a OLT fora do ar para validar o caminho de exceção.',
          content: [
            'Rollback implementado e validado no laboratório. O cenário de timeout passou e a OLT voltou ao snapshot anterior.',
            '',
            '```yaml',
            '- name: provisionar_onu',
            '  hosts: olt-hml-02',
            '  vars:',
            '    snapshot_dir: /var/backups/olt/{{ inventory_hostname }}',
            '  tasks:',
            '    - ansible.builtin.include_role: { name: olt_snapshot }',
            '    - block:',
            '        - ansible.builtin.include_role: { name: olt_vlan }',
            '        - ansible.builtin.include_role: { name: onu_profile }',
            '        - ansible.builtin.include_role: { name: onu_provision }',
            '      rescue:',
            '        - ansible.builtin.include_role: { name: olt_rollback }',
            '        - ansible.builtin.fail:',
            '            msg: "Provisionamento revertido após falha no commit"',
            '```',
            '',
            '```text',
            'TASK [onu_provision : commit config] → timeout após 30s',
            'TASK [olt_rollback : restaurar snapshot] → ok (config restaurada)',
            'PLAY RECAP: olt-hml-02  ok=9  changed=2  failed=1 (rescue acionado)',
            '```',
            '',
            '**Antes de produção:** limitar o `forks` a 8 (a OLT derruba sessões SNMP acima disso) e habilitar o `--check` no dry-run do CI. Quer que eu já abra o PR com esses dois ajustes?',
          ].join('\n'),
          tokenCount: 441,
        },
      ],
    },

    // ── 4. Triagem em andamento (turno ao vivo no demo) ──────────────────────
    {
      summary: {
        id: DEMO_SESSION_IDS.triage,
        title: 'Triagem de alertas Zabbix — região Sul',
        source: 'native',
        createdAt: now - 26 * min,
        updatedAt: now - 1 * min,
        archived: false,
        model: 'claude:claude-opus-5-5',
        provider: 'anthropic',
        workspace: 'D:\\NOC\\runbooks',
        preview: 'Analisando 18 alertas correlacionados em 3 hosts da região Sul…',
      },
      messages: [
        {
          role: 'user',
          createdAt: now - 70 * 1000,
          content: 'Faça a triagem dos alertas críticos da região Sul e me diga o que está correlacionado.',
        },
      ],
    },

    // ── 5. Relatório arquivado ───────────────────────────────────────────────
    {
      summary: {
        id: DEMO_SESSION_IDS.capacity,
        title: 'Relatório de capacidade do backbone — 4º tri',
        source: 'native',
        createdAt: now - 4 * day,
        updatedAt: now - 3 * day,
        archived: true,
        model: 'google:gemini-3.1-pro',
        provider: 'google',
        workspace: 'D:\\NOC\\relatorios',
        preview: 'Consolidado o pico de 68% no enlace SP–RJ; sugiro antecipar o upgrade para fevereiro.',
      },
      messages: [
        {
          role: 'user',
          createdAt: now - 3 * day - 22 * min,
          content: 'Consolida a capacidade do backbone do 4º tri e aponta onde vamos saturar primeiro.',
        },
        {
          role: 'assistant',
          createdAt: now - 3 * day,
          reasoning:
            'Vou projetar a demanda dos últimos 90 dias por enlace, comparar com a capacidade contratada e destacar os enlaces acima de 60% de pico.',
          content: [
            'Consolidei o 4º tri a partir das séries de 5 min do coletor SNMP. O enlace **SP–RJ** é o primeiro a preocupar: pico de **68%** e crescimento de 9% no trimestre.',
            '',
            '| Enlace | Capacidade | Pico | Tendência | Saturação projetada |',
            '| --- | --- | --- | --- | --- |',
            '| SP–RJ | 100 Gbps | 68% | +9% / tri | abr/2027 |',
            '| RJ–BH | 100 Gbps | 54% | +4% / tri | set/2027 |',
            '| Curitiba–POA | 40 Gbps | 61% | +11% / tri | mai/2027 |',
            '| Recife–Fortaleza | 40 Gbps | 43% | +3% / tri | 2028 |',
            '',
            '**Recomendações**',
            '',
            '- Antecipar o upgrade de SP–RJ para **200 Gbps** em fevereiro (janela de 4 h).',
            '- Iniciar a negociação do enlace Curitiba–POA no 1º tri — o crescimento é o mais acelerado.',
            '- Manter o limite de alerta em 70% com aviso prévio em 60%.',
          ].join('\n'),
          tokenCount: 287,
        },
      ],
    },

    // ── 6. Código arquivado ──────────────────────────────────────────────────
    {
      summary: {
        id: DEMO_SESSION_IDS.snmp,
        title: 'Migração do collector SNMP para Go 1.24',
        source: 'native',
        createdAt: now - 8 * day,
        updatedAt: now - 6 * day,
        archived: true,
        model: 'openai:gpt-5.3-codex',
        provider: 'openai',
        workspace: 'D:\\PROJETO CONSOLIDADO\\zerith',
        preview: 'Testes de integração passaram; resta ajustar o timeout do pool de conexões.',
      },
      messages: [
        {
          role: 'user',
          createdAt: now - 6 * day - 35 * min,
          content: 'Roda os testes de integração do collector SNMP e me diz o que ainda falta para a migração.',
        },
        {
          role: 'assistant',
          createdAt: now - 6 * day,
          reasoning:
            'Vou rodar a suíte de integração do collector, revisar os avisos do linter e listar o que ainda bloqueia a migração para Go 1.24.',
          content: [
            'A suíte de integração passou em Go 1.24. Resta **um ajuste** antes de considerar a migração concluída: o timeout do pool de conexões.',
            '',
            '```go',
            '// collector/pool.go',
            '- pool := snmp.NewPool(snmp.WithWorkers(32), snmp.WithTimeout(2*time.Second))',
            '+ pool := snmp.NewPool(',
            '+     snmp.WithWorkers(16),',
            '+     snmp.WithTimeout(5*time.Second),',
            '+     snmp.WithRetry(2),',
            '+ )',
            '```',
            '',
            '```bash',
            '$ go test ./collector/... -tags=integration -count=1',
            'ok   zerith/collector        18.204s',
            'ok   zerith/collector/pool   6.911s',
            'ok   zerith/collector/olt    11.038s',
            '```',
            '',
            '- **Feito:** `go.mod` em 1.24, build reprodutível no CI e remoção do `golang.org/x/net` antigo.',
            '- **Falta:** subir o timeout para 5 s com retry 2 e validar contra a OLT de homologação.',
            '- **Risco:** com 32 workers a OLT de homologação recusa conexões em pico; 16 workers foi estável nos testes.',
          ].join('\n'),
          tokenCount: 342,
        },
      ],
    },
  ];

  const sessions: SessionSummary[] = [];
  const messages: Record<string, MessageView[]> = {};
  let msgId = 1000;
  for (const seed of seeds) {
    const list: MessageView[] = seed.messages.map((m) => {
      msgId += 1;
      return { ...m, id: m.id ?? msgId } as MessageView;
    });
    messages[seed.summary.id] = list;
    sessions.push({
      ...seed.summary,
      messageCount: list.length,
      running: false,
    });
  }
  return { sessions, messages };
}
