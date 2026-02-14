//! tsac-vm: Register-based bytecode interpreter for the TS-Aware engine.
//!
//! Executes `.tbc` files produced by `tsac compile`. The VM features:
//! - Register file (growable vector of Values)
//! - Call stack with frames (locals, return address, saved register base)
//! - Direct bytecode dispatch loop
//! - Built-in function resolution

use std::cell::RefCell;
use std::rc::Rc;
use tsac_codegen_bytecode::{OpCode, TbcModule, TBC_MAGIC};
use tsac_runtime::{call_builtin, Output, Value};

// ═══════════════════════════════════════════════════════════════════════════
// TBC Loader
// ═══════════════════════════════════════════════════════════════════════════

/// Load a TBC module from raw bytes.
pub fn load_tbc(bytes: &[u8]) -> Result<TbcModule, String> {
    if bytes.len() < 14 {
        return Err("File too small for TBC format".into());
    }

    let mut pos = 0;

    // Check magic
    if &bytes[pos..pos + 4] != &TBC_MAGIC {
        return Err("Invalid TBC magic bytes".into());
    }
    pos += 4;

    // Version
    let version = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
    pos += 2;

    // Function count
    let func_count =
        u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
    pos += 4;

    // Entry function
    let entry_function =
        u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
    pos += 4;

    // String pool
    let str_count =
        u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
    pos += 4;

    let mut string_pool = Vec::with_capacity(str_count as usize);
    for _ in 0..str_count {
        let len = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        pos += 4;
        let s = String::from_utf8_lossy(&bytes[pos..pos + len]).to_string();
        pos += len;
        string_pool.push(s);
    }

    // Functions
    let mut functions = Vec::with_capacity(func_count as usize);
    for _ in 0..func_count {
        let name_idx =
            u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
        pos += 4;
        let param_count = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
        pos += 2;
        let local_count = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
        pos += 2;
        let bc_len =
            u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
        pos += 4;
        let bytecode = bytes[pos..pos + bc_len].to_vec();
        pos += bc_len;

        functions.push(tsac_codegen_bytecode::TbcFunction {
            name_idx,
            param_count,
            local_count,
            bytecode,
        });
    }

    Ok(TbcModule {
        version,
        functions,
        string_pool,
        entry_function,
    })
}

// ═══════════════════════════════════════════════════════════════════════════
// VM
// ═══════════════════════════════════════════════════════════════════════════

/// A call frame on the VM stack.
#[derive(Debug)]
struct CallFrame {
    /// Function index in the module
    func_idx: u32,
    /// Program counter (byte offset into function bytecode)
    pc: usize,
    /// Base index for this frame's registers
    reg_base: u32,
    /// Local variable slots
    locals: Vec<Value>,
    /// Register to store return value into (in the caller's frame)
    return_reg: Option<u32>,
    /// Captured values from a closure
    captures: Vec<Value>,
}

/// The TS-Aware bytecode VM.
pub struct VM {
    /// The loaded TBC module
    module: TbcModule,
    /// Register file (all frames share this, with reg_base offset)
    registers: Vec<Value>,
    /// Call stack
    frames: Vec<CallFrame>,
    /// Try handler stack: (catch_pc, error_dst_register, frame_depth)
    try_handlers: Vec<TryHandler>,
    /// Captured output (console.log etc.)
    pub output: Output,
    /// Execution statistics
    pub stats: VMStats,
}

/// A try handler entry on the exception stack.
#[derive(Debug, Clone)]
struct TryHandler {
    /// Absolute PC of the catch block
    catch_pc: usize,
    /// Register to write the error value into
    error_dst: usize,
    /// Call stack depth when handler was installed
    frame_depth: usize,
    /// Register base when handler was installed
    reg_base: usize,
}

#[derive(Debug, Default)]
pub struct VMStats {
    pub instructions_executed: u64,
    pub function_calls: u64,
    pub max_stack_depth: usize,
}

impl VM {
    pub fn new(module: TbcModule) -> Self {
        // Pre-allocate registers
        let mut registers = Vec::with_capacity(256);
        registers.resize(256, Value::Undefined);

        VM {
            module,
            registers,
            frames: Vec::new(),
            try_handlers: Vec::new(),
            output: Output::new(),
            stats: VMStats::default(),
        }
    }

