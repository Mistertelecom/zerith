//! The handshake is proven against scripts that answer like servers, so the
//! suite needs no network and no installed MCP server. One speaks the
//! handshake revisions (2025-11-25 and earlier), one the stateless
//! 2026-07-28 revision: the client finds out which with `server/discover`.

#[cfg(windows)]
use zerith_mcp::{Client, Era};

/// A handshake-era server: rejects `server/discover` (unknown method),
/// then answers `initialize`, takes `notifications/initialized` and lists.
#[cfg(windows)]
const LEGACY: &str = r#"
$null = [Console]::In.ReadLine()
[Console]::Out.WriteLine('{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"Method not found"}}')
[Console]::Out.Flush()
$null = [Console]::In.ReadLine()
[Console]::Out.WriteLine('{"jsonrpc":"2.0","id":2,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"t","version":"0"}}}')
[Console]::Out.Flush()
$null = [Console]::In.ReadLine()
$null = [Console]::In.ReadLine()
[Console]::Out.WriteLine('{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object"}}]}}')
[Console]::Out.Flush()
"#;

/// A stateless server: answers `server/discover`, then lists tools only for
/// a request whose `_meta` names its version (no `initialize` ever comes).
#[cfg(windows)]
const MODERN: &str = r#"
$null = [Console]::In.ReadLine()
[Console]::Out.WriteLine('{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"ttlMs":0,"cacheScope":"private"}}')
[Console]::Out.Flush()
$req = [Console]::In.ReadLine()
if ($req -match '"io.modelcontextprotocol/protocolVersion":"2026-07-28"' -and $req -match '"tools/list"') {
  [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":2,"result":{"resultType":"complete","tools":[{"name":"echo"}],"ttlMs":0,"cacheScope":"private"}}')
} else {
  [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":2,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2026-07-28"]}}}')
}
[Console]::Out.Flush()
"#;

#[cfg(windows)]
fn connect(tag: &str, script_text: &str) -> (Client, std::path::PathBuf) {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let script = dir.join(format!("mcp-{tag}-{}.ps1", std::process::id()));
    std::fs::write(&script, script_text).unwrap();
    let c = Client::connect(
        "test",
        "powershell",
        &[
            "-NoProfile".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-File".to_string(),
            script.display().to_string(),
        ],
    )
    .expect("connect");
    (c, script)
}

#[test]
#[cfg(windows)]
fn a_handshake_server_gets_initialize_after_the_probe() {
    let (mut c, script) = connect("legacy", LEGACY);
    assert_eq!(c.era(), Era::Legacy);
    let tools = c.tools().expect("tools");
    assert_eq!(tools[0].name, "echo");
    assert!(c.pid() > 0);
    let _ = std::fs::remove_file(&script);
}

#[test]
#[cfg(windows)]
fn a_server_that_dies_on_the_probe_is_restarted_for_a_legacy_handshake() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let marker = dir.join(format!("mcp-die-{}.flag", std::process::id()));
    let script = dir.join(format!("mcp-die-{}.ps1", std::process::id()));
    let body = format!(
        r#"
$marker = '{marker}'
if (-not (Test-Path $marker)) {{
  New-Item -ItemType File -Path $marker | Out-Null
  exit 0
}}
$null = [Console]::In.ReadLine()
[Console]::Out.WriteLine('{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}},"serverInfo":{{"name":"t","version":"0"}}}}}}')
[Console]::Out.Flush()
$null = [Console]::In.ReadLine()
$null = [Console]::In.ReadLine()
[Console]::Out.WriteLine('{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"echo","description":"echo","inputSchema":{{"type":"object"}}}}]}}}}')
[Console]::Out.Flush()
"#,
        marker = marker.display()
    );
    std::fs::write(&script, body).unwrap();
    let mut c = Client::connect(
        "test",
        "powershell",
        &[
            "-NoProfile".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-File".to_string(),
            script.display().to_string(),
        ],
    )
    .expect("reconecta após o servidor morrer no probe");
    assert_eq!(c.era(), Era::Legacy);
    let tools = c.tools().expect("tools");
    assert_eq!(tools[0].name, "echo");
    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&marker);
}

#[test]
#[cfg(windows)]
fn a_stateless_server_gets_meta_on_every_request_and_no_handshake() {
    let (mut c, script) = connect("modern", MODERN);
    assert_eq!(c.era(), Era::Modern);
    let tools = c.tools().expect("tools");
    assert_eq!(tools[0].name, "echo");
    let _ = std::fs::remove_file(&script);
}
