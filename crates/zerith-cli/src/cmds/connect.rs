//! Native interactive network device connector (`zerith connect`).
//!
//! Launches SSH (with vault-backed `SSH_ASKPASS`), a pure-Rust RFC 854 Telnet
//! client (direct TCP or tunneled via `ssh -W`), or a Serial Console bridge
//! directly inside the user's terminal while passively recording observed
//! hostname/OS and reachability into `<root>/inventory_state.json`.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use zerith_core::{secrets, Paths};
use zerith_tools::network::{
    banner_requests_password, banner_requests_username, build_serial_command, build_ssh_args,
    find_inventory_device, host_is_public_ip, load_inventory, login_user,
    record_device_observation, system_wireguard_tunnels, tunnel_for, DeviceEntry,
    DeviceObservation, DeviceTransport,
};
use zerith_tools::TelnetIacParser;

use super::Res;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectArgs {
    pub name: Option<String>,
    pub client: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub transport: Option<DeviceTransport>,
    pub jump_host: Option<String>,
    pub askpass_secret: Option<String>,
    pub pause_on_error: bool,
}

pub fn parse_connect_args(args: &[String]) -> Result<ConnectArgs, String> {
    let mut out = ConnectArgs {
        name: None,
        client: None,
        host: None,
        port: None,
        user: None,
        transport: None,
        jump_host: None,
        askpass_secret: None,
        pause_on_error: false,
    };
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let next = |idx: usize, flag: &str| -> Result<String, String> {
            args.get(idx + 1)
                .cloned()
                .ok_or_else(|| format!("{flag} precisa de um valor"))
        };
        match a {
            "--name" | "-n" => {
                out.name = Some(next(i, a)?);
                i += 2;
            }
            "--client" | "-c" => {
                out.client = Some(next(i, a)?);
                i += 2;
            }
            "--host" | "-h" => {
                out.host = Some(next(i, a)?);
                i += 2;
            }
            "--port" | "-p" => {
                let raw = next(i, a)?;
                let p = raw
                    .parse::<u16>()
                    .map_err(|_| format!("porta inválida: {raw}"))?;
                out.port = Some(p);
                i += 2;
            }
            "--user" | "-u" => {
                out.user = Some(next(i, a)?);
                i += 2;
            }
            "--transport" | "-t" => {
                let raw = next(i, a)?;
                let tr = match raw.trim().to_ascii_lowercase().as_str() {
                    "ssh" => DeviceTransport::Ssh,
                    "telnet" => DeviceTransport::Telnet,
                    "serial" | "console" | "com" => DeviceTransport::Serial,
                    other => return Err(format!("transporte inválido: {other}")),
                };
                out.transport = Some(tr);
                i += 2;
            }
            "--jump" | "-J" => {
                out.jump_host = Some(next(i, a)?);
                i += 2;
            }
            "--askpass-secret" => {
                out.askpass_secret = Some(next(i, a)?);
                i += 2;
            }
            "--pause-on-error" => {
                out.pause_on_error = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("opção desconhecida para `connect`: {other}"));
            }
            positional => {
                if out.name.is_none() {
                    out.name = Some(positional.to_string());
                } else {
                    return Err(format!("argumento inesperado: {positional}"));
                }
                i += 1;
            }
        }
    }
    if out.askpass_secret.is_none() && out.name.is_none() && out.host.is_none() {
        return Err(
            "uso: zerith connect <equipamento> [--client <cliente>] | [--host <ip> --port <p>]"
                .into(),
        );
    }
    Ok(out)
}

