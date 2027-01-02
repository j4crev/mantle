use std::collections::{HashMap, HashSet};

use crate::ast::{
    Ast, BinaryOp, ExprId, ExprKind, FnDecl, IfElseExpr, Item, MatchArm, MatchBody, Pattern,
    StmtId, StmtKind, UnaryOp,
};
use crate::diag::{Diagnostic, Diagnostics, Span};
use crate::intern::{Interner, SymbolId};
use crate::sema::{
    AssignTarget, ExprResolution, FnSig, MethodReceiver, PlaceBase, ResolvedAsm,
    ResolvedDestructure, ResolvedEnum, ResolvedMatch, ResolvedStruct, Ty,
};

pub struct LinearCtx<'a> {
    pub ast: &'a Ast,
    pub interner: &'a Interner,
    pub structs: &'a [ResolvedStruct],
    pub enums: &'a [ResolvedEnum],
    pub fn_sigs: &'a [FnSig],
    pub item_fn_ids: &'a HashMap<usize, usize>,
    pub item_impl_fn_ids: &'a HashMap<(usize, usize), usize>,
    pub method_receivers: &'a HashMap<usize, MethodReceiver>,
    pub expr_types: &'a [Ty],
    pub expr_res: &'a [ExprResolution],
    pub assign_targets: &'a HashMap<StmtId, AssignTarget>,
    pub match_stmts: &'a HashMap<StmtId, ResolvedMatch>,
    pub match_exprs: &'a HashMap<ExprId, ResolvedMatch>,
    pub struct_destructures: &'a HashMap<StmtId, ResolvedDestructure>,
    pub resolved_asms: &'a HashMap<StmtId, ResolvedAsm>,
    pub diags: &'a mut Diagnostics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinState {
    Live,
    Moved(Span),
    Deferred(Span),
}

#[derive(Debug, Clone)]
struct LinVarInfo {
    name: SymbolId,
    ty: Ty,
    is_linear: bool,
    decl_span: Span,
}

#[derive(Debug, Clone)]
struct DeferEntry {
    span: Span,
    consumed_vars: Vec<usize>,
    borrowed_vars: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
struct ScopeFrame {
    bindings: HashMap<SymbolId, usize>,
    owned_vars: Vec<usize>,
    defers: Vec<DeferEntry>,
}

#[derive(Debug, Clone)]
struct FlowState {
    vars: Vec<LinState>,
    diverged: bool,
}

impl FlowState {
    fn new() -> Self {
        Self {
            vars: Vec::new(),
            diverged: false,
        }
    }

    fn ensure_len(&mut self, len: usize) {
        if self.vars.len() < len {
            self.vars.resize(len, LinState::Moved(Span::default()));
        }
    }
}

struct LoopTracker {
    body_scope_depth: usize,
    entry_state: FlowState,
    break_states: Vec<(Span, FlowState)>,
    continue_states: Vec<(Span, FlowState)>,
}

struct FnLinearChecker<'a, 'b> {
    ctx: &'b mut LinearCtx<'a>,
    vars: Vec<LinVarInfo>,
    scopes: Vec<ScopeFrame>,
    loops: Vec<LoopTracker>,
    /// While analyzing a `defer` body, collects borrowed outer linear vars (`vid < outer_cutoff`).
    defer_borrow_sink: Option<(usize, Vec<usize>)>,
}

pub fn check_all_functions(ctx: &mut LinearCtx<'_>) {
    // Collect all concrete and monomorphized (item_idx, method_idx_opt, fn_id) entries
    // in deterministic source order.
    let mut targets: Vec<(usize, Option<usize>, usize)> = Vec::new();
    for (item_idx, item) in ctx.ast.items.iter().enumerate() {
        match item {
            Item::Fn(f) if !f.is_extern && f.generic_params.is_empty() => {
                if let Some(&fn_id) = ctx.item_fn_ids.get(&item_idx) {
                    targets.push((item_idx, None, fn_id));
                }
            }
            Item::Impl(imp) if imp.generic_params.is_empty() && imp.target_args.is_empty() => {
                for (m_idx, f) in imp.methods.iter().enumerate() {
                    if !f.is_extern
                        && f.generic_params.is_empty()
                        && let Some(&fn_id) = ctx.item_impl_fn_ids.get(&(item_idx, m_idx))
                    {
                        targets.push((item_idx, Some(m_idx), fn_id));
                    }
                }
            }
            _ => {}
        }
    }

    for (item_idx, method_idx, fn_id) in targets {
        let decl = match (&ctx.ast.items[item_idx], method_idx) {
            (Item::Fn(f), None) => f,
            (Item::Impl(imp), Some(mi)) => &imp.methods[mi],
            _ => continue,
        };
        let mut fc = FnLinearChecker {
            ctx,
            vars: Vec::new(),
            scopes: Vec::new(),
            loops: Vec::new(),
            defer_borrow_sink: None,
        };
        fc.check_fn(decl, fn_id);
    }
}

impl<'a, 'b> FnLinearChecker<'a, 'b> {
    fn is_linear_ty(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Struct(idx) => self.ctx.structs.get(*idx).is_some_and(|s| s.linear),
            Ty::Enum(idx) => self.ctx.enums.get(*idx).is_some_and(|e| e.linear),
            Ty::Array { elem, .. } => self.is_linear_ty(elem),
            _ => false,
        }
    }

    fn display_ty(&self, ty: &Ty) -> String {
        match ty {
            Ty::Struct(idx) => {
                let s = &self.ctx.structs[*idx];
                s.mono_name
                    .clone()
                    .unwrap_or_else(|| self.ctx.interner.resolve(s.name).to_owned())
            }
            Ty::Enum(idx) => {
                let e = &self.ctx.enums[*idx];
                e.mono_name
                    .clone()
                    .unwrap_or_else(|| self.ctx.interner.resolve(e.name).to_owned())
            }
            Ty::Ptr {
                mutable,
                volatile,
                elem,
            } => match (*mutable, *volatile) {
                (true, false) => format!("*{}", self.display_ty(elem)),
                (false, false) => format!("*const {}", self.display_ty(elem)),
                (true, true) => format!("*volatile {}", self.display_ty(elem)),
                (false, true) => format!("*const volatile {}", self.display_ty(elem)),
            },
            Ty::Slice {
                mutable,
                volatile,
                elem,
            } => match (*mutable, *volatile) {
                (true, false) => format!("[]{}", self.display_ty(elem)),
                (false, false) => format!("[]const {}", self.display_ty(elem)),
                (true, true) => format!("[]volatile {}", self.display_ty(elem)),
                (false, true) => format!("[]const volatile {}", self.display_ty(elem)),
            },
            Ty::Array { elem, len } => format!("[{}; {len}]", self.display_ty(elem)),
            other => other.display(),
        }
    }

