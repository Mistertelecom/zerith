//! Native pure-Rust async DNS diagnostic tool (`net_dns`) via `hickory-resolver`.
//!
//! Supports `A`, `AAAA`, `PTR` (auto-detected for IPs), `MX`, `TXT` (SPF/DMARC/DKIM hints),
//! `NS`, `SOA`, `CNAME`, `SRV`, `CAA`, `ALL`, custom upstream DNS (`IP` / `IP:PORT`),
//! DNS-over-HTTPS (`doh://cloudflare`, `doh://google`), DNS-over-TLS
//! (`dot://cloudflare`, `dot://google`), and multi-resolver propagation comparison
//! (`server: "compare"`).

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use hickory_resolver::config::{
    ConnectionConfig, NameServerConfig, ResolverConfig, CLOUDFLARE, GOOGLE,
};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::NetError;
use hickory_resolver::proto::rr::{IntoName, Name, RecordType};
use hickory_resolver::{Resolver, TokioResolver};
use serde_json::Value;
use zerith_providers::Cancel;

use super::{opt_str, str_arg, CallCtx, Exec, Result, ToolError};

fn dns_rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("zerith-dns")
            .enable_all()
            .build()
            .expect("zerith-dns tokio runtime")
    })
}

#[derive(Debug, Clone)]
pub(crate) struct DnsAnswerItem {
    pub record_type: String,
    pub ttl: u32,
    pub value: String,
}

#[derive(Debug, Clone)]
pub(crate) struct DnsQueryResult {
    pub resolver_label: String,
    pub elapsed_ms: u128,
    pub answers: std::result::Result<Vec<DnsAnswerItem>, String>,
}

fn ip_to_ptr_name(ip: IpAddr) -> Name {
    Name::from(ip)
}

fn parse_record_types(raw: Option<&str>, is_ip: bool) -> Result<(Vec<RecordType>, &'static str)> {
    let norm = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase);
    let label: &str = match norm.as_deref() {
        None => {
            return if is_ip {
                Ok((vec![RecordType::PTR], "PTR"))
            } else {
                Ok((vec![RecordType::A], "A"))
            };
        }
        Some("A") => return Ok((vec![RecordType::A], "A")),
        Some("AAAA") => return Ok((vec![RecordType::AAAA], "AAAA")),
        Some("PTR") => return Ok((vec![RecordType::PTR], "PTR")),
        Some("MX") => return Ok((vec![RecordType::MX], "MX")),
        Some("TXT") => return Ok((vec![RecordType::TXT], "TXT")),
        Some("NS") => return Ok((vec![RecordType::NS], "NS")),
        Some("SOA") => return Ok((vec![RecordType::SOA], "SOA")),
        Some("CNAME") => return Ok((vec![RecordType::CNAME], "CNAME")),
        Some("SRV") => return Ok((vec![RecordType::SRV], "SRV")),
        Some("CAA") => return Ok((vec![RecordType::CAA], "CAA")),
        Some("ALL") | Some("ANY") => {
            if is_ip {
                return Ok((vec![RecordType::PTR], "PTR"));
            }
            return Ok((
                vec![
                    RecordType::A,
                    RecordType::AAAA,
                    RecordType::CNAME,
                    RecordType::MX,
                    RecordType::NS,
                    RecordType::TXT,
                    RecordType::SOA,
                ],
                "ALL",
            ));
        }
        Some(other) => other,
    };
    Err(ToolError::BadArguments(format!(
        "record_type inválido `{label}` (use A, AAAA, PTR, MX, TXT, NS, SOA, CNAME, SRV, CAA ou ALL)"
    )))
}

