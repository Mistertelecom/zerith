import { useEffect, useState } from "react";
import {
  Copy,
  Play,
  Plus,
  RefreshCw,
  Save,
  Send,
  Trash2,
  X,
} from "lucide-react";
import {
  api,
  channelsApi,
  type AgentView,
  type ChannelConfig,
  type ChannelGroup,
  type ChannelKind,
  type ClientGroup,
  type Workflow,
  type WorkflowNode,
} from "../lib/api";
import { tr, type Lang } from "../lib/i18n";
import { BotEmblem } from "./BotEmblem";
import { secretRefs, ServerSecrets } from "./Servers";

const CHANNEL_KINDS: { kind: ChannelKind; label: string }[] = [
  { kind: "evolution_api", label: "Evolution API v2 (WhatsApp)" },
  { kind: "waha", label: "WAHA (WhatsApp HTTP API)" },
  { kind: "whatsapp_cloud", label: "WhatsApp Cloud API (Meta)" },
  { kind: "telegram", label: "Telegram Bot" },
  { kind: "discord_webhook", label: "Discord Webhook" },
  { kind: "slack_webhook", label: "Slack Webhook" },
  { kind: "generic_webhook", label: "Generic HTTP Webhook" },
  { kind: "desktop_notify", label: "Desktop Notification" },
];

