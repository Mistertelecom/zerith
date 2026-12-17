import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import net from 'node:net';
import { spawn, spawnSync } from 'node:child_process';

import {
  GATEWAY_DIR, tmpDir, removeDir, sleep, waitUntil, getFreePort, request, AGENT_TOKEN, generateSelfSignedCert,
} from './helpers.mjs';

const ENTRY = path.join(GATEWAY_DIR, 'zerith-gateway.mjs');

function cleanEnv(extra = {}) {
  const env = { ...process.env };
  for (const key of ['ZERITH_GATEWAY_AGENT_TOKEN', 'ZERITH_GATEWAY_CONFIG', 'ZERITH_GATEWAY_LOG_LEVEL']) delete env[key];
  return { ...env, ...extra };
}

function runCli(args, { env = {}, timeout = 20000 } = {}) {
  return spawnSync(process.execPath, [ENTRY, ...args], { encoding: 'utf8', env: cleanEnv(env), timeout, windowsHide: true });
}

function parseFirstJsonLine(text) {
  const first = text.split(/\r?\n/).find((line) => line.trim().length > 0);
  assert.ok(first, 'saída deveria ter ao menos uma linha');
  return JSON.parse(first);
}

function spawnGateway(args, { env = {} } = {}) {
  const child = spawn(process.execPath, [ENTRY, ...args], { env: cleanEnv(env), stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
  let stdout = '';
  let stderr = '';
  let pending = '';
  const lines = [];
  child.stdout.setEncoding('utf8');
  child.stderr.setEncoding('utf8');
  child.stdout.on('data', (chunk) => {
    stdout += chunk;
    pending += chunk;
    let idx;
    while ((idx = pending.indexOf('\n')) >= 0) {
      const line = pending.slice(0, idx).trim();
      pending = pending.slice(idx + 1);
      if (line.length > 0) lines.push(line);
    }
  });
  child.stderr.on('data', (chunk) => { stderr += chunk; });
  const closed = new Promise((resolve) => child.once('close', (code, signal) => resolve({ code, signal })));
  return {
    child, closed, lines,
    get stdout() { return stdout; },
    get stderr() { return stderr; },
    async stop() {
      if (child.exitCode === null && child.signalCode === null) {
        try { child.kill('SIGTERM'); } catch { /* ignore */ }
        await Promise.race([closed, sleep(6000)]);
        if (child.exitCode === null && child.signalCode === null) { try { child.kill('SIGKILL'); } catch { /* ignore */ } }
      }
      await Promise.race([closed, sleep(2000)]);
    },
  };
}

function writeCliConfig(dir, overrides = {}) {
  const raw = {
    bind: '127.0.0.1', port: 0, publicUrl: 'http://127.0.0.1:1', agentId: 'pc-cli', agentToken: AGENT_TOKEN,
    stateFile: path.join(dir, 'state.json'), logLevel: 'debug', ...overrides,
  };
  const file = path.join(dir, 'config.json');
  fs.writeFileSync(file, JSON.stringify(raw, null, 2));
  return { file, raw };
}

test('CLI: --version, --help, argumentos inválidos e config ausente', () => {
  const version = runCli(['--version']);
  assert.equal(version.status, 0);
  assert.equal(version.stdout.trim(), 'zerith-gateway 1.0.0');
  assert.equal(version.stderr, '');

  const help = runCli(['--help']);
  assert.equal(help.status, 0);
  assert.match(help.stdout, /--config/);
  assert.match(help.stdout, /--check/);
  assert.match(help.stdout, /ZERITH_GATEWAY_AGENT_TOKEN/);
  assert.match(help.stdout, /SIGHUP/);

  for (const args of [[], ['--config'], ['--config', '--check'], ['--desconhecido'], ['--config', 'x.json', '--bogus'], ['posicional']]) {
    const res = runCli(args, { env: { ZERITH_GATEWAY_CONFIG: '' } });
    assert.equal(res.status, 2, `args ${JSON.stringify(args)}`);
    const line = parseFirstJsonLine(res.stderr);
    assert.equal(line.level, 'error');
    assert.equal(line.event, 'cli_error');
    assert.equal(typeof line.message, 'string');
    assert.match(res.stderr, /Uso:/);
  }

  // Config ausente → config_error, exit 1, sem stack trace.
  const missing = runCli(['--config', path.join(tmpDir('zerith-gw-cli-'), 'nao-existe.json')]);
  assert.equal(missing.status, 1);
  const err = parseFirstJsonLine(missing.stderr);
  assert.equal(err.event, 'config_error');
  assert.match(err.message, /não encontrado/);
  assert.equal(missing.stdout, '');
});

test('CLI --check: valida config, TLS e state; redige o token; códigos de saída corretos', (t) => {
  const dir = tmpDir('zerith-gw-cli-');
  t.after(() => removeDir(dir));
  const token = 'check-token-0123456789abcdefghijklmnopqrstuvwxyz';
  // Certificado autoassinado descartável gerado com openssl (se disponível; senão o --check roda sem TLS).
  const cert = generateSelfSignedCert('cli-check');

  // Config HTTPS + TLS (quando há openssl) + state existente com 1 dispositivo.
  const stateFile = path.join(dir, 'state.json');
  fs.writeFileSync(stateFile, JSON.stringify({ version: 1, devices: [{ id: 'dev_1', name: 'iPhone', platform: 'ios', createdAt: 1, lastSeenAt: 2, tokenHash: 'a'.repeat(64) }] }));
  const { file } = writeCliConfig(dir, { port: 8443, publicUrl: 'https://gw.example:8443', agentToken: token, tlsCert: cert?.crt, tlsKey: cert?.key });
  // O config gerado usa stateFile absoluto em dir.
  const ok = runCli(['--config', file, '--check'], { env: {} });
  assert.equal(ok.status, 0, ok.stderr);
  const summary = JSON.parse(ok.stdout);
  assert.equal(summary.ok, true);
  assert.equal(summary.check, true);
  assert.equal(summary.agentToken, '[REDACTED]');
  assert.equal(summary.agentTokenSource, 'config');
  if (cert) {
    assert.equal(summary.tlsValid, true);
    assert.equal(summary.tlsFingerprint256, cert.fingerprint256);
  } else {
    assert.equal(summary.tlsValid, false);
    assert.equal(summary.tlsFingerprint256, null);
  }
  assert.equal(summary.state, '1 dispositivo(s)');
  assert.equal(summary.publicUrl, 'https://gw.example:8443');
  assert.ok(!ok.stdout.includes(token), '--check não pode imprimir o agentToken');
  assert.ok(!ok.stderr.includes(token));

  // Sem state → "ausente"; sem TLS + https → warning.
  fs.rmSync(stateFile);
  const plain = writeCliConfig(dir, { port: 8443, publicUrl: 'https://gw.example:8443', agentToken: token, tlsCert: undefined, tlsKey: undefined });
  const ok2 = runCli(['--config', plain.file, '--check'], { env: {} });
  assert.equal(ok2.status, 0, ok2.stderr);
  const s2 = JSON.parse(ok2.stdout);
  assert.match(s2.state, /ausente/);
  assert.equal(s2.tlsValid, false);
  assert.equal(s2.tlsFingerprint256, null);
  assert.ok(Array.isArray(s2.warnings) && s2.warnings.some((w) => /https/.test(w)));

  // state corrompido → check_failed, exit 1.
  fs.writeFileSync(stateFile, '{"version":1,"devices":[');
  const badState = runCli(['--config', plain.file, '--check'], { env: {} });
  assert.equal(badState.status, 1);
  const e1 = parseFirstJsonLine(badState.stderr);
  assert.equal(e1.event, 'check_failed');
  assert.match(e1.message, /state/);
  assert.equal(badState.stdout, '');

  // Token placeholder sem env → config_error; com env válido → ok e redigido.
  fs.rmSync(stateFile, { force: true }); // remove o state corrompido do caso anterior
  const placeholder = writeCliConfig(dir, { agentToken: '<gere-com-openssl-rand-hex-32>' });
  const noEnv = runCli(['--config', placeholder.file, '--check'], { env: {} });
  assert.equal(noEnv.status, 1);
  assert.equal(parseFirstJsonLine(noEnv.stderr).event, 'config_error');
  const envToken = 'env-check-token-0123456789abcdefghijklmnopqrstuvwxyz';
  const withEnv = runCli(['--config', placeholder.file, '--check'], { env: { ZERITH_GATEWAY_AGENT_TOKEN: envToken } });
  assert.equal(withEnv.status, 0, withEnv.stderr);
  const s3 = JSON.parse(withEnv.stdout);
  assert.equal(s3.agentTokenSource, 'env');
  assert.equal(s3.agentToken, '[REDACTED]');
  assert.ok(!withEnv.stdout.includes(envToken));

  // Token curto → config_error sem ecoar o valor.
  const short = 'segredo-curto-123456';
  const shortCfg = writeCliConfig(dir, { agentToken: short });
  const badCfg = runCli(['--config', shortCfg.file, '--check'], { env: {} });
  assert.equal(badCfg.status, 1);
  const e2 = parseFirstJsonLine(badCfg.stderr);
  assert.equal(e2.event, 'config_error');
  assert.ok(!badCfg.stderr.includes(short) && !badCfg.stdout.includes(short));

  // Config com TLS inválido → check_failed (certificado existente + chave ausente, ou ambos ausentes).
  writeCliConfig(dir, { tlsCert: cert?.crt ?? path.join(dir, 'nao-existe-crt.pem'), tlsKey: path.join(dir, 'nao-existe.key') });
  const badTls = runCli(['--config', path.join(dir, 'config.json'), '--check'], { env: {} });
  assert.equal(badTls.status, 1);
  assert.equal(parseFirstJsonLine(badTls.stderr).event, 'check_failed');
  assert.match(badTls.stderr, /TLS/);
});

test('CLI ao vivo: sobe com --config, atende o fluxo real, logs JSON sem segredos e encerra (SIGTERM → shutdown limpo no POSIX)', async (t) => {
  const dir = tmpDir('zerith-gw-cli-');
  t.after(() => removeDir(dir));
  const port = await getFreePort();
  const base = `http://127.0.0.1:${port}`;
  const { file } = writeCliConfig(dir, { port, publicUrl: base, logLevel: 'debug' });
  const proc = spawnGateway(['--config', file]);
  t.after(() => proc.stop());

  try {
    await waitUntil(async () => {
      try { const res = await request(base, '/healthz'); return res.status === 200; } catch { return false; }
    }, { timeout: 10000, interval: 40, label: 'gateway do CLI responder /healthz' });
  } catch (error) {
    throw new Error(`${error.message}\nstdout:\n${proc.stdout}\nstderr:\n${proc.stderr}`);
  }

  const code = await request(base, '/v1/pairing-codes', { method: 'POST', agentToken: AGENT_TOKEN, body: {} });
  assert.equal(code.status, 200);
  await request(base, '/v1/pair', { method: 'POST', body: { code: 'ZZZZ-ZZZZ', deviceName: 'X', platform: 'ios' } });
  const paired = await request(base, '/v1/pair', { method: 'POST', body: { code: code.json.code, deviceName: 'iPhone CLI', platform: 'ios' } });
  assert.equal(paired.status, 200);
  await request(base, '/v1/me', { token: paired.json.deviceToken });
  await request(base, '/v1/me');
  const offline = await request(base, '/v1/sessions', { token: paired.json.deviceToken });
  assert.equal(offline.status, 503);
  assert.equal((await request(base, '/agent/poll', { method: 'POST', agentToken: AGENT_TOKEN, body: { agent: { name: 'PC CLI', platform: 'linux', version: '0.4.99' }, waitMs: 0 } })).status, 200);

  try {
    await waitUntil(() => {
      const text = proc.lines.join('\n');
      return text.includes('"event":"pair_success"') && text.includes('"event":"forward_rejected_offline"') && text.includes('"event":"agent_online"');
    }, { timeout: 5000, interval: 30, label: 'logs do fluxo' });
  } catch (error) {
    throw new Error(`${error.message}\nstdout:\n${proc.stdout}\nstderr:\n${proc.stderr}`);
  }

  // Toda linha de stdout é JSON estruturado (ts/level/event).
  const entries = proc.lines.map((line) => { try { return JSON.parse(line); } catch { throw new Error(`linha de log não-JSON: ${line.slice(0, 120)}`); } });
  for (const entry of entries) {
    assert.equal(typeof entry.ts, 'string');
    assert.equal(typeof entry.level, 'string');
    assert.equal(typeof entry.event, 'string');
  }
  const events = new Set(entries.map((e) => e.event));
  for (const expected of ['gateway_started', 'state_loaded', 'http_request', 'pairing_code_created', 'pair_failed', 'pair_success', 'auth_failed', 'forward_rejected_offline', 'agent_online']) {
    assert.ok(events.has(expected), `evento de log ausente: ${expected}`);
  }
  const started = entries.find((e) => e.event === 'gateway_started');
  assert.equal(started.port, port);
  assert.equal(started.publicUrl, base);
  assert.equal(started.tls, false);
  assert.equal(started.agentId, 'pc-cli');
  assert.ok(!('agentToken' in started), 'gateway_started não inclui agentToken');

  // Nenhum segredo em claro nos logs (stdout+stderr).
  const allLogs = `${proc.stdout}\n${proc.stderr}`;
  for (const secret of [AGENT_TOKEN, paired.json.deviceToken, code.json.code, code.json.code.replace('-', '')]) {
    assert.ok(!allLogs.includes(secret), `log do CLI não pode conter segredo (${secret.slice(0, 8)}…)`);
  }
  assert.ok(!/Bearer\s+[A-Za-z0-9_-]{20,}/.test(allLogs), 'nenhum Bearer token em log');
  assert.equal(proc.stderr, '', 'nenhuma saída inesperada em stderr');

  // Encerramento: SIGTERM (POSIX entrega o sinal; no Windows o kill é forçado pelo SO).
  proc.child.kill('SIGTERM');
  const exit = await Promise.race([proc.closed, sleep(8000).then(() => null)]);
  assert.ok(exit, 'processo deveria encerrar após SIGTERM');
  await sleep(40);
  if (process.platform !== 'win32') {
    assert.equal(exit.code, 0, `shutdown limpo deve sair com código 0 (code=${exit.code}, signal=${exit.signal})`);
    assert.ok(proc.lines.some((line) => line.includes('"event":"gateway_stopped"')), 'log gateway_stopped no shutdown limpo');
    assert.ok(proc.lines.some((line) => line.includes('"event":"signal_received"') && line.includes('SIGTERM')));
  }
  // O processo não está mais aceitando conexões.
  await assert.rejects(async () => { await request(base, '/healthz'); });
  // Estado persistido após o encerramento.
  const state = JSON.parse(fs.readFileSync(path.join(dir, 'state.json'), 'utf8'));
  assert.equal(state.devices.length, 1);
  assert.equal(state.devices[0].name, 'iPhone CLI');
  await proc.stop();
});

test('CLI: falha ao ouvir (porta ocupada) → startup_failed, exit 1, sem segredos; config inválida → config_error', async (t) => {
  const dir = tmpDir('zerith-gw-cli-');
  t.after(() => removeDir(dir));
  const port = await getFreePort();
  const blocker = net.createServer();
  await new Promise((resolve, reject) => { blocker.once('error', reject); blocker.listen(port, '127.0.0.1', resolve); });
  t.after(() => new Promise((resolve) => blocker.close(() => resolve())));

  const { file } = writeCliConfig(dir, { port, publicUrl: `http://127.0.0.1:${port}` });
  const res = runCli(['--config', file]);
  assert.equal(res.status, 1, `stdout: ${res.stdout}\nstderr: ${res.stderr}`);
  assert.equal(res.stderr, '');
  const entries = res.stdout.split(/\r?\n/).filter((l) => l.trim()).map((line) => JSON.parse(line));
  const failed = entries.find((e) => e.event === 'startup_failed');
  assert.ok(failed, `deveria logar startup_failed: ${res.stdout}`);
  assert.equal(failed.level, 'error');
  assert.match(failed.message, /não foi possível ouvir/);
  assert.ok(failed.message.includes(`127.0.0.1:${port}`));
  assert.ok(!res.stdout.includes(AGENT_TOKEN));

  // Config inválida (token curto) sem --check → config_error em stderr, exit 1.
  const shortToken = 'curto-segredo-123';
  const bad = writeCliConfig(dir, { port: 0, agentToken: shortToken });
  const badRes = runCli(['--config', bad.file], { env: {} });
  assert.equal(badRes.status, 1);
  assert.equal(badRes.stdout, '');
  const err = parseFirstJsonLine(badRes.stderr);
  assert.equal(err.event, 'config_error');
  assert.match(err.message, /agentToken/);
  assert.ok(!badRes.stderr.includes(shortToken));
});
