# tsac → React Native Engine Roadmap

> **Goal**: Replace Hermes with tsac as React Native's JS engine — keep all RN features, make execution faster by compiling TypeScript directly to native machine code via Cranelift.

## Architecture

**No Metro bundler, no JS bundle** — tsac compiles TypeScript directly:

### Dual-Mode Compilation

```
                                ┌─── 🔧 Dev Mode ────→ .tbc bytecode ──→ JIT at launch
.tsx / .ts ──→ tsac Parser ──→ IR
                                └─── 🚀 Prod Mode ───→ ARM64/x86_64 native code (.dylib)
```

#### 🔧 Development Mode (`.tbc` bytecode + JIT)

```
.tsx → tsac → .tbc (TypeScript bytecode) → JIT at app launch → native code
```

- Fast build times — bytecode compilation is instant
- Hot reload — recompile only changed files
- Source maps + debugger support
- App launches fast, JIT compiles in background

#### 🚀 Production Mode (AOT native code)

```
.tsx → tsac → ARM64 machine code (.dylib) — compiled once at build time
```

- **Zero startup delay** — code is already native
- Maximum execution speed — fully optimized
- Smaller app binary — no JIT compiler needed
- This is what ships to the App Store

### Full Pipeline

```
React Native App (.tsx / .ts files)
        ↓ tsac (at build time or app launch)
    ┌──────────────────────────────────────┐
    │  tsac Engine (replaces Hermes)       │
    │                                      │
    │  Dev:  .tsx → IR → .tbc → JIT       │
    │  Prod: .tsx → IR → Cranelift → ARM64 │
    └──────────────────────────────────────┘
        ↓ JSI (C++ interface)
    React Native Core (Fabric, TurboModules)
        ↓
    Native UI (UIKit / Android Views)
```

> **Key difference from Hermes**: Hermes needs Metro to bundle `.tsx` → `.js` → Hermes bytecode.
> tsac skips JavaScript entirely: `.tsx` → IR → native code. Type information is preserved and used for optimization.

---

## Why tsac Will Be Faster Than Hermes (at every stage)

### Compilation Pipeline Comparison

| Step       | Hermes (current RN)          | tsac (our approach)                  |
| ---------- | ---------------------------- | ------------------------------------ |
| **Source** | `.tsx`                       | `.tsx`                               |
| **Step 1** | Babel strips types → `.js`   | _(skipped — tsac reads TS directly)_ |
| **Step 2** | Metro bundles → single `.js` | _(skipped — tsac handles modules)_   |
| **Step 3** | Hermes compiles → bytecode   | tsac compiles → IR                   |
| **Step 4** | Hermes interprets bytecode   | **Cranelift → ARM64 native code**    |
| **Types**  | ❌ Thrown away by Babel      | ✅ Preserved for optimization        |

### Execution Speed

| Area               | Hermes                    | tsac                          | Why tsac wins          |
| ------------------ | ------------------------- | ----------------------------- | ---------------------- |
| **Startup**        | Parse bytecode, interpret | Load pre-compiled native code | No interpretation step |
| **Function calls** | Interpreter dispatch      | Direct `call` instruction     | Zero overhead          |
| **Numeric math**   | Boxed values, type checks | Raw CPU `fadd`/`fmul`         | Types known from TS    |
| **Loops**          | Interpreter loop overhead | Native `cmp + jmp`            | 4-5× faster (proven)   |
| **Object access**  | Hash table lookup         | Inline cache / direct offset  | Type-guided layout     |
| **Array methods**  | Interpreted callbacks     | Native function pointers      | No boxing per element  |

### Benchmark Results (Already Proven)

| Benchmark    | tsac native | Node.js (V8) | Bun (JSC) | Hermes\* |
| ------------ | ----------- | ------------ | --------- | -------- |
| **fib(30)**  | **12.4ms**  | 19.6ms       | 16.2ms    | ~85ms    |
| **Loop 10M** | **14.8ms**  | 68.7ms       | 35.3ms    | ~250ms   |

_\*Hermes estimates based on published benchmarks — typically 3-10× slower than V8 since it's interpreter-only._

### The Core Advantage

```
Hermes:   Types stripped → guess at runtime → speculate → deoptimize → guess again
tsac:     Types preserved → compile once correctly → native speed forever
```

TypeScript gives us **type information that Hermes throws away**. tsac uses these types to:

1. Generate specialized native code (e.g., `f64` ops instead of generic value ops)
2. Skip type guards and checks at runtime
3. Inline function calls with known signatures
4. Optimize object layouts based on known shapes

