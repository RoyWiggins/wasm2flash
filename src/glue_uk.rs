//! Host for unkernel (Linux compiled to wasm), after `prep` (Asyncify, a
//! reserved top of memory) and i64 lowering.
//!
//! unkernel switches kernel tasks with JSPI stack switching. Flash has none,
//! so the kernel is Asyncify'd and this glue runs a fiber scheduler:
//! `wasm_switch_to` unwinds the current task's call stack into its buffer
//! (in memory the kernel cannot see), and the driver rewinds the next task's
//! buffer, or starts `ret_from_fork` fresh for a new task. Idle
//! (`poll_oneoff`) and `sched_yield` unwind too, which hands control back to
//! Flash once a frame.

use crate::abc::{op, Asm};
use crate::glue::{G, STAGE_H, STAGE_W};

// Instance slots (globals use 16..16+N; keep well clear).
pub const S_RUNNING: u32 = 200;
pub const S_PENDING: u32 = 201;
pub const S_RES_LO: u32 = 202;
pub const S_RES_HI: u32 = 203;
pub const S_PARKED: u32 = 204;
pub const S_FREE: u32 = 205;
pub const S_NEXT: u32 = 206;
pub const S_REWIND: u32 = 207;
pub const S_SLICE: u32 = 208;
pub const S_STDIN: u32 = 209;
pub const S_INITRD: u32 = 210;
pub const S_IPOS: u32 = 211;
pub const S_TERM: u32 = 212;
pub const S_OUT: u32 = 213;
pub const S_HALT: u32 = 214;
pub const S_ANSI: u32 = 215;
pub const S_SCRATCH: u32 = 216;
pub const S_SWITCHES: u32 = 217;
/// A parent movie's driver bridge: an object whose methods named after the
/// `wasm_driver_serial_*`, `_fb_*` and `_input_*` imports take their (lowered)
/// arguments; null, or no such method = no device.
pub const S_BRIDGE: u32 = 218;
/// Address of the kernel's `wasm_host_irqs` word (a parent sets bits there), or -1.
pub const S_IRQADDR: u32 = 219;
pub const S_TEMPRET: u32 = crate::glue::SLOT_TEXT + 1;

pub const UK_SLOTS: &[(u32, &str)] = &[
    (S_RUNNING, "uk_running"),
    (S_PENDING, "uk_pending"),
    (S_RES_LO, "uk_res_lo"),
    (S_RES_HI, "uk_res_hi"),
    (S_PARKED, "uk_parked"),
    (S_FREE, "uk_free"),
    (S_NEXT, "uk_next"),
    (S_REWIND, "uk_rewind"),
    (S_SLICE, "uk_slice"),
    (S_STDIN, "uk_stdin"),
    (S_INITRD, "uk_initrd"),
    (S_IPOS, "uk_ipos"),
    (S_TERM, "uk_term"),
    (S_OUT, "uk_out"),
    (S_HALT, "uk_halt"),
    (S_ANSI, "uk_ansi"),
    (S_SCRATCH, "uk_scratch"),
    (S_SWITCHES, "uk_switches"),
    (S_BRIDGE, "uk_bridge"),
    (S_IRQADDR, "uk_irqaddr"),
];

/// Bytes of Asyncify data per task.
pub const BUF_SIZE: i32 = 64 * 1024;
/// Milliseconds of kernel work per Flash frame before yielding.
const SLICE_MS: i32 = 60;

pub struct UkConfig {
    pub reserve_pages: i32,
    pub total_pages: i32,
    pub cmdline: String,
    pub irq_addr: i32,
}

/// Imports a parent movie can serve through `uk_bridge`.
fn bridged(name: &str) -> bool {
    name.starts_with("wasm_driver_serial_") || name.starts_with("wasm_driver_fb_") || name.starts_with("wasm_driver_input_")
}

const ENODEV: i32 = -19;

/// (import name, return value, returns i64 originally)
fn stub_value(name: &str) -> (i32, bool) {
    let i64_ret = matches!(
        name,
        "wasm_driver_fb_init"
            | "wasm_driver_virtio_features"
            | "wasm_driver_block_reap"
            | "wasm_driver_net_init"
            | "wasm_driver_net_rx_len"
            | "wasm_driver_net_recv"
            | "wasm_driver_net_send"
            | "wasm_driver_input_init"
            | "wasm_driver_input_read"
            | "wasm_driver_camera_init"
            | "wasm_driver_camera_frame"
            | "wasm_driver_sound_init"
            | "wasm_driver_sound_read"
            | "wasm_driver_sound_write"
    );
    let v = match name {
        "wasm_driver_block_info" | "wasm_driver_block_submit" | "wasm_driver_vsock_init" | "wasm_driver_vsock_send"
        | "wasm_driver_shm_init" | "wasm_driver_virtio_set_features" | "wasm_driver_virtio_queue_set"
        | "wasm_driver_serial_init" | "wasm_driver_serial_open" | "wasm_driver_bt_init" | "wasm_driver_bt_info"
        | "wasm_driver_bt_open" | "wasm_driver_bt_send" | "wasm_driver_usb_init" | "wasm_driver_usb_port_op"
        | "wasm_driver_usb_submit" | "wasm_driver_net_init" | "wasm_driver_fb_init" | "wasm_driver_input_init"
        | "wasm_driver_sound_init" | "wasm_driver_camera_init" => ENODEV,
        "wasm_snapshot_point" => -95,
        "kw_host_jit_compile" => -1,
        _ => 0,
    };
    (v, i64_ret)
}

