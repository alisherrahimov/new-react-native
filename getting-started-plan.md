# TS-Aware Engine — Getting Started (Step by Step)

> Actionable, day-by-day guide to go from zero to first working prototype.

---

## Phase 0: Foundation (Days 1–15)

### Day 1–2: Cargo Workspace Setup

**Goal:** Empty but compilable Rust workspace with all 9 crates.

- [ ] Create root `Cargo.toml` workspace:
  ```toml
  [workspace]
  resolver = "2"
  members = [
    "crates/tsac-parser",
    "crates/tsac-infer",
    "crates/tsac-types",
    "crates/tsac-ir",
    "crates/tsac-codegen-bytecode",
    "crates/tsac-codegen-native",
    "crates/tsac-runtime",
    "crates/tsac-vm",
    "crates/tsac-cli",
  ]
  ```
- [ ] `cargo init` each crate as a library (except `tsac-cli` as binary)
- [ ] Add inter-crate dependencies:
  ```
  tsac-cli → tsac-parser, tsac-types, tsac-ir, tsac-codegen-bytecode, tsac-codegen-native
  tsac-ir → tsac-types, tsac-parser
  tsac-types → tsac-parser
  tsac-infer → tsac-parser, tsac-types
  tsac-codegen-bytecode → tsac-ir, tsac-types
  tsac-codegen-native → tsac-ir, tsac-types
  tsac-vm → tsac-runtime
  ```
- [ ] `cargo build` — verify everything compiles (empty crates)
- [ ] Set up CI: GitHub Actions with `cargo build`, `cargo test`, `cargo clippy`

**Done when:** `cargo build` succeeds, CI is green.

---

### Day 3–5: Parser Evaluation (OXC vs SWC)

**Goal:** Choose the parser that best preserves TypeScript type annotations.

- [ ] Create test file `examples/hello.tsx`:

  ```typescript
  const x: number = 5;
  const name: string = "hello";
  const flag: boolean = true;

  interface Product {
    name: string;
    price: number;
  }

  function greet(name: string): string {
    return `Hello, ${name}!`;
  }

  const items: Product[] = [{ name: "Phone", price: 999 }];
  ```

- [ ] **Test OXC** — add to `tsac-parser/Cargo.toml`:

  ```toml
  [dependencies]
  oxc_parser = "0.49"
  oxc_allocator = "0.49"
  oxc_ast = "0.49"
  oxc_span = "0.49"
  ```

  Write a test that parses `hello.tsx` and checks:

  - ✅ Does `const x: number` have a type annotation node?
  - ✅ Does the `interface Product` appear as an AST node?
  - ✅ Does `function greet(name: string): string` preserve param + return types?
  - ✅ Does `Product[]` parse as a typed array reference?

- [ ] **Test SWC** — same checks with:

  ```toml
  [dependencies]
  swc_ecma_parser = "0.149"
  swc_ecma_ast = "0.118"
  swc_common = "0.37"
  ```

- [ ] **Compare and decide:**

  | Criteria                   | OXC | SWC | Winner |
  | -------------------------- | --- | --- | ------ |
  | Type annotation preserved? | ?   | ?   |        |
  | Interface decl in AST?     | ?   | ?   |        |
  | Generic params preserved?  | ?   | ?   |        |
  | Parse speed (`hello.tsx`)  | ?μs | ?μs |        |
  | Rust API ergonomics        | ?   | ?   |        |
  | Documentation quality      | ?   | ?   |        |

- [ ] Write decision document: `docs/parser-decision.md`

**Done when:** Parser is chosen with documented rationale.

---

### Day 6–8: Typed AST Design

**Goal:** Define the `TypedAST` data structures that wrap the parser output.

