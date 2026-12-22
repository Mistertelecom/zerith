// The voice controller against a fake phone (bridge) and a fake PC (client).
import test from 'node:test';
import assert from 'node:assert/strict';
import { build } from 'esbuild';

const store = new Map();
globalThis.localStorage = {
  getItem: (k) => store.get(k) ?? null,
  setItem: (k, v) => store.set(k, String(v)),
  removeItem: (k) => store.delete(k),
};
globalThis.window = globalThis;

const phone = { calls: [], emit: () => undefined };
globalThis.__phone = phone;
const RECORDED = [
  'NotifyLocal', 'VoiceCancelSpeech', 'VoiceLiveCue', 'VoiceLiveToolResult', 'VoiceLiveUnavailable', 'VoicePlayAudio', 'VoiceSetApproval',
  'VoiceSetConfig', 'VoiceSetState', 'VoiceSetToolActivity', 'VoiceSpeak', 'VoiceStart', 'VoiceStartLive', 'VoiceStopLive',
].map((n) => `native${n}`);
const fakeBridge = `
  const p = globalThis.__phone;
  ${RECORDED.map((n) => `export const ${n} = (...a) => { p.calls.push(['${n}', ...a]); };`).join('\n')}
  export const currentLifecycle = () => 'active';
  export const onNativeLifecycle = () => () => undefined;
  export const onVoiceEvent = (cb) => { p.emit = cb; return () => undefined; };
  export const hasNativeBridge = () => false;
  export const isNative = () => false;
  export const nativeDeleteSecret = async () => undefined;
  export const nativeGetSecret = async () => null;
  export const nativeSetSecret = async () => undefined;
`;
const out = await build({
  entryPoints: ['src/lib/voiceController.ts'],
  bundle: true,
  write: false,
  format: 'esm',
  logLevel: 'error',
  plugins: [{
    name: 'fake-bridge',
    setup(b) {
      b.onResolve({ filter: /\/bridge$/ }, () => ({ path: 'bridge', namespace: 'fake' }));
      b.onLoad({ filter: /.*/, namespace: 'fake' }, () => ({ contents: fakeBridge, loader: 'js' }));
    },
  }],
});
const { VoiceController } = await import(`data:text/javascript;base64,${Buffer.from(out.outputFiles[0].text).toString('base64')}`);

const settle = () => new Promise((r) => setTimeout(r, 5));

async function setup() {
  store.clear();
  phone.calls = [];
  const pc = { turns: [], steered: [], cancelled: [], approvals: [], answers: [], subs: [] };
  const client = {
    baseUrl: 'fake',
    getVoiceModels: async () => ({ edgeTtsAvailable: false, conciergeProvider: null, geminiLiveAvailable: true }),
    getInventory: async () => ({ clients: [] }),
    getSession: async () => ({ messages: [] }),
    createSession: async () => ({ session: { id: 'voz' } }),
    voiceConcierge: async () => { throw new Error('off'); },
    startTurn: async (_s, input) => {
      pc.turns.push(input);
      return { turnId: `t${pc.turns.length}`, sessionId: 'voz', clientRequestId: input.clientRequestId };
    },
    subscribeTurn: (turnId, handlers) => { pc.subs.push({ turnId, ...handlers }); return () => undefined; },
    steer: async (_t, text) => { pc.steered.push(text); return { ok: true }; },
    cancelTurn: async (t) => { pc.cancelled.push(t); return { ok: true, state: 'cancelled' }; },
    answerApproval: async (...a) => { pc.approvals.push(a); },
    answerQuestion: async (t, id, a) => { pc.answers.push([t, id, a]); return { ok: true }; },
  };
  const c = new VoiceController({ client, openChat: () => undefined, pushToast: () => undefined });
  c.start();
  await settle();
  const say = async (text) => { phone.emit({ type: 'transcript', isFinal: true, text }); await settle(); };
  const live = async (ev) => { phone.emit(ev); await settle(); };
  const pcSays = async (type, data) => { pc.subs[pc.subs.length - 1].onEvent({ seq: pc.subs.length * 10, type, data }); await settle(); };
  const spoken = () => phone.calls.filter((x) => x[0] === 'nativeVoiceSpeak').map((x) => x[1]);
  const results = () => phone.calls.filter((x) => x[0] === 'nativeVoiceLiveToolResult').map((x) => x.slice(1));
  return { c, pc, say, live, pcSays, spoken, results };
}

test('sem Live: falar durante a tarefa não a cancela', async () => {
  const t = await setup();
  await t.say('veja as ONTs pendentes');
  await t.pcSays('tool_call', { id: 'a', name: 'net_connect', args: { device: 'OLT-1' } });
  await t.say('como está?');
  await t.say('na verdade é a porta 2');
  assert.deepEqual(t.pc.cancelled, []);
  assert.deepEqual(t.pc.steered, ['na verdade é a porta 2']);
  assert.equal(t.pc.turns.length, 1);
  await t.pcSays('done', { text: 'Há uma ONT pendente.' });
  assert.deepEqual(t.spoken(), ['Certo.', 'Estou conectando a OLT-1, há 0 segundos.', 'Certo.', 'Há uma ONT pendente.']);
  t.c.dispose();
});

test('sem Live: "cancela" para mesmo a tarefa', async () => {
  const t = await setup();
  await t.say('veja as ONTs pendentes');
  await t.say('cancela isso');
  assert.deepEqual(t.pc.cancelled, ['t1']);
  t.c.dispose();
});

