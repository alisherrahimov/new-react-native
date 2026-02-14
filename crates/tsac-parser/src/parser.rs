//! SWC → TypedAST conversion.
//!
//! Walks an SWC AST and produces our TypedAST representation
//! with all type annotations preserved.

use crate::typed_ast::*;
use anyhow::{Context, Result};
use std::path::Path;
use swc_common::input::SourceFileInput;
use swc_common::sync::Lrc;
use swc_common::{FileName, SourceMap};
use swc_ecma_ast as swc;
use swc_ecma_parser::{lexer::Lexer, Parser as SwcParser, Syntax, TsSyntax};

/// Convert SWC's Wtf8Atom (which has no Display impl in v9+) to a String.
#[inline]
fn wtf8_to_string(atom: &swc_atoms::Wtf8Atom) -> String {
    atom.to_string_lossy().into_owned()
}

/// Parse a TypeScript/TSX file and return a TypedModule.
pub fn parse_file(path: &Path) -> Result<TypedModule> {
    let source = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;
    parse_source(&source, path)
}

/// Parse TypeScript source code and return a TypedModule.
pub fn parse_source(source: &str, path: &Path) -> Result<TypedModule> {
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(
        Lrc::new(FileName::Real(path.to_path_buf())),
        source.to_string(),
    );

    let is_tsx = path
        .extension()
        .map_or(false, |ext| ext == "tsx" || ext == "jsx");

    let lexer = Lexer::new(
        Syntax::Typescript(TsSyntax {
            tsx: is_tsx,
            decorators: true,
            ..Default::default()
        }),
        swc_ecma_ast::EsVersion::latest(),
        SourceFileInput::from(&*fm),
        None,
    );

    let mut parser = SwcParser::new_from(lexer);
    let module = parser
        .parse_module()
        .map_err(|e| anyhow::anyhow!("Parse error: {:?}", e))?;

    // Report any non-fatal errors
    for err in parser.take_errors() {
        eprintln!("Warning: {:?}", err);
    }

    let body = convert_module_items(&module.body);

    Ok(TypedModule {
        source_path: path.to_path_buf(),
        body,
    })
}

// ---------------------------------------------------------------------------
// Module items → Statements
// ---------------------------------------------------------------------------

fn convert_module_items(items: &[swc::ModuleItem]) -> Vec<TypedStatement> {
    items.iter().filter_map(convert_module_item).collect()
}

fn convert_module_item(item: &swc::ModuleItem) -> Option<TypedStatement> {
    match item {
        swc::ModuleItem::Stmt(stmt) => convert_stmt(stmt),
        swc::ModuleItem::ModuleDecl(decl) => convert_module_decl(decl),
    }
}

fn convert_module_decl(decl: &swc::ModuleDecl) -> Option<TypedStatement> {
    match decl {
        swc::ModuleDecl::Import(import) => Some(convert_import(import)),
        swc::ModuleDecl::ExportDecl(export) => {
            let inner = convert_stmt(&swc::Stmt::Decl(export.decl.clone()))?;
            Some(TypedStatement::Export(TypedExport {
                declaration: Some(Box::new(inner)),
                default: false,
            }))
        }
        swc::ModuleDecl::ExportDefaultDecl(export) => {
            let inner = convert_default_decl(&export.decl)?;
            Some(TypedStatement::Export(TypedExport {
                declaration: Some(Box::new(inner)),
                default: true,
            }))
        }
        swc::ModuleDecl::ExportDefaultExpr(export) => {
            let expr = convert_expr(&export.expr);
            Some(TypedStatement::Export(TypedExport {
                declaration: Some(Box::new(TypedStatement::ExprStmt(expr))),
                default: true,
            }))
        }
        _ => None,
    }
}

fn convert_default_decl(decl: &swc::DefaultDecl) -> Option<TypedStatement> {
    match decl {
        swc::DefaultDecl::Fn(fn_expr) => {
            let name = fn_expr
                .ident
                .as_ref()
                .map(|i| i.sym.to_string())
                .unwrap_or_else(|| "default".to_string());
            let func = convert_function(&fn_expr.function, &name);
            Some(TypedStatement::FnDecl(func))
        }
        _ => None,
    }
}

fn convert_import(import: &swc::ImportDecl) -> TypedStatement {
    let specifiers = import
        .specifiers
        .iter()
        .map(|s| match s {
            swc::ImportSpecifier::Named(n) => {
                let local = n.local.sym.to_string();
                let imported = n.imported.as_ref().map(|i| match i {
                    swc::ModuleExportName::Ident(id) => id.sym.to_string(),
                    swc::ModuleExportName::Str(s) => wtf8_to_string(&s.value),
                });
                ImportSpecifier::Named { local, imported }
            }
            swc::ImportSpecifier::Default(d) => ImportSpecifier::Default(d.local.sym.to_string()),
            swc::ImportSpecifier::Namespace(n) => {
                ImportSpecifier::Namespace(n.local.sym.to_string())
            }
        })
        .collect();

    TypedStatement::Import(TypedImport {
        source: wtf8_to_string(&import.src.value),
        specifiers,
    })
}

// ---------------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------------

fn convert_stmt(stmt: &swc::Stmt) -> Option<TypedStatement> {
    match stmt {
        swc::Stmt::Decl(decl) => convert_decl(decl),
        swc::Stmt::Expr(expr_stmt) => Some(TypedStatement::ExprStmt(convert_expr(&expr_stmt.expr))),
        swc::Stmt::Return(ret) => Some(TypedStatement::Return(
            ret.arg.as_ref().map(|e| convert_expr(e)),
        )),
        swc::Stmt::If(if_stmt) => Some(convert_if_stmt(if_stmt)),
        swc::Stmt::Block(block) => Some(TypedStatement::Block(
            block.stmts.iter().filter_map(convert_stmt).collect(),
        )),
        swc::Stmt::ForOf(for_of) => convert_for_of(for_of),
        swc::Stmt::Switch(switch) => {
            let discriminant = convert_expr(&switch.discriminant);
            let cases = switch
                .cases
                .iter()
                .map(|case| TypedSwitchCase {
                    test: case.test.as_ref().map(|t| convert_expr(t)),
                    body: case.cons.iter().filter_map(|s| convert_stmt(s)).collect(),
                })
                .collect();
            Some(TypedStatement::Switch(TypedSwitchStmt {
                discriminant,
                cases,
            }))
        }
        swc::Stmt::While(while_stmt) => Some(convert_while_stmt(while_stmt)),
        swc::Stmt::For(for_stmt) => Some(convert_for_stmt(for_stmt)),
        swc::Stmt::Try(try_stmt) => {
            let try_body: Vec<TypedStatement> = try_stmt
                .block
                .stmts
                .iter()
                .filter_map(convert_stmt)
                .collect();
            let (catch_param, catch_body) = if let Some(ref handler) = try_stmt.handler {
                let param = handler.param.as_ref().map(|p| extract_binding_name(p));
                let body: Vec<TypedStatement> =
                    handler.body.stmts.iter().filter_map(convert_stmt).collect();
                (param, body)
            } else {
                (None, Vec::new())
            };
            let finally_body = try_stmt
                .finalizer
                .as_ref()
                .map(|f| f.stmts.iter().filter_map(convert_stmt).collect());
            Some(TypedStatement::TryCatch(TypedTryCatchStmt {
                try_body,
                catch_param,
                catch_body,
                finally_body,
            }))
        }
        swc::Stmt::Throw(throw) => Some(TypedStatement::Throw(convert_expr(&throw.arg))),
        _ => Some(TypedStatement::ExprStmt(TypedExpr::Unsupported(format!(
            "{:?}",
            std::mem::discriminant(stmt)
        )))),
    }
}

