//! What a capture says about the TCP connections and PPPoE sessions in it:
//! who did not answer, who was slow, what got lost, and what that points to.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;

use etherparse::{TcpOptionElement, TcpSlice};

/// Connections followed; a capture with more is a flood or a scan.
const MAX_CONNS: usize = 20_000;
/// A segment this large is a full one on a 1400–1500 path.
const FULL: usize = 1_200;

type End = (IpAddr, u16);

#[derive(Default)]
struct Conn {
    syn: Option<f64>,
    syns: usize,
    syn_ack: Option<f64>,
    ask: Option<f64>,
    answer: Option<f64>,
    refused: bool,
    from_client: usize,
    from_server: usize,
    lost_full: usize,
    lost_small: usize,
}

#[derive(Default)]
pub(super) struct TcpHealth {
    /// (client, server) → what happened, for connections seen from the SYN.
    conns: HashMap<(End, End), Conn>,
    mss: BTreeMap<u16, usize>,
    zero: HashMap<End, usize>,
    /// Hosts whose window was already zero: one closing counts once.
    closed: HashSet<(End, End)>,
    data: usize,
    lost_full: usize,
    lost_small: usize,
    pppoe: BTreeMap<&'static str, usize>,
    too_big: usize,
}

impl TcpHealth {
    pub(super) fn too_big(&mut self) {
        self.too_big += 1;
    }

    pub(super) fn pppoe(&mut self, what: &'static str) {
        *self.pppoe.entry(what).or_default() += 1;
    }

    pub(super) fn tcp(
        &mut self,
        at: Option<f64>,
        src: End,
        dst: End,
        t: &TcpSlice<'_>,
        again: bool,
    ) {
        let size = t.payload().len();
        if size > 0 {
            self.data += 1;
        }
        if again && size >= FULL {
            self.lost_full += 1;
        } else if again {
            self.lost_small += 1;
        }
        if t.syn() {
            for o in t.options_iterator().flatten() {
                if let TcpOptionElement::MaximumSegmentSize(m) = o {
                    *self.mss.entry(m).or_default() += 1;
                }
            }
        }
        if t.window_size() == 0 && !t.rst() && !t.syn() {
            if self.closed.insert((src, dst)) {
                *self.zero.entry(src).or_default() += 1;
            }
        } else {
            self.closed.remove(&(src, dst));
        }
        if t.syn() && !t.ack() {
            if self.conns.len() >= MAX_CONNS && !self.conns.contains_key(&(src, dst)) {
                return;
            }
            let c = self.conns.entry((src, dst)).or_default();
            c.syns += 1;
            c.from_client += 1;
            // The last try is the one the answer is measured from.
            if c.syn_ack.is_none() {
                c.syn = at;
            }
            return;
        }
        if let Some(c) = self.conns.get_mut(&(src, dst)) {
            c.from_client += 1;
            if size > 0 && c.ask.is_none() {
                c.ask = at;
            }
            c.lose(again, size);
        } else if let Some(c) = self.conns.get_mut(&(dst, src)) {
            c.from_server += 1;
            if t.syn() && c.syn_ack.is_none() {
                c.syn_ack = at;
            }
            if t.rst() && c.syn_ack.is_none() {
                c.refused = true;
            }
            if size > 0 && c.ask.is_some() && c.answer.is_none() {
                c.answer = at;
            }
            c.lose(again, size);
        }
    }

    /// The report; empty when the capture has neither TCP nor PPPoE.
    pub(super) fn report(&self) -> String {
        let mut out = String::new();
        let mut read: Vec<String> = Vec::new();
        self.report_pppoe(&mut out, &mut read);
        self.report_tcp(&mut out, &mut read);
        if !read.is_empty() {
            out.push_str("\nLeitura (indícios; confirme no equipamento):\n");
            for r in read {
                out.push_str(&format!("  - {r}\n"));
            }
        }
        out
    }