fn build_resolver(server: &str, timeout_dur: Duration) -> Result<(TokioResolver, String)> {
    let trimmed = server.trim();
    let lower = trimmed.to_ascii_lowercase();
    let mut builder = if trimmed.is_empty() || lower == "system" {
        Resolver::builder_tokio()
            .map_err(|e| ToolError::Failed(format!("erro lendo DNS do sistema: {e}")))?
    } else if lower == "doh://cloudflare" || lower == "cloudflare-doh" {
        Resolver::builder_with_config(
            ResolverConfig::https(&CLOUDFLARE),
            TokioRuntimeProvider::default(),
        )
    } else if lower == "doh://google" || lower == "google-doh" {
        Resolver::builder_with_config(
            ResolverConfig::https(&GOOGLE),
            TokioRuntimeProvider::default(),
        )
    } else if lower == "dot://cloudflare" || lower == "cloudflare-dot" {
        Resolver::builder_with_config(
            ResolverConfig::tls(&CLOUDFLARE),
            TokioRuntimeProvider::default(),
        )
    } else if lower == "dot://google" || lower == "google-dot" {
        Resolver::builder_with_config(
            ResolverConfig::tls(&GOOGLE),
            TokioRuntimeProvider::default(),
        )
    } else {
        let (ip, port) = if let Ok(sock) = trimmed.parse::<SocketAddr>() {
            (sock.ip(), sock.port())
        } else if let Ok(ip) = trimmed.parse::<IpAddr>() {
            (ip, 53)
        } else {
            return Err(ToolError::BadArguments(format!(
                "server DNS inválido `{trimmed}` (use IP, IP:PORTA, `system`, `compare`, `doh://cloudflare`, `doh://google`, `dot://cloudflare` ou `dot://google`)"
            )));
        };
        let mut udp = ConnectionConfig::udp();
        udp.port = port;
        let mut tcp = ConnectionConfig::tcp();
        tcp.port = port;
        let ns = NameServerConfig::new(ip, true, vec![udp, tcp]);
        Resolver::builder_with_config(
            ResolverConfig::from_name_servers(vec![ns]),
            TokioRuntimeProvider::default(),
        )
    };

    let opts = builder.options_mut();
    opts.timeout = timeout_dur;
    opts.attempts = 1;
    let resolver = builder.build().map_err(|e| {
        ToolError::Failed(format!("falha configurando resolver DNS `{trimmed}`: {e}"))
    })?;

    let label = if trimmed.is_empty() {
        "system".to_string()
    } else {
        trimmed.to_string()
    };
    Ok((resolver, label))
}

fn format_resolve_error(err: &NetError) -> String {
    let msg = err.to_string();
    if msg.contains("no records found") || msg.contains("NXDomain") {
        format!("sem registros ({msg})")
    } else {
        msg
    }
}

async fn query_single_resolver(
    resolver: &TokioResolver,
    label: String,
    query_name: &Name,
    types: &[RecordType],
) -> DnsQueryResult {
    let t0 = Instant::now();
    let mut items = Vec::new();
    let mut first_err: Option<String> = None;

    for &rtype in types {
        match resolver.lookup(query_name.clone(), rtype).await {
            Ok(lookup) => {
                for rec in lookup.answers() {
                    if rec.record_type() == rtype || types.len() > 1 {
                        items.push(DnsAnswerItem {
                            record_type: rec.record_type().to_string(),
                            ttl: rec.ttl,
                            value: rec.data.to_string(),
                        });
                    }
                }
            }
            Err(e) => {
                if types.len() == 1 && first_err.is_none() {
                    first_err = Some(format_resolve_error(&e));
                }
            }
        }
    }

    let elapsed_ms = t0.elapsed().as_millis();
    let answers = if let Some(err) = first_err.filter(|_| items.is_empty()) {
        Err(err)
    } else {
        Ok(items)
    };
    DnsQueryResult {
        resolver_label: label,
        elapsed_ms,
        answers,
    }
}

fn collect_txt_hints(items: &[DnsAnswerItem]) -> Vec<&'static str> {
    let mut hints = Vec::new();
    for item in items {
        if item.record_type == "TXT" {
            let low = item.value.to_ascii_lowercase();
            if low.contains("v=spf1") && !hints.contains(&"SPF detectado (`v=spf1`)") {
                hints.push("SPF detectado (`v=spf1`)");
            }
            if low.contains("v=dmarc1") && !hints.contains(&"DMARC detectado (`v=DMARC1`)") {
                hints.push("DMARC detectado (`v=DMARC1`)");
            }
            if low.contains("v=dkim1") && !hints.contains(&"DKIM detectado (`v=DKIM1`)") {
                hints.push("DKIM detectado (`v=DKIM1`)");
            }
        }
    }
    hints
}

