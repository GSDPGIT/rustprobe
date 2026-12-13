/// <reference types="node" />
import assert from "node:assert/strict"
import { filterGuideSections, GUIDE_SECTIONS, renderGuideCode } from "./guideData.ts"

// 1. Every section has unique id and maps to a valid docs/guide/*.md file.
const ids = new Set(GUIDE_SECTIONS.map((s) => s.id))
assert.equal(ids.size, GUIDE_SECTIONS.length)
assert.ok(GUIDE_SECTIONS.length >= 8)
for (const s of GUIDE_SECTIONS) {
  assert.ok(s.githubFile.endsWith(".md"), `expected .md for ${s.id}`)
  assert.ok(s.blocks.length > 0, `expected blocks in ${s.id}`)
}

// 2. Template renderer substitutes both full site URL and bare host cleanly.
const rendered = renderGuideCode("{{HOST}} => {{SITE}}/api/push/tok", "https://tz.700006.xyz/")
assert.equal(rendered, "tz.700006.xyz => https://tz.700006.xyz/api/push/tok")

// 3. Search matches key hidden-feature terms accurately.
const routeHits = filterGuideSections("traceroute")
assert.ok(routeHits.some((s) => s.id === "probe-extra"))
assert.ok(routeHits.some((s) => s.id === "faq"))

const pushHits = filterGuideSections("push:12")
assert.ok(pushHits.some((s) => s.id === "network-monitors"))

const emptyHits = filterGuideSections("definitely-nonexistent-keyword-xyz")
assert.equal(emptyHits.length, 0)
assert.equal(filterGuideSections("   ").length, GUIDE_SECTIONS.length)

console.log("built-in admin guide structure, template rendering and search checks passed")
