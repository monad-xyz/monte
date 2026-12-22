import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import satori from "satori";
import { Resvg } from "@resvg/resvg-js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(__dirname, "..");

export const OG_WIDTH = 1200;
export const OG_HEIGHT = 630;
export const DEFAULT_SITE_URL = "https://monte.trade";
export const DEFAULT_SITE_DESCRIPTION =
  "Open-source Rust & Python market-making framework across CEXs and on-chain order books.";

export function resolveSiteUrl() {
  const explicit = process.env.SITE_URL?.trim();
  if (explicit) {
    return explicit.replace(/\/+$/, "");
  }
  if (process.env.VERCEL_ENV === "preview" && process.env.VERCEL_URL) {
    return `https://${process.env.VERCEL_URL.replace(/^https?:\/\//, "").replace(/\/+$/, "")}`;
  }
  return DEFAULT_SITE_URL;
}

export function getRoutePath(relativePath) {
  const normalized = relativePath.replace(/\\/g, "/");
  if (normalized === "index.md") {
    return "/";
  }
  if (normalized.endsWith("/index.md")) {
    return `/${normalized.slice(0, -"index.md".length)}`;
  }
  return `/${normalized.replace(/\.md$/, "")}`;
}

export function getOgImageRelPath(relativePath) {
  const normalized = relativePath.replace(/\\/g, "/");
  return `og/${normalized.replace(/\.md$/, ".png")}`;
}

export function getCategoryLabel(relativePath) {
  const normalized = relativePath.replace(/\\/g, "/");
  if (normalized === "index.md") return "DOCUMENTATION";
  if (normalized === "changelog.md") return "CHANGELOG";
  if (normalized.startsWith("signals/")) return "SIGNAL LIBRARY";
  if (normalized.startsWith("concepts/")) return "CONCEPTS";
  if (normalized.startsWith("architecture/")) return "ARCHITECTURE";
  if (normalized.startsWith("core-workflow/")) return "RESEARCH WORKFLOW";
  if (normalized.startsWith("recipes/")) return "RECIPES";
  if (normalized.startsWith("venues/market-data/")) return "MARKET DATA VENUES";
  if (normalized.startsWith("venues/order-entry/")) return "ORDER ENTRY VENUES";
  if (normalized.startsWith("venues/")) return "VENUES";
  if (normalized.startsWith("operations/")) return "OPERATIONS";
  if (normalized.startsWith("reference/")) return "REFERENCE";
  if (normalized.startsWith("checklists/")) return "CHECKLISTS";
  if (normalized.startsWith("analysis/")) return "ANALYSIS";
  return "GETTING STARTED";
}

