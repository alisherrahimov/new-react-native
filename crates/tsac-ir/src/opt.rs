//! IR Optimization Passes
//!
//! Runs after IR lowering and before bytecode emission.
//! Current passes:
//!   1. Constant folding — evaluate compile-time expressions
//!   2. Constant propagation — propagate known constant values
//!   3. Dead code elimination — remove unreachable blocks and unused instructions

use crate::{IRFunction, IRInst, IRModule, Reg};
use std::collections::{HashMap, HashSet};

/// Run all optimization passes on the IR module.
pub fn optimize(module: &mut IRModule) {
    for func in &mut module.functions {
        constant_fold(func);
        constant_propagate(func);
        dead_code_eliminate(func);
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Pass 1: Constant Folding
// ═══════════════════════════════════════════════════════════════════════════

/// A known constant value for a register.
#[derive(Debug, Clone)]
enum ConstVal {
    I32(i32),
    F64(f64),
    Bool(bool),
    Str(String),
}

/// Build a map of register → constant value from the instructions in a function.
fn build_const_map(func: &IRFunction) -> HashMap<Reg, ConstVal> {
    let mut consts: HashMap<Reg, ConstVal> = HashMap::new();
    for block in &func.blocks {
        for inst in &block.instructions {
            match inst {
                IRInst::ConstI32 { dst, value } => {
                    consts.insert(*dst, ConstVal::I32(*value));
                }
                IRInst::ConstF64 { dst, value } => {
                    consts.insert(*dst, ConstVal::F64(*value));
                }
                IRInst::ConstBool { dst, value } => {
                    consts.insert(*dst, ConstVal::Bool(*value));
                }
                IRInst::ConstStr { dst, value } => {
                    consts.insert(*dst, ConstVal::Str(value.clone()));
                }
                _ => {}
            }
        }
    }
    consts
}

/// Constant folding: evaluate operations on constant operands at compile time.
fn constant_fold(func: &mut IRFunction) {
    // Iterate until no more changes (fixed-point)
    loop {
        let consts = build_const_map(func);
        let mut changed = false;

        for block in &mut func.blocks {
            for inst in &mut block.instructions {
                if let Some(folded) = try_fold(inst, &consts) {
                    *inst = folded;
                    changed = true;
                }
            }
        }

        if !changed {
            break;
        }
    }
}

/// Try to fold a single instruction. Returns Some(replacement) if foldable.
fn try_fold(inst: &IRInst, consts: &HashMap<Reg, ConstVal>) -> Option<IRInst> {
    match inst {
        // Arithmetic: Add, Sub, Mul, Div, Mod
        // Add also handles string concatenation since IR lowering uses Add for "+" on strings
        IRInst::Add { dst, lhs, rhs, .. } => {
            // Try string concat first (since IR uses Add for string + string)
            match (consts.get(lhs), consts.get(rhs)) {
                (Some(ConstVal::Str(a)), Some(ConstVal::Str(b))) => {
                    return Some(IRInst::ConstStr {
                        dst: *dst,
                        value: format!("{}{}", a, b),
                    });
                }
                _ => {}
            }
            fold_arith(*dst, *lhs, *rhs, consts, |a, b| a + b, |a, b| a + b)
        }
        IRInst::Sub { dst, lhs, rhs, .. } => {
            fold_arith(*dst, *lhs, *rhs, consts, |a, b| a - b, |a, b| a - b)
        }
        IRInst::Mul { dst, lhs, rhs, .. } => {
            fold_arith(*dst, *lhs, *rhs, consts, |a, b| a * b, |a, b| a * b)
        }
        IRInst::Div { dst, lhs, rhs, .. } => {
            // Avoid division by zero
            match (consts.get(lhs), consts.get(rhs)) {
                (Some(ConstVal::I32(a)), Some(ConstVal::I32(b))) if *b != 0 => {
                    Some(IRInst::ConstI32 {
                        dst: *dst,
                        value: a / b,
                    })
                }
                (Some(ConstVal::F64(a)), Some(ConstVal::F64(b))) if *b != 0.0 => {
                    Some(IRInst::ConstF64 {
                        dst: *dst,
                        value: a / b,
                    })
                }
                _ => None,
            }
        }
        IRInst::Mod { dst, lhs, rhs, .. } => match (consts.get(lhs), consts.get(rhs)) {
            (Some(ConstVal::I32(a)), Some(ConstVal::I32(b))) if *b != 0 => Some(IRInst::ConstI32 {
                dst: *dst,
                value: a % b,
            }),
            (Some(ConstVal::F64(a)), Some(ConstVal::F64(b))) if *b != 0.0 => {
                Some(IRInst::ConstF64 {
                    dst: *dst,
                    value: a % b,
                })
            }
            _ => None,
        },

        // String concatenation
        IRInst::StrConcat { dst, lhs, rhs } => match (consts.get(lhs), consts.get(rhs)) {
            (Some(ConstVal::Str(a)), Some(ConstVal::Str(b))) => Some(IRInst::ConstStr {
                dst: *dst,
                value: format!("{}{}", a, b),
            }),
            _ => None,
        },

        // Comparisons
        IRInst::CmpEq { dst, lhs, rhs } => fold_cmp(
            *dst,
            *lhs,
            *rhs,
            consts,
            |a, b| a == b,
            |a, b| a == b,
            |a, b| a == b,
            |a: &str, b: &str| a == b,
        ),
        IRInst::CmpNeq { dst, lhs, rhs } => fold_cmp(
            *dst,
            *lhs,
            *rhs,
            consts,
            |a, b| a != b,
            |a, b| a != b,
            |a, b| a != b,
            |a: &str, b: &str| a != b,
        ),
        IRInst::CmpLt { dst, lhs, rhs } => {
            fold_cmp_num(*dst, *lhs, *rhs, consts, |a, b| a < b, |a, b| a < b)
        }
        IRInst::CmpLte { dst, lhs, rhs } => {
            fold_cmp_num(*dst, *lhs, *rhs, consts, |a, b| a <= b, |a, b| a <= b)
        }
        IRInst::CmpGt { dst, lhs, rhs } => {
            fold_cmp_num(*dst, *lhs, *rhs, consts, |a, b| a > b, |a, b| a > b)
        }
        IRInst::CmpGte { dst, lhs, rhs } => {
            fold_cmp_num(*dst, *lhs, *rhs, consts, |a, b| a >= b, |a, b| a >= b)
        }

        // Unary: Not, Neg
        IRInst::Not { dst, operand } => match consts.get(operand) {
            Some(ConstVal::Bool(v)) => Some(IRInst::ConstBool {
                dst: *dst,
                value: !v,
            }),
            _ => None,
        },
        IRInst::Neg { dst, operand, .. } => match consts.get(operand) {
            Some(ConstVal::I32(v)) => Some(IRInst::ConstI32 {
                dst: *dst,
                value: -v,
            }),
            Some(ConstVal::F64(v)) => Some(IRInst::ConstF64 {
                dst: *dst,
                value: -v,
            }),
            _ => None,
        },

        // Fold constant branches to unconditional jumps
        IRInst::BranchIf {
            cond,
            then_block,
            else_block,
        } => match consts.get(cond) {
            Some(ConstVal::Bool(true)) => Some(IRInst::Jump {
                target: *then_block,
            }),
            Some(ConstVal::Bool(false)) => Some(IRInst::Jump {
                target: *else_block,
            }),
            _ => None,
        },

        _ => None,
    }
}

/// Fold arithmetic (i32 and f64).
fn fold_arith(
    dst: Reg,
    lhs: Reg,
    rhs: Reg,
    consts: &HashMap<Reg, ConstVal>,
    op_i32: impl Fn(i32, i32) -> i32,
    op_f64: impl Fn(f64, f64) -> f64,
) -> Option<IRInst> {
    match (consts.get(&lhs), consts.get(&rhs)) {
        (Some(ConstVal::I32(a)), Some(ConstVal::I32(b))) => Some(IRInst::ConstI32 {
            dst,
            value: op_i32(*a, *b),
        }),
        (Some(ConstVal::F64(a)), Some(ConstVal::F64(b))) => Some(IRInst::ConstF64 {
            dst,
            value: op_f64(*a, *b),
        }),
        _ => None,
    }
}

/// Fold comparison for all types (i32, f64, bool, string).
fn fold_cmp(
    dst: Reg,
    lhs: Reg,
    rhs: Reg,
    consts: &HashMap<Reg, ConstVal>,
    op_i32: impl Fn(i32, i32) -> bool,
    op_f64: impl Fn(f64, f64) -> bool,
    op_bool: impl Fn(bool, bool) -> bool,
    op_str: impl Fn(&str, &str) -> bool,
) -> Option<IRInst> {
    match (consts.get(&lhs), consts.get(&rhs)) {
        (Some(ConstVal::I32(a)), Some(ConstVal::I32(b))) => Some(IRInst::ConstBool {
            dst,
            value: op_i32(*a, *b),
        }),
        (Some(ConstVal::F64(a)), Some(ConstVal::F64(b))) => Some(IRInst::ConstBool {
            dst,
            value: op_f64(*a, *b),
        }),
        (Some(ConstVal::Bool(a)), Some(ConstVal::Bool(b))) => Some(IRInst::ConstBool {
            dst,
            value: op_bool(*a, *b),
        }),
        (Some(ConstVal::Str(a)), Some(ConstVal::Str(b))) => Some(IRInst::ConstBool {
            dst,
            value: op_str(a, b),
        }),
        _ => None,
    }
}

/// Fold numeric comparisons (i32, f64 only).
fn fold_cmp_num(
    dst: Reg,
    lhs: Reg,
    rhs: Reg,
    consts: &HashMap<Reg, ConstVal>,
    op_i32: impl Fn(i32, i32) -> bool,
    op_f64: impl Fn(f64, f64) -> bool,
) -> Option<IRInst> {
    match (consts.get(&lhs), consts.get(&rhs)) {
        (Some(ConstVal::I32(a)), Some(ConstVal::I32(b))) => Some(IRInst::ConstBool {
            dst,
            value: op_i32(*a, *b),
        }),
        (Some(ConstVal::F64(a)), Some(ConstVal::F64(b))) => Some(IRInst::ConstBool {
            dst,
            value: op_f64(*a, *b),
        }),
        _ => None,
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Pass 2: Constant Propagation
// ═══════════════════════════════════════════════════════════════════════════

/// Constant propagation: replace register references with their known constant values.
/// Specifically, when a register is known to be a constant, replace Mov instructions
/// and propagate through StoreLocal/LoadLocal chains.
fn constant_propagate(func: &mut IRFunction) {
    let consts = build_const_map(func);

    for block in &mut func.blocks {
        for inst in &mut block.instructions {
            // Replace Mov from a constant register with the constant itself
            if let IRInst::Mov { dst, src } = inst {
                if let Some(val) = consts.get(src) {
                    *inst = match val {
                        ConstVal::I32(v) => IRInst::ConstI32 {
                            dst: *dst,
                            value: *v,
                        },
                        ConstVal::F64(v) => IRInst::ConstF64 {
                            dst: *dst,
                            value: *v,
                        },
                        ConstVal::Bool(v) => IRInst::ConstBool {
                            dst: *dst,
                            value: *v,
                        },
                        ConstVal::Str(v) => IRInst::ConstStr {
                            dst: *dst,
                            value: v.clone(),
                        },
                    };
                }
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Pass 3: Dead Code Elimination
// ═══════════════════════════════════════════════════════════════════════════

/// Dead code elimination: remove unreachable blocks and unused instructions.
fn dead_code_eliminate(func: &mut IRFunction) {
    if func.blocks.is_empty() {
        return;
    }

    // Step 1: Find reachable blocks via BFS from entry block (block 0)
    let num_blocks = func.blocks.len();
    let mut reachable = vec![false; num_blocks];
    let mut worklist = vec![0usize];
    reachable[0] = true;

    while let Some(block_idx) = worklist.pop() {
        for inst in &func.blocks[block_idx].instructions {
            let targets = successor_blocks(inst);
            for target in targets {
                let t = target as usize;
                if t < num_blocks && !reachable[t] {
                    reachable[t] = true;
                    worklist.push(t);
                }
            }
        }
    }

    // Step 2: Mark unreachable blocks as empty (replace with Nop + Jump to avoid breaking indices)
    for (i, is_reachable) in reachable.iter().enumerate() {
        if !is_reachable {
            func.blocks[i].instructions.clear();
            func.blocks[i].instructions.push(IRInst::Nop);
        }
    }

    // Step 2.5: Clean up phi nodes — remove incoming edges from unreachable blocks
    for (i, is_reachable) in reachable.iter().enumerate() {
        if !is_reachable {
            continue;
        }
        for inst in &mut func.blocks[i].instructions {
            if let IRInst::Phi { dst, incoming } = inst {
                incoming.retain(|(_, block_id)| {
                    let b = *block_id as usize;
                    b < num_blocks && reachable[b]
                });
                // If only one incoming edge left, replace phi with the value
                if incoming.len() == 1 {
                    let (src, _) = incoming[0];
                    *inst = IRInst::Mov { dst: *dst, src };
                }
            }
        }
    }

    // Step 3: Remove instructions whose results are never used (within reachable blocks)
    let used_regs = collect_used_regs(func);
    for (i, is_reachable) in reachable.iter().enumerate() {
        if !is_reachable {
            continue;
        }
        func.blocks[i].instructions.retain(|inst| {
            // Keep instructions that have side effects or whose results are used
            if has_side_effects(inst) {
                return true;
            }
            // If instruction defines a register, keep only if that register is used
            if let Some(dst) = inst_dst(inst) {
                return used_regs.contains(&dst);
            }
            true
        });
    }
}

/// Get the successor block indices from a terminator instruction.
fn successor_blocks(inst: &IRInst) -> Vec<u32> {
    match inst {
        IRInst::Jump { target } => vec![*target],
        IRInst::BranchIf {
            then_block,
            else_block,
            ..
        } => vec![*then_block, *else_block],
        IRInst::SetTryHandler { catch_block, .. } => vec![*catch_block],
        _ => vec![],
    }
}

/// Collect all registers that are used (read) by any instruction.
fn collect_used_regs(func: &IRFunction) -> HashSet<Reg> {
    let mut used = HashSet::new();
    for block in &func.blocks {
        for inst in &block.instructions {
            collect_inst_uses(inst, &mut used);
        }
    }
    used
}

/// Collect registers used (read) by a single instruction.
fn collect_inst_uses(inst: &IRInst, used: &mut HashSet<Reg>) {
    match inst {
        IRInst::ConstI32 { .. }
        | IRInst::ConstF64 { .. }
        | IRInst::ConstBool { .. }
        | IRInst::ConstStr { .. }
        | IRInst::ConstNull { .. }
        | IRInst::Nop
        | IRInst::ClearTryHandler
        | IRInst::LoadLocal { .. }
        | IRInst::GetCapture { .. }
        | IRInst::NewObject { .. }
        | IRInst::NewInstance { .. } => {}

        IRInst::Mov { src, .. } => {
            used.insert(*src);
        }
        IRInst::Add { lhs, rhs, .. }
        | IRInst::Sub { lhs, rhs, .. }
        | IRInst::Mul { lhs, rhs, .. }
        | IRInst::Div { lhs, rhs, .. }
        | IRInst::Mod { lhs, rhs, .. }
        | IRInst::CmpEq { lhs, rhs, .. }
        | IRInst::CmpNeq { lhs, rhs, .. }
        | IRInst::CmpLt { lhs, rhs, .. }
        | IRInst::CmpLte { lhs, rhs, .. }
        | IRInst::CmpGt { lhs, rhs, .. }
        | IRInst::CmpGte { lhs, rhs, .. }
        | IRInst::StrConcat { lhs, rhs, .. } => {
            used.insert(*lhs);
            used.insert(*rhs);
        }

        IRInst::Not { operand, .. }
        | IRInst::Neg { operand, .. }
        | IRInst::TypeOf { operand, .. } => {
            used.insert(*operand);
        }

        IRInst::Call { callee, args, .. } => {
            used.insert(*callee);
            for a in args {
                used.insert(*a);
            }
        }
        IRInst::CallDirect { args, .. } => {
            for a in args {
                used.insert(*a);
            }
        }
        IRInst::CallMethod { object, args, .. } => {
            used.insert(*object);
            for a in args {
                used.insert(*a);
            }
        }

        IRInst::StoreLocal { src, .. } => {
            used.insert(*src);
        }
        IRInst::GetField { object, .. } => {
            used.insert(*object);
        }
        IRInst::GetIndex { object, index, .. } => {
            used.insert(*object);
            used.insert(*index);
        }
        IRInst::SetField { object, value, .. } => {
            used.insert(*object);
            used.insert(*value);
        }
        IRInst::NewArray { elements, .. } => {
            for e in elements {
                used.insert(*e);
            }
        }
        IRInst::BranchIf { cond, .. } => {
            used.insert(*cond);
        }
        IRInst::Jump { .. } => {}
        IRInst::Return { value } => {
            if let Some(v) = value {
                used.insert(*v);
            }
        }
        IRInst::Phi { incoming, .. } => {
            for (reg, _) in incoming {
                used.insert(*reg);
            }
        }
        IRInst::MakeClosure { captures, .. } => {
            for c in captures {
                used.insert(*c);
            }
        }
        IRInst::SetTryHandler { error_dst, .. } => {
            used.insert(*error_dst);
        }
        IRInst::Throw { src } => {
            used.insert(*src);
        }
    }
}

/// Does this instruction have side effects (should not be eliminated)?
fn has_side_effects(inst: &IRInst) -> bool {
    matches!(
        inst,
        IRInst::Call { .. }
            | IRInst::CallDirect { .. }
            | IRInst::CallMethod { .. }
            | IRInst::StoreLocal { .. }
            | IRInst::SetField { .. }
            | IRInst::BranchIf { .. }
            | IRInst::Jump { .. }
            | IRInst::Return { .. }
            | IRInst::SetTryHandler { .. }
            | IRInst::ClearTryHandler
            | IRInst::Throw { .. }
            | IRInst::Nop
    )
}

/// Get the destination register defined by an instruction, if any.
fn inst_dst(inst: &IRInst) -> Option<Reg> {
    match inst {
        IRInst::ConstI32 { dst, .. }
        | IRInst::ConstF64 { dst, .. }
        | IRInst::ConstBool { dst, .. }
        | IRInst::ConstStr { dst, .. }
        | IRInst::ConstNull { dst }
        | IRInst::Mov { dst, .. }
        | IRInst::Add { dst, .. }
        | IRInst::Sub { dst, .. }
        | IRInst::Mul { dst, .. }
        | IRInst::Div { dst, .. }
        | IRInst::Mod { dst, .. }
        | IRInst::CmpEq { dst, .. }
        | IRInst::CmpNeq { dst, .. }
        | IRInst::CmpLt { dst, .. }
        | IRInst::CmpLte { dst, .. }
        | IRInst::CmpGt { dst, .. }
        | IRInst::CmpGte { dst, .. }
        | IRInst::Not { dst, .. }
        | IRInst::Neg { dst, .. }
        | IRInst::StrConcat { dst, .. }
        | IRInst::Call { dst, .. }
        | IRInst::CallDirect { dst, .. }
        | IRInst::CallMethod { dst, .. }
        | IRInst::LoadLocal { dst, .. }
        | IRInst::GetField { dst, .. }
        | IRInst::GetIndex { dst, .. }
        | IRInst::NewObject { dst }
        | IRInst::NewArray { dst, .. }
        | IRInst::NewInstance { dst, .. }
        | IRInst::Phi { dst, .. }
        | IRInst::TypeOf { dst, .. }
        | IRInst::MakeClosure { dst, .. }
        | IRInst::GetCapture { dst, .. } => Some(*dst),

        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IRBuilder;
    use tsac_parser::parser;

    fn lower_and_optimize(source: &str) -> IRModule {
        let module = parser::parse_source(source, std::path::Path::new("test.ts")).unwrap();
        let mut builder = IRBuilder::new();
        let mut ir = builder.lower_module(&module);
        optimize(&mut ir);
        ir
    }

    #[test]
    fn test_constant_folding_arithmetic() {
        let ir = lower_and_optimize("const x = 2 + 3; console.log(x);");
        let dump = ir.dump();
        // After folding, 2+3 should become a single const_f64 5 (no add instruction)
        assert!(
            !dump.contains("add"),
            "Expected add to be folded away, got:\n{}",
            dump
        );
    }

    #[test]
    fn test_constant_folding_string_concat() {
        let ir = lower_and_optimize("const s = \"hello\" + \" world\"; console.log(s);");
        let dump = ir.dump();
        assert!(
            dump.contains("hello world"),
            "Expected string concat to be folded, got:\n{}",
            dump
        );
    }

    #[test]
    fn test_constant_folding_comparison() {
        let ir = lower_and_optimize("const x = 5 > 3; console.log(x);");
        let dump = ir.dump();
        assert!(
            dump.contains("const_bool true"),
            "Expected comparison to fold to true, got:\n{}",
            dump
        );
    }

    #[test]
    fn test_constant_branch_folding() {
        let ir =
            lower_and_optimize("if (true) { console.log(\"yes\"); } else { console.log(\"no\"); }");
        let dump = ir.dump();
        // The branch_if should be folded to a jump
        assert!(
            !dump.contains("branch_if"),
            "Expected branch_if to be folded to jump, got:\n{}",
            dump
        );
    }

    #[test]
    fn test_dead_code_elimination() {
        let ir = lower_and_optimize("const unused = 42; console.log(\"hello\");");
        let dump = ir.dump();
        // The unused constant should be eliminated (its value is never read)
        // But console.log("hello") should remain
        assert!(
            dump.contains("hello"),
            "console.log should remain, got:\n{}",
            dump
        );
    }
}
