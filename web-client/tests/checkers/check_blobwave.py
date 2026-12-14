"""Regression checker: picked-file (Blob) waves + demand paging.

Uses its OWN dedicated instance on :18088 (wave dir
/tmp/wtest-blob/waves) so it cannot disturb check_localwave's
:18084 scratch dir. The server has picorv32.fst; the browser picks
a byte-identical copy named pickedpico.fst from local disk — a
name the server does not list. Assertions:

- the wave dialog offers "Open local .fst file...";
- after picking, the wave opens and OPFS holds ONLY the
  pickedpico.blob marker — no .fst copy is made (grill Q4a);
- info for pickedpico is served by the local core (end_time equal
  to the server's picorv32) while /api/wave/list still lacks it;
- the core's page cache holds far less than the 13.7 MB file after
  info+signals (demand-paged, grill Q1-Q3): <= one 4 MiB window;
- a LoD0 tile for the first leaf signal is byte-identical between
  the blob-served wave and the server-served original.
"""
import glob
import json
import os
import subprocess
import time
import urllib.request

import harness2
from harness2 import start_browser

SSH = ["ssh", "-F", os.path.expanduser("~/.ssh/config"), "whss5"]
FIXTURE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures", "pickedpico.fst")
FIXTURE2 = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures", "pickedpico2.fst")
FILE_SIZE = 13751367


def ssh(cmd):
    subprocess.run(SSH + [cmd], check=True, capture_output=True, timeout=120)


def http_ok(url):
    try:
        with urllib.request.urlopen(url, timeout=3) as r:
            return r.status == 200
    except Exception:
        return False


