#!/usr/bin/env node
// Deterministic OpenAI-compatible SSE provider used by the mobile E2E smoke.
//
// It never calls a real model and never spends credits. The scenarios are
// picked from the user's latest text so the real Zerith runtime (tool loop,
// approvals, ask_user, store) can be exercised end to end:
//
//   "aprovacao"  -> asks to run `shell` (requires approval in `default` mode)
//   "pergunta"   -> calls `ask_user` with two questions
//   anything else -> streams a small Markdown answer
//
// Usage:
//   node scripts/mobile-mock-provider.mjs --port 9911
//   ZERITH_PROVIDER=openai ZERITH_BASE_URL=http://127.0.0.1:9911/v1 \
//   ZERITH_API_KEY=mock ZERITH_MODEL=mock-model ... zerith mobile serve
import http from "node:http";

const args = process.argv.slice(2);
const portArg = args.indexOf("--port");
const PORT = Number(portArg >= 0 ? args[portArg + 1] : process.env.MOCK_PROVIDER_PORT || 9911);
const HOST = "127.0.0.1";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function contentText(m) {
  if (typeof m?.content === "string") return m.content;
  if (Array.isArray(m?.content)) {
    return m.content.map((p) => (typeof p === "string" ? p : p?.text || "")).join(" ");
  }
  return "";
}

// The runtime may append a second `user` message carrying a dynamic
// <system-reminder> after the real prompt, so read every user message instead
// of only the last one.
function latestUserText(messages) {
  return messages
    .filter((m) => m && m.role === "user")
    .map(contentText)
    .filter(Boolean)
    .join("\n");
}

function userPromptText(messages) {
  const all = messages.filter((m) => m && m.role === "user").map(contentText);
  return all.find((t) => !t.trimStart().startsWith("<system-reminder>")) || all[all.length - 1] || "";
}

function lastAssistantHadToolCall(messages) {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (m && m.role === "assistant") return Array.isArray(m.tool_calls) && m.tool_calls.length > 0;
  }
  return false;
}

function toolResults(messages) {
  return messages.filter((m) => m && m.role === "tool");
}

function scenario(messages) {
  const user = userPromptText(messages).toLowerCase();
  const usedTool = lastAssistantHadToolCall(messages);
  const tools = toolResults(messages);
  const results = tools.map((t) => (typeof t.content === "string" ? t.content : JSON.stringify(t.content)));
  if (/aprovac|aprovaç|shell/.test(user) && !usedTool) {
    return {
      kind: "tool",
      chunks: ["Vou executar uma verificação rápida no terminal para confirmar o acesso. "],
      // `echo` is classified as a read-only command and never asks for
      // approval. Creating a throwaway directory is a real write, so the
      // runtime must surface an `approval` event before running it.
      tool: { name: "shell", arguments: JSON.stringify({ command: "mkdir zerith-mobile-aprovado" }) },
    };
  }
  if (/pergunta|ask|escolh/.test(user) && !usedTool) {
    return {
      kind: "tool",
      chunks: ["Antes de continuar preciso de duas decisões suas."],
      tool: {
        name: "ask_user",
        arguments: JSON.stringify({
          questions: [
            {
              header: "Ambiente",
              question: "Em qual ambiente devo aplicar a mudança?",
              options: [
                { label: "Laboratório", description: "Teste isolado, sem impacto em clientes." },
                { label: "Produção", description: "Rede em operação; requer janela de manutenção." },
              ],
              multi_select: false,
            },
            {
              header: "Escopo",
              question: "O que deve entrar nesta primeira entrega?",
              options: [
                { label: "Diagnóstico", description: "Somente leitura de estado e logs." },
                { label: "Correção", description: "Aplicar a configuração recomendada." },
                { label: "Monitoramento", description: "Criar alertas para o cenário." },
              ],
              multi_select: true,
            },
          ],
        }),
      },
    };
  }
  if (usedTool && results.length > 0) {
    const joined = results.join("\n");
    if (/aprovac|aprovaç|shell/.test(user)) {
      return {
        chunks: [
          "**Aprovado e executado.** O terminal criou `zerith-mobile-aprovado` e o turno foi concluído pelo runtime real do Zerith.\n\n",
          "- Ferramenta: `shell`\n- Aprovação: registrada no app iOS\n- Resultado: saída recebida sem erros\n\n",
          "Tudo pronto para o próximo passo.",
        ],
      };
    }
    if (/pergunta|ask|escolh/.test(user) || /ambiente|escopo|diagnóstico|diagnostico|produção|producao|laboratório|laboratorio/i.test(joined)) {
      return {
        chunks: [
          "**Respostas recebidas.** Obrigado — com isso o plano fica assim:\n\n",
          "1. Trabalhar no ambiente escolhido, com janela segura.\n2. Respeitar o escopo selecionado e registrar cada ação.\n3. Validar o resultado antes de encerrar o turno.\n\n",
          "Pode seguir; qualquer aprovação adicional aparecerá no app.",
        ],
      };
    }
  }
  return {
    chunks: [
      "Olá! Este é o **Zerith** respondendo pelo runtime real no seu computador, com o stream passando pelo gateway na nuvem.\n\n",
      "O turno foi processado localmente e chegou ao iPhone em tempo real. Alguns exemplos do que você pode pedir por aqui:\n\n",
      "- `Teste de aprovacao` — dispara uma ferramenta que pede sua autorização.\n",
      "- `Teste de pergunta` — abre o cartão de perguntas do agente.\n",
      "- Qualquer texto — recebe esta resposta em Markdown, em streaming.\n\n",
      "```text\nruntime: zerith mobile\nprovider: mock determinístico\ntransporte: gateway HTTPS + long-poll\n```\n\n",
      "Quando quiser, envie uma nova mensagem.",
    ],
  };
}

