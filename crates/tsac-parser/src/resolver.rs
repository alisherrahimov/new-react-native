//! Module Resolution — resolves import paths and builds a module graph.
//!
//! Handles:
//! - Relative imports: `./types`, `../shared/utils`
//! - Index files: `./components` → `./components/index.ts`
//! - Extensions: tries `.ts`, `.tsx`, `.js`, `.jsx`
//! - Export tracking: which symbols each module exports

use crate::parser;
use crate::typed_ast::*;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A resolved module graph containing all parsed modules.
#[derive(Debug)]
pub struct ModuleGraph {
    /// All parsed modules, keyed by canonical path.
    pub modules: HashMap<PathBuf, TypedModule>,
    /// Import edges: (importer, import source) → resolved path.
    pub edges: Vec<ImportEdge>,
    /// Export map: file → list of exported symbol names.
    pub exports: HashMap<PathBuf, Vec<ExportedSymbol>>,
}

#[derive(Debug, Clone)]
pub struct ImportEdge {
    pub from: PathBuf,
    pub to: PathBuf,
    pub specifiers: Vec<ImportSpecifier>,
}

#[derive(Debug, Clone)]
pub struct ExportedSymbol {
    pub name: String,
    pub kind: ExportKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExportKind {
    /// A named type: interface, type alias
    Type,
    /// A named value: function, variable, class
    Value,
    /// Both type and value (e.g., class)
    Both,
    /// Default export
    Default,
}

impl ModuleGraph {
    /// Build a module graph starting from an entry file.
    /// Parses the entry file and recursively follows all relative imports.
    pub fn build(entry: &Path) -> Result<Self> {
        let mut graph = ModuleGraph {
            modules: HashMap::new(),
            edges: Vec::new(),
            exports: HashMap::new(),
        };

        let canonical = entry
            .canonicalize()
            .with_context(|| format!("Cannot find entry file: {}", entry.display()))?;

        graph.resolve_file(&canonical)?;

        Ok(graph)
    }

    /// Recursively parse a file and all its imports.
    fn resolve_file(&mut self, path: &Path) -> Result<()> {
        // Skip if already parsed
        if self.modules.contains_key(path) {
            return Ok(());
        }

        // Parse the file
        let module = parser::parse_file(path)
            .with_context(|| format!("Failed to parse: {}", path.display()))?;

        // Extract exports
        let exports = extract_exports(&module);
        self.exports.insert(path.to_path_buf(), exports);

        // Extract imports and resolve them
        let imports = extract_imports(&module);
        let parent_dir = path.parent().unwrap_or(Path::new("."));

        // Store the module before resolving imports (prevents infinite recursion)
        self.modules.insert(path.to_path_buf(), module);

        // Resolve each import
        for import in imports {
            if let Some(resolved) = resolve_import_path(parent_dir, &import.source) {
                self.edges.push(ImportEdge {
                    from: path.to_path_buf(),
                    to: resolved.clone(),
                    specifiers: import.specifiers.clone(),
                });

                // Recursively resolve the imported file
                self.resolve_file(&resolved)?;
            }
            // Skip unresolvable imports (npm packages like 'react', 'react-native')
        }

        Ok(())
    }

    /// Look up a symbol across the graph: which file exports this name?
    pub fn find_export(&self, name: &str) -> Option<(&Path, &ExportedSymbol)> {
        for (path, exports) in &self.exports {
            for export in exports {
                if export.name == name {
                    return Some((path.as_path(), export));
                }
            }
        }
        None
    }

    /// Get all symbols imported by a specific file.
    pub fn imports_for(&self, file: &Path) -> Vec<ResolvedImport> {
        let mut result = Vec::new();

        for edge in &self.edges {
            if edge.from == file {
                if let Some(exports) = self.exports.get(&edge.to) {
                    for spec in &edge.specifiers {
                        match spec {
                            ImportSpecifier::Named { local, imported } => {
                                let lookup_name = imported.as_deref().unwrap_or(local);
                                let found = exports.iter().find(|e| e.name == lookup_name);
                                result.push(ResolvedImport {
                                    local_name: local.clone(),
                                    original_name: lookup_name.to_string(),
                                    source_file: edge.to.clone(),
                                    resolved: found.is_some(),
                                });
                            }
                            ImportSpecifier::Default(local) => {
                                let found = exports.iter().find(|e| e.kind == ExportKind::Default);
                                result.push(ResolvedImport {
                                    local_name: local.clone(),
                                    original_name: "default".to_string(),
                                    source_file: edge.to.clone(),
                                    resolved: found.is_some(),
                                });
                            }
                            ImportSpecifier::Namespace(local) => {
                                result.push(ResolvedImport {
                                    local_name: local.clone(),
                                    original_name: "*".to_string(),
                                    source_file: edge.to.clone(),
                                    resolved: true,
                                });
                            }
                        }
                    }
                }
            }
        }

        result
    }

