//! Integration tests of the read-only v1.2 extensions
//! (`docs/mobile-extensions.md`): `GET /v1/inventory`, `GET /v1/memory`,
//! `GET /v1/usage` — over real HTTP against a temporary data root with a real
//! inventory, a real SQLite database and a fake file-backed vault.
//!
//! Security is the main assertion: fake secrets placed in the inventory, in
//! the state cache, in the vault and in memory texts must never appear in the
//! responses, and vault entry names must never be exposed either.

mod common;

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use common::*;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use zerith_memory::SqliteMemory;
use zerith_mobile::engine::ExecOutcome;
use zerith_sessions::{NewUsageRecord, Store};

// ---------------------------------------------------------------------------
// Fake vault (file backend under a throw-away ZERITH_HOME)
// ---------------------------------------------------------------------------

/// Points the process-wide vault at a throw-away `ZERITH_HOME` with the `file`
/// backend *before* the first secrets call, so the real user's keyring/vault
/// is never touched by these tests.
fn fake_vault() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "zerith-mobile-ext-vault-{}-{}",
            std::process::id(),
            zerith_mobile::util::random_hex(4)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: called once, before any other thread of this test binary
        // touches `zerith_core::secrets` (the HTTP inventory handler is the
        // only caller and every inventory test calls this first).
        std::env::set_var("ZERITH_HOME", &dir);
        std::env::set_var("ZERITH_SECRETS_BACKEND", "file");
        // Forces secrets::active() to initialize now, with the env above.
        let _ = zerith_core::secrets::list_secrets();
        dir
    })
}

fn put_secret(name: &str, value: &str) {
    fake_vault();
    zerith_core::secrets::set_secret(name, value)
        .unwrap_or_else(|e| panic!("não foi possível gravar o segredo falso {name}: {e}"));
}

fn vault_names() -> Vec<String> {
    fake_vault();
    zerith_core::secrets::list_secrets().unwrap_or_default()
}

fn noop_env() -> TestEnv {
    TestEnv::start(mock(|job, _io, emit| {
        emit("delta", json!({"text": "ok"}));
        ExecOutcome::Done(report(job, "ok", 1, None))
    }))
}

