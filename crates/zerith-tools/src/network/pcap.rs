//! Pure-Rust `.pcap` / `.pcapng` packet capture analyzer (`net_pcap`).
//!
//! Uses streaming parsers (`pcap-parser` `LegacyPcapReader` / `PcapNGReader`) and
//! zero-allocation header slicing (`etherparse::SlicedPacket` / `LaxSlicedPacket`)
//! so captures up to hundreds of thousands of packets can be summarized quickly
//! with zero external `tshark` / `tcpdump` / WinPcap binaries.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::net::IpAddr;
use std::path::Path;

use etherparse::{
    Icmpv4Type, Icmpv6Type, LaxNetSlice, LaxSlicedPacket, LinkExtSlice, NetSlice, SlicedPacket,
    TransportSlice,
};
use pcap_parser::pcapng::Block;
use pcap_parser::traits::{PcapNGPacketBlock, PcapReaderIterator};
use pcap_parser::{LegacyPcapReader, Linktype, PcapBlockOwned, PcapError, PcapNGReader};
use serde_json::Value;
use zerith_providers::Cancel;

use super::{opt_str, str_arg, CallCtx, Exec, Result, ToolError};

const DEFAULT_MAX_PACKETS: usize = 50_000;
const HARD_MAX_PACKETS: usize = 500_000;
const READER_BUF_BYTES: usize = 65_536;
const MAX_TRACKED_TCP_SEQS: usize = 100_000;
const MAX_SAMPLE_ALERTS: usize = 15;

#[derive(Debug, Clone)]
struct PacketFilter {
    ip: Option<String>,
    ip_exact: Option<IpAddr>,
    port: Option<u16>,
    proto: Option<String>,
    max_packets: usize,
    top_n: usize,
    anomalies_only: bool,
}

impl PacketFilter {
    fn from_args(args: &Value) -> Result<Self> {
        let ip = opt_str(args, "filter_ip").map(|s| s.trim().to_string());
        let ip_exact = ip.as_deref().and_then(|s| s.parse::<IpAddr>().ok());
        let port = args["filter_port"]
            .as_u64()
            .map(|p| {
                u16::try_from(p).map_err(|_| ToolError::BadArguments("filter_port inválido".into()))
            })
            .transpose()?;
        let proto = opt_str(args, "filter_proto").map(|s| s.trim().to_ascii_lowercase());
        let max_packets = args["max_packets"]
            .as_u64()
            .map(|n| (n as usize).clamp(1, HARD_MAX_PACKETS))
            .unwrap_or(DEFAULT_MAX_PACKETS);
        let top_n = args["top_n"]
            .as_u64()
            .map(|n| (n as usize).clamp(1, 50))
            .unwrap_or(10);
        let anomalies_only = args["anomalies_only"].as_bool().unwrap_or(false);
        Ok(Self {
            ip,
            ip_exact,
            port,
            proto,
            max_packets,
            top_n,
            anomalies_only,
        })
    }

