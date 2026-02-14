//! Typed Bytecode Emitter — Converts IR to a compact binary format.
//!
//! The `.tbc` (Typed ByteCode) format is a register-based bytecode that
//! preserves type information for the VM to exploit at runtime.
//!
//! Format:
//! - Header: magic bytes + version + function count
//! - For each function: name, param count, local count, instruction count
//! - Instructions: opcode (1 byte) + operands (variable length)

use tsac_ir::*;

// ═══════════════════════════════════════════════════════════════════════════
// Opcodes
// ═══════════════════════════════════════════════════════════════════════════

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpCode {
    Nop = 0x00,
    Halt = 0x01,

    // Constants
    ConstI32 = 0x10,
    ConstF64 = 0x11,
    ConstBool = 0x12,
    ConstStr = 0x13,
    ConstNull = 0x14,
    Mov = 0x15,

    // Arithmetic (typed)
    AddF64 = 0x20,
    SubF64 = 0x21,
    MulF64 = 0x22,
    DivF64 = 0x23,
    ModF64 = 0x24,
    NegF64 = 0x25,

    // Comparison
    CmpEq = 0x30,
    CmpNeq = 0x31,
    CmpLt = 0x32,
    CmpLte = 0x33,
    CmpGt = 0x34,
    CmpGte = 0x35,
    Not = 0x36,

    // String
    StrConcat = 0x40,

    // Locals
    LoadLocal = 0x50,
    StoreLocal = 0x51,

    // Objects & Arrays
    NewObject = 0x60,
    NewArray = 0x61,
    GetField = 0x62,
    SetField = 0x63,
    GetIndex = 0x64,

    // Functions
    Call = 0x70,
    CallDirect = 0x71,
    Return = 0x72,
    ReturnVoid = 0x73,

    // Control flow
    Jump = 0x80,
    BranchIf = 0x81,
    Phi = 0x82,

    // Misc
    TypeOf = 0x90,

    // Closures & Classes
    MakeClosure = 0xA0,
    GetCapture = 0xA1,
    NewInstance = 0xA2,
    CallMethod = 0xA3,

    // Exception handling
    SetTryHandler = 0xB0,
    ClearTryHandler = 0xB1,
    Throw = 0xB2,
}

// ═══════════════════════════════════════════════════════════════════════════
// TBC File Format
// ═══════════════════════════════════════════════════════════════════════════

/// Magic bytes for .tbc files
pub const TBC_MAGIC: [u8; 4] = [0x54, 0x42, 0x43, 0x00]; // "TBC\0"
pub const TBC_VERSION: u16 = 1;

/// A compiled .tbc module ready for serialization.
#[derive(Debug, Clone)]
pub struct TbcModule {
    pub version: u16,
    pub functions: Vec<TbcFunction>,
    pub string_pool: Vec<String>,
    pub entry_function: u32,
}

#[derive(Debug, Clone)]
pub struct TbcFunction {
    pub name_idx: u32, // Index into string pool
    pub param_count: u16,
    pub local_count: u16,
    pub bytecode: Vec<u8>,
}

// ═══════════════════════════════════════════════════════════════════════════
// Bytecode Emitter
// ═══════════════════════════════════════════════════════════════════════════

pub struct BytecodeEmitter {
    string_pool: Vec<String>,
    string_map: std::collections::HashMap<String, u32>,
}

impl BytecodeEmitter {
    pub fn new() -> Self {
        BytecodeEmitter {
            string_pool: Vec::new(),
            string_map: std::collections::HashMap::new(),
        }
    }

    fn intern_string(&mut self, s: &str) -> u32 {
        if let Some(&idx) = self.string_map.get(s) {
            return idx;
        }
        let idx = self.string_pool.len() as u32;
        self.string_pool.push(s.to_string());
        self.string_map.insert(s.to_string(), idx);
        idx
    }

    /// Emit a TBC module from an IR module.
    pub fn emit(&mut self, ir: &IRModule) -> TbcModule {
        let mut functions = Vec::new();

        for func in &ir.functions {
            let tbc_func = self.emit_function(func);
            functions.push(tbc_func);
        }

        TbcModule {
            version: TBC_VERSION,
            functions,
            string_pool: self.string_pool.clone(),
            entry_function: ir.entry_function as u32,
        }
    }