function stripInlineMarkdown(text) {
  const codeSpans = [];
  const withPlaceholders = text.replace(/`([^`]+)`/g, (_, code) => {
    const idx = codeSpans.push(code) - 1;
    return `\u0000CODE${idx}\u0000`;
  });

  const stripped = withPlaceholders
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/\*([^*]+)\*/g, "$1")
    .replace(/(^|[\s(])_([^_]+)_(?=[\s).,;:!?]|$)/g, "$1$2")
    .replace(/<\/?[a-z][a-z0-9-]*(?:\s+[^>]*)?>/gi, "")
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"');

  return stripped
    .replace(/\u0000CODE(\d+)\u0000/g, (_, idx) => codeSpans[Number(idx)])
    .replace(/\s+/g, " ")
    .trim();
}

function truncateText(text, maxChars) {
  if (text.length <= maxChars) return text;
  const sliced = text.slice(0, maxChars - 1);
  const lastSpace = sliced.lastIndexOf(" ");
  const cut = lastSpace > maxChars * 0.6 ? sliced.slice(0, lastSpace) : sliced;
  return `${cut.replace(/[,;:\s-]+$/, "")}…`;
}

export function extractPageDescription(
  markdown,
  fallback = DEFAULT_SITE_DESCRIPTION
) {
  if (!markdown) return fallback;

  // Strip YAML frontmatter if present.
  const body = markdown.replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n?/, "");
  const lines = body.split(/\r?\n/);

  // Start after the first H1 heading if present.
  const h1Index = lines.findIndex((line) => /^#\s+/.test(line));
  const start = h1Index >= 0 ? h1Index + 1 : 0;

  let inCodeBlock = false;
  let inList = false;
  const paragraphLines = [];
  const bullets = [];
  const blockquoteLines = [];
  let collectedBlockquote = false;

  for (let i = start; i < lines.length; i++) {
    const raw = lines[i];
    const trimmed = raw.trim();

    if (trimmed.startsWith("```") || trimmed.startsWith("~~~")) {
      inCodeBlock = !inCodeBlock;
      if (paragraphLines.length > 0 || bullets.length > 0) break;
      continue;
    }
    if (inCodeBlock) continue;

    if (!trimmed) {
      if (paragraphLines.length > 0) break;
      if (blockquoteLines.length > 0) collectedBlockquote = true;
      inList = false;
      continue;
    }

    if (/^#{1,6}\s+/.test(trimmed)) {
      if (paragraphLines.length > 0 || bullets.length > 0) break;
      inList = false;
      continue;
    }

    if (trimmed.startsWith(">")) {
      if (paragraphLines.length > 0) break;
      if (!collectedBlockquote) {
        const quoteText = trimmed.replace(/^>\s?/, "").trim();
        if (quoteText) blockquoteLines.push(quoteText);
      }
      inList = false;
      continue;
    }

    // Skip images, tables, horizontal rules, and HTML comments.
    if (
      trimmed.startsWith("![") ||
      trimmed.startsWith("|") ||
      trimmed.startsWith("<!--") ||
      /^[-*_]{3,}$/.test(trimmed)
    ) {
      if (paragraphLines.length > 0) break;
      inList = false;
      continue;
    }

    // Bullet or numbered list item.
    const listMatch = trimmed.match(/^(?:[-*+]|\d+\.)\s+(.*)$/);
    if (listMatch) {
      if (paragraphLines.length > 0) break;
      bullets.push([listMatch[1]]);
      inList = true;
      continue;
    }

    // Continuation line of a list item.
    if (inList) {
      bullets[bullets.length - 1].push(trimmed);
      continue;
    }

    // If we already collected a lead bullet list, don't fall through to a later paragraph.
    if (bullets.length > 0) {
      break;
    }

    // Skip short standalone label lines like "Related docs:" before a list.
    if (paragraphLines.length === 0 && trimmed.length < 30 && trimmed.endsWith(":")) {
      if (blockquoteLines.length > 0) break;
      continue;
    }

    paragraphLines.push(trimmed);
  }

  let candidate = "";
  if (paragraphLines.length > 0) {
    candidate = stripInlineMarkdown(paragraphLines.join(" "));
  } else if (blockquoteLines.length > 0 && bullets.length === 0) {
    candidate = stripInlineMarkdown(blockquoteLines.join(" "));
  } else if (bullets.length > 0) {
    const cleaned = bullets
      .map((b) => stripInlineMarkdown(b.join(" ")))
      .filter(Boolean);
    if (cleaned.length > 0) {
      candidate = cleaned[0];
      if (candidate.length < 95 && cleaned.length > 1) {
        candidate = `${candidate} ${cleaned[1]}`;
      }
    }
  } else if (blockquoteLines.length > 0) {
    candidate = stripInlineMarkdown(blockquoteLines.join(" "));
  }

  if (!candidate) return fallback;
  const cleanedCandidate = candidate.replace(/:$/, ".");
  return truncateText(cleanedCandidate, 175);
}