/// Prints a vault secret for OpenSSH `SSH_ASKPASS` only when guarded by
/// `ZERITH_ASKPASS_GUARD=1` and the prompt looks like a password request.
pub fn maybe_serve_askpass() -> Option<Res> {
    let guard = std::env::var_os("ZERITH_ASKPASS_GUARD")?;
    if guard != "1" {
        return None;
    }
    let secret_ref = std::env::var("ZERITH_ASKPASS_REF").ok()?;
    if let Some(prompt) = std::env::args().nth(1) {
        let low = prompt.to_ascii_lowercase();
        if !low.is_empty() && !low.contains("password") && !low.contains("passphrase") {
            return Some(Err(format!(
                "askpass recusado para prompt inesperado: {prompt}"
            )
            .into()));
        }
    }
    Some(serve_askpass_secret(&secret_ref))
}

fn serve_askpass_secret(secret_ref: &str) -> Res {
    let guard = std::env::var_os("ZERITH_ASKPASS_GUARD").unwrap_or_default();
    if guard != "1" {
        return Err("recusado fora de sessão `zerith connect`".into());
    }
    let val = secrets::get_secret(secret_ref)
        .map_err(|e| format!("erro lendo segredo `{secret_ref}` do cofre: {e}"))?;
    let mut out = io::stdout().lock();
    writeln!(out, "{val}")?;
    out.flush()?;
    Ok(())
}

/// RAII terminal raw mode guard: restores original mode when the Telnet session finishes.
struct RawTtyGuard {
    #[cfg(windows)]
    in_state: Option<(isize, u32)>,
    #[cfg(windows)]
    out_state: Option<(isize, u32)>,
    #[cfg(not(windows))]
    saved_stty: Option<String>,
}

#[cfg(windows)]
mod win_tty {
    pub const STD_INPUT_HANDLE: i32 = -10;
    pub const STD_OUTPUT_HANDLE: i32 = -11;
    pub const ENABLE_LINE_INPUT: u32 = 0x0002;
    pub const ENABLE_ECHO_INPUT: u32 = 0x0004;
    pub const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    pub const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetStdHandle(nStdHandle: i32) -> isize;
        pub fn GetConsoleMode(hConsoleHandle: isize, lpMode: *mut u32) -> i32;
        pub fn SetConsoleMode(hConsoleHandle: isize, dwMode: u32) -> i32;
    }
}

impl RawTtyGuard {
    fn enter() -> Self {
        #[cfg(windows)]
        unsafe {
            let mut in_state = None;
            let h_in = win_tty::GetStdHandle(win_tty::STD_INPUT_HANDLE);
            let mut in_mode: u32 = 0;
            if h_in != 0 && h_in != -1 && win_tty::GetConsoleMode(h_in, &mut in_mode) != 0 {
                let raw = (in_mode & !(win_tty::ENABLE_LINE_INPUT | win_tty::ENABLE_ECHO_INPUT))
                    | win_tty::ENABLE_VIRTUAL_TERMINAL_INPUT;
                if win_tty::SetConsoleMode(h_in, raw) != 0 {
                    in_state = Some((h_in, in_mode));
                }
            }
            let mut out_state = None;
            let h_out = win_tty::GetStdHandle(win_tty::STD_OUTPUT_HANDLE);
            let mut out_mode: u32 = 0;
            if h_out != 0 && h_out != -1 && win_tty::GetConsoleMode(h_out, &mut out_mode) != 0 {
                let vt = out_mode | win_tty::ENABLE_VIRTUAL_TERMINAL_PROCESSING;
                if win_tty::SetConsoleMode(h_out, vt) != 0 {
                    out_state = Some((h_out, out_mode));
                }
            }
            Self {
                in_state,
                out_state,
            }
        }
        #[cfg(not(windows))]
        {
            let saved = Command::new("stty")
                .arg("-g")
                .stdin(Stdio::inherit())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty());
            if saved.is_some() {
                let _ = Command::new("stty")
                    .args(["raw", "-echo"])
                    .stdin(Stdio::inherit())
                    .status();
            }
            Self { saved_stty: saved }
        }
    }
}

