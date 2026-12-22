use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use code_hotspots::diff::{Limits, diff};
use code_hotspots::hotspots::hotspots;
use code_hotspots::{output, scan};
use serde_json::Value;

/// Find the code most likely to need attention: complex functions that keep changing.
///
/// Exit status: 0 success, 1 a limit was exceeded (`diff`, or `scan --fail`), 2 error.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Measure files on disk. Does not use git.
    Scan {
        #[arg(default_value = ".")]
        paths: Vec<PathBuf>,
        /// Cognitive complexity above which a function is reported in SARIF.
        #[arg(long, default_value_t = 15)]
        threshold: u64,
        /// Exit with status 1 if any function is over --threshold.
        #[arg(long)]
        fail: bool,
        /// Rows to print in text output.
        #[arg(long, default_value_t = 20)]
        top: usize,
        #[command(flatten)]
        common: Common,
    },
    /// Rank functions and files of a commit by complexity, churn, recency and authors.
    Hotspots {
        #[arg(default_value = ".")]
        repo: PathBuf,
        /// Commit to analyse. Uncommitted changes are not seen.
        #[arg(long, default_value = "HEAD")]
        rev: String,
        /// Length of the history window, counted back from the commit's own date.
        #[arg(long, default_value_t = 365)]
        since_days: u32,
        /// A change this many days old counts half as much as one made now.
        #[arg(long, default_value_t = 90.0)]
        half_life_days: f64,
        /// Rows in text output, and results in SARIF.
        #[arg(long, default_value_t = 20)]
        top: usize,
        #[command(flatten)]
        common: Common,
    },
    /// Report functions made more complex since BASE, and fail above a limit.
    Diff {
        /// Branch or commit to compare with. The merge base with --head is used.
        base: String,
        #[arg(long, default_value = "HEAD")]
        head: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Accepted rise in cognitive complexity of an existing function.
        #[arg(long, default_value_t = 5)]
        max_increase: u64,
        /// Accepted cognitive complexity of a new function.
        #[arg(long, default_value_t = 15)]
        max_new: u64,
        #[command(flatten)]
        common: Common,
    },
}

#[derive(Args)]
struct Common {
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,
    /// Skip matching paths. gitignore syntax; may be repeated.
    #[arg(long, value_name = "PATTERN")]
    exclude: Vec<String>,
    /// Also analyse node_modules, vendor, third_party and minified JavaScript.
    #[arg(long)]
    no_default_excludes: bool,
    /// Skip files larger than this.
    #[arg(long, default_value_t = 4 << 20)]
    max_bytes: u64,
    /// Give up on a file whose parse takes longer than this.
    #[arg(long, default_value_t = 10_000)]
    parse_timeout_ms: u64,
    /// Worker threads; 0 means one per core.
    #[arg(long, short, default_value_t = 0)]
    jobs: usize,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Json,
    Sarif,
}

impl Common {
    fn options(&self) -> Result<scan::Options, String> {
        scan::Options::new(
            self.max_bytes,
            self.parse_timeout_ms,
            self.jobs,
            &self.exclude,
            !self.no_default_excludes,
        )
    }

    /// Print in the chosen format. Text output gets its warnings on stderr; the
    /// other formats carry them inside as well.
    fn emit(
        &self,
        warnings: &[String],
        text: impl Fn() -> String,
        json: impl Fn() -> Value,
        sarif: impl Fn() -> Value,
    ) -> Result<(), String> {
        for w in warnings {
            eprintln!("warning: {w}");
        }
        let body = match self.format {
            Format::Text => text(),
            Format::Json => format!("{:#}\n", json()),
            Format::Sarif => format!("{:#}\n", sarif()),
        };
        match std::io::stdout().write_all(body.as_bytes()) {
            // `code-hotspots ... | head` is not an error.
            Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

/// `Ok(false)` means a limit was exceeded.
fn run(cli: Cli) -> Result<bool, String> {
    match cli.command {
        Command::Scan {
            paths,
            threshold,
            fail,
            top,
            common,
        } => {
            let reports = scan::scan_paths(&paths, &common.options()?)?;
            let warnings = output::file_warnings(reports.iter());
            common.emit(
                &warnings,
                || output::scan_text(&reports, top),
                || output::scan_json(&reports, &warnings),
                || output::scan_sarif(&reports, threshold, &warnings),
            )?;
            let over = output::scan_rows(&reports)
                .iter()
                .any(|(_, _, f)| f.cognitive > threshold);
            Ok(!(fail && over))
        }
        Command::Hotspots {
            repo,
            rev,
            since_days,
            half_life_days,
            top,
            common,
        } => {
            if half_life_days.is_nan() || half_life_days <= 0.0 {
                return Err("--half-life-days must be positive".into());
            }
            let h = hotspots(&repo, &rev, since_days, half_life_days, &common.options()?)?;
            let mut warnings = output::file_warnings(h.files.iter().map(|f| &f.report));
            if h.shallow {
                warnings.insert(
                    0,
                    "shallow clone: history is cut off, so churn, authors and the ranking are \
                     unreliable; run `git fetch --unshallow`"
                        .into(),
                );
            }
            common.emit(
                &warnings,
                || output::hotspots_text(&h, top),
                || output::hotspots_json(&h, &warnings),
                || output::hotspots_sarif(&h, top, &warnings),
            )?;
            Ok(true)
        }
        Command::Diff {
            base,
            head,
            repo,
            max_increase,
            max_new,
            common,
        } => {
            let limits = Limits {
                max_increase,
                max_new,
            };
            let d = diff(&repo, &base, &head, limits, &common.options()?)?;
            common.emit(
                &d.warnings,
                || output::diff_text(&d, &limits),
                || output::diff_json(&d, &limits),
                || output::diff_sarif(&d),
            )?;
            Ok(!d.entries.iter().any(|e| e.over_limit))
        }
    }
}
