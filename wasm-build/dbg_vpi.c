/*
 * dbg_vpi.c — S4/S5 live-pause spike module for the WHAT debugger.
 *
 * S4 (proven 2026-12-10): registers a cbStartOfSimulation callback and a
 * cbAfterDelay callback; each prints a DBG_VPI marker with the
 * current sim time. No host needed.
 *
 * TIME UNIT (corrected 2026-12-10): VPI vpiSimTime is in PICOSECONDS for
 * this design (timescale 1ns/1ps; the precision unit is 1ps). All pause
 * times below are therefore in ps: 1,000,000 ps = 1000 ns. An earlier
 * revision used 1000/2000/3000, which fired at 1/2/3 ns during reset —
 * that is why the first S5 value reads looked "stale" (they were correct
 * for t=1ns: reg_pc=0, count_instr=0, cpu_state=64/fetch).
 *
 * S5: the delay callback is now a PAUSE. It reads the sim time and
 * soc_tb.cpu.reg_pc via vpi_get_value, writes them into a SharedArrayBuffer
 * ring (owned by the host, outside WASM linear memory), and blocks in an
 * EM_JS Atomics.wait until the host sends RESUME or ABORT. Design (b2)
 * from the VPI grill (O-3a): no -pthread, SAB lives outside WASM memory,
 * VPI C code reaches it through EM_JS helpers. No $stop/vpiStop anywhere
 * (O-5: banned as the pause mechanism).
 *
 * Ring layout (Int32Array over the SAB):
 *   [0] control: 0=idle, 1=resume-requested, 2=paused (values ready),
 *       3=abort-requested
 *   [1] cmd: reserved (1=RESUME, mirrors control)
 *   [2] paused sim time, ps (low 32 bits)
 *   [3] reg_pc value at the pause
 *   [4] seq (monotonic pause counter)
 *
 * Pause points: t=1000, 2000, 3000 ns (the callback re-arms itself with
 * cbAfterDelay(1000000) after each RESUME, up to 3 pauses). If no SAB is
 * posted by the host, the wait is a no-op and the callback fires once
 * without re-arming (S4 behaviour preserved).
 *
 * Static linking (S4 finding, VPI grill O-2): this file does NOT define
 * its own vlog_startup_routines[] — wasm-ld rejects a second table
 * (duplicate symbol with sys_table.o). dbg_startup() is non-static and
 * is listed in vpi/sys_table.c's combined table (scratch-tree edit).
 * vvp's vpip_load_module("system") iterates that table (VeriSim patch).
 */
#include <stdio.h>
#include <stdlib.h>
#include "vpi_user.h"

#ifdef __EMSCRIPTEN__
#include <emscripten.h>

/* SAB ring accessors (b2 EM_JS glue). The SAB is posted by the host and
 * stored on globalThis.__dbg_sab before callMain. All ring writes use
 * Atomics.store so the host never sees a torn or reordered frame. */
EM_JS(int, dbg_sab_present_js, (), {
  return (typeof globalThis.__dbg_sab !== 'undefined' &&
          globalThis.__dbg_sab) ? 1 : 0;
});

EM_JS(void, dbg_ring_write_js, (int idx, int val), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return;
  Atomics.store(new Int32Array(sab), idx, val);
});

EM_JS(void, dbg_ring_notify_js, (), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return;
  Atomics.notify(new Int32Array(sab), 0, 1);
});

/* Block while control == 2 (paused); return the control value the host
 * set (1 = resume, 3 = abort). Returns 0 if no SAB was posted. */
EM_JS(int, dbg_wait_js, (), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return 0;
  var c = new Int32Array(sab);
  Atomics.wait(c, 0, 2);
  return Atomics.load(c, 0);
});

/* F3 (2026-12-10, mechanism corrected after a failed first attempt):
 * diagnostic prints are gated behind the `globalThis.__dbg_diag` flag,
 * read fresh on every print. Default: OFF (undefined -> falsy), so the
 * client's sim-output panel shows only program output. The host sets
 * `globalThis.__dbg_diag = 1` before callMain to re-enable them
 * (Node: in the driver, before importing vvp.js; `run_stage.mjs` also
 * forwards the `DBG_VPI_DIAG` env var to this flag in its vvp stage;
 * browser: the host sets it before starting the sim).
 * First attempt used getenv("DBG_VPI_DIAG") — DEAD in this build, proven
 * by experiment: a flag-on run printed 0 DBG_VPI lines. In Emscripten
 * 6.0.0 MODULARIZE/ES6, `ENV` is a closure-scoped `{}` in the generated
 * JS, never fed from process.env or Module.ENV, so getenv() can only see
 * the hardcoded defaults (USER, LOGNAME, PATH, PWD, HOME, LANG, _).
 * globalThis is the channel the module already uses (`__dbg_sab`), so
 * the flag rides the same host->module path, works in the no-SAB batch
 * path, and needs no protocol change. Why not a plusarg or a ring slot:
 * this Icarus build exposes neither plusargs nor argv to VPI (no
 * vpiPlusArg/vpiArgv anywhere in the tree), and all 64 ring slots
 * [0..63] are already assigned in the consolidated protocol (O-06/O-02:
 * [54] pc-cb count, [55] count_instr, [56] mem-cb count, [57..63] poke
 * protocol). */
