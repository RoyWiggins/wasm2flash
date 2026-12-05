//! Hand-assembled AVM2 glue: numeric helpers, WASI preview1 shims, the
//! network host, and the browser UI shell.

use std::collections::HashMap;

use crate::abc::{op, Abc, Asm, Trait, TraitKind};
use crate::compile::{fname, SLOT_MEM, SLOT_TABLE};

pub const SLOT_TMP: u32 = 3;
pub const SLOT_PENDING: u32 = 4;
pub const SLOT_MAIN: u32 = 5;
pub const SLOT_URLTF: u32 = 6;
pub const SLOT_STATUSTF: u32 = 7;
pub const SLOT_BD: u32 = 8;
pub const SLOT_RECT: u32 = 9;
pub const SLOT_TAB: u32 = 10;
pub const SLOT_TEXT: u32 = 11;
pub const SLOT_BITMAP: u32 = 13;
pub const SLOT_SPRITE: u32 = 14;
pub const SLOT_SCROLL: u32 = 15;
/// memory.fill template (a 64 KiB ByteArray) and the byte it holds.
pub const SLOT_FILLBUF: u32 = 230;
pub const SLOT_FILLVAL: u32 = 231;

pub const STAGE_W: i32 = 800;
pub const STAGE_H: i32 = 600;
pub const BAR_H: i32 = 26;
pub const STATUS_H: i32 = 18;
pub const VIEW_H: i32 = STAGE_H - BAR_H - STATUS_H;

pub struct G<'a> {
    pub abc: &'a mut Abc,
    pub ctraits: &'a mut Vec<Trait>,
    pub exports: HashMap<String, u32>,
}

/// Scratch area for binaryen's wasm2js helpers (addresses 8..16).
const SCRATCH: i32 = 8;

impl<'a> G<'a> {
    pub fn method(&mut self, name: &str, params: u32, f: impl FnOnce(&mut Self, &mut Asm)) {
        let m = self.abc.method(name, params);
        let mut a = Asm::new(params);
        f(self, &mut a);
        self.abc.body(m, a);
        let n = self.abc.pool.pub_name(name);
        self.ctraits.push(Trait { name: n, kind: TraitKind::Method { method: m } });
    }

    // ---- small emitters ----
    pub fn i(&mut self, a: &mut Asm, v: i32) {
        a.push_int(&mut self.abc.pool, v);
    }
    pub fn d(&mut self, a: &mut Asm, v: f64) {
        a.push_double(&mut self.abc.pool, v);
    }
    pub fn s(&mut self, a: &mut Asm, v: &str) {
        a.push_string(&mut self.abc.pool, v);
    }
    pub fn slot(&mut self, a: &mut Asm, s: u32) {
        a.get_local(0);
        a.get_slot(s);
    }
    /// [value] -> stores into class slot.
    pub fn set_slot(&mut self, a: &mut Asm, s: u32) {
        a.get_local(0);
        a.op(op::SWAP);
        a.set_slot(s);
    }
    pub fn get(&mut self, a: &mut Asm, name: &str) {
        let n = self.abc.pool.pub_name(name);
        a.get_prop(n);
    }
    /// [obj, value] -> obj.name = value
    pub fn set(&mut self, a: &mut Asm, name: &str) {
        let n = self.abc.pool.pub_name(name);
        a.set_prop(n);
    }
    pub fn lex(&mut self, a: &mut Asm, pkg: &str, name: &str) {
        let n = self.abc.pool.qname(pkg, name);
        a.get_lex(n);
    }
    pub fn new0(&mut self, a: &mut Asm, pkg: &str, name: &str) {
        self.lex(a, pkg, name);
        a.construct(0);
    }
    pub fn callp(&mut self, a: &mut Asm, name: &str, argc: u32) {
        let n = self.abc.pool.pub_name(name);
        a.call_prop(n, argc);
    }
    pub fn callv(&mut self, a: &mut Asm, name: &str, argc: u32) {
        let n = self.abc.pool.pub_name(name);
        a.call_prop_void(n, argc);
    }
    pub fn has_export(&self, name: &str) -> bool {
        self.exports.contains_key(name)
    }
    /// Name of the class method backing a wasm export.
    pub fn export(&self, name: &str) -> String {
        fname(*self.exports.get(name).unwrap_or_else(|| panic!("missing export {name}")))
    }
    /// Pushes the receiver for a call to a class method (call it before args).
    pub fn recv(&mut self, a: &mut Asm) {
        a.get_local(0);
    }
    pub fn trace(&mut self, a: &mut Asm) {
        // [value] -> trace(value)
        let t = self.abc.pool.pub_name("trace");
        a.find_prop_strict(t);
        a.op(op::SWAP);
        a.call_prop_void(t, 1);
    }
    pub fn mem(&mut self, a: &mut Asm) {
        self.slot(a, SLOT_MEM);
    }
    /// Pushes the string at wasm memory [ptr reg, len reg].
    pub fn read_str(&mut self, a: &mut Asm, ptr: u32, len: u32) {
        self.mem(a);
        a.get_local(ptr);
        self.set(a, "position");
        self.mem(a);
        a.get_local(len);
        self.callp(a, "readUTFBytes", 1);
    }
    /// [string] -> copies it into fresh wasm memory; ptr and len land in regs.
    pub fn write_str(&mut self, a: &mut Asm, ptr: u32, len: u32) {
        let s = len; // reuse len reg briefly to hold the string
        a.set_local(s);
        self.slot(a, SLOT_TMP);
        self.i(a, 0);
        self.set(a, "length");
        self.slot(a, SLOT_TMP);
        a.get_local(s);
        self.callv(a, "writeUTFBytes", 1);
        self.slot(a, SLOT_TMP);
        self.get(a, "length");
        a.op(op::CONVERT_I);
        a.set_local(len);
        self.recv(a);
        a.get_local(len);
        let alloc = self.export("tbf_alloc");
        self.callp(a, &alloc, 1);
        a.set_local(ptr);
        let skip = a.new_label();
        a.get_local(len);
        a.branch(op::IFFALSE, skip);
        self.mem(a);
        a.get_local(ptr);
        self.set(a, "position");
        self.mem(a);
        self.slot(a, SLOT_TMP);
        self.i(a, 0);
        a.get_local(len);
        self.callv(a, "writeBytes", 3);
        a.place(skip, false);
    }
    pub fn free(&mut self, a: &mut Asm, ptr: u32, len: u32) {
        self.recv(a);
        a.get_local(ptr);
        a.get_local(len);
        let f = self.export("tbf_free");
        self.callv(a, &f, 2);
    }
    pub fn listen(&mut self, a: &mut Asm, event: &str, handler: &str) {
        // [target] -> target.addEventListener(event, W.handler)
        self.s(a, event);
        a.get_local(0);
        self.get(a, handler);
        self.callv(a, "addEventListener", 2);
    }
    /// Math.<name>(args already pushed after this call's receiver)
    pub fn math_begin(&mut self, a: &mut Asm) {
        self.lex(a, "", "Math");
    }
    pub fn ret_i(&mut self, a: &mut Asm, v: i32) {
        self.i(a, v);
        a.op(op::RETURNVALUE);
    }
}