    fn expr_ty(&self, id: ExprId) -> Ty {
        self.ctx
            .expr_types
            .get(id.0 as usize)
            .cloned()
            .unwrap_or(Ty::Error)
    }

    fn push_scope(&mut self) {
        self.scopes.push(ScopeFrame::default());
    }

    fn declare_var(
        &mut self,
        state: &mut FlowState,
        name: SymbolId,
        ty: Ty,
        decl_span: Span,
    ) -> usize {
        let is_linear = self.is_linear_ty(&ty);
        let vid = self.vars.len();
        self.vars.push(LinVarInfo {
            name,
            ty,
            is_linear,
            decl_span,
        });
        state.ensure_len(self.vars.len());
        state.vars[vid] = if is_linear {
            LinState::Live
        } else {
            LinState::Moved(Span::default())
        };
        if let Some(frame) = self.scopes.last_mut() {
            frame.bindings.insert(name, vid);
            if is_linear {
                frame.owned_vars.push(vid);
            }
        }
        vid
    }

    fn lookup_var(&self, name: SymbolId) -> Option<usize> {
        for frame in self.scopes.iter().rev() {
            if let Some(&vid) = frame.bindings.get(&name) {
                return Some(vid);
            }
        }
        None
    }

    fn check_fn(&mut self, decl: &FnDecl, fn_id: usize) {
        let sig = self.ctx.fn_sigs[fn_id].clone();
        let mut state = FlowState::new();
        self.push_scope();
        for (i, (pname, pty)) in sig.params.iter().enumerate() {
            let pspan = decl
                .params
                .get(i)
                .map(|p| p.name_span)
                .unwrap_or(decl.name_span);
            self.declare_var(&mut state, *pname, pty.clone(), pspan);
        }

        self.check_stmts(&decl.body, &mut state);

        if !state.diverged {
            self.pop_scope_and_check(&mut state, decl.span, "leaving function");
        } else {
            self.scopes.pop();
        }
    }

    fn check_stmts(&mut self, stmts: &[StmtId], state: &mut FlowState) {
        for &sid in stmts {
            if state.diverged {
                break;
            }
            self.check_stmt(sid, state);
        }
    }

    fn pop_scope_and_check(&mut self, state: &mut FlowState, exit_span: Span, exit_reason: &str) {
        let Some(frame) = self.scopes.pop() else {
            return;
        };
        self.run_frame_exit(&frame, state, exit_span, exit_reason);
    }

    /// Simulates unwinding scopes from innermost down to `target_depth` without popping them
    /// (used for `return`, `?`, `break`, `continue`).
    fn unwind_scopes_to(
        &mut self,
        target_depth: usize,
        state: &mut FlowState,
        exit_span: Span,
        exit_reason: &str,
    ) {
        let frames: Vec<ScopeFrame> = self.scopes[target_depth..].to_vec();
        for frame in frames.iter().rev() {
            self.run_frame_exit(frame, state, exit_span, exit_reason);
        }
    }

    fn run_frame_exit(
        &mut self,
        frame: &ScopeFrame,
        state: &mut FlowState,
        exit_span: Span,
        exit_reason: &str,
    ) {
        state.ensure_len(self.vars.len());
        // Run defers in LIFO order.
        for defer in frame.defers.iter().rev() {
            for &vid in &defer.borrowed_vars {
                if let LinState::Moved(move_span) = state.vars[vid] {
                    let vname = self.ctx.interner.resolve(self.vars[vid].name).to_owned();
                    let mut d = Diagnostic::error(
                        "E0703",
                        defer.span,
                        format!(
                            "linear variable '{vname}' was moved before 'defer' could borrow it"
                        ),
                    );
                    if move_span.start != 0 || move_span.end != 0 {
                        d = d.with_note(format!("'{vname}' was moved before leaving scope"));
                    }
                    self.ctx.diags.push(d);
                }
            }
            for &vid in &defer.consumed_vars {
                if let LinState::Moved(_) = state.vars[vid] {
                    let vname = self.ctx.interner.resolve(self.vars[vid].name).to_owned();
                    self.ctx.diags.error(
                        "E0703",
                        defer.span,
                        format!(
                            "linear variable '{vname}' was already moved before 'defer' could consume it"
                        ),
                    );
                } else {
                    state.vars[vid] = LinState::Moved(defer.span);
                }
            }
        }

        // Check all linear variables owned by this scope are consumed.
        for &vid in &frame.owned_vars {
            match state.vars[vid] {
                LinState::Live => {
                    let vname = self.ctx.interner.resolve(self.vars[vid].name).to_owned();
                    let vty = self.display_ty(&self.vars[vid].ty);
                    let diag_span = if exit_span.start != 0 || exit_span.end != 0 {
                        exit_span
                    } else {
                        self.vars[vid].decl_span
                    };
                    self.ctx.diags.push(
                        Diagnostic::error(
                            "E0704",
                            diag_span,
                            format!(
                                "linear variable '{vname}' of type '{vty}' is not consumed before {exit_reason}"
                            ),
                        )
                        .with_note(
                            "pass it by value, return it, destructure it, or schedule consumption with 'defer'",
                        ),
                    );
                    state.vars[vid] = LinState::Moved(diag_span);
                }
                LinState::Deferred(_) => {
                    // Should have been transitioned to Moved by its defer; defensive check if
                    // somehow an outer defer wasn't in this scope (which cannot happen for owned_vars).
                    let vname = self.ctx.interner.resolve(self.vars[vid].name).to_owned();
                    let vty = self.display_ty(&self.vars[vid].ty);
                    self.ctx.diags.error(
                        "E0704",
                        exit_span,
                        format!(
                            "linear variable '{vname}' of type '{vty}' is not consumed before {exit_reason}"
                        ),
                    );
                    state.vars[vid] = LinState::Moved(exit_span);
                }
                LinState::Moved(_) => {}
            }
        }
    }

