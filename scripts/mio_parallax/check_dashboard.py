"""Offline browser smoke. All requests are fulfilled locally, including API fixtures."""

from pathlib import Path
from urllib.parse import urlparse

from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[2]
DASHBOARD = ROOT / "deploy/resident/dashboard"
QA = ROOT / "artifacts/mio-parallax/qa"
VIDEO = "document.getElementById('hMioIdleVideo')"
PLAYING = f"document.getElementById('hMioStage').classList.contains('in-scene') && !{VIDEO}.paused"
PAUSED = f"!document.getElementById('hMioStage').classList.contains('in-scene') && {VIDEO}.paused"


def check(browser, mobile=False, reduced=False, broken=False):
    size = (390, 812) if mobile else (1440, 860)
    page = browser.new_page(viewport=dict(zip(("width", "height"), size)),
                            reduced_motion="reduce" if reduced else "no-preference")
    page.set_default_timeout(7000)
    errors = []
    page.on("pageerror", lambda exc: errors.append(str(exc)))
    assets = []

    def serve(route):
        path = urlparse(route.request.url).path
        if path == "/":
            route.fulfill(path=DASHBOARD / "index.html")
        elif path.startswith("/assets/mio/"):
            assets.append(path)
            route.fulfill(path=DASHBOARD / "assets/mio" / Path(path).name)
        elif path.startswith("/assets/mio-"):
            assets.append(path)
            if path.endswith(".mp4") and broken:
                route.fulfill(status=404, body="")
            else:
                route.fulfill(path=DASHBOARD / "assets" / Path(path).name)
        else:
            route.fulfill(json={})

    page.route("**/*", serve)
    page.goto("http://127.0.0.1/")
    stage = page.locator("#hMioStage")
    button = page.locator("#hMioIdleBtn")
    page.wait_for_function("mioRig.atlasReady")
    if mobile:
        page.wait_for_function(PAUSED)
        assert "/assets/mio-parallax.mp4" not in assets
        page.locator("#hToggleMioStageBtn").click()
    page.wait_for_function("document.getElementById('hMioStage').classList.contains('live-art')")
    assert button.get_attribute("aria-pressed") == "false"
    assert "/assets/mio-parallax.mp4" not in assets
    button.click()
    if broken:
        page.wait_for_function("document.getElementById('hMioIdleBtn').disabled")
        page.wait_for_function(PAUSED)
        assert page.locator("#hMioPuppetCanvas").is_visible()
    else:
        page.wait_for_function(f"{PLAYING} && {VIDEO}.currentTime > .35")
        assert page.evaluate(f"{VIDEO}.videoWidth === 1200 && {VIDEO}.videoHeight === 1600")
        label = "phone" if mobile else "desktop"
        stage.screenshot(path=QA / f"{label}.png")
        if not mobile:
            page.evaluate(f"{VIDEO}.currentTime = 7.8")
            page.wait_for_function(f"{PLAYING} && {VIDEO}.currentTime < 1")
            page.locator("#hMioHitHead").click()
            page.wait_for_function(PAUSED)
            page.wait_for_function(PLAYING)
            for selector, reset in [
                ("[data-mio-mode=wink]", "[data-mio-mode=auto]"),
                ("[data-mio-gesture=wave]", "[data-mio-gesture=auto]"),
                ("#hMioBonesBtn", "#hMioBonesBtn"),
                ("#hMioExplodeBtn", "#hMioExplodeBtn"),

            ]:
                page.locator(selector).click()
                page.wait_for_function(PAUSED)
                page.locator(reset).click()
                page.wait_for_function(PLAYING)
            page.locator("#hMioClassicBtn").click()
            page.locator("#hMioLayersBtn").click()
            page.wait_for_function(PAUSED)
            page.locator("#hMioLayersBtn").click()
            page.wait_for_function(PLAYING)
            wardrobe = page.locator("#hMioWardrobeBtn")
            wardrobe.click()
            page.locator("[data-val=gothic]").click()
            wardrobe.click()
            page.wait_for_function(PAUSED)
            page.wait_for_function("performance.now() > mioRig.speakUntil && performance.now() > mioRig.tempGestureUntil")
            assert page.evaluate(PAUSED)
            stage.screenshot(path=QA / "wardrobe.png")
            wardrobe.click()
            page.locator("#hMioWardrobeReset").click()
            wardrobe.click()
            page.wait_for_function(PLAYING)
        button.click()
        page.wait_for_function(PAUSED)
        page.reload()
        page.wait_for_function("mioRig.atlasReady")
        assert button.get_attribute("aria-pressed") == "false"
        button.click()
        page.wait_for_function(PLAYING)
        page.locator("#hCloseMioStage").click()
        page.wait_for_function(PAUSED)
    assert not errors, errors
    page.close()
    print(f"PASS mobile={mobile} reduced={reduced} broken={broken}", flush=True)


if __name__ == "__main__":
    QA.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        chrome = pw.chromium.launch(channel="chrome", headless=True)
        try:
            check(chrome)
            check(chrome, mobile=True, reduced=True)
            check(chrome, broken=True)
        finally:
            chrome.close()
