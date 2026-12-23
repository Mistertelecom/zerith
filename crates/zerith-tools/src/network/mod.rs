//! Network consulting tools: device inventory (`.zerith/inventory.toml`),
//! keyring-backed SSH connect (`net_connect`), multi-vendor command risk
//! classification (`classify_network_command`), and safe batch execution
//! (`terminal_batch`).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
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

/// Alternate access path for the same physical/logical device (for example a
/// secondary public WAN IP, loopback IP, backup port, or out-of-band Telnet).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccessEndpoint {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<DeviceTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_ssh: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl AccessEndpoint {
    /// Returns a normalized clone, discarding empty strings and `port == 0`.
    pub fn normalized(&self) -> Option<Self> {
        let host = self.host.trim().to_string();
        if host.is_empty() {
            return None;
        }
        let clean = |v: &Option<String>| {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        Some(Self {
            host,
            port: self.port.filter(|&p| p > 0),
            transport: self.transport,
            user: clean(&self.user),
            jump_host: clean(&self.jump_host),
            vpn: clean(&self.vpn),
            legacy_ssh: self.legacy_ssh,
            label: clean(&self.label),
        })
    }

    /// Formats the endpoint into a compact single-line representation suitable
    /// for UI display and round-trip parsing.
    pub fn format_compact(&self, default_transport: DeviceTransport, default_port: u16) -> String {
        let tr = self.transport.unwrap_or(default_transport);
        let p = self.port.filter(|&p| p > 0).unwrap_or(match tr {
            DeviceTransport::Telnet if default_port == 22 => 23,
            DeviceTransport::Ssh if default_port == 23 => 22,
            _ => default_port,
        });
        let host = self.host.trim();
        let addr = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{p}")
        } else {
            format!("{host}:{p}")
        };
        let mut out = String::new();
        if self.transport.is_some() && self.transport != Some(DeviceTransport::Ssh) {
            out.push_str(tr.as_str());
            out.push_str("://");
        }
        if let Some(u) = self
            .user
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push_str(u);
            out.push('@');
        }
        out.push_str(&addr);
        if let Some(j) = self
            .jump_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push_str(" via ");
            out.push_str(j);
        }
        if let Some(lbl) = self
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push_str(" # ");
            out.push_str(lbl);
        }
        out
    }
}

/// Parses a human-friendly alternate access line such as:
/// `1.2.3.253:9090`, `10.50.40.1`, `telnet://10.43.43.2:23`,
/// `ssh://admin@1.2.3.253:9090`, or `172.25.254.1:22 via 198.18.10.1 # backup`.
pub fn parse_access_endpoint_str(raw: &str) -> Option<AccessEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (body, label) = match trimmed.split_once('#') {
        Some((b, l)) => {
            let lbl = l.trim();
            (
                b.trim(),
                if lbl.is_empty() {
                    None
                } else {
                    Some(lbl.to_string())
                },
            )
        }
        None => (trimmed, None),
    };
    if body.is_empty() {
        return None;
    }

    let (addr_part, jump_host) = if let Some(idx) = body.to_ascii_lowercase().find(" via ") {
        let left = body[..idx].trim();
        let jump = body[idx + 5..].trim();
        (
            left,
            if jump.is_empty() {
                None
            } else {
                Some(jump.to_string())
            },
        )
    } else {
        (body, None)
    };

    let (transport, rest) = if let Some(r) = addr_part.strip_prefix("ssh://") {
        (Some(DeviceTransport::Ssh), r.trim())
    } else if let Some(r) = addr_part.strip_prefix("telnet://") {
        (Some(DeviceTransport::Telnet), r.trim())
    } else {
        (None, addr_part)
    };
    if rest.is_empty() {
        return None;
    }

    let (user, host_port) = match rest.rsplit_once('@') {
        Some((u, hp)) if !u.trim().is_empty() && !hp.trim().is_empty() => {
            (Some(u.trim().to_string()), hp.trim())
        }
        _ => (None, rest),
    };

    let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        if let Some((ip6, tail)) = bracketed.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|&p| p > 0);
            (ip6.trim().to_string(), port)
        } else {
            (host_port.to_string(), None)
        }
    } else if let Some((h, p_str)) = host_port.rsplit_once(':') {
        if !h.contains(':') {
            if let Ok(p) = p_str.parse::<u16>() {
                (h.trim().to_string(), (p > 0).then_some(p))
            } else {
                (host_port.to_string(), None)
            }
        } else {
            (host_port.to_string(), None)
        }
    } else {
        (host_port.to_string(), None)
    };

    if host.is_empty() {
        return None;
    }

    AccessEndpoint {
        host,
        port,
        transport,
        user,
        jump_host,
        vpn: None,
        legacy_ssh: None,
        label,
    }
    .normalized()
}

/// Extracts an IPv4/IPv6 literal from `host`, `user@host`, `host:port`, or `[ipv6]:port`.
pub fn extract_host_ip(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_user = trimmed.rsplit_once('@').map_or(trimmed, |(_, h)| h.trim());
    let host_only = if let Some(inner) = without_user.strip_prefix('[') {
        inner.split_once(']').map_or(inner, |(h, _)| h).trim()
    } else if let Some((h, p)) = without_user.rsplit_once(':') {
        if !h.contains(':') && p.parse::<u16>().is_ok() {
            h.trim()
        } else {
            without_user
        }
    } else {
        without_user
    };
    host_only.parse::<IpAddr>().ok()
}

/// Returns `true` when `ip` is globally routable on the public Internet.
/// Filters RFC1918, loopback, link-local, CGNAT (100.64.0.0/10), RFC 2544
/// benchmarking (198.18.0.0/15, often used for overlay/WG tunnels), RFC 5737
/// documentation ranges, IPv6 ULA/link-local, and multicast/reserved space.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
            let benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
            let ietf_proto = o[0] == 192 && o[1] == 0 && o[2] == 0;
            let reserved = o[0] == 0 || o[0] >= 240;
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || cgnat
                || benchmark
                || ietf_proto
                || reserved)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let ula = (s[0] & 0xfe00) == 0xfc00;
            let link_local = (s[0] & 0xffc0) == 0xfe80;
            let doc = s[0] == 0x2001 && s[1] == 0x0db8;
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || ula
                || link_local
                || doc)
        }
    }
}

/// Returns `true` when `raw` parses as a publicly routable IP address.
pub fn host_is_public_ip(raw: &str) -> bool {
    extract_host_ip(raw).is_some_and(is_public_ip)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snmp_community_ref: Option<String>,
    #[serde(default)]
    pub identity_file: Option<String>,
    pub jump_host: Option<String>,
    pub legacy_ssh: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_access: Vec<AccessEndpoint>,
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
            snmp_community_ref: None,
            identity_file: None,
            jump_host: None,
            legacy_ssh: false,
            fallback_access: Vec::new(),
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

    /// Canonical tuple identifying an access endpoint for deduplication:
    /// `(transport, host_lower, effective_port, jump_lower)`.
    pub fn endpoint_dedup_key(&self) -> (u8, String, u16, Option<String>) {
        let tr_code = match self.transport {
            DeviceTransport::Ssh => 0,
            DeviceTransport::Telnet => 1,
            DeviceTransport::Serial => 2,
        };
        let host_key = self
            .serial_port
            .as_deref()
            .unwrap_or(&self.host)
            .trim()
            .to_ascii_lowercase();
        let eff_port = match self.transport {
            DeviceTransport::Telnet if self.port == 0 => 23,
            DeviceTransport::Ssh if self.port == 0 => 22,
            _ => self.port,
        };
        let jump_key = self
            .jump_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        (tr_code, host_key, eff_port, jump_key)
    }

    /// Derives a candidate [`DeviceEntry`] using an [`AccessEndpoint`] while
    /// avoiding leaking a private primary's WireGuard/jump-host onto a public fallback IP.
    pub fn with_endpoint(&self, ep: &AccessEndpoint) -> DeviceEntry {
        let mut out = self.clone();
        out.host = ep.host.trim().to_string();
        let tr = ep.transport.unwrap_or(self.transport);
        out.transport = tr;
        out.port = match ep.port.filter(|&p| p > 0) {
            Some(p) => p,
            None if tr != self.transport => match tr {
                DeviceTransport::Telnet => 23,
                _ => 22,
            },
            None => self.port,
        };
        if let Some(u) = ep.user.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            out.user = u.to_string();
        }
        if let Some(leg) = ep.legacy_ssh {
            out.legacy_ssh = leg;
        }
        out.jump_host = match ep
            .jump_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(j) => Some(j.to_string()),
            None if host_is_public_ip(&out.host) => None,
            None => self.jump_host.clone(),
        };
        out.vpn = match ep.vpn.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(v) => Some(v.to_string()),
            None if host_is_public_ip(&out.host) => None,
            None => self.vpn.clone(),
        };
        out
    }

    /// Returns the primary endpoint followed by all deduplicated fallback endpoints.
    /// Each item is `(fallback_label_if_fallback, resolved_candidate_entry)`.
    pub fn access_candidates(&self) -> Vec<(Option<String>, DeviceEntry)> {
        let mut out = Vec::with_capacity(1 + self.fallback_access.len());
        let mut seen = Vec::with_capacity(1 + self.fallback_access.len());
        seen.push(self.endpoint_dedup_key());
        out.push((None, self.clone()));
        for raw_ep in &self.fallback_access {
            let Some(ep) = raw_ep.normalized() else {
                continue;
            };
            let cand = self.with_endpoint(&ep);
            let key = cand.endpoint_dedup_key();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            let desc = match ep.label {
                Some(ref lbl) => format!("{lbl} ({}:{})", cand.host, cand.port),
                None => format!("{}:{}", cand.host, cand.port),
            };
            out.push((Some(desc), cand));
        }
        out
    }

    /// Adds a fallback access endpoint if valid and not already present as
    /// primary or existing fallback. Returns `true` when added.
    pub fn add_fallback_endpoint(&mut self, ep: AccessEndpoint) -> bool {
        let Some(ep) = ep.normalized() else {
            return false;
        };
        let cand = self.with_endpoint(&ep);
        let new_key = cand.endpoint_dedup_key();
        if new_key == self.endpoint_dedup_key() {
            return false;
        }
        if self
            .fallback_access
            .iter()
            .filter_map(AccessEndpoint::normalized)
            .any(|existing| self.with_endpoint(&existing).endpoint_dedup_key() == new_key)
        {
            return false;
        }
        self.fallback_access.push(ep);
        true
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientProfile {
    pub name: String,
    pub user: Option<String>,
    pub secret_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snmp_community_ref: Option<String>,
    pub jump_host: Option<String>,
    pub vpn: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct InventoryFile {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    clients: Vec<ClientProfile>,
    devices: Vec<DeviceEntry>,
    /// Kept as read, so that saving a device does not drop them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    redundancy: Vec<RedundancyGroup>,
}

/// Links that stand in for each other (`members` as `device:interface`):
/// taking a second one down asks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RedundancyGroup {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub name: String,
    pub members: Vec<String>,
}

/// The `[[redundancy]]` groups of the global and the folder's inventory.
pub fn load_redundancy(workspace: &Path, global_root: Option<&Path>) -> Vec<RedundancyGroup> {
    global_root
        .map(|r| r.join("inventory.toml"))
        .into_iter()
        .chain([workspace.join(".zerith").join("inventory.toml")])
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .filter_map(|raw| toml::from_str::<InventoryFile>(&raw).ok())
        .flat_map(|f| f.redundancy)
        .collect()
}

static INVENTORY_LOCK: Mutex<()> = Mutex::new(());

fn sanitize_secret_part(s: &str) -> String {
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
}

pub fn derive_client_secret_ref_name(client: &str) -> String {
    let c = sanitize_secret_part(client);
    if c.is_empty() {
        "net_client".into()
    } else {
        format!("net_client_{c}")
    }
}

pub fn derive_client_snmp_secret_ref_name(client: &str) -> String {
    format!("{}_snmp", derive_client_secret_ref_name(client))
}

pub fn parse_inventory_file(
    toml_str: &str,
) -> std::result::Result<(Vec<ClientProfile>, Vec<DeviceEntry>), String> {
    let parsed: InventoryFile =
        toml::from_str(toml_str).map_err(|e| format!("inventory.toml inválido: {e}"))?;
    let clients = parsed
        .clients
        .into_iter()
        .filter(|c| !c.name.trim().is_empty())
        .collect();
    let devices = parsed
        .devices
        .into_iter()
        .filter(|d| {
            !d.name.trim().is_empty()
                && (!d.host.trim().is_empty()
                    || d.serial_port
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()))
        })
        .collect();
    Ok((clients, devices))
}

pub fn parse_inventory(toml_str: &str) -> std::result::Result<Vec<DeviceEntry>, String> {
    let (_, devices) = parse_inventory_file(toml_str)?;
    Ok(devices)
}

