// Dev-only entry for `/preview.html`: renders the real App over the fake core
// and drives it to one scene, so a headless browser can photograph it.
//   ?scene=empty|chat|approval|question|settings|workflows  &tab=Contas  &open=anthropic  &theme=light
//   Servidores: ?scene=settings&tab=Servidores; editor remoto: ?scene=workflows[&runs=1|&node=n2]
//   Mídia: ?scene=settings&tab=Mídia (imagem) or &tab=Mídia&click=Vídeo (vídeo)
//   Canais/alerta: ?scene=channels (&alert=1)
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { emit } from "@tauri-apps/api/event";
import { installMock, messages } from "./mock";
import App from "../App";
import "@fontsource-variable/inter";
import "@fontsource-variable/jetbrains-mono";
import "../styles/index.css";

const q = new URLSearchParams(location.search);
const scene = q.get("scene") ?? "empty";
const theme = q.get("theme") ?? "dark";
// The scene drivers click Portuguese labels (Ajustes, Mídia): pt-BR unless &lang= says otherwise.
try {
  localStorage.setItem("zerith.lang", q.get("lang") ?? "pt-BR");
} catch {
  /* no storage: the app falls back to English */
}
installMock(theme);

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** First clickable element under `scope` whose visible text or label is `text`. */
function byText(text: string, scope = "body"): HTMLElement | null {
  const all = [...document.querySelectorAll<HTMLElement>(`${scope} :is(button, [role=tab], a)`)];
  return (
    all.find((b) => b.getAttribute("aria-label") === text) ??
    all.find((b) => b.innerText.trim() === text) ??
    all.find((b) => b.innerText.trim().startsWith(text)) ??
    null
  );
}

async function until(fn: () => HTMLElement | null, ms = 3000): Promise<HTMLElement | null> {
  for (let t = 0; t < ms; t += 50) {
    const el = fn();
    if (el) return el;
    await wait(50);
  }
  return null;
}

const turn = (ev: unknown) => emit("turn:event", ["s1", ev]);

const cli = (_host: string, cmds: string[]) =>
  cmds.map((c) => `### ${c}\n${c.includes("ospf") ? "Neighbor ID  Pri  State     Dead Time  Address     Interface\n10.255.0.2   1    FULL/BDR  00:00:36   10.9.9.2    Te0/0/1\n10.255.0.7   1    FULL/DR   00:00:31   10.9.9.18   Te0/0/3" : "TenGigabitEthernet0/0/1 is up, line protocol is up\n  MTU 1500 bytes, BW 10000000 Kbit/sec\n  0 input errors, 0 CRC, 0 output drops"}`).join("\n\n");

