//! tsac CLI — the TS-Aware compiler command-line interface.
//!
//! Usage:
//!   tsac check <file>           Parse and display typed AST
//!   tsac check --json <file>    Output typed AST as JSON
//!   tsac resolve <file>         Build module graph from entry file

use anyhow::Result;
use clap::{Parser, Subcommand};
use colored::Colorize;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "tsac",
    about = "TS-Aware Compiler — TypeScript to native code",
    version = "0.1.0"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Parse a TypeScript/TSX file and display its typed AST
    Check {
        /// Path to .ts/.tsx file
        file: PathBuf,

        /// Output as JSON instead of tree format
        #[arg(long)]
        json: bool,

        /// Show only type annotations (highlight types)
        #[arg(long)]
        types: bool,
    },

    /// Build module graph from entry file, resolving all imports
    Resolve {
        /// Entry .ts/.tsx file
        file: PathBuf,

        /// Show the full AST of each resolved module
        #[arg(long)]
        verbose: bool,
    },

    /// Show type registry: struct layouts, byte offsets, and TypeId mapping
    Types {
        /// Entry .ts/.tsx file
        file: PathBuf,
    },

    /// Run type inference: show inferred types for unannotated code
    Infer {
        /// Entry .ts/.tsx file
        file: PathBuf,
    },

    /// Show typed IR: register-based SSA representation
    Ir {
        /// Entry .ts/.tsx file
        file: PathBuf,
    },

    /// Compile to .tbc bytecode
    Compile {
        /// Entry .ts/.tsx file
        file: PathBuf,

        /// Output .tbc file (default: <input>.tbc)
        #[arg(short, long)]
        output: Option<PathBuf>,
    },

    /// Run a TypeScript file or compiled .tbc bytecode
    Run {
        /// .ts/.tsx file (JIT compile) or .tbc file (run directly)
        file: PathBuf,

        /// Use Cranelift JIT native compilation instead of bytecode VM
        #[arg(long)]
        native: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Check { file, json, types } => {
            cmd_check(&file, json, types)?;
        }
        Commands::Resolve { file, verbose } => {
            cmd_resolve(&file, verbose)?;
        }
        Commands::Types { file } => {
            cmd_types(&file)?;
        }
        Commands::Infer { file } => {
            cmd_infer(&file)?;
        }
        Commands::Ir { file } => {
            cmd_ir(&file)?;
        }
        Commands::Compile { file, output } => {
            cmd_compile(&file, output.as_deref())?;
        }
        Commands::Run { file, native } => {
            cmd_run(&file, native)?;
        }
    }

    Ok(())
}

fn cmd_check(path: &PathBuf, json: bool, _show_types: bool) -> Result<()> {
    println!(
        "\n{}",
        format!("  {} tsac check {}", "▶".bold(), path.display())
            .cyan()
            .bold()
    );
    println!();

    let start = Instant::now();
    let module = tsac_parser::parser::parse_file(path)?;
    let parse_time = start.elapsed();

    if json {
        let json_str = serde_json::to_string_pretty(&module)?;
        println!("{}", json_str);
    } else {
        let output = tsac_parser::printer::print_module(&module);
        println!("{}", output);
    }

    println!();
    println!(
        "  {} Parsed in {:.2}ms",
        "✓".green().bold(),
        parse_time.as_secs_f64() * 1000.0
    );
    println!(
        "  {} {} top-level statements",
        "•".dimmed(),
        module.body.len()
    );

    let type_count = count_type_annotations(&module);
    println!(
        "  {} {} type annotations preserved",
        "•".dimmed(),
        type_count
    );

    if type_count > 0 {
        println!(
            "\n  {} {}",
            "★".yellow().bold(),
            "All type annotations preserved! (Hermes would have thrown these away)".yellow()
        );
    }

    println!();
    Ok(())
}