export function NodeInspector(props: {
  node: WorkflowNode;
  workflowId: string;
  webhookBase: string;
  allNodes: WorkflowNode[];
  channels: ChannelConfig[];
  agents: AgentView[];
  models: { value: string; label: string }[];
  lang: Lang;
  onChange: (n: WorkflowNode) => void;
  onDelete: () => void;
  onOpenChannels: () => void;
  testInput: string;
  onTestInput: (v: string) => void;
  testOutput: string | null;
  testBusy: boolean;
  onTest: () => void;
  /** Servidor em "Executar em": segredos viram nomes + "definir no servidor". */
  runOn?: string | null;
}) {
  const { node, lang } = props;
  const cfg = node.config ?? {};
  const setCfg = (patch: Record<string, unknown>) =>
    props.onChange({ ...node, config: { ...cfg, ...patch } });
  const [invGroups, setInvGroups] = useState<ClientGroup[]>([]);
  useEffect(() => {
    if (node.kind !== "ssh_command") return;
    let alive = true;
    void api
      .inventoryList()
      .then((list) => alive && setInvGroups(list))
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [node.kind]);
  const webhookSlug = String(cfg.slug || props.workflowId);
  const webhookUrl = `${props.webhookBase}${webhookSlug}`;
  const supportsRetry = [
    "shell",
    "ssh_command",
    "http_request",
    "zabbix",
    "ai_agent",
    "notify_channel",
    "loop",
  ].includes(node.kind);

  const insertVar = (field: string, token: string) => {
    const cur = String(cfg[field] ?? "");
    setCfg({
      [field]: cur
        ? `${cur}${cur.endsWith(" ") || cur.endsWith("\n") ? "" : " "}${token}`
        : token,
    });
  };

  const renderVarChips = (field: string) => (
    <div className="wf-var-chips">
      {["{{prev}}", "{{date}}", "{{time}}"].map((t) => (
        <button
          key={t}
          type="button"
          className="wf-var-chip"
          onClick={() => insertVar(field, t)}
        >
          +{t}
        </button>
      ))}
      {props.allNodes
        .filter((n) => n.id !== node.id)
        .slice(0, 4)
        .map((n) => (
          <button
            key={n.id}
            type="button"
            className="wf-var-chip"
            title={n.label}
            onClick={() => insertVar(field, `{{node.${n.id}}}`)}
          >
            +{n.id}
          </button>
        ))}
    </div>
  );

  return (
    <>
      <div className="wf-field">
        <label>{tr(lang, "Nome do bloco", "Block label")}</label>
        <input
          value={node.label}
          onChange={(e) => props.onChange({ ...node, label: e.target.value })}
        />
      </div>

      {node.kind === "trigger_cron" ? (
        <CronEditor
          cron={String(cfg.cron ?? "0 8 * * *")}
          tz={typeof cfg.tz_offset_minutes === "number" ? cfg.tz_offset_minutes : undefined}
          lang={lang}
          onChange={(cron, tz) => setCfg({ cron, tz_offset_minutes: tz })}
        />
      ) : null}

      {node.kind === "trigger_webhook" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Slug da rota HTTP", "HTTP Route Slug")}</label>
            <input
              value={String(cfg.slug ?? "")}
              placeholder={props.workflowId}
              onChange={(e) => setCfg({ slug: e.target.value.replace(/[^a-zA-Z0-9_-]/g, "-") })}
            />
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Token secreto (gerado ao salvar se vazio; ?token= / Bearer)", "Secret token (generated on save if empty; ?token= / Bearer)")}</label>
            <input
              type="password"
              value={String(cfg.secret ?? "")}
              placeholder="meu-segredo-123"
              onChange={(e) => setCfg({ secret: e.target.value })}
            />
          </div>
          <div className="wf-field">
            <label>{tr(lang, "URL Local do Webhook", "Local Webhook URL")}</label>
            <div className="wf-webhook-box">
              <code className="mono">{webhookUrl}</code>
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => void navigator.clipboard?.writeText(webhookUrl)}
              >
                <Copy size={11} />
                <span>{tr(lang, "Copiar", "Copy")}</span>
              </button>
            </div>
            <p className="pn-hint" style={{ marginTop: 4 }}>
              {`curl -X POST "${webhookUrl}" -d '{"alert":"host-down"}'`}
            </p>
          </div>
        </>
      ) : null}

      {node.kind === "delay" ? (
        <div className="wf-field">
          <label>{tr(lang, "Aguardar (segundos, 1–300)", "Delay (seconds, 1–300)")}</label>
          <input
            type="number"
            min={1}
            max={300}
            value={Number(cfg.seconds ?? 5)}
            onChange={(e) =>
              setCfg({ seconds: Math.max(1, Math.min(300, Number(e.target.value) || 5)) })
            }
          />
        </div>
      ) : null}

      {node.kind === "loop" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Ação por item", "Per-item action")}</label>
            <select
              value={String(cfg.mode ?? "template")}
              onChange={(e) => setCfg({ mode: e.target.value })}
            >
              <option value="template">{tr(lang, "Formatar template ({{item}})", "Template ({{item}})")}</option>
              <option value="shell">{tr(lang, "Executar comando Shell", "Run Shell command")}</option>
              <option value="http">{tr(lang, "Chamada HTTP", "HTTP Request")}</option>
            </select>
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Lista de itens (1/linha ou JSON; vazio = {{prev}})", "Items (lines or JSON array; empty = {{prev}})")}</label>
            <textarea
              value={String(cfg.items ?? "")}
              placeholder={"192.168.1.1\n192.168.1.2"}
              onChange={(e) => setCfg({ items: e.target.value })}
            />
          </div>
          {String(cfg.mode ?? "template") === "shell" ? (
            <div className="wf-field">
              <label>{tr(lang, "Comando Shell (use {{item}})", "Shell command (use {{item}})")}</label>
              <textarea
                value={String(cfg.command ?? "echo {{item}}")}
                onChange={(e) => setCfg({ command: e.target.value })}
              />
              {renderVarChips("command")}
            </div>
          ) : String(cfg.mode ?? "template") === "http" ? (
            <div className="wf-field">
              <label>{tr(lang, "URL HTTP (use {{item}})", "HTTP URL (use {{item}})")}</label>
              <input
                value={String(cfg.url ?? "")}
                placeholder="https://api.exemplo.com/hosts/{{item}}"
                onChange={(e) => setCfg({ url: e.target.value })}
              />
            </div>
          ) : (
            <div className="wf-field">
              <label>{tr(lang, "Template (use {{item}} e {{index}})", "Template (use {{item}} & {{index}})")}</label>
              <textarea
                value={String(cfg.template ?? "{{item}}")}
                onChange={(e) => setCfg({ template: e.target.value })}
              />
              {renderVarChips("template")}
            </div>
          )}
          <div className="wf-field">
            <label>{tr(lang, "Separador na saída", "Output separator")}</label>
            <input
              value={String(cfg.separator ?? "\n")}
              onChange={(e) => setCfg({ separator: e.target.value })}
            />
          </div>
        </>
      ) : null}

      {node.kind === "shell" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Comando Shell / Script", "Shell / Script command")}</label>
            <textarea
              value={String(cfg.command ?? "")}
              onChange={(e) => setCfg({ command: e.target.value })}
            />
            {renderVarChips("command")}
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Timeout (segundos)", "Timeout (seconds)")}</label>
            <input
              type="number"
              value={Number(cfg.timeout_secs ?? 30)}
              onChange={(e) => setCfg({ timeout_secs: Number(e.target.value) || 30 })}
            />
          </div>
        </>
      ) : null}

      {node.kind === "ssh_command" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Equipamento do inventário (cliente/nome)", "Inventory device (client/name)")}</label>
            <input
              list="wf-inv-devices"
              value={String(cfg.device ?? "")}
              placeholder={tr(lang, "opcional: preenche host, porta, usuário e senha", "optional: fills host, port, user and password")}
              onChange={(e) => setCfg({ device: e.target.value })}
            />
            {invGroups.length > 0 ? (
              <datalist id="wf-inv-devices">
                {invGroups.flatMap((g) =>
                  g.devices.map((d) => {
                    const qualified = g.client ? `${g.client}/${d.name}` : d.name;
                    return (
                      <option
                        key={qualified}
                        value={qualified}
                        label={`${d.vendor} · ${d.host}:${d.port}`}
                      />
                    );
                  }),
                )}
              </datalist>
            ) : null}
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Segredo com a senha (sem chave)", "Password secret (no key)")}</label>
            <input
              value={String(cfg.password_secret ?? "")}
              placeholder="ex. dude-senha"
              onChange={(e) => setCfg({ password_secret: e.target.value })}
            />
          </div>
          <label className="pn-inline">
            <input
              type="checkbox"
              checked={Boolean(cfg.legacy_ssh)}
              onChange={(e) => setCfg({ legacy_ssh: e.target.checked })}
            />
            <span>{tr(lang, "Algoritmos antigos (ssh-rsa, DH group14-sha1)", "Legacy algorithms (ssh-rsa, DH group14-sha1)")}</span>
          </label>
          <div className="wf-field">
            <label>Host / IP</label>
            <input
              value={String(cfg.host ?? "")}
              placeholder="192.168.1.1"
              onChange={(e) => setCfg({ host: e.target.value })}
            />
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Usuário & Porta", "User & Port")}</label>
            <div className="pn-inline">
              <input
                value={String(cfg.user ?? "root")}
                onChange={(e) => setCfg({ user: e.target.value })}
              />
              <input
                type="number"
                style={{ width: 82 }}
                value={Number(cfg.port ?? 22)}
                onChange={(e) => setCfg({ port: Number(e.target.value) || 22 })}
              />
            </div>
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Comando remoto", "Remote command")}</label>
            <textarea
              value={String(cfg.command ?? "")}
              onChange={(e) => setCfg({ command: e.target.value })}
            />
            {renderVarChips("command")}
          </div>
        </>
      ) : null}

      {node.kind === "zabbix" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "URL do Zabbix", "Zabbix URL")}</label>
            <input
              value={String(cfg.url ?? "")}
              placeholder="https://zabbix.exemplo/zabbix"
              onChange={(e) => setCfg({ url: e.target.value })}
            />
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Segredo com o token de API & envio", "API token secret & auth")}</label>
            <div className="pn-inline">
              <input
                value={String(cfg.token_secret ?? "")}
                placeholder="zabbix-token"
                onChange={(e) => setCfg({ token_secret: e.target.value })}
              />
              <select
                style={{ width: 150 }}
                value={String(cfg.auth_mode ?? "header")}
                onChange={(e) => setCfg({ auth_mode: e.target.value })}
              >
                <option value="header">Bearer (6.4+/7.x)</option>
                <option value="auth_field">{tr(lang, "campo auth (antigo)", "auth field (old)")}</option>
              </select>
            </div>
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Consulta", "Query")}</label>
            <select
              value={String(cfg.operation ?? "problems")}
              onChange={(e) => setCfg({ operation: e.target.value })}
            >
              <option value="hosts_unavailable">{tr(lang, "Hosts indisponíveis (ICMP/agente/SNMP)", "Unavailable hosts (ICMP/agent/SNMP)")}</option>
              <option value="problems">{tr(lang, "Problemas ativos", "Active problems")}</option>
              <option value="raw">{tr(lang, "Método livre (raw)", "Raw method")}</option>
            </select>
          </div>
          {String(cfg.operation ?? "problems") === "raw" ? (
            <>
              <div className="wf-field">
                <label>{tr(lang, "Método", "Method")}</label>
                <input
                  value={String(cfg.method ?? "")}
                  placeholder="host.get"
                  onChange={(e) => setCfg({ method: e.target.value })}
                />
              </div>
              <div className="wf-field">
                <label>Params (JSON)</label>
                <textarea
                  value={String(cfg.params ?? "{}")}
                  onChange={(e) => setCfg({ params: e.target.value })}
                />
              </div>
            </>
          ) : (
            <div className="wf-field">
              <label>{tr(lang, "Grupos de hosts (vírgula, opcional)", "Host groups (comma, optional)")}</label>
              <input
                value={String(cfg.groups ?? "")}
                onChange={(e) => setCfg({ groups: e.target.value })}
              />
            </div>
          )}
          <label className="pn-inline">
            <input
              type="checkbox"
              checked={Boolean(cfg.insecure_tls)}
              onChange={(e) => setCfg({ insecure_tls: e.target.checked })}
            />
            <span>{tr(lang, "Aceitar certificado próprio (inseguro)", "Accept self-signed certificate (insecure)")}</span>
          </label>
        </>
      ) : null}

      {node.kind === "http_request" ? (
        <>
          <div className="wf-field">
            <label>Method & URL</label>
            <div className="pn-inline">
              <select
                style={{ width: 92 }}
                value={String(cfg.method ?? "GET")}
                onChange={(e) => setCfg({ method: e.target.value })}
              >
                {["GET", "POST", "PUT", "PATCH", "DELETE"].map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
              </select>
              <input
                value={String(cfg.url ?? "")}
                onChange={(e) => setCfg({ url: e.target.value })}
              />
            </div>
          </div>
          <div className="wf-field">
            <label>Body (JSON / text)</label>
            <textarea
              value={String(cfg.body ?? "")}
              onChange={(e) => setCfg({ body: e.target.value })}
            />
            {renderVarChips("body")}
          </div>
        </>
      ) : null}

      {node.kind === "transform" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Modo", "Mode")}</label>
            <select
              value={String(cfg.mode ?? "template")}
              onChange={(e) => setCfg({ mode: e.target.value })}
            >
              <option value="template">{tr(lang, "Formatar template", "Template")}</option>
              <option value="json_path">{tr(lang, "Extrair JSON (a.b.0)", "JSON path (a.b.0)")}</option>
              <option value="filter_lines">{tr(lang, "Filtrar linhas", "Filter lines")}</option>
              <option value="dedup_lines">{tr(lang, "Filtrar apenas inéditos (Anti-repetição)", "Only unseen lines (Deduplicate)")}</option>
              <option value="offline_report">{tr(lang, "Relatório de offline (Dude / Zabbix)", "Offline report (Dude / Zabbix)")}</option>
            </select>
          </div>
          {String(cfg.mode ?? "") === "offline_report" ? (
            <div className="wf-field">
              <label>{tr(lang, "Campo de status & valores de queda (RouterOS)", "Status field & down values (RouterOS)")}</label>
              <div className="pn-inline">
                <input
                  value={String(cfg.status_field ?? "status")}
                  onChange={(e) => setCfg({ status_field: e.target.value })}
                />
                <input
                  value={String(cfg.down_values ?? "down")}
                  onChange={(e) => setCfg({ down_values: e.target.value })}
                />
              </div>
            </div>
          ) : String(cfg.mode ?? "template") === "template" ? (
            <div className="wf-field">
              <label>Template</label>
              <textarea
                value={String(cfg.template ?? "{{prev}}")}
                onChange={(e) => setCfg({ template: e.target.value })}
              />
              {renderVarChips("template")}
            </div>
          ) : (
            <div className="wf-field">
              <label>
                {String(cfg.mode ?? "") === "dedup_lines"
                  ? tr(lang, "Chave de memória (opcional, ex: videos-yt)", "Seen key (optional, e.g. videos-yt)")
                  : tr(lang, "Caminho / Padrão", "Path / Pattern")}
              </label>
              <input
                value={String(cfg.pattern ?? "")}
                placeholder={String(cfg.mode ?? "") === "dedup_lines" ? node.id : ""}
                onChange={(e) => setCfg({ pattern: e.target.value })}
              />
            </div>
          )}
        </>
      ) : null}

      {node.kind === "condition" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Regra", "Rule")}</label>
            <select
              value={String(cfg.mode ?? "not_empty")}
              onChange={(e) => setCfg({ mode: e.target.value })}
            >
              <option value="not_empty">{tr(lang, "Não está vazio", "Is not empty")}</option>
              <option value="contains">{tr(lang, "Contém texto", "Contains text")}</option>
              <option value="not_contains">{tr(lang, "Não contém texto", "Does not contain")}</option>
              <option value="equals">{tr(lang, "Igual a", "Equals")}</option>
            </select>
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Texto / Padrão", "Pattern")}</label>
            <input
              value={String(cfg.pattern ?? "")}
              onChange={(e) => setCfg({ pattern: e.target.value })}
            />
          </div>
        </>
      ) : null}

      {node.kind === "ai_agent" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Bot especialista (opcional)", "Specialist Bot (optional)")}</label>
            <select
              value={String(cfg.bot_name ?? "")}
              onChange={(e) => setCfg({ bot_name: e.target.value })}
            >
              <option value="">{tr(lang, "Nenhum (usar prompt abaixo)", "None (use prompt below)")}</option>
              {props.agents.map((a) => (
                <option key={a.name} value={a.name}>
                  @{a.name}
                </option>
              ))}
            </select>
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Modelo", "Model")}</label>
            <select
              value={String(cfg.model ?? "")}
              onChange={(e) => setCfg({ model: e.target.value })}
            >
              <option value="">{tr(lang, "Padrão configurado no Zerith", "Zerith default model")}</option>
              {props.models.map((m) => (
                <option key={m.value} value={m.value}>
                  {m.label}
                </option>
              ))}
            </select>
          </div>
          <div className="wf-field">
            <label>System Prompt</label>
            <textarea
              value={String(cfg.system ?? "")}
              onChange={(e) => setCfg({ system: e.target.value })}
            />
          </div>
          <div className="wf-field">
            <label>Prompt</label>
            <textarea
              value={String(cfg.prompt ?? "{{prev}}")}
              onChange={(e) => setCfg({ prompt: e.target.value })}
            />
            {renderVarChips("prompt")}
          </div>
          <div className="wf-pin-box" style={{ borderStyle: "solid" }}>
            <label className="pn-inline">
              <input
                type="checkbox"
                checked={Boolean(cfg.use_tools)}
                onChange={(e) => setCfg({ use_tools: e.target.checked })}
              />
              <span>
                {tr(
                  lang,
                  "Usar Skills, Plugins, MCP & Memória em Loop",
                  "Enable Skills, Plugins, MCP & Memory Agent Loop",
                )}
              </span>
            </label>
            {cfg.use_tools ? (
              <div className="wf-retry-row">
                <div className="wf-field">
                  <label>{tr(lang, "Máx. voltas (1–20)", "Max loop steps (1–20)")}</label>
                  <input
                    type="number"
                    min={1}
                    max={20}
                    value={Number(cfg.max_turns ?? 6)}
                    onChange={(e) =>
                      setCfg({ max_turns: Math.max(1, Math.min(20, Number(e.target.value) || 6)) })
                    }
                  />
                </div>
                <div className="wf-field">
                  <label>{tr(lang, "Modo de ferramentas", "Tool access mode")}</label>
                  <select
                    value={String(cfg.tool_mode ?? "safe")}
                    onChange={(e) => setCfg({ tool_mode: e.target.value })}
                  >
                    <option value="safe">{tr(lang, "Seguro (Leitura + Web/MCP)", "Safe (Read + Web/MCP)")}</option>
                    <option value="bypass">{tr(lang, "Autônomo total (Bypass)", "Autonomous (Bypass)")}</option>
                  </select>
                </div>
              </div>
            ) : null}
          </div>
        </>
      ) : null}

      {node.kind === "notify_channel" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Canal global", "Global channel")}</label>
            <div className="pn-inline">
              <select
                value={String(cfg.channel_id ?? "")}
                onChange={(e) => setCfg({ channel_id: e.target.value })}
              >
                <option value="">{tr(lang, "-- Escolha um canal --", "-- Select channel --")}</option>
                {props.channels.map((ch) => (
                  <option key={ch.id} value={ch.id}>
                    {ch.name} ({ch.kind})
                  </option>
                ))}
              </select>
              <button type="button" className="btn btn-sm" onClick={props.onOpenChannels}>
                +
              </button>
            </div>
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Destino opcional (número / chat_id)", "Optional target override")}</label>
            <input
              value={String(cfg.target ?? "")}
              placeholder="5511999999999"
              onChange={(e) => setCfg({ target: e.target.value })}
            />
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Mensagem", "Message")}</label>
            <textarea
              value={String(cfg.message ?? "{{prev}}")}
              onChange={(e) => setCfg({ message: e.target.value })}
            />
            {renderVarChips("message")}
          </div>
          <label className="pn-inline">
            <input
              type="checkbox"
              checked={Boolean(cfg.only_on_change)}
              onChange={(e) => setCfg({ only_on_change: e.target.checked })}
            />
            <span>{tr(lang, "Enviar somente se o texto mudar", "Only send when message changes")}</span>
          </label>
          <p className="pn-hint">
            {tr(
              lang,
              "Suprime alertas repetidos quando a mensagem interpolada for igual ao último envio.",
              "Suppresses duplicate alerts when the rendered message matches the last delivery.",
            )}
          </p>
          <div className="wf-field">
            <label>{tr(lang, "Anexar arquivo (opcional)", "Attach file (optional)")}</label>
            <select
              value={String(cfg.attach_node ?? "")}
              onChange={(e) => setCfg({ attach_node: e.target.value || undefined })}
            >
              <option value="">{tr(lang, "-- Nenhum bloco Salvar arquivo --", "-- No Save file block --")}</option>
              {props.allNodes
                .filter((n) => n.kind === "save_file")
                .map((n) => (
                  <option key={n.id} value={n.id}>
                    {n.label}
                  </option>
                ))}
            </select>
            {!cfg.attach_node ? (
              <input
                value={String(cfg.attachment ?? "")}
                placeholder={tr(lang, "ou caminho / URL: reports/rel-{{date}}.pdf", "or path / URL: reports/rel-{{date}}.pdf")}
                onChange={(e) => setCfg({ attachment: e.target.value })}
              />
            ) : null}
            <p className="pn-hint">
              {tr(
                lang,
                "Vai como arquivo na Evolution, WAHA e Telegram; nos outros canais só o texto.",
                "Sent as a file on Evolution, WAHA and Telegram; other channels get the text only.",
              )}
            </p>
          </div>
        </>
      ) : null}

      {node.kind === "save_file" ? (
        <>
          <div className="wf-field">
            <label>{tr(lang, "Caminho do arquivo", "File path")}</label>
            <input
              value={String(cfg.path ?? "reports/report-{{date}}.md")}
              onChange={(e) => setCfg({ path: e.target.value })}
            />
          </div>
          <label className="pn-inline">
            <input
              type="checkbox"
              checked={Boolean(cfg.append)}
              onChange={(e) => setCfg({ append: e.target.checked })}
            />
            <span>{tr(lang, "Acrescentar ao final (append)", "Append to file")}</span>
          </label>
        </>
      ) : null}

      {props.runOn && (secretRefs(cfg).length || node.kind === "ssh_command" || node.kind === "notify_channel") ? (
        <ServerSecrets serverId={props.runOn} refs={secretRefs(cfg)} />
      ) : null}

      {supportsRetry ? (
        <div className="wf-retry-row">
          <div className="wf-field">
            <label>{tr(lang, "Tentativas (0–5)", "Retries (0–5)")}</label>
            <input
              type="number"
              min={0}
              max={5}
              value={Number(cfg.retry_count ?? 0)}
              onChange={(e) =>
                setCfg({ retry_count: Math.max(0, Math.min(5, Number(e.target.value) || 0)) })
              }
            />
          </div>
          <div className="wf-field">
            <label>{tr(lang, "Espera (s)", "Delay (s)")}</label>
            <input
              type="number"
              min={1}
              max={60}
              value={Number(cfg.retry_delay_secs ?? 2)}
              onChange={(e) =>
                setCfg({ retry_delay_secs: Math.max(1, Math.min(60, Number(e.target.value) || 2)) })
              }
            />
          </div>
        </div>
      ) : null}

      <div className="wf-pin-box">
        <label className="pn-inline">
          <input
            type="checkbox"
            checked={Boolean(cfg.pin_enabled)}
            onChange={(e) => setCfg({ pin_enabled: e.target.checked })}
          />
          <span>{tr(lang, "Fixar saída mock (pular execução real)", "Pin mock output (skip real run)")}</span>
        </label>
        {Boolean(cfg.pin_enabled) || String(cfg.pinned_output ?? "") ? (
          <textarea
            rows={2}
            value={String(cfg.pinned_output ?? "")}
            placeholder={tr(lang, "Saída simulada para testar os próximos blocos...", "Mocked output for downstream testing...")}
            onChange={(e) => setCfg({ pinned_output: e.target.value })}
          />
        ) : null}
        {props.testOutput != null ? (
          <button
            type="button"
            className="wf-var-chip"
            onClick={() => setCfg({ pin_enabled: true, pinned_output: props.testOutput })}
          >
            {tr(lang, "Fixar último resultado de teste", "Pin latest test output")}
          </button>
        ) : null}
      </div>

      <div style={{ borderTop: "1px solid var(--line-faint)", paddingTop: 10, display: "grid", gap: 8 }}>
        <div className="wf-field">
          <label>{tr(lang, "Testar este bloco (entrada opcional)", "Test this block (optional input)")}</label>
          <input
            value={props.testInput}
            placeholder="{{prev}} sample..."
            onChange={(e) => props.onTestInput(e.target.value)}
          />
        </div>
        <div className="pn-inline">
          <button
            type="button"
            className="btn btn-sm"
            onClick={props.onTest}
            disabled={props.testBusy}
          >
            <Play size={12} />
            <span>{props.testBusy ? "..." : tr(lang, "Testar bloco", "Test block")}</span>
          </button>
          <span className="pn-spacer" />
          <button type="button" className="btn btn-sm" onClick={props.onDelete}>
            <Trash2 size={12} />
            <span>{tr(lang, "Remover bloco", "Delete block")}</span>
          </button>
        </div>
        {props.testOutput != null ? <div className="wf-run-log">{props.testOutput}</div> : null}
      </div>
    </>
  );
}