- [ ] Define core types in `tsac-parser/src/typed_ast.rs`:

  ```rust
  // Every AST node gets an optional resolved type
  pub struct TypedModule {
      pub body: Vec<TypedStatement>,
      pub source_path: PathBuf,
  }

  pub enum TypedStatement {
      VarDecl(TypedVarDecl),
      FnDecl(TypedFnDecl),
      InterfaceDecl(TypedInterfaceDecl),
      TypeAlias(TypedTypeAlias),
      ExprStmt(TypedExpr),
      Return(TypedExpr),
      If(TypedIfStmt),
      For(TypedForStmt),
      Import(TypedImport),
      Export(TypedExport),
  }

  pub struct TypedVarDecl {
      pub name: String,
      pub type_annotation: Option<TypeAnnotation>,  // ← preserved!
      pub init: Option<TypedExpr>,
      pub kind: VarKind,  // const | let
  }

  pub struct TypedFnDecl {
      pub name: String,
      pub params: Vec<TypedParam>,
      pub return_type: Option<TypeAnnotation>,  // ← preserved!
      pub body: Vec<TypedStatement>,
      pub is_async: bool,
  }

  pub struct TypedParam {
      pub name: String,
      pub type_annotation: Option<TypeAnnotation>,  // ← preserved!
      pub default_value: Option<TypedExpr>,
  }

  pub struct TypedInterfaceDecl {
      pub name: String,
      pub fields: Vec<TypedField>,
      pub type_params: Vec<TypeParam>,
      pub extends: Vec<String>,
  }
  ```

- [ ] Define `TypeAnnotation` enum:

  ```rust
  pub enum TypeAnnotation {
      Primitive(PrimitiveType),          // number, string, boolean
      Reference(String),                 // Product, User, etc.
      Array(Box<TypeAnnotation>),        // Product[]
      Tuple(Vec<TypeAnnotation>),        // [string, number]
      Function(FnTypeAnnotation),        // (x: number) => string
      Union(Vec<TypeAnnotation>),        // string | number
      Intersection(Vec<TypeAnnotation>), // A & B
      Generic(String, Vec<TypeAnnotation>), // Array<Product>
      Optional(Box<TypeAnnotation>),     // string?
      Literal(LiteralType),             // "hello", 42, true
  }

  pub enum PrimitiveType {
      Number, String, Boolean, Null, Undefined, Void, Never, Any, Unknown,
  }
  ```

- [ ] Write conversion: parser AST → `TypedAST` (walk parser nodes, extract type annotations)
- [ ] Write pretty-printer: `TypedAST` → readable text output

**Done when:** `tsac check hello.tsx` prints the full Typed AST with all type annotations visible.

---

### Day 9–10: JSX Parsing

**Goal:** Parse JSX/TSX elements with typed props.

- [ ] Create test file `examples/component.tsx`:

  ```tsx
  interface Props {
    title: string;
    count: number;
    onPress: () => void;
  }

  function MyComponent(props: Props) {
    return (
      <View style={{ padding: 16 }}>
        <Text>{props.title}</Text>
        <Text>{props.count}</Text>
        <Pressable onPress={props.onPress}>
          <Text>Press me</Text>
        </Pressable>
      </View>
    );
  }
  ```

- [ ] Add JSX to `TypedAST`:

  ```rust
  pub struct TypedJSXElement {
      pub tag: String,                    // "View", "Text", "Pressable"
      pub props: Vec<TypedJSXProp>,       // typed props
      pub children: Vec<TypedJSXChild>,
  }

  pub struct TypedJSXProp {
      pub name: String,
      pub value: TypedExpr,
      pub type_annotation: Option<TypeAnnotation>,  // from interface
  }
  ```

- [ ] Parse JSX elements into `TypedJSXElement` nodes
- [ ] Resolve prop types from component's `Props` interface

**Done when:** `tsac check component.tsx` shows JSX elements with typed props.

---

### Day 11–12: Module Resolution

**Goal:** Resolve imports across files.

- [ ] Create test file `examples/types.ts`:

  ```typescript
  export interface Product {
    name: string;
    price: number;
    inStock: boolean;
  }

  export type ProductList = Product[];
  ```

- [ ] Create test file `examples/list.tsx`:

  ```tsx
  import { Product, ProductList } from "./types";

  function ProductCard(props: { item: Product }) {
    return (
      <View>
        <Text>{props.item.name}</Text>
        <Text>{props.item.price}</Text>
      </View>
    );
  }

  function ProductListScreen(props: { items: ProductList }) {
    return (
      <FlatList
        data={props.items}
        renderItem={({ item }) => <ProductCard item={item} />}
      />
    );
  }
  ```

- [ ] Implement Node module resolution:
  1. Relative imports: `./types` → look for `types.ts`, `types.tsx`, `types/index.ts`
  2. Parse `tsconfig.json` for `paths` and `baseUrl`
  3. Build import graph: file → list of imported symbols with source file
- [ ] Resolve cross-file type references: `Product` in `list.tsx` resolved from `types.ts`

**Done when:** `tsac check list.tsx` resolves `Product` type from `types.ts`.

---

### Day 13–14: CLI Polish & Test Suite

**Goal:** Usable CLI with initial test coverage.

