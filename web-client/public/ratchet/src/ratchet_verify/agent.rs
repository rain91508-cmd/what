//! Agent/driver/monitor helpers (MVP spec §6). Conventions, not
//! base classes: a driver is an interface task consuming a
//! [`SeqItemPort`], a monitor is a free task consuming tap events
//! and writing an [`AnalysisPort`]. These helpers are the skeletons
//! most agents need; anything stranger is hand-written async.

use ratchet::{Caller, ExternalId, TapEvent, TapReceiver};

use crate::executor::Ctx;
use crate::tlm::{AnalysisPort, SeqItemPort};

/// Whether an agent drives (active) or only monitors (passive).
/// Typically a knob: `ctx.knob_str("mode", "active")`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentMode {
    Active,
    Passive,
}

impl AgentMode {
    pub fn from_knob(ctx: &Ctx, name: &str) -> AgentMode {
        match ctx.knob_str(name, "active").as_str() {
            "passive" => AgentMode::Passive,
            "active" => AgentMode::Active,
            other => {
                ctx.error(format!("knob {name}: unknown agent mode {other:?}"));
                AgentMode::Active
            }
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, AgentMode::Active)
    }
}

/// Ready/valid driver loop: pull item, wait for `rdy`, call, report
/// response via `respond(req, ret)`. Runs as an interface task on
/// `ext`, so calls keep same-cycle schedule-position semantics.
pub fn spawn_ready_valid_driver<Req, Rsp, Ret>(
    ctx: &Ctx,
    name: &str,
    ext: ExternalId,
    caller: Caller<Req, Ret>,
    port: SeqItemPort<Req, Rsp>,
    respond: impl Fn(&Req, &Ret) -> Rsp + 'static,
) where
    Req: Clone + 'static,
    Rsp: 'static,
    Ret: Clone + 'static,
{
    let task_ctx = ctx.clone();
    ctx.spawn_interface(name, ext, async move {
        loop {
            let item = task_ctx
                .labeled("get_next_item", port.get_next_item())
                .await;
            while !caller.rdy() {
                task_ctx.next_cycle().await;
            }
            let ret = caller.call(item.req.clone());
            let rsp = respond(&item.req, &ret);
            port.item_done(item.id, rsp);
            task_ctx.mark_progress();
        }
    });
}

/// Tap-to-analysis monitor: forward every tap event through `map`
/// into an analysis port. `map` returning `None` filters the event.
pub fn spawn_tap_monitor<A, R, T>(
    ctx: &Ctx,
    name: &str,
    tap: TapReceiver<A, R>,
    analysis: AnalysisPort<T>,
    map: impl Fn(TapEvent<A, R>) -> Option<T> + 'static,
) where
    A: 'static,
    R: 'static,
    T: 'static,
{
    let task_ctx = ctx.clone();
    let label = format!("tap {}", tap.name());
    ctx.clone().spawn(name, async move {
        loop {
            let ev = task_ctx.labeled(label.clone(), tap.recv()).await;
            task_ctx.mark_progress();
            if let Some(item) = map(ev) {
                analysis.write(&item);
            }
        }
    });
}