impl<'a> G<'a> {
    fn state(&mut self, a: &mut Asm) {
        self.recv(a);
        let f = self.export("asyncify_get_state");
        self.callp(a, &f, 0);
    }
    fn ax0(&mut self, a: &mut Asm, name: &str) {
        self.recv(a);
        let f = self.export(name);
        self.callv(a, &f, 0);
    }
    /// [ptr] on stack -> asyncify_<name>(ptr)
    fn ax1(&mut self, a: &mut Asm, name: &str) {
        let r = 30;
        a.set_local(r);
        self.recv(a);
        a.get_local(r);
        let f = self.export(name);
        self.callv(a, &f, 1);
    }
    fn set_tempret(&mut self, a: &mut Asm, v: i32) {
        self.i(a, v);
        self.set_slot(a, S_TEMPRET);
    }
    fn obj_get(&mut self, a: &mut Asm, reg: u32, name: &str) {
        a.get_local(reg);
        self.get(a, name);
    }
    /// Branches to `l` when asyncify is rewinding (state == 2).
    fn if_rewinding(&mut self, a: &mut Asm, l: crate::abc::Label) {
        self.state(a);
        self.i(a, 2);
        a.branch(op::IFEQ, l);
    }
    /// Arms the Asyncify buffer at [reg] (header: current, end).
    fn arm(&mut self, a: &mut Asm, reg: u32) {
        a.get_local(reg);
        self.i(a, 8);
        a.op(op::ADD_I);
        a.get_local(reg);
        a.op(op::SI32);
        a.get_local(reg);
        self.i(a, BUF_SIZE);
        a.op(op::ADD_I);
        a.get_local(reg);
        self.i(a, 4);
        a.op(op::ADD_I);
        a.op(op::SI32);
    }
    /// Gives the running task a buffer if it has none; leaves it in `reg`.
    fn running_buf(&mut self, a: &mut Asm, reg: u32) {
        self.slot(a, S_RUNNING);
        self.get(a, "buf");
        a.op(op::CONVERT_I);
        a.set_local(reg);
        let have = a.new_label();
        a.get_local(reg);
        a.branch(op::IFTRUE, have);
        self.slot(a, S_FREE);
        self.callp(a, "pop", 0);
        a.op(op::CONVERT_I);
        a.set_local(reg);
        self.slot(a, S_RUNNING);
        a.get_local(reg);
        self.set(a, "buf");
        a.place(have, false);
    }
    /// pending = {kind: 2}; unwind the running task.
    fn unwind_idle(&mut self, a: &mut Asm) {
        let buf = 31;
        self.running_buf(a, buf);
        self.arm(a, buf);
        self.s(a, "kind");
        self.i(a, 2);
        a.new_object(1);
        self.set_slot(a, S_PENDING);
        a.get_local(buf);
        self.ax1(a, "asyncify_start_unwind");
    }
}

