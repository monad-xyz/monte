import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(__dirname, "..");
const repoRoot = path.resolve(appRoot, "../..");
const docsSrc = path.join(repoRoot, "docs");
const demoSrc = path.join(repoRoot, "demo");
const contentDir = path.join(appRoot, "content");
const publicDir = path.join(contentDir, "public");
const publicSrc = path.join(appRoot, "public");
const publicDemoDir = path.join(publicDir, "demo");

fs.rmSync(contentDir, { recursive: true, force: true });
fs.cpSync(docsSrc, contentDir, { recursive: true });
fs.mkdirSync(publicDemoDir, { recursive: true });
if (fs.existsSync(publicSrc)) {
  fs.cpSync(publicSrc, publicDir, { recursive: true });
}

const signalViewerDemoSrc = path.join(demoSrc, "signal-viewer");
const publicSignalViewerDemoDir = path.join(publicDemoDir, "signal-viewer");
fs.mkdirSync(publicSignalViewerDemoDir, { recursive: true });
for (const filename of ["index.html", "trace.json"]) {
  const src = path.join(signalViewerDemoSrc, filename);
  const dest = path.join(publicSignalViewerDemoDir, filename);
  if (!fs.existsSync(src)) {
    throw new Error(`Missing demo asset: ${src}. Run \`python3 scripts/build_demo.py\` first.`);
  }
  fs.copyFileSync(src, dest);
}

const liveViewerDemoSrc = path.join(demoSrc, "live-viewer");
const publicLiveViewerDemoDir = path.join(publicDemoDir, "live-viewer");
fs.mkdirSync(publicLiveViewerDemoDir, { recursive: true });
for (const filename of ["index.html", "data.json"]) {
  const src = path.join(liveViewerDemoSrc, filename);
  const dest = path.join(publicLiveViewerDemoDir, filename);
  if (!fs.existsSync(src)) {
    throw new Error(
      `Missing LiveViewer demo asset: ${src}. Run \`node scripts/build_live_viewer_demo.mjs\` first.`
    );
  }
  fs.copyFileSync(src, dest);
}

console.log(`Synced docs/ -> ${contentDir} and demo/ -> ${publicDemoDir}`);
