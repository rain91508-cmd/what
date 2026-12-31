//! Static standalone block-diagram HTML from a live `Sim` snapshot.
//! Interface calls are buses: one edge per bound caller field, no
//! in/out split. Auto layered layout by call-graph topo order;
//! click block = side list, double-click = drill into scope,
//! click bus = expand arg/ret fields. WHAT-style straight wires:
//! orthogonal routing, stub legs out of block sides (stubs are
//! wire segments, not part of the block), IO ports on left/right
//! edges with blocks sized to contain their IO, draggable blocks,
//! wire segments and knobs (double-click wire adds a knob,
//! alt/right-click removes), wire crossings drawn with an arc hop,
//! stub side flips and length shrinks to zero when the wire
//! heads inward (no wrong-way protrusion), default vertical
//! runs lane-assigned so parallel buses in a channel do not
//! overlap collinearly (vertical lanes also chosen to minimize
//! horizontal collinear overlap and crossings), IO port order
//! rearranged on initial draw (barycenter sweeps + swap
//! hill-climbing, best crossing count kept; saved positions or
//! knobs are never reordered), layout persisted
//! in localStorage //! keyed by design title and scope. No external dependencies.

use crate::design::{DesignSnapshot, InterfacePart};
use crate::summary::FieldClass;
use crate::Sim;
use std::fmt::Write as _;
use std::path::Path;

fn esc(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '<' => o.push_str("\\u003c"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => { let _ = write!(o, "\\u{:04x}", c as u32); }
            c => o.push(c),
        }
    }
    o
}
fn q(s: &str) -> String { format!("\"{}\"", esc(s)) }

fn class_name(c: FieldClass) -> &'static str {
    match c {
        FieldClass::State => "state",
        FieldClass::Pending => "pending",
        FieldClass::Next => "next",
        FieldClass::Caller => "caller",
        FieldClass::Plain => "config",
        FieldClass::Probe => "probe",
        FieldClass::Latency => "latency",
        FieldClass::Ghost => "ghost",
    }
}

/// Render the diagram page for a snapshot.
pub fn render_diagram_html(snap: &DesignSnapshot, title: &str) -> String {
    let mut data = String::from("{\"title\":");
    data.push_str(&q(title));
    data.push_str(",\"components\":[");
    for (i, c) in snap.components.iter().enumerate() {
        if i > 0 { data.push(','); }
        let scope = c.scope_path.join(".");
        let _ = write!(data, "{{\"id\":{},\"type\":{},\"scope\":{},\"synth\":{},\"fields\":[",
            c.id, q(&c.type_name), q(&scope), q(&format!("{:?}", c.synth)));
        for (j, f) in c.fields.iter().enumerate() {
            if j > 0 { data.push(','); }
            let leaves: Vec<String> = f.trace_defs.iter()
                .map(|d| format!("{}[{}]", d.dotted(), d.width)).collect();
            let _ = write!(data, "{{\"name\":{},\"class\":{},\"leaves\":{}}}",
                q(&f.info.name), q(class_name(f.info.class)),
                q(&leaves.join(", ")));
        }
        data.push_str("],\"probes\":[");
        let probes: Vec<_> = snap.probes.iter().filter(|p| p.comp == c.id).collect();
        for (j, p) in probes.iter().enumerate() {
            if j > 0 { data.push(','); }
            let _ = write!(data, "{{\"name\":{},\"layer\":{},\"type\":{}}}",
                q(&p.name), q(&p.layer), q(&p.type_name));
        }
        data.push_str("]}");
    }
    data.push_str("],\"buses\":[");
    let mut first = true;
    for cf in &snap.caller_fields {
        let Some(t) = &cf.target else { continue };
        if !first { data.push(','); }
        first = false;
        let name = match cf.elem { Some(e) => format!("{}[{}]", cf.name, e), None => cf.name.clone() };
        // Arg/ret leaves from the bound interface instance.
        let (mut args, mut rets) = (Vec::new(), Vec::new());
        if let Some(ifc) = snap.interfaces.iter().find(|i| i.target.comp == t.comp
            && i.target.method == t.method && i.target.index == t.index) {
            for s in &ifc.signals {
                let leaf = format!("{}[{}]", s.def.dotted(), s.def.width);
                match s.part {
                    InterfacePart::Arg => args.push(leaf),
                    InterfacePart::Ret | InterfacePart::Resp => rets.push(leaf),
                    _ => {}
                }
            }
        }
        let contract = cf.contract.as_ref().map(|c| c.interface.clone()).unwrap_or_default();
        let _ = write!(data,
            "{{\"from\":{},\"to\":{},\"caller\":{},\"method\":{},\"contract\":{},\"args\":{},\"rets\":{}}}",
            cf.comp, t.comp, q(&name), q(&t.method), q(&contract),
            q(&args.join(", ")), q(&rets.join(", ")));
    }
    data.push_str("],\"externals\":[");
    for (i, e) in snap.externals.iter().enumerate() {
        if i > 0 { data.push(','); }
        let _ = write!(data, "{{\"to\":{},\"method\":{}}}", e.comp, q(&e.method));
    }
    data.push_str("],\"compose\":[");
    for (i, e) in snap.compose_edges.iter().enumerate() {
        if i > 0 { data.push(','); }
        let _ = write!(data, "{{\"wrapper\":{},\"bind\":{},\"contract\":{},\"edge\":{}}}",
            q(&e.wrapper), q(&e.bind), q(&e.contract), q(&e.edge));
    }
    data.push_str("]}");
    HTML.replace("__TITLE__", &esc(title)).replace("__DATA__", &data)
}

/// ELK variant: ELK layered RIGHT / orthogonal / hierarchy
/// INCLUDE_CHILDREN owns layout AND routing. Wire geometry is
/// the ELK edge section verbatim (start point, bendpoints, end
/// point -- straight orthogonal sections drawn directly, no
/// stub, no editor knobs reinterpreted through the orthogonal
/// elbow inserter, which is what produced jogs when a block
/// moved away from fixed knob locations). Ending a block drag
/// re-runs ELK in interactive mode (interactive layering,
/// cycle breaking and node placement, ports FIXED_POS,
/// crossing minimization left free so rerouted wires do not
/// cross merely because the dropped order changed): ELK has no fixed-absolute-position routing
/// (the `fixed` algorithm keeps positions but routes nothing),
/// so interactive mode is the closest supported contract -- it
/// preserves block order and relative y, re-layers x, and
/// reroutes every wire clean. `elk_js` is the elkjs bundled
/// build (EPL-2.0 OR GPL-3.0-or-later, ~1.6 MB) embedded
/// verbatim so the page stays standalone; it is NOT vendored
/// in this repo. Hop/side-list/drill and localStorage
/// persistence are the shared editor's; knob/segment editing
/// is disabled in ELK mode (geometry is ELK's).
pub fn render_diagram_html_elk(snap: &DesignSnapshot, title: &str, elk_js: &str) -> String {
    let elk = format!("<!-- elkjs {ELK_VERSION} (EPL-2.0 OR GPL-3.0-or-later) fetched at generate time from {ELK_URL}, sha256 {ELK_SHA256}; license: https://www.eclipse.org/legal/epl-2.0/ OR https://www.gnu.org/licenses/gpl-3.0.html -->\
<script>{elk_js}</script><script>window.__ELK_MODE__=1;</script>");
    render_diagram_html(snap, title).replace("<!--__ELK__-->", &elk)
}

