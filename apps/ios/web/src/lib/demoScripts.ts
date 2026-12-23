/**
 * Roteiros do DemoClient: cada turno simulado emite a mesma sequência de
 * eventos do runtime real (reasoning → step → tool_call/progress/result →
 * approval/question → delta → tasks/subagent/route/usage → done/failed/cancelled).
 *
 * O streaming é token a token (com pausas curtas) para a UI parecer viva.
 */

import type {
  ApprovalDecision,
  ApprovalEventData,
  DoneEventData,
  QuestionEventData,
  RouteInfo,
  SubagentEventData,
  TaskItem,
  UsageInfo,
} from './types';

export type DemoScriptKey = 'diagnostico' | 'code' | 'olt' | 'question' | 'error' | 'triagem' | 'rede';

export interface ScriptRun {
  key: DemoScriptKey;
  turnId: string;
  sessionId: string;
  userText: string;
  modelId: string;
  modelLabel: string;
  provider: string;
  accountId: string;
  workspace: string;
  /** Rótulo do provider exibido em avisos. */
  providerLabel: string;
}

export interface DemoTurnContext {
  readonly run: ScriptRun;
  isCancelled(): boolean;
  sleep(ms: number): Promise<void>;
  emit(type: string, data: any): void;
  streamReasoning(text: string): Promise<void>;
  streamText(text: string): Promise<void>;
  toolCall(id: string, name: string, args: Record<string, unknown>): void;
  toolProgress(id: string, tool: string, chunks: string[], delayMs?: number): Promise<void>;
  toolResult(id: string, name: string, ok: boolean, preview: string): void;
  approval(payload: ApprovalEventData): Promise<ApprovalDecision>;
  question(payload: QuestionEventData): Promise<string[]>;
  notice(text: string): void;
  subagent(payload: SubagentEventData): void;
  tasks(items: TaskItem[]): void;
  usage(payload: UsageInfo): void;
  route(payload: RouteInfo): void;
  done(payload: { text: string; stopReason?: string }): void;
}

/** Escolhe o roteiro pela mensagem (e um pouco pelo workspace/modelo). */
export function selectDemoScript(text: string, opts: { workspace?: string | null; model?: string | null } = {}): DemoScriptKey {
  const t = (text || '').toLowerCase();
  if (/simular (erro|falha)|for[cç]ar (erro|falha)|testar (o )?erro|quero ver (um )?erro/.test(t)) return 'error';
  if (
    /pergunt|qual (a |o )?(melhor|boa|janela)|qual (a |o )?janela|quais|janela de manuten|prefer|escolh|op[cç][õo]es|decid|agenda|confirm\w* comigo|validar comigo|me pergunte/.test(
      t,
    )
  ) {
    return 'question';
  }
  if (/\bospf\b/.test(t)) return 'rede';
  if (/(revis|review|\bpr\b|pull request|c[oó]digo|refator|\bbug\b|patch|\bdiff\b|typescript|fun[cç][aã]o|classe|teste unit|implement)/.test(t)) return 'code';
  if (/(\bolt\b|provision|workflow|playbook|automa[cç][aã]o|onu|vlan)/.test(t)) return 'olt';
  return 'diagnostico';
}

function clampDelay(ms: number): number {
  return Math.max(0, Math.min(ms, 5000));
}

export async function runDemoScript(ctx: DemoTurnContext): Promise<void> {
  switch (ctx.run.key) {
    case 'error':
      return runError(ctx);
    case 'question':
      return runQuestion(ctx);
    case 'code':
      return runCode(ctx);
    case 'rede':
      return runRede(ctx);
    case 'olt':
      return runOlt(ctx);
    case 'triagem':
      return runTriagem(ctx);
    case 'diagnostico':
    default:
      return runDiagnostico(ctx);
  }
}

