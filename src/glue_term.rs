//! `--host term`: a terminal and a fiber scheduler for interactive programs
//! (first user: flashbox, the userland in funkernel/userland).
//!
//! The module imports a handful of `flash.fb_*` functions; the four that
//! suspend (`fb_wait`, `fb_yield`, `fb_spawn`, `fb_exit_fiber`) must be
//! Asyncify imports. The host keeps a stack of fibers, each with its own
//! Asyncify buffer (the module exports `fiber_bufs`, `fiber_buf_size` and
//! `fiber_count`):
//!
//! - fiber 0 runs `_start`; `fb_spawn(id)` suspends the caller and starts
//!   `fiber_entry(id)` on a new fiber; when that returns (or calls
//!   `fb_exit_fiber(code)`), the caller resumes and `fb_spawn` returns the
//!   code. An ended fiber's shadow stack pointer is put back through the
//!   module's `__get_sp`/`__set_sp` exports.
//! - `fb_wait(ms)` suspends until a key arrives or `ms` pass (ms < 0: no
//!   timeout); `fb_yield()` suspends until the next frame once this frame's
//!   time slice is used up.
//! - `fb_write(ptr, len)` appends UTF-8 to the terminal (`\b` deletes a
//!   character, `\x0c` clears, ANSI escapes are dropped); `fb_read_key()`
//!   pops a key byte (-1 if none); `fb_interrupted()` reports Ctrl-C;
//!   `fb_now()` is milliseconds since the epoch.
//!
//! - `fb_sys(req, len) -> n`: a host system call. `req` is UTF-8 JSON
//!   `{"op": NAME, "args": [...]}`; the reply (`{"r": result, "e": error}`,
//!   n bytes, read with `fb_sys_read(dst)`) comes from the embedding movie's
//!   `bridge.sys(op, args)`, or, when this is the root movie and the player
//!   offers them (Flash OS's Ruffle, `--fos-syscalls`), from
//!   `ExternalInterface.call("fos." + op, token, ...args)`. -1: no host.
//! - `fb_term_info() -> cols | rows << 12 | ansi << 24`.
//!
//! Embedding: loaded as a child movie (no stage at boot), the SWF draws
//! nothing and listens to nothing. The loaded movie's `w` is the instance to
//! talk to: the parent calls `w.t_embed(bridge)` (bridge:
//! `write(text)`, `sys(op, args)`, `size() -> cols | rows << 12`), then
//! `t_input(text)` for keys (`\x03` is Ctrl-C), `t_frame(null)` regularly,
//! and reads `t_halt`. Output goes to `bridge.write` unchanged (an ANSI
//! terminal is assumed).
//!
//! funkernel/userland/host.mjs is the same host in JavaScript.

use crate::abc::{op, Asm, Label};
use crate::glue::{G, SLOT_MAIN, STAGE_H, STAGE_W};

pub const T_FIBERS: u32 = 240;
pub const T_FREE: u32 = 241;
pub const T_PENDING: u32 = 242;
pub const T_SLICE: u32 = 243;
pub const T_KEYS: u32 = 244;
pub const T_INTR: u32 = 245;
pub const T_TERM: u32 = 246;
pub const T_OUT: u32 = 247;
pub const T_HALT: u32 = 248;
pub const T_WAKE: u32 = 249;
pub const T_WAITING: u32 = 250;
pub const T_ANSI: u32 = 251;
pub const T_BUFSIZE: u32 = 252;
pub const T_CTRL: u32 = 253;
pub const T_EMBED: u32 = 254;
pub const T_BRIDGE: u32 = 255;
pub const T_TOKEN: u32 = 256;
pub const T_RESP: u32 = 257;
pub const T_INFRAME: u32 = 258;
pub const T_MAX: u32 = 258;

pub const TERM_SLOTS: &[(u32, &str)] = &[
    (T_FIBERS, "t_fibers"),
    (T_FREE, "t_free"),
    (T_PENDING, "t_pending"),
    (T_SLICE, "t_slice"),
    (T_KEYS, "t_keys"),
    (T_INTR, "t_intr"),
    (T_TERM, "t_term"),
    (T_OUT, "t_out"),
    (T_HALT, "t_halt"),
    (T_WAKE, "t_wake"),
    (T_WAITING, "t_waiting"),
    (T_ANSI, "t_ansi"),
    (T_BUFSIZE, "t_bufsize"),
    (T_CTRL, "t_ctrl"),
    (T_EMBED, "t_embedded"),
    (T_BRIDGE, "t_bridge"),
    (T_TOKEN, "t_token"),
    (T_RESP, "t_resp"),
    (T_INFRAME, "t_inframe"),
];

/// The standalone terminal's size in cells (13px _typewriter on 800x600).
const DUMB_COLS: i32 = 96;
const DUMB_ROWS: i32 = 38;

