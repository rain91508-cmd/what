"""Toolbar checks (2026-12-05): (1) the 'Open Cached KDB' button is
gone from the toolbar while the File-menu entry still opens the
Cached KDB dialog; (2) every toolbar button carries the redesigned
SVG icon set (no emoji glyphs)."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")

ck = harness2.Checker("toolbar-reg")
pw, b, pg = harness2.start_browser(ck)
try:
    pg.goto(harness2.URL)
    pg.wait_for_selector(".tool-bar", timeout=30000)
    pg.wait_for_timeout(1500)

    info = pg.evaluate("""() => {
      const btns = [...document.querySelectorAll('.tool-bar-button')];
      return {
        count: btns.length,
        titles: btns.map(x => x.getAttribute('title') || ''),
        withSvg: btns.filter(x => x.querySelector('svg')).length,
        textOnly: btns.filter(x => !x.querySelector('svg')).map(x => (x.innerText || '').trim()),
      };
    }""")
    ck.say("toolbar:", info)
    ck.report("toolbar-no-cached-button",
              not any("Cached" in t for t in info["titles"]),
              f"titles={info['titles']}")
    ck.report("toolbar-icons-are-svg",
              info["count"] >= 14 and info["withSvg"] == info["count"],
              f"buttons={info['count']} withSvg={info['withSvg']} textOnly={info['textOnly']}")

    def menu_click(text):
        return pg.evaluate("""(text) => {
          const els = [...document.querySelectorAll('*')]
            .filter(e => e.children.length === 0
              && (e.innerText || '').trim() === text);
          if (!els.length) return false;
          els[0].click();
          return true;
        }""", text)

    ok_menu = menu_click("File")
    pg.wait_for_timeout(600)
    ok_item = menu_click("Open Cached KDB...")
    pg.wait_for_timeout(1200)
    dlg = pg.evaluate("() => !!document.querySelector('.dialog-overlay .dialog')")
    ck.say("menu:", ok_menu, ok_item, "dialog:", dlg)
    ck.report("toolbar-cached-still-in-file-menu", bool(ok_item and dlg),
              f"item={ok_item} dialog={dlg}")
    if dlg:
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.dialog button')]
            .find(x => /cancel|close/i.test(x.innerText || ''));
          if (b) b.click();
        }""")
        pg.wait_for_timeout(500)
finally:
    try:
        b.close(); pw.stop()
    except Exception:
        pass
ck.summary()