// ── 1. Diagnóstico BGP (roteiro padrão) ─────────────────────────────────────
async function runDiagnostico(ctx: DemoTurnContext): Promise<void> {
  const { run } = ctx;
  ctx.emit('step', { n: 1 });
  ctx.emit('route', { accountId: run.accountId, provider: run.provider, model: run.modelId, attempts: 1 });

  await ctx.streamReasoning(
    'O relato é de oscilação em uma sessão eBGP no PoP Norte. Vou conferir o estado dos peers, o hold-time configurado e os logs do último flap antes de propor qualquer alteração na borda.',
  );
  if (ctx.isCancelled()) return;
  ctx.emit('skills_loaded', { names: ['diagnostico-bgp', 'runbook-noc'] });

  ctx.toolCall('tc-1', 'ssh_exec', {
    host: 'borda-pnorte-01',
    command: 'show bgp summary vrf INTERNET | include 64512|64513|64514',
  });
  await ctx.toolProgress(
    'tc-1',
    'ssh_exec',
    [
      'Conectando em borda-pnorte-01 (10.12.0.1)…\n',
      'BGP router identifier 10.12.0.1, local AS number 65001\n',
      'Neighbor        V         AS   MsgRcvd   MsgSent   TblVer  InQ OutQ Up/Down  State/PfxRcd\n',
      '203.0.113.42    4      64512        12        14        0    0    0 00:00:04 Idle\n',
      '203.0.113.46    4      64513     48120     47990   120411    0    0 3d02h   512\n',
      '203.0.113.50    4      64514     21844     21910   120411    0    0 11d04h  204\n',
    ],
    150,
  );
  if (ctx.isCancelled()) return;
  ctx.toolResult(
    'tc-1',
    'ssh_exec',
    true,
    'Neighbor 203.0.113.42 (AS 64512) Idle há 4 s; últimos flaps em 14:06:52 e 14:07:19.\nPeers 64513 e 64514 Established e estáveis.\nHold-time atual do peer 64512: 180 s.',
  );
  await ctx.sleep(260);
  if (ctx.isCancelled()) return;

  await ctx.streamReasoning(
    'A AS 64512 está em Idle enquanto os outros dois peers seguem Established. O hold-time de 180 s está alto e favorece a oscilação. Vou reduzir para 90 s e ativar um monitor de flap de 24 h — mudança reversível e restrita a esse peer.',
  );
  if (ctx.isCancelled()) return;

  ctx.emit('subagent', {
    id: 'sub-coletor-bgp',
    name: 'coletor-bgp',
    state: 'running',
    summary: 'Correlacionando flaps do peer com o histórico de interfaces do PoP Norte',
    model: 'Claude Sonnet 4.6',
  });
  await ctx.sleep(420);
  if (ctx.isCancelled()) return;

  ctx.emit('step', { n: 2 });
  ctx.toolCall('tc-2', 'exec', {
    command: 'python3 runbooks/bgp_guard.py --peer 203.0.113.42 --hold-time 90 --flap-monitor 24h',
    cwd: run.workspace,
    timeoutMs: 45000,
  });
  await ctx.toolProgress(
    'tc-2',
    'exec',
    [
      '$ python3 runbooks/bgp_guard.py --peer 203.0.113.42 --hold-time 90 --flap-monitor 24h\n',
      '→ validando acesso em borda-pnorte-01… ok\n',
      '→ peer 203.0.113.42 (AS 64512) selecionado\n',
      '→ hold-time atual: 180s · proposto: 90s\n',
      '→ aguardando aprovação para aplicar…\n',
    ],
    190,
  );
  if (ctx.isCancelled()) return;

  const decision = await ctx.approval({
    id: 101,
    tool: 'exec',
    summary:
      'Aplicar hold-time de 90 s e monitor de flap de 24 h no peer 203.0.113.42 (AS 64512) em borda-pnorte-01',
    always: 'network-change',
  });
  if (ctx.isCancelled()) return;
  await ctx.sleep(180);

  if (decision === 'deny') {
    ctx.toolResult('tc-2', 'exec', false, 'Ação negada pelo operador. Nenhuma alteração foi aplicada em borda-pnorte-01.');
    ctx.notice('Nada foi alterado no roteador. O peer segue em Idle e o monitor não foi ativado.');
    ctx.emit('subagent', {
      id: 'sub-coletor-bgp',
      name: 'coletor-bgp',
      state: 'cancelled',
      summary: 'Correlação interrompida: ação negada pelo operador',
      model: 'Claude Sonnet 4.6',
    });
    ctx.tasks([
      { id: 't1', sessionId: run.sessionId, subject: 'Coletar estado dos peers BGP', status: 'completed' },
      { id: 't2', sessionId: run.sessionId, subject: 'Aplicar hold-time de 90 s no peer AS 64512', status: 'cancelled' },
      { id: 't3', sessionId: run.sessionId, subject: 'Ativar monitor de flap por 24 h', status: 'cancelled' },
    ]);
    ctx.usage({ input: 1640, output: 218, cacheRead: 12040, cacheWrite: 0, ttftMs: 590, window: 200000 });
    ctx.done({
      text: [
        'Tudo bem — **não alterei nada** em `borda-pnorte-01`. O peer `203.0.113.42` continua em `Idle` e o hold-time segue em 180 s.',
        '',
        '**O que eu recomendo fazer em seguida**',
        '',
        '- Abrir chamado com a operadora citando os flaps de **14:06:52** e **14:07:19**.',
        '- Se quiser uma mudança mais conservadora, posso só ativar o monitor de flap, sem tocar no hold-time.',
        '- Posso deixar o comando pronto em `runbooks/bgp_guard.py` para você aplicar manualmente.',
        '',
        'É só me dizer qual caminho prefere que eu sigo daqui.',
      ].join('\n'),
    });
    return;
  }

  ctx.notice('Ação aprovada. Aplicando a alteração e aguardando a sessão normalizar…');
  await ctx.toolProgress(
    'tc-2',
    'exec',
    [
      '→ aprovação recebida · aplicando hold-time 90s… ok\n',
      '→ aguardando sessão Established… ',
      'ok (4s)\n',
      '→ monitor flap-64512 ativo por 24h\n',
    ],
    300,
  );
  if (ctx.isCancelled()) return;
  ctx.toolResult(
    'tc-2',
    'exec',
    true,
    '✓ hold-time 180s → 90s\n✓ neighbor 203.0.113.42 Established (uptime 00:04:12)\n✓ 418 prefixos recebidos\n✓ monitor flap-64512 ativo por 24h',
  );
  await ctx.sleep(220);
  if (ctx.isCancelled()) return;

  ctx.tasks([
    { id: 't1', sessionId: run.sessionId, subject: 'Coletar estado dos peers BGP', status: 'completed' },
    { id: 't2', sessionId: run.sessionId, subject: 'Aplicar hold-time de 90 s no peer AS 64512', status: 'completed' },
    { id: 't3', sessionId: run.sessionId, subject: 'Monitorar flaps por 24 h', status: 'in_progress' },
  ]);
  await ctx.sleep(180);
  if (ctx.isCancelled()) return;
  ctx.emit('subagent', {
    id: 'sub-coletor-bgp',
    name: 'coletor-bgp',
    state: 'done',
    summary: 'Nenhum flap de interface correlacionado no período; indício de instabilidade no enlace da operadora',
    model: 'Claude Sonnet 4.6',
  });
  ctx.emit('token_saved', { tool: 'exec', beforeBytes: 18420, afterBytes: 3200 });
  await ctx.sleep(160);
  if (ctx.isCancelled()) return;

  const finalText = [
    'A sessão com a **AS 64512** normalizou. O hold-time caiu de 180 s para 90 s e o peer voltou a `Established` às 14:21, já recebendo os **418 prefixos**.',
    '',
    '**O que encontrei**',
    '',
    '| Verificação | Antes | Depois |',
    '| --- | --- | --- |',
    '| Estado do peer `203.0.113.42` | Idle (14:07) | Established |',
    '| Hold-time | 180 s | 90 s |',
    '| Prefixos recebidos | 0 | 418 |',
    '| Monitor de flap | — | ativo por 24 h |',
    '',
    '**O que foi aplicado**',
    '',
    '```bash',
    'python3 runbooks/bgp_guard.py \\',
    '  --peer 203.0.113.42 \\',
    '  --hold-time 90 --flap-monitor 24h',
    '```',
    '',
    '- O `hold-time` menor acelera a detecção de queda sem derrubar a sessão.',
    '- O monitor `flap-64512` acompanha o peer por 24 h e avisa aqui se houver nova oscilação.',
    '- Os peers das AS 64513 e 64514 não foram tocados.',
    '',
    'O subagente `coletor-bgp` não achou flap de interface no período — o padrão aponta para o enlace da operadora. Se o peer cair de novo antes das 15h, o próximo passo é revisar o `route-map` de entrada.',
  ].join('\n');

  await ctx.streamText(finalText);
  if (ctx.isCancelled()) return;
  await ctx.sleep(220);
  if (ctx.isCancelled()) return;
  ctx.usage({ input: 1842, output: 386, cacheRead: 12040, cacheWrite: 0, ttftMs: 640, window: 200000 });
  await ctx.sleep(150);

  ctx.done({ text: finalText });
}

