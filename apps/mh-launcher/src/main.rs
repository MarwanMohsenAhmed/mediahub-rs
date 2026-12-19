//! Minimal MediaHub Launcher core (Phase 0 CLI form; GPUI/Qt frontend later).
//!
//! Responsibilities:
//! - Scan a manifest directory for `*.toml` [`mh_types::LauncherAppManifest`] fil
//! - List installed site apps, external tools, and built-in site plugins
//! - Spawn a selected app/tool process with configured args and working directory
use clap::{Parser, Subcommand, ValueEnum};
use mh_plugin_youtube::YouTubePlugin;
use mh_types::{AppKind, LauncherAppManifest, SitePlugin};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
#[derive(Debug, Parser)]
#[command(
    name = "mh-launcher",
    version,
    about = "MediaHub Launcher - scan manifests, list site apps/plugins, and launch them"
)]
struct Cli {
    /// Directory containing *.toml app/plugin manifests.
    #[arg(long, default_value = "manifests", global = true)]
    dir: PathBuf,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum KindFilter {
    SiteApp,
    Plugin,
    Tool,
}
impl From<KindFilter> for AppKind {
    fn from(value: KindFilter) -> Self {
        match value {
            KindFilter::SiteApp => AppKind::SiteApp,
            KindFilter::Plugin => AppKind::Plugin,
            KindFilter::Tool => AppKind::Tool,
        }
    }
}
#[derive(Debug, Subcommand)]
enum Commands {
    /// Scan the manifest directory and report discovered entries and parse warnin
    Scan,
    /// List all installed site apps, tools, and built-in plugins.
    List {
        /// Filter manifest entries by kind.
        #[arg(long)]
        kind: Option<KindFilter>,
    },
    /// Launch an installed site app or tool by manifest ID.
    Launch {
        /// Manifest ID to launch.
        id: String,
        /// Extra arguments appended after the manifest's default args.
        #[arg(last = true)]
        extra_args: Vec<String>,
    },
    /// Create a starter sample manifest in the manifest directory.
    InitSample,
}
struct ScanReport {
    manifests: Vec<(PathBuf, LauncherAppManifest)>,
    errors: Vec<(PathBuf, String)>,
}
fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Commands::Scan => cmd_scan(&cli.dir),
        Commands::List { kind } => cmd_list(&cli.dir, kind.map(Into::into)),
        Commands::Launch { id, extra_args } => cmd_launch(&cli.dir, &id, &extra_args),
        Commands::InitSample => cmd_init_sample(&cli.dir),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
fn scan_manifests(dir: &Path) -> Result<ScanReport, Box<dyn std::error::Error>> {
    let mut manifests = Vec::new();
    let mut errors = Vec::new();
    if !dir.exists() {
        return Ok(ScanReport { manifests, errors });
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        match fs::read_to_string(&path) {
            Ok(content) => match toml::from_str::<LauncherAppManifest>(&content) {
                Ok(manifest) => manifests.push((path, manifest)),
                Err(err) => errors.push((path, err.to_string())),
            },
            Err(err) => errors.push((path, err.to_string())),
        }
    }
    manifests.sort_by(|a, b| a.1.id.cmp(&b.1.id));
    Ok(ScanReport { manifests, errors })
}
fn cmd_scan(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let report = scan_manifests(dir)?;
    println!(
        "Scanned {}: {} valid manifest(s), {} error(s)",
        dir.display(),
        report.manifests.len(),
        report.errors.len()
    );
    for (path, m) in &report.manifests {
        println!(
            " [OK] {:<16} ({:?}) v{} -> {} ({})",
            m.id,
            m.kind,
            m.version,
            m.executable,
            path.display()
        );
    }
    for (path, err) in &report.errors {
        eprintln!(" [ERR] {}: {err}", path.display());
    }
    Ok(())
}
fn cmd_list(dir: &Path, filter: Option<AppKind>) -> Result<(), Box<dyn std::error::Error>> {
    let report = scan_manifests(dir)?;
    println!(
        "=== Installed Manifest Apps & Tools ({}) ===",
        dir.display()
    );
    let mut count = 0usize;
    for (_, m) in &report.manifests {
        if let Some(expected) = filter {
            if m.kind != expected {
                continue;
            }
        }
        count += 1;
        println!(
            " {:<16} {:<10} v{:<8} {} — {}",
            m.id,
            format!("{:?}", m.kind),
            m.version,
            m.name,
            m.description
        );
    }
    if count == 0 {
        println!(" (none found - run `mh-launcher init-sample` to create a starter manifest)");
    }
    println!("\n=== Built-in Site Plugins ===");
    let builtin: Vec<Box<dyn SitePlugin>> = vec![Box::new(YouTubePlugin::new())];
    for plugin in builtin {
        let m = plugin.manifest();
        println!(
            " {:<16} {:<10} v{:<8} {} [{}]",
            m.id,
            "Plugin",
            m.version,
            m.name,
            m.domains.join(", ")
        );
    }
    Ok(())
}
fn cmd_launch(
    dir: &Path,
    id: &str,
    extra_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let report = scan_manifests(dir)?;
    let (_, manifest) = report
        .manifests
        .into_iter()
        .find(|(_, m)| m.id == id)
        .ok_or_else(|| {
            format!(
                "manifest '{id}' not found in {} (run `mh-launcher list` to see available entries)",
                dir.display()
            )
        })?;
    let allow_untrusted = std::env::var("MEDIAHUB_ALLOW_UNTRUSTED_MANIFESTS")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let exe_path = Path::new(&manifest.executable);
    if exe_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "refusing manifest '{}' with path traversal in executable '{}'",
            manifest.id, manifest.executable
        )
        .into());
    }
    let exe_name = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_allowlisted = matches!(exe_name.as_str(), "mh" | "mh.exe" | "mh-cli" | "mh-cli.exe");
    if !is_allowlisted && !allow_untrusted {
        return Err(format!(
            "refusing to execute non-allowlisted binary '{}' from unsigned manifest '{}' (set MEDIAHUB_ALLOW_UNTRUSTED_MANIFESTS=1 to override)",
            manifest.executable, manifest.id
        )
        .into());
    }
    let mut cmd = Command::new(&manifest.executable);
    cmd.args(&manifest.args);
    cmd.args(extra_args);
    if let Some(wd) = &manifest.working_dir {
        let wd_path = Path::new(wd);
        if wd_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!(
                "refusing manifest '{}' with path traversal in working_dir '{}'",
                manifest.id, wd
            )
            .into());
        }
        cmd.current_dir(wd_path);
    }

    println!("Launching '{}' ({})...", manifest.name, manifest.executable);
    let status = cmd.status().map_err(|err| {
        format!(
            "failed to spawn '{}' for '{}': {err}",
            manifest.executable, manifest.id
        )
    })?;
    if !status.success() {
        return Err(format!("process '{}' exited with status {status}", manifest.id).into());
    }
    Ok(())
}
fn cmd_init_sample(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(dir)?;
    let sample_path = dir.join("mh-cli.toml");
    let exe_name = if cfg!(windows) { "mh.exe" } else { "mh" };
    let sample = LauncherAppManifest {
        id: "mh-cli".to_string(),
        name: "MediaHub CLI".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        kind: AppKind::Tool,
        executable: exe_name.to_string(),
        args: vec!["plugins".to_string(), "list".to_string()],
        working_dir: None,
        domains: vec!["youtube.com".to_string(), "youtu.be".to_string()],
        description: "Built-in MediaHub CLI extractor and downloader".to_string(),
    };
    let serialized = toml::to_string_pretty(&sample)?;
    fs::write(&sample_path, serialized)?;
    println!("Wrote sample manifest: {}", sample_path.display());
    Ok(())
}
