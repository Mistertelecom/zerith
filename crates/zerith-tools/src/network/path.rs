use super::*;
use std::path::PathBuf;
use std::time::Instant;

pub fn discover_local_serial_ports() -> Vec<(String, String)> {
    let mut found = Vec::new();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(out) = std::process::Command::new("powershell")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-CimInstance Win32_PnPEntity | Where-Object { $_.Name -match '\\(COM\\d+\\)' } | ForEach-Object { $_.Name }",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let l = line.trim();
                if let Some(start) = l.rfind("(COM") {
                    if let Some(end) = l[start..].find(')') {
                        let com = l[start + 1..start + end].trim().to_string();
                        if !found.iter().any(|(c, _)| c == &com) {
                            found.push((com, l.to_string()));
                        }
                    }
                }
            }
        }
        if found.is_empty() {
            if let Ok(out) = std::process::Command::new("powershell")
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[System.IO.Ports.SerialPort]::GetPortNames()",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let com = line.trim();
                    if com.starts_with("COM") && !found.iter().any(|(c, _)| c == com) {
                        found.push((com.to_string(), "Porta Serial Windows".into()));
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(entries) = std::fs::read_dir("/dev") {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("ttyUSB")
                    || name.starts_with("ttyACM")
                    || name.starts_with("cu.usb")
                    || name.starts_with("tty.usb")
                {
                    found.push((
                        format!("/dev/{name}"),
                        "Adaptador USB-Serial Console".into(),
                    ));
                }
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

pub(super) fn serial_ports(_args: &Value, _ctx: &CallCtx<'_>, _exec: &Exec<'_>) -> Result<String> {
    let ports = discover_local_serial_ports();
    if ports.is_empty() {
        return Ok(
            "Nenhuma porta serial/console detectada no momento (conecte o cabo USB-Serial FTDI/CH340/PL2303 e tente novamente).".into(),
        );
    }
    let mut lines = vec!["## Portas Seriais / Console Detectadas".to_string()];
    for (port, desc) in ports {
        lines.push(format!(
            "- **`{port}`** — {desc} (conectar com `net_connect(transport=\"serial\", serial_port=\"{port}\", baud_rate=9600)`)"
        ));
    }
    Ok(lines.join("\n"))
}

pub(super) const SCP_ASKPASS_ENV: &str = "ZERITH_SCP_PASSWORD";

pub struct AskPassScript(std::path::PathBuf);

impl AskPassScript {
    pub fn create() -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let (ext, body) = if cfg!(windows) {
            (
                "cmd",
                format!(
                    "@echo off\r\nsetlocal EnableDelayedExpansion\r\necho(!{SCP_ASKPASS_ENV}!\r\n"
                ),
            )
        } else {
            (
                "sh",
                format!("#!/bin/sh\nprintf '%s\\n' \"${{{SCP_ASKPASS_ENV}}}\"\n"),
            )
        };
        let path = std::env::temp_dir().join(format!(
            "zerith-scp-askpass-{}-{n}.{ext}",
            std::process::id()
        ));
        std::fs::write(&path, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self(path))
    }

    pub fn apply_env(&self, cmd: &mut std::process::Command, password: &str) {
        cmd.env("SSH_ASKPASS", &self.0)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(SCP_ASKPASS_ENV, password);
        if std::env::var_os("DISPLAY").is_none() {
            cmd.env("DISPLAY", ":0");
        }
    }
}

impl Drop for AskPassScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(super) fn run_command_cancellable(
    cmd: &mut std::process::Command,
    exec: &Exec<'_>,
) -> std::result::Result<std::process::Output, ToolError> {
    run_command_watched(cmd, exec, &mut || {})
}

/// [`run_command_cancellable`], calling `tick` while the command runs (every
/// 25 ms: the caller paces its own reports).
pub(super) fn run_command_watched(
    cmd: &mut std::process::Command,
    exec: &Exec<'_>,
    tick: &mut dyn FnMut(),
) -> std::result::Result<std::process::Output, ToolError> {
    use std::io::Read;
    use std::process::Stdio;
    exec.check()?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(ToolError::Io)?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = out_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = err_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let status = loop {
        if exec.cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_handle.join();
            let _ = err_handle.join();
            return Err(ToolError::Cancelled);
        }
        if std::time::Instant::now() >= exec.deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_handle.join();
            let _ = err_handle.join();
            return Err(ToolError::Timeout(exec.timeout));
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                tick();
                std::thread::sleep(Duration::from_millis(25))
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(ToolError::Io(e));
            }
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

pub(super) fn build_scp_args_with(
    dev: &DeviceEntry,
    direction: &str,
    local_path: &Path,
    remote_path: &str,
    batch_mode: bool,
    legacy_scp: bool,
) -> std::result::Result<Vec<String>, String> {
    validate_ssh_token("host", &dev.host)?;
    let user = if dev.user.trim().is_empty() {
        std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "root".into())
    } else {
        dev.user.trim().to_string()
    };
    validate_ssh_token("user", &user)?;
    let rem_trimmed = remote_path.trim();
    if rem_trimmed.is_empty() || rem_trimmed.chars().any(|c| c.is_control()) {
        return Err("remote_path inválido".into());
    }

    let mut args = vec!["-r".to_string()];
    if legacy_scp {
        args.push("-O".to_string());
    }
    args.extend([
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
        "-o".to_string(),
        "ConnectTimeout=15".to_string(),
    ]);
    if batch_mode {
        args.push("-o".to_string());
        args.push("BatchMode=yes".to_string());
    }
    if dev.port != 22 && dev.port != 0 {
        args.push("-P".to_string());
        args.push(dev.port.to_string());
    }
    if let Some(id_file) = dev
        .identity_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let validated = validate_identity_file(id_file)?;
        args.push("-i".to_string());
        args.push(validated);
    }
    if let Some(jump) = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_ssh_token("jump_host", jump)?;
        args.push("-J".to_string());
        args.push(jump.to_string());
    }
    if dev.legacy_ssh {
        args.extend(legacy_ssh_options());
    }
    let remote_spec = format!("{user}@{}:{rem_trimmed}", dev.host.trim());
    let local_str = local_path.to_string_lossy().into_owned();
    match direction.trim().to_ascii_lowercase().as_str() {
        "upload" | "up" | "put" | "push" => {
            args.push(local_str);
            args.push(remote_spec);
            Ok(args)
        }
        "download" | "down" | "get" | "pull" => {
            args.push(remote_spec);
            args.push(local_str);
            Ok(args)
        }
        other => Err(format!(
            "direction inválido `{other}` (use `upload` ou `download`)"
        )),
    }
}

pub fn build_scp_args(
    dev: &DeviceEntry,
    direction: &str,
    local_path: &Path,
    remote_path: &str,
) -> std::result::Result<Vec<String>, String> {
    build_scp_args_with(dev, direction, local_path, remote_path, false, false)
}

