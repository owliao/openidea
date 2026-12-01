/**
 * Converts Android `<vector>` drawable XML into standard SVG markup for live preview in the
 * ImageViewer (supporting nested `<group>` transforms, `<path>`, `#AARRGGBB` alpha hex colors,
 * and `@color/<name>` lookups from project resources).
 */

const ANDROID_NS = "http://schemas.android.com/apk/res/android";

function attr(el: Element, name: string): string | null {
  return el.getAttributeNS(ANDROID_NS, name) ?? el.getAttribute(`android:${name}`) ?? el.getAttribute(name);
}

function parseDim(raw: string | null, fallback: number): number {
  if (!raw) return fallback;
  const n = Number.parseFloat(raw);
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

function parseNum(raw: string | null, fallback: number): number {
  if (!raw) return fallback;
  const n = Number.parseFloat(raw);
  return Number.isFinite(n) ? n : fallback;
}

/** Converts Android `#ARGB`/`#AARRGGBB`/`#RGB`/`#RRGGBB` or `@color/<name>` to a CSS color. */
export function resolveVectorColor(raw: string | null, colorMap?: Readonly<Record<string, string>>): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed === "@null") return "none";
  if (trimmed.startsWith("@color/")) {
    const key = trimmed.slice("@color/".length);
    const resolved = colorMap?.[key];
    return resolved ? resolveVectorColor(resolved, colorMap) : "currentColor";
  }
  if (trimmed.startsWith("@android:color/")) {
    const name = trimmed.slice("@android:color/".length).toLowerCase();
    if (name === "transparent") return "none";
    if (name === "white") return "#ffffff";
    if (name === "black") return "#000000";
    return "currentColor";
  }
  if (trimmed.startsWith("?attr/") || trimmed.startsWith("?android:attr/")) {
    return "currentColor";
  }
  if (trimmed.startsWith("#")) {
    const hex = trimmed.slice(1);
    if (!/^[0-9a-fA-F]+$/.test(hex)) return null;
    if (hex.length === 3 || hex.length === 6) return `#${hex}`;
    if (hex.length === 4) return `#${hex[1]}${hex[2]}${hex[3]}${hex[0]}`;
    if (hex.length === 8) return `#${hex.slice(2)}${hex.slice(0, 2)}`;
  }
  return null;
}

function escAttr(v: string): string {
  return v.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function groupTransform(el: Element): string {
  const parts: string[] = [];
  const tx = parseNum(attr(el, "translateX"), 0);
  const ty = parseNum(attr(el, "translateY"), 0);
  const px = parseNum(attr(el, "pivotX"), 0);
  const py = parseNum(attr(el, "pivotY"), 0);
  const rot = parseNum(attr(el, "rotation"), 0);
  const sx = parseNum(attr(el, "scaleX"), 1);
  const sy = parseNum(attr(el, "scaleY"), 1);

  if (tx !== 0 || ty !== 0) parts.push(`translate(${tx} ${ty})`);
  if (px !== 0 || py !== 0) parts.push(`translate(${px} ${py})`);
  if (rot !== 0) parts.push(`rotate(${rot})`);
  if (sx !== 1 || sy !== 1) parts.push(`scale(${sx} ${sy})`);
  if (px !== 0 || py !== 0) parts.push(`translate(${-px} ${-py})`);
  return parts.join(" ");
}

function renderNode(
  node: Element,
  colorMap: Readonly<Record<string, string>> | undefined,
  tint: string | null,
): string {
  const tag = node.localName;
  if (tag === "group") {
    const transform = groupTransform(node);
    const children = Array.from(node.children)
      .map((child) => renderNode(child, colorMap, tint))
      .filter(Boolean)
      .join("\n");
    return transform ? `<g transform="${escAttr(transform)}">\n${children}\n</g>` : `<g>\n${children}\n</g>`;
  }
  if (tag === "path") {
    const d = attr(node, "pathData");
    if (!d) return "";
    const fill = tint ?? resolveVectorColor(attr(node, "fillColor"), colorMap) ?? "none";
    const stroke = resolveVectorColor(attr(node, "strokeColor"), colorMap);
    const attrs: string[] = [`d="${escAttr(d)}"`, `fill="${escAttr(fill)}"`];
    const fillAlpha = attr(node, "fillAlpha");
    if (fillAlpha) attrs.push(`fill-opacity="${escAttr(fillAlpha)}"`);
    const fillType = attr(node, "fillType");
    if (fillType && fillType.toLowerCase() === "evenodd") attrs.push('fill-rule="evenodd"');
    if (stroke && stroke !== "none") {
      attrs.push(`stroke="${escAttr(stroke)}"`);
      const sw = attr(node, "strokeWidth");
      if (sw) attrs.push(`stroke-width="${escAttr(sw)}"`);
      const sa = attr(node, "strokeAlpha");
      if (sa) attrs.push(`stroke-opacity="${escAttr(sa)}"`);
      const cap = attr(node, "strokeLineCap");
      if (cap) attrs.push(`stroke-linecap="${escAttr(cap)}"`);
      const join = attr(node, "strokeLineJoin");
      if (join) attrs.push(`stroke-linejoin="${escAttr(join)}"`);
      const miter = attr(node, "strokeMiterLimit");
      if (miter) attrs.push(`stroke-miterlimit="${escAttr(miter)}"`);
    }
    return `<path ${attrs.join(" ")} />`;
  }
  return "";
}

/**
 * Converts an Android VectorDrawable XML string into an SVG document string.
 * Returns `null` when the XML is not a `<vector>` root or cannot be parsed.
 */
export function vectorDrawableToSvg(xml: string, colorMap?: Readonly<Record<string, string>>): string | null {
  if (!xml.includes("<vector")) return null;
  if (typeof DOMParser === "undefined") return null;
  const doc = new DOMParser().parseFromString(xml, "application/xml");
  if (doc.querySelector("parsererror")) return null;
  const root = doc.documentElement;
  if (!root || root.localName !== "vector") return null;

  const vw = parseDim(attr(root, "viewportWidth"), 24);
  const vh = parseDim(attr(root, "viewportHeight"), 24);
  const width = parseDim(attr(root, "width"), vw);
  const height = parseDim(attr(root, "height"), vh);
  const alpha = attr(root, "alpha");
  const tint = resolveVectorColor(attr(root, "tint"), colorMap);

  const body = Array.from(root.children)
    .map((child) => renderNode(child, colorMap, tint))
    .filter(Boolean)
    .join("\n");

  const opacityAttr = alpha ? ` opacity="${escAttr(alpha)}"` : "";
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${vw} ${vh}"${opacityAttr}>\n${body}\n</svg>`;
}