async function driveNetwork() {
  let n = 0;
  // What the core would have stored: the app reads it back when a turn ends.
  const stored: typeof messages.s1 = [];
  const call = async (name: string, args: object, preview: string, ok = true) => {
    const id = `n${++n}`;
    await turn({ type: "toolCall", id, name, args: JSON.stringify(args) });
    await turn({ type: "toolResult", id, name, ok, preview });
    stored.push(
      { role: "assistant", content: "", reasoning: null, tool_name: null, tool_calls: [{ id, name, arguments: JSON.stringify(args) }] },
      { role: "tool", content: preview, reasoning: null, tool_name: name, tool_calls: { tool_call_id: id } },
    );
  };
  const say = async (text: string) => {
    await turn({ type: "delta", text });
    stored.push({ role: "assistant", content: text, reasoning: null, tool_name: null });
  };
  await turn({ type: "route", accountId: "claude-assinatura", provider: "anthropic", model: "claude-sonnet-5-5", attempts: 1 });
  await turn({ type: "reasoning", text: "Preciso ver a vizinhança dos dois lados antes de concluir." });
  await call("skill_load", { name: "bgp-ospf-mpls-tshoot" }, "# OSPF\n...");
  await call("net_connect", { device: "acme/core" }, "term-1 conectado via ssh a acme/core (192.0.2.1, vendor=cisco_iosxe, role=core)\nCORE#");
  await call("net_connect", { device: "acme/borda" }, "term-2 conectado via ssh a acme/borda (192.0.2.2, vendor=mikrotik_router_os)\n[admin@BORDA] >");
  await call("terminal_batch", { id: "term-1", commands: ["show ip ospf neighbor", "show ip ospf interface brief", "show interfaces Te0/0/1"] }, cli("CORE", ["show ip ospf neighbor", "show ip ospf interface brief", "show interfaces Te0/0/1"]));
  await say("A adjacência está `FULL`, então o problema não é o vizinho. Vou comparar o tipo de rede dos dois lados.");
  await call("terminal_batch", { id: "term-2", commands: ["/routing ospf interface print detail", "/ip route print where ospf"] }, cli("BORDA", ["/routing ospf interface print detail", "/ip route print where ospf"]));
  await call("terminal_send", { id: "term-1", input: "show ip ospf database router 10.255.0.2" }, "  Adv Router is not-reachable in topology Base with MTID 0");
  await call("terminal_send", { id: "term-1", input: "show ip rout ospf | head -5" }, "[esta CLI não tem os filtros do Linux]\n% Invalid input detected", false);
  await call("bash", { command: "ping -n 4 10.9.9.2" }, "Resposta de 10.9.9.2: bytes=32 tempo<1ms TTL=64\nPacotes: Enviados = 4, Recebidos = 4");
  await call("bash", { command: "python -c \"print(1)\"" }, "exit 1\n[o comando FALHOU]\nTraceback", false);
  if (q.get("done")) {
    await say("**Causa:** o tipo de rede OSPF é diferente nas duas pontas do enlace.\n\n| Lado | Interface | Tipo de rede |\n|---|---|---|\n| Core (Cisco) | `Te0/0/1` | `BROADCAST` |\n| Borda (MikroTik) | `sfp1` | `ptp` |\n\nA adjacência sobe, mas o core descarta as rotas do vizinho.\n\n### Correção\n\n```\ninterface TenGigabitEthernet0/0/1\n ip ospf network point-to-point\n```\n\nA sessão OSPF cai por alguns segundos ao aplicar.");
    await turn({ type: "usage", input: 41_200, output: 2_350 });
    await turn({ type: "done", stored: 9, text: "", promptTokens: 0, completionTokens: 0, savedTokens: 0, modelUsed: null });
    messages.s1.push(...stored);
    await emit("turn:done", "s1");
  } else {
    await turn({ type: "toolCall", id: "live", name: "terminal_batch", args: JSON.stringify({ id: "term-1", commands: ["show running-config | section ospf"] }) });
    await turn({ type: "toolProgress", toolCallId: "live", tool: "terminal_batch", chunk: "router ospf 1\n router-id 10.255.0.1\n network 10.9.9.0 0.0.0.3 area 0" });
  }
  if (q.get("tab") === "expand") {
    await wait(200);
    document.querySelectorAll<HTMLElement>(".activity-toggle").forEach((b) => b.click());
  }
}

