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
}
