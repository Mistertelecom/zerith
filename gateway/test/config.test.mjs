import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

import { loadConfig, normalizeConfig, redactConfigSummary, ConfigError, DEFAULTS } from '../src/config.mjs';
import { GATEWAY_DIR, tmpDir, removeDir } from './helpers.mjs';

const TOKEN = 'token-de-teste-0123456789abcdefghijklmnopqrstuvwxyz';

function baseRaw(overrides = {}) {
  return {
    bind: '127.0.0.1',
    port: 8443,
    publicUrl: 'https://gw.example:8443',
    agentId: 'pc-principal',
    agentToken: TOKEN,
    stateFile: 'state.json',
    ...overrides,
  };
}

function workspace(t) {
  const dir = tmpDir('zerith-gw-cfg-');
  t.after(() => removeDir(dir));
  return dir;
}

function writeConfig(dir, raw) {
  const file = path.join(dir, 'config.json');
  fs.writeFileSync(file, typeof raw === 'string' ? raw : JSON.stringify(raw, null, 2));
  return file;
}

function loadRaw(dir, raw, env = {}) {
  return loadConfig(writeConfig(dir, raw), { env });
}

function expectConfigError(dir, raw, pattern, env = {}) {
  let caught = null;
  try { loadRaw(dir, raw, env); } catch (error) { caught = error; }
  assert.ok(caught, `deveria falhar: ${pattern}`);
  assert.ok(caught instanceof ConfigError, `deveria ser ConfigError (foi ${caught?.name}: ${caught?.message})`);
  assert.match(caught.message, pattern);
  return caught;
}

test('config.example.json: placeholder é rejeitado; com env token carrega com os defaults do contrato', (t) => {
  const examplePath = path.join(GATEWAY_DIR, 'config.example.json');
  const raw = JSON.parse(fs.readFileSync(examplePath, 'utf8'));
  for (const key of ['bind', 'port', 'publicUrl', 'agentId', 'agentToken', 'stateFile', 'tlsCert', 'tlsKey', 'pairTtlSeconds', 'maxBodyBytes']) {
    assert.ok(key in raw, `config.example.json deve conter ${key}`);
  }
  // Sem editar o token placeholder → erro claro (sem ecoar o valor).
  const placeholderErr = (() => { try { loadConfig(examplePath, { env: {} }); return null; } catch (error) { return error; } })();
  assert.ok(placeholderErr instanceof ConfigError);
  assert.match(placeholderErr.message, /placeholder/);
  assert.ok(!placeholderErr.message.includes(raw.agentToken));

  const loaded = loadConfig(examplePath, { env: { ZERITH_GATEWAY_AGENT_TOKEN: 'e'.repeat(64) } });
  const { config, warnings } = loaded;
  assert.equal(config.bind, '0.0.0.0');
  assert.equal(config.port, 8443);
  assert.equal(config.publicUrl, 'https://seu-host:8443');
  assert.equal(config.agentId, 'pc-principal');
  assert.equal(config.agentToken, 'e'.repeat(64));
  assert.equal(config.agentTokenSource, 'env');
  assert.equal(config.pairTtlSeconds, 300);
  assert.equal(config.maxBodyBytes, 2097152);
  assert.equal(config.maxDevices, 32, 'limite padrão de 32 dispositivos pareados');
  assert.equal(config.maxAgentRespondBytes, 2097152);
  assert.equal(config.tlsReloadIntervalMs, 5000);
  assert.equal(config.trustProxy, false);
  assert.equal(config.agentPresenceTtlMs, 45000);
  assert.equal(config.forwardTimeoutMs, 95000);
  assert.equal(config.sseHeartbeatMs, 15000);
  assert.equal(config.streamTtlMs, 1800000);
  assert.ok(Array.isArray(warnings));
  assert.ok(warnings.length === 0, `exemplo com TLS + https não deve gerar warnings: ${warnings.join('; ')}`);
  // Caminhos do exemplo são POSIX absolutos; no Windows ficam relativos à raiz da unidade atual.
  const expectedPath = (value) => (path.isAbsolute(value) ? path.normalize(value) : path.resolve(path.dirname(examplePath), value));
  assert.equal(config.tlsCert, expectedPath(raw.tlsCert));
  assert.equal(config.tlsKey, expectedPath(raw.tlsKey));
  assert.equal(config.stateFile, expectedPath(raw.stateFile));
  assert.equal(loadConfig(examplePath, { env: { ZERITH_GATEWAY_AGENT_TOKEN: 'e'.repeat(64) } }).configPath, examplePath);

  // Nenhum valor padrão inventado para campos do contrato.
  assert.equal(DEFAULTS.port, 8443);
  assert.equal(DEFAULTS.maxBodyBytes, 2097152);
  assert.equal(DEFAULTS.pairTtlSeconds, 300);
});

