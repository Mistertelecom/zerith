# Rastreamento de causa raiz

## Princípio

Bug que aparece no fundo da pilha quase nunca nasce ali. Rastreie para trás até
o gatilho original e corrija na origem; depois adicione validação nas camadas
para tornar o bug impossível.

## Processo

1. **Observe o sintoma**: onde o erro aparece, com qual valor.
2. **Ache a causa imediata**: qual linha produz o erro?
3. **Pergunte quem chamou**: suba um nível por vez, anotando o valor recebido.
4. **Continue subindo** até a origem do valor inválido (string vazia, `None`,
   caminho errado, configuração ausente, ordem de inicialização).
5. **Corrija na origem** e adicione validação nas fronteiras.

## Quando não dá para rastrear manualmente

Instrumente antes da operação perigosa:

```text
[DEBUG] operacao=<nome> valor=<...> cwd=<...> env=<...>
```

Use stderr (não um logger que pode ser suprimido), rode uma vez e leia a pilha.
Se um teste específico polui o ambiente, rode os testes um a um até o primeiro
que falha.

## Regra

NUNCA corrija apenas onde o erro aparece. Se não consegue subir mais, diga isso
e peça acesso/evidência — não chute.
