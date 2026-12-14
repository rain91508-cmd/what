"""Regression checker: local wave service (service worker + OPFS).

Self-contained setup: uses a DEDICATED server instance on whss5
port 18084 (started if not running) whose wave dir is a scratch
copy (/tmp/wtest/waves), so the test can move the server-side FST
away to prove requests are served locally. Local tunnel 18084 is
opened if needed.

Flow: SW controls the page -> remote baseline -> load cva6 KDB ->
wave dialog -> tick the single "Serve locally" checkbox -> OK
(downloads the FST into OPFS, writes the marker) -> move the
server-side FST away -> info and tile requests still answer 200
from the local core (tile payload is exactly the production
fstapi 31,628 B — the local core is byte-identical to the server)
while /api/wave/list still reflects the remote server.
"""
import os
import subprocess
import time
import urllib.request

import harness2
from harness2 import start_browser

SSH = ["ssh", "-F", os.path.expanduser("~/.ssh/config"), "whss5"]


def ssh(cmd):
    subprocess.run(SSH + [cmd], check=True, capture_output=True, timeout=120)


def http_ok(url):
    try:
        with urllib.request.urlopen(url, timeout=3) as r:
            return r.status == 200
    except Exception:
        return False


def ensure_setup():
    ssh("mkdir -p /tmp/wtest/waves && "
        "[ -f /tmp/wtest/waves/cva6.fst ] || cp /Local/chenpeng/what-data/waves/cva6.fst /tmp/wtest/waves/")
    if not http_ok("http://127.0.0.1:18084/health"):
        # maybe the server is up on whss5 but the tunnel is down
        subprocess.Popen(["ssh", "-F", os.path.expanduser("~/.ssh/config"), "-N",
                          "-L", "18084:127.0.0.1:18084", "whss5"],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(3)
    if not http_ok("http://127.0.0.1:18084/health"):
        ssh("setsid nohup /Local/chenpeng/what/server/target/release/what-server "
            "--host 127.0.0.1 --port 18084 --kdb-dir /Local/chenpeng/what-data/kdb "
            "--wave-dir /tmp/wtest/waves --web-dir /Local/chenpeng/what/web-client/dist "
            ">/tmp/what-18084.log 2>&1 < /dev/null &")
        for _ in range(15):
            if http_ok("http://127.0.0.1:18084/health"):
                break
            time.sleep(1)


ensure_setup()
harness2.URL = "http://127.0.0.1:18084/"
ck = harness2.Checker("localwave-reg")
pw, b, pg = start_browser(ck)
harness2.connect(pg, port="18084")

# 1. service worker controls the page
controlled = False
for _ in range(20):
    controlled = pg.evaluate("() => !!(navigator.serviceWorker && navigator.serviceWorker.controller)")
    if controlled:
        break
    time.sleep(1)
ck.report("sw-controls-page", bool(controlled))

# 2. baseline: info served remotely (file present on server)
st = pg.evaluate("""async () => {
  const r = await fetch('/api/wave/cva6/info');
  return r.status;
}""")
ck.report("info-remote-baseline", st == 200, f"status={st}")

# 3. load KDB, wave dialog appears
harness2.load_kdb(pg, "cva6")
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

# 4. the single Serve-locally checkbox: check it, select cva6, OK
cb = pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  if (!ov) return 'no-overlay';
  const item = [...ov.querySelectorAll('*')].filter(e => e.children.length === 0
    && (e.innerText||'').trim() === 'cva6')[0];
  if (item) item.click();
  const lab = [...ov.querySelectorAll('label')]
    .find(l => (l.innerText||'').includes('Serve locally'));
  if (!lab) return 'no-checkbox';
  const input = lab.querySelector('input[type=checkbox]');
  if (!input) return 'no-input';
  if (!input.checked) input.click();
  return input.checked ? 'checked' : 'not-checked';
}""")
ck.report("serve-locally-checkbox", cb == "checked", f"result={cb}")
time.sleep(0.5)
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
ck.report("wave-loaded-after-import", loaded)

# 4b. the FST download reported progress in the Messages tab,
# KDB-style (a live "Downloading waveform <name>: NN%" line that
# ends at 100%)
body = pg.inner_text("body")
ck.report("download-progress-messages",
          "Downloading waveform cva6:" in body
          and "Downloading waveform cva6: 100%" in body,
          "Messages tab shows the waveform download progress line")

# 5. OPFS holds the FST + marker
opfs = pg.evaluate("""async () => {
  const root = await navigator.storage.getDirectory();
  const dir = await root.getDirectoryHandle('localwaves');
  const out = {};
  for await (const [name, handle] of dir.entries()) {
    const f = await handle.getFile();
    out[name] = f.size;
  }
  return out;
}""")
ck.report("opfs-import", opfs.get("cva6.fst") == 809984 and "cva6.local" in opfs, f"{opfs}")

# 6. move the server-side FST away: local requests must still work,
#    remote-only requests (list) must reflect the server's reality.
try:
    ssh("mv /tmp/wtest/waves/cva6.fst /tmp/wtest/cva6.fst.away")
    res = pg.evaluate("""async () => {
      const info = await fetch('/api/wave/cva6/info');
      let endTime = null;
      try { endTime = (await info.clone().json()).data.wave_info.end_time; } catch (e) {}
      const b64 = btoa('TOP.clk_i');
      const tile = await fetch(`/api/wave/cva6/lod/0/tile/0/1000/4/compress/none/signals/b64:${b64}/data`);
      const tileLen = (await tile.arrayBuffer()).byteLength;
      const list = await fetch('/api/wave/list');
      const listJson = await list.json();
      return { infoStatus: info.status, endTime, tileStatus: tile.status, tileLen,
               listWaves: (listJson.data && listJson.data.waves || []).length };
    }""")
    ck.report("info-served-locally", res["infoStatus"] == 200 and res["endTime"] == 2607, f"{res}")
    ck.report("tile-served-locally", res["tileStatus"] == 200 and res["tileLen"] == 31628, f"tileLen={res['tileLen']}")
    ck.report("list-still-remote", res["listWaves"] == 0, f"listWaves={res['listWaves']}")
finally:
    ssh("mv /tmp/wtest/cva6.fst.away /tmp/wtest/waves/cva6.fst")

ck.summary()
