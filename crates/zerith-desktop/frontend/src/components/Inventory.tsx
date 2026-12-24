// Ajustes > Inventário: os equipamentos que o agente alcança, por cliente.
// Cria, edita e remove equipamentos (inventory.toml global). Sem segredo:
// de cada senha aparece o nome da entrada do cofre e se ela está preenchida,
// nunca o valor; a senha vai direto para o cofre.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  Archive,
  ArrowLeft,
  ArrowUpRight,
  Building2,
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  Copy,
  Cpu,
  FolderOpen,
  Gauge,
  GitCompare,
  Globe,
  KeyRound,
  MessageSquare,
  MoreHorizontal,
  Network,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Route,
  Router,
  Search,
  SearchX,
  Server,
  Share2,
  Shield,
  Sparkles,
  Star,
  Terminal,
  Trash2,
  Upload,
  Wifi,
  Wrench,
  X,
} from "lucide-react";
import {
  api,
  onInventoryProbe,
  type AccessEndpoint,
  type ClientFleetCheck,
  type NetEventRow,
  type ClientGroup,
  type DeviceBackupDiffResult,
  type DeviceBackupResult,
  type DeviceForm,
  type DeviceLiveSummary,
  type DeviceLogsResult,
  type DeviceNeighborsResult,
  type DevicePppoeResult,
  type DeviceProbeResult,
  type DeviceRow,
  type DeviceTracerouteResult,
  type LiveNeighbor,
  type PathProbeResult,
  type ZabbixPreset,
} from "../lib/api";
import { askConfirm } from "./ConfirmDialog";
import { BackupsCenter } from "./InventoryBackups";
import { tr, useLang, type Lang } from "../lib/i18n";
import { Card, EmptyState, Field, Stat, Switch } from "./ui";
import { VendorLogo, detectVendorBrand, inferVendorId, type VendorBrand } from "./VendorLogo";

const NO_CLIENT = "Sem cliente";
const PINNED_STORAGE_KEY = "zerith.inventory.pinned.v1";

const BRAND_FILTER_LABELS: Record<VendorBrand, string> = {
  mikrotik: "MikroTik",
  huawei: "Huawei",
  cisco: "Cisco",
  ubiquiti: "Ubiquiti",
  proxmox: "Proxmox",
  fortinet: "Fortinet",
  juniper: "Juniper",
  zte: "ZTE",
  fiberhome: "FiberHome",
  parks: "Parks",
  vsol: "V-SOL",
  datacom: "Datacom",
  arista: "Arista",
  vyos: "VyOS",
  linux: "Linux",
};

const ROLE_FILTER_LABELS: Record<string, [string, string]> = {
  all: ["Todos papéis", "All roles"],
  border: ["Borda", "Border"],
  core: ["Core", "Core"],
  bng: ["BNG", "BNG"],
  olt: ["OLT", "OLT"],
  switch: ["Switch", "Switch"],
  server: ["Servidor", "Server"],
  access: ["Acesso", "Access"],
};
function roleFilterLabel(key: string, lang: Lang): string {
  const pair = ROLE_FILTER_LABELS[key];
  return pair ? tr(lang, pair[0], pair[1]) : key;
}

function loadPinnedKeys(): Set<string> {
  try {
    const raw = localStorage.getItem(PINNED_STORAGE_KEY);
    if (!raw) return new Set();
    const arr = JSON.parse(raw);
    return Array.isArray(arr) ? new Set(arr.filter((x): x is string => typeof x === "string")) : new Set();
  } catch {
    return new Set();
  }
}

function savePinnedKeys(keys: Set<string>) {
  try {
    localStorage.setItem(PINNED_STORAGE_KEY, JSON.stringify([...keys]));
  } catch {
    // Ignore storage quota errors
  }
}

function clientInitials(name: string): string {
  const trimmed = name.trim();
  if (!trimmed) return "?";
  const parts = trimmed.split(/[\s_-]+/).filter(Boolean);
  if (parts.length >= 2) {
    return (parts[0][0] + parts[1][0]).toUpperCase();
  }
  const token = parts[0] ?? trimmed;
  const uppers = token.match(/[A-Z]/g);
  if (uppers && uppers.length >= 2) {
    return (uppers[0] + uppers[1]).toUpperCase();
  }
  return token.slice(0, 2).toUpperCase() || "?";
}

const VENDOR_LABELS: Record<string, string> = {
  cisco_ios: "Cisco IOS",
  cisco_iosxe: "Cisco IOS-XE",
  cisco_nxos: "Cisco NX-OS",
  cisco_xr: "Cisco IOS-XR",
  huawei_vrp: "Huawei VRP",
  huawei_olt: "Huawei OLT",
  zte_olt: "ZTE OLT",
  fiberhome_olt: "FiberHome OLT",
  parks_olt: "Parks OLT",
  vsol_olt: "VSOL OLT",
  datacom: "Datacom",
  datacom_dmos: "Datacom DmOS",
  datacom_dmswitch: "Datacom DmSwitch",
  vyos: "VyOS",
  arista_eos: "Arista EOS",
  proxmox: "Proxmox",
  juniper_junos: "Juniper Junos",
  mikrotik_router_os: "MikroTik",
  fortinet_forti_os: "FortiOS",
  ubiquiti_airos: "Ubiquiti airOS",
  ubiquiti_unifi: "Ubiquiti UniFi",
  linux: "Linux",
  generic: "Genérico",
};

function vendorLabel(v: string): string {
  return VENDOR_LABELS[v] ?? v.replace(/_/g, " ");
}

function roleIcon(role: string) {
  switch (role) {
    case "firewall":
      return Shield;
    case "server":
    case "lab":
      return Server;
    case "border":
    case "core":
    case "bng":
    case "olt":
      return Router;
    case "switch":
    case "access":
    case "distribution":
    case "cpe":
      return Cpu;
    default:
      return Network;
  }
}

function fuzzySubseq(needle: string, hay: string): boolean {
  if (needle.length < 2) return false;
  let i = 0;
  for (let j = 0; j < hay.length && i < needle.length; j++) {
    if (hay[j] === needle[i]) i++;
  }
  return i === needle.length;
}

function matches(d: DeviceRow, client: string, q: string): boolean {
  if (!q) return true;
  const hay = [
    client,
    d.name,
    d.observed_hostname,
    d.detected_os,
    d.host,
    d.site,
    d.vendor,
    d.role,
    d.description,
    d.jump_host,
    ...(d.fallback_access ?? []).flatMap((fb) => [fb.host, fb.label, fb.jump_host]),
    ...d.tags,
  ]
    .filter(Boolean)
    .join(" ")
    .toLowerCase();
  return q
    .toLowerCase()
    .split(/\s+/)
    .every((w) => hay.includes(w) || fuzzySubseq(w, hay));
}

function formatAge(unixSecs: number | null | undefined): string {
  if (!unixSecs) return "";
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSecs);
  if (diff < 60) return "agora";
  if (diff < 3600) return `há ${Math.floor(diff / 60)}m`;
  if (diff < 86400) return `há ${Math.floor(diff / 3600)}h`;
  return `há ${Math.floor(diff / 86400)}d`;
}

function access(d: DeviceRow): string {
  const port =
    d.transport === "ssh" && d.port !== 22
      ? `:${d.port}`
      : d.transport === "telnet" && d.port !== 23
        ? `:${d.port}`
        : "";
  const who = d.user ? `${d.user}@` : "";
  return `${who}${d.host}${port}`;
}

function deviceKey(client: string | null, name: string): string {
  return `${(client ?? "").trim().toLowerCase()}::${name.trim().toLowerCase()}`;
}

function parseBatchLines(
  raw: string,
  defaultClient: string | null,
  defaultVendor: string,
): DeviceForm[] {
  const out: DeviceForm[] = [];
  for (const rawLine of raw.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    if (line.includes(",") || line.includes(";")) {
      const cols = line.split(/[;,]/).map((c) => c.trim());
      if (
        cols.length >= 2 &&
        cols[0].toLowerCase() === "cliente" &&
        cols[1].toLowerCase() === "nome"
      ) {
        continue;
      }
      // Supports either: cliente,nome,host,porta,usuario,vendor OR nome,host,porta,usuario
      let client = defaultClient;
      let name = "";
      let host = "";
      let port: number | null = null;
      let user = "";
      let vendor = defaultVendor;
      if (cols.length >= 5 || (cols.length >= 3 && /[^0-9.]/.test(cols[2]) && !cols[1].includes("."))) {
        client = cols[0] || defaultClient;
        name = cols[1] ?? "";
        host = cols[2] ?? "";
        port = cols[3] ? Number(cols[3].replace(/\D/g, "")) || null : null;
        user = cols[4] ?? "";
        vendor = VENDORS.includes(cols[5] ?? "") ? cols[5] : defaultVendor;
      } else {
        name = cols[0] ?? "";
        host = cols[1] ?? cols[0] ?? "";
        port = cols[2] ? Number(cols[2].replace(/\D/g, "")) || null : null;
        user = cols[3] ?? "";
      }
      if (!name || !host) continue;
      const inferredVendor =
        vendor === defaultVendor
          ? (inferVendorId({ name, user }) ?? vendor)
          : vendor;
      out.push({
        name,
        client,
        site: null,
        host,
        port,
        user,
        vendor: inferredVendor,
        role: "access",
        transport: "ssh",
        jump_host: null,
        legacy_ssh: false,
        tags: [],
        description: null,
        previous: null,
      });
      continue;
    }

    const parts = line.split(/\s+/);
    let name = "";
    let addr = "";
    if (parts.length >= 2) {
      name = parts[0];
      addr = parts[1];
    } else {
      addr = parts[0];
    }
    let user = "";
    if (addr.includes("@")) {
      const [u, rest] = addr.split("@", 2);
      user = u;
      addr = rest;
    }
    let host = addr;
    let port: number | null = null;
    const colon = addr.lastIndexOf(":");
    if (colon > 0 && /^\d+$/.test(addr.slice(colon + 1))) {
      host = addr.slice(0, colon);
      port = Number(addr.slice(colon + 1)) || null;
    }
    if (!name) name = host.replace(/[^a-zA-Z0-9._-]/g, "-");
    if (!host) continue;
    out.push({
      name,
      client: defaultClient,
      site: null,
      host,
      port,
      user,
      vendor: inferVendorId({ name, user }) ?? defaultVendor,
      role: "access",
      transport: "ssh",
      jump_host: null,
      legacy_ssh: false,
      tags: [],
      description: null,
      previous: null,
    });
  }
  return out;
}


const VENDORS = [
  "cisco_ios", "cisco_iosxe", "cisco_nxos", "cisco_xr", "huawei_vrp", "huawei_olt", "zte_olt",
  "fiberhome_olt", "parks_olt", "vsol_olt", "datacom", "datacom_dmos", "datacom_dmswitch", "vyos",
  "arista_eos", "proxmox", "juniper_junos", "mikrotik_router_os", "fortinet_forti_os",
  "ubiquiti_airos", "ubiquiti_unifi", "linux", "generic",
];
const ROLES = ["core", "border", "distribution", "access", "firewall", "olt", "bng", "switch", "cpe", "lab", "server"];
const TRANSPORTS = ["ssh", "telnet", "serial"];

function formatFallbackLines(list: AccessEndpoint[] | undefined): string {
  return (list ?? [])
    .map((ep) => {
      const prefix = ep.transport && ep.transport !== "ssh" ? `${ep.transport}://` : "";
      const user = ep.user ? `${ep.user}@` : "";
      const host = ep.host.includes(":") && !ep.host.startsWith("[") ? `[${ep.host}]` : ep.host;
      const port = ep.port ? `:${ep.port}` : "";
      const jump = ep.jump_host ? ` via ${ep.jump_host}` : "";
      const label = ep.label ? ` # ${ep.label}` : "";
      return `${prefix}${user}${host}${port}${jump}${label}`;
    })
    .join("\n");
}

function parseFallbackLines(raw: string): AccessEndpoint[] {
  const out: AccessEndpoint[] = [];
  for (const rawLine of raw.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed) continue;
    let body = trimmed;
    let label: string | null = null;
    const hashIdx = trimmed.indexOf("#");
    if (hashIdx >= 0) {
      body = trimmed.slice(0, hashIdx).trim();
      const lbl = trimmed.slice(hashIdx + 1).trim();
      if (lbl) label = lbl;
    }
    if (!body) continue;

    let addrPart = body;
    let jump_host: string | null = null;
    const viaIdx = body.toLowerCase().indexOf(" via ");
    if (viaIdx >= 0) {
      addrPart = body.slice(0, viaIdx).trim();
      const j = body.slice(viaIdx + 5).trim();
      if (j) jump_host = j;
    }

    let transport: string | null = null;
    let rest = addrPart;
    if (addrPart.startsWith("ssh://")) {
      transport = "ssh";
      rest = addrPart.slice(6).trim();
    } else if (addrPart.startsWith("telnet://")) {
      transport = "telnet";
      rest = addrPart.slice(9).trim();
    }
    if (!rest) continue;

    let user: string | null = null;
    let hp = rest;
    const atIdx = rest.lastIndexOf("@");
    if (atIdx > 0) {
      user = rest.slice(0, atIdx).trim() || null;
      hp = rest.slice(atIdx + 1).trim();
    }

    let host = hp;
    let port: number | null = null;
    if (hp.startsWith("[")) {
      const close = hp.indexOf("]");
      if (close > 1) {
        host = hp.slice(1, close).trim();
        const tail = hp.slice(close + 1);
        if (tail.startsWith(":")) {
          const p = Number(tail.slice(1));
          if (p > 0 && p <= 65535) port = p;
        }
      }
    } else {
      const colon = hp.lastIndexOf(":");
      if (colon > 0 && hp.indexOf(":") === colon) {
        const p = Number(hp.slice(colon + 1));
        if (p > 0 && p <= 65535) {
          host = hp.slice(0, colon).trim();
          port = p;
        }
      }
    }
    if (!host) continue;
    out.push({ host, port, transport, user, jump_host, label });
  }
  return out;
}

function emptyForm(client: string | null): DeviceForm {
  return {
    name: "", client, site: null, host: "", port: null, user: "", vendor: "generic",
    role: "access", transport: "ssh", jump_host: null, legacy_ssh: false, fallback_access: [],
    tags: [], description: null, previous: null,
  };
}

function formOf(d: DeviceRow, client: string | null): DeviceForm {
  return {
    name: d.name, client, site: d.site, host: d.host, port: d.port, user: d.user, vendor: d.vendor,
    role: d.role, transport: d.transport, jump_host: d.jump_host, legacy_ssh: d.legacy_ssh,
    fallback_access: d.fallback_access ?? [],
    tags: d.tags, description: d.description, previous: [client, d.name],
  };
}

