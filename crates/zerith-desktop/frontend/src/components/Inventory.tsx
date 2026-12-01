// Ajustes > Inventário: os equipamentos que o agente alcança, por cliente.
// Só leitura e sem segredo: de cada senha aparece o nome da entrada do cofre
// e se ela está preenchida, nunca o valor.
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Building2,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  KeyRound,
  Network,
  RefreshCw,
  Route,
  Search,
  SearchX,
  Server,
  X,
} from "lucide-react";
import { api, type ClientGroup, type DeviceRow } from "../lib/api";
import { Card, EmptyState, Stat } from "./ui";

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

function DeviceLine({ d }: { d: DeviceRow }) {
  return (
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
        </span>
      </div>
    </div>
  );
}

export function InventoryTab() {
  const [groups, setGroups] = useState<ClientGroup[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [closed, setClosed] = useState<Set<string>>(new Set());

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
        return { name, devices: g.devices.filter((d) => matches(d, name, query.trim())) };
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
      </div>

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
              {open ? g.devices.map((d) => <DeviceLine key={`${g.name}/${d.name}`} d={d} />) : null}
            </Card>
          );
        })
      )}
    </div>
  );
}