// Exact vector path for the chamfered "m" monogram (x: 0..256.2, y: 65..242),
// extracted from public/monte-logo-purple.svg to match the Monte favicon mark.
const MONTE_M_PATH =
  "M34.5 65.5L28.5 68.5L21.5 75.2L3.2 93.5L0.2 99.5L0 235.5L1.2 239.5L3.5 241.5L31.5 241.8L34.2 239.5L35.5 236.5L35.5 107.5L38.5 102.2L42.5 100.8L103.5 100.8L106.5 101.5L109.8 105.5L110.2 235.5L112.5 240.5L116.5 242L141.5 241.8L145.5 238.5L146 106.5L147 103.5L151.5 100.8L217.5 101.5L220.8 105.5L221.2 107.5L221.2 236.5L222.5 239.5L226.5 242L256.2 241.5L255.8 101.5L254.5 99.2L251.5 97.5L232.5 97.2L227.5 95.5L225.2 90.5L224.8 70.5L221.5 66.5L216.5 65.2L180.5 65.2L177.5 66.2L150.5 91.8L147.5 93.8L144.5 94L140.5 92.5L116.5 68.5L112.5 66L107.5 65Z";

function buildBackdropSvg() {
  const cx = 980;
  const cy = 304;

  // Architectural 40px grid aligned to the emblem center (cx, cy).
  const gridLines = [];
  for (let x = cx % 40; x < OG_WIDTH; x += 40) {
    if (x > 24 && x < OG_WIDTH - 24) {
      gridLines.push(
        `<line x1="${x}" y1="24" x2="${x}" y2="${OG_HEIGHT - 24}" stroke="#A4AFFD" stroke-opacity="0.10" stroke-width="1"/>`
      );
    }
  }
  for (let y = cy % 40; y < OG_HEIGHT; y += 40) {
    if (y > 24 && y < OG_HEIGHT - 24) {
      gridLines.push(
        `<line x1="24" y1="${y}" x2="${OG_WIDTH - 24}" y2="${y}" stroke="#A4AFFD" stroke-opacity="0.10" stroke-width="1"/>`
      );
    }
  }

  // Stylized order-book depth ladder flanking the right-hand emblem (asks above, bids below).
  const askBars = [
    { y: 146, w: 148, op: 0.16 },
    { y: 168, w: 104, op: 0.22 },
    { y: 190, w: 176, op: 0.26 },
    { y: 212, w: 88, op: 0.20 },
    { y: 234, w: 132, op: 0.28 },
  ];
  const bidBars = [
    { y: 364, w: 142, op: 0.30 },
    { y: 386, w: 96, op: 0.22 },
    { y: 408, w: 184, op: 0.28 },
    { y: 430, w: 118, op: 0.22 },
    { y: 452, w: 158, op: 0.16 },
  ];

  const barRects = [
    ...askBars.map(
      (b) =>
        `<rect x="${1156 - b.w}" y="${b.y}" width="${b.w}" height="9" rx="3" fill="url(#askBarGrad)" fill-opacity="${b.op}"/>`
    ),
    ...bidBars.map(
      (b) =>
        `<rect x="${1156 - b.w}" y="${b.y}" width="${b.w}" height="9" rx="3" fill="url(#bidBarGrad)" fill-opacity="${b.op}"/>`
    ),
  ].join("");

  // Center the 256.2 x 177 "m" path inside the 180 x 180 emblem tile at (890, 214).
  // Scale 0.455 => 116.6 x 80.5 (~65% of tile width, matching android-chrome-512x512.png).
  const mScale = 0.455;
  const mTx = (cx - 128.1 * mScale).toFixed(2);
  const mTy = (cy - 153.5 * mScale).toFixed(2);

  return `<svg width="${OG_WIDTH}" height="${OG_HEIGHT}" viewBox="0 0 ${OG_WIDTH} ${OG_HEIGHT}" fill="none" xmlns="http://www.w3.org/2000/svg">
  <defs>
    <linearGradient id="bgGrad" x1="0" y1="0" x2="1200" y2="630" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#070812"/>
      <stop offset="55%" stop-color="#0A0C1B"/>
      <stop offset="100%" stop-color="#0F1228"/>
    </linearGradient>

    <radialGradient id="rightBloom" cx="${cx}" cy="${cy}" r="430" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#A4AFFD" stop-opacity="0.26"/>
      <stop offset="45%" stop-color="#6A77F5" stop-opacity="0.12"/>
      <stop offset="100%" stop-color="#0A0C1B" stop-opacity="0"/>
    </radialGradient>

    <radialGradient id="leftBloom" cx="140" cy="590" r="360" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#A4AFFD" stop-opacity="0.10"/>
      <stop offset="100%" stop-color="#070812" stop-opacity="0"/>
    </radialGradient>

    <radialGradient id="gridMaskGrad" cx="960" cy="${cy}" r="480" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#FFFFFF" stop-opacity="1"/>
      <stop offset="65%" stop-color="#FFFFFF" stop-opacity="0.42"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0"/>
    </radialGradient>
    <mask id="gridMask">
      <rect width="${OG_WIDTH}" height="${OG_HEIGHT}" fill="url(#gridMaskGrad)"/>
    </mask>

    <linearGradient id="frameStroke" x1="24" y1="24" x2="1176" y2="606" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#A4AFFD" stop-opacity="0.30"/>
      <stop offset="50%" stop-color="#A4AFFD" stop-opacity="0.14"/>
      <stop offset="100%" stop-color="#A4AFFD" stop-opacity="0.24"/>
    </linearGradient>

    <linearGradient id="topSpecular" x1="160" y1="24" x2="1040" y2="24" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#A4AFFD" stop-opacity="0"/>
      <stop offset="30%" stop-color="#A4AFFD" stop-opacity="0.65"/>
      <stop offset="50%" stop-color="#FFFFFF" stop-opacity="0.88"/>
      <stop offset="70%" stop-color="#A4AFFD" stop-opacity="0.65"/>
      <stop offset="100%" stop-color="#A4AFFD" stop-opacity="0"/>
    </linearGradient>

    <linearGradient id="askBarGrad" x1="940" y1="0" x2="1156" y2="0" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#6F7CF2"/>
      <stop offset="100%" stop-color="#A4AFFD"/>
    </linearGradient>
    <linearGradient id="bidBarGrad" x1="940" y1="0" x2="1156" y2="0" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#A4AFFD"/>
      <stop offset="100%" stop-color="#D5DBFF"/>
    </linearGradient>

    <linearGradient id="midLineGrad" x1="780" y1="${cy}" x2="1156" y2="${cy}" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#A4AFFD" stop-opacity="0"/>
      <stop offset="35%" stop-color="#A4AFFD" stop-opacity="0.48"/>
      <stop offset="100%" stop-color="#A4AFFD" stop-opacity="0.20"/>
    </linearGradient>

    <linearGradient id="tileFill" x1="890" y1="214" x2="1070" y2="394" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#B8C2FF"/>
      <stop offset="48%" stop-color="#A4AFFD"/>
      <stop offset="100%" stop-color="#8390F7"/>
    </linearGradient>

    <linearGradient id="tileStroke" x1="890" y1="214" x2="1070" y2="394" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#FFFFFF" stop-opacity="0.68"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.14"/>
    </linearGradient>

    <radialGradient id="tileGlow" cx="${cx}" cy="${cy}" r="154" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#A4AFFD" stop-opacity="0.42"/>
      <stop offset="60%" stop-color="#A4AFFD" stop-opacity="0.11"/>
      <stop offset="100%" stop-color="#A4AFFD" stop-opacity="0"/>
    </radialGradient>

    <clipPath id="frameClip">
      <rect x="24" y="24" width="1152" height="582" rx="22"/>
    </clipPath>
  </defs>

  <!-- Base obsidian-indigo canvas -->
  <rect width="${OG_WIDTH}" height="${OG_HEIGHT}" fill="url(#bgGrad)"/>

  <!-- Everything clipped cleanly inside the rounded outer frame -->
  <g clip-path="url(#frameClip)">
    <rect x="24" y="24" width="1152" height="582" fill="#0A0C1A" fill-opacity="0.55"/>
    <rect width="${OG_WIDTH}" height="${OG_HEIGHT}" fill="url(#rightBloom)"/>
    <rect width="${OG_WIDTH}" height="${OG_HEIGHT}" fill="url(#leftBloom)"/>

    <!-- Masked precision grid -->
    <g mask="url(#gridMask)">
      ${gridLines.join("")}
    </g>

    <!-- Stylized order-book depth motif -->
    ${barRects}

    <!-- Subtle microprice / spread axis -->
    <line x1="780" y1="${cy}" x2="1156" y2="${cy}" stroke="url(#midLineGrad)" stroke-width="1" stroke-dasharray="4 5"/>

    <!-- Concentric architectural frame around the emblem -->
    <rect x="866" y="190" width="228" height="228" rx="46" stroke="#A4AFFD" stroke-opacity="0.18" stroke-width="1"/>
    <rect x="878" y="202" width="204" height="204" rx="40" fill="#0B0E20" fill-opacity="0.62" stroke="#A4AFFD" stroke-opacity="0.26" stroke-width="1"/>

    <!-- Subtle registration ticks on grid intersections flanking the left edge of the halo -->
    <path d="M856 184H864M860 180V188" stroke="#A4AFFD" stroke-opacity="0.45" stroke-width="1.2"/>
    <path d="M856 424H864M860 420V428" stroke="#A4AFFD" stroke-opacity="0.45" stroke-width="1.2"/>

    <!-- Soft glow directly behind the Monte favicon emblem -->
    <circle cx="${cx}" cy="${cy}" r="154" fill="url(#tileGlow)"/>

    <!-- Signature Monte favicon tile (#A4AFFD rounded square + crisp white "m") -->
    <rect x="890" y="214" width="180" height="180" rx="34" fill="url(#tileFill)" stroke="url(#tileStroke)" stroke-width="1.5"/>
    <path d="${MONTE_M_PATH}" fill="#FFFFFF" transform="translate(${mTx} ${mTy}) scale(${mScale})"/>
  </g>

  <!-- Crisp outer hairline frame + top specular light catch -->
  <rect x="24.5" y="24.5" width="1151" height="581" rx="21.5" stroke="url(#frameStroke)" stroke-width="1"/>
  <rect x="160" y="24" width="880" height="1.5" fill="url(#topSpecular)"/>
</svg>`;
}