fn convert_decl(decl: &swc::Decl) -> Option<TypedStatement> {
    match decl {
        swc::Decl::Var(var_decl) => {
            // Convert first declarator (most common case)
            let first = var_decl.decls.first()?;
            let kind = match var_decl.kind {
                swc::VarDeclKind::Const => VarKind::Const,
                swc::VarDeclKind::Let => VarKind::Let,
                swc::VarDeclKind::Var => VarKind::Var,
            };

            // Handle object destructuring: const { x, y } = obj
            if let swc::Pat::Object(obj_pat) = &first.name {
                let init_expr = first.init.as_ref().map(|e| convert_expr(e))?;
                // Create a temp var for the init expression
                let tmp_name = format!("__destr_{}", obj_pat.props.len());
                let mut stmts = vec![TypedStatement::VarDecl(TypedVarDecl {
                    name: tmp_name.clone(),
                    kind,
                    type_annotation: None,
                    init: Some(init_expr),
                })];
                // Create individual VarDecl for each property
                for prop in &obj_pat.props {
                    let prop_name = match prop {
                        swc::ObjectPatProp::KeyValue(kv) => match &kv.key {
                            swc::PropName::Ident(id) => id.sym.to_string(),
                            _ => continue,
                        },
                        swc::ObjectPatProp::Assign(a) => a.key.sym.to_string(),
                        _ => continue,
                    };
                    stmts.push(TypedStatement::VarDecl(TypedVarDecl {
                        name: prop_name.clone(),
                        kind,
                        type_annotation: None,
                        init: Some(TypedExpr::MemberAccess {
                            object: Box::new(TypedExpr::Identifier(tmp_name.clone())),
                            property: prop_name,
                        }),
                    }));
                }
                return Some(TypedStatement::Block(stmts));
            }

            // Handle array destructuring: const [a, b] = arr
            if let swc::Pat::Array(arr_pat) = &first.name {
                let init_expr = first.init.as_ref().map(|e| convert_expr(e))?;
                let tmp_name = format!("__destr_arr_{}", arr_pat.elems.len());
                let mut stmts = vec![TypedStatement::VarDecl(TypedVarDecl {
                    name: tmp_name.clone(),
                    kind,
                    type_annotation: None,
                    init: Some(init_expr),
                })];
                for (i, elem) in arr_pat.elems.iter().enumerate() {
                    if let Some(pat) = elem {
                        let elem_name = extract_binding_name(pat);
                        stmts.push(TypedStatement::VarDecl(TypedVarDecl {
                            name: elem_name,
                            kind,
                            type_annotation: None,
                            init: Some(TypedExpr::MemberAccess {
                                object: Box::new(TypedExpr::Identifier(tmp_name.clone())),
                                property: i.to_string(),
                            }),
                        }));
                    }
                }
                return Some(TypedStatement::Block(stmts));
            }

            let name = extract_binding_name(&first.name);
            let type_annotation = extract_type_ann_from_pat(&first.name);
            let init = first.init.as_ref().map(|e| convert_expr(e));

            Some(TypedStatement::VarDecl(TypedVarDecl {
                name,
                kind,
                type_annotation,
                init,
            }))
        }
        swc::Decl::Fn(fn_decl) => {
            let func = convert_function(&fn_decl.function, &fn_decl.ident.sym.to_string());
            Some(TypedStatement::FnDecl(func))
        }
        swc::Decl::TsInterface(iface) => Some(convert_interface(iface)),
        swc::Decl::TsTypeAlias(alias) => Some(convert_type_alias(alias)),
        swc::Decl::Class(class_decl) => Some(convert_class_decl(class_decl)),
        _ => None,
    }
}

fn convert_function(func: &swc::Function, name: &str) -> TypedFnDecl {
    let params = func.params.iter().map(|p| convert_param(&p.pat)).collect();

    let return_type = func
        .return_type
        .as_ref()
        .map(|rt| convert_type_annotation(&rt.type_ann));

    let type_params = func
        .type_params
        .as_ref()
        .map(|tp| convert_type_params(tp))
        .unwrap_or_default();

    let body = func
        .body
        .as_ref()
        .map(|b| b.stmts.iter().filter_map(convert_stmt).collect())
        .unwrap_or_default();

    TypedFnDecl {
        name: name.to_string(),
        params,
        return_type,
        body,
        is_async: func.is_async,
        type_params,
    }
}

