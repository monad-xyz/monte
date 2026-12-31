# monte Docs & Interactive Demo Site

VitePress site built directly from `docs/` and bundling the static Signal Viewer replay (`demo/signal-viewer/` at `/demo/signal-viewer/`) and LiveViewer replay (`demo/live-viewer/` at `/demo/live-viewer/`).

## Local Preview

```sh
./apps/docs/scripts/preview.sh        # builds and serves on http://localhost:5173/
./apps/docs/scripts/preview.sh 4173   # custom port
```

Or from `apps/docs/`:

```sh
npm ci
npm run preview
```

Do not run `vitepress dev` directly — `vitepress-plugin-mermaid`'s CommonJS `fastdom` dependency fails to bundle in Vite dev mode and renders a blank page. Both `npm run dev` and `npm run preview` run `vitepress build` + `vitepress preview`.

## Deploying on Vercel

Create a Vercel project linked to `monad-xyz/monte` with:

- **Root Directory:** `apps/docs`
- **Build Command:** `npm run build`
- **Output Directory:** `dist`
- **Install Command:** `npm ci`
- Ensure *"Include source files outside of the Root Directory in the Build Step"* is enabled (Vercel default) so VitePress can read `../../docs` and copy `../../demo`.

## OpenGraph Images

`npm run build` automatically generates a `1200×630` PNG OpenGraph image for every docs page under `dist/og/` and injects `og:*` and `twitter:*` meta tags into each page's `<head>`. Image URLs default to `https://monte.trade` (or `SITE_URL` when set, and `VERCEL_URL` on Vercel preview deployments).

## LLM-Friendly Docs (`llms.txt`)

`npm run build` also emits:

- `dist/llms.txt` — structured [llmstxt.org](https://llmstxt.org/) index of all documentation pages grouped by section.
- `dist/llms-full.txt` — single-file Markdown concatenation of the full documentation corpus.
- Raw `.md` files alongside each HTML route so every link in `llms.txt` serves plain Markdown directly.
