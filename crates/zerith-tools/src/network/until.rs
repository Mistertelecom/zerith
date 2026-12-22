//! `terminal_batch` with `until`: read again until the device shows what the
//! task is waiting for (an ONT back online, a PPPoE session up), instead of a
//! fixed `sleep` and another round with the model.
//!
//! Only reads are repeated. Anything the classifier does not call a read is
//! refused before a byte reaches the device.

use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

use super::*;

/// Pause between two reads.
// ponytail: fixed; a parameter costs schema tokens on every request.
const EVERY: Duration = Duration::from_secs(3);
const DEFAULT_SECS: u64 = 60;
const MAX_SECS: u64 = 300;

/// What one command printed, without the echo of the command and without the
/// Zerith's own notes: an `until` must not be satisfied by the question.
pub(super) fn without_echo(out: &str, sent: &str) -> String {
    let squeeze = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let command = squeeze(sent);
    // The echo may be wrapped over several lines: compare without blanks.
    let mut body = out;
    if !command.is_empty() {
        let shown: Vec<(usize, char)> = out
            .char_indices()
            .filter(|(_, c)| !c.is_whitespace())
            .collect();
        let chars: Vec<char> = command.chars().collect();
        if let Some(at) = shown
            .windows(chars.len())
            .position(|w| w.iter().map(|(_, c)| *c).eq(chars.iter().copied()))
        {
            let (i, c) = shown[at + chars.len() - 1];
            body = &out[i + c.len_utf8()..];
        }
    }
    let mut lines: Vec<&str> = body
        .lines()
        .filter(|l| !l.trim_start().starts_with('[') && !l.contains(sent))
        .collect();
    // The prompt the device is back at.
    while lines.last().is_some_and(|l| {
        let l = l.trim_end();
        l.is_empty() || l.ends_with('#') || l.ends_with('>')
    }) {
        lines.pop();
    }
    lines.join("\n")
}

/// Sleeps, waking at once on a cancel. False when cancelled.
fn pause(exec: &Exec<'_>) -> bool {
    let end = Instant::now() + EVERY;
    while Instant::now() < end {
        if exec.cancel.is_cancelled() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

pub(super) fn wait(
    pattern: &str,
    args: &Value,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<String> {
    let wanted = Regex::new(pattern).map_err(|e| ToolError::BadArguments(format!("until: {e}")))?;
    let id = str_arg(args, "id")?;
    let vendor = terminal::terminal_meta(id)
        .and_then(|(v, _, _)| v)
        .and_then(|v| Vendor::parse(&v))
        .unwrap_or_default();
    if let Some((cmd, _)) = batch_items(args)
        .into_iter()
        .find(|(c, _)| classify_network_command(vendor, c) != NetCmdRisk::ReadOnly)
    {
        return Err(ToolError::BadArguments(format!(
            "until só repete comandos de leitura, e `{cmd}` não é: rode-o sem `until` e depois \
             espere com a consulta"
        )));
    }
    let limit = Duration::from_secs(
        args["until_secs"]
            .as_u64()
            .unwrap_or(DEFAULT_SECS)
            .clamp(1, MAX_SECS),
    );
    let started = Instant::now();
    let mut reads = 0;
    loop {
        let batch = run_batch(args, ctx, exec)?;
        reads += 1;
        let secs = started.elapsed().as_secs();
        let verdict = if batch.broken {
            format!("[espera encerrada sem repetir: veja o erro abaixo ({reads} leitura(s))]")
        } else if wanted.is_match(&batch.output) {
            format!("[condição atendida em {secs}s, {reads} leitura(s)]")
        } else if started.elapsed() + EVERY >= limit || Instant::now() + EVERY >= exec.deadline {
            format!("[condição NÃO atendida em {secs}s, {reads} leitura(s); a última está abaixo]")
        } else if !pause(exec) {
            format!("[espera cancelada após {secs}s]")
        } else {
            continue;
        };
        return Ok(format!("{verdict}\n{}", batch.text));
    }
}

#[cfg(test)]
mod tests {
    use super::without_echo;

    #[test]
    fn the_echo_does_not_answer_the_question() {
        let out = "OLT# show onu state\r\nINACTIVE\r\nOLT#";
        assert_eq!(without_echo(out, "show onu state").trim(), "INACTIVE");
        // Wrapped echo, as a narrow terminal prints it.
        let out = "[admin@R] > /ppp active print where na\r\nme=\"ana\"\r\n 0 ana\r\n[admin@R] >";
        let got = without_echo(out, "/ppp active print where name=\"ana\"");
        assert_eq!(got.trim(), "0 ana");
        // Nothing came back: only the echo and the prompt.
        let out = "OLT# show onu ana\r\nOLT#";
        assert_eq!(without_echo(out, "show onu ana"), "");
    }
}
