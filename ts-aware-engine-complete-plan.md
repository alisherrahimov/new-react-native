# TS-Aware React Native Engine

## Complete Architecture, Plan & Roadmap

---

## 1. The Core Problem

Today's React Native pipeline throws away all TypeScript type information before execution:

```
CURRENT (Hermes):
.tsx → strip types → .js → Hermes bytecode → interpreter → slow

PROPOSED (TS-Aware):
.tsx → keep types → Typed IR → optimize → native binary → fast
```

Every RN developer already writes types. Today, 100% of that information is thrown away before execution. This engine uses it all to generate faster code.

---

## 2. How It Works — 5 Stage Pipeline

### Stage 1: Source Layer

Developer writes standard TypeScript + JSX. Types are treated as optimization hints, not throwaway metadata.

```typescript
interface Props {
  items: Product[];              // → contiguous typed array
  onSelect: (id: number) => void; // → direct function call
}

const [count, setCount] = useState<number>(0);
// count is KNOWN to be number → unboxed i64, not a boxed JS value
```

### Stage 2: TS-Aware Parser (Rust)

Unlike Babel/tsc that strips types, this parser builds a Typed AST where every node knows its type. Built on top of OXC or SWC for speed.

```
AST Node for: const x: number = 5
{
  kind: "VarDecl",
  name: "x",
  type: { kind: "Primitive", value: "number" },
  init: { kind: "NumLit", value: 5 },
  // Compiler knows: x is ALWAYS number
  // → emit: i64 on stack, no boxing
}
```

Key responsibilities:
- Tokenize TypeScript + JSX
- Parse into Typed AST (types NOT stripped)
- Resolve type annotations (interfaces, generics, unions)
- JSX transform to typed createElement calls
- Module resolution (Node algorithm)

### Stage 3: Typed IR Generation & Optimization

Lowers Typed AST into optimized intermediate representation. This is where the magic happens.

Type-Directed Lowering:
- `number` → f64 (8 bytes)
- `string` → StringRef (pointer)
- `boolean` → i8 (1 byte)
- `interfaces` → struct layouts with byte offsets
- `generics` → monomorphized (specialized per concrete type)

Optimizations only possible because of types:
- Escape analysis: stack-allocate objects that don't escape function scope
- Devirtualization: known types → direct function calls, skip vtable
- Inline small functions: callbacks in .map/.filter → inlined into loop body
- Constant folding: StyleSheet.create() → pre-computed IDs
- Dead code elimination: __DEV__ checks, Platform.OS branches
- useMemo/useCallback elimination: when deps are provably stable

```
// TypeScript:  items.map(i => i.price * qty)

// Hermes today (untyped):
  LOAD items (boxed), CHECK type, UNBOX each,
  CALL map (dynamic), BOX callback, ...

// Type-aware IR:
  load_typed_array<Product> %items
  iterate_contiguous %items → %elem
  mul_f64 %elem.price, %qty         ← direct math
  store_f64 %result                  ← no boxing
```

### Stage 4: Code Generation

Two backends from the same IR:

**Debug mode → Typed Bytecode (.tbc)**
- Fast to compile (~50ms per file)
- Supports hot reload
- ~3-5x faster than Hermes

**Release mode → Native machine code (.so/.dylib)**
- ARM64/x86_64 via Cranelift
- 10-20x faster than Hermes
- Outputs standard shared library format

### Stage 5: Lightweight Runtime (Rust)

Minimal runtime (~400KB) handles things CPUs can't do alone:
- Typed Garbage Collector: knows exact object layouts, no scanning
- Bridge-less native calls: typed FFI, no serialization
- React reconciler: typed diffing, faster tree comparison
- Async/event loop: Promise scheduling, setTimeout
- String runtime: UTF-16 handling, concatenation, interning

---

## 3. Binary Format Options

### Option A: Typed Bytecode (.tbc) — Debug/Development

Same idea as Hermes .hbc but with a type table baked in. The VM is simpler and faster because it skips runtime type checks.

```
.tbc file structure:
┌─────────────────────────────────────────┐
│  Magic: 54 42 43 00  ("TBC\0")         │
│  Version: 1                              │
│                                          │
│  Type Table:                             │
│    Type 0: i64 (number)                  │
│    Type 1: Struct { name: str,           │
│                     price: f64 }         │
│    Type 2: Array<Type1>                  │
│    Type 3: (id: i64) => void             │
│                                          │
│  Function Table:                         │
│    fn ProductList(                        │
│      params: [Type2, Type3]    ← TYPED   │
│      return: Type_JSXElement              │
│    )                                     │
│                                          │
│  Bytecode:                               │
│    load_i64     r0, 0          ← typed!  │
│    load_struct  r1, Type1                │
│    get_field_f64 r2, r1, #price          │
│    ↑ direct offset, no hash lookup       │
│    mul_f64      r3, r2, r0               │
│    ↑ no type check needed                │
└─────────────────────────────────────────┘
```

