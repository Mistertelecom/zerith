//! Pure-Rust TLS certificate inspector (`net_tls`) and IP/ASN/RDAP/RPKI
//! intelligence (`net_ip_intel`).
//!
//! Zero OpenSSL/C dependencies: `net_tls` uses `tokio-rustls`, `rustls` (`ring`),
//! `webpki-roots` and `x509-parser`; `net_ip_intel` uses `ipnet` offline
//! classification plus `ureq` JSON queries to RDAP / RIPEstat.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ipnet::IpNet;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::*;
use zerith_providers::Cancel;

use super::{opt_str, str_arg, CallCtx, Exec, Result, ToolError};

const DEFAULT_RDAP_BASE: &str = "https://rdap.org";
const DEFAULT_RIPESTAT_BASE: &str = "https://stat.ripe.net";

fn tls_rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("zerith-tls")
            .enable_all()
            .build()
            .expect("zerith-tls tokio runtime")
    })
}

#[derive(Debug, Clone)]
struct RecordedChain {
    chain_der: Vec<Vec<u8>>,
    verify_ok: bool,
    verify_error: Option<String>,
}

/// Custom verifier that records the full certificate chain AND the real
/// `WebPkiServerVerifier` outcome, while allowing the handshake to complete so
/// expired, self-signed, or hostname-mismatched certificates can still be
/// inspected cleanly.
#[derive(Debug)]
struct InspectCertVerifier {
    inner: Arc<WebPkiServerVerifier>,
    recorded: Arc<Mutex<Option<RecordedChain>>>,
}

impl ServerCertVerifier for InspectCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let mut chain_der = Vec::with_capacity(1 + intermediates.len());
        chain_der.push(end_entity.as_ref().to_vec());
        for c in intermediates {
            chain_der.push(c.as_ref().to_vec());
        }
        let check = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        let (verify_ok, verify_error) = match check {
            Ok(_) => (true, None),
            Err(e) => (false, Some(e.to_string())),
        };
        if let Ok(mut guard) = self.recorded.lock() {
            *guard = Some(RecordedChain {
                chain_der,
                verify_ok,
                verify_error,
            });
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedCertSummary {
    pub subject: String,
    pub issuer: String,
    pub serial: String,
    pub self_signed: bool,
    pub not_before: String,
    pub not_after: String,
    pub days_remaining: i64,
    pub expired: bool,
    pub expiring_soon: bool,
    pub sig_alg: String,
    pub sans: Vec<String>,
}

fn format_general_ip(bytes: &[u8]) -> Option<String> {
    if bytes.len() == 4 {
        let arr: [u8; 4] = bytes.try_into().ok()?;
        Some(Ipv4Addr::from(arr).to_string())
    } else if bytes.len() == 16 {
        let arr: [u8; 16] = bytes.try_into().ok()?;
        Some(Ipv6Addr::from(arr).to_string())
    } else {
        None
    }
}

pub(crate) fn parse_cert_der(der: &[u8], now_unix: i64) -> Result<ParsedCertSummary> {
    let (_, cert) = parse_x509_certificate(der)
        .map_err(|e| ToolError::Failed(format!("falha ao decodificar X.509 DER: {e}")))?;

    let subject = cert.subject().to_string();
    let issuer = cert.issuer().to_string();
    let self_signed = cert.subject() == cert.issuer();
    let serial = cert.tbs_certificate.raw_serial_as_string();
    let validity = cert.validity();
    let not_before_ts = validity.not_before.timestamp();
    let not_after_ts = validity.not_after.timestamp();
    let days_remaining = (not_after_ts - now_unix).div_euclid(86_400);
    let expired = now_unix > not_after_ts || now_unix < not_before_ts;
    let expiring_soon = !expired && days_remaining <= 30;

    let mut sans = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for g in &san.value.general_names {
            match g {
                GeneralName::DNSName(d) => sans.push(format!("DNS:{d}")),
                GeneralName::IPAddress(b) => {
                    if let Some(ip) = format_general_ip(b) {
                        sans.push(format!("IP:{ip}"));
                    }
                }
                GeneralName::RFC822Name(m) => sans.push(format!("email:{m}")),
                GeneralName::URI(u) => sans.push(format!("URI:{u}")),
                _ => {}
            }
        }
    }

    Ok(ParsedCertSummary {
        subject,
        issuer,
        serial,
        self_signed,
        not_before: validity.not_before.to_string(),
        not_after: validity.not_after.to_string(),
        days_remaining,
        expired,
        expiring_soon,
        sig_alg: cert.signature_algorithm.algorithm.to_id_string(),
        sans,
    })
}