    fn matches_ip(&self, src: Option<IpAddr>, dst: Option<IpAddr>) -> bool {
        let Some(ref filter) = self.ip else {
            return true;
        };
        if let Some(exact) = self.ip_exact {
            return src == Some(exact) || dst == Some(exact);
        }
        src.is_some_and(|ip| ip.to_string().contains(filter.as_str()))
            || dst.is_some_and(|ip| ip.to_string().contains(filter.as_str()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TcpSeqKey {
    src: IpAddr,
    dst: IpAddr,
    sport: u16,
    dport: u16,
    seq: u32,
}

#[derive(Default)]
struct CaptureStats {
    format: &'static str,
    total_seen: usize,
    matched: usize,
    parse_errors: usize,
    total_bytes: u64,
    first_ts: Option<f64>,
    last_ts: Option<f64>,
    truncated_by_limit: bool,
    protos: BTreeMap<String, usize>,
    ip_bytes: HashMap<String, (usize, u64)>,
    flows: HashMap<String, (usize, u64)>,
    ports: HashMap<(String, u16), usize>,
    vlan_ids: BTreeMap<u16, usize>,
    tcp_syn: usize,
    tcp_syn_ack: usize,
    tcp_rst: usize,
    tcp_retransmissions: usize,
    icmp_errors: usize,
    dns_errors: usize,
    seen_tcp_seqs: HashSet<TcpSeqKey>,
    anomaly_samples: Vec<String>,
}

impl CaptureStats {
    fn push_anomaly(&mut self, msg: String) {
        if self.anomaly_samples.len() < MAX_SAMPLE_ALERTS {
            self.anomaly_samples.push(msg);
        }
    }
}

#[derive(Debug)]
struct ParsedPacketInfo<'a> {
    src_ip: Option<IpAddr>,
    dst_ip: Option<IpAddr>,
    l3_proto: &'static str,
    l4_proto: &'static str,
    sport: Option<u16>,
    dport: Option<u16>,
    vlan_ids: Vec<u16>,
    transport: Option<TransportSlice<'a>>,
    app_tags: Vec<&'static str>,
}

fn tag_ports(sport: u16, dport: u16, tags: &mut Vec<&'static str>) {
    for &p in &[sport, dport] {
        let label = match p {
            22 => Some("ssh"),
            53 => Some("dns"),
            67 | 68 => Some("dhcp"),
            80 | 8080 => Some("http"),
            123 => Some("ntp"),
            161 | 162 => Some("snmp"),
            179 => Some("bgp"),
            443 | 8443 => Some("tls"),
            500 | 4500 => Some("ipsec"),
            514 => Some("syslog"),
            51820 => Some("wireguard"),
            _ => None,
        };
        if let Some(l) = label {
            if !tags.contains(&l) {
                tags.push(l);
            }
        }
    }
}

fn extract_from_sliced<'a>(
    link_exts: &[LinkExtSlice<'a>],
    src_ip: Option<IpAddr>,
    dst_ip: Option<IpAddr>,
    l3_proto: &'static str,
    transport: Option<TransportSlice<'a>>,
) -> ParsedPacketInfo<'a> {
    let mut vlan_ids = Vec::new();
    for ext in link_exts {
        if let LinkExtSlice::Vlan(v) = ext {
            vlan_ids.push(v.vlan_identifier().into());
        }
    }
    let mut app_tags = Vec::new();
    let (l4_proto, sport, dport) = match &transport {
        Some(TransportSlice::Tcp(t)) => {
            let sp = t.source_port();
            let dp = t.destination_port();
            tag_ports(sp, dp, &mut app_tags);
            ("tcp", Some(sp), Some(dp))
        }
        Some(TransportSlice::Udp(u)) => {
            let sp = u.source_port();
            let dp = u.destination_port();
            tag_ports(sp, dp, &mut app_tags);
            ("udp", Some(sp), Some(dp))
        }
        Some(TransportSlice::Icmpv4(_)) => ("icmp", None, None),
        Some(TransportSlice::Icmpv6(_)) => ("icmpv6", None, None),
        Some(TransportSlice::Igmp(_)) => ("igmp", None, None),
        None => (l3_proto, None, None),
    };
    ParsedPacketInfo {
        src_ip,
        dst_ip,
        l3_proto,
        l4_proto,
        sport,
        dport,
        vlan_ids,
        transport,
        app_tags,
    }
}

fn parse_packet_bytes<'a>(data: &'a [u8], linktype: Linktype) -> Option<ParsedPacketInfo<'a>> {
    let sliced = match linktype {
        Linktype::ETHERNET => SlicedPacket::from_ethernet(data).ok(),
        Linktype::LINUX_SLL => SlicedPacket::from_linux_sll(data).ok(),
        Linktype::RAW | Linktype::IPV4 | Linktype::IPV6 => SlicedPacket::from_ip(data).ok(),
        Linktype::NULL | Linktype::LOOP if data.len() > 4 => SlicedPacket::from_ip(&data[4..]).ok(),
        _ => None,
    };

    if let Some(pkt) = sliced {
        let (src_ip, dst_ip, l3_proto) = match &pkt.net {
            Some(NetSlice::Ipv4(ip4)) => (
                Some(IpAddr::V4(ip4.header().source_addr())),
                Some(IpAddr::V4(ip4.header().destination_addr())),
                "ipv4",
            ),
            Some(NetSlice::Ipv6(ip6)) => (
                Some(IpAddr::V6(ip6.header().source_addr())),
                Some(IpAddr::V6(ip6.header().destination_addr())),
                "ipv6",
            ),
            Some(NetSlice::Arp(_)) => (None, None, "arp"),
            None => (None, None, "other"),
        };
        return Some(extract_from_sliced(
            &pkt.link_exts,
            src_ip,
            dst_ip,
            l3_proto,
            pkt.transport,
        ));
    }

