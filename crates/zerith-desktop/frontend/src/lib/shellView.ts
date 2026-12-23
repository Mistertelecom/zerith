// What a shell or device call did, for a person: which device, which
// commands. Pure functions, no imports: the phone app reads this same file
// (apps/ios/web/src/lib/shell.ts). Self-check: scripts/shellView.check.ts.

/** What both apps keep of a tool call. */
interface ToolRow {
  name: string;
  args: string;
  preview?: string;
}
type Block = { kind: string; tools?: readonly ToolRow[] };

/** An open device session, by its id (`term-1`). */
export interface Term {
  id: string;
  device: string;
  vendor: string | null;
}
export type Terms = ReadonlyMap<string, Term>;

export interface ShellView {
  term: string | null;
  device: string | null;
  vendor: string | null;
  commands: string[];
}

const OPENS = new Set(["net_connect", "terminal_open"]);

export function parseArgs(args: string): Record<string, unknown> | null {
  try {
    const v: unknown = JSON.parse(args);
    return v && typeof v === "object" ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

const text = (v: unknown): string | null => (typeof v === "string" && v.trim() ? v.trim() : null);

/** The session a call opened, read from its result. */
function opened(row: ToolRow): Term | null {
  if (!OPENS.has(row.name) || !row.preview) return null;
  const id = /\bterm-[\w-]+/.exec(row.preview)?.[0];
  if (!id) return null;
  const a = parseArgs(row.args);
  const line = row.preview.split("\n").find((l) => l.includes(id)) ?? "";
  const device =
    text(a?.device) ?? text(a?.name) ?? text(a?.host) ?? /\sa\s+([^\s(,]+)/.exec(line)?.[1] ?? null;
  const vendor = /vendor=([\w-]+)/.exec(row.preview)?.[1] ?? null;
  return device ? { id, device, vendor: vendor === "generic" ? null : vendor } : null;
}

/** Every session the conversation opened. A later one with the same id wins:
 * ids start over when the app does. */
export function termsOf(blocks: readonly Block[]): Terms {
  const out = new Map<string, Term>();
  for (const b of blocks) {
    for (const t of b.tools ?? []) {
      const term = opened(t);
      if (term) out.set(term.id, term);
    }
  }
  return out;
}

/** The commands of a call, one per entry, without blank ones. */
function commandsOf(a: Record<string, unknown> | null): string[] {
  if (!a) return [];
  if (Array.isArray(a.commands)) {
    return a.commands
      .map((c) => text(c) ?? text((c as { cmd?: unknown } | null)?.cmd))
      .filter((c): c is string => c != null);
  }
  const one = text(a.command) ?? text(a.cmd) ?? text(a.input);
  return one ? [one] : [];
}

export function shellView(row: ToolRow, terms: Terms): ShellView {
  const a = parseArgs(row.args);
  const id = text(a?.id) ?? text(a?.terminal) ?? opened(row)?.id ?? null;
  const term = (id && terms.get(id)) || opened(row);
  const hosts = Array.isArray(a?.hosts) ? a.hosts.map(text).filter((h): h is string => h != null) : [];
  return {
    term: term?.id ?? (id?.startsWith("term-") ? id : null),
    device:
      term?.device ??
      text(a?.device) ??
      text(a?.host) ??
      (hosts.length ? hosts.join(", ") : id?.startsWith("term-") ? id : null),
    vendor: term?.vendor ?? null,
    commands: commandsOf(a),
  };
}

/** The devices a run of calls touched, in order, once each. */
export function devicesOf(tools: readonly ToolRow[], terms: Terms): { device: string; vendor: string | null }[] {
  const out = new Map<string, { device: string; vendor: string | null }>();
  for (const t of tools) {
    if (!/^(terminal_|net_|remote_|ssh)/.test(t.name)) continue;
    const v = shellView(t, terms);
    if (v.device && !out.has(v.device)) out.set(v.device, { device: v.device, vendor: v.vendor });
  }
  return [...out.values()];
}
