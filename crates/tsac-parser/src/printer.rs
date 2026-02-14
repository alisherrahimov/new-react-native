//! Pretty-printer for TypedAST — human-readable output for `tsac check`.

use crate::typed_ast::*;
use std::fmt::Write;

/// Print a TypedModule as a human-readable tree.
pub fn print_module(module: &TypedModule) -> String {
    let mut out = String::new();
    writeln!(out, "Module: {}", module.source_path.display()).unwrap();
    writeln!(out, "═══════════════════════════════════════════").unwrap();
    for stmt in &module.body {
        print_statement(&mut out, stmt, 0);
    }
    out
}

fn indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

fn print_statement(out: &mut String, stmt: &TypedStatement, level: usize) {
    match stmt {
        TypedStatement::VarDecl(var) => {
            indent(out, level);
            let kind = match var.kind {
                VarKind::Const => "const",
                VarKind::Let => "let",
                VarKind::Var => "var",
            };
            write!(out, "{kind} {}", var.name).unwrap();
            if let Some(ref ty) = var.type_annotation {
                write!(out, ": {}", format_type(ty)).unwrap();
            }
            if let Some(ref init) = var.init {
                write!(out, " = {}", format_expr_short(init)).unwrap();
            }
            writeln!(out).unwrap();
        }

        TypedStatement::FnDecl(func) => {
            indent(out, level);
            if func.is_async {
                write!(out, "async ").unwrap();
            }
            write!(out, "function {}", func.name).unwrap();
            if !func.type_params.is_empty() {
                write!(
                    out,
                    "<{}>",
                    func.type_params
                        .iter()
                        .map(|tp| tp.name.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
                .unwrap();
            }
            write!(out, "(").unwrap();
            for (i, param) in func.params.iter().enumerate() {
                if i > 0 {
                    write!(out, ", ").unwrap();
                }
                write!(out, "{}", param.name).unwrap();
                if let Some(ref ty) = param.type_annotation {
                    write!(out, ": {}", format_type(ty)).unwrap();
                }
            }
            write!(out, ")").unwrap();
            if let Some(ref ret) = func.return_type {
                write!(out, ": {}", format_type(ret)).unwrap();
            }
            writeln!(out, " {{").unwrap();
            for s in &func.body {
                print_statement(out, s, level + 1);
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }

        TypedStatement::ClassDecl(class) => {
            indent(out, level);
            writeln!(out, "class {} {{", class.name).unwrap();
            for prop in &class.properties {
                indent(out, level + 1);
                write!(out, "{}", prop.name).unwrap();
                if let Some(ref ty) = prop.type_annotation {
                    write!(out, ": {}", format_type(ty)).unwrap();
                }
                writeln!(out).unwrap();
            }
            if let Some(ref ctor) = class.constructor {
                indent(out, level + 1);
                writeln!(out, "constructor(...) {{ ... }}").unwrap();
                let _ = ctor; // printed summary
            }
            for method in &class.methods {
                indent(out, level + 1);
                writeln!(out, "{}(...) {{ ... }}", method.name).unwrap();
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }

        TypedStatement::InterfaceDecl(iface) => {
            indent(out, level);
            write!(out, "interface {}", iface.name).unwrap();
            if !iface.type_params.is_empty() {
                write!(
                    out,
                    "<{}>",
                    iface
                        .type_params
                        .iter()
                        .map(|tp| tp.name.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
                .unwrap();
            }
            if !iface.extends.is_empty() {
                write!(out, " extends {}", iface.extends.join(", ")).unwrap();
            }
            writeln!(out, " {{").unwrap();
            for field in &iface.fields {
                indent(out, level + 1);
                if field.readonly {
                    write!(out, "readonly ").unwrap();
                }
                write!(out, "{}", field.name).unwrap();
                if field.optional {
                    write!(out, "?").unwrap();
                }
                writeln!(out, ": {}", format_type(&field.type_annotation)).unwrap();
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }

        TypedStatement::TypeAlias(alias) => {
            indent(out, level);
            write!(out, "type {}", alias.name).unwrap();
            if !alias.type_params.is_empty() {
                write!(
                    out,
                    "<{}>",
                    alias
                        .type_params
                        .iter()
                        .map(|tp| tp.name.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
                .unwrap();
            }
            writeln!(out, " = {}", format_type(&alias.value)).unwrap();
        }

        TypedStatement::ExprStmt(expr) => {
            indent(out, level);
            writeln!(out, "{}", format_expr_short(expr)).unwrap();
        }

        TypedStatement::Return(Some(expr)) => {
            indent(out, level);
            writeln!(out, "return {}", format_expr_short(expr)).unwrap();
        }

        TypedStatement::Return(None) => {
            indent(out, level);
            writeln!(out, "return").unwrap();
        }

        TypedStatement::If(if_stmt) => {
            indent(out, level);
            writeln!(out, "if ({}) {{", format_expr_short(&if_stmt.condition)).unwrap();
            for s in &if_stmt.then_branch {
                print_statement(out, s, level + 1);
            }
            if let Some(ref else_branch) = if_stmt.else_branch {
                indent(out, level);
                writeln!(out, "}} else {{").unwrap();
                for s in else_branch {
                    print_statement(out, s, level + 1);
                }
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }

        TypedStatement::While(while_stmt) => {
            indent(out, level);
            writeln!(
                out,
                "while ({}) {{",
                format_expr_short(&while_stmt.condition)
            )
            .unwrap();
            for s in &while_stmt.body {
                print_statement(out, s, level + 1);
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }

        TypedStatement::For(for_stmt) => {
            indent(out, level);
            let init = for_stmt
                .init
                .as_ref()
                .map(|s| format_statement_inline(s))
                .unwrap_or_default();
            let cond = for_stmt
                .condition
                .as_ref()
                .map(|e| format_expr_short(e))
                .unwrap_or_default();
            let update = for_stmt
                .update
                .as_ref()
                .map(|e| format_expr_short(e))
                .unwrap_or_default();
            writeln!(out, "for ({}; {}; {}) {{", init.trim(), cond, update).unwrap();
            for s in &for_stmt.body {
                print_statement(out, s, level + 1);
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }

        TypedStatement::ForOf(for_of) => {
            indent(out, level);
            writeln!(
                out,
                "for ({} of {}) {{",
                for_of.binding,
                format_expr_short(&for_of.iterable)
            )
            .unwrap();
            for s in &for_of.body {
                print_statement(out, s, level + 1);
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }
        TypedStatement::Switch(switch) => {
            indent(out, level);
            writeln!(
                out,
                "switch ({}) {{",
                format_expr_short(&switch.discriminant)
            )
            .unwrap();
            for case in &switch.cases {
                indent(out, level + 1);
                if let Some(ref test) = case.test {
                    writeln!(out, "case {}:", format_expr_short(test)).unwrap();
                } else {
                    writeln!(out, "default:").unwrap();
                }
                for s in &case.body {
                    print_statement(out, s, level + 2);
                }
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }
        TypedStatement::TryCatch(tc) => {
            indent(out, level);
            writeln!(out, "try {{").unwrap();
            for s in &tc.try_body {
                print_statement(out, s, level + 1);
            }
            indent(out, level);
            if let Some(ref param) = tc.catch_param {
                writeln!(out, "}} catch ({}) {{", param).unwrap();
            } else {
                writeln!(out, "}} catch {{").unwrap();
            }
            for s in &tc.catch_body {
                print_statement(out, s, level + 1);
            }
            if let Some(ref finally) = tc.finally_body {
                indent(out, level);
                writeln!(out, "}} finally {{").unwrap();
                for s in finally {
                    print_statement(out, s, level + 1);
                }
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }

        TypedStatement::Throw(expr) => {
            indent(out, level);
            writeln!(out, "throw {};", format_expr_short(expr)).unwrap();
        }

        TypedStatement::Block(stmts) => {
            indent(out, level);
            writeln!(out, "{{").unwrap();
            for s in stmts {
                print_statement(out, s, level + 1);
            }
            indent(out, level);
            writeln!(out, "}}").unwrap();
        }

        TypedStatement::Import(import) => {
            indent(out, level);
            write!(out, "import ").unwrap();
            let specs: Vec<String> = import
                .specifiers
                .iter()
                .map(|s| match s {
                    ImportSpecifier::Named { local, imported } => {
                        if let Some(imp) = imported {
                            format!("{imp} as {local}")
                        } else {
                            local.clone()
                        }
                    }
                    ImportSpecifier::Default(name) => name.clone(),
                    ImportSpecifier::Namespace(name) => format!("* as {name}"),
                })
                .collect();
            // Separate default from named
            let defaults: Vec<&str> = import
                .specifiers
                .iter()
                .filter_map(|s| match s {
                    ImportSpecifier::Default(name) => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            let named: Vec<String> = import
                .specifiers
                .iter()
                .filter_map(|s| match s {
                    ImportSpecifier::Named { local, imported } => {
                        if let Some(imp) = imported {
                            Some(format!("{imp} as {local}"))
                        } else {
                            Some(local.clone())
                        }
                    }
                    _ => None,
                })
                .collect();

            if !defaults.is_empty() {
                write!(out, "{}", defaults.join(", ")).unwrap();
                if !named.is_empty() {
                    write!(out, ", ").unwrap();
                }
            }
            if !named.is_empty() {
                write!(out, "{{ {} }}", named.join(", ")).unwrap();
            }
            if defaults.is_empty() && named.is_empty() && !specs.is_empty() {
                write!(out, "{}", specs.join(", ")).unwrap();
            }
            writeln!(out, " from '{}'", import.source).unwrap();
        }

        TypedStatement::Export(export) => {
            indent(out, level);
            if export.default {
                write!(out, "export default ").unwrap();
            } else {
                write!(out, "export ").unwrap();
            }
            if let Some(ref decl) = export.declaration {
                // Print inline without extra indent
                let inner = format_statement_inline(decl);
                writeln!(out, "{}", inner.trim()).unwrap();
            } else {
                writeln!(out).unwrap();
            }
        }
    }
}

fn format_statement_inline(stmt: &TypedStatement) -> String {
    let mut out = String::new();
    print_statement(&mut out, stmt, 0);
    out
}

/// Format a type annotation as a string.
pub fn format_type(ty: &TypeAnnotation) -> String {
    match ty {
        TypeAnnotation::Primitive(prim) => match prim {
            PrimitiveType::Number => "number".to_string(),
            PrimitiveType::String => "string".to_string(),
            PrimitiveType::Boolean => "boolean".to_string(),
            PrimitiveType::Null => "null".to_string(),
            PrimitiveType::Undefined => "undefined".to_string(),
            PrimitiveType::Void => "void".to_string(),
            PrimitiveType::Never => "never".to_string(),
            PrimitiveType::Any => "any".to_string(),
            PrimitiveType::Unknown => "unknown".to_string(),
            PrimitiveType::BigInt => "bigint".to_string(),
            PrimitiveType::Symbol => "symbol".to_string(),
            PrimitiveType::Object => "object".to_string(),
        },
        TypeAnnotation::Reference(name) => name.clone(),
        TypeAnnotation::Array(inner) => format!("{}[]", format_type(inner)),
        TypeAnnotation::Tuple(types) => {
            let inner: Vec<String> = types.iter().map(format_type).collect();
            format!("[{}]", inner.join(", "))
        }
        TypeAnnotation::Function(fn_type) => {
            let params: Vec<String> = fn_type
                .params
                .iter()
                .map(|p| {
                    if let Some(ref ty) = p.type_annotation {
                        format!("{}: {}", p.name, format_type(ty))
                    } else {
                        p.name.clone()
                    }
                })
                .collect();
            format!(
                "({}) => {}",
                params.join(", "),
                format_type(&fn_type.return_type)
            )
        }
        TypeAnnotation::Union(types) => {
            let inner: Vec<String> = types.iter().map(format_type).collect();
            inner.join(" | ")
        }
        TypeAnnotation::Intersection(types) => {
            let inner: Vec<String> = types.iter().map(format_type).collect();
            inner.join(" & ")
        }
        TypeAnnotation::Generic(name, args) => {
            let type_args: Vec<String> = args.iter().map(format_type).collect();
            format!("{}<{}>", name, type_args.join(", "))
        }
        TypeAnnotation::ObjectLiteral(fields) => {
            let field_strs: Vec<String> = fields
                .iter()
                .map(|f| {
                    let opt = if f.optional { "?" } else { "" };
                    format!("{}{}: {}", f.name, opt, format_type(&f.type_annotation))
                })
                .collect();
            format!("{{ {} }}", field_strs.join("; "))
        }
        TypeAnnotation::Literal(lit) => match lit {
            LiteralType::String(s) => format!("\"{}\"", s),
            LiteralType::Number(n) => format!("{}", n),
            LiteralType::Boolean(b) => format!("{}", b),
        },
        TypeAnnotation::TypeParam(name) => name.clone(),
        TypeAnnotation::TypeOperator(kind, inner) => {
            let op = match kind {
                TypeOperatorKind::KeyOf => "keyof",
                TypeOperatorKind::TypeOf => "typeof",
                TypeOperatorKind::Readonly => "readonly",
                TypeOperatorKind::Unique => "unique",
            };
            format!("{} {}", op, format_type(inner))
        }
        TypeAnnotation::Paren(inner) => format!("({})", format_type(inner)),
    }
}

/// Short format for expressions (single line).
fn format_expr_short(expr: &TypedExpr) -> String {
    match expr {
        TypedExpr::NumberLiteral(n) => format!("{n}"),
        TypedExpr::StringLiteral(s) => format!("\"{s}\""),
        TypedExpr::BoolLiteral(b) => format!("{b}"),
        TypedExpr::Null => "null".to_string(),
        TypedExpr::Undefined => "undefined".to_string(),
        TypedExpr::Identifier(name) => name.clone(),
        TypedExpr::BinaryOp { op, left, right } => {
            format!(
                "{} {} {}",
                format_expr_short(left),
                format_binop(op),
                format_expr_short(right)
            )
        }
        TypedExpr::UnaryOp { op, operand } => {
            format!("{}{}", format_unop(op), format_expr_short(operand))
        }
        TypedExpr::MemberAccess { object, property } => {
            format!("{}.{}", format_expr_short(object), property)
        }
        TypedExpr::ComputedAccess { object, index } => {
            format!(
                "{}[{}]",
                format_expr_short(object),
                format_expr_short(index)
            )
        }
        TypedExpr::Call {
            callee,
            args,
            type_args,
        } => {
            let ta = if !type_args.is_empty() {
                format!(
                    "<{}>",
                    type_args
                        .iter()
                        .map(format_type)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else {
                String::new()
            };
            let arg_strs: Vec<String> = args.iter().map(format_expr_short).collect();
            format!(
                "{}{}({})",
                format_expr_short(callee),
                ta,
                arg_strs.join(", ")
            )
        }
        TypedExpr::ArrowFunction {
            params,
            return_type,
            ..
        } => {
            let param_strs: Vec<String> = params
                .iter()
                .map(|p| {
                    if let Some(ref ty) = p.type_annotation {
                        format!("{}: {}", p.name, format_type(ty))
                    } else {
                        p.name.clone()
                    }
                })
                .collect();
            let _ret = return_type
                .as_ref()
                .map(|r| format!(": {}", format_type(r)))
                .unwrap_or_default();
            format!("({}) => ...", param_strs.join(", "))
        }
        TypedExpr::ObjectLiteral(props) => {
            if props.is_empty() {
                "{}".to_string()
            } else if props.len() <= 3 {
                let inner: Vec<String> = props
                    .iter()
                    .map(|p| {
                        if p.shorthand {
                            p.key.clone()
                        } else if p.spread {
                            format!("...{}", format_expr_short(&p.value))
                        } else {
                            format!("{}: {}", p.key, format_expr_short(&p.value))
                        }
                    })
                    .collect();
                format!("{{ {} }}", inner.join(", "))
            } else {
                format!("{{ ... {} props }}", props.len())
            }
        }
        TypedExpr::ArrayLiteral(items) => {
            if items.len() <= 3 {
                let inner: Vec<String> = items.iter().map(format_expr_short).collect();
                format!("[{}]", inner.join(", "))
            } else {
                format!("[... {} items]", items.len())
            }
        }
        TypedExpr::Conditional {
            condition,
            consequent,
            alternate,
        } => format!(
            "{} ? {} : {}",
            format_expr_short(condition),
            format_expr_short(consequent),
            format_expr_short(alternate)
        ),
        TypedExpr::JSXElement(jsx) => {
            if jsx.self_closing {
                format!("<{} />", jsx.tag)
            } else {
                format!("<{}> ... </{}>", jsx.tag, jsx.tag)
            }
        }
        TypedExpr::JSXFragment(_) => "<>...</>".to_string(),
        TypedExpr::TemplateLiteral(parts) => {
            let inner: Vec<String> = parts
                .iter()
                .map(|p| match p {
                    TemplatePart::String(s) => s.clone(),
                    TemplatePart::Expr(e) => format!("${{{}}}", format_expr_short(e)),
                })
                .collect();
            format!("`{}`", inner.join(""))
        }
        TypedExpr::Assignment { target, value, op } => {
            format!(
                "{} {} {}",
                format_expr_short(target),
                format_assign_op(op),
                format_expr_short(value)
            )
        }
        TypedExpr::Await(expr) => format!("await {}", format_expr_short(expr)),
        TypedExpr::Spread(expr) => format!("...{}", format_expr_short(expr)),
        TypedExpr::OptionalChain { object, property } => {
            format!("{}?.{}", format_expr_short(object), property)
        }
        TypedExpr::New { callee, args } => {
            let arg_strs: Vec<String> = args.iter().map(format_expr_short).collect();
            format!("new {}({})", format_expr_short(callee), arg_strs.join(", "))
        }
        TypedExpr::TypeAssertion {
            expr,
            type_annotation,
        } => {
            format!(
                "{} as {}",
                format_expr_short(expr),
                format_type(type_annotation)
            )
        }
        TypedExpr::ObjectPattern(fields) => {
            let inner: Vec<String> = fields.iter().map(|f| f.key.clone()).collect();
            format!("{{ {} }}", inner.join(", "))
        }
        TypedExpr::Unsupported(desc) => format!("/* unsupported: {desc} */"),
    }
}

fn format_binop(op: &BinaryOperator) -> &'static str {
    match op {
        BinaryOperator::Add => "+",
        BinaryOperator::Sub => "-",
        BinaryOperator::Mul => "*",
        BinaryOperator::Div => "/",
        BinaryOperator::Mod => "%",
        BinaryOperator::Eq => "==",
        BinaryOperator::NotEq => "!=",
        BinaryOperator::StrictEq => "===",
        BinaryOperator::StrictNotEq => "!==",
        BinaryOperator::Lt => "<",
        BinaryOperator::LtEq => "<=",
        BinaryOperator::Gt => ">",
        BinaryOperator::GtEq => ">=",
        BinaryOperator::And => "&&",
        BinaryOperator::Or => "||",
        BinaryOperator::BitAnd => "&",
        BinaryOperator::BitOr => "|",
        BinaryOperator::BitXor => "^",
        BinaryOperator::Shl => "<<",
        BinaryOperator::Shr => ">>",
        BinaryOperator::UShr => ">>>",
        BinaryOperator::NullishCoalesce => "??",
        BinaryOperator::Exp => "**",
        BinaryOperator::In => "in",
        BinaryOperator::InstanceOf => "instanceof",
    }
}

fn format_unop(op: &UnaryOperator) -> &'static str {
    match op {
        UnaryOperator::Neg => "-",
        UnaryOperator::Pos => "+",
        UnaryOperator::Not => "!",
        UnaryOperator::BitNot => "~",
        UnaryOperator::TypeOf => "typeof ",
        UnaryOperator::Void => "void ",
        UnaryOperator::Delete => "delete ",
    }
}

fn format_assign_op(op: &AssignOperator) -> &'static str {
    match op {
        AssignOperator::Assign => "=",
        AssignOperator::AddAssign => "+=",
        AssignOperator::SubAssign => "-=",
        AssignOperator::MulAssign => "*=",
        AssignOperator::DivAssign => "/=",
        AssignOperator::ModAssign => "%=",
        AssignOperator::BitAndAssign => "&=",
        AssignOperator::BitOrAssign => "|=",
        AssignOperator::BitXorAssign => "^=",
        AssignOperator::ShlAssign => "<<=",
        AssignOperator::ShrAssign => ">>=",
        AssignOperator::UShrAssign => ">>>=",
        AssignOperator::NullishAssign => "??=",
        AssignOperator::ExpAssign => "**=",
    }
}