    fn emit_function(&mut self, func: &IRFunction) -> TbcFunction {
        let name_idx = self.intern_string(&func.name);
        let mut bytecode = Vec::new();

        // Pass 1: Emit bytecode, recording block start offsets and jump patch sites
        let mut block_offsets: Vec<usize> = Vec::with_capacity(func.blocks.len());
        // (byte_position_of_u32, block_id_to_resolve)
        let mut patches: Vec<(usize, u32)> = Vec::new();

        for (_block_idx, block) in func.blocks.iter().enumerate() {
            block_offsets.push(bytecode.len());
            for inst in &block.instructions {
                match inst {
                    IRInst::Jump { target } => {
                        bytecode.push(OpCode::Jump as u8);
                        let patch_pos = bytecode.len();
                        bytecode.extend_from_slice(&0u32.to_le_bytes()); // placeholder
                        patches.push((patch_pos, *target as u32));
                    }
                    IRInst::BranchIf {
                        cond,
                        then_block,
                        else_block,
                    } => {
                        bytecode.push(OpCode::BranchIf as u8);
                        bytecode.extend_from_slice(&cond.0.to_le_bytes());
                        let then_patch = bytecode.len();
                        bytecode.extend_from_slice(&0u32.to_le_bytes()); // placeholder
                        let else_patch = bytecode.len();
                        bytecode.extend_from_slice(&0u32.to_le_bytes()); // placeholder
                        patches.push((then_patch, *then_block as u32));
                        patches.push((else_patch, *else_block as u32));
                    }
                    IRInst::SetTryHandler {
                        catch_block,
                        error_dst,
                    } => {
                        bytecode.push(OpCode::SetTryHandler as u8);
                        let patch_pos = bytecode.len();
                        bytecode.extend_from_slice(&0u32.to_le_bytes()); // placeholder
                        bytecode.extend_from_slice(&error_dst.0.to_le_bytes());
                        patches.push((patch_pos, *catch_block as u32));
                    }
                    other => {
                        self.emit_instruction(&mut bytecode, other);
                    }
                }
            }
        }

        // Pass 2: Patch jump targets with actual byte offsets
        for (patch_pos, block_id) in patches {
            let target_offset = block_offsets
                .get(block_id as usize)
                .copied()
                .unwrap_or(bytecode.len()) as u32;
            bytecode[patch_pos..patch_pos + 4].copy_from_slice(&target_offset.to_le_bytes());
        }

        TbcFunction {
            name_idx,
            param_count: func.params.len() as u16,
            local_count: func.local_count as u16,
            bytecode,
        }
    }