/// Pinned elkjs release fetched at diagram-generate time (not
/// vendored in this repo; embedded into the generated HTML).
pub const ELK_VERSION: &str = "0.12.2";
pub const ELK_URL: &str =
    "https://unpkg.com/elkjs@0.12.2/lib/elk.bundled.js";
/// SHA-256 of the file at `ELK_URL`, verified on every fetch
/// and cache read; mismatch is a named error, never embedded.
pub const ELK_SHA256: &str =
    "f17e0d78eb2b7262907c4503376399f75a4c6e78cfbc6ad677c94a3def5cd54c";

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
        0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
        0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
        0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
        0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
        0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
        0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
        0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2];
    let mut h: [u32; 8] = [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,
                           0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19];
    let mut msg = data.to_vec();
    let bitlen = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend_from_slice(&bitlen.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i*4..i*4+4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i-15].rotate_right(7) ^ w[i-15].rotate_right(18) ^ (w[i-15] >> 3);
            let s1 = w[i-2].rotate_right(17) ^ w[i-2].rotate_right(19) ^ (w[i-2] >> 10);
            w[i] = w[i-16].wrapping_add(s0).wrapping_add(w[i-7]).wrapping_add(s1);
        }
        let (mut a,mut b,mut c,mut d,mut e,mut f,mut g,mut hh) =
            (h[0],h[1],h[2],h[3],h[4],h[5],h[6],h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch)
                .wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        for (hi, v) in h.iter_mut().zip([a,b,c,d,e,f,g,hh]) {
            *hi = hi.wrapping_add(v);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

fn elk_cache_path() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("RATCHET_ELK_CACHE") {
        return std::path::PathBuf::from(d)
            .join(format!("elkjs-{ELK_VERSION}")).join("elk.bundled.js");
    }
    let target = std::env::var("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("target"));
    target.join("cache").join(format!("elkjs-{ELK_VERSION}"))
        .join("elk.bundled.js")
}

/// Fetch (or read cached) pinned elkjs, checksum-verified.
/// Cache: `$RATCHET_ELK_CACHE` or `target/cache/elkjs-<ver>/`.
/// `RATCHET_ELK_JS=<path>` overrides with a local copy (still
/// checksum-verified). Fetch shells out to `curl -fsSL`.
pub fn fetch_elk_js() -> std::io::Result<String> {
    let check = |bytes: Vec<u8>, src: &str| -> std::io::Result<String> {
        let got = sha256_hex(&bytes);
        if got != ELK_SHA256 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData,
                format!("elkjs checksum mismatch from {src}: got {got},                          pinned {ELK_SHA256}")));
        }
        String::from_utf8(bytes).map_err(|e| std::io::Error::new(
            std::io::ErrorKind::InvalidData, e))
    };
    if let Ok(p) = std::env::var("RATCHET_ELK_JS") {
        return check(std::fs::read(&p)?, &p);
    }
    let cache = elk_cache_path();
    if let Ok(bytes) = std::fs::read(&cache) {
        if sha256_hex(&bytes) == ELK_SHA256 {
            return check(bytes, "cache");
        }
        eprintln!("warning: elkjs cache {} checksum mismatch, refetching",
                  cache.display());
    }
    let out = std::process::Command::new("curl")
        .args(["-fsSL", "--max-time", "120", ELK_URL])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::new(std::io::ErrorKind::Other,
            format!("curl fetch {ELK_URL} failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim())));
    }
    let js = check(out.stdout.clone(), ELK_URL)?;
    if let Some(dir) = cache.parent() {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(&cache, &out.stdout);
    }
    Ok(js)
}

impl Sim {
    /// Write a static standalone block-diagram HTML page from the
    /// live design snapshot. Call after `elaborate()`. Default:
    /// ELK layout/routing, elkjs fetched at generate time (pinned
    /// version + checksum, cached under `target/cache/`); on
    /// fetch failure, named warning and fallback to the built-in
    /// router. `RATCHET_DIAGRAM_NO_ELK=1` forces built-in.
    pub fn write_diagram_html(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let snap = self.design_snapshot();
        if std::env::var_os("RATCHET_DIAGRAM_NO_ELK").is_none() {
            match fetch_elk_js() {
                Ok(elk) => return std::fs::write(path,
                    render_diagram_html_elk(&snap, "Ratchet design", &elk)),
                Err(e) => eprintln!(
                    "warning: elkjs fetch failed ({e}); \
                     falling back to built-in diagram router"),
            }
        }
        std::fs::write(path, render_diagram_html(&snap, "Ratchet design"))
    }
    /// Built-in router only, no fetch.
    pub fn write_diagram_html_plain(&self, path: impl AsRef<Path>)
        -> std::io::Result<()> {
        let snap = self.design_snapshot();
        std::fs::write(path, render_diagram_html(&snap, "Ratchet design"))
    }
    /// ELK-layout variant; `elk_js_path` points at elkjs
    /// `lib/elk.bundled.js` to embed.
    pub fn write_diagram_html_elk(&self, path: impl AsRef<Path>,
                                  elk_js_path: impl AsRef<Path>) -> std::io::Result<()> {
        let snap = self.design_snapshot();
        let elk = std::fs::read_to_string(elk_js_path)?;
        std::fs::write(path, render_diagram_html_elk(&snap, "Ratchet design (ELK)", &elk))
    }
}

