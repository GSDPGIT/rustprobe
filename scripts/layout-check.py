"""Check built dashboard layouts with only the browser-local preview backend."""
import json
import os
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "web-theme/dist"
ORIGIN = "https://dashboard.invalid"
PREVIEW = (ROOT / "preview/hub.js").read_text(encoding="utf8")
CONFIG = json.loads((ROOT / "web-theme/theme.json").read_bytes())["config"]
LAYOUTS = [item["value"] for item in next(field["options"] for field in CONFIG if field.get("key") == "layout")]
ASSETS = {"/" + path.relative_to(DIST).as_posix(): path.read_bytes()
          for path in DIST.rglob("*") if path.is_file()}
MIME = {".js": "text/javascript", ".css": "text/css", ".html": "text/html; charset=utf-8",
        ".svg": "image/svg+xml", ".png": "image/png", ".woff2": "font/woff2"}


def fixture(browser, count, errors, fallback=False):
    context = browser.new_context(offline=True, service_workers="block", locale="zh-CN",
                                  reduced_motion="reduce", viewport={"width": 1440, "height": 900})

    def serve(route):
        url = urlsplit(route.request.url)
        key = url.path if url.path != "/" else "/index.html"
        if url.netloc == "dashboard.invalid" and key in ASSETS:
            return route.fulfill(body=ASSETS[key], content_type=MIME.get(Path(key).suffix, "application/octet-stream"))
        if url.netloc == "dashboard.invalid" and key == "/manifest.webmanifest":
            return route.fulfill(json={"name": "RustProbe"})
        errors.append("unexpected request " + key)
        route.abort()

    context.route("**/*", serve)
    marker = "const FLEET = Array.from({ length: 30 }"
    assert PREVIEW.count(marker) == 1
    seed = PREVIEW.replace(marker, marker.replace("30", str(count)))
    if fallback:
        seed = "delete window.IntersectionObserver;\n" + seed
    context.add_init_script(script=seed)
    page = context.new_page()
    page.set_default_timeout(10000)
    page.on("pageerror", lambda error: errors.append(str(error)))
    return page


def check_sizes(page):
    for width, height in [(390, 844), (768, 1024), (1440, 900)]:
        page.set_viewport_size({"width": width, "height": height})
        for mode in ("light", "dark"):
            for layout in LAYOUTS:
                page.goto(f"{ORIGIN}/?layout={layout}&mode={mode}")
                page.wait_for_function("""([id, dark]) =>
                    document.documentElement.classList.contains("dark") === dark &&
                    document.querySelectorAll('article[data-skin-fx="' + id + '"]').length === 5""",
                    arg=[layout, mode == "dark"])
                issues = page.evaluate("""async () => {
                  await document.fonts.ready
                  await new Promise(requestAnimationFrame)
                  const cards = [...document.querySelectorAll('article[data-skin-fx]')]
                  return [
                    document.documentElement.scrollWidth > innerWidth,
                    cards.some(c => c.offsetWidth < 100 || c.offsetHeight < 50),
                    [...document.images].some(i => i.complete && !i.naturalWidth)
                  ]
                }""")
                assert not any(issues), (width, mode, layout, issues)
            print(width, mode, len(LAYOUTS), "layouts OK", flush=True)


def check_window(page, count):
    page.goto(ORIGIN + "/?layout=s317&mode=light")
    page.wait_for_function("n => document.querySelectorAll('[data-node-slot]').length === n", arg=count)
    page.wait_for_function("document.querySelector('[data-node-slot] article') !== null")
    sample = page.evaluate("""async () => {
        await document.fonts.ready
        for (let i=0; i<6; i++) await new Promise(requestAnimationFrame)
        return {elements:document.querySelectorAll('*').length,
                mounted:document.querySelectorAll('article[data-skin-fx]').length}
    }""")
    assert 0 < sample["mounted"] < 36 and sample["elements"] < 12000, sample
    print(count, "nodes:", sample, flush=True)
    last = page.locator(f'[data-node-slot="{count}"]')
    assert last.locator("article").count() == 0
    name = last.inner_text()
    last.evaluate("e => e.scrollIntoView({block:'center'})")
    last.locator("article").wait_for()
    assert name in last.inner_text()
    page.evaluate("window.scrollTo(0, 0)")
    page.wait_for_function("id => !document.querySelector('[data-node-slot=\"'+id+'\"] article')", arg=count)
    last.focus()
    page.wait_for_function("document.activeElement.matches('article[data-skin-fx]')")
    page.keyboard.press("Enter")
    page.wait_for_function("id => location.pathname === '/node/' + id", arg=count)
    page.go_back()
    page.wait_for_function("location.pathname === '/'")
    search = page.locator('main input[type="text"]').first
    search.fill(name)
    last.locator("article").wait_for()
    assert page.locator("[data-node-slot]").count() == 1
    search.press("Escape")
    page.wait_for_function("n => document.querySelectorAll('[data-node-slot]').length === n", arg=count)
    page.locator(".rp-chooser").click()
    page.locator('[data-spacing="compact"]').click()
    page.keyboard.press("Escape")
    page.reload()
    page.locator('[data-density="compact"]').first.wait_for()
    page.locator(".rp-chooser").click()
    page.locator('[data-spacing="comfortable"]').click()
    page.locator('[data-density="comfortable"]').first.wait_for()
    page.locator(".rp-reset").click()
    page.locator('[data-density="standard"]').first.wait_for()
    page.keyboard.press("Escape")
    page.keyboard.press("Control+f")
    page.wait_for_function("n => document.querySelectorAll('[data-skin-fx]').length === n", arg=count)
    page.keyboard.press("Escape")
    page.wait_for_function("document.querySelectorAll('[data-skin-fx]').length < 36")
    page.evaluate("window.dispatchEvent(new Event('beforeprint'))")
    page.wait_for_function("n => document.querySelectorAll('[data-skin-fx]').length === n", arg=count)
    page.evaluate("window.dispatchEvent(new Event('afterprint'))")
    page.wait_for_function("document.querySelectorAll('[data-skin-fx]').length < 36")
    if count == 500:
        page.goto(ORIGIN + "/?layout=s256")
        middle = page.locator('[data-node-slot="251"]')
        middle.evaluate("e => e.scrollIntoView({block: 'center'})")
        middle.locator('article[data-skin-fx="s256"]').wait_for()
        page.wait_for_function("""() => document.querySelectorAll('[data-skin-fx]').length < 36 &&
            [...document.querySelectorAll('[data-node-slot]')].every(e => {
                const box = e.getBoundingClientRect()
                return box.bottom <= 0 || box.top >= innerHeight || e.querySelector('article')
            })""")


