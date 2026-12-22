// Testes puros do narrador determinístico do Modo de Voz.
// Rodar com: node --test apps/ios/web/tests/voiceNarration.test.mjs (Node >= 23, TS stripping nativo).
import test from 'node:test';
import assert from 'node:assert/strict';

import {
  VoiceNarrator,
  approvalSpeech,
  describeToolCall,
  formatFixedStatusCue,
  normalizeSpeech,
  sanitizeSpeechText,
} from '../src/lib/voiceNarration.ts';

function makeNarrator(mode = 'balanced') {
  let now = 0;
  const narrator = new VoiceNarrator(
    () => now,
    () => mode,
  );
  narrator.beginTurn('turn-1', 0);
  return {
    narrator,
    setNow: (v) => {
      now = v;
    },
    advance: (ms) => {
      now += ms;
      return now;
    },
    now: () => now,
  };
}

test('describeToolCall usa alvo seguro e não vaza comando/segredo', () => {
  const net = describeToolCall('net_connect', { device: 'OLT-CENTRO' });
  assert.ok(net);
  assert.equal(net.toolLabel, 'Equipamento');
  assert.equal(net.target, 'OLT-CENTRO');
  assert.equal(net.text, 'Conectando a OLT-CENTRO.');
  assert.equal(net.visualStatus, 'Conectando a OLT-CENTRO');

  const ssh = describeToolCall('run_command', { command: 'ssh root@10.0.0.5 senha=abc123' });
  assert.ok(ssh);
  assert.equal(ssh.target, '10.0.0.5');
  assert.equal(ssh.text, 'Consultando 10.0.0.5.');
  assert.doesNotMatch(ssh.text, /senha|abc123|ssh/i);

  const secretTarget = describeToolCall('net_connect', { device: 'olt password=xyz' });
  assert.ok(secretTarget);
  assert.equal(secretTarget.target, '');
  assert.equal(secretTarget.text, 'Conectando ao equipamento.');

  const browser = describeToolCall('open_url', { url: 'https://www.google.com/search?q=olt' });
  assert.ok(browser);
  assert.equal(browser.toolLabel, 'Navegador');
  assert.equal(browser.text, 'Abrindo google.com no navegador.');

  // Ferramentas de checklist são narradas por `tasks`, não pelo nome cru.
  assert.equal(describeToolCall('task_update', { id: '1' }), null);
});

test('sanitizeSpeechText remove segredos, URLs e blocos de código', () => {
  assert.equal(sanitizeSpeechText('Senha: abc123'), '');
  assert.equal(sanitizeSpeechText('token=xyz'), '');
  assert.equal(sanitizeSpeechText('Abra https://exemplo.com/a?b=1 agora'), 'Abra agora');
  assert.equal(sanitizeSpeechText('Veja ```const x = 1``` pronto'), 'Veja pronto');
  const quoted = sanitizeSpeechText('Olá "mundo"');
  assert.equal(quoted, 'Olá mundo');
  assert.ok(sanitizeSpeechText('a'.repeat(300), 40).length <= 40);
});

test('primeiro marco concreto só sai depois do ack (~3,2s), nunca junto com o pedido', () => {
  const t = makeNarrator();
  t.advance(500);
  const first = t.narrator.onToolCall('c1', 'net_connect', { device: 'OLT-01' });
  assert.equal(first, null);
  assert.equal(t.narrator.flushDue(t.now()), null);

  t.setNow(3100);
  assert.equal(t.narrator.flushDue(t.now()), null);

  t.setNow(3200);
  const due = t.narrator.flushDue(t.now());
  assert.ok(due);
  assert.equal(due.text, 'Conectando a OLT-01.');
  assert.equal(due.kind, 'phase');
});

test('respeita cooldown, descarta marco vencido (TTL) e não repete o mesmo alvo', () => {
  const t = makeNarrator();
  t.setNow(5000);
  assert.ok(t.narrator.onToolCall('c1', 'net_connect', { device: 'OLT-CENTRO' }));

  // Mesmo alvo de novo: chave semântica igual -> silêncio.
  assert.equal(t.narrator.onToolCall('c2', 'net_connect', { device: 'OLT-CENTRO' }), null);

  // Alvo diferente dentro do cooldown (8s): fica pendente, não fala junto.
  t.setNow(6000);
  assert.equal(t.narrator.onToolCall('c3', 'net_connect', { device: 'OLT-NORTE' }), null);
  assert.equal(t.narrator.flushDue(10999), null);
  const due = t.narrator.flushDue(11000);
  assert.ok(due);
  assert.equal(due.text, 'Conectando a OLT-NORTE.');

  // Outro alvo dentro do cooldown e sem flush a tempo: TTL expira e some.
  t.setNow(12000);
  assert.equal(t.narrator.onToolCall('c4', 'net_connect', { device: 'OLT-SUL' }), null);
  t.setNow(30000);
  assert.equal(t.narrator.flushDue(30000), null);
});

