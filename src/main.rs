//! rustle: a small static site generator for blogs.

mod build;
mod config;
mod content;
mod images;
mod markdown;
mod output;
mod serve;
mod templates;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

use build::BuildOptions;

#[derive(Parser)]
#[command(
    name = "rustle",
    version,
    about = "A small static site generator for blogs"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Common {
    /// Site source directory (contains rustle.toml)
    #[arg(short, long, default_value = ".")]
    source: PathBuf,
    /// Output directory [default: the `output` setting, normally _site]
    #[arg(short = 'd', long)]
    output: Option<PathBuf>,
    /// Value of `site.environment` in templates
    #[arg(short, long, env = "RUSTLE_ENV")]
    env: Option<String>,
    /// Include posts dated in the future
    #[arg(long)]
    future: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Build the site
    Build {
        #[command(flatten)]
        common: Common,
    },
    /// Build, serve locally, and rebuild when files change
    Serve {
        #[command(flatten)]
        common: Common,
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(short, long, default_value_t = 4000)]
        port: u16,
    },
    /// Delete the output directory and the build cache
    Clean {
        /// Site source directory
        #[arg(short, long, default_value = ".")]
        source: PathBuf,
        /// Output directory [default: the `output` setting]
        #[arg(short = 'd', long)]
        output: Option<PathBuf>,
    },
    /// List the built-in syntax highlighting themes
    Themes,
}

fn options(common: Common, default_env: &str, live_reload: bool) -> BuildOptions {
    BuildOptions {
        source: common.source,
        output: common.output,
        environment: common.env.unwrap_or_else(|| default_env.to_string()),
        future: common.future,
        live_reload,
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Build { common } => {
            let report = build::build(&options(common, "production", false))?;
            for warning in &report.warnings {
                eprintln!("warning: {warning}");
            }
            println!(
                "built {} pages, {} files ({} image variants, {} newly encoded, {} stale files removed) in {:.2?}",
                report.pages,
                report.files,
                report.image_variants,
                report.images_encoded,
                report.removed,
                report.elapsed
            );
            println!("output: {}", report.output.display());
            Ok(())
        }
        Command::Serve { common, host, port } => {
            serve::serve(options(common, "development", true), &host, port)
        }
        Command::Clean { source, output } => {
            let source = source.canonicalize()?;
            let config = config::Config::load(&source)?;
            let out = build::resolve_output(&source, &config, output.as_deref());
            if out.exists() {
                let out = out.canonicalize()?;
                anyhow::ensure!(
                    !source.starts_with(&out),
                    "refusing to delete {}: it contains the source directory",
                    out.display()
                );
                std::fs::remove_dir_all(&out)?;
                println!("removed {}", out.display());
            }
            let cache = source.join(config::CACHE_DIR);
            if cache.exists() {
                std::fs::remove_dir_all(&cache)?;
                println!("removed {}", cache.display());
            }
            Ok(())
        }
        Command::Themes => {
            for theme in markdown::builtin_themes() {
                println!("{theme}");
            }
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