    fn check_stmt(&mut self, stmt_id: StmtId, state: &mut FlowState) {
        let node = self.ctx.ast.stmt(stmt_id);
        let span = node.span;
        match &node.kind {
            StmtKind::Let {
                name,
                name_span,
                init,
                ..
            } => {
                self.check_expr_value(*init, state);
                if state.diverged {
                    return;
                }
                let ty = self.expr_ty(*init);
                self.declare_var(state, *name, ty, *name_span);
            }
            StmtKind::LetDestructure { init, .. } => {
                self.check_expr_value(*init, state);
                if state.diverged {
                    return;
                }
                let Some(resolved) = self.ctx.struct_destructures.get(&stmt_id).cloned() else {
                    return;
                };
                for f in &resolved.fields {
                    if let Some((sym, bspan)) = f.binding {
                        self.declare_var(state, sym, f.field_ty.clone(), bspan);
                    } else if self.is_linear_ty(&f.field_ty) {
                        let fname = self.ctx.interner.resolve(f.field_sym).to_owned();
                        let ty_s = self.display_ty(&f.field_ty);
                        self.ctx.diags.error(
                            "E0704",
                            f.field_span,
                            format!(
                                "cannot discard linear field '{fname}' of type '{ty_s}' with '_' without consuming it"
                            ),
                        );
                    }
                }
            }
            StmtKind::Assign { target, value, .. } => {
                self.check_assign_stmt(stmt_id, *target, *value, span, state);
            }
            StmtKind::Expr(e) => {
                self.check_expr_value(*e, state);
                let ty = self.expr_ty(*e);
                if ty == Ty::Never {
                    state.diverged = true;
                } else if !state.diverged && self.is_linear_ty(&ty) {
                    let ty_s = self.display_ty(&ty);
                    self.ctx.diags.push(
                        Diagnostic::error(
                            "E0704",
                            self.ctx.ast.expr(*e).span,
                            format!("unused linear value of type '{ty_s}' must be consumed"),
                        )
                        .with_note(
                            "bind it with 'let', pass it by value, return it, or destructure it",
                        ),
                    );
                }
            }
            StmtKind::Return(opt) => {
                if let Some(e) = opt {
                    self.check_expr_value(*e, state);
                }
                if !state.diverged {
                    self.unwind_scopes_to(0, state, span, "'return'");
                }
                state.diverged = true;
            }
            StmtKind::Wait { cond, timeout } => {
                // `wait` evaluates `cond` repeatedly: must not consume outer linear vars.
                let before = state.clone();
                let mut cond_state = state.clone();
                self.check_expr_value(*cond, &mut cond_state);
                self.check_loop_invariance(
                    &before,
                    &cond_state,
                    self.ctx.ast.expr(*cond).span,
                    "'wait' condition",
                );

                if let Some((limit, on_timeout)) = timeout {
                    self.check_expr_value(*limit, state);
                    if state.diverged {
                        return;
                    }
                    let mut timeout_state = state.clone();
                    self.push_scope();
                    self.check_stmts(on_timeout, &mut timeout_state);
                    if !timeout_state.diverged {
                        self.pop_scope_and_check(
                            &mut timeout_state,
                            span,
                            "leaving 'wait' timeout block",
                        );
                        self.join_two_states(state, &timeout_state, span, "'wait' timeout branch");
                    } else {
                        self.scopes.pop();
                    }
                }
            }
            StmtKind::Critical { body } => {
                self.push_scope();
                self.check_stmts(body, state);
                if !state.diverged {
                    self.pop_scope_and_check(state, span, "leaving 'critical' block");
                } else {
                    self.scopes.pop();
                }
            }
            StmtKind::EffectScope { body, .. } => {
                self.push_scope();
                self.check_stmts(body, state);
                if !state.diverged {
                    self.pop_scope_and_check(state, span, "leaving effect scope block");
                } else {
                    self.scopes.pop();
                }
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                self.check_expr_value(*cond, state);
                if state.diverged {
                    return;
                }
                let mut then_state = state.clone();
                self.push_scope();
                self.check_stmts(then_body, &mut then_state);
                if !then_state.diverged {
                    self.pop_scope_and_check(&mut then_state, span, "leaving 'if' block");
                } else {
                    self.scopes.pop();
                }

                let mut else_state = state.clone();
                if let Some(eb) = else_body {
                    self.push_scope();
                    self.check_stmts(eb, &mut else_state);
                    if !else_state.diverged {
                        self.pop_scope_and_check(&mut else_state, span, "leaving 'else' block");
                    } else {
                        self.scopes.pop();
                    }
                }

                self.merge_branch_states(state, then_state, else_state, span, "'if'");
            }
            StmtKind::Match { scrutinee, arms } => {
                let resolved = self.ctx.match_stmts.get(&stmt_id).cloned();
                self.check_match(*scrutinee, arms, resolved.as_ref(), false, span, state);
            }
            StmtKind::While { cond, body } => {
                let before = state.clone();
                let mut cond_state = state.clone();
                self.check_expr_value(*cond, &mut cond_state);
                self.check_loop_invariance(
                    &before,
                    &cond_state,
                    self.ctx.ast.expr(*cond).span,
                    "'while' condition",
                );
                self.check_loop_body(body, false, span, state);
            }
            StmtKind::Loop { body } => {
                self.check_loop_body(body, true, span, state);
            }
            StmtKind::For {
                var,
                var_span,
                iter,
                body,
            } => {
                let iter_ty = self.expr_ty(*iter);
                let elem_ty = match &iter_ty {
                    Ty::Slice { elem, .. } | Ty::Array { elem, .. } => elem.as_ref().clone(),
                    _ => Ty::Error,
                };
                if self.is_linear_ty(&elem_ty) {
                    let ty_s = self.display_ty(&elem_ty);
                    self.ctx.diags.error(
                        "E0707",
                        self.ctx.ast.expr(*iter).span,
                        format!("cannot iterate by value over linear elements of type '{ty_s}'"),
                    );
                }
                self.borrow_place_expr(*iter, state);
                if state.diverged {
                    return;
                }
                let body_scope_depth = self.scopes.len();
                let entry_state = state.clone();
                self.loops.push(LoopTracker {
                    body_scope_depth,
                    entry_state: entry_state.clone(),
                    break_states: Vec::new(),
                    continue_states: Vec::new(),
                });
                let mut body_state = entry_state.clone();
                self.push_scope();
                self.declare_var(&mut body_state, *var, elem_ty, *var_span);
                self.check_stmts(body, &mut body_state);
                if !body_state.diverged {
                    self.pop_scope_and_check(&mut body_state, span, "end of 'for' iteration");
                } else {
                    self.scopes.pop();
                }
                let tracker = self.loops.pop().unwrap();
                self.finalize_loop(tracker, body_state, false, span, state);
            }
            StmtKind::ForRange {
                var,
                var_span,
                start,
                end,
                body,
                ..
            } => {
                self.check_expr_value(*start, state);
                self.check_expr_value(*end, state);
                if state.diverged {
                    return;
                }
                let body_scope_depth = self.scopes.len();
                let entry_state = state.clone();
                self.loops.push(LoopTracker {
                    body_scope_depth,
                    entry_state: entry_state.clone(),
                    break_states: Vec::new(),
                    continue_states: Vec::new(),
                });
                let mut body_state = entry_state.clone();
                self.push_scope();
                self.declare_var(&mut body_state, *var, Ty::Usize, *var_span);
                self.check_stmts(body, &mut body_state);
                if !body_state.diverged {
                    self.pop_scope_and_check(&mut body_state, span, "end of 'for' iteration");
                } else {
                    self.scopes.pop();
                }
                let tracker = self.loops.pop().unwrap();
                self.finalize_loop(tracker, body_state, false, span, state);
            }
            StmtKind::Defer { body } => {
                let outer_cutoff = self.vars.len();
                let parent_state = state.clone();
                let mut defer_state = state.clone();
                let prev_sink = self.defer_borrow_sink.replace((outer_cutoff, Vec::new()));

                self.push_scope();
                self.check_stmts(body, &mut defer_state);
                if !defer_state.diverged {
                    self.pop_scope_and_check(&mut defer_state, span, "leaving 'defer' block");
                } else {
                    self.scopes.pop();
                }

                let (_, mut raw_borrows) = self.defer_borrow_sink.take().unwrap();
                self.defer_borrow_sink = prev_sink;

                state.ensure_len(self.vars.len());
                defer_state.ensure_len(self.vars.len());

                let mut consumed_vars = Vec::new();
                for vid in 0..outer_cutoff {
                    if !self.vars[vid].is_linear {
                        continue;
                    }
                    let before = parent_state
                        .vars
                        .get(vid)
                        .copied()
                        .unwrap_or(LinState::Moved(Span::default()));
                    let after = defer_state.vars[vid];
                    match (before, after) {
                        (LinState::Live, LinState::Moved(_)) => {
                            consumed_vars.push(vid);
                            state.vars[vid] = LinState::Deferred(span);
                        }
                        (LinState::Moved(_), LinState::Live) => {
                            let vname = self.ctx.interner.resolve(self.vars[vid].name).to_owned();
                            self.ctx.diags.error(
                                "E0704",
                                span,
                                format!(
                                    "'defer' block initializes linear variable '{vname}' without consuming it"
                                ),
                            );
                        }
                        _ => {}
                    }
                }

                // Deduplicate borrows; if a variable is consumed by this defer, it is now
                // Deferred in the parent scope so it cannot be moved before this defer runs.
                let consumed_set: HashSet<usize> = consumed_vars.iter().copied().collect();
                raw_borrows.sort_unstable();
                raw_borrows.dedup();
                let borrowed_vars: Vec<usize> = raw_borrows
                    .into_iter()
                    .filter(|vid| !consumed_set.contains(vid))
                    .collect();

                // Propagate outer borrows upward if this defer was nested inside another defer.
                if let Some((outer_c, ref mut outer_b)) = self.defer_borrow_sink {
                    for &vid in &borrowed_vars {
                        if vid < outer_c {
                            outer_b.push(vid);
                        }
                    }
                    for &vid in &consumed_vars {
                        if vid < outer_c {
                            outer_b.push(vid);
                        }
                    }
                }

                if let Some(frame) = self.scopes.last_mut() {
                    frame.defers.push(DeferEntry {
                        span,
                        consumed_vars,
                        borrowed_vars,
                    });
                }
            }
            StmtKind::Break => {
                if let Some(depth) = self.loops.last().map(|l| l.body_scope_depth) {
                    let mut exit_state = state.clone();
                    self.unwind_scopes_to(depth, &mut exit_state, span, "'break'");
                    if let Some(lp) = self.loops.last_mut() {
                        lp.break_states.push((span, exit_state));
                    }
                }
                state.diverged = true;
            }
            StmtKind::Continue => {
                if let Some(depth) = self.loops.last().map(|l| l.body_scope_depth) {
                    let mut cont_state = state.clone();
                    self.unwind_scopes_to(depth, &mut cont_state, span, "'continue'");
                    if let Some(lp) = self.loops.last_mut() {
                        lp.continue_states.push((span, cont_state));
                    }
                }
                state.diverged = true;
            }
            StmtKind::StaticAssert { .. } => {}
            StmtKind::Asm { operands, .. } => {
                for op in operands {
                    match op.kind {
                        crate::ast::AsmOperandKind::InReg | crate::ast::AsmOperandKind::InImm => {
                            self.check_expr_value(op.expr, state);
                        }
                        crate::ast::AsmOperandKind::OutReg
                        | crate::ast::AsmOperandKind::LateOutReg
                        | crate::ast::AsmOperandKind::InOutReg => {
                            self.borrow_place_expr(op.expr, state);
                        }
                    }
                }
                if self
                    .ctx
                    .resolved_asms
                    .get(&stmt_id)
                    .is_some_and(|a| a.noreturn)
                {
                    state.diverged = true;
                }
            }
        }
    }

