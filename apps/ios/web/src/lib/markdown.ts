import { langIconMarkup } from '../components/FileLangIcon';
/**
 * Markdown seguro: marked (GFM: títulos, listas, tabelas, blockquotes, links,
 * código) + DOMPurify com allowlist restritiva. Nada de HTML do modelo passa
 * sem sanitização; links só http/https/mailto; imagens remotas são removidas.
 */

import { marked } from 'marked';
import DOMPurify from 'dompurify';
import { highlightCode, escapeHtml } from './highlight';

marked.setOptions({
  gfm: true,
  breaks: true,
  pedantic: false,
});

const ALLOWED_TAGS = [
  'p', 'br', 'hr', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6',
  'strong', 'b', 'em', 'i', 'del', 's', 'code', 'pre', 'blockquote',
  'ul', 'ol', 'li', 'table', 'thead', 'tbody', 'tr', 'th', 'td', 'a', 'span', 'sup', 'sub',
];
const ALLOWED_ATTR = ['href', 'title', 'class', 'target', 'rel', 'colspan', 'rowspan', 'align', 'start'];

let hookInstalled = false;
function installHooks(): void {
  if (hookInstalled) return;
  hookInstalled = true;
  DOMPurify.addHook('afterSanitizeAttributes', (node) => {
    const el = node as Element;
    if (el.tagName === 'A') {
      const href = el.getAttribute('href') || '';
      if (/^(https?:|mailto:)/i.test(href)) {
        el.setAttribute('target', '_blank');
        el.setAttribute('rel', 'noopener noreferrer nofollow');
      } else {
        el.removeAttribute('href');
        el.removeAttribute('target');
      }
    }
    if (el.tagName === 'CODE') {
      // mantém apenas classes de linguagem e de realce
      const cls = el.getAttribute('class') || '';
      const kept = cls
        .split(/\s+/)
        .filter((c) => c.startsWith('language-') || c.startsWith('tok-'))
        .join(' ');
      if (kept) el.setAttribute('class', kept);
      else el.removeAttribute('class');
    }
  });
}

/** Converte markdown em HTML sanitizado e já com blocos de código enriquecidos. */
export function renderMarkdown(source: string): string {
  installHooks();
  const src = source || '';
  let html = '';
  try {
    html = marked.parse(src, { async: false, gfm: true, breaks: true }) as string;
  } catch {
    html = `<p>${escapeHtml(src)}</p>`;
  }
  const clean = DOMPurify.sanitize(html, {
    ALLOWED_TAGS,
    ALLOWED_ATTR,
    ALLOW_DATA_ATTR: false,
    ALLOW_UNKNOWN_PROTOCOLS: false,
    FORBID_TAGS: ['style', 'script', 'iframe', 'form', 'input', 'button', 'img', 'svg', 'math', 'video', 'audio', 'object', 'embed', 'link', 'meta'],
    FORBID_ATTR: ['style', 'onerror', 'onclick', 'onload', 'srcset', 'src'],
  }) as string;
  const enhanced = enhanceCodeBlocks(clean);
  // tabelas largas ganham rolagem horizontal própria (o wrapper é nosso, pós-sanitização)
  return enhanced.replace(/<table>([\s\S]*?)<\/table>/g, '<div class="table-wrap"><table>$1</table></div>');
}

/**
 * Envolve cada `<pre><code class="language-x">…</code></pre>` em um cartão
 * com cabeçalho (linguagem + botão copiar) e realce de sintaxe.
 * O HTML de saída continua sendo nosso (o conteúdo é re-escapado).
 */
function enhanceCodeBlocks(html: string): string {
  return html.replace(/<pre><code(?: class="language-([^"]*)")?>([\s\S]*?)<\/code><\/pre>/g, (_m, lang: string | undefined, body: string) => {
    // desfaz as entidades geradas pelo marked para obter o código puro
    const raw = decodeEntities(body);
    const cleanLang = (lang || '').replace(/[^a-zA-Z0-9_+#.-]/g, '').slice(0, 24);
    const highlighted = highlightCode(raw, cleanLang || 'text');
    const label = cleanLang || 'texto';
    const isMultiLine = raw.split('\n').length >= 4;
    const termBtn = isMultiLine
      ? '<button type="button" class="code-copy" data-open-terminal aria-label="Abrir no Terminal"><span class="code-copy-label">Terminal</span></button>'
      : '';
    return [
      '<div class="code-card">',
      '<div class="code-head">',
      `<span class="code-lang">${langIconMarkup(label)}${escapeHtml(label)}</span>`,
      `<span style="display:inline-flex;align-items:center;gap:6px">${termBtn}<button type="button" class="code-copy" data-copy-code aria-label="Copiar bloco de código"><span class="code-copy-icon" aria-hidden="true"></span><span class="code-copy-label">Copiar</span></button></span>`,
      '</div>',
      `<pre class="code-pre" tabindex="0" aria-label="Bloco de código ${escapeHtml(label)}"><code class="language-${escapeHtml(cleanLang || 'text')}">${highlighted}</code></pre>`,
      '</div>',
    ].join('');
  });
}

function decodeEntities(input: string): string {
  return input
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&#x27;/g, "'")
    .replace(/&amp;/g, '&');
}

/** Texto puro aproximado de um markdown (para copiar/colar e títulos). */
export function markdownToPlain(md: string): string {
  return (md || '')
    .replace(/```[\s\S]*?```/g, (m) => m.replace(/^```[^\n]*\n?/, '').replace(/```$/, ''))
    .replace(/`([^`]+)`/g, '$1')
    .replace(/!\[[^\]]*\]\([^)]*\)/g, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/^\s{0,3}#{1,6}\s+/gm, '')
    .replace(/^\s{0,3}>\s?/gm, '')
    .replace(/(\*\*|__)(.*?)\1/g, '$2')
    .replace(/(\*|_)(.*?)\1/g, '$2')
    .replace(/^\s*[-*+]\s+/gm, '• ')
    .trim();
}
