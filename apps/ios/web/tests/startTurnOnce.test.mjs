import { test } from 'node:test';
import assert from 'node:assert/strict';
import { startTurnOnce } from '../src/lib/startTurnOnce.ts';

const failure = (code, status = 0) => Object.assign(new Error(code), { code, status });

// A PC that runs each request id once; `lose` answers to drop before replying.
function fakePc({ recognises = true, lose = 0, fail = null } = {}) {
  const ran = [];
  const seen = new Map();
  const start = async (sessionId, input) => {
    if (fail) {
      const err = fail(sessionId);
      if (err) throw err;
    }
    let turnId = recognises ? seen.get(input.clientRequestId) : undefined;
    if (!turnId) {
      ran.push(input.text);
      turnId = `t${ran.length}`;
      seen.set(input.clientRequestId, turnId);
    }
    if (lose > 0) {
      lose -= 1;
      throw failure('timeout');
    }
    return { turnId, sessionId, ...(recognises ? { clientRequestId: input.clientRequestId } : {}) };
  };
  return { start, ran };
}

// Order matters: the module learns whether the PC recognises repeats.
test('an old PC is never sent the same request twice', async () => {
  const pc = fakePc({ recognises: false, lose: 1 });
  await assert.rejects(startTurnOnce(pc.start, 's', { text: 'liberar ONT' }), { code: 'timeout' });
  assert.equal(pc.ran.length, 1);
});

test('a lost answer is asked again and runs a single turn', async () => {
  const known = fakePc();
  await startTurnOnce(known.start, 's', { text: 'ping' });
  const pc = fakePc({ lose: 1 });
  const res = await startTurnOnce(pc.start, 's', { text: 'liberar ONT' });
  assert.equal(res.turnId, 't1');
  assert.deepEqual(pc.ran, ['liberar ONT']);
});

test('only a missing session is replaced', async () => {
  const pc = fakePc({ fail: (s) => (s === 'old' ? failure('not_found', 404) : null) });
  const res = await startTurnOnce(pc.start, 'old', { text: 'x' }, async () => 'new');
  assert.equal(res.sessionId, 'new');

  const busy = fakePc({ fail: () => failure('turn_in_progress', 409) });
  let created = 0;
  await assert.rejects(
    startTurnOnce(busy.start, 's', { text: 'x' }, async () => `${++created}`),
    { code: 'turn_in_progress' },
  );
  assert.equal(created, 0);
});
