---
name: thinking-scientific-method
description: >
  When a symptom has several plausible causes, rank falsifiable hypotheses and run
  the cheapest discriminating observation first. Use quando um bug, incidente ou
  anomalia tem mais de uma causa possível. Triggers: causa, hipótese, diagnóstico,
  por que, intermittent, sometimes, só acontece.
license: MIT
metadata:
  source: tjboudreaux/cc-thinking-skills
---

# Método científico (diferencial de hipóteses)

Quando um sintoma pode vir de vários lugares, enumere hipóteses falsificáveis e
gaste a observação mais barata que melhor separa as concorrentes. Depois de cada
observação, mantenha só as que ainda cabem nos fatos; entre as sobreviventes,
prefira a que tem menos suposições não sustentadas.

## Quando usar

- Bug/incidente/anomalia com mais de uma causa plausível.
- Você pode observar código, logs, diffs, traces, testes, config ou dados agora.
- Precisa localizar arquivo/função/config/invariante antes de corrigir.
- Explicações rivais cabem nos mesmos fatos e você precisa de um teste que
  discrimine.

## Quando NÃO usar

- A causa já está óbvia por um stack, teste ou diff — corrija direto.
- Só existe uma hipótese plausível — teste, não invente rivais.
- Ainda não há como observar — obtenha acesso; não especule.
- O defeito já está localizado e você precisa de profundidade sistêmica — use
  `thinking-five-whys-plus` (se instalada) ou `systematic-debugging`.
- Experimento de semanas, A/B de produto ou política — isto é para checagem
  imediata pelo agente.

## Procedimento

1. **Sintoma preciso:** comportamento, escopo, quando, ambiente. Separe
   observação de interpretação.
2. **2–5 hipóteses concorrentes:** nomeie arquivo, função, config, entrada ou
   invariante. Nada de "problema no backend".
3. **Falsificador e observação barata para cada uma, antes de olhar:** o que
   derruba a hipótese e qual leitura/teste/log responde agora.
4. **Ordene por discriminação × custo:** rode a checagem mais barata que separa
   as primeiras colocadas, não a favorita.
5. **Atualize depois de cada observação:** descarte falsificadas. Entre as que
   restam, prefira a de menos suposições independentes. Parsimônia só desempata
   depois do ajuste aos fatos; nunca salva hipótese que a evidência contradiz.
6. **Localize e pare:** quando uma hipótese tem evidência direta e as rivais
   importantes estão descartadas, nomeie o arquivo/função/config e a evidência.

## Saída

```text
Sintoma: <...>
Hipóteses:
  H1: <causa> | plausível porque | observação | falsificada se
  H2: ...
Ordem dos testes: <checagens mais baratas primeiro>
Resultados: <o que cada uma mostrou>
Sobreviventes: <...>
Falha localizada: <arquivo/função + evidência>
Descartadas: <...>
```

## Verificação

Falsifique a conclusão se continuou com menos de duas hipóteses sérias, se não
declarou falsificador antes, se pulou uma checagem mais barata ou se manteve a
história "mais simples" depois que a evidência a contradisse. Pare quando a falha
está localizada e as alternativas relevantes foram descartadas.

---

Adaptado de `tjboudreaux/cc-thinking-skills` (MIT, Copyright (c) 2025 TJ Boudreaux).
