import { ApiError, responseError } from "../../../web-shared/response.ts"
export { ApiError }

const MIB = 1024 ** 2
export const CHUNK = 4 * MIB
const binaryPost = { method: "POST", headers: { "content-type": "application/octet-stream" } }

export function failure(response: Response): Promise<ApiError> {
  const { status } = response
  const message = status >= 500
    ? `hub 没有正常响应（HTTP ${status}），检查 hub 是否在运行、反向代理是否指向它`
    : `请求被拦截（HTTP ${status}），不是 hub 的回复，检查反向代理或 CDN 的设置`
  return responseError(response, message, `请求未通过（HTTP ${status}）`)
}

export async function checked(path: string, init?: RequestInit, chunk = false) {
  const response = await send(`/api${path}`, init)
  if (response.ok) return response
  if (chunk && response.status === 413) {
    const limit = CHUNK / MIB
    throw new ApiError(413, `反向代理拒收了 ${limit} MiB 的分片，把 nginx 的 client_max_body_size 调到 ${limit * 2}m`)
  }
  throw await failure(response)
}

export async function send(endpoint: string, options?: RequestInit): Promise<Response> {
  try {
    const method = (options?.method ?? "GET").toUpperCase()
    let init = options
    if (method !== "GET" && method !== "HEAD") {
      const headers = new Headers(options?.headers)
      if (!headers.has("x-requested-with")) headers.set("x-requested-with", "RustProbe")
      init = { ...options, headers }
    }
    return await fetch(endpoint, init)
  } catch (err) {
    if ((err as Error).name === "AbortError") throw err
    throw new ApiError(0, "连不上 hub，检查网络后重试")
  }
}

async function decodeJson<T>(response: Response): Promise<T> {
  return response.json().catch(() => {
    throw new ApiError(response.status, "收到的不是 hub 的回复，检查反向代理是否把 /api 转给了 hub")
  })
}

export async function api<T>(path: string, options?: RequestInit): Promise<T> {
  const headers = options?.body
    ? { "content-type": "application/json", ...options.headers }
    : options?.headers
  const response = await checked(path, { ...options, headers })
  return response.status === 204 ? (undefined as T) : decodeJson<T>(response)
}

type Progress = (sent: number) => void

export async function upload<T>(path: string, file: File, onProgress?: Progress, signal?: AbortSignal): Promise<T> {
  if (!file.size) throw new ApiError(400, "文件是空的")
  const bytes = crypto.getRandomValues(new Uint8Array(16))
  const id = Array.from(bytes, b => b.toString(16).padStart(2, "0")).join("")

  for (let offset = 0; ; offset += CHUNK) {
    if (signal?.aborted) {
      throw new DOMException("aborted", "AbortError")
    }
    const end = Math.min(offset + CHUNK, file.size)
    const isFinalChunk = end >= file.size
    // Never abort the final chunk: once received, the hub commits it unconditionally.
    const response = await checked(`${path}?offset=${offset}&total=${file.size}&upload_id=${id}`, {
      ...binaryPost,
      body: file.slice(offset, end),
      signal: isFinalChunk ? undefined : signal,
    }, true)
    onProgress?.(end)
    if (isFinalChunk) return decodeJson<T>(response)
  }
}