    /// Execute the entry function.
    pub fn run(&mut self) -> Result<Value, String> {
        let entry_idx = self.module.entry_function;
        self.call_function(entry_idx, &[], None)?;
        self.execute_loop()
    }

    fn call_function(
        &mut self,
        func_idx: u32,
        args: &[Value],
        return_reg: Option<u32>,
    ) -> Result<(), String> {
        let func = self
            .module
            .functions
            .get(func_idx as usize)
            .ok_or_else(|| format!("Function #{} not found", func_idx))?;

        let reg_base = if self.frames.is_empty() {
            0
        } else {
            let last = self.frames.last().unwrap();
            last.reg_base + 64 // allocate 64 registers per frame
        };

        // Ensure register file is large enough
        let needed = (reg_base + 64) as usize;
        if self.registers.len() < needed {
            self.registers.resize(needed, Value::Undefined);
        }

        // Initialize locals
        let locals = vec![Value::Undefined; func.local_count as usize];

        // Store arguments into the first registers (and first locals)
        for (i, arg) in args.iter().enumerate() {
            self.registers[(reg_base as usize) + i] = arg.clone();
        }

        self.frames.push(CallFrame {
            func_idx,
            pc: 0,
            reg_base,
            locals,
            return_reg,
            captures: Vec::new(),
        });

        self.stats.function_calls += 1;
        if self.frames.len() > self.stats.max_stack_depth {
            self.stats.max_stack_depth = self.frames.len();
        }

        Ok(())
    }

    fn get_reg(&self, reg: u32) -> &Value {
        let frame = self.frames.last().unwrap();
        let idx = (frame.reg_base + reg) as usize;
        &self.registers[idx]
    }

    fn set_reg(&mut self, reg: u32, value: Value) {
        let frame = self.frames.last().unwrap();
        let idx = (frame.reg_base + reg) as usize;

        // Grow registers if needed
        if idx >= self.registers.len() {
            self.registers.resize(idx + 1, Value::Undefined);
        }
        self.registers[idx] = value;
    }

    fn get_local(&self, slot: u32) -> Value {
        let frame = self.frames.last().unwrap();
        frame
            .locals
            .get(slot as usize)
            .cloned()
            .unwrap_or(Value::Undefined)
    }

    fn set_local(&mut self, slot: u32, value: Value) {
        let frame = self.frames.last_mut().unwrap();
        let slot = slot as usize;
        if slot >= frame.locals.len() {
            frame.locals.resize(slot + 1, Value::Undefined);
        }
        frame.locals[slot] = value;
    }

    fn read_u32(&self) -> (u32, usize) {
        let frame = self.frames.last().unwrap();
        let func = &self.module.functions[frame.func_idx as usize];
        let pc = frame.pc;
        let val = u32::from_le_bytes([
            func.bytecode[pc],
            func.bytecode[pc + 1],
            func.bytecode[pc + 2],
            func.bytecode[pc + 3],
        ]);
        (val, 4)
    }

    fn read_u16(&self) -> (u16, usize) {
        let frame = self.frames.last().unwrap();
        let func = &self.module.functions[frame.func_idx as usize];
        let pc = frame.pc;
        let val = u16::from_le_bytes([func.bytecode[pc], func.bytecode[pc + 1]]);
        (val, 2)
    }

    fn read_f64(&self) -> (f64, usize) {
        let frame = self.frames.last().unwrap();
        let func = &self.module.functions[frame.func_idx as usize];
        let pc = frame.pc;
        let val = f64::from_le_bytes([
            func.bytecode[pc],
            func.bytecode[pc + 1],
            func.bytecode[pc + 2],
            func.bytecode[pc + 3],
            func.bytecode[pc + 4],
            func.bytecode[pc + 5],
            func.bytecode[pc + 6],
            func.bytecode[pc + 7],
        ]);
        (val, 8)
    }

    fn read_i32(&self) -> (i32, usize) {
        let frame = self.frames.last().unwrap();
        let func = &self.module.functions[frame.func_idx as usize];
        let pc = frame.pc;
        let val = i32::from_le_bytes([
            func.bytecode[pc],
            func.bytecode[pc + 1],
            func.bytecode[pc + 2],
            func.bytecode[pc + 3],
        ]);
        (val, 4)
    }