    fn check_loop_body(
        &mut self,
        body: &[StmtId],
        is_infinite_loop: bool,
        span: Span,
        state: &mut FlowState,
    ) {
        let body_scope_depth = self.scopes.len();
        let entry_state = state.clone();
        self.loops.push(LoopTracker {
            body_scope_depth,
            entry_state: entry_state.clone(),
            break_states: Vec::new(),
            continue_states: Vec::new(),
        });
        let mut body_state = entry_state.clone();
        self.push_scope();
        self.check_stmts(body, &mut body_state);
        if !body_state.diverged {
            self.pop_scope_and_check(&mut body_state, span, "end of loop iteration");
        } else {
            self.scopes.pop();
        }
        let tracker = self.loops.pop().unwrap();
        self.finalize_loop(tracker, body_state, is_infinite_loop, span, state);
    }

    fn finalize_loop(
        &mut self,
        tracker: LoopTracker,
        body_end_state: FlowState,
        is_infinite_loop: bool,
        loop_span: Span,
        state: &mut FlowState,
    ) {
        // Every back-edge (normal body fallthrough + every `continue`) must preserve outer linear state.
        if !body_end_state.diverged {
            self.check_loop_invariance(
                &tracker.entry_state,
                &body_end_state,
                loop_span,
                "loop body",
            );
        }
        for (cspan, cstate) in &tracker.continue_states {
            self.check_loop_invariance(&tracker.entry_state, cstate, *cspan, "'continue'");
        }

        if is_infinite_loop {
            if tracker.break_states.is_empty() {
                state.diverged = true;
            } else {
                let mut merged = tracker.break_states[0].1.clone();
                for (bspan, bstate) in tracker.break_states.iter().skip(1) {
                    self.join_two_states(&mut merged, bstate, *bspan, "'loop' break");
                }
                *state = merged;
            }
        } else {
            // `while` / `for` can exit with 0 iterations (with `entry_state`) or via `break`.
            let mut merged = tracker.entry_state.clone();
            for (bspan, bstate) in &tracker.break_states {
                self.join_two_states(&mut merged, bstate, *bspan, "loop 'break'");
            }
            *state = merged;
        }
    }