test('texto duplicado em 60s é suprimido por normalização', () => {
  const t = makeNarrator();
  t.setNow(5000);
  const a = t.narrator.onNotice('Conexão restabelecida.');
  assert.ok(a);
  t.setNow(9000);
  assert.equal(t.narrator.onNotice('conexão restabelecida'), null);
  assert.equal(normalizeSpeech('Conexão restabelecida!'), normalizeSpeech('conexao restabelecida'));
});

test('modo silencioso não narra etapas: um único aviso se demorar, e só', () => {
  const t = makeNarrator('quiet');
  t.setNow(5000);
  assert.equal(t.narrator.onToolCall('c1', 'net_connect', { device: 'OLT-01' }), null);
  assert.equal(t.narrator.onTaskSubject('Verificar ONT'), null);
  assert.equal(t.narrator.onNotice('Conexão restabelecida.'), null);
  assert.equal(t.narrator.onToolProgress('c1', 'net_connect', 'aguardando resposta'), null);
  assert.equal(t.narrator.onToolResult('c1', 'net_connect', false, 'timeout'), null);
  assert.equal(t.narrator.flushDue(44000), null);
  assert.equal(t.narrator.flushDue(45000)?.text, 'Ainda estou nisso, te aviso.');
  t.setNow(600000);
  assert.equal(t.narrator.flushDue(600000), null);

  const approval = t.narrator.onApproval('run_command', 'reiniciar a OLT');
  assert.ok(approval);
  assert.equal(approval.speak, false);
  assert.equal(approval.kind, 'blocker');
});

test('check-in factual de espera: só após espera real, com alvo/segundos, e limitado', () => {
  const t = makeNarrator();
  t.setNow(5000);
  assert.ok(t.narrator.onToolCall('c1', 'net_connect', { device: 'OLT-CENTRO' }));
  t.setNow(6000);
  assert.equal(t.narrator.onToolProgress('c1', 'net_connect', 'ainda aguardando resposta'), null);
  // Progresso comum não arma check-in.
  const calm = makeNarrator();
  calm.setNow(5000);
  assert.ok(calm.narrator.onToolCall('c1', 'run_command', { command: 'ssh root@olt-01' }));
  calm.narrator.onToolProgress('c1', 'run_command', 'Processando etapa 2 de 5');
  calm.setNow(120000);
  assert.equal(calm.narrator.flushDue(120000), null);

  let snap = t.narrator.snapshot(6000);
  assert.equal(snap.waiting, true);
  assert.equal(snap.target, 'OLT-CENTRO');

  // Aos 25s de espera ainda respeita o intervalo mínimo desde a última fala (40s).
  assert.equal(t.narrator.flushDue(31000), null);
  const first = t.narrator.flushDue(45000);
  assert.ok(first);
  assert.match(first.text, /OLT-CENTRO ainda não respondeu/);
  assert.match(first.text, /39 segundos/);
  assert.equal(first.kind, 'wait');

  // Próximo check-in só depois de nova espera + intervalo e informa o total.
  assert.equal(t.narrator.flushDue(60000), null);
  const second = t.narrator.flushDue(85000);
  assert.ok(second);
  assert.match(second.text, /79 segundos/);
  assert.equal(t.narrator.snapshot(85000).checkIns, 2);

  // Limite de 2 check-ins no modo equilibrado.
  t.setNow(150000);
  assert.equal(t.narrator.flushDue(150000), null);
  assert.equal(t.narrator.snapshot(150000).checkIns, 2);
});

test('modo detalhado permite 3 check-ins e intervalo menor', () => {
  const t = makeNarrator('detailed');
  t.setNow(5000);
  assert.ok(t.narrator.onToolCall('c1', 'net_connect', { device: 'OLT-01' }));
  t.setNow(6000);
  t.narrator.onToolProgress('c1', 'net_connect', 'sem resposta');
  // 15s de espera + 35s desde a última fala (5000+35000=40000).
  const first = t.narrator.flushDue(40000);
  assert.ok(first);
  const second = t.narrator.flushDue(75000);
  assert.ok(second);
  const third = t.narrator.flushDue(110000);
  assert.ok(third);
  assert.equal(t.narrator.snapshot(110000).checkIns, 3);
  assert.equal(t.narrator.flushDue(150000), null);
});

