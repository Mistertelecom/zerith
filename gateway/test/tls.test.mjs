import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import https from 'node:https';
import tls from 'node:tls';
import { X509Certificate } from 'node:crypto';
import { execFileSync } from 'node:child_process';

import { setupGateway, AGENT_TOKEN, tmpDir, removeDir, waitUntil, parseLogLines } from './helpers.mjs';

// Os certificados de teste são gerados em tempo de execução com o CLI `openssl`
// (autoassinados, RSA 2048, 10 anos, só para localhost). Nenhuma chave privada é
// versionada no repositório. Sem `openssl` disponível, os testes de TLS são skipped.
function findOpenssl() {
  const candidates = [
    process.env.OPENSSL_BIN,
    'openssl',
    'C:\\Program Files\\Git\\usr\\bin\\openssl.exe',
    'C:\\Program Files\\Git\\mingw64\\bin\\openssl.exe',
    '/usr/bin/openssl',
    '/usr/local/bin/openssl',
    '/opt/homebrew/bin/openssl',
  ].filter(Boolean);
  for (const candidate of candidates) {
    try {
      execFileSync(candidate, ['version'], { stdio: 'ignore', timeout: 5000 });
      return candidate;
    } catch { /* tenta o próximo */ }
  }
  return null;
}

const TLS_FIXTURE_DIR = fs.mkdtempSync(path.join(os.tmpdir(), 'zerith-gw-tlsfix-'));
process.once('exit', () => { try { fs.rmSync(TLS_FIXTURE_DIR, { recursive: true, force: true }); } catch { /* ignore */ } });

function generateCert(openssl, name) {
  const crt = path.join(TLS_FIXTURE_DIR, `tls-${name}.crt`);
  const key = path.join(TLS_FIXTURE_DIR, `tls-${name}.key`);
  execFileSync(openssl, [
    'req', '-x509', '-newkey', 'rsa:2048', '-nodes',
    '-keyout', key, '-out', crt, '-days', '3650',
    '-subj', `/CN=zerith-gateway-test-${name}`,
    '-addext', 'subjectAltName=DNS:localhost,IP:127.0.0.1',
  ], { stdio: 'ignore', timeout: 60000 });
  return { crt, key };
}

const OPENSSL = findOpenssl();
let CERT_A; let KEY_A; let CERT_B; let KEY_B; let FP_A; let FP_B; let TLS_SKIP = false;
try {
  if (!OPENSSL) throw new Error('openssl CLI não encontrado');
  ({ crt: CERT_A, key: KEY_A } = generateCert(OPENSSL, 'a'));
  ({ crt: CERT_B, key: KEY_B } = generateCert(OPENSSL, 'b'));
  FP_A = new X509Certificate(fs.readFileSync(CERT_A)).fingerprint256;
  FP_B = new X509Certificate(fs.readFileSync(CERT_B)).fingerprint256;
} catch (error) {
  TLS_SKIP = `não foi possível gerar certificados de teste com openssl (${error.message})`;
}

/** Teste que depende de openssl para gerar os certificados de teste. */
const tlsTest = (name, fn) => test(name, TLS_SKIP ? { skip: TLS_SKIP } : {}, fn);

function httpsJson(url, { method = 'GET', headers = {}, body, agent } = {}) {
  return new Promise((resolve, reject) => {
    const target = new URL(url);
    const options = {
      hostname: target.hostname, port: target.port, path: target.pathname + target.search,
      method, headers: { ...headers }, agent: agent ?? undefined,
    };
    if (!agent) options.rejectUnauthorized = false;
    const req = https.request(options, (res) => {
      const chunks = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8');
        let json = null;
        try { json = text.length > 0 ? JSON.parse(text) : null; } catch { /* ignore */ }
        resolve({ status: res.statusCode, headers: res.headers, text, json });
      });
    });
    req.on('error', reject);
    if (body !== undefined) req.write(typeof body === 'string' ? body : JSON.stringify(body));
    req.end();
  });
}