- [ ] CLI commands (using `clap`):

  ```
  tsac check <file>           # parse + print typed AST
  tsac check --show-types     # highlight type annotations
  tsac check --json           # output as JSON (for tooling)
  ```

- [ ] Write test suite (`cargo test`):

  - [ ] Parse primitives: `number`, `string`, `boolean` type annotations
  - [ ] Parse interfaces: all field types preserved
  - [ ] Parse functions: param types + return type preserved
  - [ ] Parse generics: `Array<Product>` type params preserved
  - [ ] Parse JSX: elements, props, children
  - [ ] Parse imports: cross-file type resolution
  - [ ] Error case: missing type export → clear error message

- [ ] Run on a real-world file: copy a component from an actual RN app, see what breaks

**Done when:** 15+ tests passing, CLI feels polished.

---

### Day 15: Benchmark Baseline & Review

**Goal:** Record "before" numbers and assess viability.

- [ ] Set up Hermes CLI for comparison:

  ```bash
  # Install Hermes
  npx react-native-community/hermes-cli
  # Compile same examples to .hbc
  hermesc -emit-binary -out=hello.hbc examples/hello.js
  ```

- [ ] Record baseline benchmarks:
      | Benchmark | Hermes time | Notes |
      |-----------|-------------|-------|
      | Parse `component.tsx` | **_ ms | tsac parse speed |
      | fibonacci(40) via Hermes | _** ms | compute baseline |
      | Array reduce 10k via Hermes | \_\_\_ ms | iteration baseline |

- [ ] **Viability assessment** — answer these questions:

  1. Does the parser preserve all type annotations we need?
  2. Can we resolve types across file boundaries?
  3. Are there any TypeScript patterns that our AST can't represent?
  4. Estimate: how hard will inference be for this AST structure?

- [ ] Write `docs/phase0-retrospective.md`: what worked, what was harder than expected, revised Phase 1 estimates

**Done when:** Phase 0 retrospective written, Go/No-Go decision for Phase 1.

---

## Phase 1: Type Resolution (Days 16–35)

### Day 16–18: Type Registry

**Goal:** Central type storage that assigns IDs to every type.

- [ ] Build `TypeRegistry` in `tsac-types/src/registry.rs`:

  ```rust
  pub struct TypeRegistry {
      types: Vec<ResolvedType>,  // indexed by TypeId
  }

  pub struct TypeId(u32);

  pub enum ResolvedType {
      Primitive(PrimitiveKind),   // F64, StringRef, I8, Void
      Struct(StructType),         // interfaces → struct layouts
      Array(TypeId),              // Array<T> → element type
      Tuple(Vec<TypeId>),         // [string, number]
      Function(FnType),           // (params) → return
      Union(Vec<TypeId>),         // A | B tagged union
      Generic(GenericType),       // uninstantiated generic
      Unknown,                    // 'any' / unresolved
  }
  ```

- [ ] Register all primitive types at startup (TypeId 0-6)
- [ ] Build type resolution pass: walk Typed AST, resolve all `TypeAnnotation` → `TypeId`

**Done when:** Every node in the AST has a `TypeId`.

---

### Day 19–22: Struct Layout Calculation

**Goal:** Convert interfaces to C-like struct layouts with byte offsets.

- [ ] Implement layout engine in `tsac-types/src/layout.rs`:

  ```rust
  pub struct StructLayout {
      pub name: String,
      pub fields: Vec<FieldLayout>,
      pub total_size: usize,
      pub alignment: usize,
  }

  pub struct FieldLayout {
      pub name: String,
      pub offset: usize,     // byte offset in struct
      pub field_type: TypeId,
      pub size: usize,       // field size in bytes
  }
  ```

- [ ] Field sizes: `f64` = 8, `i8` = 1, `StringRef` = 8 (pointer), `StructRef` = 8 (pointer)
- [ ] Alignment: align fields to their natural boundary (f64 at 8-byte, i8 at 1-byte)
- [ ] Padding: insert padding bytes for alignment
- [ ] Test: `Product { name: string, price: number }` → size=16, name@0, price@8
- [ ] Handle optional fields: `name?: string` → nullable pointer (8 bytes + 1 byte tag)

**Done when:** `tsac check --layout types.ts` prints struct layouts with sizes and offsets.

---

### Day 23–25: Function Signature Resolution

**Goal:** Every function knows its exact param types, return type, and calling convention.

