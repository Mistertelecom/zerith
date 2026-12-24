---
name: gui-engineering
description: "Use ao criar, redesenhar ou corrigir interfaces gráficas (Web: React, Vue, Svelte, HTML/CSS, Tailwind, Tauri; Desktop: Tkinter, CustomTkinter, PyQt/PySide, WPF/WinForms, Electron). Garante acabamento profissional sem cara genérica de IA, símbolo do fabricante em telas com equipamentos (MikroTik, Huawei, Cisco, OLT, servidor), responsividade, thread de UI livre de I/O e verificação visual real."
category: software-development
tags: equipamento fabricante logo gui ui ux frontend interface design web desktop react tkinter pyqt css layout visual
---

# Engenharia de Interfaces Gráficas (Web e Desktop)

**Roteiro, nesta ordem:** (1) escolha a direção visual (seção 1) e defina os tokens (2); (2) se a tela mostra equipamentos, copie `assets/vendor-marks.js` desta skill e use o símbolo do fabricante em cada um (3); (3) construa com os estados completos (4); (4) rode `scripts/layout-audit.js` em 390 e 1440 px, olhe os prints e corrija (6). Só então diga que está pronto.

## 1. Direção visual antes do código
Uma tela nova (site, landing, app) só fica bonita com uma direção escolhida para **este** assunto. A direção vem de uma skill de design. Carregue a primeira que estiver instalada:
- **`impeccable`** (preferida): siga o playbook dela para trabalho novo e o *craft floor* antes de editar. No fim, rode o detector, `scripts/impeccable.cmd detect <html> <css>` na pasta da skill (`impeccable` sem `.cmd` fora do Windows), e corrija o que ele apontar.
- `frontend-design`;
- `claude-design`.

O que esta skill acrescenta, valendo com qualquer uma delas:
- **O site de um lugar ou negócio apresenta o lugar, não só a ferramenta.** Pedido de "site" de clube, casa, restaurante ou loja leva:
  - topo com foto e a ação principal (reservar, comprar);
  - o que o lugar oferece, com uma foto por item;
  - como funciona (preços, regras);
  - galeria;
  - localização e horário;
  - perguntas frequentes;
  - a ferramenta (reserva, carrinho) numa seção própria, com link a partir do topo.
  
  Uma página só de ferramenta parece simples. Uma tela de app pedida como tela continua sendo uma tela.
- **Fotos reais e fontes com personalidade.** Uma página de lugar ou produto sem foto parece app genérico.
  - Ache as fotos com `web_search` e baixe pelo endereço direto da imagem para `assets/img/`: `images.unsplash.com/photo-<id>?w=1600&q=80&auto=format&fit=crop`, `images.pexels.com/photos/<id>/...` ou `upload.wikimedia.org/...`.
  - Não abra a página do Unsplash ou do Pexels: ela responde 403 "Just a moment" para cliente automático. **Nunca disfarce o user agent nem tente passar por desafio anti-bot.** Se a fonte bloquear, troque de fonte.
  - Confira que o código HTTP é 200 e que cada arquivo tem mais de 20 KB e pelo menos 1600 px de largura.
  - Olhe cada foto com `view_image` antes de usar. Descarte foto amadora: luz fraca, gente de roupa comum, propaganda ao fundo, enquadramento torto. Uma foto amadora deixa o site inteiro amador. No Wikimedia, prefira as "Featured pictures" e "Quality images".
  - Use fontes web (Google Fonts) ou o `.woff2` baixado para `assets/fonts/`.
  - "Sem CDN" quer dizer baixar e servir local, não ficar sem foto e sem fonte.
- **Paleta tirada do assunto e das fotos, com nomes do assunto** (`--sand`, `--clay`, `--deep`), nunca as cores padrão de framework. O azul do Tailwind (`#2563eb`, `#1d4ed8`, `#3b82f6`), o índigo (`#6366f1`) e os cinzas "slate" (`#f1f5f9`, `#0f172a`) na marca são o sinal mais forte de página feita por IA.
- **O botão principal leva a cor profunda da marca**, com o texto na cor clara dela, numa forma só (pílula ou canto reto) em todos os botões. Os secundários são contorno fino ou texto com seta.
- **Em projeto existente, respeite o design system dele** (tokens CSS, componentes base, biblioteca de ícones).
- **Gráfico, painel com séries ou indicadores:** carregue `chart-design` antes de desenhar eixos, rótulos e legendas.

