#!/usr/bin/env node
// Zerith Gateway — entrypoint CLI (Node.js >= 20, ESM, sem dependências externas).
//
//   node gateway/zerith-gateway.mjs --config /caminho/config.json
//   node gateway/zerith-gateway.mjs --config /caminho/config.json --check
//
// Sinais: SIGINT/SIGTERM encerram com shutdown limpo; SIGHUP recarrega o
// certificado TLS dos arquivos configurados (sem reiniciar o processo).
import fs from 'node:fs';

import { createGateway, loadTlsMaterial } from './src/gateway.mjs';
import { loadConfig, redactConfigSummary } from './src/config.mjs';
import { createLogger, writeStderr } from './src/logger.mjs';
import { validateState } from './src/store.mjs';
import { SERVICE, VERSION } from './src/version.mjs';

const USAGE = [
  `${SERVICE} ${VERSION} — gateway de nuvem do Zerith Mobile`,
  '',
  'Uso:',
  '  node gateway/zerith-gateway.mjs --config <arquivo.json>',
  '  node gateway/zerith-gateway.mjs --config <arquivo.json> --check',
  '  node gateway/zerith-gateway.mjs --version | --help',
  '',
  'Opções:',
  '  --config <arquivo>   Configuração JSON (obrigatória; ou ZERITH_GATEWAY_CONFIG).',
  '  --check              Valida config, certificado TLS e state.json sem subir o servidor.',
  '  --version            Mostra a versão do gateway.',
  '  --help               Mostra esta ajuda.',
  '',
  'Ambiente:',
  '  ZERITH_GATEWAY_AGENT_TOKEN   Substitui config.agentToken (recomendado em produção).',
  '  ZERITH_GATEWAY_CONFIG        Caminho do config quando --config não é passado.',
  '  ZERITH_GATEWAY_LOG_LEVEL     Opcional: sobrescreve config.logLevel (debug|info|warn|error|silent).',
  '',
  'Sinais: SIGINT/SIGTERM = shutdown limpo; SIGHUP = recarrega certificado TLS.',
  'Logs: JSON Lines em stdout (nunca incluem tokens/códigos completos).',
  '',
].join('\n');

function parseArgs(argv) {
  const out = { config: null, check: false, help: false, version: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') out.help = true;
    else if (arg === '--version' || arg === '-V') out.version = true;
    else if (arg === '--check') out.check = true;
    else if (arg === '--config') {
      const next = argv[i + 1];
      if (next === undefined || next.startsWith('--')) throw new Error('--config exige um caminho de arquivo.');
      out.config = next;
      i += 1;
    } else if (arg.startsWith('--config=')) {
      out.config = arg.slice('--config='.length);
      if (!out.config) throw new Error('--config exige um caminho de arquivo.');
    } else {
      throw new Error(`argumento desconhecido: ${arg}`);
    }
  }
  if (!out.help && !out.version && !out.config) {
    const fromEnv = process.env.ZERITH_GATEWAY_CONFIG;
    if (typeof fromEnv === 'string' && fromEnv.trim().length > 0) out.config = fromEnv.trim();
    else throw new Error('--config <arquivo.json> é obrigatório.');
  }
  return out;
}

function runCheck(config, warnings) {
  const summary = { ...redactConfigSummary(config), ok: true, check: true, warnings };
  if (config.tlsCert) {
    const material = loadTlsMaterial(config);
    summary.tlsValid = Boolean(material);
    summary.tlsFingerprint256 = material?.fingerprint256 ?? null;
  } else {
    summary.tlsValid = false;
    summary.tlsFingerprint256 = null;
  }
  let stateInfo = 'ausente (será criado no primeiro pareamento)';
  if (fs.existsSync(config.stateFile)) {
    try {
      const raw = JSON.parse(fs.readFileSync(config.stateFile, 'utf8').replace(/^\uFEFF/, ''));
      const devices = validateState(raw, config.stateFile);
      stateInfo = `${devices.length} dispositivo(s)`;
    } catch (error) {
      throw new Error(`state: ${error.message}`);
    }
  }
  summary.state = stateInfo;
  process.stdout.write(JSON.stringify(summary, null, 2) + '\n');
}

