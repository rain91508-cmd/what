//! Sequence library: the reusable sequence shapes every env
//! rewrites — directed item list, generated items, repetition,
//! weighted choice among sub-sequences (a `dyn` variation slot,
//! G2). All are plain [`Sequence`] impls; compose freely.

use std::future::Future;
use std::pin::Pin;

use crate::stimulus::Rng;
use crate::tlm::{SeqCtx, Sequence};

/// Send a fixed list of items, waiting for each response.
pub fn items_seq<Req, Rsp>(items: Vec<Req>) -> impl Sequence<Req, Rsp>
where
    Req: 'static,
    Rsp: 'static,
{
    crate::tlm::seq_fn(move |mut sctx| async move {
        for item in items {
            let id = sctx.finish_item(item);
            let _ = sctx.get_response(id).await;
        }
    })
}

/// Send `count` items from a generator closure over the sequence
/// RNG stream, waiting for each response.
pub fn gen_seq<Req, Rsp>(
    count: usize,
    mut gen: impl FnMut(&mut Rng) -> Req + 'static,
) -> impl Sequence<Req, Rsp>
where
    Req: 'static,
    Rsp: 'static,
{
    crate::tlm::seq_fn(move |mut sctx| async move {
        for _ in 0..count {
            let item = gen(&mut sctx.rng);
            let id = sctx.finish_item(item);
            let _ = sctx.get_response(id).await;
        }
    })
}

/// Run a sub-sequence `count` times, fresh instance each time.
pub struct RepeatSeq<F> {
    count: usize,
    make: F,
}

pub fn repeat_seq<Req, Rsp, S, F>(count: usize, make: F) -> RepeatSeq<F>
where
    S: Sequence<Req, Rsp>,
    F: FnMut() -> S,
{
    let _ = std::marker::PhantomData::<(Req, Rsp, S)>;
    RepeatSeq { count, make }
}

impl<Req, Rsp, S, F> Sequence<Req, Rsp> for RepeatSeq<F>
where
    Req: 'static,
    Rsp: 'static,
    S: Sequence<Req, Rsp> + 'static,
    F: FnMut() -> S + 'static,
{
    fn body(mut self: Box<Self>, mut sctx: SeqCtx<Req, Rsp>) -> Pin<Box<dyn Future<Output = ()>>> {
        Box::pin(async move {
            for i in 0..self.count {
                let sub = (self.make)();
                let sub_ctx = sctx.fork_ctx(&format!("repeat{i}"));
                Box::new(sub).body(sub_ctx).await;
            }
        })
    }
}

/// Weighted choice: run one of several sub-sequences, picked by
/// weight from the sequence RNG stream. Repeat the whole choice
/// with [`repeat_seq`] for a randomized mix.
pub struct ChoiceSeq<Req, Rsp> {
    choices: Vec<(u64, Box<dyn Sequence<Req, Rsp>>)>,
}

pub fn choice_seq<Req, Rsp>(
    choices: Vec<(u64, Box<dyn Sequence<Req, Rsp>>)>,
) -> ChoiceSeq<Req, Rsp> {
    ChoiceSeq { choices }
}

impl<Req, Rsp> Sequence<Req, Rsp> for ChoiceSeq<Req, Rsp>
where
    Req: 'static,
    Rsp: 'static,
{
    fn body(self: Box<Self>, mut sctx: SeqCtx<Req, Rsp>) -> Pin<Box<dyn Future<Output = ()>>> {
        Box::pin(async move {
            let weights: Vec<(u64, usize)> = self
                .choices
                .iter()
                .enumerate()
                .map(|(i, (w, _))| (*w, i))
                .collect();
            let idx = sctx.rng.dist(&weights);
            let mut choices = self.choices;
            let (_, sub) = choices.swap_remove(idx);
            let sub_ctx = sctx.fork_ctx("choice");
            sub.body(sub_ctx).await;
        })
    }
}