test('aprovação pausa narração; decisão retoma sem emendar status antigo', () => {
  const t = makeNarrator();
  t.setNow(5000);
  assert.ok(t.narrator.onToolCall('c1', 'run_command', { command: 'ssh root@olt-01' }));
  const approval = t.narrator.onApproval('run_command', 'reiniciar OLT-CENTRO');
  assert.ok(approval);
  assert.equal(approval.speak, false);
  assert.equal(approval.text, 'Posso executar o comando em OLT-CENTRO? Diga aprovar ou cancelar.');
  assert.equal(t.narrator.snapshot(5000).pendingApproval, true);

  t.setNow(20000);
  assert.equal(t.narrator.onToolCall('c2', 'net_connect', { device: 'OLT-02' }), null);
  assert.equal(t.narrator.flushDue(20000), null);

  t.narrator.clearApproval();
  assert.equal(t.narrator.snapshot(20000).pendingApproval, false);
  // O alvo tentado durante a pausa não foi consumido: após decidir, ele é narrado.
  t.setNow(32000);
  const later = t.narrator.onToolCall('c3', 'net_connect', { device: 'OLT-02' });
  assert.ok(later);
  assert.equal(later.text, 'Conectando a OLT-02.');
});

test('falha de etapa é narrada com cooldown e passos de plano entram como progresso', () => {
  const t = makeNarrator();
  t.setNow(5000);
  t.narrator.onToolCall('c1', 'run_command', { command: 'ssh root@olt-01' });
  t.setNow(5600);
  // Respeita o cooldown do marco anterior: fica pendente, não fala por cima.
  assert.equal(t.narrator.onToolResult('c1', 'run_command', false, 'timeout'), null);
  t.setNow(9000);
  assert.equal(t.narrator.onToolResult('c2', 'run_command', false, 'timeout'), null);
  t.setNow(12000);
  const fail = t.narrator.flushDue(12000);
  assert.ok(fail);
  assert.match(fail.text, /etapa falhou/i);

  t.setNow(40000);
  const step = t.narrator.onTaskSubject('Verificar ONT da porta 2');
  assert.ok(step);
  assert.equal(step.text, 'Agora: Verificar ONT da porta 2.');
  t.setNow(41000);
  assert.equal(t.narrator.onTaskSubject('Verificar ONT da porta 2'), null);
});

test('pergunta do Zerith vira marco falado, com opções e dedupe', () => {
  const t = makeNarrator();
  t.setNow(5000);
  const q = t.narrator.onQuestion('Qual ONT devo liberar?', ['Porta 1', 'Porta 2'], true);
  assert.ok(q);
  assert.equal(q.kind, 'blocker');
  assert.equal(q.speak, true);
  assert.match(q.text, /Qual ONT devo liberar\?/);
  assert.match(q.text, /Opções: Porta 1, Porta 2\./);
  assert.equal(t.narrator.snapshot(5000).lastText, q.text);

  t.setNow(9000);
  assert.equal(t.narrator.onQuestion('Qual ONT devo liberar?', ['Porta 1', 'Porta 2'], true), null);

  t.setNow(60000);
  assert.equal(t.narrator.onQuestion('Qual cliente')?.text, 'Pergunta do Zerith: Qual cliente?');
});

test('cue de status fixo é exato e remove aspas do texto', () => {
  const cue = formatFixedStatusCue({ id: 'turn-1:phase:2', text: 'Conectando a OLT "CENTRO".' });
  assert.match(cue, /^\[STATUS FIXO #turn-1:phase:2 — leia exatamente o texto abaixo, uma única vez, sem acrescentar, resumir ou repetir: "Conectando a OLT CENTRO\."\]$/);
  assert.match(approvalSpeech('terminal_send', 'reboot em OLT-CENTRO', 'critical'), /^Ação crítica: reboot em OLT-CENTRO\. Para executar, diga confirmo\./);
  // A secret in the command never reaches the voice.
  assert.doesNotMatch(approvalSpeech('terminal_send', 'reset senha=abc123', 'critical'), /abc123/);
});
