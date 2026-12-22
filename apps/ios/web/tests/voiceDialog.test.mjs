import test from 'node:test';
import assert from 'node:assert/strict';

import { matchOption, readQuestions, spokenIntent } from '../src/lib/voiceDialog.ts';
import { followTurn } from '../src/lib/followTurn.ts';

test('só frases inteiras cancelam ou pedem andamento; o resto complementa a tarefa', () => {
  for (const s of ['Para!', 'cancela isso', 'Zerith, pode parar', 'esquece', 'Pare agora, por favor.']) {
    assert.equal(spokenIntent(s), 'cancel', s);
  }
  for (const s of ['Como está?', 'E aí?', 'já terminou?', 'o que você está fazendo', 'Zerith, como tá indo?']) {
    assert.equal(spokenIntent(s), 'status', s);
  }
  for (const s of [
    'Para a OLT do centro',
    'na verdade é a porta 2',
    'não para',
    'cancela o PPPoE do cliente João',
    'como está o sinal da ONT 3?',
    'para de usar o perfil antigo e usa o router',
  ]) {
    assert.equal(spokenIntent(s), 'other', s);
  }
});

test('várias perguntas são respondidas uma a uma e enviadas juntas', () => {
  const q = readQuestions({
    id: 7,
    questions: [
      { question: 'Qual ONT?', options: [{ label: 'Porta 1' }, { label: 'Porta 2' }] },
      { header: 'Qual cliente?' },
    ],
  });
  assert.equal(q.current().question, 'Qual ONT?');
  assert.equal(q.answer('a segunda'), null);
  assert.equal(q.current().question, 'Qual cliente?');
  assert.deepEqual(q.answer(' Maria '), ['Porta 2', 'Maria']);
  assert.equal(readQuestions({ questions: [] }), null);
  // An ordinal inside a longer answer is not a choice.
  assert.equal(matchOption('a segunda porta da primeira placa', ['A', 'B']), 'a segunda porta da primeira placa');
});

function fakeClock() {
  let now = 0;
  let timers = [];
  return {
    now: () => now,
    after: (ms, run) => {
      const t = { at: now + ms, run };
      timers.push(t);
      return () => { timers = timers.filter((x) => x !== t); };
    },
    next() {
      timers.sort((a, b) => a.at - b.at);
      const t = timers.shift();
      if (!t) return false;
      now = t.at;
      t.run();
      return true;
    },
  };
}

test('queda de conexão não perde o resultado: retoma de onde parou e avisa uma vez', () => {
  const clock = fakeClock();
  const subs = [];
  const got = [];
  let lost = 0;
  let gaveUp = 0;
  followTurn(
    (h) => { subs.push(h); return () => undefined; },
    { onEvent: (e) => got.push(e.type), onLost: () => { lost += 1; }, onGaveUp: () => { gaveUp += 1; } },
    clock,
  );
  subs[0].onEvent({ seq: 4, type: 'tool_call', data: {} });
  for (let i = 0; i < 7; i += 1) {
    subs[subs.length - 1].onStatus('error');
    clock.next();
  }
  const last = subs[subs.length - 1];
  assert.equal(last.after, 4);
  last.onStatus('open');
  last.onEvent({ seq: 5, type: 'done', data: { text: 'ok' } });
  assert.deepEqual(got, ['tool_call', 'done']);
  assert.equal(lost, 1);
  assert.equal(gaveUp, 0);
});

test('desiste após 30 minutos ou quando o aparelho perdeu o acesso', () => {
  const clock = fakeClock();
  let sub;
  let gaveUp = 0;
  const h = { onEvent: () => undefined, onLost: () => undefined, onGaveUp: () => { gaveUp += 1; } };
  followTurn((x) => { sub = x; return () => undefined; }, h, clock);
  do sub.onStatus('error'); while (clock.next());
  assert.equal(gaveUp, 1);
  assert.ok(clock.now() >= 30 * 60_000);

  followTurn((x) => { sub = x; return () => undefined; }, h, clock);
  sub.onError({ code: 'unauthorized' });
  sub.onStatus('error');
  assert.equal(gaveUp, 2);
});
