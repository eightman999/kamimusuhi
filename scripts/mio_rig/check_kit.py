"""Exercise the extracted offline distribution without any resident or API process."""
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import ZipFile
import argparse
import hashlib

from playwright.sync_api import sync_playwright

from artwork import WORK, QA


def check_guide(browser, kit):
    context = browser.new_context(viewport=dict(width=1440, height=920))
    context.set_offline(True)
    page = context.new_page()
    errors = []
    page.on("pageerror", lambda exc: errors.append(str(exc)))
    page.goto((kit / "index.html").as_uri())
    assert page.evaluate("Array.from(document.images).every(i=>i.complete && i.naturalWidth>0)")
    page.wait_for_function("document.querySelector('video').readyState>=1")
    assert page.evaluate("document.querySelector('video').duration") == 24
    for w, h in [(1440, 920), (1024, 830), (768, 1024), (600, 910), (390, 844), (320, 720)]:
        page.set_viewport_size(dict(width=w, height=h))
        page.wait_for_timeout(100)
        assert page.evaluate("document.documentElement.scrollWidth<=innerWidth"), w
        page.screenshot(path=QA/f"guide-{w}.png", full_page=True)
    assert page.locator('a[href="output/Mio-wardrobe.mp4"]').count()>=1
    print("PASS local guide, images/video, 6 widths", flush=True)
    page.set_viewport_size(dict(width=1280, height=870))
    page.locator(".samples a").nth(1).click()
    page.wait_for_selector('[data-key="armL"][data-val="heart"][aria-pressed="true"]')
    assert page.locator('[data-key="armR"][data-val="heart"]').get_attribute("aria-pressed") == "true"
    page.goto((kit/"index.html").as_uri())
    page.locator(".buttons a").first.click()
    page.wait_for_function("window.Mio && document.getElementById('loader').hidden && Mio.data.parts.length===1191")
    page.locator('[data-tab="layers"]').click()
    page.locator("#library").click()
    page.wait_for_selector(".library-tile")
    page.goto((kit/"output/Mio-live.html").as_uri())
    page.wait_for_function("""() => {
        const c=document.getElementById('mio'), ctx=c.getContext('2d');
        return ctx.getImageData(1,1,1,1).data[3]===0 &&
               ctx.getImageData(c.width*.5,c.height*.14,1,1).data[3]>200;
    }""")
    page.goto((kit/"index.html").as_uri())
    page.locator("summary",has_text="オフショルダーの袖").click()
    page.locator('a[href="output/Mio.html#try=21_Torso_Off-Shoulder"]').click()
    page.wait_for_selector('[data-key="outfits"][data-val="off"][aria-pressed="true"]')
    page.goto((kit/"output/Mio-off.html").as_uri())
    page.wait_for_function("""() => {
        const c=document.getElementById('mio');
        return window.Mio && Mio.data.parts.filter(p=>p.group==='sleeveFront').length===2 &&
            c.getContext('2d').getImageData(c.width*.5,c.height*.18,1,1).data[3]>200;
    }""")
    page.goto((kit/"source/index.html").as_uri())
    assert page.locator("figure").count()==135
    page.locator("nav button", has_text="ポーズ").click()
    assert page.locator("figure:visible").count()==16
    assert not errors,errors
    context.close()
    print("PASS guide -> linked pose, editor, library, live alpha, off look, catalogue", flush=True)


def run(root):
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome",headless=True)
        try:
            check_guide(browser, root)
        finally:
            browser.close()


if __name__ == "__main__":
    arg = argparse.ArgumentParser(description=__doc__)
    arg.add_argument("--guide-only", action="store_true")
    if arg.parse_args().guide_only:
        run(WORK)
    else:
        with TemporaryDirectory(dir=WORK) as temp:
            kit = Path(temp)/"Mio"
            with ZipFile(WORK/"Mio-Rig.zip") as archive:
                for entry in archive.namelist():
                    if not entry.startswith("Mio/") or ".." in Path(entry).parts:
                        raise ValueError(entry)
                archive.extractall(temp)
            lines=(kit/"SHA256SUMS").read_text().splitlines()
            for row in lines:
                expected, name = row.split("  ", 1)
                with (kit/name).open("rb") as f:
                    assert hashlib.file_digest(f,"sha256").hexdigest() == expected, name
            print("PASS unpacked",len(lines),"SHA-256 entries",flush=True)
            run(kit)