function CronEditor(props: {
  cron: string;
  tz: number | undefined;
  lang: Lang;
  onChange: (cron: string, tz: number | undefined) => void;
}) {
  const { lang } = props;
  const applyPreset = (expr: string) => props.onChange(expr, props.tz);

  return (
    <>
      <div className="wf-field">
        <label>{tr(lang, "Atalhos de agendamento", "Quick schedule presets")}</label>
        <div className="wf-presets">
          <button type="button" className="wf-var-chip" onClick={() => applyPreset("0 8 * * *")}>
            {tr(lang, "Todo dia 08:00", "Daily 08:00")}
          </button>
          <button type="button" className="wf-var-chip" onClick={() => applyPreset("*/15 * * * *")}>
            {tr(lang, "A cada 15 min", "Every 15m")}
          </button>
          <button type="button" className="wf-var-chip" onClick={() => applyPreset("0 * * * *")}>
            {tr(lang, "Toda hora", "Hourly")}
          </button>
          <button type="button" className="wf-var-chip" onClick={() => applyPreset("30 8 * * 1-5")}>
            {tr(lang, "Seg–Sex 08:30", "Weekdays 08:30")}
          </button>
        </div>
      </div>
      <div className="wf-field">
        <label>Cron (min hour dom month dow)</label>
        <input
          className="mono"
          value={props.cron}
          onChange={(e) => props.onChange(e.target.value, props.tz)}
        />
      </div>
      <div className="wf-field">
        <label>{tr(lang, "Fuso UTC (minutos)", "UTC Offset (minutes)")}</label>
        <input
          type="number"
          value={props.tz ?? ""}
          placeholder={tr(lang, "vazio = fuso do sistema", "empty = system timezone")}
          onChange={(e) =>
            props.onChange(props.cron, e.target.value === "" ? undefined : Number(e.target.value))
          }
        />
      </div>
    </>
  );
}