fn write_file(path: &std::path::Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn device_keys(device: &Value) -> Vec<String> {
    let mut keys: Vec<String> = device.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

/// The contract's device allowlist: a response device has exactly these keys.
const DEVICE_FIELDS: [&str; 20] = [
    "client",
    "credentialConfigured",
    "description",
    "detectedOs",
    "host",
    "id",
    "jumpHost",
    "lastDetail",
    "lastReachable",
    "lastRttMs",
    "lastSeenAt",
    "name",
    "observedHostname",
    "port",
    "role",
    "site",
    "tags",
    "transport",
    "user",
    "vendor",
];

// ---------------------------------------------------------------------------
// GET /v1/inventory
// ---------------------------------------------------------------------------

/// All inventory fixtures in one place. Returns the list of markers that must
/// never appear in a response.
fn seed_inventory(env: &TestEnv) -> Vec<&'static str> {
    // Two fake vault entries (values are also markers): the device's own ref
    // and the client's default ref. The enable/snmp refs are deliberately NOT
    // in the vault.
    put_secret("net_alfa_borda_e2e", "ValorCofreBorda#987");
    put_secret("net_client_alfa_e2e", "ValorCofreCliente#456");

    // Global inventory (<root>/inventory.toml).
    write_file(
        &env.root.join("inventory.toml"),
        r#"
[[clients]]
name = "alfa"
user = "netops"
secret_ref = "net_client_alfa_e2e"
jump_host = "jump.alfa.example"
vpn = "wg-alfa"
snmp_community_ref = "net_client_alfa_snmp_e2e"

[[clients]]
name = "vazio"
user = "ninguem"

[[devices]]
name = "borda"
client = "alfa"
site = "POP Centro"
host = "198.51.100.10"
port = 9090
user = "netops"
vendor = "mikrotik_router_os"
role = "border"
transport = "ssh"
secret_ref = "net_alfa_borda_e2e"
enable_secret_ref = "net_alfa_borda_enable_e2e"
snmp_community_ref = "net_alfa_borda_snmp_e2e"
identity_file = "C:\\Users\\joao\\.ssh\\id_ed25519_SECRETPATH"
jump_host = "jump.alfa.example"
tags = ["alfa", "producao"]
description = """Borda principal do cliente Alfa
senha: SuperSenhaBorda123
Contato: netops@example.com"""
fallback_access = [{ host = "10.99.99.99", label = "fallback-REF-999", user = "fallback_user_ref" }]

[[devices]]
name = "zzz-online"
client = "Alfa"
host = "10.0.0.9"
port = 22
user = "admin"
vendor = "cisco_ios"
role = "access"
transport = "ssh"

[[devices]]
name = "aaa-offline"
client = "Beta"
host = "10.0.0.5"
port = 22
user = "admin"
vendor = "cisco_ios"
role = "core"
transport = "ssh"
description = "Equipamento sem credencial; community no cofre do cliente"

[[devices]]
name = "solto"
host = "192.168.1.50"
port = 23
user = "admin"
vendor = "generic"
role = "lab"
transport = "telnet"
"#,
    );

    // Workspace inventory (<workspace>/.zerith/inventory.toml): merged on top.
    write_file(
        &env.workspace.join(".zerith").join("inventory.toml"),
        r#"
[[devices]]
name = "local-01"
client = "alfa"
host = "192.168.0.10"
port = 22
user = "admin"
vendor = "generic"
role = "lab"
transport = "ssh"
description = "Dispositivo da pasta; api_key=chaveLocalXYZ123"
"#,
    );

    // Passive states (<root>/inventory_state.json), keyed by composite key,
    // timestamps in seconds as the runtime writes them.
    write_file(
        &env.root.join("inventory_state.json"),
        &json!({
            "alfa::borda": {
                "observed_hostname": "borda-pop",
                "detected_os": "RouterOS 7",
                "last_reachable": true,
                "last_seen_at": 1_797_219_594i64,
                "last_rtt_ms": 12,
                "last_detail": "net_connect (conectado); password=DetailSecret777"
            },
            "alfa::zzz-online": {
                "last_reachable": true,
                "last_seen_at": 1_797_219_600i64,
                "last_detail": "ok"
            },
            "beta::aaa-offline": {
                "last_reachable": false,
                "last_seen_at": 1_797_200_000i64,
                "last_detail": "timeout; token: DetailTokenABC"
            },
            "alfa::local-01": {
                "last_detail": format!("{} community: LastDetailCommunity", "x".repeat(260))
            }
        })
        .to_string(),
    );

    vec![
        // field names that must never be serialized
        "secret_ref",
        "secretRef",
        "default_secret_ref",
        "defaultSecretRef",
        "enable_secret_ref",
        "enableSecretRef",
        "snmp_community_ref",
        "snmpCommunityRef",
        "identity_file",
        "identityFile",
        "fallback_access",
        "fallbackAccess",
        "wg-alfa", // vpn is not part of the contract and never serialized
        // vault entry names
        "net_alfa_borda_e2e",
        "net_client_alfa_e2e",
        "net_alfa_borda_enable_e2e",
        "net_alfa_borda_snmp_e2e",
        "net_client_alfa_snmp_e2e",
        // vault values
        "ValorCofreBorda#987",
        "ValorCofreCliente#456",
        // identity file / fallback access
        "SECRETPATH",
        "fallback-REF-999",
        "fallback_user_ref",
        "10.99.99.99",
        // credential-like text in descriptions/details
        "SuperSenhaBorda123",
        "DetailSecret777",
        "DetailTokenABC",
        "chaveLocalXYZ123",
        "LastDetailCommunity",
        "comunidadeSecreta",
    ]
}

#[test]
fn inventory_is_sanitized_grouped_and_never_exposes_secrets() {
    fake_vault();
    let env = noop_env();
    let forbidden = seed_inventory(&env);

    let (s, inv) = env.get("/v1/inventory");
    assert_eq!(s, 200, "{inv}");
    let text = inv.to_string();
    for marker in &forbidden {
        assert!(
            !text.contains(marker),
            "inventário vazou {marker:?}: {text}"
        );
    }
    // No filesystem paths in the payload.
    for p in [
        env.root.to_string_lossy().into_owned(),
        env.workspace.to_string_lossy().into_owned(),
        env.dir.path().to_string_lossy().into_owned(),
    ] {
        assert!(!text.contains(&p), "inventário vazou caminho {p:?}: {text}");
    }

    // ---- Structure and summary.
    let mut top: Vec<&str> = inv
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    top.sort();
    assert_eq!(top, vec!["clients", "generatedAt", "summary"]);
    assert!(inv["generatedAt"].as_i64().unwrap() > 0);
    // Clients: alfa (2 online + 1 unknown), Beta (1 offline), null (1 unknown).
    assert_eq!(
        inv["summary"],
        json!({"total": 5, "clients": 3, "online": 2, "offline": 1, "unknown": 2})
    );
    let groups = inv["clients"].as_array().unwrap();
    assert_eq!(groups.len(), 3, "{groups:?}");
    let group_clients: Vec<&Value> = groups.iter().map(|g| &g["client"]).collect();
    assert_eq!(
        group_clients,
        vec![&json!("alfa"), &json!("Beta"), &Value::Null],
        "A→Z, null por último"
    );

    // Group alfa: online first (borda, zzz-online), then the unknown local-01.
    let alfa = &groups[0];
    assert_eq!(alfa["total"], 3);
    assert_eq!(alfa["online"], 2);
    assert_eq!(alfa["offline"], 0);
    assert_eq!(alfa["unknown"], 1);
    let alfa_names: Vec<&str> = alfa["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        alfa_names,
        vec!["borda", "zzz-online", "local-01"],
        "online primeiro, depois nome"
    );

    // Every device object contains exactly the contract's fields — nothing more.
    for g in groups {
        for d in g["devices"].as_array().unwrap() {
            let mut keys = device_keys(d);
            keys.sort();
            let mut expected: Vec<String> = DEVICE_FIELDS.iter().map(|s| s.to_string()).collect();
            expected.sort();
            assert_eq!(keys, expected, "campos do device fora do contrato: {d}");
        }
    }

    // ---- borda: every contract field.
    let borda = &alfa["devices"][0];
    assert_eq!(borda["id"], "alfa/borda");
    assert_eq!(borda["name"], "borda");
    assert_eq!(borda["client"], "alfa");
    assert_eq!(borda["site"], "POP Centro");
    assert_eq!(borda["host"], "198.51.100.10");
    assert_eq!(borda["port"], 9090);
    assert_eq!(borda["user"], "netops");
    assert_eq!(borda["vendor"], "mikrotik_router_os");
    assert_eq!(borda["role"], "border");
    assert_eq!(borda["transport"], "ssh");
    assert_eq!(borda["jumpHost"], "jump.alfa.example");
    assert_eq!(borda["tags"], json!(["alfa", "producao"]));
    assert_eq!(borda["observedHostname"], "borda-pop");
    assert_eq!(borda["detectedOs"], "RouterOS 7");
    assert_eq!(borda["lastReachable"], true);
    assert_eq!(
        borda["lastSeenAt"], 1_797_219_594_000i64,
        "state guarda segundos; API devolve ms"
    );
    assert_eq!(borda["lastRttMs"], 12);
    assert_eq!(
        borda["credentialConfigured"], true,
        "secret_ref próprio existe no cofre"
    );
    let desc = borda["description"].as_str().unwrap();
    assert!(
        desc.starts_with("Borda principal do cliente Alfa"),
        "{desc}"
    );
    assert!(
        desc.contains("Contato: netops@example.com"),
        "contexto comum preservado: {desc}"
    );
    assert!(desc.contains("[redacted]"), "{desc}");
    assert!(!desc.contains("SuperSenhaBorda123"));
    assert!(
        !desc.contains("senha"),
        "a linha da senha inteira é redigida: {desc}"
    );
    let detail = borda["lastDetail"].as_str().unwrap();
    assert!(detail.starts_with("net_connect (conectado)"), "{detail}");
    assert!(detail.ends_with("[redacted]"), "{detail}");
    assert!(!detail.contains("DetailSecret777"));

    // ---- zzz-online: no own secret_ref; inherits the client's default credential.
    let zzz = &alfa["devices"][1];
    assert_eq!(
        zzz["id"], "alfa/zzz-online",
        "id usa o nome canônico do cliente (perfil)"
    );
    assert_eq!(
        zzz["client"], "alfa",
        "cliente normalizado pelo perfil (Alfa -> alfa)"
    );
    assert_eq!(
        zzz["credentialConfigured"], true,
        "credencial herdada do cliente"
    );
    assert_eq!(zzz["lastReachable"], true);
    assert!(zzz["description"].is_null());
    assert_eq!(
        zzz["jumpHost"], "jump.alfa.example",
        "jump_host herdado do perfil do cliente (dado de inventário)"
    );
    assert_eq!(zzz["lastDetail"], "ok");

    // ---- local-01 (workspace inventory): inherits the credential too; long detail capped.
    let local = &alfa["devices"][2];
    assert_eq!(local["id"], "alfa/local-01");
    assert_eq!(local["host"], "192.168.0.10");
    assert_eq!(
        local["credentialConfigured"], true,
        "credencial herdada do cliente"
    );
    assert!(local["lastReachable"].is_null(), "sem estado -> null");
    assert!(local["lastSeenAt"].is_null());
    assert!(local["lastRttMs"].is_null());
    let local_desc = local["description"].as_str().unwrap();
    assert!(
        local_desc.starts_with("Dispositivo da pasta"),
        "{local_desc}"
    );
    assert!(local_desc.ends_with("[redacted]"), "{local_desc}");
    assert!(!local_desc.contains("chaveLocalXYZ123"));
    let local_detail = local["lastDetail"].as_str().unwrap();
    assert!(
        local_detail.chars().count() <= 200,
        "lastDetail limitado a 200 chars: {}",
        local_detail.chars().count()
    );
    // O texto é redigido antes de ser cortado; o segredo fica depois do
    // limite de 200 chars, então o corte já o elimina (e o marcador também).
    assert!(!local_detail.contains("LastDetailCommunity"));
    assert!(local_detail.ends_with('…'), "{local_detail}");

    // ---- Beta group: offline device without any credential.
    let beta = &groups[1];
    assert_eq!(beta["client"], "Beta");
    assert_eq!(beta["total"], 1);
    assert_eq!(beta["offline"], 1);
    let aaa = &beta["devices"][0];
    assert_eq!(aaa["id"], "Beta/aaa-offline");
    assert_eq!(aaa["lastReachable"], false);
    assert_eq!(aaa["lastSeenAt"], 1_797_200_000_000i64);
    assert_eq!(
        aaa["credentialConfigured"], false,
        "sem cofre para o device nem para o cliente"
    );
    assert!(aaa["lastRttMs"].is_null());
    let aaa_desc = aaa["description"].as_str().unwrap();
    assert_eq!(
        aaa_desc, "Equipamento sem credencial [redacted]",
        "padrão `community ... no cofre` redigido"
    );
    let aaa_detail = aaa["lastDetail"].as_str().unwrap();
    assert!(aaa_detail.starts_with("timeout"), "{aaa_detail}");
    assert!(aaa_detail.ends_with("[redacted]"), "{aaa_detail}");
    assert!(!aaa_detail.contains("DetailTokenABC"));

    // ---- No-client group: id "_/name", null client, unknown state.
    let none = &groups[2];
    assert_eq!(none["client"], Value::Null);
    let solto = &none["devices"][0];
    assert_eq!(solto["id"], "_/solto");
    assert_eq!(solto["client"], Value::Null);
    assert_eq!(solto["lastReachable"], Value::Null);
    assert_eq!(solto["lastSeenAt"], Value::Null);
    assert_eq!(solto["lastDetail"], Value::Null);
    assert_eq!(solto["credentialConfigured"], false);

    // The fake vault really contains the two names (the test is not vacuous).
    let names = vault_names();
    assert!(names.iter().any(|n| n == "net_alfa_borda_e2e"), "{names:?}");
    assert!(
        names.iter().any(|n| n == "net_client_alfa_e2e"),
        "{names:?}"
    );
    assert!(!names.iter().any(|n| n == "net_alfa_borda_enable_e2e"));

    // ---- Read-only: repeated GETs return the same summary and modify nothing on disk.
    let before = std::fs::read_to_string(env.root.join("inventory.toml")).unwrap();
    let (s2, inv2) = env.get("/v1/inventory");
    assert_eq!(s2, 200);
    assert_eq!(inv2["summary"], inv["summary"]);
    assert_eq!(
        std::fs::read_to_string(env.root.join("inventory.toml")).unwrap(),
        before
    );
}

#[test]
fn inventory_handles_empty_missing_and_malformed_sources() {
    fake_vault();
    // No inventory files at all: empty, well-formed document.
    let env = noop_env();
    let (s, inv) = env.get("/v1/inventory");
    assert_eq!(s, 200, "{inv}");
    assert_eq!(
        inv["summary"],
        json!({"total": 0, "clients": 0, "online": 0, "offline": 0, "unknown": 0})
    );
    assert_eq!(inv["clients"], json!([]));
    assert!(inv["generatedAt"].as_i64().unwrap() > 0);

    // A malformed inventory must be a generic 500: no path, no file content,
    // no secret from the broken file.
    let broken_secret = "MalformedSecretNaoPodeVazar123";
    write_file(
        &env.workspace.join(".zerith").join("inventory.toml"),
        &format!("[[devices]]\nname = \"x\"\nhost = \"1.2.3.4\"\npassword = \"{broken_secret}\n"),
    );
    let (s, e) = env.get("/v1/inventory");
    assert_error(s, &e, 500, "internal_error");
    let text = e.to_string();
    assert!(
        !text.contains(broken_secret),
        "erro vazou conteúdo do arquivo: {text}"
    );
    assert!(
        !text.contains("invalido") && !text.contains("inválido"),
        "erro não deve ecoar o parser: {text}"
    );
    for p in [
        env.root.to_string_lossy(),
        env.workspace.to_string_lossy(),
        env.dir.path().to_string_lossy(),
    ] {
        assert!(
            !text.contains(p.as_ref()),
            "erro vazou caminho {p:?}: {text}"
        );
    }
    assert!(
        !text.contains("C:\\") && !text.contains("D:\\"),
        "erro vazou caminho: {text}"
    );

    // Method not allowed on a known path; OPTIONS without Origin is a plain
    // 204 and browser traffic (Origin) is refused — the local API is not CORS.
    let (s, e) = env.post("/v1/inventory", json!({}));
    assert_error(s, &e, 405, "method_not_allowed");
    let raw = env.raw("OPTIONS /v1/inventory HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 204 No Content\r\n"), "{raw}");
    assert!(
        !raw.to_ascii_lowercase().contains("access-control-"),
        "{raw}"
    );
    let raw =
        env.raw("OPTIONS /v1/inventory HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://x\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{raw}");
    assert!(raw.contains("\"code\":\"forbidden\""), "{raw}");
    // The 500 error carries no CORS header either.
    let raw = env.raw("GET /v1/inventory HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(
        raw.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
        "{raw}"
    );
    assert!(
        !raw.to_ascii_lowercase().contains("access-control-"),
        "{raw}"
    );
}