pub(super) fn should_retry_scp_legacy_protocol(stderr: &str) -> bool {
    let low = stderr.to_ascii_lowercase();
    low.contains("subsystem request failed")
        || low.contains("connection closed")
        || low.contains("sftp-server")
        || low.contains("protocol error")
        || low.contains("received message too long")
}

pub(super) fn scp_rejected_legacy_flag(stderr: &str) -> bool {
    let low = stderr.to_ascii_lowercase();
    low.contains("unknown option")
        || low.contains("illegal option")
        || low.contains("invalid option")
        || low.contains("bad option")
}

pub(super) fn run_scp_once(
    scp_args: &[String],
    askpass: Option<(&AskPassScript, &str)>,
    exec: &Exec<'_>,
    meter: &mut TransferMeter,
) -> Result<std::process::Output> {
    let mut cmd = std::process::Command::new("scp");
    cmd.args(scp_args);
    if let Some((script, pw)) = askpass {
        script.apply_env(&mut cmd, pw);
    }
    run_command_watched(&mut cmd, exec, &mut || meter.tick(exec)).map_err(|e| match e {
        ToolError::Cancelled => e,
        // Where it stopped, so a slow link reads differently from a hang.
        ToolError::Timeout(d) => ToolError::Failed(format!(
            "scp não terminou em {} s: {}",
            d.as_secs(),
            meter.status()
        )),
        other => ToolError::Failed(format!("falha ao executar `scp`: {other}")),
    })
}

/// How far a copy got: the phase it is in and, for a download, the bytes on
/// disk and the rate. Reported live every few seconds (`ToolProgress`) and
/// in the error of a copy that fails or runs out of time, so the cause of a
/// slow transfer stays in the record.
pub(super) struct TransferMeter {
    local: PathBuf,
    download: bool,
    /// An upload's size, known before it starts.
    total: Option<u64>,
    started: Instant,
    phase: &'static str,
    phase_started: Instant,
    last: (Instant, u64),
    /// The rate over the last report period, bytes per second.
    recent: Option<f64>,
    /// Finished phases and how long each took.
    done: Vec<(&'static str, Duration)>,
}

/// Seconds between live reports.
const METER_EVERY: Duration = Duration::from_secs(5);

impl TransferMeter {
    pub(super) fn new(local: PathBuf, download: bool) -> Self {
        let now = Instant::now();
        let total = (!download).then(|| local_bytes(&local));
        Self {
            local,
            download,
            total,
            started: now,
            phase: "preparo",
            phase_started: now,
            last: (now, 0),
            recent: None,
            done: Vec::new(),
        }
    }

    pub(super) fn phase(&mut self, name: &'static str) {
        self.done.push((self.phase, self.phase_started.elapsed()));
        self.phase = name;
        self.phase_started = Instant::now();
        self.last = (self.phase_started, self.bytes().unwrap_or(0));
        self.recent = None;
    }

    /// The bytes on disk so far (a download), else `None`.
    fn bytes(&self) -> Option<u64> {
        self.download.then(|| local_bytes(&self.local))
    }

    fn tick(&mut self, exec: &Exec<'_>) {
        let now = Instant::now();
        if now.duration_since(self.last.0) < METER_EVERY {
            return;
        }
        if let Some(b) = self.bytes() {
            let secs = now.duration_since(self.last.0).as_secs_f64().max(0.001);
            self.recent = Some(b.saturating_sub(self.last.1) as f64 / secs);
            self.last = (now, b);
        } else {
            self.last.0 = now;
        }
        exec.host.sink().push(crate::HostEvent::ToolProgress {
            tool: "net_transfer".into(),
            chunk: format!("[{}] {}\n", self.phase, self.progress()),
        });
    }

    /// The bytes and rates of the current phase.
    fn progress(&self) -> String {
        let secs = self.phase_started.elapsed().as_secs();
        match (self.bytes(), self.total) {
            (Some(b), _) => {
                let avg = b as f64 / self.phase_started.elapsed().as_secs_f64().max(0.001);
                let recent = self
                    .recent
                    .map(|r| {
                        format!(
                            ", últimos {} s: {}/s",
                            METER_EVERY.as_secs(),
                            human_bytes(r as u64)
                        )
                    })
                    .unwrap_or_default();
                format!(
                    "{} recebidos em {secs} s (média {}/s{recent})",
                    human_bytes(b),
                    human_bytes(avg as u64)
                )
            }
            (None, Some(t)) => format!("enviando {} há {secs} s", human_bytes(t)),
            (None, None) => format!("{secs} s"),
        }
    }

    /// The whole story: the phase it is in, its progress, the phases before.
    pub(super) fn status(&self) -> String {
        let mut s = format!("parou na fase `{}`, {}", self.phase, self.progress());
        if let (false, Some(t)) = (self.download, self.total) {
            let secs = self.phase_started.elapsed().as_secs_f64().max(1.0);
            s.push_str(&format!(
                "; o envio não dá progresso parcial, e para caber neste tempo precisaria de mais de {}/s",
                human_bytes((t as f64 / secs) as u64)
            ));
        }
        let before: Vec<String> = self
            .done
            .iter()
            .filter(|(_, d)| d.as_millis() >= 500)
            .map(|(p, d)| format!("{p} {:.1} s", d.as_secs_f64()))
            .collect();
        if !before.is_empty() {
            s.push_str(&format!(" (antes: {})", before.join(", ")));
        }
        s
    }

    /// The average rate of a finished copy of `bytes`, from the start of
    /// the last copy attempt.
    pub(super) fn rate(&self, bytes: u64) -> String {
        let secs = self.phase_started.elapsed().as_secs_f64().max(0.001);
        format!("{}/s", human_bytes((bytes as f64 / secs) as u64))
    }

    pub(super) fn total_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }
}

/// A file's size, or the sum of the files under a folder (bounded walk).
fn local_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            seen += 1;
            if seen > 20_000 {
                return total;
            }
            match e.metadata() {
                Ok(m) if m.is_dir() => stack.push(e.path()),
                Ok(m) => total += m.len(),
                Err(_) => {}
            }
        }
    }
    total
}

/// `1,5 MB`-style sizes (powers of 1024), for people reading a report.
pub(super) fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u]).replace('.', ",")
    }
}