    fn advance_pc(&mut self, n: usize) {
        self.frames.last_mut().unwrap().pc += n;
    }

    fn get_string(&self, idx: u32) -> &str {
        &self.module.string_pool[idx as usize]
    }

    // -----------------------------------------------------------------------
    // Main execution loop
    // -----------------------------------------------------------------------

    fn execute_loop(&mut self) -> Result<Value, String> {
        loop {
            if self.frames.is_empty() {
                return Ok(Value::Undefined);
            }

            let frame = self.frames.last().unwrap();
            let func = &self.module.functions[frame.func_idx as usize];

            // Check if we've reached the end of the function
            if frame.pc >= func.bytecode.len() {
                let return_reg = frame.return_reg;
                self.frames.pop();
                if let Some(ret_reg) = return_reg {
                    self.set_reg(ret_reg, Value::Undefined);
                }
                continue;
            }

            let opcode = func.bytecode[frame.pc];
            self.frames.last_mut().unwrap().pc += 1;
            self.stats.instructions_executed += 1;

            match opcode {
                x if x == OpCode::Nop as u8 => {}

                x if x == OpCode::Halt as u8 => {
                    return Ok(Value::Undefined);
                }

                x if x == OpCode::ConstI32 as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (val, n) = self.read_i32();
                    self.advance_pc(n);
                    self.set_reg(dst, Value::Number(val as f64));
                }

                x if x == OpCode::ConstF64 as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (val, n) = self.read_f64();
                    self.advance_pc(n);
                    self.set_reg(dst, Value::Number(val));
                }

                x if x == OpCode::ConstBool as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let frame = self.frames.last().unwrap();
                    let func = &self.module.functions[frame.func_idx as usize];
                    let val = func.bytecode[frame.pc] != 0;
                    self.frames.last_mut().unwrap().pc += 1;
                    self.set_reg(dst, Value::Bool(val));
                }