How native side loads it:

```cpp
// Same pattern as Hermes, but lighter VM
auto vm = tsaware::createRuntime();
auto buffer = readFileToBuffer("index.bundle.tbc");
vm->loadTypedBundle(buffer);
vm->execute();
```

App structure:

```
YourApp.apk (Android)
├── lib/arm64-v8a/
│   ├── libtsruntime.so     ← Typed VM (~800KB, vs 3MB Hermes)
│   ├── libjsi.so           ← same JSI interface (compatible!)
│   └── libreactnativejni.so
├── assets/
│   └── index.android.bundle.tbc  ← typed bytecode
```

### Option B: Shared Library (.so/.dylib) — Release/Production

TypeScript compiles to actual native machine code. The app loads it with dlopen() just like any native library. No VM at all.

```
libapp.so contents (ELF shared library):
┌─────────────────────────────────────────────┐
│ ELF Header (standard Linux shared library)  │
│                                              │
│ .text section (executable code):             │
│   ProductList:                               │
│     stp   x29, x30, [sp, #-16]!  // prolog │
│     ldr   x0, [x1, #items_off]   // items  │
│     fmov  d0, xzr                 // sum=0  │
│   .loop:                                     │
│     ldr   d1, [x0, #8]     // .price (f64) │
│     fadd  d0, d0, d1       // sum += price  │
│     add   x0, x0, #24      // next Product  │
│     cbnz  x2, .loop                         │
│     ret                                      │
│                                              │
│ .rodata: String constants, JSX templates     │
│ .data: Module state, component registrations │
│                                              │
│ Symbol table:                                │
│   ProductList    → 0x1000                    │
│   HomeScreen     → 0x2000                    │
│   App            → 0x3000                    │
│   __register_components → 0x4000             │
└─────────────────────────────────────────────┘
```

How native side loads it:

```cpp
// Android
void loadApp() {
  void* lib = dlopen("libapp.so", RTLD_NOW);
  auto registerFn = (RegisterFn)dlsym(lib, "__register_components");
  registerFn(reactNativeRuntime);
  // Your TS components are now native functions.
  // When React calls <ProductList>, it's a direct CPU function call.
}
```

App structure:

```
YourApp.apk (Android)
├── lib/arm64-v8a/
│   ├── libapp.so              ← YOUR compiled TS (~500KB-2MB)
│   ├── libtsruntime.so        ← minimal GC + React glue (~400KB)
│   ├── libjsi.so              ← JSI (kept for compatibility)
│   └── libreactnativejni.so
├── (NO assets/index.bundle!)  ← no bytecode needed!

Size comparison:
  Hermes approach:  libhermes.so (3MB) + bundle.hbc (1.5MB) = 4.5MB
  Native approach:  libapp.so (1MB) + libtsruntime.so (0.4MB) = 1.4MB
```

### Recommended Strategy

```
Debug build:   Option A  (typed bytecode + mini VM)
                → hot reload, fast builds, full debugging

Release build: Option B  (.so on Android, .dylib in .framework on iOS)
                → native speed, OTA possible via dlopen
```

This is the same pattern Flutter and Dart use — JIT/bytecode in development, AOT native in release.

### Why Not Option C (Embedded in Binary)?

- Only ~2ms faster than Option B (one dlopen call)
- Build times explode (entire app relinks on every change)
- No OTA updates possible
- iOS code signing complications
- Not worth the trade-offs

---

## 4. Performance Comparison

| Metric | Hermes (Today) | TS-Aware Engine | Why |
|--------|---------------|-----------------|-----|
| App Startup | ~800ms | ~200ms | No bytecode interpretation, precompiled native |
| FlatList 10k items | Jank at scroll | Smooth 60fps | Typed arrays → contiguous memory, no boxing |
| State Update | ~4ms per update | ~0.5ms | No type checking at runtime, direct mutation |
| Bridge Calls | Serialization overhead | Zero-copy | Known struct layouts, direct memory access |
| Memory Usage | ~45MB baseline | ~15MB | No interpreter, no type metadata at runtime |
| Animation Worklets | UI thread JS | Pure native code | Worklets compile to ARM directly |
| Nitro Method Call | ~5-10μs (JSI dispatch) | ~0.01μs (function pointer) | 500x faster per call |

### Why Faster — Detailed Example

