/**
 * Minimal, dependency-free ISO/IEC 18004 QR Code encoder (Byte mode, EC Level L,
 * Versions 1..10, up to 271 UTF-8 bytes -- covers any `otpauth://totp/...` URI).
 */

// Total codewords and EC codewords per block for EC Level L, Versions 1..10.
// [dataCodewords, ecCodewordsPerBlock, numBlocksGroup1, dataPerBlockG1, numBlocksGroup2, dataPerBlockG2]
const VERSION_L: [number, number, number, number, number, number][] = [
  [0, 0, 0, 0, 0, 0],
  [19, 7, 1, 19, 0, 0], // v1 (21x21)
  [34, 10, 1, 34, 0, 0], // v2 (25x25)
  [55, 15, 1, 55, 0, 0], // v3 (29x29)
  [80, 20, 1, 80, 0, 0], // v4 (33x33)
  [108, 26, 1, 108, 0, 0], // v5 (37x37)
  [136, 18, 2, 68, 0, 0], // v6 (41x41)
  [156, 20, 2, 78, 0, 0], // v7 (45x45)
  [194, 24, 2, 97, 0, 0], // v8 (49x49)
  [232, 30, 2, 116, 0, 0], // v9 (53x53)
  [274, 18, 2, 68, 2, 69], // v10 (57x57)
]

const ALIGNMENT: number[][] = [
  [],
  [],
  [6, 18],
  [6, 22],
  [6, 26],
  [6, 30],
  [6, 34],
  [6, 22, 38],
  [6, 24, 42],
  [6, 26, 46],
  [6, 28, 50],
]

const GF_EXP = new Uint8Array(512)
const GF_LOG = new Uint8Array(256)
;(() => {
  let x = 1
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = x
    GF_LOG[x] = i
    x = (x << 1) ^ (x & 0x80 ? 0x11d : 0)
  }
  for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255]
})()

const gfMul = (a: number, b: number) => (a === 0 || b === 0 ? 0 : GF_EXP[GF_LOG[a] + GF_LOG[b]])

function rsGenerator(degree: number): Uint8Array {
  let poly = new Uint8Array([1])
  for (let i = 0; i < degree; i++) {
    const next = new Uint8Array(poly.length + 1)
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j]
      next[j + 1] ^= gfMul(poly[j], GF_EXP[i])
    }
    poly = next
  }
  return poly
}

function rsRemainder(data: Uint8Array, ecLen: number): Uint8Array {
  const gen = rsGenerator(ecLen)
  const rem = new Uint8Array(ecLen)
  for (const byte of data) {
    const factor = byte ^ rem[0]
    rem.copyWithin(0, 1)
    rem[ecLen - 1] = 0
    for (let i = 0; i < ecLen; i++) rem[i] ^= gfMul(gen[i + 1], factor)
  }
  return rem
}

function formatBits(mask: number): number {
  // EC Level L = 01
  const data = (0b01 << 3) | mask
  let rem = data << 10
  for (let i = 4; i >= 0; i--) {
    if ((rem >> (i + 10)) & 1) rem ^= 0b10100110111 << i
  }
  return ((data << 10) | rem) ^ 0b101010000010010
}

function versionBits(ver: number): number {
  let rem = ver << 12
  for (let i = 5; i >= 0; i--) {
    if ((rem >> (i + 12)) & 1) rem ^= 0b1111100100101 << i
  }
  return (ver << 12) | rem
}

function penaltyScore(grid: boolean[][]): number {
  const n = grid.length
  let score = 0
  // Rule 1: runs of >= 5
  for (let r = 0; r < n; r++) {
    let runH = 1
    let runV = 1
    for (let c = 1; c < n; c++) {
      runH = grid[r][c] === grid[r][c - 1] ? runH + 1 : 1
      if (runH === 5) score += 3
      else if (runH > 5) score += 1
      runV = grid[c][r] === grid[c - 1][r] ? runV + 1 : 1
      if (runV === 5) score += 3
      else if (runV > 5) score += 1
    }
  }
  // Rule 2: 2x2 blocks
  for (let r = 0; r < n - 1; r++) {
    for (let c = 0; c < n - 1; c++) {
      const v = grid[r][c]
      if (v === grid[r][c + 1] && v === grid[r + 1][c] && v === grid[r + 1][c + 1]) score += 3
    }
  }
  return score
}

