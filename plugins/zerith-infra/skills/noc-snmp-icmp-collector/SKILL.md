---
name: noc-snmp-icmp-collector
description: >
  Use when building or fixing a NOC collector or monitoring app that polls devices: SNMP
  interface traffic (IF-MIB 64-bit counters, rates, ifIndex changes, frozen counters), ICMP
  probes from a server, and the up/down state with outage times.
  Use ao construir ou corrigir um coletor de NOC ou app de monitoramento: tráfego de interface
  por SNMP (contadores de 64 bits, taxa, ifIndex que muda, contador congelado), ping/ICMP a
  partir do servidor e estado no ar/fora com horário de queda e volta.
  Triggers: snmp, ifhcinoctets, ifalias, ifname, ifindex, ifoperstatus, contador, counter, taxa,
  bps, tráfego, ping, icmp, latência, perda, queda, outage, flapping, coletor, poller, sonda.
category: networking
---

# Coletor de NOC: SNMP e ICMP

## Regras
- O coletor só lê (GET, GETNEXT, GETBULK). Nunca SET em equipamento de cliente.
- Community e credencial SNMPv3 vêm do cofre; nunca em log, tela ou commit. Prefira SNMPv3 authPriv; v2c só read-only.
- Sem resposta não é "fora": timeout de SNMP é "sem leitura"; fora é `ifOperStatus` down ou ICMP falhando em sequência.
- Um número que você não mediu não aparece como medido: primeira amostra, amostra descartada e contador congelado mostram "—" ou "sem leitura nova", nunca 0.

## Interfaces (IF-MIB)
| dado | OID | nota |
|---|---|---|
| nome | ifName `1.3.6.1.2.1.31.1.1.1.1` | "GigabitEthernet0/3/1": a identidade da porta |
| alias | ifAlias `1.3.6.1.2.1.31.1.1.1.18` | o que o operador escreveu na porta |
| entrada, saída (64 bits) | ifHCInOctets `...31.1.1.1.6`, ifHCOutOctets `...31.1.1.1.10` | sempre em link de 100 Mb/s ou mais; exige v2c ou v3 |
| entrada, saída (32 bits) | ifInOctets `1.3.6.1.2.1.2.2.1.10`, ifOutOctets `...2.2.1.16` | dá a volta em 34 s a 1 Gb/s |
| velocidade | ifHighSpeed `...31.1.1.1.15` (Mb/s) | ifSpeed estoura em 4,29 Gb/s |
| estado | ifOperStatus `...2.2.1.8`, ifAdminStatus `...2.2.1.7` | 1 = up, 2 = down |
| reinício | sysUpTime `1.3.6.1.2.1.1.3.0` | diminuiu: o equipamento reiniciou |

Colete só as colunas que usa, com GETBULK (`snmpbulkwalk -v2c -Cr25 ...`), não a MIB inteira.

## Taxa
- `bps = (c2 - c1) * 8 / (t2 - t1)`, com `t` do seu relógio monotônico na hora da resposta.
- Delta negativo num Counter64: zerou (reinício ou `clear counters`). Descarte a amostra. Num Counter32, some 2^32 só se uma volta for plausível no intervalo; senão descarte.
- Taxa acima de `ifHighSpeed` × 1,1: leitura ruim, descarte e registre.

## Contador congelado
Há agentes (visto em Huawei) que guardam os contadores em cache por vários segundos: duas leituras com 4 a 15 s de intervalo voltam iguais em todas as portas no ar, e tudo vira 0 bps. Sinal: todas as portas com histórico de tráfego dão delta 0 na mesma rodada. Trate como "sem leitura nova", leia de novo uns 10 s depois e use intervalo de 30 s ou mais nesse equipamento. Caso detalhado: `snmp-stale-counter-rate-display`.

## Identidade da porta
- Grave a porta pelo `ifName`; o `ifIndex` é só cache. Ele pode mudar depois de reinício ou troca de módulo: refaça o mapa `ifName → ifIndex` quando o `sysUpTime` diminuir, e periodicamente.
- `ifName` sumiu: marque "porta não encontrada" e pare de medir. Nunca meça outra porta no lugar.
- No seletor de interface, mostre `ifName`, `ifAlias`, taxa atual e estado: é assim que o operador acha a porta certa.

## Estado da porta e do link
- Fora = `ifOperStatus` down com `ifAdminStatus` up. Admin down = desativada (cinza), não falha.
- Porta fora nunca mostra "0 0": mostra fora. 0 bps só com a porta no ar e um delta válido igual a zero.

## ICMP a partir do servidor
- Sem rodar como root: `sysctl net.ipv4.ping_group_range="0 2147483647"` (persistir em `/etc/sysctl.d/`) para socket ICMP de datagrama, ou `CAP_NET_RAW` no binário (`AmbientCapabilities=CAP_NET_RAW` no systemd; `setcap cap_net_raw+ep <bin>` no OpenRC, que se perde a cada troca do binário).
- Sonda: 3 a 5 pacotes, 1 s de timeout cada; grave mínimo, média, máximo e perda.
- Fora só depois de K sondas seguidas falhando (ex.: 3); de volta depois de M sucessos (ex.: 2). Evita alarme por pacote perdido.

## Quedas
- Grave as transições, não cada amostra: (equipamento, estado, desde). Queda = de "fora" até o próximo "no ar": caiu às, voltou às, duração.
- Horários em UTC no banco; na tela, no fuso do usuário.
- Mais de N transições em M minutos: "instável", um alerta só.
- Coletor reiniciado: o tempo em que ele mesmo ficou parado é "sem coleta", não queda dos equipamentos.

## Ritmo e gravação
- Intervalo típico de 60 s para tráfego; espalhe os equipamentos pelo intervalo; timeout de 2 a 3 s com 1 ou 2 tentativas; um pedido por vez por equipamento e um pool limitado no total.
- Amostra crua com retenção curta; consolidações (5 min, 1 h) com média e máximo; gráfico de período longo lê a consolidação. Em SQLite, um escritor só: `sqlite-server`.
- Conferir de verdade: compare a taxa do coletor com a do próprio equipamento (`display interface`, `show interface`, `/interface monitor-traffic`) no mesmo minuto.