// ── Rede: vários equipamentos no mesmo pedido ──────────────────────────────
async function runRede(ctx: DemoTurnContext): Promise<void> {
  const calls: [string, Record<string, unknown>, string][] = [
    ['net_connect', { device: 'acme/core' }, 'term-1 conectado via ssh a acme/core (192.0.2.1, vendor=cisco_iosxe, role=core)'],
    ['net_connect', { device: 'acme/borda' }, 'term-2 conectado via ssh a acme/borda (192.0.2.2, vendor=mikrotik_router_os, role=edge)'],
    [
      'terminal_batch',
      { id: 'term-1', commands: ['show ip ospf neighbor', 'show ip ospf interface brief', 'show ip route ospf'] },
      '### show ip ospf neighbor\n10.255.0.2  1  FULL/DR  00:00:35  10.9.9.2  Te0/0/1\n### show ip ospf interface brief\nTe0/0/1  1  0  10.9.9.1/30  1  BDR  1/1',
    ],
    ['terminal_send', { id: 'term-2', input: '/routing ospf interface print detail' }, 'interface=sfp1 network-type=ptp state=point-to-point'],
  ];
  ctx.emit('step', { n: 1 });
  await ctx.streamReasoning('Se a adjacência sobe e as rotas não entram, começo pelo tipo de rede dos dois lados.');
  for (const [i, [name, args, result]] of calls.entries()) {
    if (ctx.isCancelled()) return;
    const id = `rede-${i}`;
    ctx.toolCall(id, name, args);
    await ctx.toolProgress(id, name, result.split(/(?<=\n)/), 350);
    if (ctx.isCancelled()) return;
    ctx.toolResult(id, name, true, result);
  }
  const text = 'A adjacência está `FULL`, mas o **tipo de rede é diferente**: broadcast no core e ponto a ponto na borda. Por isso o core descarta as rotas.';
  await ctx.streamText(text);
  if (ctx.isCancelled()) return;
  ctx.done({ text });
}

