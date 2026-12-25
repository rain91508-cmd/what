"""Shared harness for WHAT plan area checks (P0+)."""
import os
import time, sys
import atexit
from playwright.sync_api import sync_playwright
from urllib.parse import urlsplit

URL = os.environ.get("WHAT_URL", "http://127.0.0.1:18081/").rstrip("/") + "/"
OUT = os.path.dirname(os.path.abspath(__file__))

def configured_url(default):
    return os.environ.get("WHAT_URL", default).rstrip("/") + "/"

class Checker:
    def __init__(self, name):
        self.name = name
        self.res = open(f"{OUT}/{name}.txt", "w")
        self.log = open(f"{OUT}/{name}-console.log", "w", buffering=1)
        self.results = []
    def say(self, *a):
        s = " ".join(str(x) for x in a); print(s); self.res.write(s + "\n"); self.res.flush()
    def report(self, tag, ok, detail=""):
        self.results.append((tag, ok))
        self.say(f"[{'PASS' if ok else 'FAIL'}] {tag} {detail if not ok else ''}")
    def summary(self):
        p = sum(1 for _, ok in self.results if ok)
        self.say(f"SUMMARY {self.name}: {p}/{len(self.results)} passed")
        self.res.flush()
        self.log.flush()
        if not self.results or p != len(self.results):
            raise SystemExit(1)
        return p, len(self.results)

def start_browser(ck):
    pw = sync_playwright().start()
    b = pw.chromium.launch(headless=True, args=["--headless=new", "--disable-gpu"])
    def cleanup():
        try:
            b.close()
        except Exception:
            pass
        try:
            pw.stop()
        except Exception:
            pass
    atexit.register(cleanup)
    pg = b.new_page(viewport={"width": 1600, "height": 950})
    pg.on("console", lambda m: ck.log.write(f"[{m.type}] {m.text}\n"))
    pg.on("pageerror", lambda e: ck.log.write(f"[pageerror] {e}\n"))
    return pw, b, pg

def connect(pg, port="18081"):
    parsed_url = urlsplit(URL)
    url_port = parsed_url.port or {"http": 80, "https": 443}.get(parsed_url.scheme)
    port = str(port)
    configured_port = os.environ.get("WHAT_API_PORT")
    if configured_port and port in {"18080", "18081", "18090", "18099"}:
        port = configured_port
    elif "WHAT_URL" in os.environ and port in {"18080", "18081", "18090", "18099"} and url_port:
        port = str(url_port)
    pg.goto(URL, wait_until="networkidle", timeout=60000)
    time.sleep(2)
    for el in pg.query_selector_all("button"):
        if (el.get_attribute("title") or "") == "Connect to Server":
            el.click(); break
    time.sleep(1.5)
    try:
        pg.wait_for_selector(".dialog", timeout=10000)
    except Exception:
        pass
    dialog = pg.query_selector(".dialog")
    if dialog:
        for el in dialog.query_selector_all("input"):
            if el.is_visible() and el.get_attribute("type") == "number":
                el.fill(port)
                break
        for el in dialog.query_selector_all("button"):
            if (el.inner_text() or "").strip() == "Connect":
                el.click(); break
    time.sleep(4)

def load_kdb(pg, name, timeout_s=150):
    pg.get_by_text(name, exact=True).first.click(); time.sleep(1)
    for el in pg.query_selector_all("button"):
        if (el.inner_text() or "").strip() == "Download & Load":
            el.click(); break
    for i in range(timeout_s // 3):
        time.sleep(3)
        if "KDB parsed successfully" in pg.inner_text("body"): return True
    return False

def load_wave(pg, name, timeout_s=60):
    w = pg.get_by_text(name, exact=True)
    if w.count():
        w.last.click(); time.sleep(1)
        for el in pg.query_selector_all("button"):
            if (el.inner_text() or "").strip() == "OK":
                el.click(); break
    for i in range(timeout_s // 2):
        time.sleep(2)
        if f'Waveform "{name}" loaded' in pg.inner_text("body"): return True
    return False

def body_text(pg):
    return pg.inner_text("body")

def click_toolbar(pg, title):
    el = pg.query_selector(f'.tool-bar-button[title="{title}"]')
    if el:
        el.click(); return True
    return False

def click_button(pg, label):
    for el in pg.query_selector_all("button"):
        if (el.inner_text() or "").strip() == label:
            el.click(); return True
    return False

def select_module(pg, text):
    box = pg.evaluate("""(tx) => {
      const els = [...document.querySelectorAll('span,div')].filter(e => e.children.length === 0 && (e.innerText||'').trim() === tx && e.getBoundingClientRect().left < 300);
      if (!els.length) return null;
      const r = els[0].getBoundingClientRect();
      return {x: r.left + 8, y: r.top + 5};
    }""", text)
    if box:
        pg.mouse.click(box["x"], box["y"]); time.sleep(2.5)
    return bool(box)

def click_toolbar_matching(pg, *words):
    """Click a visible toolbar button whose title contains every word."""
    wanted = tuple(word.casefold() for word in words)
    for button in pg.locator(".tool-bar-button").all():
        title = button.get_attribute("title") or ""
        if button.is_visible() and all(word in title.casefold() for word in wanted):
            button.click()
            return title
    return None

def signal_row(pg, name):
    """Return a visible SignalPanel row by its displayed name, not global ID."""
    global_id = pg.evaluate("""(wanted) => {
      for (const row of document.querySelectorAll('[data-signal-global-id]')) {
        const rect = row.getBoundingClientRect();
        if (!rect.width || !rect.height) continue;
        const first = (row.innerText || '').split('\\n')[0].trim().replace(/^[▶▼]\\s*/, '');
        if (first === wanted || first.startsWith(wanted + ' ') || first.startsWith(wanted + '[')) {
          return row.getAttribute('data-signal-global-id');
        }
      }
      return null;
    }""", name)
    return pg.locator(f'[data-signal-global-id="{global_id}"]').first if global_id else None

def signal_row_target(row):
    """Return the interactive SignalPanel row body, or None if it is absent."""
    if row is None:
        return None
    target = row.locator("div[title]").first
    return target if target.count() else None
