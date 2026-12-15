export const CHUNK = 4 * 1024 * 1024

export class ApiError extends Error {
  status: number
  data?: Record<string, unknown>

  constructor(status: number, message: string, data?: Record<string, unknown>) {
    super(message)
    this.status = status
    this.data = data
  }
}

export async function failure(response: Response): Promise<ApiError> {
  const { status, headers } = response
  const mime = headers.get("content-type") ?? ""
  if (mime.startsWith("application/json")) {
    const data = await response.json().catch(() => null) as Record<string, unknown> | null
    if (data) {
      const reason = [data.error, data.message].find(v => typeof v === "string")
      return new ApiError(status, reason || `请求未通过（HTTP ${status}）`, data)
    }
  }
  if (mime.startsWith("text/plain")) {
    const reason = (await response.text()).trim()
    if (reason) return new ApiError(status, reason)
  }
  const message = status >= 500
    ? `hub 没有正常响应（HTTP ${status}），检查 hub 是否在运行、反向代理是否指向它`
    : `请求被拦截（HTTP ${status}），不是 hub 的回复，检查反向代理或 CDN 的设置`
  return new ApiError(status, message)
}

async function checked(path: string, init: RequestInit, chunk = false) {
  const response = await send(`/api${path}`, init)
  if (response.ok) return response
  if (chunk && response.status === 413) {
    throw new ApiError(413, "反向代理拒收了 4 MiB 的分片，把 nginx 的 client_max_body_size 调到 8m")
  }
  throw await failure(response)
}

export async function send(endpoint: string, options?: RequestInit): Promise<Response> {
  try {
    return await fetch(endpoint, options)
  } catch (err) {
    if ((err as Error).name === "AbortError") throw err
    throw new ApiError(0, "连不上 hub，检查网络后重试")
  }
}

async function decodeJson<T>(response: Response): Promise<T> {
  try {
    return (await response.json()) as T
  } catch {
    throw new ApiError(response.status, "收到的不是 hub 的回复，检查反向代理是否把 /api 转给了 hub")
  }
}

export async function api<T>(path: string, options?: RequestInit): Promise<T> {
  const headers = options?.body
    ? { "content-type": "application/json", ...options.headers }
    : options?.headers
  const response = await checked(path, { ...options, headers })
  return response.status === 204 ? (undefined as T) : decodeJson<T>(response)
}

function randomHexId(byteLen = 16): string {
  const buf = crypto.getRandomValues(new Uint8Array(byteLen))
  return Array.from(buf, (b) => b.toString(16).padStart(2, "0")).join("")
}

export async function upload<T>(
  path: string,
  file: File,
  onProgress?: (sent: number) => void,
  signal?: AbortSignal,
): Promise<T> {
  if (!file.size) throw new ApiError(400, "文件是空的")
  const uploadId = randomHexId()

  for (let offset = 0; ; offset += CHUNK) {
    if (signal?.aborted) throw new DOMException("aborted", "AbortError")
    const end = Math.min(offset + CHUNK, file.size)
    const isFinalChunk = end >= file.size
    // Never abort the final chunk: once received, the hub commits it unconditionally.
    const response = await checked(`${path}?offset=${offset}&total=${file.size}&upload_id=${uploadId}`, {
      method: "POST",
      headers: { "content-type": "application/octet-stream" },
      body: file.slice(offset, end),
      signal: isFinalChunk ? undefined : signal,
    }, true)
    onProgress?.(end)
    if (isFinalChunk) return decodeJson<T>(response)
  }
}
