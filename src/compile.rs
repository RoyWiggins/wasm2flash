//! wasm function bodies -> AVM2 method bodies.
//!
//! The wasm operand stack maps directly onto the AVM2 operand stack. Calls
//! spill their arguments to scratch registers so the receiver (the class
//! object, register 0 in every static method) can go underneath them.

use wasmparser::{BlockType, Operator, ValType};

use crate::abc::{op, Asm, Label, Pool};
use crate::module::Module;

pub const SLOT_MEM: u32 = 1;
pub const SLOT_TABLE: u32 = 2;
pub const SLOT_GLOBAL0: u32 = 16;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Block,
    Loop,
    If,
    Func,
}

struct Frame {
    kind: Kind,
    base: usize,
    params: usize,
    results: usize,
    start: Label,
    end: Label,
    else_label: Option<Label>,
    has_else: bool,
}

pub struct Ctx<'m, 'a> {
    pub m: &'m Module<'a>,
    pub pool: &'m mut Pool,
    pub loose_f32: bool,
    pub fuse: bool,
}

pub fn fname(i: u32) -> String {
    format!("f{i}")
}

struct Fn<'c, 'm, 'a> {
    cx: &'c mut Ctx<'m, 'a>,
    asm: Asm,
    height: usize,
    frames: Vec<Frame>,
    tmp_base: u32,
    dead: bool,
    dead_depth: u32,
    func_results: usize,
}

fn block_arity(m: &Module, bt: BlockType) -> (usize, usize) {
    match bt {
        BlockType::Empty => (0, 0),
        BlockType::Type(_) => (0, 1),
        BlockType::FuncType(t) => {
            let s = &m.types[t as usize];
            (s.params.len(), s.results.len())
        }
    }
}

impl<'c, 'm, 'a> Fn<'c, 'm, 'a> {
    fn tmp(&self, k: u32) -> u32 {
        self.tmp_base + k
    }
    fn push(&mut self, n: usize) {
        self.height += n;
    }
    fn pop(&mut self, n: usize) {
        assert!(self.height >= n, "wasm stack underflow");
        self.height -= n;
    }
    fn check(&self) {
        if self.asm.reachable() {
            debug_assert_eq!(self.asm.depth() as usize, self.height, "depth mismatch");
        }
    }
    fn i(&mut self, v: i32) {
        self.asm.push_int(self.cx.pool, v);
    }
    fn fround(&mut self) {
        if self.cx.loose_f32 {
            return;
        }
        self.i(0);
        self.asm.op(op::SF32);
        self.i(0);
        self.asm.op(op::LF32);
    }
    /// Unsigned view of the top two stack values.
    fn both_u(&mut self) {
        self.asm.op(op::CONVERT_U);
        self.asm.op(op::SWAP);
        self.asm.op(op::CONVERT_U);
        self.asm.op(op::SWAP);
    }
    /// Calls static method `name` on the class with `argc` args already on
    /// the stack.
    fn call_named(&mut self, name: &str, argc: u32, has_result: bool) {
        let mn = self.cx.pool.pub_name(name);
        match argc {
            0 => self.asm.get_local(0),
            1 => {
                self.asm.get_local(0);
                self.asm.op(op::SWAP);
            }
            _ => {
                for k in (0..argc).rev() {
                    let r = self.tmp(k);
                    self.asm.set_local(r);
                }
                self.asm.get_local(0);
                for k in 0..argc {
                    let r = self.tmp(k);
                    self.asm.get_local(r);
                }
            }
        }
        if has_result {
            self.asm.call_prop(mn, argc);
        } else {
            self.asm.call_prop_void(mn, argc);
        }
    }

    fn target(&self, depth: u32) -> usize {
        self.frames.len() - 1 - depth as usize
    }

    /// Unconditional branch to frame index `fi`, fixing up extra values.
    fn branch_to(&mut self, fi: usize) {
        let f = &self.frames[fi];
        if f.kind == Kind::Func {
            self.emit_return();
            return;
        }
        let arity = if f.kind == Kind::Loop { f.params } else { f.results };
        let label = if f.kind == Kind::Loop { f.start } else { f.end };
        let extras = self.height as i32 - (f.base + arity) as i32;
        assert!(extras >= 0, "branch with too few values");
        if extras > 0 {
            for k in (0..arity as u32).rev() {
                let r = self.tmp(k);
                self.asm.set_local(r);
            }
            self.asm.pop_n(extras);
            for k in 0..arity as u32 {
                let r = self.tmp(k);
                self.asm.get_local(r);
            }
        }
        self.asm.branch(op::JUMP, label);
        // The extra values were discarded on this path only; restore the
        // assembler's view for any code that follows (it is dead).
    }

