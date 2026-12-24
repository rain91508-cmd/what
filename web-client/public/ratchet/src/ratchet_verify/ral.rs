//! Register abstraction layer (RAL, grill G6/P2): typed
//! register model with fields, access policies, desired vs
//! mirrored values, frontdoor sequences through a bus sequencer,
//! a tap/analysis-fed predictor that checks reads and tracks
//! writes, backdoor peek/poke, and built-in reset/mirror/
//! bit-bash/update sequences.
//!
//! Deliberately not UVM RAL transliteration: no factory, no
//! config_db (G2); blocks/registers are typed builders, the bus
//! adapter is a trait slot, prediction reuses the analysis port.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use crate::executor::Ctx;
use crate::stimulus::Rng;
use crate::tlm::{AnalysisPort, SeqCtx, Sequence};

/// Field access policy (UVM `access`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Read/write.
    Rw,
    /// Read-only: writes ignored, reads update mirrored (hw may
    /// change it), excluded from read checking.
    Ro,
    /// Write-only: reads return 0 for the field.
    Wo,
    /// Write-1-to-clear.
    W1c,
    /// Read-to-clear: mirrored clears after an observed read.
    Rc,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub lsb: u32,
    pub width: u32,
    pub access: Access,
    pub reset: u64,
    /// Read-check this field (default true). Disable for
    /// hardware-set status bits the predictor cannot know;
    /// mirrored then follows observed reads like RO.
    pub check: bool,
}

impl Field {
    pub fn new(name: &str, lsb: u32, width: u32, access: Access, reset: u64) -> Self {
        assert!((1..=64).contains(&width), "field {name} width {width}");
        assert!(lsb + width <= 64, "field {name} exceeds 64 bits");
        Field {
            name: name.to_string(),
            lsb,
            width,
            access,
            reset: reset & mask(width),
            check: true,
        }
    }

    pub fn no_check(mut self) -> Self {
        self.check = false;
        self
    }

    pub fn mask(&self) -> u64 {
        mask(self.width) << self.lsb
    }

    pub fn extract(&self, value: u64) -> u64 {
        (value >> self.lsb) & mask(self.width)
    }

    pub fn insert(&self, value: u64, field_value: u64) -> u64 {
        (value & !self.mask()) | ((field_value & mask(self.width)) << self.lsb)
    }
}

