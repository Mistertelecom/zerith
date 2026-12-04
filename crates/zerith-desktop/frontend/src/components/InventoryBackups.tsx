import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Archive,
  ArrowUpRight,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  Clock,
  Copy,
  Eye,
  FolderCog,
  FolderOpen,
  GitCompare,
  HardDrive,
  RefreshCw,
  RotateCcw,
  Search,
  SearchX,
  Server,
  X,
} from "lucide-react";
import {
  api,
  type BackupFileContent,
  type BackupFilesDiff,
  type BackupsOverview,
  type DeviceBackupOverview,
} from "../lib/api";
import { EmptyState, Stat } from "./ui";
import { VendorLogo, detectVendorBrand } from "./VendorLogo";

type BackupFilter = "all" | "with" | "missing" | "outdated";

function formatBytes(bytes: number): string {
  if (!bytes) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function formatUnixShort(ts: number | null | undefined): string {
  if (!ts) return "—";
  return new Date(ts * 1000).toLocaleString("pt-BR", {
    day: "2-digit",
    month: "2-digit",
    year: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function diffLineTone(line: string): string {
  const t = line.trimStart();
  if (t.startsWith("+ ")) return "add";
  if (t.startsWith("- ")) return "del";
  if (t.startsWith("@@") || t.startsWith("###") || t.startsWith("==")) return "hdr";
  return "";
}

function deviceKey(client: string | null, name: string): string {
  return `${(client ?? "").trim().toLowerCase()}::${name.trim().toLowerCase()}`;
}

export function BackupsCenter(props: {
  onOpenDevicePanel: (client: string | null, name: string) => void;
}) {
  const [overview, setOverview] = useState<BackupsOverview | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<BackupFilter>("all");
  const [closedClients, setClosedClients] = useState<Set<string>>(new Set());
  const [expandedDevices, setExpandedDevices] = useState<Set<string>>(new Set());
  const [runningKeys, setRunningKeys] = useState<Set<string>>(new Set());
  const [batchProgress, setBatchProgress] = useState<{ label: string; done: number; total: number } | null>(null);
  const [viewer, setViewer] = useState<BackupFileContent | null>(null);
  const [viewerQuery, setViewerQuery] = useState("");
  const [viewerLoading, setViewerLoading] = useState(false);
  const [diffView, setDiffView] = useState<{ title: string; data: BackupFilesDiff } | null>(null);

  const loadOverview = useCallback(() => {
    setLoading(true);
    setError(null);
    void api
      .inventoryBackupsOverview()
      .then((res) => setOverview(res))
      .catch((e) => setError(String(e)))
      .finally(() => setLoading(false));
  }, []);

  useEffect(() => {
    loadOverview();
  }, [loadOverview]);

  const copyText = (text: string, msg: string) => {
    if (!navigator.clipboard?.writeText) {
      setError("Área de transferência indisponível.");
      return;
    }
    void navigator.clipboard
      .writeText(text)
      .then(() => setNotice(msg))
      .catch(() => setError("Não foi possível copiar para a área de transferência."));
  };

  const revealPath = (path?: string | null) => {
    void api.inventoryBackupReveal(path ?? null).catch((e) => setError(String(e)));
  };

  const changeBackupFolder = async () => {
    try {
      const picked = await api.pickFolder(overview?.resolved_root);
      if (!picked) return;
      setLoading(true);
      const next = await api.inventoryBackupSetDir(picked);
      setOverview(next);
      setNotice(`Pasta de backups alterada para ${next.resolved_root}`);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  };

  const resetBackupFolder = async () => {
    try {
      setLoading(true);
      const next = await api.inventoryBackupSetDir(null);
      setOverview(next);
      setNotice(`Pasta padrão restaurada (${next.resolved_root}).`);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  };

  const backupOneDevice = async (dev: DeviceBackupOverview) => {
    const key = deviceKey(dev.client, dev.name);
    setRunningKeys((prev) => new Set(prev).add(key));
    setError(null);
    try {
      const res = await api.inventoryDeviceBackup(dev.client, dev.name);
      setNotice(
        `Backup de ${dev.name} salvo (${res.line_count} linhas, ${formatBytes(res.bytes)}) em ${res.history_path}`,
      );
      loadOverview();
    } catch (e) {
      setError(`${dev.name}: ${String(e)}`);
    } finally {
      setRunningKeys((prev) => {
        const next = new Set(prev);
        next.delete(key);
        return next;
      });
    }
  };

  const runBatchBackup = async (label: string, targets: DeviceBackupOverview[]) => {
    if (targets.length === 0 || batchProgress) return;
    setError(null);
    setNotice(null);
    let ok = 0;
    let failed = 0;
    setBatchProgress({ label, done: 0, total: targets.length });
    for (let i = 0; i < targets.length; i++) {
      const dev = targets[i];
      const key = deviceKey(dev.client, dev.name);
      setRunningKeys((prev) => new Set(prev).add(key));
      try {
        await api.inventoryDeviceBackup(dev.client, dev.name);
        ok++;
      } catch {
        failed++;
      } finally {
        setRunningKeys((prev) => {
          const next = new Set(prev);
          next.delete(key);
          return next;
        });
        setBatchProgress({ label, done: i + 1, total: targets.length });
      }
    }
    setBatchProgress(null);
    setNotice(
      failed > 0
        ? `Backup em lote (${label}): ${ok} concluído(s), ${failed} falha(s).`
        : `Backup em lote (${label}): ${ok}/${targets.length} concluído(s).`,
    );
    loadOverview();
  };

  const openFileViewer = async (fullPath: string) => {
    setViewerLoading(true);
    setDiffView(null);
    setError(null);
    try {
      const res = await api.inventoryBackupRead(fullPath);
      setViewer(res);
      setViewerQuery("");
    } catch (e) {
      setError(String(e));
    } finally {
      setViewerLoading(false);
    }
  };

  const compareSnapshots = async (
    devName: string,
    vendor: string | null,
    olderPath: string,
    newerPath: string,
  ) => {
    setViewerLoading(true);
    setViewer(null);
    setError(null);
    try {
      const res = await api.inventoryBackupCompare(olderPath, newerPath, vendor);
      setDiffView({ title: `${devName} (${res.older_name} → ${res.newer_name})`, data: res });
    } catch (e) {
      setError(String(e));
    } finally {
      setViewerLoading(false);
    }
  };

  const filteredClients = useMemo(() => {
    if (!overview) return [];
    const q = query.trim().toLowerCase();
    return overview.clients
      .map((g) => {
        const devs = g.devices.filter((d) => {
          if (filter === "with" && !d.has_backup) return false;
          if (filter === "missing" && d.has_backup) return false;
          if (filter === "outdated" && (!d.has_backup || !d.outdated)) return false;
          if (!q) return true;
          const hay = [g.display_name, d.name, d.host, d.vendor, d.role, d.backup_dir, d.latest_path ?? ""]
            .join(" ")
            .toLowerCase();
          return hay.includes(q);
        });
        return { ...g, devices: devs };
      })
      .filter((g) => g.devices.length > 0);
  }, [overview, query, filter]);

  const filteredUnmatched = useMemo(() => {
    if (!overview) return [];
    if (filter === "missing" || filter === "outdated") return [];
    const q = query.trim().toLowerCase();
    if (!q) return overview.unmatched;
    return overview.unmatched.filter((u) =>
      `${u.client_folder} ${u.device_folder} ${u.backup_dir}`.toLowerCase().includes(q),
    );
  }, [overview, query, filter]);

  const viewerLines = useMemo(() => {
    if (!viewer) return [];
    const lines = viewer.content.split(/\r?\n/);
    const q = viewerQuery.trim().toLowerCase();
    if (!q) return lines;
    return lines.filter((l) => l.toLowerCase().includes(q));
  }, [viewer, viewerQuery]);

  if (!overview && loading) {
    return (
      <div className="pn-loading">
        <span className="spinner" /> Mapeando locais e versões de backup…
      </div>
    );
  }

  if (!overview) {
    return (
      <div className="toast bad" role="alert">
        <CircleAlert size={16} strokeWidth={1.75} />
        <span>{error ?? "Não foi possível carregar os backups."}</span>
        <button type="button" className="btn btn-sm" onClick={loadOverview}>
          <RefreshCw size={14} strokeWidth={2} /> Tentar de novo
        </button>
      </div>
    );
  }

  const allInventoryDevices = overview.clients.flatMap((c) => c.devices);

  return (
    <div className="inv-bk-wrap">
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

      <section className="card inv-bk-location-card">
        <div className="inv-bk-location-head">
          <div className="inv-bk-location-title">
            <div className="inv-bk-ico">
              <HardDrive size={18} strokeWidth={1.9} />
            </div>
            <div className="inv-bk-location-meta">
              <div className="inv-name-row">
                <strong>Local dos backups no disco</strong>
                {overview.is_custom_dir ? (
                  <span className="inv-chip fb">Pasta personalizada</span>
                ) : overview.is_linked ? (
                  <span
                    className="inv-live-pill ok"
                    title={`Atalho/Junction de ${overview.configured_root}`}
                  >
                    Link ativo → F:\
                  </span>
                ) : (
                  <span className="inv-chip">Pasta padrão</span>
                )}
              </div>
              <div className="inv-bk-path-row">
                <code className="inv-bk-path-main" title={overview.resolved_root}>
                  {overview.resolved_root}
                </code>
              </div>
              {overview.is_linked ? (
                <span className="inv-desc">
                  Caminho lógico configurado: <code>{overview.configured_root}</code>
                </span>
              ) : null}
            </div>
          </div>
          <div className="inv-bk-location-actions">
            <button type="button" className="btn btn-sm" onClick={() => revealPath(overview.resolved_root)}>
              <FolderOpen size={13} strokeWidth={2} /> Abrir no Explorer
            </button>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => copyText(overview.resolved_root, "Caminho da pasta de backups copiado.")}
            >
              <Copy size={13} strokeWidth={2} /> Copiar caminho
            </button>
            <button type="button" className="btn btn-sm" onClick={() => void changeBackupFolder()}>
              <FolderCog size={13} strokeWidth={2} /> Alterar pasta
            </button>
            {overview.is_custom_dir ? (
              <button type="button" className="btn btn-sm btn-ghost" onClick={() => void resetBackupFolder()}>
                <RotateCcw size={13} strokeWidth={2} /> Padrão
              </button>
            ) : null}
            <button
              type="button"
              className="btn btn-sm"
              disabled={loading}
              title="Reescanear arquivos no disco"
              onClick={loadOverview}
            >
              <RefreshCw size={13} strokeWidth={2} className={loading ? "inv-spin" : ""} />
            </button>
            {allInventoryDevices.length > 0 ? (
              <button
                type="button"
                className="btn btn-sm btn-primary"
                disabled={Boolean(batchProgress)}
                onClick={() => void runBatchBackup("todos equipamentos", allInventoryDevices)}
              >
                <Archive size={13} strokeWidth={2} />{" "}
                {batchProgress
                  ? `${batchProgress.done}/${batchProgress.total}…`
                  : "Backup de todos"}
              </button>
            ) : null}
          </div>
        </div>
      </section>

      <div className="pn-stats">
        <Stat
          icon={Archive}
          value={`${overview.backed_up_devices}/${overview.total_devices}`}
          label="Equipamentos com backup"
          tone={
            overview.backed_up_devices > 0 && overview.backed_up_devices === overview.total_devices
              ? "ok"
              : "accent"
          }
        />
        <Stat icon={Server} value={String(overview.total_snapshots)} label="Versões salvas" />
        <Stat icon={HardDrive} value={formatBytes(overview.total_bytes)} label="Espaço em disco" />
        <Stat icon={Clock} value={formatUnixShort(overview.latest_backup_unix)} label="Último backup" />
      </div>

      <div className="pn-toolbar">
        <label className="pn-affix">
          <span className="pn-affix-icon">
            <Search size={16} strokeWidth={1.75} />
          </span>
          <input
            className="input"
            value={query}
            placeholder="Buscar cliente, equipamento, IP ou caminho do backup"
            aria-label="Buscar backups"
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        <div className="inv-filter-pills" role="group" aria-label="Filtrar backups">
          {(
            [
              ["all", `Todos (${overview.total_devices})`],
              ["with", `Com backup (${overview.backed_up_devices})`],
              ["missing", `Sem backup (${Math.max(0, overview.total_devices - overview.backed_up_devices)})`],
              ...(overview.outdated_devices > 0
                ? ([["outdated", `Desatualizados (${overview.outdated_devices})`]] as const)
                : []),
            ] as const
          ).map(([id, lbl]) => (
            <button
              key={id}
              type="button"
              className={"btn btn-sm " + (filter === id ? "btn-primary" : "btn-ghost")}
              onClick={() => setFilter(id)}
            >
              {lbl}
            </button>
          ))}
        </div>
      </div>

      {viewerLoading ? (
        <div className="pn-loading">
          <span className="spinner" /> Carregando conteúdo do backup…
        </div>
      ) : null}

      {viewer ? (
        <section className="card inv-bk-viewer">
          <div className="inv-live-sec-head">
            <div className="pn-inline">
              <Eye size={14} strokeWidth={2} />
              <strong>{viewer.filename}</strong>
              <span className="inv-chip">{viewer.line_count} linhas</span>
              <span className="inv-chip">{formatBytes(viewer.bytes)}</span>
              {viewer.truncated ? <span className="inv-live-pill warn">prévia 512 KB</span> : null}
            </div>
            <div className="pn-inline">
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => copyText(viewer.content, `Conteúdo de ${viewer.filename} copiado.`)}
              >
                <Copy size={12} strokeWidth={2} /> Copiar config
              </button>
              <button type="button" className="btn btn-sm" onClick={() => revealPath(viewer.path)}>
                <FolderOpen size={12} strokeWidth={2} /> Abrir pasta
              </button>
              <button
                type="button"
                className="icon-btn"
                aria-label="Fechar visualizador"
                onClick={() => setViewer(null)}
              >
                <X size={14} strokeWidth={2} />
              </button>
            </div>
          </div>
          <div className="inv-bk-path-row">
            <code className="inv-bk-dev-path">{viewer.path}</code>
            <input
              className="input inv-bk-viewer-search"
              value={viewerQuery}
              placeholder="Filtrar linhas (ex.: bgp, vlan, pppoe, interface)…"
              aria-label="Filtrar linhas do backup"
              onChange={(e) => setViewerQuery(e.target.value)}
            />
          </div>
          <pre className="inv-log-box inv-bk-code-box">
            {viewerLines.length > 0 ? viewerLines.join("\n") : "Nenhuma linha casa com o filtro."}
          </pre>
        </section>
      ) : null}

      {diffView ? (
        <section className="card inv-bk-viewer">
          <div className="inv-live-sec-head">
            <div className="pn-inline">
              <GitCompare size={14} strokeWidth={2} />
              <strong>{diffView.title}</strong>
              <span className={"inv-live-pill " + (diffView.data.changed ? "warn" : "ok")}>
                {diffView.data.changed
                  ? `+${diffView.data.added_lines} / -${diffView.data.removed_lines} linhas`
                  : "Sem diferenças"}
              </span>
            </div>
            <button
              type="button"
              className="icon-btn"
              aria-label="Fechar comparação"
              onClick={() => setDiffView(null)}
            >
              <X size={14} strokeWidth={2} />
            </button>
          </div>
          <div className="inv-diff-box">
            {diffView.data.diff_text.split(/\r?\n/).map((line, idx) => (
              <div key={idx} className={"inv-diff-line " + diffLineTone(line)}>
                {line}
              </div>
            ))}
          </div>
        </section>
      ) : null}

      {overview.total_devices === 0 && overview.unmatched.length === 0 ? (
        <EmptyState
          icon={Archive}
          title="Nenhum equipamento cadastrado"
          text="Cadastre equipamentos na aba Equipamentos e execute o primeiro backup para acompanhar locais e versões aqui."
        />
      ) : filteredClients.length === 0 && filteredUnmatched.length === 0 ? (
        <EmptyState
          icon={SearchX}
          title="Nenhum backup encontrado"
          text="Nenhum equipamento ou pasta de backup casa com o filtro atual."
        />
      ) : (
        <>
          {filteredClients.map((g) => {
            const isOpen = !closedClients.has(g.display_name) || !!query.trim();
            return (
              <section key={g.display_name} className={"card inv-group" + (isOpen ? " is-open" : "")}>
                <header className="inv-group-head">
                  <button
                    type="button"
                    className="inv-group-toggle"
                    aria-expanded={isOpen}
                    onClick={() =>
                      setClosedClients((prev) => {
                        const next = new Set(prev);
                        if (next.has(g.display_name)) next.delete(g.display_name);
                        else next.add(g.display_name);
                        return next;
                      })
                    }
                  >
                    <span className={"inv-client-avatar" + (g.client ? "" : " is-generic")} aria-hidden="true">
                      <Archive size={15} strokeWidth={1.8} />
                    </span>
                    <div className="inv-group-heading">
                      <div className="inv-group-title-row">
                        <h3>{g.display_name}</h3>
                        <span className="inv-group-count">
                          {g.backed_up_devices}/{g.total_devices} com backup
                        </span>
                        {g.total_snapshots > 0 ? (
                          <span className="inv-chip">
                            {g.total_snapshots} {g.total_snapshots === 1 ? "versão" : "versões"} ·{" "}
                            {formatBytes(g.total_bytes)}
                          </span>
                        ) : null}
                      </div>
                      <div className="inv-group-meta">
                        <code className="inv-bk-client-path" title={g.client_dir}>
                          {g.client_dir}
                        </code>
                      </div>
                    </div>
                  </button>
                  <div className="card-extra inv-group-actions">
                    <button
                      type="button"
                      className="btn btn-sm"
                      title={`Abrir pasta de ${g.display_name}`}
                      onClick={() => revealPath(g.client_dir)}
                    >
                      <FolderOpen size={13} strokeWidth={2} /> Pasta
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm"
                      disabled={Boolean(batchProgress) || g.devices.length === 0}
                      onClick={() => void runBatchBackup(g.display_name, g.devices)}
                    >
                      <Archive size={13} strokeWidth={2} /> Backup cliente
                    </button>
                    <button
                      type="button"
                      className="icon-btn"
                      aria-label={isOpen ? `Recolher ${g.display_name}` : `Expandir ${g.display_name}`}
                      onClick={() =>
                        setClosedClients((prev) => {
                          const next = new Set(prev);
                          if (next.has(g.display_name)) next.delete(g.display_name);
                          else next.add(g.display_name);
                          return next;
                        })
                      }
                    >
                      {isOpen ? <ChevronDown size={16} strokeWidth={2} /> : <ChevronRight size={16} strokeWidth={2} />}
                    </button>
                  </div>
                </header>

                {isOpen ? (
                  <div className="card-rows inv-group-body">
                    <div className="inv-bk-list">
                      {g.devices.map((d) => {
                        const key = deviceKey(d.client, d.name);
                        const brand = detectVendorBrand(d.vendor, { name: d.name });
                        const isBusy = runningKeys.has(key);
                        const versionsOpen = expandedDevices.has(key);
                        const tone = !d.has_backup ? "unknown" : d.outdated ? "warn" : "ok";
                        const targetPath = d.latest_path ?? d.backup_dir;
                        return (
                          <div key={key} className="inv-bk-dev">
                            <div className="inv-bk-dev-top">
                              <div className="inv-bk-dev-id">
                                <span className={"inv-dash-led " + tone} />
                                {brand ? <VendorLogo brand={brand} size={16} /> : <Server size={15} strokeWidth={1.8} />}
                                <strong>{d.name}</strong>
                                <span className="inv-chip">{d.host}:{d.port}</span>
                                <span className="inv-chip">{d.vendor}</span>
                                {d.has_backup ? (
                                  <span className={"inv-live-pill " + (d.outdated ? "warn" : "ok")}>
                                    {d.outdated ? "Desatualizado (>7d)" : "Em dia"} ·{" "}
                                    {formatUnixShort(d.latest_modified_unix)}
                                  </span>
                                ) : (
                                  <span className="inv-chip">Sem backup salvo</span>
                                )}
                              </div>
                              <div className="inv-bk-dev-actions">
                                <button
                                  type="button"
                                  className="btn btn-sm btn-primary"
                                  disabled={isBusy || Boolean(batchProgress)}
                                  onClick={() => void backupOneDevice(d)}
                                >
                                  <Archive size={12} strokeWidth={2} className={isBusy ? "inv-spin" : ""} />{" "}
                                  {isBusy ? "Capturando…" : "Backup agora"}
                                </button>
                                {d.latest_path ? (
                                  <button
                                    type="button"
                                    className="btn btn-sm"
                                    onClick={() => void openFileViewer(d.latest_path!)}
                                  >
                                    <Eye size={12} strokeWidth={2} /> Ver último
                                  </button>
                                ) : null}
                                {d.snapshots.length > 0 ? (
                                  <button
                                    type="button"
                                    className={"btn btn-sm " + (versionsOpen ? "btn-primary" : "btn-ghost")}
                                    onClick={() =>
                                      setExpandedDevices((prev) => {
                                        const next = new Set(prev);
                                        if (next.has(key)) next.delete(key);
                                        else next.add(key);
                                        return next;
                                      })
                                    }
                                  >
                                    Versões ({d.snapshot_count})
                                  </button>
                                ) : null}
                                <button
                                  type="button"
                                  className="btn btn-sm btn-ghost"
                                  title={`Abrir pasta: ${d.backup_dir}`}
                                  onClick={() => revealPath(d.backup_dir)}
                                >
                                  <FolderOpen size={12} strokeWidth={2} /> Abrir pasta
                                </button>
                                <button
                                  type="button"
                                  className="btn btn-sm btn-ghost"
                                  title={`Abrir painel ao vivo de ${d.name}`}
                                  onClick={() => props.onOpenDevicePanel(d.client, d.name)}
                                >
                                  <ArrowUpRight size={12} strokeWidth={2} /> Painel
                                </button>
                              </div>
                            </div>

                            <div className="inv-bk-dev-where">
                              <span className="inv-desc">Local:</span>
                              <code className="inv-bk-dev-path" title={targetPath}>
                                {targetPath}
                              </code>
                              <button
                                type="button"
                                className="icon-btn"
                                title="Copiar caminho completo"
                                aria-label={`Copiar caminho de ${d.name}`}
                                onClick={() => copyText(targetPath, `Caminho de ${d.name} copiado.`)}
                              >
                                <Copy size={12} strokeWidth={2} />
                              </button>
                              {d.has_backup ? (
                                <span className="inv-chip">
                                  {formatBytes(d.latest_bytes)}
                                  {d.latest_lines > 0 ? ` · ${d.latest_lines} linhas` : ""}
                                  {d.snapshot_count > 1 ? ` · total ${formatBytes(d.total_bytes)}` : ""}
                                </span>
                              ) : (
                                <span className="inv-desc">(será criado ao rodar o 1º backup)</span>
                              )}
                            </div>

                            {versionsOpen ? (
                              <div className="inv-bk-versions">
                                {d.snapshots.map((snap, idx) => {
                                  const prev = d.snapshots[idx + 1];
                                  return (
                                    <div key={snap.full_path} className="inv-bk-ver-row">
                                      <div className="pn-inline">
                                        <code>{snap.filename}</code>
                                        <span className="inv-desc">{formatUnixShort(snap.modified_unix)}</span>
                                        <span className="inv-chip">{formatBytes(snap.bytes)}</span>
                                        {snap.line_count > 0 ? (
                                          <span className="inv-chip">{snap.line_count} linhas</span>
                                        ) : null}
                                      </div>
                                      <div className="pn-inline">
                                        <button
                                          type="button"
                                          className="btn btn-sm btn-ghost"
                                          onClick={() => void openFileViewer(snap.full_path)}
                                        >
                                          <Eye size={12} strokeWidth={2} /> Visualizar
                                        </button>
                                        {prev ? (
                                          <button
                                            type="button"
                                            className="btn btn-sm btn-ghost"
                                            onClick={() =>
                                              void compareSnapshots(
                                                d.name,
                                                d.vendor,
                                                prev.full_path,
                                                snap.full_path,
                                              )
                                            }
                                          >
                                            <GitCompare size={12} strokeWidth={2} /> Diff c/ anterior
                                          </button>
                                        ) : null}
                                      </div>
                                    </div>
                                  );
                                })}
                              </div>
                            ) : null}
                          </div>
                        );
                      })}
                    </div>
                  </div>
                ) : null}
              </section>
            );
          })}

          {filteredUnmatched.length > 0 ? (
            <section className="card inv-group is-open">
              <header className="inv-group-head">
                <div className="inv-group-toggle" style={{ cursor: "default" }}>
                  <span className="inv-client-avatar is-generic" aria-hidden="true">
                    <FolderOpen size={15} strokeWidth={1.8} />
                  </span>
                  <div className="inv-group-heading">
                    <div className="inv-group-title-row">
                      <h3>Backups arquivados / não cadastrados</h3>
                      <span className="inv-group-count">{filteredUnmatched.length} pasta(s)</span>
                    </div>
                    <div className="inv-group-meta">
                      <span className="inv-desc">
                        Pastas encontradas na área de backups sem equipamento correspondente no inventory.toml
                      </span>
                    </div>
                  </div>
                </div>
              </header>
              <div className="card-rows inv-group-body">
                <div className="inv-bk-list">
                  {filteredUnmatched.map((u) => (
                    <div key={u.backup_dir} className="inv-bk-dev">
                      <div className="inv-bk-dev-top">
                        <div className="inv-bk-dev-id">
                          <span className="inv-dash-led ok" />
                          <strong>
                            {u.client_folder} / {u.device_folder}
                          </strong>
                          <span className="inv-chip">
                            {u.snapshot_count} {u.snapshot_count === 1 ? "arquivo" : "arquivos"} ·{" "}
                            {formatBytes(u.total_bytes)}
                          </span>
                          <span className="inv-desc">{formatUnixShort(u.latest_modified_unix)}</span>
                        </div>
                        <div className="inv-bk-dev-actions">
                          {u.latest_path ? (
                            <button
                              type="button"
                              className="btn btn-sm"
                              onClick={() => void openFileViewer(u.latest_path!)}
                            >
                              <Eye size={12} strokeWidth={2} /> Ver último
                            </button>
                          ) : null}
                          <button
                            type="button"
                            className="btn btn-sm btn-ghost"
                            onClick={() => revealPath(u.backup_dir)}
                          >
                            <FolderOpen size={12} strokeWidth={2} /> Abrir pasta
                          </button>
                        </div>
                      </div>
                      <div className="inv-bk-dev-where">
                        <span className="inv-desc">Local:</span>
                        <code className="inv-bk-dev-path">{u.backup_dir}</code>
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            </section>
          ) : null}
        </>
      )}
    </div>
  );
}
