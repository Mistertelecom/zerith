---
name: gui-engineering
description: "Use ao criar, redesenhar ou corrigir interfaces gráficas (Web: React, Vue, Svelte, HTML/CSS, Tailwind, Tauri; Desktop: Tkinter, CustomTkinter, PyQt/PySide, WPF/WinForms, Electron). Garante design intencional sem cara genérica de IA, responsividade, thread de UI livre de I/O e verificação visual real."
category: software-development
tags: gui ui ux frontend interface design web desktop react tkinter pyqt css layout visual
---

# Engenharia de Interfaces Gráficas (Web e Desktop)

## 1. Direção visual antes do código (anti-slop)
Uma tela nova (site, landing, app) só fica bonita com uma direção escolhida para **este** assunto. Se a skill `frontend-design` estiver instalada, carregue-a também.

1. **Plano curto antes do código**, escrito na resposta:
   - o assunto e quem usa;
   - 4–6 cores com hex e papel;
   - 1–2 famílias de fonte com papel;
   - o layout em ASCII;
   - **o elemento memorável**: a única coisa ousada da página, tirada do mundo do assunto. Exemplos: a quadra desenhada em SVG com as linhas reais, a foto da casa sangrando a tela, um número enorme. Todo o resto fica quieto.
2. **Confira o plano contra os vícios de página feita por IA.** Se ele cair em um destes sem o pedido mandar, refaça:
   - fundo creme com serifa de alto contraste e um só acento verde ou terracota;
   - fundo quase preto com um só acento neon;
   - tudo em cartões iguais, com o mesmo raio e a mesma sombra;
   - rótulo em CAPS espaçadas acima de cada título;
   - textos juntados com ponto no meio ("A · B · C");
   - uma palavra do título em outra cor;
   - passos numerados "1 · 2 · 3" que não são uma sequência real;
   - `system-ui` como única fonte;
   - **cores de framework**: o azul do Tailwind (`#2563eb`, `#1d4ed8`, `#3b82f6`), o índigo e o violeta (`#6366f1`, `#8b5cf6`), os cinzas-azulados de "slate" (`#f1f5f9`, `#f2f5f8`, `#0f172a`, `#0d1722`) e o verde e o vermelho puros de alerta como cores da marca. São o sinal mais forte de "feito por IA";
   - **botão de framework**: retângulo azul com cantos de 8–12 px e texto branco em negrito, e chips de borda fina iguais ao botão.
3. **Fotos reais e fontes com personalidade fazem a maior diferença.** Uma página de produto ou de lugar (casa, quadra, restaurante, loja) sem foto parece um app genérico. Quando a rede e o projeto permitem:
   - **Fotos:** baixe de 4 a 8 fotos reais do assunto para `assets/img/`. Use Unsplash (`https://images.unsplash.com/photo-<id>?w=1600&q=80&auto=format&fit=crop`) ou Pexels, com `curl -fL` ou `urllib`, e confira que o código HTTP é 200 e que o arquivo tem mais de 20 KB.
   - **Olhe cada foto** com `view_image` antes de usar. Descarte as que não mostram o assunto, as escuras demais e as que repetem enquadramento.
   - Escolha a melhor para o topo, sangrando a tela com um véu escuro por cima para o texto ler.
   - **Fontes:** uma display com caráter (Fraunces, Playfair Display, DM Serif Display, Bricolage Grotesque, Syne) mais uma de texto limpa (Inter, Manrope, DM Sans). Pode carregar do Google Fonts ou baixar o `.woff2` para `assets/fonts/`.
   - Se o pedido ou o SPEC proibir CDN, baixe tudo para a pasta local e sirva de lá: isso não é CDN.
4. **Sem rede nenhuma, sem fotos?** A identidade tem que vir de outro lugar:
   - uma pilha de fontes locais com personalidade (`"Iowan Old Style", "Palatino Linotype", Georgia, serif` ou `"Avenir Next", "Segoe UI Variable Display", "Helvetica Neue", sans-serif`), usada com escala e peso bem marcados;
   - um desenho próprio em SVG inline (planta, quadra, mapa, objeto do assunto);
   - textura de cor feita com CSS (faixas, `conic-gradient`, grão sutil).
5. **Paleta tirada do assunto, não do framework.** As cores saem do que o lugar tem: das fotos baixadas, dos materiais e da luz. Uma casa de praia dá areia, verde-mar profundo e latão. Um clube de beach tennis dá areia quente, o verde da rede ou da lona, o tom da bola e um escuro de madeira ou de lona. Dê às cores os nomes do assunto (`--sand`, `--deep`, `--brass`), não `--primary` e `--accent`. Uma página de lugar que deu certo usou estes tokens:
   ```css
   --sand:#F5EFE6; --cream:#FCFAF6; --deep:#0F2E2B; --deep-soft:#163B37;
   --ink:#14211F; --muted:#6B7B77; --line:#E3DACB; --brass:#B98344; --sea:#1D6F6A;
   ```
   - **O fundo é quente ou neutro, nunca o cinza-azulado de app.** O texto é um quase-preto puxado para a cor da marca.
   - **O botão principal é a cor profunda da marca**, com o texto na cor clara da marca (`background: var(--deep); color: var(--sand)`), não azul com branco. A forma vem do assunto: pílula (`border-radius: 999px`) para algo leve e hospitaleiro, canto reto para algo técnico ou editorial. Escolha uma e use em todos os botões.
   - Os botões secundários são contorno fino na cor da linha, ou texto com seta; nunca um segundo botão cheio competindo com o primeiro.
   - Sombras grandes e fracas (`0 30px 70px -30px rgba(<ink>,.4)`), não a sombra cinza padrão de cartão.
   - Na seção 1, o plano deve dar a origem de cada cor ("areia: do piso da quadra na foto").