test('sem Live: a pergunta é falada e respondida por voz', async () => {
  const t = await setup();
  await t.say('libera a ONT');
  await t.pcSays('question', { id: 3, questions: [{ question: 'Qual porta?', options: [{ label: 'Porta 1' }, { label: 'Porta 2' }] }] });
  assert.ok(t.spoken().includes('Pergunta do Zerith: Qual porta? Opções: Porta 1, Porta 2.'));
  await t.say('a segunda');
  assert.deepEqual(t.pc.answers, [['t1', 3, ['Porta 2']]]);
  assert.deepEqual(t.pc.steered, []);
  t.c.dispose();
});

test('sem Live: falha é falada, não só mostrada', async () => {
  const t = await setup();
  await t.say('veja a OLT');
  await t.pcSays('failed', { message: 'A OLT não respondeu.' });
  assert.equal(t.spoken().at(-1), 'A OLT não respondeu.');
  t.c.dispose();
});

test('Live: falar por cima não cancela a tarefa no PC e o resultado chega', async () => {
  const t = await setup();
  await t.live({ type: 'liveToolCall', callId: 'c1', pedido: 'ver ONTs pendentes' });
  await t.live({ type: 'liveToolCancelled', ids: ['c1'] });
  assert.deepEqual(t.pc.cancelled, []);
  await t.pcSays('done', { text: 'Nenhuma pendente.' });
  assert.deepEqual(t.results().map((r) => r.slice(0, 2)), [['c1', 'Nenhuma pendente.']]);
  t.c.dispose();
});

test('Live: pedir de novo após falar por cima não repete a tarefa', async () => {
  const t = await setup();
  await t.live({ type: 'liveToolCall', callId: 'c1', pedido: 'ver ONTs pendentes' });
  await t.live({ type: 'liveToolCancelled', ids: ['c1'] });
  await t.live({ type: 'liveToolCall', callId: 'c2', pedido: 'Ver ONTs pendentes' });
  assert.equal(t.pc.turns.length, 1);
  await t.pcSays('done', { text: 'Nenhuma pendente.' });
  const aloud = t.results().filter((r) => !r[3]);
  assert.deepEqual(aloud.map((r) => r.slice(0, 2)), [['c2', 'Nenhuma pendente.']]);
  t.c.dispose();
});

test('Live: o que falhou pode ser pedido de novo na hora; o que deu certo não duplica', async () => {
  const t = await setup();
  await t.live({ type: 'liveToolCall', callId: 'c1', pedido: 'liberar ONT' });
  await t.pcSays('failed', { message: 'sem acesso' });
  await t.live({ type: 'liveToolCall', callId: 'c2', pedido: 'liberar ONT' });
  assert.equal(t.pc.turns.length, 2);
  await t.pcSays('done', { text: 'Liberada.' });
  await t.live({ type: 'liveToolCall', callId: 'c3', pedido: 'liberar ONT' });
  assert.equal(t.pc.turns.length, 2);
  t.c.dispose();
});

test('Live: parar de verdade continua cancelando', async () => {
  const t = await setup();
  await t.live({ type: 'liveToolCall', callId: 'c1', pedido: 'ver ONTs' });
  await t.live({ type: 'liveCancelTasks' });
  assert.deepEqual(t.pc.cancelled, ['t1']);
  t.c.dispose();
});

test('Live: ao reconectar, a pergunta pendente vai junto', async () => {
  const t = await setup();
  t.c.deps.client.createVoiceLiveToken = async () => ({ wsUrl: 'wss://x', model: 'm', voiceName: 'v' });
  await t.live({ type: 'liveToolCall', callId: 'c1', pedido: 'liberar ONT' });
  await t.pcSays('question', { id: 3, questions: [{ question: 'Qual porta?', options: [] }] });
  await t.live({ type: 'liveGoAway' });
  const start = phone.calls.find((x) => x[0] === 'nativeVoiceStartLive')[1];
  assert.match(start.conversationContext, /pergunta pendente do Zerith: Qual porta\?/);
  await t.live({ type: 'liveAnswerQuestion', callId: 'c2', resposta: 'porta 2' });
  assert.deepEqual(t.pc.answers, [['t1', 3, ['porta 2']]]);
  t.c.dispose();
});

test('ação crítica exige "confirmo"; a comum aceita um sim', async () => {
  const t = await setup();
  await t.live({ type: 'liveToolCall', callId: 'c1', pedido: 'reiniciar' });
  const last = () => phone.calls.filter((x) => x[0] === 'nativeVoiceSetApproval').at(-1)[1];
  await t.pcSays('approval', { id: 1, tool: 'terminal_send', summary: '/system reboot em BORDA' });
  assert.equal(last().critical, true);
  assert.equal(last().allowVoiceConfirm, true);
  assert.match(last().speech, /diga confirmo/);
  await t.pcSays('approval', { id: 2, tool: 'net_connect', summary: 'conectar em OLT-1' });
  assert.equal(last().critical, false);
  t.c.dispose();
});

test('voz segue o PC: autônoma por padrão, e respeita o modo escolhido', async () => {
  const t = await setup();
  await t.say('veja a OLT');
  assert.equal(t.pc.turns[0].mode, 'autoSafe');
  assert.equal('model' in t.pc.turns[0], false);
  await t.pcSays('done', { text: 'ok' });
  store.set('zerith.turnMode', 'default');
  store.set('zerith.voice.model', 'rede');
  await t.say('veja a outra OLT');
  assert.equal(t.pc.turns[1].model, 'rede');
  t.c.dispose();
});