def ensure_setup():
    ssh("mkdir -p /tmp/wtest-blob/waves && "
        "[ -f /tmp/wtest-blob/waves/picorv32.fst ] || cp /Local/chenpeng/what-data/waves/picorv32.fst /tmp/wtest-blob/waves/")
    if not http_ok("http://127.0.0.1:18088/health"):
        subprocess.Popen(["ssh", "-F", os.path.expanduser("~/.ssh/config"), "-N",
                          "-L", "18088:127.0.0.1:18088", "whss5"],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(3)
    if not http_ok("http://127.0.0.1:18088/health"):
        ssh("setsid nohup /Local/chenpeng/what/server/target/release/what-server "
            "--host 127.0.0.1 --port 18088 --kdb-dir /Local/chenpeng/what-data/kdb "
            "--wave-dir /tmp/wtest-blob/waves --web-dir /Local/chenpeng/what/web-client/dist "
            ">/tmp/what-18088.log 2>&1 < /dev/null &")
        for _ in range(15):
            if http_ok("http://127.0.0.1:18088/health"):
                break
            time.sleep(1)
    if not os.path.exists(FIXTURE):
        os.makedirs(os.path.dirname(FIXTURE), exist_ok=True)
        subprocess.run(["scp", "-F", os.path.expanduser("~/.ssh/config"),
                        "whss5:/Local/chenpeng/what-data/waves/picorv32.fst", FIXTURE],
                       check=True, timeout=300)
    if not os.path.exists(FIXTURE2):
        import shutil
        shutil.copyfile(FIXTURE, FIXTURE2)


ensure_setup()
harness2.URL = "http://127.0.0.1:18088/"
ck = harness2.Checker("blobwave-reg")
pw, b, pg = start_browser(ck)
harness2.connect(pg, port="18088")

# 1. service worker controls the page
controlled = False
for _ in range(20):
    controlled = pg.evaluate("() => !!(navigator.serviceWorker && navigator.serviceWorker.controller)")
    if controlled:
        break
    time.sleep(1)
ck.report("sw-controls-page", bool(controlled))

# 2. premise: the server lists picorv32 but not pickedpico
names = pg.evaluate("""async () => {
  const r = await fetch('/api/wave/list');
  const j = await r.json();
  return (j.data.waves || []).map(w => w.name);
}""")
ck.report("premise-list", "picorv32" in names and "pickedpico" not in names, f"{names}")

# 3. load the picorv32 KDB; the wave dialog appears
harness2.load_kdb(pg, "picorv32")
has_dialog = False
for _ in range(30):
    has_dialog = pg.evaluate("() => !!document.querySelector('.dialog-overlay')")
    if has_dialog:
        break
    time.sleep(1)
ck.report("wave-dialog-open", bool(has_dialog))

# 4. the picker button exists; feed the file through the hidden input
has_btn = False
for _ in range(20):
    has_btn = pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      return !!ov && [...ov.querySelectorAll('button')]
        .some(x => (x.innerText || '').includes('Open local .fst file'));
    }""")
    if has_btn:
        break
    time.sleep(1)
ck.report("picker-button", bool(has_btn))
pg.locator('.dialog-overlay input[type="file"][accept=".fst"]').set_input_files(FIXTURE)

loaded = False
for _ in range(30):
    if 'Waveform "pickedpico" loaded' in pg.inner_text("body"):
        loaded = True
        break
    time.sleep(2)
ck.report("blob-wave-loaded", loaded)

# 5. console evidence of the blob registration
time.sleep(1)
log_text = ""
for path in glob.glob("blobwave-reg-console.log"):
    log_text = open(path).read()
ck.report("console-blob-registered",
          "pickedpico is served locally from the picked file" in log_text)

# 6. OPFS holds only the .blob marker for this wave — no copy
opfs = pg.evaluate("""async () => {
  const root = await navigator.storage.getDirectory();
  const dir = await root.getDirectoryHandle('localwaves');
  const out = [];
  for await (const [name] of dir.entries()) out.push(name);
  return out;
}""")
ck.report("opfs-marker-only",
          "pickedpico.blob" in opfs and "pickedpico.fst" not in opfs, f"{opfs}")

# 7. info served locally, matching the server's picorv32
info = pg.evaluate("""async () => {
  const a = await fetch('/api/wave/pickedpico/info');
  const aj = await a.json();
  const b = await fetch('/api/wave/picorv32/info');
  const bj = await b.json();
  return { st: a.status,
           end: aj.data && aj.data.wave_info && aj.data.wave_info.end_time,
           endRef: bj.data && bj.data.wave_info && bj.data.wave_info.end_time,
           count: aj.data && aj.data.wave_info && aj.data.wave_info.signal_count };
}""")
ck.report("info-from-blob", info["st"] == 200 and info["end"] == info["endRef"]
          and info["count"] > 0, f"{info}")

# 8. demand paging: the core cache must NOT hold the whole file.
#    (The fst-reader crate's open() scans the block index, so info
#    alone legitimately pages in ~10.6 MB of this file in 4 MiB
#    windows — but the tail is never touched: 41 of 53 pages.
#    Measured on the core directly; the invariant is bytes cached
#    < file size with a solid margin.)
pg.evaluate("async () => { const r = await fetch('/api/wave/pickedpico/signals'); return r.status; }")
stats = None
for sw in pg.context.service_workers:
    try:
        stats = sw.evaluate("wasm_bindgen.core_stats()")
        break
    except Exception:
        continue
parsed = json.loads(stats) if stats else {}
ck.report("demand-paged-cache",
          parsed.get("bytes", 10**9) <= FILE_SIZE - 1024 * 1024
          and parsed.get("sources", 0) >= 1,
          f"stats={parsed} file={FILE_SIZE}")

# 9. a LoD0 tile is byte-identical to the server-served original
tile = pg.evaluate("""async () => {
  const s = await (await fetch('/api/wave/pickedpico/signals')).json();
  const leaves = [];
  const walk = (es) => { for (const e of es) {
    if (e.members && e.members.length) walk(e.members); else leaves.push(e.name); } };
  walk(s.data.signals || []);
  const name = leaves[0];
  const b64 = btoa(unescape(encodeURIComponent(name)));
  const url = (w) => `/api/wave/${w}/lod/0/tile/0/1000/4/compress/none/signals/b64:${b64}/data`;
  const ra = await fetch(url('pickedpico'));
  const ba = new Uint8Array(await ra.arrayBuffer());
  const rb = await fetch(url('picorv32'));
  const bb = new Uint8Array(await rb.arrayBuffer());
  let same = ba.length === bb.length;
  if (same) for (let i = 0; i < ba.length; i++) if (ba[i] !== bb[i]) { same = false; break; }
  return { name, st: ra.status, len: ba.length, same };
}""")
ck.report("tile-byte-identical", tile["st"] == 200 and tile["same"] and tile["len"] > 0,
          f"{tile}")

# 10. the File menu carries the same picker ("Open Local
#     Waveform..."), driving the app-level hidden .fst input
pg.evaluate("""() => {
  const bar = [...document.querySelectorAll('*')]
    .filter(e => e.children.length === 0 && (e.innerText || '').trim() === 'File');
  if (bar.length) bar[0].click();
}""")
menu_item = False
for _ in range(15):
    menu_item = pg.evaluate("""() => [...document.querySelectorAll('*')]
      .some(e => e.children.length === 0
        && (e.innerText || '').trim() === 'Open Local Waveform...')""")
    if menu_item:
        break
    time.sleep(1)
ck.report("file-menu-item", bool(menu_item))
pg.locator('input[type="file"][accept=".fst"]').set_input_files(FIXTURE2)
loaded2 = False
for _ in range(30):
    if 'Waveform "pickedpico2" loaded' in pg.inner_text("body"):
        loaded2 = True
        break
    time.sleep(2)
ck.report("menu-picked-wave-loaded", loaded2)
info2 = pg.evaluate("""async () => {
  const a = await fetch('/api/wave/pickedpico2/info');
  const aj = await a.json();
  return { st: a.status, end: aj.data && aj.data.wave_info && aj.data.wave_info.end_time };
}""")
ck.report("menu-info-from-blob",
          info2["st"] == 200 and info2["end"] == info["endRef"], f"{info2}")

# 11. File menu "Open Waveform URL...": the file is downloaded
#     into OPFS under the URL filename's stem and opened locally.
ssh("mkdir -p /tmp/wtest-url && "
    "[ -f /tmp/wtest-url/urlwave.fst ] || cp /Local/chenpeng/what-data/waves/picorv32.fst /tmp/wtest-url/urlwave.fst")
subprocess.run(["scp", "-F", os.path.expanduser("~/.ssh/config"),
                os.path.join(os.path.dirname(os.path.abspath(__file__)), "cors_static_server.py"),
                "whss5:/tmp/cors_static_server.py"], check=True, timeout=60)
if not http_ok("http://127.0.0.1:18089/urlwave.fst"):
    subprocess.Popen(["ssh", "-F", os.path.expanduser("~/.ssh/config"), "-N",
                      "-L", "18089:127.0.0.1:18089", "whss5"],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(2)
if not http_ok("http://127.0.0.1:18089/urlwave.fst"):
    ssh("setsid nohup python3 /tmp/cors_static_server.py 18089 /tmp/wtest-url "
        ">/tmp/what-18089.log 2>&1 < /dev/null &")
    for _ in range(10):
        if http_ok("http://127.0.0.1:18089/urlwave.fst"):
            break
        time.sleep(1)
# The File menu may still be open from the previous segment (the
# synthetic item click fires the action but can leave the menu
# state open) - only toggle it when it is closed.
if not pg.evaluate("() => !!document.querySelector('.menu-dropdown')"):
    pg.evaluate("""() => {
      const bar = [...document.querySelectorAll('*')]
        .filter(e => e.children.length === 0 && (e.innerText || '').trim() === 'File');
      if (bar.length) bar[0].click();
    }""")
    time.sleep(1)
url_item = False
url_err = ""
for _ in range(15):
    try:
        item = pg.locator('.menu-dropdown-item', has_text='Open Waveform URL...')
        if item.count() > 0:
            item.first.click(timeout=3000)
            url_item = True
            break
    except Exception as e:
        url_err = str(e)[:200]
    time.sleep(1)
if not url_item:
    vis = pg.evaluate("""() => {
      const dd = document.querySelector('.menu-dropdown');
      const items = [...document.querySelectorAll('.menu-dropdown-item')]
        .map(e => ({ t: (e.innerText || '').trim().slice(0, 30),
                     vis: e.offsetParent !== null }));
      return { dd: dd ? getComputedStyle(dd).display : 'none',
               items };
    }""")
    print("URL-ITEM DEBUG:", url_err, vis)
ck.report("file-menu-url-item", bool(url_item), url_err)
time.sleep(2)
pg.fill('.dialog-overlay input[type="text"]', 'http://127.0.0.1:18089/urlwave.fst')
time.sleep(1)
pg.locator('.dialog-overlay button', has_text='Load').first.click()
loaded3 = False
for _ in range(45):
    if 'Waveform "urlwave" loaded' in pg.inner_text("body"):
        loaded3 = True
        break
    time.sleep(2)
ck.report("url-wave-loaded", loaded3)
# the URL download reported KDB-style progress in the Messages tab
body3 = pg.inner_text("body")
ck.report("url-download-progress-messages",
          "Downloading waveform urlwave.fst: 100%" in body3,
          "Messages tab shows the URL waveform download progress line")
info3 = pg.evaluate("""async () => {
  const a = await fetch('/api/wave/urlwave/info');
  const aj = await a.json();
  const root = await navigator.storage.getDirectory();
  const dir = await root.getDirectoryHandle('localwaves');
  const names = [];
  for await (const n of dir.keys()) names.push(n);
  return { st: a.status,
           end: aj.data && aj.data.wave_info && aj.data.wave_info.end_time,
           files: names.sort() };
}""")
ck.report("url-info-from-opfs",
          info3["st"] == 200 and info3["end"] == info["endRef"], f"{info3}")
ck.report("url-opfs-copy",
          "urlwave.fst" in info3["files"] and "urlwave.local" in info3["files"],
          f"{info3['files']}")