    // Fallback lax parser para pacotes truncados por snaplen.
    let lax = match linktype {
        Linktype::ETHERNET => LaxSlicedPacket::from_ethernet(data).ok(),
        Linktype::RAW | Linktype::IPV4 | Linktype::IPV6 => LaxSlicedPacket::from_ip(data).ok(),
        Linktype::NULL | Linktype::LOOP if data.len() > 4 => {
            LaxSlicedPacket::from_ip(&data[4..]).ok()
        }
        _ => None,
    }?;
    let mut vlan_ids = Vec::new();
    for ext in &lax.link_exts {
        if let etherparse::LaxLinkExtSlice::Vlan(v) = ext {
            vlan_ids.push(v.vlan_identifier().into());
        }
    }
    let (src_ip, dst_ip, l3_proto) = match &lax.net {
        Some(LaxNetSlice::Ipv4(ip4)) => (
            Some(IpAddr::V4(ip4.header().source_addr())),
            Some(IpAddr::V4(ip4.header().destination_addr())),
            "ipv4",
        ),
        Some(LaxNetSlice::Ipv6(ip6)) => (
            Some(IpAddr::V6(ip6.header().source_addr())),
            Some(IpAddr::V6(ip6.header().destination_addr())),
            "ipv6",
        ),
        Some(LaxNetSlice::Arp(_)) => (None, None, "arp"),
        None => (None, None, "other"),
    };
    let mut app_tags = Vec::new();
    let (l4_proto, sport, dport) = match &lax.transport {
        Some(TransportSlice::Tcp(t)) => {
            let sp = t.source_port();
            let dp = t.destination_port();
            tag_ports(sp, dp, &mut app_tags);
            ("tcp", Some(sp), Some(dp))
        }
        Some(TransportSlice::Udp(u)) => {
            let sp = u.source_port();
            let dp = u.destination_port();
            tag_ports(sp, dp, &mut app_tags);
            ("udp", Some(sp), Some(dp))
        }
        Some(TransportSlice::Icmpv4(_)) => ("icmp", None, None),
        Some(TransportSlice::Icmpv6(_)) => ("icmpv6", None, None),
        Some(TransportSlice::Igmp(_)) => ("igmp", None, None),
        None => (l3_proto, None, None),
    };
    Some(ParsedPacketInfo {
        src_ip,
        dst_ip,
        l3_proto,
        l4_proto,
        sport,
        dport,
        vlan_ids,
        transport: lax.transport,
        app_tags,
    })
}

fn dns_rcode_name(rcode: u8) -> &'static str {
    match rcode {
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        _ => "DNS_ERR",
    }
}