test('agentToken: env tem precedência; env vazio usa config; ausente/curto/placeholder/com espaço → erro sem ecoar o segredo', (t) => {
  const dir = workspace(t);
  const envToken = 'env-token-0123456789abcdefghijklmnopqrstuvwxyz';
  const r1 = loadRaw(dir, baseRaw({ agentToken: 'config-token-0123456789abcdefghijklmnopqrstuvwxyz' }), { ZERITH_GATEWAY_AGENT_TOKEN: envToken });
  assert.equal(r1.config.agentToken, envToken);
  assert.equal(r1.config.agentTokenSource, 'env');
  const r2 = loadRaw(dir, baseRaw({ agentToken: 'config-token-0123456789abcdefghijklmnopqrstuvwxyz' }), { ZERITH_GATEWAY_AGENT_TOKEN: '   ' });
  assert.equal(r2.config.agentToken, 'config-token-0123456789abcdefghijklmnopqrstuvwxyz');
  assert.equal(r2.config.agentTokenSource, 'config');
  const r3 = loadRaw(dir, baseRaw({}), { ZERITH_GATEWAY_AGENT_TOKEN: `  ${envToken}  ` });
  assert.equal(r3.config.agentToken, envToken, 'trim do env');
  const r4 = loadRaw(dir, baseRaw({ agentName: 'PC da Casa' }));
  assert.equal(r4.config.agentName, 'PC da Casa');
  assert.equal(loadRaw(dir, baseRaw({})).config.agentName, 'pc-principal');

  // Ausente.
  expectConfigError(dir, baseRaw({ agentToken: undefined }), /agentToken ausente/);
  expectConfigError(dir, baseRaw({ agentToken: undefined }), /ZERITH_GATEWAY_AGENT_TOKEN/);
  // Curto (31 chars).
  const short = 's'.repeat(31);
  const e1 = expectConfigError(dir, baseRaw({ agentToken: short }), /ao menos 32 caracteres/);
  assert.ok(!e1.message.includes(short));
  // Com espaço (não cabe em Bearer).
  const spaced = 'abc def ghi jkl mno pqr stu vwx yz 0123456789';
  const e2 = expectConfigError(dir, baseRaw({ agentToken: spaced }), /ASCII imprimível/);
  assert.ok(!e2.message.includes('abc def ghi'));
  // Placeholder longo o bastante ainda é rejeitado.
  const fake = 'TROQUE_ESTE_TOKEN_POR_UM_SEGREDO_REAL_ALEATORIO_123456';
  expectConfigError(dir, baseRaw({ agentToken: fake }), /placeholder/);
  // Não-string.
  expectConfigError(dir, baseRaw({ agentToken: 123456789012345678901234567890123456 }), /deve ser uma string/);

  // agentTokenFile: segredo lido de arquivo (sem aparecer no config).
  const tokenFile = path.join(dir, 'agent.token');
  fs.writeFileSync(tokenFile, `${envToken}\n`);
  const fromFile = loadRaw(dir, baseRaw({ agentToken: undefined, agentTokenFile: 'agent.token' }), {});
  assert.equal(fromFile.config.agentToken, envToken);
  assert.equal(fromFile.config.agentTokenSource, 'file');
  expectConfigError(dir, baseRaw({ agentToken: undefined, agentTokenFile: 'nao-existe.token' }), /agentTokenFile/);
});

