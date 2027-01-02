use crate::diag::Span;
use crate::intern::SymbolId;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExprId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StmtId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModuleId(pub u32);

#[derive(Debug, Clone)]
pub struct ModuleImport {
    pub alias: Option<SymbolId>,
    pub alias_span: Option<Span>,
    pub target: ModuleId,
}

#[derive(Debug, Default)]
pub struct Ast {
    pub items: Vec<Item>,
    pub item_modules: Vec<ModuleId>,
    pub module_names: Vec<String>,
    pub module_imports: Vec<Vec<ModuleImport>>,
    pub exprs: Vec<ExprNode>,
    pub stmts: Vec<StmtNode>,
    pub types: Vec<TypeNode>,
}

impl Ast {
    pub fn new() -> Self {
        let mut ast = Self::default();
        ast.module_names.push("root".into());
        ast.module_imports.push(Vec::new());
        ast
    }

    pub fn add_module(&mut self, name: String) -> ModuleId {
        let id = ModuleId(self.module_names.len() as u32);
        self.module_names.push(name);
        self.module_imports.push(Vec::new());
        id
    }

    pub fn push_item(&mut self, module: ModuleId, item: Item) {
        self.items.push(item);
        self.item_modules.push(module);
    }

    pub fn alloc_expr(&mut self, kind: ExprKind, span: Span) -> ExprId {
        let id = ExprId(self.exprs.len() as u32);
        self.exprs.push(ExprNode { kind, span });
        id
    }

    pub fn alloc_stmt(&mut self, kind: StmtKind, span: Span) -> StmtId {
        let id = StmtId(self.stmts.len() as u32);
        self.stmts.push(StmtNode { kind, span });
        id
    }

    pub fn alloc_type(&mut self, kind: TypeKind, span: Span) -> TypeId {
        let id = TypeId(self.types.len() as u32);
        self.types.push(TypeNode { kind, span });
        id
    }

    pub fn expr(&self, id: ExprId) -> &ExprNode {
        &self.exprs[id.0 as usize]
    }

    pub fn stmt(&self, id: StmtId) -> &StmtNode {
        &self.stmts[id.0 as usize]
    }

    pub fn ty(&self, id: TypeId) -> &TypeNode {
        &self.types[id.0 as usize]
    }

    pub fn clone_type(&mut self, id: TypeId) -> TypeId {
        let node = self.types[id.0 as usize].clone();
        let kind = match node.kind {
            TypeKind::Named(s) => TypeKind::Named(s),
            TypeKind::Qualified {
                ns,
                ns_span,
                name,
                name_span,
            } => TypeKind::Qualified {
                ns,
                ns_span,
                name,
                name_span,
            },
            TypeKind::Generic {
                ns,
                name,
                name_span,
                args,
            } => {
                let args = args.iter().map(|a| self.clone_generic_arg(a)).collect();
                TypeKind::Generic {
                    ns,
                    name,
                    name_span,
                    args,
                }
            }
            TypeKind::Unit => TypeKind::Unit,
            TypeKind::Never => TypeKind::Never,
            TypeKind::Slice {
                mutable,
                volatile,
                elem,
            } => TypeKind::Slice {
                mutable,
                volatile,
                elem: self.clone_type(elem),
            },
            TypeKind::Array { elem, len } => TypeKind::Array {
                elem: self.clone_type(elem),
                len: self.clone_expr(len),
            },
            TypeKind::Ptr {
                mutable,
                volatile,
                elem,
            } => TypeKind::Ptr {
                mutable,
                volatile,
                elem: self.clone_type(elem),
            },
            TypeKind::FnPtr {
                effects,
                is_extern_c,
                max_stack,
                params,
                ret_ty,
            } => TypeKind::FnPtr {
                effects,
                is_extern_c,
                max_stack,
                params: params.iter().map(|&t| self.clone_type(t)).collect(),
                ret_ty: ret_ty.map(|t| self.clone_type(t)),
            },
            TypeKind::SelfVal => TypeKind::SelfVal,
            TypeKind::SelfRef { mutable } => TypeKind::SelfRef { mutable },
        };
        self.alloc_type(kind, node.span)
    }