fn record_packet(
    stats: &mut CaptureStats,
    filter: &PacketFilter,
    linktype: Linktype,
    ts_secs: Option<f64>,
    orig_len: u32,
    raw: &[u8],
) {
    stats.total_seen += 1;
    let Some(info) = parse_packet_bytes(raw, linktype) else {
        stats.parse_errors += 1;
        return;
    };

    if !filter.matches_ip(info.src_ip, info.dst_ip) {
        return;
    }
    if let Some(want_port) = filter.port {
        if info.sport != Some(want_port) && info.dport != Some(want_port) {
            return;
        }
    }
    if let Some(ref want_proto) = filter.proto {
        let matched_proto = info.l4_proto == want_proto
            || info.l3_proto == want_proto
            || (want_proto == "icmp" && info.l4_proto == "icmpv6")
            || info.app_tags.contains(&want_proto.as_str());
        if !matched_proto {
            return;
        }
    }

    stats.matched += 1;
    let pkt_bytes = u64::from(orig_len.max(raw.len() as u32));
    stats.total_bytes += pkt_bytes;
    if let Some(ts) = ts_secs {
        stats.first_ts = Some(stats.first_ts.map_or(ts, |f| f.min(ts)));
        stats.last_ts = Some(stats.last_ts.map_or(ts, |l| l.max(ts)));
    }

    let proto_key = if let Some(first_app) = info.app_tags.first() {
        format!("{}/{first_app}", info.l4_proto)
    } else {
        info.l4_proto.to_string()
    };
    *stats.protos.entry(proto_key).or_default() += 1;

    for vid in info.vlan_ids {
        *stats.vlan_ids.entry(vid).or_default() += 1;
    }

    if let (Some(src), Some(dst)) = (info.src_ip, info.dst_ip) {
        let s_entry = stats.ip_bytes.entry(src.to_string()).or_default();
        s_entry.0 += 1;
        s_entry.1 += pkt_bytes;
        let d_entry = stats.ip_bytes.entry(dst.to_string()).or_default();
        d_entry.0 += 1;
        d_entry.1 += pkt_bytes;

        let flow = format!("{src} -> {dst} ({})", info.l4_proto);
        let f_entry = stats.flows.entry(flow).or_default();
        f_entry.0 += 1;
        f_entry.1 += pkt_bytes;
    }

    if let (Some(sp), Some(dp)) = (info.sport, info.dport) {
        let svc_port = sp.min(dp);
        *stats
            .ports
            .entry((info.l4_proto.to_string(), svc_port))
            .or_default() += 1;
    }

    let src_label = info
        .src_ip
        .map_or_else(|| "?".to_string(), |ip| ip.to_string());
    let dst_label = info
        .dst_ip
        .map_or_else(|| "?".to_string(), |ip| ip.to_string());
    let idx = stats.total_seen;

    match info.transport {
        Some(TransportSlice::Tcp(ref tcp)) => {
            let sp = tcp.source_port();
            let dp = tcp.destination_port();
            if tcp.syn() && !tcp.ack() {
                stats.tcp_syn += 1;
            } else if tcp.syn() && tcp.ack() {
                stats.tcp_syn_ack += 1;
            }
            if tcp.rst() {
                stats.tcp_rst += 1;
                stats.push_anomaly(format!(
                    "#{idx} TCP RST {src_label}:{sp} -> {dst_label}:{dp}"
                ));
            }
            if !tcp.payload().is_empty() && stats.seen_tcp_seqs.len() < MAX_TRACKED_TCP_SEQS {
                if let (Some(src), Some(dst)) = (info.src_ip, info.dst_ip) {
                    let key = TcpSeqKey {
                        src,
                        dst,
                        sport: sp,
                        dport: dp,
                        seq: tcp.sequence_number(),
                    };
                    if !stats.seen_tcp_seqs.insert(key) {
                        stats.tcp_retransmissions += 1;
                        stats.push_anomaly(format!(
                            "#{idx} TCP retransmissão seq={} {src_label}:{sp} -> {dst_label}:{dp}",
                            key.seq
                        ));
                    }
                }
            }
        }
        Some(TransportSlice::Udp(ref udp)) => {
            let sp = udp.source_port();
            let dp = udp.destination_port();
            let payload = udp.payload();
            if (sp == 53 || dp == 53) && payload.len() >= 12 {
                let flags = u16::from_be_bytes([payload[2], payload[3]]);
                let is_resp = (flags & 0x8000) != 0;
                let rcode = (flags & 0x000f) as u8;
                if is_resp && rcode != 0 {
                    stats.dns_errors += 1;
                    stats.push_anomaly(format!(
                        "#{idx} DNS {} {src_label}:{sp} -> {dst_label}:{dp}",
                        dns_rcode_name(rcode)
                    ));
                }
            }
        }
        Some(TransportSlice::Icmpv4(ref icmp4)) => match icmp4.icmp_type() {
            Icmpv4Type::DestinationUnreachable(h) => {
                stats.icmp_errors += 1;
                stats.push_anomaly(format!(
                    "#{idx} ICMPv4 DestUnreachable ({h:?}) {src_label} -> {dst_label}"
                ));
            }
            Icmpv4Type::TimeExceeded(c) => {
                stats.icmp_errors += 1;
                stats.push_anomaly(format!(
                    "#{idx} ICMPv4 TimeExceeded ({c:?}) {src_label} -> {dst_label}"
                ));
            }
            _ => {}
        },
        Some(TransportSlice::Icmpv6(ref icmp6)) => match icmp6.icmp_type() {
            Icmpv6Type::DestinationUnreachable(c) => {
                stats.icmp_errors += 1;
                stats.push_anomaly(format!(
                    "#{idx} ICMPv6 DestUnreachable ({c:?}) {src_label} -> {dst_label}"
                ));
            }
            Icmpv6Type::TimeExceeded(c) => {
                stats.icmp_errors += 1;
                stats.push_anomaly(format!(
                    "#{idx} ICMPv6 TimeExceeded ({c:?}) {src_label} -> {dst_label}"
                ));
            }
            _ => {}
        },
        _ => {}
    }
}

fn sniff_is_pcapng(path: &Path) -> Result<bool> {
    let mut f = File::open(path)
        .map_err(|e| ToolError::Failed(format!("erro ao abrir '{}': {e}", path.display())))?;
    let mut magic = [0u8; 4];
    let n = f
        .read(&mut magic)
        .map_err(|e| ToolError::Failed(format!("erro ao ler cabeçalho pcap: {e}")))?;
    if n < 4 {
        return Err(ToolError::Failed(
            "arquivo muito curto para ser .pcap/.pcapng".into(),
        ));
    }
    Ok(magic == [0x0a, 0x0d, 0x0d, 0x0a])
}

