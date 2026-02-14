//! Typed AST — The core data structures for all compiler stages.
//!
//! Unlike standard TS parsers that strip types, every node here
//! preserves its type annotation for downstream use.

use serde::Serialize;
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Top-level
// ---------------------------------------------------------------------------

/// A parsed TypeScript module with all type annotations preserved.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedModule {
    pub source_path: PathBuf,
    pub body: Vec<TypedStatement>,
}

// ---------------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypedStatement {
    VarDecl(TypedVarDecl),
    FnDecl(TypedFnDecl),
    ClassDecl(TypedClassDecl),
    InterfaceDecl(TypedInterfaceDecl),
    TypeAlias(TypedTypeAlias),
    ExprStmt(TypedExpr),
    Return(Option<TypedExpr>),
    If(TypedIfStmt),
    While(TypedWhileStmt),
    For(TypedForStmt),
    ForOf(TypedForOfStmt),
    Switch(TypedSwitchStmt),
    TryCatch(TypedTryCatchStmt),
    Throw(TypedExpr),
    Block(Vec<TypedStatement>),
    Import(TypedImport),
    Export(TypedExport),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedVarDecl {
    pub name: String,
    pub kind: VarKind,
    pub type_annotation: Option<TypeAnnotation>,
    pub init: Option<TypedExpr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum VarKind {
    Const,
    Let,
    Var,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedFnDecl {
    pub name: String,
    pub params: Vec<TypedParam>,
    pub return_type: Option<TypeAnnotation>,
    pub body: Vec<TypedStatement>,
    pub is_async: bool,
    pub type_params: Vec<TypeParam>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedParam {
    pub name: String,
    pub type_annotation: Option<TypeAnnotation>,
    pub default_value: Option<TypedExpr>,
    pub is_rest: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedInterfaceDecl {
    pub name: String,
    pub fields: Vec<TypedField>,
    pub type_params: Vec<TypeParam>,
    pub extends: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedClassDecl {
    pub name: String,
    pub super_class: Option<String>,
    pub constructor: Option<TypedFnDecl>,
    pub methods: Vec<TypedFnDecl>,
    pub properties: Vec<TypedClassProperty>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedClassProperty {
    pub name: String,
    pub type_annotation: Option<TypeAnnotation>,
    pub value: Option<TypedExpr>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedField {
    pub name: String,
    pub type_annotation: TypeAnnotation,
    pub optional: bool,
    pub readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedTypeAlias {
    pub name: String,
    pub type_params: Vec<TypeParam>,
    pub value: TypeAnnotation,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedIfStmt {
    pub condition: TypedExpr,
    pub then_branch: Vec<TypedStatement>,
    pub else_branch: Option<Vec<TypedStatement>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedWhileStmt {
    pub condition: TypedExpr,
    pub body: Vec<TypedStatement>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedForStmt {
    pub init: Option<Box<TypedStatement>>,
    pub condition: Option<TypedExpr>,
    pub update: Option<TypedExpr>,
    pub body: Vec<TypedStatement>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedForOfStmt {
    pub binding: String,
    pub iterable: TypedExpr,
    pub body: Vec<TypedStatement>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedSwitchStmt {
    pub discriminant: TypedExpr,
    pub cases: Vec<TypedSwitchCase>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedSwitchCase {
    /// None = default case
    pub test: Option<TypedExpr>,
    pub body: Vec<TypedStatement>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedTryCatchStmt {
    pub try_body: Vec<TypedStatement>,
    pub catch_param: Option<String>,
    pub catch_body: Vec<TypedStatement>,
    pub finally_body: Option<Vec<TypedStatement>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedImport {
    pub source: String,
    pub specifiers: Vec<ImportSpecifier>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ImportSpecifier {
    Named {
        local: String,
        imported: Option<String>,
    },
    Default(String),
    Namespace(String),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedExport {
    pub declaration: Option<Box<TypedStatement>>,
    pub default: bool,
}

// ---------------------------------------------------------------------------
// Type Annotations — the heart of TS-Aware
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypeAnnotation {
    /// number, string, boolean, null, undefined, void, never, any, unknown
    Primitive(PrimitiveType),
    /// A reference to a named type: Product, User, etc.
    Reference(String),
    /// Array<T> or T[]
    Array(Box<TypeAnnotation>),
    /// [string, number]
    Tuple(Vec<TypeAnnotation>),
    /// (x: number, y: string) => boolean
    Function(FnTypeAnnotation),
    /// string | number
    Union(Vec<TypeAnnotation>),
    /// A & B
    Intersection(Vec<TypeAnnotation>),
    /// Generic instantiation: Map<string, number>
    Generic(String, Vec<TypeAnnotation>),
    /// { name: string; price: number }  (inline object type)
    ObjectLiteral(Vec<TypedField>),
    /// Literal types: "hello", 42, true
    Literal(LiteralType),
    /// T (unresolved generic parameter)
    TypeParam(String),
    /// keyof T, typeof x
    TypeOperator(TypeOperatorKind, Box<TypeAnnotation>),
    /// Parenthesized type
    Paren(Box<TypeAnnotation>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PrimitiveType {
    Number,
    String,
    Boolean,
    Null,
    Undefined,
    Void,
    Never,
    Any,
    Unknown,
    BigInt,
    Symbol,
    Object,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FnTypeAnnotation {
    pub params: Vec<TypedParam>,
    pub return_type: Box<TypeAnnotation>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum LiteralType {
    String(String),
    Number(f64),
    Boolean(bool),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypeParam {
    pub name: String,
    pub constraint: Option<Box<TypeAnnotation>>,
    pub default: Option<Box<TypeAnnotation>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TypeOperatorKind {
    KeyOf,
    TypeOf,
    Readonly,
    Unique,
}

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypedExpr {
    /// 42, 3.14
    NumberLiteral(f64),
    /// "hello"
    StringLiteral(String),
    /// true / false
    BoolLiteral(bool),
    /// null
    Null,
    /// undefined
    Undefined,
    /// `Hello, ${name}!`
    TemplateLiteral(Vec<TemplatePart>),
    /// x, myVar, items
    Identifier(String),
    /// a + b, x === y
    BinaryOp {
        op: BinaryOperator,
        left: Box<TypedExpr>,
        right: Box<TypedExpr>,
    },
    /// !x, -y, typeof z
    UnaryOp {
        op: UnaryOperator,
        operand: Box<TypedExpr>,
    },
    /// x = 5, count += 1
    Assignment {
        op: AssignOperator,
        target: Box<TypedExpr>,
        value: Box<TypedExpr>,
    },
    /// obj.field
    MemberAccess {
        object: Box<TypedExpr>,
        property: String,
    },
    /// arr[0], map["key"]
    ComputedAccess {
        object: Box<TypedExpr>,
        index: Box<TypedExpr>,
    },
    /// fn(arg1, arg2)
    Call {
        callee: Box<TypedExpr>,
        args: Vec<TypedExpr>,
        type_args: Vec<TypeAnnotation>,
    },
    /// (x, y) => x + y
    ArrowFunction {
        params: Vec<TypedParam>,
        return_type: Option<TypeAnnotation>,
        body: ArrowBody,
        is_async: bool,
    },
    /// { a: 1, b: "hi" }
    ObjectLiteral(Vec<ObjectProperty>),
    /// [1, 2, 3]
    ArrayLiteral(Vec<TypedExpr>),
    /// condition ? then : else
    Conditional {
        condition: Box<TypedExpr>,
        consequent: Box<TypedExpr>,
        alternate: Box<TypedExpr>,
    },
    /// <View style={...}> ... </View>
    JSXElement(TypedJSXElement),
    /// <>...</>
    JSXFragment(Vec<TypedJSXChild>),
    /// ({ item }: { item: Product }) — destructured param
    ObjectPattern(Vec<ObjectPatternField>),
    /// expr as Type
    TypeAssertion {
        expr: Box<TypedExpr>,
        type_annotation: TypeAnnotation,
    },
    /// await promise
    Await(Box<TypedExpr>),
    /// ...items
    Spread(Box<TypedExpr>),
    /// obj?.field — optional member access
    OptionalChain {
        object: Box<TypedExpr>,
        property: String,
    },
    /// new ClassName(args)
    New {
        callee: Box<TypedExpr>,
        args: Vec<TypedExpr>,
    },
    /// Unsupported expression (fallback)
    Unsupported(String),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TemplatePart {
    String(String),
    Expr(TypedExpr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum BinaryOperator {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    NullishCoalesce,
    Exp,
    In,
    InstanceOf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum UnaryOperator {
    Neg,
    Not,
    BitNot,
    TypeOf,
    Void,
    Delete,
    Pos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AssignOperator {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    ShlAssign,
    ShrAssign,
    UShrAssign,
    NullishAssign,
    ExpAssign,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ArrowBody {
    Expr(Box<TypedExpr>),
    Block(Vec<TypedStatement>),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObjectProperty {
    pub key: String,
    pub value: TypedExpr,
    pub shorthand: bool,
    pub spread: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObjectPatternField {
    pub key: String,
    pub value: Option<String>,
    pub default: Option<TypedExpr>,
}

// ---------------------------------------------------------------------------
// JSX
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedJSXElement {
    pub tag: String,
    pub props: Vec<TypedJSXProp>,
    pub children: Vec<TypedJSXChild>,
    pub self_closing: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypedJSXProp {
    pub name: String,
    pub value: TypedExpr,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TypedJSXChild {
    Element(TypedJSXElement),
    Text(String),
    Expr(TypedExpr),
    Fragment(Vec<TypedJSXChild>),
}
