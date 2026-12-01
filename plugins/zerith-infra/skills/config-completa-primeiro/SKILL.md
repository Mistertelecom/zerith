---
name: config-completa-primeiro
description: "Use antes de analisar, diagnosticar ou alterar qualquer roteador, switch, OLT, firewall ou servidor de rede (BGP, OSPF, VLAN, rota, QoS, ACL, NAT, PPPoE): ler a configuração INTEIRA do equipamento e mapear tudo antes de concluir ou mudar algo, para nada ficar escondido (route-map, policy, PBR, prefix-list, distância administrativa, rota estática que sobrepõe a dinâmica)."
---

# Configuração completa primeiro

A causa de um problema de rede quase nunca está no bloco que parece óbvio. Uma
rota estática esquecida, um `route-map` aplicado numa vizinhança, uma policy de
PBR, um `distance` alterado ou uma ACL numa interface mudam tudo, e ficam em
outra parte da configuração. Antes de qualquer conclusão ou mudança, **leia a
configuração inteira** e monte o mapa.

## 0. Chegar ao equipamento pelo caminho já conhecido

Antes de concluir "não alcanço", procure o caminho que já funcionou:
- `net_inventory` do cliente: `jump_host`, `vpn`, porta e se a senha está no cofre.
- A memória: um fato do tipo "acesso pelo salto X", "túnel Y alcança a rede Z".
- `net_vpn(action="status", host="<ip>")`: quais túneis WireGuard estão no ar no PC (inclusive os do app do WireGuard) e por qual o IP sai. Se nenhum roteia o destino, um host de outro túnel serve de `jump_host`.

Use `net_connect` com o equipamento do inventário. Ele já monta o salto (`-J`), as opções de SSH legado (kex, cifras e MACs antigos) e oferece só a chave cadastrada. Montar `ssh -J ... -o ...` em `shell` a cada passo gasta passos e erra opção ("Too many authentication failures", "no matching MAC").

Se o equipamento não está no inventário, ou o caminho mudou, cadastre ou atualize (`net_inventory` action `upsert`, senha no cofre) assim que achar o caminho que funciona. A próxima conversa já começa sabendo.

## 1. Coletar a configuração inteira

Conecte (`net_connect`) e capture a configuração completa, sem filtro:

| Fabricante | Comando |
| --- | --- |
| Cisco IOS / IOS-XE | `show running-config` |
| Cisco IOS-XR | `show running-config` |
| Cisco NX-OS | `show running-config` |
| Huawei VRP | `display current-configuration` |
| Juniper Junos | `show configuration \| display set` |
| MikroTik RouterOS | `/export` (v7: `/export show-sensitive` só se o usuário pedir senhas) |
| Datacom DmOS | `show running-config` |
| Linux / FRR | `vtysh -c "show running-config"`, `ip -d addr`, `ip route show table all`, `ip rule`, `nft list ruleset` |

Prefira `net_backup`: ele grava a configuração num arquivo do workspace
(`backups/<cliente>/<equipamento>/latest.cfg`), que serve de mapa e de rollback.

**Não use `| include`, `| section` ou `grep` nesta etapa.** Filtrar antes de ler
é exatamente como uma linha importante fica escondida.

## 2. Ler TUDO, mesmo quando a saída é cortada

Saídas longas chegam cortadas, com um aviso `[resumido; saída completa: <arquivo>]`.
Nesse caso:

1. Leia o arquivo indicado com `read_file`, **do começo ao fim**, em partes
   (`offset`/`limit`) até a última linha.
2. Não conclua nada antes de chegar ao fim do arquivo.
3. Se usou `net_backup`, leia o `latest.cfg` do mesmo jeito.

## 3. Montar o mapa antes de concluir

Escreva, numa resposta curta para você mesmo, a lista do que existe. Cada item
com o nome e onde é aplicado:

- **Interfaces e VLANs**: subinterfaces, `encapsulation dot1q`, SVIs, trunks,
  `allowed vlan`, VLAN nativa, estado `shutdown`, MTU.
- **Roteamento estático**: toda `ip route` / `static`, com distância administrativa
  (`ip route X Y Z 250` é flutuante) e `track`.
- **OSPF**: processo, `router-id`, áreas e tipos (stub, NSSA), redes ou
  interfaces, `passive-interface`, custos, `redistribute` e o filtro de cada um.
- **BGP**: AS, vizinhos, `update-source`, `next-hop-self`, e por vizinho:
  `route-map in/out`, `prefix-list`, `filter-list`, `weight`, `local-preference`,
  `as-path prepend`, `default-originate`, `maximum-prefix`.
- **Políticas**: todo `route-map`, `prefix-list`, `as-path access-list`,
  `community-list` e **onde cada um é usado** (vizinho, redistribute, PBR).
  Uma política definida e não aplicada também é informação.
- **Distâncias**: `distance` no OSPF/BGP, `distance bgp`, que decidem quem vence
  entre protocolos.
- **Controle de tráfego**: `ip policy route-map` (PBR) em interface, `class-map`,
  `policy-map`, `service-policy`, `police`, `shape`, `queue`.
- **ACL e NAT**: listas aplicadas em interface (`ip access-group`), em VTY, em
  NAT; regras de NAT.

## 4. Só então diagnosticar ou mudar

- Cruze o sintoma com o mapa inteiro. A pergunta não é "o OSPF está certo?",
  é "o que, em toda a configuração, faz o tráfego ir para onde vai?".
- Confirme com o estado vivo: `show ip route <destino>`, `show ip bgp <prefixo>`,
  `show ip ospf database`, `show route-map`, `show policy-map interface`,
  `show ip cef <destino>` (o caminho que o hardware usa de fato).
- Para alterar: carregue também a skill `mudanca-segura` e use `net_change`
  (pré-check, rollback, pós-check).

## Erros que esta skill evita

- Concluir que o BGP "não aprende a rota" sem ver o `route-map in` que a filtra.
- Corrigir o OSPF quando uma rota estática com distância menor vence.
- Achar a rota certa na tabela e não ver a PBR que desvia o tráfego antes dela.
- Mexer na interface sem ver a `service-policy` que derruba o tráfego.
