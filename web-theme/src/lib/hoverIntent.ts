export const HOVER_OPEN_DELAY_MS = 240
export const HOVER_BRIDGE_GRACE_MS = 180

export type CardRectSnapshot = {
  top: number
  bottom: number
  left: number
  right: number
  width: number
  height: number
}

export type HoverPopoverPlacement = "below" | "above"

export type HoverPopoverLayout = {
  placement: HoverPopoverPlacement
  left: number
  width: number
  top?: number
  bottom?: number
  maxHeight: number
  bridgeLeft: number
  bridgeWidth: number
  bridgeHeight: number
}

export function snapshotRect(rect: DOMRect | CardRectSnapshot): CardRectSnapshot {
  return {
    top: rect.top,
    bottom: rect.bottom,
    left: rect.left,
    right: rect.right,
    width: rect.width,
    height: rect.height,
  }
}

/**
 * Places HoverPanorama directly adjacent to the hovered card so moving from card -> popup
 * never crosses other server cards. Falls back to cursor-relative anchoring on short screens
 * so the popup opens beside (never directly on top of) the pointer.
 */
export function computeHoverPopoverLayout(
  cardRect: CardRectSnapshot,
  pointerY: number,
  viewportW: number,
  viewportH: number,
  needsHistory: boolean,
): HoverPopoverLayout {
  const edgeX = 16
  const headerClear = 60
  const edgeBottom = 14
  const gap = 8
  const minComfortH = 340
  const maxPopH = 620

  const width = Math.max(280, Math.min(needsHistory ? 920 : 760, viewportW - edgeX * 2))
  const idealLeft = cardRect.left + cardRect.width / 2 - width / 2
  const left = Math.max(edgeX, Math.min(viewportW - width - edgeX, Math.round(idealLeft)))

  // Invisible hover bridge strictly spans the hovered card's X range so it never overlaps sibling cards.
  const bridgeLeft = Math.max(0, Math.round(cardRect.left - left))
  const bridgeRight = Math.min(width, Math.round(cardRect.right - left))
  const bridgeWidth = Math.max(0, bridgeRight - bridgeLeft)

  const spaceBelow = viewportH - cardRect.bottom - gap - edgeBottom
  const spaceAbove = cardRect.top - gap - headerClear

  if (spaceBelow >= minComfortH && (spaceBelow >= spaceAbove || spaceBelow >= 420)) {
    const top = Math.max(headerClear, Math.round(cardRect.bottom + gap))
    return {
      placement: "below",
      left,
      width,
      top,
      maxHeight: Math.min(maxPopH, Math.max(220, viewportH - top - edgeBottom)),
      bridgeLeft,
      bridgeWidth,
      bridgeHeight: gap + 4,
    }
  }

  if (spaceAbove >= minComfortH) {
    const bottom = Math.max(edgeBottom, Math.round(viewportH - cardRect.top + gap))
    return {
      placement: "above",
      left,
      width,
      bottom,
      maxHeight: Math.min(maxPopH, Math.max(220, viewportH - bottom - headerClear)),
      bridgeLeft,
      bridgeWidth,
      bridgeHeight: gap + 4,
    }
  }

  const clampedPointerY = Math.max(headerClear, Math.min(viewportH - edgeBottom, pointerY))
  const belowCursor = viewportH - clampedPointerY - 14 - edgeBottom
  const aboveCursor = clampedPointerY - 14 - headerClear

  if (belowCursor >= aboveCursor) {
    const top = Math.max(headerClear, Math.min(viewportH - 320 - edgeBottom, Math.round(clampedPointerY + 14)))
    return {
      placement: "below",
      left,
      width,
      top,
      maxHeight: Math.min(maxPopH, Math.max(240, viewportH - top - edgeBottom)),
      bridgeLeft,
      bridgeWidth,
      bridgeHeight: 12,
    }
  }

  const bottom = Math.max(
    edgeBottom,
    Math.min(viewportH - 320 - headerClear, Math.round(viewportH - clampedPointerY + 14)),
  )
  return {
    placement: "above",
    left,
    width,
    bottom,
    maxHeight: Math.min(maxPopH, Math.max(240, viewportH - bottom - headerClear)),
    bridgeLeft,
    bridgeWidth,
    bridgeHeight: 12,
  }
}

/**
 * Returns true ONLY when the pointer exits the active card on the side facing its open popover
 * within the popover's horizontal span; leaving sideways or to empty space closes immediately (0ms).
 */
export function isHeadingTowardPopover(
  cardRect: CardRectSnapshot,
  popoverRect: { top: number; bottom: number; left: number; right: number },
  placement: HoverPopoverPlacement,
  clientX: number,
  clientY: number,
): boolean {
  const minX = Math.max(popoverRect.left, cardRect.left) - 8
  const maxX = Math.min(popoverRect.right, cardRect.right) + 8
  const withinX = clientX >= minX && clientX <= maxX
  if (!withinX) return false
  if (placement === "below") {
    const edgeY = Math.min(cardRect.bottom, popoverRect.top)
    return clientY >= edgeY - 18 && clientY <= popoverRect.bottom + 12
  }
  const edgeY = Math.max(cardRect.top, popoverRect.bottom)
  return clientY <= edgeY + 18 && clientY >= popoverRect.top - 12
}
