// What the transcript becomes while a turn runs. Pure functions over the event
// stream: the transcript is a list of blocks, and a turn changes the last one.
// Self-check: scripts/turn.check.ts.
import type { AgentFileChange, ChatMessage, LearnedItem, Question, Todo, TurnEvent } from "./api";

export type TimelineItem =
  | { kind: "reasoning"; text: string; startedAt?: number; finishedAt?: number }
  | { kind: "text"; text: string }
  | { kind: "tool"; id: string };

export type Block =
  /** `id`: the stored row (history), for "Editar". */
  | { kind: "user"; text: string; id?: number }
  | {
      kind: "assistant";
      text: string;
      reasoning: string;
      tools: ToolRow[];
      /** Live event order: reasoning chunks and tool ids as they arrived. */
      timeline?: TimelineItem[];
      error?: string;
      streaming: boolean;
      /** Row id of the stored answer (`done.stored` / history): keys its diff. */
      stored?: number;
      /** Tool calls already behind the text, so text after a new one starts a paragraph. */
      toolsAtText?: number;
      /** Epoch ms when a live assistant block started/finished (omitted on history replay). */
      startedAt?: number;
      finishedAt?: number;
      /** Subtle per-reply telemetry captured during the live turn. */
      stats?: { ttftMs?: number; cacheHitPct?: number; outputTokens?: number };
      /** Goes on with the answer above it (a note or a child's card came in
       * between): drawn without a second avatar. */
      cont?: boolean;
      /** The answer goes on in a block below: no copy/branch row here. */
      split?: boolean;
    }
  /** `learned`: what the background review saved after the turn (with undo). */
  | {
      kind: "note";
      text: string;
      /** A compaction summary: folded, `text` is what opens. */
      summary?: boolean;
      learned?: LearnedItem[];
      sub?: string;
      /** `/btw`: pergunta paralela, mostrada à parte e nunca enviada ao modelo. */
      btw?: { id: number; question: string; answer?: string; error?: string; model?: string };
      /** A message sent while the turn runs, not read yet (the exact text). */
      queued?: string;
    }
  /** Antigravity-style live/expandable card for a delegated subagent. */
  | {
      kind: "subagent";
      id: string;
      name: string;
      model: string;
      state: string;
      summary: string;
      steps: string[];
      changes?: AgentFileChange[];
      startedAt: number;
      updatedAt: number;
    };

export interface ToolRow {
  id: string;
  name: string;
  args: string;
  ok?: boolean;
  preview?: string;
  progress?: string;
  /** Epoch ms, live turns only: the row shows how long the call took. */
  startedAt?: number;
  finishedAt?: number;
}

export interface TurnState {
  blocks: Block[];
  tasks: Todo[];
  approvals: { id: number; tool: string; summary: string; always?: string | null }[];
  question: { id: number; questions: Question[] } | null;
  usage: {
    input: number;
    output: number;
    cacheRead?: number;
    cacheWrite?: number;
    ttftMs?: number;
    window?: number;
  } | null;
  saved: number;
  /** The measured part of `saved`: bytes RTK cut, at 4 bytes per token. */
  savedRtk: number;
  route: { provider: string; model: string } | null;
  /** Children the turn delegated to, live: who runs on which model. */
  subagents: SubagentRun[];
  busy: boolean;
}

export interface SubagentRun {
  id: string;
  name: string;
  /** The model the child runs on (empty when unknown). */
  model: string;
  state: string;
  summary: string;
  /** Epoch ms of the last update. */
  at: number;
}

export const emptyTurn: TurnState = {
  blocks: [],
  tasks: [],
  approvals: [],
  question: null,
  usage: null,
  saved: 0,
  savedRtk: 0,
  route: null,
  subagents: [],
  busy: false,
};

type Answer = Block & { kind: "assistant" };

/** A fresh copy of an answer block: the previous state stays intact. */
function copyAnswer(b: Answer): Answer {
  return { ...b, tools: [...b.tools], timeline: b.timeline ? [...b.timeline] : undefined };
}