/// The device of `args`, how to reach it over SSH (its VPN already up) and
/// what to tell about the VPN.
pub(super) fn ssh_target(
    args: &Value,
    ctx: &CallCtx<'_>,
) -> Result<(DeviceEntry, ssh_native::SshTarget, String)> {
    let dev = resolve_connect_device(args, ctx)?;
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let mut note = String::new();
    if let Some(vpn) = dev.vpn.as_deref().filter(|s| !s.trim().is_empty()) {
        let profiles = super::list_wireguard_profiles(ctx.workspace, Some(&root));
        let tunnels = super::system_wireguard_tunnels();
        if super::endpoint_needs_vpn(&dev, &profiles, &tunnels).0 {
            let msg = ensure_exclusive_wireguard_vpn(vpn, ctx.workspace, &root)
                .map_err(ToolError::Failed)?;
            note = format!("[VPN: {msg}]\n");
        }
    }
    let clients = load_client_profiles(ctx.workspace, Some(&root)).unwrap_or_default();
    let ConnectPasswords { password, .. } = resolve_connect_passwords(args, &dev, &clients)?;
    let target = ssh_native::SshTarget {
        jump_host: dev.jump_host.clone(),
        jump_password: resolve_jump_password(&dev, &root, &clients, ctx.workspace),
        hop: ssh_native::SshHop {
            host: dev.host.trim().to_string(),
            port: if dev.port == 0 { 22 } else { dev.port },
            user: login_user(&dev, dev.user.trim()),
            password,
            identity_file: dev
                .identity_file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ssh_native::expand_tilde),
        },
    };
    Ok((dev, target, note))
}

pub(super) fn net_transfer(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let direction = str_arg(args, "direction")?;
    let local_raw = str_arg(args, "local_path")?;
    let remote_raw = str_arg(args, "remote_path")?;
    let local_path = ctx.resolve(local_raw);

    let dir_lower = direction.trim().to_ascii_lowercase();
    let is_download = matches!(dir_lower.as_str(), "download" | "down" | "get" | "pull");
    let is_upload = matches!(dir_lower.as_str(), "upload" | "up" | "put" | "push");
    if is_download {
        match ctx
            .policy
            .check_tool("write_file", &Action::Write(local_path.clone()))
        {
            zerith_security::Verdict::Allow => {}
            zerith_security::Verdict::Deny(r) => return Err(ToolError::Denied(r)),
            zerith_security::Verdict::Ask(r) => {
                return Err(ToolError::Denied(format!("aprovação necessária: {r}")))
            }
        }
        exec.host.before_write(&local_path)?;
    } else if is_upload {
        match ctx
            .policy
            .check_tool("read_file", &Action::Read(local_path.clone()))
        {
            zerith_security::Verdict::Allow => {}
            zerith_security::Verdict::Deny(r) => return Err(ToolError::Denied(r)),
            zerith_security::Verdict::Ask(r) => {
                return Err(ToolError::Denied(format!("aprovação necessária: {r}")))
            }
        }
    } else {
        return Err(ToolError::BadArguments(format!(
            "direction inválido `{direction}` (use `upload` ou `download`)"
        )));
    }

    let dev = resolve_connect_device(args, ctx)?;
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let auto_vpn = args["auto_vpn"].as_bool().unwrap_or(true);
    let mut vpn_note = String::new();
    let mut meter = TransferMeter::new(local_path.clone(), is_download);
    if auto_vpn {
        if let Some(vpn_name) = dev.vpn.as_deref().filter(|s| !s.trim().is_empty()) {
            let profiles = super::list_wireguard_profiles(ctx.workspace, Some(&root));
            let tunnels = super::system_wireguard_tunnels();
            if super::endpoint_needs_vpn(&dev, &profiles, &tunnels).0 {
                meter.phase("vpn");
                let msg = ensure_exclusive_wireguard_vpn(vpn_name, ctx.workspace, &root)
                    .map_err(ToolError::Failed)?;
                vpn_note = format!("[VPN: {msg}]\n");
            }
        }
    }

    if is_download {
        if let Some(parent) = local_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
    } else if !local_path.exists() {
        return Err(ToolError::Failed(format!(
            "local_path não existe para upload: {}",
            local_path.display()
        )));
    }

    let client_profiles = load_client_profiles(ctx.workspace, Some(&root)).unwrap_or_default();
    let ConnectPasswords { password, .. } =
        resolve_connect_passwords(args, &dev, &client_profiles)?;
    let jump_password = resolve_jump_password(&dev, &root, &client_profiles, ctx.workspace);

    if !dev.legacy_ssh {
        let eff_port = if dev.port == 0 { 22 } else { dev.port };
        let id_file = dev
            .identity_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let eff_user = login_user(&dev, dev.user.trim());
        let target_hop = ssh_native::SshHop {
            host: dev.host.trim().to_string(),
            port: eff_port,
            user: eff_user.clone(),
            password: password.clone(),
            identity_file: id_file,
        };
        meter.phase("sftp (russh)");
        match ssh_native::sftp_transfer(
            dev.jump_host.as_deref(),
            jump_password.clone(),
            &eff_user,
            target_hop,
            &local_path,
            remote_raw,
            is_download,
            Duration::from_secs(30),
            exec.cancel,
        ) {
            Ok(report) => {
                let size_bytes = if is_download {
                    local_bytes(&local_path).max(report.bytes)
                } else {
                    report.bytes.max(local_bytes(&local_path))
                };
                let rate = meter.rate(size_bytes);
                let hop_note = if report.hops > 1 {
                    format!(" ({} saltos)", report.hops)
                } else {
                    String::new()
                };
                return Ok(format!(
                    "{vpn_note}## Net Transfer ({})\n- **Dispositivo:** `{}` ({})\n- **Local:** `{}` ({} bytes)\n- **Remoto:** `{}`\n- **Protocolo:** SFTP nativo (russh-sftp{hop_note})\n- **Tempo:** {} ms ({rate})",
                    direction.to_ascii_uppercase(),
                    dev.display_qualified_name(),
                    dev.host,
                    local_path.display(),
                    size_bytes,
                    remote_raw,
                    report.elapsed_ms
                ));
            }
            Err(ssh_native::SshOpenError::FallbackToOsSsh(_)) => {}
            Err(e) => {
                return Err(ToolError::Failed(format!(
                    "SFTP falhou ({}): {e}",
                    dev.display_qualified_name()
                )));
            }
        }
    }

    let askpass = match password.as_deref() {
        Some(_) => Some(AskPassScript::create().map_err(|e| {
            ToolError::Failed(format!(
                "falha ao preparar askpass temporário para `scp`: {e}"
            ))
        })?),
        None => None,
    };
    let batch_mode = password.is_none();
    let ask_ref = askpass.as_ref().zip(password.as_deref());

    let scp_args = build_scp_args_with(&dev, direction, &local_path, remote_raw, batch_mode, false)
        .map_err(ToolError::BadArguments)?;
    meter.phase("scp");
    let mut out = run_scp_once(&scp_args, ask_ref, exec, &mut meter)?;
    let mut used_legacy_scp = false;
    if !out.status.success() {
        let first_stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if should_retry_scp_legacy_protocol(&first_stderr) {
            let legacy_args =
                build_scp_args_with(&dev, direction, &local_path, remote_raw, batch_mode, true)
                    .map_err(ToolError::BadArguments)?;
            meter.phase("scp legado (-O)");
            let retry_out = run_scp_once(&legacy_args, ask_ref, exec, &mut meter)?;
            if retry_out.status.success() {
                out = retry_out;
                used_legacy_scp = true;
            } else {
                let retry_stderr = String::from_utf8_lossy(&retry_out.stderr)
                    .trim()
                    .to_string();
                if !scp_rejected_legacy_flag(&retry_stderr) {
                    out = retry_out;
                }
            }
        }
    }
    let elapsed_ms = meter.total_ms();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(ToolError::Failed(format!(
            "scp falhou ({}): {} [{}]",
            out.status,
            if stderr.is_empty() {
                "verifique chave SSH ou permissão no destino".into()
            } else {
                stderr
            },
            meter.status()
        )));
    }
    let size_bytes = local_bytes(&local_path);
    let rate = meter.rate(size_bytes);
    let legacy_note = if used_legacy_scp {
        "\n- **Protocolo:** SCP legado (`-O`, fallback após erro SFTP)"
    } else {
        ""
    };
    Ok(format!(
        "{vpn_note}## Net Transfer ({})\n- **Dispositivo:** `{}` ({})\n- **Local:** `{}` ({} bytes)\n- **Remoto:** `{}`{legacy_note}\n- **Tempo:** {} ms ({rate})",
        direction.to_ascii_uppercase(),
        dev.display_qualified_name(),
        dev.host,
        local_path.display(),
        size_bytes,
        remote_raw,
        elapsed_ms
    ))
}