fn format_comparison_report(
    display_name: &str,
    type_label: &str,
    results: &[DnsQueryResult],
) -> String {
    let mut normalized_sets: Vec<BTreeSet<String>> = Vec::with_capacity(results.len());
    let mut out = format!("## Net DNS Compare (`{display_name}`, {type_label})\n\n");
    out.push_str("| Resolver | Tempo (ms) | Registros |\n|---|---|---|\n");
    for r in results {
        let mut set = BTreeSet::new();
        let val_str = match &r.answers {
            Ok(list) if list.is_empty() => "(vazio)".to_string(),
            Ok(list) => list
                .iter()
                .map(|a| {
                    let s = format!("{}={} (TTL {})", a.record_type, a.value, a.ttl);
                    set.insert(format!("{}={}", a.record_type, a.value));
                    s
                })
                .collect::<Vec<_>>()
                .join("; "),
            Err(e) => {
                set.insert(format!("ERR:{e}"));
                format!("erro: {e}")
            }
        };
        normalized_sets.push(set);
        out.push_str(&format!(
            "| `{}` | {} | {} |\n",
            r.resolver_label,
            r.elapsed_ms,
            val_str.replace('|', "\\|")
        ));
    }

    let consistent = normalized_sets.windows(2).all(|w| w[0] == w[1]);
    if consistent {
        out.push_str("\n**Status:** `CONSISTENTE` (todos os resolvedores concordam)\n");
    } else {
        out.push_str(
            "\n**Status:** `DIVERGENTE` (propagação incompleta ou split-horizon detectado)\n",
        );
    }
    out
}

pub(crate) fn compare_resolvers_sync(
    query_name: &Name,
    types: &[RecordType],
    servers: &[String],
    timeout_dur: Duration,
) -> Result<Vec<DnsQueryResult>> {
    let mut resolvers = Vec::with_capacity(servers.len());
    for srv in servers {
        resolvers.push(build_resolver(srv, timeout_dur)?);
    }
    Ok(dns_rt().block_on(async move {
        let mut set = Vec::with_capacity(resolvers.len());
        for (res, lbl) in resolvers {
            let qn = query_name.clone();
            let tps = types.to_vec();
            set.push(tokio::spawn(async move {
                query_single_resolver(&res, lbl, &qn, &tps).await
            }));
        }
        let mut results = Vec::with_capacity(set.len());
        for h in set {
            if let Ok(r) = h.await {
                results.push(r);
            }
        }
        results
    }))
}