function peerFingerprint(port, timeoutMs = 2500) {
  return new Promise((resolve, reject) => {
    const socket = tls.connect({ host: '127.0.0.1', port, rejectUnauthorized: false, servername: 'localhost' }, () => {
      try {
        const cert = socket.getPeerCertificate();
        socket.end();
        resolve(cert.fingerprint256);
      } catch (error) { reject(error); }
    });
    socket.setTimeout(timeoutMs, () => { socket.destroy(); reject(new Error('timeout no handshake TLS')); });
    socket.on('error', reject);
  });
}

/** Prepara diretório com cópia mutável do par de certificados A. */
function tlsWorkspace(t) {
  const dir = tmpDir('zerith-gw-tls-');
  t.after(() => removeDir(dir));
  const live = path.join(dir, 'live');
  fs.mkdirSync(live, { recursive: true });
  const cert = path.join(live, 'cert.pem');
  const key = path.join(live, 'privkey.pem');
  fs.copyFileSync(CERT_A, cert);
  fs.copyFileSync(KEY_A, key);
  return { dir, cert, key };
}

async function tlsGateway(t, workspace, overrides = {}) {
  return setupGateway(t, { tlsCert: workspace.cert, tlsKey: workspace.key, ...overrides }, { tmpDir: workspace.dir, protocol: 'https', logLevel: overrides.logLevel ?? 'error' });
}

tlsTest('HTTPS: gateway fala TLS com o certificado configurado; health, pairing-codes, pair e me por HTTPS', async (t) => {
  const ws = tlsWorkspace(t);
  const ctx = await tlsGateway(t, ws);
  assert.match(ctx.base, /^https:\/\/127\.0\.0\.1:\d+$/);
  assert.equal(ctx.gw.address().port, ctx.port);

  // Handshake apresenta exatamente o certificado A.
  assert.equal(await peerFingerprint(ctx.port), FP_A);

  const health = await httpsJson(`${ctx.base}/healthz`);
  assert.equal(health.status, 200);
  assert.equal(health.json.ok, true);
  assert.equal(health.json.service, 'zerith-gateway');
  assert.equal(health.json.version, '1.2.0');
  assert.equal(health.headers['access-control-allow-origin'], '*');
  // TLS nativo ⇒ publicUrl https ⇒ HSTS + cabeçalhos de segurança também no HTTPS.
  assert.equal(health.headers['strict-transport-security'], 'max-age=31536000');
  assert.equal(health.headers['x-content-type-options'], 'nosniff');
  assert.equal(health.headers['x-frame-options'], 'DENY');
  assert.equal(health.headers['referrer-policy'], 'no-referrer');
  assert.equal(health.headers['permissions-policy'], 'camera=(),microphone=(),geolocation=()');
  const ping = await httpsJson(`${ctx.base}/v1/ping`);
  assert.equal(ping.status, 200);
  assert.equal(ping.json.protocol, 1);
  assert.equal(ping.json.agentOnline, false);

  // Fluxo de pareamento completo sobre TLS.
  const created = await httpsJson(`${ctx.base}/v1/pairing-codes`, {
    method: 'POST', headers: { Authorization: `Bearer ${AGENT_TOKEN}`, 'Content-Type': 'application/json' }, body: '{}',
  });
  assert.equal(created.status, 200);
  assert.match(created.json.code, /^[A-Z2-9]{4}-[A-Z2-9]{4}$/);
  assert.equal(created.json.gatewayUrl, ctx.base, 'gatewayUrl usa publicUrl https');
  const paired = await httpsJson(`${ctx.base}/v1/pair`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ code: created.json.code, deviceName: 'iPhone TLS', platform: 'ios' }),
  });
  assert.equal(paired.status, 200);
  assert.equal(paired.json.gateway.url, ctx.base);
  const me = await httpsJson(`${ctx.base}/v1/me`, { headers: { Authorization: `Bearer ${paired.json.deviceToken}` } });
  assert.equal(me.status, 200);
  assert.equal(me.json.device.name, 'iPhone TLS');
  assert.equal(me.json.gateway.url, ctx.base);
});