fn convert_class_decl(class_decl: &swc::ClassDecl) -> TypedStatement {
    let name = class_decl.ident.sym.to_string();
    let class = &class_decl.class;

    let mut constructor = None;
    let mut methods = Vec::new();
    let mut properties = Vec::new();

    for member in &class.body {
        match member {
            swc::ClassMember::Constructor(ctor) => {
                let params: Vec<TypedParam> = ctor
                    .params
                    .iter()
                    .map(|p| match p {
                        swc::ParamOrTsParamProp::Param(param) => convert_param(&param.pat),
                        swc::ParamOrTsParamProp::TsParamProp(ts_prop) => match &ts_prop.param {
                            swc::TsParamPropParam::Ident(ident) => TypedParam {
                                name: ident.sym.to_string(),
                                type_annotation: ident
                                    .type_ann
                                    .as_ref()
                                    .map(|ta| convert_type_annotation(&ta.type_ann)),
                                default_value: None,
                                is_rest: false,
                            },
                            swc::TsParamPropParam::Assign(assign) => {
                                let mut param = convert_param(&assign.left);
                                param.default_value = Some(convert_expr(&assign.right));
                                param
                            }
                        },
                    })
                    .collect();

                let body: Vec<TypedStatement> = ctor
                    .body
                    .as_ref()
                    .map(|b| b.stmts.iter().filter_map(convert_stmt).collect())
                    .unwrap_or_default();

                constructor = Some(TypedFnDecl {
                    name: "constructor".to_string(),
                    params,
                    return_type: None,
                    body,
                    is_async: false,
                    type_params: Vec::new(),
                });
            }
            swc::ClassMember::Method(method) => {
                let method_name = match &method.key {
                    swc::PropName::Ident(id) => id.sym.to_string(),
                    swc::PropName::Str(s) => wtf8_to_string(&s.value),
                    _ => continue,
                };
                let func = convert_function(&method.function, &method_name);
                methods.push(func);
            }
            swc::ClassMember::ClassProp(prop) => {
                let prop_name = match &prop.key {
                    swc::PropName::Ident(id) => id.sym.to_string(),
                    swc::PropName::Str(s) => wtf8_to_string(&s.value),
                    _ => continue,
                };
                let type_annotation = prop
                    .type_ann
                    .as_ref()
                    .map(|ta| convert_type_annotation(&ta.type_ann));
                let value = prop.value.as_ref().map(|e| convert_expr(e));

                properties.push(TypedClassProperty {
                    name: prop_name,
                    type_annotation,
                    value,
                });
            }
            _ => {} // Skip static methods, accessories, etc for now
        }
    }

    TypedStatement::ClassDecl(TypedClassDecl {
        name,
        super_class: class.super_class.as_ref().and_then(|sc| {
            if let swc::Expr::Ident(id) = sc.as_ref() {
                Some(id.sym.to_string())
            } else {
                None
            }
        }),
        constructor,
        methods,
        properties,
    })
}