// ── 2. Revisão de código ────────────────────────────────────────────────────
async function runCode(ctx: DemoTurnContext): Promise<void> {
  const { run } = ctx;
  ctx.emit('step', { n: 1 });
  ctx.emit('route', { accountId: run.accountId, provider: run.provider, model: run.modelId, attempts: 1 });

  await ctx.streamReasoning(
    'Vou revisar o fluxo de refresh do cache com foco em concorrência, expiração e vazamento de segredos. Primeiro leio o trecho atual e depois comparo com os testes existentes.',
  );
  if (ctx.isCancelled()) return;
  ctx.emit('skills_loaded', { names: ['revisao-de-codigo', 'typescript'] });

  ctx.toolCall('tc-1', 'read_file', {
    path: 'packages/gateway/src/session-cache.ts',
    lines: '41-96',
  });
  await ctx.toolProgress('tc-1', 'read_file', ['Lendo packages/gateway/src/session-cache.ts (linhas 41–96)…\n'], 220);
  if (ctx.isCancelled()) return;
  ctx.toolResult(
    'tc-1',
    'read_file',
    true,
    "export async function getSession(key: string) {\n  const entry = cache.get(key);\n  if (entry && entry.expiresAt > Date.now()) return entry.token;\n  const token = await refreshToken(entry.refreshToken); // sem lock\n  cache.set(key, { ...entry, token, expiresAt: Date.now() + TTL });\n  return token;\n}\n\n// trace.ts: logger.debug('req', { headers: req.headers })",
  );
  await ctx.sleep(340);
  if (ctx.isCancelled()) return;

  await ctx.streamReasoning(
    'Há uma condição de corrida clara: duas chamadas concorrentes renovam o token e a segunda sobrescreve a primeira. Também notei que entradas expiradas continuam servidas por até 30 s e que o header Authorization aparece no trace de debug. Vou propor um patch com lock por chave.',
  );
  if (ctx.isCancelled()) return;

  ctx.emit('subagent', {
    id: 'sub-revisor',
    name: 'revisor-seguranca',
    state: 'running',
    summary: 'Checando exposição de tokens em logs e respostas de erro',
    model: 'Claude Sonnet 4.6',
  });
  await ctx.sleep(360);
  if (ctx.isCancelled()) return;

  ctx.emit('step', { n: 2 });
  ctx.toolCall('tc-2', 'apply_patch', {
    file: 'packages/gateway/src/session-cache.ts',
    summary: 'Mover o refresh para within-lock e invalidar entradas a menos de 5 s de expirar',
  });
  await ctx.toolProgress(
    'tc-2',
    'apply_patch',
    ['Preparando patch em packages/gateway/src/session-cache.ts…\n', '→ +11 −4 linhas · aguardando aprovação\n'],
    220,
  );
  if (ctx.isCancelled()) return;

  const decision = await ctx.approval({
    id: 201,
    tool: 'edit',
    summary: 'Aplicar patch em packages/gateway/src/session-cache.ts: mover o refresh do token para dentro do mutex por chave e renovar entradas a menos de 5 s de expirar',
    always: 'workspace-write',
  });
  if (ctx.isCancelled()) return;
  await ctx.sleep(180);

  if (decision === 'deny') {
    ctx.toolResult('tc-2', 'apply_patch', false, 'Patch não aplicado: ação negada pelo operador. Nenhum arquivo foi modificado.');
    ctx.notice('O patch não foi aplicado. O código em session-cache.ts permanece como estava.');
    ctx.emit('subagent', {
      id: 'sub-revisor',
      name: 'revisor-seguranca',
      state: 'cancelled',
      summary: 'Revisão de segurança interrompida: patch negado',
      model: 'Claude Sonnet 4.6',
    });
    ctx.tasks([
      { id: 't1', sessionId: run.sessionId, subject: 'Ler fluxo de refresh do token', status: 'completed' },
      { id: 't2', sessionId: run.sessionId, subject: 'Aplicar patch com lock por chave', status: 'cancelled' },
      { id: 't3', sessionId: run.sessionId, subject: 'Rodar testes do session-cache', status: 'pending' },
    ]);
    ctx.usage({ input: 2120, output: 244, cacheRead: 8400, cacheWrite: 0, ttftMs: 710, window: 200000 });
    ctx.done({
      text: [
        'Sem problemas — **não apliquei o patch**. O PR #482 continua como estava, com o achado bloqueante em aberto.',
        '',
        '**Achados que seguem valendo**',
        '',
        '| Severidade | Local | Problema |',
        '| --- | --- | --- |',
        '| Alta | `refreshToken()` | Duas chamadas concorrentes renovam o token e a segunda sobrescreve a primeira |',
        '| Média | `getSession()` | Entrada expirada continua servida por até 30 s |',
        '| Baixa | `trace.ts` | Header `Authorization` aparece no log de debug |',
        '',
        'Posso deixar o diff sugerido como comentário no PR, sem alterar arquivos. É só pedir.',
      ].join('\n'),
    });
    return;
  }

  ctx.notice('Patch aprovado. Aplicando e rodando a suíte do session-cache…');
  await ctx.toolProgress(
    'tc-2',
    'apply_patch',
    ['✓ patch aplicado em session-cache.ts (+11 −4)\n', '→ executando pnpm test session-cache…\n', '→ 18 testes coletados\n', '→ 18 passaram (0 falhas)\n'],
    240,
  );
  if (ctx.isCancelled()) return;
  ctx.toolResult(
    'tc-2',
    'apply_patch',
    true,
    '✓ packages/gateway/src/session-cache.ts atualizado (+11 −4)\n✓ pnpm test session-cache: Test Files 1 passed (1) · Tests 18 passed (18)\n✓ novo teste: refresh concorrente renova uma única vez',
  );
  await ctx.sleep(220);
  if (ctx.isCancelled()) return;

  ctx.tasks([
    { id: 't1', sessionId: run.sessionId, subject: 'Ler fluxo de refresh do token', status: 'completed' },
    { id: 't2', sessionId: run.sessionId, subject: 'Aplicar patch com lock por chave', status: 'completed' },
    { id: 't3', sessionId: run.sessionId, subject: 'Rodar testes do session-cache', status: 'completed' },
  ]);
  await ctx.sleep(160);
  if (ctx.isCancelled()) return;
  ctx.emit('subagent', {
    id: 'sub-revisor',
    name: 'revisor-seguranca',
    state: 'done',
    summary: 'Nenhum token exposto em logs; sugiro mascarar o header Authorization no trace',
    model: 'Claude Sonnet 4.6',
  });
  await ctx.sleep(160);
  if (ctx.isCancelled()) return;

  const finalText = [
    'Encontrei uma **condição de corrida** no refresh do token e já apliquei o patch. O PR #482 está liberado para merge.',
    '',
    '**Achados**',
    '',
    '| Severidade | Local | Problema |',
    '| --- | --- | --- |',
    '| Alta | `refreshToken()` | Duas chamadas concorrentes renovam o token e a segunda sobrescreve a primeira |',
    '| Média | `getSession()` | Entrada expirada continua servida por até 30 s |',
    '| Baixa | `trace.ts` | Header `Authorization` aparece no log de debug |',
    '',
    '**Patch aplicado**',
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
    '```bash',
    '$ pnpm test session-cache',
    ' ✓ refresh concorrente renova uma única vez',
    ' ✓ entrada a menos de 5s é renovada antes de ser servida',
    ' Test Files  1 passed (1)',
    '      Tests  18 passed (18)',
    '```',
    '',
    '- O refresh agora acontece **uma vez por chave**, dentro de um lock em processo.',
    '- Entradas a menos de 5 s de expirar são renovadas antes de serem servidas.',
    '- O teste novo cobre exatamente o cenário do achado. O `trace.ts` ficou como pendência não bloqueante.',
  ].join('\n');
  await ctx.streamText(finalText);
  if (ctx.isCancelled()) return;
  await ctx.sleep(200);
  if (ctx.isCancelled()) return;
  ctx.usage({ input: 2120, output: 412, cacheRead: 8400, cacheWrite: 0, ttftMs: 710, window: 200000 });
  await ctx.sleep(140);
  ctx.done({ text: finalText });
}