/** A bubble typed while the turn runs and not read yet: it leaves when read,
 * so it never closes the answer above it. */
function isQueued(b: Block): boolean {
  return b.kind === "note" && b.queued != null;
}

/** The running answer, as a fresh copy in a fresh block list: the previous
 * state stays intact and every other block keeps its reference, so React
 * re-renders only the answer that changed. Created on demand so a tool event
 * before the first token still lands somewhere. For what updates the answer
 * in place (usage, done, an error, the end of the turn). */
function current(state: TurnState): Answer {
  const blocks = (state.blocks = [...state.blocks]);
  for (let i = blocks.length - 1; i >= 0; i--) {
    const b = blocks[i];
    if (b.kind === "assistant") return (blocks[i] = copyAnswer(b));
  }
  const created: Answer = {
    kind: "assistant",
    text: "",
    reasoning: "",
    tools: [],
    streaming: true,
    startedAt: Date.now(),
  };
  blocks.push(created);
  return created;
}

/** Where the turn's next words, thoughts and calls go. When a note, a steer
 * or a child's card came in after the answer, they go into a new block below
 * it: the chat reads top to bottom in the order things happened, and the
 * final answer is the last thing on screen. Before, everything went on
 * writing into the block above, so the answer ended up above the cards and
 * the "conversa resumida" notes of its own turn. */
function writing(state: TurnState): Answer {
  const blocks = (state.blocks = [...state.blocks]);
  let i = blocks.length - 1;
  while (i >= 0 && isQueued(blocks[i])) i--;
  const last = i >= 0 ? blocks[i] : undefined;
  if (last?.kind === "assistant") return (blocks[i] = copyAnswer(last));
  // The answer this turn was writing, if something came after it.
  let open = -1;
  for (let k = i; k >= 0; k--) {
    const b = blocks[k];
    if (b.kind === "user") break;
    if (b.kind === "assistant") {
      if (b.streaming) open = k;
      break;
    }
  }
  const now = Date.now();
  if (open >= 0) {
    blocks[open] = { ...(blocks[open] as Answer), streaming: false, split: true, finishedAt: now };
  }
  const created: Answer = {
    kind: "assistant",
    text: "",
    reasoning: "",
    tools: [],
    streaming: true,
    startedAt: now,
    ...(open >= 0 ? { cont: true } : {}),
  };
  // Queued bubbles stay last: they are what the person typed most recently.
  blocks.splice(i + 1, 0, created);
  return created;
}

/** The answer block that made call `id` (a child's card may sit below it by
 * the time its result comes), or null. */
function holding(state: TurnState, id: string): Answer | null {
  const blocks = (state.blocks = [...state.blocks]);
  for (let i = blocks.length - 1; i >= 0; i--) {
    const b = blocks[i];
    if (b.kind === "user") return null;
    if (b.kind === "assistant" && b.tools.some((t) => t.id === id)) return (blocks[i] = copyAnswer(b));
  }
  return null;
}

/** A reasoning run ends when text or a tool starts: freeze its duration. */
function closeReasoning(run: TimelineItem[]): void {
  const last = run[run.length - 1];
  if (last?.kind === "reasoning" && last.finishedAt === undefined) {
    run[run.length - 1] = { ...last, finishedAt: Date.now() };
  }
}

/** Applies one event. Never mutates `prev`: returns a new state that shares
 * every block the event did not touch. */