/** Aviso de falha das execuções agendadas: canais, destino por canal e N. */
export function AlertSettings(props: {
  workflow: Workflow;
  channels: ChannelConfig[];
  lang: Lang;
  onChange: (patch: Partial<Workflow>) => void;
}) {
  const { workflow: wf, lang } = props;
  const chosen = wf.alert_channels ?? [];
  const targets = wf.alert_target ?? {};
  const toggle = (id: string, on: boolean) => {
    const next = on ? [...chosen, id] : chosen.filter((c) => c !== id);
    const nextTargets = { ...targets };
    if (!on) delete nextTargets[id];
    props.onChange({ alert_channels: next, alert_target: nextTargets });
  };
  return (
    <div className="wf-field">
      <label>{tr(lang, "Alerta de falha", "Failure alert")}</label>
      <p className="pn-hint">
        {tr(
          lang,
          "Avisa uma vez quando falha e outra quando volta a funcionar. Sem canal marcado usa o canal padrão do servidor.",
          "Alerts once on failure and once on recovery. With no channel checked, the server's default channel is used.",
        )}
      </p>
      {props.channels.length ? null : (
        <p className="pn-hint">{tr(lang, "Nenhum canal cadastrado.", "No channels yet.")}</p>
      )}
      {props.channels.map((ch) => {
        const on = chosen.includes(ch.id);
        return (
          <div key={ch.id} style={{ display: "grid", gap: 4 }}>
            <label className="pn-inline" style={{ fontWeight: 400 }}>
              <input type="checkbox" checked={on} onChange={(e) => toggle(ch.id, e.target.checked)} />
              <span>
                {ch.name} ({ch.kind})
              </span>
            </label>
            {on ? (
              <input
                aria-label={tr(lang, `Destino em ${ch.name}`, `Target on ${ch.name}`)}
                value={targets[ch.id] ?? ""}
                placeholder={String(ch.config.default_target ?? "") || tr(lang, "destino padrão do canal", "channel default target")}
                onChange={(e) => {
                  const next = { ...targets };
                  if (e.target.value.trim()) next[ch.id] = e.target.value;
                  else delete next[ch.id];
                  props.onChange({ alert_target: next });
                }}
              />
            ) : null}
          </div>
        );
      })}
      <label className="pn-inline" style={{ fontWeight: 400 }}>
        <span>{tr(lang, "Avisar após", "Alert after")}</span>
        <input
          type="number"
          min={1}
          style={{ width: 64 }}
          value={wf.alert_after_failures ?? 1}
          onChange={(e) => {
            const n = Math.max(1, Math.floor(Number(e.target.value) || 1));
            props.onChange({ alert_after_failures: n === 1 ? null : n });
          }}
        />
        <span>{tr(lang, "falha(s) seguida(s)", "failure(s) in a row")}</span>
      </label>
    </div>
  );
}