fn cmd_resolve(path: &PathBuf, verbose: bool) -> Result<()> {
    println!(
        "\n{}",
        format!("  {} tsac resolve {}", "▶".bold(), path.display())
            .cyan()
            .bold()
    );
    println!();

    let start = Instant::now();
    let graph = tsac_parser::resolver::ModuleGraph::build(path)?;
    let resolve_time = start.elapsed();

    // Print module graph
    println!(
        "  {} Module Graph ({} files)",
        "📦".to_string(),
        graph.module_count()
    );
    println!("  {}", "─".repeat(50).dimmed());

    for (path, module) in &graph.modules {
        let filename = path.file_name().unwrap_or_default().to_string_lossy();
        let exports = graph.exports.get(path).map(|e| e.len()).unwrap_or(0);

        println!(
            "  {} {} ({} statements, {} exports)",
            "→".cyan(),
            filename.bold(),
            module.body.len(),
            exports
        );

        // Show exports
        if let Some(export_list) = graph.exports.get(path) {
            for exp in export_list {
                let kind_str = match &exp.kind {
                    tsac_parser::resolver::ExportKind::Type => "type".blue(),
                    tsac_parser::resolver::ExportKind::Value => "value".green(),
                    tsac_parser::resolver::ExportKind::Both => "type+value".yellow(),
                    tsac_parser::resolver::ExportKind::Default => "default".magenta(),
                };
                println!("    {} {} ({})", "·".dimmed(), exp.name, kind_str);
            }
        }

        if verbose {
            println!();
            let output = tsac_parser::printer::print_module(module);
            for line in output.lines().skip(2) {
                println!("    {}", line);
            }
        }
    }

    // Show import edges
    println!();
    println!(
        "  {} Import Edges ({} connections)",
        "🔗".to_string(),
        graph.edges.len()
    );
    println!("  {}", "─".repeat(50).dimmed());

    for edge in &graph.edges {
        let from = edge.from.file_name().unwrap_or_default().to_string_lossy();
        let to = edge.to.file_name().unwrap_or_default().to_string_lossy();
        let symbols: Vec<String> = edge
            .specifiers
            .iter()
            .map(|s| match s {
                tsac_parser::typed_ast::ImportSpecifier::Named { local, .. } => local.clone(),
                tsac_parser::typed_ast::ImportSpecifier::Default(name) => {
                    format!("{} (default)", name)
                }
                tsac_parser::typed_ast::ImportSpecifier::Namespace(name) => {
                    format!("* as {}", name)
                }
            })
            .collect();
        println!(
            "  {} {} → {} [{}]",
            "↗".yellow(),
            from,
            to.bold(),
            symbols.join(", ")
        );

        // Check resolution
        let imports = graph.imports_for(&edge.from);
        let unresolved: Vec<&tsac_parser::resolver::ResolvedImport> =
            imports.iter().filter(|i| !i.resolved).collect();
        if !unresolved.is_empty() {
            for u in &unresolved {
                println!(
                    "    {} {} — not found in {}",
                    "⚠".red(),
                    u.local_name.red(),
                    to
                );
            }
        }
    }

    // Stats
    println!();
    println!(
        "  {} Resolved in {:.2}ms",
        "✓".green().bold(),
        resolve_time.as_secs_f64() * 1000.0
    );
    println!(
        "  {} {} modules, {} total exports, {} import edges",
        "•".dimmed(),
        graph.module_count(),
        graph.total_exports(),
        graph.edges.len()
    );

    println!();
    Ok(())
}

fn cmd_types(path: &PathBuf) -> Result<()> {
    println!(
        "\n{}",
        format!("  {} tsac types {}", "▶".bold(), path.display())
            .cyan()
            .bold()
    );
    println!();

    let start = Instant::now();
    let graph = tsac_parser::resolver::ModuleGraph::build(path)?;
    let registry = tsac_parser::registry::TypeRegistry::from_module_graph(&graph);
    let resolve_time = start.elapsed();

    // Print the registry summary
    println!("{}", registry.summary());

    // Stats
    println!();
    println!(
        "  {} Built type registry in {:.2}ms",
        "✓".green().bold(),
        resolve_time.as_secs_f64() * 1000.0
    );
    println!(
        "  {} {} total types ({} user-defined)",
        "•".dimmed(),
        registry.types.len(),
        registry.user_type_count()
    );

    println!();
    Ok(())
}

fn cmd_infer(path: &PathBuf) -> Result<()> {
    println!(
        "\n{}",
        format!("  {} tsac infer {}", "▶".bold(), path.display())
            .cyan()
            .bold()
    );
    println!();

    let start = Instant::now();

    // Parse the entry file
    let module = tsac_parser::parser::parse_source(&std::fs::read_to_string(path)?, path)?;

    // Build module graph + registry for cross-type resolution
    let graph = tsac_parser::resolver::ModuleGraph::build(path)?;
    let registry = tsac_parser::registry::TypeRegistry::from_module_graph(&graph);

    // Run inference
    let mut engine = tsac_infer::InferenceEngine::new(&registry);
    engine.infer_module(&module);

    let infer_time = start.elapsed();

    // Print inference results
    println!("{}", engine.summary());

    // Stats
    println!();
    println!(
        "  {} Inferred in {:.2}ms",
        "✓".green().bold(),
        infer_time.as_secs_f64() * 1000.0
    );
    println!(
        "  {} {} total items, {} newly inferred (no annotation needed)",
        "•".dimmed(),
        engine.results.len(),
        engine.newly_inferred_count()
    );

    println!();
    Ok(())
}