    fn simple_branch(&self, fi: usize) -> Option<Label> {
        let f = &self.frames[fi];
        if f.kind == Kind::Func {
            return None;
        }
        let arity = if f.kind == Kind::Loop { f.params } else { f.results };
        if self.height == f.base + arity {
            Some(if f.kind == Kind::Loop { f.start } else { f.end })
        } else {
            None
        }
    }

    fn emit_return(&mut self) {
        if self.func_results == 0 {
            self.asm.op(op::RETURNVOID);
        } else {
            self.asm.op(op::RETURNVALUE);
        }
    }

    fn go_dead(&mut self) {
        self.dead = true;
        self.dead_depth = 0;
    }

    fn load(&mut self, offset: u64, o: u8, post: Option<u8>) {
        if offset != 0 {
            self.i(offset as u32 as i32);
            self.asm.op(op::ADD_I);
        }
        self.asm.op(o);
        if let Some(p) = post {
            self.asm.op(p);
        }
    }
    fn store(&mut self, offset: u64, o: u8) {
        self.asm.op(op::SWAP);
        if offset != 0 {
            self.i(offset as u32 as i32);
            self.asm.op(op::ADD_I);
        }
        self.asm.op(o);
        self.pop(2);
    }
    fn bin(&mut self, o: u8) {
        self.asm.op(o);
        self.pop(1);
    }
    fn cmp(&mut self, o: u8) {
        self.asm.op(o);
        self.asm.op(op::CONVERT_I);
        self.pop(1);
    }
    fn cmp_u(&mut self, o: u8) {
        self.both_u();
        self.cmp(o);
    }
    fn helper1(&mut self, name: &str) {
        self.call_named(name, 1, true);
    }
    fn helper2(&mut self, name: &str) {
        self.call_named(name, 2, true);
        self.pop(1);
    }
    fn math1(&mut self, name: &str) {
        let math = self.cx.pool.pub_name("Math");
        let mn = self.cx.pool.pub_name(name);
        self.asm.get_lex(math);
        self.asm.op(op::SWAP);
        self.asm.call_prop(mn, 1);
    }

    /// Tries to fuse a comparison with the `br_if`/`if` right after it.
    /// Returns true when both were emitted.
    fn fuse(&mut self, o: &Operator, next: Option<&Operator>) -> bool {
        use Operator as O;
        // (branch-if-true op, branch-if-false op, unsigned, unary eqz)
        let (t, f, unsigned, unary) = match o {
            O::I32Eqz => (op::IFFALSE, op::IFTRUE, false, true),
            O::I32Eq | O::F32Eq | O::F64Eq => (op::IFEQ, op::IFNE, false, false),
            O::I32Ne | O::F32Ne | O::F64Ne => (op::IFNE, op::IFEQ, false, false),
            O::I32LtS | O::F32Lt | O::F64Lt => (op::IFLT, 0x0C, false, false),
            O::I32GtS | O::F32Gt | O::F64Gt => (op::IFGT, 0x0E, false, false),
            O::I32LeS | O::F32Le | O::F64Le => (op::IFLE, 0x0D, false, false),
            O::I32GeS | O::F32Ge | O::F64Ge => (op::IFGE, 0x0F, false, false),
            O::I32LtU => (op::IFLT, 0x0C, true, false),
            O::I32GtU => (op::IFGT, 0x0E, true, false),
            O::I32LeU => (op::IFLE, 0x0D, true, false),
            O::I32GeU => (op::IFGE, 0x0F, true, false),
            _ => return false,
        };
        let pops = if unary { 1 } else { 2 };
        match next {
            Some(O::BrIf { relative_depth }) => {
                let fi = self.target(*relative_depth);
                // After the compare+br_if the operands are gone.
                self.height -= pops;
                let simple = self.simple_branch(fi);
                self.height += pops;
                let Some(l) = simple else { return false };
                if unsigned {
                    self.both_u();
                }
                self.asm.branch(t, l);
                self.pop(pops);
                true
            }
            Some(O::If { blockty }) => {
                if unsigned {
                    self.both_u();
                }
                let (p, r) = block_arity(self.cx.m, *blockty);
                self.pop(pops);
                let start = self.asm.new_label();
                let end = self.asm.new_label();
                let el = self.asm.new_label();
                self.asm.branch(f, el);
                self.frames.push(Frame { kind: Kind::If, base: self.height - p, params: p, results: r, start, end, else_label: Some(el), has_else: false });
                true
            }
            _ => false,
        }
    }

