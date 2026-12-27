use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use moota_engine::adb::{self, Device, Server};
use moota_engine::backup::{self, human, Phone, Progress, Report};
use moota_engine::kinds::Kind;
use moota_engine::personal::save::PersonalKind;
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "moota-cli",
    version,
    about = "Copies every file an Android phone will release to this computer, and checks each copy."
)]
struct Cli {
    /// Which phone to use, when more than one is connected
    #[arg(long, global = true)]
    serial: Option<String>,
    /// Where adb is, if it is not beside this program
    #[arg(long, global = true)]
    adb: Option<PathBuf>,
    /// Address of the adb server
    #[arg(long, global = true, default_value = "127.0.0.1:5037", hide = true)]
    server: SocketAddr,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Show connected phones
    Devices,
    /// List what can be copied and what the phone refuses, without copying
    Scan,
    /// Copy everything into a folder, or continue an earlier copy
    Backup {
        /// The folder to copy into. Use one folder per phone.
        folder: PathBuf,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(e) => {
            eprintln!("\nStopped: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Returns false when the work ended but some files could not be copied.
fn run() -> Result<bool> {
    let cli = Cli::parse();
    let server = Server::new(cli.server);
    if !server.is_running() {
        let path = cli.adb.unwrap_or_else(adb::find_adb);
        adb::start_server(&path).with_context(|| {
            "could not start adb. Get Google's platform-tools from \
             https://developer.android.com/tools/releases/platform-tools and put this program in that folder"
        })?;
    }
    let devices = server.devices()?;
    if let Action::Devices = cli.command {
        if devices.is_empty() {
            println!("No phone found.");
        }
        for d in &devices {
            println!(
                "{}  {}  {}",
                d.serial,
                d.state,
                d.model.as_deref().unwrap_or("")
            );
        }
        return Ok(true);
    }

    let phone = choose(&devices, cli.serial.as_deref())?;
    println!(
        "Looking through {}...",
        phone.model.as_deref().unwrap_or(&phone.serial)
    );
    let scan = backup::scan(&server, &phone.serial).map_err(|e| {
        if is_lost(&e) {
            e.context("Reconnect the phone and run the same command to continue")
        } else {
            e
        }
    })?;
    println!("Found {} files, {}.", scan.files.len(), human(scan.bytes()));
    match cli.command {
        Action::Devices => unreachable!("handled above"),
        Action::Scan => {
            for root in &scan.roots {
                println!("  {} ({})", root.label, String::from_utf8_lossy(&root.path));
            }
            print_skipped(&scan.skipped);
            print_refused(&scan.refused, !scan.skipped.is_empty());
            Ok(scan.skipped.is_empty())
        }
        Action::Backup { folder } => {
            let mut meter = Meter::new();
            let target = Phone {
                serial: phone.serial.clone(),
                model: phone.model.clone(),
            };
            let result = backup::run(
                &server,
                &target,
                &scan,
                &Kind::ALL,
                &PersonalKind::ALL,
                &folder,
                &mut |p| meter.show(p),
            );
            meter.end();
            let report = result.map_err(|e| {
                let context = finish_context(&e);
                e.context(context)
            })?;
            print_report(&report);
            println!("Saved in {}", folder.display());
            Ok(report.failed.is_empty()
                && report.skipped.is_empty()
                && report
                    .personal
                    .iter()
                    .all(|result| result.refused.is_none() && result.problems.is_empty()))
        }
    }
}

fn is_lost(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<adb::Error>(),
            Some(adb::Error::Lost(_))
        )
    })
}

fn finish_context(error: &anyhow::Error) -> &'static str {
    if is_lost(error) {
        "the copy did not finish. Reconnect the phone and run the same command to continue"
    } else {
        "the copy did not finish"
    }
}

fn choose<'a>(devices: &'a [Device], serial: Option<&str>) -> Result<&'a Device> {
    let device = match serial {
        Some(s) => devices
            .iter()
            .find(|d| d.serial == s)
            .with_context(|| format!("no phone with serial {s}"))?,
        None => match devices {
            [] => bail!("no phone found. Plug it in and turn on USB debugging"),
            [one] => one,
            _ => bail!(
                "more than one phone is connected. Add --serial; the devices command lists them"
            ),
        },
    };
    match device.state.as_str() {
        "device" => Ok(device),
        "unauthorized" => {
            bail!("the phone is waiting for permission. Unlock it, tap Allow, and try again")
        }
        other => {
            bail!("the phone is not ready ({other}). Unplug it, plug it in again, and try again")
        }
    }
}