fn cmd_ir(path: &PathBuf) -> Result<()> {
    println!(
        "\n{}",
        format!("  {} tsac ir {}", "▶".bold(), path.display())
            .cyan()
            .bold()
    );
    println!();

    let start = Instant::now();

    // Parse the entry file
    let module = tsac_parser::parser::parse_source(&std::fs::read_to_string(path)?, path)?;

    // Build module graph + registry
    let graph = tsac_parser::resolver::ModuleGraph::build(path)?;
    let registry = tsac_parser::registry::TypeRegistry::from_module_graph(&graph);

    // Lower to IR
    let mut builder = tsac_ir::IRBuilder::with_registry(&registry);
    let mut ir_module = builder.lower_module(&module);

    let before_count = ir_module.instruction_count();
    tsac_ir::opt::optimize(&mut ir_module);
    let after_count = ir_module.instruction_count();

    let lower_time = start.elapsed();

    // Print IR
    println!("{}", ir_module.dump());

    // Stats
    println!();
    println!(
        "  {} Lowered to IR in {:.2}ms",
        "✓".green().bold(),
        lower_time.as_secs_f64() * 1000.0
    );
    if before_count != after_count {
        println!(
            "  {} {} functions, {} → {} instructions (−{} optimized away)",
            "•".dimmed(),
            ir_module.functions.len(),
            before_count,
            after_count,
            before_count - after_count,
        );
    } else {
        println!(
            "  {} {} functions, {} instructions",
            "•".dimmed(),
            ir_module.functions.len(),
            after_count,
        );
    }

    println!();
    Ok(())
}

fn cmd_compile(path: &PathBuf, output: Option<&std::path::Path>) -> Result<()> {
    println!(
        "\n{}",
        format!("  {} tsac compile {}", "▶".bold(), path.display())
            .cyan()
            .bold()
    );
    println!();

    let start = Instant::now();

    // Parse
    let module = tsac_parser::parser::parse_source(&std::fs::read_to_string(path)?, path)?;

    // Build module graph + registry
    let graph = tsac_parser::resolver::ModuleGraph::build(path)?;
    let registry = tsac_parser::registry::TypeRegistry::from_module_graph(&graph);

    // Lower to IR
    let mut builder = tsac_ir::IRBuilder::with_registry(&registry);
    let ir_module = builder.lower_module(&module);

    // Emit bytecode
    let mut emitter = tsac_codegen_bytecode::BytecodeEmitter::new();
    let tbc_module = emitter.emit(&ir_module);

    // Serialize
    let bytes = tbc_module.to_bytes();
    let compile_time = start.elapsed();

    // Write output
    let out_path = if let Some(p) = output {
        p.to_path_buf()
    } else {
        path.with_extension("tbc")
    };

    std::fs::write(&out_path, &bytes)?;

    // Print summary
    println!("{}", tbc_module.summary());

    println!();
    println!(
        "  {} Compiled in {:.2}ms",
        "✓".green().bold(),
        compile_time.as_secs_f64() * 1000.0
    );
    println!(
        "  {} Written {} bytes to {}",
        "•".dimmed(),
        bytes.len(),
        out_path.display()
    );

    println!();
    Ok(())
}