```
// Your TypeScript:
const total = items.reduce((sum, p) => sum + p.price, 0);

// HERMES BYTECODE (untyped) — 11 instructions:
  GetById       r0, items, "reduce"     // hash lookup
  CreateClosure r1, <closure>           // allocate closure
  LoadConstZero r2                      // boxed zero
  Call3         r0, r0, items, r1, r2   // dynamic call
  // Inside closure, PER ITERATION:
  GetById       r3, p, "price"          // hash lookup again!
  TypeOf        r4, r3                  // is it number??
  JmpIfNot      r4, :slow_path         // maybe not!
  ToNumber      r5, r3                  // unbox
  Add           r6, sum, r5            // finally, add
  Box           r7, r6                  // re-box for return

// TYPED BYTECODE (.tbc) — 4 instructions:
  load_typed_array  r0, items, Type=Product
  init_f64          r1, 0.0
  // Loop (compiler knows Product.price is at offset 8):
  get_field_f64     r2, r0[i], #8       // direct memory read
  add_f64           r1, r1, r2          // direct add, no check
```

---

## 5. Feature Compatibility Matrix

### Works Perfectly (✓)

**React Core:**
- Functional components → compile to native functions
- JSX/TSX → typed createElement at compile time
- useState / useReducer → typed state slots
- useEffect / useLayoutEffect → effect scheduling in runtime
- useRef → typed pointers, direct memory read
- useContext → typed context, faster value propagation
- forwardRef → resolved at compile time, wrapper eliminated
- Error boundaries → native exception handling

**React Native UI:**
- View / Text / Image / ScrollView → already native, called faster via typed JSI
- Pressable / TouchableOpacity → typed event callbacks
- TextInput → typed onChange handlers
- Modal / StatusBar / KeyboardAvoidingView → thin native wrappers
- Animated (old API) → native driver works as before

**Navigation:**
- Deep linking → string-based URL routing works

**Animation:**
- Gesture Handler → native recognition, typed callbacks
- Moti / Motion → built on Reanimated, same benefits
- LayoutAnimation → native UIKit/Android animations
- Lottie → native library, independent of JS

**Data & State:**
- Zustand / Jotai / Redux → objects and functions, typed store access
- TanStack Query → typed fetch + cache
- AsyncStorage / MMKV → native modules via JSI
- SQLite → native module, typed query results

**Native Modules:**
- Fabric (New Architecture) → typed JSI calls
- Native views (MapView, Camera, Video, etc.) → all native already
- Expo views → native
- Platform APIs (fetch, WebSocket, etc.) → FFI to native networking

### Even Better Than Today (★)

- **useMemo / useCallback** → compiler can eliminate entirely when deps are provably stable
- **React.memo** → generates optimal shallow comparison for known prop types
- **FlatList / SectionList** → typed arrays → contiguous memory, pre-compiled renderItem
- **StyleSheet** → pre-computed at compile time, zero runtime cost
- **Reanimated worklets** → compile to pure ARM64, no JS on UI thread
- **TurboModules** → typed bridge, zero serialization overhead
- **Nitro Modules** → TS struct === C++ struct in memory, zero conversion

### Needs Workaround (⚡)

- **React Navigation** → needs compile-time route registry for dynamic configs
- **Expo Router** → file-based routing works via build-time scan
- **React.lazy()** → dev: bytecode fallback. release: all pre-compiled, sync lookup
- **Class components** → vtable-based structs, less optimizable than functional
- **Hot reload** → dev mode uses bytecode VM
- **Chrome DevTools** → dev: full support via VM. release: native debugger + source maps
- **React DevTools** → works via reconciler protocol
- **CodePush / EAS Update** → bytecode mode supports OTA. native mode needs app store
- **Expo compatibility** → needs adaptation to load .tbc instead of .hbc
- **Untyped JS libraries** → compile in "dynamic mode" (Hermes-speed), add types for speed
- **Dynamic import()** → pre-analyzed at build time, all targets pre-compiled
- **Record<string, unknown>** → falls back to hash table
- **Union types** → tagged unions with runtime switch
- **JSON.parse()** → returns 'any' (slow). Use typed parsing for 10x speed
- **typeof / instanceof** → typed values resolve at compile time, 'any' uses type tags
- **Symbol / WeakRef** → Symbols → unique IDs, WeakRef → GC support

### Breaks (✗)

- **eval() / new Function()** → no JS parser at runtime (Hermes blocks eval too)
- **Proxy objects** → requires intercepting every property access at runtime
- **__proto__ / prototype chain** → no prototype chain, classes use static vtables
- **arguments object** → use rest params (...args) instead
- **with statement** → already deprecated, Hermes doesn't support it either
- **Metro Bundler** → replaced entirely by the TS compiler
- **Hermes Debugger** → replaced by native debugger or bytecode debugger
- **Libraries using eval/Proxy** → very rare in RN ecosystem (some old mocks, Immer)

