/** Dados fictícios da Biblioteca e das informações da conversa (modo demo). */
import type { RoutineInfo, SessionInsights, SessionSummary, SkillDetailInfo } from './types';

export function demoRoutines(now: number): RoutineInfo[] {
  return [
    {
      name: 'olt-ont-autorizar',
      description: 'Autoriza uma ONT pendente e confere sinal, tráfego e PPPoE',
      params: [
        { name: 'olt', optional: false },
        { name: 'serial', optional: true },
        { name: 'aplicar', optional: true },
      ],
      code: '# zerith-routine: Autoriza uma ONT pendente\nimport zerith\n...',
      updatedAt: now - 3_600_000,
    },
    {
      name: 'olt-ont-sinal',
      description: 'Sinal e estado de uma ONT',
      params: [
        { name: 'olt', optional: false },
        { name: 'serial', optional: false },
      ],
      code: '# zerith-routine: Sinal e estado de uma ONT\n...',
      updatedAt: now - 86_400_000,
    },
    {
      name: 'backup-bordas',
      description: 'Backup das bordas e aviso do que mudou',
      params: [{ name: 'cliente', optional: true }],
      code: '# zerith-routine: Backup das bordas\n...',
      updatedAt: now - 3 * 86_400_000,
    },
  ];
}

export function demoSkills(): SkillDetailInfo[] {
  const skill = (name: string, description: string, source: string, enabled = true): SkillDetailInfo => ({
    name,
    description,
    source,
    enabled,
    body: `## Quando usar\n\n- Pedidos parecidos com o título.\n\n\`\`\`bash\nshow version\n\`\`\``,
  });
  return [
    skill('diagnostico-bgp', 'Diagnóstico de sessões BGP antes de qualquer mudança', 'agent'),
    skill('frontend-design', 'Direção visual e acabamento de telas', 'bundled:frontend-design'),
    skill('mudanca-segura', 'Backup, aplicação e conferência de mudanças em rede', 'plugin'),
    skill('relatorio-noc', 'Relatório de plantão a partir dos alertas', 'user', false),
  ];
}

export function demoInsights(session: SessionSummary): SessionInsights {
  return {
    session,
    usage: {
      promptTokens: 412_300,
      completionTokens: 9_840,
      cacheReadTokens: 371_000,
      cacheWriteTokens: 0,
      savedTokens: 18_200,
      requests: 14,
    },
    context: { used: 84_000, window: 200_000 },
    cost: { billed: 0, subscription: 0.42 },
  };
}
