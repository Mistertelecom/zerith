//! `zerith mobile serve|pair|status`: backend do app móvel do Zerith.
//!
//! - `serve` sobe a API local (loopback) e o conector de gateway; fica rodando.
//! - `pair` pede um código de pareamento à API local e imprime código, URL,
//!   deep link `zerith://pair?d=…` e um QR para o terminal.
//! - `status` consulta a API local e mostra saúde + estado do conector.
//!
//! A lógica (HTTP, runtime, conector, QR) vive no crate `zerith-mobile`; este
//! módulo só faz parsing de flags e apresentação.

use std::error::Error;

use zerith_core::Paths;
use zerith_mobile::config::{MobileConfig, DEFAULT_BIND};
use zerith_mobile::pairing::pairing_display;
use zerith_mobile::server::{error_from_body, local_request};
use zerith_mobile::util::{format_pair_code, pairing_deep_link};

type Res = Result<(), Box<dyn Error>>;

const USAGE: &str = "\
Uso: zerith mobile <comando> [opções]

Comandos:
  serve   [--bind 127.0.0.1:8787] [--workspace PATH] [--gateway URL]
          [--token TOKEN] [--name \"PC-Marina\"]
          Sobe a API local (somente loopback) e o conector de gateway. Fica rodando.
          Precedência: flags > variáveis ZERITH_MOBILE_* > <raiz>/mobile.toml.
  pair    [--server http://127.0.0.1:8787]
          Gera um código de pareamento no gateway e imprime código, URL,
          deep link zerith://pair?d=... e QR para o terminal.
  status  [--server http://127.0.0.1:8787]
          Mostra a saúde da API local e o estado do conector de gateway.

Variáveis: ZERITH_MOBILE_GATEWAY, ZERITH_MOBILE_TOKEN, ZERITH_MOBILE_NAME,
ZERITH_MOBILE_BIND, ZERITH_MOBILE_WORKSPACE, ZERITH_MOBILE_SERVER.";

pub fn run(paths: &Paths, args: &[String]) -> Res {
    let sub = args.get(1).map(String::as_str).unwrap_or("");
    match sub {
        "" | "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        "serve" => serve_cmd(paths, &args[2..]),
        "pair" => pair_cmd(paths, &args[2..]),
        "status" => status_cmd(paths, &args[2..]),
        other => Err(format!("comando mobile desconhecido: {other}\n\n{USAGE}").into()),
    }
}

/// Splits `--flag value` / `--flag=value` pairs. Only the flags listed in
/// `allowed` are accepted; a missing value is an error.
fn parse_flags(args: &[String], allowed: &[&str]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-h" || a == "--help" {
            out.push(("--help".to_string(), String::new()));
            i += 1;
            continue;
        }
        let Some(name) = a.strip_prefix("--") else {
            return Err(format!("argumento inesperado: {a:?}"));
        };
        let (key, value) = match name.split_once('=') {
            Some((k, v)) => (format!("--{k}"), v.to_string()),
            None => {
                let key = format!("--{name}");
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(format!("faltou o valor de {key}"));
                };
                (key, v.clone())
            }
        };
        if !allowed.contains(&key.as_str()) {
            return Err(format!("opção desconhecida: {key}"));
        }
        out.push((key, value));
        i += 1;
    }
    Ok(out)
}

