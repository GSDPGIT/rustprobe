# RustProbe Sandboxed Theme Starter

Zero-build template for building community themes that run inside RustProbe Hub's `null-origin` CSP sandbox.

## Local Preview (No Build Step Required)

```bash
python3 -m http.server 8088
# Open http://localhost:8088 — built-in mock nodes render automatically.
```

## Hot-Install in RustProbe Hub

1. Fork or push your customized theme directory (with `theme.json` and `index.html`) to a public GitHub repository.
2. Open RustProbe Hub Admin -> **Themes** -> paste your repository URL and click **Install**.
3. RustProbe serves your theme with `Content-Security-Policy: sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'` — use safe DOM APIs (`textContent`) and relative `/api/nodes` fetches.
