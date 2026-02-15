//! Typed IR — A register-based intermediate representation that preserves types.
//!
//! The IR sits between the TypedAST and the codegen backends. It:
//! - Uses SSA-style virtual registers (each assigned exactly once)
//! - Carries type information on every value
//! - Represents all operations as typed instructions
//! - Is structured as a module → functions → basic blocks → instructions

pub mod opt;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use tsac_parser::registry::{TypeId, TypeRegistry};
use tsac_parser::resolver::ModuleGraph;
use tsac_parser::typed_ast::*;

// ═══════════════════════════════════════════════════════════════════════════
// IR Data Structures
// ═══════════════════════════════════════════════════════════════════════════

/// A virtual register (SSA value).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Reg(pub u32);

impl std::fmt::Display for Reg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "%{}", self.0)
    }
}

/// Type tag carried on every IR value.
#[derive(Debug, Clone, PartialEq)]
pub enum IRType {
    I32,
    F64,
    Bool,
    Ptr, // Pointer to heap object (string, array, object)
    Void,
    Func(u32), // Function index
    Any,       // Unresolved / dynamic
    Struct(TypeId),
}

impl std::fmt::Display for IRType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IRType::I32 => write!(f, "i32"),
            IRType::F64 => write!(f, "f64"),
            IRType::Bool => write!(f, "bool"),
            IRType::Ptr => write!(f, "ptr"),
            IRType::Void => write!(f, "void"),
            IRType::Func(idx) => write!(f, "fn#{}", idx),
            IRType::Any => write!(f, "any"),
            IRType::Struct(id) => write!(f, "struct(T{})", id.0),
        }
    }
}

/// A single IR instruction.
#[derive(Debug, Clone)]
pub enum IRInst {
    /// %dst = const_i32 <value>
    ConstI32 { dst: Reg, value: i32 },
    /// %dst = const_f64 <value>
    ConstF64 { dst: Reg, value: f64 },
    /// %dst = const_bool <value>
    ConstBool { dst: Reg, value: bool },
    /// %dst = const_str <value>
    ConstStr { dst: Reg, value: String },
    /// %dst = const_null
    ConstNull { dst: Reg },
    /// %dst = %src (register copy)
    Mov { dst: Reg, src: Reg },

    /// %dst = add.<type> %lhs, %rhs
    Add {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        ty: IRType,
    },
    /// %dst = sub.<type> %lhs, %rhs
    Sub {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        ty: IRType,
    },
    /// %dst = mul.<type> %lhs, %rhs
    Mul {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        ty: IRType,
    },
    /// %dst = div.<type> %lhs, %rhs
    Div {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        ty: IRType,
    },
    /// %dst = mod.<type> %lhs, %rhs
    Mod {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        ty: IRType,
    },

    /// %dst = cmp_eq %lhs, %rhs
    CmpEq { dst: Reg, lhs: Reg, rhs: Reg },
    /// %dst = cmp_neq %lhs, %rhs
    CmpNeq { dst: Reg, lhs: Reg, rhs: Reg },
    /// %dst = cmp_lt %lhs, %rhs
    CmpLt { dst: Reg, lhs: Reg, rhs: Reg },
    /// %dst = cmp_lte %lhs, %rhs
    CmpLte { dst: Reg, lhs: Reg, rhs: Reg },
    /// %dst = cmp_gt %lhs, %rhs
    CmpGt { dst: Reg, lhs: Reg, rhs: Reg },
    /// %dst = cmp_gte %lhs, %rhs
    CmpGte { dst: Reg, lhs: Reg, rhs: Reg },

    /// %dst = not %operand
    Not { dst: Reg, operand: Reg },
    /// %dst = neg.<type> %operand
    Neg { dst: Reg, operand: Reg, ty: IRType },

    /// %dst = str_concat %lhs, %rhs
    StrConcat { dst: Reg, lhs: Reg, rhs: Reg },

    /// %dst = call %callee, [%arg0, %arg1, ...]
    Call {
        dst: Reg,
        callee: Reg,
        args: Vec<Reg>,
    },
    /// %dst = call_direct fn#<idx>, [%arg0, ...]
    CallDirect {
        dst: Reg,
        func_idx: u32,
        args: Vec<Reg>,
    },

    /// %dst = load_local <slot>
    LoadLocal { dst: Reg, slot: u32 },
    /// store_local <slot>, %src
    StoreLocal { slot: u32, src: Reg },

    /// %dst = get_field %obj, <field_name>
    GetField {
        dst: Reg,
        object: Reg,
        field: String,
    },
    /// %dst = get_index %object, %index (array[idx])
    GetIndex { dst: Reg, object: Reg, index: Reg },
    /// set_field %obj, <field_name>, %value
    SetField {
        object: Reg,
        field: String,
        value: Reg,
    },

    /// %dst = new_object
    NewObject { dst: Reg },
    /// %dst = new_array [%elem0, %elem1, ...]
    NewArray { dst: Reg, elements: Vec<Reg> },

    /// branch_if %cond, then_block, else_block
    BranchIf {
        cond: Reg,
        then_block: u32,
        else_block: u32,
    },
    /// jump <block>
    Jump { target: u32 },
    /// ret %value
    Return { value: Option<Reg> },

    /// Phi node (SSA merge point): %dst = phi [(%val1, block1), (%val2, block2)]
    Phi { dst: Reg, incoming: Vec<(Reg, u32)> },

    /// %dst = typeof %operand
    TypeOf { dst: Reg, operand: Reg },

    /// %dst = make_closure fn#<idx>, [%cap0, %cap1, ...]
    MakeClosure {
        dst: Reg,
        func_idx: u32,
        captures: Vec<Reg>,
    },
    /// %dst = get_capture <index>
    GetCapture { dst: Reg, index: u32 },
    /// %dst = new_instance "ClassName"
    NewInstance { dst: Reg, class_name: String },
    /// %dst = call_method %object, method_name, [args...]
    CallMethod {
        dst: Reg,
        object: Reg,
        method: String,
        args: Vec<Reg>,
    },

    /// Push a try handler: if an error occurs, jump to catch_block with error in error_dst
    SetTryHandler { catch_block: u32, error_dst: Reg },
    /// Pop the current try handler (after try block completes normally)
    ClearTryHandler,
    /// throw %src — triggers exception, unwinds to nearest catch handler
    Throw { src: Reg },

    /// nop (placeholder)
    Nop,
}

/// A basic block — a sequence of instructions with a single entry point.
#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: u32,
    pub label: String,
    pub instructions: Vec<IRInst>,
}

/// An IR function.
#[derive(Debug, Clone)]
pub struct IRFunction {
    pub name: String,
    pub params: Vec<(String, IRType)>,
    pub return_type: IRType,
    pub blocks: Vec<BasicBlock>,
    pub local_count: u32,
}

/// The top-level IR module.
#[derive(Debug, Clone)]
pub struct IRModule {
    pub source_path: PathBuf,
    pub functions: Vec<IRFunction>,
    /// Top-level code goes into an implicit "main" function
    pub entry_function: usize,
}

// ═══════════════════════════════════════════════════════════════════════════
// IR Lowering — TypedAST → IR
// ═══════════════════════════════════════════════════════════════════════════

pub struct IRBuilder {
    next_reg: u32,
    next_block: u32,
    /// Current function's basic blocks
    blocks: Vec<BasicBlock>,
    /// Current block index
    current_block: u32,
    /// Local variable slots: name → slot index
    locals: HashMap<String, u32>,
    next_local: u32,
    /// Function lookup: name → function index
    func_indices: HashMap<String, u32>,
    /// Registry for type resolution
    registry_types: HashMap<String, TypeId>,
    /// Deferred closure functions (emitted after lowering)
    deferred_closures: Vec<IRFunction>,
    /// Builtin pseudo-functions: name → index (prepended to function table)
    builtin_indices: HashMap<String, u32>,
    /// Class constructor indices: class_name → constructor func_idx
    class_constructors: HashMap<String, u32>,
    /// Class inheritance: child_class → parent_class
    super_classes: HashMap<String, String>,
    /// Current class being lowered (for super() resolution)
    current_class: Option<String>,
    /// Track which class type each register holds (for method dispatch)
    reg_class_type: HashMap<u32, String>,
    /// Track which class type each variable name holds
    var_class_type: HashMap<String, String>,
    /// Whether the current function being lowered is async
    current_is_async: bool,
}

impl IRBuilder {
    pub fn new() -> Self {
        IRBuilder {
            next_reg: 0,
            next_block: 0,
            blocks: Vec::new(),
            current_block: 0,
            locals: HashMap::new(),
            next_local: 0,
            func_indices: HashMap::new(),
            registry_types: HashMap::new(),
            deferred_closures: Vec::new(),
            builtin_indices: HashMap::new(),
            class_constructors: HashMap::new(),
            super_classes: HashMap::new(),
            current_class: None,
            reg_class_type: HashMap::new(),
            var_class_type: HashMap::new(),
            current_is_async: false,
        }
    }

    pub fn with_registry(registry: &TypeRegistry) -> Self {
        let mut builder = Self::new();
        for ty in &registry.types {
            builder.registry_types.insert(ty.name.clone(), ty.id);
        }
        builder
    }

    fn alloc_reg(&mut self) -> Reg {
        let r = Reg(self.next_reg);
        self.next_reg += 1;
        r
    }

    fn new_block(&mut self, label: &str) -> u32 {
        let id = self.next_block;
        self.next_block += 1;
        self.blocks.push(BasicBlock {
            id,
            label: label.to_string(),
            instructions: Vec::new(),
        });
        id
    }

    fn emit(&mut self, inst: IRInst) {
        let block_idx = self.current_block as usize;
        if block_idx < self.blocks.len() {
            self.blocks[block_idx].instructions.push(inst);
        }
    }

    fn alloc_local(&mut self, name: &str) -> u32 {
        if let Some(&slot) = self.locals.get(name) {
            return slot;
        }
        let slot = self.next_local;
        self.next_local += 1;
        self.locals.insert(name.to_string(), slot);
        slot
    }

