// Device sessions and background processes still open, polled once for every
// place that shows them (the top bar's button and the side panel).
import { useSyncExternalStore } from "react";
import { jobsApi, onTerminalsChanged, terminalsApi, type BackgroundJob, type TerminalSnapshot } from "./api";

export interface OpenSessions {
  terms: TerminalSnapshot[];
  jobs: BackgroundJob[];
}

let state: OpenSessions = { terms: [], jobs: [] };
const readers = new Set<() => void>();
let timer: ReturnType<typeof setTimeout> | undefined;
let unlisten: (() => void) | undefined;
let busy = false;
let reading = false;

async function read(): Promise<void> {
  if (reading) return;
  reading = true;
  const [terms, jobs] = await Promise.all([
    terminalsApi.list().catch(() => [] as TerminalSnapshot[]),
    jobsApi.list().catch(() => [] as BackgroundJob[]),
  ]);
  reading = false;
  const next = { terms: terms ?? [], jobs: jobs ?? [] };
  if (JSON.stringify(next) !== JSON.stringify(state)) {
    state = next;
    readers.forEach((f) => f());
  }
}

function tick(): void {
  clearTimeout(timer);
  void read().finally(() => {
    if (!readers.size) return;
    clearTimeout(timer);
    timer = setTimeout(tick, busy || state.jobs.length ? 2000 : state.terms.length ? 5000 : 10_000);
  });
}

export const refreshSessions = tick;

/** A turn is running somewhere: look more often. */
export function setSessionsBusy(on: boolean): void {
  if (busy === on) return;
  busy = on;
  if (readers.size) tick();
}

function subscribe(f: () => void): () => void {
  readers.add(f);
  if (readers.size === 1) {
    tick();
    void onTerminalsChanged(tick).then((stop) => {
      if (readers.size && !unlisten) unlisten = stop;
      else stop();
    });
  }
  return () => {
    readers.delete(f);
    if (readers.size) return;
    clearTimeout(timer);
    unlisten?.();
    unlisten = undefined;
  };
}

export function useSessions(): OpenSessions {
  return useSyncExternalStore(subscribe, () => state);
}

const OPEN_EVENT = "zerith:open-session";

/** Opens the panel on one session (a device named in the conversation). */
export function openSession(id: string): void {
  window.dispatchEvent(new CustomEvent<string>(OPEN_EVENT, { detail: id }));
}

export function onOpenSession(f: (id: string) => void): () => void {
  const h = (e: Event) => f((e as CustomEvent<string>).detail);
  window.addEventListener(OPEN_EVENT, h);
  return () => window.removeEventListener(OPEN_EVENT, h);
}
