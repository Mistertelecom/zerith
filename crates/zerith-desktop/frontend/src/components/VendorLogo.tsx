// Vendor SVG marks (sources and licences in ../assets/vendors/).
// Automatically maps device vendor IDs and metadata hints to the crisp vector brand logo.

const VENDOR_SVGS = import.meta.glob("../assets/vendors/*.svg", {
  eager: true,
  query: "?raw",
  import: "default",
}) as Record<string, string>;

const SVG_BY_BRAND: Record<string, string> = {};
for (const [path, svg] of Object.entries(VENDOR_SVGS)) {
  const slug = path.split("/").pop()?.replace(/\.svg$/, "");
  if (slug) {
    SVG_BY_BRAND[slug] = svg;
  }
}

export type VendorBrand =
  | "mikrotik"
  | "huawei"
  | "cisco"
  | "ubiquiti"
  | "proxmox"
  | "fortinet"
  | "juniper"
  | "zte"
  | "fiberhome"
  | "parks"
  | "vsol"
  | "datacom"
  | "arista"
  | "vyos"
  | "linux";

export interface VendorHints {
  name?: string | null;
  user?: string | null;
  detected_os?: string | null;
  observed_hostname?: string | null;
  description?: string | null;
  tags?: string[] | null;
}

const HARDWARE_BRANDS: readonly VendorBrand[] = [
  "mikrotik",
  "huawei",
  "cisco",
  "ubiquiti",
  "proxmox",
  "fortinet",
  "juniper",
  "zte",
  "fiberhome",
  "parks",
  "vsol",
  "datacom",
  "arista",
  "vyos",
];

function buildTokens(hay: string): Set<string> {
  return new Set(hay.split(/[^a-z0-9]+/).filter(Boolean));
}

function hasPrefixDigits(tokens: Set<string>, prefix: string, minDigits: number): boolean {
  for (const t of tokens) {
    if (!t.startsWith(prefix)) continue;
    const rest = t.slice(prefix.length);
    if (rest.length >= minDigits && /^\d+$/.test(rest)) return true;
  }
  return false;
}

/** Infers the canonical Zerith `vendor` dropdown ID (`huawei_vrp`, `mikrotik_router_os`, etc.)
 *  from user-entered metadata when adding or importing a device. */
export function inferVendorId(hints: VendorHints): string | null {
  const hay = [
    hints.name,
    hints.detected_os,
    hints.observed_hostname,
    hints.description,
    ...(hints.tags ?? []),
  ]
    .filter(Boolean)
    .join(" ")
    .toLowerCase();
  const tokens = buildTokens(hay);
  const u = (hints.user ?? "").trim().toLowerCase();

  if (
    hay.includes("mikrotik") ||
    hay.includes("routeros") ||
    hay.includes("mikrotrick") ||
    tokens.has("mk") ||
    hasPrefixDigits(tokens, "rb", 3) ||
    hasPrefixDigits(tokens, "ccr", 3) ||
    hasPrefixDigits(tokens, "crs", 3)
  ) {
    return "mikrotik_router_os";
  }

  if (
    hay.includes("huawei") ||
    tokens.has("vrp") ||
    tokens.has("ne20") ||
    tokens.has("ne40") ||
    tokens.has("ne8000") ||
    hay.includes("ma58") ||
    hay.includes("ma56")
  ) {
    if (tokens.has("olt") || hay.includes("ma58") || hay.includes("ma56")) {
      return "huawei_olt";
    }
    return "huawei_vrp";
  }

  if (
    hay.includes("cisco") ||
    tokens.has("catalyst") ||
    tokens.has("nexus") ||
    hay.includes("nx-os") ||
    tokens.has("nxos") ||
    hay.includes("ios-xe") ||
    hay.includes("ios-xr") ||
    hasPrefixDigits(tokens, "asr", 3) ||
    tokens.has("n5k") ||
    tokens.has("n9k")
  ) {
    if (
      hay.includes("nx-os") ||
      tokens.has("nxos") ||
      tokens.has("nexus") ||
      tokens.has("n5k") ||
      tokens.has("n9k")
    ) {
      return "cisco_nxos";
    }
    if (hay.includes("ios-xr") || hay.includes("ios xr") || hay.includes("asr9")) {
      return "cisco_xr";
    }
    if (
      hay.includes("ios-xe") ||
      hay.includes("ios xe") ||
      hay.includes("asr1") ||
      hay.includes("isr4")
    ) {
      return "cisco_iosxe";
    }
    return "cisco_ios";
  }

  if (
    hay.includes("ubiquiti") ||
    hay.includes("unifi") ||
    hay.includes("airos") ||
    hay.includes("airmax") ||
    tokens.has("ubnt") ||
    u === "ubnt"
  ) {
    return hay.includes("unifi") ? "ubiquiti_unifi" : "ubiquiti_airos";
  }

  if (hay.includes("proxmox") || tokens.has("pve")) return "proxmox";
  if (hay.includes("fortinet") || hay.includes("fortigate") || hay.includes("fortios")) {
    return "fortinet_forti_os";
  }
  if (hay.includes("juniper") || tokens.has("junos")) return "juniper_junos";
  if (hay.includes("datacom")) return tokens.has("dmos") ? "datacom_dmos" : "datacom";
  if (hay.includes("fiberhome") || hay.includes("an5516")) return "fiberhome_olt";
  if (tokens.has("parks")) return "parks_olt";
  if (tokens.has("zte") || tokens.has("c300") || tokens.has("c320") || tokens.has("c600")) {
    return "zte_olt";
  }
  if (tokens.has("vsol") || hay.includes("v-sol")) return "vsol_olt";
  if (tokens.has("vyos")) return "vyos";
  if (tokens.has("arista")) return "arista_eos";
  if (
    tokens.has("linux") ||
    tokens.has("ubuntu") ||
    tokens.has("debian") ||
    tokens.has("centos") ||
    tokens.has("rocky") ||
    tokens.has("alma")
  ) {
    return "linux";
  }

  return null;
}