pub fn load_client_profiles(
    workspace: &Path,
    global_root: Option<&Path>,
) -> std::result::Result<Vec<ClientProfile>, String> {
    let mut by_key: HashMap<String, ClientProfile> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut merge = |path: &Path| -> std::result::Result<(), String> {
        if !path.is_file() {
            return Ok(());
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("erro lendo {}: {e}", path.display()))?;
        let (clients, _) = parse_inventory_file(&raw)?;
        for c in clients {
            let key = c.name.trim().to_ascii_lowercase();
            if !by_key.contains_key(&key) {
                order.push(key.clone());
            }
            by_key.insert(key, c);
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

fn apply_client_defaults(dev: &mut DeviceEntry, clients: &[ClientProfile]) {
    let Some(client_name) = dev
        .client
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let Some(prof) = clients
        .iter()
        .find(|c| c.name.trim().eq_ignore_ascii_case(client_name))
    else {
        return;
    };
    if dev.user.trim().is_empty() {
        if let Some(u) = prof
            .user
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            dev.user = u.to_string();
        }
    }
    let host_is_public = host_is_public_ip(&dev.host);
    if !host_is_public && dev.jump_host.as_deref().is_none_or(|s| s.trim().is_empty()) {
        dev.jump_host = prof
            .jump_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if !host_is_public && dev.vpn.as_deref().is_none_or(|s| s.trim().is_empty()) {
        dev.vpn = prof
            .vpn
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if dev
        .snmp_community_ref
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        dev.snmp_community_ref = prof
            .snmp_community_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
}

/// Loads devices from global `<root>/inventory.toml` and `<workspace>/.zerith/inventory.toml`.
/// Indexed by `(client, name)` so different clients can share device names (`core-01`, `pve-01`)
/// and overlapping private IPs (`10.0.0.1`) without collision.
pub fn load_inventory(
    workspace: &Path,
    global_root: Option<&Path>,
) -> std::result::Result<Vec<DeviceEntry>, String> {
    let clients = load_client_profiles(workspace, global_root)?;
    let mut by_key: HashMap<String, DeviceEntry> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut merge = |path: &Path| -> std::result::Result<(), String> {
        if !path.is_file() {
            return Ok(());
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("erro lendo {}: {e}", path.display()))?;
        let (_, devices) = parse_inventory_file(&raw)?;
        for mut dev in devices {
            apply_client_defaults(&mut dev, &clients);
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
    let n = sanitize_secret_part(name);
    match client.map(sanitize_secret_part).filter(|c| !c.is_empty()) {
        Some(c) => format!("net_{c}_{n}"),
        None => format!("net_{n}"),
    }
}

pub fn derive_snmp_secret_ref_name(client: Option<&str>, name: &str) -> String {
    format!("{}_snmp", derive_secret_ref_name(client, name))
}

fn read_inventory_file(inventory_path: &Path) -> std::result::Result<InventoryFile, String> {
    if !inventory_path.is_file() {
        return Ok(InventoryFile::default());
    }
    let raw = std::fs::read_to_string(inventory_path)
        .map_err(|e| format!("erro lendo {}: {e}", inventory_path.display()))?;
    let (clients, devices) = parse_inventory_file(&raw)?;
    let redundancy = toml::from_str::<InventoryFile>(&raw)
        .map_err(|e| format!("inventory.toml inválido: {e}"))?
        .redundancy;
    Ok(InventoryFile {
        clients,
        devices,
        redundancy,
    })
}

fn write_inventory_file(
    inventory_path: &Path,
    file: &InventoryFile,
) -> std::result::Result<(), String> {
    if let Some(parent) = inventory_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("erro criando pasta {}: {e}", parent.display()))?;
    }
    let serialized = toml::to_string_pretty(file)
        .map_err(|e| format!("erro serializando inventory.toml: {e}"))?;
    std::fs::write(inventory_path, serialized)
        .map_err(|e| format!("erro gravando {}: {e}", inventory_path.display()))
}

pub fn upsert_client_profile(
    inventory_path: &Path,
    profile: ClientProfile,
) -> std::result::Result<(), String> {
    let _g = INVENTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let name = profile.name.trim().to_string();
    if name.is_empty() {
        return Err("nome do cliente não pode ficar vazio".into());
    }
    let mut file = read_inventory_file(inventory_path)?;
    let normalized = ClientProfile {
        name: name.clone(),
        user: profile
            .user
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        secret_ref: profile
            .secret_ref
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        snmp_community_ref: profile
            .snmp_community_ref
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        jump_host: profile
            .jump_host
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        vpn: profile
            .vpn
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    };
    let key = name.to_ascii_lowercase();
    if let Some(existing) = file
        .clients
        .iter_mut()
        .find(|c| c.name.trim().to_ascii_lowercase() == key)
    {
        *existing = normalized;
    } else {
        file.clients.push(normalized);
    }
    write_inventory_file(inventory_path, &file)
}

/// Inserts or updates a [`DeviceEntry`] inside `inventory_path` (`inventory.toml`),
/// matching by `(client, name)`.
pub fn upsert_inventory_device(
    inventory_path: &Path,
    dev: DeviceEntry,
) -> std::result::Result<(), String> {
    let _g = INVENTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if dev.name.trim().is_empty() {
        return Err("name do dispositivo não pode ficar vazio".into());
    }
    let mut file = read_inventory_file(inventory_path)?;
    let target_key = dev.composite_key();
    if let Some(existing) = file
        .devices
        .iter_mut()
        .find(|d| d.composite_key() == target_key)
    {
        *existing = dev;
    } else {
        file.devices.push(dev);
    }
    write_inventory_file(inventory_path, &file)
}

/// Removes a device matching `(client, name)` from `inventory_path`.
pub fn remove_inventory_device(
    inventory_path: &Path,
    client: Option<&str>,
    name: &str,
) -> std::result::Result<bool, String> {
    let _g = INVENTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !inventory_path.is_file() {
        return Ok(false);
    }
    let mut file = read_inventory_file(inventory_path)?;
    let before = file.devices.len();
    let c_norm = client.unwrap_or("").trim().to_ascii_lowercase();
    let n_norm = name.trim().to_ascii_lowercase();
    file.devices.retain(|d| {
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
    if file.devices.len() == before {
        return Ok(false);
    }
    write_inventory_file(inventory_path, &file)?;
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
pub fn login_user(dev: &DeviceEntry, user: &str) -> String {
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
pub(super) fn ssh_needs_legacy(output: &str) -> bool {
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

/// Builds strict, flag-injection-free `ssh` arguments for [`DeviceEntry`]
/// (without the leading `"ssh"` binary and without shell quoting).
pub fn build_ssh_args(dev: &DeviceEntry) -> std::result::Result<Vec<String>, String> {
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
        parts.push(validated);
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
    Ok(parts)
}

/// Builds a strict, flag-injection-free `ssh` invocation for [`DeviceEntry`].
pub fn build_ssh_command(dev: &DeviceEntry) -> std::result::Result<String, String> {
    let args = build_ssh_args(dev)?;
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push("ssh".to_string());
    for a in args {
        if a.contains(char::is_whitespace) {
            parts.push(format!("\"{a}\""));
        } else {
            parts.push(a);
        }
    }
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
    // OpenSSH reads `host:port` as a host name: the port goes in `-p`.
    let (jump_user, jump_host, jump_port) = parse_jump_host_target(jump);
    let jump = match jump_port {
        Some(_) => match &jump_user {
            Some(u) => format!("{u}@{jump_host}"),
            None => jump_host,
        },
        None => jump.to_string(),
    };
    let port_flag = jump_port.map_or_else(String::new, |p| format!(" -p {p}"));
    Ok(format!(
        "{TELNET_VIA_SSH}ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new \
         -o ConnectTimeout=15{key}{port_flag} -W {target} {jump}"
    ))
}

/// Telnet behind a bastion that wants a password: `ssh -W` has nowhere to
/// type it, so the native client forwards a local port and telnet goes there.
/// `None` when this device is not that case.
/// ponytail: one forward per login, alive until Zerith closes; sessions are
/// reused, so logins are few.
fn telnet_through_password_jump(
    dev: &DeviceEntry,
    jump_password: Option<&str>,
    timeout: Duration,
) -> Result<Option<String>> {
    Ok(telnet_forward(dev, jump_password, timeout)?.map(|f| format!("telnet://{}", f.local_addr)))
}

/// The forward itself, for a caller that closes it after a short read.
fn telnet_forward(
    dev: &DeviceEntry,
    jump_password: Option<&str>,
    timeout: Duration,
) -> Result<Option<ssh_native::LocalTunnelInfo>> {
    if dev.transport != DeviceTransport::Telnet {
        return Ok(None);
    }
    let (Some(jump), Some(password)) = (dev.jump_host.as_deref(), jump_password) else {
        return Ok(None);
    };
    let mut hops: Vec<&str> = jump.split(',').map(str::trim).collect();
    let last = hops.pop().unwrap_or_default();
    let (user, host, port) = parse_jump_host_target(last);
    let bastion = ssh_native::SshHop {
        host,
        port: port.unwrap_or(22),
        user: user.unwrap_or_else(|| dev.user.trim().to_string()),
        password: Some(password.to_string()),
        identity_file: None,
    };
    ssh_native::open_local_port_forward(
        Some(&hops.join(",")),
        None,
        dev.user.trim(),
        bastion,
        dev.host.trim(),
        if dev.port == 0 { 23 } else { dev.port },
        0,
        timeout,
    )
    .map(Some)
    .map_err(|e| ToolError::Failed(format!("salto SSH até o telnet: {e}")))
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
    // A recursive `rm` is judged by what it removes (the original case: paths
    // are case-sensitive), not by how its flags are spelled.
    if zerith_core::shellparse::recursive_rm_is_scratch_only(seg) == Some(false)
        || is_dangerous_segment(&low)
    {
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
                || ((low.starts_with("/interface ")
                    && (low.contains(" monitor ") || low.contains("/monitor "))
                    && low.ends_with(" once"))
                    && !low.contains(['[', '{', ';'])
                    && !low.contains("file="))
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
                "tail ",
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
            let generic = ["ip ", "cat ", "tail ", "ls ", "ss ", "netstat "]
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
            let tail_follows = low.starts_with("tail ")
                && low
                    .split_whitespace()
                    .any(|w| w == "-f" || w.starts_with("--follow"));
            if !low.contains('>')
                && parser_agrees
                && !kills_sockets
                && !tail_follows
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

/// Whether the Zerith may stop `cmd` on its own (`q`/Ctrl+C): only what is
/// known to read. A change, a save, an upgrade or anything unknown cut in the
/// middle can leave the device half-configured.
pub(crate) fn interruptible(vendor: Vendor, cmd: &str) -> bool {
    if classify_network_command(vendor, cmd) == NetCmdRisk::ReadOnly {
        return true;
    }
    // Live views end only when stopped: there is nothing to corrupt.
    if vendor == Vendor::MikrotikRouterOs {
        let low = cmd.to_ascii_lowercase();
        return [
            "monitor",
            "torch",
            "sniffer quick",
            "tool profile",
            "bandwidth-test",
        ]
        .iter()
        .any(|w| low.contains(w))
            && !low.contains([';', '\n'])
            && ![" add ", " set ", " remove "]
                .iter()
                .any(|w| low.contains(w));
    }
    let shell = matches!(
        vendor,
        Vendor::Linux | Vendor::Proxmox | Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi
    );
    if !shell {
        return false;
    }
    // `tail -f` never ends by itself.
    let mut words = cmd.split_whitespace().skip_while(|w| *w == "sudo");
    let follows = matches!(words.next(), Some("tail" | "journalctl"))
        && !cmd.contains([';', '&', '|', '>'])
        && words.any(|w| w == "-f" || w.starts_with("--follow"));
    let live = matches!(
        cmd.split_whitespace().find(|w| *w != "sudo"),
        Some("top" | "htop" | "tcpdump" | "watch" | "iftop" | "nload")
    ) && !cmd.contains([';', '&', '|']);
    follows
        || live
        || zerith_core::shellparse::all_read_only_in(cmd, zerith_core::shellparse::Dialect::Sh)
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
    // A commit on a big Junos/XR/ConfD box, a save or a copy takes well over
    // the 20 s default.
    match words.first().copied() {
        Some("commit" | "save" | "write" | "wr" | "copy" | "upgrade") => return Some(180),
        Some("ping" | "traceroute" | "tracert" | "mtr") => return Some(90),
        _ => {}
    }
    if words.windows(2).any(|w| w == ["backup", "save"]) {
        return Some(180);
    }
    // A whole configuration, or a diagnostic typed behind a menu path.
    words.iter().find_map(|w| match *w {
        "running-config" | "current-configuration" | "startup-config" | "export" => Some(120),
        "ping" | "traceroute" => Some(90),
        _ => None,
    })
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
             `upsert` (cadastra ou atualiza; `password` vai para o cofre de segredos), \
             `upsert_client` (define usuário, jump_host, VPN e senha padrão no cofre para todo o cliente), \
             `remove`, `save_vpn` (grava o `.conf` WireGuard em `~/.zerith/vpn/<vpn>.conf`). \
             Sempre respeite o `name` escolhido pelo usuário (não troque pelo `hostname_real`). \
             Use antes de conectar, para achar host, usuário e VPN.",
            json!({"type": "object", "properties": {
                "action": {"type": "string", "description": "list (padrão) | upsert | upsert_client | remove | save_vpn"},
                "name": {"type": "string", "description": "nome do equipamento/VM (ex.: core-01, pve-01, olt-centro)"},
                "client": {"type": "string", "description": "nome do cliente/empresa (ex.: TelecomSul, HospitalVida)"},
                "site": {"type": "string", "description": "POP / Datacenter / Filial (ex.: DC-Curitiba, POP-Norte)"},
                "vpn": {"type": "string", "description": "nome do túnel WireGuard associado ao cliente (ex.: wg-telecomsul)"},
                "vpn_config": {"type": "string", "description": "texto do .conf WireGuard ou caminho do arquivo"},
                "host": {"type": "string", "description": "IP/hostname ou porta serial"},
                "port": {"type": "integer", "description": "porta SSH/Telnet (padrão 22 ou 23)"},
                "user": {"type": "string"},
                "password": {"type": "string", "description": "upsert: vai para o cofre de segredos e vira secret_ref. Uma senha que o usuário digitou no chat aparece como `[credencial digitada #…]`: passe o marcador como está, o Zerith põe a senha ao executar."},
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
                "snmp_community_ref": {"type": "string", "description": "nome do segredo no cofre com a comunidade SNMP RO"},
                "snmp_community": {"type": "string", "description": "upsert/upsert_client: comunidade SNMP RO vai direto para o cofre e vira snmp_community_ref"},
                "legacy_ssh": {"type": "boolean"},
                "fallback_access": {"type": "array", "items": {"type": "string"}, "description": "formas alternativas / backup de acesso ao mesmo equipamento (ex.: ['1.2.3.253:9090', '10.200.10.2:22', 'telnet://10.43.43.2:23 # out-of-band'])"},
                "add_fallback": {"type": "string", "description": "adiciona um acesso alternativo (IP:porta, telnet://ip:porta ou 'ip:porta via jump # rotulo') sem apagar o acesso principal nem outros fallbacks"},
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
                if matches!(act, "upsert" | "upsert_client" | "remove" | "save_vpn") {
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
             IPs públicos vão direto pela Internet sem chavear WireGuard (salvo se estiverem em `AllowedIPs` específico). \
             Se o principal falhar, tenta `fallback_access` e salva novos IPs que funcionarem como fallback. \
             Com `remember` (padrão quando há `client`), grava o equipamento e a senha no cofre.",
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
                "password": {"type": "string", "description": "senha direta (vai para o cofre se remember=true). Uma senha que o usuário digitou no chat aparece como `[credencial digitada #…]`: passe o marcador como está, o Zerith põe a senha ao executar."},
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
             `print follow`, ping sem fim) ou que estoura o prazo é interrompido (q/Ctrl+C) e o lote segue. \
             Para esperar um estado, use `until`, não `sleep`.",
            json!({"type": "object", "properties": {
                "id": {"type": "string"},
                // Só texto no schema: `anyOf` é recusado por parte dos provedores
                // (Gemini, alguns compatíveis com OpenAI). `batch_items` ainda aceita
                // `{"cmd", "timeout_secs"}` para quem mandar.
                "commands": {"type": "array", "description": "um comando por item; para um prazo maior use timeout_secs", "items": {"type": "string"}},
                "stop_on_error": {"type": "boolean", "description": "padrão true"},
                "auto_page": {"type": "boolean", "description": "padrão true"},
                "parse": {"type": "boolean", "description": "return each show/display table as JSON rows (TextFSM, ntc-templates or the user's own) instead of the screen; raw output for a command with no template"},
                "timeout_secs": {"type": "integer", "description": "prazo por comando, padrão 20, máximo 300"},
                "until": {"type": "string", "description": "só leitura: repete o lote a cada 3 s até a saída casar este regex; use âncoras (`\\bactive\\b` não casa `inactive`)"},
                "until_secs": {"type": "integer", "description": "espera máxima do until, padrão 60, máximo 300"}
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
            "remote_project",
            "Projeto que mora em um servidor (Linux por SSH), trabalhado em uma cópia neste computador: `pull` traz os arquivos \
             (depois só o que mudou), `status` compara os dois lados, `push` envia os editados com cópia de retorno e `undo` restaura \
             o último envio. Use para ler ou alterar código em servidor, no lugar de `cat`/`sed`/`grep` pelo terminal: grep, repo_map, \
             lsp, read_file e edit_file funcionam na cópia (projeto Go só para Linux: confira com `GOOS=linux go vet`). \
             Logs, banco, build e reinício continuam pelo terminal.",
            json!({"type": "object", "properties": {
                "action": {"type": "string", "enum": ["pull", "status", "push", "undo"]},
                "device": {"type": "string", "description": "servidor no inventário (ex.: vps-01 ou Cliente/vps-01)"},
                "client": {"type": "string"},
                "host": {"type": "string"},
                "port": {"type": "integer", "description": "padrão 22"},
                "user": {"type": "string"},
                "identity_file": {"type": "string", "description": "chave SSH de um servidor fora do inventário (a do `ssh -i`)"},
                "path": {"type": "string", "description": "pasta do projeto no servidor, absoluta (ex.: /opt/meu-app)"},
                "files": {"type": "array", "items": {"type": "string"}, "description": "push: só estes arquivos ou pastas (padrão: todos os alterados)"}
            }, "required": ["action", "path"]}),
            "pasta local da cópia, arquivos trazidos ou enviados e conflitos com a diferença",
            Permission::Shell,
            300,
            false,
            |args, _| Ok(remote_project::action(args)),
            remote_project::remote_project,
        ),
        make_with(
            "net_tunnel",
            "Abre, lista ou encerra túneis SSH port-forwarding local (`-L` nativo via russh, com suporte a jump_host e VPN) \
             para acessar interfaces WebUI, Grafana, Proxmox, Winbox, IPMI ou bancos internos atrás de roteadores/firewalls sem expor portas na internet.",
            json!({"type": "object", "properties": {
                "action": {"type": "string", "description": "open | list | close (padrão: open)"},
                "device": {"type": "string", "description": "dispositivo SSH/gateway no inventory.toml"},
                "client": {"type": "string", "description": "cliente no inventory.toml"},
                "host": {"type": "string"},
                "port": {"type": "integer", "description": "porta SSH do gateway (padrão 22)"},
                "user": {"type": "string"},
                "password_secret": {"type": "string", "description": "nome do segredo no cofre se não usar device do inventário"},
                "jump_host": {"type": "string", "description": "hop de salto opcional (user@ip:porta)"},
                "remote_host": {"type": "string", "description": "host de destino atrás do gateway SSH (padrão 127.0.0.1)"},
                "remote_port": {"type": "integer", "description": "porta de destino atrás do gateway (obrigatório em action=open, ex.: 8006, 443, 8291, 5432)"},
                "local_port": {"type": "integer", "description": "porta local em 127.0.0.1 (0 ou omitida = escolha automática)"},
                "auto_vpn": {"type": "boolean", "description": "sobe VPN do cliente antes se necessário (padrão true)"},
                "timeout_secs": {"type": "integer", "description": "timeout da conexão SSH em segundos (padrão 20)"},
                "id": {"type": "string", "description": "ID do túnel (ex.: tun-1) para action=close"}
            }}),
            "endpoint local `127.0.0.1:<porta>` e ID do túnel (ou lista de túneis ativos)",
            Permission::Network,
            60,
            false,
            |args, _| {
                let act = opt_str(args, "action").unwrap_or("open");
                if matches!(act, "list" | "ls") {
                    return Ok(None);
                }
                let tgt = opt_str(args, "device")
                    .or_else(|| opt_str(args, "host"))
                    .or_else(|| opt_str(args, "id"))
                    .unwrap_or("tunnel");
                let rhost = opt_str(args, "remote_host").unwrap_or("127.0.0.1");
                let rport = args["remote_port"].as_u64().unwrap_or(0);
                Ok(Some(Action::Network(format!(
                    "net_tunnel {act} {tgt} -> {rhost}:{rport}"
                ))))
            },
            net_tunnel,
        ),
        make_with(
            "net_dns",
            "Consulta registros DNS em Rust puro via hickory-resolver (A, AAAA, PTR automático para IPs, MX, TXT com dicas SPF/DMARC/DKIM, NS, SOA, CNAME, SRV, CAA, ALL). \
             Aceita resolver do sistema, IP/IP:PORTA customizado, DoH (`doh://cloudflare`, `doh://google`), DoT (`dot://cloudflare`, `dot://google`) ou `compare` (compara sistema vs 1.1.1.1 vs 8.8.8.8).",
            json!({"type": "object", "properties": {
                "name": {"type": "string", "description": "domínio ou IP para consulta (IPs fazem PTR reverso automático se record_type for omitido)"},
                "record_type": {"type": "string", "description": "A | AAAA | PTR | MX | TXT | NS | SOA | CNAME | SRV | CAA | ALL (padrão: A para domínios, PTR para IPs)"},
                "server": {"type": "string", "description": "system (padrão) | IP | IP:PORTA | doh://cloudflare | doh://google | dot://cloudflare | dot://google | compare"},
                "timeout_secs": {"type": "integer", "description": "timeout da consulta em segundos (1..=30, padrão 5)"}
            }, "required": ["name"]}),
            "registros DNS com TTL, latência e notas/comparação",
            Permission::Network,
            45,
            true,
            |args, _| {
                let h = opt_str(args, "name").unwrap_or("net_dns");
                Ok(Some(Action::Network(format!("net_dns {h}"))))
            },
            dns::net_dns,
        ),
        make_with(
            "net_tls",
            "Inspeciona handshake TLS e cadeia X.509 de qualquer endpoint TCP em Rust puro (sem OpenSSL): \
             versão TLS, cipher suite, Subject/Issuer, SANs, expiração (`days_remaining`), \
             auto-assinado e status de validação `webpki-roots` + hostname (mesmo quando expirado ou inválido).",
            json!({"type": "object", "properties": {
                "host": {"type": "string", "description": "IP ou hostname do alvo"},
                "port": {"type": "integer", "description": "porta TCP/TLS (padrão 443)"},
                "sni": {"type": "string", "description": "Server Name Indication (padrão = host)"},
                "timeout_ms": {"type": "integer", "description": "timeout em ms (padrão 8000)"}
            }, "required": ["host"]}),
            "relatório do handshake TLS, certificado leaf e cadeia X.509",
            Permission::Read,
            15,
            true,
            |args, _| {
                let h = opt_str(args, "host").unwrap_or("net_tls");
                Ok(Some(Action::Network(format!("net_tls {h}"))))
            },
            intel::net_tls,
        ),
        make_with(
            "net_ip_intel",
            "Inteligência de IP, prefixo CIDR ou ASN (`AS13335`): classifica offline faixas privadas/especiais \
             (RFC 1918, CGNAT RFC 6598, loopback, link-local, ULA) sem tráfego externo e, para alvos públicos, \
             consulta titularidade/abuse via RDAP, prefixo/ASN originador via RIPEstat e validação RPKI (ROA).",
            json!({"type": "object", "properties": {
                "target": {"type": "string", "description": "IPv4/IPv6, CIDR (1.1.1.0/24) ou ASN (AS13335)"},
                "include_rpki": {"type": "boolean", "description": "consultar validação RPKI/ROA via RIPEstat (padrão true)"},
                "timeout_ms": {"type": "integer", "description": "timeout HTTP em ms (padrão 8000)"}
            }, "required": ["target"]}),
            "classificação offline ou dados RDAP + BGP/ASN + RPKI do alvo",
            Permission::Read,
            15,
            true,
            |args, _| {
                let t = opt_str(args, "target").unwrap_or("net_ip_intel");
                Ok(Some(Action::Network(format!("net_ip_intel {t}"))))
            },
            intel::net_ip_intel,
        ),
        make_with(
            "net_pcap",
            "Analisa capturas `.pcap` e `.pcapng` nativamente em Rust (sem `tshark`/`tcpdump`): \
             saúde TCP (abertura, resposta do servidor, MSS, janela zerada, repetição) com a leitura \
             do que isso indica, PPPoE (PADI a PADS, autenticação e o IP dentro da sessão), \
             resumo de protocolos, top talkers/fluxos, portas de serviço (BGP/DNS/SNMP/SSH/TLS), \
             VLANs 802.1Q e anomalias NOC (TCP RST, retransmissões, SYN sem ACK, erros ICMP e DNS NXDOMAIN/SERVFAIL).",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "caminho do arquivo .pcap ou .pcapng"},
                "filter_ip": {"type": "string", "description": "filtra pacotes por IP exato ou prefixo/trecho"},
                "filter_port": {"type": "integer", "description": "filtra pacotes por porta TCP/UDP"},
                "filter_proto": {"type": "string", "description": "filtra por protocolo (tcp|udp|icmp|arp|dns|bgp|snmp|tls|ssh|http)"},
                "top_n": {"type": "integer", "description": "quantidade de itens nos rankings (padrão 10)"},
                "max_packets": {"type": "integer", "description": "limite de pacotes processados (padrão 50000, máximo 500000)"},
                "anomalies_only": {"type": "boolean", "description": "se true, exibe apenas resumo e anomalias NOC"}
            }, "required": ["path"]}),
            "resumo estruturado da captura (.pcap/.pcapng) e anomalias detectadas",
            Permission::Read,
            30,
            true,
            |args, ctx| Ok(Some(Action::Read(ctx.resolve(str_arg(args, "path")?)))),
            pcap::net_pcap,
        ),
        make_with(
            "net_path",
            "Mede o caminho até `host` (ou `device` + `client`, ou varredura paralela em `hosts: [...]`): \
             perda, latência e jitter (min/avg/p95/max ms), maior MTU sem fragmentar \
             (referências: 1500 Ethernet, 1492 PPPoE, 1420 WireGuard, 1400 IPsec) \
             e, com `traceroute`, saltos estilo MTR (com perda e RTT por salto). No Windows usa Win32 ICMP nativo sem precisar de admin.",
            json!({"type": "object", "properties": {
                "host": {"type": "string", "description": "IP ou hostname de destino"},
                "hosts": {"type": "array", "items": {"type": "string"}, "description": "opcional: lista de até 32 hosts/IPs para varredura paralela comparativa (RTT, p95, jitter e perda)"},
                "device": {"type": "string", "description": "opcional: nome do dispositivo no inventory.toml"},
                "client": {"type": "string", "description": "opcional: cliente para resolver o dispositivo e chavear a VPN WireGuard"},
                "count": {"type": "integer", "description": "quantidade de sondas de latência/jitter, padrão 4 (máx 10)"},
                "discover_mtu": {"type": "boolean", "description": "testa Path MTU com bit Don't-Fragment, padrão true"},
                "traceroute": {"type": "boolean", "description": "executa traceroute MTR por salto, padrão false"},
                "port": {"type": "integer", "description": "porta TCP fallback para medir RTT/jitter se ICMP for bloqueado, padrão 22"}
            }}),
            "perda, latência, p95, jitter, MTU máximo e saltos",
            Permission::Network,
            60,
            true,
            |args, _| {
                let h = opt_str(args, "host")
                    .or_else(|| opt_str(args, "device"))
                    .or_else(|| {
                        args["hosts"]
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(Value::as_str)
                    })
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
                "device": {"type": "string", "description": "com dry_run, sem terminal: equipamento do inventário (`Cliente/nome`). `commands_check` diz o que ele já aceitou ou recusou de cada comando; use em templates e código que enviam comandos (aceita marcadores como `{slot}`)"},
                "pre_checks": {"type": "array", "items": {"type": "string"}, "description": "comandos read-only de referência antes da mudança"},
                "config_commands": {"type": "array", "items": {"type": "string"}, "description": "comandos de configuração a aplicar na transação; o Zerith entra e sai do modo de configuração sozinho (não mande `configure terminal`/`end`)"},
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
            "JSON com status (`dry_run`, `committed`, `rolled_back` ou `not_applied` = nada mudou), plano, pré/pós-checks e motivos",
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
/// "WireGuard Tunnel" and their IPv4 routes, asked of the system itself
/// (PowerShell took over a second). Linux/macOS: `wg show
/// interfaces` and `ip -4 route show dev <if>`.
pub fn system_wireguard_tunnels() -> Vec<SystemTunnel> {
    #[cfg(windows)]
    let raw = win_tunnels::rows().join("\n");
    #[cfg(not(windows))]
    let raw = {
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

/// Checks whether `ip` is contained in `cidr`, returning the prefix length
/// when matched (so callers can distinguish `/0` defaults from specific routes).
fn ip_in_cidr(ip: IpAddr, cidr: &str) -> Option<u32> {
    let (net_str, len_str) = cidr.trim().split_once('/')?;
    let len = len_str.trim().parse::<u32>().ok()?;
    match (ip, net_str.trim().parse::<IpAddr>().ok()?) {
        (IpAddr::V4(ip4), IpAddr::V4(net4)) => {
            if len > 32 {
                return None;
            }
            let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
            ((u32::from(ip4) & mask) == (u32::from(net4) & mask)).then_some(len)
        }
        (IpAddr::V6(ip6), IpAddr::V6(net6)) => {
            if len > 128 {
                return None;
            }
            let mask = if len == 0 {
                0
            } else {
                u128::MAX << (128 - len)
            };
            ((u128::from(ip6) & mask) == (u128::from(net6) & mask)).then_some(len)
        }
        _ => None,
    }
}

/// Returns the most-specific matching route (`prefix_len > 0`) for `ip`,
/// ignoring catch-all `0.0.0.0/0` and `::/0` entries.
pub fn ip_in_specific_routes(ip: IpAddr, routes: &[String]) -> Option<String> {
    routes
        .iter()
        .filter_map(|r| {
            let plen = ip_in_cidr(ip, r)?;
            (plen > 0).then_some((plen, r))
        })
        .max_by_key(|(plen, _)| *plen)
        .map(|(_, r)| r.clone())
}

/// Decides whether connecting to `dev` requires activating/switching its WireGuard `vpn`.
/// Skips VPN switching when the first hop is a public IP that is NOT covered by a
/// specific (non-`/0`) subnet in the saved VPN profile's `AllowedIPs` or active tunnel routes.
pub fn endpoint_needs_vpn(
    dev: &DeviceEntry,
    profiles: &[WireGuardProfile],
    active_tunnels: &[SystemTunnel],
) -> (bool, Option<String>) {
    if dev.transport == DeviceTransport::Serial {
        return (false, None);
    }
    let Some(vpn_name) = dev.vpn.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return (false, None);
    };
    let first_hop = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(dev.host.trim());

    if let Some(ip) = extract_host_ip(first_hop) {
        if is_public_ip(ip) {
            let prof_match = profiles
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(vpn_name))
                .and_then(|p| ip_in_specific_routes(ip, &p.allowed_ips));
            let tun_match = active_tunnels
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(vpn_name))
                .and_then(|t| ip_in_specific_routes(ip, &t.routes));
            if prof_match.is_none() && tun_match.is_none() {
                return (
                    false,
                    Some(format!(
                        "IP público {ip} — acesso direto pela Internet sem acionar VPN `{vpn_name}`"
                    )),
                );
            }
        }
    }
    (true, None)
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
/// jump host, else the device), or that none does. For public IPs not
/// routed by a tunnel, never suggest unrelated WireGuard tunnels/jump hosts.
fn reach_note(dev: &DeviceEntry) -> Option<String> {
    let first_hop = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|j| {
            let no_user = j.rsplit('@').next().unwrap_or(j);
            extract_host_ip(no_user)
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| no_user.to_string())
        })
        .unwrap_or_else(|| {
            extract_host_ip(&dev.host)
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| dev.host.clone())
        });
    let ip = first_hop.parse::<IpAddr>().ok()?;
    let tunnels = system_wireguard_tunnels();
    let tun_match = match ip {
        IpAddr::V4(_) => tunnel_for(&tunnels, &first_hop),
        IpAddr::V6(_) => None,
    };
    if let Some((name, route)) = tun_match {
        return Some(format!(
            "[rota: {first_hop} sai pelo túnel WireGuard {name} ({route}); confira se ele está de pé e se o outro lado responde]"
        ));
    }
    if is_public_ip(ip) {
        let port_hint = match dev.transport {
            DeviceTransport::Telnet if dev.port == 0 => 23,
            DeviceTransport::Ssh if dev.port == 0 => 22,
            _ => dev.port,
        };
        return Some(format!(
            "[rota: {first_hop} é um IP público (sai direto pela Internet, sem WireGuard). Confira porta {port_hint}, ACL/firewall de origem ou credenciais]"
        ));
    }
    Some(if tunnels.is_empty() {
        format!(
            "[rota: nenhum túnel WireGuard ativo; {first_hop} sai pela rota padrão. Se ele fica atrás de uma VPN, suba-a (`net_vpn`)]"
        )
    } else {
        format!(
            "[rota: {first_hop} não está em nenhum dos túneis ativos ({}). Rode `net_vpn` status: um host de outro túnel pode servir de `jump_host`]",
            tunnels
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

pub fn detect_active_wireguard_tunnels() -> Vec<String> {
    let mut active = Vec::new();
    let mut wg_cmd = std::process::Command::new("wg");
    wg_cmd.args(["show", "interfaces"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        wg_cmd.creation_flags(0x0800_0000);
    }
    if let Ok(out) = wg_cmd.output() {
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

/// Infers a platform [`Vendor`] from device name, username, description, and tags
/// when no explicit vendor (or `generic`) was provided.
pub fn infer_vendor_from_metadata(
    name: &str,
    user: &str,
    description: Option<&str>,
    tags: &[String],
) -> Option<Vendor> {
    let mut parts = Vec::with_capacity(3 + tags.len());
    parts.push(name);
    if let Some(d) = description {
        parts.push(d);
    }
    for t in tags {
        parts.push(t.as_str());
    }
    let hay = parts.join(" ").to_ascii_lowercase();
    let tokens: Vec<&str> = hay
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let has_tok = |w: &str| tokens.contains(&w);
    let has_pref_digits = |p: &str, min_digits: usize| {
        tokens.iter().any(|t| {
            t.strip_prefix(p).is_some_and(|rest| {
                rest.len() >= min_digits && rest.chars().all(|c| c.is_ascii_digit())
            })
        })
    };
    let u = user.trim().to_ascii_lowercase();

    if hay.contains("mikrotik")
        || hay.contains("routeros")
        || hay.contains("mikrotrick")
        || has_tok("mk")
        || has_pref_digits("rb", 3)
        || has_pref_digits("ccr", 3)
        || has_pref_digits("crs", 3)
    {
        return Some(Vendor::MikrotikRouterOs);
    }

    if hay.contains("huawei")
        || has_tok("vrp")
        || has_tok("ne20")
        || has_tok("ne40")
        || has_tok("ne8000")
        || hay.contains("ma58")
        || hay.contains("ma56")
    {
        if has_tok("olt") || hay.contains("ma58") || hay.contains("ma56") {
            return Some(Vendor::HuaweiOlt);
        }
        return Some(Vendor::HuaweiVrp);
    }

    if hay.contains("cisco")
        || has_tok("catalyst")
        || has_tok("nexus")
        || hay.contains("nx-os")
        || has_tok("nxos")
        || hay.contains("ios-xe")
        || hay.contains("ios-xr")
        || has_pref_digits("asr", 3)
        || has_tok("n5k")
        || has_tok("n9k")
    {
        if hay.contains("nx-os")
            || has_tok("nxos")
            || has_tok("nexus")
            || has_tok("n5k")
            || has_tok("n9k")
        {
            return Some(Vendor::CiscoNxos);
        }
        if hay.contains("ios-xr") || hay.contains("ios xr") || hay.contains("asr9") {
            return Some(Vendor::CiscoXr);
        }
        if hay.contains("ios-xe")
            || hay.contains("ios xe")
            || hay.contains("asr1")
            || hay.contains("isr4")
        {
            return Some(Vendor::CiscoIosXe);
        }
        return Some(Vendor::CiscoIos);
    }

    if hay.contains("ubiquiti")
        || hay.contains("unifi")
        || hay.contains("airos")
        || hay.contains("airmax")
        || has_tok("ubnt")
        || u == "ubnt"
    {
        if hay.contains("unifi") {
            return Some(Vendor::UbiquitiUnifi);
        }
        return Some(Vendor::UbiquitiAirOs);
    }

    if hay.contains("proxmox") || has_tok("pve") {
        return Some(Vendor::Proxmox);
    }
    if hay.contains("fortinet") || hay.contains("fortigate") || hay.contains("fortios") {
        return Some(Vendor::FortinetFortiOs);
    }
    if hay.contains("juniper") || has_tok("junos") {
        return Some(Vendor::JuniperJunos);
    }
    if hay.contains("datacom") {
        if has_tok("dmos") {
            return Some(Vendor::DatacomDmos);
        }
        return Some(Vendor::Datacom);
    }
    if hay.contains("fiberhome") || hay.contains("an5516") {
        return Some(Vendor::FiberHomeOlt);
    }
    if has_tok("parks") {
        return Some(Vendor::ParksOlt);
    }
    if has_tok("zte") || has_tok("c300") || has_tok("c320") || has_tok("c600") {
        return Some(Vendor::ZteOlt);
    }
    if has_tok("vsol") || hay.contains("v-sol") {
        return Some(Vendor::VsolOlt);
    }
    if has_tok("vyos") {
        return Some(Vendor::VyOS);
    }
    if has_tok("arista") {
        return Some(Vendor::AristaEos);
    }
    if has_tok("linux")
        || has_tok("ubuntu")
        || has_tok("debian")
        || has_tok("centos")
        || has_tok("rocky")
        || has_tok("alma")
    {
        return Some(Vendor::Linux);
    }

    None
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
        0 => {
            let scoped: Vec<String> = inv
                .iter()
                .filter(|d| match effective_client {
                    Some(cf) => d
                        .client
                        .as_deref()
                        .is_some_and(|dc| dc.trim().eq_ignore_ascii_case(cf)),
                    None => true,
                })
                .map(DeviceEntry::display_qualified_name)
                .collect();
            let pool: Vec<String> = if scoped.is_empty() {
                inv.iter()
                    .map(DeviceEntry::display_qualified_name)
                    .collect()
            } else {
                scoped
            };
            let suggestions: Vec<String> =
                zerith_core::fuzzy::fuzzy_rank(target_name, &pool, |s| s.as_str(), 3)
                    .into_iter()
                    .map(|(name, _)| format!("`{name}`"))
                    .collect();
            let hint = if suggestions.is_empty() {
                String::new()
            } else {
                format!(" — você quis dizer: {}?", suggestions.join(", "))
            };
            Err(format!(
                "dispositivo `{}` não encontrado no inventory.toml{hint}",
                if let Some(c) = effective_client {
                    format!("{c}/{target_name}")
                } else {
                    target_name.to_string()
                }
            ))
        }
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

struct ResolvedConnect {
    dev: DeviceEntry,
    from_inventory: bool,
    original_inventory: Option<DeviceEntry>,
    explicit_endpoint_override: bool,
}

fn resolve_connect_target(args: &Value, ctx: &CallCtx<'_>) -> Result<ResolvedConnect> {
    let explicit_transport = opt_str(args, "transport").and_then(DeviceTransport::parse);
    let serial_override = opt_str(args, "serial_port").map(str::to_string);
    // Strict JSON schemas often send `0` as placeholder for unset numeric fields;
    // ignore 0 so it never clobbers the device's configured port (e.g. 9090) or baud_rate.
    let baud_override = args["baud_rate"]
        .as_u64()
        .filter(|&b| b > 0)
        .map(|b| b as u32);
    let port_override = args["port"]
        .as_u64()
        .filter(|&p| p > 0)
        .map(|p| p.min(65535) as u16);
    let client_arg = opt_str(args, "client").map(str::to_string);
    let site_arg = opt_str(args, "site").map(str::to_string);
    let vpn_arg = opt_str(args, "vpn").map(str::to_string);
    let host_override = opt_str(args, "host").map(str::to_string);
    let jump_override = opt_str(args, "jump_host").map(str::to_string);
    let legacy_override = args["legacy_ssh"].as_bool();

    if let Some(name) = opt_str(args, "device") {
        let root = zerith_core::Paths::resolve().root().to_path_buf();
        let inv = load_inventory(ctx.workspace, Some(&root)).map_err(ToolError::Failed)?;
        let mut dev =
            find_inventory_device(&inv, name, client_arg.as_deref()).map_err(ToolError::Failed)?;
        let original_inventory = dev.clone();
        let mut explicit_endpoint_override = false;

        if let Some(c) = client_arg {
            dev.client = Some(c);
        }
        if let Some(s) = site_arg {
            dev.site = Some(s);
        }
        if let Some(ref h) = host_override {
            if !h.trim().eq_ignore_ascii_case(dev.host.trim()) {
                dev.host = h.trim().to_string();
                explicit_endpoint_override = true;
                // When switching an inventory device to an explicit public IP directly,
                // do not drag along the old private endpoint's jump_host or VPN unless explicitly passed.
                if host_is_public_ip(&dev.host) {
                    if jump_override.is_none() {
                        dev.jump_host = None;
                    }
                    if vpn_arg.is_none() {
                        dev.vpn = None;
                    }
                }
            }
        }
        if let Some(v) = vpn_arg {
            if dev.vpn.as_deref() != Some(v.as_str()) {
                explicit_endpoint_override = true;
            }
            dev.vpn = Some(v);
        }
        if let Some(t) = explicit_transport {
            if dev.transport != t {
                explicit_endpoint_override = true;
            }
            dev.transport = t;
        }
        if let Some(sp) = serial_override {
            dev.serial_port = Some(sp);
            if explicit_transport.is_none() {
                dev.transport = DeviceTransport::Serial;
            }
            explicit_endpoint_override = true;
        }
        if let Some(b) = baud_override {
            dev.baud_rate = b;
        }
        if let Some(u) = opt_str(args, "user") {
            dev.user = u.to_string();
        }
        if let Some(p) = port_override {
            if dev.port != p {
                explicit_endpoint_override = true;
            }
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
        if let Some(j) = jump_override {
            if dev.jump_host.as_deref() != Some(j.as_str()) {
                explicit_endpoint_override = true;
            }
            dev.jump_host = Some(j);
        }
        if let Some(true) = legacy_override {
            dev.legacy_ssh = true;
        }
        return Ok(ResolvedConnect {
            dev,
            from_inventory: true,
            original_inventory: Some(original_inventory),
            explicit_endpoint_override,
        });
    }

    let host = host_override.or(serial_override.clone()).ok_or_else(|| {
        ToolError::BadArguments(
            "informe `device`, `host` ou `serial_port` para `net_connect`".into(),
        )
    })?;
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
    let name = opt_str(args, "name").unwrap_or(&host).to_string();
    let vendor = opt_str(args, "vendor")
        .and_then(Vendor::parse)
        .filter(|&v| v != Vendor::Generic)
        .or_else(|| infer_vendor_from_metadata(&name, &user, None, &[]))
        .unwrap_or(Vendor::Generic);
    let role = opt_str(args, "role")
        .and_then(DeviceRole::parse)
        .unwrap_or(DeviceRole::Lab);
    let dev = DeviceEntry {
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
        snmp_community_ref: opt_str(args, "snmp_community_ref").map(str::to_string),
        identity_file: opt_str(args, "identity_file").map(str::to_string),
        jump_host: jump_override,
        legacy_ssh: legacy_override.unwrap_or(false),
        fallback_access: Vec::new(),
        tags: Vec::new(),
        description: None,
    };
    Ok(ResolvedConnect {
        dev,
        from_inventory: false,
        original_inventory: None,
        explicit_endpoint_override: false,
    })
}

fn resolve_connect_device(args: &Value, ctx: &CallCtx<'_>) -> Result<DeviceEntry> {
    Ok(resolve_connect_target(args, ctx)?.dev)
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

/// How a change is undone, and so how its commands are typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxMode {
    /// The vendor's own timer or confirmed commit.
    Native,
    /// `rollback_commands`, typed in the configuration mode.
    Explicit,
    /// `rollback_commands`, in a session the caller left inside the
    /// configuration: typed as given, right where it is.
    AsIs,
}

fn build_tx_plan(
    vendor: Vendor,
    pre_checks: Vec<String>,
    config_commands: Vec<String>,
    post_checks: Vec<String>,
    explicit_rollback: Vec<String>,
    revert_secs: u64,
    mode: TxMode,
) -> VendorTxPlan {
    let revert_secs = revert_secs.clamp(60, 600);
    let revert_mins = revert_secs.div_ceil(60).max(1);

    let mut commit_step = None;
    let mut abandon: Vec<String> = Vec::new();
    let (rollback_mode, apply_sequence, confirm_sequence, rollback_sequence) =
        if mode == TxMode::AsIs {
            (
                "explicit_rollback",
                config_commands,
                Vec::new(),
                explicit_rollback,
            )
        } else if mode == TxMode::Explicit {
            let apply = config_mode::wrap(vendor, config_commands);
            commit_step = apply.commit_step;
            abandon = apply.abandon;
            (
                "explicit_rollback",
                apply.commands,
                Vec::new(),
                config_mode::wrap(vendor, explicit_rollback).commands,
            )
        } else {
            match vendor {
                Vendor::CiscoIosXe | Vendor::CiscoIos => {
                    let mut seq = Vec::with_capacity(config_commands.len() + 2);
                    seq.push(format!("configure terminal revert timer {revert_mins}"));
                    seq.extend(config_commands);
                    (
                        "iosxe_revert_timer",
                        seq,
                        vec!["configure confirm".to_string()],
                        vec!["configure revert now".to_string()],
                    )
                }
                Vendor::CiscoXr => {
                    let mut seq = Vec::with_capacity(config_commands.len() + 2);
                    seq.push("configure".into());
                    seq.extend(config_commands);
                    seq.push(format!("commit confirmed {revert_secs}"));
                    commit_step = Some(seq.len() - 1);
                    // Uncommitted target config: drop it, or the next
                    // `commit` would push it.
                    abandon = vec!["abort".into()];
                    (
                        "iosxr_commit_confirmed",
                        seq,
                        // The apply ends at exec, where `commit` is refused.
                        vec!["configure".into(), "commit".into(), "end".into()],
                        vec!["rollback configuration last 1".to_string()],
                    )
                }
                Vendor::DatacomDmos | Vendor::Datacom => {
                    let mut seq = Vec::with_capacity(config_commands.len() + 2);
                    seq.push("config".into());
                    seq.extend(config_commands);
                    // DmOS (ConfD) takes the timeout in minutes (Command
                    // Reference: "Sets the timeout (in minutes) to undo the
                    // commit", default 10). Seconds here meant 180 = 3 hours.
                    seq.push(format!("commit confirmed {revert_mins}"));
                    // The pending confirmed commit is undone with `commit
                    // abort` ("Aborts a pending confirmed commit", Command
                    // Reference); a bare `rollback` is not a DmOS command,
                    // and `rollback configuration` needs its own commit.
                    let rb = vec!["commit abort".to_string()];
                    commit_step = Some(seq.len() - 1);
                    abandon = vec!["abort".into()];
                    // The apply ends at exec; a plain `commit` confirms
                    // only in config mode (exec answers "Invalid input").
                    (
                        "dmos_commit_confirmed",
                        seq,
                        vec!["config".into(), "commit".into(), "exit".into()],
                        rb,
                    )
                }
                Vendor::JuniperJunos => {
                    let mut seq = Vec::with_capacity(config_commands.len() + 2);
                    seq.push("configure".into());
                    seq.extend(config_commands);
                    seq.push(format!("commit confirmed {revert_mins}"));
                    let rb = vec![
                        "configure".into(),
                        "rollback 1".into(),
                        "commit".into(),
                        "exit".into(),
                    ];
                    commit_step = Some(seq.len() - 1);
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
                // No native rollback: the caller is given `Explicit`.
                _ => unreachable!("no native rollback for {vendor:?}"),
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

/// Vendors whose own timer or confirmed commit undoes a change.
fn has_native_rollback(vendor: Vendor) -> bool {
    matches!(
        vendor,
        Vendor::CiscoIosXe
            | Vendor::CiscoIos
            | Vendor::CiscoXr
            | Vendor::DatacomDmos
            | Vendor::Datacom
            | Vendor::JuniperJunos
    )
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
        // Nothing else goes out behind a command still running: no next step,
        // no confirm and no rollback.
        if out.contains(terminal::STILL_RUNNING_NOTE) {
            return Err(ToolError::Failed(format!(
                "`{cmd}` ainda está em execução depois de {secs}s: o Zerith não o interrompeu \
                 nem enviou mais nada. Acompanhe com terminal_send sem input e confira o estado \
                 antes de continuar (um commit confirmed sem confirmação volta sozinho).\n{out}"
            )));
        }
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

/// Where the network tools save configuration backups.
fn backups_root(workspace: &Path) -> std::path::PathBuf {
    zerith_core::Settings::load(&zerith_core::Paths::resolve(), Some(workspace))
        .settings
        .network
        .backups_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| workspace.join("backups"))
}

/// The last saved configuration of `dev`, by the tools or by the app.
fn last_backup(dev: &DeviceEntry, workspace: &Path) -> Option<String> {
    let app = zerith_core::Paths::resolve().root().join("backups");
    [backups_root(workspace), app].iter().find_map(|root| {
        std::fs::read_to_string(live::device_backup_dir(root, dev).join("latest.cfg")).ok()
    })
}

fn net_change(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let lent = std::cell::Cell::new(None);
    let out = net_change_with(args, ctx, exec, &lent)?;
    // The archive was only there for the timer: the configuration goes back
    // to what it was plus the change. After an error nothing else is typed.
    // Nor with the session lost: the router may still be about to go back.
    if let (Some(vendor), Some(id), false) = (
        lent.get(),
        opt_str(args, "id"),
        out.contains("\"session_lost\""),
    ) {
        if terminal::is_open(id) && !config_mode::in_config(vendor, &terminal::last_line(id)) {
            let _ = lend_archive(id, vendor, false, exec);
        }
    }
    Ok(out)
}

/// `configure terminal revert timer` needs an `archive` path. Without one
/// the router itself could not undo a change that cuts the access, so a path
/// is set for the change (`on`) and taken away after it. Only the path: the
/// block may hold logging settings of the owner. `true`: it was accepted.
fn lend_archive(id: &str, vendor: Vendor, on: bool, exec: &Exec<'_>) -> Result<bool> {
    let path = if on { "path" } else { "no path" };
    let cmds = [
        "configure terminal".to_string(),
        "archive".into(),
        format!("{path} flash:zerith-retorno"),
        "end".into(),
    ];
    let (_, err) = run_change_commands(id, vendor, &cmds, 10, true, exec)?;
    config_mode::leave(id, vendor, true, exec)?;
    Ok(err.is_none())
}

fn net_change_with(
    args: &Value,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
    lent: &std::cell::Cell<Option<Vendor>>,
) -> Result<String> {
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
    // Only the check names a device: a change goes to an open terminal.
    let device = opt_str(args, "device")
        .filter(|_| dry_run)
        .map(|d| {
            let root = zerith_core::Paths::resolve().root().to_path_buf();
            let inv = load_inventory(ctx.workspace, Some(&root))?;
            find_inventory_device(&inv, d, None)
        })
        .transpose()
        .map_err(ToolError::Failed)?;
    let vendor = opt_str(args, "vendor")
        .and_then(Vendor::parse)
        .or_else(|| device.as_ref().map(|d| d.vendor))
        .or_else(|| {
            id.and_then(terminal::terminal_meta)
                .and_then(|(v, _, _)| v)
                .and_then(|v| Vendor::parse(&v))
        })
        .unwrap_or_default();

    let mode = if use_vendor_rollback && has_native_rollback(vendor) {
        TxMode::Native
    } else if id.is_some_and(|id| {
        terminal::is_open(id) && config_mode::in_config(vendor, &terminal::last_line(id))
    }) {
        TxMode::AsIs
    } else {
        TxMode::Explicit
    };
    let build = |mode| {
        build_tx_plan(
            vendor,
            pre_checks.clone(),
            config_commands.clone(),
            post_checks.clone(),
            explicit_rollback.clone(),
            revert_secs,
            mode,
        )
    };
    let mut plan = build(mode);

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
        let mut out = json!({
            "status": "dry_run",
            "plan": plan,
            "snapshot_commands": snap_cmds,
            "warning": no_rollback,
        });
        let named = device
            .as_ref()
            .map(DeviceEntry::display_qualified_name)
            .or_else(|| terminal::terminal_meta(id?)?.1);
        if let Some(name) = named {
            let backup = device.as_ref().and_then(|d| last_backup(d, ctx.workspace));
            let mut cmds = config_commands.clone();
            cmds.extend(explicit_rollback.iter().chain(&post_checks).cloned());
            out["commands_check"] = cli_known::check(&name, vendor, &cmds, backup.as_deref());
        }
        return serde_json::to_string_pretty(&out).map_err(|e| ToolError::Failed(e.to_string()));
    }
    if let Some(why) = no_rollback {
        return Err(ToolError::BadArguments(why));
    }

    let id = id.ok_or_else(|| {
        ToolError::BadArguments("`id` do terminal é obrigatório quando dry_run=false".into())
    })?;
    let reopened = reopen_if_dropped(id, ctx, exec)?;

    let leave = |discard: bool| match mode {
        TxMode::AsIs => Ok(()),
        _ => config_mode::leave(id, vendor, discard, exec),
    };
    // The native plan starts at exec; a session left in the configuration
    // would refuse its first step.
    leave(true)?;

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

    // The way in and the first command: refused there, nothing was changed.
    // Only on line-based CLIs: one RouterOS or shell line can do half its work.
    let nothing_went_in = |plan: &VendorTxPlan, out: &[(String, String)]| {
        config_mode::config_mode(vendor).is_some()
            && mode != TxMode::AsIs
            && out.last().is_some_and(|(_, o)| has_cli_error(o).is_some())
            && out.len() <= config_mode::entry_len(vendor, &plan.apply_sequence) + 1
    };
    let mut note = None;
    let (mut apply_out, mut apply_err) =
        run_change_commands(id, vendor, &plan.apply_sequence, per_cmd_secs, true, exec)?;
    // Refused at the door: with the timer accepted, a wrong first command
    // would leave the session inside the configuration.
    let timer_refused = |err: &Option<String>, out: &[(String, String)]| {
        err.is_some()
            && terminal::is_open(id)
            && nothing_went_in(&plan, out)
            && !config_mode::in_config(vendor, &terminal::last_line(id))
    };
    if plan.rollback_mode == "iosxe_revert_timer"
        && timer_refused(&apply_err, &apply_out)
        && lend_archive(id, vendor, true, exec)?
    {
        lent.set(Some(vendor));
        note = Some("o equipamento não tinha `archive`: usei `path flash:zerith-retorno` só durante a mudança, para ele voltar sozinho se o acesso caísse, e retirei no fim (o arquivo de retorno fica na flash)");
        (apply_out, apply_err) =
            run_change_commands(id, vendor, &plan.apply_sequence, per_cmd_secs, true, exec)?;
    }
    if plan.rollback_mode == "iosxe_revert_timer" && timer_refused(&apply_err, &apply_out) {
        // The router did not open the configuration with a timer (it needs
        // `archive`).
        if explicit_rollback.is_empty() {
            note = Some("o equipamento recusou `configure terminal revert timer` (precisa de `archive` configurado); envie `rollback_commands` para aplicar com retorno explícito");
        } else {
            note = Some("o equipamento recusou `configure terminal revert timer` (precisa de `archive` configurado): apliquei com o retorno explícito de `rollback_commands`, sem temporizador");
            plan = build(TxMode::Explicit);
            (apply_out, apply_err) =
                run_change_commands(id, vendor, &plan.apply_sequence, per_cmd_secs, true, exec)?;
        }
    }
    if apply_err.is_none() {
        leave(false)?;
    }
    // The revert timer starts at the commit (end of apply), not here; this
    // is when it was armed, give or take the last step.
    let armed_at = std::time::Instant::now();
    let (post_out, post_err) = if apply_err.is_none() {
        run_change_commands(id, vendor, &plan.post_checks, per_cmd_secs, false, exec)?
    } else {
        (Vec::new(), None)
    };

    // The session dropped with the change half sent: log in again and read,
    // never resend.
    if !terminal::is_open(id) {
        let back = matches!(reopen_if_dropped(id, ctx, exec), Ok(Some(_)));
        let state = if back {
            run_change_commands(id, vendor, &plan.post_checks, per_cmd_secs, false, exec)?.0
        } else {
            Vec::new()
        };
        return serde_json::to_string_pretty(&json!({
            "status": "session_lost",
            "reasons": [apply_err.or(post_err)],
            "reconnected": back,
            "note": "nenhum comando foi reenviado e nenhum rollback foi tentado: confira o estado do equipamento antes de continuar",
            "apply_outputs": apply_out,
            "state": state,
        }))
        .map_err(|e| ToolError::Failed(e.to_string()));
    }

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
            "note": note,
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
    let refused = !apply_ok && nothing_went_in(&plan, &apply_out);
    let timer_open = plan.rollback_mode == "iosxe_revert_timer"
        && config_mode::in_config(vendor, &terminal::last_line(id));
    let undo = if refused && !timer_open {
        &Vec::new()
    } else if committed || plan.abandon_sequence.is_empty() {
        &plan.rollback_sequence
    } else {
        &plan.abandon_sequence
    };
    // The abandon is typed inside the configuration, the rollback at exec.
    let abandoning = !committed && !plan.abandon_sequence.is_empty();
    if !abandoning {
        leave(true)?;
    }
    let (mut rb_out, mut rb_err) =
        run_change_commands(id, vendor, undo, per_cmd_secs, false, exec)?;
    leave(true)?;
    // The native rollback was refused: the caller's own takes over.
    if !abandoning
        && !refused
        && plan.rollback_mode != "explicit_rollback"
        && !explicit_rollback.is_empty()
        && (rb_err.is_some() || rb_out.iter().any(|(_, o)| has_cli_error(o).is_some()))
        && terminal::is_open(id)
    {
        note = Some("o retorno nativo falhou; usei `rollback_commands`");
        (rb_out, rb_err) = run_change_commands(
            id,
            vendor,
            &build(TxMode::Explicit).rollback_sequence,
            per_cmd_secs,
            false,
            exec,
        )?;
        leave(true)?;
    }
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
        "status": if refused { "not_applied" } else { "rolled_back" },
        "reasons": fail_reasons,
        "note": note.or(refused.then_some("o primeiro comando foi recusado: nada mudou no equipamento")),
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

fn parse_access_endpoint_value(v: &Value) -> Option<AccessEndpoint> {
    if let Some(s) = v.as_str() {
        return parse_access_endpoint_str(s);
    }
    if v.is_object() {
        if let Ok(ep) = serde_json::from_value::<AccessEndpoint>(v.clone()) {
            return ep.normalized();
        }
    }
    None
}

fn parse_access_endpoints_arg(args: &Value) -> Option<Vec<AccessEndpoint>> {
    let arr = args.get("fallback_access")?.as_array()?;
    let parsed: Vec<AccessEndpoint> = arr.iter().filter_map(parse_access_endpoint_value).collect();
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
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
        "upsert_client" => {
            let client_name = opt_str(args, "client")
                .or_else(|| opt_str(args, "name"))
                .ok_or_else(|| {
                    ToolError::BadArguments("informe `client` para `upsert_client`".into())
                })?
                .to_string();
            let inv_path = inventory_target_path(args, ctx.workspace, &root);
            let existing = read_inventory_file(&inv_path)
                .map_err(ToolError::Failed)?
                .clients
                .into_iter()
                .find(|c| c.name.trim().eq_ignore_ascii_case(&client_name));
            let mut secret_ref = opt_str(args, "secret_ref")
                .map(str::to_string)
                .or_else(|| existing.as_ref().and_then(|c| c.secret_ref.clone()));
            let mut vault_note = String::new();
            if let Some(pw) = opt_str(args, "password") {
                let own = derive_client_secret_ref_name(&client_name);
                let s_name = secret_ref.clone().unwrap_or_else(|| own.clone());
                refuse_foreign_vault_entry(&s_name, &own)?;
                match zerith_core::secrets::set_secret(&s_name, pw) {
                    Ok(()) => {
                        secret_ref = Some(s_name.clone());
                        vault_note = format!(" + senha padrão no cofre (`{s_name}`)");
                    }
                    Err(e) => {
                        vault_note = format!(" (aviso cofre: {e})");
                    }
                }
            }
            let mut snmp_community_ref = opt_str(args, "snmp_community_ref")
                .map(str::to_string)
                .or_else(|| existing.as_ref().and_then(|c| c.snmp_community_ref.clone()));
            if let Some(comm) = opt_str(args, "snmp_community") {
                let own = derive_client_snmp_secret_ref_name(&client_name);
                let s_name = snmp_community_ref.clone().unwrap_or_else(|| own.clone());
                refuse_foreign_vault_entry(&s_name, &own)?;
                match zerith_core::secrets::set_secret(&s_name, comm) {
                    Ok(()) => {
                        snmp_community_ref = Some(s_name.clone());
                        vault_note.push_str(&format!(" + SNMP RO no cofre (`{s_name}`)"));
                    }
                    Err(e) => {
                        vault_note.push_str(&format!(" (aviso SNMP cofre: {e})"));
                    }
                }
            }
            let profile = ClientProfile {
                name: client_name.clone(),
                user: opt_str(args, "user")
                    .map(str::to_string)
                    .or_else(|| existing.as_ref().and_then(|c| c.user.clone())),
                secret_ref,
                snmp_community_ref,
                jump_host: opt_str(args, "jump_host")
                    .map(str::to_string)
                    .or_else(|| existing.as_ref().and_then(|c| c.jump_host.clone())),
                vpn: opt_str(args, "vpn")
                    .map(str::to_string)
                    .or_else(|| existing.as_ref().and_then(|c| c.vpn.clone())),
            };
            upsert_client_profile(&inv_path, profile).map_err(ToolError::Failed)?;
            return Ok(format!(
                "padrão do cliente `{client_name}` salvo em `{}`{vault_note}",
                inv_path.display()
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
            let client = opt_str(args, "client").map(str::to_string);
            let inv_path = inventory_target_path(args, ctx.workspace, &root);
            let existing_dev = read_inventory_file(&inv_path)
                .map_err(ToolError::Failed)?
                .devices
                .into_iter()
                .find(|d| {
                    d.name.trim().eq_ignore_ascii_case(&name)
                        && d.client
                            .as_deref()
                            .unwrap_or("")
                            .trim()
                            .eq_ignore_ascii_case(client.as_deref().unwrap_or("").trim())
                });

            let host_arg = opt_str(args, "host").or_else(|| opt_str(args, "serial_port"));
            let host = host_arg
                .map(str::to_string)
                .or_else(|| existing_dev.as_ref().map(|d| d.host.clone()))
                .unwrap_or_else(|| name.clone());
            let site = opt_str(args, "site")
                .map(str::to_string)
                .or_else(|| existing_dev.as_ref().and_then(|d| d.site.clone()));
            let mut vpn = opt_str(args, "vpn")
                .map(str::to_string)
                .or_else(|| existing_dev.as_ref().and_then(|d| d.vpn.clone()));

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
            let mut secret_ref = opt_str(args, "secret_ref")
                .map(str::to_string)
                .or_else(|| existing_dev.as_ref().and_then(|d| d.secret_ref.clone()));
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
            let mut enable_secret_ref = opt_str(args, "enable_secret_ref")
                .map(str::to_string)
                .or_else(|| {
                    existing_dev
                        .as_ref()
                        .and_then(|d| d.enable_secret_ref.clone())
                });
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
            let serial_port = opt_str(args, "serial_port")
                .map(str::to_string)
                .or_else(|| existing_dev.as_ref().and_then(|d| d.serial_port.clone()));
            let port_arg = args["port"]
                .as_u64()
                .filter(|&p| p > 0)
                .map(|p| p.min(65535) as u16);
            let transport = if let Some(t) = explicit_transport {
                t
            } else if host_arg.is_some() || port_arg.is_some() || existing_dev.is_none() {
                infer_transport(None, &host, serial_port.as_deref(), port_arg)
            } else if let Some(ref ex) = existing_dev {
                ex.transport
            } else {
                DeviceTransport::Ssh
            };
            let default_port = if transport == DeviceTransport::Telnet {
                23
            } else {
                22
            };
            let resolved_port = port_arg
                .or_else(|| {
                    existing_dev
                        .as_ref()
                        .filter(|d| d.transport == transport && d.port > 0)
                        .map(|d| d.port)
                })
                .unwrap_or(default_port);
            let tags_arg: Vec<String> = args
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let tags = if !tags_arg.is_empty() {
                tags_arg
            } else {
                existing_dev
                    .as_ref()
                    .map(|d| d.tags.clone())
                    .unwrap_or_default()
            };

            let mut snmp_community_ref = opt_str(args, "snmp_community_ref")
                .map(str::to_string)
                .or_else(|| {
                    existing_dev
                        .as_ref()
                        .and_then(|d| d.snmp_community_ref.clone())
                });
            if let Some(comm) = opt_str(args, "snmp_community") {
                let own = derive_snmp_secret_ref_name(client.as_deref(), &name);
                let s_name = snmp_community_ref.clone().unwrap_or_else(|| own.clone());
                refuse_foreign_vault_entry(&s_name, &own)?;
                match zerith_core::secrets::set_secret(&s_name, comm) {
                    Ok(()) => {
                        snmp_community_ref = Some(s_name.clone());
                        vault_note.push_str(&format!(" + SNMP RO no cofre (`{s_name}`)"));
                    }
                    Err(e) => {
                        vault_note.push_str(&format!(" (aviso SNMP cofre: {e})"));
                    }
                }
            }
            let existing_clients =
                load_client_profiles(ctx.workspace, Some(&root)).unwrap_or_default();
            let client_has_default_user = client.as_deref().is_some_and(|c| {
                existing_clients.iter().any(|p| {
                    p.name.trim().eq_ignore_ascii_case(c)
                        && p.user.as_deref().is_some_and(|u| !u.trim().is_empty())
                })
            });
            let user = opt_str(args, "user")
                .map(str::to_string)
                .or_else(|| existing_dev.as_ref().map(|d| d.user.clone()))
                .unwrap_or_else(|| {
                    if client_has_default_user {
                        String::new()
                    } else {
                        "admin".into()
                    }
                });

            let explicit_fallbacks = parse_access_endpoints_arg(args);
            let clear_fallbacks = args
                .get("clear_fallbacks")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut fallback_access = if let Some(fbs) = explicit_fallbacks {
                fbs
            } else if clear_fallbacks {
                Vec::new()
            } else {
                existing_dev
                    .as_ref()
                    .map(|d| d.fallback_access.clone())
                    .unwrap_or_default()
            };

            let description = opt_str(args, "description")
                .map(str::to_string)
                .or_else(|| existing_dev.as_ref().and_then(|d| d.description.clone()));
            let explicit_vendor = opt_str(args, "vendor").and_then(Vendor::parse);
            let existing_vendor = existing_dev
                .as_ref()
                .map(|d| d.vendor)
                .filter(|&v| v != Vendor::Generic);
            let resolved_vendor = explicit_vendor
                .filter(|&v| v != Vendor::Generic)
                .or(existing_vendor)
                .or_else(|| infer_vendor_from_metadata(&name, &user, description.as_deref(), &tags))
                .unwrap_or(explicit_vendor.unwrap_or(Vendor::Generic));

            let mut entry = DeviceEntry {
                name: name.clone(),
                client: client.clone(),
                site,
                vpn,
                host,
                port: resolved_port,
                user,
                vendor: resolved_vendor,
                role: opt_str(args, "role")
                    .and_then(DeviceRole::parse)
                    .or_else(|| existing_dev.as_ref().map(|d| d.role))
                    .unwrap_or(DeviceRole::Lab),
                transport,
                serial_port,
                baud_rate: args["baud_rate"]
                    .as_u64()
                    .filter(|&b| b > 0)
                    .map(|b| b as u32)
                    .or_else(|| existing_dev.as_ref().map(|d| d.baud_rate))
                    .unwrap_or(9600),
                secret_ref,
                enable_secret_ref,
                snmp_community_ref,
                identity_file: opt_str(args, "identity_file")
                    .map(str::to_string)
                    .or_else(|| existing_dev.as_ref().and_then(|d| d.identity_file.clone())),
                jump_host: opt_str(args, "jump_host")
                    .map(str::to_string)
                    .or_else(|| existing_dev.as_ref().and_then(|d| d.jump_host.clone())),
                legacy_ssh: args["legacy_ssh"]
                    .as_bool()
                    .or_else(|| existing_dev.as_ref().map(|d| d.legacy_ssh))
                    .unwrap_or(false),
                fallback_access: std::mem::take(&mut fallback_access),
                tags,
                description,
            };

            let mut fb_note = String::new();
            // If primary host/port changed on an existing device without an explicit fallback overwrite,
            // preserve the previous primary endpoint as a fallback so neither IP is lost.
            if let Some(ref old) = existing_dev {
                if args
                    .get("fallback_access")
                    .is_none_or(|v| v.as_array().is_none_or(|a| a.is_empty()))
                    && host_arg.is_some()
                    && old.endpoint_dedup_key() != entry.endpoint_dedup_key()
                    && entry.add_fallback_endpoint(AccessEndpoint {
                        host: old.host.clone(),
                        port: (old.port > 0).then_some(old.port),
                        transport: Some(old.transport),
                        user: (!old.user.trim().is_empty()).then(|| old.user.clone()),
                        jump_host: old.jump_host.clone(),
                        vpn: old.vpn.clone(),
                        legacy_ssh: old.legacy_ssh.then_some(true),
                        label: Some("anterior".into()),
                    })
                {
                    fb_note.push_str(&format!(
                        " + acesso anterior `{}:{}` mantido como fallback",
                        old.host, old.port
                    ));
                }
            }
            if let Some(add_fb_val) = args.get("add_fallback") {
                if let Some(ep) = parse_access_endpoint_value(add_fb_val) {
                    let label = ep.format_compact(entry.transport, entry.port);
                    if entry.add_fallback_endpoint(ep) {
                        fb_note.push_str(&format!(" + fallback `{label}` adicionado"));
                    }
                }
            }
            let qual = entry.display_qualified_name();
            upsert_inventory_device(&inv_path, entry).map_err(ToolError::Failed)?;
            return Ok(format!(
                "dispositivo `{qual}` cadastrado/atualizado automaticamente em `{}`{vault_note}{vpn_note}{fb_note}",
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
    let client_profiles = load_client_profiles(ctx.workspace, Some(&root)).unwrap_or_default();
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
                        .contains(q)
                    || d.fallback_access.iter().any(|fb| {
                        fb.host.to_ascii_lowercase().contains(q)
                            || fb
                                .label
                                .as_deref()
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .contains(q)
                    });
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
    let observed_states = state::load_device_states(&root);
    let mut out = Vec::with_capacity(filtered.len() + client_profiles.len());
    for prof in &client_profiles {
        if let Some(cf) = &client_f {
            if !prof.name.to_ascii_lowercase().contains(cf) {
                continue;
            }
        }
        let mut cmeta = Vec::new();
        if let Some(u) = &prof.user {
            cmeta.push(format!("user={u}"));
        }
        if let Some(j) = &prof.jump_host {
            cmeta.push(format!("jump={j}"));
        }
        if let Some(v) = &prof.vpn {
            cmeta.push(format!("vpn={v}"));
        }
        if prof.secret_ref.is_some() {
            cmeta.push("secret_ref=configurado".into());
        }
        if !cmeta.is_empty() {
            out.push(format!(
                "- [cliente **{}** padrão] ({})",
                prof.name,
                cmeta.join(" · ")
            ));
        }
    }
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
        if !d.fallback_access.is_empty() {
            let fbs: Vec<String> = d
                .fallback_access
                .iter()
                .map(|ep| ep.format_compact(d.transport, d.port))
                .collect();
            meta.push(format!("fallbacks=[{}]", fbs.join(", ")));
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
        if let Some(st) = observed_states.get(&d.composite_key()) {
            if let Some(reach) = st.last_reachable {
                meta.push(format!(
                    "status={}",
                    if reach { "online" } else { "offline" }
                ));
            }
            if let Some(ref hn) = st.observed_hostname {
                if !hn.eq_ignore_ascii_case(&d.name) {
                    meta.push(format!("hostname_real={hn}"));
                }
            }
            if let Some(ref os) = st.detected_os {
                meta.push(format!("os={os}"));
            }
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
                    None if host_is_public_ip(host) => format!(
                        "- **{host}** é um **IP público** e sai direto pela rota padrão da Internet (não precisa de túnel WireGuard, salvo ACL específica no equipamento)."
                    ),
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

/// `Press <RETURN> to get started` (Parks, a Cisco console): nothing is
/// asked until Enter is sent.
fn banner_waits_for_return(text: &str) -> bool {
    let tail = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    tail.contains("press <return> to get started") || tail.contains("press return to get started")
}

pub fn banner_requests_username(text: &str) -> bool {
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

pub fn banner_requests_password(text: &str) -> bool {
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
pub(super) const LOGIN_EXPECT: &str = r"(?im)((user\s*name|username|login|login as|user|password|passphrase[^\n]*)\s*:|press\s+<?return>?\s+to\s+get\s+started|^[^\s#>$%]*\w\S*( ?\([^)\n]*\))?\s?[>#$%]|^\[[^\]\n]+\])\s*\z";

/// The prompt is the user (non-privileged) mode of a vendor with
/// `enable`/`super`: `R1>`, `ZXAN>`, `MA5800-X7>`, `User>`; Huawei VRP
/// `<HW>`.
pub(super) fn in_user_mode(vendor: Vendor, prompt: &str) -> bool {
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

struct ConnectAttempt {
    dev: DeviceEntry,
    id: String,
    alive: bool,
    logged_in: bool,
    banner: String,
    vpn_status_note: String,
    device_note: String,
    state_label: &'static str,
    snmp_hint: &'static str,
}

struct ConnectPasswords {
    password: Option<String>,
    enable_password: Option<String>,
    secrets: Vec<String>,
    direct_password: Option<String>,
    direct_enable: Option<String>,
}

struct ConnectEnv<'a> {
    root: &'a Path,
    vpn_profiles: &'a [WireGuardProfile],
    /// Asked of the system only for a device that names a VPN: listing the
    /// tunnels starts PowerShell on Windows, 2 s that every `net_connect`
    /// paid, VPN or not.
    active_tunnels: &'a std::cell::OnceCell<Vec<SystemTunnel>>,
    client_profiles: &'a [ClientProfile],
}

fn resolve_connect_passwords(
    args: &Value,
    dev: &DeviceEntry,
    client_profiles: &[ClientProfile],
) -> Result<ConnectPasswords> {
    let mut secrets = Vec::new();
    let direct_password = opt_str(args, "password").map(str::to_string);
    let client_secret_ref = dev
        .client
        .as_deref()
        .and_then(|c| {
            client_profiles
                .iter()
                .find(|p| p.name.trim().eq_ignore_ascii_case(c))
        })
        .and_then(|p| p.secret_ref.clone())
        .filter(|s| !s.trim().is_empty());
    let password = if let Some(ref direct_pw) = direct_password {
        zerith_core::secrets::remember_known(direct_pw);
        secrets.push(direct_pw.clone());
        Some(direct_pw.clone())
    } else if let Some(secret_name) = dev.secret_ref.as_deref() {
        match zerith_core::secrets::get_secret(secret_name) {
            Ok(val) => {
                secrets.push(val.clone());
                Some(val)
            }
            Err(dev_err) => {
                if let Some(ref fallback) = client_secret_ref {
                    let val = zerith_core::secrets::get_secret(fallback).map_err(|e| {
                        ToolError::Failed(format!(
                            "segredo `{secret_name}` nem padrão do cliente `{fallback}` encontrados no cofre ({e})"
                        ))
                    })?;
                    secrets.push(val.clone());
                    Some(val)
                } else {
                    return Err(ToolError::Failed(format!(
                        "segredo `{secret_name}` não encontrado no cofre ({dev_err}); peça: zerith secret set {secret_name}"
                    )));
                }
            }
        }
    } else if let Some(ref fallback) = client_secret_ref {
        let val = zerith_core::secrets::get_secret(fallback).map_err(|e| {
            ToolError::Failed(format!(
                "segredo padrão do cliente `{fallback}` não encontrado no cofre ({e}); peça: zerith secret set {fallback}"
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

    Ok(ConnectPasswords {
        password,
        enable_password,
        secrets,
        direct_password,
        direct_enable,
    })
}

pub fn parse_jump_host_target(jump: &str) -> (Option<String>, String, Option<u16>) {
    let raw = jump.trim();
    let (user, rest) = match raw.split_once('@') {
        Some((u, r)) if !u.trim().is_empty() => (Some(u.trim().to_string()), r.trim()),
        _ => (None, raw),
    };
    if let Some(after_open) = rest.strip_prefix('[') {
        if let Some((addr, tail)) = after_open.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.trim().parse::<u16>().ok());
            return (user, addr.trim().to_string(), port);
        }
    }
    if rest.matches(':').count() == 1 {
        if let Some((host, p)) = rest.split_once(':') {
            if let Ok(port) = p.trim().parse::<u16>() {
                return (user, host.trim().to_string(), Some(port));
            }
        }
    }
    (user, rest.to_string(), None)
}

pub fn resolve_jump_password(
    dev: &DeviceEntry,
    root: &Path,
    client_profiles: &[ClientProfile],
    workspace: &Path,
) -> Option<String> {
    let jump = dev.jump_host.as_deref()?.trim();
    if jump.is_empty() {
        return None;
    }
    let (j_user, j_host, j_port) = parse_jump_host_target(jump);
    if j_host.is_empty() {
        return None;
    }
    let inventory = load_inventory(workspace, Some(root)).ok()?;
    let matches_endpoint = |d: &DeviceEntry| {
        d.host.eq_ignore_ascii_case(&j_host)
            || d.name.eq_ignore_ascii_case(&j_host)
            || d.fallback_access
                .iter()
                .any(|fb| fb.host.eq_ignore_ascii_case(&j_host))
    };
    let jump_dev = inventory
        .into_iter()
        .filter(|d| matches_endpoint(d))
        .max_by_key(|d| {
            let same_client = match (&dev.client, &d.client) {
                (Some(a), Some(b)) => a.trim().eq_ignore_ascii_case(b.trim()),
                _ => false,
            };
            let exact_host = d.host.eq_ignore_ascii_case(&j_host);
            let same_port = j_port.is_none_or(|p| d.port == p);
            let same_user = j_user
                .as_deref()
                .is_none_or(|u| d.user.trim().eq_ignore_ascii_case(u));
            (same_client, exact_host, same_port, same_user)
        })?;
    let secret_name = jump_dev
        .secret_ref
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            jump_dev
                .client
                .as_deref()
                .and_then(|c| {
                    client_profiles
                        .iter()
                        .find(|p| p.name.trim().eq_ignore_ascii_case(c))
                })
                .and_then(|p| p.secret_ref.clone())
                .filter(|s| !s.trim().is_empty())
        })?;
    zerith_core::secrets::get_secret(&secret_name).ok()
}

pub(super) fn choose_password_for_prompt<'a>(
    prompt_tail: &str,
    dev_host: &str,
    jump_host: Option<&str>,
    jump_pw: Option<&'a str>,
    target_pw: Option<&'a str>,
    used_jump: &mut bool,
    used_target: &mut bool,
) -> Option<&'a str> {
    let last = prompt_tail
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let dev_l = dev_host.trim().to_ascii_lowercase();
    let mentions_target = !dev_l.is_empty() && last.contains(&dev_l);
    let j_l = jump_host
        .map(|j| parse_jump_host_target(j).1.to_ascii_lowercase())
        .unwrap_or_default();
    let mentions_jump = !j_l.is_empty() && last.contains(&j_l);

    if jump_host.is_some() {
        if mentions_target && !mentions_jump {
            if *used_target {
                return None;
            }
            *used_target = true;
            return target_pw;
        }
        if mentions_jump && !mentions_target {
            if *used_jump {
                return None;
            }
            *used_jump = true;
            return jump_pw.or(target_pw);
        }
        if !*used_jump {
            *used_jump = true;
            return jump_pw.or(target_pw);
        }
        if !*used_target {
            *used_target = true;
            return target_pw;
        }
        None
    } else {
        if *used_target {
            return None;
        }
        *used_target = true;
        target_pw
    }
}

fn connect_single_candidate(
    mut dev: DeviceEntry,
    is_primary: bool,
    args: &Value,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
    env: &ConnectEnv<'_>,
) -> Result<ConnectAttempt> {
    let auto_vpn = args["auto_vpn"].as_bool().unwrap_or(true);
    let mut vpn_status_note = String::new();
    if auto_vpn {
        if let Some(vpn_name) = dev.vpn.as_deref().filter(|s| !s.trim().is_empty()) {
            let (needs_vpn, skip_note) = endpoint_needs_vpn(
                &dev,
                env.vpn_profiles,
                env.active_tunnels.get_or_init(system_wireguard_tunnels),
            );
            if needs_vpn {
                let msg = ensure_exclusive_wireguard_vpn(vpn_name, ctx.workspace, env.root)
                    .map_err(ToolError::Failed)?;
                vpn_status_note = format!("[VPN: {msg}]\n");
            } else if let Some(why) = skip_note {
                vpn_status_note = format!("[VPN: {why}]\n");
            }
        }
    }

    let ConnectPasswords {
        password,
        enable_password,
        mut secrets,
        direct_password,
        direct_enable,
    } = resolve_connect_passwords(args, &dev, env.client_profiles)?;
    let jump_password = resolve_jump_password(&dev, env.root, env.client_profiles, ctx.workspace);
    if let Some(ref jpw) = jump_password {
        secrets.push(jpw.clone());
    }

    let secs = args["timeout_secs"].as_u64().unwrap_or(25).clamp(5, 120);
    let forwarded = telnet_through_password_jump(
        &dev,
        jump_password.as_deref(),
        Duration::from_secs(secs.min(20)),
    )?;
    let cmd = match &forwarded {
        Some(local) => local.clone(),
        None => build_connect_command(&dev).map_err(ToolError::BadArguments)?,
    };
    let disable_paging = args["disable_paging"].as_bool().unwrap_or(true);
    let re = Regex::new(LOGIN_EXPECT).ok();
    let open_timeout = if dev.transport == DeviceTransport::Serial {
        Duration::from_secs(secs.min(3))
    } else {
        Duration::from_secs(secs)
    };

    let open = |cmd: &str, d: &DeviceEntry, sec: Vec<String>| -> Result<(String, String, bool)> {
        let spec = OpenSpec {
            command: cmd,
            cwd: ctx.workspace,
            expect: re.as_ref(),
            timeout_dur: open_timeout,
            auto_page: true,
            secrets: sec,
            vendor: Some(d.vendor.as_str().into()),
            device: Some(d.display_qualified_name()),
            host: Some(d.serial_port.clone().unwrap_or_else(|| d.host.clone())),
            role: Some(d.role.as_str().into()),
            client: d.client.clone(),
            vpn: d.vpn.clone(),
            transport: Some(d.transport.as_str().into()),
            login_key: Some(login_key(d)),
            ephemeral: false,
        };
        if d.transport == DeviceTransport::Ssh && !d.legacy_ssh {
            let eff_port = if d.port == 0 { 22 } else { d.port };
            let id_file = d
                .identity_file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from);
            let target_hop = ssh_native::SshHop {
                host: d.host.trim().to_string(),
                port: eff_port,
                user: login_user(d, d.user.trim()),
                password: password.clone(),
                identity_file: id_file,
            };
            match ssh_native::open_interactive_shell(
                d.jump_host.as_deref(),
                jump_password.clone(),
                d.user.trim(),
                target_hop,
                open_timeout.min(Duration::from_secs(15)),
            ) {
                Ok(native) => return terminal::open_native_ssh(spec, native, exec),
                Err(ssh_native::SshOpenError::FallbackToOsSsh(_)) => {}
                Err(e) => return Err(ToolError::Failed(e.to_string())),
            }
        }
        terminal::open_with_meta(spec, exec)
    };
    let (mut id, mut banner, mut alive) = open(&cmd, &dev, secrets.clone())?;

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
            "[legacy ssh: {} offers only old algorithms (ssh-rsa/sha1); reconnected with legacy_ssh]\n",
            dev.host
        ));
        if is_primary {
            if let Some(saved) = keep_in_inventory(env.root, &dev) {
                device_note.push_str(&saved);
            }
        }
    }

    if let Some((seen, note)) = swapped_device(&dev, &banner) {
        dev.vendor = seen;
        if dev.transport != DeviceTransport::Serial {
            let _ = terminal::close_terminal(&id);
            let fixed = match &forwarded {
                Some(local) => local.clone(),
                None => build_connect_command(&dev).map_err(ToolError::BadArguments)?,
            };
            (id, banner, alive) = open(&fixed, &dev, secrets.clone())?;
        }
        device_note.push_str(&note);
        device_note.push('\n');
        if is_primary {
            if let Some(saved) = keep_in_inventory(env.root, &dev) {
                device_note.push_str(&saved);
            }
        }
    }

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

    if alive && banner_waits_for_return(&banner) {
        let (after_enter, enter_alive) = terminal::send_session_command(
            "net_connect",
            &id,
            Some(""),
            None,
            true,
            re.as_ref(),
            Duration::from_secs(secs),
            true,
            exec,
        )?;
        alive = enter_alive;
        if !after_enter.is_empty() {
            banner.push('\n');
            banner.push_str(&after_enter);
        }
    }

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

    // Through a forward, every question is the device's: the bastion's
    // password must never be typed into it.
    let prompt_jump = dev.jump_host.as_deref().filter(|_| forwarded.is_none());
    let max_pw_prompts = if prompt_jump.is_some() { 2 } else { 1 };
    let mut used_jump_pw = false;
    let mut used_target_pw = false;
    for step in 0..max_pw_prompts {
        if !alive || !banner_requests_password(&banner) {
            break;
        }
        let Some(pw) = choose_password_for_prompt(
            &banner,
            &dev.host,
            prompt_jump,
            jump_password.as_deref().filter(|_| forwarded.is_none()),
            password.as_deref(),
            &mut used_jump_pw,
            &mut used_target_pw,
        ) else {
            break;
        };
        let pw_expect = if prompt_jump.is_some() && step == 0 && !used_target_pw {
            re.as_ref()
        } else {
            None
        };
        let (after_pw, pw_alive) = terminal::send_session_command(
            "net_connect",
            &id,
            None,
            Some(pw.to_string()),
            true,
            pw_expect,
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
    let mut prompt = None;
    if logged_in && dev.vendor.profile().end_marker.is_none() {
        prompt = terminal::learn_prompt(&id, exec)?;
        if let Some(p) = &prompt {
            banner.push_str(&format!("\n[session prompt: {p}]"));
        }
    }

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

    let remember = args["remember"]
        .as_bool()
        .unwrap_or_else(|| opt_str(args, "device").is_none() && dev.client.is_some());
    if alive && is_primary && remember {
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
        let inv_path = env.root.join("inventory.toml");
        if upsert_inventory_device(&inv_path, dev.clone()).is_ok() {
            banner.push_str(&format!(
                "\n[inventário: `{}` salvo automaticamente em {}]",
                dev.display_qualified_name(),
                inv_path.display()
            ));
        }
    }

    if alive && (direct_password.is_none() || dev.secret_ref.is_some()) {
        let mut again = args.clone();
        if let Some(o) = again.as_object_mut() {
            o.remove("password");
            o.insert("remember".into(), Value::Bool(false));
            if direct_password.is_some() {
                o.insert("secret_ref".into(), json!(dev.secret_ref));
            }
            o.remove("enable_password");
            if let Some(r) = &dev.enable_secret_ref {
                o.insert("enable_secret_ref".into(), json!(r));
            }
            if dev.transport != DeviceTransport::Serial {
                o.insert("host".into(), json!(dev.host));
                o.insert("port".into(), json!(dev.port));
                o.insert("transport".into(), json!(dev.transport.as_str()));
                if let Some(ref j) = dev.jump_host {
                    o.insert("jump_host".into(), json!(j));
                }
            }
        }
        terminal::remember_reopen(&id, again);
    }

    if let Some(note) = host_key_changed_note(&banner, &dev.host, dev.port) {
        banner.push('\n');
        banner.push_str(&note);
    }
    if !logged_in && !alive && dev.transport != DeviceTransport::Serial {
        if let Some(note) = reach_note(&dev) {
            banner.push('\n');
            banner.push_str(&note);
        }
    }

    let state_label = match (alive, logged_in) {
        (true, _) => "conectado",
        (false, true) => "conectou e a sessão caiu",
        (false, false) => "NÃO conectou",
    };
    let snmp_hint = if alive && logged_in && dev.snmp_community_ref.is_none() {
        "\n[SNMP: se ainda não houver comunidade RO configurada, verifique primeiro as existentes para reaproveitar via net_inventory(snmp_community) ou ofereça criar comunidade RO 'zerith*72' com aprovação]"
    } else {
        ""
    };

    Ok(ConnectAttempt {
        dev,
        id,
        alive,
        logged_in,
        banner,
        vpn_status_note,
        device_note,
        state_label,
        snmp_hint,
    })
}

fn net_connect(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let resolved = resolve_connect_target(args, ctx)?;
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let new_session = args["new_session"].as_bool().unwrap_or(false);

    let mut candidates: Vec<(Option<String>, DeviceEntry)> = Vec::new();
    let mut seen_keys = Vec::new();
    let mut push_cand = |lbl: Option<String>, entry: DeviceEntry| {
        let key = entry.endpoint_dedup_key();
        if !seen_keys.contains(&key) {
            seen_keys.push(key);
            candidates.push((lbl, entry));
        }
    };

    if resolved.explicit_endpoint_override {
        push_cand(None, resolved.dev.clone());
        if let Some(ref orig) = resolved.original_inventory {
            for (lbl, fb) in orig.access_candidates() {
                let tag = lbl.unwrap_or_else(|| format!("principal ({}:{})", fb.host, fb.port));
                push_cand(Some(tag), fb);
            }
        }
    } else {
        for (lbl, cand) in resolved.dev.access_candidates() {
            push_cand(lbl, cand);
        }
    }

    // Reuse an already-open live session on any matching candidate first.
    if !new_session {
        for (fb_label, cand) in &candidates {
            if let Some((id, out)) = terminal::live_device_session(&login_key(cand), exec) {
                let fb_note = fb_label
                    .as_ref()
                    .map(|l| format!("[fallback ativo: {l}]\n"))
                    .unwrap_or_default();
                return Ok(format!(
                    "{fb_note}{id} conectado {}\n[reused live session {id}, no new login: the CLI is in the \
                     mode it was left in (see the prompt); new_session=true logs in again]\n{out}",
                    connect_summary(cand)
                ));
            }
        }
    }

    let client_profiles = load_client_profiles(ctx.workspace, Some(&root)).unwrap_or_default();
    let vpn_profiles = list_wireguard_profiles(ctx.workspace, Some(&root));
    let active_tunnels = std::cell::OnceCell::new();
    let connect_env = ConnectEnv {
        root: &root,
        vpn_profiles: &vpn_profiles,
        active_tunnels: &active_tunnels,
        client_profiles: &client_profiles,
    };
    let total = candidates.len();
    let mut failed_notes: Vec<String> = Vec::new();
    let mut last_attempt: Option<ConnectAttempt> = None;

    for (idx, (fb_label, cand)) in candidates.into_iter().enumerate() {
        let is_primary = !resolved.explicit_endpoint_override && idx == 0;
        let addr_label = format!("{}:{}", cand.host, cand.port);
        match connect_single_candidate(cand, is_primary, args, ctx, exec, &connect_env) {
            Ok(mut attempt) => {
                // Keep live interactive prompts (e.g. Password: with no vault entry) intact
                if attempt.alive {
                    let obs_hostname =
                        state::extract_hostname_from_output(&attempt.banner, attempt.dev.vendor);
                    let obs_os = state::extract_os_from_output(&attempt.banner, None);
                    state::record_device_observation(
                        &root,
                        &attempt.dev.composite_key(),
                        state::DeviceObservation {
                            observed_hostname: obs_hostname,
                            detected_os: obs_os,
                            last_reachable: Some(attempt.alive && attempt.logged_in),
                            last_rtt_ms: None,
                            last_detail: Some(format!("net_connect ({})", attempt.state_label)),
                        },
                    );

                    // Auto-learn working alternate host/port into `fallback_access`
                    if attempt.logged_in && resolved.from_inventory {
                        if let Some(ref orig) = resolved.original_inventory {
                            if attempt.dev.endpoint_dedup_key() != orig.endpoint_dedup_key() {
                                if let Some(saved) =
                                    save_fallback_in_inventory(&root, orig, &attempt.dev)
                                {
                                    attempt.device_note.push_str(&saved);
                                }
                            }
                        }
                    }

                    let fb_banner = if idx > 0 {
                        let via = fb_label.unwrap_or(addr_label);
                        format!(
                            "[fallback: conectado via {via} após falha em: {}]\n",
                            failed_notes.join("; ")
                        )
                    } else {
                        String::new()
                    };

                    return Ok(format!(
                        "{}{}{}{} {} {}{}{}\n{}",
                        attempt.vpn_status_note,
                        fb_banner,
                        attempt.device_note,
                        attempt.id,
                        attempt.state_label,
                        connect_summary(&attempt.dev),
                        if attempt.alive {
                            ""
                        } else {
                            " — sessão encerrou"
                        },
                        attempt.snmp_hint,
                        attempt.banner
                    ));
                }

                // Dead session: if another fallback candidate exists, clean up & try next
                let snippet = attempt
                    .banner
                    .lines()
                    .find(|l| {
                        let t = l.trim();
                        !t.is_empty() && !t.starts_with("[external content")
                    })
                    .map(|s| s.trim().chars().take(80).collect::<String>())
                    .unwrap_or_else(|| attempt.state_label.to_string());
                failed_notes.push(format!("{addr_label} ({snippet})"));

                let is_last = idx + 1 == total;
                if !is_last {
                    let _ = terminal::close_terminal(&attempt.id);
                    continue;
                }
                last_attempt = Some(attempt);
            }
            Err(err) => {
                let is_last = idx + 1 == total;
                if !is_last {
                    failed_notes.push(format!("{addr_label} ({err})"));
                    continue;
                }
                if failed_notes.is_empty() {
                    return Err(err);
                }
                return Err(ToolError::Failed(format!(
                    "{err} [fallbacks tentados sem sucesso: {}]",
                    failed_notes.join("; ")
                )));
            }
        }
    }

    let attempt = last_attempt.ok_or_else(|| {
        ToolError::Failed("nenhum endpoint de acesso disponível para este dispositivo".into())
    })?;
    let obs_hostname = state::extract_hostname_from_output(&attempt.banner, attempt.dev.vendor);
    let obs_os = state::extract_os_from_output(&attempt.banner, None);
    state::record_device_observation(
        &root,
        &attempt.dev.composite_key(),
        state::DeviceObservation {
            observed_hostname: obs_hostname,
            detected_os: obs_os,
            last_reachable: Some(false),
            last_rtt_ms: None,
            last_detail: Some(format!("net_connect ({})", attempt.state_label)),
        },
    );
    let fb_fail = if failed_notes.len() > 1 {
        format!(
            "[fallback: tentados {} acessos sem sucesso: {}]\n",
            failed_notes.len(),
            failed_notes.join("; ")
        )
    } else {
        String::new()
    };
    Ok(format!(
        "{}{}{}{} {} {} — sessão encerrou{}\n{}",
        attempt.vpn_status_note,
        fb_fail,
        attempt.device_note,
        attempt.id,
        attempt.state_label,
        connect_summary(&attempt.dev),
        attempt.snmp_hint,
        attempt.banner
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

/// Appends a newly discovered working access path to `fallback_access` in
/// `inventory.toml` without overwriting the device's original primary IP or `name`.
fn save_fallback_in_inventory(
    root: &Path,
    orig_primary: &DeviceEntry,
    working: &DeviceEntry,
) -> Option<String> {
    let path = root.join("inventory.toml");
    let raw = std::fs::read_to_string(&path).ok()?;
    let known = parse_inventory(&raw).ok()?;
    let mut stored = known
        .into_iter()
        .find(|d| d.composite_key() == orig_primary.composite_key())?;
    let ep = AccessEndpoint {
        host: working.host.clone(),
        port: (working.port > 0).then_some(working.port),
        transport: (working.transport != stored.transport).then_some(working.transport),
        user: (!working.user.trim().is_empty() && working.user != stored.user)
            .then(|| working.user.clone()),
        jump_host: working.jump_host.clone(),
        vpn: working.vpn.clone(),
        legacy_ssh: working.legacy_ssh.then_some(true),
        label: Some("auto-aprendido".into()),
    };
    if !stored.add_fallback_endpoint(ep) {
        return None;
    }
    upsert_inventory_device(&path, stored).ok().map(|_| {
        format!(
            "[inventário: acesso alternativo `{}:{}` salvo como fallback em `{}`]\n",
            working.host,
            working.port,
            orig_primary.display_qualified_name()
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
    learned_root().join("refused-commands.json")
}

/// The data root; the unit tests, whose devices are made up, get their own.
fn learned_root() -> std::path::PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("zerith-test-{}", std::process::id()));
    }
    zerith_core::Paths::resolve().root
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
    for (scope, cmds) in saved
        .into_iter()
        .filter(|(s, _)| s.starts_with("vendor:") && s != "vendor:generic")
    {
        let slot = map.entry(scope).or_default();
        // Older versions noted the `?` itself as refused.
        for (cmd, why) in cmds.into_iter().filter(|(c, _)| !cli_help::is_help(c)) {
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
/// that vendor, else its own. `generic` is not a vendor: what one unknown
/// box refuses says nothing about the next.
fn refused_scope(id: &str) -> String {
    terminal::terminal_meta(id)
        .and_then(|(v, _, _)| v)
        .filter(|v| v != Vendor::Generic.as_str())
        .map(|v| format!("vendor:{v}"))
        .unwrap_or_else(|| format!("session:{id}"))
}

/// A device took `cmd`: what was noted against it is no longer true.
pub(crate) fn forget_refused(id: &str, cmd: &str) {
    let Ok(mut guard) = REFUSED.lock() else {
        return;
    };
    let Some(map) = guard.as_mut() else {
        return;
    };
    let scope = refused_scope(id);
    let gone = map
        .get_mut(&scope)
        .is_some_and(|m| m.remove(&refused_key(cmd)).is_some());
    if gone && scope.starts_with("vendor:") {
        refused_save(map);
    }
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

/// Reads the answer to `cmd`: what it teaches is kept, and a refusal comes
/// back with what to try. Gives the refusal, if it is one, and the note.
pub(crate) fn heed(
    id: &str,
    vendor: Vendor,
    cmd: &str,
    out: &str,
    alive: bool,
) -> (Option<&'static str>, String) {
    let refused = has_cli_error(out);
    if cli_help::is_help(cmd) && !cli_help::is_shell(vendor) {
        cli_help::learn(id, cmd, out);
        // The Enter after the `?` ran an unfinished command: that is not one.
        return (refused.filter(|w| !w.contains("incompleto")), String::new());
    }
    let Some(why) = refused else {
        // Still running or out of step is not an answer yet.
        if alive
            && !out.contains(terminal::STILL_RUNNING_NOTE)
            && !out.contains(terminal::UNSYNCED_NOTE)
        {
            forget_refused(id, cmd);
            cli_known::accepted(id, vendor, cmd, out);
        }
        return (None, String::new());
    };
    let mut note = String::new();
    if let Some(before) = refused_before(id, cmd) {
        note.push_str(&format!(
            "[repetido: um equipamento deste fabricante já recusou este comando ({before}); \
             consulte a skill do fabricante ou troque o comando em vez de reenviar]\n"
        ));
    }
    note.push_str(&cli_help::hint(id, vendor, cmd));
    remember_refused(id, cmd, why);
    cli_known::refused(id, vendor, cmd, why);
    (refused, note)
}

fn terminal_batch(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    match opt_str(args, "until") {
        Some(pattern) => until::wait(pattern, args, ctx, exec),
        None => Ok(run_batch(args, ctx, exec)?.text),
    }
}

struct Batch {
    /// What the model reads.
    text: String,
    /// What the commands printed, without echoes and notes.
    output: String,
    /// Something went wrong: do not send these commands again.
    broken: bool,
}

fn run_batch(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<Batch> {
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
    let guard = guarded::before(id, vendor, &cmds, exec);

    let mut sections = Vec::with_capacity(cmds.len());
    let (mut printed, mut broken) = (String::new(), false);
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
            broken = true;
            break;
        }
        let (sent, adjusted) = match prepare_network_command(vendor, cmd) {
            Ok(p) => p,
            Err(why) => {
                sections.push(format!("### {cmd}\n[não enviado pelo Zerith: {why}]"));
                broken = true;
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
        let (refused, heeded) = heed(id, vendor, &sent, &out, alive);
        note.push_str(&heeded);
        printed.push_str(&until::without_echo(&out, &sent));
        printed.push('\n');
        broken |= refused.is_some()
            || !alive
            || out.contains("não enviado pelo Zerith")
            || out.contains(terminal::STILL_RUNNING_NOTE)
            || out.contains(terminal::UNSYNCED_NOTE);
        // The template is picked by what the model typed: RouterOS's
        // `without-paging` lands after `print` and would miss the index row.
        let shown = if parse {
            crate::textfsm::render(vendor.as_str(), cmd, &out)
        } else {
            out.clone()
        };
        sections.push(format!("### {sent}\n{note}{shown}"));
        if !alive {
            sections.push(if interruptible(vendor, &sent) {
                "[sessão encerrou durante o lote]".into()
            } else {
                "[sessão encerrou durante o lote; não reenvie às cegas: reconecte e leia o \
                 estado antes]"
                    .to_string()
            });
            break;
        }
        if out.contains(terminal::STILL_RUNNING_NOTE) {
            sections.push(format!(
                "[lote interrompido no comando {}/{}: ele ainda está em execução]",
                idx + 1,
                cmds.len()
            ));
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
    if let Some(told) = guard.and_then(|g| g.after(id, &cmds, exec)) {
        sections.push(told);
    }
    Ok(Batch {
        text: format!("{}{}", reopened.unwrap_or_default(), sections.join("\n\n")),
        output: printed,
        broken,
    })
}

mod cli_help;
mod cli_known;
pub use cli_known::writes_device_commands;
mod config_mode;
mod diff;
pub mod dns;
pub(crate) mod gather;
mod guarded;
pub mod impact;
pub mod intel;
pub mod live;
mod path;
pub mod pcap;
mod probe;
mod remote_project;
#[cfg(test)]
mod sim;
pub mod ssh_native;
pub mod state;
mod tcp_health;
#[cfg(test)]
mod tests;
mod until;
#[cfg(windows)]
mod win_tunnels;

pub use diff::{compute_hierarchical_net_diff, sanitize_config_line_on_demand};
use diff::{load_config_input, net_diff};
pub use live::{
    backup_device_now, collect_device_live_summary, collect_device_logs, collect_device_neighbors,
    collect_device_pppoe, collect_device_traceroute, collect_fleet_device_snapshot,
    device_backup_dir, diff_device_against_last_backup, heuristic_analyze_logs,
    DeviceBackupDiffResult, DeviceBackupResult, DeviceLiveSummary, DeviceLogsResult,
    DeviceNeighborsResult, DevicePppoeResult, DeviceTracerouteResult, FleetDeviceSnapshot,
    LiveAlert, LiveBgpPeer, LiveBgpSummary, LiveInterface, LiveInternetCheck, LiveNeighbor,
    LiveOptic, LiveSnmpStatus, LiveSystemInfo, LiveUplink, TracerouteHop,
    DEFAULT_ZERITH_SNMP_RO_COMMUNITY,
};
pub use path::{
    binary_search_mtu, build_scp_args, compute_rtt_jitter_stats, discover_local_serial_ports,
    parse_ping_output, AskPassScript, RttStats,
};
use path::{net_path, net_transfer, net_tunnel, serial_ports};
pub use probe::{
    expand_subnet_or_range, fingerprint_probed_host, probe_hosts_tcp, probe_hosts_tcp_with_cancel,
    sanitize_path_component,
};
use probe::{net_backup, net_broadcast, net_probe};
pub use state::{
    evaluate_client_vpn_status, extract_hostname_from_output, extract_os_from_output,
    load_device_states, record_device_observation, record_device_observations_batch,
    ClientVpnStatus, DeviceObservation, DeviceObservedState,
};