let cachedAssets = null;

function loadAssets() {
  if (cachedAssets) return cachedAssets;

  const interDir = path.join(appRoot, "node_modules/@fontsource/inter/files");
  const monoDir = path.join(
    appRoot,
    "node_modules/@fontsource/jetbrains-mono/files"
  );

  const fonts = [
    {
      name: "Inter",
      data: fs.readFileSync(path.join(interDir, "inter-latin-400-normal.woff")),
      weight: 400,
      style: "normal",
    },
    {
      name: "Inter",
      data: fs.readFileSync(path.join(interDir, "inter-latin-500-normal.woff")),
      weight: 500,
      style: "normal",
    },
    {
      name: "Inter",
      data: fs.readFileSync(path.join(interDir, "inter-latin-600-normal.woff")),
      weight: 600,
      style: "normal",
    },
    {
      name: "Inter",
      data: fs.readFileSync(path.join(interDir, "inter-latin-700-normal.woff")),
      weight: 700,
      style: "normal",
    },
    {
      name: "JetBrains Mono",
      data: fs.readFileSync(
        path.join(monoDir, "jetbrains-mono-latin-500-normal.woff")
      ),
      weight: 500,
      style: "normal",
    },
  ];

  // Rasterize the white wordmark at 2x resolution for crisp rendering in satori.
  const logoSvgPath = path.join(appRoot, "public/monte-logo-white.svg");
  const logoSvg = fs.readFileSync(logoSvgPath, "utf8");
  const logoPng = new Resvg(logoSvg, {
    fitTo: { mode: "width", value: 360 },
  })
    .render()
    .asPng();
  const logoDataUri = `data:image/png;base64,${Buffer.from(logoPng).toString("base64")}`;

  // Rasterize the backdrop artwork once for all pages.
  const backdropPng = new Resvg(buildBackdropSvg(), {
    fitTo: { mode: "width", value: OG_WIDTH },
  })
    .render()
    .asPng();
  const backdropDataUri = `data:image/png;base64,${Buffer.from(backdropPng).toString("base64")}`;

  cachedAssets = { fonts, logoDataUri, backdropDataUri };
  return cachedAssets;
}