test('port, bind, agentId e publicUrl são validados', (t) => {
  const dir = workspace(t);
  for (const port of [-1, 65536, 8443.5, '8443', null, true]) {
    const raw = baseRaw(port === null ? { port: null } : { port });
    // null cai no default (8443) — é ausência; os demais são inválidos.
    if (port === null) { assert.equal(loadRaw(dir, raw).config.port, 8443); continue; }
    expectConfigError(dir, raw, /port/);
  }
  assert.equal(loadRaw(dir, baseRaw({ port: 0 })).config.port, 0);
  assert.equal(loadRaw(dir, baseRaw({ port: 65535 })).config.port, 65535);

  for (const bind of ['', 'a b', 'host;rm -rf', 'x'.repeat(300)]) {
    expectConfigError(dir, baseRaw({ bind }), /bind/);
  }
  assert.equal(loadRaw(dir, baseRaw({ bind: '::' })).config.bind, '::');

  for (const agentId of ['', 'a b', 'x'.repeat(129), '../x', 42]) {
    expectConfigError(dir, baseRaw({ agentId }), /agentId/);
  }
  assert.equal(loadRaw(dir, baseRaw({ agentId: 'pc:casa_1.2-3' })).config.agentId, 'pc:casa_1.2-3');

  // publicUrl: obrigatória, http/https, só origem; barra final normalizada.
  for (const publicUrl of [undefined, '', 'gw.example:8443', 'ftp://gw.example', 'https://gw.example/path', 'https://user:pass@gw.example', 'https://gw.example/?x=1', 'https://gw.example/#frag', 123]) {
    expectConfigError(dir, baseRaw({ publicUrl }), /publicUrl/);
  }
  assert.equal(loadRaw(dir, baseRaw({ publicUrl: 'https://gw.example:8443/' })).config.publicUrl, 'https://gw.example:8443');
  assert.equal(loadRaw(dir, baseRaw({ publicUrl: 'https://GW.Example' })).config.publicUrl, 'https://gw.example');
  assert.equal(loadRaw(dir, baseRaw({ publicUrl: 'http://127.0.0.1:8080' })).config.publicUrl, 'http://127.0.0.1:8080');
  assert.equal(loadRaw(dir, baseRaw({ publicUrl: 'http://[::1]:8080/' })).config.publicUrl, 'http://[::1]:8080');
});

test('stateFile e TLS: caminhos relativos resolvidos a partir do config; tlsCert/tlsKey juntos', (t) => {
  const dir = workspace(t);
  const r = loadRaw(dir, baseRaw({ stateFile: 'dados/state.json', tlsCert: 'tls/fullchain.pem', tlsKey: 'tls/privkey.pem' }));
  assert.equal(r.config.stateFile, path.resolve(dir, 'dados/state.json'));
  assert.equal(r.config.tlsCert, path.resolve(dir, 'tls/fullchain.pem'));
  assert.equal(r.config.tlsKey, path.resolve(dir, 'tls/privkey.pem'));

  const noTls = loadRaw(dir, baseRaw({ tlsCert: undefined, tlsKey: undefined }));
  assert.equal(noTls.config.tlsCert, null);
  assert.equal(noTls.config.tlsKey, null);
  // https sem TLS → warning (proxy reverso); http com TLS → warning.
  assert.ok(noTls.warnings.some((w) => /https/.test(w) && /tlsCert/.test(w)));
  assert.ok(loadRaw(dir, baseRaw({ publicUrl: 'http://gw.example:8443', tlsCert: 'tls/a.pem', tlsKey: 'tls/a.key' })).warnings.some((w) => /publicUrl usa http/.test(w)));

  expectConfigError(dir, baseRaw({ tlsCert: 'tls/a.pem', tlsKey: undefined }), /tlsCert e config\.tlsKey devem ser definidos juntos/);
  expectConfigError(dir, baseRaw({ tlsCert: undefined, tlsKey: 'tls/a.key' }), /tlsCert e config\.tlsKey devem ser definidos juntos/);
  expectConfigError(dir, baseRaw({ tlsCert: '', tlsKey: 'tls/a.key' }), /tlsCert e config\.tlsKey/);
  expectConfigError(dir, baseRaw({ stateFile: undefined }), /stateFile é obrigatório/);
  expectConfigError(dir, baseRaw({ stateFile: '   ' }), /stateFile é obrigatório/);

  // trustProxy com bind público → warning.
  assert.ok(loadRaw(dir, baseRaw({ bind: '0.0.0.0', trustProxy: true })).warnings.some((w) => /trustProxy/.test(w)));
  assert.ok(!loadRaw(dir, baseRaw({ bind: '127.0.0.1', trustProxy: true })).warnings.some((w) => /trustProxy/.test(w)));
});

