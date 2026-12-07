mod abc;
mod compile;
mod glue;
mod glue_term;
mod glue_uk;
mod module;
mod swf;

use std::collections::HashMap;

use abc::{op, Abc, Asm, Class, Trait, TraitKind};
use compile::{compile_function, fname, Ctx, SLOT_GLOBAL0, SLOT_MEM, SLOT_TABLE};
use glue::*;
use module::{GlobalInit, Module};

const WELCOME: &str = r#"<!doctype html><html><head><title>tinybrowser</title><style>
body{font-family:sans-serif;margin:40px;color:#222;background:#fff}
h1{font-size:28px;margin:0 0 8px} p{line-height:1.5} .k{background:#eee;padding:2px 6px;border-radius:3px}
.box{border:1px solid #ccc;border-radius:6px;padding:12px 16px;background:#f7f7fb}
</style></head><body>
<h1>tinybrowser for Flash</h1>
<p>The tinybrowser engine (HTML parser, Stylo CSS, Taffy layout, tiny-skia paint), compiled from Rust to WebAssembly and then to AVM2 bytecode, running inside Ruffle.</p>
<div class="box"><p>Type a URL in the bar above and press <span class="k">Enter</span>. JavaScript is off. Each page takes a few seconds to load and paint.</p></div>
</body></html>"#;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let input = std::fs::read(&args[1]).expect("read wasm");
    let out_path = &args[2];
    let compress = !args.iter().any(|a| a == "--no-compress");
    let loose_f32 = args.iter().any(|a| a == "--loose-f32");
    let flag = |name: &str| args.iter().position(|a| a == name).map(|i| args[i + 1].clone());
    let unkernel = flag("--host").as_deref() == Some("unkernel");
    let term = flag("--host").as_deref() == Some("term");
    let initrd = flag("--initrd").map(|p| std::fs::read(p).expect("read initrd")).unwrap_or_default();
    let uk = glue_uk::UkConfig {
        reserve_pages: flag("--reserve-pages").map(|v| v.parse().unwrap()).unwrap_or(128),
        total_pages: flag("--ram-mib").map(|v| v.parse::<i32>().unwrap() * 16).unwrap_or(96 * 16)
            + flag("--reserve-pages").map(|v| v.parse().unwrap()).unwrap_or(128),
        cmdline: flag("--cmdline").unwrap_or_else(|| "console=hvc0 rdinit=/init".into()),
        irq_addr: flag("--uk-irq-addr").map(|v| v.parse().unwrap()).unwrap_or(-1),
    };
    let m = Module::parse(&input);
    eprintln!(
        "wasm: {} types, {} imports, {} functions, {} globals, {} pages, {} data segs, table {}",
        m.types.len(),
        m.imports.len(),
        m.funcs.len(),
        m.globals.len(),
        m.memory_pages,
        m.data.len(),
        m.table_size
    );

    let mut abc = Abc::default();
    let mut ctraits: Vec<Trait> = vec![];

    // Class slots.
    let slot_names = [
        (SLOT_MEM, "s_mem"),
        (SLOT_TABLE, "s_table"),
        (SLOT_TMP, "s_tmp"),
        (SLOT_PENDING, "s_pending"),
        (SLOT_MAIN, "s_main"),
        (SLOT_URLTF, "s_urltf"),
        (SLOT_STATUSTF, "s_statustf"),
        (SLOT_BD, "s_bd"),
        (SLOT_RECT, "s_rect"),
        (SLOT_TAB, "s_tab"),
        (SLOT_TEXT, "s_text"),
        (SLOT_TEXT + 1, "s_tempret"),
        (SLOT_BITMAP, "s_bitmap"),
        (SLOT_SPRITE, "s_sprite"),
        (SLOT_SCROLL, "s_scroll"),
        (SLOT_FILLBUF, "s_fillbuf"),
        (SLOT_FILLVAL, "s_fillval"),
    ];
    for (id, name) in slot_names {
        let n = abc.pool.pub_name(name);
        ctraits.push(Trait { name: n, kind: TraitKind::Slot { slot_id: id } });
    }
    if term {
        for &(id, name) in glue_term::TERM_SLOTS {
            let n = abc.pool.pub_name(name);
            ctraits.push(Trait { name: n, kind: TraitKind::Slot { slot_id: id } });
        }
    }
    if unkernel {
        for &(id, name) in glue_uk::UK_SLOTS {
            let n = abc.pool.pub_name(name);
            ctraits.push(Trait { name: n, kind: TraitKind::Slot { slot_id: id } });
        }
    }
    for (i, _) in m.globals.iter().enumerate() {
        let n = abc.pool.pub_name(&format!("g{i}"));
        ctraits.push(Trait { name: n, kind: TraitKind::Slot { slot_id: SLOT_GLOBAL0 + i as u32 } });
    }

    // Adobe's verifier rejects slot ids above the number of slots, so fill
    // every unused id below the highest one with a placeholder slot.
    {
        let used: std::collections::HashSet<u32> = ctraits
            .iter()
            .filter_map(|t| match t.kind {
                TraitKind::Slot { slot_id } => Some(slot_id),
                _ => None,
            })
            .collect();
        let max = used.iter().copied().max().unwrap_or(0).max(glue_uk::S_SWITCHES).max(SLOT_FILLVAL).max(if term { glue_term::T_MAX } else { 0 });
        for id in 1..=max {
            if !used.contains(&id) {
                let n = abc.pool.pub_name(&format!("pad{id}"));
                ctraits.push(Trait { name: n, kind: TraitKind::Slot { slot_id: id } });
            }
        }
    }

    // wasm functions.
    let nimp = m.num_imports();
    {
        let mut cx = Ctx { m: &m, pool: &mut abc.pool, loose_f32, fuse: !args.iter().any(|a| a == "--no-fuse") };
        let mut bodies = vec![];
        for (k, _) in m.funcs.iter().enumerate() {
            let fi = nimp + k as u32;
            let asm = compile_function(&mut cx, fi, k);
            bodies.push((fi, asm));
            if k % 2000 == 0 {
                eprintln!("  compiled {k}/{}", m.funcs.len());
            }
        }
        for (fi, asm) in bodies {
            let params = m.func_sig(fi).params.len() as u32;
            let meth = abc.method(&fname(fi), params);
            abc.body(meth, asm);
            let n = abc.pool.pub_name(&fname(fi));
            ctraits.push(Trait { name: n, kind: TraitKind::Method { method: meth } });
        }
    }

    let exports: HashMap<String, u32> = m.exports.iter().cloned().collect();
    let browser = exports.contains_key("tbf_tab_new");
    {
        let mut g = G { abc: &mut abc, ctraits: &mut ctraits, exports: exports.clone() };
        numeric_helpers(&mut g);
        for (i, imp) in m.imports.iter().enumerate() {
            let sig = &m.types[imp.ty as usize];
            let (np, hr) = (sig.params.len() as u32, !sig.results.is_empty());
            if unkernel && glue_uk::import_shim(&mut g, &fname(i as u32), &imp.module, &imp.name, np, hr, &uk) {
                continue;
            }
            if term && glue_term::import_shim(&mut g, &fname(i as u32), &imp.module, &imp.name, np) {
                continue;
            }
            import_shim(&mut g, i as u32, &imp.module, &imp.name, np, hr);
        }
        if unkernel {
            glue_uk::host(&mut g, &uk);
        }
        if term {
            glue_term::host(&mut g);
        }
        if browser {
            fetch_handlers(&mut g);
            browser_ui(&mut g);
        }
        if browser {
            engine_start(&mut g);
        }
        boot(&mut g, &m, browser, if unkernel { Some(uk.total_pages) } else { None }, term);
    }

    // Data blobs.
    let mut data_blob = vec![];
    let mut elem_blob = vec![];
    for (_, bytes) in &m.data {
        data_blob.extend_from_slice(bytes);
    }
    for (_, idxs) in &m.elems {
        for &i in idxs {
            elem_blob.extend_from_slice(&(i as i32).to_be_bytes());
        }
    }
    if data_blob.is_empty() {
        data_blob.push(0);
    }
    if elem_blob.is_empty() {
        elem_blob.push(0);
    }

    // Classes: W (0), Main (1), DataBlob (2), ElemBlob (3).
    let ctor = |abc: &mut Abc, name: &str, extra: Option<&dyn Fn(&mut Abc, &mut Asm)>| {
        let mm = abc.method(name, 0);
        let mut a = Asm::new(0);
        a.get_local(0);
        a.construct_super(0);
        if let Some(f) = extra {
            f(abc, &mut a);
        }
        a.op(op::RETURNVOID);
        abc.body(mm, a);
        mm
    };
    let w_iinit = ctor(&mut abc, "W", None);
    let main_iinit = ctor(
        &mut abc,
        "Main",
        Some(&|abc: &mut Abc, a: &mut Asm| {
            // this.w = new W(); this.w.boot(this) (w: for a movie that loads this one)
            let w = abc.pool.pub_name("W");
            let wslot = abc.pool.pub_name("w");
            let boot = abc.pool.pub_name("boot");
            a.get_lex(w);
            a.construct(0);
            a.op(op::DUP);
            a.get_local(0);
            a.op(op::SWAP);
            a.set_prop(wslot);
            a.get_local(0);
            a.call_prop_void(boot, 1);
        }),
    );
    let data_iinit = ctor(&mut abc, "DataBlob", None);
    let elem_iinit = ctor(&mut abc, "ElemBlob", None);
    let obj = abc.pool.pub_name("Object");
    let sprite = abc.pool.qname("flash.display", "Sprite");
    let bytearray = abc.pool.qname("flash.utils", "ByteArray");
    let initrd_iinit = ctor(&mut abc, "InitrdBlob", None);
    let names = ["W", "Main", "DataBlob", "ElemBlob", "InitrdBlob"];
    let supers = [obj, sprite, bytearray, bytearray, bytearray];
    let iinits = [w_iinit, main_iinit, data_iinit, elem_iinit, initrd_iinit];
    let mut ctraits_opt = Some(ctraits);
    for k in 0..5 {
        let name = abc.pool.pub_name(names[k]);
        let cinit = {
            let mm = abc.method("cinit", 0);
            let mut a = Asm::new(0);
            a.op(op::RETURNVOID);
            abc.body(mm, a);
            mm
        };
        abc.classes.push(Class {
            name,
            super_name: supers[k],
            sealed: false,
            iinit: iinits[k],
            itraits: if k == 0 { ctraits_opt.take().unwrap() } else { vec![] },
            cinit,
            ctraits: vec![],
        });
    }
    // Script init.
    let sinit = abc.method("script", 0);
    let mut a = Asm::new(0);
    a.get_local(0);
    a.op(op::PUSHSCOPE);
    for k in 0..5 {
        // Adobe's verifier requires the base class object to be the
        // innermost scope at newclass (as ASC emits it).
        a.get_local(0);
        a.get_lex(supers[k]);
        a.op(op::DUP);
        a.op(op::PUSHSCOPE);
        a.new_class(k as u32);
        a.op(op::POPSCOPE);
        let n = abc.pool.pub_name(names[k]);
        a.init_prop(n);
    }
    a.op(op::RETURNVOID);
    abc.body(sinit, a);
    abc.script_init = sinit;
    for k in 0..5 {
        let n = abc.pool.pub_name(names[k]);
        abc.script_traits.push(Trait { name: n, kind: TraitKind::Class { slot_id: k as u32 + 1, class: k as u32 } });
    }

    let abc_bytes = abc.write();
    eprintln!("abc: {} bytes, {} methods", abc_bytes.len(), abc.methods.len());
    let swf = swf::Swf {
        width: STAGE_W as u32,
        height: STAGE_H as u32,
        fps: 30,
        abc: abc_bytes,
        binaries: vec![(1, data_blob), (2, elem_blob), (3, if initrd.is_empty() { vec![0] } else { initrd })],
        symbols: vec![(1, "DataBlob".into()), (2, "ElemBlob".into()), (3, "InitrdBlob".into()), (0, "Main".into())],
    };
    let bytes = swf.write(compress);
    std::fs::write(out_path, &bytes).unwrap();
    eprintln!("swf: {} bytes -> {out_path}", bytes.len());
}

fn engine_start(g: &mut G) {
    g.method("engine_start", 0, |g, a| {
            g.s(a, "[boot] engine_start");
            g.trace(a);
            g.recv(a);
            g.i(a, 0);
            let init = g.export("tbf_init");
            g.callv(a, &init, 1);
            // tab = tbf_tab_new(url, html)
            g.s(a, "https://tinybrowser.invalid/");
            g.write_str(a, 6, 7);
            g.s(a, WELCOME);
            g.write_str(a, 8, 9);
            g.recv(a);
            a.get_local(6);
            a.get_local(7);
            a.get_local(8);
            a.get_local(9);
            let tn = g.export("tbf_tab_new");
            g.callp(a, &tn, 4);
            g.set_slot(a, SLOT_TAB);
            g.s(a, "[boot] tab created");
            g.trace(a);
            // ?url= flashvar
            g.slot(a, SLOT_MAIN);
            g.get(a, "loaderInfo");
            g.get(a, "parameters");
            g.get(a, "url");
            a.set_local(10);
            let nourl = a.new_label();
            a.get_local(10);
            a.branch(op::IFFALSE, nourl);
            g.slot(a, SLOT_URLTF);
            a.get_local(10);
            g.set(a, "text");
            a.get_local(10);
            g.write_str(a, 6, 7);
            g.recv(a);
            g.slot(a, SLOT_TAB);
            a.get_local(6);
            a.get_local(7);
            let nav = g.export("tbf_navigate");
            g.callv(a, &nav, 3);
            a.place(nourl, false);
        a.op(op::RETURNVOID);
    });
}

fn boot(g: &mut G, m: &Module, browser: bool, uk_pages: Option<i32>, term: bool) {
    let pages = uk_pages.unwrap_or(m.memory_pages.max(1) as i32);
    let data: Vec<(u32, usize)> = m.data.iter().map(|(o, b)| (*o, b.len())).collect();
    let elems: Vec<(u32, usize)> = m.elems.iter().map(|(o, v)| (*o, v.len())).collect();
    g.method("boot", 1, |g, a| {
        a.get_local(1);
        g.set_slot(a, SLOT_MAIN);
        // memory
        g.new0(a, "flash.utils", "ByteArray");
        a.set_local(2);
        a.get_local(2);
        g.s(a, "littleEndian");
        g.set(a, "endian");
        a.get_local(2);
        g.i(a, pages * 65536);
        g.set(a, "length");
        a.get_local(2);
        g.set_slot(a, SLOT_MEM);
        g.lex(a, "flash.system", "ApplicationDomain");
        g.get(a, "currentDomain");
        a.get_local(2);
        g.set(a, "domainMemory");
        g.new0(a, "flash.utils", "ByteArray");
        g.set_slot(a, SLOT_TMP);
        g.new0(a, "flash.utils", "Dictionary");
        g.set_slot(a, SLOT_PENDING);
        // data segments
        g.lex(a, "", "DataBlob");
        a.construct(0);
        a.set_local(3);
        let mut off = 0usize;
        for &(dest, len) in &data {
            if len == 0 {
                continue;
            }
            a.get_local(2);
            g.i(a, dest as i32);
            g.set(a, "position");
            a.get_local(2);
            a.get_local(3);
            g.i(a, off as i32);
            g.i(a, len as i32);
            g.callv(a, "writeBytes", 3);
            off += len;
        }
        // table
        a.new_array(0);
        g.set_slot(a, SLOT_TABLE);
        g.lex(a, "", "ElemBlob");
        a.construct(0);
        a.set_local(3);
        let late = g.abc.pool.pub_late();
        for &(base, n) in &elems {
            g.i(a, 0);
            a.set_local(4);
            let lp = a.new_label();
            let done = a.new_label();
            let next = a.new_label();
            a.place(lp, true);
            a.get_local(4);
            g.i(a, n as i32);
            a.branch(op::IFGE, done);
            a.get_local(3);
            g.callp(a, "readInt", 0);
            a.set_local(5);
            a.get_local(5);
            g.i(a, 0);
            a.branch(op::IFLT, next);
            g.slot(a, SLOT_TABLE);
            a.get_local(4);
            g.i(a, base as i32);
            a.op(op::ADD_I);
            a.get_local(0);
            g.s(a, "f");
            a.get_local(5);
            a.op(op::ADD);
            a.get_prop_late(late);
            a.set_prop_late(late);
            a.place(next, false);
            a.get_local(4);
            a.op(op::INCREMENT_I);
            a.set_local(4);
            a.branch(op::JUMP, lp);
            a.place(done, false);
        }
        // globals
        for (i, gl) in m.globals.iter().enumerate() {
            match gl.init {
                GlobalInit::I32(v) => g.i(a, v),
                GlobalInit::F32(v) => g.d(a, v as f64),
                GlobalInit::F64(v) => g.d(a, v),
                GlobalInit::GetGlobal(j) => g.slot(a, SLOT_GLOBAL0 + j),
            }
            g.set_slot(a, SLOT_GLOBAL0 + i as u32);
        }
        g.i(a, 0);
        g.set_slot(a, SLOT_TEXT + 1);
        if let Some(s) = m.start {
            g.recv(a);
            g.callv(a, &fname(s), 0);
        }
        if uk_pages.is_some() {
            g.recv(a);
            g.callv(a, "uk_setup", 0);
            a.op(op::RETURNVOID);
            return;
        }
        if term {
            g.recv(a);
            g.callv(a, "t_setup", 0);
            a.op(op::RETURNVOID);
            return;
        }
        for e in ["_initialize", "_start"] {
            if g.has_export(e) {
                g.recv(a);
                let n = g.export(e);
                g.callv(a, &n, 0);
            }
        }
        if browser {
            // Draw the UI first; h_frame starts the engine a few frames later
            // so the player is not blank while it boots.
            g.i(a, -1);
            g.set_slot(a, SLOT_TAB);
            g.i(a, 0);
            g.set_slot(a, SLOT_TEXT);
            g.recv(a);
            g.callv(a, "ui_setup", 0);
        } else {
            g.s(a, "[wasm2swf] program finished");
            g.trace(a);
        }
        a.op(op::RETURNVOID);
    });
}
