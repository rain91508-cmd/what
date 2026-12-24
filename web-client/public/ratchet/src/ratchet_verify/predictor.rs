//! Predictor seam (RAL P2 entry point, G6): observed transactions
//! in, expected transactions out. Today it feeds scoreboards from
//! a reference model; when a register-mapped DUT exists, the same
//! shape becomes the RAL predictor fed by a monitor tap.

use std::cell::RefCell;
use std::rc::Rc;

use crate::executor::Ctx;
use crate::scoreboard::Scoreboard;
use crate::tlm::AnalysisPort;

/// Stateful predictor: each observed item may produce zero or
/// more expected items (writes predict register state, reads
/// predict read data, bursts expand, etc.).
type PredictFn<In, Out> = Box<dyn FnMut(&In) -> Vec<Out>>;

pub struct Predictor<In, Out> {
    predict: PredictFn<In, Out>,
    seen: u64,
    produced: u64,
}

impl<In, Out> Predictor<In, Out> {
    pub fn new(predict: impl FnMut(&In) -> Vec<Out> + 'static) -> Self {
        Predictor {
            predict: Box::new(predict),
            seen: 0,
            produced: 0,
        }
    }

    pub fn observe(&mut self, item: &In) -> Vec<Out> {
        self.seen += 1;
        let out = (self.predict)(item);
        self.produced += out.len() as u64;
        out
    }

    pub fn seen(&self) -> u64 {
        self.seen
    }

    pub fn produced(&self) -> u64 {
        self.produced
    }

    /// Wire: analysis port in -> predictor -> analysis port out.
    pub fn attach(
        predictor: &Rc<RefCell<Predictor<In, Out>>>,
        input: &AnalysisPort<In>,
        output: &AnalysisPort<Out>,
    ) where
        In: 'static,
        Out: 'static,
    {
        let predictor = predictor.clone();
        let output = output.clone();
        input.subscribe(move |item: &In| {
            for expected in predictor.borrow_mut().observe(item) {
                output.write(&expected);
            }
        });
    }

    /// Wire directly into a scoreboard's expected side.
    pub fn attach_scoreboard(
        predictor: &Rc<RefCell<Predictor<In, Out>>>,
        ctx: &Ctx,
        input: &AnalysisPort<In>,
        board: &Rc<RefCell<Scoreboard<Out>>>,
    ) where
        In: 'static,
        Out: std::fmt::Debug + PartialEq + 'static,
    {
        let predictor = predictor.clone();
        let board = board.clone();
        let ctx = ctx.clone();
        input.subscribe(move |item: &In| {
            for expected in predictor.borrow_mut().observe(item) {
                board.borrow_mut().write_expected(&ctx, expected);
            }
        });
    }
}
