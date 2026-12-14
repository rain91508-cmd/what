"""Shared harness for WHAT plan area checks (P0+)."""
import os
import time, sys
from playwright.sync_api import sync_playwright

URL = "http://127.0.0.1:18081/"
OUT = os.path.dirname(os.path.abspath(__file__))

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
        return p, len(self.results)

def start_browser(ck):
    pw = sync_playwright().start()
    b = pw.chromium.launch()
    pg = b.new_page(viewport={"width": 1600, "height": 950})
    pg.on("console", lambda m: ck.log.write(f"[{m.type}] {m.text}\n"))
    pg.on("pageerror", lambda e: ck.log.write(f"[pageerror] {e}\n"))
    return pw, b, pg

def connect(pg, port="18081"):
    pg.goto(URL, wait_until="networkidle", timeout=60000)
    time.sleep(2)
    for el in pg.query_selector_all("button"):
        if (el.get_attribute("title") or "") == "Connect to Server":
            el.click(); break
    time.sleep(1.5)
    for el in pg.query_selector_all("input"):
        if el.is_visible() and el.get_attribute("value") == "8080":
            el.fill(port)
    for el in pg.query_selector_all("button"):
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