fn flag<'a>(flags: &'a [(String, String)], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn print_help_if(flags: &[(String, String)]) -> bool {
    flags.iter().any(|(k, _)| k == "--help")
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

// ---------------------------------------------------------------------------
// serve
// ---------------------------------------------------------------------------

fn serve_cmd(paths: &Paths, args: &[String]) -> Res {
    let flags = parse_flags(
        args,
        &["--bind", "--workspace", "--gateway", "--token", "--name"],
    )?;
    if print_help_if(&flags) {
        println!("{USAGE}");
        return Ok(());
    }
    let flags_cfg = MobileConfig {
        gateway: flag(&flags, "--gateway").map(str::to_string),
        token: flag(&flags, "--token").map(str::to_string),
        name: flag(&flags, "--name").map(str::to_string),
        bind: flag(&flags, "--bind").map(str::to_string),
        workspace: flag(&flags, "--workspace").map(std::path::PathBuf::from),
    };
    let config = MobileConfig::load(paths.root(), &flags_cfg, |k| std::env::var(k).ok())
        .map_err(|e| -> Box<dyn Error> { e.into() })?;
    zerith_mobile::server::serve(paths.clone(), config)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// pair / status: base URL of the local API
// ---------------------------------------------------------------------------

fn server_base(paths: &Paths, args: &[String]) -> Result<String, String> {
    let flags = parse_flags(args, &["--server"])?;
    if print_help_if(&flags) {
        return Ok(String::new());
    }
    let base = match flag(&flags, "--server")
        .map(str::to_string)
        .or_else(|| env_nonempty("ZERITH_MOBILE_SERVER"))
    {
        Some(b) => b,
        None => {
            // Follow the bind of mobile.toml when there is one; a malformed
            // file is reported by `serve`, here we fall back to the default.
            let bind = MobileConfig::from_file(paths.root())
                .ok()
                .and_then(|c| c.bind)
                .unwrap_or_else(|| DEFAULT_BIND.to_string());
            format!("http://{}", bind.trim())
        }
    };
    let base = base.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return Err("--server não pode ser vazio".to_string());
    }
    let base = if base.starts_with("http://") || base.starts_with("https://") {
        base
    } else {
        format!("http://{base}")
    };
    Ok(base)
}

// ---------------------------------------------------------------------------
// pair
// ---------------------------------------------------------------------------

fn pair_cmd(paths: &Paths, args: &[String]) -> Res {
    let flags = parse_flags(args, &["--server"])?;
    if print_help_if(&flags) {
        println!("{USAGE}");
        return Ok(());
    }
    let base = server_base(paths, args)?;
    let url = format!("{base}/v1/pairing");
    let (status, body) = local_request("POST", &url, None).map_err(|e| -> Box<dyn Error> {
        format!(
            "não foi possível falar com a API local em {base}: {e}\nO `zerith mobile serve` está rodando nesse endereço? Use --server para apontar outro."
        )
        .into()
    })?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "não foi possível gerar o código de pareamento: {}",
            error_from_body(status, &body)
        )
        .into());
    }
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| -> Box<dyn Error> {
        format!("resposta inválida da API local: {e}").into()
    })?;
    let code = v
        .get("code")
        .and_then(|c| c.as_str())
        .ok_or("a API local não devolveu o código de pareamento")?
        .to_string();
    let gateway_url = v
        .get("gatewayUrl")
        .and_then(|c| c.as_str())
        .ok_or("a API local não devolveu a URL do gateway")?
        .to_string();
    let deep_link = v
        .get("deepLink")
        .and_then(|c| c.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| pairing_deep_link(&gateway_url, &code));
    let expires_in = v.get("expiresIn").and_then(|c| c.as_u64()).unwrap_or(0);
    let expires_at = v.get("expiresAt").and_then(|c| c.as_i64()).unwrap_or(0);

    print_pairing(&code, &gateway_url, &deep_link, expires_in, expires_at);
    Ok(())
}

fn print_pairing(code: &str, gateway_url: &str, deep_link: &str, expires_in: u64, expires_at: i64) {
    println!("Código de pareamento: {}", format_pair_code(code));
    println!("Gateway:              {gateway_url}");
    let expires = if expires_in > 0 {
        let mins = expires_in as f64 / 60.0;
        format!(
            "{mins:.0} min ({expires_in} s) — até {}",
            format_utc(expires_at)
        )
    } else if expires_at > 0 {
        format!("até {}", format_utc(expires_at))
    } else {
        "5 min".to_string()
    };
    println!("Validade:             {expires}");
    println!("Deep link:            {deep_link}");
    // The deep link is the source of truth; the QR is a convenience. If the
    // terminal cannot render it, pairing still works through the link/code.
    match pairing_display(code, gateway_url, deep_link) {
        Ok(d) => {
            println!();
            println!("Escaneie o QR abaixo no app (ou abra o deep link):");
            println!();
            println!("{}", d.qr.trim_end());
        }
        Err(e) => {
            println!();
            println!("Aviso: {e}. Use o deep link ou digite a URL e o código no app.");
        }
    }
    println!();
    println!("No app: escaneie o QR, abra o deep link ou informe a URL do gateway e o código.");
    println!("O código é de uso único e expira em poucos minutos.");
}

