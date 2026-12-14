"""Regression checker: local wave service (service worker + OPFS).

Starts an isolated local server with scratch copies of the configured
cva6 fixtures, so the test can move its waveform without affecting
other runs. Set WHAT_CVA6_KDB and WHAT_CVA6_FST when using custom data.

Flow: SW controls the page -> remote baseline -> load cva6 KDB ->
wave dialog -> tick the single "Serve locally" checkbox -> OK
(downloads the FST into OPFS, writes the marker) -> move the
server-side FST away -> info and tile requests still answer 200
from the local core (tile payload is exactly the production
fstapi 31,628 B — the local core is byte-identical to the server)
while /api/wave/list still reflects the remote server.
"""
import os
import time

import harness2
from harness2 import start_browser
import checker_env

kdb = checker_env.fixture_path("WHAT_CVA6_KDB", checker_env.REPO_ROOT / "examples" / "cva6_test.kdb")
fst = checker_env.fixture_path("WHAT_CVA6_FST")
harness2.URL, server_port, _server, server_root = checker_env.start_what_server(
    kdbs={"cva6.kdb": kdb}, waves={"cva6.fst": fst})
ck = harness2.Checker("localwave-reg")
pw, b, pg = start_browser(ck)
harness2.connect(pg, port=str(server_port))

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
wave_path = server_root / "waves" / "cva6.fst"
moved_path = server_root / "cva6.fst.away"
try:
    os.replace(wave_path, moved_path)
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
    if moved_path.exists():
        os.replace(moved_path, wave_path)

b.close()
pw.stop()
ck.summary()
