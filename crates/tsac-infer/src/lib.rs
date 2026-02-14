//! Type Inference Engine for the TS-Aware compiler.
//!
//! Infers types for unannotated code by analyzing:
//! - Variable initializers: `const x = 5` → number
//! - Function return types from body analysis
//! - Array element types from contents
//! - Object literal shape from properties
//! - Control-flow narrowing (typeof checks, truthiness)
//! - Generic instantiation from call-site arguments

use std::collections::HashMap;

use tsac_parser::registry::{TypeId, TypeRegistry};
use tsac_parser::typed_ast::*;

/// Inferred type information for an expression or statement.
#[derive(Debug, Clone, PartialEq)]
pub enum InferredType {
    /// Known concrete type.
    Known(TypeAnnotation),
    /// Resolved to a registered TypeId.
    Resolved(TypeId),
    /// Union of possible types (from control flow).
    Union(Vec<InferredType>),
    /// Could not be inferred.
    Unknown,
    /// Never reaches (dead code after return/throw).
    Never,
}

impl InferredType {
    /// Convert to a TypeAnnotation for display.
    pub fn to_annotation(&self) -> TypeAnnotation {
        match self {
            InferredType::Known(ann) => ann.clone(),
            InferredType::Resolved(id) => TypeAnnotation::Reference(format!("T{}", id.0)),
            InferredType::Union(types) => {
                let anns = types.iter().map(|t| t.to_annotation()).collect();
                TypeAnnotation::Union(anns)
            }
            InferredType::Unknown => TypeAnnotation::Primitive(PrimitiveType::Any),
            InferredType::Never => TypeAnnotation::Primitive(PrimitiveType::Never),
        }
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, InferredType::Unknown)
    }
}

/// Scope: tracks variable bindings and their inferred types.
#[derive(Debug, Clone)]
struct Scope {
    bindings: HashMap<String, InferredType>,
}

impl Scope {
    fn new() -> Self {
        Scope {
            bindings: HashMap::new(),
        }
    }

    fn bind(&mut self, name: String, ty: InferredType) {
        self.bindings.insert(name, ty);
    }

    fn lookup(&self, name: &str) -> Option<&InferredType> {
        self.bindings.get(name)
    }
}

/// The type inference context, which tracks scopes and produces inferred types.
#[derive(Debug)]
pub struct InferenceEngine {
    /// Stack of scopes (innermost last).
    scopes: Vec<Scope>,
    /// Reference to the type registry for looking up registered types.
    registry_types: HashMap<String, TypeId>,
    /// Results: variable name → inferred type.
    pub results: Vec<InferenceResult>,
}

/// A single inference result for reporting.
#[derive(Debug, Clone)]
pub struct InferenceResult {
    pub name: String,
    pub declared_type: Option<TypeAnnotation>,
    pub inferred_type: InferredType,
    pub location: InferenceLocation,
}

#[derive(Debug, Clone)]
pub enum InferenceLocation {
    Variable,
    FunctionReturn,
    Parameter,
    ArrayElement,
}

impl std::fmt::Display for InferenceLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InferenceLocation::Variable => write!(f, "variable"),
            InferenceLocation::FunctionReturn => write!(f, "return"),
            InferenceLocation::Parameter => write!(f, "parameter"),
            InferenceLocation::ArrayElement => write!(f, "element"),
        }
    }
}

impl InferenceEngine {
    /// Create a new inference engine with type registry data.
    pub fn new(registry: &TypeRegistry) -> Self {
        let mut registry_types = HashMap::new();
        for ty in &registry.types {
            registry_types.insert(ty.name.clone(), ty.id);
        }

        InferenceEngine {
            scopes: vec![Scope::new()], // global scope
            registry_types,
            results: Vec::new(),
        }
    }