/// `YYYY-MM-DD HH:MM:SS UTC` for an epoch in milliseconds (0/invalid -> `-`).
fn format_utc(ms: i64) -> String {
    if ms <= 0 {
        return "-".to_string();
    }
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mth <= 2 { y + 1 } else { y };
    format!("{y:04}-{mth:02}-{d:02} {h:02}:{m:02}:{s:02} UTC")
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

fn status_cmd(paths: &Paths, args: &[String]) -> Res {
    let flags = parse_flags(args, &["--server"])?;
    if print_help_if(&flags) {
        println!("{USAGE}");
        return Ok(());
    }
    let base = server_base(paths, args)?;
    let health_url = format!("{base}/v1/health");
    let (status, body) = local_request("GET", &health_url, None).map_err(|e| -> Box<dyn Error> {
        format!(
            "API local não respondeu em {base}: {e}\nRode `zerith mobile serve` (ou use --server para apontar outro endereço)."
        )
        .into()
    })?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "API local respondeu com erro: {}",
            error_from_body(status, &body)
        )
        .into());
    }
    let health: serde_json::Value = serde_json::from_str(&body).map_err(|e| -> Box<dyn Error> {
        format!("resposta inválida de /v1/health: {e}").into()
    })?;
    let s = |v: &serde_json::Value, k: &str| -> String {
        match v.get(k) {
            Some(serde_json::Value::String(x)) => x.clone(),
            Some(serde_json::Value::Bool(b)) => b.to_string(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => "-".to_string(),
        }
    };
    println!("API local:      {base}");
    println!(
        "Saúde:          {} — {} {} (protocolo {})",
        if health.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            "ok"
        } else {
            "degradada"
        },
        s(&health, "name"),
        s(&health, "version"),
        s(&health, "protocol"),
    );
    println!(
        "Máquina:        {} ({})",
        s(&health, "hostname"),
        s(&health, "os")
    );
    println!("Workspace:      {}", s(&health, "workspace"));
    println!(
        "Hora do serve:  {}",
        format_utc(health.get("time").and_then(|v| v.as_i64()).unwrap_or(0))
    );

    let conn_url = format!("{base}/v1/connector");
    match local_request("GET", &conn_url, None) {
        Ok((st, b)) if (200..300).contains(&st) => {
            if let Ok(c) = serde_json::from_str::<serde_json::Value>(&b) {
                print_connector(&c);
                return Ok(());
            }
            println!("Conector:       (resposta inválida da API local)");
        }
        Ok((st, b)) => {
            println!(
                "Conector:       (não foi possível consultar: {})",
                error_from_body(st, &b)
            );
        }
        Err(e) => {
            println!("Conector:       (não foi possível consultar: {e})");
        }
    }
    Ok(())
}

fn print_connector(c: &serde_json::Value) {
    let s = |k: &str| -> String {
        match c.get(k) {
            Some(serde_json::Value::String(x)) => x.clone(),
            Some(serde_json::Value::Bool(b)) => b.to_string(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => "-".to_string(),
        }
    };
    let configured = c
        .get("configured")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !configured {
        println!("Conector:       não configurado");
        println!("                defina gateway e token em mobile.toml ou nas flags do serve (--gateway/--token)");
        return;
    }
    let online = c.get("online").and_then(|v| v.as_bool()).unwrap_or(false);
    println!(
        "Conector:       {} — gateway {}",
        if online { "online" } else { "offline" },
        s("gateway")
    );
    println!("  agente:       {}", s("agentName"));
    let last_ok = c.get("lastOkAt").and_then(|v| v.as_i64()).unwrap_or(0);
    println!(
        "  último poll:  {}",
        if last_ok > 0 {
            format_utc(last_ok)
        } else {
            "—".into()
        }
    );
    let last_event = c.get("lastEventAt").and_then(|v| v.as_i64()).unwrap_or(0);
    println!(
        "  eventos:      {} enviados, {} pendentes{}",
        s("eventsSent"),
        s("pendingEvents"),
        if last_event > 0 {
            format!(" (último em {})", format_utc(last_event))
        } else {
            String::new()
        }
    );
    println!("  reconexões:   {}", s("reconnects"));
    if let Some(err) = c
        .get("lastError")
        .and_then(|v| v.as_str())
        .filter(|e| !e.is_empty())
    {
        println!("  último erro:  {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_parse_both_spellings_and_reject_unknown() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let f = parse_flags(
            &v(&["--bind", "127.0.0.1:9000", "--name=PC-Teste"]),
            &["--bind", "--name"],
        )
        .unwrap();
        assert_eq!(flag(&f, "--bind"), Some("127.0.0.1:9000"));
        assert_eq!(flag(&f, "--name"), Some("PC-Teste"));
        assert!(parse_flags(&v(&["--nope", "x"]), &["--bind"]).is_err());
        assert!(parse_flags(&v(&["--bind"]), &["--bind"]).is_err());
        assert!(parse_flags(&v(&["solto"]), &["--bind"]).is_err());
    }

    #[test]
    fn utc_formatting_matches_known_epochs() {
        assert_eq!(format_utc(0), "-");
        assert_eq!(format_utc(1_000), "1970-01-01 00:00:01 UTC");
        // 1797532277000 ms = 2026-12-17 18:31:17 UTC (conferido com
        // `datetime.fromtimestamp(1797532277, timezone.utc)`).
        assert_eq!(format_utc(1_797_532_277_000), "2026-12-17 18:31:17 UTC");
        assert_eq!(format_utc(1_797_532_277_999), "2026-12-17 18:31:17 UTC");
    }
}
