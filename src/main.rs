mod app;
mod cdp;
mod engine;
mod nav;
mod perf;
mod settings;
mod store;

use std::fs::OpenOptions;
use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    let mut connect: Option<String> = None;
    let mut tunnel: Option<Vec<String>> = None;
    let mut engine_cmd: Option<Vec<String>> = None;
    let mut port: u16 = 9222;
    let mut port_given = false;
    let mut profile: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut download_dir: Option<String> = None;
    let mut save_settings = false;
    let mut initial_url: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--connect" => connect = Some(take_value(&mut args, "--connect")),
            "--tunnel" => {
                let raw = take_value(&mut args, "--tunnel");
                tunnel = Some(split_command("--tunnel", &raw));
            }
            "--engine" => {
                let raw = take_value(&mut args, "--engine");
                engine_cmd = Some(split_command("--engine", &raw));
            }
            "--port" => {
                let raw = take_value(&mut args, "--port");
                port = raw
                    .parse()
                    .unwrap_or_else(|_| die(&format!("bad --port '{raw}'")));
                port_given = true;
            }
            "--profile" => profile = Some(PathBuf::from(take_value(&mut args, "--profile"))),
            "--data-dir" => data_dir = Some(PathBuf::from(take_value(&mut args, "--data-dir"))),
            "--download-dir" => download_dir = Some(take_value(&mut args, "--download-dir")),
            "--save-settings" => save_settings = true,
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            other if other.starts_with("--") => {
                die(&format!("unknown flag '{other}' (try --help)"))
            }
            url => initial_url = Some(url.to_string()),
        }
    }

    if engine_cmd.is_none() {
        if let Ok(raw) = std::env::var("BLOODLINE_ENGINE") {
            let parts: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
            if !parts.is_empty() {
                engine_cmd = Some(parts);
            }
        }
    }

    let data_dir = data_dir.unwrap_or_else(engine::default_data_dir);
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        die(&format!("cannot create {}: {e}", data_dir.display()));
    }

    // held until main returns so the OS keeps the lock for the life of the process
    let lock_path = data_dir.join("instance.lock");
    let _instance_lock = match OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    {
        Ok(file) => match file.try_lock() {
            Ok(()) => file,
            Err(std::fs::TryLockError::WouldBlock) => {
                eprintln!("bloodline: already running for {}", data_dir.display());
                return Ok(());
            }
            Err(std::fs::TryLockError::Error(e)) => {
                die(&format!("cannot lock {}: {e}", lock_path.display()));
            }
        },
        Err(e) => die(&format!("cannot open {}: {e}", lock_path.display())),
    };

    let explicit = connect.is_some()
        || tunnel.is_some()
        || engine_cmd.is_some()
        || port_given
        || profile.is_some()
        || download_dir.is_some();
    let settings_path = data_dir.join("settings.json");
    let saved = if explicit {
        None
    } else {
        settings::Settings::load(&settings_path)
    };
    let cfg = match saved {
        Some(saved) => saved.to_launch(initial_url.clone()),
        None => engine::LaunchConfig {
            connect,
            tunnel,
            engine: engine_cmd,
            port,
            profile_dir: profile.unwrap_or_else(engine::default_profile_dir),
            download_dir: download_dir
                .unwrap_or_else(|| data_dir.join("downloads").to_string_lossy().into_owned()),
            initial_url: initial_url.clone(),
        },
    };
    let save = save_settings.then(|| {
        let mut saved = settings::Settings::from_launch(&cfg);
        if saved.connect.is_none() && saved.tunnel.is_none() && saved.engine.is_none() {
            saved.engine = Some(engine::default_engine_command(cfg.port, &cfg.profile_dir));
        }
        (settings_path.clone(), saved)
    });

    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    runtime.spawn(cdp::run(cfg, save, cmd_rx, ev_tx));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([720.0, 420.0])
            .with_title("bloodline"),
        ..Default::default()
    };
    let app_dir = data_dir.clone();
    eframe::run_native(
        "bloodline",
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                cc,
                cmd_tx,
                ev_rx,
                initial_url,
                app_dir,
            )))
        }),
    )
}

fn split_command(flag: &str, raw: &str) -> Vec<String> {
    let parts: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
    if parts.is_empty() {
        die(&format!("{flag} is empty"));
    }
    parts
}

fn take_value(args: &mut impl Iterator<Item = String>, flag: &str) -> String {
    args.next()
        .unwrap_or_else(|| die(&format!("{flag} needs a value")))
}

fn die(msg: &str) -> ! {
    eprintln!("bloodline: {msg}");
    std::process::exit(2);
}

fn print_help() {
    println!(
        "\
bloodline - a rust shell around the blood-browser engine

usage:
  bloodline [options] [url]

options:
  --connect <host:port | ws://url>  connect to a running engine instead of starting one
  --tunnel \"<command>\"              run a tunnel command and connect through 127.0.0.1:<port>
  --engine \"<command>\"              full engine command line (overrides BLOODLINE_ENGINE)
  --port <port>                     local CDP port for the default command and tunnels (default 9222)
  --profile <dir>                   profile dir for the default command
  --data-dir <dir>                  where history.json, bookmarks.json, session.json and settings.json live
  --download-dir <dir>              download dir as the engine sees it (wsl needs a linux path)
  --save-settings                   write the settings below to settings.json after the first connection
  -h, --help                        show this

environment:
  BLOODLINE_ENGINE  engine command line used when --engine is not given

settings:
  with no connection flags (--connect, --tunnel, --engine, --port, --profile, --download-dir)
  and no BLOODLINE_ENGINE, bloodline reuses <data-dir>/settings.json when it exists
  and otherwise falls back to the default local engine command.
  precedence when several modes are given: connect, then tunnel, then engine.
  only one instance runs per data dir.

default engine command:
  blood-browser serve --cdp --port <port> --process-per-page --user-data-dir <profile>

windows + wsl example:
  bloodline --engine \"wsl.exe --exec /home/you/.local/bin/blood-browser serve --cdp --port 9222 --process-per-page --user-data-dir /home/you/.local/share/bloodline/profile\" --download-dir /mnt/c/Users/you/Downloads https://example.com

ssh tunnel example (saved on first successful connect):
  bloodline --tunnel \"ssh -N -o ExitOnForwardFailure=yes -o BatchMode=yes -i C:\\Users\\you\\.ssh\\id_ed25519 -L 9222:127.0.0.1:9222 root@host\" --save-settings"
    );
}