pub(super) fn net_tunnel(args: &Value, ctx: &CallCtx<'_>, _exec: &Exec<'_>) -> Result<String> {
    let action = opt_str(args, "action")
        .unwrap_or("open")
        .trim()
        .to_ascii_lowercase();
    match action.as_str() {
        "list" | "ls" => {
            let items = ssh_native::list_local_tunnels();
            if items.is_empty() {
                return Ok("Nenhum túnel SSH local ativo.".into());
            }
            let mut out = String::from(
                "## Túneis SSH Locais Ativos\n\n| ID | Porta Local | Destino Remoto | Gateway SSH | Conexões |\n|---|---|---|---|---|\n",
            );
            for t in items {
                out.push_str(&format!(
                    "| `{}` | `{}` | `{}:{}` | `{}` | {} |\n",
                    t.id,
                    t.local_addr,
                    t.remote_host,
                    t.remote_port,
                    t.target,
                    t.active_connections
                ));
            }
            Ok(out)
        }
        "close" | "stop" | "rm" => {
            let id = str_arg(args, "id")?;
            ssh_native::close_local_tunnel(id).map_err(ToolError::Failed)?;
            Ok(format!("Túnel `{}` encerrado.", id.trim()))
        }
        "open" | "start" | "create" => {
            let remote_port_u64 = args["remote_port"]
                .as_u64()
                .filter(|&p| (1..=65_535).contains(&p))
                .ok_or_else(|| {
                    ToolError::BadArguments(
                        "informe `remote_port` (1..=65535) para `net_tunnel`".into(),
                    )
                })?;
            let remote_port = remote_port_u64 as u16;
            let remote_host = opt_str(args, "remote_host").unwrap_or("127.0.0.1");
            let local_port = args["local_port"]
                .as_u64()
                .filter(|&p| p <= 65_535)
                .unwrap_or(0) as u16;
            let timeout_secs = args["timeout_secs"].as_u64().unwrap_or(20).clamp(5, 120);

            let mut dev = resolve_connect_device(args, ctx)?;
            if dev.secret_ref.is_none() {
                if let Some(ps) = opt_str(args, "password_secret") {
                    dev.secret_ref = Some(ps.to_string());
                }
            }
            let root = zerith_core::Paths::resolve().root().to_path_buf();
            let auto_vpn = args["auto_vpn"].as_bool().unwrap_or(true);
            let mut vpn_note = String::new();
            if auto_vpn {
                if let Some(vpn_name) = dev.vpn.as_deref().filter(|s| !s.trim().is_empty()) {
                    let profiles = super::list_wireguard_profiles(ctx.workspace, Some(&root));
                    let tunnels = super::system_wireguard_tunnels();
                    if super::endpoint_needs_vpn(&dev, &profiles, &tunnels).0 {
                        let msg = ensure_exclusive_wireguard_vpn(vpn_name, ctx.workspace, &root)
                            .map_err(ToolError::Failed)?;
                        vpn_note = format!("[VPN: {msg}]\n");
                    }
                }
            }

            let client_profiles =
                load_client_profiles(ctx.workspace, Some(&root)).unwrap_or_default();
            let ConnectPasswords { password, .. } =
                resolve_connect_passwords(args, &dev, &client_profiles)?;
            let jump_password = resolve_jump_password(&dev, &root, &client_profiles, ctx.workspace);

            let eff_port = if dev.port == 0 { 22 } else { dev.port };
            let id_file = dev
                .identity_file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let eff_user = login_user(&dev, dev.user.trim());
            let target_hop = ssh_native::SshHop {
                host: dev.host.trim().to_string(),
                port: eff_port,
                user: eff_user.clone(),
                password,
                identity_file: id_file,
            };

            let info = ssh_native::open_local_port_forward(
                dev.jump_host.as_deref(),
                jump_password,
                &eff_user,
                target_hop,
                remote_host,
                remote_port,
                local_port,
                Duration::from_secs(timeout_secs),
            )
            .map_err(|e| ToolError::Failed(format!("net_tunnel falhou: {e}")))?;

            Ok(format!(
                "{vpn_note}## Túnel SSH Aberto (`{}`)\n- **Endpoint Local:** `{}`\n- **Destino Remoto (via `{}`):** `{}:{}`\n- Use `net_api` ou qualquer cliente local apontando para `http://{}` / `{}` e encerre depois com `net_tunnel(action=\"close\", id=\"{}\")`.",
                info.id,
                info.local_addr,
                info.target,
                info.remote_host,
                info.remote_port,
                info.local_addr,
                info.local_addr,
                info.id
            ))
        }
        other => Err(ToolError::BadArguments(format!(
            "action inválido `{other}` em `net_tunnel` (use `open`, `list` ou `close`)"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RttStats {
    pub sent: usize,
    pub received: usize,
    pub loss_pct: f64,
    pub min_ms: f64,
    pub avg_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub jitter_ms: f64,
}

fn percentile_95(samples_ms: &[f64]) -> f64 {
    if samples_ms.is_empty() {
        return 0.0;
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let idx = ((0.95 * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

pub fn compute_rtt_jitter_stats(sent: usize, samples_ms: &[f64]) -> RttStats {
    let received = samples_ms.len();
    let loss_pct = if sent == 0 {
        0.0
    } else {
        ((sent.saturating_sub(received)) as f64 / sent as f64) * 100.0
    };
    if samples_ms.is_empty() {
        return RttStats {
            sent,
            received: 0,
            loss_pct,
            min_ms: 0.0,
            avg_ms: 0.0,
            p95_ms: 0.0,
            max_ms: 0.0,
            jitter_ms: 0.0,
        };
    }
    let mut min_ms = f64::MAX;
    let mut max_ms = 0.0f64;
    let mut sum = 0.0f64;
    let mut diff_sum = 0.0f64;
    for (i, &v) in samples_ms.iter().enumerate() {
        if v < min_ms {
            min_ms = v;
        }
        if v > max_ms {
            max_ms = v;
        }
        sum += v;
        if i > 0 {
            diff_sum += (v - samples_ms[i - 1]).abs();
        }
    }
    let avg_ms = sum / received as f64;
    let p95_ms = percentile_95(samples_ms);
    let jitter_ms = if received > 1 {
        diff_sum / (received - 1) as f64
    } else {
        0.0
    };
    RttStats {
        sent,
        received,
        loss_pct,
        min_ms,
        avg_ms,
        p95_ms,
        max_ms,
        jitter_ms,
    }
}

pub fn parse_ping_output(stdout: &str, expected_count: usize) -> Option<RttStats> {
    static SAMPLE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static LOSS_UNIX_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static LOSS_WIN_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SUMMARY_UNIX_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SUMMARY_WIN_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let sample_re = SAMPLE_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:time|tempo)\s*([=<])\s*([0-9]+(?:[.,][0-9]+)?)\s*ms").unwrap()
    });
    let loss_unix_re = LOSS_UNIX_RE.get_or_init(|| {
        Regex::new(r"(?i)(\d+)\s+packets transmitted,\s+(\d+)\s+(?:packets\s+)?received,\s+([0-9]+(?:[.,][0-9]+)?)%\s+packet loss").unwrap()
    });
    let loss_win_re = LOSS_WIN_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:Sent|Enviados)\s*=\s*(\d+),\s*(?:Received|Recebidos)\s*=\s*(\d+),\s*(?:Lost|Perdidos)\s*=\s*\d+\s*\(\s*([0-9]+(?:[.,][0-9]+)?)%").unwrap()
    });
    let summary_unix_re = SUMMARY_UNIX_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:rtt|round-trip)\s+min/avg/max(?:/(?:mdev|stddev))?\s*=\s*([0-9]+(?:[.,][0-9]+)?)/([0-9]+(?:[.,][0-9]+)?)/([0-9]+(?:[.,][0-9]+)?)(?:/([0-9]+(?:[.,][0-9]+)?))?\s*ms").unwrap()
    });
    let summary_win_re =
        SUMMARY_WIN_RE.get_or_init(|| Regex::new(r"(?i)M[íi]nimo|Minimum").unwrap());
    let _ = summary_win_re;

    let parse_num = |s: &str| -> Option<f64> { s.replace(',', ".").parse::<f64>().ok() };

    let mut samples = Vec::new();
    for cap in sample_re.captures_iter(stdout) {
        let op = cap.get(1).map(|m| m.as_str()).unwrap_or("=");
        if let Some(val) = cap.get(2).and_then(|m| parse_num(m.as_str())) {
            samples.push(if op == "<" && val <= 1.0 { 0.5 } else { val });
        }
    }

    let (sent, received, loss_pct_opt) = if let Some(c) = loss_unix_re.captures(stdout) {
        (
            c.get(1)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(expected_count),
            c.get(2)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(samples.len()),
            c.get(3).and_then(|m| parse_num(m.as_str())),
        )
    } else if let Some(c) = loss_win_re.captures(stdout) {
        (
            c.get(1)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(expected_count),
            c.get(2)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(samples.len()),
            c.get(3).and_then(|m| parse_num(m.as_str())),
        )
    } else {
        (expected_count.max(samples.len()), samples.len(), None)
    };

    static WIN_RTT_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let win_rtt_re = WIN_RTT_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:Minimum|M[íi]nimo)\s*=\s*([0-9]+(?:[.,][0-9]+)?)\s*ms,\s*(?:Maximum|M[áa]ximo)\s*=\s*([0-9]+(?:[.,][0-9]+)?)\s*ms,\s*(?:Average|M[ée]dia)\s*=\s*([0-9]+(?:[.,][0-9]+)?)\s*ms").unwrap()
    });

    let summary_rtt = if let Some(c) = summary_unix_re.captures(stdout) {
        Some((
            c.get(1).and_then(|m| parse_num(m.as_str()))?,
            c.get(3).and_then(|m| parse_num(m.as_str()))?,
            c.get(2).and_then(|m| parse_num(m.as_str()))?,
            c.get(4).and_then(|m| parse_num(m.as_str())),
        ))
    } else if let Some(c) = win_rtt_re.captures(stdout) {
        Some((
            c.get(1).and_then(|m| parse_num(m.as_str()))?,
            c.get(2).and_then(|m| parse_num(m.as_str()))?,
            c.get(3).and_then(|m| parse_num(m.as_str()))?,
            None,
        ))
    } else {
        None
    };

    if received == 0 && samples.is_empty() && summary_rtt.is_none() {
        return None;
    }

    let loss_pct = loss_pct_opt.unwrap_or_else(|| {
        if sent == 0 {
            0.0
        } else {
            ((sent.saturating_sub(received)) as f64 / sent as f64) * 100.0
        }
    });

    if !samples.is_empty() {
        let mut stats = compute_rtt_jitter_stats(sent, &samples);
        stats.received = received.max(samples.len());
        stats.loss_pct = loss_pct;
        if let Some((min_s, max_s, avg_s, mdev_s)) = summary_rtt {
            stats.min_ms = min_s;
            stats.max_ms = max_s;
            stats.avg_ms = avg_s;
            if stats.jitter_ms == 0.0 {
                if let Some(j) = mdev_s {
                    stats.jitter_ms = j;
                }
            }
        }
        return Some(stats);
    }

    summary_rtt.map(|(min_ms, max_ms, avg_ms, mdev_opt)| RttStats {
        sent,
        received,
        loss_pct,
        min_ms,
        avg_ms,
        p95_ms: max_ms,
        max_ms,
        jitter_ms: mdev_opt.unwrap_or_else(|| {
            if received > 1 {
                (max_ms - min_ms) / 2.0
            } else {
                0.0
            }
        }),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct MtrHop {
    pub ttl: u8,
    pub ip: Option<std::net::Ipv4Addr>,
    pub loss_pct: f64,
    pub min_ms: f64,
    pub avg_ms: f64,
    pub max_ms: f64,
    pub reached_dest: bool,
}

#[cfg(windows)]
mod win_icmp {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, ICMP_ECHO_REPLY, IP_FLAG_DF,
        IP_OPTION_INFORMATION, IP_PACKET_TOO_BIG, IP_SUCCESS, IP_TTL_EXPIRED_TRANSIT,
    };

    pub fn resolve_v4(host: &str) -> Option<Ipv4Addr> {
        if let Ok(ip) = host.trim().parse::<Ipv4Addr>() {
            return Some(ip);
        }
        (host.trim(), 0)
            .to_socket_addrs()
            .ok()?
            .find_map(|sa| match sa {
                SocketAddr::V4(v4) => Some(*v4.ip()),
                SocketAddr::V6(_) => None,
            })
    }

    struct IcmpHandle(HANDLE);

    impl IcmpHandle {
        fn open() -> std::result::Result<Self, String> {
            let h = unsafe { IcmpCreateFile() };
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                return Err("IcmpCreateFile falhou".into());
            }
            Ok(Self(h))
        }
    }

    impl Drop for IcmpHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = IcmpCloseHandle(self.0);
            }
        }
    }

    struct RawEchoReply {
        addr: Ipv4Addr,
        status: u32,
        rtt_ms: f64,
    }

    fn send_one(
        handle: &IcmpHandle,
        dest: Ipv4Addr,
        payload: &[u8],
        ttl: u8,
        df: bool,
        timeout_ms: u32,
    ) -> Option<RawEchoReply> {
        let dest_u32 = u32::from_ne_bytes(dest.octets());
        let opts = IP_OPTION_INFORMATION {
            Ttl: ttl,
            Tos: 0,
            Flags: if df { IP_FLAG_DF as u8 } else { 0 },
            OptionsSize: 0,
            OptionsData: std::ptr::null_mut(),
        };
        let buf_len = std::mem::size_of::<ICMP_ECHO_REPLY>() + payload.len() + 64;
        let mut reply_buf = vec![0u8; buf_len.max(128)];

        let started = Instant::now();
        let count = unsafe {
            IcmpSendEcho(
                handle.0,
                dest_u32,
                payload.as_ptr().cast(),
                payload.len() as u16,
                &opts,
                reply_buf.as_mut_ptr().cast(),
                reply_buf.len() as u32,
                timeout_ms,
            )
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        if count == 0 || reply_buf.len() < 12 {
            return None;
        }
        // `Address`, `Status`, `RoundTripTime` are the leading three `u32` fields
        // in both `ICMP_ECHO_REPLY` and `ICMP_ECHO_REPLY32`.
        let addr_raw = unsafe { std::ptr::read_unaligned(reply_buf.as_ptr().cast::<u32>()) };
        let status = unsafe { std::ptr::read_unaligned(reply_buf.as_ptr().add(4).cast::<u32>()) };
        let win_rtt = unsafe { std::ptr::read_unaligned(reply_buf.as_ptr().add(8).cast::<u32>()) };
        let rtt_ms = if win_rtt == 0 {
            elapsed_ms.clamp(0.01, 0.99)
        } else {
            f64::from(win_rtt)
        };
        Some(RawEchoReply {
            addr: Ipv4Addr::from(addr_raw.to_ne_bytes()),
            status,
            rtt_ms,
        })
    }

    pub fn measure_rtt_v4(
        ip: Ipv4Addr,
        count: usize,
        timeout_ms: u32,
        cancel: &zerith_providers::Cancel,
    ) -> std::result::Result<RttStats, String> {
        let handle = IcmpHandle::open()?;
        let payload = [0x5Au8; 32];
        let mut samples = Vec::with_capacity(count);
        for i in 0..count {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            if let Some(rep) = send_one(&handle, ip, &payload, 64, false, timeout_ms) {
                if rep.status == IP_SUCCESS {
                    samples.push(rep.rtt_ms);
                }
            }
            if i + 1 < count {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        Ok(compute_rtt_jitter_stats(count, &samples))
    }

    pub fn ping_df_mtu_v4(
        ip: Ipv4Addr,
        total_ip_mtu: u16,
        timeout_ms: u32,
    ) -> std::result::Result<bool, String> {
        let handle = IcmpHandle::open()?;
        let payload_len = usize::from(total_ip_mtu.saturating_sub(28));
        let payload = vec![0x5Au8; payload_len];
        match send_one(&handle, ip, &payload, 64, true, timeout_ms) {
            Some(rep) if rep.status == IP_SUCCESS => Ok(true),
            Some(rep) if rep.status == IP_PACKET_TOO_BIG => Ok(false),
            _ => Ok(false),
        }
    }

    pub fn mtr_traceroute_v4(
        ip: Ipv4Addr,
        max_hops: u8,
        probes_per_hop: usize,
        timeout_ms: u32,
        cancel: &zerith_providers::Cancel,
    ) -> std::result::Result<Vec<MtrHop>, String> {
        let handle = IcmpHandle::open()?;
        let payload = [0x5Au8; 32];
        let mut hops = Vec::new();
        for ttl in 1..=max_hops {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let mut hop_ip: Option<Ipv4Addr> = None;
            let mut rtts = Vec::with_capacity(probes_per_hop);
            let mut reached = false;
            for _ in 0..probes_per_hop {
                if cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                if let Some(rep) = send_one(&handle, ip, &payload, ttl, false, timeout_ms) {
                    if rep.status == IP_SUCCESS {
                        hop_ip.get_or_insert(rep.addr);
                        rtts.push(rep.rtt_ms);
                        reached = true;
                    } else if rep.status == IP_TTL_EXPIRED_TRANSIT {
                        hop_ip.get_or_insert(rep.addr);
                        rtts.push(rep.rtt_ms);
                    }
                }
            }
            let stats = compute_rtt_jitter_stats(probes_per_hop, &rtts);
            hops.push(MtrHop {
                ttl,
                ip: hop_ip,
                loss_pct: stats.loss_pct,
                min_ms: stats.min_ms,
                avg_ms: stats.avg_ms,
                max_ms: stats.max_ms,
                reached_dest: reached || hop_ip == Some(ip),
            });
            if reached || hop_ip == Some(ip) {
                break;
            }
        }
        Ok(hops)
    }
}

pub(super) fn measure_icmp_rtt(
    host: &str,
    count: usize,
    exec: &Exec<'_>,
) -> Result<Option<RttStats>> {
    exec.check()?;
    #[cfg(windows)]
    if let Some(ip) = win_icmp::resolve_v4(host) {
        return match win_icmp::measure_rtt_v4(ip, count, 1200, exec.cancel) {
            Ok(stats) => Ok(Some(stats).filter(|s| s.received > 0)),
            Err(e) if e == "cancelled" => Err(ToolError::Cancelled),
            Err(_) => measure_icmp_rtt_subprocess(host, count, exec),
        };
    }
    measure_icmp_rtt_subprocess(host, count, exec)
}

fn measure_icmp_rtt_subprocess(
    host: &str,
    count: usize,
    exec: &Exec<'_>,
) -> Result<Option<RttStats>> {
    let count_str = count.to_string();
    let mut cmd = std::process::Command::new("ping");
    if cfg!(windows) {
        cmd.args(["-n", &count_str, "-w", "1200", host]);
    } else if cfg!(target_os = "macos") {
        cmd.args(["-c", &count_str, "-i", "0.2", "-W", "1200", host]);
    } else {
        cmd.args(["-c", &count_str, "-i", "0.2", "-W", "1", host]);
    }
    let out = match run_command_cancellable(&mut cmd, exec) {
        Ok(o) => o,
        Err(ToolError::Cancelled) => return Err(ToolError::Cancelled),
        Err(ToolError::Timeout(_)) | Err(_) => return Ok(None),
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(parse_ping_output(&text, count).filter(|s| s.received > 0))
}

pub(super) fn ping_with_df_mtu(host: &str, total_ip_mtu: u16, exec: &Exec<'_>) -> Result<bool> {
    exec.check()?;
    #[cfg(windows)]
    if let Some(ip) = win_icmp::resolve_v4(host) {
        if let Ok(ok) = win_icmp::ping_df_mtu_v4(ip, total_ip_mtu, 900) {
            return Ok(ok);
        }
    }
    let payload = total_ip_mtu.saturating_sub(28);
    let payload_str = payload.to_string();
    let mut cmd = std::process::Command::new("ping");
    if cfg!(windows) {
        cmd.args(["-n", "1", "-w", "900", "-f", "-l", &payload_str, host]);
    } else if cfg!(target_os = "macos") {
        cmd.args(["-c", "1", "-W", "900", "-D", "-s", &payload_str, host]);
    } else {
        cmd.args(["-c", "1", "-W", "1", "-M", "do", "-s", &payload_str, host]);
    }
    let res = match run_command_cancellable(&mut cmd, exec) {
        Ok(r) => r,
        Err(ToolError::Cancelled) => return Err(ToolError::Cancelled),
        Err(_) => return Ok(false),
    };
    if !res.status.success() {
        return Ok(false);
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    )
    .to_ascii_lowercase();
    Ok(!combined.contains("fragment")
        && !combined.contains("frag needed")
        && !combined.contains("too long")
        && !combined.contains("100% loss")
        && !combined.contains("100% packet loss")
        && !combined.contains("100.0% packet loss")
        && !combined.contains("100% de perda"))
}

pub fn binary_search_mtu<F>(mut probe: F) -> Result<Option<u16>>
where
    F: FnMut(u16) -> Result<bool>,
{
    if !probe(1280)? {
        return Ok(None);
    }
    if probe(1500)? {
        return Ok(Some(1500));
    }
    let mut lo: u16 = 1280;
    let mut hi: u16 = 1499;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if probe(mid)? {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Ok(Some(lo))
}

pub(super) fn mtu_profile_label(mtu: u16) -> &'static str {
    match mtu {
        1500 => "Ethernet Padrão (1500) — sem encapsulamento redutor",
        1492 => "PPPoE (1492) — overhead de 8 bytes PPPoE",
        1450..=1499 => "VLAN / MPLS / QinQ / PPPoE",
        1420..=1449 => "WireGuard VPN / Túnel (1420–1449)",
        1400..=1419 => "IPsec / L2TP / VXLAN (1400–1419)",
        _ => "GRE + IPsec / Túnel Restrito (1280–1399)",
    }
}

pub(super) fn discover_path_mtu(
    host: &str,
    exec: &Exec<'_>,
) -> Result<Option<(u16, &'static str)>> {
    Ok(binary_search_mtu(|mtu| ping_with_df_mtu(host, mtu, exec))?
        .map(|mtu| (mtu, mtu_profile_label(mtu))))
}

fn probe_single_host_rtt(
    host: &str,
    count: usize,
    tcp_port: u16,
    exec: &Exec<'_>,
) -> Result<(String, RttStats)> {
    use std::net::{TcpStream, ToSocketAddrs};
    exec.check()?;
    if let Some(icmp) = measure_icmp_rtt(host, count, exec)? {
        return Ok(("ICMP".to_string(), icmp));
    }
    let mut samples_ms = Vec::with_capacity(count);
    if let Some(addr) = (host, tcp_port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
    {
        for i in 0..count {
            exec.check()?;
            let started = Instant::now();
            if TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).is_ok() {
                samples_ms.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            if i + 1 < count {
                std::thread::sleep(Duration::from_millis(60));
            }
        }
    }
    Ok((
        format!("TCP/{tcp_port}"),
        compute_rtt_jitter_stats(count, &samples_ms),
    ))
}

fn net_path_sweep(
    hosts: &[String],
    count: usize,
    tcp_port: u16,
    exec: &Exec<'_>,
) -> Result<String> {
    let capped: Vec<String> = hosts.iter().take(32).cloned().collect();
    for h in &capped {
        validate_ssh_token("host", h).map_err(ToolError::BadArguments)?;
    }

    type SweepRow = (String, std::result::Result<(String, RttStats), String>);
    let mut rows: Vec<SweepRow> = Vec::with_capacity(capped.len());
    for chunk in capped.chunks(8) {
        exec.check()?;
        let part: Vec<SweepRow> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|h| {
                    let h = h.clone();
                    s.spawn(move || {
                        let res = probe_single_host_rtt(&h, count, tcp_port, exec)
                            .map_err(|e| e.to_string());
                        (h, res)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|jh| {
                    jh.join()
                        .unwrap_or_else(|_| ("?".into(), Err("panic na sonda".into())))
                })
                .collect()
        });
        rows.extend(part);
    }

    let mut out = format!(
        "## Net Path Sweep ({} host(s), {} sondas)\n\n| Host | Proto | Enviados | Recebidos | Perda | Min ms | Avg ms | P95 ms | Max ms | Jitter ms |\n|---|---|---|---|---|---|---|---|---|---|\n",
        rows.len(),
        count
    );
    for (host, res) in rows {
        match res {
            Ok((proto, st)) => {
                out.push_str(&format!(
                    "| `{}` | {} | {} | {} | {:.0}% | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} |\n",
                    host,
                    proto,
                    st.sent,
                    st.received,
                    st.loss_pct,
                    st.min_ms,
                    st.avg_ms,
                    st.p95_ms,
                    st.max_ms,
                    st.jitter_ms
                ));
            }
            Err(e) => {
                out.push_str(&format!(
                    "| `{}` | erro | {count} | 0 | 100% | - | - | - | - | {} |\n",
                    host,
                    e.replace('|', "\\|")
                ));
            }
        }
    }
    Ok(out)
}

fn format_mtr_hops(hops: &[MtrHop]) -> String {
    let mut out = String::from(
        "\n### Traceroute (MTR)\n\n| Hop | IP | Perda | Min ms | Avg ms | Max ms |\n|---|---|---|---|---|---|\n",
    );
    for h in hops {
        let ip_s =
            h.ip.map(|ip| format!("`{ip}`"))
                .unwrap_or_else(|| "*".into());
        if h.ip.is_none() || h.loss_pct >= 100.0 {
            out.push_str(&format!("| {} | {} | 100% | - | - | - |\n", h.ttl, ip_s));
        } else {
            out.push_str(&format!(
                "| {} | {} | {:.0}% | {:.1} | {:.1} | {:.1} |\n",
                h.ttl, ip_s, h.loss_pct, h.min_ms, h.avg_ms, h.max_ms
            ));
        }
    }
    out
}

pub(super) fn net_path(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let count = args["count"].as_u64().unwrap_or(4).clamp(1, 10) as usize;
    let tcp_port = args["port"].as_u64().unwrap_or(22).min(65535) as u16;
    let hosts_sweep: Vec<String> = args["hosts"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !hosts_sweep.is_empty() {
        return net_path_sweep(&hosts_sweep, count, tcp_port, exec);
    }

    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let (target_host, target_port, label_prefix) = if opt_str(args, "device").is_some() {
        let dev = resolve_connect_device(args, ctx)?;
        if let Some(vpn_name) = dev.vpn.as_deref().filter(|s| !s.trim().is_empty()) {
            let profiles = super::list_wireguard_profiles(ctx.workspace, Some(&root));
            let tunnels = super::system_wireguard_tunnels();
            if super::endpoint_needs_vpn(&dev, &profiles, &tunnels).0 {
                let _ = ensure_exclusive_wireguard_vpn(vpn_name, ctx.workspace, &root);
            }
        }
        (
            dev.host.clone(),
            args["port"].as_u64().map(|p| p as u16).unwrap_or(dev.port),
            format!("{} ({})", dev.display_qualified_name(), dev.host),
        )
    } else {
        let h = str_arg(args, "host")?.trim().to_string();
        (h.clone(), tcp_port, h)
    };
    validate_ssh_token("host", &target_host).map_err(ToolError::BadArguments)?;

    let discover_mtu = args["discover_mtu"].as_bool().unwrap_or(true);
    let run_trace = args["traceroute"].as_bool().unwrap_or(false);

    // 1. Measure RTT, loss, p95 & jitter via ICMP first; fall back to TCP connect if blocked.
    let (proto_raw, stats) = probe_single_host_rtt(&target_host, count, target_port, exec)?;
    let proto_label = if proto_raw == "ICMP" {
        "ICMP".to_string()
    } else {
        format!("{proto_raw} — fallback ICMP indisponível")
    };

    let mut lines = vec![format!("## Net Path Diagnostics — `{label_prefix}`")];
    lines.push(format!(
        "- **Latência & Jitter ({proto_label}):** enviados={}, recebidos={}, perda=`{:.0}%` · min=`{:.1} ms` · avg=`{:.1} ms` · **p95=`{:.1} ms`** · max=`{:.1} ms` · **jitter=`{:.1} ms`**",
        stats.sent, stats.received, stats.loss_pct, stats.min_ms, stats.avg_ms, stats.p95_ms, stats.max_ms, stats.jitter_ms
    ));

    // 2. Automatic Path MTU Discovery (Binary Search 1280..=1500 with Don't-Fragment ICMP)
    if discover_mtu {
        exec.check()?;
        match discover_path_mtu(&target_host, exec)? {
            Some((mtu, profile)) => {
                let mss = mtu.saturating_sub(40);
                lines.push(format!(
                    "- **Path MTU Descoberto (DF=1):** **`{mtu} bytes`** ({profile}) · TCP MSS recomendado: `ip tcp adjust-mss {mss}`"
                ));
            }
            None => {
                lines.push(
                    "- **Path MTU (DF=1):** ICMP bloqueado ou indisponível no caminho (use TCP MSS clamping preventivo `1380` se houver suspeita de blackhole em túnel)".into(),
                );
            }
        }
    }

    // 3. Optional MTR-style Traceroute
    if run_trace {
        exec.check()?;
        #[cfg(windows)]
        let native_hops = win_icmp::resolve_v4(&target_host)
            .and_then(|ip| win_icmp::mtr_traceroute_v4(ip, 15, 2, 800, exec.cancel).ok())
            .filter(|h| !h.is_empty());
        #[cfg(not(windows))]
        let native_hops: Option<Vec<MtrHop>> = None;

        if let Some(hops) = native_hops {
            lines.push(format_mtr_hops(&hops));
        } else {
            let mut cmd = if cfg!(windows) {
                let mut c = std::process::Command::new("tracert");
                c.args(["-d", "-h", "15", "-w", "800", &target_host]);
                c
            } else {
                let mut c = std::process::Command::new("traceroute");
                c.args(["-n", "-m", "15", "-w", "1", &target_host]);
                c
            };
            if let Ok(out) = run_command_cancellable(&mut cmd, exec) {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !text.is_empty() {
                    lines.push(format!("\n### Traceroute\n```text\n{text}\n```"));
                }
            }
        }
    }

    Ok(lines.join("\n"))
}

#[cfg(test)]
mod path_native_tests {
    use super::*;

    #[test]
    fn rtt_stats_computes_p95_accurately() {
        let samples: Vec<f64> = (1..=20).map(|n| n as f64).collect();
        let st = compute_rtt_jitter_stats(20, &samples);
        assert_eq!(st.sent, 20);
        assert_eq!(st.received, 20);
        assert!((st.p95_ms - 19.0).abs() < 1e-6, "p95={}", st.p95_ms);
        assert!((st.min_ms - 1.0).abs() < 1e-6);
        assert!((st.max_ms - 20.0).abs() < 1e-6);
    }

    #[cfg(windows)]
    #[test]
    fn windows_native_icmp_echo_and_mtr_succeed_on_loopback() {
        use std::net::Ipv4Addr;
        let cancel = zerith_providers::Cancel::default();
        let st = win_icmp::measure_rtt_v4(Ipv4Addr::LOCALHOST, 2, 1000, &cancel).unwrap();
        assert_eq!(st.sent, 2);
        assert!(st.received >= 1, "expected >=1 reply, got {st:?}");
        assert!(st.loss_pct <= 50.0);

        let mtu_ok = win_icmp::ping_df_mtu_v4(Ipv4Addr::LOCALHOST, 1500, 1000).unwrap();
        assert!(mtu_ok);

        let hops = win_icmp::mtr_traceroute_v4(Ipv4Addr::LOCALHOST, 3, 1, 1000, &cancel).unwrap();
        assert!(!hops.is_empty());
        assert!(hops.last().unwrap().reached_dest);
    }
}
