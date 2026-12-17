/** Erro tipado do gateway/cliente. `code` é sempre snake_case do contrato. */
export class GatewayError extends Error {
  readonly code: string;
  readonly status: number;
  readonly activeTurnId?: string;
  readonly retryAfterMs?: number;

  constructor(
    code: string,
    message: string,
    status = 0,
    extra?: { activeTurnId?: string; retryAfterMs?: number },
  ) {
    super(message);
    this.name = 'GatewayError';
    this.code = code;
    this.status = status;
    this.activeTurnId = extra?.activeTurnId;
    this.retryAfterMs = extra?.retryAfterMs;
  }
}

export function isGatewayError(err: unknown): err is GatewayError {
  return err instanceof GatewayError;
}

/** Códigos conhecidos do contrato (mais alguns de transporte do cliente). */
export const ERROR_CODES = {
  agentOffline: 'agent_offline',
  pairInvalid: 'pair_invalid',
  pairExpired: 'pair_expired',
  rateLimited: 'rate_limited',
  turnInProgress: 'turn_in_progress',
  streamNotFound: 'stream_not_found',
  notFound: 'not_found',
  badRequest: 'bad_request',
  gatewayUnavailable: 'gateway_unavailable',
  agentTimeout: 'agent_timeout',
  unauthorized: 'unauthorized',
  network: 'network_error',
  timeout: 'timeout',
  badResponse: 'bad_response',
  aborted: 'aborted',
} as const;

/** Mensagem amigável em pt-BR para qualquer falha (erro de rede, gateway, etc.). */
export function friendlyError(err: unknown, context: 'home' | 'chat' | 'pair' | 'general' | 'send' = 'general'): string {
  if (!isGatewayError(err)) {
    if (err instanceof Error && err.name === 'AbortError') return 'A operação foi cancelada.';
    return 'Algo deu errado por aqui. Tente novamente em instantes.';
  }
  switch (err.code) {
    case 'agent_offline':
      return context === 'pair'
        ? 'O PC está offline agora. Verifique se o `zerith mobile serve` está rodando e tente de novo.'
        : 'Seu computador está offline. Verifique se o Zerith está aberto no PC e tente novamente.';
    case 'agent_timeout':
      return 'O PC demorou demais para responder. Ele pode estar ocupado — tente novamente.';
    case 'gateway_unavailable':
      return 'O gateway está indisponível neste momento. Tente novamente em instantes.';
    case 'network_error':
      return context === 'pair'
        ? 'Não foi possível alcançar o gateway. Confira a URL e sua conexão.'
        : 'Não foi possível falar com o gateway. Verifique sua conexão com a internet.';
    case 'timeout':
      return 'A conexão demorou demais para responder. Tente novamente.';
    case 'unauthorized':
      return 'Sua sessão expirou. Pareie este iPhone novamente para continuar.';
    case 'pair_invalid':
      return 'Código inválido ou já utilizado. Gere um novo código no PC com `zerith mobile pair`.';
    case 'pair_expired':
      return 'Este código expirou. Códigos valem por 5 minutos — gere um novo no PC.';
    case 'rate_limited':
      return 'Muitas tentativas seguidas. Aguarde um minuto e tente novamente.';
    case 'turn_in_progress':
      return 'O Zerith ainda está respondendo nesta conversa. Aguarde ou interrompa o turno.';
    case 'stream_not_found':
      return 'O acompanhamento do turno expirou. Recarregue a conversa para ver o resultado.';
    case 'not_found':
      return context === 'chat'
        ? 'Esta conversa não foi encontrada. Ela pode ter sido excluída no PC.'
        : 'Não encontramos o que você procurava.';
    case 'bad_request':
      return err.message || 'Os dados enviados não foram aceitos. Confira e tente novamente.';
    case 'bad_response':
      return 'O gateway respondeu em um formato inesperado. Verifique se a URL aponta para o Zerith.';
    default:
      return err.message || 'Algo deu errado por aqui. Tente novamente em instantes.';
  }
}

/** Rótulo curto para o status do stream. */
export function streamStatusLabel(status: import('./types').StreamStatus): string | null {
  switch (status) {
    case 'connecting':
      return 'Conectando ao turno…';
    case 'reconnecting':
      return 'Reconectando…';
    case 'fallback':
      return 'Recuperando o andamento do turno…';
    default:
      return null;
  }
}