fn convert_param(pat: &swc::Pat) -> TypedParam {
    match pat {
        swc::Pat::Ident(ident) => TypedParam {
            name: ident.sym.to_string(),
            type_annotation: ident
                .type_ann
                .as_ref()
                .map(|ta| convert_type_annotation(&ta.type_ann)),
            default_value: None,
            is_rest: false,
        },
        swc::Pat::Object(obj) => {
            let fields: Vec<ObjectPatternField> = obj
                .props
                .iter()
                .filter_map(|p| match p {
                    swc::ObjectPatProp::KeyValue(kv) => {
                        let key = match &kv.key {
                            swc::PropName::Ident(id) => id.sym.to_string(),
                            _ => return None,
                        };
                        let value = match &*kv.value {
                            swc::Pat::Ident(id) => Some(id.sym.to_string()),
                            _ => None,
                        };
                        Some(ObjectPatternField {
                            key,
                            value,
                            default: None,
                        })
                    }
                    swc::ObjectPatProp::Assign(assign) => Some(ObjectPatternField {
                        key: assign.key.sym.to_string(),
                        value: None,
                        default: assign.value.as_ref().map(|e| convert_expr(e)),
                    }),
                    swc::ObjectPatProp::Rest(_) => None,
                })
                .collect();

            let type_annotation = obj
                .type_ann
                .as_ref()
                .map(|ta| convert_type_annotation(&ta.type_ann));

            TypedParam {
                name: format!(
                    "{{ {} }}",
                    fields
                        .iter()
                        .map(|f| f.key.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                type_annotation,
                default_value: None,
                is_rest: false,
            }
        }
        swc::Pat::Rest(rest) => {
            let inner = convert_param(&rest.arg);
            TypedParam {
                is_rest: true,
                ..inner
            }
        }
        swc::Pat::Assign(assign) => {
            let inner = convert_param(&assign.left);
            TypedParam {
                default_value: Some(convert_expr(&assign.right)),
                ..inner
            }
        }
        _ => TypedParam {
            name: "<pattern>".to_string(),
            type_annotation: None,
            default_value: None,
            is_rest: false,
        },
    }
}

fn convert_if_stmt(if_stmt: &swc::IfStmt) -> TypedStatement {
    let condition = convert_expr(&if_stmt.test);
    let then_branch = match &*if_stmt.cons {
        swc::Stmt::Block(block) => block.stmts.iter().filter_map(convert_stmt).collect(),
        other => convert_stmt(other).into_iter().collect(),
    };
    let else_branch = if_stmt.alt.as_ref().map(|alt| match &**alt {
        swc::Stmt::Block(block) => block.stmts.iter().filter_map(convert_stmt).collect(),
        other => convert_stmt(other).into_iter().collect(),
    });

    TypedStatement::If(TypedIfStmt {
        condition,
        then_branch,
        else_branch,
    })
}

fn convert_for_of(for_of: &swc::ForOfStmt) -> Option<TypedStatement> {
    let binding = match &for_of.left {
        swc::ForHead::VarDecl(var_decl) => {
            let first = var_decl.decls.first()?;
            extract_binding_name(&first.name)
        }
        swc::ForHead::Pat(pat) => extract_pat_name(pat),
        _ => "<unknown>".to_string(),
    };

    let iterable = convert_expr(&for_of.right);
    let body = match &*for_of.body {
        swc::Stmt::Block(block) => block.stmts.iter().filter_map(convert_stmt).collect(),
        other => convert_stmt(other).into_iter().collect(),
    };

    Some(TypedStatement::ForOf(TypedForOfStmt {
        binding,
        iterable,
        body,
    }))
}

fn convert_while_stmt(while_stmt: &swc::WhileStmt) -> TypedStatement {
    let condition = convert_expr(&while_stmt.test);
    let body = match &*while_stmt.body {
        swc::Stmt::Block(block) => block.stmts.iter().filter_map(convert_stmt).collect(),
        other => convert_stmt(other).into_iter().collect(),
    };
    TypedStatement::While(TypedWhileStmt { condition, body })
}

fn convert_for_stmt(for_stmt: &swc::ForStmt) -> TypedStatement {
    let init = for_stmt.init.as_ref().map(|init| {
        Box::new(match init {
            swc::VarDeclOrExpr::VarDecl(var_decl) => {
                convert_decl(&swc::Decl::Var(var_decl.clone())).unwrap_or(TypedStatement::ExprStmt(
                    TypedExpr::Unsupported("for-init".to_string()),
                ))
            }
            swc::VarDeclOrExpr::Expr(expr) => TypedStatement::ExprStmt(convert_expr(expr)),
        })
    });
    let condition = for_stmt.test.as_ref().map(|e| convert_expr(e));
    let update = for_stmt.update.as_ref().map(|e| convert_expr(e));
    let body = match &*for_stmt.body {
        swc::Stmt::Block(block) => block.stmts.iter().filter_map(convert_stmt).collect(),
        other => convert_stmt(other).into_iter().collect(),
    };
    TypedStatement::For(TypedForStmt {
        init,
        condition,
        update,
        body,
    })
}

// ---------------------------------------------------------------------------
// Interfaces & Type Aliases
// ---------------------------------------------------------------------------

fn convert_interface(iface: &swc::TsInterfaceDecl) -> TypedStatement {
    let fields = iface
        .body
        .body
        .iter()
        .filter_map(|member| {
            if let swc::TsTypeElement::TsPropertySignature(prop) = member {
                let name = match &*prop.key {
                    swc::Expr::Ident(id) => id.sym.to_string(),
                    _ => return None,
                };
                let type_annotation = prop
                    .type_ann
                    .as_ref()
                    .map(|ta| convert_type_annotation(&ta.type_ann))
                    .unwrap_or(TypeAnnotation::Primitive(PrimitiveType::Any));

                Some(TypedField {
                    name,
                    type_annotation,
                    optional: prop.optional,
                    readonly: prop.readonly,
                })
            } else {
                None
            }
        })
        .collect();

    let type_params = iface
        .type_params
        .as_ref()
        .map(|tp| convert_type_params(tp))
        .unwrap_or_default();

    let extends = iface
        .extends
        .iter()
        .filter_map(|ext| {
            if let swc::Expr::Ident(id) = &*ext.expr {
                Some(id.sym.to_string())
            } else {
                None
            }
        })
        .collect();

    TypedStatement::InterfaceDecl(TypedInterfaceDecl {
        name: iface.id.sym.to_string(),
        fields,
        type_params,
        extends,
    })
}

fn convert_type_alias(alias: &swc::TsTypeAliasDecl) -> TypedStatement {
    let type_params = alias
        .type_params
        .as_ref()
        .map(|tp| convert_type_params(tp))
        .unwrap_or_default();

    TypedStatement::TypeAlias(TypedTypeAlias {
        name: alias.id.sym.to_string(),
        type_params,
        value: convert_type_annotation(&alias.type_ann),
    })
}

// ---------------------------------------------------------------------------
// Type Annotations — THE KEY CONVERSION
// ---------------------------------------------------------------------------

fn convert_type_annotation(ts_type: &swc::TsType) -> TypeAnnotation {
    match ts_type {
        swc::TsType::TsKeywordType(kw) => {
            let prim = match kw.kind {
                swc::TsKeywordTypeKind::TsNumberKeyword => PrimitiveType::Number,
                swc::TsKeywordTypeKind::TsStringKeyword => PrimitiveType::String,
                swc::TsKeywordTypeKind::TsBooleanKeyword => PrimitiveType::Boolean,
                swc::TsKeywordTypeKind::TsNullKeyword => PrimitiveType::Null,
                swc::TsKeywordTypeKind::TsUndefinedKeyword => PrimitiveType::Undefined,
                swc::TsKeywordTypeKind::TsVoidKeyword => PrimitiveType::Void,
                swc::TsKeywordTypeKind::TsNeverKeyword => PrimitiveType::Never,
                swc::TsKeywordTypeKind::TsAnyKeyword => PrimitiveType::Any,
                swc::TsKeywordTypeKind::TsUnknownKeyword => PrimitiveType::Unknown,
                swc::TsKeywordTypeKind::TsBigIntKeyword => PrimitiveType::BigInt,
                swc::TsKeywordTypeKind::TsSymbolKeyword => PrimitiveType::Symbol,
                swc::TsKeywordTypeKind::TsObjectKeyword => PrimitiveType::Object,
                _ => PrimitiveType::Any,
            };
            TypeAnnotation::Primitive(prim)
        }

        swc::TsType::TsTypeRef(type_ref) => {
            let name = match &type_ref.type_name {
                swc::TsEntityName::Ident(id) => id.sym.to_string(),
                swc::TsEntityName::TsQualifiedName(qn) => {
                    format!("{}.{}", qualified_name_to_string(&qn.left), qn.right.sym)
                }
            };

            match type_ref.type_params.as_ref() {
                Some(params) if !params.params.is_empty() => {
                    // Check for Array<T> shorthand
                    if name == "Array" && params.params.len() == 1 {
                        TypeAnnotation::Array(Box::new(convert_type_annotation(&params.params[0])))
                    } else {
                        let args = params
                            .params
                            .iter()
                            .map(|p| convert_type_annotation(p))
                            .collect();
                        TypeAnnotation::Generic(name, args)
                    }
                }
                _ => TypeAnnotation::Reference(name),
            }
        }

        swc::TsType::TsArrayType(arr) => {
            TypeAnnotation::Array(Box::new(convert_type_annotation(&arr.elem_type)))
        }

        swc::TsType::TsTupleType(tuple) => TypeAnnotation::Tuple(
            tuple
                .elem_types
                .iter()
                .map(|e| convert_type_annotation(&e.ty))
                .collect(),
        ),

        swc::TsType::TsFnOrConstructorType(swc::TsFnOrConstructorType::TsFnType(fn_type)) => {
            let params = fn_type.params.iter().map(|p| convert_fn_param(p)).collect();
            let return_type = Box::new(convert_type_annotation(&fn_type.type_ann.type_ann));
            TypeAnnotation::Function(FnTypeAnnotation {
                params,
                return_type,
            })
        }

        swc::TsType::TsUnionOrIntersectionType(union_or_intersection) => {
            match union_or_intersection {
                swc::TsUnionOrIntersectionType::TsUnionType(union_type) => TypeAnnotation::Union(
                    union_type
                        .types
                        .iter()
                        .map(|t| convert_type_annotation(t))
                        .collect(),
                ),
                swc::TsUnionOrIntersectionType::TsIntersectionType(intersection) => {
                    TypeAnnotation::Intersection(
                        intersection
                            .types
                            .iter()
                            .map(|t| convert_type_annotation(t))
                            .collect(),
                    )
                }
            }
        }

        swc::TsType::TsTypeLit(lit) => {
            let fields = lit
                .members
                .iter()
                .filter_map(|member| {
                    if let swc::TsTypeElement::TsPropertySignature(prop) = member {
                        let name = match &*prop.key {
                            swc::Expr::Ident(id) => id.sym.to_string(),
                            _ => return None,
                        };
                        let type_annotation = prop
                            .type_ann
                            .as_ref()
                            .map(|ta| convert_type_annotation(&ta.type_ann))
                            .unwrap_or(TypeAnnotation::Primitive(PrimitiveType::Any));
                        Some(TypedField {
                            name,
                            type_annotation,
                            optional: prop.optional,
                            readonly: prop.readonly,
                        })
                    } else {
                        None
                    }
                })
                .collect();
            TypeAnnotation::ObjectLiteral(fields)
        }

        swc::TsType::TsLitType(lit) => match &lit.lit {
            swc::TsLit::Str(s) => {
                TypeAnnotation::Literal(LiteralType::String(wtf8_to_string(&s.value)))
            }
            swc::TsLit::Number(n) => TypeAnnotation::Literal(LiteralType::Number(n.value)),
            swc::TsLit::Bool(b) => TypeAnnotation::Literal(LiteralType::Boolean(b.value)),
            _ => TypeAnnotation::Primitive(PrimitiveType::Any),
        },

        swc::TsType::TsParenthesizedType(paren) => {
            TypeAnnotation::Paren(Box::new(convert_type_annotation(&paren.type_ann)))
        }

        swc::TsType::TsTypeOperator(op) => {
            let kind = match op.op {
                swc::TsTypeOperatorOp::KeyOf => TypeOperatorKind::KeyOf,
                swc::TsTypeOperatorOp::ReadOnly => TypeOperatorKind::Readonly,
                swc::TsTypeOperatorOp::Unique => TypeOperatorKind::Unique,
            };
            TypeAnnotation::TypeOperator(kind, Box::new(convert_type_annotation(&op.type_ann)))
        }

        _ => TypeAnnotation::Primitive(PrimitiveType::Any),
    }
}

fn convert_fn_param(param: &swc::TsFnParam) -> TypedParam {
    match param {
        swc::TsFnParam::Ident(ident) => TypedParam {
            name: ident.sym.to_string(),
            type_annotation: ident
                .type_ann
                .as_ref()
                .map(|ta| convert_type_annotation(&ta.type_ann)),
            default_value: None,
            is_rest: false,
        },
        _ => TypedParam {
            name: "<param>".to_string(),
            type_annotation: None,
            default_value: None,
            is_rest: false,
        },
    }
}

fn convert_type_params(params: &swc::TsTypeParamDecl) -> Vec<TypeParam> {
    params
        .params
        .iter()
        .map(|p| TypeParam {
            name: p.name.sym.to_string(),
            constraint: p
                .constraint
                .as_ref()
                .map(|c| Box::new(convert_type_annotation(c))),
            default: p
                .default
                .as_ref()
                .map(|d| Box::new(convert_type_annotation(d))),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

fn convert_expr(expr: &swc::Expr) -> TypedExpr {
    match expr {
        swc::Expr::Lit(lit) => convert_lit(lit),
        swc::Expr::Ident(id) => TypedExpr::Identifier(id.sym.to_string()),

        swc::Expr::Bin(bin) => TypedExpr::BinaryOp {
            op: convert_binary_op(bin.op),
            left: Box::new(convert_expr(&bin.left)),
            right: Box::new(convert_expr(&bin.right)),
        },

        swc::Expr::Unary(un) => TypedExpr::UnaryOp {
            op: convert_unary_op(un.op),
            operand: Box::new(convert_expr(&un.arg)),
        },

        swc::Expr::Assign(assign) => TypedExpr::Assignment {
            op: convert_assign_op(assign.op),
            target: Box::new(convert_assign_target(&assign.left)),
            value: Box::new(convert_expr(&assign.right)),
        },

        swc::Expr::Member(member) => {
            let object = Box::new(convert_expr(&member.obj));
            match &member.prop {
                swc::MemberProp::Ident(id) => TypedExpr::MemberAccess {
                    object,
                    property: id.sym.to_string(),
                },
                swc::MemberProp::Computed(comp) => TypedExpr::ComputedAccess {
                    object,
                    index: Box::new(convert_expr(&comp.expr)),
                },
                _ => TypedExpr::Unsupported("PrivateName member".to_string()),
            }
        }

        swc::Expr::Call(call) => {
            let callee = match &call.callee {
                swc::Callee::Expr(e) => Box::new(convert_expr(e)),
                swc::Callee::Super(_) => Box::new(TypedExpr::Identifier("super".to_string())),
                _ => Box::new(TypedExpr::Unsupported("import call".to_string())),
            };
            let args = call
                .args
                .iter()
                .map(|a| {
                    if a.spread.is_some() {
                        TypedExpr::Spread(Box::new(convert_expr(&a.expr)))
                    } else {
                        convert_expr(&a.expr)
                    }
                })
                .collect();
            let type_args = call
                .type_args
                .as_ref()
                .map(|ta| {
                    ta.params
                        .iter()
                        .map(|t| convert_type_annotation(t))
                        .collect()
                })
                .unwrap_or_default();

            TypedExpr::Call {
                callee,
                args,
                type_args,
            }
        }

        swc::Expr::Arrow(arrow) => {
            let params = arrow.params.iter().map(|p| convert_param(p)).collect();
            let return_type = arrow
                .return_type
                .as_ref()
                .map(|rt| convert_type_annotation(&rt.type_ann));
            let body = match &*arrow.body {
                swc::BlockStmtOrExpr::BlockStmt(block) => {
                    ArrowBody::Block(block.stmts.iter().filter_map(convert_stmt).collect())
                }
                swc::BlockStmtOrExpr::Expr(expr) => ArrowBody::Expr(Box::new(convert_expr(expr))),
            };

            TypedExpr::ArrowFunction {
                params,
                return_type,
                body,
                is_async: arrow.is_async,
            }
        }

        swc::Expr::Object(obj) => {
            let props = obj
                .props
                .iter()
                .filter_map(|p| match p {
                    swc::PropOrSpread::Prop(prop) => convert_object_prop(prop),
                    swc::PropOrSpread::Spread(spread) => Some(ObjectProperty {
                        key: "...".to_string(),
                        value: convert_expr(&spread.expr),
                        shorthand: false,
                        spread: true,
                    }),
                })
                .collect();
            TypedExpr::ObjectLiteral(props)
        }

        swc::Expr::Array(arr) => {
            let elems = arr
                .elems
                .iter()
                .filter_map(|e| e.as_ref().map(|elem| convert_expr(&elem.expr)))
                .collect();
            TypedExpr::ArrayLiteral(elems)
        }

        swc::Expr::Cond(cond) => TypedExpr::Conditional {
            condition: Box::new(convert_expr(&cond.test)),
            consequent: Box::new(convert_expr(&cond.cons)),
            alternate: Box::new(convert_expr(&cond.alt)),
        },

        swc::Expr::Tpl(tpl) => {
            let mut parts = Vec::new();
            for (i, quasi) in tpl.quasis.iter().enumerate() {
                let text = quasi.raw.to_string(); // Atom has Display
                if !text.is_empty() {
                    parts.push(TemplatePart::String(text));
                }
                if let Some(expr) = tpl.exprs.get(i) {
                    parts.push(TemplatePart::Expr(convert_expr(expr)));
                }
            }
            TypedExpr::TemplateLiteral(parts)
        }

        swc::Expr::Paren(paren) => convert_expr(&paren.expr),

        swc::Expr::Await(await_expr) => TypedExpr::Await(Box::new(convert_expr(&await_expr.arg))),

        swc::Expr::TsAs(ts_as) => TypedExpr::TypeAssertion {
            expr: Box::new(convert_expr(&ts_as.expr)),
            type_annotation: convert_type_annotation(&ts_as.type_ann),
        },

        swc::Expr::JSXElement(jsx) => TypedExpr::JSXElement(convert_jsx_element(jsx)),

        swc::Expr::JSXFragment(frag) => {
            let children = frag.children.iter().filter_map(convert_jsx_child).collect();
            TypedExpr::JSXFragment(children)
        }

        swc::Expr::New(new_expr) => {
            let callee = Box::new(convert_expr(&new_expr.callee));
            let args = new_expr
                .args
                .as_ref()
                .map(|a| a.iter().map(|arg| convert_expr(&arg.expr)).collect())
                .unwrap_or_default();
            TypedExpr::New { callee, args }
        }

        swc::Expr::Update(update) => {
            let arg = convert_expr(&update.arg);
            let one = TypedExpr::NumberLiteral(1.0);
            let op = match update.op {
                swc::UpdateOp::PlusPlus => BinaryOperator::Add,
                swc::UpdateOp::MinusMinus => BinaryOperator::Sub,
            };
            // Desugar i++ / ++i into i = i + 1 (simplified)
            TypedExpr::Assignment {
                op: AssignOperator::Assign,
                target: Box::new(arg.clone()),
                value: Box::new(TypedExpr::BinaryOp {
                    op,
                    left: Box::new(arg),
                    right: Box::new(one),
                }),
            }
        }

        swc::Expr::This(_) => TypedExpr::Identifier("this".to_string()),

        swc::Expr::OptChain(opt) => match opt.base.as_ref() {
            swc::OptChainBase::Member(member) => {
                let object = Box::new(convert_expr(&member.obj));
                let property = match &member.prop {
                    swc::MemberProp::Ident(id) => id.sym.to_string(),
                    other => format!("{:?}", other),
                };
                TypedExpr::OptionalChain { object, property }
            }
            swc::OptChainBase::Call(call) => {
                let callee = Box::new(convert_expr(&call.callee));
                let args = call.args.iter().map(|a| convert_expr(&a.expr)).collect();
                TypedExpr::Call {
                    callee,
                    args,
                    type_args: Vec::new(),
                }
            }
        },

        _ => TypedExpr::Unsupported(format!("{:?}", std::mem::discriminant(expr))),
    }
}

fn convert_lit(lit: &swc::Lit) -> TypedExpr {
    match lit {
        swc::Lit::Num(n) => TypedExpr::NumberLiteral(n.value),
        swc::Lit::Str(s) => TypedExpr::StringLiteral(wtf8_to_string(&s.value)),
        swc::Lit::Bool(b) => TypedExpr::BoolLiteral(b.value),
        swc::Lit::Null(_) => TypedExpr::Null,
        _ => TypedExpr::Unsupported(format!("{:?}", std::mem::discriminant(lit))),
    }
}

fn convert_object_prop(prop: &swc::Prop) -> Option<ObjectProperty> {
    match prop {
        swc::Prop::KeyValue(kv) => {
            let key = match &kv.key {
                swc::PropName::Ident(id) => id.sym.to_string(),
                swc::PropName::Str(s) => wtf8_to_string(&s.value),
                swc::PropName::Num(n) => n.value.to_string(),
                _ => return None,
            };
            Some(ObjectProperty {
                key,
                value: convert_expr(&kv.value),
                shorthand: false,
                spread: false,
            })
        }
        swc::Prop::Shorthand(id) => Some(ObjectProperty {
            key: id.sym.to_string(),
            value: TypedExpr::Identifier(id.sym.to_string()),
            shorthand: true,
            spread: false,
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// JSX
// ---------------------------------------------------------------------------

fn convert_jsx_element(elem: &swc::JSXElement) -> TypedJSXElement {
    let tag = match &elem.opening.name {
        swc::JSXElementName::Ident(id) => id.sym.to_string(),
        swc::JSXElementName::JSXMemberExpr(member) => {
            format!("{}.{}", jsx_object_to_string(&member.obj), member.prop.sym)
        }
        swc::JSXElementName::JSXNamespacedName(ns) => {
            format!("{}:{}", ns.ns.sym, ns.name.sym)
        }
    };

    let props = elem
        .opening
        .attrs
        .iter()
        .filter_map(|attr| match attr {
            swc::JSXAttrOrSpread::JSXAttr(jsx_attr) => {
                let name = match &jsx_attr.name {
                    swc::JSXAttrName::Ident(id) => id.sym.to_string(),
                    swc::JSXAttrName::JSXNamespacedName(ns) => {
                        format!("{}:{}", ns.ns.sym, ns.name.sym)
                    }
                };
                let value = match &jsx_attr.value {
                    Some(swc::JSXAttrValue::Str(s)) => {
                        TypedExpr::StringLiteral(wtf8_to_string(&s.value))
                    }
                    Some(swc::JSXAttrValue::JSXExprContainer(container)) => match &container.expr {
                        swc::JSXExpr::Expr(expr) => convert_expr(expr),
                        swc::JSXExpr::JSXEmptyExpr(_) => TypedExpr::Undefined,
                    },
                    Some(swc::JSXAttrValue::JSXElement(elem)) => {
                        TypedExpr::JSXElement(convert_jsx_element(elem))
                    }
                    Some(swc::JSXAttrValue::JSXFragment(frag)) => {
                        let children = frag.children.iter().filter_map(convert_jsx_child).collect();
                        TypedExpr::JSXFragment(children)
                    }
                    None => TypedExpr::BoolLiteral(true), // <Component disabled />
                };
                Some(TypedJSXProp { name, value })
            }
            _ => None,
        })
        .collect();

    let children = elem.children.iter().filter_map(convert_jsx_child).collect();

    TypedJSXElement {
        tag,
        props,
        children,
        self_closing: elem.opening.self_closing,
    }
}

fn convert_jsx_child(child: &swc::JSXElementChild) -> Option<TypedJSXChild> {
    match child {
        swc::JSXElementChild::JSXElement(elem) => {
            Some(TypedJSXChild::Element(convert_jsx_element(elem)))
        }
        swc::JSXElementChild::JSXText(text) => {
            let value = text.value.to_string(); // Atom has Display
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(TypedJSXChild::Text(trimmed.to_string()))
            }
        }
        swc::JSXElementChild::JSXExprContainer(container) => match &container.expr {
            swc::JSXExpr::Expr(expr) => Some(TypedJSXChild::Expr(convert_expr(expr))),
            swc::JSXExpr::JSXEmptyExpr(_) => None,
        },
        swc::JSXElementChild::JSXFragment(frag) => {
            let children = frag.children.iter().filter_map(convert_jsx_child).collect();
            Some(TypedJSXChild::Fragment(children))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Operator conversions
// ---------------------------------------------------------------------------

fn convert_binary_op(op: swc::BinaryOp) -> BinaryOperator {
    match op {
        swc::BinaryOp::Add => BinaryOperator::Add,
        swc::BinaryOp::Sub => BinaryOperator::Sub,
        swc::BinaryOp::Mul => BinaryOperator::Mul,
        swc::BinaryOp::Div => BinaryOperator::Div,
        swc::BinaryOp::Mod => BinaryOperator::Mod,
        swc::BinaryOp::EqEq => BinaryOperator::Eq,
        swc::BinaryOp::NotEq => BinaryOperator::NotEq,
        swc::BinaryOp::EqEqEq => BinaryOperator::StrictEq,
        swc::BinaryOp::NotEqEq => BinaryOperator::StrictNotEq,
        swc::BinaryOp::Lt => BinaryOperator::Lt,
        swc::BinaryOp::LtEq => BinaryOperator::LtEq,
        swc::BinaryOp::Gt => BinaryOperator::Gt,
        swc::BinaryOp::GtEq => BinaryOperator::GtEq,
        swc::BinaryOp::LogicalAnd => BinaryOperator::And,
        swc::BinaryOp::LogicalOr => BinaryOperator::Or,
        swc::BinaryOp::BitAnd => BinaryOperator::BitAnd,
        swc::BinaryOp::BitOr => BinaryOperator::BitOr,
        swc::BinaryOp::BitXor => BinaryOperator::BitXor,
        swc::BinaryOp::LShift => BinaryOperator::Shl,
        swc::BinaryOp::RShift => BinaryOperator::Shr,
        swc::BinaryOp::ZeroFillRShift => BinaryOperator::UShr,
        swc::BinaryOp::NullishCoalescing => BinaryOperator::NullishCoalesce,
        swc::BinaryOp::Exp => BinaryOperator::Exp,
        swc::BinaryOp::In => BinaryOperator::In,
        swc::BinaryOp::InstanceOf => BinaryOperator::InstanceOf,
    }
}

fn convert_unary_op(op: swc::UnaryOp) -> UnaryOperator {
    match op {
        swc::UnaryOp::Minus => UnaryOperator::Neg,
        swc::UnaryOp::Plus => UnaryOperator::Pos,
        swc::UnaryOp::Bang => UnaryOperator::Not,
        swc::UnaryOp::Tilde => UnaryOperator::BitNot,
        swc::UnaryOp::TypeOf => UnaryOperator::TypeOf,
        swc::UnaryOp::Void => UnaryOperator::Void,
        swc::UnaryOp::Delete => UnaryOperator::Delete,
    }
}

fn convert_assign_op(op: swc::AssignOp) -> AssignOperator {
    match op {
        swc::AssignOp::Assign => AssignOperator::Assign,
        swc::AssignOp::AddAssign => AssignOperator::AddAssign,
        swc::AssignOp::SubAssign => AssignOperator::SubAssign,
        swc::AssignOp::MulAssign => AssignOperator::MulAssign,
        swc::AssignOp::DivAssign => AssignOperator::DivAssign,
        swc::AssignOp::ModAssign => AssignOperator::ModAssign,
        swc::AssignOp::BitAndAssign => AssignOperator::BitAndAssign,
        swc::AssignOp::BitOrAssign => AssignOperator::BitOrAssign,
        swc::AssignOp::BitXorAssign => AssignOperator::BitXorAssign,
        swc::AssignOp::LShiftAssign => AssignOperator::ShlAssign,
        swc::AssignOp::RShiftAssign => AssignOperator::ShrAssign,
        swc::AssignOp::ZeroFillRShiftAssign => AssignOperator::UShrAssign,
        swc::AssignOp::NullishAssign => AssignOperator::NullishAssign,
        swc::AssignOp::ExpAssign => AssignOperator::ExpAssign,
        _ => AssignOperator::Assign,
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn extract_binding_name(pat: &swc::Pat) -> String {
    match pat {
        swc::Pat::Ident(id) => id.sym.to_string(),
        swc::Pat::Array(arr) => {
            let names: Vec<String> = arr
                .elems
                .iter()
                .map(|e| {
                    e.as_ref()
                        .map(|p| extract_binding_name(p))
                        .unwrap_or_else(|| "_".to_string())
                })
                .collect();
            format!("[{}]", names.join(", "))
        }
        swc::Pat::Object(obj) => {
            let names: Vec<String> = obj
                .props
                .iter()
                .map(|p| match p {
                    swc::ObjectPatProp::KeyValue(kv) => match &kv.key {
                        swc::PropName::Ident(id) => id.sym.to_string(),
                        _ => "_".to_string(),
                    },
                    swc::ObjectPatProp::Assign(a) => a.key.sym.to_string(),
                    swc::ObjectPatProp::Rest(r) => {
                        format!("...{}", extract_binding_name(&r.arg))
                    }
                })
                .collect();
            format!("{{ {} }}", names.join(", "))
        }
        _ => "<unknown>".to_string(),
    }
}

fn extract_pat_name(pat: &swc::Pat) -> String {
    extract_binding_name(pat)
}

fn extract_type_ann_from_pat(pat: &swc::Pat) -> Option<TypeAnnotation> {
    match pat {
        swc::Pat::Ident(id) => id
            .type_ann
            .as_ref()
            .map(|ta| convert_type_annotation(&ta.type_ann)),
        swc::Pat::Array(arr) => arr
            .type_ann
            .as_ref()
            .map(|ta| convert_type_annotation(&ta.type_ann)),
        swc::Pat::Object(obj) => obj
            .type_ann
            .as_ref()
            .map(|ta| convert_type_annotation(&ta.type_ann)),
        _ => None,
    }
}

fn qualified_name_to_string(name: &swc::TsEntityName) -> String {
    match name {
        swc::TsEntityName::Ident(id) => id.sym.to_string(),
        swc::TsEntityName::TsQualifiedName(qn) => {
            format!("{}.{}", qualified_name_to_string(&qn.left), qn.right.sym)
        }
    }
}

fn jsx_object_to_string(obj: &swc::JSXObject) -> String {
    match obj {
        swc::JSXObject::Ident(id) => id.sym.to_string(),
        swc::JSXObject::JSXMemberExpr(member) => {
            format!("{}.{}", jsx_object_to_string(&member.obj), member.prop.sym)
        }
    }
}

fn convert_assign_target(target: &swc::AssignTarget) -> TypedExpr {
    match target {
        swc::AssignTarget::Simple(simple) => match simple {
            swc::SimpleAssignTarget::Ident(id) => TypedExpr::Identifier(id.sym.to_string()),
            swc::SimpleAssignTarget::Member(member) => {
                let object = Box::new(convert_expr(&member.obj));
                match &member.prop {
                    swc::MemberProp::Ident(id) => TypedExpr::MemberAccess {
                        object,
                        property: id.sym.to_string(),
                    },
                    swc::MemberProp::Computed(comp) => TypedExpr::ComputedAccess {
                        object,
                        index: Box::new(convert_expr(&comp.expr)),
                    },
                    _ => TypedExpr::Unsupported("private assign target".to_string()),
                }
            }
            _ => TypedExpr::Unsupported("complex assign target".to_string()),
        },
        _ => TypedExpr::Unsupported("pattern assign target".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_parse_typed_variable() {
        let source = "const x: number = 5;";
        let module = parse_source(source, &PathBuf::from("test.ts")).unwrap();
        assert_eq!(module.body.len(), 1);

        if let TypedStatement::VarDecl(var) = &module.body[0] {
            assert_eq!(var.name, "x");
            assert_eq!(var.kind, VarKind::Const);
            assert!(matches!(
                var.type_annotation,
                Some(TypeAnnotation::Primitive(PrimitiveType::Number))
            ));
        } else {
            panic!("Expected VarDecl");
        }
    }

    #[test]
    fn test_parse_interface() {
        let source = r#"
            interface Product {
                name: string;
                price: number;
                inStock: boolean;
            }
        "#;
        let module = parse_source(source, &PathBuf::from("test.ts")).unwrap();
        assert_eq!(module.body.len(), 1);

        if let TypedStatement::InterfaceDecl(iface) = &module.body[0] {
            assert_eq!(iface.name, "Product");
            assert_eq!(iface.fields.len(), 3);
            assert_eq!(iface.fields[0].name, "name");
            assert!(matches!(
                iface.fields[0].type_annotation,
                TypeAnnotation::Primitive(PrimitiveType::String)
            ));
            assert_eq!(iface.fields[1].name, "price");
            assert!(matches!(
                iface.fields[1].type_annotation,
                TypeAnnotation::Primitive(PrimitiveType::Number)
            ));
            assert_eq!(iface.fields[2].name, "inStock");
            assert!(matches!(
                iface.fields[2].type_annotation,
                TypeAnnotation::Primitive(PrimitiveType::Boolean)
            ));
        } else {
            panic!("Expected InterfaceDecl");
        }
    }

    #[test]
    fn test_parse_typed_function() {
        let source = r#"
            function greet(name: string): string {
                return name;
            }
        "#;
        let module = parse_source(source, &PathBuf::from("test.ts")).unwrap();
        assert_eq!(module.body.len(), 1);

        if let TypedStatement::FnDecl(func) = &module.body[0] {
            assert_eq!(func.name, "greet");
            assert_eq!(func.params.len(), 1);
            assert_eq!(func.params[0].name, "name");
            assert!(matches!(
                func.params[0].type_annotation,
                Some(TypeAnnotation::Primitive(PrimitiveType::String))
            ));
            assert!(matches!(
                func.return_type,
                Some(TypeAnnotation::Primitive(PrimitiveType::String))
            ));
        } else {
            panic!("Expected FnDecl");
        }
    }

    #[test]
    fn test_parse_typed_array() {
        let source = "const items: Product[] = [];";
        let module = parse_source(source, &PathBuf::from("test.ts")).unwrap();

        if let TypedStatement::VarDecl(var) = &module.body[0] {
            assert_eq!(var.name, "items");
            if let Some(TypeAnnotation::Array(inner)) = &var.type_annotation {
                assert!(
                    matches!(**inner, TypeAnnotation::Reference(ref name) if name == "Product")
                );
            } else {
                panic!("Expected Array type annotation");
            }
        } else {
            panic!("Expected VarDecl");
        }
    }

    #[test]
    fn test_parse_generic_call() {
        let source = "const x = useState<number>(0);";
        let module = parse_source(source, &PathBuf::from("test.tsx")).unwrap();

        if let TypedStatement::VarDecl(var) = &module.body[0] {
            if let Some(TypedExpr::Call { type_args, .. }) = &var.init {
                assert_eq!(type_args.len(), 1);
                assert!(matches!(
                    type_args[0],
                    TypeAnnotation::Primitive(PrimitiveType::Number)
                ));
            } else {
                panic!("Expected Call expression with type args");
            }
        } else {
            panic!("Expected VarDecl");
        }
    }
}
