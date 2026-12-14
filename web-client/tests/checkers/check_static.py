"""Regression checker: static-server mode.

Self-contained setup: builds a plain static docroot on whss5
(/tmp/what-static = client dist at the root, with cva6.kdb +
cva6.fst + what-index.json under kdb_fst/, the manifest written
by the repo's make_static_index.py) and serves it with python
http.server on port 18087 — a host with NO WHAT API at all.
Local tunnel 18087 is opened if needed.

Flow: /api/wave/list 404s (premise) -> the connect-time race picks
the manifest -> KDB list comes from the manifest and the KDB opens
via a direct file fetch -> the wave dialog's Serve locally box is
checked AND disabled -> clicking the wave imports the FST first and
its info is answered by the local wave core (end_time 2607) -> the
wave opens and a LoD0 tile is served locally at the production
size (31,628 B).
"""
import os
import glob
import subprocess
import time
import urllib.request

import harness2
from harness2 import start_browser

SSH = ["ssh", "-F", os.path.expanduser("~/.ssh/config"), "whss5"]


def ssh(cmd):
    subprocess.run(SSH + [cmd], check=True, capture_output=True, timeout=300)


def http_status(url):
    try:
        with urllib.request.urlopen(url, timeout=3) as r:
            return r.status
    except Exception as e:
        return getattr(e, "code", 0)


def ensure_setup():
    ssh("rm -rf /tmp/what-static && mkdir -p /tmp/what-static/kdb_fst && "
        "cp -r /Local/chenpeng/what/web-client/dist/. /tmp/what-static/ && "
        "cp /Local/chenpeng/what-data/kdb/cva6.kdb /tmp/what-static/kdb_fst/ && "
        "cp /Local/chenpeng/what-data/waves/cva6.fst /tmp/what-static/kdb_fst/ && "
        "python3 /Local/chenpeng/what/make_static_index.py /tmp/what-static/kdb_fst")
    if http_status("http://127.0.0.1:18087/kdb_fst/what-index.json") != 200:
        subprocess.Popen(["ssh", "-F", os.path.expanduser("~/.ssh/config"), "-N",
                          "-L", "18087:127.0.0.1:18087", "whss5"],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(3)
    if http_status("http://127.0.0.1:18087/kdb_fst/what-index.json") != 200:
        ssh("setsid nohup python3 -m http.server 18087 --bind 127.0.0.1 "
            "--directory /tmp/what-static >/tmp/what-static-server.log "
            "2>&1 < /dev/null &")
        for _ in range(15):
            if http_status("http://127.0.0.1:18087/kdb_fst/what-index.json") == 200:
                break
            time.sleep(1)


ensure_setup()
harness2.URL = "http://127.0.0.1:18087/"

ck = harness2.Checker("static-reg")
pw, b, pg = start_browser(ck)
harness2.connect(pg, port="18087")

# 1. service worker controls the page
controlled = False
for _ in range(20):
    controlled = pg.evaluate("() => !!(navigator.serviceWorker && navigator.serviceWorker.controller)")
    if controlled:
        break
    time.sleep(1)
ck.report("sw-controls-page", bool(controlled))

# 2. premise: the static host has no API
st = pg.evaluate("""async () => {
  const r = await fetch('/api/wave/list');
  return r.status;
}""")
ck.report("api-absent-on-static-server", st == 404, f"status={st}")

# 3. KDB list comes from the manifest; the KDB opens via direct fetch
ok = harness2.load_kdb(pg, "cva6")
ck.report("kdb-from-manifest-opened", ok)

# 4. the race picked static mode (console evidence)
log_text = ""
for path in glob.glob("static-reg-console.log"):
    with open(path, errors="replace") as f:
        log_text = f.read()
ck.report("static-mode-detected",
          "Server mode detected: static" in log_text)

# 5. wave dialog appears; Serve locally is checked AND disabled
has_item = False
for _ in range(30):
    has_item = pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      if (!ov) return false;
      return [...ov.querySelectorAll('*')].some(e => e.children.length === 0
        && (e.innerText||'').trim() === 'cva6');
    }""")
    if has_item:
        break
    time.sleep(1)
ck.report("wave-dialog-open", bool(has_item))

# 5b. NO download before the user confirms a wave (round-5 fix): the
# FST is not in OPFS and the local core cannot answer info yet.
pre = pg.evaluate("""async () => {
  let files = [];
  try {
    const root = await navigator.storage.getDirectory();
    const dir = await root.getDirectoryHandle('localwaves');
    for await (const name of dir.keys()) files.push(name);
  } catch (e) {}
  const r = await fetch('/api/wave/cva6/info');
  return { files, infoStatus: r.status };
}""")
ck.report("no-download-before-selection",
          "cva6.fst" not in pre["files"] and pre["infoStatus"] != 200,
          f"opfs={pre['files']} infoStatus={pre['infoStatus']}")

cb = pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  if (!ov) return 'no-overlay';
  const lab = [...ov.querySelectorAll('label')]
    .find(l => (l.innerText||'').includes('Serve locally'));
  if (!lab) return 'no-checkbox';
  const input = lab.querySelector('input[type=checkbox]');
  if (!input) return 'no-input';
  return JSON.stringify({ checked: input.checked, disabled: input.disabled });
}""")
try:
    import json as _json
    cbv = _json.loads(cb)
    greyed = cbv.get("checked") is True and cbv.get("disabled") is True