/// Import shims for unkernel; returns false when `module.name` is not one of ours.
pub fn import_shim(g: &mut G, mname: &str, module: &str, name: &str, params: u32, has_result: bool, cfg: &UkConfig) -> bool {
    let late = g.abc.pool.pub_late();
    match (module, name) {
        ("unkernel", "wasm_switch_to") => g.method(mname, params, |g, a| {
            // (prev_lo 1, prev_hi 2, next_lo 3, next_hi 4, isNew 5, prevDead 6) -> lo, tempret hi
            let rew = a.new_label();
            g.if_rewinding(a, rew);
            // pending = {kind:1, plo, phi, nlo, nhi, isNew}
            for (k, r) in [("plo", 1), ("phi", 2), ("nlo", 3), ("nhi", 4), ("isNew", 5)] {
                g.s(a, k);
                a.get_local(r);
            }
            g.s(a, "kind");
            g.i(a, 1);
            a.new_object(6);
            a.set_local(9);
            let alive = a.new_label();
            a.get_local(6);
            a.branch(op::IFFALSE, alive);
            // prev is dead: free its buffer, unwind into scratch
            let nobuf = a.new_label();
            g.slot(a, S_RUNNING);
            g.get(a, "buf");
            a.op(op::CONVERT_I);
            a.set_local(10);
            a.get_local(10);
            a.branch(op::IFFALSE, nobuf);
            g.slot(a, S_FREE);
            a.get_local(10);
            g.callv(a, "push", 1);
            g.slot(a, S_RUNNING);
            g.i(a, 0);
            g.set(a, "buf");
            a.place(nobuf, false);
            g.slot(a, S_SCRATCH);
            a.op(op::CONVERT_I);
            a.set_local(10);
            g.arm(a, 10);
            a.get_local(9);
            g.set_slot(a, S_PENDING);
            a.get_local(10);
            g.ax1(a, "asyncify_start_unwind");
            g.set_tempret(a, 0);
            g.ret_i(a, 0);
            a.place(alive, false);
            // park prev under its pointer
            g.slot(a, S_PARKED);
            a.get_local(1);
            g.slot(a, S_RUNNING);
            a.set_prop_late(late);
            g.running_buf(a, 10);
            g.arm(a, 10);
            a.get_local(9);
            g.set_slot(a, S_PENDING);
            a.get_local(10);
            g.ax1(a, "asyncify_start_unwind");
            g.set_tempret(a, 0);
            g.ret_i(a, 0);
            a.place(rew, false);
            g.ax0(a, "asyncify_stop_rewind");
            g.slot(a, S_RES_HI);
            g.set_slot(a, S_TEMPRET);
            g.slot(a, S_RES_LO);
            a.op(op::RETURNVALUE);
        }),
        ("unkernel", n) if bridged(n) => {
            let (v, i64r) = stub_value(n);
            let nm = n.to_string();
            g.method(mname, params, |g, a| {
                // bridge = this.uk_bridge; if (bridge) return int(bridge[name](args...))
                let stub = a.new_label();
                g.slot(a, S_BRIDGE);
                a.op(op::DUP);
                a.set_local(params + 1);
                a.branch(op::IFFALSE, stub);
                // a bridge without this method: no such device
                a.get_local(params + 1);
                g.get(a, &nm);
                a.branch(op::IFFALSE, stub);
                a.get_local(params + 1);
                for r in 1..=params {
                    a.get_local(r);
                }
                if has_result {
                    g.callp(a, &nm, params);
                    a.op(op::CONVERT_I);
                    if i64r {
                        g.set_tempret(a, 0);
                    }
                    a.op(op::RETURNVALUE);
                } else {
                    g.callv(a, &nm, params);
                    a.op(op::RETURNVOID);
                }
                a.place(stub, false);
                if has_result {
                    if i64r {
                        g.set_tempret(a, if v < 0 { -1 } else { 0 });
                    }
                    g.ret_i(a, v);
                } else {
                    a.op(op::RETURNVOID);
                }
            });
        }
        ("unkernel", n) => {
            let (v, i64r) = stub_value(n);
            g.method(mname, params, |g, a| {
                if has_result {
                    if i64r {
                        g.set_tempret(a, if v < 0 { -1 } else { 0 });
                    }
                    g.ret_i(a, v);
                } else {
                    a.op(op::RETURNVOID);
                }
            });
        }
        ("wasi_snapshot_preview1", "poll_oneoff") => g.method(mname, params, |g, a| {
            // (in 1, out 2, nsubs 3, nevents 4)
            let rew = a.new_label();
            let ready = a.new_label();
            g.if_rewinding(a, rew);
            // scan: r5 = i, r6 = sub ptr, r7 = ready flag
            g.i(a, 0);
            a.set_local(7);
            g.i(a, 0);
            a.set_local(5);
            let lp = a.new_label();
            let done = a.new_label();
            let next = a.new_label();
            a.place(lp, true);
            a.get_local(5);
            a.get_local(3);
            a.branch(op::IFGE, done);
            a.get_local(1);
            a.get_local(5);
            g.i(a, 48);
            a.op(op::MULTIPLY_I);
            a.op(op::ADD_I);
            a.set_local(6);
            let not_clock = a.new_label();
            a.get_local(6);
            g.i(a, 8);
            a.op(op::ADD_I);
            a.op(op::LI8);
            a.branch(op::IFTRUE, not_clock);
            // clock: timeout (u64 at +24) == 0 -> ready
            a.get_local(6);
            g.i(a, 24);
            a.op(op::ADD_I);
            a.op(op::LI32);
            a.get_local(6);
            g.i(a, 28);
            a.op(op::ADD_I);
            a.op(op::LI32);
            a.op(op::BITOR);
            a.branch(op::IFTRUE, next);
            g.i(a, 1);
            a.set_local(7);
            a.branch(op::JUMP, next);
            a.place(not_clock, false);
            // fd_read on stdin with data -> ready
            g.slot(a, S_STDIN);
            g.get(a, "length");
            a.branch(op::IFFALSE, next);
            g.i(a, 1);
            a.set_local(7);
            a.place(next, false);
            a.get_local(5);
            a.op(op::INCREMENT_I);
            a.set_local(5);
            a.branch(op::JUMP, lp);
            a.place(done, false);
            a.get_local(7);
            a.branch(op::IFTRUE, ready);
            g.unwind_idle(a);
            g.ret_i(a, 0);
            a.place(rew, false);
            g.ax0(a, "asyncify_stop_rewind");
            a.place(ready, false);
            g.recv(a);
            a.get_local(1);
            a.get_local(2);
            a.get_local(3);
            a.get_local(4);
            g.callp(a, "uk_finish_poll", 4);
            a.op(op::RETURNVALUE);
        }),
        ("wasi_snapshot_preview1", "sched_yield") => g.method(mname, params, |g, a| {
            let rew = a.new_label();
            g.if_rewinding(a, rew);
            let keep = a.new_label();
            let gt = g.abc.pool.qname("flash.utils", "getTimer");
            a.find_prop_strict(gt);
            a.call_prop(gt, 0);
            g.slot(a, S_SLICE);
            a.op(op::SUBTRACT);
            g.i(a, SLICE_MS);
            a.branch(op::IFLT, keep);
            g.unwind_idle(a);
            a.place(keep, false);
            g.ret_i(a, 0);
            a.place(rew, false);
            g.ax0(a, "asyncify_stop_rewind");
            g.ret_i(a, 0);
        }),
        ("wasi_snapshot_preview1", "clock_time_get") => g.method(mname, params, |g, a| {
            // (id 1, precision lo/hi 2-3, out 4). Also a yield point: the
            // kernel reads the clock often, even before its scheduler runs,
            // so when this frame's time is up the task unwinds here.
            let rew = a.new_label();
            let write = a.new_label();
            g.if_rewinding(a, rew);
            let gt = g.abc.pool.qname("flash.utils", "getTimer");
            a.find_prop_strict(gt);
            a.call_prop(gt, 0);
            g.slot(a, S_SLICE);
            a.op(op::SUBTRACT);
            g.i(a, SLICE_MS);
            a.branch(op::IFLT, write);
            g.unwind_idle(a);
            g.ret_i(a, 0);
            a.place(rew, false);
            g.ax0(a, "asyncify_stop_rewind");
            a.place(write, false);
            // nanoseconds = Date.now() * 1e6, split into two words
            g.lex(a, "", "Date");
            a.construct(0);
            g.callp(a, "getTime", 0);
            g.d(a, 1_000_000.0);
            a.op(op::MULTIPLY);
            a.set_local(5);
            a.get_local(5);
            g.d(a, 4294967296.0);
            a.op(op::MODULO);
            a.get_local(4);
            a.op(op::SI32);
            g.math_begin(a);
            a.get_local(5);
            g.d(a, 4294967296.0);
            a.op(op::DIVIDE);
            g.callp(a, "floor", 1);
            a.get_local(4);
            g.i(a, 4);
            a.op(op::ADD_I);
            a.op(op::SI32);
            g.ret_i(a, 0);
        }),
        ("wasi_snapshot_preview1", "args_sizes_get") => g.method(mname, params, |g, a| {
            g.i(a, 2);
            a.get_local(1);
            a.op(op::SI32);
            g.i(a, 8 + cfg.cmdline.len() as i32 + 1);
            a.get_local(2);
            a.op(op::SI32);
            g.ret_i(a, 0);
        }),
        ("wasi_snapshot_preview1", "args_get") => g.method(mname, params, |g, a| {
            // argv[0] = buf ("vmlinux\0"), argv[1] = buf + 8 (cmdline\0)
            a.get_local(2);
            a.get_local(1);
            a.op(op::SI32);
            a.get_local(2);
            g.i(a, 8);
            a.op(op::ADD_I);
            a.get_local(1);
            g.i(a, 4);
            a.op(op::ADD_I);
            a.op(op::SI32);
            g.mem(a);
            a.get_local(2);
            g.set(a, "position");
            g.mem(a);
            g.s(a, "vmlinux");
            g.callv(a, "writeUTFBytes", 1);
            g.i(a, 0);
            a.get_local(2);
            g.i(a, 7);
            a.op(op::ADD_I);
            a.op(op::SI8);
            g.mem(a);
            a.get_local(2);
            g.i(a, 8);
            a.op(op::ADD_I);
            g.set(a, "position");
            g.mem(a);
            g.s(a, &cfg.cmdline);
            g.callv(a, "writeUTFBytes", 1);
            g.i(a, 0);
            a.get_local(2);
            g.i(a, 8 + cfg.cmdline.len() as i32);
            a.op(op::ADD_I);
            a.op(op::SI8);
            g.ret_i(a, 0);
        }),
        ("wasi_snapshot_preview1", "fd_prestat_get") => g.method(mname, params, |g, a| {
            let bad = a.new_label();
            a.get_local(1);
            g.i(a, 3);
            a.branch(op::IFNE, bad);
            g.i(a, 0);
            a.get_local(2);
            a.op(op::SI32);
            g.i(a, 1);
            a.get_local(2);
            g.i(a, 4);
            a.op(op::ADD_I);
            a.op(op::SI32);
            g.ret_i(a, 0);
            a.place(bad, false);
            g.ret_i(a, 8);
        }),
        ("wasi_snapshot_preview1", "path_open") => g.method(mname, params, |g, a| {
            // (dirfd 1, dirflags 2, path 3, len 4, oflags 5, rb lo/hi 6-7, ri lo/hi 8-9, fdflags 10, out 11)
            let no = a.new_label();
            a.get_local(1);
            g.i(a, 3);
            a.branch(op::IFNE, no);
            g.read_str(a, 3, 4);
            g.s(a, "initrd");
            a.branch(op::IFNE, no);
            g.i(a, 4);
            a.get_local(11);
            a.op(op::SI32);
            g.i(a, 0);
            g.set_slot(a, S_IPOS);
            g.ret_i(a, 0);
            a.place(no, false);
            g.ret_i(a, 44);
        }),
        ("wasi_snapshot_preview1", "fd_filestat_get") => g.method(mname, params, |g, a| {
            let bad = a.new_label();
            a.get_local(1);
            g.i(a, 4);
            a.branch(op::IFNE, bad);
            for k in 0..16 {
                g.i(a, 0);
                a.get_local(2);
                g.i(a, k * 4);
                a.op(op::ADD_I);
                a.op(op::SI32);
            }
            g.i(a, 4);
            a.get_local(2);
            g.i(a, 16);
            a.op(op::ADD_I);
            a.op(op::SI8);
            g.slot(a, S_INITRD);
            g.get(a, "length");
            a.get_local(2);
            g.i(a, 32);
            a.op(op::ADD_I);
            a.op(op::SI32);
            g.ret_i(a, 0);
            a.place(bad, false);
            g.ret_i(a, 8);
        }),
        ("wasi_snapshot_preview1", "fd_read") => g.method(mname, params, |g, a| {
            // (fd 1, iovs 2, n 3, nread 4); r5 i, r6 ptr, r7 len, r8 total, r9 k
            g.i(a, 0);
            a.set_local(8);
            g.i(a, 0);
            a.set_local(5);
            let lp = a.new_label();
            let done = a.new_label();
            let nxt = a.new_label();
            let bad = a.new_label();
            a.place(lp, true);
            a.get_local(5);
            a.get_local(3);
            a.branch(op::IFGE, done);
            a.get_local(2);
            a.get_local(5);
            g.i(a, 8);
            a.op(op::MULTIPLY_I);
            a.op(op::ADD_I);
            a.op(op::DUP);
            a.op(op::LI32);
            a.set_local(6);
            g.i(a, 4);
            a.op(op::ADD_I);
            a.op(op::LI32);
            a.set_local(7);
            let stdin = a.new_label();
            a.get_local(1);
            g.i(a, 0);
            a.branch(op::IFEQ, stdin);
            a.get_local(1);
            g.i(a, 4);
            a.branch(op::IFNE, bad);
            // initrd: k = min(len, initrd.length - pos)
            g.slot(a, S_INITRD);
            g.get(a, "length");
            g.slot(a, S_IPOS);
            a.op(op::SUBTRACT);
            a.op(op::CONVERT_I);
            a.set_local(9);
            let ok = a.new_label();
            a.get_local(9);
            a.get_local(7);
            a.branch(op::IFLE, ok);
            a.get_local(7);
            a.set_local(9);
            a.place(ok, false);
            a.get_local(9);
            g.i(a, 0);
            a.branch(op::IFLE, nxt);
            g.mem(a);
            a.get_local(6);
            g.set(a, "position");
            g.mem(a);
            g.slot(a, S_INITRD);
            g.slot(a, S_IPOS);
            a.get_local(9);
            g.callv(a, "writeBytes", 3);
            g.slot(a, S_IPOS);
            a.get_local(9);
            a.op(op::ADD);
            g.set_slot(a, S_IPOS);
            a.get_local(8);
            a.get_local(9);
            a.op(op::ADD_I);
            a.set_local(8);
            a.branch(op::JUMP, nxt);
            // stdin: copy queued bytes one at a time
            a.place(stdin, false);
            let blp = a.new_label();
            let bdone = a.new_label();
            g.i(a, 0);
            a.set_local(9);
            a.place(blp, true);
            a.get_local(9);
            a.get_local(7);
            a.branch(op::IFGE, bdone);
            g.slot(a, S_STDIN);
            g.get(a, "length");
            a.branch(op::IFFALSE, bdone);
            g.slot(a, S_STDIN);
            g.callp(a, "shift", 0);
            a.op(op::CONVERT_I);
            a.get_local(6);
            a.get_local(9);
            a.op(op::ADD_I);
            a.op(op::SI8);
            a.get_local(9);
            a.op(op::INCREMENT_I);
            a.set_local(9);
            a.branch(op::JUMP, blp);
            a.place(bdone, false);
            a.get_local(8);
            a.get_local(9);
            a.op(op::ADD_I);
            a.set_local(8);
            a.place(nxt, false);
            a.get_local(5);
            a.op(op::INCREMENT_I);
            a.set_local(5);
            a.branch(op::JUMP, lp);
            a.place(done, false);
            a.get_local(8);
            a.get_local(4);
            a.op(op::SI32);
            let some = a.new_label();
            a.get_local(8);
            a.branch(op::IFTRUE, some);
            a.get_local(1);
            a.branch(op::IFTRUE, some);
            g.ret_i(a, 6); // EAGAIN on an empty stdin
            a.place(some, false);
            g.ret_i(a, 0);
            a.place(bad, false);
            g.ret_i(a, 8);
        }),
        ("wasi_snapshot_preview1", "fd_write") => g.method(mname, params, |g, a| {
            // (fd 1, iovs 2, n 3, nwritten 4): append to the terminal buffer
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
            g.slot(a, S_OUT);
            g.read_str(a, 7, 8);
            a.op(op::ADD);
            g.set_slot(a, S_OUT);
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
        }),
        ("wasi_snapshot_preview1", "proc_exit") => g.method(mname, params, |g, a| {
            a.op(op::PUSHTRUE);
            g.set_slot(a, S_HALT);
            g.slot(a, S_OUT);
            g.s(a, "\n[the system has powered off]\n");
            a.op(op::ADD);
            g.set_slot(a, S_OUT);
            // Unwind out of the kernel for good (into scratch).
            g.slot(a, S_SCRATCH);
            a.op(op::CONVERT_I);
            a.set_local(2);
            g.arm(a, 2);
            g.s(a, "kind");
            g.i(a, 3);
            a.new_object(1);
            g.set_slot(a, S_PENDING);
            a.get_local(2);
            g.ax1(a, "asyncify_start_unwind");
            a.op(op::RETURNVOID);
        }),
        _ => return false,
    }
    true
}