export function applyEvent(prev: TurnState, ev: TurnEvent): TurnState {
  const state = { ...prev };
  switch (ev.type) {
    case "delta": {
      const a = writing(state);
      // Text after a tool call starts a new paragraph, not the old sentence.
      if (a.tools.length > (a.toolsAtText ?? 0) && a.text && !/\s$/.test(a.text)) a.text += "\n\n";
      a.toolsAtText = a.tools.length;
      a.text += ev.text;
      const run = (a.timeline ??= []);
      closeReasoning(run);
      const last = run[run.length - 1];
      if (last?.kind === "text") run[run.length - 1] = { kind: "text", text: last.text + ev.text };
      else run.push({ kind: "text", text: ev.text });
      return state;
    }
    case "reasoning": {
      const a = writing(state);
      a.reasoning += ev.text;
      const run = (a.timeline ??= []);
      const last = run[run.length - 1];
      if (last?.kind === "reasoning") {
        // Replace, do not mutate: the previous block keeps its own array.
        run[run.length - 1] = { ...last, text: last.text + ev.text };
      } else {
        run.push({ kind: "reasoning", text: ev.text, startedAt: Date.now() });
      }
      return state;
    }
    case "toolCall": {
      const a = writing(state);
      const run = (a.timeline ??= []);
      closeReasoning(run);
      a.tools.push({ id: ev.id, name: ev.name, args: ev.args, startedAt: Date.now() });
      run.push({ kind: "tool", id: ev.id });
      return state;
    }
    case "toolResult": {
      const a = holding(state, ev.id) ?? current(state);
      let i = -1;
      for (let k = a.tools.length - 1; k >= 0; k--) {
        if (a.tools[k].id === ev.id && a.tools[k].ok === undefined) {
          i = k;
          break;
        }
      }
      if (i < 0) {
        for (let k = a.tools.length - 1; k >= 0; k--) {
          if (a.tools[k].id === ev.id) {
            i = k;
            break;
          }
        }
      }
      if (i >= 0) {
        a.tools[i] = {
          ...a.tools[i],
          ok: ev.ok,
          preview: ev.preview,
          startedAt: a.tools[i].startedAt ?? Date.now(),
          finishedAt: Date.now(),
        };
      } else {
        const now = Date.now();
        a.tools.push({
          id: ev.id,
          name: ev.name,
          args: "",
          ok: ev.ok,
          preview: ev.preview,
          startedAt: now,
          finishedAt: now,
        });
      }
      return state;
    }
    case "toolProgress": {
      const a = (ev.toolCallId ? holding(state, ev.toolCallId) : null) ?? current(state);
      let idx = -1;
      if (ev.toolCallId) {
        for (let i = a.tools.length - 1; i >= 0; i--) {
          if (a.tools[i].id === ev.toolCallId && a.tools[i].ok === undefined) {
            idx = i;
            break;
          }
        }
        if (idx < 0) {
          for (let i = a.tools.length - 1; i >= 0; i--) {
            if (a.tools[i].id === ev.toolCallId) {
              idx = i;
              break;
            }
          }
        }
      } else {
        for (let i = a.tools.length - 1; i >= 0; i--) {
          if (a.tools[i].ok === undefined && a.tools[i].name === ev.tool) {
            idx = i;
            break;
          }
        }
        if (idx < 0) {
          for (let i = a.tools.length - 1; i >= 0; i--) {
            if (a.tools[i].ok === undefined) {
              idx = i;
              break;
            }
          }
        }
      }
      if (idx >= 0) {
        const next = ((a.tools[idx].progress ?? "") + ev.chunk).slice(-4000);
        a.tools[idx] = {
          ...a.tools[idx],
          progress: next,
          startedAt: a.tools[idx].startedAt ?? Date.now(),
        };
      }
      return state;
    }
    case "skillsLoaded": {
      const a = writing(state);
      const added = ev.names.map((name, i) => ({
        id: `skill-preload-${a.tools.length + i}`,
        name: "skill",
        args: JSON.stringify({ name }),
        ok: true,
        preview: "Pré-carregada: o pedido combina com esta skill.",
        startedAt: Date.now(),
        finishedAt: Date.now(),
      }));
      a.tools = [...a.tools, ...added];
      const run = (a.timeline ??= []);
      for (const t of added) run.push({ kind: "tool", id: t.id });
      return state;
    }
    case "notice":
      state.blocks = [...state.blocks, { kind: "note", text: ev.text }];
      return state;
    case "goal": {
      // Uma rodada acabou: a resposta dela fecha, e a próxima abre outra.
      const last = state.blocks[state.blocks.length - 1];
      if (last?.kind === "assistant" && last.streaming) {
        const a = current(state);
        a.streaming = false;
        a.finishedAt = Date.now();
      }
      state.blocks = [...state.blocks, { kind: "note", text: ev.text, sub: ev.state }];
      return state;
    }
    case "steered": {
      // The queued bubble of this text gives way to the note that it was read.
      const blocks = [...state.blocks];
      const at = blocks.findIndex((b) => b.kind === "note" && b.queued === ev.text.trim());
      if (at >= 0) blocks.splice(at, 1);
      state.blocks = [...blocks, { kind: "note", text: `Direcionado: ${ev.text}` }];
      return state;
    }
    case "approval":
      if (prev.approvals.some((a) => a.id === ev.id)) return prev;
      state.approvals = [
        ...prev.approvals,
        { id: ev.id, tool: ev.tool, summary: ev.summary, always: ev.always ?? null },
      ];
      return state;
    case "question":
      state.question = { id: ev.id, questions: ev.questions };
      return state;
    case "usage": {
      const cacheRead = ev.cacheRead ?? 0;
      state.usage = {
        input: ev.input,
        output: ev.output,
        cacheRead,
        cacheWrite: ev.cacheWrite ?? 0,
        ttftMs: ev.ttftMs ?? 0,
        window: ev.window || prev.usage?.window,
      };
      const a = current(state);
      const prevStats = a.stats ?? {};
      const ttftMs =
        prevStats.ttftMs ?? (ev.ttftMs && ev.ttftMs > 0 ? ev.ttftMs : undefined);
      const cacheHitPct =
        cacheRead > 0 && ev.input + cacheRead > 0
          ? Math.min(100, Math.round((100 * cacheRead) / (ev.input + cacheRead)))
          : prevStats.cacheHitPct;
      const outputTokens = ev.output > 0 ? ev.output : prevStats.outputTokens;
      if (ttftMs !== undefined || cacheHitPct !== undefined || outputTokens !== undefined) {
        a.stats = {
          ...(ttftMs !== undefined ? { ttftMs } : {}),
          ...(cacheHitPct !== undefined ? { cacheHitPct } : {}),
          ...(outputTokens !== undefined ? { outputTokens } : {}),
        };
      }
      return state;
    }
    case "tasks":
      state.tasks = ev.items;
      return state;
    case "route":
      state.route = { provider: ev.provider, model: ev.model };
      return state;
    case "saved":
      // RTK reports bytes; the runtime counts 4 bytes per token
      {
        const t = Math.floor(Math.max(0, ev.before - ev.after) / 4);
        state.saved += t;
        state.savedRtk += t;
      }
      return state;
    case "compacted":
      state.blocks = [...state.blocks, { kind: "note", text: "Contexto compactado" }];
      return state;
    case "autoCompacted": {
      const n = (x: number) => x.toLocaleString("pt-BR");
      const text = `Conversa resumida automaticamente (${n(ev.before)} → ${n(ev.after)} tokens)`;
      state.blocks = [...state.blocks, { kind: "note", text }];
      return state;
    }
    case "subagent": {
      const now = Date.now();
      state.subagents = [...(state.subagents ?? [])];
      const known = state.subagents.findIndex((s) => s.id === ev.id);
      const prevSub = known >= 0 ? state.subagents[known] : null;
      const run: SubagentRun = {
        id: ev.id,
        name: ev.name,
        model: ev.model || prevSub?.model || "",
        state: ev.state,
        summary: ev.summary,
        at: now,
      };
      if (known >= 0) state.subagents[known] = run;
      else state.subagents.push(run);
      const at = state.blocks.findIndex(
        (b) => b.kind === "subagent" && b.id === ev.id,
      );
      state.blocks = [...state.blocks];
      if (at >= 0) {
        const prevBlk = state.blocks[at] as Extract<Block, { kind: "subagent" }>;
        const summary = ev.summary?.trim() ?? "";
        // "passo 3 de 40" only says the child is alive: the live line shows
        // it, but the expanded card keeps the actions, not the pacing.
        const pacing = /^passo \d+ de \d+$/.test(summary);
        const lastStep = prevBlk.steps[prevBlk.steps.length - 1] ?? "";
        let steps = prevBlk.steps;
        if (summary && !pacing) {
          // The result of an action already on screen ("… · ok"): replace its
          // line instead of repeating it as a twin. Parallel calls finish out
          // of order, so match the line, not just the last one.
          const at = prevBlk.steps.reduce(
            (found, step, i) =>
              summary.startsWith(`${step} · `) ? i : found,
            -1,
          );
          if (at >= 0) {
            steps = [
              ...prevBlk.steps.slice(0, at),
              summary,
              ...prevBlk.steps.slice(at + 1),
            ];
          } else if (lastStep !== summary) {
            steps = [...prevBlk.steps.slice(-11), summary];
          }
        }
        state.blocks[at] = {
          ...prevBlk,
          name: ev.name,
          model: ev.model || prevBlk.model,
          state: ev.state,
          summary,
          steps,
          updatedAt: now,
        };
      } else {
        const summary = ev.summary?.trim() ?? "";
        state.blocks.push({
          kind: "subagent",
          id: ev.id,
          name: ev.name,
          model: ev.model ?? "",
          state: ev.state,
          summary,
          steps: summary ? [summary] : [],
          startedAt: now,
          updatedAt: now,
        });
      }
      return state;
    }
    case "subagentChange": {
      state.blocks = state.blocks.map((b) =>
        b.kind === "subagent" && b.id === ev.id
          ? { ...b, changes: [...(b.changes ?? []), ev.change] }
          : b,
      );
      return state;
    }
    case "done": {
      let a = current(state);
      // An answer that never streamed (a provider without deltas) still lands
      // last, below whatever came after the block above.
      if (!a.text && ev.text) {
        a = writing(state);
        if (!a.text) {
          a.text = ev.text;
          (a.timeline ??= []).push({ kind: "text", text: ev.text });
        }
      }
      a.streaming = false;
      a.finishedAt = Date.now();
      // the turn's full saving (RTK)
      state.saved = Math.max(state.saved, ev.savedTokens);
      if (ev.stored != null) a.stored = ev.stored;
      const prevStats = a.stats ?? {};
      const doneCacheRead = ev.cacheReadTokens ?? 0;
      const donePrompt = ev.promptTokens ?? 0;
      const doneCachePct =
        doneCacheRead > 0 && donePrompt + doneCacheRead > 0
          ? Math.min(100, Math.round((100 * doneCacheRead) / (donePrompt + doneCacheRead)))
          : prevStats.cacheHitPct;
      const doneOutput = ev.completionTokens > 0 ? ev.completionTokens : prevStats.outputTokens;
      const doneTtft =
        prevStats.ttftMs ?? (state.usage?.ttftMs && state.usage.ttftMs > 0 ? state.usage.ttftMs : undefined);
      if (doneTtft !== undefined || doneCachePct !== undefined || doneOutput !== undefined) {
        a.stats = {
          ...(doneTtft !== undefined ? { ttftMs: doneTtft } : {}),
          ...(doneCachePct !== undefined ? { cacheHitPct: doneCachePct } : {}),
          ...(doneOutput !== undefined ? { outputTokens: doneOutput } : {}),
        };
      }
      if (ev.userMessageId != null) {
        state.blocks = attachUserMessageId(state.blocks, ev.userMessageId);
      }
      return state;
    }
    case "failed": {
      const a = writing(state);
      a.streaming = false;
      a.finishedAt = Date.now();
      a.error = ev.message;
      return state;
    }
    default:
      return prev;
  }
}

