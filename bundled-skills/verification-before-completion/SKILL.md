---
name: verification-before-completion
description: >
  Use when about to claim work is complete, fixed, or passing, before committing or
  opening a PR. Use antes de dizer que terminou, que corrigiu ou que os testes passam,
  e antes de commit/PR. Triggers: pronto, concluído, corrigido, testes passam, finalizado,
  verification, done.
license: MIT
metadata:
  source: obra/superpowers
---

# Verificação antes de concluir

## Regra de ferro

```
NENHUMA AFIRMAÇÃO DE CONCLUSÃO SEM EVIDÊNCIA FRESCA DE VERIFICAÇÃO
```

Se você não rodou o comando de verificação **nesta mensagem**, não pode dizer que
passa.

## O portão

Antes de afirmar qualquer status:

1. **IDENTIFIQUE** qual comando prova a afirmação.
2. **RODE** o comando completo, agora.
3. **LEIA** a saída inteira; confira código de saída e contagem de falhas.
4. **VERIFIQUE** se a saída confirma a afirmação.
   - Não? Diga o estado real com a evidência.
   - Sim? Faça a afirmação **com** a evidência.
5. Só então conclua.

Pular um passo é mentir, não verificar.

## O que cada afirmação exige

| Afirmação | Precisa de | Não basta |
|---|---|---|
| Testes passam | saída do comando: 0 falhas | execução anterior, "deve passar" |
| Lint limpo | saída do linter: 0 erros | checagem parcial |
| Build funciona | build com exit 0 | lint passando |
| Bug corrigido | teste do sintoma original passando | código mudou, "deve ter resolvido" |
| Requisito atendido | checklist linha a linha | testes passando |
| Subagente concluiu | diff/arquivos verificados por você | relatório do subagente |

## Sinais de que você está errado (pare)

- "deve", "provavelmente", "parece que"
- comemorar antes de ver a saída ("Perfeito!", "Pronto!")
- commitar/abrir PR sem rodar
- confiar no "success" de um subagente
- verificação parcial achando que basta
- "só desta vez"

## Padrões

```text
✅ [roda o comando] [vê 34/34] "Todos os testes passam."
❌ "Agora deve passar." / "Parece correto."
```

Para bug: escreva o teste, veja falhar, corrija, veja passar; reverta a correção
e confirme que o teste volta a falhar (prova que ele testa o bug), restaure.

Para requisitos: releia o pedido, monte o checklist, verifique item por item e
relate o que ficou de fora.

---

Adaptado de `obra/superpowers` (MIT, Copyright (c) 2025 Jesse Vincent).