EM_JS(int, dbg_diag_enabled_js, (), {
  return (typeof globalThis.__dbg_diag !== 'undefined' &&
          globalThis.__dbg_diag) ? 1 : 0;
});
#else
static int dbg_sab_present_js(void) { return 0; }
static void dbg_ring_write_js(int idx, int val) { (void)idx; (void)val; }
static void dbg_ring_notify_js(void) {}
static int dbg_wait_js(void) { return 0; }
/* Native builds have a real environment, so getenv works there and is
 * kept as the flag channel for native spike runs. */
static int dbg_diag_enabled_js(void) {
    const char *d = getenv("DBG_VPI_DIAG");
    return (d != NULL && d[0] != '\0' && d[0] != '0') ? 1 : 0;
}
#endif

#define DBG_MAX_PAUSES 3

/* F3: diagnostic prints are gated by dbg_diag_enabled(), which reads the
 * host flag fresh on every print (see dbg_diag_enabled_js above). The
 * reads are cheap and the prints are rare (a handful per run), so there
 * is no caching to go stale. The one print that stays always-on is the
 * "no handle" WARNING in dbg_delay_cb: it means the pause mechanism
 * itself is broken. */
static int dbg_diag_enabled(void) { return dbg_diag_enabled_js() != 0; }

static int dbg_pause_count = 0;

static PLI_INT32 dbg_start_cb(p_cb_data cb)
{
    s_vpi_time t;
    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    if (dbg_diag_enabled())
        vpi_printf("DBG_VPI: start of simulation, time=%u\n",
                   (unsigned)t.low);
    return 0;
}

static PLI_INT32 dbg_delay_cb(p_cb_data cb);

static PLI_INT32 dbg_rws_cb(p_cb_data cb)
{
    /* Diagnostic: same reads, different callback reason (cbReadWriteSynch,
     * absolute time). If these are correct while the cbAfterDelay reads
     * are reset-era values, the issue is the callback region. */
    s_vpi_time t;
    vpiHandle h, hi, hs;
    s_vpi_value v, vi, vs;
    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    h = vpi_handle_by_name("soc_tb.cpu.reg_pc", NULL);
    hi = vpi_handle_by_name("soc_tb.cpu.count_instr", NULL);
    hs = vpi_handle_by_name("soc_tb.cpu.cpu_state", NULL);
    v.format = vpiIntVal; vi.format = vpiIntVal; vs.format = vpiIntVal;
    if (h) vpi_get_value(h, &v);
    if (hi) vpi_get_value(hi, &vi);
    if (hs) vpi_get_value(hs, &vs);
    if (dbg_diag_enabled())
        vpi_printf("DBG_VPI: rws-diag time=%u reg_pc=%d count_instr=%d cpu_state=%d\n",
                   (unsigned)t.low,
                   h ? (int)v.value.integer : -99,
                   hi ? (int)vi.value.integer : -99,
                   hs ? (int)vs.value.integer : -99);
    /* Scope enumeration: what does the cpu scope actually contain, and
     * what does the reg_pc handle point at? */
    {
        vpiHandle scope = vpi_handle_by_name("soc_tb.cpu", NULL);
        vpiHandle it, sig;
        int n = 0;
        if (scope) {
            if (dbg_diag_enabled())
                vpi_printf("DBG_VPI: enum scope soc_tb.cpu type=%d name=%s fullname=%s\n",
                           (int)vpi_get(vpiType, scope),
                           vpi_get_str(vpiName, scope),
                           vpi_get_str(vpiFullName, scope));
            it = vpi_iterate(vpiReg, scope);
            while (it && (sig = vpi_scan(it)) && n < 8) {
                s_vpi_value sv;
                sv.format = vpiIntVal;
                vpi_get_value(sig, &sv);
                if (dbg_diag_enabled())
                    vpi_printf("DBG_VPI: enum reg %s = %d (type %d)\n",
                               vpi_get_str(vpiName, sig),
                               (int)sv.value.integer,
                               (int)vpi_get(vpiType, sig));
                n++;
            }
        }
        if (h) {
            if (dbg_diag_enabled())
                vpi_printf("DBG_VPI: enum handle reg_pc: type=%d name=%s fullname=%s size=%d\n",
                           (int)vpi_get(vpiType, h),
                           vpi_get_str(vpiName, h),
                           vpi_get_str(vpiFullName, h),
                           (int)vpi_get(vpiSize, h));
        }
    }
    return 0;
}

static void dbg_arm_rws(unsigned when)
{
    s_cb_data cb;
    static s_vpi_time t1000, t2000, t3000;
    s_vpi_time *tp = (when == 1000000) ? &t1000 : (when == 2000000) ? &t2000 : &t3000;
    tp->type = vpiSimTime;
    tp->low = when;
    tp->high = 0;
    cb.reason = cbReadWriteSynch;
    cb.cb_rtn = dbg_rws_cb;
    cb.obj = NULL;
    cb.time = tp;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
}

