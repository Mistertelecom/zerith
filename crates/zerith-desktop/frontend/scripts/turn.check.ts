// node scripts/turn.check.ts — the turn reducer, the stored-chat rebuild and
// the prompt id borrow.
import assert from "node:assert";
import { applyEvent, borrowIds, emptyTurn, exitedNonZero, finishTurn, noticeText, promptHeadline, queueSteer, toBlocks, toolFailed, type Block, type TurnState } from "../src/lib/turn.ts";
import type { ChatMessage } from "../src/lib/api.ts";

const run = (s: TurnState, evs: unknown[]) => evs.reduce<TurnState>((acc, ev) => applyEvent(acc, ev as never), s);
const asst = (b: Block) => b as Block & { kind: "assistant" };

// text after a tool call is a new paragraph
const s = run(emptyTurn, [
  { type: "delta", text: "Vou gerar." },
  { type: "toolCall", id: "1", name: "generate_video", args: "{}" },
  { type: "delta", text: "Pronto!" },
  { type: "delta", text: " Feito." },
]);
assert.equal(asst(s.blocks[0]).text, "Vou gerar.\n\nPronto! Feito.");
assert.equal(emptyTurn.blocks.length, 0, "emptyTurn is never written into");

// copy on write: the previous state and untouched blocks keep their references
const note: Block = { kind: "note", text: "antes" };
const before: TurnState = { ...emptyTurn, blocks: [note, { kind: "assistant", text: "a", reasoning: "", tools: [{ id: "t", name: "x", args: "" }], streaming: true }] };
const frozen = JSON.stringify(before);
const after = run(before, [{ type: "delta", text: "b" }, { type: "toolResult", id: "t", name: "x", ok: true, preview: "p" }]);
assert.equal(JSON.stringify(before), frozen, "prev never mutated");
assert.equal(after.blocks[0], note, "untouched block keeps its reference");
assert.notEqual(after.blocks[1], before.blocks[1]);
assert.equal(asst(after.blocks[1]).text, "a\n\nb");
assert.equal(asst(after.blocks[1]).tools[0].preview, "p");
assert.equal(applyEvent(after, { type: "step", n: 1 }), after, "ignored event = same state");
assert.equal(run(emptyTurn, [{ type: "autoCompacted", before: 1000, after: 10 }]).blocks[0].kind, "note");

// turn:done clears the cards and never leaves a silent, still-typing answer
const waiting = run({ ...emptyTurn, busy: true }, [
  { type: "approval", id: 7, tool: "web_fetch", summary: "x" },
  { type: "approval", id: 8, tool: "shell", summary: "y" },
]);
assert.equal(waiting.approvals[0]?.id, 7);
assert.equal(waiting.approvals.length, 2);
const ended = finishTurn(waiting);
assert.equal(ended.busy, false);
assert.deepEqual(ended.approvals, []);
assert.match(asst(ended.blocks[0]).error ?? "", /sem resposta/);
const stopped = finishTurn(run({ ...emptyTurn, busy: true }, [{ type: "delta", text: "parc" }]), true);
assert.equal(asst(stopped.blocks[0]).error, undefined);
assert.equal(asst(stopped.blocks[0]).streaming, false);
assert.deepEqual(stopped.blocks[1], { kind: "note", text: "Interrompido" });
const answered = finishTurn(run({ ...emptyTurn, busy: true }, [{ type: "delta", text: "oi" }, { type: "done", stored: 9, text: "oi", promptTokens: 0, completionTokens: 0, savedTokens: 0, modelUsed: null }]));
assert.equal(asst(answered.blocks[0]).error, undefined);
assert.equal(asst(answered.blocks[0]).stored, 9);

