/**
 * Realce de sintaxe simples e seguro (sem dependências): tokeniza o código
 * bruto e devolve HTML escapado com spans `.tok-*`. Cobre bash, json, yaml,
 * js/ts, python, go, rust, sql, http, diff, configs de rede (Cisco/FRR) e um
 * fallback genérico.
 */

export type TokenType = 'kw' | 'str' | 'num' | 'cmt' | 'type' | 'fn' | 'key' | 'var' | 'ip' | 'net' | 'op' | 'attr';

export function escapeHtml(input: string): string {
  return input
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

export function normalizeLang(lang: string | null | undefined): string {
  const l = (lang || '').trim().toLowerCase();
  if (!l) return 'text';
  const map: Record<string, string> = {
    sh: 'bash',
    shell: 'bash',
    zsh: 'bash',
    console: 'bash',
    shellscript: 'bash',
    js: 'javascript',
    jsx: 'javascript',
    ts: 'typescript',
    tsx: 'typescript',
    py: 'python',
    python3: 'python',
    rs: 'rust',
    golang: 'go',
    yml: 'yaml',
    jsonc: 'json',
    json5: 'json',
    htm: 'html',
    xml: 'html',
    svg: 'html',
    md: 'markdown',
    toml: 'ini',
    conf: 'ini',
    cfg: 'ini',
    cisco: 'network',
    ios: 'network',
    frr: 'network',
    bgp: 'network',
    'frr.conf': 'network',
    ps1: 'powershell',
    pwsh: 'powershell',
    cmd: 'bash',
    bat: 'bash',
  };
  return map[l] || l;
}

const KEYWORDS: Record<string, string[]> = {
  javascript: ['const', 'let', 'var', 'function', 'return', 'if', 'else', 'for', 'while', 'of', 'in', 'new', 'class', 'extends', 'async', 'await', 'try', 'catch', 'finally', 'throw', 'typeof', 'instanceof', 'export', 'import', 'from', 'default', 'switch', 'case', 'break', 'continue', 'true', 'false', 'null', 'undefined', 'this', 'interface', 'type', 'enum', 'implements', 'public', 'private', 'readonly', 'static', 'void', 'as', 'satisfies'],
  typescript: ['const', 'let', 'var', 'function', 'return', 'if', 'else', 'for', 'while', 'of', 'in', 'new', 'class', 'extends', 'async', 'await', 'try', 'catch', 'finally', 'throw', 'typeof', 'keyof', 'instanceof', 'export', 'import', 'from', 'default', 'switch', 'case', 'break', 'continue', 'true', 'false', 'null', 'undefined', 'this', 'interface', 'type', 'enum', 'implements', 'public', 'private', 'protected', 'readonly', 'static', 'void', 'as', 'satisfies', 'declare', 'namespace'],
  python: ['def', 'class', 'return', 'if', 'elif', 'else', 'for', 'while', 'in', 'not', 'and', 'or', 'import', 'from', 'as', 'with', 'try', 'except', 'finally', 'raise', 'pass', 'break', 'continue', 'lambda', 'yield', 'async', 'await', 'True', 'False', 'None', 'is', 'global', 'nonlocal', 'assert', 'del'],
  go: ['package', 'import', 'func', 'return', 'if', 'else', 'for', 'range', 'var', 'const', 'type', 'struct', 'interface', 'map', 'chan', 'go', 'defer', 'select', 'case', 'default', 'switch', 'break', 'continue', 'nil', 'true', 'false', 'error', 'string', 'int', 'int64', 'bool', 'byte', 'ctx', 'context'],
  rust: ['fn', 'let', 'mut', 'pub', 'use', 'mod', 'struct', 'enum', 'impl', 'trait', 'for', 'while', 'loop', 'if', 'else', 'match', 'return', 'async', 'await', 'move', 'ref', 'self', 'Self', 'super', 'crate', 'where', 'type', 'const', 'static', 'unsafe', 'extern', 'true', 'false', 'None', 'Some', 'Ok', 'Err', 'Result', 'Option', 'String', 'Vec'],
  bash: ['if', 'then', 'else', 'elif', 'fi', 'for', 'in', 'do', 'done', 'while', 'case', 'esac', 'function', 'return', 'exit', 'set', 'export', 'local', 'readonly', 'source', 'echo', 'printf', 'cd', 'sudo', 'cat', 'grep', 'sed', 'awk', 'curl', 'jq', 'ssh', 'scp', 'rsync', 'systemctl', 'docker', 'kubectl', 'npm', 'pnpm', 'node', 'cargo', 'go', 'python', 'true', 'false'],
  sql: ['SELECT', 'FROM', 'WHERE', 'INSERT', 'INTO', 'VALUES', 'UPDATE', 'SET', 'DELETE', 'CREATE', 'TABLE', 'INDEX', 'ALTER', 'DROP', 'JOIN', 'LEFT', 'RIGHT', 'INNER', 'OUTER', 'ON', 'GROUP', 'BY', 'ORDER', 'LIMIT', 'OFFSET', 'HAVING', 'AS', 'AND', 'OR', 'NOT', 'NULL', 'IS', 'IN', 'EXISTS', 'DISTINCT', 'COUNT', 'SUM', 'AVG', 'CASE', 'WHEN', 'THEN', 'ELSE', 'END', 'PRIMARY', 'KEY', 'FOREIGN', 'REFERENCES', 'DEFAULT', 'UNIQUE', 'BEGIN', 'COMMIT', 'ROLLBACK', 'select', 'from', 'where', 'insert', 'into', 'values', 'update', 'set', 'delete', 'create', 'table', 'join', 'on', 'and', 'or', 'not', 'null', 'as', 'order', 'by', 'group', 'limit'],
  yaml: ['true', 'false', 'null', 'yes', 'no', 'on', 'off'],
  ini: ['true', 'false', 'yes', 'no'],
  network: ['router', 'bgp', 'neighbor', 'remote-as', 'update-source', 'address-family', 'ipv4', 'unicast', 'network', 'mask', 'route-map', 'match', 'set', 'local-preference', 'community', 'no', 'shutdown', 'interface', 'description', 'ip', 'address', 'mtu', 'hold-time', 'keepalive', 'timers', 'maximum-paths', 'ebgp-multihop', 'password', 'log-neighbor-changes', 'exit', 'exit-address-family', 'end', 'configure', 'terminal', 'hostname', 'ipv6', 'router-id', 'redistribute', 'connected', 'static', 'ospf', 'area', 'vlan', 'switchport', 'mode', 'trunk', 'access', 'spanning-tree', 'portfast', 'clear', 'show', 'summary', 'detail', 'running-config', 'write', 'memory', 'bfd', 'fall-over', 'prefix-list', 'seq', 'permit', 'deny', 'ge', 'le', 'community-list', 'standard', 'expanded'],
  http: ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS', 'HTTP/1.1', 'HTTP/2', 'Host', 'Authorization', 'Content-Type', 'Accept', 'Content-Length', 'Cache-Control', 'Bearer'],
  powershell: ['param', 'function', 'if', 'else', 'foreach', 'for', 'while', 'return', 'try', 'catch', 'finally', 'throw', 'true', 'false', 'null', '$true', '$false', '$null', 'Get-ChildItem', 'Get-Content', 'Set-Content', 'Write-Host', 'Write-Output', 'Where-Object', 'ForEach-Object', 'Select-Object', 'Test-Path', 'New-Item', 'Remove-Item'],
  css: ['@media', '@import', 'important', 'from', 'to', 'and', 'not', 'only'],
  html: ['DOCTYPE', 'html', 'head', 'body', 'div', 'span', 'script', 'link', 'meta', 'style', 'class', 'id', 'href', 'src'],
  markdown: [],
  plaintext: [],
  text: [],
};

interface Rule {
  type: TokenType;
  pattern: string;
}

function buildRules(lang: string): Rule[] {
  const rules: Rule[] = [];
  const isHashComment = ['bash', 'python', 'yaml', 'ini', 'powershell', 'network'].includes(lang);
  const isSlashComment = ['javascript', 'typescript', 'go', 'rust', 'css'].includes(lang);
  const isSql = lang === 'sql';
  if (isSlashComment) {
    rules.push({ type: 'cmt', pattern: '\\/\\*[\\s\\S]*?\\*\\/' });
    rules.push({ type: 'cmt', pattern: '\\/\\/[^\\n]*' });
  }
  if (isHashComment) {
    if (lang === 'network') rules.push({ type: 'cmt', pattern: '![^\\n]*' });
    rules.push({ type: 'cmt', pattern: '#[^\\n]*' });
  }
  if (isSql) {
    rules.push({ type: 'cmt', pattern: '--[^\\n]*' });
    rules.push({ type: 'cmt', pattern: '\\/\\*[\\s\\S]*?\\*\\/' });
  }
  if (lang === 'http') {
    rules.push({ type: 'cmt', pattern: '^\\s*#.*$' });
  }

  // strings (dependendo da linguagem)
  if (lang === 'json') {
    rules.push({ type: 'key', pattern: '"(?:\\\\.|[^"\\\\\\n])*"(?=\\s*:)' });
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
  } else if (lang === 'yaml' || lang === 'ini') {
    rules.push({ type: 'key', pattern: '^[ \\t-]*[A-Za-z0-9_.\\/\\-]+(?=\\s*:)' });
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
    rules.push({ type: 'str', pattern: "'(?:\\\\.|[^'\\\\\\n])*'" });
    rules.push({ type: 'kw', pattern: '\\b(?:true|false|null|yes|no|on|off)\\b' });
  } else if (lang === 'javascript' || lang === 'typescript') {
    rules.push({ type: 'str', pattern: '`(?:\\\\[\\s\\S]|[^`\\\\])*`' });
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
    rules.push({ type: 'str', pattern: "'(?:\\\\.|[^'\\\\\\n])*'" });
  } else if (lang === 'python') {
    rules.push({ type: 'str', pattern: '(?:[rbfuRBFU]{0,2})"""[\\s\\S]*?"""' });
    rules.push({ type: 'str', pattern: "(?:[rbfuRBFU]{0,2})'''[\\s\\S]*?'''" });
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
    rules.push({ type: 'str', pattern: "'(?:\\\\.|[^'\\\\\\n])*'" });
  } else if (lang === 'bash') {
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\])*"' });
    rules.push({ type: 'str', pattern: "'[^']*'" });
  } else if (lang === 'go' || lang === 'rust') {
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
    rules.push({ type: 'str', pattern: "'(?:\\\\.|[^'\\\\\\n])*'" });
    if (lang === 'rust') rules.push({ type: 'cmt', pattern: '\\/\\/[^\\n]*' });
  } else if (lang === 'sql') {
    rules.push({ type: 'str', pattern: "'(?:''|[^'\\n])*'" });
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
  } else if (lang === 'http') {
    rules.push({ type: 'key', pattern: '(?<=\\n)[A-Za-z][A-Za-z0-9-]*(?=:\\s)' });
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
  } else if (lang === 'network') {
    rules.push({ type: 'cmt', pattern: '![^\\n]*' });
  } else if (lang === 'html') {
    rules.push({ type: 'cmt', pattern: '<!--[\\s\\S]*?-->' });
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
  } else if (lang === 'css') {
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
    rules.push({ type: 'str', pattern: "'(?:\\\\.|[^'\\\\\\n])*'" });
  } else if (lang === 'powershell') {
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
    rules.push({ type: 'str', pattern: "'[^']*'" });
  } else {
    // genérico
    rules.push({ type: 'str', pattern: '"(?:\\\\.|[^"\\\\\\n])*"' });
    rules.push({ type: 'str', pattern: "'(?:\\\\.|[^'\\\\\\n])*'" });
  }

  if (lang === 'network') {
    rules.push({ type: 'ip', pattern: '\\b(?:\\d{1,3}\\.){3}\\d{1,3}(?:\\/\\d{1,2})?\\b' });
  } else if (lang !== 'text' && lang !== 'plaintext' && lang !== 'markdown') {
    rules.push({ type: 'num', pattern: '\\b(?:0x[0-9a-fA-F]+|\\d+(?:\\.\\d+)?(?:e[+-]?\\d+)?)\\b' });
  }
  if (lang === 'bash') {
    rules.push({ type: 'var', pattern: '\\$\\{?[A-Za-z_][A-Za-z0-9_]*\\}?' });
    rules.push({ type: 'attr', pattern: '(?:^|(?<=\\s))--?[A-Za-z][\\w-]*' });
  }
  if (lang === 'powershell') {
    rules.push({ type: 'var', pattern: '\\$[A-Za-z_][\\w]*' });
    rules.push({ type: 'attr', pattern: '(?:^|(?<=\\s))-[A-Za-z][\\w-]*' });
  }
  if (lang === 'network') {
    rules.push({ type: 'net', pattern: '\\b(?:router|bgp|neighbor|address-family|route-map|prefix-list|community-list|clear|show|interface|network|ipv4|unicast|remote-as|update-source|hold-time|timers|local-preference|maximum-paths|ebgp-multihop|shutdown|no|permit|deny|set|match|redistribute|router-id|exit-address-family|exit|end)\\b' });
  }
  if (lang === 'http') {
    rules.push({ type: 'kw', pattern: '^(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\\b' });
    rules.push({ type: 'type', pattern: 'HTTP\\/[0-9.]+' });
    rules.push({ type: 'num', pattern: '\\b\\d{3}\\b' });
  }

  const kws = KEYWORDS[lang] || [];
  if (kws.length) {
    const escaped = kws
      .slice()
      .sort((a, b) => b.length - a.length)
      .map((k) => k.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
      .join('|');
    // palavras (evita casar dentro de strings já consumidas pela ordem das regras)
    rules.push({ type: 'kw', pattern: `\\b(?:${escaped})\\b` });
  }
  if (lang === 'javascript' || lang === 'typescript' || lang === 'python' || lang === 'go' || lang === 'rust') {
    rules.push({ type: 'fn', pattern: '\\b[A-Za-z_$][\\w$]*(?=\\s*\\()' });
    rules.push({ type: 'type', pattern: '\\b[A-Z][A-Za-z0-9_]*\\b' });
  }
  if (lang === 'network') {
    rules.push({ type: 'type', pattern: '\\b[A-Z][A-Z0-9_-]{2,}\\b' });
  }
  return rules;
}

