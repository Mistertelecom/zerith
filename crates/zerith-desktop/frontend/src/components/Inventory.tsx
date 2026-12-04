// Ajustes > Inventário: os equipamentos que o agente alcança, por cliente.
// Cria, edita e remove equipamentos (inventory.toml global). Sem segredo:
// de cada senha aparece o nome da entrada do cofre e se ela está preenchida,
// nunca o valor; a senha vai direto para o cofre.
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  Building2,
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  Copy,
  Cpu,
  KeyRound,
  MessageSquare,
  MoreHorizontal,
  Network,
  Pencil,
  Plus,
  RefreshCw,
  Route,
  Router,
  Search,
  SearchX,
  Server,
  Shield,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import {
  api,
  type ClientGroup,
  type DeviceForm,
  type DeviceProbeResult,
  type DeviceRow,
} from "../lib/api";
import { askConfirm } from "./ConfirmDialog";
import { Card, EmptyState, Field, Stat, Switch } from "./ui";

const NO_CLIENT = "Sem cliente";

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

function matches(d: DeviceRow, client: string, q: string): boolean {
  if (!q) return true;
  const hay = [client, d.name, d.host, d.site, d.vendor, d.role, d.description, d.jump_host, ...d.tags]
    .filter(Boolean)
    .join(" ")
    .toLowerCase();
  return q
    .toLowerCase()
    .split(/\s+/)
    .every((w) => hay.includes(w));
}

function access(d: DeviceRow): string {
  const port = d.transport === "ssh" && d.port !== 22 ? `:${d.port}` : d.transport === "telnet" && d.port !== 23 ? `:${d.port}` : "";
  const who = d.user ? `${d.user}@` : "";
  return `${d.transport} ${who}${d.host}${port}`;
}

