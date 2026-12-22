// Follows a turn through lost connections. The task runs on the PC: losing the
// phone's signal (a run, a tunnel, Wi-Fi to 4G) must not lose its result.
import type { TurnEvent, TurnSubscriptionHandlers } from './types';

const RETRY_MS = [2000, 4000, 8000, 15_000, 30_000];
/** A shorter gap is not worth saying. */
const TELL_AFTER_MS = 20_000;
const GIVE_UP_MS = 30 * 60_000;

export interface FollowHandlers {
  onEvent: (ev: TurnEvent) => void;
  /** The connection has been gone long enough to be worth saying, once. */
  onLost: () => void;
  onGaveUp: () => void;
}

export function followTurn(
  subscribe: (handlers: TurnSubscriptionHandlers) => () => void,
  handlers: FollowHandlers,
  clock: { now: () => number; after: (ms: number, run: () => void) => () => void } = {
    now: () => Date.now(),
    after: (ms, run) => {
      const t = setTimeout(run, ms);
      return () => clearTimeout(t);
    },
  },
): () => void {
  let stopped = false;
  let seq = 0;
  let attempt = 0;
  let lostAt: number | null = null;
  let told = false;
  let fatal = false;
  let unsubscribe: () => void = () => undefined;
  let cancelTimer: () => void = () => undefined;

  const connect = () => {
    if (stopped) return;
    let ended = false;
    unsubscribe = subscribe({
      after: seq,
      onEvent: (ev) => {
        if (stopped) return;
        if (typeof ev.seq === 'number') seq = Math.max(seq, ev.seq);
        lostAt = null;
        attempt = 0;
        handlers.onEvent(ev);
      },
      onError: (err) => {
        // Trying again does not fix a revoked device or a bad request.
        if (err.code === 'unauthorized' || err.code === 'bad_request') fatal = true;
      },
      onStatus: (status) => {
        if (stopped || ended) return;
        if (status === 'open') {
          lostAt = null;
          attempt = 0;
        }
        if (status !== 'error') return;
        ended = true;
        retry();
      },
    });
  };

  const retry = () => {
    const now = clock.now();
    lostAt ??= now;
    if (fatal || now - lostAt >= GIVE_UP_MS) {
      stopped = true;
      handlers.onGaveUp();
      return;
    }
    if (!told && now - lostAt >= TELL_AFTER_MS) {
      told = true;
      handlers.onLost();
    }
    const wait = RETRY_MS[Math.min(attempt, RETRY_MS.length - 1)];
    attempt += 1;
    cancelTimer = clock.after(wait, connect);
  };

  connect();
  return () => {
    stopped = true;
    cancelTimer();
    unsubscribe();
  };
}