except Exception:
    greyed = False
ck.report("serve-locally-greyed-on", greyed, f"result={cb}")

# 6. clicking the wave row does NOT download either (round-5 fix):
#    the local core still cannot answer the info request.
pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  const item = [...ov.querySelectorAll('*')].filter(e => e.children.length === 0
    && (e.innerText||'').trim() === 'cva6')[0];
  if (item) item.click();
}""")
info_ok = False
for _ in range(6):
    res = pg.evaluate("""async () => {
      const r = await fetch('/api/wave/cva6/info');
      let end = null;
      try { end = (await r.clone().json()).data.wave_info.end_time; } catch (e) {}
      return { status: r.status, end };
    }""")
    if res["status"] == 200 and res["end"] == 2607:
        info_ok = True
        break
    time.sleep(1)
ck.report("no-download-on-row-click", not info_ok)

# 7. open the wave
pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  const btn = [...ov.querySelectorAll('button')].filter(x => (x.innerText||'').trim() === 'OK')[0];
  if (btn) btn.click();
}""")
loaded = False
for _ in range(20):
    if 'Waveform "cva6" loaded' in pg.inner_text("body"):
        loaded = True
        break
    time.sleep(2)
ck.report("wave-opened-static", loaded)

# 7a. now that the user confirmed and the FST downloaded, the local
#     core answers the info request (the static host cannot)
info_ok = False
for _ in range(30):
    res = pg.evaluate("""async () => {
      const r = await fetch('/api/wave/cva6/info');
      let end = null;
      try { end = (await r.clone().json()).data.wave_info.end_time; } catch (e) {}
      return { status: r.status, end };
    }""")
    if res["status"] == 200 and res["end"] == 2607:
        info_ok = True
        break
    time.sleep(1)
ck.report("wave-info-from-local-core", info_ok)

# 7b. the OK-triggered FST download reported KDB-style progress in
# the Messages tab
body_s = pg.inner_text("body")
ck.report("download-progress-messages",
          "Downloading waveform cva6: 100%" in body_s,
          "Messages tab shows the waveform download progress line")

# 8. a LoD0 tile is served locally at the production size
tile = pg.evaluate("""async () => {
  const b64 = btoa('TOP.clk_i');
  const r = await fetch(`/api/wave/cva6/lod/0/tile/0/1000/4/compress/none/signals/b64:${b64}/data`);
  const buf = await r.arrayBuffer();
  return { status: r.status, len: buf.byteLength };
}""")
ck.report("tile-served-locally-static",
          tile["status"] == 200 and tile["len"] == 31628,
          f"status={tile['status']} len={tile['len']}")

ck.summary()
