import { useCallback, useEffect, useRef, useState } from "react";
import {
  Check,
  Copy,
  Loader2,
  Play,
  QrCode,
  RefreshCw,
  Save,
  Smartphone,
  Square,
  TriangleAlert,
} from "lucide-react";
import {
  mobileApi,
  trayApi,
  type MobilePairing,
  type MobileStatus,
  type PairedDeviceView,
  type TrayPrefs,
} from "../lib/api";
import { Card, Field } from "./ui";

function stateBadge(state: string): { label: string; color: string; bg: string } {
  switch (state) {
    case "online":
      return { label: "Online", color: "var(--ok, #6fd987)", bg: "rgba(76, 199, 100, 0.14)" };
    case "connecting":
      return { label: "Conectando…", color: "#f1c06a", bg: "rgba(233, 173, 63, 0.14)" };
    case "error":
      return { label: "Erro", color: "#ff8a8a", bg: "rgba(255, 107, 107, 0.14)" };
    case "unconfigured":
      return { label: "Não configurado", color: "var(--ink-2, #a4acb9)", bg: "rgba(255, 255, 255, 0.06)" };
    default:
      return { label: "Parado", color: "var(--ink-2, #a4acb9)", bg: "rgba(255, 255, 255, 0.06)" };
  }
}

function relativeSeen(ts: number): string {
  if (!ts) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (diffSec < 15) return "agora";
  if (diffSec < 60) return `há ${diffSec}s`;
  const min = Math.floor(diffSec / 60);
  if (min < 60) return `há ${min} min`;
  const hrs = Math.floor(min / 60);
  if (hrs < 24) return `há ${hrs} h`;
  return `há ${Math.floor(hrs / 24)} d`;
}

