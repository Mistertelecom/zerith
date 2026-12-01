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
//  - images without alt.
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