pub fn numeric_helpers(g: &mut G) {
    g.method("h_rotl", 2, |g, a| {
        a.get_local(1);
        a.get_local(2);
        a.op(op::LSHIFT);
        a.get_local(1);
        g.i(a, 32);
        a.get_local(2);
        g.i(a, 31);
        a.op(op::BITAND);
        a.op(op::SUBTRACT_I);
        a.op(op::URSHIFT);
        a.op(op::BITOR);
        a.op(op::RETURNVALUE);
    });
    g.method("h_rotr", 2, |g, a| {
        a.get_local(1);
        a.get_local(2);
        a.op(op::URSHIFT);
        a.get_local(1);
        g.i(a, 32);
        a.get_local(2);
        g.i(a, 31);
        a.op(op::BITAND);
        a.op(op::SUBTRACT_I);
        a.op(op::LSHIFT);
        a.op(op::BITOR);
        a.op(op::RETURNVALUE);
    });
    g.method("h_clz", 1, |g, a| {
        let nz = a.new_label();
        a.get_local(1);
        g.i(a, 0);
        a.branch(op::IFNE, nz);
        g.ret_i(a, 32);
        a.place(nz, false);
        g.i(a, 0);
        a.set_local(2);
        let lp = a.new_label();
        let done = a.new_label();
        a.place(lp, true);
        a.get_local(1);
        g.i(a, 0);
        a.branch(op::IFLT, done);
        a.get_local(2);
        a.op(op::INCREMENT_I);
        a.set_local(2);
        a.get_local(1);
        g.i(a, 1);
        a.op(op::LSHIFT);
        a.set_local(1);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        a.get_local(2);
        a.op(op::RETURNVALUE);
    });
    g.method("h_ctz", 1, |g, a| {
        let nz = a.new_label();
        a.get_local(1);
        g.i(a, 0);
        a.branch(op::IFNE, nz);
        g.ret_i(a, 32);
        a.place(nz, false);
        g.i(a, 0);
        a.set_local(2);
        let lp = a.new_label();
        let done = a.new_label();
        a.place(lp, true);
        a.get_local(1);
        g.i(a, 1);
        a.op(op::BITAND);
        a.branch(op::IFTRUE, done);
        a.get_local(2);
        a.op(op::INCREMENT_I);
        a.set_local(2);
        a.get_local(1);
        g.i(a, 1);
        a.op(op::RSHIFT);
        a.set_local(1);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        a.get_local(2);
        a.op(op::RETURNVALUE);
    });
    g.method("h_popcnt", 1, |g, a| {
        g.i(a, 0);
        a.set_local(2);
        let lp = a.new_label();
        let done = a.new_label();
        a.place(lp, true);
        a.get_local(1);
        a.branch(op::IFFALSE, done);
        a.get_local(1);
        a.get_local(1);
        g.i(a, 1);
        a.op(op::SUBTRACT_I);
        a.op(op::BITAND);
        a.set_local(1);
        a.get_local(2);
        a.op(op::INCREMENT_I);
        a.set_local(2);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        a.get_local(2);
        a.op(op::RETURNVALUE);
    });
    g.method("h_ftrunc", 1, |g, a| {
        let neg = a.new_label();
        a.get_local(1);
        g.i(a, 0);
        a.branch(op::IFLT, neg);
        g.math_begin(a);
        a.get_local(1);
        g.callp(a, "floor", 1);
        a.op(op::RETURNVALUE);
        a.place(neg, false);
        g.math_begin(a);
        a.get_local(1);
        g.callp(a, "ceil", 1);
        a.op(op::RETURNVALUE);
    });
    g.method("h_fnearest", 1, |g, a| {
        g.math_begin(a);
        a.get_local(1);
        g.callp(a, "round", 1);
        a.set_local(2);
        let ret = a.new_label();
        a.get_local(2);
        a.get_local(1);
        a.op(op::SUBTRACT);
        g.d(a, 0.5);
        a.branch(op::IFNE, ret);
        a.get_local(2);
        g.i(a, 2);
        a.op(op::MODULO);
        g.i(a, 0);
        a.branch(op::IFEQ, ret);
        a.get_local(2);
        g.i(a, 1);
        a.op(op::SUBTRACT);
        a.op(op::RETURNVALUE);
        a.place(ret, false);
        a.get_local(2);
        a.op(op::RETURNVALUE);
    });
    for (name, m) in [("h_fmin", "min"), ("h_fmax", "max")] {
        g.method(name, 2, |g, a| {
            g.math_begin(a);
            a.get_local(1);
            a.get_local(2);
            g.callp(a, m, 2);
            a.op(op::RETURNVALUE);
        });
    }
    g.method("h_fcopysign", 2, |g, a| {
        let neg = a.new_label();
        let pos = a.new_label();
        a.get_local(2);
        g.i(a, 0);
        a.branch(op::IFLT, neg);
        a.get_local(2);
        g.i(a, 0);
        a.branch(op::IFNE, pos);
        g.i(a, 1);
        a.get_local(2);
        a.op(op::DIVIDE);
        g.i(a, 0);
        a.branch(op::IFLT, neg);
        a.place(pos, false);
        g.math_begin(a);
        a.get_local(1);
        g.callp(a, "abs", 1);
        a.op(op::RETURNVALUE);
        a.place(neg, false);
        g.math_begin(a);
        a.get_local(1);
        g.callp(a, "abs", 1);
        a.op(op::NEGATE);
        a.op(op::RETURNVALUE);
    });
    g.method("h_sats", 1, |g, a| {
        let nan = a.new_label();
        let hi = a.new_label();
        let lo = a.new_label();
        a.get_local(1);
        a.get_local(1);
        a.branch(op::IFNE, nan);
        a.get_local(1);
        g.d(a, 2147483647.0);
        a.branch(op::IFGE, hi);
        a.get_local(1);
        g.d(a, -2147483648.0);
        a.branch(op::IFLE, lo);
        a.get_local(1);
        a.op(op::CONVERT_I);
        a.op(op::RETURNVALUE);
        a.place(nan, false);
        g.ret_i(a, 0);
        a.place(hi, false);
        g.ret_i(a, i32::MAX);
        a.place(lo, false);
        g.ret_i(a, i32::MIN);
    });
    g.method("h_satu", 1, |g, a| {
        let zero = a.new_label();
        let hi = a.new_label();
        a.get_local(1);
        a.get_local(1);
        a.branch(op::IFNE, zero);
        a.get_local(1);
        g.i(a, 0);
        a.branch(op::IFLE, zero);
        a.get_local(1);
        g.d(a, 4294967295.0);
        a.branch(op::IFGE, hi);
        a.get_local(1);
        a.op(op::CONVERT_U);
        a.op(op::CONVERT_I);
        a.op(op::RETURNVALUE);
        a.place(zero, false);
        g.ret_i(a, 0);
        a.place(hi, false);
        g.ret_i(a, -1);
    });
    g.method("h_memsize", 0, |g, a| {
        g.mem(a);
        g.get(a, "length");
        g.i(a, 65536);
        a.op(op::DIVIDE);
        a.op(op::CONVERT_I);
        a.op(op::RETURNVALUE);
    });
    g.method("h_memgrow", 1, |g, a| {
        g.mem(a);
        g.get(a, "length");
        g.i(a, 65536);
        a.op(op::DIVIDE);
        a.op(op::CONVERT_I);
        a.set_local(2);
        a.get_local(2);
        a.get_local(1);
        a.op(op::ADD_I);
        a.set_local(3);
        let ok = a.new_label();
        a.get_local(3);
        g.i(a, 16384);
        a.branch(op::IFLE, ok);
        g.ret_i(a, -1);
        a.place(ok, false);
        g.mem(a);
        a.get_local(3);
        g.i(a, 65536);
        a.op(op::MULTIPLY);
        g.set(a, "length");
        g.lex(a, "flash.system", "ApplicationDomain");
        g.get(a, "currentDomain");
        g.mem(a);
        g.set(a, "domainMemory");
        a.get_local(2);
        a.op(op::RETURNVALUE);
    });
    g.method("h_memcopy", 3, |g, a| {
        let go = a.new_label();
        a.get_local(3);
        a.branch(op::IFTRUE, go);
        a.op(op::RETURNVOID);
        a.place(go, false);
        g.slot(a, SLOT_TMP);
        g.i(a, 0);
        g.set(a, "position");
        g.slot(a, SLOT_TMP);
        g.mem(a);
        a.get_local(2);
        a.get_local(3);
        g.callv(a, "writeBytes", 3);
        g.mem(a);
        a.get_local(1);
        g.set(a, "position");
        g.mem(a);
        g.slot(a, SLOT_TMP);
        g.i(a, 0);
        a.get_local(3);
        g.callv(a, "writeBytes", 3);
        a.op(op::RETURNVOID);
    });
    // memory.fill: short fills byte by byte, long ones with native
    // ByteArray.writeBytes from a 64 KiB template (the kernel zeroes
    // megabytes at boot; a byte loop took over a minute).
    g.method("h_memfill", 3, |g, a| {
        // (dst 1, val 2, n 3); r4 buf, r5 k, r6 i
        a.get_local(2);
        g.i(a, 255);
        a.op(op::BITAND);
        a.set_local(2);
        let big = a.new_label();
        a.get_local(3);
        g.i(a, 256);
        a.branch(op::IFGE, big);
        let lp = a.new_label();
        let done = a.new_label();
        a.place(lp, true);
        a.get_local(3);
        g.i(a, 0);
        a.branch(op::IFLE, done);
        a.get_local(2);
        a.get_local(1);
        a.op(op::SI8);
        a.get_local(1);
        a.op(op::INCREMENT_I);
        a.set_local(1);
        a.get_local(3);
        a.op(op::DECREMENT_I);
        a.set_local(3);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        a.op(op::RETURNVOID);
        a.place(big, false);
        // template for this byte value
        let have = a.new_label();
        let make = a.new_label();
        g.slot(a, SLOT_FILLBUF);
        a.set_local(4);
        a.get_local(4);
        a.branch(op::IFFALSE, make);
        g.slot(a, SLOT_FILLVAL);
        a.get_local(2);
        a.branch(op::IFEQ, have);
        a.place(make, false);
        g.new0(a, "flash.utils", "ByteArray");
        a.set_local(4);
        a.get_local(4);
        g.i(a, 65536);
        g.set(a, "length");
        let filled = a.new_label();
        a.get_local(2);
        a.branch(op::IFFALSE, filled);
        g.i(a, 0);
        a.set_local(6);
        let flp = a.new_label();
        a.place(flp, true);
        a.get_local(4);
        a.get_local(2);
        g.callv(a, "writeByte", 1);
        a.get_local(6);
        a.op(op::INCREMENT_I);
        a.set_local(6);
        a.get_local(6);
        g.i(a, 65536);
        a.branch(op::IFLT, flp);
        a.place(filled, false);
        a.get_local(4);
        g.set_slot(a, SLOT_FILLBUF);
        a.get_local(2);
        g.set_slot(a, SLOT_FILLVAL);
        a.place(have, false);
        // copy in 64 KiB chunks
        let clp = a.new_label();
        let cdone = a.new_label();
        a.place(clp, true);
        a.get_local(3);
        g.i(a, 0);
        a.branch(op::IFLE, cdone);
        a.get_local(3);
        a.set_local(5);
        let small = a.new_label();
        a.get_local(5);
        g.i(a, 65536);
        a.branch(op::IFLE, small);
        g.i(a, 65536);
        a.set_local(5);
        a.place(small, false);
        g.mem(a);
        a.get_local(1);
        g.set(a, "position");
        g.mem(a);
        a.get_local(4);
        g.i(a, 0);
        a.get_local(5);
        g.callv(a, "writeBytes", 3);
        a.get_local(1);
        a.get_local(5);
        a.op(op::ADD_I);
        a.set_local(1);
        a.get_local(3);
        a.get_local(5);
        a.op(op::SUBTRACT_I);
        a.set_local(3);
        a.branch(op::JUMP, clp);
        a.place(cdone, false);
        a.op(op::RETURNVOID);
    });
}

