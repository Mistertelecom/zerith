// Reactive UI preferences stored in localStorage.
import { useEffect, useState } from "react";

export type ToolsView = "compact" | "detailed";

const TOOLS_VIEW_KEY = "zerith.toolsView";
const TOOLS_VIEW_EVENT = "zerith:toolsView";
const SHOW_REASONING_KEY = "zerith.showReasoning";
const SHOW_REASONING_EVENT = "zerith:showReasoning";

function parseToolsView(raw: unknown): ToolsView {
  return raw === "detailed" ? "detailed" : "compact";
}

export function getToolsView(): ToolsView {
  try {
    if (typeof localStorage === "undefined") return "compact";
    return parseToolsView(localStorage.getItem(TOOLS_VIEW_KEY));
  } catch {
    return "compact";
  }
}

export function setToolsView(v: ToolsView): void {
  const clean = parseToolsView(v);
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(TOOLS_VIEW_KEY, clean);
    }
  } catch {
    /* ignore storage errors */
  }
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent<ToolsView>(TOOLS_VIEW_EVENT, { detail: clean }));
  }
}

export function useToolsView(): ToolsView {
  const [view, setViewState] = useState<ToolsView>(getToolsView);
  useEffect(() => {
    if (typeof window === "undefined") return;
    const onCustom = (e: Event) => {
      const detail = (e as CustomEvent<ToolsView>).detail;
      setViewState(detail === "compact" || detail === "detailed" ? detail : getToolsView());
    };
    const onStorage = (e: StorageEvent) => {
      if (e.key === TOOLS_VIEW_KEY) setViewState(getToolsView());
    };
    window.addEventListener(TOOLS_VIEW_EVENT, onCustom);
    window.addEventListener("storage", onStorage);
    return () => {
      window.removeEventListener(TOOLS_VIEW_EVENT, onCustom);
      window.removeEventListener("storage", onStorage);
    };
  }, []);
  return view;
}

/** Whether reasoning rows start open. Off by default: the turn reads clean,
 * and the user can open one chunk or flip this to see all of them. */
export function getShowReasoning(): boolean {
  try {
    if (typeof localStorage === "undefined") return false;
    return localStorage.getItem(SHOW_REASONING_KEY) === "1";
  } catch {
    return false;
  }
}

export function setShowReasoning(v: boolean): void {
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(SHOW_REASONING_KEY, v ? "1" : "0");
    }
  } catch {
    /* ignore storage errors */
  }
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent<boolean>(SHOW_REASONING_EVENT, { detail: v }));
  }
}

export function useShowReasoning(): boolean {
  const [on, setOn] = useState<boolean>(getShowReasoning);
  useEffect(() => {
    if (typeof window === "undefined") return;
    const onCustom = (e: Event) => setOn(Boolean((e as CustomEvent<boolean>).detail));
    const onStorage = (e: StorageEvent) => {
      if (e.key === SHOW_REASONING_KEY) setOn(getShowReasoning());
    };
    window.addEventListener(SHOW_REASONING_EVENT, onCustom);
    window.addEventListener("storage", onStorage);
    return () => {
      window.removeEventListener(SHOW_REASONING_EVENT, onCustom);
      window.removeEventListener("storage", onStorage);
    };
  }, []);
  return on;
}
