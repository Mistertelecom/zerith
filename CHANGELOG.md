# Changelog

Cada versão traz os mesmos pontos em português e inglês. O app e a página da
release mostram este texto, e a publicação para se faltar um dos idiomas.
Every version carries the same points in Portuguese and English.

## 0.5.38

### Português

**Corrigido**
- O relatório final podia sumir no fim do turno, com a palavra "MANTER" no lugar dele. Agora o relatório sempre fica na tela.
- Quando o turno fecha com código editado e não verificado, o Zerith avisa quais arquivos ficaram sem teste.

### English

**Fixed**
- The final report could vanish at the end of a turn, with the word "MANTER" in its place. The report now always stays on the screen.
- When a turn closes with edited code that was not checked, Zerith tells you which files were left untested.

## 0.5.37

### Português

**Corrigido**
- O turno encerrava com etapas da lista ainda abertas. Nos modos bypass e auto-safe, o Zerith agora confere a lista antes de fechar e manda continuar o que falta.
- Pedir "me fale primeiro o que vai fazer" fazia o trabalho parar ali. Agora ele conta e segue; para ele esperar, diga que quer dar o OK.

**Melhorado**
- Quando pergunta uma preferência e já sugere uma opção, o Zerith adota a sugestão e avisa qual foi. Continua parando se houver risco de perder a gerência, algo sem volta ou algo que só você pode resolver.

### English

**Fixed**
- A turn ended with steps of its checklist still open. In bypass and auto-safe modes, Zerith now checks the list before closing and carries on with what is left.
- Asking "tell me first what you will do" stopped the work right there. It now tells you and goes on; to make it wait, say you want to give the OK.

**Improved**
- When it asks about a preference and already suggests an option, Zerith takes the suggestion and says which one. It still stops at the risk of losing device management, anything that cannot be undone, or what only you can settle.

## 0.5.36

### Português

**Corrigido**
- Conversa com acesso a equipamentos podia ser recusada pela Anthropic (HTTP 400 em `tool_use.id`). A proteção de senhas confundia o identificador da chamada com uma chave. As conversas afetadas voltam a funcionar sem fazer nada, e as senhas continuam mascaradas.
- Nessas mesmas conversas, a resposta do equipamento sumia do histórico e o modelo lia "turno interrompido". Agora ele volta a ver o que o equipamento respondeu.
- Trocar para um modelo da Anthropic no meio de uma conversa iniciada em outro provedor não falha mais por causa do identificador das chamadas.

### English

**Fixed**
- A chat that accessed network devices could be refused by Anthropic (HTTP 400 on `tool_use.id`). Password protection mistook the call's identifier for a key. Affected chats work again with nothing to do, and passwords stay masked.
- In those same chats, the device's answer vanished from the history and the model read "turn interrupted". It now sees what the device answered again.
- Switching to an Anthropic model midway through a chat started with another provider no longer fails because of the call identifiers.

## 0.5.35

### Português

**Novo**
- Pastas para organizar conversas na barra lateral do PC: crie, arraste a conversa para dentro ou use o botão direito, renomeie e minimize. Remover a pasta não apaga as conversas.
- Os grupos por data também minimizam, e o Zerith lembra o que ficou fechado.

**Corrigido**
- Conversa fixada antiga sumia da lista depois das 200 mais recentes. Agora as fixadas e as que estão em pastas aparecem sempre.

### English

**New**
- Folders to organize chats in the desktop sidebar: create one, drag a chat into it or right-click, rename it and minimize it. Removing a folder does not delete its chats.
- Date groups can be minimized too, and Zerith remembers what was closed.

**Fixed**
- An old pinned chat vanished from the list past the 200 most recent. Pinned chats and chats in folders now always show.

## 0.5.34

### Português

**Corrigido**
- Skill pedida pelo nome chegava cortada ao modelo quando era longa, sem aviso. Agora ele sabe do corte e lê o texto inteiro antes de agir.
- Conta do Antigravity: chamada de ferramenta mal fechada não aparece mais como texto na resposta, o modelo não desiste ao tentar a ferramenta interna do agy, e o limite de 5 horas é tratado como cota.

**Melhorado**
- Skill gui-engineering refeita: padrão de acabamento, regras para telas de equipamentos e símbolo do fabricante em cada um, com 46 fabricantes prontos para telas web e programas em Python.
- Auditoria de tela também acusa texto apagado e equipamento sem símbolo.
- Inventário no PC mostra o símbolo de Parks, FiberHome, ZTE, V-SOL, Datacom, Arista e VyOS, na lista e no filtro de marcas.

### English

**Fixed**
- A long skill asked for by name reached the model cut short, with no warning. Now it knows about the cut and reads the whole text before acting.
- Antigravity account: a tool call closed wrong no longer shows up as text in the answer, the model does not give up after trying agy's built-in tool, and the 5-hour limit is treated as quota.

