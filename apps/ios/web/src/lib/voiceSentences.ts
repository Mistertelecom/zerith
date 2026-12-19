/**
 * Limpa Markdown/código/URLs e fatia deltas de streaming em frases curtas
 * para enviar ao `AVSpeechSynthesizer` assim que a primeira frase fecha,
 * sem esperar o turno inteiro terminar.
 */

export function cleanForSpeech(raw: string): string {
  return raw
    // Remove blocos de código inteiros (```...```)
    .replace(/```[\s\S]*?```/g, ' ')
    // Mantém texto de links [rótulo](url)
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    // Remove URLs cruas
    .replace(/https?:\/\/\S+/g, ' ')
    // Remove crases inline, negrito/itálico, cabeçalhos e marcadores
    .replace(/`([^`]*)`/g, '$1')
    .replace(/^[#>*\-\d.]+\s+/gm, '')
    .replace(/[*_~]+/g, '')
    // Normaliza espaços
    .replace(/\s+/g, ' ')
    .trim();
}

export class SentenceSplitter {
  private buffer = '';
  private inFence = false;

  push(delta: string): string[] {
    if (!delta) return [];
    const out: string[] = [];
    this.buffer += delta;

    // Ignora conteúdo dentro de blocos ```...``` enquanto chegam por streaming.
    while (true) {
      const fenceIdx = this.buffer.indexOf('```');
      if (fenceIdx === -1) break;
      if (!this.inFence) {
        const before = this.buffer.slice(0, fenceIdx);
        this.inFence = true;
        this.buffer = this.buffer.slice(fenceIdx + 3);
        const flushed = cleanForSpeech(before);
        if (flushed) out.push(flushed);
      } else {
        this.inFence = false;
        this.buffer = this.buffer.slice(fenceIdx + 3);
      }
    }
    if (this.inFence) {
      // Evita crescer o buffer indefinidamente dentro de código longo.
      this.buffer = '';
      return out;
    }

    // Quebra em fronteira natural de frase (. ? ! \n) após pelo menos 18 chars.
    while (true) {
      const match = /([.?!;\n]+)(\s+|$)/.exec(this.buffer);
      if (!match || match.index === undefined) break;
      const cut = match.index + match[0].length;
      if (cut < 18 && !match[1].includes('\n')) break;
      const chunk = cleanForSpeech(this.buffer.slice(0, cut));
      this.buffer = this.buffer.slice(cut);
      if (chunk) out.push(chunk);
    }
    return out;
  }

  flush(): string | null {
    if (this.inFence) {
      this.inFence = false;
      this.buffer = '';
      return null;
    }
    const rest = cleanForSpeech(this.buffer);
    this.buffer = '';
    return rest || null;
  }

  reset(): void {
    this.buffer = '';
    this.inFence = false;
  }
}