/** `turn:done`: the turn is over, whatever it said. Nothing is left to answer,
 * and a turn that ended without its own `done`/`failed` says so instead of
 * leaving a silent or still-"typing" answer behind. */
/** A message typed while the turn runs: shown at once as queued, so it does
 * not look gone while it waits for the next step to read it. */
export function queueSteer(prev: TurnState, text: string): TurnState {
  const t = text.trim();
  return {
    ...prev,
    blocks: [...prev.blocks, { kind: "note", text: `Na fila (lido no próximo passo): ${t}`, queued: t }],
  };
}

/** Drops the queued bubbles: their text was read, or went back to the box. */
export function dropQueued(prev: TurnState): TurnState {
  if (!prev.blocks.some((b) => b.kind === "note" && b.queued != null)) return prev;
  return { ...prev, blocks: prev.blocks.filter((b) => !(b.kind === "note" && b.queued != null)) };
}

export function finishTurn(prev: TurnState, cancelled = false): TurnState {
  const state = { ...dropQueued(prev), busy: false, approvals: [], question: null };
  const last = [...state.blocks].reverse().find((b) => b.kind === "assistant");
  // Stop pressed: not a failure. Close the partial answer and say so neutrally.
  if (cancelled) {
    if (last?.streaming) {
      const a = current(state);
      a.streaming = false;
      a.finishedAt = Date.now();
    }
    state.blocks = [...state.blocks, { kind: "note", text: "Interrompido" }];
    return state;
  }
  if (!last || (last.streaming && !last.error)) {
    const a = current(state);
    a.streaming = false;
    a.finishedAt = Date.now();
    a.error = "O turno terminou sem resposta.";
  }
  return state;
}