/// Milliseconds of program time per frame before yielding to Flash. Kept
/// below the frame time so the player has idle time left for input events.
const SLICE_MS: i32 = 24;
/// Pending output that makes `fb_yield` suspend early, so the terminal can
/// catch up (and keys still arrive) while a program floods it.
const OUT_HIGH: i32 = 16384;
/// The most text one flush adds to the terminal.
const FLUSH_MAX: i32 = 24000;
const CURSOR: &str = "\u{2588}";

// pending kinds
const K_WAIT: i32 = 1;
const K_YIELD: i32 = 2;
const K_SPAWN: i32 = 3;
const K_EXIT: i32 = 4;
const K_RETURN: i32 = 5;
const K_HALT: i32 = 6;

impl<'a> G<'a> {
    fn t_state(&mut self, a: &mut Asm) {
        self.recv(a);
        let f = self.export("asyncify_get_state");
        self.callp(a, &f, 0);
    }
    fn t_ax0(&mut self, a: &mut Asm, name: &str) {
        self.recv(a);
        let f = self.export(name);
        self.callv(a, &f, 0);
    }
    fn t_ax1(&mut self, a: &mut Asm, name: &str, reg: u32) {
        self.recv(a);
        a.get_local(reg);
        let f = self.export(name);
        self.callv(a, &f, 1);
    }
    fn t_timer(&mut self, a: &mut Asm) {
        let gt = self.abc.pool.qname("flash.utils", "getTimer");
        a.find_prop_strict(gt);
        a.call_prop(gt, 0);
    }
    /// Pushes the running (top) fiber.
    fn t_top(&mut self, a: &mut Asm) {
        let late = self.abc.pool.pub_late();
        self.slot(a, T_FIBERS);
        self.slot(a, T_FIBERS);
        self.get(a, "length");
        self.i(a, 1);
        a.op(op::SUBTRACT);
        a.get_prop_late(late);
    }
    fn t_if_rewinding(&mut self, a: &mut Asm, l: Label) {
        self.t_state(a);
        self.i(a, 2);
        a.branch(op::IFEQ, l);
    }
    /// [pending] -> stores it, arms the top fiber's buffer and starts unwinding.
    fn t_unwind(&mut self, a: &mut Asm) {
        let r = 20;
        self.set_slot(a, T_PENDING);
        self.t_top(a);
        self.get(a, "buf");
        a.op(op::CONVERT_I);
        a.set_local(r);
        // header: [buf] = buf + 8 (current), [buf + 4] = buf + size (end)
        a.get_local(r);
        self.i(a, 8);
        a.op(op::ADD_I);
        a.get_local(r);
        a.op(op::SI32);
        a.get_local(r);
        self.slot(a, T_BUFSIZE);
        a.op(op::ADD_I);
        a.get_local(r);
        self.i(a, 4);
        a.op(op::ADD_I);
        a.op(op::SI32);
        self.t_ax1(a, "asyncify_start_unwind", r);
    }
    fn t_append_out(&mut self, a: &mut Asm, s: &str) {
        self.slot(a, T_OUT);
        self.s(a, s);
        a.op(op::ADD);
        self.set_slot(a, T_OUT);
    }
}