impl Drop for RawTtyGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if let Some((h, mode)) = self.in_state.take() {
                let _ = win_tty::SetConsoleMode(h, mode);
            }
            if let Some((h, mode)) = self.out_state.take() {
                let _ = win_tty::SetConsoleMode(h, mode);
            }
        }
        #[cfg(not(windows))]
        {
            if let Some(ref mode) = self.saved_stty {
                let _ = Command::new("stty")
                    .arg(mode)
                    .stdin(Stdio::inherit())
                    .status();
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TelnetAutoCreds {
    pub username: Option<String>,
    pub password: Option<String>,
}

/// Runs a full-duplex Telnet byte stream using [`TelnetIacParser`], optionally
/// auto-sending vault credentials on the first username/password prompts and
/// returning the captured ASCII transcript excerpt for passive host/OS extraction.
pub fn run_telnet_session_io<R, W, In, Out>(
    mut net_reader: R,
    net_writer: W,
    mut user_in: In,
    mut user_out: Out,
    creds: TelnetAutoCreds,
    interactive_ctrl_close: bool,
) -> io::Result<String>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
    In: Read + Send,
    Out: Write + Send + 'static,
{
    let alive = Arc::new(AtomicBool::new(true));
    let writer = Arc::new(Mutex::new(net_writer));
    let captured = Arc::new(Mutex::new(String::new()));

    let writer_rx = Arc::clone(&writer);
    let alive_rx = Arc::clone(&alive);
    let captured_rx = Arc::clone(&captured);

    let rx_thread = std::thread::spawn(move || -> io::Result<()> {
        let mut iac = TelnetIacParser::default();
        let mut buf = [0u8; 4096];
        let mut sent_user = false;
        let mut sent_pass = false;
        let mut recent = String::new();

        loop {
            let n = match net_reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            let (clean, replies) = iac.process(&buf[..n]);
            if !replies.is_empty() {
                if let Ok(mut w) = writer_rx.lock() {
                    let _ = w.write_all(&replies);
                    let _ = w.flush();
                }
            }
            if !clean.is_empty() {
                let _ = user_out.write_all(&clean);
                let _ = user_out.flush();

                let chunk = String::from_utf8_lossy(&clean);
                recent.push_str(&chunk);
                if recent.len() > 4096 {
                    let cut = recent.len() - 4096;
                    let idx = recent.ceil_char_boundary(cut);
                    recent.drain(..idx);
                }

                if let Ok(mut cap) = captured_rx.lock() {
                    if cap.len() < 8192 {
                        cap.push_str(&chunk);
                    }
                }

                if !sent_user && banner_requests_username(&recent) {
                    if let Some(ref u) = creds.username {
                        if !u.trim().is_empty() {
                            sent_user = true;
                            if let Ok(mut w) = writer_rx.lock() {
                                let _ = write!(w, "{}\r\n", u.trim());
                                let _ = w.flush();
                            }
                        }
                    }
                } else if !sent_pass && banner_requests_password(&recent) {
                    if let Some(ref p) = creds.password {
                        sent_pass = true;
                        if let Ok(mut w) = writer_rx.lock() {
                            let _ = write!(w, "{p}\r\n");
                            let _ = w.flush();
                        }
                    }
                }
            }
        }
        alive_rx.store(false, Ordering::Release);
        Ok(())
    });

    // Forward user input until Ctrl+] (0x1D), EOF, or remote disconnect.
    let mut in_buf = [0u8; 512];
    while alive.load(Ordering::Acquire) {
        match user_in.read(&mut in_buf) {
            Ok(0) => break,
            Ok(n) => {
                let slice = &in_buf[..n];
                if interactive_ctrl_close {
                    if let Some(pos) = slice.iter().position(|&b| b == 0x1d) {
                        if pos > 0 {
                            if let Ok(mut w) = writer.lock() {
                                let _ = w.write_all(&slice[..pos]);
                                let _ = w.flush();
                            }
                        }
                        break;
                    }
                }
                if let Ok(mut w) = writer.lock() {
                    if w.write_all(slice).is_err() || w.flush().is_err() {
                        break;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    alive.store(false, Ordering::Release);
    drop(writer);
    let _ = rx_thread.join();
    let out_text = captured.lock().map(|s| s.clone()).unwrap_or_default();
    Ok(out_text)
}

fn connect_tcp_with_timeout(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let addr = format!("{}:{port}", host.trim());
    let mut last_err = None;
    let addrs: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("endereço não resolvido: {addr}"),
        ));
    }
    for sa in addrs {
        match TcpStream::connect_timeout(&sa, timeout) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("falha ao conectar TCP")))
}

fn resolve_device(paths: &Paths, parsed: &ConnectArgs) -> Result<DeviceEntry, String> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| paths.root().to_path_buf());
    let mut dev = if let Some(ref name) = parsed.name {
        let inv = load_inventory(&cwd, Some(paths.root()))?;
        match find_inventory_device(&inv, name, parsed.client.as_deref()) {
            Ok(found) => found,
            Err(e) => {
                if let Some(ref h) = parsed.host {
                    DeviceEntry {
                        name: name.clone(),
                        client: parsed.client.clone(),
                        host: h.clone(),
                        ..DeviceEntry::default()
                    }
                } else {
                    return Err(e);
                }
            }
        }
    } else {
        DeviceEntry {
            name: parsed.host.clone().unwrap_or_else(|| "device".into()),
            client: parsed.client.clone(),
            host: parsed.host.clone().unwrap_or_default(),
            ..DeviceEntry::default()
        }
    };

    if let Some(ref h) = parsed.host {
        dev.host = h.clone();
        if host_is_public_ip(h) {
            if parsed.jump_host.is_none() {
                dev.jump_host = None;
            }
            dev.vpn = None;
        }
    }
    if let Some(p) = parsed.port {
        dev.port = p;
    }
    if let Some(ref u) = parsed.user {
        dev.user = u.clone();
    }
    if let Some(tr) = parsed.transport {
        dev.transport = tr;
    }
    if let Some(ref j) = parsed.jump_host {
        dev.jump_host = Some(j.clone());
    }
    Ok(dev)
}

fn quick_probe_candidate_tcp(dev: &DeviceEntry) -> bool {
    if dev.transport == DeviceTransport::Serial {
        return true;
    }
    if let Some(jump) = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let no_user = jump.rsplit_once('@').map_or(jump, |(_, h)| h);
        let (jh, jp) = if let Some(inner) = no_user.strip_prefix('[') {
            if let Some((h, rest)) = inner.split_once(']') {
                let p = rest
                    .strip_prefix(':')
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|&p| p > 0)
                    .unwrap_or(22);
                (h, p)
            } else {
                (no_user, 22)
            }
        } else if let Some((h, p_str)) = no_user.rsplit_once(':') {
            if !h.contains(':') {
                if let Some(p) = p_str.parse::<u16>().ok().filter(|&p| p > 0) {
                    (h, p)
                } else {
                    (no_user, 22)
                }
            } else {
                (no_user, 22)
            }
        } else {
            (no_user, 22)
        };
        return connect_tcp_with_timeout(jh, jp, Duration::from_millis(1500)).is_ok();
    }
    let port = match dev.transport {
        DeviceTransport::Telnet if dev.port == 0 => 23,
        DeviceTransport::Ssh if dev.port == 0 => 22,
        _ => dev.port,
    };
    connect_tcp_with_timeout(&dev.host, port, Duration::from_millis(1500)).is_ok()
}