// ── 3. OLT / automação ──────────────────────────────────────────────────────
async function runOlt(ctx: DemoTurnContext): Promise<void> {
  const { run } = ctx;
  ctx.emit('step', { n: 1 });
  ctx.emit('route', { accountId: run.accountId, provider: run.provider, model: run.modelId, attempts: 1 });

  await ctx.streamReasoning(
    'Vou conferir o playbook e os papéis do Ansible do laboratório OLT-HML-02, com atenção ao caminho de rollback quando a OLT não responde ao commit.',
  );

  ctx.toolCall('tc-1', 'read_file', { path: 'D:\\NOC\\automacao-olt\\playbooks\\provisionar-onu.yaml' });
  await ctx.toolProgress('tc-1', 'read_file', ['Lendo playbook provisionar-onu.yaml…\n', '→ 3 roles encontradas: olt_vlan, onu_profile, onu_provision\n'], 200);
  if (ctx.isCancelled()) return;
  ctx.toolResult(
    'tc-1',
    'read_file',
    true,
    'roles: [olt_vlan, onu_profile, onu_provision]\nvars: vlan_id=204, onu_profile=plano-500m\n# ausente: bloco rescue / snapshot antes do commit\n# ausente: forks máximo e --check no CI',
  );
  await ctx.sleep(300);
  if (ctx.isCancelled()) return;

  await ctx.streamReasoning(
    'O playbook cobre VLAN, perfil ONU e provisionamento, mas não tem snapshot nem rescue. Vou rodar o ensaio no laboratório com três ONUs de teste e rollback automático em caso de timeout — qualquer alteração fica restrita ao OLT-HML-02.',
  );
  if (ctx.isCancelled()) return;

  ctx.emit('subagent', {
    id: 'sub-validador',
    name: 'validador-de-config',
    state: 'running',
    summary: 'Conferindo idempotência de VLAN e perfil ONU no laboratório',
    model: 'Claude Sonnet 4.6',
  });
  await ctx.sleep(320);
  if (ctx.isCancelled()) return;

  ctx.emit('step', { n: 2 });
  ctx.toolCall('tc-2', 'exec', {
    command: 'ansible-playbook playbooks/provisionar-onu.yaml -i inventories/hml.yml --limit olt-hml-02 --check',
    cwd: run.workspace,
  });
  await ctx.toolProgress(
    'tc-2',
    'exec',
    [
      '$ ansible-playbook playbooks/provisionar-onu.yaml -i inventories/hml.yml --limit olt-hml-02 --check\n',
      '→ PLAY [provisionar_onu] · hosts: olt-hml-02\n',
      '→ TASK [olt_vlan : garantir VLAN 204] … ok\n',
      '→ TASK [onu_profile : aplicar perfil plano-500m] … ok\n',
      '→ aguardando aprovação para executar o commit no laboratório…\n',
    ],
    190,
  );
  if (ctx.isCancelled()) return;

  const decision = await ctx.approval({
    id: 301,
    tool: 'exec',
    summary: 'Executar o playbook de provisionamento no laboratório OLT-HML-02 (3 ONUs de teste, rollback automático em falha)',
    always: 'lab-olt',
  });
  if (ctx.isCancelled()) return;
  await ctx.sleep(160);

  if (decision === 'deny') {
    ctx.toolResult('tc-2', 'exec', false, 'Execução negada pelo operador. Nenhuma configuração foi enviada ao OLT-HML-02.');
    ctx.notice('O laboratório não foi alterado. O playbook segue sem o bloco de rollback.');
    ctx.emit('subagent', {
      id: 'sub-validador',
      name: 'validador-de-config',
      state: 'cancelled',
      summary: 'Validação interrompida: execução negada',
      model: 'Claude Sonnet 4.6',
    });
    ctx.usage({ input: 1580, output: 196, cacheRead: 6200, cacheWrite: 0, ttftMs: 540, window: 200000 });
    ctx.done({
      text: [
        'Certo — **não executei nada** no `OLT-HML-02`. O laboratório segue intacto e o playbook continua sem o bloco de rollback.',
        '',
        '**O que já está mapeado**',
        '',
        '| Etapa | Situação |',
        '| --- | --- |',
        '| VLAN 204 e perfil `plano-500m` | cobertos e idempotentes |',
        '| Rollback em timeout | ausente: falta `rescue` com snapshot |',
        '| Dry-run no CI | ausente: falta `--check` no workflow |',
        '',
        'Posso preparar o PR só com o `rescue` e o snapshot, sem executar nada. Quer que eu faça assim?',
      ].join('\n'),
    });
    return;
  }

  ctx.notice('Execução aprovada. Rodando o playbook no laboratório com rollback habilitado…');
  await ctx.toolProgress(
    'tc-2',
    'exec',
    [
      '→ commit aplicado em olt-hml-02\n',
      '→ provisionando ONU-01… ok · ONU-02… ok · ONU-03… ok\n',
      '→ simulando timeout da OLT (para validar rollback)…\n',
      '→ rescue acionado · snapshot restaurado · config íntegra\n',
    ],
    260,
  );
  if (ctx.isCancelled()) return;
  ctx.toolResult(
    'tc-2',
    'exec',
    true,
    'PLAY RECAP: olt-hml-02  ok=11 changed=3 failed=1 (rescue acionado)\n✓ VLAN 204 garantida (reaproveitada)\n✓ perfil plano-500m aplicado em 3 ONUs de teste\n✓ rollback restaurou o snapshot após timeout simulado',
  );
  await ctx.sleep(200);
  if (ctx.isCancelled()) return;

  ctx.tasks([
    { id: 't1', sessionId: run.sessionId, subject: 'Revisar playbook e papéis do Ansible', status: 'completed' },
    { id: 't2', sessionId: run.sessionId, subject: 'Implementar rescue com snapshot da OLT', status: 'completed' },
    { id: 't3', sessionId: run.sessionId, subject: 'Validar cenário de timeout no laboratório', status: 'completed' },
    { id: 't4', sessionId: run.sessionId, subject: 'Abrir PR com forks=8 e --check no CI', status: 'pending' },
  ]);
  await ctx.sleep(140);
  if (ctx.isCancelled()) return;
  ctx.emit('subagent', {
    id: 'sub-validador',
    name: 'validador-de-config',
    state: 'done',
    summary: 'Idempotência confirmada; snapshot restaurado sem resíduos de configuração',
    model: 'Claude Sonnet 4.6',
  });
  await ctx.sleep(140);
  if (ctx.isCancelled()) return;

  const finalText = [
    'O playbook está pronto para o laboratório. O ensaio passou com **VLAN, perfil ONU e rollback** — e o cenário de timeout restaurou o snapshot sem resíduos.',
    '',
    '| Etapa | Status | Observação |',
    '| --- | --- | --- |',
    '| Garantir VLAN 204 | ok | já existia, foi reaproveitada |',
    '| Aplicar perfil `plano-500m` | ok | 3 ONUs de teste provisionadas |',
    '| Rollback em timeout | ok | rescue acionado e config restaurada |',
    '| Dry-run no CI | pendente | falta `--check` no workflow |',
    '',
    '```yaml',
    '- name: provisionar_onu',
    '  hosts: olt-hml-02',
    '  vars:',
    '    vlan_id: 204',
    '    onu_profile: plano-500m',
    '    snapshot_dir: /var/backups/olt/{{ inventory_hostname }}',
    '  tasks:',
    '    - ansible.builtin.include_role: { name: olt_snapshot }',
    '    - block:',
    '        - ansible.builtin.include_role: { name: olt_vlan }',
    '        - ansible.builtin.include_role: { name: onu_profile }',
    '        - ansible.builtin.include_role: { name: onu_provision }',
    '      rescue:',
    '        - ansible.builtin.include_role: { name: olt_rollback }',
    '```',
    '',
    '**Antes de produção:** limitar o `forks` a 8 (a OLT derruba sessões SNMP acima disso) e habilitar o `--check` no dry-run do CI. Quer que eu já abra o PR com os dois ajustes?',
  ].join('\n');
  await ctx.streamText(finalText);
  if (ctx.isCancelled()) return;
  await ctx.sleep(200);
  if (ctx.isCancelled()) return;
  ctx.usage({ input: 1580, output: 398, cacheRead: 6200, cacheWrite: 0, ttftMs: 540, window: 200000 });
  await ctx.sleep(140);
  ctx.done({ text: finalText });
}