    /// Get total module count.
    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    /// Get total export count across all modules.
    pub fn total_exports(&self) -> usize {
        self.exports.values().map(|e| e.len()).sum()
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedImport {
    pub local_name: String,
    pub original_name: String,
    pub source_file: PathBuf,
    pub resolved: bool,
}

// ---------------------------------------------------------------------------
// Import extraction
// ---------------------------------------------------------------------------

fn extract_imports(module: &TypedModule) -> Vec<TypedImport> {
    let mut imports = Vec::new();
    for stmt in &module.body {
        if let TypedStatement::Import(import) = stmt {
            imports.push(import.clone());
        }
    }
    imports
}

// ---------------------------------------------------------------------------
// Export extraction
// ---------------------------------------------------------------------------

fn extract_exports(module: &TypedModule) -> Vec<ExportedSymbol> {
    let mut exports = Vec::new();

    for stmt in &module.body {
        match stmt {
            TypedStatement::Export(export) => {
                if let Some(ref decl) = export.declaration {
                    let (name, kind) = match decl.as_ref() {
                        TypedStatement::FnDecl(func) => (func.name.clone(), ExportKind::Value),
                        TypedStatement::VarDecl(var) => (var.name.clone(), ExportKind::Value),
                        TypedStatement::InterfaceDecl(iface) => {
                            (iface.name.clone(), ExportKind::Type)
                        }
                        TypedStatement::TypeAlias(alias) => (alias.name.clone(), ExportKind::Type),
                        _ => continue,
                    };

                    if export.default {
                        exports.push(ExportedSymbol {
                            name: name.clone(),
                            kind: ExportKind::Default,
                        });
                    }
                    exports.push(ExportedSymbol { name, kind });
                }
            }
            // Top-level declarations are also implicitly available
            // (but only exported ones matter for import resolution)
            _ => {}
        }
    }

    exports
}

// ---------------------------------------------------------------------------
// Path resolution
// ---------------------------------------------------------------------------

/// Resolve an import path relative to the importing file's directory.
/// Returns None for npm packages (no leading `.` or `/`).
fn resolve_import_path(from_dir: &Path, import_source: &str) -> Option<PathBuf> {
    // Skip npm/node_modules imports
    if !import_source.starts_with('.') && !import_source.starts_with('/') {
        return None;
    }

    let base = from_dir.join(import_source);

    // Try exact file extensions
    let extensions = [".ts", ".tsx", ".js", ".jsx"];
    for ext in &extensions {
        let with_ext = PathBuf::from(format!("{}{}", base.display(), ext));
        if with_ext.exists() {
            return with_ext.canonicalize().ok();
        }
    }

    // Try as directory with index file
    if base.is_dir() {
        for ext in &extensions {
            let index = base.join(format!("index{}", ext));
            if index.exists() {
                return index.canonicalize().ok();
            }
        }
    }

    // Try exact path (already has extension)
    if base.exists() {
        return base.canonicalize().ok();
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_resolve_import_path() {
        // Create temp test files
        let tmp = std::env::temp_dir().join("tsac_test_resolve");
        let _ = fs::create_dir_all(&tmp);

        let types_file = tmp.join("types.ts");
        fs::write(&types_file, "export interface Foo { x: number; }").unwrap();

        let resolved = resolve_import_path(&tmp, "./types");
        assert!(resolved.is_some());
        assert!(resolved.unwrap().ends_with("types.ts"));

        // Cleanup
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_extract_exports() {
        let source = r#"
            export interface Product {
                name: string;
                price: number;
            }
            export type ProductList = Product[];
            export function fetchProducts(): Product[] {
                return [];
            }
        "#;
        let module = parser::parse_source(source, &PathBuf::from("test.ts")).unwrap();
        let exports = extract_exports(&module);

        assert_eq!(exports.len(), 3);
        assert_eq!(exports[0].name, "Product");
        assert_eq!(exports[0].kind, ExportKind::Type);
        assert_eq!(exports[1].name, "ProductList");
        assert_eq!(exports[1].kind, ExportKind::Type);
        assert_eq!(exports[2].name, "fetchProducts");
        assert_eq!(exports[2].kind, ExportKind::Value);
    }

    #[test]
    fn test_module_graph_build() {
        // Create temp project
        let tmp = std::env::temp_dir().join("tsac_test_graph");
        let _ = fs::create_dir_all(&tmp);

        // types.ts
        fs::write(
            tmp.join("types.ts"),
            r#"
export interface Product {
    name: string;
    price: number;
}
export type ProductList = Product[];
"#,
        )
        .unwrap();

        // main.ts
        fs::write(
            tmp.join("main.ts"),
            r#"
import { Product, ProductList } from './types';
const items: ProductList = [];
"#,
        )
        .unwrap();

        let graph = ModuleGraph::build(&tmp.join("main.ts")).unwrap();

        assert_eq!(graph.module_count(), 2); // main.ts + types.ts
        assert!(graph.total_exports() >= 2); // at least Product + ProductList

        // Check import resolution
        let main_path = tmp.join("main.ts").canonicalize().unwrap();
        let imports = graph.imports_for(&main_path);
        assert_eq!(imports.len(), 2);
        assert!(imports.iter().all(|i| i.resolved));
        assert!(imports.iter().any(|i| i.local_name == "Product"));
        assert!(imports.iter().any(|i| i.local_name == "ProductList"));

        // Cleanup
        let _ = fs::remove_dir_all(&tmp);
    }
}
