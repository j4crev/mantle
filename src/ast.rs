use crate::diag::Span;
use crate::intern::SymbolId;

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
    pub fields: Vec<StructField>,
    pub bitfields: Vec<MmioBitfield>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumVariant {
    pub name: SymbolId,
    pub name_span: Span,
    pub payload: Option<TypeId>,
    pub value: Option<u128>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub exported: bool,
    pub name: SymbolId,
    pub name_span: Span,
    pub backing_ty: Option<TypeId>,
    pub variants: Vec<EnumVariant>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ImplDecl {
    pub target: SymbolId,
    pub target_span: Span,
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
    Test { should_trap: bool },
    Irq { priority: u32, vector: Option<u32> },
    NoFp,
    IrqSafe,
    NoAlloc,
    NoMangle,
    Allow(AllowRule),
    Section(String),
    Align(u64),
    Bitfield(RegWidth),
    Packed,
    Transparent,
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
    pub is_extern: bool,
    pub name: SymbolId,
    pub name_span: Span,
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

#[derive(Debug, Clone)]
pub enum TypeKind {
    Named(SymbolId),
    Qualified {
        ns: SymbolId,
        ns_span: Span,
        name: SymbolId,
        name_span: Span,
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
    pub expr: ExprId,
    pub span: Span,
}

#[derive(Debug, Clone, Copy)]
pub struct PatInt {
    pub neg: bool,
    pub val: u128,
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Wildcard(Span),
    IntLit(PatInt, Span),
    BoolLit(bool, Span),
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
        lo: PatInt,
        hi: PatInt,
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
pub enum StmtKind {
    Let {
        name: SymbolId,
        name_span: Span,
        mutable: bool,
        ty: Option<TypeId>,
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
        args: Vec<ExprId>,
    },
    NsCall {
        ns: SymbolId,
        ns_span: Span,
        callee: SymbolId,
        callee_span: Span,
        args: Vec<ExprId>,
    },
    MethodCall {
        receiver: ExprId,
        method: SymbolId,
        method_span: Span,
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
    Path {
        ns: Option<(SymbolId, Span)>,
        base: SymbolId,
        base_span: Span,
        member: SymbolId,
        member_span: Span,
    },
    PathCall {
        ns: Option<(SymbolId, Span)>,
        base: SymbolId,
        base_span: Span,
        member: SymbolId,
        member_span: Span,
        args: Vec<ExprId>,
    },
    StructLit {
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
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
