"""Optional browser checks for demo-local.py --ui, always against the local fixture."""
import os
from pathlib import Path

FIXTURE_ANSWER = "これはローカルの動作確認用の固定応答です。"
UNSAVED = "受け取った返答をこのタブに保持しています。"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def check_ui(port):
    from playwright.sync_api import expect, sync_playwright

    origin = f"http://127.0.0.1:{port}"
    screenshots = os.getenv("KAMIMUSUHI_UI_SCREENSHOTS")
    if screenshots:
        Path(screenshots).mkdir(parents=True, exist_ok=True)

    def capture(page, name):
        if screenshots:
            page.screenshot(path=Path(screenshots) / (name + ".png"), animations="disabled")

    errors = []
    blocked = []
    with sync_playwright() as pw:
        browser = pw.chromium.launch(
            headless=True, channel=os.getenv("KAMIMUSUHI_BROWSER_CHANNEL") or None
        )
        try:
            for label, width, height in [("mobile", 390, 844), ("desktop", 1440, 900)]:
                context = browser.new_context(viewport={"width": width, "height": height},
                                              service_workers="block")
                context.set_default_timeout(15_000)
                context.on("weberror", lambda event: errors.append(str(event.error)[:100]))
                page = context.new_page()
                fault = None
                sent = []

                def route_request(route):
                    url = route.request.url
                    if not url.startswith(origin + "/"):
                        blocked.append(url.split(":", 1)[0])
                        route.abort()
                        return
                    if url == origin + "/v1/kamimusuhi/talk":
                        sent.append(route.request.post_data_json["subject"])
                        if fault == "intake":
                            route.fulfill(status=503, json={"error": "intake_unavailable",
                                                           "task_id": "tabc12x",
                                                           "detail": "operator-only fixture",
                                                           "dispatched": False})
                            return
                        if fault == "journal":
                            route.fulfill(json={"task_id": "demo-unsaved", "history_saved": False,
                                                "response": UNSAVED})
                            return
                    if fault == "journal" and url.endswith("/v1/kamimusuhi/history"):
                        route.fulfill(status=503, json={"error": "history_unavailable"})
                        return
                    if fault == "connection" and url == origin + "/status":
                        route.fulfill(status=503, json={"error": "unavailable"})
                        return
                    route.continue_()

                context.route("**/*", route_request)
                page.goto(origin + "/", wait_until="domcontentloaded")
                status = page.locator("#hStatusText")
                expect(status).to_have_text("応答確認済み", timeout=15_000)
                expect(status).to_be_visible()
                expect(page.locator("#hChatNotice")).to_be_empty()
                editor = page.locator("#hChatInput")
                expect(editor).to_be_visible()
                capture(page, label + "-start")
                if label == "mobile":
                    page.set_viewport_size({"width": 320, "height": 640})
                    expect(page.locator("#hThreadSwitcher")).to_be_visible()
                    require(page.evaluate("""() => {
                        const btns = ['hThreadSwitcher','hStatusPill','hToggleMioStageBtn','hToggleStatusBtn']
                            .map(id => document.getElementById(id).getBoundingClientRect());
                        return btns.every((r,i) => r.left >= 0 && r.right <= innerWidth &&
                            (!i || r.left >= btns[i-1].right));
                    }"""), "mobile controls overlap")
                    page.set_viewport_size({"width": width, "height": height})
                page.locator("#hStatusPill").click()
                expect(page.locator("#hStatusPanelBody")).to_contain_text("local-fixture")
                fault = "connection"
                page.locator("#hpRefresh").click()
                expect(status).to_have_text("接続エラー")
                fault = None
                page.locator("#hpRefresh").click()
                expect(status).to_have_text("応答確認済み")
                page.locator("#hCloseStatusPanel").click()

                # Japanese text exceeds the UTF-8 limit before 8192 characters.
                too_long = "あ" * 2731
                editor.fill(too_long)
                page.locator("#hChatSend").click()
                expect(page.locator("#hChatNotice")).to_contain_text("8,192")
                expect(editor).to_have_value(too_long)
                require(not sent, "oversize input was dispatched")

                # One real request to the resident's mock-backed dialogue endpoint.
                editor.fill("動作確認 " + label)
                page.locator("#hChatSend").click()
                expect(editor).to_have_value("", timeout=15_000)
                expect(page.locator("#hChatCol")).to_contain_text(FIXTURE_ANSWER)
                require(sent == ["local-user"], "wrong subject or repeated request")
                capture(page, label + "-reply")

                # Failures are injected only inside this browser context.
                fault = "intake"
                draft = "保存できなければ残す下書き"
                editor.fill(draft)
                editor.press("Control+Enter")
                expect(page.locator("#hChatNotice")).to_contain_text("実行していません")
                expect(page.locator("#hChatNotice")).to_contain_text("tabc12x")
                expect(page.locator("body")).not_to_contain_text("operator-only fixture")
                expect(editor).to_be_enabled()
                expect(editor).to_have_value(draft)
                fault = "journal"
                page.locator("#hChatSend").click()
                expect(editor).to_have_value("")
                expect(page.locator("#hChatCol")).to_contain_text(UNSAVED)
                expect(page.locator(".h-receipt").last).to_contain_text("履歴未保存")
                expect(page.locator("#hChatNotice")).to_contain_text("履歴を更新できません")
                require(sent == ["local-user"] * 3, "unexpected automatic retry")
                capture(page, label + "-warning")
                # Stub the Clipboard API, never read or change the OS clipboard.
                page.evaluate("""() => Object.defineProperty(navigator, "clipboard", {
                    configurable:true, value:{writeText:async t => {window.lastCopy = t;}}
                })""")
                page.locator("[data-hcopy]").last.click()
                require(page.evaluate("window.lastCopy") == UNSAVED, "wrong reply copied")
                page.evaluate('() => Object.defineProperty(navigator, "clipboard", {value:null})')
                page.locator("[data-hcopy]").last.click()
                expect(page.locator("#mToast")).to_contain_text("手動でコピー")
                fault = None
                editor.fill("この会話だけの下書き")
                # A second tab can select a different conversation.
                second = context.new_page()
                second.goto(origin + "/", wait_until="domcontentloaded")
                second.locator("#hThreadSwitcher").click()
                second.locator('[data-sw-subj="reader"]').click()
                expect(second.locator("#hChatCol")).to_contain_text("薄明色")
                capture(second, label + "-reader")
                expect(editor).to_have_value("この会話だけの下書き")
                expect(page.locator("#hChatCol")).to_contain_text(UNSAVED)
                second.close()
                page.locator("#hThreadSwitcher").click()
                page.locator('[data-sw-subj="reader"]').click()
                expect(page.locator("#hChatCol")).to_contain_text("薄明色")
                expect(page.locator("#hChatCol")).not_to_contain_text(UNSAVED)
                expect(editor).to_have_value("")
                page.locator("#hBackMainBtn").click()
                expect(editor).to_have_value("この会話だけの下書き")
                expect(page.locator("#hChatCol")).to_contain_text(UNSAVED)
                require(page.evaluate("document.body.scrollWidth <= innerWidth"),
                        "horizontal page overflow")
                page.goto(origin + "/admin", wait_until="domcontentloaded")
                expect(page.locator("#connText")).to_have_text("connected", timeout=15_000)
                expect(page.locator("#memorySummary")).to_contain_text("activation")
                expect(page.locator("#thoughts")).not_to_contain_text(UNSAVED)
                context.close()
                require(not errors, f"browser errors: {errors[:2]}")
                require(not blocked, "the UI attempted an external request")
                print(f"PASS  {label} UI, reconnect, draft, unsaved reply, subjects and admin",
                      flush=True)
        finally:
            browser.close()