/** Attaches `userMessageId` directly to the last un-indexed `user` block
 * when the backend delivers it on `done`, avoiding a full history refetch. */
export function attachUserMessageId(blocks: Block[], userMessageId: number): Block[] {
  let i = blocks.length - 1;
  while (i >= 0 && !(blocks[i].kind === "user" && (blocks[i] as { id?: number }).id == null)) i--;
  if (i < 0 || blocks.some((b) => b.kind === "user" && b.id === userMessageId)) return blocks;
  const out = [...blocks];
  out[i] = { ...(blocks[i] as Block & { kind: "user" }), id: userMessageId };
  return out;
}

/** The prompt just sent has no row id until the store has it ("Editar" needs
 * one): it is the newest user row stored before the answer `stored` (all rows
 * when the turn failed before storing an answer). By position, not by text: a
 * repeated prompt or a stored text that differs still finds its row.
 * ponytail: hook/tool context rows are user rows too and would win if a turn
 * adds one; send `raw` kinds in ChatMessage if that shows up. */
export function borrowIds(blocks: Block[], list: ChatMessage[], stored?: number | null): Block[] {
  let i = blocks.length - 1;
  while (i >= 0 && !(blocks[i].kind === "user" && (blocks[i] as { id?: number }).id == null)) i--;
  let row: ChatMessage | undefined;
  for (const m of list) if (m.role === "user" && m.id != null && (stored == null || m.id < stored)) row = m;
  if (i < 0 || !row || blocks.some((b) => b.kind === "user" && b.id === row!.id)) return blocks;
  const out = [...blocks];
  out[i] = { ...(blocks[i] as Block & { kind: "user" }), id: row.id };
  return out;
}

