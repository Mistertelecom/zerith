---
name: writing-plans
description: >
  Use when you have a spec or a multi-step task, before touching code, to write an
  implementation plan with exact files, tests and verification. Use antes de implementar
  uma tarefa com 3+ passos, quando houver requisitos ou spec. Triggers: plano, planejar,
  implementar feature, refatorar, tarefa grande, writing plans.
license: MIT
metadata:
  source: obra/superpowers
---

# Escrever planos de implementação

## Princípio

O plano é para alguém que nunca viu este código nem esta spec. Essa pessoa escreve
código idiomático, mas não sabe o que você decidiu: quais arquivos, nomes,
assinaturas, valores e testes. Documente essas decisões. Tarefas pequenas, TDD,
YAGNI, DRY, commits frequentes.

**Anuncie no início:** "Vou usar a skill `writing-plans` para montar o plano."

**Onde salvar:** `docs/plans/AAAA-MM-DD-<nome-da-feature>.md` (preferência do
usuário manda).

## Antes das tarefas

- **Escopo:** se a spec cobre subsistemas independentes, proponha um plano por
  subsistema, cada um entregando software testável.
- **Estrutura de arquivos:** liste o que será criado/modificado e a
  responsabilidade de cada um. Prefira arquivos focados. Em código existente,
  siga o padrão do projeto.
- **Tamanho da tarefa:** a menor unidade com ciclo de teste próprio e que um
  revisor consiga aprovar/rejeitar isoladamente. Setup, config e documentação
  entram na tarefa cujo resultado precisa deles.

## Cabeçalho obrigatório

```markdown
# <Feature> — Plano de implementação

**Objetivo:** uma frase
**Arquitetura:** 2–3 frases
**Stack:** tecnologias principais
**Spec:** caminho do documento que este plano implementa
**Restrições globais:** versões, dependências, nomes, plataformas (valores exatos)
**Foco de revisão:** 5 entradas/condições mais prováveis de quebrar, e o
comportamento esperado de cada uma
```

## Estrutura de cada tarefa

```markdown
### Tarefa N: <componente>

**Arquivos:**
- Criar: `caminho/exato`
- Modificar: `caminho/exato:linha`
- Teste: `caminho/exato`

**Interfaces:**
- Consome: assinaturas exatas das tarefas anteriores
- Produz: nomes/tipos exatos que as próximas usam

- [ ] Passo 1: escrever o teste que falha (código do teste, com valores da spec)
- [ ] Passo 2: rodar e ver falhar pelo motivo certo (comando + saída esperada)
- [ ] Passo 3: implementar a assinatura exata no arquivo exato
- [ ] Passo 4: rodar e ver passar
- [ ] Passo 5: commit
```

Cada passo deve permitir **uma** ação razoável. Um passo que não decide nada
("tratar casos de borda", "adicionar validação apropriada") é um buraco. Um passo
que reproduz o corpo inteiro do código é transcrição; prefira assinatura + teste.

## Auto-revisão do plano (você mesmo)

1. **Cobertura da spec:** cada requisito tem tarefa? Liste lacunas.
2. **Passos:** cada um é inequívoco e não carrega mais que uma ação?
3. **Consistência de tipos:** nomes/assinaturas das tarefas posteriores batem
   com as anteriores?
4. **Foco de revisão:** cada risco listado tem teste na tarefa dona do código?
5. **Proporção:** se o plano é muito maior que a spec, ele virou código.

Corrija inline e siga.

## Entrega

Salve o plano, mostre o caminho e peça revisão antes de implementar. Depois
escolha a execução:

- **Subagentes:** um `agent` implementa cada tarefa e outro revisa antes da
  próxima (mais rigoroso, custa contexto).
- **Nativo:** você implementa tudo nesta sessão e faz uma revisão final com
  `agent` (mais barato).

Recomende uma das duas explicando em uma frase o porquê.

---

Adaptado de `obra/superpowers` (MIT, Copyright (c) 2025 Jesse Vincent).
