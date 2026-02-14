//! Type Registry — assigns TypeId to every resolved type.
//!
//! Walks all parsed modules, collects interfaces/type aliases, and builds a
//! lookup table mapping type names → TypeId → structural type information.
//! Also computes basic struct layouts for interfaces (field offsets + sizes).

use crate::resolver::ModuleGraph;
use crate::typed_ast::*;
use std::collections::HashMap;
use std::path::PathBuf;

/// Unique identifier for a registered type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeId(pub u32);

impl std::fmt::Display for TypeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "T{}", self.0)
    }
}

/// The global type registry for a project.
#[derive(Debug)]
pub struct TypeRegistry {
    /// All registered types, indexed by TypeId.
    pub types: Vec<RegisteredType>,
    /// Name → TypeId lookup (fully qualified: "file.ts::TypeName").
    pub name_to_id: HashMap<String, TypeId>,
    /// Short name → TypeId (for unqualified lookups, last-write wins).
    pub short_name_to_id: HashMap<String, TypeId>,
    /// Next type ID to assign.
    next_id: u32,
}

/// A registered type with its structural information.
#[derive(Debug, Clone)]
pub struct RegisteredType {
    pub id: TypeId,
    pub name: String,
    pub source_file: PathBuf,
    pub kind: RegisteredTypeKind,
}

#[derive(Debug, Clone)]
pub enum RegisteredTypeKind {
    /// An interface or object type with named fields.
    Struct(StructLayout),
    /// A type alias (e.g., `type Foo = Bar[]`).
    Alias(TypeAnnotation),
    /// A function type.
    Function(FnTypeInfo),
    /// A primitive type (number, string, boolean, etc.).
    Primitive(PrimitiveType),
    /// An enum type.
    Enum(Vec<String>),
}

/// Struct layout: field names, offsets, and sizes (in bytes).
/// Uses a C-like layout where fields are stored contiguously.
#[derive(Debug, Clone)]
pub struct StructLayout {
    pub fields: Vec<FieldLayout>,
    pub total_size: usize,
    pub alignment: usize,
}

/// Layout of a single field within a struct.
#[derive(Debug, Clone)]
pub struct FieldLayout {
    pub name: String,
    pub type_annotation: TypeAnnotation,
    pub resolved_type_id: Option<TypeId>,
    pub offset: usize,
    pub size: usize,
    pub alignment: usize,
    pub optional: bool,
}

/// Function type info for the registry.
#[derive(Debug, Clone)]
pub struct FnTypeInfo {
    pub params: Vec<(String, TypeAnnotation)>,
    pub return_type: Option<TypeAnnotation>,
    pub type_params: Vec<String>,
}

impl TypeRegistry {
    /// Create a new empty type registry, pre-populated with primitive types.
    pub fn new() -> Self {
        let mut registry = TypeRegistry {
            types: Vec::new(),
            name_to_id: HashMap::new(),
            short_name_to_id: HashMap::new(),
            next_id: 0,
        };

        // Register built-in primitives
        let builtins = [
            ("number", PrimitiveType::Number),
            ("string", PrimitiveType::String),
            ("boolean", PrimitiveType::Boolean),
            ("void", PrimitiveType::Void),
            ("null", PrimitiveType::Null),
            ("undefined", PrimitiveType::Undefined),
            ("any", PrimitiveType::Any),
            ("unknown", PrimitiveType::Unknown),
            ("never", PrimitiveType::Never),
            ("bigint", PrimitiveType::BigInt),
            ("symbol", PrimitiveType::Symbol),
            ("object", PrimitiveType::Object),
        ];

        for (name, prim) in builtins {
            registry.register(
                name.to_string(),
                PathBuf::from("<builtin>"),
                RegisteredTypeKind::Primitive(prim),
            );
        }

        registry
    }

    /// Build a type registry from a module graph.
    pub fn from_module_graph(graph: &ModuleGraph) -> Self {
        let mut registry = Self::new();

        // Pass 1: Register all interface/type declarations
        for (path, module) in &graph.modules {
            registry.register_module(path, module);
        }

        // Pass 2: Resolve cross-references (type references → TypeId)
        registry.resolve_references();

        registry
    }

    /// Register a new type, returns its TypeId.
    pub fn register(
        &mut self,
        name: String,
        source_file: PathBuf,
        kind: RegisteredTypeKind,
    ) -> TypeId {
        let id = TypeId(self.next_id);
        self.next_id += 1;

        let qualified_name = format!(
            "{}::{}",
            source_file
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy(),
            name
        );

        self.name_to_id.insert(qualified_name, id);
        self.short_name_to_id.insert(name.clone(), id);

        self.types.push(RegisteredType {
            id,
            name,
            source_file,
            kind,
        });

        id
    }