function SecretBadge({ d }: { d: DeviceRow }) {
  if (d.secret_set === null && !d.secret_inherited) return <span className="badge">sem senha</span>;
  const label = d.secret_inherited
    ? "Cofre (cliente)"
    : d.secret_set
      ? "Cofre"
      : "Sem senha";
  const tip = d.secret_inherited
    ? "Usando a senha padrão do cliente no cofre"
    : `Entrada do cofre: ${d.secret_ref ?? ""}`;
  return (
    <span
      className={"badge" + (d.secret_set ? " ok" : " warn")}
      title={tip}
    >
      <KeyRound size={11} strokeWidth={2} />
      {label}
    </span>
  );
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
      out.push({
        name,
        client,
        site: null,
        host,
        port,
        user,
        vendor,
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
      vendor: defaultVendor,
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
const TRANSPORTS = ["ssh", "telnet"];

function emptyForm(client: string | null): DeviceForm {
  return {
    name: "", client, site: null, host: "", port: null, user: "", vendor: "mikrotik_router_os",
    role: "access", transport: "ssh", jump_host: null, legacy_ssh: false, tags: [], description: null,
    previous: null,
  };
}

function formOf(d: DeviceRow, client: string | null): DeviceForm {
  return {
    name: d.name, client, site: d.site, host: d.host, port: d.port, user: d.user, vendor: d.vendor,
    role: d.role, transport: d.transport, jump_host: d.jump_host, legacy_ssh: d.legacy_ssh,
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
  const [busy, setBusy] = useState(false);
  const set = <K extends keyof DeviceForm>(k: K, v: DeviceForm[K]) => setF((p) => ({ ...p, [k]: v }));
  const editing = !!props.initial.previous;
  const save = async () => {
    setBusy(true);
    try {
      await api.inventorySave(f);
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
          <Field label="Cliente" value={f.client ?? ""} placeholder="AlphanNet" onChange={(v) => set("client", v || null)} />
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
          {sel("Fabricante", f.vendor, VENDORS, (v) => set("vendor", v))}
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
        <div className="inv-form-foot">
          <label className="inv-switch">
            <Switch label="SSH legado" checked={f.legacy_ssh} onChange={(v) => set("legacy_ssh", v)} />
            <span>SSH legado (RouterOS 6, IOS antigo)</span>
          </label>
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
          Equipamentos deste cliente sem usuário, jump ou senha própria herdam estes padrões.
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
  const [mode, setMode] = useState<"ssh" | "csv">("csv");
  const [raw, setRaw] = useState("");
  const [defaultClient, setDefaultClient] = useState("");
  const [defaultVendor, setDefaultVendor] = useState("mikrotik_router_os");
  const [sshItems, setSshItems] = useState<DeviceForm[]>([]);
  const [overwrite, setOverwrite] = useState(false);
  const [busy, setBusy] = useState(false);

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

  const candidates = useMemo(() => {
    const clientVal = defaultClient.trim() || null;
    if (mode === "ssh") {
      return sshItems.map((it) => ({ ...it, client: clientVal ?? it.client }));
    }
    return parseBatchLines(raw, clientVal, defaultVendor);
  }, [mode, sshItems, raw, defaultClient, defaultVendor]);

  const runImport = async () => {
    if (!candidates.length) return;
    setBusy(true);
    try {
      const res = await api.inventoryImportBatch(candidates, overwrite);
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
            className={"btn btn-sm " + (mode === "csv" ? "btn-primary" : "btn-ghost")}
            onClick={() => setMode("csv")}
          >
            Colar CSV / Lista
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
        </div>

        <div className="inv-grid">
          <Field
            label="Cliente padrão (opcional)"
            value={defaultClient}
            placeholder="ex.: AlphanNet"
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

        {mode === "csv" ? (
          <label className="field">
            <span className="field-label">
              Cole linhas (`nome ip`, `usuario@ip:porta` ou CSV `cliente,nome,host,porta,usuario,vendor`)
            </span>
            <textarea
              className="input inv-import-area"
              value={raw}
              placeholder={"bng-01 10.10.0.1\nolt-centro noc@10.10.0.2:2222\nAlphanNet,core-sp,172.16.0.1,22,noc,cisco_iosxe"}
              onChange={(e) => setRaw(e.target.value)}
            />
          </label>
        ) : null}

        {candidates.length > 0 ? (
          <div className="inv-import-list">
            {candidates.map((c, idx) => {
              const dup = props.existingKeys.has(deviceKey(c.client, c.name));
              return (
                <div key={`${c.name}-${idx}`} className="inv-import-row">
                  <div className="inv-import-meta">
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
                </div>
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
            <span>Sobrescrever existentes (mantém senhas do cofre)</span>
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
            disabled={busy || candidates.length === 0}
            onClick={() => void runImport()}
          >
            <Upload size={14} strokeWidth={2} /> Importar {candidates.length}
          </button>
        </div>
      </div>
    </Card>
  );
}

function DeviceLine(props: {
  d: DeviceRow;
  client: string | null;
  menuOpen: boolean;
  probe?: DeviceProbeResult;
  testing?: boolean;
  onTest: () => void;
  onOpenInChat?: () => void;
  onToggleMenu: () => void;
  onCloseMenu: () => void;
  onSaved: (msg: string) => void;
  onError: (msg: string) => void;
  onEdit: () => void;
}) {
  const { d, menuOpen, probe, testing } = props;
  const [editingPass, setEditingPass] = useState(false);
  const Icon = roleIcon(d.role);
  const addr = access(d);

  return (
    <div className={"inv-device-wrap" + (menuOpen ? " menu-open" : "")}>
      <div className="inv-device">
        <div className="inv-device-left">
          <div className="inv-device-ico" aria-hidden="true">
            <Icon size={16} strokeWidth={1.8} />
            {d.secret_set !== null || d.secret_inherited ? (
              <span className={"inv-dot " + (d.secret_set ? "ok" : "warn")} />
            ) : null}
          </div>
          <div className="inv-device-main">
            <div className="inv-name-row">
              <strong>{d.name}</strong>
              <span className="inv-chip">{vendorLabel(d.vendor)}</span>
              {d.role ? <span className="inv-chip">{d.role}</span> : null}
              {d.site ? <span className="inv-site">{d.site}</span> : null}
              {d.tags.map((tag) => (
                <span key={tag} className="inv-tag">
                  #{tag}
                </span>
              ))}
            </div>
            {d.description ? <span className="inv-desc">{d.description}</span> : null}
          </div>
        </div>
        <div className="inv-device-right">
          <code className="inv-access" title="Endereço de acesso">
            {addr}
          </code>
          <div className="inv-badges">
            {testing ? (
              <span className="badge">
                <span className="spinner" /> testando…
              </span>
            ) : probe ? (
              <span
                className={"inv-probe " + (probe.reachable ? "ok" : "bad")}
                title={probe.detail}
              >
                {probe.reachable
                  ? `online · ${probe.rtt_ms ?? 0}ms`
                  : "offline"}
              </span>
            ) : null}
            {d.jump_host ? (
              <span className="badge" title="O SSH passa por este salto">
                <Route size={11} strokeWidth={2} /> via {d.jump_host}
              </span>
            ) : null}
            {d.vpn ? <span className="badge">VPN {d.vpn}</span> : null}
            <SecretBadge d={d} />
          </div>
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
  const [groups, setGroups] = useState<ClientGroup[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [onlyMissing, setOnlyMissing] = useState(false);
  const [closed, setClosed] = useState<Set<string>>(new Set());
  const [notice, setNotice] = useState<string | null>(null);
  const [editor, setEditor] = useState<DeviceForm | null>(null);
  const [importOpen, setImportOpen] = useState(false);
  const [defaultsClient, setDefaultsClient] = useState<string | null>(null);
  const [probes, setProbes] = useState<Record<string, DeviceProbeResult>>({});
  const [testingKeys, setTestingKeys] = useState<Set<string>>(new Set());
  const [openMenu, setOpenMenu] = useState<string | null>(null);

  const runProbe = async (client: string | null, name: string | null, trackKey: string) => {
    setTestingKeys((prev) => new Set(prev).add(trackKey));
    try {
      const results = await api.inventoryTest(client, name);
      setProbes((prev) => {
        const next = { ...prev };
        for (const r of results) {
          next[deviceKey(r.client, r.name)] = r;
        }
        return next;
      });
      if (results.length > 0) {
        const up = results.filter((r) => r.reachable).length;
        setNotice(
          results.length === 1
            ? results[0].detail
            : `Teste de conexão: ${up}/${results.length} online.`,
        );
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setTestingKeys((prev) => {
        const next = new Set(prev);
        next.delete(trackKey);
        return next;
      });
    }
  };

  const load = useCallback(() => {
    setError(null);
    api
      .inventoryList()
      .then(setGroups)
      .catch((e) => setError(String(e)));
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

  const shown = useMemo(() => {
    if (!groups) return [];
    return groups
      .map((g) => {
        const name = g.client ?? NO_CLIENT;
        return {
          name,
          client: g.client,
          default_user: g.default_user,
          default_jump_host: g.default_jump_host,
          default_secret_ref: g.default_secret_ref,
          default_secret_set: g.default_secret_set,
          devices: g.devices.filter(
            (d) => matches(d, name, query.trim()) && (!onlyMissing || d.secret_set === false),
          ),
        };
      })
      .filter((g) => g.devices.length);
  }, [groups, query, onlyMissing]);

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
  const clients = groups.filter((g) => g.client).length;
  const toggle = (name: string) =>
    setClosed((prev) => {
      const next = new Set(prev);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });

  return (
    <div className="page pn">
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
        <Stat icon={Server} value={String(total)} label="Equipamentos" tone="accent" />
        <Stat icon={Building2} value={String(clients)} label="Clientes" />
        <Stat icon={KeyRound} value={String(missing)} label="Sem senha no cofre" tone={missing ? undefined : "ok"} />
      </div>

      <div className="pn-toolbar">
        <label className="pn-affix">
          <span className="pn-affix-icon">
            <Search size={16} strokeWidth={1.75} />
          </span>
          <input
            className="input"
            value={query}
            placeholder="Buscar por cliente, nome, IP, fabricante ou tag"
            aria-label="Buscar no inventário"
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        {missing > 0 ? (
          <button
            type="button"
            className={"btn btn-sm " + (onlyMissing ? "btn-primary" : "btn-ghost")}
            onClick={() => setOnlyMissing((v) => !v)}
            title="Filtrar equipamentos sem senha no cofre"
          >
            <KeyRound size={13} strokeWidth={2} /> Só sem senha ({missing})
          </button>
        ) : null}
        <span className="pn-spacer" />
        <button type="button" className="btn btn-sm" onClick={() => setImportOpen((v) => !v)}>
          <Upload size={14} strokeWidth={2} /> Importar
        </button>
        <button type="button" className="btn btn-sm" onClick={load}>
          <RefreshCw size={14} strokeWidth={2} /> Recarregar
        </button>
        <button type="button" className="btn btn-sm btn-primary" onClick={() => setEditor(emptyForm(null))}>
          <Plus size={14} strokeWidth={2} /> Novo equipamento
        </button>
      </div>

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
        <EmptyState icon={SearchX} title="Nada encontrado" text="Nenhum equipamento casa com o filtro atual." />
      ) : (
        shown.map((g) => {
          const open = !closed.has(g.name) || !!query.trim() || onlyMissing;
          const missingInGroup = g.devices.filter((d) => d.secret_set === false).length;
          const desc =
            `${g.devices.length} ${g.devices.length === 1 ? "equipamento" : "equipamentos"}` +
            (missingInGroup > 0 ? ` · ${missingInGroup} sem senha` : "") +
            (g.default_secret_set ? " · senha padrão ativa" : "");
          const groupTesting = testingKeys.has(`${g.name}::*`);
          const defaultsOpen = g.client !== null && defaultsClient === g.name;
          return (
            <Card
              key={g.name}
              title={g.name}
              icon={Building2}
              description={desc}
              actions={
                <>
                  {g.client ? (
                    <>
                      <button
                        type="button"
                        className={"icon-btn" + (g.default_secret_set || g.default_user || g.default_jump_host ? " on" : "")}
                        title={`Credencial padrão de ${g.name}`}
                        aria-label={`Credencial padrão de ${g.name}`}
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
                </>
              }
            >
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
                    return (
                      <DeviceLine
                        key={key}
                        d={d}
                        client={g.client}
                        menuOpen={openMenu === key}
                        probe={probes[pKey]}
                        testing={testingKeys.has(pKey) || groupTesting}
                        onTest={() => void runProbe(g.client, d.name, pKey)}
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
            </Card>
          );
        })
      )}
    </div>
  );
}