---

## Current Status ✅

- [x] TypeScript parser + type checker
- [x] IR lowering (SSA-form, basic blocks)
- [x] Cranelift JIT backend (compiles to ARM64/x86_64)
- [x] NaN-boxing value representation
- [x] Functions, closures, recursion
- [x] Objects, arrays, strings
- [x] Array methods (push, pop, map, filter, reduce, forEach, etc.)
- [x] Module system (import/export)
- [x] Try/catch/finally
- [x] For/while/for-of loops, switch statements
- [x] Template literals, destructuring
- [x] IR optimizations (constant folding, DCE, LICM, inlining)
- [x] **Faster than Node.js (1.6×) and Bun (1.3×) on fib(30)**

---

## Phase 1: Complete JavaScript Semantics

> Must support everything Hermes supports. Without this, no RN app will run.

### 1.1 — `this` Binding & Prototypes 🟡

**Priority: P0 | Effort: ~1 week**

- [x] `this` keyword in methods (implicit first argument)
- [x] `new` keyword (constructor invocation, object allocation)
- [x] `class` with `extends` (inheritance via class hierarchy dispatch)
- [x] `super` calls (constructor chaining)
- [x] Method overrides (compile-time class-aware dispatch)
- [x] String concat in `+` operator (runtime TAG_STRING check)
- [x] Arrow functions inherit `this` from enclosing scope
- [x] `.bind()`, `.call()`, `.apply()`
- [x] Prototype chain (`instanceof` operator)

### 1.2 — Promises & Async/Await 🟡

**Priority: P0 | Effort: ~2 weeks**

- [x] `Promise.resolve()`, `Promise.reject()`
- [x] `.then()`, `.catch()`, `.finally()`
- [x] Microtask queue (promise resolution ordering)
- [x] `async` functions (return implicit Promise)
- [x] `await` expressions (synchronous promise extraction)
- [ ] `Promise` constructor
- [ ] `Promise.all()`, `Promise.race()`, `Promise.allSettled()`

### 1.3 — Event Loop 🟡

**Priority: P0 | Effort: ~1 week**

- [x] Main run loop (poll events → execute microtasks → execute macrotasks)
- [x] `setTimeout` / `clearTimeout`
- [x] `setInterval` / `clearInterval`
- [ ] `setImmediate` / `queueMicrotask`
- [ ] Integration with native run loop (CFRunLoop on iOS)

### 1.4 — Memory Management (ARC) 🟡

**Priority: P0 | Effort: ~2 weeks**