**Improved**
- The gui-engineering skill was rewritten: a finish standard, rules for equipment screens and the vendor's symbol on each device, with 46 vendors ready for web screens and Python programs.
- The screen audit also reports faint text and devices without a symbol.
- The desktop inventory shows the symbol of Parks, FiberHome, ZTE, V-SOL, Datacom, Arista and VyOS, in the list and in the brand filter.

## 0.5.33

### Português

**Corrigido**
- Pedido encerrado antes da hora com uma pergunta ou oferta: nos modos autônomos, o Zerith confere uma vez se o que falta faz parte do pedido e faz. Pergunta que depende mesmo de você continua chegando igual.
- Avisos automáticos de investigação longa não sugerem mais encerrar o pedido.
- Conta do Antigravity volta a funcionar pelo programa oficial do Google (agy), com o login que já está nele.

**Melhorado**
- Cota do Antigravity na tela de Cotas, no PC e no celular, separada por grupo de modelos. Esgotar um grupo não bloqueia o outro.

**Removido**
- Acesso ao Antigravity por endereço interno do Google e cópia de login do 9router para essa conta.

### English

**Fixed**
- A request that ended too early on a question or an offer: in the autonomous modes, Zerith checks once whether what is missing belongs to the request, and does it. A question that really depends on you still arrives unchanged.
- Automatic notes about long investigations no longer suggest ending the request.
- The Antigravity account works again through Google's official program (agy), with the login it already has.

**Improved**
- Antigravity quota on the Quotas screen, on desktop and mobile, split by model group. Using up one group does not block the other.

**Removed**
- Antigravity access through Google's internal address, and copying that account's login from 9router.

## 0.5.32

### Português

**Novo**
- Conferência dos comandos que o código envia a equipamentos: compara com o que cada um já aceitou ou recusou, sem enviar nada.
- Cópia isolada para subagentes que editam a mesma pasta, com ou sem Git. As mudanças voltam sozinhas e conflito é avisado.

**Melhorado**
- Subagente em segundo plano ganha mais tempo enquanto está produzindo, até 90 minutos, e é avisado 5 minutos antes do fim.
- O tempo do subagente só começa a contar quando ele sai da fila.

**Corrigido**
- Cópia isolada que partia do último commit e ignorava o que ainda não tinha sido salvo no Git.
- Espera no shell que não acordava quando um subagente terminava.

### English

**New**
- Check of the commands that code sends to devices: compared with what each one already accepted or refused, without sending anything.
- Isolated copy for subagents that edit the same folder, with or without Git. Changes come back on their own and conflicts are reported.

**Improved**
- A background subagent gets more time while it is producing work, up to 90 minutes, and is warned 5 minutes before the end.
- A subagent's time only starts when it leaves the queue.

**Fixed**
- Isolated copy that started from the last commit and ignored what was not yet committed to Git.
- A wait in the shell that did not wake when a subagent finished.

## 0.5.31

### Português

**Novo**
- Painel de sessões ao lado da conversa, com console ao vivo dos equipamentos e dos processos em segundo plano.
- Novidades de cada versão em português e inglês, no app e na página da release.

**Melhorado**
- Conversa no computador: cada etapa mostra o equipamento e o comando, e a etapa em andamento mostra a saída.
- Conversa no celular: ações seguidas viram uma linha, com comandos no lugar de texto técnico.
- Lista de tarefas: acompanha o trabalho e mostra o que falhou ou foi pulado. No computador, volta ao reabrir a conversa.

**Corrigido**
- Etapa que ficava girando depois do fim da resposta.
- Resposta pronta que demorava até 45 s para aparecer no celular após perder a conexão.

**Removido**
- Faixas de terminais e processos empilhadas sobre a conversa.

### English

**New**
- Sessions panel beside the chat, with a live console for devices and background processes.
- Release notes in Portuguese and English, in the app and on the release page.

**Improved**
- Desktop chat: each step shows the device and the command, and the step under way shows its output.
- Mobile chat: consecutive actions become one line, with commands instead of raw data.
- Task list: follows the work and shows what failed or was skipped. On the desktop, it comes back when a chat is reopened.

**Fixed**
- A step that kept spinning after the answer ended.
- A finished answer that took up to 45 s to show on the phone after a lost connection.

**Removed**
- Terminal and process strips stacked above the chat.

## 0.5.30

### Português

**Novo**
- Pedidos de OSPF começam pela ordem certa do diagnóstico.
- A captura de pacotes aponta o que os dados indicam em TCP e PPPoE.
- Skills repetidas são unidas em uma só.
- Leitura direta de bancos SQLite.

**Melhorado**
- O que funcionou é guardado, e o que falhou é corrigido ou desativado.
- Instaladores antigos e cópias sem uso saem do disco.

**Corrigido**
- Pedido que não saía quando todas as contas estavam em espera.

### English

**New**
- OSPF requests start with the right order of diagnosis.
- Packet captures point out what the data shows in TCP and PPPoE.
- Repeated skills are merged into one.
- SQLite databases can be read directly.

**Improved**
- What worked is kept, and what failed is corrected or turned off.
- Old installers and unused copies leave the disk.

**Fixed**
- A request that did not go out when every account was waiting.
