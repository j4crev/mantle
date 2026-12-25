use std::collections::HashMap;

use crate::ast::*;
use crate::intern::{Interner, SymbolId};
use crate::sema::{AssignTarget, CheckedProgram, ExprResolution, FnEffects, Ty};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

#[derive(Debug, Clone)]
pub struct MirStruct {
    pub name: String,
    pub packed: bool,
    pub fields: Vec<Ty>,
}

#[derive(Debug, Clone)]
pub struct MirEnum {
    pub name: String,
    pub backing_ty: Ty,
}

#[derive(Debug, Clone)]
pub struct MirProgram {
    pub structs: Vec<MirStruct>,
    pub enums: Vec<MirEnum>,
    pub rodata: Vec<Vec<u8>>,
    pub functions: Vec<MirFunction>,
    pub entry_fn: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MirFunction {
    pub name: String,
    pub params: Vec<(LocalId, Ty)>,
    pub ret_ty: Ty,
    pub meta: FnEffects,
    pub locals: Vec<MirLocal>,
    pub blocks: Vec<BasicBlock>,
}

#[derive(Debug, Clone)]
pub struct MirLocal {
    pub id: LocalId,
    pub ty: Ty,
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: BlockId,
    pub stmts: Vec<MirStmt>,
    pub term: Terminator,
}

#[derive(Debug, Clone)]
pub enum Operand {
    Local(LocalId, Ty),
    IntConst(u128, Ty),
    BoolConst(bool),
    StrConst { id: usize, len: usize },
}

impl Operand {
    pub fn ty(&self) -> Ty {
        match self {
            Operand::Local(_, t) | Operand::IntConst(_, t) => t.clone(),
            Operand::BoolConst(_) => Ty::Bool,
            Operand::StrConst { .. } => Ty::Slice {
                mutable: false,
                elem: Box::new(Ty::U8),
            },
        }
    }
}

#[derive(Debug, Clone)]
pub enum Rvalue {
    Use(Operand),
    Unary {
        op: UnaryOp,
        operand: Operand,
        ty: Ty,
    },
    Binary {
        op: BinaryOp,
        lhs: Operand,
        rhs: Operand,
        ty: Ty,
    },
    Cast {
        operand: Operand,
        from: Ty,
        to: Ty,
    },
    MmioRead {
        addr: u64,
        width: RegWidth,
    },
    MmioBitfieldRead {
        addr: u64,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
    },
    SliceLen(Operand),
    SliceIndex {
        slice: Operand,
        index: Operand,
        elem_ty: Ty,
    },
    StructFieldRead {
        base: LocalId,
        struct_idx: usize,
        field_idx: usize,
        field_ty: Ty,
    },
    ArrayIndexRead {
        base: LocalId,
        elem_ty: Ty,
        len: u64,
        index: Operand,
    },
    Call {
        callee: String,
        args: Vec<Operand>,
        ret_ty: Ty,
    },
}

#[derive(Debug, Clone)]
pub enum MirStmt {
    Assign(LocalId, Rvalue),
    StructFieldAssign {
        dst: LocalId,
        struct_idx: usize,
        field_idx: usize,
        field_ty: Ty,
        value: Operand,
    },
    ArrayIndexAssign {
        dst: LocalId,
        elem_ty: Ty,
        len: u64,
        index: Operand,
        value: Operand,
    },
    MmioWrite {
        addr: u64,
        width: RegWidth,
        value: Operand,
    },
    MmioBitfieldWriteRw {
        addr: u64,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
        value: Operand,
    },
    MmioBitfieldWriteW1c {
        addr: u64,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
        value: Operand,
    },
    Asm {
        template: String,
        noreturn: bool,
    },
    CallVoid {
        callee: String,
        args: Vec<Operand>,
    },
}

#[derive(Debug, Clone)]
pub enum Terminator {
    Goto(BlockId),
    Branch {
        cond: Operand,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    Return(Option<Operand>),
    Unreachable,
}

pub fn lower(ast: &Ast, checked: &CheckedProgram, interner: &Interner) -> MirProgram {
    let mut rodata = Vec::new();
    let mut functions = Vec::new();

    for (item_idx, item) in ast.items.iter().enumerate() {
        if let Item::Fn(f) = item {
            let fn_id = checked.item_fn_ids[&item_idx];
            let sig = &checked.fn_sigs[fn_id];
            let builder = FnBuilder::new(ast, checked, interner, &mut rodata, f, sig);
            let func = builder.build();
            functions.push(func);
        }
    }

    let mut seen_struct_names: HashMap<String, usize> = HashMap::new();
    let structs: Vec<MirStruct> = checked
        .structs
        .iter()
        .map(|s| {
            let base = interner.resolve(s.name).to_owned();
            let count = seen_struct_names.entry(base.clone()).or_insert(0);
            let unique_name = if *count == 0 {
                base
            } else {
                format!("{base}_{count}")
            };
            *count += 1;
            MirStruct {
                name: unique_name,
                packed: s.packed,
                fields: s.fields.iter().map(|(_, t)| t.clone()).collect(),
            }
        })
        .collect();
    let enums: Vec<MirEnum> = checked
        .enums
        .iter()
        .map(|e| MirEnum {
            name: interner.resolve(e.name).to_owned(),
            backing_ty: e.backing_ty.clone(),
        })
        .collect();

    let entry_fn = checked
        .entry_fn
        .map(|fid| checked.fn_sigs[fid].link_name.clone());
    MirProgram {
        structs,
        enums,
        rodata,
        functions,
        entry_fn,
    }
}

struct LoopCtx {
    break_bb: BlockId,
    continue_bb: BlockId,
}

struct FnBuilder<'a> {
    ast: &'a Ast,
    checked: &'a CheckedProgram,
    interner: &'a Interner,
    rodata: &'a mut Vec<Vec<u8>>,
    decl: &'a FnDecl,
    name: String,
    ret_ty: Ty,
    meta: FnEffects,
    params: Vec<(LocalId, Ty)>,
    locals: Vec<MirLocal>,
    blocks: Vec<BasicBlock>,
    cur_bb: BlockId,
    cur_terminated: bool,
    scopes: Vec<HashMap<SymbolId, (LocalId, Ty)>>,
    loops: Vec<LoopCtx>,
}

impl<'a> FnBuilder<'a> {
    fn new(
        ast: &'a Ast,
        checked: &'a CheckedProgram,
        interner: &'a Interner,
        rodata: &'a mut Vec<Vec<u8>>,
        decl: &'a FnDecl,
        sig: &crate::sema::FnSig,
    ) -> Self {
        let mut builder = Self {
            ast,
            checked,
            interner,
            rodata,
            decl,
            name: sig.link_name.clone(),
            ret_ty: sig.ret_ty.clone(),
            meta: sig.meta.clone(),
            params: Vec::new(),
            locals: Vec::new(),
            blocks: Vec::new(),
            cur_bb: BlockId(0),
            cur_terminated: false,
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
        };
        let entry = builder.new_block();
        builder.cur_bb = entry;
        for (p_sym, p_ty) in &sig.params {
            let lid = builder.alloc_local(p_ty.clone());
            builder.params.push((lid, p_ty.clone()));
            builder
                .scopes
                .last_mut()
                .unwrap()
                .insert(*p_sym, (lid, p_ty.clone()));
        }
        builder
    }