_Reference counting (like Swift's ARC) — deterministic, no GC pauses, perfect for 60fps mobile UI._

- [x] Add `rc: u32` field to all heap structs (`RcObject`, `RcArray`, `RcString`, `ClosureObj`, `RtPromise`)
- [x] Implement `rt_retain(ptr)` / `rt_release(ptr)` runtime functions
- [x] Free heap objects when refcount reaches 0 (recursive child release)
- [ ] Emit retain/release in IR for value copies, assignments, and scope exits
- [ ] Handle `WeakRef` (non-owning references, no refcount increment)
- [ ] Cycle detector (backup sweep for reference cycles like `a.b = b; b.a = a`)

### 1.5 — Missing Operators & Expressions 🟡

**Priority: P0 | Effort: ~3 days**

- [x] Optional chaining (`a?.b?.c`)
- [x] Nullish coalescing (`a ?? b`)
- [x] Logical AND/OR short-circuit (`&&`, `||`)
- [ ] Spread/rest (`...args`)
- [ ] Computed property names (`{ [key]: value }`)
- [ ] Short-circuit assignment (`??=`, `||=`, `&&=`)
- [ ] `in` operator, `delete` operator

### 1.6 — Iterators & Generators ⬜

**Priority: P1 | Effort: ~1 week**

- [ ] `Symbol.iterator` protocol
- [ ] `function*` generators, `yield`
- [ ] Async generators, `for await...of`

### 1.7 — Error Handling (Full) ⬜

**Priority: P1 | Effort: ~3 days**

- [ ] `Error` objects with `.message`, `.stack`, `.name`
- [ ] Error subclasses (`TypeError`, `ReferenceError`, etc.)
- [ ] Stack traces from Cranelift-compiled code
- [ ] Cross-function throw unwinding

---

## Phase 2: Standard Library

> Built-in objects and methods that every RN app uses.

### 2.1 — Object 🟡

- [x] `Object.keys/values/entries/assign`
- [ ] `Object.freeze/create/defineProperty`

### 2.2 — Array (remaining) 🟡

- [x] `.find/findIndex`, `.some/every`, `.sort`
- [x] `Array.isArray`, `Array.from`, `.flat`, `.splice`, `.at`, `.includes`, `.reverse`, `.toString`, `.indexOf`, `.concat`
- [ ] `.flatMap`

### 2.3 — String (remaining) 🟡

- [x] `.split/replace/trim/startsWith/endsWith/toLowerCase/toUpperCase/substring/charAt`
- [x] `.charCodeAt/repeat/padStart/padEnd/at`
- [x] `String.fromCharCode`
- [ ] `.match`

### 2.4 — JSON ✅

- [x] `JSON.parse()`, `JSON.stringify()`

### 2.5 — Math ✅

- [x] `Math.floor/ceil/round/min/max/pow/random` (Cranelift intrinsics + runtime)
- [x] `Math.abs/sqrt/trunc` (Cranelift intrinsics)

### 2.6 — Number ✅

- [x] `Number.parseInt/parseFloat`
- [x] `Number.isNaN/isFinite`

### 2.7 — Collections ✅

- [x] `Map` (new, get, set, has, delete, size, clear)
- [x] `Set` (new, add, has, delete, size, clear)
- [ ] `WeakMap`, `WeakSet`

### 2.8 — Date ✅

- [x] `Date.now()`
- [x] `new Date()`, `new Date(ms)`
- [x] `getTime`, `getFullYear`, `getMonth`, `getDate`, `getHours`, `getMinutes`, `getSeconds`
- [x] `toISOString()`

### 2.9 — RegExp 🟡

- [x] `new RegExp()`, `.test()`, `.exec()`
- [ ] Regex literals, String regex methods (`.match`)

### 2.10 — TypedArrays ⬜

`ArrayBuffer`, `Uint8Array`, `Float64Array`, etc.

---

## Phase 3: JSI Implementation

> The C++ interface that connects tsac to React Native's native layer.

### 3.1 — JSI Runtime 🟡

Implement `facebook::jsi::Runtime` (~50 virtual methods) backed by tsac

- [x] `TsacRuntime` C++ shim (all virtual methods scaffolded)
- [x] Rust FFI bridge (handle table, NaN-boxing, eval pipeline)
- [x] Compiles to `libtsac_jsi.a` static library
- [x] Full `jsi::Value` ↔ handle conversion
- [x] Host function registry

### 3.2 — JSI Value Conversions ✅

`jsi::Value` ↔ tsac NaN-boxed `u64` — `handleToValue` / `valueToHandle` in C++

### 3.3 — Host Functions & Objects ✅

- [x] `createFunctionFromHostFunction` + `call` (host function registry)
- [x] Host objects with property access (`createObject(HostObject)`, `get`/`set` dispatch)

### 3.4 — TurboModules Support ⬜

CodeGen'd TurboModule specs, sync/async native calls

---

## Phase 4: React Native Integration

- [x] Build tsac as `.a` static library (130MB, includes Cranelift)
- [x] CocoaPods podspec (`tsac-jsi.podspec`) with cargo cross-compile script
- [x] `TsacRuntimeFactory.h/.mm` for AppDelegate integration
- [ ] `react-native-tsac` npm package
- [ ] Replace Hermes in RN build pipeline
- [ ] Source map + debugging support
- [ ] Test with real RN apps + popular libraries

---

## Phase 5: Production Readiness

- [ ] Fuzzing + security testing
- [ ] Debugger (Chrome DevTools protocol)
- [ ] Profiler (CPU, memory)
- [ ] Hot reload / Fast Refresh
- [ ] Android NDK (ARM64, ARMv7)
- [ ] Documentation

---

## Timeline

| Phase                   | Duration        | Milestone                      |
| ----------------------- | --------------- | ------------------------------ |
| Phase 1: JS Semantics   | 6-8 weeks       | Can run complex TS programs    |
| Phase 2: Std Library    | 4-6 weeks       | Full ECMAScript built-ins      |
| Phase 3: JSI            | 3-4 weeks       | Can plug into React Native     |
| Phase 4: RN Integration | 4-6 weeks       | Hello World RN app on tsac     |
| Phase 5: Production     | 4-8 weeks       | Production-ready engine        |
| **Total**               | **~5-7 months** | **Drop-in Hermes replacement** |