                x if x == OpCode::ConstStr as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (str_idx, n) = self.read_u32();
                    self.advance_pc(n);
                    let s = self.get_string(str_idx).to_string();
                    self.set_reg(dst, Value::str(s));
                }

                x if x == OpCode::ConstNull as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    self.set_reg(dst, Value::Null);
                }

                x if x == OpCode::Mov as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (src, n) = self.read_u32();
                    self.advance_pc(n);
                    let val = self.get_reg(src).clone();
                    self.set_reg(dst, val);
                }

                x if x == OpCode::AddF64 as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).add(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::SubF64 as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).sub(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::MulF64 as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).mul(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::DivF64 as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).div(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::ModF64 as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).rem(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::NegF64 as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (operand, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(operand).neg();
                    self.set_reg(dst, result);
                }

                x if x == OpCode::CmpEq as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).strict_eq(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::CmpNeq as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).strict_neq(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::CmpLt as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).lt(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::CmpLte as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).lte(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::CmpGt as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).gt(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::CmpGte as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).gte(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::Not as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (operand, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(operand).not();
                    self.set_reg(dst, result);
                }

                x if x == OpCode::StrConcat as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (lhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let (rhs, n) = self.read_u32();
                    self.advance_pc(n);
                    let result = self.get_reg(lhs).str_concat(self.get_reg(rhs));
                    self.set_reg(dst, result);
                }

                x if x == OpCode::LoadLocal as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (slot, n) = self.read_u32();
                    self.advance_pc(n);
                    let val = self.get_local(slot);
                    self.set_reg(dst, val);
                }

                x if x == OpCode::StoreLocal as u8 => {
                    let (slot, n) = self.read_u32();
                    self.advance_pc(n);
                    let (src, n) = self.read_u32();
                    self.advance_pc(n);
                    let val = self.get_reg(src).clone();
                    self.set_local(slot, val);
                }

                x if x == OpCode::NewObject as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    self.set_reg(dst, Value::object());
                }

                x if x == OpCode::NewArray as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (count, n) = self.read_u16();
                    self.advance_pc(n);
                    let mut elements = Vec::with_capacity(count as usize);
                    for _ in 0..count {
                        let (elem, n) = self.read_u32();
                        self.advance_pc(n);
                        elements.push(self.get_reg(elem).clone());
                    }
                    self.set_reg(dst, Value::array_from(elements));
                }

                x if x == OpCode::GetField as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (obj, n) = self.read_u32();
                    self.advance_pc(n);
                    let (field_idx, n) = self.read_u32();
                    self.advance_pc(n);
                    let field = self.get_string(field_idx).to_string();
                    let result = self.get_reg(obj).get_field(&field);
                    self.set_reg(dst, result);
                }

                x if x == OpCode::GetIndex as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (obj, n) = self.read_u32();
                    self.advance_pc(n);
                    let (idx_reg, n) = self.read_u32();
                    self.advance_pc(n);
                    let idx = self.get_reg(idx_reg).as_number() as usize;
                    let obj_val = self.get_reg(obj);
                    let result = match obj_val {
                        Value::Array(arr) => {
                            arr.borrow().get(idx).cloned().unwrap_or(Value::Undefined)
                        }
                        _ => obj_val.get_field(&idx.to_string()),
                    };
                    self.set_reg(dst, result);
                }

                x if x == OpCode::SetField as u8 => {
                    let (obj, n) = self.read_u32();
                    self.advance_pc(n);
                    let (field_idx, n) = self.read_u32();
                    self.advance_pc(n);
                    let (val_reg, n) = self.read_u32();
                    self.advance_pc(n);
                    let field = self.get_string(field_idx).to_string();
                    let val = self.get_reg(val_reg).clone();
                    let obj_val = self.get_reg(obj).clone();
                    obj_val.set_field(&field, val);
                }

                x if x == OpCode::Call as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (callee, n) = self.read_u32();
                    self.advance_pc(n);
                    let (argc, n) = self.read_u16();
                    self.advance_pc(n);
                    let mut args = Vec::with_capacity(argc as usize);
                    for _ in 0..argc {
                        let (arg, n) = self.read_u32();
                        self.advance_pc(n);
                        args.push(self.get_reg(arg).clone());
                    }

                    // Check if it's a function value
                    let callee_val = self.get_reg(callee).clone();
                    match callee_val {
                        Value::Function(func_idx) => {
                            self.call_function(func_idx, &args, Some(dst))?;
                        }
                        Value::Closure { func_idx, captures } => {
                            self.call_function(func_idx, &args, Some(dst))?;
                            // Set captures on the new frame
                            self.frames.last_mut().unwrap().captures = captures;
                        }
                        _ => {
                            // Try as built-in (no-op for now)
                            self.set_reg(dst, Value::Undefined);
                        }
                    }
                }

                x if x == OpCode::CallDirect as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (func_idx, n) = self.read_u32();
                    self.advance_pc(n);
                    let (argc, n) = self.read_u16();
                    self.advance_pc(n);
                    let mut args = Vec::with_capacity(argc as usize);
                    for _ in 0..argc {
                        let (arg, n) = self.read_u32();
                        self.advance_pc(n);
                        args.push(self.get_reg(arg).clone());
                    }

                    // Check if it's a known builtin by name
                    let name = self
                        .module
                        .string_pool
                        .get(
                            self.module
                                .functions
                                .get(func_idx as usize)
                                .map(|f| f.name_idx as usize)
                                .unwrap_or(0),
                        )
                        .cloned()
                        .unwrap_or_default();

                    if name.starts_with("console.")
                        || name.starts_with("Math.")
                        || name.starts_with("React.")
                        || name == "parseInt"
                        || name == "parseFloat"
                        || name == "isNaN"
                    {
                        let result = call_builtin(&name, &args, &mut self.output);
                        self.set_reg(dst, result);
                    } else {
                        self.call_function(func_idx, &args, Some(dst))?;
                    }
                }

                x if x == OpCode::Return as u8 => {
                    let (val_reg, n) = self.read_u32();
                    self.advance_pc(n);
                    let ret_val = self.get_reg(val_reg).clone();
                    let return_reg = self.frames.last().unwrap().return_reg;
                    self.frames.pop();

                    if let Some(ret_reg) = return_reg {
                        if !self.frames.is_empty() {
                            self.set_reg(ret_reg, ret_val.clone());
                        }
                    }

                    if self.frames.is_empty() {
                        return Ok(ret_val);
                    }
                }

                x if x == OpCode::ReturnVoid as u8 => {
                    let return_reg = self.frames.last().unwrap().return_reg;
                    self.frames.pop();

                    if let Some(ret_reg) = return_reg {
                        if !self.frames.is_empty() {
                            self.set_reg(ret_reg, Value::Undefined);
                        }
                    }

                    if self.frames.is_empty() {
                        return Ok(Value::Undefined);
                    }
                }

                x if x == OpCode::Jump as u8 => {
                    let (target_offset, n) = self.read_u32();
                    self.advance_pc(n);
                    // Jump: set pc directly to the byte offset
                    self.frames.last_mut().unwrap().pc = target_offset as usize;
                }

                x if x == OpCode::BranchIf as u8 => {
                    let (cond, n) = self.read_u32();
                    self.advance_pc(n);
                    let (then_offset, n) = self.read_u32();
                    self.advance_pc(n);
                    let (else_offset, n) = self.read_u32();
                    self.advance_pc(n);
                    let cond_val = self.get_reg(cond).clone();
                    if cond_val.is_truthy() {
                        self.frames.last_mut().unwrap().pc = then_offset as usize;
                    } else {
                        self.frames.last_mut().unwrap().pc = else_offset as usize;
                    }
                }

                x if x == OpCode::Phi as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (count, n) = self.read_u16();
                    self.advance_pc(n);
                    let mut last_val = Value::Undefined;
                    for _ in 0..count {
                        let (reg, n) = self.read_u32();
                        self.advance_pc(n);
                        let (_block, n) = self.read_u32();
                        self.advance_pc(n);
                        last_val = self.get_reg(reg).clone();
                    }
                    self.set_reg(dst, last_val);
                }

                x if x == OpCode::TypeOf as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (operand, n) = self.read_u32();
                    self.advance_pc(n);
                    let type_str = self.get_reg(operand).type_of();
                    self.set_reg(dst, Value::str(type_str));
                }

                x if x == OpCode::MakeClosure as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (func_idx, n) = self.read_u32();
                    self.advance_pc(n);
                    let (cap_count, n) = self.read_u16();
                    self.advance_pc(n);
                    let mut captures = Vec::with_capacity(cap_count as usize);
                    for _ in 0..cap_count {
                        let (cap_reg, n) = self.read_u32();
                        self.advance_pc(n);
                        captures.push(self.get_reg(cap_reg).clone());
                    }
                    self.set_reg(dst, Value::closure(func_idx, captures));
                }

                x if x == OpCode::GetCapture as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (index, n) = self.read_u32();
                    self.advance_pc(n);
                    let val = self
                        .frames
                        .last()
                        .unwrap()
                        .captures
                        .get(index as usize)
                        .cloned()
                        .unwrap_or(Value::Undefined);
                    self.set_reg(dst, val);
                }

                x if x == OpCode::NewInstance as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (name_idx, n) = self.read_u32();
                    self.advance_pc(n);
                    let name = self.get_string(name_idx).to_string();
                    self.set_reg(dst, Value::class_instance(name));
                }
                x if x == OpCode::CallMethod as u8 => {
                    let (dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let (obj_reg, n) = self.read_u32();
                    self.advance_pc(n);
                    let (method_idx, n) = self.read_u32();
                    self.advance_pc(n);
                    let (argc, n) = self.read_u16();
                    self.advance_pc(n);
                    let mut args = Vec::with_capacity(argc as usize);
                    for _ in 0..argc {
                        let (arg, n) = self.read_u32();
                        self.advance_pc(n);
                        args.push(self.get_reg(arg).clone());
                    }
                    let method = self.get_string(method_idx).to_string();
                    let obj = self.get_reg(obj_reg).clone();
                    let result = self.call_method(&obj, &method, &args);
                    self.set_reg(dst, result);
                }

                x if x == OpCode::SetTryHandler as u8 => {
                    let (catch_offset, n) = self.read_u32();
                    self.advance_pc(n);
                    let (error_dst, n) = self.read_u32();
                    self.advance_pc(n);
                    let frame = self.frames.last().unwrap();
                    self.try_handlers.push(TryHandler {
                        catch_pc: catch_offset as usize,
                        error_dst: error_dst as usize,
                        frame_depth: self.frames.len(),
                        reg_base: frame.reg_base as usize,
                    });
                }

                x if x == OpCode::ClearTryHandler as u8 => {
                    self.try_handlers.pop();
                }

                x if x == OpCode::Throw as u8 => {
                    let (src, n) = self.read_u32();
                    self.advance_pc(n);
                    let error_val = self.get_reg(src).clone();
                    if let Some(handler) = self.try_handlers.pop() {
                        // Restore call stack to handler's frame depth
                        while self.frames.len() > handler.frame_depth {
                            self.frames.pop();
                        }
                        // Store error value in the handler's error_dst register
                        let abs_reg = handler.reg_base + handler.error_dst;
                        if abs_reg >= self.registers.len() {
                            self.registers.resize(abs_reg + 1, Value::Undefined);
                        }
                        self.registers[abs_reg] = error_val;
                        // Jump to catch block
                        let frame = self.frames.last_mut().unwrap();
                        frame.pc = handler.catch_pc;
                    } else {
                        return Err(format!("Uncaught exception: {:?}", error_val));
                    }
                }

                other => {
                    return Err(format!("Unknown opcode: 0x{:02x}", other));
                }
            }
        }
    }

    fn call_method(&mut self, obj: &Value, method: &str, args: &[Value]) -> Value {
        match obj {
            Value::Array(arr) => match method {
                "push" => {
                    for arg in args {
                        arr.borrow_mut().push(arg.clone());
                    }
                    Value::Number(arr.borrow().len() as f64)
                }
                "pop" => arr.borrow_mut().pop().unwrap_or(Value::Undefined),
                "shift" => {
                    let mut a = arr.borrow_mut();
                    if a.is_empty() {
                        Value::Undefined
                    } else {
                        a.remove(0)
                    }
                }
                "indexOf" => {
                    let target = args.first().cloned().unwrap_or(Value::Undefined);
                    let idx = arr
                        .borrow()
                        .iter()
                        .position(|v| format!("{}", v) == format!("{}", target));
                    Value::Number(idx.map(|i| i as f64).unwrap_or(-1.0))
                }
                "includes" => {
                    let target = args.first().cloned().unwrap_or(Value::Undefined);
                    let found = arr
                        .borrow()
                        .iter()
                        .any(|v| format!("{}", v) == format!("{}", target));
                    Value::Bool(found)
                }
                "join" => {
                    let sep = args
                        .first()
                        .map(|v| format!("{}", v))
                        .unwrap_or(",".to_string());
                    let parts: Vec<String> =
                        arr.borrow().iter().map(|v| format!("{}", v)).collect();
                    Value::str(parts.join(&sep))
                }
                "reverse" => {
                    arr.borrow_mut().reverse();
                    obj.clone()
                }
                "slice" => {
                    let a = arr.borrow();
                    let start = args.first().map(|v| v.as_number()).unwrap_or(0.0) as usize;
                    let end = args.get(1).map(|v| v.as_number()).unwrap_or(a.len() as f64) as usize;
                    let sliced: Vec<Value> = a[start..end.min(a.len())].to_vec();
                    Value::Array(Rc::new(RefCell::new(sliced)))
                }
                "concat" => {
                    let mut result = arr.borrow().clone();
                    for arg in args {
                        if let Value::Array(other) = arg {
                            result.extend(other.borrow().iter().cloned());
                        } else {
                            result.push(arg.clone());
                        }
                    }
                    Value::Array(Rc::new(RefCell::new(result)))
                }
                "map" | "forEach" | "filter" => {
                    // These need closure execution - simplified for now
                    Value::Undefined
                }
                _ => Value::Undefined,
            },
            Value::Str(s) => match method {
                "slice" | "substring" => {
                    let start = args.first().map(|v| v.as_number()).unwrap_or(0.0) as usize;
                    let end = args.get(1).map(|v| v.as_number()).unwrap_or(s.len() as f64) as usize;
                    Value::str(s[start..end.min(s.len())].to_string())
                }
                "includes" => {
                    let target = args.first().map(|v| format!("{}", v)).unwrap_or_default();
                    Value::Bool(s.contains(&target))
                }
                "indexOf" => {
                    let target = args.first().map(|v| format!("{}", v)).unwrap_or_default();
                    Value::Number(s.find(&target).map(|i| i as f64).unwrap_or(-1.0))
                }
                "startsWith" => {
                    let target = args.first().map(|v| format!("{}", v)).unwrap_or_default();
                    Value::Bool(s.starts_with(&target))
                }
                "endsWith" => {
                    let target = args.first().map(|v| format!("{}", v)).unwrap_or_default();
                    Value::Bool(s.ends_with(&target))
                }
                "toLowerCase" => Value::str(s.to_lowercase()),
                "toUpperCase" => Value::str(s.to_uppercase()),
                "trim" => Value::str(s.trim().to_string()),
                "split" => {
                    let sep = args.first().map(|v| format!("{}", v)).unwrap_or_default();
                    let parts: Vec<Value> =
                        s.split(&sep).map(|p| Value::str(p.to_string())).collect();
                    Value::Array(Rc::new(RefCell::new(parts)))
                }
                "replace" => {
                    let search = args.first().map(|v| format!("{}", v)).unwrap_or_default();
                    let replace = args.get(1).map(|v| format!("{}", v)).unwrap_or_default();
                    Value::str(s.replacen(&search, &replace, 1))
                }
                "charAt" => {
                    let idx = args.first().map(|v| v.as_number()).unwrap_or(0.0) as usize;
                    Value::str(
                        s.chars()
                            .nth(idx)
                            .map(|c| c.to_string())
                            .unwrap_or_default(),
                    )
                }
                "repeat" => {
                    let n = args.first().map(|v| v.as_number()).unwrap_or(0.0) as usize;
                    Value::str(s.repeat(n))
                }
                _ => Value::Undefined,
            },
            _ => Value::Undefined,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Convenience: compile-and-run from source
// ═══════════════════════════════════════════════════════════════════════════

/// Compile TypeScript source to bytecode and execute it in one step.
pub fn compile_and_run(
    source: &str,
    path: &std::path::Path,
) -> Result<(Value, Output, VMStats), String> {
    use tsac_codegen_bytecode::BytecodeEmitter;
    use tsac_ir::IRBuilder;
    use tsac_parser::parser;

    let module = parser::parse_source(source, path).map_err(|e| format!("Parse error: {}", e))?;

    let mut ir_builder = IRBuilder::new();
    let ir = ir_builder.lower_module(&module);

    let mut emitter = BytecodeEmitter::new();
    let tbc = emitter.emit(&ir);

    let mut vm = VM::new(tbc);
    let result = vm.run()?;
    let output = std::mem::take(&mut vm.output);
    let stats = std::mem::replace(&mut vm.stats, VMStats::default());
    Ok((result, output, stats))
}

// ═══════════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn run(source: &str) -> (Value, Output, VMStats) {
        compile_and_run(source, &PathBuf::from("test.ts")).unwrap()
    }

    #[test]
    fn test_constants() {
        let (_, _output, stats) = run(r#"
            const x: number = 42;
            const y: string = "hello";
            const z: boolean = true;
        "#);

        // Should execute without error
        assert!(stats.instructions_executed > 0);
    }

    #[test]
    fn test_arithmetic() {
        let (_, _, stats) = run(r#"
            const a: number = 10;
            const b: number = 3;
            const sum: number = a + b;
            const diff: number = a - b;
            const prod: number = a * b;
        "#);

        assert!(stats.instructions_executed > 6);
    }

    #[test]
    fn test_string_creation() {
        let (_, _, stats) = run(r#"
            const greeting: string = "hello";
            const name: string = "world";
        "#);

        assert!(stats.instructions_executed > 0);
    }

    #[test]
    fn test_function_call() {
        let (_, _, stats) = run(r#"
            function add(a: number, b: number): number {
                return a + b;
            }
            const result = add(10, 20);
        "#);

        // Should have at least 2 function calls (add + <module>)
        assert!(
            stats.function_calls >= 2,
            "Expected >= 2 calls, got {}",
            stats.function_calls
        );
    }

    #[test]
    fn test_object_literal() {
        let (_, _, stats) = run(r#"
            const config = { host: "localhost", port: 3000 };
        "#);

        assert!(stats.instructions_executed > 0);
    }

    #[test]
    fn test_string_concat() {
        let (_, _, stats) = run(r#"
            const greeting: string = "Hello, " + "world!";
        "#);

        assert!(stats.instructions_executed > 0);
    }

    #[test]
    fn test_tbc_round_trip() {
        // Compile to bytes, load back, verify structure
        let source = r#"const x: number = 42;"#;
        let module = tsac_parser::parser::parse_source(source, &PathBuf::from("test.ts")).unwrap();
        let mut ir_builder = tsac_ir::IRBuilder::new();
        let ir = ir_builder.lower_module(&module);
        let mut emitter = tsac_codegen_bytecode::BytecodeEmitter::new();
        let tbc = emitter.emit(&ir);
        let bytes = tbc.to_bytes();

        // Load back
        let loaded = load_tbc(&bytes).unwrap();
        assert_eq!(loaded.version, tbc.version);
        assert_eq!(loaded.functions.len(), tbc.functions.len());
        assert_eq!(loaded.string_pool.len(), tbc.string_pool.len());

        // Execute loaded module
        let mut vm = VM::new(loaded);
        vm.run().unwrap();
        assert!(vm.stats.instructions_executed > 0);
    }

    #[test]
    fn test_closure() {
        // Arrow function capturing outer variable
        let (_, _, stats) = run(r#"
            const x: number = 10;
            const add = (y: number) => x + y;
            const result = add(5);
        "#);

        // Should have calls: <module>, <closure>
        assert!(
            stats.function_calls >= 2,
            "Expected >= 2 calls (module + closure), got {}",
            stats.function_calls
        );
        assert!(stats.instructions_executed > 10);
    }

    #[test]
    fn test_closure_nested() {
        // Nested closure: outer captures x, inner captures both
        let (_, _, stats) = run(r#"
            const x: number = 100;
            const makeAdder = (a: number) => (b: number) => a + b;
            const add5 = makeAdder(5);
        "#);

        assert!(stats.function_calls >= 2);
    }

    #[test]
    fn test_if_else() {
        // Should take the then-branch
        let (_, output, _) = run(r#"
            const x: number = 10;
            if (x > 5) { console.log("big"); } else { console.log("small"); }
        "#);
        assert_eq!(output.lines, vec!["big"]);

        // Should take the else-branch
        let (_, output, _) = run(r#"
            const x: number = 2;
            if (x > 5) { console.log("big"); } else { console.log("small"); }
        "#);
        assert_eq!(output.lines, vec!["small"]);
    }

    #[test]
    fn test_while_loop() {
        let (_, output, stats) = run(r#"
            let i: number = 0;
            while (i < 5) {
                console.log(i);
                i = i + 1;
            }
        "#);
        assert_eq!(output.lines, vec!["0", "1", "2", "3", "4"]);
        assert!(stats.instructions_executed > 30);
    }

    #[test]
    fn test_for_loop() {
        let (_, output, _) = run(r#"
            for (let i: number = 0; i < 3; i = i + 1) {
                console.log(i);
            }
        "#);
        assert_eq!(output.lines, vec!["0", "1", "2"]);
    }

    #[test]
    fn test_recursive_fibonacci() {
        let (_, output, stats) = run(r#"
            function fib(n: number): number {
                if (n <= 1) { return n; }
                return fib(n - 1) + fib(n - 2);
            }
            console.log(fib(10));
        "#);
        assert_eq!(output.lines, vec!["55"]);
        assert!(stats.function_calls > 100); // ~177 recursive calls
    }

    #[test]
    fn test_class_new() {
        // Basic class instantiation
        let (_, output, _) = run(r#"
            class Greeter {
                greet(): void {
                    console.log("hello");
                }
            }
            const g = new Greeter();
            console.log("created");
        "#);
        assert_eq!(output.lines, vec!["created"]);
    }

    #[test]
    fn test_class_this() {
        // Constructor with this.field assignments
        let (_, output, _) = run(r#"
            class Counter {
                constructor(n: number) {
                    this.value = n;
                }
            }
            const c = new Counter(42);
            console.log(c.value);
        "#);
        assert_eq!(output.lines, vec!["42"]);
    }

    #[test]
    fn test_class_multi_fields() {
        let (_, output, _) = run(r#"
            class Box {
                constructor(w: number, h: number) {
                    this.width = w;
                    this.height = h;
                }
            }
            const b = new Box(3, 4);
            console.log(b.width);
            console.log(b.height);
        "#);
        assert_eq!(output.lines, vec!["3", "4"]);
    }
}
