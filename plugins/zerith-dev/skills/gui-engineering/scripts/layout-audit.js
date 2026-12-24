// Layout audit for one viewport. Paste the whole file into
// `browser{action: "eval", expression: <this file>}` after setting the
// viewport (390x844 and 1440x900). Returns JSON: `ok` is false while any
// text is clipped or the page scrolls sideways (the `errors` list says where).
//
// What a screenshot hides and this catches:
//  - text cut by an ellipsis or by overflow:hidden (scrollWidth > clientWidth),
//  - elements wider than the viewport (horizontal scroll on a phone),
//  - tap targets under 44x44 px on touch widths,
//  - text smaller than 11 px (11-12 px uppercase labels are a common choice),
//  - images without alt,
//  - text too faint to read (contrast under 4.5:1, or 3:1 for large text),
//  - a device row that names its vendor but shows no symbol.
(() => {
  const vw = document.documentElement.clientWidth;
  const touch = vw <= 768;
  const problems = [];
  const label = (el) => {
    const id = el.id ? `#${el.id}` : "";
    const cls = typeof el.className === "string" && el.className.trim()
      ? "." + el.className.trim().split(/\s+/).slice(0, 2).join(".")
      : "";
    const text = (el.innerText || el.getAttribute("aria-label") || "").trim().replace(/\s+/g, " ").slice(0, 60);
    return `${el.tagName.toLowerCase()}${id}${cls}${text ? ` "${text}"` : ""}`;
  };
  const visible = (el) => {
    const cs = getComputedStyle(el);
    if (cs.display === "none" || cs.visibility === "hidden" || +cs.opacity === 0) return false;
    const r = el.getBoundingClientRect();
    // Screen-reader-only text (1x1 px, clipped) is hidden on purpose.
    if (r.width <= 1 && r.height <= 1) return false;
    return r.width > 0 && r.height > 0;
  };

  // Any CSS colour (oklch, color-mix...) to sRGB, through a canvas.
  const ctx = Object.assign(document.createElement("canvas"), { width: 1, height: 1 }).getContext("2d", { willReadFrequently: true });
  const seen = new Map();
  const rgba = (c) => {
    if (!seen.has(c)) {
      ctx.clearRect(0, 0, 1, 1);
      ctx.fillStyle = c;
      ctx.fillRect(0, 0, 1, 1);
      const d = ctx.getImageData(0, 0, 1, 1).data;
      seen.set(c, [d[0], d[1], d[2], d[3] / 255]);
    }
    return seen.get(c);
  };
  const over = (f, b) => [0, 1, 2].map((i) => f[i] * f[3] + b[i] * (1 - f[3]));
  // The solid colour behind an element; null when an image or gradient is there.
  const behind = (el) => {
    const layers = [];
    for (let e = el; e; e = e.parentElement) {
      const cs = getComputedStyle(e);
      if (cs.backgroundImage !== "none" || +cs.opacity < 1 || cs.position === "absolute" || cs.position === "fixed") return null;
      const c = rgba(cs.backgroundColor);
      if (c[3] > 0) layers.push(c);
      if (c[3] === 1) break;
    }
    return layers.reduceRight((b, f) => over(f, b), [255, 255, 255]);
  };
  const lum = (c) => {
    const [r, g, b] = c.map((v) => ((v /= 255) <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const VENDOR = /\b(mikrotik|huawei|cisco|juniper|zte|parks|fiberhome|datacom|intelbras|v-?sol|nokia|ubiquiti|fortinet|proxmox|arista|vyos|tp-?link)\b/i;

  for (const el of document.querySelectorAll("body *")) {
    if (!visible(el)) continue;
    const cs = getComputedStyle(el);
    const r = el.getBoundingClientRect();
    const hasText = [...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim());

    // 1. Clipped text: the content is wider (or taller) than the box that hides it.
    if (hasText) {
      const clipsX = cs.overflowX !== "visible" || cs.textOverflow === "ellipsis";
      const clipsY = cs.overflowY !== "visible" || /\d/.test(cs.webkitLineClamp || "");
      if (clipsX && el.scrollWidth > el.clientWidth + 1)
        problems.push({ kind: "clipped-text", el: label(el), shown: el.clientWidth, needs: el.scrollWidth });
      else if (clipsY && el.scrollHeight > el.clientHeight + 1 && cs.overflowY !== "auto" && cs.overflowY !== "scroll")
        problems.push({ kind: "clipped-text", el: label(el), shown_h: el.clientHeight, needs_h: el.scrollHeight });
      const px = parseFloat(cs.fontSize);
      if (px < 11) problems.push({ kind: "tiny-text", el: label(el), font_px: px });
    }

    if (hasText && !el.closest("[disabled], [aria-disabled=true]")) {
      const bg = behind(el);
      if (bg) {
        const [a, b] = [lum(over(rgba(cs.color), bg)), lum(bg)].sort((x, y) => y - x);
        const ratio = (a + 0.05) / (b + 0.05);
        const size = parseFloat(cs.fontSize);
        const large = size >= 24 || (size >= 18.66 && +cs.fontWeight >= 700);
        if (ratio < (large ? 3 : 4.5)) problems.push({ kind: "low-contrast", el: label(el), ratio: +ratio.toFixed(2), needs: large ? 3 : 4.5 });
      }
    }
    // A device in a table, a list or a [data-device] card shows who made it.
    if (el.matches("tbody tr, li, [role=row], [role=listitem], [data-device]") && (el.innerText || "").length < 240 && VENDOR.test(el.innerText) && !el.querySelector("svg, img, .vm"))
      problems.push({ kind: "device-without-symbol", el: label(el) });

    // 2. Off the viewport sideways (not inside a deliberate horizontal scroller).
    if (r.right > vw + 1 || r.left < -1) {
      let scroller = el.parentElement;
      while (scroller && !/(auto|scroll)/.test(getComputedStyle(scroller).overflowX)) scroller = scroller.parentElement;
      if (!scroller) problems.push({ kind: "off-screen", el: label(el), left: Math.round(r.left), right: Math.round(r.right), viewport: vw });
    }

    // 3. Tap targets on touch widths.
    if (touch && el.matches("a[href], button, [role=button], input:not([type=hidden]), select, textarea, summary")) {
      if (r.width < 44 || r.height < 44)
        problems.push({ kind: "small-tap-target", el: label(el), w: Math.round(r.width), h: Math.round(r.height) });
    }

    if (el.tagName === "IMG" && !el.hasAttribute("alt")) problems.push({ kind: "img-no-alt", el: label(el) });
  }

  const pageScrollsX = document.documentElement.scrollWidth > vw + 1;
  // Errors break the layout; warnings are worth a look. Errors first.
  const ERRORS = new Set(["clipped-text", "off-screen"]);
  const byKind = problems.reduce((m, p) => ((m[p.kind] = (m[p.kind] || 0) + 1), m), {});
  const errors = problems.filter((p) => ERRORS.has(p.kind));
  const warnings = problems.filter((p) => !ERRORS.has(p.kind));
  return {
    viewport: vw,
    ok: !pageScrollsX && errors.length === 0,
    page_scrolls_sideways: pageScrollsX,
    counts: byKind,
    errors: errors.slice(0, 25),
    warnings: warnings.slice(0, 15),
  };
})();