    fn check_loop_invariance(
        &mut self,
        entry: &FlowState,
        after: &FlowState,
        span: Span,
        context: &str,
    ) {
        let n = entry.vars.len().min(after.vars.len());
        for vid in 0..n {
            if !self.vars[vid].is_linear {
                continue;
            }
            let e = entry.vars[vid];
            let a = after.vars[vid];
            if !states_compatible(e, a) {
                let vname = self.ctx.interner.resolve(self.vars[vid].name).to_owned();
                let msg = match (e, a) {
                    (LinState::Live, LinState::Moved(_)) => format!(
                        "cannot consume outer linear variable '{vname}' in {context} without re-initializing it before the next iteration"
                    ),
                    (LinState::Moved(_), LinState::Live) => format!(
                        "cannot initialize outer linear variable '{vname}' in {context} without consuming it before the next iteration"
                    ),
                    _ => format!(
                        "outer linear variable '{vname}' changes linear state across {context} iterations"
                    ),
                };
                self.ctx.diags.error("E0706", span, msg);
            }
        }
    }

    fn merge_branch_states(
        &mut self,
        out: &mut FlowState,
        then_state: FlowState,
        else_state: FlowState,
        span: Span,
        context: &str,
    ) {
        match (then_state.diverged, else_state.diverged) {
            (true, true) => {
                out.diverged = true;
            }
            (true, false) => {
                *out = else_state;
            }
            (false, true) => {
                *out = then_state;
            }
            (false, false) => {
                let mut merged = then_state;
                self.join_two_states(&mut merged, &else_state, span, context);
                *out = merged;
            }
        }
    }

    fn join_two_states(&mut self, lhs: &mut FlowState, rhs: &FlowState, span: Span, context: &str) {
        let n = lhs.vars.len().min(rhs.vars.len());
        for vid in 0..n {
            if !self.vars[vid].is_linear {
                continue;
            }
            let a = lhs.vars[vid];
            let b = rhs.vars[vid];
            if !states_compatible(a, b) {
                let vname = self.ctx.interner.resolve(self.vars[vid].name).to_owned();
                self.ctx.diags.error(
                    "E0706",
                    span,
                    format!(
                        "linear variable '{vname}' is consumed on one path of {context} but not another"
                    ),
                );
                // Mark as Moved to avoid cascading leak diagnostics after a branch mismatch.
                lhs.vars[vid] = LinState::Moved(span);
            }
        }
    }

    fn check_assign_stmt(
        &mut self,
        stmt_id: StmtId,
        target: ExprId,
        value: ExprId,
        span: Span,
        state: &mut FlowState,
    ) {
        // Always evaluate RHS first so `x = transform(x);` moves `x` before overwriting `x`.
        self.check_expr_value(value, state);
        if state.diverged {
            return;
        }
        let Some(at) = self.ctx.assign_targets.get(&stmt_id).cloned() else {
            return;
        };
        match at {
            AssignTarget::Place(place) => {
                if let PlaceBase::Local(sym) = place.base
                    && place.projs.is_empty()
                {
                    if let Some(vid) = self.lookup_var(sym)
                        && self.vars[vid].is_linear
                    {
                        state.ensure_len(self.vars.len());
                        match state.vars[vid] {
                            LinState::Moved(_) => {
                                state.vars[vid] = LinState::Live;
                            }
                            LinState::Live => {
                                let vname = self.ctx.interner.resolve(sym).to_owned();
                                self.ctx.diags.push(
                                    Diagnostic::error(
                                        "E0705",
                                        span,
                                        format!(
                                            "cannot overwrite live linear variable '{vname}' before it is consumed"
                                        ),
                                    )
                                    .with_note("consume the existing value before assigning a new one"),
                                );
                            }
                            LinState::Deferred(_) => {
                                let vname = self.ctx.interner.resolve(sym).to_owned();
                                self.ctx.diags.error(
                                    "E0705",
                                    span,
                                    format!(
                                        "cannot overwrite linear variable '{vname}' while it is scheduled for consumption by 'defer'"
                                    ),
                                );
                            }
                        }
                    }
                    return;
                }
                // Non-whole-local place assignment (field, deref, index, static).
                self.borrow_place_expr(target, state);
                if self.is_linear_ty(&place.ty) {
                    let ty_s = self.display_ty(&place.ty);
                    self.ctx.diags.error(
                        "E0705",
                        span,
                        format!(
                            "cannot overwrite linear place of type '{ty_s}' through field, pointer, or index assignment"
                        ),
                    );
                }
            }
            AssignTarget::StructBitfield { .. } => {
                self.borrow_place_expr(target, state);
            }
            AssignTarget::MmioReg { loc, .. } | AssignTarget::MmioBitfield { loc, .. } => {
                if let crate::sema::MmioBase::Dynamic(e) = loc.base {
                    self.check_expr_value(e, state);
                }
                if let Some((idx_e, _, _)) = loc.index {
                    self.check_expr_value(idx_e, state);
                }
            }
        }
    }

