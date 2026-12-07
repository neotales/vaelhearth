//! TypeScript `.d.ts` bundle output and `tsconfig.json` / `.vaelhearth/types/`
//! scaffolding (`vh types`, `vh types print`, `vh types init`).

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use vaelhearth_core::{Diagnostic, DiagnosticCategory};
use vaelhearth_js::dts;

use crate::OutputFormat;

#[derive(Debug, Args)]
pub(crate) struct TypesArgs {
    #[command(subcommand)]
    pub sub: Option<TypesCommands>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum TypesCommands {
    /// Print the self-contained Vaelhearth TypeScript `.d.ts` bundle to stdout
    Print,
    /// Write `.vaelhearth/types/*.d.ts` and a ready-to-use `tsconfig.json`
    Init {
        /// Target project directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Relative output directory for `.d.ts` files
        #[arg(long = "out", default_value = ".vaelhearth/types")]
        out_dir: PathBuf,
        /// Skip writing `tsconfig.json`
        #[arg(long = "no-tsconfig")]
        no_tsconfig: bool,
        /// Overwrite an existing `tsconfig.json`
        #[arg(long = "force")]
        force: bool,
    },
}

pub(crate) fn handle_types_cmd(
    cwd: &Path,
    format: OutputFormat,
    args: &TypesArgs,
) -> Result<i32, Diagnostic> {
    match &args.sub {
        None | Some(TypesCommands::Print) => {
            print!("{}", dts::render_bundle());
            Ok(0)
        }
        Some(TypesCommands::Init {
            path,
            out_dir,
            no_tsconfig,
            force,
        }) => cmd_types_init(cwd, path, out_dir, *no_tsconfig, *force, format),
    }
}

pub(crate) fn cmd_types_init(
    cwd: &Path,
    target_dir: &Path,
    out_dir: &Path,
    no_tsconfig: bool,
    force: bool,
    format: OutputFormat,
) -> Result<i32, Diagnostic> {
    let root = if target_dir.is_absolute() {
        target_dir.to_path_buf()
    } else {
        cwd.join(target_dir)
    };
    let types_dest = if out_dir.is_absolute() {
        out_dir.to_path_buf()
    } else {
        root.join(out_dir)
    };

    let count = dts::write_types_dir(&types_dest).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH631",
            format!(
                "failed to write TypeScript declarations to {}: {e}",
                types_dest.display()
            ),
        )
    })?;

    let tsconfig_path = root.join("tsconfig.json");
    let mut wrote_tsconfig = false;
    if !no_tsconfig && (!tsconfig_path.exists() || force) {
        let rel_str = out_dir.to_string_lossy().replace('\\', "/");
        let content = dts::recommended_tsconfig(&rel_str);
        std::fs::write(&tsconfig_path, content).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH631",
                format!("failed to write {}: {e}", tsconfig_path.display()),
            )
        })?;
        wrote_tsconfig = true;
    }

    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::json!({
                "typesDir": types_dest.display().to_string(),
                "filesWritten": count,
                "tsconfigPath": tsconfig_path.display().to_string(),
                "tsconfigWritten": wrote_tsconfig,
            })
        );
    } else {
        println!(
            "wrote {count} declaration file(s) to {}",
            types_dest.display()
        );
        if wrote_tsconfig {
            println!("wrote {}", tsconfig_path.display());
        } else if !no_tsconfig && tsconfig_path.exists() {
            println!(
                "kept existing {} (pass --force to overwrite)",
                tsconfig_path.display()
            );
        }
    }

    Ok(0)
}