/// Import shims for `flash.*`; returns false for other imports.
pub fn import_shim(g: &mut G, mname: &str, module: &str, name: &str, params: u32) -> bool {
    if module != "flash" {
        return false;
    }
    match name {
        "fb_write" => g.method(mname, params, |g, a| {
            g.slot(a, T_OUT);
            g.read_str(a, 1, 2);
            a.op(op::ADD);
            g.set_slot(a, T_OUT);
            a.op(op::RETURNVOID);
        }),
        "fb_read_key" => g.method(mname, params, |g, a| {
            let none = a.new_label();
            g.slot(a, T_KEYS);
            g.get(a, "length");
            a.branch(op::IFFALSE, none);
            g.slot(a, T_KEYS);
            g.callp(a, "shift", 0);
            a.op(op::CONVERT_I);
            a.op(op::RETURNVALUE);
            a.place(none, false);
            g.ret_i(a, -1);
        }),
        "fb_now" => g.method(mname, params, |g, a| {
            g.lex(a, "", "Date");
            a.construct(0);
            g.callp(a, "getTime", 0);
            a.op(op::RETURNVALUE);
        }),
        "fb_interrupted" => g.method(mname, params, |g, a| {
            let no = a.new_label();
            g.slot(a, T_INTR);
            a.branch(op::IFFALSE, no);
            a.op(op::PUSHFALSE);
            g.set_slot(a, T_INTR);
            g.ret_i(a, 1);
            a.place(no, false);
            g.ret_i(a, 0);
        }),
        "fb_wait" => g.method(mname, params, |g, a| {
            // (ms 1)
            let rew = a.new_label();
            let ret = a.new_label();
            let inf = a.new_label();
            let set = a.new_label();
            g.t_if_rewinding(a, rew);
            g.slot(a, T_KEYS);
            g.get(a, "length");
            a.branch(op::IFTRUE, ret);
            g.slot(a, T_INTR);
            a.branch(op::IFTRUE, ret);
            a.get_local(1);
            g.d(a, 0.0);
            a.branch(op::IFLT, inf);
            g.t_timer(a);
            a.get_local(1);
            a.op(op::ADD);
            g.set_slot(a, T_WAKE);
            a.branch(op::JUMP, set);
            a.place(inf, false);
            g.i(a, -1);
            g.set_slot(a, T_WAKE);
            a.place(set, false);
            g.s(a, "kind");
            g.i(a, K_WAIT);
            a.new_object(1);
            g.t_unwind(a);
            a.op(op::RETURNVOID);
            a.place(rew, false);
            g.t_ax0(a, "asyncify_stop_rewind");
            a.place(ret, false);
            a.op(op::RETURNVOID);
        }),
        "fb_yield" => g.method(mname, params, |g, a| {
            let rew = a.new_label();
            let keep = a.new_label();
            let now = a.new_label();
            g.t_if_rewinding(a, rew);
            g.slot(a, T_OUT);
            g.get(a, "length");
            g.i(a, OUT_HIGH);
            a.branch(op::IFGT, now);
            g.t_timer(a);
            g.slot(a, T_SLICE);
            a.op(op::SUBTRACT);
            g.i(a, SLICE_MS);
            a.branch(op::IFLT, keep);
            a.place(now, false);
            g.s(a, "kind");
            g.i(a, K_YIELD);
            a.new_object(1);
            g.t_unwind(a);
            a.place(keep, false);
            a.op(op::RETURNVOID);
            a.place(rew, false);
            g.t_ax0(a, "asyncify_stop_rewind");
            a.op(op::RETURNVOID);
        }),
        "fb_spawn" => g.method(mname, params, |g, a| {
            // (id 1) -> exit code of the new fiber
            let rew = a.new_label();
            g.t_if_rewinding(a, rew);
            g.s(a, "kind");
            g.i(a, K_SPAWN);
            g.s(a, "id");
            a.get_local(1);
            a.new_object(2);
            g.t_unwind(a);
            g.ret_i(a, 0);
            a.place(rew, false);
            g.t_ax0(a, "asyncify_stop_rewind");
            g.t_top(a);
            g.get(a, "resume");
            a.op(op::CONVERT_I);
            a.op(op::RETURNVALUE);
        }),
        "fb_term_info" => g.method(mname, params, |g, a| {
            let dumb = a.new_label();
            g.slot(a, T_EMBED);
            a.branch(op::IFFALSE, dumb);
            g.slot(a, T_BRIDGE);
            g.callp(a, "size", 0);
            a.op(op::CONVERT_I);
            g.i(a, 1 << 24);
            a.op(op::BITOR);
            a.op(op::RETURNVALUE);
            a.place(dumb, false);
            g.ret_i(a, DUMB_COLS | DUMB_ROWS << 12);
        }),
        "fb_sys" => g.method(mname, params, |g, a| {
            // (req 1, len 2); r3 request, r4 result, r5 error, r6 json
            let have = a.new_label();
            let viaei = a.new_label();
            let got = a.new_label();
            let done = a.new_label();
            g.slot(a, T_EMBED);
            a.branch(op::IFTRUE, have);
            g.slot(a, T_TOKEN);
            a.branch(op::IFTRUE, have);
            g.ret_i(a, -1);
            a.place(have, false);
            g.lex(a, "", "JSON");
            g.read_str(a, 1, 2);
            g.callp(a, "parse", 1);
            a.set_local(3);
            a.op(op::PUSHNULL);
            a.set_local(5);
            g.slot(a, T_EMBED);
            a.branch(op::IFFALSE, viaei);
            // bridge.sys(op, args)
            g.slot(a, T_BRIDGE);
            a.get_local(3);
            g.get(a, "op");
            a.get_local(3);
            g.get(a, "args");
            g.callp(a, "sys", 2);
            a.set_local(4);
            a.get_local(4);
            a.op(op::PUSHNULL);
            a.branch(op::IFNE, done);
            g.slot(a, T_BRIDGE);
            g.s(a, "error");
            a.new_array(0);
            g.callp(a, "sys", 2);
            a.set_local(5);
            a.branch(op::JUMP, done);
            // ExternalInterface.call.apply(null, ["fos." + op, token].concat(args))
            a.place(viaei, false);
            g.lex(a, "flash.external", "ExternalInterface");
            g.get(a, "call");
            a.op(op::PUSHNULL);
            g.s(a, "fos.");
            a.get_local(3);
            g.get(a, "op");
            a.op(op::ADD);
            g.slot(a, T_TOKEN);
            a.new_array(2);
            a.get_local(3);
            g.get(a, "args");
            g.callp(a, "concat", 1);
            g.callp(a, "apply", 2);
            a.set_local(4);
            a.get_local(4);
            a.op(op::PUSHNULL);
            a.branch(op::IFNE, got);
            g.lex(a, "flash.external", "ExternalInterface");
            g.s(a, "fos.error");
            g.slot(a, T_TOKEN);
            g.callp(a, "call", 2);
            a.set_local(5);
            a.place(got, false);
            a.place(done, false);
            // reply
            g.lex(a, "", "JSON");
            g.s(a, "r");
            a.get_local(4);
            g.s(a, "e");
            a.get_local(5);
            a.new_object(2);
            g.callp(a, "stringify", 1);
            a.set_local(6);
            g.new0(a, "flash.utils", "ByteArray");
            g.set_slot(a, T_RESP);
            g.slot(a, T_RESP);
            a.get_local(6);
            g.callv(a, "writeUTFBytes", 1);
            g.slot(a, T_RESP);
            g.get(a, "length");
            a.op(op::CONVERT_I);
            a.op(op::RETURNVALUE);
        }),
        "fb_sys_read" => g.method(mname, params, |g, a| {
            // (dst 1)
            g.mem(a);
            a.get_local(1);
            g.set(a, "position");
            g.mem(a);
            g.slot(a, T_RESP);
            g.callv(a, "writeBytes", 1);
            a.op(op::RETURNVOID);
        }),
        "fb_exit_fiber" => g.method(mname, params, |g, a| {
            g.s(a, "kind");
            g.i(a, K_EXIT);
            g.s(a, "code");
            a.get_local(1);
            a.new_object(2);
            g.t_unwind(a);
            a.op(op::RETURNVOID);
        }),
        _ => return false,
    }
    true
}

