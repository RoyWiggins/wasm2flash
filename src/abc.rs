//! Minimal ABC (AVM2 bytecode) writer: constant pool, methods, classes,
//! scripts, and an assembler with labels and stack tracking.

use std::collections::HashMap;

pub fn u30(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn s24(out: &mut Vec<u8>, v: i32) {
    out.push(v as u8);
    out.push((v >> 8) as u8);
    out.push((v >> 16) as u8);
}

#[derive(Default)]
pub struct Pool {
    pub ints: Vec<i32>,
    int_map: HashMap<i32, u32>,
    pub doubles: Vec<f64>,
    dbl_map: HashMap<u64, u32>,
    pub strings: Vec<String>,
    str_map: HashMap<String, u32>,
    pub namespaces: Vec<(u8, u32)>,
    ns_map: HashMap<(u8, u32), u32>,
    pub ns_sets: Vec<Vec<u32>>,
    nss_map: HashMap<Vec<u32>, u32>,
    pub multinames: Vec<Vec<u8>>,
    mn_map: HashMap<Vec<u8>, u32>,
}

impl Pool {
    pub fn int(&mut self, v: i32) -> u32 {
        if let Some(&i) = self.int_map.get(&v) {
            return i;
        }
        self.ints.push(v);
        let i = self.ints.len() as u32;
        self.int_map.insert(v, i);
        i
    }
    pub fn double(&mut self, v: f64) -> u32 {
        let k = v.to_bits();
        if let Some(&i) = self.dbl_map.get(&k) {
            return i;
        }
        self.doubles.push(v);
        let i = self.doubles.len() as u32;
        self.dbl_map.insert(k, i);
        i
    }
    pub fn string(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.str_map.get(s) {
            return i;
        }
        self.strings.push(s.to_owned());
        let i = self.strings.len() as u32;
        self.str_map.insert(s.to_owned(), i);
        i
    }
    /// Package namespace (0x16).
    pub fn package_ns(&mut self, name: &str) -> u32 {
        let s = self.string(name);
        self.ns(0x16, s)
    }
    pub fn ns(&mut self, kind: u8, name: u32) -> u32 {
        if let Some(&i) = self.ns_map.get(&(kind, name)) {
            return i;
        }
        self.namespaces.push((kind, name));
        let i = self.namespaces.len() as u32;
        self.ns_map.insert((kind, name), i);
        i
    }
    pub fn ns_set(&mut self, set: Vec<u32>) -> u32 {
        if let Some(&i) = self.nss_map.get(&set) {
            return i;
        }
        self.ns_sets.push(set.clone());
        let i = self.ns_sets.len() as u32;
        self.nss_map.insert(set, i);
        i
    }
    fn mn(&mut self, bytes: Vec<u8>) -> u32 {
        if let Some(&i) = self.mn_map.get(&bytes) {
            return i;
        }
        self.multinames.push(bytes.clone());
        let i = self.multinames.len() as u32;
        self.mn_map.insert(bytes, i);
        i
    }
    /// QName in package `pkg`.
    pub fn qname(&mut self, pkg: &str, name: &str) -> u32 {
        let ns = self.package_ns(pkg);
        let n = self.string(name);
        let mut b = vec![0x07];
        u30(&mut b, ns);
        u30(&mut b, n);
        self.mn(b)
    }
    /// Public QName.
    pub fn pub_name(&mut self, name: &str) -> u32 {
        self.qname("", name)
    }
    /// MultinameL over the public namespace (runtime name).
    pub fn pub_late(&mut self) -> u32 {
        let ns = self.package_ns("");
        let set = self.ns_set(vec![ns]);
        let mut b = vec![0x1B];
        u30(&mut b, set);
        self.mn(b)
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        u30(out, if self.ints.is_empty() { 0 } else { self.ints.len() as u32 + 1 });
        for &v in &self.ints {
            u30(out, v as u32);
        }
        u30(out, 0); // uints
        u30(out, if self.doubles.is_empty() { 0 } else { self.doubles.len() as u32 + 1 });
        for &v in &self.doubles {
            out.extend_from_slice(&v.to_le_bytes());
        }
        u30(out, if self.strings.is_empty() { 0 } else { self.strings.len() as u32 + 1 });
        for s in &self.strings {
            u30(out, s.len() as u32);
            out.extend_from_slice(s.as_bytes());
        }
        u30(out, if self.namespaces.is_empty() { 0 } else { self.namespaces.len() as u32 + 1 });
        for &(k, n) in &self.namespaces {
            out.push(k);
            u30(out, n);
        }
        u30(out, if self.ns_sets.is_empty() { 0 } else { self.ns_sets.len() as u32 + 1 });
        for set in &self.ns_sets {
            u30(out, set.len() as u32);
            for &n in set {
                u30(out, n);
            }
        }
        u30(out, if self.multinames.is_empty() { 0 } else { self.multinames.len() as u32 + 1 });
        for m in &self.multinames {
            out.extend_from_slice(m);
        }
    }
}

pub enum TraitKind {
    Slot { slot_id: u32 },
    Method { method: u32 },
    Class { slot_id: u32, class: u32 },
}

pub struct Trait {
    pub name: u32,
    pub kind: TraitKind,
}

fn write_traits(out: &mut Vec<u8>, traits: &[Trait]) {
    u30(out, traits.len() as u32);
    for t in traits {
        u30(out, t.name);
        match t.kind {
            TraitKind::Slot { slot_id } => {
                out.push(0);
                u30(out, slot_id);
                u30(out, 0);
                u30(out, 0);
            }
            TraitKind::Method { method } => {
                out.push(1);
                u30(out, 0);
                u30(out, method);
            }
            TraitKind::Class { slot_id, class } => {
                out.push(4);
                u30(out, slot_id);
                u30(out, class);
            }
        }
    }
}

pub struct MethodInfo {
    pub params: u32,
    pub name: u32,
}

pub struct Body {
    pub method: u32,
    pub max_stack: u32,
    pub locals: u32,
    pub code: Vec<u8>,
    /// (from, to, target) catch-anything handlers.
    pub exceptions: Vec<(u32, u32, u32)>,
}

/// Methods with more code than this get a do-nothing exception handler.
/// Ruffle's dead-store elimination pass (run once per method, on its first
/// call) is a fixpoint analysis that takes minutes on huge methods, and it
/// skips any method that has an exception handler.
pub const DSE_SKIP_BYTES: usize = 16 * 1024;

pub struct Class {
    pub name: u32,
    pub super_name: u32,
    pub sealed: bool,
    pub iinit: u32,
    pub itraits: Vec<Trait>,
    pub cinit: u32,
    pub ctraits: Vec<Trait>,
}

#[derive(Default)]
pub struct Abc {
    pub pool: Pool,
    pub methods: Vec<MethodInfo>,
    pub bodies: Vec<Body>,
    pub classes: Vec<Class>,
    pub script_init: u32,
    pub script_traits: Vec<Trait>,
}

impl Abc {
    pub fn method(&mut self, name: &str, params: u32) -> u32 {
        let name = self.pool.string(name);
        self.methods.push(MethodInfo { params, name });
        (self.methods.len() - 1) as u32
    }
    pub fn body(&mut self, method: u32, asm: Asm) {
        let (mut code, max_stack, locals) = asm.finish();
        let mut exceptions = vec![];
        if code.len() > DSE_SKIP_BYTES {
            // nop covered by a handler that rethrows. Branch offsets are
            // relative, so prepending one byte moves nothing.
            let mut c = Vec::with_capacity(code.len() + 2);
            c.push(0x02);
            c.extend_from_slice(&code);
            let target = c.len() as u32;
            c.push(op::THROW);
            code = c;
            exceptions.push((0, 1, target));
        }
        self.bodies.push(Body { method, max_stack: max_stack.max(1), locals: locals.max(self.methods[method as usize].params + 1), code, exceptions });
    }

    pub fn write(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(&46u16.to_le_bytes());
        self.pool.write(&mut out);
        u30(&mut out, self.methods.len() as u32);
        for m in &self.methods {
            u30(&mut out, m.params);
            u30(&mut out, 0);
            for _ in 0..m.params {
                u30(&mut out, 0);
            }
            u30(&mut out, m.name);
            out.push(0);
        }
        u30(&mut out, 0); // metadata
        u30(&mut out, self.classes.len() as u32);
        for c in &self.classes {
            u30(&mut out, c.name);
            u30(&mut out, c.super_name);
            out.push(if c.sealed { 0x01 } else { 0x00 });
            u30(&mut out, 0); // interfaces
            u30(&mut out, c.iinit);
            write_traits(&mut out, &c.itraits);
        }
        for c in &self.classes {
            u30(&mut out, c.cinit);
            write_traits(&mut out, &c.ctraits);
        }
        u30(&mut out, 1);
        u30(&mut out, self.script_init);
        write_traits(&mut out, &self.script_traits);
        u30(&mut out, self.bodies.len() as u32);
        for b in &self.bodies {
            u30(&mut out, b.method);
            u30(&mut out, b.max_stack + 2);
            u30(&mut out, b.locals);
            u30(&mut out, 0);
            u30(&mut out, 2);
            u30(&mut out, b.code.len() as u32);
            out.extend_from_slice(&b.code);
            u30(&mut out, b.exceptions.len() as u32);
            for &(from, to, target) in &b.exceptions {
                u30(&mut out, from);
                u30(&mut out, to);
                u30(&mut out, target);
                u30(&mut out, 0); // any type
                u30(&mut out, 0); // no variable name
            }
            u30(&mut out, 0); // traits
        }
        out
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Label(pub u32);

/// Assembler with label fixups and a running stack-depth tracker.
pub struct Asm {
    pub code: Vec<u8>,
    depth: i32,
    reachable: bool,
    max: i32,
    pub max_local: u32,
    labels: Vec<(Option<usize>, Option<i32>)>,
    // (position of the s24 field, offset base, label)
    fixups: Vec<(usize, usize, Label)>,
}

pub mod op {
    pub const LABEL: u8 = 0x09;
    pub const JUMP: u8 = 0x10;
    pub const IFTRUE: u8 = 0x11;
    pub const IFFALSE: u8 = 0x12;
    pub const IFEQ: u8 = 0x13;
    pub const IFNE: u8 = 0x14;
    pub const IFLT: u8 = 0x15;
    pub const IFLE: u8 = 0x16;
    pub const IFGT: u8 = 0x17;
    pub const IFGE: u8 = 0x18;
    pub const IFSTRICTEQ: u8 = 0x19;
    pub const IFSTRICTNE: u8 = 0x1A;
    pub const PUSHNULL: u8 = 0x20;
    pub const PUSHUNDEFINED: u8 = 0x21;
    pub const PUSHTRUE: u8 = 0x26;
    pub const PUSHFALSE: u8 = 0x27;
    pub const PUSHNAN: u8 = 0x28;
    pub const POP: u8 = 0x29;
    pub const DUP: u8 = 0x2A;
    pub const SWAP: u8 = 0x2B;
    pub const PUSHSCOPE: u8 = 0x30;
    pub const POPSCOPE: u8 = 0x1D;
    pub const LI8: u8 = 0x35;
    pub const LI16: u8 = 0x36;
    pub const LI32: u8 = 0x37;
    pub const LF32: u8 = 0x38;
    pub const LF64: u8 = 0x39;
    pub const SI8: u8 = 0x3A;
    pub const SI16: u8 = 0x3B;
    pub const SI32: u8 = 0x3C;
    pub const SF32: u8 = 0x3D;
    pub const SF64: u8 = 0x3E;
    pub const THROW: u8 = 0x03;
    pub const RETURNVOID: u8 = 0x47;
    pub const RETURNVALUE: u8 = 0x48;
    pub const SXI1: u8 = 0x50;
    pub const SXI8: u8 = 0x51;
    pub const SXI16: u8 = 0x52;
    pub const GETGLOBALSCOPE: u8 = 0x64;
    pub const CONVERT_S: u8 = 0x70;
    pub const CONVERT_I: u8 = 0x73;
    pub const CONVERT_U: u8 = 0x74;
    pub const CONVERT_D: u8 = 0x75;
    pub const CONVERT_B: u8 = 0x76;
    pub const COERCE_A: u8 = 0x82;
    pub const NEGATE: u8 = 0x90;
    pub const INCREMENT_I: u8 = 0xC0;
    pub const DECREMENT_I: u8 = 0xC1;
    pub const NOT: u8 = 0x96;
    pub const BITNOT: u8 = 0x97;
    pub const ADD: u8 = 0xA0;
    pub const SUBTRACT: u8 = 0xA1;
    pub const MULTIPLY: u8 = 0xA2;
    pub const DIVIDE: u8 = 0xA3;
    pub const MODULO: u8 = 0xA4;
    pub const LSHIFT: u8 = 0xA5;
    pub const RSHIFT: u8 = 0xA6;
    pub const URSHIFT: u8 = 0xA7;
    pub const BITAND: u8 = 0xA8;
    pub const BITOR: u8 = 0xA9;
    pub const BITXOR: u8 = 0xAA;
    pub const EQUALS: u8 = 0xAB;
    pub const STRICTEQUALS: u8 = 0xAC;
    pub const LESSTHAN: u8 = 0xAD;
    pub const LESSEQUALS: u8 = 0xAE;
    pub const GREATERTHAN: u8 = 0xAF;
    pub const GREATEREQUALS: u8 = 0xB0;
    pub const NEGATE_I: u8 = 0xC4;
    pub const ADD_I: u8 = 0xC5;
    pub const SUBTRACT_I: u8 = 0xC6;
    pub const MULTIPLY_I: u8 = 0xC7;
}

/// Stack effect of simple (operand-free) opcodes.
fn simple_delta(o: u8) -> i32 {
    use op::*;
    match o {
        PUSHNULL | PUSHUNDEFINED | PUSHTRUE | PUSHFALSE | PUSHNAN | DUP | GETGLOBALSCOPE => 1,
        POP | PUSHSCOPE | THROW | RETURNVALUE => -1,
        SWAP | LABEL | RETURNVOID | POPSCOPE => 0,
        LI8 | LI16 | LI32 | LF32 | LF64 | SXI1 | SXI8 | SXI16 => 0,
        SI8 | SI16 | SI32 | SF32 | SF64 => -2,
        CONVERT_S | CONVERT_I | CONVERT_U | CONVERT_D | CONVERT_B | COERCE_A | NEGATE | NEGATE_I
        | NOT | BITNOT | INCREMENT_I | DECREMENT_I => 0,
        ADD | SUBTRACT | MULTIPLY | DIVIDE | MODULO | LSHIFT | RSHIFT | URSHIFT | BITAND | BITOR
        | BITXOR | EQUALS | STRICTEQUALS | LESSTHAN | LESSEQUALS | GREATERTHAN | GREATEREQUALS
        | ADD_I | SUBTRACT_I | MULTIPLY_I => -1,
        _ => panic!("no simple delta for op {o:#x}"),
    }
}

impl Asm {
    pub fn new(params: u32) -> Self {
        Asm { code: Vec::new(), depth: 0, reachable: true, max: 0, max_local: params, labels: Vec::new(), fixups: Vec::new() }
    }
    fn adj(&mut self, d: i32) {
        self.depth += d;
        assert!(self.depth >= 0, "AVM2 stack underflow at {}", self.code.len());
        self.max = self.max.max(self.depth);
    }
    pub fn depth(&self) -> i32 {
        self.depth
    }
    pub fn reachable(&self) -> bool {
        self.reachable
    }
    pub fn op(&mut self, o: u8) {
        self.code.push(o);
        self.adj(simple_delta(o));
        if o == op::RETURNVALUE || o == op::RETURNVOID || o == op::THROW {
            self.reachable = false;
        }
    }
    pub fn op_u30(&mut self, o: u8, v: u32, delta: i32) {
        self.code.push(o);
        u30(&mut self.code, v);
        self.adj(delta);
    }
    pub fn op_u30x2(&mut self, o: u8, a: u32, b: u32, delta: i32) {
        self.code.push(o);
        u30(&mut self.code, a);
        u30(&mut self.code, b);
        self.adj(delta);
    }
    pub fn new_label(&mut self) -> Label {
        self.labels.push((None, None));
        Label(self.labels.len() as u32 - 1)
    }
    fn note_depth(&mut self, l: Label, depth: i32) {
        let slot = &mut self.labels[l.0 as usize].1;
        match slot {
            None => *slot = Some(depth),
            Some(d) => assert_eq!(*d, depth, "inconsistent stack depth at label {l:?}"),
        }
    }
    /// Places a label. Backward-branch targets get an AVM2 `label` op.
    pub fn place(&mut self, l: Label, backward_target: bool) {
        if self.reachable {
            let d = self.depth;
            self.note_depth(l, d);
        } else if let Some(d) = self.labels[l.0 as usize].1 {
            self.depth = d;
        } else {
            // Unreferenced and unreachable: keep whatever depth.
        }
        self.reachable = true;
        self.labels[l.0 as usize].0 = Some(self.code.len());
        if backward_target {
            self.code.push(op::LABEL);
        }
    }
    pub fn is_placed(&self, l: Label) -> bool {
        self.labels[l.0 as usize].0.is_some()
    }
    pub fn label_depth(&self, l: Label) -> Option<i32> {
        self.labels[l.0 as usize].1
    }
    /// Branch op (jump/if*). `pops` is how many values the condition consumes.
    pub fn branch(&mut self, o: u8, l: Label) {
        let pops = match o {
            op::JUMP => 0,
            op::IFTRUE | op::IFFALSE => 1,
            _ => 2,
        };
        self.code.push(o);
        let pos = self.code.len();
        s24(&mut self.code, 0);
        self.adj(-pops);
        let d = self.depth;
        self.note_depth(l, d);
        self.fixups.push((pos, self.code.len(), l));
        if o == op::JUMP {
            self.reachable = false;
        }
    }
    pub fn lookupswitch(&mut self, default: Label, cases: &[Label]) {
        // Ruffle's verifier insists the index is statically an int.
        self.code.push(op::CONVERT_I);
        let base = self.code.len();
        self.code.push(0x1B);
        self.adj(-1);
        let d = self.depth;
        let pos = self.code.len();
        s24(&mut self.code, 0);
        self.fixups.push((pos, base, default));
        self.note_depth(default, d);
        u30(&mut self.code, (cases.len() - 1) as u32);
        for &c in cases {
            let pos = self.code.len();
            s24(&mut self.code, 0);
            self.fixups.push((pos, base, c));
            self.note_depth(c, d);
        }
        self.reachable = false;
    }
    pub fn push_int(&mut self, pool: &mut Pool, v: i32) {
        if (-128..=127).contains(&v) {
            self.code.push(0x24);
            self.code.push(v as u8);
        } else if (0..=32767).contains(&v) {
            self.code.push(0x25);
            u30(&mut self.code, v as u32);
        } else {
            let i = pool.int(v);
            self.code.push(0x2D);
            u30(&mut self.code, i);
        }
        self.adj(1);
    }
    pub fn push_double(&mut self, pool: &mut Pool, v: f64) {
        if v.is_nan() {
            self.op(op::PUSHNAN);
            return;
        }
        let i = pool.double(v);
        self.op_u30(0x2F, i, 1);
    }
    pub fn push_string(&mut self, pool: &mut Pool, s: &str) {
        let i = pool.string(s);
        self.op_u30(0x2C, i, 1);
    }
    fn reg(&mut self, r: u32) {
        self.max_local = self.max_local.max(r);
    }
    pub fn get_local(&mut self, r: u32) {
        self.reg(r);
        if r < 4 {
            self.code.push(0xD0 + r as u8);
            self.adj(1);
        } else {
            self.op_u30(0x62, r, 1);
        }
    }
    pub fn set_local(&mut self, r: u32) {
        self.reg(r);
        if r < 4 {
            self.code.push(0xD4 + r as u8);
            self.adj(-1);
        } else {
            self.op_u30(0x63, r, -1);
        }
    }
    pub fn get_slot(&mut self, slot: u32) {
        self.op_u30(0x6C, slot, 0);
    }
    pub fn set_slot(&mut self, slot: u32) {
        self.op_u30(0x6D, slot, -2);
    }
    /// getproperty with a compile-time multiname.
    pub fn get_prop(&mut self, mn: u32) {
        self.op_u30(0x66, mn, 0);
    }
    /// getproperty with a MultinameL (name on stack).
    pub fn get_prop_late(&mut self, mn: u32) {
        self.op_u30(0x66, mn, -1);
    }
    pub fn set_prop(&mut self, mn: u32) {
        self.op_u30(0x61, mn, -2);
    }
    pub fn set_prop_late(&mut self, mn: u32) {
        self.op_u30(0x61, mn, -3);
    }
    pub fn init_prop(&mut self, mn: u32) {
        self.op_u30(0x68, mn, -2);
    }
    pub fn get_lex(&mut self, mn: u32) {
        self.op_u30(0x60, mn, 1);
    }
    pub fn find_prop_strict(&mut self, mn: u32) {
        self.op_u30(0x5D, mn, 1);
    }
    pub fn call_prop(&mut self, mn: u32, argc: u32) {
        self.op_u30x2(0x46, mn, argc, -(argc as i32));
    }
    pub fn call_prop_void(&mut self, mn: u32, argc: u32) {
        self.op_u30x2(0x4F, mn, argc, -(argc as i32) - 1);
    }
    pub fn construct_prop(&mut self, mn: u32, argc: u32) {
        self.op_u30x2(0x4A, mn, argc, -(argc as i32));
    }
    /// call: [fn, receiver, args...] -> [result]
    pub fn call(&mut self, argc: u32) {
        self.op_u30(0x41, argc, -(argc as i32) - 1);
    }
    pub fn construct(&mut self, argc: u32) {
        self.op_u30(0x42, argc, -(argc as i32));
    }
    pub fn construct_super(&mut self, argc: u32) {
        self.op_u30(0x49, argc, -(argc as i32) - 1);
    }
    pub fn new_class(&mut self, class: u32) {
        self.op_u30(0x58, class, 0);
    }
    pub fn new_array(&mut self, n: u32) {
        self.op_u30(0x56, n, 1 - n as i32);
    }
    pub fn new_object(&mut self, n: u32) {
        self.op_u30(0x55, n, 1 - 2 * n as i32);
    }
    pub fn pop_n(&mut self, n: i32) {
        for _ in 0..n {
            self.op(op::POP);
        }
    }

    pub fn finish(mut self) -> (Vec<u8>, u32, u32) {
        for (pos, base, l) in std::mem::take(&mut self.fixups) {
            let target = self.labels[l.0 as usize].0.unwrap_or_else(|| panic!("unplaced label {l:?}"));
            let off = target as i64 - base as i64;
            let off = off as i32;
            assert!((-(1 << 23)..(1 << 23)).contains(&off), "branch out of range");
            self.code[pos] = off as u8;
            self.code[pos + 1] = (off >> 8) as u8;
            self.code[pos + 2] = (off >> 16) as u8;
        }
        (self.code, self.max as u32, self.max_local + 1)
    }
}
