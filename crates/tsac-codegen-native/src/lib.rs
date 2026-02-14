//! tsac-codegen-native: IR → native machine code via Cranelift JIT.
//!
//! This backend compiles IR functions to native code using Cranelift's JIT
//! infrastructure. Values are represented as tagged i64 (NaN-boxing):
//!   - f64 values stored directly as their IEEE 754 bits
//!   - Null = 0x7FF8_0000_0000_0001 (a quiet NaN with tag)
//!   - Bool true = 0x7FF8_0000_0000_0002, false = 0x7FF8_0000_0000_0003
//!   - String/Object/Array = pointer with NaN tag in upper bits

use anyhow::{anyhow, Result};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlags, Value as CLValue};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId, Linkage, Module};
use std::rc::Rc;
use tsac_ir::{IRFunction, IRInst, IRModule};
use tsac_runtime::Value;

// ═══════════════════════════════════════════════════════════════════════════
// NaN-boxing constants
// ═══════════════════════════════════════════════════════════════════════════

const TAG_NULL: u64 = 0x7FF8_0000_0000_0001;
const TAG_UNDEFINED: u64 = 0x7FF8_0000_0000_0002;
const TAG_TRUE: u64 = 0x7FF8_0000_0000_0003;
const TAG_FALSE: u64 = 0x7FF8_0000_0000_0004;
const TAG_TYPE_MASK: u64 = 0xFFFF_0000_0000_0000;
const TAG_STRING: u64 = 0x7FFA_0000_0000_0000;
const TAG_OBJECT: u64 = 0x7FFB_0000_0000_0000;
const TAG_ARRAY: u64 = 0x7FFC_0000_0000_0000;
const TAG_CLOSURE: u64 = 0x7FFD_0000_0000_0000;
const PTR_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

// ═══════════════════════════════════════════════════════════════════════════
// Helper: convert Reg(u32) to usize index
// ═══════════════════════════════════════════════════════════════════════════

#[inline]
fn r(reg: &tsac_ir::Reg) -> usize {
    reg.0 as usize
}

// ═══════════════════════════════════════════════════════════════════════════
// Runtime helpers (extern "C" functions callable from JIT'd code)
// ═══════════════════════════════════════════════════════════════════════════

/// Print a NaN-boxed value to stdout
extern "C" fn rt_print(val: u64) {
    let v = unbox_value(val);
    print!("{}", format_value(&v));
}

/// Multi-arg console.log: takes arg count + up to 8 args as u64
extern "C" fn rt_console_log(
    argc: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
) {
    let args = [a0, a1, a2, a3, a4, a5, a6];
    let n = argc as usize;
    let parts: Vec<String> = args[..n.min(7)]
        .iter()
        .map(|a| format_value(&unbox_value(*a)))
        .collect();
    println!("{}", parts.join(" "));
}

/// Concatenate two NaN-boxed strings, return new NaN-boxed string
extern "C" fn rt_str_concat(a: u64, b: u64) -> u64 {
    let va = unbox_value(a);
    let vb = unbox_value(b);
    let sa = match &va {
        Value::Str(s) => (**s).clone(),
        other => format_value(other),
    };
    let sb = match &vb {
        Value::Str(s) => (**s).clone(),
        other => format_value(other),
    };
    let result = format!("{}{}", sa, sb);
    box_string(result)
}

/// typeof operator: returns NaN-boxed type string
extern "C" fn rt_typeof(val: u64) -> u64 {
    let type_str = if val == TAG_UNDEFINED {
        "undefined"
    } else if val == TAG_NULL {
        "object" // typeof null === "object" in JS
    } else if val == TAG_TRUE || val == TAG_FALSE {
        "boolean"
    } else if (val & TAG_TYPE_MASK) == TAG_STRING {
        "string"
    } else if (val & TAG_TYPE_MASK) == TAG_OBJECT || (val & TAG_TYPE_MASK) == TAG_ARRAY {
        "object"
    } else if (val & TAG_TYPE_MASK) == TAG_CLOSURE {
        "function"
    } else {
        "number"
    };
    box_string(type_str.to_string())
}

// ═══════════════════════════════════════════════════════════════════════════
// Object/Array runtime helpers
// ═══════════════════════════════════════════════════════════════════════════

use std::cell::RefCell;
use std::collections::HashMap;

/// Heap object: HashMap<String, u64> wrapped in Box
type HeapObject = RefCell<HashMap<String, u64>>;
/// Heap array: Vec<u64> wrapped in Box
type HeapArray = RefCell<Vec<u64>>;

