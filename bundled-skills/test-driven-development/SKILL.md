---
name: test-driven-development
description: >
  Use when implementing any feature or bugfix, before writing implementation code.
  Use ao implementar feature, corrigir bug ou mudar comportamento, antes do código.
  Triggers: TDD, teste primeiro, escrever teste, red green refactor, bugfix.
license: MIT
metadata:
  source: obra/superpowers
---

# Test-Driven Development (TDD)

## Regra de ferro

```
NENHUM CÓDIGO DE PRODUÇÃO SEM UM TESTE QUE FALHA ANTES
```

Escreveu código antes do teste? Apague e comece de novo. Não guarde "como
referência", não "adapte" enquanto escreve o teste. Apagar é apagar.

## Ciclo RED → GREEN → REFACTOR

### RED — escreva o teste que falha

Um comportamento, nome claro, código real (mock só se inevitável). Ex.: "retry
tenta 3 vezes e devolve sucesso".

### Verifique o RED — obrigatório

Rode o teste e confirme:

- falha (não erro de sintaxe/typo);
- falha pelo motivo esperado (a funcionalidade não existe);
- a mensagem é a esperada.

Se passou de primeira, você está testando comportamento existente: corrija o
teste. Se deu erro, corrija o erro e rode até falhar corretamente.

### GREEN — código mínimo

O mínimo para passar. Sem features extras, sem generalizar, sem refatorar outro
código. Se 200 linhas viram 50, simplifique.

### Verifique o GREEN — obrigatório

Rode o teste e depois **a suíte do projeto** (não só o seu arquivo). Confirme:
teste passa, outros continuam passando, saída limpa. Falha em outro teste? Corrija
agora; se for falha pré-existente, diga o nome no relatório.

### REFACTOR

Só depois do verde: remove duplicação, melhora nomes, extrai helpers. Mantenha
tudo verde. Não adicione comportamento.

## Racionalizações comuns (todas erradas)

| Desculpa | Realidade |
|---|---|
| "É simples demais para testar" | Código simples quebra. Teste leva 30 s. |
| "Testo depois" | Teste escrito depois passa de primeira e não prova nada. |
| "Já testei manualmente" | Manual não cobre casos, não reexecuta e não documenta. |
| "Apagar X horas é desperdício" | O tempo já foi gasto; escolha entre reescrever com confiança ou manter código não confiável. |
| "Deixo como referência" | Você vai adaptar. Isso é testar depois. |

## Checklist antes de concluir

- [ ] Toda função nova tem teste
- [ ] Vi cada teste falhar antes de implementar
- [ ] A falha era a esperada
- [ ] Escrevi o mínimo para passar
- [ ] A suíte inteira passa
- [ ] Saída limpa (sem erro/aviso)
- [ ] Casos de borda e erro cobertos

Não marcou tudo? Você pulou TDD. Comece de novo.

## Bug

Bug encontrado? Escreva o teste que reproduz, veja falhar, corrija, veja passar.
Reverta a correção e confirme que o teste falha de novo (prova que ele pega o
bug), restaure. Nunca corrija bug sem teste.

---

Adaptado de `obra/superpowers` (MIT, Copyright (c) 2025 Jesse Vincent).