function chooseTitleFontSize(title) {
  const longestWord = title
    .split(/\s+/)
    .reduce((max, word) => Math.max(max, word.length), 0);

  // Prevent long unbreakable identifiers (e.g. TradePacketAccumulatorImpulse)
  // from overflowing the 720px text column.
  if (longestWord >= 26) return 44;
  if (longestWord >= 22) return 50;

  if (title.length <= 22) return 62;
  if (title.length <= 34) return 54;
  if (title.length <= 58) return 48;
  return 40;
}

function buildCardElement({
  title,
  description,
  category,
  routePath,
  displayHost,
  logoDataUri,
  backdropDataUri,
}) {
  const displayTitle = truncateText(title || "monte", 88);
  const displayDescription = truncateText(
    description || DEFAULT_SITE_DESCRIPTION,
    175
  );
  const titleFontSize = chooseTitleFontSize(displayTitle);
  const isHome = routePath === "/";
  const trimmedRoute = isHome ? "" : truncateText(routePath, 48);

  return {
    type: "div",
    props: {
      style: {
        width: `${OG_WIDTH}px`,
        height: `${OG_HEIGHT}px`,
        display: "flex",
        position: "relative",
        overflow: "hidden",
        backgroundColor: "#070812",
        fontFamily: "Inter",
        color: "#F8FAFC",
      },
      children: [
        // Pre-rendered backdrop artwork (ambient glows, precision grid, order-book ladder, Monte favicon emblem)
        {
          type: "img",
          props: {
            src: backdropDataUri,
            width: OG_WIDTH,
            height: OG_HEIGHT,
            style: {
              position: "absolute",
              top: 0,
              left: 0,
              width: `${OG_WIDTH}px`,
              height: `${OG_HEIGHT}px`,
            },
          },
        },
        // Inner padded content frame (aligned cleanly inside the 24px inset border)
        {
          type: "div",
          props: {
            style: {
              flex: 1,
              display: "flex",
              flexDirection: "column",
              justifyContent: "space-between",
              padding: "64px 72px 58px 72px",
              position: "relative",
            },
            children: [
              // Header row: White Monte wordmark + Category pill
              {
                type: "div",
                props: {
                  style: {
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                  },
                  children: [
                    {
                      type: "img",
                      props: {
                        src: logoDataUri,
                        width: 178,
                        height: 42,
                        style: {
                          display: "block",
                        },
                      },
                    },
                    {
                      type: "div",
                      props: {
                        style: {
                          display: "flex",
                          alignItems: "center",
                          gap: "10px",
                          padding: "8px 18px",
                          borderRadius: "999px",
                          border: "1px solid rgba(164, 175, 253, 0.30)",
                          backgroundColor: "rgba(164, 175, 253, 0.10)",
                          color: "#D5DBFF",
                          fontFamily: "JetBrains Mono",
                          fontSize: "15px",
                          fontWeight: 500,
                          letterSpacing: "0.09em",
                        },
                        children: [
                          {
                            type: "div",
                            props: {
                              style: {
                                width: "7px",
                                height: "7px",
                                borderRadius: "999px",
                                backgroundColor: "#A4AFFD",
                              },
                            },
                          },
                          {
                            type: "div",
                            props: {
                              children: category,
                            },
                          },
                        ],
                      },
                    },
                  ],
                },
              },
              // Main content column: Title + Description (kept clear of right-hand emblem)
              {
                type: "div",
                props: {
                  style: {
                    display: "flex",
                    flexDirection: "column",
                    gap: "20px",
                    maxWidth: "720px",
                  },
                  children: [
                    {
                      type: "div",
                      props: {
                        style: {
                          fontSize: `${titleFontSize}px`,
                          fontWeight: 700,
                          lineHeight: 1.12,
                          letterSpacing: "-0.03em",
                          color: "#FFFFFF",
                        },
                        children: displayTitle,
                      },
                    },
                    {
                      type: "div",
                      props: {
                        style: {
                          fontSize: "23px",
                          fontWeight: 400,
                          lineHeight: 1.48,
                          color: "#AEB8D4",
                          maxWidth: "690px",
                        },
                        children: displayDescription,
                      },
                    },
                  ],
                },
              },
              // Footer bar: Two-tone route breadcrumb + tagline
              {
                type: "div",
                props: {
                  style: {
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    paddingTop: "20px",
                    borderTop: "1px solid rgba(164, 175, 253, 0.16)",
                  },
                  children: [
                    {
                      type: "div",
                      props: {
                        style: {
                          display: "flex",
                          alignItems: "center",
                          fontFamily: "JetBrains Mono",
                          fontSize: "17px",
                          fontWeight: 500,
                        },
                        children: isHome
                          ? [
                              {
                                type: "div",
                                props: {
                                  style: { color: "#D5DBFF" },
                                  children: displayHost,
                                },
                              },
                            ]
                          : [
                              {
                                type: "div",
                                props: {
                                  style: { color: "#D5DBFF" },
                                  children: displayHost,
                                },
                              },
                              {
                                type: "div",
                                props: {
                                  style: { color: "#A4AFFD" },
                                  children: trimmedRoute,
                                },
                              },
                            ],
                      },
                    },
                    {
                      type: "div",
                      props: {
                        style: {
                          fontSize: "16px",
                          fontWeight: 500,
                          color: "#808BA8",
                          letterSpacing: "-0.01em",
                        },
                        children: isHome
                          ? "github.com/monad-xyz/monte"
                          : "Rust & Python Market-Making Framework",
                      },
                    },
                  ],
                },
              },
            ],
          },
        },
      ],
    },
  };
}

