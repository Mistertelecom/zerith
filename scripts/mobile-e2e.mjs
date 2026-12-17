#!/usr/bin/env node
// End-to-end smoke for the Zerith mobile stack, from the iPhone's point of view.
//
// Pairs with a gateway using a code printed by `zerith mobile pair`, creates a
// session, sends one turn, follows the SSE stream, answers approvals/questions
// when they show up, checks that the final answer was persisted, and cleans up.
//
// Usage:
//   node scripts/mobile-e2e.mjs --url https://host/zerith-app --code ABCD-EFGH \
//     --text "Teste de aprovacao" --mode default --timeout 120000
//
// Environment: ZERITH_E2E_URL / ZERITH_E2E_CODE / ZERITH_E2E_TEXT as fallbacks.
// Exit code 0 means every assertion passed. Prints a compact JSON summary.
import process from "node:process";

const argv = process.argv.slice(2);
function opt(name, fallback = undefined) {
  const i = argv.indexOf("--" + name);
  if (i >= 0 && argv[i + 1] !== undefined && !argv[i + 1].startsWith("--")) return argv[i + 1];
  if (argv.includes("--" + name)) return true;
  return fallback;
}

const GATEWAY = String(opt("url", process.env.ZERITH_E2E_URL || "")).replace(/\/+$/, "");
const CODE = String(opt("code", process.env.ZERITH_E2E_CODE || ""));
const TEXT = String(opt("text", process.env.ZERITH_E2E_TEXT || "Olá, teste de ponta a ponta do app móvel."));
const MODE = opt("mode", undefined);
const MODEL = opt("model", undefined);
const WORKSPACE = opt("workspace", undefined);
const TIMEOUT_MS = Number(opt("timeout", 150000));
const KEEP = Boolean(opt("keep", false));
const VERBOSE = Boolean(opt("verbose", false));
const INSECURE = Boolean(opt("insecure", false));
const DEVICE_NAME = String(opt("device", "Zerith Mobile E2E"));

if (!GATEWAY || !CODE || CODE === true) {
  console.error("uso: node scripts/mobile-e2e.mjs --url <gateway> --code <código> [--text ...] [--mode default]");
  process.exit(2);
}

const started = Date.now();
const elapsed = () => ((Date.now() - started) / 1000).toFixed(1) + "s";
const log = (...a) => console.error(`[e2e ${elapsed()}]`, ...a);

async function request(method, path, { token, body, headers = {}, raw = false } = {}) {
  const url = GATEWAY + path;
  const h = { Accept: "application/json", ...headers };
  if (token) h.Authorization = "Bearer " + token;
  if (body !== undefined) h["Content-Type"] = "application/json";
  const res = await fetch(url, { method, headers: h, body: body === undefined ? undefined : JSON.stringify(body) });
  if (raw) return res;
  const text = await res.text();
  let json;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = { raw: text };
  }
  return { status: res.status, json, headers: res.headers };
}

function expect(cond, message) {
  if (!cond) throw new Error("ASSERTIVA FALHOU: " + message);
}

const summary = {
  gateway: GATEWAY,
  steps: {},
  events: [],
  terminal: null,
  approvals: [],
  questions: [],
  persisted: null,
  durationMs: 0,
};