    /// Create a basic engine without a registry (for standalone use).
    pub fn standalone() -> Self {
        InferenceEngine {
            scopes: vec![Scope::new()],
            registry_types: HashMap::new(),
            results: Vec::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Scope management
    // -----------------------------------------------------------------------

    fn push_scope(&mut self) {
        self.scopes.push(Scope::new());
    }

    fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
    }

    fn current_scope(&mut self) -> &mut Scope {
        self.scopes.last_mut().unwrap()
    }

    fn lookup_binding(&self, name: &str) -> Option<&InferredType> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.lookup(name) {
                return Some(ty);
            }
        }
        None
    }

    // -----------------------------------------------------------------------
    // Module-level inference
    // -----------------------------------------------------------------------

    /// Infer types for an entire module.
    pub fn infer_module(&mut self, module: &TypedModule) {
        for stmt in &module.body {
            self.infer_statement(stmt);
        }
    }

    fn infer_statement(&mut self, stmt: &TypedStatement) {
        match stmt {
            TypedStatement::VarDecl(var) => {
                self.infer_var_decl(var);
            }
            TypedStatement::FnDecl(func) => {
                self.infer_fn_decl(func);
            }
            TypedStatement::Export(export) => {
                if let Some(ref decl) = export.declaration {
                    self.infer_statement(decl);
                }
            }
            TypedStatement::If(if_stmt) => {
                self.infer_if_stmt(if_stmt);
            }
            TypedStatement::Block(stmts) => {
                self.push_scope();
                for s in stmts {
                    self.infer_statement(s);
                }
                self.pop_scope();
            }
            TypedStatement::ForOf(for_of) => {
                self.infer_for_of(for_of);
            }
            TypedStatement::Switch(switch) => {
                let _ = self.infer_expr(&switch.discriminant);
                for case in &switch.cases {
                    if let Some(ref test) = case.test {
                        let _ = self.infer_expr(test);
                    }
                    for s in &case.body {
                        self.infer_statement(s);
                    }
                }
            }
            TypedStatement::TryCatch(tc) => {
                for s in &tc.try_body {
                    self.infer_statement(s);
                }
                for s in &tc.catch_body {
                    self.infer_statement(s);
                }
                if let Some(ref finally) = tc.finally_body {
                    for s in finally {
                        self.infer_statement(s);
                    }
                }
            }
            TypedStatement::Throw(expr) => {
                let _ = self.infer_expr(expr);
            }
            TypedStatement::ExprStmt(expr) => {
                let _ = self.infer_expr(expr);
            }
            TypedStatement::Return(ret) => {
                if let Some(expr) = ret {
                    let _ = self.infer_expr(expr);
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Variable declaration inference
    // -----------------------------------------------------------------------

    fn infer_var_decl(&mut self, var: &TypedVarDecl) {
        let inferred = if let Some(ref ann) = var.type_annotation {
            // Explicit type — use it directly
            InferredType::Known(ann.clone())
        } else if let Some(ref init) = var.init {
            // No type annotation — infer from initializer
            self.infer_expr(init)
        } else {
            InferredType::Unknown
        };

        self.current_scope()
            .bind(var.name.clone(), inferred.clone());
        self.results.push(InferenceResult {
            name: var.name.clone(),
            declared_type: var.type_annotation.clone(),
            inferred_type: inferred,
            location: InferenceLocation::Variable,
        });
    }

    // -----------------------------------------------------------------------
    // Function inference
    // -----------------------------------------------------------------------

    fn infer_fn_decl(&mut self, func: &TypedFnDecl) {
        self.push_scope();

        // Bind params
        for param in &func.params {
            let param_type = if let Some(ref ann) = param.type_annotation {
                InferredType::Known(ann.clone())
            } else {
                InferredType::Unknown
            };
            self.current_scope().bind(param.name.clone(), param_type);
        }

        // Infer body
        let mut return_types = Vec::new();
        for stmt in &func.body {
            self.infer_statement(stmt);
            self.collect_return_types(stmt, &mut return_types);
        }

        self.pop_scope();

        // Infer return type
        let inferred_return = if let Some(ref ann) = func.return_type {
            InferredType::Known(ann.clone())
        } else if return_types.is_empty() {
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Void))
        } else if return_types.len() == 1 {
            return_types.pop().unwrap()
        } else {
            // Multiple return paths — union
            InferredType::Union(return_types)
        };

        self.current_scope()
            .bind(func.name.clone(), inferred_return.clone());
        self.results.push(InferenceResult {
            name: func.name.clone(),
            declared_type: func.return_type.clone(),
            inferred_type: inferred_return,
            location: InferenceLocation::FunctionReturn,
        });
    }

    fn collect_return_types(
        &mut self,
        stmt: &TypedStatement,
        return_types: &mut Vec<InferredType>,
    ) {
        match stmt {
            TypedStatement::Return(Some(expr)) => {
                return_types.push(self.infer_expr(expr));
            }
            TypedStatement::Return(None) => {
                return_types.push(InferredType::Known(TypeAnnotation::Primitive(
                    PrimitiveType::Void,
                )));
            }
            TypedStatement::If(if_stmt) => {
                for s in &if_stmt.then_branch {
                    self.collect_return_types(s, return_types);
                }
                if let Some(ref else_branch) = if_stmt.else_branch {
                    for s in else_branch {
                        self.collect_return_types(s, return_types);
                    }
                }
            }
            TypedStatement::Block(stmts) => {
                for s in stmts {
                    self.collect_return_types(s, return_types);
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // If-statement narrowing
    // -----------------------------------------------------------------------

    fn infer_if_stmt(&mut self, if_stmt: &TypedIfStmt) {
        // Analyze the condition for type narrowing opportunities
        let narrowings = self.analyze_narrowing(&if_stmt.condition);

        // Then branch — apply narrowings
        self.push_scope();
        for (name, narrowed_type) in &narrowings {
            self.current_scope()
                .bind(name.clone(), narrowed_type.clone());
        }
        for stmt in &if_stmt.then_branch {
            self.infer_statement(stmt);
        }
        self.pop_scope();

        // Else branch — apply inverted narrowings
        if let Some(ref else_branch) = if_stmt.else_branch {
            self.push_scope();
            for stmt in else_branch {
                self.infer_statement(stmt);
            }
            self.pop_scope();
        }
    }

    /// Analyze an expression for type narrowing opportunities.
    /// Returns list of (variable name, narrowed type) pairs.
    fn analyze_narrowing(&self, condition: &TypedExpr) -> Vec<(String, InferredType)> {
        let mut narrowings = Vec::new();

        match condition {
            // typeof x === "string" → narrow x to string
            TypedExpr::BinaryOp {
                op: BinaryOperator::StrictEq,
                left,
                right,
            } => {
                if let Some((name, ty)) = self.extract_typeof_check(left, right) {
                    narrowings.push((name, ty));
                }
                if let Some((name, ty)) = self.extract_typeof_check(right, left) {
                    narrowings.push((name, ty));
                }
            }
            // x !== null / x !== undefined → narrow to non-nullable
            TypedExpr::BinaryOp {
                op: BinaryOperator::StrictNotEq,
                left,
                right,
            } => {
                if let TypedExpr::Identifier(name) = left.as_ref() {
                    if matches!(right.as_ref(), TypedExpr::Null) {
                        if let Some(current) = self.lookup_binding(name) {
                            narrowings.push((name.clone(), current.clone()));
                        }
                    }
                }
            }
            // Truthiness check: if (x) { ... }
            TypedExpr::Identifier(name) => {
                if let Some(current) = self.lookup_binding(name) {
                    narrowings.push((name.clone(), current.clone()));
                }
            }
            _ => {}
        }

        narrowings
    }

    fn extract_typeof_check(
        &self,
        left: &TypedExpr,
        right: &TypedExpr,
    ) -> Option<(String, InferredType)> {
        // typeof x === "string"
        if let TypedExpr::UnaryOp {
            op: UnaryOperator::TypeOf,
            operand,
        } = left
        {
            if let TypedExpr::Identifier(name) = operand.as_ref() {
                if let TypedExpr::StringLiteral(type_str) = right {
                    let narrowed = match type_str.as_str() {
                        "string" => {
                            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
                        }
                        "number" => {
                            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
                        }
                        "boolean" => {
                            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Boolean))
                        }
                        "function" => {
                            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Object))
                        }
                        "object" => {
                            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Object))
                        }
                        "undefined" => {
                            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Undefined))
                        }
                        _ => return None,
                    };
                    return Some((name.clone(), narrowed));
                }
            }
        }
        None
    }

    // -----------------------------------------------------------------------
    // For-of inference
    // -----------------------------------------------------------------------

    fn infer_for_of(&mut self, for_of: &TypedForOfStmt) {
        let iterable_type = self.infer_expr(&for_of.iterable);

        // Try to extract element type from array
        let element_type = match iterable_type {
            InferredType::Known(TypeAnnotation::Array(elem)) => InferredType::Known(*elem),
            InferredType::Known(TypeAnnotation::Generic(ref name, ref args))
                if name == "Array" && !args.is_empty() =>
            {
                InferredType::Known(args[0].clone())
            }
            _ => InferredType::Unknown,
        };

        self.push_scope();
        self.current_scope()
            .bind(for_of.binding.clone(), element_type);
        for stmt in &for_of.body {
            self.infer_statement(stmt);
        }
        self.pop_scope();
    }

    // -----------------------------------------------------------------------
    // Expression inference — THE CORE
    // -----------------------------------------------------------------------

    pub fn infer_expr(&mut self, expr: &TypedExpr) -> InferredType {
        match expr {
            // Literals — always known
            TypedExpr::NumberLiteral(_) => {
                InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
            }
            TypedExpr::StringLiteral(_) => {
                InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
            }
            TypedExpr::BoolLiteral(_) => {
                InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Boolean))
            }
            TypedExpr::Null => InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Null)),
            TypedExpr::Undefined => {
                InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Undefined))
            }
            TypedExpr::TemplateLiteral(_) => {
                InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
            }

            // Identifier — look up in scope
            TypedExpr::Identifier(name) => {
                if let Some(ty) = self.lookup_binding(name) {
                    ty.clone()
                } else if let Some(id) = self.registry_types.get(name) {
                    InferredType::Resolved(*id)
                } else {
                    InferredType::Unknown
                }
            }

            // Binary operations — infer result type
            TypedExpr::BinaryOp { op, left, right } => self.infer_binary_op(*op, left, right),

            // Unary operations
            TypedExpr::UnaryOp { op, operand: _ } => match op {
                UnaryOperator::Not | UnaryOperator::Delete => {
                    InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Boolean))
                }
                UnaryOperator::Neg | UnaryOperator::Pos | UnaryOperator::BitNot => {
                    InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
                }
                UnaryOperator::TypeOf => {
                    InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
                }
                UnaryOperator::Void => {
                    InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Undefined))
                }
            },

            // Array literal — infer element type from contents
            TypedExpr::ArrayLiteral(elements) => {
                if elements.is_empty() {
                    InferredType::Known(TypeAnnotation::Array(Box::new(TypeAnnotation::Primitive(
                        PrimitiveType::Any,
                    ))))
                } else {
                    let first = self.infer_expr(&elements[0]);
                    InferredType::Known(TypeAnnotation::Array(Box::new(first.to_annotation())))
                }
            }

            // Object literal — infer shape from properties
            TypedExpr::ObjectLiteral(props) => {
                let fields = props
                    .iter()
                    .map(|prop| {
                        let val_type = self.infer_expr(&prop.value);
                        TypedField {
                            name: prop.key.clone(),
                            type_annotation: val_type.to_annotation(),
                            optional: false,
                            readonly: false,
                        }
                    })
                    .collect();
                InferredType::Known(TypeAnnotation::ObjectLiteral(fields))
            }

            // Arrow function — infer return from body
            TypedExpr::ArrowFunction {
                params,
                return_type,
                body,
                ..
            } => {
                let ret = if let Some(ann) = return_type {
                    ann.clone()
                } else {
                    match body {
                        ArrowBody::Expr(expr) => self.infer_expr(expr).to_annotation(),
                        ArrowBody::Block(stmts) => {
                            let mut ret_types = Vec::new();
                            for s in stmts {
                                self.collect_return_types(s, &mut ret_types);
                            }
                            if ret_types.is_empty() {
                                TypeAnnotation::Primitive(PrimitiveType::Void)
                            } else if ret_types.len() == 1 {
                                ret_types[0].to_annotation()
                            } else {
                                TypeAnnotation::Union(
                                    ret_types.iter().map(|t| t.to_annotation()).collect(),
                                )
                            }
                        }
                    }
                };

                let param_types: Vec<TypedParam> = params
                    .iter()
                    .map(|p| TypedParam {
                        name: p.name.clone(),
                        type_annotation: p.type_annotation.clone(),
                        default_value: None,
                        is_rest: p.is_rest,
                    })
                    .collect();

                InferredType::Known(TypeAnnotation::Function(FnTypeAnnotation {
                    params: param_types,
                    return_type: Box::new(ret),
                }))
            }

            // Conditional — union of consequent and alternate
            TypedExpr::Conditional {
                consequent,
                alternate,
                ..
            } => {
                let then_type = self.infer_expr(consequent);
                let else_type = self.infer_expr(alternate);
                if then_type == else_type {
                    then_type
                } else {
                    InferredType::Union(vec![then_type, else_type])
                }
            }

            // Type assertion — use the asserted type
            TypedExpr::TypeAssertion {
                type_annotation, ..
            } => InferredType::Known(type_annotation.clone()),

            // Call expression — try to infer from callee's return type
            TypedExpr::Call { callee, .. } => {
                let callee_type = self.infer_expr(callee);
                match callee_type {
                    InferredType::Known(TypeAnnotation::Function(fn_type)) => {
                        InferredType::Known(*fn_type.return_type)
                    }
                    _ => InferredType::Unknown,
                }
            }

            // Member access — try to resolve from known object shapes
            TypedExpr::MemberAccess { object, property } => {
                let obj_type = self.infer_expr(object);
                match obj_type {
                    InferredType::Known(TypeAnnotation::ObjectLiteral(fields)) => fields
                        .iter()
                        .find(|f| f.name == *property)
                        .map(|f| InferredType::Known(f.type_annotation.clone()))
                        .unwrap_or(InferredType::Unknown),
                    _ => InferredType::Unknown,
                }
            }

            // Await — unwrap Promise<T> to T
            TypedExpr::Await(inner) => {
                let inner_type = self.infer_expr(inner);
                match inner_type {
                    InferredType::Known(TypeAnnotation::Generic(ref name, ref args))
                        if name == "Promise" && !args.is_empty() =>
                    {
                        InferredType::Known(args[0].clone())
                    }
                    other => other,
                }
            }

            // JSX elements
            TypedExpr::JSXElement(_) | TypedExpr::JSXFragment(_) => {
                InferredType::Known(TypeAnnotation::Reference("JSX.Element".to_string()))
            }

            // Spread, assignment, computed access
            TypedExpr::Spread(inner) => self.infer_expr(inner),
            TypedExpr::OptionalChain { object, .. } => {
                // Optional chaining: result type is the same as the member access but nullable
                let _obj_type = self.infer_expr(object);
                InferredType::Unknown
            }
            TypedExpr::Assignment { value, .. } => self.infer_expr(value),
            TypedExpr::ComputedAccess { .. } => InferredType::Unknown,
            TypedExpr::ObjectPattern(_) => InferredType::Unknown,
            TypedExpr::New { callee, .. } => {
                // new ClassName(...) → infer as Reference(ClassName)
                if let TypedExpr::Identifier(name) = callee.as_ref() {
                    InferredType::Known(TypeAnnotation::Reference(name.clone()))
                } else {
                    InferredType::Unknown
                }
            }
            TypedExpr::Unsupported(_) => InferredType::Unknown,
        }
    }

    // -----------------------------------------------------------------------
    // Binary operation inference
    // -----------------------------------------------------------------------

    fn infer_binary_op(
        &mut self,
        op: BinaryOperator,
        left: &TypedExpr,
        right: &TypedExpr,
    ) -> InferredType {
        match op {
            // Arithmetic → number
            BinaryOperator::Sub
            | BinaryOperator::Mul
            | BinaryOperator::Div
            | BinaryOperator::Mod
            | BinaryOperator::Exp
            | BinaryOperator::BitAnd
            | BinaryOperator::BitOr
            | BinaryOperator::BitXor
            | BinaryOperator::Shl
            | BinaryOperator::Shr
            | BinaryOperator::UShr => {
                InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
            }

            // Comparison → boolean
            BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::StrictEq
            | BinaryOperator::StrictNotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
            | BinaryOperator::In
            | BinaryOperator::InstanceOf => {
                InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Boolean))
            }

            // Add — string if either operand is string, else number
            BinaryOperator::Add => {
                let l = self.infer_expr(left);
                let r = self.infer_expr(right);
                if matches!(
                    l,
                    InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
                ) || matches!(
                    r,
                    InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
                ) {
                    InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
                } else {
                    InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
                }
            }

            // Logical → type of operands
            BinaryOperator::And | BinaryOperator::Or => {
                let r = self.infer_expr(right);
                r
            }

            BinaryOperator::NullishCoalesce => {
                let l = self.infer_expr(left);
                let r = self.infer_expr(right);
                if l.is_known() {
                    l
                } else {
                    r
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Summary
    // -----------------------------------------------------------------------

    /// Get count of successfully inferred types.
    pub fn inferred_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.inferred_type.is_known())
            .count()
    }

    /// Get count of types that were NOT annotated but were inferred.
    pub fn newly_inferred_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.declared_type.is_none() && r.inferred_type.is_known())
            .count()
    }

    /// Print a human-readable summary of inference results.
    pub fn summary(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "Inference Results: {} items ({} inferred, {} newly discovered)",
            self.results.len(),
            self.inferred_count(),
            self.newly_inferred_count()
        ));
        lines.push("═".repeat(60));

        for result in &self.results {
            let status = if result.declared_type.is_some() {
                "annotated"
            } else if result.inferred_type.is_known() {
                "INFERRED"
            } else {
                "unknown"
            };

            let type_str = format_type_annotation(&result.inferred_type.to_annotation());

            lines.push(format!(
                "  {} {} : {} [{}] ({})",
                match status {
                    "INFERRED" => "★",
                    "annotated" => "·",
                    _ => "?",
                },
                result.name,
                type_str,
                status,
                result.location
            ));
        }

        lines.join("\n")
    }
}