extern "C" fn rt_new_object() -> u64 {
    let obj = Box::new(RefCell::new(HashMap::<String, u64>::new()));
    let ptr = Box::into_raw(obj) as u64;
    TAG_OBJECT | (ptr & PTR_MASK)
}

extern "C" fn rt_set_field(obj: u64, field_ptr: u64, field_len: u64, value: u64) {
    if (obj & TAG_TYPE_MASK) != TAG_OBJECT {
        return;
    }
    let ptr = (obj & PTR_MASK) as *const HeapObject;
    if ptr.is_null() {
        return;
    }
    let field = unsafe {
        let slice = std::slice::from_raw_parts(field_ptr as *const u8, field_len as usize);
        std::str::from_utf8_unchecked(slice).to_string()
    };
    unsafe {
        (*ptr).borrow_mut().insert(field, value);
    }
}

extern "C" fn rt_get_field(obj: u64, field_ptr: u64, field_len: u64) -> u64 {
    if (obj & TAG_TYPE_MASK) != TAG_OBJECT {
        return TAG_UNDEFINED;
    }
    let ptr = (obj & PTR_MASK) as *const HeapObject;
    if ptr.is_null() {
        return TAG_UNDEFINED;
    }
    let field = unsafe {
        let slice = std::slice::from_raw_parts(field_ptr as *const u8, field_len as usize);
        std::str::from_utf8_unchecked(slice)
    };
    unsafe { (*ptr).borrow().get(field).copied().unwrap_or(TAG_UNDEFINED) }
}

extern "C" fn rt_new_array(
    argc: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
    a7: u64,
) -> u64 {
    let args = [a0, a1, a2, a3, a4, a5, a6, a7];
    let n = argc as usize;
    let elements: Vec<u64> = args[..n.min(8)].to_vec();
    let arr = Box::new(RefCell::new(elements));
    let ptr = Box::into_raw(arr) as u64;
    TAG_ARRAY | (ptr & PTR_MASK)
}

extern "C" fn rt_get_index(arr: u64, idx: u64) -> u64 {
    if (arr & TAG_TYPE_MASK) != TAG_ARRAY {
        return TAG_UNDEFINED;
    }
    let ptr = (arr & PTR_MASK) as *const HeapArray;
    if ptr.is_null() {
        return TAG_UNDEFINED;
    }
    // idx is NaN-boxed f64 — unbox it
    let index = f64::from_bits(idx) as usize;
    unsafe { (*ptr).borrow().get(index).copied().unwrap_or(TAG_UNDEFINED) }
}

/// Allocate a string on the heap and return NaN-boxed pointer
fn box_string(s: String) -> u64 {
    let boxed = Box::new(s);
    let ptr = Box::into_raw(boxed) as u64;
    TAG_STRING | (ptr & PTR_MASK)
}

fn box_value(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.to_bits(),
        Value::Str(s) => box_string((**s).clone()),
        Value::Bool(true) => TAG_TRUE,
        Value::Bool(false) => TAG_FALSE,
        Value::Null => TAG_NULL,
        Value::Undefined => TAG_UNDEFINED,
        _ => TAG_NULL,
    }
}

fn unbox_value(v: u64) -> Value {
    if v == TAG_NULL {
        return Value::Null;
    }
    if v == TAG_UNDEFINED {
        return Value::Undefined;
    }
    if v == TAG_TRUE {
        return Value::Bool(true);
    }
    if v == TAG_FALSE {
        return Value::Bool(false);
    }
    // Check if it's a tagged pointer (string)
    if (v & TAG_TYPE_MASK) == TAG_STRING {
        let ptr = (v & PTR_MASK) as *const String;
        if !ptr.is_null() {
            let s = unsafe { &*ptr };
            return Value::Str(Rc::new(s.clone()));
        }
        return Value::Null;
    }
    // Object pointer → format as [object]
    if (v & TAG_TYPE_MASK) == TAG_OBJECT {
        let ptr = (v & PTR_MASK) as *const HeapObject;
        if !ptr.is_null() {
            let map = unsafe { (*ptr).borrow() };
            let fields: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", k, format_value(&unbox_value(*v))))
                .collect();
            return Value::Str(Rc::new(format!("{{ {} }}", fields.join(", "))));
        }
        return Value::Null;
    }
    // Array pointer
    if (v & TAG_TYPE_MASK) == TAG_ARRAY {
        let ptr = (v & PTR_MASK) as *const HeapArray;
        if !ptr.is_null() {
            let arr = unsafe { (*ptr).borrow() };
            let elems: Vec<String> = arr.iter().map(|v| format_value(&unbox_value(*v))).collect();
            return Value::Str(Rc::new(format!("[{}]", elems.join(", "))));
        }
        return Value::Null;
    }
    // Otherwise it's a raw f64
    Value::Number(f64::from_bits(v))
}