/** Stored rows as the live view draws them: everything between two prompts is
 * one answer (text of every step, its tool calls as tool lines, the final row's
 * id), so a reopened chat shows tool output as tool lines, not as answers, and
 * a step that only called tools leaves no empty bubble. */
/** The prompt as typed: `@file` / `@server:resource` contents the host
 * appended for the model are not shown back in the bubble. */
export function stripAttachments(text: string): string {
  return text.replace(/\n\n<(arquivo|recurso) [^>]*>[\s\S]*?<\/\1>/g, "");
}

/** The first line every stored compaction summary starts with. */
export function isSummaryText(content: string): boolean {
  return (
    content.startsWith("[summary of the earlier conversation") ||
    content.startsWith("[resumo da conversa anterior")
  );
}

type StoredChild = NonNullable<ChatMessage["subagent_activity"]>[number];

function childCard(child: StoredChild): Block {
  return {
    kind: "subagent",
    id: child.id,
    name: child.name ?? "subagente",
    model: child.model ?? "",
    state: child.state === "running" ? "cancelled" : child.state ?? "cancelled",
    summary: child.summary ?? "",
    steps: [],
    changes: child.changes,
    startedAt: 0,
    updatedAt: 0,
  };
}

/** `sub-12` → 12, for the order children were started in. */
function childNumber(id: string): number {
  const n = Number(id.match(/(\d+)$/)?.[1]);
  return Number.isFinite(n) ? n : Number.MAX_SAFE_INTEGER;
}