    pub fn clone_generic_arg(&mut self, arg: &GenericArg) -> GenericArg {
        match arg {
            GenericArg::Type(tid) => GenericArg::Type(self.clone_type(*tid)),
            GenericArg::Const(eid) => GenericArg::Const(self.clone_expr(*eid)),
        }
    }

    pub fn clone_match_arm(&mut self, arm: &MatchArm) -> MatchArm {
        let body = match &arm.body {
            MatchBody::Expr(e) => MatchBody::Expr(self.clone_expr(*e)),
            MatchBody::Block { stmts, tail } => MatchBody::Block {
                stmts: stmts.iter().map(|&s| self.clone_stmt(s)).collect(),
                tail: tail.map(|e| self.clone_expr(e)),
            },
        };
        MatchArm {
            patterns: arm.patterns.clone(),
            body,
            span: arm.span,
        }
    }

    pub fn clone_if_else(&mut self, branch: &IfElseExpr) -> IfElseExpr {
        match branch {
            IfElseExpr::Block { stmts, tail } => IfElseExpr::Block {
                stmts: stmts.iter().map(|&s| self.clone_stmt(s)).collect(),
                tail: tail.map(|e| self.clone_expr(e)),
            },
            IfElseExpr::If(e) => IfElseExpr::If(self.clone_expr(*e)),
        }
    }

    pub fn clone_stmt(&mut self, id: StmtId) -> StmtId {
        let node = self.stmts[id.0 as usize].clone();
        let kind = match node.kind {
            StmtKind::Let {
                name,
                name_span,
                mutable,
                ty,
                init,
            } => StmtKind::Let {
                name,
                name_span,
                mutable,
                ty: ty.map(|t| self.clone_type(t)),
                init: self.clone_expr(init),
            },
            StmtKind::LetDestructure {
                ns,
                name,
                name_span,
                fields,
                init,
            } => StmtKind::LetDestructure {
                ns,
                name,
                name_span,
                fields,
                init: self.clone_expr(init),
            },
            StmtKind::Assign { target, op, value } => StmtKind::Assign {
                target: self.clone_expr(target),
                op,
                value: self.clone_expr(value),
            },
            StmtKind::Expr(e) => StmtKind::Expr(self.clone_expr(e)),
            StmtKind::Return(e) => StmtKind::Return(e.map(|x| self.clone_expr(x))),
            StmtKind::Wait { cond, timeout } => StmtKind::Wait {
                cond: self.clone_expr(cond),
                timeout: timeout.map(|(t, body)| {
                    (
                        self.clone_expr(t),
                        body.iter().map(|&s| self.clone_stmt(s)).collect(),
                    )
                }),
            },
            StmtKind::Critical { body } => StmtKind::Critical {
                body: body.iter().map(|&s| self.clone_stmt(s)).collect(),
            },
            StmtKind::EffectScope {
                provides,
                forbids,
                body,
            } => StmtKind::EffectScope {
                provides,
                forbids,
                body: body.iter().map(|&s| self.clone_stmt(s)).collect(),
            },
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => StmtKind::If {
                cond: self.clone_expr(cond),
                then_body: then_body.iter().map(|&s| self.clone_stmt(s)).collect(),
                else_body: else_body.map(|b| b.iter().map(|&s| self.clone_stmt(s)).collect()),
            },
            StmtKind::Match { scrutinee, arms } => StmtKind::Match {
                scrutinee: self.clone_expr(scrutinee),
                arms: arms.iter().map(|a| self.clone_match_arm(a)).collect(),
            },
            StmtKind::While { cond, body } => StmtKind::While {
                cond: self.clone_expr(cond),
                body: body.iter().map(|&s| self.clone_stmt(s)).collect(),
            },
            StmtKind::Loop { body } => StmtKind::Loop {
                body: body.iter().map(|&s| self.clone_stmt(s)).collect(),
            },
            StmtKind::For {
                var,
                var_span,
                iter,
                body,
            } => StmtKind::For {
                var,
                var_span,
                iter: self.clone_expr(iter),
                body: body.iter().map(|&s| self.clone_stmt(s)).collect(),
            },
            StmtKind::ForRange {
                var,
                var_span,
                start,
                end,
                inclusive,
                body,
            } => StmtKind::ForRange {
                var,
                var_span,
                start: self.clone_expr(start),
                end: self.clone_expr(end),
                inclusive,
                body: body.iter().map(|&s| self.clone_stmt(s)).collect(),
            },
            StmtKind::Defer { body } => StmtKind::Defer {
                body: body.iter().map(|&s| self.clone_stmt(s)).collect(),
            },
            StmtKind::Break => StmtKind::Break,
            StmtKind::Continue => StmtKind::Continue,
            StmtKind::StaticAssert { cond, message } => StmtKind::StaticAssert {
                cond: self.clone_expr(cond),
                message,
            },
            StmtKind::Asm {
                template,
                operands,
                clobbers,
                options,
            } => StmtKind::Asm {
                template,
                operands: operands
                    .into_iter()
                    .map(|op| AsmOperand {
                        name: op.name,
                        kind: op.kind,
                        reg: op.reg,
                        expr: self.clone_expr(op.expr),
                        span: op.span,
                    })
                    .collect(),
                clobbers,
                options,
            },
        };
        self.alloc_stmt(kind, node.span)
    }