fn pick_reachable_candidate(dev: &DeviceEntry) -> (DeviceEntry, Option<String>) {
    let candidates = dev.access_candidates();
    if candidates.len() <= 1 || dev.transport == DeviceTransport::Serial {
        return (dev.clone(), None);
    }
    for (idx, (lbl, cand)) in candidates.into_iter().enumerate() {
        if quick_probe_candidate_tcp(&cand) {
            if idx == 0 {
                return (cand, None);
            }
            let note = lbl.unwrap_or_else(|| format!("{}:{}", cand.host, cand.port));
            return (cand, Some(note));
        }
    }
    (dev.clone(), None)
}

pub fn connect_cmd(paths: &Paths, args: &[String]) -> Res {
    let parsed = parse_connect_args(args)?;
    if let Some(ref secret_ref) = parsed.askpass_secret {
        return serve_askpass_secret(secret_ref);
    }

    let resolved = resolve_device(paths, &parsed)?;
    let primary_addr = format!("{}:{}", resolved.host, resolved.port);
    let (dev, fallback_used) = if parsed.host.is_none() && !resolved.fallback_access.is_empty() {
        pick_reachable_candidate(&resolved)
    } else {
        (resolved, None)
    };
    if let Some(ref fb_note) = fallback_used {
        println!("Primário {primary_addr} inacessível — usando fallback {fb_note}...");
    }
    let root = paths.root();

    let first_hop = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&dev.host);
    let tunnels = system_wireguard_tunnels();
    let route_hint = tunnel_for(&tunnels, first_hop)
        .map(|(tun, r)| format!(" · VPN {tun} ({r})"))
        .unwrap_or_else(|| {
            if host_is_public_ip(first_hop) {
                " · IP público (direto)".to_string()
            } else {
                String::new()
            }
        });

    let endpoint = match dev.transport {
        DeviceTransport::Serial => format!(
            "serial {}@{}bps",
            dev.serial_port.as_deref().unwrap_or(&dev.host),
            dev.baud_rate
        ),
        DeviceTransport::Telnet => {
            let p = if dev.port == 0 { 23 } else { dev.port };
            format!("telnet {}:{}", dev.host, p)
        }
        DeviceTransport::Ssh => {
            let p = if dev.port == 0 { 22 } else { dev.port };
            let u = if dev.user.trim().is_empty() {
                ""
            } else {
                dev.user.trim()
            };
            if u.is_empty() {
                format!("ssh {}:{}", dev.host, p)
            } else {
                format!("ssh {u}@{}:{p}", dev.host)
            }
        }
    };

    println!(
        "Zerith Connect · {} · {endpoint}{route_hint}",
        dev.display_qualified_name()
    );
    if dev.transport == DeviceTransport::Telnet {
        println!("Dica: pressione Ctrl+] para encerrar a sessão Telnet.\n");
    }

    let pause = parsed.pause_on_error;
    let res = match dev.transport {
        DeviceTransport::Ssh => run_interactive_ssh(root, &dev),
        DeviceTransport::Telnet => run_interactive_telnet(root, &dev),
        DeviceTransport::Serial => run_interactive_serial(root, &dev),
    };
    if pause {
        if let Err(ref e) = res {
            eprintln!("\nErro na conexão: {e}");
            eprint!("Pressione Enter para fechar...");
            let _ = io::stderr().flush();
            let mut line = String::new();
            let _ = io::stdin().read_line(&mut line);
        }
    }
    res
}