const NOTICE_MARK = "\n[aviso automático do Zerith";

/** A notice the app wrote into the conversation (a monitor, a job or a session
 * that ended), as one line. `null` for anything the person wrote.
 * "[Monitor job-3: deploy]\nDEPLOY OK..." -> "Monitor (deploy): DEPLOY OK..." */
export function noticeText(text: string): string | null {
  if (!text.startsWith("[") || !text.includes(NOTICE_MARK)) return null;
  const lines = text
    .slice(0, text.lastIndexOf(NOTICE_MARK))
    .split("\n")
    .filter((l) => l.trim());
  const [, kind, name, rest] = /^\[(\w+) [^:\]]+: (.+?)\]\s*(.*)$/.exec(lines[0] ?? "") ?? [];
  if (!kind) return lines[0] ?? "";
  const body = kind === "Monitor" ? (lines.find((l) => !l.startsWith("[Monitor ")) ?? rest) : rest;
  return `${kind} (${name}): ${body}`;
}

export function toBlocks(list: ChatMessage[]): Block[] {
  const out: Block[] = [];
  let a: Answer | null = null;
  // The answer of this turn written so far, when a summary or a child's card
  // closed it: the next block goes on with it (no second avatar).
  let above: Answer | null = null;
  // `tool_calls`: [{id, name, arguments}] on a step, {tool_call_id} on a result
  // (old rows may lack them; the tool line then just lacks its argument).
  const calls = new Map<string, string>();
  // The turn's last row records its children; a card is drawn where its
  // `agent` call started it, as the live view does, not under the answer.
  const records = list.flatMap((m, at) => (Array.isArray(m.subagent_activity) ? [{ at, children: m.subagent_activity }] : []));
  const placed = new Set<string>();
  const key = (at: number, id: string) => `${at}:${id}`;
  const pending: Block[] = [];
  /** The child an `agent` result at row `i` started: by its id when the
   * result names it (background), else the next one not drawn yet. */
  const startedBy = (i: number, content: string): Block | null => {
    const rec = records.find((r) => r.at > i);
    if (!rec) return null;
    const named = content.match(/^(sub-\d+) iniciado/)?.[1];
    const child = named
      ? rec.children.find((c) => c.id === named)
      : [...rec.children].sort((x, y) => childNumber(x.id) - childNumber(y.id)).find((c) => !placed.has(key(rec.at, c.id)));
    if (!child || placed.has(key(rec.at, child.id))) return null;
    placed.add(key(rec.at, child.id));
    return childCard(child);
  };
  /** Cards waiting for the step's other results: drawn below the answer so
   * far, and what the turn says next goes on below them. */
  const shown = (b: Answer | null): b is Answer => Boolean(b && (b.text || b.tools.length || b.reasoning));
  const flush = () => {
    if (!pending.length) return;
    if (shown(a)) above = a;
    out.push(...pending.splice(0));
    a = null;
  };
  const open = (): Answer => {
    const b: Answer = { kind: "assistant", text: "", reasoning: "", tools: [], timeline: [], streaming: false };
    if (above) {
      above.split = true;
      b.cont = true;
    }
    above = null;
    out.push(b);
    return b;
  };
  list.forEach((m, i) => {
    if (m.role !== "tool") flush();
    // A compaction summary is the agent's note to itself, not the person's
    // message (older ones are recognized by their first line).
    if (m.role === "user" && (m.summary || isSummaryText(m.content))) {
      out.push({ kind: "note", summary: true, text: m.content.replace(/^\[[^\]\n]*\]\n?/, "") });
      if (shown(a)) above = a;
      a = null;
      return;
    }
    if (m.role === "user") {
      const notice = noticeText(m.content);
      if (notice !== null) out.push({ kind: "note", text: notice });
      else out.push({ kind: "user", text: stripAttachments(m.content), id: m.id });
      a = null;
      above = null;
      return;
    }
    const b: Answer = a ?? (a = open());
    const run = b.timeline!;
    const tc = m.tool_calls as { id?: string; arguments?: string; tool_call_id?: string }[] | { tool_call_id?: string } | null | undefined;
    if (m.role === "tool") {
      const callId = Array.isArray(tc) ? undefined : tc?.tool_call_id;
      const id = callId ?? `row${m.id ?? b.tools.length}`;
      b.tools.push({ id, name: m.tool_name ?? "ferramenta", args: (callId && calls.get(callId)) || "", ok: !toolFailed(m.content), preview: m.content });
      if (!run.some((it) => it.kind === "tool" && it.id === id)) run.push({ kind: "tool", id });
      if (m.tool_name === "agent" && !toolFailed(m.content)) {
        const card = startedBy(i, m.content);
        if (card) pending.push(card);
      }
      return;
    }
    if (m.reasoning) {
      b.reasoning = b.reasoning ? `${b.reasoning}\n\n${m.reasoning}` : m.reasoning;
      run.push({ kind: "reasoning", text: m.reasoning });
    }
    if (m.content) {
      b.text = b.text ? `${b.text}\n\n${m.content}` : m.content;
      run.push({ kind: "text", text: m.content });
    }
    if (Array.isArray(tc)) {
      for (const c of tc) {
        if (!c.id) continue;
        calls.set(c.id, c.arguments ?? "");
        run.push({ kind: "tool", id: c.id });
      }
    }
    if (m.role === "assistant") b.stored = m.id;
    // Children no `agent` result placed (older rows): under the answer, as before.
    if (Array.isArray(m.subagent_activity)) {
      for (const child of m.subagent_activity) {
        if (placed.has(key(i, child.id))) continue;
        placed.add(key(i, child.id));
        out.push(childCard(child));
      }
    }
  });
  flush();
  // A timeline entry for a call whose result never came: the tool line is
  // drawn from `tools`, so drop ids without one.
  for (const blk of out) {
    if (blk.kind !== "assistant" || !blk.timeline) continue;
    const have = new Set(blk.tools.map((t) => t.id));
    blk.timeline = blk.timeline.filter((it) => it.kind !== "tool" || have.has(it.id));
  }
  return out.filter((b) => b.kind !== "assistant" || b.text || b.tools.length || b.reasoning);
}

