//! Latency-annotated FPU example (spec latency): the same pure
//! compute functions simulate cycle-exact in CL (tick-boundary
//! advance) and declare the contract a synth substitution
//! (pipelined / iterative FP unit) must meet. E-class ready:
//! accept ready is registered queue state, resp held until
//! consumed. Float compute is non-synth: div 10 pipelined / sqrt 20
//! multicycle matches no stdlib unit contract (FpDivSqrtCL
//! is f32 28 / f64 57 multicycle, substituted through the
//! autosynth registry on exact match), so SV emission
//! refuses by default and emits a NON-SYNTHESIZABLE
//! simulation model (same cycle contract/function, real
//! arithmetic at accept, packed 64-bit f64 ports) only
//! under EmitConfig::latency_sim_model(true).

use ratchet::{cl_component, cl_impl};

#[cl_component]
pub struct FpuLatencyCL {
    #[state(default = 0)]
    pub dummy: u64,
}

impl FpuLatencyCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl FpuLatencyCL {
    /// Pipelined divide: accept every cycle, resp +10.
    #[latency(10, pipelined)]
    pub fn div(&self, a: f64, b: f64) -> f64 {
        a / b
    }
    /// Multicycle sqrt: busy 20 cycles, one at a time.
    #[latency(20, multicycle)]
    pub fn sqrt(&self, a: f64) -> f64 {
        a.sqrt()
    }
}