async fn inspect_tls_async(
    host: &str,
    port: u16,
    sni: &str,
    timeout_dur: Duration,
) -> Result<String> {
    let mut roots = RootCertStore::empty();
    roots.roots = webpki_roots::TLS_SERVER_ROOTS.to_vec();
    // Intentionally use pure-Rust `ring` provider instead of `aws-lc-rs` (avoids C/NASM build deps).
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|e| ToolError::Failed(format!("erro criando verifier TLS: {e}")))?;
    let recorded = Arc::new(Mutex::new(None));
    let verifier = Arc::new(InspectCertVerifier {
        inner,
        recorded: recorded.clone(),
    });

    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ToolError::Failed(format!("erro configurando versões TLS: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();

    let server_name = ServerName::try_from(sni.to_string())
        .map_err(|_| ToolError::BadArguments(format!("SNI/hostname inválido: `{sni}`")))?;

    let t0 = Instant::now();
    let tcp = tokio::time::timeout(timeout_dur, TcpStream::connect((host, port)))
        .await
        .map_err(|_| ToolError::Timeout(timeout_dur))?
        .map_err(|e| ToolError::Failed(format!("falha TCP em {host}:{port}: {e}")))?;
    let tcp_ms = t0.elapsed().as_millis();

    let connector = TlsConnector::from(Arc::new(cfg));
    let tls_stream = tokio::time::timeout(timeout_dur, connector.connect(server_name, tcp))
        .await
        .map_err(|_| ToolError::Timeout(timeout_dur))?
        .map_err(|e| ToolError::Failed(format!("falha handshake TLS em {host}:{port}: {e}")))?;
    let total_ms = t0.elapsed().as_millis();

    let (_, conn) = tls_stream.get_ref();
    let proto = conn
        .protocol_version()
        .map_or_else(|| "n/d".into(), |v| format!("{v:?}"));
    let cipher = conn
        .negotiated_cipher_suite()
        .map_or_else(|| "n/d".into(), |c| format!("{:?}", c.suite()));

    let capture = recorded
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .ok_or_else(|| ToolError::Failed("servidor não apresentou certificado".into()))?;

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);

    let mut out = String::new();
    out.push_str(&format!(
        "TLS `{host}:{port}` (SNI: `{sni}`)\n- Protocolo: {proto} | Cipher: {cipher} | TCP: {tcp_ms}ms | Handshake: {total_ms}ms\n"
    ));
    if capture.verify_ok {
        out.push_str("- Validação PKI (webpki-roots + hostname): OK\n");
    } else {
        let msg = capture
            .verify_error
            .as_deref()
            .unwrap_or("falha desconhecida");
        out.push_str(&format!(
            "- Validação PKI (webpki-roots + hostname): FALHA ({msg})\n"
        ));
    }

    if let Some(leaf_der) = capture.chain_der.first() {
        let leaf = parse_cert_der(leaf_der, now_unix)?;
        let status_label = if leaf.expired {
            "EXPIRADO"
        } else if leaf.expiring_soon {
            "EXPIRA EM BREVE"
        } else {
            "VÁLIDO"
        };
        out.push_str(&format!(
            "\nCertificado Leaf ({status_label}):\n- Subject: {}\n- Issuer: {}\n- Serial: {} | Auto-assinado: {} | Alg OID: {}\n- Validade: {} -> {} ({} dias restantes)\n",
            leaf.subject,
            leaf.issuer,
            leaf.serial,
            if leaf.self_signed { "sim" } else { "não" },
            leaf.sig_alg,
            leaf.not_before,
            leaf.not_after,
            leaf.days_remaining
        ));
        if !leaf.sans.is_empty() {
            let preview: Vec<_> = leaf.sans.iter().take(20).cloned().collect();
            let extra = if leaf.sans.len() > 20 {
                format!(" (+{} SANs)", leaf.sans.len() - 20)
            } else {
                String::new()
            };
            out.push_str(&format!("- SANs: {}{extra}\n", preview.join(", ")));
        }
    }

    if capture.chain_der.len() > 1 {
        out.push_str(&format!(
            "\nCadeia enviada ({} certificados):\n",
            capture.chain_der.len()
        ));
        for (i, der) in capture.chain_der.iter().enumerate() {
            if let Ok(c) = parse_cert_der(der, now_unix) {
                out.push_str(&format!(
                    "  [{}] {} (Issuer: {}, até {})\n",
                    i, c.subject, c.issuer, c.not_after
                ));
            }
        }
    }

    Ok(out)
}