    fn op(&mut self, o: &Operator) {
        use Operator as O;
        if self.dead {
            match o {
                O::Block { .. } | O::Loop { .. } | O::If { .. } => self.dead_depth += 1,
                O::End => {
                    if self.dead_depth > 0 {
                        self.dead_depth -= 1;
                    } else {
                        self.end();
                    }
                }
                O::Else => {
                    if self.dead_depth == 0 {
                        self.else_();
                    }
                }
                _ => {}
            }
            return;
        }
        match *o {
            O::Unreachable => {
                self.asm.push_string(self.cx.pool, "wasm unreachable");
                self.asm.op(op::THROW);
                self.go_dead();
            }
            O::Nop => {}
            O::Block { blockty } | O::Loop { blockty } => {
                let (p, r) = block_arity(self.cx.m, blockty);
                let start = self.asm.new_label();
                let end = self.asm.new_label();
                let kind = if matches!(o, O::Loop { .. }) { Kind::Loop } else { Kind::Block };
                if kind == Kind::Loop {
                    self.asm.place(start, true);
                }
                self.frames.push(Frame { kind, base: self.height - p, params: p, results: r, start, end, else_label: None, has_else: false });
            }
            O::If { blockty } => {
                let (p, r) = block_arity(self.cx.m, blockty);
                self.pop(1);
                let start = self.asm.new_label();
                let end = self.asm.new_label();
                let el = self.asm.new_label();
                self.asm.branch(op::IFFALSE, el);
                self.frames.push(Frame { kind: Kind::If, base: self.height - p, params: p, results: r, start, end, else_label: Some(el), has_else: false });
            }
            O::Else => self.else_(),
            O::End => self.end(),
            O::Br { relative_depth } => {
                let fi = self.target(relative_depth);
                self.branch_to(fi);
                self.go_dead();
            }
            O::BrIf { relative_depth } => {
                self.pop(1);
                let fi = self.target(relative_depth);
                if let Some(l) = self.simple_branch(fi) {
                    self.asm.branch(op::IFTRUE, l);
                } else {
                    let skip = self.asm.new_label();
                    self.asm.branch(op::IFFALSE, skip);
                    self.branch_to(fi);
                    self.asm.place(skip, false);
                }
            }
            O::BrTable { ref targets } => {
                self.pop(1);
                let default = targets.default();
                let list: Vec<u32> = targets.targets().map(|t| t.unwrap()).collect();
                let all: Vec<usize> = list.iter().chain(std::iter::once(&default)).map(|&d| self.target(d)).collect();
                if list.is_empty() {
                    self.asm.op(op::POP);
                    let fi = self.target(default);
                    self.branch_to(fi);
                } else if all.iter().all(|&fi| self.simple_branch(fi).is_some()) {
                    let labels: Vec<Label> = all.iter().map(|&fi| self.simple_branch(fi).unwrap()).collect();
                    let (cases, def) = labels.split_at(labels.len() - 1);
                    self.asm.lookupswitch(def[0], cases);
                } else {
                    let mut stubs: Vec<(usize, Label)> = vec![];
                    let mut labels = vec![];
                    for &fi in &all {
                        let l = match stubs.iter().find(|s| s.0 == fi) {
                            Some(s) => s.1,
                            None => {
                                let l = self.asm.new_label();
                                stubs.push((fi, l));
                                l
                            }
                        };
                        labels.push(l);
                    }
                    let (cases, def) = labels.split_at(labels.len() - 1);
                    self.asm.lookupswitch(def[0], cases);
                    for (fi, l) in stubs {
                        self.asm.place(l, false);
                        self.branch_to(fi);
                    }
                }
                self.go_dead();
            }
            O::Return => {
                self.emit_return();
                self.go_dead();
            }
            O::Call { function_index } => {
                let sig = self.cx.m.func_sig(function_index).clone();
                assert!(sig.results.len() <= 1, "multi-value call");
                let name = fname(function_index);
                self.call_named(&name, sig.params.len() as u32, !sig.results.is_empty());
                self.pop(sig.params.len());
                self.push(sig.results.len());
            }
            O::CallIndirect { type_index, .. } => {
                let sig = self.cx.m.types[type_index as usize].clone();
                let n = sig.params.len() as u32;
                let idx_reg = self.tmp(n);
                self.asm.set_local(idx_reg);
                for k in (0..n).rev() {
                    let r = self.tmp(k);
                    self.asm.set_local(r);
                }
                self.asm.get_local(0);
                self.asm.get_slot(SLOT_TABLE);
                self.asm.get_local(idx_reg);
                let late = self.cx.pool.pub_late();
                self.asm.get_prop_late(late);
                self.asm.op(op::PUSHNULL);
                for k in 0..n {
                    let r = self.tmp(k);
                    self.asm.get_local(r);
                }
                self.asm.call(n);
                if sig.results.is_empty() {
                    self.asm.op(op::POP);
                }
                self.pop(n as usize + 1);
                self.push(sig.results.len());
            }
            O::Drop => {
                self.asm.op(op::POP);
                self.pop(1);
            }
            O::Select | O::TypedSelect { .. } | O::TypedSelectMulti { .. } => {
                let f = self.asm.new_label();
                let end = self.asm.new_label();
                self.asm.branch(op::IFFALSE, f);
                self.asm.op(op::POP);
                self.asm.branch(op::JUMP, end);
                self.asm.place(f, false);
                self.asm.op(op::SWAP);
                self.asm.op(op::POP);
                self.asm.place(end, false);
                self.pop(2);
            }
            O::LocalGet { local_index } => {
                self.asm.get_local(local_index + 1);
                self.push(1);
            }
            O::LocalSet { local_index } => {
                self.asm.set_local(local_index + 1);
                self.pop(1);
            }
            O::LocalTee { local_index } => {
                self.asm.op(op::DUP);
                self.asm.set_local(local_index + 1);
            }
            O::GlobalGet { global_index } => {
                self.asm.get_local(0);
                self.asm.get_slot(SLOT_GLOBAL0 + global_index);
                self.push(1);
            }
            O::GlobalSet { global_index } => {
                self.asm.get_local(0);
                self.asm.op(op::SWAP);
                self.asm.set_slot(SLOT_GLOBAL0 + global_index);
                self.pop(1);
            }
            O::I32Load { memarg } => self.load(memarg.offset, op::LI32, None),
            O::F32Load { memarg } => self.load(memarg.offset, op::LF32, None),
            O::F64Load { memarg } => self.load(memarg.offset, op::LF64, None),
            O::I32Load8S { memarg } => self.load(memarg.offset, op::LI8, Some(op::SXI8)),
            O::I32Load8U { memarg } => self.load(memarg.offset, op::LI8, None),
            O::I32Load16S { memarg } => self.load(memarg.offset, op::LI16, Some(op::SXI16)),
            O::I32Load16U { memarg } => self.load(memarg.offset, op::LI16, None),
            O::I32Store { memarg } => self.store(memarg.offset, op::SI32),
            O::F32Store { memarg } => self.store(memarg.offset, op::SF32),
            O::F64Store { memarg } => self.store(memarg.offset, op::SF64),
            O::I32Store8 { memarg } => self.store(memarg.offset, op::SI8),
            O::I32Store16 { memarg } => self.store(memarg.offset, op::SI16),
            O::MemorySize { .. } => {
                self.call_named("h_memsize", 0, true);
                self.push(1);
            }
            O::MemoryGrow { .. } => self.helper1("h_memgrow"),
            O::MemoryCopy { .. } => {
                self.call_named("h_memcopy", 3, false);
                self.pop(3);
            }
            O::MemoryFill { .. } => {
                self.call_named("h_memfill", 3, false);
                self.pop(3);
            }
            O::I32Const { value } => {
                self.i(value);
                self.push(1);
            }
            O::F32Const { value } => {
                let v = f32::from_bits(value.bits()) as f64;
                self.asm.push_double(self.cx.pool, v);
                self.push(1);
            }
            O::F64Const { value } => {
                let v = f64::from_bits(value.bits());
                self.asm.push_double(self.cx.pool, v);
                self.push(1);
            }
            O::I32Eqz => {
                self.i(0);
                self.asm.op(op::EQUALS);
                self.asm.op(op::CONVERT_I);
            }
            O::I32Eq | O::F32Eq | O::F64Eq => self.cmp(op::EQUALS),
            O::I32Ne | O::F32Ne | O::F64Ne => {
                self.asm.op(op::EQUALS);
                self.asm.op(op::NOT);
                self.asm.op(op::CONVERT_I);
                self.pop(1);
            }
            O::I32LtS | O::F32Lt | O::F64Lt => self.cmp(op::LESSTHAN),
            O::I32GtS | O::F32Gt | O::F64Gt => self.cmp(op::GREATERTHAN),
            O::I32LeS | O::F32Le | O::F64Le => self.cmp(op::LESSEQUALS),
            O::I32GeS | O::F32Ge | O::F64Ge => self.cmp(op::GREATEREQUALS),
            O::I32LtU => self.cmp_u(op::LESSTHAN),
            O::I32GtU => self.cmp_u(op::GREATERTHAN),
            O::I32LeU => self.cmp_u(op::LESSEQUALS),
            O::I32GeU => self.cmp_u(op::GREATEREQUALS),
            O::I32Clz => self.helper1("h_clz"),
            O::I32Ctz => self.helper1("h_ctz"),
            O::I32Popcnt => self.helper1("h_popcnt"),
            O::I32Add => self.bin(op::ADD_I),
            O::I32Sub => self.bin(op::SUBTRACT_I),
            O::I32Mul => self.bin(op::MULTIPLY_I),
            O::I32DivS => {
                self.asm.op(op::DIVIDE);
                self.asm.op(op::CONVERT_I);
                self.pop(1);
            }
            O::I32DivU => {
                self.both_u();
                self.asm.op(op::DIVIDE);
                self.asm.op(op::CONVERT_U);
                self.asm.op(op::CONVERT_I);
                self.pop(1);
            }
            O::I32RemS => {
                self.asm.op(op::MODULO);
                self.asm.op(op::CONVERT_I);
                self.pop(1);
            }
            O::I32RemU => {
                self.both_u();
                self.asm.op(op::MODULO);
                self.asm.op(op::CONVERT_I);
                self.pop(1);
            }
            O::I32And => self.bin(op::BITAND),
            O::I32Or => self.bin(op::BITOR),
            O::I32Xor => self.bin(op::BITXOR),
            O::I32Shl => self.bin(op::LSHIFT),
            O::I32ShrS => self.bin(op::RSHIFT),
            O::I32ShrU => {
                self.asm.op(op::URSHIFT);
                self.asm.op(op::CONVERT_I);
                self.pop(1);
            }
            O::I32Rotl => self.helper2("h_rotl"),
            O::I32Rotr => self.helper2("h_rotr"),
            O::I32Extend8S => self.asm.op(op::SXI8),
            O::I32Extend16S => self.asm.op(op::SXI16),

            O::F32Abs | O::F64Abs => self.math1("abs"),
            O::F32Neg | O::F64Neg => self.asm.op(op::NEGATE),
            O::F32Ceil | O::F64Ceil => self.math1("ceil"),
            O::F32Floor | O::F64Floor => self.math1("floor"),
            O::F32Trunc | O::F64Trunc => self.helper1("h_ftrunc"),
            O::F32Nearest | O::F64Nearest => self.helper1("h_fnearest"),
            O::F32Sqrt => {
                self.math1("sqrt");
                self.fround();
            }
            O::F64Sqrt => self.math1("sqrt"),
            O::F32Add => {
                self.bin(op::ADD);
                self.fround();
            }
            O::F32Sub => {
                self.bin(op::SUBTRACT);
                self.fround();
            }
            O::F32Mul => {
                self.bin(op::MULTIPLY);
                self.fround();
            }
            O::F32Div => {
                self.bin(op::DIVIDE);
                self.fround();
            }
            O::F64Add => self.bin(op::ADD),
            O::F64Sub => self.bin(op::SUBTRACT),
            O::F64Mul => self.bin(op::MULTIPLY),
            O::F64Div => self.bin(op::DIVIDE),
            O::F32Min | O::F64Min => self.helper2("h_fmin"),
            O::F32Max | O::F64Max => self.helper2("h_fmax"),
            O::F32Copysign | O::F64Copysign => self.helper2("h_fcopysign"),

            O::I32TruncF32S | O::I32TruncF64S => self.asm.op(op::CONVERT_I),
            O::I32TruncF32U | O::I32TruncF64U => {
                self.asm.op(op::CONVERT_U);
                self.asm.op(op::CONVERT_I);
            }
            O::I32TruncSatF32S | O::I32TruncSatF64S => self.helper1("h_sats"),
            O::I32TruncSatF32U | O::I32TruncSatF64U => self.helper1("h_satu"),
            O::F32ConvertI32S => {
                self.asm.op(op::CONVERT_D);
                self.fround();
            }
            O::F32ConvertI32U => {
                self.asm.op(op::CONVERT_U);
                self.asm.op(op::CONVERT_D);
                self.fround();
            }
            O::F64ConvertI32S => self.asm.op(op::CONVERT_D),
            O::F64ConvertI32U => {
                self.asm.op(op::CONVERT_U);
                self.asm.op(op::CONVERT_D);
            }
            O::F32DemoteF64 => self.fround(),
            O::F64PromoteF32 => {}
            O::I32ReinterpretF32 => {
                self.i(0);
                self.asm.op(op::SF32);
                self.i(0);
                self.asm.op(op::LI32);
            }
            O::F32ReinterpretI32 => {
                self.i(0);
                self.asm.op(op::SI32);
                self.i(0);
                self.asm.op(op::LF32);
            }
            ref other => panic!("unsupported operator {other:?}"),
        }
        self.check();
    }

