// One request, one turn. The PC recognises a repeated `clientRequestId`, so a
// lost answer can be asked again without running the task twice.
import type { StartTurnInput, StartTurnResponse } from './types';

// An older PC ignores the id: there a repeat would run the task again, so it is
// only resent once this PC has echoed an id back.
let pcRecognisesRepeats = false;

export function newRequestId(): string {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

/** Whether the request may have reached the PC even though it failed here. */
export function mayHaveStarted(err: unknown): boolean {
  const code = (err as { code?: unknown } | null)?.code;
  return code === 'timeout' || code === 'network_error';
}

export async function startTurnOnce(
  start: (sessionId: string, input: StartTurnInput) => Promise<StartTurnResponse>,
  sessionId: string,
  input: StartTurnInput,
  // Only for a session the PC no longer knows: nothing was started there.
  newSession?: () => Promise<string>,
): Promise<StartTurnResponse> {
  const body = { ...input, clientRequestId: newRequestId() };
  let target = sessionId;
  for (let attempt = 0; ; attempt++) {
    try {
      const res = await start(target, body);
      if (res.clientRequestId === body.clientRequestId) pcRecognisesRepeats = true;
      return res;
    } catch (err) {
      if (attempt > 0) throw err;
      if ((err as { status?: unknown } | null)?.status === 404 && newSession) {
        target = await newSession();
      } else if (!(pcRecognisesRepeats && mayHaveStarted(err))) {
        throw err;
      }
    }
  }
}
