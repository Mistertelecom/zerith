import { useCallback, useEffect, useState } from "react";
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
import { mobileApi, type MobilePairing, type MobileStatus } from "../lib/api";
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
  const [copied, setCopied] = useState<"code" | "link" | null>(null);

  const applyStatus = useCallback((st: MobileStatus, syncInputs: boolean) => {
    setStatus(st);
    if (syncInputs) {
      setGateway(st.gateway || "");
      setName(st.name || "");
      setBind(st.bind || "127.0.0.1:8787");
    }
  }, []);

  const refresh = useCallback(
    async (syncInputs = false) => {
      try {
        const st = await mobileApi.status();
        applyStatus(st, syncInputs);
      } catch (e) {
        setError(String(e));
      }
    },
    [applyStatus],
  );

  useEffect(() => {
    void refresh(true);
    const id = window.setInterval(() => {
      void refresh(false);
    }, 5000);
    return () => window.clearInterval(id);
  }, [refresh]);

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
      // Salva ajustes pendentes antes de subir o conector.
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

  const handleStop = async () => {
    setBusy("stop");
    setError(null);
    setNotice(null);
    setPairing(null);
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
    try {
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

      {pairing && qrDataUrl ? (
        <Card>
          <div style={{ display: "flex", gap: 20, alignItems: "center", flexWrap: "wrap" }}>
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
              <div style={{ fontSize: 13, fontWeight: 600 }}>Escaneie no app Zerith (iOS)</div>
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
    </div>
  );
}