export function ChannelsModal(props: {
  channels: ChannelConfig[];
  lang: Lang;
  onClose: () => void;
  onUpdated: () => void;
}) {
  const { lang } = props;
  const [selectedId, setSelectedId] = useState<string | null>(props.channels[0]?.id ?? null);
  const [draft, setDraft] = useState<ChannelConfig>(() =>
    props.channels[0]
      ? structuredClone(props.channels[0])
      : newBlankChannel(),
  );
  const [msg, setMsg] = useState<{ text: string; tone: "ok" | "err" | "" } | null>(null);
  const [busy, setBusy] = useState(false);
  const [groups, setGroups] = useState<ChannelGroup[] | null>(null);

  const selectChannel = (ch: ChannelConfig) => {
    setSelectedId(ch.id);
    setDraft(structuredClone(ch));
    setMsg(null);
    setGroups(null);
  };

  const createNew = () => {
    const fresh = newBlankChannel();
    setSelectedId(fresh.id);
    setDraft(fresh);
    setMsg(null);
  };

  const setCfg = (patch: Record<string, unknown>) =>
    setDraft((prev) => ({ ...prev, config: { ...prev.config, ...patch } }));

  const save = async () => {
    setBusy(true);
    setMsg(null);
    try {
      const saved = await channelsApi.save({ ...draft, updated_at_ms: Date.now() });
      setDraft(structuredClone(saved));
      setSelectedId(saved.id);
      props.onUpdated();
      setMsg({ text: tr(lang, "Canal salvo com sucesso!", "Channel saved!"), tone: "ok" });
    } catch (e) {
      setMsg({ text: String(e), tone: "err" });
    } finally {
      setBusy(false);
    }
  };

  /** Salva o rascunho (o núcleo lê o canal do banco) e roda `action`. */
  const withSaved = async (action: () => Promise<string | void>) => {
    setBusy(true);
    setMsg(null);
    try {
      await channelsApi.save({ ...draft, updated_at_ms: Date.now() });
      const res = await action();
      props.onUpdated();
      if (res) setMsg({ text: res, tone: "ok" });
    } catch (e) {
      setMsg({ text: String(e), tone: "err" });
    } finally {
      setBusy(false);
    }
  };
  const test = () => withSaved(() => channelsApi.test(draft.id));
  const checkConnection = () => withSaved(() => channelsApi.check(draft.id));
  const pickGroup = () =>
    withSaved(async () => {
      const list = await channelsApi.groups(draft.id);
      setGroups(list);
      if (!list.length) return tr(lang, "Nenhum grupo nesta instância.", "No groups in this instance.");
    });

  const cfg = draft.config ?? {};

  return (
    <div className="wf-modal-backdrop" onMouseDown={props.onClose}>
      <div className="wf-modal" onMouseDown={(e) => e.stopPropagation()}>
        <aside className="wf-rail">
          <div className="wf-rail-head">
            <span className="wf-rail-title">{tr(lang, "Canais Globais", "Global Channels")}</span>
            <button type="button" className="btn btn-sm" onClick={createNew}>
              <Plus size={14} />
            </button>
          </div>
          <div className="wf-rail-list">
            {props.channels.map((c) => (
              <button
                key={c.id}
                type="button"
                className={"wf-roster-card" + (selectedId === c.id ? " on" : "")}
                onClick={() => selectChannel(c)}
              >
                <BotEmblem icon="bell" size={30} />
                <div className="wf-roster-meta">
                  <span className="wf-roster-name">{c.name}</span>
                  <span className="wf-roster-sub">{c.kind}</span>
                </div>
              </button>
            ))}
          </div>
        </aside>

        <div style={{ display: "flex", flexDirection: "column", minHeight: 0 }}>
          <div className="wf-topbar">
            <strong style={{ flex: 1 }}>
              {tr(lang, "Configurar Canal de Entrega", "Configure Delivery Channel")}
            </strong>
            <button type="button" className="icon-btn sm" onClick={props.onClose}>
              <X size={16} />
            </button>
          </div>

          <div className="wf-insp-body" style={{ flex: 1 }}>
            <div className="wf-field">
              <label>{tr(lang, "Nome do canal", "Channel name")}</label>
              <input
                value={draft.name}
                onChange={(e) => setDraft((d) => ({ ...d, name: e.target.value }))}
              />
            </div>

            <div className="wf-field">
              <label>{tr(lang, "Provedor", "Provider")}</label>
              <select
                value={draft.kind}
                onChange={(e) => setDraft((d) => ({ ...d, kind: e.target.value as ChannelKind }))}
              >
                {CHANNEL_KINDS.map((k) => (
                  <option key={k.kind} value={k.kind}>
                    {k.label}
                  </option>
                ))}
              </select>
            </div>

            {draft.kind === "evolution_api" || draft.kind === "waha" ? (
              <>
                <div className="wf-field">
                  <label>Base URL</label>
                  <input
                    value={String(cfg.base_url ?? "")}
                    placeholder="https://api.seuservidor.com"
                    onChange={(e) => setCfg({ base_url: e.target.value })}
                  />
                </div>
                <div className="wf-field">
                  <label>{draft.kind === "waha" ? "Session" : "Instance"}</label>
                  <input
                    value={String(draft.kind === "waha" ? cfg.session ?? "default" : cfg.instance ?? "")}
                    onChange={(e) =>
                      setCfg(draft.kind === "waha" ? { session: e.target.value } : { instance: e.target.value })
                    }
                  />
                </div>
                <div className="wf-field">
                  <label>API Key</label>
                  <input
                    type="password"
                    value={String(cfg.api_key ?? "")}
                    onChange={(e) => setCfg({ api_key: e.target.value })}
                  />
                </div>
                <div className="wf-field">
                  <label>{tr(lang, "Número ou grupo padrão", "Default phone or group")}</label>
                  <div className="pn-inline">
                    <input
                      value={String(cfg.default_target ?? "")}
                      placeholder="11999999999 / 120363...@g.us"
                      onChange={(e) => setCfg({ default_target: e.target.value })}
                    />
                    {draft.kind === "evolution_api" ? (
                      <button type="button" className="btn btn-sm" disabled={busy} onClick={() => void pickGroup()}>
                        {tr(lang, "Escolher grupo", "Pick group")}
                      </button>
                    ) : null}
                  </div>
                  <p className="pn-hint">
                    {tr(
                      lang,
                      "Número com DDD (o 55 entra sozinho) ou o JID do grupo, terminado em @g.us.",
                      "Phone with area code (Brazil's 55 is added) or the group JID ending in @g.us.",
                    )}
                  </p>
                  {groups && groups.length ? (
                    <select
                      aria-label={tr(lang, "Grupos da instância", "Instance groups")}
                      value=""
                      onChange={(e) => {
                        if (e.target.value) setCfg({ default_target: e.target.value });
                        setGroups(null);
                      }}
                    >
                      <option value="">{tr(lang, "-- Escolha o grupo --", "-- Select group --")}</option>
                      {groups.map((g) => (
                        <option key={g.id} value={g.id}>
                          {g.name}
                          {g.size ? ` (${g.size})` : ""}
                        </option>
                      ))}
                    </select>
                  ) : null}
                </div>
                <p className="pn-hint">
                  {tr(
                    lang,
                    "Protocolo não oficial do WhatsApp: use um número dedicado, que pode ser banido. Guia em docs/whatsapp.md.",
                    "Unofficial WhatsApp protocol: use a dedicated number, it may be banned. Guide in docs/whatsapp.md.",
                  )}
                </p>
              </>
            ) : null}

            {draft.kind === "whatsapp_cloud" ? (
              <>
                <div className="wf-field">
                  <label>Phone Number ID</label>
                  <input
                    value={String(cfg.phone_number_id ?? "")}
                    onChange={(e) => setCfg({ phone_number_id: e.target.value })}
                  />
                </div>
                <div className="wf-field">
                  <label>Access Token</label>
                  <input
                    type="password"
                    value={String(cfg.access_token ?? "")}
                    onChange={(e) => setCfg({ access_token: e.target.value })}
                  />
                </div>
                <div className="wf-field">
                  <label>{tr(lang, "Número destino padrão", "Default recipient number")}</label>
                  <input
                    value={String(cfg.default_target ?? "")}
                    placeholder="5511999999999"
                    onChange={(e) => setCfg({ default_target: e.target.value })}
                  />
                </div>
                <div className="wf-field">
                  <label>{tr(lang, "Versão do Graph API", "Graph API version")}</label>
                  <input
                    value={String(cfg.graph_version ?? "")}
                    placeholder="v26.0"
                    onChange={(e) => setCfg({ graph_version: e.target.value })}
                  />
                </div>
                <div className="wf-field">
                  <label>{tr(lang, "Template aprovado (opcional)", "Approved template (optional)")}</label>
                  <div className="pn-inline">
                    <input
                      value={String(cfg.template_name ?? "")}
                      placeholder="alerta_zerith"
                      onChange={(e) => setCfg({ template_name: e.target.value })}
                    />
                    <input
                      style={{ maxWidth: 90 }}
                      aria-label={tr(lang, "Idioma do template", "Template language")}
                      value={String(cfg.template_language ?? "")}
                      placeholder="pt_BR"
                      onChange={(e) => setCfg({ template_language: e.target.value })}
                    />
                  </div>
                  <p className="pn-hint">
                    {tr(
                      lang,
                      "Fora da janela de 24 h a Meta só aceita template; o aviso vai na variável {{1}} do corpo. A Cloud API não envia para grupos.",
                      "Outside the 24 h window Meta only accepts templates; the alert fills body variable {{1}}. The Cloud API cannot send to groups.",
                    )}
                  </p>
                </div>
              </>
            ) : null}

            {draft.kind === "telegram" ? (
              <>
                <div className="wf-field">
                  <label>Bot Token</label>
                  <input
                    type="password"
                    value={String(cfg.bot_token ?? "")}
                    onChange={(e) => setCfg({ bot_token: e.target.value })}
                  />
                </div>
                <div className="wf-field">
                  <label>Default Chat ID</label>
                  <input
                    value={String(cfg.default_target ?? "")}
                    onChange={(e) => setCfg({ default_target: e.target.value })}
                  />
                </div>
              </>
            ) : null}

            {draft.kind === "discord_webhook" ||
            draft.kind === "slack_webhook" ||
            draft.kind === "generic_webhook" ? (
              <div className="wf-field">
                <label>Webhook URL</label>
                <input
                  value={String(cfg.webhook_url ?? "")}
                  placeholder="https://..."
                  onChange={(e) => setCfg({ webhook_url: e.target.value })}
                />
              </div>
            ) : null}

            {draft.kind === "generic_webhook" ? (
              <div className="wf-field">
                <label>Auth Header (optional, e.g. Bearer xxx)</label>
                <input
                  type="password"
                  value={String(cfg.auth_header ?? "")}
                  onChange={(e) => setCfg({ auth_header: e.target.value })}
                />
              </div>
            ) : null}

            <div className="pn-inline" style={{ marginTop: 6 }}>
              <button
                type="button"
                className="btn btn-sm btn-primary"
                onClick={() => void save()}
                disabled={busy}
              >
                <Save size={13} />
                <span>{tr(lang, "Salvar", "Save")}</span>
              </button>
              {["evolution_api", "waha", "whatsapp_cloud", "telegram"].includes(draft.kind) ? (
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => void checkConnection()}
                  disabled={busy}
                >
                  <RefreshCw size={13} />
                  <span>{tr(lang, "Testar conexão", "Test connection")}</span>
                </button>
              ) : null}
              <button type="button" className="btn btn-sm" onClick={() => void test()} disabled={busy}>
                <Send size={13} />
                <span>{tr(lang, "Enviar Teste", "Send Test")}</span>
              </button>
              {props.channels.some((c) => c.id === draft.id) ? (
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={busy}
                  onClick={async () => {
                    setBusy(true);
                    setMsg(null);
                    try {
                      await channelsApi.delete(draft.id);
                      props.onUpdated();
                      createNew();
                      setMsg({ text: tr(lang, "Canal removido!", "Channel deleted!"), tone: "ok" });
                    } catch (e) {
                      setMsg({ text: String(e), tone: "err" });
                    } finally {
                      setBusy(false);
                    }
                  }}
                >
                  <Trash2 size={13} />
                </button>
              ) : null}
            </div>
            {msg ? <div className={"wf-banner-msg " + msg.tone}>{msg.text}</div> : null}
          </div>
        </div>
      </div>
    </div>
  );
}

function newBlankChannel(): ChannelConfig {
  return {
    id: `ch-${Date.now()}`,
    name: "WhatsApp NOC",
    kind: "evolution_api",
    enabled: true,
    config: { base_url: "", instance: "", api_key: "", default_target: "" },
    updated_at_ms: Date.now(),
  };
}