// ── 4. Pergunta (ask_user) ──────────────────────────────────────────────────
async function runQuestion(ctx: DemoTurnContext): Promise<void> {
  const { run } = ctx;
  ctx.emit('step', { n: 1 });
  ctx.emit('route', { accountId: run.accountId, provider: run.provider, model: run.modelId, attempts: 1 });

  await ctx.streamReasoning(
    'Antes de montar a janela de manutenção, preciso de três decisões do operador: horário, escopo da alteração e avisos que devem ser disparados. Vou perguntar de forma estruturada para registrar as respostas no runbook.',
  );
  if (ctx.isCancelled()) return;

  await ctx.streamText('Antes de preparar a janela, preciso confirmar três pontos com você:');
  if (ctx.isCancelled()) return;
  await ctx.sleep(180);
  if (ctx.isCancelled()) return;

  const answers = await ctx.question({
    id: 401,
    questions: [
      {
        header: 'Janela de manutenção',
        question: 'Qual janela você prefere para aplicar a mudança no PoP Norte?',
        multiSelect: false,
        options: [
          { label: 'Hoje, 23h–00h', description: 'Menor tráfego agora, mas exige plantão noturno.' },
          { label: 'Amanhã, 04h–05h', description: 'Vale de manutenção já aprovado com a operadora.' },
          { label: 'Sábado, 02h–04h', description: 'Janela mais longa, porém com menos gente de suporte.' },
        ],
      },
      {
        header: 'Escopo da alteração',
        question: 'O que deve entrar nesta janela?',
        multiSelect: false,
        options: [
          { label: 'Apenas hold-time e monitor de flap', description: 'Mudança mínima e reversível em um comando.' },
          { label: 'Também revisar o route-map de entrada', description: 'Exige backup da configuração atual e teste de prefixos.' },
        ],
      },
      {
        header: 'Avisos prévios',
        question: 'Quais avisos devem ser enviados antes da janela?',
        multiSelect: true,
        options: [
          { label: 'Avisar plantão no grupo de NOC', description: 'Mensagem automática 30 minutos antes.' },
          { label: 'Abrir chamado na operadora', description: 'Registrar a janela no protocolo atual.' },
        ],
      },
    ],
  });
  if (ctx.isCancelled()) return;
  await ctx.sleep(260);
  if (ctx.isCancelled()) return;

  ctx.emit('subagent', {
    id: 'sub-runbook',
    name: 'redator-de-runbook',
    state: 'running',
    summary: 'Montando o checklist da janela com as respostas recebidas',
    model: 'Claude Sonnet 4.6',
  });
  ctx.tasks([
    { id: 't1', sessionId: run.sessionId, subject: 'Confirmar janela, escopo e avisos', status: 'completed' },
    { id: 't2', sessionId: run.sessionId, subject: 'Preparar runbook janela-bgp-pnorte.md', status: 'in_progress' },
    { id: 't3', sessionId: run.sessionId, subject: 'Disparar avisos 30 min antes', status: 'pending' },
  ]);
  await ctx.sleep(420);
  if (ctx.isCancelled()) return;

  ctx.emit('subagent', {
    id: 'sub-runbook',
    name: 'redator-de-runbook',
    state: 'done',
    summary: 'Runbook gerado com checklist de aplicação e reversão em um comando',
    model: 'Claude Sonnet 4.6',
  });

  const answerLines = answers.length
    ? answers.map((a) => `- ${a}`).join('\n')
    : '- Nenhuma preferência registrada — sigo com a recomendação padrão (amanhã, 04h–05h).';
  const finalText = [
    'Anotado. Vou preparar a mudança com estas escolhas:',
    '',
    answerLines,
    '',
    '**O que já está pronto**',
    '',
    '- Runbook `janela-bgp-pnorte.md` com passo a passo, critérios de sucesso e reversão em um comando.',
    '- Checklist de validação: peer `Established`, 418 prefixos recebidos e ausência de flaps por 30 min.',
    '- Plano de reversão: restaurar o hold-time de 180 s e encerrar o monitor `flap-64512`.',
    '',
    'Te aviso aqui **30 minutos antes** do início e assim que a sessão voltar a `Established`. Se precisar mudar algo, é só responder nesta conversa.',
  ].join('\n');

  await ctx.streamText(finalText);
  if (ctx.isCancelled()) return;
  await ctx.sleep(220);
  if (ctx.isCancelled()) return;
  ctx.usage({ input: 1310, output: 274, cacheRead: 4800, cacheWrite: 0, ttftMs: 480, window: 200000 });
  await ctx.sleep(140);
  ctx.done({ text: finalText });
}