export async function renderOgImagePng({
  title,
  description,
  category,
  routePath,
  siteUrl = resolveSiteUrl(),
}) {
  const { fonts, logoDataUri, backdropDataUri } = loadAssets();
  const displayHost = siteUrl.replace(/^https?:\/\//, "").replace(/\/+$/, "");

  const svg = await satori(
    buildCardElement({
      title,
      description,
      category,
      routePath,
      displayHost,
      logoDataUri,
      backdropDataUri,
    }),
    {
      width: OG_WIDTH,
      height: OG_HEIGHT,
      fonts,
    }
  );

  const resvg = new Resvg(svg, {
    fitTo: { mode: "width", value: OG_WIDTH },
  });
  return resvg.render().asPng();
}

export async function generateOgImages(pages, outDir, siteUrl = resolveSiteUrl()) {
  const entries = Array.from(pages.values());
  const concurrency = 8;
  let index = 0;

  async function worker() {
    while (index < entries.length) {
      const current = entries[index++];
      const png = await renderOgImagePng({
        title: current.title,
        description: current.description,
        category: current.category,
        routePath: current.routePath,
        siteUrl,
      });
      const destPath = path.join(outDir, current.ogImageRelPath);
      fs.mkdirSync(path.dirname(destPath), { recursive: true });
      fs.writeFileSync(destPath, png);
    }
  }

  await Promise.all(
    Array.from({ length: Math.min(concurrency, entries.length) }, () => worker())
  );
  return entries.length;
}