- [ ] Resolve function signatures:

  ```rust
  pub struct ResolvedFnSig {
      pub params: Vec<(String, TypeId)>,
      pub return_type: TypeId,
      pub is_async: bool,
      pub captures: Vec<CapturedVar>,  // closure analysis
  }
  ```

- [ ] Classify parameters by calling convention:

  - `f64` params → float registers (d0-d7 on ARM64)
  - Struct params → pointer in integer register
  - Small structs (≤ 16 bytes) → passed by value in registers

- [ ] Detect closures and captured variables:
  ```typescript
  function outer() {
    let count = 0; // ← captured by inner
    const inner = () => count++; // ← closure, captures 'count'
    return inner; // ← escapes! count must be heap-allocated
  }
  ```

**Done when:** `tsac check --sigs component.tsx` prints resolved function signatures.

---

### Day 26–28: Generic Monomorphization

**Goal:** `Array<number>` and `Array<Product>` become separate, concrete types.

- [ ] Track generic instantiations: when `useState<number>` is seen, create a concrete `StateHook_number` type
- [ ] Monomorphize arrays:
  - `number[]` → `TypedArray { element: F64, stride: 8 }`
  - `Product[]` → `TypedArray { element: StructRef(Product), stride: 8 }`
- [ ] Handle React-specific generics:
  - `FC<Props>` → function with typed props parameter
  - `useState<T>` → `[T, (T) => void]`
  - `useRef<T>` → `{ current: T }`

**Done when:** Generic types are fully monomorphized with concrete layouts.

---

### Day 29–32: React-Specific Type Patterns

**Goal:** Handle the type patterns that actually appear in RN apps.

- [ ] React hooks typing:

  ```typescript
  const [count, setCount] = useState(0);
  // → destructure: count: TypeId(F64), setCount: TypeId(Fn(F64) → Void)

  const ref = useRef<HTMLInputElement>(null);
  // → ref: TypeId(Struct { current: Nullable<HTMLInputElement> })

  useEffect(() => { ... }, [count]);
  // → effect callback typed, deps array tracked
  ```

- [ ] Style objects:

  ```typescript
  const styles = StyleSheet.create({
    container: { flex: 1, padding: 16, backgroundColor: "#fff" },
  });
  // → Pre-compute style IDs at compile time
  ```

- [ ] Event handlers:

  ```typescript
  onPress={(event: GestureResponderEvent) => { ... }}
  // → typed event callback, known param layout
  ```

- [ ] Conditional rendering patterns:
  ```typescript
  {
    isLoading ? <Spinner /> : <Content data={data} />;
  }
  // → typed ternary with known component types
  ```

**Done when:** All patterns in `component.tsx` and `list.tsx` fully typed.

---

### Day 33–35: Testing & Phase 1 Checkpoint

- [ ] Test suite: 40+ tests covering:

  - All primitive type resolutions
  - Struct layout calculation (sizes, offsets, alignment)
  - Function signature resolution
  - Generic monomorphization
  - Cross-file type resolution
  - React-specific patterns
  - Error cases (unresolved types, circular references)

- [ ] Run on a real 200+ line RN component — how many types resolve?
- [ ] Write `docs/phase1-retrospective.md`
- [ ] **Checkpoint:** If ≥ 90% of types in real code resolve → proceed to Phase 2

**Done when:** Type system handles real-world RN code with high coverage.

---

## Quick Reference: What to Build When

```
Day  1–2:   Cargo workspace (skeleton)
Day  3–5:   Parser evaluation (OXC vs SWC) ← CRITICAL DECISION
Day  6–8:   Typed AST data structures
Day  9–10:  JSX parsing
Day 11–12:  Module resolution
Day 13–14:  CLI + test suite
Day 15:     Benchmarks + viability check ← GO/NO-GO

Day 16–18:  Type registry
Day 19–22:  Struct layout engine
Day 23–25:  Function signatures + closures
Day 26–28:  Generic monomorphization
Day 29–32:  React-specific patterns
Day 33–35:  Testing + Phase 1 checkpoint ← REAL CODE TEST
```

---

## First Command to Run

```bash
mkdir -p ~/Desktop/ts-aware/crates
cd ~/Desktop/ts-aware
cargo init --name tsac-workspace .
```

Then start building the workspace structure. **Day 1 starts now.**

---

_This guide covers the first 35 days (~7 weeks). After Phase 1 checkpoint, continue with the [full implementation plan](./ts-aware-implementation-plan.md) for Phases 1.5–7._