export function DevicesTab() {
  const [status, setStatus] = useState<MobileStatus | null>(null);
  const [gateway, setGateway] = useState("");
  const [token, setToken] = useState("");
  const [name, setName] = useState("");
  const [bind, setBind] = useState("127.0.0.1:8787");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [pairing, setPairing] = useState<MobilePairing | null>(null);
  const [pairingFading, setPairingFading] = useState(false);
  const [connectedDevice, setConnectedDevice] = useState<PairedDeviceView | null>(null);
  const [devices, setDevices] = useState<PairedDeviceView[]>([]);
  const [devicesSupported, setDevicesSupported] = useState<boolean>(true);
  const [copied, setCopied] = useState<"code" | "link" | null>(null);
  const [trayPrefs, setTrayPrefs] = useState<TrayPrefs | null>(null);
  const [trayBusy, setTrayBusy] = useState<string | null>(null);

  const baselineIdsRef = useRef<Set<string>>(new Set());
  const pairingStartedAtRef = useRef<number>(0);

  const applyStatus = useCallback((st: MobileStatus, syncInputs: boolean) => {
    setStatus(st);
    if (syncInputs) {
      setGateway(st.gateway || "");
      setName(st.name || "");
      setBind(st.bind || "127.0.0.1:8787");
    }
  }, []);

  const refreshDevices = useCallback(async () => {
    try {
      const res = await mobileApi.pairedDevices();
      setDevices(res.devices);
      setDevicesSupported(res.supported);
      return res;
    } catch {
      return null;
    }
  }, []);

  const refresh = useCallback(
    async (syncInputs = false) => {
      try {
        const st = await mobileApi.status();
        applyStatus(st, syncInputs);
        if (st.running) {
          await refreshDevices();
        } else {
          setDevices([]);
        }
      } catch (e) {
        setError(String(e));
      }
    },
    [applyStatus, refreshDevices],
  );

  useEffect(() => {
    void refresh(true);
    void trayApi.get().then(setTrayPrefs).catch(() => undefined);
    const id = window.setInterval(() => {
      void refresh(false);
    }, 5000);
    return () => window.clearInterval(id);
  }, [refresh]);

  // Enquanto o QR estiver aberto, consulta a cada 2 s para detectar o pareamento na hora.
  useEffect(() => {
    if (!pairing || connectedDevice) return;
    let cancelled = false;
    const poll = async () => {
      const res = await refreshDevices();
      if (cancelled || !res || !res.supported) return;
      const newcomer = res.devices.find(
        (d) =>
          !baselineIdsRef.current.has(d.id) ||
          d.createdAt >= pairingStartedAtRef.current - 2000,
      );
      if (newcomer) {
        setPairingFading(true);
        window.setTimeout(() => {
          if (cancelled) return;
          setPairing(null);
          setPairingFading(false);
          setConnectedDevice(newcomer);
          window.setTimeout(() => {
            if (!cancelled) setConnectedDevice(null);
          }, 7000);
        }, 280);
      }
    };
    const timer = window.setInterval(() => {
      void poll();
    }, 2000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [pairing, connectedDevice, refreshDevices]);

  const handleSave = async () => {
    setBusy("save");
    setError(null);
    setNotice(null);
    try {
      const st = await mobileApi.saveConfig({
        gateway,
        token: token.trim() ? token : undefined,
        name,
        bind,
      });
      setToken("");
      applyStatus(st, true);
      setNotice("Configuração salva em mobile.toml.");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleStart = async () => {
    setBusy("start");
    setError(null);
    setNotice(null);
    try {
      await mobileApi.saveConfig({
        gateway,
        token: token.trim() ? token : undefined,
        name,
        bind,
      });
      setToken("");
      const st = await mobileApi.start();
      applyStatus(st, true);
      setNotice(
        st.managedByDesktop
          ? "Conector iniciado. Agora clique em Gerar QR Code."
          : "Conector já está rodando.",
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleReconnect = async () => {
    setBusy("reconnect");
    setError(null);
    setNotice(null);
    try {
      const st = await mobileApi.reconnect();
      applyStatus(st, false);
      setNotice("Reconectando ao gateway…");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const toggleTrayPref = async (key: keyof TrayPrefs, next: boolean) => {
    setTrayBusy(key);
    setError(null);
    try {
      const updated = await trayApi.set({ [key]: next });
      setTrayPrefs(updated);
    } catch (e) {
      setError(String(e));
    } finally {
      setTrayBusy(null);
    }
  };

  const handleStop = async () => {
    setBusy("stop");
    setError(null);
    setNotice(null);
    setPairing(null);
    setConnectedDevice(null);
    try {
      const st = await mobileApi.stop();
      applyStatus(st, false);
      setNotice("Conector parado.");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handlePair = async () => {
    setBusy("pair");
    setError(null);
    setNotice(null);
    setConnectedDevice(null);
    setPairingFading(false);
    try {
      const before = await refreshDevices();
      baselineIdsRef.current = new Set((before?.devices ?? []).map((d) => d.id));
      pairingStartedAtRef.current = Date.now();
      const res = await mobileApi.pair();
      setPairing(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const copyText = async (value: string, kind: "code" | "link") => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(kind);
      window.setTimeout(() => setCopied(null), 1800);
    } catch {
      /* noop */
    }
  };

  const badge = stateBadge(status?.connectorState || "stopped");
  const qrDataUrl = pairing
    ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(pairing.qrSvg)}`
    : null;

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
      <style>{`
        @keyframes z-pair-pulse {
          0% { transform: scale(0.85); opacity: 0.7; }
          70% { transform: scale(1.45); opacity: 0; }
          100% { transform: scale(1.45); opacity: 0; }
        }
        @keyframes z-pair-pop {
          0% { transform: scale(0.6); opacity: 0; }
          65% { transform: scale(1.08); opacity: 1; }
          100% { transform: scale(1); opacity: 1; }
        }
        @keyframes z-pair-check {
          to { stroke-dashoffset: 0; }
        }
      `}</style>

      <Card>
        <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 12, flexWrap: "wrap" }}>
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <Smartphone size={18} />
            <div>
              <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <strong style={{ fontSize: 14 }}>App iOS / Mobile</strong>
                <span
                  style={{
                    fontSize: 11,
                    fontWeight: 600,
                    padding: "2px 8px",
                    borderRadius: 999,
                    background: badge.bg,
                    color: badge.color,
                  }}
                >
                  {badge.label}
                </span>
              </div>
              <div style={{ fontSize: 12, opacity: 0.72, marginTop: 2 }}>
                {status?.running
                  ? `API local ativa em ${status.serverUrl}${status.managedByDesktop ? " (integrada ao Desktop)" : " (via CLI)"}`
                  : "Conecte o app iOS lendo o QR Code abaixo."}
              </div>
            </div>
          </div>

          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            <button
              type="button"
              className="btn"
              onClick={() => void refresh(false)}
              disabled={busy !== null}
              title="Atualizar status"
            >
              <RefreshCw size={14} />
              Atualizar
            </button>

            {status?.running ? (
              <>
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => void handlePair()}
                  disabled={busy !== null}
                >
                  {busy === "pair" ? <Loader2 size={14} className="spin" /> : <QrCode size={14} />}
                  Gerar QR Code
                </button>
                {status.connectorState !== "online" ? (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleReconnect()}
                    disabled={busy !== null}
                    title="Reiniciar conexão com o gateway"
                  >
                    {busy === "reconnect" ? <Loader2 size={14} className="spin" /> : <RefreshCw size={14} />}
                    Reconectar agora
                  </button>
                ) : null}
                {status.managedByDesktop ? (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void handleStop()}
                    disabled={busy !== null}
                  >
                    {busy === "stop" ? <Loader2 size={14} className="spin" /> : <Square size={14} />}
                    Parar
                  </button>
                ) : null}
              </>
            ) : (
              <button
                type="button"
                className="btn primary"
                onClick={() => void handleStart()}
                disabled={busy !== null}
              >
                {busy === "start" ? <Loader2 size={14} className="spin" /> : <Play size={14} />}
                Iniciar conector
              </button>
            )}
          </div>
        </div>

        {status?.lastError ? (
          <div style={{ marginTop: 10, fontSize: 12, color: "#ff8a8a", display: "flex", gap: 6, alignItems: "center" }}>
            <TriangleAlert size={14} />
            <span>{status.lastError}</span>
          </div>
        ) : null}
        {error ? (
          <div style={{ marginTop: 10, fontSize: 12, color: "#ff8a8a", display: "flex", gap: 6, alignItems: "center" }}>
            <TriangleAlert size={14} />
            <span>{error}</span>
          </div>
        ) : null}
        {notice ? (
          <div style={{ marginTop: 10, fontSize: 12, color: "var(--ok, #6fd987)" }}>{notice}</div>
        ) : null}
      </Card>

      {connectedDevice ? (
        <Card>
          <div
            style={{
              display: "flex",
              alignItems: "center",
              gap: 16,
              padding: "8px 4px",
              animation: "z-pair-pop 0.36s cubic-bezier(0.22, 1, 0.36, 1) forwards",
            }}
          >
            <div style={{ position: "relative", width: 56, height: 56, flexShrink: 0 }}>
              <span
                aria-hidden="true"
                style={{
                  position: "absolute",
                  inset: 0,
                  borderRadius: "50%",
                  background: "rgba(76, 199, 100, 0.32)",
                  animation: "z-pair-pulse 1.5s ease-out infinite",
                }}
              />
              <div
                style={{
                  position: "relative",
                  width: 56,
                  height: 56,
                  borderRadius: "50%",
                  background: "rgba(76, 199, 100, 0.18)",
                  border: "1.5px solid #4cc764",
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "center",
                }}
              >
                <svg width="28" height="28" viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path
                    d="M5 12.5l4.5 4.5L19 7.5"
                    stroke="#6fd987"
                    strokeWidth="2.6"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    style={{
                      strokeDasharray: 24,
                      strokeDashoffset: 24,
                      animation: "z-pair-check 0.42s 0.12s ease-out forwards",
                    }}
                  />
                </svg>
              </div>
            </div>
            <div style={{ flex: 1, minWidth: 0 }}>
              <div style={{ fontSize: 15, fontWeight: 700, color: "#6fd987" }}>
                Celular conectado!
              </div>
              <div style={{ fontSize: 13, marginTop: 2 }}>
                <strong>{connectedDevice.name}</strong> ({connectedDevice.platform}) pareado com sucesso.
              </div>
              <div style={{ fontSize: 12, opacity: 0.72, marginTop: 2 }}>
                Já está pronto para conversar e usar o Modo de Voz no app iOS.
              </div>
            </div>
          </div>
        </Card>
      ) : null}

      {pairing && qrDataUrl ? (
        <Card>
          <div
            style={{
              display: "flex",
              gap: 20,
              alignItems: "center",
              flexWrap: "wrap",
              opacity: pairingFading ? 0 : 1,
              transform: pairingFading ? "scale(0.94)" : "scale(1)",
              transition: "opacity 260ms ease, transform 260ms ease",
            }}
          >
            <div
              style={{
                background: "#ffffff",
                padding: 12,
                borderRadius: 14,
                display: "inline-flex",
                boxShadow: "0 8px 24px rgba(0,0,0,0.35)",
              }}
            >
              <img
                src={qrDataUrl}
                alt={`QR Code de pareamento ${pairing.code}`}
                width={200}
                height={200}
                style={{ display: "block", imageRendering: "pixelated" }}
              />
            </div>

            <div style={{ flex: 1, minWidth: 220, display: "flex", flexDirection: "column", gap: 10 }}>
              <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <span style={{ fontSize: 13, fontWeight: 600 }}>Escaneie no app Zerith (iOS)</span>
                {devicesSupported ? (
                  <span style={{ fontSize: 11, opacity: 0.68, display: "inline-flex", alignItems: "center", gap: 5 }}>
                    <Loader2 size={11} className="spin" />
                    Aguardando conexão…
                  </span>
                ) : null}
              </div>
              <div style={{ fontSize: 12, opacity: 0.78, lineHeight: 1.45 }}>
                Abra o app Zerith no celular e toque em <strong>Escanear QR Code</strong> (ou digite o código manualmente).
              </div>

              <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <code
                  style={{
                    fontSize: 20,
                    fontWeight: 700,
                    letterSpacing: 2,
                    padding: "6px 12px",
                    borderRadius: 8,
                    background: "rgba(255,255,255,0.06)",
                    border: "1px solid rgba(255,255,255,0.12)",
                  }}
                >
                  {pairing.code}
                </code>
                <button
                  type="button"
                  className="btn"
                  onClick={() => void copyText(pairing.code, "code")}
                >
                  {copied === "code" ? <Check size={14} /> : <Copy size={14} />}
                  {copied === "code" ? "Copiado" : "Copiar código"}
                </button>
                <button
                  type="button"
                  className="btn"
                  onClick={() => void copyText(pairing.deepLink, "link")}
                >
                  {copied === "link" ? <Check size={14} /> : <Copy size={14} />}
                  {copied === "link" ? "Copiado" : "Copiar link"}
                </button>
              </div>

              <div style={{ fontSize: 11.5, opacity: 0.65 }}>
                Gateway: <code>{pairing.gatewayUrl}</code>
              </div>
            </div>
          </div>
        </Card>
      ) : null}

      {status?.running && devicesSupported && devices.length > 0 ? (
        <Card>
          <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
            <div style={{ fontSize: 13, fontWeight: 600 }}>
              Dispositivos pareados ({devices.length})
            </div>
            {devices.map((d) => (
              <div
                key={d.id}
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 10,
                  padding: "8px 10px",
                  borderRadius: 10,
                  background: "rgba(255,255,255,0.04)",
                  border: "1px solid rgba(255,255,255,0.08)",
                }}
              >
                <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                  <span
                    aria-hidden="true"
                    style={{
                      width: 8,
                      height: 8,
                      borderRadius: "50%",
                      background: "#4cc764",
                      flexShrink: 0,
                    }}
                  />
                  <div>
                    <div style={{ fontSize: 13, fontWeight: 600 }}>{d.name}</div>
                    <div style={{ fontSize: 11.5, opacity: 0.68 }}>{d.platform}</div>
                  </div>
                </div>
                <span style={{ fontSize: 11.5, opacity: 0.65 }}>
                  {relativeSeen(d.lastSeenAt || d.createdAt)}
                </span>
              </div>
            ))}
          </div>
        </Card>
      ) : null}

      <Card>
        <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
          <div style={{ fontSize: 13, fontWeight: 600 }}>Configuração do Gateway</div>

          <Field
            label="URL do Gateway"
            value={gateway}
            onChange={setGateway}
            placeholder="https://gateway.seudominio.com"
          />

          <Field
            label={status?.hasToken ? "Token do agente (salvo — deixe em branco para manter)" : "Token do agente"}
            type="password"
            value={token}
            onChange={setToken}
            placeholder={status?.hasToken ? "•••••••• (mantém o token atual)" : "Cole o token do gateway"}
          />

          <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10 }}>
            <Field
              label="Nome deste PC"
              value={name}
              onChange={setName}
              placeholder="Meu-PC"
            />
            <Field
              label="Endereço local (loopback)"
              value={bind}
              onChange={setBind}
              placeholder="127.0.0.1:8787"
            />
          </div>

          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10, flexWrap: "wrap" }}>
            <span style={{ fontSize: 11.5, opacity: 0.6 }}>
              Salvo em <code>{status?.configPath || "mobile.toml"}</code>
            </span>
            <button
              type="button"
              className="btn"
              onClick={() => void handleSave()}
              disabled={busy !== null}
            >
              {busy === "save" ? <Loader2 size={14} className="spin" /> : <Save size={14} />}
              Salvar configuração
            </button>
          </div>
        </div>
      </Card>

      {trayPrefs ? (
        <Card>
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div>
              <div style={{ fontSize: 13, fontWeight: 600 }}>Segundo plano e Bandeja</div>
              <div style={{ fontSize: 11.5, opacity: 0.68, marginTop: 2 }}>
                Mantém o iPhone conectado mesmo quando você fecha a janela principal.
              </div>
            </div>

            {([
              {
                key: "closeToTray",
                label: "Minimizar para a bandeja ao fechar",
                desc: "Clicar no X esconde o app no ícone do relógio em vez de encerrar a conexão.",
              },
              {
                key: "startWithWindows",
                label: "Iniciar Zerith com o Windows",
                desc: "Abre automaticamente minimizado na bandeja quando você entra no Windows.",
              },
              {
                key: "autoStartMobile",
                label: "Conectar iPhone automaticamente ao abrir o Zerith",
                desc: "Inicia o conector do gateway em segundo plano se mobile.toml já estiver configurado.",
              },
            ] as const).map((item) => {
              const checked = trayPrefs[item.key];
              const isBusy = trayBusy === item.key;
              return (
                <label
                  key={item.key}
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 12,
                    padding: "8px 10px",
                    borderRadius: 10,
                    background: "rgba(255,255,255,0.04)",
                    border: "1px solid rgba(255,255,255,0.08)",
                    cursor: isBusy ? "wait" : "pointer",
                  }}
                >
                  <div>
                    <div style={{ fontSize: 12.5, fontWeight: 600 }}>{item.label}</div>
                    <div style={{ fontSize: 11.5, opacity: 0.65 }}>{item.desc}</div>
                  </div>
                  <input
                    type="checkbox"
                    checked={checked}
                    disabled={trayBusy !== null}
                    onChange={(e) => void toggleTrayPref(item.key, e.target.checked)}
                    style={{ width: 16, height: 16, accentColor: "var(--accent, #ffffff)", flexShrink: 0 }}
                  />
                </label>
              );
            })}
          </div>
        </Card>
      ) : null}
    </div>
  );
}
