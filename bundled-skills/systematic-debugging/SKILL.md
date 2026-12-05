---
name: systematic-debugging
description: >
  Use when any bug, failing test, or unexpected behavior appears, before proposing a fix.
  Use quando houver bug, falha de teste, erro ou comportamento inesperado, antes de propor
  qualquer correção. Triggers: bug, falha, erro, não funciona, quebrou, teste falhando,
  regressão, crash, debug, investigar causa.
license: MIT
metadata:
  source: obra/superpowers
---

# Depuração sistemática

## Regra de ferro

```
NENHUMA CORREÇÃO SEM INVESTIGAR A CAUSA RAIZ ANTES
```

Se a Fase 1 não terminou, você não pode propor correção. Corrigir sintoma é falha,
mesmo que o sintoma suma.

## Quando usar

Para QUALQUER problema técnico: teste falhando, bug em produção, comportamento
inesperado, performance, build, integração. Use **especialmente** quando:

- parece óbvio e "é só uma linha";
- você já tentou várias correções;
- a correção anterior não resolveu;
- você não entende completamente o problema;
- há pressa (pressa é o que produz o retrabalho).

## Fase 1 — Investigar a causa raiz

Antes de QUALQUER correção:

1. **Leia o erro por inteiro.** Stack trace, linha, arquivo, código de saída.
   Não pule avisos: muitas vezes a resposta está neles.
2. **Reproduza de forma confiável.** Passos exatos, sempre? Se não reproduz,
   colete mais dados em vez de adivinhar.
3. **Verifique o que mudou.** `git status`, `git diff`, últimos commits,
   dependências, configuração, ambiente.
4. **Em sistemas com várias camadas, instrumente as fronteiras.** Para cada
   componente, registre o que entra e o que sai; rode uma vez para ver ONDE quebra
   e só então investigue aquele componente.
5. **Rastreie o fluxo de dados.** Onde o valor inválido nasce? Quem o passa?
   Suba a cadeia até a origem. Corrija na origem, não no sintoma.

## Fase 2 — Analisar o padrão

1. Encontre um exemplo que funciona no mesmo código.
2. Compare com a referência por completo; não "adapte de memória".
3. Liste TODAS as diferenças, inclusive as que parecem irrelevantes.
4. Entenda dependências, configuração e suposições.

## Fase 3 — Hipótese e teste

1. **Uma hipótese por vez**, escrita: "acho que X é a causa porque Y".
2. Faça a **menor mudança possível** que testa a hipótese.
3. Se funcionou, vá para a Fase 4. Se não, formule OUTRA hipótese. Não empilhe
   correções.
4. Se não sabe, diga "não entendo X" e colete evidência. Não finja certeza.

## Fase 4 — Implementar

1. **Crie um teste que reproduz o bug** (falhando) antes da correção. Se não for
   possível automatizar, use um script mínimo.
2. Implemente **uma** correção na causa raiz. Sem "já que estou aqui".
3. Verifique: o teste passa? os outros passam? o sintoma original sumiu? Use a
   skill `verification-before-completion`.
4. Se a correção não funcionou, volte à Fase 1.

## Depois de 3 tentativas: questione a arquitetura

Se cada correção revela um problema novo em outro lugar, se exige refatoração
grande ou cria sintomas em cadeia, o problema é de arquitetura, não de hipótese.
Pare de tentar a quarta correção: explique o padrão ao usuário e proponha a
mudança estrutural.

## Sinais de que você está errado (pare)

- "Correção rápida agora, investigo depois"
- "Vou tentar mudar X para ver se resolve"
- "Provavelmente é X, deixa eu corrigir"
- "Não entendo direito, mas pode funcionar"
- Propor solução antes de rastrear o fluxo de dados
- "Mais uma tentativa" depois de 2 falhas
- Cada correção revela um problema diferente

Todos significam: **volte à Fase 1**.

## Referência

- `root-cause-tracing.md` nesta pasta: rastreamento para trás na pilha.

---

Adaptado de `obra/superpowers` (MIT, Copyright (c) 2025 Jesse Vincent).