// ── 5. Erro simulado (para validar o estado de falha) ───────────────────────
async function runError(ctx: DemoTurnContext): Promise<void> {
  const { run } = ctx;
  ctx.emit('step', { n: 1 });
  ctx.emit('route', { accountId: run.accountId, provider: run.provider, model: run.modelId, attempts: 2 });
  await ctx.streamReasoning('Vou consultar o provedor para responder. Se a chamada falhar, mostro o erro de forma clara sem perder a sua mensagem.');
  if (ctx.isCancelled()) return;
  await ctx.streamText('Vou tentar consultar o provedor agora…');
  if (ctx.isCancelled()) return;
  await ctx.sleep(650);
  if (ctx.isCancelled()) return;
  ctx.emit('failed', {
    turnId: run.turnId,
    sessionId: run.sessionId,
    message: `O provedor ${run.providerLabel} recusou a requisição (429): limite de taxa atingido. Tente novamente em alguns instantes.`,
  });
}

// ── 6. Triagem Zabbix (turno que já está rodando ao abrir o demo) ───────────
async function runTriagem(ctx: DemoTurnContext): Promise<void> {
  const { run } = ctx;
  ctx.emit('step', { n: 1 });
  ctx.emit('route', { accountId: run.accountId, provider: run.provider, model: run.modelId, attempts: 1 });

  await ctx.streamReasoning(
    'Os alertas da região Sul chegaram em cascata: latência no agregador de Curitiba, perda de pacotes em Joinville e queda de dois enlaces ópticos. Vou correlacionar os horários e verificar se existe um ponto comum antes de sugerir qualquer ação.',
  );
  if (ctx.isCancelled()) return;
  ctx.emit('skills_loaded', { names: ['triagem-zabbix', 'correlacao-alertas'] });

  ctx.toolCall('tc-1', 'zabbix_query', {
    hostGroup: 'Região Sul',
    severity: '>= High',
    window: '30m',
    limit: 50,
  });
  await ctx.sleep(500);
  if (ctx.isCancelled()) return;
  await ctx.toolProgress(
    'tc-1',
    'zabbix_query',
    [
      'Consultando Zabbix (grupo Região Sul, severidade ≥ Alta, últimos 30 min)…\n',
      '→ 18 problemas ativos em 7 hosts\n',
      '→ agg-ctb-01: 6 · olt-jve-02: 5 · dwdm-sul-03: 3 · log-srv-04/05: 4\n',
      '→ primeira ocorrência: 14:06:48\n',
    ],
    260,
  );
  if (ctx.isCancelled()) return;
  ctx.toolResult(
    'tc-1',
    'zabbix_query',
    true,
    '18 problemas ativos · 14 deles em 3 hosts (agg-ctb-01, olt-jve-02, dwdm-sul-03)\nInício comum: 14:06:48–14:07:10\n4 alertas de disco em log-srv-04 e log-srv-05 sem relação aparente',
  );
  await ctx.sleep(380);
  if (ctx.isCancelled()) return;

  await ctx.streamReasoning(
    'Três hosts concentram 14 dos 18 alertas e todos começam entre 14:06:48 e 14:07:10 — dois minutos antes do flap de BGP no PoP Norte. Isso aponta para uma causa única no transporte, não para falhas independentes. Vou comparar com o histórico de flaps do runbook.',
  );
  if (ctx.isCancelled()) return;

  ctx.toolCall('tc-2', 'read_file', { path: 'D:\\NOC\\runbooks\\correlacao-alertas.md' });
  await ctx.toolProgress('tc-2', 'read_file', ['Lendo runbook correlação-alertas.md…\n', '→ regra 3: eventos em janela de 90 s com início comum → causa única provável\n'], 220);
  if (ctx.isCancelled()) return;
  ctx.toolResult(
    'tc-2',
    'read_file',
    true,
    'Regra 3 — eventos em até 90 s com início comum e hosts de camadas diferentes: tratar como causa única de transporte.\nRunbook: notificar plantão, silenciar alertas derivados por 30 min e manter monitor de flap ativo.',
  );
  await ctx.sleep(320);
  if (ctx.isCancelled()) return;

  ctx.emit('subagent', {
    id: 'sub-correlacao',
    name: 'analista-de-correlação',
    state: 'running',
    summary: 'Comparando eventos do Zabbix com o histórico de flaps do PoP Norte',
    model: 'Claude Sonnet 4.6',
  });
  ctx.tasks([
    { id: 't1', sessionId: run.sessionId, subject: 'Coletar alertas da região Sul', status: 'completed' },
    { id: 't2', sessionId: run.sessionId, subject: 'Correlacionar horários com incidentes de transporte', status: 'in_progress' },
    { id: 't3', sessionId: run.sessionId, subject: 'Confirmar enlaces ópticos com a operadora', status: 'pending' },
    { id: 't4', sessionId: run.sessionId, subject: 'Preparar resumo para o plantão', status: 'pending' },
  ]);
  await ctx.sleep(1500);
  if (ctx.isCancelled()) return;
  ctx.emit('subagent', {
    id: 'sub-correlacao',
    name: 'analista-de-correlação',
    state: 'done',
    summary: '14 de 18 alertas correlacionam com o flap de BGP das 14:06; 4 são de disco e independentes',
    model: 'Claude Sonnet 4.6',
  });
  ctx.emit('tasks', {
    items: [
      { id: 't1', sessionId: run.sessionId, subject: 'Coletar alertas da região Sul', status: 'completed' },
      { id: 't2', sessionId: run.sessionId, subject: 'Correlacionar horários com incidentes de transporte', status: 'completed' },
      { id: 't3', sessionId: run.sessionId, subject: 'Confirmar enlaces ópticos com a operadora', status: 'completed' },
      { id: 't4', sessionId: run.sessionId, subject: 'Preparar resumo para o plantão', status: 'in_progress' },
    ],
  });
  await ctx.sleep(520);
  if (ctx.isCancelled()) return;

  const finalText = [
    'A triagem indica **uma causa única**, não 18 incidentes independentes: os alertas começam às **14:06** e coincidem com o flap de BGP no PoP Norte.',
    '',
    '| Origem | Hosts | Alertas | Situação |',
    '| --- | --- | --- | --- |',
    '| Agregador Curitiba | `agg-ctb-01` | 6 | latência 180 ms → 42 ms |',
    '| Acesso Joinville | `olt-jve-02` | 5 | perda de pacotes 4,2% → 0,1% |',
    '| Enlace óptico | `dwdm-sul-03` | 3 | sinal normalizado às 14:19 |',
    '| Servidores de log | `log-srv-04/05` | 4 | disco em 91% — independente |',
    '',
    '**Linha do tempo**',
    '',
    '- **14:06** — flap de BGP no PoP Norte (AS 64512).',
    '- **14:07** — latência e perda disparam em cascata na região Sul.',
    '- **14:19** — sessão reestabelecida; métricas voltam ao normal.',
    '',
    '**Ações recomendadas**',
    '',
    '- Silenciar os 14 alertas derivados por 30 min, mantendo o monitor de flap ativo.',
    '- Abrir um ticket separado para o disco dos servidores de log — não tem relação com o incidente.',
    '- Avisar o plantão de que a região Sul está normalizada desde 14:19.',
  ].join('\n');
  await ctx.streamText(finalText);
  if (ctx.isCancelled()) return;
  await ctx.sleep(240);
  if (ctx.isCancelled()) return;
  ctx.tasks([
    { id: 't1', sessionId: run.sessionId, subject: 'Coletar alertas da região Sul', status: 'completed' },
    { id: 't2', sessionId: run.sessionId, subject: 'Correlacionar horários com incidentes de transporte', status: 'completed' },
    { id: 't3', sessionId: run.sessionId, subject: 'Confirmar enlaces ópticos com a operadora', status: 'completed' },
    { id: 't4', sessionId: run.sessionId, subject: 'Preparar resumo para o plantão', status: 'completed' },
  ]);
  await ctx.sleep(160);
  if (ctx.isCancelled()) return;
  ctx.usage({ input: 2410, output: 448, cacheRead: 16200, cacheWrite: 0, ttftMs: 720, window: 200000 });
  await ctx.sleep(160);
  ctx.done({ text: finalText });
}

// (evita TS reclamar de import não usado em builds futuros)
export type { DoneEventData };
