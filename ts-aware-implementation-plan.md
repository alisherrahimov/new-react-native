# TS-Aware React Native Engine — Implementation Plan

> A revised, actionable plan incorporating architectural feedback, risk mitigations, and realistic timelines.

---

## Table of Contents

1. [Project Overview](#1-project-overview)
2. [Revised Architecture](#2-revised-architecture)
3. [Crate Structure](#3-crate-structure)
4. [Phase 0: Foundation & Research](#phase-0-foundation--research-weeks-13)
5. [Phase 1: Typed Parser & AST](#phase-1-typed-parser--ast-weeks-47)
6. [Phase 1.5: Type Inference Engine](#phase-15-type-inference-engine-weeks-810)
7. [Phase 2: Typed IR & Optimization](#phase-2-typed-ir--optimization-weeks-1115)
8. [Phase 3: Bytecode Backend — Dev Mode](#phase-3-bytecode-backend--dev-mode-weeks-1621)
9. [Phase 4: Native Backend — Release Mode](#phase-4-native-backend--release-mode-weeks-2230)
10. [Phase 5: Reanimated & Animation Engine](#phase-5-reanimated--animation-engine-weeks-3135)
11. [Phase 6: Ecosystem & DX](#phase-6-ecosystem--dx-weeks-3644)
12. [Phase 7: Production Hardening](#phase-7-production-hardening-weeks-4556)
13. [Risk Matrix](#risk-matrix)
14. [Realistic Performance Expectations](#realistic-performance-expectations)
15. [Key Architectural Decisions](#key-architectural-decisions)
16. [Success Criteria Per Phase](#success-criteria-per-phase)

---

## 1. Project Overview

### Problem

React Native's current pipeline (Hermes) strips all TypeScript type information before execution. Developers write types, but they're thrown away — resulting in boxed values, hash-table property lookups, and runtime type checks.

### Solution

Build a TypeScript-aware compilation engine that preserves types through the entire pipeline, using them to generate optimized bytecode (dev) or native machine code (release).

### Where It Matters Most

| Scenario                         | Expected Improvement | Why                                   |
| -------------------------------- | -------------------- | ------------------------------------- |
| App cold start                   | 2-3x faster          | No interpreter init, precompiled code |
| Heavy list rendering (1k+ items) | 2-4x faster          | Typed arrays, direct field access     |
| Pure computation                 | 10-15x faster        | Unboxed values, direct arithmetic     |
| Reanimated worklets              | 5-10x faster         | Native ARM64 on UI thread             |
| Memory baseline                  | 30-50% less          | No interpreter, no boxed values       |
| Network-bound screens            | ~1x (no change)      | Bottleneck is I/O, not JS             |
| Native view rendering            | ~1x (no change)      | UIKit/Android Views unchanged         |

### Realistic Overall Impact

- **Typical CRUD app:** ~1.5-2x perceived overall improvement
- **Compute-heavy app** (fintech, analytics): ~4-6x overall improvement
- **Animation-heavy app:** 3-5x smoother (fewer dropped frames)

---

## 2. Revised Architecture

### Pipeline

```
Source (.tsx)
    │
    ▼
┌──────────────────┐
│  tsac-parser     │  Parse TS+JSX, preserve type annotations
│  (OXC/SWC base)  │
└────────┬─────────┘
         │ Typed AST
         ▼
┌──────────────────┐
│  tsac-infer      │  Type inference, control-flow narrowing,
│  (NEW)           │  generic instantiation, closure analysis
└────────┬─────────┘
         │ Fully-Resolved Typed AST
         ▼
┌──────────────────┐
│  tsac-types      │  Struct layout calculation, memory layout,
│                  │  monomorphization, calling conventions
└────────┬─────────┘
         │ Layout-Annotated Types
         ▼
┌──────────────────┐
│  tsac-ir         │  Lower to typed IR, run optimization passes,
│                  │  escape analysis, inlining, closure promotion
└────────┬─────────┘
         │ Optimized Typed IR
         ▼
    ┌────┴────┐
    │         │
    ▼         ▼
┌────────┐ ┌──────────┐
│ Debug  │ │ Release  │
│ .tbc   │ │ .so/.dylib│
│ bytecodeClient│ │ Cranelift │
└────┬───┘ └─────┬────┘
     │           │
     ▼           ▼
┌────────┐ ┌──────────┐
│tsac-vm │ │tsac-     │
│(device)│ │runtime   │
│        │ │(device)  │
└────────┘ └──────────┘
```

### Key Change from Original: `tsac-infer` Crate

The original plan assumed most types are explicitly annotated. In reality, ~60-70% of types in production TypeScript are **inferred**. A dedicated inference crate handles:

- Local type inference (variable declarations, return types, lambda params)
- Control-flow narrowing (`typeof`, `instanceof`, truthiness checks, discriminated unions)
- Generic instantiation inference (infer `T` from call-site arguments)
- Type widening/narrowing rules

### React Reconciler Strategy (Phased)

| Phase   | Approach                                         | Risk        |
| ------- | ------------------------------------------------ | ----------- |
| 3 (MVP) | Run React's reconciler unmodified in bytecode VM | Zero risk   |
| 6       | Type-annotate a fork of React's reconciler       | Medium risk |
| 7+      | Custom minimal reconciler (optional)             | High risk   |

This avoids the biggest architectural risk while still delivering value early.

### iOS Deployment (Revised)

**Original plan:** `dlopen("libapp.dylib")` — **this will be rejected by the App Store.**

**Revised plan:**

- **Android release:** `dlopen("libapp.so")` ✅ (works as-is)
- **iOS release:** Compile TS → `.o` object files → statically link into `App.framework` → embed in app binary (same pattern as Flutter's `App.framework`)

---

## 3. Crate Structure

| Crate                   | Lines (Revised) | Runs Where        | Purpose                          |
| ----------------------- | --------------- | ----------------- | -------------------------------- |
| `tsac-parser`           | ~8k             | Build machine     | Parse .tsx → Typed AST           |
| `tsac-infer` (**NEW**)  | ~10k            | Build machine     | Type inference & narrowing       |
| `tsac-types`            | ~12k            | Build machine     | Struct layouts, monomorphization |
| `tsac-ir`               | ~15k            | Build machine     | Lower AST → typed IR + optimize  |
| `tsac-codegen-bytecode` | ~5k             | Build machine     | IR → .tbc bytecode (debug)       |
| `tsac-codegen-native`   | ~12k            | Build machine     | IR → ARM64/x86 via Cranelift     |
| `tsac-cli`              | ~3k             | Build machine     | CLI, file watcher, dev server    |
| `tsac-runtime`          | ~8k             | Device            | GC, strings, async, JSI bridge   |
| `tsac-vm`               | ~3k             | Device (dev only) | Bytecode interpreter             |
| **Total**               | **~76k**        |                   |                                  |

---

## Phase 0: Foundation & Research (Weeks 1–3)

> **Goal:** Set up infrastructure, evaluate parser base, define TS subset, create benchmark baseline.
> **Milestone:** Parse a `.tsx` file and print its Typed AST with type annotations preserved.

### Week 1: Project Setup

- [ ] Initialize Cargo workspace with all 9 crates
- [ ] Set up CI (GitHub Actions: `cargo build`, `cargo test`, `cargo clippy`)
- [ ] Create example `.tsx` files for testing (trivial → complex)
  - `hello.tsx` — `const x: number = 5;`
  - `component.tsx` — basic React component with typed props
  - `list.tsx` — FlatList with typed data
  - `complex.tsx` — generics, unions, closures
- [ ] Set up benchmark suite skeleton
  - Fibonacci(40) — pure compute baseline
  - Array map/reduce 10k items — typed iteration
  - Object property access 1M times — struct vs hash table

### Week 2: Parser Evaluation

- [ ] **Evaluate OXC vs SWC** for parser base
  - Fork both, attempt to produce a Typed AST from `component.tsx`
  - Measure: parse speed, AST fidelity (are type annotations preserved?), Rust API ergonomics
  - Decision criteria:
    - Does it preserve generic type params? (`useState<number>`)
    - Does it preserve interface declarations as AST nodes?
    - Does it preserve JSX element types?
  - **Decision due: end of Week 2**
- [ ] Study Hermes bytecode format — document `.hbc` structure for reference
- [ ] Study Cranelift API basics — compile a trivial function to ARM64

### Week 3: Specification

- [ ] Define TypeScript subset for v0.1 (supported / deferred / never):

  ```
  SUPPORTED (v0.1):
    number, string, boolean, null, undefined, void
    interface, type alias (non-conditional)
    Array<T>, typed tuples
    Functions with typed params/return
    Basic generics (single type param, concrete instantiation)
    const, let (no var)
    if/else, for, for..of, while
    Arrow functions, closures
    Template literals (basic)
    async/await (lowered to state machines)

  DEFERRED (v0.2+):
    Union types (tagged unions)
    Discriminated unions
    Optional chaining (?.)
    Nullish coalescing (??)
    Mapped types, conditional types
    Utility types (Partial, Omit, etc.)
    Decorators
    Enums (compile to constants)
    Namespace

  NEVER:
    eval(), new Function()
    Proxy, Reflect
    with statement
    __proto__ manipulation
    arguments object (use ...rest)
  ```

- [ ] Design `.tbc` binary file format specification
- [ ] Design typed↔untyped interop ABI (boxing/unboxing boundary protocol)
- [ ] Create `tsac check hello.tsx` CLI — parses and prints AST

### Phase 0 Exit Criteria

- [ ] Parser chosen (OXC or SWC) with documented rationale
- [ ] `tsac check component.tsx` prints a Typed AST with type annotations visible
- [ ] `.tbc` format spec documented
- [ ] Benchmark baseline numbers recorded (Hermes running same examples)

---

## Phase 1: Typed Parser & AST (Weeks 4–7)

> **Goal:** Robust parser that handles real-world React Native TypeScript.
> **Milestone:** Parse a 500-line React component with all types resolved in the AST.

### Week 4–5: Core Parser Integration

- [ ] Wrap chosen parser (OXC/SWC) in `TypedAST` nodes
  - Every `Expression`, `Statement`, `Declaration` node gets a `resolved_type: Option<TypeId>` field
  - JSX elements get typed props: `<Component prop={value}>` → `TypedJSXElement { props: Vec<(name, TypeId)> }`
- [ ] Parse and preserve:
  - Interface declarations → `TypedInterfaceDecl { fields: Vec<(name, TypeAnnotation)> }`
  - Type aliases → `TypedTypeAlias { name, type_params, target }`
  - Function signatures → `TypedFnSig { params: Vec<(name, TypeAnnotation)>, return_type }`
  - Generic type params → `TypeParam { name, constraint, default }`
- [ ] Module resolution — Node algorithm (follow `package.json` exports, `tsconfig.json` paths)
- [ ] Import resolution — track which types are imported from where

### Week 6: Type Annotation Resolution

- [ ] Resolve primitive annotations: `number` → `Type::F64`, `string` → `Type::StringRef`, `boolean` → `Type::I8`
- [ ] Resolve interface/object types:
  ```
  interface Product { name: string; price: number; }
  →
  Type::Struct {
    fields: [
      { name: "name", type: StringRef, offset: 0 },
      { name: "price", type: F64, offset: 8 },
    ],
    total_size: 16,
    alignment: 8,
  }
  ```
- [ ] Resolve array types: `Product[]` → `Type::Array { element: TypeId(Product) }`
- [ ] Resolve function types: `(id: number) => void` → `Type::Function { params: [F64], ret: Void }`

### Week 7: JSX & Generic Annotations

- [ ] JSX transform to typed `createElement`:
  ```typescript
  <ProductList items={products} onSelect={handleSelect} />
  // → TypedCreateElement {
  //     component: "ProductList",
  //     props_type: TypeId(ProductListProps),
  //     props: { items: TypeId(Product[]), onSelect: TypeId((number) => void) }
  //   }
  ```
- [ ] Parse generic instantiations: `useState<number>(0)` → knows return is `[number, SetState<number>]`
- [ ] Basic generic resolution: `Array<number>` and `Array<Product>` recorded as separate type entries
- [ ] Error reporting: unknown types, missing imports → clear error messages with source location

### Phase 1 Exit Criteria

- [ ] Parse all 4 example files with type annotations fully resolved
- [ ] `tsac check component.tsx` shows typed AST with every node annotated
- [ ] Module imports resolved across files
- [ ] Handles React-specific patterns: `FC<Props>`, `useState<T>`, `useRef<T>`

---

## Phase 1.5: Type Inference Engine (Weeks 8–10)

> **Goal:** Infer types for code without explicit annotations (~60% of real TS code).
> **Milestone:** Run inference on a file with no type annotations and correctly infer all types.

### Week 8: Local Type Inference

- [ ] Variable initialization inference:
  ```typescript
  const x = 5; // → infer number
  const s = "hello"; // → infer string
  const items = [1, 2, 3]; // → infer number[]
  const obj = { a: 1, b: "hi" }; // → infer { a: number, b: string }
  ```
- [ ] Return type inference (from function body):
  ```typescript
  function add(a: number, b: number) {
    // return type inferred as number
    return a + b;
  }
  ```
- [ ] Lambda parameter inference from call context:
  ```typescript
  const nums = [1, 2, 3];
  nums.map((x) => x * 2); // x inferred as number from Array<number>.map signature
  ```

### Week 9: Control-Flow Narrowing

- [ ] `typeof` narrowing:
  ```typescript
  function process(x: string | number) {
    if (typeof x === "string") {
      // x narrowed to string here
      return x.toUpperCase();
    }
    // x narrowed to number here
    return x + 1;
  }
  ```
- [ ] Truthiness narrowing: `if (x) { /* x is non-null here */ }`
- [ ] `instanceof` narrowing
- [ ] Discriminated union narrowing:
  ```typescript
  type Result = { ok: true; value: number } | { ok: false; error: string };
  function handle(r: Result) {
    if (r.ok) {
      // r.value is number here
    }
  }
  ```
- [ ] Assignment narrowing: `let x: string | null = null; x = "hello"; // x is string`

### Week 10: Generic Instantiation Inference

- [ ] Infer type parameters from arguments:
  ```typescript
  function identity<T>(x: T): T {
    return x;
  }
  identity(42); // T inferred as number
  identity("hi"); // T inferred as string
  ```
- [ ] Infer from React hook patterns:
  ```typescript
  const [count, setCount] = useState(0); // infer useState<number>
  const ref = useRef(null); // infer useRef<null>
  ```
- [ ] Handle common utility types: `Partial<T>`, `Required<T>`, `Pick<T, K>`, `Omit<T, K>`
      (unfold to concrete struct types at instantiation)

### Phase 1.5 Exit Criteria

- [ ] Inference handles all 4 example files with type annotations removed
- [ ] Control-flow narrowing correctly narrows union types
- [ ] `tsac check --show-inferred` displays inferred types for every expression
- [ ] Coverage report: `tsac coverage component.tsx` → "98% typed, 2% any/unknown"

---

## Phase 2: Typed IR & Optimization (Weeks 11–15)

> **Goal:** Lower Typed AST into typed IR. Apply type-aware optimization passes.
> **Milestone:** Compile a typed function to IR and demonstrate eliminated type checks, inlined functions, stack-allocated objects.

### Week 11: IR Design & Basic Lowering

- [ ] Design IR instruction set (register-based, typed):
  ```
  Typed loads:     LoadI64, LoadF64, LoadString, LoadBool
  Struct ops:      AllocStruct(TypeId), GetField(offset), SetField(offset)
  Array ops:       ArrayNew(TypeId, len), ArrayGet(TypeId, idx), ArraySet
  Arithmetic:      AddF64, MulF64, SubF64, DivF64 (no type check!)
  Comparison:      CmpF64, CmpI64, CmpString
  Control flow:    Branch, Jump, Return
  Calls:           CallDirect(FnId), CallVirtual(vtable_idx)
  Type boundaries: BoxValue(TypeId), UnboxValue(TypeId)  ← typed↔untyped interop
  Closure:         MakeClosure(FnId, CaptureEnv), CallClosure
  ```
- [ ] Lower expressions: binary ops, property access, function calls
- [ ] Lower statements: variable decl, assignment, return, if/else

### Week 12: Control Flow & Closures

- [ ] Lower control flow: if/else → Branch, for → Loop, while → Loop
- [ ] Lower try/catch → ExceptionTable entries
- [ ] **Closure analysis & promotion:**

  - Detect captured variables
  - Classify: escaping vs non-escaping closures
  - Escaping closures → promote captured vars to `ClosureEnv` heap struct
  - Non-escaping closures → captured vars stay on stack

  ```
  // Escaping closure example:
  function makeCounter() {
    let count = 0;                    // ← promoted to heap
    return () => count++;             // ← ClosureEnv { count: &mut i64 }
  }

  // Non-escaping closure (inlineable):
  items.map(x => x * 2);             // ← x stays on stack, closure inlined
  ```

- [ ] Lower async/await to state machines (Rust-style async transform)

### Week 13: Optimization Passes (Part 1)

- [ ] **Constant folding:** evaluate compile-time-known expressions
  - `2 + 3` → `5`
  - `Platform.OS === "ios"` → `true` or `false` (based on build target)
  - `__DEV__` → `true` or `false`
- [ ] **Dead code elimination:**
  - Remove unreachable branches after constant folding
  - Remove unused variables and imports
  - Remove `if (__DEV__)` blocks in release builds
- [ ] **Escape analysis:**

  - Objects that don't escape function scope → stack-allocate
  - Closures passed to `.map/.filter` → inline candidate

  ```
  // Before escape analysis:
  const temp = { x: 1, y: 2 };   // heap alloc
  return temp.x + temp.y;

  // After escape analysis:
  // stack alloc temp, or eliminate entirely:
  return 1 + 2;  // → constant folded to 3
  ```

### Week 14: Optimization Passes (Part 2)

- [ ] **Function inlining:**
  - Inline small functions (< 20 IR instructions)
  - Inline callbacks in `.map/.filter/.reduce` into loop body
  - Inline arrow functions passed to known higher-order functions
- [ ] **Devirtualization:**
  - When concrete type is known → replace `CallVirtual` with `CallDirect`
  - When callback type is known → inline directly
- [ ] **useMemo / useCallback elimination:**
  - If dependency array is provably stable (all deps are primitives or constants) → eliminate wrapper
  - If function is pure and small → inline at call site

### Week 15: IR Validation & Testing

- [ ] Build IR printer (human-readable text format for debugging)
- [ ] Build IR verifier (type-check all registers, verify control flow)
- [ ] Benchmark IR optimizations: show before/after instruction counts
- [ ] Test suite: 50+ test cases covering all IR lowering paths

### Phase 2 Exit Criteria

- [ ] All 4 example files compile to typed IR
- [ ] IR printer shows zero `TypeCheck` or `Unbox` instructions for fully-typed code
- [ ] Escape analysis demonstrated: stack-allocated object in IR output
- [ ] Function inlining demonstrated: `.map` callback inlined into loop

---

## Phase 3: Bytecode Backend — Dev Mode (Weeks 16–21)

> **Goal:** Working end-to-end compiler. `.tsx` → `.tbc` → run on device.
> **Milestone:** React Native "Hello World" running on a real device via typed bytecode.

### Week 16–17: Bytecode Emitter

- [ ] Implement `.tbc` binary emitter:
  ```
  .tbc format:
  ┌────────────────────────────────────┐
  │ Header: magic (TBC\0), version    │
  │ Type Table: all struct layouts     │
  │ String Pool: deduplicated UTF-8   │
  │ Function Table: signatures + offsets│
  │ Bytecode: compact typed opcodes   │
  │ Source Map: bytecode offset → .tsx │  ← NEW (was missing)
  └────────────────────────────────────┘
  ```
- [ ] Design opcode encoding (~50 opcodes, each implies operand types)
- [ ] Emit source map table (bytecode offset → file:line:column) for dev debugging
- [ ] Write `.tbc` file reader/validator

### Week 18–19: Bytecode VM

- [ ] Build register-based VM in Rust (~3k lines)
  - Typed registers: each register knows its type, no runtime checks
  - Direct field access: `GET_FIELD_F64 r2, r1, #8` → one pointer dereference
  - ~50 opcodes (vs Hermes ~250) — simpler because types are known
- [ ] Implement garbage collector:
  - **Mark-sweep (non-moving) for v1** — simpler than semi-space, easier to integrate
  - Precise: knows exact object layouts from type table, walks only typed refs
  - Bump allocator for fast allocation (~3ns per alloc)
  - Upgrade to semi-space in Phase 7 if needed
- [ ] Implement string runtime: interning, concatenation, UTF-16 encoding

### Week 20: React Native Integration

- [ ] Implement JSI bridge layer (`facebook::jsi::Runtime` interface)
  - This makes the engine a **drop-in Hermes replacement**
  - React Native, TurboModules, Fabric all work without modification
- [ ] React reconciler: **run React's reconciler unmodified** in the VM
  - `react` and `react-native` packages compiled in "compatibility mode" (untyped)
  - Only user code benefits from typed compilation
- [ ] React hooks runtime: `useState`, `useEffect`, `useRef` storage slots
- [ ] Async runtime: Promise microtask queue, setTimeout/setInterval

### Week 21: Platform Integration & Hot Reload

- [ ] Android integration:
  - `libtsruntime.so` — packaged via Gradle
  - Load `.tbc` from assets directory
  - JNI bridge for platform APIs (fetch, timers, console.log)
- [ ] iOS integration:
  - `TSRuntime.framework` — Xcode build phase
  - Load `.tbc` from app bundle
  - Objective-C/Swift bridge for platform APIs
- [ ] Hot reload:
  - File watcher → detect changed `.tsx` files
  - Incremental recompile: only recompile changed file + dependents
  - Push new `.tbc` module to device via WebSocket
  - VM swaps function table entry → re-render

### Phase 3 Exit Criteria

- [ ] `tsac dev --platform android` launches a working RN app on device
- [ ] "Hello World" component renders correctly
- [ ] Hot reload works: edit text → see change on device in < 1 second
- [ ] `tsac bench fibonacci` shows 3-5x improvement over Hermes
- [ ] Stack traces show `.tsx` file/line numbers (via source maps)

---

## Phase 4: Native Backend — Release Mode (Weeks 22–30)

> **Goal:** Compile to native ARM64/x86_64 via Cranelift.
> **Milestone:** Same app runs 5-10x faster in release mode vs Hermes, passes benchmark suite.

### Week 22–24: Cranelift Integration

- [ ] Integrate Cranelift code generator into `tsac-codegen-native`
- [ ] IR → Cranelift IR translation:
  - `LoadF64` → `iconst` / `f64const`
  - `AddF64` → `fadd`
  - `GetField` → `load` at known offset
  - `CallDirect` → `call`
  - `Branch` → `brif`
- [ ] Implement calling convention (ARM64 AAPCS64):
  - First 8 integer args in x0-x7
  - First 8 float args in d0-d7
  - Stack for overflow
  - Return in x0/d0

### Week 25–27: GC Integration with Native Code (Budgeted Realistically)

> ⚠️ **This is the hardest task in the project.** Originally estimated at 5 days, now budgeted at 3 weeks.

- [ ] **GC safepoint emission:** Insert safepoints at every allocation + function call
- [ ] **Stack maps:** Record which registers/stack slots hold GC pointers at each safepoint
- [ ] **Root enumeration:** Walk native stack frames using stack maps to find all live GC pointers
- [ ] **Non-moving GC for v1:** Mark-sweep collector (pointers don't move, simpler integration)
  - Moving GC (semi-space) deferred to Phase 7 — avoids pointer forwarding complexity
- [ ] **Write barrier:** Track cross-generation references if using generational GC later
- [ ] **Test extensively:** Allocate millions of objects, trigger GC under various stack depths

### Week 28–29: Binary Output & Platform Integration

- [ ] Build `.so` emitter (ELF format for Android)
- [ ] Build `.o` emitter (Mach-O format for iOS) → statically linked into `App.framework`
- [ ] DWARF debug info generation (native addresses → `.tsx` source lines)
- [ ] x86_64 backend for emulator and macOS dev
- [ ] Android: `dlopen("libapp.so")` → register components
- [ ] iOS: `App.framework` contains compiled TS, linked into app binary

### Week 30: Benchmarks & Validation

- [ ] Benchmark suite — compare vs Hermes:
  ```
  Benchmark             Target     Measured
  ─────────────────────────────────────────
  fibonacci(40)         15-20x     ___x
  array reduce 10k      8-12x     ___x
  struct field access    10-15x    ___x
  JSON → typed struct    5-10x     ___x
  FlatList render 1k     2-4x      ___x
  App cold start         2-3x      ___x
  ```
- [ ] Memory usage comparison (baseline RSS)
- [ ] Binary size comparison (libtsruntime + libapp vs libhermes + bundle.hbc)

### Phase 4 Exit Criteria

- [ ] `tsac build --release --platform android` produces working `.so`
- [ ] Same app runs correctly in both debug (bytecode) and release (native) mode
- [ ] Benchmark suite passes with ≥ 5x improvement on compute benchmarks
- [ ] GC handles 100k+ object allocations without crash or leak
- [ ] iOS build passes code signing and runs on real device

---

## Phase 5: Reanimated & Animation Engine (Weeks 31–35)

> **Goal:** Compile Reanimated worklets to native ARM64. This is the **killer demo**.
> **Milestone:** Complex shared element transition at 120fps where Hermes drops frames.

### Week 31–32: Worklet Compiler

- [ ] Detect `'worklet'` directive in function body
- [ ] Compile worklet to standalone native function (no runtime dependencies)
- [ ] `useAnimatedStyle` worklets → native ARM64 functions running on UI thread
- [ ] SharedValue implementation: raw atomic f64 in shared memory (lock-free read/write)

### Week 33–34: Animation Primitives

- [ ] Interpolation: compile `interpolate()` to NEON SIMD (parallel f64 math)
- [ ] Spring animations: native spring solver (direct ARM64)
- [ ] Timing animations: native easing curves
- [ ] Gesture handler integration: typed gesture callbacks compiled to native

### Week 35: Demo & Polish

- [ ] Build killer demo app:
  - Shared element transition (image + text morph between screens)
  - Parallax scroll with 50+ animated elements
  - Gesture-driven card stack with spring physics
- [ ] Record side-by-side: Hermes (dropped frames) vs TS-Aware (butter smooth)
- [ ] Profile: show each frame renders in < 8ms (120fps capable)

### Phase 5 Exit Criteria

- [ ] Worklets compile to pure ARM64 (zero JS on UI thread)
- [ ] Demo app runs at 120fps on modern device (vs 40-50fps on Hermes)
- [ ] Side-by-side video demonstrating the difference

---

## Phase 6: Ecosystem & DX (Weeks 36–44)

> **Goal:** Support real-world apps with npm dependencies and great error messages.
> **Milestone:** Convert an existing medium-sized RN app (30+ screens) and it runs correctly.

### Week 36–37: npm Module Support

- [ ] Node module resolution: `node_modules` traversal, `package.json` exports field
- [ ] CommonJS support: `require()` → static analysis, bundle at compile time
- [ ] ES module support: `import/export` → tree shaking, dead module elimination
- [ ] Handle `.js` files (untyped): compile in "compatibility mode" (Hermes-speed, untyped)

### Week 38–39: Type Coverage & Interop

- [ ] `tsac coverage` command:
  ```
  $ tsac coverage src/
  src/App.tsx           97% typed  ████████████████████░
  src/ProductList.tsx   100% typed █████████████████████
  src/utils.ts          85% typed  █████████████████░░░░
  node_modules/lodash   0% typed   ░░░░░░░░░░░░░░░░░░░░ (compat mode)
  ─────────────────────────────────────────────────────
  Overall: 89% typed code (11% in compatibility mode)
  ```
- [ ] Typed↔untyped boundary optimization: batch boxing/unboxing at module boundaries
- [ ] DefinitelyTyped integration: read `@types/*` for typing popular JS libraries

### Week 40–41: Navigation & Routing

- [ ] React Navigation support: compile-time route registry
  - Statically analyze `createStackNavigator()` / `createBottomTabNavigator()` calls
  - Pre-compile screen components, register at app startup
- [ ] Expo Router support: file-based routing via build-time directory scan
- [ ] Deep linking: string-based URL routing compiled to efficient match table

### Week 42–43: Error Messages & DX

- [ ] Beautiful error messages with source context:
  ```
  error[E0312]: type mismatch
   --> src/App.tsx:42:15
    |
  42 |   const x: string = 42;
    |              ^^^^^^   ^^ expected `string`, found `number`
    |              |
    |              expected due to this annotation
    |
  help: if this is intentional, use `.toString()`:
    |
  42 |   const x: string = (42).toString();
    |                       ~~~~~~~~~~~~~~~
  ```
- [ ] Performance hints: warn when typed code calls into untyped modules
- [ ] Incremental compilation: file-level dependency graph, signature-based invalidation

### Week 44: Build System Integration

- [ ] Gradle plugin: `apply plugin: 'com.tsaware.react-native'`
- [ ] Xcode build phase: run `tsac build` before linking
- [ ] VS Code extension: inline errors, type coverage overlay, build commands

### Phase 6 Exit Criteria

- [ ] Real 30+ screen app compiles and runs correctly
- [ ] npm dependencies handled (typed = fast, untyped = compat mode)
- [ ] `tsac coverage` reports per-file type coverage
- [ ] Error messages are on par with `tsc` quality

---

## Phase 7: Production Hardening (Weeks 45–56)

> **Goal:** Make it production-ready. Ship a real app on App Store and Play Store.
> **Milestone:** Production app live on both stores.

### Weeks 45–48: Stability

- [ ] Fuzz testing: random TS input → compiler should never crash
- [ ] Edge cases: circular references, recursive types, 10k+ line files
- [ ] GC stress testing: rapid allocation/deallocation cycles
- [ ] Upgrade to semi-space (moving) GC if mark-sweep shows pause issues
  - Implement pointer forwarding
  - Implement interior pointer tracking
  - Stack map updates after move
- [ ] Memory profiler: GC-aware, show allocations by TS type, detect leaks

### Weeks 49–52: Production Features

- [ ] Crash reporting: symbolicate native crashes to `.tsx` source lines
- [ ] OTA updates: `.tbc` bundle integrity verification (bytecode mode)
- [ ] Performance regression CI: benchmark on every commit, alert on regression
- [ ] TypeScript version tracking: support TS 5.x features
- [ ] Security audit: GC safety, FFI boundaries, buffer overflows

### Weeks 53–56: Launch

- [ ] Migration guide: step-by-step for existing RN apps
- [ ] Codemod tool: detect incompatible patterns, suggest fixes
- [ ] Documentation: getting started, architecture guide, API reference
- [ ] Example apps: 3 complete apps (CRUD, social feed, animation showcase)
- [ ] Ship production app to App Store + Play Store

### Phase 7 Exit Criteria

- [ ] Zero crashes in 72-hour fuzz test
- [ ] Production app live on both stores
- [ ] Documentation complete and published
- [ ] CI benchmarks green for 2 consecutive weeks

---

## Risk Matrix

| Risk                                    | Probability | Impact   | Mitigation                                                       |
| --------------------------------------- | ----------- | -------- | ---------------------------------------------------------------- |
| React reconciler incompatibility        | Medium      | Critical | Run React unmodified in VM (Phase 3), type-annotate later        |
| GC + native code bugs                   | High        | Critical | Start with non-moving GC, upgrade later                          |
| Type inference too complex              | Medium      | High     | Start with explicit annotations only, add inference in Phase 1.5 |
| Static Hermes ships first               | Medium      | High     | Focus on Reanimated compiler as standalone value                 |
| iOS code signing blocks native mode     | Low         | High     | Use `.o` files + static linking (Flutter's approach)             |
| npm ecosystem incompatibility           | Medium      | High     | Compatibility mode for untyped code                              |
| Performance gains smaller than expected | Low         | Medium   | Honest benchmarks from Phase 0, set realistic expectations       |
| Cranelift missing needed features       | Low         | Medium   | Cranelift is mature; fallback to LLVM if critical gap found      |
| 12-month timeline too aggressive        | High        | Medium   | Pad by 50%, focus on smallest valuable deliverable first         |

---

## Realistic Performance Expectations

### Per-Operation Improvements

| Operation         | Hermes                         | TS-Aware (bytecode)  | TS-Aware (native)    |
| ----------------- | ------------------------------ | -------------------- | -------------------- |
| `a + b` (numbers) | ~15ns (unbox, check, add, box) | ~3ns (typed add)     | ~0.5ns (native fadd) |
| `obj.field`       | ~25ns (hash lookup)            | ~3ns (offset load)   | ~1ns (native load)   |
| `array[i]`        | ~20ns (bounds + type check)    | ~5ns (typed load)    | ~1ns (native load)   |
| Function call     | ~50ns (dynamic dispatch)       | ~10ns (direct call)  | ~2ns (native call)   |
| Object creation   | ~100ns (hash table alloc)      | ~15ns (typed struct) | ~3ns (bump alloc)    |

### End-to-End App Improvements (Realistic)

| Scenario                | Improvement | Notes                               |
| ----------------------- | ----------- | ----------------------------------- |
| App cold start          | 2-3x        | Biggest user-visible win            |
| FlatList 1k items       | 2-4x        | Typed renderItem, contiguous arrays |
| State update cycle      | 3-5x        | Typed hooks, direct mutation        |
| Animation (Reanimated)  | 5-10x       | Native ARM64 on UI thread           |
| Compute-heavy logic     | 10-15x      | Unboxed values, direct arithmetic   |
| Network-heavy screen    | ~1x         | I/O-bound, not JS-bound             |
| **Typical app overall** | **1.5-2x**  | Real perceived improvement          |

---

## Key Architectural Decisions

| Decision           | Choice                            | Rationale                                                         |
| ------------------ | --------------------------------- | ----------------------------------------------------------------- |
| Parser base        | OXC or SWC (evaluate in Phase 0)  | Need battle-tested TS parser, not building from scratch           |
| Code generator     | Cranelift                         | 10x faster compile than LLVM, 80% optimization quality            |
| GC v1              | Mark-sweep (non-moving)           | Simpler native code integration, upgrade to semi-space in Phase 7 |
| GC v2 (Phase 7)    | Semi-space (moving)               | Better throughput once safe integration is proven                 |
| React reconciler   | Unmodified React in VM            | Zero risk, works immediately                                      |
| iOS deployment     | Static linking (App.framework)    | Apple prohibits dlopen for custom code                            |
| Android deployment | dlopen (libapp.so)                | Standard approach, OTA possible                                   |
| Untyped code       | Compatibility mode (Hermes-speed) | Graceful degradation, not a hard wall                             |
| Dev mode           | Bytecode VM + hot reload          | Same pattern as Flutter/Dart JIT                                  |
| Release mode       | Native ARM64/x86_64               | Same pattern as Flutter/Dart AOT                                  |

---

## Success Criteria Per Phase

| Phase | Week | Deliverable                     | "It Works" Test                          |
| ----- | ---- | ------------------------------- | ---------------------------------------- |
| 0     | 3    | Parser chosen, AST printed      | `tsac check app.tsx` shows typed AST     |
| 1     | 7    | Full type annotation resolution | All React patterns parsed correctly      |
| 1.5   | 10   | Type inference engine           | Infers types without annotations         |
| 2     | 15   | Typed IR + optimizations        | IR shows zero type checks for typed code |
| 3     | 21   | **Hello World on device**       | RN app renders on real phone             |
| 4     | 30   | **Native release build**        | 5-10x faster on benchmarks               |
| 5     | 35   | **Reanimated native**           | 120fps animation demo                    |
| 6     | 44   | Ecosystem support               | 30-screen app converted and working      |
| 7     | 56   | **Production ready**            | App live on App Store + Play Store       |

**Total: ~56 weeks (14 months solo, ~8 months with 2 engineers)**

---

_This plan incorporates revised timelines, risk mitigations, a dedicated type inference phase, realistic performance expectations, and solutions for identified architectural gaps (iOS deployment, GC strategy, React reconciler, typed↔untyped interop)._
