mod app;
mod cdp;
mod engine;
mod nav;
mod store;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    let mut connect: Option<String> = None;
    let mut engine_cmd: Option<Vec<String>> = None;
    let mut port: u16 = 9222;
    let mut profile: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut download_dir: Option<String> = None;
    let mut initial_url: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--connect" => connect = Some(take_value(&mut args, "--connect")),
            "--engine" => {
                let raw = take_value(&mut args, "--engine");
                let parts: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
                if parts.is_empty() {
                    die("--engine is empty");
                }
                engine_cmd = Some(parts);
            }
            "--port" => {
                let raw = take_value(&mut args, "--port");
                port = raw
                    .parse()
                    .unwrap_or_else(|_| die(&format!("bad --port '{raw}'")));
            }
            "--profile" => profile = Some(PathBuf::from(take_value(&mut args, "--profile"))),
            "--data-dir" => data_dir = Some(PathBuf::from(take_value(&mut args, "--data-dir"))),
            "--download-dir" => download_dir = Some(take_value(&mut args, "--download-dir")),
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
    let download_dir =
        download_dir.unwrap_or_else(|| data_dir.join("downloads").to_string_lossy().into_owned());

    let cfg = engine::LaunchConfig {
        connect,
        engine: engine_cmd,
        port,
        profile_dir: profile.unwrap_or_else(engine::default_profile_dir),
        download_dir,
        initial_url: initial_url.clone(),
    };

    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    runtime.spawn(cdp::run(cfg, cmd_rx, ev_tx));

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
  --engine \"<command>\"              full engine command line (overrides BLOODLINE_ENGINE)
  --port <port>                     engine CDP port for the default command (default 9222)
  --profile <dir>                   profile dir for the default command
  --data-dir <dir>                  where history.json and session.json live
  --download-dir <dir>              download dir as the engine sees it (wsl needs a linux path)
  -h, --help                        show this

environment:
  BLOODLINE_ENGINE  engine command line used when --engine is not given

default engine command:
  blood-browser serve --cdp --port <port> --process-per-page --user-data-dir <profile>

windows + wsl example:
  bloodline --engine \"wsl.exe --exec /home/you/.local/bin/blood-browser serve --cdp --port 9222 --process-per-page --user-data-dir /home/you/.local/share/bloodline/profile\" --download-dir /mnt/c/Users/you/Downloads https://example.com"
    );
}