tlsTest('recarga automática: ao trocar cert/chave nos arquivos, novas conexões recebem o cert novo sem reiniciar; conexões antigas continuam', async (t) => {
  const ws = tlsWorkspace(t);
  const ctx = await tlsGateway(t, ws, { tlsReloadIntervalMs: 40, logLevel: 'debug' });
  const agent = new https.Agent({ keepAlive: true, maxSockets: 1, rejectUnauthorized: false });
  t.after(() => agent.destroy());

  assert.equal(await peerFingerprint(ctx.port), FP_A);
  const first = await httpsJson(`${ctx.base}/healthz`, { agent });
  assert.equal(first.status, 200);

  // "Renovação": arquivos passam a conter o par B.
  fs.copyFileSync(CERT_B, ws.cert);
  fs.copyFileSync(KEY_B, ws.key);
  await waitUntil(async () => (await peerFingerprint(ctx.port)) === FP_B, { timeout: 5000, interval: 40, label: 'nova conexão com certificado B' });

  // A conexão TLS antiga (keep-alive) continua funcionando com o certificado anterior.
  const second = await httpsJson(`${ctx.base}/healthz`, { agent });
  assert.equal(second.status, 200);
  assert.equal(second.json.ok, true);

  // Log estruturado registra a recarga e a nova fingerprint (dado público), sem a chave privada.
  await waitUntil(() => ctx.logs.some((line) => line.includes('"event":"tls_reloaded"') && line.includes(FP_B)), { timeout: 2000, label: 'log tls_reloaded' });
  const reloaded = parseLogLines(ctx.logs).find((e) => e.event === 'tls_reloaded');
  assert.equal(reloaded.fingerprint256, FP_B);
  assert.equal(reloaded.trigger, 'watch');
  assert.ok(!ctx.logs.join('\n').includes('BEGIN PRIVATE KEY'), 'chave privada nunca vai para o log');
  assert.ok(!ctx.logs.join('\n').includes('BEGIN CERTIFICATE'));

  // Renova de novo (B → A): o watcher continua ativo após a primeira recarga.
  fs.copyFileSync(CERT_A, ws.cert);
  fs.copyFileSync(KEY_A, ws.key);
  await waitUntil(async () => (await peerFingerprint(ctx.port)) === FP_A, { timeout: 5000, interval: 40, label: 'nova conexão com certificado A' });
  const third = await httpsJson(`${ctx.base}/healthz`, { agent });
  assert.equal(third.status, 200);
});

tlsTest('recarga inválida (arquivos pela metade) mantém o certificado anterior, não derruba conexões e recupera sozinha depois', async (t) => {
  const ws = tlsWorkspace(t);
  const ctx = await tlsGateway(t, ws, { tlsReloadIntervalMs: 40, logLevel: 'debug' });
  assert.equal(await peerFingerprint(ctx.port), FP_A);

  // Par inválido: certificado B com chave A (não correspondem) e depois lixo.
  fs.copyFileSync(CERT_B, ws.cert);
  fs.writeFileSync(ws.key, 'isto não é uma chave PEM\n');
  await waitUntil(() => ctx.logs.some((line) => line.includes('"event":"tls_reload_failed"')), { timeout: 4000, label: 'log tls_reload_failed' });

  // Continua servindo com o certificado anterior (A), sem cair.
  assert.equal(await peerFingerprint(ctx.port), FP_A, 'mantém o certificado anterior durante falha de recarga');
  const during = await httpsJson(`${ctx.base}/healthz`);
  assert.equal(during.status, 200);
  assert.equal(during.json.ok, true);
  const explicit = await ctx.gw.reloadTls('manual');
  assert.equal(explicit.ok, false);
  assert.equal(typeof explicit.error, 'string');
  assert.equal(await peerFingerprint(ctx.port), FP_A);

  // Arquivos voltam a ser um par válido (B): o retry automático aplica o certificado novo.
  fs.copyFileSync(CERT_B, ws.cert);
  fs.copyFileSync(KEY_B, ws.key);
  await waitUntil(async () => (await peerFingerprint(ctx.port)) === FP_B, { timeout: 5000, interval: 40, label: 'recuperação automática com certificado B' });
  const after = await httpsJson(`${ctx.base}/healthz`);
  assert.equal(after.status, 200);
  await waitUntil(() => ctx.logs.some((line) => line.includes('"event":"tls_reloaded"') && line.includes(FP_B)), { timeout: 2000, label: 'log tls_reloaded após recuperação' });
  const failed = parseLogLines(ctx.logs).find((e) => e.event === 'tls_reload_failed');
  assert.equal(failed.keepingPreviousCertificate, true);
  assert.ok(!ctx.logs.join('\n').includes('isto não é uma chave'), 'conteúdo da chave inválida não é logado');
});

