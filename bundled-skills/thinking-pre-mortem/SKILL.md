---
name: thinking-pre-mortem
description: >
  Before committing to a plan, release or risky change, assume it already failed and
  reason backward into concrete causes; turn them into mitigations and verification
  gates. Use antes de deploy, migração, mudança de risco ou plano importante.
  Triggers: pré-mortem, risco, deploy, migração, rollback, o que pode dar errado.
license: MIT
metadata:
  source: tjboudreaux/cc-thinking-skills
---

# Pré-mortem

**Regra:** retrospectiva prospectiva vence "o que pode dar errado?". Assuma que o
plano JÁ falhou (no passado), gere caminhos concretos de falha, inverta cada um em
requisito de prevenção verificável e amarre os principais a mudanças no plano.

## Quando usar

- Antes de kickoff, compromisso técnico grande, sprint de risco, launch ou release.
- Depois que o plano parece sólido, mas antes de executar.
- Quando a decisão é cara de reverter e os riscos ainda são implícitos.

## Quando NÃO usar

- Trabalho pequeno, local e barato de reverter — pule a cerimônia.
- No meio de um incidente com pressa — aja agora; pré-mortem é antes de executar.
- Você só emitiria riscos genéricos ("escopo", "requisitos") que não se amarram
  a este plano.
- Os riscos já estão cobertos por portões vivos (CI, canário, rollback, alertas).
- O risco já está num registro maduro com dono e checagem.

## Procedimento

1. **Enquadre a falha no passado:** "É [data depois do prazo]. O plano falhou:
   [rollback / perda de dados / sem adoção / SLA quebrado]."
2. **Gere motivos antes de filtrar:** técnico, processo, suposições, dependências
   externas, pessoas. Segunda passada obrigatória: "o que este plano mais precisou
   que fosse verdade e não era?".
3. **Priorize:** agrupe por tema, pontue probabilidade × impacto, mantenha os
   3–5 riscos concretos (descarte os genéricos).
4. **Análise reversa:** para cada risco, (a) reafirme o desfecho em passado,
   (b) liste condições necessárias para ele acontecer, (c) inverta cada condição
   em requisito de prevenção verificável, (d) defina dono, ponto de checagem e
   portão de release.
5. **Mitigue e atualize o plano:** anexe passos, spikes/contingência e os
   requisitos de prevenção como portões explícitos. Pré-mortem sem mudança no
   plano está incompleto.
6. **Pare** quando cada risco principal tem mitigação/portão amarrado, ou quando
   os novos motivos são só repetição genérica.

## Saída

1. Cenário de falha (passado, com data e desfecho).
2. Motivos (lista sem filtro) e top 3–5 com probabilidade × impacto.
3. Caminhos reversos: condições necessárias → requisitos invertidos.
4. Mitigações: dono, checagem, portão por risco.
5. Deltas no plano: tarefas, spikes, contingências e portões adicionados.

## Verificação

Se não consegue enunciar um caminho específico deste plano em passado com
condições necessárias, pare: é teatro. Se a "mitigação" não tem ponto de
checagem, não está pronta. Não deixe risco abstrato como "mitigar depois".

---

Adaptado de `tjboudreaux/cc-thinking-skills` (MIT, Copyright (c) 2025 TJ Boudreaux).