fn cmd_run(path: &PathBuf, native: bool) -> Result<()> {
    let mode_str = if native { "native" } else { "vm" };
    println!(
        "\n{}",
        format!(
            "  {} tsac run {} ({})",
            "▶".bold(),
            path.display(),
            mode_str
        )
        .cyan()
        .bold()
    );
    println!();

    let start = Instant::now();

    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

    if native {
        // ─── Native JIT path ─────────────────────────────────
        let source = std::fs::read_to_string(path)?;
        let module = tsac_parser::parser::parse_source(&source, path)?;

        let graph = tsac_parser::resolver::ModuleGraph::build(path)?;
        let registry = tsac_parser::registry::TypeRegistry::from_module_graph(&graph);

        let mut builder = tsac_ir::IRBuilder::with_registry(&registry);
        let mut ir_module = builder.lower_module(&module);

        let before_count = ir_module.instruction_count();
        tsac_ir::opt::optimize(&mut ir_module);
        let after_count = ir_module.instruction_count();

        if before_count != after_count {
            eprintln!(
                "  {} Optimized: {} → {} IR instructions (−{})",
                "✂".dimmed(),
                before_count,
                after_count,
                before_count - after_count,
            );
        }

        let compile_time = start.elapsed();

        let exec_start = Instant::now();
        tsac_codegen_native::compile_and_run(&ir_module)?;
        let exec_time = exec_start.elapsed();
        let total_time = start.elapsed();

        println!();
        println!(
            "  {} Compiled to {} in {:.2}ms",
            "⚡".dimmed(),
            "native code".yellow().bold(),
            compile_time.as_secs_f64() * 1000.0
        );
        println!(
            "  {} Executed natively in {:.2}ms",
            "✓".green().bold(),
            exec_time.as_secs_f64() * 1000.0
        );
        println!(
            "  {} Total: {:.2}ms",
            "•".dimmed(),
            total_time.as_secs_f64() * 1000.0
        );
        println!();
        return Ok(());
    }

    // ─── Bytecode VM path ─────────────────────────────────
    let tbc_module = if ext == "tbc" {
        // Load pre-compiled bytecode
        let bytes = std::fs::read(path)?;
        tsac_vm::load_tbc(&bytes).map_err(|e| anyhow::anyhow!("{}", e))?
    } else {
        // JIT compile: parse → IR → bytecode (in-memory)
        let source = std::fs::read_to_string(path)?;
        let module = tsac_parser::parser::parse_source(&source, path)?;

        let graph = tsac_parser::resolver::ModuleGraph::build(path)?;
        let registry = tsac_parser::registry::TypeRegistry::from_module_graph(&graph);

        let mut builder = tsac_ir::IRBuilder::with_registry(&registry);
        let mut ir_module = builder.lower_module(&module);

        let before_count = ir_module.instruction_count();
        tsac_ir::opt::optimize(&mut ir_module);
        let after_count = ir_module.instruction_count();

        if before_count != after_count {
            eprintln!(
                "  {} Optimized: {} → {} IR instructions (−{})",
                "✂".dimmed(),
                before_count,
                after_count,
                before_count - after_count,
            );
        }

        let mut emitter = tsac_codegen_bytecode::BytecodeEmitter::new();
        emitter.emit(&ir_module)
    };

    let compile_time = start.elapsed();

    // Execute
    let exec_start = Instant::now();
    let mut vm = tsac_vm::VM::new(tbc_module);
    let result = vm.run().map_err(|e| anyhow::anyhow!("{}", e))?;
    let exec_time = exec_start.elapsed();
    let total_time = start.elapsed();

    // Print result if non-void
    match &result {
        tsac_runtime::Value::Undefined | tsac_runtime::Value::Null => {}
        val => println!("  → {}", val),
    }

    // Stats
    println!();
    if ext != "tbc" {
        println!(
            "  {} Compiled in {:.2}ms",
            "⚡".dimmed(),
            compile_time.as_secs_f64() * 1000.0
        );
    }
    println!(
        "  {} Executed in {:.2}ms ({} instructions, {} calls, stack depth {})",
        "✓".green().bold(),
        exec_time.as_secs_f64() * 1000.0,
        vm.stats.instructions_executed,
        vm.stats.function_calls,
        vm.stats.max_stack_depth,
    );
    println!(
        "  {} Total: {:.2}ms",
        "•".dimmed(),
        total_time.as_secs_f64() * 1000.0
    );

    println!();
    Ok(())
}

/// Count total type annotations in the module (for stats).
fn count_type_annotations(module: &tsac_parser::typed_ast::TypedModule) -> usize {
    let mut count = 0;
    for stmt in &module.body {
        count += count_types_in_stmt(stmt);
    }
    count
}

fn count_types_in_stmt(stmt: &tsac_parser::typed_ast::TypedStatement) -> usize {
    use tsac_parser::typed_ast::TypedStatement;
    match stmt {
        TypedStatement::VarDecl(var) => {
            if var.type_annotation.is_some() {
                1
            } else {
                0
            }
        }
        TypedStatement::FnDecl(func) => {
            let mut count = 0;
            for param in &func.params {
                if param.type_annotation.is_some() {
                    count += 1;
                }
            }
            if func.return_type.is_some() {
                count += 1;
            }
            count += func.type_params.len();
            for s in &func.body {
                count += count_types_in_stmt(s);
            }
            count
        }
        TypedStatement::InterfaceDecl(iface) => iface.fields.len() + iface.type_params.len(),
        TypedStatement::TypeAlias(_) => 1,
        TypedStatement::Export(export) => {
            if let Some(ref decl) = export.declaration {
                count_types_in_stmt(decl)
            } else {
                0
            }
        }
        TypedStatement::If(if_stmt) => {
            let mut count = 0;
            for s in &if_stmt.then_branch {
                count += count_types_in_stmt(s);
            }
            if let Some(ref else_branch) = if_stmt.else_branch {
                for s in else_branch {
                    count += count_types_in_stmt(s);
                }
            }
            count
        }
        TypedStatement::Block(stmts) => stmts.iter().map(count_types_in_stmt).sum(),
        _ => 0,
    }
}