    pub fn clone_expr(&mut self, id: ExprId) -> ExprId {
        let node = self.exprs[id.0 as usize].clone();
        let kind = match node.kind {
            ExprKind::IntLit(v) => ExprKind::IntLit(v),
            ExprKind::FloatLit(v) => ExprKind::FloatLit(v),
            ExprKind::BoolLit(b) => ExprKind::BoolLit(b),
            ExprKind::StrLit(s) => ExprKind::StrLit(s),
            ExprKind::Ident(s) => ExprKind::Ident(s),
            ExprKind::Field {
                base,
                field,
                field_span,
            } => ExprKind::Field {
                base: self.clone_expr(base),
                field,
                field_span,
            },
            ExprKind::Index { base, index } => ExprKind::Index {
                base: self.clone_expr(base),
                index: self.clone_expr(index),
            },
            ExprKind::Slice { base, start, end } => ExprKind::Slice {
                base: self.clone_expr(base),
                start: start.map(|e| self.clone_expr(e)),
                end: end.map(|e| self.clone_expr(e)),
            },
            ExprKind::MmioAt {
                ns,
                name,
                name_span,
                addr,
            } => ExprKind::MmioAt {
                ns,
                name,
                name_span,
                addr: self.clone_expr(addr),
            },
            ExprKind::Match { scrutinee, arms } => ExprKind::Match {
                scrutinee: self.clone_expr(scrutinee),
                arms: arms.iter().map(|a| self.clone_match_arm(a)).collect(),
            },
            ExprKind::If {
                cond,
                then_stmts,
                then_tail,
                else_branch,
            } => ExprKind::If {
                cond: self.clone_expr(cond),
                then_stmts: then_stmts.iter().map(|&s| self.clone_stmt(s)).collect(),
                then_tail: then_tail.map(|e| self.clone_expr(e)),
                else_branch: else_branch.as_ref().map(|b| self.clone_if_else(b)),
            },
            ExprKind::Call {
                callee,
                callee_span,
                generic_args,
                args,
            } => ExprKind::Call {
                callee,
                callee_span,
                generic_args: generic_args
                    .iter()
                    .map(|a| self.clone_generic_arg(a))
                    .collect(),
                args: args.iter().map(|&e| self.clone_expr(e)).collect(),
            },
            ExprKind::NsCall {
                ns,
                ns_span,
                callee,
                callee_span,
                generic_args,
                args,
            } => ExprKind::NsCall {
                ns,
                ns_span,
                callee,
                callee_span,
                generic_args: generic_args
                    .iter()
                    .map(|a| self.clone_generic_arg(a))
                    .collect(),
                args: args.iter().map(|&e| self.clone_expr(e)).collect(),
            },
            ExprKind::MethodCall {
                receiver,
                method,
                method_span,
                generic_args,
                args,
            } => ExprKind::MethodCall {
                receiver: self.clone_expr(receiver),
                method,
                method_span,
                generic_args: generic_args
                    .iter()
                    .map(|a| self.clone_generic_arg(a))
                    .collect(),
                args: args.iter().map(|&e| self.clone_expr(e)).collect(),
            },
            ExprKind::IndirectCall { callee, args } => ExprKind::IndirectCall {
                callee: self.clone_expr(callee),
                args: args.iter().map(|&e| self.clone_expr(e)).collect(),
            },
            ExprKind::Unary { op, expr } => ExprKind::Unary {
                op,
                expr: self.clone_expr(expr),
            },
            ExprKind::Binary { op, lhs, rhs } => ExprKind::Binary {
                op,
                lhs: self.clone_expr(lhs),
                rhs: self.clone_expr(rhs),
            },
            ExprKind::Cast { expr, ty } => ExprKind::Cast {
                expr: self.clone_expr(expr),
                ty: self.clone_type(ty),
            },
            ExprKind::Try(expr) => ExprKind::Try(self.clone_expr(expr)),
            ExprKind::Path {
                ns,
                base,
                base_span,
                base_generic_args,
                member,
                member_span,
            } => ExprKind::Path {
                ns,
                base,
                base_span,
                base_generic_args: base_generic_args
                    .iter()
                    .map(|a| self.clone_generic_arg(a))
                    .collect(),
                member,
                member_span,
            },
            ExprKind::PathCall {
                ns,
                base,
                base_span,
                base_generic_args,
                member,
                member_span,
                member_generic_args,
                args,
            } => ExprKind::PathCall {
                ns,
                base,
                base_span,
                base_generic_args: base_generic_args
                    .iter()
                    .map(|a| self.clone_generic_arg(a))
                    .collect(),
                member,
                member_span,
                member_generic_args: member_generic_args
                    .iter()
                    .map(|a| self.clone_generic_arg(a))
                    .collect(),
                args: args.iter().map(|&e| self.clone_expr(e)).collect(),
            },
            ExprKind::StructLit {
                ns,
                name,
                name_span,
                generic_args,
                fields,
            } => ExprKind::StructLit {
                ns,
                name,
                name_span,
                generic_args: generic_args
                    .iter()
                    .map(|a| self.clone_generic_arg(a))
                    .collect(),
                fields: fields
                    .into_iter()
                    .map(|(s, sp, e)| (s, sp, self.clone_expr(e)))
                    .collect(),
            },
            ExprKind::ArrayLit(elems) => {
                ExprKind::ArrayLit(elems.iter().map(|&e| self.clone_expr(e)).collect())
            }
            ExprKind::ArrayRepeat { value, len } => ExprKind::ArrayRepeat {
                value: self.clone_expr(value),
                len: self.clone_expr(len),
            },
            ExprKind::SizeOf(t) => ExprKind::SizeOf(self.clone_type(t)),
            ExprKind::AlignOf(t) => ExprKind::AlignOf(self.clone_type(t)),
            ExprKind::OffsetOf {
                ty,
                field,
                field_span,
            } => ExprKind::OffsetOf {
                ty: self.clone_type(ty),
                field,
                field_span,
            },
        };
        self.alloc_expr(kind, node.span)
    }

