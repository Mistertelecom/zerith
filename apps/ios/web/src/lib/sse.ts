/**
 * Parser incremental de Server-Sent Events (formato do gateway Zerith):
 *   id: <seq>\nevent: <type>\ndata: <json>\n\n
 * Heartbeats são comentários (`: ping`) e são ignorados. Aceita CRLF/LF/CR,
 * múltiplas linhas `data:` e campos sem espaço após os dois-pontos.
 */

export interface RawSSEEvent {
  id?: string;
  event?: string;
  data: string;
}

export interface SSEParser {
  feed(chunk: string): void;
  /** Processa o que restou no buffer (fim de stream). */
  flush(): void;
}

export function createSSEParser(onEvent: (event: RawSSEEvent) => void): SSEParser {
  let buffer = '';
  let eventName = '';
  let dataLines: string[] = [];
  let lastId: string | undefined;
  let hasData = false;

  const dispatch = () => {
    if (!hasData) {
      // bloco sem data: apenas reseta os campos de evento
      eventName = '';
      dataLines = [];
      return;
    }
    const evt: RawSSEEvent = { data: dataLines.join('\n') };
    if (eventName) evt.event = eventName;
    if (lastId !== undefined) evt.id = lastId;
    eventName = '';
    dataLines = [];
    hasData = false;
    onEvent(evt);
  };

  const processLine = (line: string) => {
    if (line === '') {
      dispatch();
      return;
    }
    if (line.startsWith(':')) return; // heartbeat/comentário
    const colon = line.indexOf(':');
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? '' : line.slice(colon + 1);
    if (value.startsWith(' ')) value = value.slice(1);
    switch (field) {
      case 'event':
        eventName = value;
        break;
      case 'data':
        dataLines.push(value);
        hasData = true;
        break;
      case 'id':
        // id vazio é ignorado; id com NUL é inválido
        if (!value.includes('\u0000')) lastId = value;
        break;
      case 'retry':
        break;
      default:
        break;
    }
  };

  const drain = (final: boolean) => {
    let idx: number;
    while (true) {
      // procura o próximo \r\n, \n ou \r
      let cr = buffer.indexOf('\r');
      let lf = buffer.indexOf('\n');
      let cut = -1;
      let skip = 1;
      if (cr !== -1 && (lf === -1 || cr < lf)) {
        cut = cr;
        if (cr + 1 < buffer.length && buffer[cr + 1] === '\n') skip = 2;
        else if (cr + 1 >= buffer.length && !final) return; // espera saber se é \r\n
      } else if (lf !== -1) {
        cut = lf;
      }
      if (cut === -1) break;
      const line = buffer.slice(0, cut);
      buffer = buffer.slice(cut + skip);
      processLine(line);
      idx = cut;
      void idx;
    }
    if (final) {
      if (buffer.length > 0) {
        processLine(buffer);
        buffer = '';
      }
      dispatch();
    }
  };

  return {
    feed(chunk: string) {
      if (!chunk) return;
      buffer += chunk;
      drain(false);
    },
    flush() {
      drain(true);
    },
  };
}