const HTML: &str = r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>__TITLE__</title>
<style>
body{font-family:system-ui,sans-serif;margin:0;display:flex;height:100vh}
#main{flex:1;display:flex;flex-direction:column}
#bar{padding:6px 10px;background:#222;color:#eee;font-size:13px}
#bar button{margin-left:8px}
#svgwrap{flex:1;overflow:auto;background:#fafafa}
#side{width:340px;border-left:1px solid #ccc;overflow:auto;padding:10px;font-size:13px}
#side h3{margin:10px 0 4px} #side li{word-break:break-all}
.block rect{fill:#fff;stroke:#333}
.block{cursor:move}
.block text{font-size:13px;text-anchor:middle;pointer-events:none}
.block .ty{font-size:11px;fill:#666}
.block .io{font-size:10px;fill:#444}
.block .iol{text-anchor:start}.block .ior{text-anchor:end}
.block.sel rect{stroke:#06c;stroke-width:2.5}
.expand{cursor:pointer}.expand rect{fill:#e8f0fe;stroke:#5f6368}.expand text{text-anchor:middle;font-size:14px;pointer-events:none}.port{fill:#fff;stroke:#333;pointer-events:none}
.bus{stroke:#06c;stroke-width:2.5;fill:none;stroke-linejoin:round}
.bus.sel{stroke:#e60}
.bushit{stroke:transparent;stroke-width:12;fill:none;cursor:move}
.buslbl{font-size:11px;fill:#06c;text-anchor:middle;cursor:pointer;paint-order:stroke;stroke:#fafafa;stroke-width:3}
.knob{fill:#fff;stroke:#06c;stroke-width:2;cursor:grab}
.knob:hover{fill:#cde}
.hopgap{stroke:#fafafa;stroke-width:5;fill:none}
.hop{stroke:#06c;stroke-width:2.5;fill:none}
.hop.sel{stroke:#e60}
</style></head><body>
<div id="main"><div id="bar"><b id="crumb"></b>
<button onclick="up()">Up</button><button onclick="resetLayout()">Reset layout</button>
<span>drag block/wire segment/knob · double-click wire: add knob · alt/right-click knob: remove · click block/bus: details · click ▸ button or double-click block: drill · layout saved locally</span></div>
<div id="svgwrap"><svg id="svg"></svg></div></div>
<div id="side">Select a block or bus.</div>
<!--__ELK__-->
<script>
const D=__DATA__;
let prefix="", sel=null, selBus=null, NS=[], BUSES=[], drag=null, dragNode=null;
const byId={}; D.components.forEach(c=>byId[c.id]=c);
const STUB=22, PITCH=18;
function storeKey(){return "ratchet-diagram"+(window.__ELK_MODE__?"-elk":"")+":"+D.title+":"+(prefix||"top");}
let store={pos:{},knobs:{}},loadedKey=null;
let portRank=null,portCacheKey=null;
function loadStore(){const k=storeKey();if(k===loadedKey)return;loadedKey=k;
  try{store=JSON.parse(localStorage.getItem(k))||{pos:{},knobs:{}};}catch(e){store={pos:{},knobs:{}};}
  store.pos??={};store.knobs??={};}
function saveStore(){try{localStorage.setItem(storeKey(),JSON.stringify(store));}catch(e){}}
function resetLayout(){store={pos:{},knobs:{}};portCacheKey=null;elkDoneKey=null;saveStore();render();}
function nodes(){
  const out=new Map();
  for(const c of D.components){
    if(prefix && !c.scope.startsWith(prefix+".") && c.scope!==prefix) continue;
    const rest=prefix?c.scope.slice(prefix.length+1):c.scope;
    if(!rest) continue;
    const seg=rest.split(".")[0];
    const key=prefix?prefix+"."+seg:seg;
    if(!out.has(key)) out.set(key,{key,label:seg,comps:[],group:false,left:[],right:[]});
    const n=out.get(key); n.comps.push(c);
    if(rest.includes(".")) n.group=true;
  }
  return [...out.values()];
}
function nodeOf(compId,ns){const c=byId[compId];if(!c)return null;
  return ns.find(n=>n.comps.includes(c))||null;}
function sizeBlocks(ns,buses){
  for(const n of ns){n.left=[];n.right=[];}
  buses.forEach((b,i)=>{
    (b.outSide<0?b.na.left:b.na.right).push({bus:i,label:b.caller,id:b.key+":out"});
    (b.inSide<0?b.nb.left:b.nb.right).push({bus:i,label:b.method,id:b.key+":in"});
  });
  const byRank=(a,b)=>{
    if(portRank&&a.id in portRank&&b.id in portRank&&portRank[a.id]!==portRank[b.id])
      return portRank[a.id]-portRank[b.id];
    return a.label.localeCompare(b.label)||a.id.localeCompare(b.id);};
  for(const n of ns){
    n.left.sort(byRank);
    n.right.sort(byRank);
    n.left.forEach((p,i)=>p.idx=i); n.right.forEach((p,i)=>p.idx=i);
    const ty=n.comps.length===1?n.comps[0].type:n.comps.length+" components";
    n.ty=ty;
    const lw=Math.max(0,...n.left.map(p=>p.label.length));
    const rw=Math.max(0,...n.right.map(p=>p.label.length));
    // Block sized to contain its IO labels (WHAT sizing rule);
    // stubs live outside the block and are wire, not block.
    n.w=Math.max(170,(n.label.length+3)*8,(ty.length+2)*6.5,(lw+rw)*6+56);
    n.h=Math.max(58,44+Math.max(n.left.length,n.right.length)*PITCH+6);
    if(window.__ELK_MODE__&&store.portY)
      for(const p of [...n.left,...n.right])
        if(p.id in store.portY)n.h=Math.max(n.h,store.portY[p.id]+12);
  }
}
function layout(ns,buses){
  const layer={}; ns.forEach(n=>layer[n.key]=0);
  for(let it=0;it<ns.length;it++){let changed=false;
    for(const b of buses){if(b.a===b.b)continue;
      if(layer[b.b]<=layer[b.a]){layer[b.b]=layer[b.a]+1;changed=true;}}
    if(!changed)break;}
  const cols={}; ns.forEach(n=>{(cols[layer[n.key]]??=[]).push(n);});
  let x=40,maxY=0;
  for(const l of Object.keys(cols).map(Number).sort((a,b)=>a-b)){
    const col=cols[l].sort((a,b)=>a.label.localeCompare(b.label));
    const cw=Math.max(...col.map(n=>n.w));
    let y=40;
    for(const n of col){
      const saved=store.pos[n.key];
      n.x=saved?saved.x:x; n.y=saved?saved.y:y;
      y+=n.h+44; maxY=Math.max(maxY,n.y+n.h);
    }
    x+=cw+130;
  }
  return {w:Math.max(x+40,...ns.map(n=>n.x+n.w+80),400),
          h:Math.max(maxY+80,300)};
}
function portPos(b,side){
  const n=side==="out"?b.na:b.nb;
  const dir=side==="out"?b.outSide:b.inSide;
  const list=dir<0?n.left:n.right;
  const p=list.find(p=>p.bus===b.i);
  // ELK mode: editor port sits at ELK's exact port y (adopted
  // in elkLayout from section start/end), else bendpoints at
  // ELK y jog against pitch-positioned ports.
  const ey=window.__ELK_MODE__&&store.portY?store.portY[b.key+":"+side]:undefined;
  const y=ey!==undefined?n.y+ey:n.y+44+(p?p.idx:0)*PITCH+PITCH/2-4;
  return dir<0?{x:n.x,y}:{x:n.x+n.w,y};
}
// Stub side faces where the wire actually goes: first/last knob if
// the user routed it, else the other block. A target on the
// opposite side flips both stubs instead of protruding wrong-way
// and doubling back across the block. Recomputed every render, so
// dragging a block past its peer (or past its knobs) flips live.
function facingSide(n,tx){
  if(tx<=n.x)return -1;
  if(tx>=n.x+n.w)return 1;
  return tx-n.x<n.x+n.w-tx?-1:1; // knob over block: nearer edge
}
function chooseSides(b){
  if(b.a===b.b||window.__ELK_MODE__){b.outSide=1;b.inSide=-1;return;}
  const ks=store.knobs[b.key];
  if(ks&&ks.length){
    b.outSide=facingSide(b.na,ks[0].x);
    b.inSide=facingSide(b.nb,ks[ks.length-1].x);
  }else{
    const ac=b.na.x+b.na.w/2,bc=b.nb.x+b.nb.w/2;
    b.outSide=bc<ac?-1:1;
    b.inSide=bc<ac?1:-1;
  }
}
// Adaptive stub length: at most STUB, but never past the first
// knob / peer port, and zero when the wire heads inward (knob or
// peer behind the port, e.g. fetch dragged past fd_queue) -- a
// fixed outward protrusion the wire then doubles back over looks
// wrong; the wire leaves the port straight toward the knob.
function stubLen(b,side){
  // ELK variant: no stub at all -- wire runs port to ELK
  // bendpoint (knob) directly; ELK routing already escapes
  // the block, a stub leg on top looks wrong.
  if(window.__ELK_MODE__)return 0;
  if(b.a===b.b)return STUB;
  const p=portPos(b,side),dir=side==="out"?b.outSide:b.inSide;
  const ks=store.knobs[b.key];
  let tx;
  if(ks&&ks.length)tx=(side==="out"?ks[0]:ks[ks.length-1]).x;
  else tx=portPos(b,side==="out"?"in":"out").x;
  const d=(tx-p.x)*dir;
  if(d<=0)return 0;
  // Default routing meets at the midpoint: cap at half the gap so
  // opposing stubs never cross it and backtrack.
  return Math.min(STUB,ks&&ks.length?d:d/2);
}
function defaultKnobs(b){
  const p1=portPos(b,"out"),p2=portPos(b,"in");
  if(b.a===b.b){const top=Math.min(b.na.y-34,p1.y-40);
    return [{x:p1.x+STUB+18,y:p1.y},{x:p1.x+STUB+18,y:top},
            {x:p2.x-STUB-18,y:top},{x:p2.x-STUB-18,y:p2.y}];}
  const mx=b.laneX??Math.round((p1.x+p2.x)/2);
  return [{x:mx,y:p1.y},{x:mx,y:p2.y}];
}
// Lane assignment for default-routed vertical runs: buses sharing
// a channel (same layer gap) would all put their vertical at the
// port midpoint and overlap collinearly where their y ranges meet,
// and the horizontal runs to/from that vertical can likewise
// overlap collinearly at a shared port y. Greedy, longest vertical
// first: every candidate lane between the stub ends (so the wire
// never backtracks over a stub) is scored -- vertical spacing
// violation, then horizontal overlap length, then crossings,
// then distance from midpoint -- and the best lane wins.
// User-routed (knob) wires and self-loops are fixed obstacles in
// both orientations: never moved, defaults lane around them.
// Y-disjoint vertical runs may share a lane. Recomputed every
// render, so dragging a block re-lanes its default buses live;
// materialize() freezes the assigned lane into knobs on first
// manual edit.
const LANE=12;
function assignLanes(buses){
  const placedV=[],placedH=[],defs=[];
  for(const b of buses){
    b.laneX=null;
    if(b.a===b.b||(store.knobs[b.key]&&store.knobs[b.key].length)){
      // User wires are fixed obstacles in both orientations.
      // Consecutive collinear segments merge into their union
      // range: a straight-through knob must not split the
      // obstacle (a lane at the knob x would score as no
      // crossing), and a backtracking wire must not shrink it
      // (mergedSegs would do both).
      const q=ortho(b);
      for(let i=0;i<q.length-1;i++){const a=q[i],c=q[i+1];
        if(a.x===c.x&&a.y!==c.y){
          const o={x:a.x,y0:Math.min(a.y,c.y),y1:Math.max(a.y,c.y)};
          const last=placedV[placedV.length-1];
          if(last&&last.x===o.x&&o.y0<=last.y1&&last.y0<=o.y1){
            last.y0=Math.min(last.y0,o.y0);last.y1=Math.max(last.y1,o.y1);
          }else placedV.push(o);
        }else if(a.y===c.y&&a.x!==c.x){
          const o={y:a.y,x0:Math.min(a.x,c.x),x1:Math.max(a.x,c.x)};
          const last=placedH[placedH.length-1];
          if(last&&last.y===o.y&&o.x0<=last.x1&&last.x0<=o.x1){
            last.x0=Math.min(last.x0,o.x0);last.x1=Math.max(last.x1,o.x1);
          }else placedH.push(o);
        }}
      continue;
    }
    const p1=portPos(b,"out"),p2=portPos(b,"in");
    if(p1.y===p2.y){ // straight run: fixed horizontal obstacle,
      // registered now -- in length order it would sort last and
      // earlier lanes would not score overlap against it.
      b.laneX=Math.round((p1.x+p2.x)/2);
      placedH.push({y:p1.y,x0:Math.min(p1.x,p2.x),
                    x1:Math.max(p1.x,p2.x)});
      continue;
    }
    const s1=p1.x+b.outSide*stubLen(b,"out");
    const s2=p2.x+b.inSide*stubLen(b,"in");
    defs.push({b,p1,p2,mx:Math.round((p1.x+p2.x)/2),
      lo:Math.min(s1,s2),hi:Math.max(s1,s2),
      y0:Math.min(p1.y,p2.y),y1:Math.max(p1.y,p2.y)});
  }
  // Horizontal runs a default bus would draw with its vertical
  // at x: port -> lane at the out-port y, lane -> port at the
  // in-port y (one straight run when the ports share a y).
  const horizAt=(d,x)=>d.p1.y===d.p2.y
    ?[{y:d.p1.y,x0:Math.min(d.p1.x,d.p2.x),x1:Math.max(d.p1.x,d.p2.x)}]
    :[{y:d.p1.y,x0:Math.min(d.p1.x,x),x1:Math.max(d.p1.x,x)},
      {y:d.p2.y,x0:Math.min(x,d.p2.x),x1:Math.max(x,d.p2.x)}];
  // Score a candidate lane, lexicographic, lower better:
  // 1. vertical spacing violation vs placed verticals (closed
  //    y test: runs merely touching at an endpoint still lane
  //    apart, else they look joined) -- the original lane rule,
  //    kept first so prior no-vertical-overlap holds;
  // 2. horizontal collinear overlap length vs placed horizontals
  //    at the same y (junction look; moving the vertical trades
  //    length between the two horizontal runs, so a lane near
  //    one end can shrink the overlapping run to nothing);
  // 3. crossings with placed wires (vertical x placed
  //    horizontals + candidate horizontals x placed verticals,
  //    strict interior like the arc-hop test);
  // 4. distance from the port midpoint (stay centred).
  const score=(d,x)=>{
    let vert=0,horiz=0,cross=0;
    for(const o of placedV)
      if(d.y0<=o.y1&&o.y0<=d.y1)
        vert+=Math.max(0,LANE-Math.abs(o.x-x));
    const hs=horizAt(d,x);
    for(const h of hs)for(const o of placedH){
      if(h.y!==o.y)continue;
      horiz+=Math.max(0,Math.min(h.x1,o.x1)-Math.max(h.x0,o.x0));
    }
    if(d.y0<d.y1)for(const o of placedH)
      if(o.y>d.y0&&o.y<d.y1&&x>o.x0&&x<o.x1)cross++;
    for(const h of hs)for(const o of placedV)
      if(o.x>h.x0&&o.x<h.x1&&h.y>o.y0&&h.y<o.y1)cross++;
    return [vert,horiz,cross,Math.abs(x-d.mx)];
  };
  const less=(u,v)=>{for(let i=0;i<u.length;i++){
    if(u[i]!==v[i])return u[i]<v[i];}return false;};
  defs.sort((u,v)=>(v.y1-v.y0)-(u.y1-u.y0)||u.b.i-v.b.i);
  for(const d of defs){
    // Candidate lanes: 1px grid over the channel (coarser only
    // for a very wide channel), plus obstacle endpoints / lane
    // offsets so an exactly-touching, zero-overlap lane is
    // always in the set even off-grid.
    const cand=new Set([d.mx,d.lo,d.hi]);
    const step=Math.max(1,Math.ceil((d.hi-d.lo)/400));
    for(let x=Math.ceil(d.lo);x<=d.hi;x+=step)cand.add(x);
    for(const o of placedH){cand.add(o.x0);cand.add(o.x1);}
    for(const o of placedV){cand.add(o.x-LANE);cand.add(o.x+LANE);}
    let chosen=null,best=null;
    for(const x of cand){
      if(x<d.lo||x>d.hi)continue;
      const sc=score(d,x);
      if(best===null||less(sc,best)){best=sc;chosen=x;}
    }
    if(chosen===null)chosen=Math.max(d.lo,Math.min(d.hi,d.mx));
    d.b.laneX=chosen;
    placedV.push({x:chosen,y0:d.y0,y1:d.y1});
    placedH.push(...horizAt(d,chosen));
  }
}
function busKnobs(b){return store.knobs[b.key]||defaultKnobs(b);}
function materialize(b){if(!store.knobs[b.key])store.knobs[b.key]=defaultKnobs(b);
  return store.knobs[b.key];}
// Orthogonal polyline with source tracking: xk/yk = knob index that
// owns that coordinate (null = port/stub, fixed by block position).
function ortho(b){
  if(window.__ELK_MODE__&&store.elkWires&&store.elkWires[b.key]){
    // ELK section geometry drawn directly: start, bendpoints,
    // end are already straight orthogonal sections. No stub,
    // no knobs, no elbow insertion. Only while its block is
    // being dragged does an endpoint follow the port (adjacent
    // bendpoint y follows, elbow inserted if the run would go
    // diagonal); drag end reroutes through ELK and replaces
    // this geometry wholesale.
    let q=store.elkWires[b.key].map(p=>({x:p.x,y:p.y,xk:null,yk:null}));
    if(dragNode&&(b.a===dragNode||b.b===dragNode)){
      if(b.a===dragNode){const p=portPos(b,"out");q[0]={...q[0],x:p.x,y:p.y};
        if(q.length>2)q[1]={...q[1],y:p.y};}
      if(b.b===dragNode){const p=portPos(b,"in");
        q[q.length-1]={...q[q.length-1],x:p.x,y:p.y};
        if(q.length>2)q[q.length-2]={...q[q.length-2],y:p.y};}
      const r=[q[0]];
      for(let i=1;i<q.length;i++){
        if(q[i].x!==q[i-1].x&&q[i].y!==q[i-1].y)
          r.push({x:q[i].x,y:q[i-1].y,xk:null,yk:null});
        r.push(q[i]);}
      q=r;
    }
    return q.filter((p,i)=>i===0||p.x!==q[i-1].x||p.y!==q[i-1].y);
  }
  const p1=portPos(b,"out"),p2=portPos(b,"in"),ks=busKnobs(b);
  const pts=[{x:p1.x,y:p1.y,xk:null,yk:null},
             {x:p1.x+b.outSide*stubLen(b,"out"),y:p1.y,xk:null,yk:null},
             ...ks.map((k,i)=>({x:k.x,y:k.y,xk:i,yk:i})),
             {x:p2.x+b.inSide*stubLen(b,"in"),y:p2.y,xk:null,yk:null},
             {x:p2.x,y:p2.y,xk:null,yk:null}];
  const q=[pts[0]];
  for(let i=1;i<pts.length;i++){
    const prev=pts[i-1],p=pts[i];
    if(p.x!==prev.x&&p.y!==prev.y)
      q.push({x:p.x,y:prev.y,xk:p.xk,yk:prev.yk});
    q.push(p);
  }
  // Drop zero-length duplicates.
  return q.filter((p,i)=>i===0||p.x!==q[i-1].x||p.y!==q[i-1].y);
}
function pathD(q){return "M"+q.map(p=>p.x+","+p.y).join(" L");}
// Crossing hops: interior intersection of a horizontal segment of
// one bus with a vertical segment of another. Endpoints/knobs are
// excluded by the strict interior test; collinear overlaps and
// same-bus crossings get no hop. The vertical wire hops,
// arc bulging right regardless of travel direction.
// Merge collinear consecutive segments: a default knob lying
// straight-through on a wire (e.g. midpoint knob on a horizontal
// run) is not a bend, so a crossing there is interior, not an
// endpoint -- without merging, the strict-interior test below
// misses it on first render and the arc only appears once a drag
// moves the midpoint off the crossing.
function mergedSegs(q){
  const segs=[];
  for(let i=0;i<q.length-1;i++){
    const a=q[i],c=q[i+1];if(a.x===c.x&&a.y===c.y)continue;
    const last=segs[segs.length-1];
    if(last&&last[1].x===a.x&&last[1].y===a.y&&
       ((last[0].y===last[1].y&&a.y===c.y)||
        (last[0].x===last[1].x&&a.x===c.x)))last[1]=c;
    else segs.push([a,c]);
  }
  return segs;
}
function crossings(buses){
  const out=[],seen=new Set();
  for(const hb of buses)for(const [a,c] of mergedSegs(hb.q)){
    if(a.y!==c.y||a.x===c.x)continue;
    const hx0=Math.min(a.x,c.x),hx1=Math.max(a.x,c.x);
    for(const vb of buses){if(vb===hb)continue;
      for(const [d,e] of mergedSegs(vb.q)){
        if(d.x!==e.x||d.y===e.y)continue;
        const vy0=Math.min(d.y,e.y),vy1=Math.max(d.y,e.y);
        const x=d.x,y=a.y;
        if(x<=hx0||x>=hx1||y<=vy0||y>=vy1)continue;
        const r=Math.min(6,x-hx0,hx1-x,y-vy0,vy1-y);
        if(r<2)continue;
        const key=vb.i+":"+x+","+y;
        if(seen.has(key))continue;seen.add(key);
        out.push({bus:vb.i,x,y,r,dir:e.y>d.y?1:-1});
      }
    }
  }
  return out;
}
// Initial-draw IO port ordering: rearrange ports within each
// block side to minimize wire crossings. Barycenter sweeps (sort
// each side by peer port y, alternating sweep direction) propose
// candidates; pairwise-swap hill-climbing then improves the best.
// Every candidate is scored by actually routing it (lanes +
// ortho) and counting horizontal collinear overlap, then
// interior crossings, total wire length as tie-breaker, and the
// initial alphabetical order is a candidate, so the result is
// never worse than before on either count. Runs once
// per scope and only when the user has not edited that scope:
// saved positions/knobs keep alphabetical (or previously saved)
// port order untouched. The chosen order is persisted in
// store.ports so a reload with saved positions keeps it.
function settleLayout(){
  let dim=null;
  for(let it=0;it<3;it++){
    sizeBlocks(NS,BUSES);
    dim=layout(NS,BUSES);
    let changed=false;
    for(const b of BUSES){const o=b.outSide,i2=b.inSide;chooseSides(b);
      if(b.outSide!==o||b.inSide!==i2)changed=true;}
    if(!changed)break;
  }
  return dim;
}
function countCrossings(buses){
  let n=0;
  for(const hb of buses)for(const [a,c] of mergedSegs(hb.q)){
    if(a.y!==c.y||a.x===c.x)continue;
    const hx0=Math.min(a.x,c.x),hx1=Math.max(a.x,c.x);
    for(const vb of buses){if(vb===hb)continue;
      for(const [d,e] of mergedSegs(vb.q)){
        if(d.x!==e.x||d.y===e.y)continue;
        if(d.x>hx0&&d.x<hx1&&a.y>Math.min(d.y,e.y)&&a.y<Math.max(d.y,e.y))n++;
      }
    }
  }
  return n;
}
// Total collinear horizontal overlap length between different
// buses (same y, x ranges overlapping): reads as a junction, so
// port ordering and lane assignment both minimize it.
function horizOverlap(buses){
  let n=0;
  for(let i=0;i<buses.length;i++)
    for(const [a,c] of mergedSegs(buses[i].q)){
      if(a.y!==c.y||a.x===c.x)continue;
      const x0=Math.min(a.x,c.x),x1=Math.max(a.x,c.x);
      for(let j=i+1;j<buses.length;j++)
        for(const [d,e] of mergedSegs(buses[j].q)){
          if(d.y!==e.y||d.y!==a.y||d.x===e.x)continue;
          n+=Math.max(0,Math.min(x1,Math.max(d.x,e.x))-
                         Math.max(x0,Math.min(d.x,e.x)));
        }
    }
  return n;
}
function evalOrder(order){
  portRank=order;
  const dim=settleLayout();
  assignLanes(BUSES);
  let len=0;
  for(const b of BUSES){b.q=ortho(b);
    for(let i=0;i<b.q.length-1;i++)
      len+=Math.abs(b.q[i+1].x-b.q[i].x)+Math.abs(b.q[i+1].y-b.q[i].y);}
  return {ho:horizOverlap(BUSES),cr:countCrossings(BUSES),len,dim,order:{...order}};
}
function better(u,v){return u.ho<v.ho||(u.ho===v.ho&&
  (u.cr<v.cr||(u.cr===v.cr&&u.len<v.len-0.5)));}
function orderFromLists(){
  const o={};
  for(const n of NS){n.left.forEach((p,i)=>o[p.id]=i);
    n.right.forEach((p,i)=>o[p.id]=i);}
  return o;
}
function barycenterCandidate(order,reverse){
  evalOrder(order);
  const peerY={};
  for(const b of BUSES){
    peerY[b.key+":out"]=portPos(b,"in").y;
    peerY[b.key+":in"]=portPos(b,"out").y;
  }
  const next={...order};
  const blocks=reverse?[...NS].reverse():NS;
  for(const n of blocks)for(const list of [n.left,n.right]){
    [...list].sort((a,b)=>peerY[a.id]-peerY[b.id]||
        order[a.id]-order[b.id]||a.id.localeCompare(b.id))
      .forEach((p,i)=>next[p.id]=i);
  }
  return next;
}
function optimizePorts(){
  portRank=null;settleLayout();
  let best=evalOrder(orderFromLists());
  let cur=best.order;
  for(let sweep=0;sweep<8;sweep++){
    const cand=barycenterCandidate(cur,sweep%2===1);
    const ev=evalOrder(cand);
    if(better(ev,best))best=ev;
    const same=Object.keys(cand).every(k=>cand[k]===cur[k]);
    cur=cand;
    if(same)break;
  }
  // Swap hill-climbing from the best candidate; bounded so a huge
  // design still draws promptly (barycenter result stands).
  const endpoints=BUSES.length*2;
  if(endpoints<=120){
    let evals=0,improved=true;
    while(improved&&evals<400){
      improved=false;
      evalOrder(best.order);
      const lists=[];
      for(const n of NS){lists.push(n.left.map(p=>p.id));
        lists.push(n.right.map(p=>p.id));}
      outer:
      for(const list of lists)for(let i=0;i<list.length;i++)
        for(let j=i+1;j<list.length;j++){
          if(evals>=400)break outer;
          const cand={...best.order};
          const t=cand[list[i]];cand[list[i]]=cand[list[j]];cand[list[j]]=t;
          evals++;
          const ev=evalOrder(cand);
          if(better(ev,best)){best=ev;improved=true;break outer;}
        }
    }
  }
  return best.order;
}
function preparePorts(){
  const sig=storeKey()+"|"+BUSES.map(b=>b.key).join(",");
  if(sig===portCacheKey){if(store.ports)portRank=store.ports;return;}
  portCacheKey=sig;
  const ids=BUSES.flatMap(b=>[b.key+":out",b.key+":in"]);
  if(store.ports&&ids.every(id=>id in store.ports)&&
     Object.keys(store.ports).length===ids.length){
    portRank=store.ports;return;
  }
  if(Object.keys(store.pos).length||Object.keys(store.knobs).length){
    portRank=null;return; // user-edited scope: never reorder
  }
  if(window.__ELK_MODE__){portRank=null;return;} // ELK orders ports
  portRank=optimizePorts();
  store.ports=portRank;saveStore();
}

let elkDoneKey=null,elkBusy=false,elkPending=null;
// ELK owns layout and routing. reroute=false: initial layout,
// ELK orders ports (FIXED_SIDE). reroute=true (block drag end):
// interactive layering/cycle-breaking/node-placement
// with ports FIXED_POS at their adopted y -- ELK cannot route
// with absolute positions pinned (the `fixed` algorithm keeps
// positions but emits no edge sections), interactive mode
// preserves order and relative y and re-layers x. Either way
// the wire geometry stored is the ELK section verbatim.
async function elkLayout(reroute){
  if(typeof ELK==="undefined")return;
  if(elkBusy){elkPending=reroute;return;}
  elkBusy=true;
  try{
    settleLayout();
    const portYOf=p=>store.portY&&p.id in store.portY
      ?store.portY[p.id]:44+p.idx*PITCH+PITCH/2-4;
    const children=NS.map(n=>({id:n.key,x:n.x,y:n.y,
      width:n.w,height:n.h,
      layoutOptions:{"elk.portConstraints":
        reroute?"FIXED_POS":"FIXED_SIDE"},
      ports:[...n.right.map(p=>({id:p.id,x:n.w,y:portYOf(p),
               width:0,height:0,
               layoutOptions:{"elk.port.side":"EAST"}})),
             ...n.left.map(p=>({id:p.id,x:0,y:portYOf(p),
               width:0,height:0,
               layoutOptions:{"elk.port.side":"WEST"}}))]}));
    const edges=BUSES.filter(b=>b.a!==b.b).map(b=>({id:b.key,
      sources:[b.key+":out"],targets:[b.key+":in"]}));
    const opts={"elk.algorithm":"layered","elk.direction":"RIGHT",
        "elk.edgeRouting":"ORTHOGONAL",
        "elk.hierarchyHandling":"INCLUDE_CHILDREN",
        "elk.padding":"[top=40,left=40,bottom=40,right=40]",
        "elk.spacing.nodeNode":"44",
        "elk.layered.spacing.nodeNodeBetweenLayers":"130",
        "elk.spacing.edgeEdge":"12","elk.spacing.edgeNode":"18"};
    if(reroute)Object.assign(opts,{
        "elk.layered.layering.strategy":"INTERACTIVE",
        "elk.layered.cycleBreaking.strategy":"INTERACTIVE",
        "elk.layered.nodePlacement.strategy":"INTERACTIVE"});
    const g=await new ELK().layout({id:"root",children,edges,
      layoutOptions:opts});
    const rank={};
    for(const c of g.children||[]){
      store.pos[c.id]={x:Math.round(c.x),y:Math.round(c.y)};
      const sides={EAST:[],WEST:[]};
      for(const p of c.ports||[])
        sides[p.x>=c.width/2?"EAST":"WEST"].push(p);
      for(const k in sides)sides[k].sort((a,b)=>a.y-b.y)
        .forEach((p,i)=>rank[p.id]=i);
    }
    // Wire geometry = ELK section verbatim (start, bendpoints,
    // end): straight orthogonal sections, drawn directly.
    store.elkWires={};store.portY={};store.knobs={};
    for(const e of g.edges||[]){
      const sec=(e.sections||[])[0];if(!sec)continue;
      const pts=[sec.startPoint,...(sec.bendPoints||[]),
                 sec.endPoint]
        .map(p=>({x:Math.round(p.x),y:Math.round(p.y)}));
      store.elkWires[e.id]=pts.filter((p,i)=>
        i===0||p.x!==pts[i-1].x||p.y!==pts[i-1].y);
      // Adopt ELK port y (relative to block) from the section
      // endpoints so the editor port sits where ELK routed.
      const b=BUSES.find(b=>b.key===e.id);
      if(b&&store.pos[b.a])
        store.portY[e.id+":out"]=pts[0].y-store.pos[b.a].y;
      if(b&&store.pos[b.b])
        store.portY[e.id+":in"]=pts[pts.length-1].y-store.pos[b.b].y;
    }
    if(Object.keys(rank).length){store.ports=rank;portRank=rank;}
    elkDoneKey=storeKey();saveStore();render();
  }catch(err){console.error("ELK layout failed",err);}
  elkBusy=false;
  if(elkPending!==null){const r=elkPending;elkPending=null;elkLayout(r);}
}
const SVGNS="http://www.w3.org/2000/svg";
function el(name,attrs,parent){const e=document.createElementNS(SVGNS,name);
  for(const k in attrs)e.setAttribute(k,attrs[k]);
  if(parent)parent.appendChild(e);return e;}
function svgPoint(ev){const svg=document.getElementById("svg");
  const r=svg.getBoundingClientRect();
  return {x:ev.clientX-r.left,y:ev.clientY-r.top};}
function render(){
  loadStore();
  NS=nodes(); BUSES=[];
  D.buses.forEach((b,idx)=>{
    const a=nodeOf(b.from,NS),c=nodeOf(b.to,NS);
    if(a&&c)BUSES.push({...b,a:a.key,b:c.key,na:a,nb:c,i:BUSES.length,
      outSide:1,inSide:-1,
      key:b.from+">"+b.to+":"+b.caller+">"+b.method+"#"+idx});
  });
  // Initial draw of an unedited scope: rearrange IO ports to
  // minimize crossings (once; cached/persisted thereafter).
  preparePorts();
  if(window.__ELK_MODE__&&elkDoneKey!==storeKey()&&
     !(store.elkWires&&Object.keys(store.elkWires).length))
    elkLayout(Object.keys(store.pos).length>0);
  // Sides depend on positions, sizes on sides: iterate to fixpoint
  // (saved positions are stable, so this settles in <=2 passes).
  const dim=settleLayout();
  const svg=document.getElementById("svg");
  svg.setAttribute("width",dim.w);svg.setAttribute("height",dim.h);
  svg.innerHTML="";
  document.getElementById("crumb").textContent=
    D.title+(prefix?" / "+prefix:"")+" — "+NS.length+" blocks, "+BUSES.length+" buses";
  if(!window.__ELK_MODE__)assignLanes(BUSES);
  for(const b of BUSES)b.q=ortho(b);
  for(const b of BUSES)
    el("path",{class:"bus"+(selBus===b.i?" sel":""),d:pathD(b.q)},svg);
  // Arc hops over crossings, above all wires, below hit/labels.
  for(const h of crossings(BUSES)){
    el("path",{class:"hopgap",
      d:"M"+h.x+","+(h.y-h.r)+" L"+h.x+","+(h.y+h.r)},svg);
    el("path",{class:"hop"+(selBus===h.bus?" sel":""),
      d:"M"+h.x+","+(h.y-h.r*h.dir)+" A"+h.r+","+h.r+" 0 0 "+
        (h.dir>0?1:0)+" "+h.x+","+(h.y+h.r*h.dir)},svg);
  }
  for(const b of BUSES){
    const q=b.q;
    const hit=el("path",{class:"bushit",d:pathD(q)},svg);
    hit.addEventListener("pointerdown",ev=>startSegDrag(ev,b));
    hit.addEventListener("dblclick",ev=>{ev.preventDefault();addKnob(ev,b);});
    hit.addEventListener("click",ev=>{if(!dragMoved)pickBus(b.i);});
    // Label on longest segment.
    let best=0,bl=-1;
    for(let i=0;i<q.length-1;i++){const l=Math.abs(q[i+1].x-q[i].x)+Math.abs(q[i+1].y-q[i].y);
      if(l>bl){bl=l;best=i;}}
    const t=el("text",{class:"buslbl",
      x:(q[best].x+q[best+1].x)/2,y:(q[best].y+q[best+1].y)/2-4},svg);
    t.textContent=b.caller+" → "+b.method;
    t.addEventListener("click",()=>pickBus(b.i));
    if(selBus===b.i&&!window.__ELK_MODE__){
      busKnobs(b).forEach((k,ki)=>{
        const c=el("circle",{class:"knob",cx:k.x,cy:k.y,r:5.5},svg);
        c.addEventListener("pointerdown",ev=>startKnobDrag(ev,b,ki));
        c.addEventListener("contextmenu",ev=>{ev.preventDefault();removeKnob(b,ki);});
      });
    }
  }
  for(const n of NS){
    const g=el("g",{class:"block"+(sel===n.key?" sel":"")},svg);
    el("rect",{x:n.x,y:n.y,width:n.w,height:n.h,rx:6},g);
    const t1=el("text",{x:n.x+n.w/2,y:n.y+18},g);
    t1.textContent=n.label+(n.group?" ▸":"");
    const t2=el("text",{class:"ty",x:n.x+n.w/2,y:n.y+33},g);
    t2.textContent=n.ty;
    n.left.forEach((p,i)=>{
      const y=window.__ELK_MODE__&&store.portY&&p.id in store.portY?n.y+store.portY[p.id]:n.y+44+i*PITCH+PITCH/2-4;
      el("circle",{class:"port",cx:n.x,cy:y,r:3},g);
      const t=el("text",{class:"io iol",x:n.x+7,y:y+3.5},g);t.textContent=p.label;});
    n.right.forEach((p,i)=>{
      const y=window.__ELK_MODE__&&store.portY&&p.id in store.portY?n.y+store.portY[p.id]:n.y+44+i*PITCH+PITCH/2-4;
      el("circle",{class:"port",cx:n.x+n.w,cy:y,r:3},g);
      const t=el("text",{class:"io ior",x:n.x+n.w-7,y:y+3.5},g);t.textContent=p.label;});
    g.addEventListener("pointerdown",ev=>startBlockDrag(ev,n));
    g.addEventListener("dblclick",ev=>{ev.preventDefault();drill(n.key);});
    if(n.group||n.comps.length>1){
      const btn=el("g",{class:"expand"},g);
      el("rect",{x:n.x+n.w-22,y:n.y+4,width:18,height:18,rx:3},btn);
      const bt=el("text",{x:n.x+n.w-13,y:n.y+18},btn);bt.textContent="▸";
      btn.addEventListener("pointerdown",ev=>{ev.preventDefault();ev.stopPropagation();drill(n.key);});
    }
  }
}
let dragMoved=false;
function beginDrag(ev,apply,done){
  ev.preventDefault();ev.stopPropagation();
  const start=svgPoint(ev);dragMoved=false;
  drag={start,apply,done};
}
window.addEventListener("pointermove",ev=>{
  if(!drag)return;
  const p=svgPoint(ev),dx=p.x-drag.start.x,dy=p.y-drag.start.y;
  if(Math.abs(dx)+Math.abs(dy)>2)dragMoved=true;
  drag.apply(dx,dy,p);render();
});
window.addEventListener("pointerup",()=>{
  if(!drag)return;const d=drag;drag=null;dragNode=null;
  if(d.done)d.done();saveStore();render();
  setTimeout(()=>dragMoved=false,0);
});
let lastTap={key:null,t:0};
function startBlockDrag(ev,n){
  const ox=n.x,oy=n.y;dragNode=n.key;
  beginDrag(ev,(dx,dy)=>{store.pos[n.key]={x:Math.round(ox+dx),y:Math.round(oy+dy)};},
    ()=>{if(!dragMoved){
           const now=Date.now();
           if(lastTap.key===n.key&&now-lastTap.t<450&&(n.group||n.comps.length>1)){
             lastTap={key:null,t:0};drill(n.key);
           }else{lastTap={key:n.key,t:now};pick(n.key);}
         }else if(window.__ELK_MODE__)elkLayout(true);});
}
function startKnobDrag(ev,b,ki){
  if(ev.altKey||ev.button===2){removeKnob(b,ki);return;}
  const ks=materialize(b),ox=ks[ki].x,oy=ks[ki].y;
  selBus=b.i;
  beginDrag(ev,(dx,dy)=>{ks[ki]={x:Math.round(ox+dx),y:Math.round(oy+dy)};});
}
function removeKnob(b,ki){
  const ks=materialize(b);ks.splice(ki,1);
  if(!ks.length)delete store.knobs[b.key];
  saveStore();render();
}
function nearestSeg(q,p){
  let best=0,bd=1e18;
  for(let i=0;i<q.length-1;i++){
    const a=q[i],c=q[i+1];
    const mx=(a.x+c.x)/2,my=(a.y+c.y)/2;
    // Distance to segment (axis-aligned).
    const dx=Math.max(Math.min(a.x,c.x)-p.x,0,p.x-Math.max(a.x,c.x));
    const dy=Math.max(Math.min(a.y,c.y)-p.y,0,p.y-Math.max(a.y,c.y));
    const d=dx*dx+dy*dy;
    if(d<bd){bd=d;best=i;}
  }
  return best;
}
function addKnob(ev,b){
  if(window.__ELK_MODE__)return; // geometry is ELK's
  const p=svgPoint(ev),ks=materialize(b),q=ortho(b);
  const seg=nearestSeg(q,p);
  // Insertion index = knobs owning coordinates up to this segment.
  let ins=0;
  for(let i=0;i<=seg;i++){
    if(q[i].xk!==null)ins=Math.max(ins,q[i].xk+1);
    if(q[i].yk!==null)ins=Math.max(ins,q[i].yk+1);
  }
  ks.splice(ins,0,{x:Math.round(p.x),y:Math.round(p.y)});
  selBus=b.i;saveStore();render();
}
function startSegDrag(ev,b){
  selBus=b.i;sel=null;
  if(window.__ELK_MODE__)return; // geometry is ELK's; click selects
  const p=svgPoint(ev);
  let q=ortho(b),seg=nearestSeg(q,p);
  const a=q[seg],c=q[seg+1],horiz=a.y===c.y;
  // Materialize default knobs so the segment has owners to move;
  // stub legs (port-owned) get a jog pair instead.
  const ks=materialize(b);
  q=ortho(b);seg=nearestSeg(q,p);
  const a2=q[seg],c2=q[seg+1];
  const owners=new Set();
  if(horiz){if(a2.yk!==null)owners.add(a2.yk);if(c2.yk!==null)owners.add(c2.yk);}
  else{if(a2.xk!==null)owners.add(a2.xk);if(c2.xk!==null)owners.add(c2.xk);}
  if(!owners.size){
    // Stub leg: insert jog knobs at stub end so it can slide
    // (stub length / height adjustable, WHAT stub rule).
    const ins=seg===0?0:ks.length;
    const p1=portPos(b,"out"),p2=portPos(b,"in");
    const sx=horiz?(seg===0?p1.x+b.outSide*stubLen(b,"out"):p2.x+b.inSide*stubLen(b,"in")):a2.x;
    ks.splice(ins,0,{x:Math.round(sx),y:Math.round(a2.y)},
                    {x:Math.round(sx),y:Math.round(c2.y)});
    owners.add(ins);owners.add(ins+1);
  }
  const orig=[...owners].map(i=>({i,x:ks[i].x,y:ks[i].y}));
  beginDrag(ev,(dx,dy)=>{
    for(const o of orig)
      ks[o.i]=horiz?{x:o.x,y:Math.round(o.y+dy)}:{x:Math.round(o.x+dx),y:o.y};
  });
  render();
}
function pick(key){
  sel=key;selBus=null;render();
  const n=NS.find(n=>n.key===key);if(!n)return;
  let h="<h2>"+key+"</h2>";
  for(const c of n.comps){
    h+="<h3>"+c.scope+" : "+c.type+" ("+c.synth+")</h3>";
    for(const cls of ["state","pending","next","caller","config","probe","latency","ghost"]){
      const fs=c.fields.filter(f=>f.class===cls);
      if(fs.length)h+="<h3>"+cls+"</h3><ul>"+fs.map(f=>
        "<li><b>"+f.name+"</b>"+(f.leaves?"<br>"+f.leaves:"")+"</li>").join("")+"</ul>";
    }
    if(c.probes.length)h+="<h3>probes</h3><ul>"+c.probes.map(p=>
      "<li>"+p.name+" ["+p.layer+"] "+p.type+"</li>").join("")+"</ul>";
  }
  document.getElementById("side").innerHTML=h;
}
function pickBus(i){
  selBus=i;sel=null;render();
  const b=BUSES[i];if(!b)return;
  document.getElementById("side").innerHTML=
    "<h2>Bus "+b.caller+" → "+b.method+"</h2>"+
    "<p>"+byId[b.from].scope+" → "+byId[b.to].scope+"</p>"+
    (b.contract?"<p>contract: "+b.contract+"</p>":"")+
    "<h3>args</h3><p>"+(b.args||"(none)")+"</p>"+
    "<h3>ret</h3><p>"+(b.rets||"(none)")+"</p>"+
    (window.__ELK_MODE__
      ?"<p>ELK-routed: drag a block, wires reroute on drop.</p>"
      :"<p>Knobs shown: drag to move, alt/right-click removes, "+
       "double-click wire adds, drag segment slides it.</p>");
}
function drill(key){
  const n=NS.find(n=>n.key===key);
  if(n&&(n.group||n.comps.length>1)){prefix=key;sel=null;selBus=null;render();}
  else pick(key);
}
function up(){prefix=prefix.includes(".")?prefix.slice(0,prefix.lastIndexOf(".")):"";
  sel=null;selBus=null;render();}
render();
</script></body></html>
"##;