### Summary

```
Feature Category          Compiles?    % of typical RN code
────────────────────────  ──────────   ────────────────────
Typed primitives          ✓ Yes        30%
Interfaces/types          ✓ Yes        25%
Typed functions           ✓ Yes        20%
Generics (basic)          ✓ Yes        8%
Async/await               ✓ Yes        7%
Unions (simple)           ✓ Yes        5%
Classes                   ✓ Yes        3%
─── Above: 98% of your code ───────────────────────────
Record<string, any>       ⚡ Slow       1%
Complex conditional types ⚡ Partial    0.5%
any / unknown             ⚡ Slow       0.5%
eval / Proxy / __proto__  ✗ No         ~0%
```

**The rule for developers: avoid `any`. If your code passes `tsc --strict --noImplicitAny`, it will compile to native.**

---

## 6. What Rust Handles — 8 Crates

### Runs on Your Laptop (Build Time) — 6 Crates

#### tsac-parser (~8,000 lines)

Reads .tsx files and produces a Typed AST. Entry point for every file.

Responsibilities:
- Tokenize TypeScript + JSX
- Parse into AST with type preservation (uses OXC/SWC as base)
- Parse JSX elements into typed CreateElement nodes
- Parse all type annotations (interfaces, generics, unions, intersections)
- Module resolution following Node algorithm

```rust
pub struct Parser {
    lexer: Lexer,
    source: SourceFile,
}

impl Parser {
    pub fn parse_file(path: &Path) -> Result<TypedModule> {
        let source = std::fs::read_to_string(path)?;
        let lexer = Lexer::new(&source);
        let mut parser = Parser { lexer, source };
        let module = parser.parse_module()?;
        Ok(module)
    }

    fn parse_function(&mut self) -> Result<TypedFunction> {
        let name = self.parse_identifier()?;
        let params = self.parse_typed_params()?;     // ← keeps types!
        let return_type = self.parse_type_annotation()?;  // ← keeps this!
        let body = self.parse_block()?;

        Ok(TypedFunction { name, params, return_type, body })
    }
}
```

#### tsac-types (~12,000 lines)

The brain of the compiler. Resolves all types, calculates memory layouts, monomorphizes generics.

Responsibilities:
- Resolve primitives: number→f64, string→StringRef, boolean→i8
- Calculate struct layouts: interface fields → byte offsets (like C structs)
- Monomorphize generics: Array<number> and Array<Product> → separate types
- Resolve unions: string | number → tagged union { tag: u8, data: [8 bytes] }
- Resolve function signatures: param types → calling convention (which ARM registers)
- Closure analysis: detect captured variables, build closure structs
- Type compatibility checking and error reporting

```rust
pub struct StructLayout {
    pub fields: Vec<FieldLayout>,
    pub total_size: usize,
    pub alignment: usize,
}

pub struct FieldLayout {
    pub name: String,
    pub offset: usize,      // byte offset in struct
    pub field_type: TypeId,  // resolved concrete type
}

// Product { name: string, price: number } becomes:
// StructLayout {
//   fields: [
//     { name: "name",  offset: 0, type: StringRef },  // 8 bytes
//     { name: "price", offset: 8, type: F64 },         // 8 bytes
//   ],
//   total_size: 16,
//   alignment: 8,
// }
```

#### tsac-ir (~15,000 lines)

Lowers Typed AST into flat, typed Intermediate Representation. Runs optimization passes.

