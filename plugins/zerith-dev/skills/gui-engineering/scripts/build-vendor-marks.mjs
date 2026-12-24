// Builds ../assets/vendor-marks.js from ../assets/vendors/*.svg + vendors.json.
//   node scripts/build-vendor-marks.mjs
// To add a vendor: put its symbol in assets/vendors/<id>.svg (the official file
// when there is one, else drawn after it: 24x24, one path, no fill), add or
// edit its line in vendors.json, and run this again.
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const assets = join(dirname(fileURLToPath(import.meta.url)), "..", "assets");
const dir = join(assets, "vendors");
const vendors = JSON.parse(readFileSync(join(dir, "vendors.json"), "utf8"));

const lum = (hex) => {
  const c = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
  const [r, g, b] = c.map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
const contrast = (a, b) => {
  const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
};

// The brand colour in a tone that reads on `bg`: same hue, lighter on a dark
// background and darker on a light one. Never plain white or black.
function tone(hex, bg, need) {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
  const [max, min] = [Math.max(r, g, b), Math.min(r, g, b)];
  const d = max - min;
  let l = (max + min) / 2;
  const s = d ? d / (1 - Math.abs(2 * l - 1)) : 0;
  const h = !d ? 0 : max === r ? ((g - b) / d + 6) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
  const step = lum(bg) < 0.2 ? 0.01 : -0.01;
  let out = hex.toLowerCase();
  while (contrast(out, bg) < need) {
    l += step;
    const a = s * Math.min(l, 1 - l);
    out = "#" + [0, 8, 4].map((n) => {
      const k = (n + h * 2) % 12;
      return Math.round(255 * (l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1)))).toString(16).padStart(2, "0");
    }).join("");
  }
  return out;
}

function clean(id, svg) {
  svg = svg
    .replace(/<\?xml[\s\S]*?\?>|<!DOCTYPE[\s\S]*?>|<!--[\s\S]*?-->|<metadata[\s\S]*?<\/metadata>|<title>[\s\S]*?<\/title>/g, "")
    .replace(/<sodipodi:namedview[\s\S]*?(\/>|<\/sodipodi:namedview>)/g, "")
    .replace(/\s(?:xmlns:\w+|(?:inkscape|sodipodi|xml):[\w-]+|enable-background|version|role)="[^"]*"/g, "");
  if (/<script|<foreignObject|<image|\son\w+=|(?:href|src)="(?!#)|@import/i.test(svg)) throw new Error(`${id}: unsafe svg`);
  // A <style> would leak into the page: its fills become attributes.
  for (const [, css] of svg.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g))
    for (const [, cls, fill] of css.matchAll(/\.([\w-]+)\s*\{\s*fill:\s*(#\w+);?\s*\}/g))
      svg = svg.replaceAll(`class="${cls}"`, `fill="${fill}"`);
  svg = svg.replace(/<style[\s\S]*?<\/style>/g, "");
  // Ids are global in a page.
  svg = svg.replace(/\sid="([^"]+)"/g, (m, i) => (svg.includes(`#${i}`) ? ` id="vm-${id}-${i}"` : ""));
  svg = svg.replace(/url\(#([^)]+)\)/g, `url(#vm-${id}-$1)`).replace(/href="#([^"]+)"/g, `href="#vm-${id}-$1"`);
  const box = /viewBox="([^"]+)"/.exec(svg)[1].trim().split(/[\s,]+/).map(Number);
  const inner = svg.replace(/^[\s\S]*?<svg[^>]*>/, "").replace(/<\/svg>\s*$/, "").replace(/\s+/g, " ").replace(/> </g, "><").trim();
  return { box: box.join(" "), ratio: +(box[2] / box[3]).toFixed(2), inner };
}

const files = new Set(readdirSync(dir).filter((f) => f.endsWith(".svg")).map((f) => f.slice(0, -4)));
const out = {};
for (const v of vendors) {
  const e = { name: v.name, match: v.match };
  if (files.delete(v.id)) {
    Object.assign(e, clean(v.id, readFileSync(join(dir, `${v.id}.svg`), "utf8")));
    if (v.wide) e.wide = 1;
    if (!v.ownColors) {
      // "flat": the file paints itself in the one brand colour; drop it.
      if (v.flat) e.inner = e.inner.replace(/\sfill="#\w+"/g, "");
    }
    // Python reads these two from vendors.json: written back below.
    e.light = v.light = tone(v.color, "#ffffff", 3);
    e.dark = v.dark = tone(v.darkFrom ?? v.color, "#15171c", 4.5);
  } else e.initials = v.initials;
  if (!e.inner && !e.initials) throw new Error(`${v.id}: no symbol and no initials`);
  out[v.id] = e;
}
if (files.size) throw new Error(`not in vendors.json: ${[...files]}`);
const src = readFileSync(join(assets, "vendor-marks.src.js"), "utf8");
writeFileSync(join(assets, "vendor-marks.js"), src.replace("/*VENDORS*/{}", () => JSON.stringify(out)));
writeFileSync(join(dir, "vendors.json"), `[\n${vendors.map((v) => "  " + JSON.stringify(v)).join(",\n")}\n]\n`);
console.log(`${vendors.length} vendors, ${vendors.filter((v) => out[v.id].inner).length} with a symbol`);