// ---------------------------------------------------------------------------
// GET /v1/memory
// ---------------------------------------------------------------------------

const MEM_SECRET_TEXT: &str =
    "A senha do roteador é senha: SuperSenhaMem123 e o token: MemTokenXYZ";
const MEM_PAGE_SECRET: &str = "api_key: PageApiKeyXYZ";

fn seed_memory(db: &std::path::Path) -> Vec<i64> {
    // Opening through SqliteMemory creates/updates the schema exactly as the
    // runtime does; raw rows are then inserted directly so the stored text
    // really contains credential-like material (the public `remember` refuses
    // it, which would make the redaction assertion vacuous).
    let _ = SqliteMemory::open(db).expect("criar schema de memória");
    let conn = Connection::open(db).unwrap();
    let insert_fact = |scope: &str,
                       kind: &str,
                       text: &str,
                       source: Option<&str>,
                       confidence: &str,
                       proof: i64,
                       occurred: Option<i64>,
                       created: i64,
                       updated: i64|
     -> i64 {
        conn.execute(
            "INSERT INTO memory_facts(scope, kind, text, source, session_id, confidence, created_at, updated_at, proof_count, occurred_at)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8, ?9)",
            params![scope, kind, text, source, confidence, created, updated, proof, occurred],
        )
        .unwrap();
        conn.last_insert_rowid()
    };
    // F1: confirmed fact, manual, proof 3.
    let f1 = insert_fact(
        "user:local",
        "fact",
        "O cliente Alfa usa MikroTik na borda",
        Some("manual"),
        "confirmed",
        3,
        None,
        1000,
        5000,
    );
    // F2: inferred preference with occurrence timestamp.
    let f2 = insert_fact(
        "project:D:/projetos/alfa",
        "preference",
        "Preferência: usar sempre IPv6 quando disponível",
        None,
        "inferred",
        1,
        Some(1500),
        2000,
        6000,
    );
    // F3: will be superseded by F4 (history row stays, flagged superseded).
    let f3 = insert_fact(
        "user:local",
        "fact",
        "Fato antigo que será substituído",
        Some("manual"),
        "confirmed",
        1,
        None,
        1500,
        4000,
    );
    let f4 = insert_fact(
        "user:local",
        "decision",
        "Fato novo que substitui o antigo",
        Some("session-abc"),
        "confirmed",
        2,
        None,
        1600,
        7000,
    );
    conn.execute(
        "UPDATE memory_facts SET superseded_by = ?1 WHERE id = ?2",
        params![f4, f3],
    )
    .unwrap();
    // F5: credential-like text that must be redacted on the way out.
    let f5 = insert_fact(
        "user:local",
        "instruction",
        MEM_SECRET_TEXT,
        Some("manual"),
        "confirmed",
        1,
        None,
        1700,
        3000,
    );
    // F6: updated_at ties with F2 -> id desc breaks the tie.
    let f6 = insert_fact(
        "user:local",
        "instruction",
        "Sempre responder em português",
        Some("manual"),
        "confirmed",
        1,
        None,
        2500,
        6000,
    );

    // Pages: two, different updated_at and dirty flags; one carries a secret.
    conn.execute(
        "INSERT INTO memory_pages(scope, slug, title, source_query, content, updated_at, last_fact_id, dirty)
         VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, ?7)",
        params!["user:local", "perfil", "Perfil", "# Perfil\n\nO João usa **Zerith**.", 8000i64, f1, 0i64],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO memory_pages(scope, slug, title, source_query, content, updated_at, last_fact_id, dirty)
         VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, ?7)",
        params![
            "project:D:/projetos/alfa",
            "arquitetura",
            "Arquitetura",
            format!("# Arquitetura\n\nRoteador de borda.\n\n{MEM_PAGE_SECRET}"),
            9000i64,
            f4,
            1i64
        ],
    )
    .unwrap();
    // A soft-deleted fact must never be listed.
    let deleted = insert_fact(
        "user:local",
        "fact",
        "Fato apagado que não deve aparecer",
        Some("manual"),
        "confirmed",
        1,
        None,
        1800,
        8000,
    );
    conn.execute(
        "UPDATE memory_facts SET deleted = 1 WHERE id = ?1",
        params![deleted],
    )
    .unwrap();
    vec![f1, f2, f3, f4, f5, f6]
}