/// Emits the class method `f{index}` for one wasm import.
pub fn import_shim(g: &mut G, index: u32, module: &str, name: &str, params: u32, has_result: bool) {
    let mname = fname(index);
    let full = format!("{module}.{name}");
    let ret_void_or = |g: &mut G, a: &mut Asm, v: i32| {
        if has_result {
            g.ret_i(a, v);
        } else {
            a.op(op::RETURNVOID);
        }
    };
    g.method(&mname, params, |g, a| {
        match (module, name) {
            ("wasi_snapshot_preview1", "fd_write") => {
                // (fd, iovs, iovs_len, nwritten) ; r5 = total, r6 = i, r7 = ptr, r8 = len
                g.i(a, 0);
                a.set_local(5);
                g.i(a, 0);
                a.set_local(6);
                let lp = a.new_label();
                let done = a.new_label();
                a.place(lp, true);
                a.get_local(6);
                a.get_local(3);
                a.branch(op::IFGE, done);
                a.get_local(2);
                a.get_local(6);
                g.i(a, 8);
                a.op(op::MULTIPLY_I);
                a.op(op::ADD_I);
                a.op(op::DUP);
                a.op(op::LI32);
                a.set_local(7);
                g.i(a, 4);
                a.op(op::ADD_I);
                a.op(op::LI32);
                a.set_local(8);
                let skip = a.new_label();
                a.get_local(8);
                a.branch(op::IFFALSE, skip);
                g.read_str(a, 7, 8);
                g.trace(a);
                a.place(skip, false);
                a.get_local(5);
                a.get_local(8);
                a.op(op::ADD_I);
                a.set_local(5);
                a.get_local(6);
                a.op(op::INCREMENT_I);
                a.set_local(6);
                a.branch(op::JUMP, lp);
                a.place(done, false);
                a.get_local(5);
                a.get_local(4);
                a.op(op::SI32);
                g.ret_i(a, 0);
            }
            ("wasi_snapshot_preview1", "clock_time_get") => {
                // last param is the out pointer
                let out = params;
                g.lex(a, "", "Date");
                a.construct(0);
                g.callp(a, "getTime", 0);
                g.d(a, 1_000_000.0);
                a.op(op::MULTIPLY);
                a.set_local(out + 1);
                // lo
                a.get_local(out + 1);
                g.d(a, 4294967296.0);
                a.op(op::MODULO);
                a.get_local(out);
                a.op(op::SI32);
                // hi
                g.math_begin(a);
                a.get_local(out + 1);
                g.d(a, 4294967296.0);
                a.op(op::DIVIDE);
                g.callp(a, "floor", 1);
                a.get_local(out);
                g.i(a, 4);
                a.op(op::ADD_I);
                a.op(op::SI32);
                g.ret_i(a, 0);
            }
            ("wasi_snapshot_preview1", "random_get") => {
                let lp = a.new_label();
                let done = a.new_label();
                g.i(a, 0);
                a.set_local(3);
                a.place(lp, true);
                a.get_local(3);
                a.get_local(2);
                a.branch(op::IFGE, done);
                g.math_begin(a);
                g.callp(a, "random", 0);
                g.i(a, 256);
                a.op(op::MULTIPLY);
                a.op(op::CONVERT_I);
                a.get_local(1);
                a.get_local(3);
                a.op(op::ADD_I);
                a.op(op::SI8);
                a.get_local(3);
                a.op(op::INCREMENT_I);
                a.set_local(3);
                a.branch(op::JUMP, lp);
                a.place(done, false);
                g.ret_i(a, 0);
            }
            ("wasi_snapshot_preview1", "environ_sizes_get") | ("wasi_snapshot_preview1", "args_sizes_get") => {
                g.i(a, 0);
                a.get_local(1);
                a.op(op::SI32);
                g.i(a, 0);
                a.get_local(2);
                a.op(op::SI32);
                g.ret_i(a, 0);
            }
            ("wasi_snapshot_preview1", "environ_get") | ("wasi_snapshot_preview1", "args_get") => g.ret_i(a, 0),
            ("wasi_snapshot_preview1", "fd_fdstat_get") => {
                for k in 0..6 {
                    g.i(a, 0);
                    a.get_local(2);
                    g.i(a, k * 4);
                    a.op(op::ADD_I);
                    a.op(op::SI32);
                }
                g.i(a, 2); // character device
                a.get_local(2);
                a.op(op::SI8);
                g.ret_i(a, 0);
            }
            ("wasi_snapshot_preview1", "fd_close") | ("wasi_snapshot_preview1", "sched_yield")
            | ("wasi_snapshot_preview1", "poll_oneoff") => ret_void_or(g, a, 0),
            ("wasi_snapshot_preview1", "fd_read") => {
                g.i(a, 0);
                a.get_local(4);
                a.op(op::SI32);
                g.ret_i(a, 0);
            }
            ("wasi_snapshot_preview1", "proc_exit") => {
                g.s(a, "proc_exit");
                a.op(op::THROW);
            }
            ("wasi_snapshot_preview1", _) => ret_void_or(g, a, 8), // EBADF
            ("env", "setTempRet0") => {
                a.get_local(1);
                g.set_slot(a, SLOT_TEXT + 1);
                a.op(op::RETURNVOID);
            }
            ("env", "getTempRet0") => {
                g.slot(a, SLOT_TEXT + 1);
                a.op(op::RETURNVALUE);
            }
            ("env", "wasm2js_scratch_load_i32") => {
                a.get_local(1);
                g.i(a, 4);
                a.op(op::MULTIPLY_I);
                g.i(a, SCRATCH);
                a.op(op::ADD_I);
                a.op(op::LI32);
                a.op(op::RETURNVALUE);
            }
            ("env", "wasm2js_scratch_store_i32") => {
                a.get_local(2);
                a.get_local(1);
                g.i(a, 4);
                a.op(op::MULTIPLY_I);
                g.i(a, SCRATCH);
                a.op(op::ADD_I);
                a.op(op::SI32);
                a.op(op::RETURNVOID);
            }
            ("env", "wasm2js_scratch_load_f64") => {
                g.i(a, SCRATCH);
                a.op(op::LF64);
                a.op(op::RETURNVALUE);
            }
            ("env", "wasm2js_scratch_store_f64") => {
                a.get_local(1);
                g.i(a, SCRATCH);
                a.op(op::SF64);
                a.op(op::RETURNVOID);
            }
            ("env", "wasm2js_scratch_load_f32") => {
                g.i(a, SCRATCH);
                a.op(op::LF32);
                a.op(op::RETURNVALUE);
            }
            ("env", "wasm2js_scratch_store_f32") => {
                a.get_local(1);
                g.i(a, SCRATCH);
                a.op(op::SF32);
                a.op(op::RETURNVOID);
            }
            ("tbhost", "log") => {
                g.read_str(a, 1, 2);
                g.trace(a);
                a.op(op::RETURNVOID);
            }
            ("tbhost", "start_fetch") => start_fetch(g, a),
            ("tbhost", "cancel_fetch") => a.op(op::RETURNVOID),
            (m, n) if m.starts_with("[export]") && n.starts_with("[resource-new]") => {
                a.get_local(1);
                a.op(op::RETURNVALUE);
            }
            _ => {
                g.s(a, &format!("[wasm2swf] unimplemented import {full}"));
                g.trace(a);
                ret_void_or(g, a, 0);
            }
        }
    });
}