/** Novo equipamento ou edição: grava no inventário global. */
function DeviceEditor(props: {
  initial: DeviceForm;
  onDone: (msg: string) => void;
  onCancel: () => void;
  onError: (m: string) => void;
}) {
  const [f, setF] = useState<DeviceForm>(props.initial);
  const [fallbackText, setFallbackText] = useState(() =>
    formatFallbackLines(props.initial.fallback_access),
  );
  const editing = !!props.initial.previous;
  const [vendorTouched, setVendorTouched] = useState(
    () => editing && props.initial.vendor !== "generic",
  );
  const [busy, setBusy] = useState(false);
  const set = <K extends keyof DeviceForm>(k: K, v: DeviceForm[K]) => {
    setF((prev) => {
      const next = { ...prev, [k]: v };
      if (
        !vendorTouched &&
        (k === "name" || k === "user" || k === "description" || k === "tags")
      ) {
        const auto = inferVendorId({
          name: next.name,
          user: next.user,
          description: next.description,
          tags: next.tags,
        });
        if (auto) next.vendor = auto;
      }
      return next;
    });
  };
  const previewBrand = detectVendorBrand(f.vendor, {
    name: f.name,
    user: f.user,
    description: f.description,
    tags: f.tags,
  });
  const save = async () => {
    setBusy(true);
    try {
      await api.inventorySave({
        ...f,
        fallback_access: parseFallbackLines(fallbackText),
      });
      props.onDone(editing ? `${f.name} atualizado.` : `${f.name} cadastrado. Defina a senha na linha dele.`);
    } catch (e) {
      props.onError(String(e));
    } finally {
      setBusy(false);
    }
  };
  const sel = (label: string, value: string, opts: string[], on: (v: string) => void) => (
    <label className="field">
      <span className="field-label">{label}</span>
      <select className="input" value={value} onChange={(e) => on(e.target.value)}>
        {opts.map((o) => (
          <option key={o} value={o}>
            {o}
          </option>
        ))}
      </select>
    </label>
  );
  const ready = f.name.trim() !== "" && f.host.trim() !== "";
  return (
    <Card title={editing ? `Editar ${props.initial.name}` : "Novo equipamento"} icon={Server}>
      <form
        className="inv-form"
        onSubmit={(e) => {
          e.preventDefault();
          if (ready) void save();
        }}
      >
        <div className="inv-grid">
          <Field label="Nome" value={f.name} placeholder="cisco-core" onChange={(v) => set("name", v)} />
          <Field label="Cliente" value={f.client ?? ""} placeholder="AcmeNet" onChange={(v) => set("client", v || null)} />
          <Field label="Host / IP" value={f.host} placeholder="172.25.254.1" onChange={(v) => set("host", v)} />
          <Field
            label="Porta"
            value={f.port == null ? "" : String(f.port)}
            placeholder={f.transport === "telnet" ? "23" : "22"}
            onChange={(v) => set("port", v.trim() ? Number(v.replace(/\D/g, "")) || null : null)}
          />
          <Field label="Usuário" value={f.user} placeholder="admin" onChange={(v) => set("user", v)} />
          <Field
            label="Salto (jump host)"
            value={f.jump_host ?? ""}
            placeholder="usuario@ip ou ip (opcional)"
            onChange={(v) => set("jump_host", v || null)}
          />
          {sel("Fabricante", f.vendor, VENDORS, (v) => {
            setVendorTouched(true);
            set("vendor", v);
          })}
          {sel("Papel", f.role, ROLES, (v) => set("role", v))}
          {sel("Transporte", f.transport, TRANSPORTS, (v) => set("transport", v))}
          <Field label="Site / POP" value={f.site ?? ""} placeholder="opcional" onChange={(v) => set("site", v || null)} />
          <Field label="Tags" value={f.tags.join(", ")} placeholder="producao, bng" onChange={(v) => set("tags", v.split(","))} />
          <Field
            label="Descrição"
            value={f.description ?? ""}
            placeholder="opcional"
            onChange={(v) => set("description", v || null)}
          />
        </div>
        <label className="field inv-fallback-field">
          <span className="field-label">
            Acessos alternativos / Fallback (um por linha — ex.: 203.0.113.253:9090, telnet://10.0.0.1:23, 172.25.254.1 via 198.18.10.1)
          </span>
          <textarea
            className="input inv-fallback-area"
            value={fallbackText}
            placeholder={"203.0.113.253:9090 # IP público backup\n10.200.10.2:22 via user@jump # loopback OSPF"}
            onChange={(e) => setFallbackText(e.target.value)}
          />
        </label>
        <div className="inv-form-foot">
          <div className="inv-editor-brand-preview">
            {previewBrand ? (
              <span
                className={`inv-device-ico brand-${previewBrand}`}
                style={{ width: 26, height: 26 }}
                title={`Logo detectado: ${vendorLabel(f.vendor)}`}
              >
                <VendorLogo brand={previewBrand} size={15} />
              </span>
            ) : null}
            <label className="inv-switch">
              <Switch label="SSH legado" checked={f.legacy_ssh} onChange={(v) => set("legacy_ssh", v)} />
              <span>SSH legado (RouterOS 6, IOS antigo)</span>
            </label>
          </div>
          <span className="pn-spacer" />
          <button className="btn btn-sm btn-ghost" type="button" onClick={props.onCancel}>
            <X size={14} strokeWidth={2} /> Cancelar
          </button>
          <button className="btn btn-sm btn-primary" type="submit" disabled={busy || !ready}>
            <Check size={14} strokeWidth={2} /> {editing ? "Salvar" : "Cadastrar"}
          </button>
        </div>
      </form>
    </Card>
  );
}

/** Campo de senha de um equipamento: grava na entrada do cofre que o próprio
 * inventário indica. O valor digitado só sai daqui para o cofre. */
function PasswordForm(props: {
  d: DeviceRow;
  client: string | null;
  onDone: (msg: string) => void;
  onError: (msg: string) => void;
  onCancel: () => void;
}) {
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const save = async (password: string) => {
    setBusy(true);
    try {
      await api.inventorySetPassword(props.client, props.d.name, password);
      setValue("");
      props.onDone(password ? `Senha de ${props.d.name} gravada no cofre.` : `Senha de ${props.d.name} removida do cofre.`);
    } catch (e) {
      props.onError(String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="inv-pass"
      onSubmit={(e) => {
        e.preventDefault();
        if (value) void save(value);
      }}
    >
      <input
        className="input"
        type="password"
        autoComplete="new-password"
        autoFocus
        value={value}
        placeholder={`Senha de ${props.d.user || "login"}@${props.d.name}`}
        aria-label={`Senha de ${props.d.name}`}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") props.onCancel();
        }}
      />
      <button className="btn btn-sm btn-primary" type="submit" disabled={busy || !value}>
        <Check size={14} strokeWidth={2} /> Gravar
      </button>
      {props.d.secret_set ? (
        <button className="btn btn-sm btn-ghost" type="button" disabled={busy} onClick={() => void save("")}>
          <Trash2 size={14} strokeWidth={2} /> Remover
        </button>
      ) : null}
      <button className="icon-btn" type="button" aria-label="Cancelar" onClick={props.onCancel}>
        <X size={14} strokeWidth={2} />
      </button>
    </form>
  );
}

function ClientDefaultsForm(props: {
  group: ClientGroup;
  onDone: (msg: string) => void;
  onError: (msg: string) => void;
  onCancel: () => void;
}) {
  const clientName = props.group.client ?? "";
  const [user, setUser] = useState(props.group.default_user ?? "");
  const [jumpHost, setJumpHost] = useState(props.group.default_jump_host ?? "");
  const [vpn, setVpn] = useState(props.group.default_vpn ?? "");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);

  const save = async (pwOverride?: string) => {
    setBusy(true);
    try {
      const pwArg =
        pwOverride !== undefined
          ? pwOverride
          : password.trim() !== ""
            ? password
            : null;
      await api.inventorySetClientDefaults(
        clientName,
        user.trim() || null,
        jumpHost.trim() || null,
        vpn.trim() || "",
        pwArg,
      );
      setPassword("");
      props.onDone(
        pwOverride === ""
          ? `Senha padrão de ${clientName} removida do cofre.`
          : `Padrão de ${clientName} salvo.`,
      );
    } catch (e) {
      props.onError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      className="inv-client-defaults"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <div className="inv-client-defaults-grid">
        <Field
          label="Usuário padrão do cliente"
          value={user}
          placeholder="ex.: noc"
          onChange={setUser}
        />
        <Field
          label="Jump host padrão"
          value={jumpHost}
          placeholder="usuario@ip (opcional)"
          onChange={setJumpHost}
        />
        <Field
          label="VPN padrão (WireGuard)"
          value={vpn}
          placeholder="ex.: wg-cliente (opcional)"
          onChange={setVpn}
        />
        <label className="field">
          <span className="field-label">
            Senha padrão no cofre{" "}
            {props.group.default_secret_set ? "(preenchida)" : "(vazia)"}
          </span>
          <input
            className="input"
            type="password"
            autoComplete="new-password"
            value={password}
            placeholder={
              props.group.default_secret_set
                ? "Manter atual (ou digite para trocar)"
                : "Senha compartilhada no cofre"
            }
            onChange={(e) => setPassword(e.target.value)}
          />
        </label>
      </div>
      <div className="inv-form-foot">
        <span className="pn-hint" style={{ margin: 0 }}>
          Equipamentos deste cliente sem usuário, jump, VPN ou senha própria herdam estes padrões.
        </span>
        <span className="pn-spacer" />
        {props.group.default_secret_set ? (
          <button
            className="btn btn-sm btn-ghost"
            type="button"
            disabled={busy}
            onClick={() => void save("")}
          >
            <Trash2 size={14} strokeWidth={2} /> Limpar senha
          </button>
        ) : null}
        <button
          className="btn btn-sm btn-ghost"
          type="button"
          onClick={props.onCancel}
        >
          <X size={14} strokeWidth={2} /> Fechar
        </button>
        <button className="btn btn-sm btn-primary" type="submit" disabled={busy}>
          <Check size={14} strokeWidth={2} /> Gravar padrão
        </button>
      </div>
    </form>
  );
}

function ImportPanel(props: {
  existingKeys: Set<string>;
  onDone: (msg: string) => void;
  onError: (msg: string) => void;
  onClose: () => void;
}) {
  const [mode, setMode] = useState<"zabbix" | "ssh" | "csv">("zabbix");
  const [raw, setRaw] = useState("");
  const [defaultClient, setDefaultClient] = useState("");
  const [defaultVendor, setDefaultVendor] = useState("mikrotik_router_os");
  const [sshItems, setSshItems] = useState<DeviceForm[]>([]);
  const [zabbixItems, setZabbixItems] = useState<DeviceForm[]>([]);
  const [selectedIdx, setSelectedIdx] = useState<Set<number>>(new Set());
  const [zbxUrl, setZbxUrl] = useState("");
  const [zbxToken, setZbxToken] = useState("");
  const [zbxSecret, setZbxSecret] = useState("zabbix_api_token");
  const [zbxAuthMode, setZbxAuthMode] = useState<"header" | "body">("header");
  const [zbxInsecure, setZbxInsecure] = useState(false);
  const [zbxGroupFilter, setZbxGroupFilter] = useState("");
  const [zbxSaveSecret, setZbxSaveSecret] = useState(true);
  const [presets, setPresets] = useState<ZabbixPreset[]>([]);
  const [overwrite, setOverwrite] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void api
      .inventoryZabbixPresets()
      .then((list) => {
        setPresets(list);
        if (list.length > 0) {
          const p = list[0];
          setZbxUrl((cur) => cur || p.url);
          if (p.token_secret) setZbxSecret(p.token_secret);
          setZbxAuthMode(p.auth_mode === "body" ? "body" : "header");
          setZbxInsecure(p.insecure_tls);
        }
      })
      .catch(() => undefined);
  }, []);

  const loadSshConfig = async () => {
    setBusy(true);
    try {
      const items = await api.inventoryImportSshConfig();
      const clientVal = defaultClient.trim() || null;
      setSshItems(items.map((it) => ({ ...it, client: clientVal ?? it.client })));
    } catch (e) {
      props.onError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const fetchZabbixHosts = async () => {
    if (!zbxUrl.trim()) {
      props.onError("Informe a URL do Zabbix.");
      return;
    }
    setBusy(true);
    try {
      const items = await api.inventoryImportZabbix({
        url: zbxUrl.trim(),
        token: zbxToken.trim() || null,
        tokenSecret: zbxSecret.trim() || null,
        saveSecretName: zbxToken.trim() && zbxSaveSecret ? zbxSecret.trim() || "zabbix_api_token" : null,
        authMode: zbxAuthMode,
        insecureTls: zbxInsecure,
        groupFilter: zbxGroupFilter.trim() || null,
      });
      setZabbixItems(items);
      setSelectedIdx(new Set(items.map((_, i) => i)));
      if (zbxToken.trim() && zbxSaveSecret) {
        setZbxToken("");
      }
      if (items.length === 0) {
        props.onError("Nenhum host habilitado retornado pelo Zabbix para esse filtro.");
      }
    } catch (e) {
      props.onError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const candidates = useMemo(() => {
    const clientVal = defaultClient.trim() || null;
    if (mode === "zabbix") {
      return zabbixItems.map((it) => ({ ...it, client: clientVal ?? it.client }));
    }
    if (mode === "ssh") {
      return sshItems.map((it) => ({ ...it, client: clientVal ?? it.client }));
    }
    return parseBatchLines(raw, clientVal, defaultVendor);
  }, [mode, zabbixItems, sshItems, raw, defaultClient, defaultVendor]);

  const toImport = useMemo(() => {
    if (mode !== "zabbix") return candidates;
    return candidates.filter((_, idx) => selectedIdx.has(idx));
  }, [mode, candidates, selectedIdx]);

  const runImport = async () => {
    if (!toImport.length) return;
    setBusy(true);
    try {
      const res = await api.inventoryImportBatch(toImport, overwrite);
      const parts = [
        `${res.added} adicionado(s)`,
        res.updated ? `${res.updated} atualizado(s)` : null,
        res.skipped ? `${res.skipped} ignorado(s)` : null,
      ].filter(Boolean);
      if (res.errors.length) {
        props.onError(res.errors.slice(0, 3).join(" | "));
      }
      props.onDone(`Importação concluída: ${parts.join(", ")}.`);
    } catch (e) {
      props.onError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card
      title="Importar equipamentos em lote"
      icon={Upload}
      actions={
        <button
          type="button"
          className="icon-btn"
          aria-label="Fechar importação"
          onClick={props.onClose}
        >
          <X size={15} strokeWidth={2} />
        </button>
      }
    >
      <div className="inv-form">
        <div className="inv-import-tabs">
          <button
            type="button"
            className={"btn btn-sm " + (mode === "zabbix" ? "btn-primary" : "btn-ghost")}
            onClick={() => setMode("zabbix")}
          >
            Zabbix
          </button>
          <button
            type="button"
            className={"btn btn-sm " + (mode === "ssh" ? "btn-primary" : "btn-ghost")}
            onClick={() => {
              setMode("ssh");
              if (sshItems.length === 0) void loadSshConfig();
            }}
          >
            ~/.ssh/config
          </button>
          <button
            type="button"
            className={"btn btn-sm " + (mode === "csv" ? "btn-primary" : "btn-ghost")}
            onClick={() => setMode("csv")}
          >
            CSV / Lista
          </button>
        </div>

        {mode === "zabbix" ? (
          <>
            {presets.length > 0 ? (
              <div className="inv-presets-row">
                <span className="inv-desc">Configuração salva:</span>
                {presets.map((p, i) => (
                  <button
                    key={`${p.url}-${i}`}
                    type="button"
                    className="btn btn-sm btn-ghost"
                    onClick={() => {
                      setZbxUrl(p.url);
                      if (p.token_secret) setZbxSecret(p.token_secret);
                      setZbxAuthMode(p.auth_mode === "body" ? "body" : "header");
                      setZbxInsecure(p.insecure_tls);
                    }}
                  >
                    {p.workflow_name}
                  </button>
                ))}
              </div>
            ) : null}
            <div className="inv-grid">
              <Field
                label="URL do Zabbix"
                value={zbxUrl}
                placeholder="https://zabbix.seudominio.com.br"
                onChange={setZbxUrl}
              />
              <Field
                label="Entrada do token no cofre"
                value={zbxSecret}
                placeholder="zabbix_api_token"
                onChange={setZbxSecret}
              />
              <label className="field">
                <span className="field-label">Token da API (opcional se já no cofre)</span>
                <input
                  className="input"
                  type="password"
                  autoComplete="new-password"
                  value={zbxToken}
                  placeholder="Usar cofre ou colar novo token"
                  onChange={(e) => setZbxToken(e.target.value)}
                />
              </label>
              <Field
                label="Filtrar grupo no Zabbix (opcional)"
                value={zbxGroupFilter}
                placeholder="ex.: ClienteX"
                onChange={setZbxGroupFilter}
              />
              <Field
                label="Forçar cliente (opcional)"
                value={defaultClient}
                placeholder="Vazio = usa grupo do Zabbix"
                onChange={setDefaultClient}
              />
              <div style={{ display: "flex", alignItems: "flex-end", gap: 8 }}>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={busy || !zbxUrl.trim()}
                  onClick={() => void fetchZabbixHosts()}
                >
                  <RefreshCw size={13} strokeWidth={2} className={busy ? "inv-spin" : ""} /> Buscar hosts
                </button>
              </div>
            </div>
            <div className="inv-presets-row">
              <label className="inv-switch">
                <Switch label="TLS próprio" checked={zbxInsecure} onChange={setZbxInsecure} />
                <span>Aceitar certificado TLS próprio</span>
              </label>
              {zbxToken.trim() ? (
                <label className="inv-switch">
                  <Switch label="Salvar token no cofre" checked={zbxSaveSecret} onChange={setZbxSaveSecret} />
                  <span>Salvar token no cofre</span>
                </label>
              ) : null}
            </div>
          </>
        ) : (
          <div className="inv-grid">
            <Field
              label="Cliente padrão (opcional)"
              value={defaultClient}
              placeholder="ex.: AcmeNet"
              onChange={setDefaultClient}
            />
            {mode === "csv" ? (
              <label className="field">
                <span className="field-label">Fabricante padrão</span>
                <select
                  className="input"
                  value={defaultVendor}
                  onChange={(e) => setDefaultVendor(e.target.value)}
                >
                  {VENDORS.map((v) => (
                    <option key={v} value={v}>
                      {vendorLabel(v)}
                    </option>
                  ))}
                </select>
              </label>
            ) : (
              <div style={{ display: "flex", alignItems: "flex-end" }}>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={busy}
                  onClick={() => void loadSshConfig()}
                >
                  <RefreshCw size={13} strokeWidth={2} /> Ler ~/.ssh/config
                </button>
              </div>
            )}
          </div>
        )}

        {mode === "csv" ? (
          <label className="field">
            <span className="field-label">
              Cole linhas (`nome ip`, `usuario@ip:porta` ou CSV `cliente,nome,host,porta,usuario,vendor`)
            </span>
            <textarea
              className="input inv-import-area"
              value={raw}
              placeholder={"bng-01 10.10.0.1\nolt-centro noc@10.10.0.2:2222\nAcmeNet,core-sp,172.16.0.1,22,noc,cisco_iosxe"}
              onChange={(e) => setRaw(e.target.value)}
            />
          </label>
        ) : null}

        {candidates.length > 0 ? (
          <div className="inv-import-list">
            {mode === "zabbix" ? (
              <div className="inv-import-row" style={{ borderBottom: "1px solid var(--line-faint)", paddingBottom: 6 }}>
                <span className="inv-desc">
                  {selectedIdx.size} de {candidates.length} selecionado(s)
                </span>
                <div style={{ display: "flex", gap: 6 }}>
                  <button
                    type="button"
                    className="btn btn-sm btn-ghost"
                    onClick={() => setSelectedIdx(new Set(candidates.map((_, i) => i)))}
                  >
                    Marcar todos
                  </button>
                  <button
                    type="button"
                    className="btn btn-sm btn-ghost"
                    onClick={() => setSelectedIdx(new Set())}
                  >
                    Limpar
                  </button>
                </div>
              </div>
            ) : null}
            {candidates.map((c, idx) => {
              const dup = props.existingKeys.has(deviceKey(c.client, c.name));
              const checked = mode !== "zabbix" || selectedIdx.has(idx);
              return (
                <label key={`${c.name}-${idx}`} className="inv-import-row" style={{ cursor: mode === "zabbix" ? "pointer" : undefined }}>
                  <div className="inv-import-meta">
                    {mode === "zabbix" ? (
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() =>
                          setSelectedIdx((prev) => {
                            const next = new Set(prev);
                            if (next.has(idx)) next.delete(idx);
                            else next.add(idx);
                            return next;
                          })
                        }
                      />
                    ) : null}
                    <strong>{c.client ? `${c.client}/${c.name}` : c.name}</strong>
                    <code>
                      {c.user ? `${c.user}@` : ""}
                      {c.host}
                      {c.port ? `:${c.port}` : ""}
                    </code>
                    <span className="inv-chip">{vendorLabel(c.vendor)}</span>
                  </div>
                  <span className={"badge" + (dup ? " warn" : " ok")}>
                    {dup ? "Já existe" : "Novo"}
                  </span>
                </label>
              );
            })}
          </div>
        ) : null}

        <div className="inv-form-foot">
          <label className="inv-switch">
            <Switch
              label="Sobrescrever existentes"
              checked={overwrite}
              onChange={setOverwrite}
            />
            <span>Sobrescrever existentes (mantém nomes personalizados se desligado)</span>
          </label>
          <span className="pn-spacer" />
          <button
            type="button"
            className="btn btn-sm btn-ghost"
            onClick={props.onClose}
          >
            Cancelar
          </button>
          <button
            type="button"
            className="btn btn-sm btn-primary"
            disabled={busy || toImport.length === 0}
            onClick={() => void runImport()}
          >
            <Upload size={14} strokeWidth={2} /> Importar {toImport.length}
          </button>
        </div>
      </div>
    </Card>
  );
}

function formatRate(rx: number | null, tx: number | null): string | null {
  if (rx == null && tx == null) return null;
  const fmt = (v: number | null) => (v == null ? "-" : v >= 10 ? v.toFixed(1) : v.toFixed(2));
  return `RX ${fmt(rx)} / TX ${fmt(tx)} Mbps`;
}

function formatSpeed(mbps: number | null): string | null {
  if (mbps == null || mbps <= 0) return null;
  if (mbps >= 1000) {
    const gbps = mbps / 1000;
    return `${Number.isInteger(gbps) ? gbps : gbps.toFixed(1)}G`;
  }
  return `${mbps}M`;
}

function usageTone(pct: number): string {
  if (pct >= 85) return "bad";
  if (pct >= 70) return "warn";
  return "ok";
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function logLineTone(line: string): string {
  const low = line.toLowerCase();
  if (
    low.includes("down") ||
    low.includes("err-disabled") ||
    low.includes("out of memory") ||
    low.includes("fail") ||
    low.includes("%bgp") ||
    low.includes("traceback")
  ) {
    return "bad";
  }
  if (low.includes("warn") || low.includes("crc") || low.includes("flap") || low.includes("retry")) {
    return "warn";
  }
  return "";
}

function diffLineTone(line: string): string {
  if (line.startsWith("[+") || line.startsWith("  + ")) return "add";
  if (line.startsWith("[-") || line.startsWith("  - ")) return "del";
  if (line.startsWith("[")) return "hdr";
  return "";
}

type DashTab = "overview" | "logs" | "tools" | "neighbors" | "backup";

function DeviceLiveDashboard(props: {
  selected: { client: string | null; name: string; row: DeviceRow };
  summary: DeviceLiveSummary | null;
  loading: boolean;
  error: string | null;
  pinned: boolean;
  allDevices: { client: string | null; row: DeviceRow }[];
  onTogglePin: () => void;
  onBack: () => void;
  onRefresh: () => void;
  onConnect: () => void;
  onSelectOther: (client: string | null, row: DeviceRow) => void;
  onOnboardNeighbor: (n: LiveNeighbor, parentClient: string | null) => void;
  onPromotedPath: () => void;
  onOpenChat?: (prompt: string) => void;
}) {
  const { selected, summary, loading, error } = props;
  const [ifaceFilter, setIfaceFilter] = useState<"top" | "up" | "issues" | "all">("top");
  const [activeTab, setActiveTab] = useState<DashTab>("overview");

  // Paths probe + promote
  const [paths, setPaths] = useState<PathProbeResult[] | null>(null);
  const [pathsLoading, setPathsLoading] = useState(false);
  const [promotingIdx, setPromotingIdx] = useState<number | null>(null);

  // Logs + AI summary
  const [logsRes, setLogsRes] = useState<DeviceLogsResult | null>(null);
  const [logsLoading, setLogsLoading] = useState(false);
  const [logsErr, setLogsErr] = useState<string | null>(null);

  // Tools: PPPoE + Traceroute
  const [pppoeRes, setPppoeRes] = useState<DevicePppoeResult | null>(null);
  const [pppoeLoading, setPppoeLoading] = useState(false);
  const [pppoeErr, setPppoeErr] = useState<string | null>(null);
  const [traceTarget, setTraceTarget] = useState("1.1.1.1");
  const [traceRes, setTraceRes] = useState<DeviceTracerouteResult | null>(null);
  const [traceLoading, setTraceLoading] = useState(false);
  const [traceErr, setTraceErr] = useState<string | null>(null);

  // Neighbors
  const [neighborsRes, setNeighborsRes] = useState<DeviceNeighborsResult | null>(null);
  const [neighborsLoading, setNeighborsLoading] = useState(false);
  const [neighborsErr, setNeighborsErr] = useState<string | null>(null);

  // Backup & Diff
  const [backupRes, setBackupRes] = useState<DeviceBackupResult | null>(null);
  const [backupLoading, setBackupLoading] = useState(false);
  const [diffRes, setDiffRes] = useState<DeviceBackupDiffResult | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [backupErr, setBackupErr] = useState<string | null>(null);

  const probeAllPaths = useCallback(() => {
    setPathsLoading(true);
    void api
      .inventoryProbePaths(selected.client, selected.name)
      .then(setPaths)
      .catch(() => setPaths(null))
      .finally(() => setPathsLoading(false));
  }, [selected.client, selected.name]);

  useEffect(() => {
    setIfaceFilter("top");
    setActiveTab("overview");
    setPaths(null);
    setLogsRes(null);
    setLogsErr(null);
    setPppoeRes(null);
    setPppoeErr(null);
    setTraceRes(null);
    setTraceErr(null);
    setNeighborsRes(null);
    setNeighborsErr(null);
    setBackupRes(null);
    setDiffRes(null);
    setBackupErr(null);
    probeAllPaths();
  }, [selected.client, selected.name, probeAllPaths]);

  const loadLogs = useCallback(
    (withAi = true) => {
      setLogsLoading(true);
      setLogsErr(null);
      void api
        .inventoryDeviceLogs(selected.client, selected.name, withAi)
        .then(setLogsRes)
        .catch((e) => setLogsErr(String(e)))
        .finally(() => setLogsLoading(false));
    },
    [selected.client, selected.name],
  );

  const loadNeighbors = useCallback(() => {
    setNeighborsLoading(true);
    setNeighborsErr(null);
    void api
      .inventoryDeviceNeighbors(selected.client, selected.name)
      .then(setNeighborsRes)
      .catch((e) => setNeighborsErr(String(e)))
      .finally(() => setNeighborsLoading(false));
  }, [selected.client, selected.name]);

  const runPppoe = () => {
    setPppoeLoading(true);
    setPppoeErr(null);
    void api
      .inventoryDevicePppoe(selected.client, selected.name)
      .then(setPppoeRes)
      .catch((e) => setPppoeErr(String(e)))
      .finally(() => setPppoeLoading(false));
  };

  const runTraceroute = (e?: React.FormEvent) => {
    e?.preventDefault();
    const target = traceTarget.trim();
    if (!target) return;
    setTraceLoading(true);
    setTraceErr(null);
    void api
      .inventoryDeviceTraceroute(selected.client, selected.name, target)
      .then(setTraceRes)
      .catch((err) => setTraceErr(String(err)))
      .finally(() => setTraceLoading(false));
  };

  const runBackupNow = () => {
    setBackupLoading(true);
    setBackupErr(null);
    void api
      .inventoryDeviceBackup(selected.client, selected.name)
      .then(setBackupRes)
      .catch((err) => setBackupErr(String(err)))
      .finally(() => setBackupLoading(false));
  };

  const runDiffNow = () => {
    setDiffLoading(true);
    setBackupErr(null);
    void api
      .inventoryDeviceDiff(selected.client, selected.name)
      .then(setDiffRes)
      .catch((err) => setBackupErr(String(err)))
      .finally(() => setDiffLoading(false));
  };

  const promoteFallback = (path: PathProbeResult) => {
    if (path.is_primary || path.index === 0) return;
    setPromotingIdx(path.index);
    void api
      .inventoryPromoteFallback(selected.client, selected.name, path.index - 1)
      .then(() => {
        props.onPromotedPath();
        probeAllPaths();
      })
      .catch((e) => setBackupErr(String(e)))
      .finally(() => setPromotingIdx(null));
  };

  const openTab = (tab: DashTab) => {
    setActiveTab(tab);
    if (tab === "logs" && !logsRes && !logsLoading) {
      loadLogs(true);
    }
    if (tab === "neighbors" && !neighborsRes && !neighborsLoading) {
      loadNeighbors();
    }
  };

  const Icon = roleIcon(selected.row.role);
  const brand = detectVendorBrand(selected.row.vendor, selected.row);
  const qualified = selected.client ? `${selected.client}/${selected.name}` : selected.name;
  const realHost = summary?.system.hostname ?? selected.row.observed_hostname;
  const showRealHost =
    realHost && realHost.trim().toLowerCase() !== selected.name.trim().toLowerCase()
      ? realHost
      : null;

  const inet = summary?.internet;
  const inetVal = !summary
    ? "—"
    : inet?.reachable === true
      ? inet.avg_rtt_ms != null
        ? `${inet.avg_rtt_ms.toFixed(1)} ms`
        : "Online"
      : inet?.reachable === false
        ? "Sem saída"
        : "Indisponível";
  const inetTone = !summary
    ? ""
    : inet?.reachable === true
      ? inet.loss_pct && inet.loss_pct > 0
        ? "warn"
        : (inet.avg_rtt_ms ?? 0) >= 120
          ? "warn"
          : "ok"
      : inet?.reachable === false
        ? "bad"
        : "";

  const rttScale = Math.max(150, inet?.max_rtt_ms ?? 0);
  const rttMinPct =
    inet?.min_rtt_ms != null ? Math.min(100, (inet.min_rtt_ms / rttScale) * 100) : null;
  const rttAvgPct =
    inet?.avg_rtt_ms != null ? Math.min(100, (inet.avg_rtt_ms / rttScale) * 100) : null;
  const rttMaxPct =
    inet?.max_rtt_ms != null ? Math.min(100, (inet.max_rtt_ms / rttScale) * 100) : null;

  const upTotal = summary?.uplinks.length ?? 0;
  const upOnline = summary?.uplinks.filter((u) => u.oper_up).length ?? 0;
  const uplinkTone = !summary || upTotal === 0 ? "" : upOnline === upTotal ? "ok" : "bad";

  const hasIssues = summary?.alerts.some((a) => a.severity === "danger") ?? false;
  const hasWarn = summary?.alerts.some((a) => a.severity === "warn") ?? false;
  const heroDot = loading && !summary ? "testing" : hasIssues ? "bad" : hasWarn ? "warn" : summary ? "ok" : "unknown";

  const maxBgpPrefixes = summary?.bgp
    ? Math.max(1, ...summary.bgp.peers.map((p) => p.prefixes_received ?? 0))
    : 1;

  const issueCount = summary
    ? summary.interfaces.filter((i) => (i.admin_up && !i.oper_up) || i.errors > 0).length
    : 0;
  const filteredIfaces = summary
    ? ifaceFilter === "up"
      ? summary.interfaces.filter((i) => i.oper_up)
      : ifaceFilter === "issues"
        ? summary.interfaces.filter((i) => (i.admin_up && !i.oper_up) || i.errors > 0)
        : ifaceFilter === "all"
          ? summary.interfaces
          : summary.interfaces.slice(0, 10)
    : [];

  const snmpPrompt =
    `No equipamento \`${qualified}\` (${selected.row.vendor}, ${selected.row.host}:${selected.row.port}), ` +
    `verifique primeiro por comando somente leitura se já existe uma comunidade SNMP RO configurada (se existir, reaproveite e salve via \`net_inventory\` com \`snmp_community\`). ` +
    `Caso NÃO exista nenhuma comunidade RO ativa, peça minha aprovação e configure com segurança apenas a comunidade somente-leitura \`zerith*72\`, salvando a referência no cofre via \`net_inventory\` e testando com \`net_snmp\`.`;

  return (
    <div className="inv-dash" aria-label={`Dashboard ao vivo de ${selected.name}`}>
      <div className="inv-dash-topbar">
        <button type="button" className="btn btn-sm inv-dash-back" onClick={props.onBack}>
          <ArrowLeft size={14} strokeWidth={2} /> Voltar ao Inventário
        </button>
        <span className="inv-dash-ephemeral-tag">
          <span className={"inv-dash-led " + (loading ? "warn" : "live")} />
          Ao vivo em RAM · nenhum dado salvo em disco
        </span>
      </div>

      <header className="inv-dash-hero">
        <div className="inv-dash-hero-left">
          <div className={"inv-dash-ico" + (brand ? ` brand-${brand}` : "")}>
            {brand ? <VendorLogo brand={brand} size={26} /> : <Icon size={22} strokeWidth={1.75} />}
            <span className={"inv-dot " + heroDot} />
          </div>
          <div className="inv-dash-title">
            <div className="inv-dash-title-row">
              <h2>{selected.name}</h2>
              {showRealHost ? <span className="inv-real-host">({showRealHost})</span> : null}
              <span className="inv-chip">{vendorLabel(selected.row.vendor)}</span>
            </div>
            <div className="inv-dash-sub">
              {selected.client ? <span>{selected.client}</span> : null}
              <code>
                {selected.row.host}:{selected.row.port}
              </code>
              {selected.row.site ? <span>{selected.row.site}</span> : null}
            </div>
            {summary?.system.os || selected.row.detected_os ? (
              <span className="inv-dash-os">{summary?.system.os ?? selected.row.detected_os}</span>
            ) : null}
          </div>
        </div>
        <div className="inv-dash-actions">
          {summary ? (
            <span
              className={
                "inv-live-pill " +
                (summary.source === "unavailable" ? "bad" : hasIssues ? "warn" : "ok")
              }
              title={summary.snmp.note}
            >
              {summary.source.toUpperCase()} · {summary.collected_ms} ms
            </span>
          ) : null}
          <button
            type="button"
            className={"icon-btn inv-star" + (props.pinned ? " on" : "")}
            title={props.pinned ? "Desafixar equipamento" : "Fixar equipamento no topo"}
            aria-label={props.pinned ? "Desafixar equipamento" : "Fixar equipamento"}
            onClick={props.onTogglePin}
          >
            <Star size={14} strokeWidth={2} fill={props.pinned ? "currentColor" : "none"} />
          </button>
          <button
            type="button"
            className="btn btn-sm"
            disabled={loading}
            onClick={() => {
              props.onRefresh();
              probeAllPaths();
            }}
          >
            <RefreshCw size={13} strokeWidth={2} className={loading ? "inv-spin" : ""} />{" "}
            {loading ? "Coletando…" : "Atualizar"}
          </button>
          <button type="button" className="btn btn-sm btn-primary" onClick={props.onConnect}>
            <Terminal size={13} strokeWidth={2} /> Conectar
          </button>
          {props.onOpenChat ? (
            <button
              type="button"
              className="btn btn-sm"
              onClick={() =>
                props.onOpenChat?.(
                  `Conecte no equipamento \`${qualified}\` (${selected.row.vendor}, ${selected.row.host}:${selected.row.port}) e me dê um diagnóstico rápido.`,
                )
              }
            >
              <MessageSquare size={13} strokeWidth={2} /> Chat
            </button>
          ) : null}
        </div>
      </header>

      <div className="inv-dash-tabs" role="tablist" aria-label="Visões do equipamento">
        {(
          [
            ["overview", "Visão Geral", Activity],
            ["logs", "Logs + IA", Sparkles],
            ["tools", "Ferramentas", Wrench],
            ["neighbors", "Vizinhos", Share2],
            ["backup", "Backup & Diff", GitCompare],
          ] as const
        ).map(([id, label, TabIcon]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={activeTab === id}
            className={"btn btn-sm " + (activeTab === id ? "btn-primary" : "btn-ghost")}
            onClick={() => openTab(id)}
          >
            <TabIcon size={13} strokeWidth={2} />
            <span>{label}</span>
          </button>
        ))}
      </div>

      {activeTab === "overview" && loading && !summary ? (
        <>
          <div className="pn-loading">
            <span className="spinner" /> Coletando interfaces, links uplinks, latência para internet, óptica DDM e BGP em tempo real…
          </div>
          <div className="inv-skel-grid">
            <div className="inv-skel-box" />
            <div className="inv-skel-box" />
            <div className="inv-skel-box" />
            <div className="inv-skel-box" />
          </div>
        </>
      ) : null}

      {activeTab === "overview" && error ? (
        <div className="toast bad" role="alert">
          <CircleAlert size={15} strokeWidth={2} />
          <span>{error}</span>
        </div>
      ) : null}

      {activeTab === "overview" && paths && paths.length > 0 ? (
        <section className="inv-dash-panel">
          <div className="inv-live-sec-head">
            <h4>
              <Route size={15} strokeWidth={2} /> Caminhos de Acesso ({paths.length})
            </h4>
            <button
              type="button"
              className="btn btn-sm btn-ghost"
              disabled={pathsLoading}
              onClick={probeAllPaths}
            >
              <RefreshCw size={12} strokeWidth={2} className={pathsLoading ? "inv-spin" : ""} />{" "}
              Testar caminhos
            </button>
          </div>
          <div className="inv-paths-grid">
            {paths.map((p) => {
              const tone = p.reachable === true ? "ok" : p.reachable === false ? "bad" : "warn";
              return (
                <div key={`${p.index}-${p.host}-${p.port}`} className={"inv-path-card " + (p.is_primary ? "primary" : "")}>
                  <div className="inv-path-top">
                    <div className="inv-path-name">
                      <span className={"inv-dash-led " + tone} />
                      <strong>{p.label}</strong>
                      {p.is_primary ? <span className="inv-chip">PRIMÁRIO</span> : null}
                      {p.jump_host ? <span className="inv-chip">via jump {p.jump_host}</span> : null}
                    </div>
                    <span className={"inv-rtt " + tone}>
                      {p.reachable === true
                        ? p.rtt_ms != null
                          ? `${p.rtt_ms} ms`
                          : "online"
                        : p.reachable === false
                          ? "offline"
                          : "salto"}
                    </span>
                  </div>
                  <div className="inv-path-foot">
                    <code>{p.host}:{p.port} ({p.transport})</code>
                    {!p.is_primary ? (
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={promotingIdx === p.index}
                        onClick={() => promoteFallback(p)}
                      >
                        <ArrowUpRight size={12} strokeWidth={2} />
                        {promotingIdx === p.index ? "Promovendo…" : "Promover para primário"}
                      </button>
                    ) : null}
                  </div>
                </div>
              );
            })}
          </div>
        </section>
      ) : null}

      {activeTab === "overview" && summary ? (
        <>
          <div className="inv-live-alerts">
            {summary.alerts.length > 0 ? (
              summary.alerts.map((a, idx) => (
                <div key={`${a.title}-${idx}`} className={"inv-live-alert " + a.severity}>
                  <CircleAlert size={16} strokeWidth={2} style={{ flex: "none", marginTop: 1 }} />
                  <div className="inv-live-alert-body">
                    <strong>{a.title}</strong>
                    <span>{a.detail}</span>
                  </div>
                </div>
              ))
            ) : summary.source !== "unavailable" ? (
              <div className="inv-live-alert ok">
                <CircleCheck size={16} strokeWidth={2} style={{ flex: "none", marginTop: 1 }} />
                <div className="inv-live-alert-body">
                  <strong>Tudo operacional</strong>
                  <span>Sem quedas de uplink, falhas BGP ou perda significativa detectadas agora.</span>
                </div>
              </div>
            ) : null}
            {summary.warnings.map((w, i) => (
              <div key={`w-${i}`} className="inv-live-alert warn">
                <CircleAlert size={15} strokeWidth={2} style={{ flex: "none", marginTop: 1 }} />
                <div className="inv-live-alert-body">
                  <strong>Observação</strong>
                  <span>{w}</span>
                </div>
              </div>
            ))}
          </div>

          <div className="inv-dash-kpis">
            <div className={"inv-dash-kpi " + inetTone}>
              <div className="inv-dash-kpi-head">
                <span className="inv-dash-kpi-lbl">
                  <Globe size={13} strokeWidth={2} /> Internet ({inet?.target ?? "1.1.1.1"})
                </span>
                {inet?.loss_pct != null ? (
                  <span className={"inv-live-pill " + (inet.loss_pct === 0 ? "ok" : "bad")}>
                    {inet.loss_pct}% perda
                  </span>
                ) : null}
              </div>
              <span className={"inv-dash-kpi-val " + inetTone}>{inetVal}</span>
              {rttMinPct != null && rttMaxPct != null && rttAvgPct != null ? (
                <div className="inv-rtt-bar" title={`min ${inet?.min_rtt_ms?.toFixed(1)} ms · avg ${inet?.avg_rtt_ms?.toFixed(1)} ms · max ${inet?.max_rtt_ms?.toFixed(1)} ms`}>
                  <div
                    className="inv-rtt-range"
                    style={{ left: `${rttMinPct}%`, width: `${Math.max(4, rttMaxPct - rttMinPct)}%` }}
                  />
                  <div className="inv-rtt-marker" style={{ left: `${rttAvgPct}%` }} />
                </div>
              ) : null}
              <span className="inv-dash-kpi-sub">
                {inet?.note
                  ? inet.note
                  : inet?.min_rtt_ms != null && inet?.max_rtt_ms != null
                    ? `Min ${inet.min_rtt_ms.toFixed(1)} · Max ${inet.max_rtt_ms.toFixed(1)} ms (do roteador)`
                    : "Ping direto a partir do equipamento"}
              </span>
            </div>

            <div className={"inv-dash-kpi " + uplinkTone}>
              <div className="inv-dash-kpi-head">
                <span className="inv-dash-kpi-lbl">
                  <Route size={13} strokeWidth={2} /> Links / Uplinks
                </span>
                {upTotal > 0 ? (
                  <span className={"inv-live-pill " + uplinkTone}>
                    {upOnline === upTotal ? "REDUNDÂNCIA OK" : "DEGRADADO"}
                  </span>
                ) : null}
              </div>
              <span className={"inv-dash-kpi-val " + uplinkTone}>
                {upTotal > 0 ? `${upOnline}/${upTotal} online` : "—"}
              </span>
              {upTotal > 0 ? (
                <div className="inv-kpi-dots">
                  {summary.uplinks.slice(0, 4).map((u) => (
                    <span key={u.name} className="inv-kpi-dot-chip" title={u.description ?? u.reason}>
                      <span className={"inv-dash-led " + (u.oper_up ? "ok" : "bad")} />
                      {u.name}
                    </span>
                  ))}
                </div>
              ) : (
                <span className="inv-dash-kpi-sub">Nenhum link WAN identificado automaticamente</span>
              )}
            </div>

            {summary.bgp ? (
              <div
                className={
                  "inv-dash-kpi " +
                  (summary.bgp.established_peers === summary.bgp.total_peers ? "ok" : "bad")
                }
              >
                <div className="inv-dash-kpi-head">
                  <span className="inv-dash-kpi-lbl">
                    <Network size={13} strokeWidth={2} /> BGP
                  </span>
                  {summary.bgp.local_as ? (
                    <span className="inv-chip">AS {summary.bgp.local_as}</span>
                  ) : null}
                </div>
                <span
                  className={
                    "inv-dash-kpi-val " +
                    (summary.bgp.established_peers === summary.bgp.total_peers ? "ok" : "bad")
                  }
                >
                  {summary.bgp.established_peers}/{summary.bgp.total_peers} Estab
                </span>
                <div className="inv-meter-track">
                  <div
                    className={
                      "inv-meter-fill " +
                      (summary.bgp.established_peers === summary.bgp.total_peers ? "ok" : "bad")
                    }
                    style={{
                      width: `${Math.round((summary.bgp.established_peers / Math.max(1, summary.bgp.total_peers)) * 100)}%`,
                    }}
                  />
                </div>
                <span className="inv-dash-kpi-sub">
                  {summary.bgp.total_prefixes_received.toLocaleString("pt-BR")} prefixos recebidos
                </span>
              </div>
            ) : null}

            <div className="inv-dash-kpi">
              <div className="inv-dash-kpi-head">
                <span className="inv-dash-kpi-lbl">
                  <Activity size={13} strokeWidth={2} /> Sistema & Interfaces
                </span>
                {summary.system.uptime ? <span className="inv-chip">Up {summary.system.uptime}</span> : null}
              </div>
              <span className="inv-dash-kpi-val">
                {summary.total_interfaces > 0
                  ? `${summary.up_interfaces}/${summary.total_interfaces} UP`
                  : "—"}
              </span>
              {summary.system.cpu_pct != null || summary.system.mem_pct != null ? (
                <div className="inv-meter-group">
                  {summary.system.cpu_pct != null ? (
                    <div className="inv-meter-row">
                      <div className="inv-meter-lbl">
                        <span>CPU</span>
                        <span>{summary.system.cpu_pct}%</span>
                      </div>
                      <div className="inv-meter-track">
                        <div
                          className={"inv-meter-fill " + usageTone(summary.system.cpu_pct)}
                          style={{ width: `${summary.system.cpu_pct}%` }}
                        />
                      </div>
                    </div>
                  ) : null}
                  {summary.system.mem_pct != null ? (
                    <div className="inv-meter-row">
                      <div className="inv-meter-lbl">
                        <span>Memória</span>
                        <span>{summary.system.mem_pct}%</span>
                      </div>
                      <div className="inv-meter-track">
                        <div
                          className={"inv-meter-fill " + usageTone(summary.system.mem_pct)}
                          style={{ width: `${summary.system.mem_pct}%` }}
                        />
                      </div>
                    </div>
                  ) : null}
                </div>
              ) : (
                <span className="inv-dash-kpi-sub">{summary.snmp.note}</span>
              )}
            </div>
          </div>

          {summary.snmp.needs_setup ? (
            <div className="inv-snmp-banner">
              <div className="inv-snmp-banner-text">
                <strong>SNMP somente-leitura não configurado neste equipamento:</strong> ative ou reaproveite uma comunidade RO para coletar Mbps em tempo real, CPU, memória e erros de porta sem abrir SSH toda vez.
              </div>
              {props.onOpenChat ? (
                <button
                  type="button"
                  className="btn btn-sm btn-primary"
                  onClick={() => props.onOpenChat?.(snmpPrompt)}
                >
                  Ativar SNMP RO (zerith*72) com IA
                </button>
              ) : null}
            </div>
          ) : null}

          <section className="inv-dash-panel">
            <div className="inv-live-sec-head">
              <h4>
                <Route size={15} strokeWidth={2} /> Links / Uplinks ({summary.uplinks.length})
              </h4>
            </div>
            {summary.uplinks.length === 0 ? (
              <div className="inv-dash-sub">Nenhuma rota padrão ou interface WAN detectada automaticamente.</div>
            ) : (
              <div className="inv-dash-uplinks">
                {summary.uplinks.map((u) => {
                  const spdLabel = formatSpeed(u.speed_mbps);
                  const rxBar =
                    u.rx_mbps != null && u.speed_mbps && u.speed_mbps > 0
                      ? Math.min(100, Math.max(2, (u.rx_mbps / u.speed_mbps) * 100))
                      : null;
                  const txBar =
                    u.tx_mbps != null && u.speed_mbps && u.speed_mbps > 0
                      ? Math.min(100, Math.max(2, (u.tx_mbps / u.speed_mbps) * 100))
                      : null;
                  return (
                    <div key={u.name} className={"inv-uplink-card" + (!u.oper_up ? " down" : "")}>
                      <div className="inv-uplink-top">
                        <div className="inv-uplink-name">
                          <span className={"inv-dash-led " + (u.oper_up ? "ok" : "bad")} />
                          <strong>{u.name}</strong>
                          {u.is_default_route ? <span className="inv-chip">ROTA PADRÃO</span> : null}
                          {spdLabel ? <span className="inv-chip">{spdLabel}</span> : null}
                        </div>
                        <span className={"inv-live-pill " + (u.oper_up ? "ok" : "bad")}>
                          {u.oper_up ? "ONLINE" : u.admin_up ? "OFFLINE" : "ADMIN DOWN"}
                        </span>
                      </div>
                      <div className="inv-uplink-desc">{u.description ?? u.reason}</div>
                      <div className="inv-live-meta-line">
                        {u.ip ? <code>IP {u.ip}</code> : null}
                        {u.gateway ? <code>GW {u.gateway}</code> : null}
                        {u.errors > 0 ? <span className="inv-rtt warn">{u.errors} erros</span> : null}
                      </div>
                      {u.rx_mbps != null || u.tx_mbps != null ? (
                        <div className="inv-meter-group">
                          {u.rx_mbps != null ? (
                            <div className="inv-meter-row">
                              <div className="inv-meter-lbl">
                                <span>RX</span>
                                <span>{u.rx_mbps.toFixed(2)} Mbps</span>
                              </div>
                              {rxBar != null ? (
                                <div className="inv-meter-track">
                                  <div className="inv-meter-fill rx" style={{ width: `${rxBar}%` }} />
                                </div>
                              ) : null}
                            </div>
                          ) : null}
                          {u.tx_mbps != null ? (
                            <div className="inv-meter-row">
                              <div className="inv-meter-lbl">
                                <span>TX</span>
                                <span>{u.tx_mbps.toFixed(2)} Mbps</span>
                              </div>
                              {txBar != null ? (
                                <div className="inv-meter-track">
                                  <div className="inv-meter-fill tx" style={{ width: `${txBar}%` }} />
                                </div>
                              ) : null}
                            </div>
                          ) : null}
                        </div>
                      ) : null}
                    </div>
                  );
                })}
              </div>
            )}
          </section>

          {summary.bgp ? (
            <section className="inv-dash-panel">
              <div className="inv-live-sec-head">
                <h4>
                  <Network size={15} strokeWidth={2} /> Sessões BGP & Prefixos Recebidos ({summary.bgp.established_peers}/{summary.bgp.total_peers})
                </h4>
                <span className="inv-chip">
                  Total: {summary.bgp.total_prefixes_received.toLocaleString("pt-BR")} prefixos
                </span>
              </div>
              <div className="inv-bgp-list">
                {summary.bgp.peers.map((p) => {
                  const pfxPct =
                    p.prefixes_received != null
                      ? Math.min(100, Math.max(4, Math.round((p.prefixes_received / maxBgpPrefixes) * 100)))
                      : null;
                  return (
                    <div key={p.ip} className={"inv-bgp-row" + (!p.established ? " down" : "")}>
                      <div className="inv-bgp-peer">
                        <span className={"inv-dash-led " + (p.established ? "ok" : "bad")} />
                        <code>{p.ip}</code>
                        {p.description ? <span className="inv-dash-os">{p.description}</span> : null}
                      </div>
                      <span className="inv-dash-sub">
                        {p.remote_as ? `AS ${p.remote_as}` : "AS —"}
                      </span>
                      <div>
                        <span className={"inv-live-pill " + (p.established ? "ok" : "bad")}>
                          {p.state}
                        </span>
                      </div>
                      <div className="inv-bgp-pfx">
                        <span>
                          {p.prefixes_received != null
                            ? `${p.prefixes_received.toLocaleString("pt-BR")} pfx`
                            : "—"}
                        </span>
                        {pfxPct != null ? (
                          <div className="inv-meter-track">
                            <div className="inv-meter-fill ok" style={{ width: `${pfxPct}%` }} />
                          </div>
                        ) : null}
                      </div>
                      <span className="inv-dash-os">{p.uptime ?? "—"}</span>
                    </div>
                  );
                })}
              </div>
            </section>
          ) : null}

          {summary.optics && summary.optics.length > 0 ? (
            <section className="inv-dash-panel">
              <div className="inv-live-sec-head">
                <h4>
                  <Gauge size={15} strokeWidth={2} /> Saúde Óptica DDM / SFP ({summary.optics.length})
                </h4>
              </div>
              <div className="inv-optics-grid">
                {summary.optics.map((o) => (
                  <div key={o.interface} className={"inv-optic-card " + o.status}>
                    <div className="inv-optic-top">
                      <strong>{o.interface}</strong>
                      <span className={"inv-live-pill " + (o.status === "danger" ? "bad" : o.status === "warn" ? "warn" : o.status === "ok" ? "ok" : "")}>
                        {o.status === "danger" ? "CRÍTICO" : o.status === "warn" ? "ATENUADO" : o.status === "ok" ? "NORMAL" : "SFP"}
                      </span>
                    </div>
                    <div className="inv-optic-metrics">
                      <span>RX: <code>{o.rx_dbm != null ? `${o.rx_dbm.toFixed(1)} dBm` : "—"}</code></span>
                      <span>TX: <code>{o.tx_dbm != null ? `${o.tx_dbm.toFixed(1)} dBm` : "—"}</code></span>
                      {o.temp_c != null ? <span>Temp: <code>{o.temp_c.toFixed(1)} °C</code></span> : null}
                    </div>
                    {o.note ? <div className="inv-dash-sub">{o.note}</div> : null}
                  </div>
                ))}
              </div>
            </section>
          ) : null}

          <section className="inv-dash-panel">
            <div className="inv-live-sec-head">
              <h4>
                <Activity size={15} strokeWidth={2} /> Principais Interfaces ({summary.up_interfaces}/{summary.total_interfaces} UP)
              </h4>
              {summary.interfaces.length > 0 ? (
                <div className="inv-filter-pills">
                  {(
                    [
                      ["top", "Principais"],
                      ["up", "UP"],
                      ...(issueCount > 0 ? ([["issues", `Problemas (${issueCount})`]] as const) : []),
                      ["all", `Todas (${summary.interfaces.length})`],
                    ] as const
                  ).map(([id, lbl]) => (
                    <button
                      key={id}
                      type="button"
                      className={"btn btn-sm " + (ifaceFilter === id ? "btn-primary" : "btn-ghost")}
                      onClick={() => setIfaceFilter(id)}
                    >
                      {lbl}
                    </button>
                  ))}
                </div>
              ) : null}
            </div>
            {filteredIfaces.length === 0 ? (
              <div className="inv-dash-sub">Nenhuma interface neste filtro.</div>
            ) : (
              <div className="inv-dash-ifaces">
                {filteredIfaces.map((iface) => {
                  const spdLabel = formatSpeed(iface.speed_mbps);
                  const traffic = formatRate(iface.rx_mbps, iface.tx_mbps);
                  const stateLbl = iface.oper_up ? "UP" : iface.admin_up ? "DOWN" : "ADM DOWN";
                  const stateCls = iface.oper_up ? "ok" : iface.admin_up ? "bad" : "";
                  const downIssue = iface.admin_up && !iface.oper_up;
                  return (
                    <div key={iface.name} className={"inv-iface-card" + (downIssue ? " down" : "")}>
                      <div className="inv-iface-top">
                        <div className="inv-iface-name">
                          <span className={"inv-dash-led " + (iface.oper_up ? "ok" : iface.admin_up ? "bad" : "")} />
                          <strong>{iface.name}</strong>
                          {iface.is_uplink ? <span className="inv-chip">UPLINK</span> : null}
                          {spdLabel ? <span className="inv-chip">{spdLabel}</span> : null}
                        </div>
                        <span className={"inv-live-pill " + stateCls}>{stateLbl}</span>
                      </div>
                      <div className="inv-live-meta-line">
                        {iface.description ? <span>{iface.description}</span> : null}
                        {iface.ip ? <code>{iface.ip}</code> : null}
                        {traffic ? <span>{traffic}</span> : null}
                        {iface.errors > 0 ? <span className="inv-rtt warn">{iface.errors} erros</span> : null}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </section>

          <div className="inv-live-foot">
            Resumo efêmero em tempo real (RAM) — nenhum dado de monitoramento é gravado em disco.
          </div>
        </>
      ) : null}

      {activeTab === "logs" ? (
        <section className="inv-dash-panel">
          <div className="inv-live-sec-head">
            <h4>
              <Sparkles size={15} strokeWidth={2} /> Últimos Logs & Análise com IA
            </h4>
            <div className="pn-inline">
              <button
                type="button"
                className="btn btn-sm btn-primary"
                disabled={logsLoading}
                onClick={() => loadLogs(true)}
              >
                <RefreshCw size={12} strokeWidth={2} className={logsLoading ? "inv-spin" : ""} />{" "}
                {logsLoading ? "Analisando…" : "Coletar & Resumir com IA"}
              </button>
            </div>
          </div>
          {logsErr ? (
            <div className="toast bad" role="alert">
              <CircleAlert size={15} strokeWidth={2} />
              <span>{logsErr}</span>
            </div>
          ) : null}
          {logsLoading && !logsRes ? (
            <div className="pn-loading">
              <span className="spinner" /> Coletando logs recentes e analisando com a IA…
            </div>
          ) : null}
          {logsRes ? (
            <div className="inv-logs-stack">
              <div className={"inv-ai-summary " + logsRes.severity}>
                <div className="inv-ai-head">
                  <div className="pn-inline">
                    <Sparkles size={14} strokeWidth={2} />
                    <strong>Diagnóstico de Logs</strong>
                    <span className={"inv-live-pill " + (logsRes.severity === "danger" ? "bad" : logsRes.severity === "warn" ? "warn" : "ok")}>
                      {logsRes.severity === "danger" ? "CRÍTICO" : logsRes.severity === "warn" ? "ATENÇÃO" : "NORMAL"}
                    </span>
                  </div>
                  <div className="pn-inline">
                    {logsRes.ai_model ? <span className="inv-chip">IA: {logsRes.ai_model}</span> : null}
                    <span className="inv-chip">{logsRes.lines.length} linhas · {logsRes.collected_ms} ms</span>
                  </div>
                </div>
                {logsRes.highlights.length > 0 ? (
                  <div className="inv-kpi-dots">
                    {logsRes.highlights.map((h, i) => (
                      <span key={i} className="inv-kpi-dot-chip">{h}</span>
                    ))}
                  </div>
                ) : null}
                {logsRes.ai_summary ? (
                  <pre className="inv-ai-text">{logsRes.ai_summary}</pre>
                ) : logsRes.ai_error ? (
                  <div className="inv-dash-sub">
                    Análise por IA indisponível ({logsRes.ai_error}). Sinais heurísticos acima.
                  </div>
                ) : null}
              </div>

              <div className="inv-log-box" aria-label="Logs brutos">
                {logsRes.lines.length === 0 ? (
                  <div className="inv-dash-sub">Nenhuma linha retornada pelo equipamento.</div>
                ) : (
                  logsRes.lines.map((line, i) => (
                    <div key={i} className={"inv-log-line " + logLineTone(line)}>
                      {line}
                    </div>
                  ))
                )}
              </div>
            </div>
          ) : null}
        </section>
      ) : null}

      {activeTab === "tools" ? (
        <div className="inv-tools-grid">
          <section className="inv-dash-panel">
            <div className="inv-live-sec-head">
              <h4>
                <Wifi size={15} strokeWidth={2} /> Sessões PPPoE / BNG
              </h4>
              <button
                type="button"
                className="btn btn-sm"
                disabled={pppoeLoading}
                onClick={runPppoe}
              >
                <RefreshCw size={12} strokeWidth={2} className={pppoeLoading ? "inv-spin" : ""} />{" "}
                {pppoeLoading ? "Consultando…" : "Consultar agora"}
              </button>
            </div>
            {pppoeErr ? <div className="toast bad">{pppoeErr}</div> : null}
            {pppoeRes ? (
              <div className="inv-pppoe-box">
                <div className="inv-pppoe-num">
                  <strong>{pppoeRes.active_sessions != null ? pppoeRes.active_sessions.toLocaleString("pt-BR") : "—"}</strong>
                  <span>sessões ativas ({pppoeRes.collected_ms} ms)</span>
                </div>
                {pppoeRes.raw_excerpt ? (
                  <pre className="inv-raw-pre">{pppoeRes.raw_excerpt}</pre>
                ) : null}
              </div>
            ) : (
              <div className="inv-dash-sub">
                Clique em "Consultar agora" para ler a contagem ao vivo de clientes PPPoE/BNG.
              </div>
            )}
          </section>

          <section className="inv-dash-panel">
            <div className="inv-live-sec-head">
              <h4>
                <Route size={15} strokeWidth={2} /> Traceroute saindo do equipamento
              </h4>
            </div>
            <form className="inv-trace-form" onSubmit={runTraceroute}>
              <input
                className="input"
                value={traceTarget}
                onChange={(e) => setTraceTarget(e.target.value)}
                placeholder="Ex.: 1.1.1.1 ou 8.8.8.8"
                aria-label="IP ou domínio de destino do traceroute"
              />
              <button type="submit" className="btn btn-sm btn-primary" disabled={traceLoading}>
                <Play size={12} strokeWidth={2} />{" "}
                {traceLoading ? "Rastreando…" : "Executar"}
              </button>
            </form>
            {traceErr ? <div className="toast bad">{traceErr}</div> : null}
            {traceRes ? (
              traceRes.hops.length > 0 ? (
                <div className="inv-trace-table">
                  {traceRes.hops.map((h) => (
                    <div key={`${h.hop}-${h.raw}`} className="inv-trace-row">
                      <span className="inv-trace-hop">#{h.hop}</span>
                      <code>{h.ip ?? "* * *"}</code>
                      <span className={"inv-rtt " + (h.ip ? (h.rtt_ms != null && h.rtt_ms > 100 ? "warn" : "ok") : "bad")}>
                        {h.rtt_ms != null ? `${h.rtt_ms.toFixed(1)} ms` : h.ip ? "ok" : "timeout"}
                      </span>
                    </div>
                  ))}
                </div>
              ) : (
                <pre className="inv-raw-pre">{traceRes.raw_output}</pre>
              )
            ) : null}
          </section>
        </div>
      ) : null}

      {activeTab === "neighbors" ? (
        <section className="inv-dash-panel">
          <div className="inv-live-sec-head">
            <h4>
              <Share2 size={15} strokeWidth={2} /> Vizinhos Descobertos (CDP / LLDP / MNDP)
            </h4>
            <button
              type="button"
              className="btn btn-sm"
              disabled={neighborsLoading}
              onClick={loadNeighbors}
            >
              <RefreshCw size={12} strokeWidth={2} className={neighborsLoading ? "inv-spin" : ""} />{" "}
              {neighborsLoading ? "Descobrindo…" : "Redescobrir"}
            </button>
          </div>
          {neighborsErr ? <div className="toast bad">{neighborsErr}</div> : null}
          {neighborsLoading && !neighborsRes ? (
            <div className="pn-loading">
              <span className="spinner" /> Consultando CDP / LLDP / vizinhos…
            </div>
          ) : null}
          {neighborsRes ? (
            neighborsRes.neighbors.length === 0 ? (
              <div className="inv-dash-sub">
                Nenhum vizinho CDP/LLDP/MNDP reportado ({neighborsRes.collected_ms} ms).
              </div>
            ) : (
              <div className="inv-neighbors-list">
                {neighborsRes.neighbors.map((n, idx) => {
                  const nBrand = n.inferred_vendor
                    ? detectVendorBrand(n.inferred_vendor, { name: n.remote_name, description: n.platform })
                    : detectVendorBrand("generic", { name: n.remote_name, description: n.platform });
                  const match = props.allDevices.find(
                    (it) =>
                      (n.ip && it.row.host.trim() === n.ip.trim()) ||
                      it.row.name.trim().toLowerCase() === n.remote_name.trim().toLowerCase() ||
                      (it.row.observed_hostname &&
                        it.row.observed_hostname.trim().toLowerCase() === n.remote_name.trim().toLowerCase()),
                  );
                  return (
                    <div key={`${n.local_interface}-${n.remote_name}-${idx}`} className="inv-neighbor-row">
                      <div className="inv-neighbor-main">
                        <div className={"inv-device-ico" + (nBrand ? ` brand-${nBrand}` : "")}>
                          {nBrand ? <VendorLogo brand={nBrand} size={17} /> : <Router size={15} strokeWidth={1.8} />}
                        </div>
                        <div className="inv-neighbor-meta">
                          <div className="inv-name-row">
                            <strong>{n.remote_name}</strong>
                            <span className="inv-chip">{n.protocol}</span>
                            {n.ip ? <code>{n.ip}</code> : null}
                          </div>
                          <span className="inv-desc">
                            Local: {n.local_interface}
                            {n.remote_interface ? ` → Remota: ${n.remote_interface}` : ""}
                            {n.platform ? ` · ${n.platform}` : ""}
                          </span>
                        </div>
                      </div>
                      <div className="inv-neighbor-act">
                        {match ? (
                          <button
                            type="button"
                            className="btn btn-sm btn-primary"
                            onClick={() => props.onSelectOther(match.client, match.row)}
                          >
                            <ArrowUpRight size={12} strokeWidth={2} /> Abrir painel
                          </button>
                        ) : (
                          <button
                            type="button"
                            className="btn btn-sm"
                            onClick={() => props.onOnboardNeighbor(n, selected.client)}
                          >
                            <Plus size={12} strokeWidth={2} /> Cadastrar
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            )
          ) : null}
        </section>
      ) : null}

      {activeTab === "backup" ? (
        <section className="inv-dash-panel">
          <div className="inv-live-sec-head">
            <h4>
              <Archive size={15} strokeWidth={2} /> Backup Instantâneo & Diff de Configuração
            </h4>
            <div className="pn-inline">
              <button
                type="button"
                className="btn btn-sm"
                onClick={() =>
                  void api
                    .inventoryBackupReveal(backupRes?.saved_path ?? diffRes?.previous_path ?? null)
                    .catch((e) => setBackupErr(String(e)))
                }
              >
                <FolderOpen size={12} strokeWidth={2} /> Abrir pasta
              </button>
              <button
                type="button"
                className="btn btn-sm"
                disabled={diffLoading || backupLoading}
                onClick={runDiffNow}
              >
                <GitCompare size={12} strokeWidth={2} />{" "}
                {diffLoading ? "Comparando…" : "Ver o que mudou"}
              </button>
              <button
                type="button"
                className="btn btn-sm btn-primary"
                disabled={backupLoading || diffLoading}
                onClick={runBackupNow}
              >
                <Archive size={12} strokeWidth={2} />{" "}
                {backupLoading ? "Capturando…" : "Backup agora"}
              </button>
            </div>
          </div>
          {backupErr ? <div className="toast bad">{backupErr}</div> : null}
          {backupRes ? (
            <div className="inv-backup-meta">
              <span className={"inv-live-pill " + (backupRes.changed ? "warn" : "ok")}>
                {!backupRes.had_previous
                  ? "Primeiro baseline salvo"
                  : backupRes.changed
                    ? "Mudanças detectadas vs anterior"
                    : "Sem mudanças desde o último backup"}
              </span>
              <span className="inv-chip">{formatBytes(backupRes.bytes)}</span>
              <span className="inv-chip">{backupRes.line_count} linhas</span>
              <span className="inv-chip">{backupRes.collected_ms} ms</span>
              <code className="inv-desc">{backupRes.history_path}</code>
            </div>
          ) : null}
          {diffRes ? (
            <div className="inv-backup-meta">
              <span className={"inv-live-pill " + (diffRes.changed ? "warn" : "ok")}>
                {diffRes.changed
                  ? `+${diffRes.added_lines} / -${diffRes.removed_lines} linhas alteradas`
                  : "Configuração idêntica ao último backup"}
              </span>
              <span className="inv-chip">{diffRes.collected_ms} ms</span>
            </div>
          ) : null}
          {(diffRes?.diff_text || backupRes?.diff_text) ? (
            <div className="inv-diff-box">
              {(diffRes?.diff_text ?? backupRes?.diff_text ?? "")
                .split(/\r?\n/)
                .map((line, i) => (
                  <div key={i} className={"inv-diff-line " + diffLineTone(line)}>
                    {line}
                  </div>
                ))}
            </div>
          ) : !backupLoading && !diffLoading ? (
            <div className="inv-dash-sub">
              Clique em <strong>Backup agora</strong> para capturar e versionar a configuração atual ou em{" "}
              <strong>Ver o que mudou</strong> para comparar ao vivo contra o último backup salvo.
            </div>
          ) : null}
        </section>
      ) : null}
    </div>
  );
}

function DeviceLine(props: {
  d: DeviceRow;
  client: string | null;
  selected?: boolean;
  pinned?: boolean;
  menuOpen: boolean;
  probe?: DeviceProbeResult;
  testing?: boolean;
  connecting?: boolean;
  onSelect: () => void;
  onTogglePin?: () => void;
  onTest: () => void;
  onConnect: () => void;
  onOpenInChat?: () => void;
  onToggleMenu: () => void;
  onCloseMenu: () => void;
  onSaved: (msg: string) => void;
  onError: (msg: string) => void;
  onEdit: () => void;
}) {
  const { d, menuOpen, probe, testing, connecting } = props;
  const lang = useLang();
  const [editingPass, setEditingPass] = useState(false);
  const Icon = roleIcon(d.role);
  const brand = detectVendorBrand(d.vendor, d);
  const displayVendor =
    (d.vendor === "generic" || d.vendor === "linux") && brand
      ? (inferVendorId(d) ?? d.vendor)
      : d.vendor;
  const addr = access(d);

  const reachable = probe ? probe.reachable : d.last_reachable ?? null;
  const rttMs = probe ? probe.rtt_ms : d.last_rtt_ms ?? null;
  const age = probe ? "agora" : formatAge(d.last_seen_at);
  const detailText = probe?.detail ?? d.last_detail ?? null;
  const isProbing = Boolean(testing && !probe);
  const showHostname =
    d.observed_hostname &&
    d.observed_hostname.trim().toLowerCase() !== d.name.trim().toLowerCase()
      ? d.observed_hostname
      : null;

  const statusTone = isProbing
    ? "testing"
    : reachable === true
      ? "ok"
      : reachable === false
        ? "bad"
        : "unknown";
  const statusTip = isProbing
    ? tr(lang, "Testando alcance...", "Checking reachability...")
    : reachable === true
      ? `Online${rttMs != null ? ` · ${rttMs} ms` : ""}${age ? ` (${age})` : ""}${d.detected_os ? ` · ${d.detected_os}` : ""}`
      : reachable === false
        ? `Offline${age ? ` (${age})` : ""}${detailText ? ` · ${detailText}` : ""}`
        : detailText || tr(lang, "Não verificado ainda — clique em Testar", "Not verified yet — click Test");

  const subParts = [d.detected_os, d.site, d.description].filter(Boolean);

  return (
    <div className={"inv-device-wrap" + (props.selected ? " selected" : "") + (menuOpen ? " menu-open" : "")}>
      <div className="inv-device">
        <div
          className="inv-device-left clickable"
          role="button"
          tabIndex={0}
          title={`Clique para abrir o resumo ao vivo de ${d.name}`}
          onClick={props.onSelect}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              props.onSelect();
            }
          }}
        >
          <div className={"inv-device-ico" + (brand ? ` brand-${brand}` : "")} title={statusTip}>
            {brand ? <VendorLogo brand={brand} size={19} /> : <Icon size={16} strokeWidth={1.8} />}
            <span className={"inv-dot " + statusTone} />
          </div>
          <div className="inv-device-main">
            <div className="inv-name-row">
              <strong>{d.name}</strong>
              {showHostname ? (
                <span
                  className="inv-real-host"
                  title={`Hostname real coletado: ${showHostname} (nome personalizado preservado)`}
                >
                  · {showHostname}
                </span>
              ) : null}
              <span className="inv-chip">{vendorLabel(displayVendor)}</span>
              {d.transport !== "ssh" ? (
                <span className="inv-chip">{d.transport.toUpperCase()}</span>
              ) : null}
              {(d.fallback_access?.length ?? 0) > 0 ? (
                <span
                  className="inv-chip fb"
                  title={`Acessos alternativos (fallback):\n${formatFallbackLines(d.fallback_access)}`}
                >
                  +{d.fallback_access?.length} fallback
                </span>
              ) : null}
              {isProbing ? (
                <span className="inv-rtt">{tr(lang, "testando…", "checking…")}</span>
              ) : reachable === true ? (
                <span className="inv-rtt ok" title={detailText ?? undefined}>
                  {rttMs != null ? `${rttMs} ms` : "online"}
                </span>
              ) : reachable === false ? (
                <span className="inv-rtt bad" title={detailText ?? undefined}>
                  offline
                </span>
              ) : detailText ? (
                <span className="inv-rtt warn" title={detailText}>
                  {d.jump_host ? "via jump" : d.transport === "serial" ? "serial" : tr(lang, "não verificado", "unverified")}
                </span>
              ) : null}
            </div>
            {subParts.length > 0 ? (
              <span className="inv-desc" title={subParts.join(" · ")}>
                {subParts.join(" · ")}
              </span>
            ) : null}
          </div>
        </div>
        <div className="inv-device-right">
          {d.jump_host ? (
            <span className="inv-jump-ico" title={`Salto SSH via ${d.jump_host}`}>
              <Route size={13} strokeWidth={2} />
            </span>
          ) : null}
          {d.secret_set === false ? (
            <span
              className="inv-secret-warn"
              title={`Sem senha no cofre (${d.secret_ref ?? "nenhuma"})`}
            >
              <KeyRound size={13} strokeWidth={2} />
            </span>
          ) : null}
          <code className="inv-access" title={`Endereço (${d.transport}): ${addr}`}>
            {addr}
          </code>
          <button
            type="button"
            className="btn btn-sm inv-connect-btn"
            disabled={connecting}
            title={tr(lang, `Abrir terminal conectado em ${d.name}`, `Open terminal connected to ${d.name}`)}
            onClick={props.onConnect}
          >
            <Terminal size={13} strokeWidth={2} />
            <span>{connecting ? tr(lang, "Abrindo…", "Opening…") : tr(lang, "Conectar", "Connect")}</span>
          </button>
          {props.onTogglePin ? (
            <button
              type="button"
              className={"icon-btn inv-star" + (props.pinned ? " on" : "")}
              title={props.pinned ? `Desafixar ${d.name}` : `Fixar ${d.name} no topo`}
              aria-label={props.pinned ? `Desafixar ${d.name}` : `Fixar ${d.name}`}
              onClick={props.onTogglePin}
            >
              <Star size={14} strokeWidth={2} fill={props.pinned ? "currentColor" : "none"} />
            </button>
          ) : null}
          <div className="inv-menu-anchor">
            {menuOpen ? (
              <div className="inv-menu-pop" role="menu" aria-label={`Ações de ${d.name}`}>
                <button
                  type="button"
                  role="menuitem"
                  className="inv-menu-item"
                  onClick={() => {
                    props.onCloseMenu();
                    props.onTest();
                  }}
                >
                  <Activity size={13} strokeWidth={2} />
                  <span>Testar</span>
                </button>
                {props.onOpenInChat ? (
                  <button
                    type="button"
                    role="menuitem"
                    className="inv-menu-item"
                    onClick={() => {
                      props.onCloseMenu();
                      props.onOpenInChat?.();
                    }}
                  >
                    <MessageSquare size={13} strokeWidth={2} />
                    <span>Abrir no chat</span>
                  </button>
                ) : null}
                <button
                  type="button"
                  role="menuitem"
                  className="inv-menu-item"
                  onClick={() => {
                    props.onCloseMenu();
                    props.onEdit();
                  }}
                >
                  <Pencil size={13} strokeWidth={2} />
                  <span>Editar</span>
                </button>
                {d.secret_ref ? (
                  <button
                    type="button"
                    role="menuitem"
                    className="inv-menu-item"
                    title={`Grava na entrada do cofre "${d.secret_ref}"`}
                    onClick={() => {
                      props.onCloseMenu();
                      setEditingPass((v) => !v);
                    }}
                  >
                    <KeyRound size={13} strokeWidth={2} />
                    <span>{d.secret_set ? "Trocar senha" : "Definir senha"}</span>
                  </button>
                ) : null}
                <button
                  type="button"
                  role="menuitem"
                  className="inv-menu-item"
                  title="Copiar endereço de acesso"
                  onClick={() => {
                    props.onCloseMenu();
                    if (navigator.clipboard?.writeText) {
                      void navigator.clipboard
                        .writeText(addr)
                        .then(() => props.onSaved(`Acesso de ${d.name} copiado.`))
                        .catch(() => props.onError("Não foi possível copiar para a área de transferência."));
                    }
                  }}
                >
                  <Copy size={13} strokeWidth={2} />
                  <span>Copiar</span>
                </button>
                <button
                  type="button"
                  role="menuitem"
                  className="inv-menu-item danger"
                  title="Remover do inventário (a senha continua no cofre)"
                  onClick={async () => {
                    props.onCloseMenu();
                    if (
                      !(await askConfirm({
                        title: "Remover equipamento",
                        message: `Remover ${d.name} do inventário? A senha continua no cofre.`,
                        confirmLabel: "Remover",
                        danger: true,
                      }))
                    )
                      return;
                    try {
                      await api.inventoryRemove(props.client, d.name);
                      props.onSaved(`${d.name} removido do inventário.`);
                    } catch (e) {
                      props.onError(String(e));
                    }
                  }}
                >
                  <Trash2 size={13} strokeWidth={2} />
                  <span>Remover</span>
                </button>
              </div>
            ) : null}
            <button
              type="button"
              className={"icon-btn inv-kebab" + (menuOpen ? " on" : "")}
              aria-label={`Ações para ${d.name}`}
              aria-haspopup="menu"
              aria-expanded={menuOpen}
              title="Opções do equipamento"
              onClick={props.onToggleMenu}
            >
              <MoreHorizontal size={16} strokeWidth={2} />
            </button>
          </div>
        </div>
      </div>
      {editingPass ? (
        <PasswordForm
          d={d}
          client={props.client}
          onDone={(msg) => {
            setEditingPass(false);
            props.onSaved(msg);
          }}
          onError={props.onError}
          onCancel={() => setEditingPass(false)}
        />
      ) : null}
    </div>
  );
}

export function InventoryTab(props: { onOpenInChat?: (prompt: string) => void } = {}) {
  const lang = useLang();
  const [groups, setGroups] = useState<ClientGroup[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [statusFilter, setStatusFilter] = useState<"all" | "online" | "offline" | "missing">("all");
  const [brandFilter, setBrandFilter] = useState<VendorBrand | "all">("all");
  const [roleFilter, setRoleFilter] = useState<string>("all");
  const [pinnedKeys, setPinnedKeys] = useState<Set<string>>(loadPinnedKeys);
  const [fleetChecks, setFleetChecks] = useState<Record<string, ClientFleetCheck>>({});
  const [fleetLoading, setFleetLoading] = useState<Set<string>>(new Set());
  const [closed, setClosed] = useState<Set<string>>(new Set());
  const [notice, setNotice] = useState<string | null>(null);
  const [invView, setInvView] = useState<"devices" | "backups" | "events">("devices");
  const [nocEvents, setNocEvents] = useState<NetEventRow[] | null>(null);
  const [nocAlertsOnly, setNocAlertsOnly] = useState(false);
  const [nocLoading, setNocLoading] = useState(false);
  const loadNocEvents = useCallback((alertsOnly: boolean) => {
    setNocLoading(true);
    void api
      .inventoryNetEvents(150, alertsOnly)
      .then((res) => setNocEvents(res))
      .catch((e) => setError(String(e)))
      .finally(() => setNocLoading(false));
  }, []);
  useEffect(() => {
    if (invView === "events") {
      loadNocEvents(nocAlertsOnly);
    }
  }, [invView, nocAlertsOnly, loadNocEvents]);
  const [editor, setEditor] = useState<DeviceForm | null>(null);
  const [importOpen, setImportOpen] = useState(false);
  const [defaultsClient, setDefaultsClient] = useState<string | null>(null);
  const [probes, setProbes] = useState<Record<string, DeviceProbeResult>>({});
  const [testingKeys, setTestingKeys] = useState<Set<string>>(new Set());
  const [connectingKey, setConnectingKey] = useState<string | null>(null);
  const [openMenu, setOpenMenu] = useState<string | null>(null);
  const [selectedDevice, setSelectedDevice] = useState<{
    client: string | null;
    name: string;
    row: DeviceRow;
  } | null>(null);
  const [liveSummary, setLiveSummary] = useState<DeviceLiveSummary | null>(null);
  const [liveLoading, setLiveLoading] = useState(false);
  const [liveError, setLiveError] = useState<string | null>(null);
  const liveReqRef = useRef(0);
  const autoProbedRef = useRef(false);

  const loadLiveSummary = useCallback((client: string | null, name: string) => {
    const reqId = ++liveReqRef.current;
    setLiveLoading(true);
    setLiveError(null);
    void api
      .inventoryLiveSummary(client, name)
      .then((res) => {
        if (liveReqRef.current !== reqId) return;
        setLiveSummary(res);
      })
      .catch((e) => {
        if (liveReqRef.current !== reqId) return;
        setLiveError(String(e));
      })
      .finally(() => {
        if (liveReqRef.current === reqId) setLiveLoading(false);
      });
  }, []);

  const selectDevice = useCallback(
    (client: string | null, row: DeviceRow) => {
      setSelectedDevice({ client, name: row.name, row });
      setLiveSummary(null);
      loadLiveSummary(client, row.name);
    },
    [loadLiveSummary],
  );

  const openTerminal = async (client: string | null, name: string, trackKey: string) => {
    setConnectingKey(trackKey);
    try {
      const msg = await api.inventoryOpenTerminal(client, name);
      setNotice(msg);
    } catch (e) {
      setError(String(e));
    } finally {
      setConnectingKey(null);
    }
  };

  const runProbe = useCallback(
    async (client: string | null, name: string | null, trackKey: string, silent = false) => {
      if (trackKey === "*") {
        setProbes({});
      }
      setTestingKeys((prev) => new Set(prev).add(trackKey));
      try {
        const results = await api.inventoryTest(client, name);
        if (!Array.isArray(results)) return;
        setProbes((prev) => {
          const next = { ...prev };
          for (const r of results) {
            next[deviceKey(r.client, r.name)] = r;
          }
          return next;
        });
        if (!silent && results.length > 0) {
          const up = results.filter((r) => r.reachable === true).length;
          const down = results.filter((r) => r.reachable === false).length;
          const unverified = results.length - up - down;
          setNotice(
            results.length === 1
              ? results[0].detail
              : unverified > 0
                ? `Teste: ${up} online, ${down} offline, ${unverified} não verificável(eis).`
                : `Teste de conexão: ${up}/${results.length} online.`,
          );
        }
      } catch (e) {
        if (!silent) setError(String(e));
      } finally {
        setTestingKeys((prev) => {
          const next = new Set(prev);
          next.delete(trackKey);
          return next;
        });
      }
    },
    [],
  );

  const refreshVpnStatus = useCallback((force = false) => {
    void api
      .inventoryVpnStatus(force)
      .then((entries) => {
        if (!Array.isArray(entries)) return;
        setGroups((prev) => {
          if (!prev) return prev;
          return prev.map((g) => {
            const cKey = (g.client ?? "").trim().toLowerCase();
            const hit = entries.find(
              (e) => (e.client ?? "").trim().toLowerCase() === cKey,
            );
            return hit ? { ...g, vpn_status: hit.vpn_status } : g;
          });
        });
      })
      .catch(() => undefined);
  }, []);

  const load = useCallback(() => {
    setError(null);
    api
      .inventoryList()
      .then((list) => {
        setGroups(list);
        if (list.some((g) => !g.vpn_status)) {
          refreshVpnStatus(false);
        }
        if (!autoProbedRef.current && list.some((g) => g.devices.length > 0)) {
          const now = Math.floor(Date.now() / 1000);
          const stale = list.some((g) =>
            g.devices.some((d) => !d.last_seen_at || now - d.last_seen_at > 60),
          );
          if (stale) {
            autoProbedRef.current = true;
            void runProbe(null, null, "*", true);
          }
        }
      })
      .catch((e) => setError(String(e)));
  }, [refreshVpnStatus, runProbe]);

  useEffect(() => {
    const offPromise = onInventoryProbe((res) => {
      setProbes((prev) => ({
        ...prev,
        [deviceKey(res.client, res.name)]: res,
      }));
    });
    return () => {
      void offPromise.then((u) => u());
    };
  }, []);

  useEffect(load, [load]);

  useEffect(() => {
    if (!openMenu) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (!target?.closest?.(".inv-menu-anchor")) {
        setOpenMenu(null);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpenMenu(null);
    };
    document.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [openMenu]);

  useEffect(() => {
    if (!selectedDevice || openMenu) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        liveReqRef.current++;
        setSelectedDevice(null);
        setLiveSummary(null);
        setLiveError(null);
        setLiveLoading(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [selectedDevice, openMenu]);

  const togglePin = useCallback((client: string | null, name: string) => {
    const key = deviceKey(client, name);
    setPinnedKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      savePinnedKeys(next);
      return next;
    });
  }, []);

  const runFleetCheck = useCallback((groupName: string, client: string | null) => {
    setFleetLoading((prev) => new Set(prev).add(groupName));
    void api
      .inventoryClientFleetCheck(client)
      .then((res) => {
        setFleetChecks((prev) => ({ ...prev, [groupName]: res }));
      })
      .catch((e) => setError(String(e)))
      .finally(() => {
        setFleetLoading((prev) => {
          const next = new Set(prev);
          next.delete(groupName);
          return next;
        });
      });
  }, []);

  const shown = useMemo(() => {
    if (!groups) return [];
    const effectiveReach = (d: DeviceRow, client: string | null) => {
      const p = probes[deviceKey(client, d.name)];
      return p ? p.reachable : d.last_reachable ?? null;
    };
    return groups
      .map((g) => {
        const name = g.client ?? NO_CLIENT;
        return {
          name,
          client: g.client,
          default_user: g.default_user,
          default_jump_host: g.default_jump_host,
          default_vpn: g.default_vpn,
          default_secret_ref: g.default_secret_ref,
          default_secret_set: g.default_secret_set,
          vpn_status: g.vpn_status,
          allDevices: g.devices,
          devices: g.devices.filter((d) => {
            if (!matches(d, name, query.trim())) return false;
            if (brandFilter !== "all" && detectVendorBrand(d.vendor, d) !== brandFilter) return false;
            if (roleFilter !== "all" && d.role !== roleFilter) return false;
            const r = effectiveReach(d, g.client);
            if (statusFilter === "online") return r === true;
            if (statusFilter === "offline") return r === false;
            if (statusFilter === "missing") return d.secret_set === false;
            return true;
          }),
        };
      })
      .filter((g) => g.devices.length);
  }, [groups, query, statusFilter, brandFilter, roleFilter, probes]);

  const allFlatDevices = useMemo(() => {
    const out: { client: string | null; row: DeviceRow }[] = [];
    for (const g of groups ?? []) {
      for (const row of g.devices) out.push({ client: g.client, row });
    }
    return out;
  }, [groups]);

  const availableBrands = useMemo(() => {
    const counts = new Map<VendorBrand, number>();
    for (const g of groups ?? []) {
      for (const d of g.devices) {
        const b = detectVendorBrand(d.vendor, d);
        if (b) counts.set(b, (counts.get(b) ?? 0) + 1);
      }
    }
    return [...counts.entries()].sort((a, b) => b[1] - a[1]);
  }, [groups]);

  const pinnedDevices = useMemo(() => {
    if (pinnedKeys.size === 0) return [];
    const list: { client: string | null; groupName: string; row: DeviceRow }[] = [];
    for (const g of shown) {
      for (const d of g.devices) {
        if (pinnedKeys.has(deviceKey(g.client, d.name))) {
          list.push({ client: g.client, groupName: g.name, row: d });
        }
      }
    }
    return list;
  }, [shown, pinnedKeys]);

  const existingKeys = useMemo(() => {
    const keys = new Set<string>();
    for (const g of groups ?? []) {
      for (const d of g.devices) keys.add(deviceKey(g.client, d.name));
    }
    return keys;
  }, [groups]);

  if (!groups && error)
    return (
      <div className="page pn">
        <div className="toast bad" role="alert">
          <CircleAlert size={16} strokeWidth={1.75} />
          <span>{error}</span>
          <button type="button" className="btn btn-sm" onClick={load}>
            <RefreshCw size={14} strokeWidth={2} /> Tentar de novo
          </button>
        </div>
      </div>
    );
  if (!groups)
    return (
      <div className="pn-loading">
        <span className="spinner" /> Lendo o inventário…
      </div>
    );

  const total = groups.reduce((n, g) => n + g.devices.length, 0);
  const missing = groups.reduce((n, g) => n + g.devices.filter((d) => d.secret_set === false).length, 0);
  const onlineCount = groups.reduce(
    (n, g) =>
      n +
      g.devices.filter((d) => {
        const p = probes[deviceKey(g.client, d.name)];
        return (p ? p.reachable : d.last_reachable) === true;
      }).length,
    0,
  );
  const offlineCount = groups.reduce(
    (n, g) =>
      n +
      g.devices.filter((d) => {
        const p = probes[deviceKey(g.client, d.name)];
        return (p ? p.reachable : d.last_reachable) === false;
      }).length,
    0,
  );
  const clients = groups.filter((g) => g.client).length;
  const testingAll = testingKeys.has("*");
  const toggle = (name: string) =>
    setClosed((prev) => {
      const next = new Set(prev);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });

  const selectedKey = selectedDevice
    ? deviceKey(selectedDevice.client, selectedDevice.name)
    : null;

  return (
    <div className="inv-layout">
      {selectedDevice ? (
        <DeviceLiveDashboard
          selected={selectedDevice}
          summary={liveSummary}
          loading={liveLoading}
          error={liveError}
          pinned={pinnedKeys.has(deviceKey(selectedDevice.client, selectedDevice.name))}
          allDevices={allFlatDevices}
          onTogglePin={() => togglePin(selectedDevice.client, selectedDevice.name)}
          onBack={() => {
            liveReqRef.current++;
            setSelectedDevice(null);
            setLiveSummary(null);
            setLiveError(null);
            setLiveLoading(false);
          }}
          onRefresh={() => loadLiveSummary(selectedDevice.client, selectedDevice.name)}
          onConnect={() =>
            void openTerminal(
              selectedDevice.client,
              selectedDevice.name,
              deviceKey(selectedDevice.client, selectedDevice.name),
            )
          }
          onSelectOther={(c, row) => selectDevice(c, row)}
          onOnboardNeighbor={(n, parentClient) => {
            const cleanName = n.remote_name
              .trim()
              .replace(/[^a-zA-Z0-9._-]+/g, "-")
              .replace(/^-+|-+$/g, "") || (n.ip ?? "vizinho");
            const draft = emptyForm(parentClient);
            draft.name = cleanName;
            draft.host = n.ip ?? "";
            draft.vendor = n.inferred_vendor ?? "generic";
            draft.description = `Descoberto via ${n.protocol} em ${selectedDevice.name} (${n.local_interface}${n.platform ? ` · ${n.platform}` : ""})`;
            liveReqRef.current++;
            setSelectedDevice(null);
            setLiveSummary(null);
            setEditor(draft);
          }}
          onPromotedPath={() => {
            setNotice("Caminho de fallback promovido a primário.");
            load();
          }}
          onOpenChat={props.onOpenInChat}
        />
      ) : (
      <div className="page pn">
      <div className="inv-mode-bar">
        <div className="inv-filter-pills" role="tablist" aria-label="Área do Inventário">
          <button
            type="button"
            role="tab"
            aria-selected={invView === "devices"}
            className={"btn btn-sm " + (invView === "devices" ? "btn-primary" : "btn-ghost")}
            onClick={() => setInvView("devices")}
          >
            <Server size={13} strokeWidth={2} />
            <span>{tr(lang, `Equipamentos (${total})`, `Devices (${total})`)}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={invView === "backups"}
            className={"btn btn-sm " + (invView === "backups" ? "btn-primary" : "btn-ghost")}
            onClick={() => setInvView("backups")}
          >
            <Archive size={13} strokeWidth={2} />
            <span>{tr(lang, "Central de Backups", "Backups Center")}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={invView === "events"}
            className={"btn btn-sm " + (invView === "events" ? "btn-primary" : "btn-ghost")}
            onClick={() => setInvView("events")}
          >
            <Activity size={13} strokeWidth={2} />
            <span>{tr(lang, "Eventos NOC", "NOC Events")}</span>
          </button>
        </div>
      </div>

      {invView === "events" ? (
        <div className="pn" style={{ gap: 12 }}>
          <div className="pn-toolbar">
            <span className="pn-hint">
              {tr(
                lang,
                "Syslog (UDP 514) e SNMP Traps (UDP 162) coletados por `zerith daemon` em net_events.jsonl.",
                "Syslog (UDP 514) and SNMP Traps (UDP 162) captured by `zerith daemon` in net_events.jsonl.",
              )}
            </span>
            <span className="pn-spacer" />
            <button
              type="button"
              className={"btn btn-sm " + (nocAlertsOnly ? "btn-primary" : "btn-ghost")}
              onClick={() => setNocAlertsOnly((v) => !v)}
            >
              {tr(lang, "Apenas alertas críticos", "Critical alerts only")}
            </button>
            <button
              type="button"
              className="btn btn-sm"
              disabled={nocLoading}
              onClick={() => loadNocEvents(nocAlertsOnly)}
            >
              <RefreshCw size={13} strokeWidth={2} className={nocLoading ? "inv-spin" : ""} />{" "}
              {tr(lang, "Atualizar", "Refresh")}
            </button>
          </div>
          {!nocEvents && nocLoading ? (
            <div className="pn-loading">
              <span className="spinner" /> {tr(lang, "Lendo eventos NOC…", "Reading NOC events…")}
            </div>
          ) : !nocEvents || nocEvents.length === 0 ? (
            <Card
              title={tr(lang, "Nenhum evento NOC registrado", "No NOC events recorded")}
              icon={Activity}
              description={tr(
                lang,
                "Inicie o receptor com `zerith daemon` para capturar Syslog e SNMP Traps em tempo real.",
                "Start the listener with `zerith daemon` to capture live Syslog and SNMP Traps.",
              )}
            >
              <span className="pn-hint">
                {tr(
                  lang,
                  "Os eventos chegam automaticamente em net_events.jsonl com detecção de quedas BGP/OSPF/OLT.",
                  "Events stream into net_events.jsonl with BGP/OSPF/OLT outage detection.",
                )}
              </span>
            </Card>
          ) : (
            <div className="pn-list">
              {nocEvents.map((ev, i) => (
                <Card
                  key={`${ev.ts_ms}-${ev.source}-${i}`}
                  title={`${ev.source} · ${ev.summary}`}
                  icon={Activity}
                  description={`${new Date(ev.ts_ms).toLocaleString()} · ${ev.kind}`}
                  actions={
                    <div className="pn-inline">
                      <span className={"badge " + (ev.alert ? "bad" : "")}>
                        <span className={"dot " + (ev.alert ? "bad" : "")} />
                        {ev.severity}
                      </span>
                      {props.onOpenInChat ? (
                        <button
                          type="button"
                          className="btn btn-sm btn-ghost"
                          onClick={() =>
                            props.onOpenInChat?.(
                              `Investigue este evento NOC (${ev.kind} de ${ev.source}, severidade ${ev.severity}): ${ev.summary}\nRaw: ${ev.raw}`,
                            )
                          }
                        >
                          <MessageSquare size={13} strokeWidth={2} />
                          {tr(lang, "Investigar no Chat", "Investigate in Chat")}
                        </button>
                      ) : null}
                    </div>
                  }
                >
                  {ev.raw && ev.raw !== ev.summary ? (
                    <pre className="mono" style={{ margin: 0, fontSize: 11.5, whiteSpace: "pre-wrap", opacity: 0.85 }}>
                      {ev.raw}
                    </pre>
                  ) : null}
                </Card>
              ))}
            </div>
          )}
        </div>
      ) : invView === "backups" ? (
        <BackupsCenter
          onOpenDevicePanel={(c, n) => {
            const hit = allFlatDevices.find(
              (it) =>
                (it.client ?? "").trim().toLowerCase() === (c ?? "").trim().toLowerCase() &&
                it.row.name.trim().toLowerCase() === n.trim().toLowerCase(),
            );
            if (hit) {
              setInvView("devices");
              selectDevice(hit.client, hit.row);
            }
          }}
        />
      ) : (
      <>
      {error ? (
        <div className="toast bad" role="alert">
          <CircleAlert size={16} strokeWidth={1.75} />
          <span>{error}</span>
          <button type="button" className="icon-btn" aria-label="Fechar aviso" onClick={() => setError(null)}>
            <X size={14} strokeWidth={2} />
          </button>
        </div>
      ) : null}
      {notice ? (
        <div className="toast" role="status">
          <CircleCheck size={16} strokeWidth={1.75} />
          <span>{notice}</span>
          <button type="button" className="icon-btn" aria-label="Fechar aviso" onClick={() => setNotice(null)}>
            <X size={14} strokeWidth={2} />
          </button>
        </div>
      ) : null}
      <div className="pn-stats">
        <Stat icon={Server} value={String(total)} label={tr(lang, "Equipamentos", "Devices")} tone="accent" />
        <Stat icon={Building2} value={String(clients)} label={tr(lang, "Clientes", "Clients")} />
        <Stat
          icon={Wifi}
          value={`${onlineCount}/${total}`}
          label={tr(lang, "Online (checados)", "Online (checked)")}
          tone={offlineCount > 0 ? undefined : onlineCount > 0 ? "ok" : undefined}
        />
      </div>

      <div className="pn-toolbar">
        <label className="pn-affix">
          <span className="pn-affix-icon">
            <Search size={16} strokeWidth={1.75} />
          </span>
          <input
            className="input"
            value={query}
            placeholder={tr(lang, "Buscar cliente, nome, IP, fabricante ou OS", "Search client, name, IP, vendor, or OS")}
            aria-label={tr(lang, "Buscar no inventário", "Search inventory")}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        <div className="inv-filter-pills" role="group" aria-label={tr(lang, "Filtrar por estado", "Filter by status")}>
          {(
            [
              ["all", tr(lang, `Todos (${total})`, `All (${total})`)],
              ["online", `Online (${onlineCount})`],
              ["offline", `Offline (${offlineCount})`],
              ...(missing > 0 ? ([["missing", tr(lang, `Sem senha (${missing})`, `No password (${missing})`)]] as const) : []),
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              className={"btn btn-sm " + (statusFilter === id ? "btn-primary" : "btn-ghost")}
              onClick={() => setStatusFilter(id)}
            >
              {label}
            </button>
          ))}
        </div>
        <span className="pn-spacer" />
        {total > 0 ? (
          <button
            type="button"
            className="btn btn-sm"
            disabled={testingAll}
            onClick={() => void runProbe(null, null, "*")}
            title={tr(lang, "Testa alcance TCP/SSH de todos os equipamentos", "Check TCP/SSH reachability for all devices")}
          >
            <Activity size={14} strokeWidth={2} className={testingAll ? "inv-spin" : ""} />{" "}
            {testingAll ? tr(lang, "Verificando…", "Checking…") : tr(lang, "Testar tudo", "Test all")}
          </button>
        ) : null}
        <button type="button" className="btn btn-sm" onClick={() => setImportOpen((v) => !v)}>
          <Upload size={14} strokeWidth={2} /> {tr(lang, "Importar", "Import")}
        </button>
        <button
          type="button"
          className="btn btn-sm"
          onClick={() => {
            load();
            refreshVpnStatus(true);
          }}
          title={tr(lang, "Recarregar inventário e VPN", "Reload inventory and VPN")}
        >
          <RefreshCw size={14} strokeWidth={2} />
        </button>
        <button type="button" className="btn btn-sm btn-primary" onClick={() => setEditor(emptyForm(null))}>
          <Plus size={14} strokeWidth={2} /> {tr(lang, "Novo", "New")}
        </button>
      </div>

      {availableBrands.length > 0 ? (
        <div className="inv-subfilters">
          <div className="inv-brand-pills" role="group" aria-label={tr(lang, "Filtrar por fabricante", "Filter by vendor")}>
            <button
              type="button"
              className={"btn btn-sm " + (brandFilter === "all" ? "btn-primary" : "btn-ghost")}
              onClick={() => setBrandFilter("all")}
            >
              {tr(lang, "Todas marcas", "All vendors")}
            </button>
            {availableBrands.map(([b, cnt]) => (
              <button
                key={b}
                type="button"
                className={"btn btn-sm inv-brand-pill " + (brandFilter === b ? "btn-primary" : "btn-ghost")}
                onClick={() => setBrandFilter((cur) => (cur === b ? "all" : b))}
              >
                <span className={`inv-brand-dot brand-${b}`}>
                  <VendorLogo brand={b} size={13} />
                </span>
                <span>{BRAND_FILTER_LABELS[b]} ({cnt})</span>
              </button>
            ))}
          </div>
          <select
            className="input inv-role-select"
            value={roleFilter}
            aria-label={tr(lang, "Filtrar por função", "Filter by role")}
            onChange={(e) => setRoleFilter(e.target.value)}
          >
            {Object.keys(ROLE_FILTER_LABELS).map((k) => (
              <option key={k} value={k}>
                {roleFilterLabel(k, lang)}
              </option>
            ))}
          </select>
        </div>
      ) : null}

      {pinnedDevices.length > 0 ? (
        <section className="card inv-pinned-card">
          <header className="inv-group-head">
            <div className="inv-group-toggle" style={{ cursor: "default" }}>
              <span className="inv-client-avatar inv-pin-avatar" aria-hidden="true">
                <Star size={16} strokeWidth={2} fill="currentColor" />
              </span>
              <div className="inv-group-heading">
                <div className="inv-group-title-row">
                  <h3>{tr(lang, "Fixados / Críticos", "Pinned / Critical")}</h3>
                  <span className="inv-group-count">
                    {pinnedDevices.length}{" "}
                    {pinnedDevices.length === 1
                      ? tr(lang, "equipamento", "device")
                      : tr(lang, "equipamentos", "devices")}
                  </span>
                </div>
                <div className="inv-group-meta">
                  <span className="inv-group-pill muted">
                    {tr(lang, "acesso rápido ao topo", "pinned for quick access")}
                  </span>
                </div>
              </div>
            </div>
          </header>
          <div className="card-rows inv-group-body">
            <div className="inv-list">
              {pinnedDevices.map(({ client, groupName, row }) => {
                const key = `pin/${groupName}/${row.name}`;
                const pKey = deviceKey(client, row.name);
                const qualified = client ? `${client}/${row.name}` : row.name;
                return (
                  <DeviceLine
                    key={key}
                    d={row}
                    client={client}
                    pinned
                    selected={selectedKey === pKey}
                    menuOpen={openMenu === key}
                    probe={probes[pKey]}
                    testing={testingKeys.has(pKey)}
                    connecting={connectingKey === pKey}
                    onSelect={() => selectDevice(client, row)}
                    onTogglePin={() => togglePin(client, row.name)}
                    onTest={() => void runProbe(client, row.name, pKey)}
                    onConnect={() => void openTerminal(client, row.name, pKey)}
                    onOpenInChat={
                      props.onOpenInChat
                        ? () =>
                            props.onOpenInChat?.(
                              `Conecte no equipamento \`${qualified}\` (${row.vendor}, ${row.host}:${row.port}) e me dê um diagnóstico rápido.`,
                            )
                        : undefined
                    }
                    onToggleMenu={() => setOpenMenu((cur) => (cur === key ? null : key))}
                    onCloseMenu={() => setOpenMenu(null)}
                    onSaved={(msg) => {
                      setNotice(msg);
                      load();
                    }}
                    onError={setError}
                    onEdit={() => setEditor(formOf(row, client))}
                  />
                );
              })}
            </div>
          </div>
        </section>
      ) : null}

      {importOpen ? (
        <ImportPanel
          existingKeys={existingKeys}
          onClose={() => setImportOpen(false)}
          onError={setError}
          onDone={(msg) => {
            setImportOpen(false);
            setNotice(msg);
            load();
          }}
        />
      ) : null}

      {editor ? (
        <DeviceEditor
          key={editor.previous ? editor.previous.join("/") : `novo-${editor.client ?? ""}`}
          initial={editor}
          onCancel={() => setEditor(null)}
          onError={setError}
          onDone={(msg) => {
            setEditor(null);
            setNotice(msg);
            load();
          }}
        />
      ) : null}

      {total === 0 ? (
        <EmptyState
          icon={Network}
          title="Inventário vazio"
          text='Peça ao agente: "cadastre no inventário o roteador X do cliente Y". Ele grava em inventory.toml e a senha vai para o cofre.'
        />
      ) : shown.length === 0 ? (
        <EmptyState
          icon={SearchX}
          title={tr(lang, "Nada encontrado", "Nothing found")}
          text={tr(lang, "Nenhum equipamento casa com o filtro atual.", "No device matches the current filter.")}
        />
      ) : (
        shown.map((g) => {
          const open = !closed.has(g.name) || !!query.trim() || statusFilter !== "all";
          const groupOnline = g.allDevices.filter((d) => {
            const p = probes[deviceKey(g.client, d.name)];
            return (p ? p.reachable : d.last_reachable) === true;
          }).length;
          const groupOffline = g.allDevices.filter((d) => {
            const p = probes[deviceKey(g.client, d.name)];
            return (p ? p.reachable : d.last_reachable) === false;
          }).length;
          const groupTesting = testingKeys.has(`${g.name}::*`) || testingAll;
          const defaultsOpen = g.client !== null && defaultsClient === g.name;
          const vpn = g.vpn_status;
          const deviceCountLabel = `${g.devices.length} ${
            g.devices.length === 1
              ? tr(lang, "equipamento", "device")
              : tr(lang, "equipamentos", "devices")
          }`;
          return (
            <section key={g.name} className={"card inv-group" + (open || defaultsOpen ? " is-open" : "")}>
              <header className="inv-group-head">
                <button
                  type="button"
                  className="inv-group-toggle"
                  aria-expanded={open}
                  onClick={() => toggle(g.name)}
                >
                  <span className={"inv-client-avatar" + (g.client ? "" : " is-generic")} aria-hidden="true">
                    {g.client ? clientInitials(g.name) : <Server size={16} strokeWidth={1.75} />}
                  </span>
                  <div className="inv-group-heading">
                    <div className="inv-group-title-row">
                      <h3>{g.client ? g.name : tr(lang, "Sem cliente", "No client")}</h3>
                      <span className="inv-group-count">{deviceCountLabel}</span>
                    </div>
                    <div className="inv-group-meta">
                      {groupOnline > 0 ? (
                        <span className="inv-group-pill ok">
                          <span className="inv-group-dot ok" />
                          {groupOnline} online
                        </span>
                      ) : null}
                      {groupOffline > 0 ? (
                        <span className="inv-group-pill bad">
                          <span className="inv-group-dot bad" />
                          {groupOffline} offline
                        </span>
                      ) : null}
                      {groupOnline === 0 && groupOffline === 0 ? (
                        <span className="inv-group-pill muted">{tr(lang, "sem checagem", "unchecked")}</span>
                      ) : null}
                      {g.default_secret_set ? (
                        <span className="inv-group-pill muted">
                          <KeyRound size={11} strokeWidth={2} />
                          {tr(lang, "senha padrão", "default password")}
                        </span>
                      ) : null}
                    </div>
                  </div>
                </button>
                <div className="card-extra inv-group-actions">
                  {vpn && vpn.state !== "direct" ? (
                    <span
                      className={"inv-vpn-pill " + vpn.state}
                      title={
                        vpn.routes.length > 0
                          ? `${vpn.summary} — Rotas: ${vpn.routes.join(", ")}`
                          : vpn.summary
                      }
                    >
                      <Wifi size={12} strokeWidth={2} />
                      <span>{vpn.summary}</span>
                    </span>
                  ) : null}
                  {g.client ? (
                    <>
                      <button
                        type="button"
                        className={"icon-btn" + (fleetChecks[g.name] ? " on" : "")}
                        title={`Auditoria rápida (Fleet Check) de ${g.name}`}
                        aria-label={`Auditoria rápida de ${g.name}`}
                        disabled={fleetLoading.has(g.name)}
                        onClick={() => runFleetCheck(g.name, g.client)}
                      >
                        <Gauge size={15} strokeWidth={2} className={fleetLoading.has(g.name) ? "inv-spin" : ""} />
                      </button>
                      <button
                        type="button"
                        className={"icon-btn" + (g.default_secret_set || g.default_user || g.default_jump_host || g.default_vpn ? " on" : "")}
                        title={`Credenciais, jump e VPN padrão de ${g.name}`}
                        aria-label={`Padrões de ${g.name}`}
                        onClick={() => setDefaultsClient((cur) => (cur === g.name ? null : g.name))}
                      >
                        <KeyRound size={15} strokeWidth={2} />
                      </button>
                      <button
                        type="button"
                        className="icon-btn"
                        title={`Testar conexão dos equipamentos de ${g.name}`}
                        aria-label={`Testar conexão de ${g.name}`}
                        disabled={groupTesting}
                        onClick={() => void runProbe(g.client, null, `${g.name}::*`)}
                      >
                        <Activity size={15} strokeWidth={2} className={groupTesting ? "inv-spin" : ""} />
                      </button>
                    </>
                  ) : null}
                  <button
                    type="button"
                    className="icon-btn"
                    title={`Adicionar equipamento em ${g.name}`}
                    aria-label={`Adicionar equipamento em ${g.name}`}
                    onClick={() => setEditor(emptyForm(g.client))}
                  >
                    <Plus size={15} strokeWidth={2} />
                  </button>
                  <button
                    type="button"
                    className="icon-btn"
                    aria-label={open ? `Recolher ${g.name}` : `Expandir ${g.name}`}
                    aria-expanded={open}
                    onClick={() => toggle(g.name)}
                  >
                    {open ? <ChevronDown size={16} strokeWidth={2} /> : <ChevronRight size={16} strokeWidth={2} />}
                  </button>
                </div>
              </header>
              {defaultsOpen || open || fleetChecks[g.name] || fleetLoading.has(g.name) ? (
                <div className="card-rows inv-group-body">
                  {fleetLoading.has(g.name) && !fleetChecks[g.name] ? (
                    <div className="pn-loading">
                      <span className="spinner" /> Executando auditoria paralela em {g.name}…
                    </div>
                  ) : null}
                  {fleetChecks[g.name] ? (
                    <div className="inv-fleet-box">
                      <div className="inv-live-sec-head">
                        <h4>
                          <Gauge size={14} strokeWidth={2} /> Auditoria Rápida — {fleetChecks[g.name].online}/{fleetChecks[g.name].total} online ({fleetChecks[g.name].elapsed_ms} ms)
                        </h4>
                        <button
                          type="button"
                          className="icon-btn"
                          aria-label="Fechar auditoria rápida"
                          onClick={() =>
                            setFleetChecks((prev) => {
                              const next = { ...prev };
                              delete next[g.name];
                              return next;
                            })
                          }
                        >
                          <X size={14} strokeWidth={2} />
                        </button>
                      </div>
                      <div className="inv-fleet-rows">
                        {fleetChecks[g.name].snapshots.map((s) => {
                          const matchRow = g.allDevices.find((d) => d.name === s.name);
                          const fBrand = detectVendorBrand(s.vendor, matchRow);
                          return (
                            <div
                              key={s.name}
                              className={"inv-fleet-row" + (matchRow ? " clickable" : "")}
                              onClick={() => matchRow && selectDevice(g.client, matchRow)}
                            >
                              <div className="inv-fleet-dev">
                                <span className={"inv-dash-led " + (s.reachable ? "ok" : s.alerts.includes("Atrás de jump host") ? "warn" : "bad")} />
                                {fBrand ? <VendorLogo brand={fBrand} size={14} /> : null}
                                <strong>{s.name}</strong>
                              </div>
                              <span className={"inv-rtt " + (s.reachable ? "ok" : s.alerts.includes("Atrás de jump host") ? "warn" : "bad")}>
                                {s.reachable && s.rtt_ms != null ? `${s.rtt_ms} ms` : s.active_path ?? "offline"}
                              </span>
                              <span className="inv-dash-os">{s.detected_os ?? vendorLabel(s.vendor)}</span>
                              <span className="inv-fleet-stat">
                                {s.total_interfaces > 0 ? `${s.up_interfaces}/${s.total_interfaces} UP` : "—"}
                                {s.cpu_pct != null ? ` · CPU ${s.cpu_pct}%` : ""}
                              </span>
                              {s.alerts.length > 0 ? (
                                <span className="inv-chip">{s.alerts.join(" · ")}</span>
                              ) : null}
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  ) : null}
                  {defaultsOpen ? (
                    <ClientDefaultsForm
                      group={g}
                      onCancel={() => setDefaultsClient(null)}
                      onError={setError}
                      onDone={(msg) => {
                        setDefaultsClient(null);
                        setNotice(msg);
                        load();
                      }}
                    />
                  ) : null}
                  {open ? (
                    <div className="inv-list">
                      {g.devices.map((d) => {
                        const key = `${g.name}/${d.name}`;
                        const pKey = deviceKey(g.client, d.name);
                        const qualified = g.client ? `${g.client}/${d.name}` : d.name;
                        const isSelected = selectedKey === pKey;
                        const isPinned = pinnedKeys.has(pKey);
                        return (
                          <DeviceLine
                            key={key}
                            d={d}
                            client={g.client}
                            pinned={isPinned}
                            selected={isSelected}
                            menuOpen={openMenu === key}
                            probe={probes[pKey]}
                            testing={testingKeys.has(pKey) || groupTesting}
                            connecting={connectingKey === pKey}
                            onSelect={() => selectDevice(g.client, d)}
                            onTogglePin={() => togglePin(g.client, d.name)}
                            onTest={() => void runProbe(g.client, d.name, pKey)}
                            onConnect={() => void openTerminal(g.client, d.name, pKey)}
                            onOpenInChat={
                              props.onOpenInChat
                                ? () =>
                                    props.onOpenInChat?.(
                                      `Conecte no equipamento \`${qualified}\` (${d.vendor}, ${d.host}:${d.port}) e me dê um diagnóstico rápido.`,
                                    )
                                : undefined
                            }
                            onToggleMenu={() => setOpenMenu((cur) => (cur === key ? null : key))}
                            onCloseMenu={() => setOpenMenu(null)}
                            onSaved={(msg) => {
                              setNotice(msg);
                              load();
                            }}
                            onError={setError}
                            onEdit={() => setEditor(formOf(d, g.client))}
                          />
                        );
                      })}
                    </div>
                  ) : null}
                </div>
              ) : null}
            </section>
          );
        })
      )}
      </>
      )}
      </div>
      )}
    </div>
  );
}
