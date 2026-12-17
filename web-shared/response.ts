type ErrorBody = Record<string, unknown>

export class ApiError extends globalThis.Error {
  readonly status: number
  declare readonly data?: ErrorBody

  constructor(code: number, detail: string, data?: ErrorBody) {
    super(detail)
    this.status = code
    if (data !== undefined) this.data = data
  }
}

// Decode the response body exactly once. Only the admin client needs the
// structured failure payload (e.g. validation and recovery details).
export async function responseError(res: Response, fallback: string, adminFallback?: string) {
  const mime = res.headers.get("content-type") ?? ""
  const code = res.status
  if (mime.startsWith("text/plain")) {
    const message = (await res.text()).trim()
    if (message) return new ApiError(code, message)
  } else if (mime.startsWith("application/json")) {
    const data = await res.json().catch(() => null) as ErrorBody | null
    if (data && adminFallback) {
      const message = [data.error, data.message].find(v => typeof v === "string")
      return new ApiError(code, message || adminFallback, data)
    }
    if (typeof data?.error === "string") return new ApiError(code, data.error.trim() || fallback)
  }
  return new ApiError(code, fallback)
}