test('números, booleanos, logLevel, maxAgentRespondBytes e campos desconhecidos', (t) => {
  const dir = workspace(t);
  for (const [key, value] of [
    ['pairTtlSeconds', 0], ['pairTtlSeconds', -5], ['pairTtlSeconds', '300'], ['pairTtlSeconds', 99999999],
    ['maxBodyBytes', 0], ['maxBodyBytes', -1], ['maxBodyBytes', 1.5], ['maxBodyBytes', '2097152'],
    ['agentPollMaxMs', -1], ['agentPresenceTtlMs', 0], ['forwardTimeoutMs', 0], ['sseHeartbeatMs', 0],
    ['streamTtlMs', 0], ['pairRateLimitMax', 0], ['maxActivePairingCodes', 0], ['tlsReloadIntervalMs', 0],
    ['sweepIntervalMs', 0], ['maxStreams', 0], ['maxAgentRespondBytes', 0],
    ['maxDevices', 0], ['maxDevices', -1], ['maxDevices', '32'], ['maxDevices', 1.5],
  ]) {
    expectConfigError(dir, baseRaw({ [key]: value }), new RegExp(key.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
  }
  for (const [key, value] of [['trustProxy', 'sim'], ['sseCloseOnTerminal', 1], ['trustProxy', 0]]) {
    expectConfigError(dir, baseRaw({ [key]: value }), new RegExp(key));
  }
  expectConfigError(dir, baseRaw({ logLevel: 'verbose' }), /logLevel/);
  assert.equal(loadRaw(dir, baseRaw({ logLevel: 'debug' })).config.logLevel, 'debug');
  assert.equal(loadRaw(dir, baseRaw({ logLevel: 'silent' })).config.logLevel, 'silent');

  const tuned = loadRaw(dir, baseRaw({
    pairTtlSeconds: 120.5, maxBodyBytes: 4096, maxDevices: 7, maxAgentRespondBytes: 8192, forwardTimeoutMs: 5000,
    agentPollMaxMs: 1000, agentPresenceTtlMs: 2000, sseHeartbeatMs: 100, streamTtlMs: 5000, streamGcIntervalMs: 100,
    maxEventsPerStream: 50, maxStreamBytes: 100000, maxStreams: 10, maxSsePendingBytes: 50000,
    sseCloseOnTerminal: true, pairRateLimitMax: 3, pairRateLimitWindowMs: 500, maxActivePairingCodes: 2,
    tlsReloadIntervalMs: 50, statePersistDelayMs: 10, trustProxy: true, logLevel: 'warn',
    tlsCert: undefined, tlsKey: undefined, publicUrl: 'http://127.0.0.1:1',
  }));
  const c = tuned.config;
  assert.equal(c.pairTtlSeconds, 120.5);
  assert.equal(c.maxBodyBytes, 4096);
  assert.equal(c.maxDevices, 7);
  assert.equal(c.maxAgentRespondBytes, 8192);
  assert.equal(c.forwardTimeoutMs, 5000);
  assert.equal(c.agentPollMaxMs, 1000);
  assert.equal(c.agentPresenceTtlMs, 2000);
  assert.equal(c.sseHeartbeatMs, 100);
  assert.equal(c.streamTtlMs, 5000);
  assert.equal(c.streamGcIntervalMs, 100);
  assert.equal(c.maxEventsPerStream, 50);
  assert.equal(c.maxStreamBytes, 100000);
  assert.equal(c.maxStreams, 10);
  assert.equal(c.maxSsePendingBytes, 50000);
  assert.equal(c.sseCloseOnTerminal, true);
  assert.equal(c.pairRateLimitMax, 3);
  assert.equal(c.pairRateLimitWindowMs, 500);
  assert.equal(c.maxActivePairingCodes, 2);
  assert.equal(c.tlsReloadIntervalMs, 50);
  assert.equal(c.statePersistDelayMs, 10);
  assert.equal(c.trustProxy, true);
  assert.equal(c.logLevel, 'warn');
  // sweepIntervalMs padrão derivado do TTL de presença (2000/4 = 500).
  assert.equal(c.sweepIntervalMs, 500);
  // maxAgentRespondBytes padrão acompanha maxBodyBytes.
  assert.equal(loadRaw(dir, baseRaw({ maxBodyBytes: 1234 })).config.maxAgentRespondBytes, 1234);

  // Campo desconhecido → warning com o nome, sem falhar.
  const unknown = loadRaw(dir, baseRaw({ campoInventado: true, outro: 1 }));
  assert.ok(unknown.warnings.some((w) => w.includes('campoInventado')));
  assert.ok(unknown.warnings.some((w) => w.includes('outro')));
  assert.equal(unknown.config.campoInventado, undefined);
});

test('loadConfig: arquivo ausente, JSON inválido, BOM, não-objeto e caminho vazio', (t) => {
  const dir = workspace(t);
  assert.throws(() => loadConfig(path.join(dir, 'nao-existe.json'), { env: {} }), (error) => error instanceof ConfigError && /não encontrado/.test(error.message));
  assert.throws(() => loadConfig('', { env: {} }), /caminho da configuração ausente/);

  const secret = 'segredo-que-nao-pode-vazar-0123456789abcdef';
  const broken = `{"agentToken":"${secret}", "port": `;
  const brokenFile = writeConfig(dir, broken);
  let caught = null;
  try { loadConfig(brokenFile, { env: {} }); } catch (error) { caught = error; }
  assert.ok(caught instanceof ConfigError);
  assert.match(caught.message, /JSON inválido/);
  assert.ok(!caught.message.includes(secret), 'erro de parse não pode ecoar o conteúdo do config');

  writeConfig(dir, '[]');
  assert.throws(() => loadConfig(path.join(dir, 'config.json'), { env: {} }), /objeto JSON/);
  writeConfig(dir, 'null');
  assert.throws(() => loadConfig(path.join(dir, 'config.json'), { env: {} }), /objeto JSON/);

  // BOM UTF-8 tolerado.
  const bomFile = path.join(dir, 'bom.json');
  fs.writeFileSync(bomFile, '\uFEFF' + JSON.stringify(baseRaw()));
  const loaded = loadConfig(bomFile, { env: {} });
  assert.equal(loaded.config.agentId, 'pc-principal');
  assert.equal(loaded.configPath, bomFile);
});

test('normalizeConfig aceita objeto direto e redactConfigSummary nunca expõe o agentToken', (t) => {
  const dir = workspace(t);
  const { config } = normalizeConfig(baseRaw({ logLevel: 'silent' }), { configDir: dir, env: {} });
  assert.equal(config.stateFile, path.resolve(dir, 'state.json'));
  const summary = redactConfigSummary(config);
  assert.equal(summary.agentToken, '[REDACTED]');
  assert.ok(!JSON.stringify(summary).includes(TOKEN));
  assert.equal(summary.bind, '127.0.0.1');
  assert.equal(summary.port, 8443);
  assert.equal(summary.publicUrl, 'https://gw.example:8443');
  assert.equal(summary.pairTtlSeconds, 300);
  assert.equal(summary.maxBodyBytes, 2097152);
  assert.equal(summary.agentTokenSource, 'config');
  assert.equal(summary.tls, false);
});