/// Driver, poll completion, terminal and keyboard.
pub fn host(g: &mut G, cfg: &UkConfig) {
    let late = g.abc.pool.pub_late();
    g.method("uk_finish_poll", 4, |g, a| {
        // (in 1, out 2, nsubs 3, nevents 4); r5 i, r6 sub, r7 n, r8 ev, r9 tag
        g.i(a, 0);
        a.set_local(7);
        g.i(a, 0);
        a.set_local(5);
        let lp = a.new_label();
        let done = a.new_label();
        let next = a.new_label();
        a.place(lp, true);
        a.get_local(5);
        a.get_local(3);
        a.branch(op::IFGE, done);
        a.get_local(1);
        a.get_local(5);
        g.i(a, 48);
        a.op(op::MULTIPLY_I);
        a.op(op::ADD_I);
        a.set_local(6);
        a.get_local(6);
        g.i(a, 8);
        a.op(op::ADD_I);
        a.op(op::LI8);
        a.set_local(9);
        let fire = a.new_label();
        a.get_local(9);
        a.branch(op::IFFALSE, fire); // clocks always fire (a spurious wakeup is fine)
        g.slot(a, S_STDIN);
        g.get(a, "length");
        a.branch(op::IFFALSE, next);
        a.place(fire, false);
        a.get_local(2);
        a.get_local(7);
        g.i(a, 32);
        a.op(op::MULTIPLY_I);
        a.op(op::ADD_I);
        a.set_local(8);
        for k in 0..8 {
            g.i(a, 0);
            a.get_local(8);
            g.i(a, k * 4);
            a.op(op::ADD_I);
            a.op(op::SI32);
        }
        for k in [0, 4] {
            a.get_local(6);
            g.i(a, k);
            a.op(op::ADD_I);
            a.op(op::LI32);
            a.get_local(8);
            g.i(a, k);
            a.op(op::ADD_I);
            a.op(op::SI32);
        }
        a.get_local(9);
        a.get_local(8);
        g.i(a, 10);
        a.op(op::ADD_I);
        a.op(op::SI8);
        g.slot(a, S_STDIN);
        g.get(a, "length");
        a.get_local(8);
        g.i(a, 16);
        a.op(op::ADD_I);
        a.op(op::SI32);
        a.get_local(7);
        a.op(op::INCREMENT_I);
        a.set_local(7);
        a.place(next, false);
        a.get_local(5);
        a.op(op::INCREMENT_I);
        a.set_local(5);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        a.get_local(7);
        a.get_local(4);
        a.op(op::SI32);
        g.ret_i(a, 0);
    });

    // Runs one task until it unwinds; returns the pending record.
    g.method("uk_enter", 2, |g, a| {
        // (ctx 1, rewind 2)
        a.get_local(1);
        g.set_slot(a, S_RUNNING);
        a.op(op::PUSHNULL);
        g.set_slot(a, S_PENDING);
        let norew = a.new_label();
        a.get_local(2);
        a.branch(op::IFFALSE, norew);
        g.obj_get(a, 1, "buf");
        a.op(op::CONVERT_I);
        g.ax1(a, "asyncify_start_rewind");
        a.place(norew, false);
        let rff = a.new_label();
        let after = a.new_label();
        g.obj_get(a, 1, "kind");
        a.branch(op::IFTRUE, rff);
        g.recv(a);
        let st = g.export("_start");
        g.callv(a, &st, 0);
        a.branch(op::JUMP, after);
        a.place(rff, false);
        g.recv(a);
        for k in ["alo", "ahi", "blo", "bhi"] {
            g.obj_get(a, 1, k);
        }
        let rf = g.export("ret_from_fork");
        g.callv(a, &rf, 4);
        a.place(after, false);
        let unwound = a.new_label();
        g.state(a);
        g.i(a, 1);
        a.branch(op::IFEQ, unwound);
        g.s(a, "\n[host] a kernel task returned; stopping\n");
        g.slot(a, S_OUT);
        a.op(op::SWAP);
        a.op(op::ADD);
        g.set_slot(a, S_OUT);
        a.op(op::PUSHTRUE);
        g.set_slot(a, S_HALT);
        g.s(a, "kind");
        g.i(a, 3);
        a.new_object(1);
        a.op(op::RETURNVALUE);
        a.place(unwound, false);
        g.ax0(a, "asyncify_stop_unwind");
        g.slot(a, S_PENDING);
        a.op(op::RETURNVALUE);
    });

    // One frame of kernel time.
    g.method("uk_frame", 1, |g, a| {
        let gt = g.abc.pool.qname("flash.utils", "getTimer");
        let out = a.new_label();
        g.slot(a, S_HALT);
        a.branch(op::IFTRUE, out);
        // Let a couple of frames draw the terminal before the kernel starts.
        let go = a.new_label();
        g.slot(a, S_SWITCHES);
        g.i(a, 0);
        a.branch(op::IFGT, go);
        g.slot(a, S_SWITCHES);
        g.i(a, 1);
        a.op(op::SUBTRACT);
        g.set_slot(a, S_SWITCHES);
        g.slot(a, S_SWITCHES);
        g.i(a, -3);
        a.branch(op::IFGT, out);
        g.i(a, 1);
        g.set_slot(a, S_SWITCHES);
        a.place(go, false);
        a.find_prop_strict(gt);
        a.call_prop(gt, 0);
        g.set_slot(a, S_SLICE);
        let lp = a.new_label();
        a.place(lp, true);
        // p = uk_enter(next, rewind)   (r2)
        g.recv(a);
        g.slot(a, S_NEXT);
        g.slot(a, S_REWIND);
        g.callp(a, "uk_enter", 2);
        a.set_local(2);
        let not_switch = a.new_label();
        g.obj_get(a, 2, "kind");
        g.i(a, 1);
        a.branch(op::IFNE, not_switch);
        // switch: resume value = prev
        g.obj_get(a, 2, "plo");
        g.set_slot(a, S_RES_LO);
        g.obj_get(a, 2, "phi");
        g.set_slot(a, S_RES_HI);
        g.slot(a, S_SWITCHES);
        g.i(a, 1);
        a.op(op::ADD);
        g.set_slot(a, S_SWITCHES);
        let old_task = a.new_label();
        g.obj_get(a, 2, "isNew");
        a.branch(op::IFFALSE, old_task);
        // new task: drop any parked context, start ret_from_fork fresh
        g.slot(a, S_PARKED);
        g.obj_get(a, 2, "nlo");
        a.get_prop_late(late);
        a.set_local(3);
        let none = a.new_label();
        a.get_local(3);
        a.branch(op::IFFALSE, none);
        g.slot(a, S_PARKED);
        g.obj_get(a, 2, "nlo");
        a.op_u30(0x6A, late, -1);
        a.op(op::POP);
        let nb = a.new_label();
        g.obj_get(a, 3, "buf");
        a.branch(op::IFFALSE, nb);
        g.slot(a, S_FREE);
        g.obj_get(a, 3, "buf");
        g.callv(a, "push", 1);
        a.place(nb, false);
        a.place(none, false);
        g.s(a, "kind");
        g.i(a, 1);
        g.s(a, "alo");
        g.obj_get(a, 2, "plo");
        g.s(a, "ahi");
        g.obj_get(a, 2, "phi");
        g.s(a, "blo");
        g.obj_get(a, 2, "nlo");
        g.s(a, "bhi");
        g.obj_get(a, 2, "nhi");
        g.s(a, "buf");
        g.i(a, 0);
        a.new_object(6);
        g.set_slot(a, S_NEXT);
        a.op(op::PUSHFALSE);
        g.set_slot(a, S_REWIND);
        let cont = a.new_label();
        a.branch(op::JUMP, cont);
        a.place(old_task, false);
        g.slot(a, S_PARKED);
        g.obj_get(a, 2, "nlo");
        a.get_prop_late(late);
        a.set_local(3);
        let known = a.new_label();
        a.get_local(3);
        a.branch(op::IFTRUE, known);
        g.s(a, "\n[host] switch to an unknown task; stopping\n");
        g.slot(a, S_OUT);
        a.op(op::SWAP);
        a.op(op::ADD);
        g.set_slot(a, S_OUT);
        a.op(op::PUSHTRUE);
        g.set_slot(a, S_HALT);
        a.branch(op::JUMP, out);
        a.place(known, false);
        g.slot(a, S_PARKED);
        g.obj_get(a, 2, "nlo");
        a.op_u30(0x6A, late, -1);
        a.op(op::POP);
        a.get_local(3);
        g.set_slot(a, S_NEXT);
        a.op(op::PUSHTRUE);
        g.set_slot(a, S_REWIND);
        a.place(cont, false);
        // keep going while this frame has time left
        a.find_prop_strict(gt);
        a.call_prop(gt, 0);
        g.slot(a, S_SLICE);
        a.op(op::SUBTRACT);
        g.i(a, SLICE_MS);
        a.branch(op::IFLT, lp);
        a.branch(op::JUMP, out);
        a.place(not_switch, false);
        // idle / yield: resume the same task next frame
        g.slot(a, S_RUNNING);
        g.set_slot(a, S_NEXT);
        a.op(op::PUSHTRUE);
        g.set_slot(a, S_REWIND);
        a.place(out, false);
        g.recv(a);
        g.callv(a, "uk_flush", 0);
        a.op(op::RETURNVOID);
    });

    // Moves pending console output into the terminal.
    g.method("uk_flush", 0, |g, a| {
        let none = a.new_label();
        g.slot(a, S_OUT);
        g.get(a, "length");
        a.branch(op::IFFALSE, none);
        // s = out.replace(ansi, ""); out = ""
        g.slot(a, S_OUT);
        g.slot(a, S_ANSI);
        g.s(a, "");
        g.callp(a, "replace", 2);
        a.set_local(1);
        g.s(a, "");
        g.set_slot(a, S_OUT);
        a.get_local(1);
        g.trace(a);
        // parts = s.split("\b"); append parts[0]; each later part deletes one char first
        a.get_local(1);
        g.s(a, "\u{8}");
        g.callp(a, "split", 1);
        a.set_local(2);
        g.slot(a, S_TERM);
        a.get_local(2);
        g.i(a, 0);
        a.get_prop_late(late);
        g.callv(a, "appendText", 1);
        g.i(a, 1);
        a.set_local(3);
        let lp = a.new_label();
        let done = a.new_label();
        a.place(lp, true);
        a.get_local(3);
        a.get_local(2);
        g.get(a, "length");
        a.branch(op::IFGE, done);
        g.slot(a, S_TERM);
        g.slot(a, S_TERM);
        g.get(a, "text");
        g.i(a, 0);
        g.slot(a, S_TERM);
        g.get(a, "length");
        g.i(a, 1);
        a.op(op::SUBTRACT);
        g.callp(a, "substr", 2);
        g.set(a, "text");
        g.slot(a, S_TERM);
        a.get_local(2);
        a.get_local(3);
        a.get_prop_late(late);
        g.callv(a, "appendText", 1);
        a.get_local(3);
        a.op(op::INCREMENT_I);
        a.set_local(3);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        // keep the last ~24k characters
        let short = a.new_label();
        g.slot(a, S_TERM);
        g.get(a, "length");
        g.i(a, 32000);
        a.branch(op::IFLT, short);
        g.slot(a, S_TERM);
        g.slot(a, S_TERM);
        g.get(a, "text");
        g.i(a, -24000);
        g.callp(a, "substr", 1);
        g.set(a, "text");
        a.place(short, false);
        g.slot(a, S_TERM);
        g.slot(a, S_TERM);
        g.get(a, "maxScrollV");
        g.set(a, "scrollV");
        a.place(none, false);
        a.op(op::RETURNVOID);
    });

    // Keyboard -> stdin bytes.
    g.method("uk_key", 1, |g, a| {
        // r2 charCode, r3 keyCode
        a.get_local(1);
        g.get(a, "charCode");
        a.op(op::CONVERT_I);
        a.set_local(2);
        a.get_local(1);
        g.get(a, "keyCode");
        a.op(op::CONVERT_I);
        a.set_local(3);
        let push1 = |g: &mut G, a: &mut Asm, v: i32| {
            g.slot(a, S_STDIN);
            g.i(a, v);
            g.callv(a, "push", 1);
        };
        let done = a.new_label();
        // arrows
        for (kc, ch) in [(37, b'D'), (38, b'A'), (39, b'C'), (40, b'B')] {
            let no = a.new_label();
            a.get_local(3);
            g.i(a, kc);
            a.branch(op::IFNE, no);
            push1(g, a, 27);
            push1(g, a, b'[' as i32);
            push1(g, a, ch as i32);
            a.branch(op::JUMP, done);
            a.place(no, false);
        }
        // backspace -> DEL, enter -> CR
        for (kc, v) in [(8, 127), (13, 13), (27, 27), (9, 9)] {
            let no = a.new_label();
            a.get_local(3);
            g.i(a, kc);
            a.branch(op::IFNE, no);
            push1(g, a, v);
            a.branch(op::JUMP, done);
            a.place(no, false);
        }
        // ctrl+letter -> control code
        let noctrl = a.new_label();
        a.get_local(1);
        g.get(a, "ctrlKey");
        a.branch(op::IFFALSE, noctrl);
        a.get_local(3);
        g.i(a, 65);
        a.branch(op::IFLT, noctrl);
        a.get_local(3);
        g.i(a, 90);
        a.branch(op::IFGT, noctrl);
        g.slot(a, S_STDIN);
        a.get_local(3);
        g.i(a, 64);
        a.op(op::SUBTRACT_I);
        g.callv(a, "push", 1);
        a.branch(op::JUMP, done);
        a.place(noctrl, false);
        a.get_local(2);
        g.i(a, 0);
        a.branch(op::IFLE, done);
        a.get_local(2);
        g.i(a, 128);
        a.branch(op::IFGE, done);
        g.slot(a, S_STDIN);
        a.get_local(2);
        g.callv(a, "push", 1);
        a.place(done, false);
        a.op(op::RETURNVOID);
    });

    // Terminal + scheduler state; called from boot.
    let reserve_base = (cfg.total_pages - cfg.reserve_pages) * 65536;
    let total_bytes = cfg.total_pages as i64 * 65536;
    g.method("uk_setup", 0, |g, a| {
        // r1 main, r2 stage, r3 tf, r4 fmt, r5 p
        g.slot(a, crate::glue::SLOT_MAIN);
        a.set_local(1);
        a.get_local(1);
        g.get(a, "stage");
        a.set_local(2);
        // Loaded by another movie (off the display list): no stage to configure;
        // the parent drives keys (uk_stdin) and may show the console (main's child)
        let nostage = a.new_label();
        a.get_local(2);
        a.branch(op::IFFALSE, nostage);
        a.get_local(2);
        g.s(a, "noScale");
        g.set(a, "scaleMode");
        a.get_local(2);
        g.s(a, "TL");
        g.set(a, "align");
        a.place(nostage, false);
        a.op(op::PUSHNULL);
        g.set_slot(a, S_BRIDGE);
        g.i(a, cfg.irq_addr);
        g.set_slot(a, S_IRQADDR);
        g.new0(a, "flash.text", "TextField");
        a.set_local(3);
        for (p, v) in [("x", 0), ("y", 0), ("width", STAGE_W), ("height", STAGE_H)] {
            a.get_local(3);
            g.i(a, v);
            g.set(a, p);
        }
        a.get_local(3);
        a.op(op::PUSHTRUE);
        g.set(a, "multiline");
        a.get_local(3);
        a.op(op::PUSHTRUE);
        g.set(a, "wordWrap");
        a.get_local(3);
        a.op(op::PUSHTRUE);
        g.set(a, "background");
        a.get_local(3);
        g.i(a, 0x101010);
        g.set(a, "backgroundColor");
        a.get_local(3);
        a.op(op::PUSHFALSE);
        g.set(a, "selectable");
        g.lex(a, "flash.text", "TextFormat");
        g.s(a, "_typewriter");
        g.i(a, 13);
        g.i(a, 0xD0D0D0);
        a.construct(3);
        a.set_local(4);
        a.get_local(3);
        a.get_local(4);
        g.set(a, "defaultTextFormat");
        a.get_local(3);
        g.s(a, "unkernel: Linux in Flash. Booting (about half a minute to a shell)...\n\n");
        g.set(a, "text");
        a.get_local(1);
        a.get_local(3);
        g.callv(a, "addChild", 1);
        a.get_local(3);
        g.set_slot(a, S_TERM);
        // state
        g.s(a, "");
        g.set_slot(a, S_OUT);
        a.op(op::PUSHFALSE);
        g.set_slot(a, S_HALT);
        a.new_object(0);
        g.set_slot(a, S_PARKED);
        a.new_array(0);
        g.set_slot(a, S_STDIN);
        g.i(a, 0);
        g.set_slot(a, S_SWITCHES);
        g.i(a, 0);
        g.set_slot(a, S_RES_LO);
        g.i(a, 0);
        g.set_slot(a, S_RES_HI);
        g.lex(a, "", "RegExp");
        g.s(a, "\u{1b}\\[[0-9;?]*[A-Za-z]|\u{1b}[()][A-Za-z0-9]|\u{1b}[78=>]|\r|\u{7}");
        g.s(a, "g");
        a.construct(2);
        g.set_slot(a, S_ANSI);
        g.lex(a, "", "InitrdBlob");
        a.construct(0);
        g.set_slot(a, S_INITRD);
        g.i(a, 0);
        g.set_slot(a, S_IPOS);
        // asyncify buffers: scratch at the reserve base, the rest free
        g.i(a, reserve_base);
        g.set_slot(a, S_SCRATCH);
        a.new_array(0);
        g.set_slot(a, S_FREE);
        g.i(a, reserve_base + BUF_SIZE);
        a.set_local(5);
        let lp = a.new_label();
        let done = a.new_label();
        a.place(lp, true);
        a.get_local(5);
        g.i(a, BUF_SIZE);
        a.op(op::ADD);
        g.d(a, total_bytes as f64);
        a.branch(op::IFGT, done);
        g.slot(a, S_FREE);
        a.get_local(5);
        g.callv(a, "push", 1);
        a.get_local(5);
        g.i(a, BUF_SIZE);
        a.op(op::ADD_I);
        a.set_local(5);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        // first task: _start
        g.s(a, "kind");
        g.i(a, 0);
        g.s(a, "buf");
        g.i(a, 0);
        a.new_object(2);
        g.set_slot(a, S_NEXT);
        a.op(op::PUSHFALSE);
        g.set_slot(a, S_REWIND);
        let nokeys = a.new_label();
        a.get_local(2);
        a.branch(op::IFFALSE, nokeys);
        a.get_local(2);
        g.listen(a, "keyDown", "uk_key");
        a.place(nokeys, false);
        a.get_local(1);
        g.listen(a, "enterFrame", "uk_frame");
        a.op(op::RETURNVOID);
    });
}