fn run_interactive_ssh(root: &Path, dev: &DeviceEntry) -> Res {
    let args = build_ssh_args(dev)?;
    let mut cmd = Command::new("ssh");
    cmd.args(&args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let has_pw = dev
        .secret_ref
        .as_deref()
        .is_some_and(|r| secrets::get_secret(r).is_ok());
    if has_pw {
        if let (Some(secret_ref), Ok(exe)) = (dev.secret_ref.as_deref(), std::env::current_exe()) {
            cmd.env("SSH_ASKPASS", exe)
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env("DISPLAY", "zerith:0")
                .env("ZERITH_ASKPASS_GUARD", "1")
                .env("ZERITH_ASKPASS_REF", secret_ref);
        }
    }

    let status = cmd
        .status()
        .map_err(|e| format!("falha ao iniciar cliente `ssh`: {e}"))?;
    let ok = status.success();
    record_device_observation(
        root,
        &dev.composite_key(),
        DeviceObservation {
            last_reachable: Some(ok),
            last_detail: Some(if ok {
                "terminal SSH interativo ok".into()
            } else {
                format!("SSH saiu com status {status}")
            }),
            ..DeviceObservation::default()
        },
    );
    if ok {
        Ok(())
    } else {
        Err(format!("sessão SSH encerrada ({status})").into())
    }
}

fn run_interactive_telnet(root: &Path, dev: &DeviceEntry) -> Res {
    let port = if dev.port == 0 { 23 } else { dev.port };
    let creds = TelnetAutoCreds {
        username: (!dev.user.trim().is_empty()).then(|| login_user(dev, dev.user.trim())),
        password: dev
            .secret_ref
            .as_deref()
            .and_then(|r| secrets::get_secret(r).ok()),
    };

    let banner_out = if let Some(jump) = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let host = dev.host.trim();
        let target = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let mut ssh_cmd = Command::new("ssh");
        ssh_cmd
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "ConnectTimeout=15",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(id_file) = dev
            .identity_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ssh_cmd.args(["-i", id_file]);
        }
        ssh_cmd.args(["-W", &target, jump]);
        let mut child = ssh_cmd
            .spawn()
            .map_err(|e| format!("falha ao abrir túnel `ssh -W` para Telnet: {e}"))?;
        let child_in = child.stdin.take().ok_or("stdin do túnel indisponível")?;
        let child_out = child.stdout.take().ok_or("stdout do túnel indisponível")?;
        let _tty = RawTtyGuard::enter();
        let captured =
            run_telnet_session_io(child_out, child_in, io::stdin(), io::stdout(), creds, true)?;
        let _ = child.kill();
        let _ = child.wait();
        captured
    } else {
        let stream = connect_tcp_with_timeout(dev.host.trim(), port, Duration::from_secs(12))
            .map_err(|e| {
                record_device_observation(
                    root,
                    &dev.composite_key(),
                    DeviceObservation {
                        last_reachable: Some(false),
                        last_detail: Some(format!("Telnet {port} inacessível: {e}")),
                        ..DeviceObservation::default()
                    },
                );
                format!("falha conectando Telnet em {}:{port}: {e}", dev.host.trim())
            })?;
        let tx = stream.try_clone()?;
        let _tty = RawTtyGuard::enter();
        let captured = run_telnet_session_io(stream, tx, io::stdin(), io::stdout(), creds, true)?;
        let _ = _tty;
        captured
    };

    println!();
    record_device_observation(
        root,
        &dev.composite_key(),
        DeviceObservation {
            observed_hostname: zerith_tools::network::extract_hostname_from_output(
                &banner_out,
                dev.vendor,
            ),
            detected_os: zerith_tools::network::extract_os_from_output(&banner_out, None),
            last_reachable: Some(true),
            last_detail: Some(format!("Telnet interativo :{port} ok")),
            ..DeviceObservation::default()
        },
    );
    Ok(())
}

