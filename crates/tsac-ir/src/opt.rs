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
        strength_reduce(func); // Pass 2.5: Strength reduction
        licm(func); // Pass 3.5: Hoist loop-invariant code
        dead_code_eliminate(func);
    }
    // Module-level pass: inline small leaf functions
    inline_small_functions(module);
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
// Pass 2.5: Strength Reduction
// ═══════════════════════════════════════════════════════════════════════════

/// Replace expensive operations with cheaper equivalents.
///
/// - `x * 2` → `x + x`
/// - `x * 1` → `mov x`
/// - `x * 0` → `const 0`
/// - `x + 0` / `x - 0` → `mov x`
/// - `x / 1` → `mov x`
fn strength_reduce(func: &mut IRFunction) {
    // First: collect all known constant values
    let mut const_vals: HashMap<Reg, f64> = HashMap::new();
    for block in &func.blocks {
        for inst in &block.instructions {
            match inst {
                IRInst::ConstF64 { dst, value } => {
                    const_vals.insert(*dst, *value);
                }
                IRInst::ConstI32 { dst, value } => {
                    const_vals.insert(*dst, *value as f64);
                }
                _ => {}
            }
        }
    }

    // Apply strength reductions
    for block in &mut func.blocks {
        for inst in &mut block.instructions {
            match inst {
                IRInst::Mul { dst, lhs, rhs, ty } => {
                    // x * 2 → x + x
                    if let Some(&v) = const_vals.get(rhs) {
                        if v == 2.0 {
                            *inst = IRInst::Add {
                                dst: *dst,
                                lhs: *lhs,
                                rhs: *lhs,
                                ty: ty.clone(),
                            };
                            continue;
                        }
                        if v == 1.0 {
                            *inst = IRInst::Mov {
                                dst: *dst,
                                src: *lhs,
                            };
                            continue;
                        }
                        if v == 0.0 {
                            *inst = IRInst::ConstF64 {
                                dst: *dst,
                                value: 0.0,
                            };
                            continue;
                        }
                    }
                    // 2 * x → x + x
                    if let Some(&v) = const_vals.get(lhs) {
                        if v == 2.0 {
                            *inst = IRInst::Add {
                                dst: *dst,
                                lhs: *rhs,
                                rhs: *rhs,
                                ty: ty.clone(),
                            };
                            continue;
                        }
                        if v == 1.0 {
                            *inst = IRInst::Mov {
                                dst: *dst,
                                src: *rhs,
                            };
                            continue;
                        }
                        if v == 0.0 {
                            *inst = IRInst::ConstF64 {
                                dst: *dst,
                                value: 0.0,
                            };
                            continue;
                        }
                    }
                }
                IRInst::Div { dst, lhs, rhs, .. } => {
                    if let Some(&v) = const_vals.get(rhs) {
                        if v == 1.0 {
                            *inst = IRInst::Mov {
                                dst: *dst,
                                src: *lhs,
                            };
                            continue;
                        }
                    }
                }
                IRInst::Add { dst, lhs, rhs, .. } => {
                    if let Some(&v) = const_vals.get(rhs) {
                        if v == 0.0 {
                            *inst = IRInst::Mov {
                                dst: *dst,
                                src: *lhs,
                            };
                            continue;
                        }
                    }
                    if let Some(&v) = const_vals.get(lhs) {
                        if v == 0.0 {
                            *inst = IRInst::Mov {
                                dst: *dst,
                                src: *rhs,
                            };
                            continue;
                        }
                    }
                }
                IRInst::Sub { dst, lhs, rhs, .. } => {
                    if let Some(&v) = const_vals.get(rhs) {
                        if v == 0.0 {
                            *inst = IRInst::Mov {
                                dst: *dst,
                                src: *lhs,
                            };
                            continue;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Pass 3.25: Function Inlining (small leaf functions)
// ═══════════════════════════════════════════════════════════════════════════

const MAX_INLINE_INSTRUCTIONS: usize = 15;

/// Inline small leaf functions at their call sites.
///
/// A function is inlineable if:
///   - It has exactly one basic block
///   - It has ≤ MAX_INLINE_INSTRUCTIONS instructions
///   - It contains no calls (leaf function)
///   - It's not the entry function
fn inline_small_functions(module: &mut IRModule) {
    // Step 1: Identify inlineable functions
    let mut inlineable: HashSet<u32> = HashSet::new();
    for (idx, func) in module.functions.iter().enumerate() {
        if idx == module.entry_function {
            continue;
        }
        // Exclude builtin stubs (console.log, Math.*, Promise.*, etc.)
        if func.name.contains('.') {
            continue;
        }
        // Exclude runtime builtins like __await, __drain_microtasks
        if func.name.starts_with("__") {
            continue;
        }
        // Exclude stub functions (single Return instruction with "stub" label)
        if func.blocks.len() == 1 && func.blocks[0].label == "stub" {
            continue;
        }
        if func.blocks.len() != 1 {
            continue;
        }
        let block = &func.blocks[0];
        if block.instructions.len() > MAX_INLINE_INSTRUCTIONS {
            continue;
        }
        // Exclude functions that use calls, locals, or closures
        let has_unsafe_ops = block.instructions.iter().any(|inst| {
            matches!(
                inst,
                IRInst::Call { .. }
                    | IRInst::CallDirect { .. }
                    | IRInst::CallMethod { .. }
                    | IRInst::LoadLocal { .. }
                    | IRInst::StoreLocal { .. }
                    | IRInst::MakeClosure { .. }
                    | IRInst::GetCapture { .. }
            )
        });
        if has_unsafe_ops {
            continue;
        }
        inlineable.insert(idx as u32);
    }

    if inlineable.is_empty() {
        return;
    }

    // Step 2: Clone inlineable function bodies (to avoid borrow issues)
    let inline_bodies: HashMap<u32, (Vec<(String, crate::IRType)>, Vec<IRInst>)> = inlineable
        .iter()
        .map(|&idx| {
            let func = &module.functions[idx as usize];
            (
                idx,
                (func.params.clone(), func.blocks[0].instructions.clone()),
            )
        })
        .collect();

    // Step 3: For each function, expand CallDirect to inlineable functions
    for func in &mut module.functions {
        // Find max register used in this function
        let mut max_reg: u32 = 0;
        for block in &func.blocks {
            for inst in &block.instructions {
                if let Some(dst) = inst_dst(inst) {
                    max_reg = max_reg.max(dst.0 + 1);
                }
                // Also check source regs
                let mut used = HashSet::new();
                collect_inst_uses(inst, &mut used);
                for r in &used {
                    max_reg = max_reg.max(r.0 + 1);
                }
            }
        }

        let mut any_inlined = false;

        for block in &mut func.blocks {
            let mut new_insts: Vec<IRInst> = Vec::new();
            for inst in block.instructions.drain(..) {
                if let IRInst::CallDirect {
                    dst,
                    func_idx,
                    ref args,
                } = inst
                {
                    if let Some((params, body)) = inline_bodies.get(&func_idx) {
                        // Inline this call!
                        let reg_offset = max_reg;
                        max_reg += 100; // Reserve space for inlined regs

                        // Map parameter regs to argument regs
                        // In single-block functions, params are typically regs 0..N
                        for (i, arg) in args.iter().enumerate() {
                            if i < params.len() {
                                new_insts.push(IRInst::Mov {
                                    dst: Reg(reg_offset + i as u32),
                                    src: *arg,
                                });
                            }
                        }

                        // Copy body instructions with register renaming
                        for body_inst in body {
                            match body_inst {
                                IRInst::Return {
                                    value: Some(ret_reg),
                                } => {
                                    // Map return value to the call destination
                                    new_insts.push(IRInst::Mov {
                                        dst,
                                        src: rename_reg(ret_reg, reg_offset),
                                    });
                                }
                                IRInst::Return { value: None } => {
                                    // void return — set dst to null
                                    new_insts.push(IRInst::ConstNull { dst });
                                }
                                other => {
                                    new_insts.push(rename_inst(other, reg_offset));
                                }
                            }
                        }
                        any_inlined = true;
                        continue;
                    }
                }
                new_insts.push(inst);
            }
            block.instructions = new_insts;
        }

        // If we inlined anything, bump the local count to accommodate new regs
        if any_inlined {
            func.local_count = func.local_count.max(max_reg);
        }
    }
}

/// Rename a register by adding an offset.
fn rename_reg(reg: &Reg, offset: u32) -> Reg {
    Reg(reg.0 + offset)
}

/// Rename all registers in an instruction by adding an offset.
fn rename_inst(inst: &IRInst, offset: u32) -> IRInst {
    let r = |reg: &Reg| Reg(reg.0 + offset);
    match inst {
        IRInst::ConstI32 { dst, value } => IRInst::ConstI32 {
            dst: r(dst),
            value: *value,
        },
        IRInst::ConstF64 { dst, value } => IRInst::ConstF64 {
            dst: r(dst),
            value: *value,
        },
        IRInst::ConstBool { dst, value } => IRInst::ConstBool {
            dst: r(dst),
            value: *value,
        },
        IRInst::ConstStr { dst, value } => IRInst::ConstStr {
            dst: r(dst),
            value: value.clone(),
        },
        IRInst::ConstNull { dst } => IRInst::ConstNull { dst: r(dst) },
        IRInst::Mov { dst, src } => IRInst::Mov {
            dst: r(dst),
            src: r(src),
        },
        IRInst::Add { dst, lhs, rhs, ty } => IRInst::Add {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
            ty: ty.clone(),
        },
        IRInst::Sub { dst, lhs, rhs, ty } => IRInst::Sub {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
            ty: ty.clone(),
        },
        IRInst::Mul { dst, lhs, rhs, ty } => IRInst::Mul {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
            ty: ty.clone(),
        },
        IRInst::Div { dst, lhs, rhs, ty } => IRInst::Div {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
            ty: ty.clone(),
        },
        IRInst::Mod { dst, lhs, rhs, ty } => IRInst::Mod {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
            ty: ty.clone(),
        },
        IRInst::CmpEq { dst, lhs, rhs } => IRInst::CmpEq {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
        },
        IRInst::CmpNeq { dst, lhs, rhs } => IRInst::CmpNeq {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
        },
        IRInst::CmpLt { dst, lhs, rhs } => IRInst::CmpLt {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
        },
        IRInst::CmpLte { dst, lhs, rhs } => IRInst::CmpLte {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
        },
        IRInst::CmpGt { dst, lhs, rhs } => IRInst::CmpGt {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
        },
        IRInst::CmpGte { dst, lhs, rhs } => IRInst::CmpGte {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
        },
        IRInst::Not { dst, operand } => IRInst::Not {
            dst: r(dst),
            operand: r(operand),
        },
        IRInst::Neg { dst, operand, ty } => IRInst::Neg {
            dst: r(dst),
            operand: r(operand),
            ty: ty.clone(),
        },
        IRInst::StrConcat { dst, lhs, rhs } => IRInst::StrConcat {
            dst: r(dst),
            lhs: r(lhs),
            rhs: r(rhs),
        },
        IRInst::TypeOf { dst, operand } => IRInst::TypeOf {
            dst: r(dst),
            operand: r(operand),
        },
        IRInst::LoadLocal { dst, slot } => IRInst::LoadLocal {
            dst: r(dst),
            slot: *slot,
        },
        IRInst::StoreLocal { slot, src } => IRInst::StoreLocal {
            slot: *slot,
            src: r(src),
        },
        IRInst::Nop => IRInst::Nop,
        // Don't inline instructions we can't rename (calls, branches, etc.)
        other => other.clone(),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Pass 3.5: Loop-Invariant Code Motion (LICM)
// ═══════════════════════════════════════════════════════════════════════════

/// LICM: Hoist loop-invariant instructions out of loop bodies.
///
/// Detects natural loops via back-edges, identifies instructions whose results
/// don't change across iterations (constants, pure ops on outer values), and
/// moves them to the preheader block.
fn licm(func: &mut IRFunction) {
    if func.blocks.len() < 3 {
        return; // Need at least preheader + header + body
    }

    // Step 1: Find back-edges (Jump from block B to earlier block H means H is a loop header)
    let mut loops: Vec<(usize, usize)> = Vec::new(); // (header_block, body_block_with_backedge)
    for (block_idx, block) in func.blocks.iter().enumerate() {
        for inst in &block.instructions {
            if let IRInst::Jump { target } = inst {
                let t = *target as usize;
                if t <= block_idx && t < func.blocks.len() {
                    loops.push((t, block_idx));
                }
            }
        }
    }

    if loops.is_empty() {
        return;
    }

    // Step 2: For each loop, find all blocks in the loop body
    for (header, backedge_src) in &loops {
        let header = *header;
        let backedge_src = *backedge_src;

        // Simple heuristic: loop body is all blocks from header to backedge_src (inclusive)
        let loop_blocks: HashSet<usize> = (header..=backedge_src).collect();

        // Step 3: Collect all registers defined inside the loop
        let mut loop_defs: HashSet<Reg> = HashSet::new();
        for &bi in &loop_blocks {
            if bi < func.blocks.len() {
                for inst in &func.blocks[bi].instructions {
                    if let Some(dst) = inst_dst(inst) {
                        loop_defs.insert(dst);
                    }
                }
            }
        }

        // Step 4: Find loop-invariant instructions (fixed-point)
        let mut invariant: HashSet<Reg> = HashSet::new();
        let mut changed = true;
        while changed {
            changed = false;
            for &bi in &loop_blocks {
                if bi >= func.blocks.len() {
                    continue;
                }
                for inst in &func.blocks[bi].instructions {
                    if let Some(dst) = inst_dst(inst) {
                        if invariant.contains(&dst) {
                            continue; // Already marked
                        }
                        if is_loop_invariant(inst, &loop_defs, &invariant) {
                            invariant.insert(dst);
                            changed = true;
                        }
                    }
                }
            }
        }

        if invariant.is_empty() {
            continue;
        }

        // Step 5: Find the preheader block (the block that jumps to the header)
        // The preheader is the block just before the header that has a Jump to header
        let mut preheader = None;
        if header > 0 {
            let prev = header - 1;
            if prev < func.blocks.len() {
                for inst in &func.blocks[prev].instructions {
                    if let IRInst::Jump { target } = inst {
                        if *target as usize == header {
                            preheader = Some(prev);
                        }
                    }
                }
            }
        }

        let preheader = match preheader {
            Some(p) => p,
            None => continue, // Can't hoist without a preheader
        };

        // Step 6: Hoist invariant instructions to preheader (insert before the Jump)
        let mut hoisted: Vec<IRInst> = Vec::new();
        for &bi in &loop_blocks {
            if bi >= func.blocks.len() {
                continue;
            }
            func.blocks[bi].instructions.retain(|inst| {
                if let Some(dst) = inst_dst(inst) {
                    if invariant.contains(&dst) && !has_side_effects(inst) {
                        hoisted.push(inst.clone());
                        return false; // Remove from loop body
                    }
                }
                true
            });
        }

        // Insert hoisted instructions before the last instruction (Jump) in preheader
        if !hoisted.is_empty() {
            let insert_pos = func.blocks[preheader].instructions.len().saturating_sub(1);
            for (i, inst) in hoisted.into_iter().enumerate() {
                func.blocks[preheader]
                    .instructions
                    .insert(insert_pos + i, inst);
            }
        }
    }
}

/// Check if an instruction is loop-invariant.
/// An instruction is invariant if:
///   - It's a constant (no operands)
///   - It's a pure computation whose operands are all defined outside the loop or are themselves invariant
fn is_loop_invariant(inst: &IRInst, loop_defs: &HashSet<Reg>, invariant: &HashSet<Reg>) -> bool {
    // Side-effecting instructions are never invariant
    if has_side_effects(inst) {
        return false;
    }

    match inst {
        // Constants are always invariant
        IRInst::ConstI32 { .. }
        | IRInst::ConstF64 { .. }
        | IRInst::ConstBool { .. }
        | IRInst::ConstStr { .. }
        | IRInst::ConstNull { .. } => true,

        // Pure arithmetic — invariant if operands are outside loop or invariant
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
            operand_invariant(lhs, loop_defs, invariant)
                && operand_invariant(rhs, loop_defs, invariant)
        }

        IRInst::Not { operand, .. }
        | IRInst::Neg { operand, .. }
        | IRInst::TypeOf { operand, .. } => operand_invariant(operand, loop_defs, invariant),

        IRInst::Mov { src, .. } => operand_invariant(src, loop_defs, invariant),

        // LoadLocal is NOT invariant (locals can be modified by StoreLocal in the loop)
        // Phi, GetField, GetIndex, calls are NOT invariant
        _ => false,
    }
}

/// An operand (register) is "invariant" if it's not defined inside the loop,
/// or it IS defined inside the loop but has been marked as invariant.
fn operand_invariant(reg: &Reg, loop_defs: &HashSet<Reg>, invariant: &HashSet<Reg>) -> bool {
    !loop_defs.contains(reg) || invariant.contains(reg)
}

// ═══════════════════════════════════════════════════════════════════════════
// Pass 4: Dead Code Elimination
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