#[test]
fn memory_is_redacted_ordered_limited_and_read_only() {
    let env = noop_env();
    let db = env.root.join("zerith.db");

    // Without a database: readable 500 internal_error, no path, no file created.
    let (s, e) = env.get("/v1/memory");
    assert_error(s, &e, 500, "internal_error");
    let text = e.to_string();
    assert!(!text.contains("D:\\") && !text.contains("C:\\"), "{text}");
    assert!(
        !text.contains(env.root.to_string_lossy().as_ref()),
        "{text}"
    );
    assert!(!db.exists(), "GET /v1/memory não deve criar banco");

    let ids = seed_memory(&db);
    let (s, mem) = env.get("/v1/memory");
    assert_eq!(s, 200, "{mem}");

    // ---- Top-level shape.
    let mut top: Vec<&str> = mem
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    top.sort();
    assert_eq!(top, vec!["counts", "facts", "pages", "paused", "scope"]);
    assert_eq!(mem["scope"], "all");
    assert_eq!(mem["paused"], false);
    assert_eq!(mem["counts"], json!({"facts": 6, "pages": 2}));

    // ---- Facts: updatedAt desc, id desc; F3 superseded; deleted row absent.
    let facts = mem["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 6, "{facts:?}");
    let got_ids: Vec<i64> = facts.iter().map(|f| f["id"].as_i64().unwrap()).collect();
    assert_eq!(
        got_ids,
        vec![ids[3], ids[5], ids[1], ids[0], ids[2], ids[4]],
        "F4(7000), F6(6000,id maior), F2(6000), F1(5000), F3(4000), F5(3000)"
    );
    for f in facts {
        let mut keys: Vec<&str> = f.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "confidence",
                "createdAt",
                "id",
                "kind",
                "occurredAt",
                "proofCount",
                "source",
                "superseded",
                "text",
                "updatedAt"
            ],
            "campos do fato fora do contrato: {f}"
        );
        assert!(
            f.get("scope").is_none(),
            "fato não expõe scope interno: {f}"
        );
        assert!(f.get("deleted").is_none() && f.get("supersededBy").is_none());
    }
    let by_id = |id: i64| {
        facts
            .iter()
            .find(|f| f["id"] == id)
            .unwrap_or_else(|| panic!("fato {id} ausente"))
    };
    let f1 = by_id(ids[0]);
    assert_eq!(f1["kind"], "fact");
    assert_eq!(f1["text"], "O cliente Alfa usa MikroTik na borda");
    assert_eq!(f1["confidence"], "confirmed");
    assert_eq!(f1["proofCount"], 3);
    assert_eq!(f1["source"], "manual");
    assert!(f1["occurredAt"].is_null());
    assert_eq!(f1["createdAt"], 1000);
    assert_eq!(f1["updatedAt"], 5000);
    assert_eq!(f1["superseded"], false);
    let f2 = by_id(ids[1]);
    assert_eq!(f2["kind"], "preference");
    assert_eq!(f2["confidence"], "inferred");
    assert_eq!(f2["proofCount"], 1);
    assert!(f2["source"].is_null());
    assert_eq!(f2["occurredAt"], 1500);
    let f3 = by_id(ids[2]);
    assert_eq!(f3["superseded"], true, "fato substituído aparece marcado");
    assert_eq!(f3["text"], "Fato antigo que será substituído");
    let f4 = by_id(ids[3]);
    assert_eq!(f4["kind"], "decision");
    assert_eq!(f4["superseded"], false);
    assert_eq!(f4["proofCount"], 2);
    assert_eq!(f4["source"], "session-abc");
    let f6 = by_id(ids[5]);
    assert_eq!(f6["kind"], "instruction");
    // The soft-deleted fact is nowhere.
    assert!(!mem.to_string().contains("Fato apagado"));

    // ---- Redaction: credential-like fact text and page content never leave raw.
    let f5 = by_id(ids[4]);
    let f5_text = f5["text"].as_str().unwrap();
    assert!(!f5_text.contains("SuperSenhaMem123"), "{f5_text}");
    assert!(!f5_text.contains("MemTokenXYZ"), "{f5_text}");
    assert!(f5_text.contains("[redacted]"), "{f5_text}");
    let text = mem.to_string();
    for marker in ["SuperSenhaMem123", "MemTokenXYZ", "PageApiKeyXYZ"] {
        assert!(!text.contains(marker), "memória vazou {marker:?}: {text}");
    }

    // ---- Pages: updatedAt desc; fields per contract; content redacted.
    let pages = mem["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0]["slug"], "arquitetura");
    assert_eq!(pages[0]["title"], "Arquitetura");
    assert_eq!(pages[0]["updatedAt"], 9000);
    assert_eq!(pages[0]["dirty"], true);
    let arch = pages[0]["content"].as_str().unwrap();
    assert!(arch.contains("Roteador de borda."), "{arch}");
    assert!(arch.contains("[redacted]"), "{arch}");
    assert!(!arch.contains("PageApiKeyXYZ"));
    for p in pages {
        let mut keys: Vec<&str> = p.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec!["content", "dirty", "id", "slug", "title", "updatedAt"],
            "campos da página fora do contrato: {p}"
        );
    }
    assert_eq!(pages[1]["slug"], "perfil");
    assert_eq!(pages[1]["title"], "Perfil");
    assert_eq!(pages[1]["updatedAt"], 8000);
    assert_eq!(pages[1]["dirty"], false);
    assert!(pages[1]["content"]
        .as_str()
        .unwrap()
        .contains("O João usa **Zerith**."));

    // ---- limit: newest N facts, chronological contract ordering kept; pages untouched.
    let (s, two) = env.get("/v1/memory?limit=2");
    assert_eq!(s, 200, "{two}");
    let two_ids: Vec<i64> = two["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_i64().unwrap())
        .collect();
    assert_eq!(
        two_ids,
        vec![ids[3], ids[5]],
        "limit corta os fatos mais antigos"
    );
    assert_eq!(
        two["pages"].as_array().unwrap().len(),
        2,
        "páginas não são cortadas pelo limit"
    );
    assert_eq!(two["counts"], json!({"facts": 2, "pages": 2}));
    let (s, one) = env.get("/v1/memory?limit=1");
    assert_eq!(s, 200);
    assert_eq!(one["facts"].as_array().unwrap().len(), 1);
    assert_eq!(one["facts"][0]["id"], ids[3]);
    for (param, status, code) in [
        ("limit=0", 400, "bad_request"),
        ("limit=501", 400, "bad_request"),
        ("limit=-3", 400, "bad_request"),
        ("limit=abc", 400, "bad_request"),
        ("limit=", 400, "bad_request"),
    ] {
        let (s, e) = env.get(&format!("/v1/memory?{param}"));
        assert_error(s, &e, status, code);
    }
    let (s, max) = env.get("/v1/memory?limit=500");
    assert_eq!(s, 200);
    assert_eq!(max["facts"].as_array().unwrap().len(), 6);

    // ---- paused flag reflects the memory switch (and listing still works, read-only).
    let mem_handle = SqliteMemory::open(&db).unwrap();
    mem_handle.set_paused(true).unwrap();
    let (s, paused) = env.get("/v1/memory");
    assert_eq!(s, 200);
    assert_eq!(paused["paused"], true);
    assert_eq!(paused["facts"].as_array().unwrap().len(), 6);
    mem_handle.set_paused(false).unwrap();
    assert_eq!(env.get("/v1/memory").1["paused"], false);

    // ---- Read-only: nothing was created, edited or deleted by the GETs; the raw
    // secret text stored before is untouched.
    let conn = Connection::open(&db).unwrap();
    let live: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM memory_facts WHERE deleted = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM memory_facts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        (live, total),
        (6, 7),
        "6 fatos vivos listados + 1 apagado; nenhum criado/removido"
    );
    let raw_f5: String = conn
        .query_row(
            "SELECT text FROM memory_facts WHERE id = ?1",
            params![ids[4]],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        raw_f5.contains("SuperSenhaMem123"),
        "o GET não pode alterar o texto armazenado"
    );
    let pages_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM memory_pages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pages_count, 2);

    // OPTIONS/POST behave like the other routes.
    let (s, e) = env.post("/v1/memory", json!({}));
    assert_error(s, &e, 405, "method_not_allowed");
    let raw = env.raw("OPTIONS /v1/memory?limit=1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 204 No Content\r\n"), "{raw}");
    assert!(!raw.to_ascii_lowercase().contains("access-control-"));
}

