/**
 * Métricas locais e leves do Modo de Voz (sem token/segredo).
 * Exibidas em Ajustes → Modo de Voz para validar latência e narração.
 */

import { getPref, PREF_KEYS, setPref } from './storage';

export interface VoiceDiagnostics {
  liveTokenMs: number | null;
  firstProgressMs: number | null;
  finalResultMs: number | null;
  reconnects: number;
  narrationSent: number;
  narrationDropped: number;
  updatedAt: number;
}

const EMPTY: VoiceDiagnostics = {
  liveTokenMs: null,
  firstProgressMs: null,
  finalResultMs: null,
  reconnects: 0,
  narrationSent: 0,
  narrationDropped: 0,
  updatedAt: 0,
};

export function loadVoiceDiagnostics(): VoiceDiagnostics {
  const raw = getPref(PREF_KEYS.voiceMetrics);
  if (!raw) return { ...EMPTY };
  try {
    const parsed = JSON.parse(raw) as Partial<VoiceDiagnostics>;
    const num = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null);
    return {
      liveTokenMs: num(parsed.liveTokenMs),
      firstProgressMs: num(parsed.firstProgressMs),
      finalResultMs: num(parsed.finalResultMs),
      reconnects: typeof parsed.reconnects === 'number' && parsed.reconnects >= 0 ? Math.floor(parsed.reconnects) : 0,
      narrationSent: typeof parsed.narrationSent === 'number' && parsed.narrationSent >= 0 ? Math.floor(parsed.narrationSent) : 0,
      narrationDropped:
        typeof parsed.narrationDropped === 'number' && parsed.narrationDropped >= 0
          ? Math.floor(parsed.narrationDropped)
          : 0,
      updatedAt: typeof parsed.updatedAt === 'number' ? parsed.updatedAt : 0,
    };
  } catch {
    return { ...EMPTY };
  }
}

export function updateVoiceDiagnostics(patch: Partial<Omit<VoiceDiagnostics, 'updatedAt'>>): VoiceDiagnostics {
  const prev = loadVoiceDiagnostics();
  const next: VoiceDiagnostics = {
    ...prev,
    ...patch,
    updatedAt: Date.now(),
  };
  try {
    setPref(PREF_KEYS.voiceMetrics, JSON.stringify(next));
  } catch {
    /* armazenamento indisponível: mantém só em memória desta chamada */
  }
  return next;
}

export function recordVoiceDiagnostic(
  patch: Partial<Omit<VoiceDiagnostics, 'updatedAt'>>,
): VoiceDiagnostics {
  return updateVoiceDiagnostics(patch);
}

export function bumpVoiceDiagnostic(
  key: 'reconnects' | 'narrationSent' | 'narrationDropped',
  delta = 1,
): VoiceDiagnostics {
  const prev = loadVoiceDiagnostics();
  return updateVoiceDiagnostics({ [key]: prev[key] + delta } as Partial<VoiceDiagnostics>);
}

export function formatVoiceMetrics(d: VoiceDiagnostics): string {
  const ms = (v: number | null) => (v == null ? '—' : v >= 1000 ? `${(v / 1000).toFixed(1)}s` : `${Math.round(v)}ms`);
  return `Live ${ms(d.liveTokenMs)} · 1º status ${ms(d.firstProgressMs)} · final ${ms(d.finalResultMs)} · reconexões ${d.reconnects}`;
}