    fn check_match(
        &mut self,
        scrutinee: ExprId,
        arms: &[MatchArm],
        resolved: Option<&ResolvedMatch>,
        is_expr: bool,
        span: Span,
        state: &mut FlowState,
    ) {
        let scrut_ty = self.expr_ty(scrutinee);

        // Special case: `match *ptr { ... }` where NO arm binds a linear payload only inspects
        // the discriminant tag through the pointer (e.g. `Option<T>::is_some(&self)`).
        let is_tag_only_deref = matches!(
            self.ctx.ast.expr(scrutinee).kind,
            ExprKind::Unary {
                op: UnaryOp::Deref,
                ..
            }
        ) && resolved.is_some_and(|rm| {
            rm.arms.iter().all(|ra| {
                ra.binding
                    .as_ref()
                    .is_none_or(|(_, bt)| !self.is_linear_ty(bt))
            })
        });

        if is_tag_only_deref {
            if let ExprKind::Unary { expr: ptr_expr, .. } = self.ctx.ast.expr(scrutinee).kind {
                self.check_expr_value(ptr_expr, state);
            }
        } else {
            self.check_expr_value(scrutinee, state);
            if !state.diverged
                && let Ty::Enum(eidx) = scrut_ty
                && self.ctx.enums[eidx].is_tagged
                && self.ctx.enums[eidx].linear
            {
                self.check_linear_match_patterns(eidx, arms, resolved);
            }
        }
        if state.diverged {
            return;
        }

        let base_state = state.clone();
        let mut merged_arm_state: Option<FlowState> = None;

        for (i, arm) in arms.iter().enumerate() {
            let mut arm_state = base_state.clone();
            self.push_scope();
            if let Some(rm) = resolved
                && let Some((bsym, ref bty)) = rm.arms[i].binding
            {
                let bspan = arm
                    .patterns
                    .iter()
                    .find_map(|p| match p {
                        Pattern::EnumVariant {
                            binding: Some((_, sp)),
                            ..
                        } => Some(*sp),
                        _ => None,
                    })
                    .unwrap_or(arm.span);
                self.declare_var(&mut arm_state, bsym, bty.clone(), bspan);
            }

            match &arm.body {
                MatchBody::Expr(e) => {
                    self.check_expr_value(*e, &mut arm_state);
                    let ety = self.expr_ty(*e);
                    if ety == Ty::Never {
                        arm_state.diverged = true;
                    } else if !is_expr && !arm_state.diverged && self.is_linear_ty(&ety) {
                        let ty_s = self.display_ty(&ety);
                        self.ctx.diags.error(
                            "E0704",
                            self.ctx.ast.expr(*e).span,
                            format!(
                                "unused linear value of type '{ty_s}' in match arm must be consumed"
                            ),
                        );
                    }
                }
                MatchBody::Block { stmts, tail } => {
                    self.check_stmts(stmts, &mut arm_state);
                    if !arm_state.diverged
                        && let Some(t) = tail
                    {
                        self.check_expr_value(*t, &mut arm_state);
                        let tty = self.expr_ty(*t);
                        if tty == Ty::Never {
                            arm_state.diverged = true;
                        } else if !is_expr && !arm_state.diverged && self.is_linear_ty(&tty) {
                            let ty_s = self.display_ty(&tty);
                            self.ctx.diags.error(
                                "E0704",
                                self.ctx.ast.expr(*t).span,
                                format!("unused linear value of type '{ty_s}' in match arm must be consumed"),
                            );
                        }
                    }
                }
            }

            if !arm_state.diverged {
                self.pop_scope_and_check(&mut arm_state, arm.span, "leaving 'match' arm");
                match &mut merged_arm_state {
                    None => merged_arm_state = Some(arm_state),
                    Some(prev) => self.join_two_states(prev, &arm_state, span, "'match'"),
                }
            } else {
                self.scopes.pop();
            }
        }

        match merged_arm_state {
            Some(ms) => *state = ms,
            None => state.diverged = true,
        }
    }

