---
name: mudanca-segura
description: "Use antes de alterar configuração de roteador, switch, OLT, servidor Linux ou Proxmox, em produção, laboratório ou troubleshooting (corrigir defeito também é mudança): janela, GMUD/MOP, ACL, firewall, VLAN, rota, OSPF, BGP, interface, bridge, /etc/network/interfaces. Backup antes e depois, gerência protegida, rollback e pós-check."
---

# Mudança segura

Nenhuma alteração em produção sem **backup**, **gerência protegida** e **rollback pronto**.

## 0. Executar ou perguntar
O padrão é **executar e mostrar**: backup, mudança, pós-check, e o relato do equipamento, da ação e do resultado. O backup, o rollback e o pós-check abaixo valem sempre; é deles que vem a autonomia, não de pedir OK.

O modo de permissão já decide o que o programa pergunta; não pergunte de novo em texto o que ele vai mostrar:

| Modo | O que fazer |
|---|---|
| `bypass`, `auto-safe` | execute; o programa só para no que reconhece como destrutivo |
| `default`, `accept-edits` | execute; o próprio programa pede a aprovação de cada comando |
| `plan` | somente leitura: entregue o plano com backup, comandos, pós-check e rollback |
| `dont-ask` | o que for negado fica negado: diga o que faltou, sem contornar |

Em **qualquer modo**, pare e pergunte antes quando (o programa não enxerga estes casos sozinho):
1. a mudança pode derrubar a gerência (seção 2);
2. atinge a redundância: os 2 links de um balance, ou um link com o outro fora;
3. há dúvida real: alvo ambíguo, dois candidatos, perfil inexistente, estado diferente do esperado;
4. destrói algo sem volta: reset de fábrica, apagar VM, pool ou banco sem backup.

Pergunte uma vez, numa mensagem só: equipamento, comandos exatos, o que pode cair e como volta.

## 1. Backup antes
- Rode `net_backup` no equipamento (ou `net_backup(client=...)` para todos os terminais abertos do cliente) **antes do primeiro comando de configuração**. Sem `net_backup` (acesso por outro script ou jump host), grave a saída de `show running-config` / `/export` / `cat` dos arquivos num arquivo do workspace antes de mudar: é ele que vira o diff e o rollback.
- No Proxmox, faça snapshot da VM antes de mexer nela (`qm snapshot <vmid> pre-mudanca`) e copie o arquivo de rede antes de editar (`cp /etc/network/interfaces /root/interfaces.pre-mudanca`).
- Colete também o estado que a mudança pode afetar: sessões BGP/OSPF, rotas dos prefixos envolvidos, ONUs online na PON e tráfego no uplink.

## 2. Entenda por onde você está conectado (link de gerência)
Antes de mexer em interface, VLAN, ACL, firewall, rota ou bridge, descubra **qual caminho leva a sua sessão**:
1. Pegue o IP de acesso no inventário (`net_inventory`) e veja em qual interface ou VLAN ele está:
   - Cisco: `show ip interface brief`, `show ip route <ip-de-origem>`
   - Huawei: `display ip interface brief`, `display ip routing-table <ip-de-origem>`
   - MikroTik: `/ip address print`, `/ip route print where dst-address in <ip>`
   - Linux e Proxmox: `ip -br addr`, `ip route get <ip-de-origem>`
   - OLT: interface ou VLAN de gerência (in-band no uplink ou porta out-of-band)
2. Siga o caminho inteiro: interface e VLAN, **rota de volta** até a sua origem, regras de entrada (`input`, `vty`, ACL de gerência), usuário e AAA em uso, e o equipamento de salto (`jump_host`).
3. Se a mudança toca esse caminho, ela é **de risco de perda de acesso**: pergunte antes (seção 0). Se não der para determinar o caminho e o comando for desse tipo, isso é dúvida real.
4. Em equipamento com balance ou redundância (bonding, ECMP, 2 operadoras, VRRP), antes de mexer em um membro confirme que o outro está ativo **e com tráfego**.
5. Declare os links redundantes no `inventory.toml` para o Zerith perguntar antes de derrubar o segundo (ele lembra o que ele mesmo desativou; o estado real do outro link continua sendo conferido por você):
```toml
[[redundancy]]
name = "balance-principal"
members = ["borda:sfp1", "borda:sfp2"]   # equipamento:interface
```