function sse(res, payload) {
  res.write("data: " + JSON.stringify(payload) + "\n\n");
}

function chunk(delta, finish = null) {
  return {
    id: "chatcmpl-zerith-mock",
    object: "chat.completion.chunk",
    created: Math.floor(Date.now() / 1000),
    model: "mock-model",
    choices: [{ index: 0, delta, finish_reason: finish }],
  };
}

async function handleCompletion(req, res, body) {
  const messages = Array.isArray(body.messages) ? body.messages : [];
  const plan = scenario(messages);
  res.writeHead(200, {
    "Content-Type": "text/event-stream; charset=utf-8",
    "Cache-Control": "no-cache, no-transform",
    Connection: "keep-alive",
    "X-Accel-Buffering": "no",
  });
  sse(res, chunk({ role: "assistant", content: "" }));
  for (const text of plan.chunks) {
    // Split each paragraph into token-ish pieces so the UI shows a live stream.
    for (const part of text.match(/.{1,18}/gs) || [text]) {
      if (res.destroyed) return;
      sse(res, chunk({ content: part }));
      await sleep(18);
    }
  }
  if (plan.tool) {
    sse(res, chunk({ role: "assistant", content: "" }));
    sse(
      res,
      chunk({
        tool_calls: [
          {
            index: 0,
            id: "call_mock_" + Date.now().toString(36),
            type: "function",
            function: { name: plan.tool.name, arguments: plan.tool.arguments },
          },
        ],
      }),
    );
    sse(res, chunk({}, "tool_calls"));
  } else {
    sse(res, chunk({}, "stop"));
  }
  sse(res, {
    id: "chatcmpl-zerith-mock",
    object: "chat.completion.chunk",
    created: Math.floor(Date.now() / 1000),
    model: "mock-model",
    choices: [],
    usage: { prompt_tokens: 184, completion_tokens: 57, total_tokens: 241 },
  });
  res.write("data: [DONE]\n\n");
  res.end();
}

const server = http.createServer((req, res) => {
  const url = new URL(req.url || "/", "http://127.0.0.1");
  if (req.method === "GET" && (url.pathname === "/health" || url.pathname === "/v1/models")) {
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(
      JSON.stringify(
        url.pathname === "/health"
          ? { ok: true, service: "zerith-mobile-mock-provider" }
          : { object: "list", data: [{ id: "mock-model", object: "model" }] },
      ),
    );
    return;
  }
  if (req.method !== "POST" || !/\/chat\/completions$/.test(url.pathname)) {
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ error: { message: "not found" } }));
    return;
  }
  let raw = "";
  let size = 0;
  req.on("data", (c) => {
    size += c.length;
    if (size > 8 * 1024 * 1024) {
      req.destroy();
      return;
    }
    raw += c;
  });
  req.on("end", async () => {
    let body;
    try {
      body = JSON.parse(raw || "{}");
    } catch {
      res.writeHead(400, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: { message: "invalid JSON" } }));
      return;
    }
    const allMessages = Array.isArray(body.messages) ? body.messages : [];
    const user = userPromptText(allMessages);
    console.log(
      `[mock-provider] ${new Date().toISOString()} messages=${allMessages.length} tools=${Array.isArray(body.tools) ? body.tools.length : 0} scenario=${scenario(allMessages).kind === "tool" ? "tool-call" : "text"} user=${JSON.stringify(user.slice(0, 64))}`,
    );
    try {
      await handleCompletion(req, res, body);
    } catch (e) {
      console.error("[mock-provider] error:", e?.message || e);
      if (!res.headersSent) res.writeHead(500, { "Content-Type": "application/json" });
      if (!res.writableEnded) res.end();
    }
  });
});

server.listen(PORT, HOST, () => {
  console.log(`[mock-provider] ouvindo em http://${HOST}:${PORT}/v1 (OpenAI compatível, determinístico)`);
});

for (const sig of ["SIGINT", "SIGTERM"]) {
  process.on(sig, () => server.close(() => process.exit(0)));
}
