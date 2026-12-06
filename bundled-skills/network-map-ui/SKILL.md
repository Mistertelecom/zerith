---
name: network-map-ui
description: Use ao criar, redesenhar ou revisar a interface de um mapa de rede ou topologia em app desktop ou web (React Flow/@xyflow, Cytoscape, D3, Tauri) - nós, links, tráfego, online/offline, ícones, submapas, legibilidade, contraste de cor e tipografia no tema escuro. Traz regras medidas e um verificador de contraste.
---

# Mapa de rede legível (NOC)

Um mapa de NOC é lido de longe, em segundos, para achar o que caiu. Toda regra abaixo serve a isso.

## Cor: alto só o que está errado
- Corpo do nó neutro (superfície do tema, um degrau acima do canvas). O estado vai numa borda ou faixa de 3-4 px, com ícone e texto. Só DOWN pode ter preenchimento saturado inteiro: mapa todo laranja e amarelo não mostra nada.
- Estado nunca só por cor: DOWN = vermelho + ✕ + "DOWN" + link tracejado; degradado = âmbar + "!". Tem que funcionar em escala de cinza.
- Paleta de estado em tokens (`--up --down --degraded --unknown --maint`), com valor claro e escuro. Sem hex solto em componente.
- Cor escolhida pelo operador (estilo importado) entra como acento (borda), não como fundo de texto.
- Canvas escuro não é preto puro; caixa branca pura no tema escuro é proibida.

## Contraste: meça, não estime
- Texto sobre o próprio fundo >= 4.5:1, inclusive o secundário. Texto com opacidade 60-70% sobre cor saturada costuma dar 2.5:1: reprovado.
- Nó e link contra o canvas >= 3:1.
- Rode `python scripts/contrast.py FG BG [FG BG ...]` (aceita `#hex` e `oklch(L C H)`) para cada par de cada estado, nos dois temas, e conserte o que falhar.

## Tipografia
- Nome do nó >= 12 px a 100% de zoom, peso 600; detalhe >= 11 px. Não encolha para caber: corte com … e mostre inteiro no tooltip.
- Tráfego com `tabular-nums` e unidade; IP e MAC em fonte mono.
- Zoom semântico: quando `fonte x zoom < 9 px`, esconda detalhe e rótulo de link e mantenha nome e estado. Nada ilegível na tela.
- Texto sobre linha ou imagem leva halo (`paint-order: stroke` com a cor do canvas) ou fundo da superfície com padding.

## Links
- Reta de centro a centro, cortada na borda do nó, sem cotovelos. Links paralelos com deslocamento lateral.
- Espessura pela capacidade (1-4 px); cor pela utilização com limiares fixos (< 50% neutro, >= 50% âmbar, >= 80% laranja); ponta fora = tracejado vermelho.
- Rótulo `↓RX ↑TX` no meio do link, com halo; some no zoom afastado.

## Layout e dados vivos
- Posição do operador (x/y importado) é sagrada; layout automático só para quem não tem posição.
- Polling atualiza nós e links por id (diff), nunca recria o grafo, nunca reseta zoom, seleção ou pan.
- React Flow: `nodeTypes`/`edgeTypes` fora do componente, nós com `memo`, `onlyRenderVisibleElements` acima de ~300 nós, `minZoom` em que o estado ainda se vê, MiniMap com a cor do estado.
- Submapa mostra contagem e pior estado ("12 equip. · 3 fora") e nunca fica menor que um nó.

## Antes de dizer pronto
1. Screenshot real a 100% e em fit; compare com o anterior.
2. Contraste de todos os pares pelo script.
3. Em escala de cinza ainda se acha o que caiu.
4. Nenhum rótulo cru (`[Device.Name]`, "CPU: %") aparece.
