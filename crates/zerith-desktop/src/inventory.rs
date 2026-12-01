//! Ajustes > Inventário: the devices the agent can reach, grouped by client.
//!
//! Read-only and secret-free: a row says which vault entry holds a device's
//! password and whether that entry is filled, never its value.

use serde::Serialize;
use tauri::State;
use zerith_core::secrets::{Configured, SecretStore};

use crate::state::AppState;

#[derive(Serialize)]
pub struct DeviceRow {
    pub name: String,
    pub site: Option<String>,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub vendor: String,
    pub role: String,
    pub transport: String,
    /// The jump host the SSH goes through, if any.
    pub jump_host: Option<String>,
    pub legacy_ssh: bool,
    pub vpn: Option<String>,
    pub tags: Vec<String>,
    pub description: Option<String>,
    /// Vault entry name, and whether it holds a value (`None`: no entry named).
    pub secret_ref: Option<String>,
    pub secret_set: Option<bool>,
}

#[derive(Serialize)]
pub struct ClientGroup {
    /// `None`: devices with no client.
    pub client: Option<String>,
    pub devices: Vec<DeviceRow>,
}

/// Whether the vault entry `name` holds a value. The value is read only to
/// test that it exists and is dropped here; it never leaves this function.
fn vault_has(store: &dyn SecretStore, name: &str) -> bool {
    store.get(name).is_ok()
}