    fn alloc_local(&mut self, ty: Ty) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(MirLocal { id, ty });
        id
    }

    fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(BasicBlock {
            id,
            stmts: Vec::new(),
            term: Terminator::Unreachable,
        });
        id
    }

    fn switch_to(&mut self, bb: BlockId) {
        self.cur_bb = bb;
        self.cur_terminated = false;
    }

    fn push_stmt(&mut self, stmt: MirStmt) {
        if !self.cur_terminated {
            self.blocks[self.cur_bb.0 as usize].stmts.push(stmt);
        }
    }

    fn terminate(&mut self, term: Terminator) {
        if !self.cur_terminated {
            self.blocks[self.cur_bb.0 as usize].term = term;
            self.cur_terminated = true;
        }
    }

    fn lookup_var(&self, sym: SymbolId) -> (LocalId, Ty) {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(&sym) {
                return v.clone();
            }
        }
        panic!("unresolved variable '{}'", self.interner.resolve(sym))
    }

    fn build(mut self) -> MirFunction {
        self.lower_stmts(&self.decl.body);
        if !self.cur_terminated {
            if self.ret_ty == Ty::Unit {
                self.terminate(Terminator::Return(None));
            } else {
                self.terminate(Terminator::Unreachable);
            }
        }
        MirFunction {
            name: self.name,
            params: self.params,
            ret_ty: self.ret_ty,
            meta: self.meta,
            locals: self.locals,
            blocks: self.blocks,
        }
    }

    fn lower_stmts(&mut self, stmts: &[StmtId]) {
        for &stmt_id in stmts {
            if self.cur_terminated {
                break;
            }
            self.lower_stmt(stmt_id);
        }
    }

    fn lower_stmt(&mut self, stmt_id: StmtId) {
        match &self.ast.stmt(stmt_id).kind {
            StmtKind::Let { name, init, .. } => {
                // In-place aggregate initialization prevents large SSA values / stealth memcpy.
                let init_ty = self.resolved_expr_ty(*init);
                match &self.ast.expr(*init).kind {
                    ExprKind::StructLit { .. }
                    | ExprKind::ArrayLit(_)
                    | ExprKind::ArrayRepeat { .. } => {
                        let lid = self.alloc_local(init_ty.clone());
                        self.lower_aggregate_into(lid, *init);
                        self.scopes
                            .last_mut()
                            .unwrap()
                            .insert(*name, (lid, init_ty));
                    }
                    _ => {
                        let val = self.lower_expr(*init);
                        let ty = val.ty();
                        let lid = self.alloc_local(ty.clone());
                        self.push_stmt(MirStmt::Assign(lid, Rvalue::Use(val)));
                        self.scopes.last_mut().unwrap().insert(*name, (lid, ty));
                    }
                }
            }
            StmtKind::Assign { op, value, .. } => {
                let Some(target) = self.checked.assign_targets.get(&stmt_id).cloned() else {
                    return;
                };
                let rhs = self.lower_expr(*value);
                match target {
                    AssignTarget::Local(sym) => {
                        let (lid, ty) = self.lookup_var(sym);
                        let rv = match op {
                            AssignOp::Assign => Rvalue::Use(rhs),
                            other => {
                                let bin_op = assign_to_bin(*other);
                                Rvalue::Binary {
                                    op: bin_op,
                                    lhs: Operand::Local(lid, ty.clone()),
                                    rhs,
                                    ty,
                                }
                            }
                        };
                        self.push_stmt(MirStmt::Assign(lid, rv));
                    }
                    AssignTarget::StructField {
                        var,
                        struct_idx,
                        field_idx,
                        field_ty,
                    } => {
                        let (lid, _) = self.lookup_var(var);
                        let final_val = if *op == AssignOp::Assign {
                            rhs
                        } else {
                            let cur = self.alloc_local(field_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                cur,
                                Rvalue::StructFieldRead {
                                    base: lid,
                                    struct_idx,
                                    field_idx,
                                    field_ty: field_ty.clone(),
                                },
                            ));
                            let tmp = self.alloc_local(field_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                tmp,
                                Rvalue::Binary {
                                    op: assign_to_bin(*op),
                                    lhs: Operand::Local(cur, field_ty.clone()),
                                    rhs,
                                    ty: field_ty.clone(),
                                },
                            ));
                            Operand::Local(tmp, field_ty.clone())
                        };
                        self.push_stmt(MirStmt::StructFieldAssign {
                            dst: lid,
                            struct_idx,
                            field_idx,
                            field_ty,
                            value: final_val,
                        });
                    }
                    AssignTarget::ArrayIndex {
                        var,
                        index,
                        elem_ty,
                        len,
                    } => {
                        let (lid, _) = self.lookup_var(var);
                        let idx_op = self.lower_expr(index);
                        let final_val = if *op == AssignOp::Assign {
                            rhs
                        } else {
                            let cur = self.alloc_local(elem_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                cur,
                                Rvalue::ArrayIndexRead {
                                    base: lid,
                                    elem_ty: elem_ty.clone(),
                                    len,
                                    index: idx_op.clone(),
                                },
                            ));
                            let tmp = self.alloc_local(elem_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                tmp,
                                Rvalue::Binary {
                                    op: assign_to_bin(*op),
                                    lhs: Operand::Local(cur, elem_ty.clone()),
                                    rhs,
                                    ty: elem_ty.clone(),
                                },
                            ));
                            Operand::Local(tmp, elem_ty.clone())
                        };
                        self.push_stmt(MirStmt::ArrayIndexAssign {
                            dst: lid,
                            elem_ty,
                            len,
                            index: idx_op,
                            value: final_val,
                        });
                    }
                    AssignTarget::MmioReg { addr, width } => {
                        let final_val = if *op == AssignOp::Assign {
                            rhs
                        } else {
                            let reg_ty = Ty::from_reg_width(width);
                            let cur = self.alloc_local(reg_ty.clone());
                            self.push_stmt(MirStmt::Assign(cur, Rvalue::MmioRead { addr, width }));
                            let tmp = self.alloc_local(reg_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                tmp,
                                Rvalue::Binary {
                                    op: assign_to_bin(*op),
                                    lhs: Operand::Local(cur, reg_ty.clone()),
                                    rhs,
                                    ty: reg_ty.clone(),
                                },
                            ));
                            Operand::Local(tmp, reg_ty)
                        };
                        self.push_stmt(MirStmt::MmioWrite {
                            addr,
                            width,
                            value: final_val,
                        });
                    }
                    AssignTarget::MmioBitfield {
                        addr,
                        width,
                        access,
                        lo,
                        hi,
                        is_single_bit,
                    } => match access {
                        MmioAccess::Rw => {
                            self.push_stmt(MirStmt::MmioBitfieldWriteRw {
                                addr,
                                width,
                                lo,
                                hi,
                                is_single_bit,
                                value: rhs,
                            });
                        }
                        MmioAccess::W1c => {
                            self.push_stmt(MirStmt::MmioBitfieldWriteW1c {
                                addr,
                                width,
                                lo,
                                hi,
                                is_single_bit,
                                value: rhs,
                            });
                        }
                        MmioAccess::Ro | MmioAccess::Wo => unreachable!(),
                    },
                }
            }
            StmtKind::Expr(e) => {
                if let ExprKind::Call { args, .. } | ExprKind::NsCall { args, .. } =
                    &self.ast.expr(*e).kind
                {
                    let fn_id = self.checked.call_targets[e];
                    let sig = &self.checked.fn_sigs[fn_id];
                    let lowered_args: Vec<Operand> =
                        args.iter().map(|&a| self.lower_expr(a)).collect();
                    let callee_name = sig.link_name.clone();
                    if sig.ret_ty == Ty::Unit || sig.ret_ty == Ty::Never {
                        self.push_stmt(MirStmt::CallVoid {
                            callee: callee_name,
                            args: lowered_args,
                        });
                        if sig.ret_ty == Ty::Never {
                            self.terminate(Terminator::Unreachable);
                        }
                        return;
                    }
                }
                let _ = self.lower_expr(*e);
            }
            StmtKind::Return(opt) => {
                let val = opt.map(|e| self.lower_expr(e));
                self.terminate(Terminator::Return(val));
            }
            StmtKind::Wait { cond, timeout } => {
                if let Some((limit, on_timeout)) = timeout {
                    let lim_op = self.lower_expr(*limit);
                    let rem_local = self.alloc_local(Ty::U64);
                    self.push_stmt(MirStmt::Assign(rem_local, Rvalue::Use(lim_op)));

                    let hdr_bb = self.new_block();
                    let step_bb = self.new_block();
                    let dec_bb = self.new_block();
                    let timeout_bb = self.new_block();
                    let done_bb = self.new_block();
                    self.terminate(Terminator::Goto(hdr_bb));

                    self.switch_to(hdr_bb);
                    let c = self.lower_expr(*cond);
                    self.terminate(Terminator::Branch {
                        cond: c,
                        then_bb: done_bb,
                        else_bb: step_bb,
                    });

                    self.switch_to(step_bb);
                    let is_zero = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        is_zero,
                        Rvalue::Binary {
                            op: BinaryOp::Eq,
                            lhs: Operand::Local(rem_local, Ty::U64),
                            rhs: Operand::IntConst(0, Ty::U64),
                            ty: Ty::Bool,
                        },
                    ));
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(is_zero, Ty::Bool),
                        then_bb: timeout_bb,
                        else_bb: dec_bb,
                    });

                    self.switch_to(dec_bb);
                    let next_rem = self.alloc_local(Ty::U64);
                    self.push_stmt(MirStmt::Assign(
                        next_rem,
                        Rvalue::Binary {
                            op: BinaryOp::Sub,
                            lhs: Operand::Local(rem_local, Ty::U64),
                            rhs: Operand::IntConst(1, Ty::U64),
                            ty: Ty::U64,
                        },
                    ));
                    self.push_stmt(MirStmt::Assign(
                        rem_local,
                        Rvalue::Use(Operand::Local(next_rem, Ty::U64)),
                    ));
                    self.terminate(Terminator::Goto(hdr_bb));

                    self.switch_to(timeout_bb);
                    self.scopes.push(HashMap::new());
                    self.lower_stmts(on_timeout);
                    self.scopes.pop();
                    if !self.cur_terminated {
                        self.terminate(Terminator::Goto(done_bb));
                    }

                    self.switch_to(done_bb);
                } else {
                    let hdr_bb = self.new_block();
                    let done_bb = self.new_block();
                    self.terminate(Terminator::Goto(hdr_bb));

                    self.switch_to(hdr_bb);
                    let c = self.lower_expr(*cond);
                    self.terminate(Terminator::Branch {
                        cond: c,
                        then_bb: done_bb,
                        else_bb: hdr_bb,
                    });

                    self.switch_to(done_bb);
                }
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                let c = self.lower_expr(*cond);
                let then_bb = self.new_block();
                let else_bb = self.new_block();
                let merge_bb = self.new_block();

                self.terminate(Terminator::Branch {
                    cond: c,
                    then_bb,
                    else_bb,
                });

                self.switch_to(then_bb);
                self.scopes.push(HashMap::new());
                self.lower_stmts(then_body);
                self.scopes.pop();
                let then_live = !self.cur_terminated;
                if then_live {
                    self.terminate(Terminator::Goto(merge_bb));
                }

                self.switch_to(else_bb);
                if let Some(eb) = else_body {
                    self.scopes.push(HashMap::new());
                    self.lower_stmts(eb);
                    self.scopes.pop();
                }
                let else_live = !self.cur_terminated;
                if else_live {
                    self.terminate(Terminator::Goto(merge_bb));
                }

                self.switch_to(merge_bb);
                if !then_live && !else_live {
                    self.terminate(Terminator::Unreachable);
                }
            }
            StmtKind::While { cond, body } => {
                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();

                self.terminate(Terminator::Goto(hdr_bb));

                self.switch_to(hdr_bb);
                let c = self.lower_expr(*cond);
                self.terminate(Terminator::Branch {
                    cond: c,
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.switch_to(body_bb);
                self.loops.push(LoopCtx {
                    break_bb: exit_bb,
                    continue_bb: hdr_bb,
                });
                self.scopes.push(HashMap::new());
                self.lower_stmts(body);
                self.scopes.pop();
                self.loops.pop();
                if !self.cur_terminated {
                    self.terminate(Terminator::Goto(hdr_bb));
                }

                self.switch_to(exit_bb);
            }
            StmtKind::Loop { body } => {
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Goto(body_bb));

                self.switch_to(body_bb);
                self.loops.push(LoopCtx {
                    break_bb: exit_bb,
                    continue_bb: body_bb,
                });
                self.scopes.push(HashMap::new());
                self.lower_stmts(body);
                self.scopes.pop();
                self.loops.pop();
                if !self.cur_terminated {
                    self.terminate(Terminator::Goto(body_bb));
                }

                self.switch_to(exit_bb);
            }
            StmtKind::For {
                var, iter, body, ..
            } => {
                let iter_ty = self.resolved_expr_ty(*iter);
                enum IterKind {
                    Slice(LocalId, Ty),
                    Array(LocalId, u64),
                }
                let (iter_kind, elem_ty, len_local) = match iter_ty {
                    Ty::Slice { elem, .. } => {
                        let slice_op = self.lower_expr(*iter);
                        let slice_ty = slice_op.ty();
                        let slice_local = self.alloc_local(slice_ty.clone());
                        self.push_stmt(MirStmt::Assign(slice_local, Rvalue::Use(slice_op)));
                        let len_local = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            len_local,
                            Rvalue::SliceLen(Operand::Local(slice_local, slice_ty.clone())),
                        ));
                        (IterKind::Slice(slice_local, slice_ty), *elem, len_local)
                    }
                    Ty::Array { elem, len } => {
                        let arr_local = self.lower_expr_to_local(*iter);
                        let len_local = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            len_local,
                            Rvalue::Use(Operand::IntConst(len as u128, Ty::Usize)),
                        ));
                        (IterKind::Array(arr_local, len), *elem, len_local)
                    }
                    other => panic!("for iter must be slice or array, got {other:?}"),
                };

                let idx_local = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    idx_local,
                    Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
                ));

                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let latch_bb = self.new_block();
                let exit_bb = self.new_block();

                self.terminate(Terminator::Goto(hdr_bb));

                self.switch_to(hdr_bb);
                let cmp_local = self.alloc_local(Ty::Bool);
                self.push_stmt(MirStmt::Assign(
                    cmp_local,
                    Rvalue::Binary {
                        op: BinaryOp::Lt,
                        lhs: Operand::Local(idx_local, Ty::Usize),
                        rhs: Operand::Local(len_local, Ty::Usize),
                        ty: Ty::Bool,
                    },
                ));
                self.terminate(Terminator::Branch {
                    cond: Operand::Local(cmp_local, Ty::Bool),
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.switch_to(body_bb);
                let elem_local = self.alloc_local(elem_ty.clone());
                match iter_kind {
                    IterKind::Slice(slice_local, slice_ty) => {
                        self.push_stmt(MirStmt::Assign(
                            elem_local,
                            Rvalue::SliceIndex {
                                slice: Operand::Local(slice_local, slice_ty),
                                index: Operand::Local(idx_local, Ty::Usize),
                                elem_ty: elem_ty.clone(),
                            },
                        ));
                    }
                    IterKind::Array(arr_local, len) => {
                        self.push_stmt(MirStmt::Assign(
                            elem_local,
                            Rvalue::ArrayIndexRead {
                                base: arr_local,
                                elem_ty: elem_ty.clone(),
                                len,
                                index: Operand::Local(idx_local, Ty::Usize),
                            },
                        ));
                    }
                }

                self.loops.push(LoopCtx {
                    break_bb: exit_bb,
                    continue_bb: latch_bb,
                });
                self.scopes.push(HashMap::new());
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(*var, (elem_local, elem_ty));
                self.lower_stmts(body);
                self.scopes.pop();
                self.loops.pop();
                if !self.cur_terminated {
                    self.terminate(Terminator::Goto(latch_bb));
                }

                self.switch_to(latch_bb);
                let next_idx = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    next_idx,
                    Rvalue::Binary {
                        op: BinaryOp::Add,
                        lhs: Operand::Local(idx_local, Ty::Usize),
                        rhs: Operand::IntConst(1, Ty::Usize),
                        ty: Ty::Usize,
                    },
                ));
                self.push_stmt(MirStmt::Assign(
                    idx_local,
                    Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
                ));
                self.terminate(Terminator::Goto(hdr_bb));

                self.switch_to(exit_bb);
            }
            StmtKind::Break => {
                if let Some(ctx) = self.loops.last() {
                    let target = ctx.break_bb;
                    self.terminate(Terminator::Goto(target));
                }
            }
            StmtKind::Continue => {
                if let Some(ctx) = self.loops.last() {
                    let target = ctx.continue_bb;
                    self.terminate(Terminator::Goto(target));
                }
            }
            StmtKind::Asm { template, options } => {
                let noreturn = options.iter().any(|o| o == "noreturn");
                self.push_stmt(MirStmt::Asm {
                    template: template.clone(),
                    noreturn,
                });
                if noreturn {
                    self.terminate(Terminator::Unreachable);
                }
            }
        }
    }

    fn lower_expr(&mut self, id: ExprId) -> Operand {
        let raw_ty = self.checked.expr_types[id.0 as usize].clone();
        let ty = if raw_ty == Ty::IntLit {
            Ty::U64
        } else {
            raw_ty
        };

        match &self.checked.expr_res[id.0 as usize] {
            ExprResolution::MmioRead { addr, width } => {
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::MmioRead {
                        addr: *addr,
                        width: *width,
                    },
                ));
                return Operand::Local(lid, ty);
            }
            ExprResolution::MmioBitfieldRead {
                addr,
                width,
                lo,
                hi,
                is_single_bit,
            } => {
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::MmioBitfieldRead {
                        addr: *addr,
                        width: *width,
                        lo: *lo,
                        hi: *hi,
                        is_single_bit: *is_single_bit,
                    },
                ));
                return Operand::Local(lid, ty);
            }
            ExprResolution::ConstInt(val) => {
                return Operand::IntConst(*val, ty);
            }
            ExprResolution::EnumVariant { enum_idx, value } => {
                return Operand::IntConst(*value, Ty::Enum(*enum_idx));
            }
            ExprResolution::StructField {
                struct_idx,
                field_idx,
            } => {
                let ExprKind::Field { base, .. } = &self.ast.expr(id).kind else {
                    unreachable!();
                };
                let base_local = self.lower_expr_to_local(*base);
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::StructFieldRead {
                        base: base_local,
                        struct_idx: *struct_idx,
                        field_idx: *field_idx,
                        field_ty: ty.clone(),
                    },
                ));
                return Operand::Local(lid, ty);
            }
            ExprResolution::None => {}
        }

        match &self.ast.expr(id).kind {
            ExprKind::IntLit(v) => Operand::IntConst(*v, ty),
            ExprKind::BoolLit(b) => Operand::BoolConst(*b),
            ExprKind::StrLit(bytes) => {
                let str_id = self.rodata.len();
                let len = bytes.len();
                self.rodata.push(bytes.clone());
                Operand::StrConst { id: str_id, len }
            }
            ExprKind::Ident(sym) => {
                let (lid, vty) = self.lookup_var(*sym);
                Operand::Local(lid, vty)
            }
            ExprKind::Field { base, field, .. } => {
                // Only remaining non-MMIO/non-struct field is `slice.len`.
                let base_op = self.lower_expr(*base);
                assert_eq!(self.interner.resolve(*field), "len");
                let lid = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(lid, Rvalue::SliceLen(base_op)));
                Operand::Local(lid, Ty::Usize)
            }
            ExprKind::Index { base, index } => {
                let base_ty = self.resolved_expr_ty(*base);
                let idx_op = self.lower_expr(*index);
                let lid = self.alloc_local(ty.clone());
                match base_ty {
                    Ty::Slice { .. } => {
                        let slice_op = self.lower_expr(*base);
                        self.push_stmt(MirStmt::Assign(
                            lid,
                            Rvalue::SliceIndex {
                                slice: slice_op,
                                index: idx_op,
                                elem_ty: ty.clone(),
                            },
                        ));
                    }
                    Ty::Array { len, .. } => {
                        let arr_local = self.lower_expr_to_local(*base);
                        self.push_stmt(MirStmt::Assign(
                            lid,
                            Rvalue::ArrayIndexRead {
                                base: arr_local,
                                elem_ty: ty.clone(),
                                len,
                                index: idx_op,
                            },
                        ));
                    }
                    other => panic!("cannot index into {other:?}"),
                }
                Operand::Local(lid, ty)
            }
            ExprKind::Call { args, .. } | ExprKind::NsCall { args, .. } => {
                let fn_id = self.checked.call_targets[&id];
                let callee_name = self.checked.fn_sigs[fn_id].link_name.clone();
                let lowered_args: Vec<Operand> = args.iter().map(|&a| self.lower_expr(a)).collect();
                if ty == Ty::Unit || ty == Ty::Never {
                    self.push_stmt(MirStmt::CallVoid {
                        callee: callee_name,
                        args: lowered_args,
                    });
                    if ty == Ty::Never {
                        self.terminate(Terminator::Unreachable);
                    }
                    Operand::IntConst(0, Ty::Unit)
                } else {
                    let lid = self.alloc_local(ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        lid,
                        Rvalue::Call {
                            callee: callee_name,
                            args: lowered_args,
                            ret_ty: ty.clone(),
                        },
                    ));
                    Operand::Local(lid, ty)
                }
            }
            ExprKind::Unary { op, expr } => {
                let inner = self.lower_expr(*expr);
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::Unary {
                        op: *op,
                        operand: inner,
                        ty: ty.clone(),
                    },
                ));
                Operand::Local(lid, ty)
            }
            ExprKind::Binary { op, lhs, rhs } => {
                // Short-circuit && and ||
                if matches!(op, BinaryOp::And | BinaryOp::Or) {
                    let res_local = self.alloc_local(Ty::Bool);
                    let lhs_op = self.lower_expr(*lhs);
                    let rhs_bb = self.new_block();
                    let short_bb = self.new_block();
                    let merge_bb = self.new_block();
                    if *op == BinaryOp::And {
                        self.terminate(Terminator::Branch {
                            cond: lhs_op,
                            then_bb: rhs_bb,
                            else_bb: short_bb,
                        });
                    } else {
                        self.terminate(Terminator::Branch {
                            cond: lhs_op,
                            then_bb: short_bb,
                            else_bb: rhs_bb,
                        });
                    }

                    self.switch_to(short_bb);
                    self.push_stmt(MirStmt::Assign(
                        res_local,
                        Rvalue::Use(Operand::BoolConst(*op == BinaryOp::Or)),
                    ));
                    self.terminate(Terminator::Goto(merge_bb));

                    self.switch_to(rhs_bb);
                    let rhs_op = self.lower_expr(*rhs);
                    self.push_stmt(MirStmt::Assign(res_local, Rvalue::Use(rhs_op)));
                    self.terminate(Terminator::Goto(merge_bb));

                    self.switch_to(merge_bb);
                    return Operand::Local(res_local, Ty::Bool);
                }

                let lhs_op = self.lower_expr(*lhs);
                let rhs_op = self.lower_expr(*rhs);
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::Binary {
                        op: *op,
                        lhs: lhs_op,
                        rhs: rhs_op,
                        ty: ty.clone(),
                    },
                ));
                Operand::Local(lid, ty)
            }
            ExprKind::Cast { expr, .. } => {
                let inner = self.lower_expr(*expr);
                let from = inner.ty();
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::Cast {
                        operand: inner,
                        from,
                        to: ty.clone(),
                    },
                ));
                Operand::Local(lid, ty)
            }
            ExprKind::Path { .. } => unreachable!("enum variant handled via ExprResolution"),
            ExprKind::StructLit { .. } | ExprKind::ArrayLit(_) | ExprKind::ArrayRepeat { .. } => {
                let lid = self.alloc_local(ty.clone());
                self.lower_aggregate_into(lid, id);
                Operand::Local(lid, ty)
            }
        }
    }

    fn resolved_expr_ty(&self, id: ExprId) -> Ty {
        let raw = self.checked.expr_types[id.0 as usize].clone();
        if raw == Ty::IntLit { Ty::U64 } else { raw }
    }

    fn lower_expr_to_local(&mut self, id: ExprId) -> LocalId {
        if let ExprKind::Ident(sym) = self.ast.expr(id).kind {
            return self.lookup_var(sym).0;
        }
        let op = self.lower_expr(id);
        match op {
            Operand::Local(lid, _) => lid,
            other => {
                let lid = self.alloc_local(other.ty());
                self.push_stmt(MirStmt::Assign(lid, Rvalue::Use(other)));
                lid
            }
        }
    }

    fn lower_aggregate_into(&mut self, dst: LocalId, id: ExprId) {
        let ty = self.resolved_expr_ty(id);
        match &self.ast.expr(id).kind {
            ExprKind::StructLit { fields, .. } => {
                let Ty::Struct(struct_idx) = ty else {
                    unreachable!();
                };
                let st = &self.checked.structs[struct_idx];
                for &(f_sym, _, f_expr) in fields {
                    let field_idx = st.field_index[&f_sym];
                    let field_ty = st.fields[field_idx].1.clone();
                    let val = self.lower_expr(f_expr);
                    self.push_stmt(MirStmt::StructFieldAssign {
                        dst,
                        struct_idx,
                        field_idx,
                        field_ty,
                        value: val,
                    });
                }
            }
            ExprKind::ArrayLit(elems) => {
                let Ty::Array { elem, len } = ty else {
                    unreachable!();
                };
                for (i, &e) in elems.iter().enumerate() {
                    let val = self.lower_expr(e);
                    self.push_stmt(MirStmt::ArrayIndexAssign {
                        dst,
                        elem_ty: (*elem).clone(),
                        len,
                        index: Operand::IntConst(i as u128, Ty::Usize),
                        value: val,
                    });
                }
            }
            ExprKind::ArrayRepeat { value, len } => {
                let Ty::Array { elem, .. } = ty else {
                    unreachable!();
                };
                let val_op = self.lower_expr(*value);
                // Lower `[val; N]` to an explicit MIR loop so LLVM never synthesizes memset.
                let idx_local = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    idx_local,
                    Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
                ));
                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let done_bb = self.new_block();
                self.terminate(Terminator::Goto(hdr_bb));

                self.switch_to(hdr_bb);
                let cmp = self.alloc_local(Ty::Bool);
                self.push_stmt(MirStmt::Assign(
                    cmp,
                    Rvalue::Binary {
                        op: BinaryOp::Lt,
                        lhs: Operand::Local(idx_local, Ty::Usize),
                        rhs: Operand::IntConst(*len as u128, Ty::Usize),
                        ty: Ty::Bool,
                    },
                ));
                self.terminate(Terminator::Branch {
                    cond: Operand::Local(cmp, Ty::Bool),
                    then_bb: body_bb,
                    else_bb: done_bb,
                });

                self.switch_to(body_bb);
                self.push_stmt(MirStmt::ArrayIndexAssign {
                    dst,
                    elem_ty: (*elem).clone(),
                    len: *len,
                    index: Operand::Local(idx_local, Ty::Usize),
                    value: val_op,
                });
                let next_idx = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    next_idx,
                    Rvalue::Binary {
                        op: BinaryOp::Add,
                        lhs: Operand::Local(idx_local, Ty::Usize),
                        rhs: Operand::IntConst(1, Ty::Usize),
                        ty: Ty::Usize,
                    },
                ));
                self.push_stmt(MirStmt::Assign(
                    idx_local,
                    Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
                ));
                self.terminate(Terminator::Goto(hdr_bb));

                self.switch_to(done_bb);
            }
            _ => unreachable!(),
        }
    }
}

fn assign_to_bin(op: AssignOp) -> BinaryOp {
    match op {
        AssignOp::AddAssign => BinaryOp::Add,
        AssignOp::SubAssign => BinaryOp::Sub,
        AssignOp::BitAndAssign => BinaryOp::BitAnd,
        AssignOp::BitOrAssign => BinaryOp::BitOr,
        AssignOp::BitXorAssign => BinaryOp::BitXor,
        AssignOp::Assign => unreachable!(),
    }
}
