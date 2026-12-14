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
  const mime = response.headers.get("content-type") ?? ""
  if (mime.startsWith("application/json")) {
    try {
      const payload = (await response.json()) as Record<string, unknown>
      const detail =
        typeof payload?.error === "string"
          ? payload.error
          : typeof payload?.message === "string"
            ? payload.message
            : ""
      if (detail || payload) {
        return new ApiError(response.status, detail || `请求未通过（HTTP ${response.status}）`, payload)
      }
    } catch {
      // Malformed JSON error body; fall back to HTTP status summary.
    }
  }
  const plain = mime.startsWith("text/plain") ? (await response.text()).trim() : ""
  if (plain) return new ApiError(response.status, plain)
  const fallback =
    response.status >= 500
      ? `hub 没有正常响应（HTTP ${response.status}），检查 hub 是否在运行、反向代理是否指向它`
      : `请求被拦截（HTTP ${response.status}），不是 hub 的回复，检查反向代理或 CDN 的设置`
  return new ApiError(response.status, fallback)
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
  const response = await send(`/api${path}`, { ...options, headers })
  if (!response.ok) throw await failure(response)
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
  if (file.size === 0) throw new ApiError(400, "文件是空的")
  const uploadId = randomHexId()
  let finalResponse: Response | null = null

  for (let offset = 0; offset < file.size; offset += CHUNK) {
    if (signal?.aborted) throw new DOMException("aborted", "AbortError")
    const end = Math.min(offset + CHUNK, file.size)
    const isFinalChunk = end >= file.size
    // Never abort the final chunk: once received, the hub commits it unconditionally.
    const response = await send(`/api${path}?offset=${offset}&total=${file.size}&upload_id=${uploadId}`, {
      method: "POST",
      headers: { "content-type": "application/octet-stream" },
      body: file.slice(offset, end),
      signal: isFinalChunk ? undefined : signal,
    })
    if (response.status === 413) {
      throw new ApiError(413, "反向代理拒收了 4 MiB 的分片，把 nginx 的 client_max_body_size 调到 8m")
    }
    if (!response.ok) throw await failure(response)
    finalResponse = response
    onProgress?.(end)
  }

  return decodeJson<T>(finalResponse!)
}