    fn check_linear_match_patterns(
        &mut self,
        enum_idx: usize,
        arms: &[MatchArm],
        resolved: Option<&ResolvedMatch>,
    ) {
        let mut covered_variants: HashSet<SymbolId> = HashSet::new();
        let en = &self.ctx.enums[enum_idx];
        let linear_variants: Vec<(SymbolId, Ty)> = en
            .variant_payloads
            .iter()
            .filter(|(_, pt)| self.is_linear_ty(pt))
            .map(|(&s, pt)| (s, pt.clone()))
            .collect();
        if linear_variants.is_empty() {
            return;
        }
        let ename = en
            .mono_name
            .clone()
            .unwrap_or_else(|| self.ctx.interner.resolve(en.name).to_owned());

        for (i, arm) in arms.iter().enumerate() {
            let has_binding = resolved.is_some_and(|rm| rm.arms[i].binding.is_some());
            for pat in &arm.patterns {
                match pat {
                    Pattern::EnumVariant { member, span, .. } => {
                        covered_variants.insert(*member);
                        if let Some((_, pty)) = linear_variants.iter().find(|(s, _)| s == member)
                            && !has_binding
                        {
                            let vname = self.ctx.interner.resolve(*member).to_owned();
                            let ty_s = self.display_ty(pty);
                            self.ctx.diags.error(
                                "E0704",
                                *span,
                                format!(
                                    "match pattern '{ename}::{vname}' discards linear payload of type '{ty_s}' without consuming it"
                                ),
                            );
                        }
                    }
                    Pattern::Wildcard(wspan) => {
                        for (vsym, pty) in &linear_variants {
                            if !covered_variants.contains(vsym) {
                                let vname = self.ctx.interner.resolve(*vsym).to_owned();
                                let ty_s = self.display_ty(pty);
                                self.ctx.diags.error(
                                    "E0704",
                                    *wspan,
                                    format!(
                                        "wildcard '_' matches '{ename}::{vname}' and discards its linear payload of type '{ty_s}'"
                                    ),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn is_place_expr(&self, id: ExprId) -> bool {
        match &self.ctx.ast.expr(id).kind {
            ExprKind::Ident(_) => matches!(
                self.ctx.expr_res.get(id.0 as usize),
                Some(ExprResolution::None | ExprResolution::Static(_))
            ),
            ExprKind::Field { base, .. } => {
                matches!(self.expr_ty(*base), Ty::Ptr { .. }) || self.is_place_expr(*base)
            }
            ExprKind::Unary {
                op: UnaryOp::Deref, ..
            }
            | ExprKind::Index { .. } => true,
            _ => false,
        }
    }

    fn move_local_var(&mut self, sym: SymbolId, span: Span, state: &mut FlowState) {
        if let Some(vid) = self.lookup_var(sym)
            && self.vars[vid].is_linear
        {
            state.ensure_len(self.vars.len());
            match state.vars[vid] {
                LinState::Live => {
                    state.vars[vid] = LinState::Moved(span);
                }
                LinState::Moved(_) => {
                    let vname = self.ctx.interner.resolve(sym).to_owned();
                    self.ctx.diags.error(
                        "E0703",
                        span,
                        format!("use of moved linear variable '{vname}'"),
                    );
                }
                LinState::Deferred(_) => {
                    let vname = self.ctx.interner.resolve(sym).to_owned();
                    self.ctx.diags.push(
                        Diagnostic::error(
                            "E0703",
                            span,
                            format!(
                                "cannot move linear variable '{vname}': already scheduled for consumption by 'defer'"
                            ),
                        )
                        .with_note("you may still borrow it with '&' / '&mut' or '&self' / '&mut self' methods before scope exit"),
                    );
                }
            }
        }
    }

    fn borrow_local_var(&mut self, sym: SymbolId, span: Span, state: &mut FlowState) {
        if let Some(vid) = self.lookup_var(sym)
            && self.vars[vid].is_linear
        {
            state.ensure_len(self.vars.len());
            match state.vars[vid] {
                LinState::Live | LinState::Deferred(_) => {
                    if let Some((cutoff, ref mut borrows)) = self.defer_borrow_sink
                        && vid < cutoff
                    {
                        borrows.push(vid);
                    }
                }
                LinState::Moved(_) => {
                    let vname = self.ctx.interner.resolve(sym).to_owned();
                    self.ctx.diags.error(
                        "E0703",
                        span,
                        format!("use of moved linear variable '{vname}'"),
                    );
                }
            }
        }
    }

    /// Borrows an expression as a place (does NOT move a linear local, checks it is live/deferred).
    /// If the expression is a temporary rvalue of linear type, emits E0704 (would leak temporary).
    fn borrow_place_expr(&mut self, id: ExprId, state: &mut FlowState) {
        let node = self.ctx.ast.expr(id);
        let span = node.span;
        match &node.kind {
            ExprKind::Ident(sym) => {
                if matches!(
                    self.ctx.expr_res.get(id.0 as usize),
                    Some(ExprResolution::None)
                ) {
                    self.borrow_local_var(*sym, span, state);
                }
            }
            ExprKind::Field { base, .. } => {
                if matches!(self.expr_ty(*base), Ty::Ptr { .. }) {
                    self.check_expr_value(*base, state);
                } else {
                    self.borrow_place_expr(*base, state);
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr,
            } => {
                self.check_expr_value(*expr, state);
            }
            ExprKind::Index { base, index } => {
                if matches!(self.expr_ty(*base), Ty::Ptr { .. } | Ty::Slice { .. }) {
                    self.check_expr_value(*base, state);
                } else {
                    self.borrow_place_expr(*base, state);
                }
                self.check_expr_value(*index, state);
            }
            ExprKind::Slice { base, start, end } => {
                if matches!(self.expr_ty(*base), Ty::Ptr { .. } | Ty::Slice { .. }) {
                    self.check_expr_value(*base, state);
                } else {
                    self.borrow_place_expr(*base, state);
                }
                if let Some(s) = start {
                    self.check_expr_value(*s, state);
                }
                if let Some(e) = end {
                    self.check_expr_value(*e, state);
                }
            }
            _ => {
                // Temporary rvalue in borrow context (e.g. `alloc_frame().paddr()` or `alloc_frame().paddr`).
                self.check_expr_value(id, state);
                let ty = self.expr_ty(id);
                if !state.diverged && self.is_linear_ty(&ty) {
                    let ty_s = self.display_ty(&ty);
                    self.ctx.diags.push(
                        Diagnostic::error(
                            "E0704",
                            span,
                            format!(
                                "cannot borrow temporary linear value of type '{ty_s}' without consuming it"
                            ),
                        )
                        .with_note("bind the value to a local variable first so it can be consumed later"),
                    );
                }
            }
        }
    }

    /// Evaluates an expression in value (move) context.
    fn check_expr_value(&mut self, id: ExprId, state: &mut FlowState) {
        if state.diverged {
            return;
        }
        let node = self.ctx.ast.expr(id);
        let span = node.span;
        match &node.kind {
            ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::StrLit(_)
            | ExprKind::SizeOf(_)
            | ExprKind::AlignOf(_)
            | ExprKind::OffsetOf { .. }
            | ExprKind::Path { .. } => {}
            ExprKind::Ident(sym) => {
                if matches!(
                    self.ctx.expr_res.get(id.0 as usize),
                    Some(ExprResolution::None)
                ) {
                    self.move_local_var(*sym, span, state);
                }
            }
            ExprKind::Field { base, field, .. } => {
                let res = self.ctx.expr_res.get(id.0 as usize).cloned();
                match res {
                    Some(
                        ExprResolution::MmioRead { loc, .. }
                        | ExprResolution::MmioBitfieldRead { loc, .. },
                    ) => {
                        if let crate::sema::MmioBase::Dynamic(e) = loc.base {
                            self.check_expr_value(e, state);
                        }
                        if let Some((idx_e, _, _)) = loc.index {
                            self.check_expr_value(idx_e, state);
                        }
                    }
                    _ => {
                        let fty = self.expr_ty(id);
                        if self.is_linear_ty(&fty) {
                            // Moving a linear field out of a struct would partially move it.
                            if self.is_place_expr(*base) {
                                self.borrow_place_expr(*base, state);
                            } else {
                                self.check_expr_value(*base, state);
                            }
                            let fname = self.ctx.interner.resolve(*field).to_owned();
                            let bty = self.display_ty(&self.expr_ty(*base));
                            self.ctx.diags.push(
                                Diagnostic::error(
                                    "E0707",
                                    span,
                                    format!(
                                        "cannot move linear field '{fname}' out of '{bty}'"
                                    ),
                                )
                                .with_note(
                                    "destructure the struct with 'let StructName { ... } = value;' to unpack linear fields",
                                ),
                            );
                        } else {
                            // Reading a non-linear field only borrows the base place.
                            self.borrow_place_expr(*base, state);
                        }
                    }
                }
            }
            ExprKind::Index { base, index } => {
                let elem_ty = self.expr_ty(id);
                if matches!(self.expr_ty(*base), Ty::Ptr { .. } | Ty::Slice { .. }) {
                    self.check_expr_value(*base, state);
                } else {
                    self.borrow_place_expr(*base, state);
                }
                self.check_expr_value(*index, state);
                if self.is_linear_ty(&elem_ty) {
                    let ty_s = self.display_ty(&elem_ty);
                    self.ctx.diags.error(
                        "E0707",
                        span,
                        format!("cannot move linear value of type '{ty_s}' out of indexed place"),
                    );
                }
            }
            ExprKind::Slice { base, start, end } => {
                if matches!(self.expr_ty(*base), Ty::Ptr { .. } | Ty::Slice { .. }) {
                    self.check_expr_value(*base, state);
                } else {
                    self.borrow_place_expr(*base, state);
                }
                if let Some(s) = start {
                    self.check_expr_value(*s, state);
                }
                if let Some(e) = end {
                    self.check_expr_value(*e, state);
                }
            }
            ExprKind::MmioAt { addr, .. } => {
                self.check_expr_value(*addr, state);
            }
            ExprKind::Unary { op, expr } => match op {
                UnaryOp::AddrOf | UnaryOp::AddrOfMut => {
                    self.borrow_place_expr(*expr, state);
                }
                UnaryOp::Deref => {
                    self.check_expr_value(*expr, state);
                    let ty = self.expr_ty(id);
                    if self.is_linear_ty(&ty) {
                        let ty_s = self.display_ty(&ty);
                        self.ctx.diags.error(
                            "E0707",
                            span,
                            format!(
                                "cannot move linear value of type '{ty_s}' out of pointer dereference"
                            ),
                        );
                    }
                }
                UnaryOp::Not | UnaryOp::Neg | UnaryOp::BitNot => {
                    self.check_expr_value(*expr, state);
                }
            },
            ExprKind::Binary { op, lhs, rhs } => {
                if matches!(op, BinaryOp::And | BinaryOp::Or) {
                    self.check_expr_value(*lhs, state);
                    if state.diverged {
                        return;
                    }
                    let mut rhs_state = state.clone();
                    self.check_expr_value(*rhs, &mut rhs_state);
                    if !rhs_state.diverged {
                        let op_name = if *op == BinaryOp::And { "'&&'" } else { "'||'" };
                        self.join_two_states(state, &rhs_state, span, op_name);
                    }
                } else {
                    self.check_expr_value(*lhs, state);
                    self.check_expr_value(*rhs, state);
                }
            }
            ExprKind::Cast { expr, .. } => {
                self.check_expr_value(*expr, state);
            }
            ExprKind::Try(inner) => {
                self.check_expr_value(*inner, state);
                if state.diverged {
                    return;
                }
                // On the Err/None early-return path, unwind all active scopes & defers.
                let mut err_state = state.clone();
                self.unwind_scopes_to(0, &mut err_state, span, "early return via '?'");
            }
            ExprKind::Call { args, .. } | ExprKind::PathCall { args, .. } => {
                for &a in args {
                    self.check_expr_value(a, state);
                }
            }
            ExprKind::NsCall {
                ns, ns_span, args, ..
            } => {
                let res = self.ctx.expr_res.get(id.0 as usize).cloned();
                match res {
                    Some(ExprResolution::ImplMethodCall { fn_id, .. }) => {
                        let recv_kind = self
                            .ctx
                            .method_receivers
                            .get(&fn_id)
                            .copied()
                            .unwrap_or(MethodReceiver::None);
                        let is_ptr = self
                            .lookup_var(*ns)
                            .is_some_and(|vid| matches!(self.vars[vid].ty, Ty::Ptr { .. }));
                        if !is_ptr {
                            match recv_kind {
                                MethodReceiver::Value => {
                                    self.move_local_var(*ns, *ns_span, state);
                                }
                                MethodReceiver::RefConst | MethodReceiver::RefMut => {
                                    self.borrow_local_var(*ns, *ns_span, state);
                                }
                                MethodReceiver::None => {}
                            }
                        }
                    }
                    Some(
                        ExprResolution::IndirectCall { .. }
                        | ExprResolution::MaybeUninitMethod { .. }
                        | ExprResolution::AtomicOp { .. },
                    ) => {
                        self.borrow_local_var(*ns, *ns_span, state);
                    }
                    _ => {}
                }
                for &a in args {
                    self.check_expr_value(a, state);
                }
            }
            ExprKind::IndirectCall { callee, args } => {
                self.check_expr_value(*callee, state);
                for &a in args {
                    self.check_expr_value(a, state);
                }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                let res = self.ctx.expr_res.get(id.0 as usize).cloned();
                match res {
                    Some(ExprResolution::ImplMethodCall { fn_id, .. }) => {
                        let recv_kind = self
                            .ctx
                            .method_receivers
                            .get(&fn_id)
                            .copied()
                            .unwrap_or(MethodReceiver::None);
                        let is_ptr = matches!(self.expr_ty(*receiver), Ty::Ptr { .. });
                        if is_ptr {
                            self.check_expr_value(*receiver, state);
                        } else {
                            match recv_kind {
                                MethodReceiver::Value => {
                                    self.check_expr_value(*receiver, state);
                                }
                                MethodReceiver::RefConst | MethodReceiver::RefMut => {
                                    self.borrow_place_expr(*receiver, state);
                                }
                                MethodReceiver::None => {
                                    self.check_expr_value(*receiver, state);
                                }
                            }
                        }
                    }
                    Some(
                        ExprResolution::AtomicOp { .. }
                        | ExprResolution::MaybeUninitMethod { .. }
                        | ExprResolution::IndirectCall { .. },
                    ) => {
                        self.borrow_place_expr(*receiver, state);
                    }
                    _ => {
                        self.check_expr_value(*receiver, state);
                    }
                }
                for &a in args {
                    self.check_expr_value(a, state);
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for &(_, _, fexpr) in fields {
                    self.check_expr_value(fexpr, state);
                }
            }
            ExprKind::ArrayLit(elems) => {
                for &e in elems {
                    self.check_expr_value(e, state);
                }
            }
            ExprKind::ArrayRepeat { value, len } => {
                self.check_expr_value(*value, state);
                self.check_expr_value(*len, state);
            }
            ExprKind::If {
                cond,
                then_stmts,
                then_tail,
                else_branch,
            } => {
                self.check_if_expr(
                    *cond,
                    then_stmts,
                    *then_tail,
                    else_branch.as_ref(),
                    span,
                    state,
                );
            }
            ExprKind::Match { scrutinee, arms } => {
                let resolved = self.ctx.match_exprs.get(&id).cloned();
                self.check_match(*scrutinee, arms, resolved.as_ref(), true, span, state);
            }
        }
        if self.expr_ty(id) == Ty::Never {
            state.diverged = true;
        }
    }

    fn check_if_expr(
        &mut self,
        cond: ExprId,
        then_stmts: &[StmtId],
        then_tail: Option<ExprId>,
        else_branch: Option<&IfElseExpr>,
        span: Span,
        state: &mut FlowState,
    ) {
        self.check_expr_value(cond, state);
        if state.diverged {
            return;
        }

        let mut then_state = state.clone();
        self.push_scope();
        self.check_stmts(then_stmts, &mut then_state);
        if !then_state.diverged
            && let Some(t) = then_tail
        {
            self.check_expr_value(t, &mut then_state);
            if self.expr_ty(t) == Ty::Never {
                then_state.diverged = true;
            }
        }
        if !then_state.diverged {
            self.pop_scope_and_check(&mut then_state, span, "leaving 'if' branch");
        } else {
            self.scopes.pop();
        }

        let mut else_state = state.clone();
        match else_branch {
            Some(IfElseExpr::Block { stmts, tail }) => {
                self.push_scope();
                self.check_stmts(stmts, &mut else_state);
                if !else_state.diverged
                    && let Some(t) = tail
                {
                    self.check_expr_value(*t, &mut else_state);
                    if self.expr_ty(*t) == Ty::Never {
                        else_state.diverged = true;
                    }
                }
                if !else_state.diverged {
                    self.pop_scope_and_check(&mut else_state, span, "leaving 'else' branch");
                } else {
                    self.scopes.pop();
                }
            }
            Some(IfElseExpr::If(nested_id)) => {
                self.check_expr_value(*nested_id, &mut else_state);
                if self.expr_ty(*nested_id) == Ty::Never {
                    else_state.diverged = true;
                }
            }
            None => {}
        }

        self.merge_branch_states(state, then_state, else_state, span, "'if'");
    }
}

fn states_compatible(a: LinState, b: LinState) -> bool {
    matches!(
        (a, b),
        (LinState::Live, LinState::Live)
            | (LinState::Moved(_), LinState::Moved(_))
            | (LinState::Deferred(_), LinState::Deferred(_))
    )
}
