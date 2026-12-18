#!/usr/bin/env node
// Smoke/security check for the v1.2 PC endpoints: inventory, memory and usage.
//
// Reads the real PC API (default http://127.0.0.1:8787) or the public gateway
// (--base https://... --token <device token>) and asserts that no credential
// material or raw secret references leave the PC.
//
// Usage: node scripts/mobile-extensions-check.mjs [--base URL] [--token T]
//        [--hours 24] [--json]
import fs from "node:fs";

const args = process.argv.slice(2);
const arg = (name, fallback = "") => {
  const i = args.indexOf("--" + name);
  return i >= 0 && args[i + 1] && !args[i + 1].startsWith("--") ? args[i + 1] : fallback;
};
const BASE = arg("base", "http://127.0.0.1:8787").replace(/\/+$/, "");
const TOKEN = arg("token", process.env.ZERITH_SMOKE_TOKEN || "");
const HOURS = Number(arg("hours", "24"));
const JSON_OUT = args.includes("--json");

const BANNED_KEYS = new Set(
  [
    "secretRef", "secret_ref", "secretSet", "secret_set", "defaultSecretRef", "default_secret_ref",
    "defaultSecretSet", "enableSecretRef", "enable_secret_ref", "snmpCommunityRef", "snmp_community_ref",
    "identityFile", "identity_file", "fallbackAccess", "fallback_access",
    "tokenHash", "token_hash", "password", "passwd", "apiKey", "api_key", "lastError", "last_error",
    "content", // memory pages are allowed to have "content"; removed below for the page check
  ].filter((k) => k !== "content"),
);

function walk(value, path, hits) {
  if (Array.isArray(value)) {
    value.forEach((v, i) => walk(v, `${path}[${i}]`, hits));
    return;
  }
  if (value && typeof value === "object") {
    for (const [k, v] of Object.entries(value)) {
      if (BANNED_KEYS.has(k)) hits.push(`${path}.${k}`);
      walk(v, `${path}.${k}`, hits);
    }
  }
}

async function get(path) {
  const headers = { Accept: "application/json" };
  if (TOKEN) headers.Authorization = "Bearer " + TOKEN;
  const res = await fetch(BASE + path, { headers, signal: AbortSignal.timeout(30000) });
  const text = await res.text();
  let json;
  try { json = JSON.parse(text); } catch { json = null; }
  return { status: res.status, json, text };
}

const problems = [];
const report = { base: BASE, inventory: {}, memory: {}, usage: {} };
function fail(msg) { problems.push(msg); }