    fn report_pppoe(&self, out: &mut String, read: &mut Vec<String>) {
        if self.pppoe.is_empty() {
            return;
        }
        let list: Vec<String> = self.pppoe.iter().map(|(k, n)| format!("{k} {n}")).collect();
        out.push_str(&format!("\nPPPoE: {}\n", list.join(" | ")));
        let n = |k: &str| self.pppoe.get(k).copied().unwrap_or(0);
        if n("PADI") > 0 && n("PADO") == 0 {
            read.push(
                "PADI sem PADO: o pedido do cliente não teve oferta do BNG neste ponto; confira a \
                 VLAN até o BNG e se ele atende PPPoE nela."
                    .into(),
            );
        } else if n("PADR") > 0 && n("PADS") == 0 {
            read.push("PADR sem PADS: o BNG ofereceu e não abriu a sessão; veja limite de sessões e log dele.".into());
        }
        if n("senha recusada") > 0 {
            read.push(
                "Autenticação recusada: login, senha ou RADIUS, não é a fibra nem a VLAN.".into(),
            );
        }
    }

    fn report_tcp(&self, out: &mut String, read: &mut Vec<String>) {
        if self.data == 0 && self.conns.is_empty() {
            return;
        }
        let gap = |a: Option<f64>, b: Option<f64>| Some((b? - a?).max(0.0) * 1000.0);
        let mut open: Vec<(f64, End)> = Vec::new();
        let mut wait: Vec<(f64, End)> = Vec::new();
        let (mut silent, mut refused) = (HashMap::new(), HashMap::new());
        for ((_, server), c) in &self.conns {
            open.extend(gap(c.syn, c.syn_ack).map(|ms| (ms, *server)));
            wait.extend(gap(c.ask, c.answer).map(|ms| (ms, *server)));
            if c.refused {
                *refused.entry(*server).or_insert(0usize) += 1;
            } else if c.syn_ack.is_none() {
                *silent.entry(*server).or_insert(0usize) += 1;
            }
        }
        let quiet: usize = silent.values().sum();
        // Nothing at all came back on any connection: the capture point only
        // sees one direction, or the return path is dead. Not told apart.
        let one_way = !self.conns.is_empty() && self.conns.values().all(|c| c.from_server == 0);

        out.push_str(&format!(
            "\nSaúde TCP:\n- Conexões vistas desde o SYN: {}",
            self.conns.len()
        ));
        out.push_str(&format!(
            " | sem resposta: {quiet} | recusadas (RST): {}\n",
            refused.values().sum::<usize>()
        ));
        for (name, list) in [
            ("Abertura (SYN → SYN-ACK)", &mut open),
            ("Resposta do servidor (pedido → 1º byte)", &mut wait),
        ] {
            if let Some((mid, worst)) = spread(list) {
                out.push_str(&format!(
                    "- {name}: mediana {mid:.0} ms, pior {:.0} ms em {}\n",
                    worst.0,
                    end(worst.1)
                ));
            }
        }
        if !self.mss.is_empty() {
            let l: Vec<String> = self
                .mss
                .iter()
                .rev()
                .take(6)
                .map(|(m, n)| format!("{m} ({n})"))
                .collect();
            out.push_str(&format!("- MSS anunciado: {}\n", l.join(", ")));
        }
        let lost = self.lost_full + self.lost_small;
        let rate = 100.0 * lost as f64 / self.data.max(1) as f64;
        if self.data > 0 {
            out.push_str(&format!(
                "- Segmentos com dados: {} | repetidos: {lost} ({rate:.1}%), {} deles cheios (>= {FULL} bytes)\n",
                self.data, self.lost_full
            ));
        }
        if let Some((who, n)) = top(&self.zero) {
            out.push_str(&format!(
                "- Janela zerada: {} vez(es), a maior parte em {}\n",
                self.zero.values().sum::<usize>(),
                end(who)
            ));
            read.push(format!("Janela zerada por {} ({n}x): esse lado não lê rápido o bastante; é o host, não a rede.", end(who)));
        }

        if one_way {
            read.push("Nenhum pacote de volta em nenhuma conexão: ou a captura só vê um sentido, ou o retorno não chega. Capture do outro lado antes de concluir (rota de volta, NAT/CGNAT).".into());
        } else if let Some((s, n)) = top(&silent) {
            read.push(format!("SYN sem resposta, a maior parte para {} ({n}): filtro no caminho, servidor fora ou volta perdida; outras conexões da captura respondem.", end(s)));
        }
        if let Some((s, n)) = top(&refused) {
            read.push(format!("{} recusa a conexão com RST ({n}): porta fechada ou bloqueio que responde, não é perda.", end(s)));
        }
        // A black hole eats the full segments of a connection every time and
        // lets the small ones through.
        let holes = self
            .conns
            .values()
            .filter(|c| c.lost_full >= 2 && c.lost_small == 0)
            .count();
        if self.too_big > 0 {
            read.push(format!("ICMP \"precisa fragmentar\" {}x: o MTU do caminho é menor que o pacote; ajuste MTU/MSS (PPPoE: MSS 1452).", self.too_big));
        } else if holes > 0 && self.lost_small * 5 <= self.lost_full {
            read.push(format!("Só os segmentos cheios se repetem ({holes} conexão(ões)): suspeita de MTU/MSS; meça com `net_path` e confira o ajuste de MSS (PPPoE: 1452)."));
        } else if lost >= 5 && rate >= 1.0 {
            read.push(format!("{rate:.1}% de repetição em segmentos de todo tamanho: perda no caminho (enlace, fila cheia ou óptica); veja erros e descartes por interface."));
        }
        if self.pppoe.contains_key("sessão") && self.mss.keys().any(|m| *m > 1452) {
            read.push("MSS acima de 1452 dentro do PPPoE: falta o ajuste de MSS no concentrador ou no cliente.".into());
        }
        if let (Some((mid, _)), Some((first, _))) = (spread(&mut open), spread(&mut wait)) {
            if first > 1000.0 && first > 5.0 * mid {
                read.push(format!("A conexão abre em {mid:.0} ms e o servidor leva {first:.0} ms para responder: lentidão da aplicação, não da rede."));
            } else if mid > 200.0 {
                read.push(format!(
                    "Abrir a conexão já leva {mid:.0} ms: a demora está no caminho até o servidor."
                ));
            }
        }
    }
}

