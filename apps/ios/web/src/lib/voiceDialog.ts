/**
 * What a spoken sentence means while the Zerith is already working. Pure, so
 * the rules run in tests. Without it every sentence cancelled the task.
 */

export type SpokenIntent = 'cancel' | 'status' | 'other';

function plain(text: string): string {
  return text
    .toLowerCase()
    .normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '')
    .replace(/[^a-z0-9 ]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
}

const CALL = '(?:(?:ei|oi|ola|ok|o) )?(?:zerith|zerite|zeri|ze) ';
const OBJECT = '(?: (?:isso|isto|tudo|ai|agora|ja|por favor|a tarefa|essa tarefa|o que (?:esta|ta) fazendo))*';
const CANCEL_RE = new RegExp(
  `^(?:${CALL})?(?:pode )?(?:para|pare|parar|cancela|cancele|cancelar|aborta|aborte|abortar|esquece|esqueca|deixa pra la)${OBJECT}$`,
);
const STATUS_RE = new RegExp(
  `^(?:${CALL})?(?:e ai|e entao|como (?:esta|ta|vai|anda)(?: (?:isso|ai|indo|a tarefa|o andamento))*|(?:ja )?(?:terminou|acabou|conseguiu|deu certo)(?: (?:ai|isso))?|(?:o )?que (?:voce )?(?:esta|ta) fazendo(?: (?:ai|agora))?|(?:qual (?:o|e o) )?(?:status|andamento)|falta muito|ta (?:ai|vivo))$`,
);

/** Only whole sentences count: "para a OLT do centro" is not a cancellation. */
export function spokenIntent(text: string): SpokenIntent {
  const s = plain(text);
  if (CANCEL_RE.test(s)) return 'cancel';
  if (STATUS_RE.test(s)) return 'status';
  return 'other';
}

/** The questions of one pause, asked aloud one at a time and answered together. */
export class SpokenQuestions {
  private readonly answers: string[] = [];
  readonly questionId: number;
  private readonly items: Array<{ question: string; options: string[] }>;

  constructor(questionId: number, items: Array<{ question: string; options: string[] }>) {
    this.questionId = questionId;
    this.items = items;
  }

  current(): { question: string; options: string[] } | null {
    return this.items[this.answers.length] ?? null;
  }

  /** Records an answer; every answer once the last one is in, else null. */
  answer(text: string): string[] | null {
    const item = this.current();
    if (item) this.answers.push(matchOption(text, item.options));
    return this.current() ? null : [...this.answers];
  }
}

const ORDINALS: Record<string, number> = {
  primeira: 0, primeiro: 0, segunda: 1, segundo: 1, terceira: 2, terceiro: 2, quarta: 3, quarto: 3,
};

/** "a segunda" → the label of the second option; anything else goes as said. */
export function matchOption(text: string, options: string[]): string {
  const said = plain(text);
  const exact = options.filter((o) => plain(o) === said);
  if (exact.length === 1) return exact[0];
  const ordinal = said.match(/^(?:(?:a|o|e|quero|opcao) )*(primeir[ao]|segund[ao]|terceir[ao]|quart[ao])(?: opcao)?$/);
  const chosen = ordinal ? options[ORDINALS[ordinal[1]]] : undefined;
  return chosen ?? text.trim();
}

/** Reads the questions out of a `question` event. */
export function readQuestions(data: unknown): SpokenQuestions | null {
  const d = data as { id?: unknown; questions?: unknown } | null;
  if (typeof d?.id !== 'number' || !Array.isArray(d.questions)) return null;
  const items = d.questions.map((raw) => {
    const q = raw as { question?: unknown; header?: unknown; options?: unknown };
    const text = [q?.question, q?.header].find((v) => typeof v === 'string' && v.trim()) as string | undefined;
    const options = Array.isArray(q?.options)
      ? q.options.map((o: { label?: unknown }) => (typeof o?.label === 'string' ? o.label : '')).filter(Boolean)
      : [];
    return { question: text?.trim() || 'Como devo seguir?', options };
  });
  return items.length > 0 ? new SpokenQuestions(d.id, items) : null;
}