static void dbg_arm_delay(void)
{
    s_cb_data cb;
    static s_vpi_time delay;
    delay.type = vpiSimTime;
    delay.low = 1000000; /* 1000000 ps = 1000 ns after current sim time */
    delay.high = 0;
    cb.reason = cbAfterDelay;
    cb.cb_rtn = dbg_delay_cb;
    cb.obj = NULL;
    cb.time = &delay;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
}

static PLI_INT32 dbg_delay_cb(p_cb_data cb)
{
    s_vpi_time t;
    int pc = 0;
    int cmd;

    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    if (dbg_diag_enabled())
        vpi_printf("DBG_VPI: after-delay marker, time=%u\n",
                   (unsigned)t.low);

    /* O-7: read a live value while paused, through VPI (not FST).
     * The read runs unconditionally (before the SAB check) so the
     * value path is exercised in S4/native runs too. */
    {
        vpiHandle h = vpi_handle_by_name("soc_tb.cpu.reg_pc", NULL);
        if (h) {
            s_vpi_value v;
            s_vpi_value vh;
            s_vpi_value vb;
            vpiHandle hn;
            s_vpi_value vn;
            v.format = vpiIntVal;
            vpi_get_value(h, &v);
            pc = (int)v.value.integer;
            /* Diagnostic: same handle, other formats + sibling signals. */
            vh.format = vpiHexStrVal;
            vpi_get_value(h, &vh);
            vb.format = vpiBinStrVal;
            vpi_get_value(h, &vb);
            hn = vpi_handle_by_name("soc_tb.cpu.reg_next_pc", NULL);
            vn.format = vpiIntVal;
            if (hn) vpi_get_value(hn, &vn);
            if (dbg_diag_enabled())
                vpi_printf("DBG_VPI: diag size=%d intval=%d hex=%s bin=%s next=%d\n",
                           (int)vpi_get(vpiSize, h), (int)v.value.integer,
                           vh.value.str ? vh.value.str : "?",
                           vb.value.str ? vb.value.str : "?",
                           hn ? (int)vn.value.integer : -99);
            /* Second diagnostic: other signals in the same callback. */
            {
                vpiHandle hc = vpi_handle_by_name("soc_tb.clk", NULL);
                vpiHandle hi = vpi_handle_by_name("soc_tb.cpu.count_instr", NULL);
                vpiHandle hs = vpi_handle_by_name("soc_tb.cpu.cpu_state", NULL);
                s_vpi_value vc, vi, vs;
                vc.format = vpiIntVal; vi.format = vpiIntVal; vs.format = vpiIntVal;
                if (hc) vpi_get_value(hc, &vc);
                if (hi) vpi_get_value(hi, &vi);
                if (hs) vpi_get_value(hs, &vs);
                if (dbg_diag_enabled())
                    vpi_printf("DBG_VPI: diag2 clk=%d count_instr=%d cpu_state=%d (handles %d %d %d)\n",
                               hc ? (int)vc.value.integer : -99,
                               hi ? (int)vi.value.integer : -99,
                               hs ? (int)vs.value.integer : -99,
                               hc != NULL, hi != NULL, hs != NULL);
            }
        } else {
            vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.cpu.reg_pc\n");
            pc = -1;
        }
    }

    if (!dbg_sab_present_js()) {
        /* S4 behaviour: no host, no wait, no re-arm. */
        return 0;
    }

    dbg_pause_count++;
    /* Values first, control=2 last, then notify (host reads on 2). */
    dbg_ring_write_js(2, (int)t.low);
    dbg_ring_write_js(3, pc);
    dbg_ring_write_js(4, dbg_pause_count);
    dbg_ring_write_js(0, 2);
    dbg_ring_notify_js();
    if (dbg_diag_enabled())
        vpi_printf("DBG_VPI: paused at time=%u pc=0x%08x seq=%d\n",
                   (unsigned)t.low, (unsigned)pc, dbg_pause_count);

    cmd = dbg_wait_js();

    vpi_get_time(NULL, &t);
    if (dbg_diag_enabled())
        vpi_printf("DBG_VPI: wait returned cmd=%d, time now=%u\n",
                   cmd, (unsigned)t.low);

    if (cmd == 3) {
        if (dbg_diag_enabled())
            vpi_printf("DBG_VPI: ABORT received, finishing simulation\n");
        vpi_control(vpiFinish);
        return 0;
    }

    /* RESUME (cmd 1, or 0 if the wait was somehow skipped). */
    if (dbg_pause_count < DBG_MAX_PAUSES) {
        dbg_arm_delay();
    }
    return 0;
}

void dbg_startup(void)
{
    s_cb_data cb;

    cb.reason = cbStartOfSimulation;
    cb.cb_rtn = dbg_start_cb;
    cb.obj = NULL;
    cb.time = NULL;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);

    dbg_arm_delay();
    dbg_arm_rws(1000000);
    dbg_arm_rws(2000000);
    dbg_arm_rws(3000000);

    if (dbg_diag_enabled())
        vpi_printf("DBG_VPI: startup routines registered\n");
}
