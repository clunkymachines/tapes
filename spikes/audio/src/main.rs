use clap::{Parser, Subcommand};
use spike_audio::{RecordOptions, devices, record};
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "Probe native PipeWire microphone and sink-monitor capture")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Devices,
    Record {
        /// New private folder for both raw tracks and timing logs.
        #[arg(long)]
        output_dir: PathBuf,
        /// Audio/Source node name. Defaults to WirePlumber's selected source.
        #[arg(long)]
        mic: Option<String>,
        /// Audio/Sink node name. Defaults to WirePlumber's selected sink.
        #[arg(long)]
        sink: Option<String>,
        /// Recording length after both streams are ready. Omit to use Ctrl+C.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        seconds: Option<u64>,
    },
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    match Args::parse().command {
        Command::Devices => {
            for node in devices()? {
                let default = if node.is_default { " (default)" } else { "" };
                println!(
                    "{}\t{}\t{}{}\tserial={}",
                    node.id, node.media_class, node.name, default, node.serial
                );
            }
            Ok(())
        }
        Command::Record {
            output_dir,
            mic,
            sink,
            seconds,
        } => record(RecordOptions {
            output: &output_dir,
            mic: mic.as_deref(),
            sink: sink.as_deref(),
            mic_only: false,
            seconds,
            stop: None,
            monitor: None,
        }),
    }
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        eprintln!("spike-audio: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
