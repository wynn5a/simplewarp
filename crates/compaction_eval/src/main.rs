//! Command line of the compaction evaluation. See `SPEC.md`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use compaction_eval::case::Case;
use compaction_eval::report::{self, calibration, calibration_table, compare, table};
use compaction_eval::retention::{
    self, Arm, DEFAULT_ARMS, DEFAULT_CONCURRENCY, LiveModel, Options,
};
use compaction_eval::simulate::{self, Report};
use compaction_eval::tokens::Counter;
use compaction_eval::{hard, store, synthetic};

#[derive(Parser)]
#[command(about = "Measures how well agent-mode context compaction works")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Layer 1: replays conversations through the production compaction rules. No network.
    Offline(Offline),
    /// Layer 2: asks a model for facts planted in the synthetic conversations. Prints the
    /// expected cost, and sends requests only with `--run`.
    Retention(Retention),
}

#[derive(Args)]
struct Offline {
    /// The context windows to simulate.
    #[arg(long, value_delimiter = ',', default_value = "32000,64000,200000")]
    windows: Vec<u32>,
    /// Also replays the conversations in the app's database, read-only. Prints numbers only.
    #[arg(long)]
    local: bool,
    /// A database other than the app's own.
    #[arg(long, requires = "local")]
    database: Option<PathBuf>,
    /// Compares the synthetic results with a saved baseline.
    #[arg(long)]
    compare: Option<PathBuf>,
    /// Saves the synthetic results. Local conversations are never saved.
    #[arg(long)]
    save: Option<PathBuf>,
}

#[derive(Args)]
struct Retention {
    /// Sends the requests, to the endpoint in `LOCAL_INFERENCE_*`. This costs money.
    #[arg(long)]
    run: bool,
    /// Uses the dense cases, which are longer and harder, instead of the usual ones.
    #[arg(long)]
    hard: bool,
    /// Only these cases.
    #[arg(long, value_delimiter = ',')]
    cases: Vec<String>,
    /// Only these arms: `blind`, `full` or `compacted-<times>`.
    #[arg(long, value_delimiter = ',')]
    arms: Vec<Arm>,
    #[arg(long, default_value_t = 3)]
    repeats: u32,
    /// Runs in flight at once. Lower it for an endpoint with a tight rate limit.
    #[arg(long, default_value_t = DEFAULT_CONCURRENCY)]
    concurrency: usize,
    /// Where to write every run's result as JSON.
    #[arg(long, requires = "run")]
    save: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    // Fails only when a provider is already installed, which is as good.
    let _ = rustls::crypto::ring::default_provider().install_default();
    match Cli::parse().command {
        Command::Offline(options) => offline(options),
        Command::Retention(options) => retention(options),
    }
}

fn offline(options: Offline) -> anyhow::Result<()> {
    let mut cases = synthetic::cases();
    if options.local {
        let database = options
            .database
            .or_else(store::default_database)
            .ok_or_else(|| anyhow::anyhow!("no data directory; pass --database"))?;
        let local = store::load(&database)?;
        println!(
            "{}",
            calibration_table(&calibration(&local, &mut Counter::new()?))
        );
        cases.extend(local);
    }
    let current = simulate::run(&cases, &options.windows)?;
    println!("{}", table(&current));

    let synthetic = current.synthetic_only();
    if let Some(path) = options.compare {
        let changes = compare(&Report::load(&path)?, &synthetic)?;
        println!("{} metrics differ from the baseline", changes.len());
        for report::Change {
            metric,
            baseline,
            current,
        } in changes
        {
            let show = |value: Option<serde_json::Value>| {
                value.map_or_else(|| "-".to_string(), |value| value.to_string())
            };
            println!("{metric}: {} -> {}", show(baseline), show(current));
        }
    }
    if let Some(path) = options.save {
        synthetic.save(&path)?;
    }
    Ok(())
}

fn retention(options: Retention) -> anyhow::Result<()> {
    let cases = if options.hard {
        hard::cases()
    } else {
        synthetic::cases()
    };
    let cases = cases
        .into_iter()
        .filter(|case| options.cases.is_empty() || options.cases.contains(&case.id))
        .collect::<Vec<Case>>();
    anyhow::ensure!(!cases.is_empty(), "no such case");

    let arms = if options.arms.is_empty() {
        DEFAULT_ARMS.to_vec()
    } else {
        options.arms
    };
    let costs = retention::plan_cost(&cases, &arms, options.repeats, &mut Counter::new()?)?;
    println!("Expected requests, estimated:");
    for cost in &costs {
        println!(
            "{:<14} {:>5} calls {:>12} input {:>9} output",
            cost.arm.to_string(),
            cost.calls,
            cost.input_tokens,
            cost.output_tokens
        );
        for (case, reason) in &cost.skipped {
            println!("  skipped {case}: {reason}");
        }
    }
    if !options.run {
        println!("Nothing was sent. Pass --run to send them.");
        return Ok(());
    }

    let model = LiveModel::from_env()?;
    println!("Running against {}", model.name());
    let run_options = Options {
        arms,
        repeats: options.repeats,
        concurrency: options.concurrency,
        ..Default::default()
    };
    let results =
        tokio::runtime::Runtime::new()?.block_on(retention::run(&model, &cases, &run_options))?;
    if let Some(path) = options.save {
        std::fs::write(path, serde_json::to_string_pretty(&results)?)?;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&retention::aggregate(&results))?
    );
    Ok(())
}