// a stored agentic chat: tool rows become tool lines of one answer, no empty bubbles
const rows = [
  { id: 1, role: "user", content: "Liste", reasoning: null, tool_name: null },
  { id: 2, role: "assistant", content: "", reasoning: null, tool_name: null, tool_calls: [{ id: "c1", name: "list_dir", arguments: '{"path":"."}' }] },
  { id: 3, role: "tool", content: "AGENTS.md", reasoning: null, tool_name: "list_dir", tool_calls: { tool_call_id: "c1" } },
  { id: 4, role: "assistant", content: "Total: 1.", reasoning: null, tool_name: null },
  { id: 5, role: "user", content: "Liste", reasoning: null, tool_name: null },
  { id: 6, role: "assistant", content: "", reasoning: null, tool_name: null },
  { id: 7, role: "tool", content: "saída", reasoning: null, tool_name: "shell" },
  { id: 8, role: "assistant", content: "Feito.", reasoning: null, tool_name: null },
] as ChatMessage[];
const blocks = toBlocks(rows);
assert.deepEqual(blocks.map((b) => b.kind), ["user", "assistant", "user", "assistant"]);
const a1 = asst(blocks[1]);
assert.equal(a1.text, "Total: 1.");
assert.equal(a1.stored, 4);
assert.deepEqual(a1.tools, [{ id: "c1", name: "list_dir", args: '{"path":"."}', ok: true, preview: "AGENTS.md" }]);
assert.equal(asst(blocks[3]).tools[0].name, "shell", "works without tool_calls too");
assert.equal(asst(blocks[3]).stored, 8);
assert.equal(toBlocks([{ id: 1, role: "assistant", content: "", reasoning: null, tool_name: null }] as ChatMessage[]).length, 0);

// reopened chat: real arguments per call id, and failed calls stay failed
const failedRows = [
  { id: 1, role: "user", content: "Rode", reasoning: null, tool_name: null },
  { id: 2, role: "assistant", content: "", reasoning: null, tool_name: null, tool_calls: [{ id: "a", name: "shell", arguments: '{"command":"cargo test"}' }, { id: "b", name: "write_file", arguments: '{"path":"x"}' }] },
  { id: 3, role: "tool", content: "erro: exit 101\n--- stderr\nfalhou", reasoning: null, tool_name: "shell", tool_calls: { tool_call_id: "a" } },
  { id: 4, role: "tool", content: "negado pelo usuário", reasoning: null, tool_name: "write_file", tool_calls: { tool_call_id: "b" } },
  { id: 5, role: "assistant", content: "Os testes falham.", reasoning: null, tool_name: null },
] as ChatMessage[];
const ft = asst(toBlocks(failedRows)[1]).tools;
assert.deepEqual(ft.map((t) => [t.id, t.args, t.ok]), [["a", '{"command":"cargo test"}', false], ["b", '{"path":"x"}', false]]);
assert.ok(toolFailed("[cancelado]") && toolFailed("negado: fora do workspace"));
assert.ok(!toolFailed("exit 0\n--- stdout\nok") && !toolFailed("AGENTS.md"));
// a reopened chat keeps a failed command failed; a benign exit stays ok
assert.ok(toolFailed("exit 1\n[o comando FALHOU]\n--- stderr\nerro"));
assert.ok(!toolFailed("exit 1\n[grep sem resultado: não é falha]\n"));
// a command that ran and exited non-zero is a warning, not a broken tool
assert.ok(exitedNonZero("exit 1\n[o comando FALHOU]") && exitedNonZero("exit sinal\n"));
assert.ok(!exitedNonZero("exit 0\nok") && !exitedNonZero("erro: arquivo não existe") && !exitedNonZero(undefined));
// the pinned bar shows the prompt's first real line
assert.equal(promptHeadline("![tela](<C:/x.png>)\n\n  Migre o cliente\nsegunda linha"), "Migre o cliente");
assert.equal(promptHeadline("leia\n\n<arquivo a.ts>conteudo</arquivo>"), "leia");

