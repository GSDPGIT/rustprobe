// Each semantic color has one pair of defaults. Build the CSS variables
// and the corresponding Tailwind utilities from exactly the same keys.
type Palette = Record<string, readonly [light: string | null, dark: string]>

const dashboard: Palette = {
  background: ["oklch(0.982 0.004 260)", "oklch(0.132 0.010 262)"],
  foreground: ["oklch(0.165 0.014 260)", "oklch(0.965 0.005 262)"],
  card: ["oklch(1 0 0)", "oklch(0.174 0.012 262)"],
  "card-foreground": ["oklch(0.165 0.014 260)", "oklch(0.965 0.005 262)"],
  popover: ["oklch(1 0 0 / 0.96)", "oklch(0.192 0.014 262 / 0.96)"],
  primary: ["oklch(0.205 0.015 260)", "oklch(0.955 0.006 262)"],
  "primary-foreground": ["oklch(0.99 0 0)", "oklch(0.155 0.012 262)"],
  secondary: ["oklch(0.952 0.006 260)", "oklch(0.225 0.014 262)"],
  "secondary-foreground": ["oklch(0.205 0.015 260)", "oklch(0.96 0.006 262)"],
  muted: ["oklch(0.952 0.006 260)", "oklch(0.220 0.014 262)"],
  "muted-foreground": ["oklch(0.50 0.015 260)", "oklch(0.665 0.015 262)"],
  accent: ["oklch(0.945 0.010 260)", "oklch(0.238 0.016 262)"],
  "accent-foreground": ["oklch(0.18 0.015 260)", "oklch(0.965 0.005 262)"],
  border: ["oklch(0.908 0.007 260)", "oklch(1 0 0 / 0.088)"],
  "focus-blue": [null, "oklch(0.66 0.18 258)"],
  ring: ["oklch(0.58 0.18 258)", "var(--focus-blue)"],
  brand: ["oklch(0.56 0.19 258)", "var(--focus-blue)"],
  online: ["oklch(0.62 0.175 152)", "oklch(0.72 0.18 152)"],
  maint: ["oklch(0.58 0.145 220)", "oklch(0.74 0.145 215)"],
  offline: ["oklch(0.55 0.012 260)", "oklch(0.52 0.014 262)"],
  warn: ["oklch(0.66 0.165 65)", "oklch(0.76 0.16 72)"],
  danger: ["oklch(0.58 0.21 25)", "oklch(0.66 0.20 25)"],
  "bar-track": ["oklch(0.935 0.007 260)", "oklch(1 0 0 / 0.085)"],
}

const ink = ["oklch(0.208 0.042 265.755)", "oklch(0.984 0.003 247.858)"] as const
const soft = ["oklch(0.968 0.007 247.896)", "oklch(0.279 0.041 260.031)"] as const
const panel = ["oklch(1 0 0)", "oklch(0.208 0.042 265.755)"] as const
const consoleColors: Palette = {
  background: ["oklch(1 0 0)", "oklch(0.129 0.042 264.695)"],
  foreground: ink,
  card: panel,
  "card-foreground": ink,
  popover: panel,
  "popover-foreground": ink,
  primary: ["oklch(0.208 0.042 265.755)", "oklch(0.929 0.013 255.508)"],
  "primary-foreground": ["oklch(0.984 0.003 247.858)", "oklch(0.208 0.042 265.755)"],
  secondary: soft,
  "secondary-foreground": ink,
  muted: soft,
  "muted-foreground": ["oklch(0.554 0.046 257.417)", "oklch(0.704 0.04 256.788)"],
  accent: soft,
  "accent-foreground": ink,
  destructive: ["oklch(0.577 0.245 27.325)", "oklch(0.704 0.191 22.216)"],
  border: ["oklch(0.929 0.013 255.508)", "oklch(1 0 0 / 10%)"],
  input: ["oklch(0.929 0.013 255.508)", "oklch(1 0 0 / 15%)"],
  ring: ["oklch(0.704 0.04 256.788)", "oklch(0.551 0.027 264.364)"],
  "switch-off": ["oklch(0.62 0.04 257)", "color-mix(in oklab, var(--input) 80%, transparent)"],
  near: ["oklch(0.575 0.12 55)", "oklch(0.8 0.1 65)"],
  over: ["oklch(0.5 0.14 27)", "oklch(0.7 0.11 25)"],
}

export function palette(admin: boolean) {
  const tokens = Object.entries(admin ? consoleColors : dashboard)
  const variables = (mode: 0 | 1) =>
    tokens.filter(([, pair]) => pair[mode] !== null).map(([key, pair]) => `--${key}: ${pair[mode]};`).join("\n")
  const aliases = tokens.filter(([key]) => key !== "focus-blue" && key !== "switch-off")
    .map(([key]) => `--color-${key}: var(--${key});`).join("\n")
  const light = variables(0)
  const colors = `
    .dark { color-scheme: dark; ${variables(1)} }
    @theme inline { ${aliases} }
  `
  const plugin = {
    name: "rustprobe-palette",
    enforce: "pre" as const,
    transform(css: string, id: string) {
      if (!id.split("?", 1)[0].endsWith(admin ? "/src/console.css" : "/src/dashboard.css")) return
      return css.replace("@rustprobe light;", light).replace("@rustprobe theme;", colors)
    },
  }
  return plugin
}
