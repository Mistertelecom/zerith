//! Network consulting tools: device inventory (`.zerith/inventory.toml`),
//! keyring-backed SSH connect (`net_connect`), multi-vendor command risk
//! classification (`classify_network_command`), and safe batch execution
//! (`terminal_batch`).

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zerith_security::Action;

use crate::fntool::{make_with, opt_str, str_arg};
use crate::terminal::{self, OpenSpec};
use crate::{CallCtx, Exec, Permission, Result, Tool, ToolError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vendor {
    CiscoIos,
    #[serde(rename = "cisco_iosxe")]
    CiscoIosXe,
    CiscoNxos,
    CiscoXr,
    HuaweiVrp,
    HuaweiOlt,
    ZteOlt,
    #[serde(rename = "fiberhome_olt")]
    FiberHomeOlt,
    ParksOlt,
    VsolOlt,
    Datacom,
    DatacomDmos,
    DatacomDmswitch,
    #[serde(rename = "vyos")]
    VyOS,
    AristaEos,
    Proxmox,
    JuniperJunos,
    MikrotikRouterOs,
    FortinetFortiOs,
    #[serde(rename = "ubiquiti_airos")]
    UbiquitiAirOs,
    UbiquitiUnifi,
    Linux,
    #[default]
    Generic,
}

/// Everything Zerith knows about a vendor's CLI session, in one place: the
/// inventory name, aliases [`Vendor::parse`] accepts, the exact prompt shape
/// (a whole line, after `clean`), the command that turns paging off for the
/// session, the end-marker command (`{mark}` is replaced by the marker) and
/// the read-only backup command. `None`: not confirmed in public docs, so
/// the generic behaviour applies (pager answered with a space, end of
/// output by quiet). Per-vendor risk classification and rollback stay in
/// `classify_single_segment` and `negate_cli_command`.
#[derive(Debug)]
pub struct VendorProfile {
    pub vendor: Vendor,
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub prompt: Option<&'static str>,
    pub disable_paging: Option<&'static str>,
    pub end_marker: Option<&'static str>,
    pub backup: &'static str,
    /// The command that leaves user mode (`R1>` to `R1#`): `enable`, or
    /// `super` on VRP. `None`: the login already lands where it configures.
    pub enable: Option<&'static str>,
}

const CISCO_PROMPT: &str = r"^[\w.\-/:]+(\([\w.\-]+\))?[#>]$";
const LINUX_PROMPT: &str = r"^[\w.\-]+@[\w.\-]+(:\S*)?\s?[$#]$";
const OLT_PROMPT: &str = r"^[\w.\-]+(\([\w.\-/]+\))?[#>]$";

/// The table. Sources (ideas only, nothing copied): netmiko 4.x (MIT)
/// platform drivers, Oxidized (Apache-2.0) `lib/oxidized/model/*.rb`,
/// scrapli_community (MIT) and the public manuals cited per row.
pub static VENDOR_PROFILES: &[VendorProfile] = &[
    VendorProfile {
        vendor: Vendor::CiscoIos,
        name: "cisco_ios",
        aliases: &["cisco", "ios"],
        prompt: Some(CISCO_PROMPT),
        disable_paging: Some("terminal length 0"),
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
    VendorProfile {
        vendor: Vendor::CiscoIosXe,
        name: "cisco_iosxe",
        aliases: &[
            "ios_xe",
            "iosxe",
            "asr1001",
            "asr1001x",
            "asr1001hx",
            "asr1002x",
            "asr1000",
        ],
        prompt: Some(CISCO_PROMPT),
        disable_paging: Some("terminal length 0"),
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
    VendorProfile {
        vendor: Vendor::CiscoNxos,
        name: "cisco_nxos",
        aliases: &["nxos"],
        prompt: Some(CISCO_PROMPT),
        disable_paging: Some("terminal length 0"),
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
    VendorProfile {
        vendor: Vendor::CiscoXr,
        name: "cisco_xr",
        aliases: &["iosxr", "xr", "cisco_iosxr"],
        prompt: Some(r"^(RP/\S+:)?[\w.\-/]+(\([\w.\-]+\))?[#>]$"),
        disable_paging: Some("terminal length 0"),
        end_marker: None,
        backup: "show running-config",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::HuaweiVrp,
        name: "huawei_vrp",
        aliases: &["huawei", "vrp"],
        prompt: Some(r"^(<[\w.\-~]+>|\[~?\*?[\w.\-/:~]+\])$"),
        // VRP5 and VRP8; `| no-more` only exists on VRP8/CE.
        disable_paging: Some("screen-length 0 temporary"),
        end_marker: None,
        backup: "display current-configuration",
        enable: Some("super"),
    },
    // Huawei SmartAX (MA5600T/MA5608T/MA5800): `MA5800-X7>`, `#`,
    // `(config)#`, `(diagnose)%%`. netmiko `huawei/huawei_smartax.py`,
    // Oxidized `smartax.rb`.
    VendorProfile {
        vendor: Vendor::HuaweiOlt,
        name: "huawei_olt",
        aliases: &[
            "smartax",
            "huawei_smartax",
            "ma5600",
            "ma5600t",
            "ma5608",
            "ma5608t",
            "ma5800",
            "olt_huawei",
        ],
        prompt: Some(r"^[\w.\-]+(\([\w.\-/: ]+\))?(>|#|%%)$"),
        disable_paging: Some("scroll"),
        end_marker: None,
        backup: "display current-configuration",
        enable: Some("enable"),
    },
    // ZTE ZXA10/ZXAN (C300/C320/C6xx): `ZXAN>`, `ZXAN#`, `ZXAN(config)#`.
    // netmiko `zte/zte_zxros.py`, Oxidized `zteolt.rb`.
    VendorProfile {
        vendor: Vendor::ZteOlt,
        name: "zte_olt",
        aliases: &[
            "zte",
            "zxa10",
            "zxan",
            "zxros",
            "zte_zxros",
            "zte_zxan",
            "c300",
            "c320",
            "c600",
            "c650",
        ],
        prompt: Some(r"^[\w.@\-]+(\([\w.\-/: ]+\))?[#>]$"),
        disable_paging: Some("terminal length 0"),
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
    // Fiberhome AN5516/AN6000: `User>`, `Admin#`, directories
    // `Admin\service#`. CLI manual AN5116-06B, 3.22.
    VendorProfile {
        vendor: Vendor::FiberHomeOlt,
        name: "fiberhome_olt",
        aliases: &[
            "fiberhome",
            "fiber_home_olt",
            "fiberhome_an5516",
            "an5516",
            "an6000",
            "fh_olt",
        ],
        prompt: Some(r"^[\w.\-]+(\\[\w\\]+)?[#>]$"),
        disable_paging: Some("terminal length 0"),
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
    // Parks (Fiberlink): `Parks>`, `Parks#`, `Parks(config)#`. Manual OLT
    // 300xx, 8.1.7 (`terminal length 0`), 8.3.3 (`show running-config`).
    VendorProfile {
        vendor: Vendor::ParksOlt,
        name: "parks_olt",
        aliases: &["parks", "fiberlink", "parks_fiberlink"],
        prompt: Some(OLT_PROMPT),
        disable_paging: Some("terminal length 0"),
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
    // VSOL V1600D/G: `V1600G>`, `V1600G#`, `V1600G(config-pon-0/1)#`; the
    // hostname may hold `|` (Oxidized `vsololt.rb`). `terminal length` is
    // only documented on the V1600D: `None`, the ` --More-- ` is answered
    // with a space as Oxidized does.
    VendorProfile {
        vendor: Vendor::VsolOlt,
        name: "vsol_olt",
        aliases: &["vsol", "v1600", "v1600d", "v1600g"],
        prompt: Some(r"^[\w.@|/\-]+(\([\w.\-/]+\))?[#>]$"),
        disable_paging: None,
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
    VendorProfile {
        vendor: Vendor::Datacom,
        name: "datacom",
        aliases: &["dmos", "dmswitch"],
        prompt: Some(OLT_PROMPT),
        disable_paging: Some("paginate false"),
        end_marker: None,
        backup: "show running-config",
        enable: None,
    },
    // Datacom DmOS (DM4610 OLT, DM4xxx): `DM4610#`,
    // `DM4610(config-gigabit-ethernet-1/1/1)#`, straight into `#`.
    // scrapli_community `datacom_dmos.py`.
    VendorProfile {
        vendor: Vendor::DatacomDmos,
        name: "datacom_dmos",
        aliases: &["dm4050", "dm4170", "dm4360", "dm4370", "dm4610"],
        prompt: Some(r"^[\w.\-]+(\([\w.\-/]+\))?#$"),
        disable_paging: Some("paginate false"),
        end_marker: None,
        backup: "show running-config",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::DatacomDmswitch,
        name: "datacom_dmswitch",
        aliases: &["dm2104", "dm2104g2", "dm3000", "dm4000", "dm4100"],
        prompt: Some(OLT_PROMPT),
        disable_paging: Some("paginate false"),
        end_marker: None,
        backup: "show running-config",
        enable: None,
    },
    // VyOS and Ubiquiti EdgeOS (Vyatta base): `user@host:~$` operational,
    // `user@host#` in `configure`. netmiko `ubiquiti/edgerouter_ssh.py`,
    // Oxidized `edgeos.rb`.
    VendorProfile {
        vendor: Vendor::VyOS,
        name: "vyos",
        aliases: &[
            "vy_os",
            "vyatta",
            "edgeos",
            "ubiquiti_edgeos",
            "edgerouter",
            "ubiquiti_edgerouter",
        ],
        prompt: Some(LINUX_PROMPT),
        disable_paging: Some("set terminal length 0"),
        end_marker: None,
        backup: "show configuration commands",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::AristaEos,
        name: "arista_eos",
        aliases: &["arista", "eos"],
        prompt: Some(CISCO_PROMPT),
        disable_paging: Some("terminal length 0"),
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
    VendorProfile {
        vendor: Vendor::Proxmox,
        name: "proxmox",
        aliases: &["pve", "proxmox_ve"],
        prompt: Some(LINUX_PROMPT),
        disable_paging: Some("export SYSTEMCTL_PAGER=cat"),
        end_marker: Some("echo {mark}"),
        backup: "pvesh get /nodes/$(hostname)/status",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::JuniperJunos,
        name: "juniper_junos",
        aliases: &["juniper", "junos"],
        prompt: Some(r"^(\{\w+(:\d+)?\}\s*)?[\w.\-]+@[\w.\-]+[>#%]$"),
        disable_paging: Some("set cli screen-length 0"),
        end_marker: None,
        backup: "show configuration",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::MikrotikRouterOs,
        name: "mikrotik_router_os",
        aliases: &["mikrotik", "routeros", "mikrotik_routeros"],
        // `<SAFE>` in safe mode.
        prompt: Some(r"^\[[^\[\]\s]+@[^\[\]]+\] ?(/\S*)?(>|<SAFE>)$"),
        // No session-wide paging off: `without-paging` on each `print`
        // (prepare_network_command).
        disable_paging: None,
        // `:put` writes to the console and changes no configuration.
        end_marker: Some(":put \"{mark}\""),
        backup: "/export",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::FortinetFortiOs,
        name: "fortinet_forti_os",
        aliases: &["fortinet", "fortios", "fortigate", "fortinet_fortios"],
        prompt: Some(r"^[\w.\-]+( \([\w.\-]+\))? [#$]$"),
        disable_paging: Some("config system console\nset output standard\nend"),
        end_marker: None,
        backup: "show full-configuration",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::UbiquitiAirOs,
        name: "ubiquiti_airos",
        aliases: &["airos", "airmax", "airmax_ac", "airfiber", "ltu", "ubnt"],
        prompt: None,
        disable_paging: None,
        end_marker: None,
        backup: "cat /tmp/system.cfg",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::UbiquitiUnifi,
        name: "ubiquiti_unifi",
        aliases: &["unifi", "uisp"],
        prompt: None,
        disable_paging: None,
        end_marker: None,
        backup: "mca-cli-op info && cat /tmp/system.cfg",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::Linux,
        name: "linux",
        aliases: &["frr"],
        prompt: Some(LINUX_PROMPT),
        disable_paging: None,
        end_marker: Some("echo {mark}"),
        backup: "uname -a && ip -br addr && ip route",
        enable: None,
    },
    VendorProfile {
        vendor: Vendor::Generic,
        name: "generic",
        aliases: &["other"],
        prompt: None,
        disable_paging: None,
        end_marker: None,
        backup: "show running-config",
        enable: Some("enable"),
    },
];

impl Vendor {
    /// This vendor's row of [`VENDOR_PROFILES`].
    pub fn profile(self) -> &'static VendorProfile {
        VENDOR_PROFILES
            .iter()
            .find(|p| p.vendor == self)
            .expect("every vendor has a profile")
    }

    pub fn as_str(self) -> &'static str {
        self.profile().name
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let key = raw.trim().to_ascii_lowercase().replace('-', "_");
        VENDOR_PROFILES
            .iter()
            .find(|p| p.name == key || p.aliases.contains(&key.as_str()))
            .map(|p| p.vendor)
    }

    pub fn disable_paging_cmd(self) -> Option<&'static str> {
        self.profile().disable_paging
    }

    /// The vendor's prompt as a compiled regex (see [`VendorProfile::prompt`]).
    pub fn prompt_regex(self) -> Option<&'static Regex> {
        static RES: std::sync::OnceLock<Vec<(Vendor, Regex)>> = std::sync::OnceLock::new();
        RES.get_or_init(|| {
            VENDOR_PROFILES
                .iter()
                .filter_map(|p| Some((p.vendor, Regex::new(p.prompt?).expect("static regex"))))
                .collect()
        })
        .iter()
        .find(|(v, _)| *v == self)
        .map(|(_, re)| re)
    }

    /// The end-marker command for marker `mark`, when the vendor has one.
    pub fn end_marker_cmd(self, mark: &str) -> Option<String> {
        self.profile().end_marker.map(|t| t.replace("{mark}", mark))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    Core,
    Border,
    Distribution,
    Access,
    Firewall,
    #[default]
    Lab,
    Server,
    Olt,
    Bng,
    Switch,
    Cpe,
}

impl DeviceRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Border => "border",
            Self::Distribution => "distribution",
            Self::Access => "access",
            Self::Firewall => "firewall",
            Self::Lab => "lab",
            Self::Server => "server",
            Self::Olt => "olt",
            Self::Bng => "bng",
            Self::Switch => "switch",
            Self::Cpe => "cpe",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "core" => Some(Self::Core),
            "border" | "edge" | "bgp" => Some(Self::Border),
            "distribution" | "dist" => Some(Self::Distribution),
            "access" => Some(Self::Access),
            "firewall" | "fw" => Some(Self::Firewall),
            "lab" | "staging" | "test" => Some(Self::Lab),
            "server" | "linux" | "host" => Some(Self::Server),
            "olt" => Some(Self::Olt),
            "bng" | "bras" | "concentrador" | "pppoe" => Some(Self::Bng),
            "switch" | "sw" => Some(Self::Switch),
            "cpe" | "onu" | "ont" | "radio" => Some(Self::Cpe),
            _ => None,
        }
    }

    /// An OLT takes down every customer on its PONs, a BNG every PPPoE
    /// session: as critical as the core.
    pub fn is_critical(self) -> bool {
        matches!(
            self,
            Self::Core | Self::Border | Self::Firewall | Self::Olt | Self::Bng
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeviceTransport {
    #[default]
    Ssh,
    Telnet,
    Serial,
}

impl DeviceTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Telnet => "telnet",
            Self::Serial => "serial",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ssh" => Some(Self::Ssh),
            "telnet" => Some(Self::Telnet),
            "serial" | "console" | "com" | "tty" => Some(Self::Serial),
            _ => None,
        }
    }
}

fn default_ssh_port() -> u16 {
    22
}

fn default_baud_rate() -> u32 {
    9600
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceEntry {
    pub name: String,
    pub client: Option<String>,
    pub site: Option<String>,
    pub vpn: Option<String>,
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub user: String,
    pub vendor: Vendor,
    pub role: DeviceRole,
    pub transport: DeviceTransport,
    pub serial_port: Option<String>,
    #[serde(default = "default_baud_rate")]
    pub baud_rate: u32,
    pub secret_ref: Option<String>,
    #[serde(default)]
    pub enable_secret_ref: Option<String>,
    #[serde(default)]
    pub identity_file: Option<String>,
    pub jump_host: Option<String>,
    pub legacy_ssh: bool,
    pub tags: Vec<String>,
    pub description: Option<String>,
}

impl Default for DeviceEntry {
    fn default() -> Self {
        Self {
            name: String::new(),
            client: None,
            site: None,
            vpn: None,
            host: String::new(),
            port: 22,
            user: String::new(),
            vendor: Vendor::Generic,
            role: DeviceRole::Lab,
            transport: DeviceTransport::Ssh,
            serial_port: None,
            baud_rate: 9600,
            secret_ref: None,
            enable_secret_ref: None,
            identity_file: None,
            jump_host: None,
            legacy_ssh: false,
            tags: Vec::new(),
            description: None,
        }
    }
}

impl DeviceEntry {
    pub fn composite_key(&self) -> String {
        let c = self
            .client
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let n = self.name.trim().to_ascii_lowercase();
        format!("{c}::{n}")
    }

    pub fn display_qualified_name(&self) -> String {
        match self
            .client
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(c) => format!("{c}/{}", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct InventoryFile {
    devices: Vec<DeviceEntry>,
}

pub fn parse_inventory(toml_str: &str) -> std::result::Result<Vec<DeviceEntry>, String> {
    let parsed: InventoryFile =
        toml::from_str(toml_str).map_err(|e| format!("inventory.toml inválido: {e}"))?;
    Ok(parsed
        .devices
        .into_iter()
        .filter(|d| {
            !d.name.trim().is_empty()
                && (!d.host.trim().is_empty()
                    || d.serial_port
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()))
        })
        .collect())
}

/// Loads devices from global `<root>/inventory.toml` and `<workspace>/.zerith/inventory.toml`.
/// Indexed by `(client, name)` so different clients can share device names (`core-01`, `pve-01`)
/// and overlapping private IPs (`10.0.0.1`) without collision.
pub fn load_inventory(
    workspace: &Path,
    global_root: Option<&Path>,
) -> std::result::Result<Vec<DeviceEntry>, String> {
    let mut by_key: HashMap<String, DeviceEntry> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut merge = |path: &Path| -> std::result::Result<(), String> {
        if !path.is_file() {
            return Ok(());
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("erro lendo {}: {e}", path.display()))?;
        for dev in parse_inventory(&raw)? {
            let key = dev.composite_key();
            if !by_key.contains_key(&key) {
                order.push(key.clone());
            }
            by_key.insert(key, dev);
        }
        Ok(())
    };
    if let Some(root) = global_root {
        merge(&root.join("inventory.toml"))?;
    }
    merge(&workspace.join(".zerith").join("inventory.toml"))?;
    Ok(order
        .into_iter()
        .filter_map(|k| by_key.remove(&k))
        .collect())
}

/// The `secret_ref` of the inventory device called `name` (global inventory
/// and the current folder's), for a login that must not show the password.
pub fn device_secret_ref(name: &str) -> Option<String> {
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let cwd = std::env::current_dir().ok()?;
    load_inventory(&cwd, Some(&root))
        .ok()?
        .into_iter()
        .find(|d| d.name.eq_ignore_ascii_case(name))
        .and_then(|d| d.secret_ref)
}

pub fn derive_secret_ref_name(client: Option<&str>, name: &str) -> String {
    let sanitize = |s: &str| -> String {
        s.trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
            .split('_')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("_")
    };
    let n = sanitize(name);
    match client.map(sanitize).filter(|c| !c.is_empty()) {
        Some(c) => format!("net_{c}_{n}"),
        None => format!("net_{n}"),
    }
}

/// Inserts or updates a [`DeviceEntry`] inside `inventory_path` (`inventory.toml`),
/// matching by `(client, name)`.
pub fn upsert_inventory_device(
    inventory_path: &Path,
    dev: DeviceEntry,
) -> std::result::Result<(), String> {
    static INVENTORY_LOCK: Mutex<()> = Mutex::new(());
    let _g = INVENTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if dev.name.trim().is_empty() {
        return Err("name do dispositivo não pode ficar vazio".into());
    }
    let mut list = if inventory_path.is_file() {
        let raw = std::fs::read_to_string(inventory_path)
            .map_err(|e| format!("erro lendo {}: {e}", inventory_path.display()))?;
        parse_inventory(&raw)?
    } else {
        Vec::new()
    };
    let target_key = dev.composite_key();
    if let Some(existing) = list.iter_mut().find(|d| d.composite_key() == target_key) {
        *existing = dev;
    } else {
        list.push(dev);
    }
    if let Some(parent) = inventory_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("erro criando pasta {}: {e}", parent.display()))?;
    }
    let serialized = toml::to_string_pretty(&InventoryFile { devices: list })
        .map_err(|e| format!("erro serializando inventory.toml: {e}"))?;
    std::fs::write(inventory_path, serialized)
        .map_err(|e| format!("erro gravando {}: {e}", inventory_path.display()))
}

/// Removes a device matching `(client, name)` from `inventory_path`.
pub fn remove_inventory_device(
    inventory_path: &Path,
    client: Option<&str>,
    name: &str,
) -> std::result::Result<bool, String> {
    if !inventory_path.is_file() {
        return Ok(false);
    }
    let raw = std::fs::read_to_string(inventory_path)
        .map_err(|e| format!("erro lendo {}: {e}", inventory_path.display()))?;
    let mut list = parse_inventory(&raw)?;
    let before = list.len();
    let c_norm = client.unwrap_or("").trim().to_ascii_lowercase();
    let n_norm = name.trim().to_ascii_lowercase();
    list.retain(|d| {
        let dc = d
            .client
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let dn = d.name.trim().to_ascii_lowercase();
        if client.is_some() {
            !(dc == c_norm && dn == n_norm)
        } else {
            dn != n_norm
        }
    });
    if list.len() == before {
        return Ok(false);
    }
    let serialized = toml::to_string_pretty(&InventoryFile { devices: list })
        .map_err(|e| format!("erro serializando inventory.toml: {e}"))?;
    std::fs::write(inventory_path, serialized)
        .map_err(|e| format!("erro gravando {}: {e}", inventory_path.display()))?;
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireGuardProfile {
    pub name: String,
    pub path: std::path::PathBuf,
    pub address: Option<String>,
    pub allowed_ips: Vec<String>,
    pub endpoint: Option<String>,
}

pub fn parse_wireguard_conf_summary(
    conf_text: &str,
) -> (Option<String>, Vec<String>, Option<String>) {
    let mut address = None;
    let mut allowed_ips = Vec::new();
    let mut endpoint = None;
    for line in conf_text.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "address" => address = Some(val.to_string()),
            "allowedips" => {
                for cidr in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if !allowed_ips.iter().any(|x| x == cidr) {
                        allowed_ips.push(cidr.to_string());
                    }
                }
            }
            "endpoint" => endpoint = Some(val.to_string()),
            _ => {}
        }
    }
    (address, allowed_ips, endpoint)
}

fn validate_vpn_name(raw: &str) -> std::result::Result<String, String> {
    let t = raw.trim().trim_end_matches(".conf");
    if t.is_empty() {
        return Err("nome do túnel VPN não pode ficar vazio".into());
    }
    if !t
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(format!(
            "nome de VPN inválido `{t}` (use apenas letras, números, `-` e `_`)"
        ));
    }
    Ok(t.to_string())
}

pub fn save_wireguard_profile(
    root: &Path,
    vpn_name: &str,
    conf_text_or_path: &str,
    workspace: &Path,
) -> std::result::Result<WireGuardProfile, String> {
    let clean_name = validate_vpn_name(vpn_name)?;
    let content = load_config_input(conf_text_or_path, workspace);
    if !content.to_ascii_lowercase().contains("[interface]") {
        return Err("configuração WireGuard inválida: precisa conter a seção `[Interface]`".into());
    }
    let dir = root.join("vpn");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("erro criando pasta de VPNs {}: {e}", dir.display()))?;
    let path = dir.join(format!("{clean_name}.conf"));
    std::fs::write(&path, &content)
        .map_err(|e| format!("erro salvando VPN {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    let (address, allowed_ips, endpoint) = parse_wireguard_conf_summary(&content);
    Ok(WireGuardProfile {
        name: clean_name,
        path,
        address,
        allowed_ips,
        endpoint,
    })
}

pub fn list_wireguard_profiles(
    workspace: &Path,
    global_root: Option<&Path>,
) -> Vec<WireGuardProfile> {
    let mut by_name: HashMap<String, WireGuardProfile> = HashMap::new();
    let mut order = Vec::new();
    let mut scan_dir = |dir: &Path| {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("conf") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&p) else {
                continue;
            };
            let (address, allowed_ips, endpoint) = parse_wireguard_conf_summary(&text);
            let key = stem.to_ascii_lowercase();
            if !by_name.contains_key(&key) {
                order.push(key.clone());
            }
            by_name.insert(
                key,
                WireGuardProfile {
                    name: stem.to_string(),
                    path: p,
                    address,
                    allowed_ips,
                    endpoint,
                },
            );
        }
    };
    if let Some(root) = global_root {
        scan_dir(&root.join("vpn"));
    }
    scan_dir(&workspace.join(".zerith").join("vpn"));
    order
        .into_iter()
        .filter_map(|k| by_name.remove(&k))
        .collect()
}

fn validate_ssh_token(field: &str, value: &str) -> std::result::Result<(), String> {
    let t = value.trim();
    if t.is_empty() {
        return Err(format!("{field} não pode ficar vazio"));
    }
    if t.starts_with('-') {
        return Err(format!("{field} inválido (não pode começar com `-`): {t}"));
    }
    // `+` only in the user: RouterOS console options (`admin+ct80w`).
    if !t.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '.' | '_' | '-' | ':' | '@' | '[' | ']' | '%' | ',')
            || (c == '+' && field == "user")
    }) {
        return Err(format!("{field} contém caractere inválido: {t}"));
    }
    Ok(())
}

/// RouterOS console login options, after `+` in the login name (manual,
/// "Command Line Interface" > "Console login options": `login_name ::=
/// user_name [ '+' parameters ]`, number before letter): c = no colors,
/// e = dumb terminal (no line redraw: the echo comes back clean instead of
/// the prompt drawn in the middle of it), t = no terminal auto-detection,
/// 511w = width (long commands neither wrap nor scroll), 4098h = height.
/// netmiko 4.8.0 (MIT), `netmiko/mikrotik/mikrotik_ssh.py`
/// `_modify_connection_params`, sends `+ct511w4098h`; the `e` is the one in
/// the community.routeros SSH guide (`+cet512w`).
const ROUTEROS_LOGIN_OPTS: &str = "+cet511w4098h";

/// The name typed at login: RouterOS over ssh/telnet gets
/// [`ROUTEROS_LOGIN_OPTS`] unless the user already carries `+` options.
/// Only on the wire: the inventory and the vault keep the plain user.
fn login_user(dev: &DeviceEntry, user: &str) -> String {
    if dev.vendor == Vendor::MikrotikRouterOs
        && dev.transport != DeviceTransport::Serial
        && !user.contains('+')
    {
        format!("{user}{ROUTEROS_LOGIN_OPTS}")
    } else {
        user.to_string()
    }
}

fn validate_identity_file(raw: &str) -> std::result::Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("identity_file não pode ficar vazio".into());
    }
    if t.starts_with('-') {
        return Err(format!(
            "identity_file inválido (não pode começar com `-`): {t}"
        ));
    }
    if t.chars().any(|c| {
        c.is_control() || matches!(c, '"' | '\'' | '`' | '$' | ';' | '&' | '|' | '>' | '<')
    }) {
        return Err(format!("identity_file contém caractere inválido: {t}"));
    }
    Ok(t.to_string())
}

fn legacy_ssh_options() -> Vec<String> {
    vec![
        "-o".to_string(),
        "KexAlgorithms=+diffie-hellman-group14-sha1,diffie-hellman-group1-sha1,diffie-hellman-group-exchange-sha1".to_string(),
        "-o".to_string(),
        "HostKeyAlgorithms=+ssh-rsa".to_string(),
        "-o".to_string(),
        "PubkeyAcceptedAlgorithms=+ssh-rsa".to_string(),
        "-o".to_string(),
        "Ciphers=+aes128-cbc,aes256-cbc,3des-cbc".to_string(),
        // RouterOS 6 and old IOS offer only these MACs ("no matching MAC
        // found. Their offer: hmac-sha1").
        "-o".to_string(),
        "MACs=+hmac-sha1,hmac-sha1-96".to_string(),
    ]
}

/// OpenSSH refused an old device's algorithms ("Unable to negotiate ...
/// no matching host key type found. Their offer: ssh-rsa"): the session
/// never opened, and the legacy options would let it.
fn ssh_needs_legacy(output: &str) -> bool {
    let low = output.to_ascii_lowercase();
    low.contains("unable to negotiate")
        || (low.contains("no matching") && low.contains("their offer"))
}

/// The vendor a login banner or prompt names, when it names one plainly.
/// Only unmistakable product names: a wrong guess would steer the skills.
fn vendor_in_banner(banner: &str) -> Option<Vendor> {
    let low = banner.to_ascii_lowercase();
    let has = |w: &str| low.contains(w);
    if has("nexus") || has("nx-os") || has("nxos") {
        Some(Vendor::CiscoNxos)
    } else if has("ios xr") || has("ios-xr") {
        Some(Vendor::CiscoXr)
    } else if has("routeros") || has("mikrotik") {
        Some(Vendor::MikrotikRouterOs)
    } else if has("huawei versatile routing platform") || has("huawei vrp") {
        Some(Vendor::HuaweiVrp)
    } else if has("junos") {
        Some(Vendor::JuniperJunos)
    } else if has("fortigate") || has("fortios") {
        Some(Vendor::FortinetFortiOs)
    } else if has("proxmox") {
        Some(Vendor::Proxmox)
    } else {
        None
    }
}

/// Vendors one banner cannot tell apart: an IOS name on an IOS-XE box, a
/// Datacom family member. A mismatch inside a group is not a swap.
fn same_family(a: Vendor, b: Vendor) -> bool {
    use Vendor::*;
    let group = |v| match v {
        CiscoIos | CiscoIosXe => 1,
        Datacom | DatacomDmos | DatacomDmswitch => 2,
        HuaweiVrp | HuaweiOlt => 3,
        _ => 0,
    };
    a == b || (group(a) != 0 && group(a) == group(b))
}

/// The device at this address is not the vendor the inventory says (a
/// switch replaced, the name and IP kept): the note the model reads, and
/// the vendor to save. `None` when the banner names nothing or agrees.
fn swapped_device(dev: &DeviceEntry, banner: &str) -> Option<(Vendor, String)> {
    let seen = vendor_in_banner(banner)?;
    if dev.vendor == Vendor::Generic || same_family(seen, dev.vendor) {
        return None;
    }
    Some((
        seen,
        format!(
            "[device changed: the inventory has `{}` as {}, but {} now answers as {}. The equipment was probably replaced keeping the name and IP: its old password and notes (credential files included) likely belong to the previous device. Use the {} skills; if the login fails, ask the user for this device's password instead of trying others.]",
            dev.display_qualified_name(),
            dev.vendor.as_str(),
            dev.host,
            seen.as_str(),
            seen.as_str()
        ),
    ))
}

/// Builds a strict, flag-injection-free `ssh` invocation for [`DeviceEntry`].
pub fn build_ssh_command(dev: &DeviceEntry) -> std::result::Result<String, String> {
    validate_ssh_token("host", &dev.host)?;
    let user = if dev.user.trim().is_empty() {
        std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "admin".into())
    } else {
        dev.user.trim().to_string()
    };
    validate_ssh_token("user", &user)?;
    let mut parts = vec![
        "ssh".to_string(),
        "-tt".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
        "-o".to_string(),
        "ConnectTimeout=15".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=30".to_string(),
    ];
    if dev.port != 22 && dev.port != 0 {
        parts.push("-p".to_string());
        parts.push(dev.port.to_string());
    }
    if let Some(id_file) = dev
        .identity_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let validated = validate_identity_file(id_file)?;
        parts.push("-i".to_string());
        if validated.contains(char::is_whitespace) {
            parts.push(format!("\"{validated}\""));
        } else {
            parts.push(validated);
        }
        // Only this key, not every key the agent holds: five offered keys
        // trip "Too many authentication failures" before the password.
        parts.push("-o".to_string());
        parts.push("IdentitiesOnly=yes".to_string());
    }
    if let Some(jump) = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_ssh_token("jump_host", jump)?;
        parts.push("-J".to_string());
        parts.push(jump.to_string());
    }
    if dev.legacy_ssh {
        parts.extend(legacy_ssh_options());
    }
    parts.push(format!("{}@{}", login_user(dev, &user), dev.host.trim()));
    Ok(parts.join(" "))
}

/// Prefix of a telnet session that goes through an SSH bastion: the rest is
/// an `ssh -W host:port jump` whose stdin/stdout carry the telnet bytes
/// (`terminal::spawn` runs it without a PTY and answers the IAC
/// negotiation, like the native `telnet://`). The jump host must accept a
/// key (`BatchMode=yes`): there is no terminal to type its password in.
pub const TELNET_VIA_SSH: &str = "telnet+ssh: ";

/// Builds a native in-process TCP Telnet URI (`telnet://host:port`) handled
/// directly by `terminal::spawn` with RFC 854 IAC negotiation and `TCP_NODELAY`.
/// With `jump_host`, [`TELNET_VIA_SSH`] + `ssh -W host:port <jump>`.
pub fn build_telnet_command(dev: &DeviceEntry) -> std::result::Result<String, String> {
    validate_ssh_token("host", &dev.host)?;
    let port = if dev.port == 0 { 23 } else { dev.port };
    let Some(jump) = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(format!("telnet://{}:{port}", dev.host.trim()));
    };
    validate_ssh_token("jump_host", jump)?;
    let key = match dev
        .identity_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(k) => {
            let k = validate_identity_file(k)?;
            if k.contains(char::is_whitespace) {
                format!(" -i \"{k}\"")
            } else {
                format!(" -i {k}")
            }
        }
        None => String::new(),
    };
    // `[v6]:23` for an IPv6 target.
    let host = dev.host.trim();
    let target = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    Ok(format!(
        "{TELNET_VIA_SSH}ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new \
         -o ConnectTimeout=15{key} -W {target} {jump}"
    ))
}

/// The note for an ssh refused because the device's host key changed: what
/// it means and the exact command that forgets the old key. Never run by
/// Zerith: a changed key can also be someone in the middle.
pub fn host_key_changed_note(output: &str, host: &str, port: u16) -> Option<String> {
    if !output
        .to_ascii_uppercase()
        .contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
    {
        return None;
    }
    let entry = if port == 22 || port == 0 {
        host.trim().to_string()
    } else {
        format!("\"[{}]:{port}\"", host.trim())
    };
    Some(format!(
        "[host key changed: {host} now presents a different SSH key than the one in known_hosts \
         (device replaced or reinstalled, or someone in the middle). Confirm with the user that \
         the change is expected, then they can run `ssh-keygen -R {entry}` and connect again. \
         Zerith did not run it.]"
    ))
}

fn validate_serial_port(raw: &str) -> std::result::Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("serial_port não pode ficar vazio (ex.: COM3 ou /dev/ttyUSB0)".into());
    }
    let upper = t.to_ascii_uppercase();
    if let Some(num) = upper.strip_prefix("COM") {
        if !num.is_empty() && num.len() <= 3 && num.chars().all(|c| c.is_ascii_digit()) {
            return Ok(upper);
        }
    }
    if (t.starts_with("/dev/tty") || t.starts_with("/dev/cu.") || t.starts_with("/dev/pts/"))
        && t[5..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        return Ok(t.to_string());
    }
    Err(format!(
        "serial_port inválido: `{t}` (use COM1..COM999 no Windows ou /dev/ttyUSB0, /dev/ttyS0, /dev/cu.* no Linux/macOS)"
    ))
}

/// Builds a zero-dependency Serial Console command (`COMx` on Windows via .NET
/// `System.IO.Ports.SerialPort`, or `stty` raw bridge on Linux/macOS).
pub fn build_serial_command(dev: &DeviceEntry) -> std::result::Result<String, String> {
    let port_raw = dev
        .serial_port
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| dev.host.trim());
    let port = validate_serial_port(port_raw)?;
    let baud = if dev.baud_rate == 0 {
        9600
    } else {
        dev.baud_rate.clamp(1200, 921_600)
    };
    if port.starts_with("COM") {
        Ok(format!(
            "powershell -NoLogo -NoProfile -NonInteractive -Command \"$p=New-Object System.IO.Ports.SerialPort('{port}',{baud},'None',8,'One');$p.DtrEnable=$true;$p.RtsEnable=$true;$p.ReadTimeout=50;$p.Open();try{{while($p.IsOpen){{try{{$s=$p.ReadExisting();if($s){{[Console]::Write($s)}}}}catch{{}};if([Console]::KeyAvailable){{$k=[Console]::ReadKey($true);$p.Write([string]$k.KeyChar)}};Start-Sleep -Milliseconds 10}}}}finally{{$p.Close()}}\""
        ))
    } else {
        let stty_flag = if cfg!(target_os = "macos") {
            "-f"
        } else {
            "-F"
        };
        Ok(format!(
            "sh -c 'stty {stty_flag} {port} {baud} cs8 -parenb -cstopb raw -echo && (cat {port} & cat > {port})'"
        ))
    }
}

/// Dispatches connection command creation across SSH, Telnet, and Serial Console.
pub fn build_connect_command(dev: &DeviceEntry) -> std::result::Result<String, String> {
    match dev.transport {
        DeviceTransport::Ssh => build_ssh_command(dev),
        DeviceTransport::Telnet => build_telnet_command(dev),
        DeviceTransport::Serial => build_serial_command(dev),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NetCmdRisk {
    ReadOnly,
    Mutation,
    Dangerous,
}

fn is_dangerous_segment(low: &str) -> bool {
    // The same command behind a wrapper or in another spelling: `do reload`
    // in config mode, `run request system reboot` on Junos, `sudo reboot`,
    // RouterOS v7 `/system/reboot` and `system reboot` without the slash.
    let mut low = low.trim();
    for wrap in ["do ", "run ", "sudo "] {
        if let Some(rest) = low.strip_prefix(wrap) {
            low = rest.trim_start();
        }
    }
    let spaced = low.replace('/', " ");
    let spaced = spaced.trim();
    if spaced != low && is_dangerous_core(spaced) {
        return true;
    }
    // IOS takes unique abbreviations: `rel`, `relo`, `wr er`.
    let words: Vec<&str> = low.split_whitespace().collect();
    // `iptables -t nat -F`: the flush flag after the table.
    if words.first() == Some(&"iptables") && words.iter().any(|w| *w == "-f" || *w == "--flush") {
        return true;
    }
    match words.as_slice() {
        [w] if w.len() >= 3 && "reload".starts_with(w) => return true,
        [a, b]
            if a.len() >= 2 && "write".starts_with(a) && b.len() >= 2 && "erase".starts_with(b) =>
        {
            return true
        }
        _ => {}
    }
    is_dangerous_core(low)
}

fn is_dangerous_core(low: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "reload",
        "reboot",
        "poweroff",
        "halt",
        "erase",
        "write erase",
        "wr erase",
        "delete ",
        "format ",
        "squeeze ",
        "reset saved-configuration",
        "reset saved",
        "reset-configuration",
        "reset configuration",
        "factory-reset",
        "request system reboot",
        "request system halt",
        "request system power-off",
        "request system zeroize",
        "execute factoryreset",
        "execute reboot",
        "execute shutdown",
        "/system reboot",
        "/system shutdown",
        "/system reset-configuration",
        "no router bgp",
        "no router ospf",
        "clear bgp",
        "clear ip bgp",
        "clear route",
        "reset bgp",
        "rm -rf",
        "mkfs",
        "dd if=",
        "iptables -f",
        "ifdown ",
        "board reset",
        "reset board",
        "reset system",
        "erase flash",
        "qm destroy",
        "pct destroy",
        "pvecm delnode",
        "zpool destroy",
        "zfs destroy",
        // Missed spellings and whole-config replacements.
        "system reboot",
        "system shutdown",
        "system reset-configuration",
        "shutdown -r",
        "shutdown -h",
        "shutdown now",
        "systemctl reboot",
        "systemctl poweroff",
        "configure replace",
        "commit replace",
        "load override",
        "undo bgp",
        "undo ospf",
        "ont delete ",
    ];
    if PREFIXES
        .iter()
        .any(|p| low == p.trim() || low.starts_with(p))
    {
        return true;
    }
    if low == "shutdown" || low == "shut" || low.ends_with(" shutdown") {
        // `no shutdown` and `show ...` are safe/mutation, never bare shutdown.
        if !low.starts_with("no ") && !low.starts_with("show ") && !low.starts_with("display ") {
            return true;
        }
    }
    false
}

fn is_safe_pipe_filter(rhs: &str) -> bool {
    let tok = rhs.split_whitespace().next().unwrap_or("");
    matches!(
        tok,
        "i" | "inc"
            | "include"
            | "e"
            | "exc"
            | "exclude"
            | "b"
            | "beg"
            | "begin"
            | "sec"
            | "section"
            | "count"
            | "match"
            | "grep"
            | "egrep"
            | "head"
            | "tail"
            | "no-more"
            | "nomore"
    )
}

fn classify_single_segment(vendor: Vendor, seg: &str) -> NetCmdRisk {
    let low = seg
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if low.is_empty() {
        return NetCmdRisk::ReadOnly;
    }
    if is_dangerous_segment(&low) {
        return NetCmdRisk::Dangerous;
    }
    // Changing privilege level reads nothing and changes nothing: `enable`
    // (`en`, `enable 15`), VRP `super`, and back with `disable`. The
    // configuration commands typed after it are judged on their own.
    if let Some(cmd) = vendor.profile().enable {
        let mut words = low.split_whitespace();
        let first = words.next().unwrap_or("");
        let level = words.next();
        if words.next().is_none() && level.is_none_or(|w| w.chars().all(|c| c.is_ascii_digit())) {
            let is_enable = first == cmd || (cmd == "enable" && first == "en");
            if is_enable || first == "disable" {
                return NetCmdRisk::ReadOnly;
            }
        }
    }
    // Check safe CLI pipe filter on a single `|` (`show ... | inc ...`)
    if let Some((lhs, rhs)) = low.split_once('|') {
        if !rhs.contains('|') && is_safe_pipe_filter(rhs) {
            return classify_single_segment(vendor, lhs);
        }
        return NetCmdRisk::Mutation;
    }

    // Mutating keywords anywhere invalidate read-only classification.
    if low.contains(" set ")
        || low.contains(" add ")
        || low.contains(" remove ")
        || low.contains(" delete ")
    {
        // Exception: `set cli screen-length` and VyOS `set terminal length` are read-only paging control.
        if !low.starts_with("set cli ") && !low.starts_with("set terminal ") {
            return NetCmdRisk::Mutation;
        }
    }

    match vendor {
        Vendor::MikrotikRouterOs => {
            if (low.starts_with('/') || low.starts_with("tool "))
                && (low.ends_with(" print")
                    || low.contains(" print ")
                    || low.ends_with(" export")
                    || low == "export")
                && !low.contains("file=")
                // `[ ... ]` runs a command inside the print (`/user print
                // where [/user/add ...]`), `{ }` a script block.
                && !low.contains(['[', '{'])
            {
                return NetCmdRisk::ReadOnly;
            }
            if low.starts_with("ping ")
                || low.starts_with("/ping ")
                || low.starts_with("/tool traceroute")
            {
                return NetCmdRisk::ReadOnly;
            }
            NetCmdRisk::Mutation
        }
        Vendor::FortinetFortiOs => {
            if low.starts_with("get ")
                || low.starts_with("show ")
                || low.starts_with("diagnose hardware ")
                || low.starts_with("diagnose netlink ")
                || low.starts_with("diagnose ip ")
                || low.starts_with("execute ping")
                || low.starts_with("execute traceroute")
            {
                return NetCmdRisk::ReadOnly;
            }
            NetCmdRisk::Mutation
        }
        Vendor::Linux | Vendor::Proxmox | Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi => {
            const LINUX_RO: &[&str] = &[
                "ip addr",
                "ip -br ",
                "ip route",
                "ip -s link",
                "ip link show",
                "ip neigh",
                "ss ",
                "netstat ",
                "ping ",
                "traceroute ",
                "mtr ",
                "dig ",
                "nslookup ",
                "bgpctl show",
                "uname",
                "uptime",
                "df ",
                "free",
                "ls ",
                "cat ",
                "systemctl status ",
            ];
            const PROXMOX_RO: &[&str] = &[
                "pvesh get ",
                "pveversion",
                "pvecm status",
                "pvecm nodes",
                "pvesm status",
                "pvesm list",
                "qm list",
                "qm status ",
                "qm config ",
                "qm listsnapshot ",
                "pct list",
                "pct status ",
                "pct config ",
                "pct listsnapshot ",
                "zfs list",
                "zpool status",
                "zpool list",
                "ceph status",
                "ceph -s",
                "ceph osd tree",
                "ceph df",
                "export systemctl_pager=cat",
            ];
            const UBIQUITI_RO: &[&str] = &[
                "mca-status",
                "wstalist",
                "iwconfig",
                "iwlist ",
                "athstats",
                "ubntbox ",
                "mca-cli-op info",
            ];
            // A read-only prefix is not enough: `ip route del default`,
            // `ip addr flush dev eth0` and `cat $(systemctl stop x)` start
            // like reads. The shell parser must agree (it knows `del`,
            // `flush`, `replace`, `$(...)`), except for `systemctl status`,
            // which it does not list. `ss -K` kills the sockets it matches.
            // The parser only knows generic tools; vendor programs (`qm`,
            // `mca-status`, `uptime`) it would reject, so they get the
            // substitution check alone.
            let generic = ["ip ", "cat ", "ls ", "ss ", "netstat "]
                .iter()
                .any(|p| low.starts_with(p));
            let parser_agrees = if generic {
                zerith_core::shellparse::all_read_only_in(
                    &low,
                    zerith_core::shellparse::Dialect::Sh,
                )
            } else {
                !low.contains("$(") && !low.contains('`')
            };
            let kills_sockets = low.starts_with("ss ")
                && low.split_whitespace().any(|w| w == "-k" || w == "--kill");
            if !low.contains('>')
                && parser_agrees
                && !kills_sockets
                && (LINUX_RO
                    .iter()
                    .any(|p| low == p.trim() || low.starts_with(p))
                    || (vendor == Vendor::Proxmox
                        && PROXMOX_RO
                            .iter()
                            .any(|p| low == p.trim() || low.starts_with(p)))
                    || (matches!(vendor, Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi)
                        && UBIQUITI_RO
                            .iter()
                            .any(|p| low == p.trim() || low.starts_with(p))))
            {
                return NetCmdRisk::ReadOnly;
            }
            if low.starts_with("vtysh -c ") && (low.contains("\"show ") || low.contains("'show ")) {
                return NetCmdRisk::ReadOnly;
            }
            NetCmdRisk::Mutation
        }
        _ => {
            const RO_PREFIXES: &[&str] = &[
                "show ",
                "show",
                "display ",
                "dis ",
                "ping ",
                "traceroute ",
                "tracert ",
                "mtr ",
                "dir",
                "pwd",
                "scroll",
                "paginate false",
                "terminal length ",
                "terminal width ",
                "screen-length ",
                "set cli screen-length",
                "set cli screen-width",
                "set terminal length",
                "set terminal width",
                "file list ",
                "request support information",
            ];
            // `show ... > bootflash:x` (NX-OS) or `| save` writes a file.
            let writes_file = low.contains('>') && !low.contains("->");
            if !writes_file
                && RO_PREFIXES
                    .iter()
                    .any(|p| low == p.trim() || low.starts_with(p))
            {
                return NetCmdRisk::ReadOnly;
            }
            // `sh` abbreviates `show` on IOS-like CLIs; on VyOS/EdgeOS it is
            // the POSIX shell (`sh -c 'sudo reboot'`).
            if !writes_file
                && (low == "sh" || low.starts_with("sh "))
                && !matches!(vendor, Vendor::Generic | Vendor::VyOS)
            {
                return NetCmdRisk::ReadOnly;
            }
            NetCmdRisk::Mutation
        }
    }
}

/// Classifies one or more CLI commands for a network device by worst-case risk.
pub fn classify_network_command(vendor: Vendor, cmd: &str) -> NetCmdRisk {
    let mut worst = NetCmdRisk::ReadOnly;
    for line in cmd.split(['\n', '\r', ';']) {
        for piece in line.split("&&").flat_map(|s| s.split("||")) {
            let risk = classify_single_segment(vendor, piece);
            if risk > worst {
                worst = risk;
            }
        }
    }
    worst
}

/// A command about to be typed on a device, made to end on its own.
/// `Ok((cmd, note))`: what to send and, when the Zerith changed or flagged
/// it, a line for the result (`[ajustado: count=4 acrescentado]`).
/// `Err(msg)`: never ends and has no stop parameter; not sent.
///
/// RouterOS (docs.mikrotik.com): `/ping` without `count=`, `/tool torch` and
/// `/tool sniffer quick` without `duration=`, `/tool traceroute` without
/// `count=`, `monitor`/`monitor-traffic` without `once` run until `q`;
/// `print follow`/`follow-only` and `print interval=` never stop.
/// Cisco/Huawei/Juniper pagers are handled by `Vendor::disable_paging_cmd`;
/// their `ping` stops by itself (5 packets).
/// Default deadline for a command known to be slow on a busy device, when
/// the call gave none. RouterOS `/ip firewall connection print` walks the
/// whole conntrack table: on a CCR1036 with ~69k connections a filtered
/// print took 47-54 s (measured), so the 20 s default always cut it short.
// ponytail: one known case; add others when measured.
fn slow_command_secs(vendor: Vendor, cmd: &str) -> Option<u64> {
    let low = cmd.to_ascii_lowercase();
    let words: Vec<&str> = low.split(['/', ' ']).filter(|w| !w.is_empty()).collect();
    let conntrack = words
        .windows(3)
        .any(|w| w == ["firewall", "connection", "print"]);
    if vendor == Vendor::MikrotikRouterOs && conntrack {
        return Some(120);
    }
    // A commit on a big Junos/XR/ConfD box takes well over the 20 s default;
    // cutting it off would count a running commit as failed (or, before,
    // as done).
    (words.first() == Some(&"commit")).then_some(180)
}

pub fn prepare_network_command(
    vendor: Vendor,
    cmd: &str,
) -> std::result::Result<(String, Option<String>), String> {
    let low = cmd.trim().to_ascii_lowercase();
    // `/ip/route/check` and `/ip route check` are the same path in v7.
    let words: Vec<&str> = low
        .split_whitespace()
        .flat_map(|w| {
            let parts: Vec<&str> = if w.contains('=') {
                vec![w]
            } else {
                w.split('/').filter(|p| !p.is_empty()).collect()
            };
            parts
        })
        .collect();
    let has = |w: &str| words.contains(&w);
    let param = |p: &str| words.iter().any(|w| w.starts_with(p));
    let first = words.first().copied().unwrap_or("");
    let tool = |name: &str| first == name || (first == "tool" && words.get(1) == Some(&name));
    let add = |extra: &str| {
        Ok((
            format!("{} {extra}", cmd.trim_end()),
            Some(format!("[ajustado: {extra} acrescentado]")),
        ))
    };
    match vendor {
        Vendor::MikrotikRouterOs => {
            if has("print") && (has("follow") || has("follow-only") || param("follow")) {
                return Err("`print follow` não termina; use `print` com `where` (ex.: \
                            /log print where topics~\"error\") ou `print count-only`"
                    .into());
            }
            if has("print") && param("interval=") {
                return Err(
                    "`print interval=` repete para sempre; tire o `interval=` para uma leitura"
                        .into(),
                );
            }
            if tool("ping") && !param("count=") {
                return add("count=4");
            }
            if (tool("torch") || (has("sniffer") && has("quick"))) && !param("duration=") {
                return add("duration=5");
            }
            if tool("traceroute") && !param("count=") {
                return add("count=1");
            }
            if (has("monitor") || has("monitor-traffic"))
                && !has("once")
                && !param("once=")
                && !param("duration=")
            {
                return add("once");
            }
            if has("route") && has("check") {
                return Ok((
                    cmd.to_string(),
                    Some(
                        "[contínuo no RouterOS 7: o Zerith interrompe após o primeiro resultado]"
                            .into(),
                    ),
                ));
            }
            // RouterOS has no "paging off" for the session: a long `print`
            // stops every screen on `-- [Q quit|D dump|down]`, one round
            // trip each (a 4k-line route table is ~70). `without-paging`
            // exists since v6. Plain CLI paths only: inside `[...]` or
            // with `as-value` the print is a script value, not a screen.
            // Right after `print`: everything after `where` is the filter.
            let print_at = cmd
                .to_ascii_lowercase()
                .find(" print")
                .map(|i| i + " print".len())
                .filter(|&i| cmd[i..].is_empty() || cmd[i..].starts_with(' '));
            if let Some(i) = print_at.filter(|_| {
                low.starts_with('/')
                    && !low.contains('[')
                    && !has("without-paging")
                    && !has("as-value")
                    && !has("count-only")
            }) {
                return Ok((
                    format!("{} without-paging{}", &cmd[..i], cmd[i..].trim_end()),
                    None,
                ));
            }
        }
        Vendor::Linux | Vendor::Proxmox | Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi => {
            if low.starts_with("ping ") && !words.iter().any(|w| w.starts_with("-c")) {
                return Ok((
                    format!("ping -c 4 {}", cmd.trim()[4..].trim_start()),
                    Some("[ajustado: -c 4 acrescentado]".into()),
                ));
            }
            if (first == "tail" || first == "journalctl")
                && words.iter().any(|w| *w == "-f" || *w == "--follow")
                || first == "watch"
            {
                return Err(format!(
                    "`{first}` contínuo não termina; leia uma vez (tail -n 200, journalctl -n 200)"
                ));
            }
        }
        Vendor::VyOS => {
            if low.starts_with("ping ")
                && !has("count")
                && !words.iter().any(|w| w.starts_with("-c"))
            {
                return add("count 4");
            }
        }
        // NX-OS reads `| include` as a regex word: `Rx Power` (a space) or
        // `A|B` (another pipe) is "% Invalid command". Quoted, both work.
        Vendor::CiscoNxos => {
            if let Some(fixed) = quote_nxos_filter(cmd) {
                return Ok((
                    fixed,
                    Some("[ajustado: filtro entre aspas para o NX-OS]".into()),
                ));
            }
        }
        // Gancho: VRP8/CE aceita `display ... | no-more`, mas o VRP5 não;
        // `screen-length 0 temporary` (disable_paging_cmd) cobre os dois.
        Vendor::HuaweiVrp | Vendor::HuaweiOlt => {}
        _ => {}
    }
    Ok((cmd.to_string(), None))
}

/// `show x | include Rx Power` -> `show x | include "Rx Power"`, and
/// `| include A|B` -> `| include "A|B"`: the first ` | include ` (or
/// `exclude`, `grep`) takes the whole rest of the line as one quoted
/// pattern. `None` when it is a single word or already quoted.
fn quote_nxos_filter(cmd: &str) -> Option<String> {
    let low = cmd.to_ascii_lowercase();
    let (at, kw) = ["| include ", "| exclude ", "| grep ", "| inc ", "| ex "]
        .iter()
        .filter_map(|k| low.find(k).map(|i| (i, k.len())))
        .min_by_key(|(i, _)| *i)?;
    let pattern = cmd[at + kw..].trim();
    let needs = pattern.contains(' ') || pattern.contains('|');
    if pattern.is_empty() || pattern.starts_with('"') || !needs || pattern.contains('"') {
        return None;
    }
    Some(format!("{}\"{pattern}\"", &cmd[..at + kw]))
}

pub(crate) fn has_cli_error(output: &str) -> Option<&'static str> {
    let low = output.to_ascii_lowercase();
    for (pat, label) in [
        ("% invalid input", "comando inválido"),
        ("% incomplete command", "comando incompleto"),
        ("% ambiguous command", "comando ambíguo"),
        ("% unknown command", "comando desconhecido"),
        ("% too many parameters", "parâmetros em excesso (OLT)"),
        ("% parameter error", "erro de parâmetro (OLT)"),
        ("% unrecognized command", "comando não reconhecido"),
        ("% unrecognised command", "comando não reconhecido"),
        (
            "error: unrecognized command",
            "comando não reconhecido (VRP)",
        ),
        ("error: incomplete command", "comando incompleto (VRP)"),
        ("error: wrong parameter", "parâmetro inválido (VRP)"),
        ("invalid command", "comando inválido"),
        ("syntax error", "erro de sintaxe"),
        ("bad command name", "comando inválido (RouterOS)"),
        ("command parse error", "erro de sintaxe (FortiOS)"),
        ("unknown command", "comando desconhecido"),
        ("command not found", "comando não encontrado (shell)"),
    ] {
        if low.contains(pat) {
            return Some(label);
        }
    }
    // Rejections that are not syntax: the device refused the change. Matched
    // at the start of a line, where the CLI prints them, so a config or log
    // that merely mentions "failure:" in a description is not an error.
    for (pat, label) in [
        ("failure: ", "falha (RouterOS/SmartAX)"),
        ("expected end of command", "erro de sintaxe (RouterOS)"),
        (
            "input does not match any value",
            "valor inválido (RouterOS)",
        ),
        ("no such item", "item inexistente (RouterOS)"),
        ("% failed to commit", "commit falhou (IOS-XR)"),
        ("error: commit failed", "commit falhou (Junos)"),
        (
            "error: configuration check-out failed",
            "commit falhou (Junos)",
        ),
        ("aborted: ", "abortado (DmOS/ConfD)"),
        (
            "command authorization failed",
            "autorização negada (TACACS)",
        ),
        ("error: too many parameters", "parâmetros em excesso (VRP)"),
        ("%error ", "erro (ZTE)"),
    ] {
        if low.lines().any(|l| l.trim_start().starts_with(pat)) {
            return Some(label);
        }
    }
    None
}

pub(crate) fn all() -> Vec<Box<dyn Tool>> {
    vec![
        make_with(
            "net_inventory",
            "Inventário de equipamentos, servidores e VMs por cliente (`.zerith/inventory.toml` e o global). \
             `action`: `list` (padrão; filtros `client`, `site`, `vpn`, `tag`, `vendor`, `role`, `query`), \
             `upsert` (cadastra ou atualiza; `password` vai para o cofre de segredos), `remove`, \
             `save_vpn` (grava o `.conf` WireGuard do cliente em `~/.zerith/vpn/<vpn>.conf`). \
             Use antes de conectar, para achar host, usuário e VPN.",
            json!({"type": "object", "properties": {
                "action": {"type": "string", "description": "list (padrão) | upsert | remove | save_vpn"},
                "name": {"type": "string", "description": "nome do equipamento/VM (ex.: core-01, pve-01, olt-centro)"},
                "client": {"type": "string", "description": "nome do cliente/empresa (ex.: TelecomSul, HospitalVida)"},
                "site": {"type": "string", "description": "POP / Datacenter / Filial (ex.: DC-Curitiba, POP-Norte)"},
                "vpn": {"type": "string", "description": "nome do túnel WireGuard associado ao cliente (ex.: wg-telecomsul)"},
                "vpn_config": {"type": "string", "description": "texto do .conf WireGuard ou caminho do arquivo"},
                "host": {"type": "string", "description": "IP/hostname ou porta serial"},
                "port": {"type": "integer", "description": "porta SSH/Telnet (padrão 22 ou 23)"},
                "user": {"type": "string"},
                "password": {"type": "string", "description": "upsert: vai para o cofre de segredos e vira secret_ref"},
                "secret_ref": {"type": "string"},
                "transport": {"type": "string", "description": "ssh | telnet | serial"},
                "serial_port": {"type": "string"},
                "baud_rate": {"type": "integer"},
                "vendor": {"type": "string", "description": "cisco_ios|cisco_iosxe|cisco_nxos|cisco_xr|huawei_vrp|huawei_olt|zte_olt|fiberhome_olt|parks_olt|vsol_olt|datacom|datacom_dmos|datacom_dmswitch|vyos|arista_eos|proxmox|juniper_junos|mikrotik_router_os|fortinet_forti_os|ubiquiti_airos|ubiquiti_unifi|linux|generic"},
                "role": {"type": "string"},
                "jump_host": {"type": "string"},
                "identity_file": {"type": "string", "description": "SSH private key passed as `ssh -i`"},
                "enable_secret_ref": {"type": "string"},
                "enable_password": {"type": "string", "description": "upsert: stored in the vault as enable_secret_ref"},
                "legacy_ssh": {"type": "boolean"},
                "tags": {"type": "array", "items": {"type": "string"}},
                "description": {"type": "string"},
                "scope": {"type": "string", "description": "global (padrão) | workspace"},
                "tag": {"type": "string", "description": "filtro por tag em action=list"},
                "query": {"type": "string", "description": "filtro livre em action=list"}
            }}),
            "list: equipamentos encontrados; demais ações: confirmação",
            Permission::Read,
            10,
            true,
            |args, ctx| {
                let act = opt_str(args, "action").unwrap_or("list");
                if matches!(act, "upsert" | "remove" | "save_vpn") {
                    // The file the write goes to (global unless scope says
                    // workspace), so the card names it and the policy checks it.
                    let root = zerith_core::Paths::resolve().root().to_path_buf();
                    Ok(Some(Action::Write(inventory_target_path(
                        args,
                        ctx.workspace,
                        &root,
                    ))))
                } else {
                    Ok(Some(Action::Read(ctx.workspace.join(".zerith"))))
                }
            },
            net_inventory,
        ),
        make_with(
            "net_vpn",
            "Túneis WireGuard por cliente: `status` (padrão), `list`, `switch`, `up`, `down`. \
             `switch`/`up` derruba o túnel do cliente anterior (faixas privadas podem colidir), fecha os terminais dele \
             e sobe o do cliente pedido. `status` lista também os túneis que o sistema tem no ar (o app do WireGuard \
             incluído) com as redes que cada um roteia; com `host`, diz por qual túnel aquele IP sai. Use antes de \
             concluir que um equipamento está fora de alcance.",
            json!({"type": "object", "properties": {
                "action": {"type": "string", "description": "status (padrão) | list | switch | up | down"},
                "vpn": {"type": "string", "description": "nome do perfil WireGuard (ex.: wg-telecomsul)"},
                "client": {"type": "string", "description": "cliente (o túnel vem do inventário)"},
                "vpn_config": {"type": "string", "description": "opcional: texto ou caminho do .conf para salvar antes de subir"},
                "host": {"type": "string", "description": "status: IPv4 to look up; says which active tunnel (WireGuard app included) routes it"}
            }}),
            "túneis ativos com AllowedIPs, ou confirmação da troca",
            Permission::Shell,
            45,
            false,
            |args, _| {
                let act = opt_str(args, "action").unwrap_or("status");
                let v = opt_str(args, "vpn").or_else(|| opt_str(args, "client")).unwrap_or("");
                Ok(Some(Action::Shell(format!("net_vpn {act} {v}").trim().to_string())))
            },
            net_vpn,
        ),
        make_with(
            "net_connect",
            "Abre uma sessão interativa por SSH, Telnet ou serial (COMx, /dev/ttyUSBx) com um equipamento, servidor ou VM: \
             pelo inventário (`device`, com `client` se o nome se repete) ou por `host`/`serial_port`, `transport`, `user`, `vendor`. \
             Sobe antes a VPN WireGuard do cliente, se houver. Com `remember` (padrão quando há `client`), grava o equipamento \
             no inventário e a senha no cofre. Depois use `terminal_batch` com o id devolvido.",
            json!({"type": "object", "properties": {
                "device": {"type": "string", "description": "nome no inventory.toml (ex.: core-01 ou TelecomSul/core-01)"},
                "client": {"type": "string", "description": "cliente/empresa dono do equipamento (ex.: TelecomSul)"},
                "site": {"type": "string", "description": "POP / Datacenter / Filial opcional"},
                "vpn": {"type": "string", "description": "túnel WireGuard do cliente (sobe antes de conectar)"},
                "auto_vpn": {"type": "boolean", "description": "sobe ou troca a VPN WireGuard do cliente se preciso, padrão true"},
                "remember": {"type": "boolean", "description": "grava o equipamento no inventário e a senha no cofre ao conectar (padrão true quando há client)"},
                "transport": {"type": "string", "description": "ssh (padrão) | telnet | serial"},
                "host": {"type": "string", "description": "IP/hostname (ou porta serial como COM3 / /dev/ttyUSB0)"},
                "serial_port": {"type": "string", "description": "porta serial explícita (ex.: COM3, /dev/ttyUSB0, /dev/ttyS0)"},
                "baud_rate": {"type": "integer", "description": "velocidade da serial (ex.: 9600, 115200), padrão 9600"},
                "user": {"type": "string"},
                "port": {"type": "integer", "description": "padrão 22 para SSH, 23 para Telnet"},
                "vendor": {"type": "string", "description": "cisco_ios|cisco_iosxe|cisco_nxos|cisco_xr|huawei_vrp|huawei_olt|zte_olt|fiberhome_olt|parks_olt|vsol_olt|datacom|datacom_dmos|datacom_dmswitch|vyos|arista_eos|proxmox|juniper_junos|mikrotik_router_os|fortinet_forti_os|ubiquiti_airos|ubiquiti_unifi|linux|generic"},
                "role": {"type": "string", "description": "core|border|distribution|access|firewall|olt|bng|switch|cpe|lab|server"},
                "secret_ref": {"type": "string", "description": "chave no cofre (zerith secret set <nome>)"},
                "password": {"type": "string", "description": "senha direta (vai para o cofre se remember=true)"},
                "jump_host": {"type": "string", "description": "SSH bastion (`user@host`); for telnet the connection goes through `ssh -W`"},
                "identity_file": {"type": "string", "description": "SSH private key passed as `ssh -i`"},
                "enable_secret_ref": {"type": "string", "description": "vault entry with the enable/super password, sent when the login lands in user mode"},
                "enable_password": {"type": "string", "description": "enable password typed once; goes to the vault when remember=true"},
                "legacy_ssh": {"type": "boolean"},
                "disable_paging": {"type": "boolean", "description": "padrão true"},
                "new_session": {"type": "boolean", "description": "log in again even when a live session to this device is open (default false: that session and its id are reused, in the CLI mode it was left in)"},
                "timeout_secs": {"type": "integer", "description": "padrão 25"}
            }}),
            "id do terminal (`term-N`), cliente, VPN, transporte, banner e se a paginação foi desligada",
            Permission::Shell,
            130,
            false,
            connect_action,
            net_connect,
        ),
        make_with(
            "terminal_batch",
            "Roda uma lista de comandos num terminal aberto (`terminal_open` ou `net_connect`) e devolve a saída \
             separada por comando, passando a paginação e marcando erros de CLI. Comando contínuo (monitor, \
             `print follow`, ping sem fim) ou que estoura o prazo é interrompido (q/Ctrl+C) e o lote segue.",
            json!({"type": "object", "properties": {
                "id": {"type": "string"},
                // Só texto no schema: `anyOf` é recusado por parte dos provedores
                // (Gemini, alguns compatíveis com OpenAI). `batch_items` ainda aceita
                // `{"cmd", "timeout_secs"}` para quem mandar.
                "commands": {"type": "array", "description": "um comando por item; para um prazo maior use timeout_secs", "items": {"type": "string"}},
                "stop_on_error": {"type": "boolean", "description": "padrão true"},
                "auto_page": {"type": "boolean", "description": "padrão true"},
                "parse": {"type": "boolean", "description": "return each show/display table as JSON rows (TextFSM, ntc-templates or the user's own) instead of the screen; raw output for a command with no template"},
                "timeout_secs": {"type": "integer", "description": "prazo por comando, padrão 20, máximo 300"}
            }, "required": ["id", "commands"]}),
            "saída estruturada de cada comando",
            Permission::Shell,
            610,
            false,
            batch_action,
            terminal_batch,
        ),
        make_with(
            "net_diff",
            "Compara duas configurações de equipamento (`before` e `after`: caminho ou texto) por bloco \
             (`interface`, `router bgp`, `route-policy`...), ignora ruído (timestamps, `ntp clock-period`) \
             e monta o rollback (`no ...` Cisco, `undo ...` Huawei). Segredos aparecem como estão; \
             `sanitize_secrets: true` os mascara para relatório externo.",
            json!({"type": "object", "properties": {
                "before": {"type": "string", "description": "caminho do arquivo ou texto da configuração anterior"},
                "after": {"type": "string", "description": "caminho do arquivo ou texto da configuração nova"},
                "vendor": {"type": "string", "description": "cisco_ios|cisco_nxos|cisco_xr|huawei_vrp|huawei_olt|zte_olt|fiberhome_olt|datacom|vyos|arista_eos|proxmox|juniper_junos|mikrotik_router_os|fortinet_forti_os|generic (auto-detectado se omitido)"},
                "sanitize_secrets": {"type": "boolean", "description": "padrão false; true mascara senhas e chaves"}
            }, "required": ["before", "after"]}),
            "diff hierárquico por bloco e script de rollback pronto para colar",
            Permission::Read,
            15,
            true,
            |_, ctx| Ok(Some(Action::Read(ctx.workspace.to_path_buf()))),
            net_diff,
        ),
        make_with(
            "net_probe",
            "Testa portas TCP de gerência em paralelo (SSH 22, Telnet 23, BGP 179, NETCONF 830, Proxmox 8006, \
             Winbox 8291, API MikroTik 8728/8729, HTTP/HTTPS 80/443/8443) em `host`, `hosts` ou `subnet` \
             (`10.0.0.1-20`, `10.0.0.0/28`), com DNS, RTT e banner. Use para descobrir o que responde numa rede. \
             Com `auto_register_client`, deduz o tipo pelo banner/porta e cadastra os hosts no inventário do cliente.",
            json!({"type": "object", "properties": {
                "host": {"type": "string", "description": "hostname ou IP único"},
                "hosts": {"type": "array", "items": {"type": "string"}, "description": "lista de hostnames ou IPs"},
                "subnet": {"type": "string", "description": "sub-rede CIDR (ex.: 10.0.0.0/28) ou faixa de IPs (ex.: 10.0.0.1-30), até 64 IPs"},
                "ports": {"type": "array", "items": {"type": "integer"}, "description": "padrão [22, 23, 80, 179, 443, 830, 8006, 8291, 8443, 8728, 8729]"},
                "timeout_ms": {"type": "integer", "description": "timeout TCP por porta em ms, padrão 1200"},
                "grab_banner": {"type": "boolean", "description": "lê banner inicial (SSH, HTTP Server, TLS CN), padrão true"},
                "snmp": {"type": "boolean", "description": "testa também UDP/161 SNMPv2c (sysDescr), padrão false"},
                "auto_register_client": {"type": "string", "description": "cadastra os hosts que responderem neste cliente do inventário"},
                "site": {"type": "string", "description": "site para o cadastro"},
                "vpn": {"type": "string", "description": "túnel WireGuard opcional para vincular aos hosts descobertos"},
                "user": {"type": "string", "description": "usuário padrão opcional para os hosts descobertos (ex.: admin ou root)"}
            }}),
            "tabela com DNS, estado de cada porta, RTT em ms, banner e o que foi cadastrado",
            Permission::Network,
            60,
            true,
            |args, _| {
                let h = opt_str(args, "host")
                    .or_else(|| opt_str(args, "subnet"))
                    .unwrap_or("net_probe");
                Ok(Some(Action::Network(h.to_string())))
            },
            net_probe,
        ),
        make_with(
            "net_broadcast",
            "Roda um comando em paralelo em vários terminais abertos (`ids`; ou os de um `client` ou `vendor`; \
             sem filtro, todos) e devolve a saída de cada um lado a lado, com o tempo de resposta.",
            json!({"type": "object", "properties": {
                "command": {"type": "string", "description": "comando a executar em paralelo em todos os terminais selecionados"},
                "ids": {"type": "array", "items": {"type": "string"}, "description": "lista opcional de IDs (ex.: [\"term-1\", \"term-2\"]); se omitido, usa todos os terminais ativos ou filtrados por client/vendor"},
                "client": {"type": "string", "description": "filtra apenas terminais abertos deste cliente"},
                "vendor": {"type": "string", "description": "filtra apenas terminais abertos deste vendor"},
                "auto_page": {"type": "boolean", "description": "padrão true"},
                "timeout_secs": {"type": "integer", "description": "timeout por host em segundos, padrão 20"}
            }, "required": ["command"]}),
            "saída de cada terminal com o tempo em ms",
            Permission::Shell,
            300,
            false,
            |args, _| {
                let cmd = opt_str(args, "command").unwrap_or("");
                Ok(Some(Action::Shell(format!("[broadcast] {cmd}"))))
            },
            net_broadcast,
        ),
        make_with(
            "net_backup",
            "Baixa a configuração (`running-config`, `current-configuration`, `/export`...) de terminais abertos \
             ou do inventário (`id`, `ids`, `device` ou `client`), grava em `backups/<cliente>/<equipamento>/latest.cfg` \
             com histórico timestamped (`YYYYMMDD-HHMMSS.cfg`) e compara com o backup anterior (como `net_diff`).",
            json!({"type": "object", "properties": {
                "id": {"type": "string", "description": "ID de um terminal aberto (ex.: term-1)"},
                "ids": {"type": "array", "items": {"type": "string"}, "description": "lista de terminais abertos para fazer backup em lote"},
                "device": {"type": "string", "description": "nome do dispositivo no inventory.toml (conecta se necessário)"},
                "client": {"type": "string", "description": "faz backup dos terminais/inventário deste cliente"},
                "command": {"type": "string", "description": "comando customizado opcional (auto-detectado pelo vendor se omitido)"},
                "timeout_secs": {"type": "integer", "description": "padrão 45"}
            }}),
            "caminhos dos backups gravados e o diff contra o anterior",
            Permission::Shell,
            300,
            false,
            |args, _| {
                let target = opt_str(args, "id")
                    .or_else(|| opt_str(args, "device"))
                    .or_else(|| opt_str(args, "client"))
                    .unwrap_or("all");
                Ok(Some(Action::Shell(format!("net_backup {target}"))))
            },
            net_backup,
        ),
        make_with(
            "serial_ports",
            "Lista as portas seriais e cabos console USB-serial do computador (`COMn` no Windows com o adaptador \
             FTDI/CH340/PL2303; `/dev/ttyUSB*`, `/dev/ttyACM*`, `/dev/ttyS*`, `/dev/cu.*` no Linux/macOS). \
             Use antes de `net_connect` com `transport: serial`.",
            json!({"type": "object", "properties": {}}),
            "uma porta serial por linha",
            Permission::Read,
            10,
            true,
            |_, _| Ok(None),
            serial_ports,
        ),
        make_with(
            "net_transfer",
            "Copia arquivos por SCP/SFTP entre o computador (`local_path`) e um equipamento, servidor ou VM \
             (`remote_path`), em `direction` `upload` ou `download`: backups, `.pcap`, logs, firmware. \
             Acha o destino pelo inventário (`device`, `client`) ou por `host`/`user`/`port` e sobe a VPN do cliente antes.",
            json!({"type": "object", "properties": {
                "direction": {"type": "string", "description": "upload | download"},
                "device": {"type": "string", "description": "nome no inventory.toml (ex.: pve-01 ou TelecomSul/pve-01)"},
                "client": {"type": "string", "description": "nome do cliente"},
                "host": {"type": "string"},
                "port": {"type": "integer", "description": "padrão 22"},
                "user": {"type": "string"},
                "local_path": {"type": "string", "description": "caminho do arquivo/pasta no computador local"},
                "remote_path": {"type": "string", "description": "caminho do arquivo/pasta no servidor/roteador remoto"},
                "auto_vpn": {"type": "boolean", "description": "padrão true"}
            }, "required": ["direction", "local_path", "remote_path"]}),
            "tamanho em bytes e tempo da cópia",
            Permission::Shell,
            300,
            false,
            |args, _| {
                let dir = opt_str(args, "direction").unwrap_or("transfer");
                let loc = opt_str(args, "local_path").unwrap_or("");
                let rem = opt_str(args, "remote_path").unwrap_or("");
                Ok(Some(Action::Shell(format!("net_transfer {dir} {loc} <-> {rem}"))))
            },
            net_transfer,
        ),
        make_with(
            "net_path",
            "Mede o caminho até `host` (ou `device` + `client`): perda, latência e jitter (min/avg/max ms), \
             maior MTU sem fragmentar (referências: 1500 Ethernet, 1492 PPPoE, 1420 WireGuard, 1400 IPsec) \
             e, com `traceroute`, os saltos. Use para enlace lento, perda ou suspeita de MTU.",
            json!({"type": "object", "properties": {
                "host": {"type": "string", "description": "IP ou hostname de destino"},
                "device": {"type": "string", "description": "opcional: nome do dispositivo no inventory.toml"},
                "client": {"type": "string", "description": "opcional: cliente para resolver o dispositivo e chavear a VPN WireGuard"},
                "count": {"type": "integer", "description": "quantidade de sondas de latência/jitter, padrão 4 (máx 10)"},
                "discover_mtu": {"type": "boolean", "description": "testa Path MTU com bit Don't-Fragment, padrão true"},
                "traceroute": {"type": "boolean", "description": "executa traceroute/tracert, padrão false"},
                "port": {"type": "integer", "description": "porta TCP fallback para medir RTT/jitter se ICMP for bloqueado, padrão 22"}
            }}),
            "perda, latência, jitter, MTU máximo e saltos",
            Permission::Network,
            60,
            true,
            |args, _| {
                let h = opt_str(args, "host")
                    .or_else(|| opt_str(args, "device"))
                    .unwrap_or("net_path");
                Ok(Some(Action::Network(h.to_string())))
            },
            net_path,
        ),
        make_with(
            "net_change",
            "Executor transacional de mudanças em rede (Pre-Check → Apply com rollback nativo → Post-Check → Confirm ou Rollback automático). \
             Suporta Cisco IOS-XE (`configure terminal revert timer` / `configure confirm`), IOS-XR (`commit confirmed` / `commit`), \
             Datacom DmOS e Juniper (`commit confirmed` / `rollback`), além de `rollback_commands` explícitos para DmSwitch/MikroTik/Linux. \
             Com `dry_run: true`, devolve o plano exato antes de aplicar.",
            json!({"type": "object", "properties": {
                "id": {"type": "string", "description": "ID do terminal aberto via net_connect (ex.: term-1); opcional em dry_run"},
                "vendor": {"type": "string", "description": "vendor explícito opcional (senão usa o do terminal)"},
                "pre_checks": {"type": "array", "items": {"type": "string"}, "description": "comandos read-only de referência antes da mudança"},
                "config_commands": {"type": "array", "items": {"type": "string"}, "description": "comandos de configuração a aplicar na transação"},
                "post_checks": {"type": "array", "items": {"type": "string"}, "description": "comandos de verificação pós-mudança"},
                "expect_patterns": {"type": "array", "items": {"type": "string"}, "description": "trechos obrigatórios nas saídas de post_checks (senão faz rollback)"},
                "forbid_patterns": {"type": "array", "items": {"type": "string"}, "description": "trechos proibidos nas saídas de post_checks (ex.: Idle, Active, DOWN; disparam rollback)"},
                "rollback_commands": {"type": "array", "items": {"type": "string"}, "description": "comandos explícitos de rollback (obrigatório quando vendor não possui commit-confirmed nativo ou use_vendor_rollback=false)"},
                "revert_timer_secs": {"type": "integer", "description": "prazo do rollback automático do vendor em segundos (60..=600, padrão 180)"},
                "use_vendor_rollback": {"type": "boolean", "description": "usa mecanismo nativo do vendor (revert timer / commit confirmed), padrão true"},
                "dry_run": {"type": "boolean", "description": "true apenas monta e valida o plano transacional sem enviar comandos"},
                "timeout_secs": {"type": "integer", "description": "prazo por comando em segundos, padrão 20 (2..=300)"},
                "snapshot": {"type": "boolean", "description": "read the device state (neighbors, interfaces, ONTs) before the apply and after the post-checks, parse it with TextFSM and return what changed (peer Established -> Idle, interface up -> down, ONT online -> offline); counters and uptimes are ignored"},
                "snapshot_commands": {"type": "array", "items": {"type": "string"}, "description": "read-only shows for the snapshot instead of the vendor's defaults"},
                "snapshot_guard": {"type": "boolean", "description": "implies snapshot; roll back when a row is gone or a field changed (a new row alone does not count)"}
            }, "required": ["config_commands"]}),
            "JSON com status (`dry_run`, `committed` ou `rolled_back`), plano, pré/pós-checks e motivos",
            Permission::Shell,
            600,
            false,
            net_change_action,
            net_change,
        ),
    ]
}

fn active_vpn_slot() -> &'static std::sync::Mutex<Option<String>> {
    static V: std::sync::OnceLock<std::sync::Mutex<Option<String>>> = std::sync::OnceLock::new();
    V.get_or_init(Default::default)
}

/// Queries the OS (`wg show interfaces`) and Zerith's tracked WireGuard state
/// to list currently active WireGuard tunnel names.
/// A WireGuard tunnel up on this machine, as the OS sees it: its address and
/// the networks routed into it. Found whether or not Zerith started it (the
/// WireGuard app, `wg-quick`), without reading any key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemTunnel {
    pub name: String,
    pub address: Option<String>,
    /// IPv4 prefixes routed through the tunnel (`10.0.0.0/24`), host routes
    /// and broadcast entries left out.
    pub routes: Vec<String>,
}

/// The WireGuard tunnels up on this machine. Windows: the adapters named
/// "WireGuard Tunnel" and their IPv4 routes. Linux/macOS: `wg show
/// interfaces` and `ip -4 route show dev <if>`.
pub fn system_wireguard_tunnels() -> Vec<SystemTunnel> {
    let raw = if cfg!(windows) {
        let ps = "foreach ($a in Get-NetAdapter -IncludeHidden | Where-Object { $_.InterfaceDescription -match 'WireGuard' -and $_.Status -eq 'Up' }) { \
                  $ip = (Get-NetIPAddress -InterfaceIndex $a.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue | Select-Object -First 1).IPAddress; \
                  $r = (Get-NetRoute -InterfaceIndex $a.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue | ForEach-Object { $_.DestinationPrefix }) -join ','; \
                  '{0}|{1}|{2}' -f $a.Name, $ip, $r }";
        std::process::Command::new("powershell")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", ps])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    } else {
        let names = std::process::Command::new("wg")
            .args(["show", "interfaces"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        names
            .split_whitespace()
            .map(|n| {
                let run = |args: &[&str]| {
                    std::process::Command::new("ip")
                        .args(args)
                        .output()
                        .ok()
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default()
                };
                let addr = run(&["-4", "-o", "addr", "show", "dev", n]);
                let ip = addr
                    .split_whitespace()
                    .skip_while(|w| *w != "inet")
                    .nth(1)
                    .unwrap_or("")
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let routes: Vec<String> = run(&["-4", "route", "show", "dev", n])
                    .lines()
                    .filter_map(|l| l.split_whitespace().next().map(str::to_string))
                    .collect();
                format!("{n}|{ip}|{}", routes.join(","))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    parse_system_tunnels(&raw)
}

/// `name|address|prefix,prefix,...` per line into [`SystemTunnel`]s.
fn parse_system_tunnels(raw: &str) -> Vec<SystemTunnel> {
    raw.lines()
        .filter_map(|l| {
            let mut it = l.trim().splitn(3, '|');
            let name = it.next()?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let address = it
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let routes = it
                .next()
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                // Keep networks; drop host (/32) and multicast/broadcast rows.
                .filter(|p| {
                    !p.is_empty()
                        && !p.ends_with("/32")
                        && !p.starts_with("224.")
                        && !p.starts_with("255.")
                })
                .map(|p| {
                    if p.contains('/') {
                        p.to_string()
                    } else {
                        format!("{p}/32")
                    }
                })
                .collect();
            Some(SystemTunnel {
                name,
                address,
                routes,
            })
        })
        .collect()
}

/// Whether IPv4 `ip` falls in `prefix` (`10.0.0.0/24`).
fn ipv4_in(ip: Ipv4Addr, prefix: &str) -> bool {
    let Some((net, len)) = prefix.split_once('/') else {
        return false;
    };
    let (Ok(net), Ok(len)) = (net.parse::<Ipv4Addr>(), len.parse::<u32>()) else {
        return false;
    };
    if len > 32 {
        return false;
    }
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    (u32::from(ip) & mask) == (u32::from(net) & mask)
}

/// The system tunnel whose most specific route covers `host`, with that
/// route. `None` when no tunnel routes it (the default route takes it).
pub fn tunnel_for(tunnels: &[SystemTunnel], host: &str) -> Option<(String, String)> {
    let ip: Ipv4Addr = host.trim().parse().ok()?;
    tunnels
        .iter()
        .flat_map(|t| t.routes.iter().map(move |r| (t, r)))
        .filter(|(_, r)| ipv4_in(ip, r) && !r.ends_with("/0"))
        .max_by_key(|(_, r)| r.rsplit('/').next().and_then(|l| l.parse::<u32>().ok()))
        .map(|(t, r)| (t.name.clone(), r.clone()))
}

/// After a failed connect: which active tunnel routes the first hop (the
/// jump host, else the device), or that none does.
fn reach_note(dev: &DeviceEntry) -> Option<String> {
    let first_hop = dev
        .jump_host
        .as_deref()
        .map(|j| j.rsplit('@').next().unwrap_or(j).to_string())
        .unwrap_or_else(|| dev.host.clone());
    first_hop.parse::<Ipv4Addr>().ok()?;
    let tunnels = system_wireguard_tunnels();
    Some(match tunnel_for(&tunnels, &first_hop) {
        Some((name, route)) => format!(
            "[rota: {first_hop} sai pelo túnel WireGuard {name} ({route}); confira se ele está de pé e se o outro lado responde]"
        ),
        None if tunnels.is_empty() => format!(
            "[rota: nenhum túnel WireGuard ativo; {first_hop} sai pela rota padrão. Se ele fica atrás de uma VPN, suba-a (`net_vpn`)]"
        ),
        None => format!(
            "[rota: {first_hop} não está em nenhum dos túneis ativos ({}). Rode `net_vpn` status: um host de outro túnel pode servir de `jump_host`]",
            tunnels.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", ")
        ),
    })
}

pub fn detect_active_wireguard_tunnels() -> Vec<String> {
    let mut active = Vec::new();
    if let Ok(out) = std::process::Command::new("wg")
        .args(["show", "interfaces"])
        .output()
    {
        if out.status.success() {
            for tok in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                if !tok.is_empty() && !active.iter().any(|x: &String| x.eq_ignore_ascii_case(tok)) {
                    active.push(tok.to_string());
                }
            }
        }
    }
    if let Ok(g) = active_vpn_slot().lock() {
        if let Some(tracked) = g.as_ref() {
            if !active.iter().any(|x| x.eq_ignore_ascii_case(tracked)) {
                active.push(tracked.clone());
            }
        }
    }
    active
}

fn run_wg_tunnel_down(
    vpn_name: &str,
    conf_path: Option<&Path>,
) -> std::result::Result<String, String> {
    let clean = validate_vpn_name(vpn_name)?;
    let target_arg = conf_path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| clean.clone());
    let res = if cfg!(windows) {
        std::process::Command::new("wireguard.exe")
            .args(["/uninstalltunnelservice", &clean])
            .output()
    } else {
        std::process::Command::new("wg-quick")
            .args(["down", &target_arg])
            .output()
    };
    if let Ok(mut g) = active_vpn_slot().lock() {
        if g.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(&clean)) {
            *g = None;
        }
    }
    match res {
        Ok(out) if out.status.success() => Ok(format!("túnel `{clean}` desligado")),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Ok(format!(
                "túnel `{clean}` marcado como desligado ({})",
                if stderr.is_empty() {
                    "serviço parado".into()
                } else {
                    stderr
                }
            ))
        }
        Err(e) => Ok(format!(
            "túnel `{clean}` desativado no estado local (CLI wg ausente: {e})"
        )),
    }
}

fn run_wg_tunnel_up(profile: &WireGuardProfile) -> std::result::Result<String, String> {
    let path_str = profile.path.to_string_lossy().into_owned();
    let res = if cfg!(windows) {
        std::process::Command::new("wireguard.exe")
            .args(["/installtunnelservice", &path_str])
            .output()
    } else {
        std::process::Command::new("wg-quick")
            .args(["up", &path_str])
            .output()
    };
    if let Ok(mut g) = active_vpn_slot().lock() {
        *g = Some(profile.name.clone());
    }
    match res {
        Ok(out) if out.status.success() => Ok(format!(
            "túnel WireGuard `{}` ativado ({})",
            profile.name,
            if profile.allowed_ips.is_empty() {
                "sem AllowedIPs".into()
            } else {
                format!("AllowedIPs: {}", profile.allowed_ips.join(", "))
            }
        )),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Ok(format!(
                "túnel `{}` solicitado ({}) — detalhe CLI: {}",
                profile.name,
                profile.path.display(),
                if stderr.is_empty() { "ok".into() } else { stderr }
            ))
        }
        Err(e) => Ok(format!(
            "perfil `{}` registrado como ativo ({}) — binário wireguard/wg-quick não encontrado no PATH ({e})",
            profile.name,
            profile.path.display()
        )),
    }
}

/// Switches exclusively to `vpn_name`: turns off any other active WireGuard tunnel,
/// closes open terminals belonging to other VPNs, and brings up `vpn_name`.
pub fn ensure_exclusive_wireguard_vpn(
    vpn_name: &str,
    workspace: &Path,
    global_root: &Path,
) -> std::result::Result<String, String> {
    static VPN_SWITCH_LOCK: Mutex<()> = Mutex::new(());
    let _g = VPN_SWITCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let clean = validate_vpn_name(vpn_name)?;
    let profiles = list_wireguard_profiles(workspace, Some(global_root));
    let active = detect_active_wireguard_tunnels();
    let mut notes = Vec::new();

    // 1. Close terminals attached to other VPNs and bring down any other active WireGuard tunnel
    let closed_terms = terminal::close_other_vpn_terminals(&clean);
    if !closed_terms.is_empty() {
        notes.push(format!(
            "terminais do cliente anterior encerrados: {}",
            closed_terms.join(", ")
        ));
    }
    for act in &active {
        if !act.eq_ignore_ascii_case(&clean) {
            let old_path = profiles
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(act))
                .map(|p| p.path.as_path());
            if let Ok(msg) = run_wg_tunnel_down(act, old_path) {
                notes.push(msg);
            }
        }
    }

    // 2. If target tunnel is already active, keep it
    if active.iter().any(|a| a.eq_ignore_ascii_case(&clean)) {
        if let Ok(mut g) = active_vpn_slot().lock() {
            *g = Some(clean.clone());
        }
        notes.push(format!("VPN `{clean}` já está ativa"));
        return Ok(notes.join(" · "));
    }

    // 3. Bring up target tunnel if profile exists
    if let Some(prof) = profiles
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(&clean))
    {
        let up_msg = run_wg_tunnel_up(prof)?;
        notes.push(up_msg);
    } else {
        if let Ok(mut g) = active_vpn_slot().lock() {
            *g = Some(clean.clone());
        }
        notes.push(format!(
            "VPN `{clean}` selecionada (nenhum arquivo `{clean}.conf` em {}/vpn; envie o .conf com `net_inventory(action=\"save_vpn\")` para gerenciar o serviço do SO)",
            global_root.display()
        ));
    }
    Ok(notes.join(" · "))
}

fn infer_transport(
    explicit: Option<DeviceTransport>,
    host: &str,
    serial_port: Option<&str>,
    port_arg: Option<u16>,
) -> DeviceTransport {
    if let Some(t) = explicit {
        return t;
    }
    if serial_port.is_some_and(|s| !s.trim().is_empty()) {
        return DeviceTransport::Serial;
    }
    let h_up = host.trim().to_ascii_uppercase();
    if h_up.starts_with("COM") && h_up[3..].chars().all(|c| c.is_ascii_digit()) && h_up.len() > 3 {
        return DeviceTransport::Serial;
    }
    if host.trim().starts_with("/dev/tty") || host.trim().starts_with("/dev/cu.") {
        return DeviceTransport::Serial;
    }
    if port_arg == Some(23) {
        return DeviceTransport::Telnet;
    }
    DeviceTransport::Ssh
}

pub fn find_inventory_device(
    inv: &[DeviceEntry],
    device_query: &str,
    client_filter: Option<&str>,
) -> std::result::Result<DeviceEntry, String> {
    let (inline_client, target_name) = match device_query.trim().split_once('/') {
        Some((c, n)) if !c.trim().is_empty() && !n.trim().is_empty() => (Some(c.trim()), n.trim()),
        _ => (None, device_query.trim()),
    };
    let effective_client = client_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(inline_client);

    let matches: Vec<&DeviceEntry> = inv
        .iter()
        .filter(|d| {
            if !d.name.eq_ignore_ascii_case(target_name) {
                return false;
            }
            if let Some(cf) = effective_client {
                d.client
                    .as_deref()
                    .is_some_and(|dc| dc.trim().eq_ignore_ascii_case(cf))
            } else {
                true
            }
        })
        .collect();

    match matches.len() {
        0 => Err(format!(
            "dispositivo `{}` não encontrado no inventory.toml",
            if let Some(c) = effective_client {
                format!("{c}/{target_name}")
            } else {
                target_name.to_string()
            }
        )),
        1 => Ok(matches[0].clone()),
        n => {
            let candidates: Vec<String> = matches
                .iter()
                .map(|d| {
                    let qual = d.display_qualified_name();
                    let site = d
                        .site
                        .as_deref()
                        .map(|s| format!(" · site={s}"))
                        .unwrap_or_default();
                    let vpn = d
                        .vpn
                        .as_deref()
                        .map(|v| format!(" · vpn={v}"))
                        .unwrap_or_default();
                    format!("`{qual}` ({}{site}{vpn})", d.host)
                })
                .collect();
            Err(format!(
                "o dispositivo `{target_name}` existe em {n} clientes diferentes: {}. Informe o parâmetro `client` (ou `device: \"Cliente/{target_name}\"`) para não conectar no cliente errado",
                candidates.join(", ")
            ))
        }
    }
}

fn resolve_connect_device(args: &Value, ctx: &CallCtx<'_>) -> Result<DeviceEntry> {
    let explicit_transport = opt_str(args, "transport").and_then(DeviceTransport::parse);
    let serial_override = opt_str(args, "serial_port").map(str::to_string);
    let baud_override = args["baud_rate"].as_u64().map(|b| b as u32);
    let port_override = args["port"].as_u64().map(|p| p.min(65535) as u16);
    let client_arg = opt_str(args, "client").map(str::to_string);
    let site_arg = opt_str(args, "site").map(str::to_string);
    let vpn_arg = opt_str(args, "vpn").map(str::to_string);

    if let Some(name) = opt_str(args, "device") {
        let root = zerith_core::Paths::resolve().root().to_path_buf();
        let inv = load_inventory(ctx.workspace, Some(&root)).map_err(ToolError::Failed)?;
        let mut dev =
            find_inventory_device(&inv, name, client_arg.as_deref()).map_err(ToolError::Failed)?;
        if let Some(c) = client_arg {
            dev.client = Some(c);
        }
        if let Some(s) = site_arg {
            dev.site = Some(s);
        }
        if let Some(v) = vpn_arg {
            dev.vpn = Some(v);
        }
        if let Some(t) = explicit_transport {
            dev.transport = t;
        }
        if let Some(sp) = serial_override {
            dev.serial_port = Some(sp);
            if explicit_transport.is_none() {
                dev.transport = DeviceTransport::Serial;
            }
        }
        if let Some(b) = baud_override {
            dev.baud_rate = b;
        }
        if let Some(u) = opt_str(args, "user") {
            dev.user = u.to_string();
        }
        if let Some(p) = port_override {
            dev.port = p;
        } else if dev.transport == DeviceTransport::Telnet && dev.port == 22 {
            dev.port = 23;
        }
        if let Some(s) = opt_str(args, "secret_ref") {
            dev.secret_ref = Some(s.to_string());
        }
        if let Some(es) = opt_str(args, "enable_secret_ref") {
            dev.enable_secret_ref = Some(es.to_string());
        }
        if let Some(id_file) = opt_str(args, "identity_file") {
            dev.identity_file = Some(id_file.to_string());
        }
        if let Some(j) = opt_str(args, "jump_host") {
            dev.jump_host = Some(j.to_string());
        }
        return Ok(dev);
    }

    let host = opt_str(args, "host")
        .or_else(|| opt_str(args, "serial_port"))
        .ok_or_else(|| {
            ToolError::BadArguments(
                "informe `device`, `host` ou `serial_port` para `net_connect`".into(),
            )
        })?
        .to_string();
    let transport = infer_transport(
        explicit_transport,
        &host,
        serial_override.as_deref(),
        port_override,
    );
    let default_port = if transport == DeviceTransport::Telnet {
        23
    } else {
        22
    };
    let user = opt_str(args, "user").unwrap_or("").to_string();
    let vendor = opt_str(args, "vendor")
        .and_then(Vendor::parse)
        .unwrap_or(Vendor::Generic);
    let role = opt_str(args, "role")
        .and_then(DeviceRole::parse)
        .unwrap_or(DeviceRole::Lab);
    let name = opt_str(args, "name").unwrap_or(&host).to_string();
    Ok(DeviceEntry {
        name,
        client: client_arg,
        site: site_arg,
        vpn: vpn_arg,
        host,
        port: port_override.unwrap_or(default_port),
        user,
        vendor,
        role,
        transport,
        serial_port: serial_override,
        baud_rate: baud_override.unwrap_or(9600),
        secret_ref: opt_str(args, "secret_ref").map(str::to_string),
        enable_secret_ref: opt_str(args, "enable_secret_ref").map(str::to_string),
        identity_file: opt_str(args, "identity_file").map(str::to_string),
        jump_host: opt_str(args, "jump_host").map(str::to_string),
        legacy_ssh: args["legacy_ssh"].as_bool().unwrap_or(false),
        tags: Vec::new(),
        description: None,
    })
}

fn connect_action(args: &Value, ctx: &CallCtx<'_>) -> Result<Option<Action>> {
    match resolve_connect_device(args, ctx) {
        Ok(dev) => match build_connect_command(&dev) {
            Ok(cmd) => Ok(Some(Action::Shell(cmd))),
            Err(_) => Ok(Some(Action::Shell(format!(
                "{} {}",
                dev.transport.as_str(),
                dev.host
            )))),
        },
        Err(_) => Ok(Some(Action::Shell("net_connect".into()))),
    }
}

fn batch_action(args: &Value, _: &CallCtx<'_>) -> Result<Option<Action>> {
    let id = args["id"].as_str().unwrap_or("");
    let prog = terminal::terminal_program(id).unwrap_or_else(|| "terminal".into());
    let cmds: Vec<String> = batch_items(args).into_iter().map(|(c, _)| c).collect();
    if cmds.is_empty() {
        return Ok(None);
    }
    Ok(Some(Action::Shell(format!(
        "[{id}: {prog}] batch: {}",
        cmds.join("; ")
    ))))
}

fn str_list(args: &Value, key: &str) -> Vec<String> {
    args[key]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn net_change_action(args: &Value, _: &CallCtx<'_>) -> Result<Option<Action>> {
    let cfg = str_list(args, "config_commands");
    if cfg.is_empty() || args["dry_run"].as_bool().unwrap_or(false) {
        return Ok(None);
    }
    let id = args["id"].as_str().unwrap_or("");
    let prog = terminal::terminal_program(id).unwrap_or_else(|| "terminal".into());
    // Every list is typed on the device; the person approves all of them.
    let mut text = format!(
        "[{id}: {prog}] net_change ({} cmd): {}",
        cfg.len(),
        cfg.join("; ")
    );
    for (label, key) in [
        ("pre", "pre_checks"),
        ("post", "post_checks"),
        ("rollback", "rollback_commands"),
    ] {
        let list = str_list(args, key);
        if !list.is_empty() {
            text.push_str(&format!(" | {label}: {}", list.join("; ")));
        }
    }
    Ok(Some(Action::Shell(text)))
}

#[derive(Debug, Clone, Serialize)]
struct VendorTxPlan {
    vendor: String,
    rollback_mode: &'static str,
    revert_timer_secs: u64,
    pre_checks: Vec<String>,
    apply_sequence: Vec<String>,
    post_checks: Vec<String>,
    confirm_sequence: Vec<String>,
    rollback_sequence: Vec<String>,
    /// What undoes a change that failed before its commit step ran: nothing
    /// was committed, so the committed rollback (`rollback 1` on Junos) would
    /// undo the previous, legitimate commit. Empty: use `rollback_sequence`.
    abandon_sequence: Vec<String>,
    /// Index in `apply_sequence` of the step that commits (with the revert
    /// timer); `None` when the change is live as soon as it is typed.
    commit_step: Option<usize>,
}

fn build_tx_plan(
    vendor: Vendor,
    pre_checks: Vec<String>,
    config_commands: Vec<String>,
    post_checks: Vec<String>,
    explicit_rollback: Vec<String>,
    revert_secs: u64,
    use_vendor_rollback: bool,
) -> VendorTxPlan {
    let revert_secs = revert_secs.clamp(60, 600);
    let revert_mins = revert_secs.div_ceil(60).max(1);

    let mut commit_step = None;
    let mut abandon: Vec<String> = Vec::new();
    let (rollback_mode, apply_sequence, confirm_sequence, rollback_sequence) =
        if !use_vendor_rollback {
            (
                "explicit_rollback",
                config_commands,
                Vec::new(),
                explicit_rollback,
            )
        } else {
            match vendor {
                Vendor::CiscoIosXe | Vendor::CiscoIos => {
                    let mut seq = Vec::with_capacity(config_commands.len() + 2);
                    seq.push(format!("configure terminal revert timer {revert_mins}"));
                    seq.extend(config_commands);
                    seq.push("end".into());
                    // A stop mid-apply leaves the session in config mode,
                    // where `configure revert now` (exec) is refused.
                    let mut rb = vec!["end".to_string(), "configure revert now".to_string()];
                    rb.extend(explicit_rollback);
                    (
                        "iosxe_revert_timer",
                        seq,
                        vec!["configure confirm".to_string()],
                        rb,
                    )
                }
                Vendor::CiscoXr => {
                    let mut seq = Vec::with_capacity(config_commands.len() + 3);
                    seq.push("configure".into());
                    seq.extend(config_commands);
                    seq.push(format!("commit confirmed {revert_secs}"));
                    seq.push("end".into());
                    let mut rb = vec!["rollback configuration last 1".to_string()];
                    rb.extend(explicit_rollback);
                    commit_step = Some(seq.len() - 2);
                    // Uncommitted target config: drop it, or the next
                    // `commit` would push it.
                    abandon = vec!["abort".into()];
                    (
                        "iosxr_commit_confirmed",
                        seq,
                        vec!["commit".to_string()],
                        rb,
                    )
                }
                Vendor::DatacomDmos | Vendor::Datacom => {
                    let mut seq = Vec::with_capacity(config_commands.len() + 3);
                    seq.push("config".into());
                    seq.extend(config_commands);
                    // DmOS (ConfD) takes the timeout in minutes (Command
                    // Reference: "Sets the timeout (in minutes) to undo the
                    // commit", default 10). Seconds here meant 180 = 3 hours.
                    seq.push(format!("commit confirmed {revert_mins}"));
                    seq.push("exit".into());
                    // The pending confirmed commit is undone with `commit
                    // abort` ("Aborts a pending confirmed commit", Command
                    // Reference); a bare `rollback` is not a DmOS command,
                    // and `rollback configuration` needs its own commit.
                    let mut rb = vec!["commit abort".to_string()];
                    rb.extend(explicit_rollback);
                    commit_step = Some(seq.len() - 2);
                    abandon = vec!["abort".into()];
                    // The apply ends with `exit`; a plain `commit` confirms
                    // only in config mode (exec answers "Invalid input").
                    (
                        "dmos_commit_confirmed",
                        seq,
                        vec!["config".into(), "commit".into(), "exit".into()],
                        rb,
                    )
                }
                Vendor::JuniperJunos => {
                    let mut seq = Vec::with_capacity(config_commands.len() + 3);
                    seq.push("configure".into());
                    seq.extend(config_commands);
                    seq.push(format!("commit confirmed {revert_mins}"));
                    seq.push("exit".into());
                    let mut rb = vec![
                        "configure".into(),
                        "rollback 1".into(),
                        "commit".into(),
                        "exit".into(),
                    ];
                    rb.extend(explicit_rollback);
                    commit_step = Some(seq.len() - 2);
                    // Still in configure mode, nothing committed: discard the
                    // candidate (`rollback 0`) and leave.
                    abandon = vec!["rollback 0".into(), "exit configuration-mode".into()];
                    (
                        "junos_commit_confirmed",
                        seq,
                        vec!["configure".into(), "commit".into(), "exit".into()],
                        rb,
                    )
                }
                _ => (
                    "explicit_rollback",
                    config_commands,
                    Vec::new(),
                    explicit_rollback,
                ),
            }
        };

    VendorTxPlan {
        vendor: vendor.as_str().to_string(),
        rollback_mode,
        revert_timer_secs: revert_secs,
        pre_checks,
        apply_sequence,
        post_checks,
        confirm_sequence,
        rollback_sequence,
        abandon_sequence: abandon,
        commit_step,
    }
}

/// A ping (any vendor's wording) whose output says no reply came back.
fn ping_got_nothing(cmd: &str, out: &str) -> bool {
    let c = cmd.trim_start().to_ascii_lowercase();
    if !(c.starts_with("ping") || c.starts_with("do ping") || c.starts_with("/ping")) {
        return false;
    }
    let o = out.to_ascii_lowercase();
    // Linux/DmOS/RouterOS "100% packet loss", Cisco "Success rate is 0
    // percent", Huawei "100.00% packet loss", "0 received" / "received=0".
    o.contains("100% packet loss")
        || o.contains("100.00% packet loss")
        || o.contains("success rate is 0 percent")
        || o.contains(" 0 received")
        || o.contains("received=0")
}

fn evaluate_post_checks(
    outputs: &[(String, String)],
    expect: &[String],
    forbid: &[String],
) -> std::result::Result<(), Vec<String>> {
    let mut reasons = Vec::new();
    let mut combined = String::new();
    for (cmd, out) in outputs {
        if let Some(err_kind) = has_cli_error(out) {
            reasons.push(format!("erro CLI em `{cmd}`: {err_kind}"));
        }
        if out.contains(terminal::UNSYNCED_NOTE) {
            reasons.push(format!("sessão não sincronizou após `{cmd}`"));
        }
        // A ping post-check that got nothing back fails whatever pattern
        // the caller chose: "10.20.10.1" is in the PING header of a 100%
        // loss too, and that confirmed a change that cut management.
        if ping_got_nothing(cmd, out) {
            reasons.push(format!("`{cmd}` sem resposta (100% de perda)"));
        }
        combined.push_str(out);
        combined.push('\n');
    }
    let low = combined.to_ascii_lowercase();
    for pat in expect {
        if !low.contains(&pat.to_ascii_lowercase()) {
            reasons.push(format!("padrão esperado ausente nos post_checks: `{pat}`"));
        }
    }
    for bad in forbid {
        if low.contains(&bad.to_ascii_lowercase()) {
            reasons.push(format!(
                "padrão proibido detectado nos post_checks: `{bad}`"
            ));
        }
    }
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(reasons)
    }
}

type ChangeBatchResult = (Vec<(String, String)>, Option<String>);

fn run_change_commands(
    id: &str,
    vendor: Vendor,
    cmds: &[String],
    per_cmd_secs: u64,
    stop_on_error: bool,
    exec: &Exec<'_>,
) -> Result<ChangeBatchResult> {
    let mut rows = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        exec.check()?;
        let secs = slow_command_secs(vendor, cmd)
            .unwrap_or(per_cmd_secs)
            .clamp(2, 300);
        let (out, alive) = terminal::send_session_command_with(
            "net_change",
            id,
            Some(cmd),
            None,
            true,
            None,
            Duration::from_secs(secs),
            true,
            true,
            exec,
        )?;
        // A step that timed out (Ctrl+C or `q` was sent) or lost track of the
        // prompt did not finish: in apply/confirm that is a failure, not a
        // pass (a slow Junos/XR commit used to be counted as done).
        let err = has_cli_error(&out).map(str::to_string).or_else(|| {
            (out.contains("[tempo esgotado") || out.contains(terminal::UNSYNCED_NOTE))
                .then(|| format!("sem resposta dentro de {secs}s"))
        });
        rows.push((cmd.clone(), out.clone()));
        if !alive {
            return Ok((rows, Some(format!("sessão encerrou durante `{cmd}`"))));
        }
        if stop_on_error {
            if let Some(why) = err {
                return Ok((rows, Some(format!("erro CLI em `{cmd}`: {why}"))));
            }
        }
    }
    Ok((rows, None))
}

fn net_change(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let config_commands = str_list(args, "config_commands");
    if config_commands.is_empty() {
        return Err(ToolError::BadArguments(
            "config_commands precisa ter ao menos um comando".into(),
        ));
    }
    let pre_checks = str_list(args, "pre_checks");
    let post_checks = str_list(args, "post_checks");
    let expect_patterns = str_list(args, "expect_patterns");
    let forbid_patterns = str_list(args, "forbid_patterns");
    let explicit_rollback = str_list(args, "rollback_commands");
    let revert_secs = args["revert_timer_secs"].as_u64().unwrap_or(180);
    let use_vendor_rollback = args["use_vendor_rollback"].as_bool().unwrap_or(true);
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
    let per_cmd_secs = args["timeout_secs"].as_u64().unwrap_or(20).clamp(2, 300);

    let id = opt_str(args, "id");
    let vendor = opt_str(args, "vendor")
        .and_then(Vendor::parse)
        .or_else(|| {
            id.and_then(terminal::terminal_meta)
                .and_then(|(v, _, _)| v)
                .and_then(|v| Vendor::parse(&v))
        })
        .unwrap_or_default();

    let plan = build_tx_plan(
        vendor,
        pre_checks,
        config_commands,
        post_checks,
        explicit_rollback,
        revert_secs,
        use_vendor_rollback,
    );

    // No native rollback and no rollback_commands: a failed check would leave
    // the change in place while the result said "rolled_back".
    let no_rollback = plan.rollback_sequence.is_empty().then(|| {
        format!(
            "no rollback for this change: vendor {vendor:?} has no native rollback here (or use_vendor_rollback=false), so pass `rollback_commands` that undo `config_commands`"
        )
    });

    // `snapshot`: the same shows before the apply and after the post-checks,
    // parsed and compared (snapshot.rs). `snapshot_guard` rolls back on a loss.
    let guard = args["snapshot_guard"].as_bool() == Some(true);
    let snap_cmds: Vec<String> = if guard || args["snapshot"].as_bool() == Some(true) {
        let given = str_list(args, "snapshot_commands");
        if given.is_empty() {
            crate::snapshot::default_commands(vendor.as_str())
                .iter()
                .map(|c| c.to_string())
                .collect()
        } else {
            given
        }
    } else {
        Vec::new()
    };
    if (guard || args["snapshot"].as_bool() == Some(true)) && snap_cmds.is_empty() {
        return Err(ToolError::BadArguments(format!(
            "no default snapshot shows for vendor {}: pass snapshot_commands",
            vendor.as_str()
        )));
    }

    if dry_run {
        return serde_json::to_string_pretty(&json!({
            "status": "dry_run",
            "plan": plan,
            "snapshot_commands": snap_cmds,
            "warning": no_rollback,
        }))
        .map_err(|e| ToolError::Failed(e.to_string()));
    }
    if let Some(why) = no_rollback {
        return Err(ToolError::BadArguments(why));
    }

    let id = id.ok_or_else(|| {
        ToolError::BadArguments("`id` do terminal é obrigatório quando dry_run=false".into())
    })?;
    let reopened = reopen_if_dropped(id, ctx, exec)?;

    let (pre_out, pre_err) =
        run_change_commands(id, vendor, &plan.pre_checks, per_cmd_secs, false, exec)?;
    if let Some(why) = pre_err {
        return Err(ToolError::Failed(format!(
            "pre_checks abortado antes de aplicar mudança: {why}"
        )));
    }
    let snap_before = if snap_cmds.is_empty() {
        Vec::new()
    } else {
        let (out, err) = run_change_commands(id, vendor, &snap_cmds, per_cmd_secs, false, exec)?;
        if let Some(why) = err {
            return Err(ToolError::Failed(format!(
                "snapshot before the change failed, nothing was applied: {why}"
            )));
        }
        crate::snapshot::take(vendor.as_str(), &out)
    };

    let (apply_out, apply_err) =
        run_change_commands(id, vendor, &plan.apply_sequence, per_cmd_secs, true, exec)?;
    // The revert timer starts at the commit (end of apply), not here; this
    // is when it was armed, give or take the last step.
    let armed_at = std::time::Instant::now();
    let (post_out, post_err) = if apply_err.is_none() {
        run_change_commands(id, vendor, &plan.post_checks, per_cmd_secs, false, exec)?
    } else {
        (Vec::new(), None)
    };

    let apply_ok = apply_err.is_none();
    let mut fail_reasons = Vec::new();
    if let Some(e) = apply_err {
        fail_reasons.push(e);
    }
    if let Some(e) = post_err {
        fail_reasons.push(e);
    }
    if let Err(mut check_errs) = evaluate_post_checks(&post_out, &expect_patterns, &forbid_patterns)
    {
        fail_reasons.append(&mut check_errs);
    }
    // Read after the post-checks and before the confirm: the time counts
    // against the revert timer, checked just below.
    let snapshot = if snap_cmds.is_empty() || !apply_ok {
        None
    } else {
        let (out, err) = run_change_commands(id, vendor, &snap_cmds, per_cmd_secs, false, exec)?;
        match err {
            Some(why) => {
                fail_reasons.push(format!("snapshot after the change: {why}"));
                None
            }
            None => {
                let diff = crate::snapshot::compare(
                    &snap_before,
                    &crate::snapshot::take(vendor.as_str(), &out),
                );
                if guard {
                    let lost = crate::snapshot::losses(&diff);
                    if !lost.is_empty() {
                        fail_reasons.push(format!(
                            "snapshot_guard: state lost after the change: {}",
                            lost.join("; ")
                        ));
                    }
                }
                Some(diff)
            }
        }
    };

    // Slow post-checks can outlast the revert timer: the device has already
    // put the old config back, and a confirm now would "succeed" on nothing.
    let timed = !plan.confirm_sequence.is_empty();
    if fail_reasons.is_empty()
        && timed
        && armed_at.elapsed().as_secs() + 5 >= plan.revert_timer_secs
    {
        return Err(ToolError::Failed(format!(
            "expired: os pós-checks levaram {}s e o timer de reversão é {}s; o equipamento provavelmente já voltou a configuração anterior sozinho. Confira o estado e reaplique com revert_timer_secs maior",
            armed_at.elapsed().as_secs(),
            plan.revert_timer_secs
        )));
    }
    if fail_reasons.is_empty() {
        let (confirm_out, confirm_err) =
            run_change_commands(id, vendor, &plan.confirm_sequence, per_cmd_secs, true, exec)?;
        if let Some(why) = confirm_err {
            return Err(ToolError::Failed(format!(
                "mudança aplicada mas confirmação (`confirm`) falhou: {why} — timer de rollback automático deve atuar em {}s",
                plan.revert_timer_secs
            )));
        }
        return serde_json::to_string_pretty(&json!({
            "status": "committed",
            "reopened": reopened,
            "plan": plan,
            "pre_outputs": pre_out,
            "apply_outputs": apply_out,
            "post_outputs": post_out,
            "confirm_outputs": confirm_out,
            "snapshot": snapshot,
        }))
        .map_err(|e| ToolError::Failed(e.to_string()));
    }

    // The commit step never ran (an earlier apply command failed): nothing
    // is committed, so abandon the candidate instead of rolling back a
    // commit that is someone else's.
    // The failing command is the last row, so the commit step went through
    // only when a row follows it (or the whole apply had no error).
    let committed = apply_ok || plan.commit_step.is_none_or(|i| apply_out.len() > i + 1);
    let undo = if committed || plan.abandon_sequence.is_empty() {
        &plan.rollback_sequence
    } else {
        &plan.abandon_sequence
    };
    let (rb_out, rb_err) = run_change_commands(id, vendor, undo, per_cmd_secs, false, exec)?;
    // The rollback runs to the end (stop_on_error=false), so a refused step
    // shows only in its output: read it, or "rolled_back" may be a lie.
    let rb_err = rb_err.or_else(|| {
        rb_out
            .iter()
            .find_map(|(cmd, out)| has_cli_error(out).map(|kind| format!("`{cmd}`: {kind}")))
    });
    if let Some(why) = rb_err {
        return Err(ToolError::Failed(format!(
            "rollback_failed: a mudança falhou ({}) E o rollback encontrou erro ({why}); o equipamento pode ter ficado com a mudança. Verifique acesso e configuração imediatamente",
            fail_reasons.join("; ")
        )));
    }

    serde_json::to_string_pretty(&json!({
        "status": "rolled_back",
        "reasons": fail_reasons,
        "reopened": reopened,
        "plan": plan,
        "pre_outputs": pre_out,
        "apply_outputs": apply_out,
        "post_outputs": post_out,
        "rollback_outputs": rb_out,
        "snapshot": snapshot,
    }))
    .map_err(|e| ToolError::Failed(e.to_string()))
}

fn inventory_target_path(args: &Value, workspace: &Path, global_root: &Path) -> std::path::PathBuf {
    if opt_str(args, "scope").is_some_and(|s| s.eq_ignore_ascii_case("workspace")) {
        workspace.join(".zerith").join("inventory.toml")
    } else {
        global_root.join("inventory.toml")
    }
}

/// A device password goes to its own vault entry. A caller-chosen name that
/// already holds something else (the Telegram bot token, a provider key,
/// another device's password) is refused instead of overwritten.
fn refuse_foreign_vault_entry(target: &str, own: &str) -> Result<()> {
    if target != own && zerith_core::secrets::get_secret(target).is_ok() {
        return Err(ToolError::Denied(format!(
            "o cofre já tem um segredo `{target}` que não é deste equipamento;              não sobrescrevo. Omita secret_ref para usar `{own}`"
        )));
    }
    Ok(())
}

fn net_inventory(args: &Value, ctx: &CallCtx<'_>, _: &Exec<'_>) -> Result<String> {
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let action = opt_str(args, "action")
        .unwrap_or("list")
        .trim()
        .to_ascii_lowercase();

    match action.as_str() {
        "save_vpn" => {
            let vpn_name = opt_str(args, "vpn")
                .or_else(|| opt_str(args, "name"))
                .or_else(|| opt_str(args, "client"))
                .ok_or_else(|| {
                    ToolError::BadArguments(
                        "informe `vpn` (ou `client`) e `vpn_config` para `save_vpn`".into(),
                    )
                })?;
            let vpn_cfg = str_arg(args, "vpn_config")?;
            let prof = save_wireguard_profile(&root, vpn_name, vpn_cfg, ctx.workspace)
                .map_err(ToolError::Failed)?;
            return Ok(format!(
                "VPN WireGuard `{}` salva automaticamente em `{}` (Address: {}, AllowedIPs: [{}], Endpoint: {})",
                prof.name,
                prof.path.display(),
                prof.address.as_deref().unwrap_or("-"),
                prof.allowed_ips.join(", "),
                prof.endpoint.as_deref().unwrap_or("-")
            ));
        }
        "upsert" => {
            let name = opt_str(args, "name")
                .or_else(|| opt_str(args, "device"))
                .or_else(|| opt_str(args, "host"))
                .ok_or_else(|| {
                    ToolError::BadArguments(
                        "informe `name` (e `host` ou `serial_port`) para `upsert`".into(),
                    )
                })?
                .to_string();
            let host = opt_str(args, "host")
                .or_else(|| opt_str(args, "serial_port"))
                .unwrap_or(&name)
                .to_string();
            let client = opt_str(args, "client").map(str::to_string);
            let site = opt_str(args, "site").map(str::to_string);
            let mut vpn = opt_str(args, "vpn").map(str::to_string);

            // If vpn_config was passed inline during device onboarding, save the WireGuard profile automatically!
            let mut vpn_note = String::new();
            if let Some(vpn_cfg) = opt_str(args, "vpn_config") {
                let v_name = vpn
                    .clone()
                    .or_else(|| {
                        client
                            .as_ref()
                            .map(|c| format!("wg-{}", c.to_ascii_lowercase()))
                    })
                    .unwrap_or_else(|| format!("wg-{}", name.to_ascii_lowercase()));
                let prof = save_wireguard_profile(&root, &v_name, vpn_cfg, ctx.workspace)
                    .map_err(ToolError::Failed)?;
                vpn = Some(prof.name.clone());
                vpn_note = format!(
                    " + VPN `{}` salva ({})",
                    prof.name,
                    prof.allowed_ips.join(", ")
                );
            }

            // If password was provided, store it in the OS vault automatically and link secret_ref!
            let mut secret_ref = opt_str(args, "secret_ref").map(str::to_string);
            let mut vault_note = String::new();
            if let Some(pw) = opt_str(args, "password") {
                let own = derive_secret_ref_name(client.as_deref(), &name);
                let s_name = secret_ref.clone().unwrap_or_else(|| own.clone());
                refuse_foreign_vault_entry(&s_name, &own)?;
                match zerith_core::secrets::set_secret(&s_name, pw) {
                    Ok(()) => {
                        secret_ref = Some(s_name.clone());
                        vault_note = format!(" + senha gravada no cofre (`{s_name}`)");
                    }
                    Err(e) => {
                        vault_note = format!(" (aviso cofre: {e})");
                    }
                }
            }
            // `enable_password` follows the same path: vault, never the file.
            let mut enable_secret_ref = opt_str(args, "enable_secret_ref").map(str::to_string);
            if let Some(pw) = opt_str(args, "enable_password") {
                let own = format!(
                    "{}_enable",
                    derive_secret_ref_name(client.as_deref(), &name)
                );
                let s_name = enable_secret_ref.clone().unwrap_or_else(|| own.clone());
                refuse_foreign_vault_entry(&s_name, &own)?;
                match zerith_core::secrets::set_secret(&s_name, pw) {
                    Ok(()) => {
                        enable_secret_ref = Some(s_name.clone());
                        vault_note
                            .push_str(&format!(" + enable password in the vault (`{s_name}`)"));
                    }
                    Err(e) => vault_note.push_str(&format!(" (enable vault warning: {e})")),
                }
            }

            let explicit_transport = opt_str(args, "transport").and_then(DeviceTransport::parse);
            let serial_port = opt_str(args, "serial_port").map(str::to_string);
            let port_arg = args["port"].as_u64().map(|p| p.min(65535) as u16);
            let transport =
                infer_transport(explicit_transport, &host, serial_port.as_deref(), port_arg);
            let default_port = if transport == DeviceTransport::Telnet {
                23
            } else {
                22
            };
            let tags: Vec<String> = args
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            let entry = DeviceEntry {
                name: name.clone(),
                client: client.clone(),
                site,
                vpn,
                host,
                port: port_arg.unwrap_or(default_port),
                user: opt_str(args, "user").unwrap_or("admin").to_string(),
                vendor: opt_str(args, "vendor")
                    .and_then(Vendor::parse)
                    .unwrap_or(Vendor::Generic),
                role: opt_str(args, "role")
                    .and_then(DeviceRole::parse)
                    .unwrap_or(DeviceRole::Lab),
                transport,
                serial_port,
                baud_rate: args["baud_rate"].as_u64().unwrap_or(9600) as u32,
                secret_ref,
                enable_secret_ref,
                identity_file: opt_str(args, "identity_file").map(str::to_string),
                jump_host: opt_str(args, "jump_host").map(str::to_string),
                legacy_ssh: args["legacy_ssh"].as_bool().unwrap_or(false),
                tags,
                description: opt_str(args, "description").map(str::to_string),
            };
            let inv_path = inventory_target_path(args, ctx.workspace, &root);
            let qual = entry.display_qualified_name();
            upsert_inventory_device(&inv_path, entry).map_err(ToolError::Failed)?;
            return Ok(format!(
                "dispositivo `{qual}` cadastrado/atualizado automaticamente em `{}`{vault_note}{vpn_note}",
                inv_path.display()
            ));
        }
        "remove" => {
            let name = opt_str(args, "name")
                .or_else(|| opt_str(args, "device"))
                .ok_or_else(|| ToolError::BadArguments("informe `name` para `remove`".into()))?;
            let client = opt_str(args, "client");
            let inv_path = inventory_target_path(args, ctx.workspace, &root);
            let removed =
                remove_inventory_device(&inv_path, client, name).map_err(ToolError::Failed)?;
            return if removed {
                Ok(format!(
                    "dispositivo `{}` removido de `{}`",
                    client
                        .map(|c| format!("{c}/{name}"))
                        .unwrap_or_else(|| name.to_string()),
                    inv_path.display()
                ))
            } else {
                Ok(format!(
                    "dispositivo `{name}` não encontrado em `{}`",
                    inv_path.display()
                ))
            };
        }
        _ => {}
    }

    let devices = load_inventory(ctx.workspace, Some(&root)).map_err(ToolError::Failed)?;
    let client_f = opt_str(args, "client").map(str::to_ascii_lowercase);
    let site_f = opt_str(args, "site").map(str::to_ascii_lowercase);
    let vpn_f = opt_str(args, "vpn").map(str::to_ascii_lowercase);
    let tag_f = opt_str(args, "tag").map(str::to_ascii_lowercase);
    let vendor_f = opt_str(args, "vendor").and_then(Vendor::parse);
    let role_f = opt_str(args, "role").and_then(DeviceRole::parse);
    let query_f = opt_str(args, "query").map(str::to_ascii_lowercase);

    let filtered: Vec<&DeviceEntry> = devices
        .iter()
        .filter(|d| {
            if let Some(cf) = &client_f {
                if !d
                    .client
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(cf))
                {
                    return false;
                }
            }
            if let Some(sf) = &site_f {
                if !d
                    .site
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(sf))
                {
                    return false;
                }
            }
            if let Some(vf) = &vpn_f {
                if !d
                    .vpn
                    .as_deref()
                    .is_some_and(|v| v.to_ascii_lowercase().contains(vf))
                {
                    return false;
                }
            }
            if let Some(t) = &tag_f {
                if !d.tags.iter().any(|x| x.to_ascii_lowercase() == *t) {
                    return false;
                }
            }
            if let Some(v) = vendor_f {
                if d.vendor != v {
                    return false;
                }
            }
            if let Some(r) = role_f {
                if d.role != r {
                    return false;
                }
            }
            if let Some(q) = &query_f {
                let hit = d.name.to_ascii_lowercase().contains(q)
                    || d.host.to_ascii_lowercase().contains(q)
                    || d.client
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q)
                    || d.site
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q)
                    || d.vpn
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q)
                    || d.serial_port
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q)
                    || d.description
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q);
                if !hit {
                    return false;
                }
            }
            true
        })
        .collect();

    if filtered.is_empty() {
        return Ok("nenhum dispositivo encontrado no inventário (use `net_inventory` com `action: \"upsert\"` para a IA cadastrar automaticamente)".into());
    }
    let mut out = Vec::with_capacity(filtered.len());
    for d in filtered {
        let endpoint = match d.transport {
            DeviceTransport::Serial => format!(
                "serial={}@{}bps",
                d.serial_port.as_deref().unwrap_or(&d.host),
                d.baud_rate
            ),
            DeviceTransport::Telnet => format!("telnet={}:{}", d.host, d.port),
            DeviceTransport::Ssh => format!("ssh={}:{}", d.host, d.port),
        };
        let mut meta = Vec::new();
        if let Some(c) = &d.client {
            meta.push(format!("client={c}"));
        }
        if let Some(s) = &d.site {
            meta.push(format!("site={s}"));
        }
        if let Some(v) = &d.vpn {
            meta.push(format!("vpn={v}"));
        }
        meta.extend([
            endpoint,
            format!("user={}", if d.user.is_empty() { "-" } else { &d.user }),
            format!("vendor={}", d.vendor.as_str()),
            format!("role={}", d.role.as_str()),
        ]);
        if let Some(j) = &d.jump_host {
            meta.push(format!("jump={j}"));
        }
        if d.legacy_ssh {
            meta.push("legacy_ssh=true".into());
        }
        if d.secret_ref.is_some() {
            meta.push("secret_ref=configurado".into());
        }
        if d.enable_secret_ref.is_some() {
            meta.push("enable_secret_ref=configured".into());
        }
        if let Some(k) = &d.identity_file {
            meta.push(format!("identity_file={k}"));
        }
        if !d.tags.is_empty() {
            meta.push(format!("tags=[{}]", d.tags.join(",")));
        }
        out.push(format!(
            "- **{}** ({})",
            d.display_qualified_name(),
            meta.join(" · ")
        ));
    }
    Ok(out.join("\n"))
}

fn net_vpn(args: &Value, ctx: &CallCtx<'_>, _: &Exec<'_>) -> Result<String> {
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let action = opt_str(args, "action")
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase();

    // Optionally save vpn_config before switching/activating
    if let Some(vpn_cfg) = opt_str(args, "vpn_config") {
        let v_name = opt_str(args, "vpn")
            .or_else(|| opt_str(args, "client"))
            .ok_or_else(|| {
                ToolError::BadArguments("informe `vpn` ao passar `vpn_config`".into())
            })?;
        save_wireguard_profile(&root, v_name, vpn_cfg, ctx.workspace).map_err(ToolError::Failed)?;
    }

    let resolve_target_vpn = || -> Result<String> {
        if let Some(v) = opt_str(args, "vpn") {
            return Ok(v.to_string());
        }
        if let Some(client) = opt_str(args, "client") {
            let inv = load_inventory(ctx.workspace, Some(&root)).unwrap_or_default();
            if let Some(v) = inv
                .iter()
                .find(|d| {
                    d.client
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(client))
                        && d.vpn.is_some()
                })
                .and_then(|d| d.vpn.clone())
            {
                return Ok(v);
            }
            return Ok(format!("wg-{}", client.trim().to_ascii_lowercase()));
        }
        Err(ToolError::BadArguments(
            "informe `vpn` ou `client` para a operação de VPN".into(),
        ))
    };

    match action.as_str() {
        "switch" | "up" => {
            let target = resolve_target_vpn()?;
            let msg = ensure_exclusive_wireguard_vpn(&target, ctx.workspace, &root)
                .map_err(ToolError::Failed)?;
            Ok(msg)
        }
        "down" => {
            let profiles = list_wireguard_profiles(ctx.workspace, Some(&root));
            let targets = if opt_str(args, "vpn").is_some() || opt_str(args, "client").is_some() {
                vec![resolve_target_vpn()?]
            } else {
                detect_active_wireguard_tunnels()
            };
            if targets.is_empty() {
                return Ok("nenhum túnel WireGuard ativo no momento".into());
            }
            let mut msgs = Vec::new();
            for t in targets {
                let p_path = profiles
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(&t))
                    .map(|p| p.path.as_path());
                msgs.push(run_wg_tunnel_down(&t, p_path).map_err(ToolError::Failed)?);
            }
            Ok(msgs.join(" · "))
        }
        _ => {
            let system = system_wireguard_tunnels();
            let mut active = detect_active_wireguard_tunnels();
            for t in &system {
                if !active.iter().any(|a| a.eq_ignore_ascii_case(&t.name)) {
                    active.push(t.name.clone());
                }
            }
            let profiles = list_wireguard_profiles(ctx.workspace, Some(&root));
            let mut lines = Vec::new();
            lines.push(format!(
                "## WireGuard VPN Status\n- **Túneis ativos agora:** {}",
                if active.is_empty() {
                    "nenhum".into()
                } else {
                    active.join(", ")
                }
            ));
            // Tunnels the OS has up (the WireGuard app included), with what
            // they route: the answer to "which tunnel reaches X".
            if !system.is_empty() {
                lines.push("- **Túneis no sistema (rotas que levam):**".into());
                for t in &system {
                    lines.push(format!(
                        "  - **{}** ({}) → {}",
                        t.name,
                        t.address.as_deref().unwrap_or("-"),
                        if t.routes.is_empty() {
                            "nenhuma rota".to_string()
                        } else {
                            t.routes.join(", ")
                        }
                    ));
                }
            }
            if let Some(host) = opt_str(args, "host") {
                lines.push(match tunnel_for(&system, host) {
                    Some((name, route)) => {
                        format!("- **{host}** sai pelo túnel **{name}** (rota `{route}`).")
                    }
                    None => format!(
                        "- **{host}** não está em nenhuma rota de túnel WireGuard ativo: sai pela rota padrão. Um host de outro túnel que alcance essa rede serve de `jump_host` no inventário."
                    ),
                });
            }
            if profiles.is_empty() {
                lines.push("- **Perfis salvos:** nenhum (use `net_inventory(action=\"save_vpn\", vpn=\"wg-cliente\", vpn_config=\"...\")` para salvar)".into());
            } else {
                lines.push("- **Perfis salvos:**".into());
                for p in profiles {
                    let is_on = active.iter().any(|a| a.eq_ignore_ascii_case(&p.name));
                    lines.push(format!(
                        "  - **{}** [{}] — Address: `{}` · AllowedIPs: `[{}]` · Endpoint: `{}`",
                        p.name,
                        if is_on { "ATIVO" } else { "inativo" },
                        p.address.as_deref().unwrap_or("-"),
                        p.allowed_ips.join(", "),
                        p.endpoint.as_deref().unwrap_or("-")
                    ));
                }
            }
            Ok(lines.join("\n"))
        }
    }
}

fn banner_requests_username(text: &str) -> bool {
    let tail = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    tail.ends_with("username:")
        || tail.ends_with("login:")
        || tail.ends_with("user:")
        || tail.ends_with("user name:")
        || tail.ends_with("login as:")
}

fn banner_requests_password(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let tail = lower
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .unwrap_or("");
    tail.contains("password:") || tail.contains("passphrase")
}

/// What ends a login step: a credential question, or a prompt alone on
/// the last line (`R1#`, `<HW>`, `[~HW]`, `[admin@MK] >`, `FGT60E #`,
/// `MA5800-X7(config)#`, `user@host:~$`). Anchored at the end of the text
/// and of the line: a banner/MOTD with `#` or `>` in a sentence
/// (`Welcome to router #1 > authorized use only`) or a row of `#####` is
/// not a prompt.
const LOGIN_EXPECT: &str = r"(?im)((user\s*name|username|login|login as|user|password|passphrase[^\n]*)\s*:|^[^\s#>$%]*\w\S*( ?\([^)\n]*\))?\s?[>#$%]|^\[[^\]\n]+\])\s*\z";

/// The prompt is the user (non-privileged) mode of a vendor with
/// `enable`/`super`: `R1>`, `ZXAN>`, `MA5800-X7>`, `User>`; Huawei VRP
/// `<HW>`.
fn in_user_mode(vendor: Vendor, prompt: &str) -> bool {
    let p = prompt.trim();
    match vendor {
        Vendor::HuaweiVrp => p.starts_with('<') && p.ends_with('>'),
        _ => vendor.profile().enable.is_some() && p.ends_with('>') && !p.starts_with('<'),
    }
}

/// `via ssh a cliente/core-1 (10.0.0.1, vendor=…, role=…)`: the part of
/// `net_connect`'s first line after the id and state.
fn connect_summary(dev: &DeviceEntry) -> String {
    format!(
        "via {} a {} ({}, vendor={}, role={}{}{})",
        dev.transport.as_str(),
        dev.display_qualified_name(),
        dev.serial_port.as_deref().unwrap_or(&dev.host),
        dev.vendor.as_str(),
        dev.role.as_str(),
        dev.site
            .as_deref()
            .map(|s| format!(", site={s}"))
            .unwrap_or_default(),
        dev.vpn
            .as_deref()
            .map(|v| format!(", vpn={v}"))
            .unwrap_or_default(),
    )
}

/// The endpoint a `net_connect` session is logged in to: a later call with
/// the same key reuses it (see [`terminal::live_device_session`]). Client
/// and VPN are in it, so one private IP at two clients never shares a
/// session; the vendor too, so its commands are prepared the same way.
fn login_key(dev: &DeviceEntry) -> String {
    format!(
        "{}|{}:{}|{}|{:?}|{:?}|{:?}|{}",
        dev.transport.as_str(),
        dev.serial_port
            .as_deref()
            .unwrap_or(&dev.host)
            .trim()
            .to_ascii_lowercase(),
        dev.port,
        dev.user.trim(),
        dev.jump_host.as_deref().map(str::trim),
        dev.client.as_deref().map(str::to_ascii_lowercase),
        dev.vpn.as_deref().map(str::to_ascii_lowercase),
        dev.vendor.as_str(),
    )
}

fn net_connect(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let mut dev = resolve_connect_device(args, ctx)?;
    let root = zerith_core::Paths::resolve().root().to_path_buf();

    // A live session to this device: no second login (2-10 s on a
    // Huawei/OLT). A live session means its VPN is the active one
    // (switching closes the others), so the tunnel step is skipped too.
    if !args["new_session"].as_bool().unwrap_or(false) {
        if let Some((id, out)) = terminal::live_device_session(&login_key(&dev), exec) {
            return Ok(format!(
                "{id} conectado {}\n[reused live session {id}, no new login: the CLI is in the \
                 mode it was left in (see the prompt); new_session=true logs in again]\n{out}",
                connect_summary(&dev)
            ));
        }
    }

    // Automatic exclusive WireGuard VPN switch before connecting if device has a VPN assigned
    let auto_vpn = args["auto_vpn"].as_bool().unwrap_or(true);
    let mut vpn_status_note = String::new();
    if auto_vpn {
        if let Some(vpn_name) = dev.vpn.as_deref().filter(|s| !s.trim().is_empty()) {
            let msg = ensure_exclusive_wireguard_vpn(vpn_name, ctx.workspace, &root)
                .map_err(ToolError::Failed)?;
            vpn_status_note = format!("[VPN: {msg}]\n");
        }
    }

    let cmd = build_connect_command(&dev).map_err(ToolError::BadArguments)?;
    let mut secrets = Vec::new();
    let direct_password = opt_str(args, "password").map(str::to_string);
    let password = if let Some(ref direct_pw) = direct_password {
        // Typed here, not from the vault: masked by value from now on too.
        zerith_core::secrets::remember_known(direct_pw);
        secrets.push(direct_pw.clone());
        Some(direct_pw.clone())
    } else if let Some(secret_name) = dev.secret_ref.as_deref() {
        let val = zerith_core::secrets::get_secret(secret_name).map_err(|e| {
            ToolError::Failed(format!(
                "segredo `{secret_name}` não encontrado no cofre ({e}); peça: zerith secret set {secret_name}"
            ))
        })?;
        secrets.push(val.clone());
        Some(val)
    } else {
        None
    };
    let direct_enable = opt_str(args, "enable_password").map(str::to_string);
    if let Some(pw) = &direct_enable {
        zerith_core::secrets::remember_known(pw);
        secrets.push(pw.clone());
    }
    let enable_password = match dev.enable_secret_ref.as_deref() {
        _ if direct_enable.is_some() => direct_enable.clone(),
        Some(name) => {
            let val = zerith_core::secrets::get_secret(name).map_err(|e| {
                ToolError::Failed(format!(
                    "segredo `{name}` não encontrado no cofre ({e}); peça: zerith secret set {name}"
                ))
            })?;
            secrets.push(val.clone());
            Some(val)
        }
        None => None,
    };

    let secs = args["timeout_secs"].as_u64().unwrap_or(25).clamp(5, 120);
    let disable_paging = args["disable_paging"].as_bool().unwrap_or(true);
    let re = Regex::new(LOGIN_EXPECT).ok();

    let open_timeout = if dev.transport == DeviceTransport::Serial {
        Duration::from_secs(secs.min(3))
    } else {
        Duration::from_secs(secs)
    };

    let open = |cmd: &str, dev: &DeviceEntry, secrets: Vec<String>| {
        terminal::open_with_meta(
            OpenSpec {
                command: cmd,
                cwd: ctx.workspace,
                expect: re.as_ref(),
                timeout_dur: open_timeout,
                auto_page: true,
                secrets,
                vendor: Some(dev.vendor.as_str().into()),
                device: Some(dev.display_qualified_name()),
                host: Some(dev.serial_port.clone().unwrap_or_else(|| dev.host.clone())),
                role: Some(dev.role.as_str().into()),
                client: dev.client.clone(),
                vpn: dev.vpn.clone(),
                transport: Some(dev.transport.as_str().into()),
                login_key: Some(login_key(dev)),
            },
            exec,
        )
    };
    let (mut id, mut banner, mut alive) = open(&cmd, &dev, secrets.clone())?;
    // An old device that offers only ssh-rsa / sha1 / cbc: OpenSSH refused
    // before any login. Reopen once with the legacy options and keep the
    // flag, instead of leaving the model to rebuild SSH by hand.
    let mut device_note = String::new();
    if !alive
        && dev.transport == DeviceTransport::Ssh
        && !dev.legacy_ssh
        && ssh_needs_legacy(&banner)
    {
        let _ = terminal::close_terminal(&id);
        dev.legacy_ssh = true;
        let legacy_cmd = build_connect_command(&dev).map_err(ToolError::BadArguments)?;
        (id, banner, alive) = open(&legacy_cmd, &dev, secrets.clone())?;
        device_note.push_str(&format!(
            "[legacy ssh: {} offers only old algorithms (ssh-rsa/sha1); reconnected with \
             legacy_ssh and saved it in the inventory]\n",
            dev.host
        ));
        if let Some(saved) = keep_in_inventory(&root, &dev) {
            device_note.push_str(&saved);
        }
    }

    // The pre-login banner names another vendor than the inventory: the
    // device at this address was replaced (name and IP kept). Checked
    // before anything is typed: the old vendor's login (RouterOS `user+ct`)
    // would fail on the new box. Reopen as the device it is, say so, and
    // keep the vendor it now shows.
    if let Some((seen, note)) = swapped_device(&dev, &banner) {
        dev.vendor = seen;
        if dev.transport != DeviceTransport::Serial {
            let _ = terminal::close_terminal(&id);
            let fixed = build_connect_command(&dev).map_err(ToolError::BadArguments)?;
            (id, banner, alive) = open(&fixed, &dev, secrets.clone())?;
        }
        device_note.push_str(&note);
        device_note.push('\n');
        if let Some(saved) = keep_in_inventory(&root, &dev) {
            device_note.push_str(&saved);
        }
    }

    // 1. On Serial Console, an already-booted router often stays silent until an initial Enter (\r) is sent.
    if alive
        && dev.transport == DeviceTransport::Serial
        && (banner.trim().is_empty()
            || banner.contains("[tempo esgotado")
            || banner.contains("[sem saída"))
    {
        let (wake_out, wake_alive) = terminal::send_session_command(
            "net_connect",
            &id,
            Some(""),
            None,
            true,
            re.as_ref(),
            Duration::from_secs(4),
            true,
            exec,
        )?;
        alive = wake_alive;
        if !wake_out.is_empty() {
            banner = wake_out;
        }
    }

    // 2. On Telnet / Serial Console, handle automatic `Username:` / `login:` prompt before `Password:`.
    if alive && banner_requests_username(&banner) && !dev.user.trim().is_empty() {
        let (after_user, user_alive) = terminal::send_session_command(
            "net_connect",
            &id,
            Some(&login_user(&dev, dev.user.trim())),
            None,
            true,
            re.as_ref(),
            Duration::from_secs(secs),
            true,
            exec,
        )?;
        alive = user_alive;
        if !after_user.is_empty() {
            banner.push('\n');
            banner.push_str(&after_user);
        }
    }

    // 3. Handle `Password:` / `Passphrase:` prompt automatically.
    if alive && banner_requests_password(&banner) && password.is_some() {
        let (after_pw, pw_alive) = terminal::send_session_command(
            "net_connect",
            &id,
            None,
            password,
            true,
            None,
            Duration::from_secs(secs),
            true,
            exec,
        )?;
        alive = pw_alive;
        if !after_pw.is_empty() {
            banner.push('\n');
            banner.push_str(&after_pw);
        }
    }

    let logged_in =
        alive && !banner_requests_username(&banner) && !banner_requests_password(&banner);
    // 3b. The session's exact prompt (netmiko `find_prompt`, MIT): ends
    // each command on vendors without an end marker (RouterOS/Linux have
    // one and a prompt that changes with the path).
    let mut prompt = None;
    if logged_in && dev.vendor.profile().end_marker.is_none() {
        prompt = terminal::learn_prompt(&id, exec)?;
        if let Some(p) = &prompt {
            banner.push_str(&format!("\n[session prompt: {p}]"));
        }
    }

    // 3c. User mode (`R1>`, `ZXAN>`, `<HW>`): `enable`/`super` and the
    // vault's enable password when asked. Idea from netmiko's `enable()`
    // (MIT). Huawei VRP's `<HW>` is every user's view and `generic` may
    // not know `enable`: only when the inventory gave an enable secret.
    if prompt
        .as_deref()
        .is_some_and(|p| in_user_mode(dev.vendor, p))
    {
        let wanted =
            enable_password.is_some() || !matches!(dev.vendor, Vendor::HuaweiVrp | Vendor::Generic);
        if let (true, Some(cmd)) = (wanted, dev.vendor.profile().enable) {
            let (out, still) = terminal::send_session_command(
                "net_connect",
                &id,
                Some(cmd),
                None,
                true,
                re.as_ref(),
                Duration::from_secs(8),
                true,
                exec,
            )?;
            alive = still;
            let mut note = format!("\n[{cmd}]\n{out}");
            if alive && banner_requests_password(&out) {
                match enable_password {
                    Some(pw) => {
                        let (after, still) = terminal::send_session_command(
                            "net_connect",
                            &id,
                            None,
                            Some(pw),
                            true,
                            re.as_ref(),
                            Duration::from_secs(8),
                            true,
                            exec,
                        )?;
                        alive = still;
                        note.push('\n');
                        note.push_str(&after);
                    }
                    None => {
                        // Nothing to type: leave the question with Ctrl+C.
                        let _ = terminal::interrupt_terminal(&id);
                        note.push_str(&format!(
                            "\n[`{cmd}` asked for a password and the device has no \
                             enable_secret_ref in the inventory; the session stays in user mode]"
                        ));
                    }
                }
            }
            banner.push_str(&note);
        }
    }

    // 4. Disable CLI pagination automatically once logged in.
    if alive
        && disable_paging
        && !banner_requests_username(&banner)
        && !banner_requests_password(&banner)
    {
        if let Some(paging_cmd) = dev.vendor.disable_paging_cmd() {
            let (pg_out, pg_alive) = terminal::send_session_command(
                "net_connect",
                &id,
                Some(paging_cmd),
                None,
                true,
                None,
                Duration::from_secs(8),
                true,
                exec,
            )?;
            alive = pg_alive;
            if !pg_out.is_empty() {
                banner.push_str(&format!("\n[paginação desativada: {paging_cmd}]\n{pg_out}"));
            }
        }
    }

    // 5. Auto-Learn: if `remember` is true (or `client` was specified on an ad-hoc connection),
    // automatically save the device in inventory.toml and its password in the OS vault!
    let remember = args["remember"]
        .as_bool()
        .unwrap_or_else(|| opt_str(args, "device").is_none() && dev.client.is_some());
    if alive && remember {
        if let Some(ref pw) = direct_password {
            let s_name = dev
                .secret_ref
                .clone()
                .unwrap_or_else(|| derive_secret_ref_name(dev.client.as_deref(), &dev.name));
            if zerith_core::secrets::set_secret(&s_name, pw).is_ok() {
                dev.secret_ref = Some(s_name);
            }
        }
        if let Some(ref pw) = direct_enable {
            let s_name = dev.enable_secret_ref.clone().unwrap_or_else(|| {
                format!(
                    "{}_enable",
                    derive_secret_ref_name(dev.client.as_deref(), &dev.name)
                )
            });
            if zerith_core::secrets::set_secret(&s_name, pw).is_ok() {
                dev.enable_secret_ref = Some(s_name);
            }
        }
        let inv_path = root.join("inventory.toml");
        if upsert_inventory_device(&inv_path, dev.clone()).is_ok() {
            banner.push_str(&format!(
                "\n[inventário: `{}` salvo automaticamente em {}]",
                dev.display_qualified_name(),
                inv_path.display()
            ));
        }
    }

    // A session that drops later is reopened on the same device. A password
    // typed in this call is never kept: only the vault entry it may have
    // been saved to above; without one the session is not reopened.
    if alive && (direct_password.is_none() || dev.secret_ref.is_some()) {
        let mut again = args.clone();
        if let Some(o) = again.as_object_mut() {
            o.remove("password");
            o.insert("remember".into(), Value::Bool(false));
            if direct_password.is_some() {
                o.insert("secret_ref".into(), json!(dev.secret_ref));
            }
            // The enable password typed here goes too; its vault entry, if
            // `remember` made one, comes back on the reopen.
            o.remove("enable_password");
            if let Some(r) = &dev.enable_secret_ref {
                o.insert("enable_secret_ref".into(), json!(r));
            }
        }
        terminal::remember_reopen(&id, again);
    }

    if let Some(note) = host_key_changed_note(&banner, &dev.host, dev.port) {
        banner.push('\n');
        banner.push_str(&note);
    }
    // The session died before a prompt: say which tunnel the target (or its
    // jump) sits behind, so "cannot reach" starts from the routing, not from
    // rebuilding SSH by hand.
    // Only when the login never reached a prompt: a session that logged in
    // and closed later had no routing problem.
    if !logged_in && !alive && dev.transport != DeviceTransport::Serial {
        if let Some(note) = reach_note(&dev) {
            banner.push('\n');
            banner.push_str(&note);
        }
    }

    // "conectado" only when the session is still up: a session that died
    // before a prompt read as a success and sent the model chasing routes.
    let state = match (alive, logged_in) {
        (true, _) => "conectado",
        (false, true) => "conectou e a sessão caiu",
        (false, false) => "NÃO conectou",
    };
    Ok(format!(
        "{vpn_status_note}{device_note}{id} {state} {}{}\n{banner}",
        connect_summary(&dev),
        if alive { "" } else { " — sessão encerrou" }
    ))
}

/// Saves a correction `net_connect` learned (legacy ssh, the vendor of a
/// replaced device) on an inventory device. Only a device that is already
/// in the inventory: an ad-hoc connection is saved by `remember`.
fn keep_in_inventory(root: &Path, dev: &DeviceEntry) -> Option<String> {
    let path = root.join("inventory.toml");
    let raw = std::fs::read_to_string(&path).ok()?;
    let known = parse_inventory(&raw).ok()?;
    if !known
        .iter()
        .any(|d| d.composite_key() == dev.composite_key())
    {
        return None;
    }
    upsert_inventory_device(&path, dev.clone()).ok().map(|_| {
        format!(
            "[inventário atualizado: `{}`]\n",
            dev.display_qualified_name()
        )
    })
}

/// Before typing into terminal `id`: a `net_connect` session of this
/// conversation that dropped (ssh timeout, idle reap, the previous turn's
/// device rebooted) is opened again on the same device and keeps its id, so
/// the model's next call just works. Returns the note to put on top of the
/// result; `None` when the terminal is alive or cannot be reopened (the
/// send then fails with the list of open terminals). Idea from Hermes
/// Agent's `process_registry.py` (MIT): a session's processes outlive the
/// call that started them.
pub(crate) fn reopen_if_dropped(
    id: &str,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<Option<String>> {
    let Some(mut args) = terminal::reopen_args(id, exec.host.session().as_deref()) else {
        return Ok(None);
    };
    // A fresh login: reusing another live session here would rename it to
    // `id` and take away the id the model knows it by.
    if let Some(o) = args.as_object_mut() {
        o.insert("new_session".into(), Value::Bool(true));
    }
    let out = net_connect(&args, ctx, exec).map_err(|e| {
        ToolError::Failed(format!(
            "terminal {id} tinha caído e não reabriu ({e}); chame net_connect de novo"
        ))
    })?;
    let Some(new_id) = out.lines().find_map(|l| {
        l.split_whitespace()
            .next()
            .filter(|w| w.starts_with("term-"))
    }) else {
        return Ok(None);
    };
    terminal::rename_terminal(new_id, id);
    Ok(Some(format!(
        "[terminal {id} reaberto: a sessão anterior tinha caído]\n"
    )))
}

/// `commands` items: a string, or `{"cmd": "...", "timeout_secs": N}` for a
/// command with its own deadline.
fn batch_items(args: &Value) -> Vec<(String, Option<u64>)> {
    args["commands"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some((s.trim().to_string(), None)),
                    _ => Some((
                        v["cmd"].as_str()?.trim().to_string(),
                        v["timeout_secs"].as_u64(),
                    )),
                })
                .filter(|(s, _)| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Commands a device refused, by vendor (or by session when the vendor is
/// unknown): the next send of one, to that device or another of the same
/// vendor, gets a note saying so. A note, not a block (the device may have
/// changed mode since, or run another release).
static REFUSED: Mutex<Option<HashMap<String, HashMap<String, &'static str>>>> = Mutex::new(None);

/// Where the vendor-scoped refusals survive a restart: one small JSON in
/// the data root (`refused-commands.json`). Session-scoped ones stay in
/// memory: a session id means nothing after a restart.
fn refused_file() -> std::path::PathBuf {
    zerith_core::Paths::resolve()
        .root
        .join("refused-commands.json")
}

/// The fixed label for a stored reason (the map holds `&'static str`).
fn refused_label(saved: &str) -> &'static str {
    const KNOWN: &[&str] = &[
        "comando inválido",
        "comando incompleto",
        "comando ambíguo",
        "comando desconhecido",
        "parâmetros em excesso (OLT)",
        "erro de parâmetro (OLT)",
        "comando não reconhecido",
        "comando não reconhecido (VRP)",
        "comando incompleto (VRP)",
        "parâmetro inválido (VRP)",
        "erro de sintaxe",
        "comando inválido (RouterOS)",
        "erro de sintaxe (FortiOS)",
        "comando não encontrado (shell)",
    ];
    KNOWN
        .iter()
        .copied()
        .find(|k| *k == saved)
        .unwrap_or("recusado antes")
}

/// Loads the saved vendor refusals into the map, once per process.
fn refused_load(map: &mut HashMap<String, HashMap<String, &'static str>>) {
    let Ok(text) = std::fs::read_to_string(refused_file()) else {
        return;
    };
    let Ok(saved) = serde_json::from_str::<HashMap<String, HashMap<String, String>>>(&text) else {
        return;
    };
    for (scope, cmds) in saved.into_iter().filter(|(s, _)| s.starts_with("vendor:")) {
        let slot = map.entry(scope).or_default();
        for (cmd, why) in cmds {
            slot.entry(cmd).or_insert_with(|| refused_label(&why));
        }
    }
}

/// Writes the vendor scopes back. Best effort: a failed write only means
/// the note starts over after a restart.
fn refused_save(map: &HashMap<String, HashMap<String, &'static str>>) {
    let vendors: HashMap<&String, &HashMap<String, &'static str>> = map
        .iter()
        .filter(|(s, _)| s.starts_with("vendor:"))
        .collect();
    if let Ok(text) = serde_json::to_string_pretty(&vendors) {
        let path = refused_file();
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn refused_key(cmd: &str) -> String {
    cmd.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whose memory a session uses: its vendor's, shared by the sessions of
/// that vendor, else its own.
fn refused_scope(id: &str) -> String {
    terminal::terminal_meta(id)
        .and_then(|(v, _, _)| v)
        .map(|v| format!("vendor:{v}"))
        .unwrap_or_else(|| format!("session:{id}"))
}

/// Why a device of this session's vendor already refused `cmd`, if one did.
pub(crate) fn refused_before(id: &str, cmd: &str) -> Option<&'static str> {
    let mut guard = REFUSED.lock().ok()?;
    let map = guard.get_or_insert_with(|| {
        let mut m = HashMap::new();
        refused_load(&mut m);
        m
    });
    map.get(&refused_scope(id))?.get(&refused_key(cmd)).copied()
}

pub(crate) fn remember_refused(id: &str, cmd: &str, why: &'static str) {
    if let Ok(mut guard) = REFUSED.lock() {
        let map = guard.get_or_insert_with(|| {
            let mut m = HashMap::new();
            refused_load(&mut m);
            m
        });
        let scope = refused_scope(id);
        let fresh = map
            .entry(scope.clone())
            .or_default()
            .insert(refused_key(cmd), why)
            .is_none();
        if fresh && scope.starts_with("vendor:") {
            refused_save(map);
        }
    }
}

fn terminal_batch(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let id = str_arg(args, "id")?;
    let items = batch_items(args);
    if items.is_empty() {
        return Err(ToolError::BadArguments(
            "commands precisa ter ao menos um comando".into(),
        ));
    }
    let reopened = reopen_if_dropped(id, ctx, exec)?;
    let cmds: Vec<&String> = items.iter().map(|(c, _)| c).collect();
    let stop_on_error = args["stop_on_error"].as_bool().unwrap_or(true);
    let auto_page = args["auto_page"].as_bool().unwrap_or(true);
    let parse = args["parse"].as_bool().unwrap_or(false);
    let per_cmd_secs = args["timeout_secs"].as_u64().unwrap_or(20).clamp(2, 300);
    let vendor = terminal::terminal_meta(id)
        .and_then(|(v, _, _)| v)
        .and_then(|v| Vendor::parse(&v))
        .unwrap_or_default();
    let mut paging_off = false;

    let mut sections = Vec::with_capacity(cmds.len());
    for (idx, (cmd, own_secs)) in items.iter().enumerate() {
        let explicit = own_secs.or(args["timeout_secs"].as_u64());
        let secs = explicit
            .unwrap_or_else(|| slow_command_secs(vendor, cmd).unwrap_or(per_cmd_secs))
            .clamp(2, 300);
        if exec.cancel.is_cancelled() {
            sections.push(format!(
                "### [{}/{}] {cmd}\n[cancelado]",
                idx + 1,
                cmds.len()
            ));
            break;
        }
        let (sent, adjusted) = match prepare_network_command(vendor, cmd) {
            Ok(p) => p,
            Err(why) => {
                sections.push(format!("### {cmd}\n[não enviado pelo Zerith: {why}]"));
                continue;
            }
        };
        let (out, alive) = terminal::send_session_command_with(
            "terminal_batch",
            id,
            Some(&sent),
            None,
            true,
            None,
            Duration::from_secs(secs),
            auto_page,
            true,
            exec,
        )?;
        let mut note = adjusted.map(|n| format!("{n}\n")).unwrap_or_default();
        let refused = has_cli_error(&out);
        if let Some(why) = refused {
            if let Some(before) = refused_before(id, &sent) {
                note.push_str(&format!(
                    "[repetido: um equipamento deste fabricante já recusou este comando ({before}); \
                     consulte a skill do fabricante ou troque o comando em vez de reenviar]\n"
                ));
            }
            remember_refused(id, &sent, why);
        }
        // The template is picked by what the model typed: RouterOS's
        // `without-paging` lands after `print` and would miss the index row.
        let shown = if parse {
            crate::textfsm::render(vendor.as_str(), cmd, &out)
        } else {
            out.clone()
        };
        sections.push(format!("### {sent}\n{note}{shown}"));
        if !alive {
            sections.push("[sessão encerrou durante o lote]".into());
            break;
        }
        // Output still pending: the next command would get it.
        if out.contains(terminal::UNSYNCED_NOTE) {
            sections.push(format!(
                "[lote interrompido no comando {}/{}: a sessão não voltou ao prompt]",
                idx + 1,
                cmds.len()
            ));
            break;
        }
        // The pager showed up: paging was never turned off on this session
        // (opened by terminal_open, or the login skipped it). Turn it off
        // once so the rest of the batch comes in one piece.
        if !paging_off && out.contains(terminal::PAGED_NOTE) {
            if let Some(pg) = vendor.disable_paging_cmd() {
                paging_off = true;
                terminal::send_session_command(
                    "terminal_batch",
                    id,
                    Some(pg),
                    None,
                    true,
                    None,
                    Duration::from_secs(8),
                    true,
                    exec,
                )?;
                sections.push(format!("[paginação desativada pelo Zerith: {pg}]"));
            }
        }
        if let Some(err_kind) = refused {
            if stop_on_error {
                sections.push(format!(
                    "[lote interrompido no comando {}/{}: {err_kind}]",
                    idx + 1,
                    cmds.len()
                ));
                break;
            }
        }
    }
    Ok(format!(
        "{}{}",
        reopened.unwrap_or_default(),
        sections.join("\n\n")
    ))
}

fn load_config_input(raw: &str, workspace: &Path) -> String {
    if !raw.contains('\n') && raw.len() < 512 {
        let candidate = if Path::new(raw).is_absolute() {
            std::path::PathBuf::from(raw)
        } else {
            workspace.join(raw)
        };
        if let Ok(text) = std::fs::read_to_string(&candidate) {
            return text;
        }
    }
    raw.to_string()
}

fn load_config_input_checked(raw: &str, ctx: &CallCtx<'_>) -> Result<String> {
    if !raw.contains('\n') && raw.len() < 512 {
        let candidate = ctx.resolve(raw);
        match ctx
            .policy
            .check_tool("read_file", &Action::Read(candidate.clone()))
        {
            zerith_security::Verdict::Allow => {}
            zerith_security::Verdict::Deny(r) => return Err(ToolError::Denied(r)),
            zerith_security::Verdict::Ask(r) => {
                return Err(ToolError::Denied(format!("aprovação necessária: {r}")))
            }
        }
        if let Ok(text) = std::fs::read_to_string(&candidate) {
            return Ok(text);
        }
    }
    Ok(raw.to_string())
}

fn detect_config_vendor(before: &str, after: &str) -> Vendor {
    let sample = format!("{before}\n{after}");
    let lower = sample.to_ascii_lowercase();
    if lower.contains("smartax")
        || lower.contains("ma5600")
        || lower.contains("ma5800")
        || lower.contains("ont-lineprofile")
        || lower.contains("ont-srvprofile")
        || lower.contains("dba-profile")
        || lower.contains("interface gpon ")
    {
        Vendor::HuaweiOlt
    } else if lower.contains("zxa10")
        || lower.contains("gpon-olt_")
        || lower.contains("gpon-onu_")
        || lower.contains("pon-onu-mng ")
    {
        Vendor::ZteOlt
    } else if lower.contains("an5516")
        || lower.contains("an6000")
        || lower.contains("fiberhome")
        || lower.contains("set whitelist phy_addr")
    {
        Vendor::FiberHomeOlt
    } else if lower.contains("parks") || lower.contains("fiberlink") {
        Vendor::ParksOlt
    } else if lower.contains("dmos")
        || lower.contains("dmswitch")
        || lower.contains("datacom")
        || lower.contains("dot1q vlan ")
    {
        Vendor::Datacom
    } else if lower.contains("radio.1.mode=") || lower.contains("wireless.1.ssid=") {
        Vendor::UbiquitiAirOs
    } else if lower.contains("pve-cluster")
        || lower.contains("pveversion")
        || lower.contains("proxmox")
    {
        Vendor::Proxmox
    } else if lower.contains("vyos")
        || lower.contains("show configuration commands")
        || lower.contains("set interfaces ethernet ")
        || lower.contains("set protocols bgp ")
    {
        Vendor::VyOS
    } else if lower.contains("arista") || lower.contains("transceiver qsfp default-mode") {
        Vendor::AristaEos
    } else if lower.contains("sysname ")
        || lower.contains("display current-configuration")
        || lower.contains("screen-length ")
        || lower.contains("\n undo ")
        || lower.contains("route-policy ")
    {
        Vendor::HuaweiVrp
    } else if lower.contains("/interface ")
        || lower.contains("/ip route")
        || lower.contains("/routing bgp")
        || lower.contains("/ip firewall")
    {
        Vendor::MikrotikRouterOs
    } else if lower.contains("config system ")
        || (lower.contains("config ")
            && (lower.contains("\nnext")
                || lower.contains("\nend")
                || lower.contains("    edit ")
                || lower.contains("  edit ")))
    {
        Vendor::FortinetFortiOs
    } else if ((lower.contains("interfaces {")
        || lower.contains("protocols {")
        || lower.contains("routing-options {")
        || lower.contains("security {")
        || lower.contains("policy-options {")
        || lower.contains("system {"))
        && lower.contains('}'))
        || lower.contains("set interfaces ")
        || lower.contains("set routing-options ")
        || lower.contains("set security ")
    {
        Vendor::JuniperJunos
    } else if lower.contains("platform hardware qfp") || lower.contains("ios-xe") {
        Vendor::CiscoIosXe
    } else {
        Vendor::CiscoIos
    }
}

fn is_volatile_config_line(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed == "!" || trimmed == "#" {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.starts_with('!') || trimmed.starts_with('#') {
        return true;
    }
    lower.starts_with("ntp clock-period ")
        || lower.starts_with("building configuration")
        || lower.starts_with("current configuration :")
        || lower.starts_with("version ")
        || lower.starts_with("/*")
        || matches!(lower.as_str(), "end" | "return" | "quit" | "exit")
}

fn is_stanza_header(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "interface ",
        "router ",
        "ip vrf ",
        "vrf definition ",
        "route-map ",
        "route-policy ",
        "ip access-list ",
        "ipv6 access-list ",
        "ip prefix-list ",
        "ipv6 prefix-list ",
        "acl ",
        "line ",
        "bgp ",
        "ospf ",
        "isis ",
        "mpls",
        "vlan ",
        "user-interface ",
        "aaa",
        "address-family ",
        " ipv4-family ",
        "ipv4-family ",
        "policy-based-route ",
        "crypto ",
        "/",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn split_config_tokens_preserving_quotes(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escape = false;
    for ch in line.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            cur.push(ch);
            escape = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
            continue;
        }
        if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_secret_key_name(low: &str) -> bool {
    matches!(
        low,
        "password"
            | "passwd"
            | "secret"
            | "cipher"
            | "pre-shared-key"
            | "preshared-key"
            | "psk"
            | "psksecret"
            | "md5"
            | "md5-key"
            | "authentication-key"
            | "encrypted-password"
            | "key-string"
            | "passphrase"
            | "community"
            | "auth-key"
            | "priv-key"
            | "authentication-password"
            | "encryption-password"
            | "private-key"
            | "secret-key"
            | "api-key"
            | "token"
    )
}

/// Optional on-demand secret sanitizer (only runs when the user explicitly sets
/// `sanitize_secrets: true` for sharing reports externally; never enabled by default).
pub fn sanitize_config_line_on_demand(line: &str) -> String {
    let tokens = split_config_tokens_preserving_quotes(line);
    if tokens.is_empty() {
        return line.to_string();
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut mask_rest = false;
    let mut skip_type_digit = false;
    for tok in &tokens {
        if mask_rest {
            let low = tok.to_ascii_lowercase();
            if skip_type_digit
                && ((tok.len() == 1 && tok.chars().all(|c| c.is_ascii_digit()))
                    || matches!(
                        low.as_str(),
                        "cipher" | "simple" | "encrypted" | "enc" | "ascii-text" | "hexadecimal"
                    ))
            {
                out.push(tok.clone());
                skip_type_digit = false;
                continue;
            }
            out.push("<REDACTED>".to_string());
            break;
        }
        if let Some((k, v)) = tok.split_once('=') {
            let k_low = k.trim_start_matches('-').to_ascii_lowercase();
            if is_secret_key_name(&k_low) && !v.is_empty() {
                if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
                    out.push(format!("{k}=\"<REDACTED>\""));
                } else {
                    out.push(format!("{k}=<REDACTED>"));
                }
                continue;
            }
        }
        let low = tok.to_ascii_lowercase();
        if is_secret_key_name(&low) {
            out.push(tok.clone());
            mask_rest = true;
            skip_type_digit = true;
        } else {
            out.push(tok.clone());
        }
    }
    out.join(" ")
}

fn is_ordered_stanza(stanza: &str) -> bool {
    let low = stanza.to_ascii_lowercase();
    low.contains("access-list")
        || low.starts_with("acl ")
        || low.contains(" acl ")
        || low.contains("route-map")
        || low.contains("route-policy")
        || low.contains("prefix-list")
        || low.contains("policy-statement")
        || low.contains("/ip firewall")
        || low.contains("/ipv6 firewall")
        || low.contains("config firewall")
        || low.contains("security policies")
        || low.contains("policy-based-route")
}

fn ensure_stanza(
    order: &mut Vec<String>,
    map: &mut std::collections::HashMap<String, Vec<String>>,
    stanza: String,
) {
    if let std::collections::hash_map::Entry::Vacant(e) = map.entry(stanza) {
        order.push(e.key().clone());
        e.insert(Vec::new());
    }
}

fn push_stanza_line(
    order: &mut Vec<String>,
    map: &mut std::collections::HashMap<String, Vec<String>>,
    stanza: &str,
    line: String,
    preserve_dups: bool,
) {
    if let std::collections::hash_map::Entry::Vacant(e) = map.entry(stanza.to_string()) {
        order.push(e.key().clone());
        e.insert(Vec::new());
    }
    let entry = map.entry(stanza.to_string()).or_default();
    if preserve_dups || !entry.contains(&line) {
        entry.push(line);
    }
}

fn parse_junos_stanzas(
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    let mut order = vec!["[global]".to_string()];
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    map.insert("[global]".to_string(), Vec::new());
    let mut stack: Vec<String> = Vec::new();

    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }
        if let Some(header) = trimmed.strip_suffix('{') {
            let hdr = header.trim();
            if !hdr.is_empty() {
                stack.push(hdr.to_string());
                ensure_stanza(&mut order, &mut map, stack.join(" "));
            }
            continue;
        }
        if trimmed == "}" || trimmed == "};" {
            stack.pop();
            continue;
        }
        let clean = trimmed.trim_end_matches(';').trim().to_string();
        if clean.is_empty() || clean.to_ascii_lowercase().starts_with("version ") {
            continue;
        }
        let stanza = if stack.is_empty() {
            "[global]".to_string()
        } else {
            stack.join(" ")
        };
        let ordered = is_ordered_stanza(&stanza);
        push_stanza_line(&mut order, &mut map, &stanza, clean, ordered);
    }
    (order, map)
}

fn parse_fortios_stanzas(
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    let mut order = vec!["[global]".to_string()];
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    map.insert("[global]".to_string(), Vec::new());
    let mut stack: Vec<String> = Vec::new();

    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("config ") {
            stack.push(trimmed.to_string());
            ensure_stanza(&mut order, &mut map, stack.join(" > "));
            continue;
        }
        if low.starts_with("edit ") {
            if stack
                .last()
                .is_some_and(|s| s.to_ascii_lowercase().starts_with("edit "))
            {
                stack.pop();
            }
            stack.push(trimmed.to_string());
            ensure_stanza(&mut order, &mut map, stack.join(" > "));
            continue;
        }
        if low == "next" {
            if stack
                .last()
                .is_some_and(|s| s.to_ascii_lowercase().starts_with("edit "))
            {
                stack.pop();
            }
            continue;
        }
        if low == "end" {
            while let Some(top) = stack.pop() {
                if top.to_ascii_lowercase().starts_with("config ") {
                    break;
                }
            }
            continue;
        }
        let stanza = if stack.is_empty() {
            "[global]".to_string()
        } else {
            stack.join(" > ")
        };
        let ordered = is_ordered_stanza(&stanza);
        push_stanza_line(&mut order, &mut map, &stanza, trimmed.to_string(), ordered);
    }
    (order, map)
}

fn join_mikrotik_continuations(text: &str) -> Vec<String> {
    let mut logical = Vec::new();
    let mut cur = String::new();
    for raw in text.lines() {
        let no_cr = raw.trim_end_matches('\r');
        let trimmed = no_cr.trim();
        if cur.is_empty() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        if let Some(prefix) = no_cr.strip_suffix('\\') {
            if cur.is_empty() {
                cur.push_str(prefix.trim());
            } else {
                cur.push(' ');
                cur.push_str(prefix.trim());
            }
        } else if cur.is_empty() {
            logical.push(trimmed.to_string());
        } else {
            cur.push(' ');
            cur.push_str(trimmed);
            logical.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        logical.push(cur);
    }
    logical
}

fn parse_mikrotik_stanzas(
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    let mut order = vec!["[global]".to_string()];
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    map.insert("[global]".to_string(), Vec::new());
    let mut current_stanza = "[global]".to_string();

    for line in join_mikrotik_continuations(text) {
        if is_volatile_config_line(&line) {
            continue;
        }
        if line.starts_with('/') {
            current_stanza = line;
            if !map.contains_key(&current_stanza) {
                order.push(current_stanza.clone());
                map.insert(current_stanza.clone(), Vec::new());
            }
        } else {
            let ordered = is_ordered_stanza(&current_stanza);
            push_stanza_line(&mut order, &mut map, &current_stanza, line, ordered);
        }
    }
    (order, map)
}

fn parse_config_stanzas(
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    let mut order = Vec::new();
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut current_stanza = "[global]".to_string();
    order.push(current_stanza.clone());
    map.insert(current_stanza.clone(), Vec::new());

    for (idx, &raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if is_volatile_config_line(trimmed) {
            continue;
        }
        let indented = raw.starts_with(' ') || raw.starts_with('\t');
        let next_indented = lines.get(idx + 1).is_some_and(|nxt| {
            (nxt.starts_with(' ') || nxt.starts_with('\t')) && !is_volatile_config_line(nxt.trim())
        });
        let clean = trimmed.to_string();

        if !indented && (is_stanza_header(trimmed) || next_indented) {
            current_stanza = clean;
            if !map.contains_key(&current_stanza) {
                order.push(current_stanza.clone());
                map.insert(current_stanza.clone(), Vec::new());
            }
        } else {
            if !indented {
                current_stanza = "[global]".to_string();
            }
            let ordered = is_ordered_stanza(&current_stanza);
            push_stanza_line(&mut order, &mut map, &current_stanza, clean, ordered);
        }
    }
    (order, map)
}

fn parse_config_stanzas_for_vendor(
    vendor: Vendor,
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    match vendor {
        Vendor::JuniperJunos | Vendor::VyOS => parse_junos_stanzas(text),
        Vendor::FortinetFortiOs => parse_fortios_stanzas(text),
        Vendor::MikrotikRouterOs => parse_mikrotik_stanzas(text),
        _ => parse_config_stanzas(text),
    }
}

enum LineDiff<'a> {
    Removed(&'a str),
    Added(&'a str),
}

fn diff_lines_ordered<'a>(before: &'a [String], after: &'a [String]) -> Vec<LineDiff<'a>> {
    let n = before.len();
    let m = after.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if before[i] == after[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if before[i] == after[j] {
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(LineDiff::Removed(&before[i]));
            i += 1;
        } else {
            ops.push(LineDiff::Added(&after[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(LineDiff::Removed(&before[i]));
        i += 1;
    }
    while j < m {
        ops.push(LineDiff::Added(&after[j]));
        j += 1;
    }
    ops
}

fn negate_cli_command(vendor: Vendor, cmd: &str) -> String {
    if matches!(vendor, Vendor::JuniperJunos | Vendor::VyOS) {
        if let Some(rest) = cmd.strip_prefix("set ") {
            return format!("delete {}", rest.trim());
        }
        return format!("delete {}", cmd.trim());
    }
    if vendor == Vendor::FortinetFortiOs {
        let trimmed = cmd.trim();
        if let Some(rest) = trimmed.strip_prefix("set ") {
            let key = rest.split_whitespace().next().unwrap_or(rest);
            return format!("unset {key}");
        }
        if let Some(rest) = trimmed.strip_prefix("edit ") {
            return format!("delete {rest}");
        }
        return format!("unset {trimmed}");
    }
    let neg = if matches!(vendor, Vendor::HuaweiVrp | Vendor::HuaweiOlt) {
        "undo"
    } else {
        "no"
    };
    let neg_prefix = format!("{neg} ");
    if let Some(stripped) = cmd.strip_prefix(&neg_prefix) {
        return stripped.trim().to_string();
    }
    // For commands with values where Cisco/Huawei expects key-only or full line, full line `no <cmd>` / `undo <cmd>` is valid on modern IOS/VRP
    format!("{neg} {cmd}")
}

fn mikrotik_remove_for_add(stanza: &str, add_line: &str) -> String {
    let tokens = split_config_tokens_preserving_quotes(add_line);
    let mut preds = Vec::new();
    for preferred in [
        "name=",
        "comment=",
        "dst-address=",
        "src-address=",
        "address=",
        "interface=",
        "network=",
    ] {
        if let Some(tok) = tokens.iter().find(|t| t.starts_with(preferred)) {
            preds.push(tok.clone());
            if preds.len() >= 2 {
                break;
            }
        }
    }
    if preds.is_empty() {
        for tok in tokens.iter().skip(1) {
            if tok.contains('=') {
                preds.push(tok.clone());
                if preds.len() >= 2 {
                    break;
                }
            }
        }
    }
    let prefix = if stanza == "[global]" { "" } else { stanza };
    if preds.is_empty() {
        format!("{prefix} remove [find] # {add_line}")
            .trim()
            .to_string()
    } else {
        format!("{prefix} remove [find {}]", preds.join(" "))
            .trim()
            .to_string()
    }
}

#[derive(Clone, Copy)]
enum RollbackKind {
    WholeAdded,
    WholeRemoved,
    Modified,
}

fn append_vendor_rollback(
    vendor: Vendor,
    (stanza, stanza_disp): (&str, &str),
    added: &[String],
    removed: &[String],
    kind: RollbackKind,
    fmt_line: &dyn Fn(&str) -> String,
    out: &mut Vec<String>,
) {
    let whole_added = matches!(kind, RollbackKind::WholeAdded);
    let whole_removed = matches!(kind, RollbackKind::WholeRemoved);
    match vendor {
        Vendor::JuniperJunos | Vendor::VyOS => {
            if whole_added && stanza != "[global]" {
                out.push(format!("delete {stanza_disp}"));
                return;
            }
            for c in added {
                let fc = fmt_line(c);
                if stanza == "[global]" {
                    out.push(negate_cli_command(vendor, &fc));
                } else {
                    out.push(format!("delete {stanza_disp} {fc}"));
                }
            }
            for c in removed {
                let fc = fmt_line(c);
                if stanza == "[global]" {
                    out.push(fc);
                } else {
                    out.push(format!("set {stanza_disp} {fc}"));
                }
            }
        }
        Vendor::FortinetFortiOs => {
            let parts: Vec<&str> = stanza_disp.split(" > ").collect();
            if parts.len() == 2
                && parts[0].to_ascii_lowercase().starts_with("config ")
                && parts[1].to_ascii_lowercase().starts_with("edit ")
            {
                let cfg = parts[0];
                let edit = parts[1];
                out.push(cfg.to_string());
                if whole_added {
                    let entry = edit.trim_start_matches("edit ").trim();
                    out.push(format!("  delete {entry}"));
                } else {
                    out.push(format!("  {edit}"));
                    for c in added {
                        out.push(format!("    {}", negate_cli_command(vendor, &fmt_line(c))));
                    }
                    for c in removed {
                        out.push(format!("    {}", fmt_line(c)));
                    }
                    out.push("  next".to_string());
                }
                out.push("end".to_string());
            } else if stanza != "[global]" {
                out.push(stanza_disp.to_string());
                for c in added {
                    out.push(format!("  {}", negate_cli_command(vendor, &fmt_line(c))));
                }
                for c in removed {
                    out.push(format!("  {}", fmt_line(c)));
                }
                out.push("end".to_string());
            } else {
                for c in added {
                    out.push(negate_cli_command(vendor, &fmt_line(c)));
                }
                for c in removed {
                    out.push(fmt_line(c));
                }
            }
        }
        Vendor::MikrotikRouterOs => {
            for c in added {
                let fc = fmt_line(c);
                if fc.starts_with("add ") {
                    out.push(mikrotik_remove_for_add(stanza_disp, &fc));
                } else {
                    out.push(format!("# reverter em {stanza_disp}: {fc}"));
                }
            }
            for c in removed {
                let fc = fmt_line(c);
                if stanza == "[global]" {
                    out.push(fc);
                } else {
                    out.push(format!("{stanza_disp} {fc}"));
                }
            }
            let _ = (whole_added, whole_removed);
        }
        _ => {
            let exit_cmd = if matches!(vendor, Vendor::HuaweiVrp | Vendor::HuaweiOlt) {
                "quit"
            } else {
                "exit"
            };
            if whole_added {
                if stanza != "[global]" {
                    out.push(negate_cli_command(vendor, stanza_disp));
                } else {
                    for c in added {
                        out.push(negate_cli_command(vendor, &fmt_line(c)));
                    }
                }
            } else if whole_removed {
                if stanza != "[global]" {
                    out.push(stanza_disp.to_string());
                    for c in removed {
                        out.push(format!("  {}", fmt_line(c)));
                    }
                    out.push(exit_cmd.to_string());
                } else {
                    for c in removed {
                        out.push(fmt_line(c));
                    }
                }
            } else if stanza != "[global]" {
                out.push(stanza_disp.to_string());
                for c in added {
                    out.push(format!("  {}", negate_cli_command(vendor, &fmt_line(c))));
                }
                for c in removed {
                    out.push(format!("  {}", fmt_line(c)));
                }
                out.push(exit_cmd.to_string());
            } else {
                for c in added {
                    out.push(negate_cli_command(vendor, &fmt_line(c)));
                }
                for c in removed {
                    out.push(fmt_line(c));
                }
            }
        }
    }
}

pub fn compute_hierarchical_net_diff(
    before: &str,
    after: &str,
    vendor_override: Option<Vendor>,
    sanitize_secrets: bool,
) -> String {
    let vendor = vendor_override.unwrap_or_else(|| detect_config_vendor(before, after));
    let (before_order, before_map) = parse_config_stanzas_for_vendor(vendor, before);
    let (after_order, after_map) = parse_config_stanzas_for_vendor(vendor, after);
    let fmt_line = |s: &str| {
        if sanitize_secrets {
            sanitize_config_line_on_demand(s)
        } else {
            s.to_string()
        }
    };

    let mut all_stanzas = before_order.clone();
    for s in &after_order {
        if !all_stanzas.contains(s) {
            all_stanzas.push(s.clone());
        }
    }

    let mut diff_sections = Vec::new();
    let mut rollback_lines = Vec::new();
    let mut changed_blocks = 0usize;
    let mut total_removed = 0usize;
    let mut total_added = 0usize;

    for stanza in &all_stanzas {
        let b_cmds = before_map.get(stanza);
        let a_cmds = after_map.get(stanza);
        let stanza_disp = fmt_line(stanza);
        match (b_cmds, a_cmds) {
            (None, Some(added_cmds)) => {
                changed_blocks += 1;
                total_added += added_cmds.len().max(1);
                let mut block = format!("[+ bloco novo: {stanza_disp}]");
                for c in added_cmds {
                    block.push_str(&format!("\n  + {}", fmt_line(c)));
                }
                diff_sections.push(block);
                append_vendor_rollback(
                    vendor,
                    (stanza, &stanza_disp),
                    added_cmds,
                    &[],
                    RollbackKind::WholeAdded,
                    &fmt_line,
                    &mut rollback_lines,
                );
            }
            (Some(removed_cmds), None) => {
                changed_blocks += 1;
                total_removed += removed_cmds.len().max(1);
                let mut block = format!("[- bloco removido: {stanza_disp}]");
                for c in removed_cmds {
                    block.push_str(&format!("\n  - {}", fmt_line(c)));
                }
                diff_sections.push(block);
                append_vendor_rollback(
                    vendor,
                    (stanza, &stanza_disp),
                    &[],
                    removed_cmds,
                    RollbackKind::WholeRemoved,
                    &fmt_line,
                    &mut rollback_lines,
                );
            }
            (Some(b_list), Some(a_list)) => {
                let ordered = is_ordered_stanza(stanza);
                if ordered {
                    let ops = diff_lines_ordered(b_list, a_list);
                    if ops.is_empty() {
                        continue;
                    }
                    changed_blocks += 1;
                    let mut block = format!("[~ bloco (ordenado): {stanza_disp}]");
                    let mut removed_vec = Vec::new();
                    let mut added_vec = Vec::new();
                    for op in ops {
                        match op {
                            LineDiff::Removed(c) => {
                                total_removed += 1;
                                removed_vec.push(c.to_string());
                                block.push_str(&format!("\n  - {}", fmt_line(c)));
                            }
                            LineDiff::Added(c) => {
                                total_added += 1;
                                added_vec.push(c.to_string());
                                block.push_str(&format!("\n  + {}", fmt_line(c)));
                            }
                        }
                    }
                    diff_sections.push(block);
                    append_vendor_rollback(
                        vendor,
                        (stanza, &stanza_disp),
                        &added_vec,
                        &removed_vec,
                        RollbackKind::Modified,
                        &fmt_line,
                        &mut rollback_lines,
                    );
                } else {
                    let removed: Vec<String> = b_list
                        .iter()
                        .filter(|c| !a_list.contains(c))
                        .cloned()
                        .collect();
                    let added: Vec<String> = a_list
                        .iter()
                        .filter(|c| !b_list.contains(c))
                        .cloned()
                        .collect();
                    if removed.is_empty() && added.is_empty() {
                        continue;
                    }
                    changed_blocks += 1;
                    total_removed += removed.len();
                    total_added += added.len();
                    let mut block = format!("[~ bloco: {stanza_disp}]");
                    for c in &removed {
                        block.push_str(&format!("\n  - {}", fmt_line(c)));
                    }
                    for c in &added {
                        block.push_str(&format!("\n  + {}", fmt_line(c)));
                    }
                    diff_sections.push(block);
                    append_vendor_rollback(
                        vendor,
                        (stanza, &stanza_disp),
                        &added,
                        &removed,
                        RollbackKind::Modified,
                        &fmt_line,
                        &mut rollback_lines,
                    );
                }
            }
            (None, None) => {}
        }
    }

    if diff_sections.is_empty() {
        return format!(
            "## Net Diff (vendor: {})\nNenhuma diferença semântica encontrada (ruído volátil ignorado).",
            vendor.as_str()
        );
    }

    format!(
        "## Net Diff (vendor: {}, blocos alterados: {}, -removidos: {}, +adicionados: {})\n\n{}\n\n### Rollback Sugerido\n```text\n{}\n```",
        vendor.as_str(),
        changed_blocks,
        total_removed,
        total_added,
        diff_sections.join("\n\n"),
        rollback_lines.join("\n")
    )
}

fn net_diff(args: &Value, ctx: &CallCtx<'_>, _exec: &Exec<'_>) -> Result<String> {
    let before_arg = str_arg(args, "before")?;
    let after_arg = str_arg(args, "after")?;
    let before = load_config_input_checked(before_arg, ctx)?;
    let after = load_config_input_checked(after_arg, ctx)?;
    let vendor_override = opt_str(args, "vendor").and_then(Vendor::parse);
    let sanitize_secrets = args["sanitize_secrets"].as_bool().unwrap_or(false);
    Ok(compute_hierarchical_net_diff(
        &before,
        &after,
        vendor_override,
        sanitize_secrets,
    ))
}

fn port_service_label(port: u16) -> &'static str {
    match port {
        22 => "SSH",
        23 => "Telnet",
        53 => "DNS",
        80 => "HTTP",
        161 => "SNMP",
        179 => "BGP",
        443 => "HTTPS",
        830 => "NETCONF/SSH",
        3389 => "RDP",
        8006 => "Proxmox-VE",
        8080 => "HTTP-Alt",
        8291 => "Winbox",
        8443 => "HTTPS",
        8728 => "MikroTik-API",
        8729 => "MikroTik-API-SSL",
        _ => "TCP",
    }
}

/// Expands an IPv4 CIDR (`10.0.0.0/28`) or last-octet range (`10.0.0.1-20`)
/// into up to `max_hosts` IP strings.
pub fn expand_subnet_or_range(raw: &str, max_hosts: usize) -> Vec<String> {
    let trimmed = raw.trim();
    if let Some((ip_part, prefix_part)) = trimmed.split_once('/') {
        let Ok(ipv4) = ip_part.trim().parse::<std::net::Ipv4Addr>() else {
            return vec![trimmed.to_string()];
        };
        let Ok(prefix) = prefix_part.trim().parse::<u32>() else {
            return vec![trimmed.to_string()];
        };
        if prefix >= 32 {
            return vec![ipv4.to_string()];
        }
        let clamped_prefix = prefix.clamp(24, 31);
        let mask = if clamped_prefix == 0 {
            0
        } else {
            !0u32 << (32 - clamped_prefix)
        };
        let base = u32::from(ipv4) & mask;
        let count = 1u32 << (32 - clamped_prefix);
        let (start_off, end_off) = if clamped_prefix <= 30 && count > 2 {
            (1, count - 1)
        } else {
            (0, count)
        };
        return (start_off..end_off)
            .take(max_hosts)
            .map(|off| std::net::Ipv4Addr::from(base + off).to_string())
            .collect();
    }
    if let Some((prefix_dots, range_part)) = trimmed.rsplit_once('.') {
        if let Some((start_s, end_s)) = range_part.split_once('-') {
            if let (Ok(s), Ok(e)) = (start_s.trim().parse::<u8>(), end_s.trim().parse::<u8>()) {
                if s <= e {
                    return (s..=e)
                        .take(max_hosts)
                        .map(|last| format!("{prefix_dots}.{last}"))
                        .collect();
                }
            }
        }
    }
    vec![trimmed.to_string()]
}

#[derive(Debug, Clone)]
pub struct ProbeRow {
    pub host: String,
    pub resolved_ip: String,
    pub port: u16,
    pub service: &'static str,
    pub open: bool,
    pub rtt_ms: Option<f64>,
    pub detail: String,
}

pub fn fingerprint_probed_host(
    host_rows: &[ProbeRow],
) -> Option<(Vendor, DeviceRole, DeviceTransport, u16, Vec<String>)> {
    let open_rows: Vec<&ProbeRow> = host_rows.iter().filter(|r| r.open).collect();
    if open_rows.is_empty() {
        return None;
    }
    let has_port = |p: u16| open_rows.iter().any(|r| r.port == p);
    let banners = open_rows
        .iter()
        .map(|r| r.detail.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");

    if has_port(8006) || banners.contains("proxmox") || banners.contains("pve-api") {
        return Some((
            Vendor::Proxmox,
            DeviceRole::Server,
            DeviceTransport::Ssh,
            if has_port(22) { 22 } else { 8006 },
            vec!["proxmox".into(), "auto-discovered".into()],
        ));
    }
    if has_port(8291)
        || has_port(8728)
        || has_port(8729)
        || banners.contains("rosssh")
        || banners.contains("mikrotik")
    {
        let transport = if has_port(22) {
            DeviceTransport::Ssh
        } else if has_port(23) {
            DeviceTransport::Telnet
        } else {
            DeviceTransport::Ssh
        };
        let port = if transport == DeviceTransport::Telnet {
            23
        } else {
            22
        };
        return Some((
            Vendor::MikrotikRouterOs,
            DeviceRole::Border,
            transport,
            port,
            vec!["mikrotik".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("smartax") || banners.contains("ma5600") || banners.contains("ma5800") {
        return Some((
            Vendor::HuaweiOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["huawei_olt".into(), "olt".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("zxa10") || banners.contains("zte") {
        return Some((
            Vendor::ZteOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["zte_olt".into(), "olt".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("fiberhome") || banners.contains("an5516") || banners.contains("an6000") {
        return Some((
            Vendor::FiberHomeOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec![
                "fiberhome_olt".into(),
                "olt".into(),
                "auto-discovered".into(),
            ],
        ));
    }
    if banners.contains("parks") || banners.contains("fiberlink") {
        return Some((
            Vendor::ParksOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["parks_olt".into(), "olt".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("vsol") || banners.contains("v1600") {
        return Some((
            Vendor::VsolOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["vsol_olt".into(), "olt".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("datacom") || banners.contains("dmos") || banners.contains("dmswitch") {
        return Some((
            Vendor::Datacom,
            DeviceRole::Distribution,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["datacom".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("vyos") {
        return Some((
            Vendor::VyOS,
            DeviceRole::Border,
            DeviceTransport::Ssh,
            22,
            vec!["vyos".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("arista") {
        return Some((
            Vendor::AristaEos,
            DeviceRole::Core,
            DeviceTransport::Ssh,
            22,
            vec!["arista".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("huawei") || banners.contains("vrp") {
        return Some((
            Vendor::HuaweiVrp,
            DeviceRole::Core,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["huawei".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("junos") || banners.contains("juniper") {
        return Some((
            Vendor::JuniperJunos,
            DeviceRole::Core,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["juniper".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("ios-xe") || banners.contains("ios xe") || banners.contains("asr100") {
        return Some((
            Vendor::CiscoIosXe,
            DeviceRole::Core,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["cisco_iosxe".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("cisco") {
        return Some((
            Vendor::CiscoIos,
            DeviceRole::Core,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["cisco".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("fortissh")
        || banners.contains("fortinet")
        || banners.contains("fortigate")
        || banners.contains("fortios")
    {
        return Some((
            Vendor::FortinetFortiOs,
            DeviceRole::Firewall,
            DeviceTransport::Ssh,
            22,
            vec!["fortigate".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("unifi") || banners.contains("uisp") {
        return Some((
            Vendor::UbiquitiUnifi,
            DeviceRole::Access,
            DeviceTransport::Ssh,
            22,
            vec!["ubiquiti_unifi".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("airos")
        || banners.contains("airmax")
        || banners.contains("airfiber")
        || banners.contains("ubnt")
        || banners.contains("ubiquiti")
    {
        return Some((
            Vendor::UbiquitiAirOs,
            DeviceRole::Access,
            DeviceTransport::Ssh,
            22,
            vec![
                "ubiquiti_airos".into(),
                "rf".into(),
                "auto-discovered".into(),
            ],
        ));
    }
    if has_port(22) {
        return Some((
            Vendor::Linux,
            DeviceRole::Server,
            DeviceTransport::Ssh,
            22,
            vec!["linux".into(), "auto-discovered".into()],
        ));
    }
    if has_port(23) {
        return Some((
            Vendor::Generic,
            DeviceRole::Access,
            DeviceTransport::Telnet,
            23,
            vec!["telnet".into(), "auto-discovered".into()],
        ));
    }
    Some((
        Vendor::Generic,
        DeviceRole::Server,
        DeviceTransport::Ssh,
        open_rows[0].port,
        vec!["auto-discovered".into()],
    ))
}

fn sanitize_banner_text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .chars()
        .map(|c| if c.is_control() || c == '|' { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn probe_http_banner(stream: &mut std::net::TcpStream, host: &str) -> String {
    use std::io::{Read, Write};
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let req = format!("HEAD / HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return String::new();
    }
    let mut buf = [0u8; 512];
    let Ok(n) = stream.read(&mut buf) else {
        return String::new();
    };
    if n == 0 {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf[..n]);
    let mut parts = Vec::new();
    for line in text.lines() {
        let low = line.to_ascii_lowercase();
        if low.starts_with("server:")
            || low.starts_with("www-authenticate:")
            || low.starts_with("location:")
        {
            parts.push(sanitize_banner_text(line.trim().as_bytes()));
            if parts.len() >= 2 {
                break;
            }
        }
    }
    if parts.is_empty() {
        if let Some(first) = text.lines().next() {
            return sanitize_banner_text(first.trim().as_bytes());
        }
    }
    parts.join("; ")
}

fn extract_der_oid_strings(cert_bytes: &[u8], oid_suffix: u8) -> Vec<String> {
    let needle = [0x06, 0x03, 0x55, 0x04, oid_suffix];
    let mut found = Vec::new();
    let mut i = 0;
    while i + needle.len() + 2 <= cert_bytes.len() {
        if cert_bytes[i..].starts_with(&needle) {
            let tag_idx = i + needle.len();
            let tag = cert_bytes[tag_idx];
            if matches!(tag, 0x0c | 0x13 | 0x16 | 0x14) {
                let len = cert_bytes[tag_idx + 1] as usize;
                let val_start = tag_idx + 2;
                if len > 0 && len < 128 && val_start + len <= cert_bytes.len() {
                    let s = sanitize_banner_text(&cert_bytes[val_start..val_start + len]);
                    if !s.is_empty() {
                        found.push(s);
                    }
                    i = val_start + len;
                    continue;
                }
            }
        }
        i += 1;
    }
    found
}

fn build_tls12_client_hello(host: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(128);
    // ClientHello version TLS 1.2
    body.extend_from_slice(&[0x03, 0x03]);
    // 32-byte random
    body.extend_from_slice(&[0x5a; 32]);
    // Session ID len = 0
    body.push(0x00);
    // Cipher suites (5 suites = 10 bytes)
    body.extend_from_slice(&[
        0x00, 0x0a, 0xc0, 0x2f, 0xc0, 0x2b, 0x00, 0x9c, 0x00, 0x2f, 0x00, 0x35,
    ]);
    // Compression methods: 1 (null)
    body.extend_from_slice(&[0x01, 0x00]);

    let mut exts = Vec::new();
    let host_bytes = host.as_bytes();
    if host.parse::<std::net::IpAddr>().is_err()
        && !host_bytes.is_empty()
        && host_bytes.len() <= 240
    {
        let name_len = host_bytes.len() as u16;
        let list_len = name_len + 3;
        let ext_len = list_len + 2;
        exts.extend_from_slice(&[0x00, 0x00]); // server_name
        exts.extend_from_slice(&ext_len.to_be_bytes());
        exts.extend_from_slice(&list_len.to_be_bytes());
        exts.push(0x00); // host_name
        exts.extend_from_slice(&name_len.to_be_bytes());
        exts.extend_from_slice(host_bytes);
    }
    // supported_groups (secp256r1, secp384r1)
    exts.extend_from_slice(&[0x00, 0x0a, 0x00, 0x06, 0x00, 0x04, 0x00, 0x17, 0x00, 0x18]);
    // ec_point_formats (uncompressed)
    exts.extend_from_slice(&[0x00, 0x0b, 0x00, 0x02, 0x01, 0x00]);

    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    // Handshake header: ClientHello (0x01) + 3-byte len
    let hs_len = body.len();
    let mut hs = Vec::with_capacity(hs_len + 9);
    hs.push(0x16); // Handshake record
    hs.extend_from_slice(&[0x03, 0x01]);
    hs.extend_from_slice(&((hs_len + 4) as u16).to_be_bytes());
    hs.push(0x01); // ClientHello
    hs.push(((hs_len >> 16) & 0xff) as u8);
    hs.push(((hs_len >> 8) & 0xff) as u8);
    hs.push((hs_len & 0xff) as u8);
    hs.extend_from_slice(&body);
    hs
}

fn probe_tls_subject(stream: &mut std::net::TcpStream, host: &str) -> String {
    use std::io::{Read, Write};
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(350)));
    let hello = build_tls12_client_hello(host);
    if stream.write_all(&hello).is_err() {
        return String::new();
    }
    let mut data = Vec::with_capacity(4096);
    let mut buf = [0u8; 2048];
    while data.len() < 8192 {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if data.windows(5).any(|w| w == [0x06, 0x03, 0x55, 0x04, 0x03])
                    && data.len() >= 1024
                {
                    break;
                }
            }
        }
    }
    if data.is_empty() {
        return String::new();
    }
    let cns = extract_der_oid_strings(&data, 0x03);
    let orgs = extract_der_oid_strings(&data, 0x0a);
    let mut parts = Vec::new();
    if let Some(cn) = cns.last() {
        parts.push(format!("TLS CN={cn}"));
    }
    if let Some(org) = orgs.last() {
        parts.push(format!("O={org}"));
    }
    parts.join(" ")
}

fn probe_snmp_udp(ip: std::net::IpAddr, timeout: Duration) -> (bool, Option<f64>, String) {
    use std::net::{SocketAddr, UdpSocket};
    use std::time::Instant;

    const SNMP_GET_SYSDESCR: &[u8] = &[
        0x30, 0x26, // SEQUENCE
        0x02, 0x01, 0x01, // version: v2c (1)
        0x04, 0x06, b'p', b'u', b'b', b'l', b'i', b'c', // community: public
        0xa0, 0x19, // GetRequest-PDU
        0x02, 0x01, 0x01, // request-id: 1
        0x02, 0x01, 0x00, // error-status: 0
        0x02, 0x01, 0x00, // error-index: 0
        0x30, 0x0e, // VarBindList
        0x30, 0x0c, // VarBind
        0x06, 0x08, 0x2b, 0x06, 0x01, 0x02, 0x01, 0x01, 0x01, 0x00, // 1.3.6.1.2.1.1.1.0
        0x05, 0x00, // NULL
    ];
    let bind_addr = if ip.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let Ok(sock) = UdpSocket::bind(bind_addr) else {
        return (false, None, "udp_bind_err".into());
    };
    let _ = sock.set_read_timeout(Some(timeout.min(Duration::from_millis(600))));
    let started = Instant::now();
    if sock
        .send_to(SNMP_GET_SYSDESCR, SocketAddr::new(ip, 161))
        .is_err()
    {
        return (false, None, "send_err".into());
    }
    let mut buf = [0u8; 1024];
    match sock.recv(&mut buf) {
        Ok(n) if n > 0 && buf[0] == 0x30 => {
            let rtt = started.elapsed().as_secs_f64() * 1000.0;
            let oid = [0x06, 0x08, 0x2b, 0x06, 0x01, 0x02, 0x01, 0x01, 0x01, 0x00];
            let detail = if let Some(pos) = buf[..n].windows(oid.len()).position(|w| w == oid) {
                let val_idx = pos + oid.len();
                if val_idx + 2 <= n && buf[val_idx] == 0x04 {
                    let (len, start) = if buf[val_idx + 1] < 0x80 {
                        (buf[val_idx + 1] as usize, val_idx + 2)
                    } else if buf[val_idx + 1] == 0x81 && val_idx + 3 <= n {
                        (buf[val_idx + 2] as usize, val_idx + 3)
                    } else {
                        (0, n)
                    };
                    if start + len <= n && len > 0 {
                        format!(
                            "SNMPv2c: {}",
                            sanitize_banner_text(&buf[start..start + len])
                        )
                    } else {
                        "SNMPv2c respondeu (public)".into()
                    }
                } else {
                    "SNMPv2c respondeu (public)".into()
                }
            } else {
                "SNMPv2c respondeu (public)".into()
            };
            (true, Some(rtt), detail)
        }
        Ok(_) => (false, None, "resposta SNMP inválida".into()),
        Err(e) => (false, None, format!("UDP/161 {}", e.kind())),
    }
}

fn is_server_banner_port(port: u16) -> bool {
    matches!(port, 21 | 22 | 23 | 25 | 110 | 143 | 587 | 830 | 2222)
}

fn is_http_probe_port(port: u16) -> bool {
    matches!(port, 80 | 8080)
}

fn is_tls_probe_port(port: u16) -> bool {
    matches!(port, 443 | 8006 | 8443)
}

fn is_client_first_port(port: u16) -> bool {
    matches!(
        port,
        80 | 443 | 179 | 8006 | 8080 | 8291 | 8443 | 8728 | 8729
    )
}

pub fn probe_hosts_tcp(
    hosts: &[String],
    ports: &[u16],
    timeout: Duration,
    grab_banner: bool,
) -> Vec<ProbeRow> {
    probe_hosts_tcp_with_cancel(hosts, ports, timeout, grab_banner, None)
}

pub fn probe_hosts_tcp_with_cancel(
    hosts: &[String],
    ports: &[u16],
    timeout: Duration,
    grab_banner: bool,
    cancel: Option<&zerith_providers::Cancel>,
) -> Vec<ProbeRow> {
    use std::io::Read;
    use std::net::{IpAddr, TcpStream, ToSocketAddrs};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    const MAX_PROBE_WORKERS: usize = 40;

    let host_list: Vec<String> = hosts
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .map(str::to_string)
        .collect();
    if host_list.is_empty() || ports.is_empty() {
        return Vec::new();
    }

    // Resolve hostnames concurrently across a capped worker pool.
    let resolved_ips: Vec<Mutex<Option<IpAddr>>> =
        (0..host_list.len()).map(|_| Mutex::new(None)).collect();
    let dns_next = AtomicUsize::new(0);
    let dns_workers = host_list.len().min(MAX_PROBE_WORKERS);
    std::thread::scope(|s| {
        for _ in 0..dns_workers {
            s.spawn(|| loop {
                if cancel.is_some_and(zerith_providers::Cancel::is_cancelled) {
                    break;
                }
                let idx = dns_next.fetch_add(1, Ordering::Relaxed);
                if idx >= host_list.len() {
                    break;
                }
                let ip = (host_list[idx].as_str(), 0u16)
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut it| it.next())
                    .map(|sa| sa.ip());
                if let Ok(mut g) = resolved_ips[idx].lock() {
                    *g = ip;
                }
            });
        }
    });

    // Build flat ordered work items (host_idx, port) and fill DNS failures immediately.
    let total = host_list.len() * ports.len();
    let mut rows: Vec<Option<ProbeRow>> = vec![None; total];
    let mut jobs: Vec<(usize, String, IpAddr, u16)> = Vec::with_capacity(total);
    for (hi, h_name) in host_list.iter().enumerate() {
        let ip = resolved_ips[hi].lock().ok().and_then(|g| *g);
        match ip {
            Some(ip) => {
                for (pi, &port) in ports.iter().enumerate() {
                    let slot = hi * ports.len() + pi;
                    jobs.push((slot, h_name.clone(), ip, port));
                }
            }
            None => {
                for (pi, &port) in ports.iter().enumerate() {
                    let slot = hi * ports.len() + pi;
                    rows[slot] = Some(ProbeRow {
                        host: h_name.clone(),
                        resolved_ip: "-".into(),
                        port,
                        service: port_service_label(port),
                        open: false,
                        rtt_ms: None,
                        detail: "falha DNS".into(),
                    });
                }
            }
        }
    }

    if !jobs.is_empty() && !cancel.is_some_and(zerith_providers::Cancel::is_cancelled) {
        let job_next = AtomicUsize::new(0);
        let workers = jobs.len().min(MAX_PROBE_WORKERS);
        let out_slots: Vec<Mutex<Option<ProbeRow>>> =
            (0..jobs.len()).map(|_| Mutex::new(None)).collect();
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    if cancel.is_some_and(zerith_providers::Cancel::is_cancelled) {
                        break;
                    }
                    let k = job_next.fetch_add(1, Ordering::Relaxed);
                    let Some((_, ref h_name, ip, port)) = jobs.get(k) else {
                        break;
                    };
                    let ip = *ip;
                    let port = *port;
                    let ip_display = ip.to_string();
                    let row = if port == 161 {
                        let (open, rtt_ms, detail) = probe_snmp_udp(ip, timeout);
                        ProbeRow {
                            host: h_name.clone(),
                            resolved_ip: ip_display,
                            port,
                            service: port_service_label(port),
                            open,
                            rtt_ms,
                            detail,
                        }
                    } else {
                        let sock = std::net::SocketAddr::new(ip, port);
                        let started = Instant::now();
                        match TcpStream::connect_timeout(&sock, timeout) {
                            Ok(mut stream) => {
                                let rtt = started.elapsed().as_secs_f64() * 1000.0;
                                let mut banner = String::new();
                                if grab_banner {
                                    if is_http_probe_port(port) {
                                        banner = probe_http_banner(&mut stream, h_name);
                                    } else if is_tls_probe_port(port) {
                                        banner = probe_tls_subject(&mut stream, h_name);
                                    } else if !is_client_first_port(port) {
                                        let read_wait = if is_server_banner_port(port) {
                                            Duration::from_millis(250)
                                        } else {
                                            Duration::from_millis(50)
                                        };
                                        let _ = stream.set_read_timeout(Some(read_wait));
                                        let mut buf = [0u8; 128];
                                        if let Ok(n) = stream.read(&mut buf) {
                                            if n > 0 {
                                                banner = sanitize_banner_text(&buf[..n]);
                                            }
                                        }
                                    }
                                }
                                ProbeRow {
                                    host: h_name.clone(),
                                    resolved_ip: ip_display,
                                    port,
                                    service: port_service_label(port),
                                    open: true,
                                    rtt_ms: Some(rtt),
                                    detail: if banner.is_empty() {
                                        "conectado".into()
                                    } else {
                                        banner
                                    },
                                }
                            }
                            Err(e) => ProbeRow {
                                host: h_name.clone(),
                                resolved_ip: ip_display,
                                port,
                                service: port_service_label(port),
                                open: false,
                                rtt_ms: None,
                                detail: e.kind().to_string(),
                            },
                        }
                    };
                    if let Ok(mut g) = out_slots[k].lock() {
                        *g = Some(row);
                    }
                });
            }
        });
        for (k, (slot, _, _, _)) in jobs.iter().enumerate() {
            if let Ok(mut g) = out_slots[k].lock() {
                if let Some(r) = g.take() {
                    rows[*slot] = Some(r);
                }
            }
        }
    }

    rows.into_iter().flatten().collect()
}

fn net_probe(args: &Value, _ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let mut hosts = Vec::new();
    if let Some(h) = opt_str(args, "host") {
        for expanded in expand_subnet_or_range(h, 64) {
            if !hosts.iter().any(|x| x == &expanded) {
                hosts.push(expanded);
            }
        }
    }
    if let Some(sub) = opt_str(args, "subnet") {
        for expanded in expand_subnet_or_range(sub, 64) {
            if !hosts.iter().any(|x| x == &expanded) && hosts.len() < 64 {
                hosts.push(expanded);
            }
        }
    }
    if let Some(arr) = args.get("hosts").and_then(Value::as_array) {
        for v in arr.iter().take(64) {
            if let Some(s) = v.as_str() {
                for expanded in expand_subnet_or_range(s, 64) {
                    if !hosts.iter().any(|x| x == &expanded) && hosts.len() < 64 {
                        hosts.push(expanded);
                    }
                }
            }
        }
    }
    if hosts.is_empty() {
        return Err(ToolError::BadArguments(
            "informe `host`, `hosts` ou `subnet` para `net_probe`".into(),
        ));
    }

    let default_ports: Vec<u16> = vec![22, 23, 80, 179, 443, 830, 8006, 8291, 8443, 8728, 8729];
    let mut ports: Vec<u16> = args
        .get("ports")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_u64().and_then(|p| u16::try_from(p).ok()))
                .filter(|&p| p > 0)
                .take(32)
                .collect::<Vec<u16>>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or(default_ports);
    if args["snmp"].as_bool().unwrap_or(false) && !ports.contains(&161) && ports.len() < 32 {
        ports.push(161);
    }
    exec.check()?;

    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(1200)
        .clamp(100, 10_000);
    let grab_banner = args["grab_banner"].as_bool().unwrap_or(true);

    let rows = probe_hosts_tcp_with_cancel(
        &hosts,
        &ports,
        Duration::from_millis(timeout_ms),
        grab_banner,
        Some(exec.cancel),
    );
    exec.check()?;
    let open_count = rows.iter().filter(|r| r.open).count();
    let mut out = format!(
        "## Net Probe ({} host(s), {} porta(s) abertas de {} testadas)\n\n| Host | IP Resolvido | Porta | Serviço | Status | RTT (ms) | Banner / Detalhe |\n|---|---|---:|---|---|---:|---|",
        hosts.len(),
        open_count,
        rows.len()
    );
    for r in &rows {
        // When scanning multiple hosts (subnet sweep), only print OPEN rows or all rows if <= 3 hosts
        if hosts.len() > 3 && !r.open {
            continue;
        }
        let status = if r.open { "OPEN" } else { "CLOSED" };
        let rtt = r
            .rtt_ms
            .map(|ms| format!("{ms:.1}"))
            .unwrap_or_else(|| "-".into());
        out.push_str(&format!(
            "\n| {} | {} | {} | {} | {} | {} | {} |",
            r.host, r.resolved_ip, r.port, r.service, status, rtt, r.detail
        ));
    }

    // Auto-register discovered hosts into client's inventory when `auto_register_client` is provided
    if let Some(client_name) =
        opt_str(args, "auto_register_client").filter(|s| !s.trim().is_empty())
    {
        let root = zerith_core::Paths::resolve().root().to_path_buf();
        let inv_path = root.join("inventory.toml");
        let site = opt_str(args, "site").map(str::to_string);
        let vpn = opt_str(args, "vpn").map(str::to_string);
        let mut registered = Vec::new();

        for h in &hosts {
            exec.check()?;
            let h_rows: Vec<ProbeRow> = rows.iter().filter(|r| &r.host == h).cloned().collect();
            let Some((vendor, role, transport, port, tags)) = fingerprint_probed_host(&h_rows)
            else {
                continue;
            };
            let prefix = if tags.iter().any(|t| t == "proxmox") {
                "pve"
            } else {
                match vendor {
                    Vendor::MikrotikRouterOs => "mk",
                    Vendor::HuaweiVrp => "huawei",
                    Vendor::HuaweiOlt
                    | Vendor::ZteOlt
                    | Vendor::FiberHomeOlt
                    | Vendor::ParksOlt
                    | Vendor::VsolOlt => "olt",
                    Vendor::Datacom | Vendor::DatacomDmos | Vendor::DatacomDmswitch => "dm",
                    Vendor::VyOS => "vyos",
                    Vendor::AristaEos => "arista",
                    Vendor::Proxmox => "pve",
                    Vendor::CiscoIos | Vendor::CiscoIosXe => "cisco",
                    Vendor::FortinetFortiOs => "fw",
                    Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi => "ubnt",
                    Vendor::Linux => "vm",
                    _ => "host",
                }
            };
            let last_oct = h.rsplit('.').next().unwrap_or(h);
            let auto_name = format!("{prefix}-{last_oct}");
            let default_user = opt_str(args, "user")
                .unwrap_or(if matches!(vendor, Vendor::Linux | Vendor::Proxmox) {
                    "root"
                } else if matches!(vendor, Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi) {
                    "ubnt"
                } else {
                    "admin"
                })
                .to_string();
            let entry = DeviceEntry {
                name: auto_name.clone(),
                client: Some(client_name.to_string()),
                site: site.clone(),
                vpn: vpn.clone(),
                host: h.clone(),
                port,
                user: default_user,
                vendor,
                role,
                transport,
                tags,
                ..Default::default()
            };
            if upsert_inventory_device(&inv_path, entry).is_ok() {
                registered.push(format!(
                    "`{client_name}/{auto_name}` ({h} · {})",
                    vendor.as_str()
                ));
            }
        }
        if !registered.is_empty() {
            out.push_str(&format!(
                "\n\n### Auto-Cadastro no Inventário ({})\nDispositivos registrados automaticamente: {}",
                inv_path.display(),
                registered.join(", ")
            ));
        }
    }

    Ok(out)
}

fn explicit_terminal_ids(args: &Value) -> Vec<String> {
    if let Some(single) = opt_str(args, "id") {
        vec![single.to_string()]
    } else if let Some(arr) = args.get("ids").and_then(Value::as_array) {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    }
}

fn reopen_explicit_terminals(
    args: &Value,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> std::collections::HashMap<String, std::result::Result<Option<String>, String>> {
    let mut outcomes = std::collections::HashMap::new();
    let explicit_ids = explicit_terminal_ids(args);
    if explicit_ids.is_empty() {
        return outcomes;
    }
    let active = terminal::list_active_terminals();
    for req_id in explicit_ids {
        let is_alive = active.iter().any(|t| t.id == req_id && t.alive);
        if !is_alive {
            let res = reopen_if_dropped(&req_id, ctx, exec).map_err(|e| e.to_string());
            outcomes.insert(req_id, res);
        }
    }
    outcomes
}

fn select_target_terminals(args: &Value) -> Result<Vec<terminal::TerminalSnapshot>> {
    let active = terminal::list_active_terminals();
    let explicit_ids = explicit_terminal_ids(args);
    let client_f = opt_str(args, "client").map(str::to_ascii_lowercase);
    let vendor_f = opt_str(args, "vendor").map(str::to_ascii_lowercase);

    let selected: Vec<terminal::TerminalSnapshot> = active
        .into_iter()
        .filter(|t| {
            if !t.alive {
                return false;
            }
            if !explicit_ids.is_empty() {
                return explicit_ids.iter().any(|id| id == &t.id);
            }
            if let Some(cf) = &client_f {
                if !t
                    .client
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(cf))
                {
                    return false;
                }
            }
            if let Some(vf) = &vendor_f {
                if !t
                    .vendor
                    .as_deref()
                    .is_some_and(|v| v.to_ascii_lowercase().contains(vf))
                {
                    return false;
                }
            }
            true
        })
        .collect();

    if selected.is_empty() {
        return Err(ToolError::Failed(
            "nenhum terminal ativo compatível encontrado (abra sessões com `net_connect` primeiro)"
                .into(),
        ));
    }
    Ok(selected)
}

type BroadcastRow = (terminal::TerminalSnapshot, Result<(String, bool)>, u128);

fn terminal_progress_label(snap: &terminal::TerminalSnapshot) -> &str {
    snap.device
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| snap.host.as_deref().filter(|s| !s.trim().is_empty()))
        .unwrap_or(&snap.id)
}

fn emit_terminal_progress<T>(
    exec: &Exec<'_>,
    tool: &str,
    snap: &terminal::TerminalSnapshot,
    ms: u128,
    res: &Result<T>,
) {
    let label = terminal_progress_label(snap);
    let line = match res {
        Ok(_) => format!("[ok] {label} ({ms}ms)\n"),
        Err(e) => format!("[erro] {label}: {e}\n"),
    };
    exec.host.sink().push(crate::HostEvent::ToolProgress {
        tool: tool.to_string(),
        chunk: line,
    });
}

fn net_broadcast(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let command = str_arg(args, "command")?;
    let reopen_outcomes = reopen_explicit_terminals(args, ctx, exec);
    let targets = match select_target_terminals(args) {
        Ok(t) => t,
        Err(e) => {
            let reopen_errs: Vec<String> = reopen_outcomes
                .iter()
                .filter_map(|(id, r)| r.as_ref().err().map(|err| format!("{id}: {err}")))
                .collect();
            if reopen_errs.is_empty() {
                return Err(e);
            }
            return Err(ToolError::Failed(format!(
                "{e} (falha ao reabrir: {})",
                reopen_errs.join("; ")
            )));
        }
    };
    let auto_page = args["auto_page"].as_bool().unwrap_or(true);
    let explicit_timeout = args["timeout_secs"].as_u64();
    let workspace = ctx.workspace;
    let policy = ctx.policy;

    let results: Vec<BroadcastRow> = std::thread::scope(|s| {
        let handles: Vec<_> = targets
            .into_iter()
            .map(|snap| {
                let reopen_note = reopen_outcomes
                    .get(&snap.id)
                    .and_then(|r| r.as_ref().ok())
                    .and_then(|o| o.clone());
                s.spawn(move || {
                    let started = std::time::Instant::now();
                    let res = (|| -> Result<(String, bool)> {
                        exec.check()?;
                        let vendor = snap
                            .vendor
                            .as_deref()
                            .and_then(Vendor::parse)
                            .unwrap_or_default();
                        let (prepared, adjusted) = prepare_network_command(vendor, command)
                            .map_err(|why| {
                                ToolError::Failed(format!("não enviado pelo Zerith: {why}"))
                            })?;
                        let secs = explicit_timeout
                            .unwrap_or_else(|| slow_command_secs(vendor, &prepared).unwrap_or(20))
                            .clamp(2, 300);
                        let mut prefix = reopen_note.unwrap_or_default();
                        if let Some(adj) = adjusted {
                            prefix.push_str(&adj);
                            prefix.push('\n');
                        }
                        let mut attempt = terminal::send_session_command_with(
                            "net_broadcast",
                            &snap.id,
                            Some(&prepared),
                            None,
                            true,
                            None,
                            Duration::from_secs(secs),
                            auto_page,
                            true,
                            exec,
                        );
                        if attempt.is_err() {
                            let thread_ctx = CallCtx {
                                workspace,
                                policy,
                                memory: None,
                                scope: None,
                            };
                            if let Ok(Some(note)) = reopen_if_dropped(&snap.id, &thread_ctx, exec) {
                                prefix.push_str(&note);
                                attempt = terminal::send_session_command_with(
                                    "net_broadcast",
                                    &snap.id,
                                    Some(&prepared),
                                    None,
                                    true,
                                    None,
                                    Duration::from_secs(secs),
                                    auto_page,
                                    true,
                                    exec,
                                );
                            }
                        }
                        let (out, alive) = attempt?;
                        Ok((format!("{prefix}{out}"), alive))
                    })();
                    let ms = started.elapsed().as_millis();
                    emit_terminal_progress(exec, "net_broadcast", &snap, ms, &res);
                    (snap, res, ms)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let mut sections = Vec::with_capacity(results.len() + 2);
    sections.push(format!(
        "## Net Broadcast (`{command}` em {} host(s) em paralelo)",
        results.len()
    ));
    let mut summary_lines = Vec::new();
    let mut ok_count = 0usize;
    let mut err_count = 0usize;

    for (id, outcome) in &reopen_outcomes {
        if let Err(err) = outcome {
            err_count += 1;
            summary_lines.push(format!("- `[erro]` `{id}`: falha ao reabrir ({err})"));
            sections.push(format!("### {id} (ERRO)\n{err}"));
        }
    }

    for (snap, res, ms) in results {
        let title = snap.device.as_deref().unwrap_or(&snap.command);
        let host_label = snap.host.as_deref().unwrap_or("-");
        match res {
            Ok((out, alive)) => {
                if let Some(cli_err) = has_cli_error(&out) {
                    err_count += 1;
                    summary_lines.push(format!(
                        "- `[erro cli]` `{title}` ({} · {host_label} · {ms} ms): {cli_err}",
                        snap.id
                    ));
                } else if !alive {
                    err_count += 1;
                    summary_lines.push(format!(
                        "- `[sessão encerrou]` `{title}` ({} · {host_label} · {ms} ms)",
                        snap.id
                    ));
                } else {
                    ok_count += 1;
                    summary_lines.push(format!(
                        "- `[ok]` `{title}` ({} · {host_label} · {ms} ms)",
                        snap.id
                    ));
                }
                sections.push(format!(
                    "### {} ({} · {} · {} ms)\n```text\n{}\n```",
                    title, snap.id, host_label, ms, out
                ));
            }
            Err(e) => {
                err_count += 1;
                summary_lines.push(format!(
                    "- `[erro]` `{title}` ({} · {host_label}): {e}",
                    snap.id
                ));
                sections.push(format!(
                    "### {} ({} · {} · ERRO)\n{}",
                    title, snap.id, host_label, e
                ));
            }
        }
    }

    let total = ok_count + err_count;
    sections.push(format!(
        "### Resumo ({ok_count} ok, {err_count} erro(s), total {total})\n{}",
        summary_lines.join("\n")
    ));
    Ok(sections.join("\n\n"))
}

fn default_backup_command_for_vendor(vendor_str: Option<&str>) -> &'static str {
    vendor_str
        .and_then(Vendor::parse)
        .unwrap_or_default()
        .profile()
        .backup
}

fn sanitize_path_component(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        "default".into()
    } else {
        s
    }
}

fn format_utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

fn validate_backup_output(cfg_out: &str) -> Result<()> {
    if cfg_out.trim().is_empty() {
        return Err(ToolError::Failed(
            "captura de backup vazia; `latest.cfg` não foi alterado".into(),
        ));
    }
    if let Some(err_kind) = has_cli_error(cfg_out) {
        return Err(ToolError::Failed(format!(
            "erro CLI na captura de backup ({err_kind}); `latest.cfg` preservado"
        )));
    }
    if cfg_out.contains(terminal::UNSYNCED_NOTE)
        || cfg_out.contains("[tempo esgotado")
        || cfg_out.contains("[sem saída")
    {
        return Err(ToolError::Failed(
            "captura de backup incompleta (timeout/sem prompt); `latest.cfg` preservado".into(),
        ));
    }
    Ok(())
}

fn write_validated_backup(
    dir: &Path,
    cfg_out: &str,
    vendor: Option<Vendor>,
) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf, String)> {
    std::fs::create_dir_all(dir)?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let stamp = format_utc_stamp(now_secs);
    let mut history_path = dir.join(format!("{stamp}.cfg"));
    if history_path.exists() {
        for suffix in 2..1000 {
            let candidate = dir.join(format!("{stamp}-{suffix}.cfg"));
            if !candidate.exists() {
                history_path = candidate;
                break;
            }
        }
    }
    std::fs::write(&history_path, cfg_out)?;

    let latest_path = dir.join("latest.cfg");
    let previous = std::fs::read_to_string(&latest_path).ok();
    if let Some(ref prev_text) = previous {
        let _ = std::fs::write(dir.join("previous.cfg"), prev_text);
    }
    std::fs::write(&latest_path, cfg_out)?;

    let diff_summary = match previous {
        Some(prev_text) => compute_hierarchical_net_diff(&prev_text, cfg_out, vendor, false),
        None => "Primeiro backup registrado para este equipamento (sem versão anterior para diff)."
            .into(),
    };
    Ok((latest_path, history_path, diff_summary))
}

fn backup_one_terminal(
    snap: &terminal::TerminalSnapshot,
    custom_cmd: Option<&str>,
    timeout_secs: u64,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<String> {
    exec.check()?;
    let started = std::time::Instant::now();
    let res = backup_one_terminal_inner(snap, custom_cmd, timeout_secs, ctx, exec);
    emit_terminal_progress(
        exec,
        "net_backup",
        snap,
        started.elapsed().as_millis(),
        &res,
    );
    res
}

fn backup_one_terminal_inner(
    snap: &terminal::TerminalSnapshot,
    custom_cmd: Option<&str>,
    timeout_secs: u64,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<String> {
    exec.check()?;
    if !snap.alive {
        let _ = reopen_if_dropped(&snap.id, ctx, exec);
    }
    let cmd =
        custom_cmd.unwrap_or_else(|| default_backup_command_for_vendor(snap.vendor.as_deref()));
    let (cfg_out, _alive) = terminal::send_session_command_with(
        "net_backup",
        &snap.id,
        Some(cmd),
        None,
        true,
        None,
        Duration::from_secs(timeout_secs),
        true,
        true,
        exec,
    )?;
    validate_backup_output(&cfg_out)?;

    let client_dir = sanitize_path_component(snap.client.as_deref().unwrap_or("geral"));
    let dev_raw = snap
        .device
        .as_deref()
        .and_then(|d| d.rsplit('/').next())
        .or(snap.host.as_deref())
        .unwrap_or(&snap.id);
    let dev_dir = sanitize_path_component(dev_raw);
    let dir = ctx
        .workspace
        .join("backups")
        .join(&client_dir)
        .join(&dev_dir);
    let vendor = snap.vendor.as_deref().and_then(Vendor::parse);
    let (latest_path, history_path, diff_summary) = write_validated_backup(&dir, &cfg_out, vendor)?;

    Ok(format!(
        "### Backup `{}` ({})\n- **Arquivo salvo:** `{}` ({} bytes)\n- **Histórico:** `{}`\n\n{}",
        snap.device.as_deref().unwrap_or(&snap.id),
        cmd,
        latest_path.display(),
        cfg_out.len(),
        history_path.display(),
        diff_summary
    ))
}

fn connect_inventory_device_for_backup(
    dev: &DeviceEntry,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<terminal::TerminalSnapshot> {
    let mut connect_args = json!({
        "device": dev.display_qualified_name(),
        "auto_vpn": true,
        "disable_paging": true,
    });
    if let Some(c) = dev.client.as_deref().filter(|s| !s.trim().is_empty()) {
        connect_args["client"] = json!(c);
    }
    let out = net_connect(&connect_args, ctx, exec)?;
    let term_id = out
        .lines()
        .find_map(|l| {
            l.split_whitespace()
                .next()
                .filter(|w| w.starts_with("term-"))
        })
        .ok_or_else(|| ToolError::Failed("net_connect não retornou ID de terminal".into()))?;
    terminal::list_active_terminals()
        .into_iter()
        .find(|t| t.id == term_id && t.alive)
        .ok_or_else(|| {
            ToolError::Failed(format!(
                "sessão `{term_id}` encerrada logo após conectar a `{}`",
                dev.display_qualified_name()
            ))
        })
}

fn snapshot_matches_device(snap: &terminal::TerminalSnapshot, dev: &DeviceEntry) -> bool {
    if !snap.alive {
        return false;
    }
    let qual = dev.display_qualified_name().to_ascii_lowercase();
    let name_low = dev.name.trim().to_ascii_lowercase();
    let host_target = dev
        .serial_port
        .as_deref()
        .unwrap_or(&dev.host)
        .trim()
        .to_ascii_lowercase();
    if let Some(s_dev) = snap.device.as_deref() {
        let s_low = s_dev.trim().to_ascii_lowercase();
        if s_low == qual || s_low == name_low {
            return true;
        }
        // Another named device on the same address (several boxes behind one
        // NAT or jump host, each on its own port): not this one. Matching by
        // host alone backed up the first open terminal for every device.
        if !s_low.is_empty() {
            return false;
        }
    }
    if let Some(s_host) = snap.host.as_deref() {
        if !host_target.is_empty() && s_host.trim().eq_ignore_ascii_case(&host_target) {
            return true;
        }
    }
    false
}

fn net_backup(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let _ = reopen_explicit_terminals(args, ctx, exec);
    let custom_cmd = opt_str(args, "command");
    let timeout_secs = args["timeout_secs"].as_u64().unwrap_or(45).clamp(5, 300);
    let explicit_ids = explicit_terminal_ids(args);
    let mut pre_errors: Vec<String> = Vec::new();

    let targets: Vec<terminal::TerminalSnapshot> = if !explicit_ids.is_empty() {
        select_target_terminals(args)?
    } else if let Some(device_name) = opt_str(args, "device") {
        let root = zerith_core::Paths::resolve().root().to_path_buf();
        let client_f = opt_str(args, "client");
        let inv = load_inventory(ctx.workspace, Some(&root)).map_err(ToolError::Failed)?;
        let dev = find_inventory_device(&inv, device_name, client_f).map_err(ToolError::Failed)?;
        let active = terminal::list_active_terminals();
        if let Some(existing) = active
            .into_iter()
            .find(|t| snapshot_matches_device(t, &dev))
        {
            vec![existing]
        } else {
            vec![connect_inventory_device_for_backup(&dev, ctx, exec)?]
        }
    } else if let Some(client_name) = opt_str(args, "client") {
        let client_low = client_name.to_ascii_lowercase();
        let mut selected: Vec<terminal::TerminalSnapshot> = terminal::list_active_terminals()
            .into_iter()
            .filter(|t| {
                t.alive
                    && t.client
                        .as_deref()
                        .is_some_and(|c| c.to_ascii_lowercase().contains(&client_low))
            })
            .collect();
        let root = zerith_core::Paths::resolve().root().to_path_buf();
        if let Ok(inv) = load_inventory(ctx.workspace, Some(&root)) {
            for dev in inv.into_iter().filter(|d| {
                d.client
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(&client_low))
            }) {
                exec.check()?;
                if selected.iter().any(|t| snapshot_matches_device(t, &dev)) {
                    continue;
                }
                match connect_inventory_device_for_backup(&dev, ctx, exec) {
                    Ok(snap) => selected.push(snap),
                    Err(e) => pre_errors.push(format!(
                        "### Backup `{}` (ERRO ao conectar)\n{}",
                        dev.display_qualified_name(),
                        e
                    )),
                }
            }
        }
        if selected.is_empty() {
            if !pre_errors.is_empty() {
                return Ok(pre_errors.join("\n\n---\n\n"));
            }
            return Err(ToolError::Failed(format!(
                "nenhum terminal ativo ou dispositivo no inventário encontrado para o cliente `{client_name}`"
            )));
        }
        selected
    } else {
        select_target_terminals(args)?
    };

    if targets.len() <= 1 && pre_errors.is_empty() {
        let mut reports = Vec::with_capacity(targets.len());
        for snap in &targets {
            reports.push(backup_one_terminal(
                snap,
                custom_cmd,
                timeout_secs,
                ctx,
                exec,
            )?);
        }
        return Ok(reports.join("\n\n---\n\n"));
    }

    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let workers = targets.len().clamp(1, 16);
    let slots: Vec<Mutex<Option<Result<String>>>> =
        (0..targets.len()).map(|_| Mutex::new(None)).collect();
    let workspace = ctx.workspace;
    let policy = ctx.policy;
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let thread_ctx = CallCtx {
                    workspace,
                    policy,
                    memory: None,
                    scope: None,
                };
                loop {
                    if exec.cancel.is_cancelled() {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(snap) = targets.get(idx) else { break };
                    let res =
                        backup_one_terminal(snap, custom_cmd, timeout_secs, &thread_ctx, exec);
                    if let Ok(mut g) = slots[idx].lock() {
                        *g = Some(res);
                    }
                }
            });
        }
    });
    exec.check()?;
    let mut reports = pre_errors;
    for (idx, slot) in slots.into_iter().enumerate() {
        if let Some(res) = slot.into_inner().ok().flatten() {
            match res {
                Ok(report) => reports.push(report),
                Err(e) => {
                    let label = targets[idx].device.as_deref().unwrap_or(&targets[idx].id);
                    reports.push(format!("### Backup `{label}` (ERRO)\n{e}"));
                }
            }
        }
    }
    Ok(reports.join("\n\n---\n\n"))
}

pub fn discover_local_serial_ports() -> Vec<(String, String)> {
    let mut found = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(out) = std::process::Command::new("powershell")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-CimInstance Win32_PnPEntity | Where-Object { $_.Name -match '\\(COM\\d+\\)' } | ForEach-Object { $_.Name }",
            ])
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

fn serial_ports(_args: &Value, _ctx: &CallCtx<'_>, _exec: &Exec<'_>) -> Result<String> {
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

const SCP_ASKPASS_ENV: &str = "ZERITH_SCP_PASSWORD";

struct AskPassScript(std::path::PathBuf);

impl AskPassScript {
    fn create() -> std::io::Result<Self> {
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

    fn apply_env(&self, cmd: &mut std::process::Command, password: &str) {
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

fn run_command_cancellable(
    cmd: &mut std::process::Command,
    exec: &Exec<'_>,
) -> std::result::Result<std::process::Output, ToolError> {
    use std::io::Read;
    use std::process::Stdio;
    exec.check()?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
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

fn build_scp_args_with(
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

fn should_retry_scp_legacy_protocol(stderr: &str) -> bool {
    let low = stderr.to_ascii_lowercase();
    low.contains("subsystem request failed")
        || low.contains("connection closed")
        || low.contains("sftp-server")
        || low.contains("protocol error")
        || low.contains("received message too long")
}

fn scp_rejected_legacy_flag(stderr: &str) -> bool {
    let low = stderr.to_ascii_lowercase();
    low.contains("unknown option")
        || low.contains("illegal option")
        || low.contains("invalid option")
        || low.contains("bad option")
}

fn run_scp_once(
    scp_args: &[String],
    askpass: Option<(&AskPassScript, &str)>,
    exec: &Exec<'_>,
) -> Result<std::process::Output> {
    let mut cmd = std::process::Command::new("scp");
    cmd.args(scp_args);
    if let Some((script, pw)) = askpass {
        script.apply_env(&mut cmd, pw);
    }
    run_command_cancellable(&mut cmd, exec).map_err(|e| match e {
        ToolError::Cancelled | ToolError::Timeout(_) => e,
        other => ToolError::Failed(format!("falha ao executar `scp`: {other}")),
    })
}

fn net_transfer(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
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
    if auto_vpn {
        if let Some(vpn_name) = dev.vpn.as_deref().filter(|s| !s.trim().is_empty()) {
            let msg = ensure_exclusive_wireguard_vpn(vpn_name, ctx.workspace, &root)
                .map_err(ToolError::Failed)?;
            vpn_note = format!("[VPN: {msg}]\n");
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

    let password: Option<String> = if let Some(pw) = opt_str(args, "password") {
        zerith_core::secrets::remember_known(pw);
        Some(pw.to_string())
    } else if let Some(secret_name) = dev.secret_ref.as_deref() {
        let val = zerith_core::secrets::get_secret(secret_name).map_err(|e| {
            ToolError::Failed(format!(
                "segredo `{secret_name}` não encontrado no cofre ({e}); peça: zerith secret set {secret_name}"
            ))
        })?;
        Some(val)
    } else {
        None
    };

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
    let started = std::time::Instant::now();
    let mut out = run_scp_once(&scp_args, ask_ref, exec)?;
    let mut used_legacy_scp = false;
    if !out.status.success() {
        let first_stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if should_retry_scp_legacy_protocol(&first_stderr) {
            let legacy_args =
                build_scp_args_with(&dev, direction, &local_path, remote_raw, batch_mode, true)
                    .map_err(ToolError::BadArguments)?;
            let retry_out = run_scp_once(&legacy_args, ask_ref, exec)?;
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
    let elapsed_ms = started.elapsed().as_millis();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(ToolError::Failed(format!(
            "scp falhou ({}): {}",
            out.status,
            if stderr.is_empty() {
                "verifique chave SSH ou permissão no destino".into()
            } else {
                stderr
            }
        )));
    }
    let size_bytes = std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);
    let legacy_note = if used_legacy_scp {
        "\n- **Protocolo:** SCP legado (`-O`, fallback após erro SFTP)"
    } else {
        ""
    };
    Ok(format!(
        "{vpn_note}## Net Transfer ({})\n- **Dispositivo:** `{}` ({})\n- **Local:** `{}` ({} bytes)\n- **Remoto:** `{}`{legacy_note}\n- **Tempo:** {} ms",
        direction.to_ascii_uppercase(),
        dev.display_qualified_name(),
        dev.host,
        local_path.display(),
        size_bytes,
        remote_raw,
        elapsed_ms
    ))
}

#[derive(Debug, Clone, PartialEq)]
pub struct RttStats {
    pub sent: usize,
    pub received: usize,
    pub loss_pct: f64,
    pub min_ms: f64,
    pub avg_ms: f64,
    pub max_ms: f64,
    pub jitter_ms: f64,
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

fn measure_icmp_rtt(host: &str, count: usize, exec: &Exec<'_>) -> Result<Option<RttStats>> {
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

fn ping_with_df_mtu(host: &str, total_ip_mtu: u16, exec: &Exec<'_>) -> Result<bool> {
    exec.check()?;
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

fn mtu_profile_label(mtu: u16) -> &'static str {
    match mtu {
        1500 => "Ethernet Padrão (1500) — sem encapsulamento redutor",
        1492 => "PPPoE (1492) — overhead de 8 bytes PPPoE",
        1450..=1499 => "VLAN / MPLS / QinQ / PPPoE",
        1420..=1449 => "WireGuard VPN / Túnel (1420–1449)",
        1400..=1419 => "IPsec / L2TP / VXLAN (1400–1419)",
        _ => "GRE + IPsec / Túnel Restrito (1280–1399)",
    }
}

fn discover_path_mtu(host: &str, exec: &Exec<'_>) -> Result<Option<(u16, &'static str)>> {
    Ok(binary_search_mtu(|mtu| ping_with_df_mtu(host, mtu, exec))?
        .map(|mtu| (mtu, mtu_profile_label(mtu))))
}

fn net_path(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Instant;

    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let (target_host, target_port, label_prefix) = if opt_str(args, "device").is_some() {
        let dev = resolve_connect_device(args, ctx)?;
        if let Some(vpn_name) = dev.vpn.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = ensure_exclusive_wireguard_vpn(vpn_name, ctx.workspace, &root);
        }
        (
            dev.host.clone(),
            args["port"].as_u64().map(|p| p as u16).unwrap_or(dev.port),
            format!("{} ({})", dev.display_qualified_name(), dev.host),
        )
    } else {
        let h = str_arg(args, "host")?.trim().to_string();
        let p = args["port"].as_u64().unwrap_or(22).min(65535) as u16;
        (h.clone(), p, h)
    };
    validate_ssh_token("host", &target_host).map_err(ToolError::BadArguments)?;

    let count = args["count"].as_u64().unwrap_or(4).clamp(1, 10) as usize;
    let discover_mtu = args["discover_mtu"].as_bool().unwrap_or(true);
    let run_trace = args["traceroute"].as_bool().unwrap_or(false);

    // 1. Measure RTT, loss & jitter via ICMP ping first; fall back to TCP connect if ICMP fails/is blocked.
    exec.check()?;
    let icmp_stats = measure_icmp_rtt(&target_host, count, exec)?;
    let (proto_label, stats) = if let Some(icmp) = icmp_stats {
        ("ICMP".to_string(), icmp)
    } else {
        let mut samples_ms = Vec::with_capacity(count);
        if let Some(addr) = (target_host.as_str(), target_port)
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
        (
            format!("TCP/{target_port} — fallback ICMP indisponível"),
            compute_rtt_jitter_stats(count, &samples_ms),
        )
    };

    let mut lines = vec![format!("## Net Path Diagnostics — `{label_prefix}`")];
    lines.push(format!(
        "- **Latência & Jitter ({proto_label}):** enviados={}, recebidos={}, perda=`{:.0}%` · min=`{:.1} ms` · avg=`{:.1} ms` · max=`{:.1} ms` · **jitter=`{:.1} ms`**",
        stats.sent, stats.received, stats.loss_pct, stats.min_ms, stats.avg_ms, stats.max_ms, stats.jitter_ms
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

    // 3. Optional Traceroute
    if run_trace {
        exec.check()?;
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

    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Descrição diz o que faz, quando usar e o que devolve; propaganda só
    /// gasta schema em toda requisição.
    #[test]
    fn network_descriptions_carry_no_marketing() {
        for t in all() {
            let s = t.spec();
            let text = format!("{} {} {}", s.description, s.returns, s.parameters).to_lowercase();
            for word in [
                "alta velocidade",
                "poderos",
                "100%",
                "automaticamente",
                "!\"",
            ] {
                assert!(!text.contains(word), "{}: {word}", s.name);
            }
            assert!(s.description.chars().count() < 600, "{}", s.name);
        }
    }

    #[test]
    fn inventory_parses_and_merges_workspace_over_global() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(ws.join(".zerith")).unwrap();
        std::fs::write(
            root.join("inventory.toml"),
            r#"
[[devices]]
name = "core-01"
host = "10.0.0.1"
user = "admin"
vendor = "cisco_ios"
role = "core"
tags = ["global"]
"#,
        )
        .unwrap();
        std::fs::write(
            ws.join(".zerith/inventory.toml"),
            r#"
[[devices]]
name = "core-01"
host = "10.0.0.99"
user = "netops"
vendor = "huawei_vrp"
role = "border"
secret_ref = "netops_key"
jump_host = "bastion@192.0.2.5"
legacy_ssh = true
tags = ["bgp"]
"#,
        )
        .unwrap();

        let list = load_inventory(&ws, Some(&root)).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].host, "10.0.0.99");
        assert_eq!(list[0].vendor, Vendor::HuaweiVrp);
        assert_eq!(list[0].role, DeviceRole::Border);
        assert!(list[0].legacy_ssh);

        let ssh = build_ssh_command(&list[0]).unwrap();
        assert!(ssh.contains("-J bastion@192.0.2.5"), "{ssh}");
        assert!(ssh.contains("diffie-hellman-group14-sha1"), "{ssh}");
        assert!(ssh.contains("MACs=+hmac-sha1"), "{ssh}");
        assert!(ssh.contains("netops@10.0.0.99"), "{ssh}");
        // With a key file, only that key is offered.
        let mut keyed = list[0].clone();
        keyed.identity_file = Some("~/.ssh/id_ed25519".into());
        let ssh = build_ssh_command(&keyed).unwrap();
        assert!(ssh.contains("IdentitiesOnly=yes"), "{ssh}");
    }

    #[test]
    fn ssh_builder_rejects_flag_and_shell_injection() {
        let mut dev = DeviceEntry {
            host: "-oProxyCommand=id".into(),
            user: "admin".into(),
            ..Default::default()
        };
        assert!(build_ssh_command(&dev).is_err());
        for bad in [
            "10.0.0.1;id",
            "host > /tmp/pwned",
            "host</etc/passwd",
            "host$(id)",
            "host`id`",
            "host(1)",
            "host'x",
            "host\"x",
            "host\\x",
            "host*",
        ] {
            dev.host = bad.into();
            assert!(build_ssh_command(&dev).is_err(), "{bad}");
        }
    }

    #[test]
    fn linux_reads_that_change_state_are_not_read_only() {
        for c in [
            "ip route del default",
            "ip route flush table main",
            "ip route replace default via 10.0.0.1",
            "ip addr flush dev eth0",
            "ip addr del 10.0.0.2/24 dev eth0",
            "ip neigh flush all",
            "ss -K dst 10.0.0.1",
            "cat $(systemctl stop networking)",
            "uptime `reboot`",
        ] {
            assert_eq!(
                classify_network_command(Vendor::Linux, c),
                NetCmdRisk::Mutation,
                "{c}"
            );
        }
        for (v, c) in [
            (Vendor::Linux, "ip route"),
            (Vendor::Linux, "ip -br addr"),
            (Vendor::Linux, "ss -tunap"),
            (Vendor::Linux, "systemctl status bird"),
            (Vendor::Linux, "uptime"),
            (Vendor::Proxmox, "qm list"),
            (Vendor::UbiquitiAirOs, "mca-status"),
        ] {
            assert_eq!(classify_network_command(v, c), NetCmdRisk::ReadOnly, "{c}");
        }
    }

    #[test]
    fn vendor_syntax_cannot_hide_a_command_in_a_read() {
        for (v, c) in [
            (
                Vendor::MikrotikRouterOs,
                "/user print where [/user/add name=x group=full password=y]",
            ),
            (
                Vendor::MikrotikRouterOs,
                "/interface print where [/interface/disable ether1]",
            ),
            (Vendor::CiscoNxos, "show run > bootflash:x.cfg"),
            (Vendor::VyOS, "sh -c 'sudo reboot'"),
        ] {
            assert_ne!(classify_network_command(v, c), NetCmdRisk::ReadOnly, "{c}");
        }
        for (v, c) in [
            (Vendor::MikrotikRouterOs, "/ip address print"),
            (Vendor::CiscoNxos, "show run"),
            (Vendor::CiscoIos, "sh ip int br"),
            (Vendor::VyOS, "show interfaces"),
        ] {
            assert_eq!(classify_network_command(v, c), NetCmdRisk::ReadOnly, "{c}");
        }
    }

    /// Three boxes on one address, each on its own port (behind a NAT or in
    /// a lab): each open terminal matches only its own device.
    #[test]
    fn a_terminal_matches_only_its_own_device_on_a_shared_host() {
        let snap = |device: &str| terminal::TerminalSnapshot {
            id: format!("t-{device}"),
            command: String::new(),
            alive: true,
            busy: false,
            vendor: None,
            device: Some(format!("isp-lab/{device}")),
            host: Some("127.0.0.1".into()),
            role: None,
            client: Some("isp-lab".into()),
            vpn: None,
            transport: None,
            idle_secs: 0,
        };
        let dev = |name: &str| DeviceEntry {
            name: name.into(),
            client: Some("isp-lab".into()),
            host: "127.0.0.1".into(),
            ..DeviceEntry::default()
        };
        let open = [snap("borda-1"), snap("borda-2"), snap("agreg-1")];
        for want in ["borda-1", "borda-2", "agreg-1"] {
            let hits: Vec<_> = open
                .iter()
                .filter(|t| snapshot_matches_device(t, &dev(want)))
                .map(|t| t.id.clone())
                .collect();
            assert_eq!(hits, [format!("t-{want}")], "{want}");
        }
        // A terminal opened by hand (no device name) still matches by host.
        let mut bare = snap("x");
        bare.device = None;
        assert!(snapshot_matches_device(&bare, &dev("borda-2")));
    }

    #[test]
    fn dangerous_commands_behind_wrappers_and_other_spellings() {
        for (v, c) in [
            (Vendor::CiscoIos, "do reload"),
            (Vendor::CiscoIos, "rel"),
            (Vendor::CiscoIos, "wr er"),
            (Vendor::CiscoIos, "configure replace flash:base.cfg force"),
            (Vendor::CiscoXr, "commit replace"),
            (Vendor::JuniperJunos, "run request system reboot"),
            (Vendor::JuniperJunos, "load override terminal"),
            (Vendor::MikrotikRouterOs, "/system/reboot"),
            (Vendor::MikrotikRouterOs, "system reboot"),
            (Vendor::MikrotikRouterOs, "/system/reset-configuration"),
            (Vendor::Linux, "sudo reboot"),
            (Vendor::Linux, "shutdown -r now"),
            (Vendor::Linux, "systemctl reboot"),
            (Vendor::Linux, "iptables -t nat -F"),
            (Vendor::HuaweiVrp, "undo bgp 65000"),
            (Vendor::HuaweiOlt, "ont delete 0 all"),
        ] {
            assert_eq!(
                classify_network_command(v, c),
                NetCmdRisk::Dangerous,
                "{v:?} {c}"
            );
        }
        // Not dangerous: words that only look alike.
        for (v, c) in [
            (Vendor::CiscoIos, "show reload"),
            (Vendor::CiscoIos, "write memory"),
            (Vendor::CiscoIos, "no shutdown"),
            (Vendor::Linux, "iptables -L -n"),
        ] {
            assert_ne!(classify_network_command(v, c), NetCmdRisk::Dangerous, "{c}");
        }
    }

    #[test]
    fn network_command_classifier_distinguishes_readonly_mutation_and_dangerous() {
        assert_eq!(
            classify_network_command(Vendor::CiscoIos, "show ip bgp summary | inc Estab"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::HuaweiVrp, "display bgp peer"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::JuniperJunos, "show route 192.0.2.0/24"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::MikrotikRouterOs, "/ip route print detail"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::FortinetFortiOs, "get system status"),
            NetCmdRisk::ReadOnly
        );

        assert_eq!(
            classify_network_command(Vendor::CiscoIos, "configure terminal"),
            NetCmdRisk::Mutation
        );
        assert_eq!(
            classify_network_command(
                Vendor::MikrotikRouterOs,
                "/ip route add dst-address=0.0.0.0/0 gateway=10.0.0.1"
            ),
            NetCmdRisk::Mutation
        );
        assert_eq!(
            classify_network_command(Vendor::CiscoIos, "show run; reload"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            classify_network_command(Vendor::HuaweiVrp, "reset saved-configuration"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            classify_network_command(Vendor::JuniperJunos, "request system reboot"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            classify_network_command(Vendor::MikrotikRouterOs, "/system reset-configuration"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            classify_network_command(Vendor::FortinetFortiOs, "execute factoryreset"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            classify_network_command(Vendor::CiscoIos, "shutdown"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            classify_network_command(Vendor::CiscoIos, "no shutdown"),
            NetCmdRisk::Mutation
        );
    }

    #[test]
    fn vendor_disable_paging_cmds_match_platforms() {
        assert_eq!(
            Vendor::CiscoIos.disable_paging_cmd(),
            Some("terminal length 0")
        );
        assert_eq!(
            Vendor::HuaweiVrp.disable_paging_cmd(),
            Some("screen-length 0 temporary")
        );
        assert_eq!(
            Vendor::JuniperJunos.disable_paging_cmd(),
            Some("set cli screen-length 0")
        );
        assert_eq!(Vendor::MikrotikRouterOs.disable_paging_cmd(), None);
    }

    #[test]
    fn vendor_table_names_aliases_prompts_markers_and_roles() {
        // Every vendor has one row, its name and aliases parse back to it,
        // and serde writes the same name.
        for p in VENDOR_PROFILES {
            assert_eq!(Vendor::parse(p.name), Some(p.vendor), "{}", p.name);
            assert_eq!(p.vendor.as_str(), p.name);
            assert_eq!(
                serde_json::to_string(&p.vendor).unwrap(),
                format!("\"{}\"", p.name)
            );
            for a in p.aliases {
                assert_eq!(Vendor::parse(a), Some(p.vendor), "{a}");
            }
        }
        for (raw, v) in [
            ("MA5608T", Vendor::HuaweiOlt),
            ("huawei-smartax", Vendor::HuaweiOlt),
            ("zxan", Vendor::ZteOlt),
            ("vsol", Vendor::VsolOlt),
            ("V1600G", Vendor::VsolOlt),
            ("edgerouter", Vendor::VyOS),
        ] {
            assert_eq!(Vendor::parse(raw), Some(v), "{raw}");
        }

        let prompt = |v: Vendor, l: &str| v.prompt_regex().unwrap().is_match(l);
        assert!(prompt(Vendor::HuaweiOlt, "MA5800-X7>"));
        assert!(prompt(Vendor::HuaweiOlt, "MA5800-X7(config-if-gpon-0/1)#"));
        assert!(!prompt(Vendor::HuaweiOlt, "MA5800-X7#display board 0"));
        assert!(prompt(Vendor::ZteOlt, "ZXAN(config)#"));
        assert!(prompt(Vendor::ZteOlt, "C320-OLT>"));
        assert!(prompt(Vendor::ParksOlt, "Parks(config)#"));
        assert!(prompt(Vendor::VsolOlt, "V1600G(config-pon-0/1)#"));
        assert!(prompt(Vendor::VsolOlt, "OLT|POP-1#"));
        assert!(prompt(Vendor::FiberHomeOlt, r"Admin\service#"));
        assert!(prompt(Vendor::FiberHomeOlt, "User>"));
        assert!(prompt(
            Vendor::DatacomDmos,
            "DM4610(config-gigabit-ethernet-1/1/1)#"
        ));
        assert!(prompt(Vendor::VyOS, "ubnt@erx:~$"));
        assert!(Vendor::Generic.prompt_regex().is_none());

        assert_eq!(
            Vendor::MikrotikRouterOs.end_marker_cmd("M").as_deref(),
            Some(":put \"M\"")
        );
        assert_eq!(Vendor::Linux.end_marker_cmd("M").as_deref(), Some("echo M"));
        assert_eq!(Vendor::ZteOlt.end_marker_cmd("M"), None);
        assert_eq!(
            default_backup_command_for_vendor(Some("vsol")),
            "show running-config"
        );
        assert_eq!(
            classify_network_command(Vendor::VsolOlt, "show onu info"),
            NetCmdRisk::ReadOnly
        );

        assert!(DeviceRole::parse("olt").unwrap().is_critical());
        assert!(DeviceRole::parse("bras").unwrap().is_critical());
        assert!(!DeviceRole::parse("switch").unwrap().is_critical());
        assert!(!DeviceRole::parse("onu").unwrap().is_critical());
    }

    #[test]
    fn net_diff_groups_by_stanza_generates_rollback_and_respects_sanitize_flag() {
        let before = r#"
! Last configuration change at 12:00:00 UTC
ntp clock-period 17179869
hostname CORE-01
snmp-server community MinhaComunidadePrivada RO
interface GigabitEthernet0/0/1
 description Link-Operadora-A
 ip address 10.10.10.1 255.255.255.252
 no shutdown
router bgp 65001
 neighbor 10.10.10.2 remote-as 65002
 neighbor 10.10.10.2 password 7 SegredoBGP123
"#;
        let after = r#"
! Last configuration change at 14:30:00 UTC
ntp clock-period 17199999
hostname CORE-01
snmp-server community MinhaComunidadeNova RO
interface GigabitEthernet0/0/1
 description Link-Operadora-A-Upgrade
 ip address 10.10.10.1 255.255.255.252
 ip mtu 1500
 no shutdown
router bgp 65001
 neighbor 10.10.10.2 remote-as 65099
 neighbor 10.10.10.2 password 7 SegredoBGPNovo
"#;

        // Default sanitize_secrets=false preserves 100% of secrets for full consulting visibility
        let full = compute_hierarchical_net_diff(before, after, None, false);
        assert!(full.contains("SegredoBGPNovo"), "{full}");
        assert!(full.contains("MinhaComunidadeNova"), "{full}");
        assert!(
            full.contains("[~ bloco: interface GigabitEthernet0/0/1]"),
            "{full}"
        );
        assert!(full.contains("+ ip mtu 1500"), "{full}");
        assert!(full.contains("### Rollback Sugerido"), "{full}");
        assert!(full.contains("no ip mtu 1500"), "{full}");

        // Huawei VRP rollback uses `undo` and `quit`
        let vrp = compute_hierarchical_net_diff(before, after, Some(Vendor::HuaweiVrp), false);
        assert!(vrp.contains("undo ip mtu 1500"), "{vrp}");
        assert!(vrp.contains("\nquit"), "{vrp}");

        // Opt-in sanitize_secrets=true masks secrets for external report sharing
        let sanitized = compute_hierarchical_net_diff(before, after, None, true);
        assert!(!sanitized.contains("SegredoBGPNovo"), "{sanitized}");
        assert!(!sanitized.contains("MinhaComunidadeNova"), "{sanitized}");
        assert!(sanitized.contains("<REDACTED>"), "{sanitized}");
    }

    #[test]
    fn net_probe_detects_open_port_banner_and_closed_port() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let open_port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let _ = sock.write_all(b"SSH-2.0-ROSSSH\r\n");
            }
        });

        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let rows = probe_hosts_tcp(
            &["127.0.0.1".to_string()],
            &[open_port, closed_port],
            Duration::from_millis(800),
            true,
        );
        assert_eq!(rows.len(), 2);
        let open_row = rows.iter().find(|r| r.port == open_port).unwrap();
        assert!(open_row.open);
        assert!(open_row.rtt_ms.is_some());
        assert!(
            open_row.detail.contains("SSH-2.0-ROSSSH"),
            "{:?}",
            open_row.detail
        );

        let closed_row = rows.iter().find(|r| r.port == closed_port).unwrap();
        assert!(!closed_row.open);
    }

    #[test]
    fn telnet_and_serial_builders_validate_and_format_commands() {
        let mut dev = DeviceEntry {
            name: "olt-01".into(),
            host: "10.0.0.50".into(),
            port: 23,
            user: "admin".into(),
            transport: DeviceTransport::Telnet,
            ..Default::default()
        };
        assert_eq!(
            build_connect_command(&dev).unwrap(),
            "telnet://10.0.0.50:23"
        );

        dev.transport = DeviceTransport::Ssh;
        let ssh_cmd = build_connect_command(&dev).unwrap();
        assert!(
            ssh_cmd.contains("StrictHostKeyChecking=accept-new"),
            "{ssh_cmd}"
        );

        dev.transport = DeviceTransport::Serial;
        dev.serial_port = Some("COM4".into());
        dev.baud_rate = 115200;
        let win_ser = build_connect_command(&dev).unwrap();
        assert!(win_ser.contains("'COM4',115200"), "{win_ser}");

        dev.serial_port = Some("/dev/ttyUSB0".into());
        dev.baud_rate = 9600;
        let nix_ser = build_connect_command(&dev).unwrap();
        assert!(nix_ser.contains("/dev/ttyUSB0 9600"), "{nix_ser}");

        dev.serial_port = Some("COM4;calc".into());
        assert!(build_connect_command(&dev).is_err());
        dev.serial_port = Some("/dev/ttyUSB0;rm".into());
        assert!(build_connect_command(&dev).is_err());
    }

    /// A router on a local socket (telnet transport, no IAC): prompt, then
    /// per command: `route check` loops a RouterOS monitor frame until `q`;
    /// `/slow` prints changing lines until Ctrl+C; `show run` pages three
    /// times on ` --More-- `; anything else answers `ok: <cmd>`.
    fn fake_router(prompt: &'static str) -> u16 {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = l.accept() else { return };
            s.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            // Err: connection gone; Ok(None): nothing typed yet.
            let key = |s: &mut std::net::TcpStream| -> std::result::Result<Option<u8>, ()> {
                let mut b = [0u8; 1];
                match s.read(&mut b) {
                    Ok(0) => Err(()),
                    Ok(_) => Ok(Some(b[0])),
                    Err(_) => Ok(None),
                }
            };
            let wait_for =
                |s: &mut std::net::TcpStream,
                 want: u8,
                 tick: &mut dyn FnMut(&mut std::net::TcpStream)| {
                    let until = std::time::Instant::now() + Duration::from_secs(30);
                    while std::time::Instant::now() < until {
                        match key(s) {
                            Err(()) => return false,
                            Ok(Some(b)) if b == want => return true,
                            _ => tick(s),
                        }
                    }
                    false
                };
            let _ = s.write_all(prompt.as_bytes());
            let mut line = Vec::new();
            // `shutdown` takes Gi0/1 down in `show ip interface brief`
            // until `no shutdown` (net_change snapshot test).
            let mut gi1_down = false;
            loop {
                let b = match key(&mut s) {
                    Err(()) => return,
                    Ok(None) => continue,
                    Ok(Some(b)) => b,
                };
                if b != b'\r' && b != b'\n' {
                    line.push(b);
                    continue;
                }
                if line.is_empty() {
                    continue;
                }
                let cmd = String::from_utf8_lossy(&std::mem::take(&mut line)).to_string();
                let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
                if cmd.contains("route check") {
                    let ok = wait_for(&mut s, b'q', &mut |s| {
                        let _ = s.write_all(
                            b"      status: ok\r\n   interface: sfp-sfpplus1\r\n     nexthop: 179.108.156.1\r\n-- [Q quit|D dump|C-z pause]\r\n",
                        );
                    });
                    if !ok {
                        return;
                    }
                } else if cmd == "/slow" {
                    let mut n = 0;
                    if !wait_for(&mut s, 3, &mut |s| {
                        n += 1;
                        let _ = s.write_all(format!("aguardando {n}\r\n").as_bytes());
                        std::thread::sleep(Duration::from_millis(200));
                    }) {
                        return;
                    }
                    let _ = s.write_all(b"^C\r\n");
                } else if cmd == "show run" {
                    for page in 0..3 {
                        let _ = s.write_all(
                            format!("linha {page}a\r\nlinha {page}b\r\n --More-- ").as_bytes(),
                        );
                        if !wait_for(&mut s, b' ', &mut |_| {}) {
                            return;
                        }
                    }
                    let _ = s.write_all(b"\r\nend\r\n");
                } else if cmd == "sh clock" {
                    let _ = s.write_all(b"*12:30:45.123 UTC Wed Dec 2 2026\r\n");
                } else if cmd == "show ip interface brief" {
                    let gi1 = if gi1_down {
                        "administratively down down    "
                    } else {
                        "up                    up      "
                    };
                    let _ = s.write_all(
                        format!(
                            "Interface              IP-Address      OK? Method Status                Protocol\r\n\
                             GigabitEthernet0/0     10.0.0.1        YES NVRAM  up                    up      \r\n\
                             GigabitEthernet0/1     10.0.1.1        YES NVRAM  {gi1}\r\n"
                        )
                        .as_bytes(),
                    );
                } else if cmd == "shutdown" || cmd == "no shutdown" {
                    gi1_down = cmd == "shutdown";
                    let _ = s.write_all(format!("ok: {cmd}\r\n").as_bytes());
                } else if let Some(x) = cmd
                    .strip_prefix(":put \"")
                    .and_then(|r| r.strip_suffix('"'))
                {
                    let _ = s.write_all(format!("{x}\r\n").as_bytes());
                } else {
                    let _ = s.write_all(format!("ok: {cmd}\r\n").as_bytes());
                }
                let _ = s.write_all(prompt.as_bytes());
            }
        });
        port
    }

    fn with_fake_router(
        prompt: &'static str,
        vendor: &str,
        f: impl FnOnce(&str, &CallCtx<'_>, &Exec<'_>),
    ) {
        let port = fake_router(prompt);
        let ws = std::env::current_dir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(60),
            timeout: Duration::from_secs(60),
            host: &host,
        };
        let target = format!("telnet://127.0.0.1:{port}");
        let (id, _, alive) = terminal::open_with_meta(
            OpenSpec {
                command: &target,
                cwd: &ws,
                expect: None,
                timeout_dur: Duration::from_secs(5),
                auto_page: true,
                secrets: Vec::new(),
                vendor: Some(vendor.into()),
                device: None,
                host: None,
                role: None,
                client: None,
                vpn: None,
                transport: Some("telnet".into()),
                login_key: None,
            },
            &exec,
        )
        .unwrap();
        assert!(alive);
        f(&id, &ctx, &exec);
        let _ = terminal::close_terminal(&id);
    }

    /// A RouterOS on a local socket that behaves like a real one over ssh:
    /// the echo comes in two pieces with the prompt redrawn in the middle
    /// (`/ip fir\r[admin@MK] > /ip firewall ...`) and a pause right after the
    /// redrawn prompt; each answer takes 30 ms; a `print` without
    /// `without-paging` stops every 60 lines on `-- [Q quit|D dump|down]`
    /// until a space comes back. `/ip route print` has 600 rows, other
    /// commands 5. Every answer ends with `fim: <cmd>`.
    fn fake_routeros() -> u16 {
        use std::io::{Read, Write};
        const PROMPT: &[u8] = b"[admin@MK] > ";
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = l.accept() else { return };
            let _ = s.set_nodelay(true);
            let _ = s.write_all(PROMPT);
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            while let Ok(1) = s.read(&mut b) {
                if b[0] != b'\r' && b[0] != b'\n' {
                    line.push(b[0]);
                    continue;
                }
                if line.is_empty() {
                    continue;
                }
                let cmd = String::from_utf8_lossy(&std::mem::take(&mut line)).to_string();
                let cut = cmd.len().min(7);
                let _ = s.write_all(format!("{}\r", &cmd[..cut]).as_bytes());
                let _ = s.write_all(PROMPT);
                std::thread::sleep(Duration::from_millis(150));
                let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
                std::thread::sleep(Duration::from_millis(30));
                if let Some(x) = cmd
                    .strip_prefix(":put \"")
                    .and_then(|r| r.strip_suffix('"'))
                {
                    let _ = s.write_all(format!("{x}\r\n").as_bytes());
                    let _ = s.write_all(PROMPT);
                    continue;
                }
                let rows = if cmd.contains("route print") { 600 } else { 5 };
                let paged = cmd.contains("print") && !cmd.contains("without-paging");
                for i in 0..rows {
                    if paged && i > 0 && i % 60 == 0 {
                        let _ = s.write_all(b"-- [Q quit|D dump|down]");
                        loop {
                            match s.read(&mut b) {
                                Ok(1) if b[0] == b' ' => break,
                                Ok(1) => {}
                                _ => return,
                            }
                        }
                        std::thread::sleep(Duration::from_millis(30));
                        let _ = s.write_all(b"\r\x1b[K");
                    }
                    let _ = s.write_all(
                        format!("{i:>4}   dst-address=10.0.{i}.0/24 gateway=179.108.156.1 distance=1\r\n")
                            .as_bytes(),
                    );
                }
                let _ = s.write_all(format!("fim: {cmd}\r\n").as_bytes());
                let _ = s.write_all(PROMPT);
            }
        });
        port
    }

    #[test]
    fn a_batch_of_six_routeros_prints_ends_on_the_prompt_fast() {
        let port = fake_routeros();
        let ws = std::env::current_dir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(60),
            timeout: Duration::from_secs(60),
            host: &host,
        };
        let target = format!("telnet://127.0.0.1:{port}");
        let (id, _, _) = terminal::open_with_meta(
            OpenSpec {
                command: &target,
                cwd: &ws,
                expect: None,
                timeout_dur: Duration::from_secs(5),
                auto_page: true,
                secrets: Vec::new(),
                vendor: Some("mikrotik_router_os".into()),
                device: None,
                host: None,
                role: None,
                client: None,
                vpn: None,
                transport: Some("telnet".into()),
                login_key: None,
            },
            &exec,
        )
        .unwrap();
        let cmds = [
            "/ip firewall filter print terse",
            "/ip firewall nat print terse",
            "/ip route print terse",
            "/interface print",
            "/ip address print",
            "/system resource print",
        ];
        let started = std::time::Instant::now();
        let out = terminal_batch(&json!({"id": id, "commands": cmds}), &ctx, &exec).unwrap();
        let took = started.elapsed();
        let _ = terminal::close_terminal(&id);
        eprintln!("lote de 6 comandos no RouterOS falso: {took:?}");
        // Every section holds its own answer and only its own.
        let sections: Vec<&str> = out.split("### ").skip(1).collect();
        assert_eq!(sections.len(), 6, "{out}");
        for (sec, cmd) in sections.iter().zip(cmds) {
            // The header is what was sent (`print` gets `without-paging`).
            let sent = sec.lines().next().unwrap();
            assert!(
                sent.starts_with(&cmd[..cmd.find(" print").unwrap()]),
                "{sec}"
            );
            assert!(sec.contains(&format!("fim: {sent}")), "{cmd}: {sec}");
            assert_eq!(sec.matches("fim: ").count(), 1, "{cmd}: {sec}");
        }
        assert!(out.contains(" 599   dst-address=10.0.599.0/24"), "{out}");
        assert!(!out.contains("__ZB_END_"), "{out}");
        // The end marker costs one more round trip per command (here the
        // 150 ms redraw of its echo): ~2.5 s locally, ~5 s on the macOS CI
        // runner. The ceiling catches the old silence waits (2 s per
        // command, 12 s+), not runner speed.
        assert!(took < Duration::from_secs(8), "{took:?}");
    }

    /// RouterOS on a local socket as a real CCR (7.24) looks over ssh.
    /// Without console options the echo is redrawn with the prompt in the
    /// middle (`/ip firewall con\r[joao@Masterlink] > /ip firewall ...`) and
    /// cut at 48 columns with the line's end drawn over it; a login name
    /// ending in `+cet511w4098h` (dumb, 511 columns) gets the plain echo.
    /// One line at a time (what is typed meanwhile waits), Ctrl+C clears the
    /// line. `connection print count-only` takes 8 s and ignores Ctrl+C/`q`,
    /// then prints `1`; `:put "X"` prints X; anything else `ok: <cmd>`.
    /// `login`: asks `Login:`/`Password:` and records the name typed.
    fn fake_routeros_cli(login: Option<std::sync::Arc<std::sync::Mutex<String>>>) -> u16 {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        const PROMPT: &str = "[joao@Masterlink] > ";
        const COLS: usize = 48;
        fn read_line(s: &mut TcpStream) -> Option<String> {
            let (mut line, mut b) = (Vec::new(), [0u8; 1]);
            loop {
                if !matches!(s.read(&mut b), Ok(1)) {
                    return None;
                }
                match b[0] {
                    b'\r' | b'\n' if !line.is_empty() => {
                        return Some(String::from_utf8_lossy(&line).into())
                    }
                    b'\r' | b'\n' => {}
                    3 => {
                        line.clear();
                        let _ = s.write_all(format!("\r\n{PROMPT}").as_bytes());
                    }
                    c => line.push(c),
                }
            }
        }
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = l.accept() else { return };
            let _ = s.set_nodelay(true);
            let mut dumb = false;
            if let Some(seen) = &login {
                let _ = s.write_all(b"Login: ");
                let Some(user) = read_line(&mut s) else {
                    return;
                };
                dumb = user.ends_with("+cet511w4098h");
                *seen.lock().unwrap() = user;
                let _ = s.write_all(b"Password: ");
                if read_line(&mut s).is_none() {
                    return;
                }
                let _ = s.write_all(b"\r\n");
            }
            let _ = s.write_all(PROMPT.as_bytes());
            while let Some(cmd) = read_line(&mut s) {
                if dumb {
                    let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
                } else {
                    let first = &cmd[..cmd.len().min(24)];
                    let _ = s.write_all(format!("{first}\r{PROMPT}").as_bytes());
                    std::thread::sleep(Duration::from_millis(150));
                    let shown = &cmd[..cmd.len().min(COLS)];
                    let end = if cmd.len() > COLS {
                        &cmd[cmd.len() - 2..]
                    } else {
                        ""
                    };
                    let _ = s.write_all(format!("{shown}\r{end}\r\n").as_bytes());
                }
                let answer = if let Some(x) = cmd
                    .strip_prefix(":put \"")
                    .and_then(|r| r.strip_suffix('"'))
                {
                    x.to_string()
                } else if cmd.contains("connection print count-only") {
                    std::thread::sleep(Duration::from_secs(8));
                    "1".into()
                } else {
                    format!("ok: {cmd}")
                };
                let _ = s.write_all(format!("{answer}\r\n{PROMPT}").as_bytes());
            }
        });
        port
    }

    /// Workspace, bypass policy and a 60 s deadline for a test call.
    fn with_env(f: impl FnOnce(&CallCtx<'_>, &Exec<'_>)) {
        let ws = std::env::current_dir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(60),
            timeout: Duration::from_secs(60),
            host: &host,
        };
        f(&ctx, &exec);
    }

    #[test]
    fn routeros_login_asks_for_a_dumb_wide_console() {
        let mut dev = DeviceEntry {
            host: "10.0.0.1".into(),
            user: "admin".into(),
            vendor: Vendor::MikrotikRouterOs,
            ..Default::default()
        };
        let ssh = |d: &DeviceEntry| build_ssh_command(d).unwrap();
        assert!(
            ssh(&dev).ends_with(" admin+cet511w4098h@10.0.0.1"),
            "{}",
            ssh(&dev)
        );
        dev.user = "admin+ct80w".into();
        assert!(
            ssh(&dev).ends_with(" admin+ct80w@10.0.0.1"),
            "{}",
            ssh(&dev)
        );
        dev.user = "admin".into();
        dev.vendor = Vendor::CiscoIos;
        assert!(ssh(&dev).ends_with(" admin@10.0.0.1"), "{}", ssh(&dev));

        // Telnet: the name typed carries the options; the device answers
        // with a plain echo, no prompt redrawn inside it.
        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let port = fake_routeros_cli(Some(seen.clone()));
        with_env(|ctx, exec| {
            let out = net_connect(
                &json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                        "user": "joao", "password": "senha-teste",
                        "vendor": "mikrotik", "remember": false}),
                ctx,
                exec,
            )
            .unwrap();
            let id = out.split_whitespace().next().unwrap().to_string();
            assert_eq!(*seen.lock().unwrap(), "joao+cet511w4098h", "{out}");
            assert!(!out.contains("senha-teste"), "{out}");
            let cmd =
                "/ip firewall address-list print without-paging terse where address=45.232.65.250";
            let res = terminal_batch(&json!({"id": id, "commands": [cmd]}), ctx, exec).unwrap();
            let _ = terminal::close_terminal(&id);
            assert!(res.contains(&format!("ok: {cmd}")), "{res}");
            assert!(!res.contains("Masterlink] > /ip"), "{res}");
        });
    }

    /// The batch measured on a CCR1036 (RouterOS 7.24.2, ssh without console
    /// options): prompt redrawn inside the echo, echo cut at the terminal
    /// width, and a conntrack count that answers after 8 s with a 5 s
    /// deadline. Every section keeps its own answer.
    #[test]
    fn a_routeros_batch_with_a_slow_command_keeps_each_output_in_place() {
        let port = fake_routeros_cli(None);
        with_env(|ctx, exec| {
            let target = format!("telnet://127.0.0.1:{port}");
            let (id, _, _) = terminal::open_with_meta(
                OpenSpec {
                    command: &target,
                    cwd: ctx.workspace,
                    expect: None,
                    timeout_dur: Duration::from_secs(5),
                    auto_page: true,
                    secrets: Vec::new(),
                    vendor: Some("mikrotik_router_os".into()),
                    device: None,
                    host: None,
                    role: None,
                    client: None,
                    vpn: None,
                    transport: Some("telnet".into()),
                    login_key: None,
                },
                exec,
            )
            .unwrap();
            let slow =
                r#"/ip firewall connection print count-only where dst-address~"179.108.156.6""#;
            let cmds = [
                "/system identity print without-paging",
                "/ip route print without-paging terse where dst-address=45.232.65.248/30",
                slow,
                "/ip firewall address-list print without-paging terse where address=45.232.65.250",
                "/ip firewall nat print without-paging terse where src-address=45.232.65.250",
                "/ip firewall mangle print terse without-paging",
                "/ip address print without-paging terse",
                "/interface print without-paging terse where running",
                "/ip firewall filter print without-paging terse where chain=forward",
                "/system resource print without-paging",
            ];
            let items: Vec<Value> = cmds
                .iter()
                .map(|c| {
                    if *c == slow {
                        json!({"cmd": c, "timeout_secs": 5})
                    } else {
                        json!(c)
                    }
                })
                .collect();
            let started = std::time::Instant::now();
            let out = terminal_batch(&json!({"id": id, "commands": items}), ctx, exec).unwrap();
            let took = started.elapsed();
            let _ = terminal::close_terminal(&id);
            eprintln!("lote de 10 com um lento (8 s, prazo 5 s): {took:?}\n{out}");
            let sections: Vec<&str> = out.split("### ").skip(1).collect();
            assert_eq!(sections.len(), 10, "{out}");
            for (sec, cmd) in sections.iter().zip(cmds) {
                let (head, body) = sec.split_once('\n').unwrap();
                assert_eq!(head, cmd, "{out}");
                if cmd == slow {
                    assert_eq!(body.lines().next(), Some("1"), "{sec}");
                } else {
                    assert_eq!(body.lines().next(), Some(&*format!("ok: {cmd}")), "{sec}");
                }
                assert!(!body.contains("Masterlink]"), "{sec}");
                assert!(!body.contains("__ZB_END_"), "{sec}");
            }
            assert!(took < Duration::from_secs(20), "{took:?}");
        });
    }

    #[test]
    fn a_dropped_device_session_reopens_under_the_same_id() {
        use std::io::{Read, Write};
        // Answers one command per connection, then hangs up (ssh timeout).
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for n in 1..=2 {
                let Ok((mut s, _)) = l.accept() else { return };
                let _ = s.write_all(b"[admin@MK] > ");
                let mut line = Vec::new();
                let mut b = [0u8; 1];
                while let Ok(1) = s.read(&mut b) {
                    if b[0] == b'\r' && !line.is_empty() {
                        let cmd = String::from_utf8_lossy(&line).to_string();
                        let _ = s.write_all(
                            format!("{cmd}\r\nconexão {n}: {cmd}\r\n[admin@MK] > ").as_bytes(),
                        );
                        std::thread::sleep(Duration::from_millis(100));
                        break;
                    }
                    if b[0] != b'\r' && b[0] != b'\n' {
                        line.push(b[0]);
                    }
                }
            }
        });
        let ws = std::env::current_dir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(30),
            timeout: Duration::from_secs(30),
            host: &host,
        };
        let out = net_connect(
            &json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                    "vendor": "mikrotik", "remember": false}),
            &ctx,
            &exec,
        )
        .unwrap();
        let id = out.split_whitespace().next().unwrap().to_string();
        let first = terminal_batch(
            &json!({"id": id, "commands": ["/system identity print"]}),
            &ctx,
            &exec,
        )
        .unwrap();
        assert!(first.contains("conexão 1:"), "{first}");
        // The device hung up; the next call reopens it, same id.
        std::thread::sleep(Duration::from_millis(400));
        let again = terminal_batch(
            &json!({"id": id, "commands": ["/ip address print"]}),
            &ctx,
            &exec,
        )
        .unwrap();
        assert!(
            again.starts_with(&format!(
                "[terminal {id} reaberto: a sessão anterior tinha caído]"
            )),
            "{again}"
        );
        assert!(again.contains("conexão 2:"), "{again}");
        // Closed on purpose: never reopened, the error lists what is open.
        terminal::close_terminal(&id).unwrap();
        let err = terminal_batch(
            &json!({"id": id, "commands": ["/ip address print"]}),
            &ctx,
            &exec,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("chame net_connect de novo"), "{err}");
        assert!(err.contains("abertos:"), "{err}");
    }

    /// A second `net_connect` to a device with a live session takes that
    /// session (no login); `new_session` logs in again; a closed session is
    /// not taken.
    #[test]
    fn net_connect_reuses_a_live_session_unless_new_session() {
        use std::io::{Read, Write};
        // Every connection is a login: `R1# `, then echoes each line.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let logins = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = logins.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::spawn(move || {
                    let _ = s.write_all(b"R1# ");
                    let mut b = [0u8; 1];
                    while let Ok(1) = s.read(&mut b) {
                        if b[0] == b'\r' {
                            let _ = s.write_all(b"\r\nR1# ");
                        }
                    }
                });
            }
        });
        with_env(|ctx, exec| {
            let args = json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                              "vendor": "cisco_ios", "remember": false,
                              "disable_paging": false});
            let id_of = |out: &str| out.split_whitespace().next().unwrap().to_string();
            let first = net_connect(&args, ctx, exec).unwrap();
            let id = id_of(&first);
            let again = net_connect(&args, ctx, exec).unwrap();
            assert_eq!(id_of(&again), id, "{again}");
            assert!(
                again.contains(&format!("reused live session {id}")),
                "{again}"
            );
            assert!(again.contains("vendor=cisco_ios"), "{again}");
            assert_eq!(logins.load(std::sync::atomic::Ordering::SeqCst), 1);

            let mut fresh_args = args.clone();
            fresh_args["new_session"] = json!(true);
            let fresh = net_connect(&fresh_args, ctx, exec).unwrap();
            let fresh_id = id_of(&fresh);
            assert_ne!(fresh_id, id, "{fresh}");
            assert!(!fresh.contains("reused"), "{fresh}");
            assert_eq!(logins.load(std::sync::atomic::Ordering::SeqCst), 2);

            terminal::close_terminal(&id).unwrap();
            terminal::close_terminal(&fresh_id).unwrap();
            let after = net_connect(&args, ctx, exec).unwrap();
            let after_id = id_of(&after);
            assert!(![&id, &fresh_id].contains(&&after_id), "{after}");
            assert!(!after.contains("reused"), "{after}");
            assert_eq!(logins.load(std::sync::atomic::Ordering::SeqCst), 3);
            let _ = terminal::close_terminal(&after_id);
        });
    }

    /// What is typed into a device session is shown with its terminal, so the
    /// policy always asks and the network classifier decides (not the local
    /// shell's rules, which call `hostname X` harmless).
    #[test]
    fn terminal_send_on_a_device_is_judged_as_a_device_command() {
        with_fake_router("R1# ", "cisco_ios", |id, ctx, _| {
            let tool = terminal::all()
                .into_iter()
                .find(|t| t.spec().name == "terminal_send")
                .unwrap();
            let act = tool
                .action(&json!({"id": id, "input": "hostname CORE-X"}), ctx)
                .unwrap();
            let Some(Action::Shell(text)) = act else {
                panic!("expected a shell action");
            };
            assert!(text.starts_with(&format!("[{id}: ")), "{text}");
            assert!(text.ends_with("hostname CORE-X"), "{text}");
        });
    }

    #[test]
    fn batch_stops_routeros_monitor_and_slow_command_then_moves_on() {
        with_fake_router("[admin@MK] > ", "mikrotik_router_os", |id, ctx, exec| {
            let started = std::time::Instant::now();
            let out = terminal_batch(
                &json!({"id": id, "commands": [
                    "/ip route check 179.108.156.6",
                    {"cmd": "/slow", "timeout_secs": 2},
                    "/system identity print"
                ]}),
                ctx,
                exec,
            )
            .unwrap();
            assert!(started.elapsed() < Duration::from_secs(15), "{out}");
            let check = out.split("### /slow").next().unwrap();
            assert_eq!(check.matches("status: ok").count(), 1, "{out}");
            assert!(!check.contains("Q quit"), "{out}");
            assert!(
                check.contains("[saída contínua interrompida pelo Zerith após"),
                "{out}"
            );
            assert!(out.contains("[tempo esgotado após 2s"), "{out}");
            assert!(out.contains("aguardando 1"), "{out}");
            assert!(out.contains("ok: /system identity print"), "{out}");
        });
    }

    #[test]
    fn conntrack_print_gets_a_longer_default_deadline() {
        let ros = Vendor::MikrotikRouterOs;
        assert_eq!(
            slow_command_secs(ros, "/ip firewall connection print where dst-port=5514"),
            Some(120)
        );
        assert_eq!(
            slow_command_secs(ros, "/ip/firewall/connection/print count-only"),
            Some(120)
        );
        assert_eq!(slow_command_secs(ros, "/ip firewall filter print"), None);
        assert_eq!(
            slow_command_secs(Vendor::CiscoIos, "show ip firewall connection print"),
            None
        );
        assert_eq!(
            slow_command_secs(Vendor::JuniperJunos, "commit confirmed 3"),
            Some(180)
        );
        assert_eq!(slow_command_secs(Vendor::CiscoXr, "commit"), Some(180));
        assert_eq!(
            slow_command_secs(Vendor::CiscoXr, "show commit changes"),
            None
        );
    }

    /// The five NX-OS batches the Facilnet Nexus refused: a spaced or
    /// piped `include` pattern goes quoted, a single word stays as typed.
    #[test]
    fn nxos_include_patterns_are_quoted() {
        let nx = Vendor::CiscoNxos;
        let p = |c| prepare_network_command(nx, c).unwrap().0;
        assert_eq!(
            p("show interface ethernet1/3 transceiver details | include Rx Power"),
            r#"show interface ethernet1/3 transceiver details | include "Rx Power""#
        );
        assert_eq!(
            p("show ip bgp summary | include Peer|45.232"),
            r#"show ip bgp summary | include "Peer|45.232""#
        );
        assert_eq!(
            p("show logging logfile | include 1/3"),
            "show logging logfile | include 1/3"
        );
        assert_eq!(
            p(r#"show int | include "Rx Power""#),
            r#"show int | include "Rx Power""#
        );
        // Other vendors keep their own syntax.
        assert_eq!(
            prepare_network_command(Vendor::CiscoIosXe, "show int | include Rx Power")
                .unwrap()
                .0,
            "show int | include Rx Power"
        );
    }

    #[test]
    fn continuous_commands_get_a_stop_parameter_or_are_refused() {
        let mk = Vendor::MikrotikRouterOs;
        let p = |v, c| prepare_network_command(v, c);
        assert_eq!(
            p(mk, "/ping 8.8.8.8").unwrap(),
            (
                "/ping 8.8.8.8 count=4".into(),
                Some("[ajustado: count=4 acrescentado]".into())
            )
        );
        assert_eq!(p(mk, "/ping 8.8.8.8 count=2").unwrap().1, None);
        assert_eq!(
            p(mk, "/tool torch ether1").unwrap().0,
            "/tool torch ether1 duration=5"
        );
        assert_eq!(
            p(mk, "/interface monitor-traffic ether1").unwrap().0,
            "/interface monitor-traffic ether1 once"
        );
        assert_eq!(
            p(mk, "/interface/ethernet/monitor sfp1").unwrap().0,
            "/interface/ethernet/monitor sfp1 once"
        );
        assert_eq!(
            p(mk, "/tool sniffer quick interface=ether1").unwrap().0,
            "/tool sniffer quick interface=ether1 duration=5"
        );
        let (c, n) = p(mk, "/ip route check 179.108.156.6").unwrap();
        assert_eq!(c, "/ip route check 179.108.156.6");
        assert!(n.unwrap().contains("contínuo"));
        assert!(p(mk, "/log print follow").is_err());
        assert!(p(mk, "/ip firewall connection print follow-only").is_err());
        assert_eq!(
            p(mk, "/ip route print").unwrap(),
            ("/ip route print without-paging".into(), None)
        );
        assert_eq!(
            p(mk, "/ip firewall filter print terse where chain=input")
                .unwrap()
                .0,
            "/ip firewall filter print without-paging terse where chain=input"
        );
        for kept in [
            "/ip route print count-only",
            "/ip route print without-paging",
            ":put [/ip route print as-value]",
            "/ip/route/print",
            "/system identity printer",
        ] {
            assert_eq!(p(mk, kept).unwrap().0, kept);
        }
        assert_eq!(
            p(Vendor::Linux, "ping 10.0.0.1").unwrap().0,
            "ping -c 4 10.0.0.1"
        );
        assert!(p(Vendor::Linux, "tail -f /var/log/syslog").is_err());
        assert_eq!(p(Vendor::CiscoIos, "ping 10.0.0.1").unwrap().1, None);
    }

    #[test]
    fn batch_adjusts_ping_and_refuses_print_follow() {
        with_fake_router("[admin@MK] > ", "mikrotik_router_os", |id, ctx, exec| {
            let out = terminal_batch(
                &json!({"id": id, "commands": ["/log print follow", "/ping 1.1.1.1"]}),
                ctx,
                exec,
            )
            .unwrap();
            assert!(
                out.contains("[não enviado pelo Zerith: `print follow`"),
                "{out}"
            );
            assert!(
                out.contains("### /ping 1.1.1.1 count=4\n[ajustado: count=4 acrescentado]"),
                "{out}"
            );
            assert!(out.contains("ok: /ping 1.1.1.1 count=4"), "{out}");
        });
    }

    #[test]
    fn batch_pages_cisco_more_and_turns_paging_off() {
        with_fake_router("R1#", "cisco_ios", |id, ctx, exec| {
            let out = terminal_batch(
                &json!({"id": id, "commands": ["show run", "show clock"]}),
                ctx,
                exec,
            )
            .unwrap();
            assert!(out.contains("linha 2b") && out.contains("end"), "{out}");
            assert!(out.contains("[paginação automática: 3 páginas]"), "{out}");
            assert!(
                out.contains("[paginação desativada pelo Zerith: terminal length 0]"),
                "{out}"
            );
            assert!(out.contains("ok: show clock"), "{out}");
        });
    }

    #[test]
    fn snapshot_guard_rolls_back_when_an_interface_goes_down() {
        with_fake_router("R1#", "cisco_ios", |id, ctx, exec| {
            let change = |cfg: &str, guard: bool| {
                let out = net_change(
                    &json!({
                        "id": id,
                        "config_commands": [cfg],
                        "use_vendor_rollback": false,
                        "rollback_commands": ["no shutdown"],
                        "snapshot_commands": ["show ip interface brief"],
                        "snapshot": true,
                        "snapshot_guard": guard,
                    }),
                    ctx,
                    exec,
                )
                .unwrap();
                serde_json::from_str::<Value>(&out).unwrap()
            };
            // Nothing lost: committed, the diff is empty.
            let v = change("description x", true);
            assert_eq!(v["status"], "committed", "{v}");
            assert_eq!(v["snapshot"]["changed"], false, "{v}");
            // Gi0/1 goes down: the diff says so, and the guard rolls back.
            let v = change("shutdown", true);
            assert_eq!(v["status"], "rolled_back", "{v}");
            let t = &v["snapshot"]["tables"]["show ip interface brief"]["changes"][0];
            assert_eq!(
                t,
                "~ interface=GigabitEthernet0/1: status: up -> administratively down, proto: up -> down",
                // `ip_address` is not part of the key: one line, not gone + new.
                "{v}"
            );
            assert!(v["reasons"][0]
                .as_str()
                .unwrap()
                .starts_with("snapshot_guard: state lost"));
            // Without the guard the same loss is reported, not acted on.
            let v = change("shutdown", false);
            assert_eq!(v["status"], "committed", "{v}");
            assert_eq!(v["snapshot"]["changed"], true, "{v}");
        });
    }

    #[test]
    fn parse_true_turns_a_known_table_into_rows_and_keeps_the_rest_raw() {
        with_fake_router("R1#", "cisco_ios", |id, ctx, exec| {
            let out = terminal_batch(
                &json!({"id": id, "commands": ["sh clock", "show nothing"], "parse": true}),
                ctx,
                exec,
            )
            .unwrap();
            assert!(
                out.contains(
                    "### sh clock\n[parsed with TextFSM template cisco_ios_show_clock.textfsm: 1 rows"
                ),
                "{out}"
            );
            assert!(
                out.contains(
                    r#"["time","timezone","dayweek","month","day","year"]
["12:30:45.123","UTC","Wed","Dec","2","2026"]"#
                ),
                "{out}"
            );
            assert!(
                out.contains("ok: show nothing\n[not parsed: no TextFSM template"),
                "{out}"
            );
            let send = terminal::all()
                .into_iter()
                .find(|t| t.spec().name == "terminal_send")
                .unwrap();
            let one = send
                .run(
                    &json!({"id": id, "input": "sh clock", "parse": true}),
                    ctx,
                    exec,
                )
                .unwrap();
            assert!(one.contains("[parsed with TextFSM template"), "{one}");
            assert!(!one.contains("R1#"), "{one}");
        });
    }

    #[test]
    fn native_telnet_handshake_logs_in_and_disables_paging_fast() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                // Send Telnet IAC DO TERMINAL-TYPE (FF FD 18), IAC DO NAWS (FF FD 1F) and Username prompt
                let _ = sock
                    .write_all(b"\xFF\xFD\x18\xFF\xFD\x1FUser Access Verification\r\nUsername: ");
                let _ = sock.flush();
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                // Read line (may contain IAC reply bytes before "netops")
                let _ = reader.read_line(&mut line);
                let _ = sock.write_all(b"Password: ");
                let _ = sock.flush();
                line.clear();
                let _ = reader.read_line(&mut line);
                let _ = sock.write_all(b"\r\nCORE-RTR-01#");
                let _ = sock.flush();
                // The Enter that learns the prompt.
                line.clear();
                let _ = reader.read_line(&mut line);
                let _ = sock.write_all(b"\r\nCORE-RTR-01#");
                let _ = sock.flush();
                line.clear();
                let _ = reader.read_line(&mut line);
                if line.contains("terminal length 0") {
                    let _ = sock.write_all(b"CORE-RTR-01#");
                    let _ = sock.flush();
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        });

        let ws = std::env::current_dir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(15),
            timeout: Duration::from_secs(15),
            host: &host,
        };

        let started = std::time::Instant::now();
        let res = net_connect(
            &json!({
                "transport": "telnet",
                "host": "127.0.0.1",
                "port": port,
                "user": "netops",
                "password": "SuperSecretRouterPw",
                "vendor": "cisco_ios",
                "disable_paging": true
            }),
            &ctx,
            &exec,
        )
        .unwrap();
        let elapsed = started.elapsed();

        // The fake closes once it answered: logged in either way.
        assert!(
            res.contains("conectado via telnet")
                || res.contains("conectou e a sessão caiu via telnet"),
            "{res}"
        );
        assert!(!res.contains("NÃO conectou"), "{res}");
        assert!(res.contains("CORE-RTR-01#"), "{res}");
        assert!(res.contains("[session prompt: CORE-RTR-01#]"), "{res}");
        assert!(
            res.contains("[paginação desativada: terminal length 0]"),
            "{res}"
        );
        assert!(
            !res.contains("SuperSecretRouterPw"),
            "password must be scrubbed from terminal echo: {res}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "telnet handshake took too long: {elapsed:?}"
        );
        let term_id = res.split_whitespace().next().unwrap();
        let _ = crate::terminal::close_terminal(term_id);
    }

    #[test]
    fn the_login_regex_stops_on_prompts_and_questions_not_on_banners() {
        let re = Regex::new(LOGIN_EXPECT).unwrap();
        for done in [
            "Username:",
            "User Access Verification\r\nUsername: ",
            ">>User name:",
            "login as: ",
            "admin@10.0.0.1's password: ",
            "R1#",
            "banner\nR1>",
            "<HW-CORE>",
            "[~HW-CORE]",
            "[admin@MK] > ",
            "FGT60E # ",
            "MA5800-X7(config)#",
            "ubnt@erx:~$ ",
            "Admin\\service#",
        ] {
            assert!(re.is_match(done), "{done:?}");
        }
        for banner in [
            "Welcome to router #1 > authorized use only\n",
            "#############################",
            "*** Acesso restrito #NOC ***\nCarregando",
            "Last login: Tue from 10.0.0.9 > ",
        ] {
            assert!(!re.is_match(banner), "{banner:?}");
        }
    }

    /// An OLT behind a banner full of `#`: login, an Enter that shows the
    /// prompt, then each command answers after a pause with a line that
    /// looks like a prompt (`Total: 3 #`) before the real one. The learned
    /// prompt (`OLT-CENTRO#`) is what ends each command, not the first `#`.
    #[test]
    fn the_prompt_learned_at_login_ends_each_command() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = l.accept() else { return };
            let read_line = |s: &mut std::net::TcpStream| -> Option<String> {
                let (mut line, mut b) = (Vec::new(), [0u8; 1]);
                loop {
                    if !matches!(s.read(&mut b), Ok(1)) {
                        return None;
                    }
                    match b[0] {
                        b'\r' => return Some(String::from_utf8_lossy(&line).into()),
                        b'\n' => {}
                        c => line.push(c),
                    }
                }
            };
            let _ = s.write_all(b"#######################\r\n# NOC #1 > acesso restrito #\r\n#######################\r\nUsername: ");
            if read_line(&mut s).is_none() {
                return;
            }
            let _ = s.write_all(b"Password: ");
            if read_line(&mut s).is_none() {
                return;
            }
            let _ = s.write_all(b"\r\nOLT-CENTRO#");
            while let Some(cmd) = read_line(&mut s) {
                let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
                if !cmd.is_empty() {
                    let _ = s.write_all(b"Total: 3 #\r\n");
                    std::thread::sleep(Duration::from_millis(400));
                    let _ = s.write_all(format!("ok: {cmd}\r\n").as_bytes());
                }
                let _ = s.write_all(b"OLT-CENTRO#");
            }
        });
        with_env(|ctx, exec| {
            let out = net_connect(
                &json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                        "user": "admin", "password": "x-senha", "vendor": "generic",
                        "remember": false}),
                ctx,
                exec,
            )
            .unwrap();
            let id = out.split_whitespace().next().unwrap().to_string();
            assert!(out.contains("[session prompt: OLT-CENTRO#]"), "{out}");
            assert_eq!(
                terminal::learned_prompt(&id).as_deref(),
                Some("OLT-CENTRO#")
            );
            let res = terminal_batch(
                &json!({"id": id, "commands": ["show gpon onu", "show card"]}),
                ctx,
                exec,
            )
            .unwrap();
            let _ = terminal::close_terminal(&id);
            let sections: Vec<&str> = res.split("### ").skip(1).collect();
            assert_eq!(sections.len(), 2, "{res}");
            assert!(sections[0].contains("ok: show gpon onu"), "{res}");
            assert!(!sections[1].contains("ok: show gpon onu"), "{res}");
            assert!(sections[1].contains("ok: show card"), "{res}");
        });
    }

    /// A ZTE OLT that logs in to `ZXAN>`; `enable` asks `Password:` and
    /// takes only `zxr10-teste`, then the prompt is `ZXAN#`. Records what
    /// was typed.
    fn fake_zte(typed: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> u16 {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = l.accept() else { return };
            let read_line = |s: &mut std::net::TcpStream| -> Option<String> {
                let (mut line, mut b) = (Vec::new(), [0u8; 1]);
                loop {
                    if !matches!(s.read(&mut b), Ok(1)) {
                        return None;
                    }
                    match b[0] {
                        b'\r' => {
                            let l: String = String::from_utf8_lossy(&line).into();
                            typed.lock().unwrap().push(l.clone());
                            return Some(l);
                        }
                        b'\n' => {}
                        c => line.push(c),
                    }
                }
            };
            let _ = s.write_all(b"Username:");
            let _ = read_line(&mut s);
            let _ = s.write_all(b"Password:");
            let _ = read_line(&mut s);
            let mut prompt = "ZXAN>";
            let _ = s.write_all(format!("\r\n{prompt}").as_bytes());
            while let Some(cmd) = read_line(&mut s) {
                let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
                if cmd == "enable" {
                    let _ = s.write_all(b"Password:");
                    let pw = read_line(&mut s).unwrap_or_default();
                    if pw == "zxr10-teste" {
                        prompt = "ZXAN#";
                    } else {
                        let _ = s.write_all(b"\r\n% Bad passwords\r\n");
                    }
                    let _ = s.write_all(format!("\r\n{prompt}").as_bytes());
                    continue;
                }
                if !cmd.is_empty() {
                    let _ = s.write_all(format!("ok: {cmd}\r\n").as_bytes());
                }
                let _ = s.write_all(prompt.as_bytes());
            }
        });
        port
    }

    #[test]
    fn a_login_in_user_mode_runs_enable_with_the_vault_password() {
        let typed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let port = fake_zte(typed.clone());
        with_env(|ctx, exec| {
            let out = net_connect(
                &json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                        "user": "zte", "password": "login-pw", "vendor": "zte",
                        "enable_password": "zxr10-teste", "remember": false}),
                ctx,
                exec,
            )
            .unwrap();
            let id = out.split_whitespace().next().unwrap().to_string();
            assert!(out.contains("[session prompt: ZXAN>]"), "{out}");
            assert!(out.contains("[enable]"), "{out}");
            assert!(out.contains("ZXAN#"), "{out}");
            assert!(!out.contains("zxr10-teste"), "{out}");
            let res =
                terminal_batch(&json!({"id": id, "commands": ["show card"]}), ctx, exec).unwrap();
            let _ = terminal::close_terminal(&id);
            assert!(res.contains("ok: show card"), "{res}");
            let typed = typed.lock().unwrap().clone();
            let at = typed
                .iter()
                .position(|l| l == "enable")
                .expect("enable sent");
            assert_eq!(typed[at + 1], "zxr10-teste", "{typed:?}");
            assert!(
                typed.contains(&"terminal length 0".to_string()),
                "{typed:?}"
            );
        });
        // `enable` itself changes nothing; what comes after is judged alone.
        for c in ["enable", "en", "enable 15", "disable"] {
            assert_eq!(
                classify_network_command(Vendor::ZteOlt, c),
                NetCmdRisk::ReadOnly,
                "{c}"
            );
        }
        assert_eq!(
            classify_network_command(Vendor::HuaweiVrp, "super"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::CiscoIos, "enable secret x"),
            NetCmdRisk::Mutation
        );
        assert_eq!(
            classify_network_command(Vendor::MikrotikRouterOs, "enable"),
            NetCmdRisk::Mutation
        );
        assert!(in_user_mode(Vendor::CiscoIos, "R1>"));
        assert!(!in_user_mode(Vendor::CiscoIos, "R1#"));
        assert!(in_user_mode(Vendor::HuaweiVrp, "<HW>"));
        assert!(!in_user_mode(Vendor::HuaweiVrp, "[HW]"));
        assert!(!in_user_mode(Vendor::DatacomDmos, "DM4610>"));
    }

    #[test]
    fn telnet_through_a_jump_host_and_changed_host_key() {
        let mut dev = DeviceEntry {
            host: "10.0.0.1".into(),
            user: "noc".into(),
            transport: DeviceTransport::Telnet,
            port: 23,
            ..Default::default()
        };
        assert_eq!(build_telnet_command(&dev).unwrap(), "telnet://10.0.0.1:23");
        dev.jump_host = Some("noc@bastiao.isp.net".into());
        dev.identity_file = Some(r"C:\Users\João Pedro\.ssh\id_ed25519".into());
        let t = build_telnet_command(&dev).unwrap();
        assert!(t.starts_with(TELNET_VIA_SSH), "{t}");
        assert!(t.ends_with(" -W 10.0.0.1:23 noc@bastiao.isp.net"), "{t}");
        assert!(t.contains("BatchMode=yes"), "{t}");
        assert!(
            t.contains(r#" -i "C:\Users\João Pedro\.ssh\id_ed25519" "#),
            "{t}"
        );
        dev.identity_file = Some("-oProxyCommand=x".into());
        assert!(build_telnet_command(&dev).is_err());
        dev.identity_file = None;
        dev.jump_host = Some("-oProxyCommand=calc".into());
        assert!(build_telnet_command(&dev).is_err());

        let refused = "@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
                       Host key verification failed.";
        let note = host_key_changed_note(refused, "10.0.0.1", 22).unwrap();
        assert!(note.contains("`ssh-keygen -R 10.0.0.1`"), "{note}");
        assert!(note.contains("did not run it"), "{note}");
        let note = host_key_changed_note(refused, "10.0.0.1", 2222).unwrap();
        assert!(
            note.contains(r#"`ssh-keygen -R "[10.0.0.1]:2222"`"#),
            "{note}"
        );
        assert!(host_key_changed_note("Permission denied", "h", 22).is_none());

        let inv = parse_inventory(
            "[[devices]]\nname = \"olt-1\"\nhost = \"10.0.0.9\"\nvendor = \"zte_olt\"\nrole = \"olt\"\n\
             identity_file = \"~/.ssh/olt\"\nenable_secret_ref = \"net_olt_1_enable\"\n",
        )
        .unwrap();
        assert_eq!(
            inv[0].enable_secret_ref.as_deref(),
            Some("net_olt_1_enable")
        );
        assert_eq!(inv[0].role, DeviceRole::Olt);
    }

    #[test]
    fn multi_client_inventory_disambiguates_same_device_name_and_auto_onboards_with_vpn() {
        let dir = tempfile::tempdir().unwrap();
        let inv_path = dir.path().join("inventory.toml");

        let dev_a = DeviceEntry {
            name: "core-01".into(),
            client: Some("TelecomSul".into()),
            site: Some("DC-Curitiba".into()),
            vpn: Some("wg-telecomsul".into()),
            host: "10.0.0.1".into(),
            user: "admin".into(),
            vendor: Vendor::HuaweiVrp,
            role: DeviceRole::Core,
            ..Default::default()
        };
        let dev_b = DeviceEntry {
            name: "core-01".into(),
            client: Some("HospitalVida".into()),
            site: Some("Matriz-SP".into()),
            vpn: Some("wg-hospital".into()),
            host: "10.0.0.1".into(),
            user: "admin".into(),
            vendor: Vendor::MikrotikRouterOs,
            role: DeviceRole::Core,
            ..Default::default()
        };
        upsert_inventory_device(&inv_path, dev_a).unwrap();
        upsert_inventory_device(&inv_path, dev_b).unwrap();

        let loaded = load_inventory(dir.path(), Some(dir.path())).unwrap();
        assert_eq!(loaded.len(), 2);

        // Requesting `core-01` without client must refuse to guess and list both clients
        let err = find_inventory_device(&loaded, "core-01", None).unwrap_err();
        assert!(err.contains("TelecomSul/core-01"), "{err}");
        assert!(err.contains("HospitalVida/core-01"), "{err}");

        // Requesting with explicit client or qualified `Client/device` resolves unambiguously
        let hit_a = find_inventory_device(&loaded, "core-01", Some("TelecomSul")).unwrap();
        assert_eq!(hit_a.vendor, Vendor::HuaweiVrp);
        assert_eq!(hit_a.vpn.as_deref(), Some("wg-telecomsul"));

        let hit_b = find_inventory_device(&loaded, "HospitalVida/core-01", None).unwrap();
        assert_eq!(hit_b.vendor, Vendor::MikrotikRouterOs);
        assert_eq!(hit_b.vpn.as_deref(), Some("wg-hospital"));

        // WireGuard .conf parser & profile saver
        let wg_conf = r#"
[Interface]
PrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=
Address = 10.250.0.2/32

[Peer]
PublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=
AllowedIPs = 10.0.0.0/24, 172.16.50.0/24
Endpoint = vpn.telecomsul.com.br:51820
"#;
        let prof =
            save_wireguard_profile(dir.path(), "wg-telecomsul", wg_conf, dir.path()).unwrap();
        assert_eq!(prof.name, "wg-telecomsul");
        assert_eq!(prof.address.as_deref(), Some("10.250.0.2/32"));
        assert_eq!(prof.allowed_ips, vec!["10.0.0.0/24", "172.16.50.0/24"]);
        assert_eq!(
            prof.endpoint.as_deref(),
            Some("vpn.telecomsul.com.br:51820")
        );

        assert_eq!(
            derive_secret_ref_name(Some("Telecom Sul"), "core-01"),
            "net_telecom_sul_core_01"
        );
        assert!(remove_inventory_device(&inv_path, Some("TelecomSul"), "core-01").unwrap());
        let after_rem = load_inventory(dir.path(), Some(dir.path())).unwrap();
        assert_eq!(after_rem.len(), 1);
        assert_eq!(after_rem[0].client.as_deref(), Some("HospitalVida"));
    }

    #[test]
    fn subnet_expansion_and_host_fingerprinting_for_proxmox_mikrotik_and_huawei() {
        let cidr = expand_subnet_or_range("10.0.0.0/30", 16);
        assert_eq!(cidr, vec!["10.0.0.1", "10.0.0.2"]);
        let range = expand_subnet_or_range("192.168.10.5-7", 16);
        assert_eq!(range, vec!["192.168.10.5", "192.168.10.6", "192.168.10.7"]);

        // Proxmox VE host (ports 22 + 8006)
        let pve_rows = vec![
            ProbeRow {
                host: "10.0.0.10".into(),
                resolved_ip: "10.0.0.10".into(),
                port: 22,
                service: "SSH",
                open: true,
                rtt_ms: Some(1.2),
                detail: "SSH-2.0-OpenSSH_9.2p1 Debian".into(),
            },
            ProbeRow {
                host: "10.0.0.10".into(),
                resolved_ip: "10.0.0.10".into(),
                port: 8006,
                service: "Proxmox-VE",
                open: true,
                rtt_ms: Some(1.5),
                detail: "conectado".into(),
            },
        ];
        let (vendor, role, transport, port, tags) = fingerprint_probed_host(&pve_rows).unwrap();
        assert_eq!(vendor, Vendor::Proxmox);
        assert_eq!(role, DeviceRole::Server);
        assert_eq!(transport, DeviceTransport::Ssh);
        assert_eq!(port, 22);
        assert!(tags.contains(&"proxmox".to_string()));

        // MikroTik RouterOS (Winbox 8291)
        let mk_rows = vec![ProbeRow {
            host: "10.0.0.1".into(),
            resolved_ip: "10.0.0.1".into(),
            port: 8291,
            service: "Winbox",
            open: true,
            rtt_ms: Some(0.9),
            detail: "conectado".into(),
        }];
        let (mk_vendor, mk_role, _, _, _) = fingerprint_probed_host(&mk_rows).unwrap();
        assert_eq!(mk_vendor, Vendor::MikrotikRouterOs);
        assert_eq!(mk_role, DeviceRole::Border);
    }

    #[test]
    fn scp_transfer_builder_and_rtt_jitter_stats_work() {
        let dev = DeviceEntry {
            name: "pve-01".into(),
            client: Some("TelecomSul".into()),
            host: "10.50.0.10".into(),
            port: 2222,
            user: "root".into(),
            jump_host: Some("bastion@203.0.113.5".into()),
            legacy_ssh: true,
            ..Default::default()
        };
        let local = Path::new("/tmp/dump.pcap");
        let up = build_scp_args(&dev, "upload", local, "/var/tmp/dump.pcap").unwrap();
        assert!(up.contains(&"-P".to_string()));
        assert!(up.contains(&"2222".to_string()));
        assert!(up.contains(&"-J".to_string()));
        assert!(up.contains(&"bastion@203.0.113.5".to_string()));
        assert_eq!(up.last().unwrap(), "root@10.50.0.10:/var/tmp/dump.pcap");

        let down = build_scp_args(&dev, "download", local, "/etc/pve/storage.cfg").unwrap();
        assert_eq!(down[down.len() - 2], "root@10.50.0.10:/etc/pve/storage.cfg");
        assert_eq!(down.last().unwrap(), "/tmp/dump.pcap");
        assert!(build_scp_args(&dev, "invalid", local, "/tmp/x").is_err());

        let stats = compute_rtt_jitter_stats(4, &[10.0, 14.0, 12.0]);
        assert_eq!(stats.sent, 4);
        assert_eq!(stats.received, 3);
        assert!((stats.loss_pct - 25.0).abs() < 0.01);
        assert!((stats.min_ms - 10.0).abs() < 0.01);
        assert!((stats.max_ms - 14.0).abs() < 0.01);
        assert!((stats.avg_ms - 12.0).abs() < 0.01);
        assert!((stats.jitter_ms - 3.0).abs() < 0.01);
    }

    #[test]
    fn net_diff_and_net_transfer_enforce_read_and_write_policy() {
        let scratch =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let ws = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let outside = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let outside_cfg = outside.path().join("outside.cfg");
        std::fs::write(&outside_cfg, "hostname OUTSIDE\n").unwrap();
        std::fs::write(ws.path().join("a.cfg"), "hostname A\n").unwrap();
        std::fs::write(ws.path().join("b.cfg"), "hostname B\n").unwrap();
        std::fs::write(ws.path().join(".env"), "SECRET=123\n").unwrap();

        let mut policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Default,
            ws.path(),
        );
        policy.rules =
            vec![
                zerith_security::Rule::parse(zerith_security::RuleKind::Deny, "read_file(*.env)")
                    .unwrap(),
            ];

        let ctx = CallCtx {
            workspace: ws.path(),
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(5),
            timeout: Duration::from_secs(5),
            host: &host,
        };

        // In-workspace files and inline configs work.
        let ok = net_diff(&json!({"before": "a.cfg", "after": "b.cfg"}), &ctx, &exec).unwrap();
        assert!(ok.contains("hostname B"), "{ok}");
        let inline = net_diff(
            &json!({"before": "hostname A\ninterface Gi0/1\n ip address 1.1.1.1 255.255.255.0", "after": "hostname B\ninterface Gi0/1\n ip address 1.1.1.1 255.255.255.0"}),
            &ctx,
            &exec,
        )
        .unwrap();
        assert!(inline.contains("hostname B"), "{inline}");

        // Outside-workspace and denied `.env` files are rejected before reading.
        assert!(matches!(
            net_diff(
                &json!({"before": outside_cfg.to_string_lossy(), "after": "b.cfg"}),
                &ctx,
                &exec
            ),
            Err(ToolError::Denied(_))
        ));
        assert!(matches!(
            net_diff(&json!({"before": ".env", "after": "b.cfg"}), &ctx, &exec),
            Err(ToolError::Denied(_))
        ));

        // net_transfer enforces write_file on download and read_file on upload.
        assert!(matches!(
            net_transfer(
                &json!({"direction": "download", "host": "10.0.0.1", "local_path": "out.bin", "remote_path": "/tmp/a"}),
                &ctx,
                &exec
            ),
            Err(ToolError::Denied(_))
        ));
        assert!(matches!(
            net_transfer(
                &json!({"direction": "upload", "host": "10.0.0.1", "local_path": outside_cfg.to_string_lossy(), "remote_path": "/tmp/a"}),
                &ctx,
                &exec
            ),
            Err(ToolError::Denied(_))
        ));
        assert!(matches!(
            net_transfer(
                &json!({"direction": "upload", "host": "10.0.0.1", "local_path": ".env", "remote_path": "/tmp/a"}),
                &ctx,
                &exec
            ),
            Err(ToolError::Denied(_))
        ));
    }

    #[test]
    fn emit_terminal_progress_formats_ok_and_err_lines_to_live_sink() {
        use std::sync::{Arc, Mutex};

        let host = crate::Host::default();
        let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let captured_cb = Arc::clone(&captured);
        host.sink().set_live(Some(Arc::new(move |ev| {
            if let crate::HostEvent::ToolProgress { tool, chunk } = ev {
                captured_cb.lock().unwrap().push((tool, chunk));
            }
        })));

        let cancel = zerith_providers::Cancel::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(5),
            timeout: Duration::from_secs(5),
            host: &host,
        };

        let snap_dev = terminal::TerminalSnapshot {
            id: "term-1".into(),
            command: "ssh admin@10.0.0.1".into(),
            vendor: Some("mikrotik_router_os".into()),
            device: Some("core-01".into()),
            host: Some("10.0.0.1".into()),
            role: Some("core".into()),
            client: Some("TelecomSul".into()),
            vpn: None,
            transport: Some("ssh".into()),
            alive: true,
            busy: false,
            idle_secs: 0,
        };
        let snap_host_only = terminal::TerminalSnapshot {
            id: "term-2".into(),
            command: "ssh admin@10.0.0.2".into(),
            vendor: None,
            device: None,
            host: Some("edge-02".into()),
            role: None,
            client: None,
            vpn: None,
            transport: None,
            alive: true,
            busy: false,
            idle_secs: 0,
        };

        emit_terminal_progress(
            &exec,
            "net_broadcast",
            &snap_dev,
            142,
            &Ok::<(), ToolError>(()),
        );
        emit_terminal_progress(
            &exec,
            "net_backup",
            &snap_host_only,
            500,
            &Err::<(), ToolError>(ToolError::Failed("timeout".into())),
        );
        host.sink().set_live(None);

        let lines = captured.lock().unwrap().clone();
        assert_eq!(
            lines,
            vec![
                (
                    "net_broadcast".to_string(),
                    "[ok] core-01 (142ms)\n".to_string()
                ),
                (
                    "net_backup".to_string(),
                    "[erro] edge-02: timeout\n".to_string()
                ),
            ]
        );
    }

    #[test]
    fn net_path_parses_linux_english_and_windows_ptbr_ping_outputs() {
        let linux_out = "\
PING 10.0.0.1 (10.0.0.1) 56(84) bytes of data.
64 bytes from 10.0.0.1: icmp_seq=1 ttl=64 time=10.0 ms
64 bytes from 10.0.0.1: icmp_seq=2 ttl=64 time=14.0 ms
64 bytes from 10.0.0.1: icmp_seq=3 ttl=64 time=12.0 ms

--- 10.0.0.1 ping statistics ---
4 packets transmitted, 3 received, 25% packet loss, time 3005ms
rtt min/avg/max/mdev = 10.000/12.000/14.000/1.632 ms
";
        let s1 = parse_ping_output(linux_out, 4).expect("linux stats");
        assert_eq!(s1.sent, 4);
        assert_eq!(s1.received, 3);
        assert!((s1.loss_pct - 25.0).abs() < 0.01);
        assert!((s1.min_ms - 10.0).abs() < 0.01);
        assert!((s1.avg_ms - 12.0).abs() < 0.01);
        assert!((s1.max_ms - 14.0).abs() < 0.01);
        assert!((s1.jitter_ms - 3.0).abs() < 0.01);

        let win_ptbr = "\
Disparando 10.0.0.1 com 32 bytes de dados:
Resposta de 10.0.0.1: bytes=32 tempo=8ms TTL=64
Resposta de 10.0.0.1: bytes=32 tempo<1ms TTL=64
Resposta de 10.0.0.1: bytes=32 tempo=12ms TTL=64
Resposta de 10.0.0.1: bytes=32 tempo=10ms TTL=64

Estatísticas do Ping para 10.0.0.1:
    Pacotes: Enviados = 4, Recebidos = 4, Perdidos = 0 (0% de perda),
Aproximar um número redondo de vezes em milissegundos:
    Mínimo = 0ms, Máximo = 12ms, Média = 7ms
";
        let s2 = parse_ping_output(win_ptbr, 4).expect("pt-br stats");
        assert_eq!(s2.sent, 4);
        assert_eq!(s2.received, 4);
        assert!((s2.loss_pct - 0.0).abs() < 0.01);
        assert!((s2.min_ms - 0.0).abs() < 0.01);
        assert!((s2.max_ms - 12.0).abs() < 0.01);
        assert!((s2.avg_ms - 7.0).abs() < 0.01);

        let win_en = "\
Packets: Sent = 4, Received = 2, Lost = 2 (50% loss),
Approximate round trip times in milli-seconds:
    Minimum = 20ms, Maximum = 30ms, Average = 25ms
";
        let s3 = parse_ping_output(win_en, 4).expect("win-en stats");
        assert_eq!(s3.sent, 4);
        assert_eq!(s3.received, 2);
        assert!((s3.loss_pct - 50.0).abs() < 0.01);
        assert!((s3.min_ms - 20.0).abs() < 0.01);
        assert!((s3.max_ms - 30.0).abs() < 0.01);
        assert!((s3.avg_ms - 25.0).abs() < 0.01);
    }

    #[test]
    fn mtu_binary_search_finds_exact_boundary() {
        assert_eq!(
            binary_search_mtu(|mtu| Ok(mtu <= 1500)).unwrap(),
            Some(1500)
        );
        assert_eq!(
            binary_search_mtu(|mtu| Ok(mtu <= 1492)).unwrap(),
            Some(1492)
        );
        assert_eq!(
            binary_search_mtu(|mtu| Ok(mtu <= 1420)).unwrap(),
            Some(1420)
        );
        assert_eq!(
            binary_search_mtu(|mtu| Ok(mtu <= 1387)).unwrap(),
            Some(1387)
        );
        assert_eq!(
            binary_search_mtu(|mtu| Ok(mtu <= 1280)).unwrap(),
            Some(1280)
        );
        assert_eq!(binary_search_mtu(|_| Ok(false)).unwrap(), None);
    }

    #[test]
    fn net_diff_preserves_acl_order_and_emits_vendor_rollbacks_and_redacts_kv() {
        // 1. Reordered ACL lines MUST produce a diff instead of empty no-op
        let acl_before = "\
ip access-list extended EDGE-IN
 10 permit tcp any any eq 443
 20 deny ip any any
";
        let acl_after = "\
ip access-list extended EDGE-IN
 20 deny ip any any
 10 permit tcp any any eq 443
";
        let acl_diff =
            compute_hierarchical_net_diff(acl_before, acl_after, Some(Vendor::CiscoIos), false);
        assert!(
            acl_diff.contains("bloco (ordenado): ip access-list extended EDGE-IN"),
            "{acl_diff}"
        );
        assert!(
            acl_diff.contains("- 10 permit tcp any any eq 443"),
            "{acl_diff}"
        );
        assert!(
            acl_diff.contains("+ 10 permit tcp any any eq 443"),
            "{acl_diff}"
        );

        // 2. Junos rollback uses `delete` / `set`
        let junos_before = "\
interfaces {
    ge-0/0/0 {
        unit 0 {
            family inet {
                address 10.0.0.1/30;
            }
        }
    }
}
";
        let junos_after = "\
interfaces {
    ge-0/0/0 {
        unit 0 {
            family inet {
                address 10.0.0.1/30;
                address 10.0.0.2/30;
            }
        }
    }
}
";
        let j_diff = compute_hierarchical_net_diff(junos_before, junos_after, None, false);
        assert!(j_diff.contains("vendor: juniper_junos"), "{j_diff}");
        assert!(
            j_diff.contains("delete interfaces ge-0/0/0 unit 0 family inet address 10.0.0.2/30"),
            "{j_diff}"
        );

        // 3. FortiOS rollback uses `unset` / `delete`
        let forti_before = "\
config system interface
    edit port1
        set ip 10.0.0.1 255.255.255.0
    next
end
";
        let forti_after = "\
config system interface
    edit port1
        set ip 10.0.0.1 255.255.255.0
        set allowaccess ping https
    next
end
";
        let f_diff = compute_hierarchical_net_diff(forti_before, forti_after, None, false);
        assert!(f_diff.contains("vendor: fortinet_forti_os"), "{f_diff}");
        assert!(f_diff.contains("unset allowaccess"), "{f_diff}");
        assert!(!f_diff.contains("no set "), "{f_diff}");

        // 4. MikroTik RouterOS rollback uses `/section remove [find ...]` and NEVER `no add` / `no set`
        let ros_before = "\
/ip firewall filter
add chain=input action=accept protocol=icmp comment=\"allow-ping\"
";
        let ros_after = "\
/ip firewall filter
add chain=input action=accept protocol=icmp comment=\"allow-ping\"
add chain=forward action=drop comment=\"drop-all\"
";
        let r_diff = compute_hierarchical_net_diff(ros_before, ros_after, None, false);
        assert!(r_diff.contains("vendor: mikrotik_router_os"), "{r_diff}");
        assert!(
            r_diff.contains("/ip firewall filter remove [find comment=\"drop-all\"]"),
            "{r_diff}"
        );
        assert!(!r_diff.contains("no add"), "{r_diff}");
        assert!(!r_diff.contains("no set"), "{r_diff}");

        // 5. Key=value and quoted secret redaction
        assert_eq!(
            sanitize_config_line_on_demand(
                "add name=peer1 password=SuperSecret123 secret=\"My Secret\""
            ),
            "add name=peer1 password=<REDACTED> secret=\"<REDACTED>\""
        );
        assert_eq!(
            sanitize_config_line_on_demand("set psksecret ENC abcdef123456"),
            "set psksecret ENC <REDACTED>"
        );
        assert_eq!(
            sanitize_config_line_on_demand("set community=private-ro pre-shared-key MyPSK"),
            "set community=<REDACTED> pre-shared-key <REDACTED>"
        );
    }

    #[test]
    fn net_probe_does_not_infer_vendor_from_ports_830_or_8443_alone() {
        let row_830 = vec![ProbeRow {
            host: "10.0.0.5".into(),
            resolved_ip: "10.0.0.5".into(),
            port: 830,
            service: port_service_label(830),
            open: true,
            rtt_ms: Some(1.0),
            detail: "conectado".into(),
        }];
        assert_eq!(port_service_label(830), "NETCONF/SSH");
        let (v_830, ..) = fingerprint_probed_host(&row_830).unwrap();
        assert_eq!(v_830, Vendor::Generic);

        let row_8443 = vec![ProbeRow {
            host: "10.0.0.6".into(),
            resolved_ip: "10.0.0.6".into(),
            port: 8443,
            service: port_service_label(8443),
            open: true,
            rtt_ms: Some(1.0),
            detail: "conectado".into(),
        }];
        assert_eq!(port_service_label(8443), "HTTPS");
        let (v_8443, ..) = fingerprint_probed_host(&row_8443).unwrap();
        assert_eq!(v_8443, Vendor::Generic);

        // With TLS Subject evidence it SHOULD detect FortiOS
        let row_8443_forti = vec![ProbeRow {
            host: "10.0.0.6".into(),
            resolved_ip: "10.0.0.6".into(),
            port: 8443,
            service: port_service_label(8443),
            open: true,
            rtt_ms: Some(1.0),
            detail: "TLS CN=FortiGate O=Fortinet".into(),
        }];
        let (v_forti, ..) = fingerprint_probed_host(&row_8443_forti).unwrap();
        assert_eq!(v_forti, Vendor::FortinetFortiOs);
    }

    #[test]
    fn backup_validation_preserves_latest_and_writes_timestamped_history() {
        let dir = tempfile::tempdir().unwrap();
        let bdir = dir.path().join("backups/client/core-01");
        let (latest, hist1, _) =
            write_validated_backup(&bdir, "hostname CORE-01\n!\n", Some(Vendor::CiscoIos)).unwrap();
        assert!(latest.exists());
        assert!(hist1.exists());
        assert_ne!(latest, hist1);

        // Failed / empty / CLI-error / timeout outputs must fail validation and never touch latest.cfg
        assert!(validate_backup_output("").is_err());
        assert!(validate_backup_output("% Invalid input detected at '^' marker.").is_err());
        assert!(validate_backup_output("[tempo esgotado esperando prompt]").is_err());
        assert_eq!(
            std::fs::read_to_string(&latest).unwrap(),
            "hostname CORE-01\n!\n"
        );
    }

    /// The Facilnet core switch was replaced (MikroTik CRS309 -> Nexus 5000)
    /// keeping name and IP: the banner says so, and the model is told.
    #[test]
    fn a_banner_of_another_vendor_marks_a_replaced_device() {
        let dev = DeviceEntry {
            name: "swcore".into(),
            client: Some("facilnet".into()),
            host: "10.77.76.2".into(),
            vendor: Vendor::MikrotikRouterOs,
            ..Default::default()
        };
        let (v, note) = swapped_device(
            &dev,
            "Nexus 5000 Switch
(admin@10.77.76.2) Password:",
        )
        .unwrap();
        assert_eq!(v, Vendor::CiscoNxos);
        assert!(
            note.contains("replaced") && note.contains("ask the user"),
            "{note}"
        );
        // Same vendor, a family the banner cannot split, or no product name.
        assert!(swapped_device(&dev, "MikroTik RouterOS 6.49").is_none());
        let ios = DeviceEntry {
            vendor: Vendor::CiscoIosXe,
            ..dev.clone()
        };
        assert!(swapped_device(&ios, "User Access Verification").is_none());
        let generic = DeviceEntry {
            vendor: Vendor::Generic,
            ..dev
        };
        assert!(swapped_device(&generic, "Nexus 5000 Switch").is_none());
    }

    /// Live check against a real old switch, run by hand only:
    /// `ZERITH_HOME=<isolated home with the device> ZB_LIVE_DEVICE=client/name
    /// cargo test -p zerith-tools live_old_switch -- --ignored --nocapture`.
    /// No password is sent: it stops at the device's password prompt.
    #[test]
    #[ignore]
    fn live_old_switch_reconnects_with_legacy_ssh() {
        let target = std::env::var("ZB_LIVE_DEVICE").expect("ZB_LIVE_DEVICE=client/name");
        let (client, name) = target.split_once('/').unwrap();
        let ws = std::env::current_dir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(40),
            timeout: Duration::from_secs(40),
            host: &host,
        };
        let res = net_connect(
            &json!({"device": name, "client": client, "auto_vpn": false,
                    "timeout_secs": 12, "remember": false}),
            &ctx,
            &exec,
        )
        .unwrap();
        println!("{res}");
        if let Some(id) = res.split_whitespace().find(|w| w.starts_with("term-")) {
            // `ZB_LIVE_CMD`: one read-only command, typed as the model would.
            if let Ok(cmd) = std::env::var("ZB_LIVE_CMD") {
                let out = terminal_batch(&json!({"id": id, "commands": [cmd]}), &ctx, &exec);
                println!("{}", out.unwrap_or_else(|e| e.to_string()));
            }
            let _ = terminal::close_terminal(id);
        }
    }

    #[test]
    fn an_old_device_offer_asks_for_legacy_ssh() {
        assert!(ssh_needs_legacy(
            "Unable to negotiate with 10.77.76.2 port 22: no matching host key type found. Their offer: ssh-rsa"
        ));
        assert!(ssh_needs_legacy(
            "no matching MAC found. Their offer: hmac-sha1"
        ));
        assert!(!ssh_needs_legacy("Permission denied, please try again."));
    }

    #[test]
    fn legacy_ssh_and_scp_include_cbc_kex_identity_file_batch_and_legacy_flag() {
        let dev = DeviceEntry {
            name: "olt-01".into(),
            host: "10.0.0.8".into(),
            user: "admin".into(),
            identity_file: Some("/home/ops/.ssh/id_olt".into()),
            enable_secret_ref: Some("olt-enable".into()),
            legacy_ssh: true,
            ..Default::default()
        };
        let ssh = build_ssh_command(&dev).unwrap();
        assert!(ssh.contains("-i /home/ops/.ssh/id_olt"), "{ssh}");
        assert!(ssh.contains("diffie-hellman-group-exchange-sha1"), "{ssh}");
        assert!(ssh.contains("aes128-cbc,aes256-cbc,3des-cbc"), "{ssh}");

        let scp =
            build_scp_args_with(&dev, "download", Path::new("/tmp/x"), "/cfg", true, true).unwrap();
        assert!(scp.contains(&"-O".to_string()));
        assert!(scp.contains(&"BatchMode=yes".to_string()));
        assert!(scp.contains(&"-i".to_string()));
        assert!(scp.contains(&"/home/ops/.ssh/id_olt".to_string()));
        assert!(scp.iter().any(|a| a.contains("aes128-cbc")));
        assert!(scp
            .iter()
            .any(|a| a.contains("diffie-hellman-group-exchange-sha1")));
        assert_eq!(dev.enable_secret_ref.as_deref(), Some("olt-enable"));
    }

    #[test]
    fn isp_noc_vendors_parse_serialize_paging_backup_risk_and_detection() {
        let cases = [
            (
                Vendor::HuaweiOlt,
                "huawei_olt",
                &["huawei_olt", "smartax", "ma5600t", "ma5800"][..],
                Some("scroll"),
                "display current-configuration",
            ),
            (
                Vendor::ZteOlt,
                "zte_olt",
                &["zte", "zte_olt", "zxa10", "c320", "c600"][..],
                Some("terminal length 0"),
                "show running-config",
            ),
            (
                Vendor::FiberHomeOlt,
                "fiberhome_olt",
                &["fiberhome", "fiberhome_olt", "an5516", "an6000"][..],
                Some("terminal length 0"),
                "show running-config",
            ),
            (
                Vendor::Datacom,
                "datacom",
                &["datacom", "dmos", "dmswitch"][..],
                Some("paginate false"),
                "show running-config",
            ),
            (
                Vendor::VyOS,
                "vyos",
                &["vyos", "vyatta"][..],
                Some("set terminal length 0"),
                "show configuration commands",
            ),
            (
                Vendor::AristaEos,
                "arista_eos",
                &["arista", "eos", "arista_eos"][..],
                Some("terminal length 0"),
                "show running-config",
            ),
            (
                Vendor::Proxmox,
                "proxmox",
                &["proxmox", "pve", "proxmox_ve"][..],
                Some("export SYSTEMCTL_PAGER=cat"),
                "pvesh get /nodes/$(hostname)/status",
            ),
        ];

        for (vendor, canon, aliases, paging, backup_cmd) in cases {
            assert_eq!(vendor.as_str(), canon);
            for a in aliases {
                assert_eq!(Vendor::parse(a), Some(vendor), "alias {a}");
            }
            assert_eq!(vendor.disable_paging_cmd(), paging, "{canon}");
            assert_eq!(
                default_backup_command_for_vendor(Some(canon)),
                backup_cmd,
                "{canon}"
            );
            // Round-trip serde matches canonical `as_str()`
            let json_val = serde_json::to_string(&vendor).unwrap();
            assert_eq!(json_val, format!("\"{canon}\""), "{canon}");
            let back: Vendor = serde_json::from_str(&json_val).unwrap();
            assert_eq!(back, vendor);
        }

        // Risk classification per vendor
        assert_eq!(
            classify_network_command(Vendor::HuaweiOlt, "scroll"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::HuaweiOlt, "display ont info 0 all"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::HuaweiOlt, "board reset 0/1"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            classify_network_command(Vendor::Datacom, "paginate false"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::VyOS, "set terminal length 0"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(
                Vendor::VyOS,
                "set interfaces ethernet eth0 address 10.0.0.1/24"
            ),
            NetCmdRisk::Mutation
        );
        assert_eq!(
            classify_network_command(Vendor::Proxmox, "qm list"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::Proxmox, "pct config 101"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::Proxmox, "pvesh get /nodes/pve01/status"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::Proxmox, "qm stop 101"),
            NetCmdRisk::Mutation
        );
        assert_eq!(
            classify_network_command(Vendor::Proxmox, "qm destroy 101"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            classify_network_command(Vendor::Proxmox, "pct destroy 101"),
            NetCmdRisk::Dangerous
        );

        // Config detection + vendor rollback negation
        assert_eq!(
            detect_config_vendor("sysname OLT-01\nont-lineprofile gpon profile-id 1", ""),
            Vendor::HuaweiOlt
        );
        assert_eq!(
            detect_config_vendor("interface gpon-olt_1/2/1\n  onu 1 type ZTE-F660", ""),
            Vendor::ZteOlt
        );
        assert_eq!(
            detect_config_vendor("AN5516-04\nset whitelist phy_addr add ...", ""),
            Vendor::FiberHomeOlt
        );
        assert_eq!(
            detect_config_vendor("DmOS 5.2\ndot1q vlan 100", ""),
            Vendor::Datacom
        );
        assert_eq!(
            detect_config_vendor("set interfaces ethernet eth0 description WAN", ""),
            Vendor::VyOS
        );
        assert_eq!(
            detect_config_vendor("! Arista DCS-7050SX\ninterface Ethernet1", ""),
            Vendor::AristaEos
        );
        assert_eq!(
            negate_cli_command(Vendor::HuaweiOlt, "ont add 0 1 sn-auth 4857"),
            "undo ont add 0 1 sn-auth 4857"
        );
        assert_eq!(
            negate_cli_command(Vendor::VyOS, "set protocols bgp 65001 neighbor 10.0.0.2"),
            "delete protocols bgp 65001 neighbor 10.0.0.2"
        );

        // Prepare commands for VyOS & Proxmox
        assert_eq!(
            prepare_network_command(Vendor::VyOS, "ping 10.0.0.1")
                .unwrap()
                .0,
            "ping 10.0.0.1 count 4"
        );
        assert_eq!(
            prepare_network_command(Vendor::Proxmox, "ping 10.0.0.1")
                .unwrap()
                .0,
            "ping -c 4 10.0.0.1"
        );

        // Banner fingerprinting for new vendors
        let row = |banner: &str| {
            vec![ProbeRow {
                host: "10.0.0.50".into(),
                resolved_ip: "10.0.0.50".into(),
                port: 22,
                service: "SSH",
                open: true,
                rtt_ms: Some(1.0),
                detail: banner.into(),
            }]
        };
        assert_eq!(
            fingerprint_probed_host(&row("SmartAX MA5800-X7"))
                .unwrap()
                .0,
            Vendor::HuaweiOlt
        );
        assert_eq!(
            fingerprint_probed_host(&row("ZXA10 C320")).unwrap().0,
            Vendor::ZteOlt
        );
        assert_eq!(
            fingerprint_probed_host(&row("FiberHome AN6000")).unwrap().0,
            Vendor::FiberHomeOlt
        );
        assert_eq!(
            fingerprint_probed_host(&row("Datacom DmOS SSH")).unwrap().0,
            Vendor::Datacom
        );
        assert_eq!(
            fingerprint_probed_host(&row("VyOS 1.4")).unwrap().0,
            Vendor::VyOS
        );
        assert_eq!(
            fingerprint_probed_host(&row("Arista EOS")).unwrap().0,
            Vendor::AristaEos
        );

        // CLI error detection for OLT/Datacom/shell
        assert!(has_cli_error("% Unknown command, the error locates at '^'").is_some());
        assert!(has_cli_error("% Parameter error").is_some());
        assert!(has_cli_error("bash: pvesh: command not found").is_some());
        // Refusals that are not syntax errors, one per vendor family.
        for refused in [
            "failure: already have such address",
            "Failure: SN already exists",
            "% Failed to commit one or more configuration items",
            "error: commit failed: (statements constraint check failed)",
            "Aborted: 'interface gigabit-ethernet 1/1/1': invalid",
            "Command authorization failed.",
            "%Error 20206: Invalid ONU",
        ] {
            assert!(
                has_cli_error(&format!("cmd\n{refused}\n")).is_some(),
                "{refused}"
            );
        }
        // The same words inside a description are not an error.
        assert!(has_cli_error(" description \"link failure: backup\"").is_none());
    }

    #[test]
    fn master_vendors_parse_serialize_paging_risk_and_detection() {
        let cases = [
            (
                Vendor::CiscoIosXe,
                "cisco_iosxe",
                &[
                    "cisco_iosxe",
                    "ios_xe",
                    "iosxe",
                    "asr1001",
                    "asr1001x",
                    "asr1000",
                ][..],
                Some("terminal length 0"),
                "show running-config",
            ),
            (
                Vendor::DatacomDmos,
                "datacom_dmos",
                &[
                    "datacom_dmos",
                    "dm4050",
                    "dm4170",
                    "dm4360",
                    "dm4370",
                    "dm4610",
                ][..],
                Some("paginate false"),
                "show running-config",
            ),
            (
                Vendor::DatacomDmswitch,
                "datacom_dmswitch",
                &["datacom_dmswitch", "dm2104", "dm3000", "dm4000", "dm4100"][..],
                Some("paginate false"),
                "show running-config",
            ),
            (
                Vendor::ParksOlt,
                "parks_olt",
                &["parks", "parks_olt", "fiberlink"][..],
                Some("terminal length 0"),
                "show running-config",
            ),
            (
                Vendor::UbiquitiAirOs,
                "ubiquiti_airos",
                &["ubiquiti_airos", "airos", "airmax_ac", "ltu", "ubnt"][..],
                None,
                "cat /tmp/system.cfg",
            ),
            (
                Vendor::UbiquitiUnifi,
                "ubiquiti_unifi",
                &["ubiquiti_unifi", "unifi", "uisp"][..],
                None,
                "mca-cli-op info && cat /tmp/system.cfg",
            ),
        ];

        for (vendor, canon, aliases, paging, backup_cmd) in cases {
            assert_eq!(vendor.as_str(), canon);
            for a in aliases {
                assert_eq!(Vendor::parse(a), Some(vendor), "alias {a}");
            }
            assert_eq!(vendor.disable_paging_cmd(), paging, "{canon}");
            assert_eq!(
                default_backup_command_for_vendor(Some(canon)),
                backup_cmd,
                "{canon}"
            );
            let json_val = serde_json::to_string(&vendor).unwrap();
            assert_eq!(json_val, format!("\"{canon}\""), "{canon}");
            let back: Vendor = serde_json::from_str(&json_val).unwrap();
            assert_eq!(back, vendor);
        }

        assert_eq!(
            classify_network_command(
                Vendor::CiscoIosXe,
                "show platform hardware qfp active datapath utilization"
            ),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::DatacomDmos, "show erps"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::DatacomDmswitch, "paginate false"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::UbiquitiAirOs, "mca-status"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::UbiquitiAirOs, "wstalist"),
            NetCmdRisk::ReadOnly
        );
        assert_eq!(
            classify_network_command(Vendor::UbiquitiAirOs, "reboot"),
            NetCmdRisk::Dangerous
        );
        assert_eq!(
            prepare_network_command(Vendor::UbiquitiAirOs, "ping 10.0.0.1")
                .unwrap()
                .0,
            "ping -c 4 10.0.0.1"
        );
    }

    /// The tunnel that routes an IP is the one with the most specific route;
    /// host and broadcast rows are not networks.
    #[test]
    fn system_tunnels_parse_and_the_most_specific_route_wins() {
        let raw = "YDESK-YSERVICE|198.18.251.2|198.18.251.255/32,198.18.251.2/32,198.18.251.0/24\n\
                   ALEXREDE|10.200.200.3|172.18.0.0/16,10.200.200.0/24,172.31.0.0/16,100.64.0.0/13,224.0.0.0/4\n\
                   |\n";
        let t = parse_system_tunnels(raw);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].routes, ["198.18.251.0/24"]);
        assert_eq!(t[1].address.as_deref(), Some("10.200.200.3"));
        assert!(!t[1].routes.iter().any(|r| r.starts_with("224.")));
        assert_eq!(
            tunnel_for(&t, "198.18.251.1"),
            Some(("YDESK-YSERVICE".into(), "198.18.251.0/24".into()))
        );
        assert_eq!(
            tunnel_for(&t, "100.70.1.2").map(|x| x.0).as_deref(),
            Some("ALEXREDE")
        );
        // Not routed by any tunnel: the default route takes it.
        assert_eq!(tunnel_for(&t, "172.25.254.1"), None);
        assert_eq!(tunnel_for(&t, "não-é-ip"), None);
    }

    #[test]
    fn net_change_builds_vendor_tx_plans_evaluates_checks_and_respects_dry_run() {
        let xe = build_tx_plan(
            Vendor::CiscoIosXe,
            vec!["show ip bgp summary".into()],
            vec!["interface Lo99".into(), "description test".into()],
            vec!["show ip bgp summary".into()],
            vec![],
            180,
            true,
        );
        assert_eq!(xe.rollback_mode, "iosxe_revert_timer");
        assert_eq!(xe.apply_sequence[0], "configure terminal revert timer 3");
        assert_eq!(xe.confirm_sequence, vec!["configure confirm"]);
        assert_eq!(xe.rollback_sequence, vec!["end", "configure revert now"]);
        assert_eq!(xe.commit_step, None);

        // Junos: a failure before `commit confirmed` must discard the
        // candidate, never `rollback 1` (the previous, legitimate commit).
        let junos = build_tx_plan(
            Vendor::JuniperJunos,
            vec![],
            vec!["set interfaces lo0 description x".into()],
            vec![],
            vec![],
            180,
            true,
        );
        let at = junos.commit_step.unwrap();
        assert!(junos.apply_sequence[at].starts_with("commit confirmed"));
        assert_eq!(junos.abandon_sequence[0], "rollback 0");
        assert!(junos.rollback_sequence.contains(&"rollback 1".into()));

        let dmos = build_tx_plan(
            Vendor::DatacomDmos,
            vec![],
            vec!["dot1q vlan 100".into()],
            vec![],
            vec![],
            120,
            true,
        );
        assert_eq!(dmos.rollback_mode, "dmos_commit_confirmed");
        assert!(dmos.apply_sequence.contains(&"commit confirmed 2".into()));
        assert_eq!(dmos.confirm_sequence, vec!["config", "commit", "exit"]);
        assert_eq!(dmos.rollback_sequence, vec!["commit abort"]);

        // MikroTik has no native rollback here: without rollback_commands the
        // plan reverts nothing, and net_change refuses it before applying.
        let mt = build_tx_plan(
            Vendor::MikrotikRouterOs,
            vec![],
            vec!["/ip address add address=10.9.9.1/24 interface=ether2".into()],
            vec![],
            vec![],
            120,
            true,
        );
        assert!(mt.rollback_sequence.is_empty());
        let ws = std::env::current_dir().unwrap();
        let policy = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Bypass,
            &ws,
        );
        let ctx = CallCtx {
            workspace: &ws,
            policy: &policy,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(5),
            timeout: Duration::from_secs(5),
            host: &host,
        };
        let change = json!({
            "id": "term-none",
            "vendor": "mikrotik",
            "config_commands": ["/ip address add address=10.9.9.1/24 interface=ether2"],
        });
        let err = net_change(&change, &ctx, &exec).unwrap_err();
        assert!(err.to_string().contains("rollback_commands"), "{err}");
        let mut dry = change.clone();
        dry["dry_run"] = json!(true);
        let plan = net_change(&dry, &ctx, &exec).unwrap();
        assert!(plan.contains("rollback_commands"), "{plan}");

        assert!(evaluate_post_checks(
            &[("show bgp".into(), "192.0.2.1 Estab 120".into())],
            &["Estab".into()],
            &["Idle".into()],
        )
        .is_ok());

        let errs = evaluate_post_checks(
            &[("show bgp".into(), "192.0.2.1 Idle 0".into())],
            &["Estab".into()],
            &["Idle".into()],
        )
        .unwrap_err();
        assert_eq!(errs.len(), 2);

        // A dead ping fails even when the chosen pattern sits in its header.
        let dead = "PING 10.20.10.1 56(84) bytes of data.\n\n3 packets transmitted, 0 received, 100% packet loss";
        let errs = evaluate_post_checks(
            &[("ping 10.20.10.1 count 3".into(), dead.into())],
            &["10.20.10.1".into()],
            &[],
        )
        .unwrap_err();
        assert!(errs.iter().any(|e| e.contains("100% de perda")), "{errs:?}");
        assert!(ping_got_nothing(
            "ping 1.1.1.1",
            "Success rate is 0 percent (0/5)"
        ));
        assert!(!ping_got_nothing(
            "ping 1.1.1.1",
            "3 packets transmitted, 3 received, 0% packet loss"
        ));
        assert!(!ping_got_nothing("show log", "100% packet loss"));

        // A refused command is remembered per session, whitespace aside.
        assert_eq!(refused_before("term-refused", "show ip arp"), None);
        remember_refused("term-refused", "show  ip arp", "comando inválido");
        assert_eq!(
            refused_before("term-refused", "show ip arp"),
            Some("comando inválido")
        );
        assert_eq!(refused_before("term-other", "show ip arp"), None);
        // A session with no known vendor keeps its own memory.
        assert_eq!(refused_scope("term-refused"), "session:term-refused");
        // What survives a restart: vendor scopes only, with their labels.
        let mut m: HashMap<String, HashMap<String, &'static str>> = HashMap::new();
        m.entry("vendor:cisco_iosxe".into())
            .or_default()
            .insert("show ip arp".into(), "comando inválido");
        m.entry("session:term-9".into())
            .or_default()
            .insert("x".into(), "erro de sintaxe");
        let vendors: HashMap<&String, &HashMap<String, &'static str>> =
            m.iter().filter(|(s, _)| s.starts_with("vendor:")).collect();
        let text = serde_json::to_string(&vendors).unwrap();
        assert!(!text.contains("session:"), "{text}");
        let back: HashMap<String, HashMap<String, String>> = serde_json::from_str(&text).unwrap();
        assert_eq!(
            refused_label(&back["vendor:cisco_iosxe"]["show ip arp"]),
            "comando inválido"
        );
        assert_eq!(refused_label("texto estranho"), "recusado antes");

        let pol = zerith_security::Policy::new(
            zerith_security::preset("workspace-write").unwrap(),
            zerith_security::Mode::Default,
            Path::new("."),
        );
        let ctx = CallCtx {
            workspace: Path::new("."),
            policy: &pol,
            memory: None,
            scope: None,
        };
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: std::time::Instant::now() + Duration::from_secs(5),
            timeout: Duration::from_secs(5),
            host: &host,
        };
        let out = net_change(
            &json!({
                "vendor": "cisco_iosxe",
                "config_commands": ["interface Lo0", "description noc"],
                "revert_timer_secs": 120,
                "dry_run": true
            }),
            &ctx,
            &exec,
        )
        .unwrap();
        assert!(out.contains("\"status\": \"dry_run\""), "{out}");
        assert!(out.contains("configure terminal revert timer 2"), "{out}");

        let action = net_change_action(
            &json!({
                "id": "term-1",
                "config_commands": ["interface Lo0"]
            }),
            &ctx,
        )
        .unwrap();
        assert!(action.is_some());
    }
}