function highlightDiff(code: string): string {
  return code
    .split('\n')
    .map((line) => {
      const esc = escapeHtml(line);
      if (line.startsWith('+++') || line.startsWith('---') || line.startsWith('@@') || line.startsWith('diff ') || line.startsWith('index ')) {
        return `<span class="tok-diff-meta">${esc}</span>`;
      }
      if (line.startsWith('+')) return `<span class="tok-diff-add">${esc}</span>`;
      if (line.startsWith('-')) return `<span class="tok-diff-del">${esc}</span>`;
      return esc;
    })
    .join('\n');
}

export function highlightCode(code: string, langRaw?: string | null): string {
  const lang = normalizeLang(langRaw);
  if (lang === 'diff' || lang === 'patch') return highlightDiff(code);
  if (lang === 'text' || lang === 'plaintext' || lang === 'output' || lang === 'log' || lang === 'markdown' || lang === 'md') {
    return escapeHtml(code);
  }
  const rules = buildRules(lang).filter((r) => r.pattern.length > 0);
  if (!rules.length) return escapeHtml(code);
  let combined: RegExp;
  try {
    combined = new RegExp(rules.map((r, i) => `(?<g${i}>${r.pattern})`).join('|'), 'gm');
  } catch {
    return escapeHtml(code);
  }
  let out = '';
  let last = 0;
  let match: RegExpExecArray | null;
  let guard = 0;
  while ((match = combined.exec(code)) !== null) {
    guard += 1;
    if (guard > 50_000) break;
    if (match[0].length === 0) {
      combined.lastIndex += 1;
      continue;
    }
    if (match.index > last) out += escapeHtml(code.slice(last, match.index));
    let cls: TokenType | null = null;
    const groups = match.groups || {};
    for (let i = 0; i < rules.length; i += 1) {
      if (groups[`g${i}`] !== undefined) {
        cls = rules[i].type;
        break;
      }
    }
    const text = escapeHtml(match[0]);
    out += cls ? `<span class="tok-${cls}">${text}</span>` : text;
    last = match.index + match[0].length;
  }
  if (last < code.length) out += escapeHtml(code.slice(last));
  return out;
}

const LANG_LABELS: Record<string, string> = {
  bash: 'bash',
  shell: 'shell',
  json: 'json',
  yaml: 'yaml',
  javascript: 'javascript',
  typescript: 'typescript',
  python: 'python',
  go: 'go',
  rust: 'rust',
  sql: 'sql',
  http: 'http',
  network: 'config',
  diff: 'diff',
  html: 'html',
  css: 'css',
  powershell: 'powershell',
  ini: 'config',
  text: 'texto',
  markdown: 'markdown',
};

export function langLabel(langRaw?: string | null): string {
  const lang = normalizeLang(langRaw);
  return LANG_LABELS[lang] || lang || 'texto';
}