// the sent prompt borrows its row id by position, even when the text repeats
const live: Block[] = [...blocks, { kind: "user", text: "Liste" }];
const stored = [...rows, { id: 9, role: "user", content: "Liste", reasoning: null, tool_name: null }, { id: 10, role: "assistant", content: "ok", reasoning: null, tool_name: null }] as ChatMessage[];
const lent = borrowIds(live, stored, 10);
assert.equal((lent[4] as { id?: number }).id, 9);
assert.equal((lent[0] as { id?: number }).id, 1, "older prompts untouched");
assert.equal(borrowIds(lent, stored, 10), lent, "nothing to borrow = same list");
assert.equal((borrowIds(live, stored, null)[4] as { id?: number }).id, 9, "failed turn: newest user row");

// Onda 2: live toolProgress caps at 4000 chars on the open tool row and steered leaves a note
let liveState: TurnState = { ...emptyTurn, busy: true };
liveState = applyEvent(liveState, { type: "toolCall", id: "t1", name: "shell", args: '{"command":"ping"}' });
liveState = applyEvent(liveState, { type: "toolProgress", tool: "shell", chunk: "linha 1\n" });
liveState = applyEvent(liveState, { type: "toolProgress", tool: "shell", chunk: "x".repeat(4500) });
const liveTool = (liveState.blocks[0] as Extract<Block, { kind: "assistant" }>).tools[0];
assert.equal(liveTool.progress?.length, 4000);
liveState = applyEvent(liveState, { type: "steered", text: "foco no BGP" });
assert.deepEqual(liveState.blocks[1], { kind: "note", text: "Direcionado: foco no BGP" });
const agent = { id: "sub-1", name: "executor: patch", model: "model", summary: "working" };
const change = { path: "src/main.rs", kind: "modified" as const, diff: "-old\n+new\n" };
const delegated = run(emptyTurn, [
  { type: "subagent", ...agent, state: "running" },
  { type: "subagentChange", id: agent.id, change },
  { type: "subagent", ...agent, state: "limited", summary: "partial" },
]);
const reopened = toBlocks([{
  id: 11, role: "assistant", content: "Partial.", reasoning: null, tool_name: null,
  subagent_activity: [{ ...agent, state: "limited", summary: "partial", changes: [change] }],
}]);
for (const blocks of [delegated.blocks, reopened]) {
  const child = blocks.find((b) => b.kind === "subagent");
  assert.equal(child?.state, "limited");
  assert.deepEqual(child?.changes, [change]);
}

// pacing stays out of the card; a tool result replaces its action line
const actionState = run(emptyTurn, [
  { type: "subagent", ...agent, state: "running", summary: "passo 1 de 40" },
  { type: "subagent", ...agent, state: "running", summary: "passo 1 de 40 · lendo nota.txt" },
  { type: "subagent", ...agent, state: "running", summary: "passo 1 de 40 · lendo nota.txt · ok" },
]);
const actionChild = actionState.blocks.find((b) => b.kind === "subagent");
assert.deepEqual(actionChild?.steps, ["passo 1 de 40 · lendo nota.txt · ok"]);
// order of thought and tools: reasoning chunks and calls stay in event order
const timelineState = run(emptyTurn, [
  { type: "reasoning", text: "passo 1" },
  { type: "toolCall", id: "a", name: "shell", args: "{}" },
  { type: "toolResult", id: "a", name: "shell", ok: true, preview: "" },
  { type: "reasoning", text: "passo 2" },
  { type: "reasoning", text: " continua" },
  { type: "toolCall", id: "b", name: "shell", args: "{}" },
]);
assert.deepEqual(
  asst(timelineState.blocks[0]).timeline?.map((it) =>
    it.kind === "reasoning" ? { kind: "reasoning", text: it.text } : it,
  ),
  [
    { kind: "reasoning", text: "passo 1" },
    { kind: "tool", id: "a" },
    { kind: "reasoning", text: "passo 2 continua" },
    { kind: "tool", id: "b" },
  ],
);