/// tbhost.start_fetch(meta_ptr, meta_len, body_ptr, body_len) -> i32
fn start_fetch(g: &mut G, a: &mut Asm) {
    // r5 = lines, r6 = request, r7 = loader, r8 = record, r9 = i, r10 = line, r11 = tab, r12 = name
    g.read_str(a, 1, 2);
    g.s(a, "\n");
    g.callp(a, "split", 1);
    a.set_local(5);
    g.lex(a, "flash.net", "URLRequest");
    a.get_local(5);
    g.i(a, 2);
    let late = g.abc.pool.pub_late();
    a.get_prop_late(late);
    a.construct(1);
    a.set_local(6);
    // POST?
    let not_post = a.new_label();
    a.get_local(5);
    g.i(a, 1);
    a.get_prop_late(late);
    g.s(a, "POST");
    a.branch(op::IFNE, not_post);
    a.get_local(6);
    g.s(a, "POST");
    g.set(a, "method");
    a.place(not_post, false);
    // body
    let no_body = a.new_label();
    a.get_local(4);
    a.branch(op::IFFALSE, no_body);
    g.new0(a, "flash.utils", "ByteArray");
    a.set_local(7);
    a.get_local(7);
    g.mem(a);
    a.get_local(3);
    a.get_local(4);
    g.callv(a, "writeBytes", 3);
    a.get_local(6);
    a.get_local(7);
    g.set(a, "data");
    a.place(no_body, false);
    // headers: keep content-type and accept*
    g.i(a, 3);
    a.set_local(9);
    let lp = a.new_label();
    let done = a.new_label();
    let next = a.new_label();
    a.place(lp, true);
    a.get_local(9);
    a.get_local(5);
    g.get(a, "length");
    a.branch(op::IFGE, done);
    a.get_local(5);
    a.get_local(9);
    a.get_prop_late(late);
    a.set_local(10);
    a.get_local(10);
    g.s(a, "\t");
    g.callp(a, "indexOf", 1);
    a.set_local(11);
    a.get_local(11);
    g.i(a, 1);
    a.branch(op::IFLT, next);
    a.get_local(10);
    g.i(a, 0);
    a.get_local(11);
    g.callp(a, "substring", 2);
    g.callp(a, "toLowerCase", 0);
    a.set_local(12);
    let keep = a.new_label();
    for h in ["content-type", "accept", "accept-language"] {
        a.get_local(12);
        g.s(a, h);
        a.branch(op::IFEQ, keep);
    }
    a.branch(op::JUMP, next);
    a.place(keep, false);
    a.get_local(6);
    g.get(a, "requestHeaders");
    g.lex(a, "flash.net", "URLRequestHeader");
    a.get_local(12);
    a.get_local(10);
    a.get_local(11);
    g.i(a, 1);
    a.op(op::ADD_I);
    g.callp(a, "substring", 1);
    a.construct(2);
    g.callv(a, "push", 1);
    a.place(next, false);
    a.get_local(9);
    a.op(op::INCREMENT_I);
    a.set_local(9);
    a.branch(op::JUMP, lp);
    a.place(done, false);
    // loader
    g.new0(a, "flash.net", "URLLoader");
    a.set_local(7);
    a.get_local(7);
    g.s(a, "binary");
    g.set(a, "dataFormat");
    // record {id, status}
    g.s(a, "id");
    a.get_local(5);
    g.i(a, 0);
    a.get_prop_late(late);
    a.op(op::CONVERT_D);
    g.s(a, "status");
    g.i(a, 0);
    a.new_object(2);
    a.set_local(8);
    g.slot(a, SLOT_PENDING);
    a.get_local(7);
    a.get_local(8);
    a.set_prop_late(late);
    for (ev, h) in [
        ("complete", "h_fetch_done"),
        ("ioError", "h_fetch_err"),
        ("securityError", "h_fetch_err"),
        ("httpStatus", "h_fetch_status"),
    ] {
        a.get_local(7);
        g.listen(a, ev, h);
    }
    a.get_local(7);
    a.get_local(6);
    g.callv(a, "load", 1);
    g.ret_i(a, 1);
}