// ---- inventory -------------------------------------------------------------
{
  const r = await get("/v1/inventory");
  if (r.status !== 200 || !r.json) {
    fail(`GET /v1/inventory -> HTTP ${r.status}: ${r.text.slice(0, 200)}`);
  } else {
    const inv = r.json;
    const hits = [];
    walk(inv, "inventory", hits);
    // `description` may legitimately contain words like "senha" in a note, but
    // no credential value/name of a vault entry may be exposed. The sanitizer
    // redacts `senha no cofre: <ref>` style patterns; assert it.
    const raw = JSON.stringify(inv);
    for (const m of raw.matchAll(/(?:senha|password|passwd|token|secret|api[_-]?key|community)\s*(?:no cofre)?\s*[:=]\s*([^\s",;)\]}]+)/gi)) {
      if (!/redact|\[|\*{3,}|<redacted>/i.test(m[1])) hits.push(`raw credential-like text near "${m[0].slice(0, 48)}"`);
    }
    if (hits.length) fail(`inventory leaked fields/values: ${hits.slice(0, 8).join(", ")}`);
    const devices = (inv.clients || []).flatMap((c) => c.devices || []);
    const sum = inv.summary || {};
    if (devices.length !== sum.total) fail(`inventory summary.total=${sum.total} != devices=${devices.length}`);
    const status = { online: 0, offline: 0, unknown: 0 };
    for (const d of devices) {
      if (d.lastReachable === true) status.online++;
      else if (d.lastReachable === false) status.offline++;
      else status.unknown++;
      for (const k of ["id", "name", "host", "vendor", "role", "transport", "tags", "credentialConfigured"]) {
        if (d[k] === undefined) fail(`inventory device ${d.name || "?"} missing ${k}`);
      }
      if (typeof d.credentialConfigured !== "boolean") fail(`inventory device ${d.name} credentialConfigured not boolean`);
    }
    if (status.online !== sum.online || status.offline !== sum.offline || status.unknown !== sum.unknown) {
      fail(`inventory summary status counts mismatch: computed ${JSON.stringify(status)} vs ${JSON.stringify(sum)}`);
    }
    if (sum.clients !== (inv.clients || []).length) fail("inventory summary.clients mismatch");
    report.inventory = {
      total: sum.total, clients: sum.clients, online: sum.online, offline: sum.offline, unknown: sum.unknown,
      sample: devices.slice(0, 3).map((d) => `${d.name} (${d.host}:${d.port}, ${d.vendor}/${d.role}, ${d.lastReachable})`),
    };
  }
}

// ---- memory ----------------------------------------------------------------
{
  const r = await get("/v1/memory?limit=500");
  if (r.status !== 200 || !r.json) {
    fail(`GET /v1/memory -> HTTP ${r.status}: ${r.text.slice(0, 200)}`);
  } else {
    const m = r.json;
    if (!Array.isArray(m.facts) || !Array.isArray(m.pages)) fail("memory facts/pages should be arrays");
    if (m.counts?.facts !== m.facts?.length || m.counts?.pages !== m.pages?.length) fail("memory counts mismatch");
    for (const f of m.facts || []) {
      if (typeof f.text !== "string" || typeof f.kind !== "string" || typeof f.confidence !== "string") fail(`memory fact ${f.id} malformed`);
      if ("scope" in f || "sessionId" in f || "session_id" in f) fail(`memory fact ${f.id} exposes internal scope/session fields`);
    }
    for (const p of m.pages || []) {
      if (typeof p.title !== "string" || typeof p.content !== "string") fail(`memory page ${p.slug} malformed`);
    }
    report.memory = { paused: m.paused, facts: m.facts?.length, pages: m.pages?.length, kinds: [...new Set((m.facts || []).map((f) => f.kind))] };
  }
}

// ---- usage -----------------------------------------------------------------
{
  const r = await get(`/v1/usage?hours=${HOURS}`);
  if (r.status !== 200 || !r.json) {
    fail(`GET /v1/usage -> HTTP ${r.status}: ${r.text.slice(0, 200)}`);
  } else {
    const u = r.json;
    const t = u.totals || {};
    const hit = [];
    for (const k of ["prompt", "completion", "total", "cacheRead", "cacheWrite", "saved", "request"]) {
      const v = t[k === "request" ? "requests" : k === "saved" ? "savedTokens" : k === "cacheRead" ? "cacheReadTokens" : k === "cacheWrite" ? "cacheWriteTokens" : k === "prompt" ? "promptTokens" : k === "completion" ? "completionTokens" : "totalTokens"];
      if (typeof v !== "number" || v < 0) { hit.push(`totals.${k}`); fail(`usage totals.${k} invalid`); }
    }
    if (t.totalTokens !== t.promptTokens + t.completionTokens) fail("usage totalTokens != prompt+completion");
    const sumModels = (u.models || []).reduce((a, x) => a + (x.totalTokens || 0), 0);
    const sumAccounts = (u.accounts || []).reduce((a, x) => a + (x.totalTokens || 0), 0);
    if (sumModels !== sumAccounts) fail(`usage models total ${sumModels} != accounts total ${sumAccounts}`);
    // The store may cap/normalize; report if totals differ from grouped sums.
    report.usage = {
      hours: u.hours, requests: t.requests, promptTokens: t.promptTokens, completionTokens: t.completionTokens,
      totalTokens: t.totalTokens, savedTokens: t.savedTokens, models: u.models?.length || 0, accounts: u.accounts?.length || 0,
      groupedTotal: sumModels, groupedMatchesTotals: sumModels === t.totalTokens,
    };
    if (!hit.length && sumModels !== t.totalTokens) fail(`usage totals ${t.totalTokens} != sum of models/accounts ${sumModels} (may be due to role_kind aggregation)`);
  }
}

const ok = problems.length === 0;
if (JSON_OUT) {
  console.log(JSON.stringify({ ok, report, problems }, null, 2));
} else {
  console.log(`base: ${BASE}`);
  console.log(`inventário: ${JSON.stringify(report.inventory)}`);
  console.log(`memória:    ${JSON.stringify(report.memory)}`);
  console.log(`uso:        ${JSON.stringify(report.usage)}`);
  if (ok) console.log("OK: rotas v1.2 respondem e nenhum segredo/campo proibido saiu do PC.");
  else { console.log("FALHAS:"); for (const p of problems) console.log(" - " + p); }
}
process.exit(ok ? 0 : 1);