## 2. Acabamento profissional
Vale para toda tela. Em projeto que já tem design system, use os valores dele. Em tela nova, defina estes tokens antes do primeiro componente e não use valor solto depois.

**Hierarquia**
- Cada tela responde a uma pergunta. A resposta fica no topo e é o maior elemento; o resto é apoio.
- Uma ação principal por tela. As outras são secundárias, e as raras vão para um menu.
- Diferencie por tamanho, peso e espaço antes de recorrer a cor, caixa ou linha.

**Espaço e forma**
- Espaçamentos de uma escala só (4, 8, 12, 16, 24, 32, 48). Dentro de um grupo o espaço é menor que entre grupos.
- Dois raios no máximo: um para controles (6–8 px) e um para superfícies (10–12 px).
- Lista ou tabela não vira uma pilha de cartões. Cartão dentro de cartão, nunca.
- Separe por espaço ou por um degrau de fundo. Borda de 1 px bem suave só onde o fundo não basta; sombra só no que flutua (menu, janela).

**Texto**
- Quatro tamanhos bastam numa ferramenta: 12 (apoio), 14 (corpo), 16 (título de seção), 22–28 (título da tela ou número principal). Dois pesos: 400 e 600.
- Número comparável leva `font-variant-numeric: tabular-nums`, unidade e alinhamento à direita. IP, MAC, serial e comando vão em fonte mono, com botão de copiar quando a pessoa for usá-los.
- Rótulo em frase normal ("Sinal óptico"), sem caixa alta espaçada. Botão diz o que faz ("Reiniciar ONT"), nunca "OK" ou "Enviar".

**Cor**
- Neutros com um leve tom da marca, um acento e as cores de estado. O acento marca a ação e a seleção, mais nada.
- Estado leva sempre cor **e** palavra ou forma: ● Online, ✕ Fora, ! Atenção. O normal fica discreto e o problema aparece. Tela toda verde esconde o vermelho.
- No tema escuro, fundo perto de `#15171c` (não preto puro), superfícies mais claras a cada nível e texto principal perto de `#e9eaee`. Confira os dois temas.

**Ícones e movimento**
- Uma biblioteca só, mesmo traço e mesmo tamanho (16 ou 20 px). Emoji não é ícone de interface.
- Transição de 120–200 ms só em `opacity`, `transform` e cor, e respeitando `prefers-reduced-motion`. Dado que atualiza muda no lugar: nada pisca nem pula.

**Sinais de amador, para retirar sempre:** degradê roxo ou azul de fundo, vidro fosco sem motivo, faixa colorida na lateral do cartão, três cartões iguais com ícone em círculo, etiqueta em caixa alta acima de cada título, brilho em volta de botão, número inventado para encher a tela.

## 3. Equipamentos: símbolo do fabricante sempre
Toda tela que mostra roteador, switch, OLT, ONT, rádio, servidor ou firewall traz o símbolo do fabricante ao lado do nome: tabela, cartão, detalhe, seletor, resultado de busca e nó de mapa. Quem opera reconhece o equipamento pelo símbolo antes de ler.

**Os símbolos vêm prontos com esta skill.** Para os fabricantes da lista, não desenhe outro, não use emoji e não baixe da internet. Também não precisa ler o arquivo de símbolos (87 KB): copie e chame.

- **Web, Tauri, Electron:** copie `assets/vendor-marks.js` para o projeto. Funciona com `<script src="vendor-marks.js"></script>`, inclusive em `file://`, ou com `import "./vendor-marks.js"`. As funções ficam globais e devolvem HTML:
  ```js
  deviceBadge({ vendor: "huawei_olt", model: "MA5800-X7", name: "OLT Centro", type: "olt" }) // quadro de 32 px
  vendorMark("mikrotik", { size: 20 })                 // só o símbolo
  vendorMark("CCR1036", { size: 20, label: true })     // símbolo + "MikroTik"
  detectVendor("ASR1001-X")                            // "cisco", ou null
  deviceIcon("ont", { size: 20 })                      // router switch olt ont ap radio server firewall device
  ```
  Em React, `<span dangerouslySetInnerHTML={{ __html: deviceBadge(d) }} />`; em Vue, `v-html`. É seguro: nomes e rótulos já saem escapados. Em TypeScript, declare as funções num `.d.ts`.