## 3. Garanta um segundo acesso antes da mudança de risco
Antes de alterar o caminho da gerência, confirme que existe **outro jeito de entrar** e teste-o:
- Porta de console ou serial (`transport = "serial"` no inventário), porta out-of-band, outro IP de gerência, jump host (`jump_host`) ou acesso pelo IPMI/iDRAC do servidor.
- Se não houver segundo acesso, diga isso ao usuário e proponha um antes: VLAN ou IP de gerência alternativo, ou executar no console.
- Prefira mecanismos de rollback automático, que desfazem a mudança se você perder o acesso:
  - **Juniper Junos:** `commit confirmed 5`, depois `commit` definitivo.
  - **Cisco IOS-XR:** `commit confirmed 300`.
  - **Cisco IOS-XE:** `configure terminal revert timer 5` (com `archive` habilitado) e `configure confirm`.
  - **Datacom DmOS:** `commit confirmed 3` (o tempo é em **minutos**), conferir, depois `commit` dentro do `config`. Para desfazer antes do tempo, `commit abort`.
  - **MikroTik RouterOS:** Safe Mode (`Ctrl+X`) antes da mudança, que desfaz se a sessão cair. Para o retorno não depender da sessão, agende no próprio equipamento (`/system scheduler add name=volta interval=5m on-event="<comandos que desfazem>; /system scheduler remove volta"`) e remova depois do pós-check.
  - **Huawei VRP, OLTs e Linux sem rollback nativo:** agende a reversão antes de aplicar (por exemplo `echo "cp /root/interfaces.pre-mudanca /etc/network/interfaces && ifreload -a" | at now + 5 minutes` no Linux) e cancele (`atrm`) só depois de confirmar o acesso.

## 4. Execute em passos pequenos
- Crie primeiro os objetos passivos (`ip-prefix`, `route-policy`, ACL, VLAN) e só no último passo vincule à interface ou ao peer.
- Valide a sintaxe antes de aplicar quando o sistema permitir (`nginx -t`, `ifreload -a -s`, `commit check`).
- Depois de cada passo de risco, confirme que a sessão ainda responde.
- Prefira `net_change`, que aplica, confere e desfaz em uma chamada; agrupe as leituras em um `terminal_batch`.
- **Não corte uma gravação.** `save`, `write memory`, `copy`, `commit`, backup e upgrade ficam calados por minutos: dê `timeout_secs` folgado (180 ou mais). Se voltar "ainda em execução" ou sem o prompt, não mande Ctrl+C nem outro comando; leia com `terminal_send` sem `input` até o prompt aparecer.
- **Sessão caiu no meio?** Reconecte e leia o estado antes de qualquer coisa. Nunca reenvie o lote: parte dele pode ter entrado.

## 5. Pós-check e backup depois
- **O pós-check mede o efeito, não o texto que você digitou.** Ver a linha nova na `running-config` só prova que o comando entrou. Prove que o serviço continua de pé: ping no gateway de gerência, vizinho OSPF/BGP, ONU online, tráfego do cliente. Em `net_change`, ponha esse teste em `post_checks` (um ping sem resposta já reprova a mudança) para o rollback ser automático, antes do `commit` definitivo.
- Compare com o estado do passo 1: prefixos, vizinhos, ONUs online, tráfego, CPU e logs.
- Se o critério de sucesso falhar, aplique o rollback imediatamente.
- Salve a configuração (`write memory`, `save`, `commit`), rode `net_backup` de novo e `net_diff` contra o backup anterior. Mostre o diff ao usuário como registro da mudança.