pub(super) fn net_tls(args: &Value, _ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    if Cancel::is_cancelled(exec.cancel) {
        return Err(ToolError::Cancelled);
    }
    let host = str_arg(args, "host")?.trim().to_string();
    if host.is_empty() {
        return Err(ToolError::BadArguments("host obrigatório".into()));
    }
    let port = args["port"]
        .as_u64()
        .map(|p| u16::try_from(p).map_err(|_| ToolError::BadArguments("port inválida".into())))
        .transpose()?
        .unwrap_or(443);
    let sni = opt_str(args, "sni")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&host)
        .to_string();
    let timeout_ms = args["timeout_ms"]
        .as_u64()
        .unwrap_or(8000)
        .clamp(500, 30_000);

    tls_rt().block_on(inspect_tls_async(
        &host,
        port,
        &sni,
        Duration::from_millis(timeout_ms),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IntelTarget {
    Ip(IpAddr),
    Prefix(IpNet),
    Asn(u32),
}

fn parse_intel_target(raw: &str) -> Result<IntelTarget> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(ToolError::BadArguments("target obrigatório".into()));
    }
    if let Ok(ip) = t.parse::<IpAddr>() {
        return Ok(IntelTarget::Ip(ip));
    }
    if let Ok(net) = t.parse::<IpNet>() {
        return Ok(IntelTarget::Prefix(net));
    }
    let upper = t.to_ascii_uppercase();
    let num_part = upper.strip_prefix("AS").unwrap_or(&upper);
    if !num_part.is_empty() && num_part.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(asn) = num_part.parse::<u32>() {
            return Ok(IntelTarget::Asn(asn));
        }
    }
    Err(ToolError::BadArguments(format!(
        "target `{t}` inválido (use IP, CIDR como 1.1.1.0/24 ou ASN como AS13335)"
    )))
}

pub(crate) fn classify_special_ip(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return Some("Loopback IPv4 (127.0.0.0/8, RFC 1122)");
            }
            if v4.is_private() {
                return Some("IP Privado RFC 1918 (não roteável na Internet pública)");
            }
            if v4.is_link_local() {
                return Some("Link-Local IPv4 (169.254.0.0/16, RFC 3927)");
            }
            if v4.is_multicast() {
                return Some("Multicast IPv4 (224.0.0.0/4)");
            }
            if v4.is_unspecified() || v4.is_broadcast() {
                return Some("Reservado / Broadcast / Não especificado");
            }
            let cgnat: IpNet = "100.64.0.0/10".parse().expect("valid static cidr");
            if cgnat.contains(&ip) {
                return Some("CGNAT / Shared Address Space (100.64.0.0/10, RFC 6598)");
            }
            let bench: IpNet = "198.18.0.0/15".parse().expect("valid static cidr");
            if bench.contains(&ip) {
                return Some("Benchmarking (198.18.0.0/15, RFC 2544)");
            }
            if v4.is_documentation() {
                return Some("TEST-NET / Documentação (RFC 5737)");
            }
            None
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return Some("Loopback IPv6 (::1)");
            }
            if v6.is_unspecified() {
                return Some("Não especificado (::)");
            }
            if v6.is_unicast_link_local() {
                return Some("Link-Local IPv6 (fe80::/10)");
            }
            if v6.is_unique_local() {
                return Some("Unique Local Address / ULA IPv6 (fc00::/7, RFC 4193)");
            }
            if v6.is_multicast() {
                return Some("Multicast IPv6 (ff00::/8)");
            }
            let doc6: IpNet = "2001:db8::/32".parse().expect("valid static cidr6");
            if doc6.contains(&ip) {
                return Some("Documentação IPv6 (2001:db8::/32, RFC 3849)");
            }
            None
        }
    }
}