/** A stored tool output the runtime wrote for a failed call: `erro: …`
 * (the tool returned an error), `negado…` (policy, hook or the person) or
 * `[cancelado]`.
 * ponytail: the store keeps no success flag, so this reads the prefix; a
 * successful output that itself starts with `erro:` shows as failed. Store
 * `ok` next to `tool_call_id` in the runtime if that ever matters. */
export function toolFailed(output: string): boolean {
  // A command that exited non-zero says so on its second line (builtin.rs);
  // without it a reopened chat drew a failed `cargo test` as done.
  return /^(erro:|negado|\[cancelado\])/.test(output) || /^exit \S+\r?\n\[o comando FALHOU\]/.test(output);
}

/** A command that ran and exited non-zero (`exit 1`, or killed by a signal):
 * the tool worked and reported the command's failure. It reads as a warning,
 * kept apart from a tool that broke, which stays red (Hermes Desktop does the
 * same: red only for explicit failures). */
export function exitedNonZero(output: string | undefined): boolean {
  return /^exit (?:-?[1-9]\d*|sinal)\b/.test(output ?? "");
}

/** The first line of a prompt, for the bar that keeps it in sight while its
 * answer scrolls: attached images and `@file` contents left out. */
export function promptHeadline(text: string): string {
  const plain = stripAttachments(text).replace(/^!\[[^\]\n]*\]\(<[^>\n]+>\)\s*$/gm, "");
  return plain.split(/\r?\n/).map((l) => l.trim()).find((l) => l.length > 0) ?? "";
}

/** Token count as the meter shows it. */
export function tokenTotal(usage: TurnState["usage"]): number {
  return usage ? usage.input + usage.output : 0;
}