    /// Register all types from a single module.
    fn register_module(&mut self, path: &PathBuf, module: &TypedModule) {
        for stmt in &module.body {
            self.register_statement(path, stmt);
        }
    }

    fn register_statement(&mut self, path: &PathBuf, stmt: &TypedStatement) {
        match stmt {
            TypedStatement::InterfaceDecl(iface) => {
                let layout = compute_struct_layout(&iface.fields);
                self.register(
                    iface.name.clone(),
                    path.clone(),
                    RegisteredTypeKind::Struct(layout),
                );
            }
            TypedStatement::TypeAlias(alias) => {
                self.register(
                    alias.name.clone(),
                    path.clone(),
                    RegisteredTypeKind::Alias(alias.value.clone()),
                );
            }
            TypedStatement::FnDecl(func) => {
                let params = func
                    .params
                    .iter()
                    .map(|p| {
                        (
                            p.name.clone(),
                            p.type_annotation
                                .clone()
                                .unwrap_or(TypeAnnotation::Primitive(PrimitiveType::Any)),
                        )
                    })
                    .collect();
                let return_type = func.return_type.clone();
                let type_params = func.type_params.iter().map(|tp| tp.name.clone()).collect();
                self.register(
                    func.name.clone(),
                    path.clone(),
                    RegisteredTypeKind::Function(FnTypeInfo {
                        params,
                        return_type,
                        type_params,
                    }),
                );
            }
            TypedStatement::Export(export) => {
                if let Some(ref decl) = export.declaration {
                    self.register_statement(path, decl);
                }
            }
            _ => {}
        }
    }

    /// Resolve type references: link field types to their TypeId.
    fn resolve_references(&mut self) {
        // Collect resolutions first (avoids borrow conflict)
        let mut resolutions: Vec<(usize, Vec<Option<TypeId>>)> = Vec::new();

        for (idx, ty) in self.types.iter().enumerate() {
            if let RegisteredTypeKind::Struct(ref layout) = ty.kind {
                let field_ids: Vec<Option<TypeId>> = layout
                    .fields
                    .iter()
                    .map(|f| self.resolve_type_annotation(&f.type_annotation))
                    .collect();
                resolutions.push((idx, field_ids));
            }
        }

        // Apply resolutions
        for (idx, field_ids) in resolutions {
            if let RegisteredTypeKind::Struct(ref mut layout) = self.types[idx].kind {
                for (field, resolved_id) in layout.fields.iter_mut().zip(field_ids) {
                    field.resolved_type_id = resolved_id;
                }
            }
        }
    }

    /// Resolve a type annotation to a TypeId if possible.
    fn resolve_type_annotation(&self, ann: &TypeAnnotation) -> Option<TypeId> {
        match ann {
            TypeAnnotation::Primitive(prim) => {
                let name = match prim {
                    PrimitiveType::Number => "number",
                    PrimitiveType::String => "string",
                    PrimitiveType::Boolean => "boolean",
                    PrimitiveType::Void => "void",
                    PrimitiveType::Null => "null",
                    PrimitiveType::Undefined => "undefined",
                    PrimitiveType::Any => "any",
                    PrimitiveType::Unknown => "unknown",
                    PrimitiveType::Never => "never",
                    PrimitiveType::BigInt => "bigint",
                    PrimitiveType::Symbol => "symbol",
                    PrimitiveType::Object => "object",
                };
                self.short_name_to_id.get(name).copied()
            }
            TypeAnnotation::Reference(name) => self.short_name_to_id.get(name).copied(),
            _ => None,
        }
    }

    /// Look up a type by name.
    pub fn lookup(&self, name: &str) -> Option<&RegisteredType> {
        self.short_name_to_id
            .get(name)
            .and_then(|id| self.types.get(id.0 as usize))
    }

    /// Get a type by TypeId.
    pub fn get(&self, id: TypeId) -> Option<&RegisteredType> {
        self.types.get(id.0 as usize)
    }

    /// Get the count of non-builtin types.
    pub fn user_type_count(&self) -> usize {
        self.types
            .iter()
            .filter(|t| t.source_file != PathBuf::from("<builtin>"))
            .count()
    }