/// Fetch completion handlers.
pub fn fetch_handlers(g: &mut G) {
    let late = g.abc.pool.pub_late();
    g.method("h_fetch_status", 1, |g, a| {
        g.slot(a, SLOT_PENDING);
        a.get_local(1);
        g.get(a, "target");
        a.get_prop_late(late);
        a.set_local(2);
        let skip = a.new_label();
        a.get_local(2);
        a.branch(op::IFFALSE, skip);
        a.get_local(2);
        a.get_local(1);
        g.get(a, "status");
        g.set(a, "status");
        a.place(skip, false);
        a.op(op::RETURNVOID);
    });
    // complete(id, status, body ByteArray or null)
    // r1=event r2=loader r3=rec r4=data r5=hp r6=hl r7=bp r8=bl r9=status
    for (name, ok) in [("h_fetch_done", true), ("h_fetch_err", false)] {
        g.method(name, 1, |g, a| {
            a.get_local(1);
            g.get(a, "target");
            a.set_local(2);
            g.slot(a, SLOT_PENDING);
            a.get_local(2);
            a.get_prop_late(late);
            a.set_local(3);
            let have = a.new_label();
            a.get_local(3);
            a.branch(op::IFTRUE, have);
            a.op(op::RETURNVOID);
            a.place(have, false);
            g.slot(a, SLOT_PENDING);
            a.get_local(2);
            let dl = g.abc.pool.pub_late();
            a.op_u30(0x6A, dl, -1); // deleteproperty
            a.op(op::POP);
            a.get_local(3);
            g.get(a, "status");
            a.op(op::CONVERT_I);
            a.set_local(9);
            if ok {
                let st = a.new_label();
                a.get_local(9);
                a.branch(op::IFTRUE, st);
                g.i(a, 200);
                a.set_local(9);
                a.place(st, false);
                a.get_local(2);
                g.get(a, "data");
                a.set_local(4);
                a.get_local(4);
                g.get(a, "length");
                a.op(op::CONVERT_I);
                a.set_local(8);
            } else {
                // A non-2xx status still answers with that status, empty body.
                let has_status = a.new_label();
                a.get_local(9);
                a.branch(op::IFTRUE, has_status);
                g.recv(a);
                a.get_local(3);
                g.get(a, "id");
                g.i(a, 1);
                g.i(a, 0);
                g.i(a, 0);
                g.i(a, 0);
                g.i(a, 0);
                g.i(a, 0);
                let cf = g.export("tbf_complete_fetch");
                g.callv(a, &cf, 7);
                a.op(op::RETURNVOID);
                a.place(has_status, false);
                g.i(a, 0);
                a.set_local(8);
            }
            // body into wasm memory
            g.recv(a);
            a.get_local(8);
            let alloc = g.export("tbf_alloc");
            g.callp(a, &alloc, 1);
            a.set_local(7);
            let nob = a.new_label();
            a.get_local(8);
            a.branch(op::IFFALSE, nob);
            g.mem(a);
            a.get_local(7);
            g.set(a, "position");
            g.mem(a);
            a.get_local(4);
            g.i(a, 0);
            a.get_local(8);
            g.callv(a, "writeBytes", 3);
            a.place(nob, false);
            g.recv(a);
            a.get_local(3);
            g.get(a, "id");
            g.i(a, -1);
            a.get_local(9);
            g.i(a, 0);
            g.i(a, 0);
            a.get_local(7);
            a.get_local(8);
            let cf = g.export("tbf_complete_fetch");
            g.callv(a, &cf, 7);
            g.free(a, 7, 8);
            a.op(op::RETURNVOID);
        });
    }
}