fn fetch_json(agent: &ureq::Agent, url: &str) -> std::result::Result<Value, String> {
    let resp = agent
        .get(url)
        .set("Accept", "application/json, application/rdap+json")
        .set("User-Agent", "zerith-noc/0.4")
        .call()
        .map_err(|e| format!("HTTP erro em {url}: {e}"))?;
    resp.into_json::<Value>()
        .map_err(|e| format!("JSON inválido de {url}: {e}"))
}

fn extract_rdap_entity_info(rdap: &Value) -> (Option<String>, Option<String>) {
    let mut org = None;
    let mut abuse = None;
    if let Some(entities) = rdap["entities"].as_array() {
        for ent in entities {
            let roles: Vec<&str> = ent["roles"]
                .as_array()
                .map(|r| r.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if let Some(vcard) = ent["vcardArray"].get(1).and_then(Value::as_array) {
                for item in vcard {
                    let Some(arr) = item.as_array() else {
                        continue;
                    };
                    let key = arr.first().and_then(Value::as_str).unwrap_or("");
                    let val = arr.get(3).and_then(Value::as_str);
                    if key == "fn" && org.is_none() {
                        if let Some(v) = val {
                            if !v.trim().is_empty() {
                                org = Some(v.trim().to_string());
                            }
                        }
                    }
                    if key == "email" && (roles.contains(&"abuse") || abuse.is_none()) {
                        if let Some(v) = val {
                            if !v.trim().is_empty() {
                                abuse = Some(v.trim().to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    (org, abuse)
}

fn query_ip_intel_with_urls(
    raw_target: &str,
    include_rpki: bool,
    timeout_dur: Duration,
    rdap_base: &str,
    ripestat_base: &str,
) -> Result<String> {
    let target = parse_intel_target(raw_target)?;

    match &target {
        IntelTarget::Ip(ip) => {
            if let Some(special) = classify_special_ip(*ip) {
                return Ok(format!(
                    "IP Intel `{ip}` (classificação offline)\n- Escopo: Não-público / Especial\n- Categoria: {special}\n- Observação: nenhuma consulta RDAP/RPKI externa necessária."
                ));
            }
        }
        IntelTarget::Prefix(net) => {
            if let Some(special) = classify_special_ip(net.addr()) {
                return Ok(format!(
                    "IP Intel `{net}` (classificação offline)\n- Escopo: Não-público / Especial\n- Categoria: {special}\n- Range: {} .. {}\n- Observação: nenhuma consulta RDAP/RPKI externa necessária.",
                    net.network(),
                    net.broadcast()
                ));
            }
        }
        IntelTarget::Asn(_) => {}
    }

    let agent = ureq::AgentBuilder::new().timeout(timeout_dur).build();
    let rdap_base = rdap_base.trim_end_matches('/');
    let ripestat_base = ripestat_base.trim_end_matches('/');

    let (rdap_url, resource_param) = match &target {
        IntelTarget::Ip(ip) => (format!("{rdap_base}/ip/{ip}"), ip.to_string()),
        IntelTarget::Prefix(net) => (format!("{rdap_base}/ip/{net}"), net.to_string()),
        IntelTarget::Asn(asn) => (format!("{rdap_base}/autnum/{asn}"), format!("AS{asn}")),
    };

    let mut out = format!("IP/ASN Intel `{raw_target}`\n");
    let mut rdap_ok = false;

    match fetch_json(&agent, &rdap_url) {
        Ok(rdap) => {
            rdap_ok = true;
            let handle = rdap["handle"].as_str().unwrap_or("-");
            let name = rdap["name"].as_str().unwrap_or("-");
            let country = rdap["country"].as_str().unwrap_or("-");
            let rir = rdap["port43"].as_str().unwrap_or("-");
            let (org, abuse) = extract_rdap_entity_info(&rdap);
            out.push_str(&format!(
                "- RDAP: handle `{handle}` | nome `{name}` | país `{country}` | RIR/whois `{rir}`\n"
            ));
            if let (Some(s), Some(e)) = (rdap["startAddress"].as_str(), rdap["endAddress"].as_str())
            {
                out.push_str(&format!("- Range RDAP: {s} -> {e}\n"));
            }
            if let Some(cidrs) = rdap["cidr0_cidrs"].as_array() {
                let list: Vec<String> = cidrs
                    .iter()
                    .filter_map(|c| {
                        let p = c["v4prefix"].as_str().or_else(|| c["v6prefix"].as_str())?;
                        let len = c["length"].as_u64()?;
                        Some(format!("{p}/{len}"))
                    })
                    .collect();
                if !list.is_empty() {
                    out.push_str(&format!("- CIDRs RDAP: {}\n", list.join(", ")));
                }
            }
            if org.is_some() || abuse.is_some() {
                out.push_str(&format!(
                    "- Titular: {} | Contato abuse: {}\n",
                    org.as_deref().unwrap_or("-"),
                    abuse.as_deref().unwrap_or("-")
                ));
            }
        }
        Err(e) => {
            out.push_str(&format!("- RDAP: indisponível ({e})\n"));
        }
    }

    let mut resolved_asn: Option<String> = None;
    let mut resolved_prefix: Option<String> = match &target {
        IntelTarget::Prefix(net) => Some(net.to_string()),
        _ => None,
    };

    if matches!(target, IntelTarget::Ip(_) | IntelTarget::Prefix(_)) {
        let net_info_url =
            format!("{ripestat_base}/data/network-info/data.json?resource={resource_param}");
        match fetch_json(&agent, &net_info_url) {
            Ok(ni) => {
                let prefix = ni["data"]["prefix"].as_str().map(str::to_string);
                let asns: Vec<String> = ni["data"]["asns"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| {
                                v.as_str()
                                    .map(str::to_string)
                                    .or_else(|| v.as_u64().map(|n| n.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if resolved_prefix.is_none() {
                    resolved_prefix = prefix.clone();
                }
                if let Some(first) = asns.first() {
                    resolved_asn = Some(first.clone());
                }
                let asn_fmt = if asns.is_empty() {
                    "nenhum anunciado".to_string()
                } else {
                    asns.iter()
                        .map(|a| format!("AS{}", a.trim_start_matches("AS")))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                out.push_str(&format!(
                    "- BGP / RIPEstat: prefixo `{}` | ASN origem: {asn_fmt}\n",
                    prefix.as_deref().unwrap_or("-")
                ));
            }
            Err(e) => {
                out.push_str(&format!("- BGP / RIPEstat: indisponível ({e})\n"));
            }
        }
    } else if !rdap_ok {
        return Err(ToolError::Failed(format!(
            "falha ao consultar ASN `{raw_target}` via RDAP"
        )));
    }

    if include_rpki {
        if let (Some(asn), Some(prefix)) = (resolved_asn.as_deref(), resolved_prefix.as_deref()) {
            let clean_asn = asn.trim_start_matches("AS");
            let rpki_url = format!(
                "{ripestat_base}/data/rpki-validation/data.json?resource={clean_asn}&prefix={prefix}"
            );
            match fetch_json(&agent, &rpki_url) {
                Ok(rv) => {
                    let status = rv["data"]["status"].as_str().unwrap_or("unknown");
                    let roas = rv["data"]["validating_roas"]
                        .as_array()
                        .map(|a| a.len())
                        .unwrap_or(0);
                    out.push_str(&format!(
                        "- RPKI (ROA validation para AS{clean_asn} / {prefix}): **{status}** ({roas} ROA(s))\n"
                    ));
                }
                Err(e) => {
                    out.push_str(&format!("- RPKI: indisponível ({e})\n"));
                }
            }
        }
    }

    Ok(out)
}

pub(super) fn net_ip_intel(args: &Value, _ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    if Cancel::is_cancelled(exec.cancel) {
        return Err(ToolError::Cancelled);
    }
    let target = str_arg(args, "target")?;
    let include_rpki = args["include_rpki"].as_bool().unwrap_or(true);
    let timeout_ms = args["timeout_ms"]
        .as_u64()
        .unwrap_or(8000)
        .clamp(500, 30_000);
    query_ip_intel_with_urls(
        target,
        include_rpki,
        Duration::from_millis(timeout_ms),
        DEFAULT_RDAP_BASE,
        DEFAULT_RIPESTAT_BASE,
    )
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use serde_json::json;

    use super::*;
    use crate::Cancel;

    fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = content.len();
        if len < 128 {
            out.push(len as u8);
        } else {
            let mut bytes = Vec::new();
            let mut n = len;
            while n > 0 {
                bytes.push((n & 0xff) as u8);
                n >>= 8;
            }
            bytes.reverse();
            out.push(0x80 | (bytes.len() as u8));
            out.extend_from_slice(&bytes);
        }
        out.extend_from_slice(content);
        out
    }

    fn build_minimal_x509_der() -> Vec<u8> {
        // OID sha256WithRSAEncryption: 1.2.840.113549.1.1.11 + NULL
        let sha256_rsa_oid = [
            0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00,
        ];
        let alg_id = der_tlv(0x30, &sha256_rsa_oid);

        let build_rdn = |cn: &str| -> Vec<u8> {
            let mut atv = vec![0x06, 0x03, 0x55, 0x04, 0x03]; // OID 2.5.4.3 (CN)
            atv.extend(der_tlv(0x0c, cn.as_bytes())); // UTF8String
            let seq = der_tlv(0x30, &atv);
            let set = der_tlv(0x31, &seq);
            der_tlv(0x30, &set)
        };

        let issuer = build_rdn("ISP Root CA");
        let subject = build_rdn("bng-01.isp.local");

        // Validity: 2026-01-01 .. 2027-06-01 (UTCTime)
        let mut val_body = der_tlv(0x17, b"260101000000Z");
        val_body.extend(der_tlv(0x17, b"270601000000Z"));
        let validity = der_tlv(0x30, &val_body);

        // SPKI placeholder (rsaEncryption OID + dummy BIT STRING)
        let rsa_oid = [
            0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
        ];
        let mut spki_body = der_tlv(0x30, &rsa_oid);
        spki_body.extend(der_tlv(0x03, &[0x00, 0x30, 0x00]));
        let spki = der_tlv(0x30, &spki_body);

        // Extension [3] EXPLICIT -> SEQUENCE of Extension (SAN 2.5.29.17)
        let mut gns = der_tlv(0x82, b"bng-01.isp.local"); // dNSName [2]
        gns.extend(der_tlv(0x87, &[192, 0, 2, 10])); // iPAddress [7]
        let san_val = der_tlv(0x30, &gns);
        let mut ext_body = vec![0x06, 0x03, 0x55, 0x1d, 0x11]; // OID 2.5.29.17
        ext_body.extend(der_tlv(0x04, &san_val));
        let ext = der_tlv(0x30, &ext_body);
        let exts_seq = der_tlv(0x30, &ext);
        let exts_tagged = der_tlv(0xa3, &exts_seq);

        let mut tbs_body = Vec::new();
        tbs_body.extend(der_tlv(0xa0, &[0x02, 0x01, 0x02])); // v3 (2)
        tbs_body.extend(der_tlv(0x02, &[0x01, 0x2a])); // serial 298
        tbs_body.extend(&alg_id);
        tbs_body.extend(&issuer);
        tbs_body.extend(&validity);
        tbs_body.extend(&subject);
        tbs_body.extend(&spki);
        tbs_body.extend(&exts_tagged);
        let tbs = der_tlv(0x30, &tbs_body);

        let mut cert_body = tbs;
        cert_body.extend(&alg_id);
        cert_body.extend(der_tlv(0x03, &[0x00, 0xaa, 0xbb]));
        der_tlv(0x30, &cert_body)
    }

    #[test]
    fn parse_x509_der_extracts_subject_issuer_validity_and_sans() {
        let der = build_minimal_x509_der();
        // 2026-06-01T00:00:00Z = 1780272000
        let summary = parse_cert_der(&der, 1_780_272_000).unwrap();
        assert!(
            summary.subject.contains("CN=bng-01.isp.local"),
            "{summary:?}"
        );
        assert!(summary.issuer.contains("CN=ISP Root CA"), "{summary:?}");
        assert!(!summary.self_signed);
        assert!(!summary.expired);
        assert!(summary.days_remaining > 300);
        assert!(summary.sans.contains(&"DNS:bng-01.isp.local".to_string()));
        assert!(summary.sans.contains(&"IP:192.0.2.10".to_string()));
    }

    #[test]
    fn net_ip_intel_classifies_private_and_cgnat_offline() {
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

        let cgnat = net_ip_intel(&json!({ "target": "100.64.12.5" }), &ctx, &exec).unwrap();
        assert!(cgnat.contains("RFC 6598"), "{cgnat}");

        let rfc1918 = net_ip_intel(&json!({ "target": "192.168.88.0/24" }), &ctx, &exec).unwrap();
        assert!(rfc1918.contains("RFC 1918"), "{rfc1918}");

        let bad = net_ip_intel(&json!({ "target": "not-an-ip" }), &ctx, &exec);
        assert!(bad.is_err());
    }

    #[test]
    fn net_ip_intel_queries_rdap_and_rpki_against_loopback_mock() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if first_line.contains("/ip/1.1.1.1") {
                    serde_json::json!({
                        "handle": "NET-1-1-1-0-1",
                        "name": "APNIC-LABS",
                        "country": "AU",
                        "port43": "whois.apnic.net",
                        "startAddress": "1.1.1.0",
                        "endAddress": "1.1.1.255",
                        "cidr0_cidrs": [{ "v4prefix": "1.1.1.0", "length": 24 }],
                        "entities": [{
                            "roles": ["registrant", "abuse"],
                            "vcardArray": ["vcard", [
                                ["fn", {}, "text", "Cloudflare Research"],
                                ["email", {}, "text", "abuse@cloudflare.com"]
                            ]]
                        }]
                    })
                } else if first_line.contains("network-info") {
                    serde_json::json!({
                        "data": {
                            "prefix": "1.1.1.0/24",
                            "asns": ["13335"]
                        }
                    })
                } else {
                    serde_json::json!({
                        "data": {
                            "status": "valid",
                            "validating_roas": [{ "origin": "13335", "prefix": "1.1.1.0/24" }]
                        }
                    })
                };
                let payload = body.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}");
        let report =
            query_ip_intel_with_urls("1.1.1.1", true, Duration::from_secs(5), &base, &base)
                .unwrap();
        handle.join().unwrap();

        assert!(report.contains("APNIC-LABS"), "{report}");
        assert!(report.contains("Cloudflare Research"), "{report}");
        assert!(report.contains("abuse@cloudflare.com"), "{report}");
        assert!(report.contains("AS13335"), "{report}");
        assert!(report.contains("**valid** (1 ROA(s))"), "{report}");
    }
}
