//! Parsed view of a core wasm module, just what the translator needs.

use wasmparser::{
    CompositeInnerType, ConstExpr, DataKind, ElementItems, ElementKind, ExternalKind, FunctionBody,
    Operator, Parser, Payload, TypeRef, ValType,
};

#[derive(Clone, Debug)]
pub struct Sig {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

pub struct Import {
    pub module: String,
    pub name: String,
    pub ty: u32,
}

pub enum GlobalInit {
    I32(i32),
    F32(f32),
    F64(f64),
    GetGlobal(u32),
}

pub struct Global {
    pub ty: ValType,
    pub init: GlobalInit,
}

pub struct Module<'a> {
    pub types: Vec<Sig>,
    pub imports: Vec<Import>,
    pub funcs: Vec<u32>, // type index of each defined function
    pub bodies: Vec<FunctionBody<'a>>,
    pub globals: Vec<Global>,
    pub exports: Vec<(String, u32)>, // function exports only
    pub memory_pages: u32,
    pub table_size: u32,
    pub data: Vec<(u32, &'a [u8])>,
    pub elems: Vec<(u32, Vec<u32>)>,
    pub start: Option<u32>,
}

fn const_i32(e: &ConstExpr) -> i32 {
    let mut r = e.get_operators_reader();
    match r.read().unwrap() {
        Operator::I32Const { value } => value,
        other => panic!("unsupported const expr {other:?}"),
    }
}

impl<'a> Module<'a> {
    pub fn num_imports(&self) -> u32 {
        self.imports.len() as u32
    }
    pub fn func_sig(&self, f: u32) -> &Sig {
        let n = self.num_imports();
        let ty = if f < n { self.imports[f as usize].ty } else { self.funcs[(f - n) as usize] };
        &self.types[ty as usize]
    }

    pub fn parse(bytes: &'a [u8]) -> Module<'a> {
        let mut m = Module {
            types: vec![],
            imports: vec![],
            funcs: vec![],
            bodies: vec![],
            globals: vec![],
            exports: vec![],
            memory_pages: 0,
            table_size: 0,
            data: vec![],
            elems: vec![],
            start: None,
        };
        for payload in Parser::new(0).parse_all(bytes) {
            match payload.unwrap() {
                Payload::TypeSection(r) => {
                    for g in r {
                        for st in g.unwrap().into_types() {
                            match &st.composite_type.inner {
                                CompositeInnerType::Func(f) => m.types.push(Sig {
                                    params: f.params().to_vec(),
                                    results: f.results().to_vec(),
                                }),
                                _ => panic!("non-func type"),
                            }
                        }
                    }
                }
                Payload::ImportSection(r) => {
                    for group in r {
                        for imp in group.unwrap().into_iter() {
                            let imp = imp.unwrap().1;
                            match imp.ty {
                                TypeRef::Func(t) | TypeRef::FuncExact(t) => m.imports.push(Import {
                                    module: imp.module.to_owned(),
                                    name: imp.name.to_owned(),
                                    ty: t,
                                }),
                                TypeRef::Memory(mt) => m.memory_pages = mt.initial as u32,
                                TypeRef::Table(t) => m.table_size = t.initial as u32,
                                other => panic!("unsupported import {}.{} {other:?}", imp.module, imp.name),
                            }
                        }
                    }
                }
                Payload::FunctionSection(r) => {
                    for t in r {
                        m.funcs.push(t.unwrap());
                    }
                }
                Payload::TableSection(r) => {
                    for t in r {
                        m.table_size = t.unwrap().ty.initial as u32;
                    }
                }
                Payload::MemorySection(r) => {
                    for mem in r {
                        m.memory_pages = mem.unwrap().initial as u32;
                    }
                }
                Payload::GlobalSection(r) => {
                    for g in r {
                        let g = g.unwrap();
                        let mut rd = g.init_expr.get_operators_reader();
                        let init = match rd.read().unwrap() {
                            Operator::I32Const { value } => GlobalInit::I32(value),
                            Operator::F32Const { value } => GlobalInit::F32(f32::from_bits(value.bits())),
                            Operator::F64Const { value } => GlobalInit::F64(f64::from_bits(value.bits())),
                            Operator::GlobalGet { global_index } => GlobalInit::GetGlobal(global_index),
                            Operator::I64Const { .. } => panic!("i64 global left after lowering"),
                            other => panic!("unsupported global init {other:?}"),
                        };
                        m.globals.push(Global { ty: g.ty.content_type, init });
                    }
                }
                Payload::ExportSection(r) => {
                    for e in r {
                        let e = e.unwrap();
                        if e.kind == ExternalKind::Func {
                            m.exports.push((e.name.to_owned(), e.index));
                        }
                    }
                }
                Payload::StartSection { func, .. } => m.start = Some(func),
                Payload::ElementSection(r) => {
                    for el in r {
                        let el = el.unwrap();
                        let ElementKind::Active { offset_expr, .. } = el.kind else { continue };
                        let off = const_i32(&offset_expr) as u32;
                        let mut idxs = vec![];
                        match el.items {
                            ElementItems::Functions(fs) => {
                                for f in fs {
                                    idxs.push(f.unwrap());
                                }
                            }
                            ElementItems::Expressions(_, es) => {
                                for e in es {
                                    let e = e.unwrap();
                                    let mut rd = e.get_operators_reader();
                                    match rd.read().unwrap() {
                                        Operator::RefFunc { function_index } => idxs.push(function_index),
                                        _ => idxs.push(u32::MAX),
                                    }
                                }
                            }
                        }
                        m.elems.push((off, idxs));
                    }
                }
                Payload::DataSection(r) => {
                    for d in r {
                        let d = d.unwrap();
                        if let DataKind::Active { offset_expr, .. } = d.kind {
                            m.data.push((const_i32(&offset_expr) as u32, d.data));
                        }
                    }
                }
                Payload::CodeSectionEntry(body) => m.bodies.push(body),
                _ => {}
            }
        }
        m
    }
}