/// UI: boot, frame loop, and input handlers.
pub fn browser_ui(g: &mut G) {
    let tf = |g: &mut G, a: &mut Asm, x: i32, y: i32, w: i32, h: i32, text: &str, input: bool| {
        g.new0(a, "flash.text", "TextField");
        for (prop, v) in [("x", x), ("y", y), ("width", w), ("height", h)] {
            a.op(op::DUP);
            g.i(a, v);
            g.set(a, prop);
        }
        a.op(op::DUP);
        g.s(a, text);
        g.set(a, "text");
        if input {
            a.op(op::DUP);
            g.s(a, "input");
            g.set(a, "type");
            a.op(op::DUP);
            a.op(op::PUSHTRUE);
            g.set(a, "border");
            a.op(op::DUP);
            a.op(op::PUSHTRUE);
            g.set(a, "background");
        } else {
            a.op(op::DUP);
            a.op(op::PUSHFALSE);
            g.set(a, "selectable");
        }
    };
    g.method("ui_setup", 0, |g, a| {
        // r1 = main
        g.slot(a, SLOT_MAIN);
        a.set_local(1);
        a.get_local(1);
        g.get(a, "stage");
        a.set_local(2);
        a.get_local(2);
        g.s(a, "noScale");
        g.set(a, "scaleMode");
        a.get_local(2);
        g.s(a, "TL");
        g.set(a, "align");
        // buttons
        let mut x = 2;
        for (label, handler) in [("<", "h_back"), (">", "h_fwd"), ("R", "h_reload")] {
            tf(g, a, x, 3, 20, 20, label, false);
            a.op(op::DUP);
            a.op(op::PUSHTRUE);
            g.set(a, "border");
            a.op(op::DUP);
            g.listen(a, "mouseDown", handler);
            a.get_local(1);
            a.op(op::SWAP);
            g.callv(a, "addChild", 1);
            x += 22;
        }
        tf(g, a, x, 3, STAGE_W - x - 4, 20, "https://example.com/", true);
        a.op(op::DUP);
        g.set_slot(a, SLOT_URLTF);
        a.op(op::DUP);
        g.listen(a, "keyDown", "h_urlkey");
        a.get_local(1);
        a.op(op::SWAP);
        g.callv(a, "addChild", 1);
        tf(g, a, 4, STAGE_H - STATUS_H, STAGE_W - 8, STATUS_H, "Starting engine...", false);
        a.op(op::DUP);
        g.set_slot(a, SLOT_STATUSTF);
        a.get_local(1);
        a.op(op::SWAP);
        g.callv(a, "addChild", 1);
        // page view
        g.lex(a, "flash.display", "BitmapData");
        g.i(a, STAGE_W);
        g.i(a, VIEW_H);
        a.op(op::PUSHFALSE);
        g.i(a, -1);
        a.construct(4);
        a.op(op::DUP);
        g.set_slot(a, SLOT_BD);
        a.set_local(3);
        g.lex(a, "flash.geom", "Rectangle");
        g.i(a, 0);
        g.i(a, 0);
        g.i(a, STAGE_W);
        g.i(a, VIEW_H);
        a.construct(4);
        g.set_slot(a, SLOT_RECT);
        g.new0(a, "flash.display", "Sprite");
        a.set_local(4);
        a.get_local(4);
        g.i(a, BAR_H);
        g.set(a, "y");
        a.get_local(4);
        g.lex(a, "flash.display", "Bitmap");
        a.get_local(3);
        a.construct(1);
        a.op(op::DUP);
        g.set_slot(a, SLOT_BITMAP);
        g.callv(a, "addChild", 1);
        // Invisible fill so the sprite is hit-testable (a Bitmap child alone
        // does not catch mouse events in Ruffle).
        a.get_local(4);
        g.get(a, "graphics");
        a.op(op::DUP);
        g.i(a, 0xFFFFFF);
        g.d(a, 0.0);
        g.callv(a, "beginFill", 2);
        a.op(op::DUP);
        g.i(a, 0);
        g.i(a, 0);
        g.i(a, STAGE_W);
        g.i(a, 4000);
        g.callv(a, "drawRect", 4);
        g.callv(a, "endFill", 0);
        a.get_local(4);
        g.set_slot(a, SLOT_SPRITE);
        g.i(a, 0);
        g.set_slot(a, SLOT_SCROLL);
        g.recv(a);
        g.callv(a, "apply_scroll", 0);
        for (ev, h) in [("mouseDown", "h_mdown"), ("mouseUp", "h_mup"), ("mouseWheel", "h_wheel")] {
            a.get_local(4);
            g.listen(a, ev, h);
        }
        a.get_local(1);
        a.get_local(4);
        g.callv(a, "addChild", 1);
        a.get_local(1);
        g.listen(a, "enterFrame", "h_frame");
        a.op(op::RETURNVOID);
    });

    g.method("h_frame", 1, |g, a| {
        // Engine not started yet: let a few frames render the UI first.
        let started = a.new_label();
        g.slot(a, SLOT_TAB);
        g.i(a, 0);
        a.branch(op::IFGE, started);
        g.slot(a, SLOT_TEXT);
        g.i(a, 1);
        a.op(op::ADD_I);
        g.set_slot(a, SLOT_TEXT);
        let wait = a.new_label();
        g.slot(a, SLOT_TEXT);
        g.i(a, 3);
        a.branch(op::IFLT, wait);
        g.recv(a);
        g.callv(a, "engine_start", 0);
        a.place(wait, false);
        a.op(op::RETURNVOID);
        a.place(started, false);
        // flags = tbf_tick(tab, getTimer(), w, h)
        g.recv(a);
        g.slot(a, SLOT_TAB);
        let gt = g.abc.pool.qname("flash.utils", "getTimer");
        a.find_prop_strict(gt);
        a.call_prop(gt, 0);
        g.i(a, STAGE_W);
        g.i(a, VIEW_H);
        let tick = g.export("tbf_tick");
        g.callp(a, &tick, 4);
        a.set_local(2);
        let nf = a.new_label();
        a.get_local(2);
        g.i(a, 1);
        a.op(op::BITAND);
        a.branch(op::IFFALSE, nf);
        g.recv(a);
        let fh = g.export("tbf_frame_h");
        g.callp(a, &fh, 0);
        a.set_local(5);
        let same = a.new_label();
        g.slot(a, SLOT_BD);
        g.get(a, "height");
        a.get_local(5);
        a.branch(op::IFEQ, same);
        g.lex(a, "flash.display", "BitmapData");
        g.i(a, STAGE_W);
        a.get_local(5);
        a.op(op::PUSHFALSE);
        g.i(a, -1);
        a.construct(4);
        g.set_slot(a, SLOT_BD);
        g.slot(a, SLOT_BITMAP);
        g.slot(a, SLOT_BD);
        g.set(a, "bitmapData");
        g.lex(a, "flash.geom", "Rectangle");
        g.i(a, 0);
        g.i(a, 0);
        g.i(a, STAGE_W);
        a.get_local(5);
        a.construct(4);
        g.set_slot(a, SLOT_RECT);
        a.place(same, false);
        g.recv(a);
        g.callv(a, "apply_scroll", 0);
        g.mem(a);
        g.recv(a);
        let fp = g.export("tbf_frame_ptr");
        g.callp(a, &fp, 0);
        g.set(a, "position");
        g.slot(a, SLOT_BD);
        g.slot(a, SLOT_RECT);
        g.mem(a);
        g.callv(a, "setPixels", 2);
        a.place(nf, false);
        let ns = a.new_label();
        a.get_local(2);
        g.i(a, 2);
        a.op(op::BITAND);
        a.branch(op::IFFALSE, ns);
        g.recv(a);
        let st = g.export("tbf_status");
        g.callp(a, &st, 0);
        a.set_local(4);
        g.recv(a);
        let rp = g.export("tbf_result_ptr");
        g.callp(a, &rp, 0);
        a.set_local(3);
        g.slot(a, SLOT_STATUSTF);
        g.read_str(a, 3, 4);
        g.set(a, "text");
        a.place(ns, false);
        let nu = a.new_label();
        a.get_local(2);
        g.i(a, 4);
        a.op(op::BITAND);
        a.branch(op::IFFALSE, nu);
        g.recv(a);
        g.slot(a, SLOT_TAB);
        let u = g.export("tbf_url");
        g.callp(a, &u, 1);
        a.set_local(4);
        g.recv(a);
        g.callp(a, &rp, 0);
        a.set_local(3);
        g.slot(a, SLOT_URLTF);
        g.read_str(a, 3, 4);
        g.set(a, "text");
        g.i(a, 0);
        g.set_slot(a, SLOT_SCROLL);
        g.recv(a);
        g.callv(a, "apply_scroll", 0);
        a.place(nu, false);
        // trace events/log lines Rust queued
        let nl = a.new_label();
        a.get_local(2);
        g.i(a, 8);
        a.op(op::BITAND);
        a.branch(op::IFFALSE, nl);
        g.recv(a);
        let lg = g.export("tbf_take_log");
        g.callp(a, &lg, 0);
        a.set_local(4);
        g.recv(a);
        g.callp(a, &rp, 0);
        a.set_local(3);
        g.read_str(a, 3, 4);
        g.trace(a);
        a.place(nl, false);
        a.op(op::RETURNVOID);
    });

    g.method("h_urlkey", 1, |g, a| {
        let go = a.new_label();
        a.get_local(1);
        g.get(a, "keyCode");
        g.i(a, 13);
        a.branch(op::IFEQ, go);
        a.op(op::RETURNVOID);
        a.place(go, false);
        g.slot(a, SLOT_URLTF);
        g.get(a, "text");
        g.write_str(a, 2, 3);
        g.recv(a);
        g.slot(a, SLOT_TAB);
        a.get_local(2);
        a.get_local(3);
        let nav = g.export("tbf_navigate");
        g.callv(a, &nav, 3);
        g.free(a, 2, 3);
        g.slot(a, SLOT_MAIN);
        g.get(a, "stage");
        g.slot(a, SLOT_MAIN);
        g.set(a, "focus");
        a.op(op::RETURNVOID);
    });
    for (name, export) in [("h_back", "tbf_back"), ("h_fwd", "tbf_forward"), ("h_reload", "tbf_reload")] {
        g.method(name, 1, |g, a| {
            g.recv(a);
            g.slot(a, SLOT_TAB);
            let e = g.export(export);
            g.callv(a, &e, 1);
            a.op(op::RETURNVOID);
        });
    }
    for (name, kind) in [("h_mdown", 1), ("h_mup", 2)] {
        g.method(name, 1, |g, a| {
            g.recv(a);
            g.slot(a, SLOT_TAB);
            g.i(a, kind);
            a.get_local(1);
            g.get(a, "localX");
            a.get_local(1);
            g.get(a, "localY");
            g.i(a, 0);
            g.i(a, 0);
            let e = g.export("tbf_pointer");
            g.callv(a, &e, 6);
            a.op(op::RETURNVOID);
        });
    }
    g.method("h_wheel", 1, |g, a| {
        g.slot(a, SLOT_SCROLL);
        a.get_local(1);
        g.get(a, "delta");
        g.i(a, 40);
        a.op(op::MULTIPLY);
        a.op(op::SUBTRACT);
        g.set_slot(a, SLOT_SCROLL);
        g.recv(a);
        g.callv(a, "apply_scroll", 0);
        a.op(op::RETURNVOID);
    });
    // Clamps the scroll offset to the page bitmap and applies it.
    g.method("apply_scroll", 0, |g, a| {
        g.slot(a, SLOT_BD);
        g.get(a, "height");
        g.i(a, VIEW_H);
        a.op(op::SUBTRACT);
        a.set_local(1);
        let ok_hi = a.new_label();
        g.slot(a, SLOT_SCROLL);
        a.get_local(1);
        a.branch(op::IFLE, ok_hi);
        a.get_local(1);
        g.set_slot(a, SLOT_SCROLL);
        a.place(ok_hi, false);
        let ok_lo = a.new_label();
        g.slot(a, SLOT_SCROLL);
        g.i(a, 0);
        a.branch(op::IFGE, ok_lo);
        g.i(a, 0);
        g.set_slot(a, SLOT_SCROLL);
        a.place(ok_lo, false);
        g.slot(a, SLOT_SPRITE);
        g.lex(a, "flash.geom", "Rectangle");
        g.i(a, 0);
        g.slot(a, SLOT_SCROLL);
        g.i(a, STAGE_W);
        g.i(a, VIEW_H);
        a.construct(4);
        g.set(a, "scrollRect");
        a.op(op::RETURNVOID);
    });
}