fn mask(width: u32) -> u64 {
    if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

#[derive(Clone, Debug)]
pub struct Register {
    pub name: String,
    pub offset: u64,
    pub fields: Vec<Field>,
    desired: u64,
    mirrored: u64,
}

impl Register {
    pub fn new(name: &str, offset: u64, fields: Vec<Field>) -> Self {
        let mut reset = 0u64;
        // WO/RO field pairs may share bits (e.g. TxRx data
        // register); all other overlaps are refused.
        for (i, f) in fields.iter().enumerate() {
            for g in &fields[..i] {
                let wo_ro = matches!(
                    (f.access, g.access),
                    (Access::Wo, Access::Ro) | (Access::Ro, Access::Wo)
                );
                assert!(
                    wo_ro || f.mask() & g.mask() == 0,
                    "register {name}: field {} overlaps {}",
                    f.name,
                    g.name
                );
            }
            reset |= f.reset << f.lsb;
        }
        Register {
            name: name.to_string(),
            offset,
            fields,
            desired: reset,
            mirrored: reset,
        }
    }

    pub fn reset_value(&self) -> u64 {
        self.fields.iter().fold(0, |v, f| v | (f.reset << f.lsb))
    }

    pub fn field_mask(&self) -> u64 {
        self.fields.iter().fold(0, |v, f| v | f.mask())
    }

    pub fn desired(&self) -> u64 {
        self.desired
    }

    pub fn mirrored(&self) -> u64 {
        self.mirrored
    }

    /// Set mirrored (and desired) directly: side-effect
    /// prediction from a predictor write callback.
    pub fn set_mirrored(&mut self, value: u64) {
        self.mirrored = value & self.field_mask();
        self.desired = self.mirrored;
    }

    /// Value to drive on a frontdoor write of `desired`: W1C
    /// fields are zeroed so writing config fields in a mixed
    /// register cannot clear a pending interrupt the desired
    /// value happens to mirror. Clearing W1C is explicit
    /// (write the bit via `RegWriteSeq` value / `predict_write`).
    pub fn write_value(&self) -> u64 {
        let w1c: u64 = self
            .fields
            .iter()
            .filter(|f| f.access == Access::W1c)
            .fold(0, |v, f| v | f.mask());
        self.desired & !w1c
    }

    pub fn field(&self, name: &str) -> &Field {
        self.fields
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("register {} has no field {name}", self.name))
    }

    pub fn set_field(&mut self, name: &str, value: u64) {
        let f = self.field(name).clone();
        self.desired = f.insert(self.desired, value);
    }

    pub fn get_field(&self, name: &str) -> u64 {
        self.field(name).extract(self.desired)
    }

    pub fn mirrored_field(&self, name: &str) -> u64 {
        self.field(name).extract(self.mirrored)
    }

    /// Value a frontdoor read is expected to return.
    pub fn expected_read(&self) -> u64 {
        let mut v = 0;
        for f in &self.fields {
            if f.access != Access::Wo {
                v |= self.mirrored & f.mask();
            }
        }
        v
    }

    /// Mask of fields whose read value is checked (RO excluded:
    /// hardware may change them between accesses).
    pub fn check_mask(&self) -> u64 {
        self.fields
            .iter()
            .filter(|f| !matches!(f.access, Access::Ro | Access::Wo) && f.check)
            .fold(0, |v, f| v | f.mask())
    }

    /// Predict a frontdoor write: update mirrored per access
    /// policy and byte enables. Desired syncs only for fields
    /// with no pending divergence (desired == mirrored before
    /// the write), so an intervening write — e.g. a W1C clear
    /// in a mixed register — cannot silently discard a
    /// set_field the user has not update()d yet.
    pub fn predict_write(&mut self, data: u64, byte_en: u64) {
        for f in self.fields.clone() {
            let byte_mask = byte_enable_mask(byte_en) & f.mask();
            if byte_mask == 0 {
                continue;
            }
            let pending = f.extract(self.desired) != f.extract(self.mirrored);
            match f.access {
                Access::Rw | Access::Wo | Access::Rc => {
                    let merged = (self.mirrored & !byte_mask) | (data & byte_mask);
                    self.mirrored = merged;
                    if !pending {
                        self.desired = (self.desired & !byte_mask) | (data & byte_mask);
                    }
                }
                Access::W1c => {
                    self.mirrored &= !(data & byte_mask);
                    // Sync only this field's desired bits; other
                    // fields may hold a pending desired update.
                    let cleared = data & byte_mask;
                    self.desired &= !cleared;
                }
                Access::Ro => {}
            }
        }
    }

    /// Predict/check a frontdoor read. Returns mismatch
    /// descriptions (empty = match). RO fields update mirrored;
    /// RC fields clear after the read.
    pub fn predict_read(&mut self, data: u64) -> Vec<String> {
        let mut errors = Vec::new();
        let expected = self.expected_read();
        let check = self.check_mask();
        if data & check != expected & check {
            for f in &self.fields {
                if matches!(f.access, Access::Ro | Access::Wo) || !f.check {
                    continue;
                }
                let exp = f.extract(expected);
                let got = f.extract(data);
                if exp != got {
                    errors.push(format!(
                        "{}.{}: expected {exp:#x}, read {got:#x}",
                        self.name, f.name
                    ));
                }
            }
        }
        self.observe_read(data);
        errors
    }

    /// Mirror update from an observed read without checking
    /// (RO fields follow hardware, RC fields clear). Built-in
    /// check sequences use this so they compose with an attached
    /// predictor without double-checking.
    pub fn observe_read(&mut self, data: u64) {
        for f in self.fields.clone() {
            match f.access {
                Access::Ro => {
                    self.mirrored = f.insert(self.mirrored, f.extract(data));
                    self.desired = f.insert(self.desired, f.extract(data));
                }
                _ if !f.check && f.access != Access::Rc => {
                    self.mirrored = f.insert(self.mirrored, f.extract(data));
                    self.desired = f.insert(self.desired, f.extract(data));
                }
                Access::Rc => {
                    self.mirrored = f.insert(self.mirrored, 0);
                    self.desired = f.insert(self.desired, 0);
                }
                _ => {}
            }
        }
    }

    pub fn reset_mirror(&mut self) {
        self.desired = self.reset_value();
        self.mirrored = self.reset_value();
    }

    /// Randomize desired RW/WO fields (RO/W1C/RC untouched).
    pub fn randomize_desired(&mut self, rng: &mut Rng) {
        for f in self.fields.clone() {
            if matches!(f.access, Access::Rw | Access::Wo) {
                let v = if f.width >= 64 {
                    rng.next_u64()
                } else {
                    rng.below(1u64 << f.width)
                };
                self.desired = f.insert(self.desired, v);
            }
        }
    }
}