async function drive() {
  if (scene === "settings") {
    (await until(() => byText("Ajustes")))?.click();
    const tab = q.get("tab");
    // Scoped: the sidebar also has a "Memória" button (it pauses memory).
    if (tab) (await until(() => byText(tab, ".settings-nav")))?.click();
    // ?open=<catalogue id>: the Contas connect sheet for that card
    const open = q.get("open");
    if (open) (await until(() => document.querySelector<HTMLElement>(`[data-entry="${open}"]`)))?.click();
    // Skills: &sub=Catálogo opens a sub-tab, &repo=owner/name opens a repository.
    const sub = q.get("sub");
    if (sub) (await until(() => byText(sub, ".pn-toolbar")))?.click();
    // &click=<button text>: one more click in the panel (Importar do Hermes, Testar codebase-memory-mcp).
    for (const c of q.getAll("click")) {
      (await until(() => byText(c, ".settings-body")))?.click();
      await wait(300);
    }
    const repo = q.get("repo");
    if (repo) (await until(() => byText(`Abrir ${repo}`)))?.click();
    // Delegação: &pick=Modelo: Principal opens that picker; &scroll=<px|bottom> scrolls the body.
    const pick = q.get("pick");
    if (pick) (await until(() => byText(pick)))?.click();
    const scroll = q.get("scroll");
    const body = scroll ? await until(() => document.querySelector<HTMLElement>(".settings-body")) : null;
    if (body) {
      await wait(300);
      body.scrollTop = scroll === "bottom" ? body.scrollHeight : Number(scroll);
    }
    return;
  }
  // Automações com workflows em servidor: ?scene=workflows (editor com
  // "Executar em", lista com saúde remota); &runs=1 abre as execuções do
  // servidor; &node=n2 seleciona o nó SSH (segredos no servidor).
  if (scene === "workflows") {
    (await until(() => byText("Automações", ".side-foot")))?.click();
    const card = await until(() => document.querySelector<HTMLElement>(".wf-roster-card"));
    card?.click();
    if (q.get("runs")) (await until(() => byText("Execuções", ".wf-insp-tabs")))?.click();
    const node = q.get("node");
    if (node) {
      await wait(400);
      document.querySelectorAll<HTMLElement>(".wf-node")[Number(node.replace(/\D/g, "")) - 1]?.click();
    }
    return;
  }
  if (scene === "empty") {
    // &menu=1 opens the model menu (with &nonet=1: network mode not set up).
    if (q.get("menu")) (await until(() => document.querySelector<HTMLElement>(".pill-model button, button.pill-model")))?.click();
    if (q.get("pick")) (await until(() => [...document.querySelectorAll<HTMLElement>("[role=option], [role=menuitemradio], .menu button")].find((b) => b.innerText.startsWith(q.get("pick")!)) ?? null))?.click();
    return;
  }
  // Automações: ?scene=channels abre o modal de canais e lista os grupos da
  // Evolution; &alert=1 fica no editor (seção "Alerta de falha").
  if (scene === "channels") {
    (await until(() => byText("Automações")))?.click();
    if (q.get("alert")) return;
    (await until(() => byText("Canais")))?.click();
    (await until(() => byText("Escolher grupo")))?.click();
    return;
  }

  (await until(() => byText("Migrar o cliente HTTP do provedor OpenAI")))?.click();
  await wait(300);
  // A long network request: many commands, five open sessions (&terms=1),
  // one failure, prose between the steps. &done=1 ends the turn.
  if (scene === "rede") {
    await driveNetwork();
    return;
  }
  await turn({ type: "route", accountId: "claude-assinatura", provider: "anthropic", model: "claude-sonnet-5-5", attempts: 1 });
  await turn({
    type: "tasks",
    items: [
      ["Ler openai.rs e mapear os usos", "completed"],
      ["Trocar o cliente mantendo a API", "in_progress"],
      ["Rodar cargo test -p zerith-providers", "pending"],
    ].map(([subject, status], i) => ({
      id: i + 1,
      session_id: "s1",
      subject,
      description: "",
      status,
      blocks: [],
      blocked_by: [],
      created_at: 0,
      updated_at: 0,
    })),
  });
  await turn({ type: "reasoning", text: "Preciso ver onde o agente é criado antes de editar." });
  await turn({ type: "toolCall", id: "t1", name: "read_file", args: '{"path":"crates/zerith-providers/src/openai.rs"}' });
  await turn({ type: "toolResult", id: "t1", name: "read_file", ok: true, preview: "pub struct Client {\n    cfg: ProviderConfig,\n    agent: ureq::Agent,\n}" });
  await turn({ type: "toolCall", id: "t2", name: "grep", args: '{"pattern":"AgentBuilder"}' });
  await turn({ type: "toolResult", id: "t2", name: "grep", ok: true, preview: "openai.rs:74  let agent = ureq::AgentBuilder::new()" });
  await turn({ type: "toolCall", id: "t3", name: "bash", args: '{"command":"cargo test -p zerith-providers"}' });
  await turn({
    type: "toolResult",
    id: "t3",
    name: "bash",
    ok: false,
    preview:
      "exit 1\n[o comando FALHOU]\nerror[E0063]: missing field `auth` in initializer of `Client`\n  --> crates/zerith-providers/src/openai.rs:41:9",
  });
  await turn({ type: "notice", text: "Contexto em **72%**: compacte com `/compact` se a conversa crescer." });
  await turn({ type: "subagent", id: "sa1", name: "explorer: mapear usos de `ureq`", state: "running", summary: "Lendo `codex.rs` e `http.rs`…", model: "anthropic:claude-haiku-4-5" });
  await turn({ type: "delta", text: "Achei o ponto: o agente é recriado a cada chamada. " });
  await turn({ type: "delta", text: "Vou extrair `http::client` e reaproveitar a conexão." });
  await turn({ type: "usage", input: 41_200, output: 2_350 });
  await turn({ type: "saved", tool: "bash", before: 9_000, after: 1_200 });

  // &tab=expand (shots.sh: `chat:expand`): abre raciocínio e ferramentas do
  // histórico; &scroll=<px|top> rola a transcrição para fotografar o meio.
  if (q.get("tab") === "expand") {
    await wait(300);
    document.querySelectorAll<HTMLElement>(".think-head, .tool-head:not(:disabled), .msg-user-more").forEach((b) => b.click());
  }
  const chatScroll = q.get("scroll") ?? (q.get("tab") === "top" ? "0" : null);
  if (chatScroll) {
    await wait(400);
    const t = document.querySelector<HTMLElement>(".transcript");
    if (t) t.scrollTop = Number(chatScroll);
  }

  if (scene === "approval") {
    await turn({ type: "approval", id: 7, tool: "bash", summary: "cargo test -p zerith-providers --all-features", always: "shell(cargo test *)" });
  }
  // The turn ended with a monitor still running; it prints, and the app
  // starts a turn on its own (`turn:wake`) that answers the notice.
  if (scene === "wake") {
    const done = { type: "done", stored: 9, text: "", promptTokens: 0, completionTokens: 0, savedTokens: 0, modelUsed: null };
    await turn(done);
    await emit("turn:done", "s1");
    await wait(400);
    await emit("turn:wake", [
      "s1",
      "[Monitor job-3: deploy em produção]\nDEPLOY CONCLUIDO: 4/4 etapas ok\n\n[Monitor job-3: deploy em produção] terminou (exit 0).\n[aviso automático do Zerith, não escrito pelo usuário]",
    ]);
    await wait(200);
    await turn({ type: "delta", text: "O deploy terminou: as 4 etapas passaram e o monitor saiu com exit 0." });
    await turn({ ...done, stored: 10 });
    await emit("turn:done", "s1");
  }
  // &learned=1: the background review's note under the answer.
  if (q.get("learned")) {
    await turn({ type: "done", stored: 9, text: "", promptTokens: 0, completionTokens: 0, savedTokens: 0, modelUsed: null });
    await emit("turn:learned", [
      "s1",
      [
        { kind: "memória", op: "add", text: "O usuário prefere respostas curtas", id: 4, name: null, previous: null },
        { kind: "skill", op: "create", text: "Use when cmd.exe rejects POSIX flags", id: null, name: "windows-cmd-shell", previous: null },
      ],
    ]);
  }
  if (scene === "question") {
    await turn({
      type: "question",
      id: 3,
      questions: [
        {
          header: "Escopo",
          question: "Mantenho o retry atual ou troco pela política nova?",
          multi_select: false,
          options: [
            { label: "Manter", description: "Menor diff, mesmo comportamento" },
            { label: "Trocar", description: "Backoff exponencial com jitter" },
          ],
        },
      ],
    });
  }
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
void drive();