Responsibilities:
- Lower expressions to typed IR (property access → load at known offset)
- Lower control flow (if/else → Branch, for → Loop, try/catch → ExceptionTable)
- Lower async/await to state machines (same approach as Rust's async)
- Escape analysis optimization (stack-allocate non-escaping objects)
- Inline small functions (callbacks in .map/.filter → inline into loop body)
- Constant folding (2+3→5, Platform.OS checks → resolved)
- Dead code elimination (unused imports, __DEV__ blocks)
- useMemo/useCallback elimination

```rust
pub enum IRInstruction {
    // Typed loads (no boxing!)
    LoadI64(Reg, i64),
    LoadF64(Reg, f64),
    LoadString(Reg, StringId),

    // Struct operations (known offsets!)
    AllocStruct(Reg, TypeId),
    GetFieldF64(Reg, /*obj*/Reg, /*offset*/u32),
    SetFieldF64(/*obj*/Reg, /*offset*/u32, /*val*/Reg),

    // Typed array operations
    ArrayNew(Reg, TypeId, /*len*/Reg),
    ArrayGetTyped(Reg, /*arr*/Reg, /*idx*/Reg, TypeId),

    // Typed arithmetic (no type checks!)
    AddF64(Reg, Reg, Reg),
    MulF64(Reg, Reg, Reg),

    // Direct function calls (no dynamic dispatch!)
    CallDirect(Reg, FunctionId, Vec<Reg>),
    CallVirtual(Reg, /*obj*/Reg, /*vtable_idx*/u32, Vec<Reg>),

    // Control flow
    Branch(Reg, BlockId, BlockId),
    Jump(BlockId),
    Return(Reg),
}
```

#### tsac-codegen-bytecode (~5,000 lines)

Serializes typed IR into binary .tbc file. Used for debug builds.

Responsibilities:
- Emit type table (all struct layouts, sizes, offsets in binary)
- Emit function table (typed signatures, bytecode offsets)
- Emit typed bytecodes (compact binary opcodes, each implies operand types)
- Emit string pool (deduplicated UTF-8)
- Write final .tbc binary file

#### tsac-codegen-native (~10,000 lines)

Compiles typed IR to real ARM64/x86_64 machine code via Cranelift. Used for release builds.

Responsibilities:
- IR → Cranelift IR translation (typed ops map cleanly)
- Calling convention setup (ARM64 AAPCS64 for native interop)
- GC safepoint emission (stack maps at allocation + call sites)
- Generate machine code via Cranelift
- Emit .so (ELF for Android) or .dylib (Mach-O for iOS)
- DWARF debug info (ARM64 addresses → .tsx source lines)

```rust
use cranelift::prelude::*;

impl NativeCompiler {
    pub fn compile_function(&mut self, ir: &[IRInstruction]) -> Result<()> {
        let mut builder = FunctionBuilder::new(&mut self.ctx.func, ...);

        for instr in ir {
            match instr {
                IRInstruction::AddF64(dst, a, b) => {
                    let result = builder.ins().fadd(va, vb);
                    self.set_value(*dst, result);
                }
                IRInstruction::GetFieldF64(dst, obj, offset) => {
                    // Direct memory load at known offset!
                    let val = builder.ins().load(
                        types::F64, MemFlags::trusted(), ptr, *offset as i32
                    );
                    self.set_value(*dst, val);
                }
                // ...
            }
        }
        Ok(())
    }
}
```

#### tsac-cli (~2,000 lines)

Command-line interface. Replaces Metro bundler.

Commands:
- `tsac dev --platform android` → watch + hot reload
- `tsac build --release --platform ios` → production native build
- `tsac check` → type check only
- `tsac bench` → benchmark vs Hermes

Responsibilities:
- File watcher (changed .tsx → incremental recompile → push to device)
- Incremental compilation (only recompile changed files + dependents)
- Dev server (WebSocket for hot reload)
- Build orchestration (route to bytecode or native backend)

### Runs on User's Phone (Runtime) — 2 Crates

#### tsac-runtime (~6,000 lines)

The only Rust that ships on the device in production. Handles things CPUs can't do alone.

Contains:
1. **Garbage Collector** (~1,500 lines): Typed/precise GC. Knows exact object layouts from type table → walks only typed references, no scanning. Semi-space collector.
2. **Memory Allocator**: Bump allocator (~3ns per allocation). GC compacts when half-space fills.
3. **String Runtime** (~500 lines): String interning, concatenation, UTF-16 encoding.
4. **Async Runtime / Event Loop** (~300 lines): Microtasks (Promise), macrotasks (setTimeout), I/O callbacks.
5. **JSI Bridge Layer**: Implements facebook::jsi::Runtime C++ interface. Makes it a drop-in Hermes replacement. React Native doesn't know the difference.
6. **React Hooks Runtime**: useState, useEffect, useRef storage. Component tree, re-render scheduling.
7. **Platform API Bindings**: fetch → OkHttp/NSURLSession, setTimeout → platform timer, console.log → platform logger.
8. **Dynamic Fallback** (~300 lines): For 'any' typed code. Minimal interpreter for dynamic dispatch. Ideally used 0%.

```rust
pub struct TypedGC {
    from_space: Vec<u8>,
    to_space: Vec<u8>,
    bump_ptr: *mut u8,
    type_table: &'static [TypeLayout],
}

impl TypedGC {
    pub fn alloc(&mut self, type_id: TypeId) -> *mut u8 {
        let layout = &self.type_table[type_id.0];
        let ptr = self.bump_ptr;
        self.bump_ptr = unsafe { self.bump_ptr.add(layout.total_size) };
        if self.bump_ptr >= self.from_space_end() {
            self.collect();
        }
        ptr
    }
}
```

#### tsac-vm (~3,000 lines)

Lightweight bytecode interpreter. Dev mode ONLY — not included in production builds.

Responsibilities:
- Load .tbc file (parse type table, function table, string pool)
- Execute typed bytecodes (register-based, no runtime type checks)
- Hot reload support (receive new .tbc module → swap function table entry)

```rust
impl TypedVM {
    pub fn execute(&mut self, fn_id: FunctionId) -> TypedValue {
        loop {
            let opcode = self.bytecode[pc];
            match opcode {
                0x20 => {  // ADD_F64
                    // No type check! We KNOW these are f64
                    let va = self.registers[a].as_f64();
                    let vb = self.registers[b].as_f64();
                    self.registers[dst] = TypedValue::F64(va + vb);
                }
                0x40 => {  // GET_FIELD_F64
                    // Direct memory read at known offset!
                    let ptr = self.registers[obj].as_ptr();
                    let val = unsafe { *(ptr.add(offset) as *const f64) };
                    self.registers[dst] = TypedValue::F64(val);
                }
                // ~50 total opcodes (Hermes has ~250)
            }
        }
    }
}
```

### Crate Summary

| Crate | Lines | Runs Where | Purpose |
|-------|-------|-----------|---------|
| tsac-parser | ~8k | Your laptop | Parse .tsx → Typed AST |
| tsac-types | ~12k | Your laptop | Resolve types → memory layouts |
| tsac-ir | ~15k | Your laptop | Lower AST → typed IR + optimize |
| tsac-codegen-bytecode | ~5k | Your laptop | IR → .tbc bytecode (debug) |
| tsac-codegen-native | ~10k | Your laptop | IR → ARM64/x86 via Cranelift (release) |
| tsac-cli | ~2k | Your laptop | CLI, file watcher, dev server |
| tsac-runtime | ~6k | User's phone | GC, strings, async, React hooks, JSI bridge |
| tsac-vm | ~3k | User's phone (dev only) | Bytecode interpreter for hot reload |
| **TOTAL** | **~61k** | | |

---

## 7. How Networking & Native Modules Work

### fetch / axios / React Query

These all call the platform's native networking layer. The compiler doesn't change how they work — it makes the TypeScript wrapper code faster.

```
TODAY (Hermes):
  JS fetch() → serialize → JSI Bridge → OkHttp/NSURLSession → Network

TS-AWARE:
  Compiled fetch() → direct FFI call → OkHttp/NSURLSession → Network
  (no serialization, no bridge overhead)
```

All networking libraries work: fetch, axios, React Query, SWR, tRPC, Apollo, WebSocket, XMLHttpRequest, EventSource.

Bonus: JSON parsing with types is 5-10x faster. Instead of building generic JS objects, the compiler generates a typed JSON parser that writes directly into known struct layouts.

### Native Views

Every native view works because they're already native code:

```
<MapView>     → MapKit / Google Maps SDK
<Camera>      → AVCaptureSession / Camera2
<Video>       → AVPlayer / ExoPlayer
<WebView>     → WKWebView / android.webkit.WebView
```

The compiler only makes the TypeScript code that TALKS to them faster.

### Nitro Modules

Nitro already generates typed C++ interfaces from TypeScript specs. The TS compiler makes this zero-overhead:

```
TODAY (5 hops):
  TS types → JS runtime object → JSI bridge → Nitro C++ wrapper → C++ struct → Native

TS COMPILED (1 hop):
  TS types → Native struct → Native
  (same memory layout as C++, no conversion needed)
```

Method calls go from ~5-10μs (string lookup + boxing) to ~0.01μs (direct function pointer).

---

## 8. Hot Reload in Release Mode

The architecture uses a hybrid approach:

```
Debug build:   Option A (typed bytecode + mini VM)  → hot reload works
Release build: Option B (.so/.dylib native code)    → max performance, no hot reload
```

This is exactly what Flutter does — JIT VM for development, AOT native for release. Same code, two execution modes.

For debug hot reload specifically:
1. You edit ProductList.tsx
2. Compiler recompiles just that file (~50ms)
3. New .tbc pushed to device over WebSocket
4. VM swaps function table entry
5. Re-render. Done.

The compiler frontend (parser, type resolver, IR) is shared between both backends. Only the last step differs (bytecode emit vs native codegen).

---

## 9. Implementation Roadmap

### Phase 0: Foundation & Research (Weeks 1–3)

**Goal:** Set up Rust project, study existing tools, define TS subset for v0.1.
**Milestone:** Parse a .tsx file and print its Typed AST.

Tasks:
1. Set up Rust cargo workspace with all 8 crates (2 days)
2. Study OXC parser internals — fastest TS parser in Rust (3 days)
3. Study Hermes bytecode format — understand .hbc structure (2 days)
4. Define TypeScript subset for v0.1: number, string, boolean, typed arrays, interfaces, functions, basic generics. Exclude: any, unknown, conditional types, mapped types, decorators (2 days)
5. Design .tbc file format specification (3 days)
6. Build CLI skeleton: `tsac compile app.tsx` → prints AST (2 days)

### Phase 1: Typed Parser & AST (Weeks 4–7)

**Goal:** Parse TypeScript + JSX and produce a Typed AST where every node carries its resolved type.
**Milestone:** Parse a real React component, resolve all types, print typed AST.

Tasks:
1. Integrate OXC parser — wrap in TypedAST nodes with resolved_type field (3 days)
2. Type resolver — primitives: number→f64, string→StringRef, boolean→i8 (4 days)
3. Type resolver — interfaces & objects: calculate byte offsets, handle optional fields (5 days)
4. Type resolver — functions: param types, return type, closure capture analysis (4 days)
5. Type resolver — generics: monomorphize Array<number> vs Array<Product> (5 days)
6. JSX transform: typed createElement with known prop types (3 days)
7. Basic type checker: assignment compatibility, function call arg types (4 days)

### Phase 2: Typed IR & Optimization (Weeks 8–12)

**Goal:** Lower Typed AST into typed IR. Apply type-aware optimizations.
**Milestone:** Compile a typed function to IR and show it eliminates all type checks.

Tasks:
1. Design IR instruction set — typed register machine (4 days)
2. AST → IR lowering — expressions (5 days)
3. AST → IR lowering — control flow (4 days)
4. AST → IR lowering — closures (5 days)
5. Optimization: constant folding (2 days)
6. Optimization: dead code elimination (2 days)
7. Optimization: escape analysis (4 days)
8. Optimization: inline small functions (3 days)
9. Optimization: useMemo/useCallback elimination (3 days)

### Phase 3: Bytecode Backend — Debug Mode (Weeks 13–17)

**Goal:** Emit typed bytecode (.tbc) and build minimal VM. Working end-to-end compiler with hot reload.
**Milestone:** Compile and run a React Native "Hello World" on a real device.

Tasks:
1. Build .tbc bytecode emitter (5 days)
2. Build typed bytecode VM in Rust (~3000 lines) (8 days)
3. Implement GC in VM — typed precise collector (5 days)
4. JSI bridge implementation — drop-in Hermes replacement (5 days)
5. React reconciler integration (5 days)
6. Hot reload server — file watcher → recompile → push to device (3 days)
7. Android integration — libtsruntime.so, Gradle build script (4 days)
8. iOS integration — TSRuntime.framework, Xcode build phase (4 days)

### Phase 4: Native Backend — Release Mode (Weeks 18–25)

**Goal:** Add native code generation via Cranelift. Production builds compile to ARM64/x86_64.
**Milestone:** Same app runs 10x faster in release mode vs Hermes, passes benchmark suite.

Tasks:
1. Integrate Cranelift code generator (5 days)
2. IR → Cranelift IR translation (8 days)
3. Implement calling convention — ARM64 AAPCS64 (4 days)
4. GC integration with native code — safepoints + stack maps (5 days)
5. Build .so/.dylib emitter — ELF and Mach-O format (4 days)
6. JSI native bridge — direct function pointer calls (5 days)
7. x86_64 backend for emulator/macOS (3 days)
8. Benchmark suite — compare vs Hermes (4 days)
9. Debug info & source maps — DWARF for lldb/Xcode (4 days)

### Phase 5: Reanimated & Animation Engine (Weeks 26–30)

**Goal:** Compile Reanimated worklets to pure native code. Butter-smooth 120fps animations.
**Milestone:** Complex shared element transition at 120fps on 60Hz device.

This is the killer demo — the most visible performance win.

Tasks:
1. Worklet compiler — detect 'worklet' directive, compile to standalone native (5 days)
2. SharedValue native implementation — raw atomic f64 in shared memory (4 days)
3. useAnimatedStyle compilation — animated style functions to native ARM64 (5 days)
4. Interpolation SIMD optimization — NEON instructions for parallel interpolation (4 days)
5. Gesture handler integration — typed native callbacks (3 days)
6. Layout animation compiler — pre-compiled native animation curves (4 days)

### Phase 6: Ecosystem & DX (Weeks 31–38)

**Goal:** Support npm ecosystem, build tooling, error messages, developer experience.
**Milestone:** Convert an existing medium-sized RN app (50+ screens) and it runs correctly.

Tasks:
1. npm module resolver — Node resolution algorithm, package.json exports (5 days)
2. Untyped JS fallback mode — automatic detection, Hermes-speed compatibility (6 days)
3. Type error reporting — beautiful errors with source location and suggestions (4 days)
4. React Navigation support — compile-time route registry (5 days)
5. Expo compatibility layer — support Expo modules, file-based routing (5 days)
6. Build system integration — Gradle plugin, Xcode build phase, incremental compilation (4 days)
7. Migration guide & codemod — detect incompatible patterns, suggest fixes (4 days)
8. VS Code extension — inline errors, performance hints, build commands (3 days)

### Phase 7: Production Hardening (Weeks 39–48)

**Goal:** Make it production-ready. Ship a real app on App Store and Play Store.
**Milestone:** Production app live on both stores.

Tasks:
1. Crash reporting integration — symbolicate native crashes to TypeScript (4 days)
2. Memory profiler — GC-aware, show allocations by TS type, find leaks (5 days)
3. Edge case hardening — circular refs, recursive types, large files, fuzzing (8 days)
4. TypeScript version tracking — support TS 5.x features (3 days)
5. OTA update support — .tbc bundle integrity verification (4 days)
6. Performance regression testing — CI benchmarks on every commit (3 days)
7. Security audit — GC safety, FFI boundaries, buffer overflows (4 days)
8. Documentation & examples — getting started, architecture guide, example apps (5 days)

### Timeline Summary

| Milestone | When | What |
|-----------|------|------|
| First .tsx parsed | Week 3 | Validates the approach |
| Types resolved | Week 7 | Core compiler working |
| IR + optimizations | Week 12 | Type-aware optimizations proven |
| Hello World on device | Week 17 | First real RN app running |
| 10x benchmark | Week 25 | Native speed proven |
| 120fps animations | Week 30 | Killer demo ready |
| 50-screen app works | Week 38 | Ecosystem ready |
| Production ship | Week 48 | App Store + Play Store |

**Total: ~48 weeks (12 months solo, ~6 months with 2 people)**

### Strategy

Build bytecode VM first (Phase 3) — this gets a working end-to-end system fast. Validate the typed compilation approach with real RN apps. Then add native codegen (Phase 4) for release builds. The Reanimated integration (Phase 5) is the killer demo — butter-smooth animations that visibly outperform Hermes. Ship that video and the RN community will pay attention.

**Recommended first step:** Start Phase 0 this week. Fork OXC, set up the Rust workspace, and parse your first .tsx file. By end of Week 3, you'll know if this architecture is viable.

---

## 10. Implementation Stack Summary

| Layer | Technology | Notes |
|-------|-----------|-------|
| Parser | Rust (OXC/SWC fork) | Fastest TS parser available |
| Type Resolver | Rust (custom) | Subset of tsc type checking |
| IR | Custom typed IR | Designed for type-aware optimization |
| Codegen (debug) | Custom bytecode emitter | Fast compile, hot reload |
| Codegen (release) | Cranelift | Lightweight alternative to LLVM |
| Runtime / GC | Rust | Typed precise GC, ~6k lines |
| VM (debug only) | Rust | ~3k lines, ~50 opcodes (vs Hermes ~250) |
| React Bridge | Rust FFI → JSI-compatible | Drop-in Hermes replacement |
| CLI / Build Tool | Rust (clap) | Replaces Metro bundler |

---

## 11. Key Technical Decisions

1. **Cranelift over LLVM** — Cranelift compiles 10x faster than LLVM with 80% of the optimization quality. For mobile apps, compile speed matters more than squeezing the last 5% of performance.

2. **Semi-space GC over tracing GC** — Simpler to implement, and typed precise collection means we never scan memory. Objects are small and short-lived in React render cycles.

3. **Bytecode for dev, native for release** — Same pattern as Flutter/Dart. Hot reload requires swappable code, which is incompatible with pre-linked native binaries.

4. **JSI compatibility layer** — By implementing the facebook::jsi::Runtime interface, the entire React Native ecosystem (TurboModules, Fabric, all native modules) works without modification.

5. **OXC parser base** — Writing a TS parser from scratch would take 6+ months. OXC gives us a battle-tested parser to build on.

6. **TypeScript subset first, expand later** — Start with: number, string, boolean, interfaces, typed arrays, functions, basic generics. Add complex types in later phases.

---

*This document represents the complete architecture and implementation plan for a TypeScript-aware React Native engine that compiles TS directly to native machine code, using type information for optimization instead of throwing it away.*