fn run_interactive_serial(root: &Path, dev: &DeviceEntry) -> Res {
    let raw_cmd = build_serial_command(dev)?;
    let status = if cfg!(windows) {
        let script = raw_cmd
            .split_once("-Command \"")
            .map(|(_, r)| r.trim_end_matches('"').to_string())
            .unwrap_or(raw_cmd.clone());
        Command::new("powershell")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script,
            ])
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
    } else {
        let body = raw_cmd
            .strip_prefix("sh -c '")
            .and_then(|s| s.strip_suffix('\''))
            .unwrap_or(&raw_cmd);
        Command::new("sh")
            .args(["-c", body])
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
    }
    .map_err(|e| format!("falha ao abrir console serial: {e}"))?;

    let ok = status.success();
    record_device_observation(
        root,
        &dev.composite_key(),
        DeviceObservation {
            last_reachable: Some(ok),
            last_detail: Some(if ok {
                "console serial ok".into()
            } else {
                format!("console serial saiu com status {status}")
            }),
            ..DeviceObservation::default()
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::TcpListener;
    use zerith_tools::network::{load_device_states, Vendor};

    #[test]
    fn parses_connect_arguments_and_overrides() {
        let args = vec![
            "connect".into(),
            "--client".into(),
            "Acme".into(),
            "--name".into(),
            "core-01".into(),
            "--port".into(),
            "2222".into(),
            "--transport".into(),
            "telnet".into(),
        ];
        let parsed = parse_connect_args(&args).unwrap();
        assert_eq!(parsed.client.as_deref(), Some("Acme"));
        assert_eq!(parsed.name.as_deref(), Some("core-01"));
        assert_eq!(parsed.port, Some(2222));
        assert_eq!(parsed.transport, Some(DeviceTransport::Telnet));

        let pos = parse_connect_args(&["connect".into(), "borda-sp".into()]).unwrap();
        assert_eq!(pos.name.as_deref(), Some("borda-sp"));
        assert!(parse_connect_args(&["connect".into(), "--unknown".into()]).is_err());
    }

    #[test]
    fn native_rust_telnet_client_handles_multiple_simulated_vendors() {
        let scenarios: &[(&str, Vendor, &[u8], &str, &str)] = &[
            (
                "mikrotik",
                Vendor::MikrotikRouterOs,
                b"\xff\xfd\x1f\xff\xfb\x01MikroTik RouterOS 7.16.2\r\nLogin: ",
                "[admin@RB5009-BORDA] > \r\n",
                "RB5009-BORDA",
            ),
            (
                "cisco",
                Vendor::CiscoIos,
                b"\xff\xfd\x03Cisco IOS Software, Version 15.2(4)E7\r\nUsername: ",
                "CORE-CISCO-01#\r\n",
                "CORE-CISCO-01",
            ),
            (
                "huawei",
                Vendor::HuaweiVrp,
                b"\xff\xfb\x03VRP (R) software, Version 8.210 (NE40E)\r\nUsername: ",
                "<HUAWEI-PE-01>\r\n",
                "HUAWEI-PE-01",
            ),
        ];

        let dir = tempfile::tempdir().unwrap();
        for (dev_name, vendor, greeting, prompt, expected_hn) in scenarios {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let greeting = greeting.to_vec();
            let prompt = prompt.to_string();

            let srv = std::thread::spawn(move || {
                let (mut sock, _) = listener.accept().unwrap();
                sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                sock.write_all(&greeting).unwrap();
                sock.flush().unwrap();

                let mut buf = [0u8; 512];
                let mut acc = Vec::new();
                loop {
                    let n = sock.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    acc.extend_from_slice(&buf[..n]);
                    if String::from_utf8_lossy(&acc).contains("noc\r\n") {
                        break;
                    }
                }
                sock.write_all(b"Password: ").unwrap();
                sock.flush().unwrap();

                acc.clear();
                loop {
                    let n = sock.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    acc.extend_from_slice(&buf[..n]);
                    if String::from_utf8_lossy(&acc).contains("s3cret\r\n") {
                        break;
                    }
                }
                sock.write_all(prompt.as_bytes()).unwrap();
                sock.flush().unwrap();
                // Wait briefly then close cleanly after client drains prompt.
                std::thread::sleep(Duration::from_millis(30));
            });

            let stream =
                connect_tcp_with_timeout("127.0.0.1", port, Duration::from_secs(2)).unwrap();
            let tx = stream.try_clone().unwrap();
            let captured = run_telnet_session_io(
                stream,
                tx,
                Cursor::new(Vec::<u8>::new()),
                Vec::<u8>::new(),
                TelnetAutoCreds {
                    username: Some("noc".into()),
                    password: Some("s3cret".into()),
                },
                false,
            )
            .unwrap();
            srv.join().unwrap();

            let hn = zerith_tools::network::extract_hostname_from_output(&captured, *vendor);
            assert_eq!(
                hn.as_deref(),
                Some(*expected_hn),
                "vendor={dev_name} captured={captured:?}"
            );

            let key = format!("cliente-teste::{dev_name}");
            record_device_observation(
                dir.path(),
                &key,
                DeviceObservation {
                    observed_hostname: hn,
                    detected_os: zerith_tools::network::extract_os_from_output(&captured, None),
                    last_reachable: Some(true),
                    last_rtt_ms: None,
                    last_detail: Some(format!("telnet ok {dev_name}")),
                },
            );
        }

        let states = load_device_states(dir.path());
        assert_eq!(
            states["cliente-teste::mikrotik"]
                .observed_hostname
                .as_deref(),
            Some("RB5009-BORDA")
        );
        assert_eq!(
            states["cliente-teste::mikrotik"].detected_os.as_deref(),
            Some("RouterOS 7.16.2")
        );
        assert_eq!(
            states["cliente-teste::cisco"].observed_hostname.as_deref(),
            Some("CORE-CISCO-01")
        );
        assert_eq!(
            states["cliente-teste::huawei"].observed_hostname.as_deref(),
            Some("HUAWEI-PE-01")
        );
    }

    #[test]
    fn ssh_args_cover_mikrotik_jump_host_and_legacy_devices() {
        let mk = DeviceEntry {
            name: "meu-mk".into(),
            host: "10.0.0.1".into(),
            user: "noc".into(),
            vendor: Vendor::MikrotikRouterOs,
            ..DeviceEntry::default()
        };
        let mk_args = build_ssh_args(&mk).unwrap();
        assert_eq!(
            mk_args.last().map(String::as_str),
            Some("noc+cet511w4098h@10.0.0.1")
        );

        let legacy_cisco = DeviceEntry {
            name: "old-sw".into(),
            host: "172.16.1.5".into(),
            port: 2222,
            user: "admin".into(),
            vendor: Vendor::CiscoIos,
            jump_host: Some("bastion@198.18.0.1".into()),
            legacy_ssh: true,
            ..DeviceEntry::default()
        };
        let cisco_args = build_ssh_args(&legacy_cisco).unwrap();
        assert!(cisco_args.windows(2).any(|w| w == ["-p", "2222"]));
        assert!(cisco_args
            .windows(2)
            .any(|w| w == ["-J", "bastion@198.18.0.1"]));
        assert!(cisco_args.iter().any(|a| a.contains("ssh-rsa")));
        assert_eq!(
            cisco_args.last().map(String::as_str),
            Some("admin@172.16.1.5")
        );
    }

    /// A loopback port that refuses connections and that no other socket
    /// can take while the returned one lives: bound, never listening.
    fn refused_port() -> (socket2::Socket, u16) {
        let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        let any: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        s.bind(&any.into()).unwrap();
        let port = s.local_addr().unwrap().as_socket().unwrap().port();
        (s, port)
    }

    #[test]
    fn cli_fallback_picks_reachable_endpoint_when_primary_refuses() {
        // The dead port stays reserved, bound without listening: connecting
        // is refused and no other bind can take it. A port freed with drop()
        // came straight back on Windows to the next bind, here or in a test
        // running alongside, and the "dead" primary answered (CI of v0.4.66).
        let (_reserved, dead_port) = refused_port();
        let open_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = open_listener.local_addr().unwrap().port();
        assert_ne!(dead_port, live_port);
        let _accept_handle = std::thread::spawn(move || {
            let _ = open_listener.accept();
        });

        let dev = DeviceEntry {
            name: "ne20".into(),
            client: Some("Globenet".into()),
            host: "127.0.0.1".into(),
            port: dead_port,
            user: "netops".into(),
            fallback_access: vec![zerith_tools::network::AccessEndpoint {
                host: "127.0.0.1".into(),
                port: Some(live_port),
                label: Some("ip-secundario".into()),
                ..Default::default()
            }],
            ..DeviceEntry::default()
        };

        let (chosen, note) = pick_reachable_candidate(&dev);
        assert_eq!(chosen.port, live_port);
        assert!(note.is_some());
    }
}