// text between tools is kept as its own timeline segment; the last one is the
// final answer, so the activity card can show commentary in order.
const textState = run(emptyTurn, [
  { type: "delta", text: "Vou verificar." },
  { type: "toolCall", id: "a", name: "shell", args: "{}" },
  { type: "toolResult", id: "a", name: "shell", ok: true, preview: "" },
  { type: "delta", text: "Agora ajusto." },
  { type: "toolCall", id: "b", name: "shell", args: "{}" },
  { type: "toolResult", id: "b", name: "shell", ok: true, preview: "" },
  { type: "delta", text: "Pronto." },
]);
const textTimeline = asst(textState.blocks[0]).timeline!;
assert.deepEqual(
  textTimeline.map((it) => it.kind),
  ["text", "tool", "text", "tool", "text"],
);
assert.equal((textTimeline[4] as { text: string }).text, "Pronto.");
// The answer stays below what came in during its turn (seen live in two long
// chats): a child's card, a summary note or a steer opens a continuation, and
// the final answer is the last block on screen.
const kinds = (b: Block[]) => b.map((x) => x.kind);
const withCard = run({ ...emptyTurn, busy: true }, [
  { type: "delta", text: "Delego a revisão." },
  { type: "toolCall", id: "ag", name: "agent", args: "{}" },
  { type: "subagent", id: "sub-1", name: "review: mapa", model: "m", state: "running", summary: "" },
  { type: "toolResult", id: "ag", name: "agent", ok: true, preview: "sub-1 iniciado em segundo plano." },
  { type: "toolCall", id: "r", name: "read_file", args: "{}" },
  { type: "toolResult", id: "r", name: "read_file", ok: true, preview: "x" },
  { type: "delta", text: "Pronto." },
  { type: "done", stored: 5, text: "Pronto.", promptTokens: 0, completionTokens: 0, savedTokens: 0, modelUsed: null },
]);
assert.deepEqual(kinds(withCard.blocks), ["assistant", "subagent", "assistant"]);
assert.equal(asst(withCard.blocks[0]).tools[0].preview, "sub-1 iniciado em segundo plano.", "the result finds its call above the card");
assert.equal(asst(withCard.blocks[0]).split, true);
assert.equal(asst(withCard.blocks[0]).streaming, false);
assert.equal(asst(withCard.blocks[2]).cont, true);
assert.equal(asst(withCard.blocks[2]).text, "Pronto.");
assert.equal(asst(withCard.blocks[2]).stored, 5);
assert.equal(asst(withCard.blocks[2]).tools[0].name, "read_file");
assert.equal(finishTurn(withCard).blocks.length, 3, "a finished turn adds no error block");

const withSummary = run({ ...emptyTurn, busy: true }, [
  { type: "toolCall", id: "a", name: "shell", args: "{}" },
  { type: "autoCompacted", before: 100, after: 10 },
  { type: "toolResult", id: "a", name: "shell", ok: true, preview: "" },
  { type: "delta", text: "Feito." },
]);
assert.deepEqual(kinds(withSummary.blocks), ["assistant", "note", "assistant"]);
assert.equal(asst(withSummary.blocks[0]).tools[0].ok, true);

const steeredTurn = run({ ...emptyTurn, busy: true }, [
  { type: "delta", text: "Reinicio a VM." },
  { type: "steered", text: "e coloque onboot" },
  { type: "delta", text: "Feito, com onboot." },
]);
assert.deepEqual(kinds(steeredTurn.blocks), ["assistant", "note", "assistant"]);
assert.equal(asst(steeredTurn.blocks[2]).text, "Feito, com onboot.");

// A bubble typed and not read yet does not close the answer, and stays last.
let queuedTurn = run({ ...emptyTurn, busy: true }, [{ type: "delta", text: "Leio." }]);
queuedTurn = queueSteer(queuedTurn, "outra coisa");
queuedTurn = run(queuedTurn, [{ type: "delta", text: " Mais." }]);
assert.deepEqual(kinds(queuedTurn.blocks), ["assistant", "note"]);
assert.equal(asst(queuedTurn.blocks[0]).text, "Leio. Mais.");

