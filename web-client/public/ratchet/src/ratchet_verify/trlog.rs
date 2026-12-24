//! Transaction recording log: cycle-stamped record of observed
//! items, with golden-trace comparison. The cheap regression
//! artifact: record once, diff forever; first divergence is named
//! with index, cycle, expected and actual.

use std::cell::RefCell;
use std::fmt::Debug;
use std::rc::Rc;

use crate::executor::Ctx;
use crate::tlm::AnalysisPort;

pub struct TrLog<T> {
    name: String,
    entries: Vec<(u64, T)>,
}

impl<T: Clone + Debug + PartialEq> TrLog<T> {
    pub fn new(name: &str) -> Self {
        TrLog {
            name: name.to_string(),
            entries: Vec::new(),
        }
    }

    pub fn record(&mut self, ctx: &Ctx, item: T) {
        self.entries.push((ctx.cycle(), item));
    }

    /// Subscribe this log to an analysis port.
    pub fn attach(log: &Rc<RefCell<TrLog<T>>>, ctx: &Ctx, port: &AnalysisPort<T>)
    where
        T: 'static,
    {
        let log = log.clone();
        let ctx = ctx.clone();
        port.subscribe(move |item: &T| {
            log.borrow_mut().record(&ctx, item.clone());
        });
    }

    pub fn entries(&self) -> &[(u64, T)] {
        &self.entries
    }

    pub fn items(&self) -> Vec<T> {
        self.entries.iter().map(|(_, i)| i.clone()).collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// One `cycle item` line per entry, for golden files.
    pub fn dump(&self) -> String {
        let mut out = format!("# trlog {}\n", self.name);
        for (cycle, item) in &self.entries {
            out.push_str(&format!("{cycle} {item:?}\n"));
        }
        out
    }

    /// Compare recorded items (ignoring cycles) against a golden
    /// sequence. First divergence is an error naming index/cycle.
    pub fn check_golden(&self, ctx: &Ctx, golden: &[T]) {
        for (idx, (cycle, item)) in self.entries.iter().enumerate() {
            match golden.get(idx) {
                Some(expected) if expected == item => {}
                Some(expected) => {
                    ctx.error(format!(
                        "trlog {}: divergence at index {idx} (cycle {cycle}): \
                         expected {expected:?}, got {item:?}",
                        self.name
                    ));
                    return;
                }
                None => {
                    ctx.error(format!(
                        "trlog {}: {} extra item(s) beyond golden {}; \
                         first extra at index {idx} (cycle {cycle}): {item:?}",
                        self.name,
                        self.entries.len() - golden.len(),
                        golden.len()
                    ));
                    return;
                }
            }
        }
        if self.entries.len() < golden.len() {
            ctx.error(format!(
                "trlog {}: missing {} item(s); golden has {}, recorded {}; \
                 first missing: {:?}",
                self.name,
                golden.len() - self.entries.len(),
                golden.len(),
                self.entries.len(),
                golden[self.entries.len()]
            ));
            return;
        }
        ctx.info(format!(
            "trlog {}: {} items match golden",
            self.name,
            self.entries.len()
        ));
    }
}