    /// Print a human-readable summary of the registry.
    pub fn summary(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "Type Registry: {} types ({} builtins + {} user)",
            self.types.len(),
            self.types.len() - self.user_type_count(),
            self.user_type_count()
        ));
        lines.push("═".repeat(60));

        for ty in &self.types {
            if ty.source_file == PathBuf::from("<builtin>") {
                continue;
            }

            match &ty.kind {
                RegisteredTypeKind::Struct(layout) => {
                    lines.push(format!(
                        "[{}] struct {} ({} bytes, align {})",
                        ty.id, ty.name, layout.total_size, layout.alignment
                    ));
                    for field in &layout.fields {
                        let resolved = field
                            .resolved_type_id
                            .map(|id| format!(" → {}", id))
                            .unwrap_or_default();
                        lines.push(format!(
                            "    +{:3}: {} ({} bytes){}{}",
                            field.offset,
                            field.name,
                            field.size,
                            if field.optional { " ?" } else { "" },
                            resolved
                        ));
                    }
                }
                RegisteredTypeKind::Alias(ann) => {
                    lines.push(format!("[{}] type {} = {:?}", ty.id, ty.name, ann));
                }
                RegisteredTypeKind::Function(info) => {
                    let params: Vec<String> = info
                        .params
                        .iter()
                        .map(|(name, ty)| format!("{}: {:?}", name, ty))
                        .collect();
                    let ret = info
                        .return_type
                        .as_ref()
                        .map(|r| format!(" → {:?}", r))
                        .unwrap_or_default();
                    lines.push(format!(
                        "[{}] fn {}({}){}",
                        ty.id,
                        ty.name,
                        params.join(", "),
                        ret
                    ));
                }
                RegisteredTypeKind::Primitive(_) => {}
                RegisteredTypeKind::Enum(variants) => {
                    lines.push(format!(
                        "[{}] enum {} {{ {} }}",
                        ty.id,
                        ty.name,
                        variants.join(", ")
                    ));
                }
            }
        }

        lines.join("\n")
    }
}

// ---------------------------------------------------------------------------
// Struct Layout Calculation
// ---------------------------------------------------------------------------

/// Compute struct layout for an interface's fields.
/// Uses a simple C-like sequential layout with alignment.
fn compute_struct_layout(fields: &[TypedField]) -> StructLayout {
    let mut field_layouts = Vec::new();
    let mut offset = 0usize;
    let mut max_alignment = 1usize;

    for field in fields {
        let (size, alignment) = size_of_type(&field.type_annotation, field.optional);

        // Align the offset
        let padding = if offset % alignment == 0 {
            0
        } else {
            alignment - (offset % alignment)
        };
        offset += padding;

        field_layouts.push(FieldLayout {
            name: field.name.clone(),
            type_annotation: field.type_annotation.clone(),
            resolved_type_id: None, // filled in Pass 2
            offset,
            size,
            alignment,
            optional: field.optional,
        });

        offset += size;
        max_alignment = max_alignment.max(alignment);
    }

    // Pad total size to alignment
    let total_padding = if offset % max_alignment == 0 {
        0
    } else {
        max_alignment - (offset % max_alignment)
    };

    StructLayout {
        fields: field_layouts,
        total_size: offset + total_padding,
        alignment: max_alignment,
    }
}

