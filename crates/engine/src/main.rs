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
        /// Skip copying app installers
        #[arg(long)]
        no_apps: bool,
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
        Action::Backup { folder, no_apps } => {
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
                !no_apps,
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
            println!("{}", apps_closing_line(&report));
            Ok(report_ok(&report))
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

fn report_ok(report: &Report) -> bool {
    let apps_ok = report.apps.as_ref().is_none_or(|apps| {
        apps.refused.is_none() && apps.problems.is_empty() && apps.apps.iter().all(|app| app.saved)
    });
    report.failed.is_empty()
        && report.skipped.is_empty()
        && report
            .personal
            .iter()
            .all(|result| result.refused.is_none() && result.problems.is_empty())
        && apps_ok
}

fn apps_closing_line(report: &Report) -> String {
    match &report.apps {
        Some(apps) if apps.refused.is_some() => {
            "Could not list apps; Android keeps every app's own data private, so it is not included."
                .to_string()
        }
        Some(apps) => match apps.locked.len() {
            0 => "No apps were found, so 0 apps have data left out.".to_string(),
            1 => "1 app has its own data kept private by Android, so it is not included."
                .to_string(),
            n => format!(
                "{n} apps have their own data kept private by Android, so it is not included."
            ),
        },
        None => {
            "Apps were left out; Android keeps every app's own data private, so it is not included."
                .to_string()
        }
    }
}

fn apps_summary_lines(report: &Report) -> Vec<String> {
    let Some(apps) = &report.apps else {
        return Vec::new();
    };
    if let Some(reason) = &apps.refused {
        return vec![format!("Apps: {reason}.")];
    }
    let saved = apps.apps.iter().filter(|app| app.saved).count();
    let already_saved = apps.apps.iter().filter(|app| app.already_saved).count();
    let failed = apps.apps.iter().filter(|app| !app.saved).count();
    let mut lines = Vec::new();
    if failed == 0 {
        lines.push(format!(
            "Apps: {saved} installers saved ({already_saved} already in the backup)."
        ));
    } else {
        lines.push(format!(
            "Apps: {saved} installers saved ({already_saved} already in the backup); {failed} could not be saved."
        ));
    }
    if !apps.problems.is_empty() {
        lines.push(format!("Apps: {}", apps.problems.join(" ")));
    }
    lines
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
    for line in apps_summary_lines(report) {
        println!("{line}");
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
        print!("\r{}", format_meter(p, self.started.elapsed()));
        let _ = std::io::stdout().flush();
    }

    fn end(&self) {
        if self.live {
            println!();
        }
    }
}

fn format_meter(p: &Progress, elapsed: Duration) -> String {
    if let Some(apps) = &p.apps {
        return format!("Apps: {} of {}   ", apps.done, apps.total);
    }
    let speed = p.done_bytes as f64 / elapsed.as_secs_f64().max(0.001);
    format!(
        "{} of {}, {} of {} files checked, {}/s   ",
        human(p.done_bytes),
        human(p.total_bytes),
        p.done_files,
        p.total_files,
        human(speed as u64)
    )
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

    #[test]
    fn apps_closing_line_and_summary_never_name_packages() {
        use moota_engine::apps::{AppResult, AppsReport};

        let secret = "com.secretbank.privateapp";
        let none = Report::default();
        assert!(report_ok(&none));
        assert!(apps_summary_lines(&none).is_empty());
        assert!(apps_closing_line(&none).contains("Apps were left out"));

        let empty = Report {
            apps: Some(AppsReport::default()),
            ..Report::default()
        };
        assert!(report_ok(&empty));
        assert!(apps_closing_line(&empty).contains("0 apps"));

        let one_ok = Report {
            apps: Some(AppsReport {
                apps: vec![AppResult {
                    package: secret.into(),
                    saved: true,
                    already_saved: false,
                    reason: None,
                }],
                locked: vec![secret.into()],
                problems: Vec::new(),
                refused: None,
            }),
            ..Report::default()
        };
        assert!(report_ok(&one_ok));
        let lines = apps_summary_lines(&one_ok);
        let closing = apps_closing_line(&one_ok);
        assert!(closing.contains("1 app has its own data"));
        assert!(!closing.contains(secret));
        assert!(lines.iter().all(|l| !l.contains(secret)));

        let two_one_failed = Report {
            apps: Some(AppsReport {
                apps: vec![
                    AppResult {
                        package: secret.into(),
                        saved: false,
                        already_saved: false,
                        reason: Some("Android would not let Moota copy one.".into()),
                    },
                    AppResult {
                        package: "com.other.app".into(),
                        saved: true,
                        already_saved: true,
                        reason: None,
                    },
                ],
                locked: vec![secret.into(), "com.other.app".into()],
                problems: vec!["1 line in the app list could not be read and was skipped.".into()],
                refused: None,
            }),
            ..Report::default()
        };
        assert!(!report_ok(&two_one_failed));
        let lines = apps_summary_lines(&two_one_failed);
        let closing = apps_closing_line(&two_one_failed);
        assert!(closing.contains("2 apps have their own data"));
        assert!(!closing.contains(secret));
        assert!(lines.iter().all(|l| !l.contains(secret)));

        let refused = Report {
            apps: Some(AppsReport {
                refused: Some("Android would not let Moota list the apps on this phone".into()),
                ..AppsReport::default()
            }),
            ..Report::default()
        };
        assert!(!report_ok(&refused));
        assert!(apps_closing_line(&refused).contains("Could not list apps"));
    }

    #[test]
    fn meter_shows_apps_count_without_file_totals() {
        use moota_engine::apps::AppsProgress;

        let p = Progress {
            kind: Kind::Other,
            done_files: 0,
            total_files: 0,
            done_bytes: 0,
            total_bytes: 0,
            seconds_left: None,
            personal: None,
            apps: Some(AppsProgress { done: 3, total: 41 }),
        };
        let line = format_meter(&p, Duration::from_secs(5));
        assert_eq!(line.trim(), "Apps: 3 of 41");
    }
}