    fn type_annotation_to_ir(&self, ann: &TypeAnnotation) -> IRType {
        match ann {
            TypeAnnotation::Primitive(PrimitiveType::Number) => IRType::F64,
            TypeAnnotation::Primitive(PrimitiveType::Boolean) => IRType::Bool,
            TypeAnnotation::Primitive(PrimitiveType::String) => IRType::Ptr,
            TypeAnnotation::Primitive(PrimitiveType::Void) => IRType::Void,
            TypeAnnotation::Primitive(PrimitiveType::Null) => IRType::Ptr,
            TypeAnnotation::Primitive(PrimitiveType::Undefined) => IRType::Ptr,
            TypeAnnotation::Reference(name) => {
                if let Some(id) = self.registry_types.get(name) {
                    IRType::Struct(*id)
                } else {
                    IRType::Ptr
                }
            }
            TypeAnnotation::Array(_) => IRType::Ptr,
            TypeAnnotation::ObjectLiteral(_) => IRType::Ptr,
            TypeAnnotation::Function(_) => IRType::Ptr,
            _ => IRType::Any,
        }
    }

    // -----------------------------------------------------------------------
    // Module lowering
    // -----------------------------------------------------------------------

    pub fn lower_module(&mut self, module: &TypedModule) -> IRModule {
        // First pass: collect function names
        // Start func_idx from max existing index (to support multi-module merging)
        let mut func_idx = self
            .func_indices
            .values()
            .copied()
            .map(|v| v + 1)
            .max()
            .unwrap_or(0);
        for stmt in &module.body {
            if let TypedStatement::FnDecl(func) = stmt {
                self.func_indices.insert(func.name.clone(), func_idx);
                func_idx += 1;
            }
            if let TypedStatement::ClassDecl(class) = stmt {
                // Register inheritance
                if let Some(ref parent) = class.super_class {
                    self.super_classes
                        .insert(class.name.clone(), parent.clone());
                }
                // Register constructor
                if class.constructor.is_some() {
                    let ctor_name = format!("{}.constructor", class.name);
                    self.func_indices.insert(ctor_name, func_idx);
                    self.class_constructors.insert(class.name.clone(), func_idx);
                    func_idx += 1;
                }
                // Register methods
                for method in &class.methods {
                    let method_name = format!("{}.{}", class.name, method.name);
                    self.func_indices.insert(method_name, func_idx);
                    func_idx += 1;
                }
            }
            if let TypedStatement::Export(export) = stmt {
                if let Some(ref decl) = export.declaration {
                    if let TypedStatement::FnDecl(func) = decl.as_ref() {
                        self.func_indices.insert(func.name.clone(), func_idx);
                        func_idx += 1;
                    }
                }
            }
        }

        let mut functions = Vec::new();

        // Second pass: lower each function
        for stmt in &module.body {
            match stmt {
                TypedStatement::FnDecl(func) => {
                    functions.push(self.lower_function(func));
                }
                TypedStatement::ClassDecl(class) => {
                    self.current_class = Some(class.name.clone());
                    // Lower constructor
                    if let Some(ref ctor) = class.constructor {
                        let mut ctor_fn = ctor.clone();
                        ctor_fn.name = format!("{}.constructor", class.name);
                        functions.push(self.lower_function(&ctor_fn));
                    }
                    // Lower methods
                    for method in &class.methods {
                        let mut method_fn = method.clone();
                        method_fn.name = format!("{}.{}", class.name, method.name);
                        functions.push(self.lower_function(&method_fn));
                    }
                    self.current_class = None;
                }
                TypedStatement::Export(export) => {
                    if let Some(ref decl) = export.declaration {
                        if let TypedStatement::FnDecl(func) = decl.as_ref() {
                            functions.push(self.lower_function(func));
                        }
                    }
                }
                _ => {}
            }
        }

        // Create entry function for top-level code
        let entry_idx = functions.len();
        self.reset_for_function();
        let entry_block = self.new_block("entry");
        self.current_block = entry_block;

        for stmt in &module.body {
            match stmt {
                TypedStatement::FnDecl(_) => {}    // already handled
                TypedStatement::ClassDecl(_) => {} // constructor/methods already handled
                TypedStatement::Export(export) => {
                    if let Some(ref decl) = export.declaration {
                        match decl.as_ref() {
                            TypedStatement::FnDecl(_) => {} // already handled
                            other => self.lower_statement(other),
                        }
                    }
                }
                other => self.lower_statement(other),
            }
        }

        // Drain microtask queue at end of entry (for promise resolution)
        {
            let builtin_name = "__drain_microtasks".to_string();
            let idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                idx
            } else {
                let idx = self.func_indices.len() as u32 + 1 + self.builtin_indices.len() as u32;
                self.builtin_indices.insert(builtin_name, idx);
                idx
            };
            let dst = self.alloc_reg();
            self.emit(IRInst::CallDirect {
                dst,
                func_idx: idx,
                args: vec![],
            });
        }

        self.emit(IRInst::Return { value: None });

        functions.push(IRFunction {
            name: "<module>".to_string(),
            params: Vec::new(),
            return_type: IRType::Void,
            blocks: std::mem::take(&mut self.blocks),
            local_count: self.next_local,
        });

        // Fixup: shift builtin indices by the number of deferred closures
        // (builtins are computed tentatively without closure offset during lowering)
        let closure_count = self.deferred_closures.len() as u32;
        if closure_count > 0 {
            // Collect old→new index mapping
            let old_indices: Vec<u32> = self.builtin_indices.values().copied().collect();
            for idx in self.builtin_indices.values_mut() {
                *idx += closure_count;
            }
            // Fixup CallDirect instructions in the entry function blocks
            for block in &mut functions.last_mut().unwrap().blocks {
                for inst in &mut block.instructions {
                    if let IRInst::CallDirect { func_idx, .. } = inst {
                        if old_indices.contains(func_idx) {
                            *func_idx += closure_count;
                        }
                    }
                }
            }
            // Also fixup CallDirect in deferred closure functions (they may call builtins too)
            for closure_func in &mut self.deferred_closures {
                for block in &mut closure_func.blocks {
                    for inst in &mut block.instructions {
                        if let IRInst::CallDirect { func_idx, .. } = inst {
                            if old_indices.contains(func_idx) {
                                *func_idx += closure_count;
                            }
                        }
                    }
                }
            }
        }

        // Append deferred closures
        functions.append(&mut self.deferred_closures);

        // Append builtin stubs (empty functions with the right names for VM dispatch)
        // They need to be at the indices stored in builtin_indices, which were
        // calculated as: named_funcs.len() + 1 (entry) + deferred.len() + i
        // IMPORTANT: Sort by index to ensure correct ordering (HashMap is unordered)
        let mut builtins: Vec<_> = self.builtin_indices.iter().collect();
        builtins.sort_by_key(|(_, idx)| **idx);
        for (name, _idx) in builtins {
            functions.push(IRFunction {
                name: name.clone(),
                params: Vec::new(),
                return_type: IRType::Any,
                blocks: vec![BasicBlock {
                    id: 0,
                    label: "stub".to_string(),
                    instructions: vec![IRInst::Return { value: None }],
                }],
                local_count: 0,
            });
        }

