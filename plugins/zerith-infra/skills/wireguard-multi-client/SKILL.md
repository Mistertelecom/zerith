---
name: wireguard-multi-client
description: Orquestração de VPNs WireGuard multi-cliente com faixas de IP sobrepostas (10.0.0.0/24, 192.168.1.0/24), cadastro 100% automático pela IA sem edição manual de inventory.toml, auto-descoberta de hosts e backups com diff.
category: devops
---

# Governança Multi-Cliente WireGuard & Auto-Cadastro Zero-Toque

Use esta skill sempre que o usuário mencionar um **cliente**, **VPN WireGuard**, **equipamentos com o mesmo IP (`10.0.0.1`) em clientes diferentes**, ou pedir para **cadastrar/descobrir equipamentos de um cliente**.

## 1. Cadastro 100% pela IA (O Usuário Nunca Edita `inventory.toml`)

1. **Salvar VPN WireGuard do Cliente (`save_vpn`):**
   - Quando o usuário colar o conteúdo de um arquivo `.conf` do WireGuard ou informar o caminho do arquivo:
     - Chame `net_inventory` com:
       ```json
       {
         "action": "save_vpn",
         "vpn": "wg-nomecliente",
         "client": "NomeCliente",
         "vpn_config": "[Interface]\nPrivateKey = ..."
       }
       ```
     - A ferramenta grava `~/.zerith/vpn/wg-nomecliente.conf` com permissão segura e já extrai `Address`, `AllowedIPs` e `Endpoint`.

2. **Cadastrar Equipamentos / VMs Linux / Proxmox com Cofre Automático (`upsert`):**
   - Chame `net_inventory` com `action: "upsert"` passando `client`, `name`, `host`, `user`, `password`, `vendor`, `role`, `site` e `vpn`:
     - A senha (`password`) é **gravada automaticamente no Cofre do Sistema** (`secret_ref = "net_<cliente>_<nome>"`) sem nunca ficar em texto puro no `inventory.toml`.
     - Se você passar `vpn_config` direto no `upsert`, o `.conf` da VPN e o equipamento são salvos em uma única chamada.

3. **Auto-Descoberta da Rede do Cliente após ligar a VPN (`net_probe` com `auto_register_client`):**
   - Se o cliente só forneceu a VPN e você quer descobrir e cadastrar todos os equipamentos da faixa do `AllowedIPs` (ex.: `10.0.0.1-30` ou `10.0.0.0/28`):
     1. Ligue a VPN com `net_vpn(action="switch", vpn="wg-nomecliente")`.
     2. Rode `net_probe(subnet="10.0.0.1-30", auto_register_client="NomeCliente", vpn="wg-nomecliente")`.
     3. O `net_probe` identifica automaticamente servidores **Proxmox VE (`8006`)**, **MikroTik (`8291`/`8728`/`ROSSSH`)**, **Huawei VRP**, **Cisco IOS**, **FortiGate (`8443`)** e **VMs Linux (`22`)** e já os cadastra no inventário do cliente!

## 2. Chaveamento Exclusivo de VPN WireGuard (`net_vpn` & Auto-Switch no `net_connect`)

- Clientes frequentemente usam a mesma sub-rede (`10.0.0.0/24` ou `192.168.1.0/24`). **Nunca mantenha duas VPNs de clientes com IPs sobrepostos ligadas ao mesmo tempo.**
- Ao chamar `net_connect(device="core-01", client="NomeCliente")`:
  - Se o endpoint for privado/CGNAT/túnel, o Zerith verifica o `vpn` e faz o chaveamento exclusivo antes de conectar.
  - Se o destino (ou novo `host` informado) for um **IP público** não coberto por uma sub-rede específica do `AllowedIPs` da VPN (ex.: borda BGP acessível pela Internet), o Zerith **não** aciona nem troca WireGuard — vai direto pela Internet e não sugere `jump_host` de túneis não relacionados.
  - Se o acesso principal falhar e houver `fallback_access`, tenta os acessos alternativos automaticamente; use `net_inventory(action="upsert", name=..., client=..., add_fallback="ip:porta")` para registrar IPs extras sem sobrescrever o principal.
- Quando o usuário disser *"terminei o atendimento do cliente X"*, feche os terminais e chame `net_vpn(action="down")`.

## 3. Operações em Lote Paralelas (`net_broadcast`) e Snapshots (`net_backup`)

- Para rodar o mesmo diagnóstico em vários roteadores ou VMs Linux de um cliente simultaneamente, use **`net_broadcast(command="...", client="NomeCliente")`**.
- Antes e depois de qualquer janela de manutenção, rode **`net_backup(client="NomeCliente")`** para salvar a configuração em `backups/<cliente>/<equipamento>/latest.cfg` e gerar automaticamente o `net_diff` + script de rollback contra o backup anterior.

## 4. "Não alcanço a rede X pela VPN": diagnóstico antes de mudar o túnel
1. **Veja qual túnel roteia o destino** antes de culpar o WireGuard: `net_vpn(action="status", host="<ip>")` lista os túneis que o sistema tem no ar (o app do WireGuard incluído, não só os do Zerith) com as redes de cada um, e diz por qual o IP sai. Sem a ferramenta: `Find-NetRoute -RemoteIPAddress <ip>` no Windows, `ip route get <ip>` no Linux. Com dois túneis ativos (ex.: o do cliente e o do seu servidor), o destino pode estar no `AllowedIPs` do **outro**.
2. **`AllowedIPs` do lado do PC decide o que entra no túnel;** o lado do servidor decide o que ele aceita e roteia. Ler o do PC (`wg show <if> allowed-ips`) exige admin no Windows ("Unable to access interface: Permission denied"): leia o `.conf` do túnel em vez disso, sem copiar a `PrivateKey`.
3. **Já existe um caminho?** Um host do outro túnel (ex.: uma VM na mesma rede do destino) serve de salto (`jump_host` no inventário) sem mexer em nenhum `AllowedIPs`. Prefira isso a alterar o túnel do cliente, que exige mexer nas duas pontas.
4. Só então proponha mudar `AllowedIPs`, nas duas pontas, com a rota de volta no servidor e sem sobrepor a faixa de outro cliente.