    fn emit_instruction(&mut self, buf: &mut Vec<u8>, inst: &IRInst) {
        match inst {
            IRInst::ConstI32 { dst, value } => {
                buf.push(OpCode::ConstI32 as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&value.to_le_bytes());
            }
            IRInst::ConstF64 { dst, value } => {
                buf.push(OpCode::ConstF64 as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&value.to_le_bytes());
            }
            IRInst::ConstBool { dst, value } => {
                buf.push(OpCode::ConstBool as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.push(if *value { 1 } else { 0 });
            }
            IRInst::ConstStr { dst, value } => {
                let str_idx = self.intern_string(value);
                buf.push(OpCode::ConstStr as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&str_idx.to_le_bytes());
            }
            IRInst::ConstNull { dst } => {
                buf.push(OpCode::ConstNull as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
            }
            IRInst::Mov { dst, src } => {
                buf.push(OpCode::Mov as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&src.0.to_le_bytes());
            }
            IRInst::Add { dst, lhs, rhs, .. } => {
                buf.push(OpCode::AddF64 as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::Sub { dst, lhs, rhs, .. } => {
                buf.push(OpCode::SubF64 as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::Mul { dst, lhs, rhs, .. } => {
                buf.push(OpCode::MulF64 as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::Div { dst, lhs, rhs, .. } => {
                buf.push(OpCode::DivF64 as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::Mod { dst, lhs, rhs, .. } => {
                buf.push(OpCode::ModF64 as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::Neg { dst, operand, .. } => {
                buf.push(OpCode::NegF64 as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&operand.0.to_le_bytes());
            }
            IRInst::CmpEq { dst, lhs, rhs } => {
                buf.push(OpCode::CmpEq as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::CmpNeq { dst, lhs, rhs } => {
                buf.push(OpCode::CmpNeq as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::CmpLt { dst, lhs, rhs } => {
                buf.push(OpCode::CmpLt as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::CmpLte { dst, lhs, rhs } => {
                buf.push(OpCode::CmpLte as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::CmpGt { dst, lhs, rhs } => {
                buf.push(OpCode::CmpGt as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::CmpGte { dst, lhs, rhs } => {
                buf.push(OpCode::CmpGte as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::Not { dst, operand } => {
                buf.push(OpCode::Not as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&operand.0.to_le_bytes());
            }
            IRInst::StrConcat { dst, lhs, rhs } => {
                buf.push(OpCode::StrConcat as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&lhs.0.to_le_bytes());
                buf.extend_from_slice(&rhs.0.to_le_bytes());
            }
            IRInst::LoadLocal { dst, slot } => {
                buf.push(OpCode::LoadLocal as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&slot.to_le_bytes());
            }
            IRInst::StoreLocal { slot, src } => {
                buf.push(OpCode::StoreLocal as u8);
                buf.extend_from_slice(&slot.to_le_bytes());
                buf.extend_from_slice(&src.0.to_le_bytes());
            }
            IRInst::NewObject { dst } => {
                buf.push(OpCode::NewObject as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
            }
            IRInst::NewArray { dst, elements } => {
                buf.push(OpCode::NewArray as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&(elements.len() as u16).to_le_bytes());
                for elem in elements {
                    buf.extend_from_slice(&elem.0.to_le_bytes());
                }
            }
            IRInst::GetField { dst, object, field } => {
                let field_idx = self.intern_string(field);
                buf.push(OpCode::GetField as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&object.0.to_le_bytes());
                buf.extend_from_slice(&field_idx.to_le_bytes());
            }
            IRInst::GetIndex { dst, object, index } => {
                buf.push(OpCode::GetIndex as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&object.0.to_le_bytes());
                buf.extend_from_slice(&index.0.to_le_bytes());
            }
            IRInst::SetField {
                object,
                field,
                value,
            } => {
                let field_idx = self.intern_string(field);
                buf.push(OpCode::SetField as u8);
                buf.extend_from_slice(&object.0.to_le_bytes());
                buf.extend_from_slice(&field_idx.to_le_bytes());
                buf.extend_from_slice(&value.0.to_le_bytes());
            }
            IRInst::Call { dst, callee, args } => {
                buf.push(OpCode::Call as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&callee.0.to_le_bytes());
                buf.extend_from_slice(&(args.len() as u16).to_le_bytes());
                for arg in args {
                    buf.extend_from_slice(&arg.0.to_le_bytes());
                }
            }
            IRInst::CallDirect {
                dst,
                func_idx,
                args,
            } => {
                buf.push(OpCode::CallDirect as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&func_idx.to_le_bytes());
                buf.extend_from_slice(&(args.len() as u16).to_le_bytes());
                for arg in args {
                    buf.extend_from_slice(&arg.0.to_le_bytes());
                }
            }
            IRInst::Return { value: Some(val) } => {
                buf.push(OpCode::Return as u8);
                buf.extend_from_slice(&val.0.to_le_bytes());
            }
            IRInst::Return { value: None } => {
                buf.push(OpCode::ReturnVoid as u8);
            }
            IRInst::Jump { target } => {
                buf.push(OpCode::Jump as u8);
                buf.extend_from_slice(&target.to_le_bytes());
            }
            IRInst::BranchIf {
                cond,
                then_block,
                else_block,
            } => {
                buf.push(OpCode::BranchIf as u8);
                buf.extend_from_slice(&cond.0.to_le_bytes());
                buf.extend_from_slice(&then_block.to_le_bytes());
                buf.extend_from_slice(&else_block.to_le_bytes());
            }
            IRInst::Phi { dst, incoming } => {
                buf.push(OpCode::Phi as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&(incoming.len() as u16).to_le_bytes());
                for (reg, block) in incoming {
                    buf.extend_from_slice(&reg.0.to_le_bytes());
                    buf.extend_from_slice(&block.to_le_bytes());
                }
            }
            IRInst::TypeOf { dst, operand } => {
                buf.push(OpCode::TypeOf as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&operand.0.to_le_bytes());
            }
            IRInst::Nop => {
                buf.push(OpCode::Nop as u8);
            }
            IRInst::SetTryHandler { .. } => {
                // Handled in first-pass loop with patches
            }
            IRInst::ClearTryHandler => {
                buf.push(OpCode::ClearTryHandler as u8);
            }
            IRInst::Throw { src } => {
                buf.push(OpCode::Throw as u8);
                buf.extend_from_slice(&src.0.to_le_bytes());
            }
            IRInst::MakeClosure {
                dst,
                func_idx,
                captures,
            } => {
                buf.push(OpCode::MakeClosure as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&func_idx.to_le_bytes());
                buf.extend_from_slice(&(captures.len() as u16).to_le_bytes());
                for cap in captures {
                    buf.extend_from_slice(&cap.0.to_le_bytes());
                }
            }
            IRInst::GetCapture { dst, index } => {
                buf.push(OpCode::GetCapture as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&index.to_le_bytes());
            }
            IRInst::NewInstance { dst, class_name } => {
                let name_idx = self.intern_string(class_name);
                buf.push(OpCode::NewInstance as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&name_idx.to_le_bytes());
            }
            IRInst::CallMethod {
                dst,
                object,
                method,
                args,
            } => {
                let method_idx = self.intern_string(method);
                buf.push(OpCode::CallMethod as u8);
                buf.extend_from_slice(&dst.0.to_le_bytes());
                buf.extend_from_slice(&object.0.to_le_bytes());
                buf.extend_from_slice(&method_idx.to_le_bytes());
                buf.extend_from_slice(&(args.len() as u16).to_le_bytes());
                for arg in args {
                    buf.extend_from_slice(&arg.0.to_le_bytes());
                }
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Binary Serialization
// ═══════════════════════════════════════════════════════════════════════════

impl TbcModule {
    /// Serialize the module to a byte vector (.tbc file format).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();

        // Header
        buf.extend_from_slice(&TBC_MAGIC);
        buf.extend_from_slice(&self.version.to_le_bytes());
        buf.extend_from_slice(&(self.functions.len() as u32).to_le_bytes());
        buf.extend_from_slice(&self.entry_function.to_le_bytes());

        // String pool
        buf.extend_from_slice(&(self.string_pool.len() as u32).to_le_bytes());
        for s in &self.string_pool {
            let bytes = s.as_bytes();
            buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            buf.extend_from_slice(bytes);
        }

        // Functions
        for func in &self.functions {
            buf.extend_from_slice(&func.name_idx.to_le_bytes());
            buf.extend_from_slice(&func.param_count.to_le_bytes());
            buf.extend_from_slice(&func.local_count.to_le_bytes());
            buf.extend_from_slice(&(func.bytecode.len() as u32).to_le_bytes());
            buf.extend_from_slice(&func.bytecode);
        }

        buf
    }

    /// Get a human-readable summary.
    pub fn summary(&self) -> String {
        let total_bytes: usize = self.functions.iter().map(|f| f.bytecode.len()).sum();
        let mut lines = Vec::new();

        lines.push(format!(
            "TBC Module v{}: {} functions, {} bytes bytecode, {} strings",
            self.version,
            self.functions.len(),
            total_bytes,
            self.string_pool.len()
        ));
        lines.push("═".repeat(60));

        for (i, func) in self.functions.iter().enumerate() {
            let name = &self.string_pool[func.name_idx as usize];
            let entry_marker = if i as u32 == self.entry_function {
                " [ENTRY]"
            } else {
                ""
            };
            lines.push(format!(
                "  fn#{} {} ({} params, {} locals, {} bytes){}",
                i,
                name,
                func.param_count,
                func.local_count,
                func.bytecode.len(),
                entry_marker
            ));
        }

        lines.join("\n")
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tsac_parser::parser;

    fn compile(source: &str) -> TbcModule {
        let module = parser::parse_source(source, &PathBuf::from("test.ts")).unwrap();
        let mut builder = IRBuilder::new();
        let ir = builder.lower_module(&module);
        let mut emitter = BytecodeEmitter::new();
        emitter.emit(&ir)
    }

    #[test]
    fn test_emit_constants() {
        let tbc = compile(
            r#"
            const x: number = 42;
            const y: string = "hello";
        "#,
        );

        let entry = &tbc.functions[tbc.entry_function as usize];
        assert!(entry.bytecode.len() > 0);
        // First byte should be ConstF64 for 42
        assert_eq!(entry.bytecode[0], OpCode::ConstF64 as u8);
    }

    #[test]
    fn test_emit_function() {
        let tbc = compile(
            r#"
            function add(a: number, b: number): number {
                return a + b;
            }
        "#,
        );

        // Should have 2 functions
        assert_eq!(tbc.functions.len(), 2);
        let add_func = &tbc.functions[0];
        assert_eq!(add_func.param_count, 2);
        assert!(add_func.bytecode.len() > 0);
    }

    #[test]
    fn test_string_pool() {
        let tbc = compile(
            r#"
            const name: string = "hello";
            const greeting: string = "world";
        "#,
        );

        // String pool should contain the strings
        assert!(tbc.string_pool.len() >= 2);
        assert!(tbc.string_pool.contains(&"hello".to_string()));
        assert!(tbc.string_pool.contains(&"world".to_string()));
    }

    #[test]
    fn test_serialize_round_trip() {
        let tbc = compile(
            r#"
            const x: number = 42;
            function greet(): string { return "hi"; }
        "#,
        );

        let bytes = tbc.to_bytes();

        // Verify header
        assert_eq!(&bytes[0..4], &TBC_MAGIC);
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        assert_eq!(version, TBC_VERSION);

        let func_count = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
        assert_eq!(func_count, 2);

        // Total size should be reasonable for this small program
        assert!(
            bytes.len() > 20,
            "Expected at least 20 bytes, got {}",
            bytes.len()
        );
        assert!(
            bytes.len() < 500,
            "Expected less than 500 bytes, got {}",
            bytes.len()
        );
    }

    #[test]
    fn test_summary() {
        let tbc = compile(
            r#"
            function add(a: number, b: number): number {
                return a + b;
            }
            const result = add(1, 2);
        "#,
        );

        let summary = tbc.summary();
        assert!(summary.contains("TBC Module v1"));
        assert!(summary.contains("fn#0 add"));
        assert!(summary.contains("[ENTRY]"));
    }
}