// An answer that never streamed lands below the card too.
const unstreamed = run({ ...emptyTurn, busy: true }, [
  { type: "toolCall", id: "ag", name: "agent", args: "{}" },
  { type: "subagent", id: "sub-1", name: "explore", model: "m", state: "done", summary: "ok" },
  { type: "done", stored: 7, text: "Resposta.", promptTokens: 0, completionTokens: 0, savedTokens: 0, modelUsed: null },
]);
assert.deepEqual(kinds(unstreamed.blocks), ["assistant", "subagent", "assistant"]);
assert.equal(asst(unstreamed.blocks[2]).text, "Resposta.");

// A reopened chat: the same order, commentary in the activity, the card where
// its `agent` call started it, and the answer after a mid-turn summary goes on.
const reopenedTurn = toBlocks([
  { id: 1, role: "user", content: "Revise o mapa", reasoning: null, tool_name: null },
  { id: 2, role: "assistant", content: "Delego a revisão.", reasoning: null, tool_name: null, tool_calls: [{ id: "g", name: "agent", arguments: "{}" }] },
  { id: 3, role: "tool", content: "sub-2 iniciado em segundo plano. Siga.", reasoning: null, tool_name: "agent", tool_calls: { tool_call_id: "g" } },
  { id: 4, role: "assistant", content: "Enquanto isso, leio.", reasoning: null, tool_name: null, tool_calls: [{ id: "r", name: "read_file", arguments: "{}" }] },
  { id: 5, role: "tool", content: "conteúdo", reasoning: null, tool_name: "read_file", tool_calls: { tool_call_id: "r" } },
  { id: 6, role: "user", content: "[summary of the earlier conversation, written automatically]\n## Objetivo", reasoning: null, tool_name: null, summary: true },
  { id: 7, role: "assistant", content: "Pronto: 10 bugs corrigidos.", reasoning: null, tool_name: null, subagent_activity: [{ id: "sub-2", name: "review: mapa", state: "done", summary: "10 bugs", changes: [] }] },
] as ChatMessage[]);
assert.deepEqual(kinds(reopenedTurn), ["user", "assistant", "subagent", "assistant", "note", "assistant"]);
assert.deepEqual(asst(reopenedTurn[1]).timeline?.map((it) => it.kind), ["text", "tool"]);
assert.equal(asst(reopenedTurn[1]).split, true);
assert.equal(asst(reopenedTurn[3]).cont, true);
assert.deepEqual(asst(reopenedTurn[3]).timeline?.map((it) => it.kind), ["text", "tool"]);
assert.equal(asst(reopenedTurn[3]).split, true);
assert.equal(asst(reopenedTurn[5]).cont, true);
assert.equal(asst(reopenedTurn[5]).text, "Pronto: 10 bugs corrigidos.");
assert.equal(asst(reopenedTurn[5]).stored, 7);
// What the app wrote on its own is a note, never the person's bubble.
const mark = "\n[aviso automático do Zerith, não escrito pelo usuário: x]";
assert.equal(noticeText("[Monitor job-3: deploy]\nDEPLOY OK" + mark), "Monitor (deploy): DEPLOY OK");
assert.equal(noticeText("[Terminal term-4: core] encerrou com erro (exit 255). Últimas linhas:\nbye" + mark), "Terminal (core): encerrou com erro (exit 255). Últimas linhas:");
assert.equal(noticeText("[Terminal] abra o term-4"), null);
assert.deepEqual(kinds(toBlocks([{ id: 1, role: "user", content: "[Job job-1: make] terminou (exit 0)." + mark, reasoning: null, tool_name: null }] as ChatMessage[])), ["note"]);
console.log("turn ok");