fn byte_enable_mask(byte_en: u64) -> u64 {
    let mut m = 0u64;
    for i in 0..8 {
        if byte_en & (1 << i) != 0 {
            m |= 0xffu64 << (i * 8);
        }
    }
    m
}

/// Register block tree: registers + sub-blocks at base offsets.
/// Paths are dotted (`sub.reg`); a bare register name resolves
/// at the top level.
#[derive(Clone, Debug)]
pub struct RegBlock {
    pub name: String,
    pub base: u64,
    pub regs: Vec<Register>,
    pub blocks: Vec<RegBlock>,
}

impl RegBlock {
    pub fn new(name: &str, base: u64) -> Self {
        RegBlock {
            name: name.to_string(),
            base,
            regs: Vec::new(),
            blocks: Vec::new(),
        }
    }

    pub fn reg(mut self, reg: Register) -> Self {
        self.regs.push(reg);
        self
    }

    pub fn block(mut self, block: RegBlock) -> Self {
        self.blocks.push(block);
        self
    }

    /// All registers as (path, absolute address).
    pub fn register_map(&self) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        self.collect_map("", self.base, &mut out);
        out
    }

    fn collect_map(&self, prefix: &str, base: u64, out: &mut Vec<(String, u64)>) {
        for r in &self.regs {
            out.push((format!("{prefix}{}", r.name), base + r.offset));
        }
        for b in &self.blocks {
            b.collect_map(&format!("{prefix}{}.", b.name), base + b.base, out);
        }
    }

    pub fn find(&self, path: &str) -> Option<(&Register, u64)> {
        self.find_inner(path, self.base)
    }

    fn find_inner(&self, path: &str, base: u64) -> Option<(&Register, u64)> {
        if let Some((head, rest)) = path.split_once('.') {
            let b = self.blocks.iter().find(|b| b.name == head)?;
            return b.find_inner(rest, base + b.base);
        }
        self.regs.iter().find(|r| r.name == path).map(|r| {
            let addr = base + r.offset;
            (r, addr)
        })
    }

    pub fn find_mut(&mut self, path: &str) -> Option<(&mut Register, u64)> {
        let base = self.base;
        self.find_mut_inner(path, base)
    }

    fn find_mut_inner(&mut self, path: &str, base: u64) -> Option<(&mut Register, u64)> {
        if let Some((head, rest)) = path.split_once('.') {
            let b = self.blocks.iter_mut().find(|b| b.name == head)?;
            let bbase = base + b.base;
            return b.find_mut_inner(rest, bbase);
        }
        self.regs.iter_mut().find(|r| r.name == path).map(|r| {
            let addr = base + r.offset;
            (r, addr)
        })
    }

    pub fn by_addr_mut(&mut self, addr: u64) -> Option<&mut Register> {
        let base = self.base;
        self.by_addr_inner(addr, base)
    }

    fn by_addr_inner(&mut self, addr: u64, base: u64) -> Option<&mut Register> {
        for r in &mut self.regs {
            if base + r.offset == addr {
                return Some(r);
            }
        }
        for b in &mut self.blocks {
            let bbase = base + b.base;
            if let Some(r) = b.by_addr_inner(addr, bbase) {
                return Some(r);
            }
        }
        None
    }

    pub fn reset_mirror(&mut self) {
        for r in &mut self.regs {
            r.reset_mirror();
        }
        for b in &mut self.blocks {
            b.reset_mirror();
        }
    }

    pub fn randomize_desired(&mut self, rng: &mut Rng) {
        for r in &mut self.regs {
            r.randomize_desired(rng);
        }
        for b in &mut self.blocks {
            b.randomize_desired(rng);
        }
    }

    /// Backdoor check: peek every register, compare against
    /// mirrored over the field mask. Errors reported via ctx.
    pub fn check_backdoor(&self, ctx: &Ctx, peek: &mut dyn FnMut(u64) -> u64) -> usize {
        let mut errors = 0;
        for (path, addr) in self.register_map() {
            let (reg, _) = self.find(&path).expect("map path resolves");
            let got = peek(addr) & reg.field_mask();
            let expected = reg.mirrored() & reg.field_mask();
            if got != expected {
                errors += 1;
                ctx.error(format!(
                    "ral backdoor {path} @{addr:#x}: mirrored {expected:#x}, peek {got:#x}"
                ));
            }
        }
        errors
    }

    /// Backdoor poke: write hardware directly, update mirror.
    pub fn poke(&mut self, path: &str, value: u64, poke: &mut dyn FnMut(u64, u64)) {
        let (reg, addr) = self
            .find_mut(path)
            .unwrap_or_else(|| panic!("ral: no register {path}"));
        poke(addr, value);
        reg.mirrored = value & reg.field_mask();
        reg.desired = reg.mirrored;
    }
}