    fn else_(&mut self) {
        let fi = self.frames.len() - 1;
        if !self.dead && self.asm.reachable() {
            let end = self.frames[fi].end;
            self.asm.branch(op::JUMP, end);
        }
        let el = self.frames[fi].else_label.take().expect("else without if");
        self.frames[fi].has_else = true;
        self.asm.place(el, false);
        self.dead = false;
        self.height = self.frames[fi].base + self.frames[fi].params;
        self.asm_set_depth();
    }

    fn asm_set_depth(&mut self) {
        // Labels carry the depth; this only double-checks.
        self.check();
    }

    fn end(&mut self) {
        let f = self.frames.pop().expect("end without frame");
        let was_live = !self.dead && self.asm.reachable();
        if f.kind == Kind::Func {
            if was_live {
                self.emit_return();
            }
            self.dead = false;
            return;
        }
        if let Some(el) = f.else_label {
            // `if` without `else`: the false edge lands at the end.
            self.asm.place(el, false);
            if was_live {
                // fallthrough from the then-arm meets the false edge
            }
        }
        let referenced = self.asm.label_depth(f.end).is_some();
        if was_live || referenced || f.else_label.is_some() {
            self.asm.place(f.end, false);
            self.dead = false;
            self.height = f.base + f.results;
        } else {
            // Nothing reaches past this block: the rest of the parent is dead.
            self.height = f.base + f.results;
            self.go_dead();
        }
    }
}

