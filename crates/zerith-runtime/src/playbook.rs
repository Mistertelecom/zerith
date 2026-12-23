//! The order of an OSPF diagnosis, riding on `net_connect` when the request
//! is about OSPF: a starting point, never a gate.
//!
//! Only OSPF is here because only OSPF was measured to gain from it: on
//! made-up devices of three vendors the right cause came in about half the
//! time and with fewer commands. Routes for CGNAT, MTU, PPPoE, ONTs and
//! packet capture were written and measured the same way, changed neither
//! the answers nor the time (the vendor's skill, `device_skills_note`,
//! already covers them), and were left out. Measure before adding one.

use zerith_tools::network::Vendor;

const TAG: &str = "[roteiro: ospf ";

fn steps(vendor: Vendor) -> Option<&'static str> {
    use Vendor::{CiscoIos, CiscoIosXe, HuaweiVrp, MikrotikRouterOs};
    Some(match vendor {
        CiscoIosXe | CiscoIos => "\
1. `show ip ospf neighbor`. `FULL` não prova rota: se ela falta, compare nos DOIS lados tipo de rede (`show ip ospf interface <if>`), MTU, área e autenticação.
2. `show ip ospf database router <id do vizinho>` com `not-reachable` = tipo de rede diferente (um `broadcast`, outro ponto a ponto), comum entre marcas.
3. `show ip route <ip>` e `show ip cef <ip>`: a rota escolhida é a que encaminha?",
        MikrotikRouterOs => "\
1. `/routing ospf neighbor print detail`. `Full` não prova rota: se ela falta, compare nos DOIS lados tipo de rede (`/routing ospf interface print detail`), MTU, área e autenticação. Cisco usa `broadcast` por padrão em Ethernet; aqui `ptp` no mesmo enlace some com as rotas sem erro.
2. `/routing ospf lsa print detail`: o que o vizinho anuncia do enlace (`network` = broadcast, `point-to-point` = ptp).
3. `/ip route print detail where dst-address=<prefixo>`: ativa, e por qual gateway?",
        HuaweiVrp => "\
1. `display ospf peer brief`. `Full` não prova rota: se ela falta, compare nos DOIS lados tipo de rede e MTU (`display ospf interface <if>`), área e autenticação; `display ospf error` conta o que é descartado.
2. `display ospf lsdb router <id do vizinho>`: enlace `P-2-P` lá e `Broadcast` aqui = tipo de rede diferente.
3. `display ip routing-table <ip> verbose`: ativa, e por qual saída?",
        _ => return None,
    })
}

/// What a `net_connect` result gains for `request`. `shown` tells whether a
/// text is already in the conversation, so it rides once.
pub fn note(request: &str, vendor: Vendor, shown: impl Fn(&str) -> bool) -> Option<String> {
    request
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with("ospf"))
        .then_some(())?;
    let text = steps(vendor)?;
    let key = format!("{TAG}{}]", vendor.as_str());
    (!shown(&key)).then(|| {
        format!(
            "\n\n{key} ponto de partida, não limite: se a evidência apontar para outro lado, siga a evidência.\n{text}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ospf_request_gets_the_vendors_order_once() {
        let ask = "O core não aprende a rede por OSPF, ache a causa";
        let first = note(ask, Vendor::CiscoIosXe, |_| false).unwrap();
        assert!(
            first.contains("not-reachable") && first.len() < 1_000,
            "{first}"
        );
        assert_eq!(note(ask, Vendor::CiscoIosXe, |k| first.contains(k)), None);
        let mk = note("ospfv3 caiu", Vendor::MikrotikRouterOs, |k| {
            first.contains(k)
        });
        assert!(mk.unwrap().contains("/routing ospf"));
        // Another subject, or a vendor nothing was checked for.
        assert_eq!(note("crie a vlan 300", Vendor::CiscoIosXe, |_| false), None);
        assert_eq!(note(ask, Vendor::ParksOlt, |_| false), None);
    }
}