tlsTest('reloadTls manual (equivalente ao SIGHUP): aplica novo par e informa changed/fingerprint', async (t) => {
  const ws = tlsWorkspace(t);
  // Intervalo de polling alto: o watcher não interfere no teste manual.
  const ctx = await tlsGateway(t, ws, { tlsReloadIntervalMs: 600000, logLevel: 'debug' });
  assert.equal(await peerFingerprint(ctx.port), FP_A);

  // Sem mudança: ok, changed=false.
  const same = await ctx.gw.reloadTls('manual');
  assert.equal(same.ok, true);
  assert.equal(same.changed, false);
  assert.equal(same.fingerprint256, FP_A);
  assert.equal(await peerFingerprint(ctx.port), FP_A);

  // Troca para B e recarrega manualmente.
  fs.copyFileSync(CERT_B, ws.cert);
  fs.copyFileSync(KEY_B, ws.key);
  const changed = await ctx.gw.reloadTls('manual');
  assert.equal(changed.ok, true);
  assert.equal(changed.changed, true);
  assert.equal(changed.fingerprint256, FP_B);
  assert.equal(await peerFingerprint(ctx.port), FP_B);
  const health = await httpsJson(`${ctx.base}/healthz`);
  assert.equal(health.status, 200);
  await waitUntil(() => parseLogLines(ctx.logs).some((e) => e.event === 'tls_reloaded' && e.trigger === 'manual' && e.fingerprint256 === FP_B), { timeout: 1500, label: 'log tls_reloaded manual' });

  // Recarrega de volta para A.
  fs.copyFileSync(CERT_A, ws.cert);
  fs.copyFileSync(KEY_A, ws.key);
  const back = await ctx.gw.reloadTls('manual');
  assert.equal(back.ok, true);
  assert.equal(back.changed, true);
  assert.equal(await peerFingerprint(ctx.port), FP_A);
  // reloadTls é seguro mesmo se chamado em rajada (coalescido).
  const burst = await Promise.all([ctx.gw.reloadTls('manual'), ctx.gw.reloadTls('manual'), ctx.gw.reloadTls('manual')]);
  assert.ok(burst.every((r) => r.ok === true));
});

tlsTest('TLS inválido no startup: par não correspondente, arquivo ausente ou lixo → start falha com erro claro', async (t) => {
  // Certificado A com chave B.
  {
    const dir = tmpDir('zerith-gw-tlsbad-');
    const cert = path.join(dir, 'cert.pem');
    const key = path.join(dir, 'key.pem');
    fs.copyFileSync(CERT_A, cert);
    fs.copyFileSync(KEY_B, key);
    await assert.rejects(
      () => setupGateway(t, { tlsCert: cert, tlsKey: key }, { tmpDir: dir, keepTmp: true }),
      /TLS: certificado\/chave inválidos/,
    );
    await removeDir(dir);
  }
  // Certificado ausente.
  {
    const dir = tmpDir('zerith-gw-tlsbad-');
    const cert = path.join(dir, 'nao-existe.pem');
    const key = path.join(dir, 'key.pem');
    fs.copyFileSync(KEY_A, key);
    await assert.rejects(
      () => setupGateway(t, { tlsCert: cert, tlsKey: key }, { tmpDir: dir, keepTmp: true }),
      /TLS: não foi possível ler o certificado/,
    );
    await removeDir(dir);
  }
  // Lixo nos dois arquivos.
  {
    const dir = tmpDir('zerith-gw-tlsbad-');
    const cert = path.join(dir, 'cert.pem');
    const key = path.join(dir, 'key.pem');
    fs.writeFileSync(cert, 'garbage\n');
    fs.writeFileSync(key, 'garbage\n');
    await assert.rejects(
      () => setupGateway(t, { tlsCert: cert, tlsKey: key }, { tmpDir: dir, keepTmp: true }),
      /TLS: certificado\/chave inválidos/,
    );
    await removeDir(dir);
  }
});