/// Compiles one defined function into an AVM2 method body.
pub fn compile_function(cx: &mut Ctx, func_index: u32, body_index: usize) -> Asm {
    let m = cx.m;
    let sig = m.func_sig(func_index).clone();
    let body = &m.bodies[body_index];
    let nparams = sig.params.len() as u32;
    let mut locals: Vec<ValType> = vec![];
    for l in body.get_locals_reader().unwrap() {
        let (n, t) = l.unwrap();
        for _ in 0..n {
            locals.push(t);
        }
    }
    let nlocals = nparams + locals.len() as u32;
    let mut asm = Asm::new(nparams);
    // wasm locals start at zero; AVM2 registers start undefined.
    for (k, _) in locals.iter().enumerate() {
        asm.push_int(cx.pool, 0);
        asm.set_local(nparams + 1 + k as u32);
    }
    let start = asm.new_label();
    let end = asm.new_label();
    let mut f = Fn {
        cx,
        asm,
        height: 0,
        frames: vec![Frame { kind: Kind::Func, base: 0, params: 0, results: sig.results.len(), start, end, else_label: None, has_else: false }],
        tmp_base: nlocals + 1,
        dead: false,
        dead_depth: 0,
        func_results: sig.results.len(),
    };
    let mut rd = body.get_operators_reader().unwrap();
    let mut ops = vec![];
    while !rd.eof() {
        ops.push(rd.read().unwrap());
    }
    let mut i = 0;
    while i < ops.len() {
        if f.cx.fuse && !f.dead && f.fuse(&ops[i], ops.get(i + 1)) {
            f.check();
            i += 2;
            continue;
        }
        f.op(&ops[i]);
        i += 1;
    }
    f.asm
}