fn format_value(v: &Value) -> String {
    match v {
        Value::Number(n) => {
            if *n == (*n as i64 as f64) && n.is_finite() {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Value::Str(s) => (**s).clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Undefined => "undefined".to_string(),
        _ => format!("{:?}", v),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Native Compiler
// ═══════════════════════════════════════════════════════════════════════════

pub struct NativeCompiler {
    module: JITModule,
    rt_console_log: FuncId,
    rt_str_concat: FuncId,
    rt_typeof: FuncId,
    rt_new_object: FuncId,
    rt_set_field: FuncId,
    rt_get_field: FuncId,
    rt_new_array: FuncId,
    rt_get_index: FuncId,
    /// String constants interned for the module lifetime
    string_pool: Vec<String>,
}

/// Result of native compilation
pub struct CompiledModule {
    _module: JITModule,
    entry_ptr: *const u8,
}

impl CompiledModule {
    pub fn execute(&self) {
        let func: fn() = unsafe { std::mem::transmute(self.entry_ptr) };
        func();
    }
}

impl NativeCompiler {
    pub fn new() -> Result<Self> {
        let mut flag_builder = settings::builder();
        flag_builder.set("use_colocated_libcalls", "false").unwrap();
        flag_builder.set("is_pic", "false").unwrap();
        flag_builder.set("opt_level", "speed").unwrap();

        let isa_builder = cranelift_native::builder().map_err(|e| anyhow!("{}", e))?;
        let isa = isa_builder.finish(settings::Flags::new(flag_builder))?;

        let mut builder = JITBuilder::with_isa(isa, default_libcall_names());

        // Register runtime helper symbols
        builder.symbol("rt_print", rt_print as *const u8);
        builder.symbol("rt_console_log", rt_console_log as *const u8);
        builder.symbol("rt_str_concat", rt_str_concat as *const u8);
        builder.symbol("rt_typeof", rt_typeof as *const u8);
        builder.symbol("rt_new_object", rt_new_object as *const u8);
        builder.symbol("rt_set_field", rt_set_field as *const u8);
        builder.symbol("rt_get_field", rt_get_field as *const u8);
        builder.symbol("rt_new_array", rt_new_array as *const u8);
        builder.symbol("rt_get_index", rt_get_index as *const u8);

        let mut module = JITModule::new(builder);

        // Declare: rt_console_log(argc: i64, a0..a6: i64)
        let mut sig = module.make_signature();
        for _ in 0..8 {
            sig.params.push(AbiParam::new(types::I64));
        }
        let rt_console_log = module.declare_function("rt_console_log", Linkage::Import, &sig)?;

        // Declare: rt_str_concat(a: i64, b: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_str_concat = module.declare_function("rt_str_concat", Linkage::Import, &sig)?;

        // Declare: rt_typeof(val: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_typeof = module.declare_function("rt_typeof", Linkage::Import, &sig)?;

        // Declare: rt_new_object() -> i64
        let mut sig = module.make_signature();
        sig.returns.push(AbiParam::new(types::I64));
        let rt_new_object = module.declare_function("rt_new_object", Linkage::Import, &sig)?;

        // Declare: rt_set_field(obj: i64, field_ptr: i64, field_len: i64, value: i64)
        let mut sig = module.make_signature();
        for _ in 0..4 {
            sig.params.push(AbiParam::new(types::I64));
        }
        let rt_set_field = module.declare_function("rt_set_field", Linkage::Import, &sig)?;

        // Declare: rt_get_field(obj: i64, field_ptr: i64, field_len: i64) -> i64
        let mut sig = module.make_signature();
        for _ in 0..3 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let rt_get_field = module.declare_function("rt_get_field", Linkage::Import, &sig)?;

        // Declare: rt_new_array(argc: i64, a0..a7: i64) -> i64
        let mut sig = module.make_signature();
        for _ in 0..9 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let rt_new_array = module.declare_function("rt_new_array", Linkage::Import, &sig)?;

        // Declare: rt_get_index(arr: i64, idx: i64) -> i64
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let rt_get_index = module.declare_function("rt_get_index", Linkage::Import, &sig)?;

        Ok(Self {
            module,
            rt_console_log,
            rt_str_concat,
            rt_typeof,
            rt_new_object,
            rt_set_field,
            rt_get_field,
            rt_new_array,
            rt_get_index,
            string_pool: Vec::new(),
        })
    }

    fn intern_string(&mut self, s: &str) -> u64 {
        self.string_pool.push(s.to_string());
        let ptr = self.string_pool.last().unwrap() as *const String as u64;
        TAG_STRING | (ptr & PTR_MASK)
    }

    pub fn compile(mut self, ir: &IRModule) -> Result<CompiledModule> {
        let entry_idx = ir.entry_function;

        // Declare all functions first
        let mut func_ids = Vec::new();
        for (i, func) in ir.functions.iter().enumerate() {
            let mut sig = self.module.make_signature();
            if i != entry_idx {
                for _ in 0..func.params.len() {
                    sig.params.push(AbiParam::new(types::I64));
                }
                sig.returns.push(AbiParam::new(types::I64));
            }
            let name = if i == entry_idx {
                "_tsac_entry".to_string()
            } else {
                format!("_tsac_fn_{}", i)
            };
            let id = self.module.declare_function(&name, Linkage::Local, &sig)?;
            func_ids.push(id);
        }

        // Compile each function
        for (i, func) in ir.functions.iter().enumerate() {
            if func.blocks.len() == 1 && func.blocks[0].label == "stub" {
                self.compile_stub(func_ids[i], i == entry_idx, func)?;
                continue;
            }
            self.compile_function(func_ids[i], i == entry_idx, func, &func_ids, ir)?;
        }

        self.module.finalize_definitions()?;
        let entry_ptr = self.module.get_finalized_function(func_ids[entry_idx]);

        Ok(CompiledModule {
            _module: self.module,
            entry_ptr,
        })
    }

    fn compile_stub(&mut self, func_id: FuncId, is_entry: bool, func: &IRFunction) -> Result<()> {
        let mut sig = self.module.make_signature();
        if !is_entry {
            for _ in 0..func.params.len() {
                sig.params.push(AbiParam::new(types::I64));
            }
            sig.returns.push(AbiParam::new(types::I64));
        }

        let mut ctx = Context::new();
        ctx.func.signature = sig;

        let mut fb_ctx = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);

        let entry_block = builder.create_block();
        builder.append_block_params_for_function_params(entry_block);
        builder.switch_to_block(entry_block);
        builder.seal_block(entry_block);

        if is_entry {
            builder.ins().return_(&[]);
        } else {
            let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
            builder.ins().return_(&[null_val]);
        }

        builder.finalize();
        self.module.define_function(func_id, &mut ctx)?;
        Ok(())
    }

    fn compile_function(
        &mut self,
        func_id: FuncId,
        is_entry: bool,
        func: &IRFunction,
        all_func_ids: &[FuncId],
        ir: &IRModule,
    ) -> Result<()> {
        let mut sig = self.module.make_signature();
        if !is_entry {
            for _ in 0..func.params.len() {
                sig.params.push(AbiParam::new(types::I64));
            }
            sig.returns.push(AbiParam::new(types::I64));
        }

        let mut ctx = Context::new();
        ctx.func.signature = sig;

        let mut fb_ctx = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);

        // Create Cranelift blocks for each IR basic block
        let mut cl_blocks = Vec::new();
        for _ in &func.blocks {
            cl_blocks.push(builder.create_block());
        }

        builder.append_block_params_for_function_params(cl_blocks[0]);

        // Allocate Cranelift variables for IR registers
        let max_reg = find_max_reg(func);
        let mut variables: Vec<Variable> = Vec::new();
        for _ in 0..=max_reg {
            let var = builder.declare_var(types::I64);
            variables.push(var);
        }

        // Local variable slots
        let mut local_vars: Vec<Variable> = Vec::new();
        for _ in 0..func.local_count {
            let var = builder.declare_var(types::I64);
            local_vars.push(var);
        }

        // Import runtime helper function references
        let rt_console_log_ref = self
            .module
            .declare_func_in_func(self.rt_console_log, builder.func);
        let rt_str_concat_ref = self
            .module
            .declare_func_in_func(self.rt_str_concat, builder.func);
        let rt_typeof_ref = self
            .module
            .declare_func_in_func(self.rt_typeof, builder.func);

        // Import user-defined function references
        let mut user_func_refs = Vec::new();
        for &fid in all_func_ids {
            let fref = self.module.declare_func_in_func(fid, builder.func);
            user_func_refs.push(fref);
        }

        // Translate each basic block
        for (block_idx, ir_block) in func.blocks.iter().enumerate() {
            builder.switch_to_block(cl_blocks[block_idx]);

            // Set function params into variables for entry block
            if block_idx == 0 && !is_entry {
                for (p, _) in func.params.iter().enumerate() {
                    let param_val = builder.block_params(cl_blocks[0])[p];
                    if p < variables.len() {
                        builder.def_var(variables[p], param_val);
                    }
                }
            }

            for inst in &ir_block.instructions {
                // Stop emitting after a terminator (dead code after return/jump)
                if is_terminator(inst) {
                    self.translate_inst(
                        inst,
                        &mut builder,
                        &variables,
                        &local_vars,
                        &cl_blocks,
                        is_entry,
                        rt_console_log_ref,
                        rt_str_concat_ref,
                        rt_typeof_ref,
                        &user_func_refs,
                        ir,
                    );
                    break;
                }
                self.translate_inst(
                    inst,
                    &mut builder,
                    &variables,
                    &local_vars,
                    &cl_blocks,
                    is_entry,
                    rt_console_log_ref,
                    rt_str_concat_ref,
                    rt_typeof_ref,
                    &user_func_refs,
                    ir,
                );
            }

            // Add terminator if block doesn't end with one
            if !block_ends_with_terminator(&ir_block.instructions) {
                if is_entry {
                    builder.ins().return_(&[]);
                } else {
                    let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.ins().return_(&[null_val]);
                }
            }
        }

        // Seal all blocks
        for block in &cl_blocks {
            builder.seal_block(*block);
        }

        builder.finalize();
        self.module.define_function(func_id, &mut ctx)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn translate_inst(
        &mut self,
        inst: &IRInst,
        builder: &mut FunctionBuilder,
        vars: &[Variable],
        locals: &[Variable],
        blocks: &[cranelift_codegen::ir::Block],
        is_entry: bool,
        rt_console_log_ref: cranelift_codegen::ir::FuncRef,
        rt_str_concat_ref: cranelift_codegen::ir::FuncRef,
        rt_typeof_ref: cranelift_codegen::ir::FuncRef,
        user_func_refs: &[cranelift_codegen::ir::FuncRef],
        ir: &IRModule,
    ) {
        let mf = MemFlags::new();

        match inst {
            // ─── Constants ───────────────────────────────────────────────
            IRInst::ConstI32 { dst, value } => {
                let bits = (*value as f64).to_bits();
                let v = builder.ins().iconst(types::I64, bits as i64);
                builder.def_var(vars[r(dst)], v);
            }
            IRInst::ConstF64 { dst, value } => {
                let bits = value.to_bits();
                let v = builder.ins().iconst(types::I64, bits as i64);
                builder.def_var(vars[r(dst)], v);
            }
            IRInst::ConstBool { dst, value } => {
                let tag = if *value { TAG_TRUE } else { TAG_FALSE };
                let v = builder.ins().iconst(types::I64, tag as i64);
                builder.def_var(vars[r(dst)], v);
            }
            IRInst::ConstStr { dst, value } => {
                let boxed = self.intern_string(value);
                let v = builder.ins().iconst(types::I64, boxed as i64);
                builder.def_var(vars[r(dst)], v);
            }
            IRInst::ConstNull { dst } => {
                let v = builder.ins().iconst(types::I64, TAG_NULL as i64);
                builder.def_var(vars[r(dst)], v);
            }
            IRInst::Mov { dst, src } => {
                let v = builder.use_var(vars[r(src)]);
                builder.def_var(vars[r(dst)], v);
            }

            // ─── Arithmetic (NaN-boxed f64) ──────────────────────────────
            IRInst::Add { dst, lhs, rhs, .. } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f64 = builder.ins().bitcast(types::F64, mf, l);
                let r_f64 = builder.ins().bitcast(types::F64, mf, rv);
                let result = builder.ins().fadd(l_f64, r_f64);
                let result_i64 = builder.ins().bitcast(types::I64, mf, result);
                builder.def_var(vars[r(dst)], result_i64);
            }
            IRInst::Sub { dst, lhs, rhs, .. } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f64 = builder.ins().bitcast(types::F64, mf, l);
                let r_f64 = builder.ins().bitcast(types::F64, mf, rv);
                let result = builder.ins().fsub(l_f64, r_f64);
                let result_i64 = builder.ins().bitcast(types::I64, mf, result);
                builder.def_var(vars[r(dst)], result_i64);
            }
            IRInst::Mul { dst, lhs, rhs, .. } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f64 = builder.ins().bitcast(types::F64, mf, l);
                let r_f64 = builder.ins().bitcast(types::F64, mf, rv);
                let result = builder.ins().fmul(l_f64, r_f64);
                let result_i64 = builder.ins().bitcast(types::I64, mf, result);
                builder.def_var(vars[r(dst)], result_i64);
            }
            IRInst::Div { dst, lhs, rhs, .. } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f64 = builder.ins().bitcast(types::F64, mf, l);
                let r_f64 = builder.ins().bitcast(types::F64, mf, rv);
                let result = builder.ins().fdiv(l_f64, r_f64);
                let result_i64 = builder.ins().bitcast(types::I64, mf, result);
                builder.def_var(vars[r(dst)], result_i64);
            }
            IRInst::Mod { dst, lhs, rhs, .. } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f64 = builder.ins().bitcast(types::F64, mf, l);
                let r_f64 = builder.ins().bitcast(types::F64, mf, rv);
                let div = builder.ins().fdiv(l_f64, r_f64);
                let floored = builder.ins().floor(div);
                let mul = builder.ins().fmul(floored, r_f64);
                let result = builder.ins().fsub(l_f64, mul);
                let result_i64 = builder.ins().bitcast(types::I64, mf, result);
                builder.def_var(vars[r(dst)], result_i64);
            }
            IRInst::Neg { dst, operand, .. } => {
                let v = builder.use_var(vars[r(operand)]);
                let v_f64 = builder.ins().bitcast(types::F64, mf, v);
                let result = builder.ins().fneg(v_f64);
                let result_i64 = builder.ins().bitcast(types::I64, mf, result);
                builder.def_var(vars[r(dst)], result_i64);
            }

            // ─── Comparisons ─────────────────────────────────────────────
            IRInst::CmpEq { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let cmp = builder.ins().icmp(IntCC::Equal, l, rv);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpNeq { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let cmp = builder.ins().icmp(IntCC::NotEqual, l, rv);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpLt { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f = builder.ins().bitcast(types::F64, mf, l);
                let r_f = builder.ins().bitcast(types::F64, mf, rv);
                let cmp = builder.ins().fcmp(FloatCC::LessThan, l_f, r_f);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpLte { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f = builder.ins().bitcast(types::F64, mf, l);
                let r_f = builder.ins().bitcast(types::F64, mf, rv);
                let cmp = builder.ins().fcmp(FloatCC::LessThanOrEqual, l_f, r_f);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpGt { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f = builder.ins().bitcast(types::F64, mf, l);
                let r_f = builder.ins().bitcast(types::F64, mf, rv);
                let cmp = builder.ins().fcmp(FloatCC::GreaterThan, l_f, r_f);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::CmpGte { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let l_f = builder.ins().bitcast(types::F64, mf, l);
                let r_f = builder.ins().bitcast(types::F64, mf, rv);
                let cmp = builder.ins().fcmp(FloatCC::GreaterThanOrEqual, l_f, r_f);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(cmp, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }
            IRInst::Not { dst, operand } => {
                let v = builder.use_var(vars[r(operand)]);
                let is_false = builder.ins().icmp_imm(IntCC::Equal, v, TAG_FALSE as i64);
                let is_null = builder.ins().icmp_imm(IntCC::Equal, v, TAG_NULL as i64);
                let is_undef = builder
                    .ins()
                    .icmp_imm(IntCC::Equal, v, TAG_UNDEFINED as i64);
                let is_zero = builder
                    .ins()
                    .icmp_imm(IntCC::Equal, v, 0f64.to_bits() as i64);
                let falsy = builder.ins().bor(is_false, is_null);
                let falsy = builder.ins().bor(falsy, is_undef);
                let falsy = builder.ins().bor(falsy, is_zero);
                let true_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let false_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let result = builder.ins().select(falsy, true_v, false_v);
                builder.def_var(vars[r(dst)], result);
            }

            // ─── String Operations ───────────────────────────────────────
            IRInst::StrConcat { dst, lhs, rhs } => {
                let l = builder.use_var(vars[r(lhs)]);
                let rv = builder.use_var(vars[r(rhs)]);
                let call = builder.ins().call(rt_str_concat_ref, &[l, rv]);
                let result_val = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result_val);
            }

            // ─── Control Flow ────────────────────────────────────────────
            IRInst::BranchIf {
                cond,
                then_block,
                else_block,
            } => {
                let cond_val = builder.use_var(vars[r(cond)]);
                let is_truthy = is_truthy_val(builder, cond_val);
                builder.ins().brif(
                    is_truthy,
                    blocks[*then_block as usize],
                    &[],
                    blocks[*else_block as usize],
                    &[],
                );
            }
            IRInst::Jump { target } => {
                builder.ins().jump(blocks[*target as usize], &[]);
            }
            IRInst::Return { value } => {
                if is_entry {
                    builder.ins().return_(&[]);
                } else {
                    let ret_val = match value {
                        Some(reg) => builder.use_var(vars[r(reg)]),
                        None => builder.ins().iconst(types::I64, TAG_NULL as i64),
                    };
                    builder.ins().return_(&[ret_val]);
                }
            }

            // ─── Local Variables ─────────────────────────────────────────
            IRInst::LoadLocal { dst, slot } => {
                if (*slot as usize) < locals.len() {
                    let v = builder.use_var(locals[*slot as usize]);
                    builder.def_var(vars[r(dst)], v);
                } else {
                    let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.def_var(vars[r(dst)], null);
                }
            }
            IRInst::StoreLocal { slot, src } => {
                if (*slot as usize) < locals.len() {
                    let v = builder.use_var(vars[r(src)]);
                    builder.def_var(locals[*slot as usize], v);
                }
            }

            // ─── Function Calls ──────────────────────────────────────────
            IRInst::CallDirect {
                dst,
                func_idx,
                args,
            } => {
                let idx = *func_idx as usize;
                if idx < ir.functions.len() {
                    let fn_name = &ir.functions[idx].name;
                    if fn_name == "console.log" {
                        let argc = builder.ins().iconst(types::I64, args.len() as i64);
                        let mut call_args = vec![argc];
                        for i in 0..7 {
                            if i < args.len() {
                                call_args.push(builder.use_var(vars[r(&args[i])]));
                            } else {
                                call_args.push(builder.ins().iconst(types::I64, TAG_NULL as i64));
                            }
                        }
                        builder.ins().call(rt_console_log_ref, &call_args);
                        let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        builder.def_var(vars[r(dst)], null);
                    } else if idx < user_func_refs.len() {
                        let call_args: Vec<CLValue> = args
                            .iter()
                            .map(|reg| builder.use_var(vars[r(reg)]))
                            .collect();
                        let call = builder.ins().call(user_func_refs[idx], &call_args);
                        let results = builder.inst_results(call);
                        if !results.is_empty() {
                            builder.def_var(vars[r(dst)], results[0]);
                        } else {
                            let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                            builder.def_var(vars[r(dst)], null);
                        }
                    } else {
                        let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        builder.def_var(vars[r(dst)], null);
                    }
                } else {
                    let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.def_var(vars[r(dst)], null);
                }
            }

            // ─── Phi Nodes ───────────────────────────────────────────────
            IRInst::Phi { dst, incoming } => {
                if let Some((src, _)) = incoming.first() {
                    let v = builder.use_var(vars[r(src)]);
                    builder.def_var(vars[r(dst)], v);
                } else {
                    let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                    builder.def_var(vars[r(dst)], null);
                }
            }

            // ─── TypeOf ──────────────────────────────────────────────────
            IRInst::TypeOf { dst, operand } => {
                let v = builder.use_var(vars[r(operand)]);
                let call = builder.ins().call(rt_typeof_ref, &[v]);
                let result = builder.inst_results(call)[0];
                builder.def_var(vars[r(dst)], result);
            }

            // ─── Object/Array/Field/Closure → null fallback ──────────────
            IRInst::NewObject { dst }
            | IRInst::GetCapture { dst, .. }
            | IRInst::NewInstance { dst, .. }
            | IRInst::GetField { dst, .. }
            | IRInst::GetIndex { dst, .. }
            | IRInst::Call { dst, .. }
            | IRInst::MakeClosure { dst, .. }
            | IRInst::CallMethod { dst, .. } => {
                let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                builder.def_var(vars[r(dst)], null);
            }
            IRInst::NewArray { dst, .. } => {
                let null = builder.ins().iconst(types::I64, TAG_NULL as i64);
                builder.def_var(vars[r(dst)], null);
            }
            IRInst::SetField { .. } => {}

            // ─── Try/Catch and Throw → no-op ────────────────────────────
            IRInst::SetTryHandler { .. } | IRInst::ClearTryHandler | IRInst::Throw { .. } => {}

            IRInst::Nop => {}
        }
    }
}

fn is_truthy_val(builder: &mut FunctionBuilder, val: CLValue) -> CLValue {
    let not_false = builder
        .ins()
        .icmp_imm(IntCC::NotEqual, val, TAG_FALSE as i64);
    let not_null = builder
        .ins()
        .icmp_imm(IntCC::NotEqual, val, TAG_NULL as i64);
    let not_undef = builder
        .ins()
        .icmp_imm(IntCC::NotEqual, val, TAG_UNDEFINED as i64);
    let not_zero = builder
        .ins()
        .icmp_imm(IntCC::NotEqual, val, 0f64.to_bits() as i64);
    let t1 = builder.ins().band(not_false, not_null);
    let t2 = builder.ins().band(t1, not_undef);
    builder.ins().band(t2, not_zero)
}

fn find_max_reg(func: &IRFunction) -> u32 {
    let mut max = 0u32;
    for block in &func.blocks {
        for inst in &block.instructions {
            for reg in inst_regs(inst) {
                if reg > max {
                    max = reg;
                }
            }
        }
    }
    max + 1
}

fn inst_regs(inst: &IRInst) -> Vec<u32> {
    let mut regs = Vec::new();
    match inst {
        IRInst::ConstI32 { dst, .. }
        | IRInst::ConstF64 { dst, .. }
        | IRInst::ConstBool { dst, .. }
        | IRInst::ConstStr { dst, .. }
        | IRInst::ConstNull { dst }
        | IRInst::NewObject { dst }
        | IRInst::GetCapture { dst, .. }
        | IRInst::NewInstance { dst, .. } => {
            regs.push(dst.0);
        }
        IRInst::Mov { dst, src } => {
            regs.push(dst.0);
            regs.push(src.0);
        }
        IRInst::Add { dst, lhs, rhs, .. }
        | IRInst::Sub { dst, lhs, rhs, .. }
        | IRInst::Mul { dst, lhs, rhs, .. }
        | IRInst::Div { dst, lhs, rhs, .. }
        | IRInst::Mod { dst, lhs, rhs, .. }
        | IRInst::CmpEq { dst, lhs, rhs }
        | IRInst::CmpNeq { dst, lhs, rhs }
        | IRInst::CmpLt { dst, lhs, rhs }
        | IRInst::CmpLte { dst, lhs, rhs }
        | IRInst::CmpGt { dst, lhs, rhs }
        | IRInst::CmpGte { dst, lhs, rhs }
        | IRInst::StrConcat { dst, lhs, rhs } => {
            regs.push(dst.0);
            regs.push(lhs.0);
            regs.push(rhs.0);
        }
        IRInst::Not { dst, operand }
        | IRInst::Neg { dst, operand, .. }
        | IRInst::TypeOf { dst, operand } => {
            regs.push(dst.0);
            regs.push(operand.0);
        }
        IRInst::Call { dst, callee, args } => {
            regs.push(dst.0);
            regs.push(callee.0);
            regs.extend(args.iter().map(|a| a.0));
        }
        IRInst::CallDirect { dst, args, .. } => {
            regs.push(dst.0);
            regs.extend(args.iter().map(|a| a.0));
        }
        IRInst::CallMethod {
            dst, object, args, ..
        } => {
            regs.push(dst.0);
            regs.push(object.0);
            regs.extend(args.iter().map(|a| a.0));
        }
        IRInst::LoadLocal { dst, .. } => regs.push(dst.0),
        IRInst::StoreLocal { src, .. } => regs.push(src.0),
        IRInst::GetField { dst, object, .. } | IRInst::GetIndex { dst, object, .. } => {
            regs.push(dst.0);
            regs.push(object.0);
        }
        IRInst::SetField { object, value, .. } => {
            regs.push(object.0);
            regs.push(value.0);
        }
        IRInst::NewArray { dst, elements } => {
            regs.push(dst.0);
            regs.extend(elements.iter().map(|e| e.0));
        }
        IRInst::BranchIf { cond, .. } => regs.push(cond.0),
        IRInst::Return { value } => {
            if let Some(r) = value {
                regs.push(r.0);
            }
        }
        IRInst::Phi { dst, incoming } => {
            regs.push(dst.0);
            for (r, _) in incoming {
                regs.push(r.0);
            }
        }
        IRInst::MakeClosure { dst, captures, .. } => {
            regs.push(dst.0);
            regs.extend(captures.iter().map(|c| c.0));
        }
        IRInst::SetTryHandler { error_dst, .. } => regs.push(error_dst.0),
        IRInst::Throw { src } => regs.push(src.0),
        _ => {}
    }
    regs
}

fn is_terminator(inst: &IRInst) -> bool {
    matches!(
        inst,
        IRInst::Jump { .. } | IRInst::BranchIf { .. } | IRInst::Return { .. }
    )
}

fn block_ends_with_terminator(insts: &[IRInst]) -> bool {
    insts.last().map_or(false, is_terminator)
}

/// High-level API: compile and run an IR module natively
pub fn compile_and_run(ir: &IRModule) -> Result<()> {
    let compiler = NativeCompiler::new()?;
    let compiled = compiler.compile(ir)?;
    compiled.execute();
    Ok(())
}
