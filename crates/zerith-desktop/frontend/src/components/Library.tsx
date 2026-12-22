/* The card grid and the full-width detail shared by Skills and Routines. */
import { useEffect, useRef, type ReactNode } from "react";
import {
  ArrowLeft,
  Bug,
  Code2,
  FileText,
  FileType2,
  Image,
  LayoutDashboard,
  Network,
  Puzzle,
  ShieldCheck,
  Table2,
  WandSparkles,
  type LucideIcon,
} from "lucide-react";

// First match wins, so the specific kinds come before the broad ones.
const KINDS: [RegExp, LucideIcon][] = [
  [/docx|word/, FileText],
  [/pdf/, FileType2],
  [/xlsx|planilha|excel|csv|spreadsheet/, Table2],
  [/front|design|interface|css|\bui\b/, LayoutDashboard],
  [/skill|creator|plugin/, WandSparkles],
  [/\b(olts?|onts?|onus?|rede|network|noc|mikrotik|routeros|huawei|parks|fiberhome|zte|bgp|ospf|vlan|pppoe|dns)\b/, Network],
  [/secur|segur|pentest|audit/, ShieldCheck],
  [/debug|\bbug|test/, Bug],
  [/review|revis|\bcode|c[óo]digo|\bgit/, Code2],
  [/imag|v[íi]deo|media|m[íi]dia|foto/, Image],
];

/** An icon for what the thing is about: its name says it better than its text. */
export function kindIcon(name: string, description: string, fallback: LucideIcon = Puzzle): LucideIcon {
  for (const text of [name, description]) {
    const t = text.toLowerCase().replace(/[-_]/g, " ");
    const hit = KINDS.find(([re]) => re.test(t));
    if (hit) return hit[1];
  }
  return fallback;
}

export function LibraryCard(props: {
  icon: LucideIcon;
  title: string;
  description: string;
  off?: boolean;
  /** Sits above the clickable card: a switch, for instance. */
  control?: ReactNode;
  meta?: ReactNode;
  onOpen: () => void;
}) {
  const Icon = props.icon;
  return (
    <article className={"lib-card" + (props.off ? " off" : "")}>
      <div className="lib-card-head">
        <span className="lib-ico">
          <Icon size={18} strokeWidth={1.75} />
        </span>
        <button type="button" className="lib-open" onClick={props.onOpen}>
          {props.title}
        </button>
        {props.control ? <span className="lib-control">{props.control}</span> : null}
      </div>
      <p className="lib-desc">{props.description || "Sem descrição."}</p>
      {props.meta ? <div className="lib-meta">{props.meta}</div> : null}
    </article>
  );
}

export function LibraryDetail(props: {
  back: string;
  onBack: () => void;
  icon: LucideIcon;
  title: string;
  description: string;
  action?: ReactNode;
  children: ReactNode;
}) {
  const Icon = props.icon;
  const top = useRef<HTMLDivElement>(null);
  // Opening one from the bottom of the list must not land mid-page.
  useEffect(() => {
    top.current?.closest(".settings-body")?.scrollTo(0, 0);
  }, [props.title]);
  return (
    <div className="lib-detail" ref={top}>
      <button type="button" className="btn btn-ghost btn-sm lib-back" onClick={props.onBack}>
        <ArrowLeft size={14} strokeWidth={2} /> {props.back}
      </button>
      <header className="lib-head">
        <span className="lib-ico lg">
          <Icon size={22} strokeWidth={1.75} />
        </span>
        <div className="lib-head-text">
          <h3>{props.title}</h3>
          <p>{props.description}</p>
        </div>
        {props.action}
      </header>
      {props.children}
    </div>
  );
}