impl Conn {
    fn lose(&mut self, again: bool, size: usize) {
        if again && size >= FULL {
            self.lost_full += 1;
        } else if again {
            self.lost_small += 1;
        }
    }
}

fn end(e: End) -> String {
    std::net::SocketAddr::from(e).to_string()
}

fn top(m: &HashMap<End, usize>) -> Option<(End, usize)> {
    m.iter()
        .map(|(e, n)| (*e, *n))
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
}

/// Median, and the worst with its server.
fn spread(list: &mut [(f64, End)]) -> Option<(f64, (f64, End))> {
    list.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some((list.get(list.len() / 2)?.0, *list.last()?))
}

/// A PPPoE frame: its VLANs, what it is, and the IP packet inside.
pub(super) struct Pppoe<'a> {
    pub vlans: Vec<u16>,
    pub what: &'static str,
    pub ip: Option<&'a [u8]>,
}

pub(super) fn pppoe_frame(eth: &[u8]) -> Option<Pppoe<'_>> {
    let word = |at: usize| Some(u16::from_be_bytes([*eth.get(at)?, *eth.get(at + 1)?]));
    let (mut at, mut vlans) = (12, Vec::new());
    while matches!(word(at)?, 0x8100 | 0x88a8 | 0x9100) {
        vlans.push(word(at + 2)? & 0x0fff);
        at += 4;
    }
    let kind = word(at)?;
    let code = *eth.get(at + 3)?;
    let body = at + 8;
    let (what, ip) = match kind {
        0x8863 => (
            match code {
                0x09 => "PADI",
                0x07 => "PADO",
                0x19 => "PADR",
                0x65 => "PADS",
                0xa7 => "PADT",
                _ => "descoberta",
            },
            None,
        ),
        0x8864 => {
            let first = eth.get(body + 2).copied();
            match word(body)? {
                0x0021 | 0x0057 => ("sessão", eth.get(body + 2..)),
                0xc021 => ("LCP", None),
                0xc023 if first == Some(3) => ("senha recusada", None),
                0xc223 if first == Some(4) => ("senha recusada", None),
                0xc023 | 0xc223 => ("autenticação", None),
                0x8021 | 0x8057 => ("IPCP", None),
                _ => ("outros", None),
            }
        }
        _ => return None,
    };
    Some(Pppoe { vlans, what, ip })
}