6. **Tokens claros:**
   - superfícies (base, elevada, borda sutil);
   - hierarquia tipográfica de 3–4 níveis no máximo;
   - escala de espaçamento consistente;
   - uma cor de destaque reservada para ação primária e foco.
7. **Hierarquia por tamanho e espaço, não por caixa.** Nem todo grupo precisa de cartão: alterne a seção cheia, a lista solta e o bloco destacado.
8. **Em projeto existente, respeite o design system dele** (tokens CSS, componentes base, biblioteca de ícones).

## 2. Ergonomia e estados completos
Toda tela funcional deve cobrir os 4 estados:
1. **Carregando** (esqueleto ou spinner discreto, nunca tela branca piscando).
2. **Vazio** (mensagem útil + ação clara).
3. **Erro** (causa legível + botão de tentar novamente; sem bloquear a interface inteira).
4. **Sucesso / Dados densos** (truncamento elegante `ellipsis`, scroll contido, `tabular-nums` em números e alinhamento consistente).
- Garanta foco visível (`:focus-visible`), contraste legível em tema claro/escuro, navegação por teclado (`Esc`, `Enter`, `Tab`) e redimensionamento sem quebrar botões ou cortar texto.

## 3. Regras específicas para GUI Desktop (Tkinter, PyQt/PySide, WPF, Electron, Tauri)
- **Nunca faça rede, SSH, Telnet, disco pesado ou subprocessos na thread da UI:** rode em worker thread / async e atualize a interface via fila (`queue.Queue` + `after`, signals/slots ou dispatcher).
- **DPI e janelas:** defina tamanho mínimo (`minsize`), layout responsivo (`grid` com `weight` / layouts flexíveis) e suporte a escala de DPI no Windows.
- **Testes automatizados de GUI:**
  - Sempre injete/mocke hosts de rede para `127.0.0.1` e **mocke diálogos modais bloqueantes** (`messagebox.showerror`, `askyesno`, `QMessageBox`) para o teste nunca congelar esperando clique humano.
  - Rode testes de GUI com `timeout_secs` curto (`20`–`30`s) e **sem** `| tail`.
  - Se uma janela Desktop travar ou você precisar conferir o que está na tela do PC, use `desktop_inspect{action: "windows"}` (lista janelas e textos de diálogos modais `#32770` em texto puro) ou `desktop_inspect{action: "screenshot", title: "..."}` (captura PNG analisado por visão).
  - Para abrir a janela de verdade para o usuário usar, execute com `shell{run_in_background: true}` uma única vez.

## 4. Verificação visual obrigatória em interfaces Web
1. Suba o dev server com `shell{run_in_background: true}` (se ainda não estiver rodando).
2. Prefira **`browser{action: "batch", steps: [...]}`** para juntar `navigate` → `console` → `viewport` → `screenshot` → `eval` em 1 ou 2 turnos em vez de uma chamada por ação:
   - Abra a URL com `navigate`, cheque erros com `console`, tire print com `screenshot` (`full_page: true` quando necessário) e inspecione overflow/alinhamento com `eval`.
   - Teste responsividade alternando `viewport` entre mobile (`width: 390, height: 844`) e desktop (`width: 1440, height: 900`), e `reset: true` ao terminar.
3. **Auditoria de layout em cada largura (obrigatória).** Um print em 390 px não mostra texto cortado por reticências: o olho lê "beach tennis · …" como texto. Meça:
   - Leia `scripts/layout-audit.js` desta skill e rode o arquivo inteiro com `browser{action: "eval", expression: <conteúdo>}` depois de cada `viewport` (390×844 e 1440×900).
   - Ele devolve `ok`, `errors` (texto cortado por `ellipsis`/`overflow: hidden`, elemento saindo da tela) e `warnings` (alvo de toque < 44 px no celular, texto < 11 px, imagem sem `alt`).
   - **A interface só está pronta com `ok: true` nas duas larguras.** Para cada item de `errors`, corrija a causa (deixe o texto quebrar linha com `white-space: normal`, dê `min-width: 0` ao item flex/grid, reduza o conteúdo, ou mude o layout em telas estreitas) em vez de esconder o corte.
   - Rode a auditoria de novo depois de corrigir e cite o resultado (`ok: true` em 390 e 1440) no relatório final.
4. Corrija também qualquer sobreposição, contraste fraco ou desalinhamento visível nos prints e faça uma nova verificação em lote confirmando a correção.
5. **Rodada de crítica visual (obrigatória numa tela nova).** Olhe os prints de desktop e celular como um diretor de arte que recusa template:
   - O que nesta página só existe porque o assunto é este?
   - Ela continuaria igual se o assunto fosse outro?
   - Qual vício da seção 1 apareceu? Procure no CSS por `#1d4ed8`, `#2563eb`, `#3b82f6`, `#6366f1`, `#0f172a`, `#f1f5f9`: qualquer um deles na marca é retrabalho.
   - Os botões parecem de um kit de componentes, ou da marca deste lugar?
   - O elemento memorável está visível sem rolar?
   
   Escreva os 3 piores problemas, corrija os três num lote só, tire os prints de novo e olhe outra vez. Uma página que passa nos testes e na auditoria mas parece formulário não está pronta.
