//! Hand-rolled protobuf writer for the KDB payload (proto3 wire
//! format). Only the two wire types the KDB schema uses: varint (0)
//! and length-delimited (2), the latter also for packed repeated
//! numeric fields. Proto3 scalar defaults (0 / "" / false) are
//! omitted, matching the reference producer; message fields are
//! always emitted when present (presence semantics).

/// Accumulates one protobuf message.
#[derive(Default)]
pub struct Msg {
    buf: Vec<u8>,
}

impl Msg {
    pub fn new() -> Self {
        Msg { buf: Vec::new() }
    }

    fn varint(&mut self, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.buf.push(b);
                return;
            }
            self.buf.push(b | 0x80);
        }
    }

    fn tag(&mut self, field: u32, wire: u32) {
        self.varint(((field as u64) << 3) | wire as u64);
    }

    /// Varint field; omitted when zero (proto3 default).
    pub fn u64(&mut self, field: u32, v: u64) -> &mut Self {
        if v != 0 {
            self.tag(field, 0);
            self.varint(v);
        }
        self
    }

    pub fn u32(&mut self, field: u32, v: u32) -> &mut Self {
        self.u64(field, v as u64)
    }

    /// Enum field (int32 on the wire); omitted when zero.
    pub fn enum_(&mut self, field: u32, v: i32) -> &mut Self {
        if v != 0 {
            self.tag(field, 0);
            // Sign-extended to 64 bits, as prost encodes int32.
            self.varint(v as i64 as u64);
        }
        self
    }

    pub fn bool(&mut self, field: u32, v: bool) -> &mut Self {
        if v {
            self.tag(field, 0);
            self.varint(1);
        }
        self
    }

    fn bytes_raw(&mut self, field: u32, b: &[u8]) {
        self.tag(field, 2);
        self.varint(b.len() as u64);
        self.buf.extend_from_slice(b);
    }

    /// String field; omitted when empty (proto3 default).
    pub fn str(&mut self, field: u32, s: &str) -> &mut Self {
        if !s.is_empty() {
            self.bytes_raw(field, s.as_bytes());
        }
        self
    }

    /// Bytes field; omitted when empty (proto3 default).
    pub fn bytes(&mut self, field: u32, b: &[u8]) -> &mut Self {
        if !b.is_empty() {
            self.bytes_raw(field, b);
        }
        self
    }

    /// Embedded message field; always emitted (presence), even when
    /// the sub-message encodes to zero bytes.
    pub fn msg(&mut self, field: u32, m: &Msg) -> &mut Self {
        self.bytes_raw(field, &m.buf);
        self
    }

    /// Packed repeated uint32; omitted when empty.
    pub fn packed_u32(&mut self, field: u32, vs: &[u32]) -> &mut Self {
        if !vs.is_empty() {
            let mut inner = Msg::new();
            for &v in vs {
                inner.varint(v as u64);
            }
            self.bytes_raw(field, &inner.buf);
        }
        self
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}