function vendorIdToBrand(vendor: string): VendorBrand | null {
  switch (vendor) {
    case "mikrotik_router_os":
      return "mikrotik";
    case "huawei_vrp":
    case "huawei_olt":
      return "huawei";
    case "cisco_ios":
    case "cisco_iosxe":
    case "cisco_nxos":
    case "cisco_xr":
      return "cisco";
    case "ubiquiti_airos":
    case "ubiquiti_unifi":
      return "ubiquiti";
    case "proxmox":
      return "proxmox";
    case "fortinet_forti_os":
      return "fortinet";
    case "juniper_junos":
      return "juniper";
    case "zte_olt":
      return "zte";
    case "fiberhome_olt":
      return "fiberhome";
    case "parks_olt":
      return "parks";
    case "vsol_olt":
      return "vsol";
    case "datacom":
    case "datacom_dmos":
    case "datacom_dmswitch":
      return "datacom";
    case "arista_eos":
      return "arista";
    case "vyos":
      return "vyos";
    case "linux":
      return "linux";
    default:
      return null;
  }
}

/** Resolves the visual brand SVG to display for a device, inspecting metadata hints when
 *  `vendor` is `generic` or `linux` (e.g. Ubiquiti APs saved as `linux` with `ubnt` user). */
export function detectVendorBrand(vendor: string, hints?: VendorHints): VendorBrand | null {
  const direct = vendorIdToBrand(vendor);
  if (direct && direct !== "linux") {
    return SVG_BY_BRAND[direct] ? direct : null;
  }
  if (hints) {
    const inferred = inferVendorId(hints);
    if (inferred) {
      const b = vendorIdToBrand(inferred);
      if (b && (direct === null || HARDWARE_BRANDS.includes(b))) {
        return SVG_BY_BRAND[b] ? b : null;
      }
    }
  }
  if (direct && SVG_BY_BRAND[direct]) return direct;
  return null;
}

export function VendorLogo(props: { brand: VendorBrand; size?: number }) {
  const svg = SVG_BY_BRAND[props.brand];
  if (!svg) return null;
  const px = props.size ?? 18;
  return (
    <span
      className={`inv-vendor-mark brand-${props.brand}`}
      style={{ width: px, height: px }}
      aria-hidden
      // Trusted local SVGs bundled from assets/vendors/
      dangerouslySetInnerHTML={{ __html: svg }}
    />
  );
}
