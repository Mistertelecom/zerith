---
name: chart-design
description: "Use ao criar ou corrigir gráficos e painéis (gráfico de latência, tráfego, uso de banda, série temporal, histórico, sparkline, indicadores/KPI, dashboard; chart, graph, plot em SVG, React, Recharts, ECharts, Chart.js, canvas). Eixos com escala redonda e unidade, eixo de tempo sem rótulo repetido, sobreposto ou cortado, vírgula decimal, estados sem dados e de uma amostra, marcas de falha, cor e contraste em tema escuro, e como conferir o gráfico na tela."
category: software-development
---

# Chart design

A chart is right when a person reads the correct number in two seconds. Most broken charts
fail in the same few places: the axis labels (repeated, overlapping, cut, rounded wrong), the
edge cases (no data, one point, a failure in the middle) and the formatting (units, decimals,
locale). Get those right before polishing anything else.

## 1. Pick the form

| Data | Form |
|---|---|
| A value over time (latency, traffic, CPU) | Line; area under it only for one series |
| Up/down or success/failure over time | Line with failure marks, or a status strip (one cell per sample) |
| Compare categories (per device, per site) | Horizontal bars, sorted by value |
| One headline number | KPI tile with unit, plus a sparkline if the trend matters |
| Parts of a whole, 2–3 parts | Stacked bar; avoid pies past 3 slices |

One chart answers one question. If a chart needs a paragraph to explain, split it.

## 2. The value axis (Y)

- **Round ticks.** Steps of 1, 2, 2.5 or 5 × 10ⁿ; 3 to 6 ticks. Never ticks like 0, 3.7, 7.4.
- **Decimals follow the step**, not a fixed `toFixed(1)`: a step of 0.25 needs two decimals,
  or 0.25 and 0.75 both print as "0,3" and "0,8". Same decimals on every tick.
- **Unit once**, in the axis title or on the top tick ("ms"), and in every tooltip and KPI.
- **Start at zero** for bars always; for latency lines usually (people compare to zero).
- **Flat or single-value data**: pad the domain (e.g. value ± 1 step) so the range is never 0.
- **Locale**: format with the user's locale — `Intl.NumberFormat('pt-BR')` gives `0,3` and
  `1.234`. A Portuguese interface with "0.18 ms" reads as a bug.

```ts
export function niceStep(span: number, maxTicks = 5): number {
  if (!(span > 0)) return 1;
  const raw = span / maxTicks;
  const mag = 10 ** Math.floor(Math.log10(raw));
  const norm = raw / mag;
  const nice = norm <= 1 ? 1 : norm <= 2 ? 2 : norm <= 2.5 ? 2.5 : norm <= 5 ? 5 : 10;
  return nice * mag;
}

export function valueTicks(min: number, max: number, maxTicks = 5) {
  if (min === max) { min -= 1; max += 1; }
  const step = niceStep(max - min, maxTicks);
  const lo = Math.floor(min / step) * step;
  const hi = Math.ceil(max / step) * step;
  const decimals = Math.max(0, -Math.floor(Math.log10(step) + 1e-9) + (step % 1 === 0.5 || String(step).endsWith('25') ? 1 : 0));
  const ticks: number[] = [];
  for (let v = lo; v <= hi + step / 2; v += step) ticks.push(Number(v.toFixed(10)));
  return { ticks, decimals, domain: [lo, hi] as const };
}
```

## 3. The time axis (X)

- **Format by the span shown**: under ~2 minutes `HH:MM:SS`; under a day `HH:MM`; under a
  month `dd/MM HH:MM`; beyond, dates. With 10-second samples a few minutes wide, `HH:MM`
  prints "13:40 … 13:40 … 13:40": never show two identical labels — raise the precision or
  drop the duplicates.
- **Space labels by pixels, not by index.** Pick labels by their x position: estimate each
  label's width (characters × ~0.6 × font size), keep a label only if it starts at least
  one gap after the previous kept one ends. Index-based picking breaks the moment two
  samples are close in time (a manual "test now" right after a scheduled one) and the
  labels print on top of each other.
- **Keep the ends inside**: anchor the first label `start` and the last `end`, or clamp
  them, so they are never cut at the plot edge.
- **Time positions are time**: place points by timestamp, not by array index, so a gap in
  the data shows as a gap.

```ts
export function thinLabels(xs: number[], labels: string[], fontPx = 11, gapPx = 8): boolean[] {
  const keep = labels.map(() => false);
  let lastEnd = -Infinity;
  xs.forEach((x, i) => {
    const w = labels[i].length * fontPx * 0.6;
    const start = x - w / 2;
    if (start >= lastEnd + gapPx && labels[i] !== labels[keep.lastIndexOf(true)]) {
      keep[i] = true;
      lastEnd = x + w / 2;
    }
  });
  return keep;
}
```

## 4. Layout

- **Reserve the margins** the tick labels need: left = widest Y label + gap; bottom = one
  line of X labels + gap. The legend gets its own row above or below, never inside the
  bottom margin where the X labels sit.
- Gridlines thin and quiet (low contrast); the data is the loudest thing on the chart.
- The plot measures its container (`ResizeObserver`) and recomputes ticks and label
  thinning on resize; a fixed `viewBox` stretched by CSS distorts text.

## 5. Data states

| State | Show |
|---|---|
| No samples yet | A sentence in the plot area ("Aguardando a primeira medição") — no axes full of NaN |
| One sample | The point and its value; a line needs two |
| Failures (timeout, offline) | Break the line; mark the failure in the timeline with color **and** shape (an × or a red tick at the base) |
| All failures | Say so in words ("Nenhum teste conectou nas últimas N amostras") |
| Very old data | The time range in the caption ("últimas 60 amostras · 13:30 a 13:40") |

## 6. Color and contrast

- Series and marks ≥ 3:1 against the background; text ≥ 4.5:1. In dark themes, check the
  muted grays used for axis text — they are usually the first to fail.
- Status colors match the rest of the interface (the same green/red as the status badges).
- Never encode meaning in color alone: pair it with shape, position or a label.
- One accent color for the primary series; extra series get distinct hues of similar
  lightness, with a legend in the same order as the lines.

## 7. Interaction

- A tooltip on hover with the exact value, unit and full timestamp; the hit area is a
  vertical band per sample, not the 2-px line.
- Values that update live (a monitor every 10 s) animate at most briefly; the axis must not
  jump on every tick — extend the domain in steps.

## 8. A chart library inside React

ECharts, Chart.js and uPlot draw into one DOM node. When React replaces that node (switching
tab, period or panel remounts the container), the old instance keeps drawing into a node that
is gone and the new one stays blank: the "chart goes blank when I switch 6h to 24h" bug.
- Create the instance for the node you have now, and replace it when the node changed:
  `if (!chart || chart.getDom() !== el) { chart?.dispose(); chart = echarts.init(el); }`
  (Chart.js: `chart.canvas !== canvas`).
- Dispose on unmount; call `resize()` from a `ResizeObserver` on the container, not only on
  window resize (a panel that opens changes the size without one).
- Set the data after the instance exists, in the same effect, so a remount redraws it.

## 9. Test the logic, look at the result

- Unit-test the pure parts: tick generation (including flat data and fractional steps),
  number formatting in the locale, label thinning with two close timestamps, empty and
  one-sample inputs.
- Then look at the chart on screen in each state: no data, one sample, a full window, a
  failure in the middle, **right after an action that adds a sample** (e.g. "Testar
  agora"), and **after switching the period and the tab twice**, at the narrowest window size. Check that no two labels touch, none is cut, every
  number has its unit and the locale's decimal mark.
