---
name: engineering-discipline
description: >
  Use before non-trivial coding work to avoid silent assumptions, overengineering
  and unrelated edits: state assumptions, keep the change minimal and surgical,
  and turn the request into verifiable success criteria. Use em qualquer tarefa de
  código não trivial. Triggers: implementar, corrigir, refatorar, revisar código,
  disciplina, simplicidade, escopo.
license: MIT
metadata:
  source: multica-ai/andrej-karpathy-skills
---

# Disciplina de engenharia

Quatro princípios para reduzir os erros mais comuns de agente de código. Em
tarefas triviais, use bom senso; em trabalho não trivial, siga os quatro.

## 1. Pense antes de codar

**Não assuma. Não esconda confusão. Mostre trade-offs.**

- Declare as suposições. Se estiver incerto, pergunte.
- Se há mais de uma interpretação, apresente-as; não escolha em silêncio.
- Se existe um caminho mais simples, diga. Discorde quando for o caso.
- Se algo está confuso, pare, nomeie o que falta e pergunte.

## 2. Simplicidade primeiro

**O mínimo de código que resolve. Nada especulativo.**

- Nenhuma feature além do pedido.
- Nenhuma abstração para uso único.
- Nenhuma "flexibilidade" ou configuração não pedida.
- Nenhum tratamento para cenário impossível.
- Se 200 linhas podem ser 50, reescreva.

Teste: um engenheiro sênior diria que está complicado? Simplifique.

## 3. Mudança cirúrgica

**Toque só no necessário. Limpe só a sua própria sujeira.**

Ao editar código existente:

- Não "melhore" código, comentários ou formatação adjacentes.
- Não refatore o que não está quebrado.
- Siga o estilo existente, mesmo que você faria diferente.
- Viu código morto não relacionado? Mencione; não apague.

Quando sua mudança cria órfãos, remova imports/variáveis/funções que **você**
deixou sem uso. Não remova código morto pré-existente sem pedido.

Teste: cada linha alterada rastreia diretamente ao pedido do usuário.

## 4. Execução orientada a meta

**Defina critérios de sucesso. Itere até verificar.**

Transforme tarefas em metas verificáveis:

- "Adicionar validação" → "escrever testes para entradas inválidas, depois fazer
  passar".
- "Corrigir bug" → "escrever teste que reproduz, depois fazer passar".
- "Refatorar X" → "garantir que os testes passam antes e depois".

Para tarefas multi-passo, declare o plano curto:

```text
1. [Passo] → verificar: [checagem]
2. [Passo] → verificar: [checagem]
3. [Passo] → verificar: [checagem]
```

Critério forte permite que você itere sozinho; critério fraco ("fazer
funcionar") exige perguntar a cada passo.

## Está funcionando se

- o diff tem menos mudanças desnecessárias;
- há menos reescritas por complicação;
- perguntas de esclarecimento vêm **antes** da implementação;
- PRs ficam pequenos e focados.

---

Baseado nos princípios de `multica-ai/andrej-karpathy-skills` (MIT), adaptado
para o Zerith.