/// Scheduler, frame loop, terminal and keyboard.
pub fn host(g: &mut G) {
    let late = g.abc.pool.pub_late();

    // Runs the top fiber until it suspends, returns or ends; returns the
    // pending record ({kind, ...}).
    g.method("t_step", 0, |g, a| {
        // r1 fiber, r2 buf, r3 result, r4 pending, r5 kind
        g.t_top(a);
        a.set_local(1);
        a.op(op::PUSHNULL);
        g.set_slot(a, T_PENDING);
        let norew = a.new_label();
        a.get_local(1);
        g.get(a, "rewind");
        a.branch(op::IFFALSE, norew);
        a.get_local(1);
        g.get(a, "buf");
        a.op(op::CONVERT_I);
        a.set_local(2);
        g.t_ax1(a, "asyncify_start_rewind", 2);
        a.place(norew, false);
        a.get_local(1);
        a.op(op::PUSHFALSE);
        g.set(a, "rewind");
        // run its entry point
        let child = a.new_label();
        let after = a.new_label();
        a.get_local(1);
        g.get(a, "id");
        g.i(a, 0);
        a.branch(op::IFGE, child);
        g.recv(a);
        let st = g.export("_start");
        g.callv(a, &st, 0);
        g.i(a, 0);
        a.set_local(3);
        a.branch(op::JUMP, after);
        a.place(child, false);
        g.recv(a);
        a.get_local(1);
        g.get(a, "id");
        let fe = g.export("fiber_entry");
        g.callp(a, &fe, 1);
        a.set_local(3);
        a.place(after, false);
        let notunw = a.new_label();
        g.t_state(a);
        g.i(a, 1);
        a.branch(op::IFNE, notunw);
        g.t_ax0(a, "asyncify_stop_unwind");
        a.place(notunw, false);
        let havep = a.new_label();
        g.slot(a, T_PENDING);
        a.branch(op::IFTRUE, havep);
        g.s(a, "kind");
        g.i(a, K_RETURN);
        g.s(a, "code");
        a.get_local(3);
        a.new_object(2);
        g.set_slot(a, T_PENDING);
        a.place(havep, false);
        g.slot(a, T_PENDING);
        a.set_local(4);
        a.get_local(4);
        g.get(a, "kind");
        a.op(op::CONVERT_I);
        a.set_local(5);
        let spawn = a.new_label();
        let fin = a.new_label();
        a.get_local(5);
        g.i(a, K_SPAWN);
        a.branch(op::IFEQ, spawn);
        a.get_local(5);
        g.i(a, K_EXIT);
        a.branch(op::IFGE, fin);
        // wait / yield: resume this fiber later
        a.get_local(1);
        a.op(op::PUSHTRUE);
        g.set(a, "rewind");
        a.get_local(4);
        a.op(op::RETURNVALUE);
        // spawn: park this fiber, push the new one
        a.place(spawn, false);
        a.get_local(1);
        a.op(op::PUSHTRUE);
        g.set(a, "rewind");
        let have_buf = a.new_label();
        g.slot(a, T_FREE);
        g.get(a, "length");
        a.branch(op::IFTRUE, have_buf);
        // out of fibers: fail the spawn with 126
        a.get_local(1);
        g.i(a, 126);
        g.set(a, "resume");
        g.t_append_out(a, "\n[host] too many nested programs\n");
        a.get_local(4);
        a.op(op::RETURNVALUE);
        a.place(have_buf, false);
        g.slot(a, T_FIBERS);
        g.s(a, "id");
        a.get_local(4);
        g.get(a, "id");
        g.s(a, "buf");
        g.slot(a, T_FREE);
        g.callp(a, "pop", 0);
        g.s(a, "rewind");
        a.op(op::PUSHFALSE);
        g.s(a, "sp");
        g.recv(a);
        let gsp = g.export("__get_sp");
        g.callp(a, &gsp, 0);
        g.s(a, "resume");
        g.i(a, 0);
        a.new_object(5);
        g.callv(a, "push", 1);
        a.get_local(4);
        a.op(op::RETURNVALUE);
        // exit / return: pop this fiber, resume its parent with the code
        a.place(fin, false);
        let notroot = a.new_label();
        g.slot(a, T_FIBERS);
        g.get(a, "length");
        g.i(a, 1);
        a.branch(op::IFGT, notroot);
        a.op(op::PUSHTRUE);
        g.set_slot(a, T_HALT);
        g.t_append_out(a, "\n[the shell exited; reload to start again]\n");
        g.s(a, "kind");
        g.i(a, K_HALT);
        a.new_object(1);
        a.op(op::RETURNVALUE);
        a.place(notroot, false);
        g.slot(a, T_FIBERS);
        g.callp(a, "pop", 0);
        a.op(op::POP);
        g.slot(a, T_FREE);
        a.get_local(1);
        g.get(a, "buf");
        g.callv(a, "push", 1);
        let noreset = a.new_label();
        a.get_local(5);
        g.i(a, K_EXIT);
        a.branch(op::IFNE, noreset);
        g.recv(a);
        a.get_local(1);
        g.get(a, "sp");
        let ssp = g.export("__set_sp");
        g.callv(a, &ssp, 1);
        a.place(noreset, false);
        g.t_top(a);
        a.get_local(4);
        g.get(a, "code");
        g.set(a, "resume");
        a.get_local(4);
        a.op(op::RETURNVALUE);
    });

    // One frame: run fibers until one waits for input, yields, or the
    // frame's time is used up.
    g.method("t_frame", 1, |g, a| {
        let out = a.new_label();
        let go = a.new_label();
        let wake = a.new_label();
        let busy = a.new_label();
        // never re-entered (an embedding parent might call back in from bridge.write)
        g.slot(a, T_INFRAME);
        a.branch(op::IFTRUE, busy);
        a.op(op::PUSHTRUE);
        g.set_slot(a, T_INFRAME);
        g.slot(a, T_HALT);
        a.branch(op::IFTRUE, out);
        g.t_timer(a);
        g.set_slot(a, T_SLICE);
        g.slot(a, T_WAITING);
        a.branch(op::IFFALSE, go);
        g.slot(a, T_KEYS);
        g.get(a, "length");
        a.branch(op::IFTRUE, wake);
        g.slot(a, T_INTR);
        a.branch(op::IFTRUE, wake);
        g.slot(a, T_WAKE);
        g.i(a, 0);
        a.branch(op::IFLT, out);
        g.t_timer(a);
        g.slot(a, T_WAKE);
        a.branch(op::IFLT, out);
        a.place(wake, false);
        a.op(op::PUSHFALSE);
        g.set_slot(a, T_WAITING);
        a.place(go, false);
        let lp = a.new_label();
        a.place(lp, true);
        g.recv(a);
        g.callp(a, "t_step", 0);
        g.get(a, "kind");
        a.op(op::CONVERT_I);
        a.set_local(2);
        let notwait = a.new_label();
        a.get_local(2);
        g.i(a, K_WAIT);
        a.branch(op::IFNE, notwait);
        a.op(op::PUSHTRUE);
        g.set_slot(a, T_WAITING);
        a.branch(op::JUMP, out);
        a.place(notwait, false);
        a.get_local(2);
        g.i(a, K_YIELD);
        a.branch(op::IFEQ, out);
        a.get_local(2);
        g.i(a, K_HALT);
        a.branch(op::IFEQ, out);
        g.t_timer(a);
        g.slot(a, T_SLICE);
        a.op(op::SUBTRACT);
        g.i(a, SLICE_MS);
        a.branch(op::IFLT, lp);
        a.place(out, false);
        a.op(op::PUSHFALSE);
        g.set_slot(a, T_INFRAME);
        g.recv(a);
        g.callv(a, "t_flush", 0);
        a.place(busy, false);
        a.op(op::RETURNVOID);
    });

    // Moves pending output into the terminal.
    g.method("t_flush", 0, |g, a| {
        // r1 text, r2 parts, r3 i, r4 term
        let none = a.new_label();
        g.slot(a, T_OUT);
        g.get(a, "length");
        a.branch(op::IFFALSE, none);
        let own = a.new_label();
        g.slot(a, T_EMBED);
        a.branch(op::IFFALSE, own);
        g.slot(a, T_BRIDGE);
        g.slot(a, T_OUT);
        g.callv(a, "write", 1);
        g.s(a, "");
        g.set_slot(a, T_OUT);
        a.op(op::RETURNVOID);
        a.place(own, false);
        g.slot(a, T_OUT);
        g.slot(a, T_ANSI);
        g.s(a, "");
        g.callp(a, "replace", 2);
        a.set_local(1);
        g.s(a, "");
        g.set_slot(a, T_OUT);
        let small = a.new_label();
        a.get_local(1);
        g.get(a, "length");
        g.i(a, FLUSH_MAX);
        a.branch(op::IFLE, small);
        a.get_local(1);
        g.i(a, -FLUSH_MAX);
        g.callp(a, "substr", 1);
        a.set_local(1);
        a.place(small, false);
        a.get_local(1);
        g.trace(a);
        g.slot(a, T_TERM);
        a.set_local(4);
        // drop the cursor
        let del_last = |g: &mut G, a: &mut Asm| {
            a.get_local(4);
            a.get_local(4);
            g.get(a, "length");
            g.i(a, 1);
            a.op(op::SUBTRACT);
            a.get_local(4);
            g.get(a, "length");
            g.s(a, "");
            g.callv(a, "replaceText", 3);
        };
        del_last(g, a);
        // form feed clears: keep what follows the last one
        let noclear = a.new_label();
        a.get_local(1);
        g.s(a, "\u{c}");
        g.callp(a, "split", 1);
        a.set_local(2);
        a.get_local(2);
        g.get(a, "length");
        g.i(a, 1);
        a.branch(op::IFLE, noclear);
        a.get_local(4);
        g.s(a, "");
        g.set(a, "text");
        a.get_local(2);
        a.get_local(2);
        g.get(a, "length");
        g.i(a, 1);
        a.op(op::SUBTRACT);
        a.get_prop_late(late);
        a.set_local(1);
        a.place(noclear, false);
        // each \b after the first part deletes one character
        a.get_local(1);
        g.s(a, "\u{8}");
        g.callp(a, "split", 1);
        a.set_local(2);
        a.get_local(4);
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
        let skip = a.new_label();
        a.get_local(4);
        g.get(a, "length");
        a.branch(op::IFFALSE, skip);
        del_last(g, a);
        a.place(skip, false);
        a.get_local(4);
        a.get_local(2);
        a.get_local(3);
        a.get_prop_late(late);
        g.callv(a, "appendText", 1);
        a.get_local(3);
        a.op(op::INCREMENT_I);
        a.set_local(3);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        // keep the last ~40k characters
        let short = a.new_label();
        a.get_local(4);
        g.get(a, "length");
        g.i(a, 60000);
        a.branch(op::IFLT, short);
        a.get_local(4);
        g.i(a, 0);
        a.get_local(4);
        g.get(a, "length");
        g.i(a, 40000);
        a.op(op::SUBTRACT);
        g.s(a, "");
        g.callv(a, "replaceText", 3);
        a.place(short, false);
        a.get_local(4);
        g.s(a, CURSOR);
        g.callv(a, "appendText", 1);
        a.get_local(4);
        a.get_local(4);
        g.get(a, "maxScrollV");
        g.set(a, "scrollV");
        a.place(none, false);
        a.op(op::RETURNVOID);
    });

    // Keyboard -> key bytes (Ctrl-C sets the interrupt flag instead).
    g.method("t_key", 1, |g, a| {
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
            g.slot(a, T_KEYS);
            g.i(a, v);
            g.callv(a, "push", 1);
        };
        let done = a.new_label();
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
        for (kc, v) in [(8, 127), (13, 13), (27, 27), (9, 9), (46, 127)] {
            let no = a.new_label();
            a.get_local(3);
            g.i(a, kc);
            a.branch(op::IFNE, no);
            push1(g, a, v);
            a.branch(op::JUMP, done);
            a.place(no, false);
        }
        // Ctrl: tracked by hand too, because a key event handled late (while
        // a program runs) reports the modifier's state at handling time.
        let not_ctrl_key = a.new_label();
        a.get_local(3);
        g.i(a, 17);
        a.branch(op::IFNE, not_ctrl_key);
        a.op(op::PUSHTRUE);
        g.set_slot(a, T_CTRL);
        a.branch(op::JUMP, done);
        a.place(not_ctrl_key, false);
        // The Linux player reports Ctrl-C (its copy key) as keyCode -1.
        let intr = a.new_label();
        a.get_local(3);
        g.i(a, -1);
        a.branch(op::IFEQ, intr);
        // Ctrl+letter
        let noctrl = a.new_label();
        let ctrl = a.new_label();
        a.get_local(1);
        g.get(a, "ctrlKey");
        a.branch(op::IFTRUE, ctrl);
        g.slot(a, T_CTRL);
        a.branch(op::IFFALSE, noctrl);
        a.place(ctrl, false);
        a.get_local(3);
        g.i(a, 65);
        a.branch(op::IFLT, noctrl);
        a.get_local(3);
        g.i(a, 90);
        a.branch(op::IFGT, noctrl);
        let not_c = a.new_label();
        a.get_local(3);
        g.i(a, 67);
        a.branch(op::IFNE, not_c);
        a.place(intr, false);
        a.op(op::PUSHTRUE);
        g.set_slot(a, T_INTR);
        a.branch(op::JUMP, done);
        a.place(not_c, false);
        g.slot(a, T_KEYS);
        a.get_local(3);
        g.i(a, 64);
        a.op(op::SUBTRACT_I);
        g.callv(a, "push", 1);
        a.branch(op::JUMP, done);
        a.place(noctrl, false);
        // printable: ASCII as is, the rest as UTF-8
        a.get_local(2);
        g.i(a, 32);
        a.branch(op::IFLT, done);
        let utf8 = a.new_label();
        a.get_local(2);
        g.i(a, 128);
        a.branch(op::IFGE, utf8);
        g.slot(a, T_KEYS);
        a.get_local(2);
        g.callv(a, "push", 1);
        a.branch(op::JUMP, done);
        a.place(utf8, false);
        // bytes = new ByteArray; writeUTFBytes(String.fromCharCode(c)); push each
        g.new0(a, "flash.utils", "ByteArray");
        a.set_local(4);
        a.get_local(4);
        g.lex(a, "", "String");
        a.get_local(2);
        g.callp(a, "fromCharCode", 1);
        g.callv(a, "writeUTFBytes", 1);
        g.i(a, 0);
        a.set_local(5);
        let blp = a.new_label();
        a.place(blp, true);
        a.get_local(5);
        a.get_local(4);
        g.get(a, "length");
        a.branch(op::IFGE, done);
        g.slot(a, T_KEYS);
        a.get_local(4);
        a.get_local(5);
        a.get_prop_late(late);
        g.callv(a, "push", 1);
        a.get_local(5);
        a.op(op::INCREMENT_I);
        a.set_local(5);
        a.branch(op::JUMP, blp);
        a.place(done, false);
        a.op(op::RETURNVOID);
    });

    // Embedding API (see the module docs).
    g.method("t_embed", 1, |g, a| {
        a.get_local(1);
        g.set_slot(a, T_BRIDGE);
        a.op(op::PUSHTRUE);
        g.set_slot(a, T_EMBED);
        a.op(op::RETURNVOID);
    });
    g.method("t_input", 1, |g, a| {
        // r1 text, r2 bytes, r3 i, r4 b
        g.new0(a, "flash.utils", "ByteArray");
        a.set_local(2);
        a.get_local(2);
        a.get_local(1);
        g.callv(a, "writeUTFBytes", 1);
        g.i(a, 0);
        a.set_local(3);
        let lp = a.new_label();
        let done = a.new_label();
        a.place(lp, true);
        a.get_local(3);
        a.get_local(2);
        g.get(a, "length");
        a.branch(op::IFGE, done);
        a.get_local(2);
        a.get_local(3);
        a.get_prop_late(late);
        a.op(op::CONVERT_I);
        a.set_local(4);
        let key = a.new_label();
        let next = a.new_label();
        a.get_local(4);
        g.i(a, 3);
        a.branch(op::IFNE, key);
        a.op(op::PUSHTRUE);
        g.set_slot(a, T_INTR);
        a.branch(op::JUMP, next);
        a.place(key, false);
        g.slot(a, T_KEYS);
        a.get_local(4);
        g.callv(a, "push", 1);
        a.place(next, false);
        a.get_local(3);
        a.op(op::INCREMENT_I);
        a.set_local(3);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        a.op(op::RETURNVOID);
    });

    g.method("t_keyup", 1, |g, a| {
        let no = a.new_label();
        a.get_local(1);
        g.get(a, "keyCode");
        a.op(op::CONVERT_I);
        g.i(a, 17);
        a.branch(op::IFNE, no);
        a.op(op::PUSHFALSE);
        g.set_slot(a, T_CTRL);
        a.place(no, false);
        a.op(op::RETURNVOID);
    });

    // Terminal, fibers and listeners; called from boot.
    g.method("t_setup", 0, |g, a| {
        // r1 main, r2 stage, r3 tf, r4 fmt, r5 base, r6 count, r7 k
        let ui = a.new_label();
        let noui = a.new_label();
        a.op(op::PUSHFALSE);
        g.set_slot(a, T_EMBED);
        a.op(op::PUSHNULL);
        g.set_slot(a, T_TOKEN);
        g.slot(a, SLOT_MAIN);
        a.set_local(1);
        a.get_local(1);
        g.get(a, "stage");
        a.set_local(2);
        // no stage: loaded by another movie, which drives us (t_embed)
        a.get_local(2);
        a.branch(op::IFTRUE, ui);
        a.branch(op::JUMP, noui);
        a.place(ui, false);
        // the root movie: Flash OS's system calls, if this player has them
        let nofos = a.new_label();
        g.lex(a, "flash.external", "ExternalInterface");
        g.get(a, "available");
        a.branch(op::IFFALSE, nofos);
        g.lex(a, "flash.external", "ExternalInterface");
        g.s(a, "fos.hello");
        g.callp(a, "call", 1);
        a.set_local(8);
        a.get_local(8);
        a.branch(op::IFFALSE, nofos);
        a.get_local(8);
        g.get(a, "token");
        a.branch(op::IFFALSE, nofos);
        a.get_local(8);
        g.get(a, "token");
        g.set_slot(a, T_TOKEN);
        a.place(nofos, false);
        a.get_local(2);
        g.s(a, "noScale");
        g.set(a, "scaleMode");
        a.get_local(2);
        g.s(a, "TL");
        g.set(a, "align");
        g.new0(a, "flash.text", "TextField");
        a.set_local(3);
        for (p, v) in [("x", 0), ("y", 0), ("width", STAGE_W), ("height", STAGE_H)] {
            a.get_local(3);
            g.i(a, v);
            g.set(a, p);
        }
        for p in ["multiline", "wordWrap"] {
            a.get_local(3);
            a.op(op::PUSHTRUE);
            g.set(a, p);
        }
        a.get_local(3);
        a.op(op::PUSHFALSE);
        g.set(a, "selectable");
        a.get_local(3);
        a.op(op::PUSHTRUE);
        g.set(a, "background");
        a.get_local(3);
        g.i(a, 0x101418);
        g.set(a, "backgroundColor");
        g.lex(a, "flash.text", "TextFormat");
        g.s(a, "_typewriter");
        g.i(a, 13);
        g.i(a, 0xD8DEE9);
        a.construct(3);
        a.set_local(4);
        a.get_local(3);
        a.get_local(4);
        g.set(a, "defaultTextFormat");
        a.get_local(3);
        g.s(a, CURSOR);
        g.set(a, "text");
        a.get_local(1);
        a.get_local(3);
        g.callv(a, "addChild", 1);
        a.get_local(3);
        g.set_slot(a, T_TERM);
        a.place(noui, false);
        // state
        g.s(a, "");
        g.set_slot(a, T_OUT);
        a.op(op::PUSHFALSE);
        g.set_slot(a, T_HALT);
        a.new_array(0);
        g.set_slot(a, T_KEYS);
        a.op(op::PUSHFALSE);
        g.set_slot(a, T_INTR);
        g.i(a, -1);
        g.set_slot(a, T_WAKE);
        a.op(op::PUSHFALSE);
        g.set_slot(a, T_WAITING);
        g.lex(a, "", "RegExp");
        g.s(a, "\u{1b}\\[[0-9;?]*[A-Za-z]|\u{1b}\\][^\u{7}\u{1b}]*(\u{7}|\u{1b}\\\\)|\u{1b}[()][A-Za-z0-9]|\u{1b}[78=>]|\r|\u{7}");
        g.s(a, "g");
        a.construct(2);
        g.set_slot(a, T_ANSI);
        // fiber buffers
        g.recv(a);
        let f = g.export("fiber_buf_size");
        g.callp(a, &f, 0);
        a.op(op::CONVERT_I);
        g.set_slot(a, T_BUFSIZE);
        g.recv(a);
        let f = g.export("fiber_bufs");
        g.callp(a, &f, 0);
        a.op(op::CONVERT_I);
        a.set_local(5);
        g.recv(a);
        let f = g.export("fiber_count");
        g.callp(a, &f, 0);
        a.op(op::CONVERT_I);
        a.set_local(6);
        a.new_array(0);
        g.set_slot(a, T_FREE);
        a.get_local(6);
        a.op(op::DECREMENT_I);
        a.set_local(7);
        let lp = a.new_label();
        let done = a.new_label();
        a.place(lp, true);
        a.get_local(7);
        g.i(a, 0);
        a.branch(op::IFLT, done);
        g.slot(a, T_FREE);
        a.get_local(5);
        a.get_local(7);
        g.slot(a, T_BUFSIZE);
        a.op(op::MULTIPLY_I);
        a.op(op::ADD_I);
        g.callv(a, "push", 1);
        a.get_local(7);
        a.op(op::DECREMENT_I);
        a.set_local(7);
        a.branch(op::JUMP, lp);
        a.place(done, false);
        g.s(a, "id");
        g.i(a, -1);
        g.s(a, "buf");
        g.slot(a, T_FREE);
        g.callp(a, "pop", 0);
        g.s(a, "rewind");
        a.op(op::PUSHFALSE);
        g.s(a, "sp");
        g.i(a, 0);
        g.s(a, "resume");
        g.i(a, 0);
        a.new_object(5);
        a.new_array(1);
        g.set_slot(a, T_FIBERS);
        a.op(op::PUSHFALSE);
        g.set_slot(a, T_CTRL);
        let embedded = a.new_label();
        a.get_local(2);
        a.branch(op::IFFALSE, embedded);
        a.get_local(2);
        g.listen(a, "keyDown", "t_key");
        a.get_local(2);
        g.listen(a, "keyUp", "t_keyup");
        a.get_local(1);
        g.listen(a, "enterFrame", "t_frame");
        a.place(embedded, false);
        a.op(op::RETURNVOID);
    });
}