/// Simple type annotation formatter.
fn format_type_annotation(ann: &TypeAnnotation) -> String {
    match ann {
        TypeAnnotation::Primitive(prim) => match prim {
            PrimitiveType::Number => "number".to_string(),
            PrimitiveType::String => "string".to_string(),
            PrimitiveType::Boolean => "boolean".to_string(),
            PrimitiveType::Void => "void".to_string(),
            PrimitiveType::Null => "null".to_string(),
            PrimitiveType::Undefined => "undefined".to_string(),
            PrimitiveType::Any => "any".to_string(),
            PrimitiveType::Unknown => "unknown".to_string(),
            PrimitiveType::Never => "never".to_string(),
            PrimitiveType::BigInt => "bigint".to_string(),
            PrimitiveType::Symbol => "symbol".to_string(),
            PrimitiveType::Object => "object".to_string(),
        },
        TypeAnnotation::Reference(name) => name.clone(),
        TypeAnnotation::Array(elem) => format!("{}[]", format_type_annotation(elem)),
        TypeAnnotation::Generic(name, args) => {
            let args_str: Vec<String> = args.iter().map(format_type_annotation).collect();
            format!("{}<{}>", name, args_str.join(", "))
        }
        TypeAnnotation::Union(types) => {
            let strs: Vec<String> = types.iter().map(format_type_annotation).collect();
            strs.join(" | ")
        }
        TypeAnnotation::ObjectLiteral(fields) => {
            let field_strs: Vec<String> = fields
                .iter()
                .map(|f| format!("{}: {}", f.name, format_type_annotation(&f.type_annotation)))
                .collect();
            format!("{{ {} }}", field_strs.join(", "))
        }
        TypeAnnotation::Function(fn_type) => {
            let params: Vec<String> = fn_type
                .params
                .iter()
                .map(|p| {
                    if let Some(ref ann) = p.type_annotation {
                        format!("{}: {}", p.name, format_type_annotation(ann))
                    } else {
                        p.name.clone()
                    }
                })
                .collect();
            format!(
                "({}) => {}",
                params.join(", "),
                format_type_annotation(&fn_type.return_type)
            )
        }
        _ => format!("{:?}", ann),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tsac_parser::parser;

    fn infer(source: &str) -> InferenceEngine {
        let module = parser::parse_source(source, &PathBuf::from("test.ts")).unwrap();
        let mut engine = InferenceEngine::standalone();
        engine.infer_module(&module);
        engine
    }

    #[test]
    fn test_infer_literal_types() {
        let engine = infer(
            r#"
            const x = 42;
            const y = "hello";
            const z = true;
            const n = null;
        "#,
        );

        assert_eq!(engine.results.len(), 4);
        assert_eq!(
            engine.results[0].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
        );
        assert_eq!(
            engine.results[1].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
        );
        assert_eq!(
            engine.results[2].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Boolean))
        );
        assert_eq!(
            engine.results[3].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Null))
        );
        assert_eq!(engine.newly_inferred_count(), 4);
    }

    #[test]
    fn test_infer_template_literal() {
        let engine = infer(
            r#"
            const name = "world";
            const greeting = `hello ${name}`;
        "#,
        );

        assert_eq!(
            engine.results[1].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
        );
    }

    #[test]
    fn test_infer_array_type() {
        let engine = infer(
            r#"
            const nums = [1, 2, 3];
            const strs = ["a", "b"];
            const empty: number[] = [];
        "#,
        );

        // nums should be number[]
        assert_eq!(
            engine.results[0].inferred_type,
            InferredType::Known(TypeAnnotation::Array(Box::new(TypeAnnotation::Primitive(
                PrimitiveType::Number
            ))))
        );
        // strs should be string[]
        assert_eq!(
            engine.results[1].inferred_type,
            InferredType::Known(TypeAnnotation::Array(Box::new(TypeAnnotation::Primitive(
                PrimitiveType::String
            ))))
        );
        // empty has explicit annotation
        assert!(engine.results[2].declared_type.is_some());
    }

    #[test]
    fn test_infer_object_literal() {
        let engine = infer(
            r#"
            const config = { host: "localhost", port: 3000, debug: true };
        "#,
        );

        if let InferredType::Known(TypeAnnotation::ObjectLiteral(fields)) =
            &engine.results[0].inferred_type
        {
            assert_eq!(fields.len(), 3);
            assert_eq!(fields[0].name, "host");
            assert_eq!(
                fields[0].type_annotation,
                TypeAnnotation::Primitive(PrimitiveType::String)
            );
            assert_eq!(fields[1].name, "port");
            assert_eq!(
                fields[1].type_annotation,
                TypeAnnotation::Primitive(PrimitiveType::Number)
            );
            assert_eq!(fields[2].name, "debug");
            assert_eq!(
                fields[2].type_annotation,
                TypeAnnotation::Primitive(PrimitiveType::Boolean)
            );
        } else {
            panic!(
                "Expected object literal type, got: {:?}",
                engine.results[0].inferred_type
            );
        }
    }

    #[test]
    fn test_infer_binary_ops() {
        let engine = infer(
            r#"
            const sum = 1 + 2;
            const concat = "hello" + " world";
            const gt = 5 > 3;
            const product = 2 * 3;
        "#,
        );

        // 1 + 2 → number
        assert_eq!(
            engine.results[0].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
        );
        // "hello" + " world" → string
        assert_eq!(
            engine.results[1].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::String))
        );
        // 5 > 3 → boolean
        assert_eq!(
            engine.results[2].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Boolean))
        );
        // 2 * 3 → number
        assert_eq!(
            engine.results[3].inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
        );
    }

    #[test]
    fn test_infer_function_return() {
        let engine = infer(
            r#"
            function add(a: number, b: number) {
                return a + b;
            }
        "#,
        );

        let func_result = engine.results.iter().find(|r| r.name == "add").unwrap();
        assert_eq!(
            func_result.inferred_type,
            InferredType::Known(TypeAnnotation::Primitive(PrimitiveType::Number))
        );
        assert!(func_result.declared_type.is_none()); // return type NOT annotated
        assert_eq!(engine.newly_inferred_count(), 1);
    }

    #[test]
    fn test_annotated_vs_inferred_count() {
        let engine = infer(
            r#"
            const x: number = 5;
            const y = "hello";
            const z: boolean = true;
            const w = 42;
        "#,
        );

        // 2 annotated, 2 newly inferred
        assert_eq!(engine.newly_inferred_count(), 2);
        assert_eq!(engine.inferred_count(), 4); // all 4 are known
    }
}