    pub fn clone_fn_decl(&mut self, orig: &FnDecl) -> FnDecl {
        let params = orig
            .params
            .iter()
            .map(|p| Param {
                name: p.name,
                name_span: p.name_span,
                ty: self.clone_type(p.ty),
                span: p.span,
            })
            .collect();
        let ret_ty = orig.ret_ty.map(|t| self.clone_type(t));
        let body = orig.body.iter().map(|&s| self.clone_stmt(s)).collect();
        FnDecl {
            attrs: orig.attrs.clone(),
            exported: orig.exported,
            is_const: orig.is_const,
            is_extern: orig.is_extern,
            name: orig.name,
            name_span: orig.name_span,
            generic_params: Vec::new(),
            params,
            ret_ty,
            body,
            span: orig.span,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenericParamKind {
    Type,
    ConstUsize,
}

#[derive(Debug, Clone)]
pub struct GenericParam {
    pub name: SymbolId,
    pub name_span: Span,
    pub kind: GenericParamKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum GenericArg {
    Type(TypeId),
    Const(ExprId),
}

#[derive(Debug, Clone)]
pub enum Item {
    Mmio(MmioDecl),
    Fn(FnDecl),
    Const(ConstDecl),
    Static(StaticDecl),
    ExternSymbol(ExternSymbolDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Impl(ImplDecl),
    TypeAlias(TypeAliasDecl),
    StaticAssert(StaticAssertDecl),
    Import(ImportDecl),
}

#[derive(Debug, Clone)]
pub struct ExternSymbolDecl {
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypeAliasDecl {
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub generic_params: Vec<GenericParam>,
    pub ty: TypeId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StaticAssertDecl {
    pub cond: ExprId,
    pub message: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StaticDecl {
    pub attrs: Vec<Attr>,
    pub exported: bool,
    pub is_extern: bool,
    pub mutable: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub ty: TypeId,
    pub init: Option<ExprId>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ImportDecl {
    pub alias: Option<(SymbolId, Span)>,
    pub path: String,
    pub path_span: Span,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StructField {
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub ty: TypeId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StructDecl {
    pub attrs: Vec<Attr>,
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub generic_params: Vec<GenericParam>,
    pub fields: Vec<StructField>,
    pub bitfields: Vec<MmioBitfield>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumVariant {
    pub name: SymbolId,
    pub name_span: Span,
    pub payload: Option<TypeId>,
    pub value: Option<i128>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub attrs: Vec<Attr>,
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub generic_params: Vec<GenericParam>,
    pub backing_ty: Option<TypeId>,
    pub variants: Vec<EnumVariant>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ImplDecl {
    pub generic_params: Vec<GenericParam>,
    pub target: SymbolId,
    pub target_span: Span,
    pub target_args: Vec<GenericArg>,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmioAccess {
    Ro,
    Wo,
    Rw,
    W1c,
}

impl MmioAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            MmioAccess::Ro => "ro",
            MmioAccess::Wo => "wo",
            MmioAccess::Rw => "rw",
            MmioAccess::W1c => "w1c",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegWidth {
    U8,
    U16,
    U32,
    U64,
}

impl RegWidth {
    pub fn bits(self) -> u8 {
        match self {
            RegWidth::U8 => 8,
            RegWidth::U16 => 16,
            RegWidth::U32 => 32,
            RegWidth::U64 => 64,
        }
    }

    pub fn bytes(self) -> u64 {
        (self.bits() / 8) as u64
    }

    pub fn llvm_ty(self) -> &'static str {
        match self {
            RegWidth::U8 => "i8",
            RegWidth::U16 => "i16",
            RegWidth::U32 => "i32",
            RegWidth::U64 => "i64",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MmioDecl {
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub base_addr: Option<ExprId>,
    pub regs: Vec<MmioReg>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy)]
pub struct MmioArraySpec {
    pub len: u64,
    pub stride: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct MmioArrayExprSpec {
    pub len: ExprId,
    pub stride: Option<ExprId>,
}

#[derive(Debug, Clone)]
pub struct MmioReg {
    pub name: SymbolId,
    pub name_span: Span,
    pub access: MmioAccess,
    pub width: RegWidth,
    pub array: Option<MmioArrayExprSpec>,
    pub offset: ExprId,
    pub bitfields: Vec<MmioBitfield>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct MmioBitfield {
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub lo: u8,
    pub hi: u8,
    pub is_single_bit: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum AllowRule {
    Recursion { max_depth: Option<u64> },
    IrqRace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endianness {
    Little,
    Big,
}

impl Endianness {
    pub fn attr_name(self) -> &'static str {
        match self {
            Endianness::Little => "@little_endian",
            Endianness::Big => "@big_endian",
        }
    }
}

#[derive(Debug, Clone)]
pub enum AttrKind {
    Entry,
    Naked,
    Task { stack_bytes: u64 },
    Test { should_trap: bool },
    Irq { priority: u32, vector: Option<u32> },
    NoFp,
    IrqSafe,
    NoAlloc,
    Alloc,
    Effect(Vec<(String, Span)>),
    Forbid(Vec<(String, Span)>),
    Requires(Vec<(String, Span)>),
    Provides(Vec<(String, Span)>),
    PerCore,
    NoMangle,
    Allow(AllowRule),
    Section(String),
    Align(u64),
    Bitfield(RegWidth),
    Packed,
    Transparent,
    Linear,
    BigEndian,
    LittleEndian,
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub kind: AttrKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: SymbolId,
    pub name_span: Span,
    pub ty: TypeId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FnDecl {
    pub attrs: Vec<Attr>,
    pub exported: bool,
    pub is_const: bool,
    pub is_extern: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub generic_params: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret_ty: Option<TypeId>,
    pub body: Vec<StmtId>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ConstDecl {
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub ty: TypeId,
    pub init: ExprId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypeNode {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct FnPtrEffects {
    pub no_fp: bool,
    pub irq_safe: bool,
    pub no_alloc: bool,
    pub forbids: BTreeSet<String>,
    pub requires: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub enum TypeKind {
    Named(SymbolId),
    Qualified {
        ns: SymbolId,
        ns_span: Span,
        name: SymbolId,
        name_span: Span,
    },
    Generic {
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
        args: Vec<GenericArg>,
    },
    Unit,
    Never,
    Slice {
        mutable: bool,
        volatile: bool,
        elem: TypeId,
    },
    Array {
        elem: TypeId,
        len: ExprId,
    },
    Ptr {
        mutable: bool,
        volatile: bool,
        elem: TypeId,
    },
    FnPtr {
        effects: FnPtrEffects,
        is_extern_c: bool,
        max_stack: Option<u64>,
        params: Vec<TypeId>,
        ret_ty: Option<TypeId>,
    },
    SelfVal,
    SelfRef {
        mutable: bool,
    },
}

#[derive(Debug, Clone)]
pub struct StmtNode {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    WrapAddAssign,
    WrapSubAssign,
    WrapMulAssign,
    SatAddAssign,
    SatSubAssign,
    SatMulAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsmOperandKind {
    InReg,
    InImm,
    OutReg,
    LateOutReg,
    InOutReg,
}

#[derive(Debug, Clone)]
pub struct AsmOperand {
    pub name: Option<(SymbolId, Span)>,
    pub kind: AsmOperandKind,
    pub reg: Option<String>,
    pub expr: ExprId,
    pub span: Span,
}

#[derive(Debug, Clone, Copy)]
pub struct PatInt {
    pub neg: bool,
    pub val: u128,
}

#[derive(Debug, Clone)]
pub enum RangeBound {
    Int(PatInt, Span),
    Const {
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
        span: Span,
    },
}

impl RangeBound {
    pub fn span(&self) -> Span {
        match self {
            RangeBound::Int(_, s) | RangeBound::Const { span: s, .. } => *s,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Wildcard(Span),
    IntLit(PatInt, Span),
    BoolLit(bool, Span),
    Const {
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
        span: Span,
    },
    EnumVariant {
        ns: Option<(SymbolId, Span)>,
        base: SymbolId,
        base_span: Span,
        member: SymbolId,
        member_span: Span,
        binding: Option<(SymbolId, Span)>,
        span: Span,
    },
    Range {
        lo: RangeBound,
        hi: RangeBound,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub enum MatchBody {
    Expr(ExprId),
    Block {
        stmts: Vec<StmtId>,
        tail: Option<ExprId>,
    },
}

#[derive(Debug, Clone)]
pub struct MatchArm {
    pub patterns: Vec<Pattern>,
    pub body: MatchBody,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StructDestructureField {
    pub field: SymbolId,
    pub field_span: Span,
    /// `None` means discarded with `_`; `Some((binding_name, binding_span, mutable))`.
    pub binding: Option<(SymbolId, Span, bool)>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    Let {
        name: SymbolId,
        name_span: Span,
        mutable: bool,
        ty: Option<TypeId>,
        init: ExprId,
    },
    LetDestructure {
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
        fields: Vec<StructDestructureField>,
        init: ExprId,
    },
    Assign {
        target: ExprId,
        op: AssignOp,
        value: ExprId,
    },
    Expr(ExprId),
    Return(Option<ExprId>),
    Wait {
        cond: ExprId,
        timeout: Option<(ExprId, Vec<StmtId>)>,
    },
    Critical {
        body: Vec<StmtId>,
    },
    EffectScope {
        provides: Vec<(String, Span)>,
        forbids: Vec<(String, Span)>,
        body: Vec<StmtId>,
    },
    If {
        cond: ExprId,
        then_body: Vec<StmtId>,
        else_body: Option<Vec<StmtId>>,
    },
    Match {
        scrutinee: ExprId,
        arms: Vec<MatchArm>,
    },
    While {
        cond: ExprId,
        body: Vec<StmtId>,
    },
    Loop {
        body: Vec<StmtId>,
    },
    For {
        var: SymbolId,
        var_span: Span,
        iter: ExprId,
        body: Vec<StmtId>,
    },
    ForRange {
        var: SymbolId,
        var_span: Span,
        start: ExprId,
        end: ExprId,
        inclusive: bool,
        body: Vec<StmtId>,
    },
    Defer {
        body: Vec<StmtId>,
    },
    Break,
    Continue,
    StaticAssert {
        cond: ExprId,
        message: Option<String>,
    },
    Asm {
        template: String,
        operands: Vec<AsmOperand>,
        clobbers: Vec<(String, Span)>,
        options: Vec<(String, Span)>,
    },
}

#[derive(Debug, Clone)]
pub struct ExprNode {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
    BitNot,
    Deref,
    AddrOf,
    AddrOfMut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    WrapAdd,
    WrapSub,
    WrapMul,
    SatAdd,
    SatSub,
    SatMul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone)]
pub enum IfElseExpr {
    Block {
        stmts: Vec<StmtId>,
        tail: Option<ExprId>,
    },
    If(ExprId),
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    IntLit(u128),
    FloatLit(f64),
    BoolLit(bool),
    StrLit(Vec<u8>),
    Ident(SymbolId),
    Field {
        base: ExprId,
        field: SymbolId,
        field_span: Span,
    },
    Index {
        base: ExprId,
        index: ExprId,
    },
    Slice {
        base: ExprId,
        start: Option<ExprId>,
        end: Option<ExprId>,
    },
    MmioAt {
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
        addr: ExprId,
    },
    Match {
        scrutinee: ExprId,
        arms: Vec<MatchArm>,
    },
    If {
        cond: ExprId,
        then_stmts: Vec<StmtId>,
        then_tail: Option<ExprId>,
        else_branch: Option<IfElseExpr>,
    },
    Call {
        callee: SymbolId,
        callee_span: Span,
        generic_args: Vec<GenericArg>,
        args: Vec<ExprId>,
    },
    NsCall {
        ns: SymbolId,
        ns_span: Span,
        callee: SymbolId,
        callee_span: Span,
        generic_args: Vec<GenericArg>,
        args: Vec<ExprId>,
    },
    MethodCall {
        receiver: ExprId,
        method: SymbolId,
        method_span: Span,
        generic_args: Vec<GenericArg>,
        args: Vec<ExprId>,
    },
    IndirectCall {
        callee: ExprId,
        args: Vec<ExprId>,
    },
    Unary {
        op: UnaryOp,
        expr: ExprId,
    },
    Binary {
        op: BinaryOp,
        lhs: ExprId,
        rhs: ExprId,
    },
    Cast {
        expr: ExprId,
        ty: TypeId,
    },
    Try(ExprId),
    Path {
        ns: Option<(SymbolId, Span)>,
        base: SymbolId,
        base_span: Span,
        base_generic_args: Vec<GenericArg>,
        member: SymbolId,
        member_span: Span,
    },
    PathCall {
        ns: Option<(SymbolId, Span)>,
        base: SymbolId,
        base_span: Span,
        base_generic_args: Vec<GenericArg>,
        member: SymbolId,
        member_span: Span,
        member_generic_args: Vec<GenericArg>,
        args: Vec<ExprId>,
    },
    StructLit {
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
        generic_args: Vec<GenericArg>,
        fields: Vec<(SymbolId, Span, ExprId)>,
    },
    ArrayLit(Vec<ExprId>),
    ArrayRepeat {
        value: ExprId,
        len: ExprId,
    },
    SizeOf(TypeId),
    AlignOf(TypeId),
    OffsetOf {
        ty: TypeId,
        field: SymbolId,
        field_span: Span,
    },
}
