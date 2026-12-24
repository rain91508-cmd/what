//! ratchet-picorv32 batch harness: run the model (src/model.rs)
//! to completion under wasirun (`make sim`), writing
//! build/design.kdb + build/dump.fst. This binary contains no
//! debug code; `make debug` builds src/debug_main.rs instead as
//! build/sim-debug.wasm. Batch behaviour is identical either way:
//! both binaries share src/model.rs unchanged.

mod model;

use model::{load_firmware, SocCL};
use ratchet::Sim;

fn main() {
    let trace = std::env::args().any(|a| a == "--trace");
    std::fs::create_dir_all("build").expect("create build/");
    let memory = load_firmware("build/firmware.hex");
    let mut sim = Sim::new();
    let top = SocCL::construct(&mut sim, memory);
    sim.elaborate().expect("soc elaborates");

    let kdb_path = "build/design.kdb";
    ratchet_kdb::write_kdb(&sim, "soc_tb", kdb_path).expect("write kdb");

    let fst_path = "build/dump.fst";
    sim.trace_fst(fst_path).expect("trace starts");
    // No tick_reset: state defaults are the reset state and the
    // deposited firmware in tb.code must survive.
    let (cpu, tb) = {
        let top = top.borrow();
        (top.cpu.clone(), top.tb.clone())
    };
    let mut cycles: u64 = 0;
    let mut uart_printed = 0usize;
    loop {
        sim.tick();
        cycles += 1;
        // UART output as it arrives, like $write in soc_tb.
        {
            let tb = tb.borrow();
            let len = tb.uart_len as usize;
            if len > uart_printed {
                print!("{}", String::from_utf8_lossy(&tb.uart[uart_printed..len]));
                uart_printed = len;
            }
        }
        let (done, trap, resetn) = {
            let tb = tb.borrow();
            (tb.done, cpu.borrow().trap, tb.resetn)
        };
        if trace {
            let c = cpu.borrow();
            let t = tb.borrow();
            println!(
                "TRACE {cycles} state={:02x} pc={:08x} valid={} instr={} addr={:08x} wstrb={:x} wdata={:08x} ready={} rdata={:08x} trap={} count_instr={}",
                c.cpu_state,
                c.reg_pc,
                c.mem_valid as u8,
                c.mem_instr as u8,
                c.mem_addr,
                c.mem_wstrb,
                c.mem_wdata,
                t.mem_ready as u8,
                t.mem_rdata,
                c.trap as u8,
                c.count_instr,
            );
        }
        if done {
            println!("\nDONE: program signalled completion");
            break;
        }
        if resetn && trap {
            println!("\nCPU TRAP: illegal instruction or misaligned access");
            break;
        }
        if cycles >= 200_000 {
            println!("\nTIMEOUT: program did not finish");
            break;
        }
    }
    let signals = sim.trace_signal_count().unwrap_or(0);
    sim.trace_finish().expect("trace finishes");
    let c = cpu.borrow();
    println!(
        "picorv32: {cycles} cycles, pc={:#010x} count_instr={} count_cycle={}",
        c.reg_pc, c.count_instr, c.count_cycle
    );
    let kdb_len = std::fs::metadata(kdb_path).map(|m| m.len()).unwrap_or(0);
    let fst_len = std::fs::metadata(fst_path).map(|m| m.len()).unwrap_or(0);
    println!("{kdb_path}: {kdb_len} bytes");
    println!("{fst_path}: {fst_len} bytes, {signals} signals");
}