/// One bus access (frontdoor transaction).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusAccess {
    pub addr: u64,
    pub write: bool,
    pub data: u64,
    pub byte_en: u64,
}

impl BusAccess {
    pub fn read(addr: u64) -> Self {
        BusAccess {
            addr,
            write: false,
            data: 0,
            byte_en: 0xff,
        }
    }

    pub fn write(addr: u64, data: u64) -> Self {
        BusAccess {
            addr,
            write: true,
            data,
            byte_en: 0xff,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusRsp {
    pub data: u64,
    pub error: bool,
}

impl BusRsp {
    pub fn ok(data: u64) -> Self {
        BusRsp { data, error: false }
    }
}

/// Bus adapter slot (UVM reg adapter): register access <->
/// bus transaction.
pub trait RegAdapter<Req, Rsp> {
    fn reg2bus(&mut self, access: &BusAccess) -> Req;
    fn bus2reg(&mut self, access: &BusAccess, rsp: &Rsp) -> BusRsp;
}

/// Identity adapter for buses that speak BusAccess/BusRsp.
pub struct IdentityAdapter;

impl RegAdapter<BusAccess, BusRsp> for IdentityAdapter {
    fn reg2bus(&mut self, access: &BusAccess) -> BusAccess {
        *access
    }
    fn bus2reg(&mut self, _access: &BusAccess, rsp: &BusRsp) -> BusRsp {
        *rsp
    }
}

/// Predictor: observes (access, response) pairs from a monitor
/// analysis port, updates the mirror on writes, checks reads.
/// Predictor write side-effect callback: (block, addr, data).
pub type WriteCallback = Box<dyn FnMut(&mut RegBlock, u64, u64)>;

pub struct RalPredictor {
    pub block: Rc<RefCell<RegBlock>>,
    pub check_reads: bool,
    pub accesses: u64,
    pub read_errors: u64,
    write_cb: Option<WriteCallback>,
}

impl RalPredictor {
    pub fn new(block: Rc<RefCell<RegBlock>>) -> Self {
        RalPredictor {
            block,
            check_reads: true,
            accesses: 0,
            read_errors: 0,
            write_cb: None,
        }
    }

    /// Register a write side-effect callback (UVM reg
    /// callback analogue): called after mirror update for
    /// every observed write, may adjust other registers'
    /// mirrored state.
    pub fn on_write(&mut self, cb: impl FnMut(&mut RegBlock, u64, u64) + 'static) {
        self.write_cb = Some(Box::new(cb));
    }

    pub fn observe(&mut self, ctx: &Ctx, access: &BusAccess, rsp: &BusRsp) {
        self.accesses += 1;
        let mut block = self.block.borrow_mut();
        let Some(reg) = block.by_addr_mut(access.addr) else {
            ctx.warning(format!(
                "ral predictor: access to unmapped addr {:#x}",
                access.addr
            ));
            return;
        };
        if rsp.error {
            ctx.error(format!(
                "ral predictor: bus error on {} {:#x}",
                if access.write { "write" } else { "read" },
                access.addr
            ));
            return;
        }
        if access.write {
            reg.predict_write(access.data, access.byte_en);
            drop(block);
            if let Some(cb) = &mut self.write_cb {
                let mut block = self.block.borrow_mut();
                cb(&mut block, access.addr, access.data);
            }
        } else {
            let errors = reg.predict_read(rsp.data);
            if self.check_reads {
                for e in errors {
                    self.read_errors += 1;
                    ctx.error(format!("ral predictor read mismatch {e}"));
                }
            }
        }
    }

    pub fn attach(
        predictor: &Rc<RefCell<RalPredictor>>,
        ctx: &Ctx,
        port: &AnalysisPort<(BusAccess, BusRsp)>,
    ) {
        let predictor = predictor.clone();
        let ctx = ctx.clone();
        port.subscribe(move |(access, rsp): &(BusAccess, BusRsp)| {
            predictor.borrow_mut().observe(&ctx, access, rsp);
        });
    }
}

// ---------- frontdoor + built-in sequences ----------

type SeqFut = Pin<Box<dyn Future<Output = ()>>>;

async fn bus_op<Req, Rsp, A>(
    seq: &mut SeqCtx<Req, Rsp>,
    adapter: &mut A,
    access: BusAccess,
) -> BusRsp
where
    Req: 'static,
    Rsp: 'static,
    A: RegAdapter<Req, Rsp>,
{
    let id = seq.finish_item(adapter.reg2bus(&access));
    let rsp = seq.get_response(id).await;
    adapter.bus2reg(&access, &rsp)
}

/// Frontdoor write of a register's desired value (or explicit
/// value), as a sequence.
pub struct RegWriteSeq<A> {
    pub block: Rc<RefCell<RegBlock>>,
    pub path: String,
    pub value: Option<u64>,
    pub adapter: A,
}

impl<Req, Rsp, A> Sequence<Req, Rsp> for RegWriteSeq<A>
where
    Req: 'static,
    Rsp: 'static,
    A: RegAdapter<Req, Rsp> + 'static,
{
    fn body(self: Box<Self>, mut seq: SeqCtx<Req, Rsp>) -> SeqFut {
        Box::pin(async move {
            let (addr, value) = {
                let mut block = self.block.borrow_mut();
                let (reg, addr) = block
                    .find_mut(&self.path)
                    .unwrap_or_else(|| panic!("ral: no register {}", self.path));
                // Explicit value passes through (that is how a
                // W1C clear is expressed); desired is sanitized.
                let value = match self.value {
                    Some(v) => v,
                    None => reg.write_value(),
                };
                if self.value.is_some() {
                    reg.desired = value;
                }
                (addr, value)
            };
            let mut adapter = self.adapter;
            bus_op(&mut seq, &mut adapter, BusAccess::write(addr, value)).await;
        })
    }
}

/// Frontdoor read; result checked by the predictor if attached,
/// and also compared here against mirrored when `check` is set.
pub struct RegReadSeq<A> {
    pub block: Rc<RefCell<RegBlock>>,
    pub path: String,
    pub check: bool,
    pub adapter: A,
}

impl<Req, Rsp, A> Sequence<Req, Rsp> for RegReadSeq<A>
where
    Req: 'static,
    Rsp: 'static,
    A: RegAdapter<Req, Rsp> + 'static,
{
    fn body(self: Box<Self>, mut seq: SeqCtx<Req, Rsp>) -> SeqFut {
        Box::pin(async move {
            let addr = self
                .block
                .borrow()
                .find(&self.path)
                .unwrap_or_else(|| panic!("ral: no register {}", self.path))
                .1;
            let mut adapter = self.adapter;
            let rsp = bus_op(&mut seq, &mut adapter, BusAccess::read(addr)).await;
            if self.check {
                let mut block = self.block.borrow_mut();
                let (reg, _) = block.find_mut(&self.path).expect("reg exists");
                for e in reg.predict_read(rsp.data) {
                    seq.ctx.error(format!("ral read {}: {e}", self.path));
                }
            }
        })
    }
}

/// Built-in: read every register, compare against reset value
/// (RO fields excluded from checking, mirror updated).
pub struct ResetCheckSeq<A> {
    pub block: Rc<RefCell<RegBlock>>,
    pub adapter: A,
}

impl<Req, Rsp, A> Sequence<Req, Rsp> for ResetCheckSeq<A>
where
    Req: 'static,
    Rsp: 'static,
    A: RegAdapter<Req, Rsp> + 'static,
{
    fn body(self: Box<Self>, mut seq: SeqCtx<Req, Rsp>) -> SeqFut {
        Box::pin(async move {
            let map = self.block.borrow().register_map();
            let mut adapter = self.adapter;
            for (path, addr) in map {
                // Skip data registers (WO field): reading them
                // has side effects / no reset value to check.
                {
                    let block = self.block.borrow();
                    let (reg, _) = block.find(&path).expect("reg exists");
                    if reg.fields.iter().any(|f| f.access == Access::Wo) {
                        continue;
                    }
                }
                let rsp = bus_op(&mut seq, &mut adapter, BusAccess::read(addr)).await;
                let mut block = self.block.borrow_mut();
                let (reg, _) = block.find_mut(&path).expect("reg exists");
                let check = reg.check_mask();
                let expected = reg.reset_value() & check;
                // WO fields read 0.
                let wo: u64 = reg
                    .fields
                    .iter()
                    .filter(|f| f.access == Access::Wo)
                    .fold(0, |v, f| v | f.mask());
                if rsp.data & check != expected & !wo {
                    seq.ctx.error(format!(
                        "ral reset check {path}: expected {:#x}, read {:#x}",
                        expected & !wo,
                        rsp.data & check
                    ));
                }
                reg.observe_read(rsp.data);
            }
        })
    }
}

/// Built-in: read every register, compare against mirrored
/// (mirror check).
pub struct MirrorCheckSeq<A> {
    pub block: Rc<RefCell<RegBlock>>,
    pub adapter: A,
}

impl<Req, Rsp, A> Sequence<Req, Rsp> for MirrorCheckSeq<A>
where
    Req: 'static,
    Rsp: 'static,
    A: RegAdapter<Req, Rsp> + 'static,
{
    fn body(self: Box<Self>, mut seq: SeqCtx<Req, Rsp>) -> SeqFut {
        Box::pin(async move {
            let map = self.block.borrow().register_map();
            let mut adapter = self.adapter;
            for (path, addr) in map {
                let rsp = bus_op(&mut seq, &mut adapter, BusAccess::read(addr)).await;
                let mut block = self.block.borrow_mut();
                let (reg, _) = block.find_mut(&path).expect("reg exists");
                // Check without predict_read: an attached
                // predictor owns mirror updates.
                let check = reg.check_mask();
                if rsp.data & check != reg.expected_read() & check {
                    seq.ctx.error(format!(
                        "ral mirror check {path}: expected {:#x}, read {:#x}",
                        reg.expected_read() & check,
                        rsp.data & check
                    ));
                }
                reg.observe_read(rsp.data);
            }
        })
    }
}

/// Built-in: write desired wherever it differs from mirrored
/// (UVM `update()`).
pub struct UpdateSeq<A> {
    pub block: Rc<RefCell<RegBlock>>,
    pub adapter: A,
}

impl<Req, Rsp, A> Sequence<Req, Rsp> for UpdateSeq<A>
where
    Req: 'static,
    Rsp: 'static,
    A: RegAdapter<Req, Rsp> + 'static,
{
    fn body(self: Box<Self>, mut seq: SeqCtx<Req, Rsp>) -> SeqFut {
        Box::pin(async move {
            let map = self.block.borrow().register_map();
            let mut adapter = self.adapter;
            for (path, addr) in map {
                let desired = {
                    let block = self.block.borrow();
                    let (reg, _) = block.find(&path).expect("reg exists");
                    if reg.desired() == reg.mirrored() {
                        continue;
                    }
                    reg.write_value()
                };
                bus_op(&mut seq, &mut adapter, BusAccess::write(addr, desired)).await;
            }
        })
    }
}

/// Built-in: bit-bash RW fields (write all-ones/all-zeros per
/// field, read back, restore desired). RO/WO/W1C/RC skipped.
pub struct BitBashSeq<A> {
    pub block: Rc<RefCell<RegBlock>>,
    pub adapter: A,
}

impl<Req, Rsp, A> Sequence<Req, Rsp> for BitBashSeq<A>
where
    Req: 'static,
    Rsp: 'static,
    A: RegAdapter<Req, Rsp> + 'static,
{
    fn body(self: Box<Self>, mut seq: SeqCtx<Req, Rsp>) -> SeqFut {
        Box::pin(async move {
            let map = self.block.borrow().register_map();
            let mut adapter = self.adapter;
            for (path, addr) in map {
                let (fields, orig_desired): (Vec<Field>, u64) = {
                    let block = self.block.borrow();
                    let (reg, _) = block.find(&path).expect("reg exists");
                    (
                        reg.fields
                            .iter()
                            .filter(|f| f.access == Access::Rw)
                            .cloned()
                            .collect(),
                        reg.desired(),
                    )
                };
                if fields.is_empty() {
                    continue;
                }
                for f in fields {
                    for pattern in [mask(f.width), 0] {
                        let value = {
                            let mut block = self.block.borrow_mut();
                            let (reg, _) = block.find_mut(&path).expect("reg exists");
                            let v = f.insert(reg.desired(), pattern);
                            reg.desired = v;
                            reg.write_value()
                        };
                        bus_op(&mut seq, &mut adapter, BusAccess::write(addr, value)).await;
                        let rsp = bus_op(&mut seq, &mut adapter, BusAccess::read(addr)).await;
                        if f.extract(rsp.data) != pattern {
                            seq.ctx.error(format!(
                                "ral bit-bash {path}.{}: wrote {pattern:#x}, read {:#x}",
                                f.name,
                                f.extract(rsp.data)
                            ));
                        }
                    }
                }
                // Restore the pre-bash desired value (the doc
                // promise): bashing must not leave fields zeroed.
                let value = {
                    let mut block = self.block.borrow_mut();
                    let (reg, _) = block.find_mut(&path).expect("reg exists");
                    reg.desired = orig_desired;
                    reg.write_value()
                };
                bus_op(&mut seq, &mut adapter, BusAccess::write(addr, value)).await;
            }
        })
    }
}
