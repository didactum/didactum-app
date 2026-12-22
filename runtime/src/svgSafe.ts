/**
 * The one SVG allowlist. The Stage paints model-written SVG through it, and the app cleans the same
 * markup before it becomes an image URI.
 */

export const SVG_NS = 'http://www.w3.org/2000/svg';

const ALLOWED_SVG_TAGS = new Set([
  'svg',
  'g',
  'defs',
  'symbol',
  'title',
  'desc',
  'path',
  'rect',
  'circle',
  'ellipse',
  'line',
  'polyline',
  'polygon',
  'text',
  'tspan',
  'marker',
  'clippath',
  'mask',
  'lineargradient',
  'radialgradient',
  'stop',
  'pattern',
]);

const ALLOWED_SVG_ATTRS = new Set([
  'id',
  'class',
  'viewbox',
  'xmlns',
  'width',
  'height',
  'x',
  'y',
  'x1',
  'y1',
  'x2',
  'y2',
  'cx',
  'cy',
  'r',
  'rx',
  'ry',
  'd',
  'points',
  'transform',
  'preserveaspectratio',
  'fill',
  'fill-opacity',
  'fill-rule',
  'stroke',
  'stroke-width',
  'stroke-opacity',
  'stroke-linecap',
  'stroke-linejoin',
  'stroke-dasharray',
  'stroke-dashoffset',
  'stroke-miterlimit',
  'opacity',
  'color',
  'font-family',
  'font-size',
  'font-weight',
  'font-style',
  'text-anchor',
  'dominant-baseline',
  'alignment-baseline',
  'letter-spacing',
  'dx',
  'dy',
  'rotate',
  'textlength',
  'marker-start',
  'marker-mid',
  'marker-end',
  'markerwidth',
  'markerheight',
  'refx',
  'refy',
  'orient',
  'markerunits',
  'offset',
  'stop-color',
  'stop-opacity',
  'gradientunits',
  'gradienttransform',
  'spreadmethod',
  'fx',
  'fy',
  'clip-path',
  'clip-rule',
  'mask',
  'role',
  'aria-label',
  'aria-hidden',
  'data-id',
  'data-label',
  'data-kind',
  'vector-effect',
  'paint-order',
  'shape-rendering',
  'visibility',
  'display',
]);

const SAFE_LOCAL_URL_RE = /^url\(\s*#[a-zA-Z0-9_-]+\s*\)$/i;

function hasUnsafeSvgRef(val: string): boolean {
  if (val.includes('\\') || val.includes('/*')) return true;
  if (/image-set|(?:image|cross-fade)\(|src\s*\(|expression\s*\(|javascript\s*:|@import/i.test(val)) return true;
  if (/url\s*\(/i.test(val) && !SAFE_LOCAL_URL_RE.test(val)) return true;
  return false;
}

const ALLOWED_SVG_STYLE_PROPS = new Set([
  'color',
  'fill',
  'fill-opacity',
  'fill-rule',
  'opacity',
  'stop-color',
  'stop-opacity',
  'stroke',
  'stroke-width',
  'stroke-opacity',
  'stroke-linecap',
  'stroke-linejoin',
  'stroke-dasharray',
  'stroke-dashoffset',
  'stroke-miterlimit',
  'font',
  'font-family',
  'font-size',
  'font-style',
  'font-weight',
  'font-variant',
  'letter-spacing',
  'text-anchor',
  'dominant-baseline',
  'alignment-baseline',
]);

function sanitizeSvgStyle(raw: string): string {
  const kept: string[] = [];
  for (const part of raw.split(';')) {
    const colon = part.indexOf(':');
    if (colon <= 0) continue;
    const prop = part.slice(0, colon).trim().toLowerCase();
    const val = part.slice(colon + 1).trim();
    if (!ALLOWED_SVG_STYLE_PROPS.has(prop) || !val) continue;
    if (hasUnsafeSvgRef(val)) continue;
    kept.push(`${prop}:${val}`);
  }
  return kept.join('; ');
}

/** The sanitized root of `rawSvg`, or null when it is not SVG or there is no DOM to parse it. */
export function parseSafeSvg(rawSvg: string): Element | null {
  if (typeof DOMParser !== 'function') return null;
  const doc = new DOMParser().parseFromString(rawSvg, 'image/svg+xml');
  const root = doc.documentElement;
  if (!root || root.localName.toLowerCase() !== 'svg' || root.namespaceURI !== SVG_NS || doc.querySelector('parsererror')) {
    return null;
  }
  const sanitizeNode = (node: Element) => {
    for (const child of [...node.children]) {
      if (child.namespaceURI !== SVG_NS || !ALLOWED_SVG_TAGS.has(child.localName.toLowerCase())) {
        child.remove();
      } else {
        sanitizeNode(child);
      }
    }
    for (const attr of [...node.attributes]) {
      const name = attr.name.toLowerCase();
      const val = attr.value.trim();
      if (name === 'style') {
        const clean = sanitizeSvgStyle(val);
        if (clean) node.setAttribute('style', clean);
        else node.removeAttribute(attr.name);
        continue;
      }
      if (!ALLOWED_SVG_ATTRS.has(name)) {
        node.removeAttribute(attr.name);
        continue;
      }
      if (name === 'xmlns' && val !== SVG_NS) {
        node.removeAttribute(attr.name);
        continue;
      }
      if (hasUnsafeSvgRef(val)) {
        node.removeAttribute(attr.name);
      }
    }
  };
  sanitizeNode(root);
  return root;
}