pub(super) fn net_dns(args: &Value, _ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    if Cancel::is_cancelled(exec.cancel) {
        return Err(ToolError::Cancelled);
    }
    let raw_name = str_arg(args, "name")?;
    let trimmed_name = raw_name.trim();
    let parsed_ip = trimmed_name.parse::<IpAddr>().ok();
    let (types, type_label) =
        parse_record_types(opt_str(args, "record_type"), parsed_ip.is_some())?;

    let query_name = if let Some(ip) = parsed_ip {
        if types == [RecordType::PTR] {
            ip_to_ptr_name(ip)
        } else {
            return Err(ToolError::BadArguments(format!(
                "`{trimmed_name}` é um IP; para consulta reversa use record_type=`PTR` (ou omita)"
            )));
        }
    } else {
        trimmed_name.into_name().map_err(|e| {
            ToolError::BadArguments(format!("nome DNS inválido `{trimmed_name}`: {e}"))
        })?
    };

    let server = opt_str(args, "server").unwrap_or("system");
    let timeout_secs = args["timeout_secs"].as_u64().unwrap_or(5).clamp(1, 30);
    let timeout_dur = Duration::from_secs(timeout_secs);

    if server.trim().eq_ignore_ascii_case("compare") {
        let servers = vec![
            "system".to_string(),
            "1.1.1.1".to_string(),
            "8.8.8.8".to_string(),
        ];
        let results = compare_resolvers_sync(&query_name, &types, &servers, timeout_dur)?;
        return Ok(format_comparison_report(trimmed_name, type_label, &results));
    }

    let (resolver, label) = build_resolver(server, timeout_dur)?;
    let qn = query_name.clone();
    let tps = types.clone();
    let res =
        dns_rt().block_on(async move { query_single_resolver(&resolver, label, &qn, &tps).await });

    let mut out = format!(
        "## Net DNS (`{trimmed_name}`, {type_label})\n- **Resolver:** `{}` ({} ms)\n",
        res.resolver_label, res.elapsed_ms
    );
    match res.answers {
        Ok(items) if items.is_empty() => {
            out.push_str("- **Resultado:** nenhum registro retornado.\n");
        }
        Ok(items) => {
            out.push_str("\n| Tipo | TTL | Valor |\n|---|---|---|\n");
            for item in &items {
                out.push_str(&format!(
                    "| {} | {} | `{}` |\n",
                    item.record_type,
                    item.ttl,
                    item.value.replace('|', "\\|")
                ));
            }
            let hints = collect_txt_hints(&items);
            if !hints.is_empty() {
                out.push_str(&format!("\n- **Notas:** {}\n", hints.join("; ")));
            }
        }
        Err(e) => {
            out.push_str(&format!("- **Resultado:** {e}\n"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::net::UdpSocket;

    use hickory_resolver::proto::op::{Message, MessageType, OpCode, ResponseCode};
    use hickory_resolver::proto::rr::rdata::{A, PTR, TXT};
    use hickory_resolver::proto::rr::{RData, Record};

    async fn spawn_mock_dns(override_ip: [u8; 4]) -> SocketAddr {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok((len, peer)) = sock.recv_from(&mut buf).await {
                let Ok(req) = Message::from_vec(&buf[..len]) else {
                    continue;
                };
                let mut resp = Message::response(req.id, OpCode::Query);
                resp.metadata.message_type = MessageType::Response;
                resp.metadata.response_code = ResponseCode::NoError;
                resp.metadata.recursion_desired = req.recursion_desired;
                resp.metadata.recursion_available = true;
                for q in &req.queries {
                    resp.add_query(q.clone());
                    let qname = q.name().clone();
                    match q.query_type {
                        RecordType::A => {
                            let ip = Ipv4Addr::from(override_ip);
                            resp.add_answer(Record::from_rdata(qname, 120, RData::A(A(ip))));
                        }
                        RecordType::PTR => {
                            let target = "edge-gw.isp.local.".into_name().unwrap();
                            resp.add_answer(Record::from_rdata(
                                qname,
                                300,
                                RData::PTR(PTR(target)),
                            ));
                        }
                        RecordType::TXT => {
                            resp.add_answer(Record::from_rdata(
                                qname,
                                600,
                                RData::TXT(
                                    TXT::try_new(
                                        [b"v=spf1 include:_spf.isp.local -all".as_slice()]
                                            .into_iter(),
                                    )
                                    .unwrap(),
                                ),
                            ));
                        }
                        _ => {}
                    }
                }
                if let Ok(wire) = resp.to_vec() {
                    let _ = sock.send_to(&wire, peer).await;
                }
            }
        });
        addr
    }

    #[test]
    fn loopback_mock_dns_supports_a_auto_ptr_txt_spf_and_compare_divergence() {
        let (addr1, addr2) = dns_rt().block_on(async {
            (
                spawn_mock_dns([203, 0, 113, 10]).await,
                spawn_mock_dns([198, 51, 100, 20]).await,
            )
        });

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
            timeout: Duration::from_secs(5),
            deadline: Instant::now() + Duration::from_secs(5),
        };

        // 1. A lookup against mock DNS 1
        let a_out = net_dns(
            &serde_json::json!({"name": "pop.isp.local.", "record_type": "A", "server": addr1.to_string()}),
            &ctx,
            &exec,
        )
        .unwrap();
        assert!(a_out.contains("203.0.113.10"), "{a_out}");
        assert!(a_out.contains("120"), "{a_out}");

        // 2. Auto-PTR when input is an IP address and record_type is omitted
        let ptr_out = net_dns(
            &serde_json::json!({"name": "203.0.113.10", "server": addr1.to_string()}),
            &ctx,
            &exec,
        )
        .unwrap();
        assert!(ptr_out.contains("PTR"), "{ptr_out}");
        assert!(ptr_out.contains("edge-gw.isp.local"), "{ptr_out}");

        // 3. TXT lookup highlights SPF hint
        let txt_out = net_dns(
            &serde_json::json!({"name": "isp.local.", "record_type": "TXT", "server": addr1.to_string()}),
            &ctx,
            &exec,
        )
        .unwrap();
        assert!(txt_out.contains("v=spf1"), "{txt_out}");
        assert!(txt_out.contains("SPF detectado"), "{txt_out}");

        // 4. Compare consistent vs divergent mock servers
        let name = "pop.isp.local.".into_name().unwrap();
        let consistent = compare_resolvers_sync(
            &name,
            &[RecordType::A],
            &[addr1.to_string(), addr1.to_string()],
            Duration::from_secs(2),
        )
        .unwrap();
        let cons_report = format_comparison_report("pop.isp.local", "A", &consistent);
        assert!(cons_report.contains("CONSISTENTE"), "{cons_report}");

        let divergent = compare_resolvers_sync(
            &name,
            &[RecordType::A],
            &[addr1.to_string(), addr2.to_string()],
            Duration::from_secs(2),
        )
        .unwrap();
        let div_report = format_comparison_report("pop.isp.local", "A", &divergent);
        assert!(div_report.contains("DIVERGENTE"), "{div_report}");
        assert!(div_report.contains("203.0.113.10"), "{div_report}");
        assert!(div_report.contains("198.51.100.20"), "{div_report}");
    }
}