fn analyze_pcap_file(path: &Path, filter: &PacketFilter, exec: &Exec<'_>) -> Result<CaptureStats> {
    let is_ng = sniff_is_pcapng(path)?;
    let file = BufReader::new(
        File::open(path)
            .map_err(|e| ToolError::Failed(format!("erro ao abrir '{}': {e}", path.display())))?,
    );
    let mut stats = CaptureStats {
        format: if is_ng { "pcapng" } else { "pcap" },
        ..Default::default()
    };

    if is_ng {
        let mut reader = PcapNGReader::new(READER_BUF_BYTES, file)
            .map_err(|e| ToolError::Failed(format!("pcapng inválido: {e:?}")))?;
        let mut if_meta: Vec<(Linktype, f64, i64)> = Vec::new();
        loop {
            if Cancel::is_cancelled(exec.cancel) {
                return Err(ToolError::Cancelled);
            }
            match reader.next() {
                Ok((offset, block)) => {
                    match block {
                        PcapBlockOwned::NG(Block::SectionHeader(_)) => {
                            if_meta.clear();
                        }
                        PcapBlockOwned::NG(Block::InterfaceDescription(idb)) => {
                            let res = idb.ts_resolution().unwrap_or(1_000_000) as f64;
                            if_meta.push((idb.linktype, res, idb.ts_offset()));
                        }
                        PcapBlockOwned::NG(Block::EnhancedPacket(epb)) => {
                            let (lt, res, off) = if_meta
                                .get(epb.if_id as usize)
                                .copied()
                                .unwrap_or((Linktype::ETHERNET, 1_000_000.0, 0));
                            let raw_u64 = ((u64::from(epb.ts_high)) << 32) | u64::from(epb.ts_low);
                            let ts = if res > 0.0 {
                                Some((raw_u64 as f64) / res + (off as f64))
                            } else {
                                None
                            };
                            let pkt = epb.packet_data();
                            record_packet(&mut stats, filter, lt, ts, epb.origlen, pkt);
                        }
                        PcapBlockOwned::NG(Block::SimplePacket(spb)) => {
                            let lt = if_meta.first().map_or(Linktype::ETHERNET, |m| m.0);
                            let blen = (spb.block_len1 as usize)
                                .saturating_sub(16)
                                .min(spb.data.len());
                            record_packet(
                                &mut stats,
                                filter,
                                lt,
                                None,
                                spb.origlen,
                                &spb.data[..blen],
                            );
                        }
                        _ => {}
                    }
                    reader.consume(offset);
                    if stats.total_seen >= filter.max_packets {
                        stats.truncated_by_limit = true;
                        break;
                    }
                }
                Err(PcapError::Eof) => break,
                Err(PcapError::Incomplete(_)) => {
                    let before = reader.data().len();
                    match reader.refill() {
                        Ok(()) => {
                            if reader.reader_exhausted() && reader.data().len() == before {
                                break;
                            }
                        }
                        Err(PcapError::Eof) => break,
                        Err(e) => {
                            return Err(ToolError::Failed(format!("erro lendo pcapng: {e:?}")))
                        }
                    }
                }
                Err(e) => return Err(ToolError::Failed(format!("erro analisando pcapng: {e:?}"))),
            }
        }
    } else {
        let mut reader = LegacyPcapReader::new(READER_BUF_BYTES, file)
            .map_err(|e| ToolError::Failed(format!("pcap inválido: {e:?}")))?;
        let mut linktype = Linktype::ETHERNET;
        let mut nsec_ts = false;
        loop {
            if Cancel::is_cancelled(exec.cancel) {
                return Err(ToolError::Cancelled);
            }
            match reader.next() {
                Ok((offset, block)) => {
                    match block {
                        PcapBlockOwned::LegacyHeader(hdr) => {
                            linktype = hdr.network;
                            nsec_ts = hdr.is_nanosecond_precision();
                        }
                        PcapBlockOwned::Legacy(pkt) => {
                            let frac = if nsec_ts { 1e-9 } else { 1e-6 };
                            let ts = Some(f64::from(pkt.ts_sec) + f64::from(pkt.ts_usec) * frac);
                            let cap = (pkt.caplen as usize).min(pkt.data.len());
                            record_packet(
                                &mut stats,
                                filter,
                                linktype,
                                ts,
                                pkt.origlen,
                                &pkt.data[..cap],
                            );
                        }
                        PcapBlockOwned::NG(_) => {}
                    }
                    reader.consume(offset);
                    if stats.total_seen >= filter.max_packets {
                        stats.truncated_by_limit = true;
                        break;
                    }
                }
                Err(PcapError::Eof) => break,
                Err(PcapError::Incomplete(_)) => {
                    let before = reader.data().len();
                    match reader.refill() {
                        Ok(()) => {
                            if reader.reader_exhausted() && reader.data().len() == before {
                                break;
                            }
                        }
                        Err(PcapError::Eof) => break,
                        Err(e) => return Err(ToolError::Failed(format!("erro lendo pcap: {e:?}"))),
                    }
                }
                Err(e) => return Err(ToolError::Failed(format!("erro analisando pcap: {e:?}"))),
            }
        }
    }

    Ok(stats)
}

