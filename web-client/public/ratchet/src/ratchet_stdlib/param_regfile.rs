//! Const-generic register file example (spec §1): entry
//! width and depth are const generic parameters passed
//! individually; a runtime value dispatches over a declared set
//! with `ratchet::specialize!` at construct. There is no cfg
//! record (retired v0.22); enum/table/value config would be plain
//! config fields.
//!
//! E-class (registered ready): write commits, read is a query
//! callee over committed state. Authored for Ratchet; dual
//! MIT OR Apache-2.0.

use ratchet::{cl_component, cl_impl, Bits, Pending};

#[cl_component(synth)]
pub struct ParamRegFileCL<const WIDTH: usize, const DEPTH: usize> {
    #[pending(vis = bypass)]
    pub wr: Pending<(u64, Bits<WIDTH>)>,
    #[state(default = [Bits::ZERO; DEPTH])]
    pub entries: [Bits<WIDTH>; DEPTH],
}

impl<const WIDTH: usize, const DEPTH: usize> ParamRegFileCL<WIDTH, DEPTH> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<const WIDTH: usize, const DEPTH: usize> ParamRegFileCL<WIDTH, DEPTH> {
    #[callee(vis = bypass)]
    pub fn write(&mut self, idx: u64, v: Bits<WIDTH>) {
        self.wr.set((idx, v));
    }

    #[callee(vis = bypass)]
    pub fn read(&mut self, idx: u64) -> Bits<WIDTH> {
        self.entries[(idx as usize) % DEPTH]
    }

    #[commit]
    pub fn up(&mut self) {
        if self.wr.valid() {
            let (idx, v) = self.wr.consume();
            self.entries[(idx as usize) % DEPTH] = v;
        }
    }
}