/// Estimate the size and alignment of a type annotation.
///
/// These are target-architecture dependent; we use 64-bit sizes here:
/// - number (f64): 8 bytes, align 8
/// - boolean: 1 byte, align 1
/// - string: 16 bytes (ptr + len), align 8
/// - optional: wraps value + 1 byte tag → rounds up
/// - reference (interface): 8 bytes (pointer), align 8
fn size_of_type(ann: &TypeAnnotation, optional: bool) -> (usize, usize) {
    let (base_size, base_align) = match ann {
        TypeAnnotation::Primitive(prim) => match prim {
            PrimitiveType::Number | PrimitiveType::BigInt => (8, 8), // f64
            PrimitiveType::Boolean => (1, 1),
            PrimitiveType::String => (16, 8), // fat pointer (ptr + len)
            PrimitiveType::Void
            | PrimitiveType::Null
            | PrimitiveType::Undefined
            | PrimitiveType::Never => (0, 1),
            PrimitiveType::Any | PrimitiveType::Unknown | PrimitiveType::Object => (16, 8), // tagged value
            PrimitiveType::Symbol => (8, 8), // symbol id
        },
        TypeAnnotation::Reference(_) => (8, 8), // pointer to struct
        TypeAnnotation::Array(_) => (16, 8),    // ptr + len
        TypeAnnotation::Tuple(elems) => {
            let mut total = 0usize;
            let mut max_align = 1usize;
            for elem in elems {
                let (s, a) = size_of_type(elem, false);
                let padding = if total % a == 0 { 0 } else { a - (total % a) };
                total += padding + s;
                max_align = max_align.max(a);
            }
            (total, max_align)
        }
        TypeAnnotation::Union(_) => (24, 8), // tag(8) + largest variant(16)
        TypeAnnotation::Intersection(_) => (16, 8), // pointer
        TypeAnnotation::Function(_) => (8, 8), // function pointer
        TypeAnnotation::Generic(_, _) => (8, 8), // pointer (unknown generic → heap)
        TypeAnnotation::ObjectLiteral(fields) => {
            // Inline struct layout
            let layout =
                compute_struct_layout(&fields.iter().map(|f| f.clone()).collect::<Vec<_>>());
            (layout.total_size, layout.alignment)
        }
        TypeAnnotation::Literal(_) => (8, 8), // constant prop
        TypeAnnotation::Paren(inner) => size_of_type(inner, false),
        TypeAnnotation::TypeOperator(_, inner) => size_of_type(inner, false),
        TypeAnnotation::TypeParam(_) => (8, 8), // generic type param → boxed/heap
    };

    if optional {
        // Optional wraps value + 1-byte discriminant, aligned to max
        let total = base_size + 1;
        let align = base_align.max(1);
        let padded = if total % align == 0 {
            total
        } else {
            total + (align - total % align)
        };
        (padded, align)
    } else {
        (base_size, base_align)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    #[test]
    fn test_register_primitives() {
        let registry = TypeRegistry::new();
        assert!(registry.lookup("number").is_some());
        assert!(registry.lookup("string").is_some());
        assert!(registry.lookup("boolean").is_some());
        assert_eq!(registry.user_type_count(), 0);
    }

    #[test]
    fn test_register_interface() {
        let source = r#"
            interface Product {
                name: string;
                price: number;
                inStock: boolean;
            }
        "#;
        let module = parser::parse_source(source, &PathBuf::from("test.ts")).unwrap();
        let mut registry = TypeRegistry::new();
        registry.register_module(&PathBuf::from("test.ts"), &module);
        registry.resolve_references();

        let product = registry.lookup("Product").unwrap();
        assert_eq!(product.name, "Product");

        if let RegisteredTypeKind::Struct(layout) = &product.kind {
            assert_eq!(layout.fields.len(), 3);

            // name: string → 16 bytes at offset 0
            assert_eq!(layout.fields[0].name, "name");
            assert_eq!(layout.fields[0].offset, 0);
            assert_eq!(layout.fields[0].size, 16);

            // price: number → 8 bytes at offset 16
            assert_eq!(layout.fields[1].name, "price");
            assert_eq!(layout.fields[1].offset, 16);
            assert_eq!(layout.fields[1].size, 8);

            // inStock: boolean → 1 byte at offset 24
            assert_eq!(layout.fields[2].name, "inStock");
            assert_eq!(layout.fields[2].offset, 24);
            assert_eq!(layout.fields[2].size, 1);

            // Verify total size is padded to alignment (8)
            assert_eq!(layout.total_size, 32); // 24 + 1 = 25, pad to 32
            assert_eq!(layout.alignment, 8);
        } else {
            panic!("Expected struct type");
        }
    }

    #[test]
    fn test_resolve_type_references() {
        let source = r#"
            interface Product {
                name: string;
                price: number;
            }
            interface CartItem {
                product: Product;
                quantity: number;
            }
        "#;
        let module = parser::parse_source(source, &PathBuf::from("test.ts")).unwrap();
        let mut registry = TypeRegistry::new();
        registry.register_module(&PathBuf::from("test.ts"), &module);
        registry.resolve_references();

        let cart_item = registry.lookup("CartItem").unwrap();
        if let RegisteredTypeKind::Struct(layout) = &cart_item.kind {
            // product field should resolve to Product's TypeId
            let product_field = &layout.fields[0];
            assert_eq!(product_field.name, "product");
            assert!(product_field.resolved_type_id.is_some());

            let product_type = registry.lookup("Product").unwrap();
            assert_eq!(product_field.resolved_type_id.unwrap(), product_type.id);
        } else {
            panic!("Expected struct type");
        }
    }

    #[test]
    fn test_struct_layout_optional_fields() {
        let source = r#"
            interface Config {
                host: string;
                port?: number;
                debug?: boolean;
            }
        "#;
        let module = parser::parse_source(source, &PathBuf::from("test.ts")).unwrap();
        let mut registry = TypeRegistry::new();
        registry.register_module(&PathBuf::from("test.ts"), &module);

        let config = registry.lookup("Config").unwrap();
        if let RegisteredTypeKind::Struct(layout) = &config.kind {
            // host: string → 16 bytes
            assert_eq!(layout.fields[0].size, 16);
            assert!(!layout.fields[0].optional);

            // port?: number → 8 + 1 tag = 9, padded to 16
            assert_eq!(layout.fields[1].size, 16);
            assert!(layout.fields[1].optional);

            // debug?: boolean → 1 + 1 tag = 2, padded to... 2 (align 1)
            assert_eq!(layout.fields[2].size, 2);
            assert!(layout.fields[2].optional);
        } else {
            panic!("Expected struct type");
        }
    }
}