fn port_service_hint(port: u16) -> &'static str {
    match port {
        22 => "SSH",
        53 => "DNS",
        67 | 68 => "DHCP",
        80 | 8080 => "HTTP",
        123 => "NTP",
        161 | 162 => "SNMP",
        179 => "BGP",
        443 | 8443 => "HTTPS/TLS",
        500 | 4500 => "IPsec/IKE",
        514 => "Syslog",
        51820 => "WireGuard",
        _ => "-",
    }
}

fn format_report(path: &Path, filter: &PacketFilter, stats: &CaptureStats) -> String {
    let duration = match (stats.first_ts, stats.last_ts) {
        (Some(a), Some(b)) if b >= a => format!("{:.3}s", b - a),
        _ => "n/d".into(),
    };
    let mut out = String::new();
    out.push_str(&format!(
        "Captura ({}) `{}`\n- Pacotes lidos: {} | Filtrados: {} | Erros L2/L3: {} | Bytes: {} | Duração: {}{}\n",
        stats.format,
        path.display(),
        stats.total_seen,
        stats.matched,
        stats.parse_errors,
        stats.total_bytes,
        duration,
        if stats.truncated_by_limit {
            format!(" [limite de {} pacotes atingido]", filter.max_packets)
        } else {
            String::new()
        }
    ));

    if !stats.vlan_ids.is_empty() {
        let vlans: Vec<String> = stats
            .vlan_ids
            .iter()
            .take(filter.top_n)
            .map(|(v, c)| format!("VLAN {v} ({c})"))
            .collect();
        out.push_str(&format!("- VLANs 802.1Q: {}\n", vlans.join(", ")));
    }

    out.push_str(&format!(
        "\nAnomalias NOC:\n- TCP SYN: {} | SYN-ACK: {} | RST: {} | Retransmissões seq: {} | Erros ICMP: {} | Erros DNS (RCODE!=0): {}\n",
        stats.tcp_syn,
        stats.tcp_syn_ack,
        stats.tcp_rst,
        stats.tcp_retransmissions,
        stats.icmp_errors,
        stats.dns_errors
    ));
    if !stats.anomaly_samples.is_empty() {
        for s in &stats.anomaly_samples {
            out.push_str(&format!("  * {s}\n"));
        }
    }

    if filter.anomalies_only {
        return out;
    }

    if !stats.protos.is_empty() {
        let mut protos: Vec<_> = stats.protos.iter().collect();
        protos.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let list: Vec<String> = protos
            .into_iter()
            .take(filter.top_n)
            .map(|(p, c)| format!("{p}: {c}"))
            .collect();
        out.push_str(&format!("\nProtocolos: {}\n", list.join(", ")));
    }

    if !stats.ports.is_empty() {
        let mut ports: Vec<_> = stats.ports.iter().collect();
        ports.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let list: Vec<String> = ports
            .into_iter()
            .take(filter.top_n)
            .map(|((l4, p), c)| format!("{l4}/{p} ({}): {c}", port_service_hint(*p)))
            .collect();
        out.push_str(&format!("Portas principais: {}\n", list.join(", ")));
    }

    if !stats.ip_bytes.is_empty() {
        let mut ips: Vec<_> = stats.ip_bytes.iter().collect();
        ips.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then_with(|| b.1 .0.cmp(&a.1 .0)));
        out.push_str("\nTop IPs (pacotes / bytes):\n");
        for (ip, (pkts, bytes)) in ips.into_iter().take(filter.top_n) {
            out.push_str(&format!("  - {ip}: {pkts} pkts / {bytes} bytes\n"));
        }
    }

    if !stats.flows.is_empty() {
        let mut flows: Vec<_> = stats.flows.iter().collect();
        flows.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then_with(|| b.1 .1.cmp(&a.1 .1)));
        out.push_str("\nTop Fluxos:\n");
        for (flow, (pkts, bytes)) in flows.into_iter().take(filter.top_n) {
            out.push_str(&format!("  - {flow}: {pkts} pkts / {bytes} bytes\n"));
        }
    }

    out
}