fn print_report(report: &Report) {
    println!(
        "Copied and checked {} files, {}. {} were already in the backup.",
        report.copied,
        human(report.copied_bytes),
        report.already_had
    );
    if !report.failed.is_empty() {
        println!("\n{} files could not be copied:", report.failed.len());
        for problem in &report.failed {
            println!("  {}: {}", problem.path, problem.reason);
        }
    }
    print_skipped(&report.skipped);
    print_refused(&report.refused, !report.skipped.is_empty());
    for kind in PersonalKind::ALL {
        let label = match kind {
            PersonalKind::Messages => "Messages",
            PersonalKind::Contacts => "Contacts",
            PersonalKind::Calls => "Calls",
            PersonalKind::Calendar => "Calendar events",
        };
        if report.personal_left_out.contains(&kind) {
            println!("{label}: left out (not chosen).");
        } else if let Some(result) = report.personal.iter().find(|result| result.kind == kind) {
            match result.saved {
                Some(count) if result.problems.is_empty() => {
                    println!("{label}: {count} saved; nothing left out.")
                }
                // Problems hold counts and reasons only, never what the items say.
                Some(count) => println!("{label}: {count} saved. {}", result.problems.join(" ")),
                None => println!("{label}: could not be read."),
            }
        }
    }
}

fn print_skipped(skipped: &[String]) {
    if !skipped.is_empty() {
        let (word, verb) = if skipped.len() == 1 {
            ("storage", "was")
        } else {
            ("storages", "were")
        };
        println!(
            "\n{} {word} could not be listed and {verb} not copied:",
            skipped.len()
        );
        for line in skipped {
            println!("  {line}");
        }
    }
}

fn print_refused(refused: &[String], has_skipped: bool) {
    if refused.is_empty() {
        if !has_skipped {
            println!("The phone opened every folder in shared storage.");
        }
    } else {
        println!("\nThe phone would not open {} places:", refused.len());
        for line in refused {
            println!("  {line}");
        }
    }
    println!("Data that apps keep private is never visible here, so it is not in this list.");
}

struct Meter {
    started: Instant,
    shown: Option<Instant>,
    live: bool,
}

impl Meter {
    fn new() -> Self {
        Meter {
            started: Instant::now(),
            shown: None,
            live: std::io::stdout().is_terminal(),
        }
    }

    fn show(&mut self, p: &Progress) {
        if !self.live
            || self
                .shown
                .is_some_and(|t| t.elapsed() < Duration::from_millis(250))
        {
            return;
        }
        self.shown = Some(Instant::now());
        let speed = p.done_bytes as f64 / self.started.elapsed().as_secs_f64().max(0.001);
        print!(
            "\r{} of {}, {} of {} files checked, {}/s   ",
            human(p.done_bytes),
            human(p.total_bytes),
            p.done_files,
            p.total_files,
            human(speed as u64)
        );
        let _ = std::io::stdout().flush();
    }

    fn end(&self) {
        if self.live {
            println!();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    const RECONNECT: &str = "Reconnect the phone and run the same command to continue";

    #[test]
    fn reconnect_advice_only_when_connection_was_lost() {
        let lost = anyhow::Error::from(adb::Error::Lost(io::Error::other("gone")));
        assert!(is_lost(&lost));
        assert!(finish_context(&lost).contains(RECONNECT));
        let wrapped_lost = lost.context("while copying");
        assert!(is_lost(&wrapped_lost));
        assert!(finish_context(&wrapped_lost).contains(RECONNECT));

        let local = anyhow::Error::from(adb::Error::Local(io::Error::other("disk")));
        assert!(!is_lost(&local));
        assert_eq!(finish_context(&local), "the copy did not finish");
        let wrapped_local = local.context("while writing");
        assert!(!is_lost(&wrapped_local));
        assert_eq!(finish_context(&wrapped_local), "the copy did not finish");

        let refused = anyhow::Error::from(adb::Error::Refused("no".into()));
        assert!(!is_lost(&refused));
        assert_eq!(finish_context(&refused), "the copy did not finish");
        let wrapped_refused = refused.context("while reading");
        assert!(!is_lost(&wrapped_refused));
        assert_eq!(finish_context(&wrapped_refused), "the copy did not finish");

        let space = anyhow::anyhow!("not enough space");
        assert!(!is_lost(&space));
        assert_eq!(finish_context(&space), "the copy did not finish");
        let wrapped_space = space.context("before copying");
        assert!(!is_lost(&wrapped_space));
        assert_eq!(finish_context(&wrapped_space), "the copy did not finish");
    }
}
