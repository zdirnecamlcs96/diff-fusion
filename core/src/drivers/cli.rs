use clap::{Parser, Subcommand};

/// diffusion — JSON diff and transformation tool with Common Intermediate Format
#[derive(Parser)]
#[command(name = "diffusion", about = "A JSON diff and transformer CLI tool")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Compare two JSON files
    Diff {
        /// First JSON file path
        a: String,
        /// Second JSON file path
        b: String,
        /// Schema file defining CIF (Common Intermediate Format)
        #[arg(short, long)]
        schema: String,
        /// Format identifier for file A (e.g., "format_a")
        #[arg(long, default_value = "format_a")]
        format_a: String,
        /// Format identifier for file B (e.g., "format_b")
        #[arg(long, default_value = "format_b")]
        format_b: String,
    },
    /// Rewrite a filesystem store's files in another format (plan § 7.3)
    StoreConvert {
        /// Store root directory
        dir: String,
        /// Target format; ion-text and ion-binary need the `ion` feature
        #[arg(long, value_parser = ["json", "ion-text", "ion-binary"])]
        to: String,
        /// Entity type and CIF schema file (the whole schema document or
        /// its `cif_schema`), as ENTITY=PATH; repeatable
        #[arg(long = "schema", value_name = "ENTITY=PATH")]
        schemas: Vec<String>,
    },
}