- **Python (Tkinter, PyQt, PySide):** copie `scripts/vendor_marks.py` e a pasta `assets/vendors/` (como `vendors/`) lado a lado. `tk_symbol("CCR1036", 24, dark=True)` serve no Tk 9; no PyQt use `QSvgRenderer(vendor_svg(...).encode())`. Sem suporte a SVG (Tk 8.6), mostre as duas primeiras letras do fabricante.
- **WPF, WinForms e outros:** use os SVG de `assets/vendors/`, com a cor de `vendors.json`.

Regras:
- **Passe primeiro o campo de fabricante do dado**, depois modelo e nome. Um palpite pelo nome não vale mais que o cadastro.
- **Fabricante desconhecido mostra o ícone do tipo** (`deviceBadge` já faz isso). Nunca ponha o logo de outro fabricante nem deixe buraco.
- Um símbolo por equipamento, do mesmo tamanho na lista inteira: 20–24 px em tabela, 32 em cartão, 40–48 no detalhe. A cor do símbolo é a da marca, já no tom certo para cada tema; não pinte com a cor do estado, não deixe branco e não ponha quadro branco atrás. O estado fica ao lado.
- Símbolo não substitui texto: nome e modelo continuam escritos.
- Projeto que já tem um componente de fabricante usa o dele; complete o que faltar com estes arquivos.
- São 46 fabricantes. Para incluir outro: use o arquivo oficial se houver licença; se não, desenhe a partir do logo original (quadro de 24×24, forma cheia numa cor só, só o elemento que se reconhece em 20 px, sem o nome por extenso). Salve em `assets/vendors/<id>.svg`, acrescente a linha com a cor da marca em `vendors.json` e rode `node scripts/build-vendor-marks.mjs`. Compare com o original em 20 e 32 px, nos dois temas.

**O que uma tela de equipamentos precisa ter**
- **Lista:** símbolo, nome com modelo abaixo, estado, IP em mono, cliente ou local, os 1 ou 2 números que decidem algo (sinal, tráfego, CPU) e a hora da leitura. Problemas primeiro; busca por nome, IP e serial.
- **Detalhe:** no cabeçalho, símbolo grande, nome, modelo, versão, estado e tempo ligado. Abaixo, o que está errado agora, depois portas e interfaces, depois o resto. Campos simples (IP, modelo, cliente, versão) vão numa lista de rótulo e valor, nunca um cartão para cada campo.
- **Leitura sempre com unidade, faixa e idade:** "−24,3 dBm · normal · há 40 s". Dado velho parece velho; "sem leitura" é diferente de zero.
- **OLT e ONT:** agrupe por PON (slot/porta) com o total e quantas estão fora. Mostre serial, sinal nos dois sentidos quando houver, VLAN, perfil e se a conexão do cliente subiu.
- **Ação que derruba cliente** (reiniciar, remover, desligar porta) fica separada das comuns e diz o alvo e o efeito: "Reiniciar OLT Centro: 412 clientes ficam sem conexão".
- **Mapa ou topologia:** carregue também `network-map-ui`.

## 4. Ergonomia e estados completos
Toda tela funcional deve cobrir os 4 estados:
1. **Carregando** (esqueleto ou spinner discreto, nunca tela branca piscando).
2. **Vazio** (mensagem útil + ação clara).
3. **Erro** (causa legível + botão de tentar novamente; sem bloquear a interface inteira).
4. **Sucesso / Dados densos** (truncamento elegante `ellipsis`, scroll contido, `tabular-nums` em números e alinhamento consistente).
- Garanta foco visível (`:focus-visible`), contraste legível em tema claro/escuro, navegação por teclado (`Esc`, `Enter`, `Tab`) e redimensionamento sem quebrar botões ou cortar texto.

