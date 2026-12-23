//! ratchet-pipeline demo harness: the ratchet-stdlib pipeline design
//! (fetch -> decode -> execute -> retire, with redirect) running the
//! stdlib demo program for 64 ticks.
//!
//! Writes build/design.kdb (hierarchy for WHAT) and build/dump.fst
//! (waveform); WHAT adopts both automatically after `make sim`.
//! Adapted from ratchet's crates/ratchet-kdb/examples/pipeline_kdb.rs.
//!
//! Note: the ratchet driver check is not run in the browser
//! (syntactic checks only); the driver stays native/CI. See
//! docs/ratchet-backend.md in the WHAT repo.

use ratchet::Sim;
use ratchet_stdlib::pipeline::{demo_program, TopPipelineCL};

fn main() {
    std::fs::create_dir_all("build").expect("create build/");
    let mut sim = Sim::new();
    let top = TopPipelineCL::construct(&mut sim, demo_program());
    sim.elaborate().expect("pipeline elaborates");

    let kdb_path = "build/design.kdb";
    ratchet_kdb::write_kdb(&sim, "pipeline", kdb_path).expect("write kdb");

    let fst_path = "build/dump.fst";
    sim.trace_fst(fst_path).expect("trace starts");
    sim.tick_reset();
    for _ in 0..64 {
        sim.tick();
    }
    let signals = sim.trace_signal_count().unwrap_or(0);
    sim.trace_finish().expect("trace finishes");

    // Final architectural state, read back through the component
    // handles: fetch pc, and the retire sink's halted/count.
    let top = top.borrow();
    let pc = top.fetch.borrow().pc;
    let (halted, retired) = {
        let sink = top.sink.borrow();
        (sink.halted, sink.count)
    };
    println!("pipeline: 64 ticks, pc={pc} halted={halted} retired={retired}");

    let kdb_len = std::fs::metadata(kdb_path).map(|m| m.len()).unwrap_or(0);
    let fst_len = std::fs::metadata(fst_path).map(|m| m.len()).unwrap_or(0);
    println!("{kdb_path}: {kdb_len} bytes");
    println!("{fst_path}: {fst_len} bytes, {signals} signals");
}