fn group(
    devices: Vec<zerith_tools::network::DeviceEntry>,
    store: &dyn SecretStore,
) -> Vec<ClientGroup> {
    let mut groups: Vec<ClientGroup> = Vec::new();
    for d in devices {
        let secret_set = d.secret_ref.as_deref().map(|n| vault_has(store, n));
        let row = DeviceRow {
            name: d.name,
            site: d.site,
            host: d.host,
            port: d.port,
            user: d.user,
            vendor: d.vendor.as_str().to_string(),
            role: d.role.as_str().to_string(),
            transport: d.transport.as_str().to_string(),
            jump_host: d.jump_host,
            legacy_ssh: d.legacy_ssh,
            vpn: d.vpn,
            tags: d.tags,
            description: d.description,
            secret_ref: d.secret_ref,
            secret_set,
        };
        // "Alphan" and "alphan" are one client: grouped case-insensitively,
        // shown with the first spelling met.
        let key = d.client.as_deref().map(str::to_lowercase);
        match groups
            .iter_mut()
            .find(|g| g.client.as_deref().map(str::to_lowercase) == key)
        {
            Some(g) => g.devices.push(row),
            None => groups.push(ClientGroup {
                client: d.client,
                devices: vec![row],
            }),
        }
    }
    // Named clients A-Z, the unassigned group last; devices A-Z inside.
    groups.sort_by(|a, b| match (&a.client, &b.client) {
        (Some(x), Some(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    for g in &mut groups {
        g.devices.sort_by_key(|d| d.name.to_lowercase());
    }
    groups
}

/// The global inventory (`<root>/inventory.toml`) plus the current folder's,
/// grouped by client.
#[tauri::command]
pub async fn inventory_list(state: State<'_, AppState>) -> Result<Vec<ClientGroup>, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        Ok(group(devices, &Configured))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A device as the Inventário form sends it. No password: that goes through
/// [`inventory_set_password`], to the vault.
#[derive(serde::Deserialize)]
pub struct DeviceForm {
    pub name: String,
    pub client: Option<String>,
    pub site: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub user: String,
    pub vendor: String,
    pub role: String,
    pub transport: String,
    pub jump_host: Option<String>,
    pub legacy_ssh: bool,
    pub tags: Vec<String>,
    pub description: Option<String>,
    /// The device's previous name and client, when the form renamed it.
    pub previous: Option<(Option<String>, String)>,
}

fn blank_none(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The form as an inventory row: vendor/role/transport parsed, the same
/// SSH token rules `net_connect` applies, and a vault entry of its own when
/// none is set (kept across edits).
fn form_to_entry(
    f: DeviceForm,
    existing: Option<&zerith_tools::network::DeviceEntry>,
) -> Result<zerith_tools::network::DeviceEntry, String> {
    use zerith_tools::network::{DeviceRole, DeviceTransport, Vendor};
    let name = f.name.trim().to_string();
    if name.is_empty() {
        return Err("o nome do equipamento não pode ficar vazio".into());
    }
    let client = blank_none(f.client);
    let vendor =
        Vendor::parse(&f.vendor).ok_or_else(|| format!("fabricante desconhecido: {}", f.vendor))?;
    let role =
        DeviceRole::parse(&f.role).ok_or_else(|| format!("papel desconhecido: {}", f.role))?;
    let transport = DeviceTransport::parse(&f.transport)
        .ok_or_else(|| format!("transporte desconhecido: {}", f.transport))?;
    let port = f.port.unwrap_or(match transport {
        DeviceTransport::Telnet => 23,
        _ => 22,
    });
    let entry = zerith_tools::network::DeviceEntry {
        secret_ref: existing.and_then(|e| e.secret_ref.clone()).or_else(|| {
            Some(zerith_tools::network::derive_secret_ref_name(
                client.as_deref(),
                &name,
            ))
        }),
        enable_secret_ref: existing.and_then(|e| e.enable_secret_ref.clone()),
        identity_file: existing.and_then(|e| e.identity_file.clone()),
        vpn: existing.and_then(|e| e.vpn.clone()),
        serial_port: existing.and_then(|e| e.serial_port.clone()),
        baud_rate: existing.map_or(9600, |e| e.baud_rate),
        name,
        client,
        site: blank_none(f.site),
        host: f.host.trim().to_string(),
        port,
        user: f.user.trim().to_string(),
        vendor,
        role,
        transport,
        jump_host: blank_none(f.jump_host),
        legacy_ssh: f.legacy_ssh,
        tags: f
            .tags
            .into_iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        description: blank_none(f.description),
    };
    // The command net_connect will build must be valid: host, user and jump
    // pass the same injection checks.
    if transport != DeviceTransport::Serial {
        zerith_tools::network::build_connect_command(&entry)?;
    }
    Ok(entry)
}

/// Adds or updates a device in the global inventory. A rename removes the
/// old row first; the vault entry stays the same.
#[tauri::command]
pub async fn inventory_save(state: State<'_, AppState>, device: DeviceForm) -> Result<(), String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let path = root.join("inventory.toml");
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let devices = zerith_tools::network::load_inventory(&here, Some(&root)).unwrap_or_default();
        let lower = |s: Option<&str>| s.map(str::to_lowercase);
        let (old_client, old_name) = device
            .previous
            .clone()
            .unwrap_or_else(|| (device.client.clone(), device.name.clone()));
        let existing = devices.iter().find(|d| {
            d.name == old_name && lower(d.client.as_deref()) == lower(old_client.as_deref())
        });
        let renamed = device.previous.is_some()
            && (old_name != device.name.trim()
                || lower(old_client.as_deref())
                    != lower(blank_none(device.client.clone()).as_deref()));
        let entry = form_to_entry(device, existing)?;
        if renamed {
            zerith_tools::network::remove_inventory_device(
                &path,
                old_client.as_deref(),
                &old_name,
            )?;
        }
        zerith_tools::network::upsert_inventory_device(&path, entry)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Removes a device from the global inventory. Its vault entry is left
/// alone (another device may share it; `zerith secret delete` clears it).
#[tauri::command]
pub async fn inventory_remove(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
) -> Result<bool, String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        zerith_tools::network::remove_inventory_device(
            &root.join("inventory.toml"),
            client.as_deref(),
            &name,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The vault entry a device's password goes to: its `secret_ref`, looked up
/// by client and name in the inventory. The window never names the entry, so
/// this screen cannot write over any other secret (an API key, an OAuth
/// token).
fn device_secret_ref(
    devices: &[zerith_tools::network::DeviceEntry],
    client: Option<&str>,
    name: &str,
) -> Result<String, String> {
    let lower = |s: Option<&str>| s.map(str::to_lowercase);
    devices
        .iter()
        .find(|d| d.name == name && lower(d.client.as_deref()) == lower(client))
        .ok_or_else(|| format!("equipamento {name} não está no inventário"))?
        .secret_ref
        .clone()
        .filter(|r| !r.trim().is_empty())
        .ok_or_else(|| {
            format!("{name} não tem secret_ref no inventário; peça ao agente para cadastrar um")
        })
}

/// Stores (or, with an empty `password`, removes) a device's password in the
/// OS vault, under the entry its inventory row names. Nothing is returned:
/// the window asks `inventory_list` again to see the new state.
#[tauri::command]
pub async fn inventory_set_password(
    state: State<'_, AppState>,
    client: Option<String>,
    name: String,
    password: String,
) -> Result<(), String> {
    let root = state.root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let here = std::env::current_dir().unwrap_or_else(|_| root.clone());
        let devices = zerith_tools::network::load_inventory(&here, Some(&root))?;
        let entry = device_secret_ref(&devices, client.as_deref(), &name)?;
        if password.is_empty() {
            return match Configured.delete(&entry) {
                Ok(()) | Err(zerith_core::secrets::SecretError::NotFound(_)) => Ok(()),
                Err(e) => Err(e.to_string()),
            };
        }
        Configured.set(&entry, &password).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use zerith_core::secrets::SecretError;
    use zerith_tools::network::DeviceEntry;

    struct Vault(Mutex<HashMap<String, String>>);
    impl SecretStore for Vault {
        fn get(&self, n: &str) -> Result<String, SecretError> {
            self.0
                .lock()
                .unwrap()
                .get(n)
                .cloned()
                .ok_or_else(|| SecretError::NotFound(n.into()))
        }
        fn set(&self, n: &str, v: &str) -> Result<(), SecretError> {
            self.0.lock().unwrap().insert(n.into(), v.into());
            Ok(())
        }
        fn delete(&self, n: &str) -> Result<(), SecretError> {
            self.0.lock().unwrap().remove(n);
            Ok(())
        }
    }

    #[test]
    fn devices_are_grouped_by_client_and_no_secret_value_leaves() {
        let vault = Vault(Mutex::new(HashMap::new()));
        vault.set("alphan_cisco", "s3cret-value").unwrap();
        let dev = |name: &str, client: Option<&str>, secret: Option<&str>| DeviceEntry {
            name: name.into(),
            client: client.map(Into::into),
            host: "10.0.0.1".into(),
            secret_ref: secret.map(Into::into),
            ..Default::default()
        };
        let groups = group(
            vec![
                dev("core-01", Some("Alphan"), Some("alphan_cisco")),
                dev("lab", None, None),
                dev("borda", Some("alphan"), Some("missing")),
                dev("olt", Some("Facilnet"), None),
            ],
            &vault,
        );
        let names: Vec<_> = groups.iter().map(|g| g.client.clone()).collect();
        assert_eq!(
            names,
            [Some("Alphan".into()), Some("Facilnet".into()), None]
        );
        // borda and core-01, A-Z, under one Alphan.
        let alphan = &groups[0].devices;
        let order: Vec<_> = alphan.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(order, ["borda", "core-01"]);
        assert_eq!(alphan[0].secret_set, Some(false));
        assert_eq!(alphan[1].secret_set, Some(true));
        assert_eq!(groups[1].devices[0].secret_set, None);
        let json = serde_json::to_string(&groups).unwrap();
        assert!(!json.contains("s3cret-value"), "{json}");
    }

    /// The password goes only to the entry the device's own row names.
    #[test]
    fn a_password_goes_to_the_devices_own_vault_entry() {
        let dev = |name: &str, client: Option<&str>, secret: Option<&str>| DeviceEntry {
            name: name.into(),
            client: client.map(Into::into),
            host: "10.0.0.1".into(),
            secret_ref: secret.map(Into::into),
            ..Default::default()
        };
        let inv = [
            dev("cisco-core", Some("AlphanNet"), Some("alphan-cisco-core")),
            dev("cisco-core", Some("Outro"), Some("outro-cisco")),
            dev("lab", None, None),
        ];
        assert_eq!(
            device_secret_ref(&inv, Some("alphannet"), "cisco-core").unwrap(),
            "alphan-cisco-core"
        );
        assert_eq!(
            device_secret_ref(&inv, Some("Outro"), "cisco-core").unwrap(),
            "outro-cisco"
        );
        assert!(device_secret_ref(&inv, None, "lab").is_err());
        assert!(device_secret_ref(&inv, Some("AlphanNet"), "anthropic").is_err());
    }

    fn form(name: &str, host: &str, user: &str) -> DeviceForm {
        DeviceForm {
            name: name.into(),
            client: Some("AlphanNet".into()),
            site: Some(" ".into()),
            host: host.into(),
            port: None,
            user: user.into(),
            vendor: "cisco_iosxe".into(),
            role: "core".into(),
            transport: "ssh".into(),
            jump_host: Some("198.18.251.1".into()),
            legacy_ssh: true,
            tags: vec!["bng".into(), " ".into()],
            description: None,
            previous: None,
        }
    }

    #[test]
    fn the_device_form_becomes_a_checked_inventory_row() {
        let e = form_to_entry(form("cisco-core", "172.25.254.1", "alex"), None).unwrap();
        assert_eq!(e.port, 22);
        assert_eq!(e.site, None);
        assert_eq!(e.tags, ["bng"]);
        assert_eq!(e.jump_host.as_deref(), Some("198.18.251.1"));
        // A vault entry of its own when none is set.
        assert!(
            e.secret_ref.as_deref().is_some_and(|r| r.contains("cisco")),
            "{:?}",
            e.secret_ref
        );
        // An edit keeps the entry the device already had.
        let kept = form_to_entry(
            form("cisco-core", "172.25.254.1", "alex"),
            Some(&DeviceEntry {
                secret_ref: Some("alphan-cisco-core".into()),
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(kept.secret_ref.as_deref(), Some("alphan-cisco-core"));
        // Flag/shell injection in host or user, an unknown vendor, no name.
        assert!(form_to_entry(form("x", "-oProxyCommand=calc", "a"), None).is_err());
        assert!(form_to_entry(form("x", "10.0.0.1", "a;rm -rf"), None).is_err());
        let mut bad = form("x", "10.0.0.1", "a");
        bad.vendor = "nokia_magic".into();
        assert!(form_to_entry(bad, None).is_err());
        assert!(form_to_entry(form(" ", "10.0.0.1", "a"), None).is_err());
    }
}