## 5. Regras específicas para GUI Desktop (Tkinter, PyQt/PySide, WPF, Electron, Tauri)
- **Nunca faça rede, SSH, Telnet, disco pesado ou subprocessos na thread da UI:** rode em worker thread / async e atualize a interface via fila (`queue.Queue` + `after`, signals/slots ou dispatcher).
- **DPI e janelas:** defina tamanho mínimo (`minsize`), layout responsivo (`grid` com `weight` / layouts flexíveis) e suporte a escala de DPI no Windows.
- **Testes automatizados de GUI:**
  - Sempre injete/mocke hosts de rede para `127.0.0.1` e **mocke diálogos modais bloqueantes** (`messagebox.showerror`, `askyesno`, `QMessageBox`) para o teste nunca congelar esperando clique humano.
  - Rode testes de GUI com `timeout_secs` curto (`20`–`30`s) e **sem** `| tail`.
  - To see a desktop window, use `desktop_inspect{action: "read", title: "..."}`: the window's text in reading order (fields, values, checkboxes, table rows, dialogs), with no vision model and without bringing the window forward. Screenshots only when the question is about looks (layout, colors).
  - To open the app for the user (or to check it starts), use `desktop_inspect{action: "launch", command: "..."}` once: it waits for the window and reads it, and reports the copy already open instead of starting another. Never start it through `execute_code`/`subprocess.Popen`: the process is killed when the script ends.
  - The user works on this same desktop: no global keystrokes (Win+D, Alt+Tab), no `taskkill /IM` of an app they may have open, no `focus` unless asked. Close only the window you opened (`desktop_inspect{action: "close"}` or `process kill` of its job).

## 6. Verificação visual obrigatória em interfaces Web
1. Suba o dev server com `shell{run_in_background: true}` (se ainda não estiver rodando).
2. Prefira **`browser{action: "batch", steps: [...]}`** para juntar `navigate` → `console` → `viewport` → `screenshot` → `eval` em 1 ou 2 turnos em vez de uma chamada por ação:
   - Abra a URL com `navigate`, cheque erros com `console`, tire print com `screenshot` (`full_page: true` quando necessário) e inspecione overflow/alinhamento com `eval`.
   - Teste responsividade alternando `viewport` entre mobile (`width: 390, height: 844`) e desktop (`width: 1440, height: 900`), e `reset: true` ao terminar.
3. **Auditoria de layout em cada largura (obrigatória).** Um print em 390 px não mostra texto cortado por reticências: o olho lê "beach tennis · …" como texto. Meça:
   - Leia `scripts/layout-audit.js` desta skill e rode o arquivo inteiro com `browser{action: "eval", expression: <conteúdo>}` depois de cada `viewport` (390×844 e 1440×900).
   - Ele devolve `ok`, `errors` (texto cortado por `ellipsis`/`overflow: hidden`, elemento saindo da tela) e `warnings` (alvo de toque < 44 px no celular, texto < 11 px, imagem sem `alt`, `low-contrast` com o contraste medido, e `device-without-symbol`).
   - **A interface só está pronta com `ok: true` nas duas larguras.** Para cada item de `errors`, corrija a causa (deixe o texto quebrar linha com `white-space: normal`, dê `min-width: 0` ao item flex/grid, reduza o conteúdo, ou mude o layout em telas estreitas) em vez de esconder o corte.
   - Tela com equipamentos: `device-without-symbol` tem que ser zero. `low-contrast` se corrige escurecendo ou clareando o texto, não aumentando a fonte.
   - Rode a auditoria de novo depois de corrigir e cite o resultado (`ok: true` em 390 e 1440) no relatório final.
4. Corrija também qualquer sobreposição, contraste fraco ou desalinhamento visível nos prints e faça uma nova verificação em lote confirmando a correção.
4b. **Confira que cada estado que a API devolve aparece na tela.** Para cada campo de estado do JSON (ocupado, passado, esgotado, desativado), conte com `browser{action: "eval"}` quantos elementos o mostram e compare com quantos a API marcou. Exemplo: `[...document.querySelectorAll('.slot')].filter(b => getComputedStyle(b).opacity < 1).length` contra os blocos com `past: true`. Um atributo booleano gravado vazio (`data-past=""`) não casa com `[data-past=true]` no CSS, e o estado some sem erro nenhum. Deixe um teste disso no projeto quando houver suíte de testes.
5. **Rodada de crítica visual (obrigatória numa tela nova).** Olhe os prints de desktop e celular como um diretor de arte que recusa template. Se a `impeccable` estiver carregada, use o `critique` dela:
   - O que nesta página só existe porque o assunto é este?
   - Os botões parecem de um kit de componentes, ou da marca deste lugar?
   - Se eu tirar metade das bordas, caixas e cores, a tela perde algo? Se não, tire.
   - Um operador acha o equipamento com problema em 2 segundos?
   - Há cor de framework no CSS (`#1d4ed8`, `#2563eb`, `#3b82f6`, `#6366f1`, `#0f172a`, `#f1f5f9`)?
   
   Escreva os 3 piores problemas, corrija os três num lote só, tire os prints de novo e olhe outra vez. Uma página que passa nos testes e na auditoria mas parece formulário não está pronta.