async function main() {
  let args;
  try {
    args = parseArgs(process.argv.slice(2));
  } catch (error) {
    writeStderr({ level: 'error', event: 'cli_error', message: error.message });
    process.stderr.write(USAGE);
    process.exitCode = 2;
    return;
  }
  if (args.help) { process.stdout.write(USAGE); return; }
  if (args.version) { process.stdout.write(`${SERVICE} ${VERSION}\n`); return; }

  let loaded;
  try {
    loaded = loadConfig(args.config, { env: process.env });
  } catch (error) {
    writeStderr({ level: 'error', event: 'config_error', message: error.message });
    process.exitCode = 1;
    return;
  }
  const { config, warnings } = loaded;

  if (args.check) {
    try {
      runCheck(config, warnings);
    } catch (error) {
      writeStderr({ level: 'error', event: 'check_failed', message: error.message });
      process.exitCode = 1;
    }
    return;
  }

  if (typeof process.env.ZERITH_GATEWAY_LOG_LEVEL === 'string' && process.env.ZERITH_GATEWAY_LOG_LEVEL.trim().length > 0) {
    config.logLevel = process.env.ZERITH_GATEWAY_LOG_LEVEL.trim();
  }
  const logger = createLogger({ level: config.logLevel, secrets: [config.agentToken] });
  for (const warning of warnings) logger.warn('config_warning', { message: warning });

  const gateway = createGateway(config, { logger });
  let shuttingDown = false;

  const shutdown = async (reason, exitCode) => {
    if (shuttingDown) {
      // Segundo sinal: sai imediatamente.
      process.exit(exitCode);
      return;
    }
    shuttingDown = true;
    logger.info('signal_received', { signal: reason });
    const force = setTimeout(() => {
      logger.error('shutdown_timeout', { timeoutMs: 8000 });
      process.exit(1);
    }, 8000);
    if (typeof force.unref === 'function') force.unref();
    try { await gateway.stop(); } catch { /* stop já loga */ }
    clearTimeout(force);
    // Sai de forma natural (sem process.exit imediato) para garantir o flush dos
    // logs em stdout quando ele é um pipe (systemd/journal, docker logs, testes).
    // O timer abaixo só dispara se algum handle inesperado mantiver o processo vivo.
    process.exitCode = exitCode;
    const linger = setTimeout(() => process.exit(exitCode), 1500);
    if (typeof linger.unref === 'function') linger.unref();
  };

  process.on('SIGINT', () => { shutdown('SIGINT', 0).catch(() => process.exit(0)); });
  process.on('SIGTERM', () => { shutdown('SIGTERM', 0).catch(() => process.exit(0)); });
  if (process.platform !== 'win32') {
    process.on('SIGHUP', () => {
      gateway.reloadTls('sighup').then((result) => {
        if (result && result.ok === false && result.reason === 'tls_disabled') logger.debug('sighup_ignored', { reason: 'tls_disabled' });
      }).catch(() => {});
    });
  }
  process.on('uncaughtException', (error) => {
    logger.error('uncaught_exception', { message: error?.message, stack: error?.stack });
    shutdown('uncaughtException', 1).catch(() => process.exit(1));
  });
  process.on('unhandledRejection', (reason) => {
    const message = reason instanceof Error ? reason.message : String(reason);
    logger.error('unhandled_rejection', { message, stack: reason instanceof Error ? reason.stack : undefined });
    shutdown('unhandledRejection', 1).catch(() => process.exit(1));
  });

  try {
    await gateway.start();
  } catch (error) {
    logger.error('startup_failed', { message: error?.message });
    process.exitCode = 1;
    return;
  }
}

main().catch((error) => {
  writeStderr({ level: 'error', event: 'fatal', message: error?.message || String(error) });
  process.exit(1);
});