def check_lists(browser, errors):
    page = fixture(browser, 500, errors)
    page.set_viewport_size({"width": 390, "height": 844})
    page.goto(ORIGIN + "/?lang=zh-CN")
    for label in ["紧凑", "表格"]:
        page.locator(f'header [title="{label}"]').click()
        table = label == "表格"
        item = 'tr' if table else 'div[role="button"]'
        page.wait_for_function("tag => document.querySelectorAll(tag + '[data-node-slot]').length === 500", arg=item)
        if table:
            header = page.get_by_role("columnheader", name="CPU")
            header.get_by_role("button").press("Enter")
            page.wait_for_function("document.querySelector('th[aria-sort=descending]')?.textContent.includes('CPU')")
            header.get_by_role("button").press("Space")
            page.wait_for_function("document.querySelector('th[aria-sort=ascending]')?.textContent.includes('CPU')")
            page.get_by_role("columnheader", name="节点").get_by_role("button").press("Enter")
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), label
        search = page.locator('main input[type="text"]').first
        search.fill("rustprobe-no-such-node-in-preview")
        page.get_by_text("没有匹配当前筛选条件的节点。", exact=False).wait_for()
        assert page.locator("[data-node-slot]").count() == 0
        page.get_by_role("button", name="重置筛选").press("Enter")
        page.wait_for_function("document.querySelectorAll('[data-node-slot]').length === 500")
        assert search.input_value() == ""
        print(label, "filter, reset, narrow layout OK", flush=True)
        row = page.locator('[data-node-slot="219"]')
        row.focus()
        page.wait_for_function("document.activeElement.matches('[data-node-slot=\"219\"]') && document.activeElement.innerText.length > 0")
        page.evaluate("window.scrollTo(0, 0)")
        page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))")
        assert row.evaluate("e => e === document.activeElement && e.innerText.length > 0"), label
        page.keyboard.press("Space")
        if table:
            page.get_by_role("button", name="进入完整详情", exact=False).press("Enter")
        page.wait_for_function("location.pathname === '/node/219'")
        page.go_back()
        page.wait_for_function("location.pathname === '/' && document.activeElement.matches('[data-node-slot=\"219\"]')")
        print(label, "offscreen keyboard and history focus OK", flush=True)
    page.context.close()
    page = fixture(browser, 0, errors)
    page.set_viewport_size({"width": 320, "height": 740})
    page.goto(ORIGIN + "/?lang=zh-CN")
    page.get_by_text("暂无监控节点，请前往管理后台添加服务器。", exact=False).wait_for()
    assert page.locator("[data-node-slot]").count() == 0
    assert page.get_by_role("button", name="重置筛选").count() == 0
    print("empty fleet OK", flush=True)
    page.context.close()


def main():
    errors = []
    assert "/index.html" in ASSETS and len(set(LAYOUTS)) == len(LAYOUTS) >= 19
    with sync_playwright() as engine:
        browser = engine.chromium.launch(executable_path=os.getenv("RP_CHROMIUM"), headless=True)
        for count in (100, 500):
            page = fixture(browser, count, errors)
            check_window(page, count)
            page.context.close()
        page = fixture(browser, 40, errors, fallback=True)
        page.goto(ORIGIN + "/")
        page.wait_for_function("document.querySelectorAll('[data-skin-fx]').length === 40")
        page.context.close()
        check_lists(browser, errors)
        check_sizes(fixture(browser, 5, errors))
        browser.close()
    assert not errors, errors[:5]
    print("dashboard layout and navigation checks passed")


if __name__ == "__main__":
    main()
