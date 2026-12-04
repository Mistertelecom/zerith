---
name: network-consulting
description: Workflows profissionais de consultoria em redes (BGP, OSPF, MPLS, VRF, VLAN, firewall) usando inventário, SSH via cofre e lotes seguros.
---

# Consultoria de Redes — Fluxo Operacional

Use este guia ao diagnosticar, auditar ou operar roteadores, switches e firewalls com `net_inventory`, `net_connect`, `terminal_batch`, `terminal_send` e diagnósticos locais (`ping`, `traceroute`, `mtr`, `dig`).

## 1. Descoberta e Conexão Segura
1. Chame `net_inventory` (com filtro `tag`, `vendor`, `role` ou `query`) para descobrir os equipamentos cadastrados em `.zerith/inventory.toml` e entender se são `core`, `border`, `firewall`, `distribution` ou `lab`.
2. Conecte com `net_connect` (passando `device: "<nome>"`).
   - O Zerith injeta `secret_ref` pelo cofre do sistema (nunca exponha senhas em texto).
   - **IP público vs VPN:** Se o endpoint principal (ou `host` informado) for um IP público fora de um túnel `AllowedIPs` específico, o `net_connect` vai direto pela Internet sem chavear WireGuard nem forçar `jump_host` de outro túnel.
   - **Fallback de acesso:** Equipamentos podem ter múltiplos IPs/caminhos em `fallback_access` (`net_inventory(action="upsert", name=..., client=..., add_fallback="...")`). Ao passar um novo IP no `net_connect` que funcione, ele também é salvo automaticamente como fallback sem apagar o IP original.
   - Paginação (`terminal length 0`, `screen-length 0 temporary`, `set cli screen-length 0`) é desativada automaticamente ao conectar.
3. Feche a sessão com `terminal_close` ao concluir o trabalho.

## 2. SNMP Somente-Leitura (`zerith*72`) — Reuso Primeiro, Sem Poluir
Ao acessar um roteador/switch que ainda não tem `snmp_community_ref` no inventário:
1. **Sempre consulte primeiro** se já existe uma comunidade **somente-leitura (RO)** ativa no equipamento (nunca duplique nem use comunidade RW):
   - Cisco IOS/IOS-XE/NX-OS/Arista: `show snmp community` (procure `READ_ONLY` / `RO`)
   - Cisco IOS-XR: `show running-config snmp-server community`
   - MikroTik RouterOS: `/snmp community print without-paging` (procure `read-access=yes` e `write-access=no`)
   - Huawei VRP: `display snmp-agent community read`
   - Juniper JunOS: `show configuration snmp` (procure `authorization read-only`)
   - VyOS: `show configuration commands | match snmp`
   - Datacom DmOS/DmSwitch: `show running-config snmp`
   - FortiOS: `show system snmp community`
   - Linux/FRR/Proxmox: `cat /etc/snmp/snmpd.conf` (procure `rocommunity`)
2. **Se já existir uma comunidade RO**, reaproveite-a sem alterar o equipamento e salve a referência no cofre com `net_inventory(action="upsert", name=..., client=..., snmp_community="<existente>")`.
3. **Somente se não existir nenhuma comunidade RO**, peça aprovação ao operador e crie a comunidade somente-leitura padrão `zerith*72`:
   - Cisco IOS/IOS-XE/NX-OS/Arista: `snmp-server community zerith*72 RO`
   - MikroTik RouterOS: `/snmp set enabled=yes` e `/snmp community add name="zerith*72" read-access=yes write-access=no`
   - Huawei VRP: `snmp-agent community read cipher zerith*72` e `snmp-agent sys-info version v2c`
   - Juniper JunOS: `set snmp community zerith*72 authorization read-only`
   - VyOS: `set service snmp community zerith*72 authorization ro`
   - Datacom: `snmp-server community zerith*72 ro`
   - Linux (`snmpd.conf`): adicionar `rocommunity zerith*72`
   Depois salve com `net_inventory(action="upsert", ..., snmp_community="zerith*72")` e teste imediatamente com `net_snmp(device=..., preset="if_table")`.

## 3. Coleta Diagnóstica em Lote (`terminal_batch`)
Prefira `terminal_batch` com comandos puramente de leitura por vendor (reaproveita aprovação de sessão sem interromper cada comando):

- **BGP / Borda (`cisco_ios` / `cisco_xr` / `huawei_vrp` / `juniper_junos`):**
  - Cisco: `show ip bgp summary`, `show bgp ipv4 unicast summary`, `show ip route summary`, `show logging | inc BGP`
  - Huawei: `display bgp peer`, `display ip routing-table statistics`, `display interface brief`, `display logbuffer`
  - JunOS: `show bgp summary`, `show route summary`, `show system alarms`
  - MikroTik: `/routing bgp session print`, `/ip route print count-only`, `/interface print stats`
- **OSPF / L2 / VRF:**
  - Verificar vizinhança (`show ip ospf neighbor` / `display ospf peer brief`), MTU/erros de interface (`show interfaces` / `display interface`), VRF (`show ip vrf` / `display ip vpn-instance`) e tabelas MAC/ARP (`show mac address-table` / `display mac-address`).
- **Lembrando sobre saúde e limites:** Nunca cole tabelas gigantes sem filtro quando puder consultar por prefixo/VRF/peer (`show ip bgp neighbors <ip>`). O Token Saver (RTK) comprime automaticamente dumps extensos mantendo anomalias e resumo.

## 3. Protocolo Obrigatório de Janela de Mudança (Mutações)
Antes de aplicar **qualquer alteração** em `core`, `border`, `firewall` ou produção:
1. **Pré-check:** Colete estado antes (`show bgp summary`, `show running-config interface ...`, rotas e contadores) via `terminal_batch`.
2. **Plano & Diff exato:** Apresente claramente os comandos exatos que serão aplicados e o impacto esperado.
3. **Plano de Rollback explícito:** Defina os comandos exatos de reversão antes da mudança (ex.: `commit confirmed 5` no JunOS / IOS-XR, `rollback`, ou remoção exata da configuração).
4. **Aprovação:** Comandos de mutação e comandos destrutivos (`reload`, `erase`, `reset saved-configuration`, `shutdown`) sempre pedem aprovação explícita do operador.
5. **Pós-check:** Valide sessões, logs e rotas logo após a mudança e salve configuração apenas quando validado.