// ---------------------------------------------------------------------------
// GET /v1/usage
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn rec(
    account: &str,
    provider: &str,
    model: &str,
    role: &str,
    prompt: u64,
    completion: u64,
    cache_read: u64,
    cache_write: u64,
    saved: u64,
    status: &str,
) -> NewUsageRecord {
    NewUsageRecord {
        session_id: None,
        account_id: account.into(),
        provider: provider.into(),
        model: model.into(),
        role_kind: role.into(),
        prompt_tokens: prompt,
        completion_tokens: completion,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        saved_rtk_tokens: 0,
        saved_ponytail_tokens: 0,
        saved_caveman_tokens: 0,
        saved_tokens: saved,
        status: status.into(),
        latency_ms: 500,
        ttft_ms: 100,
    }
}

#[test]
fn usage_aggregates_real_records_without_leaking_errors_or_creating_a_database() {
    let env = noop_env();
    let db = env.root.join("zerith.db");

    // No database yet: empty window, HTTP 200, no file created by the read.
    let (s, empty) = env.get("/v1/usage");
    assert_eq!(s, 200, "{empty}");
    assert!(!db.exists(), "GET /v1/usage não deve criar banco");
    assert_eq!(empty["hours"], 24);
    assert!(empty["generatedAt"].as_i64().unwrap() > 0);
    assert_eq!(
        empty["totals"],
        json!({"promptTokens": 0, "completionTokens": 0, "totalTokens": 0, "cacheReadTokens": 0, "cacheWriteTokens": 0, "savedTokens": 0, "requests": 0})
    );
    assert_eq!(empty["accounts"], json!([]));
    assert_eq!(empty["models"], json!([]));
    assert!(empty["activeAccount"].is_null());
    assert!(empty["activeModel"].is_null());

    // Real database with real usage records.
    let store = Store::open(&db).unwrap();
    let r1 = store
        .record_usage(&rec(
            "opencode-go",
            "opencode-go",
            "deepseek-v4.1-flash",
            "main",
            1000,
            200,
            300,
            50,
            40,
            "ok",
        ))
        .unwrap();
    let r2 = store
        .record_usage(&rec(
            "opencode-go",
            "opencode-go",
            "deepseek-v4.1-flash",
            "main",
            500,
            100,
            100,
            20,
            10,
            "ok",
        ))
        .unwrap();
    let r3 = store
        .record_usage(&rec(
            "claude",
            "anthropic",
            "claude-opus-5-5",
            "subagent",
            2000,
            800,
            0,
            0,
            0,
            "ok",
        ))
        .unwrap();
    let _r4 = store
        .record_usage(&rec(
            "claude",
            "anthropic",
            "claude-opus-5-5",
            "subagent",
            0,
            0,
            0,
            0,
            0,
            "rate_limited",
        ))
        .unwrap();
    // A 30-hour-old record: out of the 24 h window, inside 48 h / 720 h.
    let r5 = store
        .record_usage(&rec(
            "antiga",
            "provedor-antigo",
            "modelo-velho",
            "main",
            99_999,
            99_999,
            0,
            0,
            0,
            "ok",
        ))
        .unwrap();
    let old_ts = zerith_mobile::util::now_ms() - 30 * 3600 * 1000;
    store
        .conn()
        .execute(
            "UPDATE usage_records SET created_at = ?1 WHERE id = ?2",
            params![old_ts, r5],
        )
        .unwrap();
    let _ = (r1, r2, r3);
    // A cooldown with a sensitive reason: cooldownUntil/rateLimits are allowed,
    // `lastError`/the reason text never is.
    let cooldown_until = zerith_mobile::util::now_ms() + 600_000;
    store
        .set_account_cooldown(
            "claude",
            cooldown_until,
            Some("ERRO-COOLDOWN-SECRETO: prompt confidencial nunca deve sair"),
        )
        .unwrap();

    // ---- Default window (24 h).
    let (s, u) = env.get("/v1/usage");
    assert_eq!(s, 200, "{u}");
    let mut top: Vec<&str> = u.as_object().unwrap().keys().map(String::as_str).collect();
    top.sort();
    assert_eq!(
        top,
        vec![
            "accounts",
            "activeAccount",
            "activeModel",
            "generatedAt",
            "hours",
            "models",
            "totals"
        ]
    );
    assert_eq!(u["hours"], 24);
    assert!(u["generatedAt"].as_i64().unwrap() > 0);
    assert_eq!(
        u["totals"],
        json!({
            "promptTokens": 3500, "completionTokens": 1100, "totalTokens": 4600,
            "cacheReadTokens": 400, "cacheWriteTokens": 70, "savedTokens": 50, "requests": 4
        })
    );
    assert_eq!(
        u["totals"]["totalTokens"], 4600,
        "totalTokens = promptTokens + completionTokens"
    );
    // Latest successful record is claude/claude-opus-5-5.
    assert_eq!(u["activeAccount"], "claude");
    assert_eq!(u["activeModel"], "claude-opus-5-5");

    let accounts = u["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2, "{accounts:?}");
    assert_eq!(
        accounts[0]["accountId"], "claude",
        "ordenado por totalTokens desc"
    );
    assert_eq!(accounts[1]["accountId"], "opencode-go");
    let claude = &accounts[0];
    assert_eq!(claude["provider"], "anthropic");
    assert_eq!(claude["promptTokens"], 2000);
    assert_eq!(claude["completionTokens"], 800);
    assert_eq!(claude["totalTokens"], 2800);
    assert_eq!(claude["cacheReadTokens"], 0);
    assert_eq!(claude["cacheWriteTokens"], 0);
    assert_eq!(claude["savedTokens"], 0);
    assert_eq!(
        claude["requests"], 2,
        "o registro rate_limited conta como requisição"
    );
    assert_eq!(claude["rateLimits"], 1);
    assert_eq!(claude["cooldownUntil"], cooldown_until, "cooldown em ms");
    assert_eq!(claude["lastModel"], "claude-opus-5-5");
    assert!(claude["lastUsedAt"].as_i64().unwrap() > 0);
    let mut acc_keys: Vec<&str> = claude
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    acc_keys.sort();
    assert_eq!(
        acc_keys,
        vec![
            "accountId",
            "cacheReadTokens",
            "cacheWriteTokens",
            "completionTokens",
            "cooldownUntil",
            "lastModel",
            "lastUsedAt",
            "promptTokens",
            "provider",
            "rateLimits",
            "requests",
            "savedTokens",
            "totalTokens"
        ],
        "conta com campo fora do contrato: {claude}"
    );
    let og = &accounts[1];
    assert_eq!(og["provider"], "opencode-go");
    assert_eq!(og["promptTokens"], 1500);
    assert_eq!(og["completionTokens"], 300);
    assert_eq!(og["totalTokens"], 1800);
    assert_eq!(og["cacheReadTokens"], 400);
    assert_eq!(og["cacheWriteTokens"], 70);
    assert_eq!(og["savedTokens"], 50);
    assert_eq!(og["requests"], 2);
    assert_eq!(og["rateLimits"], 0);
    assert_eq!(og["cooldownUntil"], 0);
    assert_eq!(og["lastModel"], "deepseek-v4.1-flash");

    let models = u["models"].as_array().unwrap();
    assert_eq!(models.len(), 2, "{models:?}");
    assert_eq!(
        models[0]["model"], "claude-opus-5-5",
        "ordenado por totalTokens desc"
    );
    assert_eq!(models[0]["provider"], "anthropic");
    assert_eq!(models[0]["roleKind"], "subagent");
    assert_eq!(models[0]["promptTokens"], 2000);
    assert_eq!(models[0]["completionTokens"], 800);
    assert_eq!(models[0]["totalTokens"], 2800);
    assert_eq!(models[0]["cacheReadTokens"], 0);
    assert_eq!(models[0]["cacheWriteTokens"], 0);
    assert_eq!(models[0]["savedTokens"], 0);
    assert_eq!(models[0]["requests"], 2);
    let mut model_keys: Vec<&str> = models[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    model_keys.sort();
    assert_eq!(
        model_keys,
        vec![
            "cacheReadTokens",
            "cacheWriteTokens",
            "completionTokens",
            "model",
            "promptTokens",
            "provider",
            "requests",
            "roleKind",
            "savedTokens",
            "totalTokens"
        ]
    );
    assert_eq!(models[1]["model"], "deepseek-v4.1-flash");
    assert_eq!(models[1]["provider"], "opencode-go");
    assert_eq!(models[1]["roleKind"], "main");
    assert_eq!(models[1]["promptTokens"], 1500);
    assert_eq!(models[1]["completionTokens"], 300);
    assert_eq!(models[1]["totalTokens"], 1800);
    assert_eq!(models[1]["cacheReadTokens"], 400);
    assert_eq!(models[1]["cacheWriteTokens"], 70);
    assert_eq!(models[1]["savedTokens"], 50);
    assert_eq!(
        models[1]["requests"], 2,
        "os dois registros main do mesmo modelo são agregados"
    );

    // ---- Never prompts, responses, keys or lastError.
    let text = u.to_string();
    for marker in [
        "ERRO-COOLDOWN-SECRETO",
        "prompt confidencial",
        "lastError",
        "last_error",
        "error",
        "prompt\":",
        "response",
    ] {
        assert!(!text.contains(marker), "usage vazou {marker:?}: {text}");
    }

    // ---- Other windows: 1 h has the same recent records; 48 h and 720 h include
    // the 30-hour-old one; a window that excludes everything is zeroed.
    let (s, one_h) = env.get("/v1/usage?hours=1");
    assert_eq!(s, 200, "{one_h}");
    assert_eq!(one_h["hours"], 1);
    assert_eq!(one_h["totals"]["promptTokens"], 3500);
    assert_eq!(one_h["totals"]["requests"], 4);

    let (s, week) = env.get("/v1/usage?hours=168");
    assert_eq!(s, 200, "{week}");
    assert_eq!(week["hours"], 168);
    assert_eq!(
        week["totals"],
        json!({
            "promptTokens": 103_499, "completionTokens": 101_099, "totalTokens": 204_598,
            "cacheReadTokens": 400, "cacheWriteTokens": 70, "savedTokens": 50, "requests": 5
        })
    );
    let week_accounts: Vec<&str> = week["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["accountId"].as_str().unwrap())
        .collect();
    assert_eq!(week_accounts, vec!["antiga", "claude", "opencode-go"]);
    let week_models: Vec<&str> = week["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["model"].as_str().unwrap())
        .collect();
    assert_eq!(
        week_models,
        vec!["modelo-velho", "claude-opus-5-5", "deepseek-v4.1-flash"]
    );

    let (s, month) = env.get("/v1/usage?hours=720");
    assert_eq!(s, 200);
    assert_eq!(month["totals"]["requests"], 5);
    let (s, day) = env.get("/v1/usage?hours=24");
    assert_eq!(s, 200);
    assert_eq!(
        day["totals"]["requests"], 4,
        "o registro de 30 h atrás fica fora de 24 h"
    );

    // ---- Invalid hours -> 400 bad_request; empty -> default.
    for param in ["hours=0", "hours=721", "hours=-1", "hours=abc", "hours="] {
        let (s, e) = env.get(&format!("/v1/usage?{param}"));
        assert_error(s, &e, 400, "bad_request");
    }
    let (s, defaulted) = env.get("/v1/usage?hours=");
    assert_error(s, &defaulted, 400, "bad_request");
    // Trailing/extra unrelated query parameters are ignored.
    let (s, _) = env.get("/v1/usage?horas=24");
    assert_eq!(s, 200, "parâmetro desconhecido não quebra; usa o default");

    // ---- Read-only: GETs did not add usage records or touch the cooldown.
    let count: i64 = store
        .conn()
        .query_row("SELECT COUNT(*) FROM usage_records", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 5);
    let cd: i64 = store
        .conn()
        .query_row(
            "SELECT cooldown_until FROM account_cooldowns WHERE account_id = 'claude'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cd, cooldown_until);

    // ---- Method not allowed; OPTIONS without Origin is a plain 204, no CORS.
    let (s, e) = env.post("/v1/usage", json!({}));
    assert_error(s, &e, 405, "method_not_allowed");
    let raw = env.raw("OPTIONS /v1/usage HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 204 No Content\r\n"), "{raw}");
    assert!(!raw.to_ascii_lowercase().contains("access-control-"));
    // Give Windows a moment so the SQLite handles are released before TempDir cleanup.
    std::thread::sleep(Duration::from_millis(30));
}

#[test]
fn routines_skills_and_insights_reach_the_phone_without_secrets() {
    let env = noop_env();
    let routines = env.root.join("routines");
    std::fs::create_dir_all(&routines).unwrap();
    std::fs::write(
        routines.join("olt-sinal.py"),
        "# zerith-routine: Sinal da ONT; args: olt, serial?\nsenha = 'abc123'\n",
    )
    .unwrap();

    let (s, view) = env.get("/v1/routines");
    assert_eq!(s, 200, "{view}");
    let routine = &view["routines"][0];
    assert_eq!(routine["name"], "olt-sinal", "{view}");
    assert_eq!(routine["params"][1]["name"], "serial");
    assert_eq!(routine["params"][1]["optional"], true);
    assert!(!view.to_string().contains("abc123"), "{view}");

    let (s, skills) = env.get("/v1/skills");
    assert_eq!(s, 200, "{skills}");
    let (s, missing) = env.get("/v1/skills/nao-existe");
    assert_error(s, &missing, 404, "not_found");

    let store = Store::open(env.root.join("zerith.db")).unwrap();
    let id = store
        .create_session("oi", zerith_sessions::SessionSource::Native)
        .unwrap()
        .id;
    store
        .record_usage(&NewUsageRecord {
            session_id: Some(id.clone()),
            role_kind: "main".into(),
            prompt_tokens: 1234,
            completion_tokens: 10,
            status: "ok".into(),
            ..NewUsageRecord::default()
        })
        .unwrap();
    let (s, info) = env.get(&format!("/v1/sessions/{id}/insights"));
    assert_eq!(s, 200, "{info}");
    assert_eq!(info["context"]["used"], 1234, "{info}");
    assert_eq!(info["usage"]["completionTokens"], 10, "{info}");

    // The same conversation asked again answers that nothing changed.
    let (_, first) = env.get(&format!("/v1/sessions/{id}"));
    let rev = first["rev"].as_str().unwrap().to_string();
    let (_, again) = env.get(&format!("/v1/sessions/{id}?rev={rev}"));
    assert_eq!(again["unchanged"], true, "{again}");
    assert!(again.get("messages").is_none(), "{again}");
}