async function main() {
  // 1. Pair -----------------------------------------------------------------
  log("pareando dispositivo…");
  const pair = await request("POST", "/v1/pair", {
    body: { code: CODE, deviceName: DEVICE_NAME, platform: "e2e" },
  });
  expect(pair.status === 200, `POST /v1/pair deveria retornar 200, veio ${pair.status}: ${JSON.stringify(pair.json)}`);
  const token = pair.json.deviceToken;
  expect(typeof token === "string" && token.length >= 32, "deviceToken ausente/curto");
  summary.steps.paired = true;
  summary.device = pair.json.device;
  summary.agent = pair.json.agent;
  log(`pareado: device=${pair.json.device?.id} agent=${pair.json.agent?.name} online=${pair.json.agent?.online}`);
  expect(pair.json.agent?.online === true, "agente deveria estar online no pareamento");

  // 2. Me + bootstrap -------------------------------------------------------
  const me = await request("GET", "/v1/me", { token });
  expect(me.status === 200, `GET /v1/me -> ${me.status}`);
  expect(me.json.agent?.online === true, "/v1/me deveria informar agent.online=true");
  summary.steps.me = true;

  const boot = await request("GET", "/v1/bootstrap", { token });
  expect(boot.status === 200, `GET /v1/bootstrap -> ${boot.status}: ${JSON.stringify(boot.json)}`);
  expect(boot.json.server?.name === "Zerith", "bootstrap.server.name deveria ser Zerith");
  expect(Array.isArray(boot.json.models) && boot.json.models.length > 0, "bootstrap.models vazio");
  expect(typeof boot.json.defaultModel === "string" && boot.json.defaultModel.length > 0, "bootstrap.defaultModel vazio");
  summary.steps.bootstrap = true;
  summary.bootstrap = {
    version: boot.json.server.version,
    hostname: boot.json.server.hostname,
    defaultModel: boot.json.defaultModel,
    models: boot.json.models.map((m) => m.id),
    workspaces: boot.json.workspaces?.map((w) => w.path),
  };
  log(`bootstrap: ${boot.json.server.name} ${boot.json.server.version} @ ${boot.json.server.hostname}; modelo=${boot.json.defaultModel}`);

  // 3. Existing sessions ----------------------------------------------------
  const before = await request("GET", "/v1/sessions?limit=5", { token });
  expect(before.status === 200, `GET /v1/sessions -> ${before.status}: ${JSON.stringify(before.json)}`);
  expect(Array.isArray(before.json.sessions), "sessions deveria ser array");
  summary.steps.sessionsListed = true;
  summary.existingSessions = before.json.sessions.length;
  log(`sessões existentes listadas: ${before.json.sessions.length}`);

  // 4. Create a disposable session ------------------------------------------
  const ns = await request("POST", "/v1/sessions", {
    token,
    body: {
      title: "E2E mobile " + new Date().toISOString().slice(11, 19),
      ...(WORKSPACE && WORKSPACE !== true ? { workspace: WORKSPACE } : {}),
      ...(MODEL && MODEL !== true ? { model: MODEL } : {}),
    },
  });
  expect(ns.status === 201, `POST /v1/sessions -> ${ns.status}: ${JSON.stringify(ns.json)}`);
  const sessionId = ns.json.session?.id;
  expect(typeof sessionId === "string" && sessionId.length > 0, "sessão criada sem id");
  summary.sessionId = sessionId;
  summary.steps.sessionCreated = true;
  log(`sessão criada: ${sessionId}`);

  let exitCode = 0;
  try {
    // 5. Start the turn -----------------------------------------------------
    const turn = await request("POST", `/v1/sessions/${sessionId}/turns`, {
      token,
      body: {
        text: TEXT,
        ...(MODE && MODE !== true ? { mode: MODE } : {}),
        ...(MODEL && MODEL !== true ? { model: MODEL } : {}),
      },
    });
    expect(turn.status === 202, `POST turn -> ${turn.status}: ${JSON.stringify(turn.json)}`);
    const turnId = turn.json.turnId;
    expect(typeof turnId === "string" && turnId.length >= 8, "turnId ausente");
    summary.turnId = turnId;
    summary.steps.turnStarted = true;
    log(`turno iniciado: ${turnId}`);

    // 6. Follow the stream --------------------------------------------------
    const terminalTypes = new Set(["done", "failed", "cancelled"]);
    const events = [];
    let terminal = null;
    let lastSeq = 0;
    let reconnects = 0;
    const deadline = Date.now() + TIMEOUT_MS;

    async function handleEvent(type, data, id) {
      const seq = Number(id) || lastSeq + 1;
      lastSeq = Math.max(lastSeq, seq);
      events.push({ seq, type, at: Date.now() - started });
      if (VERBOSE) log(`evento #${seq} ${type} ${JSON.stringify(data).slice(0, 140)}`);
      if (type === "approval") {
        // Allow once. The UI offers allow_session/allow_project too; the E2E
        // exercises the strictest answer so no rule is persisted in the project.
        const ans = await request("POST", `/v1/turns/${turnId}/approvals`, {
          token,
          body: { approvalId: data.id, decision: "allow" },
        });
        expect(ans.status === 200, `POST approval -> ${ans.status}: ${JSON.stringify(ans.json)}`);
        expect(ans.json.ok === true, `aprovação deveria ser aceita: ${JSON.stringify(ans.json)}`);
        summary.approvals.push({ id: data.id, tool: data.tool, summary: data.summary, answered: "allow" });
        log(`aprovação respondida (allow) para ${data.tool}`);
      } else if (type === "question") {
        const answers = (data.questions || []).map((q) => q.options?.[0]?.label || "Ok");
        const ans = await request("POST", `/v1/turns/${turnId}/questions`, {
          token,
          body: { questionId: data.id, answers },
        });
        expect(ans.status === 200, `POST questions -> ${ans.status}: ${JSON.stringify(ans.json)}`);
        summary.questions.push({ id: data.id, answers, ok: ans.json.ok });
        log(`pergunta respondida: ${JSON.stringify(answers)} ok=${ans.json.ok}`);
      } else if (type === "failed") {
        throw new Error("Turno falhou: " + (data.message || JSON.stringify(data)));
      } else if (terminalTypes.has(type)) {
        terminal = { type, data };
      }
    }

    while (!terminal) {
      if (Date.now() > deadline) throw new Error(`timeout de ${TIMEOUT_MS}ms aguardando o turno terminar`);
      let res;
      if (VERBOSE) log(`abrindo SSE after=${lastSeq}`);
      try {
        res = await fetch(GATEWAY + `/v1/turns/${turnId}/events?after=${lastSeq}`, {
          headers: { Authorization: "Bearer " + token, Accept: "text/event-stream", "Last-Event-ID": String(lastSeq) },
          signal: AbortSignal.timeout(Math.max(1000, Math.min(30000, deadline - Date.now()))),
        });
      } catch (e) {
        if (VERBOSE) log(`fetch SSE lançou: ${e.name}: ${e.message}`);
        if (Date.now() > deadline) throw new Error("timeout aguardando SSE: " + e.message);
        reconnects++;
        log(`SSE caiu (${e.name}: ${e.message}), reconectando…`);
        await new Promise((r) => setTimeout(r, 500));
        continue;
      }
      if (VERBOSE) log(`fetch SSE retornou status=${res.status}`);
      if (res.status === 404) {
        // Gateway restarted or stream expired: recover from the turn status.
        // Drain/cancel the small error body first so the connection can be
        // reused by the next SSE fetch (an unread body can stall the pool).
        try { await res.body?.cancel(); } catch {}
        log("stream 404; recuperando por GET /v1/turns/:id");
        const st = await request("GET", `/v1/turns/${turnId}`, { token });
        expect(st.status === 200, `GET turn -> ${st.status}`);
        if (st.json.state !== "running") {
          terminal = { type: st.json.state === "done" ? "done" : st.json.state, data: st.json.report || { error: st.json.error } };
          break;
        }
        await new Promise((r) => setTimeout(r, 250));
        continue;
      }
      if (res.status !== 200) {
        // Only read the body on failure: `expect(cond, await res.text())`
        // would eagerly consume a successful event stream before it is read.
        const body = await res.text().catch(() => "");
        throw new Error(`SSE -> ${res.status}: ${body}`);
      }
      if (VERBOSE) log(`SSE aberto status=200 encoding=${res.headers.get("content-encoding") || "none"}`);
      const reader = res.body.getReader();
      const dec = new TextDecoder();
      let buf = "";
      try {
        while (!terminal) {
          const { value, done } = await reader.read();
          if (VERBOSE && value) log(`chunk=${value.length} totalBuf=${buf.length + value.length}`);
          if (done) break;
          buf += dec.decode(value, { stream: true }).replace(/\r\n/g, "\n");
          let idx;
          while ((idx = buf.indexOf("\n\n")) >= 0 && !terminal) {
            const block = buf.slice(0, idx);
            buf = buf.slice(idx + 2);
            if (!block.trim() || block.startsWith(":")) continue;
            let type = "message";
            let id = "";
            const dataLines = [];
            for (const line of block.split("\n")) {
              if (line.startsWith("event:")) type = line.slice(6).trim();
              else if (line.startsWith("id:")) id = line.slice(3).trim();
              else if (line.startsWith("data:")) dataLines.push(line.slice(5).trimStart());
              else if (line.startsWith("retry:")) continue;
            }
            if (!dataLines.length) continue;
            let data;
            try {
              data = JSON.parse(dataLines.join("\n"));
            } catch {
              throw new Error("evento SSE não é JSON: " + block.slice(0, 200));
            }
            await handleEvent(type, data, id);
          }
        }
      } finally {
        try {
          await reader.cancel();
        } catch {}
      }
      if (!terminal && Date.now() < deadline) {
        reconnects++;
        log("stream encerrou sem terminal; reconectando com after=" + lastSeq);
        await new Promise((r) => setTimeout(r, 350));
      }
    }
    summary.events = events.map((e) => e.type);
    summary.eventCount = events.length;
    summary.reconnects = reconnects;
    summary.terminal = terminal.type;
    summary.steps.streamCompleted = true;
    expect(terminal.type === "done", `terminal deveria ser done, veio ${terminal.type}: ${JSON.stringify(terminal.data)}`);
    expect(typeof terminal.data?.text === "string" && terminal.data.text.trim().length > 0, "done.text vazio");
    expect(events.some((e) => e.type === "delta"), "nenhum evento delta recebido");
    log(`terminal=done eventos=${events.length} deltas=${events.filter((e) => e.type === "delta").length} reconexões=${reconnects}`);

    // 7. Persistence --------------------------------------------------------
    const got = await request("GET", `/v1/sessions/${sessionId}`, { token });
    expect(got.status === 200, `GET session -> ${got.status}: ${JSON.stringify(got.json)}`);
    const msgs = got.json.messages || [];
    const userMsgs = msgs.filter((m) => m.role === "user");
    const asstMsgs = msgs.filter((m) => m.role === "assistant");
    expect(userMsgs.some((m) => m.content.includes(TEXT.slice(0, 24))), "mensagem do usuário não persistiu");
    expect(asstMsgs.some((m) => m.content.trim() === terminal.data.text.trim()), "resposta final não persistiu igual ao done.text");
    expect(got.json.session?.id === sessionId, "sessão devolvida com id errado");
    summary.persisted = {
      userMessages: userMsgs.length,
      assistantMessages: asstMsgs.length,
      totalMessages: msgs.length,
      userEchoOk: true,
      assistantTail: asstMsgs[asstMsgs.length - 1].content.slice(-120),
      title: got.json.session.title,
      updatedAt: got.json.session.updatedAt,
    };
    summary.steps.persisted = true;
    log(`persistência ok: ${msgs.length} mensagens; título="${got.json.session.title}"`);

    // 8. Turn status endpoint ------------------------------------------------
    const st = await request("GET", `/v1/turns/${turnId}`, { token });
    expect(st.status === 200, `GET turn -> ${st.status}: ${JSON.stringify(st.json)}`);
    expect(st.json.state === "done", `turn state deveria ser done, veio ${st.json.state}`);
    expect(st.json.report?.text === terminal.data.text, "report.text difere do done.text");
    summary.steps.turnStatus = true;
    summary.turnReport = {
      state: st.json.state,
      messageId: st.json.report?.messageId,
      modelUsed: st.json.report?.modelUsed,
      stopReason: st.json.report?.stopReason,
      promptTokens: st.json.report?.promptTokens,
      completionTokens: st.json.report?.completionTokens,
    };
    log(`status do turno ok: state=${st.json.state} model=${st.json.report?.modelUsed}`);
  } finally {
    if (!KEEP) {
      const del = await request("DELETE", `/v1/sessions/${sessionId}`, { token });
      summary.steps.cleanedUp = del.status === 200;
      log(`limpeza da sessão de teste: HTTP ${del.status}`);
      if (del.status !== 200) {
        // Fallback: rename it so it is clearly a test artifact.
        await request("PATCH", `/v1/sessions/${sessionId}`, { token, body: { title: "[TESTE E2E] " + TEXT.slice(0, 40) } });
      }
    }
  }
  return exitCode;
}

try {
  const code = await main();
  summary.durationMs = Date.now() - started;
  console.log(JSON.stringify({ ok: true, summary }, null, 2));
  process.exit(code);
} catch (e) {
  summary.durationMs = Date.now() - started;
  console.error(`[e2e ${elapsed()}] ERRO: ${e.message}`);
  console.log(JSON.stringify({ ok: false, error: e.message, summary }, null, 2));
  process.exit(1);
}
