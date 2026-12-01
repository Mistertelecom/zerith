// Ajustes > Inventário: os equipamentos que o agente alcança, por cliente.
// Cria, edita e remove equipamentos (inventory.toml global). Sem segredo:
// de cada senha aparece o nome da entrada do cofre e se ela está preenchida,
// nunca o valor; a senha vai direto para o cofre.
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Building2,
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  KeyRound,
  Network,
  Pencil,
  Plus,
  RefreshCw,
  Route,
  Search,
  SearchX,
  Server,
  Trash2,
  X,
} from "lucide-react";
import { api, type ClientGroup, type DeviceForm, type DeviceRow } from "../lib/api";
import { Card, EmptyState, Field, Stat, Switch } from "./ui";

const NO_CLIENT = "Sem cliente";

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
  if (d.secret_set === null) return <span className="badge">sem senha</span>;
  return (
    <span
      className={"badge" + (d.secret_set ? " ok" : " warn")}
      title={`Entrada do cofre: ${d.secret_ref}`}
    >
      <KeyRound size={11} strokeWidth={2} />
      {d.secret_set ? "senha no cofre" : "senha ausente"}
    </span>
  );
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

function DeviceLine(props: {
  d: DeviceRow;
  client: string | null;
  onSaved: (msg: string) => void;
  onError: (msg: string) => void;
  onEdit: () => void;
}) {
  const { d } = props;
  const [editing, setEditing] = useState(false);
  return (
    <div className="inv-device-wrap">
      <div className="inv-device">
        <div className="inv-device-main">
          <strong>{d.name}</strong>
          <span className="inv-meta">
            {d.vendor}
            {d.role ? ` · ${d.role}` : ""}
            {d.site ? ` · ${d.site}` : ""}
          </span>
          {d.description ? <span className="pn-hint">{d.description}</span> : null}
        </div>
        <div className="inv-device-side">
          <code className="inv-access">{access(d)}</code>
          <span className="inv-badges">
            {d.jump_host ? (
              <span className="badge" title="O SSH passa por este salto">
                <Route size={11} strokeWidth={2} /> via {d.jump_host}
              </span>
            ) : null}
            {d.vpn ? <span className="badge">VPN {d.vpn}</span> : null}
            <SecretBadge d={d} />
            <button className="btn btn-sm btn-ghost inv-pass-btn" title="Editar o equipamento" onClick={props.onEdit}>
              <Pencil size={12} strokeWidth={2} /> Editar
            </button>
            <button
              className="btn btn-sm btn-ghost inv-pass-btn"
              title="Remover do inventário (a senha fica no cofre)"
              onClick={async () => {
                if (!window.confirm(`Remover ${d.name} do inventário? A senha continua no cofre.`)) return;
                try {
                  await api.inventoryRemove(props.client, d.name);
                  props.onSaved(`${d.name} removido do inventário.`);
                } catch (e) {
                  props.onError(String(e));
                }
              }}
            >
              <Trash2 size={12} strokeWidth={2} /> Remover
            </button>
            {d.secret_ref ? (
              <button
                className="btn btn-sm btn-ghost inv-pass-btn"
                aria-expanded={editing}
                title={`Grava na entrada do cofre "${d.secret_ref}"`}
                onClick={() => setEditing((v) => !v)}
              >
                <Pencil size={12} strokeWidth={2} /> {d.secret_set ? "Trocar senha" : "Definir senha"}
              </button>
            ) : null}
          </span>
        </div>
      </div>
      {editing ? (
        <PasswordForm
          d={d}
          client={props.client}
          onDone={(msg) => {
            setEditing(false);
            props.onSaved(msg);
          }}
          onError={props.onError}
          onCancel={() => setEditing(false)}
        />
      ) : null}
    </div>
  );
}

export function InventoryTab() {
  const [groups, setGroups] = useState<ClientGroup[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [closed, setClosed] = useState<Set<string>>(new Set());
  const [notice, setNotice] = useState<string | null>(null);
  const [editor, setEditor] = useState<DeviceForm | null>(null);

  const load = useCallback(() => {
    setError(null);
    api
      .inventoryList()
      .then(setGroups)
      .catch((e) => setError(String(e)));
  }, []);
  useEffect(load, [load]);

  const shown = useMemo(() => {
    if (!groups) return [];
    return groups
      .map((g) => {
        const name = g.client ?? NO_CLIENT;
        return { name, client: g.client, devices: g.devices.filter((d) => matches(d, name, query.trim())) };
      })
      .filter((g) => g.devices.length);
  }, [groups, query]);

  if (!groups && error)
    return (
      <div className="page pn">
        <div className="toast bad" role="alert">
          <CircleAlert size={16} strokeWidth={1.75} />
          <span>{error}</span>
          <button className="btn btn-sm" onClick={load}>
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
          <button className="icon-btn" aria-label="Fechar aviso" onClick={() => setError(null)}>
            <X size={14} strokeWidth={2} />
          </button>
        </div>
      ) : null}
      {notice ? (
        <div className="toast" role="status">
          <CircleCheck size={16} strokeWidth={1.75} />
          <span>{notice}</span>
          <button className="icon-btn" aria-label="Fechar aviso" onClick={() => setNotice(null)}>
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
        <span className="pn-spacer" />
        <button className="btn btn-sm" onClick={load}>
          <RefreshCw size={14} strokeWidth={2} /> Recarregar
        </button>
        <button className="btn btn-sm btn-primary" onClick={() => setEditor(emptyForm(null))}>
          <Plus size={14} strokeWidth={2} /> Novo equipamento
        </button>
      </div>

      {editor ? (
        <DeviceEditor
          key={editor.previous ? editor.previous.join("/") : "novo"}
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
        <EmptyState icon={SearchX} title="Nada encontrado" text="Nenhum equipamento casa com a busca." />
      ) : (
        shown.map((g) => {
          const open = !closed.has(g.name) || !!query.trim();
          return (
            <Card
              key={g.name}
              title={g.name}
              icon={Building2}
              description={`${g.devices.length} ${g.devices.length === 1 ? "equipamento" : "equipamentos"}`}
              actions={
                <button
                  className="icon-btn"
                  aria-label={open ? `Recolher ${g.name}` : `Expandir ${g.name}`}
                  aria-expanded={open}
                  onClick={() => toggle(g.name)}
                >
                  {open ? <ChevronDown size={16} strokeWidth={2} /> : <ChevronRight size={16} strokeWidth={2} />}
                </button>
              }
            >
              {open
                ? g.devices.map((d) => (
                    <DeviceLine
                      key={`${g.name}/${d.name}`}
                      d={d}
                      client={g.client}
                      onSaved={(msg) => {
                        setNotice(msg);
                        load();
                      }}
                      onError={setError}
                      onEdit={() => setEditor(formOf(d, g.client))}
                    />
                  ))
                : null}
            </Card>
          );
        })
      )}
    </div>
  );
}