export function encodeQr(text: string): boolean[][] {
  const utf8 = new TextEncoder().encode(text)
  let ver = 1
  while (ver <= 10) {
    const countBits = ver <= 9 ? 8 : 16
    const capacity = Math.floor((VERSION_L[ver][0] * 8 - 4 - countBits) / 8)
    if (utf8.length <= capacity) break
    ver++
  }
  if (ver > 10) throw new Error("二维码内容过长")

  const [totalData, ecLen, g1Blocks, g1Len, g2Blocks, g2Len] = VERSION_L[ver]
  const bits: number[] = []
  const pushBits = (val: number, len: number) => {
    for (let i = len - 1; i >= 0; i--) bits.push((val >> i) & 1)
  }

  // Mode 0100 (Byte)
  pushBits(0b0100, 4)
  pushBits(utf8.length, ver <= 9 ? 8 : 16)
  for (const b of utf8) pushBits(b, 8)
  const maxBits = totalData * 8
  pushBits(0, Math.min(4, maxBits - bits.length))
  while (bits.length % 8 !== 0) bits.push(0)

  const dataBytes = new Uint8Array(totalData)
  for (let i = 0; i < bits.length / 8; i++) {
    let b = 0
    for (let j = 0; j < 8; j++) b = (b << 1) | bits[i * 8 + j]
    dataBytes[i] = b
  }
  for (let i = bits.length / 8, pad = 0; i < totalData; i++, pad ^= 1) {
    dataBytes[i] = pad === 0 ? 0xec : 0x11
  }

  // Split into blocks and compute Reed-Solomon EC
  const blocks: Uint8Array[] = []
  const ecBlocks: Uint8Array[] = []
  let offset = 0
  for (let i = 0; i < g1Blocks; i++) {
    const slice = dataBytes.subarray(offset, offset + g1Len)
    blocks.push(slice)
    ecBlocks.push(rsRemainder(slice, ecLen))
    offset += g1Len
  }
  for (let i = 0; i < g2Blocks; i++) {
    const slice = dataBytes.subarray(offset, offset + g2Len)
    blocks.push(slice)
    ecBlocks.push(rsRemainder(slice, ecLen))
    offset += g2Len
  }

  const finalBytes: number[] = []
  const maxBlockLen = Math.max(g1Len, g2Len)
  for (let i = 0; i < maxBlockLen; i++) {
    for (const blk of blocks) if (i < blk.length) finalBytes.push(blk[i])
  }
  for (let i = 0; i < ecLen; i++) {
    for (const ec of ecBlocks) finalBytes.push(ec[i])
  }

  const size = ver * 4 + 17
  const modules: boolean[][] = Array.from({ length: size }, () => Array<boolean>(size).fill(false))
  const isFunc: boolean[][] = Array.from({ length: size }, () => Array<boolean>(size).fill(false))

  const setFunc = (r: number, c: number, dark: boolean) => {
    if (r < 0 || r >= size || c < 0 || c >= size) return
    modules[r][c] = dark
    isFunc[r][c] = true
  }

  // Finder patterns + separators
  const drawFinder = (r0: number, c0: number) => {
    for (let dr = -1; dr <= 7; dr++) {
      for (let dc = -1; dc <= 7; dc++) {
        const inOuter = dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6
        const onBorder = dr === 0 || dr === 6 || dc === 0 || dc === 6
        const inCenter = dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4
        setFunc(r0 + dr, c0 + dc, inOuter && (onBorder || inCenter))
      }
    }
  }
  drawFinder(0, 0)
  drawFinder(0, size - 7)
  drawFinder(size - 7, 0)

  // Timing patterns
  for (let i = 8; i < size - 8; i++) {
    setFunc(6, i, i % 2 === 0)
    setFunc(i, 6, i % 2 === 0)
  }

  // Alignment patterns
  const align = ALIGNMENT[ver]
  for (let i = 0; i < align.length; i++) {
    for (let j = 0; j < align.length; j++) {
      if ((i === 0 && j === 0) || (i === 0 && j === align.length - 1) || (i === align.length - 1 && j === 0)) continue
      const r0 = align[i]
      const c0 = align[j]
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          setFunc(r0 + dr, c0 + dc, Math.max(Math.abs(dr), Math.abs(dc)) !== 1)
        }
      }
    }
  }

  // Reserve format info & dark module
  for (let i = 0; i <= 8; i++) {
    if (i !== 6) {
      setFunc(8, i, false)
      setFunc(i, 8, false)
    }
  }
  for (let i = 0; i < 8; i++) {
    setFunc(8, size - 1 - i, false)
    setFunc(size - 1 - i, 8, false)
  }
  setFunc(size - 8, 8, true)

  if (ver >= 7) {
    const vbits = versionBits(ver)
    for (let i = 0; i < 18; i++) {
      const bit = ((vbits >> i) & 1) === 1
      const a = size - 11 + (i % 3)
      const b = Math.floor(i / 3)
      setFunc(a, b, bit)
      setFunc(b, a, bit)
    }
  }

  // Place data bits zig-zag
  let bitIdx = 0
  const totalStreamBits = finalBytes.length * 8
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5
    for (let vert = 0; vert < size; vert++) {
      const upward = ((size - 1 - (right < 6 ? right + 1 : right)) & 2) === 0
      const r = upward ? size - 1 - vert : vert
      for (let j = 0; j < 2; j++) {
        const c = right - j
        if (isFunc[r][c]) continue
        const dark = bitIdx < totalStreamBits ? ((finalBytes[bitIdx >> 3] >> (7 - (bitIdx & 7))) & 1) === 1 : false
        modules[r][c] = dark
        bitIdx++
      }
    }
  }

  const maskFn = (mask: number, r: number, c: number) => {
    switch (mask) {
      case 0: return (r + c) % 2 === 0
      case 1: return r % 2 === 0
      case 2: return c % 3 === 0
      case 3: return (r + c) % 3 === 0
      case 4: return (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0
      case 5: return ((r * c) % 2) + ((r * c) % 3) === 0
      case 6: return (((r * c) % 2) + ((r * c) % 3)) % 2 === 0
      default: return (((r + c) % 2) + ((r * c) % 3)) % 2 === 0
    }
  }

  const applyFormat = (grid: boolean[][], mask: number) => {
    const fbits = formatBits(mask)
    for (let i = 0; i <= 5; i++) grid[8][i] = ((fbits >> (14 - i)) & 1) === 1
    grid[8][7] = ((fbits >> 8) & 1) === 1
    grid[8][8] = ((fbits >> 7) & 1) === 1
    grid[7][8] = ((fbits >> 6) & 1) === 1
    for (let i = 9; i < 15; i++) grid[14 - i][8] = ((fbits >> (14 - i)) & 1) === 1
    for (let i = 0; i < 8; i++) grid[8][size - 1 - i] = ((fbits >> i) & 1) === 1
    for (let i = 8; i < 15; i++) grid[size - 15 + i][8] = ((fbits >> i) & 1) === 1
    grid[size - 8][8] = true
  }

  let bestGrid = modules
  let bestScore = Infinity
  for (let m = 0; m < 8; m++) {
    const copy = modules.map((row, r) => row.map((v, c) => (isFunc[r][c] ? v : v !== maskFn(m, r, c))))
    applyFormat(copy, m)
    const sc = penaltyScore(copy)
    if (sc < bestScore) {
      bestScore = sc
      bestGrid = copy
    }
  }
  return bestGrid
}

/** Compact SVG path `d` string for all dark QR modules with 2-cell quiet zone. */
export function qrSvgPath(matrix: boolean[][], quiet = 2): { size: number; d: string } {
  const n = matrix.length
  const parts: string[] = []
  for (let r = 0; r < n; r++) {
    for (let c = 0; c < n; c++) {
      if (matrix[r][c]) parts.push(`M${c + quiet} ${r + quiet}h1v1h-1z`)
    }
  }
  return { size: n + quiet * 2, d: parts.join("") }
}
