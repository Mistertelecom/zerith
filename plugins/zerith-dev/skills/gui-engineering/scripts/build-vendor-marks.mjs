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
      // The brand colour, or the text colour where it would disappear.
      e.light = contrast(v.color, "#ffffff") >= 3 ? v.color : "";
      e.dark = contrast(v.color, "#15171c") >= 3 ? v.color : "";
    }
  } else e.initials = v.initials;
  if (!e.inner && !e.initials) throw new Error(`${v.id}: no symbol and no initials`);
  out[v.id] = e;
}
if (files.size) throw new Error(`not in vendors.json: ${[...files]}`);
const src = readFileSync(join(assets, "vendor-marks.src.js"), "utf8");
writeFileSync(join(assets, "vendor-marks.js"), src.replace("/*VENDORS*/{}", () => JSON.stringify(out)));
console.log(`${vendors.length} vendors, ${vendors.filter((v) => out[v.id].inner).length} with a symbol`);