        IRModule {
            source_path: module.source_path.clone(),
            functions,
            entry_function: entry_idx,
        }
    }

    /// Lower a full module graph into a single merged IRModule.
    ///
    /// Processes dependency modules first, registering their exported functions,
    /// then lowers the entry module with imports pre-resolved.
    pub fn lower_module_graph(&mut self, graph: &ModuleGraph, entry_path: &Path) -> IRModule {
        let entry_canonical = entry_path
            .canonicalize()
            .unwrap_or_else(|_| entry_path.to_path_buf());

        // Step 1: Process dependency modules (everything except entry)
        // Lower their exported functions and register in func_indices
        let mut dep_functions: Vec<IRFunction> = Vec::new();

        for (path, dep_module) in &graph.modules {
            if *path == entry_canonical {
                continue; // Skip entry module — handle it separately
            }

            // Lower exported functions from this dependency
            let exports = graph.exports.get(path).cloned().unwrap_or_default();

            for stmt in &dep_module.body {
                // Handle `export function foo(...)` and `export default function foo(...)`
                if let TypedStatement::Export(export) = stmt {
                    if let Some(ref decl) = export.declaration {
                        if let TypedStatement::FnDecl(func) = decl.as_ref() {
                            // Register this function in func_indices
                            let func_idx = dep_functions.len() as u32;
                            self.func_indices.insert(func.name.clone(), func_idx);
                            dep_functions.push(self.lower_function(func));
                        }
                    }
                }
                // Also handle top-level function declarations that are exported
                if let TypedStatement::FnDecl(func) = stmt {
                    let is_exported = exports.iter().any(|e| e.name == func.name);
                    if is_exported && !self.func_indices.contains_key(&func.name) {
                        let func_idx = dep_functions.len() as u32;
                        self.func_indices.insert(func.name.clone(), func_idx);
                        dep_functions.push(self.lower_function(func));
                    }
                }
            }
        }

        // Step 2: Resolve import names for the entry module
        // Map imported local names to the function names they refer to
        if let Some(entry_module) = graph.modules.get(&entry_canonical) {
            for stmt in &entry_module.body {
                if let TypedStatement::Import(import) = stmt {
                    for spec in &import.specifiers {
                        match spec {
                            ImportSpecifier::Named { local, imported } => {
                                // 'import { foo as bar }' → local="bar", imported=Some("foo")
                                // 'import { foo }' → local="foo", imported=None
                                let original = imported.as_deref().unwrap_or(local);
                                // If the original name is registered (from dep lowering), alias it
                                if let Some(&idx) = self.func_indices.get(original) {
                                    if local != original {
                                        self.func_indices.insert(local.clone(), idx);
                                    }
                                }
                            }
                            ImportSpecifier::Default(local) => {
                                // Check if any dep exported a default function
                                // For now, skip — default exports require more handling
                                let _ = local;
                            }
                            ImportSpecifier::Namespace(_) => {
                                // Namespace imports can't be directly called as functions
                            }
                        }
                    }
                }
            }
        }

        // Step 3: Lower the entry module using standard lower_module
        // Since func_idx now starts from max(existing indices) + 1,
        // the entry module's own functions will get indices after dep functions.
        // Dep function indices (0..dep_count) are already registered in func_indices.
        let dep_count = dep_functions.len();

        let entry_module = graph
            .modules
            .get(&entry_canonical)
            .expect("Entry module not found in graph");
        let mut entry_ir = self.lower_module(entry_module);

        // Step 4: Prepend dep functions to produce the merged module
        if dep_count > 0 {
            let mut merged_functions = dep_functions;
            merged_functions.append(&mut entry_ir.functions);
            entry_ir.functions = merged_functions;
            entry_ir.entry_function += dep_count;
        }

        entry_ir
    }

    fn reset_for_function(&mut self) {
        self.next_reg = 0;
        self.next_block = 0;
        self.blocks.clear();
        self.locals.clear();
        self.next_local = 0;
    }

    fn lower_function(&mut self, func: &TypedFnDecl) -> IRFunction {
        self.reset_for_function();
        self.current_is_async = func.is_async;

        let entry_block = self.new_block("entry");
        self.current_block = entry_block;

        // Bind parameters
        let mut params = Vec::new();

        // If this is a class constructor/method, add implicit `this` parameter
        let is_method = func.name.contains('.');
        if is_method {
            let slot = self.alloc_local("this");
            let this_reg = self.alloc_reg();
            self.emit(IRInst::StoreLocal {
                slot,
                src: this_reg,
            });
            params.push(("this".to_string(), IRType::Ptr));
        }

        for param in &func.params {
            let ir_type = if let Some(ref ann) = param.type_annotation {
                self.type_annotation_to_ir(ann)
            } else {
                IRType::Any
            };
            let slot = self.alloc_local(&param.name);
            let param_reg = self.alloc_reg();
            self.emit(IRInst::StoreLocal {
                slot,
                src: param_reg,
            });
            params.push((param.name.clone(), ir_type));
        }

        // Lower body
        for stmt in &func.body {
            self.lower_statement(stmt);
        }

        // Ensure function returns
        let last_returns = self
            .blocks
            .last()
            .map(|b| {
                b.instructions
                    .last()
                    .map(|i| matches!(i, IRInst::Return { .. }))
                    .unwrap_or(false)
            })
            .unwrap_or(false);

        if !last_returns {
            self.emit(IRInst::Return { value: None });
        }

        let return_type = if let Some(ref ann) = func.return_type {
            self.type_annotation_to_ir(ann)
        } else {
            IRType::Void
        };

        IRFunction {
            name: func.name.clone(),
            params,
            return_type,
            blocks: std::mem::take(&mut self.blocks),
            local_count: self.next_local,
        }
    }

    // -----------------------------------------------------------------------
    // Statement lowering
    // -----------------------------------------------------------------------

    fn lower_statement(&mut self, stmt: &TypedStatement) {
        match stmt {
            TypedStatement::VarDecl(var) => {
                let slot = self.alloc_local(&var.name);
                if let Some(ref init) = var.init {
                    let val = self.lower_expr(init);
                    self.emit(IRInst::StoreLocal { slot, src: val });
                    // Propagate class type from register to variable name
                    if let Some(cls) = self.reg_class_type.get(&val.0).cloned() {
                        self.var_class_type.insert(var.name.clone(), cls);
                    }
                }
            }
            TypedStatement::ExprStmt(expr) => {
                let _ = self.lower_expr(expr);
            }
            TypedStatement::Return(ret) => {
                let val = ret.as_ref().map(|e| {
                    let v = self.lower_expr(e);
                    if self.current_is_async {
                        // Wrap return value in Promise.resolve for async functions
                        let builtin_name = "Promise.resolve".to_string();
                        let idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                            idx
                        } else {
                            let idx = self.func_indices.len() as u32
                                + 1
                                + self.builtin_indices.len() as u32;
                            self.builtin_indices.insert(builtin_name, idx);
                            idx
                        };
                        let dst = self.alloc_reg();
                        self.emit(IRInst::CallDirect {
                            dst,
                            func_idx: idx,
                            args: vec![v],
                        });
                        dst
                    } else {
                        v
                    }
                });
                self.emit(IRInst::Return { value: val });
            }
            TypedStatement::If(if_stmt) => {
                self.lower_if(if_stmt);
            }
            TypedStatement::While(while_stmt) => {
                self.lower_while(while_stmt);
            }
            TypedStatement::For(for_stmt) => {
                self.lower_for(for_stmt);
            }
            TypedStatement::Block(stmts) => {
                for s in stmts {
                    self.lower_statement(s);
                }
            }
            TypedStatement::ForOf(for_of) => {
                self.lower_for_of(for_of);
            }
            TypedStatement::Switch(switch) => {
                let disc = self.lower_expr(&switch.discriminant);
                let exit_block = self.new_block("switch_exit");

                // Build blocks for each case
                let case_blocks: Vec<u32> = switch
                    .cases
                    .iter()
                    .enumerate()
                    .map(|(i, _)| self.new_block(&format!("case_{}", i)))
                    .collect();
                let fallthrough = exit_block;

                // Emit comparison chain
                for (i, case) in switch.cases.iter().enumerate() {
                    if let Some(ref test) = case.test {
                        let test_val = self.lower_expr(test);
                        let cmp = self.alloc_reg();
                        self.emit(IRInst::CmpEq {
                            dst: cmp,
                            lhs: disc,
                            rhs: test_val,
                        });
                        let next_check = if i + 1 < switch.cases.len() {
                            // Next case check will be emitted inline
                            self.new_block(&format!("check_{}", i + 1))
                        } else {
                            fallthrough
                        };
                        self.emit(IRInst::BranchIf {
                            cond: cmp,
                            then_block: case_blocks[i],
                            else_block: next_check,
                        });
                        if i + 1 < switch.cases.len() {
                            self.current_block = next_check;
                        }
                    } else {
                        // Default case — unconditional jump
                        self.emit(IRInst::Jump {
                            target: case_blocks[i],
                        });
                    }
                }

                // Emit case bodies
                for (i, case) in switch.cases.iter().enumerate() {
                    self.current_block = case_blocks[i];
                    for s in &case.body {
                        self.lower_statement(s);
                    }
                    // Jump to exit (acts like implicit break)
                    self.emit(IRInst::Jump { target: exit_block });
                }

                self.current_block = exit_block;
            }
            TypedStatement::ClassDecl(_) => {
                // ClassDecl is handled at module level (constructor/methods lowered as functions)
            }
            TypedStatement::TryCatch(tc) => {
                let catch_block = self.new_block("catch");
                let finally_block = if tc.finally_body.is_some() {
                    Some(self.new_block("finally"))
                } else {
                    None
                };
                let exit_block = self.new_block("try_exit");

                // Allocate a register for the error value
                let error_reg = self.alloc_reg();

                // Install try handler → if throw occurs, jump to catch_block
                self.emit(IRInst::SetTryHandler {
                    catch_block,
                    error_dst: error_reg,
                });

                // Try body
                for s in &tc.try_body {
                    self.lower_statement(s);
                }

                // Clear handler (try completed normally)
                self.emit(IRInst::ClearTryHandler);
                self.emit(IRInst::Jump {
                    target: finally_block.unwrap_or(exit_block),
                });

                // Catch body
                self.current_block = catch_block;
                if let Some(ref param) = tc.catch_param {
                    // Bind the error to a local variable
                    let slot = self.next_local;
                    self.next_local += 1;
                    self.locals.insert(param.clone(), slot);
                    self.emit(IRInst::StoreLocal {
                        slot,
                        src: error_reg,
                    });
                }
                for s in &tc.catch_body {
                    self.lower_statement(s);
                }
                self.emit(IRInst::Jump {
                    target: finally_block.unwrap_or(exit_block),
                });

                // Finally body (if present)
                if let Some(ref finally) = tc.finally_body {
                    self.current_block = finally_block.unwrap();
                    for s in finally {
                        self.lower_statement(s);
                    }
                    self.emit(IRInst::Jump { target: exit_block });
                }

                self.current_block = exit_block;
            }
            TypedStatement::Throw(expr) => {
                let val = self.lower_expr(expr);
                self.emit(IRInst::Throw { src: val });
            }
            _ => {} // Imports, interfaces, type aliases → no IR needed
        }
    }

    fn lower_if(&mut self, if_stmt: &TypedIfStmt) {
        let cond = self.lower_expr(&if_stmt.condition);
        let then_block = self.new_block("then");
        let else_block = self.new_block("else");
        let merge_block = self.new_block("merge");

        self.emit(IRInst::BranchIf {
            cond,
            then_block,
            else_block,
        });

        // Then
        self.current_block = then_block;
        for s in &if_stmt.then_branch {
            self.lower_statement(s);
        }
        self.emit(IRInst::Jump {
            target: merge_block,
        });

        // Else
        self.current_block = else_block;
        if let Some(ref branch) = if_stmt.else_branch {
            for s in branch {
                self.lower_statement(s);
            }
        }
        self.emit(IRInst::Jump {
            target: merge_block,
        });

        // Continue in merge
        self.current_block = merge_block;
    }

    fn lower_while(&mut self, while_stmt: &TypedWhileStmt) {
        let header_block = self.new_block("while_header");
        let body_block = self.new_block("while_body");
        let exit_block = self.new_block("while_exit");

        // Jump to header
        self.emit(IRInst::Jump {
            target: header_block,
        });

        // Header: evaluate condition
        self.current_block = header_block;
        let cond = self.lower_expr(&while_stmt.condition);
        self.emit(IRInst::BranchIf {
            cond,
            then_block: body_block,
            else_block: exit_block,
        });

        // Body
        self.current_block = body_block;
        for s in &while_stmt.body {
            self.lower_statement(s);
        }
        self.emit(IRInst::Jump {
            target: header_block,
        }); // back-edge

        // Exit
        self.current_block = exit_block;
    }

    fn lower_for(&mut self, for_stmt: &TypedForStmt) {
        // Init (in current block)
        if let Some(ref init) = for_stmt.init {
            self.lower_statement(init);
        }

        let header_block = self.new_block("for_header");
        let body_block = self.new_block("for_body");
        let exit_block = self.new_block("for_exit");

        // Jump to header
        self.emit(IRInst::Jump {
            target: header_block,
        });

        // Header: evaluate condition
        self.current_block = header_block;
        if let Some(ref cond_expr) = for_stmt.condition {
            let cond = self.lower_expr(cond_expr);
            self.emit(IRInst::BranchIf {
                cond,
                then_block: body_block,
                else_block: exit_block,
            });
        } else {
            // No condition → infinite loop (for(;;))
            self.emit(IRInst::Jump { target: body_block });
        }

        // Body
        self.current_block = body_block;
        for s in &for_stmt.body {
            self.lower_statement(s);
        }
        // Update
        if let Some(ref update) = for_stmt.update {
            let _ = self.lower_expr(update);
        }
        self.emit(IRInst::Jump {
            target: header_block,
        }); // back-edge

        // Exit
        self.current_block = exit_block;
    }

    fn lower_for_of(&mut self, for_of: &TypedForOfStmt) {
        let iterable = self.lower_expr(&for_of.iterable);
        let slot = self.alloc_local(&for_of.binding);

        // Index counter: let __idx = 0
        let idx = self.alloc_reg();
        self.emit(IRInst::ConstF64 {
            dst: idx,
            value: 0.0,
        });

        // Get length: arr.length
        let len = self.alloc_reg();
        self.emit(IRInst::GetField {
            dst: len,
            object: iterable,
            field: "length".to_string(),
        });

        let loop_header = self.new_block("for_of_header");
        let loop_body = self.new_block("for_of_body");
        let loop_exit = self.new_block("for_of_exit");

        self.emit(IRInst::Jump {
            target: loop_header,
        });

        // Header: check idx < len
        self.current_block = loop_header;
        let cond = self.alloc_reg();
        self.emit(IRInst::CmpLt {
            dst: cond,
            lhs: idx,
            rhs: len,
        });
        self.emit(IRInst::BranchIf {
            cond,
            then_block: loop_body,
            else_block: loop_exit,
        });

        // Body: elem = arr[idx]
        self.current_block = loop_body;
        let elem = self.alloc_reg();
        self.emit(IRInst::GetIndex {
            dst: elem,
            object: iterable,
            index: idx,
        });
        self.emit(IRInst::StoreLocal { slot, src: elem });

        for s in &for_of.body {
            self.lower_statement(s);
        }

        // idx++
        let one = self.alloc_reg();
        self.emit(IRInst::ConstF64 {
            dst: one,
            value: 1.0,
        });
        self.emit(IRInst::Add {
            dst: idx,
            lhs: idx,
            rhs: one,
            ty: IRType::F64,
        });
        self.emit(IRInst::Jump {
            target: loop_header,
        });

        // Exit
        self.current_block = loop_exit;
    }

    // -----------------------------------------------------------------------
    // Expression lowering
    // -----------------------------------------------------------------------

    fn lower_expr(&mut self, expr: &TypedExpr) -> Reg {
        match expr {
            TypedExpr::NumberLiteral(n) => {
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstF64 { dst, value: *n });
                dst
            }
            TypedExpr::StringLiteral(s) => {
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstStr {
                    dst,
                    value: s.clone(),
                });
                dst
            }
            TypedExpr::BoolLiteral(b) => {
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstBool { dst, value: *b });
                dst
            }
            TypedExpr::Null => {
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstNull { dst });
                dst
            }
            TypedExpr::Undefined => {
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstNull { dst }); // undefined ≈ null in IR
                dst
            }
            TypedExpr::TemplateLiteral(parts) => self.lower_template_literal(parts),
            TypedExpr::Identifier(name) => {
                let slot = self.alloc_local(name);
                let dst = self.alloc_reg();
                self.emit(IRInst::LoadLocal { dst, slot });
                dst
            }
            TypedExpr::BinaryOp { op, left, right } => self.lower_binary_op(*op, left, right),
            TypedExpr::UnaryOp { op, operand } => self.lower_unary_op(*op, operand),
            TypedExpr::Assignment { target, value, .. } => {
                let val = self.lower_expr(value);
                match target.as_ref() {
                    TypedExpr::Identifier(name) => {
                        let slot = self.alloc_local(name);
                        self.emit(IRInst::StoreLocal { slot, src: val });
                    }
                    TypedExpr::MemberAccess { object, property } => {
                        let obj = self.lower_expr(object);
                        self.emit(IRInst::SetField {
                            object: obj,
                            field: property.clone(),
                            value: val,
                        });
                    }
                    _ => {} // Other assignment targets not yet supported
                }
                val
            }
            TypedExpr::Call { callee, args, .. } => {
                let arg_regs: Vec<Reg> = args.iter().map(|a| self.lower_expr(a)).collect();

                // Check if it's a direct function call
                if let TypedExpr::Identifier(name) = callee.as_ref() {
                    // Handle super() calls — dispatch to parent constructor
                    if name == "super" {
                        if let Some(ref current_cls) = self.current_class.clone() {
                            if let Some(parent) = self.super_classes.get(current_cls).cloned() {
                                let parent_ctor = format!("{}.constructor", parent);
                                if let Some(&idx) = self.func_indices.get(&parent_ctor) {
                                    // Load this and pass as first arg
                                    let this_slot = self.locals.get("this").copied().unwrap_or(0);
                                    let this_reg = self.alloc_reg();
                                    self.emit(IRInst::LoadLocal {
                                        dst: this_reg,
                                        slot: this_slot,
                                    });
                                    let mut ctor_args = vec![this_reg];
                                    ctor_args.extend(arg_regs);
                                    let dst = self.alloc_reg();
                                    self.emit(IRInst::CallDirect {
                                        dst,
                                        func_idx: idx,
                                        args: ctor_args,
                                    });
                                    return dst;
                                }
                            }
                        }
                    }
                    if let Some(&idx) = self.func_indices.get(name) {
                        let dst = self.alloc_reg();
                        self.emit(IRInst::CallDirect {
                            dst,
                            func_idx: idx,
                            args: arg_regs,
                        });
                        return dst;
                    }

                    // Check for global timer functions
                    if name == "setTimeout"
                        || name == "setInterval"
                        || name == "clearTimeout"
                        || name == "clearInterval"
                    {
                        let func_idx = if let Some(&idx) = self.builtin_indices.get(name) {
                            idx
                        } else {
                            let idx = self.func_indices.len() as u32
                                + 1
                                + self.builtin_indices.len() as u32;
                            self.builtin_indices.insert(name.to_string(), idx);
                            idx
                        };
                        let dst = self.alloc_reg();
                        self.emit(IRInst::CallDirect {
                            dst,
                            func_idx,
                            args: arg_regs,
                        });
                        return dst;
                    }
                }

                // Check if it's a builtin method call (console.log, Math.floor, etc.)
                if let TypedExpr::MemberAccess { object, property } = callee.as_ref() {
                    if let TypedExpr::Identifier(obj_name) = object.as_ref() {
                        let builtin_name = format!("{}.{}", obj_name, property);
                        if obj_name == "console"
                            || obj_name == "Math"
                            || obj_name == "Object"
                            || obj_name == "JSON"
                            || obj_name == "Array"
                            || obj_name == "Date"
                            || obj_name == "Number"
                            || obj_name == "String"
                            || obj_name == "Promise"
                        {
                            let func_idx =
                                if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                                    idx
                                } else {
                                    // Index: named_funcs + entry(1) + Nth builtin
                                    // NOTE: deferred_closures offset is added in fixup pass
                                    let idx = self.func_indices.len() as u32
                                        + 1
                                        + self.builtin_indices.len() as u32;
                                    self.builtin_indices.insert(builtin_name.clone(), idx);
                                    idx
                                };
                            let dst = self.alloc_reg();
                            self.emit(IRInst::CallDirect {
                                dst,
                                func_idx,
                                args: arg_regs,
                            });
                            return dst;
                        }
                    }
                }

                // Check for .call(), .apply(), .bind() on function values
                if let TypedExpr::MemberAccess { object, property } = callee.as_ref() {
                    if property == "call" || property == "apply" || property == "bind" {
                        if property == "call" {
                            // fn.call(thisArg, arg1, arg2, ...) → skip thisArg, pass rest
                            let call_args = if arg_regs.len() > 1 {
                                arg_regs[1..].to_vec()
                            } else {
                                vec![]
                            };
                            // Check if target is a known named function
                            if let TypedExpr::Identifier(name) = object.as_ref() {
                                if let Some(&idx) = self.func_indices.get(name) {
                                    let dst = self.alloc_reg();
                                    self.emit(IRInst::CallDirect {
                                        dst,
                                        func_idx: idx,
                                        args: call_args,
                                    });
                                    return dst;
                                }
                            }
                            // Fallback: closure call
                            let fn_reg = self.lower_expr(object);
                            let dst = self.alloc_reg();
                            self.emit(IRInst::Call {
                                dst,
                                callee: fn_reg,
                                args: call_args,
                            });
                            return dst;
                        } else if property == "apply" {
                            // fn.apply(thisArg, argsArray) → simplified: call with no extra args
                            if let TypedExpr::Identifier(name) = object.as_ref() {
                                if let Some(&idx) = self.func_indices.get(name) {
                                    let dst = self.alloc_reg();
                                    self.emit(IRInst::CallDirect {
                                        dst,
                                        func_idx: idx,
                                        args: vec![],
                                    });
                                    return dst;
                                }
                            }
                            let fn_reg = self.lower_expr(object);
                            let dst = self.alloc_reg();
                            self.emit(IRInst::Call {
                                dst,
                                callee: fn_reg,
                                args: vec![],
                            });
                            return dst;
                        } else {
                            // .bind(thisArg) → create a closure wrapping the function
                            if let TypedExpr::Identifier(name) = object.as_ref() {
                                if let Some(&idx) = self.func_indices.get(name) {
                                    let dst = self.alloc_reg();
                                    self.emit(IRInst::MakeClosure {
                                        dst,
                                        func_idx: idx,
                                        captures: vec![],
                                    });
                                    return dst;
                                }
                            }
                            // For closures, return as-is
                            let fn_reg = self.lower_expr(object);
                            return fn_reg;
                        }
                    }

                    // Check for .then(), .catch(), .finally() on promise values
                    if property == "then" || property == "catch" || property == "finally" {
                        let obj_reg = self.lower_expr(object);
                        let builtin_name = format!("Promise.{}", property);
                        let idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                            idx
                        } else {
                            let idx = self.func_indices.len() as u32
                                + 1
                                + self.builtin_indices.len() as u32;
                            self.builtin_indices.insert(builtin_name.clone(), idx);
                            idx
                        };
                        // promise.then(callback) → CallDirect(Promise.then, [obj, callback])
                        let mut call_args = vec![obj_reg];
                        call_args.extend(arg_regs.iter().take(1)); // first arg is the callback
                        let dst = self.alloc_reg();
                        self.emit(IRInst::CallDirect {
                            dst,
                            func_idx: idx,
                            args: call_args,
                        });
                        return dst;
                    }

                    // Check for .test(), .exec() on regex values
                    if property == "test" || property == "exec" {
                        let obj_reg = self.lower_expr(object);
                        let builtin_name = format!("RegExp.{}", property);
                        let idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                            idx
                        } else {
                            let idx = self.func_indices.len() as u32
                                + 1
                                + self.builtin_indices.len() as u32;
                            self.builtin_indices.insert(builtin_name.clone(), idx);
                            idx
                        };
                        // regex.test(string) → CallDirect(RegExp.test, [regex, string])
                        let mut call_args = vec![obj_reg];
                        call_args.extend(arg_regs.iter().take(1));
                        let dst = self.alloc_reg();
                        self.emit(IRInst::CallDirect {
                            dst,
                            func_idx: idx,
                            args: call_args,
                        });
                        return dst;
                    }

                    // Check for Map/Set method calls
                    let map_set_methods = ["set", "get", "has", "delete", "size", "clear", "add"];
                    if map_set_methods.contains(&property.as_str()) {
                        let obj_reg = self.lower_expr(object);
                        // Determine prefix based on method
                        let prefix = if property == "add" {
                            "Set"
                        } else if property == "get" || property == "set" {
                            "Map"
                        } else {
                            // has, delete, size, clear work on both Map and Set
                            // We use a combined prefix that codegen will handle
                            "Collection"
                        };
                        let builtin_name = format!("{}.{}", prefix, property);
                        let idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                            idx
                        } else {
                            let idx = self.func_indices.len() as u32
                                + 1
                                + self.builtin_indices.len() as u32;
                            self.builtin_indices.insert(builtin_name.clone(), idx);
                            idx
                        };
                        let mut call_args = vec![obj_reg];
                        call_args.extend(arg_regs);
                        let dst = self.alloc_reg();
                        self.emit(IRInst::CallDirect {
                            dst,
                            func_idx: idx,
                            args: call_args,
                        });
                        return dst;
                    }

                    // Check for Date method calls
                    let date_methods = [
                        "getTime",
                        "getFullYear",
                        "getMonth",
                        "getDate",
                        "getHours",
                        "getMinutes",
                        "getSeconds",
                        "toISOString",
                    ];
                    if date_methods.contains(&property.as_str()) {
                        let obj_reg = self.lower_expr(object);
                        let builtin_name = format!("Date.{}", property);
                        let idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                            idx
                        } else {
                            let idx = self.func_indices.len() as u32
                                + 1
                                + self.builtin_indices.len() as u32;
                            self.builtin_indices.insert(builtin_name.clone(), idx);
                            idx
                        };
                        let call_args = vec![obj_reg];
                        let dst = self.alloc_reg();
                        self.emit(IRInst::CallDirect {
                            dst,
                            func_idx: idx,
                            args: call_args,
                        });
                        return dst;
                    }
                }

                // Check if it's an instance method call (obj.method())
                // Look for ClassName.method in func_indices
                if let TypedExpr::MemberAccess { object, property } = callee.as_ref() {
                    let obj_reg = self.lower_expr(object);

                    // Try to find the method using the known class type
                    let mut found = None;

                    // First: check if we know the class type of this register
                    if let Some(class_name) = self.reg_class_type.get(&obj_reg.0).cloned() {
                        // Walk the class hierarchy: Dog -> Animal -> ...
                        let mut current = Some(class_name);
                        while let Some(ref cls) = current {
                            let method_key = format!("{}.{}", cls, property);
                            if let Some(&idx) = self.func_indices.get(&method_key) {
                                found = Some(idx);
                                break;
                            }
                            current = self.super_classes.get(cls).cloned();
                        }
                    }

                    // Fallback: check variable name for known class type
                    if found.is_none() {
                        if let TypedExpr::Identifier(name) = object.as_ref() {
                            if let Some(class_name) = self.var_class_type.get(name).cloned() {
                                let mut current = Some(class_name);
                                while let Some(ref cls) = current {
                                    let method_key = format!("{}.{}", cls, property);
                                    if let Some(&idx) = self.func_indices.get(&method_key) {
                                        found = Some(idx);
                                        break;
                                    }
                                    current = self.super_classes.get(cls).cloned();
                                }
                            }
                        }
                    }

                    // Last fallback: find any method with this name
                    if found.is_none() {
                        for (key, &idx) in &self.func_indices {
                            if key.ends_with(&format!(".{}", property)) {
                                found = Some(idx);
                                break;
                            }
                        }
                    }

                    if let Some(func_idx) = found {
                        let dst = self.alloc_reg();
                        // Pass obj as first arg (becomes `this`)
                        let mut method_args = vec![obj_reg];
                        method_args.extend(arg_regs);
                        self.emit(IRInst::CallDirect {
                            dst,
                            func_idx,
                            args: method_args,
                        });
                        return dst;
                    }
                }

                // If callee is a MemberAccess (e.g. arr.push, str.slice),
                // emit CallMethod for built-in method dispatch
                if let TypedExpr::MemberAccess { object, property } = callee.as_ref() {
                    let obj_reg = self.lower_expr(object);
                    let dst = self.alloc_reg();
                    self.emit(IRInst::CallMethod {
                        dst,
                        object: obj_reg,
                        method: property.clone(),
                        args: arg_regs,
                    });
                    return dst;
                }

                let callee_reg = self.lower_expr(callee);
                let dst = self.alloc_reg();
                self.emit(IRInst::Call {
                    dst,
                    callee: callee_reg,
                    args: arg_regs,
                });
                dst
            }
            TypedExpr::MemberAccess { object, property } => {
                // Intercept .size on Map/Set → Collection.size builtin
                if property == "size" {
                    let obj_reg = self.lower_expr(object);
                    let builtin_name = "Collection.size".to_string();
                    let idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                        idx
                    } else {
                        let idx =
                            self.func_indices.len() as u32 + 1 + self.builtin_indices.len() as u32;
                        self.builtin_indices.insert(builtin_name.clone(), idx);
                        idx
                    };
                    let dst = self.alloc_reg();
                    self.emit(IRInst::CallDirect {
                        dst,
                        func_idx: idx,
                        args: vec![obj_reg],
                    });
                    return dst;
                }

                let obj = self.lower_expr(object);
                let dst = self.alloc_reg();
                self.emit(IRInst::GetField {
                    dst,
                    object: obj,
                    field: property.clone(),
                });
                dst
            }
            TypedExpr::ObjectLiteral(props) => {
                let dst = self.alloc_reg();
                self.emit(IRInst::NewObject { dst });
                for prop in props {
                    let val = self.lower_expr(&prop.value);
                    self.emit(IRInst::SetField {
                        object: dst,
                        field: prop.key.clone(),
                        value: val,
                    });
                }
                dst
            }
            TypedExpr::ArrayLiteral(elems) => {
                let elem_regs: Vec<Reg> = elems.iter().map(|e| self.lower_expr(e)).collect();
                let dst = self.alloc_reg();
                self.emit(IRInst::NewArray {
                    dst,
                    elements: elem_regs,
                });
                dst
            }
            TypedExpr::ArrowFunction {
                params,
                body,
                return_type,
                ..
            } => self.lower_arrow_function(params, body, return_type.as_ref()),
            TypedExpr::Conditional {
                condition,
                consequent,
                alternate,
            } => {
                let cond = self.lower_expr(condition);
                let then_block = self.new_block("ternary_then");
                let else_block = self.new_block("ternary_else");
                let merge_block = self.new_block("ternary_merge");

                self.emit(IRInst::BranchIf {
                    cond,
                    then_block,
                    else_block,
                });

                self.current_block = then_block;
                let then_val = self.lower_expr(consequent);
                self.emit(IRInst::Jump {
                    target: merge_block,
                });

                self.current_block = else_block;
                let else_val = self.lower_expr(alternate);
                self.emit(IRInst::Jump {
                    target: merge_block,
                });

                self.current_block = merge_block;
                let dst = self.alloc_reg();
                self.emit(IRInst::Phi {
                    dst,
                    incoming: vec![(then_val, then_block), (else_val, else_block)],
                });
                dst
            }
            TypedExpr::TypeAssertion { expr, .. } => {
                // Type assertions are a no-op at IR level
                self.lower_expr(expr)
            }
            TypedExpr::Await(inner) => {
                // Lower await: call __await(promise) → extract resolved value
                let inner_reg = self.lower_expr(inner);
                let builtin_name = "__await".to_string();
                let idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                    idx
                } else {
                    let idx =
                        self.func_indices.len() as u32 + 1 + self.builtin_indices.len() as u32;
                    self.builtin_indices.insert(builtin_name, idx);
                    idx
                };
                let dst = self.alloc_reg();
                self.emit(IRInst::CallDirect {
                    dst,
                    func_idx: idx,
                    args: vec![inner_reg],
                });
                dst
            }
            TypedExpr::Spread(inner) => self.lower_expr(inner),
            TypedExpr::OptionalChain { object, property } => {
                // obj?.field → if obj == null then undefined else obj.field
                let obj_reg = self.lower_expr(object);
                let dst = self.alloc_reg();

                let null_reg = self.alloc_reg();
                self.emit(IRInst::ConstNull { dst: null_reg });
                let is_null = self.alloc_reg();
                self.emit(IRInst::CmpEq {
                    dst: is_null,
                    lhs: obj_reg,
                    rhs: null_reg,
                });

                let null_block = self.new_block("opt_null");
                let access_block = self.new_block("opt_access");
                let merge_block = self.new_block("opt_merge");

                self.emit(IRInst::BranchIf {
                    cond: is_null,
                    then_block: null_block,
                    else_block: access_block,
                });

                // Null path: result = undefined (null)
                self.current_block = null_block;
                self.emit(IRInst::ConstNull { dst });
                self.emit(IRInst::Jump {
                    target: merge_block,
                });

                // Access path: result = obj.field
                self.current_block = access_block;
                self.emit(IRInst::GetField {
                    dst,
                    object: obj_reg,
                    field: property.clone(),
                });
                self.emit(IRInst::Jump {
                    target: merge_block,
                });

                self.current_block = merge_block;
                dst
            }
            TypedExpr::New { callee, args } => {
                let arg_regs: Vec<Reg> = args.iter().map(|a| self.lower_expr(a)).collect();
                let dst = self.alloc_reg();

                // Extract class name
                let class_name = if let TypedExpr::Identifier(name) = callee.as_ref() {
                    name.clone()
                } else {
                    "<anonymous>".to_string()
                };

                // Special handling for builtin constructors
                if class_name == "RegExp"
                    || class_name == "Map"
                    || class_name == "Set"
                    || class_name == "Date"
                    || class_name == "Promise"
                {
                    let builtin_name = format!("{}.new", class_name);
                    let func_idx = if let Some(&idx) = self.builtin_indices.get(&builtin_name) {
                        idx
                    } else {
                        let idx =
                            self.func_indices.len() as u32 + 1 + self.builtin_indices.len() as u32;
                        self.builtin_indices.insert(builtin_name, idx);
                        idx
                    };
                    self.emit(IRInst::CallDirect {
                        dst,
                        func_idx,
                        args: arg_regs,
                    });
                    return dst;
                }

                // Create the instance and track its class type
                self.emit(IRInst::NewInstance {
                    dst,
                    class_name: class_name.clone(),
                });
                self.reg_class_type.insert(dst.0, class_name.clone());

                // Call the constructor if known
                if let Some(&ctor_idx) = self.class_constructors.get(&class_name) {
                    let ctor_dst = self.alloc_reg();
                    // Pass instance as first arg (becomes `this` in constructor)
                    let mut ctor_args = vec![dst];
                    ctor_args.extend(arg_regs);
                    self.emit(IRInst::CallDirect {
                        dst: ctor_dst,
                        func_idx: ctor_idx,
                        args: ctor_args,
                    });
                }

                dst
            }
            // ── JSX ──────────────────────────────────────────────────────
            TypedExpr::JSXElement(jsx) => self.lower_jsx_element(jsx),
            TypedExpr::JSXFragment(children) => self.lower_jsx_fragment(children),

            TypedExpr::ComputedAccess { object, index } => {
                let obj = self.lower_expr(object);
                let idx = self.lower_expr(index);
                let dst = self.alloc_reg();
                self.emit(IRInst::GetIndex {
                    dst,
                    object: obj,
                    index: idx,
                });
                dst
            }

            _ => {
                // Object patterns, unsupported
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstNull { dst });
                dst
            }
        }
    }

    // -----------------------------------------------------------------------
    // JSX lowering — transform JSX elements into createElement calls
    // -----------------------------------------------------------------------

    /// Lower `<Tag prop={val}>children</Tag>` → `createElement("Tag", {prop: val}, child1, child2)`
    fn lower_jsx_element(&mut self, jsx: &TypedJSXElement) -> Reg {
        // 1. Tag string — lowercase = intrinsic element, uppercase = component reference
        let tag_reg = if jsx.tag.chars().next().map_or(false, |c| c.is_uppercase()) {
            // Component reference — look up as identifier
            if let Some(&slot) = self.locals.get(&jsx.tag) {
                let dst = self.alloc_reg();
                self.emit(IRInst::LoadLocal { dst, slot });
                dst
            } else {
                // Treat as string if not found
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstStr {
                    dst,
                    value: jsx.tag.clone(),
                });
                dst
            }
        } else {
            // Intrinsic HTML element — pass as string
            let dst = self.alloc_reg();
            self.emit(IRInst::ConstStr {
                dst,
                value: jsx.tag.clone(),
            });
            dst
        };

        // 2. Props object
        let props_reg = if jsx.props.is_empty() {
            let dst = self.alloc_reg();
            self.emit(IRInst::ConstNull { dst });
            dst
        } else {
            let obj = self.alloc_reg();
            self.emit(IRInst::NewObject { dst: obj });
            for prop in &jsx.props {
                let val = self.lower_expr(&prop.value);
                self.emit(IRInst::SetField {
                    object: obj,
                    field: prop.name.clone(),
                    value: val,
                });
            }
            obj
        };

        // 3. Children
        let child_regs: Vec<Reg> = jsx
            .children
            .iter()
            .map(|c| self.lower_jsx_child(c))
            .collect();

        // 4. Call createElement(tag, props, ...children)
        let create_name = "React.createElement".to_string();
        let func_idx = if let Some(&idx) = self.builtin_indices.get(&create_name) {
            idx
        } else {
            // Index: named_funcs + entry(1) + deferred_closures + Nth builtin
            let idx = self.func_indices.len() as u32 + 1 + self.builtin_indices.len() as u32;
            self.builtin_indices.insert(create_name.clone(), idx);
            idx
        };

        let mut args = vec![tag_reg, props_reg];
        args.extend(child_regs);

        let dst = self.alloc_reg();
        self.emit(IRInst::CallDirect {
            dst,
            func_idx,
            args,
        });
        dst
    }

    /// Lower `<>children</>` → `createElement(null, null, ...children)`
    fn lower_jsx_fragment(&mut self, children: &[TypedJSXChild]) -> Reg {
        let null_tag = self.alloc_reg();
        self.emit(IRInst::ConstNull { dst: null_tag });
        let null_props = self.alloc_reg();
        self.emit(IRInst::ConstNull { dst: null_props });

        let child_regs: Vec<Reg> = children.iter().map(|c| self.lower_jsx_child(c)).collect();

        let create_name = "React.createElement".to_string();
        let func_idx = if let Some(&idx) = self.builtin_indices.get(&create_name) {
            idx
        } else {
            let idx = self.func_indices.len() as u32 + 1 + self.builtin_indices.len() as u32;
            self.builtin_indices.insert(create_name.clone(), idx);
            idx
        };

        let mut args = vec![null_tag, null_props];
        args.extend(child_regs);

        let dst = self.alloc_reg();
        self.emit(IRInst::CallDirect {
            dst,
            func_idx,
            args,
        });
        dst
    }

    /// Lower a single JSX child to a register
    fn lower_jsx_child(&mut self, child: &TypedJSXChild) -> Reg {
        match child {
            TypedJSXChild::Element(elem) => self.lower_jsx_element(elem),
            TypedJSXChild::Text(text) => {
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstStr {
                    dst,
                    value: text.clone(),
                });
                dst
            }
            TypedJSXChild::Expr(expr) => self.lower_expr(expr),
            TypedJSXChild::Fragment(children) => self.lower_jsx_fragment(children),
        }
    }

    fn lower_template_literal(&mut self, parts: &[TemplatePart]) -> Reg {
        if parts.is_empty() {
            let dst = self.alloc_reg();
            self.emit(IRInst::ConstStr {
                dst,
                value: String::new(),
            });
            return dst;
        }

        let first = match &parts[0] {
            TemplatePart::String(s) => {
                let dst = self.alloc_reg();
                self.emit(IRInst::ConstStr {
                    dst,
                    value: s.clone(),
                });
                dst
            }
            TemplatePart::Expr(e) => self.lower_expr(e),
        };

        let mut result = first;
        for part in parts.iter().skip(1) {
            let part_reg = match part {
                TemplatePart::String(s) => {
                    let dst = self.alloc_reg();
                    self.emit(IRInst::ConstStr {
                        dst,
                        value: s.clone(),
                    });
                    dst
                }
                TemplatePart::Expr(e) => self.lower_expr(e),
            };
            let dst = self.alloc_reg();
            self.emit(IRInst::StrConcat {
                dst,
                lhs: result,
                rhs: part_reg,
            });
            result = dst;
        }
        result
    }

    fn lower_binary_op(&mut self, op: BinaryOperator, left: &TypedExpr, right: &TypedExpr) -> Reg {
        let lhs = self.lower_expr(left);
        let rhs = self.lower_expr(right);
        let dst = self.alloc_reg();

        match op {
            BinaryOperator::Add => {
                // Could be numeric or string concat — for now, emit typed add
                self.emit(IRInst::Add {
                    dst,
                    lhs,
                    rhs,
                    ty: IRType::F64,
                });
            }
            BinaryOperator::Sub => self.emit(IRInst::Sub {
                dst,
                lhs,
                rhs,
                ty: IRType::F64,
            }),
            BinaryOperator::Mul => self.emit(IRInst::Mul {
                dst,
                lhs,
                rhs,
                ty: IRType::F64,
            }),
            BinaryOperator::Div => self.emit(IRInst::Div {
                dst,
                lhs,
                rhs,
                ty: IRType::F64,
            }),
            BinaryOperator::Mod => self.emit(IRInst::Mod {
                dst,
                lhs,
                rhs,
                ty: IRType::F64,
            }),
            BinaryOperator::Exp => self.emit(IRInst::Mul {
                dst,
                lhs,
                rhs,
                ty: IRType::F64,
            }), // simplified
            BinaryOperator::Eq | BinaryOperator::StrictEq => {
                self.emit(IRInst::CmpEq { dst, lhs, rhs })
            }
            BinaryOperator::NotEq | BinaryOperator::StrictNotEq => {
                self.emit(IRInst::CmpNeq { dst, lhs, rhs })
            }
            BinaryOperator::Lt => self.emit(IRInst::CmpLt { dst, lhs, rhs }),
            BinaryOperator::LtEq => self.emit(IRInst::CmpLte { dst, lhs, rhs }),
            BinaryOperator::Gt => self.emit(IRInst::CmpGt { dst, lhs, rhs }),
            BinaryOperator::GtEq => self.emit(IRInst::CmpGte { dst, lhs, rhs }),
            BinaryOperator::And => {
                // Short-circuit: if lhs falsy, result = lhs; else result = rhs
                let result_block = self.new_block("and_result");
                let rhs_block = self.new_block("and_rhs");

                // Branch on lhs: truthy → evaluate rhs, falsy → use lhs
                // Set default result to lhs (before branch)
                self.emit(IRInst::Mov { dst, src: lhs });
                self.emit(IRInst::BranchIf {
                    cond: lhs,
                    then_block: rhs_block,
                    else_block: result_block,
                });

                // rhs block: lhs was falsy, so result = rhs
                self.current_block = rhs_block;
                self.emit(IRInst::Mov { dst, src: rhs });
                self.emit(IRInst::Jump {
                    target: result_block,
                });

                self.current_block = result_block;
            }
            BinaryOperator::Or => {
                // Short-circuit: if lhs truthy, result = lhs; else result = rhs
                let result_block = self.new_block("or_result");
                let rhs_block = self.new_block("or_rhs");

                // Set default result to lhs (before branch)
                self.emit(IRInst::Mov { dst, src: lhs });
                self.emit(IRInst::BranchIf {
                    cond: lhs,
                    then_block: result_block,
                    else_block: rhs_block,
                });

                // rhs block: lhs was falsy, so result = rhs
                self.current_block = rhs_block;
                self.emit(IRInst::Mov { dst, src: rhs });
                self.emit(IRInst::Jump {
                    target: result_block,
                });

                self.current_block = result_block;
            }
            BinaryOperator::NullishCoalesce => {
                // Short-circuit: if lhs is NOT null/undefined, result = lhs; else result = rhs
                // We check: lhs == null → use rhs, else use lhs
                let null_reg = self.alloc_reg();
                self.emit(IRInst::ConstNull { dst: null_reg });
                let is_null = self.alloc_reg();
                self.emit(IRInst::CmpEq {
                    dst: is_null,
                    lhs,
                    rhs: null_reg,
                });

                let rhs_block = self.new_block("nullish_rhs");
                let result_block = self.new_block("nullish_result");

                // Set default result to lhs (before branch)
                self.emit(IRInst::Mov { dst, src: lhs });
                self.emit(IRInst::BranchIf {
                    cond: is_null,
                    then_block: rhs_block,
                    else_block: result_block,
                });

                // rhs block: lhs was null, so result = rhs
                self.current_block = rhs_block;
                self.emit(IRInst::Mov { dst, src: rhs });
                self.emit(IRInst::Jump {
                    target: result_block,
                });

                self.current_block = result_block;
            }
            BinaryOperator::InstanceOf => {
                // instanceof: compare typeof lhs with the class name from rhs
                // Simplified: emit TypeOf on lhs, then compare
                let typeof_reg = self.alloc_reg();
                self.emit(IRInst::TypeOf {
                    dst: typeof_reg,
                    operand: lhs,
                });
                self.emit(IRInst::CmpEq {
                    dst,
                    lhs: typeof_reg,
                    rhs,
                });
            }
            BinaryOperator::In => {
                // 'in' operator — simplified: emit a GetField and null check
                self.emit(IRInst::GetField {
                    dst,
                    object: rhs,
                    field: String::new(),
                });
                let null_reg = self.alloc_reg();
                self.emit(IRInst::ConstNull { dst: null_reg });
                self.emit(IRInst::CmpNeq {
                    dst,
                    lhs: dst,
                    rhs: null_reg,
                });
            }
            BinaryOperator::BitAnd
            | BinaryOperator::BitOr
            | BinaryOperator::BitXor
            | BinaryOperator::Shl
            | BinaryOperator::Shr
            | BinaryOperator::UShr => {
                // Bitwise ops — emit as Nop for now (would need new IR instructions)
                self.emit(IRInst::Nop);
            }
        }
        dst
    }

    fn lower_unary_op(&mut self, op: UnaryOperator, operand: &TypedExpr) -> Reg {
        let src = self.lower_expr(operand);
        let dst = self.alloc_reg();

        match op {
            UnaryOperator::Neg => self.emit(IRInst::Neg {
                dst,
                operand: src,
                ty: IRType::F64,
            }),
            UnaryOperator::Not => self.emit(IRInst::Not { dst, operand: src }),
            UnaryOperator::TypeOf => self.emit(IRInst::TypeOf { dst, operand: src }),
            _ => self.emit(IRInst::Nop),
        }
        dst
    }

    fn lower_arrow_function(
        &mut self,
        params: &[TypedParam],
        body: &ArrowBody,
        return_type: Option<&TypeAnnotation>,
    ) -> Reg {
        // Save current function state
        let saved_regs = self.next_reg;
        let saved_blocks = std::mem::take(&mut self.blocks);
        let saved_block = self.current_block;
        let saved_locals = self.locals.clone();
        let saved_next_local = self.next_local;

        self.reset_for_function();

        let entry_block = self.new_block("entry");
        self.current_block = entry_block;

        // Bind parameters
        let mut ir_params = Vec::new();
        for param in params {
            let ir_type = if let Some(ref ann) = param.type_annotation {
                self.type_annotation_to_ir(ann)
            } else {
                IRType::Any
            };
            let slot = self.alloc_local(&param.name);
            let param_reg = self.alloc_reg();
            self.emit(IRInst::StoreLocal {
                slot,
                src: param_reg,
            });
            ir_params.push((param.name.clone(), ir_type));
        }

        // Analyze which outer variables are captured
        let outer_vars: Vec<String> = saved_locals.keys().cloned().collect();
        let captured = self.find_captures(body, params, &outer_vars);

        // Map captures to local slots in the closure function
        for (cap_idx, cap_name) in captured.iter().enumerate() {
            let slot = self.alloc_local(cap_name);
            let dst = self.alloc_reg();
            self.emit(IRInst::GetCapture {
                dst,
                index: cap_idx as u32,
            });
            self.emit(IRInst::StoreLocal { slot, src: dst });
        }

        // Lower body
        match body {
            ArrowBody::Expr(expr) => {
                let val = self.lower_expr(expr);
                self.emit(IRInst::Return { value: Some(val) });
            }
            ArrowBody::Block(stmts) => {
                for s in stmts {
                    self.lower_statement(s);
                }
                // Ensure return
                let last_returns = self
                    .blocks
                    .last()
                    .map(|b| {
                        b.instructions
                            .last()
                            .map(|i| matches!(i, IRInst::Return { .. }))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !last_returns {
                    self.emit(IRInst::Return { value: None });
                }
            }
        }

        let ret_type = if let Some(ann) = return_type {
            self.type_annotation_to_ir(ann)
        } else {
            IRType::Any
        };

        let closure_func = IRFunction {
            name: format!("<closure@{}>", self.deferred_closures.len()),
            params: ir_params,
            return_type: ret_type,
            blocks: std::mem::take(&mut self.blocks),
            local_count: self.next_local,
        };

        // Calculate the function index: named functions + entry function (1) + existing deferred
        let func_idx = self.func_indices.len() as u32 + 1 + self.deferred_closures.len() as u32;
        self.deferred_closures.push(closure_func);

        // Restore parent function state
        self.next_reg = saved_regs;
        self.blocks = saved_blocks;
        self.current_block = saved_block;
        self.locals = saved_locals;
        self.next_local = saved_next_local;

        // Emit capture registers in parent scope
        let capture_regs: Vec<Reg> = captured
            .iter()
            .map(|name| {
                let slot = self.alloc_local(name);
                let dst = self.alloc_reg();
                self.emit(IRInst::LoadLocal { dst, slot });
                dst
            })
            .collect();

        let dst = self.alloc_reg();
        self.emit(IRInst::MakeClosure {
            dst,
            func_idx,
            captures: capture_regs,
        });
        dst
    }

    /// Find variables in the arrow body that reference outer scope.
    fn find_captures(
        &self,
        body: &ArrowBody,
        params: &[TypedParam],
        outer_vars: &[String],
    ) -> Vec<String> {
        let param_names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        let mut captures = Vec::new();

        let exprs: Vec<&TypedExpr> = match body {
            ArrowBody::Expr(e) => vec![e],
            ArrowBody::Block(stmts) => {
                let mut es = Vec::new();
                for s in stmts {
                    self.collect_exprs_from_stmt(s, &mut es);
                }
                es
            }
        };

        for expr in &exprs {
            self.collect_identifiers(expr, &param_names, outer_vars, &mut captures);
        }

        captures.sort();
        captures.dedup();
        captures
    }

    fn collect_exprs_from_stmt<'a>(&self, stmt: &'a TypedStatement, out: &mut Vec<&'a TypedExpr>) {
        match stmt {
            TypedStatement::VarDecl(v) => {
                if let Some(ref init) = v.init {
                    out.push(init);
                }
            }
            TypedStatement::ExprStmt(e) => out.push(e),
            TypedStatement::Return(Some(e)) => out.push(e),
            TypedStatement::Block(stmts) => {
                for s in stmts {
                    self.collect_exprs_from_stmt(s, out);
                }
            }
            _ => {}
        }
    }

    fn collect_identifiers(
        &self,
        expr: &TypedExpr,
        params: &[&str],
        outer: &[String],
        captures: &mut Vec<String>,
    ) {
        match expr {
            TypedExpr::Identifier(name) => {
                if !params.contains(&name.as_str()) && outer.contains(name) {
                    if !captures.contains(name) {
                        captures.push(name.clone());
                    }
                }
            }
            TypedExpr::BinaryOp { left, right, .. } => {
                self.collect_identifiers(left, params, outer, captures);
                self.collect_identifiers(right, params, outer, captures);
            }
            TypedExpr::UnaryOp { operand, .. } => {
                self.collect_identifiers(operand, params, outer, captures);
            }
            TypedExpr::Call { callee, args, .. } => {
                self.collect_identifiers(callee, params, outer, captures);
                for a in args {
                    self.collect_identifiers(a, params, outer, captures);
                }
            }
            TypedExpr::MemberAccess { object, .. } => {
                self.collect_identifiers(object, params, outer, captures);
            }
            TypedExpr::TemplateLiteral(parts) => {
                for p in parts {
                    if let TemplatePart::Expr(e) = p {
                        self.collect_identifiers(e, params, outer, captures);
                    }
                }
            }
            _ => {}
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// IR Pretty Printer
// ═══════════════════════════════════════════════════════════════════════════

impl IRModule {
    /// Pretty-print the IR module in a human-readable format.
    pub fn dump(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "IR Module: {} ({} functions)",
            self.source_path.display(),
            self.functions.len()
        ));
        lines.push("═".repeat(60));

        for (idx, func) in self.functions.iter().enumerate() {
            let entry_marker = if idx == self.entry_function {
                " [ENTRY]"
            } else {
                ""
            };
            let params_str: Vec<String> = func
                .params
                .iter()
                .map(|(name, ty)| format!("{}: {}", name, ty))
                .collect();

            lines.push(String::new());
            lines.push(format!(
                "fn {}({}) -> {} {{{}",
                func.name,
                params_str.join(", "),
                func.return_type,
                entry_marker
            ));

            for block in &func.blocks {
                lines.push(format!("  {}:", block.label));
                for inst in &block.instructions {
                    lines.push(format!("    {}", format_inst(inst)));
                }
            }

            lines.push("}".to_string());
        }

        lines.join("\n")
    }

    /// Count total instructions across all functions.
    pub fn instruction_count(&self) -> usize {
        self.functions
            .iter()
            .flat_map(|f| &f.blocks)
            .map(|b| b.instructions.len())
            .sum()
    }
}

fn format_inst(inst: &IRInst) -> String {
    match inst {
        IRInst::ConstI32 { dst, value } => format!("{} = const_i32 {}", dst, value),
        IRInst::ConstF64 { dst, value } => format!("{} = const_f64 {}", dst, value),
        IRInst::ConstBool { dst, value } => format!("{} = const_bool {}", dst, value),
        IRInst::ConstStr { dst, value } => format!("{} = const_str \"{}\"", dst, value),
        IRInst::ConstNull { dst } => format!("{} = const_null", dst),
        IRInst::Mov { dst, src } => format!("{} = mov {}", dst, src),
        IRInst::Add { dst, lhs, rhs, ty } => format!("{} = add.{} {}, {}", dst, ty, lhs, rhs),
        IRInst::Sub { dst, lhs, rhs, ty } => format!("{} = sub.{} {}, {}", dst, ty, lhs, rhs),
        IRInst::Mul { dst, lhs, rhs, ty } => format!("{} = mul.{} {}, {}", dst, ty, lhs, rhs),
        IRInst::Div { dst, lhs, rhs, ty } => format!("{} = div.{} {}, {}", dst, ty, lhs, rhs),
        IRInst::Mod { dst, lhs, rhs, ty } => format!("{} = mod.{} {}, {}", dst, ty, lhs, rhs),
        IRInst::CmpEq { dst, lhs, rhs } => format!("{} = cmp_eq {}, {}", dst, lhs, rhs),
        IRInst::CmpNeq { dst, lhs, rhs } => format!("{} = cmp_neq {}, {}", dst, lhs, rhs),
        IRInst::CmpLt { dst, lhs, rhs } => format!("{} = cmp_lt {}, {}", dst, lhs, rhs),
        IRInst::CmpLte { dst, lhs, rhs } => format!("{} = cmp_lte {}, {}", dst, lhs, rhs),
        IRInst::CmpGt { dst, lhs, rhs } => format!("{} = cmp_gt {}, {}", dst, lhs, rhs),
        IRInst::CmpGte { dst, lhs, rhs } => format!("{} = cmp_gte {}, {}", dst, lhs, rhs),
        IRInst::Not { dst, operand } => format!("{} = not {}", dst, operand),
        IRInst::Neg { dst, operand, ty } => format!("{} = neg.{} {}", dst, ty, operand),
        IRInst::StrConcat { dst, lhs, rhs } => format!("{} = str_concat {}, {}", dst, lhs, rhs),
        IRInst::Call { dst, callee, args } => {
            let args_str: Vec<String> = args.iter().map(|r| r.to_string()).collect();
            format!("{} = call {}, [{}]", dst, callee, args_str.join(", "))
        }
        IRInst::CallDirect {
            dst,
            func_idx,
            args,
        } => {
            let args_str: Vec<String> = args.iter().map(|r| r.to_string()).collect();
            format!(
                "{} = call_direct fn#{}, [{}]",
                dst,
                func_idx,
                args_str.join(", ")
            )
        }
        IRInst::LoadLocal { dst, slot } => format!("{} = load_local ${}", dst, slot),
        IRInst::StoreLocal { slot, src } => format!("store_local ${}, {}", slot, src),
        IRInst::GetField { dst, object, field } => {
            format!("{} = get_field {}.{}", dst, object, field)
        }
        IRInst::GetIndex { dst, object, index } => {
            format!("{} = get_index {}[{}]", dst, object, index)
        }
        IRInst::SetField {
            object,
            field,
            value,
        } => format!("set_field {}.{}, {}", object, field, value),
        IRInst::NewObject { dst } => format!("{} = new_object", dst),
        IRInst::NewArray { dst, elements } => {
            let elems_str: Vec<String> = elements.iter().map(|r| r.to_string()).collect();
            format!("{} = new_array [{}]", dst, elems_str.join(", "))
        }
        IRInst::BranchIf {
            cond,
            then_block,
            else_block,
        } => {
            format!("branch_if {}, bb{}, bb{}", cond, then_block, else_block)
        }
        IRInst::Jump { target } => format!("jump bb{}", target),
        IRInst::Return { value: Some(val) } => format!("ret {}", val),
        IRInst::Return { value: None } => "ret void".to_string(),
        IRInst::Phi { dst, incoming } => {
            let pairs: Vec<String> = incoming
                .iter()
                .map(|(reg, block)| format!("[{}, bb{}]", reg, block))
                .collect();
            format!("{} = phi {}", dst, pairs.join(", "))
        }
        IRInst::TypeOf { dst, operand } => format!("{} = typeof {}", dst, operand),
        IRInst::MakeClosure {
            dst,
            func_idx,
            captures,
        } => {
            let caps: Vec<String> = captures.iter().map(|r| r.to_string()).collect();
            format!(
                "{} = make_closure fn#{}, [{}]",
                dst,
                func_idx,
                caps.join(", ")
            )
        }
        IRInst::GetCapture { dst, index } => format!("{} = get_capture #{}", dst, index),
        IRInst::NewInstance { dst, class_name } => {
            format!("{} = new_instance \"{}\"", dst, class_name)
        }
        IRInst::CallMethod {
            dst,
            object,
            method,
            args,
        } => {
            let args_str: Vec<String> = args.iter().map(|a| format!("{}", a)).collect();
            format!(
                "{} = call_method {}.{}({})",
                dst,
                object,
                method,
                args_str.join(", ")
            )
        }
        IRInst::SetTryHandler {
            catch_block,
            error_dst,
        } => format!("set_try_handler catch=B{} err={}", catch_block, error_dst),
        IRInst::ClearTryHandler => "clear_try_handler".to_string(),
        IRInst::Throw { src } => format!("throw {}", src),
        IRInst::Nop => "nop".to_string(),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use tsac_parser::parser;

    fn lower(source: &str) -> IRModule {
        let module = parser::parse_source(source, &PathBuf::from("test.ts")).unwrap();
        let mut builder = IRBuilder::new();
        builder.lower_module(&module)
    }

    #[test]
    fn test_lower_constants() {
        let ir = lower(
            r#"
            const x: number = 42;
            const y: string = "hello";
            const z: boolean = true;
        "#,
        );

        // Should have entry function with store_local instructions
        let entry = &ir.functions[ir.entry_function];
        assert!(entry.blocks[0].instructions.len() >= 6); // 3 const + 3 store
        assert!(entry.local_count >= 3);
    }

    #[test]
    fn test_lower_function() {
        let ir = lower(
            r#"
            function add(a: number, b: number): number {
                return a + b;
            }
        "#,
        );

        // Should have 2 functions: add + <module>
        assert_eq!(ir.functions.len(), 2);
        assert_eq!(ir.functions[0].name, "add");
        assert_eq!(ir.functions[0].params.len(), 2);

        // Check that there's an add instruction and a return
        let body = &ir.functions[0].blocks[0].instructions;
        let has_add = body.iter().any(|i| matches!(i, IRInst::Add { .. }));
        let has_ret = body
            .iter()
            .any(|i| matches!(i, IRInst::Return { value: Some(_) }));
        assert!(has_add, "Expected add instruction");
        assert!(has_ret, "Expected return instruction");
    }

    #[test]
    fn test_lower_if_statement() {
        let ir = lower(
            r#"
            function check(x: number): string {
                if (x > 0) {
                    return "positive";
                } else {
                    return "non-positive";
                }
            }
        "#,
        );

        assert_eq!(ir.functions[0].name, "check");
        // Should have multiple blocks (entry, then, else, merge)
        assert!(ir.functions[0].blocks.len() >= 4);
    }

    #[test]
    fn test_lower_object_literal() {
        let ir = lower(
            r#"
            const config = { host: "localhost", port: 3000 };
        "#,
        );

        let entry = &ir.functions[ir.entry_function];
        let insts = &entry.blocks[0].instructions;
        let has_new_obj = insts.iter().any(|i| matches!(i, IRInst::NewObject { .. }));
        let has_set_field = insts.iter().any(|i| matches!(i, IRInst::SetField { .. }));
        assert!(has_new_obj, "Expected new_object instruction");
        assert!(has_set_field, "Expected set_field instructions");
    }

    #[test]
    fn test_lower_call() {
        let ir = lower(
            r#"
            function greet(name: string): string {
                return name;
            }
            const result = greet("world");
        "#,
        );

        let entry = &ir.functions[ir.entry_function];
        let insts = &entry.blocks[0].instructions;
        let has_call = insts.iter().any(|i| matches!(i, IRInst::CallDirect { .. }));
        assert!(
            has_call,
            "Expected call_direct instruction for known function"
        );
    }

    #[test]
    fn test_ir_dump() {
        let ir = lower(
            r#"
            function add(a: number, b: number): number {
                return a + b;
            }
        "#,
        );

        let dump = ir.dump();
        assert!(dump.contains("fn add"));
        assert!(dump.contains("add.f64"));
        assert!(dump.contains("ret"));
    }
}