pub(super) fn net_pcap(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    if Cancel::is_cancelled(exec.cancel) {
        return Err(ToolError::Cancelled);
    }
    let path = ctx.resolve(str_arg(args, "path")?);
    if !path.is_file() {
        return Err(ToolError::BadArguments(format!(
            "arquivo não encontrado: {}",
            path.display()
        )));
    }
    let filter = PacketFilter::from_args(args)?;
    let stats = analyze_pcap_file(&path, &filter, exec)?;
    Ok(format_report(&path, &filter, &stats))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use etherparse::PacketBuilder;
    use serde_json::json;

    use super::*;
    use crate::Cancel;

    fn write_legacy_pcap(path: &Path, packets: &[Vec<u8>]) {
        let mut out = Vec::new();
        // Legacy little-endian PCAP global header (24 bytes):
        out.extend_from_slice(&0xa1b2_c3d4u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes()); // major
        out.extend_from_slice(&4u16.to_le_bytes()); // minor
        out.extend_from_slice(&0i32.to_le_bytes()); // thiszone
        out.extend_from_slice(&0u32.to_le_bytes()); // sigfigs
        out.extend_from_slice(&65535u32.to_le_bytes()); // snaplen
        out.extend_from_slice(&1u32.to_le_bytes()); // Linktype::ETHERNET
        for (idx, pkt) in packets.iter().enumerate() {
            let len = pkt.len() as u32;
            out.extend_from_slice(&(1_700_000_000u32 + idx as u32).to_le_bytes());
            out.extend_from_slice(&((idx as u32) * 1000).to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(pkt);
        }
        std::fs::write(path, out).unwrap();
    }

    fn write_pcapng(path: &Path, packets: &[Vec<u8>]) {
        fn push_block(buf: &mut Vec<u8>, btype: u32, body: &[u8]) {
            let pad = (4 - (body.len() % 4)) % 4;
            let total = (12 + body.len() + pad) as u32;
            buf.extend_from_slice(&btype.to_le_bytes());
            buf.extend_from_slice(&total.to_le_bytes());
            buf.extend_from_slice(body);
            buf.extend(std::iter::repeat_n(0u8, pad));
            buf.extend_from_slice(&total.to_le_bytes());
        }
        let mut out = Vec::new();
        // SHB: byte-order magic (0x1a2b3c4d), v1.0, section_len = -1
        let mut shb = Vec::new();
        shb.extend_from_slice(&0x1a2b_3c4du32.to_le_bytes());
        shb.extend_from_slice(&1u16.to_le_bytes());
        shb.extend_from_slice(&0u16.to_le_bytes());
        shb.extend_from_slice(&(-1i64).to_le_bytes());
        push_block(&mut out, 0x0a0d_0d0a, &shb);
        // IDB: linktype Ethernet (1), reserved 0, snaplen 65535
        let mut idb = Vec::new();
        idb.extend_from_slice(&1u16.to_le_bytes());
        idb.extend_from_slice(&0u16.to_le_bytes());
        idb.extend_from_slice(&65535u32.to_le_bytes());
        push_block(&mut out, 1, &idb);
        // EPBs
        for (idx, pkt) in packets.iter().enumerate() {
            let mut epb = Vec::new();
            let ts: u64 = 1_700_000_000_000_000 + (idx as u64) * 500_000;
            epb.extend_from_slice(&0u32.to_le_bytes()); // if_id
            epb.extend_from_slice(&((ts >> 32) as u32).to_le_bytes());
            epb.extend_from_slice(&(ts as u32).to_le_bytes());
            epb.extend_from_slice(&(pkt.len() as u32).to_le_bytes());
            epb.extend_from_slice(&(pkt.len() as u32).to_le_bytes());
            epb.extend_from_slice(pkt);
            push_block(&mut out, 6, &epb);
        }
        std::fs::write(path, out).unwrap();
    }

    fn build_tcp_eth(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        sport: u16,
        dport: u16,
        seq: u32,
        flags: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        let builder = PacketBuilder::ethernet2([1, 2, 3, 4, 5, 6], [6, 5, 4, 3, 2, 1])
            .ipv4(src_ip, dst_ip, 64)
            .tcp(sport, dport, seq, 65535);
        let mut out = Vec::with_capacity(builder.size(payload.len()));
        builder.write(&mut out, payload).unwrap();
        out[14 + 20 + 13] = flags;
        out
    }

    fn run_tool(args: Value) -> String {
        let dir = tempfile::tempdir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::AcceptEdits,
            dir.path(),
        );
        let ctx = CallCtx {
            workspace: dir.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let host = crate::Host::default();
        let cancel = Cancel::default();
        let exec = Exec {
            host: &host,
            cancel: &cancel,
            timeout: Duration::from_secs(10),
            deadline: Instant::now() + Duration::from_secs(10),
        };
        net_pcap(&args, &ctx, &exec).unwrap()
    }

    #[test]
    fn net_pcap_analyzes_legacy_and_pcapng_anomalies_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let pcap_path = dir.path().join("capture.pcap");
        let pcapng_path = dir.path().join("capture.pcapng");

        // 1 & 2: BGP :179 payload duplicado -> retransmissao TCP
        let p1 = build_tcp_eth(
            [10, 0, 0, 1],
            [10, 0, 0, 2],
            41000,
            179,
            5000,
            0,
            b"bgp-open",
        );
        let p2 = build_tcp_eth(
            [10, 0, 0, 1],
            [10, 0, 0, 2],
            41000,
            179,
            5000,
            0,
            b"bgp-open",
        );
        // 3: TCP RST na porta 443
        let p3 = build_tcp_eth([10, 0, 0, 2], [10, 0, 0, 1], 443, 52000, 9001, 0x04, &[]);
        // 4: DNS response com RCODE=3 (NXDOMAIN)
        let mut dns_nxdomain = vec![0u8; 12];
        dns_nxdomain[2] = 0x81; // QR=1
        dns_nxdomain[3] = 0x83; // RCODE=3 (NXDOMAIN)
        let dns_builder = PacketBuilder::ethernet2([1, 2, 3, 4, 5, 6], [6, 5, 4, 3, 2, 1])
            .ipv4([8, 8, 8, 8], [10, 0, 0, 1], 56)
            .udp(53, 55111);
        let mut p4 = Vec::new();
        dns_builder.write(&mut p4, &dns_nxdomain).unwrap();
        // 5: ICMPv4 Host Unreachable (type=3, code=1)
        let icmp_builder = PacketBuilder::ethernet2([1, 2, 3, 4, 5, 6], [6, 5, 4, 3, 2, 1])
            .ipv4([10, 0, 0, 254], [10, 0, 0, 1], 64)
            .icmpv4_raw(3, 1, [0; 4]);
        let mut p5 = Vec::new();
        icmp_builder.write(&mut p5, &[0u8; 8]).unwrap();

        let pkts = [p1, p2, p3, p4, p5];
        write_legacy_pcap(&pcap_path, &pkts);
        write_pcapng(&pcapng_path, &pkts);

        let full = run_tool(json!({ "path": pcap_path.to_string_lossy() }));
        assert!(full.contains("Pacotes lidos: 5 | Filtrados: 5"), "{full}");
        assert!(full.contains("RST: 1"), "{full}");
        assert!(full.contains("Retransmissões seq: 1"), "{full}");
        assert!(full.contains("Erros ICMP: 1"), "{full}");
        assert!(full.contains("Erros DNS (RCODE!=0): 1"), "{full}");
        assert!(full.contains("DNS NXDOMAIN"), "{full}");
        assert!(full.contains("tcp/179 (BGP)"), "{full}");

        let only_bgp = run_tool(json!({
            "path": pcap_path.to_string_lossy(),
            "filter_proto": "bgp"
        }));
        assert!(only_bgp.contains("Filtrados: 2"), "{only_bgp}");
        assert!(only_bgp.contains("Retransmissões seq: 1"), "{only_bgp}");
        assert!(only_bgp.contains("Erros DNS (RCODE!=0): 0"), "{only_bgp}");

        let ng = run_tool(json!({ "path": pcapng_path.to_string_lossy() }));
        assert!(ng.contains("Captura (pcapng)"), "{ng}");
        assert!(ng.contains("Pacotes lidos: 5 | Filtrados: 5"), "{ng}");
    }
}
