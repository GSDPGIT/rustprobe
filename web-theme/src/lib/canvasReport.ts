export const FONT_SANS = `"Inter", -apple-system, BlinkMacSystemFont, "PingFang SC", "Microsoft YaHei", sans-serif`

export function reportContext(width: number, height: number, scale: number) {
  const canvas = document.createElement("canvas")
  canvas.width = Math.round(width * scale)
  canvas.height = Math.round(height * scale)
  const ctx = canvas.getContext("2d")
  ctx?.scale(scale, scale)
  return ctx
}

export function traceRounded(ctx: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
  ctx.beginPath(); ctx.moveTo(x + r, y); ctx.arcTo(x + w, y, x + w, y + h, r)
  ctx.arcTo(x + w, y + h, x, y + h, r); ctx.arcTo(x, y + h, x, y, r); ctx.arcTo(x, y, x + w, y, r); ctx.closePath()
}

export function fitText(ctx: CanvasRenderingContext2D, text: string, maxW: number): string {
  if (ctx.measureText(text).width <= maxW) return text
  let out = text
  while (out.length > 1 && ctx.measureText(`${out}…`).width > maxW) out = out.slice(0, -1)
  return `${out}…`
}

export const posterText = (ctx: CanvasRenderingContext2D) => (text: string, x: number, y: number, font: string, color: string, limit?: number) => {
    ctx.font = `${font} ${FONT_SANS}`
    ctx.fillStyle = color
    ctx.fillText(limit ? fitText(ctx, text, limit) : text, x, y)
  }

export function download(href: string, filename: string, revokeMs = 0) {
  const anchor = document.createElement("a")
  anchor.href = href
  anchor.download = filename
  anchor.click()
  if (revokeMs) setTimeout(() => URL.revokeObjectURL(href), revokeMs)
}
